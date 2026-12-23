//! Two complementary fixes, a proposed property and an independent adapter.
use std::fs;
use std::process::Command;
use swarm_queue::json::{parse_json, JsonVal};
use swarm_queue::process::git_command;

#[test]
fn compares_repairs_replays_and_preserves_the_repository() {
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("swarm-challenge-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("value"), "base\n").unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@localhost"],
        &["add", "value"],
        &["commit", "-m", "base"],
    ] {
        assert!(git_command(&repo).args(args).status().unwrap().success());
    }
    let policy = root.join("policy");
    fs::write(
        &policy,
        format!(
            r#"{{
        "repository":"{}", "mode":"challenge", "path":"value", "task":"Support both inputs",
        "gate":"test ! -e extra", "probe":"sh {}/probe", "max":[2], "domain":"input",
        "wrapper":"sh {}/wrapper"
    }}"#,
            repo.display(),
            root.display(),
            root.display()
        ),
    )
    .unwrap();
    fs::write(
        root.join("wrapper"),
        r#"echo check >> "$(dirname "$0")/checks"
exec "$@"
"#,
    )
    .unwrap();
    fs::write(
        root.join("worker"),
        r#"set -eu
case "$(cat)" in
  "Role properties."*)
    if test "$MODE" = memory; then echo '[]'
    else echo '[["initial",[[0,1]],0]]'; fi ;;
  "Role A."*) echo A > value; echo ignored > extra ;;
  "Role B."*) echo B > value ;;
  "Role synthesis."*) if test "$MODE" = unknown; then grep -qx B value; else grep -qx A value; fi; echo both > value ;;
  *) exit 9 ;;
esac
"#,
    )
    .unwrap();
    fs::write(
        root.join("probe"),
        r#"set -eu
input=$(cat)
case "$input" in
  '[[0],[1],[2]]') ;;
  *) exit 9 ;;
esac
expected='"ok"'
if test "$MODE" = unknown; then expected=null; fi
first=ok; second=ok
case "$(cat value)" in
 A) second=no ;;
 B) first=no ;;
 both) if test "$MODE" = regress; then first=no; second=no; fi ;;
esac
echo "[[0],$expected,\"$first\"]"
echo "[[1],\"ok\",\"$second\"]"
echo '[[2],"ok","ok"]'
"#,
    )
    .unwrap();
    for (mode, ok, role, count) in [
        ("initial", true, "synthesis", 3),
        ("memory", true, "synthesis", 3),
        ("regress", false, "A", 3),
        ("unknown", false, "B", 3),
    ] {
        let out = root.join(mode);
        let result = Command::new(env!("CARGO_BIN_EXE_swarm"))
            .arg("challenge")
            .arg(&repo)
            .arg(&policy)
            .arg(&out)
            .args(["--", "sh"])
            .arg(root.join("worker"))
            .env("SWARM_HOME", root.join("home"))
            .env("MODE", mode)
            .output()
            .unwrap();
        let summary = parse_json(&String::from_utf8(result.stdout).unwrap())
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&result.stderr)));
        assert_eq!(result.status.success(), ok);
        assert_eq!(
            summary.get("recalled").and_then(JsonVal::as_u64),
            Some(if mode == "initial" { 0 } else { 2 })
        );
        assert_eq!(
            summary.get("author_valid").and_then(JsonVal::as_bool),
            Some(mode != "memory")
        );
        assert_eq!(summary.get("accepted").unwrap().as_bool(), Some(ok));
        assert_eq!(summary.get("cases").and_then(JsonVal::as_u64), Some(count));
        assert_eq!(
            summary.get("disagreements").and_then(JsonVal::as_u64),
            Some(2)
        );
        assert_eq!(
            summary.get("selected").and_then(JsonVal::as_str),
            Some(role)
        );
        assert_eq!(
            fs::read(out.join("selected.patch")).unwrap(),
            fs::read(out.join(format!("{role}.patch"))).unwrap()
        );
        assert_eq!(fs::read_to_string(repo.join("value")).unwrap(), "base\n");
    }
    assert_eq!(
        fs::read_to_string(root.join("checks"))
            .unwrap()
            .lines()
            .count(),
        36
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_scoped_pair_is_carried_together_through_self_review() {
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("swarm-pair-{}", std::process::id()));
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("pkg")).unwrap();
    for path in ["first", "pkg/second", "unrelated"] {
        fs::write(repo.join(path), "original\n").unwrap();
    }
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@localhost"],
        &["add", "."],
        &["commit", "-m", "fixture"],
    ] {
        assert!(git_command(&repo)
            .args(args)
            .output()
            .unwrap()
            .status
            .success());
    }
    let worker = root.join("worker");
    fs::write(&worker,r#"set -eu
case "$(cat)" in
    "Role solo."*) echo updated > first; echo changed > pkg/second; echo bad > unrelated ;;
    "Role review"*) grep -qx updated first; grep -qx changed pkg/second; grep -qx original unrelated ;;
    *) exit 9 ;;
esac
"#).unwrap();
    let invoke = |paths: &str| {
        let policy = root.join("policy");
        fs::write(&policy,format!(r#"{{
            "repository":"{}", "mode":"ordinary", "path":{paths}, "task":"Update both files",
            "gate":"grep -qx updated first && grep -qx changed pkg/second && grep -qx original unrelated"
        }}"#,repo.display())).unwrap();
        Command::new(env!("CARGO_BIN_EXE_swarm"))
            .arg("challenge")
            .arg(&repo)
            .arg(policy)
            .arg(root.join("out"))
            .args(["--", "sh"])
            .arg(&worker)
            .env("SWARM_HOME", root.join("home"))
            .output()
            .unwrap()
    };
    for bad in [
        r#"[]"#,
        r#"["first","first"]"#,
        r#"["first","../outside"]"#,
        r#"["first","missing"]"#,
    ] {
        assert!(!invoke(bad).status.success());
        assert!(!root.join("out").exists());
    }
    let scope = r#"["first","pkg/second"]"#;
    let output = invoke(scope);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let summary = parse_json(std::str::from_utf8(&output.stdout).unwrap()).unwrap();
    assert_eq!(summary.get("path"), Some(&parse_json(scope).unwrap()));
    let hashes = summary.get("candidates").unwrap().as_arr().unwrap()[3]
        .get("sha256")
        .unwrap()
        .as_arr()
        .unwrap();
    assert_eq!(hashes.len(), 2);
    assert_ne!(hashes[0], hashes[1]);
    let patch = fs::read_to_string(root.join("out/selected.patch")).unwrap();
    assert!(
        patch.contains("+updated") && patch.contains("+changed") && !patch.contains("unrelated")
    );
    assert!(git_command(&repo)
        .args(["status", "--porcelain"])
        .output()
        .unwrap()
        .stdout
        .is_empty());
    fs::remove_dir_all(root).unwrap();
}
