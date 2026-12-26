//! Name search — find the usernames behind a person's name.
//!
//! Key-less sources: GitHub's full-name user search, and the actor-search
//! APIs of Bluesky and Mastodon (real JSON APIs — no bot check, no rate
//! wall); then web results — a real search engine where a model key is
//! configured, else the key-less scrapes (Brave, DuckDuckGo as fallback),
//! which most servers cannot use — parsed down to profile URLs on known
//! platforms. Each degrades on its own — a blocked
//! source is a note in the task log, never a failed investigation. Every hit
//! still has to prove it is the subject: the fuzzy sources (search APIs,
//! web) are filtered here on the display name, and the caller scores the rest.

use super::enrich::{
    github_auth, github_cached, github_gate, github_refused, github_remember, is_github, same_person_name, unescape,
};
use serde_json::Value;

#[derive(Debug, Clone)]
pub struct NameHit {
    pub platform: String,
    pub handle: String,
    pub display_name: Option<String>,
    pub avatar: Option<String>,
    pub source: &'static str,
    /// The profile's own address when the handle is not in the URL (Stack
    /// Exchange profiles are numbered; the slug is a display name).
    pub url: Option<String>,
}

impl NameHit {
    /// Worth sweeping as a username elsewhere? A numbered profile's slug is a
    /// display name, not a handle anybody reuses.
    pub fn swept(&self) -> bool {
        self.url.is_none()
    }
}

const UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const AGENT_UA: &str = "nexus-osint-workbench/1.0";

/// Site-restricted web queries beyond the broad one. GitHub is served by its
/// own API, so it is not repeated here.
const BRAVE_SITES: &[&str] = &["linkedin.com", "x.com", "reddit.com", "medium.com"];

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

/// → (hits, notes). Notes are source failures worth a task-log line.
pub async fn search(
    http: &reqwest::Client,
    cfg: &crate::config::ConnectorCfg,
    name: &str,
) -> (Vec<NameHit>, Vec<String>) {
    let mut out: Vec<NameHit> = Vec::new();
    let mut notes = Vec::new();
    github(http, name, &mut out, &mut notes).await;
    bluesky(http, name, &mut out, &mut notes).await;
    mastodon(http, name, &mut out, &mut notes).await;
    stackexchange(http, name, &mut out, &mut notes).await;
    codeberg(http, name, &mut out, &mut notes).await;
    web(http, cfg, name, &mut out, &mut notes).await;
    // strongest first: display name present, then by platform
    out.sort_by(|a, b| b.display_name.is_some().cmp(&a.display_name.is_some()).then_with(|| a.handle.cmp(&b.handle)));
    out.dedup_by(|a, b| a.platform == b.platform && a.handle.eq_ignore_ascii_case(&b.handle));
    out.truncate(25);
    (out, notes)
}

/// Stack Exchange's user search is key-less and matches the display name —
/// so only the name itself counts (`inname` is a substring match: "Torvalds"
/// also answers "Linus Torvalds Fan").
async fn stackexchange(http: &reqwest::Client, name: &str, out: &mut Vec<NameHit>, notes: &mut Vec<String>) {
    let url = format!(
        "https://api.stackexchange.com/2.3/users?inname={}&site=stackoverflow&pagesize=20",
        urlenc(name)
    );
    let v = match get_json(http, "stackexchange", "application/json", &url).await {
        Ok(v) => v,
        Err(e) => {
            notes.push(format!("stack exchange unavailable: {e}"));
            return;
        }
    };
    let mut found = 0;
    for it in v.get("items").and_then(|i| i.as_array()).into_iter().flatten() {
        let Some(display) = it.get("display_name").and_then(|d| d.as_str()).map(str::trim).filter(|d| !d.is_empty()) else { continue };
        // "Alexei Brown 42" is the name with a suffix
        let base = display.trim_end_matches(|c: char| c.is_ascii_digit() || c.is_whitespace());
        if !crate::connectors::enrich::looks_like_person(base) || !crate::connectors::enrich::same_person_name(base, name) {
            continue;
        }
        let Some(link) = http_str(it.get("link")) else { continue };
        let slug = link.trim_end_matches('/').rsplit('/').next().unwrap_or("");
        if slug.len() < 2 {
            continue;
        }
        out.push(NameHit {
            platform: "stackoverflow.com".into(),
            handle: slug.to_string(),
            display_name: Some(display.to_string()),
            avatar: http_str(it.get("profile_image")),
            source: "stackexchange",
            url: Some(link),
        });
        found += 1;
    }
    notes.push(format!("stack overflow: {found} user(s) with that display name"));
}

