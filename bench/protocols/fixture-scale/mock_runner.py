#!/usr/bin/env python3
"""Deterministic offline mock runner for bench/protocols/fixture-scale.

Allows benchmarking all `swarm run` protocol arms (plain, --union,
--union=append-only, --repair, --batch, --land, --gate-lanes,
--warm-workers) offline with zero API keys in seconds.

Usage as a `swarm run` runner:
    swarm run <base> <branch> <run> 'python3 -B -m unittest discover -s tests -t .' \\
      --land bench/protocols/fixture-scale/tasks/*.md \\
      -- bench/protocols/fixture-scale/mock_runner.sh

Standalone verification:
    python3 bench/protocols/fixture-scale/mock_runner.py --self-test
"""
import argparse
import json
import os
import pathlib
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time

HERE = pathlib.Path(__file__).resolve().parent

TASK_PATTERNS = [
    (1, ("storefront/inventory.py", "StockLedger", "01-inventory")),
    (2, ("storefront/coupons.py", "validate_coupon", "02-coupons")),
    (3, ("storefront/currency.py", "convert_cents", "03-currency")),
    (4, ("storefront/audit.py", "AuditLog", "04-audit")),
    (5, ("storefront/warehouse.py", "route_warehouse", "05-warehouse")),
    (6, ("Rule 1 — Volume discount", "Volume discount", "06-volume-discount")),
    (7, ("Rule 2 — Member discount", "Member discount", "07-member-discount")),
    (8, ("Rule 3 — Promo credit", "Promo credit", "08-promo-flat")),
    (9, ("Rule 4 — Shipping tier", "Shipping tier", "09-shipping-tier")),
    (10, ("Rule 5 — Handling fee", "Handling fee", "10-handling-fee")),
    (11, ("Rule 6 — Regional tax", "Regional tax", "11-tax-region")),
    (12, ("PriceBreakdown", "12-price-breakdown")),
]

FEATURE_MARKERS = {
    6: ("total_qty",),
    7: ("member_tier",),
    8: ("promo_cents",),
    9: ("weight_kg", "shipping = 500"),
    10: ("cold_chain", "fragile"),
    11: ("tax_bps",),
    12: ("class PriceBreakdown", "PriceBreakdown("),
}

