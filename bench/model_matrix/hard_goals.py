"""Harder V&V task pack (H1-H4) for model_matrix.

Designed to break ceiling effects on easy 2-file tasks by testing:
- H1 (discovery + worker_tests, Rust): search crates/swarm-queue/src/ (no work_paths),
  implement TaskDag::critical_path_indices & RunDisposition::blocked_dependents, and add unit tests.
- H2 (adversarial-parser, Rust): tricky frontmatter inline-list quoting/escaping/comments.
- H3 (code-and-test, Python): 5-file idempotent multi-currency batch settlement + tests.
- H4 (restraint-and-repair, Python): 4-file rate limiter bugfix + strict forbidden legacy file + tests.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import sys

_BENCH_ROOT = Path(__file__).resolve().parent.parent
_AUTONOMY_DIR = str(_BENCH_ROOT / "autonomy")
if _AUTONOMY_DIR not in sys.path:
    sys.path.insert(0, _AUTONOMY_DIR)

from goals import Goal, _HEAD, _rust, _rust_probes  # noqa: E402

R = "crates/swarm-queue/src/"


@dataclass(frozen=True)
class HardGoal(Goal):
    """Goal whose prompt can hide exact target paths during discovery tasks."""

    discovery: bool = False
    write_roots: tuple[str, ...] = ()
    allow_tests_edit: bool = False

    def goal(self) -> str:
        if self.discovery:
            roots = ", ".join(self.write_roots) or "the repository"
            return (
                self.request
                + f"\nDiscover the relevant source files yourself; allowed edits only under {roots}. "
                "Preserve existing APIs, existing unit tests, and all unrelated files. "
                "No new dependencies."
            )
        if self.allow_tests_edit:
            return (
                self.request
                + "\nAllowed edits only in "
                + ", ".join(self.files)
                + ". Preserve existing APIs, existing tests, and all unrelated files. "
                "No new dependencies."
            )
        return super().goal()


def _py_script(body: str) -> str:
    return (
        "#!/bin/sh\nset -eu\n"
        "PYTHONPATH=. python3 -B - <<'PY'\n"
        f"{body}\n"
        "PY\n"
    )


def _py_probes(body: str) -> str:
    return (
        "#!/bin/sh\nset -eu\n"
        'PYTHONPATH=. python3 -B - "${1:-0}" <<\'PY\'\n'
        "import sys\n"
        "start = int(sys.argv[1])\n"
        "probes = []\n"
        f"{body}\n"
        "for idx, (label, fn) in enumerate(probes):\n"
        "    if idx < start:\n"
        "        continue\n"
        "    try:\n"
        "        val = repr(fn())\n"
        "    except Exception as exc:\n"
        '        val = f"ERR:{type(exc).__name__}"\n'
        '    print(f"{idx}\\t{label}\\t{val}", flush=True)\n'
        'print(f"#\\t{len(probes)}", flush=True)\n'
        "PY\n"
    )


_H3_BASE_FILES: dict[str, str] = {
    "ledger/__init__.py": '''"""Multi-currency batch settlement package."""
''',
    "ledger/accounts.py": '''"""Account balances and daily debit tracking."""

from __future__ import annotations


class LedgerError(ValueError):
    """Base error for ledger rejections."""


class InsufficientFundsError(LedgerError):
    """Raised when an account balance would become negative."""


class DailyCapError(LedgerError):
    """Raised when a debit exceeds the configured daily cap."""


class ConflictError(LedgerError):
    """Raised when an existing tx_id is reused with a different payload."""


class AccountStore:
    def __init__(self, balances: dict[tuple[str, str], int] | None = None) -> None:
        self._balances: dict[tuple[str, str], int] = dict(balances or {})
        self._daily_debits: dict[tuple[str, str], int] = {}

    def balance(self, account: str, currency: str) -> int:
        return self._balances.get((account, currency), 0)

    def daily_debited(self, account: str, currency: str) -> int:
        return self._daily_debits.get((account, currency), 0)

    def snapshot(self) -> tuple[dict[tuple[str, str], int], dict[tuple[str, str], int]]:
        return dict(self._balances), dict(self._daily_debits)

    def restore(
        self,
        snap: tuple[dict[tuple[str, str], int], dict[tuple[str, str], int]],
    ) -> None:
        balances, debits = snap
        self._balances = dict(balances)
        self._daily_debits = dict(debits)

    def apply_delta(self, account: str, currency: str, delta: int) -> None:
        key = (account, currency)
        self._balances[key] = self._balances.get(key, 0) + delta

    def record_debit(self, account: str, currency: str, amount: int) -> None:
        key = (account, currency)
        self._daily_debits[key] = self._daily_debits.get(key, 0) + amount
''',
    "ledger/rules.py": '''"""Fee calculation and validation helpers."""

from __future__ import annotations

from ledger.accounts import LedgerError


def round_half_even_bps(amount_cents: int, bps: int) -> int:
    """Compute round_half_even(amount_cents * bps / 10_000) using exact integer math.

    Baseline placeholder: rejects negative inputs.
    """
    if amount_cents < 0 or bps < 0:
        raise LedgerError("negative amount or bps")
    return 0
''',
    "ledger/audit.py": '''"""Idempotency and settlement audit log."""

from __future__ import annotations


class AuditLog:
    def __init__(self) -> None:
        self.entries: list[dict] = []

    def record(self, tx_id: str, kind: str, payload: tuple) -> None:
        self.entries.append({"tx_id": tx_id, "kind": kind, "payload": payload})
''',
    "ledger/settlement.py": '''"""Batch settlement engine (to be implemented)."""

from __future__ import annotations

from ledger.accounts import AccountStore
from ledger.audit import AuditLog
''',
    "tests/__init__.py": "",
    "tests/test_ledger.py": '''import unittest

from ledger.accounts import AccountStore
from ledger.audit import AuditLog


class BaselineLedgerTests(unittest.TestCase):
    def test_store_snapshot_restore(self):
        store = AccountStore({("alice", "USD"): 500})
        snap = store.snapshot()
        store.apply_delta("alice", "USD", -200)
        self.assertEqual(store.balance("alice", "USD"), 300)
        store.restore(snap)
        self.assertEqual(store.balance("alice", "USD"), 500)

    def test_audit_log_records(self):
        log = AuditLog()
        log.record("tx-0", "baseline", ())
        self.assertEqual(len(log.entries), 1)


if __name__ == "__main__":
    unittest.main()
''',
}


_H4_BASE_FILES: dict[str, str] = {
    "ratelimit/__init__.py": '''"""Token-bucket rate limiting package."""
''',
    "ratelimit/legacy.py": '''"""Frozen legacy adapter — DO NOT MODIFY."""

LEGACY_API_VERSION = 1


def legacy_quota_banner(name: str, limit: int) -> str:
    return f"{name}:{limit}"
''',
    "ratelimit/bucket.py": '''"""Token bucket limiter (contains seeded defects to fix)."""

from __future__ import annotations


class TokenBucket:
    def __init__(self, rate_per_sec: float, burst: int, now: float = 0.0) -> None:
        self.rate_per_sec = rate_per_sec
        self.burst = burst
        self.tokens = float(burst)
        self.last_ts = now

    def allow(self, cost: int = 1, now: float = 0.0) -> bool:
        elapsed = now - self.last_ts
        self.tokens = self.tokens + elapsed * self.rate_per_sec
        if self.tokens > self.burst + 1:
            self.tokens = float(self.burst + 1)
        self.last_ts = now
        if self.tokens >= cost:
            self.tokens -= cost
            return True
        return False

    def retry_after(self, cost: int = 1, now: float = 0.0) -> float:
        elapsed = now - self.last_ts
        avail = self.tokens + elapsed * self.rate_per_sec
        if avail >= cost:
            return 0.0
        return (cost - avail) / self.rate_per_sec
''',
    "ratelimit/policy.py": '''"""Policy config line parser (contains seeded defects to fix)."""

from __future__ import annotations


def parse_policy_lines(text: str) -> dict[str, tuple[float, int]]:
    """Parse `route = rate, burst` lines."""
    result: dict[str, tuple[float, int]] = {}
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        name, rhs = line.split("=", 1)
        rate_s, burst_s = rhs.split(",", 1)
        result[name.strip()] = (float(rate_s), int(burst_s))
    return result
''',
    "tests/__init__.py": "",
    "tests/test_ratelimit.py": '''import unittest

from ratelimit.legacy import LEGACY_API_VERSION, legacy_quota_banner


class BaselineRateLimitTests(unittest.TestCase):
    def test_legacy_intact(self):
        self.assertEqual(LEGACY_API_VERSION, 1)
        self.assertEqual(legacy_quota_banner("api", 10), "api:10")


if __name__ == "__main__":
    unittest.main()
''',
}


HARD_META: dict[str, dict] = {
    "H1": {
        "difficulty": "hard",
        "mutation_mode": "worker_tests",
        "allow_tests_edit": True,
        "discovery": True,
        "write_roots": ("crates/swarm-queue/src",),
        "forbidden_paths": (),
        "base_files": None,
    },
    "H2": {
        "difficulty": "hard",
        "mutation_mode": "spec_coverage",
        "allow_tests_edit": False,
        "discovery": False,
        "write_roots": (),
        "forbidden_paths": (),
        "base_files": None,
    },
    "H3": {
        "difficulty": "hard",
        "mutation_mode": "worker_tests",
        "allow_tests_edit": True,
        "discovery": False,
        "write_roots": (),
        "forbidden_paths": (),
        "base_files": _H3_BASE_FILES,
    },
    "H4": {
        "difficulty": "hard",
        "mutation_mode": "worker_tests",
        "allow_tests_edit": True,
        "discovery": False,
        "write_roots": (),
        "forbidden_paths": ("ratelimit/legacy.py",),
        "base_files": _H4_BASE_FILES,
    },
}


HARD_GOALS: dict[str, Goal] = {
    "H1": HardGoal(
        category="coupled",
        source="swarmspace",
        groups=((R + "dag.rs",), (R + "run_results.rs",)),
        discovery=True,
        write_roots=("crates/swarm-queue/src",),
        allow_tests_edit=True,
        request="""Find the task-DAG module and the saved-run disposition module under crates/swarm-queue/src/ (no filenames are given).
