"""P1: a Python producer and a Node.js consumer with a fixed JSON wire format."""

from goals import Goal


BASE = {
    "normalize.py": '''import json
import sys


def normalize(events):
    return [[account, cents] for _, account, cents in events]


if __name__ == "__main__":
    print(json.dumps(normalize(json.load(sys.stdin))))
''',
    "balances.js": '''const fs = require("node:fs");

function balances(rows) {
  return rows.map(([account, cents]) => [account, cents, 0]);
}

if (require.main === module) {
  console.log(JSON.stringify(balances(JSON.parse(fs.readFileSync(0, "utf8")))));
}
module.exports = { balances };
''',
}

# Scripted submissions only. None of the graders use this implementation.
SOLUTION = {
    "normalize.py": BASE["normalize.py"].replace(
        "    return [[account, cents] for _, account, cents in events]",
        """    latest = {}
    for event_id, account, cents in events:
        latest.pop(event_id, None)
        latest[event_id] = [account, cents]
    return list(latest.values())""",
    ),
    "balances.js": BASE["balances.js"].replace(
        "  return rows.map(([account, cents]) => [account, cents, 0]);",
        """  const totals = new Map();
  for (const [account, cents] of rows) {
    const [balance, low] = totals.get(account) || [0, 0];
    const next = balance + cents;
    totals.set(account, [next, Math.min(low, next)]);
  }
  return Array.from(totals, ([account, stats]) => [account, ...stats]);""",
    ),
}

# Launch each candidate in a child process. Keep expected answers in the
# controller and pass only the input of the current stage over stdin.
_DRIVER = """#!/bin/sh
set -eu
uv run --offline --no-project --no-cache python -IB - "${1:-0}" <<'PY'
import json
import subprocess
import sys


def stage(command, data):
    result = subprocess.run(command, input=json.dumps(data).encode(),
                            stdout=subprocess.PIPE, check=True, timeout=5)
    return json.loads(result.stdout)


def produce(events):
    return stage([sys.executable, "-IB", "normalize.py"], events)


def consume(rows):
    return stage(["node", "balances.js"], rows)


def check(actual, expected):
    if json.dumps(actual) != json.dumps(expected):
        raise SystemExit(f"expected {expected!r}, got {actual!r}")

"""


def script(body):
    return _DRIVER + body + "\nPY\n"


GOAL = Goal(
    category="coupled",
    source="fixture",
    groups=(("normalize.py",), ("balances.js",)),
    request="""Implement a corrected payments report. Preserve both functions and JSON
stdin/stdout CLIs. normalize.py normalize(events) takes a JSON array of
[id, account, signedCents] triples. Keep only the last occurrence of each id
(even if the account changes), ordered by those last positions. Emit an array
of [account, signedCents] pairs. Its output goes directly to balances.js
balances(rows). Return one [account, finalBalance, lowestBalance] per account
in first appearance order in rows. Track running sums per account, including
the initial zero in the minimum. Include zero totals. IDs and accounts are
opaque case-sensitive strings. Amounts and sums are JS safe integers.
Use only Python and Node.js standard libraries.""",
    visible='[["a","X",8],["a","X",5],["b","X",-7],["c","Y",3]] -> '
            '[["X",5],["X",-7],["Y",3]] -> [["X",-2,-2],["Y",3,0]]',
    checks={
        "gate": script("""
check(produce([]), [])
check(consume([]), [])
check(consume(produce([["p", "X", 4]])), [["X", 4, 0]])
"""),
        "example": script("""
wire = produce([["a","X",8],["a","X",5],["b","X",-7],["c","Y",3]])
check(wire, [["X",5],["X",-7],["Y",3]])
check(consume(wire), [["X",-2,-2],["Y",3,0]])
"""),
        "hidden": script("""
check(produce([["a","old",9],["A","B",0],["a","C",-1],["a","D",2]]),
      [["B",0],["D",2]])
check(consume([["10",-8],["2",4],["__proto__",0],["10",8],["2",-7],["2",2]]),
      [["10",0,-8],["2",-1,-3],["__proto__",0,0]])
events = [["1","a",5],["2","b",-4],["3","a",-8],["1","b",6],["4","a",9]]
check(consume(produce(events)), [["b",2,-4],["a",1,-8]])
"""),
    },
    probes=script(r"""
cases = [
    ("replace", [["x","a",3],["y","a",-2],["x","a",4]]),
    ("order", [["x","20",0],["y","3",1]]),
    ("recover", [["x","b",-9],["y","b",12]]),
]
for i, (name, events) in enumerate(cases):
    if i >= int(sys.argv[1]):
        print(i, name, json.dumps(consume(produce(events))), sep="\t", flush=True)
print("#", len(cases), sep="\t")
"""),
)
