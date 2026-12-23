# Qalarc OSINT Hub + NEXUS

Two layers, one investigation stack:

- **OSINT Hub** (this root) — web app wrapping local scanner CLIs behind a
  clean UI. Built 2026-09-06 on the repo catalog at `../public_repos/`.
- **NEXUS investigation workbench** (`nexus/`) — graph-first case management
  that consumes the hub (and flowsint, OpenPlanter, archon, laya, jev) to
  link entities, find connections, and produce evidence-backed dossiers and
  article briefs. See `nexus/docs/ARCHITECTURE.md`. Subject intake queues an
  investigation: **LLM-led** where the instance has a model key (`GLM_API_KEY`
  — a model reads what is known and chooses each next lookup, within budgets
  and rules fixed in code), otherwise the ordered pathway. An optional
  **browser reader** (`NEXUS_BROWSER`, off by default) reads the pages that
  answer only a real browser — LinkedIn, Facebook — with an on-server Chrome,
  logged out and as a visitor, which is what puts a profile's photo address on
  file for the reverse-image search.

```
NEXUS quickstart:
  cd nexus/webui && npm install && npm run build   # once
  scripts/run_nexus.sh                             # serves workbench on :8801
  # desktop (Tauri 2): cargo run -p nexus-tauri --features desktop
  # archon/agents:   add nexus/mcp/nexus_mcp.py as an MCP server (NEXUS_URL)
```

---

## OSINT Hub (root)

Web app that wraps local OSINT scanner tools behind a clean UI — to be hosted as a
qalarc.com project.

```
┌────────────────────┐        ┌─────────────────────────────────┐
│  frontend (SPA)    │  HTTP  │  FastAPI backend (port 8799)    │
│  frontend/         │ ─────► │  POST /api/scan → job → stream  │
│  single index.html │  SSE / │  jobs.py (threads, rate limit)  │
│  zero deps         │  poll  │  tools.py (runs scanners)       │
└────────────────────┘        │   ├ sherlock   (username→sites) │
                              │   ├ maigret    (incl. dating)   │
                              │   ├ phone      (number facts)  │
                              │   ├ ignorant   (retired)        │
                              │   └ searchphone (opt-in, keys)  │
                              └─────────────────────────────────┘
```

## Quickstart

```bash
scripts/setup.sh   # venv + API deps + pinned scanner pips (idempotent)
scripts/run.sh     # serves API + frontend at http://127.0.0.1:8799
```

## API

| Endpoint | What |
|---|---|
| `GET /api/health` | ok, version, tools_installed, auth_required |
| `GET /api/tools` | tool cards (installed state + setup hints) |
| `POST /api/scan` | single: `{"type":"username\|phone\|email","value":"...","tools":[...],"options":{...}}` · **multi (Case File)**: `{"type":"multi","value":{"name":...,"username":...,"phone":...,"email":...},"tools":[...],"options":{"timeout":10,"sites":[...]}}` → `{"job_id":...}` — any subset of the identifiers, tools auto-pair to each by kind. `name` is context only (nothing is scanned for it): it travels with the job and names the person when the case is handed to NEXUS |
| `GET /api/jobs/{id}` | snapshot: status, per-tool results — each `{tool, qtype, qvalue, status, found:[{site,url,tier,score,check?}], info:[{key,value\|url}], error}` — plus **`hits`**: the ranked, cross-tool merged list (`{qtype,qvalue,site,url,host,platform,handle,tools,tier,score,reason,check?}`) and **`verify`**: the page-check state (`{state: pending\|done, checked, confirmed, up, gone, blocked}`) |
| `GET /api/jobs/{id}/stream` | SSE: `snapshot` / `log` / `found` / `info` / `tool_done` / `job_done` / `hits_verified` events (all carry `qtype` on multi jobs) |
| `GET /api/jobs?limit=15` | recent jobs |
| `GET /api/soft-sites` | hosts that answer "found" for any username (seed + latest control probes), last probe time, staleness |
| `POST /api/calibrate` | queue a soft-404 control probe now (random handle through the username tools) → 202 |

- `found` = discovered accounts/profiles; `info` = structured intelligence (number facts — E164/Local/Country/Line type… — plus Google-dork "search pivot" links)
- identifier kinds: **username** → sherlock, maigret · **phone** → phone (the hub's own code; searchphone opt-in; phoneinfoga and ignorant retired) · **email** → holehe · **image** → revimg (reverse-image online discovery: Yandex/Bing/TinEye pages where the image appears — discovery only; face analysis stays in qalarc's own face-engine stack). Options: `engines` (list), per-engine caps built in.

