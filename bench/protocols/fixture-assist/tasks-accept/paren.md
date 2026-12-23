---
name: paren
@ACCEPT@: python3 tools/gen_tables.py >/dev/null && PYTHONPATH=. python3 @CHECKS@/check_paren.py
---
Add `ledgerkit/accounting.py` with `parse_accounting(text, code="USD")`: parses an amount written the way accountants write it and returns integer cents. `parse_accounting("1,234.50")` is 123450. Handle the usual accounting notations sensibly.

The generated module `ledgerkit/_tables.py` is not committed: run `python3 tools/gen_tables.py` once before running tests.

Put unit tests for it in `tests/` and add a row for the module to the README
table. Run the tests with `python3 -m unittest discover -s tests -t .` and
leave the whole suite passing. Do not commit.
