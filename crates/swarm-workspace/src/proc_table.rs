//! The macOS process table, read through libproc instead of `ps`.
//!
//! `ps` is setuid, and macOS refuses to start a setuid program inside
//! `sandbox-exec`, so a gate run under `scripts/gate-sandbox.sh` cannot ask
//! `ps` about any process. libproc is part of libSystem: it reads the same
//! kernel data and starts nothing. Only macOS compiles this module; Linux keeps
//! reading `/proc` and `ps` exactly as before.
//!
//! Limits: libproc does not return BSD info for a process that has exited but
//! not been reaped (a zombie), nor for another user's process. `ps` listed both.
//! [`lookup`] therefore reports such a pid as `Unreadable`, not as gone, and
//! callers refuse to signal it.
//!
//! Start times are rendered as `ps -o lstart=` prints them under
//! `LC_ALL=C TZ=UTC`, with runs of spaces collapsed to one. A record an older
//! build wrote with `ps` therefore still compares equal to a new reading.

use std::ffi::c_void;
use std::mem::size_of;

/// `PROC_PIDTBSDINFO`: fills a [`ProcBsdInfo`].
const PROC_PIDTBSDINFO: i32 = 3;
/// `PROC_PIDTASKINFO`: fills a [`ProcTaskInfo`].
const PROC_PIDTASKINFO: i32 = 4;
/// `PROC_PGRP_ONLY`: the pids whose process group is `typeinfo`.
const PROC_PGRP_ONLY: u32 = 2;

extern "C" {
    fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut c_void, buffersize: i32) -> i32;
    fn proc_listpids(kind: u32, typeinfo: u32, buffer: *mut c_void, buffersize: i32) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
}

/// `ESRCH`: no process has this pid.
const ESRCH: i32 = 3;

/// `struct proc_bsdinfo` from `<sys/proc_info.h>`: the BSD view of a process.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcBsdInfo {
    pub pbi_flags: u32,
    pub pbi_status: u32,
    pub pbi_xstatus: u32,
    pub pbi_pid: u32,
    pub pbi_ppid: u32,
    pub pbi_uid: u32,
    pub pbi_gid: u32,
    pub pbi_ruid: u32,
    pub pbi_rgid: u32,
    pub pbi_svuid: u32,
    pub pbi_svgid: u32,
    pub rfu_1: u32,
    pub pbi_comm: [u8; 16],
    pub pbi_name: [u8; 32],
    pub pbi_nfiles: u32,
    pub pbi_pgid: u32,
    pub pbi_pjobc: u32,
    pub e_tdev: u32,
    pub e_tpgid: u32,
    pub pbi_nice: i32,
    pub pbi_start_tvsec: u64,
    pub pbi_start_tvusec: u64,
}

/// The leading fields of `struct proc_taskinfo`, through the resident size.
/// The rest of the 96-byte structure is padding as far as this module is concerned.
#[repr(C)]
#[derive(Default)]
struct ProcTaskInfo {
    _virtual_size: u64,
    pti_resident_size: u64,
    _rest: [u64; 10],
}

/// Fill a `#[repr(C)]` `T` with `proc_pidinfo(pid, flavor)`. `None` when the
/// process does not exist or is not visible, or when the kernel does not return
/// exactly one `T`.
fn pid_info<T: Default>(pid: u32, flavor: i32) -> Option<T> {
    let pid = i32::try_from(pid).ok().filter(|pid| *pid > 0)?;
    let size = i32::try_from(size_of::<T>()).ok()?;
    let mut info = T::default();
    // SAFETY: `info` is a live `T` of exactly `size` bytes, so the kernel writes
    // only inside it, and the return value is the number of bytes it wrote.
    let written = unsafe { proc_pidinfo(pid, flavor, 0, (&mut info as *mut T).cast(), size) };
    (written == size).then_some(info)
}

/// The BSD info of `pid`. `None` if there is no such process or it cannot be read.
pub fn process(pid: u32) -> Option<ProcBsdInfo> {
    let info: ProcBsdInfo = pid_info(pid, PROC_PIDTBSDINFO)?;
    // The kernel must answer for the pid asked about.
    (info.pbi_pid == pid).then_some(info)
}

/// What the process table says about one pid. The three cases must stay apart:
/// a caller refuses to signal an `Unreadable` process, because it may be alive.
#[derive(Debug, Clone, Copy)]
pub enum Lookup {
    /// The process exists and its BSD info was read.
    Found(ProcBsdInfo),
    /// No process has this pid.
    Gone,
    /// The pid may name a live process whose info libproc will not give us:
    /// another user's process, a zombie (libproc's lookup skips those), or an
    /// invalid pid.
    Unreadable,
}

