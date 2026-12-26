/**
 * CDP smoke suite for NEXUS webui round-6 features.
 * Drives the built dist/ against smoke/stub-server.mjs in headless chromium.
 * Run: node smoke/smoke.mjs   (from nexus/webui, after `npm run build`)
 * Exit 0 = all checks pass, 1 = any failure.
 */
import { spawn } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { CASE_ID, reqLog, closeStub } from './stub-server.mjs';

const STUB_PORT = Number(process.env.STUB_PORT ?? 8799);
const BASE = `http://127.0.0.1:${STUB_PORT}`;
const APP = 'smoke.mjs';

/** A free loopback port, from the OS — a guessed range can collide with
 *  another session's headless browser on the same machine. */
async function freePort() {
  const srv = createServer();
  await new Promise((res, rej) => { srv.once('error', rej); srv.listen(0, '127.0.0.1', res); });
  const { port } = srv.address();
  await new Promise((res) => srv.close(res));
  return port;
}
const CDP_PORT = await freePort();

// ------------------------------------------------------------------ checks
const results = [];
function check(name, cond, detail = '') {
  results.push({ name, ok: !!cond });
  console.log(`${cond ? '✓ PASS' : '✗ FAIL'} — ${name}${detail ? `  [${detail}]` : ''}`);
}
function summary() {
  const fail = results.filter((r) => !r.ok);
  console.log(`\n${APP}: ${results.length - fail.length}/${results.length} checks passed`);
  if (fail.length > 0) {
    console.log('failed:', fail.map((f) => f.name).join(' | '));
    return 1;
  }
  return 0;
}

// ------------------------------------------------------------------ chromium
const profile = mkdtempSync(join(tmpdir(), 'nexus-smoke-chrome-'));
const chrome = spawn('/usr/bin/chromium', [
  '--headless=new',
  '--no-sandbox',
  '--disable-gpu',
  '--disable-dev-shm-usage',
  '--remote-allow-origins=*',
  `--remote-debugging-port=${CDP_PORT}`,
  `--user-data-dir=${profile}`,
  '--window-size=1440,900',
  'about:blank',
], { stdio: ['ignore', 'ignore', 'pipe'], detached: true }); // own group — killable as a tree
let chromeErr = '';
chrome.stderr.on('data', (d) => { chromeErr += String(d); });
// detached → it outlives this process unless killed, even on an abrupt exit
// (the stub refusing a busy port calls process.exit)
process.on('exit', () => { try { process.kill(-chrome.pid, 'SIGKILL'); } catch { /* gone */ } });

async function waitPort(port, ms = 15000) {
  const t0 = Date.now();
  for (;;) {
    try {
      const r = await fetch(`http://127.0.0.1:${port}/json/version`);
      if (r.ok) return;
    } catch { /* retry */ }
    if (Date.now() - t0 > ms) throw new Error(`port ${port} never came up`);
    await sleep(200);
  }
}

// ------------------------------------------------------------------ CDP
let ws;
let seq = 0;
const pending = new Map();
async function cdpConnect() {
  await waitPort(CDP_PORT);
  const list = await (await fetch(`http://127.0.0.1:${CDP_PORT}/json/list`)).json();
  const page = list.find((t) => t.type === 'page');
  if (!page) throw new Error('no page target');
  ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((res, rej) => { ws.onopen = res; ws.onerror = () => rej(new Error('ws error')); });
  ws.onmessage = (m) => {
    const msg = JSON.parse(String(m.data));
    if (msg.method === 'Runtime.exceptionThrown') {
      pageErrors.push(msg.params?.exceptionDetails?.exception?.description ??
        msg.params?.exceptionDetails?.text ?? 'unknown exception');
    }
    if (msg.id && pending.has(msg.id)) {
      pending.get(msg.id)(msg);
      pending.delete(msg.id);
    }
  };
}
function send(method, params = {}) {
  return new Promise((resolve, reject) => {
    const id = ++seq;
    pending.set(id, (msg) => (msg.error
      ? reject(new Error(`${method}: ${msg.error.message}`))
      : resolve(msg.result)));
    ws.send(JSON.stringify({ id, method, params }));
  });
}
async function evaljs(expression) {
  const r = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
  if (r.exceptionDetails) {
    throw new Error(`page eval failed: ${r.exceptionDetails.exception?.description ?? r.exceptionDetails.text}\n> ${expression.slice(0, 300)}`);
  }
  return r.result.value;
}

