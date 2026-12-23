//! End-to-end integration tests for Swarmspace v0.3 proof-carrying
//! verification, symbol-level SSI concurrency control, structure-aware 3-way
//! union merging, zero-token static routing / contract-first planning,
//! `swarm verify` (CLI + MCP), and `--profile proof` with `swarm resume`.
#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use swarm_queue::json::{parse_json, JsonVal};
use swarm_queue::lifecycle::{load_run_flags, load_run_manifest};
use swarm_queue::mutation::load_proof_certificate;
use swarm_queue::process::git_command;

static SCRATCH_NONCE: AtomicU64 = AtomicU64::new(1);

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let nonce = SCRATCH_NONCE.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        let root = base.join(format!("swarm-v03-{}-{nonce}-{label}", std::process::id()));
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let fixture = Self { root, repo };
        fixture.git(&["init", "--quiet", "-b", "main"]);
        fixture.git(&["config", "user.name", "Swarm Test"]);
        fixture.git(&["config", "user.email", "test@example.invalid"]);
        fixture.git(&["config", "commit.gpgsign", "false"]);
        fixture
    }

    fn write_repo_file(&self, rel: &str, content: &str) {
        let path = self.repo.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn write_script(&self, name: &str, content: &str) -> PathBuf {
        let path = self.root.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, content).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn write_task(&self, name: &str, content: &str) -> PathBuf {
        let path = self.root.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, content).unwrap();
        path
    }

    fn commit_all(&self, message: &str) -> String {
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn git(&self, args: &[&str]) -> String {
        let out = git_command(&self.repo).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn swarm(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarm"));
        cmd.env("SWARM_HOME", self.root.join("home"))
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env_remove("SWARM_WORKER_ID")
            .env_remove("SWARM_WORKER_INDEX")
            .env_remove("SWARM_DEFAULT_RUNNER");
        cmd
    }

    fn isolated_run_flags(&self, label: &str) -> Vec<String> {
        vec![
            "--no-slots".to_owned(),
            "--no-broker".to_owned(),
            "--no-governor".to_owned(),
            "--gate-cache-dir".to_owned(),
            self.root
                .join(format!("gate-cache-{label}"))
                .display()
                .to_string(),
            "--memory-dir".to_owned(),
            self.root
                .join(format!("memory-{label}"))
                .display()
                .to_string(),
        ]
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn format_output(out: &Output) -> String {
    format!(
        "status={:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn read_json_file(path: &Path) -> JsonVal {
    let raw = fs::read_to_string(path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
    parse_json(&raw)
        .unwrap_or_else(|err| panic!("invalid JSON in {}: {err}\n{raw}", path.display()))
}

fn read_events(run_dir: &Path) -> Vec<JsonVal> {
    let raw = fs::read_to_string(run_dir.join("events.jsonl")).unwrap_or_default();
    raw.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| parse_json(line).ok())
        .collect()
}

fn extract_swarm_data_json(html: &str) -> JsonVal {
    let marker = "id=\"swarm-data\">";
    let start = html
        .find(marker)
        .unwrap_or_else(|| panic!("missing {marker} in blocks.html"))
        + marker.len();
    let tail = &html[start..];
    let end = tail
        .find("</script>")
        .expect("missing closing </script> for swarm-data");
    parse_json(&tail[..end]).expect("embedded swarm-data must be valid JSON")
}

#[test]
fn mutation_gate_enforces_kill_rate_feeds_diagnostic_and_records_proof_and_sensitivity() {
    let f = Fixture::new("mutation-gate");
    f.write_repo_file("calc.py", "def version():\n    return \"v1\"\n");
    f.write_repo_file(
        "test_calc.py",
        concat!(
            "import unittest\n",
            "import calc\n\n\n",
            "class CalcTests(unittest.TestCase):\n",
            "    def test_version(self):\n",
            "        self.assertEqual(calc.version(), \"v1\")\n",
        ),
    );
    f.commit_all("base");

    let run_dir = f.root.join("run");
    let mem_dir = f.root.join("memory");
    let cache_dir = f.root.join("gate-cache");
    let diag_out = f.root.join("first-land-diag.txt");
    let task = f.write_task(
        "classify.md",
        "Add classify(x) with <= 10 boundary check in calc.py and test it in test_calc.py.\n",
    );

    let worker = f.write_script(
        "mutation_worker.sh",
        r#"#!/bin/sh
set -eu
cat >/dev/null
diag_out="$1"

cat > calc.py <<'PY'
def version():
    return "v1"


def classify(x):
    if x <= 10:
        return "low"
    return "high"
PY

cat > test_calc.py <<'PY'
import unittest
import calc


class CalcTests(unittest.TestCase):
    def test_version(self):
        self.assertEqual(calc.version(), "v1")

    def test_classify_basic(self):
        self.assertEqual(calc.classify(5), "low")
        self.assertEqual(calc.classify(20), "high")
PY

if sh .swarm/land > "$diag_out" 2>&1; then
    echo "expected mutation gate to reject weak test submission" >&2
    exit 99
fi

grep -q "calc.py" "$diag_out"
grep -q "<=" "$diag_out"

cat > test_calc.py <<'PY'
import unittest
import calc


class CalcTests(unittest.TestCase):
    def test_version(self):
        self.assertEqual(calc.version(), "v1")

    def test_classify_basic(self):
        self.assertEqual(calc.classify(5), "low")
        self.assertEqual(calc.classify(20), "high")

    def test_classify_boundary(self):
        self.assertEqual(calc.classify(10), "low")
PY

sh .swarm/land
"#,
    );

    let out = f
        .swarm()
        .arg("run")
        .arg(&f.repo)
        .arg("integration/mutation-proof")
        .arg(&run_dir)
        .arg("python3 -m unittest discover -s .")
        .args([
            "--mutation-gate",
            "enforce",
            "--mutation-min-kill",
            "100",
            "--mutation-budget",
            "4",
            "--land",
            "--no-slots",
            "--no-broker",
            "--no-governor",
            "--gate-cache-dir",
        ])
        .arg(&cache_dir)
        .arg("--memory-dir")
        .arg(&mem_dir)
        .arg(&task)
        .args(["--", "sh"])
        .arg(&worker)
        .arg(&diag_out)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", format_output(&out));

    // 1. Weak submission was rejected with surviving-mutant diagnostic naming calc.py and `<=` -> `<`.
    let diag = fs::read_to_string(&diag_out).unwrap();
    assert!(diag.contains("calc.py"), "{diag}");
    assert!(
        diag.contains("`<=` -> `<`") || (diag.contains("<=") && diag.contains('<')),
        "{diag}"
    );

    // 2. Final mutation-proof.json records 100% kill rate and 0 surviving mutants.
    let proof_path = run_dir.join("mutation-proof.json");
    assert!(proof_path.is_file(), "missing {}", proof_path.display());
    let proof_json = read_json_file(&proof_path);
    assert_eq!(
        proof_json.get("kill_rate_pct").and_then(JsonVal::as_u64),
        Some(100),
        "{proof_json:?}"
    );
    assert_eq!(
        proof_json.get("survived").and_then(JsonVal::as_u64),
        Some(0),
        "{proof_json:?}"
    );
    let cert = load_proof_certificate(&run_dir).expect("proof certificate should load");
    assert_eq!(cert.kill_rate_pct, 100);
    assert!(cert.killed >= 1, "{cert:?}");
    assert_eq!(cert.survived, 0);

    // 3. Learned causal sensitivity graph records `calc.py -> test_...` edge.
    let sens_path = mem_dir.join("sensitivity.tsv");
    let sens = fs::read_to_string(&sens_path)
        .unwrap_or_else(|err| panic!("missing {}: {err}", sens_path.display()));
    let has_calc_edge = sens.lines().any(|line| {
        let cols: Vec<&str> = line.split('\t').collect();
        cols.len() >= 4 && cols[1] == "calc.py" && cols[2].contains("test_") && cols[3] == "mutant"
    });
    assert!(
        has_calc_edge,
        "expected calc.py -> test_... edge in:\n{sens}"
    );

    // 4. `swarm inspect --json` exposes `mutation_proof`.
    let inspect_out = f
        .swarm()
        .arg("inspect")
        .arg(&f.repo)
        .arg("--run")
        .arg(&run_dir)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        inspect_out.status.success(),
        "{}",
        format_output(&inspect_out)
    );
    let inspect_json = parse_json(&String::from_utf8_lossy(&inspect_out.stdout)).unwrap();
    let inspect_proof = inspect_json
        .get("runs")
        .and_then(JsonVal::as_arr)
        .and_then(|runs| runs.first())
        .and_then(|run| run.get("mutation_proof"))
        .unwrap_or_else(|| panic!("missing runs[0].mutation_proof in {inspect_json:?}"));
    assert_eq!(
        inspect_proof.get("kill_rate_pct").and_then(JsonVal::as_u64),
        Some(100),
        "{inspect_proof:?}"
    );
    assert_eq!(
        inspect_proof.get("survived").and_then(JsonVal::as_u64),
        Some(0),
        "{inspect_proof:?}"
    );

    // 5. `swarm pr` includes `Mutation proof`.
    let pr_out = f.swarm().arg("pr").arg(&run_dir).output().unwrap();
    assert!(pr_out.status.success(), "{}", format_output(&pr_out));
    let pr_text = String::from_utf8_lossy(&pr_out.stdout);
    assert!(pr_text.contains("Mutation proof"), "{pr_text}");
    assert!(pr_text.contains("100%"), "{pr_text}");

    // 6. `swarm viz` produces `blocks.html` containing the proof badge and proof data.
    let viz_out = f.swarm().arg("viz").arg(&run_dir).output().unwrap();
    assert!(viz_out.status.success(), "{}", format_output(&viz_out));
    let blocks_path = run_dir.join("blocks.html");
    assert!(blocks_path.is_file(), "missing {}", blocks_path.display());
    let html = fs::read_to_string(&blocks_path).unwrap();
    assert!(html.contains("id=\"proof-strip\""), "missing proof-strip");
    assert!(html.contains("Proof: "), "missing Proof badge template");
    let viz_data = extract_swarm_data_json(&html);
    let viz_proof = viz_data
        .get("mutation_proof")
        .expect("missing mutation_proof in blocks.html data");
    assert_eq!(
        viz_proof.get("kill_rate_pct").and_then(JsonVal::as_u64),
        Some(100),
        "{viz_proof:?}"
    );
}

fn setup_write_skew_repo(f: &Fixture) {
    f.write_repo_file(
        "pricing.py",
        "def calc_fee(amount):\n    return amount // 10\n",
    );
    f.write_repo_file(
        "checkout.py",
        "from pricing import calc_fee\n\n\ndef base_total(amount):\n    return amount\n",
    );
    f.write_repo_file("tests/__init__.py", "");
    f.write_repo_file(
        "tests/test_pricing.py",
        concat!(
            "import unittest\n",
            "from pricing import calc_fee\n\n\n",
            "class PricingTests(unittest.TestCase):\n",
            "    def test_default_fee(self):\n",
            "        self.assertEqual(calc_fee(100), 10)\n",
        ),
    );
    f.write_repo_file(
        "tests/test_checkout.py",
        concat!(
            "import unittest\n",
            "import checkout\n\n\n",
            "class CheckoutTests(unittest.TestCase):\n",
            "    def test_base_total(self):\n",
            "        self.assertEqual(checkout.base_total(100), 100)\n",
        ),
    );
    f.write_repo_file(
        "tests/test_integration.py",
        concat!(
            "import unittest\n",
            "import checkout\n\n\n",
            "class IntegrationTests(unittest.TestCase):\n",
            "    def test_checkout_end_to_end(self):\n",
            "        self.assertEqual(checkout.base_total(100), 100)\n",
            "        if hasattr(checkout, \"checkout_with_fee\"):\n",
            "            self.assertEqual(checkout.checkout_with_fee(100), 110)\n",
        ),
    );
    f.commit_all("base");
}

fn write_skew_worker(f: &Fixture, script_name: &str) -> PathBuf {
    f.write_script(
        script_name,
        r#"#!/bin/sh
set -eu
prompt=$(cat)
run_dir="$1"
sync_dir="$2"
mkdir -p "$sync_dir"

case "$prompt" in
  *"TASK_SKEW_PRICING"*)
    i=0
    while [ ! -f "$sync_dir/w2_started" ] && [ "$i" -lt 100 ]; do
      sleep 0.02
      i=$((i + 1))
    done
    cat > pricing.py <<'PY'
def calc_fee(amount, tier):
    rate = 20 if tier == "vip" else 10
    return amount * rate // 100
PY
    cat > tests/test_pricing.py <<'PY'
import unittest
from pricing import calc_fee


class PricingTests(unittest.TestCase):
    def test_tiered_fee(self):
        self.assertEqual(calc_fee(100, "standard"), 10)
        self.assertEqual(calc_fee(100, "vip"), 20)
PY
    ;;
  *"TASK_SKEW_CHECKOUT"*)
    : > "$sync_dir/w2_started"
    i=0
    while [ "$i" -lt 300 ]; do
      if [ -f "$run_dir/events.jsonl" ] && grep -q '"event":"block_landed"' "$run_dir/events.jsonl"; then
        break
      fi
      sleep 0.05
      i=$((i + 1))
    done
    cat > checkout.py <<'PY'
from pricing import calc_fee


def base_total(amount):
    return amount


def checkout_with_fee(amount):
    return amount + calc_fee(100)
PY
    cat > tests/test_checkout.py <<'PY'
import unittest
from unittest.mock import patch
import checkout


class CheckoutTests(unittest.TestCase):
    def test_base_total(self):
        self.assertEqual(checkout.base_total(100), 100)

    def test_checkout_with_fee_mocked(self):
        with patch("checkout.calc_fee", return_value=10):
            self.assertEqual(checkout.checkout_with_fee(100), 110)
PY
    ;;
  *)
    echo "unexpected skew task prompt" >&2
    exit 2
    ;;
esac
"#,
    )
}

