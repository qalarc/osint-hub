//! Profile enrichment — pull the person behind a handle.
//!
//! The major platforms expose key-less profile APIs that return a display
//! name, an avatar, and (on GitHub / Keybase) accounts provably linked to the
//! same person. That is what lets a handle be *linked* to an actual name, and
//! a name to its other usernames. Everything here is best-effort: a blocked
//! or missing endpoint is an Err the caller logs and skips.

use nexus_core::Store;
use serde_json::{json, Value};

#[derive(Debug, Clone, Default)]
pub struct Enriched {
    pub platform: String,
    pub handle: String,
    pub url: String,
    pub display_name: Option<String>,
    pub avatar: Option<String>,
    pub bio: Option<String>,
    pub location: Option<String>,
    /// (platform, handle) pairs the profile itself vouches for.
    pub linked: Vec<(String, String)>,
    /// A personal site the profile points at (GitHub `blog`, an h-card url).
    pub website: Option<String>,
    /// An employer, as written on the profile.
    pub company: Option<String>,
    /// An e-mail the profile publishes.
    pub email: Option<String>,
    /// The account is an organisation's, not a person's (GitHub `type`).
    pub is_org: bool,
}

const UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(12);

/// How much a platform's profile API can say beyond a name: a website, an
/// employer, linked accounts. Ties are broken by the hub's confidence.
pub fn priority(platform: &str) -> u8 {
    match platform {
        "github.com" => 3,
        "gitlab.com" | "codeberg.org" | "keybase.io" => 2,
        "linkedin.com" | "facebook.com" => 2,
        _ if supports(platform) => 1,
        _ => 0,
    }
}

/// Platforms with a key-less profile API, by reg_domain host.
pub fn supports(platform: &str) -> bool {
    matches!(
        platform,
        "github.com"
            | "gitlab.com"
            | "keybase.io"
            | "huggingface.co"
            | "docker.com"
            | "t.me"
            | "telegram.me"
            | "mastodon.social"
            | "bsky.app"
            | "codeberg.org"
    )
}

/// Platforms with no profile API: the browser reader reads them instead,
/// as a visitor, when it is on.
pub fn read_by_browser(platform: &str) -> bool {
    matches!(platform, "linkedin.com" | "facebook.com")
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

/// Optional GitHub token (`GITHUB_TOKEN`, or `GH_TOKEN`). The key-less API
/// allows 60 core + 10 search requests an hour per IP — one deep investigation
/// outgrows that, and profile reads start answering 403.
pub(crate) fn github_token() -> Option<&'static str> {
    static TOKEN: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    TOKEN
        .get_or_init(|| {
            std::env::var("GITHUB_TOKEN")
                .or_else(|_| std::env::var("GH_TOKEN"))
                .ok()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
        })
        .as_deref()
}

/// The request with the token added — to api.github.com only, never elsewhere.
pub(crate) fn github_auth(rb: reqwest::RequestBuilder, url: &str) -> reqwest::RequestBuilder {
    match github_token() {
        Some(t) if url.starts_with("https://api.github.com/") => rb.bearer_auth(t),
        _ => rb,
    }
}

/// Task-log wording for a GitHub refusal: say what the operator can do.
pub(crate) fn github_limit_note() -> &'static str {
    if github_token().is_some() {
        " (token rate limit — retry later)"
    } else {
        " (key-less quota is 60/hour — set GITHUB_TOKEN for 5,000/hour)"
    }
}

/// Once GitHub has refused for quota, stop asking until its window resets —
/// one clear log line instead of a failed request per profile.
fn github_pause() -> &'static std::sync::Mutex<Option<std::time::Instant>> {
    static PAUSE: std::sync::OnceLock<std::sync::Mutex<Option<std::time::Instant>>> = std::sync::OnceLock::new();
    PAUSE.get_or_init(|| std::sync::Mutex::new(None))
}

pub(crate) fn is_github(url: &str) -> bool {
    url.starts_with("https://api.github.com/")
}

