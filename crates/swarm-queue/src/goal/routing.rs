//! Conservative routing of planner tasks to trusted file scopes.

use super::SlicedTask;
use std::collections::BTreeSet;

/// Keep a planner split only when its two tasks claim a complete, disjoint
/// partition of the trusted file list.
pub(crate) fn route(
    objective: &str,
    allowed: &[String],
    mut planned: Vec<SlicedTask>,
) -> (Vec<SlicedTask>, Vec<Vec<String>>) {
    let scopes = match partition(allowed, &planned) {
        Some(scopes) => scopes,
        None => {
            planned = vec![SlicedTask {
                name: "direct".to_owned(),
                depends_on: Vec::new(),
                model: None,
                prompt: objective.to_owned(),
            }];
            vec![allowed.to_vec()]
        }
    };
    let split = planned.len() == 2;
    for (task, paths) in planned.iter_mut().zip(&scopes) {
        task.model = None;
        if split {
            task.prompt = format!(
                "Implement only your assigned part of this goal. Another worker owns the remaining files.\n\n{objective}\n\nAssignment\n{}",
                task.prompt
            );
        }
        task.prompt.push_str(
            "\n\nRead the relevant definitions together. Keep the patch focused. \
            Check every stated rule, including boundary cases beyond the examples. \
            Report the result briefly.",
        );
        append_scope(&mut task.prompt, paths);
    }
    (planned, scopes)
}

fn partition(allowed: &[String], planned: &[SlicedTask]) -> Option<Vec<Vec<String>>> {
    if planned.len() != 2 || planned.iter().any(|task| !task.depends_on.is_empty()) {
        return None;
    }
    let mut remaining: BTreeSet<_> = allowed.iter().map(String::as_str).collect();
    let mut scopes = Vec::new();
    for task in planned {
        let files = target_files(&task.prompt)?;
        // Removing once catches both duplicate claims and unknown paths.
        if !files.iter().all(|file| remaining.remove(file.as_str())) {
            return None;
        }
        scopes.push(files);
    }
    remaining.is_empty().then_some(scopes)
}

pub(crate) fn append_scope(prompt: &mut String, paths: &[String]) {
    prompt.push_str("\n\nEdit scope (exact files):\n");
    for path in paths {
        prompt.push_str("- ");
        prompt.push_str(path);
        prompt.push('\n');
    }
}

/// Read one plain Target files section, ignoring fenced code blocks.
fn target_files(prompt: &str) -> Option<Vec<String>> {
    let mut in_fence: Option<(char, usize)> = None;
    let mut found = false;
    let mut reading = false;
    let mut paths = Vec::new();
    for line in prompt.lines() {
        let trimmed = line.trim();
        if let Some((mark, len)) = in_fence {
            let run = trimmed.chars().take_while(|&c| c == mark).count();
            if run >= len && trimmed[run..].trim().is_empty() {
                in_fence = None;
            }
            continue;
        }
        if let Some(mark) = trimmed.chars().next().filter(|c| matches!(c, '`' | '~')) {
            let len = trimmed.chars().take_while(|&c| c == mark).count();
            if len >= 3 {
                in_fence = Some((mark, len));
                continue;
            }
        }
        if trimmed == "Target files:" {
            if found {
                return None;
            }
            found = true;
            reading = true;
            continue;
        }
        if reading {
            if trimmed.is_empty() {
                continue;
            }
            if let Some(value) = trimmed.strip_prefix("- ") {
                let path = unquote_path(value.trim())?;
                if path.is_empty() || path.contains('`') {
                    return None;
                }
                paths.push(path.to_owned());
            } else {
                reading = false;
            }
        }
    }
    (!paths.is_empty() && in_fence.is_none()).then_some(paths)
}

fn unquote_path(value: &str) -> Option<&str> {
    if value.starts_with('`') || value.ends_with('`') {
        (value.len() >= 2 && value.starts_with('`') && value.ends_with('`'))
            .then(|| &value[1..value.len() - 1])
    } else {
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(prompt: &str, depends_on: &[&str], model: Option<&str>) -> SlicedTask {
        SlicedTask {
            name: "task".into(),
            depends_on: depends_on.iter().map(|s| (*s).into()).collect(),
            model: model.map(str::to_owned),
            prompt: prompt.into(),
        }
    }

    #[test]
    fn routes_exact_independent_partition_and_removes_models() {
        let allowed = vec!["a.rs".into(), "b.rs".into()];
        let planned = vec![
            task("Do A\n\nTarget files:\n- `a.rs`", &[], Some("override")),
            task("Do B\n\nTarget files:\n- b.rs", &[], Some("override")),
        ];
        let (tasks, scopes) = route("objective", &allowed, planned);
        assert_eq!(scopes, vec![vec!["a.rs"], vec!["b.rs"]]);
        assert!(tasks.iter().all(|task| task.model.is_none()));
        assert!(tasks.iter().all(|task| task.prompt.contains("objective")));
        assert!(tasks[0]
            .prompt
            .contains("Edit scope (exact files):\n- a.rs"));
    }

    #[test]
    fn collapses_ambiguous_dependent_or_untrusted_routes() {
        let allowed = vec!["a.rs".into(), "b.rs".into()];
        for planned in [
            vec![
                task("Target files:\n- a.rs", &[], None),
                task("Target files:\n- a.rs", &[], None),
            ],
            vec![
                task("Target files:\n- a.rs", &[], None),
                task("Target files:\n- b.rs", &["task"], None),
            ],
            vec![
                task("```\nTarget files:\n- a.rs\n```", &[], None),
                task("Target files:\n- b.rs", &[], None),
            ],
            vec![
                task("Target files:\n- a.rs\n\nTarget files:\n- b.rs", &[], None),
                task("Target files:\n- b.rs", &[], None),
            ],
        ] {
            let (tasks, scopes) = route("original", &allowed, planned);
            assert_eq!(tasks.len(), 1);
            assert!(tasks[0].prompt.starts_with("original\n"));
            assert!(tasks[0]
                .prompt
                .ends_with("Edit scope (exact files):\n- a.rs\n- b.rs\n"));
            assert!(!tasks[0].prompt.contains("Target files:"));
            assert_eq!(scopes, vec![allowed.clone()]);
        }
    }
}
