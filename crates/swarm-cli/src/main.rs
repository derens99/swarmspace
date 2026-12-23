mod autopilot;
mod improve;
mod review;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::time::Duration;
use swarm_queue::assist::{default_memory_dir, AssistSettings, Collaboration, MemorySummary};
#[cfg(unix)]
use swarm_queue::broker::{
    default_socket_path, run_heavy_command, BrokerClient, BrokerServer, BrokerServerConfig,
    HeavyCommandOptions, DEFAULT_IDLE_EXIT_SECS,
};
use swarm_queue::calibrate::{calibrate_repo, CalibrateOptions};
use swarm_queue::config::{repo_id_for, SwarmConfig};
use swarm_queue::events::json_escape;
use swarm_queue::lifecycle::{
    auto_merge_branch, auto_merge_main_enabled, branch_final_check, check_clean_worktree,
    check_merge_destination, load_manifest_extra, load_resume_tasks, load_run_disposition,
    load_run_flags, load_run_manifest, no_tasks_error, prune_workspaces, removed_run_flags,
    require_independent_check, rollback_merge_with, save_manifest_extra, save_run_flags,
    saved_final_check, verified_resume_base, write_atomic, AutoMergeOutcome, RunManifest,
    RunPublication, SavedRunFlags,
};
use swarm_queue::mcp::{serve_mcp_stdio, McpConfig};
use swarm_queue::pr::{build_pr_report, open_github_pr, PrOptions};
use swarm_queue::publish::{land_staged_tip, pending_staged_tips, PublishOutcome, PublishPolicy};
#[cfg(unix)]
use swarm_queue::run::BuildPriority;
use swarm_queue::{
    InteractionGuardMode, MutationConfig, MutationMode, ProtectMode, RunContext, RunOptions,
    SsiMode, UnionMode,
};
use swarm_workspace::disk::{slot_is_locked, try_lock_slot, FlockGuard};
use swarm_workspace::{changed_files, DiskBudget, SlotPool, Strategy, WorkspaceManager};

/// One option of a command. `value` is empty for a switch, `<x>` when a value
/// must follow (`--flag x` or `--flag=x`), `[=<x>]` when a value may be
/// attached with `=`, and `[<x>]` when an optional word may follow.
struct FlagSpec {
    name: &'static str,
    value: &'static str,
    about: &'static str,
}

impl FlagSpec {
    fn needs_value(&self) -> bool {
        !self.value.is_empty() && !self.value.starts_with('[')
    }

    /// The flag as it is written in help: `--jobs <n>`, `--union[=<mode>]`.
    fn label(&self) -> String {
        if self.value.is_empty() {
            self.name.to_owned()
        } else if self.value.starts_with("[=") {
            format!("{}{}", self.name, self.value)
        } else {
            format!("{} {}", self.name, self.value)
        }
    }
}

struct FlagGroup {
    title: &'static str,
    flags: &'static [FlagSpec],
}

/// Everything the CLI says about one command. Help output, the usage line
/// printed with an error, and the set of options a parser will accept are all
/// read from this table, so they cannot drift apart.
struct CommandSpec {
    name: &'static str,
    purpose: &'static str,
    usage: &'static [&'static str],
    groups: &'static [FlagGroup],
    notes: &'static [&'static str],
}

impl CommandSpec {
    fn flag(&self, name: &str) -> Option<&'static FlagSpec> {
        self.groups
            .iter()
            .flat_map(|group| group.flags)
            .find(|flag| flag.name == name)
    }
}

const fn flag(name: &'static str, value: &'static str, about: &'static str) -> FlagSpec {
    FlagSpec { name, value, about }
}

const PROFILES: &str = "<fast|safe|strict|proof>";
const EFFORTS: &str = "<low|medium|high|xhigh|max>";

static COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "run",
        purpose: "Run agents and integrate their work",
        usage: &["swarm run <repo> <branch> <run-dir> [<test-command>] [options] <task-file>... -- <runner> [args...]"],
        groups: &[
            FlagGroup {
                title: "Landing mode",
                flags: &[
                    flag("--profile", PROFILES, "Fill in a bundle of defaults (fast: --land --warm-workers --union=append-only; safe adds semantic protection of tests; strict uses strict protection; proof uses structural union, identity protection, SSI escalate, mutation report, eager workers and edit restore). Flags you pass win."),
                    flag("--land", "", "Let each running worker merge and land its own work through .swarm/land."),
                    flag("--train", "", "Group ready submissions behind one gate run as a train."),
                    flag("--max-train-size", "<n>", "Most landings in one gate train."),
                    flag("--union", "[=<all|append-only|structural|off>]", "Resolve textual conflicts by keeping both sides (all, the default for bare --union), pure appends (append-only), or structure-aware 3-way merges (structural). Also accepts a separate mode word."),
                    flag("--repair", "", "Hand a remaining conflict, or a candidate that fails the gate, back to its runner to fix."),
                ],
            },
            FlagGroup {
                title: "Gates",
                flags: &[
                    flag("--test", "<cmd>", "The test command, given as an option instead of the <test-command> word; every other word before '--' is then a task file."),
                    flag("--fast-test", "<cmd>", "Quick gate run per landing; the full test command then verifies in the background."),
                    flag("--check", "<cmd>", "Compile-only check installed as .swarm/check; work that fails it is not queued for a gate."),
                    flag("--test-timeout", "<seconds>", "Kill a test command that runs longer and count it as failed."),
                    flag("--affected-tests", "", "Narrow Cargo targets or directly changed Python and JS/TS tests. Source changes in Python or JS/TS run the full command. Set SWARM_NATIVE_CHECKS=1 to check selections with Cargo, Go or Python and fall back to the full gate on uncertainty."),
                    flag("--gate-cache", "", "Reuse a gate verdict for an identical tree and command."),
                    flag("--reuse-landed-baseline", "", "Enable gate caching and reuse passing train or full checks for a baseline. Only use when checks are independent of tier and changed paths."),
                    flag("--gate-cache-dir", "<dir>", "Where gate verdicts are cached."),
                    flag("--cold-gate", "", "Remove ignored files after every gate so nothing builds incrementally."),
                    flag("--exclusive-gate", "", "Schedule gates one at a time in a single slot, as trains (for builds such as Xcode that cannot run side by side)."),
                    flag("--flake-retry", "<n>", "Rerun the failing tests of a red gate up to n times (0-5) to detect flakes."),
                    flag("--flake-rerun", "<cmd>", "Command used for those reruns."),
                    flag("--no-accept-preflight", "", "Skip worker preflight and accept_first checks before the gate. Keep normal acceptance."),
                    flag("--gate-wrapper", "<cmd>", "Start every gate, check and acceptance command the queue runs as <cmd> sh -c '<command>', for example an OS sandbox (srt, sandbox-exec -f <profile>, bwrap ... --). Also [gate] wrapper in swarm.toml. Off by default."),
                    flag("--sandbox", "[=<auto|on|off|gvisor|firecracker>]", "Native sandbox for gates and workers (default auto, bare flag requires on). gVisor and Firecracker are unsupported."),
                    flag("--no-sandbox", "", "Disable Swarmspace built-in OS sandboxing for this run (equivalent to --sandbox=off)."),
                    flag("--sidecar", "<name:kind[:path]>", "Provision isolated ephemeral sidecars per slot (sqlite, postgres, redis, kafka; repeatable)."),
                ],
            },
            FlagGroup {
                title: "Integrity",
                flags: &[
                    flag("--protect", "<pathspec>", "Guard these paths (such as the test suite) against erosion by a landing."),
                    flag("--protect-mode", "<lines|semantic|strict|identity>", "How strictly --protect is enforced (default lines)."),
                    flag("--ssi", "[=<off|escalate|strict>]", "Symbol-level SSI concurrency guard (bare --ssi enables escalate; escalate forces full gate on hazard, strict rejects). Also accepts a separate mode word."),
                    flag("--mutation-gate", "<off|report|enforce>", "Diff-targeted mutation audit mode (off, report proof certificate, or enforce per landing)."),
                    flag("--mutation-budget", "<n>", "Maximum mutants evaluated per mutation audit (default 8)."),
                    flag("--mutation-min-kill", "<0..=100>", "Minimum mutation kill rate percentage required in enforce mode (default 80)."),
                    flag("--mutation-timeout", "<seconds>", "Per-mutant test timeout in seconds (default: [protect] mutation_timeout_s, [gate] fast_timeout_s/timeout_s, or 30)."),
                    flag("--interaction-guard", "[=<off|report|enforce>]", "Built-in multi-agent interaction guard catching arrival-order races, omitted joint caps, and silent regressions."),
                ],
            },
            FlagGroup {
                title: "Lifecycle",
                flags: &[
                    flag("--publish-policy", "<ff-clean|stage-ref|detach-blocked>", "How verified work reaches an existing branch: fast-forward a clean checkout, always stage to refs/swarm/staged/<branch>, or stage whenever the branch is checked out."),
                    flag("--sync-trunk", "<spec>", "Before publishing, replay the run onto <remote>/<branch> (or a local <branch>) if it moved, and re-verify."),
                    flag("--auto-merge", "", "Merge a green run after a required independent --final-check."),
                    flag("--no-auto-merge", "", "Never merge, even where swarm.autoMergeMain is set."),
                    flag("--final-check", "<cmd>", "Test combined behavior independently of the gate and task checks. Required for auto-merge."),
                    flag("--post-merge", "<cmd>", "Run after a successful --auto-merge."),
                    flag("--prune-workspaces", "", "Afterwards, delete worker checkouts and the run's object store. Skipped, with the reason, unless every task landed and the work was published."),
                ],
            },
            FlagGroup {
                title: "Limits",
                flags: &[
                    flag("--jobs", "<n>", "Limit primary workers to n. Manual rescues can start immediately."),
                    flag("--timeout", "<seconds>", "Kill a worker's runner after this long."),
                    flag("--max-cost-usd", "<usd>", "Stop the run when runner-reported cost reaches this amount."),
                    flag("--max-builds", "<n>", "Most heavy builds the broker admits at once."),
                    flag("--disk-floor-gb", "<gb>", "Free disk space to keep in reserve."),
                    flag("--port-base", "<port>", "First port handed to workers (default 18000)."),
                    flag("--port-stride", "<n>", "Ports reserved per worker (default 100)."),
                    flag("--no-governor", "", "Do not throttle workers on memory or load."),
                    flag("--no-slots", "", "Do not use persistent warm build slots."),
                    flag("--no-broker", "", "Do not route heavy builds through the build broker."),
                ],
            },
            FlagGroup {
                title: "Assists",
                flags: &[
                    flag("--warm-workers", "", "Seed worker checkouts from a copy-on-write checkpoint of the verified tree and its build artifacts."),
                    flag("--eager-workers", "", "Start the agents while the baseline test run is still going. If the baseline fails, they are stopped."),
                    flag("--restore-failed-edits", "", "Save failed candidate commits and restore their edits when resuming on the same base."),
                    flag("--memory", "", "Record what this run learns for later runs on the repository."),
                    flag("--memory-dir", "<dir>", "Where that memory is kept."),
                    flag("--no-memory", "", "Do not read or write run memory."),
                ],
            },
            FlagGroup {
                title: "Experimental",
                flags: &[
                    flag("--gate-lanes", "<n>", "Run up to n test gates at once in copy-on-write lanes."),
                    flag("--collaboration", "<off|messages|adaptive>", "Enable mail (including sh .swarm/broadcast) and contracts in messages mode, plus sh .swarm/propose in adaptive mode. Defaults to off."),
                    flag("--plan-reviewer", "<executable>", "Opt in to bounded arbitration of unresolved adaptive plan requests."),
                    flag("--max-spawn", "<n>", "Follow-up tasks workers may add during the run (0-64)."),
                ],
            },
        ],
        notes: &[
            "Options go after the test command and before '--'. <test-command> may be omitted when swarm.toml sets [gate] full_cmd.",
            "Experimental options work but have little or no evidence from live agents in their favour; see docs/status.md.",
            "Results are printed as tab-separated rows and saved in <run-dir>/results.tsv.",
        ],
    },
    CommandSpec {
        name: "init",
        purpose: "Detect tests and runners, optionally calibrate the repository",
        usage: &["swarm init [<repo>] [options]"],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--calibrate", "", "Run swarm calibrate using the detected test command and write swarm.toml."),
                flag("--json", "", "Print the detected init plan as JSON."),
            ],
        }],
        notes: &["Defaults to the current directory ('.') when <repo> is omitted."],
    },
    CommandSpec {
        name: "calibrate",
        purpose: "Measure project checks and write a calibration file",
        usage: &["swarm calibrate <repo> <full-cmd> [options]"],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--fast", "<fast-cmd>", "Also measure this quick gate command."),
                flag("--local", "", "Write .swarm/local.toml instead of swarm.toml."),
                flag("--budget", "<secs>", "Longest the measurements may take."),
                flag("--skip-concurrency", "", "Skip the concurrent-build probe; the gate is then recorded as exclusive without being measured."),
                flag("--gate-wrapper", "<cmd>", "Start every probe as <cmd> sh -c '<command>' and write <cmd> to [gate] wrapper. Default: the [gate] wrapper already configured."),
                flag("--disk-floor-gb", "<gb>", "Free disk space to keep in reserve during calibration; written as [slots] disk_floor_gb. Default: the [slots] disk_floor_gb already configured, else 8."),
                flag("--json", "", "Print the result as JSON."),
            ],
        }],
        notes: &[],
    },
    CommandSpec {
        name: "slots",
        purpose: "Inspect, prune, or reset persistent fixed-path warm slots",
        usage: &["swarm slots <status|prune|reset> [<repo>] [options]"],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--all", "", "Act on every repository's slots (the default when no <repo> is given)."),
                flag("--max-gb", "<n>", "Needs prune: shrink the slots to at most n GiB."),
            ],
        }],
        notes: &[],
    },
    CommandSpec {
        name: "broker",
        purpose: "Run or query the Unix-domain-socket priority build broker",
        usage: &["swarm broker [status] [options]"],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--socket", "<path>", "Socket to serve on or query."),
                flag("--idle-exit", "<secs>", "Exit after this long with no clients (0: never). Not with status."),
            ],
        }],
        notes: &["With 'status', print the broker's state as JSON instead of serving."],
    },
    CommandSpec {
        name: "heavy",
        purpose: "Run a heavy build/test command gated through the build broker",
        usage: &["swarm heavy [options] -- <cmd>..."],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--priority", "<gate_full|gate_fast|repair|self_check|background>", "Queue priority of the command."),
                flag("--shim", "<tool>", "Run <tool> with the words after '--' as its arguments."),
                flag("--worker", "<id>", "Worker the command is charged to."),
                flag("--socket", "<path>", "Broker socket to use."),
                flag("--test", "", "Run tests via the coordinator shared test service."),
            ],
        }],
        notes: &[],
    },
    CommandSpec {
        name: "land-staged",
        purpose: "Fast-forward a branch to a staged publish ref",
        usage: &["swarm land-staged <repo> [options]"],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--target", "<branch>", "Branch to land on (default: the checked-out branch)."),
                flag("--ref", "<staged-ref>", "Land this staged tip when several are waiting for the branch."),
            ],
        }],
        notes: &["A later run never replaces a staged tip that has not landed: its own tip is kept under refs/swarm/staged-runs/<run>/<branch> and listed here."],
    },
    CommandSpec {
        name: "fix",
        purpose: "Audit, replay, repair, or triage reported issues (experimental)",
        usage: &[
            "swarm fix --audit <issue> [<repo>] -- <runner> [args...]",
            "swarm fix --replay <report.json> [<repo>]",
            "swarm fix --repair <report.json> [<repo>] [--test <command>] [--jobs <1..16>] [--max-rounds <1..100>] [--budget <usd>] [--json] -- <runner> [args...]",
            "swarm fix --issues <file-or-dir> [<repo>] [--execute] [--repair-runner <command>] [--test <command>] [--jobs <1..16>] [--max-rounds <1..100>] [--budget <usd>] [--json] -- <runner> [args...]",
        ],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--audit", "<issue>", "Send issue and committed source excerpts to the specified JSON runner for investigation and independent review."),
                flag("--replay", "<report.json>", "Run a trusted, previously reproduced probe on HEAD without model calls."),
                flag("--repair", "<report.json>", "Re-verify an approved reproducer on HEAD and repair it on a local review branch via swarm improve."),
                flag("--issues", "<file-or-dir>", "Read a local JSON/Markdown issue backlog, detect duplicates/dependencies, audit each issue, and optionally repair actionable ones."),
                flag("--execute", "", "With --issues, run bounded repairs for all reproduced issues on one local review branch."),
                flag("--repair-runner", "<command>", "With --issues --execute, use a separate runner command for editing workers (e.g. direct codex when the audit runner is read-only)."),
                flag("--test", "<command>", "Project test command used by --repair or --issues --execute (defaults to calibrated full_cmd when present)."),
                flag("--jobs", "<1..16>", "Maximum concurrent repair workers for --repair or --issues --execute (default 1)."),
                flag("--max-rounds", "<1..100>", "Maximum repair rounds for --repair or --issues --execute (default 5)."),
                flag("--budget", "<usd>", "Optional estimated spend cap for repairs."),
                flag("--json", "", "Print machine-readable JSON output."),
            ],
        }],
        notes: &["Requires a native gate sandbox for --audit/--replay. Runs generated code. Repairs stay on a local review branch and never merge automatically."],
    },
    CommandSpec {
        name: "improve",
        purpose: "Audit checks and fix failures on a local review branch",
        usage: &["swarm improve <repo> --policy <absolute-file> [--goal <text>] [--json] [--execute [--test <command>] [--jobs <1..16>] [--max-rounds <1..100>] [--max-cost-usd <usd>] -- <runner> [args...]]"],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--policy", "<absolute-file>", "Required trusted external goal policy with work_paths and paths for each required fix. Collective and experiment policies are unsupported."),
                flag("--goal", "<text>", "Set the worker objective. Defaults to improving reliability and consistency while preserving working behavior."),
                flag("--json", "", "Print the final report as one line of JSON."),
                flag("--execute", "", "Dispatch repairs with the explicit runner after '--'. Never auto-merge."),
                flag("--test", "<command>", "Project test for --execute. Required unless calibrated [gate] full_cmd is set."),
                flag("--jobs", "<1..16>", "Maximum workers per round with --execute (default 1)."),
                flag("--max-cost-usd", "<usd>", "Stop at a cumulative worker cost or unknown spend. Requires --execute."),
                flag("--max-rounds", "<1..100>", "Maximum worker rounds with --execute (default 5)."),
            ],
        }],
        notes: &["By default only policy checks run. An audit succeeds even with open findings. With --execute only a verified result succeeds.", "In the Swarmspace source checkout, sh scripts/discover-repo.sh --audit|--execute [--start 1..8] [--cycles 1..32] [--minutes 1..480] spends Codex credits and runs sandboxed source probes. Continue an interrupted run with sh scripts/discover-repo.sh --resume ABSOLUTE_RUN_DIR [--minutes 1..480]."],
    },
    CommandSpec {
        name: "goal",
        purpose: "Plan tasks from a goal and optionally run them",
        usage: &["swarm goal <spec> <repo> [options] [-- <runner> [args...]]"],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--max-tasks", "<n>", "Use 1 to skip the planner. Default 6, or 1 with policy work_paths. With check paths, cap groups (default --jobs)."),
                flag("--auto-route", "", "Use zero-token static structural routing when the goal names multiple tracked files, skipping the planner call."),
                flag("--no-auto-route", "", "Disable default zero-token static routing and always invoke the planner."),
                flag("--contract-first", "", "Prepend a Wave-0 contract stub task before parallel Wave-1 tasks."),
                flag("--out-dir", "<dir>", "Where the task files are written (a new or empty directory)."),
                flag("--json", "", "Print the plan as JSON, or the final handoff with --policy."),
                flag("--execute", "", "Run the tasks after planning with --test or [gate] full_cmd."),
                flag("--suggest-paths", "", "Preview likely source paths per goal or policy check. Read-only, with optional --policy and --json. No model calls."),
                flag("--draft-policy", "", "Emit a starter external goal policy JSON from BM25 source path ranking. Read-only, with optional --json. No model calls."),
                flag("--policy", "<file>", "With --execute, pin named checks and start a resumable local goal. Check paths enable larger teams. Otherwise at most two workers. Use swarm resume <goal-id> to continue."),
                flag("--test", "<cmd>", "Override the project's test command for this run."),
                flag("--jobs", "<n>", "With --execute, limit concurrent workers (default: project setting or 2)."),
                flag("--collaboration", "<off|messages|adaptive>", "Select task mail and adaptive planning for an ordinary --execute run."),
                flag("--plan-reviewer", "<executable>", "Opt in to bounded arbitration in adaptive mode."),
                flag("--max-spawn", "<n>", "Override the adaptive follow-up task limit (0-64)."),
                flag("--final-check", "<cmd>", "With --execute, check the combined result before merging or opening a PR."),
                flag("--profile", PROFILES, "Run profile (default: the one the plan recommends)."),
                flag("--eager-workers", "", "With --execute: start workers while the baseline test run is still going."),
                flag("--reuse-landed-baseline", "", "With --execute: enable gate caching and reuse passing baseline verdicts."),
                flag("--auto-merge", "", "With --execute, merge a green run after a required independent --final-check."),
                flag("--no-auto-merge", "", "With --execute: never merge."),
                flag("--open-pr", "", "With --execute: open a pull request for a green run. Not with --auto-merge."),
                flag("--model", "<name>", "Model of the built-in Claude Code runner, for the planner and the workers (default sonnet; for example haiku). Not with a runner after '--'."),
                flag("--effort", EFFORTS, "Reasoning effort of the built-in Claude Code runner (default medium). Not with a runner after '--'."),
            ],
        }],
        notes: &[
            "Without '-- <runner>' the runner is SWARM_DEFAULT_RUNNER (a command line, split at spaces) if set, else Claude Code, else Codex. The runner and model chosen are printed before the planner starts.",
            "A <spec> that is one word and looks like a path (starts with /, ./, ../ or ~, or ends in .md, .txt or .markdown) is read as a file, which must exist; otherwise the command fails and names the path. Any other text is the goal itself.",
        ],
    },
    CommandSpec {
        name: "plan",
        purpose: "Preview dependencies and potential conflicts",
        usage: &["swarm plan <repo> <task-file>... [options]"],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--json", "", "Print the plan as JSON."),
                flag("--group-checked", "<dir>", "Group checked Markdown tasks, pairing eligible dependencies across files. Write to a new directory and list members."),
            ],
        }],
        notes: &[],
    },
    CommandSpec {
        name: "challenge",
        purpose: "Compare scoped fixes using behavioral checks",
        usage: &["swarm challenge <repo> <policy.json> <new-dir> -- <runner> [args...]"],
        groups: &[],
        notes: &["Use a trusted external policy. Writes review artifacts only. See docs/challenge.md."],
    },
    CommandSpec {
        name: "verify",
        purpose: "Verify diffs with mutation audits or differential probes",
        usage: &[
            "swarm verify <repo> [<base>..<head> | --run <dir>] [options]",
            "swarm verify <repo> --compare <ref-a> <ref-b> --probe <cmd> [options]",
            "swarm verify <repo> <base>..<head> --independent <task-file>... [options]",
        ],
        groups: &[
            FlagGroup {
                title: "Mutation verification",
                flags: &[
                    flag("--independent", "<task-file>", "Check a trusted accept: command separately on base and head (repeatable). Require failure then success."),
                    flag("--run", "<dir>", "Verify the base..verified_tip range and test command of a recorded run."),
                    flag("--test", "<cmd>", "Test command to run (default: --run manifest test or [gate] full_cmd)."),
                    flag("--mutation-budget", "<n>", "Maximum mutants evaluated (default 8)."),
                    flag("--min-kill", "<pct>", "Minimum kill rate percentage 0-100 required to pass (default 80)."),
                    flag("--mutation-timeout", "<seconds>", "Per-mutant test timeout in seconds (default: [protect] mutation_timeout_s, [gate] fast_timeout_s/timeout_s, or 30)."),
                    flag("--interaction-guard", "[=<off|report|enforce>]", "Built-in multi-agent interaction guard catching arrival-order races, omitted joint caps, and silent regressions."),
                ],
            },
            FlagGroup {
                title: "Differential probe",
                flags: &[
                    flag("--compare", "<ref-a> <ref-b>", "Compare two candidate revisions with --probe instead of mutation auditing."),
                    flag("--probe", "<cmd>", "Probe command run against each candidate (receives input on stdin and SWARM_PROBE_INPUT)."),
                    flag("--input", "<val>", "Probe input value (repeatable; needs --compare)."),
                    flag("--inputs-file", "<path>", "File of probe inputs, one per line with blank lines ignored (needs --compare)."),
                ],
            },
            FlagGroup {
                title: "Shared options",
                flags: &[
                    flag("--gate-wrapper", "<cmd>", "Start test or probe commands as <cmd> sh -c '<command>' (default: [gate] wrapper)."),
                    flag("--json", "", "Print the result as JSON."),
                ],
            },
        ],
        notes: &[
            "With neither <base>..<head> nor --run, verifies HEAD~1..HEAD.",
            "Exits 0 when verification passes (or all probes agree), and 1 on failure or disagreement.",
        ],
    },
    CommandSpec {
        name: "inspect",
        purpose: "Show what landed, where it went and what passed",
        usage: &[
            "swarm inspect <repo> [options]",
            "swarm inspect <repo> --run <dir> --private-messages [--json]",
        ],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--run", "<dir>", "Run directory or local goal ID to inspect (repeatable)."),
                flag("--goal", "run-clarity", "Goal to review against; run-clarity is the only one."),
                flag("--json", "", "Print the evidence as JSON."),
                flag("--private-messages", "", "Show local question and reply bodies for one explicitly selected --run."),
            ],
        }],
        notes: &["Without --run, the most recent run recorded for <repo> is inspected, and named on stderr."],
    },
    CommandSpec {
        name: "next",
        purpose: "Review the next action or find out why to stop",
        usage: &["swarm next <repo> [options]"],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--run", "<dir>", "Run directory or local goal ID to review (repeatable)."),
                flag("--observation", "<file>", "Extra observation to weigh (repeatable)."),
                flag("--autopilot", "", "Show what autopilot would choose under the local policy."),
                flag("--policy", "<file>", "Autopilot policy file to preview."),
                flag("--goal", "run-clarity", "Goal to review against; run-clarity is the only one."),
                flag("--json", "", "Print the review as JSON."),
            ],
        }],
        notes: &["With none of --run, --observation, --autopilot and --policy, the most recent run recorded for <repo> is reviewed, and named on stderr."],
    },
    CommandSpec {
        name: "autopilot",
        purpose: "Preview or run local tasks with pinned checks and file scope",
        usage: &[
            "swarm autopilot <repo> [options]",
            "swarm autopilot <repo> --acknowledge <attempt>",
        ],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--policy", "<file>", "Policy file (default: the repository's local policy)."),
                flag("--run", "<dir>", "Earlier run to take into account (repeatable)."),
                flag("--goal", "run-clarity", "Goal to work towards; run-clarity is the only one."),
                flag("--execute", "", "Start one bounded session instead of previewing."),
                flag("--auto-merge", "", "With --execute: merge verified work into local main."),
                flag("--no-auto-merge", "", "With --execute: keep a branch for review."),
                flag("--max-iterations", "<1..=100>", "With --execute: maximum tasks to attempt (1 to 100)."),
                flag("--until-empty", "", "With --execute: drain up to 100 tasks. An explicit --max-iterations sets a lower limit."),
                flag("--timeout", "<seconds>", "With --execute: session time limit (1 to 86400 seconds)."),
                flag("--max-cost-usd", "<usd>", "With --execute: cumulative USD cost cap across iterations."),
                flag("--on-failure", "<pause|skip>", "With --execute: pause for review or quarantine failing task and skip."),
                flag("--repair", "", "With --execute: enable single-pass repair on candidate failures."),
                flag("--acknowledge", "<attempt>", "Mark an inspected attempt as reviewed. Used alone."),
            ],
        }],
        notes: &[],
    },
    CommandSpec {
        name: "feedback",
        purpose: "Review or record decisions about proposed work",
        usage: &[
            "swarm feedback <repo> [review options] (--accept|--reject|--defer|--reopen) <id> --reason <text> [--until YYYY-MM-DD] [--json]",
            "swarm feedback <repo> --history [--json]",
        ],
        groups: &[
            FlagGroup {
                title: "Decision",
                flags: &[
                    flag("--accept", "<id>", "Accept the proposal with this id."),
                    flag("--reject", "<id>", "Reject it."),
                    flag("--defer", "<id>", "Put it off; see --until."),
                    flag("--reopen", "<id>", "Reopen an earlier decision."),
                    flag("--reason", "<text>", "Why. Required with a decision."),
                    flag("--until", "<YYYY-MM-DD>", "With --defer: the date the proposal may come back."),
                    flag("--history", "", "List recorded decisions instead."),
                    flag("--json", "", "Print JSON."),
                ],
            },
            FlagGroup {
                title: "Review options (as for 'swarm next')",
                flags: &[
                    flag("--run", "<dir>", "Run directory the proposal came from (repeatable)."),
                    flag("--observation", "<file>", "Extra observation that was weighed (repeatable)."),
                    flag("--autopilot", "", "The proposal came from the autopilot preview."),
                    flag("--policy", "<file>", "Autopilot policy file that was previewed."),
                    flag("--goal", "run-clarity", "Goal reviewed against; run-clarity is the only one."),
                ],
            },
        ],
        notes: &[
            "Recording a decision starts no work.",
            "With a decision and none of the review options --run, --observation, --autopilot and --policy, the most recent run recorded for <repo> is used, as 'swarm next' does.",
        ],
    },
    CommandSpec {
        name: "memory",
        purpose: "Show learned conflicts, flaky tests, gate times and notes",
        usage: &["swarm memory <repo> [options]"],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[flag("--memory-dir", "<dir>", "Read this memory directory instead of the repository's default.")],
        }],
        notes: &[],
    },
    CommandSpec {
        name: "pr",
        purpose: "Write a run report or open a pull request with --open",
        usage: &["swarm pr <run-dir> [options]"],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--open", "", "Create the pull request with gh."),
                flag("--base", "<branch>", "Branch the pull request targets."),
                flag("--title", "<title>", "Pull request title."),
                flag("--draft", "", "Open it as a draft."),
                flag("--out", "<file>", "Write the report body to this file."),
                flag("--no-push", "", "Do not push the run branch first."),
            ],
        }],
        notes: &[],
    },
    CommandSpec {
        name: "resume",
        purpose: "Retry tasks that did not land",
        usage: &["swarm resume <run-dir> [options] [-- <runner> [args...]]"],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--auto-merge", "", "Require an independent --final-check, supplied or restored, before merging."),
                flag("--no-auto-merge", "", "Never merge, even where the first run would have."),
                flag("--final-check", "<cmd>", "Test combined behavior independently of the gate and task checks. Required for auto-merge."),
                flag("--post-merge", "<cmd>", "Run after a successful --auto-merge."),
                flag("--prune-workspaces", "", "Afterwards, delete worker checkouts and the object store of a finished, published resume."),
            ],
        }],
        notes: &[
            "A local goal ID resumes a policy session on its original review branch, without overrides.",
            "An ordinary retry runs in <run-dir>-resume on branch <branch>-resume. A run directory that another swarm process is using cannot be resumed.",
            "A runner after '--' replaces the saved one for this resume and later ones: use it when the first run's runner was wrong or broken. Tasks that name their own runner keep it.",
            "A resume merges only with --auto-merge or git config swarm.autoMergeMain; the first run's --auto-merge is not repeated. It then prints the 'swarm merge' command for the resumed branch.",
            "A run whose publication ended in a conflict is not complete: resume names the ref that holds its verified work.",
        ],
    },
    CommandSpec {
        name: "merge",
        purpose: "Merge a completed branch locally and save a rollback ref",
        usage: &["swarm merge <repo> <branch> [options]"],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--run", "<dir>", "Run directory that published <branch>: its record is checked against the branch, its acceptance checks are run again, and the merge is recorded there for inspect, next and pr."),
                flag("--final-check", "<cmd>", "Check the commit about to be merged; a failure stops the merge."),
                flag("--post-merge", "<cmd>", "Run in <repo> after the merge. If it fails the merge is kept."),
            ],
        }],
        notes: &[
            "The checkout in <repo> must be clean. Its checked-out branch is fast-forwarded to <branch>; if it has moved on, the two are combined and checked first: with --run the run's test command is run on the result, and without it a --final-check is required.",
            "The tip before the merge is saved at refs/swarm/pre-merge/<branch-slug>, which is printed: 'swarm rollback <repo> <that ref>' undoes the merge. <branch> is deleted once merged.",
        ],
    },
    CommandSpec {
        name: "rollback",
        purpose: "Undo a merge or publish that swarm made",
        usage: &["swarm rollback <repo> <rollback-ref> [options]"],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[flag("--discard-later-commits", "", "Also drop commits made on the branch after the merge. Without it, such commits stop the rollback.")],
        }],
        notes: &[
            "<rollback-ref> is the refs/swarm/pre-merge/... or refs/swarm/pre-publish/... ref printed by the merge. The branch that was merged must be checked out and clean.",
            "Only 'swarm merge', --auto-merge and a run published onto a checked-out branch save such a ref; a plain 'git merge' has none. An unknown ref lists the ones that exist.",
            "The tip being left is saved under refs/swarm/pre-rollback/<name> first.",
        ],
    },
    CommandSpec {
        name: "viz",
        purpose: "Visualize a run",
        usage: &["swarm viz <run-dir> [--out <html-path> | --serve [<port>]]"],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--out", "<html-path>", "Write the page here (default: <run-dir>/blocks.html)."),
                flag("--serve", "[<port>]", "Serve the live page on localhost (default port 7878)."),
            ],
        }],
        notes: &[],
    },
    CommandSpec {
        name: "mcp",
        purpose: "Serve MCP over stdio",
        usage: &["swarm mcp [options]"],
        groups: &[FlagGroup {
            title: "Options",
            flags: &[
                flag("--data-dir", "<dir>", "Private MCP state directory (default $SWARM_HOME/mcp)."),
                flag("--app-html", "<path>", "Page served for the app view."),
            ],
        }],
        notes: &[],
    },
    CommandSpec {
        name: "workspace",
        purpose: "Manage file snapshots",
        usage: &[
            "swarm workspace create <root> <agent> <base-dir> [--apfs | --overlay | --lazy]",
            "swarm workspace list <root>",
            "swarm workspace changes <root> <agent> <base-dir>",
            "swarm workspace destroy <root> <agent>",
        ],
        groups: &[FlagGroup {
            title: "Options for create",
            flags: &[
                flag("--apfs", "", "Clone with APFS copy-on-write."),
                flag("--overlay", "", "Mount an overlay filesystem instead of copying."),
                flag("--lazy", "", "Create a virtual/lazy CoW workspace."),
            ],
        }],
        notes: &[],
    },
];

