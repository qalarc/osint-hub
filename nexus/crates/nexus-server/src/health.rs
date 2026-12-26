//! What the connectors' lights are made of.
//!
//! A light's state is learnt by asking the connector — a real request to each
//! service, and for Laya a real inference. `/api/health` is the first thing a
//! workbench asks for, so until 2026-12-27 the first page after a quiet period
//! waited on the slowest of six probes (measured: 8 s, a local model loading
//! after a reboot), and a probe that timed out on that cold start left the
//! light reading "down" although the service was well.
//!
//! So each state is learnt per connector and kept:
//!
//! - a request inside [`FRESH`] is answered from what was learnt — nothing is asked;
//! - an older state is answered from too, and the connector is asked again in
//!   the background (`probing: true` tells the caller a fresher answer is coming);
//! - the request that starts the probes waits for them, but no longer than
//!   [`FIRST_WAIT`]; what has not answered by then reads `"checking"`. A request
//!   that finds probes already running does not wait.
//!
//! A state belongs to the connector *and the address* it was learnt from: one
//! re-pointed (Settings) is asked again at its new address, and two instances
//! in one process — the test suite — never read each other's.

use crate::config::ConnectorCfg;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long a learnt state is given again without asking the connector.
pub const FRESH: Duration = Duration::from_secs(10);
/// How long the request that starts the probes waits for them.
pub const FIRST_WAIT: Duration = Duration::from_secs(2);
/// The probes, by the name the workbench shows.
pub const NAMES: [&str; 6] = ["hub", "flowsint", "openplanter", "archon", "laya", "jev"];

struct Learnt {
    state: &'static str,
    at: Instant,
    probing: bool,
}

/// How long the state for an address nobody asks about any more is kept.
const KEEP: Duration = Duration::from_secs(600);

fn learnt() -> &'static Mutex<HashMap<String, Learnt>> {
    static LEARNT: OnceLock<Mutex<HashMap<String, Learnt>>> = OnceLock::new();
    LEARNT.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Where a connector's state is kept: its name and the address it points at.
fn slot(name: &str, cfg: &ConnectorCfg) -> String {
    format!("{name} at {}", where_of(name, cfg))
}

fn fingerprint(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3))
}

/// What `name` points at, as far as its probe can tell. A secret is reduced
/// to a fingerprint: the map keeps no key.
fn where_of(name: &str, cfg: &ConnectorCfg) -> String {
    match name {
        "hub" => format!("{}#{}", cfg.hub_url, fingerprint(cfg.hub_token.as_deref().unwrap_or(""))),
        "flowsint" => cfg.flowsint_url.clone().unwrap_or_default(),
        "openplanter" => cfg.openplanter_bin.clone().unwrap_or_default(),
        "archon" => cfg.archon_url.clone(),
        "laya" => cfg.laya_url.clone().unwrap_or_default(),
        _ => format!("{}#{}", cfg.jev_url, cfg.jev_api_key.as_deref().map(fingerprint).unwrap_or(0)),
    }
}

async fn probe(name: &str, http: &reqwest::Client, cfg: &ConnectorCfg) -> &'static str {
    match name {
        "hub" => crate::connectors::hub::health(http, cfg).await,
        "flowsint" => crate::connectors::flowsint::health(http, cfg).await,
        "openplanter" => crate::connectors::openplanter::health(http, cfg).await,
        "archon" => crate::connectors::archon::health(http, cfg).await,
        "laya" => crate::connectors::laya::health(http, cfg).await,
        _ => crate::connectors::jev::health(http, cfg).await,
    }
}

/// Ask one connector. Each probe writes its own result when it ends, so a slow
/// connector holds nothing else back.
fn start_probe(name: &'static str, http: &reqwest::Client, cfg: &ConnectorCfg) {
    let (http, cfg) = (http.clone(), cfg.clone());
    tokio::spawn(async move {
        let state = probe(name, &http, &cfg).await;
        if let Ok(mut learnt) = learnt().lock() {
            if let Some(l) = learnt.get_mut(&slot(name, &cfg)) {
                l.state = state;
                l.at = Instant::now();
                l.probing = false;
            }
        }
    });
}

