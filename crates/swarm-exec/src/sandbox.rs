//! Default-on OS sandboxing.
//!
//! Coordinates per-gate and per-worker execution sandboxes using:
//! - macOS Seatbelt (`/usr/bin/sandbox-exec`) with general-to-specific SBPL rules
//!   denying writes to `source_repo`, coordinator internals, and `objects.git`
//!   while permitting the checkout tree, `.swarm` IPC sockets, and sidecars.
//! - Linux `bwrap` namespaces (`--unshare-pid`, optional `--unshare-net`) plus
//!   optional `systemd-run --user --scope` cgroup v2 CPU/memory enforcement.
//! - Optional `gvisor` (`runsc`) OCI `config.json` and `firecracker` microVM
//!   config generators only. Runtime execution is unsupported.

use std::fmt;
use std::fs;
use std::io;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::sync::OnceLock;

/// Isolation backend selection for gates and worker runners.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SandboxMode {
    /// Default: enable OS sandboxing automatically when supported cleanly
    /// (falling back when nested inside an existing non-nestable sandbox or
    /// when invoking a self-sandboxing runner such as `codex` on macOS).
    #[default]
    Auto,
    /// Require OS sandboxing (`sandbox-exec` on macOS, `bwrap` on Linux); fail
    /// closed if no supported sandbox backend can start.
    On,
    /// Disable Swarmspace OS sandboxing (`--sandbox=off` / `--no-sandbox`).
    Off,
    /// Reserved for gVisor. Execution is unsupported.
    Gvisor,
    /// Reserved for Firecracker. Execution is unsupported.
    Firecracker,
}

impl SandboxMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
            Self::Gvisor => "gvisor",
            Self::Firecracker => "firecracker",
        }
    }

    pub fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub fn is_strict(self) -> bool {
        matches!(self, Self::On | Self::Gvisor | Self::Firecracker)
    }
}

impl fmt::Display for SandboxMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SandboxMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "on" | "true" | "enabled" => Ok(Self::On),
            "off" | "false" | "disabled" => Ok(Self::Off),
            "gvisor" | "runsc" => Ok(Self::Gvisor),
            "firecracker" | "fc" => Ok(Self::Firecracker),
            other => Err(format!(
                "invalid sandbox mode '{other}': expected 'auto', 'on', 'off', 'gvisor', or 'firecracker'"
            )),
        }
    }
}

/// Whether the sandbox wraps a coordinator test gate/check or a coding agent worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxRole {
    Gate,
    Worker,
}

/// Run-wide sandbox policy configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxConfig {
    pub mode: SandboxMode,
    pub gate_network: bool,
    pub worker_network: bool,
    pub cpu_quota_pct: Option<u32>,
    pub memory_max_mb: Option<u64>,
    pub extra_writable: Vec<PathBuf>,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            mode: SandboxMode::Auto,
            gate_network: false,
            worker_network: true,
            cpu_quota_pct: None,
            memory_max_mb: None,
            extra_writable: Vec::new(),
        }
    }
}

/// Per-run sandbox paths stored on `RunContext` for gates & checks.
#[derive(Clone, Debug)]
pub struct GateSandbox {
    pub config: SandboxConfig,
    pub source_repo: PathBuf,
    pub coordinator_dir: PathBuf,
    pub objects_dir: Option<PathBuf>,
}

/// Full per-process sandbox specification for building a wrapped `Command`.
#[derive(Clone, Debug)]
pub struct SandboxRequest {
    pub role: SandboxRole,
    pub config: SandboxConfig,
    pub cwd: PathBuf,
    pub source_repo: PathBuf,
    pub coordinator_dir: PathBuf,
    pub objects_dir: Option<PathBuf>,
    pub integration_dir: Option<PathBuf>,
    pub worker_workspace: Option<PathBuf>,
    pub notes_file: Option<PathBuf>,
    pub extra_writable: Vec<PathBuf>,
}

static SEATBELT_WORKS: OnceLock<bool> = OnceLock::new();
static BWRAP_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
static RUNSC_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
static FIRECRACKER_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
static SYSTEMD_RUN_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();

fn find_in_path(bin: &str) -> Option<PathBuf> {
    if Path::new(bin).is_absolute() {
        return Path::new(bin).is_file().then(|| PathBuf::from(bin));
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Return `true` if `/usr/bin/sandbox-exec` can launch a child process cleanly
/// from this process (probes once; false when nested inside Seatbelt or on non-macOS).
pub fn seatbelt_available() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    *SEATBELT_WORKS.get_or_init(|| {
        if !Path::new("/usr/bin/sandbox-exec").is_file() {
            return false;
        }
        Command::new("/usr/bin/sandbox-exec")
            .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
            .output()
            .is_ok_and(|out| out.status.success())
    })
}

pub fn bwrap_path() -> Option<&'static PathBuf> {
    BWRAP_PATH.get_or_init(|| find_in_path("bwrap")).as_ref()
}

pub fn runsc_path() -> Option<&'static PathBuf> {
    RUNSC_PATH.get_or_init(|| find_in_path("runsc")).as_ref()
}

