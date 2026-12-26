# NEXUS — Investigation Workbench: SYSTEM CONTRACT v1

> Single source of truth for all nexus components. Every crate/module codes
> against THIS document. If reality and contract diverge, fix reality.
> All JSON is snake_case. All timestamps are RFC3339 UTC strings.
> All ids are prefixed: `c_` case, `e_` entity, `r_` relation, `v_` evidence,
> `k_` timeline event, `t_` task. Generated as `<prefix>_<16 hex>` unless
> uuids already exist.

Authorized-use OSINT only. Ethics framing mirrors flowsint ETHICS.md.

## 0. Layout & ownership (do NOT touch other zones)

| Zone | Owner | Path |
|---|---|---|
| core engine | agent-core | `nexus/crates/nexus-core/**` |
| server + connectors | agent-server | `nexus/crates/nexus-server/**` |
| desktop shell | agent-tauri | `nexus/crates/nexus-tauri/**` |
| web UI | agent-ui | `nexus/webui/**` |
| mcp + docs + scripts | orchestrator | `nexus/mcp/**`, `nexus/docs/**`, `scripts/**` |

## 1. Configuration (env vars, all optional)

| Var | Default | Meaning |
|---|---|---|
| `NEXUS_DB` | `<repo>/nexus/data/nexus.db` | SQLite file (WAL) |
| `NEXUS_PORT` | `8801` | HTTP port for nexus-server |
| `NEXUS_HUB_URL` | `http://127.0.0.1:8799` | qalarc OSINT hub base |
| `OSINT_HUB_TOKEN` | (none) | Bearer token for the hub (reused name) |
| `FLOWSINT_URL` | (none) | flowsint base (e.g. http://127.0.0.1:5173) |
| `OPENPLANTER_BIN` | (auto-discover `openplanter-agent` on PATH) | CLI agent binary |
| `OPENPLANTER_WORKSPACES` | `<repo>/nexus/data/workspaces` | agent workspaces root |
| `ARCHON_URL` | `http://127.0.0.1:7843` | archon canon/RAG pillar |
| `LAYA_URL` | (none) | laya typed-decision HTTP bridge; heuristic fallback when unset |
| `NEXUS_LAYA_LOG` | (none) | JSONL path to log triage decisions for future fine-tuning |
| `JEV_URL` | `https://api.typesafe.ai/v1/systemone` | Jev (TypeSafe AI) calibrated-decision endpoint |
| `JEV_API_KEY` | falls back to `TYPESAFE_API_KEY` env, else `~/.secrets/typesafe.env` | Jev bearer key. NEVER log; redact in admin/config responses |
| `NEXUS_CONFIG` | `<repo>/nexus/data/config.json` | persisted runtime overlay written by POST /api/admin/config (0600), reloaded at boot |
| `NEXUS_TOKEN` | (none) | when set, every `/api` route but `/api/health` needs `Authorization: Bearer` |
| `NEXUS_PUBLIC_SEARCH` | (unset) | `1` opts an instance out of the search privacy gate (§4) |
| `GITHUB_TOKEN` | (none; `GH_TOKEN` as fallback) | optional bearer, sent to `api.github.com` only (name search + profile reads). Key-less GitHub allows 60 core + 10 search requests/hour per IP — one deep investigation outspends it and profile reads then 403 until the hour turns |
| `GLM_API_KEY` | (none) | model key (Z.AI GLM). Brings the story writer, LLM-led investigations (`agent_investigate`) and a real web search. Health `llm`. NEVER log; environment only — the runtime overlay does not accept it |
| `GLM_API_BASE` | `https://api.z.ai/api/coding/paas/v4` | chat-completions base of the model |
| `GLM_MODEL` | `glm-5.3-flash` | model that writes the story |
| `GLM_REASONING_EFFORT` | `high` | reasoning effort of the story |
| `GLM_LOCAL_MODEL` | `qwen2.5-coder:32b` | local Ollama fallback when the remote model fails |
| `GLM_ALLOW_LOCAL` | `1` | `0` disables the local fallback (tests; instances that must never load a local model) |
| `NEXUS_AGENT_MODEL` | (none → `GLM_MODEL`) | model that drives an LLM-led investigation |
| `NEXUS_AGENT_EFFORT` | `medium` | its reasoning effort — driving needs less than writing |
| `ZAI_WEBSEARCH_URL` | `https://api.z.ai/api/mcp/web_search_prime/mcp` | web search — Z.AI's search MCP, on the same key as the model |
| `HIBP_API_KEY` | (none) | Have I Been Pwned; without it breach exposure is "not examined", never "clear" |
| `NEXUS_BROWSER` | (none) | the browser reader (§5 `browser.rs`): `auto` = a Chrome or Chromium found on this machine, else its path; unset = off. Reads pages that answer only a real browser (LinkedIn, Facebook) as a logged-out visitor. Also set at runtime (`browser` in the overlay). Health `browser`. Off by default — with it on, those networks see this server's own address as the visitor |
| `NEXUS_BROWSER_NETWORKS` | (none) | further networks the browser may be pointed at, by registrable suffix, comma-separated — LinkedIn and Facebook are always on the list |
| `NEXUS_BROWSER_MODE` | `auto` | `window` (Chrome in a window on Xvfb), `headless`, or `auto`: a window where Xvfb is installed, headless otherwise |
| `NEXUS_BROWSER_PROFILE` | a fresh profile per read | a directory to keep one guest profile between reads (a returning visitor); wiped whenever a network turns it away |
| `NEXUS_BROWSER_GAP_MS` | `4000` | never two browser reads closer together than this |
| `NEXUS_BROWSER_ALLOW_LOOPBACK` | (unset) | `1` also lets the browser be pointed at `127.0.0.1` — the test suite's stub pages only |

Health `{connector: up|down|unset}` for hub, flowsint, openplanter, archon, laya, jev, llm, browser
(`llm` is `up` when a model key is present, `unset` otherwise; `browser` is `up` when the reader is on and a browser was found, `down` when it is on with none, `unset` when off).
Triage engine chain (configurable order): `jev` (remote calibrated) → `laya`
(local fine-tuned) → `heuristic` (always available). First *configured and
healthy* engine wins; response reports which engine ran.

## 2. Data model (nexus-core)

### Entity
```json
{"id":"e_ab12","case_id":"c_1","etype":"username","label":"johndoe",
 "data":{},"confidence":1.0,"pinned":false,
 "first_seen":"2026-09-22T00:00:00Z","last_seen":"2026-09-22T00:00:00Z"}
```
`etype` ∈ fixed enum: `person org username alias email phone domain subdomain
ip asn cidr website social_profile wallet transaction image document article
event location topic note`.
Normalization keys (for dedup): email→lowercase; domain/subdomain→lowercase,
strip leading `www.`; username→lowercase; phone→E.164 digits; ip/asn/cidr
verbatim; website→lowercased host+path. `data` is free JSON (e.g.
`{"platform":"github","url":"..."}`).

### Relation
```json
{"id":"r_1","case_id":"c_1","src":"e_1","dst":"e_2","rel":"uses",
 "weight":1.0,"confidence":0.9,"source":"hub:sherlock",
 "evidence":{"title":"sherlock hit","url":"https://github.com/johndoe"},
 "created_at":"..."}
```
`rel` free-form typed string, canonical set: `uses owns resolves_to
subdomain_of registered_to mentions contacted same_as paid_to located_in
member_of works_at sourced_from derived_from related_to posted_on
has_profile`.

### Accounts and identity
One `username` entity per handle, one `social_profile` entity per
(handle, platform) — labelled `"{handle} @ {platform}"`, `data.url` the
profile page. A hub scan draws `username —has_profile→ social_profile`;
a person owns handles with `person —uses→ username`. Two confidences,
kept apart on purpose: the profile's `confidence` is *existence* (hub tier,
raised to ≥0.85 when the hub itself fetched the page and found the handle),
the `uses` edge's `confidence` is *identity* — scored by
`connectors/identity.rs` onto the handle's `data`:
`origin` (`provided` analyst-supplied · `linked` vouched for by a profile ·
`name_search` · `derived` from the name), `identity_score` 0–100,
`identity_verdict` `likely-match|possible-match|noise`, `identity_signals`
`[{signal,weight}]`. Enrichment adds `display_name avatar bio location
linked[]` to profiles.

