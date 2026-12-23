Implement the standalone **Warehouse routing** module in
`storefront/warehouse.py` and add unit tests in `tests/test_warehouse.py`.

Do not modify `SPEC.md`, `storefront/pricing.py`, `storefront/invoice.py`, or
`tests/test_pricing.py`.

Provide `route_warehouse(zip_prefix: str, express: bool = False) -> tuple[str, int]`:
- Strip whitespace from `zip_prefix` and validate it starts with an ASCII digit
  `'0'..'9'` (otherwise raise `ValueError`).
- Map leading digit: `'0'-'3'` -> `("east", 3)`, `'4'-'6'` -> `("central", 4)`,
  `'7'-'9'` -> `("west", 5)`.
- If `express=True`, subtract 2 from `eta_days` with a minimum of `1`.

Run `python3 -m unittest discover -s tests -t .` and leave all tests passing.
Do not commit.
