//! Coordinator primitives: TicToc dependency-cone linearizability, the build
//! broker queue and the resource governor.

use std::path::Path;

pub mod broker_queue;
pub mod cone;
pub mod governor;

pub use broker_queue::{
    AcquireOutcome, AcquireRequest, ActiveLease, BrokerQueue, BrokerStatus, BuildPriority,
    RunPolicy, SelfCheckPolicy, ShedReason, WaiterEntry, WaiterOutcome,
};
pub use cone::{ConeLedger, ConflictReason, DepCone, LinearizeVerdict};
pub use governor::{
    compute_cpu_quota, CpuQuotaPlan, GovernorConfig, GovernorDecision, HealthRegime,
    ResourceGovernor, ResourceSample, GIB,
};

/// Milliseconds on a clock the caller supplies, so tests are deterministic.
pub type Millis = u64;

fn normalize(path: &str) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    // An escaping path is treated as repository-wide.
                    return String::new();
                }
            }
            _ => parts.push(part),
        }
    }
    parts.join("/")
}

pub(crate) fn normalize_path_str(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    normalize(&raw)
}

pub(crate) fn overlap(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() || a == b {
        return true;
    }
    let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
    long.starts_with(short) && long.as_bytes()[short.len()] == b'/'
}
