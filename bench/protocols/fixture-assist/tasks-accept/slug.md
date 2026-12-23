---
name: slug
@ACCEPT@: python3 tools/gen_tables.py >/dev/null && PYTHONPATH=. python3 @CHECKS@/check_slug.py
---
Add `ledgerkit/text.py` with `slugify(text)`: a lowercase label made of the words of `text` joined by single dashes, for use in file names. `slugify("Hello World")` is `"hello-world"`. Handle messy input sensibly.

The generated module `ledgerkit/_tables.py` is not committed: run `python3 tools/gen_tables.py` once before running tests.

Put unit tests for it in `tests/` and add a row for the module to the README
table. Run the tests with `python3 -m unittest discover -s tests -t .` and
leave the whole suite passing. Do not commit.
