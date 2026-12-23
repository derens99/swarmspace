"""Loopback-only live view and offline export of fixed Boltons trials."""
import argparse
from functools import lru_cache
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
from pathlib import Path
import re
import stat
import sys

import provider_lab
from provider_backlog import BASE, CELLS, GROUPS, IDS, MODELS, effort, project, save

BENCH = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(BENCH))
from model_matrix.dashboard import _safe_json_for_script
from model_matrix.pricing import estimate_call_cost_usd

TEMPLATE = Path(__file__).with_suffix(".html")
PRIOR = BENCH / "results/2026-12-18/autonomous-correctness"
KEYS = [project.key(i) for i in IDS]


def worker_report(root, index, timing=None):
    flags = os.O_NOFOLLOW | os.O_DIRECTORY
    fd = os.open(root, flags)
    try:
        for name in ("run", f"agent-{index}"):
            child = os.open(name, flags, dir_fd=fd)
            os.close(fd)
            fd = child
        with os.fdopen(os.open("agent.log", os.O_NOFOLLOW | os.O_NONBLOCK | os.O_RDONLY,
                               dir_fd=fd), "rb") as stream:
            info = os.fstat(stream.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                return None
            raw = stream.read(1048577)
    finally:
        os.close(fd)
    if len(raw) > 1048576:
        return None
    if any(line.startswith(b"AGY_ERROR: ") and b'"reason":"print_timeout"' in line
           for line in raw.splitlines()):
        return "timeout"
    for line in reversed(raw.splitlines()):
        if line.startswith(b"SWARM_BENCH_USAGE "):
            data = json.loads(line.partition(b" ")[2])
        elif line.startswith(b'{"conversation_id"'):
            turn = json.loads(line)
            denied = turn.get("denied_actions") or []
            if timing and any(isinstance(a, dict) and a.get("action") == "command" for a in denied):
                timing["command_denied"] = True
            data = turn.get("usage")
        else:
            continue
        keys = ("input_tokens", "output_tokens", "cached_input_tokens", "cache_read_tokens",
                "reasoning_output_tokens", "thinking_tokens")
        if isinstance(data, dict) and all(k in data for k in keys[:2]):
            counts = {k: data[k] for k in keys if k in data}
            if all(type(n) is int and 0 <= n < 10**10 for n in counts.values()):
                return counts
    return None


@lru_cache(maxsize=512)
def failures(path):
    # Only expose test identifiers, never a candidate traceback, code or path.
    with path.open("rb") as stream:
        buf = stream.read(1048576).decode("utf8", "replace")
    return sorted(set(re.findall(r"^FAILED (?:[^\n ]*/)?(test_\w+\.py(?:::\w+)+)", buf, re.M)))


def _worker_outcome(value):
    return value if re.fullmatch("[a-z_]+", value) else "unknown"


def worker_times(path):
    results = path / "run/results.tsv"
    times = [None] * 5
    if results.is_file():
        with results.open("rb") as stream:
            for line in stream.read(65536).decode("utf8", "replace").splitlines():
                parts = line.split("\t")
                if len(parts) == 10 and re.fullmatch(r"agent-[1-5]", parts[0]):
                    seconds, gate = float(parts[3]), float(parts[6])
                    if not (0 <= seconds <= 86400 and 0 <= gate <= 86400):
                        raise ValueError("invalid worker timing")
                    times[int(parts[0][-1]) - 1] = dict(
                        outcome=_worker_outcome(parts[1]), seconds=seconds, gate=gate)
                elif (len(parts) >= 3 and parts[0] == "# task_final"
                      and re.fullmatch(r"agent-[1-5]", parts[1])):
                    timing = times[int(parts[1][-1]) - 1]
                    if timing is None:
                        continue
                    if len(parts) >= 5 and "still running after 360 seconds" in parts[4]:
                        timing.update(outcome="timed_out", seconds=360)
                    else:
                        timing["outcome"] = _worker_outcome(parts[2])
    return times


def activity(path):
    r"""Final verification overrides a landing event while preserving measured times.

    >>> from tempfile import TemporaryDirectory
    >>> with TemporaryDirectory() as directory:
    ...     root = Path(directory)
    ...     run = root / "run"
    ...     run.mkdir()
    ...     _ = (run / "events.jsonl").write_text('{"event":"block_landed","agent":"agent-2"}\n')
    ...     results = run / "results.tsv"
    ...     _ = results.write_text("agent-2\taccepted\t0\t17\t0\t0\t4\tabc\t-\t0\n")
    ...     activity(root)["workers"][1]
    ...     with results.open("a") as stream:
    ...         _ = stream.write("# task_final\tagent-2\tunverified\tabc\tverification stopped\n")
    ...     view = activity(root)
    ...     view["workers"][1], view["timings"][1]
    'Landed'
    ('Failed', {'outcome': 'unverified', 'seconds': 17.0, 'gate': 4.0})
    """
    # Project coordinator events onto fixed labels. No worker text enters the page.
    phases = ["Starting"] * 5
    start = None
    events = path / "run/events.jsonl"
    if events.is_file():
        with events.open("rb") as stream:
            for line in stream.read(524288).splitlines():
                try:
                    event = json.loads(line)
                except ValueError:  # The last event may still be in flight.
                    continue
                if not isinstance(event, dict):
                    continue
                if event.get("kind") == "start":
                    start = event["data"]["epoch"]
                m = re.fullmatch(r"agent-([1-5])", event.get("agent", ""))
                if not m:
                    continue
                idx = int(m[1]) - 1
                if event["event"] == "worker_phase":
                    phases[idx] = {"runner": "Editing", "queued": "Checking"}.get(event["phase"], "Starting")
                elif event["event"] == "block_landed":
                    phases[idx] = "Landed"
    timings = worker_times(path)
    for i, timing in enumerate(timings):
        if timing and timing["outcome"] == "timed_out":
            phases[i] = "Timed out"
        elif timing and timing["outcome"] not in ("accepted", "landed"):
            phases[i] = "Failed"
    return dict(start=start, workers=phases, timings=timings)


def _token_totals(usage):
    """Treat missing cached input as zero, as in provider_lab.measure.

    >>> report = dict(input_tokens=100, output_tokens=2)
    >>> _token_totals([dict(report, cached_input_tokens=70), report])["cached_input_tokens"]
    70
    """
    keys = set.intersection(*(set(u) for u in usage))
    if any("cached_input_tokens" in u for u in usage):
        keys.add("cached_input_tokens")
    return {k: sum(u.get(k, 0) for u in usage) for k in sorted(keys)}


def row(path, cell, rep, previous=False):
    item = dict(cell=cell, model=MODELS[cell], effort=effort(cell), rep=rep,
                state="Running" if path.is_dir() else "Queued")
    if not previous and path.is_dir():
        item.update(activity(path))
        if item["start"] is not None and type(item["start"]) is not int:
            raise ValueError("invalid event time")
    graded = path if previous else path / "results.json"
    frozen = path / "frozen.json"
    if not graded.is_file() and not frozen.is_file():
        return item
    data = json.loads((graded if graded.is_file() else frozen).read_text())
    if (data["model"], data["effort"], data["base"]) != (item["model"], item["effort"], BASE):
        raise ValueError("unexpected model, effort or base")
    item.update(state="Awaiting grade", seconds=data["seconds"], landed=data["landed"],
                status=data["status"], tip=data["tip"])
    if not previous:
        item["workers"] = [w if w in ("Timed out", "Landed") else "Failed" for w in item["workers"]]
        if (path / "submission").is_dir():
            item["state"] = "Grading"
            item["probes"] = sum((path / f"grade-{k}.log").is_file()
                                 for k in ["gate", *KEYS, *("private-" + k for k in KEYS)])
    if (not re.fullmatch("[a-f0-9]{40}", item["tip"])
            or type(item["seconds"]) not in (float, int) or not math.isfinite(item["seconds"])
            or item["seconds"] < 0 or type(item["landed"]) is not int
            or not 0 <= item["landed"] <= 5 or type(item["status"]) is not int):
        raise ValueError("invalid run record")
    if "checks" in data:
        scores = data["checks"]
        if any(type(scores[k]) is not bool for k in ["gate", *KEYS, *("private-" + k for k in KEYS)]):
            raise ValueError("incomplete grades")
        correct = [k for k in KEYS if scores["gate"] and scores[k] and scores["private-" + k]]
        if correct != data["complete"]:
            raise ValueError("inconsistent scores")
        item["failures"] = {}
        for key in ["gate", *("private-" + k for k in KEYS)]:
            log = path / f"grade-{key}.log"
            if not previous and not scores[key] and log.is_file():
                item["failures"][key] = failures(log)
        item.update(state="Scored", correct=correct, gate=scores["gate"], probes=41,
                    public=[k for k in KEYS if scores[k]],
                    private=[k for k in KEYS if scores["private-" + k]])
    usage = []
    if not previous:
        for index in range(1, 6):
            try:
                counts = worker_report(path, index, item['timings'][index - 1])
            except (OSError, ValueError, RecursionError):
                continue
            if counts == "timeout":
                item["workers"][index - 1] = "Timed out"
                if item["timings"][index - 1]:
                    item["timings"][index - 1]["outcome"] = "timed_out"
            elif counts:
                usage.append(counts)
                if item["timings"][index - 1]:
                    item["timings"][index - 1]["tokens"] = counts
    item["coverage"] = len(usage)
    if len(usage) == 5:
        item["tokens"] = _token_totals(usage)
        if item["model"].startswith("gpt-"):
            item["estimate"] = estimate_call_cost_usd(item["tokens"], default_model=item["model"])
    return item


def _replay_correct(result):
    """Credit saved completions only when all three checks passed.

    >>> key = KEYS[0]
    >>> checks = {"gate": False, key: True, "private-" + key: True}
    >>> result = {"checks": checks, "complete": [key]}
    >>> _replay_correct(result)
    []
    >>> checks["gate"] = True
    >>> _replay_correct(result) == [key]
    True
    >>> checks["private-" + key] = False
    >>> _replay_correct(result)
    []
    """
    checks = result["checks"]
    if checks.get("gate") is not True:
        return []
    return [k for k in KEYS if k in result["complete"] and checks.get(k) is True
            and checks.get("private-" + k) is True]


def replay_rows(root):
    for cell in ("luna-medium", "helium"):
        for mode in ("suite", "scoped"):
            path = root / f"replay-1-{cell}-{mode}"
            if not path.is_dir():
                continue
            item = dict(cell=cell, mode=mode, state="Running", tasks=5 if mode == "suite" else 14)
            for file in ("results.json", "frozen.json"):
                if not (path / file).is_file():
                    continue
                result = json.loads((path / file).read_text())
                item.update(seconds=float(result["seconds"]), landed=int(result["landed"]), state="Grading")
                if "checks" in result:
                    item.update(state="Scored", correct=_replay_correct(result),
                                gate=result["checks"].get("gate") is True)
                break
            yield item


def snapshot(root):
    rows = []
    for rep in (1, 2):
        for cell in CELLS:
            try:
                rows.append(row(root / f"{rep}-{cell}", cell, rep))
            except (OSError, ValueError, KeyError, TypeError):
                rows.append(dict(cell=cell, model=MODELS[cell], effort=effort(cell),
                                 rep=rep, state="Invalid record"))
    pilot = None
    if (root / "faker-run/results.json").is_file():
        record = json.loads((root / "faker-run/results.json").read_text())
        pilot = dict(correct=len(record["complete"]), seconds=float(record["seconds"]),
                     gate=record["checks"]["gate"] is True,
                     checks={key: value is True for key, value in record["checks"].items()
                             if re.fullmatch("(private-)?F[0-9]{2}", key)})
    return dict(base=BASE, pilot=pilot, version=22, lab=provider_lab.history(root), replays=list(replay_rows(root)),
                groups=[[project.key(i) for i in group] for group in GROUPS[5]],
                issues={project.key(i): project.PUBLIC[i][0] for i in IDS}, rows=rows,
                previous=[row(PRIOR / (cell + ".json"), cell, 0, True) for cell in ("helium", "astra")])


def render(data, live=False):
    return TEMPLATE.read_text().replace("__SWARM_LIVE__", json.dumps(live)).replace(
        "__SWARM_DATA__", _safe_json_for_script(data))


def serve(root, port, resources=None):
    hosts = (f"127.0.0.1:{port}", f"localhost:{port}")

    def current():
        return dict(snapshot(root), canLaunch=bool(resources))

    class Handler(BaseHTTPRequestHandler):
        def log_request(self, *args):
            # Polling a local dashboard should not fill a terminal or log.
            pass

        def do_POST(self):
            host = self.headers.get("Host")
            if not resources or self.path != "/lab":
                return self.send_error(404)
            if (host not in hosts or self.headers.get("Origin") != "http://" + host
                    or self.headers.get("Content-Type") != "application/json"
                    or self.headers.get("X-Swarm-Lab") != "launch"):
                return self.send_error(403)
            try:
                size = int(self.headers.get("Content-Length", "0"))
                if not 0 < size <= 512:
                    raise ValueError("invalid request size")
                config = json.loads(self.rfile.read(size))
                provider_lab.launch(root, resources, config)
            except ValueError:
                return self.send_error(400)
            except BlockingIOError:
                return self.send_error(409)
            self.send_response(202)
            self.end_headers()

        def do_GET(self):
            if self.headers.get("Host") not in hosts:
                return self.send_error(403)
            if self.path == "/":
                body, mime = render(current(), True), "text/html"
            elif self.path == "/results.json":
                body, mime = json.dumps(current()), "application/json"
            else:
                return self.send_error(404)
            payload = body.encode()
            self.send_response(200)
            self.send_header("Content-Type", mime + "; charset=utf-8")
            self.send_header("Content-Length", str(len(payload)))
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Content-Security-Policy", "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'")
            self.end_headers()
            self.wfile.write(payload)
    with ThreadingHTTPServer(("127.0.0.1", port), Handler) as server:
        server.serve_forever()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--export", type=Path)
    parser.add_argument("--port", type=int, default=8765)
    parser.add_argument("--lab", nargs=3, type=Path, metavar=("SOURCE", "SWARM", "CONTROLS"),
                        help="enable local Luna launches using these fixed paths")
    args = parser.parse_args()
    if args.export:
        args.export.mkdir(parents=True, exist_ok=True)
        data = snapshot(args.root)
        save(args.export / "results.json", data)
        (args.export / "dashboard.html").write_text(render(data))
    else:
        resources = None
        if args.lab:
            resources = tuple(path.resolve() for path in args.lab)
            provider_lab.preflight(*resources)
            args.root.mkdir(mode=0o700, parents=True, exist_ok=True)
            os.environ["UV_NO_CACHE"] = "1"
        serve(args.root.resolve(), args.port, resources)
