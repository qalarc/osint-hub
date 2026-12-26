/**
 * Stub nexus-server for CDP smokes: serves dist/ + deterministic /api fixtures.
 * node smoke/stub-server.mjs [port] — prints "STUB <port> <distDir>" when ready.
 * Every request lands in `reqLog` (method + path + body) for POST assertions.
 */
import http from 'node:http';
import { readFile, stat } from 'node:fs/promises';
import { extname, join, normalize } from 'node:path';

const PORT = Number(process.env.STUB_PORT ?? 8799);
const DIST = new URL('../dist/', import.meta.url).pathname;

// ---------------------------------------------------------------- fixtures
export const CASE_ID = 'c-smoke';

const url_ = (i) => `https://site${i}.example.com/abrown`;

const hitNodes = [];
const hitEdges = [];
for (let i = 1; i <= 10; i++) {
  const noisy = i === 10; // e-h10 carries the red ring
  hitNodes.push({
    id: `e-h${i}`, case_id: CASE_ID, etype: 'username',
    label: `abrown-s${i}`,
    data: noisy ? { url: url_(i), noisy: true } : { url: url_(i) },
    confidence: 0.9, pinned: false,
    first_seen: '2026-09-01T10:00:00Z', last_seen: '2026-09-20T10:00:00Z',
  });
  hitEdges.push({ id: `r-h${i}`, case_id: CASE_ID, src: 'e-user1', dst: `e-h${i}`, rel: 'posted_on', weight: 1, confidence: 0.9, source: 'hub', evidence: null, created_at: '2026-09-01T10:00:00Z' });
}
for (let i = 1; i <= 3; i++) {
  hitNodes.push({
    id: `e-g${i}`, case_id: CASE_ID, etype: 'username',
    label: `alexeib-s${i}`,
    data: { url: `https://low.example.com/alexeib${i}` },
    confidence: 0.5, pinned: false, // below the verified threshold
    first_seen: '2026-09-02T10:00:00Z', last_seen: '2026-09-20T10:00:00Z',
  });
  hitEdges.push({ id: `r-g${i}`, case_id: CASE_ID, src: 'e-user2', dst: `e-g${i}`, rel: 'posted_on', weight: 1, confidence: 0.5, source: 'hub', evidence: null, created_at: '2026-09-02T10:00:00Z' });
}

const NODES = [
  { id: 'e-person', case_id: CASE_ID, etype: 'person', label: 'Alex Brown', data: {}, confidence: 0.9, pinned: true, first_seen: '2026-09-01T09:00:00Z', last_seen: '2026-09-20T09:00:00Z' },
  { id: 'e-user1', case_id: CASE_ID, etype: 'username', label: 'abrown', data: { method: 'person_sweep' }, confidence: 0.9, pinned: false, first_seen: '2026-09-01T09:05:00Z', last_seen: '2026-09-20T09:05:00Z' },
  { id: 'e-user2', case_id: CASE_ID, etype: 'username', label: 'alexeib', data: { method: 'person_sweep' }, confidence: 0.9, pinned: false, first_seen: '2026-09-01T09:06:00Z', last_seen: '2026-09-20T09:06:00Z' },
  ...hitNodes,
  { id: 'e-social', case_id: CASE_ID, etype: 'social_profile', label: 'Alex Brown · links', data: { url: 'https://links.example.com/alexbrown' }, confidence: 0.95, pinned: false, first_seen: '2026-09-03T09:00:00Z', last_seen: '2026-09-20T09:00:00Z' },
  { id: 'e-email', case_id: CASE_ID, etype: 'email', label: 'alex@example.com', data: {}, confidence: 1, pinned: false, first_seen: '2026-09-03T09:00:00Z', last_seen: '2026-09-20T09:00:00Z' },
  { id: 'e-email2', case_id: CASE_ID, etype: 'email', label: 'alex.brown@example.org', data: {}, confidence: 1, pinned: false, first_seen: '2026-09-03T09:00:00Z', last_seen: '2026-09-20T09:00:00Z' },
];

