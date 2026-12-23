//! Worker commands stay in trusted local policy. Clients see and select names only.
use super::*;
use std::collections::BTreeMap;

pub(crate) fn runner_label(argv: &[String]) -> String {
    let has = |name: &str| {
        argv.iter()
            .any(|s| Path::new(s).file_name().is_some_and(|f| f == name))
    };
    let flag = |key: &str| {
        argv.windows(2)
            .find(|pair| pair[0] == key)
            .map(|pair| pair[1].as_str())
    };
    let mut label = if has("codex") {
        "Codex"
    } else if has("claude") {
        "Claude Code"
    } else {
        return "Local worker".into();
    }
    .to_owned();
    let effort = argv
        .iter()
        .find_map(|s| s.strip_prefix("model_reasoning_effort="))
        .or_else(|| flag("--effort"));
    for part in [flag("--model").or_else(|| flag("-m")), effort]
        .into_iter()
        .flatten()
    {
        let part = part.trim_matches('"');
        if !part.is_empty()
            && part.len() <= 48
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            label.push_str(" · ");
            label.push_str(part);
        }
    }
    label
}

type Profiles = BTreeMap<String, Vec<String>>;
pub(super) fn profiles(data: &J, repo: &Path) -> io::Result<Profiles> {
    let runner = policy::list(data, "runner")?;
    let mut out = BTreeMap::from([(runner_label(&runner), runner)]);
    if let Some(more) = data.get("workers") {
        for item in more
            .as_arr()
            .ok_or_else(|| io::Error::other("workers must be an array"))?
        {
            policy::validate_keys(item, &["name", "runner"])?;
            let name = policy::required(item, "name")?;
            if name.len() > 64
                || name.trim() != name
                || out
                    .insert(name.into(), policy::list(item, "runner")?)
                    .is_some()
            {
                return Err(io::Error::other("invalid or duplicate worker name"));
            }
        }
    }
    for argv in out.values() {
        if !argv.first().is_some_and(|s| {
            Path::new(s).is_absolute()
                && crate::goal::policy::external_path(Path::new(s), repo).is_ok_and(|p| p.is_file())
        }) {
            return Err(io::Error::other(
                "supply an absolute runner executable outside the checkout",
            ));
        }
    }
    Ok(out)
}

pub(super) fn selected(
    repo: &Path,
    path: &Path,
    profiles: &Profiles,
    data: &J,
) -> io::Result<String> {
    let default = runner_label(&policy::list(data, "runner")?);
    if profiles.len() == 1 {
        return Ok(default);
    }
    let saved = path.with_extension("worker.json");
    if saved.is_symlink() {
        return Err(io::Error::other("invalid worker preference"));
    }
    match policy::read_input(repo, &saved) {
        Ok(raw) => {
            let pref = parse_json(&raw).map_err(io::Error::other)?;
            if field(&pref, "policy_sha256") != sha256_hex(data.to_json_string().as_bytes()) {
                return Ok(default);
            }
            let name = field(&pref, "worker");
            if !profiles.contains_key(name) {
                return Err(io::Error::other("unknown saved worker"));
            }
            Ok(name.into())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(default),
        Err(e) => Err(e),
    }
}

pub(crate) fn settings(repo: &Path) -> io::Result<J> {
    let path = runtime_root(repo)?.join("policy.json");
    if !path.try_exists()? {
        return Ok(J::Null);
    }
    let policy = Policy::load(repo, &path, &[])?;
    let state = state::directory(repo)?;
    let paused = state.join("active.json").is_file();
    // Only cache read-only suggestions. Every execution reopens the policy,
    // checks the exact commit and recomputes the proposal before dispatch.
    static CACHE: std::sync::Mutex<Option<(String, Instant, J)>> = std::sync::Mutex::new(None);
    let key = format!(
        "{:?}:{:?}:{:?}:{paused}:{}",
        policy.inputs,
        policy.runs,
        policy.worker,
        read_git(repo, &["rev-parse", "HEAD"])?
    );
    if let Some((cached, when, value)) = &*CACHE.lock().unwrap_or_else(|e| e.into_inner()) {
        if *cached == key && when.elapsed() < Duration::from_secs(10) {
            return Ok(value.clone());
        }
    }
    let review = if paused {
        None
    } else {
        Some(policy.review(repo)?)
    };
    let next = review.as_ref().and_then(|r| r.choices.first());
    let result = obj([
        ("worker", string(&policy.worker)),
        (
            "workers",
            J::Arr(policy.workers.keys().map(string).collect()),
        ),
        ("version", string(&policy.inputs[0].1)),
        ("paused", J::Bool(paused)),
        ("next", next.map_or(J::Null, Choice::json)),
        (
            "message",
            string(
                review
                    .as_ref()
                    .map_or("An attempt is active or waiting for review", |r| &r.stop),
            ),
        ),
        ("detectors", J::Num(policy.detectors.len() as f64)),
    ]);
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, Instant::now(), result.clone()));
    Ok(result)
}

pub(crate) fn select_worker(run: &Path, name: &str, version: &str) -> io::Result<()> {
    let repo = load_run_manifest(run)?.repo.canonicalize()?;
    let path = runtime_root(&repo)?.join("policy.json");
    if path.is_symlink() {
        return Err(io::Error::other("use a regular default policy file"));
    }
    let dir = state::directory(&repo)?;
    let policy = Policy::load(&repo, &path, &[])?;
    if policy.inputs[0].1 != version || !policy.workers.contains_key(name) {
        return Err(io::Error::other(
            "policy changed or worker not approved. Refresh the dashboard.",
        ));
    }
    fs::create_dir_all(&dir)?;
    let _lock = swarm_workspace::disk::try_lock_slot(&dir)?
        .ok_or_else(|| io::Error::other("autopilot is running"))?;
    if dir.join("active.json").exists() {
        return Err(io::Error::other("review the current attempt first"));
    }
    let raw = policy::read_input(&repo, &policy.path)?;
    if sha256_hex(raw.as_bytes()) != version {
        return Err(io::Error::other("policy changed"));
    }
    let data = parse_json(&raw).map_err(io::Error::other)?;
    state::save(
        &policy.path.with_extension("worker.json"),
        &obj([
            ("worker", string(name)),
            (
                "policy_sha256",
                string(sha256_hex(data.to_json_string().as_bytes())),
            ),
        ]),
    )
}
