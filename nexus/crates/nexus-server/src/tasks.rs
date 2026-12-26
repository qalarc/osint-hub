//! Task engine: async connector runs with live SSE logs.
//! Tasks are in-memory (restart clears the queue — case data persists).

use crate::state::AppState;
use nexus_core::{NewEntity, Store};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::{broadcast, mpsc};

#[derive(Debug, Clone)]
pub struct LogLine {
    pub ts: String,
    pub level: String,
    pub msg: String,
}

pub struct TaskRec {
    pub id: String,
    pub case_id: String,
    pub kind: String,
    pub status: Mutex<String>, // queued|running|done|error
    pub target: Option<String>,
    pub params: Value,
    pub created_at: String,
    pub finished_at: Mutex<Option<String>>,
    pub summary: Mutex<String>,
    pub ingested: Mutex<crate::connectors::IngestCounts>,
    pub logs: Mutex<Vec<LogLine>>,
    pub log_tx: broadcast::Sender<String>,
}

impl TaskRec {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "case_id": self.case_id,
            "kind": self.kind,
            "status": self.status.lock().unwrap().clone(),
            "target": self.target,
            "params": self.params,
            "created_at": self.created_at,
            "finished_at": self.finished_at.lock().unwrap().clone(),
            "summary": self.summary.lock().unwrap().clone(),
            "ingested": self.ingested.lock().unwrap().clone(),
            "logs": self.logs.lock().unwrap().iter().map(|l| json!({
                "task_id": self.id, "level": l.level, "msg": l.msg, "ts": l.ts,
            })).collect::<Vec<_>>(),
        })
    }

    pub fn snapshot(&self) -> Value {
        let mut v = self.to_json();
        v["logs"] = json!([]); // snapshot without log bulk
        v
    }
}

pub struct TaskEngine {
    tx: mpsc::Sender<Arc<TaskRec>>,
    reg: RwLock<Vec<Arc<TaskRec>>>,
}

impl TaskEngine {
    pub fn new() -> (Arc<Self>, mpsc::Receiver<Arc<TaskRec>>) {
        let (tx, rx) = mpsc::channel(64);
        (Arc::new(Self { tx, reg: RwLock::new(Vec::new()) }), rx)
    }

    pub fn spawn_task(
        &self,
        case_id: &str,
        kind: &str,
        target: Option<String>,
        params: Value,
    ) -> Arc<TaskRec> {
        let (log_tx, _) = broadcast::channel(1024);
        let rec = Arc::new(TaskRec {
            id: nexus_core::new_id("t"),
            case_id: case_id.to_string(),
            kind: kind.to_string(),
            status: Mutex::new("queued".into()),
            target,
            params,
            created_at: nexus_core::now_iso(),
            finished_at: Mutex::new(None),
            summary: Mutex::new(String::new()),
            ingested: Mutex::new(Default::default()),
            logs: Mutex::new(Vec::new()),
            log_tx,
        });
        {
            let mut reg = self.reg.write().unwrap();
            reg.insert(0, rec.clone());
            reg.truncate(100);
        }
        if self.tx.try_send(rec.clone()).is_err() {
            *rec.status.lock().unwrap() = "error".into();
            *rec.summary.lock().unwrap() = "task queue full".into();
        }
        rec
    }

    pub fn get(&self, id: &str) -> Option<Arc<TaskRec>> {
        self.reg
            .read()
            .unwrap()
            .iter()
            .find(|t| t.id == id)
            .cloned()
    }

    pub fn list(&self, case_id: Option<&str>, limit: usize) -> Vec<Arc<TaskRec>> {
        self.reg
            .read()
            .unwrap()
            .iter()
            .filter(|t| case_id.map(|c| t.case_id == c).unwrap_or(true))
            .take(limit)
            .cloned()
            .collect()
    }

    pub fn latest_for_case(&self, case_id: &str) -> Option<Arc<TaskRec>> {
        self.list(Some(case_id), 1).into_iter().next()
    }
}

/// Log into the record + push to live subscribers.
pub fn log_line(rec: &TaskRec, level: &str, msg: &str) {
    let line = LogLine {
        ts: nexus_core::now_iso(),
        level: level.to_string(),
        msg: msg.to_string(),
    };
    {
        let mut logs = rec.logs.lock().unwrap();
        logs.push(line.clone());
        if logs.len() > 500 {
            let drop = logs.len() - 500;
            logs.drain(0..drop);
        }
    }
    let _ = rec.log_tx.send(serde_json::json!({
        "task_id": rec.id, "level": line.level, "msg": line.msg, "ts": line.ts,
    }).to_string());
}

/// Worker loop — two of these run for the lifetime of the server.
pub async fn worker(state: Arc<AppState>, mut rx: mpsc::Receiver<Arc<TaskRec>>) {
    while let Some(rec) = rx.recv().await {
        run_task(state.clone(), rec).await;
    }
}

/// Operator-facing note that reaches the concierge tail without a session.
pub fn usage_note(state: &crate::state::AppState, kind: &str, detail: &str) {
    let row = json!({
        "ts": nexus_core::now_iso(),
        "session_hash": "system",
        "kind": kind,
        "detail": detail,
    });
    if let Some(dir) = std::path::Path::new(&state.cfg.db_path).parent() {
        let path = dir.join("usage-events.jsonl");
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            use std::io::Write;
            let _ = writeln!(f, "{row}");
        }
    }
    let webhook = std::env::var("USAGE_WEBHOOK_URL").ok().filter(|u| !u.is_empty());
    if let Some(url) = webhook {
        let payload = row.clone();
        tokio::spawn(async move {
            let client = reqwest::Client::new();
            let _ = client
                .post(&url)
                .timeout(std::time::Duration::from_secs(3))
                .json(&payload)
                .send()
                .await;
        });
    }
}

/// Worker entry — public because the dispatcher in state.rs invokes it.
pub async fn run_task_public(state: Arc<AppState>, rec: Arc<TaskRec>) {
    run_task(state, rec).await;
}

/// A long task — minutes, not seconds — gets its own lane, so it never
/// holds a slot a scan is waiting for.
pub fn is_long(kind: &str) -> bool {
    kind == "agent_investigate"
}

async fn run_task(state: Arc<AppState>, rec: Arc<TaskRec>) {
    *rec.status.lock().unwrap() = "running".into();
    state.bus.emit("task_update", &rec.case_id);
    let case = state.store.get_case(&rec.case_id).ok().flatten();
    let case_slug = case.as_ref().map(|c| c.slug.clone()).unwrap_or_default();

    let cfg = state.connectors();
    let kind = rec.kind.as_str();
    let target = rec
        .target
        .as_deref()
        .and_then(|id| state.store.get_entity(id).ok().flatten());

    let outcome: Result<(String, crate::connectors::IngestCounts), String> = match kind {
        "hub_scan" => run_hub_scan(&state, &cfg, &rec, target.as_ref()).await,
        "investigate" => run_investigate(&state, &cfg, &rec, target.as_ref()).await,
        "agent_investigate" => crate::agent::run(&state, &cfg, &rec, target.as_ref()).await,
        "link_names" => run_link_names(&state, &cfg, &rec, target.as_ref()).await,
        "person_sweep" => run_person_sweep(&state, &cfg, &rec, target.as_ref()).await,
        "email_waterfall" => run_email_waterfall(&state, &cfg, &rec, target.as_ref()).await,
        "flowsint_enrich" => run_flowsint(&state, &cfg, &rec, target.as_ref()).await,
        "openplanter_research" => run_openplanter(&state, &cfg, &rec, target.as_ref(), &case_slug).await,
        "archon_ground" => run_archon(&state, &cfg, &rec, target.as_ref()).await,
        "web_pivots" => run_web_pivots(&state, &rec, target.as_ref()),
        other => Err(format!("unknown task kind: {other}")),
    };

    match outcome {
        Ok((summary, counts)) => {
            *rec.status.lock().unwrap() = "done".into();
            *rec.summary.lock().unwrap() = summary.clone();
            *rec.ingested.lock().unwrap() = counts;
            log_line(&rec, "info", &format!("done: {summary}"));
        }
        Err(e) => {
            *rec.status.lock().unwrap() = "error".into();
            *rec.summary.lock().unwrap() = e.clone();
            log_line(&rec, "error", &e);
        }
    }
    *rec.finished_at.lock().unwrap() = Some(nexus_core::now_iso());
    state.bus.emit("task_update", &rec.case_id);
    state.bus.emit("case_updated", &rec.case_id);
    crate::monitors::after_task(&state, rec.as_ref()).await;
}


// ───────────────────────────────── shared investigation steps ─────────────
// The ordered pathway every person investigation walks (CONTRACT §5):
//   anchors  — what the subject's own emails/phones already reveal
//   names    — handles discovered by searching the name
//   handles  — pattern candidates derived from the name
//   sweep    — each handle through the hub (ranked, soft-404s filtered)
//   enrich   — pull the name/avatar behind the best profiles, link them
//   correlate— score which handles are really the subject; write pivots

fn logf<'a>(rec: &'a Arc<TaskRec>) -> impl FnMut(&str) + 'a {
    move |m: &str| log_line(rec, "info", m)
}

fn source_for(origin: &str) -> &'static str {
    match origin {
        "provided" => "intake",
        "name_search" => "name_search",
        "linked" => "profile_link",
        _ => "person_sweep",
    }
}

/// Find-or-create an identifier entity of the person and link it to them. An
/// existing origin is never overwritten — an analyst-supplied one stays supplied.
pub(crate) fn ensure_identifier(
    state: &Arc<AppState>,
    case_id: &str,
    person: &nexus_core::Entity,
    etype: nexus_core::EType,
    label: &str,
    origin: &str,
    extra: Value,
) -> Result<nexus_core::Entity, String> {
    let store = &state.store;
    let kind = etype.as_str();
    let mut ent = match store.find_entity(case_id, kind, label).map_err(|e| e.to_string())? {
        Some(e) => e,
        None => {
            let mut data = json!({"origin": origin, "derived_from": person.label});
            if origin == "derived" && etype == nexus_core::EType::Username {
                data["method"] = json!("person_sweep"); // candidate marker the UI folds
            }
            if let (Some(o), Some(x)) = (data.as_object_mut(), extra.as_object()) {
                for (k, v) in x {
                    o.insert(k.clone(), v.clone());
                }
            }
            let out = store
                .add_entity(case_id, nexus_core::NewEntity::new(etype, label).with_confidence(0.5).with_data(data))
                .map_err(|e| e.to_string())?;
            let _ = store.render_doc(&out.entity.id);
            out.entity
        }
    };
    if ent.data.get("origin").is_none() {
        let mut data = ent.data.clone();
        if let Some(o) = data.as_object_mut() {
            o.insert("origin".into(), json!(origin));
            o.insert("derived_from".into(), json!(person.label));
            if let Some(x) = extra.as_object() {
                for (k, v) in x {
                    o.insert(k.clone(), v.clone());
                }
            }
        }
        ent = store.update_entity(&ent.id, nexus_core::EntityPatch {
            label: None, data: Some(data), pinned: None, confidence: None,
        }).map_err(|e| e.to_string())?;
    }
    let origin = crate::connectors::identity::origin_of(&ent).to_string();
    let linked = store
        .list_entity_relations(&person.id)
        .map(|rs| rs.iter().any(|r| r.src == person.id && r.dst == ent.id && r.rel == "uses"))
        .unwrap_or(false);
    if !linked {
        store
            .add_relation(
                nexus_core::NewRelation::new(case_id, &person.id, &ent.id, "uses")
                    .with_confidence(crate::connectors::identity::base_confidence(&origin))
                    .with_source(source_for(&origin))
                    .with_evidence(json!({"origin": origin, "of": person.label})),
            )
            .map_err(|e| e.to_string())?;
    }
    Ok(ent)
}

