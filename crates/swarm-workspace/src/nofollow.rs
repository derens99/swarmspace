//! File operations for directories a semi-trusted worker can write to.
//!
//! A worker may replace any file or directory it can reach with a symlink, a
//! FIFO or a device. These helpers never write or delete through a symlink and
//! only read small regular files, so the coordinator cannot be steered into
//! touching something outside the directory it meant to use.

use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

/// Largest control file the coordinator reads back from a worker.
const CONTROL_FILE_MAX: u64 = 4096;

/// True for a full SHA-1 or SHA-256 object name in lowercase hex. Anything
/// else (revision syntax, options such as `--output=...`) is rejected.
pub fn is_object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Remove `path` whatever it is, without following a symlink.
pub fn remove_no_follow(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// True when `path` is a directory itself, not a symlink to one.
pub fn real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// Create `dir` as a real directory. A symlink or file planted at `dir` is an
/// error, so later writes cannot be steered outside the checkout.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    match fs::create_dir(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && real_dir(dir) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(io::Error::other(
            format!("{} is not a directory", dir.display()),
        )),
        Err(error) => Err(error),
    }
}

/// Write `contents` to `<dir>/<name>` inside a worker-writable directory
/// without ever writing through a symlink: `dir` must be a real directory,
/// whatever sits at the target is replaced, and the file is created new.
///
/// Only the last component of `dir` is protected. For a file deeper inside a
/// checkout, start from the checkout's own handle and use
/// [`DirHandle::write_file_beneath`].
pub fn write_private_file(
    dir: &Path,
    name: &str,
    contents: &[u8],
    executable: bool,
) -> io::Result<()> {
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid file name",
        ));
    }
    if DIR_HANDLES {
        // The directory is opened once, without following a symlink, and
        // everything after that is done through the descriptor: swapping
        // `dir` for a symlink afterwards cannot move the write.
        let handle = DirHandle::open(dir).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("{} is not a directory ({error})", dir.display()),
            )
        })?;
        return handle.write_file_at(name, contents, executable);
    }
    if !real_dir(dir) {
        return Err(io::Error::other(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    let scratch = dir.join(format!(".{name}.{}.new", std::process::id()));
    let target = dir.join(name);
    remove_no_follow(&scratch)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(if executable { 0o755 } else { 0o644 });
    }
    #[cfg(not(unix))]
    let _ = executable;
    let written = options
        .open(&scratch)
        .and_then(|mut file| file.write_all(contents));
    if let Err(error) = written {
        let _ = fs::remove_file(&scratch);
        return Err(error);
    }
    // A directory at the target cannot be replaced by rename.
    if real_dir(&target) {
        fs::remove_dir_all(&target)?;
    }
    // `rename` replaces a symlink itself, never its target.
    fs::rename(&scratch, &target).inspect_err(|_| {
        let _ = fs::remove_file(&scratch);
    })
}

/// Create (or replace) a file in a directory a worker can write to, such as
/// the agent directory. Whatever the worker left at `path` is unlinked first
/// and the file is created new, so a planted symlink is never written through.
pub fn create_no_follow(path: &Path) -> io::Result<fs::File> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path)?,
        Ok(_) => fs::remove_file(path)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    open_plain_no_follow(
        path,
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true),
    )
}

/// [`create_no_follow`], then write `contents`.
pub fn write_no_follow(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    create_no_follow(path)?.write_all(contents.as_ref())
}

/// `Err` unless `path` is a real directory (not a symlink to one).
pub fn require_real_dir(path: &Path) -> io::Result<()> {
    if real_dir(path) {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{} is not a directory",
            path.display()
        )))
    }
}

/// Read a small control file from a worker-writable location. Only a regular
/// file is read (never a symlink, FIFO or device), and only its first bytes.
pub fn read_control_file(path: &Path) -> Option<String> {
    String::from_utf8(read_no_follow(path, CONTROL_FILE_MAX).ok()?).ok()
}

/// Open `path` for reading without following a symlink at its end and
/// without blocking on a FIFO, and return it only if what was opened is a
/// regular file. The check is made on the open descriptor, so replacing the
/// file after a check of its path cannot change what is read.
pub fn open_regular_no_follow(path: &Path) -> io::Result<fs::File> {
    // Where the flags below are not known, at least never open a FIFO.
    if O_NOFOLLOW == 0 || O_NONBLOCK == 0 {
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_file() {
            return Err(not_regular(path));
        }
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(O_NOFOLLOW | O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_regular(path));
    }
    Ok(file)
}

fn not_regular(path: &Path) -> io::Error {
    io::Error::other(format!("{} is not a regular file", path.display()))
}

/// The contents of the regular file at `path`, read without following a
/// symlink at its end. A symlink, FIFO, device or directory there, or a file
/// larger than `max` bytes, is an error.
pub fn read_no_follow(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    read_bounded(open_regular_no_follow(path)?, max, path)
}

/// [`read_no_follow`] for a file of any size, such as a test log.
pub fn read_file_no_follow(path: &Path) -> io::Result<Vec<u8>> {
    read_no_follow(path, u64::MAX)
}

/// [`read_file_no_follow`] as text, with invalid UTF-8 replaced.
pub fn read_text_no_follow(path: &Path) -> io::Result<String> {
    Ok(String::from_utf8_lossy(&read_file_no_follow(path)?).into_owned())
}

fn read_bounded(file: fs::File, max: u64, path: &Path) -> io::Result<Vec<u8>> {
    if file.metadata()?.len() > max {
        return Err(io::Error::other(format!(
            "{} is larger than {max} bytes",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    // The file may still grow: never read past the limit.
    file.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(io::Error::other(format!(
            "{} is larger than {max} bytes",
            path.display()
        )));
    }
    Ok(bytes)
}

/// `O_NONBLOCK` for `open(2)`: opening a FIFO nobody writes to returns at
/// once instead of waiting. Zero where the value is not known.
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
const O_NONBLOCK: i32 = 0x0004;
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    any(target_arch = "sparc", target_arch = "sparc64")
))]
const O_NONBLOCK: i32 = 0x4000;
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    any(target_arch = "mips", target_arch = "mips64")
))]
const O_NONBLOCK: i32 = 0x0080;
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    not(any(
        target_arch = "sparc",
        target_arch = "sparc64",
        target_arch = "mips",
        target_arch = "mips64"
    ))
))]
const O_NONBLOCK: i32 = 0o4000;
#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    target_os = "linux",
    target_os = "android"
)))]
const O_NONBLOCK: i32 = 0;

/// `O_NOFOLLOW` for `open(2)`: fail with `ELOOP` when the last path component
/// is a symlink. The value differs per kernel and, on Linux, per architecture.
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
const O_NOFOLLOW: i32 = 0x0100;
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "m68k"
    )
))]
const O_NOFOLLOW: i32 = 0o100_000;
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    any(target_arch = "sparc", target_arch = "sparc64")
))]
const O_NOFOLLOW: i32 = 0x20000;
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    not(any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "m68k",
        target_arch = "sparc",
        target_arch = "sparc64"
    ))
))]
const O_NOFOLLOW: i32 = 0o400_000;
#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    target_os = "linux",
    target_os = "android"
)))]
const O_NOFOLLOW: i32 = 0;