// ------------------------------------------------------------------ helpers
async function waitFor(expr, label = expr, ms = 8000) {
  const t0 = Date.now();
  for (;;) {
    let v = false;
    try { v = await evaljs(expr); } catch { /* page mid-transition */ }
    if (v) return;
    if (Date.now() - t0 > ms) throw new Error(`timeout: ${label}`);
    await sleep(150);
  }
}
const click = (sel) => evaljs(`(() => {
  const el = document.querySelector(${JSON.stringify(sel)});
  if (!el) throw new Error('missing element ${sel}');
  el.click(); return true;
})()`);
const clickWhen = async (sel, ms = 8000) => {
  const t0 = Date.now();
  for (;;) {
    const ok = await evaljs(`(() => {
      const el = document.querySelector(${JSON.stringify(sel)});
      if (!el) return false;
      el.click(); return true;
    })()`).catch(() => false);
    if (ok) return true;
    if (Date.now() - t0 > ms) throw new Error('clickWhen timeout: ' + sel);
    await sleep(120);
  }
};
// trusted browser input via CDP — synthetic DOM events don't reach cytoscape's tap pipeline
async function cdpClick(x, y) {
  for (const type of ['mouseMoved', 'mousePressed', 'mouseReleased']) {
    await send('Input.dispatchMouseEvent', {
      type, x: Math.round(x), y: Math.round(y), button: 'left', clickCount: 1,
    });
    await sleep(60);
  }
}
const clickText = (selector, needle) => evaljs(`(() => {
  const els = [...document.querySelectorAll(${JSON.stringify(selector)})];
  const el = els.find((e) => (e.textContent ?? '').includes(${JSON.stringify(needle)}));
  if (!el) throw new Error('no ${selector} containing "${needle}"');
  el.click(); return true;
})()`);
const count = (sel) => evaljs(`document.querySelectorAll(${JSON.stringify(sel)}).length`);
const exists = (sel) => evaljs(`!!document.querySelector(${JSON.stringify(sel)})`);
const textOf = (sel) => evaljs(`document.querySelector(${JSON.stringify(sel)})?.textContent ?? ''`);
const setVal = (sel, value, evt = 'change') => evaljs(`(() => {
  const el = document.querySelector(${JSON.stringify(sel)});
  if (!el) throw new Error('missing ${sel}');
  el.value = ${JSON.stringify(value)};
  el.dispatchEvent(new Event(${JSON.stringify(evt)}, { bubbles: true }));
  return true;
})()`);
const reqSeen = (pathPart, method) =>
  reqLog.some((r) => r.path.includes(pathPart) && (!method || r.method === method));
const reqBodies = (pathPart, method) =>
  reqLog.filter((r) => r.path.includes(pathPart) && (!method || r.method === method))
    .map((r) => r.body);
const reqBodyLast = (pathPart, method) => reqBodies(pathPart, method).at(-1) ?? null;

// page exception capture (Runtime.exceptionThrown)
const pageErrors = [];

