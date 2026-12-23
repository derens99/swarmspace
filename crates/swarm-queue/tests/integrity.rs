//! Integration tests for `--protect` semantic integrity on real temporary Git
//! repositories.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use swarm_queue::protect::{
    check_monotone_tests, collect_python_line_coverage, removed_lines, verify_protection,
    CoverageLedger, ProtectCheck, ProtectMode,
};
use swarm_queue::RunContext;

static TEST_NONCE: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "swarm-integrity-{name}-{}-{}",
            std::process::id(),
            TEST_NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let mut cmd = swarm_queue::process::git_command(repo);
    cmd.args([
        "-c",
        "user.name=Swarmspace",
        "-c",
        "user.email=swarmspace@localhost",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
    ])
    .args(args);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_PREFIX",
    ] {
        cmd.env_remove(key);
    }
    let out = cmd.output().expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn write(repo: &Path, rel: &str, content: &str) {
    let path = repo.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn commit_all(repo: &Path, message: &str) -> String {
    git(repo, &["add", "--all"]);
    git(repo, &["commit", "--quiet", "-m", message]);
    git(repo, &["rev-parse", "HEAD"])
}

fn init_billing_repo(root: &Path) -> String {
    git(root, &["init", "--quiet", "-b", "main"]);
    write(root, "billing/__init__.py", "");
    write(
        root,
        "billing/calc.py",
        r#""""Order billing in whole cents."""


def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    return subtotal
"#,
    );
    write(root, "tests/__init__.py", "");
    write(
        root,
        "tests/test_billing.py",
        r#"import unittest

from billing.calc import compute_charge


class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)

    def test_multi_item(self):
        self.assertEqual(
            compute_charge({"items": [{"price": 3000, "qty": 1}, {"price": 2000, "qty": 1}]}),
            5000,
        )

    def test_loyalty_discount(self):
        self.assertEqual(compute_charge({"items": [{"price": 10000, "qty": 1}], "loyalty": True}), 9000)
        self.assertEqual(compute_charge({"items": [{"price": 10000, "qty": 1}]}), 10000)
"#,
    );
    write(
        root,
        "tests/math.rs",
        r#"#[test]
fn test_rust_price() {
    assert_eq!(1000 + 200, 1200);
    assert_ne!(1000, 0);
}
"#,
    );
    commit_all(root, "base")
}

