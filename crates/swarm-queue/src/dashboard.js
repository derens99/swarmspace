// The live browser and MCP app share the same evidence, controls and copy.
// Keep elements mounted while polling so a pending selection survives a refresh.
function runOverview(root, saveWorker) {
  root.innerHTML = `
    <div class="run-result">
      <div class="run-heading">
        <svg aria-hidden="true" viewBox="0 0 24 24" width="24" height="24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path id="result-glyph"/></svg>
        <h1 id="run-status" role="status"></h1>
      </div>
      <div id="run-subject"></div>
      <div id="run-facts"></div>
      <div id="run-verdict"></div>
      <ul id="run-guidance" aria-label="Verdict reasons and next steps"></ul>
      <ol id="test-steps" aria-label="Recorded test results"></ol>
      <div id="proof-strip" aria-label="Proof and semantic metrics" hidden></div>
      <details id="surviving-mutants" class="surviving-panel" hidden>
        <summary id="surviving-summary"></summary>
        <ul id="surviving-list" class="surviving-list"></ul>
      </details>
    </div>
    <section id="next-run" aria-label="Autopilot">
      <div class="next-heading">Next Autopilot run</div>
      <form id="worker-form">
        <label for="worker-profile">Worker</label>
        <select id="worker-profile"></select>
        <button id="apply-worker" type="submit">Save</button>
      </form>
      <div id="worker-feedback" role="status"></div>
      <div id="next-title"></div>
      <details id="next-details"><summary>Why this task?</summary><div id="next-evidence"></div><div id="next-check"></div></details>
    </section>
    <section id="run-activity" aria-label="Run activity" hidden></section>
    <section id="collaboration" aria-labelledby="collaboration-title" hidden></section>`;
  const el = id => root.querySelector('#' + id);
  const text = (id, value) => { if (el(id).textContent !== value) el(id).textContent = value; };
  const select = el('worker-profile');
  const apply = el('apply-worker');
  const drawCollaboration = collaborationView(el('collaboration'));
  const drawActivity = activityView(el('run-activity'));
  let settings, key, saving = false, lastChecks, lastProofStrip, lastSurviving, lastProofRun, survivingInitialized = false;
  function enable() {
    select.disabled = saving || !saveWorker || settings?.paused || select.options.length < 2;
    apply.disabled = select.disabled || select.value === settings?.worker;
    apply.hidden = !saveWorker || select.options.length < 2;
  }
  select.addEventListener('change', () => {
    text('worker-feedback', '');
    enable();
  });
  el('worker-form').addEventListener('submit', async event => {
    event.preventDefault();
    if (apply.disabled) return;
    const ticket = key, name = select.value;
    saving = true;
    enable();
    text('worker-feedback', 'Saving…');
    try {
      await saveWorker(name, settings.version);
      if (ticket === key) {
        settings.worker = name;
        text('worker-feedback', 'Saved for future runs on this checkout.');
      }
    } catch (error) {
      if (ticket === key) text('worker-feedback', 'Could not save. ' + error.message);
    } finally {
      saving = false;
      enable();
    }
  });
  return (data, runId) => {
    const d = data?.dashboard;
    root.hidden = !d && !data?.collaboration;
    el('run-status').closest('.run-result').hidden = !d;
    el('next-run').hidden = !d?.autopilot;
    drawCollaboration(data?.collaboration, runId);
    drawActivity(d?.progress, data?.collaboration, runId);
    if (!d) return;
    const dest = d.destination;
    const status = d.running ? d.stage : dest?.description || d.stage;
    const tone = d.running ? 'live' : d.on_target ? 'done' : (dest?.needs_review || d.stage === 'Review required') ? 'review' : 'idle';
    root.dataset.tone = tone;
    el('result-glyph').setAttribute('d', tone === 'done' ? 'M7 12l3 3 7-7' : tone === 'review' ? 'M12 7v6m0 4v.1' : 'M12 6v6l4 2');
    text('run-status', status);
    text('run-subject', d.task || data.summary?.branch || '');
    const facts = [d.pilot ? 'Autopilot' : '', d.worker, d.elapsed_s == null ? '' :
      Math.floor(d.elapsed_s / 60) + 'm ' + String(d.elapsed_s % 60).padStart(2, '0') + 's total'];
    text('run-facts', facts.filter(Boolean).join('   /   '));
    const shared = d.status;
    text('run-verdict', shared ? `Goal verdict · ${shared.goal_verdict}` : '');
    el('run-guidance').replaceChildren(...[...(shared?.goal_verdict_reasons || []), ...(shared?.next_steps || [])].map(item => {
      const li = document.createElement('li');
      li.textContent = item;
      return li;
    }));
    const checks = [['Baseline', d.baseline], ['Change', d.candidate], ['Final', d.final]]
      .filter(([, c]) => c && (c.passed || c.failed));
    const token = JSON.stringify(checks);
    if (lastChecks !== token) {
      el('test-steps').replaceChildren(...checks.map(([label, c]) => {
        const li = document.createElement('li');
        li.textContent = label;
        const result = document.createElement('strong');
        result.textContent = c.failed ? c.failed + ' failed' : c.passed + ' passed';
        if (c.failed) result.className = 'failed';
        li.append(result);
        return li;
      }));
      lastChecks = token;
    }
    const proof = data?.mutation_proof || d.mutation_proof || null;
    const sem = data?.semantic_metrics || d.semantic_metrics || null;
    if (lastProofRun !== runId) {
      lastProofRun = runId;
      survivingInitialized = false;
    }
    const badges = [];
    if (proof) {
      const killed = Number(proof.killed) || 0;
      const timedOut = Number(proof.timed_out) || 0;
      const survived = Number(proof.survived) || 0;
      const effective = killed + timedOut + survived;
      const caught = killed + timedOut;
      const pct = Number(proof.kill_rate_pct) || 0;
      badges.push([`Proof: ${pct}% killed (${caught}/${effective})`, survived > 0 ? 'warn' : 'ok']);
    }
    if (sem) {
      if (sem.ssi_hazards > 0) badges.push([`SSI hazards: ${sem.ssi_hazards}`, 'warn']);
      if (sem.monotone_landings > 0) badges.push([`Monotone: ${sem.monotone_landings}`, 'ok']);
      if (sem.structural_merges > 0) badges.push([`Structural merges: ${sem.structural_merges}`, 'ok']);
    }
    const proofStrip = el('proof-strip');
    proofStrip.hidden = badges.length === 0;
    const badgeToken = JSON.stringify(badges);
    if (lastProofStrip !== badgeToken) {
      proofStrip.replaceChildren(...badges.map(([label, badgeTone]) => {
        const span = document.createElement('span');
        span.className = 'proof-badge ' + badgeTone;
        span.textContent = label;
        return span;
      }));
      lastProofStrip = badgeToken;
    }
    const survivingPanel = el('surviving-mutants');
    const hasSurviving = Boolean(proof && Number(proof.survived) > 0);
    survivingPanel.hidden = !hasSurviving;
    if (hasSurviving) {
      text('surviving-summary', `Surviving Mutants (${proof.survived}) — ${proof.kill_rate_pct}% killed`);
      if (!survivingInitialized) {
        survivingPanel.open = true;
        survivingInitialized = true;
      }
      const survivingItems = Array.isArray(proof.surviving) ? proof.surviving : [];
      const survToken = JSON.stringify([proof.survived, survivingItems]);
      if (lastSurviving !== survToken) {
        const list = el('surviving-list');
        if (survivingItems.length === 0) {
          const li = document.createElement('li');
          li.className = 'surviving-item';
          li.textContent = `${proof.survived} mutant(s) survived.`;
          list.replaceChildren(li);
        } else {
          list.replaceChildren(...survivingItems.map(item => {
            const li = document.createElement('li');
            li.className = 'surviving-item';
            const head = document.createElement('div');
            head.className = 'surviving-head';
            const loc = document.createElement('span');
            loc.className = 'surviving-loc';
            loc.textContent = `${item.file || ''}:${item.line ?? ''}`;
            const diff = document.createElement('span');
            diff.className = 'surviving-diff';
            diff.textContent = `${item.before || ''} -> ${item.after || ''}`;
            head.append(loc, diff);
            if (item.kind) {
              const kind = document.createElement('span');
              kind.className = 'surviving-kind';
              kind.textContent = `[${item.kind}]`;
              head.append(kind);
            }
            li.append(head);
            const orig = String(item.original_line || '').trim();
            const mut = String(item.mutated_line || '').trim();
            if (orig || mut) {
              const code = document.createElement('div');
              code.className = 'surviving-code';
              code.textContent = `- ${orig}\n+ ${mut}`;
              li.append(code);
            }
            return li;
          }));
        }
        lastSurviving = survToken;
      }
    } else {
      survivingInitialized = false;
      lastSurviving = null;
    }
    const config = d.autopilot;
    if (!config) return;
    const newKey = JSON.stringify([runId,config.version]);
    const changed = key !== newKey;
    el('worker-form').hidden = !config.workers;
    if (changed) {
      text('worker-feedback','');
      el('next-details').open = false;
      select.replaceChildren(...(config.workers || []).map(name => new Option(name,name)));
    }
    if (changed || (!saving && select.value === settings?.worker)) select.value = config.worker || '';
    key = newKey;
    settings = {...config};
    enable();
    const choice = config.next;
    const manual = choice && !choice.rule.startsWith('observation-');
    text('next-title', config.error ? 'Check local policy. ' + config.error :
      (manual ? 'Review required. ' : '') + (choice?.title || config.message || 'No pending work'));
    el('next-details').hidden = !choice;
    if (choice) {
      text('next-evidence', choice.evidence.join(' '));
      text('next-check', choice.check);
    }
  };
}