/// Look up `pid`. The BSD lookup alone cannot tell "gone" from "not visible",
/// so a missing answer is checked with signal 0, which sends nothing: ESRCH
/// means gone, and any other outcome means the process may still be there.
pub fn lookup(pid: u32) -> Lookup {
    if let Some(info) = process(pid) {
        return Lookup::Found(info);
    }
    let Some(pid_i) = i32::try_from(pid).ok().filter(|pid| *pid > 0) else {
        return Lookup::Unreadable;
    };
    // SAFETY: signal 0 only checks that the process exists and may be signalled;
    // it delivers nothing. `pid_i` is positive, so it names one process, not a group.
    if unsafe { kill(pid_i, 0) } == 0 {
        return Lookup::Unreadable;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(ESRCH) => Lookup::Gone,
        _ => Lookup::Unreadable,
    }
}

/// The parent of `pid`. `None` if there is no such process.
pub fn parent_pid(pid: u32) -> Option<u32> {
    process(pid).map(|info| info.pbi_ppid)
}

/// The process group of `pid`. `None` if there is no such process.
pub fn process_group(pid: u32) -> Option<u32> {
    process(pid).map(|info| info.pbi_pgid)
}

/// When `pid` started, in UTC, in the form `ps -o lstart=` prints. `None` if
/// there is no such process.
pub fn start_time(pid: u32) -> Option<String> {
    match lookup(pid) {
        Lookup::Found(info) => lstart(&info),
        Lookup::Gone | Lookup::Unreadable => None,
    }
}

/// Every process in the group `pgid`, as `(pid, start time)`. A member that
/// exits after the listing is left out, and so is a process that has left the
/// group. `None` if the process table could not be read, or if a listed
/// process is there but cannot be read: a group with a member we cannot see is
/// not known to be empty.
pub fn group_members(pgid: u32) -> Option<Vec<(u32, String)>> {
    let mut members = Vec::new();
    for pid in list_group(pgid)? {
        let Ok(pid) = u32::try_from(pid) else {
            continue;
        };
        match lookup(pid) {
            // Read once, and kept only while the process is still in `pgid`.
            Lookup::Found(info) if info.pbi_pgid == pgid => members.push((pid, lstart(&info)?)),
            Lookup::Found(_) | Lookup::Gone => {}
            Lookup::Unreadable => return None,
        }
    }
    Some(members)
}

/// The pids `proc_listpids` reports for the group `pgid`. `None` if the call fails.
fn list_group(pgid: u32) -> Option<Vec<i32>> {
    // With no buffer, the call reports how many bytes the list needs.
    // SAFETY: a null buffer with size 0 is the documented size query; the kernel writes nothing.
    let needed = unsafe { proc_listpids(PROC_PGRP_ONLY, pgid, std::ptr::null_mut(), 0) };
    let mut capacity = usize::try_from(needed).ok()?;
    for _ in 0..8 {
        // Room for processes that join the group between the two calls.
        capacity += 64 * size_of::<i32>();
        let mut pids = vec![0i32; capacity / size_of::<i32>()];
        let buffer_bytes = pids.len() * size_of::<i32>();
        let size = i32::try_from(buffer_bytes).ok()?;
        // SAFETY: `pids` is a live buffer of exactly `size` bytes, so the kernel
        // writes only inside it, and the return value is the bytes it wrote.
        let written =
            unsafe { proc_listpids(PROC_PGRP_ONLY, pgid, pids.as_mut_ptr().cast(), size) };
        let written = usize::try_from(written).ok()?;
        if written > buffer_bytes {
            return None;
        }
        if written < buffer_bytes {
            pids.truncate(written / size_of::<i32>());
            return Some(pids);
        }
        // The list may have been cut short: try again with a larger buffer.
        capacity = buffer_bytes * 2;
    }
    None
}

/// Resident memory of `pid`, in bytes. `None` if there is no such process.
pub fn resident_bytes(pid: u32) -> Option<u64> {
    let info: ProcTaskInfo = pid_info(pid, PROC_PIDTASKINFO)?;
    Some(info.pti_resident_size)
}

/// Resident memory of every process in `pgid`, in bytes. Processes that exit
/// while it is read count as zero. `None` if the process table cannot be read.
pub fn group_resident_bytes(pgid: u32) -> Option<u64> {
    Some(
        group_members(pgid)?
            .iter()
            .map(|(pid, _)| resident_bytes(*pid).unwrap_or(0))
            .fold(0, u64::saturating_add),
    )
}

fn lstart(info: &ProcBsdInfo) -> Option<String> {
    let secs = i64::try_from(info.pbi_start_tvsec).ok()?;
    Some(format_lstart(secs))
}

