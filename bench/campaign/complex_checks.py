"""Deterministic differential tests generated from trusted fixture code only."""

import random
from types import SimpleNamespace


def cases(rng):
    def numbers(size, lo=0, hi=10):
        return [rng.randint(lo, hi) for _ in range(size)]

    size = rng.randrange(9)
    keys = [rng.choice("ABC") for _ in range(size)]
    amounts = numbers(size, 1)
    spans = list(zip(numbers(size, -6), numbers(size, -6)))
    lo, hi = sorted(numbers(2, -6))
    step, duration = numbers(2, 1, 5)
    moves = list(zip(keys, numbers(size, -6)))
    stock = dict(zip(keys, amounts))
    target = dict(zip("BCD", numbers(3)))
    orders = list(zip(keys, amounts))
    qty, count = numbers(2, 1, 9)
    total = rng.randrange(300)
    bp = rng.choice([0, 50, 3333, 5000, 10000])
    tiers = list(zip(numbers(size), numbers(size)))
    states = [rng.choice("xyz") for _ in keys]
    rows = list(zip(keys, numbers(size, -3, 3), states))
    allowed = [("x", "y"), ("y", "z")]
    codes = [rng.choice(["AB", "AC", "B"]) for _ in keys]
    rules = list(zip([rng.choice(["", "A", "AB", "C"]) for _ in keys], keys))
    offers = list(zip(keys, amounts, numbers(size)))
    limit = max(amounts, default=1) + rng.randrange(5)
    closed = numbers(size)
    events = list(zip(numbers(size, -3, 3), numbers(size, -6)))
    return {
        "merge": (spans,), "clip": (spans, lo, hi), "ticks": (spans, step), "longest": (spans,),
        "counts": (spans,), "running": (events,), "streak": (amounts,),
        "totals": ([(k, *span) for k, span in zip(keys, spans)],),
        "gaps": (spans, lo, hi), "covered": (spans,), "start": (spans, duration),
        "options": (spans, step, duration), "maximum": (spans,), "excess": (spans, size % 4),
        "overload": (spans, size % 3), "deficit": (events,),
        "balance": (moves,), "reserve": (stock, orders), "shortfall": (stock, target),
        "packages": (total, count), "portion": (total - 150, bp), "split": (total, count),
        "price": (qty, tiers), "discount": (total % 30, amounts), "latest": (rows,),
        "compress": (states,), "history": (rows,), "invalid": (states, allowed),
        "zones": ("AB", rules), "cheapest": (qty, offers), "loads": (amounts, limit),
        "arrival": (lo, size, closed), "reorder": (moves, target), "unfilled": (stock, orders),
        "boxes": (stock, count), "debt": (moves,), "invoice": (total, amounts, bp),
        "quote": (qty, tiers), "refunds": (total, count), "tax": (numbers(size, -10), bp),
        "pending": (rows, ["z"]), "changes": (rows,), "violations": (rows, allowed),
        "histogram": (rows,), "freight": (amounts, limit, offers), "buckets": (codes, rules),
        "schedule": (lo, amounts, closed), "unused": (amounts, limit),
    }


def differential(issues):
    # Only the in-memory, author-supplied reference functions are evaluated
    # here. Checks sent to the sandbox contain literal inputs and answers.
    reference = {}
    for issue in issues:
        exec(issue.original, reference)
        module = issue.path.split("/")[-1].split(".")[0]
        if module not in reference:
            reference[module] = SimpleNamespace()
        setattr(reference[module], issue.name, reference[issue.name])
    rng = random.Random(481632)
    examples = [cases(rng) for _ in range(16)]
    for issue in issues:
        expected = [(args, reference[issue.name](*args)) for args in (e[issue.name] for e in examples)]
        check = issue.boundary + f"\nfor args, expected in {expected!r}:\n    assert {issue.name}(*args) == expected"
        if issue.name == "reserve":
            check += "\nstock = {'A': 3}\nreserve(stock, [('A', 2)])\nassert stock == {'A': 3}"
        yield check
