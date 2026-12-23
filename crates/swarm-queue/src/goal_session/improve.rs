//! One pinned policy and branch across a bounded sequence of queue runs.
use super::*;
use std::os::unix::fs::DirBuilderExt;

fn directory(repo: &Path) -> io::Result<PathBuf> {
    let home = expand_swarm_path("~/.swarm/improvements");
    fs::create_dir_all(&home)?;
    let home = home.canonicalize()?;
    if home.starts_with(repo) {
        return Err(Error::other(
            "keep SWARM_HOME outside the improvement checkout",
        ));
    }
    let prefix = format!("improve-{}-{}", now_unix(), std::process::id());
    for n in 0u64.. {
        let root = home.join(format!("{prefix}-{n}"));
        match fs::DirBuilder::new().mode(0o700).create(&root) {
            Ok(()) => return Ok(root),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

#[derive(Clone, Copy, Debug)]
pub struct ImprovementOptions {
    pub execute: bool,
    pub max_rounds: usize,
    pub max_cost_usd: Option<f64>,
}

struct Report {
    policy_hash: Option<String>,
    cost: Option<f64>,
    error: String,
    history: Vec<J>,
    root: PathBuf,
    base: String,
    tip: String,
    branch: String,
    rounds: usize,
    checks: Assessment,
}

impl Report {
    fn save(&self, status: &str) -> io::Result<J> {
        let record = obj([
            ("status", string(status)),
            (
                "policy_hash",
                self.policy_hash.as_ref().map_or(J::Null, string),
            ),
            ("errors", strings(&self.checks.errors)),
            ("error", string(&self.error)),
            ("cost_usd", self.cost.map_or(J::Null, J::Num)),
            ("history", J::Arr(self.history.clone())),
            ("base", string(&self.base)),
            ("tip", string(&self.tip)),
            ("branch", string(&self.branch)),
            ("rounds", J::Num(self.rounds as f64)),
            ("passed", strings(&self.checks.passed)),
            ("failed", strings(&self.checks.failed)),
            ("directory", string(self.root.display())),
        ]);
        save(&self.root.join("report.json"), &record)?;
        Ok(record)
    }
}

/// Audit committed HEAD, optionally dispatching scoped work to a review branch.
pub fn improve(request: Request<'_>, options: ImprovementOptions) -> io::Result<bool> {
    let json = request.json;
    let (ok, record) = improve_with_report(request, options)?;
    if json {
        println!("{}", record.to_json_string());
    } else {
        let status = field(&record, "status");
        let tip = field(&record, "tip");
        let branch = field(&record, "branch");
        let rounds = record.get("rounds").and_then(J::as_f64).unwrap_or(0.0) as usize;
        let passed: Vec<&str> = record
            .get("passed")
            .and_then(J::as_arr)
            .map(|a| a.iter().filter_map(J::as_str).collect())
            .unwrap_or_default();
        let failed: Vec<&str> = record
            .get("failed")
            .and_then(J::as_arr)
            .map(|a| a.iter().filter_map(J::as_str).collect())
            .unwrap_or_default();
        let cost = record.get("cost_usd").and_then(J::as_f64);
        println!("Improvement {status} at {tip} after {rounds} worker rounds");
        if !branch.is_empty() {
            println!("Review branch {branch}");
        }
        println!(
            "Passed [{}]  Failed [{}]",
            passed.join(", "),
            failed.join(", ")
        );
        if status == "audit" {
            println!("Audit only. No workers or project gate ran.");
        } else if status == "verified" && rounds == 0 {
            println!("Baseline checks and project gate passed without workers.");
        }
        if rounds > 0 {
            println!("Worker spend {}", crate::cost::display_cost(cost));
        }
    }
    Ok(ok)
}

/// Same as [`improve`], returning the persisted JSON report without printing
/// to stdout so callers (like `swarm fix --json`) control rendering cleanly.
pub fn improve_with_report(
    request: Request<'_>,
    options: ImprovementOptions,
) -> io::Result<(bool, J)> {
    let (repo, base) = checkout(request.repo)?;
    let root = directory(&repo)?;
    eprintln!("swarm: improvement directory {}", root.display());
    let _lock = try_lock_slot(&root)?.ok_or_else(|| Error::other("improvement already active"))?;
    let mut report = Report {
        policy_hash: None,
        cost: Some(0.0),
        error: String::new(),
        history: Vec::new(),
        root,
        tip: base.clone(),
        base,
        branch: String::new(),
        rounds: 0,
        checks: Assessment::default(),
    };
    report.save("incomplete")?;
    let result = prepare(&request, repo, &report, options)
        .and_then(|mut session| campaign(&mut session, &mut report, options));
    let status = match result {
        Ok(status) => status,
        Err(e) => {
            report.error = e.to_string();
            eprintln!("swarm: improve: {e}");
            "error"
        }
    };
    let record = report.save(status)?;
    Ok((matches!(status, "audit" | "verified"), record))
}

fn prepare(
    request: &Request<'_>,
    repo: PathBuf,
    report: &Report,
    options: ImprovementOptions,
) -> io::Result<Session> {
    let ImprovementOptions {
        execute,
        max_rounds,
        max_cost_usd,
    } = options;
    if max_cost_usd.is_some_and(|n| !n.is_finite() || n <= 0.0 || !execute) {
        return Err(Error::other(
            "--max-cost-usd requires --execute and a positive finite amount",
        ));
    }
    if request.max_tasks.is_some() || request.out_dir.is_some() {
        return Err(Error::other(
            "improve does not support --max-tasks or --out-dir",
        ));
    }
    if !(1..=16).contains(&request.jobs) || !(1..=100).contains(&max_rounds) {
        return Err(Error::other(
            "improve requires --jobs 1..16 and --max-rounds 1..100",
        ));
    }
    if !execute
        && (!request.runner.is_empty()
            || !request.test.is_empty()
            || request.jobs != 1
            || max_rounds != 5)
    {
        return Err(Error::other(
            "runner, --test, --jobs and --max-rounds require --execute",
        ));
    }
    if execute && request.runner.first().is_none_or(|s| s.trim().is_empty()) {
        return Err(Error::other(
            "--execute requires an explicit runner after --",
        ));
    }
    if !request.policy.is_absolute() {
        return Err(Error::other(format!(
            "--policy must be absolute: {}",
            request.policy.display()
        )));
    }
    let path = policy::external_path(request.policy, &repo)
        .map_err(|e| Error::other(format!("--policy {}: {e}", request.policy.display())))?;
    let policy_hash = digest(&path)?;
    let policy = policy::load(request.policy, &repo)?;
    if !backlog::mapped(&policy) {
        return Err(Error::other(
            "improve requires mapped check paths and work_paths",
        ));
    }
    let cfg = SwarmConfig::load_for_repo(&repo)?;
    let test = if execute && request.test.is_empty() {
        cfg.as_ref()
            .and_then(|c| c.gate.full_cmd.as_deref())
            .unwrap_or_default()
    } else {
        request.test
    };
    if execute && (test.trim().is_empty() || test.contains(['\n', '\r'])) {
        return Err(Error::other(
            "--execute requires a single-line --test or calibrated full_cmd",
        ));
    }
    let pins = Pins {
        target: target(&repo)?,
        config_hash: config_hash(&repo, &cfg),
        repo,
        policy: path,
        policy_hash,
    };
    if checkout(&pins.repo)?.1 != report.base {
        return Err(Error::other("HEAD changed while preparing improvement"));
    }
    pins.validate()?;
    Ok(Session {
        root: report.root.clone(),
        base: report.base.clone(),
        expires: now_unix() + policy.timeout_s,
        pins,
        policy,
        objective: if request.objective.trim().is_empty() {
            "Satisfy the assigned policy checks without weakening tests.".into()
        } else {
            request.objective.into()
        },
        test: test.into(),
        runner: request.runner.to_vec(),
        jobs: request.jobs,
        tasks: Vec::new(),
        hashes: Vec::new(),
        owners: Vec::new(),
        components: Vec::new(),
        contract_wave: false,
    })
}

// Assessment lists follow policy order. Count requirements, even when the
// router coalesces several into a single worker because their files overlap.
fn next_wave(
    objective: &str,
    policy: &Policy,
    checks: &Assessment,
    attempts: &mut BTreeMap<String, usize>,
    jobs: usize,
    last_evidence: &Path,
) -> Option<(backlog::Route, Vec<String>)> {
    let mut selected = Assessment::default();
    for check in &policy.checks {
        if check.preserve || !checks.failed.contains(&check.name) {
            continue;
        }
        let count = attempts.entry(check.name.clone()).or_default();
        let repairable = check.paths.iter().all(|p| policy.repair_paths.contains(p));
        if *count == 0 || (*count == 1 && repairable) {
            selected.failed.push(check.name.clone());
            *count += 1;
            if selected.failed.len() == jobs {
                break;
            }
        }
    }
    if selected.failed.is_empty() {
        return None;
    }
    // Deferred findings still connect files, but are not preservation requests.
    let mut route = backlog::route_with_filter(objective, policy, &selected, jobs, |c| {
        checks.passed.contains(&c.name) || selected.failed.contains(&c.name)
    });
    // Attach only explicitly shared diagnostics from the most recent
    // verified tree, and only to the worker retrying that requirement.
    for (task, paths) in route.tasks.iter_mut().zip(&route.owners) {
        let mut diagnostics = String::new();
        for (i, check) in policy.checks.iter().enumerate() {
            if check.feedback
                && attempts.get(&check.name) == Some(&2)
                && selected.failed.contains(&check.name)
                && check.paths.iter().all(|path| paths.contains(path))
                && diagnostics.len() < 4096
            {
                diagnostics.push_str(&feedback::for_check(last_evidence, i, &check.name));
            }
        }
        task.prompt.push_str(&diagnostics);
    }
    Some((route, selected.failed))
}

// With no failing requirements there is no queue wave to run the project
// gate. Check that same immutable commit before returning verified.
fn check_green_baseline(session: &Session) -> io::Result<()> {
    let repo = &session.pins.repo;
    let cfg = SwarmConfig::load_for_repo(repo)?;
    let ctx = RunContext::nested_check();
    ctx.configure_checks(repo, &session.root, cfg.as_ref(), None)?;
    let log = session.root.join("project.log");
    in_checkout(repo, &session.root, &session.base, |tree| {
        session.pins.validate()?;
        let timeout = gate_limit(&cfg, remaining(session.expires)?);
        if !crate::lifecycle::run_shell_check(tree, &session.test, &log, Some(timeout), &ctx)?
            || ctx.stopped()
        {
            return Err(Error::other(format!(
                "project gate failed or stopped, see {}",
                log.display()
            )));
        }
        remaining(session.expires)?;
        session.pins.validate()
    })
}

fn campaign(
    session: &mut Session,
    report: &mut Report,
    options: ImprovementOptions,
) -> io::Result<&'static str> {
    let ImprovementOptions {
        execute,
        max_rounds,
        max_cost_usd,
    } = options;
    report.policy_hash = Some(session.pins.policy_hash.clone());
    report.save("incomplete")?;
    let baseline = session.checks(&session.root, &session.base, true)?;
    report.checks = session.assess(&baseline, &session.base)?;
    remaining(session.expires)?;
    if !report.checks.errors.is_empty() {
        return Err(Error::other(format!(
            "baseline check error: {}",
            report.checks.errors.join(", ")
        )));
    }
    for check in &session.policy.checks {
        if check.preserve && report.checks.failed.contains(&check.name) {
            return Err(Error::other(format!(
                "preservation check {} already fails at baseline",
                check.name
            )));
        }
    }
    if !execute {
        return Ok("audit");
    }

    if report.checks.failed.is_empty() {
        check_green_baseline(session)?;
        return Ok("verified");
    }
    let jobs = session.jobs;
    let mut attempts = BTreeMap::new();
    let mut last_evidence = session.root.clone();
    while !report.checks.failed.is_empty() {
        if report.rounds == max_rounds {
            return Ok("limit");
        }
        let Some((route, dispatched_checks)) = next_wave(
            &session.objective,
            &session.policy,
            &report.checks,
            &mut attempts,
            jobs,
            &last_evidence,
        ) else {
            return Ok("stalled");
        };
        let attempt = if report.rounds == 0 {
            "run".to_owned()
        } else {
            format!("round-{}", report.rounds + 1)
        };
        let dir = session.root.join(&attempt);
        let tasks = session.assign_route(route);
        session.pin_tasks(&session.root.join(format!("{attempt}-tasks")), &tasks)?;
        session.jobs = tasks.len();
        session.save()?;
        let budget = max_cost_usd
            .zip(report.cost)
            .map(|(cap, spent)| cap - spent);
        if budget.is_some_and(|remaining| remaining <= 0.0) {
            return Err(Error::other(
                "campaign reached --max-cost-usd before the next wave",
            ));
        }
        report.rounds += 1;
        report.branch = session.branch();
        report.save("incomplete")?;
        let run = session.run_with_budget(&attempt, &report.tip, None, budget);
        let accounting =
            crate::autopilot::account_run(&mut report.cost, max_cost_usd, &dir, &session.pins.repo);
        run?;
        accounting?;

        let tip = session.validate_attempt(&dir)?;
        let manifest = load_run_manifest(&dir)?;
        if manifest.base != report.tip {
            return Err(Error::other(format!(
                "{attempt} did not start at {}",
                report.tip
            )));
        }
        let pending = load_resume_tasks(&dir, &manifest)?.has_pending();
        report.tip = tip;
        let previous = std::mem::take(&mut report.checks);
        let record = session.checks(&dir, &report.tip, false)?;
        if session.validate_attempt(&dir)? != report.tip {
            return Err(Error::other(format!("{attempt} tip changed during checks")));
        }
        last_evidence = dir;
        report.checks = session.assess(&record, &report.tip)?;
        report.history.push(obj([
            ("round", J::Num(report.rounds as f64)),
            ("tip", string(&report.tip)),
            ("paths", session.task_paths()),
            ("checks", strings(&dispatched_checks)),
            ("before", strings(&previous.failed)),
            ("after", strings(&report.checks.failed)),
            ("errors", strings(&report.checks.errors)),
        ]));
        report.save("incomplete")?;
        remaining(session.expires)?;
        if !report.checks.errors.is_empty() {
            return Err(Error::other(format!(
                "{attempt} check error: {}",
                report.checks.errors.join(", ")
            )));
        }
        if report
            .checks
            .failed
            .iter()
            .any(|name| previous.passed.contains(name))
        {
            return Ok("regressed");
        }
        if pending {
            return Ok("incomplete");
        }
        if report.checks.failed.len() >= previous.failed.len() {
            return Ok("stalled");
        }
    }
    Ok("verified")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(name: &str, paths: &[&str]) -> policy::Check {
        policy::Check {
            name: name.into(),
            paths: paths.iter().map(|p| p.to_string()).collect(),
            example: None,
            command: Some("private".into()),
            preserve: false,
            feedback: false,
        }
    }

    #[test]
    fn deferred_check_connects_active_files_without_consuming_an_attempt() {
        let policy = Policy {
            suite: None,
            work_paths: vec!["a".into(), "b".into(), "c".into()],
            repair_paths: vec![],
            timeout_s: 60,
            checks: vec![
                check("left", &["a"]),
                check("right", &["c"]),
                check("joint", &["a", "b", "c"]),
            ],
        };
        let mut checks = Assessment {
            failed: vec!["left".into(), "right".into(), "joint".into()],
            ..Assessment::default()
        };
        for passed in [false, true] {
            if passed {
                checks.passed.push(checks.failed.pop().unwrap());
            }
            let mut attempts = BTreeMap::new();
            let (wave, _) =
                next_wave("goal", &policy, &checks, &mut attempts, 2, Path::new(".")).unwrap();
            assert_eq!(wave.owners, [vec!["a", "c"]]);
            assert_eq!(wave.components, [vec![vec!["a", "c"]]]);
            assert!(!attempts.contains_key("joint"));
            let prompt = &wave.tasks[0].prompt;
            assert!(prompt.contains("Implement left"));
            assert!(prompt.contains("Implement right"));
            if passed {
                assert!(prompt.contains("Preserve joint"));
            } else {
                assert!(!prompt.contains("joint"));
            }
        }
    }

    #[test]
    fn deferred_failures_are_not_preserved_and_only_fully_scoped_checks_retry_once() {
        let policy = Policy {
            suite: None,
            work_paths: vec!["a".into(), "b".into()],
            repair_paths: vec!["a".into()],
            timeout_s: 60,
            checks: vec![
                check("first", &["a", "b"]),
                check("second", &["a"]),
                check("green", &["a"]),
            ],
        };
        let checks = Assessment {
            passed: vec!["green".into()],
            failed: vec!["first".into(), "second".into()],
            errors: vec![],
        };
        let mut attempts = BTreeMap::new();
        let mut wave = || next_wave("goal", &policy, &checks, &mut attempts, 1, Path::new("."));
        let (first, _) = wave().unwrap();
        let prompt = &first.tasks[0].prompt;
        assert!(prompt.contains("Implement first"));
        assert!(prompt.contains("Preserve green"));
        assert!(!prompt.contains("second"));
        for _ in 0..2 {
            let (next, _) = wave().unwrap();
            assert_eq!(next.owners, [vec!["a"]]);
            assert!(next.tasks[0].prompt.contains("Implement second"));
            assert!(!next.tasks[0].prompt.contains("first"));
        }
        assert!(wave().is_none());
    }
}
