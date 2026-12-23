"""Pinned, seeded maintenance backlogs. The NetworkX diagnostic is kept separate."""

import json
import shlex
from dataclasses import dataclass

from cases import Project
from scale import Seed


@dataclass(frozen=True)
class Repair(Seed):
    public_test: str = ""


@dataclass(frozen=True)
class Backlog(Project):
    final_tests: str


PYDASH = "a1b9b287a3004ccd0291575cf17aab5291cb6c84"
UNDERSCORE = "6b47c22d0271cc166391de342a71b024a609a48c"


def py(module, name, before, after, request, public, hidden, boundary):
    def check(example):
        return f"assert m.{name}({example}"

    return Repair(name.replace("_", ""), PYDASH, f"src/pydash/{module}.py",
                  f"Fix {name}. {request}", "import pydash as m", check(public), check(hidden),
                  original=before, broken=after, boundary=check(boundary),
                  public_test=f"tests/test_{module}.py::test_{name}")


# Each row defines one regression plus three separately evaluated contracts.
PYTHON = (
    py("arrays", "chunk", "chunks = (len(array) + size - 1)", "chunks = (len(array) + size - 2)",
       "Preserve the final short chunk.", "[1,2,3],2)==[[1,2],[3]]", "[0],4)==[[0]]", "[1],1)==[[1]]"),
    py("arrays", "drop", "return drop_while(array, lambda _, index: index < n)",
       "return drop_while(array, lambda _, index: index <= n)",
       "Skip exactly n values.", "[2,3],1)==[3]", "[1],0)==[1]", "[0,0,9],2)==[9]"),
    py("arrays", "drop_right", "drop_right_while(array, lambda _, index: (length - index) <= n)",
       "drop_right_while(array, lambda _, index: (length - index) < n)",
       "Drop n trailing values.", "[1,2],1)==[1]", "[1],1)==[]", "[1,2,3],2)==[1]"),
    py("arrays", "take", "return take_while(array, lambda _, index: index < n)",
       "return take_while(array, lambda _, index: index <= n)",
       "Limit the prefix to n.", "[1,2],1)==[1]", "[0],0)==[]", "[None,1,2],2)==[None,1]"),
    py("arrays", "take_right", "take_right_while(array, lambda _, index: (length - index) <= n)",
       "take_right_while(array, lambda _, index: (length - index) < n)",
       "Keep n trailing values.", "[1,2],1)==[2]", "[0],1)==[0]", "[1,2,3],2)==[2,3]"),
    py("arrays", "compact", "[item for item in array if item]", "[item for item in array if item is not None]",
       "Remove all falsy values.", "[0,1])==[1]", "['',2])==[2]", "[False,[],{}])==[]"),
    py("numerical", "ceil", "rounder(math.ceil, x", "rounder(math.trunc, x",
       "Round upwards.", "1.1)==2", "0.01)==1", "1.21,1)==1.3"),
    py("numerical", "floor", "rounder(math.floor, x, precision, shift_exactly=True)",
       "rounder(round, x, precision, shift_exactly=True)",
       "Round downwards.", "1.9)==1", "-0.1)==-1", "1.29,1)==1.2"),
    py("numerical", "clamp", "max(min(x, upper), lower)", "min(min(x, upper), lower)",
       "Respect both bounds.", "8,1,5)==5", "3,0,8)==3", "-3,-9,-4)==-4"),
    py("numerical", "multiply", "multiplicand, operator.mul", "multiplicand, operator.add",
       "Return the product.", "3,4)==12", "-2,3)==-6", "5,0)==0"),
    py("numerical", "subtract", "subtrahend, operator.sub", "subtrahend, operator.add",
       "Subtract the second argument.", "5,3)==2", "0,-4)==4", "-2,2)==-4"),
    py("collections", "count_by", "ret[result[0]] += 1", "ret[result[0]] += 2",
       "Count matching keys once per item.", "[1,1])=={1:2}", "['a'])=={'a':1}", "[1,-1],abs)=={1:2}"),
    py("collections", "every", "return all(result for result, _, _, _ in iteriteratee(collection, predicate))",
       "return all(not result for result, _, _, _ in iteriteratee(collection, predicate))",
       "Require all values to satisfy the predicate.", "[1,2],bool)", "[0],bool) is False", "[-1],lambda x:x<0)"),
    py("collections", "some", "return any(result for result, _, _, _ in iteriteratee(collection, predicate))",
       "return any(not result for result, _, _, _ in iteriteratee(collection, predicate))",
       "Recognize any passing value.", "[1,2],bool)", "[0],bool) is False", "[-1],lambda x:x<0)"),
    py("collections", "find_last", "iteriteratee(collection, predicate, reverse=True)",
       "iteriteratee(collection, predicate, reverse=False)",
       "Return the last match.", "[1,2],bool)==2", "[1,0,3],bool)==3", "[2,3,4],lambda x:x%2==0)==4"),
    py("collections", "reject", "in iteriteratee(collection, predicate) if not is_true]",
       "in iteriteratee(collection, predicate) if is_true is None]",
       "Preserve values failing the predicate.", "[0,1],bool)==[0]", "[None],bool)==[None]", "[1,2],lambda x:x>1)==[1]"),
    py("strings", "camel_case", "in compounder(text))\n    return text[:1].lower()", "in compounder(text))\n    return text[:1].upper()",
       "Start lower camel case with lowercase.", "'Foo bar')=='fooBar'", "'x')=='x'", "'FOO-BAR')=='fooBar'"),
    py("strings", "kebab_case", '"-".join(word.lower() for word in compounder(text) if word)',
       '".".join(word.lower() for word in compounder(text) if word)',
       "Use hyphen separators.", "'foo bar')=='foo-bar'", "'a_b')=='a-b'", "'fooBar')=='foo-bar'"),
    py("strings", "repeat", "pyd.to_string(text) * int(n)", "pyd.to_string(text) * (int(n)+1)",
       "Repeat exactly n times.", "'x',2)=='xx'", "'ab',0)==''", "7,1)=='7'"),
    py("strings", "pad_start", "length - len(text), from_end=True) + text", "length - len(text) + 1, from_end=True) + text",
       "Reach the requested width on the left.", "'x',2)==' x'", "'a',3,'0')=='00a'", "'ab',2)=='ab'"),
    py("strings", "pad_end", "return text + _make_padding(chars, length - len(text))",
       "return text + _make_padding(chars, length - len(text) + 1)",
       "Reach the requested width on the right.", "'x',2)=='x '", "'a',3,'0')=='a00'", "'ab',2)=='ab'"),
    py("predicates", "is_negative", "is_number(value) and value < 0", "is_number(value) and value < 1",
       "Exclude zero and positive fractions.", "0) is False", "0.25) is False", "-0.0) is False"),
    py("predicates", "is_positive", "is_number(value) and value > 0", "is_number(value) and value > -1",
       "Exclude zero and negative fractions.", "0) is False", "-0.25) is False", "-0.0) is False"),
    py("predicates", "is_increasing", "is_monotone(value, operator.le)", "is_monotone(value, operator.__lt__)",
       "Allow ties in a nondecreasing sequence.", "[1,1])", "[1,1,2])", "[-1,0,0])"),
    py("predicates", "is_decreasing", "is_monotone(value, operator.ge)", "is_monotone(value, operator.__gt__)",
       "Allow ties in a nonincreasing sequence.", "[2,2])", "[3,2,2])", "[0,0,-1])"),
    py("predicates", "is_odd", "value % 2 != 0", "value % 2 == 2",
       "Recognize odd integers.", "1)", "-3)", "101)"),
    py("objects", "keys", "return [key for key, _ in iterator(obj)]", "return [key for key, _ in iterator(obj)][1:]",
       "Include the first key.", "{'x':0})==['x']", "{1:2})==[1]", "{'a':1,'b':2})==['a','b']"),
    py("objects", "values", "return [value for _, value in iterator(obj)]", "return [value for _, value in iterator(obj)][:-1]",
       "Include the last value.", "{'x':0})==[0]", "{1:2})==[2]", "{'a':1,'b':2})==[1,2]"),
    py("objects", "invert", "{value: key for key, value in iterator(obj)}", "{value: value for key, value in iterator(obj)}",
       "Map values back to their keys.", "{'x':1})=={1:'x'}", "{1:0})=={0:1}", "{1:3,2:3})=={3:2}"),
    py("utilities", "times", "for index in range(n)]", "for index in range(n+1)]",
       "Call the iteratee n times.", "2)==[0,1]", "0)==[]", "1,str)==['0']"),
)