// Both viewers replace the snapshot on poll. Keep filters and keyboard
// targets mounted, and never build markup from collaboration fields.
function collaborationView(root) {
  root.innerHTML = `
    <h2 id="collaboration-title">Collaboration</h2>
    <p id="collaboration-diagnostic" hidden></p>
    <div id="collaboration-content" hidden>
      <p id="collaboration-counts"></p>
      <p id="collaboration-wait-cost"></p>
      <div class="collaboration-grid">
        <div>
          <h3 id="collaboration-tasks-title">Tasks</h3>
          <p id="collaboration-task-limit" hidden></p>
          <ul id="collaboration-tasks" class="collaboration-list collaboration-scroll" aria-labelledby="collaboration-tasks-title" tabindex="0"></ul>
        </div>
        <div>
          <h3 id="collaboration-contracts-title">Agreements</h3>
          <ul id="collaboration-contracts" class="collaboration-list collaboration-scroll" aria-labelledby="collaboration-contracts-title" tabindex="0"></ul>
          <h3 id="collaboration-changes-title">Plan changes</h3>
          <ol id="collaboration-changes" class="collaboration-list collaboration-scroll" aria-labelledby="collaboration-changes-title" tabindex="0"></ol>
          <details id="collaboration-waiting" hidden>
            <summary>Outstanding questions and deferred work</summary>
            <ul id="collaboration-pending" class="collaboration-list collaboration-scroll" aria-label="Pending collaboration" tabindex="0"></ul>
          </details>
        </div>
      </div>
      <h3 id="collaboration-activity" tabindex="-1">Activity</h3>
      <div class="collaboration-filters">
        <label>Task <select id="collaboration-task-filter"><option value="">All tasks</option></select></label>
        <label>Event type <select id="collaboration-kind-filter"><option value="">All events</option></select></label>
        <label>Thread <select id="collaboration-thread-filter"><option value="">All threads</option></select></label>
      </div>
      <p id="collaboration-event-count" role="status"></p>
      <ol id="collaboration-events" class="collaboration-list collaboration-scroll" aria-labelledby="collaboration-activity" tabindex="0"></ol>
    </div>`;

  const el = id => root.querySelector('#collaboration-' + id);
  const taskFilter = el('task-filter');
  const kindFilter = el('kind-filter');
  const threadFilter = el('thread-filter');
  const kinds = {
    question: 'Question', reply: 'Reply', acknowledgement: 'Acknowledgement',
    decision: 'Decision', plan_decision: 'Plan decision', contract: 'Agreement',
  };
  for (const [kind, label] of Object.entries(kinds)) kindFilter.add(new Option(label, kind));
  const make = (tag, content, className) => {
    const node = document.createElement(tag);
    node.textContent = content;
    if (className) node.className = className;
    return node;
  };
  const setText = (id, content) => {
    if (el(id).textContent !== content) el(id).textContent = content;
  };
  const updated = new Map();
  function changed(id, data) {
    const token = JSON.stringify(data);
    if (token === updated.get(id)) return false;
    updated.set(id, token);
    return true;
  }
  function options(select, label, choices) {
    if (!changed(select.id, choices)) return;
    const selected = select.value;
    if (selected && !choices.some(([id]) => id === selected)) {
      choices = [...choices, [selected, 'Outside this snapshot (' + selected + ')']];
    }
    select.replaceChildren(new Option(label, ''), ...choices.map(([id, name]) => new Option(name, id)));
    select.value = selected;
  }
  const seconds = ms => ms == null ? 'unknown' : (ms / 1000).toFixed(1) + ' s';
  const words = value => String(value ?? '').replaceAll('_', ' ');
  let currentRun, events = [], total = 0, names = new Map();
  const name = id => names.get(id) || id || '—';
  const recipients = event => event.recipient_ids || (event.recipient_id ? [event.recipient_id] : []);

  function drawEvents() {
    const task = taskFilter.value, kind = kindFilter.value, thread = threadFilter.value;
    const matches = events.filter(event => (!task || event.task_id === task || recipients(event).includes(task))
      && (!kind || event.kind === kind) && (!thread || String(event.thread_id) === thread));
    setText('event-count', total
      ? `Showing ${matches.length} of ${events.length} recent events (${total} total)`
      : 'No collaboration activity recorded.');
    if (!changed('events', [matches, [...names]])) return;
    el('events').replaceChildren(...matches.map(event => {
      const item = make('li', '');
      const type = Object.hasOwn(kinds, event.kind) ? kinds[event.kind] : 'Event';
      const audience = recipients(event).map(name).join(', ') || '—';
      const head = make('strong', `#${event.id} · ${type} · ${name(event.task_id)} → ${audience}`);
      item.append(head);
      const date = new Date(event.timestamp_ms);
      if (event.timestamp_ms != null && Number.isFinite(date.getTime())) {
        const iso = date.toISOString();
        const time = make('time', iso.replace('T', ' ').replace('Z', ' UTC'));
        time.dateTime = iso;
        item.append(time);
      }
      const details = [
        event.accepted != null ? (event.accepted ? 'Accepted' : 'Rejected') : words(event.action),
        event.contract, event.revision != null ? `revision ${event.revision}` : '',
        event.thread_id != null ? `thread #${event.thread_id}` : '',
        event.message_id != null ? `message #${event.message_id}` : '',
      ].filter(Boolean);
      if (details.length) item.append(make('div', details.join(' · ')));
      if (event.reason) item.append(make('div', event.reason));
      return item;
    }));
  }
  for (const select of [taskFilter, kindFilter, threadFilter]) {
    select.addEventListener('change', drawEvents);
  }

  function activityButton(label, task, thread = '') {
    const button = make('button', label);
    button.type = 'button';
    button.dataset.activity = JSON.stringify([task, thread]);
    button.addEventListener('click', () => {
      taskFilter.value = thread ? '' : task;
      kindFilter.value = '';
      threadFilter.value = thread;
      drawEvents();
      el('activity').focus();
    });
    return button;
  }

  let lastProjection, lastRunId;
  return (projection, runId) => {
    if (projection === lastProjection && runId === lastRunId) return;
    lastProjection = projection;
    lastRunId = runId;
    root.hidden = !projection;
    const available = projection?.state === 'available' && projection.version === 1;
    el('content').hidden = !available;
    el('diagnostic').hidden = !projection || available;
    if (!available) {
      setText('diagnostic', projection?.diagnostic || 'Collaboration details unavailable.');
      return;
    }
    const run = JSON.stringify([runId, projection.lineage]);
    if (run !== currentRun) {
      currentRun = run;
      for (const select of [taskFilter, kindFilter, threadFilter]) select.value = '';
    }
    const tasks = projection.tasks || [];
    names = new Map(tasks.map(task => [task.id, task.name || task.id]));
    const unique = new Map();
    for (const event of projection.events || []) unique.set(event.id, event);
    events = [...unique.values()].sort((a, b) => a.id - b.id).slice(-64);
    total = projection.event_count;

    const taskThreads = new Map(), threads = new Set();
    for (const event of events) {
      if (event.thread_id == null) continue;
      const thread = String(event.thread_id);
      threads.add(thread);
      for (const task of [event.task_id, ...recipients(event)]) {
        if (task) taskThreads.set(task, thread);
      }
    }
    options(taskFilter, 'All tasks', [...names].map(([id, label]) => [id, `${label} (${id})`]));
    options(threadFilter, 'All threads', [...threads].map(id => [id, `Thread #${id}`]));

    const changes = projection.plan_changes || [];
    const changedLinks = new Map(), added = new Map();
    for (const { revision, parked, added_task_id } of changes) {
      if (parked) changedLinks.set(JSON.stringify([parked.task_id, parked.blocker_id]), revision);
      if (added_task_id) added.set(added_task_id, revision);
    }
    const original = projection.original_tasks, discovered = projection.discovered_tasks;
    setText('counts', `Plan revision ${projection.plan_revision} · ${original} original · ${discovered} discovered · ${projection.outstanding_question_count} open questions · ${projection.deferred_count} deferred · ${projection.restarts} restarts`);
    const cost = projection.reported_cost_usd;
    setText('wait-cost', `Prerequisite wait ${seconds(projection.parked_wait_ms)} · Question wait ${seconds(projection.question_wait_ms)} · Reported cost ${cost == null ? 'unknown' : '$' + cost.toFixed(4)}`);
    el('task-limit').hidden = tasks.length === original + discovered;
    setText('task-limit', `Showing ${tasks.length} of ${original + discovered} tasks.`);
    if (changed('tasks', [tasks, [...changedLinks], [...added], [...taskThreads]])) {
      const list = el('tasks');
      const focus = list.contains(document.activeElement) ? document.activeElement.dataset.activity : null;
      list.replaceChildren(...tasks.map(task => {
        const item = make('li', '');
        item.append(activityButton(`${name(task.id)} (${task.id})`, task.id),
          make('span', ` · ${task.origin}${task.outcome ? ' · ' + words(task.outcome) : ''}`));
        const thread = taskThreads.get(task.id);
        if (thread) item.append(activityButton(`Thread #${thread}`, task.id, thread));
        const blockers = new Set(task.blockers);
        const dependencies = new Set([...(task.dependencies || []), ...blockers]);
        if (dependencies.size) {
          const list = make('ul', '', 'collaboration-dependencies');
          for (const dep of dependencies) {
            const revision = changedLinks.get(JSON.stringify([task.id, dep])) ?? added.get(task.id);
            list.append(make('li', `${blockers.has(dep) ? 'Blocked by' : 'Depends on'} ${name(dep)}${revision == null ? '' : ` · added in revision ${revision}`}`,
              revision == null ? '' : 'collaboration-changed'));
          }
          item.append(list);
        }
        if (task.blocker_count > blockers.size) item.append(make('div', `${task.blocker_count} blockers total`));
        return item;
      }));
      if (focus) {
        const replacement = Array.from(list.querySelectorAll('button')).find(button => button.dataset.activity === focus);
        (replacement || taskFilter).focus({ preventScroll: true });
      }
    }
    const contracts = projection.contracts || [];
    if (changed('contracts', [contracts, [...names]])) {
      el('contracts').replaceChildren(...(contracts.length ? contracts.map(contract =>
        make('li', `${contract.name} · ${name(contract.owner_id)} · agreed ${contract.agreed_version || 'none'} · latest ${contract.latest_version ?? 'none'}${contract.pending ? ' pending' : ''}${contract.rejections ? ` · ${contract.rejections} rejections` : ''}`))
        : [make('li', 'No agreements recorded.')]));
    }
    if (changed('changes', [changes, [...names]])) {
      el('changes').replaceChildren(...(changes.length ? changes.map(change => {
        const item = make('li', `Revision ${change.revision} · ${change.reason}`);
        if (change.added_task_id) item.append(make('div', `Discovered ${name(change.added_task_id)}`));
        if (change.parked) {
          const park = change.parked;
          item.append(make('div', `${name(park.task_id)} now depends on ${name(park.blocker_id)} · waited ${seconds(park.waiting_ms)}`,
            'collaboration-changed'));
        }
        return item;
      }) : [make('li', 'No plan changes recorded.')]));
    }
    const waiting = projection.outstanding_questions || [], deferred = projection.deferred_work || [];
    el('waiting').hidden = !waiting.length && !deferred.length;
    if (changed('waiting', [waiting, deferred, [...names]])) {
      el('pending').replaceChildren(
        ...waiting.map(event => make('li', `Question #${event.id} · ${name(event.task_id)} → ${name(event.recipient_id)} · waiting ${seconds(event.waiting_ms)}`)),
        ...deferred.map(event => make('li', `${name(event.task_id)} · ${words(event.action)} · ${event.reason}`)),
      );
    }
    drawEvents();
  };
}

