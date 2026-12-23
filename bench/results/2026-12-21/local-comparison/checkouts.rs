use std::{env, io, path::Path, process::ExitCode};
use swarm_exec::{
    process::{gate_shell, git},
    worker_git,
};
use swarm_queue::RunContext;
fn main() -> io::Result<ExitCode> {
    let args: Vec<_> = env::args().collect();
    let root = Path::new(&args[2]);
    match args[1].as_str() {
        "checkout" => worker_git::create_detached_checkout(root, Path::new(&args[3]), &args[4])?,
        "git" => print!(
            "{}",
            git(
                root,
                &args[3..].iter().map(String::as_str).collect::<Vec<_>>()
            )?
        ),
        "check" => {
            let ctx = RunContext::new(false, false);
            ctx.set_gate_wrapper(Some(&args[3]));
            if !gate_shell(&ctx, &args[4], root).status()?.success() {
                return Ok(ExitCode::FAILURE);
            }
        }
        "accept" => {
            let bytes = worker_git::read_tree_file(root, &args[4], 500_000)?;
            worker_git::write_tree_file(Path::new(&args[3]), &args[4], &bytes, false)?;
        }
        _ => panic!("invalid action"),
    }
    Ok(ExitCode::SUCCESS)
}