/// `Some(err)` when GitHub is paused and `url` points at it — return that.
pub(crate) fn github_gate(url: &str) -> Option<String> {
    if !is_github(url) {
        return None;
    }
    let paused = github_pause().lock().ok().and_then(|p| *p).is_some_and(|t| std::time::Instant::now() < t);
    paused.then(|| format!("GitHub rate limit reached{}", github_limit_note()))
}

/// Record a 403/429 from GitHub and build the error line. `reset` is its
/// `x-ratelimit-reset` header (unix seconds) when sent; without it, 5 min.
pub(crate) fn github_refused(reset: Option<&str>) -> String {
    let now = std::time::SystemTime::now();
    let wait = reset
        .and_then(|r| r.parse::<u64>().ok())
        .map(|secs| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
        .and_then(|t| t.duration_since(now).ok())
        .unwrap_or(std::time::Duration::from_secs(300))
        .min(std::time::Duration::from_secs(3600));
    if let Ok(mut p) = github_pause().lock() {
        *p = Some(std::time::Instant::now() + wait);
    }
    format!("GitHub rate limit reached{}", github_limit_note())
}

/// GitHub answers, kept for most of an hour. The name search reads a profile
/// to verify a display name and the enrichment step reads the same one again
/// a minute later — two of a budget of 60.
fn github_cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, Value)>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, Value)>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

pub(crate) fn github_cached(url: &str) -> Option<Value> {
    if !is_github(url) {
        return None;
    }
    let map = github_cache().lock().ok()?;
    let (at, v) = map.get(url)?;
    (at.elapsed() < std::time::Duration::from_secs(50 * 60)).then(|| v.clone())
}

pub(crate) fn github_remember(url: &str, v: &Value) {
    if !is_github(url) {
        return;
    }
    if let Ok(mut map) = github_cache().lock() {
        if map.len() > 500 {
            map.clear();
        }
        map.insert(url.to_string(), (std::time::Instant::now(), v.clone()));
    }
}

async fn get_json(http: &reqwest::Client, url: &str) -> Result<Value, String> {
    if let Some(err) = github_gate(url) {
        return Err(err);
    }
    if let Some(v) = github_cached(url) {
        return Ok(v);
    }
    let resp = github_auth(http.get(url), url)
        .header("user-agent", UA)
        .header("accept", if is_github(url) { "application/vnd.github+json" } else { "application/json" })
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("{} unreachable: {e}", host_label(url)))?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err("no such profile (404)".into());
    }
    if is_github(url) && (status.as_u16() == 403 || status.as_u16() == 429) {
        let reset = resp.headers().get("x-ratelimit-reset").and_then(|v| v.to_str().ok());
        return Err(github_refused(reset));
    }
    if !status.is_success() {
        return Err(format!("{} HTTP {}", host_label(url), status));
    }
    let v = resp.json().await.map_err(|e| format!("{} bad JSON: {e}", host_label(url)))?;
    github_remember(url, &v);
    Ok(v)
}

/// How long to wait before asking again after a failure that reads as passing.
const PASSING_PAUSE: std::time::Duration = std::time::Duration::from_secs(3);

/// `get_json`, asked once more when the failure reads as passing — a
/// connection that did not complete, a 5xx, a body cut short. A refusal for
/// quota is not passing: the pause it starts is its answer, and asking again
/// would spend a request to learn the same thing.
async fn get_json_twice(http: &reqwest::Client, url: &str, pause: std::time::Duration) -> Result<Value, String> {
    let first = match get_json(http, url).await {
        Ok(v) => return Ok(v),
        Err(e) => e,
    };
    if !is_passing(&first) {
        return Err(first);
    }
    tokio::time::sleep(pause).await;
    get_json(http, url).await.map_err(|again| format!("{first}; asked again: {again}"))
}

fn is_passing(err: &str) -> bool {
    err.contains("unreachable") || err.contains("HTTP 5") || err.contains("bad JSON")
}