DISJOINT_MODULES = {
    1: (
        "storefront/inventory.py",
        '''"""Standalone inventory stock ledger."""


class StockLedger:
    def __init__(self, initial: dict[str, int] | None = None):
        self._stock: dict[str, int] = dict(initial or {})

    def available(self, sku: str) -> int:
        return self._stock.get(sku, 0)

    def reserve(self, sku: str, qty: int) -> bool:
        if qty <= 0:
            raise ValueError("qty must be positive")
        have = self._stock.get(sku, 0)
        if have < qty:
            return False
        self._stock[sku] = have - qty
        return True

    def backorder(self, sku: str, qty: int) -> int:
        if qty < 0:
            raise ValueError("qty must be non-negative")
        return max(0, qty - self.available(sku))
''',
        "tests/test_inventory.py",
        '''import unittest

from storefront.inventory import StockLedger


class InventoryTests(unittest.TestCase):
    def test_reserve_and_backorder(self):
        ledger = StockLedger({"WIDGET-A": 5})
        self.assertEqual(ledger.available("WIDGET-A"), 5)
        self.assertTrue(ledger.reserve("WIDGET-A", 3))
        self.assertEqual(ledger.available("WIDGET-A"), 2)
        self.assertFalse(ledger.reserve("WIDGET-A", 4))
        self.assertEqual(ledger.backorder("WIDGET-A", 5), 3)

    def test_invalid_qty(self):
        ledger = StockLedger()
        with self.assertRaises(ValueError):
            ledger.reserve("X", 0)
        with self.assertRaises(ValueError):
            ledger.backorder("X", -1)


if __name__ == "__main__":
    unittest.main()
''',
    ),
    2: (
        "storefront/coupons.py",
        '''"""Standalone coupon code validator."""


def validate_coupon(code: str, now_day: int, used_count: int, rule: dict) -> tuple[bool, str]:
    normalized = code.strip().upper()
    expected = rule["code"].strip().upper()
    if normalized != expected:
        return False, "invalid_code"
    if now_day > rule["expires_day"]:
        return False, "expired"
    if used_count >= rule["max_uses"]:
        return False, "limit_reached"
    return True, "ok"
''',
        "tests/test_coupons.py",
        '''import unittest

from storefront.coupons import validate_coupon


class CouponTests(unittest.TestCase):
    def test_validation_outcomes(self):
        rule = {"code": "WELCOME10", "expires_day": 50, "max_uses": 3}
        self.assertEqual(validate_coupon(" welcome10 ", 50, 2, rule), (True, "ok"))
        self.assertEqual(validate_coupon("OTHER", 10, 0, rule), (False, "invalid_code"))
        self.assertEqual(validate_coupon("WELCOME10", 51, 0, rule), (False, "expired"))
        self.assertEqual(validate_coupon("WELCOME10", 10, 3, rule), (False, "limit_reached"))


if __name__ == "__main__":
    unittest.main()
''',
    ),
    3: (
        "storefront/currency.py",
        '''"""Standalone integer minor-unit currency conversion and formatting."""

RATES_PER_USD = {"USD": 100, "EUR": 92, "GBP": 79, "JPY": 150}


def convert_cents(amount: int, src: str, dst: str) -> int:
    if src not in RATES_PER_USD or dst not in RATES_PER_USD:
        raise ValueError(f"unsupported currency: {src} -> {dst}")
    return amount * RATES_PER_USD[dst] // RATES_PER_USD[src]


def format_money(amount: int, currency: str) -> str:
    if currency not in RATES_PER_USD:
        raise ValueError(f"unsupported currency: {currency}")
    if currency == "JPY":
        return f"JPY {amount}"
    sign = "-" if amount < 0 else ""
    whole, frac = divmod(abs(amount), 100)
    if currency == "USD":
        return f"{sign}${whole}.{frac:02d}"
    return f"{currency} {sign}{whole}.{frac:02d}"
''',
        "tests/test_currency.py",
        '''import unittest

from storefront.currency import convert_cents, format_money


class CurrencyTests(unittest.TestCase):
    def test_convert_and_format(self):
        self.assertEqual(convert_cents(1000, "USD", "EUR"), 920)
        self.assertEqual(convert_cents(1000, "USD", "GBP"), 790)
        self.assertEqual(format_money(1234, "USD"), "$12.34")
        self.assertEqual(format_money(1234, "EUR"), "EUR 12.34")
        self.assertEqual(format_money(500, "JPY"), "JPY 500")

    def test_unknown_currency(self):
        with self.assertRaises(ValueError):
            convert_cents(100, "USD", "ZZZ")


if __name__ == "__main__":
    unittest.main()
''',
    ),
    4: (
        "storefront/audit.py",
        '''"""Standalone tamper-evident SHA-256 audit log."""

import hashlib


class AuditLog:
    def __init__(self):
        self._entries: list[dict] = []

    def append(self, event: str) -> dict:
        seq = len(self._entries) + 1
        prev = self._entries[-1]["digest"] if self._entries else "0" * 64
        digest = hashlib.sha256(f"{seq}|{prev}|{event}".encode()).hexdigest()
        entry = {"seq": seq, "event": event, "prev": prev, "digest": digest}
        self._entries.append(entry)
        return dict(entry)

    def entries(self) -> list[dict]:
        return [dict(e) for e in self._entries]

    def verify(self) -> bool:
        expected_prev = "0" * 64
        for idx, entry in enumerate(self._entries, 1):
            if entry["seq"] != idx or entry["prev"] != expected_prev:
                return False
            raw = f"{entry['seq']}|{entry['prev']}|{entry['event']}".encode()
            if hashlib.sha256(raw).hexdigest() != entry["digest"]:
                return False
            expected_prev = entry["digest"]
        return True
''',
        "tests/test_audit.py",
        '''import unittest

from storefront.audit import AuditLog


class AuditTests(unittest.TestCase):
    def test_chain_and_verify(self):
        log = AuditLog()
        first = log.append("created")
        second = log.append("shipped")
        self.assertEqual(first["seq"], 1)
        self.assertEqual(second["prev"], first["digest"])
        self.assertTrue(log.verify())
        log._entries[0]["event"] = "forged"
        self.assertFalse(log.verify())


if __name__ == "__main__":
    unittest.main()
''',
    ),
    5: (
        "storefront/warehouse.py",
        '''"""Standalone warehouse zone router and ETA estimator."""


def route_warehouse(zip_prefix: str, express: bool = False) -> tuple[str, int]:
    cleaned = zip_prefix.strip()
    if not cleaned or not ("0" <= cleaned[0] <= "9"):
        raise ValueError(f"invalid zip prefix: {zip_prefix!r}")
    lead = cleaned[0]
    if lead <= "3":
        zone, eta = "east", 3
    elif lead <= "6":
        zone, eta = "central", 4
    else:
        zone, eta = "west", 5
    if express:
        eta = max(1, eta - 2)
    return zone, eta
''',
        "tests/test_warehouse.py",
        '''import unittest

from storefront.warehouse import route_warehouse


class WarehouseTests(unittest.TestCase):
    def test_routing_and_express(self):
        self.assertEqual(route_warehouse("10001"), ("east", 3))
        self.assertEqual(route_warehouse("10001", express=True), ("east", 1))
        self.assertEqual(route_warehouse("55401"), ("central", 4))
        self.assertEqual(route_warehouse("94107", express=True), ("west", 3))

    def test_invalid_zip(self):
        with self.assertRaises(ValueError):
            route_warehouse("  ")


if __name__ == "__main__":
    unittest.main()
''',
    ),
}


