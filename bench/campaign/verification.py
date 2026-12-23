"""Trusted boundary checks kept out of prompts, local acceptance and retries."""

import json

from scale import Seed
from complex_cases import Fixture
from complex_checks import differential
from workload import SWARM, WRAPPER, call, git, example_command

# Freeze these before the campaign. Exercise different inputs from the
# final withheld examples, including both sides of multi-part requirements.
BOUNDARIES = {
    "echo": r"""echo(b'', b, nl=False); assert b.tell() == 0
echo(b'', b, nl=True); echo(b'', b, nl=True); assert b.getvalue() == b'\n\n'""",
    "deprecated": r"""assert '\n  (DEPRECATED)\n' in c.Command('test', help='', deprecated=True).get_help(ctx)
assert c.Option(['--quiet'], help='', deprecated='use -q').get_help_record(ctx)[1] == '(DEPRECATED: use -q)'""",
    "metavar": """assert label(c.DateTime(['%d']), -1) == '[%d]...'
assert label(c.Choice(['one'])) == '[one]'""",
    "sentinel": """pair = (FLAG_NEEDS_VALUE, UNSET)
for a,b in zip(pair,pickle.loads(pickle.dumps(copy.deepcopy(pair),protocol=4))): assert a is b""",
    "nullable": """from marshmallow import ValidationError
assert fields.Constant(None).deserialize(None) is None
try: fields.Constant(None,allow_none=False).deserialize(None)
except ValidationError: pass
else: raise AssertionError""",
    "required": """assert load(False, {}, required=True) is False
assert load(False, {'x':True}, required=True) is False""",
    "labels": """assert list(OneOf(['x','y'],['A','B','C']).options()) == [('x','A'),('y','B')]
assert list(OneOf(['x','y','z'],['A']).options())[-1] == ('z','')""",
    "enum": """assert rejects('__name__') and rejects('__doc__') and f.deserialize('moon') is E.moon""",
    "build": r"""assert valid('92post') and not valid('92post\n') and not valid('9\npost')""",
    "license": """assert norm('LicenseRef-Foo OR LicenseRef-BAR AND LicenseRef-foo OR LicenseRef-bar') == 'LicenseRef-Foo OR LicenseRef-BAR AND LicenseRef-Foo OR LicenseRef-BAR'""",
    "separator": r"""for cls, name in [(PackageSdist,'s.zip'),(PackageWheel,'w.whl')]:
    assert cls(path='d\\one/more\\'+name,hashes={}).filename == name""",
    "lock": r"""assert ok(Path('pylock.toml')) and not ok(Path('pylock.build.toml\n')) and not ok(Path('pylock.toml.bak'))""",
    "drive": r"""for p in (r'\\?\Z:',r'\\.\Z:'):
    assert not full(p+'tmp') and full(p+'\\tmp')""",
    "bare": r"""assert documents(b'/a\\ b\\ c\n') == '/a b c'
assert documents(b'"/a\\ b\\ c"\n') == r'/a\ b\ c'""",
    "carriage": r"""assert documents(b'"/a\rb\rc"\r\n') == '/a\rb\rc' and documents(b'/p\r') == '/p'""",
    "linebreak": r"""for suffix in (b'\n',b'\r\n',b''):
    assert documents(b'/two/files\\'+suffix) == ('/two/files' if suffix else '/two/files\\')""",
    "trigger": """assert sql.split('SELECT 1; '+trigger(4)+' SELECT 5;') == ['SELECT 1;',trigger(4),'SELECT 5;']""",
    "spaces": """assert sql.format('(  WHERE col = 42   ) FROM z', strip_whitespace=True) == '(WHERE col = 42) FROM z'""",
    "ordering": """for s in ('NuLlS FiRsT','DESC NULLS LAST','asc nulls first'): assert token(s) == [(T.Keyword.Order,s)]""",
    "extension": """assert token('Extension') == [(T.Keyword,'Extension')] and token('extensions')[0][0] is T.Name""",
}


def verify(repo, base, head, project, folder):
    before, after = (git(repo, "rev-parse", ref) for ref in (base, head))
    cmd = [SWARM, "verify", repo, before + ".." + after, "--gate-wrapper", WRAPPER, "--json"]
    names = [i.name for i in project.issues]
    for name in names:
        cmd.extend(["--independent", folder / f"{name}.md"])
    code, data = call(cmd, timeout=300)
    if code not in (0, 1) or not data.startswith(b"{"):
        raise RuntimeError(f"independent verification failed in {repo}: {data[-500:]!r}")
    report = json.loads(data)
    rows = report["checks"]
    if (
        (report["base"], report["head"]) != (before, after)
        or [r["name"] for r in rows] != names
        or any(r["before"] is not False or type(r["after"]) is not bool for r in rows)
        or (code == 0) != all(r["after"] for r in rows)
    ):
        raise ValueError(f"invalid independent evidence in {repo}: {report}")
    return {r["name"]: r["after"] for r in rows}


def freeze(repo, project, folder):
    folder.mkdir(parents=True)
    boundaries = differential(project.issues) if isinstance(project, Fixture) else (
        i.boundary if isinstance(i, Seed) else BOUNDARIES[i.name] for i in project.issues
    )
    for issue, boundary in zip(project.issues, boundaries, strict=True):
        command = example_command(issue, boundary)
        (folder / f"{issue.name}.md").write_text(f"---\nname: {issue.name}\naccept: {command}\n---\n")
    result = verify(repo, "HEAD^", "HEAD", project, folder)
    if not all(result.values()):
        raise ValueError(f"reference failed independent checks in {repo}: {result}")