const EDGES = [
  { id: 'r-1', case_id: CASE_ID, src: 'e-person', dst: 'e-user1', rel: 'uses', weight: 1, confidence: 0.9, source: 'manual', evidence: null, created_at: '2026-09-01T09:05:00Z' },
  { id: 'r-2', case_id: CASE_ID, src: 'e-person', dst: 'e-user2', rel: 'uses', weight: 1, confidence: 0.9, source: 'manual', evidence: null, created_at: '2026-09-01T09:06:00Z' },
  { id: 'r-3', case_id: CASE_ID, src: 'e-person', dst: 'e-social', rel: 'uses', weight: 1, confidence: 0.95, source: 'manual', evidence: null, created_at: '2026-09-03T09:00:00Z' },
  { id: 'r-4', case_id: CASE_ID, src: 'e-person', dst: 'e-email', rel: 'uses', weight: 1, confidence: 1, source: 'manual', evidence: null, created_at: '2026-09-03T09:00:00Z' },
  { id: 'r-5', case_id: CASE_ID, src: 'e-person', dst: 'e-email2', rel: 'uses', weight: 1, confidence: 1, source: 'manual', evidence: null, created_at: '2026-09-03T09:00:00Z' },
  ...hitEdges,
];

const GRAPH = {
  nodes: NODES,
  edges: EDGES,
  analysis: { degree: {}, pagerank: {}, communities: {}, components: [['e-person']] },
};

const CASE = {
  id: CASE_ID, name: 'Smoke Case', slug: 'smoke-case', status: 'active',
  notes: 'stub case', tags: [], created_at: '2026-09-01T09:00:00Z', updated_at: '2026-09-20T09:00:00Z',
};
// months old, a long name: the list has to stay readable
export const OLD_CASE = {
  id: 'c-old', name: 'Rowan Vale — the long end of the case list', slug: 'rowan-vale', status: 'active',
  notes: '', tags: [], created_at: '2026-09-01T09:00:00Z', updated_at: '2026-09-20T09:00:00Z',
};

// timeline: 4 real events (one new_hits) + 226 filler scans = 230
const EVENTS = [
  { id: 'ev-1', case_id: CASE_ID, ts: '2026-09-01T09:10:00Z', entity_id: 'e-user1', kind: 'scan', title: 'hub scan on abrown', detail: {}, source: 'hub' },
  { id: 'ev-2', case_id: CASE_ID, ts: '2026-09-01T09:20:00Z', entity_id: 'e-person', kind: 'sweep', title: 'person sweep for Alex Brown', detail: {}, source: 'hub' },
  { id: 'ev-3', case_id: CASE_ID, ts: '2026-09-02T08:00:00Z', entity_id: 'e-user1', kind: 'new_hits', title: 'monitor found 3 new profiles', detail: {}, source: 'monitor' },
  { id: 'ev-4', case_id: CASE_ID, ts: '2026-09-02T09:00:00Z', entity_id: null, kind: 'note', title: 'manual note about the case', detail: {}, source: null },
];
for (let i = 1; i <= 226; i++) {
  EVENTS.push({ id: `ev-f${i}`, case_id: CASE_ID, ts: '2026-09-05T00:00:00Z', entity_id: null, kind: 'scan', title: `filler scan ${i}`, detail: {}, source: 'filler' });
}

const COVERAGE = {
  // 7 platforms · 2 checked (28.6%) · 1 hit · 5 unchecked (71.4% → CTA shows)
  platforms: [
    { platform: 'twitter', category: 'social', checked: true, hit: true, url: 'https://twitter.example.com/abrown', confidence: 0.9, noisy: false },
    { platform: 'linkedin', category: 'social', checked: true, hit: false, url: null, confidence: 0.5, noisy: false },
    { platform: 'facebook', category: 'social', checked: false, hit: false, url: null, confidence: 0, noisy: false },
    { platform: 'instagram', category: 'social', checked: false, hit: false, url: null, confidence: 0, noisy: true },
    { platform: 'github', category: 'dev', checked: false, hit: false, url: null, confidence: 0, noisy: false },
    { platform: 'gitlab', category: 'dev', checked: false, hit: false, url: null, confidence: 0, noisy: false },
    { platform: 'reddit', category: 'forum', checked: false, hit: false, url: null, confidence: 0, noisy: false },
  ],
  tools_run: ['hub_scan', 'person_sweep'],
  coverage_pct: 28.6,
  hits: 1,
  total: 7,
};

