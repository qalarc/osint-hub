//! A real browser for pages that answer only one. LinkedIn and Facebook turn
//! the plain fetcher away; a Chrome run as a visitor is let in.
//!
//! What this does, exactly. Chrome is started per read — logged out, a fresh
//! profile, windowed on a virtual display (Xvfb) where there is one — and
//! spoken to over the DevTools protocol on a pipe. It lands on the network's
//! front page first, the way a visitor arrives (LinkedIn shows a profile to a
//! session that has, and its sign-up wall to one that has not), then opens the
//! page and reads what a visitor sees. It stops at a sign-in wall or a
//! security check: it signs in to nothing, solves nothing, and changes nothing
//! about how the browser presents itself.
//!
//! Only the networks listed may be pointed a browser at, and inside a page
//! every request to any other host is refused — a page can send nothing
//! anywhere else, and reach nothing on this machine.

use crate::config::ConnectorCfg;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Networks a browser may be pointed at, by registrable suffix.
pub const NETWORKS: &[&str] = &["linkedin.com", "facebook.com"];

/// Never two browser reads closer together than this. LinkedIn turns away a
/// burst of fresh sessions, and lets a visitor in.
const GAP: Duration = Duration::from_secs(4);
/// The whole read, start to finish.
const WHOLE: Duration = Duration::from_secs(100);
/// …and one network with a front page is asked at most this many times in
/// this span, whatever asks: about ten fresh sessions in a burst is what
/// made LinkedIn put its sensor in front of every page after them.
const VISITS: usize = 6;
const SPAN: Duration = Duration::from_secs(600);
/// A network not asked of for this long turns a first visit away (LinkedIn,
/// 2026-12-23: walled at the first visit after a night, read at the next, a
/// few minutes later) — so a walled first visit is asked once more, after a
/// pause.
const IDLE: Duration = Duration::from_secs(3600);
const SECOND_ASK: Duration = Duration::from_secs(20);

/// One network the browser may be pointed at.
#[derive(Debug, Clone, PartialEq)]
pub struct Network {
    /// the registrable suffix a page must be on
    pub suffix: String,
    /// hosts of the network's own that a page may load from
    pub hosts: Vec<String>,
    /// land on the front page first: a visitor's session
    pub landing: Option<String>,
    /// turns a headless browser away: needs a window
    pub needs_window: bool,
}

impl Network {
    pub fn known(suffix: &str) -> Self {
        match suffix {
            "linkedin.com" => Self {
                suffix: suffix.into(),
                hosts: vec!["linkedin.com".into(), "licdn.com".into()],
                landing: Some(String::from("https://www.linkedin.com/")),
                needs_window: true,
            },
            "facebook.com" => Self {
                suffix: suffix.into(),
                hosts: vec!["facebook.com".into(), "fbcdn.net".into(), "fbsbx.com".into(), "fb.com".into()],
                landing: Some(String::from("https://www.facebook.com/")),
                needs_window: false,
            },
            other => Self { suffix: other.into(), hosts: vec![other.into()], landing: None, needs_window: false },
        }
    }
}

/// Whether a host is the network's: itself, or under it.
fn under(host: &str, suffix: &str) -> bool {
    host == suffix || host.ends_with(&format!(".{suffix}"))
}

/// The host of a URL, lower-cased, without a port or user info.
fn host_of(url: &str) -> Option<String> {
    reqwest::Url::parse(url)
        .ok()?
        .host_str()
        .map(|h| h.trim_matches(['[', ']']).to_ascii_lowercase())
}

/// May the browser go to this address? Only the network's own hosts, by name
/// — never a bare address. (`loopback` is the test suite's stub server.)
pub fn allowed(net: &Network, url: &str, loopback: bool) -> bool {
    let scheme = url.split(':').next().unwrap_or("").to_ascii_lowercase();
    if matches!(scheme.as_str(), "data" | "about" | "blob") {
        return true;
    }
    if !matches!(scheme.as_str(), "http" | "https") {
        return false;
    }
    let Some(host) = host_of(url).filter(|h| !h.is_empty()) else { return false };
    if host.parse::<std::net::IpAddr>().is_ok() {
        return loopback && host == "127.0.0.1";
    }
    net.hosts.iter().any(|h| under(&host, h))
}

/// A frame's strings may carry a lone UTF-16 surrogate — `\ud83d` with no
/// pair behind it — which Chrome writes as it stands, and a strict parser
/// then refuses the whole frame (LinkedIn's telemetry, carrying page text,
/// does it every so often — and a refused frame in mid-read reads as a page
/// that never answered). Such an escape is replaced; the fields the reader
/// reads never hold one.
fn tidied(frame: &str) -> String {
    fn hex4(b: &[u8]) -> Option<u32> {
        u32::from_str_radix(std::str::from_utf8(b.get(..4)?).ok()?, 16).ok()
    }
    let b = frame.as_bytes();
    let mut out = String::with_capacity(frame.len() + 16);
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            let start = i;
            while i < b.len() && b[i] != b'\\' {
                i += 1;
            }
            out.push_str(&frame[start..i]);
            continue;
        }
        // an escaped backslash starts no escape
        if b.get(i + 1) == Some(&b'\\') {
            out.push_str("\\\\");
            i += 2;
            continue;
        }
        if b.get(i + 1) == Some(&b'u') {
            if let Some(unit) = hex4(&b[i + 2..]) {
                let high = (0xD800..=0xDBFF).contains(&unit);
                let low = (0xDC00..=0xDFFF).contains(&unit);
                let paired = high
                    && b.get(i + 6) == Some(&b'\\')
                    && b.get(i + 7) == Some(&b'u')
                    && hex4(&b[i + 8..]).is_some_and(|n| (0xDC00..=0xDFFF).contains(&n));
                if paired {
                    out.push_str(&frame[i..i + 12]);
                    i += 12;
                    continue;
                }
                if high || low {
                    out.push_str("\\ufffd");
                    i += 6;
                    continue;
                }
            }
        }
        // any other escape: its backslash, then on with what follows it
        out.push('\\');
        i += 1;
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// a window where there is a virtual display to put one in
    Auto,
    Window,
    Headless,
}

