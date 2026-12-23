//! Rotate through source areas. Only reviewed, reproduced findings enter
//! the policy, in the order chosen by the independent reviewer.
use super::*;

const AREAS: &str = include_str!("../../../../selfhost/repository/areas.tsv");
const TASK: &str = include_str!("../../../../selfhost/repository/investigate.txt");
const TRIAGE: &str = include_str!("../../../../selfhost/repository/triage.txt");

fn prepare(dir: &Path, index: &str) -> Result<()> {
    let index: usize = index
        .parse()
        .map_err(|_| Error::other("invalid area index"))?;
    let areas: Vec<_> = AREAS.lines().collect();
    let mut names = Vec::new();
    for line in areas.iter().cycle().skip(index % areas.len()).take(3) {
        let (name, area) = line
            .split_once('\t')
            .ok_or_else(|| Error::other("invalid area row"))?;
        let body = TASK.replace("AREA", area).replace("KEY", name);
        let task = format!(
            "---\nname: {name}\naccept: test -s selfhost/findings/{name}.json\n---\n{body}"
        );
        write_atomic(&dir.join(format!("tasks/{name}.md")), task.as_bytes())?;
        names.push(name.to_owned());
    }
    save(&dir.join("areas.json"), &strings(&names))
}

fn collect(dir: &Path, base: &str, tip: &str) -> Result<()> {
    let data = read(&dir.join("areas.json"))?;
    let names: Vec<_> = array(&data)?.iter().filter_map(J::as_str).collect();
    require(
        names.len() == 3
            && names
                .iter()
                .all(|key| AREAS.lines().any(|l| l.split('\t').next() == Some(key))),
        "invalid areas",
    )?;
    let mut items = BTreeMap::new();
    let mut task =
        format!("---\nname: triage\naccept: test -s selfhost/findings/rank.json\n---\n{TRIAGE}");
    let mut rejected = BTreeMap::new();
    for (id, raw) in report_blobs(base, tip, &names)? {
        let f = match source_probe::proposal(&raw) {
            Ok(None) => continue,
            Ok(Some(f)) => f,
            Err(error) => {
                rejected.insert(id, string(error.to_string()));
                continue;
            }
        };
        let paths_ok = tracked_paths(base, &f);
        if let Err(error) = paths_ok {
            rejected.insert(id, string(error.to_string()));
            continue;
        }
        task.push_str(&obj([("id", string(&id)), ("finding", f.clone())]).to_json_string());
        task.push('\n');
        items.insert(id, f);
    }
    save(&dir.join("rejected.json"), &J::Obj(rejected))?;
    if !items.is_empty() {
        write_atomic(&dir.join("triage.md"), task.as_bytes())?;
    }
    save(&dir.join("findings.json"), &J::Obj(items))
}

fn tracked_paths(base: &str, finding: &J) -> Result<()> {
    list(finding, "paths")?.into_iter().try_for_each(|path| {
        let entry = git(&["ls-tree", base, "--", path])?;
        require(
            entry.starts_with("100644 blob ") || entry.starts_with("100755 blob "),
            &format!("not a regular tracked file: {path}"),
        )
    })
}

fn approve(dir: &Path, base: &str, tip: &str) -> Result<()> {
    let rank = reports(base, tip, &["rank"])?.remove("rank").unwrap();
    let items = read(&dir.join("findings.json"))?;
    let approved = selection::approved(&items, &rank)?;
    let mut screened = BTreeMap::new();
    for (id, f) in &approved {
        source_probe::validate(f)?;
        screened.insert(id.clone(), (*f).clone());
    }
    save(&dir.join("rank.json"), &rank)?;
    save(&dir.join("approved.json"), &J::Obj(screened))?;
    // A broken example must never count as a defect or prevent independent
    // reports from getting their own fresh baseline checkout.
    for row in &approved {
        policy(
            dir,
            &format!("screen-{}.json", row.0),
            std::slice::from_ref(row),
            true,
        )?;
    }
    Ok(())
}

fn select(dir: &Path, base: &str) -> Result<()> {
    let items = read(&dir.join("findings.json"))?;
    let rank = read(&dir.join("rank.json"))?;
    let approved = selection::approved(&items, &rank)?;
    let mut issues = vec![];
    let mut quarantine = vec![];
    let mut screen_errors = BTreeMap::new();
    for (id, f) in approved {
        let outcome = screen_result(&dir.join(format!("audit-{id}.json")), base, &id);
        match outcome {
            Ok(true) => issues.push((id, f)),
            Ok(false) => {}
            Err(error) => {
                screen_errors.insert(id.clone(), string(error.to_string()));
                quarantine.push(id);
            }
        }
    }
    save(&dir.join("quarantined.json"), &strings(&quarantine))?;
    save(&dir.join("screen-errors.json"), &J::Obj(screen_errors))?;
    if !issues.is_empty() {
        policy(dir, "repairs.json", &issues, false)?;
    }
    save(
        &dir.join("selected.json"),
        &strings(&issues.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>()),
    )
}

