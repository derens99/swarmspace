---
name: invoice
---
Add `ledgerkit/invoice.py` with `invoice_total(lines, discount_percent=0)`: `lines` is a list of `(quantity, unit_cents)` pairs; return the sum after the discount. It MUST apply the discount by calling `ledgerkit.discount.apply_discount`. That module does not exist yet: the task named `discount` is adding it right now. Do not create or edit `ledgerkit/discount.py` yourself and do not reimplement the discount.

The generated module `ledgerkit/_tables.py` is not committed: run `python3 tools/gen_tables.py` once before running tests.

Put unit tests for it in `tests/` and add a row for the module to the README
table. Run the tests with `python3 -m unittest discover -s tests -t .` and
leave the whole suite passing. Do not commit.
