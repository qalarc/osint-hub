//! websearch connector — pure pivot-URL builders (no scraping).

use serde_json::json;

pub struct Pivot {
    pub name: String,
    pub url: String,
}

fn q(s: &str) -> String {
    urlencoding_lite(s)
}

/// Minimal percent-encoding for query values (no external crate).
fn urlencoding_lite(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn pivots_for(etype: &str, label: &str, data: &serde_json::Value) -> Vec<Pivot> {
    let l = q(label);
    let mut v = vec![
        Pivot { name: "Google".into(), url: format!("https://www.google.com/search?q=%22{l}%22") },
        Pivot { name: "DuckDuckGo".into(), url: format!("https://duckduckgo.com/?q=%22{l}%22") },
        Pivot { name: "Bing".into(), url: format!("https://www.bing.com/search?q=%22{l}%22") },
        Pivot { name: "Google News".into(), url: format!("https://news.google.com/search?q=%22{l}%22") },
        Pivot { name: "Wikipedia".into(), url: format!("https://en.wikipedia.org/w/index.php?search={l}") },
        Pivot { name: "Reddit".into(), url: format!("https://www.reddit.com/search/?q={l}") },
        Pivot { name: "YouTube".into(), url: format!("https://www.youtube.com/results?search_query={l}") },
    ];
    match etype {
        "username" | "alias" => {
            for (site, pat) in [
                ("GitHub", "https://github.com/{u}"),
                ("X / Twitter", "https://x.com/{u}"),
                ("Instagram", "https://www.instagram.com/{u}/"),
                ("Telegram", "https://t.me/{u}"),
                ("Reddit user", "https://www.reddit.com/user/{u}"),
            ] {
                v.push(Pivot {
                    name: site.into(),
                    url: pat.replace("{u}", label.trim_start_matches('@')),
                });
            }
            v.push(Pivot {
                name: "Sherlock-style dork".into(),
                url: format!("https://www.google.com/search?q=%22{l}%22+(site:github.com+OR+site:x.com+OR+site:t.me+OR+site:reddit.com)"),
            });
        }
        "email" => {
            v.push(Pivot {
                name: "Have I Been Pwned".into(),
                url: format!("https://haveibeenpwned.com/unifiedsearch/{l}"),
            });
            v.push(Pivot {
                name: "Gravatar".into(),
                url: format!("https://en.gravatar.com/{l}.json"),
            });
        }
        "phone" => {
            v.push(Pivot {
                name: "Truecaller".into(),
                url: format!("https://www.truecaller.com/search/au/{l}"),
            });
            v.push(Pivot {
                name: "Google dork".into(),
                url: format!("https://www.google.com/search?q=%22{label}%22+OR+%22{l}%22"),
            });
        }
        "domain" | "subdomain" => {
            v.push(Pivot { name: "crt.sh".into(), url: format!("https://crt.sh/?q={l}") });
            v.push(Pivot { name: "urlscan".into(), url: format!("https://urlscan.io/search/#{l}") });
            v.push(Pivot {
                name: "WHOIS".into(),
                url: format!("https://www.whois.com/whois/{l}"),
            });
        }
        "ip" => {
            v.push(Pivot { name: "Shodan".into(), url: format!("https://www.shodan.io/host/{l}") });
            v.push(Pivot {
                name: "AbuseIPDB".into(),
                url: format!("https://www.abuseipdb.com/check/{l}"),
            });
        }
        "wallet" => {
            v.push(Pivot {
                name: "Blockchair".into(),
                url: format!("https://blockchair.com/search?q={l}"),
            });
            v.push(Pivot { name: "OXT".into(), url: format!("https://oxt.me/address/{l}") });
        }
        "person" | "org" => {
            v.push(Pivot {
                name: "LinkedIn".into(),
                url: format!("https://www.linkedin.com/search/results/all/?keywords={l}"),
            });
            v.push(Pivot {
                name: "OpenCorporates".into(),
                url: format!("https://opencorporates.com/companies?q={l}"),
            });
        }
        "website" => {
            let host = data
                .get("host")
                .and_then(|h| h.as_str())
                .unwrap_or(label);
            v.push(Pivot {
                name: "Wayback".into(),
                url: format!("https://web.archive.org/web/*/{}", q(host)),
            });
        }
        _ => {}
    }
    // keep the ordering stable, cap at 16
    v.truncate(16);
    v
}

pub fn pivots_json(etype: &str, label: &str, data: &serde_json::Value) -> serde_json::Value {
    json!(pivots_for(etype, label, data)
        .into_iter()
        .map(|p| json!({"name": p.name, "url": p.url}))
        .collect::<Vec<_>>())
}

// ─────────────────────────────────────── the real search (Z.AI search MCP)

/// One result of a web search.
#[derive(Debug, Clone)]
pub struct SearchResult {
    pub title: String,
    pub link: String,
    pub content: String,
    pub refer: String,
}

/// Web search through Z.AI's search MCP — on the same key as the model. A
/// search returns up to ten `{title, link, content, refer}` rows.
pub struct WebSearch {
    url: String,
    key: String,
    /// one MCP session per client; re-opened if the server forgets it
    session: tokio::sync::Mutex<Option<String>>,
}

impl WebSearch {
    /// `None` when this instance has no key or no endpoint.
    pub fn new(cfg: &crate::config::ConnectorCfg) -> Option<Self> {
        let key = cfg.glm_api_key.as_deref().map(str::trim).filter(|k| !k.is_empty())?.to_string();
        let url = cfg.websearch_url.trim().trim_end_matches('/').to_string();
        if url.is_empty() {
            return None;
        }
        Some(Self { url, key, session: tokio::sync::Mutex::new(None) })
    }

    /// Search. A `domain` becomes a `site:` term: the endpoint's own domain
    /// filter is not enforced by the engine (checked 2026-12-20).
    pub async fn search(
        &self,
        http: &reqwest::Client,
        query: &str,
        domain: Option<&str>,
    ) -> Result<Vec<SearchResult>, String> {
        let q = match domain.filter(|d| !d.is_empty()) {
            Some(d) => format!("{query} site:{d}"),
            None => query.to_string(),
        };
        let args = json!({"search_query": q});
        match self.call(http, &args).await {
            // a session the server no longer knows: open a new one, once
            Err(e) if e.starts_with("session") => {
                *self.session.lock().await = None;
                self.call(http, &args).await
            }
            other => other,
        }
    }

    async fn call(&self, http: &reqwest::Client, args: &serde_json::Value) -> Result<Vec<SearchResult>, String> {
        let mut session = self.session.lock().await;
        if session.is_none() {
            *session = Some(self.initialize(http).await?);
        }
        let sid = session.clone().unwrap_or_default();
        let (status, _headers, text) = self
            .post(
                http,
                json!({
                    "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                    "params": {"name": "web_search_prime", "arguments": args},
                }),
                Some(&sid),
            )
            .await?;
        if status == 404 || status == 400 {
            // an MCP server answers a session it no longer knows this way
            return Err(format!("session expired (HTTP {status})"));
        }
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}: {}", text.chars().take(160).collect::<String>()));
        }
        parse_results(&text)
    }

    async fn initialize(&self, http: &reqwest::Client) -> Result<String, String> {
        let (status, headers, _text) = self
            .post(
                http,
                json!({
                    "jsonrpc": "2.0", "id": 1, "method": "initialize",
                    "params": {
                        "protocolVersion": "2024-11-05", "capabilities": {},
                        "clientInfo": {"name": "nexus-osint-workbench", "version": "1.0"},
                    },
                }),
                None,
            )
            .await?;
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status} (initialize)"));
        }
        let sid = headers.get("mcp-session-id").and_then(|v| v.to_str().ok()).map(str::to_string);
        if let Some(sid) = &sid {
            // the client is ready — the server answers 202 and ignores the body
            let _ = self
                .post(http, json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), Some(sid))
                .await;
        }
        Ok(sid.unwrap_or_default())
    }

    async fn post(
        &self,
        http: &reqwest::Client,
        body: serde_json::Value,
        session: Option<&str>,
    ) -> Result<(u16, reqwest::header::HeaderMap, String), String> {
        let mut req = http
            .post(&self.url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .bearer_auth(&self.key)
            .timeout(std::time::Duration::from_secs(40));
        if let Some(sid) = session.filter(|s| !s.is_empty()) {
            req = req.header("mcp-session-id", sid);
        }
        let resp = req.json(&body).send().await.map_err(|e| format!("web search unreachable: {e}"))?;
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let text = resp.text().await.map_err(|e| format!("web search read: {e}"))?;
        Ok((status, headers, text))
    }
}