pub(crate) fn ensure_handle(
    state: &Arc<AppState>,
    case_id: &str,
    person: &nexus_core::Entity,
    handle: &str,
    origin: &str,
    extra: Value,
) -> Result<nexus_core::Entity, String> {
    ensure_identifier(state, case_id, person, nexus_core::EType::Username, handle, origin, extra)
}

/// Swept before? Only a hub scan counts: the stamp it leaves on the handle,
/// or (older records) a profile edge the hub itself drew. Evidence from other
/// sources — a name-search note, a pivot — says nothing about a sweep. A
/// numbered profile (Stack Exchange) is marked `no_sweep`: its slug is a
/// display name, not a username.
pub(crate) fn already_swept(store: &Store, handle: &nexus_core::Entity) -> bool {
    if handle.data.get("swept_at").is_some() || handle.data.get("no_sweep").is_some() {
        return true;
    }
    store
        .list_entity_relations(&handle.id)
        .map(|rs| {
            rs.iter().any(|r| {
                r.src == handle.id
                    && r.rel == crate::connectors::hub::REL_HAS_PROFILE
                    && r.source.as_deref().is_some_and(|s| s.starts_with("hub:"))
            })
        })
        .unwrap_or(false)
}

/// Who vouched for this handle? Nobody → it is a guess and gets the fast pass.
pub(crate) fn vouched(handle: &nexus_core::Entity) -> bool {
    matches!(crate::connectors::identity::origin_of(handle), "provided" | "linked")
        || handle.data.get("name_match").and_then(|m| m.as_bool()) == Some(true)
}