fn screen_result(path: &Path, base: &str, id: &str) -> Result<bool> {
    let report = read(path)?;
    require(field(&report, "base") == base, "stale screen report")?;
    require(
        field(&report, "status") == "audit" && list(&report, "errors")?.is_empty(),
        "incomplete screen report",
    )?;
    let failed = list(&report, "failed")?;
    let passed = list(&report, "passed")?;
    require(
        (failed == [id] && passed.is_empty()) || (failed.is_empty() && passed == [id]),
        "incorrect screen result ID",
    )?;
    Ok(!failed.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn missing_source_path_only_rejects_its_finding() {
        let base = git(&["rev-parse", "HEAD"]).unwrap();
        let known = obj([("paths", J::Arr(vec![string("src/main.rs")]))]);
        let missing = obj([("paths", J::Arr(vec![string("src/no-such-file.rs")]))]);
        assert!(tracked_paths(base.trim(), &known).is_ok());
        assert!(tracked_paths(base.trim(), &missing).is_err());
    }

    #[test]
    fn broken_screen_cannot_be_selected() {
        let path = std::env::temp_dir().join(format!("swarm-screen-{}", std::process::id()));
        assert!(screen_result(&path, "base", "case").is_err());
        fs::write(&path, "not json").unwrap();
        assert!(screen_result(&path, "base", "case").is_err());
        for raw in [
            r#"{"base":"other","status":"audit","errors":[],"failed":["case"],"passed":[]}"#,
            r#"{"base":"base","status":"error","errors":[],"failed":["case"],"passed":[]}"#,
            r#"{"base":"base","status":"audit","errors":[],"failed":["other"],"passed":[]}"#,
        ] {
            fs::write(&path, raw).unwrap();
            assert!(screen_result(&path, "base", "case").is_err());
        }
        fs::write(
            &path,
            r#"{"base":"base","status":"audit","errors":[],"failed":["case"],"passed":[]}"#,
        )
        .unwrap();
        assert!(screen_result(&path, "base", "case").unwrap());
        fs::remove_file(path).unwrap();
    }
}

// Advance only the private campaign branch, after a complete report and
// a second check of every changed path against the external policy.
fn verified(dir: &Path, base: &str) -> Result<()> {
    let report = read(&dir.join("repair-report.json"))?;
    let policy = read(&dir.join("repairs.json"))?;
    let tip = field(&report, "tip");
    commit(base)?;
    commit(tip)?;
    require(
        field(&report, "base") == base
            && field(&report, "status") == "verified"
            && list(&report, "failed")?.is_empty()
            && list(&report, "errors")?.is_empty(),
        "unverified repair report",
    )?;
    let checks = array(
        policy
            .get("checks")
            .ok_or_else(|| Error::other("missing checks"))?,
    )?;
    let passed = list(&report, "passed")?;
    require(
        !checks.is_empty()
            && passed.len() == checks.len()
            && checks.iter().all(|c| passed.contains(&field(c, "name"))),
        "incomplete repair report",
    )?;
    git(&["merge-base", "--is-ancestor", base, tip])?;
    let paths = list(&policy, "work_paths")?;
    let delta = git(&["diff", "--no-renames", "--name-only", "-z", base, tip])?;
    require(!delta.is_empty(), "empty repair delta")?;
    for path in delta.split_terminator('\0') {
        require(
            paths.contains(&path)
                && git(&["ls-tree", base, "--", path])?
                    .split_whitespace()
                    .next()
                    == git(&["ls-tree", tip, "--", path])?
                        .split_whitespace()
                        .next(),
            &format!("unexpected repair or mode change: {path}"),
        )?;
    }
    git(&["diff", "--check", base, tip])?;
    println!("{tip}");
    Ok(())
}

pub(super) fn drive(dir: &Path, args: &[String]) -> Result<()> {
    match args {
        [mode, index] if mode == "prepare" => prepare(dir, index),
        [mode, base, tip] if mode == "collect" => collect(dir, base, tip),
        [mode, base, tip] if mode == "approve" => approve(dir, base, tip),
        [mode, base] if mode == "select" => select(dir, base),
        [mode, base] if mode == "verified" => verified(dir, base),
        _ => Err(Error::other("use sh scripts/discover-repo.sh")),
    }
}
