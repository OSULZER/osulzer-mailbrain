#!/usr/bin/env node
// Takes the README screenshots and the hero's app shot: starts the demo's Vite server, opens each
// view in headless Chrome (dark, 2x) and writes the PNGs to docs/images/.
//
//   node docs/images/hero-source/demo/shoot.mjs            all shots
//   node docs/images/hero-source/demo/shoot.mjs agents     only the shots whose name contains "agents"
//
// Chrome: $CHROME, else the usual install paths on Windows, macOS and Linux.
//
// Chrome is driven over the DevTools protocol instead of `--screenshot`: that mode ignores the
// page's scroll position (the agents shot came out empty), cannot wait for the demo to finish
// clicking and writes a PNG even when the page failed. Here a shot waits for entry.ts to set
// `data-demo-ready`, and a failed view stops the run.
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';

const demoDir = dirname(fileURLToPath(import.meta.url));
const imagesDir = resolve(demoDir, '../..');
let SCALE = 2;

/** name, view (`?view=` of entry.ts), CSS size of the window, output path. */
const SHOTS = [
  { name: 'app-overview', view: 'overview', width: 1100, height: 700, out: join(imagesDir, 'hero-source/app-overview.png') },
  { name: 'screenshot-overview', view: 'overview', width: 1280, height: 800, out: join(imagesDir, 'screenshot-overview.png') },
  { name: 'screenshot-agents', view: 'agents', width: 1280, height: 800, out: join(imagesDir, 'screenshot-agents.png') },
  { name: 'screenshot-writing-style', view: 'style', width: 1280, height: 800, out: join(imagesDir, 'screenshot-writing-style.png') },
  { name: 'screenshot-wizard', view: 'wizard-signin-ok', query: '&accounts=0', width: 1280, height: 800, out: join(imagesDir, 'screenshot-wizard.png') },
];

/** Layout check (not the README shots): every page of the UI in light and dark, `shoot.mjs --check <dir>`. */
const CHECK_VIEWS = [
  ['overview', ''], ['details', ''], ['activity', ''], ['activity-write', ''], ['agents', ''], ['agents-empty', ''], ['update', '&update=1'], ['dev', '&dev=1'],
  ['wizard-language', '&accounts=0'], ['wizard-provider', '&accounts=0'], ['wizard-signin', '&accounts=0'],
  ['wizard-index', '&accounts=0'], ['wizard-agent', '&accounts=0'], ['add-account', ''],
  ...['language', 'startup', 'updates', 'attachments', 'instructions', 'llm', 'accounts',
    '1-connection', '1-rights', '1-signatures', '1-folders', '1-instructions', '1-style', '1-keyword']
    .map((id) => [`settings-${id}`, '']),
];

function findChrome() {
  const candidates = [
    process.env.CHROME,
    'C:/Program Files/Google/Chrome/Application/chrome.exe',
    'C:/Program Files (x86)/Google/Chrome/Application/chrome.exe',
    'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    '/usr/bin/google-chrome',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ].filter(Boolean);
  const found = candidates.find((p) => existsSync(p));
  if (!found) throw new Error('Chrome not found; set CHROME to its path.');
  return found;
}

/** Starts headless Chrome and resolves with the process and its DevTools websocket URL. */
function launch(chrome, profile) {
  const child = spawn(chrome, [
    '--headless=new',
    '--hide-scrollbars',
    '--disable-gpu',
    '--no-first-run',
    '--no-default-browser-check',
    `--user-data-dir=${profile}`,
    // Dark also without the emulation below (Chrome's own switches for it).
    '--force-dark-mode',
    '--blink-settings=preferredColorScheme=0',
    '--remote-debugging-port=0',
    'about:blank',
  ], { stdio: ['ignore', 'ignore', 'pipe'] });
  return new Promise((res, rej) => {
    let err = '';
    child.stderr.on('data', (d) => {
      err += d;
      const m = /DevTools listening on (ws:\/\/\S+)/.exec(err);
      if (m) res({ child, browserWs: m[1] });
    });
    child.on('error', rej);
    child.on('exit', (code) => rej(new Error(`Chrome exited with ${code}\n${err}`)));
  });
}

/** A minimal DevTools client over one websocket, with flat sessions. */
async function connect(url) {
  const ws = new WebSocket(url);
  await new Promise((res, rej) => {
    ws.onopen = res;
    ws.onerror = () => rej(new Error(`cannot connect to ${url}`));
  });
  let id = 0;
  const pending = new Map();
  ws.onmessage = (ev) => {
    const msg = JSON.parse(ev.data);
    const p = pending.get(msg.id);
    if (!p) return;
    pending.delete(msg.id);
    if (msg.error) p.rej(new Error(`${p.method}: ${msg.error.message}`));
    else p.res(msg.result);
  };
  const send = (method, params = {}, sessionId) => new Promise((res, rej) => {
    const n = ++id;
    pending.set(n, { res, rej, method });
    ws.send(JSON.stringify({ id: n, method, params, sessionId }));
  });
  return { send, close: () => ws.close() };
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function shoot(cdp, baseUrl, shot) {
  const { targetId } = await cdp.send('Target.createTarget', { url: 'about:blank' });
  const { sessionId } = await cdp.send('Target.attachToTarget', { targetId, flatten: true });
  const send = (method, params) => cdp.send(method, params, sessionId);
  try {
    await send('Emulation.setDeviceMetricsOverride', {
      width: shot.width, height: shot.height, deviceScaleFactor: SCALE, mobile: false,
    });
    await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: shot.scheme ?? 'dark' }] });
    await send('Page.enable');
    await send('Page.navigate', { url: `${baseUrl}?view=${shot.view}${shot.query ?? ''}` });

    const evaluate = async (expression) =>
      (await send('Runtime.evaluate', { expression, returnByValue: true })).result.value;
    const started = Date.now();
    while ((await evaluate('document.documentElement.dataset.demoReady')) !== 'true') {
      if (Date.now() - started > 15_000) throw new Error(`${shot.name}: the demo did not get ready`);
      await sleep(100);
    }
    const failed = await evaluate("document.body.innerText.includes('DEMO FAILED') ? document.body.innerText : ''");
    if (failed) throw new Error(`${shot.name}: ${failed.slice(0, 300)}`);
    // Let fonts, the progress bars and the last layout settle.
    await evaluate('document.fonts.ready.then(() => true)');
    await sleep(300);

    const { data } = await send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(shot.out, Buffer.from(data, 'base64'));
    console.log(`${shot.name}: ${shot.out}`);
  } finally {
    await cdp.send('Target.closeTarget', { targetId });
  }
}

