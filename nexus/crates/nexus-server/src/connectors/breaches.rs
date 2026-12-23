//! Breach intelligence — HIBP v3 (paid key) with graceful degradation;
//! flowsint enrichers (email_to_breaches / username_to_dehashed) cover the
//! free/paid paths when a flowsint instance has keys configured.

use crate::config::ConnectorCfg;
use serde_json::{json, Value};

pub fn key_present(cfg: &ConnectorCfg) -> bool {
    cfg.hibp_api_key.as_deref().map(|k| !k.is_empty()).unwrap_or(false)
}

/// HIBP breachedaccount lookup for an email (>=1 breach or empty ok:false).
pub async fn email_breaches(
    http: &reqwest::Client,
    cfg: &ConnectorCfg,
    email: &str,
) -> Result<Value, String> {
    let Some(key) = cfg.hibp_api_key.as_deref().filter(|k| !k.is_empty()) else {
        return Ok(json!({
            "source": "hibp",
            "error": "HIBP_API_KEY not configured on this instance",
            "hint": "set HIBP_API_KEY (haveibeenpwned.com/api/v3 — a paid key, about US$4 a month billed yearly; e-mail and domain addresses only) — meanwhile Hudson Rock reads infostealer logs without one, and flowsint email_to_breaches works when flowsint has keys",
        }));
    };
    let url = format!(
        "https://haveibeenpwned.com/api/v3/breachedaccount/{}?truncateResponse=false&includeUnverified=false",
        urlencode(email)
    );
    let resp = http
        .get(&url)
        .timeout(std::time::Duration::from_secs(20))
        .header("hibp-api-key", key)
        .header("user-agent", "nexus-osint-workbench")
        .send()
        .await
        .map_err(|e| format!("hibp unreachable: {e}"))?;
    match resp.status() {
        s if s.is_success() => {
            let breaches: Vec<Value> = resp.json().await.map_err(|e| format!("bad HIBP JSON: {e}"))?;
            Ok(json!({
                "source": "hibp",
                "count": breaches.len(),
                "breaches": breaches.iter().map(|b| json!({
                    "name": b.get("Name"),
                    "title": b.get("Title"),
                    "date": b.get("BreachDate"),
                    "domain": b.get("Domain"),
                    "data_classes": b.get("DataClasses"),
                    "verified": b.get("IsVerified"),
                    "pwn_count": b.get("PwnCount"),
                })).collect::<Vec<_>>(),
            }))
        }
        s if s.as_u16() == 404 => Ok(json!({"source": "hibp", "count": 0, "breaches": [],
            "note": "no known breaches for this address (404)"})),
        s if s.as_u16() == 401 => Err("HIBP key rejected (401)".into()),
        s if s.as_u16() == 429 => Err("HIBP rate limited (429) — retry in a few seconds".into()),
        s => Err(format!("HIBP HTTP {s}")),
    }
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