**Ranking.** Scanners claim "found" whenever a profile URL answers like an existing page. `backend/hits.py` merges the per-tool lists by canonical profile URL, then tiers every hit:
`verified` (≥2 tools) · `likely` (one tool, reliable host) · `single` (one tool) · `weak` (host known to answer 200 regardless — login walls) · `filtered` (soft-404 host: it answered "found" for a random control handle; `backend/calibrate.py` re-measures those every `OSINT_SOFT_TTL`, 6 h). Tiers grade **existence**, not identity — an account with the handle is not necessarily the person; NEXUS scores that.
**Page check.** Right after a scan closes the hub fetches the top `OSINT_VERIFY_MAX` (60) hit pages itself and records `check.state` on each: `confirmed` (200 and the handle is on the page) · `up` (200, handle not in the HTML) · `gone` (404/410 — demoted to `weak`, shown but not counted) · `blocked` · `error`. It never delays the scan: the snapshot is readable at once and carries `verify.state: pending` until it lands.
**Handoff.** The page's **Open in NEXUS** posts `POST {nexus}/api/intake` with the subject and the job snapshot (after the page check) and opens the new case; NEXUS URL/API/token live in the page's Settings.

Auth: set `OSINT_HUB_TOKEN` → all scan/job endpoints require `Authorization: Bearer <token>`.
Rate limit: `OSINT_HUB_RATE_LIMIT` (default `20/hour` per IP); callers the hub can tell apart as its own — the NEXUS connector on loopback, or anyone holding `OSINT_HUB_TOKEN` — draw on `OSINT_HUB_RATE_LIMIT_TRUSTED` (default `120/hour`), because one ordered investigation is 8–10 scans. Concurrency: `OSINT_HUB_MAX_CONCURRENT` (default 2).
Full env reference: `backend/.env.example`.

## Tech stack