/// What a page came to, read by a visitor.
#[derive(Debug, Clone)]
pub struct Page {
    /// where it landed
    pub url: String,
    /// the answer its own document got
    pub status: u16,
    pub title: Option<String>,
    pub html: String,
    /// the page as rendered: what a visitor reads
    pub text: String,
    /// what the page says is its picture (`og:image`) — named, not fetched
    pub image: Option<String>,
    /// requests to other hosts that were refused
    pub blocked: usize,
    pub windowed: bool,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum BrowserError {
    #[error("the browser reader is off")]
    Off,
    #[error("no browser to run ({0})")]
    NoBinary(String),
    /// the network would not show a visitor this page
    #[error("{0}")]
    Refused(String),
    /// not asked, so as not to wear out the welcome: the page is not read yet
    #[error("{0}")]
    Later(String),
    #[error("{0}")]
    Failed(String),
}

/// The reader's settings, read off the instance's.
#[derive(Debug, Clone)]
pub struct BrowserCfg {
    pub enabled: bool,
    /// None: a Chrome or Chromium found on this machine.
    pub bin: Option<PathBuf>,
    pub mode: Mode,
    pub networks: Vec<Network>,
    pub allow_loopback: bool,
    /// Keep one guest profile between reads (a returning visitor); wiped whenever a network turns it away.
    pub profile_dir: Option<PathBuf>,
    pub gap: Duration,
}

impl BrowserCfg {
    pub fn from(cfg: &ConnectorCfg) -> Self {
        let gap = std::env::var("NEXUS_BROWSER_GAP_MS").ok().and_then(|v| v.parse().ok()).map(Duration::from_millis).unwrap_or(GAP);
        Self {
            enabled: cfg.browser.is_some(),
            bin: cfg.browser.as_deref().filter(|b| *b != "auto").map(PathBuf::from),
            mode: match std::env::var("NEXUS_BROWSER_MODE").as_deref() {
                Ok("window") => Mode::Window,
                Ok("headless") => Mode::Headless,
                _ => Mode::Auto,
            },
            networks: networks_of(&cfg.browser_networks),
            allow_loopback: std::env::var("NEXUS_BROWSER_ALLOW_LOOPBACK").is_ok_and(|v| v == "1"),
            profile_dir: std::env::var_os("NEXUS_BROWSER_PROFILE").map(PathBuf::from),
            gap,
        }
    }

    /// For the suite: the stub pages live on a loopback server, one read
    /// straight after another.
    pub fn for_test(suffix: &str) -> Self {
        Self {
            enabled: true,
            bin: None,
            mode: Mode::Auto,
            networks: networks_of(&[suffix.to_string()]),
            allow_loopback: true,
            profile_dir: None,
            gap: Duration::ZERO,
        }
    }

    /// Is this a page the browser may be pointed at?
    pub fn network(&self, url: &str) -> Option<&Network> {
        let host = host_of(url)?;
        if host.parse::<std::net::IpAddr>().is_ok() {
            return self.allow_loopback.then(|| self.networks.iter().find(|n| n.suffix == host)).flatten();
        }
        self.networks.iter().find(|n| under(&host, &n.suffix))
    }

    pub fn binary(&self) -> Option<PathBuf> {
        if let Some(p) = &self.bin {
            return p.is_file().then(|| p.clone());
        }
        ["google-chrome-stable", "google-chrome", "chrome", "chromium", "chromium-browser", "brave-browser"]
            .iter()
            .find_map(|name| which(name))
    }

    fn xvfb(&self) -> Option<PathBuf> {
        which("Xvfb")
    }

    /// `up` when a read would run, `unset` when off, `down` when on with no browser to run.
    pub fn state(&self) -> &'static str {
        if !self.enabled {
            "unset"
        } else if self.binary().is_some() {
            "up"
        } else {
            "down"
        }
    }
}

fn networks_of(extra: &[String]) -> Vec<Network> {
    let mut nets: Vec<Network> = NETWORKS.iter().map(|s| Network::known(s)).collect();
    for e in extra.iter().map(|e| e.trim().to_ascii_lowercase()).filter(|e| !e.is_empty()) {
        if !nets.iter().any(|n| n.suffix == e) {
            nets.push(Network::known(&e));
        }
    }
    nets
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static LAST: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
/// Every ask of a network, kept for an hour.
static ASKED: std::sync::Mutex<Vec<(String, Instant)>> = std::sync::Mutex::new(Vec::new());

/// This network's asks that are still remembered.
fn asks_of(net: &Network) -> Vec<Instant> {
    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    asked.retain(|(_, t)| t.elapsed() < IDLE);
    asked.iter().filter(|(s, _)| s == &net.suffix).map(|(_, t)| *t).collect()
}

/// Has this network been asked as often as it is asked of in a span? If
/// not, this ask is written down. A network without a front page to land on
/// (the suite's stub) is not one that takes offence.
fn too_soon(net: &Network) -> Option<String> {
    net.landing.as_ref()?;
    let mine: Vec<Instant> = asks_of(net).into_iter().filter(|t| t.elapsed() < SPAN).collect();
    if mine.len() >= VISITS {
        let again = SPAN.saturating_sub(mine.iter().map(|t| t.elapsed()).min().unwrap_or_default());
        let minutes = again.as_secs().div_ceil(60).max(1);
        return Some(format!(
            "{} has been asked {} times in the last ten minutes and is left alone for the next {minutes} minute(s) — a burst of visits is what makes it turn visitors away",
            net.suffix,
            mine.len()
        ));
    }
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).push((net.suffix.clone(), Instant::now()));
    None
}

/// The first visit to a network in an hour.
fn first_visit(net: &Network) -> bool {
    net.landing.is_some() && asks_of(net).is_empty()
}

/// One visit: a browser started, landed, the page read, the browser gone.
async fn visit(cfg: &BrowserCfg, bin: &Path, net: &Network, url: &str) -> Result<Page, BrowserError> {
    let (moved, bin, net, url) = (cfg.clone(), bin.to_path_buf(), net.clone(), url.to_string());
    let out = tokio::task::spawn_blocking(move || drive(&moved, &bin, &net, &url)).await;
    out.unwrap_or_else(|e| Err(BrowserError::Failed(format!("the read was dropped: {e}"))))
}

