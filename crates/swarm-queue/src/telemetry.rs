//! Zero-dependency host resource telemetry for macOS and Linux.
//!
//! Probes disk free space (`df -kP`), RAM/swap/memory pressure, and load average
//! using only `std` and standard OS utilities (`/proc/*` on Linux with zero forks;
//! `sysctl` + `vm_stat` on macOS). Every probe fails gracefully to safe fallback
//! values and never panics.

use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

use swarm_coord::{ResourceSample, GIB};

/// Fallback free disk reported only if every `df -kP` probe fails.
const FALLBACK_DISK_BYTES: u64 = 32 * GIB;
/// Fallback RAM reported only if OS RAM probe fails.
const FALLBACK_RAM_BYTES: u64 = 16 * GIB;

/// Sample host disk, RAM, swap, pressure, and CPU load across `watch_dirs`.
///
/// Disk free space is the minimum available bytes across all `watch_dirs` that
/// respond to `df -kP` (falling back to `.` when `watch_dirs` is empty).
/// Never panics even when OS probes fail or are unavailable.
pub fn sample_host(watch_dirs: &[&Path]) -> ResourceSample {
    let cores = thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    let free_disk_bytes = sample_min_free_disk(watch_dirs).unwrap_or(FALLBACK_DISK_BYTES);

    let mut sample = ResourceSample {
        free_disk_bytes,
        total_ram_bytes: FALLBACK_RAM_BYTES,
        macos_pressure_level: None,
        compressed_pct: None,
        swap_used_mb: None,
        linux_mem_avail_pct: None,
        linux_psi_some: None,
        linux_psi_full: None,
        load_1m: 0.0,
        cores,
        gate_ewma_s: None,
        oom_kills: 0,
    };

    #[cfg(target_os = "macos")]
    populate_macos(&mut sample);

    #[cfg(target_os = "linux")]
    populate_linux(&mut sample);

    sample
}

/// Probe `df -kP` across `watch_dirs` and return the minimum available bytes.
fn sample_min_free_disk(watch_dirs: &[&Path]) -> Option<u64> {
    let fallback_dot = [Path::new(".")];
    let dirs: &[&Path] = if watch_dirs.is_empty() {
        &fallback_dot
    } else {
        watch_dirs
    };
    let mut min_bytes: Option<u64> = None;
    for dir in dirs {
        if let Some(avail) = df_avail_bytes(dir) {
            min_bytes = Some(min_bytes.map_or(avail, |cur| cur.min(avail)));
        }
    }
    min_bytes
}

fn df_avail_bytes(dir: &Path) -> Option<u64> {
    let output = Command::new("df")
        .arg("-kP")
        .arg(dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    swarm_workspace::parse_df_pk_output(&text)
        .ok()
        .map(|space| space.free_bytes)
}

#[cfg(target_os = "macos")]
fn populate_macos(sample: &mut ResourceSample) {
    if let Ok(output) = Command::new("sysctl")
        .args([
            "-n",
            "hw.memsize",
            "kern.memorystatus_vm_pressure_level",
            "vm.swapusage",
            "vm.loadavg",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            let parsed = parse_macos_sysctl(&text);
            if let Some(mem) = parsed.total_ram_bytes {
                sample.total_ram_bytes = mem;
            }
            sample.macos_pressure_level = parsed.pressure_level;
            sample.swap_used_mb = parsed.swap_used_mb;
            if let Some(load) = parsed.load_1m {
                sample.load_1m = load;
            }
        }
    }

    if let Ok(output) = Command::new("vm_stat")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            if let Some(compressed_bytes) = parse_vm_stat_compressed_bytes(&text) {
                if sample.total_ram_bytes > 0 {
                    sample.compressed_pct =
                        Some((compressed_bytes as f64 / sample.total_ram_bytes as f64) * 100.0);
                }
            }
        }
    }
}

/// Parsed fields from `sysctl -n hw.memsize kern.memorystatus_vm_pressure_level vm.swapusage vm.loadavg`.
#[derive(Debug, Default, PartialEq)]
pub struct MacosSysctl {
    pub total_ram_bytes: Option<u64>,
    pub pressure_level: Option<u8>,
    pub swap_used_mb: Option<u64>,
    pub load_1m: Option<f64>,
}

