Add a module `textkit/stats.py` with a function `char_frequency(text)`. It
cleans the text with the whitespace helper in `textkit/util.py`, then returns
a dict mapping each character to how often it occurs: `"  a  ab "` gives
`{"a": 2, " ": 1, "b": 1}`. Add unit tests in a new test file. This is a
library function, not a CLI command.

Run the tests with `python3 -m unittest discover -s tests -t .` and leave them
passing. Follow `CONTRIBUTING.md` if the repository has one. Do not commit.
