//! TicToc-inspired dependency-cone linearizability ledger.
//!
//! Tracks per-path and per-symbol read/write version numbers across accepted
//! landings so disjoint parallel gate lanes can linearize without redundant
//! tip-movement bounces while strictly rejecting write-write, read-write,
//! write-skew (anti-dependency), and active-gate conflicts.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use crate::{normalize_path_str, overlap};

/// Read/write dependency cone for a candidate change or executing test gate.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DepCone {
    pub read_paths: BTreeSet<PathBuf>,
    pub write_paths: BTreeSet<PathBuf>,
    pub read_symbols: BTreeSet<String>,
    pub write_symbols: BTreeSet<String>,
}

impl DepCone {
    /// Create an empty dependency cone.
    pub fn new() -> Self {
        Self::default()
    }

    /// Builder helper to add a read path.
    pub fn with_read_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.read_paths.insert(path.into());
        self
    }

    /// Builder helper to add a write path.
    pub fn with_write_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.write_paths.insert(path.into());
        self
    }

    /// Builder helper to add a read symbol.
    pub fn with_read_symbol(mut self, symbol: impl Into<String>) -> Self {
        self.read_symbols.insert(symbol.into());
        self
    }

    /// Builder helper to add a write symbol.
    pub fn with_write_symbol(mut self, symbol: impl Into<String>) -> Self {
        self.write_symbols.insert(symbol.into());
        self
    }

    /// True if no paths or symbols are recorded in this cone.
    pub fn is_empty(&self) -> bool {
        self.read_paths.is_empty()
            && self.write_paths.is_empty()
            && self.read_symbols.is_empty()
            && self.write_symbols.is_empty()
    }
}

/// Reason a candidate cone could not linearize cleanly onto the current tip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictReason {
    /// A path or symbol in `cone.write` was written since `base_version`.
    WriteWrite,
    /// A path or symbol in `cone.read` was written since `base_version`.
    ReadWrite,
    /// A path or symbol in `cone.write` was read since `base_version` (write-skew / anti-dependency).
    WriteSkew,
    /// The cone's read/write set conflicts with a currently executing gate.
    ActiveGateConflict,
    /// `base_version` exceeds the ledger's `tip_version`.
    InvalidBaseVersion,
}

impl fmt::Display for ConflictReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConflictReason::WriteWrite => write!(f, "write-write conflict since base_version"),
            ConflictReason::ReadWrite => write!(f, "read-write conflict (stale read)"),
            ConflictReason::WriteSkew => {
                write!(f, "write-skew (anti-dependency) since base_version")
            }
            ConflictReason::ActiveGateConflict => write!(f, "conflict with active test gate"),
            ConflictReason::InvalidBaseVersion => {
                write!(f, "base_version is ahead of ledger tip_version")
            }
        }
    }
}

/// Result of checking whether a candidate [`DepCone`] can linearize cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinearizeVerdict {
    /// Safe to linearize directly (disjoint from `base_version..tip` and `active_gates`).
    Disjoint,
    /// Cannot linearize cleanly; must rebase/re-verify against the latest tip.
    Conflict {
        reason: ConflictReason,
        overlapping_paths: BTreeSet<PathBuf>,
        overlapping_symbols: BTreeSet<String>,
    },
}

impl LinearizeVerdict {
    /// True if the verdict is [`LinearizeVerdict::Disjoint`].
    pub fn is_disjoint(&self) -> bool {
        matches!(self, LinearizeVerdict::Disjoint)
    }
}

/// Version-vector ledger tracking per-path and per-symbol read/write versions
/// across accepted landings.
#[derive(Debug, Default, Clone)]
pub struct ConeLedger {
    tip_version: u64,
    path_write_versions: BTreeMap<String, u64>,
    path_read_versions: BTreeMap<String, u64>,
    symbol_write_versions: BTreeMap<String, u64>,
    symbol_read_versions: BTreeMap<String, u64>,
}

impl ConeLedger {
    /// Create a fresh ledger at `tip_version == 0`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Current monotonically increasing landing version (`0` before first landing).
    pub fn tip_version(&self) -> u64 {
        self.tip_version
    }

    /// Latest version at which `path` was written (`0` if never written).
    pub fn path_write_version(&self, path: &Path) -> u64 {
        self.path_write_versions
            .get(&normalize_path_str(path))
            .copied()
            .unwrap_or(0)
    }

