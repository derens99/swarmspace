//! Warnings for a gate that would not test what its command suggests.
//!
//! Workers and the gate start from the committed `HEAD`, never from the files
//! in the checkout. A test script that was edited but not committed is
//! therefore not the script that runs, and test-identity protection that gets
//! no test names protects nothing. Neither stops a run, so both are said out
//! loud once, before or right after the baseline.

use std::path::Path;

use crate::process::read_git;
use crate::protect::ProtectMode;
use crate::test_manifest::TestManifest;

use super::config::RunOptions;

/// How a file named by a gate command differs from the committed `HEAD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Uncommitted {
    /// Tracked, with staged or unstaged changes.
    Changed,
    /// Not in `HEAD` at all: untracked, or added and not committed.
    Missing,
}

/// The entries of `git status --porcelain=v1 -z`: each path with whether it
/// exists in `HEAD`. An untracked directory is one entry ending in `/`.
fn parse_status(status_z: &str) -> Vec<(&str, Uncommitted)> {
    let mut entries = Vec::new();
    let mut fields = status_z.split('\0');
    while let Some(field) = fields.next() {
        let (Some(code), Some(path)) = (field.get(..2), field.get(3..)) else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        // Both records include the source path, but only a rename removes it.
        if code.starts_with('R') {
            if let Some(source) = fields.next().filter(|source| !source.is_empty()) {
                entries.push((source, Uncommitted::Changed));
            }
        } else if code.starts_with('C') {
            fields.next();
        }
        let kind = match code {
            "??" => Uncommitted::Missing,
            _ if code.starts_with(['A', 'R', 'C']) => Uncommitted::Missing,
            _ => Uncommitted::Changed,
        };
        entries.push((path, kind));
    }
    entries
}

/// The words of a shell command that could name a file in the checkout.
fn command_paths(command: &str) -> impl Iterator<Item = String> + '_ {
    let mut chars = command.chars();
    std::iter::from_fn(move || {
        let mut word = String::new();
        let mut quote = None;
        while let Some(c) = chars.next() {
            if c == '\\' && quote != Some('\'') {
                let Some(next) = chars.next() else {
                    word.push(c);
                    break;
                };
                if next == '\n' {
                    continue;
                }
                // Double quotes keep backslashes before ordinary characters.
                if quote == Some('"') && !matches!(next, '$' | '`' | '"' | '\\') {
                    word.push(c);
                }
                word.push(next);
            } else if quote == Some(c) {
                quote = None;
            } else if quote.is_none() && matches!(c, '\'' | '"') {
                quote = Some(c);
            } else if quote.is_none()
                && (c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')' | '<' | '>'))
            {
                if !word.is_empty() {
                    break;
                }
            } else {
                word.push(c);
            }
        }
        if word.is_empty() {
            return None;
        }
        if word.starts_with("./") {
            word.drain(..2);
        }
        Some(word)
    })
    .filter(|word| !word.is_empty() && !word.starts_with(['-', '/', '$', '~']))
}

/// Files that `command` names and `git status` reports as different from
/// `HEAD`, in the order the command names them, each once.
pub(super) fn uncommitted_command_files(
    command: &str,
    status_z: &str,
) -> Vec<(String, Uncommitted)> {
    let entries = parse_status(status_z);
    let mut found: Vec<(String, Uncommitted)> = Vec::new();
    for word in command_paths(command) {
        let hit = entries
            .iter()
            .find(|(path, _)| *path == word || (path.ends_with('/') && word.starts_with(path)));
        if let Some((_, kind)) = hit {
            if !found.iter().any(|(seen, _)| seen == &word) {
                found.push((word, *kind));
            }
        }
    }
    found
}

