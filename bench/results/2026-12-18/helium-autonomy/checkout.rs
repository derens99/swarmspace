// Compile against the release swarm_exec rlib for each revision.
// Arguments: a Boltons source repository and a fresh private scratch path.
use std::{env, fs, io, path::PathBuf, time::Instant};
use swarm_exec::{
    process::git,
    worker_git::{create_detached_checkout, read_tree_file, remove_checkout},
};

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).map(PathBuf::from).collect();
    let base = "1d525271754ed7aea7f2347ed16ddbcedb1097a3";
    fs::create_dir(&args[1])?;
    let tree = args[1].join("gate");
    let start = Instant::now();
    create_detached_checkout(&args[0], &tree, base)?;
    let elapsed = start.elapsed().as_micros();
    assert!(!read_tree_file(&tree, "boltons/cacheutils.py", 1_048_576)?.is_empty());
    assert_eq!(git(&tree, &["rev-parse", "HEAD"])?.trim(), base);
    assert!(git(&tree, &["status", "--porcelain"])?.trim().is_empty());
    remove_checkout(&tree)?;
    println!("{elapsed}");
    Ok(())
}
