//! Only a trusted file outside the checkout can authorize goal checks and repairs.

use super::invalid_data;
use crate::json::{parse_json, JsonVal};
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use swarm_workspace::nofollow;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub checks: Vec<Check>,
    /// One trusted command with per-check outcomes on stdout.
    pub suite: Option<String>,
    /// Exact repository-relative files. An empty list disables repair.
    /// Recheck confinement when accessing them in a worker checkout.
    pub repair_paths: Vec<String>,
    /// Exact files workers may modify. Empty for legacy policies.
    pub work_paths: Vec<String>,
    /// Defaults to 1200 seconds. Allowed values are 1 through 86400.
    pub timeout_s: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    /// Trusted ownership hints for a check. Never extends work_paths.
    pub paths: Vec<String>,
    /// Prose safe to include in the plan and a correction prompt.
    pub example: Option<String>,
    pub command: Option<String>,
    pub preserve: bool,
    /// Permit a bounded excerpt of this failed check in a repair prompt.
    pub feedback: bool,
}

/// Load a policy bound to this checkout. No commands are run during loading.
pub fn load(path: &Path, repo: &Path) -> io::Result<Policy> {
    let (policy, _) = load_recorded(path, repo, true)?;
    Ok(policy)
}

/// Reports may still read pinned 0.3.0 policies. Never dispatch a retired mode.
pub(crate) fn load_recorded(
    path: &Path,
    repo: &Path,
    dispatch: bool,
) -> io::Result<(Policy, Option<&'static str>)> {
    let repo = repo
        .canonicalize()
        .map_err(|e| io::Error::new(e.kind(), format!("repository {}: {e}", repo.display())))?;
    if !repo.is_dir() {
        return Err(super::invalid_input(format!(
            "repository {} is not a directory",
            repo.display()
        )));
    }
    read_policy(path, &repo, dispatch)
        .map_err(|e| io::Error::new(e.kind(), format!("goal policy {}: {e}", path.display())))
}

pub(crate) fn external_path(path: &Path, repo: &Path) -> io::Result<std::path::PathBuf> {
    let resolved = path.canonicalize()?;
    if resolved.starts_with(repo) {
        return Err(invalid_data("keep the trusted policy outside the checkout"));
    }
    // A link controlled by the checkout could select an external policy.
    // Allow system aliases such as /tmp on macOS and paths like ../policy.
    for dir in std::path::absolute(path)?.ancestors() {
        if let Some(parent) = dir.parent().filter(|_| dir.is_symlink()) {
            if parent.canonicalize()?.starts_with(repo) {
                return Err(invalid_data(format!(
                    "policy directory {} is a symlink in the checkout",
                    dir.display()
                )));
            }
        }
    }
    Ok(resolved)
}

pub(crate) fn open_policy(path: &Path, repo: &Path) -> io::Result<fs::File> {
    let resolved = external_path(path, repo)?;
    let file = nofollow::open_regular_no_follow(path)?;
    let meta = file.metadata()?;
    let expected = resolved.metadata()?;
    if meta.nlink() != 1 {
        return Err(invalid_data("policy must not have other hard links"));
    }
    if (meta.dev(), meta.ino()) != (expected.dev(), expected.ino()) {
        return Err(invalid_data("policy file changed while opening it"));
    }
    Ok(file)
}