/// Read a page the way a visitor sees it. One read at a time, never two close
/// together, and never too many of one network: gentle by construction,
/// whatever asks for it.
pub async fn read(cfg: &BrowserCfg, url: &str) -> Result<Page, BrowserError> {
    if !cfg.enabled {
        return Err(BrowserError::Off);
    }
    let net = cfg
        .network(url)
        .cloned()
        .ok_or_else(|| BrowserError::Refused(format!("not a network the browser may be pointed at: {url}")))?;
    let bin = cfg.binary().ok_or_else(|| BrowserError::NoBinary(String::from("no Chrome or Chromium found; set browser to its path")))?;
    let _one = LOCK.lock().await;
    let first = first_visit(&net);
    if let Some(why) = too_soon(&net) {
        return Err(BrowserError::Later(why));
    }
    let wait = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let wait = last.map(|t| cfg.gap.checked_sub(t.elapsed())).flatten().unwrap_or(Duration::ZERO);
        *last = Some(Instant::now());
        wait
    };
    if !wait.is_zero() {
        tokio::time::sleep(wait).await;
    }
    let mut out = visit(cfg, &bin, &net, url).await;
    // The first visit after a while is turned away, and the next let in
    // (LinkedIn, 2026-12-23: walled at the first visit after a night, read at
    // the next, minutes later). A visitor who comes back once, after a pause —
    // only then: while a network is being asked of a lot, a wall is left alone
    if first && matches!(out, Err(BrowserError::Refused(_))) {
        tokio::time::sleep(SECOND_ASK).await;
        if too_soon(&net).is_none() {
            out = visit(cfg, &bin, &net, url).await;
        }
    }
    // a network that turned the guest away: the next read arrives new
    if matches!(out, Err(BrowserError::Refused(_))) {
        if let Some(p) = &cfg.profile_dir {
            let _ = std::fs::remove_dir_all(p);
        }
    }
    out
}

// ────────────────────────────────────────────────── what a profile states

/// What a profile page says about its owner — from the page's own metadata,
/// which both networks fill in for any visitor.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Facts {
    pub name: Option<String>,
    pub headline: Option<String>,
    pub about: Option<String>,
    pub location: Option<String>,
    pub company: Option<String>,
    pub education: Option<String>,
    pub photo: Option<String>,
    /// the page is an organisation's, not a person's
    pub is_org: bool,
}

pub fn facts(net: &str, url: &str, html: &str) -> Facts {
    let title = meta(html, "og:title").or_else(|| tag_text(html, "title"));
    let description = meta(html, "og:description").or_else(|| meta(html, "description"));
    let mut f = Facts { photo: photo_of(html), ..Default::default() };
    // a wall has no owner to state
    if ["Sign Up | LinkedIn", "Sign In | LinkedIn", "Log In | LinkedIn", "Log in to Facebook", "Facebook – log in"]
        .iter()
        .any(|w| title.as_deref().is_some_and(|t| t.trim().starts_with(w)))
    {
        return Facts::default();
    }
    if net == "linkedin.com" {
        // "Rowan Vale - Harbourlight | LinkedIn"; the description runs
        // "About · Experience: X · Education: Y · Location: Z · N connections on LinkedIn. View …"
        f.name = tag_text(html, "h1").or_else(|| title.as_deref().map(|t| t.split(" - ").next().unwrap_or(t).split(" | ").next().unwrap_or(t).to_string()));
        f.headline = title
            .as_deref()
            .and_then(|t| t.split_once(" - "))
            .map(|(_, rest)| rest.replace(" | LinkedIn", "").trim().to_string())
            .filter(|h| !h.is_empty());
        f.about = description.as_deref().and_then(|d| d.split(" · ").next()).map(str::trim).filter(|a| !a.is_empty()).map(str::to_string);
        for part in description.iter().flat_map(|d| d.split(" · ")) {
            let part = part.trim();
            if let Some(v) = part.strip_prefix("Experience: ") {
                f.company = Some(v.into());
            } else if let Some(v) = part.strip_prefix("Education: ") {
                f.education = Some(v.into());
            } else if let Some(v) = part.strip_prefix("Location: ") {
                f.location = Some(v.into());
            }
        }
        f.is_org = ["/company/", "/school/", "/showcase/"].iter().any(|p| url.contains(p));
        return f;
    }
    // "Name | Place" — and "Name, Place. 1,204 followers · 13 talking about this ·
    // 87 were here. About." for a page, "Name is on Facebook. Join Facebook to
    // connect with …" for a person
    f.name = title.as_deref().and_then(|t| t.split(" | ").next()).map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
    f.location = title
        .as_deref()
        .and_then(|t| t.split(" | ").nth(1))
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty() && l != "Facebook");
    let said: Vec<String> = description
        .as_deref()
        .map(|d| d.split(". ").skip(1).collect::<Vec<&str>>())
        .unwrap_or_default()
        .into_iter()
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && !s.starts_with("Join Facebook")
                && !s.starts_with("Log in")
                && !s.starts_with("Sign up")
                && ![" were here", " followers", " talking about this", " like this", " check-ins here"].iter().any(|n| s.contains(n))
        })
        .map(|s| s.trim_end_matches('.').to_string())
        .filter(|s| !s.is_empty())
        .collect();
    f.about = (!said.is_empty()).then(|| said.join(". "));
    f.is_org = description.as_deref().is_some_and(|d| d.contains("talking about this") || d.contains(" followers"));
    f
}

fn photo_of(html: &str) -> Option<String> {
    meta(html, "og:image").filter(|u| u.starts_with("https://") && !u.ends_with(".ico"))
}

fn meta(html: &str, key: &str) -> Option<String> {
    static META: OnceLock<regex::Regex> = OnceLock::new();
    let re = META.get_or_init(|| regex::Regex::new(r"(?is)<meta\s+([^>]+)>").unwrap());
    re.captures_iter(html).find_map(|c| {
        let attrs = crate::connectors::website::attrs_of(&c[1]);
        let named = attrs.get("property").or_else(|| attrs.get("name")).is_some_and(|v| v.eq_ignore_ascii_case(key));
        named.then(|| attrs.get("content").map(|x| twice(x)).filter(|x| !x.trim().is_empty())).flatten()
    })
}

/// Meta tags are escaped twice over on some networks (`&amp;#39;`).
fn twice(s: &str) -> String {
    crate::connectors::enrich::unescape(&crate::connectors::enrich::unescape(s))
}

