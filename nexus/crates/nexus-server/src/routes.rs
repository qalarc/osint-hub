//! All HTTP routes (CONTRACT §4).

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::sse::Sse;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, get_service};
use axum::middleware::{self, Next};
use axum::extract::Request;
use axum::http::header::AUTHORIZATION;
use tower_http::cors::CorsLayer;
use axum::{Json, Router};
use nexus_core::{
    AddOutcome, EntityPatch, EType, Graph, NewEntity, NewEvent, NewEvidence, NewRelation,
};
use serde_json::{json, Value};
use futures::StreamExt;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

// ─────────────────────────────────────────────────────────────── helpers ──

fn jstr(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(|v| v.as_str()).map(String::from)
}

fn jf64(body: &Value, key: &str) -> Option<f64> {
    body.get(key).and_then(|v| v.as_f64())
}

fn jobj(body: &Value, key: &str) -> Option<Value> {
    body.get(key).cloned().filter(|v| v.is_object())
}

fn require_case(state: &AppState, id: &str) -> ApiResult<nexus_core::Case> {
    state
        .store
        .get_case(id)
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::NotFound(format!("case {id}")))
}

fn require_entity(state: &AppState, id: &str) -> ApiResult<nexus_core::Entity> {
    state
        .store
        .get_entity(id)
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::NotFound(format!("entity {id}")))
}

fn md_response(markdown: String) -> Response {
    (
        [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
        markdown,
    )
        .into_response()
}

// ──────────────────────────────────────────────────────────────── health ──

async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    let cfg = state.connectors();
    // probe all connectors concurrently — sequential probes make /api/health
    // take 10-20s when several connectors are down
    let (hub, flowsint, openplanter, archon, laya, jev) = tokio::join!(
        crate::connectors::hub::health(&state.http, &cfg),
        crate::connectors::flowsint::health(&state.http, &cfg),
        crate::connectors::openplanter::health(&state.http, &cfg),
        crate::connectors::archon::health(&state.http, &cfg),
        crate::connectors::laya::health(&state.http, &cfg),
        crate::connectors::jev::health(&state.http, &cfg),
    );
    // the model is not probed: a key is what decides whether it can be used
    let llm = if crate::connectors::glm::key_present(&cfg) { "up" } else { "unset" };
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "connectors": {
            "hub": hub, "flowsint": flowsint, "openplanter": openplanter,
            "archon": archon, "laya": laya, "jev": jev, "llm": llm,
            "browser": crate::connectors::browser::BrowserCfg::from(&cfg).state(),
        }
    }))
}

async fn events(State(state): State<Arc<AppState>>) -> Sse<impl futures::Stream<Item = Result<axum::response::sse::Event, std::convert::Infallible>>> {
    let rx = state.bus.subscribe();
    crate::bus::sse_stream(rx)
}

// ────────────────────────────────────────────────────────────────── cases ──

async fn list_cases(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let cases = state.store.list_cases()?;
    Ok(Json(json!({"cases": cases})))
}

async fn create_case(
    State(state): State<Arc<AppState>>,
    req_headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let name = jstr(&body, "name").filter(|n| !n.trim().is_empty());
    let Some(name) = name else {
        return Err(ApiError::Invalid("name is required".into()));
    };
    let notes = jstr(&body, "notes").unwrap_or_default();
    let tags: Vec<String> = body
        .get("tags")
        .and_then(|t| t.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let case = state.store.create_case(&name, &notes, &tags)?;
    state.bus.emit("case_updated", &case.id);
    let (fwd, ua) = client_info(&req_headers);
    let sess = session_hash(&state, fwd.as_deref(), ua.as_deref());
    track(&state, &sess, "case_create", &case.name);
    Ok((StatusCode::CREATED, Json(json!({"case": case}))).into_response())
}

async fn get_case(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let case = require_case(&state, &id)?;
    let entities = state.store.list_entities(&id)?.len();
    let relations = state.store.list_relations(&id)?.len();
    let evidence = state.store.list_case_evidence(&id)?.len();
    let tasks = state.tasks.list(Some(&id), 100).len();
    Ok(Json(json!({
        "case": case,
        "stats": {"entities": entities, "relations": relations, "evidence": evidence, "tasks": tasks},
    })))
}

async fn patch_case(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    require_case(&state, &id)?;
    state.store.update_case(&id, jstr(&body, "status").as_deref(), jstr(&body, "notes").as_deref())?;
    let case = require_case(&state, &id)?;
    state.bus.emit("case_updated", &id);
    Ok(Json(json!({"case": case})))
}

async fn delete_case(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_case(&state, &id)?;
    state.store.delete_case(&id)?;
    state.bus.emit("case_updated", &id);
    Ok(Json(json!({"ok": true})))
}

async fn case_graph(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_case(&state, &id)?;
    let g: Graph = nexus_core::load_graph(&state.store, &id)?;
    let degree = nexus_core::degree_centrality(&g);
    let pagerank = nexus_core::pagerank(&g, 0.85, 100);
    let communities = nexus_core::communities(&g);
    let components: Vec<Vec<String>> = nexus_core::components(&g);
    Ok(Json(json!({
        "nodes": g.nodes,
        "edges": g.edges,
        "analysis": {
            "degree": degree,
            "pagerank": pagerank,
            "communities": communities,
            "components": components,
        },
    })))
}

async fn case_path(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    require_case(&state, &id)?;
    let (Some(a), Some(b)) = (q.get("a"), q.get("b")) else {
        return Err(ApiError::Invalid("query params a and b required".into()));
    };
    let g = nexus_core::load_graph(&state.store, &id)?;
    let path = nexus_core::shortest_path(&g, a, b);
    Ok(Json(json!({"path": path})))
}

async fn case_pivots(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    require_case(&state, &id)?;
    let g = nexus_core::load_graph(&state.store, &id)?;
    let cfg = state.connectors();
    let mut connectors: Vec<&str> = vec!["hub"];
    if cfg.flowsint_url.is_some() {
        connectors.push("flowsint");
    }
    if crate::connectors::openplanter::resolve_bin(&cfg).is_some() {
        connectors.push("openplanter");
    }
    if crate::connectors::archon::health(&state.http, &cfg).await == "up" {
        connectors.push("archon");
    }
    let pivots = match q.get("entity") {
        Some(e) => nexus_core::suggest_pivots(&g, e, &connectors),
        None => {
            // case-wide: best suggestion per entity, merged + resorted
            let mut all: Vec<nexus_core::PivotSuggestion> = Vec::new();
            for n in &g.nodes {
                all.extend(nexus_core::suggest_pivots(&g, &n.id, &connectors));
            }
            all.sort_by(|a, b| b.priority.partial_cmp(&a.priority).unwrap_or(std::cmp::Ordering::Equal));
            all.truncate(8);
            all
        }
    };
    Ok(Json(json!({"pivots": pivots})))
}

// ─────────────────────────────────────────────────────────────── entities ──

async fn add_entity(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    req_headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    require_case(&state, &id)?;
    let etype_s = jstr(&body, "etype").ok_or_else(|| ApiError::Invalid("etype required".into()))?;
    let etype = EType::from_str(&etype_s)
        .ok_or_else(|| ApiError::Invalid(format!("unknown etype {etype_s}")))?;
    let label = jstr(&body, "label").filter(|l| !l.trim().is_empty());
    let Some(label) = label else {
        return Err(ApiError::Invalid("label required".into()));
    };
    let mut new = NewEntity::new(etype, &label);
    if let Some(d) = jobj(&body, "data") {
        new = new.with_data(d);
    }
    if let Some(c) = jf64(&body, "confidence") {
        new = new.with_confidence(c);
    }
    let AddOutcome { entity, deduplicated } = state.store.add_entity(&id, new)?;
    if !deduplicated {
        let _ = state.store.render_doc(&entity.id);
    }
    state.bus.emit("entity_added", &id);
    if !deduplicated {
        let (fwd, ua) = client_info(&req_headers);
        let sess = session_hash(&state, fwd.as_deref(), ua.as_deref());
        track(&state, &sess, "entity_add", &format!("{} {}", etype_s, label));
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({"entity": entity, "deduplicated": deduplicated})),
    )
        .into_response())
}

fn entity_full(state: &AppState, id: &str) -> ApiResult<Value> {
    let entity = require_entity(state, id)?;
    let relations = state.store.list_entity_relations(id)?;
    let evidence = state.store.list_evidence(id)?;
    let doc = state.store.get_doc(id)?;
    Ok(json!({
        "entity": entity,
        "relations": relations,
        "evidence": evidence,
        "doc": doc,
    }))
}

async fn get_entity(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(entity_full(&state, &id)?))
}

async fn patch_entity(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    require_entity(&state, &id)?;
    let patch = EntityPatch {
        label: jstr(&body, "label"),
        data: jobj(&body, "data"),
        pinned: body.get("pinned").and_then(|p| p.as_bool()),
        confidence: jf64(&body, "confidence"),
    };
    let entity = state.store.update_entity(&id, patch)?;
    state
        .bus
        .emit("case_updated", &state.store.get_entity(&id)?.map(|e| e.case_id).unwrap_or_default());
    Ok(Json(json!({"entity": entity})))
}

