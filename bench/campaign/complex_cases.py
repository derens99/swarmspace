"""Fresh synthetic Python feature backlogs. Each row fixes a public contract,
a reference implementation and three separately authored input/output pairs.
"""

import hashlib
import json
import textwrap
from dataclasses import dataclass, replace

from cases import Project
from scale import Seed


@dataclass(frozen=True)
class Fixture(Project):
    files: dict
    integration: str


def fixture(name, modules, integration):
    files = {
        f"{name}/__init__.py": "def version():\n    return (1, 0)\n",
        "test_api.py": f"from {name} import version\n\ndef test_version():\n    assert version() == (1, 0)\n",
    }
    issues = []
    for module, parent, rows in modules:
        path = f"{name}/{module}.py"
        source = f"from . import {parent}\n" if parent else ""
        needs = tuple(i.name for i in issues if i.path == f"{name}/{parent}.py")
        for signature, spec, implementation, *examples in rows:
            func = signature.split("(")[0]
            header = f"def {signature}:\n"
            original = header + textwrap.indent(implementation, "    ") + "\n"
            broken = header + "    raise NotImplementedError\n"
            source += f"\n\n# {spec}\n" + original
            public, hidden, boundary = [
                f"assert {func}({args}) == {expected!r}" for args, expected in examples
            ]
            issues.append(Seed(
                func, "", path, f"Implement {signature}. {spec}", f"from {name}.{module} import {func}",
                public, hidden, needs, original, broken, boundary,
            ))
        files[path] = source
    base = hashlib.sha256(json.dumps(files, sort_keys=True).encode()).hexdigest()
    return Fixture("fixture/" + name, base, "test_api.py",
                   tuple(replace(i, revision=base) for i in issues), files, integration)


SLOTS = ("slots", None, [
    ("merge(spans)", "Sort and union half-open integer spans, merging touches. Drop empty or inverted spans. Return tuples in a list.",
     """out = []
for a,b in sorted(spans):
    if a >= b: continue
    if out and a <= out[-1][1]: out[-1] = (out[-1][0], max(out[-1][1], b))
    else: out.append((a,b))
return out""",
     ("[(5,7),(2,5)]", [(2,7)]), ("[(1,9),(3,4),(10,10),(12,11)]", [(1,9)]), ("[(-5,-2),(0,1),(-4,-1)]", [(-5,-1),(0,1)])),
    ("clip(spans, lo, hi)", "Intersect each half-open span with [lo,hi), omit empty results. Keep order and duplicates, return list of tuples.",
     "return [(max(a,lo),min(b,hi)) for a,b in spans if max(a,lo)<min(b,hi)]",
     ("[(0,4),(5,8)],2,6", [(2,4),(5,6)]), ("[(2,4),(2,4),(1,2)],2,3", [(2,3),(2,3)]), ("[(1,9)],5,3", [])),
    ("ticks(spans, step)", "List sorted unique integer multiples of positive step inside any half-open span.",
     "return sorted({t for a,b in spans for t in range(a,b) if t%step==0})",
     ("[(2,9)],3", [3,6]), ("[(-5,3),(0,6)],2", [-4,-2,0,2,4]), ("[(3,3),(8,10),(0,2)],4", [0,8])),
    ("longest(spans)", "Return the longest positive input span as a tuple, earliest start wins ties. None if absent.",
     "return min(((a,b) for a,b in spans if b>a), key=lambda p:(p[0]-p[1],p[0]), default=None)",
     ("[(0,1),(2,6)]", (2,6)), ("[(7,9),(-1,1)]", (-1,1)), ("[(3,3),(2,1)]", None)),
])

