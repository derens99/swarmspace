"""Data-only domains and public behavior checks for the 20-task Luna study."""
from itertools import islice
import json
import math
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from urllib.parse import quote_plus

from challenge_probe import folds, streams, traceback


def compare(actual, expected):
    return "ok" if actual == expected else f"{actual!r} expected {expected!r}"


def backoff(start, delta, count, wrapper, grow):
    from boltons.iterutils import backoff, backoff_iter
    start += 1
    stop = start + delta
    n = count - 1 if count else None
    fn = backoff if wrapper else backoff_iter
    try:
        actual = list(islice(fn(start, stop, count=n, factor=1 + grow), 20))
    except ValueError:
        if n is None and not grow and delta:
            return "ok"
        raise
    if n is None:
        if not grow and delta:
            return "expected ValueError"
        n = 1 + math.ceil(math.log2(stop / start))
    return compare(actual, [min(stop, start * (1 + grow)**i) for i in range(n)])


def plurals(word, case, count):
    from boltons.strutils import cardinalize, pluralize
    singular, plural = (("box", "boxes"), ("fox", "foxes"), ("tax", "taxes"),
                        ("wax", "waxes"), ("ox", "oxen"), ("child", "children"),
                        ("cat", "cats"), ("bus", "buses"))[word]
    fmt = (str.lower, str.title, str.upper)[case]
    noun = fmt(singular)
    return compare((pluralize(noun), cardinalize(noun, count)),
                   (fmt(plural), noun if count == 1 else fmt(plural)))


def pearson(skew, kurt, precision):
    from boltons.statsutils import Stats
    s = Stats([1])
    s._pearson_precision = p = precision + 1
    s.skewness = x = (skew - 6) / 4
    s.kurtosis = y = 2 + kurt / 8
    if x == 0:
        expected = 0 if y == 3 else 2 if y < 3 else 7
    elif 2*y == 3*x*x + 6:
        expected = 3
    else:
        divisor = 4 * (4*y - 3*x*x) * (2*y - 3*x*x - 6)
        k = (x*(y + 3))**2 / divisor
        expected = 1 if k < 0 else 5 if round(k, p) == 1 else 4 if k < 1 else 6
    return compare(s.pearson_type, expected)


def tables(width, kind, show, short):
    from boltons.tableutils import Table
    headings = [None, [], list(range(width)), ["H"] * width, ["H"] * max(0, width-1)][kind]
    row = [str(i+1) for i in range(width)]
    rows = [row[:], row[:width-short if width else 0]]
    table = Table([r[:] for r in rows], headers=headings)
    lines = table.to_text(with_headers=bool(show)).splitlines()
    if not width:
        return compare("".join(lines).strip(), "")
    if headings and show:
        if len(lines) < 2 or "-" not in lines[1]:
            return "missing heading or rule"
        labels = [v.strip() for v in lines[0].split("|")]
        if labels[:len(headings)] != list(map(str, headings)) or len(labels) != width:
            return f"incorrect headers {labels}"
        lines = lines[2:]
    actual = [[v.strip() for v in line.split("|")] for line in lines]
    if len(actual) != len(rows):
        return f"extra separator or missing rows {actual}"
    for cells, requested in zip(actual, rows):
        if len(cells) != width or cells[:len(requested)] != requested:
            return f"unexpected cells {cells}, expected {requested} padded to {width}"
    return "ok"


def ranges(a, b, stride, lazy):
    from boltons.iterutils import frange, xfrange
    start, stop = (a-6)/2, (b-6)/2
    step = (-2, -.5, -.1, 0, .1, .25, 1, 2)[stride]
    try:
        values = list(islice((xfrange if lazy else frange)(start, stop, step), 65))
    except ValueError:
        if not step:
            return "ok"
        raise
    if not step:
        return "zero step accepted"
    expected = [start + i*step for i in range(math.ceil((stop-start)/step))]
    if len(values) == len(expected) and all(math.isclose(x, y, rel_tol=1e-12, abs_tol=1e-12)
                                           for x, y in zip(values, expected)):
        return "ok"
    return compare(values, expected)


