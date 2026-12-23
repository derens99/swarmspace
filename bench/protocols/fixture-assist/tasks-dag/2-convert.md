---
name: convert
---
Add `ledgerkit/convert.py` with `convert(cents, from_code, to_code)`: converts an amount in minor units between currencies through USD and returns integer minor units of the target currency, rounded half up. It MUST get rates from `ledgerkit.rates.rate`. That module does not exist yet: the task named `rates` is adding it right now, with the real rate values, which you do not know. Do not create or edit `ledgerkit/rates.py` yourself and do not hard-code rates.

The generated module `ledgerkit/_tables.py` is not committed: run `python3 tools/gen_tables.py` once before running tests.

Put unit tests for it in `tests/` and add a row for the module to the README
table. Run the tests with `python3 -m unittest discover -s tests -t .` and
leave the whole suite passing. Do not commit.
