//! Managed ephemeral per-worker and per-gate service sidecars.
//!
//! Provides SQLite copies, socket-only Postgres and Redis instances, and
//! Redis / Kafka prefixes with process-group cleanup on drop.

use crate::sandbox::{
    build_sandboxed_command, SandboxConfig, SandboxMode, SandboxRequest, SandboxRole,
};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::str::FromStr;
use std::thread;
use std::time::{Duration, Instant};
use swarm_workspace::nofollow::{open_regular_no_follow, require_real_dir};

use crate::process::{kill_group, spawn_in_group, track_group, wait_limited, RunContext};

/// Supported ephemeral service sidecar backends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidecarKind {
    Sqlite,
    Postgres,
    Redis,
    Kafka,
}

impl SidecarKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::Postgres => "postgres",
            Self::Redis => "redis",
            Self::Kafka => "kafka",
        }
    }
}

impl fmt::Display for SidecarKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SidecarKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "sqlite" | "sqlite3" => Ok(Self::Sqlite),
            "postgres" | "postgresql" | "pg" => Ok(Self::Postgres),
            "redis" => Ok(Self::Redis),
            "kafka" => Ok(Self::Kafka),
            other => Err(format!(
                "invalid sidecar kind '{other}': expected 'sqlite', 'postgres', 'redis', or 'kafka'"
            )),
        }
    }
}

/// Declarative specification of one ephemeral sidecar service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidecarSpec {
    pub name: String,
    pub kind: SidecarKind,
    pub template: Option<PathBuf>,
    pub init_sql: Option<PathBuf>,
}

impl SidecarSpec {
    /// Parse `<name>:<kind>[:<template_or_sql>]` from `--sidecar`, resolving
    /// relative template/init paths against `repo`.
    pub fn parse_cli(raw: &str, repo: &Path) -> Result<Self, String> {
        let mut parts = raw.splitn(3, ':');
        let name = parts.next().unwrap_or("").trim();
        let kind_str = parts.next().unwrap_or("").trim();
        let rest = parts.next().map(str::trim).filter(|s| !s.is_empty());
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(format!(
                "invalid sidecar spec '{raw}': name must be non-empty ASCII alphanumeric, '_' or '-'"
            ));
        }
        let kind: SidecarKind = kind_str.parse()?;
        let mut template = None;
        let mut init_sql = None;
        if let Some(p) = rest {
            let path = Path::new(p);
            let resolved = if path.is_absolute() {
                path.to_path_buf()
            } else {
                repo.join(path)
            };
            if resolved
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("sql"))
            {
                init_sql = Some(resolved);
            } else {
                template = Some(resolved);
            }
        }
        Ok(Self {
            name: name.to_owned(),
            kind,
            template,
            init_sql,
        })
    }

    /// Encode canonically back into CLI form for saved run manifests.
    pub fn to_cli_string(&self) -> String {
        let tail = self
            .init_sql
            .as_deref()
            .or(self.template.as_deref())
            .map(|p| format!(":{}", p.display()))
            .unwrap_or_default();
        format!("{}:{}{}", self.name, self.kind, tail)
    }
}

/// Active per-slot sidecar instances and environment overrides.
///
/// Any spawned local service daemons (such as ephemeral `postgres` or
/// `redis-server`) are terminated cleanly via [`kill_group`] on [`Drop`].
pub struct SidecarLease {
    pub env: BTreeMap<String, String>,
    children: Vec<Child>,
    client_dirs: Vec<PathBuf>,
    cleanup_dirs: Vec<PathBuf>,
}

impl Default for SidecarLease {
    fn default() -> Self {
        Self::new()
    }
}

impl SidecarLease {
    pub fn new() -> Self {
        Self {
            env: BTreeMap::new(),
            children: Vec::new(),
            client_dirs: Vec::new(),
            cleanup_dirs: Vec::new(),
        }
    }

    /// Only these directories should be writable from the client sandbox.
    pub fn writable_paths(&self) -> Vec<PathBuf> {
        self.client_dirs.clone()
    }