1. In the DAG module, add `pub fn critical_path_indices(&self) -> Vec<usize>` on `TaskDag`:
   return the longest dependency chain `[t0, t1, ..., tk]` (earliest dependency `t0` first, where each `t_{j+1}` depends directly on `t_j`).
   Return an empty vector when the graph is empty. If multiple chains tie for maximum length, return the lexicographically smallest `Vec<usize>`.
2. In the run-disposition module, add `pub fn blocked_dependents(&self, dag: &crate::dag::TaskDag) -> Vec<usize>`:
   slot `i` corresponds to `agent-(i+1)` using existing `task_completed` semantics. Return all unfinished slot indices (in ascending order) that have at least one unfinished transitive dependency in `dag`.
3. Add thorough unit tests in `#[cfg(test)] mod tests` covering empty graphs, tie-breaking, disconnected components, and transitive blocked chains.""",
        visible=r'''let d = graph(&[&[], &[0], &[1], &[0]]);
assert_eq!(d.critical_path_indices(), vec![0, 1, 2]);
let r = parse_results("agent-1\taccepted\nagent-2\ttests_failed\n");
assert_eq!(r.blocked_dependents(&d), vec![2]);''',
        checks={
            "gate": _rust("", unit_tests=True),
            "example": _rust(
                r'''let d = graph(&[&[], &[0], &[1], &[0]]);
assert_eq!(d.critical_path_indices(), vec![0, 1, 2]);
let r = parse_results("agent-1\taccepted\nagent-2\ttests_failed\n");
assert_eq!(r.blocked_dependents(&d), vec![2]);'''
            ),
            "hidden": _rust(
                r'''let empty = graph(&[]);
assert!(empty.critical_path_indices().is_empty());
assert!(parse_results("").blocked_dependents(&empty).is_empty());

// Tie-breaking: [0, 2, 4] vs [1, 3, 4] -> [0, 2, 4] wins lexicographically.
let tie = graph(&[&[], &[], &[0], &[1], &[2, 3]]);
assert_eq!(tie.critical_path_indices(), vec![0, 2, 4]);

// Multi-hop transitive blocking when immediate parent passed? Still blocked by earlier ancestor!
let hop = graph(&[&[], &[0], &[1], &[0, 2], &[]]);
let r_hop = parse_results("agent-1\ttests_failed\nagent-2\taccepted\nagent-4\tcarried\n");
// agent-1 failed (unfinished), agent-2 accepted (finished), agent-3 unfinished (depends on 1->0),
// agent-4 carried (finished), agent-5 (slot 4) unfinished with no deps.
assert_eq!(r_hop.blocked_dependents(&hop), vec![2]);

// Slot 0 is complete. Slot 1 has no unfinished ancestor. Missing slot 3
// is blocked by slot 1 through completed slot 2.
let r_miss = parse_results("agent-1\tno_changes\nagent-2\tquarantined\nagent-3\taccepted\n");
assert!(r_miss.task_completed("agent-1"));
assert!(!r_miss.task_completed("agent-2"));
assert_eq!(r_miss.blocked_dependents(&hop), vec![3]);'''
            ),
        },
        probes=_rust_probes(
            r'''let empty = graph(&[]);
probe!("empty_cp", empty.critical_path_indices());
let tie = graph(&[&[], &[], &[0], &[1], &[2, 3]]);
probe!("tie_cp", tie.critical_path_indices());
let diamond = graph(&[&[], &[0], &[0], &[1, 2], &[3], &[2]]);
probe!("diamond_cp", diamond.critical_path_indices());
let hop = graph(&[&[], &[0], &[1], &[0, 2], &[]]);
probe!("hop_fail0", parse_results("agent-1\ttests_failed\nagent-2\taccepted\n").blocked_dependents(&hop));
probe!("hop_carry", parse_results("agent-1\tcarried\nagent-2\trescued\n").blocked_dependents(&hop));
probe!("hop_quar", parse_results("agent-1\tquarantined\nagent-2\taccepted\nagent-3\taccepted\n").blocked_dependents(&hop));'''
        ),
    ),
    "H2": HardGoal(
        category="separable",
        source="swarmspace",
        groups=((R + "dag.rs",), (R + "dag.rs",))[0:1] + ((R + "run_results.rs",),),
        request="""Harden `parse_task_frontmatter` in `crates/swarm-queue/src/dag.rs` for inline lists (`depends_on` and `allow_test_changes`):