def width(bits, index):
    from boltons.mathutils import Bits
    limit = 1 << (bits+1)
    value = (-1, 0, limit//2, limit-1, limit, limit+1, 2*limit)[index]
    try:
        result = Bits(value, bits+1)
    except ValueError:
        if value < 0 or value >= limit:
            return "ok"
        raise
    if not 0 <= value < limit:
        return f"{value} accepted in {bits+1} bits"
    return compare((result.as_int(), len(result)), (value, bits+1))


def complements(a, b, op):
    import operator
    from boltons.setutils import complement
    left, right = ({i for i in range(6) if n >> i & 1} for n in (a, b))
    fn = (operator.lt, operator.le, operator.gt, operator.ge)[op]
    return compare(fn(complement(left), complement(right)), fn(right, left))


def slices(length, start, stop, step):
    from boltons.listutils import BarrelList
    bounds = [None, -99, -5, -1, 0, 1, 5, 99]
    key = slice(bounds[start], bounds[stop], (None, -3, -1, 0, 1, 2)[step])
    values = list(range(length))
    try:
        result = list(BarrelList(values)[key])
    except ValueError:
        if key.step == 0:
            return "ok"
        raise
    return compare(result, values[key])


def decoding(codec, left, right, repeat):
    from boltons.urlutils import parse_qsl
    encoding = ("latin1", "utf-8", "cp1252")[codec]
    words = ["ü", "a b", "a+b", "x&y", "Àé", "ß", "ÿ"]
    k, v = words[left], words[right]
    pair = "=".join(quote_plus(x, encoding=encoding) for x in (k, v))
    return compare(parse_qsl("&".join([pair]*(repeat+1)), encoding=encoding), [(k,v)]*(repeat+1))


def multimap(module, n, source, prior):
    from boltons import dictutils, urlutils
    d = (dictutils, urlutils)[module].OrderedMultiDict()
    pairs = [("k", -1), ("other", 10)] if prior else []
    for pair in pairs:
        d.add(*pair)
    values = [i % 3 for i in range(n)]
    d.addlist("k", (iter(values), (v for v in values), values)[source])
    pairs.extend(("k", v) for v in values)
    return compare((list(d.iteritems(multi=True)), d.getlist("k", []), "k" in d),
                   (pairs, [v for k,v in pairs if k=="k"], any(k=="k" for k,v in pairs)))


def names(factory, missing, position):
    from boltons.namedutils import namedlist, namedtuple
    fields = ["f"+str(i) for i in range(6)]
    if missing == 2:
        fields[position] = ""
    try:
        cls = (namedtuple, namedlist)[factory]("" if missing == 1 else "Record", fields)
    except ValueError:
        if missing:
            return "ok"
        raise
    if missing:
        return "empty name accepted"
    return compare(list(cls(*range(6))), list(range(6)))


def guid(size):
    from boltons.iterutils import GUIDerator
    try:
        value = next(GUIDerator(size=size))
    except ValueError as exc:
        if not 20 <= size <= 36 and "20 <= size <= 36" in str(exc):
            return "ok"
        raise
    return compare(len(value), size) if 20 <= size <= 36 else "invalid size accepted"


def indexing(length, mask, index):
    from boltons.mathutils import Bits
    digits = format(mask % (1 << (length+1)), f"0{length+1}b")
    key = index-16
    try:
        value = Bits(digits)[key]
    except IndexError:
        if not -len(digits) <= key < len(digits):
            return "ok"
        raise
    if not -len(digits) <= key < len(digits):
        return f"accepted index {key} for {len(digits)} bits"
    return compare(value, digits[key]=="1")


def updates(n, m, tuples, gen):
    from boltons.setutils import IndexedSet
    def values(count, start):
        return [((i%7, i%5) if tuples else i%7) for i in range(start, start+count)]
    a, b = values(n, 0), values(m, 2)
    s = IndexedSet(a[:1])
    s.update(*(map(iter, (a,b)) if gen else (a,b)))
    return compare(list(s), list(dict.fromkeys(a+b)))


def histogram(level, extra, n):
    from boltons.statsutils import Stats
    data = [level-4]*(20+n)
    if extra:
        data.extend([level-7, level+1])
    stats = Stats(data)
    return compare((stats.get_histogram_counts(), bool(stats.format_histogram().strip())),
                   ([(float(min(data)), len(data))], True))


def causes(kind, handler, message):
    from boltons.excutils import ExceptionCauseMixin
    class Wrapped(ExceptionCauseMixin, Exception):
        pass
    exc = (KeyError, RuntimeError, ValueError, TypeError)[kind]("original")
    args = ("context",) if message else ()
    if handler:
        try:
            raise exc
        except Exception as e:
            wrapped = Wrapped(e, *args)
    else:
        wrapped = Wrapped(exc, *args)
    result = str(wrapped)
    return "ok" if type(exc).__name__ in result and "original" in result else result


def rotation(extension, keep, count, use_path):
    from boltons.fileutils import rotate_file
    suffix = ("", ".log", ".txt")[extension]
    with TemporaryDirectory() as root:
        file = Path(root)/("sample"+suffix)
        for i in range(count+1):
            file.write_text(str(i))
            rotate_file(file if use_path else str(file), keep=keep+1)
        expected = {f"sample.{i+1}{suffix}": str(count-i) for i in range(min(count, keep)+1)}
        return compare({p.name:p.read_text() for p in sorted(Path(root).iterdir())}, expected)


PROBES = [backoff, plurals, traceback, pearson, folds, tables, ranges, width, complements,
          slices, decoding, multimap, names, guid, indexing, updates, histogram, streams,
          causes, rotation]


if __name__ == "__main__":
    probe = PROBES[int(sys.argv[1])-1]
    for case in json.load(sys.stdin):
        try:
            result = probe(*case)
        except Exception as error:
            result = f"{type(error).__name__}: {error}"
        print(json.dumps([case, "ok", result[:480]], ensure_ascii=False))
