# NEXUS — Integration Notes

Per-connector status: what is verified against the real service, what is
best-effort, and how to configure each.

## qalarc OSINT hub (`hub`)

- **Status: verified** — this repo's own backend (`backend/app.py`, `:8799`).
- Config: `NEXUS_HUB_URL` (default `http://127.0.0.1:8799`), `OSINT_HUB_TOKEN`.
- Flow: `POST /api/scan {type:"multi", value, tools, options:{}}` → 202
  `{job_id}` → poll `GET /api/jobs/{id}` → ingest `results[].found[]` /
  `results[].info[]`. Tools per scan kind: username→sherlock+maigret,
  phone→phone (the hub's own number facts + search pivots — `phoneinfoga`, a
  prebuilt binary, and `ignorant`, which reported every number as registered on
  Instagram, are retired in the hub), email→holehe, image→revimg. E-mail scans pass
  `options:{quiet:true}`: the hub drops the five holehe checks that can reach the
  address's owner (password-recovery requests: Adobe, mail.ru, OK.ru, Samsung; and
  Discord's, a real sign-up attempt). NEXUS never notifies a subject.
- Ingest: entity per hit (dedup via normalized key), relation `uses` from the
  scanned entity, evidence per hit with tool+URL provenance.

## flowsint (`flowsint`) — VERIFIED LIVE 2026-09-22

- **Status: working end-to-end** (register → token → investigation+sketch →
  node sync → enricher launch → graph ingest; live test: `domain_to_subdomains`
  on qalarc.com → 3 subdomain entities + relations ingested).
- Config: `FLOWSINT_URL` (e.g. `http://127.0.0.1:5173`). Docker bring-up:
  `git clone https://github.com/reconurge/flowsint && cd flowsint && cp .env.example .env`
  (+ flowsint-api/core/app/.env), set AUTH_SECRET / MASTER_VAULT_KEY_V1 /
  NEO4J_PASSWORD, then `sudo docker compose -f docker-compose.prod.yml -p flowsint up -d`
  (~170 MB RAM total). Stack footprint verified tiny.
- **API notes (from live openapi.json):** auth is `POST /api/auth/token`
  (OAuth2 password form; register once via `POST /api/auth/register` — email
  must NOT be a special-use domain like `.local`); enrichers launch via
  `POST /api/enrichers/{slug}/launch {sketch_id, node_ids}` where node ids
  are **neo4j elementIds** (`4:<db>:n`, resolved from the graph after
  nodes/add); graph reads use keys **`nds`/`rls`**; nodes must carry their
  **typed primary property** (`Domain.domain`, `Ip.address`, `Phone.number`,
  `Username.value`, …) or the graph endpoint 500s on pydantic validation.
- Real enricher slugs: `domain_to_subdomains/dns/whois/asn`, `ip_to_asn/domain/
  intelligence/ports`, `email_to_breaches/gravatar/domains`,
  `username_to_socials_maigret/socials_sherlock`, `org_to_infos/domains/asn`,
  `website_to_crawler/links/webtrackers/text`, `cryptowallet_to_transactions/nfts`.
- Bridge state: `nexus/data/flowsint-bridge.json` (service creds + token +
  per-case investigation/sketch/node maps).

## OpenPlanter (`openplanter`)

- **Status: subprocess bridge** — runs the upstream CLI agent headlessly.
- Install (one-time):
  `git clone https://github.com/ShinMegamiBoson/OpenPlanter && cd OpenPlanter/agent && pip install -e .`
  (or point `OPENPLANTER_BIN` at the binary). `OPENPLANTER_PROVIDER=ollama`
  switches it to local models.
- Per task: fresh workspace `nexus/data/workspaces/<case>/<task>/`, run
  `openplanter-agent --task "<question>" --workspace <dir> --headless --no-tui`
  (20 min cap), then ingest: artifacts → evidence + `document` entities;
  regex sweep (emails, phones, domains, IPv4, wallets, profile-URL
  usernames) → candidate entities linked `derived_from`.
