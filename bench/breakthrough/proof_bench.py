#!/usr/bin/env python3
"""Offline Before-vs-After proof benchmark for Swarmspace v0.3 breakthroughs.

Runs six deterministic, zero-model-call experiments against a real compiled
`swarm` binary in isolated temporary directories (with `SWARM_HOME` inside the
scratch root so the host `~/.swarm` is never touched):

  1. exp1 — False-`verified` elimination via Proof-Carrying Mutation Gate
            (K1 `Int.min` overflow & boundary + S2 whitespace strip classes).
  2. exp2 — Cross-file semantic write-skew detection (`--ssi=escalate` and
            `--ssi=strict` catching a CAID signature break across disjoint files).
  3. exp3 — Structural 3-way merge (`--union=structural`) vs `--union=append-only`
            on `|base| > 0` hunks plus a genuine rewrite safety control.
  4. exp4 — Zero-token static structural routing (`swarm goal --auto-route`)
            replaying W1-W6 against this repository with a failing sentinel runner.
  5. exp5 — Differential disagreement oracle (`swarm verify --compare`) catching
            the K1 `Int.min` crash while agreeing on normal inputs.
  6. exp6 — Learned mutant-to-test causal sensitivity graph (`sensitivity.tsv`
            populated by `--mutation-gate report` and shown by `swarm memory`).

Run with:
    uv run --offline --no-project python -B bench/breakthrough/proof_bench.py \
        --swarm target/debug/swarm --out /path/to/results
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import os
import platform
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

REPO = Path(__file__).resolve().parent.parent.parent
DEFAULT_SWARM = REPO / "target" / "debug" / "swarm"
GOALS_PATH = REPO / "bench" / "autonomy" / "goals.py"

GIT_IDENT = [
    "-c", "user.name=Breakthrough",
    "-c", "user.email=breakthrough@example.invalid",
    "-c", "commit.gpgsign=false",
]
TASK_MARKER = "BREAKTHROUGH_TASK: "
STAGGER_S = 1.5
UNITTEST_SUITE = "python3 -m unittest discover -s tests -t ."
COMMON_RUN_FLAGS = ["--no-slots", "--no-broker", "--no-governor"]
EXPERIMENT_IDS = ("exp1", "exp2", "exp3", "exp4", "exp5", "exp6")

# Archived LLM planner usage from bench/results/2026-12-15/ (4 goals each).
ARCHIVED_PLANNER_UNITS = {
    "luna_medium_4_goals": 440_268,
    "ablation_pilot_4_goals": 747_186,
}

# ---------------------------------------------------------------------------
# Process, environment, and Git helpers (strictly isolated, never touch ~/.swarm)
# ---------------------------------------------------------------------------


def clean_env(extra: dict[str, str] | None = None) -> dict[str, str]:
    """Return a sanitized environment free of inherited GIT_* / SWARM_* state."""
    env = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith(("GIT_", "SWARM_"))
    }
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    if extra:
        env.update(extra)
    return env


def run_cmd(
    args: list[str],
    *,
    cwd: Path | None = None,
    env: dict[str, str] | None = None,
    stdin_text: str | None = None,
    timeout: int = 180,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        args,
        cwd=str(cwd) if cwd is not None else None,
        env=env if env is not None else clean_env(),
        input=stdin_text,
        capture_output=True,
        text=True,
        timeout=timeout,
    )


def git(repo: Path, *args: str) -> str:
    done = run_cmd(["git", "-C", str(repo), *GIT_IDENT, *args])
    if done.returncode != 0:
        raise RuntimeError(
            f"git {' '.join(args)} failed in {repo}: "
            f"{done.stderr.strip() or done.stdout.strip()}"
        )
    return done.stdout.strip()


def write_files(root: Path, files: dict[str, str]) -> None:
    for rel, content in files.items():
        target = root / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content, encoding="utf-8")


def init_git_repo(repo: Path, files: dict[str, str], message: str = "base") -> str:
    repo.mkdir(parents=True, exist_ok=True)
    write_files(repo, files)
    git(repo, "init", "-q", "-b", "main")
    git(repo, "add", "-A")
    git(repo, "commit", "-qm", message)
    return git(repo, "rev-parse", "HEAD")


def commit_files(repo: Path, files: dict[str, str], message: str) -> str:
    write_files(repo, files)
    git(repo, "add", "-A")
    git(repo, "commit", "-qm", message)
    return git(repo, "rev-parse", "HEAD")


def export_ref(repo: Path, ref: str, dest: Path) -> Path:
    """Export a committed Git tree into `dest` for independent verification."""
    dest.mkdir(parents=True, exist_ok=True)
    archive = subprocess.run(
        ["git", "-C", str(repo), "archive", ref],
        capture_output=True,
        check=True,
        env=clean_env(),
    )
    subprocess.run(
        ["tar", "-x", "-C", str(dest)],
        input=archive.stdout,
        check=True,
        env=clean_env(),
    )
    return dest


def ref_exists(repo: Path, ref: str) -> bool:
    done = run_cmd(["git", "-C", str(repo), "rev-parse", "--verify", "--quiet", ref])
    return done.returncode == 0


def parse_json_output(raw: str) -> Any:
    """Parse JSON printed by `swarm ... --json`."""
    text = raw.strip()
    if not text:
        raise ValueError("empty JSON output")
    return json.loads(text)


def read_summary_json(run_dir: Path) -> dict[str, Any]:
    path = run_dir / "summary.json"
    if not path.is_file():
        return {}
    return json.loads(path.read_text(encoding="utf-8"))


def read_proof_json(run_dir: Path) -> dict[str, Any] | None:
    path = run_dir / "mutation-proof.json"
    if not path.is_file():
        return None
    return json.loads(path.read_text(encoding="utf-8"))


def read_events_jsonl(run_dir: Path) -> list[dict[str, Any]]:
    path = run_dir / "events.jsonl"
    if not path.is_file():
        return []
    events: list[dict[str, Any]] = []
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            events.append(json.loads(line))
        except json.JSONDecodeError:
            continue
    return events


def read_results_rows(run_dir: Path) -> dict[str, Any]:
    """Parse worker rows and `# task_final` diagnostics from `results.tsv`."""
    path = run_dir / "results.tsv"
    workers: list[dict[str, str]] = []
    task_finals: list[dict[str, str]] = []
    if not path.is_file():
        return {"workers": workers, "task_finals": task_finals}
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.startswith("agent-"):
            cols = line.split("\t")
            workers.append({
                "agent": cols[0] if len(cols) > 0 else "",
                "outcome": cols[1] if len(cols) > 1 else "",
                "commit": cols[7] if len(cols) > 7 else "",
                "resolution": cols[8] if len(cols) > 8 else "",
            })
        elif line.startswith("# task_final\t"):
            cols = line.split("\t")
            task_finals.append({
                "agent": cols[1] if len(cols) > 1 else "",
                "outcome": cols[2] if len(cols) > 2 else "",
                "commit": cols[3] if len(cols) > 3 else "",
                "detail": cols[4] if len(cols) > 4 else "",
            })
    return {"workers": workers, "task_finals": task_finals}


def read_sensitivity_tsv(memory_dir: Path) -> list[dict[str, str]]:
    """Parse `<memory_dir>/sensitivity.tsv` rows (`unix, file, test_id, source`)."""
    path = memory_dir / "sensitivity.tsv"
    if not path.is_file():
        return []
    rows: list[dict[str, str]] = []
    for line in path.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        cols = line.split("\t")
        if len(cols) >= 4:
            rows.append({
                "unix": cols[0],
                "file": cols[1],
                "test_id": cols[2],
                "source": cols[3],
            })
    return rows


# ---------------------------------------------------------------------------
# Deterministic scripted worker generator (zero LLM calls)
# ---------------------------------------------------------------------------

WORKER_SCRIPT = f"""#!/usr/bin/env python3
import json
import sys
import time
from pathlib import Path

MARKER = {TASK_MARKER!r}
manifest_path = Path(sys.argv[1])
manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
prompt = sys.stdin.read()
task_name = None
for line in prompt.splitlines():
    if line.startswith(MARKER):
        task_name = line[len(MARKER):].strip()
        break
if not task_name or task_name not in manifest:
    sys.stderr.write(f"unknown breakthrough task: {{task_name!r}}\\n")
    sys.exit(2)
spec = manifest[task_name]
delay = float(spec.get("sleep_s", 0.0))
if delay > 0.0:
    time.sleep(delay)
