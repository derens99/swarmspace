"""Account for Codex JSON events in fixed, non-monetary measurement units."""

_FIELDS = ("input", "cached", "output", "reasoning", "turns")


def _valid(counts: dict) -> bool:
    return (
        all(type(counts.get(key)) is int and counts[key] >= 0 for key in _FIELDS)
        and counts["cached"] <= counts["input"]
        and counts["reasoning"] <= counts["output"]
    )


def _units(counts: dict) -> int:
    # Cached tokens are part of input and reasoning is already in output.
    return (
        10 * (counts["input"] - counts["cached"])
        + counts["cached"]
        + 50 * counts["output"]
    )


def _finish(counts: dict, known: bool) -> dict:
    return {**counts, "known": known, "units": _units(counts) if known else None}


def measure(events: list[dict]) -> dict:
    """Measure one process. Unknown results retain only verified subtotals."""
    totals = dict.fromkeys(_FIELDS, 0)
    pending = False
    known = True
    for event in events:
        if not isinstance(event, dict) or not isinstance(event.get("type"), str):
            known = False
            continue
        kind = event["type"]
        if kind == "turn.started":
            if pending:
                known = False
            pending = True
        elif kind in ("turn.failed", "error"):
            known = False
        elif kind == "turn.completed":
            pending = False
            usage = event.get("usage")
            if not isinstance(usage, dict):
                known = False
                continue
            counts = {
                "input": usage.get("input_tokens"),
                "cached": usage.get("cached_input_tokens"),
                "output": usage.get("output_tokens"),
                "reasoning": usage.get("reasoning_output_tokens", 0),
                "turns": 1,
            }
            if not _valid(counts):
                known = False
                continue
            for key in _FIELDS:
                totals[key] += counts[key]

    return _finish(totals, known and not pending and totals["turns"] > 0)


def combine(records: list[dict]) -> dict:
    """Sum every call, including retries, preserving any uncertainty."""
    totals = dict.fromkeys(_FIELDS, 0)
    known = True
    for record in records:
        if not isinstance(record, dict) or not _valid(record):
            known = False
            continue
        if (
            record.get("known") is not True
            or type(record.get("units")) is not int
            or record["units"] != _units(record)
        ):
            known = False
        for key in _FIELDS:
            totals[key] += record[key]
    return _finish(totals, known)
