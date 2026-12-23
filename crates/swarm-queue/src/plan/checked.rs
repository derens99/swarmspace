//! Compile trusted, individually checked requests to ordinary queue tasks.
use super::{json_array, json_string, json_strings, task_mentions, tracked_files};
use crate::dag::{parse_task_file, TaskDag};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

#[derive(Default)]
struct Group {
    members: Vec<usize>,
    dependencies: BTreeSet<usize>,
    weight: usize,
}

// Reserve space for each example, its check and the extra navigation when
// crossing files. These are deterministic estimates, not token predictions.
const CAPACITY: usize = 6;
// A direct dependency can save a second dispatch. Allow two four-unit
// modules to share a worker without raising the independent packing limit.
const PAIR_CAPACITY: usize = 8;

fn weight(body: &str, check: &str) -> usize {
    1 + body.len() / 640 + check.len() / 1024
}

/// First keep related edits together. Contract only toward the most recent
/// predecessor or later, so every remaining dependency points backwards.
fn partition(dag: &TaskDag, targets: &[Option<String>], weights: &[usize]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut owner = vec![0; targets.len()];
    let mut latest = BTreeMap::new();
    for i in dag.waves().into_iter().flatten() {
        let deps = dag
            .dependencies_of(i)
            .iter()
            .map(|&d| owner[d])
            .collect::<BTreeSet<_>>();
        let floor = deps.last().copied().unwrap_or(0);
        let at = targets[i]
            .as_ref()
            .and_then(|path| latest.get(path).copied())
            .filter(|&at: &usize| at >= floor && groups[at].weight + weights[i] <= CAPACITY)
            .unwrap_or_else(|| {
                groups.push(Group::default());
                groups.len() - 1
            });
        if let Some(path) = &targets[i] {
            latest.insert(path, at);
        }
        owner[i] = at;
        groups[at].members.push(i);
        groups[at]
            .dependencies
            .extend(deps.into_iter().filter(|&d| d != at));
        groups[at].weight += weights[i];
    }
    balance(groups, targets)
}

/// Pair a prerequisite with its sole consumer only when that consumer has
/// no other prerequisites. Moving it to the earlier slot cannot introduce
/// a cycle or delay another consumer. Keep both out of independent packing.
fn balance(mut groups: Vec<Group>, targets: &[Option<String>]) -> Vec<Group> {
    let mut counts = BTreeMap::new();
    let mut consumers = vec![0; groups.len()];
    for g in &groups {
        if let Some(path) = &targets[g.members[0]] {
            *counts.entry(path).or_insert(0) += 1;
        }
        for &parent in &g.dependencies {
            consumers[parent] += 1;
        }
    }
    let whole_file = |g: &Group| {
        targets[g.members[0]]
            .as_ref()
            .is_some_and(|p| counts[p] == 1)
    };
    let can_pair = |g: &Group| g.weight <= CAPACITY && whole_file(g);
    let mut owner: Vec<_> = (0..groups.len()).collect();
    for child in 0..groups.len() {
        let (earlier, rest) = groups.split_at_mut(child);
        let next = &mut rest[0];
        if next.dependencies.len() != 1 || !can_pair(next) {
            continue;
        }
        let parent = *next.dependencies.first().unwrap();
        if owner[parent] != parent || consumers[parent] != 1 {
            continue;
        }
        let prev = &mut earlier[parent];
        if can_pair(prev) && prev.weight + next.weight <= PAIR_CAPACITY {
            prev.members.append(&mut next.members);
            prev.weight += next.weight;
            owner[child] = parent;
        }
    }
    let mut candidates = Vec::new();
    for (id, g) in groups.iter_mut().enumerate() {
        if consumers[id] == 0 && g.dependencies.is_empty() && g.weight < CAPACITY && whole_file(g) {
            candidates.push((id, std::mem::take(g)));
        }
    }
    // Longest jobs first, with a one-unit cost per additional file.
    candidates.sort_by_key(|(_, g)| std::cmp::Reverse(g.weight));
    let load: usize = candidates.iter().map(|(_, g)| g.weight + 1).sum();
    let width = load.div_ceil(CAPACITY + 1);
    let mut bins: Vec<usize> = Vec::new();
    for (id, g) in candidates {
        let dest = bins
            .iter()
            .copied()
            .filter(|&b| groups[b].weight + g.weight < CAPACITY)
            .min_by_key(|&b| groups[b].weight);
        if let Some(b) = dest.filter(|_| bins.len() >= width) {
            groups[b].weight += g.weight + 1;
            groups[b].members.extend(g.members);
        } else {
            bins.push(id);
            groups[id] = g;
        }
    }
    let mut remap = vec![0; groups.len()];
    let mut out = Vec::new();
    for (id, mut g) in groups.into_iter().enumerate() {
        if !g.members.is_empty() {
            remap[id] = out.len();
            g.dependencies = g.dependencies.iter().map(|&d| remap[owner[d]]).collect();
            out.push(g);
        }
    }
    out
}