    /// Latest version at which `path` was read (`0` if never read).
    pub fn path_read_version(&self, path: &Path) -> u64 {
        self.path_read_versions
            .get(&normalize_path_str(path))
            .copied()
            .unwrap_or(0)
    }

    /// Latest version at which `symbol` was written (`0` if never written).
    pub fn symbol_write_version(&self, symbol: &str) -> u64 {
        self.symbol_write_versions.get(symbol).copied().unwrap_or(0)
    }

    /// Latest version at which `symbol` was read (`0` if never read).
    pub fn symbol_read_version(&self, symbol: &str) -> u64 {
        self.symbol_read_versions.get(symbol).copied().unwrap_or(0)
    }

    /// Check whether `cone` (computed against `base_version`) can linearize
    /// cleanly alongside `active_gates` without re-running tests on tip.
    ///
    /// Returns [`LinearizeVerdict::Disjoint`] iff:
    /// 1. `base_version <= self.tip_version`,
    /// 2. No item in `cone.read ∪ cone.write` was written since `base_version`,
    /// 3. No item in `cone.write` was read or written since `base_version`, and
    /// 4. `cone` has no write-write, write-read, or read-write overlap with any
    ///    currently executing gate in `active_gates`.
    pub fn can_linearize(
        &self,
        base_version: u64,
        cone: &DepCone,
        active_gates: &[DepCone],
    ) -> LinearizeVerdict {
        if base_version > self.tip_version {
            return LinearizeVerdict::Conflict {
                reason: ConflictReason::InvalidBaseVersion,
                overlapping_paths: BTreeSet::new(),
                overlapping_symbols: BTreeSet::new(),
            };
        }

        let read_paths: BTreeSet<String> = cone
            .read_paths
            .iter()
            .map(|p| normalize_path_str(p.as_path()))
            .collect();
        let write_paths: BTreeSet<String> = cone
            .write_paths
            .iter()
            .map(|p| normalize_path_str(p.as_path()))
            .collect();

        let mut overlapping_paths: BTreeSet<PathBuf> = BTreeSet::new();
        let mut overlapping_symbols: BTreeSet<String> = BTreeSet::new();
        let mut has_ww = false;
        let mut has_rw = false;
        let mut has_write_skew = false;
        let mut has_active_gate = false;

        // 1. Write-write against landed commits in (base_version, tip_version].
        for wp in &write_paths {
            if self
                .path_write_versions
                .iter()
                .any(|(lp, &v)| v > base_version && overlap(wp, lp))
            {
                has_ww = true;
                overlapping_paths.insert(PathBuf::from(wp));
            }
        }
        for ws in &cone.write_symbols {
            if self.symbol_write_version(ws) > base_version {
                has_ww = true;
                overlapping_symbols.insert(ws.clone());
            }
        }

        // 2. Read-write (stale read) against landed writes in (base_version, tip_version].
        for rp in &read_paths {
            if self
                .path_write_versions
                .iter()
                .any(|(lp, &v)| v > base_version && overlap(rp, lp))
            {
                has_rw = true;
                overlapping_paths.insert(PathBuf::from(rp));
            }
        }
        for rs in &cone.read_symbols {
            if self.symbol_write_version(rs) > base_version {
                has_rw = true;
                overlapping_symbols.insert(rs.clone());
            }
        }

        // 3. Write-skew / anti-dependency: cone.write against landed reads in (base_version, tip_version].
        for wp in &write_paths {
            if self
                .path_read_versions
                .iter()
                .any(|(lp, &v)| v > base_version && overlap(wp, lp))
            {
                has_write_skew = true;
                overlapping_paths.insert(PathBuf::from(wp));
            }
        }
        for ws in &cone.write_symbols {
            if self.symbol_read_version(ws) > base_version {
                has_write_skew = true;
                overlapping_symbols.insert(ws.clone());
            }
        }

        // 4. Conflict against currently executing active_gates (write-write, write-read, read-write).
        for gate in active_gates {
            let gate_reads: Vec<String> = gate
                .read_paths
                .iter()
                .map(|p| normalize_path_str(p.as_path()))
                .collect();
            let gate_writes: Vec<String> = gate
                .write_paths
                .iter()
                .map(|p| normalize_path_str(p.as_path()))
                .collect();

            for wp in &write_paths {
                let hits_gate = gate_writes.iter().any(|gp| overlap(wp, gp))
                    || gate_reads.iter().any(|gp| overlap(wp, gp));
                if hits_gate {
                    has_active_gate = true;
                    overlapping_paths.insert(PathBuf::from(wp));
                }
            }
            for rp in &read_paths {
                if gate_writes.iter().any(|gp| overlap(rp, gp)) {
                    has_active_gate = true;
                    overlapping_paths.insert(PathBuf::from(rp));
                }
            }

            for ws in &cone.write_symbols {
                if gate.write_symbols.contains(ws) || gate.read_symbols.contains(ws) {
                    has_active_gate = true;
                    overlapping_symbols.insert(ws.clone());
                }
            }
            for rs in &cone.read_symbols {
                if gate.write_symbols.contains(rs) {
                    has_active_gate = true;
                    overlapping_symbols.insert(rs.clone());
                }
            }
        }

        if has_ww || has_rw || has_write_skew || has_active_gate {
            let reason = if has_ww {
                ConflictReason::WriteWrite
            } else if has_rw {
                ConflictReason::ReadWrite
            } else if has_write_skew {
                ConflictReason::WriteSkew
            } else {
                ConflictReason::ActiveGateConflict
            };
            LinearizeVerdict::Conflict {
                reason,
                overlapping_paths,
                overlapping_symbols,
            }
        } else {
            LinearizeVerdict::Disjoint
        }
    }