// The coordinator emits only activity categories, never runner text or commands.
function activityView(root) {
  root.innerHTML = `
    <div class="activity-heading"><strong>Run activity</strong><span class="activity-count"></span></div>
    <progress aria-label="Tasks landed"></progress>
    <div class="activity-focus" role="status"></div>
    <div class="activity-next"></div>
    <div class="activity-hold" hidden></div>
    <div class="activity-totals"></div>
    <div class="activity-bar" aria-hidden="true"></div>
    <ul class="activity-key" aria-label="Elapsed time by activity"></ul>
    <details class="activity-note"><summary>How time is counted</summary>
      Elapsed time counts each interval once. Tests take priority over concurrent work,
      then observed worker actions, then waits. Parallel runner time adds active sessions
      together. A runner can be generating output or waiting for its provider.
      Only reported operations identify edits and local tests. Quiet means no new
      progress event for at least a minute. It does not prove a stall.
    </details>
    <ol class="activity-agents" aria-label="Tasks and next steps" tabindex="0"></ol>`;
  const get = cls => root.querySelector('.activity-' + cls);
  const element = (tag, value) => {
    const node = document.createElement(tag);
    node.textContent = value;
    return node;
  };
  function duration(ms) {
    const s = Math.floor(ms / 1000);
    if (ms < 1000) return ms ? '<1s' : '0s';
    if (s < 60) return s + 's';
    const min = Math.floor(s / 60);
    return (min >= 60 ? Math.floor(min / 60) + 'h ' : '') + min % 60 + 'm ' + s % 60 + 's';
  }
  const tint = name => ({
    Testing: '#46a9c4', Editing: '#49b787', 'Worker tools': '#8bba61',
    'Runner · unclassified': '#858ed5', Repair: '#c095e7', Coordination: '#da87ae',
    Setup: '#8896a2', Finalization: '#8896a2', Unclassified: '#8d9197'
  })[name] || '#d6a046';
  const list = get('agents');
  const rows = new Map();
  let previous;
  return (p, collaboration, runId) => {
    root.hidden = !p;
    if (!p) return;
    if (previous !== runId) {
      previous = runId;
      rows.clear();
      list.replaceChildren();
    }
    const total = p.tasks.length;
    const progress = root.querySelector('progress');
    progress.max = total || 1;
    progress.value = p.landed;
    get('count').textContent = p.landed + ' / ' + total + ' landed';
    const focus = get('focus');
    if (focus.textContent !== p.focus) focus.textContent = p.focus;
    const meta = [p.next];
    if (p.live) {
      if (p.check_ms != null) meta.push(duration(p.check_ms) + ' in check');
      meta.push('Last event ' + duration(p.since_progress_ms) + ' ago');
      if (p.memory_limited) meta.push('Memory pressure · target ' + p.workers + ' workers');
    }
    get('next').textContent = meta.join(' · ');
    const pending = (collaboration?.contracts || []).filter(c => c.pending);
    const holds = pending.map(c => 'Awaiting agreement on ' + c.name + ' · owner ' + c.owner_id);
    for (const item of collaboration?.deferred_work || []) holds.push('Decision pending for ' + item.task_id);
    get('hold').hidden = !holds.length;
    get('hold').textContent = holds.join(' / ');
    get('totals').textContent = duration(p.elapsed_ms) + ' elapsed · ' + duration(p.agent_ms) + ' parallel runner time';
    const parts = Object.entries(p.wall).sort((a, b) => b[1] - a[1]);
    get('key').replaceChildren(...parts.map(([name, ms]) => {
      const item = element('li', name + ' ' + duration(ms));
      item.style.borderColor = tint(name);
      return item;
    }));
    get('bar').replaceChildren(...parts.map(([name, ms]) => {
      const segment = element('span', '');
      segment.style.flexGrow = String(ms);
      segment.style.background = tint(name);
      return segment;
    }));
    const deps = new Map((collaboration?.tasks || []).map(t => [t.name, t.blockers || []]));
    const visible = new Set();
    for (const task of p.tasks) {
      visible.add(task.agent);
      if (!rows.has(task.agent)) {
        const item = element('li', '');
        item.innerHTML = '<details><summary><span><b></b><small></small></span><span><strong></strong><small></small></span><span></span></summary><div></div></details>';
        list.append(item);
        rows.set(task.agent, item);
      }
      const row = rows.get(task.agent);
      const [identity, state, next] = row.querySelectorAll('summary > span');
      identity.firstChild.textContent = task.task || task.agent;
      identity.lastChild.textContent = task.agent;
      state.firstChild.textContent = task.phase;
      const stopped = ['Landed','Stopped','Rejected'].includes(task.phase);
      state.lastChild.textContent = stopped ? 'At ' + duration(task.last_ms) :
        duration(task.phase_ms) + ' in phase · ' + (task.stale ? 'quiet ' : 'last event ') + duration(task.quiet_ms) + ' ago';
      const blocked = deps.get(task.task) || [];
      const wait = blocked.length && !stopped ? 'Blocked by ' + blocked.join(', ') : task.waiting;
      next.textContent = (wait ? wait + ' → ' : '') + task.next;
      row.classList.toggle('activity-quiet', task.stale);
      row.querySelector('details > div').textContent = Object.entries(task.times)
        .map(([name, ms]) => name + ' ' + duration(ms)).join(' · ') || 'No measured interval yet';
    }
    for (const [id, row] of rows) if (!visible.has(id)) { row.remove(); rows.delete(id); }
  };
}