/// Codeberg (and any Forgejo host with the same API): search by full name.
async fn codeberg(http: &reqwest::Client, name: &str, out: &mut Vec<NameHit>, notes: &mut Vec<String>) {
    let url = format!("https://codeberg.org/api/v1/users/search?q={}&limit=20", urlenc(name));
    let v = match get_json(http, "codeberg", "application/json", &url).await {
        Ok(v) => v,
        Err(e) => {
            notes.push(format!("codeberg unavailable: {e}"));
            return;
        }
    };
    let mut found = 0;
    for u in v.get("data").and_then(|d| d.as_array()).into_iter().flatten() {
        let (Some(login), Some(full)) = (
            u.get("login").and_then(|l| l.as_str()).map(str::trim),
            u.get("full_name").and_then(|f| f.as_str()).map(str::trim).filter(|f| !f.is_empty()),
        ) else { continue };
        if login.is_empty() || !crate::connectors::enrich::looks_like_person(full) || !crate::connectors::enrich::same_person_name(full, name) {
            continue;
        }
        out.push(NameHit {
            platform: "codeberg.org".into(),
            handle: login.to_string(),
            display_name: Some(full.to_string()),
            avatar: http_str(u.get("avatar_url")),
            source: "codeberg",
            url: None,
        });
        found += 1;
    }
    notes.push(format!("codeberg: {found} user(s) with that name"));
}

/// Web results: Brave first; DuckDuckGo's HTML endpoint when Brave refuses
/// (it rate-limits non-browser clients fast — HTTP 429, or a bot-check page).
async fn web(
    http: &reqwest::Client,
    cfg: &crate::config::ConnectorCfg,
    name: &str,
    out: &mut Vec<NameHit>,
    notes: &mut Vec<String>,
) {
    // a model key brings a real search engine with it; the scrapes below
    // are the key-less fallback, which most servers cannot use (bot checks)
    if let Some(search) = super::websearch::WebSearch::new(cfg) {
        match prime(&search, http, name, out).await {
            Ok(n) => {
                notes.push(format!("web search: {n} profile result(s)"));
                return;
            }
            // "unavailable" is said only when the provider is spent for good
            // (a quota that resets at a date, a refused key): the LLM-led run
            // reads that word and stops asking. A rate limit was already asked
            // again inside the search and is reported as what it is.
            Err(e) if super::websearch::classify(&e) == super::websearch::Failure::Down => {
                notes.push(format!("web search unavailable: {e} — falling back to brave"))
            }
            Err(e) => notes.push(format!("web search did not answer: {e} — falling back to brave")),
        }
    }
    match brave(http, name, out).await {
        Ok(n) => {
            if n > 0 {
                notes.push(format!("brave: {n} profile result(s)"));
            }
        }
        Err(e) => {
            notes.push(format!("brave search unavailable: {e} — falling back to duckduckgo"));
            match ddg(http, name, out).await {
                Ok(n) if n > 0 => notes.push(format!("duckduckgo: {n} profile result(s)")),
                Ok(_) => {}
                Err(e2) => notes.push(format!("duckduckgo search unavailable: {e2}")),
            }
        }
    }
}