const BREACHES = {
  breaches: [
    { title: 'ExampleBreach2021', date: '2021-06-01T00:00:00Z', domain: 'example.com', data_classes: ['Email addresses', 'Passwords'], pwn_count: 5000 },
    { title: 'OldForumLeak', date: '2019-02-11T00:00:00Z', domain: 'oldforum.example', data_classes: ['Usernames'], pwn_count: 812 },
  ],
};
const BREACH_HINT = { hint: 'set NEXUS_HIBP_KEY to enable live breach lookups, or run flowsint email_to_breaches' };

// ------------------------------------------------------------- live state
const monitors = [
  { id: 'm-seed', case_id: CASE_ID, entity_id: 'e-user2', kind: 'hub_scan', interval_hours: 24, created_at: '2026-09-10T00:00:00Z', last_run_at: '2026-09-21T00:00:00Z', next_run_at: '2026-09-22T00:00:00Z', last_new_hits: 3 },
];
let monitorSeq = 1;

export const reqLog = []; // { method, path, body }
let llmState = 'unset'; // what /api/health says about a model key — the suite flips it via POST /api/_stub/llm

// ---------------------------------------------------------------- server
const MIME = {
  '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css',
  '.png': 'image/png', '.svg': 'image/svg+xml', '.json': 'application/json',
  '.ico': 'image/x-icon', '.txt': 'text/plain',
};

function json(res, code, body) {
  const s = JSON.stringify(body);
  res.writeHead(code, { 'content-type': 'application/json', 'content-length': Buffer.byteLength(s) });
  res.end(s);
}

async function readBody(req) {
  const chunks = [];
  for await (const c of req) chunks.push(c);
  const raw = Buffer.concat(chunks).toString('utf8');
  try { return raw ? JSON.parse(raw) : null; } catch { return raw; }
}