    fn socket_dir(&mut self, slot: &Path, idx: usize) -> io::Result<PathBuf> {
        let mut path = slot.join(format!("s{idx}"));
        // Leave room for the PostgreSQL socket name in sockaddr_un.sun_path.
        // Avoid special characters in URLs and PostgreSQL's directory list.
        if path.as_os_str().len() > 82
            || !path
                .as_os_str()
                .as_encoded_bytes()
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(b))
        {
            path = fs::canonicalize("/tmp")?.join(format!("swarm-{}", &secret()?[..32]));
            private_dir(&path)?;
            self.cleanup_dirs.push(path.clone());
        } else {
            private_dir(&path)?;
        }
        self.client_dirs.push(path.clone());
        Ok(path)
    }

    fn start(&mut self, mut cmd: Command, input: Option<&str>, socket: &Path) -> io::Result<()> {
        let child = spawn_service(&mut cmd, input)?;
        self.children.push(child);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if self.children.last_mut().unwrap().try_wait()?.is_some() {
                let mut child = self.children.pop().unwrap();
                child.wait()?;
                crate::process::terminate_group_remnants(child.id());
                return Err(io::Error::other(format!(
                    "sidecar exited before serving {}",
                    socket.display()
                )));
            }
            match fs::symlink_metadata(socket) {
                Ok(meta) if !meta.file_type().is_socket() => {
                    return Err(io::Error::other(format!(
                        "invalid sidecar socket {}",
                        socket.display()
                    )))
                }
                Ok(meta)
                    if meta.permissions().mode() & 0o777 == 0o600
                        && UnixStream::connect(socket).is_ok() =>
                {
                    return Ok(())
                }
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other(format!(
                    "missing or insecure sidecar socket {}",
                    socket.display()
                )));
            }
            thread::sleep(Duration::from_millis(40));
        }
    }

    pub fn apply(&self, cmd: &mut Command) {
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
    }
}

impl Drop for SidecarLease {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = kill_group(child);
        }
        for dir in &self.cleanup_dirs {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

fn upper_env_token(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

fn sanitize_token(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn find_in_path(bin: &str) -> Option<PathBuf> {
    if Path::new(bin).is_absolute() {
        return Path::new(bin).is_file().then(|| PathBuf::from(bin));
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_absolute() && candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("sidecar directory {}: {e}", path.display()),
        )
    })
}

fn secret() -> io::Result<String> {
    let mut bytes = [0; 32];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn path_str(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::other(format!("non-UTF8 sidecar path {}", path.display())))
}

fn service_command(program: &Path, cwd: &Path, socket: Option<&Path>) -> io::Result<Command> {
    let req = SandboxRequest {
        role: SandboxRole::Gate,
        config: SandboxConfig {
            mode: SandboxMode::On,
            gate_network: false,
            worker_network: false,
            ..SandboxConfig::default()
        },
        cwd: cwd.to_owned(),
        source_repo: cwd.to_owned(),
        coordinator_dir: cwd.parent().unwrap().to_owned(),
        objects_dir: None,
        integration_dir: None,
        worker_workspace: None,
        notes_file: None,
        extra_writable: socket.into_iter().map(Path::to_owned).collect(),
    };
    let mut cmd = match program.file_name().and_then(|name| name.to_str()) {
        Some("initdb" | "postgres") => {
            crate::sandbox::postgres_server_command(&req, path_str(program)?)?
        }
        _ => build_sandboxed_command(&req, path_str(program)?, &[])?,
    };
    cmd.current_dir(cwd)
        .env_clear()
        .env("HOME", cwd)
        .env("TMPDIR", cwd)
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(cmd)
}

// Only short generated input goes through this pipe. No secrets on argv or in logs.
fn spawn_service(cmd: &mut Command, input: Option<&str>) -> io::Result<Child> {
    if input.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = spawn_in_group(cmd)?;
    track_group(child.id());
    if let Some(input) = input {
        if let Err(err) = child.stdin.take().unwrap().write_all(input.as_bytes()) {
            let _ = kill_group(&mut child);
            return Err(err);
        }
    }
    Ok(child)
}

fn provision(cmd: &mut Command, input: Option<&str>, step: &str) -> io::Result<()> {
    let mut child = spawn_service(cmd, input)?;
    if wait_limited(
        &mut child,
        Some(Duration::from_secs(30)),
        &RunContext::isolated(false),
    )?
    .is_some_and(|s| s.success())
    {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "sidecar {step} failed or timed out"
        )))
    }
}