pub fn firecracker_path() -> Option<&'static PathBuf> {
    FIRECRACKER_PATH
        .get_or_init(|| find_in_path("firecracker"))
        .as_ref()
}

pub fn systemd_run_path() -> Option<&'static PathBuf> {
    SYSTEMD_RUN_PATH
        .get_or_init(|| find_in_path("systemd-run"))
        .as_ref()
}

/// Candidate executable names. The argument policy is checked separately.
pub fn is_self_sandboxing_runner(program: &str) -> bool {
    let base = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program);
    matches!(
        base,
        "codex" | "codex-aarch64-apple-darwin" | "codex-x86_64-apple-darwin"
    )
}

// Trust only the explicit, restricted Codex invocation used by the built-in
// runner. Profiles, arbitrary config overrides and unknown options must go
// through the native backend. Runner executables remain a trust boundary.
fn restricted_codex_exec(args: &[String]) -> bool {
    let mut args = args.iter().map(String::as_str);
    let mut exec = false;
    let mut restricted = false;
    while let Some(arg) = args.next() {
        match arg {
            "exec" if !exec => exec = true,
            "--sandbox" | "-s" if !restricted => {
                if !matches!(args.next(), Some("workspace-write" | "read-only")) {
                    return false;
                }
                restricted = true;
            }
            "--sandbox=workspace-write" | "--sandbox=read-only" if !restricted => restricted = true,
            "-a" | "--ask-for-approval" if args.next() == Some("never") => {}
            "-m" | "--model" if args.next().is_some_and(|v| !v.starts_with('-')) => {}
            "-c" | "--config"
                if args.next().is_some_and(|v| {
                    v.strip_prefix("model_reasoning_effort=")
                        .is_some_and(|value| {
                            value
                                .trim_matches('"')
                                .chars()
                                .all(|c| c.is_ascii_alphabetic())
                        })
                }) => {}
            "--json" | "--ephemeral" | "--skip-git-repo-check" => {}
            "-" => return exec && restricted && args.next().is_none(),
            _ => return false,
        }
    }
    exec && restricted
}

fn canonical_pair(path: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    if let Ok(canon) = fs::canonicalize(&abs) {
        out.push(canon);
    } else if let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) {
        if let Ok(canon_parent) = fs::canonicalize(parent) {
            out.push(canon_parent.join(name));
        }
    }
    if !out.iter().any(|p| p == &abs) {
        out.push(abs);
    }
    out
}

fn escape_sbpl_str(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('"', "\\\"")
}

fn sbpl_rule_for_path(verb: &str, op: &str, path: &Path, is_subpath: bool) -> String {
    let selector = if is_subpath { "subpath" } else { "literal" };
    let mut rules = String::new();
    for p in canonical_pair(path) {
        let escaped = escape_sbpl_str(&p.to_string_lossy());
        rules.push_str(&format!("({verb} {op} ({selector} \"{escaped}\"))\n"));
    }
    rules
}

fn absolute_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.parent().is_some())
}

fn is_gate_temp(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "tmp")
}

fn is_shared_cache(path: &Path) -> bool {
    path.parent().is_some_and(|p| p.ends_with("cache"))
        || path.ends_with("cache")
        || path.join("gate-verdicts").is_dir()
        || path.join("traces").is_dir()
}

fn writable_paths(req: &SandboxRequest) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for path in req.config.extra_writable.iter().chain(&req.extra_writable) {
        // Slot leases include both the slot and its derived directory. Never
        // grant the parent containing coord.git, owner, .lock and meta.tsv.
        if path.starts_with("/dev")
            || path.is_symlink()
            || req.cwd.starts_with(path)
            || req.coordinator_dir.starts_with(path)
            || req.source_repo.starts_with(path)
            || req.config.extra_writable.contains(&path.join("derived"))
            || req.extra_writable.contains(&path.join("derived"))
        {
            continue;
        }
        // The shared cache also stores gate verdicts and trace ledgers.
        if is_shared_cache(path) {
            paths.push(path.join("SourcePackages"));
            paths.push(path.join("CompilationCache"));
        } else if path.ends_with("sidecars") && req.role == SandboxRole::Worker {
            if let Some(id) = req.worker_workspace.as_deref().and_then(Path::file_name) {
                let token: String = id
                    .to_string_lossy()
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .collect();
                paths.push(path.join(token));
            }
        } else {
            paths.push(path.clone());
        }
    }
    // Derived paths (including cache children) must not redirect a grant.
    paths.retain(|p| !p.is_symlink());
    paths
}

fn allow_socket_dir(sb: &mut String, path: &Path) {
    sb.push_str(&sbpl_rule_for_path("allow", "network*", path, true));
}

