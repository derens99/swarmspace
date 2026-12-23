//! Lossless file timestamp reading and restoration across rewrites and copies.

use std::fs;
use std::io;
use std::path::Path;

/// Saved file timestamps for lossless mtime preservation across rewrites and copies.
#[derive(Debug, Clone, Copy)]
pub struct SavedTimes {
    #[cfg(unix)]
    atime_sec: i64,
    #[cfg(unix)]
    atime_nsec: i64,
    #[cfg(unix)]
    mtime_sec: i64,
    #[cfg(unix)]
    mtime_nsec: i64,
    #[cfg(not(unix))]
    accessed: Option<std::time::SystemTime>,
    #[cfg(not(unix))]
    modified: Option<std::time::SystemTime>,
}

/// Capture access and modification timestamps from file metadata.
pub fn read_file_times(meta: &fs::Metadata) -> SavedTimes {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        SavedTimes {
            atime_sec: meta.atime(),
            atime_nsec: meta.atime_nsec(),
            mtime_sec: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
        }
    }
    #[cfg(not(unix))]
    {
        SavedTimes {
            accessed: meta.accessed().ok(),
            modified: meta.modified().ok(),
        }
    }
}

/// Restore previously saved access and modification timestamps on `path`.
#[cfg(all(
    any(target_os = "macos", target_os = "linux"),
    target_pointer_width = "64"
))]
pub fn set_file_times(path: &Path, times: SavedTimes) -> io::Result<()> {
    use std::ffi::{c_char, c_int, CString};
    use std::os::unix::ffi::OsStrExt;

    #[repr(C)]
    struct Timespec {
        tv_sec: i64,
        tv_nsec: i64,
    }

    #[cfg(target_os = "macos")]
    const AT_FDCWD: c_int = -2;
    #[cfg(target_os = "macos")]
    const AT_SYMLINK_NOFOLLOW: c_int = 0x0020;

    #[cfg(target_os = "linux")]
    const AT_FDCWD: c_int = -100;
    #[cfg(target_os = "linux")]
    const AT_SYMLINK_NOFOLLOW: c_int = 0x0100;

    extern "C" {
        fn utimensat(
            dirfd: c_int,
            pathname: *const c_char,
            times: *const Timespec,
            flags: c_int,
        ) -> c_int;
    }

    let c_path = CString::new(path.as_os_str().as_bytes())?;
    let specs = [
        Timespec {
            tv_sec: times.atime_sec,
            tv_nsec: times.atime_nsec,
        },
        Timespec {
            tv_sec: times.mtime_sec,
            tv_nsec: times.mtime_nsec,
        },
    ];
    // Both pointers are valid for the duration of the syscall.
    let rc = unsafe {
        utimensat(
            AT_FDCWD,
            c_path.as_ptr(),
            specs.as_ptr(),
            AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Restore previously saved access and modification timestamps on `name` inside `dir`
/// without following a symlink.
#[cfg(all(
    any(target_os = "macos", target_os = "linux"),
    target_pointer_width = "64"
))]
pub fn set_file_times_at(
    dir: &crate::nofollow::DirHandle,
    name: &std::ffi::OsStr,
    times: SavedTimes,
) -> io::Result<()> {
    use std::ffi::{c_char, c_int, CString};
    use std::os::unix::ffi::OsStrExt;

    #[repr(C)]
    struct Timespec {
        tv_sec: i64,
        tv_nsec: i64,
    }

    #[cfg(target_os = "macos")]
    const AT_SYMLINK_NOFOLLOW: c_int = 0x0020;
    #[cfg(target_os = "linux")]
    const AT_SYMLINK_NOFOLLOW: c_int = 0x0100;

    extern "C" {
        fn utimensat(
            dirfd: c_int,
            pathname: *const c_char,
            times: *const Timespec,
            flags: c_int,
        ) -> c_int;
    }

    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid file name",
        ));
    }
    let c_name = CString::new(bytes)?;
    let specs = [
        Timespec {
            tv_sec: times.atime_sec,
            tv_nsec: times.atime_nsec,
        },
        Timespec {
            tv_sec: times.mtime_sec,
            tv_nsec: times.mtime_nsec,
        },
    ];
    let rc = unsafe {
        utimensat(
            dir.raw_fd(),
            c_name.as_ptr(),
            specs.as_ptr(),
            AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(all(
    any(target_os = "macos", target_os = "linux"),
    target_pointer_width = "64"
)))]
pub fn set_file_times_at(
    dir: &crate::nofollow::DirHandle,
    name: &std::ffi::OsStr,
    times: SavedTimes,
) -> io::Result<()> {
    set_file_times(&dir.opened_at().join(name), times)
}

/// Restore previously saved access and modification timestamps on `path`.
#[cfg(not(all(
    any(target_os = "macos", target_os = "linux"),
    target_pointer_width = "64"
)))]
pub fn set_file_times(path: &Path, times: SavedTimes) -> io::Result<()> {
    let file = fs::OpenOptions::new().write(true).open(path)?;
    let mut ft = fs::FileTimes::new();
    #[cfg(unix)]
    {
        use std::time::{Duration, UNIX_EPOCH};
        let to_sys = |sec: i64, nsec: i64| {
            let nsec = nsec.clamp(0, 999_999_999) as u32;
            if sec >= 0 {
                UNIX_EPOCH + Duration::new(sec as u64, nsec)
            } else {
                UNIX_EPOCH - Duration::new(sec.unsigned_abs(), 0)
                    + Duration::from_nanos(nsec as u64)
            }
        };
        ft = ft
            .set_accessed(to_sys(times.atime_sec, times.atime_nsec))
            .set_modified(to_sys(times.mtime_sec, times.mtime_nsec));
    }
    #[cfg(not(unix))]
    {
        if let Some(a) = times.accessed {
            ft = ft.set_accessed(a);
        }
        if let Some(m) = times.modified {
            ft = ft.set_modified(m);
        }
    }
    file.set_times(ft)
}