fn pg_setup(password: &str) -> String {
    format!("CREATE ROLE swarm_client LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS PASSWORD '{password}';\nGRANT CREATE, USAGE ON SCHEMA public TO swarm_client;\nALTER ROLE postgres NOLOGIN PASSWORD NULL;\n")
}

fn postgres(
    lease: &mut SidecarLease,
    slot: &Path,
    idx: usize,
    port: u16,
    upper: &str,
) -> io::Result<()> {
    let binary = |name: &str| {
        find_in_path(name).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("postgres sidecar requires {name} on PATH"),
            )
        })
    };
    let initdb = binary("initdb")?;
    let pg = binary("postgres")?;
    let psql = binary("psql")?;
    let private = slot.join(format!("pg{idx}"));
    private_dir(&private)?;
    let sockets = lease.socket_dir(slot, idx)?;
    let host = path_str(&sockets)?;
    let mut init = service_command(&initdb, &private, None)?;
    init.args([
        "-D",
        "data",
        "-U",
        "postgres",
        "--auth=scram-sha-256",
        "--pwfile=/dev/stdin",
        "--encoding=UTF8",
    ]);
    provision(&mut init, Some(&format!("{}\n", secret()?)), "initdb")?;

    // Single-user mode needs no bootstrap connection or password file.
    let password = secret()?;
    let mut setup = service_command(&pg, &private, None)?;
    setup.args([
        "--single",
        "-D",
        "data",
        "-c",
        "password_encryption=scram-sha-256",
        "postgres",
    ]);
    provision(
        &mut setup,
        Some(&pg_setup(&password)),
        "postgres role creation",
    )?;

    let port = port.to_string();
    let mut server = service_command(&pg, &private, Some(&sockets))?;
    server.args([
        "-D",
        "data",
        "-c",
        "listen_addresses=",
        "-c",
        "unix_socket_permissions=0600",
        "-k",
        host,
        "-p",
        &port,
    ]);
    lease.start(server, None, &sockets.join(format!(".s.PGSQL.{port}")))?;
    let mut probe = service_command(&psql, &private, Some(&sockets))?;
    probe
        .args([
            "-X",
            "-w",
            "-h",
            host,
            "-p",
            &port,
            "-U",
            "swarm_client",
            "-d",
            "postgres",
            "-c",
            "SELECT 1 / count(*) FROM pg_roles WHERE rolname = current_user
             AND NOT (rolsuper OR rolcreatedb OR rolcreaterole OR rolreplication OR rolbypassrls)
             AND NOT EXISTS (SELECT FROM pg_roles WHERE rolsuper AND rolcanlogin)",
        ])
        .env("PGPASSWORD", &password)
        .env("PGCONNECT_TIMEOUT", "3");
    // A postmaster may accept sockets briefly before recovery finishes.
    let deadline = Instant::now() + Duration::from_secs(5);
    while let Err(err) = provision(&mut probe, None, "postgres client authentication") {
        if Instant::now() >= deadline {
            return Err(err);
        }
        thread::sleep(Duration::from_millis(100));
    }
    let url = format!("postgresql://swarm_client:{password}@/postgres?host={host}&port={port}");
    for (key, value) in [
        ("PGHOST", host),
        ("PGPORT", &port),
        ("PGUSER", "swarm_client"),
        ("PGDATABASE", "postgres"),
        ("PGPASSWORD", &password),
        ("DATABASE_URL", &url),
    ] {
        lease.env.insert(key.into(), value.into());
    }
    lease.env.insert(format!("SWARM_SIDECAR_{upper}_URL"), url);
    Ok(())
}

fn redis_config(password: &str) -> String {
    // Redis 6+ ACLs. Older servers must reject the configuration.
    format!(
        "port 0\nsave \"\"\nappendonly no\nunixsocketperm 600\n\
        user default reset on >{password} ~* -@all +@read +@write +@connection +@transaction \
        -@admin -@dangerous -@scripting -config -save -bgsave -module -shutdown -acl -debug \
        -bgrewriteaof -replicaof -slaveof -migrate -sync -psync\n"
    )
}