// The groups only define display order. CommandSpec owns the actual usage and options.
const COMMAND_GROUPS: &[(&str, &[&str])] = &[
    (
        "Everyday work",
        &[
            "init", "plan", "run", "goal", "improve", "inspect", "resume", "pr",
        ],
    ),
    (
        "Review and publication",
        &["next", "feedback", "merge", "land-staged", "rollback"],
    ),
    (
        "Local operations",
        &[
            "calibrate",
            "slots",
            "broker",
            "heavy",
            "memory",
            "workspace",
        ],
    ),
    ("Integrations", &["viz", "mcp"]),
    (
        "Specialized workflows",
        &["autopilot", "challenge", "verify", "fix"],
    ),
];

fn command_spec(name: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|spec| spec.name == name)
}

/// The spec of a command this binary certainly has.
fn spec_of(name: &str) -> &'static CommandSpec {
    command_spec(name).expect("every dispatched command is in COMMANDS")
}

/// `usage: <form>`, one line per form of the command.
fn usage_text(spec: &CommandSpec) -> String {
    let mut out = String::new();
    for (index, line) in spec.usage.iter().enumerate() {
        out.push_str(if index == 0 { "usage: " } else { "\n       " });
        out.push_str(line);
    }
    out
}

/// Append `text` to `out`, wrapped at 80 columns, with every line after the
/// first indented by `indent` spaces. `column` is where the first line starts.
fn push_wrapped(out: &mut String, text: &str, indent: usize, mut column: usize) {
    const WIDTH: usize = 80;
    let mut first = true;
    for word in text.split_whitespace() {
        if !first && column + 1 + word.len() > WIDTH {
            out.push('\n');
            out.push_str(&" ".repeat(indent));
            column = indent;
        } else if !first {
            out.push(' ');
            column += 1;
        }
        out.push_str(word);
        column += word.len();
        first = false;
    }
    out.push('\n');
}

/// `swarm help <command>`: purpose, usage, and every option with what it does.
fn command_help(spec: &CommandSpec) -> String {
    const INDENT: usize = 26;
    let mut out = format!(
        "swarm {}: {}\n\n{}\n",
        spec.name,
        spec.purpose,
        usage_text(spec)
    );
    for group in spec.groups {
        out.push_str(&format!("\n{}:\n", group.title));
        for flag in group.flags {
            let label = format!("  {}", flag.label());
            if label.len() + 2 > INDENT {
                out.push_str(&label);
                out.push('\n');
                out.push_str(&" ".repeat(INDENT));
            } else {
                out.push_str(&format!("{label:<INDENT$}"));
            }
            push_wrapped(&mut out, flag.about, INDENT, INDENT);
        }
    }
    if !spec.notes.is_empty() {
        out.push('\n');
        for note in spec.notes {
            push_wrapped(&mut out, note, 0, 0);
        }
    }
    out
}

const HELP_HINT: &str = "Run 'swarm help <command>' for a command's options.";

/// `swarm help`: one line per command.
fn overview_help() -> String {
    let mut out = format!(
        "swarm {}: run coding agents in private clones and integrate their work through a verified merge queue\n\nusage: swarm <command> [arguments]\n",
        env!("CARGO_PKG_VERSION")
    );
    for (title, names) in COMMAND_GROUPS {
        out.push_str(&format!("\n{title}\n"));
        for name in *names {
            let spec = spec_of(name);
            out.push_str(&format!("  {:<13}", spec.name));
            push_wrapped(&mut out, spec.purpose, 15, 15);
        }
    }
    out.push_str("\nHelp and version\n");
    out.push_str(&format!(
        "  {:<13}Show this list, or one command's options\n",
        "help"
    ));
    out.push_str(&format!(
        "  {:<13}Print the version (also -V)\n",
        "--version"
    ));
    out.push('\n');
    out.push_str(HELP_HINT);
    out.push('\n');
    out
}

/// A command line that cannot be acted on. The text says what is wrong, in
/// the words of the command line (`--jobs needs a positive whole number, got
/// 'x'`), and is printed with the command's usage line and exit status 2.
type Parsed<T> = Result<T, String>;

/// Report an invalid invocation of `command`: one line naming the problem,
/// then that command's usage and where to read more. Exit status 2.
fn usage_error(command: &str, problem: &str) -> ExitCode {
    match command_spec(command) {
        Some(spec) => eprintln!(
            "swarm {command}: {problem}\n{}\nRun 'swarm help {command}' for details.",
            usage_text(spec)
        ),
        None => eprintln!("swarm: {problem}\nRun 'swarm help' for the list of commands."),
    }
    ExitCode::from(2)
}

/// One word of a command line, checked against the command's reference.
enum Arg<'a> {
    /// A documented option and the value given with it, if any.
    Flag(&'static str, Option<&'a str>),
    Positional(&'a str),
}

/// Take the next argument from `words`. An option must be listed for the
/// command in [`COMMANDS`]; one that needs a value takes it from `--flag=x` or
/// from the following word.
fn next_arg<'a>(
    spec: &'static CommandSpec,
    words: &mut impl Iterator<Item = &'a str>,
) -> Option<Parsed<Arg<'a>>> {
    let word = words.next()?;
    if !word.starts_with('-') || word == "-" {
        return Some(Ok(Arg::Positional(word)));
    }
    let (name, inline) = match word.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (word, None),
    };
    let Some(flag) = spec.flag(name) else {
        return Some(Err(unknown_option(name)));
    };
    Some(if flag.needs_value() {
        let value = inline.or_else(|| {
            words.next().filter(|&word| match (spec.name, name) {
                ("memory", "--memory-dir") => !word.starts_with("--"),
                ("run", "--memory-dir" | "--gate-cache-dir" | "--protect" | "--post-merge") => {
                    let option = word.split_once('=').map_or(word, |(name, _)| name);
                    spec.flag(option).is_none() && retired_option(option).is_none()
                }
                _ => true,
            })
        });
        match value {
            Some(value) => Ok(Arg::Flag(flag.name, Some(value))),
            None => Err(format!("{} needs a value: {}", flag.name, flag.label())),
        }
    } else if inline.is_some() && !flag.value.starts_with("[=") {
        Err(format!("{} does not take a value", flag.name))
    } else {
        Ok(Arg::Flag(flag.name, inline))
    })
}

fn retired_option(name: &str) -> Option<&'static str> {
    Some(match name {
        "--batch" => "Use --train with --max-train-size",
        "--notes" => "Use --collaboration messages or --collaboration adaptive to share notes",
        "--shard-queue" => "Use ordinary scheduling or --gate-lanes",
        "--hedge" | "--hedge-stall" | "--rescue-runner" => {
            "Use manual rescue in the app or resume the run explicitly"
        }
        _ => return None,
    })
}

fn unknown_option(name: &str) -> String {
    match retired_option(name) {
        Some(advice) => format!("{name} was removed. {advice}"),
        None => format!("unknown option '{name}'"),
    }
}

/// Reject any `--option` the command does not document. Used where the
/// options themselves are read elsewhere.
fn known_options(spec: &'static CommandSpec, words: &[&str]) -> Parsed<()> {
    for word in words.iter().take_while(|word| **word != "--") {
        let name = word.split_once('=').map_or(*word, |(name, _)| name);
        if name.starts_with("--") && spec.flag(name).is_none() {
            return Err(unknown_option(name));
        }
    }
    Ok(())
}

/// A table entry the parser has no case for: a bug in this file, never the
/// user's mistake.
fn unhandled(name: &str) -> String {
    format!("internal error: {name} is documented but not handled")
}

fn unexpected(word: &str) -> String {
    format!("unexpected argument '{word}'")
}

/// Store a value for an option that may be given only once.
fn once<T>(slot: &mut Option<T>, name: &str, value: T) -> Parsed<()> {
    if slot.replace(value).is_some() {
        return Err(format!("{name} given more than once"));
    }
    Ok(())
}

/// Turn on a switch that may be given only once.
fn once_switch(on: &mut bool, name: &str) -> Parsed<()> {
    if std::mem::replace(on, true) {
        return Err(format!("{name} given more than once"));
    }
    Ok(())
}

/// The value of `name`, which must not be blank.
fn text<'a>(name: &str, value: Option<&'a str>) -> Parsed<&'a str> {
    value
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("{name} needs a non-empty value"))
}

/// The value of `name` as a whole number of at least 1.
fn positive<T: FromStr + PartialOrd + Default>(name: &str, value: Option<&str>) -> Parsed<T> {
    let raw = value.unwrap_or_default();
    raw.parse::<T>()
        .ok()
        .filter(|number| *number > T::default())
        .ok_or_else(|| format!("{name} needs a positive whole number, got '{raw}'"))
}

/// The value of `name` when `parse` accepts it; otherwise an error that says
/// what was `expected`.
fn parsed<T>(
    name: &str,
    value: Option<&str>,
    expected: &str,
    parse: impl FnOnce(&str) -> Option<T>,
) -> Parsed<T> {
    let raw = value.unwrap_or_default();
    parse(raw).ok_or_else(|| format!("{name} needs {expected}, got '{raw}'"))
}

fn parse_union_mode(raw: &str) -> Option<UnionMode> {
    match raw {
        "all" => Some(UnionMode::All),
        "append-only" => Some(UnionMode::AppendOnly),
        "structural" => Some(UnionMode::Structural),
        "off" => Some(UnionMode::Off),
        _ => None,
    }
}

fn parse_ssi_mode(raw: &str) -> Option<SsiMode> {
    match raw {
        "off" => Some(SsiMode::Off),
        "escalate" => Some(SsiMode::Escalate),
        "strict" => Some(SsiMode::Strict),
        _ => None,
    }
}

fn parse_mutation_mode(raw: &str) -> Option<MutationMode> {
    match raw {
        "off" => Some(MutationMode::Off),
        "report" => Some(MutationMode::Report),
        "enforce" => Some(MutationMode::Enforce),
        _ => None,
    }
}

fn parse_interaction_guard_mode(raw: &str) -> Option<InteractionGuardMode> {
    match raw {
        "off" => Some(InteractionGuardMode::Off),
        "report" => Some(InteractionGuardMode::Report),
        "enforce" => Some(InteractionGuardMode::Enforce),
        _ => None,
    }
}

fn parse_sandbox_mode(raw: &str) -> Option<swarm_queue::SandboxMode> {
    raw.parse().ok()
}

fn parse_pct(raw: &str) -> Option<u8> {
    raw.parse::<u8>().ok().filter(|pct| *pct <= 100)
}

fn parse_revision_range(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.contains("...") {
        return None;
    }
    let (base, head) = trimmed.split_once("..")?;
    if base.is_empty()
        || head.is_empty()
        || head.contains("..")
        || base.ends_with('.')
        || head.starts_with('.')
        || base.starts_with('-')
        || head.starts_with('-')
    {
        return None;
    }
    Some((base.to_owned(), head.to_owned()))
}

/// A named bundle of `swarm run` defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Profile {
    Fast,
    Safe,
    Strict,
    Proof,
}

fn parse_profile(raw: &str) -> Option<Profile> {
    match raw {
        "fast" => Some(Profile::Fast),
        "safe" => Some(Profile::Safe),
        "strict" => Some(Profile::Strict),
        "proof" => Some(Profile::Proof),
        _ => None,
    }
}

fn parse_usd(raw: &str) -> Option<f64> {
    raw.parse::<f64>()
        .ok()
        .filter(|usd| usd.is_finite() && *usd > 0.0)
}

fn parse_nonneg_f64(raw: &str) -> Option<f64> {
    raw.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
}

fn parse_port(raw: &str) -> Option<u16> {
    raw.parse::<u16>().ok().filter(|port| *port > 0)
}

/// `swarm calibrate`.
fn init_cmd(rest: &[&str]) -> Parsed<std::io::Result<bool>> {
    let command = spec_of("init");
    let mut repo: Option<String> = None;
    let (mut run_calibrate, mut json) = (false, false);
    let mut words = rest.iter().copied();
    while let Some(arg) = next_arg(command, &mut words) {
        match arg? {
            Arg::Positional(word) => {
                if repo.is_some() {
                    return Err(unexpected(word));
                }
                repo = Some(word.to_owned());
            }
            Arg::Flag(name @ "--calibrate", _) => once_switch(&mut run_calibrate, name)?,
            Arg::Flag(name @ "--json", _) => once_switch(&mut json, name)?,
            Arg::Flag(name, _) => return Err(unhandled(name)),
        }
    }
    let repo_str = repo.unwrap_or_else(|| ".".to_owned());
    let repo_path = Path::new(&repo_str);
    if !repo_path.is_dir() {
        return Ok(Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("repository directory '{repo_str}' does not exist"),
        )));
    }
    let plan = swarm_queue::init::detect_repo_init(repo_path);
    if json {
        println!("{}", plan.to_json());
    } else {
        println!("{}", plan.render_summary());
    }
    if run_calibrate {
        let Some(full_cmd) = plan.full_test_cmd.clone() else {
            return Ok(Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "swarm init --calibrate: could not auto-detect a test command for '{repo_str}' (ecosystem '{}'); run `swarm calibrate {repo_str} '<test-cmd>'` explicitly",
                    plan.ecosystem
                ),
            )));
        };
        let mut opts = CalibrateOptions::new(repo_path, full_cmd);
        opts.fast_cmd = plan.fast_test_cmd;
        if let Err(err) = calibrate_repo(&opts) {
            return Ok(Err(err));
        }
    }
    Ok(Ok(true))
}