#[test]
fn ssi_catches_cross_file_write_skew_in_escalate_and_strict_modes() {
    let f = Fixture::new("ssi-write-skew");
    setup_write_skew_repo(&f);

    let task1 = f.write_task("t1-pricing.md", "TASK_SKEW_PRICING\n");
    let task2 = f.write_task("t2-checkout.md", "TASK_SKEW_CHECKOUT\n");
    let worker = write_skew_worker(&f, "skew_worker.sh");
    let test_cmd = "python3 -m unittest discover -s tests -t .";

    // Arm A: `--ssi=strict` rejects Worker 2 immediately with a hazard naming `calc_fee`.
    let strict_run = f.root.join("run-strict");
    let strict_sync = f.root.join("sync-strict");
    let strict_flags = f.isolated_run_flags("strict");
    let mut strict_cmd = f.swarm();
    strict_cmd
        .arg("run")
        .arg(&f.repo)
        .arg("integration/ssi-strict")
        .arg(&strict_run)
        .arg(test_cmd)
        .args(["--ssi=strict", "--affected-tests", "--jobs", "2"])
        .args(&strict_flags)
        .arg(&task1)
        .arg(&task2)
        .args(["--", "sh"])
        .arg(&worker)
        .arg(&strict_run)
        .arg(&strict_sync);
    let strict_out = strict_cmd.output().unwrap();
    assert_eq!(
        strict_out.status.code(),
        Some(1),
        "{}",
        format_output(&strict_out)
    );

    let strict_summary = read_json_file(&strict_run.join("summary.json"));
    assert_eq!(
        strict_summary.get("landed").and_then(JsonVal::as_u64),
        Some(1),
        "{strict_summary:?}"
    );
    assert_eq!(
        strict_summary.get("conflicts").and_then(JsonVal::as_u64),
        Some(0),
        "cherry-pick must have zero textual conflicts: {strict_summary:?}"
    );
    assert!(
        strict_summary
            .get("ssi_hazards")
            .and_then(JsonVal::as_u64)
            .unwrap_or(0)
            >= 1,
        "{strict_summary:?}"
    );

    let strict_events = read_events(&strict_run);
    let strict_hazard = strict_events
        .iter()
        .find(|ev| ev.get("event").and_then(JsonVal::as_str) == Some("ssi_hazard"))
        .unwrap_or_else(|| panic!("missing ssi_hazard event in {strict_events:?}"));
    assert_eq!(
        strict_hazard.get("mode").and_then(JsonVal::as_str),
        Some("strict"),
        "{strict_hazard:?}"
    );
    let strict_has_symbol = strict_hazard
        .get("symbols")
        .and_then(JsonVal::as_arr)
        .is_some_and(|syms| syms.iter().any(|s| s.as_str() == Some("calc_fee")));
    assert!(strict_has_symbol, "expected calc_fee in {strict_hazard:?}");

    let strict_results = fs::read_to_string(strict_run.join("results.tsv")).unwrap();
    assert!(
        strict_results.contains("calc_fee"),
        "expected calc_fee diagnostic in results.tsv:\n{strict_results}"
    );

    // Arm B: `--ssi=escalate --affected-tests` escalates to full suite and catches TypeError.
    let esc_run = f.root.join("run-escalate");
    let esc_sync = f.root.join("sync-escalate");
    let esc_flags = f.isolated_run_flags("escalate");
    let mut esc_cmd = f.swarm();
    esc_cmd
        .arg("run")
        .arg(&f.repo)
        .arg("integration/ssi-escalate")
        .arg(&esc_run)
        .arg(test_cmd)
        .args(["--ssi=escalate", "--affected-tests", "--jobs", "2"])
        .args(&esc_flags)
        .arg(&task1)
        .arg(&task2)
        .args(["--", "sh"])
        .arg(&worker)
        .arg(&esc_run)
        .arg(&esc_sync);
    let esc_out = esc_cmd.output().unwrap();
    assert_eq!(
        esc_out.status.code(),
        Some(1),
        "{}",
        format_output(&esc_out)
    );

    let esc_summary = read_json_file(&esc_run.join("summary.json"));
    assert_eq!(
        esc_summary.get("landed").and_then(JsonVal::as_u64),
        Some(1),
        "{esc_summary:?}"
    );
    assert_eq!(
        esc_summary.get("conflicts").and_then(JsonVal::as_u64),
        Some(0),
        "{esc_summary:?}"
    );
    assert!(
        esc_summary
            .get("ssi_hazards")
            .and_then(JsonVal::as_u64)
            .unwrap_or(0)
            >= 1,
        "{esc_summary:?}"
    );

    let esc_events = read_events(&esc_run);
    let esc_hazard = esc_events
        .iter()
        .find(|ev| ev.get("event").and_then(JsonVal::as_str) == Some("ssi_hazard"))
        .unwrap_or_else(|| panic!("missing ssi_hazard event in {esc_events:?}"));
    assert_eq!(
        esc_hazard.get("mode").and_then(JsonVal::as_str),
        Some("escalate"),
        "{esc_hazard:?}"
    );
    let esc_has_symbol = esc_hazard
        .get("symbols")
        .and_then(JsonVal::as_arr)
        .is_some_and(|syms| syms.iter().any(|s| s.as_str() == Some("calc_fee")));
    assert!(esc_has_symbol, "expected calc_fee in {esc_hazard:?}");

    // Confirm the full suite actually ran and caught the cross-file TypeError.
    let agent2_log = fs::read_to_string(esc_run.join("agent-2/test.log")).unwrap_or_default();
    assert!(
        agent2_log.contains("TypeError") && agent2_log.contains("test_checkout_end_to_end"),
        "expected escalated full-suite TypeError in agent-2/test.log:\n{agent2_log}"
    );
}

