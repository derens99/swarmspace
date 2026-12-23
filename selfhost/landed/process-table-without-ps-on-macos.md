---
name: process-table-without-ps-on-macos
accept: test "$(uname -s)" != Darwin || { sh scripts/gate-sandbox.sh sh -c 'cargo test --locked -p swarm-workspace --lib slot::tests 2>&1' | grep -q 'test result: ok. [1-9]' && sh scripts/gate-sandbox.sh sh -c 'cargo test --locked -p swarm-queue --lib control::tests 2>&1' | grep -q 'test result: ok. [1-9]' && sh scripts/gate-sandbox.sh sh -c 'cargo test --locked -p swarm-queue --lib broker::tests 2>&1' | grep -q 'test result: ok. [1-9]'; }
---
Swarmspace's own test suite cannot run inside the gate sandbox it ships. `scripts/gate-sandbox.sh` runs a gate under `sandbox-exec` on macOS, and macOS refuses to start a setuid program inside a sandbox. `/bin/ps` is setuid, so every place that asks `ps` about a process fails there:

```
$ sh scripts/gate-sandbox.sh sh -c 'ps -o lstart= -p $$'
sh: /bin/ps: Operation not permitted
```

Six tests fail inside the sandbox and pass outside it:

```
broker::tests::peer_cannot_have_a_foreign_process_group_killed
broker::tests::uds_client_drop_triggers_immediate_lease_reclaim_and_orphan_killpg
control::tests::kill_worker_refuses_a_recycled_or_worker_written_pid
control::tests::kill_worker_terminates_the_recorded_process_group
slot::tests::a_recycled_pid_in_a_slot_record_is_left_alone   ("the process table could not be read")
slot::tests::a_process_group_left_in_a_slot_is_stopped_before_the_slot_is_reused
```

The callers are `Command::new("ps")` in crates/swarm-workspace/src/slot.rs (two), crates/swarm-queue/src/control.rs, crates/swarm-queue/src/broker.rs and crates/swarm-queue/src/calibrate.rs. Reproduce one with `sh scripts/gate-sandbox.sh sh -c 'cargo test --locked -p swarm-workspace --lib a_recycled_pid_in_a_slot_record_is_left_alone'`.

Read the process table on macOS without starting `ps`, using the system library through `extern "C"` declarations (no external crates; `std` only). Put it in one new module in crates/swarm-workspace (for example `src/proc_table.rs`, exported from lib.rs) and have all five callers use it on macOS. Keep the existing behaviour on Linux exactly as it is (`/proc` where it is used, `ps` where it is used).

What macOS offers, all in libSystem (no link attribute needed):

- `int proc_pidinfo(int pid, int flavor, uint64_t arg, void *buffer, int buffersize)` with flavor `PROC_PIDTBSDINFO` = 3 fills a `struct proc_bsdinfo` of 136 bytes and returns 136 on success, 0 or less on failure (no such process, or not permitted). Its layout, in order, `#[repr(C)]`: `pbi_flags: u32, pbi_status: u32, pbi_xstatus: u32, pbi_pid: u32, pbi_ppid: u32, pbi_uid: u32, pbi_gid: u32, pbi_ruid: u32, pbi_rgid: u32, pbi_svuid: u32, pbi_svgid: u32, rfu_1: u32, pbi_comm: [u8; 16], pbi_name: [u8; 32], pbi_nfiles: u32, pbi_pgid: u32, pbi_pjobc: u32, e_tdev: u32, e_tpgid: u32, pbi_nice: i32, pbi_start_tvsec: u64, pbi_start_tvusec: u64`. Assert `size_of` is 136 in a test. `pbi_status` is 5 (`SZOMB`) for a zombie.
- `int proc_listpids(uint32_t type, uint32_t typeinfo, void *buffer, int buffersize)` with type `PROC_ALL_PIDS` = 1 (typeinfo 0) or `PROC_PGRP_ONLY` = 2 (typeinfo = the process group id) fills an array of `i32` pids and returns the number of bytes written; call it with a null buffer and size 0 first to learn the size needed, then allow for growth.

First read each of the five callers and write down what it asks `ps` for (which columns, for one pid or a group, and how the answer is used, including how a failure to read is treated). The new module must answer the same questions: a process's group id, its start time, whether it is a zombie, its command name where a caller uses it, and the members of a process group. A caller that records a start time and later compares it (the recycled-pid checks) must keep comparing values produced the same way on both sides: check every place that writes such a record and every place that reads one, and keep old records readable or treated as "unknown" the way an unreadable `ps` answer is treated today. Do not weaken any check: where today's code refuses to signal a process it cannot identify, the new code refuses too.

Keep the `unsafe` blocks small, each with a comment saying why it is sound, and validate what comes back (return value, pid in the reply equals the pid asked for).

Tests: unit tests for the new module (the current process is found, its group id equals `getpgrp`'s answer, a pid that does not exist is "no such process" and not an error that blocks callers, a spawned child that has exited and not been waited for is reported as a zombie, the struct size). The six tests above must pass both outside the sandbox and inside it; the accept command runs their three modules inside the sandbox.

Documentation: in docs/status.md, under the trust boundary section's sentence about `scripts/gate-sandbox.sh`, add that the project's own process-control tests pass inside it on macOS because the process table is read through libproc, and that the whole suite has not yet been run as a sandboxed gate in a self-hosted run.

Follow the conventions in the repository instructions file (zero external crates, errors name what was wrong, test process-group liveness with `swarm_workspace::group_running`). Do not run the whole test suite yourself: the merge queue runs it. Run the unit tests of the modules you change, then `cargo fmt --all` and `cargo clippy --all-targets --locked -- -D warnings`, then `sh .swarm/accept`. Add one line under "Unreleased / Fixed" in CHANGELOG.md. Keep the change focused on this task; another agent is changing crates/swarm-queue/src/calibrate.rs at the same time, so touch only the `ps` call there.
