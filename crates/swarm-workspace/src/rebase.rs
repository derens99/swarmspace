//! Fast Cargo `.fingerprint` and `.d` path-prefix rebasing with mtime preservation.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;

#[allow(unused_imports)]
pub(crate) use crate::times::SavedTimes;
pub(crate) use crate::times::{read_file_times, set_file_times};

/// Summary statistics returned by [`rebase_cargo_paths`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RebaseStats {
    pub files_scanned: usize,
    pub files_rewritten: usize,
    pub bytes_replaced: usize,
}

/// Skip files larger than 16 MiB so unexpected huge artifacts are never loaded.
const MAX_TEXT_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Spawn bounded worker threads once there are enough candidate files to justify it.
const PARALLEL_THRESHOLD: usize = 16;
const MAX_WORKERS: usize = 8;

/// Rewrites occurrences of `old_root` to `new_root` in Cargo metadata text files
/// (`.fingerprint/*.json`, `deps/*.d`, `build/` metadata, and `*.d` dep-info files)
/// under `target_dir` while preserving exact file mtimes and skipping binary artifacts.
pub fn rebase_cargo_paths(
    old_root: &Path,
    new_root: &Path,
    target_dir: &Path,
) -> io::Result<RebaseStats> {
    let old_str = normalize_root_str(old_root)?;
    let new_str = normalize_root_str(new_root)?;

    if old_str.is_empty() || old_str == new_str {
        return Ok(RebaseStats::default());
    }

    match fs::symlink_metadata(target_dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("not a directory: {}", target_dir.display()),
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(RebaseStats::default()),
        Err(e) => return Err(e),
    }

    let mut candidates = Vec::new();
    collect_rebase_candidates(target_dir, DirContext::Root, &mut candidates)?;

    if candidates.is_empty() {
        return Ok(RebaseStats::default());
    }

    let old_json = json_escape(&old_str);
    let new_json = json_escape(&new_str);
    let patterns = RebasePatterns {
        old_raw: &old_str,
        new_raw: &new_str,
        old_json: &old_json,
        new_json: &new_json,
    };

    if candidates.len() < PARALLEL_THRESHOLD {
        return rebase_slice(&candidates, &patterns);
    }

    let workers = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(MAX_WORKERS)
        .min(candidates.len());
    let chunk_size = candidates.len().div_ceil(workers);

    thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for chunk in candidates.chunks(chunk_size) {
            handles.push(scope.spawn(move || rebase_slice(chunk, &patterns)));
        }
        let mut total = RebaseStats::default();
        for handle in handles {
            let partial = handle
                .join()
                .map_err(|_| io::Error::other("rebase worker thread panicked"))??;
            total.files_scanned += partial.files_scanned;
            total.files_rewritten += partial.files_rewritten;
            total.bytes_replaced += partial.bytes_replaced;
        }
        Ok(total)
    })
}

#[derive(Clone, Copy)]
enum DirContext {
    Root,
    Fingerprint,
    Deps,
    Build,
    Other,
}

#[derive(Clone, Copy)]
struct RebasePatterns<'a> {
    old_raw: &'a str,
    new_raw: &'a str,
    old_json: &'a str,
    new_json: &'a str,
}

fn normalize_root_str(path: &Path) -> io::Result<String> {
    let raw = path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path must be valid UTF-8"))?;
    if raw.len() > 1 {
        Ok(raw.trim_end_matches(['/', '\\']).to_owned())
    } else {
        Ok(raw.to_owned())
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out
}

fn should_skip_dir(name: &str) -> bool {
    matches!(
        name,
        "incremental" | ".git" | "doc" | "package" | "tmp" | "out"
    ) || name.ends_with(".dSYM")
}

fn is_binary_extension(ext: &str) -> bool {
    matches!(
        ext,
        "rlib"
            | "rmeta"
            | "o"
            | "a"
            | "so"
            | "dylib"
            | "dll"
            | "exe"
            | "pdb"
            | "lib"
            | "bin"
            | "wasm"
            | "lock"
            | "timestamp"
            | "bc"
            | "ll"
            | "s"
            | "class"
            | "jar"
            | "png"
            | "jpg"
            | "jpeg"
            | "gz"
            | "tar"
            | "zip"
            | "zst"
    )
}

fn is_candidate_file(path: &Path, ctx: DirContext) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if is_binary_extension(ext) {
            return false;
        }
        return matches!(ext, "d" | "json" | "dep" | "txt");
    }
    // Extensionless files: only inspect known Cargo text metadata in build/ dirs.
    // Skip compiled executables, Cargo binary `dep-*` files, and hash stamps.
    matches!(ctx, DirContext::Build) && matches!(name, "output" | "root-output" | "stderr")
}