fn calibrate_cmd(repo: &str, full_cmd: &str, rest: &[&str]) -> Parsed<std::io::Result<bool>> {
    if repo.starts_with('-') {
        return Err(format!("missing <repo> (got option '{repo}')"));
    }
    if full_cmd.trim().is_empty() {
        return Err("<full-cmd> must not be empty".to_owned());
    }
    let spec = spec_of("calibrate");
    let mut opts = CalibrateOptions::new(PathBuf::from(repo), full_cmd.to_owned());
    let mut json = false;
    let mut budget_secs: Option<u64> = None;
    let mut words = rest.iter().copied();
    while let Some(arg) = next_arg(spec, &mut words) {
        match arg? {
            Arg::Positional(word) => return Err(unexpected(word)),
            Arg::Flag(name @ "--local", _) => once_switch(&mut opts.local, name)?,
            Arg::Flag(name @ "--skip-concurrency", _) => {
                once_switch(&mut opts.skip_concurrency, name)?;
            }
            Arg::Flag(name @ "--json", _) => once_switch(&mut json, name)?,
            Arg::Flag(name @ "--fast", value) => {
                once(&mut opts.fast_cmd, name, text(name, value)?.to_owned())?;
            }
            Arg::Flag(name @ "--budget", value) => {
                once(&mut budget_secs, name, positive(name, value)?)?;
            }
            Arg::Flag(name @ "--gate-wrapper", value) => {
                once(&mut opts.gate_wrapper, name, text(name, value)?.to_owned())?;
            }
            Arg::Flag(name @ "--disk-floor-gb", value) => once(
                &mut opts.disk_floor_gb,
                name,
                parsed(
                    name,
                    value,
                    "a number of gigabytes, 0 or more",
                    parse_nonneg_f64,
                )?,
            )?,
            Arg::Flag(name, _) => return Err(unhandled(name)),
        }
    }
    if let Some(secs) = budget_secs {
        opts.budget = Duration::from_secs(secs);
    }
    Ok(calibrate_repo(&opts).map(|report| {
        if json {
            let fast_s = report
                .config
                .calibration
                .fast_warm_s
                .map_or_else(|| "null".to_owned(), |v| format!("{v:.3}"));
            println!(
                "{{\"written_path\":\"{}\",\"gate_slot_dir\":\"{}\",\"ecosystem\":\"{}\",\"cold_s\":{:.3},\"warm_s\":{:.3},\"noop_s\":{:.3},\"fast_warm_s\":{fast_s},\"exclusive\":{},\"landing_mode\":\"{}\",\"max_concurrent_agents\":{},\"max_concurrent_builds\":{},\"stage3_skipped\":{},\"total_elapsed_s\":{:.3}}}",
                json_escape(&report.written_path.display().to_string()),
                json_escape(&report.gate_slot_dir.display().to_string()),
                json_escape(&report.config.repo.ecosystem),
                report.config.calibration.cold_s,
                report.config.calibration.warm_s,
                report.config.calibration.noop_s,
                report.config.calibration.exclusive,
                json_escape(&report.config.profile.landing_mode),
                report.config.profile.max_concurrent_agents,
                report.config.profile.max_concurrent_builds,
                report.stage3_skipped,
                report.total_elapsed_s,
            );
        } else {
            println!(
                "Calibrated {} ({}) -> {}",
                report.config.repo.id,
                report.config.repo.ecosystem,
                report.written_path.display()
            );
            println!(
                "  cold={:.2}s warm={:.2}s noop={:.2}s exclusive={} mode={} builds={} agents={}",
                report.config.calibration.cold_s,
                report.config.calibration.warm_s,
                report.config.calibration.noop_s,
                report.config.calibration.exclusive,
                report.config.profile.landing_mode,
                report.config.profile.max_concurrent_builds,
                report.config.profile.max_concurrent_agents,
            );
            println!("  warm gate slot: {}", report.gate_slot_dir.display());
            if let Some(note) = report.profile_note() {
                println!("  {note}");
            }
        }
        true
    }))
}

fn git_stdout(repo: &Path, args: &[&str]) -> std::io::Result<String> {
    let out = swarm_queue::process::git_command(repo)
        .args(args)
        .output()?;
    if !out.status.success() {
        return Err(std::io::Error::other(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn open_slot_pool_for_repo(repo: &Path) -> std::io::Result<SlotPool> {
    let top = PathBuf::from(git_stdout(repo, &["rev-parse", "--show-toplevel"])?);
    let common_raw = git_stdout(&top, &["rev-parse", "--git-common-dir"])?;
    let common = {
        let p = PathBuf::from(&common_raw);
        if p.is_absolute() {
            p
        } else {
            top.join(p)
        }
    };
    let repo_objects = common.join("objects");
    let cfg = SwarmConfig::load_for_repo(&top)?.unwrap_or_default();
    let repo_id = if cfg.repo.id.trim().is_empty() {
        repo_id_for(&top)
    } else {
        cfg.repo.id.clone()
    };
    let slots_base = cfg.resolve_slots_base_root(&repo_id);
    let cache_root = cfg.resolve_cache_root(&repo_id);
    let strategy = SlotPool::auto_strategy(&slots_base);
    SlotPool::new(
        slots_base,
        repo_id,
        cache_root,
        repo_objects,
        strategy,
        DiskBudget::from_gb(
            cfg.slots.disk_floor_gb,
            cfg.slots.max_total_disk_gb,
            cfg.slots.build_slots.max(1),
        ),
        cfg.slots.worker_slots.max(1),
    )
}

fn open_slot_pools_all() -> std::io::Result<Vec<SlotPool>> {
    let base = SlotPool::default_slots_base_root();
    let mut pools = Vec::new();
    let entries = match std::fs::read_dir(&base) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(pools),
        Err(e) => return Err(e),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Ok(repo_id) = entry.file_name().into_string() else {
            continue;
        };
        if repo_id.starts_with('.') {
            continue;
        }
        let cache_root = SlotPool::default_cache_root(&repo_id);
        let strategy = SlotPool::auto_strategy(&base);
        if let Ok(pool) = SlotPool::new(
            &base,
            &repo_id,
            cache_root,
            &path,
            strategy,
            DiskBudget::default(),
            4,
        ) {
            pools.push(pool);
        }
    }
    Ok(pools)
}

/// `swarm slots <status|prune|reset> [<repo>] [--all] [--max-gb <n>]`.
fn slots_cmd(action: &str, rest: &[&str]) -> Parsed<std::io::Result<bool>> {
    if !matches!(action, "status" | "prune" | "reset") {
        return Err(format!(
            "unknown action '{action}' (expected status, prune or reset)"
        ));
    }
    let spec = spec_of("slots");
    let mut repo: Option<&str> = None;
    let mut all = false;
    let mut max_gb: Option<f64> = None;
    let mut words = rest.iter().copied();
    while let Some(arg) = next_arg(spec, &mut words) {
        match arg? {
            Arg::Positional(word) => {
                if repo.replace(word).is_some() {
                    return Err(unexpected(word));
                }
            }
            Arg::Flag(name @ "--all", _) => once_switch(&mut all, name)?,
            Arg::Flag(name @ "--max-gb", value) => {
                once(
                    &mut max_gb,
                    name,
                    parsed(name, value, "a size in GiB, 0 or more", parse_nonneg_f64)?,
                )?;
            }
            Arg::Flag(name, _) => return Err(unhandled(name)),
        }
    }
    if max_gb.is_some() && action != "prune" {
        return Err(format!("--max-gb needs prune, not {action}"));
    }
    Ok((|| -> std::io::Result<bool> {
        let pools = if let Some(r) = repo {
            vec![open_slot_pool_for_repo(Path::new(r))?]
        } else if all || repo.is_none() {
            open_slot_pools_all()?
        } else {
            Vec::new()
        };
        if pools.is_empty() {
            println!("No persistent slots found.");
            return Ok(true);
        }
        for pool in pools {
            match action {
                "status" => {
                    let st = pool.status()?;
                    for line in swarm_queue::slot_status::format_slot_status(&st) {
                        println!("{line}");
                    }
                }
                "prune" => {
                    let rep = pool.prune(max_gb)?;
                    println!(
                        "pruned {} freed={:.1}MiB removed_derived={} removed_slots={} removed_cache={}",
                        pool.repo_id(),
                        rep.freed_bytes as f64 / (1024.0 * 1024.0),
                        rep.removed_derived_dirs.len(),
                        rep.removed_slots.len(),
                        rep.removed_cache_entries,
                    );
                }
                "reset" => {
                    let rep = pool.prune(Some(0.0))?;
                    println!(
                        "reset {} freed={:.1}MiB removed_derived={} removed_slots={}",
                        pool.repo_id(),
                        rep.freed_bytes as f64 / (1024.0 * 1024.0),
                        rep.removed_derived_dirs.len(),
                        rep.removed_slots.len(),
                    );
                }
                _ => unreachable!(),
            }
        }
        Ok(true)
    })())
}

/// `swarm broker [status | --socket <path> --idle-exit <secs>]`.
#[cfg(unix)]
fn broker_cmd(rest: &[&str]) -> Parsed<std::io::Result<bool>> {
    let spec = spec_of("broker");
    let mut show_status = false;
    let mut socket_path: Option<PathBuf> = None;
    let mut idle_exit_secs: Option<u64> = None;
    let mut words = rest.iter().copied();
    while let Some(arg) = next_arg(spec, &mut words) {
        match arg? {
            Arg::Positional("status") => show_status = true,
            Arg::Positional(word) => return Err(unexpected(word)),
            Arg::Flag(name @ "--socket", value) => {
                once(&mut socket_path, name, PathBuf::from(text(name, value)?))?;
            }
            Arg::Flag(name @ "--idle-exit", value) => {
                once(
                    &mut idle_exit_secs,
                    name,
                    parsed(name, value, "a whole number of seconds", |raw| {
                        raw.parse().ok()
                    })?,
                )?;
            }
            Arg::Flag(name, _) => return Err(unhandled(name)),
        }
    }
    if show_status && idle_exit_secs.is_some() {
        return Err("--idle-exit cannot be combined with status".to_owned());
    }
    let idle_exit_secs = idle_exit_secs.unwrap_or(DEFAULT_IDLE_EXIT_SECS);
    let sock = socket_path.unwrap_or_else(default_socket_path);
    if show_status {
        Ok(match BrokerClient::new(sock.clone()).status() {
            Ok(json) => {
                println!("{json}");
                Ok(true)
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                println!(
                    "{{\"running\":false,\"socket\":\"{}\"}}",
                    json_escape(&sock.display().to_string())
                );
                Ok(false)
            }
            Err(e) => Err(e),
        })
    } else {
        let cfg = BrokerServerConfig {
            socket_path: sock,
            idle_exit: (idle_exit_secs > 0).then(|| Duration::from_secs(idle_exit_secs)),
            ..BrokerServerConfig::default()
        };
        Ok(BrokerServer::bind(cfg)
            .and_then(|srv| srv.serve())
            .map(|()| true))
    }
}

/// `swarm heavy [--priority ...] [--shim <tool>] [--worker <id>] -- <cmd>...`.
#[cfg(unix)]
fn heavy_cmd(rest: &[String]) -> Parsed<std::io::Result<ExitCode>> {
    let spec = spec_of("heavy");
    let split = rest
        .iter()
        .position(|a| a == "--")
        .ok_or("missing '--' before the command to run")?;
    let (before, after) = (&rest[..split], &rest[split + 1..]);
    let mut opts = HeavyCommandOptions::default();
    let mut shim_tool: Option<String> = None;
    let mut priority: Option<BuildPriority> = None;
    let mut worker: Option<String> = None;
    let mut socket_path: Option<PathBuf> = None;
    let mut run_test_service = false;
    let mut words = before.iter().map(String::as_str);
    while let Some(arg) = next_arg(spec, &mut words) {
        match arg? {
            Arg::Positional(word) => return Err(unexpected(word)),
            Arg::Flag(name @ "--priority", value) => {
                once(
                    &mut priority,
                    name,
                    parsed(
                        name,
                        value,
                        "gate_full, gate_fast, repair, self_check or background",
                        BuildPriority::from_str_name,
                    )?,
                )?;
            }
            Arg::Flag(name @ "--shim", value) => {
                once(&mut shim_tool, name, text(name, value)?.to_owned())?;
            }
            Arg::Flag(name @ "--worker", value) => {
                once(&mut worker, name, text(name, value)?.to_owned())?;
            }
            Arg::Flag(name @ "--socket", value) => {
                once(&mut socket_path, name, PathBuf::from(text(name, value)?))?;
            }
            Arg::Flag("--test", _) => {
                run_test_service = true;
            }
            Arg::Flag(name, _) => return Err(unhandled(name)),
        }
    }
    if run_test_service {
        return Ok(
            swarm_queue::test_service::run_test_client(after).map(|code| {
                let byte = u8::try_from(code).unwrap_or(1);
                ExitCode::from(byte)
            }),
        );
    }
    if let Some(priority) = priority {
        opts.priority = priority;
    }
    if let Some(worker) = worker {
        opts.worker = worker;
    }
    if let Some(socket_path) = socket_path {
        opts.socket_path = socket_path;
    }
    let (program, cmd_args): (&str, Vec<String>) = if let Some(ref tool) = shim_tool {
        (tool.as_str(), after.to_vec())
    } else {
        let first = after.first().ok_or("no command given after '--'")?;
        (first.as_str(), after[1..].to_vec())
    };
    Ok(run_heavy_command(program, &cmd_args, &opts).map(|code| {
        let byte = u8::try_from(code).unwrap_or(1);
        ExitCode::from(byte)
    }))
}

/// `swarm land-staged <repo> [--target <branch>] [--ref <staged-ref>]`.
fn land_staged_cmd(repo: &str, rest: &[&str]) -> Parsed<std::io::Result<bool>> {
    if repo.starts_with('-') {
        return Err(format!("missing <repo> (got option '{repo}')"));
    }
    let spec = spec_of("land-staged");
    let mut target: Option<String> = None;
    let mut staged_ref: Option<String> = None;
    let mut words = rest.iter().copied();
    while let Some(arg) = next_arg(spec, &mut words) {
        match arg? {
            Arg::Positional(word) => return Err(unexpected(word)),
            Arg::Flag(name @ "--target", value) => target = Some(text(name, value)?.to_owned()),
            Arg::Flag(name @ "--ref", value) => staged_ref = Some(text(name, value)?.to_owned()),
            Arg::Flag(name, _) => return Err(unhandled(name)),
        }
    }
    let repo_path = Path::new(repo);
    Ok((|| -> std::io::Result<bool> {
        let branch = match target {
            Some(b) => b,
            None => git_stdout(repo_path, &["symbolic-ref", "--quiet", "--short", "HEAD"])
                .unwrap_or_else(|_| "main".to_owned()),
        };
        let waiting = pending_staged_tips(repo_path, &branch)?;
        if waiting.len() > 1 {
            eprintln!(
                "swarm: {} staged tips are waiting for {branch}:",
                waiting.len()
            );
            for tip in &waiting {
                eprintln!("swarm:   {} {}", tip.ref_name, tip.tip_sha);
            }
        }
        let landed = match land_staged_tip(repo_path, &branch, staged_ref.as_deref())? {
            PublishOutcome::Published { old_sha, new_sha } => {
                println!("published {branch}: {old_sha} -> {new_sha}");
                true
            }
            PublishOutcome::Staged {
                ref_name,
                tip_sha,
                reason,
            } => {
                eprintln!("swarm: still staged at {ref_name} ({tip_sha}): {reason}");
                false
            }
            PublishOutcome::CasConflict { observed_tip } => {
                eprintln!(
                    "swarm: {branch} diverged to {observed_tip}; rebase staged ref before landing"
                );
                false
            }
        };
        // Whatever is still waiting was not dropped: say where it is.
        let left = pending_staged_tips(repo_path, &branch)?;
        if landed && !left.is_empty() {
            eprintln!(
                "swarm: {} more staged tip(s) for {branch} did not land with this one:",
                left.len()
            );
            for tip in &left {
                eprintln!("swarm:   {} {}", tip.ref_name, tip.tip_sha);
            }
            eprintln!(
                "swarm: land one with `swarm land-staged {repo} --target {branch} --ref <ref>` if it fast-forwards {branch}, or merge it yourself with `git merge <ref>` and delete the ref."
            );
        }
        Ok(landed)
    })())
}

/// `swarm plan`.
fn plan(repo: &str, rest: &[&str]) -> Parsed<std::io::Result<bool>> {
    let spec = spec_of("plan");
    let mut grouped = None;
    let mut json = false;
    let mut tasks = Vec::new();
    let mut words = rest.iter().copied();
    while let Some(arg) = next_arg(spec, &mut words) {
        match arg? {
            Arg::Positional(task) => tasks.push(task.to_owned()),
            Arg::Flag(name @ "--group-checked", value) => {
                once(&mut grouped, name, text(name, value)?)?
            }
            Arg::Flag(name @ "--json", _) => once_switch(&mut json, name)?,
            Arg::Flag(name, _) => return Err(unhandled(name)),
        }
    }
    if tasks.is_empty() {
        return Err("no task files given".to_owned());
    }
    if let Some(out) = grouped {
        return Ok(
            swarm_queue::plan::group_checked(Path::new(repo), &tasks, Path::new(out), json).map(
                |text| {
                    println!("{text}");
                    true
                },
            ),
        );
    }
    Ok(
        swarm_queue::plan::analyze_plan(Path::new(repo), &tasks).map(|report| {
            let text = if json {
                swarm_queue::plan::format_plan_json(&report)
            } else {
                swarm_queue::plan::format_plan_text(&report)
            };
            println!("{}", text.trim_end());
            if !json {
                // What earlier runs on this repository learned, when any ran
                // with run memory on.
                let repo_path = Path::new(repo);
                let cfg = SwarmConfig::load_for_repo(repo_path).ok().flatten();
                let memory = MemorySummary::load(&default_memory_dir(repo_path, cfg.as_ref()));
                if !memory.is_empty() {
                    println!("\n{}", memory.render().trim_end());
                }
            }
            true
        }),
    )
}

/// `swarm pr`.
fn pr(run_dir: &str, rest: &[&str]) -> Parsed<std::io::Result<bool>> {
    let spec = spec_of("pr");
    let mut options = PrOptions {
        push: true,
        ..PrOptions::default()
    };
    let (mut open, mut out) = (false, None);
    let mut words = rest.iter().copied();
    while let Some(arg) = next_arg(spec, &mut words) {
        match arg? {
            Arg::Positional(word) => return Err(unexpected(word)),
            Arg::Flag("--open", _) => open = true,
            Arg::Flag("--draft", _) => options.draft = true,
            Arg::Flag("--no-push", _) => options.push = false,
            Arg::Flag(name @ "--base", value) => {
                options.base_branch = Some(text(name, value)?.to_owned());
            }
            Arg::Flag(name @ "--title", value) => {
                options.title = Some(text(name, value)?.to_owned());
            }
            Arg::Flag(name @ "--out", value) => out = Some(PathBuf::from(text(name, value)?)),
            Arg::Flag(name, _) => return Err(unhandled(name)),
        }
    }
    let path = swarm_queue::goal_session::resolve(Path::new(run_dir));
    if open && load_manifest_extra(&path, "goal_session").is_some() {
        return Err("--open cannot publish a branch-only goal session".into());
    }
    Ok(publish_pr(&path, &options, open, out.as_deref()))
}

fn publish_pr(
    run_dir: &Path,
    options: &PrOptions,
    open: bool,
    out: Option<&Path>,
) -> std::io::Result<bool> {
    let report = build_pr_report(run_dir, options)?;
    if let Some(out) = out {
        std::fs::write(out, &report.body)?;
    }
    if open {
        println!("{}", open_github_pr(&report, options)?.trim_end());
    } else if let Some(out) = out {
        println!("{}\n{}", report.title, out.display());
    } else {
        println!("{}\n\n{}", report.title, report.body);
    }
    Ok(true)
}

/// `swarm verify`.
fn verify_cmd(repo: &str, rest: &[&str]) -> Parsed<std::io::Result<ExitCode>> {
    if repo.starts_with('-') {
        return Err(format!("missing <repo> (got option '{repo}')"));
    }
    let spec = spec_of("verify");
    let mut independent = Vec::new();
    let mut range: Option<(String, String)> = None;
    let mut run_dir: Option<&str> = None;
    let mut test_cmd: Option<&str> = None;
    let mut mutation_budget: Option<usize> = None;
    let mut min_kill: Option<u8> = None;
    let mut mutation_timeout: Option<u64> = None;
    let mut gate_wrapper: Option<&str> = None;
    let mut compare: Option<(String, String)> = None;
    let mut probe_cmd: Option<&str> = None;
    let mut inputs: Vec<String> = Vec::new();
    let mut inputs_file: Option<&str> = None;
    let mut json = false;
    let mut words = rest.iter().copied();
    while let Some(arg) = next_arg(spec, &mut words) {
        match arg? {
            Arg::Positional(word) => {
                if range.is_some() {
                    return Err(unexpected(word));
                }
                let parsed_range = parse_revision_range(word).ok_or_else(|| {
                    format!("invalid revision range '{word}' (expected <base>..<head>)")
                })?;
                range = Some(parsed_range);
            }
            Arg::Flag(name @ "--run", value) => once(&mut run_dir, name, text(name, value)?)?,
            Arg::Flag(name @ "--test", value) => once(&mut test_cmd, name, text(name, value)?)?,
            Arg::Flag(name @ "--independent", value) => {
                independent.push(text(name, value)?.to_owned())
            }
            Arg::Flag(name @ "--mutation-budget", value) => {
                once(&mut mutation_budget, name, positive(name, value)?)?;
            }
            Arg::Flag(name @ "--min-kill", value) => once(
                &mut min_kill,
                name,
                parsed(name, value, "a whole number from 0 to 100", parse_pct)?,
            )?,
            Arg::Flag(name @ "--mutation-timeout", value) => {
                once(&mut mutation_timeout, name, positive(name, value)?)?;
            }
            Arg::Flag(name @ "--gate-wrapper", value) => {
                once(&mut gate_wrapper, name, text(name, value)?)?;
            }
            Arg::Flag(name @ "--compare", value) => {
                let ref_a = text(name, value)?;
                if ref_a.starts_with('-') {
                    return Err(format!(
                        "--compare revision must not start with '-', got '{ref_a}'"
                    ));
                }
                let Some(ref_b) = words.next() else {
                    return Err(
                        "--compare needs two revisions: --compare <ref-a> <ref-b>".to_owned()
                    );
                };
                if ref_b.trim().is_empty() || ref_b.starts_with('-') {
                    return Err(format!(
                        "--compare needs two revisions <ref-a> <ref-b>, got '{ref_a}' and '{ref_b}'"
                    ));
                }
                once(&mut compare, name, (ref_a.to_owned(), ref_b.to_owned()))?;
            }
            Arg::Flag(name @ "--probe", value) => once(&mut probe_cmd, name, text(name, value)?)?,
            Arg::Flag(name @ "--input", value) => {
                let val = value.ok_or_else(|| format!("{name} needs a value: {name} <val>"))?;
                inputs.push(val.to_owned());
            }
            Arg::Flag(name @ "--inputs-file", value) => {
                once(&mut inputs_file, name, text(name, value)?)?;
            }
            Arg::Flag(name @ "--json", _) => once_switch(&mut json, name)?,
            Arg::Flag(name, _) => return Err(unhandled(name)),
        }
    }

    let repo_path = Path::new(repo);
    if !independent.is_empty() {
        if run_dir.is_some()
            || test_cmd.is_some()
            || mutation_budget.is_some()
            || min_kill.is_some()
            || mutation_timeout.is_some()
            || compare.is_some()
            || probe_cmd.is_some()
            || !inputs.is_empty()
            || inputs_file.is_some()
        {
            return Err(
                "--independent only accepts a revision range, --gate-wrapper and --json".into(),
            );
        }
        let (base, head) = range.ok_or("--independent requires <base>..<head>")?;
        return Ok((|| {
            let cfg = SwarmConfig::load_for_repo(repo_path)?;
            let ctx = RunContext::isolated(true);
            ctx.set_gate_wrapper(
                gate_wrapper.or_else(|| cfg.as_ref().and_then(|c| c.gate.wrapper.as_deref())),
            );
            let (pass, report) = swarm_queue::mutation::independent_checks(
                repo_path,
                &base,
                &head,
                &independent,
                &ctx,
                json,
            )?;
            println!("{report}");
            Ok(exit_code(pass))
        })());
    }
    if let Some((ref_a, ref_b)) = compare {
        let Some(probe) = probe_cmd else {
            return Err("--compare needs --probe <cmd>".to_owned());
        };
        if range.is_some() {
            return Err("--compare cannot be combined with <base>..<head>".to_owned());
        }
        if run_dir.is_some() {
            return Err("--compare cannot be combined with --run".to_owned());
        }
        if test_cmd.is_some() {
            return Err("--compare cannot be combined with --test".to_owned());
        }
        if mutation_budget.is_some() {
            return Err("--compare cannot be combined with --mutation-budget".to_owned());
        }
        if mutation_timeout.is_some() {
            return Err("--compare cannot be combined with --mutation-timeout".to_owned());
        }
        if min_kill.is_some() {
            return Err("--compare cannot be combined with --min-kill".to_owned());
        }
        return Ok((|| -> std::io::Result<ExitCode> {
            let swarm_cfg = SwarmConfig::load_for_repo(repo_path)?;
            let mut probe_inputs = inputs;
            if let Some(path) = inputs_file {
                const MAX_INPUTS_BYTES: u64 = 4 * 1024 * 1024;
                let raw =
                    swarm_workspace::nofollow::read_no_follow(Path::new(path), MAX_INPUTS_BYTES)
                        .map_err(|err| {
                            std::io::Error::new(err.kind(), format!("--inputs-file {path}: {err}"))
                        })?;
                let content = String::from_utf8(raw).map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("--inputs-file {path} is not valid UTF-8"),
                    )
                })?;
                for line in content.lines() {
                    if !line.is_empty() {
                        probe_inputs.push(line.to_owned());
                    }
                }
            }
            let ctx = RunContext::isolated(true);
            ctx.set_gate_wrapper(
                gate_wrapper.or_else(|| swarm_cfg.as_ref().and_then(|c| c.gate.wrapper.as_deref())),
            );
            let report = swarm_queue::mutation::compare_candidates(
                repo_path,
                &ref_a,
                &ref_b,
                probe,
                &probe_inputs,
                MutationConfig::default().per_mutant_timeout,
                &ctx,
            )?;
            if json {
                println!("{}", report.to_json());
            } else {
                print!("{}", report.render());
            }
            Ok(exit_code(report.disagreements.is_empty()))
        })());
    }

    if probe_cmd.is_some() || !inputs.is_empty() || inputs_file.is_some() {
        return Err("--probe, --input and --inputs-file need --compare <ref-a> <ref-b>".to_owned());
    }
    if range.is_some() && run_dir.is_some() {
        return Err("<base>..<head> cannot be combined with --run <dir>".to_owned());
    }

    let swarm_cfg = match SwarmConfig::load_for_repo(repo_path) {
        Ok(cfg) => cfg,
        Err(err) => return Ok(Err(err)),
    };
    let cfg_full_cmd = swarm_cfg
        .as_ref()
        .and_then(|c| c.gate.full_cmd.as_deref())
        .filter(|s| !s.trim().is_empty());
    if run_dir.is_none() && test_cmd.or(cfg_full_cmd).is_none() {
        return Err(
            "missing test command: pass --test <cmd>, use --run <dir>, or set [gate] full_cmd in swarm.toml"
                .to_owned(),
        );
    }

    Ok((|| -> std::io::Result<ExitCode> {
        let (git_source, base, head, resolved_test, run_wrapper) = if let Some(dir_raw) = run_dir {
            let dir = swarm_queue::goal_session::resolve(Path::new(dir_raw));
            let manifest = load_run_manifest(&dir)?;
            if manifest.base.trim().is_empty() {
                return Err(std::io::Error::other(format!(
                    "run in {} does not record a base commit",
                    dir.display()
                )));
            }
            let head = verified_resume_base(&dir, &manifest)?;
            let in_repo = git_stdout(repo_path, &["cat-file", "-t", &head]).is_ok()
                && git_stdout(repo_path, &["cat-file", "-t", &manifest.base]).is_ok();
            let source = if !in_repo && dir.join("objects.git").is_dir() {
                dir.join("objects.git")
            } else {
                repo_path.to_path_buf()
            };
            let run_test = (!manifest.test.trim().is_empty()).then_some(manifest.test.as_str());
            let resolved = test_cmd
                .or(run_test)
                .or(cfg_full_cmd)
                .ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "missing test command: pass --test <cmd> or set [gate] full_cmd in swarm.toml",
                    )
                })?
                .to_owned();
            let saved_wrapper = load_run_flags(&dir).and_then(|f| f.gate_wrapper);
            (source, manifest.base, head, resolved, saved_wrapper)
        } else {
            let (base, head) = range.unwrap_or_else(|| ("HEAD~1".to_owned(), "HEAD".to_owned()));
            let resolved = test_cmd
                .or(cfg_full_cmd)
                .expect("checked above when --run is absent")
                .to_owned();
            (repo_path.to_path_buf(), base, head, resolved, None)
        };

        let ctx = RunContext::isolated(true);
        ctx.set_gate_wrapper(
            gate_wrapper
                .or(run_wrapper.as_deref())
                .or_else(|| swarm_cfg.as_ref().and_then(|c| c.gate.wrapper.as_deref())),
        );
        let defaults = MutationConfig::default();
        let cfg_budget = swarm_cfg.as_ref().map(|c| c.protect.mutation_budget);
        let cfg_min_kill = swarm_cfg.as_ref().map(|c| c.protect.mutation_min_kill);
        let per_mutant_timeout = swarm_queue::mutation::resolve_mutation_timeout(
            mutation_timeout,
            swarm_cfg.as_ref(),
            None,
            None,
        );
        let config = MutationConfig {
            mode: MutationMode::Enforce,
            budget: mutation_budget.or(cfg_budget).unwrap_or(defaults.budget),
            min_kill_pct: min_kill.or(cfg_min_kill).unwrap_or(defaults.min_kill_pct),
            per_mutant_timeout,
        };
        let delegated = if test_cmd.is_none() {
            swarm_cfg
                .as_ref()
                .and_then(|c| swarm_queue::mutation::delegated_from_config(c, &resolved_test))
        } else {
            None
        };
        let full_timeout = swarm_cfg
            .as_ref()
            .map(|c| Duration::from_secs(c.gate.timeout_s).max(per_mutant_timeout));
        let mut_env = swarm_queue::mutation::MutationEnv {
            extra_env: None,
            delegated: delegated.as_ref(),
            full_timeout,
            baseline_timeout: full_timeout,
        };
        let result = swarm_queue::mutation::verify_range_with_env(
            &git_source,
            &base,
            &head,
            &resolved_test,
            &config,
            &mut_env,
            swarm_cfg.as_ref(),
            &ctx,
        )?;
        if json {
            println!("{}", result.to_json());
        } else {
            print!("{}", result.render());
        }
        Ok(exit_code(result.passed))
    })())
}