def js(module, name, before, after, request, public, hidden, boundary, needs=()):
    def check(example):
        return f"assert.deepStrictEqual(f({example})"

    setup = f"import f from './modules/{name}.js'; import assert from 'node:assert/strict';"
    return Repair(name.lower(), UNDERSCORE, f"modules/{name}.js", f"Fix {name}. {request}",
                  setup, check(public), check(hidden), needs, before, after, check(boundary), f"{module}/{name}")


JS = (
    js("arrays", "initial", "array.length - (n", "array.length - 1 - (n",
       "Remove exactly n values from the end.", "[1,2]),[1]", "[1,2,3],2),[1]", "[1],0),[1]"),
    js("arrays", "first", "array.length - n", "array.length - n + 1",
       "Keep the first n values.", "[1,2],1),[1]", "[0],1),[0]", "[3,4,5],2),[3,4]", ("initial",)),
    js("arrays", "rest", "? 1 : n", "? 2 : n + 1",
       "Skip n values and default to one.", "[1,2]),[2]", "[0],0),[0]", "[1,2,3],2),[3]"),
    js("arrays", "last", "array.length - n", "array.length - n + 1",
       "Return the last n values.", "[1,2],1),[2]", "[3,4],2),[3,4]", "[1,2,3],2),[2,3]", ("rest",)),
    js("arrays", "chunk", "var i = 0", "var i = 1",
       "Start with the first element.", "[1,2],1),[[1],[2]]", "[0],3),[[0]]", "[1,2,3],2),[[1,2],[3]]"),
    js("arrays", "compact", "filter(array, Boolean)", "filter(array, isFinite)",
       "Discard falsy items.", "[0,1]),[1]", "[null,3]),[3]", "['x',false]),['x']"),
    js("arrays", "range", "Math.ceil", "Math.floor",
       "Include the last partial step.", "0,5,2),[0,2,4]", "2,1,-2),[2]", "-1,5,4),[-1,3]"),
    js("arrays", "difference", "!contains(rest, value)", "contains(rest, value)",
       "Exclude members of the other arrays.", "[1,2],[2]),[1]", "[1,1],[]),[1,1]", "[0],[0]),[]"),
    js("arrays", "without", "difference(array, otherArrays)", "difference(array, otherArrays.slice(1))",
       "Exclude every supplied value.", "[1,2],1),[2]", "[0,0,4],0),[4]", "[1,2,3],1,2),[3]", ("difference",)),
    js("functions", "negate", "!predicate.apply", "predicate.apply",
       "Invert a predicate result.", "Boolean)(1),false", "Boolean)(0),true", "x=>x<1)(2),true"),
    js("collections", "reject", "negate(cb(predicate))", "cb(predicate)",
       "Discard values for which the predicate passes.", "[0,1],Boolean),[0]", "[3],Boolean),[]", "[1,2,3],x=>x%2),[2]", ("negate",)),
    js("collections", "every", "var index = 0", "var index = 1",
       "Test the first value too.", "[0,1],Boolean),false", "[false]),false", "{a:0,b:1}),false"),
    js("collections", "some", "var index = 0", "var index = 1",
       "Include the first value.", "[true]),true", "[3,0],Boolean),true", "{x:1,y:0}),true"),
    js("collections", "partition", "pass ? 0 : 1", "pass ? 1 : 0",
       "Put matching values in the first group.", "[0,1],Boolean),[[1],[0]]", "[0]),[[],[0]]", "[1,2,3],x=>x<3),[[1,2],[3]]"),
    js("collections", "pluck", "property(key)", "property([key, key])",
       "Read each direct property.", "[{a:1}],'a'),[1]", "[{x:0}],'x'),[0]", "[[1],[2]],0),[1,2]"),
    js("collections", "min", "value < result", "value > result",
       "Find the least value.", "[4,2]),2", "[-1]),-1", "{x:0,y:1}),0", ("range",)),
    js("collections", "max", "value > result", "value < result",
       "Find the greatest value.", "[4,2]),4", "[-1]),-1", "{x:0,y:1}),1", ("range",)),
    js("collections", "size", "obj.length : keys", "obj.length + 1 : keys",
       "Report the exact length.", "[1]),1", "[]),0", "'ab'),2"),
    js("objects", "pairs", "[_keys[i], obj[_keys[i]]]", "[obj[_keys[i]], _keys[i]]",
       "List keys before values.", "{x:1}),[['x',1]]", "{a:0}),[['a',0]]", "{b:false}),[['b',false]]"),
    # The upstream object round trip calls pairs. Test it after its prerequisite.
    js("arrays", "object", "result[list[i][0]] = list[i][1]", "result[list[i][0]] = list[i][0]",
       "Use each pair's second item as the value.", "[['x',1]]),{x:1}", "[['a',0]]),{a:0}", "[['a',1],['a',2]]),{a:2}", ("pairs",)),
    js("objects", "invert", "result[obj[_keys[i]]] = _keys[i]", "result[_keys[i]] = obj[_keys[i]]",
       "Use the original values as keys.", "{x:'y'}),{y:'x'}", "{a:1}),{1:'a'}", "{a:1,b:1}),{1:'b'}"),
    js("objects", "isEmpty", "length === 0", "length === 1",
       "Handle zero and one element sequences.", "[]),true", "'a'),false", "[null]),false"),
    js("objects", "isNull", "obj === null", "obj == null",
       "Only accept null.", "undefined),false", "),false", "{}.missing),false"),
    js("objects", "isBoolean", "obj === true || obj === false", "obj === 1 || obj === 0",
       "Reject numeric lookalikes.", "0),false", "1),false", "Number(false)),false"),
    js("objects", "isUndefined", "obj === void 0", "obj == void 0",
       "Reject explicit null.", "null),false", "JSON.parse('null')),false", "[null][0]),false"),
    js("utility", "times", "iteratee(i)", "iteratee(i+1)",
       "Index calls from zero.", "2,i=>i),[0,1]", "1,String),['0']", "2,i=>i*i),[0,1]"),
    js("objects", "mapObject", "iteratee(obj[currentKey], currentKey, obj)", "iteratee(currentKey, currentKey, obj)",
       "Pass each value as the first argument.", "{x:1},v=>v),{x:1}", "{k:0},v=>v+1),{k:1}", "{x:2},(v,k)=>k+v),{x:'x2'}"),
    js("collections", "countBy", "result[key]++", "result[key]+=2",
       "Count repeated keys once per value.", "[1,1]),{1:2}", "[0,0,0]),{0:3}", "[1,-1],Math.abs),{1:2}"),
    js("collections", "groupBy", "result[key].push(value)", "result[key].unshift(value)",
       "Preserve encounter order.", "[1,2],Boolean),{true:[1,2]}", "[2,-2],Math.abs),{2:[2,-2]}", "[0,2,4],x=>x%2),{0:[0,2,4]}"),
    js("objects", "findKey", "return key;", "return obj[key];",
       "Return the matching key.", "{x:1}), 'x'", "{a:0},x=>!x),'a'", "{a:0,b:1},Boolean),'b'"),
)