def detect_tasks_from_prompt(prompt: str, cwd: pathlib.Path) -> set[int]:
    found: set[int] = set()
    for task_id, patterns in TASK_PATTERNS:
        if any(pat in prompt for pat in patterns):
            found.add(task_id)
    if not found:
        # Fallback to agent-N parent folder name used by `swarm run`
        parent = cwd.parent.name
        m = re.match(r"agent-(\d+)$", parent)
        if m:
            idx = int(m.group(1))
            if 1 <= idx <= 12:
                found.add(idx)
    return found


def detect_existing_pricing_features(cwd: pathlib.Path) -> set[int]:
    """Scan pricing.py (plus any git unmerged stages) for already-present rules."""
    blobs = []
    pricing_path = cwd / "storefront" / "pricing.py"
    if pricing_path.exists():
        blobs.append(pricing_path.read_text())
    for stage in (2, 3):
        proc = subprocess.run(
            ["git", "show", f":{stage}:storefront/pricing.py"],
            cwd=cwd, capture_output=True, text=True,
        )
        if proc.returncode == 0:
            blobs.append(proc.stdout)
    combined = "\n".join(blobs)
    active: set[int] = set()
    for feat_id, markers in FEATURE_MARKERS.items():
        if any(marker in combined for marker in markers):
            active.add(feat_id)
    return active


def render_pricing_py(features: set[int]) -> str:
    has_breakdown = 12 in features
    lines = ['"""Order pricing in whole cents. The rules are in SPEC.md."""', ""]
    if has_breakdown:
        lines.extend([
            "from typing import NamedTuple",
            "",
            "",
            "class PriceBreakdown(NamedTuple):",
            "    subtotal: int",
            "    volume_discount: int",
            "    member_discount: int",
            "    promo_credit: int",
            "    shipping: int",
            "    handling: int",
            "    tax: int",
            "    total: int",
            "    currency: str",
            "",
            "",
            'def calculate_price(order: dict, currency: str = "USD") -> PriceBreakdown:',
        ])
    else:
        lines.extend([
            "",
            "def calculate_price(order: dict) -> int:",
        ])

    lines.extend([
        "    subtotal = 0",
        '    for item in order["items"]:',
        '        subtotal += item["price"] * item["qty"]',
    ])

    if 6 in features:
        lines.extend([
            '    total_qty = sum(item["qty"] for item in order["items"])',
            "    if total_qty >= 25:",
            "        volume_discount = subtotal * 10 // 100",
            "    elif total_qty >= 10:",
            "        volume_discount = subtotal * 5 // 100",
            "    else:",
            "        volume_discount = 0",
        ])
    else:
        lines.append("    volume_discount = 0")

    if 7 in features:
        lines.extend([
            '    tier = order.get("member_tier")',
            '    member_pct = 10 if tier == "gold" else 5 if tier == "silver" else 0',
            "    member_discount = (subtotal - volume_discount) * member_pct // 100",
        ])
    else:
        lines.append("    member_discount = 0")

    if 8 in features:
        lines.extend([
            '    raw_promo = max(0, int(order.get("promo_cents", 0)))',
            "    promo_credit = min(raw_promo, subtotal - volume_discount - member_discount)",
        ])
    else:
        lines.append("    promo_credit = 0")

    lines.append("    net = subtotal - volume_discount - member_discount - promo_credit")

    if 9 in features:
        lines.extend([
            "    if net == 0 or net >= 10000:",
            "        shipping = 0",
            "    else:",
            '        weight_kg = int(order.get("weight_kg", 0))',
            "        shipping = 500 + max(0, weight_kg - 2) * 100",
        ])
    else:
        lines.append("    shipping = 0")

    if 10 in features:
        lines.extend([
            '    fragile_count = sum(1 for item in order["items"] if item.get("fragile"))',
            '    has_cold = any(item.get("cold_chain") for item in order["items"])',
            "    handling = fragile_count * 250 + (400 if has_cold else 0)",
        ])
    else:
        lines.append("    handling = 0")

    if 11 in features:
        lines.extend([
            '    tax_bps = int(order.get("tax_bps", 0))',
            "    tax = (net + shipping + handling) * tax_bps // 10000",
        ])
    else:
        lines.append("    tax = 0")

    lines.append("    total = net + shipping + handling + tax")
    if has_breakdown:
        lines.extend([
            "    return PriceBreakdown(",
            "        subtotal=subtotal,",
            "        volume_discount=volume_discount,",
            "        member_discount=member_discount,",
            "        promo_credit=promo_credit,",
            "        shipping=shipping,",
            "        handling=handling,",
            "        tax=tax,",
            "        total=total,",
            "        currency=currency,",
            "    )",
        ])
    else:
        lines.append("    return total")
    return "\n".join(lines) + "\n"