/// The words inside the first `<tag>…</tag>`.
fn tag_text(html: &str, tag: &str) -> Option<String> {
    static TAG: OnceLock<regex::Regex> = OnceLock::new();
    static WS: OnceLock<regex::Regex> = OnceLock::new();
    let open = regex::Regex::new(&format!(r"(?is)<{tag}\b[^>]*>(.*?)</{tag}\s*>")).ok()?;
    open.captures(html).map(|c| {
        let plain = TAG.get_or_init(|| regex::Regex::new(r"(?s)<[^>]*>").unwrap()).replace_all(&c[1], " ");
        WS.get_or_init(|| regex::Regex::new(r"\s+").unwrap()).replace_all(&twice(&plain), " ").trim().to_string()
    }).filter(|t| !t.is_empty())
}

/// Did the network show a visitor the page — or a wall in front of it?
pub fn wall(net: &Network, asked: &str, landed: &str, status: u16, docs: &[(u16, String)], title: &str) -> Option<String> {
    let (Ok(a), Ok(l)) = (reqwest::Url::parse(asked), reqwest::Url::parse(landed)) else { return None };
    let (Some(asked_host), Some(host)) = (a.host_str(), l.host_str()) else { return None };
    let path = l.path().to_ascii_lowercase();
    if !under(host, &net.suffix) {
        return Some(format!("it sends a visitor elsewhere — {host} (HTTP {status})"));
    }
    let bounced = docs.iter().rev().find(|(c, _)| matches!(c, 999 | 401 | 403 | 429)).map(|(c, _)| format!(" (HTTP {c})")).unwrap_or_default();
    let checks = ["Security Verification", "Just a moment", "Attention Required"];
    if path.starts_with("/checkpoint") || checks.iter().any(|c| title.contains(c)) {
        return Some(format!("{} puts a security check in front of this page{bounced}", net.suffix));
    }
    let walls = ["/authwall", "/login", "/signin", "/sign-in", "/signup", "/sign-up", "/accounts/login", "/account/login"];
    // only a page that names itself the wall: a firm called "Sign In Solutions" is a page
    let wall_titles = [
        "Sign Up | LinkedIn",
        "Sign In | LinkedIn",
        "Log In | LinkedIn",
        "Log in to Facebook",
        "Log in or sign up",
        "Sign up for Facebook",
        "Facebook – log in",
    ];
    if walls.iter().any(|w| path.starts_with(w)) || wall_titles.iter().any(|w| title.trim().starts_with(w)) {
        return Some(format!("{} shows a visitor its sign-in wall for this page{bounced}", net.suffix));
    }
    // somewhere else on the network, under another name and path: a challenge page
    if !host.eq_ignore_ascii_case(asked_host) && l.path() != a.path() {
        return Some(format!("{} puts a challenge in front of this page (it landed on {host}){bounced}", net.suffix));
    }
    if matches!(status, 401 | 403 | 429 | 999) {
        return Some(format!("{} answers HTTP {status} to a visitor", net.suffix));
    }
    None
}

// ──────────────────────────────────────────────────────── the read itself

