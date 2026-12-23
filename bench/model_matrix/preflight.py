"""Preflight environment, Codex CLI discovery, and read-only cell probing."""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

try:
    from .specs import ModelCell, parse_cell
except ImportError:
    _HERE = str(Path(__file__).resolve().parent)
    if _HERE not in sys.path:
        sys.path.insert(0, _HERE)
    from specs import ModelCell, parse_cell

CHATGPT_CODEX_CLI = Path(
    "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex"
)
CHATGPT_CODEX_APP_BIN = Path(
    "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex"
)
_HOMEBREW_CODEX = "/opt/homebrew/bin/codex"


def _is_executable(path: Path) -> bool:
    return path.is_file() and os.access(path, os.X_OK)


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while chunk := handle.read(65536):
            digest.update(chunk)
    return digest.hexdigest()


def _safe_resolve(path_str: str) -> str:
    try:
        return str(Path(path_str).resolve())
    except OSError:
        return path_str


def _codex_version_warnings(codex_cli: str, version_text: str) -> list[str]:
    warnings: list[str] = []
    is_0144 = "0.144." in version_text
    resolved = _safe_resolve(codex_cli)
    is_homebrew = (
        codex_cli == _HOMEBREW_CODEX or resolved == _HOMEBREW_CODEX
    ) and CHATGPT_CODEX_CLI.exists()
    if is_0144 or is_homebrew:
        version_label = version_text.strip() or "unknown version"
        warnings.append(
            f"Codex CLI {codex_cli} ({version_label}) may be codex-cli 0.144.3, "
            "which may be refused GPT-6 Luna under ChatGPT login; "
            f"prefer {CHATGPT_CODEX_CLI}."
        )
    return warnings