async fn get_text(http: &reqwest::Client, url: &str) -> Result<String, String> {
    let resp = http
        .get(url)
        .header("user-agent", UA)
        .header("accept", "text/html")
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("{} unreachable: {e}", host_label(url)))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("{} HTTP {}", host_label(url), status));
    }
    resp.text().await.map_err(|e| format!("{} read error: {e}", host_label(url)))
}

fn host_label(url: &str) -> &str {
    let rest = url.split("://").nth(1).unwrap_or(url);
    rest.split('/').next().unwrap_or(url)
}

fn jstr<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty())
}

/// Display names arrive padded, full of shortcode emoji, or as a handle echo.
fn clean_display(raw: &str, handle: &str) -> Option<String> {
    let stripped: String = strip_shortcodes(raw)
        .split_whitespace()
        .collect::<Vec<&str>>()
        .join(" ");
    if stripped.is_empty() || stripped.eq_ignore_ascii_case(handle) || stripped.starts_with('@') {
        return None;
    }
    Some(stripped)
}

/// Fetch the public profile of `handle` on `platform` (a reg_domain host).
pub async fn profile(http: &reqwest::Client, platform: &str, handle: &str) -> Result<Enriched, String> {
    profile_with(http, platform, handle, None, None).await
}

/// As `profile`, and with what the browser reader adds: LinkedIn and Facebook
/// state a profile to a visitor, in the page's own metadata.
pub async fn profile_with(
    http: &reqwest::Client,
    platform: &str,
    handle: &str,
    url: Option<&str>,
    browser: Option<&crate::connectors::browser::BrowserCfg>,
) -> Result<Enriched, String> {
    if read_by_browser(platform) {
        let (Some(browser), true) = (browser, browser.is_some_and(|b| b.enabled)) else {
            return Err(String::from("no profile API: it takes the browser reader, which is off"));
        };
        return via_browser(browser, platform, handle, url).await;
    }
    let h = urlenc(handle);
    match platform {
        "github.com" => {
            let v = get_json(http, &format!("https://api.github.com/users/{h}")).await?;
            let mut e = Enriched {
                platform: platform.into(),
                handle: handle.into(),
                url: jstr(&v, "html_url").unwrap_or(&format!("https://github.com/{handle}")).to_string(),
                display_name: jstr(&v, "name").and_then(|n| clean_display(n, handle)),
                avatar: jstr(&v, "avatar_url").map(String::from),
                bio: jstr(&v, "bio").map(String::from),
                location: jstr(&v, "location").map(String::from),
                // a bare domain in `blog` is still a site
                website: jstr(&v, "blog").map(|b| if b.contains("://") { b.to_string() } else { format!("https://{b}") }),
                company: jstr(&v, "company").map(String::from),
                email: jstr(&v, "email").map(String::from),
                is_org: v.get("type").and_then(Value::as_str) == Some("Organization"),
                linked: Vec::new(),
            };
            if let Some(tw) = jstr(&v, "twitter_username") {
                e.linked.push(("x.com".into(), tw.to_string()));
            }
            // the accounts GitHub shows as linked on the profile
            if let Ok(list) = get_json(http, &format!("https://api.github.com/users/{h}/social_accounts")).await {
                if let Some(items) = list.as_array() {
                    for it in items {
                        if let Some(u) = jstr(it, "url") {
                            if let Some((p, other)) = crate::connectors::namesearch::profile_from_url(u) {
                                if !e.linked.iter().any(|(lp, lh)| *lp == p && lh.eq_ignore_ascii_case(&other)) {
                                    e.linked.push((p, other));
                                }
                            }
                        }
                    }
                }
            }
            Ok(e)
        }
        "codeberg.org" => {
            let v = get_json(http, &format!("https://codeberg.org/api/v1/users/{h}")).await?;
            Ok(Enriched {
                platform: platform.into(),
                handle: handle.into(),
                url: format!("https://codeberg.org/{handle}"),
                display_name: jstr(&v, "full_name").and_then(|n| clean_display(n, handle)),
                avatar: jstr(&v, "avatar_url").map(String::from),
                website: jstr(&v, "website").map(String::from),
                location: jstr(&v, "location").map(String::from),
                ..Default::default()
            })
        }
        "gitlab.com" => {
            let v = get_json(http, &format!("https://gitlab.com/api/v4/users?username={h}")).await?;
            let u = v
                .as_array()
                .and_then(|a| a.first())
                .ok_or_else(|| "no such profile".to_string())?;
            Ok(Enriched {
                platform: platform.into(),
                handle: handle.into(),
                url: format!("https://gitlab.com/{handle}"),
                display_name: jstr(u, "name").and_then(|n| clean_display(n, handle)),
                avatar: jstr(u, "avatar_url").map(String::from),
                bio: jstr(u, "bio").map(String::from),
                location: jstr(u, "location").map(String::from),
                website: jstr(u, "website_url").map(String::from),
                linked: Vec::new(),
                ..Default::default()
            })
        }
        "keybase.io" => {
            let v = get_json(http, &format!("https://keybase.io/_/api/1.0/user/lookup.json?usernames={h}")).await?;
            let them = v
                .get("them")
                .and_then(|t| t.as_array())
                .and_then(|a| a.first())
                .filter(|t| !t.is_null())
                .ok_or_else(|| "no such profile".to_string())?;
            let mut e = Enriched {
                platform: platform.into(),
                handle: handle.into(),
                url: format!("https://keybase.io/{handle}"),
                display_name: them
                    .pointer("/basics/fullname")
                    .and_then(|n| n.as_str())
                    .and_then(|n| clean_display(n, handle)),
                avatar: them
                    .pointer("/pictures/primary/url")
                    .and_then(|a| a.as_str())
                    .map(String::from),
                ..Default::default()
            };
            if let Some(proofs) = them.get("proofs").and_then(|p| p.as_array()) {
                for p in proofs {
                    let (Some(provider), Some(nametag)) = (
                        p.get("provider_name").and_then(|x| x.as_str()),
                        p.get("nametag").and_then(|x| x.as_str()),
                    ) else {
                        continue;
                    };
                    if p.get("state").and_then(|s| s.as_i64()) == Some(0) {
                        continue; // proof not verified
                    }
                    if let Some(platform) = provider_platform(provider) {
                        e.linked.push((platform.to_string(), nametag.to_string()));
                    }
                }
            }
            Ok(e)
        }
        "huggingface.co" => {
            let v = get_json(http, &format!("https://huggingface.co/api/users/{h}/overview")).await?;
            Ok(Enriched {
                platform: platform.into(),
                handle: handle.into(),
                url: format!("https://huggingface.co/{handle}"),
                display_name: jstr(&v, "fullname").and_then(|n| clean_display(n, handle)),
                avatar: jstr(&v, "avatarUrl").map(|a| {
                    if a.starts_with("http") { a.to_string() } else { format!("https://huggingface.co{a}") }
                }),
                ..Default::default()
            })
        }
        "docker.com" => {
            let v = get_json(http, &format!("https://hub.docker.com/v2/users/{h}/")).await?;
            Ok(Enriched {
                platform: platform.into(),
                handle: handle.into(),
                url: format!("https://hub.docker.com/u/{handle}"),
                display_name: jstr(&v, "full_name").and_then(|n| clean_display(n, handle)),
                avatar: jstr(&v, "gravatar_url").map(String::from),
                location: jstr(&v, "location").map(String::from),
                bio: jstr(&v, "company").map(String::from),
                ..Default::default()
            })
        }
        "t.me" | "telegram.me" => {
            let html = get_text(http, &format!("https://t.me/{h}")).await?;
            let meta = |prop: &str| -> Option<String> {
                static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
                let re = RE.get_or_init(|| {
                    regex::Regex::new(r#"(?is)<meta\s+(?:property|name)\s*=\s*"([^"]+)"\s+content\s*=\s*"([^"]*)""#).unwrap()
                });
                re.captures(&html)
                    .filter(|c| c[1].eq_ignore_ascii_case(prop))
                    .map(|c| unescape(&c[2]))
            };
            let title = meta("og:title");
            Ok(Enriched {
                platform: "t.me".into(),
                handle: handle.into(),
                url: format!("https://t.me/{handle}"),
                display_name: title
                    .as_deref()
                    .and_then(|t| clean_display(t.trim_end_matches(" (comments)"), handle)),
                avatar: meta("og:image"),
                ..Default::default()
            })
        }
        "mastodon.social" => {
            let v = get_json(http, &format!("https://mastodon.social/api/v1/accounts/lookup?acct={h}")).await?;
            Ok(Enriched {
                platform: platform.into(),
                handle: handle.into(),
                url: jstr(&v, "url").unwrap_or(&format!("https://mastodon.social/@{handle}")).to_string(),
                display_name: jstr(&v, "display_name").and_then(|n| clean_display(&strip_shortcodes(n), handle)),
                avatar: jstr(&v, "avatar").filter(|a| !a.ends_with("missing.png")).map(String::from),
                ..Default::default()
            })
        }
        "bsky.app" => {
            let v = get_json(http, &format!("https://public.api.bsky.app/xrpc/app.bsky.actor.getProfile?actor={h}")).await?;
            Ok(Enriched {
                platform: platform.into(),
                handle: handle.into(),
                url: format!("https://bsky.app/profile/{handle}"),
                display_name: jstr(&v, "displayName").and_then(|n| clean_display(n, handle)),
                avatar: jstr(&v, "avatar").map(String::from),
                bio: jstr(&v, "description").map(String::from),
                ..Default::default()
            })
        }
        other => Err(format!("no profile API for {other}")),
    }
}

/// Who commits under this e-mail: (GitHub login, name typed on the commits).
///
/// Git history keeps the address on every commit; GitHub's commit search reads
/// it back — the one key-less route from an e-mail to a GitHub account and the
/// name written next to it. Commits whose author has no GitHub account are
/// skipped. `total_count` is not read: unqualified it is an estimate in the
/// hundreds of millions whatever the address.
async fn via_browser(
    browser: &crate::connectors::browser::BrowserCfg,
    platform: &str,
    handle: &str,
    url: Option<&str>,
) -> Result<Enriched, String> {
    let path = if platform == "linkedin.com" { "/in/" } else { "/" };
    let url = url
        .filter(|u| u.starts_with("https://"))
        .map(str::to_string)
        .unwrap_or_else(|| format!("https://www.{platform}{path}{handle}"));
    let page = crate::connectors::browser::read(browser, &url).await.map_err(|e| e.to_string())?;
    let f = crate::connectors::browser::facts(platform, &page.url, &page.html);
    Ok(Enriched {
        platform: platform.into(),
        handle: handle.into(),
        url: page.url,
        display_name: f.name,
        avatar: f.photo,
        bio: f.about.or(f.headline),
        location: f.location,
        company: f.company,
        is_org: f.is_org,
        ..Default::default()
    })
}

pub async fn commit_authors(http: &reqwest::Client, email: &str) -> Result<Vec<(String, Option<String>)>, String> {
    let url = format!("https://api.github.com/search/commits?q=author-email:{}&per_page=30", urlenc(email));
    let v = get_json_twice(http, &url, PASSING_PAUSE).await?;
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    for it in v.get("items").and_then(|i| i.as_array()).into_iter().flatten() {
        let Some(login) = it.pointer("/author/login").and_then(|l| l.as_str()) else { continue };
        let name = it.pointer("/commit/author/name").and_then(|n| n.as_str()).map(String::from);
        if !out.iter().any(|(l, _)| l.eq_ignore_ascii_case(login)) {
            out.push((login.to_string(), name));
        }
    }
    Ok(out)
}

fn provider_platform(provider: &str) -> Option<&'static str> {
    match provider {
        "github" => Some("github.com"),
        "twitter" => Some("x.com"),
        "reddit" => Some("reddit.com"),
        "hackernews" => Some("news.ycombinator.com"),
        "telegram" => Some("t.me"),
        "mastodon" => Some("mastodon.social"),
        "gitlab" => Some("gitlab.com"),
        "docker" => Some("docker.com"),
        "hackernews_" => Some("news.ycombinator.com"),
        _ => None,
    }
}

