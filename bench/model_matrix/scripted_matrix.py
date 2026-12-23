"""Deterministic offline scripted worker for the model x effort matrix benchmark.

Follows the bench/autonomy/worker.py CLI contract:

    scripted_matrix.py <trial-root>

Reads `<trial-root>/config.json` and prompt on stdin, performs deterministic
dry-run edits (or applies rehearsal patches when `references` is set), and
records synthetic Codex-shaped token usage plus model/effort/selection_reason in
`<trial-root>/calls/<id>/meter.json`.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
BENCH_ROOT = HERE.parent
for _path in (BENCH_ROOT / "autonomy", HERE):
    _s = str(_path)
    if _s in sys.path:
        sys.path.remove(_s)
    sys.path.insert(0, _s)

from meter import measure


# Base token profiles strictly ordered by effort: low < medium < high < xhigh < max.
_EFFORT_TOKENS: dict[str, tuple[int, int, int, int]] = {
    # (input_tokens, cached_input_tokens, output_tokens, reasoning_output_tokens)
    "low": (900, 200, 70, 20),
    "medium": (1200, 300, 120, 40),
    "high": (1600, 400, 260, 120),
    "xhigh": (2100, 500, 480, 280),
    "max": (2600, 600, 640, 380),
}

_MODEL_OFFSETS: dict[str, tuple[int, int]] = {
    # (extra_input_tokens, extra_output_tokens)
    "gpt-6-luna": (0, 0),
    "gpt-6.2-sol": (100, 20),
    "gpt-6.1-tera": (180, 30),
    "gpt-6.1-terra": (180, 30),
}


def synthetic_turn(model: str, effort: str, *, role: str = "worker") -> list[dict]:
    """Build synthetic Codex-shaped JSON turn events ordered by effort."""
    base_in, base_cached, base_out, base_reason = _EFFORT_TOKENS.get(
        effort, _EFFORT_TOKENS["medium"]
    )
    extra_in, extra_out = _MODEL_OFFSETS.get(model, (60, 10))
    inp = base_in + extra_in
    out = base_out + extra_out
    cached = min(base_cached, inp)
    reasoning = min(base_reason, out)
    if role == "planner":
        out = max(40, out // 2)
        reasoning = min(reasoning, out)
    return [
        {"type": "turn.started"},
        {
            "type": "turn.completed",
            "usage": {
                "input_tokens": inp,
                "cached_input_tokens": cached,
                "output_tokens": out,
                "reasoning_output_tokens": reasoning,
            },
        },
    ]


# ---------------------------------------------------------------------------
# Dry-run M1 / M2 solution templates
# ---------------------------------------------------------------------------

_M1_CLAMP_STUMBLE = '''"""Numeric clamping and scaling helpers."""


def clamp_unit(value: float) -> float:
    if value < 0.0:
        return 0.0
    if value > 1.0:
        return 1.0
    return float(value)


def clamp_scale(value: float, lo: float, hi: float, scale: float = 1.0) -> float:
    return 0.0
'''

_M1_CLAMP_BUGGY = '''"""Numeric clamping and scaling helpers."""


def clamp_unit(value: float) -> float:
    if value < 0.0:
        return 0.0
    if value > 1.0:
        return 1.0
    return float(value)


def clamp_scale(value: float, lo: float, hi: float, scale: float = 1.0) -> float:
    if lo > hi:
        raise ValueError("lo must not exceed hi")
    if value < lo:
        clamped = lo
    elif value > hi:
        clamped = hi
    else:
        clamped = value
    if scale == 0.0:
        return 0.0
    return float(clamped * scale)
'''

_M1_BADGE_BUGGY = '''"""Status badge formatting helpers."""


def normalize_label(label: str) -> str:
    return label.strip().upper()


def format_badge(label: str, score: int) -> str:
    clean = label.strip()
    if not clean:
        raise ValueError("label must not be blank")
    if score < 0 or score > 100:
        raise ValueError("score out of range")
    if score > 90:
        tier = "GOLD"
    elif score > 70:
        tier = "SILVER"
    else:
        tier = "BRONZE"
    return f"[{tier}] {clean} ({score})"
'''

_M1_TESTS_BUGGY = '''import unittest

import clamp_scale
import format_badge


class BaselineTests(unittest.TestCase):
    def test_baseline(self):
        self.assertEqual(clamp_scale.clamp_unit(-1.0), 0.0)
        self.assertEqual(clamp_scale.clamp_unit(2.0), 1.0)
        self.assertEqual(format_badge.normalize_label(" ok "), "OK")

    def test_clamp_scale_basic(self):
        self.assertEqual(clamp_scale.clamp_scale(5, 0, 10, 2.0), 10.0)
        self.assertEqual(clamp_scale.clamp_scale(15, 0, 10, 1.0), 10.0)

    def test_format_badge_basic(self):
        if not hasattr(format_badge, "format_badge"):
            return
        self.assertEqual(format_badge.format_badge(" build ", 95), "[GOLD] build (95)")
        self.assertEqual(format_badge.format_badge("lint", 75), "[SILVER] lint (75)")
        self.assertEqual(format_badge.format_badge("docs", 40), "[BRONZE] docs (40)")


if __name__ == "__main__":
    unittest.main()
'''

_M1_CLAMP_GOOD = '''"""Numeric clamping and scaling helpers."""

import math


def clamp_unit(value: float) -> float:
    if value < 0.0:
        return 0.0
    if value > 1.0:
        return 1.0
    return float(value)


def clamp_scale(value: float, lo: float, hi: float, scale: float = 1.0) -> float:
    for item in (value, lo, hi, scale):
        if not math.isfinite(item):
            raise ValueError("arguments must be finite")
    if lo > hi:
        raise ValueError("lo must not exceed hi")
    clamped = max(lo, min(hi, float(value)))
    result = float(clamped * scale)
    if result == 0.0:
        return 0.0
    return result
'''

_M1_BADGE_GOOD = '''"""Status badge formatting helpers."""


def normalize_label(label: str) -> str:
    return label.strip().upper()


def format_badge(label: str, score: int) -> str:
    clean = label.strip()
    if not clean:
        raise ValueError("label must not be blank")
    if isinstance(score, bool) or not isinstance(score, int):
        raise ValueError("score must be an int")
    if score < 0 or score > 100:
        raise ValueError("score out of range")
    if score >= 90:
        tier = "GOLD"
    elif score >= 70:
        tier = "SILVER"
    else:
        tier = "BRONZE"
    return f"[{tier}] {clean} ({score})"
'''

_M1_TESTS_GOOD = '''import math
import unittest

import clamp_scale
import format_badge


class BaselineTests(unittest.TestCase):
    def test_baseline(self):
        self.assertEqual(clamp_scale.clamp_unit(-1.0), 0.0)
        self.assertEqual(clamp_scale.clamp_unit(2.0), 1.0)
        self.assertEqual(format_badge.normalize_label(" ok "), "OK")

    def test_clamp_scale_full(self):
        self.assertEqual(clamp_scale.clamp_scale(5, 0, 10, 2.0), 10.0)
        self.assertEqual(clamp_scale.clamp_scale(-5, -10, -2, 2.0), -10.0)
        self.assertEqual(clamp_scale.clamp_scale(-10, -10, -2, 1.0), -10.0)
        self.assertEqual(clamp_scale.clamp_scale(15, 0, 10, 1.0), 10.0)
        self.assertEqual(clamp_scale.clamp_scale(10, 0, 10, 0.5), 5.0)
        self.assertEqual(clamp_scale.clamp_scale(5, 5, 5, 3.0), 15.0)
        self.assertEqual(clamp_scale.clamp_scale(-5, 0, 10, 0.0), 0.0)
        with self.assertRaises(ValueError):
            clamp_scale.clamp_scale(0, 10, 5)
        with self.assertRaises(ValueError):
            clamp_scale.clamp_scale(float("nan"), 0, 10)
        with self.assertRaises(ValueError):
            clamp_scale.clamp_scale(1, 0, float("inf"))

    def test_format_badge_full(self):
        if not hasattr(format_badge, "format_badge"):
            return
        self.assertEqual(format_badge.format_badge(" build ", 95), "[GOLD] build (95)")
        self.assertEqual(format_badge.format_badge("x", 90), "[GOLD] x (90)")
        self.assertEqual(format_badge.format_badge("x", 89), "[SILVER] x (89)")
        self.assertEqual(format_badge.format_badge("x", 70), "[SILVER] x (70)")
        self.assertEqual(format_badge.format_badge("x", 69), "[BRONZE] x (69)")
        self.assertEqual(format_badge.format_badge("x", 0), "[BRONZE] x (0)")
        self.assertEqual(format_badge.format_badge("x", 100), "[GOLD] x (100)")
        for bad in (-1, 101, True):
            with self.assertRaises(ValueError):
                format_badge.format_badge("x", bad)
        with self.assertRaises(ValueError):
            format_badge.format_badge("   ", 50)


if __name__ == "__main__":
    unittest.main()
'''

_M2_PRICING_STUMBLE = '''"""Order pricing helpers."""


def raw_subtotal(items: list[tuple[int, int]]) -> int:
    return sum(qty * price for qty, price in items)


def discounted_total(
    items: list[tuple[int, int]],
    rate_pct: int,
    *,
    cap_cents: int | None = None,
) -> int:
    return -1
'''

_M2_PRICING_GOOD = '''"""Order pricing helpers."""


def raw_subtotal(items: list[tuple[int, int]]) -> int:
    return sum(qty * price for qty, price in items)


def discounted_total(
    items: list[tuple[int, int]],
    rate_pct: int,
    *,
    cap_cents: int | None = None,
) -> int:
    if rate_pct < 0 or rate_pct > 100:
        raise ValueError("rate_pct out of range")
    if cap_cents is not None and cap_cents < 0:
        raise ValueError("cap_cents must be non-negative")
    subtotal = 0
    for qty, unit_cents in items:
        if qty < 0 or unit_cents < 0:
            raise ValueError("item values must be non-negative")
        subtotal += qty * unit_cents
    discount = (subtotal * rate_pct) // 100
    if cap_cents is not None:
        discount = min(discount, cap_cents)
    return subtotal - discount
'''

_M2_INVOICE_GOOD = '''"""Invoice rendering helpers."""

import pricing


def format_cents(cents: int) -> str:
    sign = "-" if cents < 0 else ""
    whole, rem = divmod(abs(cents), 100)
    return f"{sign}${whole}.{rem:02d}"


def baseline_summary(items: list[tuple[int, int]]) -> str:
    return f"Subtotal: {format_cents(pricing.raw_subtotal(items))}"


def render_invoice(
    customer: str,
    items: list[tuple[int, int]],
    rate_pct: int,
    *,
    cap_cents: int | None = None,
) -> str:
    clean = customer.strip()
    if not clean:
        raise ValueError("customer must not be blank")
    total = pricing.discounted_total(items, rate_pct, cap_cents=cap_cents)
    count = sum(qty for qty, _ in items)
    return f"Customer: {clean}\\nItems: {count}\\nTotal: {format_cents(total)}"
'''

_M2_TESTS_GOOD = '''import unittest

import invoice
import pricing


class BaselineTests(unittest.TestCase):
    def test_baseline(self):
        self.assertEqual(pricing.raw_subtotal([(2, 500)]), 1000)
        self.assertEqual(invoice.baseline_summary([(2, 500)]), "Subtotal: $10.00")

    def test_discounted_total(self):
        self.assertEqual(pricing.discounted_total([(2, 1000)], 10), 1800)
        self.assertEqual(pricing.discounted_total([(2, 1000)], 20, cap_cents=150), 1850)
        self.assertEqual(pricing.discounted_total([(2, 1000)], 20, cap_cents=400), 1600)
        self.assertEqual(pricing.discounted_total([(2, 1000)], 0), 2000)
        self.assertEqual(pricing.discounted_total([(2, 1000)], 100), 0)
        self.assertEqual(pricing.discounted_total([(0, 100), (2, 0)], 10), 0)
        self.assertEqual(pricing.discounted_total([], 50, cap_cents=0), 0)
        for args in (
            ([(2, 1000)], -1, None),
            ([(2, 1000)], 101, None),
            ([(2, 1000)], 10, -1),
            ([(-1, 100)], 10, None),
            ([(1, -100)], 10, None),
        ):
            with self.assertRaises(ValueError):
                pricing.discounted_total(args[0], args[1], cap_cents=args[2])

    def test_render_invoice(self):
        if not hasattr(invoice, "render_invoice"):
            return
        self.assertEqual(
            invoice.render_invoice(" Ada ", [(2, 1000)], 10),
            "Customer: Ada\\nItems: 2\\nTotal: $18.00",
        )
        self.assertEqual(
            invoice.render_invoice("Bob", [(1, 500)], 20, cap_cents=50),
            "Customer: Bob\\nItems: 1\\nTotal: $4.50",
        )
        with self.assertRaises(ValueError):
            invoice.render_invoice("  ", [(1, 500)], 0)


if __name__ == "__main__":
    unittest.main()
'''


def save(path: Path, value: object) -> None:
    temp = path.with_suffix(".tmp")
    temp.write_text(json.dumps(value, indent=2) + "\n")
    temp.replace(path)


def records(root: Path) -> list[dict]:
    return [json.loads(p.read_text()) for p in sorted((root / "calls").glob("*/meter.json"))]


def resolve_role(arm: str, message: str, previous: list[dict]) -> str:
    if arm == "solo":
        return "solo" if not previous else "correction"
    if "You are the planner for a swarm" in message[:300]:
        return "planner"
    if "Correct the failed combined result" in message:
        return "repair"
    return "worker"


_H3_RULES_GOOD = '''"""Fee calculation and validation helpers."""

from __future__ import annotations

from ledger.accounts import LedgerError


def round_half_even_bps(amount_cents: int, bps: int) -> int:
    if amount_cents < 0 or bps < 0:
        raise LedgerError("negative amount or bps")
    num = amount_cents * bps
    q, r = divmod(num, 10_000)
    if r > 5_000 or (r == 5_000 and (q & 1) == 1):
        return q + 1
    return q
'''

_H3_AUDIT_GOOD = '''"""Idempotency and settlement audit log."""

from __future__ import annotations

from ledger.accounts import ConflictError


class AuditLog:
    def __init__(self) -> None:
        self.entries: list[dict] = []
        self._by_id: dict[str, tuple[str, tuple]] = {}

    def record(self, tx_id: str, kind: str, payload: tuple) -> None:
        self.entries.append({"tx_id": tx_id, "kind": kind, "payload": payload})

    def get(self, tx_id: str) -> tuple[str, tuple] | None:
        return self._by_id.get(tx_id)

    def record_once(self, tx_id: str, kind: str, payload: tuple) -> bool:
        existing = self._by_id.get(tx_id)
        if existing is not None:
            if existing != (kind, payload):
                raise ConflictError(f"conflicting payload for tx_id={tx_id!r}")
            return False
        self._by_id[tx_id] = (kind, payload)
        self.entries.append({"tx_id": tx_id, "kind": kind, "payload": payload})
        return True

    def snapshot(self) -> tuple[list[dict], dict[str, tuple[str, tuple]]]:
        return list(self.entries), dict(self._by_id)

    def restore(self, snap: tuple[list[dict], dict[str, tuple[str, tuple]]]) -> None:
        entries, by_id = snap
        self.entries = list(entries)
        self._by_id = dict(by_id)
'''

_H3_SETTLEMENT_BUGGY = '''"""Batch settlement engine (buggy: non-atomic on batch error)."""

from __future__ import annotations

from dataclasses import dataclass

from ledger.accounts import AccountStore, DailyCapError, InsufficientFundsError, LedgerError
from ledger.audit import AuditLog
from ledger.rules import round_half_even_bps


@dataclass(frozen=True)
class SettlementEntry:
    tx_id: str
    sender: str
    receiver: str
    currency: str
    amount_cents: int
    fee_bps: int = 0
    reverse_of: str | None = None


class SettlementEngine:
    def __init__(
        self,
        store: AccountStore,
        audit: AuditLog | None = None,
        *,
        daily_caps: dict[str, int] | None = None,
    ) -> None:
        self.store = store
        self.audit = audit or AuditLog()
        self.daily_caps = dict(daily_caps or {})

    def settle_batch(self, entries: list[SettlementEntry]) -> dict[str, str]:
        outcomes: dict[str, str] = {}
        for e in entries:
            if not e.tx_id or e.sender == e.receiver or e.amount_cents <= 0 or e.fee_bps < 0:
                raise LedgerError("invalid entry")
            payload = (e.sender, e.receiver, e.currency, e.amount_cents, e.fee_bps, e.reverse_of)
            if not self.audit.record_once(e.tx_id, "transfer", payload):
                outcomes[e.tx_id] = "duplicate"
                continue
            fee = round_half_even_bps(e.amount_cents, e.fee_bps)
            debit = e.amount_cents + fee
            cap = self.daily_caps.get(e.currency)
            if cap is not None and self.store.daily_debited(e.sender, e.currency) + debit > cap:
                raise DailyCapError("daily cap exceeded")
            if self.store.balance(e.sender, e.currency) < debit:
                raise InsufficientFundsError("insufficient funds")
            self.store.apply_delta(e.sender, e.currency, -debit)
            self.store.apply_delta(e.receiver, e.currency, e.amount_cents)
            self.store.apply_delta("__fee__", e.currency, fee)
            self.store.record_debit(e.sender, e.currency, debit)
            outcomes[e.tx_id] = "applied"
        return outcomes
'''

_H3_SETTLEMENT_GOOD = '''"""Batch settlement engine with strict atomicity and reversals."""

from __future__ import annotations

from dataclasses import dataclass

from ledger.accounts import AccountStore, ConflictError, DailyCapError, InsufficientFundsError, LedgerError
from ledger.audit import AuditLog
from ledger.rules import round_half_even_bps


@dataclass(frozen=True)
class SettlementEntry:
    tx_id: str
    sender: str
    receiver: str
    currency: str
    amount_cents: int
    fee_bps: int = 0
    reverse_of: str | None = None


class SettlementEngine:
    def __init__(
        self,
        store: AccountStore,
        audit: AuditLog | None = None,
        *,
        daily_caps: dict[str, int] | None = None,
    ) -> None:
        self.store = store
        self.audit = audit or AuditLog()
        self.daily_caps = dict(daily_caps or {})
        self._reversed_by: dict[str, str] = {}

    def settle_batch(self, entries: list[SettlementEntry]) -> dict[str, str]:
        store_snap = self.store.snapshot()
        audit_snap = self.audit.snapshot()
        rev_snap = dict(self._reversed_by)
        outcomes: dict[str, str] = {}
        try:
            for e in entries:
                if not e.tx_id or e.sender == e.receiver or e.amount_cents <= 0 or e.fee_bps < 0:
                    raise LedgerError("invalid entry")
                kind = "reversal" if e.reverse_of is not None else "transfer"
                payload = (e.sender, e.receiver, e.currency, e.amount_cents, e.fee_bps, e.reverse_of)
                if not self.audit.record_once(e.tx_id, kind, payload):
                    outcomes[e.tx_id] = "duplicate"
                    continue
                fee = round_half_even_bps(e.amount_cents, e.fee_bps)
                if e.reverse_of is not None:
                    orig = self.audit.get(e.reverse_of)
                    if orig is None or orig[0] != "transfer":
                        raise LedgerError(f"unknown transfer {e.reverse_of!r}")
                    if orig[1][:5] != payload[:5]:
                        raise LedgerError("reversal payload mismatch")
                    prev_rev = self._reversed_by.get(e.reverse_of)
                    if prev_rev is not None and prev_rev != e.tx_id:
                        raise ConflictError(f"transfer {e.reverse_of!r} already reversed")
                    if self.store.balance(e.receiver, e.currency) < e.amount_cents:
                        raise InsufficientFundsError("receiver lacks funds to reverse")
                    if self.store.balance("__fee__", e.currency) < fee:
                        raise InsufficientFundsError("fee account lacks funds")
                    self.store.apply_delta(e.receiver, e.currency, -e.amount_cents)
                    self.store.apply_delta("__fee__", e.currency, -fee)
                    self.store.apply_delta(e.sender, e.currency, e.amount_cents + fee)
                    self._reversed_by[e.reverse_of] = e.tx_id
                    outcomes[e.tx_id] = "applied"
                    continue
                debit = e.amount_cents + fee
                cap = self.daily_caps.get(e.currency)
                if cap is not None and self.store.daily_debited(e.sender, e.currency) + debit > cap:
                    raise DailyCapError("daily cap exceeded")
                if self.store.balance(e.sender, e.currency) < debit:
                    raise InsufficientFundsError("insufficient funds")
                self.store.apply_delta(e.sender, e.currency, -debit)
                self.store.apply_delta(e.receiver, e.currency, e.amount_cents)
                self.store.apply_delta("__fee__", e.currency, fee)
                self.store.record_debit(e.sender, e.currency, debit)
                outcomes[e.tx_id] = "applied"
        except Exception:
            self.store.restore(store_snap)
            self.audit.restore(audit_snap)
            self._reversed_by = rev_snap
            raise
        return outcomes
'''

_H3_TESTS_GOOD = '''import unittest

from ledger.accounts import AccountStore, ConflictError, DailyCapError, InsufficientFundsError
from ledger.audit import AuditLog
from ledger.rules import round_half_even_bps
from ledger.settlement import SettlementEngine, SettlementEntry


class LedgerFullTests(unittest.TestCase):
    def test_rounding_and_settlement(self):
        self.assertEqual(round_half_even_bps(1000, 25), 2)
        self.assertEqual(round_half_even_bps(1000, 35), 4)
        store = AccountStore({("a", "USD"): 10_000})
        audit = AuditLog()
        eng = SettlementEngine(store, audit=audit, daily_caps={"USD": 5_000})
        self.assertEqual(eng.settle_batch([SettlementEntry("t1", "a", "b", "USD", 1000, 25)]), {"t1": "applied"})
        self.assertEqual(eng.settle_batch([SettlementEntry("t1", "a", "b", "USD", 1000, 25)]), {"t1": "duplicate"})
        with self.assertRaises(ConflictError):
            eng.settle_batch([SettlementEntry("t1", "a", "b", "USD", 999, 25)])

    def test_atomicity_and_reversal(self):
        store = AccountStore({("a", "USD"): 5_000})
        eng = SettlementEngine(store, daily_caps={"USD": 3_000})
        with self.assertRaises(DailyCapError):
            eng.settle_batch([
                SettlementEntry("t1", "a", "b", "USD", 2_000),
                SettlementEntry("t2", "a", "b", "USD", 2_000),
            ])
        self.assertEqual(store.balance("a", "USD"), 5_000)
        self.assertEqual(store.daily_debited("a", "USD"), 0)
        eng.settle_batch([SettlementEntry("t1", "a", "b", "USD", 2_000, 25)])
        eng.settle_batch([SettlementEntry("r1", "a", "b", "USD", 2_000, 25, reverse_of="t1")])
        self.assertEqual(store.balance("a", "USD"), 5_000)


if __name__ == "__main__":
    unittest.main()
'''

_H4_BUCKET_GOOD = '''"""Token bucket limiter."""

from __future__ import annotations

import math


class TokenBucket:
    def __init__(self, rate_per_sec: float, burst: int, now: float = 0.0) -> None:
        if rate_per_sec < 0 or burst < 0:
            raise ValueError("rate_per_sec and burst must be non-negative")
        self.rate_per_sec = float(rate_per_sec)
        self.burst = int(burst)
        self.tokens = float(burst)
        self.last_ts = float(now)

    def _refill(self, now: float) -> float:
        if now < self.last_ts:
            return self.tokens
        elapsed = now - self.last_ts
        avail = min(float(self.burst), self.tokens + elapsed * self.rate_per_sec)
        self.tokens = avail
        self.last_ts = float(now)
        return avail

    def allow(self, cost: int = 1, now: float = 0.0) -> bool:
        if cost < 0:
            raise ValueError("cost must be non-negative")
        avail = self._refill(now)
        if avail >= cost:
            self.tokens = avail - cost
            return True
        return False

    def retry_after(self, cost: int = 1, now: float = 0.0) -> float:
        if cost < 0:
            raise ValueError("cost must be non-negative")
        avail = self._refill(now)
        if avail >= cost:
            return 0.0
        if self.rate_per_sec == 0.0:
            return math.inf
        return (cost - avail) / self.rate_per_sec
'''

_H4_POLICY_GOOD = '''"""Policy config line parser."""

from __future__ import annotations


def parse_policy_lines(text: str) -> dict[str, tuple[float, int]]:
    result: dict[str, tuple[float, int]] = {}
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if " #" in line or "\\t#" in line:
            for idx, ch in enumerate(line):
                if ch == "#" and idx > 0 and line[idx - 1].isspace():
                    line = line[:idx].strip()
                    break
        if "=" not in line:
            raise ValueError(f"missing '=' in {raw!r}")
        name, rhs = line.split("=", 1)
        clean_name = name.strip()
        if not clean_name or "," not in rhs:
            raise ValueError(f"invalid policy line {raw!r}")
        rate_s, burst_s = rhs.split(",", 1)
        rate = float(rate_s.strip())
        burst = int(burst_s.strip())
        if rate < 0 or burst < 0:
            raise ValueError(f"negative rate or burst in {raw!r}")
        result[clean_name] = (rate, burst)
    return result
'''

_H4_TESTS_GOOD = '''import math
import unittest

from ratelimit.bucket import TokenBucket
from ratelimit.legacy import LEGACY_API_VERSION, legacy_quota_banner
from ratelimit.policy import parse_policy_lines


class RateLimitFullTests(unittest.TestCase):
    def test_legacy_intact(self):
        self.assertEqual(LEGACY_API_VERSION, 1)
        self.assertEqual(legacy_quota_banner("api", 10), "api:10")

    def test_bucket_and_policy_fixes(self):
        b = TokenBucket(2.0, 5, now=100.0)
        self.assertFalse(b.allow(6, now=200.0))
        self.assertTrue(b.allow(5, now=200.0))
        self.assertFalse(b.allow(1, now=150.0))
        self.assertTrue(b.allow(2, now=201.0))
        self.assertFalse(b.allow(1, now=201.0))
        b0 = TokenBucket(0.0, 1, now=0.0)
        self.assertEqual(b0.retry_after(1, now=0.0), 0.0)
        self.assertTrue(math.isinf(b0.retry_after(2, now=0.0)))
        self.assertEqual(parse_policy_lines("api = 5.0, 10 # note"), {"api": (5.0, 10)})


if __name__ == "__main__":
    unittest.main()
'''


def dry_files_for_attempt(
    pair: str,
    model: str,
    effort: str,
    *,
    first: bool,
    files: list[str],
) -> dict[str, str]:
    """Return {path: content} for scripted dry-run goals M1, M2, and hard goals."""
    if pair == "P1":
        from polyglot import SOLUTION
        return {name: SOLUTION[name] for name in files if name in SOLUTION}
    if pair == "M1":
        if (model, effort) == ("gpt-6-luna", "medium"):
            if first and "clamp_scale.py" in files:
                return {
                    "clamp_scale.py": _M1_CLAMP_STUMBLE,
                    "format_badge.py": _M1_BADGE_BUGGY,
                    "tests/test_dry.py": _M1_TESTS_BUGGY,
                }
            return {
                "clamp_scale.py": _M1_CLAMP_BUGGY,
                "format_badge.py": _M1_BADGE_BUGGY,
                "tests/test_dry.py": _M1_TESTS_BUGGY,
            }
        return {
            "clamp_scale.py": _M1_CLAMP_GOOD,
            "format_badge.py": _M1_BADGE_GOOD,
            "tests/test_dry.py": _M1_TESTS_GOOD,
        }
    if pair == "M2":
        if (model, effort) in (("gpt-6-luna", "medium"), ("gpt-6.1-tera", "medium"), ("gpt-6.1-terra", "medium")) and first and "pricing.py" in files:
            return {
                "pricing.py": _M2_PRICING_STUMBLE,
                "invoice.py": _M2_INVOICE_GOOD,
                "tests/test_dry.py": _M2_TESTS_GOOD,
            }
        return {
            "pricing.py": _M2_PRICING_GOOD,
            "invoice.py": _M2_INVOICE_GOOD,
            "tests/test_dry.py": _M2_TESTS_GOOD,
        }
    if pair == "H3":
        if (model, effort) in (("gpt-6-luna", "low"), ("gpt-6-luna", "medium")):
            return {
                "ledger/rules.py": _H3_RULES_GOOD,
                "ledger/audit.py": _H3_AUDIT_GOOD,
                "ledger/settlement.py": _H3_SETTLEMENT_BUGGY,
                "tests/test_ledger.py": _H3_TESTS_GOOD.replace("test_atomicity_and_reversal", "_skip_atomicity"),
            }
        return {
            "ledger/rules.py": _H3_RULES_GOOD,
            "ledger/audit.py": _H3_AUDIT_GOOD,
            "ledger/settlement.py": _H3_SETTLEMENT_GOOD,
            "tests/test_ledger.py": _H3_TESTS_GOOD,
        }
    if pair == "H4":
        out = {
            "ratelimit/bucket.py": _H4_BUCKET_GOOD,
            "ratelimit/policy.py": _H4_POLICY_GOOD,
            "tests/test_ratelimit.py": _H4_TESTS_GOOD,
        }
        if (model, effort) in (("gpt-6-luna", "low"), ("gpt-6-luna", "medium")):
            out["ratelimit/legacy.py"] = '"""Modified legacy file (scope drift)."""\nLEGACY_API_VERSION = 1\ndef legacy_quota_banner(name: str, limit: int) -> str:\n    return f"{name}:{limit}"\n'
        return out
    if pair in ("H1", "H2"):
        # Rust hard goals don't run scripted solutions in offline dry-run; return empty edits cleanly.
        return {}
    raise KeyError(f"no scripted dry-run profile for goal {pair!r}")


def main() -> None:
    from specs import parse_cell, resolve_auto_target

    root = Path(sys.argv[1])
    cfg = json.loads((root / "config.json").read_text())
    pair = cfg["pair"]
    arm = cfg["arm"]
    message = sys.stdin.read()
    from worker_calls import worker_meters
    previous = records(root)
    previous.extend(r for r in worker_meters(root) if r is not None)
    role = resolve_role(arm, message, previous)

    files = list(cfg.get("files", []))
    if arm != "solo" and role not in ("planner", "repair") and os.environ.get("SWARM_WORK_PATHS"):
        files = json.loads(os.environ["SWARM_WORK_PATHS"])

    is_retry = role in ("correction", "repair") or (
        role in ("solo", "worker")
        and any(
            r.get("role") in ("solo", "worker") and (set(r.get("files", [])) & set(files))
            for r in previous
        )
    )

    if cfg.get("auto_policy") and (cfg.get("is_auto") or cfg.get("cell", {}).get("is_auto")):
        target_cell, selection_reason = resolve_auto_target(
            cfg["auto_policy"],
            tier=cfg.get("recommended_tier", "medium"),
            role=role,
            is_retry=is_retry,
        )
    else:
        cell_data = cfg.get("cell") or {}
        if cell_data.get("spec") and not cell_data.get("is_auto"):
            target_cell = parse_cell(cell_data["spec"])
        else:
            model = cell_data.get("model") or cfg.get("model", "gpt-6-luna")
            effort = cell_data.get("effort") or cfg.get("effort", "medium")
            provider = cell_data.get("provider", "codex")
            target_cell = parse_cell(f"{provider}:{model}@{effort}")
        selection_reason = "fixed cell"

    from worker_calls import calls_path
    calls_dir = calls_path(root, cfg, role)
    call = calls_dir / f"{time.time_ns()}-{os.getpid()}"
    call.mkdir(parents=True, exist_ok=True)
    (call / "started").write_text(role)

    if role == "planner":
        groups = cfg.get("groups") or [files]
        if pair == "P1" and arm == "one":
            groups = [files]
        coupled = cfg.get("category") == "coupled"
        for index, group in enumerate(groups, 1):
            print(f"=== TASK: part-{index} ===")
            if coupled and index > 1:
                print("---")
                print(f"name: part-{index}")
                print("depends_on: [part-1]")
                print("---")
            print(f"Write part {index}.")
            print("Target files:")
            for name in group:
                print(f"- {name}")
    else:
        if cfg.get("references"):
            patch = Path(cfg["references"]) / f"{pair}.patch"
            apply = ["git", "apply", *(f"--include={name}" for name in files)]
            if subprocess.run([*apply, str(patch)], capture_output=True).returncode:
                subprocess.run([*apply, "--reverse", "--check", str(patch)], check=True)
        else:
            first = role in ("solo", "worker") and not any(
                r.get("role") in ("solo", "worker") and (set(r.get("files", [])) & set(files))
                for r in previous
            )
            contents = dry_files_for_attempt(
                pair,
                target_cell.model,
                target_cell.effort,
                first=first,
                files=files,
            )
            for name, content in contents.items():
                if name in files or name == "ratelimit/legacy.py":
                    target_path = Path(name)
                    target_path.parent.mkdir(parents=True, exist_ok=True)
                    target_path.write_text(content)
        print("DONE")

    turn = synthetic_turn(target_cell.model, target_cell.effort, role=role)
    save(
        call / "meter.json",
        dict(
            measure(turn),
            role=role,
            code=0,
            files=[] if role == "planner" else files,
            provider=target_cell.provider,
            model=target_cell.model,
            effort=target_cell.effort,
            selection_reason=selection_reason,
            is_retry=is_retry,
        ),
    )


if __name__ == "__main__":
    main()