fn read_policy(
    path: &Path,
    repo: &Path,
    dispatch: bool,
) -> io::Result<(Policy, Option<&'static str>)> {
    let mut raw = String::new();
    open_policy(path, repo)?.read_to_string(&mut raw)?;
    let data = parse_json(&raw).map_err(invalid_data)?;
    validate_tokens(&raw, &data)?;
    validate_keys(
        &data,
        "policy",
        &[
            "repository",
            "collective",
            "experiment",
            "checks",
            "suite",
            "repair_paths",
            "work_paths",
            "timeout_s",
        ],
    )?;
    let mut retired = match data.get("collective") {
        None | Some(JsonVal::Bool(false)) => None,
        Some(JsonVal::Bool(true)) => Some("collective"),
        _ => return Err(invalid_data("collective must be a boolean")),
    };
    if !matches!(
        data.get("experiment"),
        None | Some(JsonVal::Null | JsonVal::Bool(false))
    ) {
        retired = Some("experiment");
    }
    if let Some(key) = retired.filter(|_| dispatch) {
        return Err(invalid_data(format!(
            "{key} was removed. Use mapped checks, suite and scoped repair_paths. Complete this session with Swarmspace 0.3.0."
        )));
    }
    let root = Path::new(required(&data, "repository")?);
    if !root.is_absolute() || !root.canonicalize().is_ok_and(|p| p == repo) {
        return Err(invalid_data(format!(
            "repository {:?} must be an absolute path to {}",
            root,
            repo.display()
        )));
    }

    let suite = data
        .get("suite")
        .map(|_| required(&data, "suite"))
        .transpose()?;
    if suite.is_some_and(|s| !valid_command(s)) {
        return Err(invalid_data("invalid suite command"));
    }
    let checks = parse_checks(&data, suite.is_some())?;
    let repair_paths = match data.get("repair_paths") {
        None => Vec::new(),
        Some(JsonVal::Arr(paths)) => paths
            .iter()
            .map(|p| exact_path(p, repo, "repair_paths"))
            .collect::<io::Result<_>>()?,
        Some(_) => return Err(invalid_data("repair_paths must be an array")),
    };
    let work_paths = match data.get("work_paths") {
        None => Vec::new(),
        Some(JsonVal::Arr(paths)) if !paths.is_empty() => {
            let paths = paths
                .iter()
                .map(|p| exact_path(p, repo, "work_paths"))
                .collect::<io::Result<Vec<_>>>()?;
            validate_work_paths(&paths)?;
            paths
        }
        Some(JsonVal::Arr(_)) => return Err(invalid_data("work_paths must be a nonempty array")),
        Some(_) => return Err(invalid_data("work_paths must be an array")),
    };
    if !work_paths.is_empty() && repair_paths.iter().any(|path| !work_paths.contains(path)) {
        return Err(invalid_data(
            "every repair_paths entry must also appear verbatim in work_paths",
        ));
    }
    if checks.iter().any(|c| !c.paths.is_empty()) {
        for check in &checks {
            if !check.preserve && check.paths.is_empty() {
                return Err(invalid_data(format!(
                    "check {:?} requires paths when routing by check",
                    check.name
                )));
            }
            for path in &check.paths {
                if !work_paths.contains(path) {
                    return Err(invalid_data(format!(
                        "check {:?} path {path:?} must appear verbatim in work_paths",
                        check.name
                    )));
                }
            }
        }
    }
    let timeout_s = match data.get("timeout_s") {
        None => 1200,
        Some(value) => value
            .as_u64()
            .filter(|n| (1..=86400).contains(n))
            .ok_or_else(|| invalid_data("timeout_s must be an integer from 1 to 86400"))?,
    };
    Ok((
        Policy {
            checks,
            suite: suite.map(str::to_owned),
            repair_paths,
            work_paths,
            timeout_s,
        },
        retired,
    ))
}

pub(crate) fn validate_keys(value: &JsonVal, context: &str, allowed: &[&str]) -> io::Result<()> {
    let fields = value
        .as_obj()
        .ok_or_else(|| invalid_data(format!("{context} must be an object")))?;
    for key in fields.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(invalid_data(format!("unknown {context} field {key:?}")));
        }
    }
    Ok(())
}

pub(crate) fn required<'a>(value: &'a JsonVal, key: &str) -> io::Result<&'a str> {
    value
        .get(key)
        .and_then(JsonVal::as_str)
        .filter(|s| !s.trim().is_empty() && !s.contains(char::is_control))
        .ok_or_else(|| invalid_data(format!("{key} must be a nonempty single-line string")))
}

pub(crate) fn valid_command(command: &str) -> bool {
    !command.trim().is_empty()
        && !command.contains(char::is_control)
        && !command.trim_start().starts_with(['#', '-'])
}