/// `swarm goal`.
fn goal(spec: &str, repo: &str, rest: &[String]) -> Parsed<std::io::Result<bool>> {
    let command = spec_of("goal");
    let split = rest.iter().position(|arg| arg == "--");
    let (before, runner) = match split {
        Some(at) => (&rest[..at], Some(rest[at + 1..].to_vec())),
        None => (rest, None),
    };
    let (mut json, mut execute, mut open_pr) = (false, false, false);
    let (
        mut auto_route,
        mut no_auto_route,
        mut contract_first,
        mut eager_workers,
        mut reuse_landed_baseline,
    ) = (false, false, false, false, false);
    let mut collaboration = None;
    let mut plan_reviewer = None;
    let mut max_spawn = None;
    let mut policy = None;
    let mut suggest_paths = false;
    let mut draft_policy = false;
    let mut jobs: Option<usize> = None;
    let mut final_check = None;
    let (mut auto_merge, mut max_tasks, mut out_dir, mut test, mut profile) =
        (None, None, None, None, None);
    let (mut model, mut effort) = (None, None);
    let mut words = before.iter().map(String::as_str);
    while let Some(arg) = next_arg(command, &mut words) {
        match arg? {
            Arg::Positional(word) => return Err(unexpected(word)),
            Arg::Flag(name @ "--suggest-paths", _) => once_switch(&mut suggest_paths, name)?,
            Arg::Flag(name @ "--draft-policy", _) => once_switch(&mut draft_policy, name)?,
            Arg::Flag(name @ "--json", _) => once_switch(&mut json, name)?,
            Arg::Flag(name @ "--execute", _) => once_switch(&mut execute, name)?,
            Arg::Flag(name @ "--auto-route", _) => once_switch(&mut auto_route, name)?,
            Arg::Flag(name @ "--no-auto-route", _) => once_switch(&mut no_auto_route, name)?,
            Arg::Flag(name @ "--contract-first", _) => once_switch(&mut contract_first, name)?,
            Arg::Flag(name @ "--eager-workers", _) => once_switch(&mut eager_workers, name)?,
            Arg::Flag(name @ "--reuse-landed-baseline", _) => {
                once_switch(&mut reuse_landed_baseline, name)?;
            }
            Arg::Flag(name @ "--policy", value) => once(&mut policy, name, text(name, value)?)?,
            Arg::Flag(name @ "--open-pr", _) => once_switch(&mut open_pr, name)?,
            Arg::Flag(name @ ("--auto-merge" | "--no-auto-merge"), _) => {
                let merge = name == "--auto-merge";
                if auto_merge.is_some_and(|earlier| earlier != merge) {
                    return Err("--auto-merge cannot be combined with --no-auto-merge".to_owned());
                }
                once(&mut auto_merge, name, merge)?;
            }
            Arg::Flag(name @ "--max-tasks", value) => {
                once(&mut max_tasks, name, positive(name, value)?)?;
            }
            Arg::Flag(name @ "--out-dir", value) => {
                once(&mut out_dir, name, PathBuf::from(text(name, value)?))?;
            }
            Arg::Flag(name @ "--test", value) => once(&mut test, name, text(name, value)?)?,
            Arg::Flag(name @ "--jobs", value) => once(&mut jobs, name, positive(name, value)?)?,
            Arg::Flag(name @ "--plan-reviewer", value) => {
                once(&mut plan_reviewer, name, text(name, value)?)?
            }
            Arg::Flag(name @ "--max-spawn", value) => {
                once(&mut max_spawn, name, spawn_limit(name, value)?)?
            }
            Arg::Flag(name @ "--collaboration", value) => {
                once(&mut collaboration, name, collaboration_mode(value)?)?
            }
            Arg::Flag(name @ "--final-check", value) => {
                once(&mut final_check, name, text(name, value)?)?
            }
            Arg::Flag(name @ "--profile", value) => {
                parsed(name, value, "fast, safe, strict or proof", parse_profile)?;
                once(&mut profile, name, value.unwrap_or_default())?;
            }
            Arg::Flag(name @ "--model", value) => {
                parsed(name, value, "a model name such as haiku", |raw| {
                    swarm_queue::goal::is_model_name(raw).then_some(())
                })?;
                once(&mut model, name, value.unwrap_or_default())?;
            }
            Arg::Flag(name @ "--effort", value) => {
                parsed(name, value, "low, medium, high, xhigh or max", |raw| {
                    matches!(raw, "low" | "medium" | "high" | "xhigh" | "max").then_some(())
                })?;
                once(&mut effort, name, value.unwrap_or_default())?;
            }
            Arg::Flag(name, _) => return Err(unhandled(name)),
        }
    }
    if !execute || policy.is_some() || draft_policy || suggest_paths {
        for (supplied, flag) in [
            (collaboration.is_some(), "--collaboration"),
            (plan_reviewer.is_some(), "--plan-reviewer"),
            (max_spawn.is_some(), "--max-spawn"),
        ] {
            if supplied {
                return Err(format!("{flag} requires ordinary goal --execute"));
            }
        }
    }
    if draft_policy {
        if runner.is_some()
            || suggest_paths
            || policy.is_some()
            || execute
            || auto_route
            || no_auto_route
            || contract_first
            || eager_workers
            || reuse_landed_baseline
            || jobs.is_some()
            || open_pr
            || final_check.is_some()
            || auto_merge.is_some()
            || max_tasks.is_some()
            || out_dir.is_some()
            || test.is_some()
            || profile.is_some()
            || model.is_some()
            || effort.is_some()
        {
            return Err("--draft-policy accepts only optional --json".to_owned());
        }
        return Ok(
            swarm_queue::goal::draft_policy(spec, Path::new(repo)).map(|draft| {
                println!("{}", draft.trim_end());
                true
            }),
        );
    }
    if suggest_paths {
        if runner.is_some()
            || execute
            || auto_route
            || no_auto_route
            || contract_first
            || eager_workers
            || reuse_landed_baseline
            || jobs.is_some()
            || open_pr
            || final_check.is_some()
            || auto_merge.is_some()
            || max_tasks.is_some()
            || out_dir.is_some()
            || test.is_some()
            || profile.is_some()
            || model.is_some()
            || effort.is_some()
        {
            return Err("--suggest-paths accepts only --policy and --json".to_owned());
        }
        return Ok(swarm_queue::goal::suggest_paths(
            spec,
            Path::new(repo),
            policy.map(Path::new),
            json,
        )
        .map(|preview| {
            println!("{}", preview.trim_end());
            true
        }));
    }
    if runner.is_some() && (model.is_some() || effort.is_some()) {
        return Err("--model and --effort configure the built-in Claude Code runner and cannot be combined with a runner after '--': give the model in that runner's own arguments".to_owned());
    }
    if policy.is_some() {
        if !execute {
            return Err("--policy needs --execute".to_owned());
        }
        if open_pr
            || auto_merge == Some(true)
            || final_check.is_some()
            || profile.is_some()
            || eager_workers
            || reuse_landed_baseline
        {
            return Err("--policy is branch-only and cannot be combined with --auto-merge, --open-pr, --final-check, --profile, --eager-workers or --reuse-landed-baseline".to_owned());
        }
    }
    if runner.as_ref().is_some_and(Vec::is_empty) {
        return Err("no runner command after '--'".to_owned());
    }
    if !execute && jobs.is_some() {
        return Err("--jobs needs --execute".to_owned());
    }
    if !execute && final_check.is_some() {
        return Err("--final-check needs --execute".to_owned());
    }
    if !execute && (auto_merge.is_some() || open_pr) {
        return Err("--auto-merge, --no-auto-merge and --open-pr need --execute".to_owned());
    }
    if !execute && (eager_workers || reuse_landed_baseline) {
        return Err("--eager-workers and --reuse-landed-baseline need --execute".to_owned());
    }
    if open_pr && auto_merge == Some(true) {
        return Err("--open-pr cannot be combined with --auto-merge".to_owned());
    }
    // Validate before spending a planner turn, and keep the same configuration
    // (including the gate wrapper) throughout execution.
    let swarm_cfg = if execute {
        match SwarmConfig::load_for_repo(Path::new(repo)) {
            Ok(cfg) => cfg,
            Err(error) => return Ok(Err(error)),
        }
    } else {
        SwarmConfig::load_for_repo(Path::new(repo)).ok().flatten()
    };
    if execute && policy.is_none() {
        let mode = resolve_collaboration(collaboration, swarm_cfg.as_ref())?;
        resolve_plan_reviewer(mode, plan_reviewer, swarm_cfg.as_ref())?;
        collaboration = Some(mode);
    }
    if auto_route && no_auto_route {
        return Err("--auto-route cannot be combined with --no-auto-route".to_owned());
    }
    let effective_auto_route = !no_auto_route
        && (auto_route
            || swarm_cfg.as_ref().is_some_and(|c| c.profile.static_routing)
            || (runner.is_none() && max_tasks != Some(1)));
    let configured_test = swarm_cfg.as_ref().and_then(|c| c.gate.full_cmd.as_deref());
    if execute
        && test
            .or(configured_test)
            .is_none_or(|cmd| cmd.trim().is_empty())
    {
        return Err("--execute needs --test <cmd> or [gate] full_cmd in swarm.toml".to_owned());
    }
    // Looked up only once the command line is known to be valid, and before
    // anything is spent: with no runner installed the error says what to do.
    let explicit_runner = runner.is_some();
    let plan_only_direct = !execute && max_tasks == Some(1);
    let mut deferred_runner_err: Option<std::io::Error> = None;
    let mut runner = match runner {
        None if plan_only_direct => Vec::new(),
        Some(runner) => runner,
        None => match swarm_queue::runner::default_runner(Some(Path::new(repo)), model) {
            Ok(runner) => runner,
            Err(error) if !execute && effective_auto_route => {
                deferred_runner_err = Some(error);
                Vec::new()
            }
            Err(error) => return Ok(Err(error)),
        },
    };
    if !plan_only_direct
        && !explicit_runner
        && !runner.is_empty()
        && (model.is_some() || effort.is_some())
    {
        let Some((model_at, effort_at)) = builtin_claude_settings(&runner) else {
            return Ok(Err(std::io::Error::other(format!(
                "--model and --effort only configure the built-in Claude Code runner, but the default runner here is {}. Give the model in that command instead, or unset SWARM_DEFAULT_RUNNER and install Claude Code",
                default_runner_origin(&runner)
            ))));
        };
        if let Some(model) = model {
            runner[model_at] = model.to_owned();
        }
        if let Some(effort) = effort {
            runner[effort_at] = effort.to_owned();
        }
    }
    // Said before anything is spent: the same command plans and does the work.
    let readiness = swarm_queue::effort::assess_goal_readiness(
        spec,
        final_check.is_some(),
        policy.is_some(),
        &[],
    );
    if !readiness.ready {
        for warning in &readiness.warnings {
            eprintln!("swarm goal: readiness warning: {warning}");
        }
        for suggestion in &readiness.suggestions {
            eprintln!("swarm goal: suggestion: {suggestion}");
        }
    }
    if plan_only_direct {
        eprintln!("swarm goal: writing one task without a planner");
    } else if runner.is_empty() && effective_auto_route {
        eprintln!("swarm goal: attempting zero-token static routing");
    } else {
        eprintln!("swarm goal: {}", runner_notice(&runner, explicit_runner));
    }
    // What the run would be refused for is checked before the planner spends
    // a model turn: a repository without a commit and, when the result is to
    // be merged, a work tree with uncommitted changes.
    if execute {
        let repo_path = Path::new(repo);
        if let Err(error) = swarm_queue::run::check_repository_has_commit(repo_path) {
            return Ok(Err(error));
        }
        let merges = policy.is_none()
            && !open_pr
            && (auto_merge == Some(true)
                || (auto_merge.is_none() && auto_merge_main_enabled(repo_path)));
        if merges {
            if let Err(error) = check_clean_worktree(repo_path).and_then(|_| {
                require_independent_check(final_check, test.or(configured_test).unwrap_or_default())
            }) {
                return Ok(Err(error));
            }
        }
    }
    if let Some(path) = policy {
        return Ok((|| {
            let objective = swarm_queue::goal::resolve_spec(spec)?;
            swarm_queue::goal_session::start_with_options(
                swarm_queue::goal_session::Request {
                    repo: Path::new(repo),
                    objective: &objective,
                    policy: Path::new(path),
                    runner: &runner,
                    test: test.or(configured_test).unwrap(),
                    jobs: jobs.unwrap_or_else(|| {
                        swarm_cfg
                            .as_ref()
                            .map_or(2, |c| c.profile.max_concurrent_agents.min(2))
                    }),
                    max_tasks,
                    out_dir: out_dir.as_deref(),
                    json,
                },
                swarm_queue::goal_session::GoalSessionOptions {
                    auto_route,
                    contract_first,
                },
            )
        })());
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let id = format!("{stamp}-{}", std::process::id());
    let out_dir = out_dir.unwrap_or_else(|| std::env::temp_dir().join(format!("swarm-goal-{id}")));
    Ok((|| {
        let ctx = RunContext::isolated(true);
        let goal_text = swarm_queue::goal::resolve_spec(spec)?;
        let plan = match swarm_queue::goal::slice_goal_with_options(
            Path::new(repo),
            &goal_text,
            &runner,
            &out_dir,
            max_tasks.unwrap_or(6),
            Duration::from_secs(600),
            &ctx,
            swarm_queue::goal::GoalSliceOptions {
                model,
                auto_route: effective_auto_route,
                contract_first,
            },
        ) {
            Ok(plan) => plan,
            Err(error) => {
                if let Some(runner_err) = deferred_runner_err
                    .filter(|_| error.to_string().contains("planner command is empty"))
                {
                    return Err(runner_err);
                }
                return Err(error);
            }
        };
        let text = if json {
            swarm_queue::goal::format_goal_plan_json(&plan)
        } else {
            swarm_queue::goal::format_goal_plan_text(&plan)
        };
        println!("{}", text.trim_end());
        if !execute {
            return Ok(true);
        }
        let branch = format!("swarm/goal-{id}");
        let run_dir = PathBuf::from(format!("{}-run", plan.out_dir.display()));
        let mut args = Vec::new();
        if let Some(mode) = collaboration {
            args.extend(["--collaboration".to_owned(), mode.as_str().to_owned()]);
        }
        if let Some(reviewer) = plan_reviewer {
            args.extend(["--plan-reviewer".to_owned(), reviewer.to_owned()]);
        }
        if let Some(limit) = max_spawn {
            args.extend(["--max-spawn".to_owned(), limit.to_string()]);
        }
        let cfg_pinned = swarm_cfg.as_ref().is_some_and(|c| c.profile.pinned);
        let chosen_profile = match profile {
            Some(explicit) => explicit,
            None if cfg_pinned => "",
            None => plan.plan_report.recommended_profile.as_str(),
        };
        let planned_protect = plan
            .plan_report
            .recommended_flags
            .iter()
            .find_map(|flag| flag.strip_prefix("--protect "));
        if !chosen_profile.is_empty() {
            args.extend(["--profile".to_owned(), chosen_profile.to_owned()]);
            // When the profile came from the planner (not an explicit CLI
            // `--profile`), preserve an explicit `[protect] mode` or
            // `[profile] union_mode` from `swarm.toml`.
            if profile.is_none() {
                if let Some(cfg) = swarm_cfg.as_ref() {
                    let mode = cfg.protect.mode.trim();
                    let profile_sets_protect =
                        matches!(chosen_profile, "safe" | "strict" | "proof")
                            || planned_protect.is_some();
                    if cfg.protect.mode_explicit
                        && !mode.is_empty()
                        && (mode.eq_ignore_ascii_case("identity") || profile_sets_protect)
                    {
                        args.extend(["--protect-mode".to_owned(), mode.to_owned()]);
                    }
                    if let Some(ref um) = cfg.profile.union_mode {
                        let um = um.trim();
                        if !um.is_empty() {
                            args.push(format!("--union={um}"));
                        }
                    }
                }
            }
        }
        // Let run_command apply the project's concurrency limit when present.
        if let Some(limit) = jobs.or_else(|| swarm_cfg.is_none().then_some(2)) {
            args.extend(["--jobs".to_owned(), limit.to_string()]);
        }
        if let Some(check) = final_check {
            args.extend(["--final-check".to_owned(), check.to_owned()]);
        }
        if eager_workers {
            args.push("--eager-workers".to_owned());
        }
        if reuse_landed_baseline {
            args.push("--reuse-landed-baseline".to_owned());
        }
        if auto_merge == Some(true) {
            args.push("--auto-merge".to_owned());
        } else if open_pr || auto_merge == Some(false) {
            args.push("--no-auto-merge".to_owned());
        }
        // The plan says which path it protects; protect that one, not the
        // profile's default `tests`. Mode and gate lanes stay with the profile.
        if let Some(path) = planned_protect {
            args.extend(["--protect".to_owned(), path.to_owned()]);
        }
        args.extend(plan.task_files.iter().cloned());
        args.push("--".to_owned());
        args.extend(runner.iter().cloned());
        let run_dir_text = run_dir.display().to_string();
        let green = run_command(repo, &branch, &run_dir_text, test, &args, swarm_cfg).map_err(
            |problem| {
                std::io::Error::other(format!("could not build the run for this goal: {problem}"))
            },
        )??;
        if open_pr && green {
            let options = PrOptions {
                push: true,
                ..PrOptions::default()
            };
            publish_pr(&run_dir, &options, true, None)?;
        } else if open_pr {
            eprintln!("swarm: skipping --open-pr because the run did not fully succeed");
        } else if green
            && !json
            && auto_merge != Some(true)
            && load_manifest_extra(&run_dir, "auto_merge_main").is_none()
        {
            print_goal_review(&run_dir);
        }
        Ok(green)
    })())
}

/// Where the model and the effort sit in `runner` when it is the built-in
/// Claude Code command of `swarm_queue::runner::claude_runner`:
/// `env DISABLE_AUTOUPDATER=1 <claude> -p --model <m> --effort <e> ...`.
fn builtin_claude_settings(runner: &[String]) -> Option<(usize, usize)> {
    let word = |at: usize| runner.get(at).map(String::as_str);
    (!std::env::var("SWARM_DEFAULT_RUNNER").is_ok_and(|raw| !raw.trim().is_empty())
        && word(0) == Some("env")
        && word(1) == Some("DISABLE_AUTOUPDATER=1")
        && word(3) == Some("-p")
        && word(4) == Some("--model")
        && word(6) == Some("--effort")
        && runner.len() > 7)
        .then_some((5, 7))
}

/// How a default runner that is not the built-in Claude Code one was chosen.
fn default_runner_origin(runner: &[String]) -> String {
    let configured = std::env::var("SWARM_DEFAULT_RUNNER").is_ok_and(|raw| !raw.trim().is_empty());
    let program = runner.first().map_or("", String::as_str);
    if configured {
        format!("SWARM_DEFAULT_RUNNER ({program})")
    } else if program == "codex" {
        "Codex (codex), because Claude Code was not found".to_owned()
    } else {
        program.to_owned()
    }
}

/// One line saying which runner, and for the built-in one which model and
/// effort, `swarm goal` is about to plan and work with.
fn runner_notice(runner: &[String], explicit: bool) -> String {
    if explicit {
        return format!(
            "using the runner given after '--': {}",
            runner.first().map_or("", String::as_str)
        );
    }
    match builtin_claude_settings(runner) {
        Some((model_at, effort_at)) => format!(
            "using Claude Code ({}), model {}, effort {} (change with --model, --effort, or a runner after '--')",
            runner[2], runner[model_at], runner[effort_at]
        ),
        None => format!(
            "using the default runner {}",
            default_runner_origin(runner)
        ),
    }
}

/// Use the recorded commits even if the user has since moved HEAD.
fn print_goal_review(run: &Path) {
    let Ok(manifest) = load_run_manifest(run) else {
        return;
    };
    let Some(publication) = load_run_disposition(run).ok().and_then(|r| r.publication) else {
        return;
    };
    if matches!(publication.status.as_str(), "published" | "staged") {
        println!(
            "Review {} with `git -C {} diff {} {}`",
            publication.ref_name,
            swarm_queue::assist::sh_quote(&manifest.repo.to_string_lossy()),
            manifest.base,
            publication.tip
        );
    }
}

fn report_merge(result: std::io::Result<AutoMergeOutcome>) -> bool {
    match result {
        Ok(outcome) => {
            println!(
                "# merged\t{}\t{}\trollback={}\tff={}",
                outcome.target_branch,
                outcome.merged_tip,
                outcome.rollback_ref,
                outcome.fast_forwarded
            );
            true
        }
        Err(err) => {
            eprintln!("swarm: auto-merge failed: {err}");
            false
        }
    }
}

// A retry should never silently drop a gate that protected the initial run.
fn remember_main_merge(dir: &Path, final_check: Option<&str>) -> std::io::Result<()> {
    if let Some(check) = final_check {
        write_atomic(&dir.join("main-final-check.sh"), check.as_bytes())?;
    }
    save_manifest_extra(
        dir,
        "auto_merge_main",
        if final_check.is_some() {
            "with-check"
        } else {
            "true"
        },
    )
}

/// What `swarm run` was asked for on the command line, before defaults from
/// `swarm.toml` or a profile are applied.
#[derive(Default)]
struct RunArgs<'a> {
    collaboration: Option<Collaboration>,
    plan_reviewer: Option<&'a str>,
    tasks: Vec<String>,
    /// The switches that were given.
    flags: Vec<&'static str>,
    profile: Option<Profile>,
    union_mode: Option<UnionMode>,
    protect: Option<&'a str>,
    protect_mode: Option<ProtectMode>,
    test: Option<&'a str>,
    fast_test: Option<&'a str>,
    publish_policy: Option<PublishPolicy>,
    max_builds: Option<usize>,
    max_train_size: Option<usize>,
    disk_floor_gb: Option<f64>,
    timeout: Option<Duration>,
    test_timeout: Option<Duration>,
    jobs: Option<usize>,
    gate_lanes: Option<usize>,
    final_check: Option<&'a str>,
    post_merge: Option<&'a str>,
    max_cost_usd: Option<f64>,
    port_base: Option<u16>,
    port_stride: Option<u16>,
    check_cmd: Option<&'a str>,
    flake_rerun: Option<&'a str>,
    flake_retry: Option<u32>,
    max_spawn: Option<usize>,
    memory_dir: Option<&'a str>,
    gate_cache_dir: Option<&'a str>,
    sync_trunk: Option<&'a str>,
    gate_wrapper: Option<&'a str>,
    ssi_mode: Option<SsiMode>,
    mutation_gate: Option<MutationMode>,
    mutation_budget: Option<usize>,
    mutation_min_kill: Option<u8>,
    mutation_timeout: Option<u64>,
    interaction_guard: Option<InteractionGuardMode>,
    sandbox_mode: Option<swarm_queue::SandboxMode>,
    sidecars: Vec<&'a str>,
}