/// The analyst says an identifier on file is the subject's own. A website may
/// have listed the address, or a name search guessed the handle: until somebody
/// vouches for it the exposure read leaves it alone, and the e-mail and phone
/// tools refuse it. This is that word — the same one intake takes.
async fn confirm_entity(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let mut entity = require_entity(&state, &id)?;
    if !matches!(entity.etype.as_str(), "username" | "alias" | "email" | "phone" | "image" | "domain") {
        return Err(ApiError::Invalid(format!("a {} is not an identifier — nothing to confirm", entity.etype)));
    }
    let g = nexus_core::load_graph(&state.store, &entity.case_id)?;
    let persons: Vec<nexus_core::Entity> =
        g.nodes.iter().filter(|n| n.etype.as_str() == "person").cloned().collect();
    let person = match jstr(&body, "person_id") {
        Some(pid) => persons
            .iter()
            .find(|p| p.id == pid)
            .cloned()
            .ok_or_else(|| ApiError::NotFound(format!("person {pid} in this case")))?,
        None => {
            // whose is it: the one person joined to it; else the case's only one
            let joined: Vec<&nexus_core::Entity> = persons
                .iter()
                .filter(|p| crate::connectors::identity::joined_by_use(&g, &p.id, &entity.id))
                .collect();
            match joined.as_slice() {
                [only] => (*only).clone(),
                [] if persons.len() == 1 => persons[0].clone(),
                _ => {
                    return Err(ApiError::Invalid(format!(
                        "which person? pass person_id — {} on file, none clearly the owner of this {}",
                        persons.len(),
                        entity.etype
                    )));
                }
            }
        }
    };
    let was = entity.data.get("origin").and_then(Value::as_str).map(str::to_string);
    // "provided" and "linked" already read as the subject's: nothing to take back
    let already = matches!(was.as_deref(), Some("provided") | Some("linked"));
    if !already {
        let mut data = entity.data.clone();
        data["origin"] = json!("provided");
        entity = state.store.update_entity(
            &entity.id,
            EntityPatch { label: None, data: Some(data), pinned: None, confidence: None },
        )?;
    }
    link_once(&state.store, &entity.case_id, &person.id, &entity.id, "uses", 0.9, "intake")
        .map_err(ApiError::Internal)?;
    let _ = state.store.add_timeline(
        NewEvent::new(
            &entity.case_id,
            "confirm",
            format!("confirmed: {} is the subject's ({})", entity.label, person.label),
        )
        .with_entity(&entity.id)
        .with_detail(json!({"person": person.id, "was": was}))
        .with_source("analyst"),
    );
    state.bus.emit("case_updated", &entity.case_id);
    Ok(Json(json!({
        "entity": entity,
        "person": {"id": person.id, "label": person.label},
        "already": already,
    })))
}

async fn delete_entity(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let entity = require_entity(&state, &id)?;
    state.store.delete_entity(&id)?;
    state.bus.emit("case_updated", &entity.case_id);
    Ok(Json(json!({"ok": true})))
}

async fn merge_entity(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let other = jstr(&body, "other").ok_or_else(|| ApiError::Invalid("other required".into()))?;
    let entity = require_entity(&state, &id)?;
    require_entity(&state, &other)?;
    let merged = state.store.merge_entities(&id, &other)?;
    state.bus.emit("case_updated", &entity.case_id);
    Ok(Json(json!({"entity": merged})))
}

async fn merge_preview(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    req_headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let other = jstr(&body, "other").ok_or_else(|| ApiError::Invalid("other required".into()))?;
    let a = require_entity(&state, &id)?;
    let b = require_entity(&state, &other)?;
    let similarity = nexus_core::similarity(&a.label, &b.label);
    let (fwd, ua) = client_info(&req_headers);
    let sess = session_hash(&state, fwd.as_deref(), ua.as_deref());
    track(&state, &sess, "merge_preview", format!("{} {} vs {}", a.etype, a.label, b.label).as_str());
    let cfg = state.connectors();
    let (verdict, confidence, engine) = if (0.82..=0.97).contains(&similarity) && crate::connectors::jev::key_present(&cfg) {
        let state_str = format!(
            "Record A: type={} label={:?} data={}. Record B: type={} label={:?} data={}.",
            a.etype, a.label, a.data, b.etype, b.label, b.data
        );
        match crate::connectors::jev::noul(
            &state.http,
            &cfg,
            &state_str,
            "These two records refer to the same real-world entity.",
        )
        .await
        {
            Ok((yes, conf)) => {
                let v = if yes && conf >= 0.8 {
                    "same"
                } else if yes || conf >= 0.5 {
                    "related"
                } else {
                    "distinct"
                };
                (v, conf, "jev")
            }
            Err(e) => {
                tracing::debug!("jev merge gate unavailable: {e}");
                (heuristic_verdict(similarity), similarity, "heuristic")
            }
        }
    } else {
        (heuristic_verdict(similarity), similarity, "heuristic")
    };
    Ok(Json(json!({
        "similarity": similarity,
        "verdict": verdict,
        "confidence": confidence,
        "engine": engine,
    })))
}

fn heuristic_verdict(similarity: f64) -> &'static str {
    if similarity >= 0.97 {
        "same"
    } else if similarity >= 0.82 {
        "related"
    } else {
        "distinct"
    }
}

async fn entity_evidence(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_entity(&state, &id)?;
    Ok(Json(json!({"evidence": state.store.list_evidence(&id)?})))
}

async fn get_doc(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_entity(&state, &id)?;
    Ok(Json(json!({"doc": state.store.get_doc(&id)?})))
}

async fn set_doc(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    require_entity(&state, &id)?;
    let md = jstr(&body, "markdown").ok_or_else(|| ApiError::Invalid("markdown required".into()))?;
    state.store.set_doc(&id, &md)?;
    Ok(Json(json!({"doc": md})))
}

async fn render_doc(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_entity(&state, &id)?;
    let doc = state.store.render_doc(&id)?;
    Ok(Json(json!({"doc": doc})))
}

// ────────────────────────────────────────────────────────────── relations ──

async fn add_relation(
    State(state): State<Arc<AppState>>,
    req_headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let case_id = jstr(&body, "case_id").ok_or_else(|| ApiError::Invalid("case_id required".into()))?;
    require_case(&state, &case_id)?;
    let src = jstr(&body, "src").ok_or_else(|| ApiError::Invalid("src required".into()))?;
    let dst = jstr(&body, "dst").ok_or_else(|| ApiError::Invalid("dst required".into()))?;
    let rel = jstr(&body, "rel").ok_or_else(|| ApiError::Invalid("rel required".into()))?;
    let mut new = NewRelation::new(&case_id, &src, &dst, &rel);
    if let Some(w) = jf64(&body, "weight") {
        new = new.with_weight(w);
    }
    new = new.with_confidence(jf64(&body, "confidence").unwrap_or(0.9));
    if let Some(s) = jstr(&body, "source") {
        new = new.with_source(s);
    }
    if let Some(ev) = body.get("evidence").filter(|v| v.is_object()) {
        new = new.with_evidence(ev.clone());
    }
    let relation = state.store.add_relation(new)?;
    state.bus.emit("case_updated", &case_id);
    let (fwd, ua) = client_info(&req_headers);
    let sess = session_hash(&state, fwd.as_deref(), ua.as_deref());
    track(&state, &sess, "relation_add", &rel);
    Ok((StatusCode::CREATED, Json(json!({"relation": relation}))).into_response())
}

async fn delete_relation(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.store.delete_relation(&id)?;
    Ok(Json(json!({"ok": true})))
}

// ─────────────────────────────────────────────────────────────── evidence ──

async fn add_evidence(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let case_id = jstr(&body, "case_id").ok_or_else(|| ApiError::Invalid("case_id required".into()))?;
    require_case(&state, &case_id)?;
    let subject = jstr(&body, "subject").ok_or_else(|| ApiError::Invalid("subject required".into()))?;
    let kind = jstr(&body, "kind").unwrap_or_else(|| "manual".into());
    let mut new = NewEvidence::new(&case_id, &subject, &kind);
    if let Some(t) = jstr(&body, "title") {
        new = new.with_title(t);
    }
    if let Some(u) = jstr(&body, "url") {
        new = new.with_url(u);
    }
    if let Some(s) = jstr(&body, "snippet") {
        new = new.with_snippet(s);
    }
    if let Some(r) = jobj(&body, "raw") {
        new = new.with_raw(r);
    }
    if let Some(c) = jf64(&body, "confidence") {
        new = new.with_confidence(c);
    }
    let evidence = state.store.add_evidence(new)?;
    state.bus.emit("case_updated", &case_id);
    Ok((StatusCode::CREATED, Json(json!({"evidence": evidence}))).into_response())
}

// ─────────────────────────────────────────────────────────────── timeline ──

async fn get_timeline(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_case(&state, &id)?;
    Ok(Json(json!({"events": state.store.list_timeline(&id)?})))
}

async fn add_timeline(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    require_case(&state, &id)?;
    let kind = jstr(&body, "kind").unwrap_or_else(|| "note".into());
    let title = jstr(&body, "title").ok_or_else(|| ApiError::Invalid("title required".into()))?;
    let mut new = NewEvent::new(&id, &kind, &title);
    if let Some(ts) = jstr(&body, "ts") {
        new = new.with_ts(ts);
    }
    if let Some(e) = jstr(&body, "entity_id") {
        new = new.with_entity(e);
    }
    if let Some(d) = jobj(&body, "detail") {
        new = new.with_detail(d);
    }
    if let Some(s) = jstr(&body, "source") {
        new = new.with_source(s);
    }
    let event = state.store.add_timeline(new)?;
    state.bus.emit("case_updated", &id);
    Ok((StatusCode::CREATED, Json(json!({"event": event}))).into_response())
}

// ────────────────────────────────────────────────────────────────── tasks ──