### Evidence
```json
{"id":"v_1","case_id":"c_1","subject":"e_1","kind":"tool_result",
 "title":"...","url":"...","snippet":"...","raw":{},
 "confidence":0.9,"ts":"..."}
```
`kind` ∈ `tool_result web_fetch note wiki_doc archon_answer
flowsint_enricher openplanter_finding manual`. Subject may be entity id or
relation id.

### Timeline event
```json
{"id":"k_1","case_id":"c_1","ts":"...","entity_id":"e_1","kind":"scan",
 "title":"...","detail":{},"source":"hub"}
```

### Case
```json
{"id":"c_1","name":"Case 41 — subject X","slug":"case-41-subject-x",
 "status":"active","notes":"","tags":[],"created_at":"...","updated_at":"..."}
```

### Wiki doc (OpenPlanter-style, per entity)
Stored 1:1 with entity (`nexus-core` auto-skeletons it):
`{"entity_id":"e_1","markdown":"# <label>\n\n## Summary ...\n## Known facts\n## Connections\n## Timeline\n## Open questions\n## Sources\n","updated_at":"..."}`
Sections are re-rendered by `render` (connections/timeline/sources refresh,
human prose preserved under Summary / Open questions).

## 3. nexus-core public API (crates/nexus-core)

```rust
pub struct Store { /* rusqlite Connection behind Mutex, WAL */ }
impl Store {
    pub fn open(path: &Path) -> Result<Self>;
    // cases
    pub fn create_case(&self, name: &str, notes: &str, tags: &[String]) -> Result<Case>;
    pub fn list_cases(&self) -> Result<Vec<Case>>;
    pub fn get_case(&self, id: &str) -> Result<Option<Case>>;
    pub fn update_case(&self, id: &str, status: Option<&str>, notes: Option<&str>) -> Result<()>;
    pub fn delete_case(&self, id: &str) -> Result<()>;
    // entities
    pub fn add_entity(&self, case_id: &str, NewEntity) -> Result<Entity>; // resolves/dedups
    pub fn get_entity(&self, id: &str) -> Result<Option<Entity>>;
    pub fn update_entity(&self, id: &str, patch: EntityPatch) -> Result<Entity>;
    pub fn delete_entity(&self, id: &str) -> Result<()>;
    pub fn merge_entities(&self, primary: &str, other: &str) -> Result<Entity>; // same_as edge, relations re-pointed
    pub fn find_entity(&self, case_id: &str, etype: &str, label: &str) -> Result<Option<Entity>>;
    pub fn list_entities(&self, case_id: &str) -> Result<Vec<Entity>>;
    // relations / evidence / timeline
    pub fn add_relation(&self, NewRelation) -> Result<Relation>; // dedup on (src,dst,rel)
    pub fn delete_relation(&self, id: &str) -> Result<()>;
    pub fn list_relations(&self, case_id: &str) -> Result<Vec<Relation>>;
    pub fn add_evidence(&self, NewEvidence) -> Result<Evidence>;
    pub fn list_evidence(&self, subject: &str) -> Result<Vec<Evidence>>;
    pub fn add_timeline(&self, NewEvent) -> Result<TimelineEvent>;
    pub fn list_timeline(&self, case_id: &str) -> Result<Vec<TimelineEvent>>;
    // wiki docs
    pub fn get_doc(&self, entity_id: &str) -> Result<Option<String>>;
    pub fn set_doc(&self, entity_id: &str, markdown: &str) -> Result<()>;
    pub fn render_doc(&self, entity_id: &str) -> Result<String>; // skeleton + graph facts, keeps prose
}
pub struct Graph { pub nodes: Vec<Entity>, pub edges: Vec<Relation> }
pub fn load_graph(store: &Store, case_id: &str) -> Result<Graph>;
// algorithms (graph.rs)
pub fn neighbors(g: &Graph, id: &str, depth: usize) -> Vec<&Entity>;
pub fn shortest_path(g: &Graph, a: &str, b: &str) -> Option<Vec<String>>; // entity ids
pub fn degree_centrality(g: &Graph) -> BTreeMap<String, usize>;
pub fn pagerank(g: &Graph, damping: f64, iters: usize) -> BTreeMap<String, f64>;
pub fn components(g: &Graph) -> Vec<Vec<String>>;        // connected components
pub fn communities(g: &Graph) -> BTreeMap<String, usize>; // label propagation
// pivot.rs
pub struct PivotSuggestion { pub entity_id: String, pub action: String,  // e.g. "hub_scan:username"
    pub reason: String, pub priority: f64 }
pub fn suggest_pivots(g: &Graph, entity_id: &str, connectors: &[&str]) -> Vec<PivotSuggestion>;
// resolve.rs — normalize(etype,label)->String, similarity(a,b)->f64 (jaro-winkler), merge candidates
// report.rs
pub fn dossier(g: &Graph, case: &Case, store: &Store) -> String; // full markdown dossier w/ evidence appendix
pub fn brief(g: &Graph, case: &Case, store: &Store) -> String;   // article brief: lede angles, claims+evidence status, open questions, sources
```
Schema auto-migrates on open (`CREATE TABLE IF NOT EXISTS`, `PRAGMA user_version`).

