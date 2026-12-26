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
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub link: String,
    pub content: String,
    pub refer: String,
}

/// Why a search did not answer, as far as the provider said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// Busy — a momentary rate limit. Asked again a little later, it answers.
    Busy,
    /// Spent for good: a quota that resets at a date, or a key refused.
    Down,
    /// Anything else: a line that dropped, a reply that could not be read.
    Other,
}

/// Read the provider's reason. Measured on Z.AI's search, 2026-12-23…26: the
/// same `-429` carries `1302 Rate limit reached for requests` — seconds clear
/// it — and `1310 Weekly/Monthly Limit Exhausted. Your limit will reset at
/// <date>` — only that date clears it. The first is a pause, the second is
/// the run's answer; treating them alike (as this once did) blindfolded a
/// run for one hiccup.
pub fn classify(err: &str) -> Failure {
    let lower = err.to_lowercase();
    let spent = ["limit exhausted", "1310", "will reset at"].iter().any(|k| lower.contains(k));
    let refused = ["http 401", "http 403", "unauthorized", "invalid api key", "insufficient balance"]
        .iter()
        .any(|k| lower.contains(k));
    if spent || refused {
        return Failure::Down;
    }
    if ["429", "1302", "rate limit", "too many requests"].iter().any(|k| lower.contains(k)) {
        return Failure::Busy;
    }
    Failure::Other
}

/// Answers kept for the same query: when it was answered, and what it said.
type Kept = std::collections::HashMap<String, (std::time::SystemTime, Vec<SearchResult>)>;

/// Web search through Z.AI's search MCP — on the same key as the model. A
/// search returns up to ten `{title, link, content, refer}` rows.
///
/// A busy provider is asked again (twice, after a pause); an answer is kept
/// for a day and given again for the same query — the weekly quota is spent
/// on new questions, not on asking yesterday's twice.
pub struct WebSearch {
    url: String,
    key: String,
    /// one MCP session per client; re-opened if the server forgets it
    session: tokio::sync::Mutex<Option<String>>,
    retry: std::time::Duration,
    cache: tokio::sync::Mutex<Cache>,
}

#[derive(Default)]
struct Cache {
    ttl: std::time::Duration,
    /// kept answers, between restarts
    path: Option<std::path::PathBuf>,
    loaded: bool,
    entries: Kept,
}

impl WebSearch {
    /// `None` when this instance has no key or no endpoint.
    pub fn new(cfg: &crate::config::ConnectorCfg) -> Option<Self> {
        let key = cfg.glm_api_key.as_deref().map(str::trim).filter(|k| !k.is_empty())?.to_string();
        let url = cfg.websearch_url.trim().trim_end_matches('/').to_string();
        if url.is_empty() {
            return None;
        }
        Some(Self {
            url,
            key,
            session: tokio::sync::Mutex::new(None),
            retry: std::time::Duration::from_millis(cfg.websearch_retry_ms),
            cache: tokio::sync::Mutex::new(Cache {
                ttl: std::time::Duration::from_secs(cfg.websearch_cache_hours.saturating_mul(3600)),
                path: cfg.search_cache_path.clone(),
                ..Default::default()
            }),
        })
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
        let key = cache_key(&q);
        if let Some(kept) = self.cached(&key).await {
            return Ok(kept);
        }
        let args = json!({"search_query": q});
        let answer = match self.asked(http, &args).await {
            // a session the server no longer knows: open a new one, once
            Err(e) if e.starts_with("session") => {
                *self.session.lock().await = None;
                self.asked(http, &args).await
            }
            other => other,
        };
        if let Ok(results) = &answer {
            self.remember(&key, results).await;
        }
        answer
    }

    /// One search; a busy provider is asked again after a pause, then after
    /// a longer one. Three refusals in a row are the answer.
    async fn asked(&self, http: &reqwest::Client, args: &serde_json::Value) -> Result<Vec<SearchResult>, String> {
        let mut pause = self.retry;
        for attempt in 0..3 {
            match self.call(http, args).await {
                Err(e) if attempt < 2 && classify(&e) == Failure::Busy && !pause.is_zero() => {
                    tokio::time::sleep(pause).await;
                    pause = pause.saturating_mul(3);
                }
                other => return other,
            }
        }
        Err("search did not answer".into())
    }

    async fn cached(&self, key: &str) -> Option<Vec<SearchResult>> {
        let mut cache = self.cache.lock().await;
        cache.load();
        cache.get(key)
    }