#[test]
fn structural_union_resolves_trailing_comma_and_imports_while_preserving_real_conflicts() {
    // Part A: trailing-comma enum extension (`|base| == 1`) + concurrent import additions.
    let f = Fixture::new("structural-union");
    f.write_repo_file(
        "variants.rs",
        "pub enum EventKind {\n    Start,\n    Finish\n}\n",
    );
    f.write_repo_file(
        "app.py",
        "import sys\nimport os\n\n\ndef describe():\n    return \"ok\"\n",
    );
    f.write_repo_file(
        "check.py",
        concat!(
            "from pathlib import Path\n",
            "import app\n\n",
            "assert app.describe() == \"ok\"\n",
            "imports = [ln.strip() for ln in Path(\"app.py\").read_text().splitlines() if ln.startswith(\"import \")]\n",
            "assert len(imports) == len(set(imports)), f\"duplicate imports: {imports}\"\n",
            "src = Path(\"variants.rs\").read_text()\n",
            "assert \"<<<<<<<\" not in src and \">>>>>>>\" not in src\n",
            "body = src.split(\"{\", 1)[1].split(\"}\", 1)[0]\n",
            "items = [ln.strip() for ln in body.splitlines() if ln.strip()]\n",
            "for ln in items[:-1]:\n",
            "    assert ln.endswith(\",\"), f\"missing trailing comma on {ln!r}\"\n",
        ),
    );
    f.commit_all("base");

    let task1 = f.write_task("t1-retry.md", "TASK_UNION_ONE\n");
    let task2 = f.write_task("t2-cancel.md", "TASK_UNION_TWO\n");
    let worker = f.write_script(
        "union_worker.sh",
        r#"#!/bin/sh
set -eu
prompt=$(cat)
run_dir="$1"
sync_dir="$2"
mkdir -p "$sync_dir"

case "$prompt" in
  *"TASK_UNION_ONE"*)
    i=0
    while [ ! -f "$sync_dir/w2_started" ] && [ "$i" -lt 100 ]; do
      sleep 0.02
      i=$((i + 1))
    done
    cat > variants.rs <<'RS'
pub enum EventKind {
    Start,
    Finish,
    Retry
}
RS
    cat > app.py <<'PY'
import json
import math
import os
import sys


def describe():
    return "ok"
PY
    ;;
  *"TASK_UNION_TWO"*)
    : > "$sync_dir/w2_started"
    i=0
    while [ "$i" -lt 300 ]; do
      if [ -f "$run_dir/events.jsonl" ] && grep -q '"event":"block_landed"' "$run_dir/events.jsonl"; then
        break
      fi
      sleep 0.05
      i=$((i + 1))
    done
    cat > variants.rs <<'RS'
