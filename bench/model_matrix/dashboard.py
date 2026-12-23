"""Self-contained interactive HTML dashboard for model_matrix V&V runs.

Writes a single zero-CDN HTML file (`dashboard.html`) viewable via `file://`
with an interactive Pareto plot, sortable scorecard, per-goal heatmap with
click-to-inspect trial details, oracle-gap table, failure taxonomy bars,
and mutation/probe diagnostics.
"""

from __future__ import annotations

import html
import json
from pathlib import Path


def _safe_json_for_script(obj: object) -> str:
    raw = json.dumps(obj, separators=(",", ":"))
    return raw.replace("</", "<\\/").replace("\u2028", "\\u2028").replace("\u2029", "\\u2029")


def _slim_rows_for_dashboard(rows: list[dict]) -> list[dict]:
    slim: list[dict] = []
    for r in rows:
        slim.append(
            {
                "suite": r.get("suite"),
                "cell_id": r.get("cell_id"),
                "family": r.get("family"),
                "effort": r.get("effort"),
                "is_auto": bool(r.get("is_auto")),
                "pair": r.get("pair") or r.get("goal") or r.get("suite"),
                "rep": r.get("rep"),
                "arm": r.get("arm"),
                "difficulty": r.get("difficulty"),
                "mutation_mode": r.get("mutation_mode"),
                "passed": bool(r.get("passed")),
                "raw_correct": bool(r.get("raw_correct")),
                "claimed": bool(r.get("claimed")),
                "false_claim": bool(r.get("false_claim")),
                "failure_class": r.get("failure_class"),
                "first_pass": r.get("first_pass"),
                "seconds": r.get("seconds"),
                "units": r.get("units"),
                "cost_usd": r.get("cost_usd"),
                "calls": r.get("calls"),
                "checks": r.get("checks"),
                "scope": r.get("scope"),
                "actions": r.get("actions"),
                "diff_stats": r.get("diff_stats"),
                "mutation": r.get("mutation"),
                "usage": [
                    {
                        "role": u.get("role"),
                        "model": u.get("model"),
                        "effort": u.get("effort"),
                        "selection_reason": u.get("selection_reason"),
                        "units": u.get("units"),
                    }
                    for u in (r.get("usage") or [])
                    if isinstance(u, dict)
                ],
                "routing_trace": r.get("routing_trace"),
                "correct_count": r.get("correct_count"),
                "correct_total": r.get("correct_total"),
            }
        )
    return slim