async fn get_json(http: &reqwest::Client, source: &str, accept: &str, url: &str) -> Result<Value, String> {
    if let Some(err) = github_gate(url) {
        return Err(err);
    }
    if let Some(v) = github_cached(url) {
        return Ok(v);
    }
    // Codeberg's WAF turns away a browser User-Agent it considers outdated —
    // and takes an honest agent name where it refuses "Chrome/131.0"
    let resp = github_auth(http.get(url), url)
        .header("user-agent", if source == "codeberg" { AGENT_UA } else { UA })
        .header("accept", accept)
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("{source} unreachable: {e}"))?;
    let status = resp.status();
    if status.as_u16() == 403 || status.as_u16() == 429 {
        if is_github(url) {
            let reset = resp.headers().get("x-ratelimit-reset").and_then(|v| v.to_str().ok());
            return Err(github_refused(reset));
        }
        // say what the service said — a refusal is not always a rate limit
        let said = resp.text().await.unwrap_or_default();
        let first = said.trim().lines().next().unwrap_or("").trim_start_matches('"').chars().take(120).collect::<String>();
        return Err(format!("{source} refused the request (HTTP {status}){}", if first.is_empty() { String::new() } else { format!(": {first}") }));
    }
    if !status.is_success() {
        return Err(format!("{source} HTTP {status}"));
    }
    let v = resp.json().await.map_err(|e| format!("{source} bad JSON: {e}"))?;
    github_remember(url, &v);
    Ok(v)
}