/// Seatbelt uses the last matching rule. Protect run state before granting
/// individual checkout paths, then lock down secrets and toolchain homes.
pub fn build_seatbelt_profile(req: &SandboxRequest) -> String {
    let mut sb = String::from(
        r#"(version 1)
(deny default)
(allow process*)
(allow signal (target self))
(allow signal (target children))
(allow sysctl-read)
(allow mach-lookup (global-name "com.apple.system.logger") (global-name "com.apple.system.notification_center") (global-name "com.apple.system.opendirectoryd.libinfo"))
(allow pseudo-tty)
(allow file-read*)
"#,
    );

    let allow_net = match req.role {
        SandboxRole::Gate => req.config.gate_network,
        SandboxRole::Worker => req.config.worker_network,
    };
    if allow_net {
        sb.push_str("(allow network* (local ip) (remote ip))\n");
    } else {
        sb.push_str("(allow network* (local ip \"localhost:*\") (remote ip \"localhost:*\"))\n");
    }

    for dev in [
        "/dev/null",
        "/dev/zero",
        "/dev/tty",
        "/dev/random",
        "/dev/urandom",
        "/dev/dtracehelper",
    ] {
        sb.push_str(&format!("(allow file-write* (literal \"{dev}\"))\n"));
    }
    sb.push_str("(allow file-write* (subpath \"/dev/fd\"))\n");
    for key in [
        "TMPDIR",
        "CARGO_TARGET_DIR",
        "UV_CACHE_DIR",
        "GOCACHE",
        "GOMODCACHE",
        "npm_config_cache",
        "PIP_CACHE_DIR",
    ] {
        if let Some(dir) = absolute_env(key) {
            let canonical = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            if ![
                "/",
                "/tmp",
                "/private/tmp",
                "/private/var/folders",
                "/var/tmp",
                "/private/var/tmp",
            ]
            .iter()
            .any(|root| canonical == Path::new(root))
            {
                sb.push_str(&sbpl_rule_for_path("allow", "file-write*", &dir, true));
            }
        }
    }
    let home = absolute_env("HOME");
    if let Some(root) =
        absolute_env("SWARM_HOME").or_else(|| home.as_ref().map(|h| h.join(".swarm")))
    {
        sb.push_str(&sbpl_rule_for_path("deny", "file-write*", &root, true));
    }
    for path in req.config.extra_writable.iter().chain(&req.extra_writable) {
        if is_shared_cache(path) {
            sb.push_str(&sbpl_rule_for_path("deny", "file-write*", path, true));
        }
        if path.ends_with("derived") {
            if let Some(pool) = path.parent().and_then(Path::parent) {
                sb.push_str(&sbpl_rule_for_path("deny", "file-write*", pool, true));
            }
        }
    }
    if req.cwd.ends_with("tree") {
        if let Some(slot) = req.cwd.parent() {
            sb.push_str(&sbpl_rule_for_path("deny", "file-write*", slot, true));
        }
    }
    let canon_cwd = fs::canonicalize(&req.cwd).unwrap_or_else(|_| req.cwd.clone());
    let canon_repo = fs::canonicalize(&req.source_repo).unwrap_or_else(|_| req.source_repo.clone());
    if canon_cwd != canon_repo {
        sb.push_str(&sbpl_rule_for_path(
            "deny",
            "file-write*",
            &req.source_repo,
            true,
        ));
    }
    sb.push_str(&sbpl_rule_for_path(
        "deny",
        "file-write*",
        &req.coordinator_dir,
        true,
    ));

    // Narrow allows for this worker or gate checkout (must follow denies
    // so runs located under source_repo or coordinator_dir still work).
    sb.push_str(&sbpl_rule_for_path("allow", "file-write*", &req.cwd, true));
    if req.role == SandboxRole::Worker {
        if let Some(ws) = req.worker_workspace.as_deref() {
            sb.push_str(&sbpl_rule_for_path("allow", "file-write*", ws, true));
        }
        if let Some(nf) = req.notes_file.as_deref() {
            sb.push_str(&sbpl_rule_for_path("allow", "file-write*", nf, false));
        }
    }
    allow_socket_dir(&mut sb, &req.cwd);
    if let Some(ws) = &req.worker_workspace {
        allow_socket_dir(&mut sb, &ws.join("tmp"));
    }
    for path in writable_paths(req) {
        let dir = path.is_dir()
            || is_gate_temp(&path)
            || path.extension().is_some_and(|ext| ext == "xcresult")
            || path.ends_with("SourcePackages")
            || path.ends_with("CompilationCache");
        if path.extension().is_some_and(|ext| ext == "sock")
            || fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_socket())
        {
            for socket in canonical_pair(&path) {
                let name = escape_sbpl_str(&socket.to_string_lossy());
                sb.push_str(&format!(
                    "(allow network-outbound (remote unix-socket (path-literal \"{name}\")))\n"
                ));
            }
            continue;
        }
        sb.push_str(&sbpl_rule_for_path("allow", "file-write*", &path, dir));
        // A sidecar server must bind its private socket and its client must
        // be able to connect. Grants never include the sidecar root.
        if dir {
            allow_socket_dir(&mut sb, &path);
        }
    }
    // A gate may run at the repository root with state nested beneath it.
    for name in ["coordinator", "gate_cache", "trace_cache", "objects.git"] {
        sb.push_str(&sbpl_rule_for_path(
            "deny",
            "file-write*",
            &req.coordinator_dir.join(name),
            true,
        ));
    }
    if let Some(home) = home {
        for name in CREDENTIAL_PATHS
            .iter()
            .copied()
            .chain(["Library/Keychains"])
        {
            sb.push_str(&sbpl_rule_for_path(
                "deny",
                "file-read* file-write*",
                &home.join(name),
                true,
            ));
        }
        for name in [".cargo", ".rustup"] {
            sb.push_str(&sbpl_rule_for_path(
                "deny",
                "file-write*",
                &home.join(name),
                true,
            ));
        }
    }
    for key in ["CARGO_HOME", "RUSTUP_HOME"] {
        if let Some(dir) = absolute_env(key) {
            sb.push_str(&sbpl_rule_for_path("deny", "file-write*", &dir, true));
        }
    }
    for key in CREDENTIAL_ENV {
        if let Some(path) = absolute_env(key) {
            sb.push_str(&sbpl_rule_for_path(
                "deny",
                "file-read* file-write*",
                &path,
                true,
            ));
        }
    }
    sb.push_str("(deny file-read* file-write* (subpath \"/Library/Keychains\"))\n");

    // Final denies protecting coordinator git objects and integration tree.
    if let Some(obj) = req.objects_dir.as_deref() {
        sb.push_str(&sbpl_rule_for_path("deny", "file-write*", obj, true));
    }
    if req.role == SandboxRole::Worker {
        if let Some(integ) = req.integration_dir.as_deref() {
            sb.push_str(&sbpl_rule_for_path("deny", "file-write*", integ, true));
        }
    }

    sb
}

