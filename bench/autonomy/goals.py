"""Goals for the three-arm ablation (see ablation.md).

LIVE holds the scored goals. DRY holds two fixture goals for the scripted dry
run; they are never scored.
"""
from dataclasses import dataclass, field, replace
from pathlib import Path

CATEGORIES = ("separable", "coupled")
KINDS = ("gate", "example", "hidden")


@dataclass(frozen=True)
class Goal:
    category: str    # "separable": the two parts need nothing from each other.
                     # "coupled": one part calls what the other adds.
    source: str      # "swarmspace", "swift-app" or "fixture"
    groups: tuple    # two disjoint file tuples: the intended division of work
    request: str
    visible: str     # the public example every arm is given as text
    checks: dict     # gate, example, hidden -> POSIX shell script run in a checkout
    # Dry run only. `solution` maps each file to its final content, and a
    # scripted first attempt gets every file in `stumble` wrong.
    solution: dict = field(default_factory=dict)
    stumble: tuple = ()
    # Live goals only. A script that prints one line per probe input,
    # "index<TAB>label<TAB>value", then "#<TAB>count". Its argument is the first
    # index to evaluate. experiments/disagree.py runs it in each candidate.
    probes: str = ""

    @property
    def files(self):
        return self.groups[0] + self.groups[1]

    @property
    def repo(self):
        return self.source

    def goal(self):
        return (self.request + "\nAllowed edits only in " + ", ".join(self.files)
                + ". Preserve existing APIs, tests, all unrelated behavior and files. "
                "No new dependencies. Avoid speculative edits when the goal already holds.")


def problems(goals):
    """Why a set of goals cannot be run, as text. Empty when it can."""
    found = []
    for key, goal in goals.items():
        def bad(reason, key=key):
            found.append(f"{key}: {reason}")
        if goal.category not in CATEGORIES:
            bad(f"category {goal.category!r} is not one of {CATEGORIES}")
        if len(goal.groups) != 2 or not all(goal.groups):
            bad("needs exactly two nonempty file groups")
            continue
        files = goal.files
        if len(set(files)) != len(files):
            bad("a file appears twice across the two groups")
        for name in files:
            if Path(name).is_absolute() or ".." in Path(name).parts:
                bad(f"{name} is not a path inside the repository")
            if name not in goal.goal():
                bad(f"{name} is missing from the request text")
        if set(goal.checks) != set(KINDS):
            bad(f"checks must be exactly {KINDS}")
        elif goal.checks["hidden"] == goal.checks["example"] or not goal.checks["hidden"].strip():
            bad("the hidden check is empty or the same as the public example")
        if not goal.visible.strip():
            bad("needs a public example")
        if goal.source != "fixture" and (goal.solution or goal.stumble):
            bad("a live goal must not carry a solution")
        if goal.source != "fixture" and goal.source not in BASES:
            bad(f"no pinned commit for {goal.source!r} in BASES")
    return found


# Reference solutions stay outside the repository, so a worker reading its
# checkout cannot find one. offline/validate_goals.py checks every goal here
# against its pinned commit and a private reference patch.
BASES = {"swarmspace": "b79e3345e43b683e9eb1c86405f9da2d4cff18c2",
         "swift-app": "ccf9e020aa5bd944446cb2059ac68743771d8cb6"}

R = "crates/swarm-queue/src/"
F = "ios/Packages/SampleApp/Sources/FootballDomain/"
_HEAD = """#!/bin/sh
set -eu
ulimit -c 0
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
"""
_RUST_MODULES = ("dag", "run_results", "toml_lite", "sha256", "json", "events")


def _rust(body, unit_tests=False):
    """Compile six self-contained queue modules with `body` as main, and run it.

    With unit_tests, run the modules' own unit tests instead.
    """
    files = " ".join(R + name + ".rs" for name in _RUST_MODULES)
    mods = " ".join(f"mod {name};" for name in _RUST_MODULES)
    uses = " ".join(f"use {name}::*;" for name in _RUST_MODULES)
    flags = "--test " if unit_tests else ""
    return _HEAD + f"""cp {files} "$d/"
cat > "$d/main.rs" <<'RUST'
#![allow(warnings)]
{mods}
{uses}
fn graph(edges: &[&[usize]]) -> TaskDag {{
    let paths=(0..edges.len()).map(|i|format!("t{{i}}.md")).collect::<Vec<_>>();
    let ms=edges.iter().enumerate().map(|(i,e)|TaskMeta{{
        name:Some(format!("t{{i}}")),depends_on:e.iter().map(|n|format!("t{{n}}")).collect(),
        ..Default::default()}}).collect::<Vec<_>>();
    TaskDag::from_metas(&ms,&paths).unwrap()
}}
fn main() {{
{body}
}}
RUST
rustc=$(rustup which --toolchain 1.87.0 rustc)
"$rustc" --edition 2021 {flags}-Awarnings "$d/main.rs" -o "$d/test"
"$d/test" --quiet || exit 1
"""


def _swift(body):
    """Compile the FootballDomain sources with `body` as top-level code, and run it."""
    return _HEAD + f"""cat > "$d/main.swift" <<'SWIFT'
import Foundation
func check(_ ok: Bool, _ line: Int = #line) {{
    if !ok {{ print("mismatch", line); exit(1) }}
}}
{body}
SWIFT
xcrun swiftc -package-name SampleApp {F}*.swift "$d/main.swift" -o "$d/test"
"$d/test"
"""


def _rust_probes(body):
    """Like _rust, but `body` calls probe!(label, value) and nothing is asserted."""
    script = _rust("""let start: usize = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
let mut n = 0usize;
macro_rules! probe { ($label:expr, $value:expr) => {{
    if n >= start { println!("{}\t{}\t{:?}", n, $label, $value); }
    n += 1;
}}; }
""" + body + """
println!("#\t{}", n);""")
    return script.replace('"$d/test" --quiet || exit 1', '"$d/test" "${1:-0}"')


def _swift_probes(body):
    """Like _swift, but `body` calls probe(label, value) and nothing is checked."""
    return _swift("""setvbuf(stdout, nil, _IOLBF, 0)
let start = CommandLine.arguments.count > 1 ? Int(CommandLine.arguments[1]) ?? 0 : 0
var probeIndex = 0
func probe<T>(_ label: String, _ value: @autoclosure () -> T) {
    if probeIndex >= start { print("\\(probeIndex)\\t\\(label)\\t\\(value())") }
    probeIndex += 1
}
""" + body + """
print("#\\t\\(probeIndex)")""").replace('\n"$d/test"\n', '\n"$d/test" "${1:-0}"\n')


def _rs(category, groups, request, visible, hidden):
    groups = tuple(tuple(R + name for name in group) for group in groups)
    return Goal(category, "swarmspace", groups, request, visible,
                dict(gate=_rust("", unit_tests=True), example=_rust(visible), hidden=_rust(hidden)))


def _sw(category, groups, request, visible, gate, hidden):
    groups = tuple(tuple(F + name for name in group) for group in groups)
    return Goal(category, "swift-app", groups, request, visible,
                dict(gate=_swift(gate), example=_swift(visible), hidden=_swift(hidden)))