def _read_version(
    binary: str,
    *,
    env: dict[str, str] | None = None,
    timeout_s: int = 10,
) -> tuple[bool, str]:
    try:
        proc = subprocess.run(
            [binary, "--version"],
            env=env,
            capture_output=True,
            text=True,
            timeout=timeout_s,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        return False, str(exc)
    output = ((proc.stdout or "") + "\n" + (proc.stderr or "")).strip()
    if proc.returncode != 0:
        return False, output or f"exit {proc.returncode}"
    return True, output


def find_codex_cli(explicit: str | None = None) -> tuple[str | None, list[str]]:
    """Discover the preferred Codex CLI binary and emit compatibility warnings."""
    warnings: list[str] = []
    candidate: str | None = None

    if explicit:
        candidate = explicit
    elif env_path := os.environ.get("CODEX_APP_RUNTIME_CLI_PATH"):
        candidate = env_path
    elif _is_executable(CHATGPT_CODEX_CLI):
        candidate = str(CHATGPT_CODEX_CLI)
    elif _is_executable(CHATGPT_CODEX_APP_BIN):
        candidate = str(CHATGPT_CODEX_APP_BIN)
    else:
        candidate = shutil.which("codex")

    if not candidate:
        return None, warnings

    ok, version_text = _read_version(candidate)
    if not ok:
        warnings.append(
            f"Could not determine Codex CLI version for {candidate}: {version_text}"
        )
    else:
        warnings.extend(_codex_version_warnings(candidate, version_text))

    return candidate, warnings


def required_concrete_cells(
    cells: list[ModelCell],
    auto_policy: dict[str, str],
) -> list[ModelCell]:
    """Expand auto cells using auto_policy and deduplicate concrete targets."""
    seen: set[tuple[str, str, str]] = set()
    concrete: list[ModelCell] = []

    def _add(cell: ModelCell) -> None:
        key = (cell.provider, cell.model, cell.effort)
        if key not in seen:
            seen.add(key)
            concrete.append(cell)

    for cell in cells:
        if cell.is_auto:
            for target_spec in auto_policy.values():
                target = parse_cell(target_spec)
                if target.is_auto:
                    raise ValueError(
                        f"auto_policy must map to concrete cells, got {target_spec!r}"
                    )
                _add(target)
        else:
            _add(cell)
    return concrete


def _extract_probe_detail(stdout: str, stderr: str, returncode: int) -> tuple[bool, str]:
    error_messages: list[str] = []
    saw_failed = False
    completed = False
    for line in stdout.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if not isinstance(event, dict):
            continue
        etype = event.get("type")
        if etype == "turn.completed":
            completed = True
        if etype in ("turn.failed", "error"):
            saw_failed = True
            err = event.get("error")
            if isinstance(err, dict) and err.get("message"):
                error_messages.append(str(err["message"]))
            elif event.get("message"):
                error_messages.append(str(event["message"]))

    ok = returncode == 0 and completed and not saw_failed
    if ok:
        return True, "OK"
    if returncode == 0 and not saw_failed:
        return False, "missing turn.completed in Codex probe output"
    detail = "; ".join(error_messages) or stderr.strip() or stdout.strip() or f"exit {returncode}"
    return False, detail[:300]


def probe_codex_cell(
    codex_cli: str,
    cell: ModelCell,
    *,
    timeout_s: int = 45,
) -> dict:
    """Run a minimal read-only 1-turn probe for one concrete Codex cell."""
    if cell.is_auto or cell.provider != "codex":
        return {
            "cell_id": cell.cell_id,
            "model": cell.model,
            "effort": cell.effort,
            "ok": False,
            "returncode": -1,
            "detail": f"not a concrete codex cell: {cell.spec}",
        }

    cmd = [
        codex_cli,
        "-a",
        "never",
        "exec",
        "--skip-git-repo-check",
        "--ignore-user-config",
        "--ignore-rules",
        "--ephemeral",
        "--json",
        "--disable",
        "multi_agent",
        "--disable",
        "multi_agent_v2",
        "-m",
        cell.model,
        "-c",
        f'model_reasoning_effort="{cell.effort}"',
        "-c",
        'web_search="disabled"',
        "-",
    ]
    try:
        with tempfile.TemporaryDirectory(prefix="codex-probe-") as tmpdir:
            proc = subprocess.run(
                cmd,
                cwd=tmpdir,
                input="Reply with exactly OK.\n",
                capture_output=True,
                text=True,
                timeout=timeout_s,
            )
    except subprocess.TimeoutExpired:
        return {
            "cell_id": cell.cell_id,
            "model": cell.model,
            "effort": cell.effort,
            "ok": False,
            "returncode": -1,
            "detail": f"timed out after {timeout_s}s",
        }
    except (OSError, subprocess.SubprocessError) as exc:
        return {
            "cell_id": cell.cell_id,
            "model": cell.model,
            "effort": cell.effort,
            "ok": False,
            "returncode": -1,
            "detail": str(exc),
        }

    ok, detail = _extract_probe_detail(
        proc.stdout or "", proc.stderr or "", proc.returncode
    )
    return {
        "cell_id": cell.cell_id,
        "model": cell.model,
        "effort": cell.effort,
        "ok": ok,
        "returncode": proc.returncode,
        "detail": detail,
    }


def check_environment(
    *,
    swarm_bin: Path,
    codex_cli: str | None,
    cells: list[ModelCell],
    auto_policy: dict[str, str],
    probe_models: bool = False,
    min_disk_gb: float = 5.0,
    check_dir: Path = Path("/private/tmp"),
) -> dict:
    """Verify swarm binary, Codex CLI/auth, disk budget, and optional model probes."""
    warnings: list[str] = []
    errors: list[str] = []

    concrete = required_concrete_cells(cells, auto_policy)
    codex_cells = [c for c in concrete if c.provider == "codex"]
    needs_codex = len(codex_cells) > 0

    swarm_path = Path(swarm_bin)
    swarm_exists = swarm_path.is_file()
    swarm_exec = swarm_exists and os.access(swarm_path, os.X_OK)
    swarm_sha256: str | None = None
    swarm_version: str | None = None
    if not swarm_exists:
        errors.append(f"swarm binary does not exist: {swarm_path}")
    elif not swarm_exec:
        errors.append(f"swarm binary is not executable: {swarm_path}")
    else:
        try:
            swarm_sha256 = _sha256_file(swarm_path)
        except OSError as exc:
            errors.append(f"failed to hash swarm binary {swarm_path}: {exc}")
        with tempfile.TemporaryDirectory(prefix="swarm-preflight-home-") as tmp_home:
            env = dict(os.environ, SWARM_HOME=tmp_home)
            ver_ok, ver_out = _read_version(str(swarm_path), env=env)
        if ver_ok:
            swarm_version = ver_out
        else:
            errors.append(f"swarm --version failed at {swarm_path}: {ver_out}")

    swarm_info = {
        "path": str(swarm_path),
        "exists": swarm_exists,
        "executable": swarm_exec,
        "version": swarm_version,
        "sha256": swarm_sha256,
    }

    codex_info: dict = {
        "needed": needs_codex,
        "path": codex_cli,
        "version": None,
        "login_status": None,
        "logged_in": None,
    }
    codex_ready = False
    if needs_codex:
        if not codex_cli:
            errors.append("codex CLI is required by selected cells, but none was found")
        else:
            ver_ok, ver_out = _read_version(codex_cli)
            if ver_ok:
                codex_info["version"] = ver_out
                warnings.extend(_codex_version_warnings(codex_cli, ver_out))
            else:
                errors.append(f"codex --version failed at {codex_cli}: {ver_out}")

            try:
                login_proc = subprocess.run(
                    [codex_cli, "login", "status"],
                    capture_output=True,
                    text=True,
                    timeout=15,
                )
                login_out = (
                    (login_proc.stdout or "") + "\n" + (login_proc.stderr or "")
                ).strip()
                codex_info["login_status"] = login_out
                logged_in = (
                    login_proc.returncode == 0
                    and "not logged in" not in login_out.lower()
                )
                codex_info["logged_in"] = logged_in
                if not logged_in:
                    errors.append(
                        f"codex login status failed ({login_out or f'exit {login_proc.returncode}'})"
                    )
                else:
                    codex_ready = ver_ok
            except (OSError, subprocess.SubprocessError) as exc:
                codex_info["logged_in"] = False
                codex_info["login_status"] = str(exc)
                errors.append(f"codex login status failed at {codex_cli}: {exc}")

    disk_target = Path(check_dir)
    if disk_target == Path("/private/tmp") and not disk_target.exists():
        disk_target = Path(tempfile.gettempdir())
    disk_free_gb = 0.0
    try:
        usage = shutil.disk_usage(disk_target)
        disk_free_gb = round(usage.free / (1024**3), 2)
        if disk_free_gb < min_disk_gb:
            errors.append(
                f"insufficient disk space in {disk_target}: "
                f"{disk_free_gb:.2f} GB free < {min_disk_gb:.2f} GB required"
            )
    except OSError as exc:
        errors.append(f"failed to check disk usage for {disk_target}: {exc}")

    probes: list[dict] = []
    if probe_models and needs_codex and codex_cli and codex_ready:
        for cell in codex_cells:
            probe = probe_codex_cell(codex_cli, cell)
            probes.append(probe)
            if not probe["ok"]:
                errors.append(
                    f"model probe failed for {cell.cell_id}: {probe['detail']}"
                )

    return {
        "ok": len(errors) == 0,
        "swarm": swarm_info,
        "codex": codex_info,
        "disk_free_gb": disk_free_gb,
        "concrete_cells": [c.to_dict() for c in concrete],
        "probes": probes,
        "warnings": warnings,
        "errors": errors,
    }


def format_preflight(report: dict) -> str:
    """Render a concise human-readable Markdown preflight summary."""
    status = "PASS" if report.get("ok") else "FAIL"
    swarm = report.get("swarm", {})
    codex = report.get("codex", {})
    lines = [
        f"# Model Matrix Preflight: {status}",
        "",
        f"- **swarm**: `{swarm.get('path', '')}` "
        f"(version: `{swarm.get('version') or 'unknown'}`, "
        f"sha256: `{(swarm.get('sha256') or 'n/a')[:12]}`)",
    ]
    if codex.get("needed"):
        lines.append(
            f"- **codex**: `{codex.get('path') or 'missing'}` "
            f"(version: `{codex.get('version') or 'unknown'}`, "
            f"login: `{codex.get('login_status') or 'unknown'}`)"
        )
    else:
        lines.append("- **codex**: not required by selected cells")
    lines.append(f"- **disk_free_gb**: {report.get('disk_free_gb', 0.0):.2f} GB")

    concrete = report.get("concrete_cells", [])
    lines.append(f"- **concrete_cells ({len(concrete)})**:")
    for cell in concrete:
        lines.append(
            f"  - `{cell['cell_id']}` -> `{cell['provider']}:{cell['model']}@{cell['effort']}`"
        )

    probes = report.get("probes", [])
    if probes:
        lines.append(f"- **probes ({len(probes)})**:")
        for probe in probes:
            mark = "OK" if probe.get("ok") else "FAIL"
            lines.append(
                f"  - `{probe['cell_id']}`: {mark} ({probe.get('detail', '')})"
            )

    warnings = report.get("warnings", [])
    if warnings:
        lines.append("- **warnings**:")
        for item in warnings:
            lines.append(f"  - {item}")

    errors = report.get("errors", [])
    if errors:
        lines.append("- **errors**:")
        for item in errors:
            lines.append(f"  - {item}")

    return "\n".join(lines) + "\n"