/// A name-search hit is a profile in its own right: one node per (handle,
/// platform) carrying the display name it publishes, hung off the handle.
fn name_hit_profile(
    state: &Arc<AppState>,
    case_id: &str,
    handle: &nexus_core::Entity,
    hit: &crate::connectors::namesearch::NameHit,
    url: &str,
    matched: bool,
) -> Result<(), String> {
    use crate::connectors::hub::REL_HAS_PROFILE;
    let store = &state.store;
    let conf = if matched { 0.8 } else { 0.5 };
    let label = format!("{} @ {}", hit.handle, hit.platform);
    // only what the search itself returned — this is not the full profile
    // read, and must not be stamped as one (that read comes in step 5 and is
    // where a website, employer or linked accounts would come from)
    let mut data = json!({
        "platform": hit.platform, "host": hit.platform, "url": url,
        "username": hit.handle, "source": "name_search",
    });
    if let Some(d) = hit.display_name.as_deref().filter(|d| crate::connectors::enrich::looks_like_person(d)) {
        data["display_name"] = json!(d);
    }
    if let Some(a) = &hit.avatar {
        data["avatar"] = json!(a);
    }
    let out = store
        .add_entity(
            case_id,
            nexus_core::NewEntity::new(nexus_core::EType::SocialProfile, &label).with_confidence(conf).with_data(data),
        )
        .map_err(|e| e.to_string())?;
    let _ = store.render_doc(&out.entity.id);
    let linked = store
        .list_entity_relations(&handle.id)
        .map_err(|e| e.to_string())?
        .iter()
        .any(|r| r.src == handle.id && r.dst == out.entity.id && r.rel == REL_HAS_PROFILE);
    if !linked {
        store
            .add_relation(
                nexus_core::NewRelation::new(case_id, &handle.id, &out.entity.id, REL_HAS_PROFILE)
                    .with_confidence(conf)
                    .with_source("name_search")
                    .with_evidence(json!({"title": format!("{} user “{}”", hit.platform, hit.handle), "url": url})),
            )
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Sweep handles through the hub, two at a time (the hub's own concurrency).
/// → (counts, swept, skipped-as-already-swept).
/// `until`: stop starting new sweeps once that moment has passed — the
/// handles not reached stay unswept (and are counted with the skipped ones).
pub(crate) async fn sweep_handles(
    state: &Arc<AppState>,
    cfg: &crate::config::ConnectorCfg,
    rec: &Arc<TaskRec>,
    handles: &[nexus_core::Entity],
    rescan: bool,
    until: Option<std::time::Instant>,
) -> (crate::connectors::IngestCounts, usize, usize) {
    let mut total = crate::connectors::IngestCounts::default();
    let pending: Vec<&nexus_core::Entity> = handles.iter().filter(|h| rescan || !already_swept(&state.store, h)).collect();
    let mut skipped = handles.len() - pending.len();
    let mut swept = 0usize;
    for (i, pair) in pending.chunks(2).enumerate() {
        // one sweep can take minutes when the line is slow; a seed that waits
        // for all of them keeps its model (and its analyst) waiting (29 min
        // for seven handles on a bad line, 2026-12-26)
        if until.is_some_and(|t| std::time::Instant::now() >= t) {
            let left = pending.len() - i * 2;
            skipped += left;
            log_line(rec, "warn", &format!("the sweep's time is spent — {left} handle(s) left unswept; the ones that matter can be swept from here"));
            break;
        }
        let futs = pair.iter().copied().map(|h| {
            // a handle nobody vouched for is a guess — fast pass (sherlock);
            // supplied, linked or name-confirmed handles go deep
            let fast = !vouched(h);
            crate::connectors::hub::scan_and_ingest(
                &state.http, cfg, &state.store, &rec.case_id, Some(h), "username", &h.label, false, fast, logf(rec),
            )
        });
        for (h, outcome) in pair.iter().zip(futures::future::join_all(futs).await) {
            match outcome {
                Ok((_summary, counts)) => {
                    // the hub connector already logged this job's result line
                    total.merge(&counts);
                    swept += 1;
                }
                Err(e) => log_line(rec, "warn", &format!("{}: sweep failed ({e})", h.label)),
            }
        }
    }
    (total, swept, skipped)
}

/// What a profile's shown name says about its handle's owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NameCheck {
    /// the profile publishes the owner's name
    Confirmed,
    /// the profile publishes someone else's name
    Conflict,
    /// no personal name shown, or the name belongs to someone already in the case
    Other,
}

/// A profile showed a personal name → link it to a person.
///
/// - the handle's owner has that name → confirm (`name_match`)
/// - someone in the case has that name → link the handle to them
/// - the handle has no owner → the name is *pulled*: a new person entity
/// - the handle has an owner with a different name → flag the conflict
fn link_name(
    state: &Arc<AppState>,
    rec: &Arc<TaskRec>,
    handle: &nexus_core::Entity,
    profile: &nexus_core::Entity,
    e: &crate::connectors::enrich::Enriched,
) -> Result<NameCheck, String> {
    use crate::connectors::enrich::{looks_like_person, same_person_name};
    let Some(display) = e.display_name.as_deref().filter(|d| looks_like_person(d)) else {
        return Ok(NameCheck::Other);
    };
    let store = &state.store;
    let g = nexus_core::load_graph(store, &rec.case_id).map_err(|x| x.to_string())?;
    let owners: Vec<nexus_core::Entity> = g
        .edges
        .iter()
        .filter(|r| r.dst == handle.id && r.rel == "uses")
        .filter_map(|r| g.node(&r.src))
        .filter(|n| n.etype.as_str() == "person")
        .cloned()
        .collect();

    // confirm against an owner
    if owners.iter().any(|p| same_person_name(&p.label, display)) {
        if handle.data.get("name_match").and_then(|m| m.as_bool()) != Some(true) {
            let mut data = handle.data.clone();
            if let Some(o) = data.as_object_mut() {
                o.insert("name_match".into(), json!(true));
                o.insert("name_shown_on".into(), json!(e.platform));
            }
            let _ = store.update_entity(&handle.id, nexus_core::EntityPatch {
                label: None, data: Some(data), pinned: None, confidence: None,
            });
            log_line(rec, "info", &format!("{}: {} profile shows “{display}” — the subject's name", handle.label, e.platform));
        }
        return Ok(NameCheck::Confirmed);
    }

    // someone already in the case
    let known = store
        .list_entities(&rec.case_id)
        .map_err(|x| x.to_string())?
        .into_iter()
        .find(|p| p.etype.as_str() == "person" && same_person_name(&p.label, display));
    if let Some(p) = known {
        let linked = store
            .list_entity_relations(&p.id)
            .map(|rs| rs.iter().any(|r| r.src == p.id && r.dst == handle.id))
            .unwrap_or(false);
        if !linked {
            store
                .add_relation(
                    nexus_core::NewRelation::new(&rec.case_id, &p.id, &handle.id, "uses")
                        .with_confidence(0.7)
                        .with_source("profile_enrichment")
                        .with_evidence(json!({"title": format!("{} profile shows “{display}”", e.platform), "url": e.url})),
                )
                .map_err(|x| x.to_string())?;
            log_line(rec, "info", &format!("{}: {} profile shows “{display}” — linked to the person in this case", handle.label, e.platform));
        }
        return Ok(NameCheck::Other);
    }

    // an owner with a different name → not this person's profile
    if let Some(owner) = owners.first() {
        // the profile was enriched a moment ago — reload it, or this patch
        // would wipe the name, avatar and bio that were just written
        let current = store
            .get_entity(&profile.id)
            .map_err(|x| x.to_string())?
            .unwrap_or_else(|| profile.clone());
        let mut data = current.data.clone();
        if let Some(o) = data.as_object_mut() {
            o.insert("name_conflict".into(), json!(display));
        }
        let _ = store.update_entity(&profile.id, nexus_core::EntityPatch {
            label: None, data: Some(data), pinned: None, confidence: Some(0.4),
        });
        log_line(rec, "info", &format!(
            "{}: {} profile shows “{display}”, not “{}” — not the subject's name", handle.label, e.platform, owner.label
        ));
        return Ok(NameCheck::Conflict);
    }

    // no owner: the name is pulled from the profile
    let out = store
        .add_entity(
            &rec.case_id,
            nexus_core::NewEntity::new(nexus_core::EType::Person, display)
                .with_confidence(0.7)
                .with_data(json!({"source": "profile_enrichment", "pulled_from": e.url, "avatar": e.avatar})),
        )
        .map_err(|x| x.to_string())?;
    let _ = store.render_doc(&out.entity.id);
    store
        .add_relation(
            nexus_core::NewRelation::new(&rec.case_id, &out.entity.id, &handle.id, "uses")
                .with_confidence(0.7)
                .with_source("profile_enrichment")
                .with_evidence(json!({"title": format!("{} profile shows “{display}”", e.platform), "url": e.url})),
        )
        .map_err(|x| x.to_string())?;
    let _ = store.add_timeline(
        nexus_core::NewEvent::new(&rec.case_id, "identity", format!("name pulled from {}: “{display}” → {}", e.platform, handle.label))
            .with_entity(out.entity.id.clone())
            .with_detail(json!({"handle": handle.label, "platform": e.platform, "url": e.url}))
            .with_source("profile_enrichment"),
    );
    log_line(rec, "info", &format!("name pulled from {} profile: “{display}” — new person linked to {}", e.platform, handle.label));
    Ok(NameCheck::Other)
}

/// Accounts a profile vouches for (Keybase proofs, GitHub → X) become handles
/// of the same person, already carrying their profile.
fn link_linked(
    state: &Arc<AppState>,
    rec: &Arc<TaskRec>,
    handle: &nexus_core::Entity,
    e: &crate::connectors::enrich::Enriched,
) -> Result<usize, String> {
    let store = &state.store;
    let g = nexus_core::load_graph(store, &rec.case_id).map_err(|x| x.to_string())?;
    let owners: Vec<nexus_core::Entity> = g
        .edges
        .iter()
        .filter(|r| r.dst == handle.id && r.rel == "uses")
        .filter_map(|r| g.node(&r.src))
        .filter(|n| n.etype.as_str() == "person")
        .cloned()
        .collect();
    let mut made = 0;
    for (platform, other) in &e.linked {
        let Some(url) = crate::connectors::namesearch::profile_url(platform, other) else { continue };
        for owner in &owners {
            let h = ensure_handle(state, &rec.case_id, owner, other, "linked", json!({"linked_via": e.url}))?;
            let label = format!("{other} @ {platform}");
            let out = store
                .add_entity(
                    &rec.case_id,
                    nexus_core::NewEntity::new(nexus_core::EType::SocialProfile, &label)
                        .with_confidence(0.85)
                        .with_data(json!({"platform": platform, "url": url, "username": other, "source": "linked", "linked_via": e.url})),
                )
                .map_err(|x| x.to_string())?;
            let linked = store
                .list_entity_relations(&h.id)
                .map(|rs| rs.iter().any(|r| r.src == h.id && r.dst == out.entity.id))
                .unwrap_or(false);
            if !linked {
                store
                    .add_relation(
                        nexus_core::NewRelation::new(&rec.case_id, &h.id, &out.entity.id, crate::connectors::hub::REL_HAS_PROFILE)
                            .with_confidence(0.85)
                            .with_source("profile_link")
                            .with_evidence(json!({"title": format!("{} links {}", e.platform, platform), "url": e.url})),
                    )
                    .map_err(|x| x.to_string())?;
            }
            made += 1;
        }
    }
    Ok(made)
}

/// Is this handle the subject's, as far as the case shows? Vouched by the
/// analyst, by a link or by a name-search match; already scored likely; or —
/// what the scorer counts +30 — its own profile publishes the name (which
/// enrichment may have read long after the search that found it).
pub(crate) fn is_subject(g: &nexus_core::Graph, person: &nexus_core::Entity, h: &nexus_core::Entity) -> bool {
    if vouched(h) || h.data.get("identity_verdict").and_then(Value::as_str) == Some("likely-match") {
        return true;
    }
    crate::connectors::identity::profiles_of(g, &h.id).iter().any(|p| {
        p.data.get("display_name").and_then(Value::as_str).is_some_and(|d| {
            crate::connectors::enrich::looks_like_person(d) && crate::connectors::enrich::same_person_name(d, &person.label)
        })
    })
}

/// `src —rel→ dst`, unless that edge exists already.
fn relate_once(
    store: &Store,
    case_id: &str,
    src: &str,
    dst: &str,
    rel: &str,
    conf: f64,
    source: &str,
    evidence: Value,
) -> bool {
    let exists = store
        .list_entity_relations(src)
        .map(|rs| rs.iter().any(|r| r.src == src && r.dst == dst && r.rel == rel))
        .unwrap_or(false);
    !exists
        && store
            .add_relation(
                nexus_core::NewRelation::new(case_id, src, dst, rel)
                    .with_confidence(conf)
                    .with_source(source)
                    .with_evidence(evidence),
            )
            .is_ok()
}

/// What a profile states beyond its name — an employer, a published e-mail —
/// becomes the person's. The website it points at is read by `website_pivot`.
/// → identifiers created.
fn link_profile_facts(
    state: &Arc<AppState>,
    rec: &Arc<TaskRec>,
    handle: &nexus_core::Entity,
    profile: &nexus_core::Entity,
    e: &crate::connectors::enrich::Enriched,
) -> usize {
    let store = &state.store;
    let Ok(g) = nexus_core::load_graph(store, &rec.case_id) else { return 0 };
    let owners: Vec<nexus_core::Entity> = g
        .edges
        .iter()
        .filter(|r| r.dst == handle.id && r.rel == "uses")
        .filter_map(|r| g.node(&r.src))
        .filter(|n| n.etype.as_str() == "person")
        .cloned()
        .collect();
    let mut made = 0;
    for owner in &owners {
        // the profile's picture is the person's, once the profile is: a photo
        // for the reverse-image search, and for the exposure read
        if let Some(photo) = e.avatar.as_deref().filter(|a| a.starts_with("https://")) {
            if !e.is_org {
                if let Ok(id) = ensure_identifier(
                    state,
                    &rec.case_id,
                    owner,
                    nexus_core::EType::Image,
                    photo,
                    "linked",
                    json!({"url": photo, "from_profile": e.url, "source": "profile"}),
                ) {
                    if relate_once(
                        store,
                        &rec.case_id,
                        &profile.id,
                        &id.id,
                        "mentions",
                        0.8,
                        "profile",
                        json!({"title": format!("{} profile shows this photo", e.platform), "url": e.url}),
                    ) {
                        made += 1;
                    }
                }
            }
        }
        if let Some(addr) = e.email.as_deref().map(str::trim).filter(|a| a.contains('@') && !a.contains(' ')) {
            let addr = addr.to_ascii_lowercase();
            if let Ok(id) = ensure_identifier(
                state, &rec.case_id, owner, nexus_core::EType::Email, &addr, "linked", json!({"linked_via": e.url}),
            ) {
                if relate_once(
                    store,
                    &rec.case_id,
                    &profile.id,
                    &id.id,
                    "mentions",
                    0.8,
                    "profile",
                    json!({"title": format!("{} profile publishes this e-mail", e.platform), "url": e.url}),
                ) {
                    made += 1;
                }
            }
        }
        if let Some(company) = e.company.as_deref().map(str::trim).filter(|c| (2..=80).contains(&c.chars().count())) {
            let org = match store.find_entity(&rec.case_id, "org", company) {
                Ok(Some(o)) => Some(o),
                _ => store
                    .add_entity(&rec.case_id, nexus_core::NewEntity::new(nexus_core::EType::Org, company).with_confidence(0.6))
                    .ok()
                    .map(|o| o.entity),
            };
            if let Some(o) = org {
                if relate_once(
                    store,
                    &rec.case_id,
                    &owner.id,
                    &o.id,
                    "works_at",
                    0.6,
                    "profile",
                    json!({"title": format!("{}: works at {company}", e.platform), "url": e.url}),
                ) {
                    made += 1;
                }
            }
        }
    }
    made
}

/// The websites the subject's vouched profiles claim — and what they give
/// away: e-mails, phones, the accounts the owner lists. The site is the
/// subject's because their own profile points at it; when the site itself
/// names somebody else, what it lists is taken as a guess, not a link.
/// → (accounts created, handles that have not been swept).
pub(crate) async fn website_pivot(
    state: &Arc<AppState>,
    rec: &Arc<TaskRec>,
    person: &nexus_core::Entity,
) -> (usize, Vec<nexus_core::Entity>) {
    use crate::connectors::hub::REL_HAS_PROFILE;
    let store = &state.store;
    let Ok(g) = nexus_core::load_graph(store, &rec.case_id) else { return (0, Vec::new()) };
    let mut targets: Vec<nexus_core::Entity> = g
        .edges
        .iter()
        .filter(|r| r.rel == REL_HAS_PROFILE)
        .filter_map(|r| {
            g.node(&r.src)
                .filter(|h| g.edges.iter().any(|e| e.src == person.id && e.dst == h.id && e.rel == "uses") && is_subject(&g, person, h))
                .and(g.node(&r.dst))
        })
        .filter(|p| p.data.get("website").is_some() && p.data.get("pivoted_at").is_none())
        .cloned()
        .collect();
    targets.sort_by(|a, b| a.id.cmp(&b.id));
    targets.dedup_by(|a, b| a.id == b.id);
    targets.truncate(4);

    let patch = |id: &str, data: Value| {
        let _ = store.update_entity(id, nexus_core::EntityPatch { label: None, data: Some(data), pinned: None, confidence: None });
    };
    let mut made = 0usize;
    let mut new_handles: Vec<nexus_core::Entity> = Vec::new();
    for profile in targets {
        let site = profile.data["website"].as_str().unwrap_or_default().to_string();
        let platform = profile.data.get("platform").and_then(|x| x.as_str()).unwrap_or("profile").to_string();
        let listed_by = profile.data["url"].as_str().unwrap_or_default().to_string();
        let (final_url, html) = match crate::connectors::website::fetch(&site).await {
            Ok(x) => x,
            Err(e) => {
                if let Some(mut d) = profile.data.as_object().cloned() {
                    d.insert("pivoted_at".into(), json!(nexus_core::now_iso()));
                    d.insert("pivot_note".into(), json!(format!("not read: {e}")));
                    patch(&profile.id, Value::Object(d));
                }
                log_line(rec, "info", &format!("  {site}: not read ({e})"));
                continue;
            }
        };
        let f = crate::connectors::website::parse(&final_url, &html);
        let tally = format!("{} e-mail(s) · {} phone(s) · {} account(s)", f.emails.len(), f.phones.len(), f.socials.len());
        if let Some(mut d) = profile.data.as_object().cloned() {
            d.insert("pivoted_at".into(), json!(nexus_core::now_iso()));
            d.insert("pivot_note".into(), json!(tally));
            patch(&profile.id, Value::Object(d));
        }

        // whose site is it? a name that is somebody else's makes everything it lists a guess
        let stranger = f
            .author
            .as_deref()
            .filter(|a| crate::connectors::enrich::looks_like_person(a))
            .is_some_and(|a| !crate::connectors::enrich::same_person_name(a, &person.label));
        // an organisation's site lists the organisation's accounts — a guess
        // about the person, not a link
        let org_site = profile.data.get("org").and_then(Value::as_bool).unwrap_or(false);
        let origin = if stranger || org_site { "derived" } else { "linked" };
        let names_subject = f.author.is_some() && !stranger;

        // the site itself
        let host = crate::connectors::hub::host_of(&final_url);
        let website = match store.find_entity(&rec.case_id, "website", &host) {
            Ok(Some(w)) => {
                let mut d = w.data.clone();
                if let Some(o) = d.as_object_mut() {
                    o.insert("url".into(), json!(final_url)); // the address that answers, not just the name
                    o.insert("author".into(), json!(f.author));
                    o.insert("names_subject".into(), json!(names_subject));
                    if org_site {
                        o.insert("org".into(), json!(true));
                    }
                }
                patch(&w.id, d);
                Some(w)
            }
            _ => store
                .add_entity(
                    &rec.case_id,
                    nexus_core::NewEntity::new(nexus_core::EType::Website, &host)
                        .with_confidence(0.8)
                        .with_data(json!({
                            "url": final_url, "host": host, "title": f.title, "description": f.description,
                            "source": platform, "listed_by": listed_by, "author": f.author, "names_subject": names_subject, "org": org_site,
                        })),
                )
                .ok()
                .map(|o| o.entity),
        };
        let Some(website) = website else { continue };
        relate_once(
            store, &rec.case_id, &profile.id, &website.id, "mentions", 0.8, "profile",
            json!({"title": format!("{platform} profile lists this website"), "url": listed_by}),
        );
        let _ = store.add_evidence(
            nexus_core::NewEvidence::new(&rec.case_id, &website.id, "tool_result")
                .with_title(f.title.clone().unwrap_or_else(|| host.clone()))
                .with_url(&final_url)
                .with_snippet(format!(
                    "author “{}” · {tally}{}",
                    f.author.as_deref().unwrap_or("—"),
                    if stranger { " · the site names somebody else: its links are unconfirmed" } else { "" }
                ))
                .with_raw(json!({"source": "website", "url": final_url, "title": f.title, "author": f.author, "description": f.description, "names_subject": names_subject}))
                .with_confidence(if stranger { 0.4 } else { 0.85 }),
        );

        let via = if origin == "linked" { 0.85 } else { 0.5 };
        for addr in f.emails.iter().take(6) {
            if let Ok(id) = ensure_identifier(state, &rec.case_id, person, nexus_core::EType::Email, addr, origin, json!({"linked_via": final_url})) {
                if relate_once(
                    store, &rec.case_id, &website.id, &id.id, "mentions", via, "website",
                    json!({"title": format!("{host} lists this e-mail"), "url": final_url}),
                ) {
                    made += 1;
                }
            }
        }
        for number in f.phones.iter().take(3) {
            if let Ok(id) = ensure_identifier(state, &rec.case_id, person, nexus_core::EType::Phone, number, origin, json!({"linked_via": final_url})) {
                if relate_once(
                    store, &rec.case_id, &website.id, &id.id, "mentions", via, "website",
                    json!({"title": format!("{host} lists this phone number"), "url": final_url}),
                ) {
                    made += 1;
                }
            }
        }
        for (p, h, claim) in f.socials.iter().take(12) {
            let Ok(handle) = ensure_handle(state, &rec.case_id, person, h, origin, json!({"linked_via": final_url, "rel_me": claim})) else { continue };
            let url = crate::connectors::namesearch::profile_url(p, h).unwrap_or_default();
            if url.is_empty() {
                continue;
            }
            let label = format!("{h} @ {p}");
            let node = store
                .add_entity(
                    &rec.case_id,
                    nexus_core::NewEntity::new(nexus_core::EType::SocialProfile, &label)
                        .with_confidence(0.8)
                        .with_data(json!({"platform": p, "host": p, "url": url, "username": h, "source": "website", "linked_via": final_url})),
                )
                .ok()
                .map(|o| o.entity);
            if let Some(node) = node {
                if relate_once(
                    store, &rec.case_id, &handle.id, &node.id, REL_HAS_PROFILE, 0.8, "website",
                    json!({"title": format!("{host} lists {h} on {p}{}", if *claim { " — rel=\"me\", the owner's own claim" } else { "" }), "url": final_url}),
                ) {
                    relate_once(store, &rec.case_id, &website.id, &node.id, "mentions", 0.8, "website", json!({"title": format!("{host} links this account"), "url": final_url}));
                    made += 1;
                }
            }
            if !already_swept(store, &handle) {
                new_handles.push(handle);
            }
        }
        log_line(rec, "info", &format!("  {host}: {tally}{}", if stranger { " — the site names somebody else: its links are unconfirmed" } else if org_site { " — an organisation's site: its accounts are unconfirmed" } else { "" }));
    }
    (made, new_handles)
}

/// Enrich the best profiles of each handle and link what they reveal.
pub(crate) async fn enrich_and_link(state: &Arc<AppState>, rec: &Arc<TaskRec>, handles: &[nexus_core::Entity]) -> usize {
    use crate::connectors::enrich;
    let store = &state.store;
    let mut enriched = 0usize;
    let mut limit_noted = false;
    // LinkedIn and Facebook have no profile API: the browser reader reads
    // them, when it is on — a few per call, each a visit
    let browser = crate::connectors::browser::BrowserCfg::from(&state.connectors());
    let mut browser_budget = 4usize;
    for h in handles {
        let Ok(g) = nexus_core::load_graph(store, &rec.case_id) else { continue };
        let mut profiles = crate::connectors::identity::profiles_of(&g, &h.id);
        // the profiles that can say the most go first: a site, an employer, linked
        // accounts — then by how sure the hub is of the hit
        let rank = |p: &nexus_core::Entity| {
            (
                enrich::priority(p.data.get("platform").or_else(|| p.data.get("host")).and_then(|x| x.as_str()).unwrap_or("")),
                p.confidence,
            )
        };
        profiles.sort_by(|a, b| rank(b).partial_cmp(&rank(a)).unwrap_or(std::cmp::Ordering::Equal));
        let mut budget = 5usize;
        for p in profiles {
            let platform = p.data.get("platform").or_else(|| p.data.get("host")).and_then(|x| x.as_str()).unwrap_or("");
            let by_browser = enrich::read_by_browser(platform) && browser.enabled;
            if budget == 0 || p.data.get("enriched").is_some() || !(enrich::supports(platform) || (by_browser && browser_budget > 0)) {
                continue;
            }
            budget -= 1;
            if by_browser {
                browser_budget -= 1;
            }
            let page_url = p.data.get("url").and_then(|x| x.as_str());
            match enrich::profile_with(&state.http, platform, &h.label, page_url, by_browser.then_some(&browser)).await {
                Ok(e) => {
                    if let Err(err) = enrich::attach(store, &p.id, &e) {
                        log_line(rec, "warn", &format!("enrich {}: {err}", h.label));
                        continue;
                    }
                    enriched += 1;
                    let shown = e.display_name.as_deref().unwrap_or("no display name");
                    // said in the record when the page was read by a browser, as a visitor
                    let by = if by_browser { " — read by a browser, as a visitor" } else { "" };
                    log_line(rec, "info", &format!("{} @ {}: {shown}{}{}", h.label, platform, if e.avatar.is_some() { " · avatar" } else { "" }, by));
                    if e.display_name.is_some() {
                        let _ = store.add_evidence(
                            nexus_core::NewEvidence::new(&rec.case_id, &p.id, "tool_result")
                                .with_title(format!("{platform}: profile name “{shown}”"))
                                .with_url(&e.url)
                                .with_snippet(e.bio.clone().unwrap_or_default())
                                .with_raw(json!({"platform": platform, "display_name": shown, "location": e.location, "avatar": e.avatar, "read_by": if by_browser { "browser" } else { "fetch" }}))
                                .with_confidence(0.9),
                        );
                    }
                    let check = link_name(state, rec, h, &p, &e);
                    // the accounts a profile links to belong to the subject only
                    // once the profile itself does — a stranger's page vouches
                    // for nothing (it used to spawn "linked" handles worth +45)
                    let vouched = match &check {
                        Ok(NameCheck::Conflict) => false,
                        Ok(NameCheck::Confirmed) => true,
                        _ => {
                            crate::connectors::identity::origin_of(h) == "provided"
                                || h.data.get("name_match").and_then(|m| m.as_bool()).unwrap_or(false)
                        }
                    };
                    if vouched {
                        let _ = link_linked(state, rec, h, &e);
                        let _ = link_profile_facts(state, rec, h, &p, &e);
                    }
                }
                Err(err) => {
                    // a platform's quota runs out once per task — say it once
                    if err.contains("rate limit reached") {
                        if limit_noted {
                            continue;
                        }
                        limit_noted = true;
                    }
                    log_line(rec, "info", &format!("enrich {platform}/{}: {err}", h.label));
                }
            }
        }
    }
    enriched
}

/// A photo of the subject's that nobody has searched yet — given at intake, or
/// on a profile identity has vouched for — is searched, so the exposure read
/// can speak to it. → what each search came to.
pub(crate) async fn search_new_photos(
    state: &Arc<AppState>,
    cfg: &crate::config::ConnectorCfg,
    rec: &Arc<TaskRec>,
    person_id: &str,
    at_most: usize,
) -> Vec<(String, Result<String, String>)> {
    let Ok(g) = nexus_core::load_graph(&state.store, &rec.case_id) else { return Vec::new() };
    let fresh: Vec<nexus_core::Entity> = g
        .edges
        .iter()
        .filter(|r| r.src == person_id && r.rel == "uses")
        .filter_map(|r| g.node(&r.dst))
        .filter(|n| n.etype.as_str() == "image" && n.data.get("scanned_at").is_none())
        .take(at_most)
        .cloned()
        .collect();
    let mut out = Vec::new();
    for img in fresh {
        let shown: String = img.label.chars().take(80).collect();
        let came_to = crate::connectors::hub::scan_and_ingest(
            &state.http, cfg, &state.store, &rec.case_id, Some(&img), "image", &img.label, false, false, logf(rec),
        )
        .await
        .map(|(s, _)| s);
        out.push((shown, came_to));
    }
    out
}

/// Score every handle of the person, write it back, flag collision profiles.
pub(crate) fn correlate(state: &Arc<AppState>, rec: &Arc<TaskRec>, person: &nexus_core::Entity) -> Option<crate::connectors::identity::Scored> {
    use crate::connectors::identity;
    let store = &state.store;
    let g = nexus_core::load_graph(store, &rec.case_id).ok()?;
    let handles = identity::handles_of(&g, &person.id);
    if handles.is_empty() {
        log_line(rec, "info", "correlate: no handles linked to this person yet");
        return None;
    }
    let scored = identity::score(&g, person, None, &[], &[], &handles);
    identity::apply(store, &person.id, &scored);
    // red-ring the profiles that lit up for most candidates too (UI: noisy)
    for s in &scored {
        let collision = s.signals.iter().any(|x| x.get("weight").and_then(|w| w.as_i64()) == Some(-25));
        if !collision {
            continue;
        }
        let hits = identity::profiles_of(&g, &s.entity_id);
        let hot: Vec<String> = hits
            .iter()
            .filter_map(|p| p.data.get("platform").and_then(|x| x.as_str()).map(String::from))
            .filter(|p| {
                let n = handles.iter().filter(|c| identity::profiles_of(&g, &c.id).iter().any(|x| x.data.get("platform").and_then(|z| z.as_str()) == Some(p.as_str()))).count();
                let derived = handles.iter().filter(|c| identity::origin_of(c) == "derived").count();
                derived >= 3 && n * 5 >= derived * 3
            })
            .collect();
        for p in hits.iter().filter(|p| p.data.get("platform").and_then(|x| x.as_str()).is_some_and(|x| hot.iter().any(|h| h == x))) {
            let mut data = p.data.clone();
            if let Some(o) = data.as_object_mut() {
                o.insert("noisy".into(), json!(true));
                o.insert("noise_note".into(), json!("same platform lights up for most candidate handles — likely different people"));
            }
            let _ = store.update_entity(&p.id, nexus_core::EntityPatch {
                label: None, data: Some(data), pinned: None, confidence: Some(0.4),
            });
        }
    }
    let top = scored.first().cloned();
    if let Some(t) = &top {
        let likely = scored.iter().filter(|s| s.score >= 70).count();
        log_line(
            rec, "info",
            &format!("identity: top candidate “{}” — {}/100 ({}) · {likely} likely", t.label, t.score, t.verdict),
        );
        // a guessed handle that identity now vouches for only got the fast pass
        for s in scored.iter().filter(|s| s.score >= 70).take(5) {
            let derived = handles.iter().any(|h| h.id == s.entity_id && identity::origin_of(h) == "derived");
            if derived {
                log_line(
                    rec, "info",
                    &format!("“{}” looks like the subject ({}), but was swept fast — ▶ hub scan on it for the full site list", s.label, s.score),
                );
            }
        }
    }
    let _ = store.add_timeline(
        nexus_core::NewEvent::new(&rec.case_id, "identity", format!("identity scoring for {}", person.label))
            .with_entity(person.id.clone())
            .with_detail(json!({
                "ranked": scored.iter().take(10).map(|s| json!({"handle": s.label, "score": s.score, "verdict": s.verdict})).collect::<Vec<_>>(),
            }))
            .with_source("identity"),
    );
    top
}

/// "Different points" — one pivot note per person: the name dorks, plus for
/// every plausible handle its profiles, exact-URL searches and avatar lookups.
pub(crate) fn write_pivots(state: &Arc<AppState>, rec: &Arc<TaskRec>, person: &nexus_core::Entity, scored: &[crate::connectors::identity::Scored]) -> usize {
    let store = &state.store;
    let Ok(g) = nexus_core::load_graph(store, &rec.case_id) else { return 0 };
    let google = |q: String| format!("https://www.google.com/search?q={}", crate::connectors::person::urlencode(&q));
    let mut pivots: Vec<(String, String)> = crate::connectors::person::name_dorks(&person.label);
    for s in scored.iter().take(6) {
        let Some(h) = g.node(&s.entity_id) else { continue };
        pivots.push((format!("handle “{}” — anywhere", h.label), google(format!("\"{}\"", h.label))));
        for p in crate::connectors::identity::profiles_of(&g, &h.id).into_iter().take(4) {
            let Some(url) = p.data.get("url").and_then(|u| u.as_str()) else { continue };
            pivots.push((format!("{} — exact profile URL", p.label), google(url.to_string())));
            if let Some(a) = p.data.get("avatar").and_then(|u| u.as_str()) {
                pivots.push((format!("{} — reverse-image the avatar", p.label), format!("https://lens.google.com/uploadbyurl?url={a}")));
            }
        }
    }
    pivots.truncate(40);
    let label = format!("Pivots — {}", person.label);
    let (note_id, created) = match store.find_entity(&rec.case_id, "note", &label).ok().flatten() {
        Some(e) => (e.id, false),
        None => match store.add_entity(
            &rec.case_id,
            nexus_core::NewEntity::new(nexus_core::EType::Note, &label)
                .with_confidence(1.0)
                .with_data(json!({"pivots": json!(pivots), "of": person.label, "etype": "person"})),
        ) {
            Ok(o) => (o.entity.id, true),
            Err(_) => return 0,
        },
    };
    if !created {
        if let Ok(Some(note)) = store.get_entity(&note_id) {
            let mut data = note.data.clone();
            if let Some(o) = data.as_object_mut() {
                o.insert("pivots".into(), json!(pivots));
            }
            let _ = store.update_entity(&note_id, nexus_core::EntityPatch {
                label: None, data: Some(data), pinned: None, confidence: None,
            });
        }
    }
    let linked = store
        .list_entity_relations(&person.id)
        .map(|rs| rs.iter().any(|r| r.src == person.id && r.dst == note_id))
        .unwrap_or(false);
    if !linked {
        let _ = store.add_relation(
            nexus_core::NewRelation::new(&rec.case_id, &person.id, &note_id, "related_to")
                .with_confidence(1.0)
                .with_source("pivots"),
        );
    }
    let n = pivots.len();
    log_line(rec, "info", &format!("pivots: {n} search launchers recorded on “{label}”"));
    n
}

// ─────────────────────────────────────────────────────── person sweep ─────

/// Lighter task: derive pattern handles from the name, sweep, correlate.
/// (The full pathway, with name discovery and anchors, is `investigate`.)
async fn run_person_sweep(
    state: &Arc<AppState>,
    cfg: &crate::config::ConnectorCfg,
    rec: &Arc<TaskRec>,
    target: Option<&nexus_core::Entity>,
) -> Result<(String, crate::connectors::IngestCounts), String> {
    let person = target.ok_or("person_sweep: target person entity required")?;
    if person.etype.as_str() != "person" {
        return Err(format!("person_sweep: target must be a person (got {})", person.etype));
    }
    let name = param_str(rec, "name").unwrap_or_else(|| person.label.clone());
    let candidates = crate::connectors::person::handle_candidates(&name);
    if candidates.is_empty() {
        return Err("person_sweep: need at least a first and last name to derive handle candidates".into());
    }
    log_line(rec, "info", &format!("person sweep for “{name}” — candidates: {}", candidates.join(", ")));
    let mut handles = Vec::new();
    for cand in &candidates {
        handles.push(ensure_handle(state, &rec.case_id, person, cand, "derived", json!({}))?);
    }
    let rescan = rec.params.get("rescan").and_then(|v| v.as_bool()).unwrap_or(false);
    let (total, swept, skipped) = sweep_handles(state, cfg, rec, &handles, rescan, None).await;
    if skipped > 0 {
        log_line(rec, "info", &format!("{skipped} candidate(s) already swept — pass rescan:true to run them again"));
    }
    let dorks = crate::connectors::person::name_dorks(&name).len();
    let _ = state.store.add_timeline(
        nexus_core::NewEvent::new(&rec.case_id, "sweep", format!("person sweep: {name}"))
            .with_entity(person.id.clone())
            .with_detail(json!({"candidates": candidates, "swept": swept}))
            .with_source("person_sweep"),
    );
    let scored = correlate(state, rec, person).map(|t| vec![t]).unwrap_or_default();
    write_pivots(state, rec, person, &scored);
    Ok((
        format!(
            "swept {swept}/{} candidates · {} profiles, {} filtered · +{dorks} name dorks",
            candidates.len(), total.entities, total.filtered
        ),
        total,
    ))
}

// ─────────────────────────────────────────────────────── investigate ─────

/// The full ordered pathway for one person (see the step list above).
async fn run_investigate(
    state: &Arc<AppState>,
    cfg: &crate::config::ConnectorCfg,
    rec: &Arc<TaskRec>,
    target: Option<&nexus_core::Entity>,
) -> Result<(String, crate::connectors::IngestCounts), String> {
    let person = target.ok_or("investigate: target person entity required")?;
    if person.etype.as_str() != "person" {
        return Err(format!("investigate: target must be a person (got {})", person.etype));
    }
    let name = param_str(rec, "name").unwrap_or_else(|| person.label.clone());
    let rescan = rec.params.get("rescan").and_then(|v| v.as_bool()).unwrap_or(false);
    let skip_names = rec.params.get("skip_names").and_then(|v| v.as_bool()).unwrap_or(false);
    let mut total = crate::connectors::IngestCounts::default();

    // 1/6 anchors — the subject's own identifiers
    log_line(rec, "info", "1/7 anchors — emails and phones already linked to the subject");
    let g = nexus_core::load_graph(&state.store, &rec.case_id).map_err(|e| e.to_string())?;
    let emails = crate::connectors::identity::emails_of(&g, &person.id);
    let phones: Vec<nexus_core::Entity> = g
        .edges
        .iter()
        .filter(|e| e.src == person.id)
        .filter_map(|e| g.node(&e.dst))
        .filter(|n| n.etype.as_str() == "phone")
        .cloned()
        .collect();
    for email in &emails {
        let anchor = email_anchor(state, cfg, rec, Some(person), email).await;
        log_line(rec, "info", &format!(
            "email {}: {} registrations · {} gravatar-linked account(s) · {} GitHub account(s) by commits{}",
            email.label,
            anchor.registrations.len(),
            anchor.gravatar_accounts.len(),
            anchor.github_accounts.len(),
            if anchor.stealer_devices > 0 { format!(" · ⚠ {} in stealer logs", anchor.stealer_devices) } else { String::new() }
        ));
        total.evidence += anchor.evidence;
    }
    for phone in &phones {
        match crate::connectors::hub::scan_and_ingest(
            &state.http, cfg, &state.store, &rec.case_id, Some(phone), "phone", &phone.label, false, false, logf(rec),
        )
        .await
        {
            Ok((s, c)) => {
                total.merge(&c);
                log_line(rec, "info", &format!("phone {}: {s}", phone.label));
            }
            Err(e) => log_line(rec, "warn", &format!("phone {}: {e}", phone.label)),
        }
    }
    if emails.is_empty() && phones.is_empty() {
        log_line(rec, "info", "no email or phone linked — add one in intake for the strongest identity anchors");
    }

    // 2/6 names — handles discovered by searching the name
    let mut discovered: Vec<nexus_core::Entity> = Vec::new();
    if !skip_names {
        log_line(rec, "info", "2/7 name discovery — who publishes this name (GitHub, Bluesky, Mastodon, Stack Overflow, Codeberg, web)");
        let (hits, notes) = crate::connectors::namesearch::search(&state.http, cfg, &name).await;
        for note in notes {
            log_line(rec, "info", &format!("  {note}"));
        }
        discovered = name_discovery(state, rec, person, &name, &hits);
        log_line(rec, "info", &format!("  {} handle(s) discovered by name", discovered.len()));
    } else {
        log_line(rec, "info", "2/7 name discovery — skipped");
    }

    // 3/6 handles — pattern candidates from the name
    let derived = crate::connectors::person::handle_candidates(&name);
    let mut derived_ents = Vec::new();
    for cand in &derived {
        derived_ents.push(ensure_handle(state, &rec.case_id, person, cand, "derived", json!({}))?);
    }
    log_line(rec, "info", &format!("3/7 handles — pattern candidates: {}", derived.join(", ")));

    // 4/6 sweep — every handle of the person not swept yet (2 at a time)
    log_line(rec, "info", "4/7 sweep — each handle through the hub (ranked hits, soft-404s filtered)");
    let g = nexus_core::load_graph(&state.store, &rec.case_id).map_err(|e| e.to_string())?;
    let handles = crate::connectors::identity::handles_of(&g, &person.id);
    let (counts, swept, skipped) = sweep_handles(state, cfg, rec, &handles, rescan, None).await;
    total.merge(&counts);
    if skipped > 0 {
        log_line(rec, "info", &format!("{skipped} handle(s) already swept — pass rescan:true to run them again"));
    }

    // 5/7 enrich — pull names/avatars, link them
    log_line(rec, "info", "5/7 enrich — pulling the names behind the best profiles");
    let enriched = enrich_and_link(state, rec, &handles).await;

    // 6/7 pivots — the websites the subject's profiles claim: what they give
    // away, and one more sweep for the accounts they list
    log_line(rec, "info", "6/7 pivots — the websites the subject's profiles claim (e-mails, phones, linked accounts)");
    let (pivoted, mut new_handles) = website_pivot(state, rec, person).await;
    new_handles.retain(|h| !already_swept(&state.store, h));
    new_handles.truncate(8);
    if !new_handles.is_empty() {
        log_line(rec, "info", &format!("  {} account(s) listed on the sites — sweeping", new_handles.len()));
        let (counts, _swept, _) = sweep_handles(state, cfg, rec, &new_handles, false, None).await;
        total.merge(&counts);
        enrich_and_link(state, rec, &new_handles).await;
    }

    // an e-mail the subject's own site publishes gets the same checks as one
    // given at intake — registrations, stealer logs, the GitHub commits behind it
    let g = nexus_core::load_graph(&state.store, &rec.case_id).map_err(|e| e.to_string())?;
    let fresh: Vec<nexus_core::Entity> = crate::connectors::identity::emails_of(&g, &person.id)
        .into_iter()
        .filter(|e| e.data.get("origin").and_then(|o| o.as_str()) == Some("linked") && e.data.get("scanned_at").is_none())
        .collect();
    for email in &fresh {
        let anchor = email_anchor(state, cfg, rec, Some(person), email).await;
        log_line(rec, "info", &format!("  e-mail {} (from the subject's site): {} registration(s) · {} stealer-log device(s)", email.label, anchor.registrations.len(), anchor.stealer_devices));
        total.evidence += anchor.evidence;
    }

    // 7/7 correlate + pivots
    log_line(rec, "info", "7/7 correlate — scoring which handles are really the subject");
    let g = nexus_core::load_graph(&state.store, &rec.case_id).map_err(|e| e.to_string())?;
    let handles = crate::connectors::identity::handles_of(&g, &person.id);
    let scored = crate::connectors::identity::score(&g, person, None, &[], &[], &handles);
    crate::connectors::identity::apply(&state.store, &person.id, &scored);
    let likely = scored.iter().filter(|s| s.score >= 70).count();
    let possible = scored.iter().filter(|s| (40..70).contains(&s.score)).count();
    if let Some(top) = scored.first() {
        log_line(rec, "info", &format!("  strongest: “{}” {}/100 ({})", top.label, top.score, top.verdict));
    }
    // … and the photos on file are searched, so the exposure read can speak to them
    let photos = search_new_photos(state, cfg, rec, &person.id, 2).await;
    if !photos.is_empty() {
        log_line(rec, "info", "  photo search — the photos on file that nobody has searched yet");
    }
    for (shown, came_to) in photos {
        match came_to {
            Ok(s) => log_line(rec, "info", &format!("  photo search {shown} → {s}")),
            Err(e) => log_line(rec, "warn", &format!("  photo search {shown}: {e}")),
        }
    }
    let _ = state.store.add_timeline(
        nexus_core::NewEvent::new(&rec.case_id, "identity", format!("investigated {}", person.label))
            .with_entity(person.id.clone())
            .with_detail(json!({
                "swept": swept, "discovered": discovered.len(), "enriched": enriched, "pivoted": pivoted,
                "likely": likely, "possible": possible,
                "ranked": scored.iter().take(10).map(|s| json!({"handle": s.label, "score": s.score, "verdict": s.verdict})).collect::<Vec<_>>(),
            }))
            .with_source("investigate"),
    );
    let pivots = write_pivots(state, rec, person, &scored);

    Ok((
        format!(
            "{}: swept {swept} handle(s) · {} discovered by name · {} profiles ({} filtered) · {enriched} enriched · {pivoted} from the subject's websites · {likely} likely / {possible} possible · {pivots} pivots",
            person.label, discovered.len(), total.entities, total.filtered
        ),
        total,
    ))
}

/// Handles discovered by searching the name: one handle entity per hit, hung
/// off the person, each with the profile the search itself returned. Nothing
/// here is a verdict on the handle — that is identity's to give, later.
pub(crate) fn name_discovery(
    state: &Arc<AppState>,
    rec: &Arc<TaskRec>,
    person: &nexus_core::Entity,
    name: &str,
    hits: &[crate::connectors::namesearch::NameHit],
) -> Vec<nexus_core::Entity> {
    let mut discovered: Vec<nexus_core::Entity> = Vec::new();
    for hit in hits {
        let matched = hit.display_name.as_deref().is_some_and(|d| {
            crate::connectors::enrich::looks_like_person(d) && crate::connectors::enrich::same_person_name(d, name)
        });
        let mut extra = json!({"name_match": matched, "found_display_name": hit.display_name, "found_platform": hit.platform});
        if !hit.swept() {
            extra["no_sweep"] = json!(format!("{} profiles are numbered — the slug is a display name", hit.platform));
        }
        match ensure_handle(state, &rec.case_id, person, &hit.handle, "name_search", extra) {
            Ok(h) => {
                // a numbered profile's address is its own; every other hit's is built from the handle
                let url = hit.url.clone().or_else(|| crate::connectors::namesearch::profile_url(&hit.platform, &hit.handle)).unwrap_or_default();
                let shown = hit.display_name.as_deref().unwrap_or("—");
                // the hit is itself a profile — draw it now, before any sweep
                if !url.is_empty() {
                    if let Err(e) = name_hit_profile(state, &rec.case_id, &h, hit, &url, matched) {
                        log_line(rec, "warn", &format!("  {}: profile node: {e}", hit.handle));
                    }
                }
                let _ = state.store.add_evidence(
                    nexus_core::NewEvidence::new(&rec.case_id, &h.id, "tool_result")
                        .with_title(format!("name search: {} user “{}” ({shown})", hit.platform, hit.handle))
                        .with_url(&url)
                        // what was known at search time — not a verdict on the handle
                        .with_snippet(match (&hit.display_name, matched) {
                            (Some(_), true) => String::from("display name matches the subject"),
                            (Some(_), false) => String::from("display name is not the subject's"),
                            (None, _) => String::from("no display name read at search time"),
                        })
                        .with_raw(json!({"source": hit.source, "platform": hit.platform, "display_name": hit.display_name}))
                        .with_confidence(if matched { 0.8 } else { 0.4 }),
                );
                if matched {
                    log_line(rec, "info", &format!("  “{}” on {} publishes the name “{shown}”", hit.handle, hit.platform));
                }
                discovered.push(h);
            }
            Err(e) => log_line(rec, "warn", &format!("  {}: {e}", hit.handle)),
        }
    }
    discovered
}

// ───────────────────────────────────────────────────── link names ─────

/// Handle-first pathway (the hub hands over a username): sweep the handle if
/// it is new, pull the names behind its best profiles, then run the full
/// investigation for every person it got linked to.
async fn run_link_names(
    state: &Arc<AppState>,
    cfg: &crate::config::ConnectorCfg,
    rec: &Arc<TaskRec>,
    target: Option<&nexus_core::Entity>,
) -> Result<(String, crate::connectors::IngestCounts), String> {
    let handle = target.ok_or("link_names: target username entity required")?;
    if !matches!(handle.etype.as_str(), "username" | "alias") {
        return Err(format!("link_names: target must be a username (got {})", handle.etype));
    }
    let only = [handle.clone()];
    let (mut total, swept, _) = sweep_handles(state, cfg, rec, &only, false, None).await;
    if swept > 0 {
        log_line(rec, "info", &format!("swept {} — pulling the names behind its profiles", handle.label));
    }
    let enriched = enrich_and_link(state, rec, &only).await;
    let g = nexus_core::load_graph(&state.store, &rec.case_id).map_err(|e| e.to_string())?;
    let owners: Vec<nexus_core::Entity> = g
        .edges
        .iter()
        .filter(|e| e.dst == handle.id && e.rel == "uses")
        .filter_map(|e| g.node(&e.src))
        .filter(|n| n.etype.as_str() == "person")
        .cloned()
        .collect();
    let mut notes = vec![format!("{} profile(s) enriched", enriched)];
    if owners.is_empty() {
        notes.push("no name could be pulled from this handle's profiles".to_string());
    }
    for owner in &owners {
        log_line(rec, "info", &format!("“{}” is linked to {} — investigating that person", handle.label, owner.label));
        match run_investigate(state, cfg, rec, Some(owner)).await {
            Ok((summary, counts)) => {
                total.merge(&counts);
                notes.push(summary);
            }
            Err(e) => log_line(rec, "warn", &format!("investigate {}: {e}", owner.label)),
        }
    }
    Ok((notes.join(" · "), total))
}

// ─────────────────────────────────────────────────── email waterfall ─────

/// Anchors one email: holehe registrations (via the hub), gravatar profile +
/// linked accounts (which become `linked` handles), the GitHub account whose
/// commits carry the address, infostealer logs, HIBP breaches.
/// → (registration platforms, gravatar-linked platforms, GitHub logins)
#[derive(Default)]
pub(crate) struct AnchorOut {
    pub(crate) registrations: Vec<String>,
    pub(crate) gravatar_accounts: Vec<String>,
    /// GitHub logins whose commits carry the address.
    pub(crate) github_accounts: Vec<String>,
    /// Infected machines in stealer logs that carried the address.
    pub(crate) stealer_devices: usize,
    pub(crate) evidence: usize,
}

pub(crate) async fn email_anchor(
    state: &Arc<AppState>,
    cfg: &crate::config::ConnectorCfg,
    rec: &Arc<TaskRec>,
    person: Option<&nexus_core::Entity>,
    email: &nexus_core::Entity,
) -> AnchorOut {
    use crate::connectors::hub::REL_HAS_PROFILE;
    let store = &state.store;
    let addr = email.label.clone();

    // 1. holehe registrations via the hub
    if !cfg.hub_url.is_empty() {
        match crate::connectors::hub::scan_and_ingest(
            &state.http, cfg, store, &rec.case_id, Some(email), "email", &addr, false, false, logf(rec),
        )
        .await
        {
            Ok((s, _c)) => log_line(rec, "info", &format!("email {addr}: {s}")),
            Err(e) => log_line(rec, "warn", &format!("email {addr}: {e}")),
        }
    }
    let registrations: Vec<String> = store
        .get_entity(&email.id)
        .ok()
        .flatten()
        .and_then(|e| e.data.get("registrations").and_then(|r| r.as_array()).cloned())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();

    // 2. gravatar: identity signals + accounts the owner publicly linked
    let mut gravatar_accounts: Vec<String> = Vec::new();
    match crate::connectors::gravatar::profile(&state.http, &addr).await {
        Ok(gv) if gv.get("found").and_then(|f| f.as_bool()).unwrap_or(false) => {
            let avatar = gv.get("avatar_url").and_then(|a| a.as_str()).unwrap_or("");
            let display = gv.get("display_name").and_then(|d| d.as_str()).unwrap_or("");
            let mut data = email.data.clone();
            if let Some(obj) = data.as_object_mut() {
                obj.insert("avatar_url".into(), json!(avatar));
                if !display.is_empty() {
                    obj.insert("display_name".into(), json!(display));
                }
                obj.insert("gravatar_profile".into(), json!(true));
            }
            let _ = store.update_entity(&email.id, nexus_core::EntityPatch {
                label: None, data: Some(data), pinned: None, confidence: None,
            });
            if let Some(accounts) = gv.get("accounts").and_then(|a| a.as_array()) {
                for acc in accounts {
                    let url = acc.get("url").and_then(|u| u.as_str()).unwrap_or("");
                    let username = acc.get("username").and_then(|u| u.as_str()).unwrap_or("");
                    if url.is_empty() || username.is_empty() {
                        continue;
                    }
                    let host = crate::connectors::hub::host_of(url);
                    gravatar_accounts.push(host.clone());
                    // profile entity + a `linked` handle for it, so the sweep covers it
                    let label = format!("{username} @ {host}");
                    let profile = store
                        .add_entity(
                            &rec.case_id,
                            nexus_core::NewEntity::new(nexus_core::EType::SocialProfile, &label)
                                .with_confidence(0.85)
                                .with_data(json!({"url": url, "platform": host, "username": username, "source": "gravatar"})),
                        )
                        .ok()
                        .map(|o| o.entity);
                    let linked_handle = person.and_then(|p| ensure_handle(state, &rec.case_id, p, username, "linked", json!({"linked_via": format!("gravatar:{addr}")})).ok());
                    if let (Some(profile), Some(h)) = (&profile, &linked_handle) {
                        let linked = store
                            .list_entity_relations(&h.id)
                            .map(|rs| rs.iter().any(|r| r.src == h.id && r.dst == profile.id))
                            .unwrap_or(false);
                        if !linked {
                            let _ = store.add_relation(
                                nexus_core::NewRelation::new(&rec.case_id, &h.id, &profile.id, REL_HAS_PROFILE)
                                    .with_confidence(0.85)
                                    .with_source("gravatar")
                                    .with_evidence(json!({"title": "gravatar linked account", "url": url})),
                            );
                        }
                    }
                }
                log_line(rec, "info", &format!("gravatar: profile found — {} linked account(s), display name “{display}”", accounts.len()));
            }
        }
        Ok(_) => log_line(rec, "info", "gravatar: no public profile"),
        Err(e) => log_line(rec, "info", &format!("gravatar: {e}")),
    }

    // 3. HIBP breaches (operator key)
    if crate::connectors::breaches::key_present(cfg) {
        match crate::connectors::breaches::email_breaches(&state.http, cfg, &addr).await {
            Ok(b) => {
                let count = b.get("count").and_then(|c| c.as_i64()).unwrap_or(0);
                let _ = store.add_evidence(
                    nexus_core::NewEvidence::new(&rec.case_id, &email.id, "tool_result")
                        .with_title(format!("HIBP: {count} breaches"))
                        .with_raw(b.clone())
                        .with_confidence(0.95),
                );
                log_line(rec, "info", &format!("breaches: {count} on record"));
            }
            Err(e) => log_line(rec, "warn", &format!("breaches: {e}")),
        }
    }
    // 4. the GitHub account behind the address — commits keep it
    let mut github_accounts: Vec<String> = Vec::new();
    match crate::connectors::enrich::commit_authors(&state.http, &addr).await {
        Ok(authors) if authors.is_empty() => {
            let _ = store.add_evidence(
                nexus_core::NewEvidence::new(&rec.case_id, &email.id, "tool_result")
                    .with_title("GitHub: no commits signed with this e-mail")
                    .with_url(format!("https://github.com/search?q=author-email%3A{addr}&type=commits"))
                    .with_raw(json!({"source": "github_commit_search", "address": addr, "found": false}))
                    .with_confidence(0.8),
            );
            log_line(rec, "info", "github: no commits signed with this e-mail")
        }
        Ok(authors) => {
            for (login, commit_name) in authors.iter().take(3) {
                github_accounts.push(login.clone());
                let typed = commit_name.as_deref().filter(|n| crate::connectors::enrich::looks_like_person(n)).map(String::from);
                let _ = store.add_evidence(
                    nexus_core::NewEvidence::new(&rec.case_id, &email.id, "tool_result")
                        .with_title(format!("GitHub: “{login}” commits with this e-mail"))
                        .with_url(format!("https://github.com/{login}/"))
                        .with_snippet(typed.as_deref().map(|n| format!("author name on the commits: “{n}”")).unwrap_or_default())
                        .with_raw(json!({"source": "github_commit_search", "login": login, "commit_author_name": commit_name, "address": addr, "found": true}))
                        .with_confidence(0.85),
                );
                let Some(p) = person else { continue };
                let extra = json!({"linked_via": format!("github-commits:{addr}"), "commit_name": typed});
                match ensure_handle(state, &rec.case_id, p, login, "linked", extra) {
                    Ok(h) => {
                        // the commit history is a profile in its own right: it publishes the name
                        let label = format!("{login} @ github.com");
                        if let Ok(out) = store.add_entity(
                            &rec.case_id,
                            nexus_core::NewEntity::new(nexus_core::EType::SocialProfile, &label)
                                .with_confidence(0.85)
                                .with_data(json!({"platform": "github.com", "host": "github.com", "url": format!("https://github.com/{login}/"), "username": login, "source": "github_commits", "display_name": typed, "linked_via": format!("github-commits:{addr}")})),
                        ) {
                            let linked = store
                                .list_entity_relations(&h.id)
                                .map(|rs| rs.iter().any(|r| r.src == h.id && r.dst == out.entity.id && r.rel == "has_profile"))
                                .unwrap_or(false);
                            if !linked {
                                let _ = store.add_relation(
                                    nexus_core::NewRelation::new(&rec.case_id, &h.id, &out.entity.id, "has_profile")
                                        .with_confidence(0.85)
                                        .with_source("github_commits")
                                        .with_evidence(json!({"title": "commits signed with the subject's e-mail", "url": format!("https://github.com/{login}/")})),
                                );
                            }
                        }
                    }
                    Err(e) => log_line(rec, "warn", &format!("github: {login}: {e}")),
                }
            }
            let names: Vec<String> = authors.iter().take(3).map(|(l, n)| match n { Some(n) => format!("{l} (“{n}”)"), None => l.clone() }).collect();
            log_line(rec, "info", &format!("github: the e-mail signs commits as {}", names.join(", ")));
        }
        Err(e) => log_line(rec, "info", &format!("github: {e}")),
    }

    // 5. infostealer logs — the one breach class that needs no paid key
    let mut stealer_devices = 0usize;
    let mut stealer_checked = false;
    match crate::connectors::hudsonrock::search_email(&state.http, &addr).await {
        Ok(v) => {
            stealer_checked = true;
            let hits = crate::connectors::hudsonrock::hits(&v);
            stealer_devices = hits.len();
            let _ = store.add_evidence(
                nexus_core::NewEvidence::new(&rec.case_id, &email.id, "tool_result")
                    .with_title(if hits.is_empty() { "Infostealer logs: none on record".to_string() } else { format!("Infostealer logs: {} infected device(s) carried this e-mail", hits.len()) })
                    .with_url(crate::connectors::hudsonrock::LOOKUP_URL)
                    .with_snippet(if hits.is_empty() {
                        "Hudson Rock: this address is not associated with an infected computer".to_string()
                    } else {
                        hits.iter().map(|h| format!("{} · {} · {} · {}", h.date, h.family, h.os, h.computer)).collect::<Vec<_>>().join(" | ")
                    })
                    .with_raw(json!({"source": "hudsonrock", "address": addr, "checked_at": nexus_core::now_iso(), "devices": hits}))
                    .with_confidence(0.8),
            );
            if hits.is_empty() {
                log_line(rec, "info", "stealer logs: none on record (Hudson Rock)");
            } else {
                log_line(rec, "warn", &format!("stealer logs: {} device(s) on record — {}", hits.len(), hits.iter().map(|h| h.family.as_str()).collect::<Vec<_>>().join(", ")));
            }
        }
        Err(e) => log_line(rec, "info", &format!("stealer logs: {e}")),
    }

    let evidence = registrations.len()
        + gravatar_accounts.len()
        + github_accounts.len()
        + usize::from(crate::connectors::breaches::key_present(cfg))
        + usize::from(stealer_checked);
    AnchorOut { registrations, gravatar_accounts, github_accounts, stealer_devices, evidence }
}

async fn run_email_waterfall(
    state: &Arc<AppState>,
    cfg: &crate::config::ConnectorCfg,
    rec: &Arc<TaskRec>,
    target: Option<&nexus_core::Entity>,
) -> Result<(String, crate::connectors::IngestCounts), String> {
    let email = target.ok_or("email_waterfall: target email entity required")?;
    if email.etype.as_str() != "email" {
        return Err(format!("email_waterfall: target must be an email (got {})", email.etype));
    }
    log_line(rec, "info", &format!("email waterfall for {} — 4 systems", email.label));
    let mut total = crate::connectors::IngestCounts::default();

    // 1–3. registrations, gravatar, breaches
    log_line(rec, "info", "1/4 holehe + 2/4 gravatar + 3/4 breaches");
    let g = nexus_core::load_graph(&state.store, &rec.case_id).map_err(|e| e.to_string())?;
    let person = g
        .edges
        .iter()
        .find(|e| e.dst == email.id || e.src == email.id)
        .and_then(|e| g.node(if e.dst == email.id { &e.src } else { &e.dst }))
        .filter(|n| n.etype.as_str() == "person")
        .cloned();
    let anchor = email_anchor(state, cfg, rec, person.as_ref(), email).await;
    let (registrations, gravatar_accounts) = (anchor.registrations, anchor.gravatar_accounts);
    total.evidence += anchor.evidence;
    log_line(rec, "info", &format!("1/4 holehe: {} registrations", registrations.len()));

    // 4. flowsint social pivots (email_to_gravatar / email_to_domains …)
    if cfg.flowsint_url.is_some() {
        log_line(rec, "info", "4/4 flowsint: email enrichers");
        let case_name = state
            .store
            .get_case(&rec.case_id)
            .ok()
            .flatten()
            .map(|c| c.name)
            .unwrap_or_default();
        for enr in ["email_to_gravatar", "email_to_domains", "email_to_intelligence"] {
            match crate::connectors::flowsint::run_enricher(
                &state.http, cfg, &state.store, &rec.case_id, &case_name,
                Some(email), "email", &email.label, enr, logf(rec),
            )
            .await
            {
                Ok((s, c)) => {
                    total.merge(&c);
                    log_line(rec, "info", &format!("4/4 flowsint {enr}: {s}"));
                }
                Err(e) => log_line(rec, "warn", &format!("4/4 flowsint {enr}: {e}")),
            }
        }
    } else {
        log_line(rec, "info", "4/4 flowsint: not configured — skipped");
    }

    // persona: rescore the person's handles against these signals
    if let Some(p) = person.as_ref() {
        let _ = score_candidates_for_email(state, rec, p, &registrations, &gravatar_accounts);
    }
    let hibp = if crate::connectors::breaches::key_present(cfg) { "checked" } else { "skipped (no key)" };
    Ok((
        format!(
            "waterfall done: {} registrations, gravatar {} linked, breaches {hibp}",
            registrations.len(),
            gravatar_accounts.len()
        ),
        total,
    ))
}

/// Rescore a person's handles with explicit anchor signals.
fn score_candidates_for_email(
    state: &Arc<AppState>,
    rec: &Arc<TaskRec>,
    person: &nexus_core::Entity,
    registrations: &[String],
    gravatar_accounts: &[String],
) -> Result<(), String> {
    let g = nexus_core::load_graph(&state.store, &rec.case_id).map_err(|e| e.to_string())?;
    let candidates = crate::connectors::identity::handles_of(&g, &person.id);
    if candidates.is_empty() {
        return Ok(());
    }
    let scored = crate::connectors::identity::score(&g, person, None, registrations, gravatar_accounts, &candidates);
    crate::connectors::identity::apply(&state.store, &person.id, &scored);
    if let Some(t) = scored.first() {
        log_line(rec, "info", &format!("identity scoring: top candidate “{}” — {}/100 ({})", t.label, t.score, t.verdict));
    }
    Ok(())
}

fn param_str(rec: &TaskRec, key: &str) -> Option<String> {
    rec.params.get(key).and_then(|v| v.as_str()).map(String::from)
}

async fn run_hub_scan(
    state: &Arc<AppState>,
    cfg: &crate::config::ConnectorCfg,
    rec: &Arc<TaskRec>,
    target: Option<&nexus_core::Entity>,
) -> Result<(String, crate::connectors::IngestCounts), String> {
    let (kind, value) = match (param_str(rec, "scan"), param_str(rec, "value")) {
        (Some(scan), Some(v)) => (scan, v),
        (Some(scan), None) => {
            let t = target.ok_or("hub_scan: value or target entity required")?;
            (scan, t.label.clone())
        }
        (None, Some(v)) => ("username".to_string(), v),
        (None, None) => {
            let t = target.ok_or("hub_scan: value or target entity required")?;
            (crate::connectors::hub::scan_kind_for_etype(t.etype.as_str()).to_string(), t.label.clone())
        }
    };
    let logf = |m: &str| log_line(rec, "info", m);
    let jev_gate = rec.params.get("jev_gate").and_then(|v| v.as_bool()).unwrap_or(false);
    crate::connectors::hub::scan_and_ingest(
        &state.http, cfg, &state.store, &rec.case_id, target, &kind, &value, jev_gate, false, logf,
    ).await
}

async fn run_flowsint(
    state: &Arc<AppState>,
    cfg: &crate::config::ConnectorCfg,
    rec: &Arc<TaskRec>,
    target: Option<&nexus_core::Entity>,
) -> Result<(String, crate::connectors::IngestCounts), String> {
    if cfg.flowsint_url.is_none() {
        return Ok(("flowsint unavailable (FLOWSINT_URL unset)".into(), Default::default()));
    }
    let t = target.ok_or("flowsint_enrich: target entity required")?;
    let enrichers: Vec<String> = rec
        .params
        .get("enrichers")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_else(|| crate::connectors::flowsint::default_enrichers(t.etype.as_str()));
    if enrichers.is_empty() {
        return Err(format!("flowsint_enrich: no enrichers for etype {}", t.etype));
    }
    let case_name = state
        .store
        .get_case(&rec.case_id)
        .ok()
        .flatten()
        .map(|c| c.name)
        .unwrap_or_else(|| rec.case_id.clone());
    let mut total = crate::connectors::IngestCounts::default();
    let mut summaries = Vec::new();
    for enr in &enrichers {
        log_line(rec, "info", &format!("running enricher {enr}"));
        let logf = |m: &str| log_line(rec, "info", m);
        match crate::connectors::flowsint::run_enricher(
            &state.http, cfg, &state.store, &rec.case_id, &case_name, target, t.etype.as_str(),
            &t.label, enr, logf,
        )
        .await
        {
            Ok((s, c)) => {
                total.merge(&c);
                summaries.push(s);
            }
            Err(e) => summaries.push(format!("{enr}: {e}")),
        }
    }
    Ok((summaries.join("; "), total))
}

async fn run_openplanter(
    state: &Arc<AppState>,
    cfg: &crate::config::ConnectorCfg,
    rec: &Arc<TaskRec>,
    target: Option<&nexus_core::Entity>,
    case_slug: &str,
) -> Result<(String, crate::connectors::IngestCounts), String> {
    let question = param_str(rec, "question")
        .or_else(|| target.map(|t| format!("Investigate {} ({}): gather background, connections and sourcing.", t.label, t.etype)))
        .ok_or("openplanter_research: question or target required")?;
    let use_ollama = std::env::var("OPENPLANTER_PROVIDER")
        .map(|v| v == "ollama")
        .unwrap_or(false);
    let logf = |m: &str| log_line(rec, "info", m);
    crate::connectors::openplanter::research(
        cfg, &state.store, &rec.case_id, case_slug, &rec.id, target, &question, use_ollama, logf,
    )
    .await
}

async fn run_archon(
    state: &Arc<AppState>,
    cfg: &crate::config::ConnectorCfg,
    rec: &Arc<TaskRec>,
    target: Option<&nexus_core::Entity>,
) -> Result<(String, crate::connectors::IngestCounts), String> {
    let question = param_str(rec, "question")
        .or_else(|| target.map(|t| format!("What is known about {} ({}) in canon?", t.label, t.etype)))
        .ok_or("archon_ground: question or target required")?;
    let sandbox = param_str(rec, "sandbox");
    let top_k = rec.params.get("top_k").and_then(|v| v.as_u64()).unwrap_or(6) as u32;

    let ans = crate::connectors::archon::ask(&state.http, cfg, &question, sandbox.as_deref(), top_k).await;
    let mut counts = crate::connectors::IngestCounts::default();
    if !ans.ok {
        return Ok((format!("archon: {}", ans.detail), counts));
    }
    // attach as evidence (to target entity or a case note entity)
    let subject = match target {
        Some(t) => t.id.clone(),
        None => {
            let o = state
                .store
                .add_entity(
                    &rec.case_id,
                    NewEntity::new(nexus_core::EType::Note, format!("Archon: {}", question.chars().take(50).collect::<String>()))
                        .with_confidence(0.9)
                        .with_data(json!({"source": "archon"})),
                )
                .map_err(|e| e.to_string())?;
            if !o.deduplicated {
                counts.entities += 1;
            }
            o.entity.id
        }
    };
    if state
        .store
        .add_evidence(
            nexus_core::NewEvidence::new(&rec.case_id, &subject, "archon_answer")
                .with_title(format!("archon: {}", question.chars().take(70).collect::<String>()))
                .with_snippet(ans.answer.chars().take(800).collect::<String>())
                .with_raw(json!({"citations": ans.citations, "backend": ans.backend, "found": ans.found}))
                .with_confidence(0.75),
        )
        .is_ok()
    {
        counts.evidence += 1;
    }
    let _ = state.store.add_timeline(
        nexus_core::NewEvent::new(&rec.case_id, "grounding", format!("archon grounding: {}", question.chars().take(60).collect::<String>()))
            .with_entity(subject)
            .with_source("archon"),
    );
    Ok((
        format!("archon answered ({} citations, backend {})", ans.citations.len(), ans.backend.as_deref().unwrap_or("?")),
        counts,
    ))
}

fn run_web_pivots(
    state: &Arc<AppState>,
    rec: &Arc<TaskRec>,
    target: Option<&nexus_core::Entity>,
) -> Result<(String, crate::connectors::IngestCounts), String> {
    let (etype, label, data) = match target {
        Some(t) => (t.etype.as_str().to_string(), t.label.clone(), t.data.clone()),
        None => (
            param_str(rec, "etype").unwrap_or_else(|| "topic".into()),
            param_str(rec, "value").ok_or("web_pivots: value or target required")?,
            json!({}),
        ),
    };
    let pivots = crate::connectors::websearch::pivots_json(&etype, &label, &data);
    let o = state
        .store
        .add_entity(
            &rec.case_id,
            NewEntity::new(nexus_core::EType::Note, format!("Search pivots — {label}"))
                .with_confidence(1.0)
                .with_data(json!({"pivots": pivots, "of": label, "etype": etype})),
        )
        .map_err(|e| e.to_string())?;
    let mut counts = crate::connectors::IngestCounts::default();
    if !o.deduplicated {
        counts.entities += 1;
    }
    let n = pivots.as_array().map(|a| a.len()).unwrap_or(0);
    Ok((format!("{n} search pivots recorded"), counts))
}

/// Re-export for routes: run a triage with the engine chain + decision log.
pub async fn triage_case(state: &Arc<AppState>, case_id: &str) -> Result<(String, Vec<crate::connectors::jev::TriageItem>), String> {
    let cfg = state.connectors();
    let g = nexus_core::load_graph(&state.store, case_id).map_err(|e| e.to_string())?;
    let entities: Vec<nexus_core::Entity> = g
        .nodes
        .iter()
        .filter(|e| !e.pinned)
        .cloned()
        .collect();
    let outcome = crate::connectors::laya::triage(&state.http, &cfg, &g, &entities).await;
    let _ = Store::list_cases(&state.store); // keep store warm (cheap)
    // per-entity rows = laya training data (state kept for dataset export)
    for r in outcome.ranked.iter().take(25) {
        let entity = g
            .nodes
            .iter()
            .find(|n| n.id == r.entity_id)
            .map(|n| (n.etype.as_str().to_string(), n.label.clone(), n.confidence));
        crate::connectors::laya::log_decision(
            cfg.laya_log.as_deref(),
            &json!({
                "case_id": case_id,
                "engine": outcome.engine,
                "entity_id": r.entity_id,
                "state": entity.as_ref().map(|(t, l, _)| format!("{t} {l}")).unwrap_or_default(),
                "etype": entity.as_ref().map(|(t, _, _)| t.clone()),
                "label": entity.as_ref().map(|(_, l, _)| l.clone()),
                "confidence": entity.as_ref().map(|(_, _, c)| c),
                "score": r.score,
                "verdict": r.verdict,
            }),
        );
    }
    Ok((outcome.engine.to_string(), outcome.ranked))
}
