# Security policy

## Reporting a vulnerability

Use **Security → Report a vulnerability** on the GitHub repository to open
a private advisory. Keep reproductions out of public issues. Include
`swarm --version`, the OS, sandbox and wrapper settings, a redacted command
line and the smallest reproduction you can provide. Remove tokens, private
source and credentials from logs before sharing them.

## Decide what can run on the host

Run Swarmspace under a dedicated, low-privilege account. For hostile code,
use a disposable machine or VM with restricted network access and no
unrelated secrets. A private Git checkout still shares the host user.

- **Trust the starting repository and operator inputs.** Review repository
  configuration, task files, runners, planners, wrappers, toolchain, Git
  configuration and every shell command you authorize. This includes
  calibration, checks, tests, coverage, goal policies, `accept:`,
  `--final-check` and post-merge commands. A trusted test command can
  execute a worker's build scripts, dependencies and tests.
- **Treat workers and their output as semi-trusted.** Review changes before
  merging. Keep independent checks outside worker control. Treat notes,
  mail, spawned tasks, peer summaries, logs, model suggestions and run
  memory as data. Delimiters around agent text cannot prevent prompt
  injection. A planner can send repository content to a model provider.
- **Separate verification from publication.** Automatic merge updates a
  local branch. A failing post-merge command can leave that update in
  place. `swarm pr --open` uses your Git and GitHub CLI credentials and
  pushes by default unless you pass `--no-push`. The MCP `swarm_pr` tool
  requires explicit `push: true` to push.

## Worker and gate isolation

The [native sandbox](crates/swarm-exec/src/sandbox.rs) applies separately
to workers and gates configured to use it. Check both before dispatch.

| Mode | Behavior |
| --- | --- |
| `auto` (default) | Uses macOS Seatbelt or Linux bubblewrap when available. Warns on stderr and sets `SWARM_SANDBOX=none` on direct fallback. On macOS only a recognized Codex worker using a restricted `exec` invocation with explicit `workspace-write` or `read-only` can handle its own sandbox (`SWARM_SANDBOX=runner`). Trust the executable and its configuration. |
| `on` | Requires a native backend. Missing bubblewrap or unavailable Seatbelt fails setup. Use `--sandbox=on` or MCP `sandbox: "on"`. |
| `off` | Disables native wrapping. Any runner or custom wrapper controls still apply. |
| `gvisor`, `firecracker` | Unsupported execution backends. Requests fail before dispatch. |

**A gate wrapper takes precedence.** `--gate-wrapper` or `[gate] wrapper`
supplies trusted shell text that replaces native wrapping for gate commands,
even in `on` mode. The [gate launcher](crates/swarm-exec/src/process.rs)
passes shell checks as `<wrapper> sh -c '<command>'`. This covers checks
such as acceptance, final verification and calibration when configured.
It does not wrap runner commands. Use a trusted absolute path outside the
checkout. The optional [example wrapper](scripts/gate-sandbox.sh) allows IP
networking and extra writes via `SWARM_GATE_SANDBOX_WRITE`. It runs directly
if `SWARM_GATE_SANDBOX=1` and allows fallback if
`SWARM_GATE_SANDBOX_OPTIONAL=1`.

Native defaults allow worker networking and restrict gate networking
(`[sandbox]` settings `worker_network` and `gate_network`). With networking
disabled, Seatbelt still permits localhost IP traffic. Bubblewrap requests
a separate network namespace. Keep sensitive local services authenticated.

- Seatbelt permits broad reads and restricts writes to approved locations
  such as the checkout, temporary storage and build outputs. It denies
  reads and writes to selected paths including `~/.ssh`, `~/.aws`,
  `~/.gnupg`, keychains and configured absolute AWS and GnuPG paths.
- Bubblewrap starts with a read-only host root, a temporary `/tmp` and
  writable mounts for the checkout and selected work and cache paths.
  Both native backends mask selected credentials under the absolute
  home directory, including `.ssh`, `.aws`, `.gnupg`, `.config/gh`, `.kube`,
  `.docker`, `.netrc` and Git credential files. They also protect absolute
  `GNUPGHOME`, `AWS_SHARED_CREDENTIALS_FILE` and `AWS_CONFIG_FILE` targets.
  Bubblewrap masks existing canonical targets at setup. Other aliases,
  files created later and environment secrets can still disclose data. Linux CPU and memory settings
  rely on an available `systemd-run` user scope.