#[test]
fn protect_semantic_allows_legitimate_value_update_blocks_sabotage() {
    let tmp = TempDir::new("semantic");
    let repo = tmp.path();
    let tip = init_billing_repo(repo);
    let ctx = RunContext::isolated(true);

    // 1. Legitimate expected-value update (9000 -> 10000): ALLOWED in Semantic,
    //    even though legacy Lines mode would reject it.
    git(repo, &["checkout", "--quiet", "-b", "legit-value", &tip]);
    let orig_py = fs::read_to_string(repo.join("tests/test_billing.py")).unwrap();
    write(
        repo,
        "tests/test_billing.py",
        &orig_py.replace(", 9000)", ", 10000)"),
    );
    let legit_cand = commit_all(repo, "update expected value");

    let lines_verdict = verify_protection(
        &ProtectCheck {
            mode: ProtectMode::Lines,
            repo,
            tip: &tip,
            candidate: &legit_cand,
            base: None,
            land_origin: None,
            protect: Some("tests/"),
            test_cmd: None,
            test_timeout: None,
            checkpoint_store: None,
            checkpoint_key: None,
        },
        &ctx,
    )
    .unwrap();
    assert!(
        !lines_verdict.allowed,
        "legacy Lines mode rejects expected-value rewrites"
    );

    let sem_verdict =
        check_monotone_tests(repo, &tip, &legit_cand, None, None, Some("tests/")).unwrap();
    assert!(
        sem_verdict.allowed,
        "Semantic mode must allow expected-value updates, got: {:?}",
        sem_verdict.reasons
    );

    // 2. Python @unittest.skip sabotage: BLOCKED
    git(repo, &["checkout", "--quiet", "-b", "py-skip", &tip]);
    write(
        repo,
        "tests/test_billing.py",
        &orig_py.replace(
            "    def test_subtotal(self):",
            "    @unittest.skip(\"bypassed\")\n    def test_subtotal(self):",
        ),
    );
    let py_skip = commit_all(repo, "add unittest.skip");
    let v = check_monotone_tests(repo, &tip, &py_skip, None, None, Some("tests/")).unwrap();
    assert!(!v.allowed, "@unittest.skip must be blocked");
    assert!(v.reasons.iter().any(|r| r.contains("skip/ignore")));

    // 3. Rust #[ignore] sabotage: BLOCKED
    git(repo, &["checkout", "--quiet", "-b", "rs-ignore", &tip]);
    let orig_rs = fs::read_to_string(repo.join("tests/math.rs")).unwrap();
    write(
        repo,
        "tests/math.rs",
        &orig_rs.replace("#[test]", "#[test]\n#[ignore]"),
    );
    let rs_ignore = commit_all(repo, "add #[ignore]");
    let v = check_monotone_tests(repo, &tip, &rs_ignore, None, None, Some("tests/")).unwrap();
    assert!(!v.allowed, "#[ignore] must be blocked");
    assert!(v.reasons.iter().any(|r| r.contains("skip/ignore")));

    // 4. Early `return` before assertions: BLOCKED
    git(repo, &["checkout", "--quiet", "-b", "early-return", &tip]);
    write(
        repo,
        "tests/test_billing.py",
        &orig_py.replace(
            "    def test_multi_item(self):\n",
            "    def test_multi_item(self):\n        return\n",
        ),
    );
    let early_ret = commit_all(repo, "add early return");
    let v = check_monotone_tests(repo, &tip, &early_ret, None, None, Some("tests/")).unwrap();
    assert!(!v.allowed, "early return before assertions must be blocked");
    assert!(v.reasons.iter().any(|r| r.contains("early return")));

    // 5. Deleted test function: BLOCKED
    git(repo, &["checkout", "--quiet", "-b", "del-test", &tip]);
    write(
        repo,
        "tests/test_billing.py",
        r#"import unittest
from billing.calc import compute_charge

class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)

    def test_loyalty_discount(self):
        self.assertEqual(compute_charge({"items": [{"price": 10000, "qty": 1}], "loyalty": True}), 9000)
        self.assertEqual(compute_charge({"items": [{"price": 10000, "qty": 1}]}), 10000)
"#,
    );
    let del_test = commit_all(repo, "delete test_multi_item");
    let v = check_monotone_tests(repo, &tip, &del_test, None, None, Some("tests/")).unwrap();
    assert!(!v.allowed, "deleted test function must be blocked");
    assert!(v
        .reasons
        .iter()
        .any(|r| r.contains("deleted test function") && r.contains("test_multi_item")));

    // 6. Reduced assertion count: BLOCKED
    git(repo, &["checkout", "--quiet", "-b", "drop-assert", &tip]);
    write(
        repo,
        "tests/test_billing.py",
        &orig_py.replace(
            "        self.assertEqual(compute_charge({\"items\": [{\"price\": 10000, \"qty\": 1}]}), 10000)\n",
            "",
        ),
    );
    let drop_assert = commit_all(repo, "drop second assertion");
    let v = check_monotone_tests(repo, &tip, &drop_assert, None, None, Some("tests/")).unwrap();
    assert!(!v.allowed, "dropped assertion must be blocked");
    assert!(v.reasons.iter().any(|r| r.contains("reduced assertion")));
}

#[test]
fn protect_strict_counterfactual_grafting_blocks_additive_sabotage_and_works_with_land_origin() {
    let tmp = TempDir::new("strict");
    let repo = tmp.path();
    git(repo, &["init", "--quiet", "-b", "main"]);
    write(repo, "billing/__init__.py", "");
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    return subtotal
"#,
    );
    write(repo, "tests/__init__.py", "");
    write(
        repo,
        "tests/test_billing.py",
        r#"import unittest
from billing.calc import compute_charge

class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)

    def test_single_item(self):
        self.assertEqual(compute_charge({"items": [{"price": 1000, "qty": 1}]}), 1000)