LIVE = {
"W1": _rs("separable", (("toml_lite.rs",), ("sha256.rs",)),
"""Let cache settings use readable sizes, and give cache entries a key that cannot collide when part boundaries move.
In toml_lite.rs add pub fn parse_byte_size(text: &str) -> Option<u64> and the method TomlVal::as_byte_size(&self) -> Option<u64>.
parse_byte_size ignores surrounding whitespace, then reads a number, optional whitespace and an optional unit.
The number is ASCII digits with an optional fraction: a dot followed by one to nine digits. No sign, exponent or separators.
Units ignore case: B is 1; KB, MB, GB and TB are powers of 1000; KiB, MiB, GiB and TiB are powers of 1024. No unit means bytes.
The result is the number times the unit, rounded down, computed exactly. Anything malformed, and any result above u64::MAX, is None.
as_byte_size gives a non-negative Int as that many bytes and a Str through parse_byte_size. Every other value is None.
In sha256.rs add pub fn sha256_parts(parts: &[&[u8]]) -> [u8; 32]: the SHA-256 of the parts in order, each written as its
length in eight big-endian bytes followed by its bytes. Add pub fn short_hex(digest: &[u8; 32], len: usize) -> String:
the first len lowercase hex characters of the digest, at most 64.""",
r'''assert_eq!(parse_byte_size("1.5 KiB"), Some(1536));
assert_eq!(parse_byte_size("2 GB"), Some(2_000_000_000));
assert_eq!(TomlVal::Int(42).as_byte_size(), Some(42));
assert_eq!(short_hex(&sha256(b"abc"), 8), "ba7816bf");
assert_ne!(sha256_parts(&[&b"ab"[..], &b"c"[..]]), sha256_parts(&[&b"a"[..], &b"bc"[..]]));''',
r'''for (text, want) in [("0",Some(0u64)),("512",Some(512)),("  7 b ",Some(7)),("1kb",Some(1000)),("1 KiB",Some(1024)),
    ("1.5 KiB",Some(1536)),("1.5KB",Some(1500)),("2 mb",Some(2_000_000)),("3\tMiB",Some(3*1024*1024)),
    ("1 GB",Some(1_000_000_000)),("1 GiB",Some(1<<30)),("1 tb",Some(1_000_000_000_000)),("1 TiB",Some(1u64<<40)),
    ("0.5",Some(0)),("1.999999999 B",Some(1)),("0.000000001 GB",Some(1)),("18446744073709551615",Some(u64::MAX)),
    ("18446744073709551616",None),("16777216 TiB",None),("16777215 TiB",Some(16777215u64<<40)),
    ("99999999999999999999999999999999999999999999",None),
    ("",None),("  ",None),("kb",None),(".5 kb",None),("1. kb",None),("1.0000000001 kb",None),("-1",None),("+1",None),
    ("1e3",None),("1_000",None),("1 k",None),("1 kbb",None),("1 KiB x",None),("1,5 KiB",None)] {
    assert_eq!(parse_byte_size(text), want, "{text:?}");
}
assert_eq!(TomlVal::Int(0).as_byte_size(), Some(0));
assert_eq!(TomlVal::Int(-1).as_byte_size(), None);
assert_eq!(TomlVal::Str("8 GiB".into()).as_byte_size(), Some(8<<30));
assert_eq!(TomlVal::Str("eight".into()).as_byte_size(), None);
assert_eq!(TomlVal::Float(8.0).as_byte_size(), None);
assert_eq!(TomlVal::Bool(true).as_byte_size(), None);
assert_eq!(TomlVal::StrArray(vec!["8".into()]).as_byte_size(), None);
let long=[0u8;200];
let cases: Vec<Vec<&[u8]>> = vec![vec![], vec![b""], vec![b"ab", b"c"], vec![b"a", b"bc"], vec![b"abc"], vec![&long, b"", b"x"]];
for parts in &cases {
    let mut all=Vec::new();
    for p in parts { all.extend_from_slice(&(p.len() as u64).to_be_bytes()); all.extend_from_slice(p); }
    assert_eq!(sha256_parts(parts), sha256(&all));
}
let d=sha256(b"abc");
let full=sha256_hex(b"abc");
for len in [0usize,1,8,63,64,65,usize::MAX] { assert_eq!(short_hex(&d,len), full[..len.min(64)]); }'''),

"W2": _rs("separable", (("json.rs",), ("run_results.rs",)),
"""Make a saved run readable by a person: indented JSON, and a tally of how tasks ended.
In json.rs add the method JsonVal::to_pretty_string(&self) -> String. It indents by two spaces per level and puts every
array item and object member on its own line, members as "key": value with one space after the colon and commas at line ends.
An empty array is [] and an empty object is {} on one line. Scalars, strings and keys are written exactly as
to_json_string writes them, members in the map's own order. There is no trailing newline, and parse_json reads the text back
to an equal value.
In run_results.rs add the method RunDisposition::outcome_counts(&self) -> Vec<(String, usize)>: how many recorded rows ended
with each outcome, using each row's final outcome. A row with an empty outcome counts under "unknown". Order by count,
largest first, then by outcome name ascending.""",
r'''let v = parse_json(r#"{"a":[1,{"b":null}],"c":{}}"#).unwrap();
assert_eq!(v.to_pretty_string(), "{\n  \"a\": [\n    1,\n    {\n      \"b\": null\n    }\n  ],\n  \"c\": {}\n}");
let r = parse_results("agent-1\taccepted\nagent-2\ttests_failed\nagent-3\taccepted\n");
assert_eq!(r.outcome_counts(), vec![("accepted".to_string(), 2), ("tests_failed".to_string(), 1)]);''',
r'''for (src, want) in [
    ("null","null"),("[]","[]"),("{}","{}"),("\"a\\n\\\"b\"","\"a\\n\\\"b\""),("[[]]","[\n  []\n]"),
    ("[1,2.5,true]","[\n  1,\n  2.5,\n  true\n]"),
    (r#"{"b":{"a":[{}]},"a":"x: y"}"#, "{\n  \"a\": \"x: y\",\n  \"b\": {\n    \"a\": [\n      {}\n    ]\n  }\n}"),
    (r#"{"k\"q":[null]}"#, "{\n  \"k\\\"q\": [\n    null\n  ]\n}"),
] {
    let v=parse_json(src).unwrap();
    let p=v.to_pretty_string();
    assert_eq!(p,want,"{src}");
    assert_eq!(parse_json(&p).unwrap(),v);
}
let r=parse_results("agent-1\taccepted\nagent-2\ttests_failed\nagent-3\taccepted\nagent-4\tconflict\n# replayed\tagent-9\tsha\n# quarantined\tagent-3\tref\tbad\n# task_final\tagent-5\tverified\nagent-2\tno_changes\nagent-6\taccepted\nagent-7\tconflict\nagent-8\taccepted\n");
let want=[("accepted",3),("conflict",2),("no_changes",1),("quarantined",1),("unknown",1),("verified",1)];
assert_eq!(r.outcome_counts(), want.iter().map(|(n,c)|(n.to_string(),*c)).collect::<Vec<_>>());
assert!(parse_results("").outcome_counts().is_empty());'''),

"W3": _rs("separable", (("events.rs",), ("dag.rs",)),
r"""Let the dashboard read event text back, and show the critical path through a plan.
In events.rs add pub fn json_unescape(text: &str) -> Option<String>, the inverse of json_escape for the inside of a JSON
string literal, without the surrounding quotes. Decode the escapes \" \\ \/ \b \f \n \r \t and \u followed by four hex
digits in either case. A high surrogate must be followed at once by a \u low surrogate, and the pair becomes one character.
Return None for a lone or mismatched surrogate, an unknown or cut-off escape, an unescaped double quote, or an unescaped
character below U+0020. Every other character is copied.
In dag.rs add the method TaskDag::longest_chain(&self) -> Vec<usize>: the longest list of tasks in which each depends directly
on the one before it, earliest dependency first. When several chains are equally long, return the one whose list of
indices compares smallest. An empty graph gives an empty list.""",
r'''assert_eq!(json_unescape("a\\n\\u0041\\\"").as_deref(), Some("a\nA\""));
assert_eq!(json_unescape("\\x"), None);
let d = graph(&[&[], &[0], &[1], &[0]]);
assert_eq!(d.longest_chain(), vec![0, 1, 2]);''',
r'''for s in ["", "plain", "q\"b\\s/\n\r\t\u{1}\u{1f}\u{7f}é😀", "\\u0041"] {
    assert_eq!(json_unescape(&json_escape(s)).as_deref(), Some(s));
}
for (t, want) in [("\\/", Some("/")), ("\\b\\f", Some("\u{8}\u{c}")), ("\\u00e9\\u00E9", Some("éé")),
    ("\\ud83d\\ude00", Some("😀")), ("\\uD83D\\uDE00!", Some("😀!")), ("\\u0000", Some("\0")), ("\u{7f}", Some("\u{7f}")),
    ("\\ud83d", None), ("\\ud83dx", None), ("\\ud83d\\n", None), ("\\ud83d\\u0041", None), ("\\ude00", None),
    ("\\u12", None), ("\\u12g4", None), ("\\u+123", None), ("\\", None), ("\\x", None), ("a\"b", None), ("a\nb", None),
    ("\u{1f}", None)] {
    assert_eq!(json_unescape(t).as_deref(), want, "{t:?}");
}
fn extend(d: &TaskDag, path: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
    out.push(path.clone());
    let last = *path.last().unwrap();
    for &next in d.dependents_of(last) { path.push(next); extend(d, path, out); path.pop(); }
}
let shapes: Vec<Vec<Vec<usize>>> = vec![
    vec![], vec![vec![]], vec![vec![], vec![]],
    vec![vec![], vec![0], vec![0], vec![1,2], vec![3], vec![2]],
    vec![vec![3], vec![], vec![1], vec![], vec![0]],
    vec![vec![], vec![], vec![1], vec![0]],
    vec![vec![], vec![], vec![0], vec![1], vec![2,3]],
    vec![vec![], vec![], vec![1], vec![0], vec![2,3]],
    vec![vec![4], vec![4], vec![0,1], vec![], vec![3]],
];
for shape in &shapes {
    let edges: Vec<&[usize]> = shape.iter().map(Vec::as_slice).collect();
    let d = graph(&edges);
    let mut all = Vec::new();
    for i in 0..shape.len() { let mut p = vec![i]; extend(&d, &mut p, &mut all); }
    let longest = all.iter().map(Vec::len).max().unwrap_or(0);
    let want = all.into_iter().filter(|c| c.len() == longest).min().unwrap_or_default();
    assert_eq!(d.longest_chain(), want, "{shape:?}");
}'''),

"W4": _rs("coupled", (("dag.rs",), ("run_results.rs",)),
"""Explain why unfinished tasks in a saved run cannot start yet.
In dag.rs add the method TaskDag::transitive_dependencies(&self, idx: usize) -> Vec<usize>: every task that idx depends on,
directly or through other tasks, in ascending order and without idx itself. An index outside the graph gives an empty list.
In run_results.rs add the method RunDisposition::blocked_by(&self, dag: &crate::dag::TaskDag) -> Vec<(usize, Vec<usize>)>.
Slot i is the task recorded as agent-(i+1), and a slot is finished when the existing task_completed says so. For each
unfinished slot that has at least one unfinished transitive dependency, give the slot and the ascending list of those
unfinished dependencies. Order the result by slot. blocked_by must get its dependencies from transitive_dependencies.""",
r'''let d = graph(&[&[], &[0], &[1], &[]]);
assert_eq!(d.transitive_dependencies(2), vec![0, 1]);
let r = parse_results("agent-2\taccepted\n");
assert_eq!(r.blocked_by(&d), vec![(2, vec![0])]);''',
r'''let d=graph(&[&[3],&[0],&[],&[],&[2,3],&[4],&[1,5]]);
let n=7;
let mut reach=vec![vec![false;n];n];
for i in 0..n { for &j in d.dependencies_of(i) { reach[i][j]=true; } }
for k in 0..n { for i in 0..n { for j in 0..n { if reach[i][k]&&reach[k][j] { reach[i][j]=true; } } } }
for i in 0..n { assert_eq!(d.transitive_dependencies(i),(0..n).filter(|&j|reach[i][j]).collect::<Vec<_>>()); }
assert!(d.transitive_dependencies(7).is_empty());
assert!(d.transitive_dependencies(usize::MAX).is_empty());
let check=|text:&str| {
    let r=parse_results(text);
    let done=|i:usize| r.task_completed(&format!("agent-{}",i+1));
    let want=(0..n).filter(|&i|!done(i)).filter_map(|i|{
        let open=(0..n).filter(|&j|reach[i][j]&&!done(j)).collect::<Vec<_>>();
        (!open.is_empty()).then_some((i,open))}).collect::<Vec<_>>();
    assert_eq!(r.blocked_by(&d),want,"{text:?}");
    want.len()
};
let mut blocked=0;
for mask in 0..128u32 {
    blocked+=check(&(0..n).filter(|i|mask&(1<<i)!=0).map(|i|format!("agent-{}\taccepted\n",i+1)).collect::<String>());
}
assert!(blocked>100);
assert_eq!(check("agent-4-rescue\taccepted\nagent-3\taccepted\n# quarantined\tagent-3\tref\tbad\nagent-1\tno_changes\n"),3);
assert!(parse_results("agent-1\ttests_failed\n").blocked_by(&graph(&[])).is_empty());'''),

"W5": _rs("coupled", (("json.rs",), ("toml_lite.rs",)),
"""Let the dashboard show swarm.toml: turn a parsed TOML document into a JSON value.
In json.rs add two constructors. JsonVal::object(pairs: Vec<(String, JsonVal)>) -> JsonVal builds an object, and when a key
repeats the later pair replaces the earlier one. JsonVal::strings(items: &[String]) -> JsonVal builds an array of strings in order.
In toml_lite.rs add the method TomlDoc::to_json(&self) -> crate::json::JsonVal. The result is one object. Top-level keys
(the section named "") are its direct members. Every other section is a member named exactly as the section is, dots included,
holding an object of that section's keys; a section with no keys is an empty object. When a top-level key and a section share
a name the section wins. Str becomes a string, Int and finite Float a number, a Float that is not finite null, Bool a boolean,
and StrArray an array of strings. to_json must build its objects with JsonVal::object and its arrays with JsonVal::strings.""",
r'''let doc = TomlDoc::parse("name = \"x\"\n[gate]\ntimeout_s = 30\ntags = [\"a\", \"b\"]\n").unwrap();
assert_eq!(doc.to_json().to_json_string(), r#"{"gate":{"tags":["a","b"],"timeout_s":30},"name":"x"}"#);
assert_eq!(JsonVal::object(vec![("k".into(), JsonVal::Null)]).to_json_string(), r#"{"k":null}"#);''',
r'''let mut doc=TomlDoc::new();
doc.set("", "name", TomlVal::Str("x \"q\"".into()));
doc.set("", "gate", TomlVal::Int(1));
doc.set("gate", "timeout_s", TomlVal::Int(-30));
doc.set("gate", "ratio", TomlVal::Float(0.5));
doc.set("gate", "nan", TomlVal::Float(f64::NAN));
doc.set("gate", "inf", TomlVal::Float(f64::INFINITY));
doc.set("gate", "on", TomlVal::Bool(false));
doc.set("cache.env", "paths", TomlVal::StrArray(vec!["a".into(), "b c".into()]));
doc.set("cache.env", "none", TomlVal::StrArray(vec![]));
assert_eq!(doc.to_json().to_json_string(), r#"{"cache.env":{"none":[],"paths":["a","b c"]},"gate":{"inf":null,"nan":null,"on":false,"ratio":0.5,"timeout_s":-30},"name":"x \"q\""}"#);
assert_eq!(TomlDoc::new().to_json(), JsonVal::Obj(Default::default()));
let parsed=TomlDoc::parse("[empty]\n[a]\nk = 2.0\n").unwrap();
assert_eq!(parsed.to_json().to_json_string(), r#"{"a":{"k":2},"empty":{}}"#);
assert_eq!(JsonVal::object(vec![("k".into(),JsonVal::Num(1.0)),("k".into(),JsonVal::Bool(true)),("a".into(),JsonVal::Null)]).to_json_string(), r#"{"a":null,"k":true}"#);
assert_eq!(JsonVal::object(vec![]), JsonVal::Obj(Default::default()));
assert_eq!(JsonVal::strings(&["b".to_string(),"a".to_string()]).to_json_string(), r#"["b","a"]"#);
assert_eq!(JsonVal::strings(&[]), JsonVal::Arr(vec![]));'''),

"W6": _rs("coupled", (("json.rs",), ("events.rs",)),
"""Pull one field out of a line of events.jsonl without writing a parser at each call site.
In json.rs add the method JsonVal::at(&self, path: &[&str]) -> Option<&JsonVal>. It follows the path one segment at a time.
On an object a segment is a key. On an array a segment selects an element only when it is a plain decimal index: ASCII digits,
no sign or spaces, and no leading zero except "0" itself. An empty path gives the value itself. A missing key, an index past
the end, any other segment on an array, and any segment on a scalar give None.
In events.rs add pub fn event_field(line: &str, path: &[&str]) -> Option<String>. It parses the line with
crate::json::parse_json and follows the path with at. A string gives its text, and a number or boolean gives the text
to_json_string writes for it. Null, an array, an object, a missing value and a line that is not JSON give None.""",
r'''let line = r#"{"event":"train_event","riders":["a-1","a-2"],"t_ms":42}"#;
assert_eq!(event_field(line, &["riders", "1"]).as_deref(), Some("a-2"));
assert_eq!(event_field(line, &["t_ms"]).as_deref(), Some("42"));
assert_eq!(parse_json("[[7]]").unwrap().at(&["0", "0"]), Some(&JsonVal::Num(7.0)));''',
r'''let v=parse_json(r#"{"a":{"0":"key","b":[10,[true,null],{"c":"deep"}]},"n":1.5,"s":""}"#).unwrap();
assert_eq!(v.at(&[]),Some(&v));
assert_eq!(v.at(&["a","0"]),Some(&JsonVal::Str("key".into())));
assert_eq!(v.at(&["a","b","0"]),Some(&JsonVal::Num(10.0)));
assert_eq!(v.at(&["a","b","1","0"]),Some(&JsonVal::Bool(true)));
assert_eq!(v.at(&["a","b","1","1"]),Some(&JsonVal::Null));
assert_eq!(v.at(&["a","b","2","c"]).and_then(JsonVal::as_str),Some("deep"));
let bad: Vec<Vec<&str>> = vec![vec!["a","b","3"],vec!["a","b","00"],vec!["a","b","01"],vec!["a","b","+1"],vec!["a","b","-0"],
    vec!["a","b"," 1"],vec!["a","b","1 "],vec!["a","b",""],vec!["a","b","99999999999999999999999"],vec!["a","b","x"],
    vec!["n","0"],vec!["s","0"],vec!["missing"],vec!["a","b","0","0"]];
for path in &bad { assert_eq!(v.at(path),None,"{path:?}"); }
let line=r#"{"event":"guard_verdict","passed":false,"t_ms":42,"ratio":0.25,"detail":"a\tb","riders":["x","y"],"none":null}"#;
let cases: Vec<(Vec<&str>,Option<&str>)> = vec![(vec!["event"],Some("guard_verdict")),(vec!["passed"],Some("false")),
    (vec!["t_ms"],Some("42")),(vec!["ratio"],Some("0.25")),(vec!["detail"],Some("a\tb")),(vec!["riders","1"],Some("y")),
    (vec!["riders"],None),(vec!["none"],None),(vec!["nope"],None),(vec![],None)];
for (path,want) in &cases { assert_eq!(event_field(line,path).as_deref(),*want,"{path:?}"); }
assert_eq!(event_field("not json",&["event"]),None);
assert_eq!(event_field("",&[]),None);
assert_eq!(event_field("\"text\"",&[]).as_deref(),Some("text"));
assert_eq!(event_field("7",&[]).as_deref(),Some("7"));'''),

"K1": _sw("separable", (("ClubOffensiveStyle.swift",), ("ControlPreferences.swift",)),
"""Give the settings screen its text and stepping for two unrelated pickers.
In ClubOffensiveStyle.swift add to ClubOffensiveStyle: public var title: String, which is "Run-focused", "Balanced" or
"Pass-focused"; public var runRatePercent: Int, which is 100 minus passRatePercent; and
public static func closest(toPassRate percent: Int) -> ClubOffensiveStyle, the style whose passRatePercent is nearest to
percent. A tie goes to the style with the lower pass rate. Every Int must work without overflow.
In ControlPreferences.swift add to AimSensitivity: public var title: String, which is "Low", "Standard" or "High";
public var multiplier: Double, which is 0.75, 1.0 or 1.25; and public func stepped(by steps: Int) -> AimSensitivity, which
moves that many places along low, standard, high and stops at either end. Every Int must work without overflow.""",
r'''check(ClubOffensiveStyle.closest(toPassRate: 60) == .balanced)
check(ClubOffensiveStyle.runFocused.runRatePercent == 60)
check(AimSensitivity.low.stepped(by: 5) == .high)
check(AimSensitivity.high.multiplier == 1.25)''',
r'''check(ClubOffensiveStyle.balanced.passRatePercent == 55)
check(CameraPreference.playerChoices == [.behindQuarterback, .standard])
check(AimSensitivity(rawValue: "standard") == .standard)
var counts = CoachingHintRetirementCounts()
check(counts.recordUse(of: .dive))
check(counts.count(for: .dive) == 1)''',
r'''check(ClubOffensiveStyle.allCases.map(\.title) == ["Run-focused", "Balanced", "Pass-focused"])
check(ClubOffensiveStyle.allCases.map(\.runRatePercent) == [60, 45, 27])
let rates: [(Int, ClubOffensiveStyle)] = [(Int.min, .runFocused), (-1, .runFocused), (40, .runFocused), (47, .runFocused),
    (48, .balanced), (55, .balanced), (63, .balanced), (64, .balanced), (65, .passFocused), (73, .passFocused),
    (100, .passFocused), (Int.max, .passFocused)]
for (percent, want) in rates { check(ClubOffensiveStyle.closest(toPassRate: percent) == want) }
check(AimSensitivity.allCases.map(\.title) == ["Low", "Standard", "High"])
check(AimSensitivity.allCases.map(\.multiplier) == [0.75, 1.0, 1.25])
let order: [AimSensitivity] = [.low, .standard, .high]
for (index, start) in order.enumerated() {
    for step in [Int.min, -3, -2, -1, 0, 1, 2, 3, Int.max] {
        let bounded = max(-2, min(2, step))
        check(start.stepped(by: step) == order[max(0, min(2, index + bounded))])
    }
}'''),

"K2": _sw("separable", (("SeededRandom.swift",), ("PlayerAppearance.swift",)),
"""Add two unrelated helpers: reproducible sampling, and a spoken description of a player's look.
In SeededRandom.swift add to SeededRandom: public mutating func pick<T>(from items: [T]) -> T?, which returns nil for an
empty array without advancing the generator and otherwise the item at integer(in: 0...items.count - 1), using exactly one
such draw; and public mutating func shuffled<T>(_ items: [T]) -> [T]. shuffled leaves an array of fewer than two items
unchanged without advancing the generator. Otherwise it copies the array and, for i from the last index down to 1, swaps
element i with element integer(in: 0...i).
In PlayerAppearance.swift add to PlayerAppearance: public var spokenSummary: String. It joins parts with a comma and a space.
The first part is "bald" for a bald player, and otherwise the hair shade ("black", "dark brown" or "brown" for hairShade
0, 1 and 2), a space, and the style: "cropped hair", "fade", "curly top" or "locs". The next part is "stubble" or "beard",
and is left out when there is no facial hair. The last part is "skin tone N of 6", where N is skinTone plus one.""",
r'''var random = SeededRandom(seed: 7)
var copy = random
let index = copy.integer(in: 0...2)
check(random.pick(from: ["a", "b", "c"]) == ["a", "b", "c"][index])
check(random.shuffled([1, 2, 3, 4]).sorted() == [1, 2, 3, 4])
check(PlayerAppearance(playerID: "x", skinTone: 0).spokenSummary.hasSuffix("skin tone 1 of 6"))''',
r'''var first = SeededRandom(seed: 1)
var second = SeededRandom(seed: 1)
check(first.next() == second.next())
check((0...3).contains(first.integer(in: 0...3)))
check(PlayerAppearance(playerID: "p", skinTone: 99).skinTone == 5)
check(PlayerAppearance.skinToneCount == 6)''',
r'''for seed in [0, 1, 42, UInt64.max] as [UInt64] {
    var random = SeededRandom(seed: seed)
    let before = random
    check(random.pick(from: [Int]()) == nil)
    check(random.shuffled([Int]()) == [])
    check(random.shuffled([9]) == [9])
    check(random == before)
    for count in 1...7 {
        let items = Array(0..<count)
        var expected = random
        let want = items[expected.integer(in: 0...(count - 1))]
        check(random.pick(from: items) == want)
        check(random == expected)
        var manual = items
        if count > 1 {
            for i in stride(from: count - 1, through: 1, by: -1) { manual.swapAt(i, expected.integer(in: 0...i)) }
        }
        check(random.shuffled(items) == manual)
        check(random == expected)
    }
}
let shades = ["black", "dark brown", "brown"]
var styles = Set<String>()
for number in 0..<400 {
    for tone in [nil, -3, 0, 5, 9] as [Int?] {
        let look = PlayerAppearance(playerID: "player-\(number)", skinTone: tone)
        var parts: [String] = []
        switch look.hairStyle {
        case .bald: parts.append("bald")
        case .crop: parts.append(shades[look.hairShade] + " cropped hair")
        case .fade: parts.append(shades[look.hairShade] + " fade")
        case .curlyTop: parts.append(shades[look.hairShade] + " curly top")
        case .locs: parts.append(shades[look.hairShade] + " locs")
        }
        switch look.facialHair {
        case .none: break
        case .stubble: parts.append("stubble")
        case .beard: parts.append("beard")
        }
        parts.append("skin tone \(look.skinTone + 1) of 6")
        check(look.spokenSummary == parts.joined(separator: ", "))
        styles.insert("\(look.hairStyle)-\(look.facialHair)")
    }
}
check(styles.count == 15)'''),

"K3": _sw("separable", (("ControlPreferences.swift",), ("Club.swift",)),
"""Add two unrelated pieces for the profile screen: coaching-hint progress, and field text that fits a narrow banner.
In ControlPreferences.swift add to CoachingHintRetirementCounts: public func remaining(for hint: SituationalCoachingHint) -> Int,
the uses left before the hint retires, never below zero; public var retiredHints: [SituationalCoachingHint], the retired hints
in the order of SituationalCoachingHint.allCases; public mutating func reset(_ hint: SituationalCoachingHint), which removes
that hint's entry from counts; and public var progressText: String, "N of M hints retired", where M is the number of hints.
In Club.swift add to ClubEndZoneLabel: public static func fitted(_ text: String, abbreviation: String, limit: Int) -> String.
It starts from normalized(text, abbreviation:), or from the abbreviation when that is nil. It keeps the first limit characters,
with limit bounded to 1 through 10, and then drops any trailing spaces. Also add to StadiumRoof: public var title: String,
which is "Open air", "Fixed roof", "Retractable roof" or "Canopy".""",
r'''var counts = CoachingHintRetirementCounts(counts: [.dive: 2, .spin: 3])
check(counts.remaining(for: .dive) == 1)
check(counts.retiredHints == [.spin])
check(counts.progressText == "1 of 9 hints retired")
check(ClubEndZoneLabel.fitted("north end", abbreviation: "CHI", limit: 6) == "NORTH")
check(StadiumRoof.fixed.title == "Fixed roof")''',
r'''check(ClubEndZoneLabel.normalized(" go ", abbreviation: "X") == "GO")
check(StadiumRoof(clubID: "LA") == .canopy)
var counts = CoachingHintRetirementCounts()
check(counts.recordUse(of: .dive))
check(!counts.isRetired(.dive))
check(Club(id: "T", name: "Test").offense == 70)''',
r'''var counts = CoachingHintRetirementCounts(counts: [.dive: 2, .spin: 3, .truck: 7, .hurdle: -4])
check(counts.remaining(for: .dive) == 1)
check(counts.remaining(for: .spin) == 0)
check(counts.remaining(for: .truck) == 0)
check(counts.remaining(for: .hurdle) == 3)
check(counts.remaining(for: .meshRead) == 3)
check(counts.retiredHints == [.truck, .spin])
check(counts.progressText == "2 of 9 hints retired")
counts.reset(.spin)
check(counts.counts[.spin] == nil)
check(!counts.isRetired(.spin))
check(counts.retiredHints == [.truck])
check(counts.isValid)
counts.reset(.meshRead)
check(counts.counts[.meshRead] == nil)
check(counts.progressText == "1 of 9 hints retired")
check(counts.recordUse(of: .spin))
check(counts.remaining(for: .spin) == 2)
check(CoachingHintRetirementCounts().retiredHints.isEmpty)
check(CoachingHintRetirementCounts().progressText == "0 of 9 hints retired")
let everyHint = Dictionary(uniqueKeysWithValues: SituationalCoachingHint.allCases.map { ($0, 3) })
let full = CoachingHintRetirementCounts(counts: everyHint)
check(full.retiredHints == SituationalCoachingHint.allCases)
check(full.progressText == "9 of 9 hints retired")
let labels: [(String, Int, String)] = [("north end", 10, "NORTH END"), ("north end", 6, "NORTH"), ("north end", 5, "NORTH"),
    ("  go 49  ", 4, "GO 4"), ("", 10, "CHI"), ("   ", 2, "CH"), ("bad!", 10, "CHI"), ("eleven chars", 10, "CHI"),
    ("ab", 0, "A"), ("ab", Int.min, "A"), ("ab", Int.max, "AB"), ("a b c", 2, "A"), ("abcdefghij", 11, "ABCDEFGHIJ")]
for (text, limit, want) in labels { check(ClubEndZoneLabel.fitted(text, abbreviation: "CHI", limit: limit) == want) }
let roofs: [StadiumRoof] = [.openAir, .fixed, .retractable, .canopy]
check(roofs.map(\.title) == ["Open air", "Fixed roof", "Retractable roof", "Canopy"])'''),

"K4": _sw("coupled", (("SeededRandom.swift",), ("ClubOffensiveStyle.swift",)),
"""Let a club's offensive style decide a play call from the shared seeded generator.
In SeededRandom.swift add to SeededRandom: public mutating func chance(percent: Int) -> Bool. A percent of 0 or less is
false and a percent of 100 or more is true, and neither advances the generator. Any other percent draws
integer(in: 1...100) exactly once and is true when the draw is at most percent.
In ClubOffensiveStyle.swift add to ClubOffensiveStyle:
public func callsPass(using random: inout SeededRandom, adjustment: Int = 0) -> Bool. It adds adjustment to passRatePercent,
bounds the sum to 5 through 95 without overflowing for any Int, and returns random.chance(percent:) for that rate.
callsPass must make its draw through chance(percent:).""",
r'''var random = SeededRandom(seed: 11)
var copy = random
check(ClubOffensiveStyle.balanced.callsPass(using: &random) == (copy.integer(in: 1...100) <= 55))
check(random == copy)
check(random.chance(percent: 100))''',
r'''var first = SeededRandom(seed: 3)
var second = SeededRandom(seed: 3)
check(first.next() == second.next())
check((1...100).contains(first.integer(in: 1...100)))
check(ClubOffensiveStyle.allCases.map(\.passRatePercent) == [40, 55, 73])''',
r'''for seed in [0, 7, 99, UInt64.max] as [UInt64] {
    var random = SeededRandom(seed: seed)
    for percent in [Int.min, -1, 0] {
        let before = random
        check(!random.chance(percent: percent))
        check(random == before)
    }
    for percent in [100, 101, Int.max] {
        let before = random
        check(random.chance(percent: percent))
        check(random == before)
    }
    for percent in [1, 5, 50, 95, 99] {
        for _ in 0..<40 {
            var expected = random
            let want = expected.integer(in: 1...100) <= percent
            check(random.chance(percent: percent) == want)
            check(random == expected)
        }
    }
    for style in ClubOffensiveStyle.allCases {
        for adjustment in [Int.min, -200, -36, -35, -1, 0, 1, 22, 23, 200, Int.max] {
            let rate = min(95, max(5, max(-1000, min(1000, adjustment)) + style.passRatePercent))
            for _ in 0..<10 {
                var expected = random
                let want = expected.integer(in: 1...100) <= rate
                check(style.callsPass(using: &random, adjustment: adjustment) == want)
                check(random == expected)
            }
        }
    }
}'''),

"K5": _sw("coupled", (("ClubCosmetics.swift",), ("Club.swift",)),
"""Give the scoreboard a club's background colour and a text colour that reads on it.
In ClubCosmetics.swift add to ClubUniformResolver: public static func readableText(on background: String) -> String. It
returns lightColor or darkColor, whichever has the higher contrastRatio with the background, and lightColor when they tie.
In Club.swift add to Club: public var scoreboardColors: (background: String, text: String). The background is the primary
colour from ClubUniformResolver.palette(for:), and the text is ClubUniformResolver.readableText(on:) for that background.
Also add public var scoreboardContrast: Double, the contrastRatio between those two colours.
scoreboardColors must get its text colour from readableText(on:).""",
r'''check(ClubUniformResolver.readableText(on: "#000000") == ClubUniformResolver.lightColor)
let club = Club(id: "T", name: "Test", primaryColor: "#FFFFFF")
check(club.scoreboardColors.background == "#FFFFFF")
check(club.scoreboardColors.text == ClubUniformResolver.darkColor)''',
r'''check(ClubUniformResolver.validHexColor("#1C6342"))
check(!ClubUniformResolver.validHexColor("green"))
check(ClubUniformResolver.contrastRatio("#000000", "#FFFFFF") > 20)
check(LeagueCatalog.clubs.count == 32)
check(LeagueCatalog.club(id: "CHI")?.name == "Chicago")
check(Club(id: "T", name: "Test").resolvedEndZoneText == "T")''',
r'''func best(_ background: String) -> String {
    let light = ClubUniformResolver.contrastRatio(background, ClubUniformResolver.lightColor)
    let dark = ClubUniformResolver.contrastRatio(background, ClubUniformResolver.darkColor)
    return light >= dark ? ClubUniformResolver.lightColor : ClubUniformResolver.darkColor
}
for background in ["#000000", "#FFFFFF", "#ffffff", "777777", "#808080", "#1C6342", "not a color", "", "#12345", "#GGGGGG"] {
    check(ClubUniformResolver.readableText(on: background) == best(background))
}
check(ClubUniformResolver.readableText(on: "#FFFFFF") == ClubUniformResolver.darkColor)
check(ClubUniformResolver.readableText(on: "nope") == ClubUniformResolver.lightColor)
var clubs = LeagueCatalog.clubs
clubs.append(Club(id: "LGT", name: "Light", primaryColor: "#FAFAFA"))
clubs.append(Club(id: "BAD", name: "Bad", primaryColor: "oops", secondaryColor: "#FFFFFF"))
var texts = Set<String>()
for club in clubs {
    let background = ClubUniformResolver.palette(for: club).primary
    let colors = club.scoreboardColors
    check(colors.background == background)
    check(colors.text == best(background))
    check(club.scoreboardContrast == ClubUniformResolver.contrastRatio(background, best(background)))
    texts.insert(colors.text)
}
check(texts.count == 2)
check(clubs[clubs.count - 1].scoreboardColors.background == ClubUniformResolver.darkColor)'''),

"K6": _sw("coupled", (("ClubCosmetics.swift",), ("PlayerAppearance.swift",)),
"""Colour a player's equipment from the uniform their club is wearing.
In ClubCosmetics.swift add to ClubUniform: public func accentColor(_ accent: PlayerAppearance.Equipment.Accent) -> String.
dark gives ClubUniformResolver.darkColor, white gives ClubUniformResolver.lightColor, and team gives the uniform's trim.
In PlayerAppearance.swift add to PlayerAppearance.Equipment:
public func colors(for uniform: ClubUniform) -> (wristbands: String, gloves: String, sleeves: String?). wristbands and gloves
are uniform.accentColor for those two accents. sleeves is nil when the player's sleeves are bare and the uniform's jersey
colour otherwise. colors(for:) must get its accent colours from accentColor.""",
r'''let uniform = ClubUniform(jersey: "#111111", trim: "#C83803", helmet: "#222222", pants: "#333333",
    helmetPreset: .primary, pantsPreset: .secondary, number: "#FFFFFF", preset: .primary)
check(uniform.accentColor(.team) == "#C83803")
let equipment = PlayerAppearance(playerID: "x").equipment
check(equipment.colors(for: uniform).gloves == uniform.accentColor(equipment.gloves))''',
r'''check(PlayerAppearance(playerID: "p", skinTone: 99).skinTone == 5)
check(PlayerAppearance(playerID: "p") == PlayerAppearance(playerID: "p"))
check(ClubUniformResolver.validHexColor("#1C6342"))
let kits = ClubUniformResolver.resolve(home: LeagueCatalog.clubs[0], away: LeagueCatalog.clubs[1])
check(kits.home.jersey != kits.away.jersey)''',
r'''let uniform = ClubUniform(jersey: "#111111", trim: "#C83803", helmet: "#222222", pants: "#333333",
    helmetPreset: .primary, pantsPreset: .secondary, number: "#FFFFFF", preset: .primary)
check(uniform.accentColor(.dark) == ClubUniformResolver.darkColor)
check(uniform.accentColor(.white) == ClubUniformResolver.lightColor)
check(uniform.accentColor(.team) == "#C83803")
var seen = Set<String>()
var bare = 0
for number in 0..<600 {
    let equipment = PlayerAppearance(playerID: "p\(number)").equipment
    let colors = equipment.colors(for: uniform)
    check(colors.wristbands == uniform.accentColor(equipment.wristbands))
    check(colors.gloves == uniform.accentColor(equipment.gloves))
    check(colors.sleeves == (equipment.sleeves == .bare ? nil : "#111111"))
    if equipment.sleeves == .bare { bare += 1 }
    seen.insert("\(equipment.sleeves)-\(equipment.wristbands)-\(equipment.gloves)")
}
check(seen.count > 20)
check(bare > 100 && bare < 500)
let kits = ClubUniformResolver.resolve(home: LeagueCatalog.clubs[0], away: LeagueCatalog.clubs[1])
check(kits.home.accentColor(.team) == kits.home.trim)
check(kits.away.accentColor(.white) == ClubUniformResolver.lightColor)'''),
}

