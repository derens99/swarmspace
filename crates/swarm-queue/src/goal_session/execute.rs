//! Dispatch, continuation and repair. Read-only handoffs never need to launch a queue.
use super::*;

impl Session {
    fn run(&self, attempt: &str, base: &str, correction: Option<Correction<'_>>) -> io::Result<()> {
        self.run_with_budget(attempt, base, correction, None)
    }

    pub(super) fn run_with_budget(
        &self,
        attempt: &str,
        base: &str,
        correction: Option<Correction<'_>>,
        max_cost_usd: Option<f64>,
    ) -> io::Result<()> {
        let dir = self.root.join(attempt);
        remaining(self.expires)?;
        self.pins.validate()?;
        // Claim each attempt before any dispatch. If an interrupted or pruned
        // attempt loses its records, never silently fall back to an earlier one.
        fs::create_dir(dir.with_extension("started"))
            .map_err(|e| Error::other(format!("cannot reserve goal attempt {attempt}: {e}")))?;
        let branch = self.branch();
        let cfg = SwarmConfig::load_for_repo(&self.pins.repo)?;
        self.pins.validate()?;
        let (tasks, paths, owners, components, jobs) = match correction {
            Some(Correction::Single(prompt)) => {
                let task = self.root.join("correct.md");
                write_atomic(&task, prompt.as_bytes())?;
                (
                    vec![task.display().to_string()],
                    self.policy.repair_paths.clone(),
                    Vec::new(),
                    Vec::new(),
                    1,
                )
            }
            Some(Correction::Mapped(route)) => {
                let repair_dir = self.root.join("repair-tasks");
                let tasks = goal::write_sliced_tasks(&repair_dir, &route.tasks)?;
                let paths = route.owners.iter().flatten().cloned().collect();
                let jobs = self.jobs.min(tasks.len()).max(1);
                (tasks, paths, route.owners, route.components, jobs)
            }
            None => {
                let paths = if backlog::mapped(&self.policy) {
                    self.owners.iter().flatten().cloned().collect()
                } else {
                    self.policy.work_paths.clone()
                };
                (
                    self.tasks.clone(),
                    paths,
                    self.owners.clone(),
                    self.components.clone(),
                    self.jobs,
                )
            }
        };
        let mut ctx = RunContext::new(true, true);
        let limit = remaining(self.expires)?;
        ctx.goal = Some(Guard {
            pins: self.pins.clone(),
            branch: format!("refs/heads/{branch}"),
            base: base.into(),
            continuation: attempt != "run",
            mapped: backlog::mapped(&self.policy),
            paths,
            owners,
            components,
            retries: if attempt == "run-resume" {
                self.retries()?
            } else {
                Vec::new()
            },
            deadline: Instant::now() + limit,
        });
        let protect_mode = cfg
            .as_ref()
            .and_then(|c| c.protect.mode.parse().ok())
            .unwrap_or(ProtectMode::Identity);
        let gate_wrapper = cfg.as_ref().and_then(|c| c.gate.wrapper.clone());
        let assist = calibrated_assist(cfg.as_ref(), &self.pins.repo);
        let opts = apply_calibrated_config(
            RunOptions {
                repo: &self.pins.repo,
                branch: &branch,
                directory: &dir,
                test: &self.test,
                runner: &self.runner,
                tasks: &tasks,
                jobs: Some(jobs),
                max_cost_usd,
                timeout: Some(limit),
                test_timeout: Some(gate_limit(&cfg, limit)),
                gate_wrapper: gate_wrapper.as_deref(),
                protect_mode,
                protect: (protect_mode != ProtectMode::Identity).then_some("tests"),
                ..RunOptions::default()
            },
            cfg,
            &assist,
        );
        run_registry::register(&dir, &self.pins.repo, &branch)?;
        eprintln!("swarm: goal {} · {attempt} · {}", self.id(), dir.display());
        if attempt == "run-resume" {
            let parent = self.root.join("run");
            let manifest = load_run_manifest(&parent)?;
            let pending = load_resume_tasks(&parent, &manifest)?;
            if manifest.tasks != self.tasks
                || pending.paths != self.tasks
                || pending.snapshots.len() != self.tasks.len()
            {
                return Err(Error::other("goal task list changed"));
            }
            for (index, task) in self.tasks.iter().enumerate() {
                if digest(&user_task_snapshot_path(&parent, index, Path::new(task)))?
                    != self.hashes[index]
                {
                    return Err(Error::other(format!("goal task {task} changed")));
                }
            }
            crate::run::resume_with_context(opts, &parent, &manifest, &pending, &ctx)?;
        } else {
            crate::run_with_context(opts, &ctx)?;
        }
        if ctx.stopped() {
            return Err(Error::other(format!(
                "interrupted or timed out, inspect goal {}",
                self.id()
            )));
        }
        Ok(())
    }