/// `O_DIRECTORY` for `open(2)`: fail with `ENOTDIR` unless the path names a
/// directory. Declared across macOS/BSDs and all Linux/Android architectures.
#[cfg(any(target_os = "macos", target_os = "ios"))]
const O_DIRECTORY: i32 = 0x0010_0000;
#[cfg(any(target_os = "freebsd", target_os = "openbsd", target_os = "dragonfly"))]
const O_DIRECTORY: i32 = 0x0002_0000;
#[cfg(target_os = "netbsd")]
const O_DIRECTORY: i32 = 0x0008_0000;
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "m68k"
    )
))]
const O_DIRECTORY: i32 = 0o40_000;
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    any(target_arch = "sparc", target_arch = "sparc64")
))]
const O_DIRECTORY: i32 = 0x10000;
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    not(any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "m68k",
        target_arch = "sparc",
        target_arch = "sparc64"
    ))
))]
const O_DIRECTORY: i32 = 0o200_000;

/// A directory held open, so it can be used after its path may have been
/// swapped for something else.
///
/// `std` has no directory handles (`openat`, `fchdir`), which leaves a window
/// between checking a path and the moment another process resolves it again.
/// This handle closes it for child processes: the directory is opened with
/// `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`, identified with `fstat`, and a
/// child started with [`DirHandle::enter_in`] calls `fchdir` on the
/// descriptor, so it works in the directory that was verified wherever its
/// path points afterwards.
#[derive(Debug)]
pub struct DirHandle {
    #[cfg_attr(not(unix), allow(dead_code))]
    dir: fs::File,
    /// The path the directory was opened at. Only used to name it, and to
    /// delete a subtree that was first renamed by descriptor.
    #[cfg_attr(not(unix), allow(dead_code))]
    path: std::path::PathBuf,
    /// Device and inode of the open directory.
    pub identity: (u64, u64),
}

/// True where [`DirHandle::open`] is implemented: macOS/iOS, BSDs, and
/// Linux/Android across all supported architectures (x86_64, x86, aarch64,
/// arm, riscv64, powerpc, powerpc64, sparc, sparc64, mips, mips64, s390x,
/// m68k, loongarch64).
pub const DIR_HANDLES: bool = cfg!(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    target_os = "linux",
    target_os = "android"
));

/// File type observed via descriptor-relative syscalls without following symlinks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Dir,
    File,
    Symlink,
    Other,
}

impl DirHandle {
    /// Open the directory at `path`. Fails when the last component is a
    /// symlink or not a directory, and with `Unsupported` where directory
    /// handles are not available (see [`DIR_HANDLES`]).
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "linux",
        target_os = "android"
    ))]
    pub fn open(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        // `std` adds `O_CLOEXEC` to every descriptor it opens.
        let dir = fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_DIRECTORY | O_NOFOLLOW)
            .open(path)?;
        // `File::metadata` is `fstat` on the descriptor, not a path lookup.
        let meta = dir.metadata()?;
        if !meta.is_dir() {
            return Err(io::Error::other(format!(
                "{} is not a directory",
                path.display()
            )));
        }
        Ok(Self {
            identity: (meta.dev(), meta.ino()),
            path: path.to_path_buf(),
            dir,
        })
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "linux",
        target_os = "android"
    )))]
    pub fn open(_path: &Path) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "directory handles are not available on this platform",
        ))
    }

    /// A second handle on the same open directory.
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            dir: self.dir.try_clone()?,
            path: self.path.clone(),
            identity: self.identity,
        })
    }

    /// Make the process `cmd` starts change into this directory before it
    /// executes, whatever its path names by then. The handle stays open for
    /// as long as `cmd` exists.
    #[cfg(unix)]
    pub fn enter_in(self, cmd: &mut std::process::Command) {
        use std::os::unix::io::AsRawFd;
        use std::os::unix::process::CommandExt;
        extern "C" {
            fn fchdir(fd: i32) -> i32;
        }
        // SAFETY: `fchdir` is async-signal-safe and runs between fork and
        // exec in the child only; the descriptor is owned by the closure and
        // therefore open for as long as the command is.
        unsafe {
            cmd.pre_exec(move || {
                if fchdir(self.dir.as_raw_fd()) == 0 {
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                }
            });
        }
    }

    #[cfg(not(unix))]
    pub fn enter_in(self, _cmd: &mut std::process::Command) {}
}

/// System calls that name a file relative to an open directory. `std` has
/// none of them. They exist on every Unix; the open flags are declared for
/// all platforms [`DIR_HANDLES`] names.
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    target_os = "linux",
    target_os = "android"
))]
mod at {
    use std::ffi::{CString, OsStr, OsString};
    use std::fs;
    use std::io;
    use std::os::raw::{c_char, c_int, c_uint};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::io::{AsRawFd, FromRawFd};
    use std::path::PathBuf;

    use super::{O_DIRECTORY, O_NOFOLLOW, O_NONBLOCK};

