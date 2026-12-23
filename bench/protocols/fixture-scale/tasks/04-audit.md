Implement the standalone **Audit log** module in `storefront/audit.py` and add
unit tests in `tests/test_audit.py`.

Do not modify `SPEC.md`, `storefront/pricing.py`, `storefront/invoice.py`, or
`tests/test_pricing.py`.

Provide an `AuditLog` class with a tamper-evident SHA-256 hash chain:
- `append(event: str) -> dict`: appends an entry `{"seq": int, "event": str, "prev": str, "digest": str}`
  where `seq` starts at 1, `prev` is `"0" * 64` for seq 1 and the previous
  entry's `digest` thereafter, and `digest` is `hashlib.sha256(f"{seq}|{prev}|{event}".encode()).hexdigest()`.
- `entries() -> list[dict]`: returns shallow copies of all entries.
- `verify() -> bool`: recomputes every link in the chain and returns `True` iff
  every `seq`, `prev`, and `digest` matches.

Run `python3 -m unittest discover -s tests -t .` and leave all tests passing.
Do not commit.
