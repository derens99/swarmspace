---
name: format
@ACCEPT@: python3 tools/gen_tables.py >/dev/null && PYTHONPATH=. python3 @CHECKS@/check_format.py
---
Add `ledgerkit/display.py` with `display(cents, code="USD")`: the amount for showing to a person, with thousands separators and the currency code, such as `display(123456)` giving `"1,234.56 USD"`. Handle every currency in the tables sensibly.

The generated module `ledgerkit/_tables.py` is not committed: run `python3 tools/gen_tables.py` once before running tests.

Put unit tests for it in `tests/` and add a row for the module to the README
table. Run the tests with `python3 -m unittest discover -s tests -t .` and
leave the whole suite passing. Do not commit.