- **Local ollama mode** (`OPENPLANTER_PROVIDER=ollama`): also passes
  `--model` + `--reasoning-effort none`. Defaults to the **abliterated
  4.7 flash** under the native alias `glm-4.7-flash-abl:base`
  (`ollama cp` from the hf.co GGUF — hf.co/ names make OpenPlanter's
  resolver route to the wrong provider; override
  `OPENPLANTER_OLLAMA_MODEL`). Hard-won model notes: OpenPlanter
  needs **native OpenAI tool_calls** — ollama 400s for non-tools models
  ("does not support tools"/"does not support thinking"); thinking models
  (glm-4.7-flash stock, qwen3.8, ornith) stall its parser with empty
  responses; use a tools-capable model with reasoning disabled.
  **CPU reality check (verified):** the agent loop completes its 20-min cap
  without finishing even with a 3B model on this GPU-less box — production
  research runs want a GPU or a remote provider key
  (`openplanter-agent --configure-keys`). The bridge itself (spawn, args,
  provider/model, log streaming, timeout kill, artifact ingest) is proven.

## Usage analytics & delivery (operator-private, 2026-09-23)

- Tracked: case_create, entity_add (etype + the searched value), task_run
  (kind + target), triage (engine), merge_preview, relation_add. Sessions are
  salted per-boot hashes — raw IPs never stored.
- **Never public**: `/api/stats/summary` + `/api/stats/recent` require the
  instance's `NEXUS_TOKEN`; tokenless instances (public demo) serve no stats
  at all.
- Delivery: `nexus/data/usage-events.jsonl` (append-only tail) →
  `nexus-usage-deliver.service` inserts into the concierge hub's events table
  (`source='nexus'`, kind `osint-<event>`, message = the lookup) — visible in
  the concierge feed. Optional `USAGE_WEBHOOK_URL` env POSTs each event
  (fire-and-forget, 3s) to any pipeline endpoint.

## Subject intake & the two investigations

