#!/usr/bin/env node
/* Calibrate the lite edge engine's site list against reality.
 *
 * A soft-404 site answers "found" for a username nobody owns. This fires N
 * random handles at a deployed lite engine and reports every platform that
 * lit up — those must come out of SITES in functions/api/[[path]].js (or get
 * a sniff rule). Run it whenever a scan starts producing accounts that are
 * not real.
 *
 *   node scripts/lite_calibrate.mjs [base_url] [rounds]
 *   env OSINT_ACCESS_KEY=<key> when the engine is gated (the default).
 */
const base = (process.argv[2] || 'https://osint.qalarc.com').replace(/\/+$/, '');
const rounds = Math.max(2, Number(process.argv[3] || 3));
const UA =
  'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36';

const rnd = (n) =>
  Array.from({ length: n }, () => 'abcdefghijklmnopqrstuvwxyz0123456789'[Math.floor(Math.random() * 36)]).join('');

const counts = new Map();
let fired = 0;
for (let i = 0; i < rounds; i++) {
  const user = 'z' + rnd(10);
  const res = await fetch(`${base}/api/lite/check`, {
    method: 'POST',
    headers: {
      'content-type': 'application/json',
      'user-agent': UA,
      ...(process.env.OSINT_ACCESS_KEY ? { authorization: `Bearer ${process.env.OSINT_ACCESS_KEY}` } : {}),
    },
    body: JSON.stringify({ value: user }),
  });
  if (!res.ok) {
    console.error(`HTTP ${res.status} for control ${user}: ${(await res.text()).slice(0, 200)}`);
    process.exit(1);
  }
  const { found } = await res.json();
  fired += found.length;
  for (const f of found) counts.set(f.site, (counts.get(f.site) || 0) + 1);
  console.log(`control ${user} → ${found.length} false "found": ${found.map((f) => f.site).join(', ') || 'none'}`);
}
console.log(`\n${rounds} control probes, ${fired} false positives total`);
for (const [site, n] of [...counts].sort((a, b) => b[1] - a[1])) {
  console.log(`  ${n}/${rounds}  ${site}${n === rounds ? '   ← always fires for a nonexistent user: remove or add a sniff rule' : ''}`);
}
process.exit(fired === 0 ? 0 : 2);
