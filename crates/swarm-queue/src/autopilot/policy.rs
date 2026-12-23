//! Only this local file supplies executable commands. The observation is
//! separately matched against its authorized rule and exact file list.
use super::*;
use crate::goal::policy as trusted;
use std::collections::BTreeMap;
use std::io::Read;

#[derive(Debug, Clone)]
pub(super) struct Rule {
    pub paths: Vec<String>,
    pub check: String,
}

#[derive(Debug, Clone)]
pub(super) struct Policy {
    pub worker: String,
    pub workers: BTreeMap<String, Vec<String>>,
    pub detectors: Vec<discovery::Detector>,
    pub path: PathBuf,
    pub runner: Vec<String>,
    pub test: String,
    pub runs: Vec<PathBuf>,
    pub observations: Vec<PathBuf>,
    pub rules: BTreeMap<String, Rule>,
    pub inputs: Vec<(PathBuf, String)>,
}

pub(super) fn list(v: &J, key: &str) -> io::Result<Vec<String>> {
    v.get(key)
        .and_then(J::as_arr)
        .ok_or_else(|| io::Error::other(format!("expected an array for {key}")))?
        .iter()
        .map(|item| {
            item.as_str()
                .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                .map(str::to_owned)
                .ok_or_else(|| io::Error::other(format!("invalid string in {key}")))
        })
        .collect()
}

pub(super) fn required<'a>(v: &'a J, key: &str) -> io::Result<&'a str> {
    let s = field(v, key);
    if s.trim().is_empty() || s.chars().any(char::is_control) {
        return Err(io::Error::other(format!("supply a single line for {key}")));
    }
    Ok(s)
}

pub(super) fn validate_keys(v: &J, names: &[&str]) -> io::Result<()> {
    let fields = v
        .as_obj()
        .ok_or_else(|| io::Error::other("expected policy object"))?;
    for key in fields.keys() {
        if !names.contains(&key.as_str()) {
            return Err(io::Error::other(format!("unsupported policy field {key}")));
        }
    }
    Ok(())
}