MAINTENANCE = {
    "pydash": Backlog("dgilland/pydash", PYDASH, "tests/test_arrays.py::test_concat", PYTHON,
                       " ".join(sorted({i.public_test.split('::')[0] for i in PYTHON}))),
    "underscore": Backlog("jashkenas/underscore", UNDERSCORE, "utility/identity", JS,
                           " ".join(i.public_test for i in JS)),
}

# Keep this known failure out of the fresh workload. The original public
# example passes even with the seeded regression.
NX_BASE = "2acf1590f82757c01a57b81b8c5dfb79e60aa416"
EULER = "networkx/algorithms/tests/test_euler.py"
DIAGNOSTIC = Backlog(
    "networkx/networkx", NX_BASE, "networkx/utils/tests/test_unionfind.py",
    (Repair("euler", NX_BASE, "networkx/algorithms/euler.py",
            "Preserve the null graph exception for Eulerian graphs.", "import networkx as nx",
            "assert nx.is_eulerian(nx.cycle_graph(4))",
            "import pytest\nwith pytest.raises(nx.NetworkXPointlessConcept): nx.is_eulerian(nx.MultiGraph())",
            original="return all(d % 2 == 0 for v, d in G.degree()) and nx.is_connected(G)",
            broken="return bool(G) and all(d % 2 == 0 for v, d in G.degree()) and nx.is_connected(G)",
            boundary="import pytest\nwith pytest.raises(nx.NetworkXPointlessConcept): nx.is_semieulerian(nx.Graph())",
            public_test=EULER+"::test_empty_graph_raises"),), EULER,
)


def node(source):
    return "node --input-type=module -e " + shlex.quote(source)


def qunit(selection):
    # Register selected upstream tests against the edited ES modules. Loading
    # the package entry point would exercise its prebuilt distribution.
    selected = json.dumps(selection.split())
    return node(f"""
import Q from './test/vendor/qunit.js';
import _ from './modules/index-default.js';
import fs from 'node:fs';
const tests = new Set({selected});
const register = Q.test;
for(const file of new Set([...tests].map(k=>k.split('/')[0]))){{
  Q.test=(name,fn)=>{{ if(tests.delete(file+'/'+name)) register(name,fn); }};
  Function('require','QUnit',fs.readFileSync('test/'+file+'.js','utf8'))(()=>_,Q);
}}
if (tests.size) throw Error('missing tests: '+[...tests]);
Q.done(r=>{{if (!r.total || r.failed) process.exitCode=1}});
Q.start();
""".replace("\n", " "))
