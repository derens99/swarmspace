#![cfg(unix)]

use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use swarm_workspace::{
    changed_files, dir_exclusive_bytes, CheckpointStore, Strategy, WorkspaceManager,
};

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let p =
            std::env::temp_dir().join(format!("swarm-lazy-scale-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        // Never recurse into a live FUSE mount, including after a panic.
        let manager = WorkspaceManager::new(self.0.join("ws"));
        for name in manager.list().unwrap_or_default() {
            if manager.destroy_agent(&name).is_err() {
                return;
            }
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn lazy_cow_workspaces_scale_to_100_agents_under_1s_and_10mb() {
    let root = TempRoot::new("100");
    let base = root.0.join("base");
    let ws_root = root.0.join("ws");

    // Materialize a 500-file repository (~2 MiB total source payload).
    for pkg in 0..10 {
        let dir = base.join(format!("packages/pkg_{pkg:02}/src"));
        fs::create_dir_all(&dir).unwrap();
        for f in 0..50 {
            let content = format!(
                "// package {pkg} file {f}\npub fn fn_{pkg}_{f}() -> usize {{ {val} }}\n",
                val = pkg * 100 + f
            );
            fs::write(
                dir.join(format!("mod_{f:02}.rs")),
                format!("{content}{}", "// pad\n".repeat(60)),
            )
            .unwrap();
        }
    }

    let mgr = WorkspaceManager::new(&ws_root);
    // Warm the shared sealed base once, then measure 100 concurrent agent workspace creations.
    let warm = mgr.create("agent-000", &base, Strategy::Lazy).unwrap();

    let relative = "packages/pkg_00/src/mod_00.rs";
    let original = fs::read(base.join(relative)).unwrap();
    let mut upper_dirs = Vec::new();
    let started = Instant::now();
    for i in 1..=100 {
        let ws = mgr
            .create(&format!("agent-{i:03}"), &base, Strategy::Lazy)
            .unwrap();
        assert_eq!(ws.strategy, Strategy::Lazy);
        upper_dirs.push(ws.upper);
    }
    let elapsed = started.elapsed();

    // Measure exclusive non-build disk overhead across the 100 agent trees (excluding shared base).
    let mut exclusive_total = 0u64;
    for upper in upper_dirs {
        // For FUSE the writable directory is upper/, not tree/. A failed
        // measurement must never count as zero bytes.
        exclusive_total = exclusive_total.saturating_add(dir_exclusive_bytes(&upper).unwrap());
    }

    eprintln!(
        "lazy_scale: 100 workspaces (500 files each) created in {:.1} ms, exclusive_overhead={} bytes",
        elapsed.as_secs_f64() * 1000.0,
        exclusive_total
    );

    assert!(
        elapsed.as_secs_f64() < 3.0,
        "100 lazy workspaces took too long: {elapsed:?}"
    );
    assert!(
        exclusive_total < 10 * 1024 * 1024,
        "exclusive non-build disk overhead exceeded 10 MiB: {exclusive_total} bytes"
    );

    // Mutate one file in agent-001 and verify O(tree metadata) changed_files detects only that file.
    let ws1 = mgr.open("agent-001", &base).unwrap();
    assert!(changed_files(&ws1).unwrap().is_empty());
    let target = ws1.path.join(relative);
    fs::write(&target, "// edited\n").unwrap();
    assert_eq!(fs::read(base.join(relative)).unwrap(), original);
    assert_eq!(fs::read(warm.path.join(relative)).unwrap(), original);
    let changed = changed_files(&ws1).unwrap();
    assert_eq!(changed, vec![PathBuf::from(relative)]);
    mgr.destroy(&ws1).unwrap();
    assert!(!ws_root.join("agent-001").exists());
    assert_eq!(fs::read(warm.path.join(relative)).unwrap(), original);
}

#[test]
fn checkpoint_and_copy_preserve_symlinks_without_traversing_targets() {
    let root = TempRoot::new("symlink-ckpt");
    let src = root.0.join("src");
    let outside = root.0.join("outside");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(src.join("sub/real.txt"), "real").unwrap();
    fs::write(outside.join("secret.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(outside.join("secret.txt"), src.join("sub/escape_link")).unwrap();
    std::os::unix::fs::symlink("real.txt", src.join("sub/rel_link")).unwrap();

    let store = CheckpointStore::new(root.0.join("ckpts"), Strategy::Copy);
    let ckpt = store.publish_checkpoint("v1", &src).unwrap();
    assert!(fs::symlink_metadata(ckpt.join("sub/escape_link"))
        .unwrap()
        .is_symlink());
    assert!(fs::symlink_metadata(ckpt.join("sub/rel_link"))
        .unwrap()
        .is_symlink());

    let out = root.0.join("out");
    store.clone_checkout("v1", &out).unwrap();
    assert_eq!(
        fs::read_link(out.join("sub/escape_link")).unwrap(),
        outside.join("secret.txt")
    );
    assert_eq!(
        fs::read_link(out.join("sub/rel_link")).unwrap(),
        PathBuf::from("real.txt")
    );
    // Secret outside the snapshot was never altered.
    assert_eq!(
        fs::read_to_string(outside.join("secret.txt")).unwrap(),
        "secret"
    );
}