fn parse_checks(data: &JsonVal, suite: bool) -> io::Result<Vec<Check>> {
    let entries = data
        .get("checks")
        .and_then(JsonVal::as_arr)
        .filter(|items| !items.is_empty())
        .ok_or_else(|| invalid_data("checks must be a nonempty array"))?;
    let mut seen = BTreeSet::new();
    let mut checks = Vec::with_capacity(entries.len());
    for entry in entries {
        validate_keys(
            entry,
            "check",
            &[
                "name", "example", "command", "preserve", "feedback", "paths",
            ],
        )?;
        let name = required(entry, "name")?;
        if name != name.trim() || matches!(name, "." | "..") || name.contains(['/', '\\']) {
            return Err(invalid_data(format!("invalid check name {name:?}")));
        }
        if !seen.insert(name) {
            return Err(invalid_data(format!("duplicate check name {name:?}")));
        }
        let command = if suite {
            if entry.get("command").is_some() {
                return Err(invalid_data(format!(
                    "check {name:?} cannot specify command with suite"
                )));
            }
            None
        } else {
            let command = required(entry, "command")?;
            if !valid_command(command) {
                return Err(invalid_data(format!("invalid command for check {name:?}")));
            }
            Some(command.to_owned())
        };
        let preserve = entry
            .get("preserve")
            .and_then(JsonVal::as_bool)
            .ok_or_else(|| invalid_data(format!("check {name:?} requires a boolean preserve")))?;
        let feedback = match entry.get("feedback") {
            None => false,
            Some(JsonVal::Bool(value)) => *value,
            Some(_) => {
                return Err(invalid_data(format!(
                    "check {name:?} feedback must be a boolean"
                )))
            }
        };
        let mut paths = Vec::new();
        if let Some(value) = entry.get("paths") {
            let bad = || {
                invalid_data(format!(
                    "check {name:?} paths must be a nonempty array of unique work_paths"
                ))
            };
            for item in value.as_arr().filter(|v| !v.is_empty()).ok_or_else(bad)? {
                let path = item.as_str().ok_or_else(bad)?.to_owned();
                if paths.contains(&path) {
                    return Err(bad());
                }
                paths.push(path);
            }
        }
        let example = match entry.get("example") {
            None => None,
            Some(JsonVal::Str(s))
                if !paths.is_empty()
                    && !s.trim().is_empty()
                    && !s.chars().any(|ch| ch.is_control() && ch != '\n') =>
            {
                Some(s.clone())
            }
            Some(_) => Some(required(entry, "example")?.to_owned()),
        };
        checks.push(Check {
            paths,
            feedback,
            name: name.to_owned(),
            example,
            command,
            preserve,
        });
    }
    if checks.iter().all(|c| c.preserve) {
        return Err(invalid_data(
            "checks must include at least one with preserve set to false",
        ));
    }
    Ok(checks)
}

pub(crate) fn exact_path(value: &JsonVal, repo: &Path, field: &str) -> io::Result<String> {
    let path = value
        .as_str()
        .ok_or_else(|| invalid_data(format!("{field} must contain strings")))?;
    validate_path(repo, path, field, false)?;
    Ok(path.to_owned())
}

pub(crate) fn validate_path(
    repo: &Path,
    path: &str,
    field: &str,
    directory: bool,
) -> io::Result<()> {
    let invalid = || {
        invalid_data(format!(
            "expected an exact repository-relative file in {field}, got {path:?}"
        ))
    };
    if path.trim().is_empty()
        || (field == "work_paths" && path != path.trim())
        || path.contains(char::is_control)
        || path.contains(['*', '?', '[', ']', '{', '}', '\\'])
        || path.starts_with(':')
        || path.split('/').any(|part| {
            matches!(part, "" | "." | "..")
                || part.eq_ignore_ascii_case(".git")
                || part.eq_ignore_ascii_case(".swarm")
        })
    {
        return Err(invalid());
    }

    // New files are allowed. Existing components must not redirect an
    // approved path through a symlink, including a dangling one.
    let mut current = repo.to_path_buf();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) if (directory || parts.peek().is_some()) && meta.is_dir() => {}
            Ok(meta)
                if !directory && parts.peek().is_none() && meta.is_file() && meta.nlink() == 1 => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            _ => return Err(invalid()),
        }
    }
    Ok(())
}

