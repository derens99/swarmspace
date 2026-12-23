use std::{fs, path::Path};

// A bubblewrap worker reports namespace-local PIDs. Match both that ID and
// the unique checkout before testing liveness from the coordinator's namespace.
pub fn observed_pid(file: &Path, run: &Path) -> String {
    let local = fs::read_to_string(file).unwrap().trim().to_owned();
    if cfg!(target_os = "linux") {
        for proc in fs::read_dir("/proc").unwrap().flatten() {
            let path = proc.path();
            if !fs::read_link(path.join("cwd")).is_ok_and(|cwd| cwd.starts_with(run)) {
                continue;
            }
            let Ok(status) = fs::read_to_string(path.join("status")) else {
                continue;
            };
            if status.lines().any(|line| {
                line.strip_prefix("NSpid:")
                    .and_then(|ids| ids.split_whitespace().last())
                    == Some(&local)
            }) {
                return proc.file_name().into_string().unwrap();
            }
        }
        panic!("worker PID {local} not found in {}", run.display());
    }
    local
}
