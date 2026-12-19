#!/usr/bin/env node
/**
 * Walk the hub → NEXUS pathway in a real (headless) browser and screenshot
 * every step. Against a live pair, so each run does real scans:
 *
 *   HUB=http://127.0.0.1:8891 NEXUS=http://127.0.0.1:8892 \
 *   OUT=/tmp/qalarc-iso/shots node scripts/ui_pathway_shots.mjs
 *
 * Steps: hub case form → live scan → ranked findings → "Open in NEXUS"
 * (the real popup) → the case opens on its graph → name-first handoff → the
 * investigation runs → person / handle / profile inspected → handle-first
 * handoff → batch intake. Exit 0 when every step landed.
 *
 * RESUME=1 skips the hub half: it reopens the newest case per subject (NAME,
 * NAME_ONLY, HANDLE_ONLY) and continues from the investigations on.
 */
import { spawn } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';

const HUB = (process.env.HUB ?? 'http://127.0.0.1:8891').replace(/\/+$/, '');
const NEXUS = (process.env.NEXUS ?? 'http://127.0.0.1:8892').replace(/\/+$/, '');
const OUT = process.env.OUT ?? '/tmp/qalarc-iso/shots';
const NEXUS_TOKEN = process.env.NEXUS_TOKEN ?? '';
const NAME = process.env.NAME ?? 'Linus Torvalds';       // hub scan + named handoff
const HANDLE = process.env.HANDLE ?? 'torvalds';
const NAME_ONLY = process.env.NAME_ONLY ?? 'Brendan Eich'; // name-first handoff
const HANDLE_ONLY = process.env.HANDLE_ONLY ?? 'sindresorhus'; // handle-first handoff
const SCAN_TIMEOUT_MS = Number(process.env.SCAN_TIMEOUT_MS ?? 8 * 60_000);
const TASK_TIMEOUT_MS = Number(process.env.TASK_TIMEOUT_MS ?? 20 * 60_000);
// RESUME=1 → skip the hub half and continue at step 6 on the newest case per
// subject (the three NAME/HANDLE constants below pick them)
const RESUME = process.env.RESUME === '1';
mkdirSync(OUT, { recursive: true });

const results = [];
function step(name, cond, detail = '') {
  results.push({ name, ok: !!cond });
  console.log(`${cond ? '✓' : '✗'} ${name}${detail ? `  — ${detail}` : ''}`);
  if (!cond) throw new Error(`step failed: ${name} ${detail}`);
}

// ---------------------------------------------------------------- chromium
/** A free loopback port, from the OS. (A guessed range can collide with
 *  another session's headless browser on the same machine — and this script
 *  would then drive that one.) */
async function freePort() {
  const srv = createServer();
  await new Promise((res, rej) => { srv.once('error', rej); srv.listen(0, '127.0.0.1', res); });
  const { port } = srv.address();
  await new Promise((res) => srv.close(res));
  return port;
}
const CDP_PORT = await freePort();
const profile = mkdtempSync(join(tmpdir(), 'qalarc-shots-chrome-'));
const chrome = spawn('/usr/bin/chromium', [
  '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
  '--remote-allow-origins=*', `--remote-debugging-port=${CDP_PORT}`,
  `--user-data-dir=${profile}`, '--window-size=1440,900', 'about:blank',
], { stdio: ['ignore', 'ignore', 'pipe'], detached: true });
chrome.stderr.on('data', () => {});
chrome.unref();
// detached → it outlives this process unless killed, however this script ends
process.on('exit', () => { try { process.kill(-chrome.pid, 'SIGKILL'); } catch { /* gone */ } });

async function waitPort(port, ms = 15000) {
  const t0 = Date.now();
  for (;;) {
    try {
      const r = await fetch(`http://127.0.0.1:${port}/json/version`);
      if (r.ok && (await r.json()).webSocketDebuggerUrl) return;
    } catch { /* not up yet */ }
    if (Date.now() - t0 > ms) throw new Error(`chromium port ${port} never came up`);
    await sleep(200);
  }
}
const targets = async () => (await fetch(`http://127.0.0.1:${CDP_PORT}/json/list`)).json();

