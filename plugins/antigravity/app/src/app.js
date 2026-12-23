import {
  App,
  applyDocumentTheme,
  applyHostStyleVariables,
} from '@modelcontextprotocol/ext-apps';

// Merge runs a verification step server-side that can outlast the default timeout.
const ACTION_TIMEOUT_MS = 300000;
const app = new App({ name: 'Swarm Blocks', version: __SWARM_BLOCKS_VERSION__ }, {});

function resultText(res) {
  return ((res && res.content) || [])
    .map((c) => (c && c.type === 'text' ? c.text : ''))
    .join('\n')
    .trim();
}

async function callTool(name, args) {
  const res = await app.callServerTool({ name, arguments: args }, { timeout: ACTION_TIMEOUT_MS });
  if (!res || res.isError) throw new Error(resultText(res) || `${name} failed`);
  return res;
}

function applyContext(ctx) {
  if (ctx?.theme) applyDocumentTheme(ctx.theme);
  if (ctx?.styles?.variables) applyHostStyleVariables(ctx.styles.variables);
}

const tools = {
  merge: 'app_merge_run', rollback: 'app_rollback_run', resume: 'swarm_resume',
  worker: 'app_set_worker', kill: 'app_kill_worker', rescue: 'app_rescue_worker',
};
const transport = {
  interval: 1500,
  selectable: true,
  get writable() { return app.getHostCapabilities?.()?.serverTools !== false; },
  async poll(run_dir) {
    if (!this.writable) return;
    const res = await app.callServerTool({ name: 'app_poll_run', arguments: run_dir ? { run_dir } : {} });
    if (!res?.structuredContent || res.isError) throw new Error(resultText(res));
    return res.structuredContent;
  },
  async action(kind, args) {
    const res = await callTool(tools[kind], args);
    const text = resultText(res);
    const data = res.structuredContent || {};
    return {
      message: data.message || text.split('\n')[0],
      rollback_ref: data.rollback_ref || text.match(/Rollback ref: `([^`]+)`/)?.[1],
      run_dir: data.run_dir || text.match(/^Run dir: (.+)$/m)?.[1],
    };
  },
  async diff(args) {
    const res = await callTool('app_block_diff', args);
    return res.structuredContent?.diff ?? resultText(res);
  },
  async openFile(repo, file) {
    // Worker-provided file names are relative paths, never URI components.
    const parts = file.split('/');
    if (!repo.startsWith('/') || parts.some(p => !p || p === '..' || p === '.' || /[\\\0]/.test(p))) return;
    const uri = 'file://' + [...repo.replace(/\/$/, '').split('/'), ...parts].map(encodeURIComponent).join('/');
    await app.request({
      method: 'com.google.antigravity/toggle-aux-pane',
      params: { tabType: 'fileView', uri },
    });
  },
};

// Register before connecting so the initial tool result cannot be missed.
const view = mountBlocks(transport);
app.onhostcontextchanged = applyContext;
app.ontoolinput = ({ arguments: args }) => {
  if (args?.run_dir) view.selectRun(args.run_dir, false);
};
app.ontoolresult = result => view.applySnapshot(result?.structuredContent);
await app.connect();
applyContext(app.getHostContext());
view.start();
