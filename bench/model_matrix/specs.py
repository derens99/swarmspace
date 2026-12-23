"""Model × effort cell specification, presets, and auto-effort routing policy."""

from __future__ import annotations

import json
import os
import re
import subprocess
import tempfile
from dataclasses import asdict, dataclass
from pathlib import Path

EFFORTS: tuple[str, ...] = ("low", "medium", "high", "xhigh", "max")
PROVIDERS: tuple[str, ...] = ("codex", "claude", "auto")

DEFAULT_AUTO_POLICY: dict[str, str] = {
    "low": "codex:gpt-6-luna@medium",
    "medium": "codex:gpt-6-luna@medium",
    "high": "codex:gpt-6-luna@high",
    "retry": "codex:gpt-6.2-sol@high",
    "planner": "codex:gpt-6-luna@medium",
}

_LUNA_PRESET: tuple[str, ...] = (
    "codex:gpt-6-luna@medium",
    "codex:gpt-6-luna@high",
    "codex:gpt-6-luna@xhigh",
)
_SOL_PRESET: tuple[str, ...] = (
    "codex:gpt-6.2-sol@medium",
    "codex:gpt-6.2-sol@high",
    "codex:gpt-6.2-sol@xhigh",
)
_TERRA_PRESET: tuple[str, ...] = (
    "codex:gpt-6.1-terra@medium",
    "codex:gpt-6.1-terra@high",
    "codex:gpt-6.1-terra@xhigh",
)
_CODEX_MATRIX: tuple[str, ...] = _LUNA_PRESET + _SOL_PRESET + _TERRA_PRESET

PRESETS: dict[str, tuple[str, ...]] = {
    "luna": _LUNA_PRESET,
    "sol": _SOL_PRESET,
    "terra": _TERRA_PRESET,
    "tera": _TERRA_PRESET,
    "codex-matrix": _CODEX_MATRIX,
    "full": _CODEX_MATRIX + ("auto:default",),
    "smoke": (
        "codex:gpt-6-luna@medium",
        "codex:gpt-6-luna@high",
        "codex:gpt-6.2-sol@high",
        "auto:default",
    ),
}

_MODEL_ALIASES: dict[str, str] = {
    "gpt-6.1-tera": "gpt-6.1-terra",
}

_MODEL_NAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")
_TIER_ORDER: dict[str, int] = {"low": 0, "medium": 1, "high": 2}


def _slugify(raw: str) -> str:
    return re.sub(r"[^a-z0-9]+", "-", raw.lower()).strip("-")


def _sanitize_family(model: str) -> str:
    return re.sub(r"[^a-z0-9.-]+", "-", model.lower()).strip("-")


@dataclass(frozen=True)
class ModelCell:
    """Normalized model × effort benchmark cell."""

    spec: str
    cell_id: str
    provider: str
    model: str
    effort: str
    family: str
    is_auto: bool

    def to_dict(self) -> dict:
        return asdict(self)


def parse_cell(spec: str) -> ModelCell:
    """Parse a model cell spec into a normalized ModelCell.

    Accepted forms:
      - `<provider>:<model>@<effort>`
      - `<provider>:<model>` (default effort `"medium"`)
      - `<model>@<effort>` (default provider `"codex"`)
      - `<model>` (default provider `"codex"`, effort `"medium"`)
      - `"auto"` or `"auto:<policy>"`
    """
    if not isinstance(spec, str):
        raise ValueError(f"invalid model cell spec: {spec!r}")
    raw = spec.strip()
    if not raw:
        raise ValueError(f"invalid empty model cell spec: {spec!r}")

    if ":" in raw:
        provider, rest = raw.split(":", 1)
        if provider not in PROVIDERS:
            raise ValueError(f"unknown provider {provider!r} in spec {spec!r}")
    elif raw == "auto":
        provider, rest = "auto", "default"
    else:
        provider, rest = "codex", raw

    if provider == "auto":
        policy = rest
        if not policy or not _MODEL_NAME_RE.fullmatch(policy):
            raise ValueError(f"invalid auto policy {policy!r} in spec {spec!r}")
        return ModelCell(
            spec=raw,
            cell_id=f"auto-{_slugify(policy)}",
            provider="auto",
            model=policy,
            effort="auto",
            family="auto",
            is_auto=True,
        )

    if "@" in rest:
        model, effort = rest.split("@", 1)
    else:
        model, effort = rest, "medium"

    if model == "auto":
        raise ValueError(f"'auto' cannot be used as a concrete model in spec {spec!r}")
    if not _MODEL_NAME_RE.fullmatch(model):
        raise ValueError(f"invalid model name {model!r} in spec {spec!r}")
    if effort not in EFFORTS:
        raise ValueError(
            f"invalid effort {effort!r} in spec {spec!r}; expected one of {EFFORTS}"
        )

    canonical_spec = raw
    if provider == "codex":
        aliased = _MODEL_ALIASES.get(model.lower())
        if aliased is not None:
            model = aliased
            canonical_spec = f"{provider}:{model}@{effort}"

    family = _sanitize_family(model)
    cell_id = f"{_slugify(provider)}-{_slugify(model)}-{_slugify(effort)}"
    return ModelCell(
        spec=canonical_spec,
        cell_id=cell_id,
        provider=provider,
        model=model,
        effort=effort,
        family=family,
        is_auto=False,
    )