pub(crate) fn validate_work_paths(paths: &[String]) -> io::Result<()> {
    let mut seen = BTreeSet::new();
    for path in paths {
        if !seen.insert(path.to_lowercase()) {
            return Err(invalid_data(format!(
                "duplicate or aliased work_paths entry {path:?}"
            )));
        }
    }
    for path in &seen {
        if path
            .match_indices('/')
            .any(|(i, _)| seen.contains(&path[..i]))
        {
            return Err(invalid_data(format!(
                "overlapping work_paths entry {path:?}"
            )));
        }
    }
    Ok(())
}

// parse_json checks structure and escape syntax, but converts objects to maps
// and numbers to f64. Inspect the original tokens for duplicate fields and
// rounded timeouts. Each colon outside a string must survive as one map entry.
pub(crate) fn validate_tokens(raw: &str, data: &JsonVal) -> io::Result<()> {
    validate_policy_tokens(raw, data, "timeout_s")
}

pub(crate) fn validate_policy_tokens(raw: &str, data: &JsonVal, number: &str) -> io::Result<()> {
    fn fields(value: &JsonVal) -> usize {
        match value {
            JsonVal::Obj(map) => map.len() + map.values().map(fields).sum::<usize>(),
            JsonVal::Arr(items) => items.iter().map(fields).sum(),
            _ => 0,
        }
    }

    let mut keys = 0;
    let mut bytes = raw.bytes().peekable();
    while let Some(byte) = bytes.next() {
        match byte {
            b':' => keys += 1,
            b'"' => loop {
                match bytes.next() {
                    Some(b'"') | None => break,
                    Some(b'\\') => validate_escape(&mut bytes)?,
                    Some(0..=31) => {
                        return Err(invalid_data("unescaped control character in policy"));
                    }
                    _ => {}
                }
            },
            b'-' | b'0'..=b'9' => {
                // Each policy permits a single integer field.
                if byte == b'-' || (byte == b'0' && bytes.peek().is_some_and(u8::is_ascii_digit)) {
                    return Err(invalid_data(format!("{number} must be a positive integer")));
                }
                while bytes.next_if(u8::is_ascii_digit).is_some() {}
                if matches!(bytes.peek(), Some(b'.' | b'e' | b'E')) {
                    return Err(invalid_data(format!("{number} must be an integer")));
                }
            }
            _ => {}
        }
    }
    if keys != fields(data) {
        return Err(invalid_data("duplicate JSON field in policy"));
    }
    Ok(())
}