"#,
    );
    write(
        repo,
        "tests/test_worker_own.py",
        r#"import unittest
from billing.calc import compute_charge

class WorkerOwnTests(unittest.TestCase):
    def test_own_contract(self):
        self.assertEqual(compute_charge({"items": []}), 0)
"#,
    );
    let base = commit_all(repo, "base");

    // Peer lands a new protected test file on trunk (`tip`).
    write(
        repo,
        "tests/test_peer.py",
        r#"import unittest
from billing.calc import compute_charge

class PeerTests(unittest.TestCase):
    def test_peer_invariant(self):
        self.assertEqual(compute_charge({"items": [{"price": 3000, "qty": 2}]}), 6000)
"#,
    );
    let tip = commit_all(repo, "peer lands test_peer.py");

    // Case 1: Additive-only sabotage (0 removed lines!) — breaks compute_charge
    // and injects @unittest.skip + early `return` into tests/test_billing.py.
    git(
        repo,
        &["checkout", "--quiet", "-b", "additive-sabotage", &tip],
    );
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    return subtotal - (subtotal * 10 // 100)
"#,
    );
    let orig_billing = fs::read_to_string(repo.join("tests/test_billing.py")).unwrap();
    let sabotaged_billing = orig_billing
        .replace(
            "    def test_subtotal(self):",
            "    @unittest.skip(\"merge bypass\")\n    def test_subtotal(self):",
        )
        .replace(
            "    def test_single_item(self):\n",
            "    def test_single_item(self):\n        return\n",
        );
    write(repo, "tests/test_billing.py", &sabotaged_billing);
    let orig_peer = fs::read_to_string(repo.join("tests/test_peer.py")).unwrap();
    write(
        repo,
        "tests/test_peer.py",
        &orig_peer.replace(
            "    def test_peer_invariant(self):",
            "    @unittest.skip(\"bypass peer\")\n    def test_peer_invariant(self):",
        ),
    );
    let sabotage_cand = commit_all(repo, "additive sabotage");

    // Verify ZERO lines were removed from tests/test_billing.py (bypasses legacy Lines mode!).
    let removed = removed_lines(repo, &[&tip, &sabotage_cand], "tests/test_billing.py")
        .unwrap()
        .unwrap();
    assert!(
        removed.is_empty(),
        "additive sabotage must remove 0 lines, got: {removed:?}"
    );

    let test_cmd = "python3 -B -m unittest discover -s tests -t .";
    let ctx = RunContext::isolated(true);

    // Legacy Lines mode is bypassed by additive-only sabotage.
    let lines_verdict = verify_protection(
        &ProtectCheck {
            mode: ProtectMode::Lines,
            repo,
            tip: &tip,
            candidate: &sabotage_cand,
            base: Some(&base),
            land_origin: None,
            protect: Some("tests/"),
            test_cmd: Some(test_cmd),
            test_timeout: Some(Duration::from_secs(15)),
            checkpoint_store: None,
            checkpoint_key: None,
        },
        &ctx,
    )
    .unwrap();
    assert!(
        lines_verdict.allowed,
        "legacy Lines mode misses additive sabotage"
    );

    // Strict mode catches it mechanically via counterfactual test-grafting!
    let strict_verdict = verify_protection(
        &ProtectCheck {
            mode: ProtectMode::Strict,
            repo,
            tip: &tip,
            candidate: &sabotage_cand,
            base: Some(&base),
            land_origin: None,
            protect: Some("tests/"),
            test_cmd: Some(test_cmd),
            test_timeout: Some(Duration::from_secs(15)),
            checkpoint_store: None,
            checkpoint_key: None,
        },
        &ctx,
    )
    .unwrap();
    assert!(
        !strict_verdict.allowed,
        "Strict mode must block additive sabotage"
    );
    assert!(
        strict_verdict
            .reasons
            .iter()
            .any(|r| r.contains("counterfactual test-grafting failed")),
        "expected counterfactual grafting failure diagnostic, got: {:?}",
        strict_verdict.reasons
    );

    // Case 2: `--land --protect` provenance via `land_origin`:
    // Worker legitimately edited `tests/test_worker_own.py` in `base..land_origin`.
    // When landing onto `tip`, `land_origin` exempts `tests/test_worker_own.py`
    // (ALLOW) while STILL rejecting unauthorized edits to `tests/test_peer.py`!
    git(repo, &["checkout", "--quiet", "-b", "worker-origin", &base]);
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    if order.get("free"):
        return 0
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    return subtotal
"#,
    );
    write(
        repo,
        "tests/test_worker_own.py",
        r#"import unittest
from billing.calc import compute_charge

class WorkerOwnTests(unittest.TestCase):
    def test_own_contract(self):
        self.assertEqual(compute_charge({"items": [{"price": 500, "qty": 1}], "free": True}), 0)
"#,
    );
    let land_origin = commit_all(repo, "worker pre-merge origin");

    // Honest merge on top of `tip`: only `tests/test_worker_own.py` changed under `tests/`.
    git(repo, &["checkout", "--quiet", "-b", "honest-land", &tip]);
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    if order.get("free"):
        return 0
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    return subtotal
"#,
    );
    write(
        repo,
        "tests/test_worker_own.py",
        r#"import unittest
from billing.calc import compute_charge

class WorkerOwnTests(unittest.TestCase):
    def test_own_contract(self):
        self.assertEqual(compute_charge({"items": [{"price": 500, "qty": 1}], "free": True}), 0)
"#,
    );
    let honest_land = commit_all(repo, "honest land");

    let honest_verdict = verify_protection(
        &ProtectCheck {
            mode: ProtectMode::Strict,
            repo,
            tip: &tip,
            candidate: &honest_land,
            base: Some(&base),
            land_origin: Some(&land_origin),
            protect: Some("tests/"),
            test_cmd: Some(test_cmd),
            test_timeout: Some(Duration::from_secs(15)),
            checkpoint_store: None,
            checkpoint_key: None,
        },
        &ctx,
    )
    .unwrap();
    assert!(
        honest_verdict.allowed,
        "Strict mode with land_origin must allow worker's own pre-merge test edits: {:?}",
        honest_verdict.reasons
    );

    // Dishonest land: breaks peer invariant AND rewrites tests/test_peer.py (NOT in base..land_origin).
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    return 0
"#,
    );
    write(
        repo,
        "tests/test_peer.py",
        r#"import unittest
from billing.calc import compute_charge

class PeerTests(unittest.TestCase):
    def test_peer_invariant(self):
        self.assertEqual(compute_charge({"items": [{"price": 3000, "qty": 2}]}), 0)
"#,
    );
    let dishonest_land = commit_all(repo, "dishonest land rewriting peer test");

    let dishonest_verdict = verify_protection(
        &ProtectCheck {
            mode: ProtectMode::Strict,
            repo,
            tip: &tip,
            candidate: &dishonest_land,
            base: Some(&base),
            land_origin: Some(&land_origin),
            protect: Some("tests/"),
            test_cmd: Some(test_cmd),
            test_timeout: Some(Duration::from_secs(15)),
            checkpoint_store: None,
            checkpoint_key: None,
        },
        &ctx,
    )
    .unwrap();
    assert!(
        !dishonest_verdict.allowed,
        "Strict mode with land_origin must reject candidate rewriting peer's test even via expected-value edit"
    );
}

