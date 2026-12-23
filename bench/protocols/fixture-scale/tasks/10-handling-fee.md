Implement **Rule 5 — Handling fee** from `SPEC.md` in `storefront/pricing.py`.

Other planned rules are not your task: leave them unimplemented. Update
`SPEC.md` to remove the *planned* mark from Rule 5 only, add unit tests for
fragile and cold-chain handling fees in `tests/test_pricing.py`, and update any
existing test whose expected value your rule changes.

Run `python3 -m unittest discover -s tests -t .` and leave all tests passing.
Do not commit.