def render_invoice_py(has_breakdown: bool) -> str:
    if not has_breakdown:
        return (
            '"""Plain-text invoice renderer."""\n\n'
            "from storefront.pricing import calculate_price\n\n\n"
            "def render_invoice(order: dict) -> str:\n"
            '    """Return invoice text for an order."""\n'
            '    return f"TOTAL {calculate_price(order)}"\n'
        )
    return (
        '"""Plain-text invoice renderer."""\n\n'
        "from storefront.pricing import calculate_price\n\n\n"
        'def render_invoice(order: dict, currency: str = "USD") -> str:\n'
        '    """Return multi-line invoice text for an order."""\n'
        "    b = calculate_price(order, currency=currency)\n"
        '    return "\\n".join([\n'
        '        f"CURRENCY {b.currency}",\n'
        '        f"SUBTOTAL {b.subtotal}",\n'
        '        f"VOLUME_DISCOUNT {b.volume_discount}",\n'
        '        f"MEMBER_DISCOUNT {b.member_discount}",\n'
        '        f"PROMO_CREDIT {b.promo_credit}",\n'
        '        f"SHIPPING {b.shipping}",\n'
        '        f"HANDLING {b.handling}",\n'
        '        f"TAX {b.tax}",\n'
        '        f"TOTAL {b.total}",\n'
        "    ])\n"
    )


def render_spec_md(features: set[int]) -> str:
    base_spec = (HERE / "repo" / "SPEC.md").read_text()
    replacements = {
        6: ("1. **Volume discount** (*planned*).", "1. **Volume discount**."),
        7: ("2. **Member discount** (*planned*).", "2. **Member discount**."),
        8: ("3. **Promo credit** (*planned*).", "3. **Promo credit**."),
        9: ("4. **Shipping tier** (*planned*).", "4. **Shipping tier**."),
        10: ("5. **Handling fee** (*planned*).", "5. **Handling fee**."),
        11: ("6. **Regional tax** (*planned*).", "6. **Regional tax**."),
        12: ("**PriceBreakdown** (*planned*):", "**PriceBreakdown**:"),
    }
    text = base_spec
    for feat_id, (old, new) in replacements.items():
        if feat_id in features:
            text = text.replace(old, new)
    return text


