Add `ledgerkit/split.py` with `split_evenly(cents, parts)`: a list of `parts` integers that sum to `cents`, as equal as possible, with any leftover cents going to the first entries. `split_evenly(100, 3)` is `[34, 33, 33]`.

Put unit tests for it in `tests/` and add a row for the module to the README
table. Run the tests with `python3 -m unittest discover -s tests -t .` and
leave the whole suite passing. Do not commit.