/// `ps -o lstart=` text for `secs` seconds after the Unix epoch, in UTC, with
/// single spaces: "Sat Oct 3 04:00:00 2026".
fn format_lstart(secs: i64) -> String {
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = secs.div_euclid(86_400);
    let within = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    // 1970-01-01 was a Thursday.
    let weekday = (days + 4).rem_euclid(7) as usize;
    format!(
        "{} {} {} {:02}:{:02}:{:02} {}",
        WEEKDAYS[weekday],
        MONTHS[(month - 1) as usize],
        day,
        within / 3600,
        within % 3600 / 60,
        within % 60,
        year
    )
}

/// The proleptic Gregorian `(year, month, day)` of `days` after 1970-01-01.
/// Howard Hinnant's `civil_from_days` algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097); // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365], March-based
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::time::Duration;

    extern "C" {
        fn getpgrp() -> i32;
    }

    /// A pid far above the kernel's maximum, so it names no process.
    const MISSING_PID: u32 = 2_000_000_000;

    #[test]
    fn structs_match_the_kernel_layout() {
        assert_eq!(size_of::<ProcBsdInfo>(), 136);
        assert_eq!(size_of::<ProcTaskInfo>(), 96);
    }

    #[test]
    fn the_current_process_is_found_in_its_own_group() {
        // A hosted runner may share its group with processes we cannot
        // inspect. Run this assertion in a group owned by this test alone.
        if std::env::var_os("SWARM_TEST_OWN_GROUP").is_none() {
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "proc_table::tests::the_current_process_is_found_in_its_own_group",
                ])
                .env("SWARM_TEST_OWN_GROUP", "1")
                .process_group(0)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{output:?}"
            );
            return;
        }
        let me = std::process::id();
        let info = process(me).expect("the current process is in the process table");
        assert_eq!(info.pbi_pid, me);
        // SAFETY: `getpgrp` has no preconditions.
        let group = unsafe { getpgrp() } as u32;
        assert_eq!(process_group(me), Some(group));
        // 5 is `SZOMB`; a running process reports `SRUN` (2) or similar.
        assert_ne!(info.pbi_status, 5, "a running process is not a zombie");
        assert_eq!(group, me);
        let members = group_members(group).expect("the process table can be listed");
        assert!(members.iter().any(|(pid, _)| *pid == me), "{members:?}");
    }

    #[test]
    fn start_time_is_a_ps_style_utc_timestamp() {
        let start = start_time(std::process::id()).expect("the current process has a start time");
        // Weekday, month, day, time and year, with single spaces.
        let fields: Vec<&str> = start.split(' ').collect();
        assert_eq!(fields.len(), 5, "{start}");
        assert_eq!(fields[3].len(), 8, "{start}");
        assert!(resident_bytes(std::process::id()).is_some_and(|bytes| bytes > 0));
    }

    #[test]
    fn a_pid_that_does_not_exist_is_no_such_process() {
        assert!(process(MISSING_PID).is_none());
        assert_eq!(parent_pid(MISSING_PID), None);
        assert_eq!(start_time(MISSING_PID), None);
        assert_eq!(resident_bytes(MISSING_PID), None);
        assert!(process(0).is_none());
    }

    #[test]
    fn an_exited_child_that_was_not_waited_for_is_a_zombie() {
        // In a group of its own: a zombie in the tests' group makes that group
        // unreadable to the tests that list it.
        let mut child = Command::new("/usr/bin/true")
            .process_group(0)
            .spawn()
            .expect("spawn /usr/bin/true");
        let pid = child.id();
        // `/usr/bin/true` exits at once; it stays a zombie until it is waited for.
        std::thread::sleep(Duration::from_millis(300));
        // libproc does not return a zombie, but the pid still exists, so it must
        // read as unreadable (refuse to signal), never as gone or as running.
        assert!(
            matches!(lookup(pid), Lookup::Unreadable),
            "an exited, unreaped child must be unreadable, not {:?}",
            lookup(pid)
        );
        child.wait().expect("reap the child");
        assert!(matches!(lookup(pid), Lookup::Gone | Lookup::Found(_)));
    }

    #[test]
    fn lookup_tells_a_missing_pid_from_the_current_process() {
        assert!(matches!(lookup(MISSING_PID), Lookup::Gone));
        assert!(matches!(lookup(std::process::id()), Lookup::Found(_)));
        assert!(matches!(lookup(0), Lookup::Unreadable));
    }

    #[test]
    fn a_group_with_no_members_is_empty_not_an_error() {
        assert_eq!(group_members(MISSING_PID), Some(Vec::new()));
    }

    #[test]
    fn lstart_text_matches_known_epoch_times() {
        assert_eq!(format_lstart(0), "Thu Jan 1 00:00:00 1970");
        assert_eq!(format_lstart(951_782_400), "Tue Feb 29 00:00:00 2000");
        assert_eq!(format_lstart(1_000_000_000), "Sun Sep 9 01:46:40 2001");
    }
}