pub enum EventKind {
    Start,
    Finish,
    Cancel
}
RS
    cat > app.py <<'PY'
import math
import os
import re
import sys


def describe():
    return "ok"
PY
    ;;
  *)
    echo "unexpected union task" >&2
    exit 2
    ;;
esac
"#,
    );

    // 1. `--union=append-only` cannot resolve `|base| == 1` trailing-comma conflicts.
    let append_run = f.root.join("run-append");
    let append_sync = f.root.join("sync-append");
    let append_flags = f.isolated_run_flags("append");
    let append_out = f
        .swarm()
        .arg("run")
        .arg(&f.repo)
        .arg("integration/union-append")
        .arg(&append_run)
        .arg("python3 check.py")
        .args(["--union=append-only", "--jobs", "2"])
        .args(&append_flags)
        .arg(&task1)
        .arg(&task2)
        .args(["--", "sh"])
        .arg(&worker)
        .arg(&append_run)
        .arg(&append_sync)
        .output()
        .unwrap();
    assert_eq!(
        append_out.status.code(),
        Some(1),
        "{}",
        format_output(&append_out)
    );
    let append_summary = read_json_file(&append_run.join("summary.json"));
    assert_eq!(
        append_summary.get("landed").and_then(JsonVal::as_u64),
        Some(1),
        "{append_summary:?}"
    );
    assert!(
        append_summary
            .get("conflicts")
            .and_then(JsonVal::as_u64)
            .unwrap_or(0)
            >= 1,
        "{append_summary:?}"
    );

    // 2. `--union=structural` lands BOTH cleanly and records `structural_merges >= 1`.
    let struct_run = f.root.join("run-structural");
    let struct_sync = f.root.join("sync-structural");
    let struct_flags = f.isolated_run_flags("structural");
    let struct_out = f
        .swarm()
        .arg("run")
        .arg(&f.repo)
        .arg("integration/union-structural")
        .arg(&struct_run)
        .arg("python3 check.py")
        .args(["--union=structural", "--jobs", "2"])
        .args(&struct_flags)
        .arg(&task1)
        .arg(&task2)
        .args(["--", "sh"])
        .arg(&worker)
        .arg(&struct_run)
        .arg(&struct_sync)
        .output()
        .unwrap();
    assert!(
        struct_out.status.success(),
        "{}",
        format_output(&struct_out)
    );
    let struct_summary = read_json_file(&struct_run.join("summary.json"));
    assert_eq!(
        struct_summary.get("landed").and_then(JsonVal::as_u64),
        Some(2),
        "{struct_summary:?}"
    );
    assert!(
        struct_summary
            .get("structural_merges")
            .and_then(JsonVal::as_u64)
            .unwrap_or(0)
            >= 1,
        "{struct_summary:?}"
    );

    let merged_variants = f.git(&["show", "integration/union-structural:variants.rs"]);
    assert!(
        merged_variants.contains("Finish,")
            && merged_variants.contains("Retry")
            && merged_variants.contains("Cancel"),
        "{merged_variants}"
    );
    let merged_app = f.git(&["show", "integration/union-structural:app.py"]);
    for imp in [
        "import sys",
        "import os",
        "import json",
        "import math",
        "import re",
    ] {
        assert_eq!(
            merged_app.lines().filter(|l| l.trim() == imp).count(),
            1,
            "expected unique {imp} in:\n{merged_app}"
        );
    }

    // Part B: genuine in-place rewrite conflict STILL fails safely under `--union=structural`.
    let ctrl = Fixture::new("structural-control");
    ctrl.write_repo_file("policy.py", "def tax_rate():\n    return 5\n");
    ctrl.write_repo_file(
        "check.py",
        "import policy\nassert isinstance(policy.tax_rate(), int)\n",
    );
    ctrl.commit_all("base");

    let c_task1 = ctrl.write_task("c1.md", "TASK_CTRL_ONE\n");
    let c_task2 = ctrl.write_task("c2.md", "TASK_CTRL_TWO\n");
    let c_worker = ctrl.write_script(
        "ctrl_worker.sh",
        r#"#!/bin/sh
set -eu
prompt=$(cat)
run_dir="$1"
sync_dir="$2"
mkdir -p "$sync_dir"

case "$prompt" in
  *"TASK_CTRL_ONE"*)
    i=0
    while [ ! -f "$sync_dir/w2_started" ] && [ "$i" -lt 100 ]; do
      sleep 0.02
      i=$((i + 1))
    done
    printf 'def tax_rate():\n    return 8\n' > policy.py
    ;;
  *"TASK_CTRL_TWO"*)
    : > "$sync_dir/w2_started"
    i=0
    while [ "$i" -lt 300 ]; do
      if [ -f "$run_dir/events.jsonl" ] && grep -q '"event":"block_landed"' "$run_dir/events.jsonl"; then
        break
      fi
      sleep 0.05
      i=$((i + 1))
    done
    printf 'def tax_rate():\n    return 12\n' > policy.py
    ;;
  *)
    exit 2
    ;;