    fn advance(&self, resumed: bool) -> io::Result<bool> {
        let mut dir = latest(&self.root);
        let mut can_resume = resumed;
        loop {
            let tip = self.validate_attempt(&dir)?;
            let run = load_run_disposition(&dir)?;
            let tasks = load_resume_tasks(&dir, &load_run_manifest(&dir)?)?;
            let mut failure = String::new();
            if tasks.has_pending() {
                if let Some(row) = run.rows.values().find(|r| {
                    matches!(
                        r.outcome.as_str(),
                        "protected" | "integration_error" | "quarantined"
                    )
                }) {
                    return Err(Error::other(format!(
                        "review {} {} before further work",
                        row.outcome, row.detail
                    )));
                }
                if can_resume && dir == self.root.join("run") {
                    self.run("run-resume", &tip, None)?;
                    dir = self.root.join("run-resume");
                    can_resume = false;
                    continue;
                }
                let Some(failures) = self.repairable_failures(&dir, &run, &tasks.completed) else {
                    eprintln!(
                        "swarm: unfinished goal {}. Inspect {} before continuing.",
                        self.id(),
                        dir.display()
                    );
                    return Ok(false);
                };
                for (index, outcome) in failures {
                    failure.push_str(&format!(
                        "\nagent-{} had outcome {outcome}. Its patch did not land.\n",
                        index + 1
                    ));
                    failure.push_str(&feedback::after_retry(
                        &self.root.join("run"),
                        &dir,
                        index,
                        outcome,
                    ));
                }
            }
            let proof = dir.join("goal-checks.json");
            let record = if proof.try_exists()? {
                read_json(&proof)?
            } else {
                self.checks(&dir, &tip, false)?
            };
            let results = self.assess(&record, &tip)?;
            self.validate_attempt(&dir)?;
            if !results.errors.is_empty() {
                return Err(Error::other(format!(
                    "goal check error: {}. Inspect {}",
                    results.errors.join(", "),
                    dir.display()
                )));
            }
            if results.failed.is_empty() {
                if tasks.has_pending() {
                    eprintln!(
                        "swarm: checks passed but tasks remain unfinished in {}",
                        dir.display()
                    );
                    return Ok(false);
                }
                eprintln!(
                    "swarm: verified goal {} at {tip}. Review {} with git diff {} {tip}",
                    self.id(),
                    self.branch(),
                    self.base
                );
                return Ok(true);
            }
            if self.policy.repair_paths.is_empty() || dir == self.root.join("repair") {
                eprintln!(
                    "swarm: failed goal checks: {}. No further repair authorized. See {}",
                    results.failed.join(", "),
                    dir.display()
                );
                return Ok(false);
            }
            let mut check_feedback = BTreeMap::new();
            for (i, check) in self.policy.checks.iter().enumerate() {
                if check.feedback && results.failed.contains(&check.name) {
                    let fb = feedback::for_check(&dir, i, &check.name);
                    if !fb.is_empty() {
                        if failure.len() < 4096 {
                            failure.push_str(&fb);
                        }
                        check_feedback.insert(check.name.clone(), fb);
                    }
                }
            }
            let mut salvage_feedback = BTreeMap::new();
            for (agent, row) in &run.rows {
                if row.resolution == "salvaged" {
                    if let (Some(num), Some(dropped)) = (
                        agent
                            .strip_prefix("agent-")
                            .and_then(|s| s.parse::<usize>().ok()),
                        row.detail.split("; dropped: ").nth(1),
                    ) {
                        let fb = feedback::for_retry(&dir, num.saturating_sub(1), "tests_failed");
                        if !fb.is_empty() {
                            for path in dropped.split(", ").filter(|p| !p.is_empty()) {
                                salvage_feedback.insert(path.to_owned(), fb.clone());
                            }
                        }
                    }
                }
            }
            if let Some(route) = backlog::route_repair(
                &self.objective,
                &self.policy,
                &results,
                &tip,
                self.jobs,
                &check_feedback,
                &salvage_feedback,
            ) {
                self.run("repair", &tip, Some(Correction::Mapped(route)))?;
            } else {
                let prompt = format!(
                    "---\nname: correct-goal\n---\nCorrect the failed combined result at {tip}.\n\
                     Goal: {}\n{}\nFailed checks: {}\nKeep passing: {}\n\
                     Edit only these exact files: {}\nPreserve unrelated behavior. Do not weaken tests or change policy.\n{failure}\n",
                    self.objective, self.examples(), results.failed.join(", "),
                    results.passed.join(", "), self.policy.repair_paths.join(", ")
                );
                self.run("repair", &tip, Some(Correction::Single(&prompt)))?;
            }
            dir = self.root.join("repair");
        }
    }
}

