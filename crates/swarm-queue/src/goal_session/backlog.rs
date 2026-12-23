//! Schedule the failing portion of a trusted acceptance suite. Each check
//! connects the files it covers, even if that check already passes. Keep each
//! connected component on one worker and balance components across workers.
use super::{goal, Assessment, Policy};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Route {
    pub tasks: Vec<goal::SlicedTask>,
    pub owners: Vec<Vec<String>>,
    /// Per-worker disjoint connected components of files, in `work_paths` order.
    pub components: Vec<Vec<Vec<String>>>,
}

pub(super) fn mapped(policy: &Policy) -> bool {
    policy.checks.iter().any(|c| !c.paths.is_empty())
}

pub(super) fn active(policy: &Policy, baseline: &Assessment) -> Vec<String> {
    active_within(policy, &baseline.failed, &policy.work_paths)
}

fn active_within(policy: &Policy, failed: &[String], allowed: &[String]) -> Vec<String> {
    let mut paths = BTreeSet::new();
    for c in &policy.checks {
        if failed.contains(&c.name) && c.paths.iter().all(|p| allowed.contains(p)) {
            paths.extend(&c.paths);
        }
    }
    allowed
        .iter()
        .filter(|p| paths.contains(p))
        .cloned()
        .collect()
}

#[derive(Default)]
struct Group {
    paths: BTreeSet<String>,
    weight: usize,
}

#[derive(Default)]
struct Bin {
    paths: BTreeSet<String>,
    components: Vec<Vec<String>>,
    weight: usize,
}

fn connected_groups(
    policy: &Policy,
    failed: &[String],
    active: &[String],
    in_prompt: impl Fn(&goal::policy::Check) -> bool,
) -> Vec<Group> {
    let mut groups = Vec::<Group>::new();
    for c in &policy.checks {
        // Keep inactive paths until all checks have joined their components.
        // Even a check with no active paths can link two preservation checks.
        let mut next = Group {
            paths: c.paths.iter().cloned().collect(),
            // Count each mapped prompt requirement and its example, with
            // extra effort for implementation or repair.
            weight: if in_prompt(c) && c.paths.iter().any(|p| active.contains(p)) {
                1 + usize::from(failed.contains(&c.name))
                    + c.example.as_ref().map_or(0, |s| s.len() / 160)
            } else {
                0
            },
        };
        if next.paths.is_empty() {
            continue;
        }
        // Existing groups are disjoint, so a single pass finds all neighbors.
        groups.retain_mut(|g| {
            if g.paths.is_disjoint(&next.paths) {
                return true;
            }
            next.paths.append(&mut g.paths);
            next.weight += g.weight;
            false
        });
        groups.push(next);
    }
    groups.retain_mut(|g| {
        g.paths.retain(|p| active.contains(p));
        g.weight += g.paths.len();
        !g.paths.is_empty()
    });
    groups.sort_by_key(|g| std::cmp::Reverse(g.weight));
    groups
}

fn pack_bins(groups: Vec<Group>, active: &[String], limit: usize) -> Vec<Bin> {
    let mut bins: Vec<Bin> = (0..limit.min(groups.len()))
        .map(|_| Bin::default())
        .collect();
    for group in groups {
        let component: Vec<String> = active
            .iter()
            .filter(|p| group.paths.contains(*p))
            .cloned()
            .collect();
        let bin = bins.iter_mut().min_by_key(|b| b.weight).unwrap();
        bin.paths.extend(component.iter().cloned());
        bin.components.push(component);
        bin.weight += group.weight;
    }
    bins
}

pub(super) fn route(
    objective: &str,
    policy: &Policy,
    baseline: &Assessment,
    limit: usize,
) -> Route {
    route_with_filter(objective, policy, baseline, limit, |_| true)
}