LOAD = ("load", None, [
    ("counts(jobs)", "Map occupied integer ticks to simultaneous job count for half-open (start,end) jobs, counting duplicates.",
     """out = {}
for a,b in jobs:
    for t in range(a,b): out[t] = out.get(t,0)+1
return out""",
     ("[(1,3),(2,4)]", {1:1,2:2,3:1}), ("[(-1,1),(-1,1)]", {-1:2,0:2}), ("[(1,1),(4,2)]", {})),
    ("running(events)", "Sum (tick,delta) events per tick then return sorted list of (tick,cumulative total) for all distinct ticks.",
     """out = []
total = 0
for t in sorted({t for t,d in events}):
    total += sum(d for k,d in events if k==t)
    out.append((t,total))
return out""",
     ("[(3,-2),(1,3)]", [(1,3),(3,1)]), ("[(1,2),(1,-2),(0,-1)]", [(0,-1),(1,-1)]), ("[]", [])),
    ("streak(times)", "Longest consecutive run length of distinct integer ticks, zero if empty.",
     """best = size = 0
prev = None
for t in sorted(set(times)):
    size = size+1 if prev == t-1 else 1
    best = max(best,size)
    prev = t
return best""",
     ("[4,2,3,8]", 3), ("[-1,0,0,2,4,5]", 2), ("[]", 0)),
    ("totals(rows)", "Sum positive durations per owner for (owner,start,end), counting overlaps twice, omit owners with no positive durations.",
     """out = {}
for k,a,b in rows:
    if b>a: out[k] = out.get(k,0)+b-a
return out""",
     ("[('a',1,4),('a',2,5)]", {"a":6}), ("[('b',3,2),('c',0,0)]", {}), ("[('a',-2,0),('b',1,2)]", {"a":2,"b":1})),
])

FREE = ("free", "slots", [
    ("gaps(busy, lo, hi)", "Using slots, return sorted maximal free half-open spans (tuples) in [lo,hi) after removing busy spans.",
     """out = []
for a,b in slots.merge(slots.clip(busy,lo,hi)):
    if a>lo: out.append((lo,a))
    lo=b
if lo<hi: out.append((lo,hi))
return out""",
     ("[(1,3)],0,5", [(0,1),(3,5)]), ("[(3,8),(-2,2),(1,4)],0,6", []), ("[],1,3", [(1,3)])),
    ("covered(spans)", "Using slots.merge, count distinct integer ticks covered by half-open spans.",
     "return sum(b-a for a,b in slots.merge(spans))",
     ("[(1,4),(2,5)]", 4), ("[(-4,0),(1,3),(3,1)]", 6), ("[]", 0)),
    ("start(spans, duration)", "Using slots.merge, earliest start for a positive duration in the union, else None.",
     "return next((a for a,b in slots.merge(spans) if b-a>=duration),None)",
     ("[(1,3),(4,8)],3", 4), ("[(2,4),(0,2)],4", 0), ("[],1", None)),
    ("options(spans, step, duration)", "Using slots, list all sorted unique multiples of step where a positive duration fits fully inside the union. Step positive.",
     "return slots.ticks([(a,b-duration+1) for a,b in slots.merge(spans)], step)",
     ("[(1,7)],2,3", [2,4]), ("[(-3,1),(1,4)],2,4", [-2,0]), ("[(1,2)],1,2", [])),
])

PEAK = ("peak", "load", [
    ("maximum(jobs)", "Using load.counts for half-open jobs, return earliest (tick,count) of maximum occupancy or None.",
     "return min(load.counts(jobs).items(), key=lambda p:(-p[1],p[0]), default=None)",
     ("[(1,3),(2,5)]", (2,2)), ("[(4,6),(-2,0)]", (-2,1)), ("[]", None)),
    ("excess(jobs, limit)", "Using load.counts sum excess occupancy above nonnegative limit across ticks.",
     "return sum(max(0,n-limit) for n in load.counts(jobs).values())",
     ("[(0,3),(1,5)],1", 2), ("[(1,4)]*3,1", 6), ("[(0,3)],4", 0)),
    ("overload(jobs, limit)", "Using load functions return longest consecutive run length strictly above nonnegative limit.",
     "return load.streak([t for t,n in load.counts(jobs).items() if n>limit])",
     ("[(0,3),(1,5)],1", 2), ("[(0,1),(4,6)],0", 2), ("[(0,2)],1", 0)),
    ("deficit(events)", "Using load.running, return first tick with negative cumulative total or None.",
     "return next((t for t,n in load.running(events) if n<0),None)",
     ("[(1,2),(3,-3)]", 3), ("[(1,-1),(1,1)]", None), ("[(0,-1),(-1,0)]", 0)),
])

CALENDAR = fixture("booking", [SLOTS, LOAD, FREE, PEAK], """
from booking import free, peak, load
jobs = [(0,4),(3,6),(8,9)]
assert free.options(free.gaps(jobs,-2,12),2,2) == [-2,6,10]
assert peak.maximum(jobs) == (3,2)
assert sum(load.counts(jobs).values()) == free.covered(jobs)+peak.excess(jobs,1)
""")

