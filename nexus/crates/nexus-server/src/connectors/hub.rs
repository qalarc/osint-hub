//! qalarc OSINT hub connector (this repo's own backend).
//!
//! `POST {hub}/api/scan {type, value, tools, options}` → 202 `{job_id}` →
//! poll `GET {hub}/api/jobs/{id}` → ingest the job's ranked `hits`.
//!
//! Ingest model — every hit lands on the identifier it was found for:
//! - username → one `social_profile` entity per (handle, platform), labelled
//!   "{handle} @ {platform}", relation handle —has_profile→ profile, evidence
//!   with tool + tier provenance. Confidence is the hub tier (two tools agree
//!   > reliable platform > single tool > login wall).
//! - email   → registrations + facts as evidence and attributes on the email.
//! - phone   → number facts (carrier, country…) + registrations on the phone.
//! - image   → what the reverse-image search lists, as evidence on the image
//!   entity, each row carrying the hub's page check: a page carries the photo
//!   only when its own markup names the photo's address (`photo_on_page`).
//!
//! Soft-404 hits (sites that answer 200 for any username) never become graph
//! nodes: they stay on the identifier as 0.1-confidence evidence, so the graph
//! draws connections that exist and the audit trail still shows what was
//! dropped and why.

use crate::connectors::IngestCounts;
use crate::config::ConnectorCfg;
use nexus_core::{EType, Entity, NewEntity, NewEvidence, NewEvent, NewRelation, Store};
use serde_json::{json, Value};
use std::collections::HashMap;

pub struct HubJob {
    pub id: String,
    pub status: String,
    /// The name the analyst typed next to the handles (`value.name`) — context
    /// the hub never scans for, but the person the handles belong to.
    pub name: Option<String>,
    pub results: Vec<HubResult>,
    /// Ranked, cross-tool merged hits (hub ≥ hits.py); derived from `results`
    /// when the hub is older and sends only per-tool `found` lists.
    pub hits: Vec<HubHit>,
}

#[derive(Debug, Clone)]
pub struct HubResult {
    pub qtype: String,
    pub qvalue: String,
    pub tool: String,
    pub status: String,
    pub found: Vec<(String, String)>, // (site, url)
    pub info: Vec<(String, String)>,  // key facts + search pivots (the hub's phone tool)
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HubHit {
    pub qtype: String,
    pub qvalue: String,
    pub site: String,
    pub url: Option<String>,
    pub host: String,
    pub platform: String,
    pub handle: Option<String>,
    pub tools: Vec<String>,
    pub tier: String,
    pub reason: String,
    /// What the hub's own page check saw: confirmed / up / gone / blocked / error.
    pub check: Option<String>,
    /// The page's own title, as that check read it — whose page it is.
    pub check_title: Option<String>,
}

impl HubHit {
    pub fn soft(&self) -> bool {
        self.tier == "filtered"
    }

    /// The hub fetched the page and got a 404/410 — not an account any more (if it ever was).
    pub fn gone(&self) -> bool {
        self.check.as_deref() == Some("gone")
    }

    fn key(&self) -> String {
        format!(
            "{}|{}|{}",
            self.qtype,
            self.qvalue,
            self.url.clone().unwrap_or_else(|| self.site.clone())
        )
    }
}

/// Existence confidence by hub tier.
pub fn tier_conf(tier: &str) -> f64 {
    match tier {
        "verified" => 0.9,
        "likely" => 0.7,
        "single" => 0.5,
        "weak" => 0.25,
        _ => 0.1,
    }
}

/// Hosts that answer "found" for any username — only used to tier hits when
/// the hub sent no `hits` array. Mirrors backend/hits.py SOFT_HOSTS_SEED.
const SOFT_HOSTS: &[&str] = &[
    "7cups.com", "forums.envato.com", "tiktok.com", "f3.cool", "pychess.org",
    "kongregate.com", "pling.com", "championat.com", "chaturbate.com", "spatial.io",
    "aniworld.to", "memrise.com", "filmweb.pl", "fixya.com", "polymarket.com",
];

pub fn host_of(url: &str) -> String {
    let rest = url.rsplit("://").next().unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or("");
    let host = authority.split(':').next().unwrap_or("").to_lowercase();
    host.strip_prefix("www.").unwrap_or(&host).to_string()
}

/// Platform identity of a host: github.com, hub.docker.com → docker.com,
/// forums.envato.com → envato.com. Suffix-aware for co.uk-style domains.
pub fn reg_domain(host: &str) -> String {
    const SECOND: &[&str] = &["co", "com", "org", "net", "gov", "ac", "edu", "or", "ne", "go", "gob", "mil"];
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() <= 2 {
        return host.to_string();
    }
    let n = parts.len();
    if SECOND.contains(&parts[n - 2]) && parts[n - 1].len() == 2 {
        parts[n - 3..].join(".")
    } else {
        parts[n - 2..].join(".")
    }
}

/// `has_profile` — handle → the profile it owns on a platform. Not in the
/// contract's canonical set; report.rs has a sentence for it.
pub const REL_HAS_PROFILE: &str = "has_profile";

pub fn scan_kind_for_etype(etype: &str) -> &'static str {
    match etype {
        "email" => "email",
        "phone" => "phone",
        "image" => "image",
        _ => "username", // username, alias, and anything else text-ish
    }
}

fn etype_for_qtype(qtype: &str) -> Option<EType> {
    match qtype {
        "username" => Some(EType::Username),
        "phone" => Some(EType::Phone),
        "email" => Some(EType::Email),
        "image" => Some(EType::Image),
        _ => None,
    }
}