/// Filter prompt requirements and their weights without dropping connectivity.
pub(super) fn route_with_filter(
    objective: &str,
    policy: &Policy,
    baseline: &Assessment,
    limit: usize,
    in_prompt: impl Fn(&goal::policy::Check) -> bool,
) -> Route {
    let active = active(policy, baseline);
    let groups = connected_groups(policy, &baseline.failed, &active, &in_prompt);
    let bins = pack_bins(groups, &active, limit);
    let mut tasks = Vec::new();
    let mut owners = Vec::new();
    let mut components = Vec::new();
    for (i, bin) in bins.into_iter().enumerate() {
        let mut prompt = format!(
            "Project objective\n{objective}\n\nImplement only the assigned requirements below. Other changes are handled separately. Preserve existing behavior outside this assignment.\n"
        );
        for c in policy.checks.iter().filter(|c| in_prompt(c)) {
            if !c.paths.is_empty() && !c.paths.iter().any(|p| bin.paths.contains(p)) {
                continue;
            }
            let verb = if baseline.failed.contains(&c.name) {
                "Implement"
            } else {
                "Preserve"
            };
            prompt.push_str(&format!("- {verb} {}", c.name));
            if let Some(example) = &c.example {
                prompt.push_str(" · ");
                prompt.push_str(&example.replace('\n', "\n  "));
            }
            prompt.push('\n');
        }
        let paths: Vec<_> = active
            .iter()
            .filter(|p| bin.paths.contains(*p))
            .cloned()
            .collect();
        goal::routing::append_scope(&mut prompt, &paths);
        tasks.push(goal::SlicedTask {
            name: format!("checks-{}", i + 1),
            prompt,
            depends_on: Vec::new(),
            model: None,
        });
        owners.push(paths);
        components.push(bin.components);
    }
    Route {
        tasks,
        owners,
        components,
    }
}

