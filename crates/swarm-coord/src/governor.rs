//! Feedback-driven concurrency and host resource governor.
//!
//! Pure, deterministic state machine (`Millis` clock, zero I/O). Separates:
//! - Thinking worker concurrency (`target_workers`, drain-only scaling),
//! - Build/test execution concurrency (`target_builds`), and
//! - Self-check admission policy (`self_check_policy`).
//!
//! Uses a 4-regime AIMD controller (`Green`, `Yellow`, `Red`, `Emergency`) with
//! asymmetric dwell (10s down / 30s up, immediate on disk below hard floor),
//! explicit hysteresis bands, Vegas latency-inflation hold band when `max_builds > 1`,
//! and a hard disk/memory circuit breaker.
//!
//! Swap and OOM signals are relative, not absolute: swap pressure is the *growth* of
//! swap within a sliding window (thresholds scaled to physical RAM), so sticky-but-flat
//! swap is healthy, and only OOM kills inside a sliding window count toward `Emergency`.

use std::collections::VecDeque;

use crate::broker_queue::SelfCheckPolicy;
use crate::Millis;

/// Bytes in one GiB (`1024^3`).
pub const GIB: u64 = 1024 * 1024 * 1024;

/// Bytes in one MiB (`1024^2`).
const MIB: u64 = 1024 * 1024;

/// OOM kills inside `oom_window_ms` that escalate to `Emergency`.
const OOM_EMERGENCY_KILLS: u32 = 2;

/// Swap-growth thresholds in MiB, as a fraction of physical RAM with an absolute floor.
///
/// On a 16 GiB host the scaled values equal `fallback_mb` (`3072` / `1536` / `1024`),
/// which is also used verbatim when total RAM is unknown (`0`).
#[derive(Debug, Clone, Copy)]
struct SwapGrowthThreshold {
    ram_numer: u64,
    ram_denom: u64,
    floor_mb: u64,
    fallback_mb: u64,
}

impl SwapGrowthThreshold {
    /// `RED`: growth `> max(1536 MiB, 3/16 of RAM)`.
    const RED: Self = Self {
        ram_numer: 3,
        ram_denom: 16,
        floor_mb: 1536,
        fallback_mb: 3072,
    };
    /// `YELLOW`: growth `> max(768 MiB, 3/32 of RAM)`.
    const YELLOW: Self = Self {
        ram_numer: 3,
        ram_denom: 32,
        floor_mb: 768,
        fallback_mb: 1536,
    };
    /// Strict `GREEN`: growth `< max(512 MiB, 1/16 of RAM)`.
    const GREEN: Self = Self {
        ram_numer: 1,
        ram_denom: 16,
        floor_mb: 512,
        fallback_mb: 1024,
    };

    fn mb(self, total_ram_bytes: u64) -> u64 {
        let ram_mb = total_ram_bytes / MIB;
        if ram_mb == 0 {
            return self.fallback_mb;
        }
        (ram_mb.saturating_mul(self.ram_numer) / self.ram_denom).max(self.floor_mb)
    }
}

/// Host resource and build-latency observation passed to [`ResourceGovernor::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResourceSample {
    pub free_disk_bytes: u64,
    pub total_ram_bytes: u64,
    /// macOS `kern.memorystatus_vm_pressure_level` (`1 = NORMAL`, `2 = WARN`, `4 = CRITICAL`).
    pub macos_pressure_level: Option<u8>,
    /// Percentage (`0.0..=100.0`) of total RAM occupied by macOS compressor.
    pub compressed_pct: Option<f64>,
    /// Swap currently in use, in MiB. The governor reacts to its growth inside
    /// `GovernorConfig::swap_window_ms`, never to the absolute level.
    pub swap_used_mb: Option<u64>,
    /// Linux `MemAvailable / MemTotal * 100.0`.
    pub linux_mem_avail_pct: Option<f64>,
    /// Linux PSI `/proc/pressure/memory` `some avg10` (`0.0..=100.0`).
    pub linux_psi_some: Option<f64>,
    /// Linux PSI `/proc/pressure/memory` `full avg10` (`0.0..=100.0`).
    pub linux_psi_full: Option<f64>,
    /// 1-minute system load average.
    pub load_1m: f64,
    /// Logical CPU core count.
    pub cores: usize,
    /// Live EWMA gate duration in seconds (for Vegas latency inflation detection).
    pub gate_ewma_s: Option<f64>,
    /// Cumulative OOM kills (`exit 137`) observed during the run. The governor timestamps
    /// each increase and only counts kills inside `GovernorConfig::oom_window_ms`.
    pub oom_kills: u32,
}

impl Default for ResourceSample {
    fn default() -> Self {
        Self {
            free_disk_bytes: 50 * GIB,
            total_ram_bytes: 16 * GIB,
            macos_pressure_level: None,
            compressed_pct: None,
            swap_used_mb: None,
            linux_mem_avail_pct: None,
            linux_psi_some: None,
            linux_psi_full: None,
            load_1m: 0.0,
            cores: 4,
            gate_ewma_s: None,
            oom_kills: 0,
        }
    }
}

/// Operating health regime of the feedback governor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HealthRegime {
    Green = 0,
    Yellow = 1,
    Red = 2,
    Emergency = 3,
}

impl HealthRegime {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Green => "green",
            Self::Yellow => "yellow",
            Self::Red => "red",
            Self::Emergency => "emergency",
        }
    }
}

/// Configuration for [`ResourceGovernor`].
///
/// Unified disk thresholds are centered on `disk_floor_gb` (default `8.0` GiB):
/// - `EMERGENCY`: `< disk_floor_gb` (`< 8.0` GiB)
/// - `RED`: `< disk_floor_gb + 2.0` (`< 10.0` GiB)
/// - `YELLOW`: `< disk_floor_gb + 4.0` (`< 12.0` GiB)
/// - `GREEN`: `> disk_floor_gb + 6.0` (`> 14.0` GiB)
#[derive(Debug, Clone, PartialEq)]
pub struct GovernorConfig {
    pub disk_floor_gb: f64,
    pub min_workers: usize,
    pub max_workers: usize,
    pub initial_workers: usize,
    pub max_builds: usize,
    pub initial_builds: usize,
    pub exclusive_gate: bool,
    pub baseline_gate_s: Option<f64>,
    pub peak_build_rss_bytes: Option<u64>,
    pub default_self_check: SelfCheckPolicy,
    /// Continuous dwell time before escalating to `Red` or non-disk `Emergency` (default 10s).
    pub down_dwell_ms: Millis,
    /// Continuous dwell time before relaxing regime or stepping up concurrency (default 30s).
    pub up_dwell_ms: Millis,
    /// Minimum spacing between consecutive multiplicative decreases while in `Red` (default 15s).
    pub down_cooldown_ms: Millis,
    /// Sliding window over which swap growth is measured (default 10 min). Swap pressure is
    /// `current - lowest level seen in the window`, so swap that is high but flat ages out.
    pub swap_window_ms: Millis,
    /// Sliding window in which OOM kills count toward `Emergency` (default 10 min).
    pub oom_window_ms: Millis,
}

