---
name: rates
---
Add `ledgerkit/rates.py` with a dict `RATES` of exchange rates to USD, exactly `{"USD": 1.0, "EUR": 1.08, "GBP": 1.27, "JPY": 0.0067, "KWD": 3.25}`, and `rate(code)` returning the rate for a currency code in any letter case, raising `KeyError` for an unknown code.

The generated module `ledgerkit/_tables.py` is not committed: run `python3 tools/gen_tables.py` once before running tests.

Put unit tests for it in `tests/` and add a row for the module to the README
table. Run the tests with `python3 -m unittest discover -s tests -t .` and
leave the whole suite passing. Do not commit.