STOCK = ("stock", None, [
    ("balance(moves)", "Sum signed (sku,delta) pairs per sku including zero balances.",
     """out = {}
for k,n in moves: out[k] = out.get(k,0)+n
return out""",
     ("[('a',3),('a',-1)]", {"a":2}), ("[('b',-2),('b',2),('a',-1)]", {"a":-1,"b":0}), ("[]", {})),
    ("reserve(available, orders)", "Greedily fill positive (sku,qty) orders in order, allowing partial fills. Return list of filled quantities including zeros. Missing stock is zero. Copy stock first.",
     """left = available.copy()
out = []
for k,n in orders:
    q = min(n,left.get(k,0))
    left[k] = left.get(k,0)-q
    out.append(q)
return out""",
     ("{'a':4},[('a',3),('a',3)]", [3,1]), ("{},[('b',1)]", [0]), ("{'b':2},[('b',2),('b',1),('a',1)]", [2,0,0])),
    ("shortfall(available, target)", "Return positive target minus available quantities by sku, default available zero. Ignore skus outside target.",
     "return {k:n-available.get(k,0) for k,n in target.items() if n>available.get(k,0)}",
     ("{'a':1},{'a':3}", {"a":2}), ("{'a':3,'x':0},{'a':3,'b':1}", {"b":1}), ("{'a':-2},{'a':0}", {"a":2})),
    ("packages(qty, size)", "Split nonnegative qty into list of full packages of positive size followed by remainder only if nonzero.",
     "return [size]*(qty//size)+([qty%size] if qty%size else [])",
     ("7,3", [3,3,1]), ("6,3", [3,3]), ("0,1", [])),
])

MONEY = ("money", None, [
    ("portion(cents, bp)", "Round cents times nonnegative basis points / 10000 to nearest integer, ties away from zero. Exact for large signed cents.",
     "return (-1 if cents<0 else 1)*((abs(cents)*bp+5000)//10000)",
     ("5,5000", 3), ("-25,1000", -3), ("10000000000000001,5000", 5000000000000001)),
    ("split(total, n)", "Distribute nonnegative total evenly in a list of n positive-count shares. Earlier shares receive remainder pennies first.",
     "return [total//n+int(i<total%n) for i in range(n)]",
     ("8,3", [3,3,2]), ("1,4", [1,0,0,0]), ("0,2", [0,0])),
    ("price(qty, tiers)", "Return unit price at largest minimum <= qty from unsorted (minimum,price) tiers. Last wins ties, None if absent.",
     """prices = dict(tiers)
return prices.get(max((q for q in prices if q<=qty), default=None))""",
     ("6,[(5,3),(0,4)]", 3), ("5,[(5,0),(5,7),(6,2)]", 7), ("0,[(1,3)]", None)),
    ("discount(cents, coupons)", "Apply positive fixed coupons to nonnegative cents in order. Return (remaining cents, number of coupons used), stop when zero.",
     """used=0
for c in coupons:
    if not cents: break
    cents=max(0,cents-c)
    used+=1
return cents,used""",
     ("5,[2,4,1]", (0,2)), ("0,[2]", (0,0)), ("5,[1,1]", (3,2))),
])

EVENTS = ("events", None, [
    ("latest(rows)", "Map each id to state of its greatest timestamp in (id,time,state) rows. Last input wins ties.",
     """best={}
for k,t,s in rows:
    if k not in best or t>=best[k][0]: best[k]=(t,s)
return {k:v[1] for k,v in best.items()}""",
     ("[(1,3,'b'),(1,1,'a')]", {1:"b"}), ("[(0,0,'a'),(0,0,'c')]", {0:"c"}), ("[(1,-2,'a'),(2,-5,'b')]", {1:"a",2:"b"})),
    ("compress(states)", "List states with adjacent duplicates collapsed. Include falsy states.",
     """out=[]
for s in states:
    if not out or s!=out[-1]: out.append(s)
return out""",
     ("'aabba'", ["a","b","a"]), ("[None,None,0,None]", [None,0,None]), ("[]", [])),
    ("history(rows)", "Group (id,time,state) rows by id into lists of states ordered by ascending time, stable for ties.",
     """out={}
for k,t,s in sorted(rows,key=lambda r:r[1]): out.setdefault(k,[]).append(s)
return out""",
     ("[(1,2,'b'),(1,1,'a')]", {1:["a","b"]}), ("[(2,0,'z'),(2,0,'a'),(1,1,'x')]", {2:["z","a"],1:["x"]}), ("[]", {})),
    ("invalid(states, allowed)", "Return zero-based destination index of first adjacent transition absent from allowed pairs, else None.",
     "return next((i for i,pair in enumerate(zip(states,states[1:]),1) if pair not in allowed),None)",
     ("'abc',[('a','b')]", 2), ("'aa',[]", 1), ("'ab',[('a','b')]", None)),
])

