//! Diff monitoring — nightly re-sweeps with NEW-hit alerting.
//! Monitors persist in data/monitors.json; the scheduler ticks every 10 min,
//! queues due sweeps/scans via the task engine, and after_task() diffs the
//! result against the monitor baseline → 🆕 alerts (timeline + concierge).

use crate::state::AppState;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

fn path(state: &AppState) -> PathBuf {
    let mut p = state.cfg.db_path.clone();
    p.set_file_name("monitors.json");
    p
}

fn load(state: &AppState) -> Vec<Value> {
    std::fs::read_to_string(path(state))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("monitors").and_then(|m| m.as_array()).cloned())
        .unwrap_or_default()
}

fn save(state: &AppState, monitors: &[Value]) {
    let p = path(state);
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(p, serde_json::to_vec_pretty(&json!({ "monitors": monitors })).unwrap_or_default());
}

pub fn list(state: &AppState, case_id: Option<&str>) -> Vec<Value> {
    load(state)
        .into_iter()
        .filter(|m| case_id.map(|c| m["case_id"] == json!(c)).unwrap_or(true))
        .collect()
}

pub fn create(state: &AppState, case_id: &str, entity_id: &str, kind: &str, interval_hours: u64) -> Value {
    let mut monitors = load(state);
    let m = json!({
        "id": nexus_core::new_id("mon"),
        "case_id": case_id,
        "entity_id": entity_id,
        "kind": kind,
        "interval_hours": interval_hours,
        "last_run": Value::Null,
        "baseline": [],
        "new_hits_last": 0,
    });
    monitors.push(m.clone());
    save(state, &monitors);
    m
}

pub fn delete(state: &AppState, id: &str) -> bool {
    let monitors = load(state);
    let kept: Vec<Value> = monitors
        .iter()
        .filter(|m| m["id"] != json!(id))
        .cloned()
        .collect();
    let removed = kept.len() != monitors.len();
    if removed {
        save(state, &kept);
    }
    removed
}

/// Queue every due monitor (called from the scheduler tick).
async fn run_due(state: Arc<AppState>) {
    let now = chrono::Utc::now();
    let monitors = load(&state);
    for m in monitors {
        let due = m
            .get("last_run")
            .and_then(|t| t.as_str())
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|last| {
                now.signed_duration_since(last).num_hours()
                    >= m["interval_hours"].as_i64().unwrap_or(24)
            })
            .unwrap_or(true);
        if !due {
            continue;
        }
        let (case_id, entity_id, kind) = (
            m["case_id"].as_str().unwrap_or("").to_string(),
            m["entity_id"].as_str().unwrap_or("").to_string(),
            m["kind"].as_str().unwrap_or("person_sweep").to_string(),
        );
        if state.store.get_case(&case_id).ok().flatten().is_none() {
            continue;
        }
        tracing::info!("monitor {}: queuing {kind}", m["id"]);
        state.tasks.spawn_task(
            &case_id,
            &kind,
            Some(entity_id.clone()),
            json!({"monitor_id": m["id"]}),
        );
        // stamp last_run immediately (diff updates on completion)
        let mut monitors = load(&state);
        for mm in monitors.iter_mut() {
            if mm["id"] == m["id"] {
                mm["last_run"] = json!(now.to_rfc3339());
            }
        }
        save(&state, &monitors);
    }
}

/// Scheduler loop — spawned once at init.
pub async fn scheduler(state: Arc<AppState>) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(600));
    loop {
        tick.tick().await;
        run_due(state.clone()).await;
    }
}

/// After a monitored task completes: diff new URL hits vs baseline → 🆕 alert.
pub async fn after_task(state: &Arc<AppState>, rec: &crate::tasks::TaskRec) {
    if rec.status.lock().unwrap().clone() != "done" {
        return;
    }
    let Some(mon_id) = rec.params.get("monitor_id").and_then(|v| v.as_str()) else {
        return;
    };
    let mut monitors = load(state);
    let Some(idx) = monitors.iter().position(|m| m["id"] == json!(mon_id)) else {
        return;
    };
    let monitor = monitors[idx].clone();
    let entity_id = monitor["entity_id"].as_str().unwrap_or("").to_string();
    let case_id = monitor["case_id"].as_str().unwrap_or("").to_string();

    // current in-scope URL set
    let g = match nexus_core::load_graph(&state.store, &case_id) {
        Ok(g) => g,
        Err(_) => return,
    };
    let mut current: Vec<String> = Vec::new();
    for e in &g.edges {
        if e.src != entity_id {
            continue;
        }
        if let Some(n) = g.nodes.iter().find(|n| n.id == e.dst) {
            if let Some(u) = n.data.get("url").and_then(|u| u.as_str()) {
                current.push(u.to_string());
            }
            for e2 in &g.edges {
                if e2.src == n.id {
                    if let Some(h) = g.nodes.iter().find(|x| x.id == e2.dst) {
                        if let Some(u) = h.data.get("url").and_then(|u| u.as_str()) {
                            current.push(u.to_string());
                        }
                    }
                }
            }
        }
    }
    let baseline: Vec<String> = monitor["baseline"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str()).map(String::from).collect())
        .unwrap_or_default();
    let new_hits: Vec<&String> = current.iter().filter(|u| !baseline.contains(u)).collect();

    let mut updated = monitor.clone();
    updated["baseline"] = json!(current);
    updated["new_hits_last"] = json!(new_hits.len());
    monitors[idx] = updated.clone();
    save(state, &monitors);

    if !new_hits.is_empty() {
        let names: Vec<String> = new_hits.iter().take(6).map(|u| (*u).clone()).collect();
        let _ = state.store.add_timeline(
            nexus_core::NewEvent::new(&case_id, "new_hits", format!(
                "🆕 monitor: {} new hit(s) for {}",
                new_hits.len(),
                state.store.get_entity(&entity_id).ok().flatten().map(|e| e.label).unwrap_or_default()
            ))
            .with_entity(entity_id.clone())
            .with_detail(json!({"monitor_id": mon_id, "new": names}))
            .with_source("monitor"),
        );
        state.bus.emit("case_updated", &case_id);
        // concierge gets the alert via the usage JSONL tail
        crate::tasks::usage_note(
            state,
            "monitor_alert",
            &format!("🆕 {} new hit(s) on monitored entity ({})", new_hits.len(), names.join(", ")),
        );
    }
}
