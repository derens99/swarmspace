"""Matched restorations in pinned projects. Each pair edits a helper and its caller."""

import ast
from dataclasses import dataclass

from cases import Project
from scale import Seed
from workload import helper


@dataclass(frozen=True)
class Restoration(Project):
    final_tests: str


GRAPH = """import networkx as nx
def directed(edges):
    g = nx.DiGraph()
    g.add_edges_from(edges)
    return g"""
SYMBOLS = """from jinja2.idtracking import Symbols
s=Symbols()
s.store('x')
t=Symbols(s)
t.store('a')"""
CONTEXT = """from jinja2 import Environment
from jinja2.runtime import Context
env=Environment()
c=Context(env,{'x':1},None,{})"""

# Keep examples independent of other pairs so all four workers can run at once.
NETWORKX = [
    ("pairs", "utils/misc", "pairwise", "Yield adjacent pairs lazily, including last-to-first for cyclic=True.",
     "from networkx.utils import pairwise",
     "assert list(pairwise('abc')) == [('a','b'),('b','c')]",
     "assert list(pairwise(iter([5]), True)) == [(5,5)]",
     "assert list(pairwise([], True)) == [] and list(pairwise(iter(range(3)), True))[-1] == (2,0)"),
    ("path", "classes/function", "add_path", "Use pairwise to add an iterable path in place, preserving edge attributes and singleton nodes.",
     "import networkx as nx\ng=nx.Graph()",
     "nx.add_path(g,[1,2,3],cost=4); assert g[2][3]['cost']==4",
     "nx.add_path(g,iter('z')); assert list(g)==['z']",
     "nx.add_path(g,[]); nx.add_path(g,iter('aba')); assert set(g)=={'a','b'} and g.size()==1"),
    ("breadth", "algorithms/traversal/breadth_first_search", "bfs_edges",
     "Use generic_bfs_edges to yield discovery edges. Honor reverse, depth_limit and sort_neighbors.", GRAPH,
     "assert list(nx.bfs_edges(directed([(0,1),(1,2)]),0))==[(0,1),(1,2)]",
     "assert list(nx.bfs_edges(directed([(1,2),(0,1)]),2,reverse=True,depth_limit=1))==[(2,1)]",
     "assert list(nx.bfs_edges(directed([(0,2),(0,1),(1,2)]),0,sort_neighbors=sorted))==[(0,1),(0,2)]"),
    ("reachable", "algorithms/dag", "descendants", "Collect reachable nodes using bfs_edges. Exclude the source.", GRAPH,
     "assert nx.descendants(directed([(0,1),(1,2)]),0)=={1,2}",
     "assert nx.descendants(directed([(1,2),(2,1)]),1)=={2}",
     "assert nx.descendants(directed([(1,2),(3,1)]),2)==set()"),
    ("weak", "algorithms/components/weakly_connected", "is_weakly_connected",
     "Use the first weak component to decide connectivity. Follow NetworkX's null graph error convention.", GRAPH,
     "assert nx.is_weakly_connected(directed([(1,2),(3,2)]))",
     "assert not nx.is_weakly_connected(directed([(0,1),(2,3)]))",
     "import pytest\nwith pytest.raises(nx.NetworkXPointlessConcept): nx.is_weakly_connected(nx.DiGraph())"),
    ("tree", "algorithms/tree/recognition", "is_tree",
     "Check edge count and connectivity, using weak connectivity for directed graphs. Preserve the empty graph exception.", GRAPH,
     "assert nx.is_tree(directed([(1,2),(3,2)]))",
     "assert not nx.is_tree(directed([(0,1),(1,0),(2,3)]))",
     "assert nx.is_tree(nx.Graph([(1,2)])) and not nx.is_tree(nx.MultiGraph([(1,2),(1,2)]))"),
    ("strong", "algorithms/components/strongly_connected", "is_strongly_connected",
     "Use the first strongly connected component. Preserve the NetworkX null graph exception and message.", GRAPH,
     "assert nx.is_strongly_connected(directed([(1,2),(2,1)]))",
     "assert not nx.is_strongly_connected(directed([(0,1),(1,2)]))",
     "import pytest\nwith pytest.raises(nx.NetworkXPointlessConcept): nx.is_strongly_connected(nx.DiGraph())"),
    ("euler", "algorithms/euler", "is_eulerian",
     "Use degree parity and connectivity for undirected graphs, balanced degrees and strong connectivity for directed ones.", GRAPH,
     "assert nx.is_eulerian(directed([(1,2),(2,1)]))",
     "assert not nx.is_eulerian(directed([(1,2),(2,1),(3,3)]))",
     "assert nx.is_eulerian(nx.Graph([(1,2),(2,3),(3,1)])) and not nx.is_eulerian(nx.Graph([(1,2)]))"),
]