// The shared parser silently drops unpaired surrogates. Never let that
// change the spelling of an approved command or file name.
fn validate_escape(bytes: &mut impl Iterator<Item = u8>) -> io::Result<()> {
    fn unit(bytes: &mut impl Iterator<Item = u8>) -> io::Result<u16> {
        let hex: String = bytes.take(4).map(char::from).collect();
        u16::from_str_radix(&hex, 16).map_err(|_| invalid_data("invalid Unicode escape"))
    }

    if bytes.next() != Some(b'u') {
        return Ok(());
    }
    match unit(bytes)? {
        0xd800..=0xdbff
            if bytes.next() == Some(b'\\')
                && bytes.next() == Some(b'u')
                && matches!(unit(bytes)?, 0xdc00..=0xdfff) =>
        {
            Ok(())
        }
        0xd800..=0xdfff => Err(invalid_data("unpaired Unicode surrogate in policy")),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goal::{json_string, Scratch};
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    const CHECK: &str = r#"{"name":"export","command":"test -s out","preserve":false}"#;

    struct Fixture {
        _dir: Scratch,
        repo: PathBuf,
        file: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = Scratch::new().unwrap();
            let base = dir.0.canonicalize().unwrap();
            let repo = base.join("repo");
            let file = base.join("policy.json");
            fs::create_dir(&repo).unwrap();
            Self {
                _dir: dir,
                repo,
                file,
            }
        }

        fn document(&self, fields: &str) -> String {
            let repo = json_string(self.repo.to_str().unwrap());
            format!(r#"{{"repository":{repo},{fields}}}"#)
        }

        fn read(&self, raw: &str) -> io::Result<Policy> {
            fs::write(&self.file, raw).unwrap();
            load(&self.file, &self.repo)
        }
    }

    #[test]
    fn defaults_disable_repair_and_checks_keep_order_and_shell_text() {
        let f = Fixture::new();
        let raw = f.document(&format!(r#""checks":[{CHECK}]"#));
        let policy = f.read(&raw).unwrap();
        assert_eq!(policy.timeout_s, 1200);
        assert!(policy.repair_paths.is_empty());
        assert!(policy.work_paths.is_empty());
        assert_eq!(
            policy.checks,
            [Check {
                paths: Vec::new(),
                feedback: false,
                name: "export".into(),
                example: None,
                command: Some("test -s out".into()),
                preserve: false,
            }]
        );

        fs::write(f.repo.join("existing.txt"), "").unwrap();
        let fields = r#"
          "checks": [
            {"name":"existing","command":"printf \"x: %s\" '\ud83d\ude00'","preserve":true},
            {"name":"export","command":"test -s out && grep ok out","preserve":false}
          ],
          "repair_paths":["src/foo.rs","existing.txt"],"timeout_s":86400"#;
        let policy = f.read(&f.document(fields)).unwrap();
        assert_eq!(policy.timeout_s, 86400);
        assert_eq!(policy.repair_paths, ["src/foo.rs", "existing.txt"]);
        assert_eq!(policy.checks[0].name, "existing");
        assert_eq!(
            policy.checks[0].command.as_deref(),
            Some("printf \"x: %s\" '😀'")
        );
        assert!(policy.checks[0].preserve);
        assert_eq!(
            policy.checks[1].command.as_deref(),
            Some("test -s out && grep ok out")
        );
        assert!(!policy.checks[1].preserve);
    }

    #[test]
    fn retired_modes_reject_active_values_and_accept_disabled_values() {
        let f = Fixture::new();
        for field in [
            r#""collective":false"#,
            r#""experiment":null"#,
            r#""experiment":false"#,
        ] {
            let raw = f.document(&format!(r#""checks":[{CHECK}],{field}"#));
            assert!(f.read(&raw).is_ok(), "{field}");
        }
        for (field, name) in [
            (r#""collective":true"#, "collective"),
            (
                r#""experiment":{"format":"case","command":"true"}"#,
                "experiment",
            ),
            (r#""experiment":{"validate":true}"#, "experiment"),
        ] {
            let raw = f.document(&format!(r#""checks":[{CHECK}],{field}"#));
            let error = f.read(&raw).unwrap_err().to_string();
            assert_eq!(
                load_recorded(&f.file, &f.repo, false).unwrap().1,
                Some(name)
            );
            assert!(
                error.contains(name) && error.contains("0.3.0") && error.contains("mapped checks"),
                "{error}"
            );
        }
        let raw = f.document(&format!(r#""checks":[{CHECK}],"collective":null"#));
        assert!(f.read(&raw).unwrap_err().to_string().contains("collective"));
    }

    #[test]
    fn work_paths_are_nonempty_unique_exact_files_and_cover_repairs() {
        let f = Fixture::new();
        let valid = f.document(&format!(
            r#""checks":[{CHECK}],"work_paths":["src/a.rs","src/b.rs"],"repair_paths":["src/a.rs"]"#
        ));
        assert_eq!(f.read(&valid).unwrap().work_paths, ["src/a.rs", "src/b.rs"]);
        for work in [
            "[]",
            "[\"src/a.rs\",\"src/a.rs\"]",
            "[\"src/A.rs\",\"src/a.rs\"]",
            "[\"src\",\"src/a.rs\"]",
            "[\" src/a.rs\"]",
            "[\"src/a.rs \"]",
        ] {
            let raw = f.document(&format!(r#""checks":[{CHECK}],"work_paths":{work}"#));
            assert!(f.read(&raw).is_err(), "{work}");
        }
        let raw = f.document(&format!(
            r#""checks":[{CHECK}],"work_paths":["src/b.rs"],"repair_paths":["src/a.rs"]"#
        ));
        assert!(f.read(&raw).is_err());
    }

    #[test]
    fn policy_must_be_external_and_bound_to_the_checkout() {
        let f = Fixture::new();
        let fields = format!(r#""checks":[{CHECK}]"#);
        for repo in [r#"".""#, r#""/""#, "null"] {
            let wrong = format!(r#"{{"repository":{repo},{fields}}}"#);
            assert!(f.read(&wrong).is_err(), "{wrong}");
        }
        assert!(f.read(&format!("{{{fields}}}")).is_err());
        let raw = f.document(&fields);
        let inside = f.repo.join("inside.json");
        fs::write(&inside, &raw).unwrap();
        assert!(load(&inside, &f.repo).is_err());
        let alias = f.file.with_extension("alias");
        symlink(&inside, &alias).unwrap();
        assert!(load(&alias, &f.repo).is_err());
        fs::write(&f.file, &raw).unwrap();
        assert!(load(&f.repo.join("../policy.json"), &f.repo).is_ok());
        let linked_dir = f.repo.join("linked-dir");
        symlink(f.file.parent().unwrap(), &linked_dir).unwrap();
        assert!(load(&linked_dir.join("policy.json"), &f.repo).is_err());
        let link = f.repo.join("link.json");
        symlink(&f.file, &link).unwrap();
        assert!(load(&link, &f.repo).is_err());
        fs::hard_link(&f.file, f.repo.join("hard.json")).unwrap();
        assert!(load(&f.file, &f.repo).is_err());
    }

    #[test]
    fn suite_policy_separates_shared_execution_from_public_examples() {
        let f = Fixture::new();
        let fields = r#""work_paths":["foo.rs"],"suite":"sh report","checks":[{"name":"foo","paths":["foo.rs"],"example":"x\ny","preserve":false,"feedback":true}]"#;
        let p = f.read(&f.document(fields)).unwrap();
        assert_eq!(p.suite.as_deref(), Some("sh report"));
        assert!(p.checks[0].command.is_none());
        assert!(p.checks[0].feedback);
        assert_eq!(p.checks[0].example.as_deref(), Some("x\ny"));
        for bad in [
            fields.replace("sh report", " # disabled"),
            fields.replace("sh report", "-c"),
            fields.replace("sh report", r"echo\nfalse"),
            fields.replace("sh report", ""),
            fields.replace(r#""name""#, r#""command":"true","name""#),
            fields.replace(r#""feedback":true"#, r#""feedback":"yes""#),
            fields.replace(r"x\ny", r"x\ry"),
            fields.replace(r#""paths":["foo.rs"],"#, ""),
        ] {
            assert!(f.read(&f.document(&bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn rejects_missing_mistyped_and_ambiguous_permissions() {
        let f = Fixture::new();
        for raw in ["", "not json", "[]", "{}", r#"{"checks":[],}"#] {
            assert!(f.read(raw).is_err(), "{raw}");
        }
        for fields in [
            r#""timeout_s":1"#.into(),
            r#""checks":null"#.into(),
            r#""checks":[]"#.into(),
            r#""checks":[false]"#.into(),
            format!(r#""checks":[{CHECK},{CHECK}]"#),
            format!(r#""checks":[{CHECK}],"runner":"sh""#),
            format!(r#""checks":[],"\u0063hecks":[{CHECK}]"#),
            format!(r#""checks":[{CHECK}],"repair_paths":null"#),
            format!(r#""checks":[{CHECK}],"repair_paths":[1]"#),
        ] {
            assert!(f.read(&f.document(&fields)).is_err(), "{fields}");
        }
        for check in [
            r#"{"command":"true","preserve":false}"#.into(),
            r#"{"name":"export","preserve":false}"#.into(),
            r#"{"name":"export","command":"true"}"#.into(),
            CHECK.replace("false", "true"),
            CHECK.replace("false", r#""false""#),
            CHECK.replace("false", r#"false,"accept":"true""#),
            CHECK.replace("false", r#"true,"preserve":false"#),
            CHECK.replace("export", "  "),
            CHECK.replace("export", "../export"),
            CHECK.replace(r#""export""#, "false"),
            CHECK.replace(r#""test -s out""#, "42"),
            CHECK.replace("test -s out", ""),
            CHECK.replace("test -s out", "   "),
            CHECK.replace("test -s out", " # no command"),
            CHECK.replace("test -s out", "-c"),
            CHECK.replace("test -s out", r#"test\ntrue"#),
            CHECK.replace("test -s out", r#"a\u0000b"#),
            CHECK.replace("test -s out", r#"a\ud800b"#),
        ] {
            let raw = f.document(&format!(r#""checks":[{check}]"#));
            assert!(f.read(&raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn timeout_requires_an_integer_in_range_without_rounding() {
        let f = Fixture::new();
        let read = |n: &str| f.read(&f.document(&format!(r#""checks":[{CHECK}],"timeout_s":{n}"#)));
        assert_eq!(read("1").unwrap().timeout_s, 1);
        for n in [
            "null",
            r#""1""#,
            "true",
            "0",
            "-1",
            "86401",
            "1.5",
            "1.00000000000000001",
            "01",
            "1.",
        ] {
            assert!(read(n).is_err(), "{n}");
        }
    }

    #[test]
    fn repairs_only_authorize_exact_files_beneath_the_repo() {
        let f = Fixture::new();
        fs::create_dir(f.repo.join("src")).unwrap();
        symlink(&f.file, f.repo.join("redirect")).unwrap();
        symlink(f.file.parent().unwrap(), f.repo.join("external")).unwrap();
        for path in [
            "",
            " ",
            ".",
            "..",
            "src/../x",
            "/abs",
            "src//x",
            "./src/x",
            "src/./x",
            "src/",
            ".git/config",
            "src/.Git/HEAD",
            ".swarm",
            "a/.swarm/x",
            "src/**",
            "a?",
            "x[ab]",
            "{a,b}",
            ":(glob)src",
            "a\\b",
            "a\nb",
            "src",
            "redirect",
            "external/policy.json",
        ] {
            let raw = f.document(&format!(
                r#""checks":[{CHECK}],"repair_paths":[{}]"#,
                json_string(path)
            ));
            assert!(f.read(&raw).is_err(), "{path:?}");
        }
    }

    #[test]
    fn feedback_requires_boolean() {
        let f = Fixture::new();
        let bad = CHECK.replace("false", r#"false,"feedback":1"#);
        let raw = f.document(&format!(r#""checks":[{bad}]"#));
        assert!(f.read(&raw).unwrap_err().to_string().contains("feedback"));
    }

    #[test]
    fn mapped_checks_can_only_narrow_the_trusted_scope() {
        let f = Fixture::new();
        for paths in [r#"[]"#, r#"["x","x"]"#, r#"["y"]"#, r#"["./x"]"#, "null"] {
            let raw = f.document(&format!(
                r#""work_paths":["x"],"checks":[{{"name":"test","command":"true","preserve":false,"paths":{paths}}}]"#
            ));
            assert!(f.read(&raw).is_err(), "{raw}");
        }
        let raw = f.document(&format!(
            r#""work_paths":["x"],"checks":[{{"name":"test","command":"true","preserve":false,"paths":["x"]}},{CHECK}]"#
        ));
        assert!(f
            .read(&raw)
            .unwrap_err()
            .to_string()
            .contains("requires paths"));
    }
}