def resolve_cells(
    models: list[str] | None = None,
    preset: str | None = None,
) -> list[ModelCell]:
    """Resolve explicit model specs or a named preset into ModelCell objects."""
    if models is not None and len(models) > 0:
        specs = list(models)
    elif models is not None and len(models) == 0:
        raise ValueError("models list must not be empty")
    else:
        preset_name = preset or "full"
        if preset_name not in PRESETS:
            raise ValueError(
                f"unknown preset {preset_name!r}; expected one of {tuple(PRESETS)}"
            )
        specs = list(PRESETS[preset_name])

    cells: list[ModelCell] = []
    seen_ids: set[str] = set()
    for item in specs:
        cell = parse_cell(item)
        if cell.cell_id in seen_ids:
            raise ValueError(
                f"duplicate cell_id {cell.cell_id!r} from spec {item!r}"
            )
        seen_ids.add(cell.cell_id)
        cells.append(cell)
    return cells


def load_auto_policy(path: Path | None = None) -> dict[str, str]:
    """Load auto-routing policy, merging JSON overrides onto DEFAULT_AUTO_POLICY."""
    policy = dict(DEFAULT_AUTO_POLICY)
    if path is not None:
        raw_text = Path(path).read_text(encoding="utf-8")
        try:
            overrides = json.loads(raw_text)
        except json.JSONDecodeError as exc:
            raise ValueError(f"invalid auto policy JSON in {path}: {exc}") from exc
        if not isinstance(overrides, dict):
            raise ValueError(f"auto policy in {path} must be a JSON object")
        for key, value in overrides.items():
            if not isinstance(key, str) or not key.strip() or key.strip() != key:
                raise ValueError(f"invalid auto policy key {key!r} in {path}")
            if not isinstance(value, str):
                raise ValueError(
                    f"auto policy value for {key!r} in {path} must be a string, got {value!r}"
                )
            policy[key] = value

    for key, spec in policy.items():
        if not isinstance(key, str) or not key.strip():
            raise ValueError(f"invalid auto policy key {key!r}")
        cell = parse_cell(spec)
        if cell.is_auto:
            raise ValueError(
                f"auto policy key {key!r} cannot target an auto cell: {spec!r}"
            )
    return policy


def resolve_auto_target(
    policy: dict[str, str],
    *,
    tier: str = "medium",
    role: str = "worker",
    is_retry: bool = False,
) -> tuple[ModelCell, str]:
    """Resolve an auto cell target and human-readable reason from policy."""
    if role == "planner":
        target_spec = policy["planner"]
        reason = "planner role"
    elif is_retry:
        target_spec = policy["retry"]
        reason = f"retry escalation (from {tier})"
    else:
        target_spec = policy.get(tier, policy["medium"])
        reason = f"effort tier {tier}"

    cell = parse_cell(target_spec)
    if cell.is_auto:
        raise ValueError(f"auto policy resolved to nested auto cell: {target_spec!r}")
    return cell, reason


def plan_task_effort(
    swarm_bin: Path,
    repo: Path,
    task_files: list[Path],
    *,
    env: dict | None = None,
) -> dict:
    """Run `swarm plan --json` to infer task effort tiers, falling back cleanly on error."""
    fallback = {"tier": "medium", "tasks": [], "source": "fallback"}
    cmd = [
        str(swarm_bin),
        "plan",
        str(repo),
        *(str(p) for p in task_files),
        "--json",
    ]
    base_env = dict(os.environ if env is None else env)
    try:
        with tempfile.TemporaryDirectory(prefix="swarm-plan-home-") as tmp_home:
            if not base_env.get("SWARM_HOME"):
                base_env["SWARM_HOME"] = tmp_home
            proc = subprocess.run(
                cmd,
                env=base_env,
                capture_output=True,
                text=True,
                timeout=60,
            )
    except (OSError, subprocess.SubprocessError):
        return fallback

    if proc.returncode != 0:
        return fallback

    try:
        payload = json.loads(proc.stdout)
    except ValueError:
        return fallback

    if not isinstance(payload, dict) or not isinstance(payload.get("tasks"), list):
        return fallback

    parsed_tasks: list[dict] = []
    highest_tier = "low"
    for item in payload["tasks"]:
        if not isinstance(item, dict):
            return fallback
        raw_effort = str(item.get("recommended_effort", "medium")).strip().lower()
        effort = raw_effort if raw_effort in _TIER_ORDER else "medium"
        raw_reasons = item.get("effort_reasons", [])
        if not isinstance(raw_reasons, list):
            raw_reasons = [str(raw_reasons)]
        reasons = [str(r) for r in raw_reasons]
        normalized = dict(item)
        normalized["recommended_effort"] = effort
        normalized["effort_reasons"] = reasons
        parsed_tasks.append(normalized)
        if _TIER_ORDER[effort] > _TIER_ORDER[highest_tier]:
            highest_tier = effort

    if not parsed_tasks:
        highest_tier = "medium"

    return {
        "tier": highest_tier,
        "tasks": parsed_tasks,
        "source": "swarm-plan",
    }