impl Default for GovernorConfig {
    fn default() -> Self {
        Self {
            disk_floor_gb: 8.0,
            min_workers: 1,
            max_workers: 6,
            initial_workers: 4,
            max_builds: 1,
            initial_builds: 1,
            exclusive_gate: false,
            baseline_gate_s: None,
            peak_build_rss_bytes: None,
            default_self_check: SelfCheckPolicy::Allow,
            down_dwell_ms: 10_000,
            up_dwell_ms: 30_000,
            down_cooldown_ms: 15_000,
            swap_window_ms: 600_000,
            oom_window_ms: 600_000,
        }
    }
}

impl GovernorConfig {
    pub fn emergency_disk_bytes(&self) -> u64 {
        gb_to_bytes(self.disk_floor_gb)
    }

    pub fn red_disk_bytes(&self) -> u64 {
        gb_to_bytes(self.disk_floor_gb + 2.0)
    }

    pub fn yellow_disk_bytes(&self) -> u64 {
        gb_to_bytes(self.disk_floor_gb + 4.0)
    }

    pub fn green_disk_bytes(&self) -> u64 {
        gb_to_bytes(self.disk_floor_gb + 6.0)
    }
}

fn gb_to_bytes(gb: f64) -> u64 {
    if !gb.is_finite() || gb <= 0.0 {
        return 0;
    }
    (gb * (GIB as f64)) as u64
}

/// Control decision emitted on every [`ResourceGovernor::step`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GovernorDecision {
    pub regime: HealthRegime,
    pub target_workers: usize,
    pub target_builds: usize,
    pub self_check_policy: SelfCheckPolicy,
    pub evict_disk: bool,
    pub trip_breaker: bool,
    pub reason: String,
}

/// Pure deterministic closed-loop resource governor.
#[derive(Debug, Clone)]
pub struct ResourceGovernor {
    config: GovernorConfig,
    regime: HealthRegime,
    target_workers: usize,
    target_builds: usize,
    red_since: Option<Millis>,
    emergency_since: Option<Millis>,
    pending_better: Option<Millis>,
    green_scale_since: Option<Millis>,
    last_decrease_at: Option<Millis>,
    disk_eviction_attempted: bool,
    breaker_tripped: bool,
    /// Monotonic min-deque of `(timestamp, swap MiB)` inside `swap_window_ms`; front is the
    /// lowest swap level seen in the window.
    swap_window: VecDeque<(Millis, u64)>,
    /// Swap growth (MiB) above the window low as of the latest `step`.
    swap_growth_mb: Option<u64>,
    /// Last cumulative `oom_kills` seen, to turn the counter into timestamped deltas.
    oom_seen: u32,
    /// Timestamps of OOM kills still inside `oom_window_ms`.
    oom_recent: VecDeque<Millis>,
}

impl ResourceGovernor {
    pub fn new(mut config: GovernorConfig) -> Self {
        config.min_workers = config.min_workers.max(1);
        config.max_workers = config.max_workers.max(config.min_workers);
        config.initial_workers = config
            .initial_workers
            .clamp(config.min_workers, config.max_workers);
        config.max_builds = config.max_builds.max(1);
        if config.exclusive_gate {
            config.max_builds = 1;
        }
        config.initial_builds = config.initial_builds.clamp(1, config.max_builds);

        let target_workers = config.initial_workers;
        let target_builds = config.initial_builds;
        Self {
            config,
            regime: HealthRegime::Green,
            target_workers,
            target_builds,
            red_since: None,
            emergency_since: None,
            pending_better: None,
            green_scale_since: None,
            last_decrease_at: None,
            disk_eviction_attempted: false,
            breaker_tripped: false,
            swap_window: VecDeque::new(),
            swap_growth_mb: None,
            oom_seen: 0,
            oom_recent: VecDeque::new(),
        }
    }

    pub fn regime(&self) -> HealthRegime {
        self.regime
    }

    pub fn target_workers(&self) -> usize {
        self.target_workers
    }

    pub fn target_builds(&self) -> usize {
        self.target_builds
    }

    pub fn config(&self) -> &GovernorConfig {
        &self.config
    }