/// Generate an OCI runtime `config.json` document suitable for `runsc` (gVisor).
pub fn build_gvisor_oci_config(req: &SandboxRequest, program: &str, args: &[String]) -> String {
    let mut cmd_args = Vec::with_capacity(args.len() + 1);
    cmd_args.push(program.to_owned());
    cmd_args.extend(args.iter().cloned());
    let args_json: Vec<String> = cmd_args
        .iter()
        .map(|s| format!("\"{}\"", escape_json(s)))
        .collect();
    let cwd = escape_json(&req.cwd.to_string_lossy());
    let mem_limit = req
        .config
        .memory_max_mb
        .map(|mb| mb.saturating_mul(1024 * 1024))
        .unwrap_or(2 * 1024 * 1024 * 1024);
    let cpu_quota = req
        .config
        .cpu_quota_pct
        .map(|pct| (pct as u64) * 1000)
        .unwrap_or(200_000);
    format!(
        "{{\n\
  \"ociVersion\": \"1.0.2\",\n\
  \"process\": {{\n\
    \"terminal\": false,\n\
    \"user\": {{ \"uid\": 0, \"gid\": 0 }},\n\
    \"args\": [{}],\n\
    \"cwd\": \"{}\",\n\
    \"noNewPrivileges\": true\n\
  }},\n\
  \"root\": {{ \"path\": \"rootfs\", \"readonly\": false }},\n\
  \"mounts\": [\n\
    {{ \"destination\": \"/proc\", \"type\": \"proc\", \"source\": \"proc\" }},\n\
    {{ \"destination\": \"/tmp\", \"type\": \"tmpfs\", \"source\": \"tmpfs\" }}\n\
  ],\n\
  \"linux\": {{\n\
    \"resources\": {{\n\
      \"memory\": {{ \"limit\": {} }},\n\
      \"cpu\": {{ \"quota\": {}, \"period\": 100000 }}\n\
    }},\n\
    \"namespaces\": [\n\
      {{ \"type\": \"pid\" }},\n\
      {{ \"type\": \"mount\" }},\n\
      {{ \"type\": \"ipc\" }},\n\
      {{ \"type\": \"uts\" }}\n\
    ]\n\
  }}\n\
}}\n",
        args_json.join(", "),
        cwd,
        mem_limit,
        cpu_quota
    )
}

/// Generate a Firecracker microVM JSON configuration for untrusted isolation.
pub fn build_firecracker_vm_config(
    req: &SandboxRequest,
    kernel_image: &Path,
    rootfs_drive: &Path,
) -> String {
    let vcpu_count = req
        .config
        .cpu_quota_pct
        .map(|pct| pct.div_ceil(100).max(1))
        .unwrap_or(2);
    let mem_size_mib = req.config.memory_max_mb.unwrap_or(1024).max(128);
    let boot_args = if matches!(req.role, SandboxRole::Gate) && !req.config.gate_network {
        "console=ttyS0 reboot=k panic=1 pci=off swarm.net=off"
    } else {
        "console=ttyS0 reboot=k panic=1 pci=off"
    };
    format!(
        "{{\n\
  \"boot-source\": {{\n\
    \"kernel_image_path\": \"{}\",\n\
    \"boot_args\": \"{}\"\n\
  }},\n\
  \"drives\": [\n\
    {{\n\
      \"drive_id\": \"rootfs\",\n\
      \"path_on_host\": \"{}\",\n\
      \"is_root_device\": true,\n\
      \"is_read_only\": false\n\
    }}\n\
  ],\n\
  \"machine-config\": {{\n\
    \"vcpu_count\": {},\n\
    \"mem_size_mib\": {},\n\
    \"smt\": false\n\
  }}\n\
}}\n",
        escape_json(&kernel_image.to_string_lossy()),
        boot_args,
        escape_json(&rootfs_drive.to_string_lossy()),
        vcpu_count,
        mem_size_mib
    )
}