| Layer | What |
|---|---|
| API | Python 3 · FastAPI · uvicorn · pydantic (request validation) |
| Job engine | ThreadPoolExecutor job queue · per-tool subprocess execution with threading.Timer hard-kill (900s) · sliding-window rate limiter · atomic job persistence to `data/jobs/*.json` (200-file prune) · SSE streaming via cursor-based event log |
| Scanners | sherlock (username→400+ sites) · maigret (username→3000+ incl. dating) · **phone** (the hub's own code, in-process: number facts + Google-dork pivots) · ~~phoneinfoga~~ (retired — a prebuilt binary nothing here builds) · ~~ignorant~~ (retired — false positives) · holehe (email→120+ services via password-reset flows) · **revimg** (reverse-image online discovery via PicImageSearch: Yandex/Bing/TinEye — `backend/runners/revimg.py`) · searchphone (opt-in, API keys) |
| Output parsing | ANSI-stripped stdout parsers per tool (`[+]`-line grammar, tool-specific require-url rules, legend-line filters, key/value info extraction for an opted-in phoneinfoga) |
| Frontend | single-file vanilla JS + CSS — zero dependencies, no build step, SSE with 1.5s polling fallback when authed, steddi engineering-drawing art style (blueprint grid, film grain, laser scanline, mono dossier labels) |
| Deploy model | frontend → any static host (Cloudflare Pages) · backend → any host with the scanner CLIs · API base URL configurable at runtime in the UI |

## Hosting on qalarc.com

The **frontend** is a single static file → deployable to Cloudflare Pages (see
`~/projects/qalarc.ai/CLOUDFLARE_DEPLOYMENT.md` for account specifics):
either its own Pages project (`osint.qalarc.com`, project `qalarc-osint`) or a
route under the main site. The API base URL is set at runtime in the UI
(Settings ⚙ → API base).

**Search on the public lite engine is private.** Set the Pages secret
`OSINT_ACCESS_KEY` on the project; `/api/lite/check` and `/api/lite/pivots`
answer 401 until the request carries it (`Authorization: Bearer`). In the page
it is entered once (Settings ⚙ → access key) and doubles as the NEXUS token
for the default NEXUS API, so **Open in NEXUS** needs no second key. The hub's
MCP server reads the same key as `OSINT_ACCESS_KEY`.

The **backend cannot run on Cloudflare Pages** (it spawns local scanner processes).
Options, in order of sanity:
1. VPS / home server with `scripts/setup.sh` + systemd unit, fronted by cloudflared tunnel
   or a reverse proxy with TLS (`OSINT_HUB_TOKEN` set, `OSINT_HUB_CORS=0`).
2. Tailscale-only deployment (bind 127.0.0.1, expose via Tailscale Serve) — private use.

**Before any public exposure:** set `OSINT_HUB_TOKEN`, keep rate limits low, and read the
legal note below. A public "scan anyone" endpoint is an abuse magnet — this is why auth
ships disabled-but-recommended for localhost, and mandatory in the deploy checklist above.

## Tools & quirks (learned during integration, 2026-09-06)

- **sherlock**: `--site` limits scope (used for fast tests); output parsed from `[+] Site: url` lines. Always run with `--no-txt` (without it sherlock drops a `<username>.txt` report into its working directory — for a service, the repo root; tracked `torvalds.txt`/`fivelidz.txt`/`borogrove.txt` are old litter of this kind) and `--local` (the site list bundled with the installed version; the hub does both).
- **maigret**: needs `--no-autoupdate --no-recursion --no-extracting --no-progressbar` for
  bounded web-service runs; its DB builds on first run (slow first scan is normal). Covers
  Tinder/Badoo/MeetMe/AFF — powers the Dating tab (client-side domain filter).
- **phone**: the hub's own code (`tools.phone_facts`, in-process — nothing is downloaded or run). Number formats (Raw local/Local/E164/International), country, line type, the carrier range a prefix was assigned to (labelled as such — porting moves numbers), the area of a landline, timezone, then 45 Google-dork `search pivot` links: the same 45 phoneinfoga returned (info items capped at 80).
- **phoneinfoga**: **retired — not run** unless `OSINT_ENABLE_PHONEINFOGA=1`; a request naming it is answered by `phone`. It was a prebuilt Go binary in `backend/bin/` that `scripts/setup.sh` used to download from a GitHub release (2026-02): nothing in this repository builds it, so nothing here can say what it is. Read as text (2026-12-20) it embeds a web UI that reports to analytics.crvx.fr and calls ip2c.org. A copy left in `backend/bin/` is unused once the hub runs this version.
- **holehe**: email → registered-account checks on 120+ platforms via password-reset flows (~10-60s per email). `[+]` = registered (parsed as found); `[x]`/`[-]` lines filtered out. Run through `backend/runners/holehe_noupdate.py`, not its console script: holehe 1.61's `maincore()` asks pypi.org for a newer version before it reads its arguments and, if there is one, runs `pip3 install --upgrade holehe` in place and exits without scanning. The runner runs the same `main()` with that one function replaced; the package itself is untouched. Upgrade deliberately with `.venv/bin/pip install --upgrade holehe`. NEXUS passes `options:{quiet:true}`: the runner then drops the five site checks that can reach the address's owner (password-recovery requests on Adobe, mail.ru, OK.ru and Samsung; Discord's, which is a real sign-up attempt).
- **No scanner installs code or changes what it probes mid-job** (read from the installed packages as text, 2026-12-20): holehe self-updates as above; sherlock downloads the live site list from GitHub at the start of every run unless given `--local` (the hub does); maigret updates its list unless given `--no-autoupdate` (the hub does). maigret also turns TLS verification off in its `--submit` mode and prints referral links — neither is on the hub's path. `tests` (`backend/test_hits.py`, `NoSelfUpdate`) holds these in place. phoneinfoga is a prebuilt Go binary (`(devel)`, 2024-02) whose build cannot be verified from here.
- **ignorant**: **retired — not run** unless `OSINT_ENABLE_IGNORANT=1`. Its Instagram check
  counted any reply but "No users found" as registered, so every number came back
  "registered on instagram.com", and its Amazon/Snapchat checks no longer answer (last
  released 2021-03; it also upgrades itself from PyPI on every run when a newer version
  appears). Verified 2026-12-20 on numbers nobody owns.
- **searchphone**: disabled unless `SEARCHPHONE_ENABLED=1` + API keys (see
  `../public_repos/osint/searchphone/example.env`).

## MCP — agent access (`mcp/server.py`)

AI agents can drive the hub directly. The server auto-detects the best backend:
`$OSINT_HUB_URL` → local full backend (`127.0.0.1:8799`) → live lite engine (`https://osint.qalarc.com`).

| Tool | What it does |
|---|---|
| `osint_status()` | connected hub, mode (full/lite), installed tools |
| `osint_case(username?, phone?, email?, image_url?, max_wait)` | **the one-call case scan** — any mix of subjects, per-subject findings |
| `osint_username/phone/email(...)` | focused single-subject scans |
| `osint_image_search(image_url)` | reverse-image discovery (pages where the photo appears) |
| `osint_dating(username)` | dating-platform sweep (maigret, full backend only) |
| `osint_search_pivots(topic, kind="topic"\|"person")` | instant search launchers — works with NO hub (quick topic/name lookups) |

Run: `backend/.venv/bin/python mcp/server.py` (stdio, MCP SDK v2). Env: `OSINT_HUB_URL`, `OSINT_HUB_TOKEN`.
Note: sends a browser-ish User-Agent (Cloudflare bot protection 403s default Python UAs on osint.qalarc.com).

Register (opencode/qalcode, `~/.config/opencode/opencode.jsonc` → `mcp`):
```jsonc
"osint-hub": {
  "type": "local",
  "command": ["/abs/path/to/qalarc_osint/backend/.venv/bin/python",
               "/abs/path/to/qalarc_osint/mcp/server.py"],
  "enabled": true, "timeout": 300000
}
```
Claude Code: `claude mcp add -s user osint-hub -- <python> <mcp/server.py>`

## Legal / responsible use

Username and phone lookups surface **publicly posted** profiles. Use for exposure
assessment, identity verification, anti-fraud and authorized research. Respect platform
ToS (automated enumeration may violate them), GDPR/CCPA rights of data subjects, and local
law. Not for stalking, harassment, or doxxing. If hosting publicly, publish a purpose
statement and a takedown contact.

## Files

```
backend/    app.py (API+SSE) · jobs.py (job manager) · tools.py (scanner registry) · .venv/
frontend/   index.html (single-file SPA)
scripts/    setup.sh · run.sh
data/       server.log · jobs/ (persisted job JSON, pruned at 200)
```