/// Pairs of `swarm run` switches that contradict each other.
const RUN_EXCLUSIVE: [(&str, &str); 2] = [
    ("--auto-merge", "--no-auto-merge"),
    ("--memory", "--no-memory"),
];

/// Read the options and task files of `swarm run` (the words before `--`).
/// Nothing is touched on disk: a mistake is reported before the run starts.
fn parse_run_args(before: &[String]) -> Parsed<RunArgs<'_>> {
    let spec = spec_of("run");
    let mut args = RunArgs::default();
    let mut words = before.iter().map(String::as_str).peekable();
    while let Some(&word) = words.peek() {
        // Older scripts explicitly disabled sharding. Only that no-op is compatible.
        if let Some(tail) = word.strip_prefix("--shard-queue") {
            let disabled =
                |v: &str| matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "false");
            if tail.strip_prefix('=').is_some_and(disabled) {
                words.next();
                continue;
            }
            if tail.is_empty() {
                words.next();
                if words.next_if(|v| disabled(v)).is_some() {
                    continue;
                }
                return Err(unknown_option(word));
            }
        }
        let arg = next_arg(spec, &mut words).expect("peeked argument");
        let (name, value) = match arg? {
            Arg::Positional(task) => {
                args.tasks.push(task.to_owned());
                continue;
            }
            Arg::Flag(name, value) => (name, value),
        };
        match name {
            "--plan-reviewer" => once(&mut args.plan_reviewer, name, text(name, value)?)?,
            "--collaboration" => once(&mut args.collaboration, name, collaboration_mode(value)?)?,
            "--profile" => once(
                &mut args.profile,
                name,
                parsed(name, value, "fast, safe, strict or proof", parse_profile)?,
            )?,
            "--union" => {
                let mode = match value {
                    None => match words.peek().copied().and_then(parse_union_mode) {
                        Some(next_mode) => {
                            words.next();
                            next_mode
                        }
                        None => UnionMode::All,
                    },
                    given => parsed(
                        name,
                        given,
                        "all, append-only, structural or off",
                        parse_union_mode,
                    )?,
                };
                once(&mut args.union_mode, name, mode)?;
            }
            "--ssi" => {
                let mode = match value {
                    None => match words.peek().copied().and_then(parse_ssi_mode) {
                        Some(next_mode) => {
                            words.next();
                            next_mode
                        }
                        None => SsiMode::Escalate,
                    },
                    given => parsed(name, given, "off, escalate or strict", parse_ssi_mode)?,
                };
                once(&mut args.ssi_mode, name, mode)?;
            }
            "--mutation-gate" => once(
                &mut args.mutation_gate,
                name,
                parsed(name, value, "off, report or enforce", parse_mutation_mode)?,
            )?,
            "--mutation-budget" => once(&mut args.mutation_budget, name, positive(name, value)?)?,
            "--mutation-min-kill" => once(
                &mut args.mutation_min_kill,
                name,
                parsed(name, value, "a whole number from 0 to 100", parse_pct)?,
            )?,
            "--mutation-timeout" => once(&mut args.mutation_timeout, name, positive(name, value)?)?,
            "--interaction-guard" => {
                let mode = match value {
                    None => match words.peek().copied().and_then(parse_interaction_guard_mode) {
                        Some(next_mode) => {
                            words.next();
                            next_mode
                        }
                        None => InteractionGuardMode::Enforce,
                    },
                    given => parsed(
                        name,
                        given,
                        "off, report or enforce",
                        parse_interaction_guard_mode,
                    )?,
                };
                once(&mut args.interaction_guard, name, mode)?;
            }
            "--sandbox" => {
                let mode = match value {
                    None => match words.peek().copied().and_then(parse_sandbox_mode) {
                        Some(next_mode) => {
                            words.next();
                            next_mode
                        }
                        None => swarm_queue::SandboxMode::On,
                    },
                    given => parsed(
                        name,
                        given,
                        "auto, on, off, gvisor or firecracker",
                        parse_sandbox_mode,
                    )?,
                };
                once(&mut args.sandbox_mode, name, mode)?;
            }
            "--no-sandbox" => {
                if value.is_some() {
                    return Err("--no-sandbox takes no value".to_owned());
                }
                once(&mut args.sandbox_mode, name, swarm_queue::SandboxMode::Off)?;
            }
            "--sidecar" => args.sidecars.push(text(name, value)?),
            "--protect" => once(&mut args.protect, name, text(name, value)?)?,
            "--protect-mode" => once(
                &mut args.protect_mode,
                name,
                parsed(name, value, "lines, semantic, strict or identity", |raw| {
                    ProtectMode::from_str(raw).ok()
                })?,
            )?,
            "--publish-policy" => once(
                &mut args.publish_policy,
                name,
                parsed(
                    name,
                    value,
                    "ff-clean, stage-ref or detach-blocked",
                    |raw| PublishPolicy::parse(raw).ok(),
                )?,
            )?,
            "--max-builds" => once(&mut args.max_builds, name, positive(name, value)?)?,
            "--max-train-size" => once(&mut args.max_train_size, name, positive(name, value)?)?,
            "--jobs" => once(&mut args.jobs, name, positive(name, value)?)?,
            "--gate-lanes" => once(&mut args.gate_lanes, name, positive(name, value)?)?,
            "--timeout" => once(
                &mut args.timeout,
                name,
                Duration::from_secs(positive(name, value)?),
            )?,
            "--test-timeout" => once(
                &mut args.test_timeout,
                name,
                Duration::from_secs(positive(name, value)?),
            )?,
            "--disk-floor-gb" => once(
                &mut args.disk_floor_gb,
                name,
                parsed(
                    name,
                    value,
                    "a number of gigabytes, 0 or more",
                    parse_nonneg_f64,
                )?,
            )?,
            "--max-cost-usd" => once(
                &mut args.max_cost_usd,
                name,
                parsed(name, value, "an amount above 0", parse_usd)?,
            )?,
            "--port-base" => once(
                &mut args.port_base,
                name,
                parsed(name, value, "a port from 1 to 65535", parse_port)?,
            )?,
            "--port-stride" => once(
                &mut args.port_stride,
                name,
                parsed(name, value, "a count from 1 to 65535", parse_port)?,
            )?,
            "--flake-retry" => once(
                &mut args.flake_retry,
                name,
                parsed(name, value, "a whole number from 0 to 5", |raw| {
                    raw.parse().ok().filter(|retries| *retries <= 5)
                })?,
            )?,
            "--max-spawn" => once(&mut args.max_spawn, name, spawn_limit(name, value)?)?,
            "--test" => once(&mut args.test, name, text(name, value)?)?,
            "--fast-test" => once(&mut args.fast_test, name, text(name, value)?)?,
            "--final-check" => once(&mut args.final_check, name, text(name, value)?)?,
            "--post-merge" => once(&mut args.post_merge, name, text(name, value)?)?,
            "--check" => once(&mut args.check_cmd, name, text(name, value)?)?,
            "--flake-rerun" => once(&mut args.flake_rerun, name, text(name, value)?)?,
            "--memory-dir" => once(&mut args.memory_dir, name, text(name, value)?)?,
            "--gate-cache-dir" => once(&mut args.gate_cache_dir, name, text(name, value)?)?,
            "--sync-trunk" => once(&mut args.sync_trunk, name, text(name, value)?)?,
            "--gate-wrapper" => once(&mut args.gate_wrapper, name, text(name, value)?)?,
            // Everything else the reference lists without a value is a switch.
            switch if spec.flag(switch).is_some_and(|flag| flag.value.is_empty()) => {
                args.flags.push(switch);
            }
            other => return Err(unhandled(other)),
        }
    }
    for (first, second) in RUN_EXCLUSIVE {
        if args.flags.contains(&first) && args.flags.contains(&second) {
            return Err(format!("{first} cannot be combined with {second}"));
        }
    }
    if args.tasks.is_empty() {
        return Err("no task files given".to_owned());
    }
    Ok(args)
}

/// The pathspec `--profile safe|strict` protects when `--protect` names none.
const DEFAULT_PROTECT: &str = "tests";

/// Whether `pathspec` matches at least one tracked file of `repo`. A failure
/// to ask counts as a match: the caller only warns about a certain miss.
fn pathspec_has_tracked_files(repo: &Path, pathspec: &str) -> bool {
    swarm_queue::process::git_command(repo)
        .args(["ls-files", "--", pathspec])
        .output()
        .map_or(true, |out| {
            !out.status.success() || !out.stdout.iter().all(u8::is_ascii_whitespace)
        })
}

/// Whether `word` names a task file and not a one-word test command: a
/// regular file that has no execute bit, or is named `.md`, `.markdown` or
/// `.txt`, or starts with `---` front matter. The mode bit alone is not
/// enough: task files unpacked from an archive or copied from a filesystem
/// without modes are often executable.
fn plain_file(word: &str) -> bool {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    let path = Path::new(word);
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if meta.permissions().mode() & 0o111 == 0 {
        return true;
    }
    let text_name = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["md", "markdown", "txt"]
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        });
    let mut start = [0u8; 3];
    text_name
        || std::fs::File::open(path)
            .and_then(|mut file| file.read_exact(&mut start))
            .is_ok_and(|()| &start == b"---")
}

/// Rewrite an option with its value attached by `=` as two words, for the options of
/// `spec` that need a value, up to a `--` terminator. For commands whose
/// options are read by a parser that expects the value as its own word.
fn split_inline_values<'a>(spec: &'static CommandSpec, words: &[&'a str]) -> Vec<&'a str> {
    let mut out = Vec::with_capacity(words.len());
    let mut literal = false;
    for &word in words {
        literal |= word == "--";
        match word.split_once('=') {
            Some((name, value))
                if !literal
                    && name.starts_with("--")
                    && spec.flag(name).is_some_and(FlagSpec::needs_value) =>
            {
                out.extend([name, value]);
            }
            _ => out.push(word),
        }
    }
    out
}

/// Remove a finished run's heavy directories, or say why they were kept.
fn prune_or_explain(run_dir: &Path) {
    if let Err(kept) = prune_workspaces(run_dir) {
        eprintln!("swarm: --prune-workspaces skipped; {kept}");
    }
}

/// `swarm run`.
fn spawn_limit(name: &str, value: Option<&str>) -> Parsed<usize> {
    parsed(name, value, "a whole number from 0 to 64", |raw| {
        raw.parse().ok().filter(|count| *count <= 64)
    })
}

fn resolve_plan_reviewer<'a>(
    mode: Collaboration,
    explicit: Option<&'a str>,
    config: Option<&'a SwarmConfig>,
) -> Parsed<Option<&'a str>> {
    if mode != Collaboration::Adaptive {
        return if explicit.is_some() {
            Err("--plan-reviewer requires --collaboration adaptive".into())
        } else {
            Ok(None)
        };
    }
    let reviewer = explicit.or_else(|| config.and_then(|cfg| cfg.worker.plan_reviewer.as_deref()));
    if reviewer.is_some_and(|value| value.trim().is_empty() || value.contains(char::is_control)) {
        return Err("--plan-reviewer or [worker] plan_reviewer must name an executable".into());
    }
    Ok(reviewer)
}

fn collaboration_mode(value: Option<&str>) -> Parsed<Collaboration> {
    value
        .unwrap_or_default()
        .parse()
        .map_err(|err| format!("--collaboration: {err}"))
}

fn resolve_collaboration(
    explicit: Option<Collaboration>,
    config: Option<&SwarmConfig>,
) -> Parsed<Collaboration> {
    if let Some(mode) = explicit {
        return Ok(mode);
    }
    config
        .and_then(|cfg| cfg.worker.collaboration.as_deref())
        .map_or(Ok(Collaboration::Off), |value| {
            value
                .parse()
                .map_err(|err| format!("swarm.toml [worker] collaboration: {err}"))
        })
}

fn run_command(
    repo: &str,
    branch: &str,
    directory: &str,
    test_override: Option<&str>,
    rest: &[String],
    swarm_cfg: Option<SwarmConfig>,
) -> Parsed<std::io::Result<bool>> {
    let Some(split) = rest.iter().position(|arg| arg == "--") else {
        // Report a mistake in the options first: it is the more useful fix.
        parse_run_args(rest)?;
        return Err("missing '--' before the runner command".to_owned());
    };
    let (before, runner) = (&rest[..split], &rest[split + 1..]);
    let RunArgs {
        collaboration,
        plan_reviewer,
        tasks,
        mut flags,
        profile,
        union_mode,
        protect,
        protect_mode,
        test: test_flag,
        fast_test,
        publish_policy,
        max_builds,
        max_train_size,
        disk_floor_gb,
        timeout,
        test_timeout,
        jobs,
        gate_lanes,
        final_check,
        post_merge,
        max_cost_usd,
        port_base,
        port_stride,
        check_cmd,
        flake_rerun,
        flake_retry,
        max_spawn,
        memory_dir,
        gate_cache_dir,
        sync_trunk,
        gate_wrapper,
        ssi_mode,
        mutation_gate,
        mutation_budget,
        mutation_min_kill,
        mutation_timeout,
        interaction_guard,
        sandbox_mode,
        sidecars,
    } = parse_run_args(before)?;
    if runner.is_empty() {
        return Err("no runner command after '--'".to_owned());
    }

    let cfg_full_cmd = swarm_cfg.as_ref().and_then(|c| c.gate.full_cmd.as_deref());
    if let (Some(word), Some(_)) = (test_override, test_flag) {
        return Err(format!(
            "--test cannot be combined with the <test-command> word '{word}'"
        ));
    }
    let test = test_override
        .or(test_flag)
        .or(cfg_full_cmd)
        .ok_or("no test command given and swarm.toml sets no [gate] full_cmd")?;
    if test.trim().is_empty() {
        return Err(
            "<test-command> must not be empty: give a test command, or set [gate] full_cmd in swarm.toml"
                .to_owned(),
        );
    }

    let profile_name = profile.map(|profile| match profile {
        Profile::Fast => "fast",
        Profile::Safe => "safe",
        Profile::Strict => "strict",
        Profile::Proof => "proof",
    });
    let auto_main = !flags.contains(&"--no-auto-merge") && auto_merge_main_enabled(Path::new(repo));
    let auto_merge = auto_main || flags.contains(&"--auto-merge");
    let prune_ws = flags.contains(&"--prune-workspaces");
    let given_protect_mode = protect_mode;
    let explicit_union_off = union_mode == Some(UnionMode::Off);
    let explicit_ssi_off = ssi_mode == Some(SsiMode::Off);
    let explicit_mutation_off = mutation_gate == Some(MutationMode::Off);
    let explicit_interaction_off = interaction_guard == Some(InteractionGuardMode::Off);
    let (
        mut protect,
        mut union_mode,
        mut protect_mode,
        mut ssi_mode,
        mut mutation_gate,
        mut interaction_guard,
    ) = (
        protect,
        union_mode,
        protect_mode,
        ssi_mode,
        mutation_gate,
        interaction_guard,
    );
    let mode = resolve_collaboration(collaboration, swarm_cfg.as_ref())?;
    let reviewer = resolve_plan_reviewer(mode, plan_reviewer, swarm_cfg.as_ref())?;
    if mode == Collaboration::Adaptive {
        swarm_queue::assist::validate_adaptive_flags(flags.contains(&"--land"))?;
    }
    let mut default_protect = false;
    // A profile only fills in what the command line left unsaid.
    if let Some(profile) = profile {
        if mode != Collaboration::Adaptive && !flags.contains(&"--train") {
            flags.push("--land");
        }
        flags.push("--warm-workers");
        match profile {
            Profile::Fast => {
                union_mode = union_mode.or(Some(UnionMode::AppendOnly));
            }
            Profile::Safe => {
                union_mode = union_mode.or(Some(UnionMode::AppendOnly));
                if protect.is_none() {
                    protect = Some(DEFAULT_PROTECT);
                    default_protect = true;
                }
                protect_mode = protect_mode.or(Some(ProtectMode::Semantic));
                interaction_guard = interaction_guard.or(Some(InteractionGuardMode::Report));
            }
            Profile::Strict => {
                union_mode = union_mode.or(Some(UnionMode::AppendOnly));
                if protect.is_none() {
                    protect = Some(DEFAULT_PROTECT);
                    default_protect = true;
                }
                protect_mode = protect_mode.or(Some(ProtectMode::Strict));
                interaction_guard = interaction_guard.or(Some(InteractionGuardMode::Enforce));
            }
            Profile::Proof => {
                union_mode = union_mode.or(Some(UnionMode::Structural));
                if protect.is_none() {
                    protect = Some(DEFAULT_PROTECT);
                    default_protect = true;
                }
                protect_mode = protect_mode.or(Some(ProtectMode::Identity));
                ssi_mode = ssi_mode.or(Some(SsiMode::Escalate));
                mutation_gate = mutation_gate.or(Some(MutationMode::Report));
                interaction_guard = interaction_guard.or(Some(InteractionGuardMode::Enforce));
                flags.push("--eager-workers");
                flags.push("--restore-failed-edits");
            }
        }
    }
    // Only identity works without a pathspec: the other modes would be inert.
    if let Some(mode) = given_protect_mode.filter(|mode| *mode != ProtectMode::Identity) {
        if protect.is_none() {
            return Err(format!(
                "--protect-mode {mode} needs --protect <pathspec> (or --profile safe|strict|proof)"
            ));
        }
    }
    if post_merge.is_some() && !auto_merge {
        return Err(
            "--post-merge needs --auto-merge (or git config swarm.autoMergeMain true): without a merge the hook never runs"
                .to_owned(),
        );
    }
    let land = flags.contains(&"--land");
    let explicit_train = flags.contains(&"--train");

    let has_cfg = swarm_cfg.is_some();
    let cfg_ref = swarm_cfg.as_ref();
    let effective_union = union_mode
        .or_else(|| {
            cfg_ref
                .and_then(|c| c.profile.union_mode.as_deref())
                .and_then(parse_union_mode)
        })
        .unwrap_or(UnionMode::Off);
    let effective_ssi = ssi_mode
        .or_else(|| cfg_ref.and_then(|c| parse_ssi_mode(&c.profile.ssi)))
        .unwrap_or(SsiMode::Off);
    let mutation_defaults = MutationConfig::default();
    let effective_mutation = MutationConfig {
        mode: mutation_gate
            .or_else(|| cfg_ref.and_then(|c| parse_mutation_mode(&c.protect.mutation_gate)))
            .unwrap_or(MutationMode::Off),
        budget: mutation_budget
            .or_else(|| cfg_ref.map(|c| c.protect.mutation_budget))
            .unwrap_or(mutation_defaults.budget),
        min_kill_pct: mutation_min_kill
            .or_else(|| cfg_ref.map(|c| c.protect.mutation_min_kill))
            .unwrap_or(mutation_defaults.min_kill_pct),
        per_mutant_timeout: swarm_queue::mutation::resolve_mutation_timeout(
            mutation_timeout,
            cfg_ref,
            test_timeout,
            None,
        ),
    };
    let effective_interaction = interaction_guard
        .or_else(|| {
            cfg_ref.and_then(|c| parse_interaction_guard_mode(&c.protect.interaction_guard))
        })
        .unwrap_or(InteractionGuardMode::Off);
    let effective_eager_workers =
        flags.contains(&"--eager-workers") || cfg_ref.is_some_and(|c| c.profile.eager_workers);
    let effective_reuse_landed_baseline = flags.contains(&"--reuse-landed-baseline")
        || cfg_ref.is_some_and(|c| c.gate.reuse_landed_baseline);
    let effective_restore_failed_edits = flags.contains(&"--restore-failed-edits");
    let effective_protect_mode = protect_mode
        .or_else(|| cfg_ref.and_then(|c| ProtectMode::from_str(&c.protect.mode).ok()))
        .unwrap_or(ProtectMode::Lines);
    let repo_path = Path::new(repo);
    let parsed_sidecars: Vec<swarm_queue::SidecarSpec> = sidecars
        .into_iter()
        .map(|raw| swarm_queue::SidecarSpec::parse_cli(raw, repo_path))
        .collect::<Result<Vec<_>, _>>()?;
    let run_path = Path::new(directory);
    // Refuse a bad request before the run is registered or any directory made.
    if let Err(error) = swarm_queue::check_run_request(repo_path, branch, run_path) {
        return Ok(Err(error));
    }
    if auto_merge {
        let validate = || -> std::io::Result<()> {
            check_merge_destination(repo_path, branch)?;
            let check = require_independent_check(final_check, test)?;
            for (task, meta) in tasks.iter().zip(swarm_queue::dag::load_task_metas(&tasks)?) {
                if let Some(accept) = meta.accept {
                    swarm_queue::lifecycle::check_distinct_acceptance(check, task, &accept)?;
                }
            }
            Ok(())
        };
        if let Err(error) = validate() {
            return Ok(Err(error));
        }
    }
    if default_protect
        && effective_protect_mode != ProtectMode::Identity
        && !pathspec_has_tracked_files(repo_path, DEFAULT_PROTECT)
    {
        eprintln!(
            "swarm: --profile {} protects the pathspec '{DEFAULT_PROTECT}', which matches no tracked file in {repo}: no tests are protected. Pass --protect <pathspec> naming where the tests live.",
            profile_name.unwrap_or_default()
        );
    }
    let base_before = if auto_merge {
        match check_clean_worktree(repo_path) {
            Ok(sha) => sha,
            Err(err) => return Ok(Err(err)),
        }
    } else {
        String::new()
    };

    let test_timeout_val =
        test_timeout.or_else(|| cfg_ref.map(|c| Duration::from_secs(c.gate.timeout_s)));
    let effective_publish_policy = publish_policy
        .or_else(|| cfg_ref.and_then(|c| PublishPolicy::parse(&c.profile.publish_policy).ok()));
    let effective_fast_test =
        fast_test.or_else(|| cfg_ref.and_then(|c| c.gate.fast_cmd.as_deref()));
    let effective_exclusive_gate =
        flags.contains(&"--exclusive-gate") || cfg_ref.is_some_and(|c| c.calibration.exclusive);
    let effective_max_builds =
        max_builds.or_else(|| cfg_ref.map(|c| c.profile.max_concurrent_builds));
    let effective_max_train_size =
        max_train_size.or_else(|| cfg_ref.map(|c| c.profile.train_max_batch));
    let effective_disk_floor_gb = disk_floor_gb.or_else(|| cfg_ref.map(|c| c.slots.disk_floor_gb));
    let effective_use_slots = has_cfg && !flags.contains(&"--no-slots");
    let effective_use_broker = has_cfg && !flags.contains(&"--no-broker");
    let effective_use_governor = has_cfg && !flags.contains(&"--no-governor");
    let effective_preserve_tmpdir = cfg_ref.map_or(RunOptions::default().preserve_tmpdir, |c| {
        c.profile.preserve_tmpdir
    });
    let effective_jobs = jobs.or_else(|| cfg_ref.map(|c| c.profile.max_concurrent_agents));

    // Command-line assist flags override what `swarm.toml` asks for.
    let mut assist = AssistSettings::from_config(repo_path, cfg_ref);
    assist.collaboration = mode;
    assist.plan_reviewer = reviewer.map(str::to_owned);
    if mode == Collaboration::Adaptive
        && cfg_ref.is_none_or(|cfg| !cfg.worker.max_spawn_explicit && cfg.worker.max_spawn == 0)
    {
        assist.max_spawn = 2;
    }
    if let Some(cmd) = check_cmd {
        assist.check_cmd = Some(cmd.to_owned());
    }
    if let Some(cmd) = flake_rerun {
        assist.flake_rerun_cmd = Some(cmd.to_owned());
    }
    if let Some(retries) = flake_retry {
        assist.flake_retries = retries;
    }
    if let Some(count) = max_spawn {
        assist.max_spawn = count;
    }
    assist.no_accept_preflight = flags.contains(&"--no-accept-preflight");
    if let Some(dir) = memory_dir {
        assist.memory_dir = Some(PathBuf::from(dir));
    } else if flags.contains(&"--memory") {
        assist.memory_dir = Some(default_memory_dir(repo_path, cfg_ref));
    }
    if flags.contains(&"--no-memory") {
        assist.memory_dir = None;
    }

    // Ensure explicit CLI `=off` overrides are not re-enabled by `swarm.toml`.
    let mut run_swarm_cfg = swarm_cfg.clone();
    if let Some(cfg) = run_swarm_cfg.as_mut() {
        if explicit_union_off {
            cfg.profile.union_mode = Some("off".to_owned());
        }
        if explicit_ssi_off {
            cfg.profile.ssi = "off".to_owned();
        }
        if explicit_mutation_off {
            cfg.protect.mutation_gate = "off".to_owned();
        }
        if explicit_interaction_off {
            cfg.protect.interaction_guard = "off".to_owned();
        }
    }

    let mut options = RunOptions {
        repo: repo_path,
        branch,
        directory: run_path,
        test,
        tasks: &tasks,
        runner,
        union: effective_union == UnionMode::All,
        union_mode: effective_union,
        repair: flags.contains(&"--repair"),
        protect,
        land,
        timeout,
        test_timeout: test_timeout_val,
        jobs: effective_jobs,
        cold_gate: flags.contains(&"--cold-gate"),
        warm_workers: flags.contains(&"--warm-workers"),
        eager_workers: effective_eager_workers,
        gate_lanes: gate_lanes
            .or_else(|| cfg_ref.map(|c| c.profile.gate_lanes.max(1)))
            .unwrap_or(1),
        protect_mode: effective_protect_mode,
        max_cost_usd,
        affected_tests: flags.contains(&"--affected-tests"),
        port_base,
        port_stride: port_stride.unwrap_or(100),
        gate_cache: flags.contains(&"--gate-cache") || has_cfg,
        reuse_landed_baseline: effective_reuse_landed_baseline,
        gate_cache_dir: gate_cache_dir.map(Path::new),
        sync_trunk,
        fast_test: effective_fast_test,
        publish_policy: effective_publish_policy,
        exclusive_gate: effective_exclusive_gate,
        max_builds: effective_max_builds,
        max_train_size: effective_max_train_size,
        disk_floor_gb: effective_disk_floor_gb,
        use_slots: effective_use_slots,
        use_broker: effective_use_broker,
        use_governor: effective_use_governor,
        train: explicit_train,
        preserve_tmpdir: effective_preserve_tmpdir,
        swarm_config: run_swarm_cfg,
        gate_wrapper,
        assist: assist.options(),
        ssi_mode: effective_ssi,
        mutation: effective_mutation,
        interaction_guard: effective_interaction,
        sandbox_mode,
        sidecars: parsed_sidecars,
        restore_failed_edits: effective_restore_failed_edits,
    };
    options.train = options.effective_train_mode();
    let mut saved = options.saved_flags();
    saved.profile = profile_name.map(str::to_owned);
    if !auto_merge && final_check.is_none() && tasks.len() > 1 {
        eprintln!("swarm: no separate outcome check configured. Use --final-check to test a shared goal on the combined commit.");
    }
    // `swarm mcp` only acts on runs it knows: let it find this one. Unit tests
    // call this function in-process, where `SWARM_HOME` cannot be set safely:
    // they must not register in the developer's real `~/.swarm`.
    if cfg!(test) {
    } else if let Err(error) = swarm_queue::run_registry::register(
        options.directory,
        // Absolute, so the run can be found again from any directory.
        &options
            .repo
            .canonicalize()
            .unwrap_or_else(|_| options.repo.to_path_buf()),
        options.branch,
    ) {
        eprintln!("swarm: could not record this run for `swarm mcp`: {error}");
    }
    let run_res = swarm_queue::run_with_options(options);
    Ok(match run_res {
        Ok(all_green) => {
            if auto_main {
                if let Err(err) = remember_main_merge(run_path, final_check) {
                    return Ok(Err(err));
                }
            }
            if let Err(err) = save_run_flags(run_path, &saved) {
                eprintln!("swarm: could not save run flags for resume: {err}");
            }
            // A resume does not repeat this flag; it uses the record to say so.
            if flags.contains(&"--auto-merge") {
                let _ = save_manifest_extra(run_path, AUTO_MERGE_REQUESTED, "true");
            }
            let mut final_ok = Ok(all_green);
            if auto_merge && all_green {
                let ctx = RunContext::isolated(true);
                final_ok = Ok(report_merge(auto_merge_branch(
                    repo_path,
                    branch,
                    &base_before,
                    final_check,
                    post_merge,
                    run_path,
                    test_timeout_val,
                    &ctx,
                )));
            } else if final_check.is_some() || all_green {
                final_ok = branch_final_check(run_path, final_check, all_green, test_timeout_val);
            }
            if auto_merge && !all_green {
                eprintln!(
                    "swarm: skipping --auto-merge because not all tasks landed; inspect branch {branch} or run `swarm resume {}`",
                    run_path.display()
                );
            }
            if prune_ws {
                prune_or_explain(run_path);
            }
            final_ok
        }
        Err(e) => Err(e),
    })
}