JINJA = [
    ("quote", "utils", "url_quote",
     "Implement URL quoting for text, bytes and other objects. Preserve slashes except in query mode, where spaces become plus.",
     "from jinja2.utils import url_quote as q",
     "assert q('x/y z')=='x/y%20z'", "assert q(b'a/b c', for_qs=True)=='a%2Fb+c'",
     "assert q(42)=='42' and q('é',charset='latin1')=='%E9'"),
    ("query", "filters", "do_urlencode",
     "Use url_quote for scalar paths and encode mappings or iterables of pairs as query strings, preserving order.",
     "from jinja2.filters import do_urlencode as encode",
     "assert encode({'a b':'c/d'})=='a+b=c%2Fd'", "assert encode(12)=='12' and encode('x/y')=='x/y'",
     "assert encode(iter([('x',1),('x',2)]))=='x=1&x=2'"),
    ("stores", "idtracking", "Symbols.dump_stores",
     "Map stored names to self.find_ref values, visiting inner to outer scopes, sorted within each and keeping first occurrences.", SYMBOLS,
     "assert s.dump_stores()=={'x':'l_0_x'}", "assert list(t.dump_stores())==['a','x']",
     "t.store('x'); assert t.dump_stores()['x']==t.find_ref('x') and Symbols().dump_stores()=={}"),
    ("locals", "compiler", "CodeGenerator.dump_local_context",
     "Emit a Python dict expression from frame.symbols.dump_stores(). Use repr keys, unquoted variable targets and comma-space separators.",
     SYMBOLS+"\nfrom types import SimpleNamespace\nfrom jinja2.compiler import CodeGenerator\ndef emit(obj): return CodeGenerator.dump_local_context(None, SimpleNamespace(symbols=obj))",
     """assert emit(s)=="{'x': l_0_x}" """, """assert emit(t)=="{'a': l_1_a, 'x': l_0_x}" """,
     "assert emit(Symbols())=='{}'"),
    ("token", "lexer", "Token.test_any", "Test whether any supplied token expression matches via self.test.",
     "from jinja2.lexer import Token\nt=Token(1,'name','foo')",
     "assert t.test_any('name:bar','name:foo')", "assert not t.test_any('name:baz')", "assert t.test_any('name') and not t.test_any()"),
    ("imports", "parser", "Parser.parse_import_context",
     "Use test_any and lookahead to consume with context or without context. Otherwise keep tokens and use default. Return the updated node.",
     "from jinja2 import Environment\ndef parse(s): return Environment().parse('{% '+s+' %}').body[0].with_context",
     """assert parse("import 'x' as x with context")""", """assert not parse("include 'x' without context")""",
     """assert parse("include 'x'") and not parse("import 'x' as x")"""),
    ("context", "runtime", "Context.get_all", "Combine parent and vars with local precedence. Reuse the nonempty mapping when the other is empty.", CONTEXT,
     "assert c.get_all()=={'x':1}", "c.vars['x']=5; assert c.get_all()=={'x':5} and c.parent['x']==1",
     "assert c.get_all() is c.parent; c.parent.clear(); c.vars['k']=1; assert c.get_all() is c.vars"),
    ("debug", "ext", "DebugExtension._render",
     "Pretty-print a dictionary of context.get_all(), sorted filter names and sorted test names under context, filters and tests. Use compact depth 3.",
     CONTEXT+"\nfrom jinja2.ext import DebugExtension\nd=DebugExtension(env)\nenv.filters={'z':1,'a':2}; env.tests={'y':1,'b':2}",
     """assert "'context': {'x': 1}" in d._render(c)""", """assert "'filters': ['a', 'z']" in d._render(c)""",
     """assert "'tests': ['b', 'y']" in d._render(c)"""),
]

