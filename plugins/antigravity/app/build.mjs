import fs from 'node:fs';
import path from 'node:path';

const sdkPath = path.resolve(
  'node_modules/@modelcontextprotocol/ext-apps/dist/src/app-with-deps.js',
);
const sdkRaw = fs.readFileSync(sdkPath, 'utf8');
const exportIdx = sdkRaw.lastIndexOf('export{');
if (exportIdx === -1) {
  throw new Error('Could not find export block in app-with-deps.js');
}
const sdkBody = sdkRaw.slice(0, exportIdx);
const exportClause = sdkRaw.slice(exportIdx + 'export{'.length).replace(/};\s*$/, '');
const returnPairs = exportClause
  .split(',')
  .map((entry) => entry.trim())
  .filter(Boolean)
  .map((entry) => {
    const m = entry.match(/^(\S+)\s+as\s+(\S+)$/);
    return m ? `${m[2]}:${m[1]}` : `${entry}:${entry}`;
  })
  .join(',');

const sdkWrapped = `const __MCP_EXT_APPS__ = (() => {\n${sdkBody}\nreturn {${returnPairs}};\n})();\n`;

const appSrc = fs.readFileSync('src/app.js', 'utf8').replace('__SWARM_BLOCKS_VERSION__', JSON.stringify(JSON.parse(fs.readFileSync('package.json', 'utf8')).version));
const appInlined = appSrc.replace(
  /import\s*\{([\s\S]*?)\}\s*from\s*['"]@modelcontextprotocol\/ext-apps['"];?/,
  'const {$1} = __MCP_EXT_APPS__;',
);

const shared = name => fs.readFileSync(path.resolve('../../../crates/swarm-queue/src',name),'utf8');
const combinedJs = [sdkWrapped, shared('dashboard.js'), shared('blocks.js'), appInlined].join('\n');
const template = fs.readFileSync('src/index.html', 'utf8');
const html = template
  .replace('__BLOCKS_CSS__', () => shared('blocks.css'))
  .replace('__OVERVIEW_CSS__', () => shared('dashboard.css'))
  .replace('__BLOCKS_HTML__', () => shared('blocks.html'))
  .replace('/*__BUNDLE_JS__*/', () => combinedJs);

fs.mkdirSync('dist', { recursive: true });
const outPath = path.resolve('dist/blocks-app.html');
fs.writeFileSync(outPath, html, 'utf8');
console.log(`Built ${outPath} (${html.length} bytes)`);
