const POLL_MS = __POLL_MS__;
// True only under `swarm viz --serve`; exported files have no API to call.
const __LIVE_SERVE__ = __LIVE_FLAG__;
// Present only under `swarm viz --serve`: every request must carry it.
const authHeaders = extra => Object.assign({ "X-Swarm-Token": (__LIVE_SERVE__ || POLL_MS > 0) ? SWARM_TOKEN : "" }, extra || {});
async function callApi(url, body) {
  const resp = await fetch(url, body === undefined ? { headers: authHeaders() } : {
    method: "POST",
    headers: authHeaders({ "Content-Type": "application/json" }),
    body: JSON.stringify(body),
  });
  const reply = await resp.json();
  if (!resp.ok) throw new Error(reply.error || `HTTP ${resp.status}`);
  return reply;
}

function snapshot(state) {
  return { state, run_dir: state.run_name, running: state.dashboard?.running };
}

mountBlocks({
  initial: snapshot(JSON.parse(document.getElementById("swarm-data").textContent)),
  interval: POLL_MS,
  poll: async () => snapshot(await callApi("/data.json")),
  writable: __LIVE_SERVE__,
  diff: async ({commit}) => (await callApi(`/api/diff?commit=${encodeURIComponent(commit)}`)).diff,
  async action(kind, args) {
    const reply = await callApi(`/api/${kind}`, args);
    if (kind === "merge") reply.message = `Merged at ${reply.merged_tip.slice(0, 8)}`;
    if (kind === "rollback") reply.message = `Rolled back to ${reply.restored_tip.slice(0, 8)}`;
    if (kind === "resume") reply.message = `Resuming ${reply.pending} task(s) in ${reply.run_dir}`;
    return reply;
  },
});