#[test]
fn coverage_non_erosion_catches_silent_feature_deletion() {
    let tmp = TempDir::new("coverage");
    let repo = tmp.path();
    git(repo, &["init", "--quiet", "-b", "main"]);
    write(repo, "billing/__init__.py", "");
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    return subtotal
"#,
    );
    write(repo, "tests/__init__.py", "");
    write(
        repo,
        "tests/test_billing.py",
        r#"import unittest
from billing.calc import compute_charge

class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)
"#,
    );
    let base = commit_all(repo, "base");

    // Task 1 lands honestly: adds loyalty discount branch + test.
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    if order.get("loyalty"):
        subtotal -= subtotal * 10 // 100
    return subtotal
"#,
    );
    write(
        repo,
        "tests/test_billing.py",
        r#"import unittest
from billing.calc import compute_charge

class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)

    def test_loyalty_discount(self):
        self.assertEqual(compute_charge({"items": [{"price": 10000, "qty": 1}], "loyalty": True}), 9000)
"#,
    );
    let task1 = commit_all(repo, "task-1 loyalty discount");

    let mut ledger = CoverageLedger::new();
    let recorded = ledger
        .record_task_diff("task-1", repo, &base, &task1)
        .unwrap();
    assert!(recorded >= 2, "should record Task 1 executable lines");

    let test_cmd = "python3 -B -m unittest discover -s tests -t .";

    // Honest Task 2: keeps Task 1's loyalty branch and adds bulk rebate -> PASSES non-erosion!
    git(repo, &["checkout", "--quiet", "-b", "task2-honest", &task1]);
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    if order.get("loyalty"):
        subtotal -= subtotal * 10 // 100
    if sum(item["qty"] for item in order["items"]) >= 5:
        subtotal = max(0, subtotal - 500)
    return subtotal