/// Bluesky's public actor search (`app.bsky.actor.searchActors`): fuzzy, so
/// only accounts whose display name is the subject's survive.
fn bluesky_hits(v: &Value, name: &str) -> Vec<NameHit> {
    v.get("actors")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|a| {
                    let handle = a.get("handle").and_then(|h| h.as_str())?;
                    let display = a.get("displayName").and_then(|d| d.as_str())?;
                    same_person_name(display, name).then(|| NameHit {
                        platform: "bsky.app".into(),
                        handle: handle.to_string(),
                        display_name: Some(display.to_string()),
                        avatar: http_str(a.get("avatar")),
                        source: "bluesky",
                        url: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Mastodon account search. Local accounts only (`acct` without a host):
/// they are the ones enrichment can read back.
fn mastodon_hits(v: &Value, name: &str) -> Vec<NameHit> {
    v.get("accounts")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|a| {
                    let acct = a.get("acct").and_then(|h| h.as_str())?;
                    if acct.contains('@') {
                        return None;
                    }
                    let display = a.get("display_name").and_then(|d| d.as_str())?;
                    same_person_name(display, name).then(|| NameHit {
                        platform: "mastodon.social".into(),
                        handle: acct.to_string(),
                        display_name: Some(display.to_string()),
                        avatar: http_str(a.get("avatar")),
                        source: "mastodon",
                        url: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn http_str(v: Option<&Value>) -> Option<String> {
    v.and_then(|x| x.as_str()).filter(|s| s.starts_with("http")).map(String::from)
}

async fn bluesky(http: &reqwest::Client, name: &str, out: &mut Vec<NameHit>, notes: &mut Vec<String>) {
    let url = format!("https://public.api.bsky.app/xrpc/app.bsky.actor.searchActors?q={}&limit=10", urlenc(name));
    match get_json(http, "bluesky", "application/json", &url).await {
        Ok(v) => {
            let hits = bluesky_hits(&v, name);
            notes.push(format!("bluesky: {} account(s) publishing that name", hits.len()));
            out.extend(hits);
        }
        Err(e) => notes.push(format!("bluesky search unavailable: {e}")),
    }
}

async fn mastodon(http: &reqwest::Client, name: &str, out: &mut Vec<NameHit>, notes: &mut Vec<String>) {
    let url = format!("https://mastodon.social/api/v2/search?q={}&type=accounts&limit=10", urlenc(name));
    match get_json(http, "mastodon", "application/json", &url).await {
        Ok(v) => {
            let hits = mastodon_hits(&v, name);
            notes.push(format!("mastodon: {} account(s) publishing that name", hits.len()));
            out.extend(hits);
        }
        Err(e) => notes.push(format!("mastodon search unavailable: {e}")),
    }
}

async fn get_text(http: &reqwest::Client, source: &str, url: &str) -> Result<String, String> {
    let resp = http
        .get(url)
        .header("user-agent", UA)
        .header("accept", "text/html")
        .header("accept-language", "en-US,en;q=0.9")
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("{source} unreachable: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("{source} HTTP {status}"));
    }
    resp.text().await.map_err(|e| format!("{source} read error: {e}"))
}

/// GitHub `search/users?q=<name> in:fullname` → logins whose display name
/// matches; the first few get a profile read so the display name is known.
async fn github(http: &reqwest::Client, name: &str, out: &mut Vec<NameHit>, notes: &mut Vec<String>) {
    let url = format!(
        "https://api.github.com/search/users?q={}&per_page=8",
        urlenc(&format!("{name} in:fullname"))
    );
    let v = match get_json(http, "github", "application/vnd.github+json", &url).await {
        Ok(v) => v,
        Err(e) => {
            notes.push(format!("github name search unavailable: {e}"));
            return;
        }
    };
    let items: Vec<(String, Option<String>)> = v
        .get("items")
        .and_then(|i| i.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|it| {
                    Some((
                        it.get("login").and_then(|l| l.as_str())?.to_string(),
                        it.get("avatar_url").and_then(|x| x.as_str()).map(String::from),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let found = items.len();
    for (i, (login, avatar)) in items.iter().enumerate() {
        let mut hit = NameHit {
            platform: "github.com".into(),
            handle: login.clone(),
            display_name: None,
            avatar: avatar.clone(),
            source: "github",
            url: None,
        };
        // display names cost one request each — verify the top few only
        if i < 4 {
            match get_json(http, "github", "application/vnd.github+json", &format!("https://api.github.com/users/{login}")).await {
                Ok(u) => {
                    if let Some(n) = u.get("name").and_then(|n| n.as_str()).map(str::trim).filter(|n| !n.is_empty()) {
                        hit.display_name = Some(n.to_string());
                    }
                }
                Err(e) => {
                    notes.push(format!("github profile read: {e}"));
                    if e.contains("rate limit reached") {
                        break;
                    }
                }
            }
        }
        out.push(hit);
    }
    notes.push(format!("github: {found} user(s) with that display name"));
}

/// Profile URLs among the results of a real search: the name in quotes,
/// then on the two sites a person's profile most often turns up. → number
/// of profile results, or why the search is unusable. The display name is
/// not known here — the profile read gives it, later.
async fn prime(
    search: &super::websearch::WebSearch,
    http: &reqwest::Client,
    name: &str,
    out: &mut Vec<NameHit>,
) -> Result<usize, String> {
    let quoted = format!("\"{name}\"");
    let mut seen = 0usize;
    for domain in [None, Some("linkedin.com"), Some("reddit.com")] {
        for r in search.search(http, &quoted, domain).await? {
            if let Some((platform, handle)) = profile_from_url(&r.link) {
                seen += 1;
                out.push(NameHit {
                    platform,
                    handle,
                    display_name: None,
                    avatar: None,
                    source: "web_search",
                    url: None,
                });
            }
        }
    }
    Ok(seen)
}

/// → number of profile results, or why the source is unusable.
async fn brave(http: &reqwest::Client, name: &str, out: &mut Vec<NameHit>) -> Result<usize, String> {
    let mut queries: Vec<String> = vec![format!("\"{name}\"")];
    for site in BRAVE_SITES {
        queries.push(format!("\"{name}\" site:{site}"));
    }
    let mut seen = 0usize;
    for q in &queries {
        let html = get_text(http, "brave", &format!("https://search.brave.com/search?q={}", urlenc(q))).await?;
        if !html.contains("data-type=\"web\"") {
            return Err("no parseable results (bot check?)".into());
        }
        for block in parse_brave(&html) {
            if let Some((platform, handle)) = profile_from_url(&block.url) {
                seen += 1;
                out.push(NameHit {
                    platform,
                    handle,
                    display_name: block.display,
                    avatar: None,
                    source: "brave",
                    url: None,
                });
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    }
    Ok(seen)
}

/// DuckDuckGo HTML endpoint — same queries, results wrapped in a redirect
/// link carrying the real URL in `uddg=`.
async fn ddg(http: &reqwest::Client, name: &str, out: &mut Vec<NameHit>) -> Result<usize, String> {
    let mut queries: Vec<String> = vec![format!("\"{name}\"")];
    for site in BRAVE_SITES {
        queries.push(format!("\"{name}\" site:{site}"));
    }
    let mut seen = 0usize;
    for q in &queries {
        let html = get_text(http, "duckduckgo", &format!("https://html.duckduckgo.com/html/?q={}", urlenc(q))).await?;
        if !html.contains("result__a") {
            return Err("no parseable results (bot check?)".into());
        }
        for block in parse_ddg(&html) {
            if let Some((platform, handle)) = profile_from_url(&block.url) {
                seen += 1;
                out.push(NameHit {
                    platform,
                    handle,
                    display_name: block.display,
                    avatar: None,
                    source: "duckduckgo",
                    url: None,
                });
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    }
    Ok(seen)
}

/// `<a class="result__a" href="//duckduckgo.com/l/?uddg=<url>&amp;rut=…">Title</a>`
fn parse_ddg(html: &str) -> Vec<BraveBlock> {
    static A: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static TAG: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static PAREN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let a = A.get_or_init(|| regex::Regex::new(r#"(?is)<a[^>]*class="result__a"[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#).unwrap());
    let tag = TAG.get_or_init(|| regex::Regex::new(r"(?s)<[^>]+>").unwrap());
    let paren = PAREN.get_or_init(|| regex::Regex::new(r"\(([^()]{2,60})\)").unwrap());

    let mut out = Vec::new();
    for cap in a.captures_iter(html) {
        let href = unescape(&cap[1]);
        let url = if let Some(i) = href.find("uddg=") {
            let rest = &href[i + 5..];
            let end = rest.find('&').unwrap_or(rest.len());
            percent_decode(&rest[..end])
        } else if href.starts_with("http") {
            href
        } else {
            continue;
        };
        let title_text = unescape(&tag.replace_all(&cap[2], ""));
        let display = paren
            .captures(&title_text)
            .map(|p| p[1].trim().to_string())
            .filter(|d| d.chars().count() >= 3);
        out.push(BraveBlock { url, display });
    }
    out
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Debug)]
struct BraveBlock {
    url: String,
    display: Option<String>,
}

/// One result block per `data-type="web"`: the `<cite>` carries host + path
/// pieces, the title carries `handle (Display Name) · Site` on profile pages.
fn parse_brave(html: &str) -> Vec<BraveBlock> {
    static TITLE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static CITE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static PAREN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let title = TITLE.get_or_init(|| regex::Regex::new(r#"(?is)class="title[^"]*"[^>]*title="([^"]*)""#).unwrap());
    let cite = CITE.get_or_init(|| regex::Regex::new(r"(?is)<cite[^>]*>(.*?)</cite>").unwrap());
    let paren = PAREN.get_or_init(|| regex::Regex::new(r"\(([^()]{2,60})\)").unwrap());

    let mut out = Vec::new();
    // each split chunk already ends where the next result block begins
    for chunk in html.split("data-type=\"web\"").skip(1) {
        let chunk = &chunk[..chunk.len().min(12_000)];
        let (Some(t), Some(c)) = (title.captures(chunk), cite.captures(chunk)) else {
            continue;
        };
        let Some(url) = cite_url(&c[1]) else { continue };
        let title_text = unescape(&t[1]);
        let display = paren
            .captures(&title_text)
            .map(|p| p[1].trim().to_string())
            .filter(|d| d.chars().count() >= 3);
        out.push(BraveBlock { url, display });
    }
    out
}

fn cite_url(cite_inner: &str) -> Option<String> {
    static COMMENT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static TAG: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let comment = COMMENT.get_or_init(|| regex::Regex::new(r"(?s)<!--.*?-->").unwrap());
    let tag = TAG.get_or_init(|| regex::Regex::new(r"(?s)<[^>]+>").unwrap());
    let text = unescape(&tag.replace_all(&comment.replace_all(cite_inner, ""), ""));
    let mut parts = text.split('›').map(|p| p.trim()).filter(|p| !p.is_empty());
    let first = parts.next()?.to_string();
    let base = if first.starts_with("http") { first } else { format!("https://{first}") };
    let path: Vec<&str> = parts.collect();
    Some(if path.is_empty() {
        base
    } else {
        format!("{}/{}", base.trim_end_matches('/'), path.join("/"))
    })
}

/// Canonical profile URL for a (platform, handle) pair we can name one for.
pub fn profile_url(platform: &str, handle: &str) -> Option<String> {
    let h = urlenc(handle);
    Some(match platform {
        "github.com" | "gitlab.com" | "bitbucket.org" | "codeberg.org" | "huggingface.co"
        | "keybase.io" | "x.com" | "twitter.com" | "instagram.com" | "pinterest.com" | "t.me"
        | "about.me" | "linktr.ee" | "behance.net" | "dribbble.com" | "trello.com"
        | "goodreads.com" | "patreon.com" | "gumroad.com" | "kaggle.com" | "soundcloud.com"
        | "vimeo.com" | "twitch.tv" | "dev.to" => format!("https://{platform}/{h}"),
        "youtube.com" => format!("https://www.youtube.com/@{h}"),
        "tiktok.com" => format!("https://www.tiktok.com/@{h}"),
        "medium.com" => format!("https://medium.com/@{h}"),
        "mastodon.social" => format!("https://mastodon.social/@{h}"),
        "reddit.com" => format!("https://www.reddit.com/user/{h}"),
        "docker.com" => format!("https://hub.docker.com/u/{h}"),
        "linkedin.com" => format!("https://www.linkedin.com/in/{h}"),
        "news.ycombinator.com" => format!("https://news.ycombinator.com/user?id={h}"),
        "facebook.com" => format!("https://www.facebook.com/{h}"),
        "bsky.app" => format!("https://bsky.app/profile/{h}"),
        _ => return None,
    })
}

/// Path segments that are site chrome, never a handle.
const RESERVED: &[&str] = &[
    "about", "explore", "search", "settings", "login", "signin", "register", "signup",
    "help", "api", "blog", "jobs", "terms", "privacy", "intent", "home", "messages",
    "notifications", "share", "watch", "hashtag", "p", "r", "i", "c", "v", "in", "user",
    "u", "people", "member", "id", "by", "profile", "channel", "playlists", "tag",
    "reel", "stories", "live", "news", "market", "groups", "pages", "photo", "video",
    "post", "status", "account", "developers", "docs", "support", "premium", "app",
    "download", "cdn", "media", "img", "images", "new", "edit", "create", "popular",
    "trending", "featured", "category", "categories", "company", "legal", "press",
];

/// Profile URL → (platform, handle) for known platforms; None for anything
/// else (articles, tag pages, site chrome).
pub fn profile_from_url(url: &str) -> Option<(String, String)> {
    let (host, path) = url.split("://").nth(1)?.split_once('/')?;
    let host = host.split(['?', '#']).next()?.to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    let raw_path = path.split('#').next().unwrap_or("");
    let path = raw_path.split('?').next().unwrap_or("");
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let first = *segs.first()?;
    fn at(s: &str) -> &str {
        s.strip_prefix('@').unwrap_or(s)
    }
    let pick = |i: usize| segs.get(i).copied();
    let (platform, h) = match host.as_str() {
        "github.com" | "gitlab.com" | "bitbucket.org" | "codeberg.org" | "huggingface.co"
        | "keybase.io" | "x.com" | "twitter.com" | "instagram.com" | "pinterest.com"
        | "t.me" | "telegram.me" | "about.me" | "linktr.ee" | "behance.net" | "dribbble.com"
        | "trello.com" | "goodreads.com" | "patreon.com" | "gumroad.com" | "kaggle.com"
        | "soundcloud.com" | "vimeo.com" | "twitch.tv" | "dev.to" => (host.as_str(), first),
        "youtube.com" | "m.youtube.com" if first.starts_with('@') => ("youtube.com", at(first)),
        "tiktok.com" if first.starts_with('@') => ("tiktok.com", at(first)),
        "medium.com" if first.starts_with('@') => ("medium.com", at(first)),
        "mastodon.social" if first.starts_with('@') => ("mastodon.social", at(first)),
        "replit.com" if first.starts_with('@') => ("replit.com", at(first)),
        "substack.com" if first.starts_with('@') => ("substack.com", at(first)),
        "reddit.com" | "old.reddit.com" if first == "user" => ("reddit.com", pick(1)?),
        "hub.docker.com" if first == "u" => ("docker.com", pick(1)?),
        // LinkedIn moves a profile to the viewer's country subdomain
        // (au.linkedin.com/in/…): the same profile, wherever it is shown
        "linkedin.com" if matches!(first, "in" | "mpt") => ("linkedin.com", pick(1)?),
        _ if host.ends_with(".linkedin.com") && matches!(first, "in" | "mpt") => ("linkedin.com", pick(1)?),
        "facebook.com" if first != "profile.php" && !first.contains('.') && first.len() >= 3 => {
            ("facebook.com", first)
        }
        "news.ycombinator.com" if raw_path.starts_with("user?id=") => {
            ("news.ycombinator.com", raw_path.strip_prefix("user?id=")?)
        }
        "chess.com" if first == "member" => ("chess.com", pick(1)?),
        "lichess.org" if first == "@" => ("lichess.org", pick(1)?),
        "steamcommunity.com" if first == "id" => ("steamcommunity.com", pick(1)?),
        "disqus.com" if first == "by" => ("disqus.com", pick(1)?),
        "flickr.com" if first == "people" => ("flickr.com", pick(1)?),
        "last.fm" if first == "user" => ("last.fm", pick(1)?),
        "bsky.app" if first == "profile" => ("bsky.app", pick(1)?),
        _ => return None,
    };
    let h = h.trim_end_matches(|c: char| c.is_whitespace() || ".,;:!?)]}'\"".contains(c)).to_string();
    let valid = (2..=64).contains(&h.len())
        && h.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        && !RESERVED.contains(&h.to_lowercase().as_str());
    valid.then(|| (platform.to_string(), h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_urls_on_known_platforms() {
        let cases = [
            ("https://github.com/alexbbrown", "github.com", "alexbbrown"),
            ("https://www.github.com/alexbbrown", "github.com", "alexbbrown"),
            ("https://x.com/janedoe/status/123", "x.com", "janedoe"),
            ("https://www.reddit.com/user/spez/", "reddit.com", "spez"),
            ("https://hub.docker.com/u/torvalds/", "docker.com", "torvalds"),
            ("https://www.youtube.com/@jfaros/about", "youtube.com", "jfaros"),
            ("https://www.linkedin.com/in/alexei-brown-1234", "linkedin.com", "alexei-brown-1234"),
            ("https://au.linkedin.com/in/rowan-vale", "linkedin.com", "rowan-vale"),
            ("https://uk.linkedin.com/in/janedoe/", "linkedin.com", "janedoe"),
            ("https://news.ycombinator.com/user?id=dang", "news.ycombinator.com", "dang"),
            ("https://t.me/durov", "t.me", "durov"),
        ];
        for (url, p, h) in cases {
            let got = profile_from_url(url);
            assert_eq!(got, Some((p.to_string(), h.to_string())), "{url}");
        }
    }

    #[test]
    fn non_profiles_rejected() {
        for url in [
            "https://github.com/about",
            "https://github.com/",
            "https://en.wikipedia.org/wiki/Linus_Torvalds",
            "https://www.facebook.com/profile.php?id=1000123",
            "https://x.com/search?q=t",
            "https://www.youtube.com/watch?v=abc",
            "https://blog.example.com/post/hello-world",
            "https://github.com/a", // 1-char handle: too noisy
            "https://au.linkedin.com/in/", // no handle
            "https://au.linkedin.com/company/qalarc/", // a company page, not a profile
            "https://au.linkedin.com/feed/",
        ] {
            assert!(profile_from_url(url).is_none(), "{url}");
        }
    }

    #[test]
    fn brave_cite_and_title_parse() {
        let html = r#"<div class="snippet svelte-x" data-pos="0" data-type="web" data-keynav="true">
            <a href="/go/v1/abc" class="svelte-14r"><div class="url-wrapper svelte-on"><cite class="snippet-url desktop svelte-on"><!--[0-->https://<!--]-->github.com <!--[-1--><!--]--><span class="text-ellipsis">› alexbbrown</span><!--]--><!----></cite> </div>
            <div class="title search-snippet-title line-clamp-1 svelte-14r" title="alexbbrown (Alex Brown) · GitHub">x</div></a>
            <div class="generic-snippet svelte-c">bio</div></div>
            <div class="snippet svelte-x" data-pos="1" data-type="web"><a href="/go/v1/def"><cite class="snippet-url"><!--[0-->https://<!--]-->www.nameberry.com <!--]--></cite><div class="title" title="Alexei - Name Meaning">x</div></a></div>"#;
        let blocks = parse_brave(html);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].url, "https://github.com/alexbbrown");
        assert_eq!(blocks[0].display.as_deref(), Some("Alex Brown"));
        assert_eq!(blocks[1].url, "https://www.nameberry.com");
        let hits: Vec<_> = blocks.iter().filter_map(|b| profile_from_url(&b.url)).collect();
        assert_eq!(hits, vec![("github.com".to_string(), "alexbbrown".to_string())]);
    }

    #[test]
    fn url_encoding_keeps_reserved() {
        assert_eq!(urlenc("Alexei Brown in:fullname"), "Alexei%20Brown%20in%3Afullname");
        assert_eq!(urlenc("\"a&b\""), "%22a%26b%22");
    }

    #[test]
    fn duckduckgo_results_unwrap_to_profile_urls() {
        let html = r#"<div class="result results_links results_links_deep web-result">
          <div class="links_main links_deep result__body">
            <h2 class="result__title">
              <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.linkedin.com%2Fin%2Fbrendaneich&amp;rut=4a1b">Brendan Eich - LinkedIn</a>
            </h2>
            <a class="result__a" href="https://github.com/brendaneich">brendaneich (Brendan Eich) · GitHub</a>
            <a class="result__a" href="https://brave.com/about/">About Brave</a>
          </div></div>"#;
        let blocks = parse_ddg(html);
        assert_eq!(blocks.len(), 3, "{blocks:?}");
        assert_eq!(blocks[0].url, "https://www.linkedin.com/in/brendaneich");
        assert_eq!(blocks[1].url, "https://github.com/brendaneich");
        assert_eq!(blocks[1].display.as_deref(), Some("Brendan Eich"));
        let profiles: Vec<_> = blocks.iter().filter_map(|b| profile_from_url(&b.url)).collect();
        assert_eq!(profiles.len(), 2, "site chrome is not a profile: {profiles:?}");
        assert_eq!(percent_decode("%22Brendan%20Eich%22%20in%3Afullname"), "\"Brendan Eich\" in:fullname");
        assert_eq!(percent_decode("100%"), "100%");
    }

    #[test]
    fn actor_search_keeps_only_the_subjects_name() {
        let bsky: Value = serde_json::json!({"actors": [
            {"handle": "sindresorhus.bsky.social", "displayName": "Sindre Sorhus", "avatar": "https://cdn.bsky.app/a.jpg"},
            {"handle": "sindre.bsky.social", "displayName": "Sindre Amandus"},
            {"handle": "noname.bsky.social"},
        ]});
        let hits = bluesky_hits(&bsky, "Sindre Sorhus");
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!((hits[0].platform.as_str(), hits[0].handle.as_str()), ("bsky.app", "sindresorhus.bsky.social"));
        assert_eq!(hits[0].avatar.as_deref(), Some("https://cdn.bsky.app/a.jpg"));

        let masto: Value = serde_json::json!({"accounts": [
            {"acct": "sindresorhus", "display_name": "Sindre Sorhus", "avatar": "https://files.mastodon.social/a.png"},
            {"acct": "sindresorhus@robot.villas", "display_name": "Sindre Sorhus"},
            {"acct": "sindreaw", "display_name": "Sindre Amandus"},
        ]});
        let hits = mastodon_hits(&masto, "Sindre Sorhus");
        assert_eq!(hits.len(), 1, "remote and differently-named accounts stay out: {hits:?}");
        assert_eq!((hits[0].platform.as_str(), hits[0].handle.as_str()), ("mastodon.social", "sindresorhus"));
        assert!(bluesky_hits(&serde_json::json!({}), "x").is_empty());
    }
}