/// Parse the 4-line output of `sysctl -n hw.memsize kern.memorystatus_vm_pressure_level vm.swapusage vm.loadavg`.
pub fn parse_macos_sysctl(output: &str) -> MacosSysctl {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let mut out = MacosSysctl::default();

    if let Some(line) = lines.first() {
        out.total_ram_bytes = line.parse::<u64>().ok();
    }
    if let Some(line) = lines.get(1) {
        out.pressure_level = line.parse::<u8>().ok();
    }
    if let Some(line) = lines.get(2) {
        out.swap_used_mb = parse_macos_swap_used_mb(line);
    }
    if let Some(line) = lines.get(3) {
        out.load_1m = parse_macos_loadavg(line);
    }
    out
}

fn parse_macos_swap_used_mb(line: &str) -> Option<u64> {
    // Example: "total = 3072.00M  used = 1798.81M  free = 1273.19M  (encrypted)"
    let after_used = line.split("used =").nth(1)?.trim();
    let token = after_used.split_whitespace().next()?;
    let (num_str, unit) = if let Some(n) = token.strip_suffix('G') {
        (n, 1024.0)
    } else if let Some(n) = token.strip_suffix('M') {
        (n, 1.0)
    } else if let Some(n) = token.strip_suffix('K') {
        (n, 1.0 / 1024.0)
    } else {
        (token, 1.0)
    };
    let val = num_str.parse::<f64>().ok()?;
    if val.is_finite() && val >= 0.0 {
        Some((val * unit).round() as u64)
    } else {
        None
    }
}

fn parse_macos_loadavg(line: &str) -> Option<f64> {
    // Example: "{ 3.99 4.33 3.81 }"
    let trimmed = line.trim().trim_start_matches('{').trim_end_matches('}');
    let first = trimmed.split_whitespace().next()?;
    let val = first.parse::<f64>().ok()?;
    if val.is_finite() && val >= 0.0 {
        Some(val)
    } else {
        None
    }
}

/// Parse `Pages occupied by compressor` * `page_size` from `vm_stat` output.
pub fn parse_vm_stat_compressed_bytes(output: &str) -> Option<u64> {
    let mut page_size: u64 = 4096;
    let mut compressor_pages: Option<u64> = None;

    for line in output.lines() {
        if let Some(idx) = line.find("page size of ") {
            let rest = &line[idx + "page size of ".len()..];
            if let Some(num) = rest.split_whitespace().next() {
                if let Ok(ps) = num.parse::<u64>() {
                    if ps > 0 {
                        page_size = ps;
                    }
                }
            }
        } else if let Some(rest) = line.strip_prefix("Pages occupied by compressor:") {
            let num = rest.trim().trim_end_matches('.');
            if let Ok(pages) = num.parse::<u64>() {
                compressor_pages = Some(pages);
            }
        }
    }

    compressor_pages.map(|pages| pages.saturating_mul(page_size))
}

#[cfg(target_os = "linux")]
fn populate_linux(sample: &mut ResourceSample) {
    if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
        let parsed = parse_proc_meminfo(&meminfo);
        if let Some(total) = parsed.total_ram_bytes {
            sample.total_ram_bytes = total;
        }
        sample.linux_mem_avail_pct = parsed.mem_avail_pct;
        sample.swap_used_mb = parsed.swap_used_mb;
    }
    if let Ok(psi) = std::fs::read_to_string("/proc/pressure/memory") {
        let (some, full) = parse_proc_psi(&psi);
        sample.linux_psi_some = some;
        sample.linux_psi_full = full;
    }
    if let Ok(loadavg) = std::fs::read_to_string("/proc/loadavg") {
        if let Some(load) = parse_proc_loadavg(&loadavg) {
            sample.load_1m = load;
        }
    }
}

/// Parsed fields from Linux `/proc/meminfo`.
#[derive(Debug, Default, PartialEq)]
pub struct ProcMeminfo {
    pub total_ram_bytes: Option<u64>,
    pub mem_avail_pct: Option<f64>,
    pub swap_used_mb: Option<u64>,
}

