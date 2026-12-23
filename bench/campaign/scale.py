"""Pinned, previously unused upstream trees with deterministic seeded regressions."""

from dataclasses import dataclass

from cases import Issue, Project


@dataclass(frozen=True)
class Seed(Issue):
    original: str = ""
    broken: str = ""
    boundary: str = ""


# Funcy's second accepts Iterable. A mapping iterates over keys in insertion
# order. nth on an iterator rejects negative offsets in the pinned reference.
FUNCY_EXTRA = {
    "second": "assert m.second({1:'first', 0:'last'}) == 0",
    "nth": """try: m.nth(-1, iter('ab'))
except ValueError: pass
else: raise AssertionError('expected ValueError')""",
}


def backlog(upstream, base, tests, rows):
    package = upstream.split("/")[-1]
    extra = FUNCY_EXTRA if package == "funcy" else {}
    issues = tuple(
        Seed(
            name, base, f"{package}/{module}.py", request, f"import {package} as m",
            "assert " + public, "assert " + hidden,
            original=original, broken=broken,
            boundary="assert " + boundary + ("\n" + extra[name] if name in extra else ""),
        )
        for module, name, original, broken, request, public, hidden, boundary in rows
    )
    return Project(upstream, base, tests, issues)


def substitute(repo, issue, *, restore=False):
    # Only the driver's private source export, never a worker checkout.
    path = repo / issue.path
    if path.resolve() != path or not path.is_file():
        raise ValueError(f"invalid seed path {path}")
    before, after = issue.original, issue.broken
    if restore:
        before, after = after, before
    body = path.read_text()
    if body.count(before) != 1:
        raise ValueError(f"ambiguous mutation for {issue.name} in {path}")
    path.write_text(body.replace(before, after))


