"""Recompute the five-effort Luna pilot from the local archive, without model calls."""

import argparse
import json
import math
from pathlib import Path

from report import correct, usage_cost
from trials import ARMS, checked_usage

LEVELS = ("low", "medium", "high", "xhigh", "max")
ISSUES = {"pydash": ["chunk", "compact"], "underscore": ["range", "groupby"]}


def validate(archive):
    plan, trials = archive["plan"], archive["trials"]
    expected = {(level, name, arm) for level in LEVELS for name in ISSUES for arm in ARMS}
    keys = [[t["effort"], t["project"], t["arm"]] for t in trials]
    if (plan["model"] != "gpt-6-luna" or plan["issues"] != ISSUES or plan["attempts"] != 1
            or tuple(plan["levels"]) != LEVELS
            or keys != plan["plan"] or len(keys) != len(expected) or set(map(tuple, keys)) != expected):
        raise ValueError("expected all 30 scheduled Luna trials exactly once")
    blocked = archive["early_exit"]
    launches = sum(t["reserved"] for t in trials) + blocked["launches"]
    if (blocked["launches"] != 1 or blocked["usage"] is not None
            or not launches <= archive["launch_limit"] <= plan["limit"] <= 50):
        raise ValueError("inconsistent launch budget or blocked start")
    rates = plan["credits_per_million"]
    if len(rates) != 3 or any(not math.isfinite(r) or r < 0 for r in rates):
        raise ValueError("invalid frozen credit rates")
    for t in trials:
        name = t["project"]
        fixture = archive["qualification"][name]
        if (t["mode"] != "live" or t["base"] != fixture["base"]
                or fixture["fingerprint"] != plan["qualification"][name]):
            raise ValueError(f"trial does not match the qualified fixture for {name}")
        count = 2 if t["arm"] == "script" else 1
        if t["reserved"] != count or len(t["calls"]) != count:
            raise ValueError(f"unexpected session count for {name}")
        for call in t["calls"]:
            if call["attempt"] != 1 or checked_usage(call["usage"]) is None:
                raise ValueError(f"retry or missing usage for {name}")
        times = [t[k] for k in ("setup_s", "run_s", "grading_s", "total_s")]
        if (any(not math.isfinite(s) or s < 0 for s in times) or not t["total_s"]
                or not math.isclose(sum(times[:3]), times[3], abs_tol=0.01)):
            raise ValueError(f"invalid timing for {name}")
        if type(t["scope"]) is not bool or (t["scope"] and type(t["score"]["controls"]) is not bool):
            raise ValueError(f"invalid scope or suite result for {name}")
        if t["scope"]:
            for key in ("public", "hidden", "independent"):
                values = t["score"][key]
                if set(values) != set(ISSUES[name]) or any(type(v) is not bool for v in values.values()):
                    raise ValueError(f"invalid {key} checks for {name}")


def render(archive):
    validate(archive)
    rates = archive["plan"]["credits_per_million"]
    trials = archive["trials"]

    def row(label, subset):
        calls = [c for t in subset for c in t["calls"]]
        seconds = sum(t["total_s"] for t in subset)
        verified = sum(map(correct, subset))
        _, credits = usage_cost(calls, rates)
        per_fix = f"{credits/verified:.4f}" if verified else "—"
        return (f"| {label} | {verified}/{2*len(subset)} | {len(calls)} | {seconds:.2f} | "
                f"{60*verified/seconds:.2f} | {credits:.4f} | {per_fix} |")

    def table(heading, groups):
        return [f"| {heading} | Verified | Sessions | Seconds | Fixes/min | Est. credits | Credits/fix |",
                "|---|---:|---:|---:|---:|---:|---:|", *groups]

    matches = sum(t["tree"] == archive["qualification"][t["project"]]["reference"] for t in trials)
    lines = [f"{matches}/{len(trials)} final Git trees exactly matched the qualified references.", ""]
    lines += table("Effort", [row(level, [t for t in trials if t["effort"] == level])
                              for level in LEVELS] + [row("All", trials)])
    lines += [""] + table("Workflow", [row(arm, [t for t in trials if t["arm"] == arm]) for arm in ARMS])
    for name, title in (("pydash", "PyDash"), ("underscore", "Underscore")):
        lines += ["", f"### {title}", ""]
        lines += table("Effort / workflow", [
            row(f"{level} / {arm}", [t]) for level in LEVELS for arm in ARMS for t in trials
            if (t["project"], t["effort"], t["arm"]) == (name, level, arm)
        ])
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    print(render(json.loads(parser.parse_args().archive.read_text())))
