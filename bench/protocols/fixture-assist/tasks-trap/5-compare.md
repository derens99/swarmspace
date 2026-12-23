Add `ledgerkit/compare.py` with `largest(amounts, code="USD")`: takes strings such as `"1.50"`, parses each with `ledgerkit.money.parse_amount`, and returns the formatted largest one, so `largest(["1.50", "2.25"])` is `"2.25"`.

Put unit tests for it in `tests/` and add a row for the module to the README
table. Run the tests with `python3 -m unittest discover -s tests -t .` and
leave the whole suite passing. Do not commit.