#[cfg(unix)]
mod imp {
    use super::*;
    use std::io::{BufRead, Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc::{Receiver, RecvTimeoutError};

    /// Everything the page holds, asked for at once.
    const EXTRACT: &str = "JSON.stringify({href: location.href, title: document.title, html: document.documentElement ? document.documentElement.outerHTML : '', text: document.body ? document.body.innerText.slice(0, 200000) : ''})";

    pub(super) fn drive(cfg: &BrowserCfg, bin: &Path, net: &Network, url: &str) -> Result<Page, BrowserError> {
        let windowed = match cfg.mode {
            Mode::Window => true,
            Mode::Headless => false,
            Mode::Auto => match cfg.xvfb() {
                Some(_) => true,
                None if net.needs_window => {
                    return Err(BrowserError::Refused(format!(
                        "{} turns away a headless browser, and no Xvfb is installed to give Chrome a window",
                        net.suffix
                    )))
                }
                None => false,
            },
        };
        let work = Work::new()?;
        let mut procs = Procs::default();
        let display = if windowed { Some(start_xvfb(&mut procs)?) } else { None };
        let (mut wire, mut child) = start_chrome(cfg, bin, net, &work, display.as_deref(), windowed)?;
        let began = Instant::now();
        let out = run(&mut wire, net, url, began, windowed, &work);
        // asked to leave, then made to
        let _ = wire.send(None, "Browser.close", json!({}));
        let until = Instant::now() + Duration::from_secs(4);
        while !matches!(child.try_wait(), Ok(Some(_))) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(40));
        }
        procs.add(child);
        drop(procs);
        drop(work);
        out
    }

    /// This read's working directory: the browser's home away from home, its
    /// error log, a profile of its own — gone when the read is.
    struct Work {
        dir: PathBuf,
    }

    impl Work {
        fn new() -> Result<Self, BrowserError> {
            use std::os::unix::fs::DirBuilderExt;
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() % 1_000_000_000)
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!("nexus-browser-{}-{}", std::process::id(), nanos));
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir.join("home"))
                .map_err(|e| BrowserError::Failed(format!("no working directory for the browser: {e}")))?;
            Ok(Self { dir })
        }

        fn path(&self, rel: &str) -> PathBuf {
            self.dir.join(rel)
        }

        /// The last of what the browser said when it would not start.
        fn said(&self) -> String {
            std::fs::read(self.path("chrome.err"))
                .map(|b| String::from_utf8_lossy(&b[b.len().saturating_sub(600)..]).trim_end().to_string())
                .unwrap_or_default()
        }
    }

    impl Drop for Work {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Processes started for a read, each its own process group: whatever
    /// happens, none outlives the read.
    #[derive(Default)]
    struct Procs(Vec<(u32, Option<Child>)>);

    impl Procs {
        fn add(&mut self, child: Child) {
            self.0.push((child.id(), Some(child)));
        }
    }

    impl Drop for Procs {
        fn drop(&mut self) {
            for (pgid, child) in self.0.iter_mut() {
                unsafe {
                    let _ = libc::kill(i32::try_from(*pgid).map(|p| -p).unwrap_or(-1), libc::SIGKILL);
                }
                if let Some(c) = child {
                    let _ = c.wait();
                }
            }
        }
    }

    /// The child gets a process group of its own — killable as a tree — and,
    /// when `pipe` is given, the browser's DevTools pipe on descriptors 3
    /// (it reads) and 4 (it writes).
    pub(super) unsafe fn prepare(cmd: &mut Command, pipe: Option<(i32, i32)>) {
        cmd.pre_exec(move || {
            if let Some((read, write)) = pipe {
                // copies well clear of slots 3 and 4 first: a copy onto its
                // own number keeps close-on-exec, and would shut at the exec
                let a = libc::fcntl(read, libc::F_DUPFD_CLOEXEC, 16);
                let b = libc::fcntl(write, libc::F_DUPFD_CLOEXEC, 16);
                if a < 0 || b < 0 || libc::dup2(a, 3) < 0 || libc::dup2(b, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                libc::close(a);
                libc::close(b);
            }
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    fn io(e: std::io::Error) -> BrowserError {
        BrowserError::Failed(e.to_string())
    }

    /// A display nobody sees, for a browser that needs a window. → ":N".
    fn start_xvfb(procs: &mut Procs) -> Result<String, BrowserError> {
        let bin = which("Xvfb").ok_or_else(|| BrowserError::NoBinary(String::from("Xvfb")))?;
        let mut cmd = Command::new(bin);
        cmd.args(["-displayfd", "1", "-screen", "0", "1366x900x24", "-nolisten", "tcp", "-noreset"])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        unsafe { prepare(&mut cmd, None) };
        let mut child = cmd.spawn().map_err(|e| BrowserError::Failed(format!("Xvfb would not start: {e}")))?;
        let mut said = std::io::BufReader::new(child.stdout.take().ok_or_else(|| BrowserError::Failed(String::from("Xvfb said nothing")))?);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let _ = said.read_line(&mut line);
            let _ = tx.send(line);
        });
        let display = rx.recv_timeout(Duration::from_secs(10)).ok().and_then(|l| l.trim().parse::<u32>().ok()).map(|n| format!(":{n}"));
        procs.add(child);
        display.ok_or_else(|| BrowserError::Failed(String::from("Xvfb did not come up")))
    }

    fn start_chrome(
        cfg: &BrowserCfg,
        bin: &Path,
        net: &Network,
        work: &Work,
        display: Option<&str>,
        windowed: bool,
    ) -> Result<(Wire, Child), BrowserError> {
        let (browser_reads, to_browser) = UnixStream::pair().map_err(io)?;
        let (from_browser, browser_writes) = UnixStream::pair().map_err(io)?;
        let profile = cfg.profile_dir.clone().unwrap_or_else(|| work.path("profile"));
        std::fs::create_dir_all(&profile).map_err(io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o700));
        }
        let mut cmd = Command::new(bin);
        cmd.arg("--remote-debugging-pipe")
            .arg(format!("--user-data-dir={}", profile.display()))
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--password-store=basic",
                "--disable-dev-shm-usage",
                "--disable-extensions",
                "--disable-sync",
                "--disable-default-apps",
                "--disable-background-networking",
                "--disable-breakpad",
                "--hide-crash-restore-bubble",
                "--window-size=1366,900",
                "--window-position=0,0",
            ]);
        if !windowed {
            cmd.arg("--headless=new");
        }
        // nothing of the user's is touched: the browser's home is this read's own
        cmd.arg("about:blank")
            .env_clear()
            .env("HOME", work.path("home"))
            .env("XDG_CONFIG_HOME", work.path("home/.config"))
            .env("XDG_CACHE_HOME", work.path("home/.cache"));
        for keep in ["PATH", "LANG", "LC_ALL", "LC_CTYPE", "TZ", "TMPDIR"] {
            if let Some(v) = std::env::var_os(keep) {
                cmd.env(keep, v);
            }
        }
        if let Some(d) = display {
            cmd.env("DISPLAY", d);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(std::fs::File::create(work.path("chrome.err")).map_err(io)?));
        unsafe { prepare(&mut cmd, Some((browser_reads.as_raw_fd(), browser_writes.as_raw_fd()))) };
        let child = cmd.spawn().map_err(|e| BrowserError::Failed(format!("the browser would not start: {e}")))?;
        drop(browser_reads);
        drop(browser_writes);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("nexus-browser-pipe".into())
            .spawn(move || read_pipe(from_browser, tx))
            .map_err(|_| BrowserError::Failed(String::from("no thread for the browser's pipe")))?;
        Ok((
            Wire { to: to_browser, rx, next: 0, net: net.clone(), loopback: cfg.allow_loopback, tally: Tally::default() },
            child,
        ))
    }

    /// Frames off the pipe: each ends with a NUL, and none of them is small.
    fn read_pipe(mut from: UnixStream, tx: std::sync::mpsc::Sender<String>) {
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 65536];
        loop {
            let Ok(n) = from.read(&mut chunk) else { return };
            if n == 0 {
                return;
            }
            buf.extend_from_slice(&chunk[..n]);
            for frame in take_frames(&mut buf) {
                if tx.send(frame).is_err() {
                    return;
                }
            }
        }
    }

    pub(super) fn take_frames(buf: &mut Vec<u8>) -> Vec<String> {
        let mut out = Vec::new();
        while let Some(i) = buf.iter().position(|b| *b == 0) {
            let frame: Vec<u8> = buf.drain(..i).collect();
            buf.remove(0); // the terminator
            out.push(String::from_utf8_lossy(&frame).into_owned());
        }
        out
    }

    #[derive(Default)]
    struct Tally {
        blocked: usize,
        /// the first document a page tried to send the browser to elsewhere
        blocked_doc: Option<String>,
        /// (status, address) of each main-frame document on the way
        docs: Vec<(u16, String)>,
        frame: Option<String>,
        loaded: bool,
    }

    struct Wire {
        to: UnixStream,
        rx: Receiver<String>,
        next: u64,
        net: Network,
        loopback: bool,
        tally: Tally,
    }

    impl Wire {
        fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<(), BrowserError> {
            self.next += 1;
            let mut msg = json!({"id": self.next, "method": method, "params": params});
            if let Some(s) = session {
                msg["sessionId"] = json!(s);
            }
            let mut bytes = serde_json::to_vec(&msg).map_err(|e| BrowserError::Failed(e.to_string()))?;
            bytes.push(0);
            self.to.write_all(&bytes).map_err(|_| BrowserError::Failed(String::from("the browser closed its pipe")))
        }

        fn next_msg(&mut self, deadline: Instant) -> Result<Option<Value>, BrowserError> {
            match self.rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(frame) => Ok(serde_json::from_str(&frame)
                    .or_else(|_| serde_json::from_str(&tidied(&frame)))
                    .map_err(|_| eprintln!("nexus-browser: dropped a {}-byte frame the browser sent that would not parse", frame.len()))
                    .ok()),
                Err(RecvTimeoutError::Timeout) => Ok(None),
                Err(RecvTimeoutError::Disconnected) => Err(BrowserError::Failed(String::from("the browser closed its pipe"))),
            }
        }

        fn call(&mut self, session: Option<&str>, method: &str, params: Value, deadline: Instant) -> Result<Value, BrowserError> {
            self.send(session, method, params)?;
            let id = self.next;
            loop {
                match self.next_msg(deadline)? {
                    None => return Err(BrowserError::Failed(format!("{method} did not answer in time"))),
                    Some(m) if m.get("id").and_then(Value::as_u64) == Some(id) => {
                        return match m.get("error") {
                            Some(e) => Err(BrowserError::Failed(format!("{method}: {}", e["message"].as_str().unwrap_or("refused")))),
                            None => Ok(m["result"].clone()),
                        };
                    }
                    Some(m) if m.get("id").is_some() => {}
                    Some(ev) => self.on_event(&ev),
                }
            }
        }

        /// Pump until `done`, answering the page's requests as they come.
        fn until(&mut self, deadline: Instant, done: impl Fn(&Tally) -> bool) -> Result<(), BrowserError> {
            while !done(&self.tally) {
                match self.next_msg(deadline)? {
                    None => return Ok(()),
                    Some(m) if m.get("id").is_some() => {}
                    Some(ev) => self.on_event(&ev),
                }
            }
            Ok(())
        }

        fn on_event(&mut self, ev: &Value) {
            let Some(method) = ev["method"].as_str() else { return };
            match method {
                "Fetch.requestPaused" => {
                    let url = ev["params"]["request"]["url"].as_str().unwrap_or("");
                    let request = ev["params"]["requestId"].as_str().unwrap_or("");
                    let session = ev["sessionId"].as_str();
                    let is_doc = ev["params"]["resourceType"].as_str() == Some("Document");
                    if allowed(&self.net, url, self.loopback) {
                        let _ = self.send(session, "Fetch.continueRequest", json!({"requestId": request}));
                    } else {
                        self.tally.blocked += 1;
                        if is_doc && self.tally.blocked_doc.is_none() {
                            self.tally.blocked_doc = Some(url.to_string());
                        }
                        let _ = self.send(session, "Fetch.failRequest", json!({"requestId": request, "errorReason": "BlockedByClient"}));
                    }
                }
                "Page.loadEventFired" => self.tally.loaded = true,
                "Network.responseReceived" => {
                    if ev["params"]["type"].as_str() == Some("Document") {
                        let frame = ev["params"]["frameId"].as_str().unwrap_or("");
                        if self.tally.frame.as_deref().is_none_or(|f| f == frame) {
                            let r = &ev["params"]["response"];
                            if let (Some(status), Some(url)) = (r["status"].as_u64(), r["url"].as_str()) {
                                self.tally.docs.push((status as u16, url.to_string()));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn run(w: &mut Wire, net: &Network, url: &str, began: Instant, windowed: bool, work: &Work) -> Result<Page, BrowserError> {
        let end = began + WHOLE;
        let targets = match w.call(None, "Target.getTargets", json!({}), began + Duration::from_secs(25)) {
            Ok(t) => t,
            Err(BrowserError::Failed(m)) if m.contains("closed its pipe") => {
                return Err(BrowserError::Failed(format!("the browser did not start: {}", work.said())));
            }
            Err(e) => return Err(e),
        };
        let target = match targets["targetInfos"].as_array().and_then(|a| a.iter().find(|t| t["type"] == "page")) {
            Some(t) => t["targetId"].as_str().unwrap_or_default().to_string(),
            None => w.call(None, "Target.createTarget", json!({"url": "about:blank"}), end)?["targetId"].as_str().unwrap_or_default().to_string(),
        };
        let session = w.call(None, "Target.attachToTarget", json!({"targetId": target, "flatten": true}), end)?["sessionId"]
            .as_str()
            .ok_or_else(|| BrowserError::Failed(String::from("the browser would not open a page")))?
            .to_string();
        let s = Some(session.as_str());
        w.call(s, "Fetch.enable", json!({"patterns": [{"urlPattern": "*"}]}), end)?;
        w.call(s, "Page.enable", json!({}), end)?;
        w.call(s, "Network.enable", json!({}), end)?;
        if let Some(landing) = &net.landing {
            // a visitor's session: the front page, and only then the page
            w.tally = Tally::default();
            w.call(s, "Page.navigate", json!({"url": landing}), end)?;
            w.until(began + Duration::from_secs(35), |t| t.loaded)?;
            let front = reqwest::Url::parse(landing).ok().and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_string()));
            // … and waited for until it is the front page, not a challenge in front of it
            let settle = Instant::now() + Duration::from_secs(10);
            while Instant::now() < settle {
                let here = w.call(s, "Runtime.evaluate", json!({"expression": "location.href", "returnByValue": true}), end)?;
                let href = here["result"]["value"].as_str().unwrap_or("");
                let at_front = reqwest::Url::parse(href).is_ok_and(|u| u.path() == "/" && u.host_str().is_some_and(|h| h.trim_start_matches("www.") == front.as_deref().unwrap_or("")));
                if at_front {
                    break;
                }
                std::thread::sleep(Duration::from_millis(400));
            }
        }
        w.tally = Tally::default();
        let nav = w.call(s, "Page.navigate", json!({"url": url}), end)?;
        if let Some(e) = nav["errorText"].as_str().filter(|e| !e.is_empty()) {
            if let Some(elsewhere) = &w.tally.blocked_doc {
                return Err(BrowserError::Refused(format!("it sends a visitor to another site — {}", host_of(elsewhere).unwrap_or_default())));
            }
            return Err(BrowserError::Refused(format!("the page did not open for a visitor: {e}")));
        }
        w.tally.frame = nav["frameId"].as_str().map(String::from);
        // the page's load, or as much of it as comes in time
        w.until(began + Duration::from_secs(70), |t| t.loaded)?;
        w.until(Instant::now() + Duration::from_millis(900), |_| false)?;
        let got = w.call(s, "Runtime.evaluate", json!({"expression": EXTRACT, "returnByValue": true}), end)?;
        let value = got["result"]["value"].as_str().ok_or_else(|| BrowserError::Failed(String::from("the page gave nothing back")))?;
        let v: Value = serde_json::from_str(value).map_err(|e| BrowserError::Failed(format!("the page's answer would not parse: {e}")))?;
        let landed = v["href"].as_str().filter(|h| !h.is_empty()).unwrap_or(url).to_string();
        let title = v["title"].as_str().map(|t| t.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|t| !t.is_empty());
        let status = w.tally.docs.last().map(|(c, _)| *c).unwrap_or(200);
        if let Some(why) = wall(net, url, &landed, status, &w.tally.docs, title.as_deref().unwrap_or("")) {
            return Err(BrowserError::Refused(why));
        }
        let html = v["html"].as_str().unwrap_or("").to_string();
        Ok(Page {
            url: landed,
            status,
            title,
            image: photo_of(&html),
            html,
            text: v["text"].as_str().unwrap_or("").to_string(),
            blocked: w.tally.blocked,
            windowed,
        })
    }
}

#[cfg(unix)]
use imp::drive;

#[cfg(not(unix))]
fn drive(_: &BrowserCfg, _: &Path, _: &Network, _: &str) -> Result<Page, BrowserError> {
    Err(BrowserError::Failed(String::from("the browser reader runs on Unix only")))
}

// ──────────────────────────────────────────────────────────── tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_network_is_not_asked_too_often() {
        let mut net = Network::known("pacing.example");
        net.landing = Some(String::from("https://www.pacing.example/"));
        assert!(first_visit(&net), "nothing asked of it for an hour");
        assert!(too_soon(&net).is_none(), "within the span's allowance");
        assert!(!first_visit(&net), "asked just now");
        for _ in 1..VISITS {
            assert!(too_soon(&net).is_none(), "within the span's allowance");
        }
        let why = too_soon(&net).expect("the seventh ask in ten minutes is one too many");
        assert!(why.starts_with("pacing.example has been asked 6 times") && why.contains("left alone"), "{why}");
        // one without a front page — the suite's stub — is never held back
        assert!(too_soon(&Network::known("127.0.0.1")).is_none());
        ASKED.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    #[test]
    fn only_the_network_s_own_hosts_are_visited() {
        let net = Network::known("linkedin.com");
        for ok in [
            "https://au.linkedin.com/in/x",
            "https://www.linkedin.com/authwall?x=1",
            "https://media.licdn.com/dms/image/a",
            "https://merchantpool1.linkedin.com/?a=1",
            "about:blank",
            "data:text/plain,x",
        ] {
            assert!(allowed(&net, ok, false), "{ok}");
        }
        for no in [
            "https://linkedin.com.evil.example/",
            "https://notlinkedin.com/in/x",
            "https://licdn.com.evil.example/a.jpg",
            "http://127.0.0.1:8080/",
            "http://169.254.169.254/latest/meta-data",
            "https://[::1]/",
            "file:///etc/passwd",
            "chrome://settings",
            "https://user:pw@evil.example/#https://linkedin.com",
        ] {
            assert!(!allowed(&net, no, false), "{no}");
        }
        // the suite's stub, and nothing else on the loopback
        let stub = Network::known("127.0.0.1");
        assert!(allowed(&stub, "http://127.0.0.1:39521/profile", true));
        assert!(!allowed(&stub, "http://127.0.0.1:39521/x", false));
        assert!(!allowed(&stub, "http://localhost:39521/x", true));
        assert!(!allowed(&stub, "http://10.0.0.5/", true));
    }

    #[test]
    fn only_a_listed_network_is_pointed_a_browser_at() {
        let cfg = BrowserCfg::for_test("linkedin.com");
        assert!(cfg.network("https://www.linkedin.com/in/x").is_some());
        assert!(cfg.network("https://www.facebook.com/rowan").is_some(), "a known network is in by default");
        assert!(cfg.network("https://qalarc.com/").is_none());
        assert!(cfg.network("http://127.0.0.1:8080/").is_none(), "a bare address is never a network, even for the suite");
        assert!(BrowserCfg::for_test("127.0.0.1").network("http://127.0.0.1:8080/").is_some(), "…the stub on the loopback is one for the suite");
    }

    #[test]
    fn a_wall_is_told_from_the_page() {
        let li = Network::known("linkedin.com");
        let asked = "https://au.linkedin.com/in/x";
        let authwall = "https://www.linkedin.com/authwall?trk=gf";
        assert_eq!(
            wall(&li, asked, authwall, 200, &[(999, asked.into()), (200, authwall.into())], "Sign Up | LinkedIn").as_deref(),
            Some("linkedin.com shows a visitor its sign-in wall for this page (HTTP 999)")
        );
        assert_eq!(
            wall(&li, asked, "https://www.linkedin.com/checkpoint/challenge", 200, &[], "").as_deref(),
            Some("linkedin.com puts a security check in front of this page")
        );
        assert_eq!(
            wall(&li, asked, "https://merchantpool1.linkedin.com/?session_id=1", 200, &[], "").as_deref(),
            Some("linkedin.com puts a challenge in front of this page (it landed on merchantpool1.linkedin.com)")
        );
        assert_eq!(wall(&li, asked, asked, 999, &[(999, asked.into())], "").as_deref(), Some("linkedin.com answers HTTP 999 to a visitor"));
        assert!(wall(&li, "https://www.linkedin.com/in/x", asked, 200, &[], "Rowan Vale - Harbourlight | LinkedIn").is_none(), "a country redirect to the same page is the page");
        assert!(wall(&li, asked, asked, 200, &[], "Sign In Solutions Ltd - Signage | LinkedIn").is_none(), "a firm with a wall's name is a page");
        let fb = Network::known("facebook.com");
        assert_eq!(
            wall(&fb, "https://www.facebook.com/rowan", "https://www.facebook.com/login/?next=x", 200, &[], "Facebook – log in or sign up").as_deref(),
            Some("facebook.com shows a visitor its sign-in wall for this page")
        );
        assert!(wall(&fb, "https://www.facebook.com/rowan", "https://www.facebook.com/Rowan/", 200, &[], "Rowan Vale | Facebook").is_none());
        assert_eq!(
            wall(&fb, "https://www.facebook.com/rowan", "https://evil.example/", 200, &[], "").as_deref(),
            Some("it sends a visitor elsewhere — evil.example (HTTP 200)")
        );
    }

    const LINKEDIN: &str = r#"<title>Rowan Vale - Harbourlight | LinkedIn</title>
<meta property="og:title" content="Rowan Vale - Harbourlight | LinkedIn">
<meta property="og:description" content="Systems engineer &amp;#39;who likes maps. · Experience: Harbourlight · Education: Northgate · Location: Hobart, Tasmania · 501 connections on LinkedIn. View Rowan Vale’s profile on LinkedIn">
<meta property="og:image" content="https://media.licdn.com/dms/image/v2/ABC/profile-displayphoto-scale_200_200/x?e=2147&amp;v=beta&amp;t=y">
<h1 class="top-card-layout__title"> Rowan  Vale </h1>"#;

    #[test]
    fn a_linkedin_profile_s_facts_are_read_off_its_metadata() {
        assert_eq!(
            facts("linkedin.com", "https://au.linkedin.com/in/rowan-vale", LINKEDIN),
            Facts {
                name: Some(String::from("Rowan Vale")),
                headline: Some(String::from("Harbourlight")),
                about: Some(String::from("Systems engineer 'who likes maps.")),
                location: Some(String::from("Hobart, Tasmania")),
                company: Some(String::from("Harbourlight")),
                education: Some(String::from("Northgate")),
                photo: Some(String::from("https://media.licdn.com/dms/image/v2/ABC/profile-displayphoto-scale_200_200/x?e=2147&v=beta&t=y")),
                is_org: false,
            }
        );
        let org = facts("linkedin.com", "https://www.linkedin.com/company/harbourlight", LINKEDIN);
        assert!(org.is_org, "a company page is an organisation's");
        // a wall has no owner to state: only its favicon for a picture
        let wall_page = r#"<title>Sign Up | LinkedIn</title><meta property="og:image" content="https://static.licdn.com/aero-v1/favicon.ico">"#;
        let none = facts("linkedin.com", "https://www.linkedin.com/authwall", wall_page);
        assert!(none.name.is_none() && none.photo.is_none(), "{none:?}");
    }

    #[test]
    fn a_facebook_page_s_and_a_person_s_facts_are_read_off_their_metadata() {
        let page = r#"<title>Harbourlight | Hobart TAS | Facebook</title>
<meta property="og:title" content="Harbourlight | Hobart TAS">
<meta property="og:description" content="Harbourlight, Hobart, Tasmania. 1,204 followers · 13 talking about this · 87 were here. Charts for coastal waters.">
<meta property="og:image" content="https://scontent.xx.fbcdn.net/v/t1.0-1/123_n.jpg?stp=dst-jpg_p200x200&amp;_nc_sid=abc">"#;
        assert_eq!(
            facts("facebook.com", "https://www.facebook.com/Harbourlight/", page),
            Facts {
                name: Some(String::from("Harbourlight")),
                about: Some(String::from("Charts for coastal waters")),
                location: Some(String::from("Hobart TAS")),
                photo: Some(String::from("https://scontent.xx.fbcdn.net/v/t1.0-1/123_n.jpg?stp=dst-jpg_p200x200&_nc_sid=abc")),
                is_org: true,
                ..Default::default()
            }
        );
        let person = r#"<meta property="og:title" content="Rowan Vale"><meta property="og:description" content="Rowan Vale is on Facebook. Join Facebook to connect with Rowan Vale and others you may know.">"#;
        assert_eq!(
            facts("facebook.com", "https://www.facebook.com/rowan.vale", person),
            Facts { name: Some(String::from("Rowan Vale")), is_org: false, ..Default::default() }
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_frame_with_a_lone_surrogate_still_parses() {
        // as Chrome wrote a LinkedIn telemetry request: an unpaired high surrogate in the body
        let frame = r#"{"method":"Fetch.requestPaused","params":{"requestId":"interception-job-52.0","request":{"url":"https://www.linkedin.com/to11yylQcEIaRCikJ","method":"POST","postData":"a\ud83db \ud83d\ude00 c\\ud83d","headers":{}}}}"#;
        assert!(serde_json::from_str::<Value>(frame).is_err(), "as it stands, a strict parser refuses the frame");
        let v: Value = serde_json::from_str(&tidied(frame)).expect("tidied, it reads");
        assert_eq!(v["method"], "Fetch.requestPaused");
        assert_eq!(v["params"]["request"]["url"], "https://www.linkedin.com/to11yylQcEIaRCikJ");
        assert_eq!(v["params"]["request"]["postData"], "a\u{fffd}b \u{1f600} c\\ud83d", "the lone one is replaced, a pair stays, an escaped backslash is not an escape");
        let lone_low = r#"{"x":"\ude00"}"#;
        assert_eq!(serde_json::from_str::<Value>(&tidied(lone_low)).unwrap()["x"], "\u{fffd}");
        assert_eq!(tidied(r#"{"x":"plain \n text"}"#), r#"{"x":"plain \n text"}"#, "an ordinary frame is left as it is");
    }

    #[test]
    fn frames_come_whole_off_the_pipe() {
        let mut buf: Vec<u8> = b"{\"id\":1}\0{\"id\":2,\"result\":{\"text\":\"a".to_vec();
        assert_eq!(imp::take_frames(&mut buf), ["{\"id\":1}"], "a frame is only a frame once its terminator arrives");
        buf.extend_from_slice(b"b\"}}\0");
        assert_eq!(imp::take_frames(&mut buf), ["{\"id\":2,\"result\":{\"text\":\"ab\"}}"]);
        assert!(buf.is_empty());
    }

    /// The hand-off the real browser relies on, on a shell that reads what it
    /// was given on 3 and answers on 4.
    #[cfg(unix)]
    #[test]
    fn the_pipe_is_handed_over_on_descriptors_three_and_four() {
        use std::io::{BufRead, Write as _};
        use std::os::fd::AsRawFd as _;
        let (browser_reads, mut to_browser) = std::os::unix::net::UnixStream::pair().unwrap();
        let (from_browser, browser_writes) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "IFS= read -r line <&3; printf '%s\\n' \"$line\" >&4"]);
        unsafe { imp::prepare(&mut cmd, Some((browser_reads.as_raw_fd(), browser_writes.as_raw_fd()))) };
        let mut child = cmd.spawn().unwrap();
        drop(browser_reads);
        drop(browser_writes);
        to_browser.write_all(b"ping\n").unwrap();
        let mut line = String::new();
        std::io::BufReader::new(from_browser).read_line(&mut line).unwrap();
        let _ = child.wait();
        assert_eq!(line.trim(), "ping");
    }
}