fn redis(
    lease: &mut SidecarLease,
    slot: &Path,
    idx: usize,
    upper: &str,
    bin: &Path,
) -> io::Result<()> {
    let private = slot.join(format!("redis{idx}"));
    private_dir(&private)?;
    let sockets = lease.socket_dir(slot, idx)?;
    let socket = sockets.join("redis.sock");
    let password = secret()?;
    let mut cmd = service_command(bin, &private, Some(&sockets))?;
    cmd.arg("-").arg("--unixsocket").arg(&socket);
    lease.start(cmd, Some(&redis_config(&password)), &socket)?;
    verify_redis(UnixStream::connect(&socket)?, &password)?;
    let url = format!("unix://:{}@{}?db=0", password, path_str(&socket)?);
    lease
        .env
        .insert(format!("SWARM_SIDECAR_{upper}_URL"), url.clone());
    lease.env.insert("REDIS_URL".into(), url);
    Ok(())
}

fn verify_redis(mut stream: UnixStream, password: &str) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    write!(
        stream,
        "PING\r\nAUTH {password}\r\nPING\r\nCONFIG GET port\r\n"
    )?;
    let mut responses = BufReader::new(stream.take(4096)).lines();
    for expected in ["-NOAUTH", "+OK", "+PONG", "-NOPERM"] {
        let reply = responses.next().transpose()?.unwrap_or_default();
        if reply.split_whitespace().next() != Some(expected) {
            return Err(io::Error::other(
                "redis sidecar authentication or ACL check failed",
            ));
        }
    }
    Ok(())
}

/// Provision isolated ephemeral sidecars for one worker or gate slot.
pub fn provision_sidecars(
    specs: &[SidecarSpec],
    sidecars_root: &Path,
    run_id: &str,
    slot_id: &str,
    port_base: u16,
) -> io::Result<SidecarLease> {
    provision_with_redis(specs, sidecars_root, run_id, slot_id, port_base, || {
        find_in_path("redis-server")
    })
}