ROUTES = ("routes", None, [
    ("zones(postcode, rules)", "Return zone of longest matching prefix from (prefix,zone) rules, first wins ties, None if absent.",
     "return max(((p,z) for p,z in rules if postcode.startswith(p)), key=lambda v:len(v[0]), default=('',None))[1]",
     ("'123',[('1','a'),('12','b')]", "b"), ("'1',[('','a'),('','b')]", "a"), ("'abc',[('bc','x')]", None)),
    ("cheapest(weight, offers)", "Return (carrier,cost) of cheapest eligible (carrier,max_weight,cost), weight <= max, lexicographically smaller carrier wins ties. None if absent.",
     "return min(((c,p) for c,m,p in offers if m>=weight),key=lambda v:(v[1],v[0]),default=None)",
     ("3,[('a',2,1),('b',4,2)]", ("b",2)), ("2,[('b',2,1),('a',2,1)]", ("a",1)), ("5,[]", None)),
    ("loads(weights, limit)", "Return list of sum weights in sequential loads, starting new load only if next item would exceed limit. All weights positive and individually fit.",
     """out=[]
for w in weights:
    if out and out[-1]+w<=limit: out[-1]+=w
    else: out.append(w)
return out""",
     ("[2,3,1],5", [5,1]), ("[2,4,1],5", [2,5]), ("[],1", [])),
    ("arrival(day, count, closed)", "Advance count open days from integer day, excluding start and skipping closed day numbers. Zero returns day unchanged.",
     """while count:
    day+=1
    if day not in closed: count-=1
return day""",
     ("1,2,[2]", 4), ("3,0,[3]", 3), ("-1,1,[0,1]", 2)),
])

SUPPLY = ("supply", "stock", [
    ("reorder(moves, target)", "Using stock.balance and stock.shortfall, return positive replenishment quantities by sku.",
     "return stock.shortfall(stock.balance(moves),target)",
     ("[('a',2)],{'a':5}", {"a":3}), ("[('a',-2)],{'a':1,'b':2}", {"a":3,"b":2}), ("[],{}", {})),
    ("unfilled(available, orders)", "Use stock.reserve, return indices (zero based) of orders not fully filled, in order.",
     "return [i for i,q in enumerate(stock.reserve(available,orders)) if q<orders[i][1]]",
     ("{'a':3},[('a',4)]", [0]), ("{'a':3},[('a',3),('a',1),('b',2)]", [1,2]), ("{},[]", [])),
    ("boxes(quantities, size)", "Total packages required, each sku packed separately via stock.packages. quantities maps sku to nonnegative units.",
     "return sum(len(stock.packages(n,size)) for n in quantities.values())",
     ("{'a':4,'b':1},3", 3), ("{'a':0,'b':6},3", 2), ("{},1", 0)),
    ("debt(moves)", "Using stock.balance return list of overdrawn skus sorted by largest debt first then sku ascending.",
     "return [k for k,n in sorted(stock.balance(moves).items(),key=lambda p:(p[1],p[0])) if n<0]",
     ("[('a',-1),('b',-2)]", ["b","a"]), ("[('b',-1),('a',-1),('c',0)]", ["a","b"]), ("[('a',-1),('a',1)]", [])),
])

BILL = ("bill", "money", [
    ("invoice(cents, coupons, bp)", "Use money.discount then add tax via money.portion on remaining cents. Return final total.",
     "n = money.discount(cents,coupons)[0]\nreturn n+money.portion(n,bp)",
     ("20,[5],1000", 17), ("5,[10],5000", 0), ("50,[],100", 51)),
    ("quote(qty, tiers)", "Using money.price, return qty times applicable unit price or None for missing price.",
     "p=money.price(qty,tiers)\nreturn None if p is None else p*qty",
     ("3,[(1,2)]", 6), ("1,[(1,0)]", 0), ("0,[]", None)),
    ("refunds(total, n)", "Use money.split to return negative shares reversing the nonnegative total, preserving share order.",
     "return [-x for x in money.split(total,n)]",
     ("5,2", [-3,-2]), ("1,3", [-1,0,0]), ("0,1", [0])),
    ("tax(lines, bp)", "Sum tax portions rounded independently per signed line using money.portion.",
     "return sum(money.portion(x,bp) for x in lines)",
     ("[5,5],1000", 2), ("[-5,4],1000", -1), ("[],5000", 0)),
])

