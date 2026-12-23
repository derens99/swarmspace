"""Per-model token pricing table and cost estimation for model_matrix."""

from __future__ import annotations

import json
from pathlib import Path

# Reference USD rates per 1M tokens. Override via `--pricing <file.json>`.
DEFAULT_PRICING: dict[str, dict[str, float]] = {
    "gpt-6-luna": {"input_per_m": 0.10, "cached_per_m": 0.01, "output_per_m": 0.50},
    "gpt-6.2-sol": {"input_per_m": 1.25, "cached_per_m": 0.125, "output_per_m": 10.00},
    "gpt-6.1-terra": {"input_per_m": 0.50, "cached_per_m": 0.05, "output_per_m": 3.00},
    "gpt-6.1-tera": {"input_per_m": 0.50, "cached_per_m": 0.05, "output_per_m": 3.00},
    "haiku": {"input_per_m": 0.80, "cached_per_m": 0.08, "output_per_m": 4.00},
    "sonnet": {"input_per_m": 3.00, "cached_per_m": 0.30, "output_per_m": 15.00},
    "opus": {"input_per_m": 15.00, "cached_per_m": 1.50, "output_per_m": 75.00},
}

_RATE_KEYS = ("input_per_m", "cached_per_m", "output_per_m")
_TOKEN_KEYS = {"input", "input_tokens", "cached", "cached_input_tokens", "output", "output_tokens", "token_usage"}


def _validate_rate(name: str, entry: object) -> dict[str, float]:
    if not isinstance(entry, dict):
        raise ValueError(f"pricing for {name!r} must be a JSON object")
    parsed: dict[str, float] = {}
    for key in _RATE_KEYS:
        val = entry.get(key)
        if isinstance(val, bool) or not isinstance(val, (int, float)) or val < 0:
            raise ValueError(f"pricing[{name!r}][{key!r}] must be a non-negative number, got {val!r}")
        parsed[key] = float(val)
    return parsed


def load_pricing(path: Path | None = None) -> dict[str, dict[str, float]]:
    """Return DEFAULT_PRICING merged with optional JSON overrides from `path`."""
    pricing = {k: dict(v) for k, v in DEFAULT_PRICING.items()}
    if path is None:
        return pricing
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ValueError(f"cannot read pricing file {path}: {exc}") from exc
    if not isinstance(raw, dict):
        raise ValueError(f"pricing file {path} must contain a JSON object")
    for model_key, entry in raw.items():
        if not isinstance(model_key, str) or not model_key.strip():
            raise ValueError(f"pricing file {path} contains invalid model key {model_key!r}")
        pricing[model_key.strip().lower()] = _validate_rate(model_key, entry)
    return pricing


def lookup_rate(
    model_or_family: str,
    pricing: dict[str, dict[str, float]] | None = None,
) -> dict[str, float] | None:
    """Resolve a pricing entry by exact lowercase match, then longest prefix/substring."""
    table = pricing if pricing is not None else DEFAULT_PRICING
    needle = (model_or_family or "").strip().lower()
    if not needle:
        return None
    if needle in table:
        return table[needle]
    best_key = ""
    for key in table:
        k = key.lower()
        if needle.startswith(k) or k in needle:
            if len(k) > len(best_key):
                best_key = key
    return table[best_key] if best_key else None


def _token_int(record: dict, *keys: str) -> int | None:
    for key in keys:
        val = record.get(key)
        if isinstance(val, int) and not isinstance(val, bool) and val >= 0:
            return val
    return None