## 4. HTTP API (nexus-server, axum; serves webui/dist as static root)

All under `/api`. Errors: `{"error": "..."}` with 4xx/5xx. Success bodies as
specified. Long ops → tasks. Global SSE bus at `GET /api/events` emits JSON
lines: `{"type":"case_updated|task_update|entity_added","case_id":...,...}`.

### Cases / graph
- `GET  /api/health` → `{"ok":true,"version":"0.1.0","connectors":{"hub":"up","flowsint":"unset","openplanter":"down","archon":"up","laya":"checking","jev":"refused","llm":"unset","browser":"unset"},"probing":true,"probed_seconds_ago":null}` — a state is `up | down | unset | refused | checking`. Each state is learnt by asking the connector (for Laya a real inference) and then kept: nothing is asked again inside 10 s, after that the kept state is given and the connector is asked in the background (`probing: true` says a fresher answer is coming). The request that starts the probes waits at most 2 s; what has not answered by then reads `checking`. `?fresh=1` asks all six again. `refused` = the service answered and would not have this instance's key. `llm` is not probed (`up` = a key is configured), `browser` is the reader's mode.
- `GET  /api/cases` → `{"cases":[Case...]}`
- `POST /api/cases` `{name, notes?, tags?}` → 201 `{"case":Case}`
- `GET  /api/cases/{id}` → `{"case":Case,"stats":{"entities":N,"relations":N,"evidence":N,"tasks":N}}`
- `PATCH /api/cases/{id}` `{status?, notes?}` → `{"case":Case}`
- `DELETE /api/cases/{id}` → `{"ok":true}`
- `GET  /api/cases/{id}/graph` → `{"nodes":[Entity...],"edges":[Relation...],
     "analysis":{"degree":{},"pagerank":{},"communities":{},"components":[[...]]}}`
- `GET  /api/cases/{id}/path?a=e_1&b=e_2` → `{"path":[ids] | null}`
- `GET  /api/cases/{id}/pivots?entity=e_1` → `{"pivots":[PivotSuggestion...]}`

### Subject intake — the front door
- `POST /api/cases/{id}/intake` `{name?, aliases?, usernames?, emails?,
  phones?, domains?, images?, location?, notes?, hub_job? | hub_snapshot?, run?,
  driver?, agent?}` → 201 `{person:{id,label}|null, entities:[{id,etype,label,created}],
  task_id|null, note}`. Every identifier is recorded and linked to the person
  (`uses`, 0.9 — the analyst vouched for it) and stamped `origin: "provided"`;
  a profile's address given among the `usernames` (`https://au.linkedin.com/in/…`)
  is filed as the handle and as its `social_profile` (`source: "intake"`, the
  address kept, handle → profile `has_profile` 0.9) for the investigation to
  read — by the browser reader where only a browser is let in; any other
  address there is left alone;
  re-submitting an address a website had listed confirms it; `hub_job` pulls a finished hub
  scan by id, `hub_snapshot` ingests one in hand (the hub UI, the lite engine).
  `run:true` queues an investigation on the person, or `link_names` on the
  first handle when no name was given. `driver` picks the investigation:
  `"agent"` → `agent_investigate`; `"pipeline"` → `investigate`; `"auto"`, the
  default → agent where a model key is present, pipeline where none is.
  `agent: {max_turns?, max_actions?, max_searches?, max_minutes?, tools?,
  seed_names?}` is passed to `agent_investigate` as its params (only these
  keys; ignored for the ordered one). Idempotent: re-submitting adds what is
  new. Monitors are unaffected: they schedule `person_sweep` / `hub_scan`
  only, so nothing spends model tokens on a timer.
- `POST /api/intake` `{case_name?, subject:{…intake fields…}, run?, driver?,
  agent?}` → 201 as above plus `case`. Case name defaults to the name, else
  the first handle. `run`, `driver` and `agent` are accepted at the top level
  too — that is where the osint hub sends `run`.
- `POST /api/cases/{id}/hub_import` `{job_id}` | `{snapshot}` →
  `{"ok":true,"summary":"..."}`. A job carrying `value.name` also gets its
  person: the handles it swept link to a person of that name as `provided`.
- `POST /api/cases/{id}/batch` `{csv, sweep?}` → `{"queued":N,
  "rows":[{entity_id,label,etype,task_id,task_kind}],"skipped":N}`. One row
  per accepted line, input order; `task_id` null when nothing was queued.
  A line is a bare label (typed by content: handle / email / phone / name) or
  `"etype,label"`. Task by type: name → `investigate`, handle → `hub_scan`,
  email → `email_waterfall`, domain → `web_pivots`.