// -------------------------------------------------------------------- tab
const attached = new Set();
class Tab {
  constructor(ws) {
    this.ws = ws;
    this.id = 0;
    this.pending = new Map();
    this.errors = [];
    ws.onmessage = (m) => {
      const msg = JSON.parse(String(m.data));
      if (msg.method === 'Runtime.exceptionThrown') {
        this.errors.push(msg.params?.exceptionDetails?.exception?.description ?? msg.params?.exceptionDetails?.text ?? 'exception');
      }
      if (msg.id && this.pending.has(msg.id)) {
        const p = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) p.reject(new Error(msg.error.message)); else p.resolve(msg.result);
      }
    };
  }
  static async attach(t) {
    attached.add(t.id);
    const ws = new WebSocket(t.webSocketDebuggerUrl);
    await new Promise((res, rej) => { ws.onopen = res; ws.onerror = () => rej(new Error('ws error')); });
    const tab = new Tab(ws);
    await tab.send('Page.enable');
    await tab.send('Runtime.enable');
    // every tab the same viewport (a tab opened over CDP does not inherit the
    // window size), so screenshots line up
    await tab.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    return tab;
  }
  static async first() {
    await waitPort(CDP_PORT);
    const list = await targets();
    const page = list.find((t) => t.type === 'page');
    if (!page) throw new Error('no page target');
    return Tab.attach(page);
  }
  static async newTab() {
    await waitPort(CDP_PORT);
    const t = await (await fetch(`http://127.0.0.1:${CDP_PORT}/json/new?about:blank`, { method: 'PUT' })).json();
    return Tab.attach(t);
  }
  send(method, params = {}) {
    return new Promise((resolve, reject) => {
      const id = ++this.id;
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }
  async evaljs(expression) {
    const r = await this.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    if (r.exceptionDetails) {
      throw new Error(`page eval failed: ${r.exceptionDetails.exception?.description ?? r.exceptionDetails.text}\n> ${expression.slice(0, 240)}`);
    }
    return r.result.value;
  }
  /** Evaluate a statement whose result is a live object (a cytoscape instance
   *  cannot be serialised) — checks for a page exception, returns nothing. */
  async run(expression) {
    const r = await this.send('Runtime.evaluate', { expression, awaitPromise: true });
    if (r.exceptionDetails) {
      throw new Error(`page eval failed: ${r.exceptionDetails.exception?.description ?? r.exceptionDetails.text}\n> ${expression.slice(0, 240)}`);
    }
  }
  /** Snap fade/slide effects to their end state. A tab that is not in the
   *  foreground gets no animation frames, so a modal backdrop can sit frozen
   *  half-way through its fade-in when the screenshot is taken. */
  async freezeVisuals() {
    await this.run(`(() => {
      if (!document.getElementById('shots-no-transition')) {
        const s = document.createElement('style');
        s.id = 'shots-no-transition';
        s.textContent = '*,*::before,*::after{transition:none!important;animation-duration:0s!important}';
        document.head.appendChild(s);
      }
      document.querySelectorAll('.modal-backdrop').forEach((b) => b.classList.add('in'));
      return true;
    })()`);
  }
  async goto(url) {
    await this.send('Page.navigate', { url });
    await this.waitFor('document.readyState === "complete"', `load ${url}`, 30000);
  }
  async waitFor(expr, label = expr, ms = 10000, onTick = null) {
    const t0 = Date.now();
    for (;;) {
      let v = false;
      try { v = await this.evaljs(expr); } catch { /* page mid-transition */ }
      if (v) return v;
      if (Date.now() - t0 > ms) throw new Error(`timeout: ${label}`);
      if (onTick) onTick(Date.now() - t0);
      await sleep(400);
    }
  }
  /** fullPage → the whole document (the hub's long pages); otherwise the
   *  viewport as it stands. A viewport shot must not use
   *  captureBeyondViewport: it skips a canvas that was just resized (the graph
   *  came out blank in every shot taken right after a click). */
  async shot(file, fullPage = true) {
    let extra = {};
    if (fullPage) {
      const m = await this.send('Page.getLayoutMetrics');
      const size = m.cssContentSize ?? m.contentSize;
      extra = { captureBeyondViewport: true, clip: { x: 0, y: 0, width: Math.ceil(size.width), height: Math.min(7000, Math.ceil(size.height)), scale: 1 } };
    }
    const r = await this.send('Page.captureScreenshot', { format: 'png', ...extra });
    writeFileSync(join(OUT, file), Buffer.from(r.data, 'base64'));
    console.log(`  📷 ${join(OUT, file)}`);
  }
}

/** The tab a `window.open` from `from` produced, by URL predicate. */
async function waitPopup(match, ms = 20000) {
  const t0 = Date.now();
  for (;;) {
    const t = (await targets()).find((x) => x.type === 'page' && !attached.has(x.id) && match(x.url));
    if (t) {
      await sleep(500); // let the navigation start before attaching
      return Tab.attach(t);
    }
    if (Date.now() - t0 > ms) throw new Error('popup was not opened');
    await sleep(200);
  }
}

// --------------------------------------------------------------- actions
const setVal = (tab, sel, value) => tab.evaljs(`(() => {
  const el = document.querySelector(${JSON.stringify(sel)});
  if (!el) throw new Error('missing ${sel}');
  el.value = ${JSON.stringify(value)};
  el.dispatchEvent(new Event('input', { bubbles: true }));
  el.dispatchEvent(new Event('change', { bubbles: true }));
  return true;
})()`);

async function mouse(tab, x, y) {
  for (const type of ['mouseMoved', 'mousePressed', 'mouseReleased']) {
    await tab.send('Input.dispatchMouseEvent', { type, x: Math.round(x), y: Math.round(y), button: 'left', clickCount: 1 });
    await sleep(60);
  }
}
/** A real pointer click on an element (buttons respond to trusted clicks). */
async function click(tab, sel) {
  const p = await tab.evaljs(`(() => {
    const el = document.querySelector(${JSON.stringify(sel)});
    if (!el) throw new Error('missing ${sel}');
    el.scrollIntoView({ block: 'center' });
    const r = el.getBoundingClientRect();
    return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
  })()`);
  await sleep(250);
  await mouse(tab, p.x, p.y);
}
/** A real pointer click on a graph node, by label (cytoscape only trusts real
 *  taps). The layout may still be moving after a task lands, so the node has
 *  to hold still before the click — and the click is verified, then retried. */
async function clickNode(tab, label) {
  const position = `(() => {
    const cy = window.__nexus.graph.cy;
    const n = cy.nodes().filter((x) => (x.data('label') ?? '') === ${JSON.stringify(label)});
    if (!n.length) throw new Error('no node labelled ${JSON.stringify(label)}');
    const r = n[0].renderedPosition();
    const c = cy.container().getBoundingClientRect();
    return { x: c.left + r.x, y: c.top + r.y };
  })()`;
  const isSelected = `window.__nexus.graph.cy.nodes(':selected').some((n) => (n.data('label') ?? '') === ${JSON.stringify(label)})`;
  for (let attempt = 0; attempt < 4; attempt++) {
    await tab.run('window.__nexus.graph.cy.fit(undefined, 80)');
    let last = null;
    for (let i = 0; i < 25; i++) {
      const p = await tab.evaljs(position);
      if (last && Math.hypot(p.x - last.x, p.y - last.y) < 0.5) break;
      last = p;
      await sleep(300);
    }
    await mouse(tab, last.x, last.y);
    await sleep(700);
    if (await tab.evaljs(isSelected)) return;
  }
  throw new Error(`could not select the node ${JSON.stringify(label)}`);
}

const caseIdOf = (tab) => tab.evaljs('window.__nexus.state.caseId');
const caseNameOf = (tab) => tab.evaljs('document.querySelector(".case-name-top")?.textContent ?? ""');

/** Open a case by its deep link (the hub's handoff URL) and wait for its graph. */
async function openCase(tab, caseId) {
  await tab.goto(`${NEXUS}/?case=${caseId}`);
  await tab.waitFor('window.__nexus.state.graph && window.__nexus.state.graph.nodes.length >= 1', 'graph loaded', 30000);
  await sleep(1500);
}

/** Wait until every task on the case has finished (logging progress). */
async function waitTasks(tab, caseId, label, ms = TASK_TIMEOUT_MS) {
  let lastLog = 0;
  await tab.waitFor(
    `fetch('/api/tasks?case_id=${caseId}').then((r) => r.json()).then((d) => d.tasks.length > 0 && d.tasks.every((t) => t.status === 'done' || t.status === 'error'))`,
    label, ms,
    (elapsed) => {
      if (elapsed - lastLog < 15000) return;
      lastLog = elapsed;
      void tab.evaljs(`fetch('/api/tasks?case_id=${caseId}').then((r) => r.json()).then((d) => d.tasks.map((t) => t.status + ':' + t.kind).join(' '))`)
        .then((s) => console.log(`  … ${label} — ${s}`)).catch(() => {});
    },
  );
  return tab.evaljs(`fetch('/api/tasks?case_id=${caseId}').then((r) => r.json()).then((d) => d.tasks.map((t) => ({ kind: t.kind, status: t.status, summary: t.summary })))`);
}

const graphShape = (tab) => tab.evaljs(`(() => {
  const g = window.__nexus.state.graph; if (!g) return null;
  const c = {}; for (const n of g.nodes) c[n.etype] = (c[n.etype] ?? 0) + 1;
  const r = {}; for (const e of g.edges) r[e.rel] = (r[e.rel] ?? 0) + 1;
  return { nodes: g.nodes.length, edges: g.edges.length, etypes: c, rels: r };
})()`);

// ------------------------------------------------------------------- run
let exit = 0;
try {
  const hub = await Tab.first();
  let nx; let n2; let n3; let cid2; let cid3;   // the three NEXUS tabs
  if (RESUME) {
    // A previous run already created the cases (a later step failed, or a
    // quota ran out mid-run): pick the newest case per subject, open the
    // three of them, and continue at step 6.
    const cases = (await (await fetch(`${NEXUS}/api/cases`)).json()).cases ?? [];
    const newest = (name) => cases.filter((c) => c.name === name).map((c) => c.id).pop();
    const ids = [newest(NAME), newest(NAME_ONLY), newest(HANDLE_ONLY)];
    if (ids.some((id) => !id)) throw new Error(`resume: no case named ${NAME} / ${NAME_ONLY} / ${HANDLE_ONLY} on ${NEXUS}`);
    [nx, n2, n3] = [await Tab.newTab(), await Tab.newTab(), await Tab.newTab()];
    await Promise.all([openCase(nx, ids[0]), openCase(n2, ids[1]), openCase(n3, ids[2])]);
    cid2 = ids[1];
    cid3 = ids[2];
  } else {
    await hub.goto(`${HUB}/`);
    await hub.evaljs(`localStorage.clear(); localStorage.setItem('osint_nexus_url', ${JSON.stringify(NEXUS)}); localStorage.setItem('osint_nexus_api', ${JSON.stringify(NEXUS)}); ${NEXUS_TOKEN ? `localStorage.setItem('osint_nexus_token', ${JSON.stringify(NEXUS_TOKEN)});` : ''} true`);
    await hub.goto(`${HUB}/`);
    await hub.waitFor('document.querySelector("#caseScan") && !document.querySelector("#caseScan").disabled', 'hub online', 20000);
    const pill = await hub.evaljs('document.querySelector("#apiPillText").textContent');
    step('hub page loads against its API', true, `pill: ${pill}`);
    await hub.shot('01-hub-case-form.png');

    // 1 ── a named case: live scan, ranked findings
    await setVal(hub, '#caseName', NAME);
    await setVal(hub, '#caseUsername', HANDLE);
    await click(hub, '#caseScan');
    await hub.waitFor('!document.querySelector("#jobView").hidden', 'job view');
    await sleep(6000);
    await hub.shot('02-hub-scan-running.png');
    await hub.waitFor('!document.querySelector("#nexusSend").disabled', 'hub job finished', SCAN_TIMEOUT_MS);
    // the hub fetches the top hit pages right after the scan closes — wait for
    // those verdicts so the ranked list shows what the pages themselves said
    // (the page's script is closed over; read its state off the DOM)
    await hub.waitFor('!String(document.querySelector(".rank-sum")?.textContent ?? "").includes("checking")', 'hub page check', 90000);
    await sleep(1200);
    const ranked = await hub.evaljs(`({
      summary: document.querySelector('.rank-sum')?.textContent ?? '',
      rows: document.querySelectorAll('.rank-list .rank-item').length,
      filtered: document.querySelector('.rank-filtered summary')?.textContent ?? '',
      live: Number((document.querySelector('.rank-sum')?.textContent.match(/(\\d+) pages? confirmed live/) || [])[1] || 0),
      chips: [...document.querySelectorAll('.ev .ev-tier')].filter((s) => /page live|gone|blocked|unreached|page loads/.test(s.textContent)).map((s) => s.textContent),
      gone: [...document.querySelectorAll('.rank-list .rank-item')].filter((li) => /gone/.test(li.textContent)).map((li) => li.querySelector('.rank-site').textContent),
      top: [...document.querySelectorAll('.rank-list .rank-item')].slice(0, 6).map((li) => li.querySelector('.rank-site').textContent + ' ' + (li.querySelector('.rank-tools')?.textContent ?? '') + ' ' + (li.querySelector('.rank-why')?.textContent ?? '')),
    })`);
    console.log('  ranked findings:', JSON.stringify(ranked));
    step('hub ranks the findings', ranked.rows > 0, ranked.summary);
    step('the hub checked the hit pages itself', ranked.live > 0 && ranked.chips.length >= ranked.live, `${ranked.live} confirmed live · ${ranked.chips.length} page chips on the evidence rows`);
    // the ranked panel is below the job header — bring it to the top of the
    // view (minus the sticky site bar)
    await hub.run('document.querySelector(".rank")?.scrollIntoView({ block: "start" }); window.scrollBy(0, -100); true');
    await sleep(600);
    await hub.shot('03-hub-ranked-findings.png', false);

    // 2 ── the real handoff: a popup opens the new NEXUS case. The click first
    // waits for the hub's page check (≤25 s) so the snapshot carries its verdicts.
    const nexusTabPromise = waitPopup((u) => u.startsWith(NEXUS), 90000);
    await click(hub, '#nexusSend');
    nx = await nexusTabPromise;
    await nx.waitFor('document.readyState === "complete" && !!document.querySelector(".case-name-top")', 'nexus shell', 30000);
    await nx.waitFor(`(document.querySelector('.case-name-top')?.textContent ?? '').includes(${JSON.stringify(NAME)})`, 'nexus opened the handed-off case', 30000);
    const url = await nx.evaljs('location.href');
    step('"Open in NEXUS" opens the new case in a new tab', url.startsWith(NEXUS), url);
    await nx.waitFor('window.__nexus.state.graph && window.__nexus.state.graph.nodes.length > 1', 'graph loaded', 30000);
    await sleep(1500);
    const shape = await graphShape(nx);
    console.log('  graph after handoff:', JSON.stringify(shape));
    step('profiles land as nodes linked to the subject', shape.etypes.social_profile > 0, `${shape.nodes} nodes`);
    await nx.shot('04-nexus-case-from-hub.png', false);

    // 3 ── inspect what came through: the handle, then one profile
    await nx.run('window.__nexus.graph.cy.fit(undefined, 80)');
    await clickNode(nx, HANDLE);
    await sleep(800);
    await nx.shot('05-nexus-handle-inspector.png', false);
    const profileLabel = await nx.evaljs(`(window.__nexus.state.graph.nodes.find((n) => n.etype === 'social_profile' && /github/.test(String(n.data?.url ?? ''))) ?? window.__nexus.state.graph.nodes.find((n) => n.etype === 'social_profile'))?.label ?? ''`);
    if (profileLabel) {
      await clickNode(nx, profileLabel);
      await sleep(800);
      await nx.shot('06-nexus-profile-inspector.png', false);
      step('an account node opens as a profile card', await nx.evaljs('!!document.querySelector(".profile-field")'), profileLabel);
    }

    // 4 ── name-first: the hub sends a name alone
    await click(hub, '#jobBack');
    await hub.waitFor('!document.querySelector("#panel-case").hidden', 'back to the form');
    await setVal(hub, '#caseUsername', '');
    await setVal(hub, '#caseName', NAME_ONLY);
    const pop2 = waitPopup((u) => u.startsWith(NEXUS), 60000);
    await click(hub, '#caseNexus');
    n2 = await pop2;
    await n2.waitFor(`(document.querySelector('.case-name-top')?.textContent ?? '').includes(${JSON.stringify(NAME_ONLY)})`, 'name-first case opened', 30000);
    await n2.waitFor('window.__nexus.state.graph && window.__nexus.state.graph.nodes.length >= 1', 'person on the graph', 30000);
    cid2 = await caseIdOf(n2);
    const tasksEarly = await n2.evaljs(`fetch('/api/tasks?case_id=${cid2}').then((r) => r.json()).then((d) => d.tasks.map((t) => t.kind).join(','))`);
    step('a name alone becomes a person and queues the investigation', tasksEarly.includes('investigate'), `tasks: ${tasksEarly}`);
    await n2.shot('07-nexus-name-first-opened.png', false);

    // 5 ── handle-first: the hub sends a lone handle
    await setVal(hub, '#caseName', '');
    await setVal(hub, '#caseUsername', HANDLE_ONLY);
    const pop3 = waitPopup((u) => u.startsWith(NEXUS), 60000);
    await click(hub, '#caseNexus');
    n3 = await pop3;
    await n3.waitFor(`(document.querySelector('.case-name-top')?.textContent ?? '').includes(${JSON.stringify(HANDLE_ONLY)})`, 'handle-first case opened', 30000);
    await n3.waitFor('window.__nexus.state.graph && window.__nexus.state.graph.nodes.length >= 1', 'handle on the graph', 30000);
    cid3 = await caseIdOf(n3);
    const tasks3 = await n3.evaljs(`fetch('/api/tasks?case_id=${cid3}').then((r) => r.json()).then((d) => d.tasks.map((t) => t.kind).join(','))`);
    step('a lone handle goes handle-first (find the name)', tasks3.includes('link_names'), `tasks: ${tasks3}`);
    await n3.shot('08-nexus-handle-first-opened.png', false);
  } // !RESUME

  // 6 ── let both investigations run to the end
  const t2 = await waitTasks(n2, cid2, 'name-first investigation');
  console.log('  name-first tasks:', JSON.stringify(t2));
  const s2 = await graphShape(n2);
  console.log('  name-first graph:', JSON.stringify(s2));
  step('name-first: the person ends up connected to found accounts', s2.rels.has_profile > 0 && (s2.rels.uses ?? 0) > 0, `${s2.nodes} nodes · ${s2.edges} edges`);
  await n2.run('window.__nexus.refreshStoplights()');
  await sleep(1200);
  await n2.shot('09-nexus-name-first-graph.png', false);
  await clickNode(n2, NAME_ONLY);
  await sleep(1000);
  // bring the ranking into view — the inspector opens scrolled to the top
  await n2.run('[...document.querySelectorAll(".field")].find((f) => f.textContent.includes("identity confidence"))?.scrollIntoView({ block: "center" })');
  await sleep(1200);
  const idBox = await n2.evaljs('[...document.querySelectorAll(".field")].map((f) => f.textContent.slice(0, 80)).find((t) => t.includes("identity confidence")) ?? ""');
  step('person inspector shows the identity ranking', idBox.length > 0, idBox.slice(0, 120));
  await n2.shot('10-nexus-person-identity.png', false);

  const t3 = await waitTasks(n3, cid3, 'handle-first investigation');
  console.log('  handle-first tasks:', JSON.stringify(t3));
  const s3 = await graphShape(n3);
  console.log('  handle-first graph:', JSON.stringify(s3));
  const people = await n3.evaljs(`window.__nexus.state.graph.nodes.filter((n) => n.etype === 'person').map((n) => n.label)`);
  step('handle-first: the name behind the handle is pulled in and linked', people.length > 0 && (s3.rels.uses ?? 0) > 0, `people: ${people.join(', ')}`);
  await n3.run('window.__nexus.graph.cy.fit(undefined, 80)');
  await sleep(1200);
  await n3.shot('11-nexus-handle-first-graph.png', false);
  await clickNode(n3, HANDLE_ONLY);
  await sleep(900);
  await n3.run('document.querySelector(".identity-field")?.scrollIntoView({ block: "center" })');
  await sleep(1200);
  const verdict = await n3.evaljs('document.querySelector(".identity-field")?.textContent.replace(/\\s+/g, " ").slice(0, 160) ?? ""');
  step('handle inspector states whether the account is the subject’s', verdict.includes('identity'), verdict);
  await n3.shot('12-nexus-handle-identity.png', false);

  // 7 ── intake form + batch rows on the handed-off case
  await nx.run('window.__nexus.selectCase(window.__nexus.state.caseId)');
  await sleep(1500);
  await click(nx, '.intake-btn');
    await nx.waitFor('!!document.querySelector(".intake-form")', 'intake form');
    await sleep(1200);   // let the backdrop finish fading in
    await nx.freezeVisuals();
    await sleep(300);
    await nx.shot('13-nexus-intake-form.png', false);
  await nx.evaljs('document.querySelector(".modal-backdrop .btn:not(.btn-primary)")?.click()');
  await sleep(500);
  await click(nx, '.panel-rail button[title^="batch intake"]');
  await nx.waitFor('!!document.querySelector(".batch-form textarea")', 'batch modal');
  await setVal(nx, '.batch-form textarea', `person,Richard Stallman\nrms\nemail,invalid@example.invalid`);
  await nx.evaljs('document.querySelector(".batch-form button[type=submit]").click()');
  await nx.waitFor('document.querySelectorAll(".batch-row[data-task-id]").length > 0', 'batch rows');
  await sleep(900);
  const batch = await nx.evaljs(`[...document.querySelectorAll('.batch-row')].map((r) => r.textContent.replace(/\\s+/g, ' ').trim())`);
  console.log('  batch rows:', JSON.stringify(batch));
  step('batch intake shows what the server queued', batch.length >= 2, batch.join(' | '));
  await nx.freezeVisuals();
  await sleep(300);
  await nx.shot('14-nexus-batch-rows.png', false);

  const pageErrors = [...nx.errors, ...n2.errors, ...n3.errors, ...hub.errors].filter((e) => !/favicon|ERR_BLOCKED|net::ERR|Failed to load resource/i.test(e));
  step('no page exceptions along the way', pageErrors.length === 0, pageErrors.slice(0, 3).join(' ‖ '));
} catch (e) {
  exit = 1;
  console.error(`\n✗ ${e instanceof Error ? e.message : String(e)}`);
} finally {
  const pass = results.filter((r) => r.ok).length;
  console.log(`\nui_pathway_shots: ${pass}/${results.length} steps landed · screenshots in ${OUT}`);
  try { process.kill(-chrome.pid, 'SIGKILL'); } catch { try { chrome.kill('SIGKILL'); } catch { /* gone */ } }
  try { rmSync(profile, { recursive: true, force: true }); } catch { /* — */ }
}
process.exit(exit);