    const O_WRONLY: c_int = 1;
    const O_RDWR: c_int = 2;
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    const O_CREAT: c_int = 0x0200;
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    const O_EXCL: c_int = 0x0800;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    const O_CLOEXEC: c_int = 0x0100_0000;
    #[cfg(any(target_os = "freebsd", target_os = "dragonfly"))]
    const O_CLOEXEC: c_int = 0x0010_0000;
    #[cfg(target_os = "openbsd")]
    const O_CLOEXEC: c_int = 0x10000;
    #[cfg(target_os = "netbsd")]
    const O_CLOEXEC: c_int = 0x0040_0000;

    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "sparc", target_arch = "sparc64")
    ))]
    const O_CREAT: c_int = 0x200;
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "sparc", target_arch = "sparc64")
    ))]
    const O_EXCL: c_int = 0x800;
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "sparc", target_arch = "sparc64")
    ))]
    const O_CLOEXEC: c_int = 0x400000;

    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "mips", target_arch = "mips64")
    ))]
    const O_CREAT: c_int = 0x100;
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "mips", target_arch = "mips64")
    ))]
    const O_EXCL: c_int = 0x400;
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "mips", target_arch = "mips64")
    ))]
    const O_CLOEXEC: c_int = 0o2_000_000;

    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        not(any(
            target_arch = "sparc",
            target_arch = "sparc64",
            target_arch = "mips",
            target_arch = "mips64"
        ))
    ))]
    const O_CREAT: c_int = 0o100;
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        not(any(
            target_arch = "sparc",
            target_arch = "sparc64",
            target_arch = "mips",
            target_arch = "mips64"
        ))
    ))]
    const O_EXCL: c_int = 0o200;
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        not(any(
            target_arch = "sparc",
            target_arch = "sparc64",
            target_arch = "mips",
            target_arch = "mips64"
        ))
    ))]
    const O_CLOEXEC: c_int = 0o2_000_000;

    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    type Mode = u16;
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "freebsd")))]
    type Mode = u32;

    extern "C" {
        fn openat(dirfd: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
        fn mkdirat(dirfd: c_int, path: *const c_char, mode: Mode) -> c_int;
        fn unlinkat(dirfd: c_int, path: *const c_char, flags: c_int) -> c_int;
        fn renameat(
            from_dir: c_int,
            from: *const c_char,
            to_dir: c_int,
            to: *const c_char,
        ) -> c_int;
        fn symlinkat(target: *const c_char, newdirfd: c_int, linkpath: *const c_char) -> c_int;
        fn readlinkat(
            dirfd: c_int,
            pathname: *const c_char,
            buf: *mut c_char,
            bufsiz: usize,
        ) -> isize;
    }

    /// `name` as a C string, provided it is one path component: the calls
    /// below must never walk out of, or deeper into, the directory.
    pub(super) fn component(name: &OsStr) -> io::Result<CString> {
        let bytes = name.as_bytes();
        if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{name:?} is not a file name"),
            ));
        }
        CString::new(bytes).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{name:?} is not a file name"),
            )
        })
    }

    fn open(dir: &fs::File, name: &OsStr, flags: c_int, mode: c_uint) -> io::Result<fs::File> {
        let name = component(name)?;
        // SAFETY: `name` is a NUL-terminated string that outlives the call,
        // and the descriptor is open for as long as `dir` is borrowed. The
        // mode is passed as the variadic `int` that `openat` reads.
        let fd = unsafe {
            openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                flags | O_NOFOLLOW | O_CLOEXEC,
                mode,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` was just returned by `openat` and is owned here.
        Ok(unsafe { fs::File::from_raw_fd(fd) })
    }

    pub(super) fn open_dir(dir: &fs::File, name: &OsStr) -> io::Result<fs::File> {
        open(dir, name, O_DIRECTORY, 0)
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(super) fn list_names(dir: &fs::File) -> io::Result<Vec<OsString>> {
        use std::ffi::{c_void, CStr};
        use std::os::fd::OwnedFd;

        // Both 64-bit dirent ABIs start with inode, offset, record length
        // and type. Darwin also stores a name length before the type.
        #[cfg(target_os = "linux")]
        const NAME_OFFSET: usize = 8 + 8 + 2 + 1;
        #[cfg(target_os = "macos")]
        const NAME_OFFSET: usize = 8 + 8 + 2 + 2 + 1;

        extern "C" {
            #[cfg_attr(
                all(target_os = "macos", target_arch = "x86_64"),
                link_name = "fdopendir$INODE64"
            )]
            fn fdopendir(fd: c_int) -> *mut c_void;
            #[cfg_attr(
                all(target_os = "macos", target_arch = "x86_64"),
                link_name = "readdir$INODE64"
            )]
            #[cfg_attr(
                all(target_os = "linux", not(target_env = "musl")),
                link_name = "readdir64"
            )]
            fn readdir(stream: *mut c_void) -> *const c_char;
            fn closedir(stream: *mut c_void) -> c_int;
            #[cfg_attr(target_os = "macos", link_name = "__error")]
            #[cfg_attr(target_os = "linux", link_name = "__errno_location")]
            fn errno_ptr() -> *mut c_int;
        }

        struct Stream(*mut c_void);
        impl Drop for Stream {
            fn drop(&mut self) {
                // SAFETY: this stream owns the descriptor after fdopendir succeeds.
                unsafe { closedir(self.0) };
            }
        }

        // A dup would share the directory offset with the handle and its clones.
        // SAFETY: dir stays open and the literal names only the directory itself.
        let fd = unsafe {
            openat(
                dir.as_raw_fd(),
                c".".as_ptr(),
                O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a fresh descriptor. On failure it remains ours.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let stream = unsafe { fdopendir(fd.as_raw_fd()) };
        if stream.is_null() {
            return Err(io::Error::last_os_error());
        }
        std::mem::forget(fd);
        let stream = Stream(stream);
        let mut names = Vec::new();
        loop {
            // SAFETY: errno is thread-local and this stream is exclusively ours.
            // A null result means EOF only if readdir left errno clear.
            let entry = unsafe {
                *errno_ptr() = 0;
                readdir(stream.0)
            };
            if entry.is_null() {
                let error = io::Error::last_os_error();
                return if error.raw_os_error() == Some(0) {
                    Ok(names)
                } else {
                    Err(error)
                };
            }
            // SAFETY: readdir supplies a NUL-terminated d_name valid until
            // the next call on this stream. Copy it before advancing.
            let name = unsafe { CStr::from_ptr(entry.add(NAME_OFFSET)) }.to_bytes();
            if name != b"." && name != b".." {
                names.push(OsString::from_vec(name.to_vec()));
            }
        }
    }

    /// Open for reading. `O_NONBLOCK` keeps a FIFO from blocking the open;
    /// the caller checks what was opened.
    pub(super) fn open_read(dir: &fs::File, name: &OsStr) -> io::Result<fs::File> {
        open(dir, name, O_NONBLOCK, 0)
    }

    /// Create a file that must not exist yet, for reading and writing.
    pub(super) fn create_new(dir: &fs::File, name: &OsStr, mode: u32) -> io::Result<fs::File> {
        open(dir, name, O_RDWR | O_CREAT | O_EXCL, mode)
    }

    /// Leave the contents intact until the caller has checked the descriptor.
    pub(super) fn open_write(dir: &fs::File, name: &OsStr) -> io::Result<fs::File> {
        open(dir, name, O_WRONLY | O_NONBLOCK, 0)
    }

    pub(super) fn mkdir(dir: &fs::File, name: &OsStr) -> io::Result<()> {
        let name = component(name)?;
        // SAFETY: as in `open`.
        if unsafe { mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o777) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Remove the entry `name` itself: a file, a symlink (never its target)
    /// or any other non-directory.
    pub(super) fn unlink(dir: &fs::File, name: &OsStr) -> io::Result<()> {
        let name = component(name)?;
        // SAFETY: as in `open`.
        if unsafe { unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Rename within one directory. A symlink at `to` is replaced, not
    /// followed.
    pub(super) fn rename(dir: &fs::File, from: &OsStr, to: &OsStr) -> io::Result<()> {
        let (from, to) = (component(from)?, component(to)?);
        // SAFETY: as in `open`.
        if unsafe { renameat(dir.as_raw_fd(), from.as_ptr(), dir.as_raw_fd(), to.as_ptr()) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn read_link(dir: &fs::File, name: &OsStr) -> io::Result<PathBuf> {
        let name = component(name)?;
        let mut cap = 256usize;
        loop {
            let mut buf = vec![0u8; cap];
            // SAFETY: `name` is NUL-terminated and `buf` is valid for `cap` bytes.
            let n = unsafe {
                readlinkat(
                    dir.as_raw_fd(),
                    name.as_ptr(),
                    buf.as_mut_ptr().cast::<c_char>(),
                    cap,
                )
            };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            let n = n as usize;
            if n < cap {
                buf.truncate(n);
                return Ok(PathBuf::from(OsString::from_vec(buf)));
            }
            if cap >= 65536 {
                return Err(io::Error::other("symlink target exceeds 64 KiB"));
            }
            cap *= 2;
        }
    }

    pub(super) fn symlink(
        dir: &fs::File,
        target: &std::path::Path,
        name: &OsStr,
    ) -> io::Result<()> {
        let name = component(name)?;
        let target = CString::new(target.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "symlink target contains NUL byte",
            )
        })?;
        // SAFETY: both strings are NUL-terminated and `dir` is open.
        if unsafe { symlinkat(target.as_ptr(), dir.as_raw_fd(), name.as_ptr()) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    target_os = "linux",
    target_os = "android"
))]
impl DirHandle {
    #[cfg(unix)]
    pub(crate) fn raw_fd(&self) -> std::os::raw::c_int {
        use std::os::unix::io::AsRawFd;
        self.dir.as_raw_fd()
    }

    fn child(dir: fs::File, path: std::path::PathBuf) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let meta = dir.metadata()?;
        Ok(Self {
            identity: (meta.dev(), meta.ino()),
            path,
            dir,
        })
    }

    /// The path this directory was opened at. It may name something else by
    /// now: use it in messages, not to reach the directory.
    pub fn opened_at(&self) -> &Path {
        &self.path
    }

    /// Open the directory `name` inside this one. A symlink there is refused.
    pub fn open_dir_at(&self, name: impl AsRef<std::ffi::OsStr>) -> io::Result<Self> {
        let name = name.as_ref();
        Self::child(at::open_dir(&self.dir, name)?, self.path.join(name))
    }

    /// [`DirHandle::open_dir_at`], creating the directory when nothing is
    /// there. A symlink or a file with that name is an error: it is never
    /// followed and never replaced.
    pub fn create_dir_at(&self, name: impl AsRef<std::ffi::OsStr>) -> io::Result<Self> {
        let name = name.as_ref();
        match at::mkdir(&self.dir, name) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        self.open_dir_at(name).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("{} is not a directory ({error})", name.to_string_lossy()),
            )
        })
    }

    /// The directory reached from this one by `relative`, one component at a
    /// time and never through a symlink. Missing directories are created
    /// when `create` is set. `relative` may only hold plain names.
    pub fn descend(&self, relative: &Path, create: bool) -> io::Result<Self> {
        let mut current: Option<Self> = None;
        for part in relative.components() {
            let std::path::Component::Normal(name) = part else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{} is not a path inside the directory", relative.display()),
                ));
            };
            let from = current.as_ref().unwrap_or(self);
            current = Some(if create {
                from.create_dir_at(name)?
            } else {
                from.open_dir_at(name)?
            });
        }
        match current {
            Some(dir) => Ok(dir),
            None => Self::child(self.dir.try_clone()?, self.path.clone()),
        }
    }

    /// Read the target of the symbolic link `name` inside this directory without
    /// following it.
    pub fn read_link_at(
        &self,
        name: impl AsRef<std::ffi::OsStr>,
    ) -> io::Result<std::path::PathBuf> {
        at::read_link(&self.dir, name.as_ref())
    }

    /// Create a symbolic link `name -> target` inside this directory.
    pub fn symlink_at(&self, target: &Path, name: impl AsRef<std::ffi::OsStr>) -> io::Result<()> {
        at::symlink(&self.dir, target, name.as_ref())
    }

    /// Create the file `name` here (which must not exist yet) with mode `mode`.
    pub fn create_new_mode_at(
        &self,
        name: impl AsRef<std::ffi::OsStr>,
        mode: u32,
    ) -> io::Result<fs::File> {
        at::create_new(&self.dir, name.as_ref(), mode)
    }

    /// Create the file `name` here, which must not exist yet, open for
    /// reading and writing. A symlink with that name is not followed.
    pub fn create_new_at(&self, name: impl AsRef<std::ffi::OsStr>) -> io::Result<fs::File> {
        at::create_new(&self.dir, name.as_ref(), 0o644)
    }

    /// Write `contents` to the file `name` here. The file is created new
    /// under a scratch name and renamed into place, so whatever had that
    /// name (a symlink, a FIFO, a directory) is replaced and never written
    /// through.
    pub fn write_file_at(
        &self,
        name: impl AsRef<std::ffi::OsStr>,
        contents: &[u8],
        executable: bool,
    ) -> io::Result<()> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let name = name.as_ref();
        let unique = format!(
            "{}.{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let mut scratch = std::ffi::OsString::from(".");
        scratch.push(name);
        scratch.push(format!(".{unique}.new"));
        let mode = if executable { 0o755 } else { 0o644 };
        let mut file = match at::create_new(&self.dir, &scratch, mode) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                self.remove_at(&scratch)?;
                at::create_new(&self.dir, &scratch, mode)?
            }
            other => other?,
        };
        let finished = file.write_all(contents).and_then(|()| {
            drop(file);
            match at::rename(&self.dir, &scratch, name) {
                // A directory cannot be replaced by a file.
                Err(_) if self.open_dir_at(name).is_ok() => {
                    self.remove_at(name)?;
                    at::rename(&self.dir, &scratch, name)
                }
                other => other,
            }
        });
        if finished.is_err() {
            let _ = at::unlink(&self.dir, &scratch);
        }
        finished
    }

    /// Replace the contents of an existing single-link regular file, keeping
    /// its permissions.
    pub fn overwrite_file_at(
        &self,
        name: impl AsRef<std::ffi::OsStr>,
        contents: &[u8],
    ) -> io::Result<()> {
        let name = name.as_ref();
        let mut file = checked_plain_file(at::open_write(&self.dir, name)?, Path::new(name))?;
        file.set_len(0)?;
        file.write_all(contents)
    }

    /// The regular file `name` here, open for reading. A symlink, FIFO,
    /// device or directory with that name is an error, checked on the open
    /// descriptor.
    pub fn open_file_at(&self, name: impl AsRef<std::ffi::OsStr>) -> io::Result<fs::File> {
        let name = name.as_ref();
        let file = at::open_read(&self.dir, name)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other(format!(
                "{} is not a regular file",
                name.to_string_lossy()
            )));
        }
        Ok(file)
    }

    /// The contents of the regular file `name` here, at most `max` bytes.
    pub fn read_file_at(&self, name: impl AsRef<std::ffi::OsStr>, max: u64) -> io::Result<Vec<u8>> {
        let name = name.as_ref();
        read_bounded(self.open_file_at(name)?, max, Path::new(name))
    }

    /// Remove whatever is called `name` here: a file, a symlink itself, or
    /// a directory with everything in it. Nothing is an error when the name
    /// does not exist.
    pub fn remove_at(&self, name: impl AsRef<std::ffi::OsStr>) -> io::Result<()> {
        let name = name.as_ref();
        match at::unlink(&self.dir, name) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                // Not a directory: the error is the answer.
                if self.open_dir_at(name).is_err() {
                    return Err(error);
                }
            }
        }
        // A directory. `std` deletes a tree without following symlinks, but
        // only by path, and this directory's path may have been swapped. So
        // the directory is first renamed, by descriptor, to a name nobody
        // else uses, and the tree with that name is what gets deleted: a
        // swapped path then holds no entry with that name.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let doomed = std::ffi::OsString::from(format!(
            ".swarm-removed.{}.{}.{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        at::rename(&self.dir, name, &doomed)?;
        match fs::remove_dir_all(self.path.join(&doomed)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Classify `name` inside this directory without following symlinks.
    pub fn entry_kind_at(&self, name: impl AsRef<std::ffi::OsStr>) -> io::Result<EntryKind> {
        let name = name.as_ref();
        if self.read_link_at(name).is_ok() {
            return Ok(EntryKind::Symlink);
        }
        match at::open_dir(&self.dir, name) {
            Ok(_) => return Ok(EntryKind::Dir),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Err(err),
            Err(_) => {}
        }
        match at::open_read(&self.dir, name) {
            Ok(file) => {
                if file.metadata()?.is_file() {
                    Ok(EntryKind::File)
                } else {
                    Ok(EntryKind::Other)
                }
            }
            Err(err) if err.raw_os_error() == Some(40) || err.raw_os_error() == Some(62) => {
                // ELOOP (Linux=40, macOS/BSD=62) means a symlink raced into place.
                Ok(EntryKind::Symlink)
            }
            Err(err)
                if err.kind() == io::ErrorKind::Unsupported
                    || matches!(err.raw_os_error(), Some(6 | 19 | 45 | 95 | 102)) =>
            {
                // Sockets and device nodes cannot be opened with openat(); verify
                // via lstat on the child path before classifying as Other.
                if let Ok(meta) = fs::symlink_metadata(self.opened_at().join(name)) {
                    let ft = meta.file_type();
                    if ft.is_symlink() {
                        return Ok(EntryKind::Symlink);
                    }
                    if ft.is_dir() {
                        return Ok(EntryKind::Dir);
                    }
                    if ft.is_file() {
                        return Ok(EntryKind::File);
                    }
                    return Ok(EntryKind::Other);
                }
                Err(err)
            }
            Err(err) => Err(err),
        }
    }

    /// List immediate names in the open directory, even if its path was replaced.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub fn list_names(&self) -> io::Result<Vec<std::ffi::OsString>> {
        at::list_names(&self.dir)
    }

    /// On other platforms, check the path's identity before listing it.
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub fn list_names(&self) -> io::Result<Vec<std::ffi::OsString>> {
        let current = Self::open(&self.path)?;
        if current.identity != self.identity {
            return Err(io::Error::other(format!(
                "{} changed while listing",
                self.path.display()
            )));
        }
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            names.push(entry.file_name());
        }
        Ok(names)
    }
}

/// Files named by a path below an open directory: every component is
/// resolved by descriptor and none may be a symlink.
impl DirHandle {
    fn split(relative: &Path) -> io::Result<(&Path, &std::ffi::OsStr)> {
        match (relative.parent(), relative.file_name()) {
            (Some(parent), Some(name)) => Ok((parent, name)),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} does not name a file", relative.display()),
            )),
        }
    }

    /// [`DirHandle::write_file_at`] for `relative`, creating the directories
    /// that lead to it.
    pub fn write_file_beneath(
        &self,
        relative: &Path,
        contents: &[u8],
        executable: bool,
    ) -> io::Result<()> {
        let (parent, name) = Self::split(relative)?;
        self.descend(parent, true)?
            .write_file_at(name, contents, executable)
    }

    /// [`DirHandle::create_new_at`] for `relative`, creating the directories
    /// that lead to it.
    pub fn create_new_beneath(&self, relative: &Path) -> io::Result<fs::File> {
        let (parent, name) = Self::split(relative)?;
        self.descend(parent, true)?.create_new_at(name)
    }

    /// [`DirHandle::overwrite_file_at`] for `relative`.
    pub fn overwrite_file_beneath(&self, relative: &Path, contents: &[u8]) -> io::Result<()> {
        let (parent, name) = Self::split(relative)?;
        self.descend(parent, false)?
            .overwrite_file_at(name, contents)
    }

    /// [`DirHandle::read_file_at`] for `relative`.
    pub fn read_file_beneath(&self, relative: &Path, max: u64) -> io::Result<Vec<u8>> {
        let (parent, name) = Self::split(relative)?;
        self.descend(parent, false)?.read_file_at(name, max)
    }

    /// [`DirHandle::remove_at`] for `relative`. A missing directory on the
    /// way means there is nothing to remove.
    pub fn remove_beneath(&self, relative: &Path) -> io::Result<()> {
        let (parent, name) = Self::split(relative)?;
        match self.descend(parent, false) {
            Ok(dir) => dir.remove_at(name),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

/// Where directory handles are not available [`DirHandle::open`] fails, so
/// none of these is ever reached. They exist so that callers compile.
#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    target_os = "linux",
    target_os = "android"
)))]
impl DirHandle {
    fn unsupported<T>() -> io::Result<T> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "directory handles are not available on this platform",
        ))
    }

    pub fn opened_at(&self) -> &Path {
        &self.path
    }

    pub fn open_dir_at(&self, _name: impl AsRef<std::ffi::OsStr>) -> io::Result<Self> {
        Self::unsupported()
    }

    pub fn create_dir_at(&self, _name: impl AsRef<std::ffi::OsStr>) -> io::Result<Self> {
        Self::unsupported()
    }

    pub fn descend(&self, _relative: &Path, _create: bool) -> io::Result<Self> {
        Self::unsupported()
    }

    pub fn create_new_at(&self, _name: impl AsRef<std::ffi::OsStr>) -> io::Result<fs::File> {
        Self::unsupported()
    }

    pub fn write_file_at(
        &self,
        _name: impl AsRef<std::ffi::OsStr>,
        _contents: &[u8],
        _executable: bool,
    ) -> io::Result<()> {
        Self::unsupported()
    }

    pub fn overwrite_file_at(
        &self,
        _name: impl AsRef<std::ffi::OsStr>,
        _contents: &[u8],
    ) -> io::Result<()> {
        Self::unsupported()
    }

    pub fn open_file_at(&self, _name: impl AsRef<std::ffi::OsStr>) -> io::Result<fs::File> {
        Self::unsupported()
    }

    pub fn read_file_at(
        &self,
        _name: impl AsRef<std::ffi::OsStr>,
        _max: u64,
    ) -> io::Result<Vec<u8>> {
        Self::unsupported()
    }

    pub fn remove_at(&self, _name: impl AsRef<std::ffi::OsStr>) -> io::Result<()> {
        Self::unsupported()
    }

    pub fn read_link_at(
        &self,
        _name: impl AsRef<std::ffi::OsStr>,
    ) -> io::Result<std::path::PathBuf> {
        Self::unsupported()
    }

    pub fn symlink_at(&self, _target: &Path, _name: impl AsRef<std::ffi::OsStr>) -> io::Result<()> {
        Self::unsupported()
    }

    pub fn create_new_mode_at(
        &self,
        _name: impl AsRef<std::ffi::OsStr>,
        _mode: u32,
    ) -> io::Result<fs::File> {
        Self::unsupported()
    }

    pub fn entry_kind_at(&self, _name: impl AsRef<std::ffi::OsStr>) -> io::Result<EntryKind> {
        Self::unsupported()
    }

    pub fn list_names(&self) -> io::Result<Vec<std::ffi::OsString>> {
        Self::unsupported()
    }
}

/// The directory that holds `relative` below `root`, and the file's name,
/// for platforms without directory handles: every directory on the way is
/// checked, by path, to be a real directory. That leaves the window between
/// the check and the use that a [`DirHandle`] closes.
fn parent_by_path(
    root: &Path,
    relative: &Path,
    create: bool,
) -> io::Result<(std::path::PathBuf, String)> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{} does not name a file inside the directory",
                relative.display()
            ),
        )
    };
    require_real_dir(root)?;
    let name = relative
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(invalid)?;
    let mut dir = root.to_path_buf();
    for part in relative.parent().ok_or_else(invalid)?.components() {
        let std::path::Component::Normal(part) = part else {
            return Err(invalid());
        };
        dir.push(part);
        if create {
            create_private_dir(&dir)?;
        } else {
            require_real_dir(&dir)?;
        }
    }
    Ok((dir, name.to_owned()))
}

/// [`DirHandle::write_file_beneath`] by path, where handles do not exist.
pub fn write_beneath_by_path(
    root: &Path,
    relative: &Path,
    contents: &[u8],
    executable: bool,
) -> io::Result<()> {
    let (dir, name) = parent_by_path(root, relative, true)?;
    write_private_file(&dir, &name, contents, executable)
}

/// [`DirHandle::descend`] with `create`, by path, where handles do not exist.
pub fn create_dir_beneath_by_path(root: &Path, relative: &Path) -> io::Result<()> {
    parent_by_path(root, &relative.join("file"), true).map(|_| ())
}

/// [`DirHandle::create_new_beneath`] by path, where handles do not exist.
pub fn create_new_beneath_by_path(root: &Path, relative: &Path) -> io::Result<fs::File> {
    let (dir, name) = parent_by_path(root, relative, true)?;
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(dir.join(name))
}

/// [`DirHandle::overwrite_file_beneath`] by path, where handles do not exist.
pub fn overwrite_beneath_by_path(root: &Path, relative: &Path, contents: &[u8]) -> io::Result<()> {
    let (dir, name) = parent_by_path(root, relative, false)?;
    let path = dir.join(name);
    if !fs::symlink_metadata(&path).is_ok_and(|meta| plain_file(&meta)) {
        return Err(not_plain_file(&path));
    }
    let mut file = open_plain_no_follow(&path, fs::OpenOptions::new().write(true))?;
    file.set_len(0)?;
    file.write_all(contents)
}

/// [`DirHandle::read_file_beneath`] by path, where handles do not exist.
pub fn read_beneath_by_path(root: &Path, relative: &Path, max: u64) -> io::Result<Vec<u8>> {
    let (dir, name) = parent_by_path(root, relative, false)?;
    read_no_follow(&dir.join(name), max)
}

/// [`DirHandle::remove_beneath`] by path, where handles do not exist.
pub fn remove_beneath_by_path(root: &Path, relative: &Path) -> io::Result<()> {
    match parent_by_path(root, relative, false) {
        Ok((dir, name)) => remove_no_follow(&dir.join(name)),
        Err(error) => {
            // Nothing to remove when a directory on the way is missing.
            let parent_exists = relative
                .parent()
                .is_some_and(|parent| fs::symlink_metadata(root.join(parent)).is_ok());
            if error.kind() == io::ErrorKind::InvalidInput || parent_exists {
                Err(error)
            } else {
                Ok(())
            }
        }
    }
}

/// True when `meta` is a regular file with a single name. A second hard link
/// may be a name the worker gave to somebody else's file.
fn plain_file(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.is_file() && meta.nlink() == 1
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn not_plain_file(path: &Path) -> io::Error {
    io::Error::other(format!(
        "{} is not a single-link regular file",
        path.display()
    ))
}

/// Check the descriptor itself. The name may have changed since any path check.
fn checked_plain_file(file: fs::File, path: &Path) -> io::Result<fs::File> {
    if plain_file(&file.metadata()?) {
        Ok(file)
    } else {
        Err(not_plain_file(path))
    }
}

/// Never truncate on open: a hard link would lose its contents before the check.
fn open_plain_no_follow(path: &Path, options: &mut fs::OpenOptions) -> io::Result<fs::File> {
    options.truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(O_NOFOLLOW | O_NONBLOCK);
    }
    checked_plain_file(options.open(path)?, path)
}

/// Open `path`, in a directory a worker can write to, for appending. A
/// symlink, a hard link to another file, a FIFO or a directory planted there
/// is removed first and the file is created new. If a replacement races the
/// open, only a single-link regular file can be returned.
pub fn append_no_follow(path: &Path) -> io::Result<fs::File> {
    match fs::symlink_metadata(path) {
        Ok(meta) if plain_file(&meta) => {}
        Ok(_) => remove_no_follow(path)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    open_plain_no_follow(path, fs::OpenOptions::new().append(true).create(true))
}

/// Copy `from` to `to` without following links at either end. Skip the copy
/// with `Ok(false)` unless `from` names a single-link regular file.
pub fn copy_no_follow(from: &Path, to: &Path) -> io::Result<bool> {
    if !fs::symlink_metadata(from).is_ok_and(|meta| plain_file(&meta)) {
        return Ok(false);
    }
    let mut source = open_plain_no_follow(from, fs::OpenOptions::new().read(true))?;
    let mut target = create_no_follow(to)?;
    io::copy(&mut source, &mut target)?;
    Ok(true)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn appends_and_copies_never_reach_through_links() {
        let root = std::env::temp_dir().join(format!(
            "swarm-nofollow-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        fs::create_dir_all(&root).unwrap();
        let victim = root.join("victim.txt");
        fs::write(&victim, "keep\n").unwrap();

        let log = root.join("test.log");
        std::os::unix::fs::symlink(&victim, &log).unwrap();
        append_no_follow(&log).unwrap().write_all(b"one\n").unwrap();
        append_no_follow(&log).unwrap().write_all(b"two\n").unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "one\ntwo\n");

        let hard = root.join("hard.log");
        fs::hard_link(&victim, &hard).unwrap();
        append_no_follow(&hard).unwrap().write_all(b"x\n").unwrap();
        assert_eq!(fs::read_to_string(&hard).unwrap(), "x\n");

        let kept = root.join("kept.log");
        std::os::unix::fs::symlink(&victim, &kept).unwrap();
        assert!(copy_no_follow(&log, &kept).unwrap());
        assert_eq!(fs::read_to_string(&kept).unwrap(), "one\ntwo\n");
        let link = root.join("link.log");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        assert!(!copy_no_follow(&link, &root.join("copy.log")).unwrap());

        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep\n");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_directory_handle_survives_its_path_being_swapped() {
        if !DIR_HANDLES {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "swarm-dirhandle-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let tree = root.join("tree");
        let outside = root.join("outside");
        fs::create_dir_all(&tree).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(tree.join("mine.txt"), "mine\n").unwrap();
        fs::write(outside.join("precious.txt"), "precious\n").unwrap();

        // A file and a symlink are refused, and the identity is the inode.
        assert!(DirHandle::open(&tree.join("mine.txt")).is_err());
        let link = root.join("link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert!(DirHandle::open(&link).is_err());
        let handle = DirHandle::open(&tree).unwrap();
        {
            use std::os::unix::fs::MetadataExt;
            let meta = fs::metadata(&tree).unwrap();
            assert_eq!(handle.identity, (meta.dev(), meta.ino()));
            assert_ne!(handle.identity, DirHandle::open(&outside).unwrap().identity);
        }

        // The path is swapped after the check: the child still runs in the
        // directory that was opened.
        let mut cmd = std::process::Command::new("ls");
        cmd.current_dir(&root);
        handle.enter_in(&mut cmd);
        fs::rename(&tree, root.join("tree.real")).unwrap();
        std::os::unix::fs::symlink(&outside, &tree).unwrap();
        let listed = String::from_utf8(cmd.output().unwrap().stdout).unwrap();
        assert_eq!(listed.trim(), "mine.txt");
        let _ = fs::remove_dir_all(&root);
    }

    fn scratch(label: &str) -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "swarm-nofollow-{label}-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        fs::create_dir_all(&root).unwrap();
        root.canonicalize().unwrap()
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn autonomy_names_lists_original_after_symlink_swap() {
        let root = scratch("names-swap");
        let tree = root.join("tree");
        let outside = root.join("outside");
        fs::create_dir(&tree).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret"), b"").unwrap();
        let handle = DirHandle::open(&tree).unwrap();
        let moved = root.join("moved");
        fs::rename(&tree, &moved).unwrap();
        std::os::unix::fs::symlink(&outside, &tree).unwrap();
        fs::write(moved.join("original"), b"").unwrap();
        assert_eq!(handle.list_names().unwrap(), ["original"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn autonomy_names_preserves_invalid_utf8() {
        use std::os::unix::ffi::OsStringExt;
        let root = scratch("names-bytes");
        let name = std::ffi::OsString::from_vec(vec![b'a', 0xff]);
        fs::write(root.join(&name), b"").unwrap();
        assert_eq!(
            DirHandle::open(&root).unwrap().list_names().unwrap(),
            [name]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn autonomy_names_repeated_listings_start_at_the_beginning() {
        let root = scratch("names-repeat");
        let handle = DirHandle::open(&root).unwrap();
        let other = handle.try_clone().unwrap();
        assert!(handle.list_names().unwrap().is_empty());
        fs::write(root.join(".hidden"), b"").unwrap();
        fs::create_dir(root.join("child")).unwrap();
        for dir in [&handle, &other, &handle] {
            let mut names = dir.list_names().unwrap();
            names.sort();
            assert_eq!(names, [".hidden", "child"]);
        }
        fs::remove_dir_all(root).unwrap();
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn p0_nofollow_rejected_overwrites_preserve_victim_bytes() {
        let root = scratch("hard-link");
        let victim = root.join("victim");
        let name = Path::new("alias");
        let alias = root.join(name);
        fs::write(&victim, b"keep these bytes").unwrap();
        fs::hard_link(&victim, &alias).unwrap();

        if DIR_HANDLES {
            let dir = DirHandle::open(&root).unwrap();
            assert!(dir.overwrite_file_beneath(name, b"x").is_err());
            assert_eq!(fs::read(&victim).unwrap(), b"keep these bytes");
        }
        assert!(overwrite_beneath_by_path(&root, name, b"x").is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"keep these bytes");

        let dest = root.join("dest");
        fs::write(&dest, b"unchanged").unwrap();
        assert!(!copy_no_follow(&alias, &dest).unwrap());
        assert_eq!(fs::read(&dest).unwrap(), b"unchanged");
        assert!(copy_no_follow(&dest, &alias).unwrap());
        assert_eq!(fs::read(&alias).unwrap(), b"unchanged");
        assert_eq!(fs::read(&victim).unwrap(), b"keep these bytes");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn p0_nofollow_checks_the_open_descriptor_after_a_swap() {
        let root = scratch("swap");
        let victim = root.join("victim");
        let log = root.join("log");
        fs::write(&victim, b"keep").unwrap();
        fs::hard_link(&victim, &log).unwrap();
        // Exercise the open step as if the link arrived just after the path check.
        assert!(
            open_plain_no_follow(&log, fs::OpenOptions::new().append(true).create(true)).is_err()
        );
        assert!(open_plain_no_follow(&log, fs::OpenOptions::new().read(true)).is_err());
        assert!(open_plain_no_follow(&log, fs::OpenOptions::new().write(true)).is_err());

        // Even a safe name at validation time cannot vouch for an earlier open.
        let file = fs::OpenOptions::new().write(true).open(&log).unwrap();
        fs::rename(&log, root.join("moved")).unwrap();
        fs::write(&log, b"replacement").unwrap();
        assert!(checked_plain_file(file, &log).is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"keep");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn p0_nofollow_fifo_is_skipped_for_copy_and_replaced_for_append() {
        let root = scratch("fifo");
        let fifo = root.join("fifo");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        // No peer: neither open should wait if a FIFO races into place.
        assert!(open_plain_no_follow(&fifo, fs::OpenOptions::new().read(true)).is_err());
        assert!(open_plain_no_follow(&fifo, fs::OpenOptions::new().append(true)).is_err());
        let dest = root.join("dest");
        assert!(!copy_no_follow(&fifo, &dest).unwrap());
        assert!(!dest.exists());
        if DIR_HANDLES {
            let dir = DirHandle::open(&root).unwrap();
            assert!(dir.overwrite_file_at("fifo", b"x").is_err());
        }
        append_no_follow(&fifo)
            .unwrap()
            .write_all(b"fresh")
            .unwrap();
        assert_eq!(read_file_no_follow(&fifo).unwrap(), b"fresh");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn p0_nofollow_regular_files_keep_mode_and_truncate_before_append() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("regular");
        let name = Path::new("log");
        let log = root.join(name);
        fs::write(&log, b"old trailing bytes").unwrap();
        fs::set_permissions(&log, fs::Permissions::from_mode(0o750)).unwrap();
        overwrite_beneath_by_path(&root, name, b"short").unwrap();
        assert_eq!(fs::read(&log).unwrap(), b"short");
        if DIR_HANDLES {
            let dir = DirHandle::open(&root).unwrap();
            dir.overwrite_file_at("log", b"").unwrap();
            assert_eq!(fs::metadata(&log).unwrap().len(), 0);
        }
        assert_eq!(
            fs::metadata(&log).unwrap().permissions().mode() & 0o777,
            0o750
        );
        append_no_follow(&log).unwrap().write_all(b"one").unwrap();
        append_no_follow(&log).unwrap().write_all(b"two").unwrap();
        let copy = root.join("copy");
        assert!(copy_no_follow(&log, &copy).unwrap());
        let expected = if DIR_HANDLES { "onetwo" } else { "shortonetwo" };
        assert_eq!(fs::read_to_string(&log).unwrap(), expected);
        assert_eq!(fs::read_to_string(&copy).unwrap(), expected);
        fs::remove_dir_all(root).unwrap();
    }

    /// A worker-writable file the coordinator reads back may be swapped for
    /// a symlink to somebody else's file, or for a FIFO that would block the
    /// read forever.
    #[test]
    fn reads_refuse_links_fifos_and_oversized_files() {
        let root = scratch("read");
        let secret = root.join("secret");
        fs::write(&secret, "secret\n").unwrap();
        let plain = root.join("plain");
        fs::write(&plain, "0123456789").unwrap();
        assert_eq!(read_no_follow(&plain, 10).unwrap(), b"0123456789");
        assert!(read_no_follow(&plain, 9).is_err());
        assert_eq!(read_text_no_follow(&plain).unwrap(), "0123456789");

        let link = root.join("link");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        assert!(read_no_follow(&link, 100).is_err());
        assert!(read_file_no_follow(&link).is_err());
        assert_eq!(read_control_file(&link), None);
        assert!(read_no_follow(&root, 100).is_err());
        assert!(read_no_follow(&root.join("missing"), 100).is_err());

        let fifo = root.join("fifo");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        // Nobody ever writes to the FIFO: a blocking open would hang here.
        assert!(read_no_follow(&fifo, 100).is_err());
        assert_eq!(read_control_file(&fifo), None);
        if DIR_HANDLES {
            let dir = DirHandle::open(&root).unwrap();
            assert_eq!(dir.read_file_at("plain", 10).unwrap(), b"0123456789");
            assert!(dir.read_file_at("plain", 9).is_err());
            assert!(dir.read_file_at("link", 100).is_err());
            assert!(dir.read_file_at("fifo", 100).is_err());
            assert!(dir.read_file_at("../plain", 100).is_err());
            assert!(dir.read_file_at("", 100).is_err());
        }
        let _ = fs::remove_dir_all(&root);
    }

    /// The directory a helper script is written into (`<checkout>/.swarm`)
    /// belongs to the worker, who can replace it with a symlink at any time.
    #[test]
    fn a_file_is_written_into_the_directory_that_was_opened() {
        if !DIR_HANDLES {
            return;
        }
        let root = scratch("write");
        let tree = root.join("tree");
        let outside = root.join("outside");
        fs::create_dir_all(tree.join(".swarm")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("land"), "precious\n").unwrap();

        // The directory is swapped after it was opened: the write still goes
        // to the directory that was checked.
        let swarm = DirHandle::open(&tree.join(".swarm")).unwrap();
        fs::rename(tree.join(".swarm"), tree.join("real-swarm")).unwrap();
        std::os::unix::fs::symlink(&outside, tree.join(".swarm")).unwrap();
        swarm.write_file_at("land", b"#!/bin/sh\n", true).unwrap();
        assert_eq!(
            fs::read_to_string(tree.join("real-swarm/land")).unwrap(),
            "#!/bin/sh\n"
        );
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(tree.join("real-swarm/land"))
                .unwrap()
                .permissions()
                .mode();
            assert_ne!(mode & 0o100, 0, "{mode:o}");
        }
        assert_eq!(entries(&tree.join("real-swarm")), ["land"]);
        assert_eq!(
            fs::read_to_string(outside.join("land")).unwrap(),
            "precious\n"
        );

        // Opening by path now finds the symlink and refuses it, and so does
        // every step of a walk from the checkout.
        assert!(write_private_file(&tree.join(".swarm"), "land", b"x", false).is_err());
        let checkout = DirHandle::open(&tree).unwrap();
        assert!(checkout
            .write_file_beneath(Path::new(".swarm/land"), b"x", false)
            .is_err());
        assert!(checkout
            .read_file_beneath(Path::new(".swarm/land"), 100)
            .is_err());
        assert!(checkout
            .overwrite_file_beneath(Path::new(".swarm/land"), b"x")
            .is_err());
        assert!(checkout.remove_beneath(Path::new(".swarm/land")).is_err());
        assert!(checkout
            .write_file_beneath(Path::new("../outside/land"), b"x", false)
            .is_err());
        assert!(checkout
            .write_file_beneath(Path::new("/etc/land"), b"x", false)
            .is_err());
        assert_eq!(
            fs::read_to_string(outside.join("land")).unwrap(),
            "precious\n"
        );
        assert_eq!(entries(&outside), ["land"]);

        // The checkout itself is swapped after it was opened.
        fs::rename(&tree, root.join("tree.real")).unwrap();
        std::os::unix::fs::symlink(&outside, &tree).unwrap();
        checkout
            .write_file_beneath(Path::new("notes/deep/one.txt"), b"one\n", false)
            .unwrap();
        assert_eq!(
            fs::read_to_string(root.join("tree.real/notes/deep/one.txt")).unwrap(),
            "one\n"
        );
        assert_eq!(
            checkout
                .read_file_beneath(Path::new("notes/deep/one.txt"), 100)
                .unwrap(),
            b"one\n"
        );
        assert_eq!(entries(&outside), ["land"]);
        let _ = fs::remove_dir_all(&root);
    }

    /// Whatever a worker left under the name of a file is replaced, never
    /// written through and never followed when it is removed.
    #[test]
    fn writes_and_removals_replace_what_is_in_the_way() {
        if !DIR_HANDLES {
            return;
        }
        let root = scratch("replace");
        let dir = root.join("dir");
        fs::create_dir_all(&dir).unwrap();
        let victim = root.join("victim");
        fs::write(&victim, "keep\n").unwrap();
        let kept_dir = root.join("kept-dir");
        fs::create_dir_all(&kept_dir).unwrap();
        fs::write(kept_dir.join("inside"), "keep\n").unwrap();
        let handle = DirHandle::open(&dir).unwrap();

        // A symlink to a file, a dangling symlink and a directory.
        std::os::unix::fs::symlink(&victim, dir.join("a")).unwrap();
        std::os::unix::fs::symlink(root.join("created-through-link"), dir.join("b")).unwrap();
        fs::create_dir_all(dir.join("c/nested")).unwrap();
        fs::write(dir.join("c/nested/file"), "old\n").unwrap();
        for name in ["a", "b", "c"] {
            handle.write_file_at(name, b"new\n", false).unwrap();
            let meta = fs::symlink_metadata(dir.join(name)).unwrap();
            assert!(meta.is_file(), "{name}");
            assert_eq!(fs::read_to_string(dir.join(name)).unwrap(), "new\n");
        }
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep\n");
        assert!(!root.join("created-through-link").exists());
        assert_eq!(entries(&dir), ["a", "b", "c"]);

        // Replacing contents in place keeps the mode and refuses a link.
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.join("a"), fs::Permissions::from_mode(0o755)).unwrap();
            handle.overwrite_file_at("a", b"again\n").unwrap();
            assert_eq!(fs::read_to_string(dir.join("a")).unwrap(), "again\n");
            let mode = fs::metadata(dir.join("a")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
        std::os::unix::fs::symlink(&victim, dir.join("d")).unwrap();
        assert!(handle.overwrite_file_at("d", b"x").is_err());
        assert!(handle.overwrite_file_at("missing", b"x").is_err());
        assert!(handle.create_new_at("d").is_err());
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep\n");

        // Removal: the link itself, a whole directory, and nothing at all.
        std::os::unix::fs::symlink(&kept_dir, dir.join("e")).unwrap();
        fs::create_dir_all(dir.join("f/nested")).unwrap();
        fs::write(dir.join("f/nested/file"), "old\n").unwrap();
        for name in ["d", "e", "f", "missing"] {
            handle.remove_at(name).unwrap();
            assert!(fs::symlink_metadata(dir.join(name)).is_err(), "{name}");
        }
        assert_eq!(entries(&dir), ["a", "b", "c"]);
        assert_eq!(
            fs::read_to_string(kept_dir.join("inside")).unwrap(),
            "keep\n"
        );
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep\n");

        // A directory is only ever created or entered as a real directory.
        std::os::unix::fs::symlink(&kept_dir, dir.join("g")).unwrap();
        assert!(handle.create_dir_at("g").is_err());
        assert!(handle.open_dir_at("g").is_err());
        assert!(handle.create_dir_at("a").is_err());
        handle.create_dir_at("h").unwrap();
        handle.create_dir_at("h").unwrap();
        assert!(dir.join("h").is_dir());
        assert_eq!(entries(&kept_dir), ["inside"]);
        let _ = fs::remove_dir_all(&root);
    }

    /// The same guarantees, minus the race, from the path-based versions
    /// used where directory handles do not exist.
    #[test]
    fn the_path_based_fallbacks_refuse_links_on_the_way() {
        let root = scratch("by-path");
        let tree = root.join("tree");
        let outside = root.join("outside");
        fs::create_dir_all(&tree).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("land"), "precious\n").unwrap();
        let rel = Path::new(".swarm/land");

        write_beneath_by_path(&tree, rel, b"one\n", true).unwrap();
        assert_eq!(read_beneath_by_path(&tree, rel, 100).unwrap(), b"one\n");
        overwrite_beneath_by_path(&tree, rel, b"two\n").unwrap();
        assert_eq!(fs::read_to_string(tree.join(rel)).unwrap(), "two\n");
        remove_beneath_by_path(&tree, rel).unwrap();
        remove_beneath_by_path(&tree, rel).unwrap();
        remove_beneath_by_path(&tree, Path::new("no-such-dir/file")).unwrap();
        assert!(!tree.join(rel).exists());

        fs::remove_dir_all(tree.join(".swarm")).unwrap();
        std::os::unix::fs::symlink(&outside, tree.join(".swarm")).unwrap();
        assert!(write_beneath_by_path(&tree, rel, b"x", false).is_err());
        assert!(overwrite_beneath_by_path(&tree, rel, b"x").is_err());
        assert!(read_beneath_by_path(&tree, rel, 100).is_err());
        assert!(remove_beneath_by_path(&tree, rel).is_err());
        assert!(write_beneath_by_path(&tree, Path::new("../outside/land"), b"x", false).is_err());
        assert!(
            write_beneath_by_path(&root.join("tree/.swarm"), Path::new("land"), b"x", false)
                .is_err()
        );
        assert_eq!(
            fs::read_to_string(outside.join("land")).unwrap(),
            "precious\n"
        );
        assert_eq!(entries(&outside), ["land"]);
        let _ = fs::remove_dir_all(&root);
    }
}
