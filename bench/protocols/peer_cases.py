"""Paired test-design pilot. Live mode uses five read-only Luna sessions per round."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

SPEC = Path(__file__).parent / "fixture-scale/repo/SPEC.md"
MODEL = "gpt-6-luna"
ROUNDS = 4
FAULTS = (
    "volume above 10", "volume above 25", "largest line only", "round volume up",
    "member before volume", "ignore silver", "unknown is silver", "round member up",
    "negative promo", "uncapped promo", "ship on zero", "ship on 10000",
    "free on gross", "no weight surcharge", "fragile per unit", "cold per line",
    "tax excludes shipping", "tax excludes handling", "round tax up", "tax before promo",
)


def total(case, fault="", *, coverage=None):
    items, tier, promo, kg, bps = case
    gross = sum(p * q for p, q, _, _ in items)
    qty = sum(i[1] for i in items)
    if fault == "largest line only":
        qty = max((i[1] for i in items), default=0)
    rate = 10 if qty >= 25 + (fault == "volume above 25") else (
        5 if qty >= 10 + (fault == "volume above 10") else 0)
    volume = (gross * rate + 99 * (fault == "round volume up")) // 100
    pct = {"gold": 10, "silver": 5}.get(tier, 5 if fault == "unknown is silver" else 0)
    if fault == "ignore silver" and tier == "silver":
        pct = 0
    base = gross if fault == "member before volume" else gross - volume
    due = gross - volume - (base * pct + 99 * (fault == "round member up")) // 100
    credit = promo if fault == "negative promo" else max(0, promo)
    net = due - (credit if fault == "uncapped promo" else min(credit, due))
    threshold = gross if fault == "free on gross" else net
    free = (net == 0 and fault != "ship on zero") or threshold >= 10000 + (fault == "ship on 10000")
    shipping = 0 if free else 500 + (0 if fault == "no weight surcharge" else max(0, kg - 2) * 100)
    fragile = sum(q if fault == "fragile per unit" else 1 for _, q, f, _ in items if f)
    cold = sum(i[3] for i in items)
    handling = 250 * fragile + 400 * (cold if fault == "cold per line" else bool(cold))
    if coverage is not None:
        coverage.update({
            f"qty {qty}" if qty in (10, 25) else "qty outside exact thresholds",
            f"tier {tier}",
            "net 0" if not net else "net 10000" if net == 10000 else "net below 10000" if net < 10000 else "net above 10000",
        })
        for label, present in (
            ("multi-line qty reaches a volume tier no line reaches alone",
             any(max((i[1] for i in items), default=0) < n <= qty for n in (10, 25))),
            ("member plus volume discounts", volume and pct),
            ("negative promo", promo < 0), ("excess promo", promo > due),
            ("discount crosses shipping threshold", gross >= 10000 > net > 0),
            ("shipping surcharge", shipping > 500),
            ("multi-unit fragile line", any(f and q > 1 for _, q, f, _ in items)),
            ("multiple cold lines", cold > 1),
            ("tax on shipping and handling together", bps and shipping and handling),
        ):
            if present:
                coverage.add(label)
    taxable = due if fault == "tax before promo" else net
    if fault != "tax excludes shipping":
        taxable += shipping
    if fault != "tax excludes handling":
        taxable += handling
    return net + shipping + handling + (taxable * bps + 9999 * (fault == "round tax up")) // 10000


def detected(cases):
    return {f for f in FAULTS if any(total(c, f) != total(c) for c in cases)}


def validate(cases):
    def integer(n, lo, hi):
        return type(n) is int and lo <= n <= hi

    if not isinstance(cases, list) or len(cases) != 3:
        raise ValueError("expected exactly three orders")
    for items, tier, promo, kg, bps in cases:
        if not (isinstance(items, list) and len(items) <= 4 and tier in ("gold", "silver", "other")
                and integer(promo, -100000, 100000) and integer(kg, 0, 100) and integer(bps, 0, 10000)):
            raise ValueError("invalid order")
        for p, q, f, c in items:
            if not (integer(p, 1, 100000) and integer(q, 1, 100) and integer(f, 0, 1) and integer(c, 0, 1)):
                raise ValueError("invalid line")
    return cases


def record(**fields):
    return dict(type="object", properties=fields, required=list(fields), additionalProperties=False)


def number(lo, hi):
    return dict(type="integer", minimum=lo, maximum=hi)


ITEM = record(price=number(1, 100000), qty=number(1, 100), fragile=number(0, 1), cold_chain=number(0, 1))
ORDER = record(items=dict(type="array", items=ITEM, maxItems=4),
               member_tier=dict(type="string", enum=["gold", "silver", "other"]),
               promo_cents=number(-100000, 100000), weight_kg=number(0, 100), tax_bps=number(0, 10000))
SCHEMA = record(orders=dict(type="array", items=ORDER, minItems=3, maxItems=3))


def decode(answer):
    orders = json.loads(answer)["orders"]
    return validate([[[[i[k] for k in ITEM["properties"]] for i in o["items"]],
                      o["member_tier"], o["promo_cents"], o["weight_kg"], o["tax_bps"]] for o in orders])


CHECKLIST = {
    "qty 10", "qty 25", "tier gold", "tier silver", "tier other",
    "net 0", "net 10000", "net below 10000", "net above 10000",
    "multi-line qty reaches a volume tier no line reaches alone",
    "member plus volume discounts", "negative promo", "excess promo",
    "discount crosses shipping threshold", "shipping surcharge",
    "multi-unit fragile line", "multiple cold lines", "tax on shipping and handling together",
}


def covered(cases):
    labels = set()
    for case in validate(cases):
        total(case, coverage=labels)
    return labels


def ask(cli, peer=None, *, gaps=False, checklist=False):
    rules = SPEC.read_text().split("## Pricing rules")[1].split("## Breakdown migration")[0]
    prompt = f"""No tools. Design exactly three input orders to detect as many distinct plausible