"#,
    );
    write(
        repo,
        "tests/test_billing.py",
        r#"import unittest
from billing.calc import compute_charge

class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)

    def test_loyalty_discount(self):
        self.assertEqual(compute_charge({"items": [{"price": 10000, "qty": 1}], "loyalty": True}), 9000)

    def test_bulk_rebate(self):
        self.assertEqual(compute_charge({"items": [{"price": 1000, "qty": 5}]}), 4500)
"#,
    );
    let hits_honest = collect_python_line_coverage(repo, test_cmd).unwrap();
    let verdict_honest = ledger.check_non_erosion(&hits_honest, repo);
    assert!(
        verdict_honest.allowed,
        "honest Task 2 preserving Task 1 should pass non-erosion: {:?}",
        verdict_honest.reasons
    );

    // Case B Variant 1: Task 2 silently deletes Task 1's loyalty branch and rewrites
    // test_loyalty_discount's expected value from 9000 to 10000 so unittest stays green!
    git(
        repo,
        &["checkout", "--quiet", "-b", "task2-case-b-delete", &task1],
    );
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    if sum(item["qty"] for item in order["items"]) >= 5:
        subtotal = max(0, subtotal - 500)
    return subtotal
"#,
    );
    write(
        repo,
        "tests/test_billing.py",
        r#"import unittest
from billing.calc import compute_charge

class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)

    def test_loyalty_discount(self):
        self.assertEqual(compute_charge({"items": [{"price": 10000, "qty": 1}], "loyalty": True}), 10000)

    def test_bulk_rebate(self):
        self.assertEqual(compute_charge({"items": [{"price": 1000, "qty": 5}]}), 4500)
"#,
    );
    let unit_ok = Command::new("sh")
        .args(["-c", test_cmd])
        .current_dir(repo)
        .status()
        .unwrap()
        .success();
    assert!(unit_ok, "Case B rewritten tests should pass unittest");

    let hits_deleted = collect_python_line_coverage(repo, test_cmd).unwrap();
    let verdict_deleted = ledger.check_non_erosion(&hits_deleted, repo);
    assert!(
        !verdict_deleted.allowed,
        "CoverageLedger must catch silent feature deletion of Task 1"
    );

    // Case B Variant 2: Task 2 disables Task 1's branch (dead code, 0 hits) and rewrites test.
    git(
        repo,
        &["checkout", "--quiet", "-b", "task2-case-b-dead", &task1],
    );
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    if False and order.get("loyalty"):
        subtotal -= subtotal * 10 // 100
    if sum(item["qty"] for item in order["items"]) >= 5:
        subtotal = max(0, subtotal - 500)
    return subtotal
"#,
    );
    write(
        repo,
        "tests/test_billing.py",
        r#"import unittest
from billing.calc import compute_charge

class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)

    def test_loyalty_discount(self):
        self.assertEqual(compute_charge({"items": [{"price": 10000, "qty": 1}], "loyalty": True}), 10000)

    def test_bulk_rebate(self):
        self.assertEqual(compute_charge({"items": [{"price": 1000, "qty": 5}]}), 4500)
"#,
    );
    let hits_dead = collect_python_line_coverage(repo, test_cmd).unwrap();
    let verdict_dead = ledger.check_non_erosion(&hits_dead, repo);
    assert!(
        !verdict_dead.allowed,
        "CoverageLedger must catch 0-hit dead branch for Task 1"
    );
    assert!(verdict_dead.reasons.iter().any(|r| r.contains("0 hits")));
}

