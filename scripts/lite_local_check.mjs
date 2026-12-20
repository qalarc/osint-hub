#!/usr/bin/env node
/* Exercise the lite edge engine (functions/api/[[path]].js) in Node — no
 * Cloudflare, no deploy — before pushing it to Pages.
 *
 *   OSINT_ACCESS_KEY=<key> node scripts/lite_local_check.mjs
 *
 * Checks the access gate (unconfigured / missing / wrong / valid key), the
 * Medium page sniff (with fetch stubbed), and with a valid key fires one
 * control probe: a random handle must come back with zero "found" platforms.
 * Exit 0 = all good. The deployed engine has its own check from the edge:
 * `node scripts/lite_calibrate.mjs` (same key).
 */
import { pathToFileURL } from 'node:url';

const key = process.env.OSINT_ACCESS_KEY ?? 'test-key-' + Math.random().toString(36).slice(2);
const mod = await import(pathToFileURL(new URL('../functions/api/[[path]].js', import.meta.url).pathname).href);

const ORIGIN = 'https://osint.qalarc.com';
const call = async (path, { method = 'GET', body, bearer, env } = {}) => {
  const request = new Request(ORIGIN + path, {
    method,
    headers: {
      'user-agent': 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36',
      ...(body ? { 'content-type': 'application/json' } : {}),
      ...(bearer ? { authorization: `Bearer ${bearer}` } : {}),
    },
    ...(body ? { body: JSON.stringify(body) } : {}),
  });
  const res = await mod.onRequest({ request, env, params: { path: path.replace('/api/', '') }, waitUntil() {} });
  let json = null;
  try { json = await res.json(); } catch { /* non-JSON */ }
  return { status: res.status, json };
};

let bad = 0;
const check = (name, cond, detail = '') => {
  if (!cond) bad += 1;
  console.log(`${cond ? '✓' : '✗'} ${name}${detail ? `  — ${detail}` : ''}`);
};

// ---- gate ------------------------------------------------------------------
let r = await call('/api/health', { env: {} });
check('health is open and reports the search mode', r.status === 200 && r.json?.search === 'unconfigured' && r.json?.auth_required === true, JSON.stringify(r.json));

r = await call('/api/lite/check', { method: 'POST', body: { value: 'someone' }, env: {} });
check('no key configured → 401 search_unconfigured', r.status === 401 && r.json?.code === 'search_unconfigured', JSON.stringify(r.json));

const env = { OSINT_ACCESS_KEY: key };
r = await call('/api/health', { env });
check('health reports key-gated search', r.status === 200 && r.json?.search === 'key', r.json?.search);

r = await call('/api/lite/check', { method: 'POST', body: { value: 'someone' }, env });
check('anonymous search → 401 search_private', r.status === 401 && r.json?.code === 'search_private', JSON.stringify(r.json));

r = await call('/api/lite/pivots', { method: 'POST', body: { value: '+61 400 000 000' }, env, bearer: 'wrong' });
check('wrong key → 401', r.status === 401, JSON.stringify(r.json));

r = await call('/api/lite/check', { method: 'POST', body: { value: 'not a valid handle!' }, env, bearer: key });
check('valid key + bad handle → 400 (reached validation)', r.status === 400, JSON.stringify(r.json));

// ---- Medium page sniff (no network: fetch is stubbed) ------------------------
// From the Workers edge medium.com answers 200 for ANY handle. A control probe
// run on a home line cannot see it (403 for a missing handle there), so the
// two page shapes the edge serves are replayed here.
const realFetch = globalThis.fetch;
let medium = { status: 200, body: '' };
globalThis.fetch = async (input) => {
  const url = String(input instanceof Request ? input.url : input);
  return url.startsWith('https://medium.com/')
    ? new Response(medium.body, { status: medium.status, headers: { 'content-type': 'text/html' } })
    : new Response('', { status: 404 });                      // every other site: missing
};
const mediumHit = async () => {
  r = await call('/api/lite/check', { method: 'POST', body: { value: 'someone' }, bearer: key, env });
  return r.status === 200 && (r.json?.found ?? []).some((f) => f.site === 'Medium');
};
medium.body = '<!doctype html><html><head><title>Medium</title></head><body>generic page that still mentions @someone</body></html>';
check('medium: generic 200 page → not found', !(await mediumHit()));
medium.body = '<meta property="og:title" content="Someone – Medium"/>';
check('medium: 200 with one marker only → not found', !(await mediumHit()));
medium.body = '<meta property="og:title" content="Someone – Medium"/><meta name="description" content="Read writing from Someone on Medium."/>';
check('medium: 200 with both profile markers → found', await mediumHit());
medium = { status: 403, body: '' };
check('medium: 403 → not found', !(await mediumHit()));
globalThis.fetch = realFetch;

// ---- control probe -----------------------------------------------------------
const user = 'z' + Array.from({ length: 10 }, () => 'abcdefghijklmnopqrstuvwxyz0123456789'[Math.floor(Math.random() * 36)]).join('');
r = await call('/api/lite/check', { method: 'POST', body: { value: user }, env, bearer: key });
const found = r.json?.found ?? [];
check('valid key → control handle comes back empty', r.status === 200 && found.length === 0,
  `HTTP ${r.status} · false "found": ${found.map((f) => f.site).join(', ') || 'none'}`);

console.log(bad === 0 ? '\nlite engine: all checks passed' : `\nlite engine: ${bad} check(s) failed`);
process.exit(bad === 0 ? 0 : 1);