### Privacy gate
Search is not public. Every non-GET under `/api`, from a caller that is
neither bearing a valid token nor a *trusted local* connection, answers 401
`{"error","code":"search_private"|"read_only"}` — GETs stay open so a public
instance can still show a curated case. Trusted local = loopback peer, no
proxy headers (`X-Forwarded-For`, `CF-Connecting-IP`, …), and either no
`Origin` or a loopback / same-host `Origin` (a page on another site in a
local browser is not local). With `NEXUS_TOKEN` set the token is required
for everything but health instead.

### Entities / relations / evidence / timeline / docs
- `POST /api/cases/{id}/entities` `{etype,label,data?,confidence?}` → 201 `{"entity":Entity,"deduplicated":bool}`
- `GET  /api/entities/{id}` → `{"entity":E,"relations":[R...],"evidence":[V...],"doc":str|null}`
- `PATCH /api/entities/{id}` `{label?,data?,pinned?,confidence?}` → `{"entity":E}`
- `DELETE /api/entities/{id}` → `{"ok":true}`
- `POST /api/entities/{id}/merge` `{other:"e_2"}` → `{"entity":E}`
- `POST /api/entities/{id}/confirm` `{person_id?}` → `{"entity":E,"person":{id,label},"already":bool}`
  — the analyst says an identifier on file is the subject's own (one with
  `origin: "derived"`: listed on a website, or guessed by a name search). It is
  stamped `origin: "provided"` and joined to the person by an intake `uses`
  edge, and the e-mail and phone classes examine it. Without `person_id` the
  person is the one joined to it, else the case's only one; 400 for a
  non-identifier, or when nobody clearly owns it. A `confirm` event goes on
  the timeline.
- `POST /api/relations` `{case_id,src,dst,rel,weight?,confidence?,source?,evidence?}` → 201 `{"relation":R}`
- `DELETE /api/relations/{id}` → `{"ok":true}`
- `POST /api/evidence` `{case_id,subject,kind,title?,url?,snippet?,raw?,confidence?}` → 201 `{"evidence":V}`
- `GET  /api/entities/{id}/evidence` → `{"evidence":[V...]}`
- `GET  /api/cases/{id}/timeline` → `{"events":[K...]}`
- `POST /api/cases/{id}/timeline` `{ts?,entity_id?,kind,title,detail?,source?}` → 201 `{"event":K}`
- `GET  /api/entities/{id}/doc` → `{"doc":str}`
- `PATCH /api/entities/{id}/doc` `{markdown}` → `{"doc":str}`
- `POST /api/entities/{id}/doc/render` → `{"doc":str}`

### Tasks (async connector runs)
- `POST /api/cases/{id}/tasks` `{kind, target?, params?}` → 202 `{"task":T}`
  - `hub_scan` — params `{scan:"username|phone|email|image", value?}` (value
    defaults to target entity label). Runs hub multi-scan; each ranked hit
    becomes a `social_profile` (`has_profile` from the handle) + evidence +
    timeline. Soft-404 and page-gone hits stay as evidence on the handle only.
  - `investigate` — on a `person`, params `{rescan?, skip_names?}`. The
    ordered pathway: ① anchors (each e-mail → registrations, gravatar, HIBP
    with a key, the GitHub account whose commits carry it, stealer logs; each
    phone → the hub) ② name search (GitHub users, Bluesky, Mastodon, Stack
    Overflow, Codeberg, web results) ③ handle candidates derived from the
    name ④ sweep of every handle through the hub ⑤ profile enrichment
    ⑥ pivots from the websites the subject's profiles list ⑦ identity scoring,
    the photos on file searched (so the photo exposure class is examined) and
    pivots.
  - `agent_investigate` — on a `person`, the LLM-led investigation (§5,
    agent.rs). Needs a model key (`GLM_API_KEY`); without one the task errors
    at once, saying the ordered one runs without it. Params
    `{max_turns?, max_actions?, max_searches?, max_minutes?, tools?, seed_names?}`
    — a budget may only lower the default (14 turns, 30 actions, 10 searches,
    12 minutes — the model's minutes: the seed runs before the clock starts);
    `tools` narrows the toolset; `seed_names:false` skips the
    seed's name search; `seed_sweep:false` leaves what it found unswept. Every turn is a timeline event `agent_step` (reason,
    actions) and a task-log line; the run ends with an `agent` event on the
    timeline and the model's summary as the person's narrative (blurb + article
    "Investigation notes — {name}"). The `agent` event carries `summary_by`:
  `model`, or `nexus` when the record wrote its own account.
  - `link_names` — on a `username`: sweep the handle, read its profiles,
    confirm the name behind them (link to a known person or pull a new one
    in), then `investigate` that person.
  - `person_sweep` — on a `person`: steps ③–⑥ only.
  - `email_waterfall` — on an `email`: registrations → profiles → handles,
    each scored for identity.
  - `flowsint_enrich` — params `{enrichers:["subdomain_discovery",...]}` on
    target entity; ingests produced nodes/edges.
  - `openplanter_research` — params `{question}`. Spawns CLI agent in the
    case workspace; ingests artifacts as documents/evidence + extracted
    entities (email/phone/domain/ip/wallet/username regex sweep).
  - `archon_ground` — params `{question, sandbox?, top_k?}`. Ask archon,
    attach answer+citations as evidence + doc "Sources" + timeline.
  - `web_pivots` — params `{}` → builds search-launcher set for target,
    stored as note entity data + timeline.
- `GET  /api/tasks?case_id=` → `{"tasks":[T...]}` (newest first, cap 100)
- `GET  /api/tasks/{id}` → `{"task":T}`
- `GET  /api/tasks/{id}/stream` → SSE `{"task_id","level","msg","ts"}` lines
Task JSON: `{"id":"t_1","case_id":"c_1","kind":"hub_scan","status":"queued|running|done|error","target":null,"params":{},"created_at":...,"finished_at":null,"summary":"14 sites hit","ingested":{"entities":12,"relations":14,"evidence":14},"logs":[...]}`