    /// Record an accepted landing, advancing `tip_version` by 1 and updating
    /// per-path and per-symbol read/write version vectors. Returns the new `tip_version`.
    pub fn record_landed(&mut self, cone: DepCone) -> u64 {
        self.tip_version = self.tip_version.saturating_add(1);
        let v = self.tip_version;

        for p in cone.read_paths {
            self.path_read_versions
                .insert(normalize_path_str(p.as_path()), v);
        }
        for p in cone.write_paths {
            self.path_write_versions
                .insert(normalize_path_str(p.as_path()), v);
        }
        for s in cone.read_symbols {
            self.symbol_read_versions.insert(s, v);
        }
        for s in cone.write_symbols {
            self.symbol_write_versions.insert(s, v);
        }

        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn disjoint_parallel_cones_linearize_cleanly_including_read_read_sharing() {
        let mut ledger = ConeLedger::new();
        let base = ledger.tip_version();
        assert_eq!(base, 0);

        let cone_a = DepCone::new()
            .with_read_path("src/shared.rs")
            .with_read_symbol("Shared::config")
            .with_write_path("src/alpha.rs")
            .with_write_symbol("alpha::run");

        let cone_b = DepCone::new()
            .with_read_path("src/shared.rs")
            .with_read_symbol("Shared::config")
            .with_write_path("src/beta.rs")
            .with_write_symbol("beta::run");

        // Both can execute concurrently as active gates (shared read is allowed).
        assert_eq!(
            ledger.can_linearize(base, &cone_b, std::slice::from_ref(&cone_a)),
            LinearizeVerdict::Disjoint
        );

        // Alpha lands at v1; Beta (still at base=0) still linearizes cleanly!
        let v1 = ledger.record_landed(cone_a);
        assert_eq!(v1, 1);
        assert_eq!(ledger.tip_version(), 1);
        assert_eq!(ledger.path_write_version(&p("src/alpha.rs")), 1);
        assert_eq!(ledger.path_read_version(&p("src/shared.rs")), 1);
        assert_eq!(ledger.symbol_write_version("alpha::run"), 1);
        assert_eq!(ledger.symbol_read_version("Shared::config"), 1);

        assert_eq!(
            ledger.can_linearize(base, &cone_b, &[]),
            LinearizeVerdict::Disjoint
        );
        let v2 = ledger.record_landed(cone_b);
        assert_eq!(v2, 2);
    }

    #[test]
    fn write_write_conflict_rejected_for_paths_and_symbols() {
        let mut ledger = ConeLedger::new();
        let base = ledger.tip_version();

        let landed = DepCone::new()
            .with_write_path("./src//pricing.rs")
            .with_write_symbol("pricing::total");
        let v1 = ledger.record_landed(landed);
        assert_eq!(v1, 1);

        let candidate = DepCone::new()
            .with_write_path("src/pricing.rs")
            .with_write_symbol("pricing::total");

        match ledger.can_linearize(base, &candidate, &[]) {
            LinearizeVerdict::Conflict {
                reason,
                overlapping_paths,
                overlapping_symbols,
            } => {
                assert_eq!(reason, ConflictReason::WriteWrite);
                assert!(overlapping_paths.contains(&p("src/pricing.rs")));
                assert!(overlapping_symbols.contains("pricing::total"));
            }
            LinearizeVerdict::Disjoint => panic!("expected write-write conflict"),
        }

        // Once rebased to v1, candidate is disjoint from (v1..=v1).
        assert!(ledger.can_linearize(v1, &candidate, &[]).is_disjoint());
    }

    #[test]
    fn read_write_stale_read_rejected() {
        let mut ledger = ConeLedger::new();
        let base = ledger.tip_version();

        // Worker A modifies pricing rules.
        let cone_a = DepCone::new()
            .with_write_path("src/rules.rs")
            .with_write_symbol("rules::discount");
        ledger.record_landed(cone_a);

        // Worker B read rules.rs at base=0 and wrote report.rs -> stale read!
        let cone_b = DepCone::new()
            .with_read_path("src/rules.rs")
            .with_read_symbol("rules::discount")
            .with_write_path("src/report.rs");

        match ledger.can_linearize(base, &cone_b, &[]) {
            LinearizeVerdict::Conflict {
                reason,
                overlapping_paths,
                overlapping_symbols,
            } => {
                assert_eq!(reason, ConflictReason::ReadWrite);
                assert!(overlapping_paths.contains(&p("src/rules.rs")));
                assert!(overlapping_symbols.contains("rules::discount"));
            }
            LinearizeVerdict::Disjoint => panic!("expected read-write conflict"),
        }
    }

    #[test]
    fn write_skew_anti_dependency_rejected() {
        let mut ledger = ConeLedger::new();
        let base = ledger.tip_version();

        // Worker A reads config.rs / Config::tax and writes checkout.rs.
        let cone_a = DepCone::new()
            .with_read_path("src/config.rs")
            .with_read_symbol("Config::tax")
            .with_write_path("src/checkout.rs");
        ledger.record_landed(cone_a);

        // Worker B (still at base=0) writes config.rs / Config::tax without touching checkout.rs.
        // Because A read config.rs after base=0, B's write introduces an anti-dependency / write-skew!
        let cone_b = DepCone::new()
            .with_read_path("src/other.rs")
            .with_write_path("src/config.rs")
            .with_write_symbol("Config::tax");

        match ledger.can_linearize(base, &cone_b, &[]) {
            LinearizeVerdict::Conflict {
                reason,
                overlapping_paths,
                overlapping_symbols,
            } => {
                assert_eq!(reason, ConflictReason::WriteSkew);
                assert!(overlapping_paths.contains(&p("src/config.rs")));
                assert!(overlapping_symbols.contains("Config::tax"));
            }
            LinearizeVerdict::Disjoint => panic!("expected write-skew conflict"),
        }
    }

    #[test]
    fn active_gate_conflicts_rejected_symmetrically() {
        let ledger = ConeLedger::new();
        let gate = DepCone::new()
            .with_read_path("src/config.rs")
            .with_read_symbol("Config::rate")
            .with_write_path("src/engine.rs")
            .with_write_symbol("engine::eval");

        // Candidate writes what active gate reads -> rejected.
        let writer_hits_gate_read = DepCone::new()
            .with_write_path("src/config.rs")
            .with_write_symbol("Config::rate");
        assert!(matches!(
            ledger.can_linearize(0, &writer_hits_gate_read, std::slice::from_ref(&gate)),
            LinearizeVerdict::Conflict {
                reason: ConflictReason::ActiveGateConflict,
                ..
            }
        ));

        // Candidate reads what active gate writes -> rejected.
        let reader_hits_gate_write = DepCone::new()
            .with_read_path("src/engine.rs")
            .with_write_path("src/ui.rs");
        assert!(matches!(
            ledger.can_linearize(0, &reader_hits_gate_write, std::slice::from_ref(&gate)),
            LinearizeVerdict::Conflict {
                reason: ConflictReason::ActiveGateConflict,
                ..
            }
        ));

        // Directory prefix overlap against active gate -> rejected.
        let dir_writer = DepCone::new().with_write_path("src");
        assert!(matches!(
            ledger.can_linearize(0, &dir_writer, std::slice::from_ref(&gate)),
            LinearizeVerdict::Conflict {
                reason: ConflictReason::ActiveGateConflict,
                ..
            }
        ));
    }

    #[test]
    fn invalid_future_base_version_is_rejected() {
        let ledger = ConeLedger::new();
        let cone = DepCone::new().with_write_path("src/a.rs");
        assert!(matches!(
            ledger.can_linearize(5, &cone, &[]),
            LinearizeVerdict::Conflict {
                reason: ConflictReason::InvalidBaseVersion,
                ..
            }
        ));
    }
}