/// The six states as the workbench shows them. → `{connectors, probing,
/// probed_seconds_ago}`; `probing` says a fresher answer is still coming.
/// `fresh` asks every connector again and waits (bounded) for the answer — the
/// rail's own refresh button.
pub async fn snapshot(http: &reqwest::Client, cfg: &ConnectorCfg, fresh: bool) -> Value {
    let began = Instant::now();
    let started = {
        let mut learnt = learnt().lock().expect("health map");
        let mut started = false;
        for name in NAMES {
            let slot = slot(name, cfg);
            let ask = match learnt.get_mut(&slot) {
                // never learnt at this address: nothing to show yet
                None => {
                    learnt.retain(|_, l| l.probing || began.saturating_duration_since(l.at) < KEEP);
                    learnt.insert(slot, Learnt { state: "checking", at: began, probing: true });
                    true
                }
                // the last state stays on show while the connector is asked again
                Some(l) if !l.probing && (fresh || began.saturating_duration_since(l.at) >= FRESH) => {
                    l.probing = true;
                    true
                }
                _ => false,
            };
            if ask {
                start_probe(name, http, cfg);
                started = true;
            }
        }
        started
    };

    // the request that started the probes waits for them (a refresh always does)
    let slots: Vec<(&'static str, String)> = NAMES.iter().map(|n| (*n, slot(n, cfg))).collect();
    while (started || fresh) && began.elapsed() < FIRST_WAIT {
        let busy = learnt()
            .lock()
            .map(|l| slots.iter().filter_map(|(_, s)| l.get(s)).any(|x| x.state == "checking" || x.probing))
            .unwrap_or(false);
        if !busy {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let (states, probing, oldest) = learnt()
        .lock()
        .map(|l| {
            let mine: Vec<&Learnt> = slots.iter().filter_map(|(_, s)| l.get(s)).collect();
            let oldest = mine.iter().filter(|x| x.state != "checking").map(|x| x.at).min();
            (
                slots.iter().map(|(n, s)| (*n, l.get(s).map(|x| x.state).unwrap_or("unset"))).collect::<Vec<_>>(),
                mine.iter().any(|x| x.probing),
                oldest,
            )
        })
        .unwrap_or_default();
    let mut connectors = serde_json::Map::new();
    for (name, state) in states {
        connectors.insert(name.to_string(), json!(state));
    }
    json!({
        "connectors": Value::Object(connectors),
        "probing": probing,
        "probed_seconds_ago": oldest.map(|at| began.saturating_duration_since(at).as_secs()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> ConnectorCfg {
        ConnectorCfg {
            hub_url: "http://127.0.0.1:1".into(),
            hub_token: None,
            flowsint_url: None,
            openplanter_bin: None,
            workspaces: std::path::PathBuf::from("."),
            archon_url: "http://127.0.0.1:1".into(),
            laya_url: None,
            jev_url: "https://api.typesafe.invalid".into(),
            jev_api_key: None,
            laya_log: None,
            glm_api_key: None,
            glm_api_base: String::new(),
            glm_model: String::new(),
            glm_local_model: String::new(),
            glm_reasoning_effort: String::new(),
            hibp_api_key: None,
            glm_allow_local: false,
            agent_model: String::new(),
            agent_effort: String::new(),
            websearch_url: String::new(),
            websearch_retry_ms: 0,
            websearch_cache_hours: 0,
            search_cache_path: None,
            browser: None,
            browser_networks: Vec::new(),
        }
    }

    #[test]
    fn a_state_belongs_to_the_address_it_was_learnt_from() {
        let mut c = cfg();
        let a = where_of("hub", &c);
        c.hub_url = "http://127.0.0.1:2".into();
        assert_ne!(where_of("hub", &c), a, "re-pointed: asked again");
        // a key is fingerprinted, never kept
        let mut k = cfg();
        k.jev_api_key = Some("sk-test-0123456789".into());
        let j = where_of("jev", &k);
        assert!(!j.contains("sk-test"), "{j}");
        k.jev_api_key = Some("sk-test-9876543210".into());
        assert_ne!(where_of("jev", &k), j, "a new key: asked again");
    }
}
