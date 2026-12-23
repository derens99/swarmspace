#[path = "collaboration_dashboard.rs"]
mod collaboration_dashboard;
#[path = "collaboration_status.rs"]
mod collaboration_status;
#[path = "foundation.rs"]
mod foundation;
#[path = "landing_races_and_evictions.rs"]
mod landing_races_and_evictions;
#[path = "plan_changes.rs"]
mod plan_changes;
#[path = "run_loop_guards.rs"]
mod run_loop_guards;
#[path = "run_start_errors.rs"]
mod run_start_errors;
#[path = "tiered_publication.rs"]
mod tiered_publication;
#[path = "v02_integration.rs"]
mod v02_integration;
#[path = "wave2_runtime.rs"]
mod wave2_runtime;
#[path = "wave4_runtime.rs"]
mod wave4_runtime;

use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::sync::atomic::{AtomicU64, Ordering};

// Only tests that need a private default broker or cache re-exec. Pass the
// full libtest name so an isolated subprocess cannot match another module.
fn in_isolated_home() -> bool {
    let thread = std::thread::current();
    let test = thread.name().expect("libtest test name");
    if std::env::var("SWARM_ISOLATED_TEST").as_deref() == Ok(test) {
        fs::create_dir(std::env::var_os("SWARM_HOME").unwrap()).unwrap();
        return true;
    }

    static NEXT: AtomicU64 = AtomicU64::new(0);
    // A short, atomically created private directory fits macOS sun_path.
    let home = std::path::Path::new("/tmp").join(format!(
        "sw-iso-{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
    let swarm_home = home.join(".swarm");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env("SWARM_ISOLATED_TEST", test)
        .env("HOME", &home)
        .env("SWARM_HOME", &swarm_home)
        .env("SWARM_BROKER_SOCK", swarm_home.join("broker.sock"))
        .output();
    let started = swarm_home.is_dir();
    fs::remove_dir_all(home).unwrap();
    let output = output.expect("run isolated test");
    assert!(
        output.status.success() && started,
        "{test} ({})\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    false
}