/// One warning per uncommitted file that a gate command names. `commands`
/// pairs what the command is called in the message with its text.
pub(super) fn stale_gate_warnings(commands: &[(&str, &str)], status_z: &str) -> Vec<String> {
    let mut files: Vec<(String, Uncommitted, Vec<&str>)> = Vec::new();
    for (label, command) in commands {
        for (file, kind) in uncommitted_command_files(command, status_z) {
            match files.iter_mut().find(|(seen, _, _)| *seen == file) {
                Some((_, _, labels)) => {
                    if !labels.contains(label) {
                        labels.push(label);
                    }
                }
                None => files.push((file, kind, vec![label])),
            }
        }
    }
    files
        .into_iter()
        .map(|(file, kind, labels)| {
            let users = labels.join(" and the ");
            let run = if labels.len() == 1 { "runs" } else { "run" };
            match kind {
                Uncommitted::Changed => format!(
                    "{file} has uncommitted changes, and the {users} {run} it. Workers and the gate start from the committed HEAD, so they run the committed version. Commit {file} to use the changes"
                ),
                Uncommitted::Missing => format!(
                    "{file} is not committed, and the {users} {run} it. Workers and the gate start from the committed HEAD, where it does not exist. Commit {file} first"
                ),
            }
        })
        .collect()
}

/// Print a warning for every uncommitted file the run's gate commands name.
/// A status that cannot be read is not worth stopping a run for.
pub(super) fn warn_about_uncommitted_gate_files(repo: &Path, options: &RunOptions<'_>) {
    let Ok(status_z) = read_git(repo, &["status", "--porcelain=v1", "-z"]) else {
        return;
    };
    if status_z.is_empty() {
        return;
    }
    let mut commands = vec![("test command", options.test)];
    if let Some(fast) = options.effective_fast_test() {
        commands.push(("fast test command", fast));
    }
    for warning in stale_gate_warnings(&commands, &status_z) {
        eprintln!("swarm: {warning}.");
    }
}

