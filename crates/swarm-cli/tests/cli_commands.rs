#[path = "default_runner_lookup.rs"]
mod default_runner_lookup;
#[path = "fix_cli.rs"]
mod fix_cli;
#[path = "goal_protects_the_planned_path.rs"]
mod goal_protects_the_planned_path;
#[path = "goal_refuses_before_planning.rs"]
mod goal_refuses_before_planning;
#[path = "help.rs"]
mod help;
#[path = "init_and_readiness.rs"]
mod init_and_readiness;
#[path = "mcp_start_reports_a_refused_run.rs"]
mod mcp_start_reports_a_refused_run;
#[path = "plan_and_pr.rs"]
mod plan_and_pr;
#[path = "run_arguments_are_checked_before_work.rs"]
mod run_arguments_are_checked_before_work;
#[path = "run_errors_name_their_argument.rs"]
mod run_errors_name_their_argument;
#[path = "run_says_what_went_wrong.rs"]
mod run_says_what_went_wrong;
#[path = "self_host_script.rs"]
mod self_host_script;
#[path = "semantic_interaction_guards.rs"]
mod semantic_interaction_guards;
#[path = "slot_status_parity.rs"]
mod slot_status_parity;
#[path = "swarm_home_isolation.rs"]
mod swarm_home_isolation;

// With autotests disabled, Cargo silently ignores an unregistered test file.
// Follow the explicit [[test]] paths and the groups' one-line #[path] attributes.
#[test]
fn every_integration_test_source_is_registered_once() {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;

    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for package in ["swarm-cli", "swarm-queue"] {
        let dir = crates.join(package);
        let manifest = fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        let mut registered = BTreeSet::new();
        for target in manifest.split("[[test]]").skip(1) {
            let path = target
                .lines()
                .find_map(|line| line.trim().strip_prefix("path = \"")?.strip_suffix('"'))
                .unwrap_or_else(|| panic!("missing explicit test path in {package}: {target}"));
            let root = dir.join(path);
            assert!(registered.insert(root.clone()), "duplicate target {path}");
            let source = fs::read_to_string(&root).unwrap();
            for module in source
                .lines()
                .filter_map(|line| line.strip_prefix("#[path = \"")?.strip_suffix("\"]"))
            {
                let file = root.with_file_name(module);
                assert!(registered.insert(file.clone()), "duplicate module {file:?}");
            }
        }

        let mut dirs = vec![dir.join("tests")];
        while let Some(folder) = dirs.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let entry = entry.unwrap();
                let file = entry.path();
                if entry.file_type().unwrap().is_dir() {
                    dirs.push(file);
                } else if file.extension().is_some_and(|ext| ext == "rs") {
                    assert!(
                        registered.contains(&file),
                        "add {file:?} to a test group via #[path] or declare a [[test]] in {package}/Cargo.toml"
                    );
                }
            }
        }
    }
}

#[path = "fixture_path.rs"]
mod fixture_path;
use fixture_path::fixture_path;
