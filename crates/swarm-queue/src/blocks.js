const PALETTE = ["#58a6ff", "#3fb950", "#d29922", "#bc8cff", "#f778ba", "#39c5cf", "#ffa657", "#ff7b72"];
const INSPECTOR_HINT = 'Click any block or workbench to inspect timings, files, and guard verdicts.';
function agentColor(agent) {
  const m = String(agent).match(/(\d+)/);
  const idx = m ? (parseInt(m[1], 10) - 1) : 0;
  return PALETTE[Math.abs(idx) % PALETTE.length];
}

function cleanSummary(raw) {
  if (!raw) return "";
  return String(raw)
    .replace(/\*\*/g, "")
    .replace(/`/g, "")
    .replace(/\s+—\s+Other planned rules.*$/i, "")
    .trim();
}

function esc(raw) {
  return String(raw).replace(/[&<>"']/g, c => `&#${c.charCodeAt(0)};`);
}

const OUTCOME_LABELS = {
  dependency_failed: "dependency failed", budget_exceeded: "budget exceeded",
  already_applied: "already applied", no_changes: "no changes", carried: "completed in an earlier run",
};
const COMPLETED_OUTCOMES = new Set(["already_applied", "no_changes", "verified", "carried"]);
const OUTCOME_REASONS = {
  killed: "Stopped because the worker was killed by request",
  dependency_failed: "Skipped because a task it depends on did not land",
  budget_exceeded: "Stopped because the cost budget ran out",
};

function outcomeLabel(outcome) {
  return OUTCOME_LABELS[outcome] || outcome;
}

function isLanded(a, t) {
  return a.landedAt !== null && a.landedAt <= t + 0.001
    && (a.rejectedAt === null || a.rejectedAt > t + 0.001)
    && (a.completedAt === null || a.completedAt > t + 0.001);
}

// Why a block was turned away: its outcome, plus the most specific explanation available.
function rejectionInfo(a, t) {
  const outcome = outcomeOf(a);
  const found = outcome === "killed" ? [] : a.guards.filter(g => !g.passed && g.t <= t).map(g => `${g.guard}: ${g.detail}`);
  const detail = a.row?.detail || a.rejectDetail;
  if (detail) found.push(detail);
  const reasons = found.length || outcome === "killed" ? found : (a.logs || []);
  return { outcome, reason: Array.from(new Set(reasons)).join(" · ") || OUTCOME_REASONS[outcome] || "No guard verdict recorded" };
}

function formatCost(usd) {
  const v = Number(usd) || 0;
  if (v > 0 && v < 0.0001) return '<$0.0001';
  return `$${v.toFixed(v > 0 && v < 0.01 ? 4 : 2)}`;
}

function costTag(a) {
  return a.costUsd > 0 ? `<span class="tag cost" title="Cost (USD)">${esc(formatCost(a.costUsd))}</span>` : '';
}

function dependsTags(a) {
  return a.dependsOn.map((d) => `<span class="tag dep">needs ${esc(d)}</span>`).join('');
}

function mergeAgentFields(a, src) {
  if (Number.isFinite(src.cost_usd) && src.cost_usd > 0) a.costUsd = src.cost_usd;
  if (Array.isArray(src.log_tail) && src.log_tail.length) a.logTail = [...src.log_tail];
  if (src.depends_on && src.depends_on.length) a.dependsOn = [].concat(src.depends_on);
}

function outcomeOf(a) {
  return a.row?.outcome || a.rejectOutcome || (a.killedAt !== null ? 'killed' : 'rejected');
}

function diffHtml(text) {
  return text
    .split('\n')
    .map((line) => {
      let cls = '';
      if (line.startsWith('@@')) cls = 'diff-hunk';
      else if (line.startsWith('+')) cls = 'diff-add';
      else if (line.startsWith('-')) cls = 'diff-del';
      return cls ? `<span class="${cls}">${esc(line)}</span>` : esc(line);
    })
    .join('\n');
}

function buildModel(data) {
  const wallS = (Number.isFinite(data.summary?.wall_s) && data.summary.wall_s) || Math.max(
    1,
    ...(data.rows || []).map(r => r.checkout_s + r.agent_s + r.queue_s + r.merge_s + r.test_s + r.repair_s),
    ...(data.events || []).map(e => (e.t_ms || 0) / 1000)
  );

  const agents = new Map();
  const addAgent = (id) => {
    if (!agents.has(id)) {
      agents.set(id, {
        agent: id,
        summary: "",
        dependsOn: [],
        files: [],
        logs: [],
        costUsd: 0,
        logTail: [],
        guards: [],
        ssiHazards: [],
        mutations: [],
        structuralMerges: [],
        landAttempts: 0,
        row: null,
        landedAt: null,
        rejectedAt: null,
        killedAt: null,
        completedAt: null,
        checkoutEnd: 0.2,
        buildEnd: 1.0,
      });
    }
    return agents.get(id);
  };
  const blockAgent = id => {
    const rescue = agents.get(`${id}-rescue`);
    return ["accepted", "verified", "unverified", "quarantined"].includes(rescue?.row?.outcome)
      ? rescue
      : addAgent(id);
  };

  (data.live_agents || []).forEach(la => {
    const a = addAgent(la.agent);
    a.worker = la.worker;
    a.working = la.working;
    if (la.summary) a.summary = la.summary;
    mergeAgentFields(a, la);
    if (la.files && la.files.length) a.files = la.files;
    if (la.logs && la.logs.length) a.logs = la.logs;
  });
  (data.rows || []).forEach(r => {
    const a = addAgent(r.agent);
    a.row = r;
    if (r.summary) a.summary = r.summary;
    mergeAgentFields(a, r);
    if (r.files && r.files.length) a.files = r.files;
    if (r.logs && r.logs.length) a.logs = r.logs;
  });

  // Apply structured events if present; otherwise synthesize timeline from results.tsv.
  const events = data.events || [];
  const semanticEvents = [];
  if (events.length > 0) {
    events.forEach(ev => {
      const t = (ev.t_ms || 0) / 1000;
      if (ev.event === "worker_killed") {
        addAgent(ev.agent).killedAt = t;
      } else if (ev.event === "run_start" && Array.isArray(ev.tasks)) {
        ev.tasks.forEach(tk => { const a = addAgent(tk.agent); if (tk.summary) a.summary = tk.summary; mergeAgentFields(a, tk); });
      } else if (ev.event === "worker_phase") {
        const a = addAgent(ev.agent);
        if (ev.phase === "building") a.checkoutEnd = t;
      } else if (ev.event === "land_attempt") {
        const a = addAgent(ev.agent);
        a.landAttempts += 1;
      } else if (ev.event === "guard_verdict") {
        const a = addAgent(ev.agent);
        a.guards.push({ t, guard: ev.guard, passed: ev.passed, detail: ev.detail });
      } else if (ev.event === "ssi_hazard") {
        const item = {
          t,
          event: "ssi_hazard",
          agent: ev.agent || "",
          mode: ev.mode || "",
          reason: ev.reason || "",
          symbols: Array.isArray(ev.symbols) ? ev.symbols : [],
          peers: Array.isArray(ev.peers) ? ev.peers : [],
          summary: ev.summary || "",
        };
        if (item.agent) addAgent(item.agent).ssiHazards.push(item);
        semanticEvents.push(item);
      } else if (ev.event === "mutation_verdict") {
        const item = {
          t,
          event: "mutation_verdict",
          scope: ev.scope || "run",
          mode: ev.mode || "",
          passed: Boolean(ev.passed),
          killed: Number(ev.killed) || 0,
          survived: Number(ev.survived) || 0,
          timed_out: Number(ev.timed_out) || 0,
          uncompiled: Number(ev.uncompiled) || 0,
          kill_rate_pct: Number(ev.kill_rate_pct) || 0,
        };
        if (item.scope && item.scope !== "run") addAgent(item.scope).mutations.push(item);
        semanticEvents.push(item);
      } else if (ev.event === "structural_merge") {
        const item = {
          t,
          event: "structural_merge",
          agent: ev.agent || "",
          resolved_hunks: Number(ev.resolved_hunks) || 0,
          append_hunks: Number(ev.append_hunks) || 0,
          import_hunks: Number(ev.import_hunks) || 0,
          delimited_list_hunks: Number(ev.delimited_list_hunks) || 0,
          kv_hunks: Number(ev.kv_hunks) || 0,
          remaining_conflicts: Number(ev.remaining_conflicts) || 0,
        };
        if (item.agent) addAgent(item.agent).structuralMerges.push(item);
        semanticEvents.push(item);
      } else if (ev.event === "block_landed") {
        const a = blockAgent(ev.agent);
        a.landedAt = t;
        a.rejectedAt = null;
        a.commit = ev.commit;
        a.buildEnd = Math.max(a.checkoutEnd, t - (ev.test_s || 0.2));
        if (ev.summary) a.summary = ev.summary;
        if (Array.isArray(ev.files) && ev.files.length) a.files = ev.files;
      } else if (ev.event === "block_rejected") {
        const a = ev.outcome === "quarantined" ? blockAgent(ev.agent) : addAgent(ev.agent);
        a.rejectedAt = t;
        a.rejectOutcome = ev.outcome;
        a.rejectDetail = ev.detail;
      }
    });
  } else {
    (data.rows || []).forEach(r => {
      const a = addAgent(r.agent);
      a.checkoutEnd = r.checkout_s;
      const doneT = Math.min(wallS, r.checkout_s + r.agent_s + r.queue_s + r.merge_s + r.test_s + r.repair_s);
      a.buildEnd = r.checkout_s + r.agent_s;
      if (r.outcome === "accepted") a.landedAt = doneT;
      else if (COMPLETED_OUTCOMES.has(r.outcome)) a.completedAt = doneT;
      else a.rejectedAt = doneT;
    });
  }

  agents.forEach(a => {
    if (!a.row) {
      if (a.landedAt === null) a.rejectedAt ??= a.killedAt;
      return;
    }
    const outcome = a.row.outcome;
    if (outcome === "accepted") {
      a.landedAt ??= wallS;
      a.rejectedAt = null;
    } else if (COMPLETED_OUTCOMES.has(outcome)) {
      a.completedAt ??= wallS;
      a.rejectedAt = null;
    } else {
      a.rejectedAt ??= wallS;
    }
  });

  return { wallS, agents: Array.from(agents.values()), semanticEvents };
}

// A transport supplies snapshots, optional mutations and host capabilities.
function mountBlocks(transport) {
  const byId = id => document.getElementById(id);
  let payload = { run_dir: '', running: false, runs: [], state: null };
  let selectedRunDir = '';
  let selectedAgent = null;
  let playing = false;
  let speed = 2;
  let currentT = null;
  let pollInFlight = false;
  let revision = 0;
  let pendingConfirm = null; // { kind, runDir, args }
  let inspectorHtml = '';
  const rollbackRefs = new Map(); // run_dir -> ref returned by a merge
  const usedRollbackRefs = new Set();
  const diffs = new Map(); // run_dir + commit -> { loading, text, error }

  function currentRunDir() {
    return selectedRunDir || payload.run_dir || '';
  }

  function getSelectedRunRecord() {
    return (payload.runs || []).find((r) => r.run_dir === currentRunDir());
  }

  function getRepoForSelectedRun() {
    const rec = getSelectedRunRecord();
    return rec ? rec.repo : '';
  }

  function knownRollbackRef() {
    // The payload may still describe the previously selected run.
    const fresh = payload.run_dir === currentRunDir();
    return (
      [
        rollbackRefs.get(currentRunDir()),
        fresh && payload.state && payload.state.rollback_ref,
        fresh && payload.rollback_ref,
      ].find((ref) => ref && !usedRollbackRefs.has(ref)) || ''
    );
  }

  function setInspector(html) {
    if (html === inspectorHtml) return;
    inspectorHtml = html;
    const el = byId('inspector');
    const scrolls = new Map(
      Array.from(el.querySelectorAll('[data-scroll]'), (n) => [n.dataset.scroll, [n.scrollTop, n.scrollLeft]]),
    );
    el.innerHTML = html;
    el.querySelectorAll('[data-scroll]').forEach((n) => {
      const pos = scrolls.get(n.dataset.scroll);
      if (pos) [n.scrollTop, n.scrollLeft] = pos;
    });
  }

  function renderRunSelector() {
    const sel = byId('run-select');
    const runs = payload.runs || [];
    if (runs.length === 0) {
      sel.innerHTML = '<option value="">(no runs)</option>';
      return;
    }
    const active = selectedRunDir || payload.run_dir || runs[0].run_dir;
    sel.innerHTML = runs
      .map((r) => {
        const tag = r.running ? '● LIVE ' : r.finished ? '✓ ' : '';
        const label = `${tag}${r.branch || r.run_id}`;
        return `<option value="${esc(r.run_dir)}"${r.run_dir === active ? ' selected' : ''}>${esc(label)}</option>`;
      })
      .join('');
  }

  const hint = byId("rescue-hint");
  let busy = false;
  let workerTarget = "";
  let confirmTimer, toastTimer;
  let DATA = null;
  let model = null;

  const drawOverview = runOverview(byId("run-overview"), transport.writable ? async (worker, version) => {
    if (!transport.writable || !DATA || payload.run_dir !== currentRunDir()) throw new Error("Run changed");
    await transport.action("worker", {run_dir: currentRunDir(), worker, version});
    pollLive();
  } : null);

  function toast(message, failed = false) {
    byId("toast").textContent = message;
    byId("toast").classList.toggle("err", failed);
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { byId("toast").textContent = ""; }, 6000);
  }

  function actionArgs(kind) {
    const run_dir = currentRunDir();
    if (!transport.writable || !DATA || !run_dir || payload.run_dir !== run_dir) return null;
    const d = DATA.dashboard;
    const {repo, branch} = getSelectedRunRecord() || {};
    if (kind === "kill" || kind === "rescue") {
      if (!workerTarget || !payload.running || DATA.summary) return null;
      const args = {run_dir, agent: workerTarget};
      if (kind === "rescue" && hint.value.trim()) args.hint = hint.value.trim();
      return args;
    }
    if (payload.running || d?.running) return null;
    if (kind === "resume") return (d?.can_resume ?? DATA.can_resume) ? {run_dir} : null;
    if (transport.selectable && !repo) return null;
    if (kind === "merge" && DATA.summary && d?.can_merge) {
      if (transport.selectable && (!branch || !(DATA.summary.landed > 0))) return null;
      return {run_dir, repo, branch, base: DATA.base || ""};
    }
    if (kind === "rollback" && d?.on_target) {
      const rollback_ref = knownRollbackRef();
      if (rollback_ref) return {repo, rollback_ref};
    }
    return null;
  }

  function stillValid() {
    return pendingConfirm && pendingConfirm.runDir === currentRunDir()
      && JSON.stringify(actionArgs(pendingConfirm.kind)) === JSON.stringify(pendingConfirm.args);
  }

  function renderControls() {
    if (!stillValid()) pendingConfirm = null;
    byId("confirmation").hidden = !pendingConfirm;
    for (const btn of document.querySelectorAll("[data-action]")) {
      const ready = btn.closest(".bench") ? transport.writable && !!DATA : !!actionArgs(btn.dataset.action);
      btn.hidden = !ready;
      btn.disabled = busy || !ready;
    }
    byId("run-actions").hidden = !byId("run-actions").querySelector("button:not([hidden])");
    byId("worker-controls").hidden = !actionArgs("kill");
  }

  function cancel() {
    clearTimeout(confirmTimer);
    pendingConfirm = null;
    renderControls();
  }

  document.addEventListener("click", e => {
    const btn = e.target.closest("[data-action]");
    const kind = btn?.dataset.action;
    if (!kind || busy) return;
    const bench = btn.closest(".bench");
    if (bench) {
      selectedAgent = bench.dataset.agent;
      render();
      if (workerTarget !== selectedAgent) return;
    }
    const args = actionArgs(kind);
    if (!args) return;
    cancel();
    pendingConfirm = { kind, runDir: currentRunDir(), args };
    byId("confirm-message").textContent = [
      args.branch || args.agent || DATA.run_name, args.repo, args.rollback_ref, args.hint
    ].filter(Boolean).join(" · ");
    byId("confirm-btn").textContent = `Confirm ${kind}?`;
    renderControls();
    byId("confirm-btn").focus();
    confirmTimer = setTimeout(cancel, 4000);
  });
  byId("cancel-btn").onclick = cancel;
  hint.oninput = cancel;
  byId("confirm-btn").onclick = async () => {
    if (busy || !stillValid()) return cancel();
    const {kind, args, runDir} = pendingConfirm;
    busy = true;
    cancel();
    toast(`${kind} in progress…`);
    try {
      const reply = await transport.action(kind, args);
      if (kind === "merge" && reply.rollback_ref) {
        usedRollbackRefs.delete(reply.rollback_ref);
        rollbackRefs.set(runDir, reply.rollback_ref);
      } else if (kind === "rollback") {
        usedRollbackRefs.add(args.rollback_ref);
        rollbackRefs.delete(runDir);
      }
      if (currentRunDir() !== runDir) return;
      if (kind === "rescue" && workerTarget === args.agent && hint.value.trim() === args.hint) hint.value = "";
      if (kind === "resume" && transport.selectable && reply.run_dir) selectRun(reply.run_dir);
      toast(reply.message || `${kind} succeeded`);
    } catch (err) {
      if (currentRunDir() === runDir) toast(`${kind} failed: ${err.message}`, true);
    } finally {
      busy = false;
      renderControls();
      pollLive();
    }
  };

  function fileTag(file) {
    return transport.openFile && getRepoForSelectedRun()
      ? `<button class="tag" data-file="${esc(file)}">${esc(file)}</button>`
      : `<span class="tag">${esc(file)}</span>`;
  }

  function blockCommit(a) {
    const sha = a.row?.commit && a.row.commit !== "-" ? a.row.commit : a.commit;
    return typeof sha === "string" && /^[0-9a-f]{4,64}$/i.test(sha) ? sha : "";
  }

  document.addEventListener("click", async e => {
    const file = e.target.closest("[data-file]")?.dataset.file;
    const repo = getRepoForSelectedRun();
    if (file && repo && transport.openFile) {
      try { await transport.openFile(repo, file); }
      catch { toast("Cannot open this file in the host", true); }
      return;
    }
    const commit = e.target.closest("#diff-btn")?.dataset.commit;
    if (!commit || !transport.writable || !DATA) return;
    const run_dir = currentRunDir();
    const key = JSON.stringify([run_dir, commit]);
    if (diffs.has(key)) { diffs.delete(key); render(); return; }
    const entry = {loading: true};
    diffs.set(key, entry);
    render();
    try { entry.text = await transport.diff({run_dir, repo, commit}); }
    catch (e) { entry.error = e.message; }
    entry.loading = false;
    render();
  });

  function renderQuarantine(model, t) {
    const rejected = model.agents
      .filter(a => a.rejectedAt !== null && a.rejectedAt <= t + 0.001)
      .sort((a, b) => a.rejectedAt - b.rejectedAt);
    byId("quarantine-count").textContent = `${rejected.length} blocked`;
    byId("quarantine").innerHTML = rejected.map(a => {
      const info = rejectionInfo(a, t);
      const sel = selectedAgent === a.agent ? " selected" : "";
      return `
        <div class="brick rejected${sel}" data-agent="${esc(a.agent)}">
          <div class="brick-head">
            <button class="inspect-agent">${esc(a.agent)}${a.summary ? " · " + esc(cleanSummary(a.summary)) : ""}</button>
            <span class="pill err">${esc(outcomeLabel(info.outcome))}</span>
          </div>
          <div class="reason">${esc(info.reason)}</div>
          <div class="tags">${costTag(a)}${dependsTags(a)}</div>
        </div>`;
    }).join("") || `<div class="empty">No rejected blocks.</div>`;
  }

  function renderBlueprint(model) {
    const touched = new Map();
    model.agents.forEach(a => (a.files || []).forEach(f => {
      if (!touched.has(f)) touched.set(f, new Set());
      touched.get(f).add(a.agent);
    }));
    const files = Array.from(touched.keys())
      .sort((x, y) => touched.get(y).size - touched.get(x).size || String(x).localeCompare(String(y)));
    const shared = files.filter(f => touched.get(f).size > 1).length;
    byId("blueprint-status").textContent =
      files.length ? `${shared} shared / ${files.length} ${files.length === 1 ? "file" : "files"}` : "";
    const el = byId("blueprint");
    if (!files.length) {
      el.innerHTML = `<div class="empty">No touched files yet.</div>`;
      return;
    }
    const head = model.agents.map(a => `<th class="mono">${esc(a.agent)}</th>`).join("");
    const body = files.map(f => {
      const owners = touched.get(f);
      const cells = model.agents.map(a => owners.has(a.agent)
        ? `<td><span class="mini-brick" style="--brick-color:${agentColor(a.agent)}" title="${esc(a.agent)} touched ${esc(f)}"></span></td>`
        : `<td></td>`).join("");
      const badge = owners.size > 1
        ? `<span class="pill warn">${owners.size}x overlap</span>`
        : `<span class="pill ok">disjoint</span>`;
      return `<tr><td class="mono">${fileTag(f)}</td>${cells}<td>${badge}</td></tr>`;
    }).join("");
    el.innerHTML = `<table class="blueprint"><thead><tr><th>File</th>${head}<th>Overlap</th></tr></thead><tbody>${body}</tbody></table>`;
  }

  function formatStructuralDetail(ev) {
    const kinds = [];
    if (ev.append_hunks) kinds.push(`${ev.append_hunks} append`);
    if (ev.import_hunks) kinds.push(`${ev.import_hunks} import`);
    if (ev.delimited_list_hunks) kinds.push(`${ev.delimited_list_hunks} list`);
    if (ev.kv_hunks) kinds.push(`${ev.kv_hunks} kv`);
    const parts = [`${ev.resolved_hunks} hunk${ev.resolved_hunks === 1 ? "" : "s"} resolved`];
    if (kinds.length) parts.push(`(${kinds.join(", ")})`);
    if (ev.remaining_conflicts) parts.push(`· ${ev.remaining_conflicts} conflict${ev.remaining_conflicts === 1 ? "" : "s"} left`);
    return parts.join(" ");
  }

  function renderSemanticEvents(model, t) {
    const panel = byId("semantic-events-panel");
    const list = byId("semantic-events");
    const count = byId("semantic-events-count");
    if (!model.semanticEvents.length) {
      panel.hidden = true;
      return;
    }
    panel.hidden = false;
    const shown = model.semanticEvents.filter(ev => ev.t <= t + 0.001);
    count.textContent = `${shown.length} ${shown.length === 1 ? "event" : "events"}`;
    if (!shown.length) {
      list.innerHTML = `<div class="empty">No proof or concurrency events at this timestamp.</div>`;
      return;
    }
    list.innerHTML = shown.map(ev => {
      const time = `${ev.t.toFixed(1)}s`;
      if (ev.event === "ssi_hazard") {
        const syms = (ev.symbols || []).length ? `symbols: ${ev.symbols.join(", ")}` : "";
        const peers = (ev.peers || []).length ? `peers: ${ev.peers.join(", ")}` : "";
        const detail = [ev.mode, ev.reason, syms, peers, ev.summary].filter(Boolean).join(" · ");
        return `<div class="event-row"><span class="event-time mono">${esc(time)}</span><span class="pill warn">SSI hazard</span><span class="mono">${esc(ev.agent || "queue")}</span><span class="event-detail">${esc(detail)}</span></div>`;
      }
      if (ev.event === "mutation_verdict") {
        const effective = ev.killed + ev.timed_out + ev.survived;
        const caught = ev.killed + ev.timed_out;
        const cls = ev.survived > 0 || !ev.passed ? "warn" : "ok";
        const extra = [];
        if (ev.timed_out) extra.push(`${ev.timed_out} timed out`);
        if (ev.uncompiled) extra.push(`${ev.uncompiled} uncompiled`);
        const detail = `${ev.mode || "audit"} · ${ev.kill_rate_pct}% killed (${caught}/${effective}, ${ev.survived} survived${extra.length ? ", " + extra.join(", ") : ""})`;
        return `<div class="event-row"><span class="event-time mono">${esc(time)}</span><span class="pill ${cls}">Mutation</span><span class="mono">${esc(ev.scope || "run")}</span><span class="event-detail">${esc(detail)}</span></div>`;
      }
      const cls = ev.remaining_conflicts > 0 ? "warn" : "ok";
      return `<div class="event-row"><span class="event-time mono">${esc(time)}</span><span class="pill ${cls}">Structural merge</span><span class="mono">${esc(ev.agent || "queue")}</span><span class="event-detail">${esc(formatStructuralDetail(ev))}</span></div>`;
    }).join("");
  }

  function activeWorker(a) {
    return payload.running && !DATA.summary && a?.working && !a.row &&
      a.landedAt === null && a.rejectedAt === null;
  }

  function render() {
    drawOverview(DATA, currentRunDir());
    byId("main-grid").hidden = !DATA;
    byId("empty-state").hidden = !!DATA;
    document.querySelector(".controls").hidden = !DATA;
    if (!DATA) {
      byId("play-btn").textContent = "Play";
      byId("live-pill").style.display = "none";
      byId("stats-bar").textContent = byId("run-pill").textContent = "";
      workerTarget = hint.value = "";
      playing = false;
      setInspector(INSPECTOR_HINT);
      renderControls();
      return;
    }

    if (currentT === null) currentT = model.wallS;
    const t = Math.min(currentT, model.wallS);
    const scrubber = byId("scrubber");
    scrubber.value = Math.round((t / Math.max(model.wallS, 0.001)) * 1000);
    byId("time-readout").textContent = `${t.toFixed(1)}s / ${model.wallS.toFixed(1)}s`;
    byId("run-pill").textContent = DATA.dashboard?.pilot ? "Autopilot" : DATA.run_name;
    const livePill = byId("live-pill");
    if (transport.interval && payload.running) {
      livePill.style.display = "inline-block";
      livePill.className = "pill live";
    } else {
      livePill.style.display = "none";
    }

    const statsBar = byId("stats-bar");
    const s = DATA.summary;
    const publication = DATA.publication;
    const staged = publication?.status === "staged" && t + 0.001 >= model.wallS;
    const pills = [];
    if (s) {
      pills.push(`<span class="pill ${staged ? "warn" : "ok"}">${staged ? "staged" : "landed"} ${esc(s.landed)}/${esc(s.submitted)}</span>`);
      pills.push(`<span class="pill">gates ${esc(s.gates)}</span>`);
      if (s.repaired) pills.push(`<span class="pill warn">repairs ${esc(s.repaired)}</span>`);
      if (s.rejected) pills.push(`<span class="pill err">rejected ${esc(s.rejected)}</span>`);

    }
    if (DATA.accept) {
      pills.push(`<span class="pill ${DATA.accept.passed === DATA.accept.of ? 'ok' : 'warn'}">checks ${esc(DATA.accept.passed)}/${esc(DATA.accept.of)}</span>`);
    }
    if (DATA.total_cost_usd == null) {
      pills.push('<span class="pill">Cost unknown</span>');
    } else {
      pills.push(`<span class="pill" title="Total cost (USD)">$${DATA.total_cost_usd.toFixed(3)}</span>`);
    }
    const evs = (DATA.events || []).filter(e => (e.t_ms || 0) / 1000 <= t + 0.001);
    let lastTrain = null, lastWm = null, lastGov = null, lastPub = null, lastBreaker = null, lastMutation = null;
    evs.forEach(e => {
      if (e.event === "train_event") lastTrain = e;
      else if (e.event === "watermark_event") lastWm = e;
      else if (e.event === "governor_update") lastGov = e;
      else if (e.event === "publish_event") lastPub = e;
      else if (e.event === "resource_breaker") lastBreaker = e;
      else if (e.event === "mutation_verdict") lastMutation = e;
    });
    const proofData = DATA.mutation_proof || lastMutation;
    if (proofData) {
      const killed = Number(proofData.killed) || 0;
      const timedOut = Number(proofData.timed_out) || 0;
      const survived = Number(proofData.survived) || 0;
      const uncompiled = Number(proofData.uncompiled) || 0;
      const effective = killed + timedOut + survived;
      const caught = killed + timedOut;
      const pct = Number(proofData.kill_rate_pct) || 0;
      const cls = survived > 0 ? "warn" : "ok";
      const tip = `Mutation proof: ${killed} killed, ${survived} survived, ${uncompiled} uncompiled`;
      pills.push(`<span class="pill proof-pill ${cls}" title="${esc(tip)}">${esc(`Proof: ${pct}% killed (${caught}/${effective})`)}</span>`);
    }
    const sm = DATA.semantic_metrics;
    if (sm) {
      if (sm.ssi_hazards > 0) pills.push(`<span class="pill warn">${esc(`SSI hazards: ${sm.ssi_hazards}`)}</span>`);
      if (sm.monotone_landings > 0) pills.push(`<span class="pill ok">${esc(`Monotone: ${sm.monotone_landings}`)}</span>`);
      if (sm.structural_merges > 0) pills.push(`<span class="pill ok">${esc(`Structural merges: ${sm.structural_merges}`)}</span>`);
    }
    if (publication && t + 0.001 >= model.wallS) {
      lastPub = { outcome: publication.status, target: publication.ref_name, detail: publication.reason };
    }
    if (lastTrain) {
      const rcnt = Array.isArray(lastTrain.riders) ? lastTrain.riders.length : 0;
      const cls = lastTrain.phase === "committed" ? "ok" : lastTrain.phase === "isolated" ? "warn" : "";
      pills.push(`<span class="pill ${cls}" title="${esc(lastTrain.detail || "")}">train #${esc(lastTrain.train_id)} ${esc(lastTrain.phase)}${rcnt ? ` (${rcnt})` : ""}</span>`);
    }
    if (lastWm) {
      const wmShort = String(lastWm.verified_watermark || "").slice(0, 7);
      const unv = Number(lastWm.unverified) || 0;
      const cls = unv > 0 ? "warn" : "ok";
      pills.push(`<span class="pill ${cls}" title="fast=${esc(lastWm.fast_tip || "")} verified=${esc(lastWm.verified_watermark || "")}">wm ${esc(wmShort || "-")}${unv > 0 ? ` (+${unv} fast)` : ""}</span>`);
    }
    if (lastGov) {
      const reg = String(lastGov.regime || "green").toLowerCase();
      const cls = reg === "green" ? "ok" : reg === "yellow" ? "warn" : "err";
      const disk = typeof lastGov.free_disk_gb === "number" ? ` ${lastGov.free_disk_gb.toFixed(0)}GiB` : "";
      pills.push(`<span class="pill ${cls}" title="${esc(lastGov.reason || "")}">gov ${esc(reg)} ${esc(lastGov.target_workers)}w/${esc(lastGov.target_builds)}b${disk}</span>`);
    }
    if (lastPub && !DATA.dashboard?.destination && !DATA.dashboard?.running) {
      const out = String(lastPub.outcome || "");
      const cls = out.includes("published") ? "ok" : out.includes("staged") ? "warn" : out.includes("conflict") ? "err" : "";
      pills.push(`<span class="pill ${cls}" title="${esc(lastPub.detail || "")}">${esc(out)} ${esc(lastPub.target || "")}</span>`);
    }
    if (lastBreaker) {
      pills.push(`<span class="pill err" title="${esc(lastBreaker.reason || "")}">breaker ${esc(lastBreaker.free_disk_gb)}GiB</span>`);
    }
    statsBar.innerHTML = pills.join("");

    // Keep keyboard focus in the same panel during replay and live updates.
    const focusCard = document.activeElement?.closest("[data-agent]");
    const focusPanel = focusCard?.parentElement.id;
    const focusIndex = focusCard
      ? Array.from(focusCard.querySelectorAll("button")).indexOf(document.activeElement)
      : -1;
    const focusAgent = focusCard?.dataset.agent;

    // Shared Branch Tower
    const landed = model.agents
      .filter(a => isLanded(a, t))
      .sort((a, b) => a.landedAt - b.landedAt);
    byId("tower-count").textContent = `${landed.length} ${landed.length === 1 ? "block" : "blocks"}`;

    const towerEl = byId("tower");
    const baseShort = (DATA.base || "HEAD").slice(0, 8);
    let towerHtml = `<div class="brick base"><div class="brick-head"><span>BASE FOUNDATION</span><span class="mono">${esc(baseShort)}</span></div><div class="brick-sub">Verified starting commit</div></div>`;
    landed.forEach(a => {
      const color = agentColor(a.agent);
      const sha = blockCommit(a).slice(0, 8) || "merged";
      const res = (a.row && a.row.resolution) || "land";
      const filesHtml = a.files.slice(0, 4).map(fileTag).join("");
      const sel = selectedAgent === a.agent ? " selected" : "";
      towerHtml += `
        <div class="brick${sel}" style="--brick-color:${color}" data-agent="${esc(a.agent)}">
          <div class="brick-head">
            <button class="inspect-agent">${esc(a.agent)}${a.summary ? " · " + esc(cleanSummary(a.summary)) : ""}</button>
            <span class="mono" style="font-size:11px;color:var(--muted)">${esc(sha)}</span>
          </div>
          <div class="brick-sub">${staged ? "Staged" : `Landed at ${a.landedAt.toFixed(1)}s`}${res !== "-" ? " · " + esc(res) : ""}</div>
          <div class="tags">${costTag(a)}${dependsTags(a)}</div>
          ${filesHtml ? `<div class="tags">${filesHtml}</div>` : ""}
        </div>`;
    });
    towerEl.innerHTML = towerHtml;

    // Agent Workbenches
    const benchesEl = byId("benches");
    let activeCount = 0;
    let benchesHtml = "";
    model.agents.forEach(a => {
      const color = agentColor(a.agent);
      let stage = "checkout";
      let segs = ["active", "", "", ""];
      if (isLanded(a, t)) {
        stage = staged ? "staged" : "landed";
        segs = ["done", "done", "done", "done"];
      } else if (a.rejectedAt !== null && t >= a.rejectedAt) {
        stage = outcomeLabel(outcomeOf(a));
        segs = ["done", "done", "done", "fail"];
      } else if (a.completedAt !== null && t + 0.001 >= a.completedAt) {
        stage = outcomeLabel(a.row.outcome);
        segs = ["done", "done", "done", "done"];
      } else if (t >= a.buildEnd) {
        stage = (a.row && a.row.repair_s > 0) ? "repairing" : "testing gate";
        segs = ["done", "done", "active", ""];
        activeCount++;
      } else if (t >= a.checkoutEnd) {
        stage = "building";
        segs = ["done", "active", "", ""];
        activeCount++;
      } else {
        activeCount++;
      }
      if (!DATA.summary && !a.row && !isLanded(a,t) && a.rejectedAt === null && a.completedAt === null) {
        if (!DATA.dashboard?.running) { stage = "inactive"; segs = ["","","",""]; activeCount--; }
        else if (a.working) {stage="building";segs=["done","active","",""];}
      }
      const editing = stage === "building" || stage === "testing gate" || stage === "repairing";
      const dirtyChips = editing
        ? (a.files || []).map(f => `<span class="tag dirty">${esc(f)}</span>`).join("")
        : "";
      const sel = selectedAgent === a.agent ? " selected" : "";
      const guardBadges = a.guards.filter(g => g.t <= t).map(g =>
        `<span class="pill ${g.passed ? 'ok' : 'err'}">${esc(g.guard)}</span>`
      ).join("");
      const ssiCount = a.ssiHazards.filter(h => h.t <= t + 0.001).length;
      const ssiBadge = ssiCount ? `<span class="pill warn">${esc(`SSI ${ssiCount}`)}</span>` : "";
      const lastMut = a.mutations.filter(m => m.t <= t + 0.001).slice(-1)[0];
      const mutBadge = lastMut ? `<span class="pill ${lastMut.survived > 0 || !lastMut.passed ? 'warn' : 'ok'}">${esc(`proof ${lastMut.kill_rate_pct}%`)}</span>` : "";
      const structHunks = a.structuralMerges.filter(m => m.t <= t + 0.001).reduce((acc, m) => acc + m.resolved_hunks, 0);
      const structBadge = structHunks ? `<span class="pill ok">${esc(`structural +${structHunks}`)}</span>` : "";
      benchesHtml += `
        <div class="bench${sel}" style="--brick-color:${color}" data-agent="${esc(a.agent)}">
          <div class="bench-head">
            <button class="inspect-agent">${esc(a.agent)}${a.worker ? " · " + esc(a.worker) : ""}</button>
            <span class="pill ${stage === 'landed' ? 'ok' : (segs[3] === 'fail' ? 'err' : 'warn')}">${esc(stage)}</span>
          </div>
          <div class="brick-sub">${esc(cleanSummary(a.summary) || "Working on assigned task")}</div>
          <div class="stage-bar">
            ${segs.map(s => `<div class="stage-seg ${s}"></div>`).join("")}
          </div>
          ${dirtyChips ? `<div class="tags dirty-files" style="margin-bottom:5px">${dirtyChips}</div>` : ""}
          <div class="tags">
            ${a.dependsOn.length ? `<span class="tag">after ${esc(a.dependsOn.join(", "))}</span>` : ""}
            ${a.row ? `<span class="tag">agent ${a.row.agent_s.toFixed(1)}s</span><span class="tag">gate ${a.row.test_s.toFixed(2)}s</span>` : ""}
            ${a.costUsd > 0 ? `<span class="tag">$${a.costUsd.toFixed(3)}</span>` : ""}
            ${guardBadges}${ssiBadge}${mutBadge}${structBadge}
          </div>
          ${transport.writable && activeWorker(a) ? `<div class="agent-actions">
            <button data-action="kill" class="danger">Kill</button>
            <button data-action="rescue">Rescue</button></div>` : ""}
          ${a.working && a.logTail.length ? `<div class="log-tail">${a.logTail.slice(-2).map(esc).join("<br>")}</div>` : ""}
        </div>`;
    });
    benchesEl.innerHTML = benchesHtml;
    renderQuarantine(model, t);
    renderBlueprint(model);
    renderSemanticEvents(model, t);
    byId("bench-status").textContent = activeCount ? `${activeCount} active` : DATA.dashboard?.running ? DATA.dashboard.stage : "No active workers";

    document.querySelectorAll("[data-agent]").forEach(card => {
      const button = card.querySelector(".inspect-agent");
      button.setAttribute("aria-pressed", String(card.dataset.agent === selectedAgent));
      card.addEventListener("click", e => {
        if (e.target.closest("[data-action], [data-file]")) return;
        selectedAgent = card.dataset.agent;
        render();
      });
    });
    if (focusAgent) {
      const card = Array.from(byId(focusPanel).querySelectorAll("[data-agent]"))
        .find(item => item.dataset.agent === focusAgent);
      const button = card?.querySelectorAll("button")[focusIndex] || card?.querySelector(".inspect-agent");
      button?.focus({preventScroll: true});
    }

    // Inspector
    const insp = byId("inspector");
    const selA = model.agents.find(a => a.agent === selectedAgent) || (model.agents.length === 1 && model.agents[0]);
    const target = activeWorker(selA) ? selA.agent : "";
    if (workerTarget !== target) hint.value = "";
    workerTarget = target;
    byId("worker-label").textContent = target;
    renderControls();
    if (!selA) return setInspector(INSPECTOR_HINT);

    const a = selA, r = a.row;
    const timing = r
      ? `Checkout ${r.checkout_s.toFixed(1)}s · Worker ${r.agent_s.toFixed(1)}s · Queue ${r.queue_s.toFixed(1)}s · Merge ${r.merge_s.toFixed(2)}s · Tests ${r.test_s.toFixed(1)}s · Repair ${r.repair_s.toFixed(1)}s`
      : "in progress";
    const section = (title, lines) => lines.length
      ? `<h3>${title}</h3><pre data-scroll="${esc(a.agent)}-${title}">${esc(lines.join("\n"))}</pre>` : "";
    const semantic = [
      ...a.ssiHazards.map(h => `[${h.t.toFixed(1)}s] SSI (${h.mode} · ${h.reason}): ${h.summary}`),
      ...a.mutations.map(m => `[${m.t.toFixed(1)}s] Mutation (${m.mode}): ${m.kill_rate_pct}% killed (${m.killed} killed, ${m.survived} survived)`),
      ...a.structuralMerges.map(m => `[${m.t.toFixed(1)}s] Structural merge: ${formatStructuralDetail(m)}`),
    ];
    const outcome = a.rejectedAt !== null && a.rejectedAt <= t ? outcomeOf(a) : r?.outcome;
    const commit = blockCommit(a);
    let diff = "";
    if (transport.writable && (!transport.selectable || getRepoForSelectedRun()) && isLanded(a,t) && commit) {
      const d = diffs.get(JSON.stringify([currentRunDir(), commit]));
      diff = `<button id="diff-btn" data-commit="${esc(commit)}" ${d?.loading ? "disabled" : ""}>${d?.loading ? "Loading diff…" : !d ? "View diff" : "Hide diff"}</button>`;
      if (d && !d.loading) diff += `<pre class="diff" data-scroll="${commit}">${d.error ? esc(d.error) : diffHtml(d.text || "(empty diff)")}</pre>`;
    }
    const open = insp.querySelector("details")?.open ? " open" : "";
    setInspector(
      `<strong>${esc(a.agent)}</strong> — ${esc(cleanSummary(a.summary))}<div class="brick-sub">${esc(timing)}</div>` +
      `<div class="tags">${costTag(a)}${dependsTags(a)}${outcome ? esc(outcomeLabel(outcome)) : ""}</div>` +
      `<div class="tags">${a.files.map(fileTag).join("")}</div>` + diff +
      (a.logTail.length ? `<details${open}><summary>Recent log</summary><pre data-scroll="tail">${esc(a.logTail.join("\n"))}</pre></details>` : "") +
      section("Guard verdicts", a.guards.map(g => `[${g.t.toFixed(1)}s] ${g.guard}: ${g.passed ? "PASS" : "REJECT"} ${g.detail}`)) +
      section("Logs", a.logs) + section("Proof and concurrency", semantic)
    );
  }

  byId("scrubber").addEventListener("input", e => {
    if (!DATA) return;
    playing = false;
    byId("play-btn").textContent = "Play";

    currentT = (parseInt(e.target.value, 10) / 1000) * model.wallS;
    render();
  });
  byId("play-btn").addEventListener("click", () => {
    if (!DATA) return;
    playing = !playing;
    if (playing && currentT >= model.wallS - 0.05) currentT = 0;
    byId("play-btn").textContent = playing ? "Pause" : "Play";
  });
  byId("speed-btn").addEventListener("click", () => {
    speed = speed === 1 ? 2 : speed === 2 ? 5 : 1;
    byId("speed-btn").textContent = `${speed}x`;
  });

  let lastFrame = performance.now();
  function tick(now) {
    const dt = (now - lastFrame) / 1000;
    lastFrame = now;
    if (playing && model) {
      currentT = Math.min(model.wallS, (currentT || 0) + dt * speed);
      if (currentT >= model.wallS) {
        playing = false;
        byId("play-btn").textContent = "Play";
      }
      render();
    }
    requestAnimationFrame(tick);
  }
  requestAnimationFrame(tick);

  function selectRun(runDir, refresh = true) {
    if (selectedRunDir !== runDir) {
      revision++;
      selectedRunDir = runDir;
      selectedAgent = currentT = DATA = model = null;
      playing = false;
      byId("play-btn").textContent = "Play";
      pendingConfirm = null;
      workerTarget = hint.value = "";
      toast("");
      diffs.clear();
      render();
    }
    if (refresh) pollLive();
  }
  byId("run-select").onchange = e => selectRun(e.target.value);

  function applySnapshot(next) {
    // Tool results can also describe an action, rather than a run snapshot.
    if (!next || typeof next !== "object" || !("state" in next)) return;
    if (selectedRunDir && next.run_dir !== selectedRunDir) return;
    byId("stale-view").hidden = true;
    if (DATA && JSON.stringify(next) === JSON.stringify(payload)) return;
    // Keep a scrubbed position, but follow the tail while watching a live run.
    if (!model || currentT === null || currentT >= model.wallS - 0.2) currentT = null;
    model = next.state ? buildModel(next.state) : null;
    revision++;
    payload = next;
    selectedRunDir = next.run_dir || "";
    DATA = next.state;
    if (transport.selectable) {
      byId("run-select").hidden = false;
      renderRunSelector();
    }
    render();
  }

  async function pollLive() {
    if (pollInFlight || !transport.interval) return;
    pollInFlight = true;
    const requested = selectedRunDir;
    const ticket = revision;
    try {
      const next = await transport.poll(requested);
      if (ticket === revision) applySnapshot(next);
    } catch {
      if (ticket === revision) byId("stale-view").hidden = false;
    } finally {
      pollInFlight = false;
      if (ticket !== revision && requested !== selectedRunDir && selectedRunDir && !DATA) pollLive();
    }
  }

  function start() {
    if (!transport.initial) pollLive();
    if (transport.interval) setInterval(pollLive, transport.interval);
  }
  if (transport.initial) {
    applySnapshot(transport.initial);
    start();
  }
  return { selectRun, applySnapshot, start };
}