fn collect_rebase_candidates(
    dir: &Path,
    ctx: DirContext,
    out: &mut Vec<PathBuf>,
) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if kind.is_dir() {
            let Some(name) = entry.file_name().into_string().ok() else {
                continue;
            };
            if should_skip_dir(&name) {
                continue;
            }
            let next_ctx = match name.as_str() {
                ".fingerprint" => DirContext::Fingerprint,
                "deps" | "examples" => DirContext::Deps,
                "build" => DirContext::Build,
                _ => match ctx {
                    DirContext::Fingerprint => DirContext::Fingerprint,
                    DirContext::Build => DirContext::Build,
                    DirContext::Deps => DirContext::Deps,
                    _ => DirContext::Other,
                },
            };
            collect_rebase_candidates(&path, next_ctx, out)?;
        } else if kind.is_file() && is_candidate_file(&path, ctx) {
            out.push(path);
        }
    }
    Ok(())
}

fn rebase_slice(files: &[PathBuf], patterns: &RebasePatterns<'_>) -> io::Result<RebaseStats> {
    let mut stats = RebaseStats::default();
    // Make depfiles escape spaces in both targets and prerequisites.
    let old_dep = patterns.old_raw.replace(' ', r"\ ");
    let new_dep = patterns.new_raw.replace(' ', r"\ ");
    let escape_spaces = old_dep != patterns.old_raw || new_dep != patterns.new_raw;
    for path in files {
        let meta = match fs::symlink_metadata(path) {
            Ok(m) if m.is_file() => m,
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if meta.len() == 0 || meta.len() > MAX_TEXT_FILE_BYTES {
            continue;
        }
        let bytes = fs::read(path)?;
        // Never touch binary files (e.g. Cargo binary `dep-*` files or objects with NULs).
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        stats.files_scanned += 1;

        let rewritten = match path.extension().and_then(|e| e.to_str()) {
            Some("d") if escape_spaces => {
                replace_path_prefix(text, &old_dep, &new_dep, TextKind::Depfile).or_else(|| {
                    // Also accept unescaped source paths from earlier rebases.
                    if old_dep == patterns.old_raw {
                        return None;
                    }
                    replace_path_prefix(text, patterns.old_raw, &new_dep, TextKind::Depfile)
                })
            }
            Some("d") => rewrite_text(text, patterns, TextKind::Depfile),
            Some("json") => rewrite_text(text, patterns, TextKind::Json),
            _ => rewrite_text(text, patterns, TextKind::Plain),
        };
        if let Some((updated, bytes_replaced)) = rewritten {
            let saved_times = read_file_times(&meta);
            fs::write(path, updated.as_bytes())?;
            set_file_times(path, saved_times)?;
            stats.files_rewritten += 1;
            stats.bytes_replaced += bytes_replaced;
        }
    }
    Ok(stats)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextKind {
    Plain,
    Json,
    Depfile,
}

fn rewrite_text(
    text: &str,
    patterns: &RebasePatterns<'_>,
    kind: TextKind,
) -> Option<(String, usize)> {
    let replace = |old, new| replace_path_prefix(text, old, new, kind);
    if patterns.old_json == patterns.old_raw {
        let new = if kind == TextKind::Json {
            patterns.new_json
        } else {
            patterns.new_raw
        };
        return replace(patterns.old_raw, new);
    }

    if kind == TextKind::Json {
        if let Some(res) = replace(patterns.old_json, patterns.new_json) {
            return Some(res);
        }
        replace(patterns.old_raw, patterns.new_raw)
    } else {
        if let Some(res) = replace(patterns.old_raw, patterns.new_raw) {
            return Some(res);
        }
        replace(patterns.old_json, patterns.new_json)
    }
}

fn is_leading_boundary(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t'
            | b'\n'
            | b'\r'
            | b'"'
            | b'\''
            | b'='
            | b':'
            | b','
            | b';'
            | b'('
            | b'['
            | b'{'
    )
}

fn is_trailing_boundary(b: u8) -> bool {
    matches!(
        b,
        b'/' | b'\\'
            | b' '
            | b'\t'
            | b'\n'
            | b'\r'
            | b'"'
            | b'\''
            | b':'
            | b','
            | b';'
            | b')'
            | b']'
            | b'}'
    )
}

fn replace_path_prefix(
    input: &str,
    old: &str,
    new: &str,
    kind: TextKind,
) -> Option<(String, usize)> {
    if old.is_empty() || !input.contains(old) {
        return None;
    }
    let bytes = input.as_bytes();
    let mut out = String::new();
    let mut last = 0;
    let mut replaced_bytes = 0;

    for (idx, _) in input.match_indices(old) {
        if idx < last {
            continue;
        }
        let end = idx + old.len();
        let leading_ok = idx == 0 || is_leading_boundary(bytes[idx - 1]);
        let suffix = &input[end..];
        let trailing_ok = match kind {
            // In JSON, spaces and punctuation can continue the same path component.
            TextKind::Json => {
                suffix.starts_with(['"', '/'])
                    || suffix.starts_with(r"\\")
                    || suffix.starts_with(r"\/")
            }
            // A Make-escaped space continues the current filename.
            TextKind::Depfile if suffix.starts_with(r"\ ") => false,
            _ => end == bytes.len() || is_trailing_boundary(bytes[end]),
        };
        if !leading_ok || !trailing_ok {
            continue;
        }
        if out.is_empty() && last == 0 {
            out.reserve(input.len());
        }
        out.push_str(&input[last..idx]);
        out.push_str(new);
        last = end;
        replaced_bytes += old.len();
    }

    if replaced_bytes == 0 {
        return None;
    }
    out.push_str(&input[last..]);
    Some((out, replaced_bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depfile_preserves_sibling_paths_with_escaped_spaces() {
        let dir =
            std::env::temp_dir().join(format!("swarm-rebase-siblings-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let dep = dir.join("lib.d");
        for (root, expected) in [("/slot", "/slot"), ("/work tree", "/work\\ tree")] {
            fs::write(
                &dep,
                "/repo/lib: /repo/src /repo\\ shared/api /repo-shared/api\n",
            )
            .unwrap();
            rebase_cargo_paths(Path::new("/repo"), Path::new(root), &dir).unwrap();
            assert_eq!(
                fs::read_to_string(&dep).unwrap(),
                format!("{expected}/lib: {expected}/src /repo\\ shared/api /repo-shared/api\n")
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn depfile_spaces_survive_repeated_rebasing() {
        let dir = std::env::temp_dir().join(format!("swarm-rebase-spaces-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let dep = dir.join("lib.d");
        let plain = dir.join("paths.txt");
        let input = "/repo/lib.rlib: /repo/src/lib.rs /vendor/api.rs\n";
        fs::write(&dep, input).unwrap();
        fs::write(&plain, input).unwrap();

        let repo = Path::new("/repo");
        let slot = Path::new("/work tree/slot one");
        rebase_cargo_paths(repo, slot, &dir).unwrap();
        assert_eq!(
            fs::read_to_string(&dep).unwrap(),
            "/work\\ tree/slot\\ one/lib.rlib: /work\\ tree/slot\\ one/src/lib.rs /vendor/api.rs\n"
        );
        assert_eq!(
            fs::read_to_string(&plain).unwrap(),
            input.replace("/repo", "/work tree/slot one")
        );

        rebase_cargo_paths(slot, repo, &dir).unwrap();
        assert_eq!(fs::read_to_string(&dep).unwrap(), input);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn json_paths_preserve_sibling_names_with_spaces_and_punctuation() {
        let patterns = RebasePatterns {
            old_raw: "/repo",
            new_raw: "/slot",
            old_json: "/repo",
            new_json: "/slot",
        };
        let input = r#"["/repo","/repo/build.rs","/repo shared/data","/repo-old","/repo,copy","/repo\"copy"]"#;
        let (output, count) = rewrite_text(input, &patterns, TextKind::Json).unwrap();
        assert_eq!(
            output,
            r#"["/slot","/slot/build.rs","/repo shared/data","/repo-old","/repo,copy","/repo\"copy"]"#
        );
        assert_eq!(count, 2 * "/repo".len());

        let (plain, _) = rewrite_text("/repo /repo/src", &patterns, TextKind::Plain).unwrap();
        assert_eq!(plain, "/slot /slot/src");
    }

    #[test]
    fn only_json_escapes_a_quoted_destination_when_source_is_plain() {
        let old = "/cache";
        let new = r#"/work/a"b"#;
        let patterns = RebasePatterns {
            old_raw: old,
            new_raw: new,
            old_json: &json_escape(old),
            new_json: &json_escape(new),
        };

        let (json, _) =
            rewrite_text(r#"{"path":"/cache/src"}"#, &patterns, TextKind::Json).unwrap();
        assert_eq!(json, r#"{"path":"/work/a\"b/src"}"#);
        let (plain, _) = rewrite_text("/cache/src", &patterns, TextKind::Plain).unwrap();
        assert_eq!(plain, r#"/work/a"b/src"#);
    }
}