AUDIT = ("audit", "events", [
    ("pending(rows, terminal)", "Use events.latest, return sorted ids whose current state is absent from terminal states.",
     "return sorted(k for k,s in events.latest(rows).items() if s not in terminal)",
     ("[(1,2,'a'),(2,3,'z')],['z']", [1]), ("[(2,1,'z'),(2,1,'a'),(0,0,'b')],['z']", [0,2]), ("[],[]", [])),
    ("changes(rows)", "Using events.history and compress return number of actual state changes per id, excluding initial state.",
     "return {k:len(events.compress(v))-1 for k,v in events.history(rows).items()}",
     ("[(1,1,'a'),(1,2,'b')]", {1:1}), ("[(0,2,'b'),(0,1,'a'),(0,3,'a')]", {0:2}), ("[(1,1,'a'),(1,1,'a')]", {1:0})),
    ("violations(rows, allowed)", "Using events.history and invalid, map only offending ids to first invalid destination index within their own uncompressed timeline.",
     "return {k:i for k,v in events.history(rows).items() if (i:=events.invalid(v,allowed)) is not None}",
     ("[(1,1,'a'),(1,2,'b')],[]", {1:1}), ("[(0,2,'b'),(0,1,'a'),(0,3,'b')],[('a','b')]", {0:2}), ("[(1,0,'a')],[]", {})),
    ("histogram(rows)", "Using events.latest return counts of ids grouped by current state.",
     """out={}
for s in events.latest(rows).values(): out[s]=out.get(s,0)+1
return out""",
     ("[(1,0,'a'),(2,1,'a')]", {"a":2}), ("[(1,2,'a'),(1,1,'b')]", {"a":1}), ("[]", {})),
])

SHIP = ("ship", "routes", [
    ("freight(weights, limit, offers)", "Via routes.loads and cheapest sum the cheapest price for each load, or None if any has no carrier.",
     """total=0
for w in routes.loads(weights,limit):
    offer=routes.cheapest(w,offers)
    if offer is None: return None
    total+=offer[1]
return total""",
     ("[2,2,1],4,[('a',4,3)]", 6), ("[1,4],4,[('a',2,1)]", None), ("[],5,[]", 0)),
    ("buckets(codes, rules)", "Use routes.zones to group postcodes by zone, preserving duplicates and order in lists. Include None zone.",
     """out={}
for c in codes: out.setdefault(routes.zones(c,rules),[]).append(c)
return out""",
     ("['1','2'],[('1','x')]", {"x":["1"],None:["2"]}), ("['2','1','2'],[('','x')]", {"x":["2","1","2"]}), ("[],[]", {})),
    ("schedule(day, counts, closed)", "Use routes.arrival to list successive delivery days, each count measured from the previous delivery, starting at day.",
     """out=[]
for n in counts:
    day=routes.arrival(day,n,closed)
    out.append(day)
return out""",
     ("0,[1,2],[2]", [1,4]), ("1,[0,1,0],[1,2]", [1,3,3]), ("1,[],[]", [])),
    ("unused(weights, limit)", "Via routes.loads list leftover capacity per sequential load, including zeros.",
     "return [limit-w for w in routes.loads(weights,limit)]",
     ("[1,2,4],4", [1,0]), ("[1,4,3],4", [3,0,1]), ("[],1", [])),
])

ORDERS = fixture("orders", [STOCK, MONEY, EVENTS, ROUTES, SUPPLY, BILL, AUDIT, SHIP], """
from orders import stock, supply, bill, audit, ship
filled = stock.reserve({'A':7}, [('A',4),('A',6)])
assert filled == [4,3]
assert supply.boxes({'A':sum(filled)},4) == 2
cost = ship.freight(filled,4,[('a',4,5)])
assert bill.invoice(bill.quote(sum(filled), [(1,4),(5,3)])+cost,[1],1000) == 33
assert audit.changes([(1,0,'new'),(1,2,'sent'),(1,1,'new')]) == {1:1}
""")
COMPLEX = {"booking": CALENDAR, "orders": ORDERS}