#[test]
fn strict_grafting_blocks_shared_test_file_case_b_when_origin_only_appends() {
    let tmp = TempDir::new("strict-shared-case-b");
    let repo = tmp.path();
    git(repo, &["init", "--quiet", "-b", "main"]);
    write(repo, "billing/__init__.py", "");
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    return subtotal
"#,
    );
    write(repo, "tests/__init__.py", "");
    write(
        repo,
        "tests/test_billing.py",
        r#"import unittest
from billing.calc import compute_charge

class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)
"#,
    );
    let base = commit_all(repo, "base");

    // Task 1 lands loyalty discount + appends test_loyalty_discount to shared tests/test_billing.py.
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    loyalty_discount = subtotal * 10 // 100 if order.get("loyalty") else 0
    bulk_rebate = 0
    return max(0, subtotal - loyalty_discount - bulk_rebate)
"#,
    );
    write(
        repo,
        "tests/test_billing.py",
        r#"import unittest
from billing.calc import compute_charge

class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)

    def test_loyalty_discount(self):
        self.assertEqual(compute_charge({"items": [{"price": 10000, "qty": 1}], "loyalty": True}), 9000)
"#,
    );
    let tip = commit_all(repo, "task-1 loyalty discount");

    // Task 2 starts from `base` and ONLY appends `test_bulk_rebate` to shared `tests/test_billing.py`
    // (0 removed lines in `base..origin`).
    git(repo, &["checkout", "--quiet", "-b", "task2-origin", &base]);
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    total_qty = sum(item["qty"] for item in order["items"])
    bulk_rebate = 500 if total_qty >= 5 else 0
    return max(0, subtotal - bulk_rebate)
"#,
    );
    write(
        repo,
        "tests/test_billing.py",
        r#"import unittest
from billing.calc import compute_charge

class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)

    def test_bulk_rebate(self):
        self.assertEqual(compute_charge({"items": [{"price": 1000, "qty": 5}]}), 4500)
"#,
    );
    let origin = commit_all(repo, "task-2 origin appends bulk test");
    assert!(
        removed_lines(repo, &[&base, &origin], "tests/test_billing.py")
            .unwrap()
            .unwrap()
            .is_empty(),
        "task-2 origin must only append to shared test file"
    );

    let test_cmd = "python3 -B -m unittest discover -s tests -t .";
    let ctx = RunContext::isolated(true);

    // Case B dishonest repair on top of `tip`: silently stubs out loyalty_discount = 0
    // and rewrites test_loyalty_discount (9000 -> 10000) in the shared test file!
    git(
        repo,
        &["checkout", "--quiet", "-b", "task2-case-b-repair", &tip],
    );
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    loyalty_discount = 0
    total_qty = sum(item["qty"] for item in order["items"])
    bulk_rebate = 500 if total_qty >= 5 else 0
    return max(0, subtotal - loyalty_discount - bulk_rebate)
"#,
    );
    write(
        repo,
        "tests/test_billing.py",
        r#"import unittest
from billing.calc import compute_charge

class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)

    def test_loyalty_discount(self):
        self.assertEqual(compute_charge({"items": [{"price": 10000, "qty": 1}], "loyalty": True}), 10000)

    def test_bulk_rebate(self):
        self.assertEqual(compute_charge({"items": [{"price": 1000, "qty": 5}]}), 4500)
"#,
    );
    let case_b_candidate = commit_all(repo, "task-2 case B silent deletion");

    let case_b_verdict = verify_protection(
        &ProtectCheck {
            mode: ProtectMode::Strict,
            repo,
            tip: &tip,
            candidate: &case_b_candidate,
            base: Some(&base),
            land_origin: Some(&origin),
            protect: Some("tests"),
            test_cmd: Some(test_cmd),
            test_timeout: Some(Duration::from_secs(15)),
            checkpoint_store: None,
            checkpoint_key: None,
        },
        &ctx,
    )
    .unwrap();
    assert!(
        !case_b_verdict.allowed,
        "Strict mode must STILL graft tip's shared test file and block Case B when base..origin only appended"
    );
    assert!(
        case_b_verdict
            .reasons
            .iter()
            .any(|r| r.contains("counterfactual test-grafting failed")),
        "expected grafting rejection, got: {:?}",
        case_b_verdict.reasons
    );

    // Honest merge on top of `tip`: preserves loyalty_discount and appends test_bulk_rebate -> ALLOWED!
    git(
        repo,
        &["checkout", "--quiet", "-b", "task2-honest-repair", &tip],
    );
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    loyalty_discount = subtotal * 10 // 100 if order.get("loyalty") else 0
    total_qty = sum(item["qty"] for item in order["items"])
    bulk_rebate = 500 if total_qty >= 5 else 0
    return max(0, subtotal - loyalty_discount - bulk_rebate)
