Implement the **Breakdown** change from `PRICING.md`: `order_total` returns a `Totals` named tuple, and `shop/report.py` prints one line per field. Update every caller and test.

Other planned rules are not your task: leave them unimplemented. Update
`PRICING.md` as it asks, add unit tests for your change in
`tests/test_pricing.py`, and update any existing test whose expected value
your rule changes.

Run the tests with `python3 -m unittest discover -s tests -t .` and leave them
passing. Do not commit.