- **Intake** — `POST /api/cases/{id}/intake` / `POST /api/intake` (UI: "＋
  subject"; the osint hub's **Open in NEXUS** posts it too): one form for
  everything known about a person — name, aliases, usernames, emails, phones,
  domains, photo URLs, location, notes, plus a finished hub scan (`hub_job` /
  `hub_snapshot`). Identifiers link to the person (`uses` 0.9). A profile's
  address pasted among the usernames (`https://au.linkedin.com/in/…`, any
  platform the name search knows) is filed as the handle and as its profile,
  so the investigation reads it — the shortest route when the profile is the
  starting point. `run:true`
  queues an investigation — `driver` picks which (2026-12-21): `auto` (the
  default) LLM-led where a model key is configured, else the ordered pathway;
  `agent` LLM-led; `pipeline` ordered. `agent: {max_turns?, max_actions?,
  max_searches?, max_minutes?, tools?, seed_names?, seed_sweep?}` bounds the LLM-led run.
- **`investigate`** on a `person` — the ordered pathway, each step a log line:
  ① anchors — for each e-mail: registrations (holehe, quiet), gravatar, HIBP
  (with a key), **the GitHub account whose commits carry the address**
  (`search/commits q=author-email:`, key-less — the one route from an e-mail to a
  GitHub login and the name typed on its commits), **infostealer logs** (Hudson
  Rock's free lookup — the breach class that needs no paid key); for each phone:
  the hub. ② name discovery (GitHub full-name search, Bluesky, Mastodon, Stack
  Overflow, Codeberg, web results) ③ pattern candidates derived from the name ④
  sweep of every handle through the hub ⑤ profile enrichment (display name,
  avatar, bio, links, website, employer, published e-mail) ⑥ **pivots from the
  subject's own websites** — the sites their vouched profiles list are read for
  e-mails, phones and the accounts the owner claims (rel="me", h-card,
  schema.org sameAs); new handles are swept once more ⑦ identity scoring, the
  photos on file searched (so the photo exposure class is examined) and pivots. A handle nobody vouched for gets a fast first pass (sherlock only);
  supplied, linked or name-confirmed handles get the full site list.
- **`link_names`** on a `username` — handle-first: sweep the handle, read its
  profiles, pull or confirm the name behind it, then investigate that person.
- **`email_waterfall`** on an `email` — registrations → profiles → handles.
- **`person_sweep`** — steps ③–⑥ only (kept for the coverage tab + monitors).
- **`agent_investigate`** on a `person` (2026-12-21) — the LLM-led
  investigation. A model reads what the case knows and chooses each next
  lookup — a web search, a page to read, a handle to sweep or enrich, a check
  on the subject's own e-mail or phone — until it says it is done or a budget
  runs out (14 turns, 30 actions, 10 searches, 12 minutes — the model's
  minutes, the seed runs before the clock; per-intake params can lower them,
  the hard ceilings are double). Seed without the model:
  e-mail and phone anchors, one name search, the light pass over the handles
  it found, the profiles behind the ones that have some, identity scoring. The
  model is shown what the seed did before its first turn. The model
  drives, the code verifies: actions are checked against the registry before
  they run; the e-mail, phone and image tools take the subject's own
  identifiers only — an address merely listed on a website is refused until
  an analyst confirms it (the ✓ beside it in the exposure tab or the
  inspector, `POST /api/entities/{id}/confirm`, `nexus_confirm`; one typed in
  at intake counts from the start); identity scoring stays with the deterministic
  scorer; fetched text is data, never instructions. A handle swept with the
  light pass gets the full site list once identity vouches for it, or when
  the model asks for it with a reason (`full: true`; at most twice a run). A
  page that refuses fetchers — LinkedIn and Facebook answer only real
  browsers, whatever the request calls itself — is answered with what the
  search engine holds of that page: a title and a short summary, labelled.
  With the **browser reader** on (`NEXUS_BROWSER=auto`, or the `browser` field
  in Settings; off by default), those two are read by a Chrome started on the
  server instead: logged out, a fresh profile per read, in a window on Xvfb
  where the network turns a headless browser away, landed on the network's
  front page first. Inside the page every request to another host is refused;
  a sign-in wall or a security check ends the read and the answer says so.
  The same reader enriches LinkedIn and Facebook profiles — the name,
  headline, location and about that a profile states in its own metadata,
  and the address of its picture, which is filed as the subject's photo once
  identity has vouched for the profile. The run then searches the subject's
  unsearched photos itself (at most twice), so the photo exposure class is
  examined. Reads are paced — one at a time, four seconds apart, at most six
  of one network in ten minutes, six per run — and a page held back for pace
  is "not read yet", not refused. A
  page that reads comes back with the other pages of its site it links to, so
  the model follows real links instead of guessing addresses. What the model
  passes is checked before anything is asked of the network (2026-12-23): a
  placeholder — "string" for a type, the words of the advice, "John Doe",
  "example.com" — is refused, nothing is filed and no quota is spent. A web
  search that has stopped answering for good (a spent quota, a rate limit) is
  not called again in that run: the model is told once. A "finished" said
  after nothing it asked for succeeded is recorded as that, beside its
  summary — and two turns of nothing end the run of their own accord. Every turn
  is on the timeline (`agent_step`) and in the console with its reason; the
  summary becomes the person's narrative and an "Investigation notes"
  article — asked for once more when a run stops short of the model's last
  words, and failing that written by NEXUS from the record, labelled as such. Needs `GLM_API_KEY`
  — without one the task errors at once and intake's `auto` runs the ordered
  pathway instead. Its web results are filed as evidence and read by the
  exposure assessment's web-mentions class.
- Results model: one `social_profile` per (handle, platform) hung off the
  `username` with `has_profile`; the handle carries `identity_score`
  (0–100), `identity_verdict` and the `identity_signals` behind it. The UI
  folds candidates identity has not vouched for (score < 70) into ▾ boxes.
- **How identity is scored** (a heuristic, 0–100, the signals are on every
  handle): supplied by the analyst +55 · linked from a profile of the subject
  +45 (−45 when that profile shows someone else's name) · found by name search
  +45 · a profile that publishes the subject's name +30 · the handle *is* the
  name +20 (contains it +15, one name token +6) · bare first/last name −20 ·
  the name plus another word ("brendaneich-sudo") −35 · platforms that light
  up for most candidates −25 — only −10 once a profile of the handle shows the
  name, and not at all for a name-search hit confirmed that way · a profile
  showing another person's name −45. ≥70 likely-match, 40–69 possible-match,
  below noise. A display name is public text, not proof: "likely" means *this
  account publishes the subject's name* — confirm before acting on it.
- **Exposure assessment** — `GET /api/cases/{id}/exposure?person=` (Markdown:
  `/exposure.md`; UI tab *exposure*; MCP `nexus_exposure`). What a stranger can
  learn about a person, read off the case — nothing is fetched, so the same case
  always reads the same. Ten classes, each marked **exposed / clear / not
  examined**, with the rule borrowed from ARTEX: *a class with no entry is
  unexamined, never clean* (no HIBP key → breach exposure is "not examined",
  not "no breaches"). Findings carry severity (critical → low), evidence and the
  fix, worst first. The **chain** is the shortest route on file from the bare
  name to the most private fact (name → account → website → e-mail / phone).
  Score 0–100 = weighted mean over the examined classes (linkability .25, breach
  .15, stealer logs / registrations / code / footprint / disclosure .10 each,
  website / photo .05). The photo class reads the hub's page check, not the
  search's count: a reverse-image search lists pages with the photo *or ones
  like it*, and only a page whose own markup names the photo's address counts
  as carrying it (8 points each); the rest are reported as look-alikes the
  search ties to the face, worth 5 in all and never as the photo appearing
  there — a copy kept under another address is not seen by that check, and the
  finding says so. People-search is listed but never counted, and so
  are web mentions (weight 0): since 2026-12-21 those are read off search
  evidence — a result Jev grades as being about the subject (≥0.8) counts as
  exposed, an ungraded name mention as unconfirmed, and with no Jev key a
  result that does not carry the name leaves the class "not examined". A
  heuristic, labelled as one.
- **GitHub quota.** Name discovery, profile reads and the commit search use the
  key-less GitHub API: 60 core + 10 search requests an hour per IP, shared by every process
  on the machine. A deep investigation makes more than 60 profile reads, so
  late reads answer 403 (logged, skipped) until the hour turns. Set
  `GITHUB_TOKEN` (read-only, no scopes needed for public data) on nexus-server
  for 5,000/hour.
- Authorized use only.

## Public demo topology (updated 2026-12-20)

- **Search is private (2026-12-19).** On an instance without `NEXUS_TOKEN`,
  every non-GET under `/api` from a caller that is not a trusted local
  connection answers 401 (`search_private` / `read_only`) while GETs stay open.
  On an instance *with* `NEXUS_TOKEN`, every route but `/api/health` needs it
  (`Authorization: Bearer`), viewing included — a token there makes the
  instance key-holder-only. Give people the token (Settings → nexus_token) — or
  set `NEXUS_PUBLIC_SEARCH=1` to deliberately opt out.
- **No model key on the sandbox (2026-12-21).** `nexus-demo.service` carries
  only `NEXUS_TOKEN`, so `llm` is unset there: intake's `auto` runs the ordered
  pathway, `agent_investigate` errors with a clear message, and the workbench
  does not offer the LLM-led action. The model key and base are
  environment-only (`GLM_API_KEY`, `GLM_API_BASE`): the runtime overlay a
  key-holder can write through Settings does not accept them, so nobody can
  point the shared sandbox at a model host of their own. (A Jev key can be
  brought through Settings, as before.)
- **https://nexus.qalarc.com** — workbench UI, Cloudflare Pages project
  `nexus` (direct upload, production = branch `main`):
  `wrangler pages deploy <dir> --project-name nexus --branch main`, where
  `<dir>` is a copy of `nexus/webui/dist` in a folder with no `wrangler.toml`
  (the repo root's names a different project); `CLOUDFLARE_API_TOKEN` from
  qalarc.ai/.dev.vars. The two tunnel hosts below serve `nexus/webui/dist`
  from the main checkout themselves — a Pages deploy does not update them.
- **https://osint.qalarc.com** — the hub's public page: Pages project
  `qalarc-osint`, GitHub-connected (`qalarc/osint-hub`, production = `main`,
  no build command, output `frontend/`, the lite API from `functions/`). Its
  search is private: the project secret `OSINT_ACCESS_KEY` is the key
  (`Authorization: Bearer`); without it `/api/lite/*` answers 401.
- **https://nexus-api.qalarc.com** — sandbox API (:8802) via the **named
  tunnel `nexus`** (`cloudflared-nexus.service`, run token in
  `~/.config/cloudflared/nexus.env` 0600; ingress managed remotely via the
  `CLOUDFLARE_TUNNEL_TOKEN` API token). `NEXUS_TOKEN` comes from
  `~/.config/nexus/demo-env` and is the *same key* as the hub's
  `OSINT_ACCESS_KEY`, so the hub's **Open in NEXUS** signs the new tab in with
  the key the analyst already entered. NO operator secrets (`JEV_API_KEY=
  sentinel` defeats the ~/.secrets fallback — triage runs heuristic until a
  visitor brings their own Jev key in Settings, which lands in the demo
  overlay and flips jev up). Key holders can read every case on the sandbox,
  including each other's — it is a shared space, not a private one.
- **https://workbench.qalarc.com** — private instance (:8801) on the same
  tunnel; bearer-token gated (`NEXUS_TOKEN` in `~/.config/nexus/env`).
- `qalarc.ai/projects/nexus/demo-endpoint.json` pins the sandbox URL; the
  landing page reads it at load and auto-connects — and now needs the key.
  (Quick-tunnel watcher retired 2026-09-23 — re-enable `nexus-demo-watch.service`
  only if the named tunnel is gone.)

## archon (`archon`)

- **Status: verified** against tulpa_platform `pillars.py` (2026-09):
  `GET/POST {ARCHON_URL}/api/sandboxes`, `POST {ARCHON_URL}/api/ask`
  `{question, sandbox_id?, top_k?} → {answer, citations, backend, found}`.
- Config: `ARCHON_URL` (default `http://127.0.0.1:7843`). Down archon never
  fails a case operation — degrades like every tulpa pillar.
- `archon_ground` task: answer + citations attached as evidence and appended
  to the entity's wiki doc Sources.
- `archon/push_case`: ensures sandbox `nexus-<slug>` (grounding corpus for
  chanalyse drafting). NOTE: the verified archon surface has no
  content-upload endpoint, so push currently creates/returns the sandbox;
  dossier hand-off goes through archon's own library import. Documented
  limitation, not a silent one.

## laya (`laya`)

- Config: `LAYA_URL` → `POST {url}/predict {"domain":"osint-grading", "state", "questions"}`.
- Datasets already exist (monitor-triage 1207, osint-grading 602, rfai-feed
  402, gmux-routing 554 rows). Register a fine-tuned checkpoint via the laya
  finetune MCP (`finetune_eval` gate → `finetune_register`) and point nexus
  at it.
- Decisions logged to `NEXUS_LAYA_LOG` (default
  `nexus/data/laya-decisions.jsonl`) → future `nexus-triage` fine-tune rows.

## jev (`jev`) — TypeSafe AI calibrated decisions

- **Status: verified** — `POST https://api.typesafe.ai/v1/systemone`
  `{"state", "model":"jev-latest", "questions":{name:{type:choice|score|noul,
  instructions, criteria?}}}`, Bearer `JEV_API_KEY` (fallback
  `TYPESAFE_API_KEY` env, else `~/.secrets/typesafe.env`).
- Key input: **user-suppliable** — settings modal (webui) → `POST
  /api/admin/config` → persisted to `nexus/data/config.json` (0600). Never
  logged; redacted in admin responses.
- Used for: lead triage (top-25, buffer-unordered 8, 30 s budget), merge
  preview gray band (0.82–0.97 similarity → one `noul` "same real-world
  entity?" question; ≥0.8 auto-merge offer / 0.5–0.8 review / <0.5 discard),
  hub-hit noise gate (flag, never drop), claim-support grading in briefs.
- Unset key or any error → silent fall-through to the next engine in the
  chain (laya → heuristic).

## websearch

Pure URL builders (no scraping): Google/DDG/Bing/news/Wikipedia/Reddit/
YouTube plus per-etype dorks (crt.sh, urlscan, shodan, abuseipdb,
blockchair, haveibeenpwned, LinkedIn, OpenCorporates). Emitted as note
entities + timeline; the UI opens them externally.

The real search (2026-12-20): where `GLM_API_KEY` is set, the same key opens
Z.AI's search MCP (`ZAI_WEBSEARCH_URL`, JSON-RPC over POST — the plain REST
search endpoint refuses this key class with HTTP 429, code 1113). Up to 10
`{title, link, content, refer}` per query; the engine ignores its own domain
filter, so `site:` is added to the query instead. It backs `web_search` in
the LLM-led investigation and the name search's web results. Without a key
the key-less scrapes (Brave → DuckDuckGo) are tried, which most servers
cannot use.
