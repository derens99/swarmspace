"""Upstream task provenance and separate public and withheld examples."""

from dataclasses import dataclass


@dataclass(frozen=True)
class Issue:
    name: str
    revision: str
    path: str
    request: str
    setup: str
    public: str
    hidden: str
    needs: tuple[str, ...] = ()


@dataclass(frozen=True)
class Project:
    upstream: str
    base: str
    tests: str
    issues: tuple[Issue, ...]


CONSTANT = """from marshmallow import fields, Schema
def load(value, data, **kw):
    return Schema.from_dict({'x': fields.Constant(value, **kw)})().load(data)['x']"""

XDG = """import os, tempfile
from pathlib import Path
from platformdirs.unix import _get_user_dirs_folder
def documents(value):
    with tempfile.TemporaryDirectory() as d:
        os.environ['XDG_CONFIG_HOME'] = d
        Path(d, 'user-dirs.dirs').write_bytes(b'XDG_DOCUMENTS_DIR=' + value)
        return _get_user_dirs_folder('XDG_DOCUMENTS_DIR')"""

SQL = """import sqlparse as sql
from sqlparse import tokens as T
def token(s):
    return list(sql.lexer.tokenize(s))"""

PROJECTS = {
    "click": Project(
        "pallets/click",
        "d42f15b71757de791a5781fb179fd972da9169f5",
        # The two generator-error cases race the pager subprocess (Click #3470).
        "tests/test_utils.py tests/test_commands.py tests/test_options.py tests/test_basic.py -W error "
        "-k 'not (test_echo_via_pager and (test5 or test6))'",
        (
            Issue(
                "echo",
                "4d3db84b251518e97299a38a5ca4bab3d01873a2",
                "src/click/utils.py",
                "Make echo of empty bytes honor binary streams and the newline option.",
                "from io import BytesIO\nfrom click import echo\nb = BytesIO()",
                r"echo(b'', b); assert b.getvalue() == b'\n'",
                r"echo(b'', b, nl=False); echo(b'abc', b); echo(b'', b); assert b.getvalue() == b'abc\n\n'",
            ),
            Issue(
                "deprecated",
                "82f377c547e1867d073f02bb8f476214d07e245b",
                "src/click/core.py",
                "Avoid extra spaces before deprecation labels on commands and options with no help text.",
                "import click as c\nctx = c.Context(c.Command('app'))",
                "assert c.Option(['--x'], help='', deprecated=True).get_help_record(ctx)[1] == '(DEPRECATED)'",
                r"""assert '\n  (DEPRECATED: old)' in c.Command('cmd', help='', deprecated='old').get_help(ctx)
assert c.Option(['--y'], help='', deprecated='old').get_help_record(ctx)[1] == '(DEPRECATED: old)'""",
            ),
            Issue(
                "metavar",
                "762c97eef7c1b3779678992f26a553a2a8c80793",
                "src/click/core.py",
                "Use one set of brackets for optional and variadic Choice and DateTime argument metavars.",
                """import click as c
def label(t, n=1):
    return c.Argument(['item'], type=t, required=False, nargs=n).make_metavar(c.Context(c.Command('app')))""",
                "assert label(c.Choice(['a','b'])) == '[a|b]'",
                "assert label(c.DateTime(['%Y'])) == '[%Y]' and label(c.Choice(['red','blue']), -1) == '[red|blue]...'",
            ),
            Issue(
                "sentinel",
                "f58ca3e81424a35626c8a475eb59ab95589008ce",
                "src/click/_utils.py",
                "Keep both sentinel identities through copying, deep copying and pickle round trips.",
                "import copy, pickle\nfrom click._utils import UNSET, FLAG_NEEDS_VALUE",
                "assert pickle.loads(pickle.dumps(UNSET)) is UNSET",
                """for s in (UNSET, FLAG_NEEDS_VALUE):
    assert copy.copy(s) is copy.deepcopy(s) is s
    assert pickle.loads(pickle.dumps([s], protocol=2))[0] is s""",
            ),
        ),
    ),
    "marshmallow": Project(
        "marshmallow-code/marshmallow",
        "213ee3a020e24fb26ead3a2285ba0402c90080ce",
        "tests/test_deserialization.py tests/test_validate.py -k 'not test_oneof_options'",
        (
            Issue(
                "nullable",
                "19ca8dce2d5bde94509a4a89e495f35c695442d5",
                "src/marshmallow/fields.py",
                "Constant(None) should accept null by default and keep explicit allow_none=False.",
                CONSTANT,
                "assert load(None, {'x': None}) is None",
                """from marshmallow import ValidationError
assert load(None, {'x': None}) is load(None, {}) is None
try: load(None, {'x': None}, allow_none=False)
except ValidationError: pass
else: raise AssertionError""",
            ),
            Issue(
                "required",
                "070dde08bad456e743a0d2e1842c142a799a9568",
                "src/marshmallow/fields.py",
                "Allow required Constant fields. Return the constant even for missing or different input.",
                CONSTANT,
                "assert load(42, {}, required=True) == 42",
                "assert load('ok', {}, required=True) == load('ok', {'x': 8}, required=True) == 'ok'",
                ("nullable",),
            ),
            Issue(
                "labels",
                "65374df0c31cdc45acc4435741779298201306a2",
                "src/marshmallow/validate.py",
                "OneOf.options should ignore surplus labels and retain choices missing labels.",
                "from marshmallow.validate import OneOf",
                "assert list(OneOf([], ['extra']).options()) == []",
                """assert list(OneOf([3], ['a','b']).options()) == [('3','a')]
assert list(OneOf([1,2], ['one']).options()) == [('1','one'),('2','')]""",
            ),
            Issue(
                "enum",
                "024b5d09e9f026f0f96d220e243be69346687ce0",
                "src/marshmallow/fields.py",
                "Enum deserialization by name must reject non-member attributes with ValidationError.",
                """from enum import Enum
from marshmallow import fields, ValidationError
E = Enum('E', 'sun moon')
f = fields.Enum(E)
def rejects(s):
    try: f.deserialize(s)
    except ValidationError: return True
    return False""",
                "assert rejects('mro')",
                "assert rejects('__class__') and rejects('__members__') and f.deserialize('sun') is E.sun",
            ),
        ),
    ),
    "packaging": Project(
        "pypa/packaging",
        "959bb79c06cb883bf1ecd1ddc94a079294907e0f",
        "tests/test_utils.py tests/test_licenses.py tests/test_pylock.py",
        (
            Issue(
                "build",
                "0625596e502163179b9a82796aee82c178efc16d",
                "src/packaging/utils.py",
                "Reject newlines anywhere in a wheel build tag with InvalidWheelFilename.",
                """from packaging.utils import parse_wheel_filename, InvalidWheelFilename
def valid(tag):
    try: parse_wheel_filename(f'demo-1.0-{tag}-py3-none-any.whl')
    except InvalidWheelFilename: return False
    return True""",
                r"assert not valid('1\n')",
                r"assert not valid('7\nx') and valid('3rc')",
            ),
            Issue(
                "license",
                "2c87a33f665828b7aa0f650b1b50243b3ab95695",
                "src/packaging/licenses/__init__.py",
                "Canonicalize case variants of LicenseRef using the first suffix spelling per identifier.",
                "from packaging.licenses import canonicalize_license_expression as norm",
                "assert norm('LicenseRef-a OR LicenseRef-A') == 'LicenseRef-a OR LicenseRef-a'",
                "assert norm('licenseref-Old AND MIT OR LicenseRef-old') == 'LicenseRef-Old AND MIT OR LicenseRef-Old'",
            ),
            Issue(
                "separator",
                "fa52d7237a74effdadd4ad2627d4ca413234cac2",
                "src/packaging/pylock.py",
                "Extract wheel and sdist filenames from paths mixing both slash styles.",
                "from packaging.pylock import PackageWheel, PackageSdist",
                r"assert PackageWheel(path=r'a/b\x.whl', hashes={}).filename == 'x.whl'",
                r"""for p in [r'lib\folder/pkg.tar.gz', r'C:/dir\pkg.tar.gz']:
    assert PackageSdist(path=p, hashes={}).filename == 'pkg.tar.gz'""",
            ),
            Issue(
                "lock",
                "ae9d39c13b5f5485b6295eb100b08ef9c3dde852",
                "src/packaging/pylock.py",
                "Validate the entire pylock filename including trailing characters.",
                "from packaging.pylock import is_valid_pylock_path as ok\nfrom pathlib import Path",
                r"assert not ok(Path('pylock.dev.toml\n'))",
                r"assert ok(Path('a/pylock.ci.toml')) and not ok(Path('a/pylock.ci.toml\n'))",
            ),
        ),
    ),
    "platformdirs": Project(
        "platformdirs/platformdirs",
        "e8c70dddfaf61190c2352e097efe9a1e25905883",
        "tests/test_unix.py -k 'user_dirs and not linear_time'",
        (
            Issue(
                "drive",
                "56c0e310ed2c7ab31ecdfd834dda7c39698fa12c",
                "src/platformdirs/windows.py",
                "An extended or device drive path needs a root to be fully qualified.",
                "from platformdirs.windows import _is_fully_qualified as full",
                r"assert not full(r'\\?\C:work')",
                r"assert not full(r'\\.\D:foo') and full(r'\\?\D:\foo') and full(r'\\host\share')",
            ),
            Issue(
                "bare",
                "6e7f7e8c017ddd3f03e5a586b5de4eb9c7bc68fa",
                "src/platformdirs/unix.py",
                "Unescape backslashes in unquoted user-dirs paths like the shell. Preserve quoted semantics.",
                XDG,
                r"assert documents(b'/docs\\ 2\n') == '/docs 2'",
                r"""assert documents(b'/srv/a\\#b\\ c # note\n') == '/srv/a#b c'
assert documents(b'"/srv/a\\ b"\n') == r'/srv/a\ b'""",
            ),
            Issue(
                "carriage",
                "6b9bddf38b66cbc1abbf1fc599e61222405fa2e4",
                "src/platformdirs/unix.py",
                "Preserve embedded carriage returns in quoted paths while accepting CRLF and terminal CR.",
                XDG,
                r"""assert documents(b'"/a\rb"\n') == '/a\rb'""",
                r"""assert documents(b'"/dir\rx"\r\n') == '/dir\rx' and documents(b'/dir\r') == '/dir'""",
            ),
            Issue(
                "linebreak",
                "786757ff6cd876094b985eb851c324d96f44fdbf",
                "src/platformdirs/unix.py",
                "Drop a bare backslash before a line ending but keep a literal final backslash at EOF.",
                XDG,
                r"assert documents(b'/docs\\\n') == '/docs'",
                r"assert documents(b'/k\\\r\n') == '/k' and documents(b'/k\\') == '/k\\'",
                ("bare", "carriage"),
            ),
        ),
    ),
    "sqlparse": Project(
        "andialbrecht/sqlparse",
        "073099d963e904ca45817e85d10bd81bf2b4373a",
        "tests/test_split.py tests/test_tokenize.py tests/test_format.py -k 'not test_parse_nulls'",
        (
            Issue(
                "trigger",
                "791e25de46f443597d99314cfd1a68217bcaf970",
                "sqlparse/engine/statement_splitter.py",
                "Keep a trigger with several CASE expressions inside BEGIN/END together when splitting statements.",
                SQL
                + """\ndef trigger(n):
    return 'CREATE TRIGGER tr AFTER UPDATE ON t BEGIN ' + 'UPDATE t SET x=(CASE WHEN x=1 THEN 0 END); ' * n + 'END;'""",
                "assert sql.split(trigger(2)) == [trigger(2)]",
                "assert sql.split(trigger(3) + ' SELECT 2;') == [trigger(3), 'SELECT 2;']",
            ),
            Issue(
                "spaces",
                "0c4902f3f7aafa8c2e63a375ec307c210842f543",
                "sqlparse/filters/others.py",
                "strip_whitespace should also trim whitespace inside grouped parentheses containing WHERE.",
                SQL,
                "assert sql.format('( where i = 1  ) from', strip_whitespace=True) == '(where i = 1) from'",
                "assert sql.format('( WHERE a = b    ) FROM t', strip_whitespace=True) == '(WHERE a = b) FROM t'",
            ),
            Issue(
                "ordering",
                "b126ba5b2004474e9ad899456c077f976b761319",
                "sqlparse/keywords.py",
                "Tokenize NULLS FIRST/LAST, optionally preceded by ASC/DESC, as a single Keyword.Order.",
                SQL,
                "assert token('NULLS LAST') == [(T.Keyword.Order, 'NULLS LAST')]",
                "assert all(token(s) == [(T.Keyword.Order,s)] for s in ('ASC NULLS LAST','desc nulls first','NULLS FIRST'))",
            ),
            Issue(
                "extension",
                "e48000a5d76ff4d762821708f99ca90962e25f46",
                "sqlparse/keywords.py",
                "Classify PostgreSQL EXTENSION as a keyword in any case, preserving longer identifiers.",
                SQL,
                "assert token('EXTENSION') == [(T.Keyword,'EXTENSION')]",
                "assert token('extension')[0][0] is T.Keyword and token('extension_id')[0][0] is T.Name",
            ),
        ),
    ),
}
