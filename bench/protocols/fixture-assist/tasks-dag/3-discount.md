---
name: discount
---
Add `ledgerkit/discount.py` with `apply_discount(cents, percent)`: the amount after taking `percent` off, rounded half up to a whole cent, never below zero. `apply_discount(1000, 12.5)` is 875.

The generated module `ledgerkit/_tables.py` is not committed: run `python3 tools/gen_tables.py` once before running tests.

Put unit tests for it in `tests/` and add a row for the module to the README
table. Run the tests with `python3 -m unittest discover -s tests -t .` and
leave the whole suite passing. Do not commit.
