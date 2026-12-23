Implement the standalone **Inventory** module in `storefront/inventory.py` and
add unit tests in `tests/test_inventory.py`.

Do not modify `SPEC.md`, `storefront/pricing.py`, `storefront/invoice.py`, or
`tests/test_pricing.py`.

Provide a `StockLedger` class initialized with an optional `initial: dict[str, int]`
mapping SKU to on-hand count:
- `available(sku: str) -> int`: returns current on-hand count (0 if unknown).
- `reserve(sku: str, qty: int) -> bool`: if `qty <= 0`, raise `ValueError`; if
  `available(sku) >= qty`, subtract `qty` and return `True`; otherwise leave
  stock unchanged and return `False`.
- `backorder(sku: str, qty: int) -> int`: returns `max(0, qty - available(sku))`
  (raising `ValueError` if `qty < 0`).

Run `python3 -m unittest discover -s tests -t .` and leave all tests passing.
Do not commit.