    /// Advance the governor state machine by one sample at monotonic timestamp `now`.
    pub fn step(&mut self, sample: &ResourceSample, now: Millis) -> GovernorDecision {
        self.observe_swap(sample.swap_used_mb, now);
        self.observe_oom_kills(sample.oom_kills, now);
        let inflation = self.latency_inflation(sample);
        let disk_emergency = sample.free_disk_bytes < self.config.emergency_disk_bytes();
        let disk_red = sample.free_disk_bytes < self.config.red_disk_bytes();
        let (raw_regime, raw_reason) = self.classify_raw(sample, inflation);

        // Non-disk emergency dwell must advance even during disk eviction.
        let dwell_met = |since: &mut Option<Millis>, active: bool| {
            if !active {
                *since = None;
                return false;
            }
            now.saturating_sub(*since.get_or_insert(now)) >= self.config.down_dwell_ms
        };
        let emergency_ready = dwell_met(
            &mut self.emergency_since,
            raw_regime == HealthRegime::Emergency,
        );

        // 1. Immediate disk emergency bypasses down-dwell.
        if disk_emergency {
            self.regime = HealthRegime::Emergency;
            self.red_since = None;
            self.pending_better = None;
            self.green_scale_since = None;
            self.target_workers = 0;
            self.target_builds = 1;

            // First disk emergency observation triggers urgent eviction; if disk remains
            // below hard floor on a subsequent tick, trip the hard circuit breaker.
            if self.disk_eviction_attempted || emergency_ready {
                self.breaker_tripped = true;
            }
            self.disk_eviction_attempted = true;

            return GovernorDecision {
                regime: HealthRegime::Emergency,
                target_workers: 0,
                target_builds: 1,
                self_check_policy: SelfCheckPolicy::Shed,
                evict_disk: true,
                trip_breaker: self.breaker_tripped,
                reason: format!(
                    "free disk {:.2} GiB < hard floor {:.1} GiB",
                    sample.free_disk_bytes as f64 / GIB as f64,
                    self.config.disk_floor_gb
                ),
            };
        }

        // Disk is above hard floor; if it also recovered above RED floor, reset eviction flag.
        if !disk_red {
            self.disk_eviction_attempted = false;
        }

        let strict_green = self.is_strict_green(sample, inflation);

        // Apply hysteresis deadband so signals sitting between YELLOW entry and GREEN exit
        // never oscillate between Green and Yellow.
        let desired_regime = self.apply_hysteresis(sample, raw_regime, strict_green);

        // 2. Regime transitions with asymmetric dwell.
        // Emergency pressure also counts toward Red, but only continuous
        // Emergency pressure can trip the non-disk breaker.
        let red_ready = dwell_met(
            &mut self.red_since,
            desired_regime >= HealthRegime::Red && self.regime < HealthRegime::Red,
        );
        let mut entered_red = false;
        if desired_regime > self.regime {
            // Worsening direction.
            self.pending_better = None;
            self.green_scale_since = None;

            if emergency_ready {
                self.regime = HealthRegime::Emergency;
            } else if red_ready {
                self.regime = HealthRegime::Red;
                entered_red = true;
            } else if self.regime == HealthRegime::Green {
                // Hold in Yellow immediately, including while dwelling toward Red.
                self.regime = HealthRegime::Yellow;
            }
        } else if desired_regime < self.regime {
            // Improving direction: requires continuous up_dwell_ms (30s).
            let start = self.pending_better.unwrap_or(now);
            self.pending_better = Some(start);
            if now.saturating_sub(start) >= self.config.up_dwell_ms {
                let was_emergency = self.regime == HealthRegime::Emergency;
                self.regime = desired_regime;
                self.pending_better = None;
                self.breaker_tripped = false;
                if was_emergency && self.target_workers < self.config.min_workers {
                    self.target_workers = self.config.min_workers;
                }
                if self.regime == HealthRegime::Green && strict_green {
                    self.green_scale_since = Some(now);
                }
            }
        } else {
            // Holding steady in current regime.
            self.pending_better = None;
        }

        // 3. Apply concurrency actions for the active regime.
        let mut reason = raw_reason;
        match self.regime {
            HealthRegime::Emergency => {
                self.target_workers = 0;
                self.target_builds = 1;
                if emergency_ready {
                    self.breaker_tripped = true;
                }
            }
            HealthRegime::Red => {
                let cooldown_ok = self
                    .last_decrease_at
                    .is_none_or(|t| now.saturating_sub(t) >= self.config.down_cooldown_ms);
                if entered_red || cooldown_ok {
                    // Multiplicative decrease (drain-only: lowers targets without killing).
                    self.target_builds = (self.target_builds / 2).max(1);
                    let halved = self.target_workers.div_ceil(2);
                    self.target_workers = halved.max(self.config.min_workers);
                    self.last_decrease_at = Some(now);
                }
            }
            HealthRegime::Yellow => {
                // Vegas hold band: freeze targets (no scale-up, no forced scale-down).
                self.green_scale_since = None;
                if reason == "healthy" {
                    reason = "hysteresis hold".to_owned();
                }
            }
            HealthRegime::Green => {
                if strict_green {
                    let since = self.green_scale_since.unwrap_or(now);
                    self.green_scale_since = Some(since);
                    if now.saturating_sub(since) >= self.config.up_dwell_ms {
                        // Additive increase (+1 worker; +1 build if permitted & RAM safe).
                        if self.target_workers < self.config.max_workers {
                            self.target_workers += 1;
                        }
                        if self.can_scale_up_builds(sample, inflation) {
                            self.target_builds += 1;
                        }
                        self.green_scale_since = Some(now);
                    }
                } else {
                    self.green_scale_since = None;
                }
            }
        }

        let high_load_single_build = (self.config.max_builds <= 1 || self.config.exclusive_gate)
            && sample.cores > 0
            && sample.load_1m > 1.8 * (sample.cores as f64);
        let self_check_policy = match self.regime {
            HealthRegime::Emergency | HealthRegime::Red => SelfCheckPolicy::Shed,
            HealthRegime::Yellow if high_load_single_build => SelfCheckPolicy::Shed,
            HealthRegime::Yellow => self
                .config
                .default_self_check
                .strictest(SelfCheckPolicy::FastOnly),
            HealthRegime::Green => self.config.default_self_check,
        };

        GovernorDecision {
            regime: self.regime,
            target_workers: self.target_workers,
            target_builds: self.target_builds,
            self_check_policy,
            evict_disk: disk_red,
            trip_breaker: self.breaker_tripped,
            reason,
        }
    }

    /// Track swap inside the sliding window and refresh `swap_growth_mb`.
    fn observe_swap(&mut self, swap_used_mb: Option<u64>, now: Millis) {
        let window = self.config.swap_window_ms;
        while self
            .swap_window
            .front()
            .is_some_and(|&(at, _)| now.saturating_sub(at) >= window)
        {
            self.swap_window.pop_front();
        }
        let Some(swap) = swap_used_mb else {
            self.swap_growth_mb = None;
            return;
        };
        while self.swap_window.back().is_some_and(|&(_, mb)| mb >= swap) {
            self.swap_window.pop_back();
        }
        self.swap_window.push_back((now, swap));
        let low = self.swap_window.front().map_or(swap, |&(_, mb)| mb);
        self.swap_growth_mb = Some(swap.saturating_sub(low));
    }

    /// Timestamp new kills from the cumulative counter and expire those outside the window.
    fn observe_oom_kills(&mut self, oom_kills: u32, now: Millis) {
        let window = self.config.oom_window_ms;
        while self
            .oom_recent
            .front()
            .is_some_and(|&at| now.saturating_sub(at) >= window)
        {
            self.oom_recent.pop_front();
        }
        // A counter that goes backwards was reset by the caller: resync without new kills.
        let new_kills = oom_kills.saturating_sub(self.oom_seen);
        self.oom_seen = oom_kills;
        // Only the newest `OOM_EMERGENCY_KILLS` timestamps can affect the decision.
        for _ in 0..new_kills.min(OOM_EMERGENCY_KILLS) {
            if self.oom_recent.len() >= OOM_EMERGENCY_KILLS as usize {
                self.oom_recent.pop_front();
            }
            self.oom_recent.push_back(now);
        }
    }

    fn recent_oom_kills(&self) -> u32 {
        self.oom_recent.len() as u32
    }

    fn latency_inflation(&self, sample: &ResourceSample) -> Option<f64> {
        if self.config.max_builds <= 1 {
            return None;
        }
        let base = self.config.baseline_gate_s?;
        let ewma = sample.gate_ewma_s?;
        if base > 0.0 && ewma.is_finite() && ewma >= 0.0 {
            Some(ewma / base)
        } else {
            None
        }
    }