/// Manifest extra saved when a run was started with `--auto-merge`.
const AUTO_MERGE_REQUESTED: &str = "auto_merge_requested";

/// What `swarm resume` uses for a run recorded before flags were saved.
fn legacy_resume_flags() -> SavedRunFlags {
    SavedRunFlags {
        union_mode: "append-only".to_owned(),
        land: true,
        warm_workers: true,
        gate_lanes: 1,
        protect_mode: "lines".to_owned(),
        timeout_s: Some(360),
        test_timeout_s: Some(240),
        ..SavedRunFlags::default()
    }
}

/// What to tell the user about a run whose tasks are all verified but whose
/// publication ended in a conflict, so the work never reached its branch.
fn conflict_notice(run_dir: &Path, repo: &Path, branch: &str, p: &RunPublication) -> String {
    let mut notice = format!(
        "every task in {} was verified, but the run is not complete: publishing to {branch} failed ({}).",
        run_dir.display(),
        if p.reason.is_empty() {
            "publication conflict"
        } else {
            &p.reason
        }
    );
    if p.ref_name.is_empty() {
        notice.push_str(&format!(
            "\nswarm: the verified work was not published. Its commit is recorded as verified_tip in {}.",
            run_dir.join("results.tsv").display()
        ));
    } else {
        let repo = swarm_queue::assist::sh_quote(&repo.to_string_lossy());
        notice.push_str(&format!(
            "\nswarm: the verified work is kept at {reference} ({tip}). Bring it onto {branch} yourself (for example `git -C {repo} switch -c recover {reference}`, then rebase or merge), and delete the ref when it has landed.",
            reference = p.ref_name,
            tip = p.tip,
        ));
    }
    notice
}

fn conflicted_publication(run_dir: &Path) -> Option<RunPublication> {
    load_run_disposition(run_dir)
        .ok()
        .and_then(|run| run.publication)
        .filter(|publication| publication.status == "conflict")
}

/// The manifest of `retry` when it is the resume of `parent` on `branch`.
fn resume_of(parent: &Path, retry: &Path, repo: &Path, branch: &str) -> Option<RunManifest> {
    let source = load_manifest_extra(retry, "resumed_from")?;
    if Path::new(&source) != parent.canonicalize().ok()? {
        return None;
    }
    let manifest = load_run_manifest(retry).ok()?;
    (manifest.branch == branch && manifest.repo == repo.canonicalize().ok()?).then_some(manifest)
}

fn existing_resume_hint(parent: &Path, retry: &Path, repo: &Path, branch: &str) -> Option<String> {
    let mut manifest = resume_of(parent, retry, repo, branch)?;
    // A resume may itself have been resumed: report on the last one, which
    // is where unfinished work continues or the finished work is.
    let (mut last, mut last_branch) = (retry.to_path_buf(), branch.to_owned());
    loop {
        let next = PathBuf::from(format!("{}-resume", last.display()));
        let next_branch = format!("{last_branch}-resume");
        let Some(found) = resume_of(&last, &next, repo, &next_branch) else {
            break;
        };
        (last, last_branch, manifest) = (next, next_branch, found);
    }
    let dir = swarm_queue::assist::sh_quote(&last.to_string_lossy());
    let tasks = swarm_queue::lifecycle::check_resume_compatibility(&last)
        .map_err(|e| e.to_string())
        .and_then(|()| {
            load_resume_tasks(&last, &manifest).map_err(|_| {
                format!(
                    "Could not determine task status. Inspect {}/results.tsv.",
                    last.display()
                )
            })
        });
    let next = match tasks {
        Ok(tasks) if tasks.is_empty() => format!(
            "Its manifest lists no tasks. Inspect {}/run-manifest.tsv.",
            last.display()
        ),
        Ok(tasks) if tasks.has_pending() => {
            format!("Tasks are still pending. To retry them, run `swarm resume {dir}`.")
        }
        Ok(_) if conflicted_publication(&last).is_some() => format!(
            "Its tasks were verified but publication conflicted. Run `swarm resume {dir}` to see where the work is kept."
        ),
        Ok(_) => format!("All tasks are complete. Review the results with `swarm viz {dir}`."),
        Err(reason) => reason,
    };
    Some(if last == retry {
        format!(
            "This run was already resumed in {} ({branch}). {next}",
            retry.display()
        )
    } else {
        format!(
            "This run was already resumed in {} ({branch}), and that retry was resumed again; the latest is {} ({last_branch}). {next}",
            retry.display(),
            last.display()
        )
    })
}

/// Refuse to resume a run directory another swarm process is using, and hold
/// the directory for the length of this resume.
fn lock_for_resume(run_dir: &Path) -> std::io::Result<Option<FlockGuard>> {
    if !run_dir.is_dir() {
        // Reading the manifest reports a missing directory better than a lock can.
        return Ok(None);
    }
    for phase in [".activity-queue", ".activity-merge"] {
        if slot_is_locked(&run_dir.join(phase)) {
            return Err(std::io::Error::other(format!(
                "the run in {} is still active: another swarm process holds its lock. Wait for it to finish, or stop it, before resuming",
                run_dir.display()
            )));
        }
    }
    let lock_dir = run_dir.join(".activity-resume");
    std::fs::create_dir_all(&lock_dir)?;
    match try_lock_slot(&lock_dir)? {
        Some(guard) => Ok(Some(guard)),
        None => Err(std::io::Error::other(format!(
            "another `swarm resume` of {} is already running",
            run_dir.display()
        ))),
    }
}

fn exit_code(ok: bool) -> ExitCode {
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// `swarm resume <run-dir> [options]`.
fn resume_command(run_dir: &str, rest: &[&str]) -> Parsed<std::io::Result<ExitCode>> {
    let spec = spec_of("resume");
    let run_path = Path::new(run_dir.trim_end_matches('/'));
    let (rest, runner) = match rest.iter().position(|word| *word == "--") {
        Some(at) => (&rest[..at], Some(&rest[at + 1..])),
        None => (rest, None),
    };
    if runner.is_some_and(<[&str]>::is_empty) {
        return Err("no runner command after '--'".to_owned());
    }
    let runner: Option<Vec<String>> =
        runner.map(|words| words.iter().map(|word| (*word).to_owned()).collect());
    let mut auto_merge = None;
    let mut prune_ws = false;
    let mut final_check: Option<&str> = None;
    let mut post_merge: Option<&str> = None;
    let mut words = rest.iter().copied();
    while let Some(arg) = next_arg(spec, &mut words) {
        match arg? {
            Arg::Positional(word) => return Err(unexpected(word)),
            Arg::Flag(name @ ("--auto-merge" | "--no-auto-merge"), _) => {
                let merge = name == "--auto-merge";
                if auto_merge
                    .replace(merge)
                    .is_some_and(|earlier| earlier != merge)
                {
                    return Err("--auto-merge cannot be combined with --no-auto-merge".to_owned());
                }
            }
            Arg::Flag("--prune-workspaces", _) => prune_ws = true,
            Arg::Flag(name @ "--final-check", value) => {
                once(&mut final_check, name, text(name, value)?)?;
            }
            Arg::Flag(name @ "--post-merge", value) => {
                once(&mut post_merge, name, text(name, value)?)?;
            }
            Arg::Flag(name, _) => return Err(unhandled(name)),
        }
    }
    if swarm_queue::goal_session::session_root(run_path).is_some() {
        if auto_merge == Some(true)
            || prune_ws
            || final_check.is_some()
            || post_merge.is_some()
            || runner.is_some()
        {
            return Err(
                "goal sessions cannot override pinned checks, the runner, prune workspaces or merge"
                    .to_owned(),
            );
        }
        return Ok(swarm_queue::goal_session::resume(run_path).map(exit_code));
    }
    if load_manifest_extra(run_path, "goal_session").is_some() {
        return Err("resume this goal with its original SWARM_HOME and goal ID".to_owned());
    }
    Ok(resume_run(
        run_path,
        auto_merge,
        prune_ws,
        final_check,
        post_merge,
        runner,
    ))
}

fn resume_run(
    run_path: &Path,
    auto_merge: Option<bool>,
    prune_ws: bool,
    given_final_check: Option<&str>,
    post_merge: Option<&str>,
    runner: Option<Vec<String>>,
) -> std::io::Result<ExitCode> {
    let mut final_check = given_final_check;
    let asked_auto_merge = auto_merge;
    // Before the lock, which would create a directory inside a path that is
    // not a run: the error says whether the directory is missing, is not a
    // run, or holds a run that stopped before it had anything to resume.
    if !run_path.join("run-manifest.tsv").is_file() {
        load_run_manifest(run_path)?;
    }
    // Held until this function returns: a second resume, or a resume beside
    // the run that is still writing these records, would duplicate work.
    let _resume_lock = lock_for_resume(run_path)?;
    let saved = swarm_queue::lifecycle::load_resume_flags(run_path)?;
    let mut manifest = load_run_manifest(run_path)?;
    // The saved runner may be the reason the tasks did not land.
    if let Some(runner) = runner {
        manifest.runner = runner;
    }
    let manifest = manifest;
    let tasks = load_resume_tasks(run_path, &manifest)?;
    if tasks.is_empty() {
        return Err(no_tasks_error(run_path));
    }
    if !tasks.has_pending() {
        let publication = load_run_disposition(run_path)?.publication;
        if let Some(publication) = publication
            .as_ref()
            .filter(|p| p.status == "review_required")
        {
            eprintln!(
                "swarm: {}. See contract_review entries in {}.",
                publication.reason,
                run_path.join("results.tsv").display()
            );
            return Ok(ExitCode::FAILURE);
        }
        // Verified is not the same as delivered.
        if let Some(publication) = conflicted_publication(run_path) {
            eprintln!(
                "swarm: {}",
                conflict_notice(run_path, &manifest.repo, &manifest.branch, &publication)
            );
            return Ok(ExitCode::FAILURE);
        }
        if let Some(check) = final_check {
            let timeout = saved
                .and_then(|f| f.test_timeout_s)
                .map(Duration::from_secs);
            return branch_final_check(run_path, Some(check), true, timeout).map(exit_code);
        }
        if load_manifest_extra(run_path, "branch_final_check").is_some_and(|s| s != "passed") {
            eprintln!("swarm: no pending tasks. The final check did not pass. Review branch-final-check.log and regroup before starting new work.");
            return Ok(ExitCode::FAILURE);
        }
        println!("All tasks in {} are complete.", run_path.display());
        if let Some(publication) = publication {
            match publication.status.as_str() {
                "staged" => {
                    println!("Verified work is staged at {}.", publication.ref_name)
                }
                "noop" => println!(
                    "The run kept {} at {}.",
                    publication.ref_name, publication.tip
                ),
                _ => {}
            }
        }
        return Ok(ExitCode::SUCCESS);
    }

    let resume_dir = PathBuf::from(format!("{}-resume", run_path.display()));
    let resume_branch = format!("{}-resume", manifest.branch);
    if let Some(hint) = existing_resume_hint(run_path, &resume_dir, &manifest.repo, &resume_branch)
    {
        eprintln!("swarm: {hint}");
        return Ok(ExitCode::FAILURE);
    }
    let prior = load_manifest_extra(run_path, "auto_merge_main");
    let auto_main =
        auto_merge != Some(false) && prior.is_some() && auto_merge_main_enabled(&manifest.repo);
    let auto_merge = auto_main || auto_merge == Some(true);
    // Checked before any worker starts: the hook only ever runs after a merge.
    if post_merge.is_some() && !auto_merge {
        return Err(std::io::Error::other(
            "--post-merge needs --auto-merge (or a run that merges through git config swarm.autoMergeMain true): without a merge the hook never runs",
        ));
    }
    let saved_check;
    if final_check.is_none() {
        saved_check = saved_final_check(run_path, auto_merge)?;
        final_check = saved_check.as_deref();
    }
    if auto_merge {
        check_clean_worktree(&manifest.repo)?;
        check_merge_destination(&manifest.repo, &resume_branch)?;
        require_independent_check(final_check, &manifest.test)?;
    }
    let mut saved = saved.unwrap_or_else(legacy_resume_flags);
    let removed = removed_run_flags(run_path);
    if !removed.is_empty() {
        eprintln!(
            "swarm resume: this run was started with {}, which swarm no longer has; continuing without",
            removed.join(", ")
        );
    }
    let union_mode = parse_union_mode(&saved.union_mode).unwrap_or(UnionMode::Off);
    let ssi_mode = parse_ssi_mode(&saved.ssi_mode).unwrap_or(SsiMode::Off);
    let mutation_defaults = MutationConfig::default();
    let test_timeout = saved.test_timeout_s.map(Duration::from_secs);
    let resume_cfg = SwarmConfig::load_for_repo(&manifest.repo).ok().flatten();
    let mutation = MutationConfig {
        mode: parse_mutation_mode(&saved.mutation_mode).unwrap_or(MutationMode::Off),
        budget: saved
            .mutation_budget
            .unwrap_or(mutation_defaults.budget)
            .max(1),
        min_kill_pct: saved
            .mutation_min_kill
            .unwrap_or(mutation_defaults.min_kill_pct)
            .min(100),
        per_mutant_timeout: swarm_queue::mutation::resolve_mutation_timeout(
            saved.mutation_timeout_s,
            resume_cfg.as_ref(),
            test_timeout,
            None,
        ),
    };
    let resume_assist = saved
        .assist
        .get_or_insert_with(|| AssistSettings::from_config(&manifest.repo, resume_cfg.as_ref()));
    let mut resume_swarm_cfg = resume_cfg.clone();
    if let Some(cfg) = resume_swarm_cfg.as_mut() {
        if saved.union_mode == "off" {
            cfg.profile.union_mode = Some("off".to_owned());
        }
        if saved.ssi_mode == "off" {
            cfg.profile.ssi = "off".to_owned();
        }
        if saved.mutation_mode == "off" {
            cfg.protect.mutation_gate = "off".to_owned();
        }
        if saved.interaction_guard == "off" {
            cfg.protect.interaction_guard = "off".to_owned();
        }
    }
    for (dir, branch) in [
        (run_path, manifest.branch.as_str()),
        (resume_dir.as_path(), resume_branch.as_str()),
    ] {
        if let Err(error) = swarm_queue::run_registry::register(dir, &manifest.repo, branch) {
            eprintln!("swarm: could not record this run for `swarm mcp`: {error}");
        }
    }
    let res = swarm_queue::resume_with_options(
        RunOptions {
            repo: &manifest.repo,
            branch: &resume_branch,
            directory: &resume_dir,
            test: &manifest.test,
            tasks: &manifest.tasks,
            runner: &manifest.runner,
            union: union_mode == UnionMode::All,
            union_mode,
            repair: saved.repair,
            protect: saved.protect.as_deref(),
            land: saved.land,
            timeout: saved.timeout_s.map(Duration::from_secs),
            test_timeout,
            jobs: saved.jobs,
            cold_gate: saved.cold_gate,
            warm_workers: saved.warm_workers,
            eager_workers: saved.eager_workers,
            gate_lanes: saved.gate_lanes.max(1),
            protect_mode: ProtectMode::from_str(&saved.protect_mode).unwrap_or(ProtectMode::Lines),
            max_cost_usd: saved.max_cost_usd,
            affected_tests: saved.affected_tests,
            port_base: saved.port_base,
            port_stride: saved.port_stride.unwrap_or(100),
            gate_cache: saved.gate_cache,
            reuse_landed_baseline: saved.reuse_landed_baseline,
            gate_cache_dir: saved.gate_cache_dir.as_deref().map(Path::new),
            sync_trunk: saved.sync_trunk.as_deref(),
            fast_test: saved.fast_test.as_deref(),
            publish_policy: saved
                .publish_policy
                .as_deref()
                .and_then(|p| PublishPolicy::parse(p).ok()),
            exclusive_gate: saved.exclusive_gate,
            max_builds: saved.max_builds,
            max_train_size: saved.max_train_size,
            disk_floor_gb: saved.disk_floor_gb,
            use_slots: saved.use_slots,
            use_broker: saved.use_broker,
            use_governor: saved.use_governor,
            train: saved.train,
            preserve_tmpdir: saved
                .preserve_tmpdir
                .unwrap_or_else(|| RunOptions::default().preserve_tmpdir),
            swarm_config: resume_swarm_cfg,
            gate_wrapper: saved.gate_wrapper.as_deref(),
            assist: resume_assist.options(),
            ssi_mode,
            mutation,
            interaction_guard: parse_interaction_guard_mode(&saved.interaction_guard)
                .unwrap_or(InteractionGuardMode::Off),
            sandbox_mode: (!saved.sandbox_mode.is_empty())
                .then(|| parse_sandbox_mode(&saved.sandbox_mode))
                .flatten(),
            sidecars: saved
                .sidecars
                .iter()
                .filter_map(|raw| swarm_queue::SidecarSpec::parse_cli(raw, &manifest.repo).ok())
                .collect(),
            restore_failed_edits: saved.restore_failed_edits,
        },
        run_path,
        &manifest,
        &tasks,
    );
    if res.is_ok() {
        if auto_main {
            remember_main_merge(&resume_dir, final_check)?;
        }
        // Keep the original profile and the mode recovered by the queue.
        if let Some((source, target)) = load_run_flags(&resume_dir)
            .and_then(|flags| flags.assist)
            .zip(saved.assist.as_mut())
        {
            target.collaboration = source.collaboration;
        }
        if let Err(err) = save_run_flags(&resume_dir, &saved) {
            eprintln!("swarm: could not save run flags for resume: {err}");
        }
    }
    // The first run's `--auto-merge` is not repeated: a resume merges only
    // when asked. Say so, and how to merge, instead of leaving it unmerged
    // without a word.
    let merge_dropped = asked_auto_merge.is_none()
        && !auto_merge
        && load_manifest_extra(run_path, AUTO_MERGE_REQUESTED).is_some();
    if (merge_dropped || asked_auto_merge == Some(true)) && res.is_ok() {
        let _ = save_manifest_extra(&resume_dir, AUTO_MERGE_REQUESTED, "true");
    }
    let mut final_res = res;
    if let Ok(complete) = final_res {
        if auto_merge && complete {
            let ctx = RunContext::isolated(true);
            final_res = Ok(report_merge(auto_merge_branch(
                &manifest.repo,
                &resume_branch,
                &manifest.base,
                final_check,
                post_merge,
                &resume_dir,
                test_timeout,
                &ctx,
            )));
        } else if final_check.is_some() || complete {
            final_res = branch_final_check(&resume_dir, final_check, complete, test_timeout);
        }
        if prune_ws && complete {
            prune_or_explain(&resume_dir);
        }
        if merge_dropped {
            let quote = |text: &str| swarm_queue::assist::sh_quote(text);
            if complete && matches!(final_res, Ok(true)) {
                eprintln!(
                    "swarm: the original run was started with --auto-merge, but a resume does not merge unless asked: {resume_branch} was not merged. To merge it, run `swarm merge {} {} --run {}`.",
                    quote(&manifest.repo.to_string_lossy()),
                    quote(&resume_branch),
                    quote(&resume_dir.to_string_lossy())
                );
            } else {
                eprintln!(
                    "swarm: the original run was started with --auto-merge, but a resume does not merge unless asked, and this one did not finish cleanly: nothing was merged. Pass --auto-merge to the next `swarm resume` to merge once every task has landed."
                );
            }
        }
    }
    final_res.map(exit_code)
}

/// The most recent run recorded in `$SWARM_HOME/runs.tsv` for `repo`, which
/// may be given as any path to the repository's top directory.
fn latest_run_for(repo: &Path) -> Option<PathBuf> {
    // Unit tests run in-process, where `SWARM_HOME` cannot be set safely.
    if cfg!(test) {
        return None;
    }
    let wanted = repo.canonicalize().ok()?;
    swarm_queue::run_registry::registered()
        .into_iter()
        .find(|run| {
            let recorded = Path::new(&run.repo);
            // Older lines hold the repository as it was typed, possibly
            // relative to a directory that is not known here: the run's own
            // manifest has the resolved path.
            (recorded.is_absolute() && recorded.canonicalize().is_ok_and(|path| path == wanted))
                || load_run_manifest(&run.run_dir).is_ok_and(|manifest| manifest.repo == wanted)
        })
        .map(|run| run.run_dir)
}

/// `swarm merge <repo> <branch>`: the merge `--auto-merge` and MCP
/// `swarm_merge` make, for a branch a finished run left for review.
fn merge_command(
    repo: &Path,
    branch: &str,
    run_dir: Option<&Path>,
    final_check: Option<&str>,
    post_merge: Option<&str>,
) -> std::io::Result<ExitCode> {
    let other = |message: String| std::io::Error::other(message);
    swarm_queue::run::check_repository_has_commit(repo)?;
    let short = branch.strip_prefix("refs/heads/").unwrap_or(branch);
    let git = |args: &[&str]| -> Option<String> {
        let out = swarm_queue::process::git_command(repo)
            .args(args)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let Some(target) = git(&["symbolic-ref", "--quiet", "--short", "HEAD"]) else {
        return Err(other(format!(
            "the checkout in {} is not on a branch (detached HEAD); switch to the branch that should receive {short}",
            repo.display()
        )));
    };
    if target == short {
        return Err(other(format!(
            "cannot merge {short} into itself: it is the branch checked out in {}. Switch to the branch that should receive the work",
            repo.display()
        )));
    }
    let branch_ref = format!("refs/heads/{short}");
    if git(&["show-ref", "--verify", "--quiet", &branch_ref]).is_none() {
        return Err(other(format!(
            "branch '{short}' does not exist in {}: it may already be merged (a merge deletes the run branch), or its run has not published yet",
            repo.display()
        )));
    }
    let (base, timeout) = match run_dir {
        Some(dir) => {
            let manifest = swarm_queue::lifecycle::manual_merge_run(repo, short, dir)?;
            if let Ok(tasks) = load_resume_tasks(dir, &manifest) {
                if tasks.has_pending() {
                    let hint = match swarm_queue::lifecycle::check_resume_compatibility(dir) {
                        Ok(()) => format!(
                            "`swarm resume {}` retries the rest.",
                            swarm_queue::assist::sh_quote(&dir.to_string_lossy())
                        ),
                        Err(error) => error.to_string(),
                    };
                    eprintln!(
                        "swarm merge: warning: not every task of the run in {} landed. Merging the work that did. {hint}",
                        dir.display()
                    );
                }
            }
            let timeout = load_run_flags(dir)
                .and_then(|flags| flags.test_timeout_s)
                .map(Duration::from_secs);
            (manifest.base, timeout)
        }
        None => {
            // With no run there is no test command to rerun on a combined
            // commit, so only a fast-forward or an explicit check will do.
            let ahead = git(&["merge-base", "--is-ancestor", "HEAD", &branch_ref]).is_some();
            if !ahead && final_check.is_none() {
                return Err(other(format!(
                    "{target} has commits that {short} does not, so the two must be combined and checked: pass --run <dir> (the run that published {short}) to rerun its tests on the result, or --final-check <cmd>"
                )));
            }
            (String::new(), None)
        }
    };
    // A merge with no run keeps its lock and logs in a directory of its own.
    let scratch = run_dir.is_none().then(|| {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        std::env::temp_dir().join(format!("swarm-merge-{}-{stamp}", std::process::id()))
    });
    if let Some(dir) = &scratch {
        std::fs::create_dir(dir).map_err(|error| {
            std::io::Error::new(
                error.kind(),
                format!("cannot create {}: {error}", dir.display()),
            )
        })?;
    }
    let record_dir = run_dir.or(scratch.as_deref()).unwrap_or(repo);
    let ctx = RunContext::isolated(true);
    let merged = swarm_queue::lifecycle::manual_merge_branch(
        repo,
        short,
        &base,
        final_check,
        post_merge,
        record_dir,
        timeout,
        &ctx,
    );
    if let Some(dir) = &scratch {
        // Kept only when it holds a log the error points at.
        let has_log = std::fs::read_dir(dir).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|entry| entry.path().extension().is_some_and(|ext| ext == "log"))
        });
        if merged.is_ok() || !has_log {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
    let outcome = merged?;
    let repo_text = swarm_queue::assist::sh_quote(&repo.to_string_lossy());
    if outcome.rollback_ref.is_empty() {
        println!(
            "{} already contains {short} ({}); nothing was merged.",
            outcome.target_branch, outcome.merged_tip
        );
    } else {
        println!(
            "# merged\t{}\t{}\trollback={}\tff={}",
            outcome.target_branch, outcome.merged_tip, outcome.rollback_ref, outcome.fast_forwarded
        );
        println!(
            "Merged {short} into {} ({}). To undo it, run `swarm rollback {repo_text} {}`.",
            outcome.target_branch,
            &outcome.merged_tip[..outcome.merged_tip.len().min(10)],
            outcome.rollback_ref
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// The leading arguments a command cannot do without, and what follows them.
/// The error names the first one that is missing.
fn required<'r, 'a, const N: usize>(
    rest: &'r [&'a str],
    names: [&str; N],
) -> Parsed<([&'a str; N], &'r [&'a str])> {
    for (index, name) in names.iter().enumerate() {
        match rest.get(index) {
            None => return Err(format!("missing {name}")),
            Some(word) if word.len() > 1 && word.starts_with('-') => {
                return Err(format!("missing {name} (got option '{word}')"));
            }
            Some(_) => {}
        }
    }
    Ok((std::array::from_fn(|index| rest[index]), &rest[N..]))
}

/// Run one command. `Err` is a mistake in the command line; the inner result
/// is what the command itself reported.
fn split_command_words(input: &str) -> Parsed<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut chars = input.chars().peekable();
    let mut quote: Option<char> = None;
    let mut in_word = false;
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => {
                if let Some(next) = chars.next() {
                    current.push(next);
                } else {
                    return Err("unterminated escape in --repair-runner".into());
                }
            }
            (Some(_), c) => current.push(c),
            (None, '\'' | '"') => {
                quote = Some(ch);
                in_word = true;
            }
            (None, '\\') => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    in_word = true;
                } else {
                    return Err("unterminated escape in --repair-runner".into());
                }
            }
            (None, c) if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            (None, c) => {
                current.push(c);
                in_word = true;
            }
        }
    }
    if quote.is_some() {
        return Err("unterminated quote in --repair-runner".into());
    }
    if in_word {
        words.push(current);
    }
    if words.is_empty() {
        return Err("--repair-runner must not be empty".into());
    }
    Ok(words)
}