/// Tools the hub should run. A *fast* username pass is sherlock only: it is
/// what a handle nobody vouched for (derived from a name) gets on its first
/// sweep — maigret's 3000+ sites are minutes each, far too slow for guesses.
fn tools_for(kind: &str, fast: bool) -> &'static [&'static str] {
    match kind {
        "email" => &["holehe"],
        // the hub's own `phone` only. `ignorant` counted every number as
        // "registered on Instagram" (any reply but "No users found") and
        // `phoneinfoga` was a prebuilt binary nobody here builds — both are
        // retired in the hub
        "phone" => &["phone"],
        "image" => &["revimg"],
        _ if fast => &["sherlock"],
        _ => &["sherlock", "maigret"],
    }
}

fn auth_headers(cfg: &ConnectorCfg, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    match &cfg.hub_token {
        Some(t) => req.bearer_auth(t),
        None => req,
    }
}

pub async fn health(http: &reqwest::Client, cfg: &ConnectorCfg) -> &'static str {
    let url = format!("{}/api/health", cfg.hub_url.trim_end_matches('/'));
    let ok = http
        .get(url)
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false);
    if ok { "up" } else { "down" }
}

async fn post_scan(
    http: &reqwest::Client,
    cfg: &ConnectorCfg,
    kind: &str,
    value: &str,
    fast: bool,
) -> Result<String, String> {
    let url = format!("{}/api/scan", cfg.hub_url.trim_end_matches('/'));
    // hub contract (backend/app.py): multi expects value:{username?,phone?,email?};
    // image is a single-type scan.
    let tools = tools_for(kind, fast);
    let body = match kind {
        "image" => json!({"type": "image", "value": value, "tools": tools, "options": {}}),
        // e-mail checks run quiet: no password-recovery requests, no sign-up
        // attempts — nothing that can tell the address's owner they were checked
        "email" => json!({"type": "multi", "value": {"email": value}, "tools": tools, "options": {"quiet": true}}),
        k @ ("username" | "phone") => {
            json!({"type": "multi", "value": {k: value}, "tools": tools, "options": {}})
        }
        other => {
            return Err(format!("unsupported scan kind {other:?} (username|phone|email|image)"));
        }
    };
    let resp = auth_headers(cfg, http.post(url).json(&body))
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| format!("hub unreachable ({e})"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("hub scan rejected ({status}): {}", truncate(&text, 200)));
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("bad hub JSON ({e})"))?;
    v.get("job_id")
        .and_then(|j| j.as_str())
        .map(String::from)
        .ok_or_else(|| format!("hub response missing job_id: {}", truncate(&text, 200)))
}

async fn poll_job<L: FnMut(&str)>(
    http: &reqwest::Client,
    cfg: &ConnectorCfg,
    job_id: &str,
    mut log: L,
) -> Result<HubJob, String> {
    let url = format!("{}/api/jobs/{job_id}", cfg.hub_url.trim_end_matches('/'));
    // fast polls first (tests + snappy short jobs), then settle to 2s; cap ~20min
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20 * 60);
    let mut attempt = 0u32;
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err("hub job timed out (20min)".into());
        }
        attempt += 1;
        let resp = auth_headers(cfg, http.get(&url))
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await;
        match resp {
            Ok(r) if r.status().is_success() => {
                let v: Value = r.json().await.map_err(|e| format!("bad job JSON ({e})"))?;
                let status = v
                    .get("status")
                    .and_then(|s| s.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                if status == "done" || status == "error" || status == "cancelled" {
                    // the hub checks the top hit pages right after a scan closes
                    // (a 404 demotes the hit) — give that a moment to land
                    let mut v = v;
                    let check_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
                    let mut noted = false;
                    while v.get("verify").and_then(|x| x.get("state")).and_then(|s| s.as_str()) == Some("pending")
                        && tokio::time::Instant::now() < check_deadline
                    {
                        if !noted {
                            log("hub is checking the top hit pages…");
                            noted = true;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
                        match auth_headers(cfg, http.get(&url))
                            .timeout(std::time::Duration::from_secs(15))
                            .send()
                            .await
                        {
                            Ok(r) if r.status().is_success() => {
                                if let Ok(fresh) = r.json::<Value>().await {
                                    v = fresh;
                                }
                            }
                            _ => break,
                        }
                    }
                    return Ok(parse_job(&v));
                }
                // heartbeat only — the polls settle to 2s, so ~every 40s
                if attempt.is_multiple_of(20) && attempt > 20 {
                    log(&format!("hub job {job_id}: still {status}…"));
                }
            }
            Ok(r) => log(&format!("hub poll HTTP {}", r.status())),
            Err(e) => log(&format!("hub poll error ({e})")),
        }
        let wait = if attempt <= 20 { 400 } else { 2000 };
        tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
    }
}