def estimate_call_cost_usd(
    call: dict,
    pricing: dict[str, dict[str, float]] | None = None,
    default_model: str = "",
) -> float | None:
    """Estimate USD cost for a single call record from explicit cost_usd or token counts."""
    explicit = call.get("cost_usd")
    if isinstance(explicit, (int, float)) and not isinstance(explicit, bool) and explicit >= 0:
        return round(float(explicit), 6)
    # Interrupted calls retain token subtotals for completed turns only.
    if call.get("known") is False:
        return None

    inp = _token_int(call, "input", "input_tokens")
    cached = _token_int(call, "cached", "cached_input_tokens")
    out = _token_int(call, "output", "output_tokens")
    if inp is None or out is None:
        return None
    cached_val = cached if cached is not None else 0
    fresh = max(0, inp - cached_val)

    model_name = str(call.get("model") or call.get("family") or default_model or "")
    rate = lookup_rate(model_name, pricing)
    if rate is None:
        return None

    cost = (
        fresh * rate["input_per_m"]
        + cached_val * rate["cached_per_m"]
        + out * rate["output_per_m"]
    ) / 1_000_000.0
    return round(cost, 6)


def estimate_row_cost_usd(
    row: dict,
    pricing: dict[str, dict[str, float]] | None = None,
) -> float | None:
    """Estimate USD cost for a trial row, summing mixed-model `usage`/`agents` calls.

    >>> call = dict(model="gpt-6-luna", input=1000, output=100, known=True, units=15000)
    >>> estimate_row_cost_usd(dict(usage=[call]))
    0.00015
    >>> interrupted = dict(call, known=False, units=None)
    >>> estimate_row_cost_usd(dict(usage=[call, interrupted])) is None
    True
    >>> estimate_row_cost_usd(dict(usage=[dict(interrupted, cost_usd=0.02)]))
    0.02

    Routing summaries leave pricing to the corresponding metered agents.

    >>> tokens = dict(input_tokens=1000, output_tokens=100)
    >>> agents = [dict(model=m, token_usage=tokens) for m in ("haiku", "sonnet")]
    >>> usage = [dict(model=a["model"], known=True, units=1100) for a in agents]
    >>> estimate_row_cost_usd(dict(usage=usage, agents=agents))
    0.0057
    >>> agents[1]["token_usage"] = None
    >>> estimate_row_cost_usd(dict(usage=usage, agents=agents)) is None
    True
    """
    explicit = row.get("total_cost_usd")
    if isinstance(explicit, (int, float)) and not isinstance(explicit, bool) and explicit >= 0:
        return round(float(explicit), 6)

    table = pricing if pricing is not None else DEFAULT_PRICING
    default_model = str(row.get("family") or row.get("model") or "")

    usage = row.get("usage")
    agents = row.get("agents")
    # Scale emits one routing summary per agent. Never discard actual call
    # measurements, even when only some calls can be priced.
    routing_only = (
        isinstance(usage, list)
        and isinstance(agents, list)
        and len(usage) == len(agents)
        and all(
            isinstance(call, dict)
            and "units" in call
            and call.get("cost_usd") is None
            and _TOKEN_KEYS.isdisjoint(call)
            for call in usage
        )
    )
    if isinstance(usage, list) and usage and not routing_only:
        total = 0.0
        for call in usage:
            if not isinstance(call, dict):
                return None
            c = estimate_call_cost_usd(call, table, default_model=default_model)
            if c is None:
                return None
            total += c
        return round(total, 6)

    if isinstance(agents, list) and agents:
        total = 0.0
        saw_any = False
        for agent in agents:
            if not isinstance(agent, dict):
                if routing_only:
                    return None
                continue
            token_usage = agent.get("token_usage") if isinstance(agent.get("token_usage"), dict) else agent
            merged = dict(token_usage)
            for k in ("cost_usd", "model", "family"):
                if k in agent and k not in merged:
                    merged[k] = agent[k]
            c = estimate_call_cost_usd(merged, table, default_model=default_model)
            if c is not None:
                total += c
                saw_any = True
            elif routing_only or agent.get("token_usage") or agent.get("input") is not None:
                return None
        if saw_any:
            return round(total, 6)

    token_usage = row.get("token_usage")
    if isinstance(token_usage, dict) and token_usage:
        return estimate_call_cost_usd(token_usage, table, default_model=default_model)

    return estimate_call_cost_usd(row, table, default_model=default_model)
