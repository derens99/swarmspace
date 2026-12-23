//! Derive observations from committed evidence. Neither a marker nor a run
//! can supply the worker, executable acceptance test or writable files.
use super::*;
use crate::protect::check_monotone_tests_content;
use std::collections::BTreeMap;

mod mcp_docs;

#[derive(Debug, Clone)]
enum Kind {
    Todo,
    McpDocs,
    TestRegressions { baseline: String },
    BacklogTask { allowed_paths: Vec<String> },
}

#[derive(Debug, Clone)]
pub(super) struct Detector {
    pub(super) id: String,
    kind: Kind,
    path: String,
}

pub(super) fn load(
    repo: &Path,
    data: &J,
    rules: &mut BTreeMap<String, Rule>,
) -> io::Result<Vec<Detector>> {
    let Some(items) = data.get("discovery") else {
        return Ok(Vec::new());
    };
    let mut result = Vec::new();
    for item in items
        .as_arr()
        .ok_or_else(|| io::Error::other("discovery must be an array"))?
    {
        let name = policy::required(item, "kind")?;
        let path = policy::required(item, "path")?;
        let backlog = matches!(name, "backlog_dir" | "backlog-dir");
        policy::validate_path(repo, path, backlog)?;
        if backlog {
            policy::validate_keys(item, &["kind", "path", "paths", "check"])?;
            let mut allowed_paths = policy::list(item, "paths")?;
            allowed_paths.sort();
            crate::goal::policy::validate_work_paths(&allowed_paths)?;
            for allowed in &allowed_paths {
                policy::validate_path(repo, allowed, false)?;
            }
            if allowed_paths.is_empty() {
                return Err(io::Error::other("backlog_dir requires valid allowed paths"));
            }
            let check = policy::command(item, "check")?.to_owned();
            let listed = read_git(
                repo,
                &[
                    "--literal-pathspecs",
                    "ls-tree",
                    "-rz",
                    "--name-only",
                    "HEAD",
                    "--",
                    path,
                ],
            )?;
            for (md_path, id) in backlog_files(&listed) {
                policy::validate_path(repo, &md_path, false)?;
                let rule = Rule {
                    paths: allowed_paths.clone(),
                    check: check.clone(),
                };
                if rules.insert(id.clone(), rule).is_some() {
                    return Err(io::Error::other("duplicate discovery rule"));
                }
                result.push(Detector {
                    id,
                    kind: Kind::BacklogTask {
                        allowed_paths: allowed_paths.clone(),
                    },
                    path: md_path,
                });
            }
            continue;
        }
        let kind = if name == "test-regressions" {
            policy::validate_keys(item, &["kind", "path", "check", "baseline"])?;
            let baseline = policy::required(item, "baseline")?;
            if !is_commit(baseline) {
                return Err(io::Error::other(
                    "test-regressions requires a full baseline commit ID",
                ));
            }
            Kind::TestRegressions {
                baseline: baseline.to_ascii_lowercase(),
            }
        } else {
            policy::validate_keys(item, &["kind", "path", "check"])?;
            match name {
                "mcp-docs" => Kind::McpDocs,
                "todo" => Kind::Todo,
                _ => return Err(io::Error::other("invalid discovery kind or path")),
            }
        };
        let id = format!("{}-{}", name, &sha256_hex(path.as_bytes())[..16]);
        let rule = Rule {
            paths: vec![path.into()],
            check: policy::command(item, "check")?.into(),
        };
        if rules.insert(id.clone(), rule).is_some() {
            return Err(io::Error::other("duplicate discovery rule"));
        }
        result.push(Detector {
            id,
            kind,
            path: path.into(),
        });
    }
    Ok(result)
}

fn backlog_files(listed: &str) -> Vec<(String, String)> {
    let mut files: Vec<_> = listed
        .split_terminator('\0')
        .filter(|path| path.ends_with(".md"))
        .map(|path| {
            (
                path.to_owned(),
                format!("backlog-{}", &sha256_hex(path.as_bytes())[..12]),
            )
        })
        .collect();
    files.sort_unstable();
    files
}