esac
"#,
    );

    let ctrl_run = ctrl.root.join("run-ctrl");
    let ctrl_sync = ctrl.root.join("sync-ctrl");
    let ctrl_flags = ctrl.isolated_run_flags("ctrl");
    let ctrl_out = ctrl
        .swarm()
        .arg("run")
        .arg(&ctrl.repo)
        .arg("integration/union-control")
        .arg(&ctrl_run)
        .arg("python3 check.py")
        .args(["--union=structural", "--jobs", "2"])
        .args(&ctrl_flags)
        .arg(&c_task1)
        .arg(&c_task2)
        .args(["--", "sh"])
        .arg(&c_worker)
        .arg(&ctrl_run)
        .arg(&ctrl_sync)
        .output()
        .unwrap();
    assert_eq!(
        ctrl_out.status.code(),
        Some(1),
        "{}",
        format_output(&ctrl_out)
    );
    let ctrl_summary = read_json_file(&ctrl_run.join("summary.json"));
    assert_eq!(
        ctrl_summary.get("landed").and_then(JsonVal::as_u64),
        Some(1),
        "{ctrl_summary:?}"
    );
    assert!(
        ctrl_summary
            .get("conflicts")
            .and_then(JsonVal::as_u64)
            .unwrap_or(0)
            >= 1,
        "{ctrl_summary:?}"
    );
    let ctrl_policy = ctrl.git(&["show", "integration/union-control:policy.py"]);
    assert!(
        ctrl_policy.contains("return 8") && !ctrl_policy.contains("return 12"),
        "genuine rewrite conflict must not silently corrupt policy.py:\n{ctrl_policy}"
    );
}

#[test]
fn worker_context_uses_the_checked_out_snapshot() {
    let f = Fixture::new("context-snapshot");
    f.write_repo_file("src/target.rs", "pub fn committed_target() {}\n");
    f.write_repo_file(
        "src/peer.rs",
        "pub fn committed_peer() { committed_target() }\n",
    );
    f.commit_all("base");
    f.write_repo_file("src/target.rs", "pub fn local_target() {}\n");
    f.write_repo_file(
        "src/peer.rs",
        "pub fn local_peer() { committed_target() }\n",
    );
    f.write_repo_file("src/untracked.rs", "pub fn local_untracked() {}\n");
    let task = f.write_task("context.md", "Update src/target.rs and src/untracked.rs\n");
    let runner = f.write_script(
        "capture",
        r#"#!/bin/sh
set -eu
cat > "$1"
echo done > marker
if test -f .swarm/land; then sh .swarm/land; fi
"#,
    );
    for mode in ["plain", "land"] {
        let prompt = f.root.join(format!("{mode}.prompt"));
        let mut cmd = f.swarm();
        cmd.arg("run")
            .arg(&f.repo)
            .arg(mode)
            .arg(f.root.join(mode))
            .arg("true")
            .args(f.isolated_run_flags(mode))
            .arg("--no-auto-merge");
        if mode == "land" {
            cmd.arg("--land");
        }
        let out = cmd
            .arg(&task)
            .arg("--")
            .arg(&runner)
            .arg(&prompt)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", format_output(&out));
        let bytes = swarm_workspace::nofollow::read_no_follow(&prompt, 64 * 1024).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("committed_target"), "{text}");
        assert!(text.contains("committed_peer"), "{text}");
        for local in ["local_target", "local_peer", "local_untracked"] {
            assert!(!text.contains(local), "{text}");
        }
    }
}