pub fn parse_job(v: &Value) -> HubJob {
    let mut results = Vec::new();
    if let Some(arr) = v.get("results").and_then(|r| r.as_array()) {
        for r in arr {
            let found = r
                .get("found")
                .and_then(|f| f.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|h| {
                            let site = h.get("site").and_then(|s| s.as_str())?;
                            let url = h.get("url").and_then(|u| u.as_str()).unwrap_or("");
                            Some((site.to_string(), url.to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            // hub contract (backend/tools.py): {key, value | url}
            let info = r
                .get("info")
                .and_then(|f| f.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|kv| {
                            let k = kv
                                .get("key")
                                .or_else(|| kv.get("k"))
                                .and_then(|s| s.as_str())?;
                            let val = ["value", "url", "v"]
                                .iter()
                                .filter_map(|f| kv.get(f).and_then(|s| s.as_str()))
                                .next()
                                .unwrap_or("");
                            Some((k.to_string(), val.to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let qtype = r.get("qtype").and_then(|s| s.as_str()).unwrap_or("unknown").to_string();
            let job_qvalue = match v.get("value") {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Object(m)) => m.get(&qtype).and_then(|x| x.as_str()).map(String::from),
                _ => None,
            };
            results.push(HubResult {
                qtype: qtype.clone(),
                qvalue: r
                    .get("qvalue")
                    .and_then(|s| s.as_str())
                    .map(String::from)
                    .or(job_qvalue)
                    .unwrap_or_default(),
                tool: r.get("tool").and_then(|s| s.as_str()).unwrap_or("hub").to_string(),
                status: r.get("status").and_then(|s| s.as_str()).unwrap_or("unknown").to_string(),
                found,
                info,
                error: r.get("error").and_then(|s| s.as_str()).map(String::from),
            });
        }
    }
    let hits = parse_hits(v, &results);
    HubJob {
        id: v.get("id").and_then(|s| s.as_str()).unwrap_or("unknown").to_string(),
        status: v.get("status").and_then(|s| s.as_str()).unwrap_or("unknown").to_string(),
        name: v
            .get("value")
            .and_then(|value| value.get("name"))
            .and_then(|s| s.as_str())
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(String::from),
        results,
        hits,
    }
}

/// A hub job that carries a subject name (`value.name`) → the person in the
/// case, with every handle the job swept hung off it as analyst-provided. A
/// person of that name already in the case is reused.
pub fn attach_name(store: &Store, case_id: &str, job: &HubJob) -> Result<Option<Entity>, String> {
    let Some(name) = job.name.as_deref() else {
        return Ok(None);
    };
    let person = match store
        .list_entities(case_id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|e| {
            e.etype.as_str() == "person"
                && (crate::connectors::enrich::same_person_name(&e.label, name)
                    || nexus_core::similarity(&e.label, name) > 0.93)
        }) {
        Some(p) => p,
        None => {
            let out = store
                .add_entity(
                    case_id,
                    NewEntity::new(EType::Person, name)
                        .with_confidence(1.0)
                        .with_data(json!({"via": "hub", "hub_job": job.id})),
                )
                .map_err(|e| e.to_string())?;
            let _ = store.render_doc(&out.entity.id);
            out.entity
        }
    };
    let mut seen: Vec<&str> = Vec::new();
    for r in &job.results {
        if r.qtype != "username" || r.qvalue.is_empty() || seen.contains(&r.qvalue.as_str()) {
            continue;
        }
        seen.push(&r.qvalue);
        let handle = match subject_entity(store, case_id, None, "username", &r.qvalue)? {
            h if h.data.get("origin").is_some() => h,
            h => {
                let mut data = h.data.clone();
                if let Some(o) = data.as_object_mut() {
                    o.insert("origin".into(), json!("provided"));
                    o.insert("derived_from".into(), json!(person.label));
                }
                store
                    .update_entity(
                        &h.id,
                        nexus_core::EntityPatch { label: None, data: Some(data), pinned: None, confidence: None },
                    )
                    .map_err(|e| e.to_string())?
            }
        };
        let linked = store
            .list_entity_relations(&person.id)
            .map_err(|e| e.to_string())?
            .iter()
            .any(|x| x.src == person.id && x.dst == handle.id && x.rel == "uses");
        if !linked {
            store
                .add_relation(
                    NewRelation::new(case_id, &person.id, &handle.id, "uses")
                        .with_confidence(crate::connectors::identity::base_confidence("provided"))
                        .with_source("hub")
                        .with_evidence(json!({"origin": "provided", "of": person.label})),
                )
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(Some(person))
}

/// Parse a job snapshot into ranked hits. A hub running hits.py sends `hits`;
/// an older one sends only per-tool `found` lists, which are merged here by
/// (platform, handle) and tiered with the static soft-404 seed.
pub fn parse_hits(v: &Value, results: &[HubResult]) -> Vec<HubHit> {
    let mut out: Vec<HubHit> = Vec::new();
    if let Some(arr) = v.get("hits").and_then(|h| h.as_array()) {
        for h in arr {
            if !h.is_object() {
                continue;
            }
            let url = h.get("url").and_then(|u| u.as_str()).filter(|u| !u.is_empty()).map(String::from);
            let host = h
                .get("host")
                .and_then(|s| s.as_str())
                .map(String::from)
                .or_else(|| url.as_deref().map(host_of))
                .unwrap_or_default();
            let platform = h
                .get("platform")
                .and_then(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| reg_domain(&host));
            let tier = h.get("tier").and_then(|s| s.as_str()).unwrap_or("single").to_string();
            out.push(HubHit {
                qtype: h.get("qtype").and_then(|s| s.as_str()).unwrap_or("username").to_string(),
                qvalue: h.get("qvalue").and_then(|s| s.as_str()).unwrap_or("").to_string(),
                site: h.get("site").and_then(|s| s.as_str()).unwrap_or("").to_string(),
                host,
                platform,
                handle: h.get("handle").and_then(|s| s.as_str()).map(String::from),
                url,
                tools: h
                    .get("tools")
                    .and_then(|t| t.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                    .unwrap_or_default(),
                tier,
                reason: h.get("reason").and_then(|s| s.as_str()).unwrap_or("").to_string(),
                check: h.get("check").and_then(|c| c.get("state")).and_then(|s| s.as_str()).map(String::from),
                check_title: h.get("check").and_then(|c| c.get("title")).and_then(|s| s.as_str()).filter(|t| !t.is_empty()).map(String::from),
            });
        }
        return out;
    }

    let mut keys: Vec<String> = Vec::new();
    for r in results {
        for (site, url) in &r.found {
            let host = if url.is_empty() { String::new() } else { host_of(url) };
            let platform = if url.is_empty() { String::new() } else { reg_domain(&host) };
            let handle_present = !url.is_empty()
                && !r.qvalue.is_empty()
                && (url.to_lowercase().contains(&format!("/{}/", r.qvalue.to_lowercase()))
                    || url.to_lowercase().contains(&format!("/@{}/", r.qvalue.to_lowercase()))
                    || host.starts_with(&format!("{}.", r.qvalue.to_lowercase())));
            let key = if handle_present {
                format!("{}|{}", r.qtype, platform)
            } else {
                format!("{}|{}", r.qtype, url)
            };
            if let Some(pos) = keys.iter().position(|k| *k == key) {
                if !out[pos].tools.contains(&r.tool) {
                    out[pos].tools.push(r.tool.clone());
                }
                continue;
            }
            keys.push(key);
            let soft = !host.is_empty()
                && SOFT_HOSTS.iter().any(|s| host == *s || host.ends_with(&format!(".{s}")));
            let tools = vec![r.tool.clone()];
            out.push(HubHit {
                qtype: r.qtype.clone(),
                qvalue: r.qvalue.clone(),
                site: site.clone(),
                url: if url.is_empty() { None } else { Some(url.clone()) },
                host,
                platform,
                handle: if url.is_empty() { None } else { Some(r.qvalue.clone()) },
                tools,
                tier: if soft { "filtered".into() } else { "single".into() },
                reason: if soft {
                    "answers 200 for any username (soft-404 seed)".into()
                } else {
                    "single tool".into()
                },
                check: None,
                check_title: None,
            });
        }
    }
    // corroboration from a legacy hub: two tools agreeing = verified
    for h in out.iter_mut() {
        if !h.soft() && h.tools.len() >= 2 {
            h.tier = "verified".into();
            h.reason = format!("confirmed by {} tools", h.tools.len());
        }
    }
    out
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Run a scan and ingest everything into the case.
#[allow(clippy::too_many_arguments)]
pub async fn scan_and_ingest(
    http: &reqwest::Client,
    cfg: &ConnectorCfg,
    store: &Store,
    case_id: &str,
    target: Option<&nexus_core::Entity>,
    kind: &str,
    value: &str,
    jev_gate: bool,
    fast: bool,
    mut log: impl FnMut(&str),
) -> Result<(String, IngestCounts), String> {
    if kind == "username" && value.split_whitespace().count() > 1 {
        return Err(
            "username scans need a single handle (no spaces). For a person's name add a person \
             entity and run ◆ investigate — it derives and discovers handles from the name."
                .into(),
        );
    }
    let job_id = post_scan(http, cfg, kind, value, fast).await?;
    log(&format!(
        "hub job {job_id} queued for {kind} “{value}”{}",
        if fast { " (fast pass)" } else { "" }
    ));
    let job = poll_job(http, cfg, &job_id, &mut log).await?;

    // optional calibrated noise gate — FLAG, never drop
    let mut flags: HashMap<String, String> = HashMap::new();
    if jev_gate && crate::connectors::jev::key_present(cfg) {
        let mut checked = 0;
        for hit in &job.hits {
            if hit.soft() || hit.url.is_none() || hit.qtype != "username" || checked >= 40 {
                continue;
            }
            checked += 1;
            let state = format!(
                "OSINT username scan hit. Tool(s): {}. Site: {}. URL: {}. Searched value: “{}”.",
                hit.tools.join(", "),
                hit.site,
                hit.url.clone().unwrap_or_default(),
                hit.qvalue
            );
            match crate::connectors::jev::noul(
                http,
                cfg,
                &state,
                "Is this likely a GENUINE profile/account match (not a coincidental or false hit)?",
            )
            .await
            {
                Ok((false, conf)) => {
                    let note = format!("jev gate flagged (conf {conf:.2}) — verify manually");
                    log(&format!("jev gate flagged {}: {note}", hit.site));
                    flags.insert(hit.key(), note);
                }
                Ok((true, _)) => {}
                Err(e) => {
                    log(&format!("jev gate unavailable ({e})"));
                    break;
                }
            }
        }
    }

    let out = ingest_job(store, case_id, target, &job, &flags, &mut log);
    // The open web. A number's facts say what it is; only a search says
    // whether anybody publishes it — and only reading the pages says which
    // results are about this number at all.
    let out = match out {
        Ok((summary, counts)) if kind == "phone" => {
            let web = match subject_entity(store, case_id, target, "phone", value) {
                Ok(subject) => match store.get_entity(&subject.id) {
                    Ok(Some(fresh)) => super::phone::on_the_web(http, cfg, store, case_id, &fresh).await,
                    _ => Ok(super::phone::Outcome::Recent),
                },
                Err(e) => Err(e),
            };
            match web {
                Ok(outcome) => {
                    if let Some(line) = outcome.line() {
                        log(line);
                    }
                    Ok(match outcome {
                        super::phone::Outcome::Searched(line) => (format!("{summary} · {line}"), counts),
                        _ => (summary, counts),
                    })
                }
                Err(e) => {
                    log(&format!("open web: {e}"));
                    Ok((summary, counts))
                }
            }
        }
        other => other,
    };
    // which pass swept a handle is worth keeping: a light pass (nobody had
    // vouched for it yet) is worth the full site list once somebody does
    if kind == "username" {
        if let Some(t) = target {
            stamp_pass(store, t, fast);
        }
    }
    out
}

/// `swept_fast` on a handle: set by a light pass, cleared by a full one.
fn stamp_pass(store: &Store, handle: &nexus_core::Entity, fast: bool) {
    let Ok(Some(fresh)) = store.get_entity(&handle.id) else { return };
    let mut data = fresh.data.clone();
    let Some(o) = data.as_object_mut() else { return };
    if fast {
        o.insert("swept_fast".into(), json!(true));
    } else {
        o.remove("swept_fast");
    }
    // a sweep that ran is a result, even where the hub had nothing to say
    o.entry(String::from("swept_at")).or_insert_with(|| json!(nexus_core::now_iso()));
    let _ = store.update_entity(&handle.id, nexus_core::EntityPatch {
        label: None, data: Some(data), pinned: None, confidence: None,
    });
}

/// Ingest a finished hub job snapshot (live scan or an imported job).
pub fn ingest_job(
    store: &Store,
    case_id: &str,
    target: Option<&nexus_core::Entity>,
    job: &HubJob,
    flags: &HashMap<String, String>,
    mut log: impl FnMut(&str),
) -> Result<(String, IngestCounts), String> {
    let mut counts = IngestCounts::default();
    // every (qtype, qvalue) the job says something about
    let mut subjects: Vec<(String, String)> = Vec::new();
    for h in &job.hits {
        if !subjects.iter().any(|(t, v)| *t == h.qtype && *v == h.qvalue) {
            subjects.push((h.qtype.clone(), h.qvalue.clone()));
        }
    }
    for r in &job.results {
        if !r.found.is_empty() || !r.info.is_empty() {
            if !subjects.iter().any(|(t, v)| *t == r.qtype && *v == r.qvalue) {
                subjects.push((r.qtype.clone(), r.qvalue.clone()));
            }
        }
    }
    if subjects.is_empty() {
        for r in &job.results {
            if let Some(err) = &r.error {
                log(&format!("hub {}/{} error: {}", r.tool, r.qtype, truncate(err, 120)));
            }
        }
        // a scan that ran and found nothing is a result: stamp the subject, so
        // "checked, nothing found" is never read as "never checked"
        if let Some(t) = target.filter(|_| job.results.iter().any(|r| r.status == "done")) {
            if matches!(t.etype.as_str(), "email" | "phone" | "image") {
                let mut data = t.data.clone();
                if let Some(o) = data.as_object_mut() {
                    o.insert("scanned_at".into(), json!(nexus_core::now_iso()));
                    o.insert("scan_job".into(), json!(job.id));
                    if t.etype.as_str() == "image" {
                        o.insert("pages".into(), json!(0));
                    }
                }
                let _ = store.update_entity(&t.id, nexus_core::EntityPatch {
                    label: None, data: Some(data), pinned: None, confidence: None,
                });
            }
        }
        return Ok(("hub returned nothing for this subject".into(), counts));
    }

    let mut summaries = Vec::new();
    for (qtype, qvalue) in &subjects {
        let subject = subject_entity(store, case_id, target, qtype, qvalue)?;
        let hits: Vec<&HubHit> = job.hits.iter().filter(|h| &h.qtype == qtype && &h.qvalue == qvalue).collect();
        let results: Vec<&HubResult> = job.results.iter().filter(|r| &r.qtype == qtype && &r.qvalue == qvalue).collect();
        let summary = match qtype.as_str() {
            "username" => ingest_username(store, case_id, &subject, &hits, flags, job, &mut counts)?,
            "email" => ingest_email(store, case_id, &subject, &hits, &results, job, &mut counts)?,
            "phone" => ingest_phone(store, case_id, &subject, &hits, &results, job, &mut counts)?,
            "image" => ingest_image(store, case_id, &subject, &hits, job, &mut counts)?,
            other => format!("unsupported scan kind {other}"),
        };
        for r in &results {
            if let Some(err) = &r.error {
                log(&format!("hub {}/{} error: {}", r.tool, r.qtype, truncate(err, 120)));
            }
        }
        log(&format!("{qtype} “{qvalue}”: {summary}"));
        summaries.push(format!("{qvalue}: {summary}"));
        let _ = store.add_timeline(
            NewEvent::new(case_id, "scan", format!("hub scan {qtype} “{qvalue}”"))
                .with_entity(subject.id.clone())
                .with_detail(json!({"qtype": qtype, "summary": summary, "job": job.id}))
                .with_source("hub"),
        );
    }
    Ok((summaries.join("; "), counts))
}

/// The in-case entity a subject belongs to: the scan target when it matches,
/// else an existing identifier, else a freshly created one.
fn subject_entity(
    store: &Store,
    case_id: &str,
    target: Option<&Entity>,
    qtype: &str,
    qvalue: &str,
) -> Result<Entity, String> {
    if let Some(t) = target {
        // older hubs omit qvalue on results — the scan target IS the subject
        if qvalue.is_empty() || t.label.eq_ignore_ascii_case(qvalue) {
            return Ok(t.clone());
        }
    }
    let etype = etype_for_qtype(qtype).ok_or_else(|| format!("unsupported scan kind {qtype:?}"))?;
    if let Some(e) = store
        .find_entity(case_id, etype.as_str(), qvalue)
        .map_err(|e| e.to_string())?
    {
        return Ok(e);
    }
    let out = store
        .add_entity(
            case_id,
            NewEntity::new(etype, qvalue)
                .with_confidence(1.0)
                .with_data(json!({"scanned": true, "via": "hub"})),
        )
        .map_err(|e| e.to_string())?;
    let _ = store.render_doc(&out.entity.id);
    Ok(out.entity)
}

/// Evidence once per (subject, url, title) — rescans must not pile up rows.
pub(crate) fn add_evidence_once(
    store: &Store,
    case_id: &str,
    subject: &str,
    kind: &str,
    title: &str,
    url: Option<&str>,
    snippet: &str,
    raw: Value,
    confidence: f64,
) -> Result<bool, String> {
    let existing = store.list_evidence(subject).map_err(|e| e.to_string())?;
    if existing
        .iter()
        .any(|e| e.title.as_deref() == Some(title) && e.url.as_deref() == url)
    {
        return Ok(false);
    }
    let mut new = NewEvidence::new(case_id, subject, kind)
        .with_title(title)
        .with_snippet(snippet)
        .with_raw(raw)
        .with_confidence(confidence);
    if let Some(u) = url {
        new = new.with_url(u);
    }
    store.add_evidence(new).map_err(|e| e.to_string())?;
    Ok(true)
}

fn ingest_username(
    store: &Store,
    case_id: &str,
    handle: &Entity,
    hits: &[&HubHit],
    flags: &HashMap<String, String>,
    job: &HubJob,
    counts: &mut IngestCounts,
) -> Result<String, String> {
    let mut kept = 0usize;
    let mut filtered = 0usize;
    let mut tiers: HashMap<&str, usize> = HashMap::new();
    for hit in hits {
        let Some(url) = hit.url.as_deref().filter(|u| !u.is_empty()) else {
            continue;
        };
        // soft-404s answer "found" for anyone; a page the hub saw gone is no
        // account — both stay as evidence on the handle, never as profile nodes
        if hit.soft() || hit.gone() {
            filtered += 1;
            let title = if hit.soft() {
                format!("soft-404 filtered: {}", hit.site)
            } else {
                format!("page gone (404): {}", hit.site)
            };
            let mut raw = json!({"tools": hit.tools, "job": job.id, "handle": hit.qvalue});
            if hit.soft() {
                raw["soft"] = json!(true);
            } else {
                raw["page_check"] = json!("gone");
            }
            add_evidence_once(
                store, case_id, &handle.id, "tool_result",
                &title, Some(url),
                &format!("{} — {}", hit.reason, hit.tools.join("+")),
                raw,
                0.1,
            )?;
            counts.filtered += 1;
            continue;
        }
        let handle_name = hit.handle.clone().unwrap_or_else(|| handle.label.clone());
        let platform = if hit.platform.is_empty() { hit.host.clone() } else { hit.platform.clone() };
        let label = format!("{handle_name} @ {platform}");
        let mut confidence = tier_conf(&hit.tier);
        // the hub itself saw the page: a confirmed page is firmer than any tool's claim
        if hit.check.as_deref() == Some("confirmed") {
            confidence = confidence.max(0.85);
        }
        let mut note = hit.reason.clone();
        if let Some(flag) = flags.get(&hit.key()) {
            confidence = confidence.min(0.5);
            note = flag.clone();
        }
        *tiers.entry(hit.tier.as_str()).or_insert(0) += 1;

        let outcome = store
            .add_entity(
                case_id,
                NewEntity::new(EType::SocialProfile, &label)
                    .with_confidence(confidence)
                    .with_data(json!({
                        "platform": platform, "host": hit.host, "url": url,
                        "username": handle_name, "scan_value": hit.qvalue,
                        "tools": hit.tools, "tier": hit.tier, "source": "hub",
                        "page_check": hit.check,
                    })),
            )
            .map_err(|e| e.to_string())?;
        let profile = outcome.entity;
        if !outcome.deduplicated {
            counts.entities += 1;
        }

        // handle —has_profile→ profile (one edge per pair)
        let linked = store
            .list_entity_relations(&handle.id)
            .map_err(|e| e.to_string())?
            .iter()
            .any(|r| r.dst == profile.id && r.rel == REL_HAS_PROFILE);
        if !linked {
            store
                .add_relation(
                    NewRelation::new(case_id, &handle.id, &profile.id, REL_HAS_PROFILE)
                        .with_confidence(confidence)
                        .with_source(format!("hub:{}", hit.tools.join("+")))
                        .with_evidence(json!({
                            "title": format!("{}: {}", hit.tools.join("+"), hit.site), "url": url,
                        })),
                )
                .map_err(|e| e.to_string())?;
            counts.relations += 1;
        }

        if add_evidence_once(
            store, case_id, &profile.id, "tool_result",
            &format!("{}: {}", hit.tools.join("+"), hit.site), Some(url), &note,
            json!({"tools": hit.tools, "tier": hit.tier, "job": job.id, "handle": hit.qvalue}),
            confidence,
        )? {
            counts.evidence += 1;
        }
        kept += 1;
    }
    let mut parts: Vec<String> = tiers
        .iter()
        .map(|(t, n)| format!("{n} {t}"))
        .collect();
    parts.sort();
    let mut summary = format!("{} profile{}", kept, if kept == 1 { "" } else { "s" });
    if !parts.is_empty() {
        summary.push_str(&format!(" ({})", parts.join(", ")));
    }
    if filtered > 0 {
        summary.push_str(&format!(" · {filtered} soft-404 filtered"));
    }
    // stamp the handle: a rescan decision reads this, nothing else (evidence
    // from other sources must not make a handle look swept)
    let mut data = handle.data.clone();
    if let Some(o) = data.as_object_mut() {
        o.insert("swept_at".into(), json!(nexus_core::now_iso()));
        o.insert("sweep_job".into(), json!(job.id));
    }
    let _ = store.update_entity(&handle.id, nexus_core::EntityPatch {
        label: None, data: Some(data), pinned: None, confidence: None,
    });
    Ok(summary)
}

fn ingest_email(
    store: &Store,
    case_id: &str,
    email: &Entity,
    hits: &[&HubHit],
    results: &[&HubResult],
    job: &HubJob,
    counts: &mut IngestCounts,
) -> Result<String, String> {
    let mut registrations: Vec<String> = Vec::new();
    // pre-existing registrations survive the merge
    if let Some(prev) = email.data.get("registrations").and_then(|r| r.as_array()) {
        registrations.extend(prev.iter().filter_map(|x| x.as_str().map(String::from)));
    }
    let mut profiles = 0usize;
    for hit in hits {
        match hit.url.as_deref().filter(|u| !u.is_empty()) {
            // a profile page tied to the address (gravatar-style accounts)
            Some(url) => {
                let platform = if hit.platform.is_empty() { hit.host.clone() } else { hit.platform.clone() };
                let outcome = store
                    .add_entity(
                        case_id,
                        NewEntity::new(EType::SocialProfile, &format!("{} @ {}", hit.handle.clone().unwrap_or_else(|| email.label.clone()), platform))
                            .with_confidence(tier_conf(&hit.tier))
                            .with_data(json!({"platform": platform, "host": hit.host, "url": url, "email": hit.qvalue, "source": "hub"})),
                    )
                    .map_err(|e| e.to_string())?;
                if !outcome.deduplicated {
                    counts.entities += 1;
                }
                let linked = store
                    .list_entity_relations(&email.id)
                    .map_err(|e| e.to_string())?
                    .iter()
                    .any(|r| r.dst == outcome.entity.id);
                if !linked {
                    store
                        .add_relation(
                            NewRelation::new(case_id, &email.id, &outcome.entity.id, "uses")
                                .with_confidence(0.8)
                                .with_source(format!("hub:{}", hit.tools.join("+"))),
                        )
                        .map_err(|e| e.to_string())?;
                    counts.relations += 1;
                }
                profiles += 1;
            }
            // holehe: "this address is registered on {site}"
            None => {
                let site = hit.site.trim().to_string();
                if site.is_empty() {
                    continue;
                }
                let key = site.to_lowercase();
                if !registrations.iter().any(|r| r.eq_ignore_ascii_case(&key)) {
                    registrations.push(key);
                }
                if add_evidence_once(
                    store, case_id, &email.id, "tool_result",
                    &format!("{}: registered on {}", hit.tools.join("+"), site), None,
                    "account exists for this address (password-reset flow)",
                    json!({"tools": hit.tools, "registration": site, "job": job.id}),
                    0.8,
                )? {
                    counts.evidence += 1;
                }
            }
        }
    }
    // stamp the address: an exposure read must tell "checked, nothing found"
    // from "never checked"
    let ran = results.iter().any(|r| r.status == "done");
    let mut data = email.data.clone();
    if let Some(obj) = data.as_object_mut() {
        if !registrations.is_empty() {
            obj.insert("registrations".into(), json!(registrations));
        }
        if ran {
            obj.insert("scanned_at".into(), json!(nexus_core::now_iso()));
            obj.insert("scan_job".into(), json!(job.id));
        }
    }
    let _ = store.update_entity(&email.id, nexus_core::EntityPatch {
        label: None, data: Some(data), pinned: None, confidence: None,
    });
    let _ = results;
    let n = registrations.len();
    let mut summary = format!("{n} registration{}", if n == 1 { "" } else { "s" });
    if profiles > 0 {
        summary.push_str(&format!(" · {profiles} profile{}", if profiles == 1 { "" } else { "s" }));
    }
    Ok(summary)
}

fn ingest_phone(
    store: &Store,
    case_id: &str,
    phone: &Entity,
    hits: &[&HubHit],
    results: &[&HubResult],
    job: &HubJob,
    counts: &mut IngestCounts,
) -> Result<String, String> {
    let mut facts = 0usize;
    let mut pivots = 0usize;
    let mut registrations: Vec<String> = Vec::new();
    if let Some(prev) = phone.data.get("registrations").and_then(|r| r.as_array()) {
        registrations.extend(prev.iter().filter_map(|x| x.as_str().map(String::from)));
    }
    let mut data = phone.data.clone();
    // the hub's phone tool: key facts ("Carrier: …") + search-pivot links (https://…)
    for r in results {
        for (key, val) in &r.info {
            if val.starts_with("http") {
                // one Google search per site to try by hand. They are links,
                // not findings: titled for the site they search, and marked
                // so the workbench folds them away from the evidence
                if add_evidence_once(
                    store, case_id, &phone.id, "tool_result",
                    &format!("search link: {}", search_link_label(val)), Some(val), "a search-engine page to try by hand",
                    json!({"tool": r.tool, "job": job.id, "kind": "search_link"}),
                    0.2,
                )? {
                    counts.evidence += 1;
                    pivots += 1;
                }
            } else {
                if let Some(obj) = data.as_object_mut() {
                    obj.insert(key.clone(), json!(val));
                }
                if add_evidence_once(
                    store, case_id, &phone.id, "tool_result",
                    &format!("{}: {}", r.tool, key), None, val,
                    json!({"tool": r.tool, "job": job.id}),
                    0.8,
                )? {
                    counts.evidence += 1;
                    facts += 1;
                }
            }
        }
    }
    // ignorant: "phone number found on {site}"
    for hit in hits {
        let site = hit.site.split(':').next().unwrap_or(&hit.site).trim().to_string();
        if site.is_empty() {
            continue;
        }
        if !registrations.iter().any(|r| r.eq_ignore_ascii_case(&site)) {
            registrations.push(site.clone());
        }
        if add_evidence_once(
            store, case_id, &phone.id, "tool_result",
            &format!("{}: registered on {}", hit.tools.join("+"), site), None,
            "phone number registered on this platform",
            json!({"tools": hit.tools, "registration": site, "job": job.id}),
            0.7,
        )? {
            counts.evidence += 1;
        }
    }
    if let Some(obj) = data.as_object_mut() {
        if !registrations.is_empty() {
            obj.insert("registrations".into(), json!(registrations));
        }
        // the scan ran: stamp it, as an e-mail or image scan does, so "checked"
        // is never read back as "never checked"
        obj.insert("scanned_at".into(), json!(nexus_core::now_iso()));
        obj.insert("scan_job".into(), json!(job.id));
    }
    let _ = store.update_entity(&phone.id, nexus_core::EntityPatch {
        label: None, data: Some(data), pinned: None, confidence: None,
    });
    let carrier = phone_carrier(store, &phone.id);
    let mut parts = Vec::new();
    if let Some(c) = carrier {
        parts.push(format!("carrier {c}"));
    }
    parts.push(format!("{facts} fact{}", if facts == 1 { "" } else { "s" }));
    if !registrations.is_empty() {
        parts.push(format!("{} registration{}", registrations.len(), if registrations.len() == 1 { "" } else { "s" }));
    }
    if pivots > 0 {
        parts.push(format!("{pivots} search pivot{}", if pivots == 1 { "" } else { "s" }));
    }
    Ok(parts.join(" · "))
}

fn phone_carrier(store: &Store, phone_id: &str) -> Option<String> {
    store
        .get_entity(phone_id)
        .ok()
        .flatten()
        .and_then(|e| {
            e.data
                .get("Carrier")
                .or_else(|| e.data.get("carrier"))
                .and_then(|c| c.as_str().map(String::from))
        })
}

/// What a search link searches, for its title: `site:x.com "…"` → `x.com`;
/// any other query → its first words.
fn search_link_label(url: &str) -> String {
    let q = url.split("q=").nth(1).and_then(|rest| rest.split('&').next()).unwrap_or("");
    let decoded = percent_decode(q);
    let first = decoded.split_whitespace().next().unwrap_or("").trim_matches('"');
    // `site:x.com "…"` searches one site; the other dorks search by file type or title
    let documents = first.starts_with("ext:") || first.starts_with("(ext:");
    let label = if documents {
        "documents (doc, pdf…)".to_string()
    } else if first.starts_with("intitle:") {
        "pages titled with the number".to_string()
    } else if first.starts_with("intext:") {
        // `intext:"…" site:x.com` names its site second
        decoded.split_whitespace().find_map(|w| w.strip_prefix("site:")).unwrap_or("pages naming the number").to_string()
    } else {
        first.strip_prefix("site:").unwrap_or(first).to_string()
    };
    if label.is_empty() { "the web".to_string() } else { label.chars().take(48).collect() }
}


/// `%XX` and `+` — enough to read a search query.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn ingest_image(
    store: &Store,
    case_id: &str,
    image: &Entity,
    hits: &[&HubHit],
    job: &HubJob,
    counts: &mut IngestCounts,
) -> Result<String, String> {
    // What a reverse-image search lists is not what carries the photo: its
    // results are pages with this image or ones like it. The hub read each
    // page — one whose own markup names the photo's address carries it; the
    // rest are look-alikes (or a copy under another address, which this check
    // cannot see), or pages that would not be read.
    let mut pages = 0usize;
    let mut listed = 0usize;
    let mut unread = 0usize;
    for hit in hits {
        let Some(url) = hit.url.as_deref() else { continue };
        let carries = hit.check.as_deref() == Some("confirmed");
        if matches!(hit.check.as_deref(), None | Some("blocked") | Some("error")) {
            unread += 1;
        }
        let whose = hit.check_title.as_deref().map(|t| format!("{t} — ")).unwrap_or_default();
        let what = match hit.check.as_deref() {
            Some("confirmed") => "carries this photo: the page names the photo's own address",
            Some("up") => "an image like it: the page, as read, does not name the photo's address — a look-alike, or a copy under another address",
            Some("gone") => "is gone",
            _ => "could not be read to check",
        };
        if add_evidence_once(
            store, case_id, &image.id, "tool_result",
            &format!("{}: {}", hit.tools.join("+"), hit.host), Some(url),
            &format!("{whose}{what} ({})", hit.reason),
            json!({"tools": hit.tools, "job": job.id, "photo_on_page": carries, "page_check": hit.check, "page_title": hit.check_title}),
            if carries { 0.6 } else { 0.2 },
        )? {
            counts.evidence += 1;
            listed += 1;
            pages += usize::from(carries);
        }
    }
    let mut data = image.data.clone();
    if let Some(obj) = data.as_object_mut() {
        obj.insert("scanned_at".into(), json!(nexus_core::now_iso()));
        obj.insert("pages".into(), json!(pages));
        obj.insert("listed".into(), json!(listed));
        obj.insert("unread".into(), json!(unread));
        obj.insert("scan_job".into(), json!(job.id));
    }
    let _ = store.update_entity(&image.id, nexus_core::EntityPatch {
        label: None, data: Some(data), pinned: None, confidence: None,
    });
    Ok(match (pages, listed) {
        (_, 0) => String::from("no page listed"),
        (0, _) => format!("{listed} page(s) listed with images like it — none names the photo's own address"),
        (1, listed) => format!("1 page carries this photo ({listed} listed)"),
        (n, listed) => format!("{n} pages carry this photo ({listed} listed)"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_link_is_titled_for_what_it_searches() {
        let label = |q: &str| search_link_label(&format!("https://www.google.com/search?q={q}"));
        assert_eq!(label("site%3Areceive-sms.com+intext%3A%2261400000001%22"), "receive-sms.com");
        assert_eq!(label("%28ext%3Adoc+%7C+ext%3Apdf%29+%2261400000001%22"), "documents (doc, pdf…)");
        assert_eq!(label("intitle%3A%22Phone+number%22+%2261400000001%22"), "pages titled with the number");
        assert_eq!(label("intext%3A%2261400000001%22+site%3Alinkedin.com"), "linkedin.com");
    }
}
