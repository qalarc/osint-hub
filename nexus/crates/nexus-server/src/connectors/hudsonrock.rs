//! Infostealer logs — Hudson Rock's free lookup, no key.
//!
//! A stealer log is what an infostealer carried off an infected machine: saved
//! passwords, cookies, the accounts the machine was signed into. An e-mail in
//! that corpus means credentials tied to it are (or were) in circulation — the
//! one breach class that can be seen without a paid key. The address is sent
//! to Hudson Rock (a commercial service) to be answered, and only the fields
//! that describe the exposure are kept: never the credential lists.

use serde::Serialize;
use serde_json::Value;

const UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(12);
pub const LOOKUP_URL: &str = "https://www.hudsonrock.com/free-tools";

/// One infected machine that carried the address.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct StealerHit {
    pub computer: String,
    pub os: String,
    /// As Hudson Rock writes it: "2024/05/13 02:34:56".
    pub date: String,
    pub family: String,
    pub ips: usize,
}

fn urlenc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The raw answer: `stealers` (may be empty), `total_user_services`.
pub async fn search_email(http: &reqwest::Client, email: &str) -> Result<Value, String> {
    let url = format!(
        "https://cavalier.hudsonrock.com/api/json/v2/osint-tools/search-by-email?email={}",
        urlenc(email)
    );
    let resp = http
        .get(&url)
        .header("user-agent", UA)
        .header("accept", "application/json")
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("Hudson Rock unreachable: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("Hudson Rock HTTP {status}"));
    }
    resp.json().await.map_err(|e| format!("Hudson Rock bad JSON: {e}"))
}

/// The devices in an answer, as far as it lists them.
pub fn hits(v: &Value) -> Vec<StealerHit> {
    v.get("stealers")
        .and_then(|s| s.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    Some(StealerHit {
                        computer: s.get("computer_name")?.as_str()?.to_string(),
                        os: s.get("operating_system").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                        date: s.get("date_compromised").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                        family: s.get("stealer_family").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                        ips: match s.get("ip") {
                            Some(Value::String(x)) => usize::from(!x.is_empty()),
                            Some(Value::Array(x)) => x.len(),
                            _ => 0,
                        },
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_empty_answer_has_no_devices() {
        let v = json!({"message":"This email address is not associated…","stealers":[],"total_corporate_services":0,"total_user_services":0});
        assert!(hits(&v).is_empty());
        assert!(hits(&json!({})).is_empty());
    }

    #[test]
    fn devices_are_read_without_their_credentials() {
        let v = json!({"total_user_services": 2, "stealers": [
            {"computer_name": "DESKTOP-AB12CD9", "operating_system": "Windows 10 Home", "date_compromised": "2024/05/13 02:34:56",
             "stealer_family": "Lumma", "ip": "203.0.113.4", "top_logins": ["mail.example"], "credentials": [{"username": "x", "password": "y"}]},
            {"computer_name": "LAPTOP-1", "operating_system": "Windows 11", "date_compromised": "2025/01/02 03:04:05", "stealer_family": "RedLine", "ip": ["203.0.113.5"]}
        ]});
        let h = hits(&v);
        assert_eq!(h.len(), 2);
        assert_eq!(h[0], StealerHit { computer: "DESKTOP-AB12CD9".into(), os: "Windows 10 Home".into(), date: "2024/05/13 02:34:56".into(), family: "Lumma".into(), ips: 1 });
        assert_eq!((h[1].ips, h[1].family.as_str()), (1, "RedLine"));
        let kept = serde_json::to_string(&h).unwrap();
        assert!(!kept.contains("password") && !kept.contains("top_logins") && !kept.contains("203.0.113"), "no credentials, no IPs");
    }

    #[test]
    fn the_address_is_encoded() {
        assert_eq!(urlenc("first.last+tag@sub.example.com"), "first.last%2Btag%40sub.example.com");
    }
}