#[test]
fn auto_route_and_contract_first_plan_zero_tokens() {
    let f = Fixture::new("auto-route");
    // Commit each file separately so Git co-change history stays 0 between them.
    f.write_repo_file("src/alpha.rs", "pub fn alpha() -> i32 {\n    1\n}\n");
    f.commit_all("add alpha");
    f.write_repo_file("src/beta.rs", "pub fn beta() -> i32 {\n    2\n}\n");
    f.commit_all("add beta");

    // (a) Two disjoint files + independent goal -> 0 model calls (`-- false`), 2 task files.
    let out_disjoint = f.root.join("plan-disjoint");
    let res_disjoint = f
        .swarm()
        .args([
            "goal",
            "Add alpha_helper in src/alpha.rs and independently add beta_helper in src/beta.rs.",
        ])
        .arg(&f.repo)
        .args(["--auto-route", "--max-tasks", "2", "--out-dir"])
        .arg(&out_disjoint)
        .args(["--json", "--", "false"])
        .output()
        .unwrap();
    assert!(
        res_disjoint.status.success(),
        "{}",
        format_output(&res_disjoint)
    );
    let json_disjoint = parse_json(&String::from_utf8_lossy(&res_disjoint.stdout)).unwrap();
    let tasks_disjoint = json_disjoint
        .get("tasks")
        .and_then(JsonVal::as_arr)
        .unwrap();
    assert_eq!(tasks_disjoint.len(), 2, "{json_disjoint:?}");
    for task in tasks_disjoint {
        let deps = task.get("depends_on").and_then(JsonVal::as_arr).unwrap();
        assert!(deps.is_empty(), "expected independent tasks: {task:?}");
    }
    let files_disjoint = fs::read_dir(&out_disjoint)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().and_then(|e| e.to_str()) == Some("md"))
        .count();
    assert_eq!(files_disjoint, 2);

    // (b) Coupled goal text (`"used by"`) -> 0 model calls (`-- false`), 1 direct task.
    let out_coupled = f.root.join("plan-coupled");
    let res_coupled = f
        .swarm()
        .args([
            "goal",
            "Add shared_score in src/alpha.rs, used by src/beta.rs to format results.",
        ])
        .arg(&f.repo)
        .args(["--auto-route", "--max-tasks", "2", "--out-dir"])
        .arg(&out_coupled)
        .args(["--json", "--", "false"])
        .output()
        .unwrap();
    assert!(
        res_coupled.status.success(),
        "{}",
        format_output(&res_coupled)
    );
    let json_coupled = parse_json(&String::from_utf8_lossy(&res_coupled.stdout)).unwrap();
    let tasks_coupled = json_coupled.get("tasks").and_then(JsonVal::as_arr).unwrap();
    assert_eq!(tasks_coupled.len(), 1, "{json_coupled:?}");
    let files_coupled = fs::read_dir(&out_coupled)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().and_then(|e| e.to_str()) == Some("md"))
        .count();
    assert_eq!(files_coupled, 1);

    // (c) `--auto-route --contract-first --max-tasks 2` -> Wave-0 `contract` + Wave-1 `depends_on: [contract]`.
    let out_contract = f.root.join("plan-contract");
    let res_contract = f
        .swarm()
        .args([
            "goal",
            "Add alpha_helper in src/alpha.rs and independently add beta_helper in src/beta.rs.",
        ])
        .arg(&f.repo)
        .args([
            "--auto-route",
            "--contract-first",
            "--max-tasks",
            "2",
            "--out-dir",
        ])
        .arg(&out_contract)
        .args(["--json", "--", "false"])
        .output()
        .unwrap();
    assert!(
        res_contract.status.success(),
        "{}",
        format_output(&res_contract)
    );
    let json_contract = parse_json(&String::from_utf8_lossy(&res_contract.stdout)).unwrap();
    let tasks_contract = json_contract
        .get("tasks")
        .and_then(JsonVal::as_arr)
        .unwrap();
    assert_eq!(tasks_contract.len(), 3, "{json_contract:?}");
    assert_eq!(
        tasks_contract[0].get("name").and_then(JsonVal::as_str),
        Some("contract"),
        "{json_contract:?}"
    );
    assert!(
        tasks_contract[0]
            .get("depends_on")
            .and_then(JsonVal::as_arr)
            .is_some_and(|deps| deps.is_empty()),
        "{json_contract:?}"
    );
    for wave1 in &tasks_contract[1..] {
        let deps: Vec<&str> = wave1
            .get("depends_on")
            .and_then(JsonVal::as_arr)
            .unwrap()
            .iter()
            .filter_map(JsonVal::as_str)
            .collect();
        assert_eq!(deps, vec!["contract"], "{wave1:?}");
    }
    let task_files: Vec<String> = json_contract
        .get("task_files")
        .and_then(JsonVal::as_arr)
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    assert_eq!(task_files.len(), 3);
    assert!(task_files[0].ends_with("01-contract.md"), "{task_files:?}");
    for wave1_file in &task_files[1..] {
        let content = fs::read_to_string(wave1_file).unwrap();
        assert!(
            content.contains("depends_on: [contract]"),
            "missing depends_on: [contract] in {wave1_file}:\n{content}"
        );
    }
}