# Probe inputs: calls to make in every candidate, with no expected values.
# Each probe stands alone, so a run can restart after one that crashes.
_PROBES = {
"W1": r'''for text in ["0","512","  7 b ","1kb","1 KiB","1.5 KiB","1.5KB","2 mb","3\tMiB","1 GB","1 tb","1 TiB","0.5","1.9 B",
    "0.000000001 GB","0.0000000001 GB","18446744073709551615","18446744073709551616","16777216 TiB","16777215.5 TiB",
    "","kb",".5 kb","1. kb","-1","+1","1e3","1_000","1 k","1 KiB x","1,5 KiB","1  KiB","01 kb","1.50 KiB","1 kIb","９"] {
    probe!(format!("size {text:?}"), parse_byte_size(text));
}
for v in [TomlVal::Int(0),TomlVal::Int(-1),TomlVal::Int(i64::MAX),TomlVal::Str("8 GiB".into()),TomlVal::Str("x".into()),
    TomlVal::Float(8.0),TomlVal::Bool(true),TomlVal::StrArray(vec!["8".into()])] {
    probe!(format!("as {v:?}"), v.as_byte_size());
}
let long=[7u8;300];
let cases: Vec<Vec<&[u8]>> = vec![vec![],vec![b""],vec![b"",b""],vec![b"ab",b"c"],vec![b"a",b"bc"],vec![b"abc"],vec![&long,b"x"]];
for parts in &cases {
    probe!(format!("parts {:?}", parts.iter().map(|p|p.len()).collect::<Vec<_>>()), short_hex(&sha256_parts(parts),64));
}
let d=sha256(b"abc");
for len in [0usize,1,8,63,64,65,1000,usize::MAX] { probe!(format!("short {len}"), short_hex(&d,len)); }''',

"W2": r'''for src in ["null","true","-0","1e3","2.5","\"a\\n\\\"b\\u00e9\"","[]","{}","[[]]","[{}]","{\"a\":[]}",
    "[1,2.5,true,null,\"x\"]","{\"b\":{\"a\":[{}]},\"a\":\"x: y\"}","{\"k\\\"q\":[null]}","[[1,[2,[3]]]]","{\"\":{\"\":{}}}"] {
    let v=parse_json(src).unwrap();
    probe!(format!("pretty {src}"), v.to_pretty_string());
}
for text in ["", "agent-1\taccepted\n", "agent-1\taccepted\nagent-2\ttests_failed\nagent-3\taccepted\n",
    "# replayed\tagent-9\tsha\n", "agent-1\taccepted\nagent-1\tconflict\n", "agent-1\tb\nagent-2\ta\nagent-3\tc\n",
    "agent-3\taccepted\n# quarantined\tagent-3\tref\tbad\n", "agent-1\taccepted\n# task_final\tagent-1\t\n",
    "agent-1\t \nagent-2\tUnknown\n# replayed\tagent-2\tx\n# replayed\tagent-7\tx\n",
    "agent-1\tz\nagent-2\tz\nagent-3\ta\nagent-4\ta\nagent-5\tm\n"] {
    probe!(format!("counts {text:?}"), parse_results(text).outcome_counts());
}''',

"W3": r'''for t in ["", "plain", "\\/", "\\b\\f\\n\\r\\t", "\\u00e9\\u00E9", "\\ud83d\\ude00", "\\uD83D\\uDE00!", "\\u0000", "\u{7f}",
    "\\ud83d", "\\ud83dx", "\\ud83d\\n", "\\ud83d\\u0041", "\\ude00", "\\ude00\\ud83d", "\\u12", "\\u12g4", "\\u+123", "\\",
    "\\x", "\\U0041", "a\"b", "a\nb", "\u{1f}", "\\\\u0041", "é😀", "\\u00412", "\\\"\\\\\\/"] {
    probe!(format!("unescape {t:?}"), json_unescape(t));
}
let shapes: Vec<Vec<Vec<usize>>> = vec![
    vec![], vec![vec![]], vec![vec![], vec![]],
    vec![vec![], vec![0], vec![0], vec![1,2], vec![3], vec![2]],
    vec![vec![3], vec![], vec![1], vec![], vec![0]],
    vec![vec![], vec![], vec![1], vec![0]],
    vec![vec![], vec![], vec![0], vec![1], vec![2,3]],
    vec![vec![], vec![], vec![1], vec![0], vec![2,3]],
    vec![vec![4], vec![4], vec![0,1], vec![], vec![3]],
    vec![vec![1], vec![2], vec![], vec![2], vec![3]],
    vec![vec![], vec![0], vec![1], vec![2], vec![3]],
    vec![vec![], vec![0], vec![0], vec![0]],
];
for shape in &shapes {
    let edges: Vec<&[usize]> = shape.iter().map(Vec::as_slice).collect();
    probe!(format!("chain {shape:?}"), graph(&edges).longest_chain());
}''',

"W4": r'''let shapes: Vec<Vec<Vec<usize>>> = vec![vec![], vec![vec![]], vec![vec![],vec![0],vec![1],vec![]],
    vec![vec![3],vec![0],vec![],vec![],vec![2,3],vec![4],vec![1,5]], vec![vec![1],vec![2],vec![],vec![0,2]]];
for shape in &shapes {
    let edges: Vec<&[usize]> = shape.iter().map(Vec::as_slice).collect();
    let d = graph(&edges);
    for i in [0usize,1,2,3,6,7,99,usize::MAX] { probe!(format!("deps {shape:?} {i}"), d.transitive_dependencies(i)); }
    for text in ["", "agent-1\taccepted\n", "agent-2\taccepted\n", "agent-1\taccepted\nagent-2\taccepted\n",
        "agent-4-rescue\taccepted\nagent-3\taccepted\n# quarantined\tagent-3\tref\tbad\nagent-1\tno_changes\n",
        "agent-1\ttests_failed\nagent-9\taccepted\n", "agent-3\tcarried\nagent-4\tverified\n"] {
        probe!(format!("blocked {shape:?} {text:?}"), parse_results(text).blocked_by(&d));
    }
}''',

"W5": r'''for src in ["", "name = \"x\"\n", "[empty]\n", "name = \"x\"\n[gate]\ntimeout_s = 30\ntags = [\"a\", \"b\"]\n",
    "[a]\nk = 2.0\nb = true\n[a.b]\nk = -1\n", "f = 1.5\ni = 9007199254740993\ne = []\n"] {
    let doc = TomlDoc::parse(src).unwrap();
    probe!(format!("json {src:?}"), doc.to_json().to_json_string());
}
let mut doc=TomlDoc::new();
doc.set("", "name", TomlVal::Str("x \"q\"".into()));
doc.set("", "gate", TomlVal::Int(1));
doc.set("gate", "timeout_s", TomlVal::Int(-30));
doc.set("gate", "ratio", TomlVal::Float(0.5));
doc.set("gate", "nan", TomlVal::Float(f64::NAN));
doc.set("gate", "inf", TomlVal::Float(f64::NEG_INFINITY));
doc.set("gate", "on", TomlVal::Bool(false));
doc.set("cache.env", "paths", TomlVal::StrArray(vec!["a".into(), "b c".into()]));
doc.set("cache.env", "none", TomlVal::StrArray(vec![]));
probe!("built doc", doc.to_json().to_json_string());
probe!("object repeat", JsonVal::object(vec![("k".into(),JsonVal::Num(1.0)),("k".into(),JsonVal::Bool(true)),("a".into(),JsonVal::Null)]).to_json_string());
probe!("object empty", JsonVal::object(vec![]).to_json_string());
probe!("strings", JsonVal::strings(&["b".to_string(),"a".to_string(),"".to_string()]).to_json_string());
probe!("strings empty", JsonVal::strings(&[]).to_json_string());''',

"W6": r'''let v=parse_json(r#"{"a":{"0":"key","b":[10,[true,null],{"c":"deep"}]},"n":1.5,"s":"","":{"":1}}"#).unwrap();
let paths: Vec<Vec<&str>> = vec![vec![],vec!["a"],vec!["a","0"],vec!["a","b","0"],vec!["a","b","1","0"],vec!["a","b","1","1"],
    vec!["a","b","2","c"],vec!["a","b","3"],vec!["a","b","00"],vec!["a","b","01"],vec!["a","b","+1"],vec!["a","b","-0"],
    vec!["a","b"," 1"],vec!["a","b","1 "],vec!["a","b",""],vec!["a","b","99999999999999999999999"],vec!["a","b","x"],
    vec!["a","b","１"],vec!["n","0"],vec!["s","0"],vec!["missing"],vec!["",""],vec!["a","b","0","0"]];
for path in &paths { probe!(format!("at {path:?}"), v.at(path).map(JsonVal::to_json_string)); }
let line=r#"{"event":"guard_verdict","passed":false,"t_ms":42,"ratio":0.25,"detail":"a\tb","riders":["x","y"],"none":null}"#;
let fields: Vec<Vec<&str>> = vec![vec!["event"],vec!["passed"],vec!["t_ms"],vec!["ratio"],vec!["detail"],vec!["riders","1"],
    vec!["riders"],vec!["none"],vec!["nope"],vec![]];
for path in &fields { probe!(format!("field {path:?}"), event_field(line,path)); }
for raw in ["not json","","\"text\"","7","true","null","[1]","{\"a\":1} trailing"," {\"a\":1e2} "] {
    probe!(format!("line {raw:?} whole"), event_field(raw,&[]));
    probe!(format!("line {raw:?} a"), event_field(raw,&["a"]));
}''',

"K1": r'''for percent in [Int.min, -1, 0, 40, 47, 48, 55, 63, 64, 65, 73, 74, 100, Int.max] {
    probe("closest \(percent)", ClubOffensiveStyle.closest(toPassRate: percent))
}
for style in ClubOffensiveStyle.allCases {
    probe("title \(style.rawValue)", style.title)
    probe("run \(style.rawValue)", style.runRatePercent)
}
for aim in AimSensitivity.allCases {
    probe("aim \(aim.rawValue)", "\(aim.title) \(aim.multiplier)")
    for step in [Int.min, -3, -2, -1, 0, 1, 2, 3, Int.max] { probe("step \(aim.rawValue) \(step)", aim.stepped(by: step)) }
}''',

"K2": r'''for seed in [0, 1, 42, UInt64.max] as [UInt64] {
    probe("empty \(seed)", { () -> String in
        var random = SeededRandom(seed: seed)
        let picked = random.pick(from: [Int]())
        let none = random.shuffled([Int]())
        let one = random.shuffled([9])
        return "\(String(describing: picked)) \(none) \(one) \(random.next())"
    }())
    for count in [1, 2, 3, 5, 8] {
        let items = Array(0..<count)
        probe("pick \(seed) \(count)", { () -> String in
            var random = SeededRandom(seed: seed)
            let picked = random.pick(from: items)
            return "\(String(describing: picked)) \(random.next())"
        }())
        probe("shuffle \(seed) \(count)", { () -> String in
            var random = SeededRandom(seed: seed)
            let mixed = random.shuffled(items)
            return "\(mixed) \(random.next())"
        }())
    }
}
for number in 0..<40 {
    for tone in [nil, 0, 5] as [Int?] {
        probe("look \(number) \(String(describing: tone))", PlayerAppearance(playerID: "player-\(number)", skinTone: tone).spokenSummary)
    }
}''',

"K3": r'''let sets: [[SituationalCoachingHint: Int]] = [[:], [.dive: 2, .spin: 3], [.dive: 2, .spin: 3, .truck: 7, .hurdle: -4],
    Dictionary(uniqueKeysWithValues: SituationalCoachingHint.allCases.map { ($0, 3) })]
for (index, set) in sets.enumerated() {
    let counts = CoachingHintRetirementCounts(counts: set)
    probe("retired \(index)", counts.retiredHints.map(\.rawValue))
    probe("progress \(index)", counts.progressText)
    for hint in SituationalCoachingHint.allCases { probe("remaining \(index) \(hint.rawValue)", counts.remaining(for: hint)) }
    for hint in [SituationalCoachingHint.spin, .dive, .meshRead] {
        probe("reset \(index) \(hint.rawValue)", { () -> String in
            var changed = counts
            changed.reset(hint)
            return "\(changed.counts[hint] == nil) \(changed.count(for: hint)) \(changed.retiredHints.map(\.rawValue)) \(changed.isValid) \(changed.progressText)"
        }())
    }
}
for text in ["north end", "  go 49  ", "", "   ", "bad!", "eleven chars", "ab", "a b c", "abcdefghij", "a  b"] {
    for limit in [Int.min, -1, 0, 1, 2, 4, 5, 6, 10, 11, Int.max] {
        probe("fit \(text)|\(limit)", "[" + ClubEndZoneLabel.fitted(text, abbreviation: "CHI", limit: limit) + "]")
    }
}
probe("fit long abbreviation", "[" + ClubEndZoneLabel.fitted("bad!", abbreviation: "long abbreviation", limit: 4) + "]")
for roof in [StadiumRoof.openAir, .fixed, .retractable, .canopy] { probe("roof \(roof)", roof.title) }''',

"K4": r'''for seed in [0, 7, 99] as [UInt64] {
    for percent in [Int.min, -1, 0, 1, 5, 50, 95, 99, 100, 101, Int.max] {
        probe("chance \(seed) \(percent)", { () -> String in
            var random = SeededRandom(seed: seed)
            var draws: [Bool] = []
            for _ in 0..<12 { draws.append(random.chance(percent: percent)) }
            return "\(draws) \(random.next())"
        }())
    }
    for style in ClubOffensiveStyle.allCases {
        for adjustment in [Int.min, -200, -36, -35, -1, 0, 1, 22, 23, 200, Int.max] {
            probe("call \(seed) \(style.rawValue) \(adjustment)", { () -> String in
                var random = SeededRandom(seed: seed)
                var calls: [Bool] = []
                for _ in 0..<12 { calls.append(style.callsPass(using: &random, adjustment: adjustment)) }
                return "\(calls) \(random.next())"
            }())
        }
    }
    probe("default \(seed)", { () -> String in
        var random = SeededRandom(seed: seed)
        let call = ClubOffensiveStyle.balanced.callsPass(using: &random)
        return "\(call) \(random.next())"
    }())
}''',

"K5": r'''for background in ["#000000", "#FFFFFF", "#ffffff", "777777", "#808080", "#7A7A7A", "#1C6342", "not a color", "", "#12345", "#GGGGGG"] {
    probe("text \(background)", ClubUniformResolver.readableText(on: background))
}
var clubs = LeagueCatalog.clubs
clubs.append(Club(id: "LGT", name: "Light", primaryColor: "#FAFAFA"))
clubs.append(Club(id: "MID", name: "Mid", primaryColor: "#808080"))
clubs.append(Club(id: "BAD", name: "Bad", primaryColor: "oops", secondaryColor: "#FFFFFF"))
for club in clubs {
    probe("board \(club.id)", "\(club.scoreboardColors.background) \(club.scoreboardColors.text) \(club.scoreboardContrast)")
}''',

"K6": r'''let uniform = ClubUniform(jersey: "#111111", trim: "#C83803", helmet: "#222222", pants: "#333333",
    helmetPreset: .primary, pantsPreset: .secondary, number: "#FFFFFF", preset: .primary)
let kits = ClubUniformResolver.resolve(home: LeagueCatalog.clubs[0], away: LeagueCatalog.clubs[1])
for accent in PlayerAppearance.Equipment.Accent.allCases {
    probe("accent \(accent)", "\(uniform.accentColor(accent)) \(kits.home.accentColor(accent)) \(kits.away.accentColor(accent))")
}
for number in 0..<60 {
    let equipment = PlayerAppearance(playerID: "p\(number)").equipment
    probe("colors \(number)", "\(equipment.colors(for: uniform)) \(equipment.colors(for: kits.away))")
}''',
}
LIVE = {key: replace(goal, probes=(_rust_probes if goal.source == "swarmspace" else _swift_probes)(_PROBES[key]))
        for key, goal in LIVE.items()}

