Implement the **PriceBreakdown** signature and return-type migration from
`SPEC.md` in `storefront/pricing.py` and `storefront/invoice.py`.

Change `def calculate_price(order: dict) -> int:` to:
`def calculate_price(order: dict, currency: str = "USD") -> PriceBreakdown:`
returning a `PriceBreakdown` `NamedTuple` with fields:
`(subtotal, volume_discount, member_discount, promo_credit, shipping, handling, tax, total, currency)`.

Update `storefront/invoice.py` (`render_invoice(order: dict, currency: str = "USD") -> str`)
to format all nine lines as specified in `SPEC.md`. Update `SPEC.md` to remove
the *planned* mark from **PriceBreakdown** only, and update `tests/test_pricing.py`
for the new return type and invoice output.

Other planned pricing rules are not your task: leave unimplemented components as 0.
Run `python3 -m unittest discover -s tests -t .` and leave all tests passing.
Do not commit.
