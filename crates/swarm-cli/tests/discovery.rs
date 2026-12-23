//! Exercise the same frozen probe used by discovery. Each invocation of
//! the candidate gets a separate temporary SWARM_HOME inside probe::observe.
use std::fs;
use std::path::{Path, PathBuf};
use swarm_queue::json::{obj, parse_json, string, JsonVal as J};

#[path = "../examples/discover/probe.rs"]
mod probe;
#[path = "../examples/discover/schema.rs"]
mod schema;

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const FIRST: &str = include_str!("../../../bench/results/2026-12-19/discovery/first.json");

fn replay(data: &str, label: &str) {
    let data = parse_json(data).unwrap();
    let findings = data.get("investigators").unwrap();
    let mut checks = Vec::new();
    for id in schema::list(&data, "selected").unwrap() {
        checks.push(obj([
            ("name", string(id)),
            (
                "example",
                string(findings.get(id).unwrap().to_json_string()),
            ),
        ]));
    }
    assert!(!checks.is_empty());
    let dir = std::env::temp_dir().join(format!("sw-discovery-{label}-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let dir = Temp(dir);
    let path = dir.0.join("repairs.json");
    fs::write(&path, obj([("checks", J::Arr(checks))]).to_json_string()).unwrap();
    assert!(probe::run(&path, Path::new(env!("CARGO_BIN_EXE_swarm"))).unwrap());
}

#[test]
fn reproduce_first_campaign_with_original_worker_assertions() {
    replay(FIRST, "first");
}

#[test]
fn only_bounded_read_only_probes_can_run() {
    let case = |args: &str| {
        parse_json(&format!(
            r#"{{"args":[{args}],"exit":0,"contains":[],"absent":[]}}"#
        ))
        .unwrap()
    };
    for args in [
        r#""run","repo""#,
        r#""autopilot","repo","--execute""#,
        r#""next","repo","--policy","x.json""#,
        r#""plan","repo","../task.md""#,
        r#""plan","repo","/a.md""#,
        r#""memory","repo","--memory-dir=../""#,
        r#""help",";exit""#,
        r#""help","$(whoami)""#,
    ] {
        assert!(probe::validate(&case(args)).is_err(), "{args}");
    }
    let mut value = case(r#""plan","repo","task.md""#);
    assert!(probe::validate(&value).is_ok());
    let J::Obj(ref mut map) = value else {
        unreachable!()
    };
    map.insert("files".into(), obj([("../task.md", string("outside"))]));
    assert!(probe::validate(&value).is_err());
    let J::Obj(ref mut map) = value else {
        unreachable!()
    };
    map.insert("files".into(), obj([("task.md", string("a".repeat(4097)))]));
    assert!(probe::validate(&value).is_err());
}

#[test]
fn rejects_extra_execution_fields_and_out_of_range_exits() {
    for payload in [
        r#"{"args":["help"],"exit":0,"contains":[],"absent":[],"command":"true"}"#,
        r#"{"args":["help"],"exit":127,"contains":[],"absent":[]}"#,
        r#"{"args":["help"],"exit":0,"contains":[""],"absent":[]}"#,
    ] {
        assert!(probe::validate(&parse_json(payload).unwrap()).is_err());
    }
}

#[path = "../examples/discover/selection.rs"]
mod selection;

#[test]
fn triage_can_veto_and_reorder_but_cannot_override_reproduction() {
    let items = parse_json(r#"{"a":1,"b":2,"c":3,"d":4}"#).unwrap();
    let audit =
        parse_json(r#"{"status":"audit","base":"base","failed":["a","b","c"],"passed":["d"]}"#)
            .unwrap();
    let rank = parse_json(
        r#"[
        {"id":"d","reason":"not reproduced","accept":true},
        {"id":"c","reason":"first","accept":true},
        {"id":"b","reason":"reject","accept":false},
        {"id":"a","reason":"second","accept":true}
    ]"#,
    )
    .unwrap();
    let ranked = selection::ranked(&items, &audit, &rank, "base").unwrap();
    assert_eq!(
        ranked.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        ["c", "a"]
    );
    assert_eq!(ranked[0].1, items.get("c").unwrap());
    assert!(selection::ranked(&items, &audit, &rank, "changed").is_err());
    let raw = rank.to_json_string();
    for bad in [
        raw.replace("\"a\"", "\"b\""),
        raw.replace("\"a\"", "\"unknown\""),
        raw.replace("\"first\"", "\"first\",\"paths\":[\"extra\"]"),
        "[]".into(),
    ] {
        assert!(selection::ranked(&items, &audit, &parse_json(&bad).unwrap(), "base").is_err());
    }
    for bad in [
        r#"{"status":"audit","base":"base","failed":["a","a","c"],"passed":["d"]}"#,
        r#"{"status":"audit","base":"base","failed":["a","b"],"passed":["d"]}"#,
    ] {
        assert!(selection::ranked(&items, &parse_json(bad).unwrap(), &rank, "base").is_err());
    }
}

#[test]
fn reproduce_second_campaign_with_original_worker_assertions() {
    replay(
        include_str!("../../../bench/results/2026-12-19/discovery/second.json"),
        "second",
    );
}

#[path = "../examples/discover/source_probe.rs"]
mod source_probe;

fn proposal(kind: &str, target: &str) -> J {
    let (failure, control) = if kind == "rust" {
        ("assert!(false)", "assert!(true)")
    } else {
        ("assert(false)", "assert(true)")
    };
    obj([
        ("title", string("bounded example")),
        ("reason", string("validation fixture")),
        ("impact", string("medium")),
        ("kind", string(kind)),
        ("target", string(target)),
        ("paths", J::Arr(vec![string(target)])),
        ("failure", string(failure)),
        ("control", string(control)),
    ])
}

#[test]
fn repository_probes_cover_each_crate_and_local_script_runtimes() {
    for package in [
        "core",
        "coord",
        "cli",
        "exec",
        "workspace",
        "queue",
        "syntax",
        "checks",
    ] {
        let path = format!("crates/swarm-{package}/src/lib.rs");
        source_probe::validate(&proposal("rust", &path)).unwrap();
    }
    for (kind, target) in [
        ("python", "bench/protocols/provider_lab.py"),
        ("python", "scripts/self-host.sh"),
        ("python", "plugins/codex/config.snippet.toml"),
        ("javascript", "crates/swarm-queue/src/blocks.js"),
    ] {
        source_probe::validate(&proposal(kind, target)).unwrap();
    }
}

#[test]
fn reject_out_of_scope_repository_probes_before_dispatch() {
    for (kind, target) in [
        ("rust", "/tmp/main.rs"),
        ("rust", "crates/swarm-queue/src/../lib.rs"),
        ("rust", "crates/swarm-cli/tests/cli.rs"),
        ("rust", "crates/swarm-core/build.rs"),
        ("rust", "crates/swarm-cli/examples/discover.rs"),
        ("python", "scripts/discover-repo.sh"),
        ("python", "bench/results/archive.py"),
        ("python", "bench/protocols/test_provider_lab.py"),
        ("python", "plugins/antigravity/app/dist/blocks-app.html"),
        ("shell", "scripts/install.sh"),
        ("javascript", "crates/swarm-queue/src/union.rs"),
    ] {
        assert!(
            source_probe::validate(&proposal(kind, target)).is_err(),
            "{kind} {target}"
        );
    }
    let value = proposal("rust", "crates/swarm-core/src/dag.rs").to_json_string();
    for bad in [
        value.replace("assert!(false)", "assert!(true)"),
        value.replace("assert!(false)", "assert!(std::process::Command::new())"),
        value.replace("assert!(false)", "assert!(include_str!(file))"),
        value.replace("assert!(false)", ""),
        value.replace("assert!(false)", &"assert".repeat(501)),
        value.replace("medium", "urgent"),
        value.replacen("dag.rs", "other.rs", 1),
        value.replacen('{', r#"{"shell":"true","#, 1),
    ] {
        assert!(source_probe::validate(&parse_json(&bad).unwrap()).is_err());
    }
    assert!(source_probe::run(Path::new("nonexistent-probe-policy.json")).is_err());
}

#[test]
fn source_probes_require_both_named_rust_results_and_consistent_exit() {
    use std::os::unix::process::ExitStatusExt;
    use std::process::{ExitStatus, Output};
    let output = |code, body: &str| Output {
        status: ExitStatus::from_raw(code << 8),
        stdout: body.as_bytes().to_vec(),
        stderr: vec![],
    };
    let red = "test foo::swarm_discovery_probe::failure ... FAILED\ntest foo::swarm_discovery_probe::control ... ok\n";
    let green = red.replace("FAILED", "ok");
    assert_eq!(
        source_probe::rust_result(&output(101, red)).unwrap(),
        [false, true]
    );
    assert_eq!(
        source_probe::rust_result(&output(0, &green)).unwrap(),
        [true, true]
    );
    for bad in [
        output(0, red),
        output(101, &green),
        output(0, ""),
        output(101, "error: compiler failure"),
        output(0, &green.repeat(2)),
        output(
            0,
            &green.replace("swarm_discovery", "other_swarm_discovery"),
        ),
        output(0, &green.replace("control", "other")),
    ] {
        assert!(source_probe::rust_result(&bad).is_err());
    }
}

#[test]
fn rust_probe_syntax_is_distinct_from_its_fixture_text() {
    let mut f = proposal("rust", "crates/swarm-syntax/src/lib.rs");
    for (body, valid) in [
        (r##"assert!("#[cfg(test)]".starts_with('#'));"##, true),
        ("#[test] fn injected() { assert!(true); }", false),
        (r#"let _ = "assert!(false)";"#, false),
        ("// assert_eq!(1, 1)", false),
        ("let assertion = true;", false),
        ("assert!(true); } fn extra() {", false),
        ("assert_eq! (1, 1); // #[test]", true),
        (
            r##"let s = r#"#[test] fn test() {}"#; assert_ne!(s, "");"##,
            true,
        ),
    ] {
        if let J::Obj(ref mut fields) = f {
            fields.insert("failure".into(), string(body));
        }
        assert_eq!(source_probe::validate(&f).is_ok(), valid, "{body}");
    }
}

#[test]
fn repository_investigator_responses_are_validated_independently() {
    let f = proposal("rust", "crates/swarm-syntax/src/lib.rs");
    let row = f.to_json_string();
    for raw in ["[{", "{}", "[{}]", &format!("[{row},{row}]")] {
        assert!(source_probe::proposal(raw).is_err());
    }
    assert_eq!(source_probe::proposal("[]").unwrap(), None);
    assert_eq!(
        source_probe::proposal(&format!("[{row}]")).unwrap(),
        Some(f)
    );
}

#[test]
fn archived_repository_probes_pass_validation_without_executing_them() {
    for (raw, count) in [
        (
            include_str!("../../../bench/results/2026-12-20/repository-discovery/probes.json"),
            51,
        ),
        (
            include_str!("../../../bench/results/2026-12-20/repository-discovery/pilot.json"),
            3,
        ),
        (
            include_str!(
                "../../../bench/results/2026-12-20/repository-discovery-reliability/probes.json"
            ),
            71,
        ),
    ] {
        let data = parse_json(raw).unwrap();
        let cases = data.as_obj().unwrap();
        assert_eq!(cases.len(), count);
        for (id, finding) in cases {
            source_probe::validate(finding).unwrap_or_else(|e| panic!("{id}: {e}"));
        }
    }
}

#[test]
fn script_errors_mentioning_assertions_do_not_count_as_failed_cases() {
    use std::os::unix::process::ExitStatusExt;
    use std::process::{ExitStatus, Output};
    let result = |python, error: &str| {
        source_probe::script_result(
            &Output {
                status: ExitStatus::from_raw(1 << 8),
                stdout: vec![],
                stderr: error.as_bytes().to_vec(),
            },
            python,
        )
    };
    assert!(result(true, "RuntimeError: AssertionError").is_err());
    assert!(result(false, "TypeError: ERR_ASSERTION").is_err());
    assert!(!result(true, "Traceback ...\nAssertionError: expected 2").unwrap());
    assert!(!result(false, "AssertionError [ERR_ASSERTION]: expected 2").unwrap());
}