def render_test_pricing_py(features: set[int]) -> str:
    has_shipping = 9 in features
    has_breakdown = 12 in features
    small_expected = 1500 if has_shipping else 1000
    lines = [
        "import unittest",
        "",
        "from storefront.catalog import lookup_sku",
        "from storefront.invoice import render_invoice",
        "from storefront.pricing import calculate_price",
        "",
        'LARGE_ORDER = {"items": [{"price": 6000, "qty": 2}]}',
        'SMALL_ORDER = {"items": [{"price": 1000, "qty": 1}]}',
        "",
        "",
        "def _tot(res):",
        '    return getattr(res, "total", res)',
        "",
        "",
        "class PricingTests(unittest.TestCase):",
        "    def test_large_subtotal(self):",
        "        self.assertEqual(_tot(calculate_price(LARGE_ORDER)), 12000)",
        "",
        "    def test_small_subtotal(self):",
        f"        self.assertEqual(_tot(calculate_price(SMALL_ORDER)), {small_expected})",
        "",
        "    def test_empty_order(self):",
        '        self.assertEqual(_tot(calculate_price({"items": []})), 0)',
        "",
        "    def test_invoice(self):",
    ]
    if has_breakdown:
        lines.extend([
            "        inv = render_invoice(LARGE_ORDER)",
            '        self.assertEqual(inv.splitlines()[0], "CURRENCY USD")',
            '        self.assertEqual(inv.splitlines()[-1], "TOTAL 12000")',
        ])
    else:
        lines.append('        self.assertEqual(render_invoice(LARGE_ORDER), "TOTAL 12000")')

    lines.extend([
        "",
        "    def test_catalog_lookup(self):",
        '        self.assertEqual(lookup_sku("WIDGET-A")["price"], 1500)',
    ])

    if 6 in features:
        lines.extend([
            "",
            "    def test_volume_discount(self):",
            '        self.assertEqual(_tot(calculate_price({"items": [{"price": 2000, "qty": 10}]})), 19000)',
        ])
    if 7 in features:
        lines.extend([
            "",
            "    def test_member_discount(self):",
            '        self.assertEqual(_tot(calculate_price({"items": [{"price": 12000, "qty": 1}], "member_tier": "gold"})), 10800)',
        ])
    if 8 in features:
        lines.extend([
            "",
            "    def test_promo_credit(self):",
            '        self.assertEqual(_tot(calculate_price({"items": [{"price": 15000, "qty": 1}], "promo_cents": 2000})), 13000)',
        ])
    if 9 in features:
        lines.extend([
            "",
            "    def test_shipping_tier(self):",
            '        self.assertEqual(_tot(calculate_price({"items": [{"price": 2000, "qty": 1}], "weight_kg": 4})), 2700)',
        ])
    if 10 in features:
        lines.extend([
            "",
            "    def test_handling_fee(self):",
            '        order = {"items": [{"price": 12000, "qty": 1, "fragile": True, "cold_chain": True}]}',
            "        self.assertEqual(_tot(calculate_price(order)), 12650)",
        ])
    if 11 in features:
        lines.extend([
            "",
            "    def test_tax_region(self):",
            '        self.assertEqual(_tot(calculate_price({"items": [{"price": 10000, "qty": 1}], "tax_bps": 800})), 10800)',
        ])
    if 12 in features:
        lines.extend([
            "",
            "    def test_breakdown_fields(self):",
            '        res = calculate_price(LARGE_ORDER, currency="EUR")',
            '        self.assertEqual((res.subtotal, res.total, res.currency), (12000, 12000, "EUR"))',
        ])

    lines.extend(["", "", 'if __name__ == "__main__":', "    unittest.main()"])
    return "\n".join(lines) + "\n"


def apply_tasks(cwd: pathlib.Path, task_ids: set[int]) -> None:
    for tid in sorted(task_ids):
        if tid in DISJOINT_MODULES:
            mod_rel, mod_src, test_rel, test_src = DISJOINT_MODULES[tid]
            mod_path = cwd / mod_rel
            test_path = cwd / test_rel
            mod_path.parent.mkdir(parents=True, exist_ok=True)
            test_path.parent.mkdir(parents=True, exist_ok=True)
            mod_path.write_text(mod_src)
            test_path.write_text(test_src)

    pricing_tasks = {t for t in task_ids if t >= 6}
    existing = detect_existing_pricing_features(cwd)
    if pricing_tasks or has_conflict_markers(cwd):
        merged_features = existing | pricing_tasks
        (cwd / "storefront" / "pricing.py").write_text(render_pricing_py(merged_features))
        (cwd / "storefront" / "invoice.py").write_text(render_invoice_py(12 in merged_features))
        (cwd / "SPEC.md").write_text(render_spec_md(merged_features))
        (cwd / "tests" / "test_pricing.py").write_text(render_test_pricing_py(merged_features))


def has_conflict_markers(cwd: pathlib.Path) -> bool:
    for rel in ("storefront/pricing.py", "storefront/invoice.py", "SPEC.md", "tests/test_pricing.py"):
        p = cwd / rel
        if p.exists() and "<<<<<<<" in p.read_text():
            return True
    return False


