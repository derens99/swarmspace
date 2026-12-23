//! Narrow bridge for bench/campaign. All arguments come from the trusted driver.
use std::{
    env,
    io::{self, Write},
    path::Path,
    process::ExitCode,
};
use swarm_exec::{
    process::{gate_shell, git_command},
    worker_git,
};
use swarm_queue::RunContext;

fn main() -> ExitCode {
    run().unwrap_or_else(|error| {
        // Only a launched check can report a normal test failure (exit 1).
        eprintln!("campaign checkout: {error}");
        ExitCode::from(125)
    })
}

fn run() -> io::Result<ExitCode> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [action, directory, rest @ ..] = args.as_slice() else {
        return Err(io::Error::other("expected action and directory"));
    };
    let root = Path::new(directory);
    let status = match (action.as_str(), rest) {
        ("accept", [command]) => {
            use swarm_queue::assist::{sh_quote, ACCEPT_SCRIPT};
            let tree = worker_git::open_tree(root)?;
            tree.ensure_dir(".swarm/tmp")?;
            let script = ACCEPT_SCRIPT
                .replace("@TREE@", &sh_quote(directory))
                .replace("@AGENT@", "baseline")
                .replace("@CMD@", &sh_quote(command));
            tree.write(".swarm/accept", script.as_bytes(), true)?;
            return Ok(ExitCode::SUCCESS);
        }
        ("git", args) => git_command(root).args(args).status()?,
        ("checkout", [tree, rev]) => {
            worker_git::create_detached_checkout(root, Path::new(tree), rev)?;
            return Ok(ExitCode::SUCCESS);
        }
        ("remove", []) => {
            worker_git::remove_checkout(root)?;
            return Ok(ExitCode::SUCCESS);
        }
        ("read", [file]) => {
            let bytes = worker_git::read_tree_file(root, file, 1_048_576)?;
            io::stdout().write_all(&bytes)?;
            return Ok(ExitCode::SUCCESS);
        }
        ("gate", [wrapper, command]) => {
            worker_git::open_tree(root)?;
            let ctx = RunContext::new(false, false);
            ctx.set_gate_wrapper(Some(wrapper));
            gate_shell(&ctx, command, root).status()?
        }
        _ => {
            return Err(io::Error::other(format!(
                "invalid campaign arguments: {args:?}"
            )))
        }
    };
    Ok(ExitCode::from(status.code().unwrap_or(125) as u8))
}