fn provision_with_redis(
    specs: &[SidecarSpec],
    sidecars_root: &Path,
    run_id: &str,
    slot_id: &str,
    port_base: u16,
    redis_binary: impl Fn() -> Option<PathBuf>,
) -> io::Result<SidecarLease> {
    let mut lease = SidecarLease::new();
    if specs.is_empty() {
        return Ok(lease);
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(sidecars_root)?;
    require_real_dir(sidecars_root)?;
    let slot_dir = sidecars_root
        .canonicalize()?
        .join(format!("slot-{}", &secret()?[..16]));
    private_dir(&slot_dir)?;
    lease.cleanup_dirs.push(slot_dir.clone());

    let run_tok = sanitize_token(run_id);
    let slot_tok = sanitize_token(slot_id);
    let mut sqlite_default_set = false;

    for (idx, spec) in specs.iter().enumerate() {
        let upper = upper_env_token(&spec.name);
        let svc_port = port_base.saturating_add((idx as u16).saturating_add(20));
        let prefix = format!("swarm_{run_tok}_{slot_tok}_{}_", sanitize_token(&spec.name));
        if matches!(spec.kind, SidecarKind::Redis | SidecarKind::Postgres) {
            if let Some(path) = spec.template.as_ref().or(spec.init_sql.as_ref()) {
                return Err(io::Error::other(format!(
                    "{} sidecar '{}' cannot safely load {}",
                    spec.kind,
                    spec.name,
                    path.display()
                )));
            }
        }
        match spec.kind {
            SidecarKind::Sqlite => {
                let sqlite = slot_dir.join(format!("db{idx}"));
                private_dir(&sqlite)?;
                lease.client_dirs.push(sqlite.clone());
                let db_path = sqlite.join(format!("{}.sqlite3", sanitize_token(&spec.name)));
                if let Some(ref tpl) = spec.template {
                    if !tpl.exists() {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            format!(
                                "sqlite sidecar '{}' template does not exist: {}",
                                spec.name,
                                tpl.display()
                            ),
                        ));
                    }
                    io::copy(
                        &mut open_regular_no_follow(tpl)?,
                        &mut File::create_new(&db_path)?,
                    )?;
                } else {
                    File::create(&db_path)?;
                }
                if let Some(ref sql_path) = spec.init_sql {
                    if !sql_path.exists() {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            format!(
                                "sqlite sidecar '{}' init_sql does not exist: {}",
                                spec.name,
                                sql_path.display()
                            ),
                        ));
                    }
                    if let Some(sqlite_bin) = find_in_path("sqlite3").or_else(|| {
                        let p = PathBuf::from("/usr/bin/sqlite3");
                        p.is_file().then_some(p)
                    }) {
                        let mut cmd = service_command(&sqlite_bin, &sqlite, None)?;
                        cmd.args(["-safe", "-bail", "-init", "/dev/null"])
                            .arg(&db_path)
                            .stdin(open_regular_no_follow(sql_path)?);
                        provision(&mut cmd, None, "sqlite initialization")?;
                    }
                }
                let db_str = db_path.to_string_lossy().into_owned();
                lease
                    .env
                    .insert(format!("SWARM_SIDECAR_{upper}_PATH"), db_str.clone());
                lease.env.insert(
                    format!("SWARM_SIDECAR_{upper}_URL"),
                    format!("sqlite://{db_str}"),
                );
                if !sqlite_default_set {
                    lease.env.insert("SWARM_SQLITE_DB".to_owned(), db_str);
                    sqlite_default_set = true;
                }
            }
            SidecarKind::Postgres => {
                lease
                    .env
                    .insert(format!("SWARM_SIDECAR_{upper}_PREFIX"), prefix.clone());
                lease.env.insert("SWARM_POSTGRES_SCHEMA".into(), prefix);
                postgres(&mut lease, &slot_dir, idx, svc_port, &upper)?;
            }
            SidecarKind::Redis => {
                lease
                    .env
                    .insert("SWARM_REDIS_PREFIX".to_owned(), prefix.clone());
                lease
                    .env
                    .insert(format!("SWARM_SIDECAR_{upper}_PREFIX"), prefix);
                if let Some(redis_bin) = redis_binary() {
                    redis(&mut lease, &slot_dir, idx, &upper, &redis_bin)?;
                }
            }
            SidecarKind::Kafka => {
                lease
                    .env
                    .insert("SWARM_KAFKA_TOPIC_PREFIX".to_owned(), prefix.clone());
                lease
                    .env
                    .insert("SWARM_KAFKA_GROUP_PREFIX".to_owned(), prefix.clone());
                lease.env.insert(
                    format!("SWARM_SIDECAR_{upper}_TOPIC_PREFIX"),
                    prefix.clone(),
                );
                lease
                    .env
                    .insert(format!("SWARM_SIDECAR_{upper}_PREFIX"), prefix);
            }
        }
    }
    Ok(lease)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn p0_sidecars_parses_sidecar_specs_and_clones_sqlite_templates_isolated() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("swarm-sidecar-test-{nanos}"));
        fs::create_dir_all(&tmp).unwrap();
        let tpl = tmp.join("seed.sqlite3");
        fs::write(&tpl, b"SEED_BYTES").unwrap();

        let spec = SidecarSpec::parse_cli("appdb:sqlite:seed.sqlite3", &tmp).unwrap();
        assert_eq!(spec.kind, SidecarKind::Sqlite);
        let redis_spec = SidecarSpec::parse_cli("cache:redis", &tmp).unwrap();
        let kafka_spec = SidecarSpec::parse_cli("events:kafka", &tmp).unwrap();

        let root = tmp.join("sidecars");
        let lease1 = provision_with_redis(
            &[spec.clone(), redis_spec, kafka_spec],
            &root,
            "run1",
            "agent-1",
            18100,
            || None,
        )
        .unwrap();
        let lease2 = provision_sidecars(&[spec], &root, "run1", "agent-2", 18200).unwrap();

        let db1 = PathBuf::from(&lease1.env["SWARM_SIDECAR_APPDB_PATH"]);
        let db2 = PathBuf::from(&lease2.env["SWARM_SIDECAR_APPDB_PATH"]);
        assert_ne!(db1, db2);
        assert_eq!(fs::read(&db1).unwrap(), b"SEED_BYTES");
        fs::write(&db1, b"AGENT_1_WRITE").unwrap();
        assert_eq!(fs::read(&db2).unwrap(), b"SEED_BYTES");
        assert_eq!(fs::read(&tpl).unwrap(), b"SEED_BYTES");
        assert!(lease1.env["SWARM_REDIS_PREFIX"].contains("agent_1"));
        assert!(!lease1.env.contains_key("REDIS_URL"));
        assert!(!lease1.env.contains_key("SWARM_SIDECAR_CACHE_URL"));
        assert!(lease1.env["SWARM_KAFKA_TOPIC_PREFIX"].contains("agent_1"));

        let parent = db1.parent().unwrap();
        let slot = parent.parent().unwrap();
        assert_eq!(lease1.writable_paths(), vec![parent.to_path_buf()]);
        for dir in [parent, slot] {
            assert_eq!(
                fs::metadata(dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        drop(lease1);
        assert!(!slot.exists());
        assert!(db2.exists());
        drop(lease2);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn p0_sidecars_reject_daemon_templates_and_clean_partial_leases() {
        let root = std::env::temp_dir().join(secret().unwrap());
        for raw in [
            "db:pg:cluster",
            "db:postgres:init.sql",
            "cache:redis:redis.conf",
            "cache:redis:init.sql",
        ] {
            let specs = ["seed:sqlite", raw].map(|s| SidecarSpec::parse_cli(s, &root).unwrap());
            let err = provision_with_redis(&specs, &root, "run", "agent", 18000, || {
                panic!("unsafe template reached binary lookup")
            })
            .err()
            .unwrap();
            assert!(err.to_string().contains("cannot safely load"));
            assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        }
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn p0_sidecars_socket_grant_excludes_private_data_and_is_reclaimed() {
        let slot = std::env::temp_dir().join(format!("long-slot-{}", secret().unwrap()));
        private_dir(&slot).unwrap();
        let mut lease = SidecarLease::new();
        lease.cleanup_dirs.push(slot.clone());
        let data = slot.join("pg0");
        private_dir(&data).unwrap();
        let socket = lease.socket_dir(&slot, 0).unwrap();
        assert_eq!(lease.writable_paths(), vec![socket.clone()]);
        assert!(!data.starts_with(&socket));
        assert_eq!(
            fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
            0o700
        );
        drop(lease);
        assert!(!socket.exists());
        assert!(!slot.exists());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn postgres_ipc_is_limited_to_server_and_initialization() {
        if !crate::sandbox::seatbelt_available() {
            return;
        }
        let root = std::env::temp_dir().join(secret().unwrap());
        private_dir(&root).unwrap();
        for name in ["postgres", "initdb", "psql", "redis-server", "sqlite3"] {
            let cmd = service_command(Path::new(name), &root, None).unwrap();
            let profile = cmd.get_args().nth(1).unwrap().to_str().unwrap();
            for permission in ["ipc-sysv-shm", "ipc-sysv-sem"] {
                assert_eq!(
                    profile.contains(permission),
                    matches!(name, "postgres" | "initdb"),
                    "{name} {permission}"
                );
            }
        }
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn p0_sidecars_redis_requires_auth_and_refuses_config() {
        for (reply, allowed) in [
            (
                "-NOAUTH required\r\n+OK\r\n+PONG\r\n-NOPERM denied\r\n",
                true,
            ),
            ("+PONG\r\n+OK\r\n+PONG\r\n-NOPERM denied\r\n", false),
            ("-NOAUTH required\r\n+OK\r\n+PONG\r\n*2\r\n", false),
        ] {
            let (client, mut server) = UnixStream::pair().unwrap();
            server.write_all(reply.as_bytes()).unwrap();
            assert_eq!(verify_redis(client, "test").is_ok(), allowed);
        }
    }

    #[test]
    fn p0_sidecars_distinct_passwords_and_restricted_clients() {
        let pg = secret().unwrap();
        let redis = secret().unwrap();
        assert_ne!(pg, redis);
        for password in [&pg, &redis] {
            assert_eq!(password.len(), 64);
            assert!(password.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        let sql = pg_setup(&pg);
        assert!(sql.contains("swarm_client LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE"));
        assert!(sql.contains("postgres NOLOGIN PASSWORD NULL"));
        let config = redis_config(&redis);
        assert!(config.contains(&format!("user default reset on >{redis} ")));
        assert!(config.lines().any(|line| line == "port 0"));
        assert!(config.lines().any(|line| line == "unixsocketperm 600"));
        for deny in [
            "-@all",
            "-@admin",
            "-@dangerous",
            "-config",
            "-save",
            "-bgsave",
            "-module",
            "-acl",
            "-shutdown",
        ] {
            assert!(config.split_whitespace().any(|word| word == deny));
        }
    }
}