WERKZEUG = [
    ("number", "_internal", "_plain_int", "Use the module's regex on stripped text and raise ValueError for invalid input.",
     "from werkzeug._internal import _plain_int as number",
     "assert number(' 42 ')==42", "assert number('-20')==-20",
     "import pytest\nfor value in ['2_0','+1','４']:\n    with pytest.raises(ValueError): number(value)"),
    ("length", "sansio/utils", "get_content_length", "Use _plain_int to parse lengths. Return None for streaming and zero for invalid or negative values.",
     "from werkzeug.sansio.utils import get_content_length as length",
     "assert length('12')==12", "assert length('-2')==0 and length('+2')==0",
     "assert length('5','chunked') is None and length() is None and length(' 5 ')==5"),
    ("headers", "datastructures/headers", "Headers.getlist",
     "Look up all case-insensitive matches in order. With a type converter, discard ValueError conversions.",
     "from werkzeug.datastructures import Headers\nh=Headers([('X','1'),('x','bad'),('X','3')])",
     "assert h.getlist('x')==['1','bad','3']", "assert h.getlist('X',int)==[1,3]",
     "assert h.getlist('none')==[] and h.getlist('x',str)==['1','bad','3']"),
    ("cookies", "sansio/request", "Request.cookies",
     "Combine every Cookie header via headers.getlist and parse_cookie with the request's dict_storage_class.",
     "from werkzeug.sansio.request import Request\nfrom werkzeug.datastructures import Headers\ndef cookies(*values): return Request('GET','http',None,'','/',b'',Headers([('Cookie',v) for v in values]),None).cookies",
     "assert cookies('x=a','b=c')['b']=='c'", "assert cookies('x=1','x=2').getlist('x')==['1','2']",
     "assert not cookies() and cookies('k=v; z=b')['z']=='b'"),
    ("listing", "http", "parse_list_header",
     "Parse comma-separated HTTP values with parse_http_list and strip matching double quotes around items.",
     "from werkzeug.http import parse_list_header as parse",
     """assert parse('a, "b,c"')==['a','b,c']""", "assert parse('')==[]",
     """assert parse('a,b, "c"')==['a','b','c']"""),
    ("forwarded", "middleware/proxy_fix", "ProxyFix._get_real_value",
     "Use parse_list_header and select the trusted-th value from the right. Return None for zero, absent input or too few entries.",
     "from werkzeug.middleware.proxy_fix import ProxyFix\nget=ProxyFix(None)._get_real_value",
     "assert get(2,'a,b,c')=='b'", "assert get(0,'a') is None and get(3,'a,b') is None",
     """assert get(1,None) is None and get(2,'"a,b", c')=='a,b'"""),
    ("encode", "urls", "_urlencode",
     """Use iter_multi_items and urlencode. Omit None values and keep !$'()*,/:;?@ safe.""",
     "from werkzeug.urls import _urlencode as enc",
     "assert enc({'x':['a b','c']})=='x=a+b&x=c'", "assert enc({'q':None,'x':'a/b'})=='x=a/b'",
     "assert enc([('a','?@!'),('a','+')])=='a=?@!&a=%2B'"),
    ("routing", "routing/map", "MapAdapter.encode_query_args",
     "Return a string query unchanged and pass other query arguments to _urlencode.",
     "from werkzeug.routing import Map\nencode=Map().bind('example.org').encode_query_args",
     "assert encode({'a':'v v'})=='a=v+v'", "assert encode('x=a%2Fb')=='x=a%2Fb'",
     "assert encode({'k':None,'b':['1','2']})=='b=1&b=2'"),
]

PROJECTS = {
    "networkx": (
        "networkx/networkx", "2acf1590f82757c01a57b81b8c5dfb79e60aa416", "networkx",
        "networkx/utils/tests/test_unionfind.py",
        "networkx/utils/tests/test_misc.py networkx/classes/tests/test_function.py "
        "networkx/algorithms/traversal/tests/test_bfs.py networkx/algorithms/tests/test_dag.py "
        "networkx/algorithms/components/tests/test_weakly_connected.py "
        "networkx/algorithms/components/tests/test_strongly_connected.py "
        "networkx/algorithms/tree/tests/test_recognition.py networkx/algorithms/tests/test_euler.py", NETWORKX),
    "werkzeug": (
        "pallets/werkzeug", "6389612fd1ee1bd93579eed5026e8fd471d04abd", "src/werkzeug",
        "tests/test_local.py", "tests/test_internal.py tests/test_wsgi.py tests/test_http.py "
        "tests/test_datastructures.py tests/test_urls.py tests/middleware/test_proxy_fix.py tests/test_routing.py", WERKZEUG),
    "jinja": (
        "pallets/jinja", "15206881c006c79667fe5154fe80c01c65410679", "src/jinja2",
        "tests/test_utils.py", "tests/test_filters.py tests/test_ext.py tests/test_imports.py tests/test_idtracking.py "
        "tests/test_runtime.py tests/test_lexnparse.py tests/test_compile.py", JINJA),
}


def implementation(source, symbol):
    """Locate the concrete definition, keeping decorators, signature and docstring."""
    node = ast.parse(source)
    for part in symbol.split("."):
        matches = [n for n in node.body if isinstance(n, (ast.FunctionDef, ast.ClassDef)) and n.name == part
                   and not any(ast.unparse(d).endswith("overload") for d in n.decorator_list)]
        if len(matches) != 1:
            raise ValueError(f"ambiguous target {symbol}")
        node = matches[0]
    body = node.body[1:] if ast.get_docstring(node) else node.body
    start, end = body[0].lineno - 1, body[-1].end_lineno
    return "".join(source.splitlines(keepends=True)[start:end]), " " * body[0].col_offset


def project(cache, key):
    upstream, base, prefix, tests, final, rows = PROJECTS[key]
    tasks = []
    for index, (name, module, symbol, request, setup, public, hidden, boundary) in enumerate(rows):
        path = f"{prefix}/{module}.py"
        source = helper("git", cache, "show", f"{base}:{path}").decode()
        original, indent = implementation(source, symbol)
        broken = f'{indent}raise NotImplementedError("{symbol}")\n'
        needs = (tasks[-1].name,) if index % 2 else ()
        tasks.append(Seed(name, base, path, f"Restore {symbol}. {request}", setup, public, hidden, needs,
                          original, broken, boundary))
    return Restoration(upstream, base, tests, tuple(tasks), final)