impl Policy {
    pub fn load(repo: &Path, path: &Path, extra: &[PathBuf]) -> io::Result<Self> {
        let raw = read_input(repo, path)?;
        let path = path.canonicalize()?;
        let data = parse_json(&raw).map_err(io::Error::other)?;
        trusted::validate_policy_tokens(&raw, &data, "recent_runs")?;
        validate_keys(
            &data,
            &[
                "repository",
                "goal",
                "test",
                "runner",
                "tasks",
                "runs",
                "workers",
                "discovery",
                "recent_runs",
            ],
        )?;
        let root = Path::new(required(&data, "repository")?);
        if !root.is_absolute() || root.canonicalize()? != repo || required(&data, "goal")? != GOAL {
            return Err(io::Error::other(
                "policy must match this checkout and the run-clarity goal",
            ));
        }
        let dir = path.parent().unwrap();
        let workers = workers::profiles(&data, repo)?;
        let worker = workers::selected(repo, &path, &workers, &data)?;
        let runner = workers[&worker].clone();
        let test = command(&data, "test")?.to_owned();
        let mut rules = BTreeMap::new();
        let mut observations = Vec::new();
        let mut inputs = vec![(path.clone(), sha256_hex(raw.as_bytes()))];
        for entry in data
            .get("tasks")
            .and_then(J::as_arr)
            .ok_or_else(|| io::Error::other("policy needs a tasks array"))?
        {
            validate_keys(entry, &["id", "observation", "paths", "check"])?;
            let id = required(entry, "id")?;
            let observation = dir.join(required(entry, "observation")?);
            let bytes = read_input(repo, &observation)?;
            let note = parse_json(&bytes).map_err(io::Error::other)?;
            let mut paths = list(entry, "paths")?;
            let mut requested = list(&note, "paths")?;
            paths.sort();
            requested.sort();
            for path in &paths {
                validate_path(repo, path, false)?;
            }
            trusted::validate_work_paths(&paths)?;
            if paths.is_empty() || paths != requested || field(&note, "id") != id {
                return Err(io::Error::other(format!(
                    "unapproved observation or paths for {id}"
                )));
            }
            let check = command(entry, "check")?.to_string();
            if let Some(old) = rules.insert(id.to_owned(), Rule { paths, check }) {
                if old.paths != rules[id].paths || old.check != rules[id].check {
                    return Err(io::Error::other("conflicting permissions for one task"));
                }
            }
            inputs.push((observation.clone(), sha256_hex(bytes.as_bytes())));
            observations.push(observation);
        }
        let mut runs = extra.to_vec();
        if data.get("runs").is_some() {
            runs.extend(list(&data, "runs")?.iter().map(|s| dir.join(s)));
        }
        let detectors = discovery::load(repo, &data, &mut rules)?;
        if let Some(n) = data.get("recent_runs") {
            let count = n
                .as_u64()
                .filter(|v| *v <= 10 && n.as_f64() == Some(*v as f64))
                .ok_or_else(|| io::Error::other("recent_runs must be 0 to 10"))?;
            runs.extend(discovery::recent(repo, count as usize)?);
        }
        Ok(Self {
            worker,
            workers,
            detectors,
            path,
            runner,
            test,
            runs,
            observations,
            rules,
            inputs,
        })
    }
    pub fn review(&self, repo: &Path) -> io::Result<Review> {
        check_inputs(repo, &self.inputs)?;
        for rule in self.rules.values() {
            for path in &rule.paths {
                validate_path(repo, path, false)?;
            }
        }
        let mut inspection = inspect(repo, &self.runs)?;
        let found = discovery::scan(&inspection.repo, &inspection.commit, &self.detectors)?;
        let backlog_ids: std::collections::BTreeSet<_> = self
            .detectors
            .iter()
            .filter(|d| d.skips_baseline())
            .map(|d| d.id.as_str())
            .collect();
        let (mut backlog, mut other): (Vec<_>, Vec<_>) = found
            .into_iter()
            .partition(|(_, note)| backlog_ids.contains(field(note, "id")));
        // Review ranks ties by digest and truncates to three. Offer only the
        // first eligible filename, letting review apply its normal suppression
        // and priority rules before moving on to the next file.
        backlog.sort_by(|a, b| a.0.cmp(&b.0));
        let mut pending = backlog.into_iter().peekable();
        loop {
            other.extend(pending.next());
            let review = crate::review::with_discovery(inspection, &self.observations, &other)?;
            if pending.peek().is_none() || !review.choices.is_empty() {
                return Ok(review);
            }
            inspection = review.inspection;
            other.pop();
        }
    }
}

pub(super) fn command<'a>(data: &'a J, key: &str) -> io::Result<&'a str> {
    let value = required(data, key)?;
    if !trusted::valid_command(value) {
        return Err(io::Error::other(format!("invalid autopilot {key} command")));
    }
    Ok(value)
}

pub(super) fn validate_path(repo: &Path, path: &str, directory: bool) -> io::Result<()> {
    if path.trim() != path
        || path.eq_ignore_ascii_case("swarm.toml")
        || path
            .split('/')
            .any(|part| part.eq_ignore_ascii_case(".github"))
    {
        return Err(io::Error::other(format!("invalid autopilot path {path:?}")));
    }
    trusted::validate_path(repo, path, "autopilot paths", directory)
}

pub(super) fn read_input(repo: &Path, path: &Path) -> io::Result<String> {
    let mut raw = String::new();
    trusted::open_policy(path, repo)
        .and_then(|mut file| file.read_to_string(&mut raw))
        .map_err(|e| io::Error::new(e.kind(), format!("policy input {}: {e}", path.display())))?;
    Ok(raw)
}

pub(super) fn check_inputs(repo: &Path, inputs: &[(PathBuf, String)]) -> io::Result<()> {
    for (path, hash) in inputs {
        if sha256_hex(read_input(repo, path)?.as_bytes()) != *hash {
            return Err(io::Error::other(format!(
                "input changed during autopilot: {}",
                path.display()
            )));
        }
    }
    Ok(())
}