/// `:smile:` shortcode remnants and HTML tags from Mastodon-style names.
fn strip_shortcodes(s: &str) -> String {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"<[^>]+>|:[a-z0-9_+-]+:").unwrap());
    re.replace_all(s, " ").to_string()
}

pub fn unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
}

/// "Alexei Brown" → tokens of ≥2 alphanumeric chars, lowercase.
pub fn name_tokens(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_alphanumeric())
        .filter(|p| p.chars().count() >= 2)
        .map(|p| p.to_lowercase())
        .collect()
}

const ORG_WORDS: &[&str] = &[
    "inc", "ltd", "llc", "gmbh", "team", "studio", "labs", "lab", "community", "blog",
    "news", "official", "group", "project", "foundation", "association", "school",
    "university", "college", "company", "agency", "media", "games", "software",
    "digital", "design", "solutions", "consulting", "services", "enterprise", "systems",
    "technologies", "tech", "academy", "institute", "department", "ministry", "council",
];

/// Does `display` read as a person's name (2–4 letter-ish tokens, not an org)?
pub fn looks_like_person(display: &str) -> bool {
    let tokens = name_tokens(display);
    if !(2..=4).contains(&tokens.len()) {
        return false;
    }
    if tokens.iter().any(|t| ORG_WORDS.contains(&t.as_str())) {
        return false;
    }
    display.chars().filter(|c| c.is_alphabetic()).count() >= 4
}

