//! Per-run orchestration guards, cancellation and check policy.

use std::io;
use std::path::Path;
use std::process::{Child, ExitStatus};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::process::{wait_limited_with_poll, ProcessContext, StopState};

/// Per-run mutable state (replacing process-global statics so multiple runs
/// and in-process tests remain isolated and re-entrant).
#[derive(Debug)]
pub struct RunContext {
    pub(crate) plan_coordinator: Option<Box<dyn crate::replan::PlanCoordinator>>,
    pub(crate) pilot: Option<crate::autopilot::Guard>,
    pub(crate) goal: Option<crate::goal_guard::Guard>,
    stop: StopState,
    keep_ignored: AtomicBool,
    gates: AtomicUsize,
    /// `[gate] wrapper` / `--gate-wrapper`: shell text every gate command of
    /// this run is started through. `None` runs them directly.
    gate_wrapper: Mutex<Option<String>>,
    /// Built-in default-on OS / microVM sandbox specification for gates.
    gate_sandbox: Mutex<Option<crate::sandbox::GateSandbox>>,
}

impl RunContext {
    /// Create a new run context. When `watch_signal` is true, handlers for
    /// SIGINT, SIGTERM, SIGHUP and SIGQUIT are installed and bridged into
    /// `stopped()`.
    pub fn new(keep_ignored: bool, watch_signal: bool) -> Self {
        Self::with_stop(keep_ignored, StopState::new(watch_signal))
    }

    fn with_stop(keep_ignored: bool, stop: StopState) -> Self {
        Self {
            plan_coordinator: None,
            pilot: None,
            goal: None,
            stop,
            keep_ignored: AtomicBool::new(keep_ignored),
            gates: AtomicUsize::new(0),
            gate_wrapper: Mutex::new(None),
            gate_sandbox: Mutex::new(None),
        }
    }

    /// Create an isolated context that does not touch process signal handlers.
    pub fn isolated(keep_ignored: bool) -> Self {
        Self::new(keep_ignored, false)
    }

    /// Preserve process-wide cancellation when a nested check needs its own
    /// policy. Only the top-level context may clear a pending signal.
    pub(crate) fn nested_check() -> Self {
        Self::with_stop(true, StopState::nested_check())
    }

    /// Configure checks outside the main run loop from the trusted source
    /// repository. Never load configuration from a candidate checkout.
    pub(crate) fn configure_checks(
        &self,
        repo: &Path,
        coordinator: &Path,
        cfg: Option<&crate::config::SwarmConfig>,
        saved_mode: Option<&str>,
    ) -> io::Result<()> {
        let policy = crate::RunOptions {
            swarm_config: cfg.cloned(),
            sandbox_mode: saved_mode
                .filter(|s| !s.is_empty())
                .map(str::parse)
                .transpose()
                .map_err(io::Error::other)?,
            ..Default::default()
        };
        let config = policy.effective_sandbox_config();
        crate::sandbox::validate_sandbox_config(&config)?;
        self.set_gate_wrapper(policy.effective_gate_wrapper());
        self.set_gate_sandbox(Some(crate::sandbox::GateSandbox {
            config,
            source_repo: repo.to_owned(),
            coordinator_dir: coordinator.to_owned(),
            objects_dir: Some(coordinator.join("objects.git")),
        }));
        Ok(())
    }

    /// Install a trusted coordinator for accepted proposals. Worker input must
    /// pass proposal evaluation before it is returned by this coordinator.
    pub fn with_plan_coordinator(
        mut self,
        coordinator: impl crate::replan::PlanCoordinator + 'static,
    ) -> Self {
        self.plan_coordinator = Some(Box::new(coordinator));
        self
    }

    /// True when this run has been asked to stop (either via `request_stop()`
    /// or via a stop signal when signal watching is enabled).
    pub fn stopped(&self) -> bool {
        self.stop.stopped()
            || self
                .goal
                .as_ref()
                .is_some_and(|g| Instant::now() >= g.deadline)
            || self
                .pilot
                .as_ref()
                .is_some_and(|p| Instant::now() >= p.deadline)
    }

    /// Request a graceful stop for this run instance only.
    pub fn request_stop(&self) {
        self.stop.request_stop();
    }

    /// Whether ignored files (such as incremental build caches) survive
    /// between resets and worker syncs.
    pub fn keep_ignored(&self) -> bool {
        self.keep_ignored.load(Ordering::Relaxed)
    }

    /// Increment and return the previous test-gate counter value.
    pub fn record_gate(&self) -> usize {
        self.gates.fetch_add(1, Ordering::Relaxed)
    }