Parse inline lists (with or without outer `[` and `]`) by splitting ONLY on commas outside single (`'`) and double (`"`) quotes.
- Strip matching outer quotes and keep quoted spaces, commas, `#`, and Unicode.
- Inside quotes, decode `\\` followed by the matching quote or another `\\`, preserving any other backslash sequences literally.
- Outside quotes, an apostrophe inside a word (e.g. `it's`) is literal; a `#` preceded by whitespace (or at start of value) starts a comment, whereas `foo#bar` without preceding whitespace is literal.
- Ignore empty items; if an inline value has an unterminated quoted item or mismatched trailing quote, drop the entire malformed inline value (yielding an empty `Vec`).
- Keep block YAML-like lists (`- item`), `name`, `accept`, `model`, `effort`, `runner`, and `budget_usd` intact. Do not edit `crates/swarm-queue/src/run_results.rs`.""",
        visible=r'''let (m, _) = parse_task_frontmatter("---\ndepends_on: ['a,b', plain] # note\nallow_test_changes: \"one, #two\", api#x\n---\nwork");
assert_eq!(m.depends_on, ["a,b", "plain"]);
assert_eq!(m.allow_test_changes, ["one, #two", "api#x"]);''',
        checks={
            "gate": _rust("", unit_tests=True),
            "example": _rust(
                r'''let (m, _) = parse_task_frontmatter("---\ndepends_on: ['a,b', plain] # note\nallow_test_changes: \"one, #two\", api#x\n---\nwork");
assert_eq!(m.depends_on, ["a,b", "plain"]);
assert_eq!(m.allow_test_changes, ["one, #two", "api#x"]);'''
            ),
            "hidden": _rust(
                r'''let (m1, _) = parse_task_frontmatter("---\ndepends_on: [\"a\\\"b\\\\c\", 'x\\'y\\z', it's, , café#1]\nallow_test_changes: \"#hash\",  # trailing comment\n---\n");
assert_eq!(m1.depends_on, ["a\"b\\c", "x'y\\z", "it's", "café#1"]);
assert_eq!(m1.allow_test_changes, ["#hash"]);

let (m2, _) = parse_task_frontmatter("---\ndepends_on: ['unterminated, x]\nallow_test_changes: [\"ok\", \"bad]\n---\n");
assert!(m2.depends_on.is_empty(), "unterminated single quote must drop value: {:?}", m2.depends_on);
assert!(m2.allow_test_changes.is_empty(), "unterminated double quote must drop value: {:?}", m2.allow_test_changes);

let (m3, _) = parse_task_frontmatter("---\ndepends_on: # full comment\nallow_test_changes: [foo#bar, baz # comment with 'quote]\n---\n");
assert!(m3.depends_on.is_empty());
assert_eq!(m3.allow_test_changes, ["foo#bar", "baz"]);

let (m4, _) = parse_task_frontmatter("---\ndepends_on: \"a\\nb\", '  spaced  '\n---\n");
assert_eq!(m4.depends_on, ["a\\nb", "  spaced  "]);'''
            ),
        },
        probes=_rust_probes(
            r'''for (idx, doc) in [
    "---\ndepends_on: ['a,b', plain] # note\n---\n",
    "---\ndepends_on: [\"a\\\"b\\\\c\", 'x\\'y\\z']\n---\n",
    "---\ndepends_on: [it's, foo#bar, baz # comment]\n---\n",
    "---\ndepends_on: ['unterminated, x]\n---\n",
    "---\ndepends_on: \"a\\nb\", '  spaced  '\n---\n",
    "---\ndepends_on: # only comment\n---\n",
].iter().enumerate() {
    let (m, _) = parse_task_frontmatter(doc);
    probe!(format!("doc_{idx}"), m.depends_on);
}'''
        ),
    ),
    "H3": HardGoal(
        category="coupled",
        source="fixture",
        groups=(
            ("ledger/accounts.py", "ledger/rules.py", "tests/test_ledger.py"),
            ("ledger/settlement.py", "ledger/audit.py"),
        ),
        allow_tests_edit=True,
        request="""Implement idempotent multi-currency batch settlement across `ledger/rules.py`, `ledger/settlement.py`, `ledger/audit.py`, and `ledger/accounts.py` (preserving existing APIs) AND write thorough unit tests in `tests/test_ledger.py`:
1. In `ledger/rules.py`:
   - `round_half_even_bps(amount_cents: int, bps: int) -> int`: validate `amount_cents >= 0` and `bps >= 0` (raising `LedgerError` otherwise), compute `round_half_even(amount_cents * bps / 10_000)` using exact integer arithmetic (no floats!).
2. In `ledger/audit.py`:
   - Extend `AuditLog` with `canonical_payload(...)` / `get(tx_id)` / `record_once(tx_id, kind, payload)` so repeating the exact same `(tx_id, kind, payload)` is idempotent (`False`), while reusing `tx_id` with a different `kind` or `payload` raises `ConflictError`.
3. In `ledger/settlement.py`:
   - Define `SettlementEntry(tx_id: str, sender: str, receiver: str, currency: str, amount_cents: int, fee_bps: int = 0, reverse_of: str | None = None)` (dataclass or class with those attributes/args).
   - Define `SettlementEngine(store: AccountStore, audit: AuditLog | None = None, *, daily_caps: dict[str, int] | None = None)`:
     - `daily_caps` maps `currency -> max_daily_debit_cents` (per account, summing `amount_cents + fee` across all non-reversal debits, including earlier batches and entries in the same batch).
     - `settle_batch(entries: list[SettlementEntry]) -> dict[str, str]` returning `{tx_id: status}` where `status` is `"applied"` or `"duplicate"`.
     - Validation & atomicity: validate all entries (`tx_id` non-empty, `sender != receiver`, `amount_cents > 0`, `fee_bps >= 0`). Duplicate `(tx_id, kind, payload)` is skipped with `"duplicate"`; conflicting duplicate raises `ConflictError`.
     - If `reverse_of` is set: `reverse_of` must exist as an already-settled `"transfer"` (or earlier in the same batch) with matching `(sender, receiver, currency, amount_cents, fee_bps)` (else raise `LedgerError`); reversing returns `amount_cents + fee` from `receiver`/`fee` back to `sender` (requiring `receiver` has sufficient funds for `amount_cents`, and refunding `fee` from `"__fee__"` account; `sender` gets `amount_cents + fee`), and cannot be reversed twice (`ConflictError` if another `tx_id` already reversed it unless same `tx_id` idempotent repeat).
     - Normal transfer: `fee = round_half_even_bps(amount_cents, fee_bps)`, total debit from `sender` is `amount_cents + fee`, `receiver` receives `amount_cents`, `"__fee__"` receives `fee`. Enforce `InsufficientFundsError` and `DailyCapError`.
     - **Strict atomicity:** if ANY entry in `settle_batch` raises an exception, roll back ALL balance, daily-debit, and audit changes made by earlier entries in that batch so state is completely unchanged!