pub fn start(request: Request<'_>) -> io::Result<bool> {
    start_with_options(request, GoalSessionOptions::default())
}

pub fn start_with_options(request: Request<'_>, options: GoalSessionOptions) -> io::Result<bool> {
    let (repo, base) = checkout(request.repo)?;
    let policy_path = request
        .policy
        .canonicalize()
        .map_err(|e| Error::other(format!("--policy {}: {e}", request.policy.display())))?;
    let policy_hash = digest(&policy_path)?;
    let policy = policy::load(request.policy, &repo)?;
    let config = SwarmConfig::load_for_repo(&repo)?;
    let auto_route =
        options.auto_route || config.as_ref().is_some_and(|c| c.profile.static_routing);
    let pins = Pins {
        target: target(&repo)?,
        policy: policy_path,
        policy_hash,
        config_hash: config_hash(&repo, &config),
        repo,
    };
    pins.validate()?;
    if request.test.trim().is_empty()
        || request.test.contains(['\n', '\r'])
        || request.objective.trim().is_empty()
    {
        return Err(Error::other(
            "goal and single-line test command must be nonempty",
        ));
    }
    if backlog::mapped(&policy) {
        if request.jobs == 0 || request.max_tasks == Some(0) {
            return Err(Error::other(
                "check paths require positive --jobs and --max-tasks",
            ));
        }
        if options.contract_first {
            return Err(Error::other("--contract-first cannot override check paths"));
        }
    } else if !(1..=2).contains(&request.jobs) {
        return Err(Error::other("goal --policy requires --jobs 1 or 2"));
    }
    // Before the baseline checks and the planner, not after them.
    if let Some(out) = request.out_dir.filter(|out| out.symlink_metadata().is_ok()) {
        return Err(Error::other(format!(
            "--out-dir {} must be new: it already exists",
            out.display()
        )));
    }
    let home = home();
    fs::create_dir_all(&home)?;
    let home = home.canonicalize()?;
    if home.starts_with(&pins.repo) {
        return Err(Error::other("keep SWARM_HOME outside the goal checkout"));
    }
    let root = home.join(format!("goal-{}-{}", now_unix(), std::process::id()));
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let _lock = try_lock_slot(&root)?.ok_or_else(|| Error::other("goal already active"))?;
    let expires = now_unix() + policy.timeout_s;
    let mut session = Session {
        root,
        pins,
        policy,
        base,
        objective: request.objective.to_owned(),
        test: request.test.to_owned(),
        runner: request.runner.to_vec(),
        jobs: request.jobs,
        expires,
        tasks: Vec::new(),
        hashes: Vec::new(),
        owners: Vec::new(),
        components: Vec::new(),
        contract_wave: false,
    };
    eprintln!(
        "swarm: session {} in {}",
        session.id(),
        session.root.display()
    );
    let record = session.checks(&session.root, &session.base, true)?;
    let baseline = session.assess(&record, &session.base)?;
    if !baseline.errors.is_empty() {
        return Err(Error::other(format!(
            "baseline check error: {}",
            baseline.errors.join(", ")
        )));
    }
    for check in &session.policy.checks {
        if check.preserve && baseline.failed.contains(&check.name) {
            return Err(Error::other(format!(
                "preservation check {} already fails at baseline",
                check.name
            )));
        }
    }
    let plan_dir = session.root.join("tasks");
    let tasks = if baseline.failed.is_empty() {
        // Use the ordinary baseline gate and publication record without calling a model.
        session.runner = vec!["/usr/bin/true".into()];
        vec![goal::SlicedTask {
            name: "already-satisfied".into(),
            depends_on: Vec::new(),
            model: None,
            prompt: "Goal checks already pass.".into(),
        }]
    } else if backlog::mapped(&session.policy) {
        let limit = request.max_tasks.unwrap_or(session.jobs).min(session.jobs);
        let route = backlog::route(&session.objective, &session.policy, &baseline, limit);
        session.assign_route(route)
    } else if !session.policy.work_paths.is_empty() {
        let paths = &session.policy.work_paths;
        let spec = format!(
            "{}\n\nProject checks\n{}",
            session.objective,
            session.examples()
        );
        if auto_route && paths.len() >= 2 && request.max_tasks != Some(1) {
            let default_parts = if options.contract_first {
                2
            } else {
                request.jobs
            };
            let max_parts = request.max_tasks.unwrap_or(default_parts).min(2);
            if max_parts <= 1 {
                let (tasks, owners) = goal::routing::route(&spec, paths, Vec::new());
                session.owners = owners;
                tasks
            } else {
                // Zero-token static structural routing on bounded work_paths.
                let report =
                    in_checkout(&session.pins.repo, &session.root, &session.base, |tree| {
                        Ok(crate::adaptive::analyze_static_routing(
                            tree,
                            &spec,
                            paths,
                            max_parts,
                            options.contract_first,
                            None,
                        ))
                    })?;
                match report.decision {
                    crate::adaptive::StaticRouting::SingleWorker { .. } => {
                        let (tasks, owners) = goal::routing::route(&spec, paths, Vec::new());
                        session.owners = owners;
                        tasks
                    }
                    crate::adaptive::StaticRouting::StaticParallel { groups, .. } => {
                        let planned = crate::adaptive::build_static_tasks(&spec, &groups);
                        let (tasks, owners) = goal::routing::route(&spec, paths, planned);
                        if options.contract_first && tasks.len() >= 2 {
                            let mut wrapped =
                                crate::contract::wrap_tasks_with_contract_wave(&spec, paths, tasks);
                            append_contract_scope(&mut wrapped[0], paths);
                            let mut all_owners = Vec::with_capacity(owners.len() + 1);
                            all_owners.push(paths.clone());
                            all_owners.extend(owners);
                            session.owners = all_owners;
                            session.contract_wave = true;
                            wrapped
                        } else {
                            session.owners = owners;
                            tasks
                        }
                    }
                    crate::adaptive::StaticRouting::ContractFirstParallel {
                        hub_files,
                        groups,
                        ..
                    } => {
                        let remaining_files: Vec<String> =
                            groups.iter().flatten().cloned().collect();
                        if hub_files.is_empty() || remaining_files.is_empty() {
                            let (tasks, owners) = goal::routing::route(&spec, paths, Vec::new());
                            session.owners = owners;
                            tasks
                        } else {
                            let wave1_planned = if groups.len() == 2 {
                                crate::adaptive::build_static_tasks(&spec, &groups)
                            } else {
                                Vec::new()
                            };
                            let (wave1_tasks, wave1_owners) =
                                goal::routing::route(&spec, &remaining_files, wave1_planned);
                            let mut wrapped = crate::contract::wrap_tasks_with_contract_wave(
                                &spec,
                                &hub_files,
                                wave1_tasks,
                            );
                            append_contract_scope(&mut wrapped[0], &hub_files);
                            let mut all_owners = Vec::with_capacity(wave1_owners.len() + 1);
                            all_owners.push(hub_files);
                            all_owners.extend(wave1_owners);
                            session.owners = all_owners;
                            session.contract_wave = true;
                            wrapped
                        }
                    }
                }
            }
        } else {
            let planned = if paths.len() == 1 || request.max_tasks.unwrap_or(1) == 1 {
                Vec::new()
            } else {
                in_checkout(&session.pins.repo, &session.root, &session.base, |tree| {
                    goal::plan_scoped(
                        tree,
                        &spec,
                        paths,
                        &session.runner,
                        remaining(expires)?,
                        &RunContext::new(true, true),
                    )
                })?
            };
            let (tasks, owners) = goal::routing::route(&spec, paths, planned);
            if options.contract_first && tasks.len() >= 2 {
                let mut wrapped =
                    crate::contract::wrap_tasks_with_contract_wave(&spec, paths, tasks);
                append_contract_scope(&mut wrapped[0], paths);
                let mut all_owners = Vec::with_capacity(owners.len() + 1);
                all_owners.push(paths.clone());
                all_owners.extend(owners);
                session.owners = all_owners;
                session.contract_wave = true;
                wrapped
            } else {
                session.owners = owners;
                tasks
            }
        }
    } else {
        let spec = format!(
            "{}\n\nProject checks\n{}\nCover each with concrete examples. Preserve existing behavior.",
            session.objective,session.examples()
        );
        let mut tasks = in_checkout(&session.pins.repo, &session.root, &session.base, |tree| {
            let ctx = RunContext::new(true, true);
            let plan = goal::slice_goal_in_tree_with_options(
                tree,
                &spec,
                &session.runner,
                &plan_dir,
                request.max_tasks.unwrap_or(6),
                remaining(expires)?,
                &ctx,
                goal::GoalSliceOptions {
                    model: None,
                    auto_route,
                    contract_first: options.contract_first,
                },
            )?;
            Ok(plan.tasks)
        })?;
        for task in &mut tasks {
            task.model = None;
        }
        tasks
    };
    if !session.policy.work_paths.is_empty() && session.owners.is_empty() {
        session.owners.push(session.policy.work_paths.clone());
    }
    if backlog::mapped(&session.policy) {
        session.jobs = session.jobs.min(tasks.len());
    }
    session.pin_tasks(&plan_dir, &tasks)?;
    if let Some(out) = request.out_dir {
        fs::create_dir(out)
            .map_err(|e| Error::other(format!("--out-dir {} must be new: {e}", out.display())))?;
        goal::write_sliced_tasks(out, &tasks)?;
    }
    session.save()?;
    session.run("run", &session.base, None)?;
    let result = session.advance(false);
    drop(_lock);
    if request.json {
        if let Some(h) = handoff(&session.root) {
            println!("{}", h.to_json_string());
        }
    }
    result
}

pub fn resume(input: &Path) -> io::Result<bool> {
    let root = session_root(input)
        .ok_or_else(|| Error::other(format!("not a local goal: {}", input.display())))?;
    let _lock = try_lock_slot(&root)?
        .ok_or_else(|| Error::other(format!("goal {} is active", root.display())))?;
    let session = Session::load(&root)?;
    session.advance(true)
}