const server = http.createServer(async (req, res) => {
  const u = new URL(req.url, `http://127.0.0.1:${PORT}`);
  const p = u.pathname;
  let body = null;
  if (req.method !== 'GET') body = await readBody(req);
  reqLog.push({ method: req.method, path: p, body });

  // event bus: stay open, emit nothing
  if (p === '/api/events') {
    res.writeHead(200, { 'content-type': 'application/x-ndjson', 'cache-control': 'no-store' });
    res.write('\n');
    return; // never end — client keeps the stream
  }

  if (!p.startsWith('/api/')) {
    // static dist
    let fp = normalize(decodeURIComponent(p)).replace(/^([/\\])+/, '');
    if (fp === '' || fp === '.') fp = 'index.html';
    const abs = join(DIST, fp);
    try {
      const st = await stat(abs);
      if (st.isFile()) {
        const data = await readFile(abs);
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
        res.end(data);
        return;
      }
    } catch { /* fall through */ }
    // SPA fallback
    try {
      const data = await readFile(join(DIST, 'index.html'));
      res.writeHead(200, { 'content-type': 'text/html' });
      res.end(data);
      return;
    } catch {
      res.writeHead(404); res.end('no dist — run npm run build'); return;
    }
  }

  // ---------------------------------------------------------------- api
  if (p === '/api/_stub/llm' && req.method === 'POST') {
    llmState = body?.state === 'up' ? 'up' : 'unset';
    return json(res, 200, { ok: true, llm: llmState });
  }
  if (p === '/api/health') return json(res, 200, { ok: true, version: 'stub-round6', connectors: { hub: 'up', flowsint: 'up', openplanter: 'up', archon: 'up', laya: 'up', jev: 'unset', llm: llmState, browser: 'unset' } });
  if (p === '/api/cases' && req.method === 'GET') return json(res, 200, { cases: [CASE, OLD_CASE] });
  if (p === `/api/cases/${CASE_ID}`) return json(res, 200, { case: CASE, stats: { entities: NODES.length, relations: EDGES.length, evidence: 0, tasks: 0 } });
  if (p === `/api/cases/${CASE_ID}/graph`) return json(res, 200, GRAPH);
  if (p === `/api/cases/${CASE_ID}/timeline` && req.method === 'GET') return json(res, 200, { events: EVENTS });
  if (p === `/api/cases/${CASE_ID}/timeline` && req.method === 'POST') return json(res, 201, { event: { id: 'ev-new', case_id: CASE_ID, ts: new Date().toISOString(), entity_id: null, kind: 'note', title: 'stub', detail: {}, source: null } });
  if (p === `/api/cases/${CASE_ID}/pivots`) return json(res, 200, { pivots: [] });
  if (p === `/api/cases/${CASE_ID}/suggestions/e-person` || p.startsWith(`/api/cases/${CASE_ID}/suggestions/`)) return json(res, 200, { pseudonyms: [], overlaps: [] });
  if (p.startsWith(`/api/cases/${CASE_ID}/coverage/`)) return json(res, 200, COVERAGE);
  if (p === `/api/cases/${CASE_ID}/monitors` && req.method === 'GET') return json(res, 200, { monitors });
  if (p === `/api/cases/${CASE_ID}/monitors` && req.method === 'POST') {
    const m = {
      id: `m-${monitorSeq++}`, case_id: CASE_ID,
      entity_id: String(body?.entity_id ?? ''), kind: String(body?.kind ?? 'hub_scan'),
      interval_hours: Number(body?.interval_hours ?? 24), created_at: new Date().toISOString(),
      last_run_at: null, next_run_at: null, last_new_hits: 0,
    };
    monitors.push(m);
    return json(res, 201, { monitor: m });
  }
  if (p === `/api/cases/${CASE_ID}/batch` && req.method === 'POST') {
    const csv = String(body?.csv ?? '');
    // mirrors nexus-server routes.rs batch_intake: one row per accepted line,
    // typed by content; `queued` is a count, `rows` carries the task ids
    const sniff = (l) => l.includes('@') ? ['email', 'email_waterfall']
      : /^person,/i.test(l) ? ['person', 'investigate']
      : /^[A-Za-z0-9._-]+$/.test(l) ? ['username', 'hub_scan']
      : ['person', 'investigate'];
    let skipped = 0;
    const rows = [];
    for (const [i, raw] of csv.split('\n').map((l) => l.trim()).entries()) {
      if (!raw) continue;
      const label = raw.replace(/^person,/i, '').trim();
      const [etype, task_kind] = sniff(raw);
      rows.push({ entity_id: `be-${Date.now()}-${i}`, label, etype, task_id: `bt-${Date.now()}-${i}`, task_kind });
    }
    if (rows.length === 0) skipped = 1;
    return json(res, 200, { queued: rows.length, rows, skipped });
  }
  if (p === `/api/cases/${CASE_ID}/intake` && req.method === 'POST') {
    // the subject is recorded; a run queues a task on the person
    return json(res, 201, { person: { id: 'e-person', label: String(body?.name ?? '') }, entities: [], task_id: body?.run ? 'task-intake' : null, note: 'recorded' });
  }
  if (p === `/api/cases/${CASE_ID}/dossier.csv`) {
    res.writeHead(200, { 'content-type': 'text/csv' });
    res.end('id,etype,label\ne-person,person,Alex Brown\ne-user1,username,abrown\n');
    return;
  }
  if (p === `/api/cases/${CASE_ID}/dossier.md`) { res.writeHead(200, { 'content-type': 'text/markdown' }); res.end('# Dossier\n\nStub dossier body.\n'); return; }
  if (p === `/api/cases/${CASE_ID}/brief.md`) { res.writeHead(200, { 'content-type': 'text/markdown' }); res.end('# Brief\n\nStub brief body.\n'); return; }
  if (p === `/api/cases/${CASE_ID}/tasks` && req.method === 'POST') {
    return json(res, 201, { task: { id: 'task-new', case_id: CASE_ID, kind: String(body?.kind ?? 'stub'), status: 'queued', target: body?.target ?? null, params: body?.params ?? {}, created_at: new Date().toISOString(), finished_at: null, summary: null, ingested: null } });
  }
  if (p === `/api/cases/${CASE_ID}/tasks` && req.method === 'GET') return json(res, 200, { tasks: [] });
  if (p === '/api/tasks' || p === `/api/tasks?case_id=${CASE_ID}` || p.startsWith('/api/tasks?')) return json(res, 200, { tasks: [] });
  if (p === '/api/stats/summary') return json(res, 200, { totals: { cases: 1, entities: NODES.length, lookups: 0, tasks: 0, triages: 0, sessions_today: 1 }, days: [], top_etypes: [], top_task_kinds: [] });
  if (p === '/api/stats/recent') return json(res, 200, { events: [] });
  if (p === '/api/archon/status') return json(res, 200, { up: false, sandboxes: [] });
  if (p === '/api/privacy.md') { res.writeHead(200, { 'content-type': 'text/markdown' }); res.end('# Privacy\n\nAuthorized use only.\n'); return; }

  // exposure assessment: one address on file that only a website vouched for
  if (p === `/api/cases/${CASE_ID}/exposure` && req.method === 'GET') {
    const cls = (id, name, outcome, needs = null) => ({
      id, name, question: name, weight: 0.1, outcome, score: outcome === 'exposed' ? 20 : null,
      summary: outcome === 'not_checked' ? 'not examined' : 'checked', needs,
    });
    const said = (globalThis.__confirmed ??= new Set());
    return json(res, 200, {
      person: { id: 'e-person', name: 'Alex Brown' }, generated_at: new Date().toISOString(),
      score: 20, label: 'low', examined: 1,
      classes: [
        cls('footprint', 'Account footprint', 'exposed'),
        cls('registrations', 'E-mail registrations', 'not_checked', 'only unconfirmed e-mail addresses are on file — confirm one to have it checked'),
      ],
      findings: [], chain: [], gaps: [],
      unconfirmed: said.has('e-email2') ? [] : [{ id: 'e-email2', label: 'alex.brown@example.org', etype: 'email' }],
      note: 'stub',
    });
  }
  const cm = p.match(/^\/api\/entities\/([^/]+)\/confirm$/);
  if (cm && req.method === 'POST') {
    (globalThis.__confirmed ??= new Set()).add(cm[1]);
    return json(res, 200, {
      entity: { id: cm[1], data: { origin: 'provided' } }, person: { id: 'e-person', label: 'Alex Brown' }, already: false,
    });
  }

  // breaches by entity
  const bm = p.match(/^\/api\/entities\/([^/]+)\/breaches$/);
  if (bm) return json(res, 200, bm[1] === 'e-email2' ? BREACH_HINT : BREACHES);

  // entities
  const em = p.match(/^\/api\/entities\/([^/]+)$/);
  if (em && req.method === 'GET') {
    const e = NODES.find((n) => n.id === decodeURIComponent(em[1]));
    if (!e) return json(res, 404, { error: 'entity not found' });
    return json(res, 200, { entity: e, relations: [], evidence: [], doc: null });
  }
  const evm = p.match(/^\/api\/entities\/([^/]+)\/evidence$/);
  if (evm) return json(res, 200, { evidence: [] });
  const docm = p.match(/^\/api\/entities\/([^/]+)\/doc$/);
  if (docm) return json(res, 200, { doc: '' });
  const docr = p.match(/^\/api\/entities\/([^/]+)\/doc\/render$/);
  if (docr) return json(res, 200, { doc: '# rendered' });
  if (p === '/api/relations' && req.method === 'POST') return json(res, 201, { relation: { id: 'r-new', case_id: CASE_ID, src: 'a', dst: 'b', rel: 'related_to', weight: 1, confidence: 1, source: null, evidence: null, created_at: new Date().toISOString() } });

  // monitors DELETE
  const dm = p.match(/^\/api\/monitors\/([^/]+)$/);
  if (dm && req.method === 'DELETE') {
    const i = monitors.findIndex((m) => m.id === dm[1]);
    if (i >= 0) monitors.splice(i, 1);
    return json(res, 200, { ok: true });
  }

  return json(res, 404, { error: `stub has no route: ${req.method} ${p}` });
});

server.on('error', (err) => {
  console.error(`STUB-ERROR port ${PORT}: ${err.message} — refusing to shadow a real service; pick another STUB_PORT`);
  process.exit(2);
});

server.listen(PORT, '127.0.0.1', () => {
  console.log(`STUB ${PORT} ${DIST}`);
});

export function closeStub() {
  server.closeAllConnections?.();
  server.close();
}