fn escape_json(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn remove_git_env(cmd: &mut Command, directory: &Path) {
    cmd.current_dir(directory);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_PREFIX",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
    ] {
        cmd.env_remove(key);
    }
}

fn unsupported_backend(mode: SandboxMode) -> io::Error {
    let runtime = if mode == SandboxMode::Gvisor {
        "runsc"
    } else {
        "firecracker"
    };
    io::Error::new(io::ErrorKind::Unsupported, format!(
        "sandbox mode '{mode}' is unsupported even with '{runtime}' on PATH; use --sandbox=on or --sandbox=auto"
    ))
}

/// Fail closed before starting a run with an unavailable backend.
pub fn validate_sandbox_config(cfg: &SandboxConfig) -> io::Result<()> {
    match cfg.mode {
        SandboxMode::Auto | SandboxMode::Off => Ok(()),
        SandboxMode::Gvisor | SandboxMode::Firecracker => Err(unsupported_backend(cfg.mode)),
        SandboxMode::On => {
            if cfg!(target_os = "macos") {
                if !seatbelt_available() {
                    return Err(io::Error::other(
                        "sandbox mode 'on' requires macOS /usr/bin/sandbox-exec (nested Seatbelt profiles are unsupported); pass --sandbox=off",
                    ));
                }
                Ok(())
            } else if bwrap_path().is_some() {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "sandbox mode 'on' requires 'bwrap' (bubblewrap) on PATH on Linux; install bubblewrap or pass --sandbox=auto|off",
                ))
            }
        }
    }
}

/// Build a `Command` that executes `program` under the configured OS sandbox
/// when active, or directly when `Off` / gracefully falling back in `Auto`.
pub fn build_sandboxed_command(
    req: &SandboxRequest,
    program: &str,
    program_args: &[String],
) -> io::Result<Command> {
    sandboxed_command(req, program, program_args, false)
}

/// PostgreSQL uses SysV shared memory and semaphores even during initdb.
/// Keep this exception out of worker, gate and client profiles.
pub fn postgres_server_command(req: &SandboxRequest, program: &str) -> io::Result<Command> {
    sandboxed_command(req, program, &[], true)
}

fn sandboxed_command(
    req: &SandboxRequest,
    program: &str,
    program_args: &[String],
    postgres_server: bool,
) -> io::Result<Command> {
    let mode = req.config.mode;
    if mode == SandboxMode::Off {
        let mut cmd = Command::new(program);
        cmd.env("SWARM_SANDBOX", "none");
        remove_git_env(&mut cmd, &req.cwd);
        cmd.args(program_args);
        return Ok(cmd);
    }

    if mode == SandboxMode::Auto
        && req.role == SandboxRole::Worker
        && is_self_sandboxing_runner(program)
        && restricted_codex_exec(program_args)
        && cfg!(target_os = "macos")
    {
        let mut cmd = Command::new(program);
        remove_git_env(&mut cmd, &req.cwd);
        cmd.args(program_args);
        cmd.env("SWARM_SANDBOX", "runner");
        return Ok(cmd);
    }

    match mode {
        SandboxMode::Gvisor | SandboxMode::Firecracker => Err(unsupported_backend(mode)),
        SandboxMode::Auto | SandboxMode::On => {
            if cfg!(target_os = "macos") {
                if seatbelt_available() {
                    if absolute_env("HOME").is_none() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "Seatbelt needs an absolute HOME directory to protect credentials",
                        ));
                    }
                    let mut profile = build_seatbelt_profile(req);
                    if postgres_server {
                        profile.push_str("(allow ipc-sysv-shm ipc-sysv-sem)\n");
                    }
                    let mut cmd = Command::new("/usr/bin/sandbox-exec");
                    remove_git_env(&mut cmd, &req.cwd);
                    cmd.arg("-p").arg(profile).arg(program).args(program_args);
                    cmd.env("SWARM_SANDBOX", "seatbelt");
                    return Ok(cmd);
                }
                if mode == SandboxMode::On {
                    return Err(io::Error::other(
                        "sandbox mode 'on' requires macOS /usr/bin/sandbox-exec (nested Seatbelt profiles are unsupported); pass --sandbox=off",
                    ));
                }
            } else if let Some(bwrap) = bwrap_path() {
                return build_bwrap_command(bwrap, req, program, program_args);
            } else if mode == SandboxMode::On {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "sandbox mode 'on' requires 'bwrap' (bubblewrap) on PATH on Linux; install bubblewrap or pass --sandbox=auto|off",
                ));
            }

            eprintln!("swarm: --sandbox=auto: no usable native sandbox for {:?}, running without Swarmspace isolation (use --sandbox=on to require it)", req.role);
            let mut cmd = Command::new(program);
            cmd.env("SWARM_SANDBOX", "none");
            remove_git_env(&mut cmd, &req.cwd);
            cmd.args(program_args);
            Ok(cmd)
        }
        SandboxMode::Off => unreachable!(),
    }
}