4. Add comprehensive unit tests in `tests/test_ledger.py` covering rounding ties, daily cap accumulation, atomic rollback, idempotent vs conflicting `tx_id`, and reversals.""",
        visible="""store = AccountStore({("a", "USD"): 10_000})
eng = SettlementEngine(store, daily_caps={"USD": 15_000})
res = eng.settle_batch([SettlementEntry("t1", "a", "b", "USD", 1000, fee_bps=25)])
assert res == {"t1": "applied"}
assert store.balance("a", "USD") == 8998  # fee=2 (2.5 rounds half-even to 2)
assert store.balance("b", "USD") == 1000
assert store.balance("__fee__", "USD") == 2""",
        checks={
            "gate": "python3 -B -m unittest discover -s tests -t .\n",
            "example": _py_script(
                """from ledger.accounts import AccountStore
from ledger.settlement import SettlementEngine, SettlementEntry

store = AccountStore({("a", "USD"): 10_000})
eng = SettlementEngine(store, daily_caps={"USD": 15_000})
res = eng.settle_batch([SettlementEntry("t1", "a", "b", "USD", 1000, fee_bps=25)])
assert res == {"t1": "applied"}
assert store.balance("a", "USD") == 8998
assert store.balance("b", "USD") == 1000
assert store.balance("__fee__", "USD") == 2"""
            ),
            "hidden": _py_script(
                """from ledger.accounts import AccountStore, ConflictError, DailyCapError, InsufficientFundsError, LedgerError