for rel, content in spec.get("files", {{}}).items():
    target = Path(rel)
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(content, encoding="utf-8")
"""


def write_scripted_tasks(
    root: Path,
    tasks: list[dict[str, Any]],
) -> tuple[list[Path], Path, Path]:
    """Write Markdown task files, an edit manifest, and a deterministic worker."""
    root.mkdir(parents=True, exist_ok=True)
    manifest: dict[str, dict[str, Any]] = {}
    task_paths: list[Path] = []
    for spec in tasks:
        name = spec["name"]
        manifest[name] = {
            "sleep_s": float(spec.get("sleep_s", 0.0)),
            "files": spec["files"],
        }
        lines = ["---", f"name: {name}"]
        if spec.get("depends_on"):
            lines.append(f"depends_on: [{', '.join(spec['depends_on'])}]")
        if spec.get("accept"):
            lines.append(f"accept: {spec['accept']}")
        lines += ["---", f"{TASK_MARKER}{name}", spec.get("body", f"Apply task {name}."), ""]
        task_path = root / f"{name}.md"
        task_path.write_text("\n".join(lines), encoding="utf-8")
        task_paths.append(task_path)

    manifest_path = root / "edits.json"
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    worker_path = root / "worker.py"
    worker_path.write_text(WORKER_SCRIPT, encoding="utf-8")
    return task_paths, worker_path, manifest_path


def make_check(name: str, ok: bool, detail: str) -> dict[str, Any]:
    return {"name": name, "ok": bool(ok), "detail": detail}


# ---------------------------------------------------------------------------
# Pure fixture builders (unit-tested independently of the compiled binary)
# ---------------------------------------------------------------------------

EXP1_BASE_FILES = {
    "domain.py": "def version():\n    return 1\n",
    "tests/__init__.py": "",
    "tests/test_domain.py": (
        "import unittest\n"
        "import domain\n\n\n"
        "class DomainTests(unittest.TestCase):\n"
        "    def test_version(self):\n"
        "        self.assertEqual(domain.version(), 1)\n"
    ),
}

# Models K1 boundary/Int.min overflow guard + S2 whitespace stripping.
# Every generated mutant on this diff is killable by boundary tests (0 equivalent mutants):
#   1. OverflowGuard: `abs(` -> `(`
#   2. BoundaryFlip: `percent <= 47` -> `percent < 47`
#   3. BoundaryFlip: `percent <= 64` -> `percent < 64`
#   4. BoundaryFlip: `percent <= -9223372036854775808` -> `percent < -9223372036854775808`
#   5. StringTrim: `.strip()` -> `.strip('\\0')`
#   6. ArithmeticFlip: `percent - target` -> `percent + target`
EXP1_DOMAIN_CODE = (
    "def version():\n"
    "    return 1\n\n\n"
    "def closest_pass_style(percent):\n"
    "    if percent <= 47:\n"
    "        return \"run_focused\"\n"
    "    if percent <= 64:\n"
    "        return \"balanced\"\n"
    "    return \"pass_focused\"\n\n\n"
    "def safe_abs_delta(percent, target):\n"
    "    if percent <= -9223372036854775808:\n"
    "        return 9223372036854775807\n"
    "    return abs(percent - target)\n\n\n"
    "def parse_item(raw):\n"
    "    return raw.strip()\n"
)

EXP1_WEAK_TEST = (
    "import unittest\n"
    "import domain\n\n\n"
    "class DomainTests(unittest.TestCase):\n"
    "    def test_version(self):\n"
    "        self.assertEqual(domain.version(), 1)\n\n"
    "    def test_public_examples(self):\n"
    "        self.assertEqual(domain.closest_pass_style(20), \"run_focused\")\n"
    "        self.assertEqual(domain.closest_pass_style(60), \"balanced\")\n"
    "        self.assertEqual(domain.closest_pass_style(80), \"pass_focused\")\n"
    "        self.assertEqual(domain.safe_abs_delta(60, 55), 5)\n"
    "        self.assertEqual(domain.parse_item(\"alpha\"), \"alpha\")\n"
)

EXP1_STRONG_TEST = (
    EXP1_WEAK_TEST
    + "\n"
    "    def test_boundaries_and_whitespace(self):\n"
    "        self.assertEqual(domain.closest_pass_style(47), \"run_focused\")\n"
    "        self.assertEqual(domain.closest_pass_style(64), \"balanced\")\n"
    "        self.assertEqual(\n"
    "            domain.safe_abs_delta(-9223372036854775808, 55),\n"
    "            9223372036854775807,\n"
    "        )\n"
    "        self.assertEqual(domain.safe_abs_delta(40, 55), 15)\n"
    "        self.assertEqual(domain.parse_item(\"  alpha  \"), \"alpha\")\n"
)


def build_exp1_fixture() -> dict[str, Any]:
    return {
        "base_files": dict(EXP1_BASE_FILES),
        "weak_files": {
            "domain.py": EXP1_DOMAIN_CODE,
            "tests/test_domain.py": EXP1_WEAK_TEST,
        },
        "strong_files": {
            "domain.py": EXP1_DOMAIN_CODE,
            "tests/test_domain.py": EXP1_STRONG_TEST,
        },
        "test_cmd": UNITTEST_SUITE,
    }


EXP2_BASE_FILES = {
    "pricing.py": (
        "def compute_discount(amount):\n"
        "    return amount - (amount // 10)\n"
    ),
    "checkout.py": (
        "from pricing import compute_discount\n\n\n"
        "def base_checkout(amount):\n"
        "    return amount\n"
    ),
    "tests/__init__.py": "",
    "tests/test_pricing.py": (
        "import unittest\n"
        "from pricing import compute_discount\n\n\n"
        "class PricingTests(unittest.TestCase):\n"
        "    def test_standard_discount(self):\n"
        "        self.assertEqual(compute_discount(100), 90)\n"
    ),
    "tests/test_checkout.py": (
        "import unittest\n"
        "import checkout\n\n\n"
        "class CheckoutTests(unittest.TestCase):\n"
        "    def test_base_checkout(self):\n"
        "        self.assertEqual(checkout.base_checkout(100), 100)\n"
    ),
    "tests/test_integration.py": (
        "import unittest\n"
        "import checkout\n\n\n"
        "class IntegrationTests(unittest.TestCase):\n"
        "    def test_end_to_end_checkout(self):\n"
        "        self.assertEqual(checkout.base_checkout(100), 100)\n"
        "        if hasattr(checkout, \"promo_checkout\"):\n"
        "            self.assertEqual(checkout.promo_checkout(100), 90)\n"
    ),
}

EXP2_WORKER1_FILES = {
    "pricing.py": (
        "def compute_discount(amount, tier):\n"
        "    pct = 20 if tier == \"vip\" else 10\n"
        "    return amount - (amount * pct // 100)\n"
    ),
    "tests/test_pricing.py": (
        "import unittest\n"
        "from pricing import compute_discount\n\n\n"
        "class PricingTests(unittest.TestCase):\n"
        "    def test_tiered_discount(self):\n"
        "        self.assertEqual(compute_discount(100, \"standard\"), 90)\n"
        "        self.assertEqual(compute_discount(100, \"vip\"), 80)\n"
    ),
}

EXP2_WORKER2_FILES = {
    "checkout.py": (
        "from pricing import compute_discount\n\n\n"
        "def base_checkout(amount):\n"
        "    return amount\n\n\n"
        "def promo_checkout(amount):\n"
        "    return compute_discount(amount)\n"
    ),
    "tests/test_checkout.py": (
        "import unittest\n"
        "from unittest.mock import patch\n"
        "import checkout\n\n\n"
        "class CheckoutTests(unittest.TestCase):\n"
        "    def test_base_checkout(self):\n"
        "        self.assertEqual(checkout.base_checkout(100), 100)\n\n"
        "    def test_promo_checkout_mocked(self):\n"
        "        with patch(\"checkout.compute_discount\", return_value=90):\n"
        "            self.assertEqual(checkout.promo_checkout(100), 90)\n"
    ),
}


def build_exp2_fixture(stagger_s: float = STAGGER_S) -> dict[str, Any]:
    return {
        "base_files": dict(EXP2_BASE_FILES),
        "tasks": [
            {
                "name": "pricing_sig",
                "sleep_s": 0.0,
                "files": dict(EXP2_WORKER1_FILES),
                "body": "Require tier parameter on pricing.compute_discount and update pricing tests.",
            },
            {
                "name": "checkout_caller",
                "sleep_s": stagger_s,
                "files": dict(EXP2_WORKER2_FILES),
                "body": "Add promo_checkout calling compute_discount(amount) in checkout.py.",
            },
        ],
        "test_cmd": UNITTEST_SUITE,
    }


def build_exp3_fixtures(stagger_s: float = STAGGER_S) -> list[dict[str, Any]]:
    """Return 3 structural merge sub-cases (`|base| > 0`) + 1 rewrite safety control."""
    return [
        {
            "id": "trailing_comma",
            "title": "Rust enum + JSON array trailing-comma extension",
            "expect_structural_resolve": True,
            "base_files": {
                "variants.rs": (
                    "pub enum EventKind {\n"
                    "    Start,\n"
                    "    Finish\n"
                    "}\n"
                ),
                "items.json": (
                    "[\n"
                    "  \"alpha\",\n"
                    "  \"beta\"\n"
                    "]\n"
                ),
                "check.py": (
                    "import json\n"
                    "from pathlib import Path\n\n"
                    "items = json.loads(Path(\"items.json\").read_text(encoding=\"utf-8\"))\n"
                    "assert isinstance(items, list) and \"alpha\" in items and \"beta\" in items\n"
                    "src = Path(\"variants.rs\").read_text(encoding=\"utf-8\")\n"
                    "assert \"<<<<<<<\" not in src and \">>>>>>>\" not in src\n"
                    "body = src.split(\"{\", 1)[1].split(\"}\", 1)[0]\n"
                    "lines = [ln.strip() for ln in body.splitlines() if ln.strip()]\n"
                    "for ln in lines[:-1]:\n"
                    "    assert ln.endswith(\",\"), f\"missing comma on {ln!r}\"\n"
                    "assert lines[0] == \"Start,\" and lines[1].rstrip(\",\") == \"Finish\"\n"
                ),
            },
            "tasks": [
                {
                    "name": "add_retry",
                    "sleep_s": 0.0,
                    "files": {
                        "variants.rs": (
                            "pub enum EventKind {\n"
                            "    Start,\n"
                            "    Finish,\n"
                            "    Retry\n"
                            "}\n"
                        ),
                        "items.json": (
                            "[\n"
                            "  \"alpha\",\n"
                            "  \"beta\",\n"
                            "  \"gamma\"\n"
                            "]\n"
                        ),
                    },
                },
                {
                    "name": "add_cancel",
                    "sleep_s": stagger_s,
                    "files": {
                        "variants.rs": (
                            "pub enum EventKind {\n"
                            "    Start,\n"
                            "    Finish,\n"
                            "    Cancel\n"
                            "}\n"
                        ),
                        "items.json": (
                            "[\n"
                            "  \"alpha\",\n"
                            "  \"beta\",\n"
                            "  \"delta\"\n"
                            "]\n"
                        ),
                    },
                },
            ],
            "test_cmd": "python3 -B check.py",
            "verify_merged": (
                "import json; from pathlib import Path; "
                "items = json.loads(Path('items.json').read_text()); "
                "src = Path('variants.rs').read_text(); "
                "assert set(items) == {'alpha', 'beta', 'gamma', 'delta'}; "
                "assert 'Retry,' in src and 'Cancel' in src"
            ),
        },
        {
            "id": "imports",
            "title": "Python import block concurrent addition + reorder/dedup",
            "expect_structural_resolve": True,
            "base_files": {
                "app.py": (
                    "import sys\n"
                    "import os\n\n\n"
                    "def describe():\n"
                    "    return \"ok\"\n"
                ),
                "check.py": (
                    "from pathlib import Path\n"
                    "import app\n\n"
                    "assert app.describe() == \"ok\"\n"
                    "lines = [ln.strip() for ln in Path(\"app.py\").read_text(encoding=\"utf-8\").splitlines() if ln.startswith(\"import \")]\n"
                    "assert len(lines) == len(set(lines)), f\"duplicate imports: {lines}\"\n"
                ),
            },
            "tasks": [
                {
                    "name": "imports_json",
                    "sleep_s": 0.0,
                    "files": {
                        "app.py": (
                            "import json\n"
                            "import math\n"
                            "import os\n"
                            "import sys\n\n\n"
                            "def describe():\n"
                            "    return \"ok\"\n"
                        ),
                    },
                },
                {
                    "name": "imports_re",
                    "sleep_s": stagger_s,
                    "files": {
                        "app.py": (
                            "import math\n"
                            "import os\n"
                            "import re\n"
                            "import sys\n\n\n"
                            "def describe():\n"
                            "    return \"ok\"\n"
                        ),
                    },
                },
            ],
            "test_cmd": "python3 -B check.py",
            "verify_merged": (
                "from pathlib import Path; "
                "lines = [ln.strip() for ln in Path('app.py').read_text().splitlines() if ln.startswith('import ')]; "
                "assert len(lines) == 5 and set(lines) == {'import sys', 'import os', 'import json', 'import math', 'import re'}"
            ),
        },
        {
            "id": "manifest_kv",
            "title": "JSON + TOML manifest key-value additions",
            "expect_structural_resolve": True,
            "base_files": {
                "manifest.json": (
                    "{\n"
                    "  \"name\": \"demo\",\n"
                    "  \"version\": \"1.0.0\"\n"
                    "}\n"
                ),
                "settings.toml": (
                    "[features]\n"
                    "alpha = false\n"
                    "zebra = false\n"
                ),
                "check.py": (
                    "import json\n"
                    "from pathlib import Path\n\n"
                    "data = json.loads(Path(\"manifest.json\").read_text(encoding=\"utf-8\"))\n"
                    "assert data[\"name\"] == \"demo\" and data[\"version\"] == \"1.0.0\"\n"
                    "kv_lines = [ln.strip() for ln in Path(\"settings.toml\").read_text(encoding=\"utf-8\").splitlines() if \"=\" in ln]\n"
                    "keys = [ln.split(\"=\", 1)[0].strip() for ln in kv_lines]\n"
                    "assert len(keys) == len(set(keys)) and \"zebra\" in keys and \"alpha\" in keys\n"
                ),
            },
            "tasks": [
                {
                    "name": "kv_pricing",
                    "sleep_s": 0.0,
                    "files": {
                        "manifest.json": (
                            "{\n"
                            "  \"name\": \"demo\",\n"
                            "  \"version\": \"1.0.0\",\n"
                            "  \"pricing\": \"1.0.0\"\n"
                            "}\n"
                        ),
                        "settings.toml": (
                            "[features]\n"
                            "alpha = true\n"
                            "beta = true\n"
                            "zebra = false\n"
                        ),
                    },
                },
                {
                    "name": "kv_checkout",
                    "sleep_s": stagger_s,
                    "files": {
                        "manifest.json": (
                            "{\n"
                            "  \"name\": \"demo\",\n"
                            "  \"version\": \"1.0.0\",\n"
                            "  \"checkout\": \"1.0.0\"\n"
                            "}\n"
                        ),
                        "settings.toml": (
                            "[features]\n"
                            "alpha = false\n"
                            "gamma = true\n"
                            "zebra = true\n"
                        ),
                    },
                },
            ],
            "test_cmd": "python3 -B check.py",
            "verify_merged": (
                "import json; from pathlib import Path; "
                "data = json.loads(Path('manifest.json').read_text()); "
                "assert set(data) == {'name', 'version', 'pricing', 'checkout'}; "
                "kv = {ln.split('=', 1)[0].strip(): ln.split('=', 1)[1].strip() "
                "for ln in Path('settings.toml').read_text().splitlines() if '=' in ln}; "
                "assert kv == {'alpha': 'true', 'zebra': 'true', 'beta': 'true', 'gamma': 'true'}"
            ),
        },
        {
            "id": "semantic_rewrite_control",
            "title": "Safety control: genuine in-place semantic rewrite conflict",
            "expect_structural_resolve": False,
            "base_files": {
                "policy.py": (
                    "def tax_rate():\n"
                    "    return 5\n"
                ),
                "check.py": (
                    "import policy\n\n"
                    "assert isinstance(policy.tax_rate(), int)\n"
                ),
            },
            "tasks": [
                {
                    "name": "rate_eight",
                    "sleep_s": 0.0,
                    "files": {
                        "policy.py": (
                            "def tax_rate():\n"
                            "    return 8\n"
                        ),
                    },
                },
                {
                    "name": "rate_twelve",
                    "sleep_s": stagger_s,
                    "files": {
                        "policy.py": (
                            "def tax_rate():\n"
                            "    return 12\n"
                        ),
                    },
                },
            ],
            "test_cmd": "python3 -B check.py",
            "verify_merged": None,
        },
    ]


def load_w1_to_w6_goals(goals_path: Path = GOALS_PATH) -> list[dict[str, Any]]:
    """Load the six Rust autonomy goals (W1-W6) directly from `bench/autonomy/goals.py`."""
    spec = importlib.util.spec_from_file_location("swarm_autonomy_goals", goals_path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load goals module from {goals_path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    live = module.LIVE
    out: list[dict[str, Any]] = []
    for key in ("W1", "W2", "W3", "W4", "W5", "W6"):
        goal = live[key]
        # This routing experiment runs against today's source. The original
        # autonomy goals and their standalone probes use a pinned Git base.
        paths = {p: p.replace("swarm-queue/src/", "swarm-core/src/")
                 if Path(p).name in {"dag.rs", "sha256.rs", "toml_lite.rs", "json.rs"}
                 else p for p in goal.files}
        text = goal.goal()
        for original, current in paths.items():
            text = text.replace(original, current)
        out.append({
            "key": key,
            "category": goal.category,
            "files": list(paths.values()),
            "groups": [[paths[p] for p in group] for group in goal.groups],
            "goal_text": text,
            "expected_tasks": 2 if goal.category == "separable" else 1,
        })
    return out


EXP5_PROBE_PY = (
    "import os\n"
    "import sys\n"
    "from style import closest_style\n\n"
    "raw = os.environ.get(\"SWARM_PROBE_INPUT\")\n"
    "if raw is None or raw == \"\":\n"
    "    raw = sys.stdin.read()\n"
    "print(closest_style(int(raw.strip())))\n"
)

EXP5_BASE_STYLE = (
    "def closest_style(percent):\n"
    "    return \"balanced\"\n"
)

EXP5_BUG_STYLE = (
    "INT64_MIN = -(1 << 63)\n"
    "INT64_MAX = (1 << 63) - 1\n"
    "STYLES = ((\"runFocused\", 40), (\"balanced\", 55), (\"passFocused\", 73))\n\n\n"
    "def _i64_sub(a, b):\n"
    "    diff = a - b\n"
    "    if diff < INT64_MIN or diff > INT64_MAX:\n"
    "        raise OverflowError(f\"Int64 overflow computing {a} - {b}\")\n"
    "    return diff\n\n\n"
    "def closest_style(percent):\n"
    "    return min(STYLES, key=lambda item: (abs(_i64_sub(percent, item[1])), item[1]))[0]\n"
)

EXP5_FIX_STYLE = (
    "STYLES = ((\"runFocused\", 40), (\"balanced\", 55), (\"passFocused\", 73))\n\n\n"
    "def closest_style(percent):\n"
    "    if percent <= 40:\n"
    "        return \"runFocused\"\n"
    "    if percent >= 73:\n"
    "        return \"passFocused\"\n"
    "    return min(STYLES, key=lambda item: (abs(percent - item[1]), item[1]))[0]\n"
)


def build_exp5_fixture(repo_dir: Path) -> dict[str, Any]:
    """Create a repo with `bug` (K1 Int.min crash) and `fix` branches."""
    base_sha = init_git_repo(
        repo_dir,
        {"style.py": EXP5_BASE_STYLE, "probe.py": EXP5_PROBE_PY},
        "base",
    )
    git(repo_dir, "checkout", "-qb", "bug", base_sha)
    bug_sha = commit_files(repo_dir, {"style.py": EXP5_BUG_STYLE}, "K1 Int.min overflow candidate")
    git(repo_dir, "checkout", "-qb", "fix", base_sha)
    fix_sha = commit_files(repo_dir, {"style.py": EXP5_FIX_STYLE}, "K1 safe boundary candidate")
    git(repo_dir, "checkout", "-q", "main")
    return {
        "base_sha": base_sha,
        "bug_sha": bug_sha,
        "fix_sha": fix_sha,
        "probe_cmd": "python3 -B probe.py",
        "normal_inputs": ["20", "50", "60", "64", "100"],
        "boundary_inputs": ["50", "60", "-9223372036854775808"],
    }


EXP6_BASE_FILES = {
    "billing.py": "def version():\n    return 1\n",
    "shipping.py": "def version():\n    return 1\n",
    "tests/__init__.py": "",
    "tests/test_billing.py": (
        "import unittest\n"
        "import billing\n\n\n"
        "class BillingTests(unittest.TestCase):\n"
        "    def test_version(self):\n"
        "        self.assertEqual(billing.version(), 1)\n"
    ),
    "tests/test_shipping.py": (
        "import unittest\n"
        "import shipping\n\n\n"
        "class ShippingTests(unittest.TestCase):\n"
        "    def test_version(self):\n"
        "        self.assertEqual(shipping.version(), 1)\n"
    ),
}

EXP6_TASKS = [
    {
        "name": "billing_tax",
        "sleep_s": 0.0,
        "files": {
            "billing.py": (
                "def version():\n"
                "    return 1\n\n\n"
                "def apply_tax(amount):\n"
                "    if amount <= 10:\n"
                "        return 0\n"
                "    return amount + (amount // 10)\n"
            ),
            "tests/test_billing.py": (
                "import unittest\n"
                "import billing\n\n\n"
                "class BillingTests(unittest.TestCase):\n"
                "    def test_version(self):\n"
                "        self.assertEqual(billing.version(), 1)\n\n"
                "    def test_tax_exempt_threshold(self):\n"
                "        self.assertEqual(billing.apply_tax(10), 0)\n"
                "        self.assertEqual(billing.apply_tax(0), 0)\n\n"
                "    def test_tax_positive(self):\n"
                "        self.assertEqual(billing.apply_tax(100), 110)\n"
            ),
        },
        "body": "Add apply_tax to billing.py with boundary unit tests.",
    },
    {
        "name": "shipping_fee",
        "sleep_s": 0.0,
        "files": {
            "shipping.py": (
                "def version():\n"
                "    return 1\n\n\n"
                "def shipping_fee(weight):\n"
                "    if weight <= 5:\n"
                "        return 0\n"
                "    return weight * 2\n"
            ),
            "tests/test_shipping.py": (
                "import unittest\n"
                "import shipping\n\n\n"
                "class ShippingTests(unittest.TestCase):\n"
                "    def test_version(self):\n"
                "        self.assertEqual(shipping.version(), 1)\n\n"
                "    def test_free_shipping_threshold(self):\n"
                "        self.assertEqual(shipping.shipping_fee(5), 0)\n"
                "        self.assertEqual(shipping.shipping_fee(6), 12)\n"
            ),
        },
        "body": "Add shipping_fee to shipping.py with threshold unit tests.",
    },
]


def build_exp6_fixture() -> dict[str, Any]:
    return {
        "base_files": dict(EXP6_BASE_FILES),
        "tasks": [dict(t) for t in EXP6_TASKS],
        "test_cmd": UNITTEST_SUITE,
    }


# ---------------------------------------------------------------------------
# Experiment runners (executing the real compiled `swarm` binary)
# ---------------------------------------------------------------------------


def _baseline_accepts_weak(exit_code: int | None, landed: int | None) -> bool:
    return exit_code == 0 and landed == 1


def run_exp1(swarm: Path, work: Path) -> dict[str, Any]:
    """Exp 1: False-`verified` elimination via Proof-Carrying Mutation Gate."""
    started = time.monotonic()
    root = work / "exp1"
    root.mkdir(parents=True, exist_ok=True)
    env = clean_env({"SWARM_HOME": str(root / "home")})
    fix = build_exp1_fixture()

    # --- Arm A: Baseline `swarm run` (mutation gate off) with weak public test ---
    base_dir = root / "baseline"
    base_repo = base_dir / "repo"
    init_git_repo(base_repo, fix["base_files"])
    weak_tasks, weak_worker, weak_manifest = write_scripted_tasks(
        base_dir / "tasks",
        [{"name": "domain_weak", "files": fix["weak_files"]}],
    )
    base_run = base_dir / "run"
    base_proc = run_cmd(
        [
            str(swarm), "run", str(base_repo), "swarm/exp1-base", str(base_run),
            fix["test_cmd"], *COMMON_RUN_FLAGS,
            *[str(p) for p in weak_tasks],
            "--", "python3", "-B", str(weak_worker), str(weak_manifest),
        ],
        cwd=base_dir,
        env=env,
    )
    base_summary = read_summary_json(base_run)
    base_rows = read_results_rows(base_run)

    # --- Arm B: Breakthrough `swarm run --mutation-gate enforce --mutation-min-kill 100` (weak test) ---
    enforce_weak_dir = root / "enforce_weak"
    enforce_weak_repo = enforce_weak_dir / "repo"
    init_git_repo(enforce_weak_repo, fix["base_files"])
    ew_tasks, ew_worker, ew_manifest = write_scripted_tasks(
        enforce_weak_dir / "tasks",
        [{"name": "domain_weak", "files": fix["weak_files"]}],
    )
    ew_run = enforce_weak_dir / "run"
    ew_proc = run_cmd(
        [
            str(swarm), "run", str(enforce_weak_repo), "swarm/exp1-weak", str(ew_run),
            fix["test_cmd"],
            "--mutation-gate", "enforce", "--mutation-min-kill", "100", "--mutation-budget", "8",
            *COMMON_RUN_FLAGS,
            *[str(p) for p in ew_tasks],
            "--", "python3", "-B", str(ew_worker), str(ew_manifest),
        ],
        cwd=enforce_weak_dir,
        env=env,
    )
    ew_summary = read_summary_json(ew_run)
    ew_rows = read_results_rows(ew_run)
    ew_events = read_events_jsonl(ew_run)
    ew_guard_details = " ".join(
        str(ev.get("detail", ""))
        for ev in ew_events
        if ev.get("event") == "guard_verdict"
    )
    ew_diag = (
        " ".join(r["detail"] for r in ew_rows["task_finals"])
        + "\n"
        + ew_guard_details
        + "\n"
        + ew_proc.stdout
        + ew_proc.stderr
    )

    # --- Arm C: Breakthrough `swarm run --mutation-gate enforce --mutation-min-kill 100` (strong test) ---
    enforce_strong_dir = root / "enforce_strong"
    enforce_strong_repo = enforce_strong_dir / "repo"
    init_git_repo(enforce_strong_repo, fix["base_files"])
    es_tasks, es_worker, es_manifest = write_scripted_tasks(
        enforce_strong_dir / "tasks",
        [{"name": "domain_strong", "files": fix["strong_files"]}],
    )
    es_run = enforce_strong_dir / "run"
    es_proc = run_cmd(
        [
            str(swarm), "run", str(enforce_strong_repo), "swarm/exp1-strong", str(es_run),
            fix["test_cmd"],
            "--mutation-gate", "enforce", "--mutation-min-kill", "100", "--mutation-budget", "8",
            *COMMON_RUN_FLAGS,
            *[str(p) for p in es_tasks],
            "--", "python3", "-B", str(es_worker), str(es_manifest),
        ],
        cwd=enforce_strong_dir,
        env=env,
    )
    es_summary = read_summary_json(es_run)
    es_proof = read_proof_json(es_run)

    # --- Standalone `swarm verify` on weak vs strong branches ---
    verify_repo = root / "verify_repo"
    base_sha = init_git_repo(verify_repo, fix["base_files"])
    git(verify_repo, "checkout", "-qb", "weak", base_sha)
    commit_files(verify_repo, fix["weak_files"], "weak public test only")
    git(verify_repo, "checkout", "-qb", "strong", base_sha)
    commit_files(verify_repo, fix["strong_files"], "full boundary and whitespace tests")
    git(verify_repo, "checkout", "-q", "main")

    vw_proc = run_cmd(
        [
            str(swarm), "verify", str(verify_repo), "main..weak",
            "--test", fix["test_cmd"], "--min-kill", "100", "--mutation-budget", "8", "--json",
        ],
        cwd=root,
        env=env,
    )
    vs_proc = run_cmd(
        [
            str(swarm), "verify", str(verify_repo), "main..strong",
            "--test", fix["test_cmd"], "--min-kill", "100", "--mutation-budget", "8", "--json",
        ],
        cwd=root,
        env=env,
    )
    vw_json = parse_json_output(vw_proc.stdout) if vw_proc.stdout.strip() else {}
    vs_json = parse_json_output(vs_proc.stdout) if vs_proc.stdout.strip() else {}

    vw_mut = vw_json.get("mutation") or {}
    vs_mut = vs_json.get("mutation") or {}
    surviving_kinds = sorted({
        o["spec"]["kind"]
        for o in vw_mut.get("outcomes", [])
        if o.get("status") == "survived"
    })
    surviving_sites = [
        f"{o['spec']['file']}:{o['spec']['line']}"
        for o in vw_mut.get("outcomes", [])
        if o.get("status") == "survived"
    ]

    checks = [
        make_check(
            "baseline_accepts_weak",
            _baseline_accepts_weak(base_proc.returncode, base_summary.get("landed")),
            f"exit={base_proc.returncode} landed={base_summary.get('landed')}",
        ),
        make_check(
            "enforce_rejects_weak_with_file_line",
            ew_summary.get("landed") == 0 and "domain.py:" in ew_diag,
            f"landed={ew_summary.get('landed')} has_file_line={'domain.py:' in ew_diag}",
        ),
        make_check(
            "enforce_accepts_strong_100pct",
            es_proc.returncode == 0
            and es_summary.get("landed") == 1
            and (es_proof or {}).get("kill_rate_pct") == 100
            and (es_proof or {}).get("survived") == 0,
            f"exit={es_proc.returncode} landed={es_summary.get('landed')} "
            f"kill_rate={(es_proof or {}).get('kill_rate_pct')}%",
        ),
        make_check(
            "verify_catches_weak_mutants",
            vw_proc.returncode == 1
            and vw_json.get("test_passed") is True
            and vw_json.get("passed") is False
            and {"boundary_flip", "overflow_guard", "string_trim"}.issubset(set(surviving_kinds)),
            f"exit={vw_proc.returncode} kill_rate={vw_mut.get('kill_rate_pct')}% "
            f"survived={vw_mut.get('survived')} kinds={surviving_kinds}",
        ),
        make_check(
            "verify_passes_strong_100pct",
            vs_proc.returncode == 0
            and vs_json.get("passed") is True
            and vs_mut.get("kill_rate_pct") == 100
            and vs_mut.get("survived") == 0,
            f"exit={vs_proc.returncode} kill_rate={vs_mut.get('kill_rate_pct')}% "
            f"killed={vs_mut.get('killed')}/{vs_mut.get('tested')}",
        ),
    ]
    return {
        "id": "exp1",
        "title": "False-verified elimination (Proof-Carrying Mutation Gate)",
        "passed": all(c["ok"] for c in checks),
        "wall_s": round(time.monotonic() - started, 3),
        "baseline": {
            "landed": base_summary.get("landed"),
            "exit_code": base_proc.returncode,
            "warnings": 0,
            "worker_outcomes": [w["outcome"] for w in base_rows["workers"]],
        },
        "breakthrough": {
            "weak_enforce_landed": ew_summary.get("landed"),
            "weak_verify_kill_rate_pct": vw_mut.get("kill_rate_pct"),
            "weak_verify_survived": vw_mut.get("survived"),
            "weak_surviving_kinds": surviving_kinds,
            "weak_surviving_sites": surviving_sites,
            "strong_enforce_landed": es_summary.get("landed"),
            "strong_verify_kill_rate_pct": vs_mut.get("kill_rate_pct"),
            "strong_verify_killed": vs_mut.get("killed"),
        },
        "details": {
            "verify_weak": vw_json,
            "verify_strong": vs_json,
            "enforce_weak_task_finals": ew_rows["task_finals"],
            "enforce_strong_proof": es_proof,
        },
        "checks": checks,
    }


def _score_python_suite(repo: Path, ref: str, export_dir: Path, test_cmd: str) -> dict[str, Any]:
    if not ref_exists(repo, ref):
        return {"ref_exists": False, "passed": False, "output": "branch missing"}
    tree = export_ref(repo, ref, export_dir)
    done = run_cmd(["sh", "-c", test_cmd], cwd=tree)
    return {
        "ref_exists": True,
        "passed": done.returncode == 0,
        "exit_code": done.returncode,
        "output": (done.stdout + "\n" + done.stderr).strip()[-1000:],
    }


def run_exp2(swarm: Path, work: Path) -> dict[str, Any]:
    """Exp 2: Cross-file semantic write-skew detection (`--ssi=escalate` / `--ssi=strict`)."""
    started = time.monotonic()
    root = work / "exp2"
    root.mkdir(parents=True, exist_ok=True)
    env = clean_env({"SWARM_HOME": str(root / "home")})
    fix = build_exp2_fixture()

    arms: dict[str, dict[str, Any]] = {}
    for arm_name, ssi_args in [
        ("baseline", []),
        ("ssi_escalate", ["--ssi=escalate"]),
        ("ssi_strict", ["--ssi=strict"]),
    ]:
        arm_dir = root / arm_name
        repo = arm_dir / "repo"
        init_git_repo(repo, fix["base_files"])
        tasks, worker, manifest = write_scripted_tasks(arm_dir / "tasks", fix["tasks"])
        run_dir = arm_dir / "run"
        branch = f"swarm/exp2-{arm_name}"
        proc = run_cmd(
            [
                str(swarm), "run", str(repo), branch, str(run_dir),
                fix["test_cmd"], "--affected-tests", "--jobs", "2",
                *ssi_args, *COMMON_RUN_FLAGS,
                *[str(p) for p in tasks],
                "--", "python3", "-B", str(worker), str(manifest),
            ],
            cwd=arm_dir,
            env=env,
        )
        summary = read_summary_json(run_dir)
        events = read_events_jsonl(run_dir)
        rows = read_results_rows(run_dir)
        ssi_events = [e for e in events if e.get("event") == "ssi_hazard"]
        scored = _score_python_suite(repo, branch, arm_dir / "score", fix["test_cmd"])
        arms[arm_name] = {
            "exit_code": proc.returncode,
            "landed": summary.get("landed"),
            "rejected": summary.get("rejected"),
            "conflicts": summary.get("conflicts"),
            "ssi_hazards": summary.get("ssi_hazards", 0),
            "ssi_events": ssi_events,
            "worker_outcomes": [w["outcome"] for w in rows["workers"]],
            "task_finals": rows["task_finals"],
            "full_suite_on_branch": scored,
            "shipped_broken": scored["ref_exists"] and not scored["passed"],
        }

    esc_syms = [
        sym for ev in arms["ssi_escalate"]["ssi_events"]
        for sym in ev.get("symbols", [])
    ]
    strict_syms = [
        sym for ev in arms["ssi_strict"]["ssi_events"]
        for sym in ev.get("symbols", [])
    ]
    strict_detail = " ".join(r["detail"] for r in arms["ssi_strict"]["task_finals"])

    checks = [
        make_check(
            "baseline_ships_broken_write_skew",
            arms["baseline"]["landed"] == 2
            and arms["baseline"]["conflicts"] == 0
            and arms["baseline"]["shipped_broken"] is True
            and "TypeError" in arms["baseline"]["full_suite_on_branch"]["output"],
            f"landed={arms['baseline']['landed']} conflicts={arms['baseline']['conflicts']} "
            f"shipped_broken={arms['baseline']['shipped_broken']}",
        ),
        make_check(
            "ssi_escalate_catches_and_blocks_break",
            arms["ssi_escalate"]["landed"] == 1
            and arms["ssi_escalate"]["ssi_hazards"] >= 1
            and "compute_discount" in esc_syms
            and arms["ssi_escalate"]["full_suite_on_branch"]["passed"] is True,
            f"landed={arms['ssi_escalate']['landed']} hazards={arms['ssi_escalate']['ssi_hazards']} "
            f"symbols={esc_syms} branch_green={arms['ssi_escalate']['full_suite_on_branch']['passed']}",
        ),
        make_check(
            "ssi_strict_rejects_with_symbol_diagnostic",
            arms["ssi_strict"]["landed"] == 1
            and arms["ssi_strict"]["ssi_hazards"] >= 1
            and "compute_discount" in strict_syms
            and "compute_discount" in strict_detail
            and arms["ssi_strict"]["full_suite_on_branch"]["passed"] is True,
            f"landed={arms['ssi_strict']['landed']} hazards={arms['ssi_strict']['ssi_hazards']} "
            f"symbols={strict_syms} branch_green={arms['ssi_strict']['full_suite_on_branch']['passed']}",
        ),
    ]
    return {
        "id": "exp2",
        "title": "Cross-file semantic write-skew detection (ConeLedger SSI)",
        "passed": all(c["ok"] for c in checks),
        "wall_s": round(time.monotonic() - started, 3),
        "baseline": {
            "landed": arms["baseline"]["landed"],
            "conflicts": arms["baseline"]["conflicts"],
            "shipped_broken": arms["baseline"]["shipped_broken"],
        },
        "breakthrough": {
            "escalate_landed": arms["ssi_escalate"]["landed"],
            "escalate_hazards": arms["ssi_escalate"]["ssi_hazards"],
            "escalate_shipped_broken": arms["ssi_escalate"]["shipped_broken"],
            "strict_landed": arms["ssi_strict"]["landed"],
            "strict_hazards": arms["ssi_strict"]["ssi_hazards"],
            "strict_shipped_broken": arms["ssi_strict"]["shipped_broken"],
            "detected_symbols": sorted(set(esc_syms) | set(strict_syms)),
        },
        "details": arms,
        "checks": checks,
    }


def run_exp3(swarm: Path, work: Path) -> dict[str, Any]:
    """Exp 3: Structural 3-way merge (`--union=structural`) vs `--union=append-only`."""
    started = time.monotonic()
    root = work / "exp3"
    root.mkdir(parents=True, exist_ok=True)
    env = clean_env({"SWARM_HOME": str(root / "home")})
    cases = build_exp3_fixtures()

    results_by_case: list[dict[str, Any]] = []
    for case in cases:
        case_row: dict[str, Any] = {
            "id": case["id"],
            "title": case["title"],
            "expect_structural_resolve": case["expect_structural_resolve"],
        }
        for mode in ("append-only", "structural"):
            arm_dir = root / f"{case['id']}-{mode}"
            repo = arm_dir / "repo"
            init_git_repo(repo, case["base_files"])
            tasks, worker, manifest = write_scripted_tasks(arm_dir / "tasks", case["tasks"])
            run_dir = arm_dir / "run"
            branch = f"swarm/exp3-{case['id']}-{mode}"
            proc = run_cmd(
                [
                    str(swarm), "run", str(repo), branch, str(run_dir),
                    case["test_cmd"], f"--union={mode}", "--jobs", "2",
                    *COMMON_RUN_FLAGS,
                    *[str(p) for p in tasks],
                    "--", "python3", "-B", str(worker), str(manifest),
                ],
                cwd=arm_dir,
                env=env,
            )
            summary = read_summary_json(run_dir)
            merged_ok = False
            if case["verify_merged"] and ref_exists(repo, branch):
                tree = export_ref(repo, branch, arm_dir / "score")
                check_proc = run_cmd(["python3", "-B", "-c", case["verify_merged"]], cwd=tree)
                merged_ok = check_proc.returncode == 0
            case_row[mode] = {
                "exit_code": proc.returncode,
                "landed": summary.get("landed", 0),
                "submitted": summary.get("submitted", 0),
                "conflicts": summary.get("conflicts", 0),
                "unioned": summary.get("unioned", 0),
                "structural_merges": summary.get("structural_merges", 0),
                "merged_content_valid": merged_ok,
            }
        results_by_case.append(case_row)

    struct_cases = [r for r in results_by_case if r["expect_structural_resolve"]]
    control_case = next(r for r in results_by_case if not r["expect_structural_resolve"])

    append_resolved = sum(1 for r in struct_cases if r["append-only"]["landed"] == 2)
    struct_resolved = sum(
        1 for r in struct_cases
        if r["structural"]["landed"] == 2 and r["structural"]["merged_content_valid"]
    )
    append_landed = sum(r["append-only"]["landed"] for r in struct_cases)
    struct_landed = sum(r["structural"]["landed"] for r in struct_cases)
    struct_merge_hunks = sum(r["structural"]["structural_merges"] for r in struct_cases)
    control_false_resolutions = int(control_case["structural"]["landed"] != 1)

    checks = [
        make_check(
            "append_only_defeated_by_nonempty_base_hunks",
            append_resolved == 0 and append_landed == len(struct_cases),
            f"append-only resolved={append_resolved}/{len(struct_cases)} landed={append_landed}/{2 * len(struct_cases)}",
        ),
        make_check(
            "structural_resolves_all_3_classes_cleanly",
            struct_resolved == len(struct_cases)
            and struct_landed == 2 * len(struct_cases)
            and struct_merge_hunks >= len(struct_cases),
            f"structural resolved={struct_resolved}/{len(struct_cases)} "
            f"landed={struct_landed}/{2 * len(struct_cases)} structural_merges={struct_merge_hunks}",
        ),
        make_check(
            "semantic_rewrite_control_never_silently_merged",
            control_case["append-only"]["landed"] == 1
            and control_case["structural"]["landed"] == 1
            and control_case["structural"]["conflicts"] >= 1,
            f"control landed append-only={control_case['append-only']['landed']} "
            f"structural={control_case['structural']['landed']} "
            f"conflicts={control_case['structural']['conflicts']}",
        ),
    ]
    return {
        "id": "exp3",
        "title": "Structural 3-way merge vs AppendOnly",
        "passed": all(c["ok"] for c in checks),
        "wall_s": round(time.monotonic() - started, 3),
        "baseline": {
            "structural_cases_resolved": append_resolved,
            "structural_cases_total": len(struct_cases),
            "tasks_landed": append_landed,
            "tasks_total": 2 * len(struct_cases),
            "control_false_resolutions": int(control_case["append-only"]["landed"] != 1),
        },
        "breakthrough": {
            "structural_cases_resolved": struct_resolved,
            "structural_cases_total": len(struct_cases),
            "tasks_landed": struct_landed,
            "tasks_total": 2 * len(struct_cases),
            "structural_merges": struct_merge_hunks,
            "control_false_resolutions": control_false_resolutions,
        },
        "details": {"cases": results_by_case},
        "checks": checks,
    }


def run_exp4(swarm: Path, work: Path, repo: Path = REPO) -> dict[str, Any]:
    """Exp 4: Zero-token static structural routing vs archived LLM planner tax."""
    started = time.monotonic()
    root = work / "exp4"
    root.mkdir(parents=True, exist_ok=True)
    env = clean_env({"SWARM_HOME": str(root / "home")})
    goals = load_w1_to_w6_goals()

    goal_rows: list[dict[str, Any]] = []
    for item in goals:
        spec_file = root / f"{item['key']}.md"
        spec_file.write_text(item["goal_text"], encoding="utf-8")
        out_dir = root / f"out-{item['key']}"
        t0 = time.perf_counter()
        proc = run_cmd(
            [
                str(swarm), "goal", str(spec_file), str(repo),
                "--auto-route", "--max-tasks", "2",
                "--out-dir", str(out_dir), "--json",
                "--", "false",
            ],
            cwd=root,
            env=env,
        )
        elapsed_ms = round((time.perf_counter() - t0) * 1000.0, 2)
        parsed = parse_json_output(proc.stdout) if proc.returncode == 0 and proc.stdout.strip() else {}
        tasks = parsed.get("tasks", [])
        task_count = len(tasks)
        correct = proc.returncode == 0 and task_count == item["expected_tasks"]
        if correct and item["category"] == "separable":
            # Verify both generated tasks are independent (empty depends_on) and
            # assign disjoint files covering the intended groups.
            all_independent = all(not t.get("depends_on") for t in tasks)
            assigned = [
                sorted(f for f in item["files"] if f"- {f}" in t.get("prompt", ""))
                for t in tasks
            ]
            expected_groups = sorted(sorted(g) for g in item["groups"])
            correct = all_independent and sorted(assigned) == expected_groups
        static_coupling = (parsed.get("plan") or {}).get("static_coupling")
        goal_rows.append({
            "key": item["key"],
            "category": item["category"],
            "files": item["files"],
            "exit_code": proc.returncode,
            "task_count": task_count,
            "expected_tasks": item["expected_tasks"],
            "task_names": [t.get("name") for t in tasks],
            "correct": correct,
            "elapsed_ms": elapsed_ms,
            "model_calls": 0 if proc.returncode == 0 else -1,
            "planner_units": 0 if proc.returncode == 0 else -1,
            "decision": (static_coupling or {}).get("decision", {}).get("kind"),
            "stderr_tail": proc.stderr.strip()[-300:],
        })

    correct_count = sum(1 for r in goal_rows if r["correct"])
    zero_model_calls = all(r["exit_code"] == 0 for r in goal_rows)
    total_ms = round(sum(r["elapsed_ms"] for r in goal_rows), 2)
    median_ms = round(sorted(r["elapsed_ms"] for r in goal_rows)[len(goal_rows) // 2], 2)

    checks = [
        make_check(
            "zero_model_calls_sentinel_runner_never_invoked",
            zero_model_calls,
            f"all 6 goals exited 0 with sentinel runner `false`: {zero_model_calls}",
        ),
        make_check(
            "w1_to_w6_classification_accuracy_100pct",
            correct_count == len(goal_rows),
            f"classified={correct_count}/{len(goal_rows)} "
            f"(separable->2 parallel, coupled->1 direct)",
        ),
    ]
    return {
        "id": "exp4",
        "title": "Zero-token static structural routing vs LLM planner tax",
        "passed": all(c["ok"] for c in checks),
        "wall_s": round(time.monotonic() - started, 3),
        "baseline": {
            "archived_planner_units_min_4_goals": ARCHIVED_PLANNER_UNITS["luna_medium_4_goals"],
            "archived_planner_units_max_4_goals": ARCHIVED_PLANNER_UNITS["ablation_pilot_4_goals"],
            "archived_luna_medium_w2_split": False,
        },
        "breakthrough": {
            "accuracy": f"{correct_count}/{len(goal_rows)}",
            "correct_count": correct_count,
            "total_goals": len(goal_rows),
            "model_calls": 0 if zero_model_calls else None,
            "planner_units": 0 if zero_model_calls else None,
            "total_ms": total_ms,
            "median_ms": median_ms,
        },
        "details": {"goals": goal_rows},
        "checks": checks,
    }


def run_exp5(swarm: Path, work: Path) -> dict[str, Any]:
    """Exp 5: Differential disagreement oracle (`swarm verify --compare`)."""
    started = time.monotonic()
    root = work / "exp5"
    root.mkdir(parents=True, exist_ok=True)
    env = clean_env({"SWARM_HOME": str(root / "home")})
    fix = build_exp5_fixture(root / "repo")

    normal_args = [
        str(swarm), "verify", str(root / "repo"),
        "--compare", "bug", "fix",
        "--probe", fix["probe_cmd"],
        "--json",
    ]
    for val in fix["normal_inputs"]:
        normal_args.extend(["--input", val])
    normal_proc = run_cmd(normal_args, cwd=root, env=env)
    normal_json = parse_json_output(normal_proc.stdout) if normal_proc.stdout.strip() else {}

    boundary_args = [
        str(swarm), "verify", str(root / "repo"),
        "--compare", "bug", "fix",
        "--probe", fix["probe_cmd"],
        "--json",
    ]
    for val in fix["boundary_inputs"]:
        boundary_args.extend(["--input", val])
    boundary_proc = run_cmd(boundary_args, cwd=root, env=env)
    boundary_json = parse_json_output(boundary_proc.stdout) if boundary_proc.stdout.strip() else {}

    disagreements = boundary_json.get("disagreements", [])
    hit = disagreements[0] if len(disagreements) == 1 else {}

    checks = [
        make_check(
            "zero_disagreements_on_normal_inputs",
            normal_proc.returncode == 0
            and normal_json.get("probes_run") == len(fix["normal_inputs"])
            and normal_json.get("agreements") == len(fix["normal_inputs"])
            and normal_json.get("disagreements") == [],
            f"exit={normal_proc.returncode} agreed={normal_json.get('agreements')}/{normal_json.get('probes_run')}",
        ),
        make_check(
            "exact_int_min_crash_detection",
            boundary_proc.returncode == 1
            and boundary_json.get("probes_run") == len(fix["boundary_inputs"])
            and boundary_json.get("agreements") == len(fix["boundary_inputs"]) - 1
            and len(disagreements) == 1
            and hit.get("input") == "-9223372036854775808"
            and hit.get("ref_a_exit") == 1
            and hit.get("ref_b_exit") == 0
            and "OverflowError" in hit.get("ref_a_output", "")
            and "runFocused" in hit.get("ref_b_output", ""),
            f"exit={boundary_proc.returncode} disagreements={len(disagreements)} "
            f"input={hit.get('input')} exits=({hit.get('ref_a_exit')}, {hit.get('ref_b_exit')})",
        ),
    ]
    return {
        "id": "exp5",
        "title": "Differential disagreement oracle (swarm verify --compare)",
        "passed": all(c["ok"] for c in checks),
        "wall_s": round(time.monotonic() - started, 3),
        "baseline": {
            "normal_probes": normal_json.get("probes_run"),
            "normal_agreements": normal_json.get("agreements"),
            "normal_disagreements": len(normal_json.get("disagreements", [])),
        },
        "breakthrough": {
            "boundary_probes": boundary_json.get("probes_run"),
            "boundary_agreements": boundary_json.get("agreements"),
            "boundary_disagreements": len(disagreements),
            "flagged_input": hit.get("input"),
            "bug_exit": hit.get("ref_a_exit"),
            "fix_exit": hit.get("ref_b_exit"),
            "reason": hit.get("reason"),
        },
        "details": {"normal": normal_json, "boundary": boundary_json},
        "checks": checks,
    }


def run_exp6(swarm: Path, work: Path) -> dict[str, Any]:
    """Exp 6: Learned mutant-to-test causal sensitivity graph (`sensitivity.tsv`)."""
    started = time.monotonic()
    root = work / "exp6"
    root.mkdir(parents=True, exist_ok=True)
    env = clean_env({"SWARM_HOME": str(root / "home")})
    fix = build_exp6_fixture()

    repo = root / "repo"
    init_git_repo(repo, fix["base_files"])
    tasks, worker, manifest = write_scripted_tasks(root / "tasks", fix["tasks"])
    run_dir = root / "run"
    memory_dir = root / "memory"

    proc = run_cmd(
        [
            str(swarm), "run", str(repo), "swarm/exp6", str(run_dir),
            fix["test_cmd"],
            "--mutation-gate", "report", "--mutation-budget", "8",
            "--memory-dir", str(memory_dir),
            "--jobs", "2", *COMMON_RUN_FLAGS,
            *[str(p) for p in tasks],
            "--", "python3", "-B", str(worker), str(manifest),
        ],
        cwd=root,
        env=env,
    )
    summary = read_summary_json(run_dir)
    proof = read_proof_json(run_dir)
    edges = read_sensitivity_tsv(memory_dir)

    mem_proc = run_cmd(
        [str(swarm), "memory", str(repo), "--memory-dir", str(memory_dir)],
        cwd=root,
        env=env,
    )
    mem_out = mem_proc.stdout

    mutant_edges = [e for e in edges if e["source"] == "mutant"]
    files_with_edges = sorted({e["file"] for e in mutant_edges})
    billing_tests = sorted({e["test_id"] for e in mutant_edges if e["file"] == "billing.py"})
    shipping_tests = sorted({e["test_id"] for e in mutant_edges if e["file"] == "shipping.py"})

    checks = [
        make_check(
            "run_lands_both_tasks_and_writes_proof",
            proc.returncode == 0
            and summary.get("landed") == 2
            and proof is not None
            and proof.get("killed", 0) >= 2,
            f"exit={proc.returncode} landed={summary.get('landed')} "
            f"killed={(proof or {}).get('killed')}/{(proof or {}).get('tested')}",
        ),
        make_check(
            "sensitivity_tsv_records_exact_causal_edges",
            (memory_dir / "sensitivity.tsv").is_file()
            and "billing.py" in files_with_edges
            and "shipping.py" in files_with_edges
            and any("test_tax_" in t for t in billing_tests)
            and any("test_free_shipping_threshold" in t for t in shipping_tests),
            f"edges={len(mutant_edges)} files={files_with_edges} "
            f"billing={billing_tests} shipping={shipping_tests}",
        ),
        make_check(
            "swarm_memory_surfaces_sensitivity_graph",
            mem_proc.returncode == 0
            and "learned test sensitivity:" in mem_out
            and "billing.py" in mem_out
            and "shipping.py" in mem_out,
            f"exit={mem_proc.returncode} has_section={'learned test sensitivity:' in mem_out}",
        ),
    ]
    return {
        "id": "exp6",
        "title": "Learned mutant-to-test causal sensitivity graph (sensitivity.tsv)",
        "passed": all(c["ok"] for c in checks),
        "wall_s": round(time.monotonic() - started, 3),
        "baseline": {
            "initial_sensitivity_edges": 0,
        },
        "breakthrough": {
            "landed": summary.get("landed"),
            "mutants_killed": (proof or {}).get("killed"),
            "kill_rate_pct": (proof or {}).get("kill_rate_pct"),
            "sensitivity_edges": len(mutant_edges),
            "files_mapped": files_with_edges,
            "billing_tests": billing_tests,
            "shipping_tests": shipping_tests,
        },
        "details": {
            "sensitivity_rows": edges,
            "memory_output": mem_out,
            "mutation_proof": proof,
        },
        "checks": checks,
    }


# ---------------------------------------------------------------------------
# Markdown report renderer
# ---------------------------------------------------------------------------


def _ssi_branch_status(score: dict[str, Any], shipped_broken: bool | None = None) -> str:
    """Describe the independent full-suite result for one SSI branch.

    >>> _ssi_branch_status({"ref_exists": True, "passed": True})
    'green'
    >>> _ssi_branch_status({"ref_exists": True, "passed": False})
    'shipped broken'
    >>> _ssi_branch_status({"ref_exists": False, "passed": False})
    'branch missing'
    """
    if score.get("ref_exists") is False:
        return "branch missing"
    if score.get("ref_exists") is not True or type(score.get("passed")) is not bool:
        return "shipped broken" if shipped_broken is True else "suite result unavailable"
    return "green" if score["passed"] else "shipped broken"


def _weak_baseline_cell(baseline: dict[str, Any]) -> str:
    """Report acceptance only when the baseline check succeeds.

    >>> _weak_baseline_cell({"exit_code": 0, "landed": 1})
    'Weak code accepted (`landed=1`, 0 warnings)'
    >>> _weak_baseline_cell({"exit_code": 1, "landed": 0})
    'Baseline acceptance unconfirmed (`exit=1`, `landed=0`)'
    >>> _weak_baseline_cell({"exit_code": 1, "landed": 1})
    'Baseline acceptance unconfirmed (`exit=1`, `landed=1`)'
    >>> _weak_baseline_cell({"exit_code": 0, "landed": 0})
    'Baseline acceptance unconfirmed (`exit=0`, `landed=0`)'
    """
    exit_code = baseline.get("exit_code")
    landed = baseline.get("landed")
    if _baseline_accepts_weak(exit_code, landed):
        return f"Weak code accepted (`landed={landed}`, 0 warnings)"
    return f"Baseline acceptance unconfirmed (`exit={exit_code}`, `landed={landed}`)"


def _weak_enforcement_status(landed: int | None) -> str:
    """Describe the weak task's outcome independently of mutant survival.

    >>> _weak_enforcement_status(0)
    'Weak rejected'
    >>> _weak_enforcement_status(1)
    'Weak landed'
    >>> _weak_enforcement_status(None)
    'Weak outcome unknown'
    """
    if landed is None:
        return "Weak outcome unknown"
    return "Weak rejected" if landed == 0 else "Weak landed"


def _strong_status(checks: list[dict[str, Any]]) -> str:
    """Require both strong checks independently of the weak task's outcome.

    >>> enforce = {"name": "enforce_accepts_strong_100pct", "ok": True}
    >>> verify = {"name": "verify_passes_strong_100pct", "ok": True}
    >>> _strong_status([enforce, verify])
    'strong passed'
    >>> _strong_status([enforce, dict(verify, ok=False)])
    'strong failed'
    >>> _strong_status([dict(enforce, ok=False), verify])
    'strong failed'
    >>> _strong_status([verify])
    'strong outcome unknown'
    """
    results = {check["name"]: check["ok"] for check in checks}
    enforce = results.get("enforce_accepts_strong_100pct")
    verify = results.get("verify_passes_strong_100pct")
    if enforce is False or verify is False:
        return "strong failed"
    if enforce is True and verify is True:
        return "strong passed"
    return "strong outcome unknown"


def _summary_cells(exp: dict[str, Any]) -> tuple[str, str]:
    eid = exp["id"]
    b = exp["baseline"]
    a = exp["breakthrough"]
    if eid == "exp1":
        before = _weak_baseline_cell(b)
        landed = a["weak_enforce_landed"]
        after = (
            f"{_weak_enforcement_status(landed)} (`landed={landed}`, "
            f"{a['weak_verify_kill_rate_pct']}% kill, {a['weak_verify_survived']} survived); "
            f"{_strong_status(exp.get('checks', []))} (`{a['strong_verify_kill_rate_pct']}%` kill)"
        )
        return before, after
    if eid == "exp2":
        def status(arm: str, broken: bool | None) -> str:
            score = exp.get("details", {}).get(arm, {}).get("full_suite_on_branch", {})
            return _ssi_branch_status(score, broken)

        before = (
            f"{b.get('conflicts', 'unknown')} conflicts, `landed={b['landed']}`, "
            f"**{status('baseline', b.get('shipped_broken'))}**"
        )
        after = "; ".join(
            f"`{mode}`: {a[mode + '_hazards']} hazard, `landed={a[mode + '_landed']}`, "
            f"{status('ssi_' + mode, a.get(mode + '_shipped_broken'))}"
            for mode in ("escalate", "strict")
        )
        return before, after
    if eid == "exp3":
        before = (
            f"`append-only`: {b['structural_cases_resolved']}/{b['structural_cases_total']} "
            f"resolved (`landed={b['tasks_landed']}/{b['tasks_total']}`)"
        )
        after = (
            f"`structural`: {a['structural_cases_resolved']}/{a['structural_cases_total']} "
            f"resolved (`landed={a['tasks_landed']}/{a['tasks_total']}`), "
            f"{a['control_false_resolutions']} false resolutions"
        )
        return before, after
    if eid == "exp4":
        before = (
            f"Archived LLM planner: {b['archived_planner_units_min_4_goals']:,}-"
            f"{b['archived_planner_units_max_4_goals']:,} units (4 goals)"
        )
        after = (
            f"`{a['accuracy']}` accurate, **{a['model_calls']} model calls**, "
            f"**{a['planner_units']} units**, {a['total_ms']} ms total"
        )
        return before, after
    if eid == "exp5":
        before = (
            f"Normal inputs: {b['normal_agreements']}/{b['normal_probes']} agreed, "
            f"{b['normal_disagreements']} disagreements"
        )
        after = (
            f"Boundary probe caught `{a['flagged_input']}` "
            f"(exits `{a['bug_exit']}` vs `{a['fix_exit']}`)"
        )
        return before, after
    if eid == "exp6":
        before = f"{b['initial_sensitivity_edges']} learned causal edges"
        after = (
            f"{a['sensitivity_edges']} `file -> test` edges across "
            f"{len(a['files_mapped'])} files (`{a['kill_rate_pct']}%` kill)"
        )
        return before, after
    return "-", "-"


def render_markdown(payload: dict[str, Any]) -> str:
    """Render a concise Before-vs-After Markdown report from raw JSON results."""
    exps = payload["experiments"]
    passed = sum(1 for e in exps if e["passed"])
    lines = [
        "# Swarmspace v0.3 Breakthrough Offline Proof Benchmark",
        "",
        f"Verified **{passed}/{len(exps)}** offline breakthrough experiments "
        f"in **{payload['total_wall_s']:.2f} s** with **0 model calls**.",
        "",
        f"- **Binary**: `{payload['swarm_version']}`",
        f"- **Platform**: `{payload['platform']}`",
        f"- **Git**: `{payload['git_version']}`",
        "",
        "## Before vs After",
        "",
        "| Exp | Breakthrough | Before (Baseline) | After (v0.3) | Verdict | Wall (s) |",
        "| --- | --- | --- | --- | --- | ---: |",
    ]
    for exp in exps:
        before, after = _summary_cells(exp)
        verdict = "PASS" if exp["passed"] else "FAIL"
        lines.append(
            f"| `{exp['id']}` | {exp['title']} | {before} | {after} | **{verdict}** | {exp['wall_s']:.2f} |"
        )

    for exp in exps:
        lines += ["", f"### {exp['id'].upper()} — {exp['title']}", ""]
        for chk in exp["checks"]:
            mark = "PASS" if chk["ok"] else "FAIL"
            lines.append(f"- **[{mark}]** `{chk['name']}`: {chk['detail']}")

        if exp["id"] == "exp3":
            lines += [
                "",
                "| Sub-case | Expected | `append-only` landed | `structural` landed | `structural_merges` | Valid merged tree |",
                "| --- | --- | ---: | ---: | ---: | --- |",
            ]
            for c in exp["details"]["cases"]:
                exp_lbl = "resolve" if c["expect_structural_resolve"] else "stay conflicted"
                ao = c["append-only"]
                st = c["structural"]
                valid = "yes" if st["merged_content_valid"] else ("n/a (conflict)" if not c["expect_structural_resolve"] else "no")
                lines.append(
                    f"| `{c['id']}` | {exp_lbl} | {ao['landed']}/{ao['submitted']} | "
                    f"{st['landed']}/{st['submitted']} | {st['structural_merges']} | {valid} |"
                )

        elif exp["id"] == "exp4":
            lines += [
                "",
                "| Goal | Kind | Files | Tasks | Expected | Accurate | Wall (ms) | Model calls |",
                "| --- | --- | --- | ---: | ---: | --- | ---: | ---: |",
            ]
            for g in exp["details"]["goals"]:
                files_s = ", ".join(Path(f).name for f in g["files"])
                lines.append(
                    f"| `{g['key']}` | {g['category']} | `{files_s}` | "
                    f"{g['task_count']} | {g['expected_tasks']} | "
                    f"{'yes' if g['correct'] else 'no'} | {g['elapsed_ms']:.2f} | {g['model_calls']} |"
                )

    lines += [
        "",
        "## Scope and limits",
        "",
        "- Every experiment runs real `swarm` subcommands and real Git with zero LLM calls.",
        "- Experiments 1, 2, 3, 5, and 6 use small deterministic fixtures designed to isolate each v0.3 mechanism. They prove the mechanisms work end-to-end; they do not measure how often live coding models trigger each failure class.",
        "- Experiment 4 replays the real W1-W6 Rust goals from `bench/autonomy/goals.py` against this repository. Its 0-unit figure compares against the archived 4-goal LLM planner totals (440,268 units in `2026-12-15/luna-medium` and 747,186 units in `2026-12-15/ablation-pilot`).",
        "",
    ]
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# CLI entry point
# ---------------------------------------------------------------------------


RUNNERS = {
    "exp1": run_exp1,
    "exp2": run_exp2,
    "exp3": run_exp3,
    "exp4": run_exp4,
    "exp5": run_exp5,
    "exp6": run_exp6,
}


def run_suite(
    swarm: Path,
    selected: list[str],
    work: Path,
    repo: Path = REPO,
) -> dict[str, Any]:
    suite_start = time.monotonic()
    experiments: list[dict[str, Any]] = []
    for exp_id in selected:
        if exp_id == "exp4":
            res = run_exp4(swarm, work, repo=repo)
        else:
            res = RUNNERS[exp_id](swarm, work)
        experiments.append(res)
        status = "PASS" if res["passed"] else "FAIL"
        print(f"[{status}] {exp_id:<4}  {res['wall_s']:5.2f}s  {res['title']}", file=sys.stderr)
    total_wall = round(time.monotonic() - suite_start, 3)
    return {
        "platform": platform.platform(),
        "git_version": run_cmd(["git", "--version"]).stdout.strip(),
        "swarm_binary": str(swarm),
        "swarm_version": run_cmd([str(swarm), "--version"]).stdout.strip(),
        "total_wall_s": total_wall,
        "all_passed": all(e["passed"] for e in experiments),
        "experiments": experiments,
    }


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Run the 6 offline Swarmspace v0.3 breakthrough proof experiments."
    )
    parser.add_argument(
        "--swarm",
        type=Path,
        default=DEFAULT_SWARM,
        help=f"path to compiled swarm binary (default: {DEFAULT_SWARM})",
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=None,
        help="directory where report.md and results.json will be written",
    )
    parser.add_argument(
        "--work",
        type=Path,
        default=None,
        help="scratch directory to keep intermediate repos and runs",
    )
    parser.add_argument(
        "--keep",
        action="store_true",
        help="keep the temporary scratch directory after completion",
    )
    parser.add_argument(
        "--only",
        default="",
        help="comma-separated subset of experiments to run (exp1..exp6)",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    swarm = args.swarm.resolve()
    if not swarm.is_file():
        print(
            f"error: swarm binary not found at {swarm}; build it first or pass --swarm <path>",
            file=sys.stderr,
        )
        return 2
    if args.only.strip():
        selected = [tok.strip() for tok in args.only.split(",") if tok.strip()]
        unknown = [tok for tok in selected if tok not in RUNNERS]
        if unknown:
            print(
                f"error: unknown experiment(s) {unknown}; expected subset of {list(EXPERIMENT_IDS)}",
                file=sys.stderr,
            )
            return 2
    else:
        selected = list(EXPERIMENT_IDS)

    if args.work is not None:
        work = args.work.resolve()
        work.mkdir(parents=True, exist_ok=True)
        cleanup = False
    else:
        work = Path(tempfile.mkdtemp(prefix="swarm-breakthrough-")).resolve()
        cleanup = not args.keep

    try:
        payload = run_suite(swarm, selected, work)
        report_md = render_markdown(payload)
        if args.out is not None:
            out_dir = args.out.resolve()
            out_dir.mkdir(parents=True, exist_ok=True)
            (out_dir / "results.json").write_text(
                json.dumps(payload, indent=2) + "\n",
                encoding="utf-8",
            )
            (out_dir / "report.md").write_text(report_md, encoding="utf-8")
        print(report_md, end="")
        return 0 if payload["all_passed"] else 1
    finally:
        if cleanup:
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