def render_dashboard_html(
    summary: dict,
    rows: list[dict],
    *,
    title: str | None = None,
) -> str:
    """Render a self-contained interactive HTML dashboard."""
    suite = str(summary.get("suite") or "model_matrix")
    page_title = html.escape(title or f"Swarmspace Model × Effort V&V Dashboard ({suite})")
    payload = _safe_json_for_script(
        {
            "summary": summary,
            "rows": _slim_rows_for_dashboard(rows),
        }
    )

    return f"""<!DOCTYPE html>
<html lang="en" data-theme="dark">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{page_title}</title>
<style>
  :root {{
    --bg: #0b0f17;
    --panel: #131926;
    --panel-alt: #192233;
    --border: #253249;
    --text: #e6edf7;
    --muted: #93a4bd;
    --accent: #60a5fa;
    --good: #22c55e;
    --warn: #f59e0b;
    --bad: #ef4444;
    --purple: #a78bfa;
    --cyan: #22d3ee;
    --shadow: 0 8px 28px rgba(0,0,0,0.35);
    --mono: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
    --sans: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
  }}
  [data-theme="light"] {{
    --bg: #f4f6fb;
    --panel: #ffffff;
    --panel-alt: #f8fafc;
    --border: #dbe3ee;
    --text: #0f172a;
    --muted: #475569;
    --accent: #2563eb;
    --good: #16a34a;
    --warn: #d97706;
    --bad: #dc2626;
    --purple: #7c3aed;
    --cyan: #0891b2;
    --shadow: 0 4px 16px rgba(15,23,42,0.08);
  }}
  * {{ box-sizing: border-box; }}
  body {{
    margin: 0;
    font-family: var(--sans);
    background: var(--bg);
    color: var(--text);
    line-height: 1.45;
  }}
  header {{
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 18px 28px;
    border-bottom: 1px solid var(--border);
    background: var(--panel);
    position: sticky;
    top: 0;
    z-index: 20;
  }}
  header h1 {{
    margin: 0;
    font-size: 18px;
    font-weight: 700;
    letter-spacing: -0.01em;
  }}
  .meta-line {{
    font-size: 12px;
    color: var(--muted);
    font-family: var(--mono);
  }}
  .btn {{
    background: var(--panel-alt);
    color: var(--text);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 6px 12px;
    font-size: 12px;
    cursor: pointer;
    font-weight: 600;
  }}
  .btn:hover {{ border-color: var(--accent); }}
  .btn.active {{
    background: var(--accent);
    color: #fff;
    border-color: var(--accent);
  }}
  main {{
    max-width: 1380px;
    margin: 0 auto;
    padding: 22px 24px 64px;
    display: flex;
    flex-direction: column;
    gap: 20px;
  }}
  .kpis {{
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(190px, 1fr));
    gap: 12px;
  }}
  .kpi {{
    background: var(--panel);
    border: 1px solid var(--border);
    border-radius: 12px;
    padding: 14px 16px;
    box-shadow: var(--shadow);
  }}
  .kpi .label {{
    font-size: 11px;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--muted);
  }}
  .kpi .val {{
    font-size: 22px;
    font-weight: 700;
    margin-top: 4px;
  }}
  .kpi .sub {{
    font-size: 12px;
    color: var(--muted);
    margin-top: 2px;
  }}
  .card {{
    background: var(--panel);
    border: 1px solid var(--border);
    border-radius: 12px;
    padding: 18px 20px;
    box-shadow: var(--shadow);
  }}
  .card-head {{
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    margin-bottom: 12px;
  }}
  .card h2 {{
    margin: 0;
    font-size: 15px;
    font-weight: 700;
  }}
  .grid-2 {{
    display: grid;
    grid-template-columns: 1.25fr 1fr;
    gap: 18px;
  }}
  @media (max-width: 980px) {{
    .grid-2 {{ grid-template-columns: 1fr; }}
  }}
  table {{
    width: 100%;
    border-collapse: collapse;
    font-size: 12.5px;
  }}
  th, td {{
    padding: 8px 10px;
    border-bottom: 1px solid var(--border);
    text-align: left;
    white-space: nowrap;
  }}
  th {{
    color: var(--muted);
    font-weight: 600;
    font-size: 11px;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    user-select: none;
  }}
  th.sortable {{ cursor: pointer; }}
  th.sortable:hover {{ color: var(--accent); }}
  tr:hover td {{ background: var(--panel-alt); }}
  .scroll-x {{ overflow-x: auto; }}
  .badge {{
    display: inline-block;
    padding: 2px 7px;
    border-radius: 999px;
    font-size: 11px;
    font-weight: 700;
    font-family: var(--mono);
  }}
  .b-pass {{ background: rgba(34,197,94,0.16); color: var(--good); }}
  .b-false {{ background: rgba(239,68,68,0.22); color: #f87171; border: 1px solid rgba(239,68,68,0.45); }}
  .b-warn {{ background: rgba(245,158,11,0.18); color: var(--warn); }}
  .b-bad {{ background: rgba(239,68,68,0.16); color: var(--bad); }}
  .b-pareto {{ background: rgba(96,165,250,0.2); color: var(--accent); }}
  .tile {{
    cursor: pointer;
    border-radius: 8px;
    padding: 6px 8px;
    border: 1px solid var(--border);
    display: inline-flex;
    flex-direction: column;
    gap: 2px;
    min-width: 112px;
    background: var(--panel-alt);
    transition: border-color 0.12s ease;
  }}
  .tile:hover {{ border-color: var(--accent); }}
  .tile.selected {{ border-color: var(--accent); box-shadow: 0 0 0 1px var(--accent); }}
  .tile-sub {{ font-size: 11px; color: var(--muted); font-family: var(--mono); }}
  .inspector {{
    margin-top: 12px;
    background: var(--panel-alt);
    border: 1px solid var(--border);
    border-radius: 10px;
    padding: 14px;
    font-size: 12.5px;
  }}
  .inspector pre {{
    margin: 6px 0 0;
    padding: 8px 10px;
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: 6px;
    overflow-x: auto;
    font-family: var(--mono);
    font-size: 11.5px;
  }}
  .legend {{
    display: flex;
    flex-wrap: wrap;
    gap: 12px;
    font-size: 12px;
    color: var(--muted);
    margin-top: 8px;
  }}
  .dot {{
    display: inline-block;
    width: 10px;
    height: 10px;
    border-radius: 50%;
    margin-right: 5px;
  }}
  .tax-bar {{
    display: flex;
    height: 12px;
    width: 180px;
    border-radius: 6px;
    overflow: hidden;
    background: var(--panel-alt);
    border: 1px solid var(--border);
  }}
  .tooltip {{
    position: fixed;
    pointer-events: none;
    background: var(--panel);
    border: 1px solid var(--accent);
    border-radius: 8px;
    padding: 8px 10px;
    font-size: 12px;
    box-shadow: var(--shadow);
    z-index: 50;
    display: none;
    max-width: 280px;
  }}
  .mono {{ font-family: var(--mono); }}
</style>
</head>
<body>
<header>
  <div>
    <h1>{page_title}</h1>
    <div class="meta-line" id="provenance-line"></div>
  </div>
  <div style="display:flex; gap:8px; align-items:center;">
    <button class="btn" id="theme-btn" type="button">Toggle Light/Dark</button>
  </div>
</header>
<main>
  <section class="kpis" id="kpi-strip"></section>

  <section class="grid-2">
    <div class="card">
      <div class="card-head">
        <h2>Pareto Frontier: Solve Rate vs Cost / Speed</h2>
        <div style="display:flex; gap:6px;">
          <button class="btn active" data-axis="cost" type="button">Est. Cost ($)</button>
          <button class="btn" data-axis="units" type="button">Weighted Units</button>
          <button class="btn" data-axis="seconds" type="button">Median Wall (s)</button>
        </div>
      </div>
      <div id="pareto-wrap"></div>
      <div class="legend" id="pareto-legend"></div>
    </div>

    <div class="card">
      <div class="card-head">
        <h2>Failure Taxonomy &amp; Recovery</h2>
      </div>
      <div class="scroll-x" id="taxonomy-wrap"></div>
    </div>
  </section>

  <section class="card">
    <div class="card-head">
      <h2>V&amp;V Model × Effort Scorecard</h2>
      <span class="meta-line">Click any column header to sort</span>
    </div>
    <div class="scroll-x" id="scorecard-wrap"></div>
  </section>

  <section class="card">
    <div class="card-head">
      <h2>Per-Goal × Cell Matrix (Click Tile for Trial Evidence)</h2>
    </div>
    <div class="scroll-x" id="heatmap-wrap"></div>
    <div class="inspector" id="trial-inspector">Click a tile above to inspect checks, mutation survivors, diff stats, and routing trace.</div>
  </section>

  <section class="grid-2">
    <div class="card">
      <div class="card-head"><h2>Oracle-Gap &amp; Routing Regret</h2></div>
      <div class="scroll-x" id="oracle-wrap"></div>
    </div>
    <div class="card">
      <div class="card-head"><h2>Within-Family Effort Ladder &amp; Auto Trace</h2></div>
      <div class="scroll-x" id="ladder-wrap"></div>
      <div class="scroll-x" id="auto-wrap" style="margin-top:14px;"></div>
    </div>
  </section>

  <section class="grid-2">
    <div class="card">
      <div class="card-head"><h2>Cross-Model Differential Probing</h2></div>
      <div class="scroll-x" id="probe-wrap"></div>
    </div>
    <div class="card">
      <div class="card-head"><h2>Mutation Proof Survivors</h2></div>
      <div class="scroll-x" id="mut-wrap"></div>
    </div>
  </section>
</main>
<div class="tooltip" id="tooltip"></div>

<script id="bench-data" type="application/json">{payload}</script>
<script>
(() => {{
  const DATA = JSON.parse(document.getElementById("bench-data").textContent);
  const S = DATA.summary || {{}};
  const ROWS = DATA.rows || [];
  const CELLS = S.cells || [];

  const FAMILY_COLORS = {{
    "gpt-6-luna": "#60a5fa",
    "gpt-6.2-sol": "#f59e0b",
    "gpt-6.1-tera": "#22d3ee",
    "gpt-6.1-terra": "#22d3ee",
    "auto": "#a78bfa",
    "haiku": "#34d399",
    "sonnet": "#fb7185",
    "opus": "#f472b6"
  }};
  const FAIL_COLORS = {{
    "passed": "#22c55e",
    "false_claim": "#ef4444",
    "missed_hidden_edge": "#f59e0b",
    "example_failed": "#fb923c",
    "gate_regression": "#f43f5e",
    "scope_drift": "#a78bfa",
    "timeout_or_budget": "#38bdf8",
    "unmetered_or_crash": "#64748b"
  }};

  function esc(v) {{
    return String(v ?? "").replace(/[&<>\"']/g, c => ({{
      "&": "&amp;", "<": "&lt;", ">": "&gt;", "\"": "&quot;", "'": "&#39;"
    }}[c]));
  }}

  function familyColor(fam) {{
    return FAMILY_COLORS[fam] || "#94a3b8";
  }}

  const prov = S.provenance || {{}};
  document.getElementById("provenance-line").textContent =
    `suite=${{prov.suite || S.suite || "?"}} | mode=${{prov.mode || "?"}} | seed=${{prov.seed ?? "?"}} | reps=${{prov.reps ?? "?"}} | rows=${{prov.total_rows ?? ROWS.length}} | swarm=${{String(prov.swarm_sha256 || "unknown").slice(0,12)}}`;

  document.getElementById("theme-btn").addEventListener("click", () => {{
    const cur = document.documentElement.getAttribute("data-theme");
    document.documentElement.setAttribute("data-theme", cur === "dark" ? "light" : "dark");
  }});

  // KPI strip
  (function renderKpis() {{
    const bestSolve = CELLS.length ? Math.max(...CELLS.map(c => c.solve_rate || 0)) : 0;
    const paretoNames = (S.pareto_frontier || []).join(", ") || "none";
    const totalFalse = CELLS.reduce((acc, c) => acc + (c.false_claims || 0), 0);
    const totalCost = CELLS.every(c => c.total_cost_usd != null)
      ? CELLS.reduce((acc, c) => acc + (c.total_cost_usd || 0), 0)
      : null;
    const og = S.oracle_gap || {{}};
    const autoOg = (og.cells || []).find(c => c.is_auto);
    const kpis = [
      {{ label: "Best Solve Rate", val: `${{(bestSolve * 100).toFixed(0)}}%`, sub: `${{CELLS.length}} cell(s)` }},
      {{ label: "Pareto Leader(s)", val: (S.pareto_frontier || []).length, sub: paretoNames }},
      {{ label: "False Claims", val: totalFalse, sub: totalFalse === 0 ? "Zero unverified claims" : "Passed gate, failed hidden" }},
      {{ label: "Est. Total Spend", val: totalCost != null ? `$${{totalCost.toFixed(4)}}` : "n/a", sub: `Oracle: ${{og.oracle_solvable ?? 0}} solvable` }},
      {{ label: "Auto Retention", val: autoOg && autoOg.oracle_retention_pct != null ? `${{autoOg.oracle_retention_pct}}%` : "n/a", sub: autoOg && autoOg.savings_vs_best_pct != null ? `Savings vs best: ${{autoOg.savings_vs_best_pct}}%` : "No auto cell" }}
    ];
    document.getElementById("kpi-strip").innerHTML = kpis.map(k =>
      `<div class="kpi"><div class="label">${{esc(k.label)}}</div><div class="val">${{esc(k.val)}}</div><div class="sub">${{esc(k.sub)}}</div></div>`
    ).join("");
  }})();

  // Interactive SVG Pareto plot
  let activeAxis = "cost";
  const tip = document.getElementById("tooltip");
  function renderPareto(axis) {{
    activeAxis = axis;
    const w = 640, h = 300, padL = 56, padR = 26, padT = 20, padB = 42;
    const getX = c => axis === "cost" ? c.median_cost_usd : axis === "units" ? c.median_units : c.median_seconds;
    const valid = CELLS.filter(c => getX(c) != null && c.solve_rate != null);
    if (!valid.length) {{
      document.getElementById("pareto-wrap").innerHTML = `<div class="meta-line">No metered data for selected axis (${{esc(axis)}}).</div>`;
      return;
    }}
    const xs = valid.map(getX);
    const minX = Math.min(...xs), maxX = Math.max(...xs);
    const spanX = maxX > minX ? maxX - minX : (maxX || 1);
    const x0 = Math.max(0, minX - spanX * 0.12);
    const x1 = maxX + spanX * 0.12;
    const mapX = v => padL + ((v - x0) / (x1 - x0 || 1)) * (w - padL - padR);
    const mapY = r => h - padB - (r * (h - padT - padB));

    const gridY = [0, 0.25, 0.5, 0.75, 1.0].map(r => {{
      const y = mapY(r);
      return `<line x1="${{padL}}" y1="${{y}}" x2="${{w-padR}}" y2="${{y}}" stroke="var(--border)" stroke-dasharray="3,3"/>` +
             `<text x="${{padL-8}}" y="${{y+4}}" text-anchor="end" font-size="10" fill="var(--muted)">${{Math.round(r*100)}}%</text>`;
    }}).join("");

    const frontierPts = valid.filter(c => c.pareto).sort((a, b) => getX(a) - getX(b));
    const poly = frontierPts.length >= 2
      ? `<polyline fill="none" stroke="var(--accent)" stroke-width="2" stroke-dasharray="5,4" points="${{frontierPts.map(c => `${{mapX(getX(c)).toFixed(1)}},${{mapY(c.solve_rate).toFixed(1)}}`).join(" ")}}"/>`
      : "";

    const dots = valid.map((c, idx) => {{
      const cx = mapX(getX(c)).toFixed(1);
      const cy = mapY(c.solve_rate).toFixed(1);
      const col = familyColor(c.family);
      const ring = c.pareto ? `<circle cx="${{cx}}" cy="${{cy}}" r="9" fill="none" stroke="var(--accent)" stroke-width="2"/>` : "";
      return `<g class="pt" data-idx="${{idx}}" style="cursor:pointer;">` +
             ring +
             `<circle cx="${{cx}}" cy="${{cy}}" r="6" fill="${{col}}" stroke="#0b0f17" stroke-width="1.5"/>` +
             `<text x="${{cx}}" y="${{Number(cy)-11}}" text-anchor="middle" font-size="10" fill="var(--text)">${{esc(c.family === "auto" ? "auto" : `${{c.family}}@${{c.effort}}`)}}</text>` +
             `</g>`;
    }}).join("");

    const axisLabel = axis === "cost" ? "Median Est. Cost (USD)" : axis === "units" ? "Median Weighted Units" : "Median Wall Time (s)";
    const fmtTick = v => axis === "cost" ? `$${{v.toFixed(4)}}` : axis === "units" ? `${{Math.round(v).toLocaleString()}}` : `${{v.toFixed(1)}}s`;

    document.getElementById("pareto-wrap").innerHTML = `
      <svg viewBox="0 0 ${{w}} ${{h}}" style="width:100%; height:auto; display:block;">
        ${{gridY}}
        <line x1="${{padL}}" y1="${{h-padB}}" x2="${{w-padR}}" y2="${{h-padB}}" stroke="var(--border)"/>
        <line x1="${{padL}}" y1="${{padT}}" x2="${{padL}}" y2="${{h-padB}}" stroke="var(--border)"/>
        ${{poly}}
        ${{dots}}
        <text x="${{padL}}" y="${{h-padB+16}}" font-size="10" fill="var(--muted)">${{fmtTick(x0)}}</text>
        <text x="${{w-padR}}" y="${{h-padB+16}}" text-anchor="end" font-size="10" fill="var(--muted)">${{fmtTick(x1)}}</text>
        <text x="${{(padL+w-padR)/2}}" y="${{h-8}}" text-anchor="middle" font-size="11" fill="var(--muted)">${{axisLabel}}</text>
      </svg>`;

    const legendFams = [...new Set(CELLS.map(c => c.family))];
    document.getElementById("pareto-legend").innerHTML = legendFams.map(f =>
      `<span><span class="dot" style="background:${{familyColor(f)}}"></span>${{esc(f)}}</span>`
    ).join("") + `<span><span class="dot" style="border:2px solid var(--accent); background:transparent"></span>Pareto ★</span>`;

    document.querySelectorAll("#pareto-wrap .pt").forEach(el => {{
      const c = valid[Number(el.getAttribute("data-idx"))];
      el.addEventListener("mouseenter", e => {{
        tip.style.display = "block";
        tip.innerHTML = `<strong>${{esc(c.cell_id)}}</strong><br>` +
          `Solved: ${{c.solved}}/${{c.trials}} (${{Math.round(c.solve_rate*100)}}%, CI ${{Math.round((c.ci_low||0)*100)}}–${{Math.round((c.ci_high||0)*100)}}%)<br>` +
          `False claims: ${{c.false_claims}} | Mut kill: ${{c.median_mutation_kill_pct ?? "n/a"}}%<br>` +
          `Median: ${{c.median_seconds ?? "n/a"}}s (p90 ${{c.p90_seconds ?? "n/a"}}s) | Cost: ${{c.median_cost_usd != null ? "$" + c.median_cost_usd.toFixed(4) : "n/a"}}`;
      }});
      el.addEventListener("mousemove", e => {{
        tip.style.left = (e.clientX + 12) + "px";
        tip.style.top = (e.clientY + 12) + "px";
      }});
      el.addEventListener("mouseleave", () => {{ tip.style.display = "none"; }});
    }});
  }}
  document.querySelectorAll("[data-axis]").forEach(btn => {{
    btn.addEventListener("click", () => {{
      document.querySelectorAll("[data-axis]").forEach(b => b.classList.remove("active"));
      btn.classList.add("active");
      renderPareto(btn.getAttribute("data-axis"));
    }});
  }});
  renderPareto(activeAxis);

  // Taxonomy bars
  (function renderTaxonomy() {{
    const tax = S.failure_taxonomy || [];
    if (!tax.length) {{
      document.getElementById("taxonomy-wrap").innerHTML = `<div class="meta-line">No taxonomy rows.</div>`;
      return;
    }}
    const rowsHtml = tax.map(t => {{
      const fc = t.failure_counts || {{}};
      const total = Object.values(fc).reduce((a, b) => a + b, 0) || 1;
      const segs = Object.entries(fc).map(([k, v]) => {{
        const pct = (100 * v / total).toFixed(2);
        return `<div title="${{esc(k)}}: ${{v}}" style="width:${{pct}}%; background:${{FAIL_COLORS[k] || '#64748b'}}"></div>`;
      }}).join("");
      const desc = Object.entries(fc).map(([k, v]) => `${{k}}=${{v}}`).join(", ");
      return `<tr><td class="mono">${{esc(t.cell_id)}}</td><td><div class="tax-bar">${{segs}}</div></td><td>${{t.first_pass}} / ${{t.repair_recovered}}</td><td class="mono">${{t.median_lines_changed ?? "n/a"}}</td><td class="mono">${{esc(desc)}}</td></tr>`;
    }}).join("");
    document.getElementById("taxonomy-wrap").innerHTML = `
      <table><thead><tr><th>Cell</th><th>Breakdown</th><th>1st / Rep</th><th>Med Lines</th><th>Counts</th></tr></thead>
      <tbody>${{rowsHtml}}</tbody></table>`;
  }})();

  // Sortable Scorecard
  let sortKey = "solve_rate", sortDir = -1;
  function renderScorecard() {{
    const sorted = [...CELLS].sort((a, b) => {{
      const av = a[sortKey] ?? -Infinity, bv = b[sortKey] ?? -Infinity;
      if (typeof av === "string" || typeof bv === "string") return sortDir * String(av).localeCompare(String(bv));
      return sortDir * (av - bv);
    }});
    const cols = [
      ["cell_id", "Cell"], ["solved", "Solved"], ["ci_low", "95% CI"], ["first_pass_count", "1st-Pass"],
      ["false_claims", "False Claims"], ["median_mutation_kill_pct", "Mut Kill %"],
      ["median_seconds", "Med s (p90)"], ["median_units", "Med Units"],
      ["total_cost_usd", "Est Cost"], ["pareto", "Pareto"]
    ];
    const head = cols.map(([k, label]) => `<th class="sortable" data-k="${{k}}">${{esc(label)}}${{sortKey === k ? (sortDir > 0 ? " ▲" : " ▼") : ""}}</th>`).join("");
    const body = sorted.map(c => {{
      const ci = c.trials ? `${{Math.round((c.ci_low||0)*100)}}–${{Math.round((c.ci_high||0)*100)}}%` : "n/a";
      const sec = c.median_seconds != null ? `${{c.median_seconds.toFixed(1)}} (${{(c.p90_seconds ?? c.median_seconds).toFixed(1)}})` : "n/a";
      const mut = c.median_mutation_kill_pct != null ? `${{c.median_mutation_kill_pct}}%` : "n/a";
      const cost = c.total_cost_usd != null ? `$${{c.total_cost_usd.toFixed(4)}}` : "n/a";
      const pBadge = c.pareto ? `<span class="badge b-pareto">★ Pareto</span>` : "-";
      return `<tr><td class="mono">${{esc(c.cell_id)}}</td><td>${{c.solved}}/${{c.trials}}</td><td class="mono">${{ci}}</td>` +
        `<td>${{c.first_pass_count}}/${{c.trials}}</td>` +
        `<td>${{c.false_claims > 0 ? `<span class="badge b-false">${{c.false_claims}}</span>` : "0"}}</td>` +
        `<td>${{mut}}</td><td class="mono">${{sec}}</td><td class="mono">${{c.median_units ?? "n/a"}}</td>` +
        `<td class="mono">${{cost}}</td><td>${{pBadge}}</td></tr>`;
    }}).join("");
    document.getElementById("scorecard-wrap").innerHTML = `<table><thead><tr>${{head}}</tr></thead><tbody>${{body}}</tbody></table>`;
    document.querySelectorAll("#scorecard-wrap th.sortable").forEach(th => {{
      th.addEventListener("click", () => {{
        const k = th.getAttribute("data-k");
        if (sortKey === k) sortDir *= -1;
        else {{ sortKey = k; sortDir = k === "cell_id" ? 1 : -1; }}
        renderScorecard();
      }});
    }});
  }}
  renderScorecard();

  // Interactive Per-Goal Heatmap
  (function renderHeatmap() {{
    const blocks = [];
    const seen = new Set();
    ROWS.forEach(r => {{
      const key = `${{r.suite}}|${{r.pair}}|${{r.rep}}|${{r.arm}}`;
      if (!seen.has(key)) {{
        seen.add(key);
        blocks.push({{ suite: r.suite, pair: r.pair, rep: r.rep, arm: r.arm }});
      }}
    }});
    if (!blocks.length) {{
      document.getElementById("heatmap-wrap").innerHTML = `<div class="meta-line">No trials recorded.</div>`;
      return;
    }}
    const cellIds = CELLS.map(c => c.cell_id);
    const head = `<tr><th>Goal</th><th>Rep</th><th>Arm</th>${{cellIds.map(c => `<th class="mono">${{esc(c)}}</th>`).join("")}}</tr>`;
    const body = blocks.map(b => {{
      const tds = cellIds.map(cid => {{
        const idx = ROWS.findIndex(r => r.suite === b.suite && r.pair === b.pair && r.rep === b.rep && r.arm === b.arm && r.cell_id === cid);
        if (idx < 0) return `<td>-</td>`;
        const r = ROWS[idx];
        const fc = r.failure_class || (r.passed ? "passed" : "failed");
        const cls = r.passed ? "b-pass" : (r.false_claim ? "b-false" : (fc === "missed_hidden_edge" ? "b-warn" : "b-bad"));
        const tag = r.passed ? "PASS" : fc.toUpperCase().replace(/_/g, " ");
        const mut = r.mutation && r.mutation.kill_rate_pct != null ? `m=${{r.mutation.kill_rate_pct}}%` : "";
        const cost = r.cost_usd != null ? `$${{r.cost_usd.toFixed(4)}}` : "";
        return `<td><div class="tile" data-row="${{idx}}"><span class="badge ${{cls}}">${{esc(tag)}}</span><span class="tile-sub">${{r.seconds ?? "?"}}s ${{mut}} ${{cost}}</span></div></td>`;
      }}).join("");
      return `<tr><td class="mono"><strong>${{esc(b.pair)}}</strong></td><td>${{b.rep}}</td><td>${{esc(b.arm)}}</td>${{tds}}</tr>`;
    }}).join("");
    document.getElementById("heatmap-wrap").innerHTML = `<table><thead>${{head}}</thead><tbody>${{body}}</tbody></table>`;

    const insp = document.getElementById("trial-inspector");
    document.querySelectorAll("#heatmap-wrap .tile").forEach(tile => {{
      tile.addEventListener("click", () => {{
        document.querySelectorAll("#heatmap-wrap .tile").forEach(t => t.classList.remove("selected"));
        tile.classList.add("selected");
        const r = ROWS[Number(tile.getAttribute("data-row"))];
        const mut = r.mutation || {{}};
        const ds = r.diff_stats || {{}};
        const survivors = (mut.survivors || []).join("\\n") || "None";
        const routeLines = (r.usage || []).map(u => `${{u.role || "worker"}} -> ${{u.model || "?"}}@${{u.effort || "?"}} (${{u.selection_reason || "fixed"}})`).join("\\n") || "N/A";
        insp.innerHTML =
          `<strong>${{esc(r.pair)}}</strong> · <span class="mono">${{esc(r.cell_id)}}</span> (rep ${{r.rep}}, arm ${{esc(r.arm)}})<br>` +
          `<span class="meta-line">Outcome: ${{esc(r.failure_class)}} | Checks: ${{esc(JSON.stringify(r.checks || {{}}))}} | Diff: +${{ds.lines_added ?? 0}}/-${{ds.lines_removed ?? 0}} across ${{ds.files_changed ?? 0}} file(s) | Mutation: ${{mut.kill_rate_pct ?? "n/a"}}% (killed=${{mut.killed ?? 0}}, survived=${{mut.survived ?? 0}})</span>` +
          `<pre>Routing / Calls:\\n${{esc(routeLines)}}\\n\\nSurviving Mutants:\\n${{esc(survivors)}}</pre>`;
      }});
    }});
  }})();

  // Oracle Gap
  (function renderOracle() {{
    const og = S.oracle_gap || {{}};
    if (!og.oracle_solvable) {{
      document.getElementById("oracle-wrap").innerHTML = `<div class="meta-line">No oracle-solvable blocks.</div>`;
      return;
    }}
    const rowsHtml = (og.cells || []).map(c => {{
      const spend = c.total_spend == null ? "n/a" : (og.metric === "cost_usd" ? `$${{c.total_spend.toFixed(4)}}` : Math.round(c.total_spend));
      return `<tr><td class="mono">${{esc(c.cell_id)}}</td><td>${{c.solved_of_oracle}}/${{c.oracle_solvable}} (${{c.oracle_retention_pct ?? 0}}%)</td>` +
        `<td class="mono">${{spend}}</td><td>${{c.cost_vs_oracle_ratio != null ? c.cost_vs_oracle_ratio.toFixed(3) + "×" : "n/a"}}</td>` +
        `<td>${{c.savings_vs_best_pct != null ? c.savings_vs_best_pct.toFixed(1) + "%" : "n/a"}}</td>` +
        `<td class="mono">${{esc((c.regret_blocks || []).join(", ") || "-")}}</td></tr>`;
    }}).join("");
    document.getElementById("oracle-wrap").innerHTML = `
      <div class="meta-line" style="margin-bottom:8px;">Best fixed: ${{esc(og.always_best_fixed || "n/a")}} | Metric: ${{esc(og.metric)}}</div>
      <table><thead><tr><th>Cell</th><th>Retention</th><th>Total</th><th>vs Oracle</th><th>vs Best</th><th>Regret</th></tr></thead>
      <tbody>${{rowsHtml}}</tbody></table>`;
  }})();

  // Effort Ladder & Auto Trace
  (function renderLadderAndAuto() {{
    const lad = S.effort_ladder || [];
    document.getElementById("ladder-wrap").innerHTML = lad.length
      ? `<table><thead><tr><th>Family</th><th>Step</th><th>Hi/Lo</th><th>p</th><th>Time</th><th>Units</th></tr></thead><tbody>` +
        lad.map(l => `<tr><td>${{esc(l.family)}}</td><td>${{esc(l.transition)}}</td><td>${{l.a_only}}/${{l.b_only}} (tie ${{l.ties}})</td><td>${{l.p_value.toFixed(3)}}</td><td>${{l.time_ratio ?? "n/a"}}×</td><td>${{l.units_ratio ?? "n/a"}}×</td></tr>`).join("") +
        `</tbody></table>`
      : `<div class="meta-line">No within-family transitions.</div>`;
    const tr = S.auto_routing || [];
    document.getElementById("auto-wrap").innerHTML = tr.length
      ? `<table><thead><tr><th>Auto Cell</th><th>Target</th><th>Reason</th><th>Count</th></tr></thead><tbody>` +
        tr.map(t => `<tr><td class="mono">${{esc(t.cell_id)}}</td><td class="mono">${{esc(t.target)}}</td><td>${{esc(t.reason)}}</td><td>${{t.count}}</td></tr>`).join("") +
        `</tbody></table>`
      : "";
  }})();

  // Differential Probing & Survivors
  (function renderProbesAndMutants() {{
    const d = S.disagreement;
    if (d && d.table) {{
      const t = d.table;
      const splits = [];
      Object.entries(d.goals || {{}}).forEach(([g, info]) => {{
        (info.split_probes || []).forEach(sp => splits.push({{ g, sp }}));
      }});
      document.getElementById("probe-wrap").innerHTML = `
        <table><thead><tr><th>Probe Status</th><th>Fails Hidden</th><th>Passes Hidden</th></tr></thead>
        <tbody><tr><td>Disagrees &gt;=1</td><td>${{t.disagreed_failed || 0}}</td><td>${{t.disagreed_passed || 0}}</td></tr>
        <tr><td>Agrees all</td><td>${{t.agreed_failed || 0}}</td><td>${{t.agreed_passed || 0}}</td></tr></tbody></table>` +
        (splits.length ? `<div class="meta-line" style="margin-top:8px;">Split probes: ${{splits.slice(0,8).map(s => `${{s.g}}:${{s.sp.label || s.sp.index}}`).join(", ")}}</div>` : "");
    }} else {{
      document.getElementById("probe-wrap").innerHTML = `<div class="meta-line">No differential probe data.</div>`;
    }}

    const surv = S.mutation_survivors || [];
    document.getElementById("mut-wrap").innerHTML = surv.length
      ? `<table><thead><tr><th>Cell</th><th>Goal</th><th>Mutant</th></tr></thead><tbody>` +
        surv.slice(0, 30).map(s => `<tr><td class="mono">${{esc(s.cell_id)}}</td><td>${{esc(s.goal_or_suite)}}</td><td class="mono">${{esc(s.mutant)}}</td></tr>`).join("") +
        `</tbody></table>`
      : `<div class="meta-line">No surviving mutants recorded.</div>`;
  }})();
}})();
</script>
</body>
</html>
"""


def write_dashboard(folder: Path, summary: dict, rows: list[dict], *, title: str | None = None) -> Path:
    """Atomically write `dashboard.html` inside `folder` and return its path."""
    target = folder / "dashboard.html"
    tmp = folder / "dashboard.html.tmp"
    tmp.write_text(render_dashboard_html(summary, rows, title=title), encoding="utf-8")
    tmp.replace(target)
    return target