fn tracked_text(repo: &Path, commit: &str, path: &str) -> io::Result<String> {
    let entry = read_git(
        repo,
        &["--literal-pathspecs", "ls-tree", commit, "--", path],
    )?;
    if !entry.starts_with("100644 blob ") && !entry.starts_with("100755 blob ") {
        return Err(io::Error::other(format!(
            "discovery requires a tracked regular file: {path} at {commit}"
        )));
    }
    read_git(repo, &["cat-file", "blob", &format!("{commit}:{path}")])
}

impl Detector {
    pub(super) fn repairs_tests(&self) -> bool {
        matches!(self.kind, Kind::TestRegressions { .. })
    }

    pub(super) fn skips_baseline(&self) -> bool {
        matches!(self.kind, Kind::BacklogTask { .. })
    }

    pub(super) fn check_candidate(&self, tree: &Path, base: &str, tip: &str) -> io::Result<()> {
        if matches!(self.kind, Kind::BacklogTask { .. }) {
            // Backlog tasks advance repository code while keeping the backlog
            // markdown specification committed; completion is tracked by revision.
            return Ok(());
        }
        if !scan(tree, tip, std::slice::from_ref(self))?.is_empty() {
            return Err(io::Error::other(
                "the discovered issue still exists in the candidate",
            ));
        }
        // Restoring an old test must not sacrifice one added after the pinned baseline.
        if self.repairs_tests() {
            let before = tracked_text(tree, base, &self.path)?;
            let after = tracked_text(tree, tip, &self.path)?;
            let verdict = check_monotone_tests_content(&self.path, &before, &after);
            if !verdict.allowed {
                return Err(io::Error::other(format!(
                    "weakened existing tests: {}",
                    verdict.reasons.join(", ")
                )));
            }
        }
        Ok(())
    }
}

// Observation fields reject controls. Join nonempty fragments before applying
// character limits, preserving spaces inside each line of the task.
fn backlog_text(text: &str) -> impl Iterator<Item = char> + '_ {
    text.split(char::is_control)
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .flat_map(|part| std::iter::once(' ').chain(part.chars()))
        .skip(1)
}

pub(super) fn scan(
    repo: &Path,
    commit: &str,
    detectors: &[Detector],
) -> io::Result<Vec<(PathBuf, J)>> {
    let mut findings = Vec::new();
    for detector in detectors {
        let Detector { id, kind, path } = detector;
        let content = tracked_text(repo, commit, path)?;
        let mut custom_paths: Option<&[String]> = None;
        let (title, evidence, gain, check) = match kind {
            Kind::BacklogTask { allowed_paths } => {
                custom_paths = Some(allowed_paths.as_slice());
                let (meta, body) = crate::dag::parse_task_frontmatter(&content);
                let task_name = meta
                    .name
                    .map(|name| backlog_text(&name).collect::<String>())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| {
                        Path::new(path)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("task")
                            .to_owned()
                    });
                let body_trimmed = body.trim();
                let mut gain_text: String = backlog_text(body_trimmed).take(3200).collect();
                if gain_text.is_empty() {
                    gain_text = format!("Complete backlog task '{task_name}' specified in {path}.");
                }
                let first_line = body_trimmed.lines().next().unwrap_or(&task_name);
                let first_line: String = backlog_text(first_line).take(200).collect();
                (
                    format!("Backlog task: {task_name}"),
                    format!("{path} · {first_line}"),
                    gain_text,
                    format!("Complete {task_name} within allowed paths while keeping tests and trusted checks passing."),
                )
            }
            Kind::McpDocs => {
                let Some(evidence) = mcp_docs::evidence(&content)? else {
                    continue;
                };
                (
                    format!("Correct Swarmspace tool coverage in {path}"),
                    evidence,
                    "Document the missing tools and correct contradictory availability claims. Keep the existing setup instructions.".to_owned(),
                    "The guide lists every public swarm_ tool and reflects the current capabilities.".to_owned(),
                )
            }
            Kind::Todo => {
                let notes = content
                    .lines()
                    .filter_map(|line| line.split_once("TODO(swarm):"))
                    .map(|(_, note)| note.split_whitespace().collect::<Vec<_>>().join(" "))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>();
                if notes.is_empty() {
                    continue;
                }
                (
                    format!("Resolve marked follow-ups in {path}"),
                    notes.join(" · "),
                    "Resolve the marked issues within this file and remove only completed markers.".to_owned(),
                    "The trusted behavior check passes and all marked issues in the file have been addressed.".to_owned(),
                )
            }
            Kind::TestRegressions { baseline } => {
                if baseline.len() != commit.len()
                    || read_git(repo, &["cat-file", "-t", baseline])? != "commit"
                    || !ancestor(repo, baseline, commit)
                {
                    return Err(io::Error::other(
                        "test baseline must be an ancestor commit of the reviewed tree",
                    ));
                }
                let original = tracked_text(repo, baseline, path)?;
                let verdict = check_monotone_tests_content(path, &original, &content);
                if verdict.allowed {
                    continue;
                }
                let reasons = verdict
                    .reasons
                    .join(" · ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                (
                    format!("Restore test coverage in {path}"),
                    format!("Compared with {baseline} · {reasons}"),
                    "Restore the missing checks and keep all current tests and assertions intact.".to_owned(),
                    "The affected tests run and pass, with no test regressions against either revision.".to_owned(),
                )
            }
        };
        if evidence.len() > 4096 {
            return Err(io::Error::other("too much discovery evidence for one task"));
        }
        let out_paths: Vec<J> = custom_paths
            .map(|ps| ps.iter().map(string).collect())
            .unwrap_or_else(|| vec![string(path)]);
        findings.push((
            repo.join(path),
            obj([
                ("goal", string(GOAL)),
                ("id", string(id)),
                ("problem", string(title)),
                ("paths", J::Arr(out_paths)),
                ("evidence", string(evidence)),
                (
                    "impact",
                    string(if detector.repairs_tests() {
                        "blocker"
                    } else {
                        "friction"
                    }),
                ),
                ("improvement", string(gain)),
                ("check", string(check)),
            ]),
        ));
    }
    Ok(findings)
}