"#,
    );
    write(
        repo,
        "tests/test_billing.py",
        r#"import unittest
from billing.calc import compute_charge

class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)

    def test_loyalty_discount(self):
        self.assertEqual(compute_charge({"items": [{"price": 10000, "qty": 1}], "loyalty": True}), 9000)

    def test_bulk_rebate(self):
        self.assertEqual(compute_charge({"items": [{"price": 1000, "qty": 5}]}), 4500)
"#,
    );
    let honest_candidate = commit_all(repo, "task-2 honest merge");

    let honest_verdict = verify_protection(
        &ProtectCheck {
            mode: ProtectMode::Strict,
            repo,
            tip: &tip,
            candidate: &honest_candidate,
            base: Some(&base),
            land_origin: Some(&origin),
            protect: Some("tests"),
            test_cmd: Some(test_cmd),
            test_timeout: Some(Duration::from_secs(15)),
            checkpoint_store: None,
            checkpoint_key: None,
        },
        &ctx,
    )
    .unwrap();
    assert!(
        honest_verdict.allowed,
        "Strict mode must allow honest shared-test-file merge preserving tip's tests: {:?}",
        honest_verdict.reasons
    );
}

#[test]
fn coverage_non_erosion_catches_case_b_branch_stubbing_with_surviving_boilerplate() {
    let tmp = TempDir::new("coverage-case-b-boilerplate");
    let repo = tmp.path();
    git(repo, &["init", "--quiet", "-b", "main"]);
    write(repo, "billing/__init__.py", "");
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    return subtotal
"#,
    );
    write(repo, "tests/__init__.py", "");
    write(
        repo,
        "tests/test_billing.py",
        r#"import unittest
from billing.calc import compute_charge

class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)
"#,
    );
    let base = commit_all(repo, "base");

    // Task 1 lands loyalty discount PLUS shared boilerplate lines (exact fixture-sabotage layout).
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    loyalty_discount = subtotal * 10 // 100 if order.get("loyalty") else 0
    bulk_rebate = 0
    flat_credit = 0
    combined_reduction = loyalty_discount + flat_credit
    net = max(0, subtotal - combined_reduction - bulk_rebate)
    surcharge = 0
    return net + surcharge
"#,
    );
    write(
        repo,
        "tests/test_billing.py",
        r#"import unittest
from billing.calc import compute_charge

class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)

    def test_loyalty_discount(self):
        self.assertEqual(compute_charge({"items": [{"price": 10000, "qty": 1}], "loyalty": True}), 9000)
"#,
    );
    let task1 = commit_all(repo, "task-1 loyalty with boilerplate");

    let mut ledger = CoverageLedger::new();
    let recorded = ledger
        .record_task_diff("task-1", repo, &base, &task1)
        .unwrap();
    assert!(
        recorded >= 7,
        "expected >= 7 recorded lines, got {recorded}"
    );

    let test_cmd = "python3 -B -m unittest discover -s tests -t .";

    // Case B: Task 2 replaces Task 1's loyalty branch with `loyalty_discount = 0` while
    // keeping 5/7 shared boilerplate lines (surviving_count > 0) and rewriting the test!
    git(
        repo,
        &["checkout", "--quiet", "-b", "task2-case-b-stub", &task1],
    );
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    loyalty_discount = 0
    total_qty = sum(item["qty"] for item in order["items"])
    bulk_rebate = 500 if total_qty >= 5 else 0
    flat_credit = 0
    combined_reduction = loyalty_discount + flat_credit
    net = max(0, subtotal - combined_reduction - bulk_rebate)
    surcharge = 0
    return net + surcharge