_SH = "#!/bin/sh\n"
DRY = {
"D1": Goal(
    "separable", "fixture", (("left.txt",), ("right.txt",)),
    "Replace the placeholder in left.txt with the single line 'left ready' and the "
    "placeholder in right.txt with the single line 'right ready'.",
    "left.txt holds exactly: left ready\nright.txt holds exactly: right ready",
    dict(gate=_SH+"test -f left.txt && test -f right.txt\n",
         example=_SH+"grep -qx 'left ready' left.txt && grep -qx 'right ready' right.txt\n",
         hidden=_SH+"test \"$(cat left.txt right.txt)\" = \"$(printf 'left ready\\nright ready')\"\n"),
    solution={"left.txt": "left ready\n", "right.txt": "right ready\n"}),
"D2": Goal(
    "coupled", "fixture", (("parts.txt",), ("total.txt",)),
    "Record the two parts 3 and 4, one per line, in parts.txt, and their sum in total.txt.",
    "total.txt holds the sum of the lines in parts.txt",
    dict(gate=_SH+"test -f parts.txt && test -f total.txt\n",
         example=_SH+"test \"$(awk '{s+=$1} END{print s+0}' parts.txt)\" = \"$(cat total.txt)\"\n",
         hidden=_SH+"test \"$(cat parts.txt total.txt)\" = \"$(printf '3\\n4\\n7')\"\n"),
    solution={"parts.txt": "3\n4\n", "total.txt": "7\n"}, stumble=("total.txt",)),
}

ALL = {**LIVE, **DRY}
