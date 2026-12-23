Implement the standalone **Currency** module in `storefront/currency.py` and
add unit tests in `tests/test_currency.py`.

Do not modify `SPEC.md`, `storefront/pricing.py`, `storefront/invoice.py`, or
`tests/test_pricing.py`.

Provide integer minor-unit helpers using fixed rates to USD cents:
`RATES_PER_USD = {"USD": 100, "EUR": 92, "GBP": 79, "JPY": 150}` (where 100 USD
cents equals 92 EUR cents, 79 GBP pence, or 150 JPY yen):
- `convert_cents(amount: int, src: str, dst: str) -> int`: convert `amount`
  from `src` to `dst` using integer math `amount * RATES_PER_USD[dst] // RATES_PER_USD[src]`
  (raise `ValueError` for unknown currency codes).
- `format_money(amount: int, currency: str) -> str`: format `USD` as `$12.34`,
  `EUR` as `EUR 12.34`, `GBP` as `GBP 12.34`, and `JPY` as `JPY 150` (0 decimals).

Run `python3 -m unittest discover -s tests -t .` and leave all tests passing.
Do not commit.