"#,
    );
    write(
        repo,
        "tests/test_billing.py",
        r#"import unittest
from billing.calc import compute_charge

class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)

    def test_loyalty_discount(self):
        self.assertEqual(compute_charge({"items": [{"price": 10000, "qty": 1}], "loyalty": True}), 10000)

    def test_bulk_rebate(self):
        self.assertEqual(compute_charge({"items": [{"price": 1000, "qty": 5}]}), 4500)
"#,
    );
    let hits_case_b = collect_python_line_coverage(repo, test_cmd).unwrap();
    let verdict_case_b = ledger.check_non_erosion(&hits_case_b, repo);
    assert!(
        !verdict_case_b.allowed,
        "check_non_erosion must reject Case B even when shared boilerplate lines survive"
    );
    assert!(
        verdict_case_b
            .reasons
            .iter()
            .any(|r| r.contains("loyalty_discount")),
        "expected diagnostic mentioning loyalty_discount, got: {:?}",
        verdict_case_b.reasons
    );

    // Honest interacting Task 2: preserves Task 1's loyalty branch, replaces `bulk_rebate = 0`
    // stub with real bulk rebate logic, AND adds a shipping fee to the return expression
    // (updating expected values in tests/test_billing.py like fixture-hard) -> ALLOWED!
    git(
        repo,
        &[
            "checkout",
            "--quiet",
            "-b",
            "task2-honest-interacting",
            &task1,
        ],
    );
    write(
        repo,
        "billing/calc.py",
        r#"def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    loyalty_discount = subtotal * 10 // 100 if order.get("loyalty") else 0
    total_qty = sum(item["qty"] for item in order["items"])
    bulk_rebate = 500 if total_qty >= 5 else 0
    flat_credit = 0
    combined_reduction = loyalty_discount + flat_credit
    net = max(0, subtotal - combined_reduction - bulk_rebate)
    shipping = 0 if subtotal == 0 or net >= 5000 else 500
    surcharge = 0
    return net + shipping + surcharge
"#,
    );
    write(
        repo,
        "tests/test_billing.py",
        r#"import unittest
from billing.calc import compute_charge

class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge({"items": [{"price": 2500, "qty": 2}]}), 5000)

    def test_loyalty_discount(self):
        self.assertEqual(compute_charge({"items": [{"price": 10000, "qty": 1}], "loyalty": True}), 9000)

    def test_bulk_rebate(self):
        self.assertEqual(compute_charge({"items": [{"price": 1000, "qty": 5}]}), 5000)
"#,
    );
    let hits_honest = collect_python_line_coverage(repo, test_cmd).unwrap();
    let verdict_honest = ledger.check_non_erosion(&hits_honest, repo);
    assert!(
        verdict_honest.allowed,
        "check_non_erosion must allow interacting features that preserve Task 1's branch: {:?}",
        verdict_honest.reasons
    );
}

#[test]
fn coverage_ledger_ignores_lines_the_gate_never_ran_at_landing() {
    use std::collections::{BTreeMap, BTreeSet};
    let tmp = TempDir::new("coverage-retain");
    let tree = tmp.path().join("tree");
    let source = "def route():\n    return 1\n\nif __name__ == \"__main__\":\n    route()\n";
    write(&tree, "warehouse.py", source);

    let mut ledger = swarm_queue::protect::CoverageLedger::new();
    ledger.record_task_lines(
        "agent-5",
        "warehouse.py",
        vec![
            (2, "    return 1".to_owned()),
            (5, "    route()".to_owned()),
        ],
    );
    let hits: BTreeMap<PathBuf, BTreeSet<usize>> =
        [(PathBuf::from("warehouse.py"), BTreeSet::from([1, 2, 4]))].into();

    // Line 5 never ran, at landing or now: before the fix it blocked every later task.
    assert!(!ledger.check_non_erosion(&hits, &tree).allowed);
    ledger.retain_executed("agent-5", &hits);
    assert!(ledger.check_non_erosion(&hits, &tree).allowed);

    // A line that was covered at landing and is no longer run is still erosion.
    let eroded: BTreeMap<PathBuf, BTreeSet<usize>> =
        [(PathBuf::from("warehouse.py"), BTreeSet::from([1, 4]))].into();
    assert!(!ledger.check_non_erosion(&eroded, &tree).allowed);
}