    /// Start every gate command of this run through `wrapper`.
    /// An empty or missing wrapper runs them directly.
    pub fn set_gate_wrapper(&self, wrapper: Option<&str>) {
        let wrapper = wrapper
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .map(str::to_owned);
        *self
            .gate_wrapper
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = wrapper;
    }

    /// The gate wrapper of this run, if one is set.
    pub fn gate_wrapper(&self) -> Option<String> {
        self.gate_wrapper
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// Install or clear the default-on built-in OS sandbox for gates.
    pub fn set_gate_sandbox(&self, sandbox: Option<crate::sandbox::GateSandbox>) {
        *self
            .gate_sandbox
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = sandbox;
    }

    /// Built-in OS sandbox configuration for gates, if active.
    pub fn gate_sandbox(&self) -> Option<crate::sandbox::GateSandbox> {
        self.gate_sandbox
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// Number of test gates run in this context so far.
    pub fn gates(&self) -> usize {
        self.gates.load(Ordering::Relaxed)
    }
}

impl ProcessContext for RunContext {
    fn stopped(&self) -> bool {
        RunContext::stopped(self)
    }

    fn gate_wrapper(&self) -> Option<String> {
        RunContext::gate_wrapper(self)
    }

    fn gate_sandbox(&self) -> Option<crate::sandbox::GateSandbox> {
        RunContext::gate_sandbox(self)
    }
}

/// Wait for a child spawned in its own process group. Past `limit`, or when
/// `ctx.stopped()` becomes true, the entire group is killed and `None` is returned.
/// When the child exits by itself, whatever it left running in its group is
/// terminated too before this returns.
pub fn wait_limited(
    child: &mut Child,
    limit: Option<Duration>,
    ctx: &RunContext,
) -> io::Result<Option<ExitStatus>> {
    wait_limited_with_poll(child, limit, ctx, || {})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_checks_restore_the_saved_mode_and_reject_unknown_modes() {
        let ctx = RunContext::isolated(true);
        let repo = Path::new("/project");
        let dir = Path::new("/coordinator");
        ctx.configure_checks(repo, dir, None, Some("off")).unwrap();
        let policy = ctx.gate_sandbox().unwrap();
        assert_eq!(policy.config.mode, crate::sandbox::SandboxMode::Off);
        assert_eq!(policy.source_repo, repo);
        assert_eq!(policy.coordinator_dir, dir);
        assert_eq!(policy.objects_dir.unwrap(), dir.join("objects.git"));
        ctx.configure_checks(repo, dir, None, None).unwrap();
        assert_eq!(
            ctx.gate_sandbox().unwrap().config.mode,
            crate::sandbox::SandboxMode::Auto
        );
        assert!(ctx
            .configure_checks(repo, dir, None, Some("invalid-mode"))
            .is_err());
    }

    #[test]
    fn run_context_instances_are_isolated() {
        let a = RunContext::isolated(true);
        let b = RunContext::isolated(false);
        assert!(a.keep_ignored());
        assert!(!b.keep_ignored());
        assert!(!a.stopped());
        assert!(!b.stopped());

        a.request_stop();
        assert!(a.stopped());
        assert!(!b.stopped());

        a.record_gate();
        a.record_gate();
        assert_eq!(a.gates(), 2);
        assert_eq!(b.gates(), 0);
    }

    #[test]
    fn p2_orchestration_policy_and_stop_are_live_through_process_context() {
        let run = RunContext::isolated(true);
        let process: &dyn ProcessContext = &run;
        assert!(!process.stopped());
        run.set_gate_wrapper(Some("  wrapper  "));
        assert_eq!(process.gate_wrapper().as_deref(), Some("wrapper"));
        run.request_stop();
        assert!(process.stopped());
        assert!(!RunContext::isolated(true).stopped());
    }

    #[test]
    fn p2_orchestration_stop_during_wait_cancels_child() {
        let run = RunContext::isolated(true);
        let mut child =
            crate::process::spawn_in_group(std::process::Command::new("sleep").arg("60")).unwrap();
        let mut polls = 0;
        let status =
            wait_limited_with_poll(&mut child, Some(Duration::from_secs(10)), &run, || {
                polls += 1;
                run.request_stop();
            })
            .unwrap();
        assert_eq!(polls, 1, "the next iteration must honor cancellation");
        assert!(run.stopped());
        assert!(status.is_none());
        assert!(child.try_wait().unwrap().is_some());
    }
}
