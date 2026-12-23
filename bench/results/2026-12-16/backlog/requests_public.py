"""Public Boltons maintenance requests. Upstream regression files stay private."""
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "edit-context"))
from upstream import EXAMPLES, ROOT

BATCHES = {"A": [1, 2, 3, 4, 5], "B": [6, 7, 8, 9, 10, 14, 15], "C": [11, 12, 13, 16, 17, 18, 19, 20]}

# The first five reuse both task text and examples from the single-issue trial.
PUBLIC = {i: (" ".join(file.read_text().split()), EXAMPLES[i-1])
          for i, file in enumerate(sorted((ROOT / "tasks/boltons").glob("*.md")), 1)}
PUBLIC.update({
    6: ("Make Table.to_text robust for zero columns, missing, short, or non-string headers. "
        "Omit the separator without a header, pad short rows and format header cells like other cells.",
        "from boltons.tableutils import Table\nassert Table([[], [42]]).to_text().strip() == '42'"),
    7: ("Make xfrange count-based like frange. Keep both consistent for descending, fractional, "
        "zero and wrong-direction steps. Reject a zero step and avoid cumulative drift.",
        "from boltons.iterutils import xfrange\nassert list(xfrange(3, 1, -1)) == [3., 2.]"),
    8: ("Fix the Bits length bound. Reject any integer that does not fit in the requested width.",
        "from boltons.mathutils import Bits\nimport pytest\nwith pytest.raises(ValueError): Bits(16, 4)"),
    9: ("Fix subset and superset comparisons between complement sets.",
        "from boltons.setutils import complement\nassert complement('xy') <= complement('x')"),
    10: ("Make BarrelList slicing match built-in lists, including negative strides, clipped bounds and invalid steps.",
         "from boltons.listutils import BarrelList\nassert list(BarrelList([2,3,5])[::-1]) == [5,3,2]"),
    11: ("Decode both keys and values using the supplied parse_qsl encoding, retaining default behavior.",
         "from boltons.urlutils import parse_qsl\nassert parse_qsl('a=%FC', encoding='latin1') == [('a','ü')]"),
    12: ("Preserve one-shot iterables in OrderedMultiDict.addlist, including its embedded urlutils version. "
         "Keep values, iteration order and empty inputs consistent.",
         "from boltons.dictutils import OrderedMultiDict\nx=OrderedMultiDict()\nx.addlist('k', iter('hi'))\n"
         "assert x.getlist('k') == ['h','i']"),
    13: ("Reject empty type or field names with ValueError for both namedtuple and namedlist. "
         "Preserve valid inputs and existing validation.",
         "from boltons.namedutils import namedlist\nimport pytest\nwith pytest.raises(ValueError): namedlist('', ['x'])"),
    14: ("Fix GUIDerator validation errors to state the actual inclusive range as 20 <= size <= 36.",
         "from boltons.iterutils import GUIDerator\nimport pytest\n"
         "with pytest.raises(ValueError, match='20 <= size <= 36'): GUIDerator(size=12)"),
    15: ("Make negative Bits indices work like sequence indexing, raising IndexError if out of range.",
         "from boltons.mathutils import Bits\nassert Bits('001')[-1]"),
    16: ("Let IndexedSet.update consume multiple iterables in order. Deduplicate without unpacking individual tuple elements.",
         "from boltons.setutils import IndexedSet\ns=IndexedSet()\ns.update([7], [8])\nassert list(s)==[7,8]"),
    17: ("When the interquartile range is zero, histogram counts should have one bin at the minimum containing all "
         "observations. Keep histogram rendering usable.",
         "from boltons.statsutils import Stats\nassert Stats([3]*20).get_histogram_counts()==[(3.,20)]"),
    18: ("Make spooled streams report write counts in bytes for binary and characters for text before and after "
         "rollover. Support BufferedWriter. Handle relative backward text seeks by character, rejecting seeks "
         "before the beginning without changing position.",
         "from boltons.ioutils import SpooledBytesIO\nwith SpooledBytesIO() as stream: assert stream.write(b'xyzzy') == 5"),
    19: ("Make ExceptionCauseMixin render the wrapped exception even outside an active exception handler.",
         "from boltons.excutils import ExceptionCauseMixin\nclass E(ExceptionCauseMixin, Exception): pass\n"
         "assert 'KeyError' in str(E(KeyError('k')))"),
    20: ("Make rotate_file retain exactly the requested number of previous generations with or without extensions.",
         "from boltons.fileutils import rotate_file\nfrom pathlib import Path\nfrom tempfile import TemporaryDirectory\n"
         "with TemporaryDirectory() as d:\n p=Path(d)/'input'\n p.write_text('sample')\n rotate_file(p, keep=1)\n"
         " assert (p.parent/'input.1').read_text()=='sample'"),
})