/** German shots (`--lang de --out <dir>`): German UI and data, named for the German web pages. */
const SHOTS_DE = [
  { name: '01-uebersicht', view: 'overview' },
  { name: '02-agents', view: 'agents' },
  { name: '03-schreibstil', view: 'style' },
  { name: '04-assistent', view: 'wizard-signin-ok', query: '&accounts=0' },
  { name: '05-aktivitaet', view: 'activity-write' },
  { name: '06-rechte', view: 'settings-1-rights' },
];

/** Takes `--name value` out of argv and returns the value (or null). */
function option(name) {
  const i = process.argv.indexOf(name);
  if (i < 0) return null;
  const [, value] = process.argv.splice(i, 2);
  if (!value) throw new Error(`${name} needs a value`);
  return value;
}

const lang = option('--lang');
const outDir = option('--out');
const checkMode = process.argv[2] === '--check';
const filter = checkMode ? process.argv[4] : process.argv[2];
if (lang !== null && lang !== 'de') throw new Error(`--lang: only "de" is known (English is the default)`);
if (lang === 'de' && !checkMode) {
  if (!outDir) throw new Error('--lang de needs --out <dir> (the German shots do not replace docs/images)');
  mkdirSync(resolve(outDir), { recursive: true });
  SHOTS.length = 0;
  for (const s of SHOTS_DE) SHOTS.push({ ...s, width: 1280, height: 800, out: join(resolve(outDir), `${s.name}.png`) });
}
if (checkMode) {
  SCALE = 1;
  const dir = resolve(process.argv[3]);
  mkdirSync(dir, { recursive: true });
  SHOTS.length = 0;
  for (const scheme of ['light', 'dark']) {
    for (const [view, query] of CHECK_VIEWS) {
      SHOTS.push({ name: `${view}-${scheme}`, view, query, scheme, width: 1100, height: view === 'details' ? 1500 : 760, out: join(dir, `${view}-${scheme}.png`) });
    }
  }
}
if (lang === 'de') for (const s of SHOTS) s.query = `${s.query ?? ''}&lang=de`;
const chrome = findChrome();
const server = await createServer({ configFile: join(demoDir, 'vite.config.ts') });
await server.listen();
// A fresh profile: no cache or stored state from an earlier run.
const profile = mkdtempSync(join(tmpdir(), 'mailbrain-demo-'));
const { child, browserWs } = await launch(chrome, profile);
let cdp;
try {
  cdp = await connect(browserWs);
  const baseUrl = server.resolvedUrls.local[0];
  for (const shot of SHOTS.filter((s) => !filter || s.name.includes(filter))) {
    await shoot(cdp, baseUrl, shot);
  }
} finally {
  cdp?.close();
  child.kill();
  await server.close();
  await sleep(500);
  rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
}
