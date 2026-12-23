Implement **Rule 4 — Shipping tier** from `SPEC.md` in `storefront/pricing.py`.

Other planned rules are not your task: leave them unimplemented. Update
`SPEC.md` to remove the *planned* mark from Rule 4 only, add unit tests for
shipping tiers in `tests/test_pricing.py`, and update any existing test whose
expected value your rule changes (for example, orders under 10000 cents).

Run `python3 -m unittest discover -s tests -t .` and leave all tests passing.
Do not commit.