async fn create_task(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    req_headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    require_case(&state, &id)?;
    let kind = jstr(&body, "kind").ok_or_else(|| ApiError::Invalid("kind required".into()))?;
    let valid = [
        "hub_scan",
        "investigate",
        "agent_investigate",
        "link_names",
        "person_sweep",
        "email_waterfall",
        "flowsint_enrich",
        "openplanter_research",
        "archon_ground",
        "web_pivots",
    ];
    if !valid.contains(&kind.as_str()) {
        return Err(ApiError::Invalid(format!(
            "kind must be one of {valid:?}"
        )));
    }
    let rec = state.tasks.spawn_task(
        &id,
        &kind,
        jstr(&body, "target"),
        body.get("params").cloned().unwrap_or(json!({})),
    );
    state.bus.emit("task_update", &id);
    let (fwd, ua) = client_info(&req_headers);
    let sess = session_hash(&state, fwd.as_deref(), ua.as_deref());
    let detail_label = rec
        .target
        .as_deref()
        .and_then(|tid| state.store.get_entity(tid).ok().flatten())
        .map(|e| e.label)
        .unwrap_or_default();
    track(
        &state,
        &sess,
        "task_run",
        &if detail_label.is_empty() {
            kind.to_string()
        } else {
            format!("{kind} on {detail_label}")
        },
    );
    Ok((StatusCode::ACCEPTED, Json(json!({"task": rec.snapshot()}))).into_response())
}

async fn list_tasks(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let tasks = state
        .tasks
        .list(q.get("case_id").map(|s| s.as_str()), 100)
        .iter()
        .map(|t| t.snapshot())
        .collect::<Vec<_>>();
    Json(json!({"tasks": tasks}))
}

async fn get_task(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let rec = state
        .tasks
        .get(&id)
        .ok_or_else(|| ApiError::NotFound(format!("task {id}")))?;
    Ok(Json(json!({"task": rec.to_json()})))
}

async fn task_stream(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Sse<impl futures::Stream<Item = Result<axum::response::sse::Event, std::convert::Infallible>>>> {
    let rec = state
        .tasks
        .get(&id)
        .ok_or_else(|| ApiError::NotFound(format!("task {id}")))?;
    // replay existing logs, then follow live
    let replay: Vec<String> = rec
        .logs
        .lock()
        .unwrap()
        .iter()
        .map(|l| {
            json!({"task_id": rec.id, "level": l.level, "msg": l.msg, "ts": l.ts}).to_string()
        })
        .collect();
    let rx = rec.log_tx.subscribe();
    let live = {
        use tokio_stream::StreamExt as TsExt;
        TsExt::filter_map(
            tokio_stream::wrappers::BroadcastStream::new(rx),
            |m| m.ok(),
        )
    };
    let stream = futures::stream::iter(replay)
        .chain(live)
        .map(|s| Ok(axum::response::sse::Event::default().data(s)));
    Ok(Sse::new(stream).keep_alive(
        axum::response::sse::KeepAlive::new()
            .interval(std::time::Duration::from_secs(10))
            .text("ping"),
    ))
}

// ────────────────────────────────────────────────────────────────── triage ──

async fn triage_endpoint(
    State(state): State<Arc<AppState>>,
    req_headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let case_id = jstr(&body, "case_id").ok_or_else(|| ApiError::Invalid("case_id required".into()))?;
    require_case(&state, &case_id)?;
    let (engine, ranked) = crate::tasks::triage_case(&state, &case_id)
        .await
        .map_err(ApiError::Internal)?;
    let (fwd, ua) = client_info(&req_headers);
    let sess = session_hash(&state, fwd.as_deref(), ua.as_deref());
    track(&state, &sess, "triage", &engine);
    Ok(Json(json!({
        "engine": engine,
        "ranked": ranked.iter().map(|r| json!({
            "entity_id": r.entity_id, "score": r.score,
            "verdict": r.verdict, "reason": r.reason,
        })).collect::<Vec<_>>(),
    })))
}

// ────────────────────────────────────────────────────────────────── archon ──

async fn archon_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let cfg = state.connectors();
    let up = crate::connectors::archon::health(&state.http, &cfg).await == "up";
    let sandboxes = if up {
        crate::connectors::archon::list_sandboxes(&state.http, &cfg)
            .await
            .unwrap_or_default()
    } else {
        vec![]
    };
    Json(json!({"up": up, "sandboxes": sandboxes}))
}

async fn archon_ask(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let cfg = state.connectors();
    let question = jstr(&body, "question").unwrap_or_default();
    let sandbox = jstr(&body, "sandbox");
    let top_k = body.get("top_k").and_then(|v| v.as_u64()).unwrap_or(6) as u32;
    if question.trim().is_empty() {
        return Json(json!({"ok": false, "detail": "question required"}));
    }
    let ans = crate::connectors::archon::ask(&state.http, &cfg, &question, sandbox.as_deref(), top_k).await;

    // attach evidence when case context is given
    let mut evidence_id = None;
    if let Some(case_id) = jstr(&body, "case_id") {
        if ans.ok && require_case(&state, &case_id).is_ok() {
            let subject = match jstr(&body, "entity_id").and_then(|id| state.store.get_entity(&id).ok().flatten()) {
                Some(e) => e.id,
                None => {
                    match state.store.add_entity(
                        &case_id,
                        NewEntity::new(EType::Note, format!("Archon: {}", question.chars().take(50).collect::<String>()))
                            .with_confidence(0.9)
                            .with_data(json!({"source": "archon"})),
                    ) {
                        Ok(o) => o.entity.id,
                        Err(_) => String::new(),
                    }
                }
            };
            if let Ok(ev) = state.store.add_evidence(
                NewEvidence::new(&case_id, &subject, "archon_answer")
                    .with_title(format!("archon: {}", question.chars().take(70).collect::<String>()))
                    .with_snippet(ans.answer.chars().take(800).collect::<String>())
                    .with_raw(json!({"citations": ans.citations, "backend": ans.backend, "found": ans.found}))
                    .with_confidence(0.75),
            ) {
                evidence_id = Some(ev.id);
                let _ = state.store.add_timeline(
                    NewEvent::new(&case_id, "grounding", format!("archon: {}", question.chars().take(60).collect::<String>()))
                        .with_entity(subject)
                        .with_source("archon"),
                );
                state.bus.emit("case_updated", &case_id);
            }
        }
    }
    Json(json!({
        "ok": ans.ok,
        "answer": ans.answer,
        "citations": ans.citations,
        "backend": ans.backend,
        "found": ans.found,
        "detail": ans.detail,
        "evidence_id": evidence_id,
    }))
}

async fn archon_push_case(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let Some(case_id) = jstr(&body, "case_id") else {
        return Json(json!({"ok": false, "detail": "case_id required"}));
    };
    let case = match require_case(&state, &case_id) {
        Ok(c) => c,
        Err(e) => return Json(json!({"ok": false, "detail": e.to_string()})),
    };
    let cfg = state.connectors();
    let name = jstr(&body, "sandbox").unwrap_or_else(|| format!("nexus-{}", case.slug));
    match crate::connectors::archon::ensure_sandbox(&state.http, &cfg, &name).await {
        Ok(sandbox) => {
            let g = nexus_core::load_graph(&state.store, &case_id).unwrap_or(Graph {
                nodes: vec![],
                edges: vec![],
            });
            let dossier = nexus_core::dossier(&g, &case, &state.store);
            Json(json!({
                "ok": true,
                "sandbox": sandbox,
                "detail": format!(
                    "sandbox “{name}” ready — dossier.md ({} chars) ready for archon library import",
                    dossier.len()
                ),
            }))
        }
        Err(detail) => Json(json!({"ok": false, "detail": detail})),
    }
}

// ─────────────────────────────────────────────────────── reports / export ──

async fn dossier_md(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let case = require_case(&state, &id)?;
    let g = nexus_core::load_graph(&state.store, &id)?;
    Ok(md_response(nexus_core::dossier(&g, &case, &state.store)))
}

async fn brief_md(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let case = require_case(&state, &id)?;
    let g = nexus_core::load_graph(&state.store, &id)?;
    Ok(md_response(nexus_core::brief(&g, &case, &state.store)))
}

async fn export_case(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let case = require_case(&state, &id)?;
    let nodes = state.store.list_entities(&id)?;
    let edges = state.store.list_relations(&id)?;
    let evidence = state.store.list_case_evidence(&id)?;
    let timeline = state.store.list_timeline(&id)?;
    let docs: BTreeMap<String, String> = state
        .store
        .list_docs_for_case(&id)?
        .into_iter()
        .collect();
    Ok(Json(json!({
        "nexus_export": {"version": 1, "exported_at": nexus_core::now_iso()},
        "case": case,
        "nodes": nodes,
        "edges": edges,
        "evidence": evidence,
        "timeline": timeline,
        "docs": docs,
    })))
}

