#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};
use swarm_queue::config::repo_id_for;
use swarm_queue::json::parse_json;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cli_and_mcp_show_the_same_slot_status() {
    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp =
        Scratch(std::env::temp_dir().join(format!("swarm-slots-{}-{id}", std::process::id())));
    let repo = tmp.0.join("repo");
    let home = tmp.0.join("home");
    fs::create_dir_all(&repo).unwrap();
    let init = swarm_exec::process::git_command(&repo)
        .arg("init")
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let slot = home.join("slots").join(repo_id_for(&repo)).join("worker-1");
    fs::create_dir_all(slot.join("tree")).unwrap();
    fs::write(slot.join("tree/file"), b"contents").unwrap();
    fs::create_dir_all(slot.join("derived")).unwrap();
    fs::write(slot.join("derived/file"), b"derived").unwrap();
    fs::write(
        slot.join("meta.tsv"),
        "head_sha\t1234567890abcdef\nbuilt_sha\tabc\nbuild_dirty\ttrue\n",
    )
    .unwrap();

    let cli = Command::new(env!("CARGO_BIN_EXE_swarm"))
        .env("SWARM_HOME", &home)
        .args(["slots", "status"])
        .arg(&repo)
        .output()
        .unwrap();
    assert!(
        cli.status.success(),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    let cli_text = String::from_utf8(cli.stdout).unwrap();

    let mut server = Command::new(env!("CARGO_BIN_EXE_swarm"))
        .env("SWARM_HOME", &home)
        .args(["mcp", "--data-dir"])
        .arg(tmp.0.join("mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(server.stdin.take().unwrap(),
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{{\"name\":\"swarm_slots\",\"arguments\":{{\"repo\":\"{}\"}}}}}}",
        swarm_queue::events::json_escape(&repo.display().to_string())).unwrap();
    let output = server.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply = parse_json(std::str::from_utf8(&output.stdout).unwrap().trim()).unwrap();
    let result = reply.get("result").unwrap();
    assert_eq!(result.get("isError").unwrap().as_bool(), Some(false));
    let mcp_text = result.get("content").unwrap().as_arr().unwrap()[0]
        .get("text")
        .unwrap()
        .as_str()
        .unwrap();
    let cli_lines: Vec<_> = cli_text.lines().collect();
    let mcp_lines: Vec<_> = mcp_text.lines().collect();
    assert_eq!(cli_lines.len(), 2);
    assert_eq!(mcp_lines.len(), 2);
    // Free space is sampled separately and may change between calls.
    assert_eq!(
        cli_lines[0].split(" free=").next(),
        mcp_lines[0].split(" free=").next()
    );
    assert!(cli_lines[0].contains(" free="));
    assert!(mcp_lines[0].contains(" free="));
    assert_eq!(cli_lines[1], mcp_lines[1]);
    assert!(cli_lines[1].contains("worker-1 locked=false tree="));
    assert!(cli_lines[1].ends_with("head=1234567890ab built=abc dirty=true"));
}