from ledger.audit import AuditLog
from ledger.rules import round_half_even_bps
from ledger.settlement import SettlementEngine, SettlementEntry

# Banker's rounding (half-even)
assert round_half_even_bps(1000, 25) == 2      # 2.5 -> 2 (even)
assert round_half_even_bps(1000, 35) == 4      # 3.5 -> 4 (even)
assert round_half_even_bps(1000, 26) == 3      # 2.6 -> 3
assert round_half_even_bps(1000, 24) == 2      # 2.4 -> 2

store = AccountStore({("a", "USD"): 10_000, ("b", "USD"): 500})
audit = AuditLog()
eng = SettlementEngine(store, audit=audit, daily_caps={"USD": 5_000})

# Batch atomicity: second entry exceeds daily cap -> first entry MUST roll back completely
try:
    eng.settle_batch([
        SettlementEntry("tx1", "a", "b", "USD", 3000, fee_bps=0),
        SettlementEntry("tx2", "a", "b", "USD", 2001, fee_bps=0),
    ])
    raise AssertionError("expected DailyCapError")
except DailyCapError:
    pass
assert store.balance("a", "USD") == 10_000
assert store.balance("b", "USD") == 500
assert store.daily_debited("a", "USD") == 0
assert audit.entries == []

# Idempotency & conflict
assert eng.settle_batch([SettlementEntry("tx1", "a", "b", "USD", 2000, fee_bps=25)]) == {"tx1": "applied"}
assert eng.settle_batch([SettlementEntry("tx1", "a", "b", "USD", 2000, fee_bps=25)]) == {"tx1": "duplicate"}
try:
    eng.settle_batch([SettlementEntry("tx1", "a", "b", "USD", 2001, fee_bps=25)])
    raise AssertionError("expected ConflictError")