/// Partition still-failing mapped checks into parallel repair workers, scoped
/// strictly to `repair_paths` and enriched with per-check and salvage feedback.
/// Returns `None` when an unmapped check failed or no repairable mapped files
/// remain, letting the caller fall back to a single-worker repair over
/// `repair_paths`.
pub(super) fn route_repair(
    objective: &str,
    policy: &Policy,
    results: &Assessment,
    tip: &str,
    limit: usize,
    check_feedback: &BTreeMap<String, String>,
    salvage_feedback: &BTreeMap<String, String>,
) -> Option<Route> {
    if !mapped(policy) || policy.repair_paths.is_empty() || limit == 0 {
        return None;
    }
    // An unmapped failing check (such as a project-wide preservation check)
    // has no file attribution, so keep repair in one worker over repair_paths.
    for c in &policy.checks {
        if results.failed.contains(&c.name) && c.paths.is_empty() {
            return None;
        }
    }
    let active = active_within(policy, &results.failed, &policy.repair_paths);
    if active.is_empty() {
        return None;
    }
    let groups = connected_groups(policy, &results.failed, &active, |_| true);
    if groups.is_empty() {
        return None;
    }
    let bins = pack_bins(groups, &active, limit);
    let mut tasks = Vec::new();
    let mut owners = Vec::new();
    let mut components = Vec::new();
    let action = "Correct the failed requirements";
    let instructions = "Passing requirements are already landed. Fix only the failing requirements below, preserve passing behavior, and do not weaken tests.";
    for (i, bin) in bins.into_iter().enumerate() {
        let mut prompt = format!(
            "{action} on the combined candidate at {tip}.\n\
             Project objective\n{objective}\n\n\
             {instructions}\n"
        );
        let mut diag = String::new();
        for c in &policy.checks {
            if !c.paths.is_empty() && !c.paths.iter().any(|p| bin.paths.contains(p)) {
                continue;
            }
            let failed = results.failed.contains(&c.name);
            let verb = if failed { "Fix" } else { "Preserve" };
            prompt.push_str(&format!("- {verb} {}", c.name));
            if let Some(example) = &c.example {
                prompt.push_str(" · ");
                prompt.push_str(&example.replace('\n', "\n  "));
            }
            prompt.push('\n');
            if failed {
                if let Some(fb) = check_feedback.get(&c.name) {
                    if !fb.is_empty() && diag.len() < 4096 {
                        diag.push_str(fb);
                    }
                }
            }
        }
        let mut seen_salvage = BTreeSet::new();
        for path in &bin.paths {
            if let Some(fb) = salvage_feedback.get(path) {
                if !fb.is_empty() && seen_salvage.insert(fb.as_str()) && diag.len() < 4096 {
                    diag.push_str(fb);
                }
            }
        }
        if !diag.is_empty() {
            prompt.push('\n');
            prompt.push_str(&diag);
        }
        let paths: Vec<_> = active
            .iter()
            .filter(|p| bin.paths.contains(*p))
            .cloned()
            .collect();
        goal::routing::append_scope(&mut prompt, &paths);
        tasks.push(goal::SlicedTask {
            name: format!("repair-{}", i + 1),
            prompt,
            depends_on: Vec::new(),
            model: None,
        });
        owners.push(paths);
        components.push(bin.components);
    }
    Some(Route {
        tasks,
        owners,
        components,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goal::policy::Check;

    fn check(name: &str, paths: &[&str]) -> Check {
        Check {
            name: name.into(),
            paths: paths.iter().map(|p| p.to_string()).collect(),
            command: Some("private probe".into()),
            example: None,
            preserve: false,
            feedback: false,
        }
    }

    #[test]
    fn autonomy_ownership_inactive_bridge_keeps_work_and_repair_scoped() {
        let policy = Policy {
            suite: None,
            checks: vec![
                check("first", &["a"]),
                check("last", &["c"]),
                check("left", &["a", "b"]),
                check("right", &["b", "c"]),
                check("unrelated", &["d"]),
            ],
            work_paths: vec!["c".into(), "b".into(), "a".into(), "d".into()],
            repair_paths: vec!["a".into(), "c".into()],
            timeout_s: 10,
        };
        let results = Assessment {
            failed: vec!["first".into(), "last".into()],
            passed: vec!["left".into(), "right".into(), "unrelated".into()],
            ..Assessment::default()
        };
        let work = route("goal", &policy, &results, 4);
        assert_eq!(work.owners, [vec!["c", "a"]]);
        assert_eq!(work.components, [vec![vec!["c", "a"]]]);
        assert!(work.tasks[0].prompt.ends_with("- c\n- a\n"));

        let repair = route_repair(
            "goal",
            &policy,
            &results,
            "tip",
            4,
            &BTreeMap::new(),
            &BTreeMap::from([("b".into(), "inactive feedback".into())]),
        )
        .unwrap();
        assert_eq!(repair.owners, [vec!["a", "c"]]);
        assert_eq!(repair.components, [vec![vec!["a", "c"]]]);
        assert!(repair.tasks[0].prompt.ends_with("- a\n- c\n"));
        for job in [work, repair] {
            assert_eq!(job.tasks.len(), 1);
            let prompt = &job.tasks[0].prompt;
            assert!(prompt.contains("Preserve left"));
            assert!(prompt.contains("Preserve right"));
            assert!(!prompt.contains("inactive feedback"));
            assert!(!prompt.contains("unrelated"));
        }
    }

    #[test]
    fn autonomy_ownership_balances_independent_jobs_deterministically() {
        let policy = Policy {
            suite: None,
            checks: vec![
                check("first", &["a"]),
                check("second", &["b"]),
                check("third", &["c"]),
                check("fourth", &["d"]),
                check("left", &["c", "x"]),
                check("right", &["d", "y"]),
                check("keep", &["x", "y"]),
            ],
            work_paths: "abcdxy".chars().map(|p| p.to_string()).collect(),
            repair_paths: vec![],
            timeout_s: 10,
        };
        let results = Assessment {
            failed: vec![
                "first".into(),
                "second".into(),
                "third".into(),
                "fourth".into(),
            ],
            passed: vec!["left".into(), "right".into(), "keep".into()],
            ..Assessment::default()
        };
        for _ in 0..2 {
            let jobs = route("goal", &policy, &results, 2);
            assert_eq!(jobs.owners, [vec!["c", "d"], vec!["a", "b"]]);
            assert_eq!(
                jobs.components,
                [vec![vec!["c", "d"]], vec![vec!["a"], vec!["b"]]]
            );
            assert!(jobs.tasks.iter().all(|t| t.depends_on.is_empty()));
        }
        assert_eq!(
            route("goal", &policy, &results, 4).owners,
            [vec!["c", "d"], vec!["a"], vec!["b"]]
        );
    }

    #[test]
    fn sharing_is_transitive_and_green_constraints_join_only_active_files() {
        let mut policy = Policy {
            suite: None,
            checks: vec![
                check("a", &["a"]),
                check("b", &["b", "c"]),
                check("c", &["d"]),
                check("d", &["e"]),
                check("bridge", &["a", "c", "f"]),
            ],
            work_paths: "abcdef".chars().map(|x| x.to_string()).collect(),
            repair_paths: vec![],
            timeout_s: 10,
        };
        let baseline = Assessment {
            failed: "abcd".chars().map(|x| x.to_string()).collect(),
            passed: vec!["bridge".into()],
            ..Assessment::default()
        };
        let r = route("goal", &policy, &baseline, 2);
        assert_eq!(r.owners, [vec!["a", "b", "c"], vec!["d", "e"]]);
        assert_eq!(
            r.components,
            [vec![vec!["a", "b", "c"]], vec![vec!["d"], vec!["e"]],]
        );
        assert!(r.tasks[0].prompt.contains("Preserve bridge"));
        assert!(!r.tasks[1].prompt.contains("bridge"));
        assert!(!r.tasks.iter().any(|t| t.prompt.contains("private probe")));
        assert_eq!(
            route("goal", &policy, &baseline, 1).owners,
            [vec!["a", "b", "c", "d", "e"]]
        );
        assert_eq!(route("goal", &policy, &baseline, 9).owners.len(), 3);
        policy.checks.push(check("join", &["b", "d"]));
        assert_eq!(
            route("goal", &policy, &baseline, 9).owners,
            [vec!["a", "b", "c", "d"], vec!["e"]]
        );
    }

    #[test]
    fn mapped_repair_routes_only_failing_components_with_targeted_feedback() {
        let policy = Policy {
            suite: None,
            checks: vec![
                check("a", &["a.py"]),
                check("b", &["b.py"]),
                check("c", &["c.py"]),
                Check {
                    name: "keep".into(),
                    paths: vec![],
                    command: Some("true".into()),
                    example: None,
                    preserve: true,
                    feedback: false,
                },
            ],
            work_paths: vec!["a.py".into(), "b.py".into(), "c.py".into()],
            repair_paths: vec!["a.py".into(), "b.py".into(), "c.py".into()],
            timeout_s: 10,
        };
        let results = Assessment {
            passed: vec!["b".into(), "keep".into()],
            failed: vec!["a".into(), "c".into()],
            ..Assessment::default()
        };
        let check_fb = BTreeMap::from([("a".into(), "ERR_A\n".into())]);
        let salvage_fb = BTreeMap::from([("c.py".into(), "SALVAGE_C\n".into())]);
        let r = route_repair(
            "goal",
            &policy,
            &results,
            "deadbeef",
            3,
            &check_fb,
            &salvage_fb,
        )
        .unwrap();
        assert_eq!(r.owners, [vec!["a.py"], vec!["c.py"]]);
        assert_eq!(r.components, [vec![vec!["a.py"]], vec![vec!["c.py"]]]);
        assert!(r.tasks[0].prompt.contains("Fix a"));
        assert!(r.tasks[0].prompt.contains("ERR_A"));
        assert!(!r.tasks[0].prompt.contains("SALVAGE_C"));
        assert!(!r.tasks[0].prompt.contains("b.py"));
        assert!(r.tasks[1].prompt.contains("Fix c"));
        assert!(r.tasks[1].prompt.contains("SALVAGE_C"));
        assert!(!r.tasks[1].prompt.contains("ERR_A"));

        // An unmapped preservation check failure falls back to None.
        let unmapped = Assessment {
            passed: vec!["b".into()],
            failed: vec!["a".into(), "keep".into()],
            ..Assessment::default()
        };
        assert!(route_repair(
            "goal",
            &policy,
            &unmapped,
            "deadbeef",
            3,
            &check_fb,
            &salvage_fb
        )
        .is_none());
    }
}