### Reports / interchange / laya / archon
- `GET /api/cases/{id}/dossier.md` → text/markdown
- `GET /api/cases/{id}/brief.md` → text/markdown
- `GET /api/cases/{id}/export.json` → full case (nodes, edges, evidence, timeline, docs)
- `POST /api/cases/import` — accepts nexus export.json shape → 201 new case
- `POST /api/triage` `{case_id}` → `{"ranked":[{"entity_id","score","verdict","reason"}...],"engine":"jev|laya|heuristic"}` (alias `POST /api/laya/triage` kept)
- `POST /api/entities/{id}/merge/preview` `{other:"e_2"}` → `{"similarity":f64,
  "verdict":"same|related|distinct","confidence":f64,"engine":"jev|heuristic"}`
  — similarity via strsim; when in the 0.82–0.97 gray band and jev is
  configured, ask Jev one `noul` question ("these two records refer to the
  same real-world entity") and use its calibrated confidence. Policy:
  confidence ≥0.8 → verdict same (UI offers auto-merge), 0.5–0.8 → related
  (suggest review), <0.5 → distinct.
- `GET  /api/archon/status` → `{"up":bool,"sandboxes":[...]}` (empty list when down)
- `POST /api/archon/ask` `{question, case_id?, sandbox?, top_k?}` → `{"ok":true,"answer","citations":[...],"evidence":V}` (evidence attached when case_id given)
- `POST /api/archon/push_case` `{case_id, sandbox?}` → creates/refreshes sandbox
  named `nexus-<slug>`, pushes dossier.md as canon doc → `{"ok":true,"sandbox":{...}}`

### Server bootstrap (nexus-server lib — REQUIRED signature for tauri)
```rust
pub struct Config { pub db_path: PathBuf, pub hub_url: String, pub hub_token: Option<String>,
    pub flowsint_url: Option<String>, pub openplanter_bin: Option<String>,
    pub workspaces: PathBuf, pub archon_url: String, pub laya_url: Option<String>,
    pub laya_log: Option<PathBuf>, pub web_dist: Option<PathBuf> }
impl Config { pub fn from_env() -> Self }
pub struct AppState { /* core Store + config + task engine + bus */ }
pub async fn init_state(cfg: Config) -> AppState;
pub fn build_router(state: AppState) -> axum::Router; // static UI mounted LAST (fallback "/" -> index.html)
pub async fn serve(cfg: Config) -> anyhow::Result<()>; // bind 127.0.0.1:NEXUS_PORT, convenience for CLI
```

## 5. Connector contracts (nexus-server/connectors/)

- **hub.rs** — `POST {NEXUS_HUB_URL}/api/scan` `{type:"multi",value,tools:[...],options:{}}`
  w/ `Authorization: Bearer $OSINT_HUB_TOKEN` (omit when unset) → 202
  `{job_id}`; poll `GET /api/jobs/{id}` (400 ms, then 2s) until `status` ∈
  `done|error|cancelled` (timeout 20min), then while `verify.state ==
  "pending"` (≤30s — the hub checks the top hit pages right after a scan
  closes). Job snapshot:
  `{id,status,value,results:[{qtype,qvalue,tool,status,found:[{site,url}],info:[{key,value}],error}...],
  hits:[{qtype,qvalue,site,url,host,platform,handle,tools,tier,reason,check?}],
  verify:{state,checked,confirmed?,up?,gone?,blocked?}}`. Tiers:
  `verified` (≥2 tools) `likely` (reliable host) `single` `weak` `filtered`
  (soft-404 host); `check.state` ∈ `confirmed|up|gone|blocked|error` from the
  hub's own fetch. Ingest per (qtype,qvalue) subject: username → profile
  nodes + `has_profile` + evidence; `filtered` and `gone` → evidence on the
  handle only (0.1); email → `data.registrations` + profiles; phone →
  facts in `data` + search pivots as evidence. Every e-mail, phone and
  image scan stamps its subject `scanned_at` (+ `scan_job`); a username sweep
  stamps `swept_fast: true` after a light pass (a full one clears it). An image
  scan files one evidence row per listed page, each carrying the hub's page
  check (`page_check`, `page_title`, `photo_on_page`: true only when the
  page's own markup names the photo's address — a reverse-image search lists
  look-alikes too, and those are not pages carrying the photo), and writes
  `pages` (carrying), `listed` and `unread` on the image. A hub
  without `hits` is
  merged here from `results` with a static soft-404 seed.
- **enrich.rs** — reads a profile page through the platform's own API
  (GitHub, GitLab, Keybase, Hugging Face, Docker Hub, Telegram, Mastodon,
  Bluesky) → `display_name avatar bio location linked[]` onto the profile.
- **namesearch.rs** — name → handles: GitHub user search (`"<name>"
  in:fullname`), the Bluesky / Mastodon APIs, then web results narrowed to
  profile URLs — the real search (`websearch.rs`) where a model key is
  configured, else the key-less scrapes (Brave → DuckDuckGo); each hit is a
  `name_search` handle at 0.45 until a profile shows the name.
- **identity.rs** — scores every handle of a person (origin, profile display
  names, email local-part, gravatar / registration overlap, name-in-handle,
  collisions) → `identity_score/verdict/signals` on the handle and the
  `uses` edge confidence.
- **flowsint.rs** — base `FLOWSINT_URL`. `up` = `GET {base}/api/health`
  responds ok (any 2xx). Enricher run: `POST {base}/api/enrichers/run`
  `{type, value, enricher}` — VERIFY exact route/shape against flowsint docs
  (https://github.com/reconurge/flowsint/tree/main/docs) at build time; if
  the API differs, adapt here and note in `nexus/docs/INTEGRATIONS.md`.
  Ingest: map returned nodes to nexus etypes (their Domain/IP/ASN/CIDR/
  Individual/Organization/Email/Phone/Website/Social/Credentials/Wallet set),
  edges to canonical rels, keep provenance `flowsint:<enricher>`.
- **openplanter.rs** — run `{bin} --task {question} --workspace {dir}
  --headless --no-tui` (add `--provider ollama` when
  `OPENPLANTER_PROVIDER=ollama`), cwd = fresh per-task dir under
  `OPENPLANTER_WORKSPACES/<case_slug>/<task_id>/`, kill after 20min. After
  exit: walk dir for files written during run (md/txt/json/csv, <2MB);
  each → evidence{kind:openplanter_finding} + document entity; regex-sweep
  text for emails/phones/domains/ips/usernames/wallets → candidate entities
  linked `derived_from` the task document. stdout tail → task logs.
- **archon.rs** — exact shapes from tulpa pillars.py (verified 2026-09):
  `GET  {ARCHON_URL}/api/sandboxes` → 200 list[{id,name,library_id}]
  `POST {ARCHON_URL}/api/sandboxes` `{"name":...}` → 200/201 {id,...}
  `POST {ARCHON_URL}/api/ask` `{"question","sandbox_id"?,"libraries"?,"top_k"?}`
    → 200 `{answer,citations,libraries_searched,backend,found}`
  Down/unreachable → `{"ok":false,"detail"}`; NEVER hard-fail a case op on
  archon being down (degrade, mirror tulpa behavior).
- **laya.rs** — when `LAYA_URL` set: `POST {LAYA_URL}/predict`
  `{domain:"osint-grading", state, questions}` (typed decision; triage
  question set: `{"lead_value": {"type":"score", ...}}`) — tolerate failure →
  heuristic. Heuristic scorer: pinned boost, etype weights
  (person>username>email>phone>domain>ip>other), evidence-count log boost,
  connector-availability boost. Log every decision (engine, inputs, output)
  JSONL to `NEXUS_LAYA_LOG` when set → feeds future `nexus-triage` fine-tune.
- **jev.rs** — Jev (TypeSafe AI) calibrated decisions. REST (verified from
  typesafe_jev/mcp_server.py): `POST {JEV_URL}` JSON
  `{"state": str, "model": "jev-latest", "questions": {name: {"type":
  "choice"|"score"|"noul", "instructions": str, "criteria"?: dict|list}}}`
  with `Authorization: Bearer $JEV_API_KEY` → 200 dict keyed by question
  name, each {answer, probabilities, confidence}. Health = key present + one
  live `noul` ping ("alive": state non-empty), 5s timeout. Uses:
  (a) triage — per-entity `score` question "how valuable is this entity as
  an investigation lead?" with state = compact digest (etype, label,
  evidence count, relation count, top connection labels); top-25 entities,
  futures buffer_unordered(8), 30s total budget; (b) merge preview (§4);
  (c) hub-hit noise gate — optional `noul` "is this a genuine profile
  match?" when a sherlock hit is low-confidence; FLAG (evidence
  confidence 0.5, note in snippet) never DROP; (d) claim gate for brief
  gray-band claims; (e) search-result grading in the LLM-led investigation —
  per result one `noul` "is this about the person named …?", state = the
  result's title and summary plus a line of context about the subject
  (location, sites, vouched accounts). Unset key / any error → fall through the engine chain
  silently (log at debug). Batch multiple questions against one state in a
  single call when possible.
