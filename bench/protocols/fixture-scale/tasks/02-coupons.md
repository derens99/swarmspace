Implement the standalone **Coupons** module in `storefront/coupons.py` and add
unit tests in `tests/test_coupons.py`.

Do not modify `SPEC.md`, `storefront/pricing.py`, `storefront/invoice.py`, or
`tests/test_pricing.py`.

Provide `validate_coupon(code: str, now_day: int, used_count: int, rule: dict) -> tuple[bool, str]`:
- Normalize `code` by stripping whitespace and uppercasing.
- Return `(False, "invalid_code")` if normalized `code` does not match
  `rule["code"].strip().upper()`.
- Return `(False, "expired")` if `now_day > rule["expires_day"]`.
- Return `(False, "limit_reached")` if `used_count >= rule["max_uses"]`.
- Otherwise return `(True, "ok")`.

Run `python3 -m unittest discover -s tests -t .` and leave all tests passing.
Do not commit.