// ------------------------------------------------------------------ suite
async function run() {
  await cdpConnect();
  await send('Page.enable');
  await send('Runtime.enable');

  // ---------------------------------------------------------------- A. walkthrough first run
  await send('Page.navigate', { url: BASE + '/' });
  await sleep(700);
  await waitFor(`!!document.querySelector('.wk-body')`, 'walkthrough modal on first run', 15000);
  check('walkthrough: modal appears on first case selection', true);
  check('walkthrough: 5 step dots', (await count('.wk-dot')) === 5, String(await count('.wk-dot')));
  const step1 = await textOf('.wk-body .panel-label');
  check('walkthrough: step ① is entities/etypes', step1.includes('entities'), step1);

  // skip → flag NOT set
  await clickText('.wk-nav button', 'skip');
  await sleep(250);
  check('walkthrough: skip closes without flag',
    !(await exists('.wk-body')) &&
    (await evaljs(`localStorage.getItem('nexus_walkthrough_done')`)) !== '1');

  // Help button reopens; prev/next navigation
  await click('button[aria-label="help"]');
  await waitFor(`!!document.querySelector('.wk-body')`, 'help reopens walkthrough');
  await clickText('.wk-nav button', 'next →');
  await clickText('.wk-nav button', 'next →');
  await clickText('.wk-nav button', '← prev');
  const backTitle = await textOf('.wk-body .panel-label');
  check('walkthrough: prev returns to ② relations', backTitle.includes('relations'), backTitle);
  await clickText('.wk-nav button', 'next →');
  await clickText('.wk-nav button', 'next →');
  await clickText('.wk-nav button', 'next →');
  const lastTitle = await textOf('.wk-body .panel-label');
  const nextLabel = await evaljs(`[...document.querySelectorAll('.wk-nav button')].map(b=>b.textContent).join('|')`);
  check('walkthrough: step ⑤ privacy/authorized use', lastTitle.includes('privacy'), lastTitle);
  check('walkthrough: last next reads start investigating', nextLabel.includes('start investigating'), nextLabel);
  await clickText('.wk-nav button', 'start investigating');
  await sleep(250);
  check('walkthrough: finish sets nexus_walkthrough_done=1',
    (await evaljs(`localStorage.getItem('nexus_walkthrough_done')`)) === '1' && !(await exists('.wk-body')));

  // reload → no walkthrough
  await send('Page.navigate', { url: BASE + '/' });
  await sleep(700);
  await waitFor(`window.__nexus?.graph?.cy?.nodes()?.length > 0`, 'app boots with graph', 15000);
  await sleep(1200);
  check('walkthrough: no modal when flag set', !(await exists('.wk-body')));

  // A sweep candidate identity has not vouched for folds on first load, so
  // the graph opens on the subject's own accounts rather than every account
  // that shares a handle string.
  check('auto-fold: abrown (10 hits, no identity score) folded on load',
    (await evaljs(`__nexus.graph.cy.getElementById('agg:e-user1').inside()`)) === true &&
    (await evaljs(`document.querySelector('.collapse-btn').classList.contains('on')`)) === true);
  await click('.collapse-btn'); // toggle → expand all; the rest of the suite wants the full fixture graph
  await sleep(250);

  // ---------------------------------------------------------------- B. saved views
  const counter = () => textOf('.view-counter');
  // the first look is the subject's chain: the person and what is tied to
  // them, not every account that shares a handle string
  check("saved views: opens on the subject's chain — handles nobody vouched for hidden, identifiers shown",
    (await evaljs(`document.querySelector('.view-sel').value`)) === 'chain' &&
    (await evaljs(`__nexus.graph.cy.getElementById('e-person').hasClass('filtered')`)) === false &&
    (await evaljs(`__nexus.graph.cy.getElementById('e-email').hasClass('filtered')`)) === false &&
    (await evaljs(`__nexus.graph.cy.getElementById('e-h1').hasClass('filtered')`)) === true &&
    (await evaljs(`__nexus.graph.cy.getElementById('e-user2').hasClass('filtered')`)) === true,
    await counter());
  await setVal('.view-sel', 'all');
  await sleep(150);
  check('saved views: counter all = 19 of 19', (await counter()).trim() === '19 of 19 shown', await counter());
  await setVal('.view-sel', 'verified');
  await sleep(150);
  check('saved views: verified = 10 of 19 (evidence-backed, !noisy, conf≥0.8)',
    (await counter()).trim() === '10 of 19 shown', await counter());
  check('saved views: cy visible nodes = 10',
    (await evaljs(`__nexus.graph.cy.nodes(':visible').length`)) === 10);
  await setVal('.view-sel', 'sweep');
  await sleep(150);
  check('saved views: sweep candidates = 2 of 19', (await counter()).trim() === '2 of 19 shown', await counter());
  await setVal('.view-sel', 'people');
  await sleep(150);
  check('saved views: people only = 1 of 19', (await counter()).trim() === '1 of 19 shown', await counter());
  await setVal('.view-sel', 'noisy');
  await sleep(150);
  check('saved views: noisy suspects = 1 of 19', (await counter()).trim() === '1 of 19 shown', await counter());
  check('saved views: noisy node carries red-ring class',
    (await evaljs(`__nexus.graph.cy.getElementById('e-h10').hasClass('noisy')`)) === true);
  await setVal('.view-sel', 'all');
  await sleep(150);
  check('saved views: back to all = 19 of 19', (await counter()).trim() === '19 of 19 shown', await counter());

  // ---------------------------------------------------------------- C. cluster collapse
  const cands = await evaljs(`__nexus.graph.collapseCandidates()`);
  check('collapse: only abrown (10 hits) is foldable',
    JSON.stringify(cands) === JSON.stringify(['e-user1']), JSON.stringify(cands));
  await click('.collapse-btn');
  await sleep(250);
  check('collapse: aggregate node exists',
    (await evaljs(`__nexus.graph.cy.getElementById('agg:e-user1').inside()`)) === true);
  check('collapse: aggregate label "▾ abrown — 10 hits"',
    (await evaljs(`__nexus.graph.cy.getElementById('agg:e-user1').data('label')`)) === '▾ abrown — 10 hits');
  // the box is sized to its label: nothing is drawn beyond the amber (a fixed
  // 30 px box left dark text on the dark canvas, legible only in its middle)
  const aggBox = await evaljs(`(() => {
    const n = __nexus.graph.cy.getElementById('agg:e-user1');
    const a = n.boundingBox({ includeLabels: false, includeOverlay: false });
    const b = n.boundingBox({ includeLabels: true, includeOverlay: false });
    return { box: [Math.round(a.w), Math.round(a.h)], withLabel: [Math.round(b.w), Math.round(b.h)] };
  })()`);
  check('collapse: the aggregate is sized to its label',
    aggBox.withLabel[0] <= aggBox.box[0] + 1 && aggBox.withLabel[1] <= aggBox.box[1] + 1, JSON.stringify(aggBox));
  check('collapse: 10 hit nodes hidden (.agg-hidden)',
    (await evaljs(`__nexus.graph.cy.nodes('.agg-hidden').length`)) === 10);
  check('collapse: counter 10 of 20 (9 survivors + aggregate)',
    (await counter()).trim() === '10 of 20 shown', await counter());
  check('collapse: button carries .on',
    (await evaljs(`document.querySelector('.collapse-btn').classList.contains('on')`)) === true);

  // collapse survives a setGraph re-render (fresh SSE-style refresh)
  await evaljs(`__nexus.selectCase(__nexus.state.caseId)`);
  await sleep(900);
  check('collapse: state survives re-render',
    (await evaljs(`__nexus.graph.cy.getElementById('agg:e-user1').inside()`)) === true &&
    (await evaljs(`__nexus.graph.cy.nodes('.agg-hidden').length`)) === 10);

  // click the aggregate box → expand: trusted CDP mouse input at its rendered
  // position (synthetic DOM events don't reach cytoscape's tap pipeline)
  const pos = await evaljs(`(() => {
    const p = __nexus.graph.cy.getElementById('agg:e-user1').renderedPosition();
    const r = document.getElementById('cy').getBoundingClientRect();
    return { x: r.left + p.x, y: r.top + p.y };
  })()`);
  await cdpClick(pos.x, pos.y);
  await sleep(300);
  await sleep(250);
  check('collapse: clicking aggregate expands',
    !(await evaljs(`__nexus.graph.cy.getElementById('agg:e-user1').nonempty()`)) &&
    (await evaljs(`__nexus.graph.cy.nodes('.agg-hidden').length`)) === 0 &&
    (await evaljs(`__nexus.graph.cy.nodes().length`)) === 19);

  // ---------------------------------------------------------------- D. timeline filters
  await click('.tab[data-tab="timeline"]');
  await waitFor(`!!document.querySelector('.tl-filters')`, 'timeline filters bar');
  await waitFor(`document.querySelectorAll('.timeline-list .tl-item').length > 0`, 'timeline rows');
  check('timeline: capped at 200 shown of 230',
    (await count('.timeline-list .tl-item')) === 200);
  const moreTxt = await textOf('.tl-more');
  check('timeline: load-more advertises 30 hidden', moreTxt.includes('30'), moreTxt);

  await clickText('.tl-kind-chips .chip-filter', 'new_hits');
  await sleep(150);
  check('timeline: kind filter new_hits → 1 row', (await count('.timeline-list .tl-item')) === 1);
  check('timeline: new_hits row shows 🆕 + amber highlight',
    (await textOf('.timeline-list .tl-item .tl-title')).includes('🆕') &&
    (await evaljs(`document.querySelector('.timeline-list .tl-item').classList.contains('tl-newhits')`)) === true);

  await clickText('.tl-kind-chips .chip-filter', 'all');
  await setVal('.tl-filters select', 'e-user1');
  await sleep(150);
  check('timeline: entity filter e-user1 → 2 rows', (await count('.timeline-list .tl-item')) === 2,
    String(await count('.timeline-list .tl-item')));

  await setVal('.tl-filters select', '');
  await setVal('.tl-search', 'monitor found', 'input');
  await sleep(150);
  check('timeline: text search "monitor found" → 1 row',
    (await count('.timeline-list .tl-item')) === 1);
  // combined: text + kind chip
  await clickText('.tl-kind-chips .chip-filter', 'note');
  await sleep(150);
  check('timeline: combined text+kind → 0 rows + empty state',
    (await count('.timeline-list .tl-item')) === 0 && (await exists('.timeline-list .empty')));
  await clickText('.tl-kind-chips .chip-filter', 'all');
  await setVal('.tl-search', '', 'input');
  await clickText('.tl-more', 'load more');
  await sleep(200);
  check('timeline: load more reveals all 230',
    (await count('.timeline-list .tl-item')) === 230, String(await count('.timeline-list .tl-item')));

  // ---------------------------------------------------------------- E. coverage matrix
  await click('.tab[data-tab="coverage"]');
  await waitFor(`!!document.querySelector('.cov-ring-num')`, 'coverage ring', 8000);
  check('coverage: ring shows 29%', (await textOf('.cov-ring-num')).trim() === '29%', await textOf('.cov-ring-num'));
  check('coverage: counts "2/7 checked"', (await textOf('.cov-counts')).includes('2/7 checked'));
  check('coverage: 7 platform tiles', (await count('.cov-tile')) === 7);
  check('coverage: tile states hit=1 checked=1 unchecked=4 noisy=1',
    (await count('.cov-tile.st-hit')) === 1 &&
    (await count('.cov-tile.st-checked')) === 1 &&
    (await count('.cov-tile.st-unchecked')) === 4 &&
    (await count('.cov-tile.st-noisy')) === 1);
  check('coverage: noisy tile tooltip explains false positive',
    (await evaljs(`document.querySelector('.cov-tile.st-noisy').getAttribute('title')`)).includes('likely false positive'));
  check('coverage: hit tile links out to the profile url',
    (await evaljs(`document.querySelector('.cov-tile.st-hit a.cov-url')?.href ?? ''`)).includes('twitter.example.com'));
  check('coverage: legend present', (await exists('.cov-legend')));
  check('coverage: tools_run chips (hub_scan, person_sweep)',
    (await count('.cov-tools .chip')) === 2);
  // switch to the person entity — exercises the selector + person CTA variant
  await setVal('select[aria-label="coverage entity"]', 'e-person');
  await sleep(400);
  check('coverage: CTA visible (71% unchecked > 60%) with hub scan + sweep',
    (await exists('.cov-cta')) &&
    (await evaljs(`[...document.querySelectorAll('.cov-cta button')].map(b=>b.textContent).join('|')`)).includes('person sweep') &&
    (await evaljs(`[...document.querySelectorAll('.cov-cta button')].map(b=>b.textContent).join('|')`)).includes('hub scan'));
  check('coverage: entity selector defaulted to a person/username entity',
    ['e-person', 'e-user1', 'e-user2'].includes(await evaljs(`document.querySelector('select[aria-label="coverage entity"]').value`)));

  // ---------------------------------------------------------------- F. monitors
  await evaljs(`__nexus.navigate('e-user1')`);
  await waitFor(`!!document.querySelector('.monitor-field button')`, 'monitor field');
  const watchLabel = await evaljs(`document.querySelector('.monitor-field button').textContent`);
  check('monitor: unwatched username shows toggle', watchLabel.includes('watch for changes'), watchLabel);
  await clickWhen('.monitor-field button');
  await waitFor(`document.querySelector('.monitor-field')?.textContent.includes('watching — every 24h')`, 'monitor watching state');
  check('monitor: watching state after POST', true);
  const postBody = reqBodyLast('/api/cases/c-smoke/monitors', 'POST');
  check('monitor: POST body {entity_id: e-user1, kind: hub_scan, interval_hours: 24}',
    postBody?.entity_id === 'e-user1' && postBody?.kind === 'hub_scan' && postBody?.interval_hours === 24,
    JSON.stringify(postBody));
  await clickWhen('.monitor-field button'); // the stop button (watch state now)
  await waitFor(`document.querySelector('.monitor-field button')?.textContent.includes('watch for changes')`, 'monitor back to toggle');
  check('monitor: stop → DELETE /api/monitors/m-1', reqSeen('/api/monitors/m-1', 'DELETE'));

  await evaljs(`__nexus.navigate('e-user2')`);
  await waitFor(`document.querySelector('.monitor-field')?.textContent.includes('watching — every 24h')`, 'seeded monitor state');
  const watched = await textOf('.monitor-field');
  check('monitor: seeded monitor shows "new hits last run: 3"', watched.includes('new hits last run: 3'), watched.slice(0, 120));

  await evaljs(`__nexus.navigate('e-person')`);
  await waitFor(`document.querySelector('.monitor-field button')?.textContent.includes('watch for changes')`, 'person monitor toggle');
  await clickWhen('.monitor-field button');
  await waitFor(`document.querySelector('.monitor-field')?.textContent.includes('watching — every 24h')`, 'person watching');
  const personPost = reqBodyLast('/api/cases/c-smoke/monitors', 'POST');
  // the server schedules person_sweep and hub_scan only (routes.rs create_monitor)
  check('monitor: person → kind person_sweep (what the server schedules)', personPost?.entity_id === 'e-person' && personPost?.kind === 'person_sweep',
    JSON.stringify(personPost));

  // ------------------------------------------- F2. intake driver + the LLM-led action
  // the stub starts without a model key (llm: unset): LLM-led is explained, not offered
  const DRV = 'select[aria-label="who drives the investigation"]';
  await evaljs(`__nexus.openIntake()`);
  await waitFor(`!!document.querySelector('${DRV}')`, 'intake driver select');
  check('intake: driver defaults to automatic', (await evaljs(`document.querySelector('${DRV}').value`)) === 'auto');
  check('intake: LLM-led is not selectable without a model key, and says why',
    (await evaljs(`(() => { const o = [...document.querySelector('${DRV}').options].find((x) => x.value === 'agent'); return !!o && o.disabled && o.textContent.includes('needs a model key'); })()`)) === true);
  const driverNote = await textOf('.intake-driver-note');
  check('intake: the note says which investigation runs', driverNote.includes('no model key on this instance'), driverNote.slice(0, 80));
  await setVal(DRV, 'pipeline');
  check('intake: ordered steps explained', (await textOf('.intake-driver-note')).includes('fixed order'));
  await setVal('.intake-form input[aria-label="subject name"]', 'Alexei Brown', 'input');
  await click('.intake-form button[type="submit"]');
  await waitFor(`!document.querySelector('.intake-form')`, 'intake modal closes');
  const intakePost = reqBodyLast(`/api/cases/${CASE_ID}/intake`, 'POST');
  check('intake: the driver choice is posted with the subject',
    intakePost?.driver === 'pipeline' && intakePost?.name === 'Alexei Brown' && intakePost?.run === true, JSON.stringify(intakePost));

  // a model key arrives (the rail's health refresh): the person is offered the LLM-led action
  const setLlm = (state) => fetch(`${BASE}/api/_stub/llm`, {
    method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ state }),
  });
  const llmBtns = `[...document.querySelectorAll('.actions-grid button')].filter((b) => b.textContent === '✦ investigate (LLM)')`;
  await evaljs(`__nexus.navigate('e-person')`);
  await waitFor(`${llmBtns}.length === 1`, 'person actions'); // the person's own inspector, not the one before it
  check('person: no LLM-led action without a model key', (await evaljs(`${llmBtns}.length === 1 && ${llmBtns}.every((b) => b.style.display === 'none')`)) === true);
  await setLlm('up');
  await click('button[title="refresh health"]');
  await waitFor(`${llmBtns}.some((b) => b.style.display !== 'none')`, 'LLM-led action offered');
  check('person: the LLM-led action appears once a model key is configured', true);
  await clickText('.actions-grid button', 'investigate (LLM)');
  await sleep(300);
  const agentPost = reqBodyLast(`/api/cases/${CASE_ID}/tasks`, 'POST');
  check('person: ✦ investigate (LLM) queues agent_investigate on the person',
    agentPost?.kind === 'agent_investigate' && agentPost?.target === 'e-person', JSON.stringify(agentPost));
  await setLlm('unset');
  await click('button[title="refresh health"]');
  await waitFor(`${llmBtns}.every((b) => b.style.display === 'none')`, 'LLM-led action withdrawn');
  check('person: the LLM-led action is withdrawn when the key is gone', true);

  // ---------------------------------------------------------------- G. breach panel
  await evaljs(`__nexus.navigate('e-email')`);
  await waitFor(`document.querySelectorAll('.breach-row').length > 0`, 'breach rows');
  check('breach: 2 breach rows for email', (await count('.breach-row')) === 2);
  check('breach: title + date + domain + pwn_count render',
    (await textOf('.breach-row')).includes('ExampleBreach2021') &&
    (await textOf('.breach-row')).includes('2021-06-01') &&
    (await evaljs(`[...document.querySelectorAll('.breach-row .chip')].map(c=>c.textContent).join('|')`)).includes('5000 pwned'));
  check('breach: data_classes chips', (await count('.breach-row .dc-chip')) >= 3);

  await evaljs(`__nexus.navigate('e-email2')`);
  await waitFor(`document.querySelector('.breach-field')?.textContent.includes('NEXUS_HIBP_KEY')`, 'breach hint path');
  check('breach: hint text shown when unconfigured',
    (await textOf('.breach-field')).includes('flowsint email_to_breaches'));

  await evaljs(`__nexus.navigate('e-user1')`);
  await waitFor(`!!document.querySelector('.breach-field .btn')`, 'username breach hint');
  check('breach: username → flowsint shortcut with enrichers',
    (await evaljs(`document.querySelector('.breach-field .btn')?.textContent`)).includes('email_to_breaches'));
  await clickWhen('.breach-field .btn');
  await sleep(300);
  const flowPost = reqBodyLast('/api/cases/c-smoke/tasks', 'POST');
  check('breach: shortcut queues flowsint_enrich with breach enrichers',
    flowPost?.kind === 'flowsint_enrich' &&
    JSON.stringify(flowPost?.params?.enrichers ?? []).includes('username_to_dehashed'),
    JSON.stringify(flowPost));

  // ---------------------------------------------------------------- H. batch intake
  await clickText('#rail-left button', '+ batch');
  await waitFor(`!!document.querySelector('.batch-form')`, 'batch modal');
  await setVal('.batch-form textarea', 'abrown\nalexei.brown\n', 'input');
  await click('.batch-form button[type="submit"]');
  await waitFor(`document.querySelectorAll('.batch-rows .batch-row').length === 2`, 'batch rows');
  const batchStatus = await textOf('.batch-form .muted');
  check('batch: queued count surfaced', batchStatus.includes('queued 2'), batchStatus);
  const batchPost = reqBodyLast('/api/cases/c-smoke/batch', 'POST');
  check('batch: POSTs {csv, sweep:true}',
    typeof batchPost?.csv === 'string' && batchPost.csv.includes('alexei.brown') && batchPost.sweep === true,
    JSON.stringify(batchPost));
  check('batch: per-row progress rows', (await count('.batch-row.st-queued')) === 2);
  await clickText('.batch-form button', 'close');
  await sleep(200);

  // ---------------------------------------------------------------- I. exports
  await click('.tab[data-tab="graph"]');
  await sleep(300);
  check('exports: ⬇ PNG button exists', await exists('button[title="export graph as PNG (whole graph)"]'));
  const pngOk = await evaljs(`(() => {
    const u = __nexus.graph.cy.png({ full: true, bg: '#0a0e14' });
    return typeof u === 'string' && u.startsWith('data:image/png');
  })()`);
  check('exports: cy.png() yields a PNG data url', pngOk === true);
  await click('button[title="export graph as PNG (whole graph)"]'); // must not throw

  await click('.tab[data-tab="story"]');
  await waitFor(`!!document.querySelector('#pane-story')`, 'story pane');
  await sleep(600);
  check('exports: ⬇ CSV button exists (dossier.csv)',
    await exists('button[title^="GET /api/cases/{id}/dossier.csv"]'));
  await click('button[title^="GET /api/cases/{id}/dossier.csv"]');
  await sleep(500);
  check('exports: CSV click fetches dossier.csv', reqSeen('/api/cases/c-smoke/dossier.csv', 'GET'));

  await evaljs(`(() => {
    window.print = () => { document.body.dataset.printSnapshot =
      document.body.classList.contains('print-story') ? '1' : '0'; };
    return true;
  })()`);
  await click('button[title^="print / save as PDF"]');
  await sleep(300);
  check('exports: 🖨 print toggles body.print-story and calls window.print',
    (await evaljs(`document.body.dataset.printSnapshot`)) === '1');
  await evaljs(`document.body.classList.remove('print-story'); delete document.body.dataset.printSnapshot; true`);

  // ---------------------------------------------------------------- J. laya note
  await click('.tab[data-tab="analysis"]');
  await waitFor(`!!document.querySelector('.laya-note')`, 'laya note');
  check('laya: analysis bottom note mentions dataset export script',
    (await textOf('.laya-note')).includes('laya_export_dataset.py'));

  // ---------------------------------------------------------------- K. confirm an address
  await click('.tab[data-tab="exposure"]');
  await waitFor(`!!document.querySelector('.expo-confirm button')`, 'a ✓ beside an address only a website vouched for');
  check('exposure: an unconfirmed address is offered with a ✓',
    (await textOf('.expo-confirm button')).includes('✓ alex.brown@example.org'));
  await click('.expo-confirm button');
  await waitFor(`!document.querySelector('.expo-confirm button')`, 'the offer is gone once confirmed');
  check('exposure: the offer is gone once the address is confirmed', true);
  check('exposure: confirming posts /entities/{id}/confirm for the person',
    reqSeen('/confirm', 'POST') && reqBodyLast('/confirm', 'POST')?.person_id === 'e-person',
    JSON.stringify(reqBodies('/confirm', 'POST')));
  let queued = null;
  for (let i = 0; i < 30 && !queued; i++) {
    queued = reqBodies('/tasks', 'POST').find((b) => b?.kind === 'email_waterfall' && b?.target === 'e-email2');
    if (!queued) await sleep(100);
  }
  check('exposure: confirming an address queues its check (email_waterfall on it)', !!queued);

  // ---------------------------------------------------------------- L. the case list stays readable
  const oldRow = await evaljs(`(() => {
    const r = [...document.querySelectorAll('.case-row')].find((x) => x.querySelector('.case-name')?.textContent.startsWith('Rowan Vale'));
    if (!r) return null;
    const n = r.querySelector('.case-name'), u = r.querySelector('.case-updated');
    return { room: n.clientWidth, when: u.textContent, tip: u.title };
  })()`);
  check('case list: a months-old case keeps room for its name and says its day shortly',
    !!oldRow && oldRow.room >= 90 && /^(19|20) Sep$/.test(oldRow.when) && /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}$/.test(oldRow.tip),
    JSON.stringify(oldRow));

  const topName = await evaljs(`(() => { const n = document.querySelector('.case-name-top'); return { shown: n.clientWidth, need: n.scrollWidth, text: n.textContent }; })()`);
  check('top bar: the active case’s name is whole at 1440 wide',
    topName.shown >= topName.need && topName.text.includes('Smoke Case'), JSON.stringify(topName));

  // ---------------------------------------------------------------- done
  check('no uncaught page exceptions during suite', pageErrors.length === 0, pageErrors.join(' | ').slice(-300));
}

try {
  await run();
} catch (e) {
  check(`suite crashed: ${e.message}`, false, String(e.stack).split('\n')[0]);
} finally {
  const code = summary();
  try { ws.close(); } catch { /* — */ }
  try { process.kill(-chrome.pid, 'SIGKILL'); } catch { chrome.kill('SIGKILL'); } // whole group
  closeStub();
  try { rmSync(profile, { recursive: true, force: true }); } catch { /* — */ }
  process.exit(code);
}