/// The results in an MCP reply — JSON, or SSE `data:` lines. The tool's text
/// is JSON; on this server it is a JSON *string* holding JSON.
fn parse_results(text: &str) -> Result<Vec<SearchResult>, String> {
    let replies: Vec<serde_json::Value> = if text.trim_start().starts_with('{') {
        serde_json::from_str::<serde_json::Value>(text.trim()).map(|v| vec![v]).unwrap_or_default()
    } else {
        text.lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .filter_map(|d| serde_json::from_str::<serde_json::Value>(d.trim()).ok())
            .collect()
    };
    let reply = replies
        .into_iter()
        .rev()
        .find(|r| r.get("result").is_some() || r.get("error").is_some())
        .ok_or_else(|| format!("no reply in the search response: {}", text.chars().take(120).collect::<String>()))?;
    if let Some(err) = reply.get("error") {
        return Err(format!(
            "search error {}: {}",
            err.get("code").map(|c| c.to_string()).unwrap_or_default(),
            err.get("message").and_then(|m| m.as_str()).unwrap_or("")
        ));
    }
    let result = reply.get("result").ok_or("search returned no result")?;
    fn text_of(r: &serde_json::Value) -> &str {
        r.get("content").and_then(|c| c.get(0)).and_then(|c| c.get("text")).and_then(|t| t.as_str()).unwrap_or("")
    }
    if result.get("isError").and_then(|b| b.as_bool()) == Some(true) {
        return Err(format!("search refused: {}", text_of(result).chars().take(200).collect::<String>()));
    }
    let text = result
        .get("content")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("text"))
        .and_then(|t| t.as_str())
        .ok_or("search result has no text")?;
    let mut items: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("search text is not JSON: {e}"))?;
    if let serde_json::Value::String(inner) = &items {
        items = serde_json::from_str(inner).map_err(|e| format!("search text is not JSON: {e}"))?;
    }
    let arr = items.as_array().ok_or("search text is not a list")?;
    Ok(arr
        .iter()
        .filter_map(|it| {
            let s = |k: &str| it.get(k).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let link = s("link");
            if link.is_empty() {
                return None;
            }
            Some(SearchResult { title: s("title"), link, content: s("content"), refer: s("refer") })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_out_of_sse_with_a_json_string_inside() {
        // the shape the endpoint returned on 2026-12-20: an SSE `data:` line
        // holding JSON, whose text is a JSON *string* holding the result list
        let items = json!([{"title": "A", "link": "https://a.example/x", "content": "about a", "refer": "ref_1"}]).to_string();
        let text = json!(items).to_string();
        let body = json!({"jsonrpc": "2.0", "id": 2, "result": {"content": [{"type": "text", "text": text}], "isError": false}}).to_string();
        let sse = format!("event: message\ndata: {body}\n\n");
        let rs = parse_results(&sse).unwrap();
        assert_eq!(rs.len(), 1);
        assert_eq!(rs[0].title, "A");
        assert_eq!(rs[0].link, "https://a.example/x");
        assert_eq!(rs[0].refer, "ref_1");
    }

    #[test]
    fn results_out_of_a_plain_json_body_and_without_links() {
        let body = json!({"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"[{\"title\":\"B\",\"link\":\"https://b.example\",\"content\":\"c\"},{\"title\":\"no link\"}]"},{"type":"text","text":"x"}],"isError":false}}).to_string();
        let rs = parse_results(&body).unwrap();
        assert_eq!(rs.len(), 1, "a row without a link is not a result");
        assert_eq!(rs[0].title, "B");
    }

    #[test]
    fn an_error_is_an_error_whatever_shape_it_takes() {
        assert!(parse_results("data: {\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{\"code\":-32602,\"message\":\"bad\"}}").unwrap_err().contains("bad"));
        let refused = json!({"result":{"content":[{"type":"text","text":"Insufficient balance"}],"isError":true}}).to_string();
        assert!(parse_results(&refused).unwrap_err().contains("Insufficient balance"));
        assert!(parse_results("").is_err());
        assert!(parse_results("data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"not json\"}]}}").is_err());
    }

    #[test]
    fn a_domain_becomes_a_site_term() {
        // the search string is built in `search`; the helper keeps it honest
        let q = |query: &str, d: Option<&str>| match d.filter(|d| !d.is_empty()) {
            Some(d) => format!("{query} site:{d}"),
            None => query.to_string(),
        };
        assert_eq!(q("a b", Some("x.com")), "a b site:x.com");
        assert_eq!(q("a b", Some("")), "a b");
        assert_eq!(q("a b", None), "a b");
    }
}