/// The warning for test-identity protection that has no baseline to compare
/// against: the baseline passed, but its output named no test.
pub(super) fn missing_test_names_warning(
    protect_mode: ProtectMode,
    baseline: Option<&TestManifest>,
) -> Option<&'static str> {
    (protect_mode == ProtectMode::Identity && baseline.is_none_or(TestManifest::is_empty)).then_some(
        "--protect-mode identity is on, but the baseline test run reported no test names, so a test that is deleted or renamed will not be noticed. Have the test command write a line such as {\"id\":\"suite::name\",\"outcome\":\"pass\"} for each test to the file named by $SWARM_TEST_MANIFEST",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_manifest::{ManifestFormat, TestId, TestOutcome, TestRecord};

    const STATUS: &str = " M scripts/verify\0 M .gitignore\0?? swarm.toml\0?? tools/\0R  new name.sh\0old name.sh\0A  added.sh\0";

    #[test]
    fn a_changed_script_named_by_the_command_is_found_once() {
        assert_eq!(
            uncommitted_command_files("scripts/verify local && scripts/verify audit", STATUS),
            vec![("scripts/verify".to_owned(), Uncommitted::Changed)]
        );
        // A leading ./, an interpreter and quotes do not hide the file.
        assert_eq!(
            uncommitted_command_files("sh './scripts/verify' fast --since \"$BASE\"", STATUS),
            vec![("scripts/verify".to_owned(), Uncommitted::Changed)]
        );
    }

    #[test]
    fn quoted_paths_keep_spaces_and_shell_separators() {
        let status = " M scripts/verify all\0 M scripts/verify\0?? tools/\0";
        assert_eq!(
            uncommitted_command_files(r#"sh './scripts/verify all'&&"tools/a & b""#, status),
            vec![
                ("scripts/verify all".to_owned(), Uncommitted::Changed),
                ("tools/a & b".to_owned(), Uncommitted::Missing),
            ]
        );
    }

    #[test]
    fn escaped_paths_match_status_and_deduplicate_with_quoted_paths() {
        let status = " M scripts/verify all.sh\0?? tools/\0";
        assert_eq!(
            uncommitted_command_files(
                r"./scripts/verify\ all.sh && tools/a\&b && './scripts/verify all.sh'",
                status,
            ),
            vec![
                ("scripts/verify all.sh".to_owned(), Uncommitted::Changed),
                ("tools/a&b".to_owned(), Uncommitted::Missing),
            ]
        );
    }

    #[test]
    fn quoted_backslashes_before_spaces_are_literal() {
        for command in [r"'tools/a\ b'", r#""tools/a\ b""#] {
            assert_eq!(
                uncommitted_command_files(command, STATUS),
                vec![(r"tools/a\ b".to_owned(), Uncommitted::Missing)]
            );
        }
    }

    #[test]
    fn untracked_added_and_renamed_files_are_missing_from_head() {
        assert_eq!(
            uncommitted_command_files("sh tools/check.sh; ./added.sh", STATUS),
            vec![
                ("tools/check.sh".to_owned(), Uncommitted::Missing),
                ("added.sh".to_owned(), Uncommitted::Missing),
            ]
        );
        // The source field must not be parsed as a separate status record.
        assert!(uncommitted_command_files("sh name.sh", STATUS).is_empty());
    }

    #[test]
    fn a_rename_changes_the_source_but_a_copy_leaves_it_alone() {
        assert_eq!(
            uncommitted_command_files("sh 'old name.sh' && sh 'new name.sh'", STATUS),
            vec![
                ("old name.sh".to_owned(), Uncommitted::Changed),
                ("new name.sh".to_owned(), Uncommitted::Missing),
            ]
        );
        assert_eq!(
            uncommitted_command_files(
                "sh original.sh && sh copy.sh && sh deleted.sh",
                "C  copy.sh\0original.sh\0D  deleted.sh\0",
            ),
            vec![
                ("copy.sh".to_owned(), Uncommitted::Missing),
                ("deleted.sh".to_owned(), Uncommitted::Changed),
            ]
        );
    }

    #[test]
    fn a_command_that_names_no_uncommitted_file_is_quiet() {
        assert!(uncommitted_command_files("cargo test --locked --all", STATUS).is_empty());
        // Another file in the same directory, an option and an absolute path.
        assert!(uncommitted_command_files(
            "scripts/verify.sh --config=swarm.toml /abs/scripts/verify",
            STATUS
        )
        .is_empty());
        assert!(uncommitted_command_files("scripts/verify local", "").is_empty());
    }

    #[test]
    fn each_file_gets_one_warning_that_names_every_command_using_it() {
        let warnings = stale_gate_warnings(
            &[
                ("test command", "scripts/verify local"),
                ("fast test command", "scripts/verify fast"),
            ],
            STATUS,
        );
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].starts_with(
                "scripts/verify has uncommitted changes, and the test command and the fast test command run it."
            ),
            "{warnings:?}"
        );
        assert!(warnings[0].contains("committed version"), "{warnings:?}");

        let missing = stale_gate_warnings(&[("test command", "sh tools/check.sh")], STATUS);
        assert_eq!(missing.len(), 1, "{missing:?}");
        assert!(
            missing[0]
                .starts_with("tools/check.sh is not committed, and the test command runs it."),
            "{missing:?}"
        );
        assert!(stale_gate_warnings(&[("test command", "cargo test")], STATUS).is_empty());
    }

    #[test]
    fn identity_protection_without_test_names_is_warned_about() {
        let empty = TestManifest::new(ManifestFormat::SwarmJsonl);
        let mut named = TestManifest::new(ManifestFormat::SwarmJsonl);
        named.insert(TestId::from("one"), TestRecord::new(TestOutcome::Passed));

        assert!(missing_test_names_warning(ProtectMode::Identity, None).is_some());
        assert!(missing_test_names_warning(ProtectMode::Identity, Some(&empty)).is_some());
        assert!(missing_test_names_warning(ProtectMode::Identity, Some(&named)).is_none());
        // Other modes do not use test names.
        assert!(missing_test_names_warning(ProtectMode::Lines, None).is_none());
        assert!(missing_test_names_warning(ProtectMode::Semantic, None).is_none());
    }
}