const CREDENTIAL_PATHS: &[&str] = &[
    ".ssh",
    ".aws",
    ".gnupg",
    ".config/gh",
    ".kube",
    ".docker",
    ".netrc",
    ".git-credentials",
    ".config/git/credentials",
    ".cargo/credentials.toml",
];

const CREDENTIAL_ENV: &[&str] = &[
    "GNUPGHOME",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_CONFIG_FILE",
];

// Cover canonical targets, including credentials symlinked outside HOME.
// Apply these last so writable mounts cannot restore access. Missing files
// need no mount and must not cause bwrap to create entries on the host.
fn mask_credentials(args: &mut Vec<String>, home: &Path) -> io::Result<()> {
    let mut paths = std::collections::BTreeSet::new();
    for path in CREDENTIAL_PATHS
        .iter()
        .map(|name| home.join(name))
        .chain(CREDENTIAL_ENV.iter().filter_map(|key| absolute_env(key)))
    {
        match path.canonicalize() {
            Ok(path) => {
                paths.insert(path);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(io::Error::new(
                    e.kind(),
                    format!("cannot resolve credential path {}: {e}", path.display()),
                ))
            }
        }
    }
    let mut masked: Vec<PathBuf> = Vec::new();
    for path in paths {
        if masked.iter().any(|dir| path.starts_with(dir)) {
            continue;
        }
        let Some(name) = path.to_str().filter(|s| *s != "/") else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid credential path {}", path.display()),
            ));
        };
        if path.is_dir() {
            args.extend(["--tmpfs", name, "--remount-ro", name].map(str::to_owned));
            masked.push(path);
        } else {
            args.extend(["--ro-bind", "/dev/null", name].map(str::to_owned));
        }
    }
    Ok(())
}