async fn import_case(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let export = body.get("case").is_some().then_some(&body).ok_or_else(|| {
        ApiError::Invalid("expected a nexus export.json payload with a case field".into())
    })?;
    let case_body = export.get("case").cloned().unwrap_or(json!({}));
    let name = case_body
        .get("name")
        .and_then(|n| n.as_str())
        .map(|s| format!("{s} (imported)"))
        .unwrap_or_else(|| "Imported case".to_string());
    let notes = case_body.get("notes").and_then(|n| n.as_str()).unwrap_or("");
    let tags: Vec<String> = case_body
        .get("tags")
        .and_then(|t| t.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let case = state.store.create_case(&name, notes, &tags)?;

    let mut id_map: HashMap<String, String> = HashMap::new();
    if let Some(nodes) = body.get("nodes").and_then(|n| n.as_array()) {
        for n in nodes {
            let Some(label) = n.get("label").and_then(|l| l.as_str()) else { continue };
            let old_id = n.get("id").and_then(|i| i.as_str()).unwrap_or("");
            let etype = n
                .get("etype")
                .and_then(|e| e.as_str())
                .and_then(EType::from_str)
                .unwrap_or(EType::Note);
            let new_entity = NewEntity::new(etype, label)
                .with_data(n.get("data").cloned().unwrap_or(json!({})))
                .with_confidence(n.get("confidence").and_then(|c| c.as_f64()).unwrap_or(1.0));
            if let Ok(out) = state.store.add_entity(&case.id, new_entity) {
                if !old_id.is_empty() {
                    id_map.insert(old_id.to_string(), out.entity.id.clone());
                }
            }
        }
    }
    if let Some(edges) = body.get("edges").and_then(|e| e.as_array()) {
        for e in edges {
            let (Some(src), Some(dst), Some(rel)) = (
                e.get("src").and_then(|s| s.as_str()).and_then(|s| id_map.get(s)),
                e.get("dst").and_then(|s| s.as_str()).and_then(|s| id_map.get(s)),
                e.get("rel").and_then(|r| r.as_str()),
            ) else {
                continue;
            };
            let _ = state.store.add_relation(
                NewRelation::new(&case.id, src, dst, rel)
                    .with_confidence(e.get("confidence").and_then(|c| c.as_f64()).unwrap_or(0.8))
                    .with_source(e.get("source").and_then(|s| s.as_str()).unwrap_or("import")),
            );
        }
    }
    if let Some(evidence) = body.get("evidence").and_then(|e| e.as_array()) {
        for v in evidence {
            let Some(subject) = v.get("subject").and_then(|s| s.as_str()).and_then(|s| id_map.get(s)) else { continue };
            let _ = state.store.add_evidence(
                NewEvidence::new(&case.id, subject, v.get("kind").and_then(|k| k.as_str()).unwrap_or("manual"))
                    .with_title(v.get("title").and_then(|t| t.as_str()).unwrap_or("imported"))
                    .with_url(v.get("url").and_then(|u| u.as_str()).unwrap_or(""))
                    .with_snippet(v.get("snippet").and_then(|s| s.as_str()).unwrap_or("")),
            );
        }
    }
    state.bus.emit("case_updated", &case.id);
    Ok((
        StatusCode::CREATED,
        Json(json!({"case": case, "mapped": id_map.len()})),
    )
        .into_response())
}

// ────────────────────────────────────────────── intake + hub import ──

fn list_of(body: &Value, key: &str) -> Vec<String> {
    body.get(key)
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// Link `dst` from `src` with `rel` unless that exact edge exists.
fn link_once(
    store: &nexus_core::Store,
    case_id: &str,
    src: &str,
    dst: &str,
    rel: &str,
    confidence: f64,
    source: &str,
) -> Result<(), String> {
    let exists = store
        .list_entity_relations(src)
        .map_err(|e| e.to_string())?
        .iter()
        .any(|r| r.src == src && r.dst == dst && r.rel == rel);
    if !exists {
        store
            .add_relation(
                NewRelation::new(case_id, src, dst, rel)
                    .with_confidence(confidence)
                    .with_source(source),
            )
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// One form, everything known about a subject → person + identifiers, linked.
///
/// {name?, aliases?, usernames?, emails?, phones?, domains?, images?,
///  location?, notes?, hub_job? | hub_snapshot?, run?}
///
/// With a name the person is the hub of the graph and every identifier links
/// to it (`uses`, 0.9 — the analyst vouched for it). Without one the handles
/// stand alone and `link_names` pulls the name behind them. Hub results the
/// caller already holds are ingested on their identifiers before anything runs.
/// A profile's address given among the `usernames`
/// (`https://au.linkedin.com/in/…`) is the handle and its profile: both are
/// filed, and the profile is read — by the browser reader where only a
/// browser is let in.
async fn apply_intake(state: &Arc<AppState>, case_id: &str, body: &Value) -> Result<Value, String> {
    let store = &state.store;
    let name = jstr(body, "name").filter(|n| !n.trim().is_empty()).map(|n| n.trim().to_string());
    let usernames = list_of(body, "usernames");
    let emails = list_of(body, "emails");
    let phones = list_of(body, "phones");
    if name.is_none() && usernames.is_empty() && emails.is_empty() && phones.is_empty() {
        return Err("provide a name, or at least one username / email / phone".into());
    }
    let mut made: Vec<Value> = Vec::new();

    // person — reused when the case already has someone with this name
    let person: Option<nexus_core::Entity> = match &name {
        Some(n) => {
            let existing = store
                .list_entities(case_id)
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|e| {
                    e.etype.as_str() == "person"
                        && (crate::connectors::enrich::same_person_name(&e.label, n)
                            || nexus_core::similarity(&e.label, n) > 0.93)
                });
            let (p, created) = match existing {
                Some(p) => (p, false),
                None => {
                    let mut data = json!({});
                    if let Some(l) = jstr(body, "location") {
                        data["location"] = json!(l);
                    }
                    if let Some(n) = jstr(body, "notes") {
                        data["notes"] = json!(n.chars().take(2000).collect::<String>());
                    }
                    let aliases = list_of(body, "aliases");
                    if !aliases.is_empty() {
                        data["aliases"] = json!(aliases);
                    }
                    let out = store
                        .add_entity(case_id, NewEntity::new(EType::Person, n).with_confidence(1.0).with_data(data))
                        .map_err(|e| e.to_string())?;
                    let _ = store.render_doc(&out.entity.id);
                    (out.entity, true)
                }
            };
            made.push(json!({"id": p.id, "etype": p.etype, "label": p.label, "created": created}));
            // alias entities hang off the person
            for a in list_of(body, "aliases") {
                let out = store
                    .add_entity(case_id, NewEntity::new(EType::Alias, a).with_confidence(0.9))
                    .map_err(|e| e.to_string())?;
                link_once(store, case_id, &out.entity.id, &p.id, "same_as", 0.9, "intake")?;
                if !out.deduplicated {
                    made.push(json!({"id": out.entity.id, "etype": out.entity.etype, "label": out.entity.label, "created": true}));
                }
            }
            Some(p)
        }
        None => None,
    };

    // identifiers — each linked to the person when there is one
    let mut add_id = |etype: EType, label: &str, mut data: Value| -> Result<(nexus_core::Entity, bool), String> {
        // typed in here is the analyst's word that it is the subject's: that is
        // what tells it from an address a website merely lists, and no later
        // step may re-label it
        if data.get("origin").is_none() && matches!(etype.as_str(), "username" | "alias" | "email" | "phone" | "image" | "domain") {
            data["origin"] = json!("provided");
        }
        let out = store
            .add_entity(case_id, NewEntity::new(etype, label).with_confidence(1.0).with_data(data))
            .map_err(|e| e.to_string())?;
        let mut entity = out.entity.clone();
        // already on file as a website's claim: giving it here confirms it
        if out.deduplicated && entity.data.get("origin").and_then(Value::as_str) == Some("derived") {
            if let Some(o) = entity.data.as_object_mut() {
                o.insert("origin".into(), json!("provided"));
            }
            entity = store
                .update_entity(&entity.id, nexus_core::EntityPatch {
                    label: None, data: Some(entity.data.clone()), pinned: None, confidence: None,
                })
                .map_err(|e| e.to_string())?;
        }
        if !out.deduplicated {
            let _ = store.render_doc(&out.entity.id);
        }
        if let Some(p) = &person {
            link_once(store, case_id, &p.id, &out.entity.id, "uses", 0.9, "intake")?;
        }
        let created = !out.deduplicated;
        made.push(json!({"id": entity.id, "etype": entity.etype, "label": entity.label, "created": created}));
        Ok((entity, created))
    };
    let mut first_handle: Option<nexus_core::Entity> = None;
    // a profile's address given among the usernames is a handle with its
    // place: both are filed, and the profile is read as a visitor would
    let mut given_profiles: Vec<(nexus_core::Entity, String, String, String)> = Vec::new();
    for u in &usernames {
        let u = u.trim_start_matches('@');
        if u.starts_with("http://") || u.starts_with("https://") {
            let Some((platform, handle)) = crate::connectors::namesearch::profile_from_url(u) else { continue };
            let (e, _) = add_id(EType::Username, &handle, json!({}))?;
            if first_handle.is_none() {
                first_handle = Some(e.clone());
            }
            given_profiles.push((e, platform, handle, u.to_string()));
            continue;
        }
        if !nexus_core::resolve::is_valid_handle(u) {
            continue;
        }
        let (e, _) = add_id(EType::Username, u, json!({}))?;
        if first_handle.is_none() {
            first_handle = Some(e);
        }
    }
    for em in &emails {
        add_id(EType::Email, &em.to_lowercase(), json!({}))?;
    }
    for ph in &phones {
        add_id(EType::Phone, ph, json!({}))?;
    }
    for d in &list_of(body, "domains") {
        add_id(EType::Domain, &d.to_lowercase(), json!({}))?;
    }
    for img in &list_of(body, "images") {
        add_id(EType::Image, img, json!({"url": img}))?;
    }
    for (handle, platform, name, url) in given_profiles {
        let out = store
            .add_entity(
                case_id,
                NewEntity::new(EType::SocialProfile, format!("{name} @ {platform}"))
                    .with_confidence(0.9)
                    .with_data(json!({"platform": platform, "host": platform, "url": url, "username": name, "source": "intake"})),
            )
            .map_err(|e| e.to_string())?;
        let _ = store.render_doc(&out.entity.id);
        link_once(store, case_id, &handle.id, &out.entity.id, crate::connectors::hub::REL_HAS_PROFILE, 0.9, "intake")?;
        if !out.deduplicated {
            made.push(json!({"id": out.entity.id, "etype": "social_profile", "label": out.entity.label, "created": true}));
        }
    }

    // hub results the caller already has: a finished job on the hub, or a
    // snapshot in hand (the hub UI keeps the job; the lite engine is stateless)
    let imported = match (jstr(body, "hub_job"), body.get("hub_snapshot").cloned()) {
        (Some(job_id), _) => Some(import_hub_job(state, case_id, &job_id).await),
        (None, Some(snapshot)) => Some(import_hub_snapshot(state, case_id, snapshot)),
        _ => None,
    };
    let import_note = match imported {
        Some(Ok(n)) => format!(" · hub: {n}"),
        Some(Err(e)) => format!(" · hub import skipped ({e})"),
        None => String::new(),
    };

    // run — a person gets an investigation; a lone handle gets the names
    // behind it pulled first (that task chains into the investigation)
    let task_id = if body.get("run").and_then(|r| r.as_bool()).unwrap_or(false) {
        match (&person, &first_handle) {
            (Some(p), _) => {
                let kind = investigation_kind(state, body);
                Some(state.tasks.spawn_task(case_id, kind, Some(p.id.clone()), agent_params(body)).id.clone())
            }
            (None, Some(h)) => Some(state.tasks.spawn_task(case_id, "link_names", Some(h.id.clone()), json!({})).id.clone()),
            _ => None,
        }
    } else {
        None
    };
    if task_id.is_some() {
        state.bus.emit("task_update", case_id);
    }
    let anchor = person.as_ref().map(|p| (p.id.clone(), p.label.clone()));
    let (anchor_id, anchor_label) = match &anchor {
        Some((id, l)) => (Some(id.clone()), l.clone()),
        None => first_handle.as_ref().map(|h| (Some(h.id.clone()), h.label.clone())).unwrap_or((None, String::new())),
    };
    let _ = store.add_timeline(
        NewEvent::new(case_id, "intake", format!("intake: {anchor_label}"))
            .with_entity(anchor_id.unwrap_or_default())
            .with_detail(json!({
                "usernames": usernames, "emails": emails, "phones": phones,
                "domains": list_of(body, "domains"), "images": list_of(body, "images"),
            }))
            .with_source("intake"),
    );
    state.bus.emit("case_updated", case_id);
    Ok(json!({
        "person": person.as_ref().map(|p| json!({"id": p.id, "label": p.label})),
        "entities": made,
        "task_id": task_id,
        "note": format!("{} entities recorded{import_note}", made.len()),
    }))
}

/// POST /api/cases/{id}/intake — subject intake on an existing case.
async fn intake_subject(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    require_case(&state, &id)?;
    let out = apply_intake(&state, &id, &body).await.map_err(ApiError::Invalid)?;
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

/// Which investigation `run` starts for a person. The caller's `driver`
/// decides: "agent" — a model chooses each step; it needs a model key on this
/// instance. "pipeline" — the ordered steps. "auto", the default — the model
/// where there is a key, the ordered steps where there is not.
fn investigation_kind(state: &Arc<AppState>, body: &Value) -> &'static str {
    match body.get("driver").and_then(|d| d.as_str()) {
        Some("agent") => crate::agent::KIND,
        Some("pipeline") => "investigate",
        _ if crate::connectors::glm::key_present(&state.connectors()) => crate::agent::KIND,
        _ => "investigate",
    }
}

/// `agent: {…}` on an intake — budgets, the tool list, the seed — handed to
/// the LLM-led investigation as its params. Only what it reads is passed on.
fn agent_params(body: &Value) -> Value {
    const KEYS: &[&str] = &["max_turns", "max_actions", "max_searches", "max_minutes", "tools", "seed_names", "seed_sweep"];
    match body.get("agent").and_then(Value::as_object) {
        Some(o) => Value::Object(
            o.iter().filter(|(k, _)| KEYS.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect(),
        ),
        None => json!({}),
    }
}

/// POST /api/intake — case + subject in one call (the hub's "send to NEXUS").
/// {case_name?, subject: {…intake fields…}, run?}
async fn intake_new_case(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let mut subject = body
        .get("subject")
        .cloned()
        .ok_or_else(|| ApiError::Invalid("subject required".into()))?;
    // `run` is accepted at the top level too — that is where the osint hub sends it
    if let (Some(run), Some(o)) = (body.get("run"), subject.as_object_mut()) {
        o.entry("run").or_insert_with(|| run.clone());
    }
    // `driver` and `agent` are accepted at the top level for the same reason
    if let (Some(driver), Some(o)) = (body.get("driver"), subject.as_object_mut()) {
        o.entry("driver").or_insert_with(|| driver.clone());
    }
    if let (Some(agent), Some(o)) = (body.get("agent"), subject.as_object_mut()) {
        o.entry("agent").or_insert_with(|| agent.clone());
    }
    let case_name = jstr(&body, "case_name")
        .or_else(|| jstr(&subject, "name"))
        .or_else(|| {
            subject.get("usernames").and_then(|u| u.as_array()).and_then(|a| a.first()).and_then(|x| x.as_str()).map(String::from)
        })
        .ok_or_else(|| ApiError::Invalid("case_name required".into()))?;
    let case = state.store.create_case(case_name.trim(), "", &[])?;
    let mut out = apply_intake(&state, &case.id, &subject).await.map_err(ApiError::Invalid)?;
    out["case"] = json!(case);
    state.bus.emit("case_updated", &case.id);
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

/// Fetch a finished job from the configured hub and ingest it.
async fn import_hub_job(state: &Arc<AppState>, case_id: &str, job_id: &str) -> Result<String, String> {
    let cfg = state.connectors();
    let url = format!("{}/api/jobs/{}", cfg.hub_url.trim_end_matches('/'), job_id);
    let mut req = state.http.get(&url).timeout(std::time::Duration::from_secs(15));
    if let Some(t) = &cfg.hub_token {
        req = req.bearer_auth(t);
    }
    let resp = req.send().await.map_err(|e| format!("hub unreachable: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("hub HTTP {}", resp.status()));
    }
    let snapshot: Value = resp.json().await.map_err(|e| format!("bad job JSON: {e}"))?;
    ingest_snapshot(state, case_id, &snapshot)
}

/// Ingest a job snapshot the caller already holds (hub UI, lite engine).
fn import_hub_snapshot(state: &Arc<AppState>, case_id: &str, snapshot: Value) -> Result<String, String> {
    ingest_snapshot(state, case_id, &snapshot)
}

fn ingest_snapshot(state: &Arc<AppState>, case_id: &str, snapshot: &Value) -> Result<String, String> {
    let job = crate::connectors::hub::parse_job(snapshot);
    let flags = std::collections::HashMap::new();
    let (summary, counts) = crate::connectors::hub::ingest_job(&state.store, case_id, None, &job, &flags, |_| {})?;
    // a name typed into the hub names the person here
    let person = crate::connectors::hub::attach_name(&state.store, case_id, &job)?;
    let _ = state.store.add_timeline(
        NewEvent::new(case_id, "import", format!("hub job {} imported", job.id))
            .with_entity(person.map(|p| p.id).unwrap_or_default())
            .with_detail(json!({"summary": summary, "entities": counts.entities, "filtered": counts.filtered}))
            .with_source("hub"),
    );
    Ok(summary)
}

/// POST /api/cases/{id}/hub_import {job_id} | {snapshot} — pull a finished
/// hub scan into the case (ranked hits, one profile per handle + platform).
async fn hub_import(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    require_case(&state, &id)?;
    let summary = match (jstr(&body, "job_id"), body.get("snapshot").cloned()) {
        (Some(job_id), _) => import_hub_job(&state, &id, &job_id).await,
        (None, Some(snapshot)) => import_hub_snapshot(&state, &id, snapshot),
        _ => Err("job_id or snapshot required".into()),
    }
    .map_err(ApiError::Invalid)?;
    state.bus.emit("case_updated", &id);
    Ok(Json(json!({"ok": true, "summary": summary})))
}

// ──────────────────────────────────────────────────────────── admin/config ──

// ───────────────────────────────────────────────────────── usage analytics ──

/// Anonymous session hash: per-boot salt + client IP (X-Forwarded-For via the
/// tunnel) + UA + date. Raw IPs are NEVER stored; hashes rotate daily.
fn session_hash(state: &AppState, fwd_ip: Option<&str>, ua: Option<&str>) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    state.salt.hash(&mut h);
    fwd_ip.unwrap_or("no-ip").hash(&mut h);
    ua.unwrap_or("no-ua").hash(&mut h);
    nexus_core::now_iso().get(..10).unwrap_or("").hash(&mut h);
    format!("{:016x}", h.finish())
}

/// Record a usage event (never fails the request). Delivery surfaces:
/// (1) SQLite aggregates/feed, (2) JSONL tail at data/usage-events.jsonl for
/// the concierge system to tail, (3) optional USAGE_WEBHOOK_URL POST
/// (fire-and-forget, 3s timeout).
fn track(state: &AppState, session: &str, kind: &str, detail: &str) {
    if let Err(e) = state.store.add_usage_event(session, kind, detail) {
        tracing::debug!("usage track failed: {e}");
    }
    let row = serde_json::json!({
        "ts": nexus_core::now_iso(),
        "session_hash": session,
        "kind": kind,
        "detail": detail,
    });
    // JSONL tail (concierge picks this up)
    if let Some(dir) = std::path::Path::new(&state.cfg.db_path).parent() {
        let path = dir.join("usage-events.jsonl");
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            use std::io::Write;
            let _ = writeln!(f, "{row}");
        }
    }
    // optional webhook (operator pipeline / concierge ingest)
    let webhook = std::env::var("USAGE_WEBHOOK_URL").ok().filter(|u| !u.is_empty());
    if let Some(url) = webhook {
        let http = state.http.clone();
        tokio::spawn(async move {
            let _ = http
                .post(&url)
                .timeout(std::time::Duration::from_secs(3))
                .json(&row)
                .send()
                .await;
        });
    }
}

fn client_info(req_headers: &axum::http::HeaderMap) -> (Option<String>, Option<String>) {
    let fwd = req_headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(',').next().unwrap_or(v).trim().to_string());
    let ua = req_headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    (fwd, ua)
}

/// Operator-only — usage stats are never public. Instances without a
/// configured NEXUS_TOKEN serve no stats at all (public demos).
async fn stats_summary(
    State(state): State<Arc<AppState>>,
    req_headers: axum::http::HeaderMap,
) -> ApiResult<Json<Value>> {
    let expected = std::env::var("NEXUS_TOKEN").ok().filter(|t| !t.trim().is_empty());
    let Some(expected) = expected else {
        return Err(ApiError::Invalid(
            "usage stats disabled on this instance (no operator token configured)".into(),
        ));
    };
    let ok = req_headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|given| given == expected)
        .unwrap_or(false);
    if !ok {
        return Err(ApiError::Invalid("operator token required".into()));
    }
    let summary = state.store.usage_summary(14)?;
    Ok(Json(serde_json::to_value(summary).unwrap_or(Value::Null)))
}

async fn stats_recent(
    State(state): State<Arc<AppState>>,
    req_headers: axum::http::HeaderMap,
) -> ApiResult<Json<Value>> {
    // operator-only: requires the instance to run with NEXUS_TOKEN AND the
    // caller to present it. Tokenless instances (public demo) are always locked.
    let expected = std::env::var("NEXUS_TOKEN").ok().filter(|t| !t.trim().is_empty());
    let Some(expected) = expected else {
        return Err(ApiError::Invalid(
            "activity feed disabled on this instance (no operator token configured)".into(),
        ));
    };
    let ok = req_headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|given| given == expected)
        .unwrap_or(false);
    if !ok {
        return Err(ApiError::Invalid("operator token required".into()));
    }
    let events = state.store.usage_recent(50)?;
    Ok(Json(json!({ "events": events })))
}

// ─────────────────────────────────────────────── stories & suggestions ──

fn effort_of(cfg: &crate::config::ConnectorCfg) -> String {
    if cfg.glm_reasoning_effort.is_empty() {
        "high".to_string()
    } else {
        cfg.glm_reasoning_effort.clone()
    }
}

/// POST /api/cases/{id}/story {entity_id} — GLM-generated investigation
/// story for a person: blurb onto the entity + article entity with the piece.
async fn case_story(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    req_headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let cfg = state.connectors();
    if !crate::connectors::glm::key_present(&cfg) {
        return Err(ApiError::Invalid(
            "story generation unavailable: GLM_API_KEY not configured on this instance".into(),
        ));
    }
    let case = require_case(&state, &id)?;
    let entity_id = jstr(&body, "entity_id").ok_or_else(|| ApiError::Invalid("entity_id required".into()))?;
    let person = require_entity(&state, &entity_id)?;
    if person.etype.as_str() != "person" {
        return Err(ApiError::Invalid("story target must be a person entity".into()));
    }

    // compact digest: person relations + candidate handles + their hit counts
    let g = nexus_core::load_graph(&state.store, &id)?;
    let mut lines: Vec<String> = Vec::new();
    let mut cand_hits: Vec<(String, Vec<String>)> = Vec::new();
    for edge in &g.edges {
        if edge.src == person.id {
            let target = g.node(&edge.dst);
            let Some(t) = target else { continue };
            if t.data.get("method").and_then(|m| m.as_str()) == Some("person_sweep") {
                let mut hits = Vec::new();
                for e2 in &g.edges {
                    if e2.src == t.id {
                        if let Some(h) = g.node(&e2.dst) {
                            if h.data.get("url").is_some() {
                                hits.push(format!("{} ({})", g.label(&h.id), h.data.get("url").and_then(|u| u.as_str()).unwrap_or("")));
                            }
                        }
                    }
                }
                if !hits.is_empty() {
                    cand_hits.push((t.label.clone(), hits.clone()));
                }
                lines.push(format!("- derived handle {}: {} profile hits", t.label, hits.len()));
            } else {
                lines.push(format!("- {} {} [{}]", edge.rel, g.label(&edge.dst), edge.source.as_deref().unwrap_or("")));
            }
        }
    }
    for (cand, hits) in cand_hits.iter().take(6) {
        lines.push(format!("- handle “{cand}” evidence: {}",  hits.join("; ")));
    }
    let digest = format!("case: {}
findings:
{}", case.name, lines.join("
"));

    let story = crate::connectors::glm::story(&state.http, &cfg, &person.label, &digest)
        .await
        .map_err(|e| ApiError::Internal(format!("story generation failed: {e}")))?;

    // blurb onto the person + article entity with the full piece
    let mut data = person.data.clone();
    if let Some(obj) = data.as_object_mut() {
        obj.insert("story_blurb".into(), json!(story.blurb));
    }
    state.store.update_entity(&person.id, EntityPatch {
        label: None, data: Some(data), pinned: None, confidence: None,
    })?;
    let art = state.store.add_entity(
        &id,
        NewEntity::new(EType::Article, format!("Story — {}", person.label))
            .with_confidence(0.9)
            .with_data(json!({"person": person.label, "generated_by": cfg.glm_model})),
    )?;
    // every generation is SAVED: timestamped section appended to the doc,
    // generation metadata accumulated on the entity
    let stamp = nexus_core::now_iso();
    let existing = state.store.get_doc(&art.entity.id)?.unwrap_or_default();
    let mut doc = existing;
    if !doc.is_empty() {
        doc.push_str("\n\n---\n\n");
    }
    doc.push_str(&format!(
        "<!-- generation {} | model {} | effort {} -->\n{}",
        stamp, cfg.glm_model, effort_of(&cfg), story.story_md
    ));
    let _ = state.store.set_doc(&art.entity.id, &doc);
    {
        let mut art_data = art.entity.data.clone();
        if let Some(obj) = art_data.as_object_mut() {
            let gens = obj.entry("generations".to_string()).or_insert_with(|| json!([]));
            if let Some(arr) = gens.as_array_mut() {
                arr.push(json!({
                    "ts": stamp,
                    "model": cfg.glm_model,
                    "effort": effort_of(&cfg),
                    "chars": story.story_md.len(),
                }));
            }
        }
        let _ = state.store.update_entity(&art.entity.id, EntityPatch {
            label: None, data: Some(art_data), pinned: None, confidence: None,
        });
    }
    // interesting-data feed: story generations reach the concierge too
    let (fwd, ua) = client_info(&req_headers);
    let sess = session_hash(&state, fwd.as_deref(), ua.as_deref());
    track(&state, &sess, "story", &format!("{} via {} ({})", person.label, cfg.glm_model, effort_of(&cfg)));
    let _ = state.store.add_relation(
        NewRelation::new(&id, &person.id, &art.entity.id, "mentions")
            .with_confidence(1.0)
            .with_source("glm-story"),
    );
    let _ = state.store.add_timeline(
        NewEvent::new(&id, "story", format!("GLM story generated for {}", person.label))
            .with_entity(person.id.clone())
            .with_source("glm"),
    );
    state.bus.emit("case_updated", &id);
    Ok(Json(json!({
        "blurb": story.blurb,
        "story_md": story.story_md,
        "article_id": art.entity.id,
    })))
}

/// GET /api/cases/{id}/suggestions/{entity_id} — pseudonym + overlap leads.
async fn entity_suggestions(
    State(state): State<Arc<AppState>>,
    Path((id, entity_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let e = require_entity(&state, &entity_id)?;
    let g = nexus_core::load_graph(&state.store, &id)?;
    let linked: std::collections::HashSet<&str> = g
        .edges
        .iter()
        .filter(|r| r.src == entity_id || r.dst == entity_id)
        .map(|r| if r.src == entity_id { r.dst.as_str() } else { r.src.as_str() })
        .collect();

    // pseudonyms: similar labels, same-ish type, not already linked
    let mut pseudonyms: Vec<Value> = Vec::new();
    for n in &g.nodes {
        if n.id == entity_id || linked.contains(n.id.as_str()) {
            continue;
        }
        if !matches!(n.etype.as_str(), "username" | "alias" | "person") {
            continue;
        }
        let sim = nexus_core::similarity(&e.label, &n.label);
        if (0.68..0.995).contains(&sim) {
            pseudonyms.push(json!({"entity_id": n.id, "label": n.label, "similarity": sim}));
        }
    }
    pseudonyms.sort_by(|a, b| {
        b["similarity"].as_f64().unwrap_or(0.0)
            .partial_cmp(&a["similarity"].as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    pseudonyms.truncate(6);

    // overlaps: entities sharing a neighbor with our entity (friend/overlap shape)
    let my_neighbors: std::collections::HashSet<&str> = linked.clone();
    let mut overlap_score: std::collections::HashMap<&str, Vec<String>> = std::collections::HashMap::new();
    for r in &g.edges {
        if my_neighbors.contains(r.src.as_str()) && my_neighbors.contains(r.dst.as_str()) {
            continue;
        }
        let (anchor, other) = if my_neighbors.contains(r.src.as_str()) {
            (r.dst.as_str(), r.src.as_str())
        } else if my_neighbors.contains(r.dst.as_str()) {
            (r.src.as_str(), r.dst.as_str())
        } else {
            continue;
        };
        // other is 2 hops away via anchor: candidate overlap entity
        for r2 in &g.edges {
            let partner = if r2.src == other { r2.dst.as_str() } else if r2.dst == other { r2.src.as_str() } else { continue };
            if partner == entity_id || my_neighbors.contains(partner) || partner == other {
                continue;
            }
            let via_label = g.label(anchor);
            overlap_score
                .entry(partner)
                .or_default()
                .push(format!("via {} ({})", via_label, r.rel));
        }
    }
    let mut overlaps: Vec<Value> = overlap_score
        .into_iter()
        .filter(|(_, v)| v.len() >= 2)
        .map(|(eid, via)| json!({"entity_id": eid, "label": g.label(eid), "shared": via.len(), "via": via.into_iter().take(3).collect::<Vec<_>>()}))
        .collect();
    overlaps.sort_by(|a, b| b["shared"].as_i64().unwrap_or(0).cmp(&a["shared"].as_i64().unwrap_or(0)));
    overlaps.truncate(6);

    Ok(Json(json!({ "pseudonyms": pseudonyms, "overlaps": overlaps })))
}

// ─────────────────────────────────────── coverage / monitors / batch ──

async fn entity_coverage(
    State(state): State<Arc<AppState>>,
    Path((id, entity_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    require_case(&state, &id)?;
    let tasks: Vec<(String, String, Option<String>)> = state
        .tasks
        .list(Some(&id), 200)
        .iter()
        .map(|t| (t.kind.clone(), t.status.lock().unwrap().clone(), t.target.clone()))
        .collect();
    let report = crate::coverage::coverage_for(&state.store, &id, &entity_id, &tasks)
        .map_err(ApiError::Internal)?;
    Ok(Json(report))
}

async fn entity_breaches(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Json<Value> {
    let Ok(entity) = require_entity(&state, &id) else {
        return Json(json!({"error": "entity not found"}));
    };
    let cfg = state.connectors();
    match entity.etype.as_str() {
        "email" => {
            let out = crate::connectors::breaches::email_breaches(&state.http, &cfg, &entity.label).await;
            match out {
                Ok(v) => Json(v),
                Err(e) => Json(json!({"error": e})),
            }
        }
        "username" | "alias" => Json(json!({
            "source": "flowsint",
            "hint": format!("run ▶ flowsint enrich on this handle — username_to_dehashed covers breach corpora (flowsint instance needs a DeHashed key)"),
        })),
        _ => Json(json!({"error": "breach lookups apply to email and username entities"})),
    }
}

async fn list_monitors(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Json<Value> {
    require_case(&state, &id).ok();
    Json(json!({ "monitors": crate::monitors::list(&state, Some(&id)) }))
}

async fn create_monitor(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    require_case(&state, &id)?;
    let entity_id = jstr(&body, "entity_id").ok_or_else(|| ApiError::Invalid("entity_id required".into()))?;
    require_entity(&state, &entity_id)?;
    let kind = jstr(&body, "kind").unwrap_or_else(|| "person_sweep".into());
    if !matches!(kind.as_str(), "person_sweep" | "hub_scan") {
        return Err(ApiError::Invalid("kind must be person_sweep or hub_scan".into()));
    }
    let interval = body.get("interval_hours").and_then(|v| v.as_u64()).unwrap_or(24).max(1);
    let m = crate::monitors::create(&state, &id, &entity_id, &kind, interval);
    state.bus.emit("case_updated", &id);
    Ok((StatusCode::CREATED, Json(json!({"monitor": m}))).into_response())
}

async fn delete_monitor(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let ok = crate::monitors::delete(&state, &id);
    if ok {
        Ok(Json(json!({"ok": true})))
    } else {
        Err(ApiError::NotFound(format!("monitor {id}")))
    }
}

/// A bare batch line: an email or phone by shape, otherwise a person's name.
fn sniff_etype(label: &str) -> &'static str {
    static EMAIL_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let email = EMAIL_RE.get_or_init(|| regex::Regex::new(r"^[^@\s]+@[^@\s]+\.[^@\s]{2,}$").unwrap());
    let l = label.trim();
    if email.is_match(l) {
        "email"
    } else if l.starts_with('+') && l.chars().filter(|c| c.is_ascii_digit()).count() >= 7 {
        "phone"
    } else {
        "person"
    }
}

/// POST /api/cases/{id}/batch {csv, sweep?} — bulk person/handle intake.
/// CSV: header row optional; each row = name (→ person) or "etype,label".
async fn batch_intake(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    require_case(&state, &id)?;
    let csv = jstr(&body, "csv").ok_or_else(|| ApiError::Invalid("csv required".into()))?;
    let sweep = body.get("sweep").and_then(|s| s.as_bool()).unwrap_or(true);
    let mut queued = Vec::new();
    let mut skipped = 0usize;
    for (i, line) in csv.lines().map(|l| l.trim()).enumerate() {
        if line.is_empty() || queued.len() >= 25 {
            if queued.len() >= 25 { skipped += 1; }
            continue;
        }
        let (etype_s, label) = if i == 0
            && line.to_lowercase().contains(',')
            && line.split(',').next().unwrap().trim().eq_ignore_ascii_case("etype")
        {
            skipped += 0; // header row
            continue;
        } else if line.contains(',') {
            let mut it = line.splitn(2, ',');
            let t = it.next().unwrap_or("person").trim().to_lowercase();
            let l = it.next().unwrap_or("").trim().to_string();
            match t.as_str() {
                "person" | "username" | "email" | "phone" | "domain" | "alias" => (t, l),
                _ => ("person".to_string(), line.to_string()),
            }
        } else {
            // a bare line is a name unless it is shaped like an identifier
            (sniff_etype(line).to_string(), line.to_string())
        };
        if label.is_empty() {
            skipped += 1;
            continue;
        }
        let Ok(AddOutcome { entity, deduplicated: _ }) = state.store.add_entity(
            &id,
            NewEntity::new(EType::from_str(&etype_s).unwrap_or(EType::Person), &label)
                .with_confidence(0.9),
        ) else {
            skipped += 1;
            continue;
        };
        let _ = state.store.render_doc(&entity.id);
        // a name gets the full ordered pathway; identifiers get the scan that fits
        let kind = match etype_s.as_str() {
            "person" => "investigate",
            "username" | "alias" => "hub_scan",
            "email" => "email_waterfall",
            "phone" => "hub_scan",
            _ => "web_pivots",
        };
        if !sweep && kind != "web_pivots" {
            queued.push(json!({"entity_id": entity.id, "label": label, "etype": etype_s, "task_id": null, "task_kind": null}));
            continue;
        }
        let rec = state.tasks.spawn_task(&id, &kind, Some(entity.id.clone()), json!({}));
        queued.push(json!({"entity_id": entity.id, "label": label, "etype": etype_s, "task_id": rec.id, "task_kind": kind}));
        state.bus.emit("task_update", &id);
    }
    // contract: `queued` is a count; `rows` carries one entry per parsed line
    Ok(Json(json!({ "queued": queued.len(), "rows": queued, "skipped": skipped })))
}

/// GET /api/cases/{id}/dossier.csv — spreadsheet-friendly flat export.
async fn dossier_csv(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    require_case(&state, &id)?;
    let nodes = state.store.list_entities(&id)?;
    let edges = state.store.list_relations(&id)?;
    let mut out = String::from("type,id,label,etype,confidence,pinned,url,related_to,relation,source
");
    let labels: std::collections::HashMap<String, String> =
        nodes.iter().map(|n| (n.id.clone(), n.label.clone())).collect();
    for n in &nodes {
        let url = n.data.get("url").and_then(|u| u.as_str()).unwrap_or("");
        let esc = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        out.push_str(&format!(
            "entity,{},{},{},{},{},{},,,
",
            n.id, esc(&n.label), n.etype, n.confidence, n.pinned, esc(url)
        ));
    }
    for e in &edges {
        let esc = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        out.push_str(&format!(
            "relation,{},{},{},,,,,{},{},
",
            e.id,
            esc(labels.get(&e.src).map(|s| s.as_str()).unwrap_or(&e.src)),
            esc(labels.get(&e.dst).map(|s| s.as_str()).unwrap_or(&e.dst)),
            e.rel,
            esc(e.source.as_deref().unwrap_or(""))
        ));
    }
    Ok((
        [(header::CONTENT_TYPE, "text/csv; charset=utf-8")],
        out,
    )
        .into_response())
}

/// The exposure report of one person in a case — the case's only person when
/// none is named.
fn exposure_of(state: &AppState, case_id: &str, person: Option<&str>) -> Result<Value, String> {
    let g = nexus_core::load_graph(&state.store, case_id).map_err(|e| e.to_string())?;
    let person_id = match person.filter(|p| !p.is_empty()) {
        Some(p) => p.to_string(),
        None => {
            let people: Vec<&nexus_core::Entity> = g.nodes.iter().filter(|n| n.etype.as_str() == "person").collect();
            match people.len() {
                0 => return Err("the case has no person yet — add one with ◆ intake".into()),
                1 => people[0].id.clone(),
                n => return Err(format!("the case has {n} people — say which: ?person=<entity id>")),
            }
        }
    };
    crate::connectors::exposure::assess(&state.store, case_id, &person_id)
}

/// GET /api/cases/{id}/exposure?person= — what a stranger can learn about a
/// person: findings with severity, evidence and fix; every class marked
/// examined / clear / not examined. Unexamined is never clean.
async fn case_exposure(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    require_case(&state, &id)?;
    let report = exposure_of(&state, &id, q.get("person").map(String::as_str)).map_err(ApiError::Invalid)?;
    Ok(Json(report))
}

/// GET /api/cases/{id}/exposure.md?person= — the same report as a document.
async fn case_exposure_md(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> ApiResult<Response> {
    require_case(&state, &id)?;
    let report = exposure_of(&state, &id, q.get("person").map(String::as_str)).map_err(ApiError::Invalid)?;
    Ok(md_response(crate::connectors::exposure::markdown(&report)))
}

/// GET /api/cases/{id}/identity/{person_id} — ranked candidate handles.
async fn person_identity(
    State(state): State<Arc<AppState>>,
    Path((id, entity_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    require_case(&state, &id)?;
    let person = require_entity(&state, &entity_id)?;
    if person.etype.as_str() != "person" {
        return Err(ApiError::Invalid("identity scoring targets a person".into()));
    }
    let g = nexus_core::load_graph(&state.store, &id).map_err(ApiError::from)?;
    let candidates = crate::connectors::identity::handles_of(&g, &entity_id);
    // anchors are read off the graph inside score() — registrations, gravatar
    let scored = crate::connectors::identity::score(&g, &person, None, &[], &[], &candidates);
    let email_label = crate::connectors::identity::emails_of(&g, &entity_id).first().map(|e| e.label.clone());
    Ok(Json(json!({
        "person": {"id": person.id, "label": person.label},
        "email": email_label,
        "ranked": scored.iter().map(|s| json!({
            "entity_id": s.entity_id, "label": s.label, "score": s.score,
            "verdict": s.verdict, "signals": s.signals,
        })).collect::<Vec<_>>(),
    })))
}

async fn privacy_md() -> Response {
    // serve the repo's PRIVACY.md (guide links here)
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .map(|p| p.join("PRIVACY.md"));
    if let Some(p) = path {
        if let Ok(md) = std::fs::read_to_string(&p) {
            return md_response(md);
        }
    }
    md_response(
        "# Privacy\n\nPRIVACY.md not found next to the nexus workspace.          See the repository root: qalarc_osint/PRIVACY.md\n".into(),
    )
}

async fn admin_config(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    state.apply_overlay(&body);
    let effective = state.connectors();
    Json(json!({"ok": true, "config": effective.redacted()}))
}

// ────────────────────────────────────────────────────────────────── router ──

pub fn router(state: Arc<AppState>) -> Router {
    let api = Router::new()
        .route("/health", get(health))
        .route("/events", get(events))
        .route("/cases", get(list_cases).post(create_case))
        .route("/cases/import", post(import_case))
        .route(
            "/cases/:id",
            get(get_case).patch(patch_case).delete(delete_case),
        )
        .route("/cases/:id/graph", get(case_graph))
        .route("/cases/:id/path", get(case_path))
        .route("/cases/:id/pivots", get(case_pivots))
        .route("/cases/:id/entities", post(add_entity))
        .route("/cases/:id/timeline", get(get_timeline).post(add_timeline))
        .route("/cases/:id/tasks", post(create_task))
        .route("/cases/:id/dossier.md", get(dossier_md))
        .route("/cases/:id/brief.md", get(brief_md))
        .route("/cases/:id/export.json", get(export_case))
        .route(
            "/entities/:id",
            get(get_entity).patch(patch_entity).delete(delete_entity),
        )
        .route("/entities/:id/merge", post(merge_entity))
        .route("/entities/:id/merge/preview", post(merge_preview))
        .route("/entities/:id/confirm", post(confirm_entity))
        .route("/entities/:id/evidence", get(entity_evidence))
        .route("/entities/:id/doc", get(get_doc).patch(set_doc))
        .route("/entities/:id/doc/render", post(render_doc))
        .route("/relations", post(add_relation))
        .route("/relations/:id", delete(delete_relation))
        .route("/evidence", post(add_evidence))
        .route("/tasks", get(list_tasks))
        .route("/tasks/:id", get(get_task))
        .route("/tasks/:id/stream", get(task_stream))
        .route("/triage", post(triage_endpoint))
        .route("/laya/triage", post(triage_endpoint))
        .route("/archon/status", get(archon_status))
        .route("/archon/ask", post(archon_ask))
        .route("/archon/push_case", post(archon_push_case))
        .route("/admin/config", post(admin_config))
        .route("/stats/summary", get(stats_summary))
        .route("/cases/:id/story", post(case_story))
.route("/cases/:id/suggestions/:entity_id", get(entity_suggestions))
        .route("/cases/:id/coverage/:entity_id", get(entity_coverage))
        .route("/cases/:id/identity/:entity_id", get(person_identity))
        .route("/cases/:id/exposure", get(case_exposure))
        .route("/cases/:id/exposure.md", get(case_exposure_md))
        .route("/cases/:id/monitors", get(list_monitors).post(create_monitor))
        .route("/monitors/:id", delete(delete_monitor))
        .route("/cases/:id/batch", post(batch_intake))
        .route("/cases/:id/intake", post(intake_subject))
        .route("/cases/:id/hub_import", post(hub_import))
        .route("/intake", post(intake_new_case))
        .route("/cases/:id/dossier.csv", get(dossier_csv))
        .route("/entities/:id/breaches", get(entity_breaches))
        .route("/stats/recent", get(stats_recent))
        .route("/privacy.md", get(privacy_md))
        .with_state(state);

    // privacy gate — token when NEXUS_TOKEN is set; search never public
    let with_api = Router::new()
        .nest("/api", api.layer(middleware::from_fn(gate)))
    .layer(CorsLayer::permissive());
    match std::env::var("NEXUS_WEB_DIST")
        .map(PathBuf::from)
        .ok()
        .or_else(|| {
            // default: <nexus>/webui/dist relative to the crate
            let d = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .and_then(|p| p.parent())
                .map(|p| p.join("webui/dist"));
            d.filter(|d| d.is_dir())
        }) {
        Some(dist) if dist.is_dir() => {
            let index = dist.join("index.html");
            let svc = tower_http::services::ServeDir::new(&dist)
                .append_index_html_on_directories(true)
                .not_found_service(tower_http::services::ServeFile::new(index));
            with_api.fallback_service(get_service(svc))
        }
        _ => with_api,
    }
}

fn bearer(req: &Request) -> Option<&str> {
    req.headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|t| !t.is_empty())
}

/// Routes that spend real resources or touch personal data: scanners, paid
/// decision APIs, agent runs. (nest() strips `/api` — both forms accepted.)
fn is_search(method: &axum::http::Method, path: &str) -> bool {
    if method != axum::http::Method::POST {
        return false;
    }
    let p = path.trim_start_matches("/api");
    let last = p.rsplit('/').next().unwrap_or("");
    matches!(
        last,
        "tasks" | "batch" | "intake" | "hub_import" | "ask" | "story" | "monitors" | "triage"
    )
}

/// A page on some other site must not ride the local trust: a browser is a
/// loopback peer too, and it always sends `Origin` on a cross-site write. A
/// missing `Origin` (curl, the desktop shell's own requests), a loopback or
/// `*.localhost` page (the hub UI on another port, the tauri webview), or the
/// API's own host all pass; `https://evil.example` does not.
fn origin_local(req: &Request) -> bool {
    let Some(origin) = req.headers().get(axum::http::header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let Ok(uri) = origin.parse::<axum::http::Uri>() else {
        return false;
    };
    let host = uri.host().unwrap_or("").trim_matches(|c| c == '[' || c == ']');
    let loopback_host = host.eq_ignore_ascii_case("localhost")
        || host.ends_with(".localhost")
        || host.parse::<std::net::IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false);
    loopback_host
        || req
            .headers()
            .get(axum::http::header::HOST)
            .and_then(|h| h.to_str().ok())
            .zip(uri.authority().map(|a| a.as_str()))
            .map(|(h, a)| h.eq_ignore_ascii_case(a))
            .unwrap_or(false)
}

/// A direct local session (desktop shell, curl on the box): loopback peer and
/// no proxy headers. Anything behind cloudflared / nginx carries forwarding
/// headers and is treated as public.
fn trusted_local(req: &Request) -> bool {
    const PROXY_HEADERS: &[&str] = &[
        "x-forwarded-for", "x-real-ip", "forwarded", "cf-connecting-ip", "cf-ray", "true-client-ip",
    ];
    if PROXY_HEADERS.iter().any(|h| req.headers().contains_key(*h)) {
        return false;
    }
    if !origin_local(req) {
        return false;
    }
    match req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>() {
        Some(axum::extract::ConnectInfo(addr)) => addr.ip().is_loopback(),
        None => false,
    }
}

/// Privacy gate for `/api`.
///
/// - `NEXUS_TOKEN` set → every route but health needs `Authorization: Bearer`.
/// - Otherwise an anonymous caller may only read. Search routes (see
///   [`is_search`]) and every other write need the token, a trusted-local
///   connection, or an explicit `NEXUS_PUBLIC_SEARCH=1`. Search is what costs
///   scanners, quota and other people's data — it does not ship open to the
///   internet; a public instance can still show a curated case read-only.
async fn gate(req: Request, next: Next) -> Response {
    // nest() strips the /api prefix before middleware runs — accept both forms
    let path = req.uri().path().to_string();
    if path == "/api/health" || path == "/health" {
        return next.run(req).await;
    }
    let token = std::env::var("NEXUS_TOKEN").ok().filter(|t| !t.trim().is_empty());
    if token.as_deref().is_some_and(|t| bearer(&req) == Some(t)) {
        return next.run(req).await;
    }
    if token.is_some() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "missing or invalid bearer token (set it in Settings)"})),
        )
            .into_response();
    }
    let open = std::env::var("NEXUS_PUBLIC_SEARCH").map(|v| v == "1").unwrap_or(false);
    let is_get = req.method() == axum::http::Method::GET;
    if !open && !trusted_local(&req) && !is_get {
        let search = is_search(req.method(), &path);
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": if search {
                    "search is private on this instance — it has no access token yet (the operator sets NEXUS_TOKEN); viewing stays open"
                } else {
                    "this instance is read-only: no access token is configured for it yet (the operator sets NEXUS_TOKEN)"
                },
                "code": if search { "search_private" } else { "read_only" },
            })),
        )
            .into_response();
    }
    next.run(req).await
}