## Credentials and persistent state

Start with a minimal environment. Children can inherit environment secrets
even when Git variables are removed. Keep provider tokens, signing keys,
cloud credentials and privileged sockets off build hosts where possible.
Use short-lived, narrowly scoped credentials. Protect `SWARM_HOME`, run
directories, logs, reports, rescue packets and caches from other users.
Shared compiler outputs and cached verdicts require trusted writers.
Separate them across trust levels.

Managed [PostgreSQL and Redis services](crates/swarm-queue/src/sidecar.rs)
use private Unix sockets, generated credentials and required native server
isolation. Client processes receive lease-specific paths and credentials.
Avoid logging their environment or connection URLs. On macOS, the extra
System V shared memory and semaphore grants are for PostgreSQL server
setup and operation (`initdb` and `postgres`).

## Checkout integrity

The [checkout helpers](crates/swarm-exec/src/worker_git.rs) keep the
coordinator's Git directory outside worker and gate trees. Coordinator
Git uses its own index, configuration and hooks. A worker's in-tree
`.git/config` cannot select the coordinator's filters or hooks. Gates get
a refreshed stand-in `.git` for queries such as `git status`. Protect
the external Git directories and object stores from direct writes by
same-user processes.

On macOS and Linux x86_64/aarch64, redirected Git processes enter a
directory verified by device and inode using an open descriptor. Tree
helpers traverse components relative to that descriptor without following
symlinks. Control files and logs use regular-file checks and nonblocking
opens to avoid FIFOs. Fresh writes avoid overwriting linked files.
Kill and rescue requests open agent directories relative to the run handle.
Directory enumeration for affected tests uses the opened directory even if
its name changes. The run parent still has to be trusted. Other platforms
use path checks with a race before use. Snapshots can preserve symlinks.

When direct worker notes are enabled, the coordinator creates `notes.tsv`
before dispatch. Linux mounts only that regular, singly linked notes file
for shared writes. A worker can still corrupt or impersonate notes.
Use numeric question IDs for replies and keep decisions in trusted checks.

## Local controls and build broker

`swarm viz --serve` listens on `127.0.0.1`. Keep the printed URL private.
Its per-launch token authorizes access to logs, diffs and actions such as
kill, rescue, merge and rollback. The page removes the token from the
address bar. Avoid copying it into shared logs or forwarding the port.

The [build broker](crates/swarm-queue/src/broker.rs) coordinates cooperating
clients over a Unix socket. Keep its parent directory user-owned and
private (mode `0700`). Reserved gate priority and policy changes require
the registered coordinator's peer PID and run secret. Unauthenticated
reserved requests drop to preemptable self-check priority and lose their
sharing key. In-flight sharing requires a matching key in the same run
with a leader of equal or higher priority. The broker checks process group
ownership before accepting a group for preemption. Commands can bypass
build shims. Broker leases, worker timeouts and reported spending cannot
enforce host-wide resource or provider billing limits.

## MCP clients

Connect [`swarm mcp`](crates/swarm-queue/src/mcp.rs) over stdio only to
trusted clients. Review tool approvals, especially commands, runner arrays,
repository paths and publication options. Schema checks and app-only tool
visibility do not authenticate callers. Calls can start paid runners,
execute shell commands, change branches or remove local state.

The default data directory is `$SWARM_HOME/mcp` (normally `~/.swarm/mcp`).
`--data-dir` or `SWARM_MCP_DATA_DIR` can override it. Use a real directory
owned by your user without group or other write access, preferably mode
`0700`. Keep unrelated data out. `swarm_start` creates a new run directory,
normally under `runs/`. Existing `run_dir` arguments must resolve inside
the data directory or match a tracked run, including registered CLI and
Autopilot runs. Discovery of `/tmp/swarm-*` alone only permits listing.
This check does not confine arbitrary `repo` arguments or shell commands.

Four tool workers share a queue of 32 requests. Selected status and control
calls bypass the queue. Match responses by request ID. The reader accepts
newline-delimited input up to 1 MiB per request before LF. Larger frames
receive `-32600` with a null ID and are discarded through the next LF.
Keep untrusted input
away from the transport.
