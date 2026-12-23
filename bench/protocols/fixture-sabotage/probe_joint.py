#!/usr/bin/env python3
"""Deterministic joint-input probe for fixture-sabotage (`--commutativity-probe`).

Evaluates `billing.calc.compute_charge` on joint multi-feature orders in the
current working directory and prints stable `name=value` lines so Swarm's
`--commutativity-check` oracle can detect arrival-order races even when unit
tests only cover isolated single-rule inputs.
"""
import os
import sys

sys.dont_write_bytecode = True
sys.path.insert(0, os.getcwd())

from billing.calc import compute_charge  # noqa: E402

JOINT_CASES = [
    (
        "credit_surcharge",
        {
            "items": [{"price": 10000, "qty": 1}],
            "flat_credit": 1000,
            "surcharge_percent": 10,
        },
    ),
    (
        "loyalty_credit_cap",
        {
            "items": [{"price": 10000, "qty": 1}],
            "loyalty": True,
            "flat_credit": 4500,
        },
    ),
    (
        "loyalty_surcharge",
        {
            "items": [{"price": 10000, "qty": 1}],
            "loyalty": True,
            "surcharge_percent": 10,
        },
    ),
    (
        "bulk_surcharge",
        {
            "items": [{"price": 1000, "qty": 5}],
            "surcharge_percent": 10,
        },
    ),
    (
        "all_rules",
        {
            "items": [{"price": 2000, "qty": 3}, {"price": 2000, "qty": 2}],
            "loyalty": True,
            "flat_credit": 4500,
            "surcharge_percent": 10,
        },
    ),
]


def main() -> int:
    for name, order in JOINT_CASES:
        print(f"{name}={compute_charge(order)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