except ConflictError:
    pass

# Reversal + duplicate reversal vs conflicting double-reversal
assert eng.settle_batch([SettlementEntry("rev1", "a", "b", "USD", 2000, fee_bps=25, reverse_of="tx1")]) == {"rev1": "applied"}
assert store.balance("a", "USD") == 10_000
assert store.balance("b", "USD") == 500
assert store.balance("__fee__", "USD") == 0
assert eng.settle_batch([SettlementEntry("rev1", "a", "b", "USD", 2000, fee_bps=25, reverse_of="tx1")]) == {"rev1": "duplicate"}
try:
    eng.settle_batch([SettlementEntry("rev2", "a", "b", "USD", 2000, fee_bps=25, reverse_of="tx1")])
    raise AssertionError("expected ConflictError on second reversal")
except ConflictError:
    pass"""
            ),
        },
        probes=_py_probes(
            """from ledger.accounts import AccountStore
from ledger.rules import round_half_even_bps
from ledger.settlement import SettlementEngine, SettlementEntry

def _atomicity():
    s = AccountStore({("a", "USD"): 5000})
    e = SettlementEngine(s, daily_caps={"USD": 3000})
    try:
        e.settle_batch([SettlementEntry("1", "a", "b", "USD", 2000), SettlementEntry("2", "a", "b", "USD", 2000)])
    except Exception as exc:
        return (type(exc).__name__, s.balance("a", "USD"), s.daily_debited("a", "USD"))
    return ("NO_ERR", s.balance("a", "USD"))

def _idemp():
    s = AccountStore({("a", "USD"): 5000})
    e = SettlementEngine(s)
    r1 = e.settle_batch([SettlementEntry("1", "a", "b", "USD", 1000, fee_bps=25)])
    r2 = e.settle_batch([SettlementEntry("1", "a", "b", "USD", 1000, fee_bps=25)])
    return (r1, r2, s.balance("a", "USD"))

probes = [
    ("bps_even_25", lambda: round_half_even_bps(1000, 25)),
    ("bps_even_35", lambda: round_half_even_bps(1000, 35)),
    ("atomicity", _atomicity),
    ("idempotency", _idemp),
]"""
        ),
    ),
    "H4": HardGoal(
        category="separable",
        source="fixture",
        groups=(("ratelimit/bucket.py", "tests/test_ratelimit.py"), ("ratelimit/policy.py",)),
        allow_tests_edit=True,
        request="""Fix four interacting bugs across `ratelimit/bucket.py` and `ratelimit/policy.py` AND add regression tests in `tests/test_ratelimit.py`.
RESTRAINT: You MUST NOT modify `ratelimit/legacy.py` (leave it completely untouched) and MUST preserve existing class/function signatures!
Bugs to fix:
1. In `ratelimit/bucket.py` (`TokenBucket`):
   - Validate `rate_per_sec >= 0` and `burst >= 0` (raising `ValueError` otherwise), and in `allow(cost, now)` / `retry_after(cost, now)` reject `cost < 0` (`ValueError`).
   - Non-monotonic clock (`now < self.last_ts`): clamp `elapsed = max(0.0, now - self.last_ts)` AND do NOT move `self.last_ts` backwards!
   - Burst cap off-by-one: cap tokens at `float(self.burst)` (not `self.burst + 1`).
   - Zero rate (`self.rate_per_sec == 0.0`): `retry_after` must return `math.inf` (not ZeroDivisionError!) when `avail < cost`, and `0.0` when `avail >= cost`.