#[test]
fn swarm_verify_cli_and_mcp_verify_diff_proof_and_differential_compare() {
    let f = Fixture::new("verify-cli-mcp");
    f.write_repo_file("calc.py", "def version():\n    return \"v1\"\n");
    f.write_repo_file(
        "test_calc.py",
        concat!(
            "import unittest\n",
            "import calc\n\n\n",
            "class CalcTests(unittest.TestCase):\n",
            "    def test_version(self):\n",
            "        self.assertEqual(calc.version(), \"v1\")\n",
        ),
    );
    f.write_repo_file(
        "style.py",
        "def closest_style(percent):\n    return \"balanced\"\n",
    );
    f.write_repo_file(
        "probe.py",
        concat!(
            "import os\n",
            "import sys\n",
            "from style import closest_style\n\n",
            "raw = os.environ.get(\"SWARM_PROBE_INPUT\")\n",
            "if raw is None or raw == \"\":\n",
            "    raw = sys.stdin.read()\n",
            "print(closest_style(int(raw.strip())))\n",
        ),
    );
    let base_sha = f.commit_all("base");
    f.git(&["branch", "base", &base_sha]);

    let classify_src = concat!(
        "def version():\n",
        "    return \"v1\"\n\n\n",
        "def classify(x):\n",
        "    if x <= 10:\n",
        "        return \"low\"\n",
        "    return \"high\"\n",
    );

    // Branch `weak_branch`: passes weak unit tests, fails 100% mutation proof.
    f.git(&["checkout", "--quiet", "-b", "weak_branch", "base"]);
    f.write_repo_file("calc.py", classify_src);
    f.write_repo_file(
        "test_calc.py",
        concat!(
            "import unittest\n",
            "import calc\n\n\n",
            "class CalcTests(unittest.TestCase):\n",
            "    def test_version(self):\n",
            "        self.assertEqual(calc.version(), \"v1\")\n\n",
            "    def test_classify_basic(self):\n",
            "        self.assertEqual(calc.classify(5), \"low\")\n",
            "        self.assertEqual(calc.classify(20), \"high\")\n",
        ),
    );
    f.commit_all("weak branch");

    // Branch `strong_branch`: kills 100% of mutants.
    f.git(&["checkout", "--quiet", "-b", "strong_branch", "base"]);
    f.write_repo_file("calc.py", classify_src);
    f.write_repo_file(
        "test_calc.py",
        concat!(
            "import unittest\n",
            "import calc\n\n\n",
            "class CalcTests(unittest.TestCase):\n",
            "    def test_version(self):\n",
            "        self.assertEqual(calc.version(), \"v1\")\n\n",
            "    def test_classify_full(self):\n",
            "        self.assertEqual(calc.classify(5), \"low\")\n",
            "        self.assertEqual(calc.classify(10), \"low\")\n",
            "        self.assertEqual(calc.classify(20), \"high\")\n",
        ),
    );
    f.commit_all("strong branch");

    // Branches `bug_min` and `fix_min`: agree on 50, diverge/crash on Int64::MIN.
    f.git(&["checkout", "--quiet", "-b", "bug_min", "base"]);
    f.write_repo_file(
        "style.py",
        concat!(
            "INT64_MIN = -(1 << 63)\n",
            "INT64_MAX = (1 << 63) - 1\n\n\n",
            "def closest_style(percent):\n",
            "    diff = percent - 40\n",
            "    if diff < INT64_MIN or diff > INT64_MAX:\n",
            "        raise OverflowError(\"Int64 overflow\")\n",
            "    return \"run_focused\" if percent <= 40 else \"balanced\"\n",
        ),
    );
    f.commit_all("buggy min overflow");

    f.git(&["checkout", "--quiet", "-b", "fix_min", "base"]);
    f.write_repo_file(
        "style.py",
        concat!(
            "def closest_style(percent):\n",
            "    if percent <= 40:\n",
            "        return \"run_focused\"\n",
            "    return \"balanced\"\n",
        ),
    );
    f.commit_all("safe min clamp");
    f.git(&["checkout", "--quiet", "main"]);

    let test_cmd = "python3 -m unittest discover -s .";

    // 1. CLI `swarm verify` on weak_branch -> exit 1 with survived >= 1.
    let weak_out = f
        .swarm()
        .arg("verify")
        .arg(&f.repo)
        .args([
            "base..weak_branch",
            "--test",
            test_cmd,
            "--min-kill",
            "100",
            "--mutation-budget",
            "4",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        weak_out.status.code(),
        Some(1),
        "{}",
        format_output(&weak_out)
    );
    let weak_json = parse_json(&String::from_utf8_lossy(&weak_out.stdout)).unwrap();
    assert_eq!(
        weak_json.get("test_passed").and_then(JsonVal::as_bool),
        Some(true),
        "{weak_json:?}"
    );
    assert_eq!(
        weak_json.get("passed").and_then(JsonVal::as_bool),
        Some(false),
        "{weak_json:?}"
    );
    let weak_mut = weak_json.get("mutation").unwrap();
    assert!(
        weak_mut
            .get("survived")
            .and_then(JsonVal::as_u64)
            .unwrap_or(0)
            >= 1,
        "{weak_json:?}"
    );

    // 2. CLI `swarm verify` on strong_branch -> exit 0 with kill_rate_pct == 100.
    let strong_out = f
        .swarm()
        .arg("verify")
        .arg(&f.repo)
        .args([
            "base..strong_branch",
            "--test",
            test_cmd,
            "--min-kill",
            "100",
            "--mutation-budget",
            "4",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        strong_out.status.code(),
        Some(0),
        "{}",
        format_output(&strong_out)
    );
    let strong_json = parse_json(&String::from_utf8_lossy(&strong_out.stdout)).unwrap();
    assert_eq!(
        strong_json.get("passed").and_then(JsonVal::as_bool),
        Some(true),
        "{strong_json:?}"
    );
    assert_eq!(
        strong_json
            .get("mutation")
            .and_then(|m| m.get("kill_rate_pct"))
            .and_then(JsonVal::as_u64),
        Some(100),
        "{strong_json:?}"
    );

    // 3. CLI `swarm verify --compare` -> exit 1 with disagreement on Int64::MIN, agreement on 50.
    let cmp_out = f
        .swarm()
        .arg("verify")
        .arg(&f.repo)
        .args([
            "--compare",
            "bug_min",
            "fix_min",
            "--probe",
            "python3 probe.py",
            "--input",
            "50",
            "--input",
            "-9223372036854775808",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        cmp_out.status.code(),
        Some(1),
        "{}",
        format_output(&cmp_out)
    );
    let cmp_json = parse_json(&String::from_utf8_lossy(&cmp_out.stdout)).unwrap();
    assert_eq!(
        cmp_json.get("probes_run").and_then(JsonVal::as_u64),
        Some(2),
        "{cmp_json:?}"
    );
    assert_eq!(
        cmp_json.get("agreements").and_then(JsonVal::as_u64),
        Some(1),
        "{cmp_json:?}"
    );
    let disagreements = cmp_json
        .get("disagreements")
        .and_then(JsonVal::as_arr)
        .unwrap();
    assert_eq!(disagreements.len(), 1, "{cmp_json:?}");
    assert_eq!(
        disagreements[0].get("input").and_then(JsonVal::as_str),
        Some("-9223372036854775808"),
        "{cmp_json:?}"
    );
    assert_ne!(
        disagreements[0].get("ref_a_exit").and_then(JsonVal::as_i64),
        Some(0),
        "{cmp_json:?}"
    );
    assert_eq!(
        disagreements[0].get("ref_b_exit").and_then(JsonVal::as_i64),
        Some(0),
        "{cmp_json:?}"
    );

    // 4. MCP stdio JSON-RPC: `tools/list` (16 `swarm_*` tools including `swarm_verify` and `swarm_init`) + `tools/call`.
    let mut server = f
        .swarm()
        .arg("mcp")
        .arg("--data-dir")
        .arg(f.root.join("mcp-data"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = server.stdin.take().unwrap();
        let repo_json = JsonVal::Str(f.repo.display().to_string()).to_json_string();
        writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list"}}"#).unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"swarm_verify","arguments":{{"repo":{repo_json},"range":"base..strong_branch","test_cmd":"{test_cmd}","min_kill_pct":100,"mutation_budget":4}}}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"swarm_verify","arguments":{{"repo":{repo_json},"compare":["bug_min","fix_min"],"probe_cmd":"python3 probe.py","probe_inputs":["50","-9223372036854775808"]}}}}}}"#
        )
        .unwrap();
    }
    let mcp_out = server.wait_with_output().unwrap();
    assert!(mcp_out.status.success(), "{}", format_output(&mcp_out));
    let mut responses: Vec<JsonVal> = String::from_utf8_lossy(&mcp_out.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| parse_json(line).unwrap_or_else(|e| panic!("bad MCP JSON: {e}\n{line}")))
        .collect();
    // Concurrent verification jobs can finish in either order. Match the
    // request IDs and reject missing, extra or duplicated responses.
    let response_id = |r: &JsonVal| r.get("id").and_then(JsonVal::as_u64);
    responses.sort_by_key(response_id);
    assert_eq!(
        responses.iter().map(response_id).collect::<Vec<_>>(),
        [Some(1), Some(2), Some(3)],
        "{responses:?}"
    );

    // tools/list check: 16 public `swarm_*` tools including `swarm_verify` and `swarm_init`.
    let tools = responses[0]
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonVal::as_arr)
        .unwrap();
    let public_names: Vec<&str> = tools
        .iter()
        .filter_map(|t| t.get("name").and_then(JsonVal::as_str))
        .filter(|name| name.starts_with("swarm_"))
        .collect();
    assert_eq!(public_names.len(), 16, "{public_names:?}");
    assert!(
        public_names.contains(&"swarm_verify"),
        "missing swarm_verify in {public_names:?}"
    );
    assert!(
        public_names.contains(&"swarm_init"),
        "missing swarm_init in {public_names:?}"
    );

    // tools/call #2: mutation diff proof via MCP.
    let res2 = responses[1].get("result").unwrap();
    assert_eq!(res2.get("isError").and_then(JsonVal::as_bool), Some(false));
    let sc2 = res2.get("structuredContent").unwrap();
    assert_eq!(sc2.get("passed").and_then(JsonVal::as_bool), Some(true));
    assert_eq!(
        sc2.get("mutation")
            .and_then(|m| m.get("kill_rate_pct"))
            .and_then(JsonVal::as_u64),
        Some(100),
        "{sc2:?}"
    );

    // tools/call #3: differential compare via MCP.
    let res3 = responses[2].get("result").unwrap();
    assert_eq!(res3.get("isError").and_then(JsonVal::as_bool), Some(false));
    let sc3 = res3.get("structuredContent").unwrap();
    assert_eq!(sc3.get("probes_run").and_then(JsonVal::as_u64), Some(2));
    assert_eq!(sc3.get("agreements").and_then(JsonVal::as_u64), Some(1));
    let mcp_dis = sc3.get("disagreements").and_then(JsonVal::as_arr).unwrap();
    assert_eq!(mcp_dis.len(), 1, "{sc3:?}");
    assert_eq!(
        mcp_dis[0].get("input").and_then(JsonVal::as_str),
        Some("-9223372036854775808"),
        "{sc3:?}"
    );
}

#[test]
fn profile_proof_and_resume_preserve_v03_settings() {
    let f = Fixture::new("profile-proof-resume");
    f.write_repo_file("calc.py", "def version():\n    return \"v1\"\n");
    f.write_repo_file("tests/__init__.py", "");
    f.write_repo_file(
        "tests/test_calc.py",
        concat!(
            "import unittest\n",
            "import calc\n\n\n",
            "class CalcTests(unittest.TestCase):\n",
            "    def test_version(self):\n",
            "        self.assertEqual(calc.version(), \"v1\")\n",
        ),
    );
    f.commit_all("base");

    let run_dir = f.root.join("run");
    let resume_dir = f.root.join("run-resume");
    let allow_second = f.root.join("allow-second");
    let task1 = f.write_task("t1-pass.md", "TASK_PROOF_PASS\n");
    let task2 = f.write_task("t2-retry.md", "TASK_PROOF_RETRY\n");

    let worker = f.write_script(
        "proof_resume_worker.sh",
        r#"#!/bin/sh
set -eu
prompt=$(cat)
allow_file="$1"

case "$prompt" in
  *"TASK_PROOF_PASS"*)
    cat > calc.py <<'PY'
def version():
    return "v1"


def is_small(x):
    if x <= 5:
        return "small"
    return "large"
PY
    cat > tests/test_calc.py <<'PY'
import unittest
import calc


class CalcTests(unittest.TestCase):
    def test_version(self):
        self.assertEqual(calc.version(), "v1")

    def test_is_small(self):
        self.assertEqual(calc.is_small(5), "small")
        self.assertEqual(calc.is_small(10), "large")
PY
    sh .swarm/land
    ;;
  *"TASK_PROOF_RETRY"*)
    if [ ! -f "$allow_file" ]; then
      echo "simulated first-run failure" >&2
      exit 1
    fi
    cat > extra.py <<'PY'
def tag(x):
    if x <= 3:
        return "low"
    return "high"
PY
    cat > tests/test_extra.py <<'PY'
import unittest
import extra


class ExtraTests(unittest.TestCase):
    def test_tag(self):
        self.assertEqual(extra.tag(3), "low")
        self.assertEqual(extra.tag(9), "high")
PY
    sh .swarm/land
    ;;
  *)
    echo "unexpected proof task" >&2
    exit 2
    ;;
esac
"#,
    );

    let flags = f.isolated_run_flags("proof");
    let first = f
        .swarm()
        .arg("run")
        .arg(&f.repo)
        .arg("integration/proof")
        .arg(&run_dir)
        .arg("python3 -m unittest discover -s tests -t .")
        .args([
            "--profile",
            "proof",
            "--mutation-budget",
            "4",
            "--mutation-min-kill",
            "90",
            "--jobs",
            "1",
        ])
        .args(&flags)
        .arg(&task1)
        .arg(&task2)
        .args(["--", "sh"])
        .arg(&worker)
        .arg(&allow_second)
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(1), "{}", format_output(&first));

    // Initial `--profile proof` run writes mutation-proof.json and persists all v0.3 flags.
    let first_cert = load_proof_certificate(&run_dir)
        .expect("initial --profile proof run should write certificate");
    assert_eq!(first_cert.kill_rate_pct, 100);
    assert_eq!(first_cert.survived, 0);

    let saved = load_run_flags(&run_dir).expect("run flags should be saved");
    assert_eq!(saved.profile.as_deref(), Some("proof"));
    assert_eq!(saved.union_mode, "structural");
    assert_eq!(saved.protect.as_deref(), Some("tests"));
    assert_eq!(saved.protect_mode, "identity");
    assert_eq!(saved.ssi_mode, "escalate");
    assert_eq!(saved.mutation_mode, "report");
    assert_eq!(saved.mutation_budget, Some(4));
    assert_eq!(saved.mutation_min_kill, Some(90));
    assert!(saved.land);
    assert!(saved.warm_workers);
    assert!(saved.eager_workers);
    assert!(saved.restore_failed_edits);

    // Unblock task 2 and resume: all v0.3 settings must persist cleanly into the resumed run.
    fs::write(&allow_second, "go\n").unwrap();
    let resumed = f.swarm().arg("resume").arg(&run_dir).output().unwrap();
    assert!(resumed.status.success(), "{}", format_output(&resumed));

    let resumed_manifest = load_run_manifest(&resume_dir).unwrap();
    assert_eq!(resumed_manifest.branch, "integration/proof-resume");

    let resumed_flags = load_run_flags(&resume_dir).expect("resumed flags should be saved");
    assert_eq!(resumed_flags.profile.as_deref(), Some("proof"));
    assert_eq!(resumed_flags.union_mode, "structural");
    assert_eq!(resumed_flags.protect.as_deref(), Some("tests"));
    assert_eq!(resumed_flags.protect_mode, "identity");
    assert_eq!(resumed_flags.ssi_mode, "escalate");
    assert_eq!(resumed_flags.mutation_mode, "report");
    assert_eq!(resumed_flags.mutation_budget, Some(4));
    assert_eq!(resumed_flags.mutation_min_kill, Some(90));
    assert!(resumed_flags.land);
    assert!(resumed_flags.warm_workers);
    assert!(resumed_flags.eager_workers);
    assert!(resumed_flags.restore_failed_edits);

    let resumed_cert = load_proof_certificate(&resume_dir)
        .expect("resumed --profile proof run should also write mutation-proof.json");
    assert_eq!(resumed_cert.kill_rate_pct, 100);
    assert_eq!(resumed_cert.survived, 0);

    let calc_on_branch = f.git(&["show", "integration/proof-resume:calc.py"]);
    let extra_on_branch = f.git(&["show", "integration/proof-resume:extra.py"]);
    assert!(calc_on_branch.contains("def is_small"), "{calc_on_branch}");
    assert!(extra_on_branch.contains("def tag"), "{extra_on_branch}");
}