    async fn remember(&self, key: &str, results: &[SearchResult]) {
        let mut cache = self.cache.lock().await;
        cache.load();
        cache.put(key, results);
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

/// Queries differing only in case or spacing are one question.
fn cache_key(q: &str) -> String {
    q.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// One kept answer, as written to disk.
#[derive(serde::Serialize, serde::Deserialize)]
struct Written {
    at: u64,
    results: Vec<SearchResult>,
}

impl Cache {
    /// Read the file once; answers older than the TTL are dropped.
    fn load(&mut self) {
        if self.loaded || self.ttl.is_zero() {
            return;
        }
        self.loaded = true;
        let Some(path) = &self.path else { return };
        let Ok(text) = std::fs::read_to_string(path) else { return };
        let Ok(written) = serde_json::from_str::<std::collections::HashMap<String, Written>>(&text) else { return };
        let now = std::time::SystemTime::now();
        self.entries = written
            .into_iter()
            .filter_map(|(q, w)| {
                let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(w.at);
                (now.duration_since(at).unwrap_or_default() < self.ttl).then_some((q, (at, w.results)))
            })
            .collect();
    }

    fn get(&self, key: &str) -> Option<Vec<SearchResult>> {
        if self.ttl.is_zero() {
            return None;
        }
        let (at, results) = self.entries.get(key)?;
        (std::time::SystemTime::now().duration_since(*at).unwrap_or_default() < self.ttl).then(|| results.clone())
    }

    fn put(&mut self, key: &str, results: &[SearchResult]) {
        if self.ttl.is_zero() {
            return;
        }
        self.entries.insert(key.to_string(), (std::time::SystemTime::now(), results.to_vec()));
        if self.entries.len() > 2000 {
            let mut newest: Vec<(String, (std::time::SystemTime, Vec<SearchResult>))> = self.entries.drain().collect();
            newest.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
            newest.truncate(1500);
            self.entries = newest.into_iter().collect();
        }
        if let Some(path) = &self.path {
            self.save(path);
        }
    }

    /// Written whole, to a sibling first — a half-written file is never read.
    fn save(&self, path: &std::path::Path) {
        let written: std::collections::HashMap<&str, Written> = self
            .entries
            .iter()
            .map(|(q, (at, results))| {
                (
                    q.as_str(),
                    Written { at: at.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0), results: results.clone() },
                )
            })
            .collect();
        let Ok(body) = serde_json::to_vec(&written) else { return };
        let sibling = path.with_extension("json.tmp");
        if std::fs::write(&sibling, body).is_ok() {
            let _ = std::fs::rename(&sibling, path);
        }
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

    /// The two refusals Z.AI's search gave in one week, in its own words.
    #[test]
    fn a_rate_limit_is_a_pause_and_a_spent_quota_is_final() {
        let busy = "search error -429: MCP error -429: {\"error\":{\"code\":\"1302\",\"message\":\"Rate limit reached for requests\"}}";
        let spent = "search error -429: MCP error -429: {\"error\":{\"code\":\"1310\",\"message\":\"Weekly/Monthly Limit Exhausted. Your limit will reset at 2026-12-26 00:06:39\"}}";
        assert_eq!(classify(busy), Failure::Busy);
        assert_eq!(classify(spent), Failure::Down, "the same -429, a different answer");
        assert_eq!(classify("HTTP 401"), Failure::Down);
        assert_eq!(classify("search refused: Insufficient balance"), Failure::Down);
        assert_eq!(classify("web search unreachable: connection reset"), Failure::Other);
        assert_eq!(classify("search text is not JSON"), Failure::Other);
    }

    #[test]
    fn a_query_is_one_question_however_it_is_spelled() {
        assert_eq!(cache_key("  Alexei   Brown "), "alexei brown");
        assert_ne!(cache_key("alexei brown site:github.com"), cache_key("alexei brown"));
    }

    const FOUND: &str = "[{\"title\":\"A\",\"link\":\"https://a.example/x\",\"content\":\"about a\",\"refer\":\"ref\"}]";

    fn error_body(code: u32, message: &str) -> String {
        json!({"jsonrpc": "2.0", "id": 2, "error": {"code": -429, "message": format!("MCP error -429: {{\"error\":{{\"code\":\"{code}\",\"message\":\"{message}\"}}}}")}}).to_string()
    }

    /// A local search endpoint: `initialize` is always answered; every search
    /// gets the next code in `script` (0 = a result, 1302 = busy, 1310 = spent).
    async fn serve(script: &'static [u32]) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://127.0.0.1:{}/mcp", listener.local_addr().unwrap().port());
        let taken = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = taken.clone();
        tokio::spawn(async move {
            let mut script = script.iter();
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut got = Vec::new();
                let mut buf = [0u8; 4096];
                while let Ok(Ok(n)) = tokio::time::timeout(std::time::Duration::from_millis(80), sock.read(&mut buf)).await {
                    if n == 0 {
                        break;
                    }
                    got.extend_from_slice(&buf[..n]);
                }
                let body = if String::from_utf8_lossy(&got).contains("initialize") {
                    "{}".to_string()
                } else {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    match script.next() {
                        Some(0) => json!({"jsonrpc": "2.0", "id": 2, "result": {"content": [{"type": "text", "text": FOUND}], "isError": false}}).to_string(),
                        Some(1310) => error_body(1310, "Weekly/Monthly Limit Exhausted. Your limit will reset at 2026-12-26 00:06:39"),
                        _ => error_body(1302, "Rate limit reached for requests"),
                    }
                };
                let reply = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                sock.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (url, taken)
    }

    fn client(url: String, retry_ms: u64, cache_hours: u64, path: Option<std::path::PathBuf>) -> WebSearch {
        WebSearch {
            url,
            key: "test-key".into(),
            session: tokio::sync::Mutex::new(None),
            retry: std::time::Duration::from_millis(retry_ms),
            cache: tokio::sync::Mutex::new(Cache {
                ttl: std::time::Duration::from_secs(cache_hours * 3600),
                path,
                loaded: false,
                entries: Default::default(),
            }),
        }
    }

    fn http() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    #[tokio::test]
    async fn a_busy_provider_is_asked_again() {
        let (url, taken) = serve(&[1302, 0]).await;
        let rs = client(url, 1, 0, None).search(&http(), "a name", None).await.unwrap();
        assert_eq!(rs.len(), 1);
        assert_eq!(taken.load(std::sync::atomic::Ordering::SeqCst), 2, "asked again");
    }

    #[tokio::test]
    async fn a_spent_quota_is_the_answer_once() {
        let (url, taken) = serve(&[1310, 0]).await;
        let err = client(url, 1, 0, None).search(&http(), "a name", None).await.unwrap_err();
        assert_eq!(classify(&err), Failure::Down, "{err}");
        assert_eq!(taken.load(std::sync::atomic::Ordering::SeqCst), 1, "not asked again");
    }

    #[tokio::test]
    async fn three_busy_answers_in_a_row_are_the_answer() {
        let (url, taken) = serve(&[1302, 1302, 1302, 0]).await;
        let err = client(url, 1, 0, None).search(&http(), "a name", None).await.unwrap_err();
        assert!(err.contains("1302"), "{err}");
        assert_eq!(taken.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn the_same_question_is_answered_from_memory_and_from_disk() {
        use std::sync::atomic::Ordering::SeqCst;
        let (url, taken) = serve(&[0]).await;
        let path = std::env::temp_dir().join(format!("websearch-cache-test-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let again = client(url.clone(), 0, 24, Some(path.clone()));
        for _ in 0..2 {
            assert_eq!(again.search(&http(), "Alexei Brown", None).await.unwrap().len(), 1);
        }
        assert_eq!(taken.load(SeqCst), 1, "the second ask was answered from memory");
        // a restart: the same answer, read back from the file
        let restarted = client(url, 0, 24, Some(path.clone()));
        assert_eq!(restarted.search(&http(), "  alexei   BROWN ", None).await.unwrap().len(), 1, "one question however spelled");
        assert_eq!(taken.load(SeqCst), 1);
        // an answer too old is not read back
        std::fs::write(&path, "{\"old question\":{\"at\":1,\"results\":[]}}").unwrap();
        let mut kept = Cache {
            ttl: std::time::Duration::from_secs(3600),
            path: Some(path.clone()),
            loaded: false,
            entries: Default::default(),
        };
        kept.load();
        assert!(kept.get("old question").is_none(), "written in 1970: dropped");
        let _ = std::fs::remove_file(&path);
        // and with no keeping, every ask is asked
        let (url2, taken2) = serve(&[0, 0]).await;
        let forgetful = client(url2, 0, 0, None);
        for _ in 0..2 {
            forgetful.search(&http(), "x", None).await.unwrap();
        }
        assert_eq!(taken2.load(SeqCst), 2);
    }
}