- **phone.rs** — a phone number on the open web. `queries(data)` — the
  forms asked for, from the hub's facts (Local, Raw local, International);
  `find_pages` — up to 8 distinct pages read; `published_in` — the page
  counts only when its own text carries the number (with its country code or
  trunk digit, or written the way people write it: a bare run of national
  digits does not), the engine's own redirects (`/goto`, `/ck/a`, `/l/`) are
  not pages. `on_the_web` (called by `hub::scan_and_ingest` for every phone
  scan) files a publishing page as evidence (`web_page`, raw
  `{source: "phone_web", state: "publishes"}`) and as a `website` entity
  joined `mentions` → the number, stamps `data.web` and `web_searched_unix`,
  and answers again from that stamp within `ZAI_WEBSEARCH_CACHE_H` hours.
  Nothing is signed in to: no public page says whether a number is on
  WhatsApp, Telegram or Signal (all three answer the same page for any
  number — measured 2026-12-26). The hub's 45 search-engine links are filed
  as evidence titled `search link: <site>` with `raw.kind = "search_link"`
  (the workbench folds them); they are links, not findings.
- **websearch.rs** — pure URL builders (no scraping): google/ddg/bing/news/
  wikipedia/reddit/youtube + site: dorks per etype + username guesses. The
  real search asks a busy provider again (see agent, above) and keeps each
  answer for `ZAI_WEBSEARCH_CACHE_H` hours (default 24; 0 = never) — in
  memory, and in `NEXUS_SEARCH_CACHE` (default `websearch-cache.json` beside
  `NEXUS_DB`) between restarts; the file holds the queries asked. And
  the real search when `glm_api_key` is set: `POST {ZAI_WEBSEARCH_URL}` (Z.AI's
  search MCP over JSON-RPC: `initialize` → `notifications/initialized` →
  `tools/call web_search_prime {search_query, …}`, Bearer = the model key) →
  up to 10 `{title, link, content, refer}`. The engine does not enforce a
  domain filter, so `search(http, query, domain)` adds `site:<domain>` to the
  query itself.
- **glm.rs** — the model client. `chat(http, cfg, Chat{system, user,
  max_tokens, temperature, effort, model, json_schema})` → `Reply{content,
  usage, remote}`: remote chat-completions first (strict JSON via
  `response_format: json_object`; thinking + `reasoning_effort` only for
  `glm-5.3*` model names), then a local Ollama fallback
  (`http://127.0.0.1:11434/api/chat`, its `format` = the schema) unless
  `GLM_ALLOW_LOCAL=0`. `story()` is built on it.
