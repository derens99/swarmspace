//! Every test file that starts the `swarm` binary sets `SWARM_HOME`, so a test
//! run never registers itself in the developer's real `~/.swarm/runs.tsv`.
#![cfg(unix)]

use std::fs;
use std::path::Path;

#[test]
fn every_test_file_that_starts_swarm_sets_swarm_home() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut missing = Vec::new();
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let source = fs::read_to_string(&path).unwrap();
        if source.contains("CARGO_BIN_EXE_swarm") && !source.contains("SWARM_HOME") {
            missing.push(path.display().to_string());
        }
    }
    assert!(
        missing.is_empty(),
        "these test files start `swarm` without setting SWARM_HOME: {missing:?}"
    );
}

/// A `SWARM_HOME` built from the system temp directory is left behind after
/// the test process unless something removes it: a `Drop` on a scratch
/// directory, or an `atexit` hook in the same file.
#[test]
fn every_temp_swarm_home_has_a_cleanup_path() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut uncleaned = Vec::new();
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let source = fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = source.lines().collect();
        let has_exit_hook = source.contains("atexit(");
        for (index, line) in lines.iter().enumerate() {
            if !line.contains("\"SWARM_HOME\"") {
                continue;
            }
            let window = &lines[index.saturating_sub(6)..lines.len().min(index + 3)];
            let from_temp_dir = window.iter().any(|near| near.contains("temp_dir()"));
            if from_temp_dir && !has_exit_hook {
                uncleaned.push(format!("{}:{}", path.display(), index + 1));
            }
        }
    }
    assert!(
        uncleaned.is_empty(),
        "these `SWARM_HOME` values come from the system temp directory but nothing removes them \
         (use a scratch directory with a `Drop`, or register `atexit` removal): {uncleaned:?}"
    );
}