fn dispatch(command: &str, rest: &[&str], args: &[String]) -> Parsed<std::io::Result<ExitCode>> {
    let spec = spec_of(command);
    Ok(match command {
        "autopilot" => {
            let ([repo], options) = required(rest, ["<repo>"])?;
            let mut words = options.iter().copied();
            let mut options = Vec::new();
            while let Some(arg) = next_arg(spec, &mut words) {
                match arg? {
                    Arg::Flag(name, value) => {
                        options.push(name);
                        options.extend(value);
                    }
                    Arg::Positional(word) => return Err(unexpected(word)),
                }
            }
            autopilot::command(repo, &options)?.map(exit_code)
        }
        "inspect" | "next" | "feedback" => {
            let ([repo], options) = required(rest, ["<repo>"])?;
            known_options(spec, options)?;
            let latest: String;
            let mut options = split_inline_values(spec, options);
            let selects = [
                "--run",
                "--observation",
                "--autopilot",
                "--policy",
                "--history",
            ];
            if !options.iter().any(|word| selects.contains(word)) {
                if let Some(run) = latest_run_for(Path::new(repo)) {
                    eprintln!(
                        "swarm {command}: no --run given; using the most recent run recorded for this repository, {} (pass --run <dir> to choose another)",
                        run.display()
                    );
                    latest = run.to_string_lossy().into_owned();
                    options.extend(["--run", latest.as_str()]);
                }
            }
            review::command(command, repo, &options)?.map(exit_code)
        }
        "run" => {
            let ([repo, branch, directory], tail) =
                required(rest, ["<repo>", "<branch>", "<run-dir>"])?;
            let Some(first) = tail.first() else {
                return Err("missing <test-command> and <task-file>".to_owned());
            };
            let swarm_cfg = match SwarmConfig::load_for_repo(Path::new(repo)) {
                Ok(cfg) => cfg,
                Err(error) => return Ok(Err(error)),
            };
            // A blank [gate] full_cmd still counts as set: it is then rejected
            // below, rather than the next word being taken as the test command.
            let cfg_full = swarm_cfg.as_ref().and_then(|c| c.gate.full_cmd.as_deref());
            let test_flag = tail
                .iter()
                .take_while(|word| **word != "--")
                .any(|word| *word == "--test" || word.starts_with("--test="));
            // Without --test the first word is the test command unless it is
            // an option or, with [gate] full_cmd set, a task file (see
            // `plain_file`); a script path or a word equal to the configured
            // command is the test command.
            let task_shaped = plain_file(first) && cfg_full != Some(*first);
            // With --test, a first word that is neither an option nor a task
            // file is a second test command.
            if test_flag && !first.starts_with('-') && !task_shaped {
                return Err(format!(
                    "--test cannot be combined with the <test-command> word '{first}' ('{first}' is not an existing task file, so it was read as the test command)"
                ));
            }
            let test_omitted =
                test_flag || first.starts_with('-') || (cfg_full.is_some() && task_shaped);
            if !test_omitted && task_shaped {
                return Err(format!(
                    "missing <test-command>: '{first}' looks like a task file (a file that is not executable, is named .md, .markdown or .txt, or starts with '---'). Give the test command before the task files or as --test <cmd>, or set [gate] full_cmd in swarm.toml"
                ));
            }
            let (test_override, rest_slice) = if test_omitted {
                (None, &args[4..])
            } else {
                (Some(*first), &args[5..])
            };
            run_command(
                repo,
                branch,
                directory,
                test_override,
                rest_slice,
                swarm_cfg,
            )?
            .map(exit_code)
        }
        "init" => init_cmd(rest)?.map(exit_code),
        "calibrate" => {
            let ([repo, full_cmd], options) = required(rest, ["<repo>", "<full-cmd>"])?;
            calibrate_cmd(repo, full_cmd, options)?.map(exit_code)
        }
        "slots" => {
            let ([action], options) = required(rest, ["<status|prune|reset>"])?;
            slots_cmd(action, options)?.map(exit_code)
        }
        #[cfg(unix)]
        "broker" => broker_cmd(rest)?.map(exit_code),
        #[cfg(unix)]
        "heavy" => heavy_cmd(&args[1..])?,
        #[cfg(not(unix))]
        "broker" | "heavy" => Err(std::io::Error::other(
            "the build broker is only available on Unix",
        )),
        "land-staged" => {
            let ([repo], options) = required(rest, ["<repo>"])?;
            land_staged_cmd(repo, options)?.map(exit_code)
        }
        "fix" => {
            let end = rest.iter().position(|s| *s == "--").unwrap_or(rest.len());
            let runner = rest.get(end + 1..).unwrap_or_default();
            let mut words = rest[..end].iter().copied();
            let (mut mode, mut input, mut repo) = (None, None, None);
            let (mut execute, mut json) = (false, false);
            let (mut test, mut jobs, mut rounds, mut budget, mut repair_runner_raw) =
                (None, None, None, None, None);
            while let Some(arg) = next_arg(spec, &mut words) {
                match arg? {
                    Arg::Positional(word) => once(&mut repo, "<repo>", Path::new(word))?,
                    Arg::Flag(flag @ ("--audit" | "--replay" | "--repair" | "--issues"), value) => {
                        if mode.is_some() {
                            return Err(format!(
                                "choose only one of --audit, --replay, --repair, or --issues (saw {flag})"
                            ));
                        }
                        mode = Some(flag);
                        input = Some(text(flag, value)?);
                    }
                    Arg::Flag("--execute", _) => once_switch(&mut execute, "--execute")?,
                    Arg::Flag("--json", _) => once_switch(&mut json, "--json")?,
                    Arg::Flag("--repair-runner", value) => {
                        let cmd = text("--repair-runner", value)?;
                        if cmd.contains(['\r', '\n']) {
                            return Err("--repair-runner requires a single-line command".into());
                        }
                        once(&mut repair_runner_raw, "--repair-runner", cmd)?;
                    }
                    Arg::Flag("--test", value) => {
                        let cmd = text("--test", value)?;
                        if cmd.contains(['\r', '\n']) {
                            return Err("--test requires a single-line command".into());
                        }
                        once(&mut test, "--test", cmd)?;
                    }
                    Arg::Flag("--budget", value) => {
                        let amount =
                            parsed("--budget", value, "a positive dollar amount", |raw| {
                                raw.parse::<f64>()
                                    .ok()
                                    .filter(|n| n.is_finite() && *n > 0.0)
                            })?;
                        once(&mut budget, "--budget", amount)?;
                    }
                    Arg::Flag(flag @ ("--jobs" | "--max-rounds"), value) => {
                        let (slot, max) = if flag == "--jobs" {
                            (&mut jobs, 16)
                        } else {
                            (&mut rounds, 100)
                        };
                        let count =
                            parsed(flag, value, &format!("an integer in 1..={max}"), |raw| {
                                raw.parse::<usize>().ok().filter(|n| (1..=max).contains(n))
                            })?;
                        once(slot, flag, count)?;
                    }
                    Arg::Flag(other, _) => return Err(unhandled(other)),
                }
            }
            let Some(mode) = mode else {
                return Err(
                    "expected --audit <issue>, --replay <report.json>, --repair <report.json>, or --issues <file-or-dir>"
                        .into(),
                );
            };
            let input = input.unwrap_or_default();
            let repo = repo.unwrap_or_else(|| Path::new("."));
            match mode {
                "--audit" => {
                    if runner.is_empty() {
                        return Err("--audit requires -- <runner> [args...]".into());
                    }
                    swarm_queue::reproduce::audit(repo, input, runner).map(|report| {
                        println!("{}", report.to_json_string());
                        ExitCode::SUCCESS
                    })
                }
                "--replay" => {
                    if !runner.is_empty() || end < rest.len() {
                        return Err("--replay does not accept a runner".into());
                    }
                    swarm_queue::reproduce::replay(repo, Path::new(input)).map(|report| {
                        println!("{}", report.to_json_string());
                        ExitCode::SUCCESS
                    })
                }
                "--repair" => {
                    if runner.is_empty() {
                        return Err("--repair requires -- <runner> [args...]".into());
                    }
                    let opts = swarm_queue::reproduce::repair::RepairOptions {
                        test: test.unwrap_or_default(),
                        jobs: jobs.unwrap_or(1),
                        max_rounds: rounds.unwrap_or(5),
                        max_cost_usd: budget,
                        runner,
                        json,
                    };
                    swarm_queue::reproduce::repair::repair_report(repo, Path::new(input), &opts)
                        .map(|report| {
                            if json {
                                println!("{}", report.to_json_string());
                            } else {
                                println!(
                                    "{}",
                                    swarm_queue::reproduce::backlog::format_review_report(&report)
                                );
                            }
                            if swarm_queue::json::field(&report, "status") == "repaired" {
                                ExitCode::SUCCESS
                            } else {
                                ExitCode::FAILURE
                            }
                        })
                }
                "--issues" => {
                    if runner.is_empty() {
                        return Err("--issues requires -- <runner> [args...]".into());
                    }
                    let repair_runner_owned: Vec<String> = match repair_runner_raw {
                        Some(raw) => split_command_words(raw)?,
                        None => Vec::new(),
                    };
                    let repair_runner_refs: Vec<&str> =
                        repair_runner_owned.iter().map(String::as_str).collect();
                    let opts = swarm_queue::reproduce::backlog::BacklogOptions {
                        execute,
                        budget_usd: budget,
                        test: test.unwrap_or_default(),
                        jobs: jobs.unwrap_or(1),
                        max_rounds: rounds.unwrap_or(5),
                        runner,
                        repair_runner: (!repair_runner_refs.is_empty())
                            .then_some(repair_runner_refs.as_slice()),
                    };
                    swarm_queue::reproduce::backlog::run_backlog(repo, Path::new(input), &opts).map(
                        |report| {
                            if json {
                                println!("{}", report.to_json_string());
                            } else {
                                println!(
                                    "{}",
                                    swarm_queue::reproduce::backlog::format_review_report(&report)
                                );
                            }
                            if swarm_queue::reproduce::backlog::is_success_status(
                                swarm_queue::json::field(&report, "status"),
                            ) {
                                ExitCode::SUCCESS
                            } else {
                                ExitCode::FAILURE
                            }
                        },
                    )
                }
                _ => unreachable!(),
            }
        }
        "improve" => {
            let ([repo], _) = required(rest, ["<repo>"])?;
            improve::command(Path::new(repo), &args[2..])?.map(exit_code)
        }
        "goal" => {
            let ([spec_text, repo], _) = required(rest, ["<spec>", "<repo>"])?;
            goal(spec_text, repo, &args[3..])?.map(exit_code)
        }
        "resume" => {
            let ([run_dir], options) = required(rest, ["<run-dir>"])?;
            resume_command(run_dir, options)?
        }
        "memory" => {
            let ([repo], options) = required(rest, ["<repo>"])?;
            let repo_path = Path::new(repo);
            let mut dir = None;
            let mut words = options.iter().copied();
            while let Some(arg) = next_arg(spec, &mut words) {
                match arg? {
                    Arg::Positional(word) => return Err(unexpected(word)),
                    Arg::Flag(name @ "--memory-dir", value) => {
                        once(&mut dir, name, PathBuf::from(text(name, value)?))?;
                    }
                    Arg::Flag(name, _) => return Err(unhandled(name)),
                }
            }
            let dir = dir.unwrap_or_else(|| {
                let cfg = SwarmConfig::load_for_repo(repo_path).ok().flatten();
                default_memory_dir(repo_path, cfg.as_ref())
            });
            match dir.metadata() {
                Ok(meta) if !meta.is_dir() => {
                    return Ok(Err(std::io::Error::new(
                        std::io::ErrorKind::NotADirectory,
                        format!("memory path '{}' is not a directory", dir.display()),
                    )));
                }
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Ok(Err(std::io::Error::new(
                        e.kind(),
                        format!("cannot inspect memory directory '{}': {e}", dir.display()),
                    )));
                }
                _ => {}
            }
            println!("Memory directory: {}", dir.display());
            print!("{}", MemorySummary::load(&dir).render());
            Ok(ExitCode::SUCCESS)
        }
        "plan" => {
            let ([repo], options) = required(rest, ["<repo>"])?;
            plan(repo, options)?.map(exit_code)
        }
        "challenge" => {
            let ([repo, policy, output], args) =
                required(rest, ["<repo>", "<policy.json>", "<new-dir>"])?;
            let ["--", runner, extra @ ..] = args else {
                return Err("challenge requires -- <runner> [args...]".into());
            };
            let runner = std::iter::once(runner)
                .chain(extra)
                .map(|s| s.to_string())
                .collect::<Vec<_>>();
            swarm_queue::goal_session::challenge::run(
                Path::new(repo),
                Path::new(policy),
                Path::new(output),
                &runner,
            )
            .map(exit_code)
        }
        "verify" => {
            let ([repo], options) = required(rest, ["<repo>"])?;
            verify_cmd(repo, options)?
        }
        "pr" => {
            let ([run_dir], options) = required(rest, ["<run-dir>"])?;
            pr(run_dir, options)?.map(exit_code)
        }
        "merge" => {
            let ([repo, branch], options) = required(rest, ["<repo>", "<branch>"])?;
            let (mut run, mut final_check, mut post_merge) = (None, None, None);
            let mut words = options.iter().copied();
            while let Some(arg) = next_arg(spec, &mut words) {
                match arg? {
                    Arg::Positional(word) => return Err(unexpected(word)),
                    Arg::Flag(name @ "--run", value) => once(&mut run, name, text(name, value)?)?,
                    Arg::Flag(name @ "--final-check", value) => {
                        once(&mut final_check, name, text(name, value)?)?;
                    }
                    Arg::Flag(name @ "--post-merge", value) => {
                        once(&mut post_merge, name, text(name, value)?)?;
                    }
                    Arg::Flag(name, _) => return Err(unhandled(name)),
                }
            }
            merge_command(
                Path::new(repo),
                branch,
                run.map(Path::new),
                final_check,
                post_merge,
            )
        }
        "rollback" => {
            let ([repo, rollback_ref], options) = required(rest, ["<repo>", "<rollback-ref>"])?;
            let mut discard_later_commits = false;
            let mut words = options.iter().copied();
            while let Some(arg) = next_arg(spec, &mut words) {
                match arg? {
                    Arg::Positional(word) => return Err(unexpected(word)),
                    Arg::Flag("--discard-later-commits", _) => discard_later_commits = true,
                    Arg::Flag(name, _) => return Err(unhandled(name)),
                }
            }
            rollback_merge_with(Path::new(repo), rollback_ref, discard_later_commits).map(
                |outcome| {
                    if outcome.saved_ref.is_empty() {
                        println!(
                            "{} is already at {}; nothing to roll back",
                            outcome.branch, outcome.restored_tip
                        );
                    } else {
                        println!("rolled back {} to {}", repo, outcome.restored_tip);
                        println!(
                            "previous tip {} saved at {} (undo with `git reset --hard {}`)",
                            outcome.previous_tip, outcome.saved_ref, outcome.saved_ref
                        );
                    }
                    ExitCode::SUCCESS
                },
            )
        }
        "mcp" => {
            let mut data_dir = McpConfig::default_data_dir();
            let mut app_html_path = None;
            let mut words = rest.iter().copied();
            while let Some(arg) = next_arg(spec, &mut words) {
                match arg? {
                    Arg::Positional(word) => return Err(unexpected(word)),
                    Arg::Flag("--data-dir", value) => {
                        data_dir = PathBuf::from(value.unwrap_or_default());
                    }
                    Arg::Flag("--app-html", value) => {
                        app_html_path = Some(PathBuf::from(value.unwrap_or_default()));
                    }
                    Arg::Flag(name, _) => return Err(unhandled(name)),
                }
            }
            serve_mcp_stdio(McpConfig {
                data_dir,
                app_html_path,
            })
            .map(|()| ExitCode::SUCCESS)
        }
        "viz" => {
            let ([run_dir], options) = required(rest, ["<run-dir>"])?;
            let run_path = Path::new(run_dir);
            known_options(spec, options)?;
            let options = split_inline_values(spec, options);
            let written = |out: &Path| {
                swarm_queue::viz::write_viz_html(run_path, out).map(|written| {
                    println!("{}", written.display());
                    ExitCode::SUCCESS
                })
            };
            let served =
                |port| swarm_queue::viz::serve_viz(run_path, port).map(|()| ExitCode::SUCCESS);
            match options.as_slice() {
                [] => written(&run_path.join("blocks.html")),
                ["--out", out] => written(Path::new(out)),
                ["--serve"] => served(7878),
                ["--serve", port] => served(parsed(
                    "--serve",
                    Some(port),
                    "a port from 1 to 65535",
                    parse_port,
                )?),
                ["--out"] => return Err("--out needs a value: --out <html-path>".to_owned()),
                _ => return Err("give either --out <html-path> or --serve [<port>]".to_owned()),
            }
        }
        "workspace" => {
            let ([action], operands) =
                required(rest, ["a subcommand: create, list, changes or destroy"])?;
            known_options(spec, operands)?;
            match action {
                "create" => {
                    let ([root, agent, base], extra) =
                        required(operands, ["<root>", "<agent>", "<base-dir>"])?;
                    let strategy = match extra {
                        [] => Strategy::Copy,
                        ["--apfs"] => Strategy::Apfs,
                        ["--overlay"] => Strategy::Overlay,
                        ["--lazy"] => Strategy::Lazy,
                        [word, ..] if !word.starts_with("--") => return Err(unexpected(word)),
                        _ => {
                            return Err(
                                "give at most one of --apfs, --overlay and --lazy".to_owned()
                            )
                        }
                    };
                    WorkspaceManager::new(root)
                        .create(agent, Path::new(base), strategy)
                        .map(|ws| {
                            println!("{}", ws.path.display());
                            ExitCode::SUCCESS
                        })
                }
                "list" => {
                    let ([root], extra) = required(operands, ["<root>"])?;
                    if let Some(word) = extra.first() {
                        return Err(unexpected(word));
                    }
                    WorkspaceManager::new(root).list().map(|names| {
                        for name in names {
                            println!("{name}");
                        }
                        ExitCode::SUCCESS
                    })
                }
                "changes" => {
                    let ([root, agent, base], extra) =
                        required(operands, ["<root>", "<agent>", "<base-dir>"])?;
                    if let Some(word) = extra.first() {
                        return Err(unexpected(word));
                    }
                    WorkspaceManager::new(root)
                        .open(agent, Path::new(base))
                        .and_then(|ws| changed_files(&ws))
                        .map(|paths| {
                            for path in paths {
                                println!("{}", path.display());
                            }
                            ExitCode::SUCCESS
                        })
                }
                "destroy" => {
                    let ([root, agent], extra) = required(operands, ["<root>", "<agent>"])?;
                    if let Some(word) = extra.first() {
                        return Err(unexpected(word));
                    }
                    WorkspaceManager::new(root)
                        .destroy_agent(agent)
                        .map(|()| ExitCode::SUCCESS)
                }
                other => {
                    return Err(format!(
                        "unknown subcommand '{other}' (expected create, list, changes or destroy)"
                    ))
                }
            }
        }
        other => return Err(format!("internal error: no dispatcher for '{other}'")),
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let Some((&command, rest)) = a.split_first() else {
        return usage_error("", "no command given");
    };
    match command {
        "_worker-message" => {
            return match swarm_queue::communication::transport::worker_command(rest) {
                Ok(result) => {
                    print!("{result}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("swarm worker message: {error}");
                    ExitCode::FAILURE
                }
            };
        }
        "--help" | "-h" => {
            print!("{}", overview_help());
            return ExitCode::SUCCESS;
        }
        "help" => {
            return match rest {
                [] => {
                    print!("{}", overview_help());
                    ExitCode::SUCCESS
                }
                [name] => match command_spec(name) {
                    Some(spec) => {
                        print!("{}", command_help(spec));
                        ExitCode::SUCCESS
                    }
                    None => usage_error("", &format!("unknown command '{name}'")),
                },
                [_, word, ..] => usage_error("", &unexpected(word)),
            };
        }
        "--version" | "-V" => {
            return match rest.first() {
                None => {
                    let commit = match env!("SWARM_BUILD_COMMIT") {
                        "" => "commit unknown",
                        commit => commit,
                    };
                    println!("swarm {} ({commit})", env!("CARGO_PKG_VERSION"));
                    ExitCode::SUCCESS
                }
                Some(word) => usage_error("", &unexpected(word)),
            };
        }
        _ => {}
    }
    if command == "daemon" {
        return usage_error("", "swarm daemon was removed. Use swarm run with --jobs on one host or finish remote runs with Swarmspace 0.3.0.");
    }
    let Some(spec) = command_spec(command) else {
        return usage_error("", &format!("unknown command '{command}'"));
    };
    if wants_help(rest) {
        print!("{}", command_help(spec));
        return ExitCode::SUCCESS;
    }
    match dispatch(command, rest, &args) {
        Ok(Ok(code)) => code,
        Ok(Err(error)) => {
            eprintln!("swarm: {error}");
            ExitCode::FAILURE
        }
        Err(problem) => usage_error(command, &problem),
    }
}

fn wants_help(args: &[&str]) -> bool {
    args.iter()
        .take_while(|&&a| a != "--")
        .any(|&a| matches!(a, "-h" | "--help"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_guide_mentions_every_cli_flag() {
        let guide = include_str!("../../../docs/standalone-guide.md");
        let words: std::collections::HashSet<_> = guide
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .collect();
        for command in COMMANDS {
            for flag in command.groups.iter().flat_map(|group| group.flags) {
                assert!(
                    words.contains(flag.name),
                    "document swarm {} {} in docs/standalone-guide.md",
                    command.name,
                    flag.name
                );
            }
        }
    }

    #[test]
    fn help_groups_cover_every_command_once() {
        let mut names: Vec<_> = COMMAND_GROUPS
            .iter()
            .flat_map(|(_, group)| group.iter().copied())
            .collect();
        let mut defined: Vec<_> = COMMANDS.iter().map(|spec| spec.name).collect();
        names.sort_unstable();
        defined.sort_unstable();
        assert_eq!(names, defined);
    }

    #[test]
    fn p1_surface_autopilot_checks_switches_and_cost_values() {
        for (flag, message) in [
            ("--execute=false", "does not take a value"),
            ("--max-cost-usd", "needs a value"),
            ("--max-cost-usd=NaN", "needs a positive dollar amount"),
            ("--max-cost-usd=1.25", "needs --execute"),
        ] {
            let err = dispatch("autopilot", &["repo", flag], &[]).unwrap_err();
            assert!(err.contains(message), "{err}");
        }
    }

    #[test]
    fn run_memory_dir_does_not_consume_options() {
        for option in ["--no-auto-merge", "--profile=safe"] {
            let args = ["--memory-dir", option, "task.md"].map(str::to_owned);
            let err = parse_run_args(&args).err().unwrap();
            assert!(err.contains("--memory-dir needs a value"), "{err}");
        }

        let args = ["--memory-dir", "memory", "--no-auto-merge", "task.md"].map(str::to_owned);
        let parsed = parse_run_args(&args).unwrap();
        assert_eq!(parsed.memory_dir, Some("memory"));
        assert!(parsed.flags.contains(&"--no-auto-merge"));

        let args = ["--memory-dir=--no-auto-merge", "task.md"].map(str::to_owned);
        let parsed = parse_run_args(&args).unwrap();
        assert_eq!(parsed.memory_dir, Some("--no-auto-merge"));
        assert!(!parsed.flags.contains(&"--no-auto-merge"));
    }

    #[test]
    fn removed_shard_queue_accepts_disabled_values_and_rejects_active() {
        for args in [
            vec!["--shard-queue=off", "task.md"],
            vec!["--shard-queue", "false", "task.md"],
        ] {
            let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
            assert_eq!(parse_run_args(&args).unwrap().tasks, ["task.md"]);
        }
        for args in [
            vec!["--shard-queue", "task.md"],
            vec!["--shard-queue", "module"],
            vec!["--shard-queue=auto"],
        ] {
            let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
            let err = parse_run_args(&args).err().unwrap();
            assert!(
                err.contains("--shard-queue") && err.contains("--gate-lanes"),
                "{err}"
            );
        }
    }

    #[test]
    fn run_gate_cache_dir_does_not_consume_options() {
        for option in ["--no-auto-merge", "--max-cost-usd=5"] {
            let args = ["--gate-cache-dir", option, "task.md"].map(str::to_owned);
            let err = parse_run_args(&args).err().unwrap();
            assert!(err.contains("--gate-cache-dir needs a value"), "{err}");
        }

        let args = ["--gate-cache-dir", "cache", "--max-cost-usd=5", "task.md"].map(str::to_owned);
        let parsed = parse_run_args(&args).unwrap();
        assert_eq!(parsed.gate_cache_dir, Some("cache"));
        assert_eq!(parsed.max_cost_usd, Some(5.0));

        let args = ["--gate-cache-dir=--max-cost-usd=5", "task.md"].map(str::to_owned);
        let parsed = parse_run_args(&args).unwrap();
        assert_eq!(parsed.gate_cache_dir, Some("--max-cost-usd=5"));
        assert_eq!(parsed.max_cost_usd, None);
    }

    #[test]
    fn run_post_merge_does_not_consume_options() {
        for option in ["--no-auto-merge", "--max-cost-usd=5"] {
            let args = ["--auto-merge", "--post-merge", option, "task.md"].map(str::to_owned);
            let err = parse_run_args(&args).err().unwrap();
            assert!(err.contains("--post-merge needs a value"), "{err}");
        }

        let args = ["--auto-merge", "--post-merge", "notify", "task.md"].map(str::to_owned);
        let parsed = parse_run_args(&args).unwrap();
        assert_eq!(parsed.post_merge, Some("notify"));
        assert!(parsed.flags.contains(&"--auto-merge"));

        let args = ["--auto-merge", "--post-merge=--no-auto-merge", "task.md"].map(str::to_owned);
        let parsed = parse_run_args(&args).unwrap();
        assert_eq!(parsed.post_merge, Some("--no-auto-merge"));
        assert!(!parsed.flags.contains(&"--no-auto-merge"));
    }

    #[test]
    fn run_protect_does_not_consume_options() {
        for option in ["--no-auto-merge", "--max-cost-usd=5"] {
            let args = ["--profile=safe", "--protect", option, "task.md"].map(str::to_owned);
            let err = parse_run_args(&args).err().unwrap();
            assert!(err.contains("--protect needs a value"), "{err}");
        }

        let args = [
            "--profile=safe",
            "--protect",
            "tests",
            "--max-cost-usd=5",
            "task.md",
        ]
        .map(str::to_owned);
        let parsed = parse_run_args(&args).unwrap();
        assert_eq!(parsed.protect, Some("tests"));
        assert_eq!(parsed.max_cost_usd, Some(5.0));

        let args = ["--protect=--max-cost-usd=5", "task.md"].map(str::to_owned);
        let parsed = parse_run_args(&args).unwrap();
        assert_eq!(parsed.protect, Some("--max-cost-usd=5"));
        assert_eq!(parsed.max_cost_usd, None);
    }

    #[test]
    fn p1_surface_collaboration_modes_match_for_run_and_goal() {
        let valid = ["--collaboration=adaptive", "task.md"].map(str::to_owned);
        assert_eq!(
            parse_run_args(&valid).unwrap().collaboration,
            Some(Collaboration::Adaptive)
        );
        let invalid = ["--collaboration", "bogus"].map(str::to_owned);
        let err = parse_run_args(&invalid).err().unwrap();
        assert_eq!(err, goal("task", "repo", &invalid).unwrap_err());
        for word in ["--collaboration", "bogus", "off", "messages", "adaptive"] {
            assert!(err.contains(word), "{err}");
        }
    }

    #[test]
    fn default_claude_runner_allows_swift_xcode_and_heavy_wrappers() {
        let args =
            swarm_queue::runner::claude_runner(Path::new("/usr/local/bin/claude"), None, &[]);
        let tools_pos = args
            .iter()
            .position(|a| a == "--allowedTools")
            .expect("--allowedTools flag");
        let tools = &args[tools_pos + 1..];
        for required in [
            "Bash(sh .swarm/heavy*)",
            "Bash(sh .swarm/check*)",
            "Bash(sh .swarm/accept*)",
            "Bash(sh .swarm/note*)",
            "Bash(sh .swarm/notes*)",
            "Bash(./scripts/verify*)",
            "Bash(scripts/verify*)",
            "Bash(swift *)",
            "Bash(xcodebuild *)",
            "Bash(xcrun *)",
        ] {
            assert!(
                tools.iter().any(|t| t == required),
                "missing {required} in {tools:?}"
            );
        }
    }

    #[test]
    fn cli_run_allows_omitting_test_cmd_when_swarm_toml_provides_full_cmd() {
        let root = std::env::temp_dir().join(format!("swarm-cli-v02-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let g = |args: &[&str]| {
            let out = swarm_queue::process::git_command(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}");
        };
        g(&["init", "--quiet", "-b", "main"]);
        g(&["config", "user.name", "Test"]);
        g(&["config", "user.email", "t@localhost"]);
        g(&["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("a.txt"), "hi\n").unwrap();
        let mut cfg = SwarmConfig::default();
        cfg.gate.full_cmd = Some("test -f a.txt".to_owned());
        cfg.save_to_path(&repo.join("swarm.toml")).unwrap();
        g(&["add", "--all"]);
        g(&["commit", "--quiet", "-m", "init"]);

        let task = root.join("t1.sh");
        std::fs::write(&task, "echo ok > b.txt\n").unwrap();
        let run_dir = root.join("run");
        let loaded = SwarmConfig::load_for_repo(&repo).unwrap();
        assert!(loaded.is_some());

        // Keep the gate cache and run memory out of the developer's `~/.swarm`.
        let rest = vec![
            "--no-slots".to_owned(),
            "--no-broker".to_owned(),
            "--no-governor".to_owned(),
            "--gate-cache-dir".to_owned(),
            root.join("gate-cache").display().to_string(),
            "--memory-dir".to_owned(),
            root.join("memory").display().to_string(),
            "--publish-policy".to_owned(),
            "ff-clean".to_owned(),
            task.display().to_string(),
            "--".to_owned(),
            "sh".to_owned(),
        ];
        let res = run_command(
            &repo.display().to_string(),
            "main",
            &run_dir.display().to_string(),
            None,
            &rest,
            loaded,
        )
        .expect("usage valid when swarm.toml has full_cmd")
        .expect("run succeeds");
        assert!(res);
        assert_eq!(std::fs::read_to_string(repo.join("b.txt")).unwrap(), "ok\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn v02_subcommands_handle_help_and_missing_broker_socket_cleanly() {
        assert!(wants_help(&["--help"]));
        assert!(wants_help(&["-h"]));
        assert!(wants_help(&["status", "--help"]));
        assert!(!wants_help(&["--", "echo", "--help"]));

        assert!(land_staged_cmd("--unknown", &[]).is_err());
        assert!(calibrate_cmd("--unknown", "echo ok", &[]).is_err());

        #[cfg(unix)]
        {
            let missing = std::env::temp_dir()
                .join(format!("swarm-broker-missing-{}.sock", std::process::id()));
            let _ = std::fs::remove_file(&missing);
            let sock_str = missing.display().to_string();
            let res = broker_cmd(&["status", "--socket", &sock_str])
                .expect("valid broker status args")
                .expect("missing socket should not return raw IoError");
            assert!(!res);
        }
    }

    #[test]
    fn v03_run_args_parse_union_ssi_mutation_restore_and_proof_profile() {
        let to_vec = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();

        let args_eq = to_vec(&[
            "--profile",
            "proof",
            "--union=structural",
            "--ssi=strict",
            "--mutation-gate",
            "enforce",
            "--mutation-budget",
            "12",
            "--mutation-min-kill",
            "90",
            "--restore-failed-edits",
            "task.md",
        ]);
        let parsed_eq = parse_run_args(&args_eq).unwrap();
        assert_eq!(parsed_eq.profile, Some(Profile::Proof));
        assert_eq!(parsed_eq.union_mode, Some(UnionMode::Structural));
        assert_eq!(parsed_eq.ssi_mode, Some(SsiMode::Strict));
        assert_eq!(parsed_eq.mutation_gate, Some(MutationMode::Enforce));
        assert_eq!(parsed_eq.mutation_budget, Some(12));
        assert_eq!(parsed_eq.mutation_min_kill, Some(90));
        assert!(parsed_eq.flags.contains(&"--restore-failed-edits"));
        assert_eq!(parsed_eq.tasks, vec!["task.md"]);

        // Space-separated mode tokens and bare flags keep task files intact.
        let args_sep = to_vec(&["--union", "structural", "--ssi", "escalate", "task.md"]);
        let parsed_sep = parse_run_args(&args_sep).unwrap();
        assert_eq!(parsed_sep.union_mode, Some(UnionMode::Structural));
        assert_eq!(parsed_sep.ssi_mode, Some(SsiMode::Escalate));
        assert_eq!(parsed_sep.tasks, vec!["task.md"]);

        let args_bare = to_vec(&["--ssi", "task.md"]);
        let parsed_bare = parse_run_args(&args_bare).unwrap();
        assert_eq!(parsed_bare.ssi_mode, Some(SsiMode::Escalate));
        assert_eq!(parsed_bare.tasks, vec!["task.md"]);

        // Invalid values are rejected with clear errors.
        for (bad, needle) in [
            (&["--ssi=bogus", "t.md"][..], "--ssi"),
            (&["--mutation-gate=bogus", "t.md"], "--mutation-gate"),
            (&["--mutation-budget", "0", "t.md"], "--mutation-budget"),
            (
                &["--mutation-min-kill", "101", "t.md"],
                "--mutation-min-kill",
            ),
            (&["--union=bogus", "t.md"], "--union"),
        ] {
            let bad_args = to_vec(bad);
            let err = parse_run_args(&bad_args).err().unwrap();
            assert!(err.contains(needle), "{bad:?}: {err}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn v03_verify_cmd_validates_and_runs_mutation_and_compare_modes() {
        let root = std::env::temp_dir().join(format!("swarm-cli-verify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let g = |args: &[&str]| {
            let out = swarm_queue::process::git_command(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        g(&["init", "--quiet", "-b", "main"]);
        g(&["config", "user.name", "Test"]);
        g(&["config", "user.email", "t@localhost"]);
        g(&["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("src/calc.rs"), "// init\n").unwrap();
        g(&["add", "--all"]);
        g(&["commit", "--quiet", "-m", "base"]);
        let base = g(&["rev-parse", "HEAD"]);

        std::fs::write(
            repo.join("src/calc.rs"),
            "pub fn check(a: i32, b: i32) -> bool {\n    a <= b\n}\n",
        )
        .unwrap();
        g(&["add", "--all"]);
        g(&["commit", "--quiet", "-m", "add check"]);
        let head = g(&["rev-parse", "HEAD"]);
        let repo_s = repo.display().to_string();
        let range = format!("{base}..{head}");

        // Usage error checks.
        assert!(verify_cmd(&repo_s, &["--compare", "main"]).is_err());
        assert!(verify_cmd(&repo_s, &["--compare", "main", "HEAD"]).is_err());
        assert!(verify_cmd(&repo_s, &["--probe", "true"]).is_err());
        assert!(verify_cmd(&repo_s, &["notarange", "--test", "true"]).is_err());
        assert!(verify_cmd(&repo_s, &["--min-kill", "101", "--test", "true"]).is_err());
        assert!(verify_cmd(&repo_s, &["--mutation-budget", "0", "--test", "true"]).is_err());
        assert!(verify_cmd(&repo_s, &[&range]).is_err());

        // Weak test fails enforcement (ExitCode::FAILURE); strong test passes (ExitCode::SUCCESS).
        let weak = verify_cmd(
            &repo_s,
            &[
                &range,
                "--test",
                "grep -q 'fn check' src/calc.rs",
                "--min-kill",
                "100",
                "--json",
            ],
        )
        .unwrap()
        .unwrap();
        assert_eq!(weak, ExitCode::FAILURE);

        let strong = verify_cmd(
            &repo_s,
            &[
                &range,
                "--test",
                "grep -q 'a <= b' src/calc.rs",
                "--min-kill",
                "100",
                "--json",
            ],
        )
        .unwrap()
        .unwrap();
        assert_eq!(strong, ExitCode::SUCCESS);

        // Differential compare with inline input and inputs file.
        g(&["checkout", "--quiet", "-b", "cand-a"]);
        std::fs::write(
            repo.join("probe.sh"),
            "#!/bin/sh\necho \"a:$SWARM_PROBE_INPUT\"\n",
        )
        .unwrap();
        g(&["add", "--all"]);
        g(&["commit", "--quiet", "-m", "a"]);
        g(&["checkout", "--quiet", "main"]);
        g(&["checkout", "--quiet", "-b", "cand-b"]);
        std::fs::write(
            repo.join("probe.sh"),
            "#!/bin/sh\nif [ \"$SWARM_PROBE_INPUT\" = \"-1\" ]; then echo diff; else echo \"a:$SWARM_PROBE_INPUT\"; fi\n",
        )
        .unwrap();
        g(&["add", "--all"]);
        g(&["commit", "--quiet", "-m", "b"]);
        g(&["checkout", "--quiet", "main"]);

        let inputs_file = root.join("inputs.txt");
        std::fs::write(&inputs_file, "\n-1\n\n").unwrap();
        let inputs_s = inputs_file.display().to_string();

        let agree = verify_cmd(
            &repo_s,
            &[
                "--compare",
                "cand-a",
                "cand-b",
                "--probe",
                "sh probe.sh",
                "--input",
                "42",
                "--json",
            ],
        )
        .unwrap()
        .unwrap();
        assert_eq!(agree, ExitCode::SUCCESS);

        let disagree = verify_cmd(
            &repo_s,
            &[
                "--compare",
                "cand-a",
                "cand-b",
                "--probe",
                "sh probe.sh",
                "--input",
                "42",
                "--inputs-file",
                &inputs_s,
                "--json",
            ],
        )
        .unwrap()
        .unwrap();
        assert_eq!(disagree, ExitCode::FAILURE);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn v03_goal_validates_execute_flags_and_supports_auto_route() {
        let root = std::env::temp_dir().join(format!("swarm-cli-goal-v03-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let g = |args: &[&str]| {
            let out = swarm_queue::process::git_command(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}");
        };
        g(&["init", "--quiet", "-b", "main"]);
        g(&["config", "user.name", "Test"]);
        g(&["config", "user.email", "t@localhost"]);
        g(&["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("src/one.rs"), "pub fn one() -> i32 { 1 }\n").unwrap();
        std::fs::write(repo.join("src/two.rs"), "pub fn two() -> i32 { 2 }\n").unwrap();
        g(&["add", "--all"]);
        g(&["commit", "--quiet", "-m", "init"]);

        let repo_s = repo.display().to_string();
        assert!(goal("spec", &repo_s, &["--eager-workers".to_owned()]).is_err());
        assert!(goal("spec", &repo_s, &["--reuse-landed-baseline".to_owned()]).is_err());

        let out_dir = root.join("tasks");
        let ok = goal(
            "Update src/one.rs and src/two.rs independently",
            &repo_s,
            &[
                "--max-tasks".to_owned(),
                "2".to_owned(),
                "--auto-route".to_owned(),
                "--contract-first".to_owned(),
                "--out-dir".to_owned(),
                out_dir.display().to_string(),
                "--".to_owned(),
                "false".to_owned(),
            ],
        )
        .expect("valid goal args")
        .expect("zero-token auto-route succeeds");
        assert!(ok);
        assert_eq!(std::fs::read_dir(&out_dir).unwrap().count(), 3);

        let _ = std::fs::remove_dir_all(&root);
    }
}