implementation bugs as possible by checking final totals against a trusted reference.
All rules below are implemented. Return the 3 orders using the supplied JSON schema. Compact notation for peer orders is
[items,member_tier,promo_cents,weight_kg,tax_bps]. Use 0-4 items, each
[price,qty,fragile,cold_chain]. Use integers price 1..100000, qty 1..100,
flags 0 or 1, promo -100000..100000, kg 0..100, bps 0..10000. Tier gold, silver or other.
{rules}"""
    if checklist:
        prompt += "\nTarget these conditions: " + ", ".join(sorted(CHECKLIST))
    elif gaps:
        # Reuse a fixed checklist from the spec. No fault names or scores are sent.
        missing = sorted(CHECKLIST - covered(peer))
        prompt += "\nTarget these conditions untested by the other worker: " + ", ".join(missing)
    elif peer is not None:
        prompt += "\nAnother worker already covered these orders. Target gaps in their coverage.\n"
        prompt += json.dumps(validate(peer), separators=(",", ":"))
    with tempfile.TemporaryDirectory() as tmp:
        schema = Path(tmp) / "schema.json"
        schema.write_text(json.dumps(SCHEMA))
        start = time.monotonic()
        proc = subprocess.run(
            [cli, "-a", "never", "exec", "--ignore-user-config", "--ignore-rules",
             "--ephemeral", "--disable", "multi_agent", "--disable", "multi_agent_v2",
             "--output-schema", str(schema), "--skip-git-repo-check", "--sandbox", "read-only", "--json", "-m", MODEL,
             "-c", 'model_reasoning_effort="medium"', "-c", 'web_search="disabled"', "-"],
            input=prompt, text=True, capture_output=True, cwd=tmp, timeout=120,
            env={**os.environ, "SWARM_HOME": tmp})
        elapsed = round(time.monotonic() - start, 2)
    if proc.returncode:
        raise RuntimeError((proc.stdout + proc.stderr)[-800:])
    events = [json.loads(line) for line in proc.stdout.splitlines()]
    items = [e["item"] for e in events if e["type"] == "item.completed"]
    if any(i["type"] not in {"agent_message", "reasoning"} for i in items):
        raise ValueError("unexpected tool use")
    answer = next(i["text"] for i in reversed(items) if i["type"] == "agent_message")
    cases = decode(answer)
    usage = next(e["usage"] for e in events if e["type"] == "turn.completed")
    return dict(cases=cases, seconds=elapsed, usage=usage)


def swap(left, right):
    """Keep items from the first order and checkout settings from the second."""
    return [left[0], *right[1:]]


def compare(row):
    seed, blind, shared = (validate(row[k]["cases"]) for k in ("seed", "blind", "shared"))
    pair = seed + blind
    # Six extra tests in each exploratory arm. Pair by position, without
    # looking at a fault, an expected value or a test result.
    within = [swap(batch[i], batch[(i + 1) % 3]) for batch in (seed, blind) for i in range(3)]
    across = [swap(case, pair[(i + 3) % 6]) for i, case in enumerate(pair)]
    gaps = validate(row["gaps"]["cases"])
    return {"seed": detected(seed), "blind": detected(pair), "shared": detected(seed + shared),
            "gaps": detected(seed + gaps),
            "checklist": detected(seed + validate(row["checklist"]["cases"])),
            "within": detected(pair + within), "across": detected(pair + across)}


def report(rows):
    results = [compare(row) for row in rows]
    if not results:
        raise ValueError("empty archive")
    print("Faults detected out of", len(FAULTS), "per round")
    for key in results[0]:
        counts = [len(scores[key]) for scores in results]
        print(key, counts, "mean", sum(counts) / len(counts), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--live", metavar="CODEX")
    args = parser.parse_args()
    if args.live:
        if args.archive.exists():
            parser.error(f"archive already exists: {args.archive}")
        rows = []
        with ThreadPoolExecutor(2) as pool:
            for rep in range(ROUNDS):
                seed = ask(args.live)
                labels = ["blind", "shared"] if rep % 2 == 0 else ["shared", "blind"]
                futures = {k: pool.submit(ask, args.live, seed["cases"] if k == "shared" else None)
                           for k in labels}
                rows.append(dict(seed=seed, **{k: v.result() for k, v in futures.items()}))
            jobs = [pool.submit(ask, args.live, row["seed"]["cases"], gaps=True) for row in rows]
            for row, job in zip(rows, jobs, strict=True):
                row["gaps"] = job.result()
            controls = [pool.submit(ask, args.live, checklist=True) for _ in rows]
            for row, job in zip(rows, controls, strict=True):
                row["checklist"] = job.result()
        with tempfile.TemporaryDirectory(dir=args.archive.parent) as tmp:
            archive = Path(tmp) / "results.jsonl"
            archive.write_text("".join(json.dumps(row) + "\n" for row in rows))
            archive.rename(args.archive)
    else:
        rows = [json.loads(line) for line in args.archive.read_text().splitlines()]
    report(rows)