- **browser.rs** — the browser reader, for pages that answer only a real
  browser (LinkedIn answers the fetcher HTTP 999 and its sign-up wall). Chrome
  is started per read — logged out, a fresh profile in a 0700 working
  directory that is gone when the read is, windowed on a per-read Xvfb
  (`-displayfd`) for a network that turns a headless browser away — and
  spoken to over the DevTools protocol on `--remote-debugging-pipe` (fd 3
  reads, fd 4 writes, NUL-terminated JSON): own code, no browser-automation
  library, the sandbox on, nothing that changes how the browser presents
  itself. It lands on the network's front page first (a visitor's session),
  then opens the page, waits for the load and 900 ms, and reads
  `location.href`, `title`, the HTML and the rendered `innerText` (≤200k).
  A frame whose strings hold a lone UTF-16 surrogate (LinkedIn's telemetry,
  carrying page text, does it every so often) is read with that escape
  replaced rather than refused — a refused frame in mid-read read as a page
  that never answered.
  `Fetch.requestPaused` continues only requests to the network's own hosts
  (`linkedin.com` + `licdn.com`; `facebook.com` + `fbcdn.net`, `fbsbx.com`,
  `fb.com`) and fails every other one (`BlockedByClient`) — a page's trackers
  and challenge scripts send nothing anywhere; `data:`/`about:`/`blob:` pass,
  a bare address never does (the suite's `127.0.0.1` stub only under
  `NEXUS_BROWSER_ALLOW_LOOPBACK=1`). `wall()` reads what the network did —
  off the network: "sends a visitor elsewhere"; `/checkpoint` or a check's
  title: "puts a security check"; a sign-in path or title: "shows a visitor
  its sign-in wall"; another host and path: "puts a challenge"; 401, 403,
  429, 999: "answers HTTP …" — each a `BrowserError::Refused`, and the read
  stops there: it signs in to nothing and gets past nothing. `facts()` reads
  what a profile states in its own metadata: LinkedIn's `og:title` "Name -
  Headline | LinkedIn" and `og:description` "About · Experience: … ·
  Education: … · Location: …", Facebook's `og:title` "Name | Place" and its
  description; `og:image` is the picture's address — named, never fetched by
  the reader. Pace: one read at a time, `NEXUS_BROWSER_GAP_MS` apart, at most
  6 visits to one network in 10 minutes (`BrowserError::Later` — not a
  refusal, nothing is spent on it); the whole read ≤100 s. A walled first
  visit to a network not asked of for an hour is asked once more, 20 s later
  (LinkedIn turns a first visit after a while away and lets the next in) —
  only then, never while a network is being asked of a lot. Used by
  `read_page` (the fallback after `website::fetch`) and by profile enrichment
  for `linkedin.com` and `facebook.com` (`enrich::profile_with` →
  `via_browser`, ≤4 per call), and by nothing else.
