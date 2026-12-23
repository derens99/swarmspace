//! `swarm_start` launches `swarm run` in the background. A request that
//! `swarm run` would refuse must fail the tool call with the reason instead of
//! answering "Started". The server makes the same checks itself before it
//! starts anything, so the answer does not depend on how fast a child exits.
#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("swarm-{}-{id}-{label}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// One `tools/call` against a fresh `swarm mcp`; returns (is_error, raw reply).
fn mcp_call(home: &Path, data: &Path, name: &str, args: &str) -> (bool, String) {
    let mut server = Command::new(env!("CARGO_BIN_EXE_swarm"))
        .env("SWARM_HOME", home)
        .env_remove("SWARM_DEFAULT_RUNNER")
        .args(["mcp", "--data-dir"])
        .arg(data)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    writeln!(
        server.stdin.take().unwrap(),
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{name}","arguments":{args}}}}}"#
    )
    .unwrap();
    let out = server.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (text.contains("\"isError\":true"), text)
}

#[test]
fn swarm_start_fails_when_swarm_run_would_refuse_the_request() {
    let tmp = Scratch::new("mcp-start-refused");
    let home = tmp.0.join("home");
    let data = tmp.0.join("mcp-data");
    // A plain directory is not a repository.
    let not_a_repo = tmp.0.join("not-a-repo");
    fs::create_dir(&not_a_repo).unwrap();
    let run_dir = tmp.0.join("run");
    let start = |repo: &Path| {
        let args = format!(
            r#"{{"repo":"{}","run_dir":"{}","test_cmd":"true","tasks":[{{"name":"a","prompt":"do it"}}],"runner":["true"]}}"#,
            repo.display(),
            run_dir.display()
        );
        mcp_call(&home, &data, "swarm_start", &args)
    };
    for repo in [not_a_repo.clone(), tmp.0.join("no-such-repo")] {
        let (is_error, reply) = start(&repo);
        assert!(is_error, "{reply}");
        assert!(!reply.contains("Started swarm run"), "{reply}");
        // The reply names what was wrong and says that nothing started.
        let name = repo.file_name().unwrap().to_str().unwrap();
        assert!(reply.contains(name), "{reply}");
        assert!(reply.contains("no run was created"), "{reply}");
    }
    // Refused before any task file, log or registry entry was written.
    assert!(!run_dir.exists());
    for left in ["tasks", "logs", "runs.tsv"] {
        assert!(!data.join(left).exists(), "a refused start left {left}");
    }
    assert!(!home.join("runs.tsv").exists());
}