/// Written initials of a name: "A. Brown" → ['a'].
fn initials_of(name: &str) -> Vec<char> {
    name.split(|c: char| !c.is_alphanumeric())
        .filter(|p| p.chars().count() == 1)
        .filter_map(|p| p.chars().next())
        .filter(|c| c.is_ascii_alphabetic())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Do two personal names refer to the same person (same token multiset,
/// ignoring middle initials)? "Alexei Brown" ~ "A. Brown" ~ "Alexei B Brown".
pub fn same_person_name(a: &str, b: &str) -> bool {
    let (ta, tb) = (name_tokens(a), name_tokens(b));
    if ta.is_empty() || tb.is_empty() {
        return false;
    }
    let full: Vec<&String> = ta.iter().filter(|t| t.chars().count() > 1).collect();
    let other: Vec<&String> = tb.iter().filter(|t| t.chars().count() > 1).collect();
    if full.is_empty() || other.is_empty() {
        return false;
    }
    // a written initial must agree when both names carry one ("A Brown" ≠ "B Brown")
    let (ia, ib) = (initials_of(a), initials_of(b));
    if !ia.is_empty() && !ib.is_empty() && ia != ib {
        return false;
    }
    full.iter().all(|t| other.contains(t)) || other.iter().all(|t| full.contains(t))
}

/// Store an enriched profile on a social_profile entity + note its source.
pub fn attach(store: &Store, profile_id: &str, e: &Enriched) -> Result<(), String> {
    let Some(mut ent) = store.get_entity(profile_id).map_err(|x| x.to_string())? else {
        return Ok(());
    };
    let Some(obj) = ent.data.as_object_mut() else {
        return Ok(());
    };
    if let Some(n) = &e.display_name {
        obj.insert("display_name".into(), json!(n));
    }
    if let Some(a) = &e.avatar {
        obj.insert("avatar".into(), json!(a));
    }
    if let Some(b) = &e.bio {
        obj.insert("bio".into(), json!(b.chars().take(280).collect::<String>()));
    }
    if let Some(l) = &e.location {
        obj.insert("location".into(), json!(l));
    }
    if let Some(w) = &e.website {
        obj.insert("website".into(), json!(w));
    }
    if let Some(c) = &e.company {
        obj.insert("company".into(), json!(c));
    }
    if let Some(m) = &e.email {
        obj.insert("email".into(), json!(m));
    }
    if e.is_org {
        obj.insert("org".into(), json!(true));
    }
    if !e.linked.is_empty() {
        obj.insert(
            "linked".into(),
            json!(e.linked.iter().map(|(p, h)| json!({"platform": p, "handle": h})).collect::<Vec<_>>()),
        );
    }
    obj.insert("enriched".into(), json!(nexus_core::now_iso()));
    let _ = store.update_entity(profile_id, nexus_core::EntityPatch {
        label: None, data: Some(ent.data.clone()), pinned: None, confidence: None,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_name_cleanup() {
        assert_eq!(clean_display("  Alexei   Brown ", "abrown").as_deref(), Some("Alexei Brown"));
        assert_eq!(clean_display("abrown", "abrown"), None, "handle echo is not a name");
        assert_eq!(clean_display("", "x"), None);
        assert_eq!(clean_display(":fire: Ada", "xdev").as_deref(), Some("Ada"), "shortcode emoji stripped");
    }

    #[test]
    fn only_a_passing_failure_is_asked_again() {
        assert!(is_passing("api.github.com HTTP 502 Bad Gateway"));
        assert!(is_passing("api.github.com unreachable: connection reset by peer"));
        assert!(is_passing("api.github.com bad JSON: EOF while parsing"));
        assert!(!is_passing("GitHub rate limit reached (key-less quota is 60/hour — set GITHUB_TOKEN for 5,000/hour)"));
        assert!(!is_passing("no such profile (404)"));
        assert!(!is_passing("api.github.com HTTP 404 Not Found"));
    }

    /// A local server that answers each connection with the next line of
    /// `replies`; the count is how many connections it took.
    async fn serve(replies: &'static [&'static str]) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://127.0.0.1:{}/commits", listener.local_addr().unwrap().port());
        let taken = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = taken.clone();
        tokio::spawn(async move {
            for reply in replies {
                let (mut sock, _) = listener.accept().await.unwrap();
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                sock.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (url, taken)
    }

    const GATEWAY: &str = "HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\n\r\n";
    const ANSWER: &str = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 12\r\nconnection: close\r\n\r\n{\"items\":[]}";
    const FORBIDDEN: &str = "HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";

    #[tokio::test]
    async fn a_passing_failure_is_asked_once_more() {
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let (url, taken) = serve(&[GATEWAY, ANSWER]).await;
        let v = get_json_twice(&http, &url, std::time::Duration::from_millis(10)).await.unwrap();
        assert!(v.get("items").is_some(), "{v}");
        assert_eq!(taken.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_refusal_is_not_asked_again() {
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let (url, taken) = serve(&[FORBIDDEN]).await;
        let err = get_json_twice(&http, &url, std::time::Duration::from_millis(10)).await.unwrap_err();
        assert!(err.ends_with("HTTP 403 Forbidden"), "{err}");
        assert_eq!(taken.load(std::sync::atomic::Ordering::SeqCst), 1, "one refusal is the answer");
    }

    #[test]
    fn person_shape() {
        assert!(looks_like_person("Alexei Brown"));
        assert!(looks_like_person("Linus Benedict Torvalds"));
        assert!(!looks_like_person("Acme Labs LLC"));
        assert!(!looks_like_person("Design Studio"));
        assert!(!looks_like_person("x"));
        assert!(!looks_like_person("United States of America and Other Places"));
    }

    #[test]
    fn name_equivalence() {
        assert!(same_person_name("Alexei Brown", "alexei  brown"));
        assert!(same_person_name("John F. Faros", "John Faros"));
        assert!(same_person_name("A Brown", "Alexei Brown"));
        assert!(!same_person_name("A Brown", "B Brown"), "conflicting initials");
        assert!(!same_person_name("Alexei Brown", "Sarah Chen"));
        assert!(!same_person_name("Alex Brown", "Alexei Brown"), "different first names");
    }

    #[test]
    fn keybase_provider_map() {
        assert_eq!(provider_platform("github"), Some("github.com"));
        assert_eq!(provider_platform("twitter"), Some("x.com"));
        assert_eq!(provider_platform("nope"), None);
    }
}