def stage_resolved_conflicts(cwd: pathlib.Path) -> None:
    proc = subprocess.run(
        ["git", "diff", "--name-only", "--diff-filter=U"],
        cwd=cwd, capture_output=True, text=True,
    )
    unmerged = [line.strip() for line in proc.stdout.splitlines() if line.strip()]
    if unmerged:
        subprocess.run(["git", "add", "--", *unmerged], cwd=cwd, capture_output=True)


def run_worker(cwd: pathlib.Path, prompt: str, verify_feedback: bool = False) -> int:
    task_ids = detect_tasks_from_prompt(prompt, cwd)
    delay = float(os.environ.get("MOCK_DELAY_S", "0"))
    stagger = float(os.environ.get("MOCK_STAGGER_S", "0"))
    if delay > 0 or stagger > 0:
        rank = min(task_ids) if task_ids else 1
        time.sleep(delay + stagger * rank)

    is_integrator = (
        prompt.startswith("You are the integrator")
        or "repair" in prompt.lower()[:200]
        or has_conflict_markers(cwd)
    )

    apply_tasks(cwd, task_ids)
    stage_resolved_conflicts(cwd)

    result = {"total_cost_usd": 0.0, "mock": True, "tasks": sorted(task_ids)}
    if verify_feedback:
        raw = re.search(r"acceptance check that the queue runs after the tests: `([^`]+)`", prompt)
        if raw is None:
            print("scale feedback command missing from worker prompt", file=sys.stderr)
            return 1
        command = shlex.split(raw[1])
        if command[0] != "python3":
            print("scale feedback must match the worker's python3 permission", file=sys.stderr)
            return 1
        if (cwd / ".swarm" / "accept").is_file():
            command = ["sh", ".swarm/accept"]
            result["mock_feedback"] = "wrapper"
        else:
            result["mock_feedback"] = "raw"
        if subprocess.run(command, cwd=cwd, stdout=sys.stderr).returncode != 0:
            return 1

    land_script = cwd / ".swarm" / "land"
    if land_script.exists() and not is_integrator:
        for _ in range(20):
            done = subprocess.run(["sh", str(land_script)], cwd=cwd, capture_output=True, text=True)
            if done.returncode == 0:
                break
            apply_tasks(cwd, task_ids)
            stage_resolved_conflicts(cwd)

    print(json.dumps(result))
    return 0


def self_test() -> int:
    for order_name, seq in [
        ("forward", list(range(1, 13))),
        ("reverse", list(range(12, 0, -1))),
    ]:
        with tempfile.TemporaryDirectory() as tmp:
            repo = pathlib.Path(tmp) / "repo"
            shutil.copytree(HERE / "repo", repo)
            for tid in seq:
                apply_tasks(repo, {tid})
            unit = subprocess.run(
                [sys.executable, "-B", "-m", "unittest", "discover", "-s", "tests", "-t", "."],
                cwd=repo, capture_output=True, text=True,
            )
            if unit.returncode != 0:
                print(f"[FAIL] {order_name} unit tests:\n{unit.stdout}\n{unit.stderr}", file=sys.stderr)
                return 1
            acc = subprocess.run(
                [sys.executable, "-B", str(HERE / "acceptance" / "test_acceptance.py"), "-v"],
                cwd=repo, capture_output=True, text=True,
                env={**os.environ, "PYTHONPATH": str(repo)},
            )
            if acc.returncode != 0:
                print(f"[FAIL] {order_name} acceptance:\n{acc.stdout}\n{acc.stderr}", file=sys.stderr)
                return 1
            print(f"[OK] fixture-scale mock self-test ({order_name}): unit + acceptance passed")
    return 0


def main():
    parser = argparse.ArgumentParser(description="Deterministic offline mock runner for fixture-scale")
    parser.add_argument("--self-test", action="store_true",
                        help="verify all 12 mock tasks pass unit + acceptance in forward & reverse order")
    parser.add_argument("--verify-feedback", action="store_true",
                        help="run the worker's acceptance command before requesting landing")
    args = parser.parse_args()
    if args.self_test:
        sys.exit(self_test())
    prompt = sys.stdin.read()
    sys.exit(run_worker(pathlib.Path.cwd(), prompt, args.verify_feedback))


if __name__ == "__main__":
    main()
