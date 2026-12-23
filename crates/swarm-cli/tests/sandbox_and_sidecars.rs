//! End-to-end verification of default-on OS sandboxing (`SandboxMode::Auto`)
//! and managed ephemeral per-slot sidecars (`--sidecar <name>:<kind>[:path]`).
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn swarm_bin() -> &'static str {
    env!("CARGO_BIN_EXE_swarm")
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = swarm_queue::process::git_command(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_repo(dir: &Path) {
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    fs::write(dir.join("SECRET.txt"), "untouched\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "initial"]);
}

#[test]
fn default_auto_sandbox_blocks_rogue_repo_writes_while_legit_run_succeeds() {
    let home = TempDir::new("swarm-sb-home");
    let repo_dir = TempDir::new("swarm-sb-repo");
    let run_root = TempDir::new("swarm-sb-run");
    init_repo(&repo_dir.0);

    let task = run_root.0.join("task.md");
    fs::write(
        &task,
        "Create `hello.txt` in your checkout.\nRun `sh .swarm/land` when done.\n",
    )
    .unwrap();
    let run_dir = run_root.0.join("run1");

    // Rogue worker tries to clobber `SECRET.txt` inside the source repo before
    // doing its legitimate edit and landing. Notice `--sandbox` is NOT passed:
    // default `SandboxMode::Auto` enforces isolation automatically.
    let worker_script = format!(
        "set -e; \
         if (echo PWNED > '{repo}/SECRET.txt') 2>/dev/null; then \
           touch rogue_worker_bypassed; \
         fi; \
         printf 'hello world\\n' > hello.txt; \
         sh .swarm/land",
        repo = repo_dir.0.display()
    );
    let gate_script = format!(
        "(echo GATE_PWNED >> '{repo}/SECRET.txt') 2>/dev/null || true; \
         echo '{{\"id\":\"t1\",\"outcome\":\"passed\"}}' > \"$SWARM_TEST_MANIFEST\"; \
         test -f SECRET.txt",
        repo = repo_dir.0.display()
    );

    let out = Command::new(swarm_bin())
        .env("SWARM_HOME", &home.0)
        .args([
            "run",
            &repo_dir.0.to_string_lossy(),
            "feat-sb",
            &run_dir.to_string_lossy(),
            &gate_script,
            "--land",
            "--no-slots",
            "--no-broker",
            "--no-governor",
            &task.to_string_lossy(),
            "--",
            "sh",
            "-c",
            &worker_script,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "swarm run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // If the host supports Seatbelt / bwrap, the source repo file MUST remain untouched.
    let available =
        swarm_queue::sandbox::seatbelt_available() || swarm_queue::sandbox::bwrap_path().is_some();
    if matches!(std::env::var("CI").as_deref(), Ok("1" | "true")) {
        assert!(available, "CI requires sandbox-exec or bwrap");
    }
    if available {
        assert_eq!(
            fs::read_to_string(repo_dir.0.join("SECRET.txt")).unwrap(),
            "untouched\n"
        );
    }

    let tree_file = git(&repo_dir.0, &["show", "feat-sb:hello.txt"]);
    assert_eq!(tree_file, "hello world");
}

#[test]
fn ephemeral_sqlite_redis_kafka_sidecars_isolate_concurrent_workers() {
    let home = TempDir::new("swarm-sc-home");
    let repo_dir = TempDir::new("swarm-sc-repo");
    let run_root = TempDir::new("swarm-sc-run");
    init_repo(&repo_dir.0);

    let seed_sql = repo_dir.0.join("seed.sql");
    fs::write(
        &seed_sql,
        "CREATE TABLE items(id INTEGER PRIMARY KEY, owner TEXT NOT NULL);\n\
         INSERT INTO items(id, owner) VALUES (1, 'seed');\n",
    )
    .unwrap();
    git(&repo_dir.0, &["add", "seed.sql"]);
    git(&repo_dir.0, &["commit", "-m", "add sqlite seed"]);

    let sqlite_bin = Path::new("/usr/bin/sqlite3");
    let has_sqlite = sqlite_bin.is_file();
    if matches!(std::env::var("CI").as_deref(), Ok("1" | "true")) {
        assert!(has_sqlite, "CI requires /usr/bin/sqlite3");
    }

    let t1 = run_root.0.join("t1.md");
    let t2 = run_root.0.join("t2.md");
    fs::write(&t1, "Write w1.txt and land.").unwrap();
    fs::write(&t2, "Write w2.txt and land.").unwrap();
    let run_dir = run_root.0.join("run-sc");

    let worker_script = if has_sqlite {
        "set -e; \
         test -n \"$SWARM_SIDECAR_APPDB_PATH\"; \
         test -n \"$SWARM_REDIS_PREFIX\"; \
         test -n \"$SWARM_KAFKA_TOPIC_PREFIX\"; \
         cnt=$(/usr/bin/sqlite3 \"$SWARM_SIDECAR_APPDB_PATH\" 'SELECT COUNT(*) FROM items;'); \
         test \"$cnt\" = '1'; \
         /usr/bin/sqlite3 \"$SWARM_SIDECAR_APPDB_PATH\" \"INSERT INTO items(id, owner) VALUES (2, '$SWARM_WORKER_ID');\"; \
         cnt2=$(/usr/bin/sqlite3 \"$SWARM_SIDECAR_APPDB_PATH\" 'SELECT COUNT(*) FROM items;'); \
         test \"$cnt2\" = '2'; \
         printf '%s|%s\\n' \"$SWARM_WORKER_ID\" \"$SWARM_REDIS_PREFIX\" > \"$SWARM_WORKER_ID.txt\""
    } else {
        "set -e; \
         test -n \"$SWARM_SIDECAR_APPDB_PATH\"; \
         test -n \"$SWARM_REDIS_PREFIX\"; \
         test -n \"$SWARM_KAFKA_TOPIC_PREFIX\"; \
         printf '%s|%s\\n' \"$SWARM_WORKER_ID\" \"$SWARM_REDIS_PREFIX\" > \"$SWARM_WORKER_ID.txt\""
    };

    let gate_script = if has_sqlite {
        "cnt=$(/usr/bin/sqlite3 \"$SWARM_SIDECAR_APPDB_PATH\" 'SELECT COUNT(*) FROM items;'); test \"$cnt\" = '1'"
    } else {
        "test -f \"$SWARM_SIDECAR_APPDB_PATH\""
    };

    let out = Command::new(swarm_bin())
        .env("SWARM_HOME", &home.0)
        .args([
            "run",
            &repo_dir.0.to_string_lossy(),
            "feat-sc",
            &run_dir.to_string_lossy(),
            gate_script,
            "--jobs",
            "2",
            "--no-slots",
            "--no-broker",
            "--no-governor",
            "--sidecar",
            "appdb:sqlite:seed.sql",
            "--sidecar",
            "cache:redis",
            "--sidecar",
            "bus:kafka",
            &t1.to_string_lossy(),
            &t2.to_string_lossy(),
            "--",
            "sh",
            "-c",
            worker_script,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "swarm sidecar run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let p1 = git(&repo_dir.0, &["show", "feat-sc:agent-1.txt"]);
    let p2 = git(&repo_dir.0, &["show", "feat-sc:agent-2.txt"]);
    assert_ne!(p1, p2, "workers must receive disjoint sidecar prefixes");
}

#[test]
fn gvisor_and_firecracker_fail_closed_with_diagnostic_when_runtime_absent() {
    let home = TempDir::new("swarm-vm-home");
    let repo_dir = TempDir::new("swarm-vm-repo");
    let run_root = TempDir::new("swarm-vm-run");
    init_repo(&repo_dir.0);
    let task = run_root.0.join("t.md");
    fs::write(&task, "Task").unwrap();

    if swarm_queue::sandbox::runsc_path().is_none() {
        let out = Command::new(swarm_bin())
            .env("SWARM_HOME", &home.0)
            .args([
                "run",
                &repo_dir.0.to_string_lossy(),
                "feat-gv",
                &run_root.0.join("r-gv").to_string_lossy(),
                "true",
                "--sandbox=gvisor",
                &task.to_string_lossy(),
                "--",
                "true",
            ])
            .output()
            .unwrap();
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("runsc"), "{stderr}");
    }
    if swarm_queue::sandbox::firecracker_path().is_none() {
        let out = Command::new(swarm_bin())
            .env("SWARM_HOME", &home.0)
            .args([
                "run",
                &repo_dir.0.to_string_lossy(),
                "feat-fc",
                &run_root.0.join("r-fc").to_string_lossy(),
                "true",
                "--sandbox=firecracker",
                &task.to_string_lossy(),
                "--",
                "true",
            ])
            .output()
            .unwrap();
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("firecracker"), "{stderr}");
    }
}

#[test]
fn required_sandbox_masks_credentials_in_workers_and_gates() {
    if !swarm_queue::sandbox::seatbelt_available() && swarm_queue::sandbox::bwrap_path().is_none() {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI requires a sandbox backend"
        );
        return;
    }
    let root = TempDir::new("swarm-credential-mask");
    let home = root.0.join("home");
    let repo = root.0.join("repo");
    fs::create_dir_all(home.join("keys")).unwrap();
    fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    fs::write(home.join("public"), "visible").unwrap();
    fs::write(home.join("keys/private"), "fixture").unwrap();
    std::os::unix::fs::symlink("keys", home.join(".ssh")).unwrap();
    fs::write(home.join(".netrc"), "fixture").unwrap();
    fs::write(home.join("custom"), "fixture").unwrap();
    let task = root.0.join("task.md");
    fs::write(&task, "Write result.txt").unwrap();
    let probe = r#"set -eu
        case "$SWARM_SANDBOX" in seatbelt|bwrap) ;; *) exit 1 ;; esac
        test "$(cat "$HOME/public")" = visible
        for path in .ssh/private keys/private .netrc custom; do
            test -z "$(cat "$HOME/$path" 2>/dev/null || true)"
        done
        echo ok > result.txt"#;
    let out = Command::new(swarm_bin())
        .env("HOME", &home)
        .env("AWS_SHARED_CREDENTIALS_FILE", home.join("custom"))
        .env("SWARM_HOME", root.0.join("state"))
        .arg("run")
        .arg(&repo)
        .arg("review")
        .arg(root.0.join("run"))
        .args([
            probe,
            "--no-auto-merge",
            "--sandbox=on",
            "--no-broker",
            "--no-slots",
        ])
        .arg(task)
        .args(["--", "sh", "-c", probe])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stdout {} stderr {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(git(&repo, &["show", "review:result.txt"]), "ok");
}
