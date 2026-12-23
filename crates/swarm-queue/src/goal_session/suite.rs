//! Strict, complete acceptance reports. A missing result must never be
//! interpreted as either green or work that a model should attempt.
use super::{field, parse_json, policy, BTreeMap, Error};
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::path::Path;

const LIMIT: u64 = 1 << 20;
const DETAIL_LIMIT: usize = 4096;

/// Capture stdout separately from diagnostics, without needing a writable
/// path inside the sandbox. Read only from our original file descriptor.
pub(super) fn capture(dir: &Path) -> io::Result<File> {
    let path = dir.join(format!("goal-suite.{}.tmp", std::process::id()));
    let file = File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)?;
    fs::remove_file(path)?;
    Ok(file)
}

pub(super) fn outcomes(
    mut output: File,
    code: Option<i32>,
    checks: &[policy::Check],
) -> io::Result<Vec<(&'static str, Option<String>)>> {
    if !matches!(code, Some(0 | 1)) {
        return Err(Error::other(format!(
            "suite interrupted or exited with {code:?}"
        )));
    }
    output.rewind()?;
    let mut raw = String::new();
    output.take(LIMIT + 1).read_to_string(&mut raw)?;
    if raw.len() as u64 > LIMIT {
        return Err(Error::other("suite stdout exceeded 1 MiB"));
    }
    let mut rows = BTreeMap::new();
    for (index, line) in raw.lines().enumerate() {
        let bad = || {
            Error::other(format!(
                "invalid or duplicate suite result on stdout line {}",
                index + 1
            ))
        };
        let row = parse_json(line).map_err(|_| bad())?;
        policy::validate_tokens(line, &row).map_err(|_| bad())?;
        let id = field(&row, "id");
        let outcome = match field(&row, "outcome") {
            "pass" => "passed",
            "fail" => "failed",
            _ => return Err(bad()),
        };
        let detail = match row.get("detail") {
            None => None,
            Some(_) if outcome != "failed" => return Err(bad()),
            Some(value) => {
                let text = value.as_str().ok_or_else(bad)?;
                if text.len() > DETAIL_LIMIT || text.contains('\0') {
                    return Err(bad());
                }
                (!text.trim().is_empty()).then(|| text.to_owned())
            }
        };
        let expected_fields = if row.get("detail").is_some() { 3 } else { 2 };
        if id.is_empty()
            || row.as_obj().is_none_or(|r| r.len() != expected_fields)
            || rows.insert(id.to_owned(), (outcome, detail)).is_some()
        {
            return Err(bad());
        }
    }
    let mut ordered = Vec::new();
    for check in checks {
        ordered.push(
            rows.remove(&check.name).ok_or_else(|| {
                Error::other(format!("suite missing result for {:?}", check.name))
            })?,
        );
    }
    if !rows.is_empty() {
        return Err(Error::other("suite reported undeclared check IDs"));
    }
    if ordered.iter().any(|(status, _)| *status == "failed") != (code == Some(1)) {
        return Err(Error::other(
            "suite exit status disagrees with reported outcomes",
        ));
    }
    Ok(ordered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn strict_suite_reports() {
        let checks = [policy::Check {
            name: "x".into(),
            paths: vec![],
            example: None,
            command: None,
            preserve: false,
            feedback: false,
        }];
        let parse = |report: &str, code| {
            let mut file = capture(&std::env::temp_dir()).unwrap();
            file.write_all(report.as_bytes()).unwrap();
            outcomes(file, code, &checks)
        };
        let pass = r#"{"id":"x","outcome":"pass"}"#;
        let fail = r#"{"id":"x","outcome":"fail"}"#;
        let fail_detail = r#"{"id":"x","outcome":"fail","detail":"AssertionError: expected 2"}"#;
        assert_eq!(parse(pass, Some(0)).unwrap(), [("passed", None)]);
        assert_eq!(parse(fail, Some(1)).unwrap(), [("failed", None)]);
        assert_eq!(
            parse(fail_detail, Some(1)).unwrap(),
            [("failed", Some("AssertionError: expected 2".into()))]
        );
        for report in [
            "",
            "x",
            r#"{"id":"x","outcome":"skip"}"#,
            r#"{"id":"x","id":"x","outcome":"pass"}"#,
            r#"{"id":"x","outcome":"pass","extra":true}"#,
            r#"{"id":"x","outcome":"pass","detail":"not allowed on pass"}"#,
            r#"{"id":"x\uD800","outcome":"pass"}"#,
            &format!("{pass}\n{pass}"),
            &format!("{pass}\n{}", pass.replace('x', "other")),
            &format!("{pass}{}", " ".repeat(LIMIT as usize)),
        ] {
            assert!(parse(report, Some(0)).is_err(), "{report}");
        }
        for bad_fail in [
            r#"{"id":"x","outcome":"fail","detail":123}"#.to_owned(),
            r#"{"id":"x","outcome":"fail","detail":"a\u0000b"}"#.to_owned(),
            format!(
                r#"{{"id":"x","outcome":"fail","detail":"{}"}}"#,
                "a".repeat(DETAIL_LIMIT + 1)
            ),
        ] {
            assert!(parse(&bad_fail, Some(1)).is_err(), "{bad_fail}");
        }
        assert!(parse(pass, Some(1)).is_err());
        assert!(parse(fail, Some(0)).is_err());
        assert!(parse(fail, Some(2)).is_err());
        assert!(parse(pass, None).is_err());
    }
}