    fn classify_raw(
        &self,
        sample: &ResourceSample,
        inflation: Option<f64>,
    ) -> (HealthRegime, String) {
        // Disk emergencies are handled separately in step so they cannot mask these signals.
        if sample.macos_pressure_level.is_some_and(|p| p >= 4) {
            return (
                HealthRegime::Emergency,
                "macOS memory pressure CRITICAL (4)".to_owned(),
            );
        }
        if let Some(avail) = sample.linux_mem_avail_pct {
            if avail < 5.0 {
                return (
                    HealthRegime::Emergency,
                    format!("Linux MemAvailable {avail:.1}% < 5%"),
                );
            }
        }
        if let Some(full) = sample.linux_psi_full {
            if full > 30.0 {
                return (
                    HealthRegime::Emergency,
                    format!("Linux memory PSI full {full:.1}% > 30%"),
                );
            }
        }
        let recent_oom = self.recent_oom_kills();
        if recent_oom >= OOM_EMERGENCY_KILLS {
            return (
                HealthRegime::Emergency,
                format!(
                    "{recent_oom} OOM kills within {}s (>= {OOM_EMERGENCY_KILLS})",
                    self.config.oom_window_ms / 1000
                ),
            );
        }

        // RED signals.
        if sample.free_disk_bytes < self.config.red_disk_bytes() {
            return (
                HealthRegime::Red,
                format!(
                    "free disk {:.2} GiB < red floor {:.1} GiB",
                    sample.free_disk_bytes as f64 / GIB as f64,
                    self.config.disk_floor_gb + 2.0
                ),
            );
        }
        if sample.macos_pressure_level.is_some_and(|p| p >= 2) {
            return (
                HealthRegime::Red,
                "macOS memory pressure WARN (>= 2)".to_owned(),
            );
        }
        if let Some(growth) = self.swap_growth_mb {
            let limit = SwapGrowthThreshold::RED.mb(sample.total_ram_bytes);
            if growth > limit {
                return (HealthRegime::Red, self.swap_growth_reason(growth, limit));
            }
        }
        if let Some(comp) = sample.compressed_pct {
            if comp > 35.0 {
                return (
                    HealthRegime::Red,
                    format!("compressed RAM {comp:.1}% > 35%"),
                );
            }
        }
        if let Some(avail) = sample.linux_mem_avail_pct {
            if avail < 12.0 {
                return (
                    HealthRegime::Red,
                    format!("Linux MemAvailable {avail:.1}% < 12%"),
                );
            }
        }
        if let Some(some) = sample.linux_psi_some {
            if some > 25.0 {
                return (
                    HealthRegime::Red,
                    format!("Linux memory PSI some {some:.1}% > 25%"),
                );
            }
        }
        if let Some(inf) = inflation {
            if inf > 1.8 {
                return (
                    HealthRegime::Red,
                    format!("gate latency inflation {inf:.2}x > 1.80x"),
                );
            }
        }
        if sample.cores > 0 && sample.load_1m > 1.8 * (sample.cores as f64) {
            if self.config.max_builds <= 1 || self.config.exclusive_gate {
                // On a single-build / exclusive-gate host (e.g. Xcode + iOS Simulator),
                // one normal gate can saturate CPU load_1m on its own. Hold workers in
                // Yellow and shed worker self-checks rather than entering Red and
                // halving LLM-bound workers; memory/swap/disk pressure still trips Red.
                return (
                    HealthRegime::Yellow,
                    format!(
                        "load {:.2} > 1.8x cores ({}; single-build hold)",
                        sample.load_1m, sample.cores
                    ),
                );
            }
            return (
                HealthRegime::Red,
                format!("load {:.2} > 1.8x cores ({})", sample.load_1m, sample.cores),
            );
        }

        // YELLOW signals.
        if sample.free_disk_bytes < self.config.yellow_disk_bytes() {
            return (
                HealthRegime::Yellow,
                format!(
                    "free disk {:.2} GiB < yellow floor {:.1} GiB",
                    sample.free_disk_bytes as f64 / GIB as f64,
                    self.config.disk_floor_gb + 4.0
                ),
            );
        }
        if let Some(comp) = sample.compressed_pct {
            if comp > 22.0 {
                return (
                    HealthRegime::Yellow,
                    format!("compressed RAM {comp:.1}% > 22%"),
                );
            }
        }
        if let Some(growth) = self.swap_growth_mb {
            let limit = SwapGrowthThreshold::YELLOW.mb(sample.total_ram_bytes);
            if growth > limit {
                return (HealthRegime::Yellow, self.swap_growth_reason(growth, limit));
            }
        }
        if let Some(avail) = sample.linux_mem_avail_pct {
            if avail < 20.0 {
                return (
                    HealthRegime::Yellow,
                    format!("Linux MemAvailable {avail:.1}% < 20%"),
                );
            }
        }
        if let Some(some) = sample.linux_psi_some {
            if some > 10.0 {
                return (
                    HealthRegime::Yellow,
                    format!("Linux memory PSI some {some:.1}% > 10%"),
                );
            }
        }
        if let Some(inf) = inflation {
            if inf >= 1.35 {
                return (
                    HealthRegime::Yellow,
                    format!("gate latency inflation {inf:.2}x >= 1.35x (Vegas hold)"),
                );
            }
        }
        if sample.cores > 0 && sample.load_1m > 1.25 * (sample.cores as f64) {
            return (
                HealthRegime::Yellow,
                format!(
                    "load {:.2} > 1.25x cores ({})",
                    sample.load_1m, sample.cores
                ),
            );
        }

        (HealthRegime::Green, "healthy".to_owned())
    }

    fn swap_growth_reason(&self, growth_mb: u64, limit_mb: u64) -> String {
        format!(
            "swap grew {growth_mb} MiB within {}s > {limit_mb} MiB",
            self.config.swap_window_ms / 1000
        )
    }

    /// Strict green recovery criteria (explicit hysteresis gap above Yellow thresholds).
    fn is_strict_green(&self, sample: &ResourceSample, inflation: Option<f64>) -> bool {
        let swap_green_mb = SwapGrowthThreshold::GREEN.mb(sample.total_ram_bytes);
        sample.free_disk_bytes > self.config.green_disk_bytes()
            && sample.macos_pressure_level.is_none_or(|p| p <= 1)
            && sample.compressed_pct.is_none_or(|c| c < 18.0)
            && self.swap_growth_mb.is_none_or(|g| g < swap_green_mb)
            && sample.linux_mem_avail_pct.is_none_or(|p| p > 25.0)
            && sample.linux_psi_some.is_none_or(|p| p < 5.0)
            && sample.linux_psi_full.is_none_or(|p| p < 5.0)
            && (sample.cores == 0 || sample.load_1m < 0.9 * (sample.cores as f64))
            && inflation.is_none_or(|inf| inf < 1.2)
            && self.recent_oom_kills() < OOM_EMERGENCY_KILLS
    }

    fn apply_hysteresis(
        &self,
        sample: &ResourceSample,
        raw: HealthRegime,
        strict_green: bool,
    ) -> HealthRegime {
        // Emergency requires disk >= red_disk_bytes (floor + 2 GB) and pressure <= 2 to exit.
        if self.regime == HealthRegime::Emergency {
            let can_exit_emergency = sample.free_disk_bytes >= self.config.red_disk_bytes()
                && sample.macos_pressure_level.is_none_or(|p| p <= 2)
                && self.recent_oom_kills() < OOM_EMERGENCY_KILLS
                && raw < HealthRegime::Emergency;
            if !can_exit_emergency {
                return HealthRegime::Emergency;
            }
        }
        // When currently degraded (>= Yellow), require strict_green to recover to Green.
        if self.regime >= HealthRegime::Yellow && raw == HealthRegime::Green && !strict_green {
            return HealthRegime::Yellow;
        }
        raw
    }

    fn can_scale_up_builds(&self, sample: &ResourceSample, inflation: Option<f64>) -> bool {
        if self.config.exclusive_gate || self.target_builds >= self.config.max_builds {
            return false;
        }
        if inflation.is_some_and(|inf| inf >= 1.15) {
            return false;
        }
        if let Some(peak_rss) = self.config.peak_build_rss_bytes {
            if sample.total_ram_bytes > 0 {
                let projected = (peak_rss as f64) * ((self.target_builds + 1) as f64);
                if projected >= 0.70 * (sample.total_ram_bytes as f64) {
                    return false;
                }
            }
        }
        true
    }
}

