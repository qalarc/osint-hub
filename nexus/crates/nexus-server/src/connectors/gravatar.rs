//! Gravatar profile connector — email → avatar + profile + LINKED ACCOUNTS.
//! The profile's accounts[] is an identity signal goldmine: platforms the
//! owner publicly linked to their email identity.

use serde_json::{json, Value};

pub fn md5_hex(str: &str) -> String {
    use md5::{Digest, Md5};
    let mut hasher = Md5::new();
    hasher.update(str.trim().to_lowercase().as_bytes());
    format!("{:x}", hasher.finalize())
}

/// GET https://en.gravatar.com/{md5}.json → entry[0] with hash, hashes,
/// display_name, about, accounts[] (service, username, url).
pub async fn profile(http: &reqwest::Client, email: &str) -> Result<Value, String> {
    let hash = md5_hex(email.trim().to_lowercase().as_str());
    let url = format!("https://en.gravatar.com/{hash}.json");
    let resp = http
        .get(&url)
        .timeout(std::time::Duration::from_secs(15))
        .header("user-agent", "nexus-osint-workbench")
        .send()
        .await
        .map_err(|e| format!("gravatar unreachable: {e}"))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(json!({"found": false, "hash": hash,
            "note": "no public gravatar profile for this address"}));
    }
    if !resp.status().is_success() {
        return Err(format!("gravatar HTTP {}", resp.status()));
    }
    let v: Value = resp.json().await.map_err(|e| format!("bad gravatar JSON: {e}"))?;
    let entry = v.get("entry").and_then(|e| e.as_array()).and_then(|a| a.first()).cloned().unwrap_or(Value::Null);
    let mut out = json!({
        "found": !entry.is_null(),
        "hash": hash,
        "avatar_url": format!("https://www.gravatar.com/avatar/{hash}?s=200"),
    });
    if let Some(obj) = entry.as_object() {
        out["display_name"] = obj.get("display_name").cloned().unwrap_or(Value::Null);
        out["about"] = obj.get("about").cloned().unwrap_or(Value::Null);
        out["location"] = obj.get("currentLocation").cloned().unwrap_or(Value::Null);
        out["accounts"] = obj.get("accounts").cloned().unwrap_or(json!([]));
        out["urls"] = obj.get("urls").cloned().unwrap_or(json!([]));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_known_vectors() {
        assert_eq!(md5_hex(""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex("abc"), "900150983cd24fb0d6963f7d28e17f72");
        // the classic gravatar example
        assert_eq!(md5_hex("someone@example.com"), "16d113840f999444259f73bac9ab8b10");
        // normalization: case + surrounding whitespace collapse to same hash
        assert_eq!(md5_hex("  SOMEONE@Example.COM "), md5_hex("someone@example.com"));
    }
}
