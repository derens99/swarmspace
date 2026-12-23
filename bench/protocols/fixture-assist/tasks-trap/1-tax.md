Add `ledgerkit/tax.py` with `add_tax(cents, rate_percent)`: the amount plus tax, rounded half up to a whole cent. `add_tax(1000, 8.25)` is 1083.

Put unit tests for it in `tests/` and add a row for the module to the README
table. Run the tests with `python3 -m unittest discover -s tests -t .` and
leave the whole suite passing. Do not commit.