/// Unified compiler-daemon and per-build CPU quota allocation plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuQuotaPlan {
    pub total_cores: usize,
    pub daemon_reserved_cores: usize,
    pub active_builds: usize,
    pub allocated_threads: usize,
}

/// Divide CPU cores across active build leases while reserving headroom for
/// resident compiler daemons (`sccache`, `rust-analyzer`, `swift-frontend`).
pub fn compute_cpu_quota(
    total_cores: usize,
    active_builds: usize,
    daemon_active: bool,
) -> CpuQuotaPlan {
    let cores = total_cores.max(1);
    let builds = active_builds.max(1);
    let daemon_reserved_cores = if daemon_active && cores >= 6 {
        (cores / 6).clamp(1, 2)
    } else {
        0
    };
    let available = cores.saturating_sub(daemon_reserved_cores).max(1);
    let allocated_threads = (available / builds).max(1);
    CpuQuotaPlan {
        total_cores: cores,
        daemon_reserved_cores,
        active_builds: builds,
        allocated_threads,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy() -> ResourceSample {
        ResourceSample {
            free_disk_bytes: 20 * GIB,
            total_ram_bytes: 16 * GIB,
            macos_pressure_level: Some(1),
            compressed_pct: Some(10.0),
            swap_used_mb: Some(256),
            load_1m: 2.0,
            cores: 8,
            ..ResourceSample::default()
        }
    }

    #[test]
    fn unified_disk_thresholds_and_hysteresis() {
        let cfg = GovernorConfig::default();
        assert_eq!(cfg.disk_floor_gb, 8.0);
        assert_eq!(cfg.emergency_disk_bytes(), 8 * GIB);
        assert_eq!(cfg.red_disk_bytes(), 10 * GIB);
        assert_eq!(cfg.yellow_disk_bytes(), 12 * GIB);
        assert_eq!(cfg.green_disk_bytes(), 14 * GIB);

        let mut gov = ResourceGovernor::new(cfg);

        // 13 GB is above YELLOW entry (12 GB) -> stays Green while already Green.
        let mut s = healthy();
        s.free_disk_bytes = 13 * GIB;
        let d = gov.step(&s, 0);
        assert_eq!(d.regime, HealthRegime::Green);

        // Drop to 11.5 GB (< 12 GB) -> immediately enters Yellow (1 tick).
        s.free_disk_bytes = (11.5 * GIB as f64) as u64;
        let d = gov.step(&s, 5_000);
        assert_eq!(d.regime, HealthRegime::Yellow);

        // Recover to 13 GB (in hysteresis band [12, 14]) -> stays Yellow even after 60s!
        s.free_disk_bytes = 13 * GIB;
        assert_eq!(gov.step(&s, 40_000).regime, HealthRegime::Yellow);
        assert_eq!(gov.step(&s, 80_000).regime, HealthRegime::Yellow);

        // Recover to 15 GB (> 14 GB) -> requires 30s continuous up-dwell to return to Green.
        s.free_disk_bytes = 15 * GIB;
        assert_eq!(gov.step(&s, 85_000).regime, HealthRegime::Yellow);
        assert_eq!(gov.step(&s, 110_000).regime, HealthRegime::Yellow);
        let d = gov.step(&s, 115_000);
        assert_eq!(d.regime, HealthRegime::Green);
    }

    #[test]
    fn immediate_disk_emergency_evicts_then_trips_breaker() {
        let mut gov = ResourceGovernor::new(GovernorConfig::default());

        let mut s = healthy();
        s.free_disk_bytes = 7 * GIB; // < 8 GiB hard floor

        // Immediate Emergency on first tick (0ms dwell), requests eviction before tripping breaker.
        let d1 = gov.step(&s, 1_000);
        assert_eq!(d1.regime, HealthRegime::Emergency);
        assert_eq!(d1.target_workers, 0);
        assert_eq!(d1.target_builds, 1);
        assert_eq!(d1.self_check_policy, SelfCheckPolicy::Shed);
        assert!(d1.evict_disk);
        assert!(!d1.trip_breaker);

        // Still below hard floor on next tick -> trips hard circuit breaker!
        let d2 = gov.step(&s, 6_000);
        assert_eq!(d2.regime, HealthRegime::Emergency);
        assert!(d2.evict_disk);
        assert!(d2.trip_breaker);

        // Disk recovers to 9 GB (still < red floor 10 GB) -> cannot exit Emergency yet.
        s.free_disk_bytes = 9 * GIB;
        let d3 = gov.step(&s, 50_000);
        assert_eq!(d3.regime, HealthRegime::Emergency);

        // Disk recovers to 15 GB (> green floor 14 GB) -> recovers after 30s dwell.
        s.free_disk_bytes = 15 * GIB;
        assert_eq!(gov.step(&s, 60_000).regime, HealthRegime::Emergency);
        let d4 = gov.step(&s, 90_000);
        assert_eq!(d4.regime, HealthRegime::Green);
        assert!(!d4.trip_breaker);
        assert!(d4.target_workers >= 1);
    }

    #[test]
    fn asymmetric_dwell_and_multiplicative_decrease_in_red() {
        let mut gov = ResourceGovernor::new(GovernorConfig {
            min_workers: 1,
            max_workers: 8,
            initial_workers: 6,
            max_builds: 4,
            initial_builds: 4,
            ..GovernorConfig::default()
        });

        let mut s = healthy();
        s.macos_pressure_level = Some(2); // RED signal

        // At t=0: dwells in Yellow first (not yet 10s).
        let d0 = gov.step(&s, 0);
        assert_eq!(d0.regime, HealthRegime::Yellow);
        assert_eq!(d0.target_workers, 6);
        assert_eq!(d0.target_builds, 4);

        // At t=5s: still dwelling.
        let d1 = gov.step(&s, 5_000);
        assert_eq!(d1.regime, HealthRegime::Yellow);

        // At t=10s: enters RED -> multiplicative decrease (6->3 workers, 4->2 builds).
        let d2 = gov.step(&s, 10_000);
        assert_eq!(d2.regime, HealthRegime::Red);
        assert_eq!(d2.target_workers, 3);
        assert_eq!(d2.target_builds, 2);
        assert_eq!(d2.self_check_policy, SelfCheckPolicy::Shed);

        // At t=15s (< 15s cooldown): does not halve again yet.
        let d3 = gov.step(&s, 15_000);
        assert_eq!(d3.target_workers, 3);
        assert_eq!(d3.target_builds, 2);

        // At t=25s (>= 15s cooldown): halves again (3->2 workers, 2->1 build).
        let d4 = gov.step(&s, 25_000);
        assert_eq!(d4.target_workers, 2);
        assert_eq!(d4.target_builds, 1);
    }

    #[test]
    fn brief_emergency_preserves_red_dwell() {
        let mut gov = ResourceGovernor::new(GovernorConfig {
            initial_workers: 6,
            initial_builds: 4,
            max_builds: 4,
            ..GovernorConfig::default()
        });
        let mut s = ResourceSample::default();
        for (now, available) in [(0, 8.0), (5_000, 4.0)] {
            s.linux_mem_avail_pct = Some(available);
            assert_eq!(gov.step(&s, now).regime, HealthRegime::Yellow);
        }
        s.linux_mem_avail_pct = Some(8.0);
        let d = gov.step(&s, 10_000);
        assert_eq!(d.regime, HealthRegime::Red);
        assert_eq!((d.target_workers, d.target_builds), (3, 2));
    }

    #[test]
    fn emergency_dwell_starts_at_emergency_and_continues_through_red_entry() {
        let mut gov = ResourceGovernor::new(GovernorConfig::default());
        let mut s = ResourceSample {
            linux_mem_avail_pct: Some(8.0),
            ..ResourceSample::default()
        };
        assert_eq!(gov.step(&s, 0).regime, HealthRegime::Yellow);
        s.linux_mem_avail_pct = Some(4.0);
        assert_eq!(gov.step(&s, 5_000).regime, HealthRegime::Yellow);
        let red = gov.step(&s, 10_000);
        assert_eq!(red.regime, HealthRegime::Red);
        assert!(!red.trip_breaker);
        let emergency = gov.step(&s, 15_000);
        assert_eq!(emergency.regime, HealthRegime::Emergency);
        assert!(emergency.trip_breaker);
    }

    #[test]
    fn vegas_latency_inflation_applies_only_when_max_builds_gt_1() {
        // When max_builds == 1, high gate latency does NOT trigger Vegas Yellow/Red.
        let mut gov1 = ResourceGovernor::new(GovernorConfig {
            max_builds: 1,
            baseline_gate_s: Some(10.0),
            ..GovernorConfig::default()
        });
        let mut s = healthy();
        s.gate_ewma_s = Some(25.0); // 2.5x baseline
        assert_eq!(gov1.step(&s, 0).regime, HealthRegime::Green);
        assert_eq!(gov1.step(&s, 15_000).regime, HealthRegime::Green);

        // When max_builds > 1, 1.5x enters Vegas Yellow hold band, and 2.0x enters Red after 10s.
        let mut gov2 = ResourceGovernor::new(GovernorConfig {
            max_builds: 3,
            initial_builds: 2,
            baseline_gate_s: Some(10.0),
            ..GovernorConfig::default()
        });
        s.gate_ewma_s = Some(15.0); // 1.5x -> Yellow hold
        let dy = gov2.step(&s, 0);
        assert_eq!(dy.regime, HealthRegime::Yellow);
        assert_eq!(dy.target_builds, 2);

        s.gate_ewma_s = Some(20.0); // 2.0x -> Red after 10s dwell
        assert_eq!(gov2.step(&s, 1_000).regime, HealthRegime::Yellow);
        let dr = gov2.step(&s, 11_000);
        assert_eq!(dr.regime, HealthRegime::Red);
        assert_eq!(dr.target_builds, 1);
    }

    #[test]
    fn additive_scale_up_respects_ram_and_exclusive_gate() {
        let mut gov = ResourceGovernor::new(GovernorConfig {
            min_workers: 1,
            max_workers: 6,
            initial_workers: 2,
            max_builds: 3,
            initial_builds: 1,
            exclusive_gate: false,
            peak_build_rss_bytes: Some(4 * GIB),
            ..GovernorConfig::default()
        });
        let s = healthy(); // 16 GiB RAM -> 70% = 11.2 GiB -> 2 builds (8 GiB) fits, 3 builds (12 GiB) does not.
        assert_eq!(gov.step(&s, 0).target_workers, 2);
        assert_eq!(gov.step(&s, 29_000).target_workers, 2);

        // After 30s continuous green -> +1 worker (3), +1 build (2).
        let d1 = gov.step(&s, 30_000);
        assert_eq!(d1.target_workers, 3);
        assert_eq!(d1.target_builds, 2);

        // After another 30s -> +1 worker (4), build stays at 2 because 3 * 4 GiB >= 70% * 16 GiB.
        let d2 = gov.step(&s, 60_000);
        assert_eq!(d2.target_workers, 4);
        assert_eq!(d2.target_builds, 2);
    }

    #[test]
    fn linux_mem_avail_and_psi_regimes_with_hysteresis() {
        let mut gov = ResourceGovernor::new(GovernorConfig::default());
        let mut s = ResourceSample {
            free_disk_bytes: 30 * GIB,
            total_ram_bytes: 16 * GIB,
            linux_mem_avail_pct: Some(18.0), // < 20% -> Yellow
            linux_psi_some: Some(2.0),
            linux_psi_full: Some(0.0),
            load_1m: 1.0,
            cores: 8,
            ..ResourceSample::default()
        };
        assert_eq!(gov.step(&s, 0).regime, HealthRegime::Yellow);

        // 22% is in the hysteresis band [20%, 25%] -> stays Yellow.
        s.linux_mem_avail_pct = Some(22.0);
        assert_eq!(gov.step(&s, 40_000).regime, HealthRegime::Yellow);

        // PSI some > 25% -> Red after 10s dwell.
        s.linux_psi_some = Some(28.0);
        assert_eq!(gov.step(&s, 45_000).regime, HealthRegime::Yellow);
        assert_eq!(gov.step(&s, 55_000).regime, HealthRegime::Red);

        // Full recovery (> 25% avail, < 5% PSI) -> Green after 30s dwell.
        s.linux_mem_avail_pct = Some(30.0);
        s.linux_psi_some = Some(1.0);
        assert_eq!(gov.step(&s, 60_000).regime, HealthRegime::Red);
        assert_eq!(gov.step(&s, 90_000).regime, HealthRegime::Green);
    }

    #[test]
    fn disk_eviction_does_not_interrupt_memory_emergency_dwell() {
        let mut gov = ResourceGovernor::new(GovernorConfig::default());
        let mut s = healthy();
        s.linux_mem_avail_pct = Some(3.0);
        assert!(!gov.step(&s, 0).trip_breaker);

        s.free_disk_bytes = 7 * GIB;
        let eviction = gov.step(&s, 5_000);
        assert!(eviction.evict_disk);
        assert!(!eviction.trip_breaker);

        s.free_disk_bytes = 50 * GIB;
        assert!(!gov.step(&s, 6_000).trip_breaker);
        let decision = gov.step(&s, 10_000);
        assert_eq!(decision.regime, HealthRegime::Emergency);
        assert!(decision.trip_breaker);
    }

    #[test]
    fn memory_breaker_can_trip_on_first_disk_eviction() {
        let mut gov = ResourceGovernor::new(GovernorConfig::default());
        let mut s = healthy();
        s.macos_pressure_level = Some(4);
        assert!(!gov.step(&s, 0).trip_breaker);

        s.free_disk_bytes = 7 * GIB;
        let decision = gov.step(&s, 10_000);
        assert!(decision.evict_disk);
        assert!(decision.trip_breaker);
    }

    #[test]
    fn memory_emergency_trips_breaker_after_disk_recovers() {
        let mut gov = ResourceGovernor::new(GovernorConfig::default());
        let mut s = healthy();
        s.free_disk_bytes = 7 * GIB;
        assert!(!gov.step(&s, 0).trip_breaker);

        s.free_disk_bytes = 50 * GIB;
        s.linux_mem_avail_pct = Some(3.0);
        assert!(!gov.step(&s, 1_000).trip_breaker);
        assert!(!gov.step(&s, 10_999).trip_breaker);
        let decision = gov.step(&s, 11_000);
        assert_eq!(decision.regime, HealthRegime::Emergency);
        assert!(decision.trip_breaker);
    }

    #[test]
    fn disk_hysteresis_hold_does_not_count_toward_emergency_dwell() {
        let mut gov = ResourceGovernor::new(GovernorConfig::default());
        let mut s = healthy();
        s.free_disk_bytes = 7 * GIB;
        assert!(!gov.step(&s, 0).trip_breaker);

        s.free_disk_bytes = 9 * GIB;
        assert!(!gov.step(&s, 1_000).trip_breaker);
        let held = gov.step(&s, 11_000);
        assert_eq!(held.regime, HealthRegime::Emergency);
        assert!(!held.trip_breaker);
    }

    #[test]
    fn non_disk_emergency_trips_breaker_after_down_dwell() {
        let mut gov = ResourceGovernor::new(GovernorConfig::default());
        let mut s = healthy();
        s.oom_kills = 2;

        let d0 = gov.step(&s, 0);
        assert_eq!(d0.regime, HealthRegime::Yellow);
        assert!(!d0.trip_breaker);

        let d1 = gov.step(&s, 10_000);
        assert_eq!(d1.regime, HealthRegime::Emergency);
        assert_eq!(d1.target_workers, 0);
        assert!(d1.trip_breaker);
    }

    #[test]
    fn sticky_high_but_flat_swap_stays_green_and_scales_up() {
        let mut gov = ResourceGovernor::new(GovernorConfig {
            max_workers: 6,
            initial_workers: 2,
            ..GovernorConfig::default()
        });
        // 4 GiB of pre-existing swap: above every legacy absolute threshold, but flat.
        let mut s = healthy();
        s.swap_used_mb = Some(4096);

        let d0 = gov.step(&s, 0);
        assert_eq!(d0.regime, HealthRegime::Green);
        assert_eq!(d0.reason, "healthy");
        assert_eq!(d0.self_check_policy, SelfCheckPolicy::Allow);
        assert_eq!(gov.step(&s, 15_000).target_workers, 2);

        // Strict green holds, so additive increase still fires after the 30s up-dwell.
        let d1 = gov.step(&s, 30_000);
        assert_eq!(d1.regime, HealthRegime::Green);
        assert_eq!(d1.target_workers, 3);

        // Small jitter below the strict-green growth band does not block scale-up either.
        s.swap_used_mb = Some(4096 + 200);
        let d2 = gov.step(&s, 60_000);
        assert_eq!(d2.regime, HealthRegime::Green);
        assert_eq!(d2.target_workers, 4);
    }

    #[test]
    fn swap_growth_trips_yellow_then_red() {
        let mut gov = ResourceGovernor::new(GovernorConfig {
            max_workers: 8,
            initial_workers: 6,
            ..GovernorConfig::default()
        });
        // 16 GiB RAM -> yellow > 1536 MiB growth, red > 3072 MiB growth.
        let mut s = healthy();
        s.swap_used_mb = Some(2048);
        assert_eq!(gov.step(&s, 0).regime, HealthRegime::Green);

        // +1536 MiB is exactly the yellow limit (strictly-greater comparison) -> still Green.
        s.swap_used_mb = Some(2048 + 1536);
        assert_eq!(gov.step(&s, 5_000).regime, HealthRegime::Green);

        // +1600 MiB -> Yellow in one tick.
        s.swap_used_mb = Some(2048 + 1600);
        let dy = gov.step(&s, 10_000);
        assert_eq!(dy.regime, HealthRegime::Yellow);
        assert!(dy.reason.contains("swap grew 1600 MiB"), "{}", dy.reason);
        assert_eq!(dy.target_workers, 6);

        // +3200 MiB -> Red after the 10s down-dwell, with multiplicative decrease.
        s.swap_used_mb = Some(2048 + 3200);
        assert_eq!(gov.step(&s, 15_000).regime, HealthRegime::Yellow);
        let dr = gov.step(&s, 25_000);
        assert_eq!(dr.regime, HealthRegime::Red);
        assert_eq!(dr.target_workers, 3);
        assert_eq!(dr.self_check_policy, SelfCheckPolicy::Shed);
        assert!(dr.reason.contains("> 3072 MiB"), "{}", dr.reason);
    }

    #[test]
    fn swap_growth_ages_out_of_window_once_flat() {
        let mut gov = ResourceGovernor::new(GovernorConfig::default());
        let mut s = healthy();
        s.swap_used_mb = Some(1024);
        assert_eq!(gov.step(&s, 0).regime, HealthRegime::Green);

        // +4 GiB spike -> Red after dwell, and it stays Red while the low is in the window.
        s.swap_used_mb = Some(1024 + 4096);
        assert_eq!(gov.step(&s, 60_000).regime, HealthRegime::Yellow);
        assert_eq!(gov.step(&s, 70_000).regime, HealthRegime::Red);
        assert_eq!(gov.step(&s, 599_999).regime, HealthRegime::Red);

        // The pre-spike low leaves the 10 min window: flat swap is healthy again and the
        // regime recovers after the 30s up-dwell.
        assert_eq!(gov.step(&s, 600_000).regime, HealthRegime::Red);
        let d = gov.step(&s, 630_000);
        assert_eq!(d.regime, HealthRegime::Green);
        assert_eq!(d.reason, "healthy");

        // Swap that drops and climbs back inside one window counts as growth from the dip.
        s.swap_used_mb = Some(1024);
        assert_eq!(gov.step(&s, 640_000).regime, HealthRegime::Green);
        s.swap_used_mb = Some(1024 + 2000);
        assert_eq!(gov.step(&s, 650_000).regime, HealthRegime::Yellow);
    }

    #[test]
    fn swap_growth_thresholds_scale_with_ram() {
        assert_eq!(SwapGrowthThreshold::RED.mb(16 * GIB), 3072);
        assert_eq!(SwapGrowthThreshold::YELLOW.mb(16 * GIB), 1536);
        assert_eq!(SwapGrowthThreshold::GREEN.mb(16 * GIB), 1024);
        assert_eq!(SwapGrowthThreshold::RED.mb(64 * GIB), 12_288);
        assert_eq!(SwapGrowthThreshold::YELLOW.mb(64 * GIB), 6144);
        assert_eq!(SwapGrowthThreshold::GREEN.mb(64 * GIB), 4096);
        // Small hosts clamp to the absolute floor.
        assert_eq!(SwapGrowthThreshold::RED.mb(4 * GIB), 1536);
        assert_eq!(SwapGrowthThreshold::YELLOW.mb(4 * GIB), 768);
        assert_eq!(SwapGrowthThreshold::GREEN.mb(4 * GIB), 512);
        // Unknown RAM keeps the legacy absolute numbers.
        assert_eq!(SwapGrowthThreshold::RED.mb(0), 3072);
        assert_eq!(SwapGrowthThreshold::YELLOW.mb(0), 1536);
        assert_eq!(SwapGrowthThreshold::GREEN.mb(0), 1024);

        // The same +4 GiB of growth is Red on 16 GiB but still Green on 64 GiB
        // (below the 6144 MiB yellow limit there).
        let regime_after_growth = |total_ram_bytes: u64| {
            let mut gov = ResourceGovernor::new(GovernorConfig::default());
            let mut s = healthy();
            s.total_ram_bytes = total_ram_bytes;
            s.swap_used_mb = Some(500);
            gov.step(&s, 0);
            s.swap_used_mb = Some(500 + 4096);
            gov.step(&s, 5_000);
            gov.step(&s, 15_000).regime
        };
        assert_eq!(regime_after_growth(16 * GIB), HealthRegime::Red);
        assert_eq!(regime_after_growth(64 * GIB), HealthRegime::Green);
        // 8 GiB host: red limit is the 1536 MiB floor, so +4 GiB is Red too.
        assert_eq!(regime_after_growth(8 * GIB), HealthRegime::Red);

        // Past the 64 GiB yellow limit it holds in Yellow.
        let mut gov = ResourceGovernor::new(GovernorConfig::default());
        let mut s = healthy();
        s.total_ram_bytes = 64 * GIB;
        s.swap_used_mb = Some(500);
        gov.step(&s, 0);
        s.swap_used_mb = Some(500 + 6145);
        assert_eq!(gov.step(&s, 5_000).regime, HealthRegime::Yellow);
        assert_eq!(gov.step(&s, 15_000).regime, HealthRegime::Yellow);
    }

    #[test]
    fn two_oom_kills_inside_window_trip_emergency() {
        let mut gov = ResourceGovernor::new(GovernorConfig::default());
        let mut s = healthy();

        // One kill alone never escalates.
        s.oom_kills = 1;
        assert_eq!(gov.step(&s, 100_000).regime, HealthRegime::Green);
        assert_eq!(gov.step(&s, 200_000).regime, HealthRegime::Green);

        // Second kill 5 min after the first (inside the 10 min window) -> Emergency after
        // the down-dwell, and the breaker trips as before.
        s.oom_kills = 2;
        let d0 = gov.step(&s, 400_000);
        assert_eq!(d0.regime, HealthRegime::Yellow);
        assert!(!d0.trip_breaker);
        let d1 = gov.step(&s, 410_000);
        assert_eq!(d1.regime, HealthRegime::Emergency);
        assert_eq!(d1.target_workers, 0);
        assert!(d1.trip_breaker);
        assert!(
            d1.reason.contains("2 OOM kills within 600s"),
            "{}",
            d1.reason
        );
    }

    #[test]
    fn oom_kills_decay_and_emergency_unlatches_after_window() {
        let mut gov = ResourceGovernor::new(GovernorConfig {
            initial_workers: 4,
            ..GovernorConfig::default()
        });
        let mut s = healthy();

        // Two kills far apart (> 10 min) never count together: the cumulative counter
        // reads 2, but only one kill is inside the window at any time.
        s.oom_kills = 1;
        assert_eq!(gov.step(&s, 0).regime, HealthRegime::Green);
        s.oom_kills = 2;
        assert_eq!(gov.step(&s, 700_000).regime, HealthRegime::Green);
        let d = gov.step(&s, 710_000);
        assert_eq!(d.regime, HealthRegime::Green);
        assert!(!d.trip_breaker);

        // A third kill 100s after the second -> two inside the window -> Emergency.
        s.oom_kills = 3;
        assert_eq!(gov.step(&s, 800_000).regime, HealthRegime::Yellow);
        let de = gov.step(&s, 810_000);
        assert_eq!(de.regime, HealthRegime::Emergency);
        assert!(de.trip_breaker);

        // The counter stays at 3 forever, yet Emergency holds only while both kills are
        // inside the window (the older one, from t=700s, expires at t=1300s).
        assert_eq!(gov.step(&s, 1_299_999).regime, HealthRegime::Emergency);
        assert_eq!(gov.step(&s, 1_300_000).regime, HealthRegime::Emergency);
        // ...then the regime recovers after the 30s up-dwell and the breaker resets.
        let dg = gov.step(&s, 1_330_000);
        assert_eq!(dg.regime, HealthRegime::Green);
        assert!(!dg.trip_breaker);
        assert_eq!(dg.target_workers, 1);
        assert_eq!(dg.reason, "healthy");
    }

    #[test]
    fn single_build_cpu_load_spike_holds_workers_and_sheds_self_checks() {
        let mut gov = ResourceGovernor::new(GovernorConfig {
            min_workers: 1,
            max_workers: 4,
            initial_workers: 4,
            max_builds: 1,
            initial_builds: 1,
            exclusive_gate: true,
            default_self_check: SelfCheckPolicy::FastOnly,
            ..GovernorConfig::default()
        });

        // Simulate a single `xcodebuild` spiking load_1m to 54 on 10 cores with healthy RAM/disk.
        let mut s = healthy();
        s.cores = 10;
        s.load_1m = 54.0;

        let d0 = gov.step(&s, 0);
        assert_eq!(d0.regime, HealthRegime::Yellow);
        assert_eq!(d0.target_workers, 4);
        assert_eq!(d0.target_builds, 1);
        assert_eq!(d0.self_check_policy, SelfCheckPolicy::Shed);

        // Even well past down_dwell_ms (10s), workers stay at 4 (not cut to 2 -> 1).
        let d1 = gov.step(&s, 30_000);
        assert_eq!(d1.regime, HealthRegime::Yellow);
        assert_eq!(d1.target_workers, 4);
        assert_eq!(d1.self_check_policy, SelfCheckPolicy::Shed);

        // Real memory pressure still escalates to Red and halves workers.
        s.macos_pressure_level = Some(2);
        let _ = gov.step(&s, 35_000);
        let d2 = gov.step(&s, 46_000);
        assert_eq!(d2.regime, HealthRegime::Red);
        assert_eq!(d2.target_workers, 2);
    }

    #[test]
    fn multi_build_cpu_load_spike_enters_red_and_throttles_both() {
        let mut gov = ResourceGovernor::new(GovernorConfig {
            min_workers: 1,
            max_workers: 6,
            initial_workers: 6,
            max_builds: 4,
            initial_builds: 4,
            exclusive_gate: false,
            ..GovernorConfig::default()
        });
        let mut s = healthy();
        s.cores = 8;
        s.load_1m = 20.0; // > 1.8 * 8 = 14.4

        assert_eq!(gov.step(&s, 0).regime, HealthRegime::Yellow);
        let dr = gov.step(&s, 11_000);
        assert_eq!(dr.regime, HealthRegime::Red);
        assert_eq!(dr.target_workers, 3);
        assert_eq!(dr.target_builds, 2);
    }
}