fn build_bwrap_command(
    bwrap: &Path,
    req: &SandboxRequest,
    program: &str,
    program_args: &[String],
) -> io::Result<Command> {
    let mut args: Vec<String> = Vec::new();
    let allow_net = match req.role {
        SandboxRole::Gate => req.config.gate_network,
        SandboxRole::Worker => req.config.worker_network,
    };
    args.extend(["--ro-bind", "/", "/"].into_iter().map(str::to_owned));
    args.extend(
        ["--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]
            .into_iter()
            .map(str::to_owned),
    );
    let mut mount = |flag: &str, path: &Path| {
        let name = path.to_string_lossy().into_owned();
        args.extend([flag.to_owned(), name.clone(), name]);
    };
    // Restore inputs hidden by private /tmp before overlaying writable children.
    let canon_cwd = fs::canonicalize(&req.cwd).unwrap_or_else(|_| req.cwd.clone());
    let canon_repo = fs::canonicalize(&req.source_repo).unwrap_or_else(|_| req.source_repo.clone());
    if canon_cwd != canon_repo {
        mount("--ro-bind", &canon_repo);
    }
    for path in std::iter::once(&req.coordinator_dir).chain(&req.objects_dir) {
        if path.starts_with("/tmp") && path.is_dir() && !path.starts_with(&canon_repo) {
            mount("--ro-bind", path);
        }
    }
    if req.role == SandboxRole::Worker {
        if let Some(ws) = &req.worker_workspace {
            mount("--bind", ws);
        }
        if let Some(notes) = &req.notes_file {
            use std::os::unix::fs::MetadataExt;
            if notes == &req.coordinator_dir.join("notes.tsv")
                && fs::symlink_metadata(notes).is_ok_and(|meta| meta.is_file() && meta.nlink() == 1)
            {
                mount("--bind", notes);
            }
        }
    }
    mount("--bind", &canon_cwd);
    for path in writable_paths(req) {
        if is_gate_temp(&path) {
            // with_temp creates this after command construction unless the
            // invocation preserves its inherited TMPDIR.
            mount("--bind-try", &path);
        } else if path.exists() {
            mount("--bind", &path);
        }
    }
    let home = absolute_env("HOME").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "bubblewrap needs an absolute HOME directory to protect credentials",
        )
    })?;
    mask_credentials(&mut args, &home)?;
    args.extend(
        [
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--new-session",
            "--die-with-parent",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    if !allow_net {
        args.push("--unshare-net".to_owned());
    }
    args.push("--".to_owned());
    args.push(program.to_owned());
    args.extend(program_args.iter().cloned());

    let cgroup_needed = req.config.cpu_quota_pct.is_some() || req.config.memory_max_mb.is_some();
    if cgroup_needed {
        if let Some(sd_run) = systemd_run_path() {
            let mut cmd = Command::new(sd_run);
            remove_git_env(&mut cmd, &req.cwd);
            cmd.args(["--user", "--scope", "--quiet"]);
            if let Some(pct) = req.config.cpu_quota_pct {
                cmd.arg("-p").arg(format!("CPUQuota={pct}%"));
            }
            if let Some(mb) = req.config.memory_max_mb {
                cmd.arg("-p").arg(format!("MemoryMax={mb}M"));
            }
            cmd.arg("--").arg(bwrap).args(&args);
            cmd.env("SWARM_SANDBOX", "bwrap+cgroup");
            return Ok(cmd);
        }
    }

    let mut cmd = Command::new(bwrap);
    remove_git_env(&mut cmd, &req.cwd);
    cmd.args(&args);
    cmd.env("SWARM_SANDBOX", "bwrap");
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_both_macos_codex_architectures_by_exact_name() {
        for arch in ["x86_64", "aarch64"] {
            let path = format!("/opt/bin/codex-{arch}-apple-darwin");
            assert!(is_self_sandboxing_runner(&path));
            assert!(!is_self_sandboxing_runner(&format!("{path}-wrapper")));
        }
    }

    #[test]
    fn only_explicit_restricted_codex_workers_can_skip_outer_seatbelt() {
        assert!(!is_self_sandboxing_runner(
            "codex-x86_64-unknown-linux-musl"
        ));
        let mut req = gate_request();
        req.role = SandboxRole::Worker;
        for (line, safe) in [
            ("-a never exec --sandbox workspace-write -", true),
            ("exec -m test --sandbox=read-only --json -", true),
            (
                "exec -s workspace-write -c model_reasoning_effort=medium -",
                true,
            ),
            ("exec -", false),
            ("exec --dangerously-bypass-approvals-and-sandbox -", false),
            ("exec --sandbox danger-full-access -", false),
            ("exec --sandbox=danger-full-access -", false),
            ("exec -s workspace-write --yolo -", false),
            (
                "exec --sandbox read-only -c sandbox_mode=danger-full-access -",
                false,
            ),
            (
                "exec --sandbox workspace-write --sandbox=read-only -",
                false,
            ),
            ("exec -- --sandbox workspace-write -", false),
        ] {
            let args = line
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            assert_eq!(restricted_codex_exec(&args), safe, "{line}");
            if seatbelt_available() {
                let command = build_sandboxed_command(&req, "codex", &args).unwrap();
                assert_eq!(command.get_program() == "codex", safe, "{line}");
            }
        }
    }

    #[test]
    fn parses_all_sandbox_modes_and_defaults_to_auto() {
        assert_eq!(SandboxMode::default(), SandboxMode::Auto);
        assert_eq!("auto".parse::<SandboxMode>().unwrap(), SandboxMode::Auto);
        assert_eq!("on".parse::<SandboxMode>().unwrap(), SandboxMode::On);
        assert_eq!("off".parse::<SandboxMode>().unwrap(), SandboxMode::Off);
        assert_eq!(
            "gvisor".parse::<SandboxMode>().unwrap(),
            SandboxMode::Gvisor
        );
        assert_eq!(
            "firecracker".parse::<SandboxMode>().unwrap(),
            SandboxMode::Firecracker
        );
        assert!("bogus".parse::<SandboxMode>().is_err());
    }

    fn gate_request() -> SandboxRequest {
        SandboxRequest {
            role: SandboxRole::Gate,
            config: SandboxConfig::default(),
            cwd: PathBuf::from("/tmp/repo/.swarm/run/integration"),
            source_repo: PathBuf::from("/tmp/repo"),
            coordinator_dir: PathBuf::from("/tmp/repo/.swarm/run"),
            objects_dir: Some(PathBuf::from("/tmp/repo/.swarm/run/objects.git")),
            integration_dir: None,
            worker_workspace: None,
            notes_file: None,
            extra_writable: vec![
                "/tmp/repo/.swarm/run/test.sock".into(),
                "/tmp/repo/.swarm/run/check.tmp".into(),
            ],
        }
    }

    #[test]
    fn p0_sandbox_vm_backends_reject_before_path_lookup_or_setup() {
        for (mode, binary) in [
            (SandboxMode::Gvisor, "runsc"),
            (SandboxMode::Firecracker, "firecracker"),
        ] {
            let mut req = gate_request();
            req.config.mode = mode;
            for err in [
                validate_sandbox_config(&req.config).unwrap_err(),
                build_sandboxed_command(&req, "true", &[]).unwrap_err(),
            ] {
                assert_eq!(err.kind(), io::ErrorKind::Unsupported);
                assert!(err.to_string().contains(mode.as_str()));
                assert!(err.to_string().contains(binary));
            }
        }
    }

    #[test]
    fn p0_sandbox_bwrap_mounts_source_before_checkout_and_keeps_late_temp() {
        let req = gate_request();
        let cmd = build_bwrap_command(Path::new("bwrap"), &req, "true", &[]).unwrap();
        let args: Vec<_> = cmd.get_args().map(|arg| arg.to_str().unwrap()).collect();
        let mount = |flag: &str, path: &Path| {
            let path = path.to_str().unwrap();
            args.windows(3)
                .position(|w| w == [flag, path, path])
                .unwrap()
        };
        let canonical = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
        assert!(
            mount("--ro-bind", &canonical(&req.source_repo))
                < mount("--bind", &canonical(&req.cwd))
        );
        mount("--bind-try", &req.extra_writable[1]);
        for arg in [
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--new-session",
            "--unshare-net",
        ] {
            assert!(args.contains(&arg));
        }
        assert!(!args.windows(2).any(|w| w == ["--bind", "/dev"]));
    }

    #[test]
    fn p0_sandbox_seatbelt_limits_ipc_and_protects_homes_even_with_network() {
        let mut req = gate_request();
        req.config.gate_network = true;
        let sb = build_seatbelt_profile(&req);
        assert!(sb.contains("(allow mach-lookup (global-name"));
        for broad in [
            "(allow mach*)",
            "(allow ipc*)",
            "(allow network*)",
            "(remote unix-socket)",
        ] {
            assert!(!sb.contains(broad));
        }
        assert!(
            sb.contains("(remote unix-socket (path-literal \"/tmp/repo/.swarm/run/test.sock\")")
        );
        assert!(sb.contains("(allow network* (subpath \"/tmp/repo/.swarm/run/check.tmp\")"));
        assert!(!sb.contains("(allow file-write* (literal \"/tmp/repo/.swarm/run/test.sock\")"));
        if let Some(home) = absolute_env("HOME") {
            for name in [
                ".ssh",
                ".aws",
                ".gnupg",
                "Library/Keychains",
                ".cargo",
                ".rustup",
            ] {
                let path = home.join(name);
                let op = if matches!(name, ".cargo" | ".rustup") {
                    "file-write*"
                } else {
                    "file-read* file-write*"
                };
                assert!(sb.contains(&sbpl_rule_for_path("deny", op, &path, true)));
            }
        }
    }

    #[test]
    fn p0_sandbox_slot_and_shared_cache_roots_are_never_writable() {
        let mut req = gate_request();
        req.cwd = "/tmp/slots/gate/tree".into();
        req.config.extra_writable = vec![
            "/tmp/slots/gate".into(),
            "/tmp/slots/gate/derived".into(),
            "/tmp/cache/project".into(),
        ];
        let paths = writable_paths(&req);
        assert!(!paths.contains(&req.config.extra_writable[0]));
        assert!(paths.contains(&req.config.extra_writable[1]));
        assert!(!paths.contains(&req.config.extra_writable[2]));
        let sb = build_seatbelt_profile(&req);
        assert!(sb.contains("(deny file-write* (subpath \"/tmp/slots/gate\")"));
        assert!(sb.contains("(deny file-write* (subpath \"/tmp/cache/project\")"));
    }

    #[test]
    fn p0_sandbox_seatbelt_protects_temp_backed_run_before_allowing_checkout() {
        let req = gate_request();
        let sb = build_seatbelt_profile(&req);
        assert!(!sb.contains("(allow file-write* (subpath \"/tmp\")"));
        let repo_deny = sb
            .find("(deny file-write* (subpath \"/tmp/repo\")")
            .unwrap();
        let coord_deny = sb
            .find("(deny file-write* (subpath \"/tmp/repo/.swarm/run\")")
            .unwrap();
        let cwd_allow = sb
            .find("(allow file-write* (subpath \"/tmp/repo/.swarm/run/integration\")")
            .unwrap();
        let obj_deny = sb
            .find("(deny file-write* (subpath \"/tmp/repo/.swarm/run/objects.git\")")
            .unwrap();
        assert!(repo_deny < coord_deny);
        assert!(coord_deny < cwd_allow);
        assert!(cwd_allow < obj_deny);
    }

    #[test]
    fn gvisor_and_firecracker_configs_are_well_formed() {
        let req = SandboxRequest {
            role: SandboxRole::Worker,
            config: SandboxConfig {
                mode: SandboxMode::Gvisor,
                cpu_quota_pct: Some(150),
                memory_max_mb: Some(512),
                ..SandboxConfig::default()
            },
            cwd: PathBuf::from("/tmp/ws"),
            source_repo: PathBuf::from("/tmp/repo"),
            coordinator_dir: PathBuf::from("/tmp/run"),
            objects_dir: None,
            integration_dir: None,
            worker_workspace: Some(PathBuf::from("/tmp/run/agent-1")),
            notes_file: None,
            extra_writable: Vec::new(),
        };
        let oci = build_gvisor_oci_config(&req, "cargo", &["test".into()]);
        assert!(oci.contains("\"ociVersion\": \"1.0.2\""));
        assert!(oci.contains("\"limit\": 536870912"));
        assert!(oci.contains("\"quota\": 150000"));
        let fc = build_firecracker_vm_config(
            &req,
            Path::new("/tmp/vmlinux"),
            Path::new("/tmp/rootfs.ext4"),
        );
        assert!(fc.contains("\"vcpu_count\": 2"));
        assert!(fc.contains("\"mem_size_mib\": 512"));
    }
}