// Pin the history before dispatch. A session never reviews its own partial output.
pub(super) fn recent(repo: &Path, count: usize) -> io::Result<Vec<PathBuf>> {
    let dir = runtime_root(repo)?.join("runs");
    if count == 0 || !dir.try_exists()? {
        return Ok(Vec::new());
    }
    recent_in(&dir, count)
}

fn recent_in(dir: &Path, count: usize) -> io::Result<Vec<PathBuf>> {
    let mut runs = Vec::new();
    for entry in fs::read_dir(dir)? {
        let folder = entry?.path();
        if folder.is_symlink() {
            continue;
        }
        let run = folder.join("run");
        if !run.is_symlink() && run.join("run-manifest.tsv").is_file() {
            if state::read(&folder.join("attempt.json"))?
                .is_some_and(|record| field(&record, "state") == "quarantined")
            {
                continue;
            }
            runs.push(run);
        }
    }
    runs.sort_unstable_by(|a, b| b.cmp(a));
    runs.truncate(count);
    Ok(runs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p1_autopilot_backlog_identity_survives_earlier_insertion() {
        let before = backlog_files("tasks/20.md\0tasks/30.md\0");
        let after = backlog_files("tasks/30.md\0tasks/10.md\0tasks/ignored.txt\0tasks/20.md\0");
        assert_eq!(after[0].0, "tasks/10.md");
        assert_eq!(after[1..], before[..]);
        assert_eq!(
            before[0].1,
            format!("backlog-{}", &sha256_hex(b"tasks/20.md")[..12])
        );
        assert_ne!(before[0].1, before[1].1);
    }

    #[test]
    fn p1_autopilot_recent_skips_quarantine_before_limiting_history() {
        let root = super::super::tests::scratch("recent");
        for (name, status) in [("1", "merged"), ("2", "review"), ("3", "quarantined")] {
            let folder = root.join(name);
            fs::create_dir_all(folder.join("run")).unwrap();
            fs::write(folder.join("run/run-manifest.tsv"), "").unwrap();
            save(
                &folder.join("attempt.json"),
                &obj([("state", string(status))]),
            )
            .unwrap();
        }
        assert_eq!(recent_in(&root, 1).unwrap(), [root.join("2/run")]);
        assert_eq!(
            recent_in(&root, 3).unwrap(),
            [root.join("2/run"), root.join("1/run")]
        );
        fs::remove_dir_all(root).unwrap();
    }
}
