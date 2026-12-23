//! Invalid invocations say what is wrong, and every option is documented.
#![cfg(unix)]

use std::collections::BTreeSet;
use std::os::raw::c_int;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Once;

extern "C" {
    fn atexit(callback: extern "C" fn()) -> c_int;
}

/// The `SWARM_HOME` shared by every `swarm()` call in this test process.
fn test_home() -> PathBuf {
    std::env::temp_dir().join(format!("swarm-help-test-home-{}", std::process::id()))
}

static HOME_CLEANUP: Once = Once::new();

/// Runs when the test process exits, removing the shared home.
extern "C" fn remove_test_home() {
    let _ = std::fs::remove_dir_all(test_home());
}

fn swarm(args: &[&str]) -> Output {
    HOME_CLEANUP.call_once(|| {
        let status = unsafe { atexit(remove_test_home) };
        assert_eq!(
            status,
            0,
            "atexit could not register removal of {}",
            test_home().display()
        );
    });
    Command::new(env!("CARGO_BIN_EXE_swarm"))
        .args(args)
        .env("SWARM_HOME", test_home())
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Every `--option` word in `source`.
fn options_in(source: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut rest = source;
    while let Some(at) = rest.find("--") {
        let boundary = rest[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '-');
        let tail = &rest[at + 2..];
        let len = tail
            .find(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit() && c != '-')
            .unwrap_or(tail.len());
        let name = tail[..len].trim_end_matches('-');
        if boundary && name.starts_with(|c: char| c.is_ascii_lowercase()) {
            found.insert(format!("--{name}"));
        }
        rest = &tail[len.max(1).min(tail.len())..];
        if tail.is_empty() {
            break;
        }
    }
    found
}

const RUN_USAGE: &str = "usage: swarm run <repo> <branch> <run-dir> [<test-command>] [options] <task-file>... -- <runner> [args...]";

#[test]
fn an_invalid_invocation_names_the_problem_and_shows_one_usage_line() {
    let run = |tail: &[&'static str]| -> Vec<&'static str> {
        let mut args = vec!["run", "repo", "b", "run-dir", "true"];
        args.extend(tail);
        args
    };
    let cases: Vec<(Vec<&str>, &str)> = vec![
        (vec!["bogus"], "swarm: unknown command 'bogus'"),
        (vec![], "swarm: no command given"),
        (vec!["run", ".", "b"], "swarm run: missing <run-dir>"),
        (
            run(&["--bogus", "task", "--", "sh"]),
            "swarm run: unknown option '--bogus'",
        ),
        (
            run(&["task", "--jobs", "--", "sh"]),
            "swarm run: --jobs needs a value: --jobs <n>",
        ),
        (
            run(&["--jobs", "x", "task", "--", "sh"]),
            "swarm run: --jobs needs a positive whole number, got 'x'",
        ),
        (
            run(&["--batch", "task", "--", "sh"]),
            "swarm run: --batch was removed. Use --train with --max-train-size",
        ),
        (
            run(&["--train", "--batch=true", "task", "--", "sh"]),
            "swarm run: --batch was removed. Use --train with --max-train-size",
        ),
        (
            run(&["--tournament", "task", "--", "sh"]),
            "swarm run: unknown option '--tournament'",
        ),
        (
            run(&["--auto-merge", "--no-auto-merge", "task", "--", "sh"]),
            "swarm run: --auto-merge cannot be combined with --no-auto-merge",
        ),
        (
            run(&["--memory", "--no-memory", "task", "--", "sh"]),
            "swarm run: --memory cannot be combined with --no-memory",
        ),
        (
            run(&["--hedge", "task", "--", "sh"]),
            "swarm run: --hedge was removed. Use manual rescue in the app or resume the run explicitly",
        ),
        (
            run(&["--hedge-stall", "5", "task", "--", "sh"]),
            "swarm run: --hedge-stall was removed. Use manual rescue in the app or resume the run explicitly",
        ),
        (
            run(&["--rescue-runner", "sh", "task", "--", "sh"]),
            "swarm run: --rescue-runner was removed. Use manual rescue in the app or resume the run explicitly",
        ),
        (
            run(&["--protect", "", "task", "--", "sh"]),
            "swarm run: --protect needs a non-empty value",
        ),
        (
            run(&["--check", "", "task", "--", "sh"]),
            "swarm run: --check needs a non-empty value",
        ),
        (
            vec!["run", "repo", "b", "run-dir", "", "task", "--", "sh"],
            "swarm run: <test-command> must not be empty: give a test command, or set [gate] full_cmd in swarm.toml",
        ),
        (
            vec!["run", "repo", "b", "run-dir", "  ", "task", "--", "sh"],
            "swarm run: <test-command> must not be empty: give a test command, or set [gate] full_cmd in swarm.toml",
        ),
        (
            run(&["--timeout", "1", "--timeout", "2", "task", "--", "sh"]),
            "swarm run: --timeout given more than once",
        ),
        (
            run(&["--profile", "turbo", "task", "--", "sh"]),
            "swarm run: --profile needs fast, safe, strict or proof, got 'turbo'",
        ),
        (run(&["--", "sh"]), "swarm run: no task files given"),
        (
            run(&["task"]),
            "swarm run: missing '--' before the runner command",
        ),
        (
            run(&["task", "--"]),
            "swarm run: no runner command after '--'",
        ),
        (vec!["pr"], "swarm pr: missing <run-dir>"),
        (
            vec!["pr", "run", "--title"],
            "swarm pr: --title needs a value: --title <title>",
        ),
        (vec!["plan", "repo"], "swarm plan: no task files given"),
        (
            vec!["plan", "repo", "t", "--yaml"],
            "swarm plan: unknown option '--yaml'",
        ),
        (
            vec!["resume", "run", "--bogus"],
            "swarm resume: unknown option '--bogus'",
        ),
        (
            vec!["rollback", "repo"],
            "swarm rollback: missing <rollback-ref>",
        ),
        (
            vec!["inspect", "repo", "--bogus"],
            "swarm inspect: unknown option '--bogus'",
        ),
        (vec!["autopilot"], "swarm autopilot: missing <repo>"),
        // Mistakes the review and Autopilot commands find themselves are
        // usage errors too, not failures of the command (exit status 1).
        (
            vec!["inspect", "repo", "--json", "--json"],
            "swarm inspect: --json given more than once",
        ),
        (
            vec!["next", "repo", "--goal", "release"],
            "swarm next: --goal supports only 'run-clarity', got 'release'",
        ),
        (
            vec!["next", "repo", "--autopilot", "--observation", "notes.md"],
            "swarm next: --autopilot and --policy cannot be combined with --history or --observation",
        ),
        (
            vec!["feedback", "repo"],
            "swarm feedback: missing a decision: --accept, --reject, --defer or --reopen <proposal-id> (or --history)",
        ),
        (
            vec!["feedback", "repo", "--accept", "p1"],
            "swarm feedback: missing --reason <text> for the decision",
        ),
        (
            vec!["feedback", "repo", "--accept", "p1", "--reject", "p2"],
            "swarm feedback: --reject cannot be combined with --accept: record one decision at a time",
        ),
        (
            vec!["feedback", "repo", "--defer", "p1", "--reason", "later", "--until", "2025-02-30"],
            "swarm feedback: --until needs a UTC date as YYYY-MM-DD, got '2025-02-30'",
        ),
        (
            vec!["feedback", "repo", "--defer", "p1", "--reason", "later", "--until", "2000-01-01"],
            "swarm feedback: --until needs a date in the future, got '2000-01-01'",
        ),
        (
            vec!["feedback", "repo", "--defer", "p1", "--reason", "later"],
            "swarm feedback: --defer needs --until <YYYY-MM-DD>",
        ),
        (
            vec!["feedback", "repo", "--history", "--reason", "why"],
            "swarm feedback: --history lists decisions and takes no --reason",
        ),
        (
            vec!["autopilot", "repo", "--timeout", "0"],
            "swarm autopilot: --timeout needs a number of seconds from 1 to 86400, got '0'",
        ),
        (
            vec!["autopilot", "repo", "--execute", "--max-iterations", "101"],
            "swarm autopilot: --max-iterations needs 1 to 100, got '101'",
        ),
        (
            vec!["autopilot", "repo", "--auto-merge"],
            "swarm autopilot: --auto-merge needs --execute",
        ),
        (
            vec!["autopilot", "repo", "--no-auto-merge"],
            "swarm autopilot: --no-auto-merge needs --execute",
        ),
        (
            vec!["autopilot", "repo", "--max-iterations", "2"],
            "swarm autopilot: --max-iterations needs --execute",
        ),
        (
            vec!["autopilot", "repo", "--until-empty"],
            "swarm autopilot: --until-empty needs --execute",
        ),
        (
            vec!["autopilot", "repo", "--timeout", "5"],
            "swarm autopilot: --timeout needs --execute",
        ),
        (
            vec!["autopilot", "repo", "--execute", "--auto-merge", "--no-auto-merge"],
            "swarm autopilot: --no-auto-merge cannot be combined with --auto-merge",
        ),
        (
            vec!["autopilot", "repo", "--goal", "release"],
            "swarm autopilot: --goal supports only 'run-clarity', got 'release'",
        ),
        (
            vec!["autopilot", "repo", "--execute", "--max-cost-usd", "0"],
            "swarm autopilot: --max-cost-usd needs a positive dollar amount, got '0'",
        ),
        (
            vec!["autopilot", "repo", "--execute", "--on-failure", "bogus"],
            "swarm autopilot: --on-failure needs 'pause' or 'skip', got 'bogus'",
        ),
        (
            vec!["autopilot", "repo", "--acknowledge", "a1", "--execute"],
            "swarm autopilot: --acknowledge <attempt> takes no other option: use it alone after inspecting the work",
        ),
        (
            vec!["slots", "polish"],
            "swarm slots: unknown action 'polish' (expected status, prune or reset)",
        ),
        (
            vec!["slots", "status", "repo", "--max-gb", "5"],
            "swarm slots: --max-gb needs prune, not status",
        ),
        (
            vec!["broker", "status", "--idle-exit", "5"],
            "swarm broker: --idle-exit cannot be combined with status",
        ),
        (
            vec!["heavy", "true"],
            "swarm heavy: missing '--' before the command to run",
        ),
        (
            vec!["viz", "run", "--serve", "x"],
            "swarm viz: --serve needs a port from 1 to 65535, got 'x'",
        ),
        (
            vec!["workspace", "fly"],
            "swarm workspace: unknown subcommand 'fly' (expected create, list, changes or destroy)",
        ),
        (
            vec!["goal", "spec", "repo", "--execute"],
            "swarm goal: --execute needs --test <cmd> or [gate] full_cmd in swarm.toml",
        ),
        (
            vec!["goal", "spec", "repo", "--jobs", "0"],
            "swarm goal: --jobs needs a positive whole number, got '0'",
        ),
        (
            vec!["goal", "spec", "repo", "--final-check", "true"],
            "swarm goal: --final-check needs --execute",
        ),
        (
            vec!["goal", "spec", "repo", "--jobs", "2"],
            "swarm goal: --jobs needs --execute",
        ),
        (
            vec!["goal", "spec", "repo", "--max-tasks", "1", "--max-tasks", "2"],
            "swarm goal: --max-tasks given more than once",
        ),
        (
            vec!["slots", "prune", "repo", "--max-gb", "1", "--max-gb", "2"],
            "swarm slots: --max-gb given more than once",
        ),
        (
            vec!["broker", "status", "--socket", "a", "--socket", "b"],
            "swarm broker: --socket given more than once",
        ),
        (
            vec!["calibrate", "repo", "true", "--budget", "1", "--budget", "2"],
            "swarm calibrate: --budget given more than once",
        ),
        (
            vec!["heavy", "--priority", "gate_full", "--priority", "repair", "--", "true"],
            "swarm heavy: --priority given more than once",
        ),
    ];
    for (args, problem) in cases {
        let out = swarm(&args);
        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(out.stdout.is_empty(), "{args:?}: {}", text(&out.stdout));
        let lines: Vec<&str> = stderr.lines().collect();
        assert_eq!(lines[0], problem, "{args:?}");
        match args.first().filter(|name| **name != "bogus") {
            Some(command) => {
                assert!(
                    lines[1].starts_with(&format!("usage: swarm {command}")),
                    "{args:?}: {stderr}"
                );
                assert_eq!(
                    lines.last().copied(),
                    Some(format!("Run 'swarm help {command}' for details.").as_str()),
                    "{args:?}"
                );
                // Only this command's usage: never the list of every command.
                assert!(lines.len() <= 6, "{args:?}: {stderr}");
                for other in ["swarm calibrate", "swarm mcp", "swarm goal <"] {
                    assert!(
                        *command == other.split(' ').nth(1).unwrap() || !stderr.contains(other),
                        "{args:?}: {stderr}"
                    );
                }
            }
            None => assert_eq!(
                lines[1..],
                ["Run 'swarm help' for the list of commands."],
                "{args:?}"
            ),
        }
        if args.first() == Some(&"run") {
            assert_eq!(lines[1], RUN_USAGE);
        }
    }
}

#[test]
fn a_blank_gate_full_cmd_in_swarm_toml_is_rejected_as_the_test_command() {
    let dir = std::env::temp_dir().join(format!("swarm-help-blank-full-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("swarm.toml"),
        "[gate]\nfull_cmd = \"  \"\n[slots]\ndisk_floor_gb = 0\n",
    )
    .unwrap();
    // No test command: the blank [gate] full_cmd must not stand in for one.
    let out = swarm(&[
        "run",
        dir.to_str().unwrap(),
        "b",
        "run-dir",
        "--timeout",
        "5",
        "task",
        "--",
        "sh",
    ]);
    let _ = std::fs::remove_dir_all(&dir);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    assert!(
        stderr.starts_with("swarm run: <test-command> must not be empty"),
        "{stderr}"
    );
}

#[test]
fn help_lists_commands_and_explains_each_one() {
    let overview = swarm(&["help"]);
    assert_eq!(overview.status.code(), Some(0));
    assert!(overview.stderr.is_empty());
    let listing = text(&overview.stdout);
    assert_eq!(text(&swarm(&["--help"]).stdout), listing);
    assert_eq!(text(&swarm(&["-h"]).stdout), listing);
    assert!(listing.ends_with("Run 'swarm help <command>' for a command's options.\n"));
    assert!(listing.lines().count() < 45, "{listing}");
    let everyday = listing
        .split_once("Everyday work\n")
        .unwrap()
        .1
        .split_once("\nReview and publication")
        .unwrap()
        .0;
    let names: Vec<_> = everyday
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    assert_eq!(
        names,
        ["init", "plan", "run", "goal", "improve", "inspect", "resume", "pr"]
    );
    let commands = [
        "init",
        "merge",
        "run",
        "calibrate",
        "slots",
        "broker",
        "heavy",
        "land-staged",
        "goal",
        "plan",
        "challenge",
        "improve",
        "verify",
        "inspect",
        "next",
        "autopilot",
        "feedback",
        "memory",
        "pr",
        "resume",
        "rollback",
        "viz",
        "mcp",
        "workspace",
    ];
    for command in commands {
        let entry = format!("  {command} ");
        assert_eq!(
            listing.lines().filter(|l| l.starts_with(&entry)).count(),
            1,
            "{command}: {listing}"
        );
        let help = swarm(&["help", command]);
        assert_eq!(help.status.code(), Some(0), "{command}");
        assert!(help.stderr.is_empty(), "{command}");
        let page = text(&help.stdout);
        assert!(page.starts_with(&format!("swarm {command}: ")), "{page}");
        assert!(
            page.contains(&format!("\nusage: swarm {command}")),
            "{page}"
        );
        // `<command> --help` and `-h` print the same page and run nothing.
        assert_eq!(text(&swarm(&[command, "--help"]).stdout), page, "{command}");
        assert_eq!(text(&swarm(&[command, "-h"]).stdout), page, "{command}");
        assert_eq!(swarm(&[command, "--help"]).status.code(), Some(0));
        // Option descriptions are wrapped; only a usage line may run long.
        for line in page.lines().filter(|l| !l.contains("swarm ")) {
            assert!(line.len() <= 80, "{command}: {line}");
        }
    }
    let run = text(&swarm(&["help", "run"]).stdout);
    for group in [
        "Landing mode:",
        "Gates:",
        "Integrity:",
        "Lifecycle:",
        "Limits:",
        "Assists:",
        "Experimental:",
    ] {
        assert!(run.contains(&format!("\n{group}\n")), "{group}: {run}");
    }
}

const RETIRED: &[&str] = &[
    "--hedge",
    "--hedge-stall",
    "--rescue-runner",
    "--notes",
    "--shard-queue",
    "--batch",
];

/// Whether the `swarm run` parser accepts `flag`. Without a task file the
/// command stops at a usage error before anything runs, and only an option
/// the parser does not know is called unknown.
fn run_accepts(flag: &str) -> bool {
    let out = swarm(&["run", "repo", "b", "run-dir", "true", flag, "--", "sh"]);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{flag}: {stderr}");
    assert!(!stderr.contains("internal error"), "{flag}: {stderr}");
    if RETIRED.contains(&flag) {
        assert!(
            stderr.starts_with(&format!("swarm run: {flag} was removed.")),
            "{stderr}"
        );
        return false;
    }
    !stderr.starts_with(&format!("swarm run: unknown option '{flag}'"))
}

#[test]
fn every_option_the_run_parser_accepts_is_in_its_help() {
    let help = text(&swarm(&["help", "run"]).stdout);
    let documented = options_in(&help);
    assert!(documented.len() > 40, "{documented:?}");
    // Everything documented is accepted by the parser...
    for flag in &documented {
        assert!(run_accepts(flag), "{flag} is in the help but not accepted");
    }
    // ...and nothing spelled anywhere in the CLI's sources is accepted
    // without being documented.
    let sources = [
        include_str!("../src/main.rs"),
        include_str!("../src/review.rs"),
        include_str!("../src/autopilot.rs"),
        include_str!("../src/improve.rs"),
    ];
    let mut candidates: BTreeSet<String> = sources.iter().flat_map(|s| options_in(s)).collect();
    candidates.extend(["--definitely-not-an-option".to_owned(), "--h".to_owned()]);
    // `--help` is answered before the parser is reached.
    candidates.remove("--help");
    assert!(candidates.len() > documented.len());
    for flag in &candidates {
        assert_eq!(
            run_accepts(flag),
            documented.contains(flag),
            "{flag}: accepted by `swarm run` and documented in `swarm help run` must agree"
        );
    }
}

#[test]
fn every_option_in_the_cli_sources_is_documented_for_some_command() {
    let mut documented = BTreeSet::new();
    let overview = text(&swarm(&["help"]).stdout);
    for line in overview.lines().filter(|l| l.starts_with("  ")) {
        let name = line.split_whitespace().next().unwrap();
        if !name.starts_with('-') && name != "help" && !line.starts_with("   ") {
            documented.extend(options_in(&text(&swarm(&["help", name]).stdout)));
        }
    }
    documented.extend(["--help".to_owned(), "--version".to_owned()]);
    for source in [
        include_str!("../src/main.rs"),
        include_str!("../src/review.rs"),
        include_str!("../src/autopilot.rs"),
        include_str!("../src/improve.rs"),
    ] {
        // Only string literals: an option a parser matches on is written as one.
        let source = source.split("#[cfg(test)]\nmod tests").next().unwrap();
        for literal in source.split('"').skip(1).step_by(2) {
            for flag in options_in(literal) {
                let git_argument = matches!(
                    flag.as_str(),
                    "--show-toplevel"
                        | "--git-common-dir"
                        | "--quiet"
                        | "--short"
                        | "--verify"
                        | "--is-ancestor"
                        | "--hard"
                );
                let runner_argument = [
                    "--model",
                    "--effort",
                    "--permission-mode",
                    "--strict-mcp-config",
                    "--max-budget-usd",
                    "--output-format",
                    "--allowedTools",
                    "--sandbox",
                ]
                .iter()
                .any(|known| known.starts_with(flag.as_str()));
                assert!(
                    documented.contains(&flag)
                        || git_argument
                        || runner_argument
                        || RETIRED.contains(&flag.as_str()),
                    "{flag} appears in the CLI sources but in no `swarm help <command>` page"
                );
            }
        }
    }
}

#[test]
fn inspect_given_a_run_directory_says_so_and_names_the_run_option() {
    let dir = std::env::temp_dir().join(format!("swarm-inspect-run-dir-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("results.tsv"), "").unwrap();
    let out = swarm(&["inspect", dir.to_str().unwrap()]);
    let stderr = text(&out.stderr);
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(!out.status.success());
    assert!(stderr.contains("is a run directory"), "{stderr}");
    assert!(stderr.contains("--run"), "{stderr}");
    assert!(stderr.contains(dir.to_str().unwrap()), "{stderr}");
}

#[test]
fn invalid_help_and_ambiguous_review_inputs_are_usage_errors() {
    let out = swarm(&["help", "goal", "extra"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("extra"));
    for args in [
        &["next", "repo", "--policy", "missing", "--autopilot"][..],
        &[
            "feedback",
            "repo",
            "--autopilot",
            "--policy=missing",
            "--reject",
            "id",
            "--reason",
            "why",
        ],
    ] {
        let out = swarm(args);
        let message = text(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{message}");
        assert!(
            message.contains("--policy") && message.contains("--autopilot"),
            "{message}"
        );
    }
}

#[test]
fn retired_daemon_names_the_local_alternative() {
    let out = swarm(&["daemon", "serve"]);
    assert_eq!(out.status.code(), Some(2));
    let error = text(&out.stderr);
    assert!(
        error.contains("daemon") && error.contains("--jobs") && error.contains("0.3.0"),
        "{error}"
    );
}

#[test]
fn removed_notes_option_explains_how_to_migrate() {
    for option in ["--notes", "--notes=true"] {
        let output = swarm(&[
            "run", "repo", "branch", "run-dir", "true", option, "task.md", "--", "runner",
        ]);
        assert!(!output.status.success());
        let error = text(&output.stderr);
        assert!(error.contains("--notes was removed"), "{error}");
        assert!(error.contains("--collaboration messages"), "{error}");
        assert!(error.contains("--collaboration adaptive"), "{error}");
    }
    let help = swarm(&["help", "run"]);
    assert!(!text(&help.stdout).contains("--notes"));
}