/// Parse `MemTotal`, `MemAvailable`, `SwapTotal`, and `SwapFree` from `/proc/meminfo`.
pub fn parse_proc_meminfo(content: &str) -> ProcMeminfo {
    let mut mem_total_kb: Option<u64> = None;
    let mut mem_avail_kb: Option<u64> = None;
    let mut swap_total_kb: Option<u64> = None;
    let mut swap_free_kb: Option<u64> = None;

    for line in content.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        let Some(val_str) = parts.next() else {
            continue;
        };
        let Ok(val) = val_str.parse::<u64>() else {
            continue;
        };
        match key {
            "MemTotal:" => mem_total_kb = Some(val),
            "MemAvailable:" => mem_avail_kb = Some(val),
            "SwapTotal:" => swap_total_kb = Some(val),
            "SwapFree:" => swap_free_kb = Some(val),
            _ => {}
        }
    }

    let total_ram_bytes = mem_total_kb.map(|kb| kb.saturating_mul(1024));
    let mem_avail_pct = match (mem_total_kb, mem_avail_kb) {
        (Some(total), Some(avail)) if total > 0 => Some((avail as f64 / total as f64) * 100.0),
        _ => None,
    };
    let swap_used_mb = match (swap_total_kb, swap_free_kb) {
        (Some(total), Some(free)) => Some(total.saturating_sub(free) / 1024),
        _ => None,
    };

    ProcMeminfo {
        total_ram_bytes,
        mem_avail_pct,
        swap_used_mb,
    }
}

/// Parse `(some avg10, full avg10)` from Linux `/proc/pressure/memory`.
pub fn parse_proc_psi(content: &str) -> (Option<f64>, Option<f64>) {
    let mut some = None;
    let mut full = None;
    for line in content.lines() {
        let mut parts = line.split_whitespace();
        let Some(kind) = parts.next() else { continue };
        let avg10 = parts.find_map(|tok| {
            tok.strip_prefix("avg10=")
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)
        });
        match kind {
            "some" => some = avg10,
            "full" => full = avg10,
            _ => {}
        }
    }
    (some, full)
}

/// Parse 1-minute load average from Linux `/proc/loadavg`.
pub fn parse_proc_loadavg(content: &str) -> Option<f64> {
    let first = content.split_whitespace().next()?;
    let val = first.parse::<f64>().ok()?;
    if val.is_finite() && val >= 0.0 {
        Some(val)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_macos_sysctl_and_vm_stat() {
        let sysctl = "\
17179869184
1
total = 3072.00M  used = 1798.81M  free = 1273.19M  (encrypted)
{ 3.99 4.33 3.81 }
";
        let parsed = parse_macos_sysctl(sysctl);
        assert_eq!(parsed.total_ram_bytes, Some(17_179_869_184));
        assert_eq!(parsed.pressure_level, Some(1));
        assert_eq!(parsed.swap_used_mb, Some(1799));
        assert_eq!(parsed.load_1m, Some(3.99));

        let vm = "\
Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                                     7035.
Pages occupied by compressor:                 269444.
";
        assert_eq!(parse_vm_stat_compressed_bytes(vm), Some(269_444 * 16_384));
    }

    #[test]
    fn parse_linux_proc_files() {
        let meminfo = "\
MemTotal:       16384000 kB
MemFree:         1000000 kB
MemAvailable:    4096000 kB
SwapTotal:       4194304 kB
SwapFree:        3145728 kB
";
        let parsed = parse_proc_meminfo(meminfo);
        assert_eq!(parsed.total_ram_bytes, Some(16_384_000 * 1024));
        assert!((parsed.mem_avail_pct.unwrap() - 25.0).abs() < 0.001);
        assert_eq!(parsed.swap_used_mb, Some(1024));

        let psi = "\
some avg10=12.34 avg60=5.00 avg300=1.00 total=12345
full avg10=2.50 avg60=1.00 avg300=0.50 total=678
";
        assert_eq!(parse_proc_psi(psi), (Some(12.34), Some(2.50)));
        assert_eq!(parse_proc_loadavg("1.42 0.99 0.77 2/412 9876"), Some(1.42));
    }

    #[test]
    fn sample_host_smoke_test() {
        let cwd = std::env::current_dir().unwrap();
        let sample = sample_host(&[cwd.as_path()]);
        assert!(sample.cores >= 1);
        assert!(sample.free_disk_bytes > 0);
        assert!(sample.total_ram_bytes > 0);
        assert!(sample.load_1m >= 0.0);

        // Nonexistent watch dir falls back gracefully without panicking.
        let missing = Path::new("/nonexistent-swarm-telemetry-path-12345");
        let fallback = sample_host(&[missing]);
        assert!(fallback.free_disk_bytes > 0);
    }
}