// A filename in a code example (for instance a test input) need not
// describe another edit. Only infer targets from prose and inline paths.
fn prose(body: &str) -> String {
    let mut fenced = false;
    let mut text = String::new();
    for line in body.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        } else if !fenced {
            text.push_str(line);
            text.push('\n');
        }
    }
    if fenced {
        String::new()
    } else {
        text
    }
}

pub(crate) fn checked_targets(tracked: &BTreeSet<String>, body: &str) -> Vec<String> {
    let mentions = task_mentions(tracked, &prose(body));
    mentions
        .changed
        .into_iter()
        .chain(mentions.referenced)
        .filter(|p| tracked.contains(p))
        .take(8)
        .collect()
}

fn supported_header(raw: &str) -> bool {
    let mut keys = BTreeSet::new();
    for line in raw.lines().skip(1).take_while(|s| s.trim_end() != "---") {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('-') {
            continue;
        }
        let Some((key, _)) = line.split_once(':') else {
            return false;
        };
        let key = key.trim();
        if !matches!(key, "name" | "depends_on" | "accept") || !keys.insert(key) {
            return false;
        }
    }
    true
}

/// Write only to a new directory. Never forward worker/permission overrides
/// to a different task or silently discard per-task budgets.
pub fn group_checked(repo: &Path, paths: &[String], out: &Path, json: bool) -> io::Result<String> {
    let tracked = tracked_files(repo)?;
    let mut metas = vec![];
    let mut bodies = vec![];
    let mut targets = vec![];
    let mut names = BTreeSet::new();
    for path in paths {
        let raw = crate::worker_git::read_text_no_follow(Path::new(path))
            .map_err(|e| io::Error::other(format!("reading task {path}: {e}")))?;
        let (meta, body) = parse_task_file(&raw, path);
        let name = meta.name.as_deref().unwrap_or_default();
        if meta.accept.is_none()
            || !supported_header(&raw)
            || !path.ends_with(".md")
            || name.is_empty()
            || !names.insert(name.to_owned())
        {
            return Err(io::Error::other(format!("--group-checked requires uniquely named .md tasks with accept: and only optional name: and depends_on: in {path}")));
        }
        let mentions = task_mentions(&tracked, &prose(&body));
        let mut files = mentions.changed.into_iter();
        let target = files.next().filter(|p| {
            tracked.contains(p) && files.next().is_none() && mentions.ambiguous.is_empty()
        });
        targets.push(target);
        metas.push(meta);
        bodies.push(body);
    }
    let dag = TaskDag::from_metas(&metas, paths).map_err(io::Error::other)?;
    let sizes = bodies
        .iter()
        .zip(&metas)
        .map(|(body, meta)| weight(body, meta.accept.as_deref().unwrap()))
        .collect::<Vec<_>>();
    let groups = partition(&dag, &targets, &sizes);
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(out)
        .map_err(|e| io::Error::other(format!("--group-checked {}: {e}", out.display())))?;
    let mut rows = vec![];
    for (index, group) in groups.iter().enumerate() {
        let id = format!("group-{}", index + 1);
        let file = out.join(format!("{id}.md"));
        let names: Vec<_> = group
            .members
            .iter()
            .map(|&i| metas[i].name.clone().unwrap())
            .collect();
        let needs = group
            .dependencies
            .iter()
            .map(|i| format!("group-{}", i + 1))
            .collect::<Vec<_>>();
        // Each check has its own shell, including commands containing || or exit.
        let checks = group
            .members
            .iter()
            .map(|&i| {
                format!(
                    "sh -c {}",
                    crate::assist::sh_quote(metas[i].accept.as_ref().unwrap())
                )
            })
            .collect::<Vec<_>>()
            .join(" && ");
        let body = group
            .members
            .iter()
            .map(|&i| bodies[i].as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let task = format!(
            "---\nname: {id}\ndepends_on: [{}]\naccept: {checks}\n---\n{body}",
            needs.join(", ")
        );
        swarm_workspace::write_atomic(&file, task.as_bytes())?;
        rows.push(if json {
            format!(
                r#"{{"file":{},"members":{},"depends_on":{}}}"#,
                json_string(&file.to_string_lossy()),
                json_strings(&names),
                json_strings(&needs)
            )
        } else {
            format!("{}  {}", file.display(), names.join(", "))
        });
    }
    Ok(if json {
        json_array(rows)
    } else {
        rows.join("\n")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dag::TaskMeta;

    fn plan(paths: &[&str], weights: &[usize], edges: &[(usize, usize)]) -> Vec<Group> {
        let names = (0..paths.len())
            .map(|i| format!("task-{i}"))
            .collect::<Vec<_>>();
        let mut metas = names
            .iter()
            .map(|n| TaskMeta {
                name: Some(n.clone()),
                ..TaskMeta::default()
            })
            .collect::<Vec<_>>();
        for &(from, to) in edges {
            metas[to].depends_on.push(names[from].clone());
        }
        let targets = paths
            .iter()
            .map(|p| (!p.is_empty()).then(|| p.to_string()))
            .collect::<Vec<_>>();
        partition(
            &TaskDag::from_metas(&metas, &names).unwrap(),
            &targets,
            weights,
        )
    }

    #[test]
    fn work_estimates_change_width_without_splitting_small_file_clusters() {
        let paths = ["a", "b", "a", "c", "a", "b", "a", "c"];
        let small = plan(&paths, &[weight("short", "true"); 8], &[]);
        assert_eq!(small.len(), 2);
        assert_eq!(small[0].members, [0, 2, 4, 6]);
        assert_eq!(small[1].members, [1, 5, 3, 7]);
        let heavy = weight(&"x".repeat(1280), &"x".repeat(1024));
        assert_eq!(plan(&paths, &[heavy; 8], &[]).len(), 8);
        let split = plan(&["a"; 7], &[1; 7], &[]);
        assert_eq!(split.len(), 2);
        assert_eq!(split[0].members.len(), 6);
        assert_eq!(split[1].members, [6]);
    }

    #[test]
    fn balancing_rewrites_external_edges_and_leaves_unknown_targets_alone() {
        let groups = plan(&["a", "b", "c", "", "d", "c"], &[1; 6], &[(2, 4), (4, 5)]);
        assert_eq!(groups.len(), 5);
        assert_eq!(groups[0].members, [0, 1]);
        assert_eq!(groups[2].members, [3]);
        assert_eq!(groups[3].dependencies, BTreeSet::from([1]));
        assert_eq!(groups[4].dependencies, BTreeSet::from([3]));
    }

    #[test]
    fn pairs_complete_modules_in_dependency_order_and_remaps_the_next_pair() {
        let groups = plan(
            &["b", "a", "c", "d", "a", "b"],
            &[1; 6],
            &[(1, 0), (4, 0), (1, 5), (4, 5), (0, 2), (5, 2), (2, 3)],
        );
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].members, [1, 4, 0, 5]);
        assert_eq!(groups[1].members, [2, 3]);
        assert_eq!(groups[1].dependencies, BTreeSet::from([0]));
        let paths = ["a", "a", "a", "a", "b", "b", "b", "b"];
        let edges: Vec<_> = (0..4).flat_map(|a| (4..8).map(move |b| (a, b))).collect();
        assert_eq!(plan(&paths, &[1; 8], &edges)[0].members.len(), 8);
        assert_eq!(plan(&paths, &[2, 1, 1, 1, 1, 1, 1, 1], &edges).len(), 2);
    }

    #[test]
    fn no_pair_across_forks_joins_split_or_unknown_files() {
        let diamond = plan(
            &["a", "b", "c", "d"],
            &[1; 4],
            &[(0, 1), (0, 2), (1, 3), (2, 3)],
        );
        assert_eq!(diamond.len(), 4);
        assert_eq!(diamond[3].dependencies, BTreeSet::from([1, 2]));
        assert_eq!(plan(&["a", ""], &[1; 2], &[(0, 1)]).len(), 2);
        assert_eq!(plan(&["a", "b"], &[7, 1], &[(0, 1)]).len(), 2);
        assert_eq!(plan(&["a", "b"], &[1, 7], &[(0, 1)]).len(), 2);
        assert_eq!(plan(&["a", "a", "b"], &[5, 2, 1], &[(1, 2)]).len(), 3);
        assert_eq!(
            plan(&["a", "b", "b"], &[1, 5, 2], &[(0, 1), (0, 2)]).len(),
            3
        );
    }

    #[test]
    fn every_small_dag_keeps_each_task_once_and_every_edge_in_order() {
        // Enumerate all edge subsets in one topological order. Repeated
        // paths exercise same-file grouping before cross-file contraction.
        let possible: Vec<_> = (0..5).flat_map(|b| (0..b).map(move |a| (a, b))).collect();
        for mask in 0..1 << possible.len() {
            let edges: Vec<_> = possible
                .iter()
                .enumerate()
                .filter_map(|(bit, &edge)| (mask & (1 << bit) != 0).then_some(edge))
                .collect();
            for paths in [["a", "b", "c", "d", "e"], ["a", "b", "a", "", "c"]] {
                let groups = plan(&paths, &[1; 5], &edges);
                let mut positions = [None; 5];
                for (id, group) in groups.iter().enumerate() {
                    for (rank, &task) in group.members.iter().enumerate() {
                        assert!(positions[task].replace((id, rank)).is_none());
                    }
                }
                let positions = positions.map(Option::unwrap);
                let mut external = vec![BTreeSet::new(); groups.len()];
                for &(a, b) in &edges {
                    assert!(positions[a] < positions[b]);
                    if positions[a].0 != positions[b].0 {
                        external[positions[b].0].insert(positions[a].0);
                    }
                }
                for (group, expected) in groups.iter().zip(external) {
                    assert_eq!(group.dependencies, expected);
                }
            }
        }
    }
}