SCALE = {
    "toolz": backlog(
        "pytoolz/toolz", "451af60dec590a6010e2babdbf391ea8f815122f",
        "toolz/tests/test_utils.py toolz/tests/test_signatures.py toolz/tests/test_recipes.py",
        [
            ("itertoolz", "stride", "islice(seq, 0, None, n)", "islice(seq, 1, None, n)",
             "Fix take_nth so iteration starts with the first item.",
             "list(m.take_nth(2, 'abc')) == ['a','c']", "list(m.take_nth(3, iter([9]))) == [9]",
             "list(m.take_nth(1, range(4))) == list(range(4))"),
            ("itertoolz", "prefix", "return itertools.islice(seq, n)\n", "return itertools.islice(seq, n + 1)\n",
             "Make take return at most n items without consuming an extra item.",
             "list(m.take(2, range(5))) == [0,1]", "not list(m.take(0, 'x'))",
             "(lambda it: (list(m.take(1,it)),next(it)))(iter('abc')) == (['a'],'b')"),
            ("itertoolz", "skip", "return itertools.islice(seq, n, None)", "return itertools.islice(seq, n + 1, None)",
             "Make drop skip exactly n elements lazily.",
             "list(m.drop(1, 'abc')) == ['b','c']", "list(m.drop(0, iter('x'))) == ['x']",
             "next(m.drop(4, range(5))) == 4"),
            ("dicttoolz", "values", "zip(d.keys(), map(func, d.values()))", "zip(d.keys(), map(func, d.keys()))",
             "Fix valmap to transform values while keeping keys and the requested factory.",
             "m.valmap(abs, {2:-7}) == {2:7}", "m.valmap(str, {0:False}) == {0:'False'}",
             "m.valmap(len, {'a':[1,2],'bb':[]}) == {'a':2,'bb':0}"),
            ("dicttoolz", "keys", "if predicate(k):", "if not predicate(k):",
             "Fix keyfilter to retain items whose keys pass the predicate.",
             "m.keyfilter(bool, {0:8,1:0}) == {1:0}", "m.keyfilter(str.islower, {'A':1}) == {}",
             "m.keyfilter(lambda k:k<2, {1:3,2:1}) == {1:3}"),
            ("dicttoolz", "default", "        return default\n", "        return None  # missing path\n",
             "Have get_in honor its default on missing paths while preserving strict mode.",
             "m.get_in(['x'], {}, 'fallback') == 'fallback'", "m.get_in([3], [], False) is False",
             "m.get_in(['a',1], {'a':[]}, 0) == 0"),
            ("functoolz", "swap", "return func(b, a)", "return func(a, b)",
             "Restore reversed positional arguments in flip, including curried use.",
             "m.flip(pow, 2, 3) == 9", "m.flip(str.startswith, 'a')('ab')",
             "m.flip(lambda x,y:(x,y))(False,None) == (None,False)"),
            ("functoolz", "compose", "return compose(*reversed(funcs))", "return compose(*funcs)",
             "Run compose_left functions from left to right.",
             "m.compose_left(abs, lambda x:x+2)(-3) == 5", "m.compose_left(str,len)(12) == 2",
             "m.compose_left(lambda x:x+2, abs, lambda x:x*3)(-5) == 9"),
        ],
    ),
    "funcy": backlog(
        "Suor/funcy", "5c7f52591297cc9534d9a1491db5943c46832325",
        'tests/test_types.py tests/test_objects.py tests/test_decorators.py tests/test_interface.py -k "not test_decorator_access_args"',
        [
            ("seqs", "previous", "chain([fill], b)", "chain([None], b)",
             "Respect the with_prev fill argument for the first pair.",
             "list(m.with_prev([1],5)) == [(1,5)]", "list(m.with_prev('ab','')) == [('a',''),('b','a')]",
             "next(m.with_prev(iter([0]), False))[1] is False"),
            ("seqs", "following", "chain(b, [fill])", "chain(b, [None])",
             "Respect the with_next fill argument for the last pair.",
             "list(m.with_next('ab','z')) == [('a','b'),('b','z')]", "list(m.with_next([1],0)) == [(1,0)]",
             "list(m.with_next(iter([2,3]),[]))[-1] == (3,[])"),
            ("seqs", "second", "return first(rest(seq))", "return first(seq)",
             "Return the second item in second, or None for short inputs.",
             "m.second('abc') == 'b'", "m.second(iter([7])) is None", "m.second([1,False]) is False"),
            ("seqs", "nth", "return next(islice(seq, n, None), None)", "return next(islice(seq, n + 1, None), None)",
             "Fix zero-based nth on iterators. Preserve sequence behavior and the missing sentinel.",
             "m.nth(1,iter('ab')) == 'b'", "m.nth(0,iter([False])) is False",
             "m.nth(2,(x for x in range(5))) == 2 and m.nth(5,iter([])) is None"),
            ("colls", "omit", "if k not in keys)", "if k in keys)",
             "Have omit remove only specified keys, preserving mapping type.",
             "m.omit({'x':1,'y':2},['x']) == {'y':2}", "m.omit({0:1},[]) == {0:1}",
             "m.omit({1:0,2:1},{2,3}) == {1:0}"),
            ("colls", "none", "return not any(pred, seq)", "return any(pred, seq)",
             "Return true from none only when no item passes.",
             "m.none([0,False])", "not m.none(bool,[0,1])", "m.none([]) and not m.none([True])"),
            ("colls", "one", "len(take(2, xfilter(pred, seq))) == 1", "len(take(2, xfilter(pred, seq))) >= 1",
             "Require exactly one passing item for one, stopping after the second match.",
             "not m.one([1,2])", "not m.one(bool,[0,1,0,2])",
             "not m.one(iter([True,True])) and m.one([0,1])"),
            ("strings", "prefix", "s[len(prefix):]", "s[len(prefix)+1:]",
             "Have cut_prefix strip only a matching prefix.",
             "m.cut_prefix('abc','a') == 'bc'", "m.cut_prefix('xx','') == 'xx'",
             "m.cut_prefix(b'xyz',b'xy') == b'z' and m.cut_prefix('xy','z') == 'xy'"),
            ("strings", "suffix", "if suffix and s.endswith(suffix)", "if s.endswith(suffix)",
             "Leave the input unchanged for an empty suffix in cut_suffix.",
             "m.cut_suffix('abc','') == 'abc'", "m.cut_suffix(b'x',b'') == b'x'",
             "m.cut_suffix('λ','') == 'λ' and m.cut_suffix('λz','z') == 'λ'"),
            ("funcs", "order", "return compose(*reversed(fs))", "return compose(*fs)",
             "Fix rcompose to apply functions from left to right.",
             "m.rcompose(abs,lambda x:x+1)(-3) == 4", "m.rcompose(str,len)(123) == 3",
             "m.rcompose(lambda x:x*3,abs,lambda x:x+1)(-4) == 13"),
            ("funcs", "negate", "return compose(__not__, pred)", "return compose(bool, pred)",
             "Have complement negate the predicate for all inputs.",
             "m.complement(bool)(0)", "not m.complement(len)('a')",
             "m.complement(lambda a,b:a==b)(0,1) is True"),
            ("funcs", "constant", "return lambda *a, **kw: x", "return lambda *a, **kw: a[0] if a else x",
             "Have constantly ignore all supplied arguments and preserve object identity.",
             "m.constantly(7)(4) == 7", "m.constantly(False)(1, y=0) is False",
             "(lambda o:m.constantly(o)(None) is o)([])"),
        ],
    ),
}