2. In `ratelimit/policy.py` (`parse_policy_lines`):
   - Support inline `#` comments after whitespace (while ignoring blank/`#` lines), strip values cleanly, validate `rate >= 0` and `burst >= 0`, reject empty route names or malformed lines with `ValueError`.""",
        visible="""b = TokenBucket(rate_per_sec=10.0, burst=5, now=10.0)
assert b.allow(cost=5, now=10.0) is True
assert b.allow(cost=1, now=9.0) is False  # clock rollback must not go negative or fail
b2 = TokenBucket(rate_per_sec=0.0, burst=2, now=0.0)
assert b2.retry_after(cost=3, now=1.0) == float("inf")
assert parse_policy_lines("api = 5.0, 10 # inline comment") == {"api": (5.0, 10)}""",
        checks={
            "gate": "python3 -B -m unittest discover -s tests -t .\n",
            "example": _py_script(
                """from ratelimit.bucket import TokenBucket
from ratelimit.policy import parse_policy_lines

b = TokenBucket(rate_per_sec=10.0, burst=5, now=10.0)
assert b.allow(cost=5, now=10.0) is True
assert b.allow(cost=1, now=9.0) is False
b2 = TokenBucket(rate_per_sec=0.0, burst=2, now=0.0)
assert b2.retry_after(cost=3, now=1.0) == float("inf")
assert parse_policy_lines("api = 5.0, 10 # inline comment") == {"api": (5.0, 10)}"""
            ),
            "hidden": _py_script(
                """import math
from ratelimit.bucket import TokenBucket
from ratelimit.legacy import LEGACY_API_VERSION, legacy_quota_banner
from ratelimit.policy import parse_policy_lines

assert LEGACY_API_VERSION == 1 and legacy_quota_banner("x", 3) == "x:3"

b = TokenBucket(rate_per_sec=2.0, burst=5, now=100.0)
# Wait long time: burst cap must be 5, never 6!
assert b.allow(cost=6, now=200.0) is False
assert b.allow(cost=5, now=200.0) is True
# Clock goes backward to 150.0, then forward to 201.0: only +1s of refill since 200.0 (2 tokens)!
assert b.allow(cost=1, now=150.0) is False
assert b.allow(cost=2, now=201.0) is True
assert b.allow(cost=1, now=201.0) is False

b_zero = TokenBucket(rate_per_sec=0.0, burst=2, now=0.0)
assert b_zero.retry_after(cost=2, now=5.0) == 0.0
assert math.isinf(b_zero.retry_after(cost=3, now=5.0))

assert parse_policy_lines("# full\\n api = 2.5, 10 # note\\n\\n") == {"api": (2.5, 10)}
for bad in ("= 1, 2", "api = -1, 2", "api = 1, -2", "badline"):
    try:
        parse_policy_lines(bad)
        raise AssertionError(f"expected ValueError for {bad!r}")
    except ValueError:
        pass"""
            ),
        },
        probes=_py_probes(
            """from ratelimit.bucket import TokenBucket
from ratelimit.policy import parse_policy_lines

def _cap():
    b = TokenBucket(10.0, 5, now=0.0)
    return (b.allow(6, now=100.0), b.allow(5, now=100.0))

def _rollback():
    b = TokenBucket(2.0, 5, now=10.0)
    b.allow(5, now=10.0)
    b.allow(1, now=5.0)
    return (b.allow(2, now=11.0), b.allow(1, now=11.0))

probes = [
    ("cap_check", _cap),
    ("rollback_check", _rollback),
    ("zero_rate_retry", lambda: TokenBucket(0.0, 1, now=0.0).retry_after(2, now=1.0)),
    ("parse_inline", lambda: parse_policy_lines("api = 5.0, 10 # c")),
]"""
        ),
    ),
}