- **agent.rs** — the LLM-led investigation (§4 `agent_investigate`). The
  model drives, the code verifies. Seed, no model: the subject's own
  addresses and numbers, one name search, the light pass over the handles it
  found (nobody has vouched for them yet), the profiles behind the ones that
  have some, then identity scoring — so the first turn sees scored handles,
  not bare labels. Each seed step is on the ledger the model is shown, and
  the subject's own name counts as searched. Per turn: a compact state view (subject,
  handles with their identity verdicts, e-mails, phones, sites, results about
  the subject, the ledger of what was done, the budget left) → one strict-JSON
  call → `{reason, actions:[{tool,args}]}` (≤3) or `{reason, done, summary}`.
  Every action is checked against the registry and the policy before it runs;
  a refused one goes back to the model as `ok:false` and is logged. Tools:
  `web_search {query, domain?}` (results → evidence `web_result` on the person,
  `raw.source:"web_search"`, `raw.jev:{about_subject, confidence}|null` —
  Jev's `noul` grades each when a Jev key is set, ≥0.8 counts as about the
  subject), `read_page {url}` (evidence `page`; ≤6000 chars returned;
  e-mails, phones and accounts the page publishes are reported, not filed, and
  so are the other pages of its site it links to (`pages`) — to follow, not to
  guess addresses from; a
  page that refuses fetchers — LinkedIn and Facebook answer only real
  browsers — is answered with what the search engine holds of that exact page,
  a title and a short summary, `from: "search_engine"`; with the browser
  reader on, those two are read by it first — `via: "browser"`, the rendered
  text, and `photo`, the address the page names as its picture, filed as an
  `image` of the subject when the page is one graded as about them; at most
  6 such reads a run, and one held back for pace comes back `Later`, not as
  a refusal — nothing is spent on it),
  `search_name {name}`, `sweep_handle {handle, full?}` (the model may ask for the full site list on a
  reason of its own — at most twice a run, never twice for one handle), `enrich_profile {handle}`,
  `pivot_sites {}`, `check_email {email}`, `phone_facts {phone}`,
  `reverse_image {url}`. Each result's grading (when a Jev key is set) is
  told what the case knows that tells the subject from a namesake — a
  location, the sites of theirs on file, the accounts identity has vouched
  for — beside the result's title and summary.
  Policy — the subject only. The e-mail, phone and image tools take the
  subject's *own* identifiers: given for them, or published by a profile or
  site of theirs. One with `origin: "derived"` — merely listed on a website,
  vouched for by nobody — is refused, in the seed as in the tools, until an
  analyst confirms it (`POST /api/entities/{id}/confirm`, the workbench's ✓,
  `nexus_confirm`) (the
  exposure read already discounted such addresses; the ordered `investigate`
  still checks every address on file at its step ①). A swept or enriched
  handle is one the case shows or a plain guess (≤6 guessed per run), never
  one shown to be someone else's; a repeated query is refused; a search past
  the search budget is refused; an address or number already checked is
  answered from the file; a page that would not read is remembered for the
  run and not fetched again.
  Sweeps: a handle nobody had vouched for gets the light pass (one tool), and
  the handle is stamped `swept_fast: true`; a full sweep clears the stamp.
  `sweep_handle` on a handle that got the light pass and has since been
  vouched for runs the full site list — once.
  A phone scan stamps the number `scanned_at` / `scan_job`, as e-mail and
  image scans do. Photos: the picture a profile shows is filed as the
  subject's `image` once identity has vouched for the profile (`tasks.rs`
  `link_profile_facts`; the page tool files one when the page is graded as
  about the subject, or is a profile of theirs on file), and the run searches
  the subject's images that were never searched — at most twice, each an
  action — so the photo exposure class is examined once there is a photo to
  search (the ordered `investigate` does the same at its step ⑦). What that
  search lists is not what carries the photo: see the exposure read.
  Values, not the telling of the tools (2026-12-23: a model handed back the
  help text itself — "string" for a type, "add an employer" for advice, "John
  Doe" and "example.com" out of its own head — and 119 strangers' accounts
  were filed before anyone looked). The tool text is written so nothing in it
  reads as a value, and what the model passes is checked before anything is
  asked of the network: `search_name` refuses a placeholder name (a
  well-known stand-in, or nothing but instruction words — `GLUE`,
  `PLACEHOLDER_NAMES`), `sweep_handle` a guessed handle made of such words,
  `read_page` a reserved example address or a word, `web_search` a query or
  a `domain` made of them. Each is a refusal: nothing is filed, no quota is
  spent, and the model is told why. A web search that has stopped answering
  for good — a quota spent until a date (`1310 … will reset at …`), a key
  refused — is not called again in that run: the model is told once, in the
  view and in the ledger, and the `agent` event records
  `web_search: "unavailable — …"`. A *rate limit* (`1302`, `-429`) is not
  that: the search itself waits and asks again (twice, 6 s then 18 s), a
  failed ask costs no budget, and only three misses in a row close the door.
  (Until 2026-12-26 both were read alike, and one momentary `1302` at the
  seed blindfolded the whole run.)
  Stops: the model says done · turn, time or action budget · two turns in a
  row that did nothing new (every action refused or already done — a real
  answer that came back empty is a finding) · three model failures in a row.
  A `done` said after nothing the model asked for succeeded (`productive: 0`
  — the seed's work is not counted) is recorded as that: the stop reads "the
  model said it was finished, but no search, page read or sweep it asked for
  had succeeded", the `agent` event carries `finished_idle: true`, and the
  model's summary is filed under a NEXUS note saying so.
  A run that stopped
  short of the model's `done` is asked once for its summary; nothing usable
  comes back, and NEXUS files the record's own account, labelled as such
  (`summary_by`: `model` | `nexus` on the `agent` event). Runs one at a time
  on its own lane, so it never holds a scan slot.

## 6. Web UI (webui/ — Vite + TypeScript + Cytoscape.js)

- `npm run build` → `webui/dist/` (server serves it; tauri webview loads server URL).
- Stack: vite + typescript, cytoscape + cytoscape-fcose (dagre/cose fallback
  if fcose troublesome), no CSS framework — hand-rolled, matching the hub's
  "steddi engineering-drawing" aesthetic: dark blueprint grid bg, film grain,
  mono type (ui-monospace stack), 1px hairlines, purple accent #a78bfa,
  amber warnings; panels with corner ticks. Zero external runtime requests.
- Panes: left case rail (cases, connector health dots, new case); center
  graph canvas (etype color map, label+, click select, shift-click = path
  mode A→B, search + type filter chips, layout buttons force/grid/circle).
  The graph opens on the saved view `chain` — **the subject's chain**: the
  person, their identifiers, organisations, sites, photos and articles; a
  handle only once the case can call it theirs (identity ≥ 40, a profile
  behind it publishing the name, or origin `provided` / `linked`); a profile
  only behind such a handle. Everything else a name search or a guess turned
  up is hidden and counted ("23 of 206 shown") — `views: all` shows it;
  other views: verified hits, sweep candidates, people only, noisy suspects.
  (`GraphView.inSubjectChain`, `graph.ts`.)
  right inspector drawer (entity fields, relations list, evidence list,
  wiki doc editor w/ render button, action buttons: hub scan / flowsint
  enrich / openplanter research / archon ground / pivots); bottom console
  (tasks + SSE logs); top bar (case name, tabs Graph|Timeline|Analysis|Story,
  settings gear). Analysis tab: centrality+pagerank tables, communities,
  pivot suggestion cards w/ one-click run. Story tab: dossier.md + brief.md
  rendered (tiny in-house md renderer), copy/download, "push to archon".
- Settings modal writes to `localStorage: nexus_settings` `{hub_url,hub_token,
  flowsint_url,openplanter_bin,archon_url,laya_url,jev_url,jev_api_key,browser}` →
  `POST /api/admin/config` (server merges runtime-overridable connector
  settings; env stays default). → so ADD `POST /api/admin/config` accepting a
  partial Config JSON (subset fields above, db path NOT overridable),
  persists the overlay to `NEXUS_CONFIG` (0600, reloaded at boot), returns
  effective config with `jev_api_key`/`hub_token` REDACTED.
- All fetches via `api()` wrapper (same-origin `/api`).

## 7. Tauri shell (nexus-tauri)

Tauri 2, app id `com.qalarc.nexus`, window 1440x900 min 1100x700, title
"NEXUS — qalarc investigation workbench". `main.rs` (tokio runtime):
`init_state(Config::from_env())` → bind `127.0.0.1:0` via
`axum::serve` on `build_router(state)` → get port → open WebviewWindow at
`http://127.0.0.1:{port}`. `tauri.conf.json` frontendDist points to a
placeholder (`src/`) since UI is server-served; devUrl unused. Cargo deps:
`tauri = { version = "2", features = [] }`, `tokio`, `nexus-server` (path).
Build: `cargo build -p nexus-tauri` (CLI `nexus-tauri` runs server-only with
`--headless` flag printing the URL — usable without webview libs).
Provide `nexus/crates/nexus-tauri/README.md` with `cargo tauri` dev/build
instructions (npx @tauri-apps/cli).

## 8. Done criteria per zone
- core: `cargo test -p nexus-core` green (≥15 unit tests: resolve dedup,
  merge, path, pagerank sanity, communities, doc render keeps prose, dossier
  contains sections, pivot ranking).
- server: `cargo check -p nexus-server` clean; `cargo test -p nexus-server`
  green (router tests w/ in-memory temp DB: case CRUD, entity dedup, task
  hub_scan against a **mock hub** (axum test server returning fixture job) —
  no real network in tests).
- ui: `npm install && npm run build` green, `dist/index.html` self-contained
  (no CDN), tsc strict no errors.
- tauri: `cargo check -p nexus-tauri` green (webview libs present on this
  machine).
