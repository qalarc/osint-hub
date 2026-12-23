//! A person's own website — what it gives away, and what it vouches for.
//!
//! A profile that links to a site says "this is mine". The site then says the
//! rest: an e-mail behind a mailto:, a phone behind a tel:, the accounts the
//! owner lists with rel="me" (their own claim, IndieWeb convention), an h-card,
//! schema.org sameAs, a name in the author meta. No tool in the stack read this
//! before — maigret's recursion only re-matches usernames — so a website was
//! the one identifier that led nowhere.
//!
//! Everything here is a plain GET of a public page, and only of a public host:
//! the URL comes from somebody's profile, so it is treated as untrusted input.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::OnceLock;

use serde::Serialize;

const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const MAX_BYTES: usize = 1_048_576;
const MAX_HOPS: usize = 3;
const UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";

/// What one page states about its owner. Lower-cased e-mails, +CC phones.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SiteFacts {
    pub url: String,
    pub title: Option<String>,
    pub author: Option<String>,
    pub description: Option<String>,
    pub emails: Vec<String>,
    pub phones: Vec<String>,
    /// (platform, handle, the owner's own claim — rel="me", h-card u-url or sameAs)
    pub socials: Vec<(String, String, bool)>,
    /// Other pages of this site the page links to: (address, the link's own words).
    pub links: Vec<(String, String)>,
}

fn rx(slot: &'static OnceLock<regex::Regex>, pat: &str) -> &'static regex::Regex {
    slot.get_or_init(|| regex::Regex::new(pat).expect("static regex"))
}

/// http(s) only, no fragment.
fn normalize_url(url: &str) -> Result<reqwest::Url, String> {
    let mut u = reqwest::Url::parse(url.trim()).map_err(|_| "not a URL".to_string())?;
    match u.scheme() {
        "http" | "https" => {}
        other => return Err(format!("{other:?} is not fetched")),
    }
    if u.host_str().unwrap_or_default().is_empty() {
        return Err("no host".into());
    }
    u.set_fragment(None);
    Ok(u)
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_unspecified()
                || v4.is_documentation()
                || o[0] == 0
                || o[0] >= 240
                || (o[0] == 100 && (64..=127).contains(&o[1])) // CGNAT
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // benchmarking
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)) // IETF protocol assignments
        }
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_public(IpAddr::V4(Ipv4Addr::from(v4))),
            None => !(v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() || v6.is_unique_local() || v6.is_unicast_link_local()),
        },
    }
}

fn is_local_name(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    !h.contains('.')
        || matches!(h.as_str(), "localhost" | "local" | "ip6-localhost")
        || [".localhost", ".local", ".internal", ".intranet", ".lan", ".home", ".home.arpa", ".private", ".corp", ".test", ".invalid"]
            .iter()
            .any(|s| h.ends_with(s))
}

/// Resolve `host`, and only if every address is public.
async fn resolve_public(host: &str, port: u16) -> Result<IpAddr, String> {
    let target = format!("{host}:{port}");
    let addrs: Vec<SocketAddr> = tokio::task::spawn_blocking(move || {
        use std::net::ToSocketAddrs;
        target.to_socket_addrs().map(|i| i.collect::<Vec<_>>()).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    match addrs.first() {
        None => Err("no address".into()),
        Some(a) if addrs.iter().all(|x| is_public(x.ip())) => Ok(a.ip()),
        Some(_) => Err("resolves to a private address".into()),
    }
}

/// GET a public page. → (final URL after redirects, body up to 1 MiB).
///
/// Refuses anything that is not http(s) on a public address: loopback, private
/// and link-local ranges, and names that resolve to them. The address checked
/// is the one connected to (pinned — no second lookup to rebind).
pub async fn fetch(url: &str) -> Result<(String, String), String> {
    let mut current = normalize_url(url)?;
    for _ in 0..=MAX_HOPS {
        let host = current.host_str().unwrap_or_default().trim_matches(['[', ']']).to_string();
        let port = current.port_or_known_default().unwrap_or(80);
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(TIMEOUT);
        match host.parse::<IpAddr>() {
            Ok(ip) => {
                if !is_public(ip) {
                    return Err("not a public address".into());
                }
            }
            Err(_) => {
                if is_local_name(&host) {
                    return Err("not a public host".into());
                }
                let addr = resolve_public(&host, port).await?;
                builder = builder.resolve(&host, SocketAddr::new(addr, port));
            }
        }
        let client = builder.build().map_err(|e| e.to_string())?;
        let resp = client
            .get(current.clone())
            .header("user-agent", UA)
            .header("accept", "text/html")
            .send()
            .await
            .map_err(|e| format!("{host} unreachable: {e}"))?;
        match resp.status().as_u16() {
            301 | 302 | 303 | 307 | 308 => {
                let loc = resp.headers().get("location").and_then(|v| v.to_str().ok()).ok_or("redirect without a target")?;
                current = normalize_url(current.join(loc).map_err(|e| e.to_string())?.as_str())?;
                continue;
            }
            s if !(200..300).contains(&s) => return Err(format!("{host} HTTP {s}")),
            _ => {}
        }
        let mut resp = resp;
        let mut body: Vec<u8> = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
            let room = MAX_BYTES - body.len();
            body.extend_from_slice(&chunk[..chunk.len().min(room)]);
            if body.len() >= MAX_BYTES {
                break;
            }
        }
        return Ok((current.to_string(), String::from_utf8_lossy(&body).to_string()));
    }
    Err("too many redirects".into())
}

fn clean(s: &str) -> String {
    static TAGS: OnceLock<regex::Regex> = OnceLock::new();
    let stripped = rx(&TAGS, r"(?s)<[^>]*>").replace_all(s, " ");
    crate::connectors::enrich::unescape(&stripped).split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn attrs_of(s: &str) -> std::collections::HashMap<String, String> {
    static ATTR: OnceLock<regex::Regex> = OnceLock::new();
    rx(&ATTR, r#"(?is)([a-z_:\-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#)
        .captures_iter(s)
        .map(|c| {
            let v = c.get(2).or_else(|| c.get(3)).or_else(|| c.get(4)).map(|m| m.as_str()).unwrap_or("");
            (c[1].to_ascii_lowercase(), crate::connectors::enrich::unescape(v))
        })
        .collect()
}

fn meta(html: &str, key: &str) -> Option<String> {
    static META: OnceLock<regex::Regex> = OnceLock::new();
    rx(&META, r#"(?is)<meta\s+(?:property|name)\s*=\s*"([^"]+)"\s+content\s*=\s*"([^"]*)""#)
        .captures_iter(html)
        .find(|c| c[1].eq_ignore_ascii_case(key))
        .map(|c| clean(&c[2]))
        .filter(|s| !s.is_empty())
}

fn hcard_name(html: &str) -> Option<String> {
    static HCARD: OnceLock<regex::Regex> = OnceLock::new();
    rx(&HCARD, r#"(?is)<[a-z][^>]*class\s*=\s*"[^"]*\bp-name\b[^"]*"[^>]*>(.*?)</[a-z]"#)
        .captures(html)
        .map(|c| clean(&c[1]))
        .filter(|s| !s.is_empty())
}

const ASSET_EXT: &[&str] = &[".png", ".jpg", ".jpeg", ".gif", ".svg", ".webp", ".bmp", ".css", ".js"];
const PLACEHOLDER_DOMAINS: &[&str] = &[
    "example.com", "example.org", "example.net", "domain.com", "yourdomain.com", "email.com",
    "yoursite.com", "website.com", "sitename.com", "company.com", "localhost",
];
const PLACEHOLDER_LOCALS: &[&str] = &[
    "email", "your-email", "your_email", "email-address", "emailaddress", "yourname", "your-name", "name", "firstname",
    "lastname", "address", "username", "your", "you", "e-mail", "enter-email", "emailhere", "mail",
];

/// Not a template leftover, not a filename with an @ in it. `addr` is lower-cased.
fn valid_email(addr: &str) -> bool {
    let Some((local, domain)) = addr.split_once('@') else { return false };
    let tld_ok = domain.rsplit('.').next().is_some_and(|t| t.len() >= 2 && t.chars().all(char::is_alphabetic));
    // one letter before the @ is a dummy in a code sample, never a contact line
    (2..=64).contains(&local.len())
        && !ASSET_EXT.iter().any(|x| addr.ends_with(x))
        && !PLACEHOLDER_LOCALS.contains(&local)
        && !PLACEHOLDER_DOMAINS.contains(&domain)
        && !domain.starts_with("example.")
        && !domain.starts_with("yourdomain.")
        && tld_ok
}

fn normalise_phone(s: &str) -> Option<String> {
    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    (8..=15).contains(&digits.len()).then(|| format!("+{digits}"))
}

fn push_unique<T: PartialEq>(v: &mut Vec<T>, x: T, cap: usize) {
    if !v.contains(&x) && v.len() < cap {
        v.push(x);
    }
}

/// Read one page: names, contact details, the profiles it links.
pub fn parse(url: &str, html: &str) -> SiteFacts {
    static TITLE: OnceLock<regex::Regex> = OnceLock::new();
    static A: OnceLock<regex::Regex> = OnceLock::new();
    static EMAIL: OnceLock<regex::Regex> = OnceLock::new();
    static PHONE: OnceLock<regex::Regex> = OnceLock::new();
    let base = normalize_url(url).ok();
    let bare = |h: &str| h.trim_start_matches("www.").to_ascii_lowercase();
    let site_host = base.as_ref().and_then(|b| b.host_str()).map(bare);
    let text = crate::connectors::enrich::unescape(&html.replace("&commat;", "@").replace("&#64;", "@").replace("&#x40;", "@"));
    let mut f = SiteFacts {
        url: url.to_string(),
        title: rx(&TITLE, r"(?is)<title[^>]*>(.*?)</title>").captures(&text).map(|c| clean(&c[1])).filter(|s| !s.is_empty()),
        author: meta(&text, "author").or_else(|| hcard_name(&text)),
        description: meta(&text, "description"),
        ..Default::default()
    };

    for c in rx(&EMAIL, r"(?i)\b[a-z0-9._%+\-']+@[a-z0-9.\-]+\.[a-z]{2,}\b").captures_iter(&text) {
        let addr = c[0].to_ascii_lowercase();
        if valid_email(&addr) {
            push_unique(&mut f.emails, addr, 10);
        }
    }
    for c in rx(&PHONE, r"\+[\d\s.\-()]{7,23}\d").captures_iter(&text) {
        if let Some(p) = normalise_phone(&c[0]) {
            push_unique(&mut f.phones, p, 5);
        }
    }

    for a in rx(&A, r"(?is)<a\s+([^>]+)>").captures_iter(&text) {
        let attrs = attrs_of(&a[1]);
        let Some(href) = attrs.get("href").map(String::as_str).map(str::trim).filter(|h| !h.is_empty()) else { continue };
        let flag = |k: &str, needle: &str| attrs.get(k).is_some_and(|v| v.split_whitespace().any(|t| t.eq_ignore_ascii_case(needle)));
        let claim = flag("rel", "me") || flag("class", "u-url") || attrs.get("itemprop").is_some_and(|v| v.eq_ignore_ascii_case("sameAs"));
        let (scheme, rest) = href.split_once(':').map(|(s, r)| (s.to_ascii_lowercase(), r)).unwrap_or((String::new(), href));
        match scheme.as_str() {
            "mailto" => {
                let addr = rest.split('?').next().unwrap_or("").to_ascii_lowercase();
                if valid_email(&addr) {
                    push_unique(&mut f.emails, addr, 10);
                }
            }
            "tel" => {
                if let Some(p) = normalise_phone(rest) {
                    push_unique(&mut f.phones, p, 5);
                }
            }
            "http" | "https" | "" => {
                let Some(abs) = base.as_ref().and_then(|b| b.join(href).ok()) else { continue };
                if !matches!(abs.scheme(), "http" | "https") || abs.host_str().map(bare) == site_host {
                    continue; // other schemes, and the site's own pages
                }
                if let Some((platform, handle)) = crate::connectors::namesearch::profile_from_url(abs.as_str()) {
                    match f.socials.iter().position(|(p, h, _)| *p == platform && *h == handle) {
                        Some(i) => f.socials[i].2 |= claim,
                        None if f.socials.len() < 30 => f.socials.push((platform, handle, claim)),
                        None => {}
                    }
                }
            }
            _ => {}
        }
    }

    // the site's own pages: listed, so that a reader follows them instead of guessing addresses
    static INNER: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(base) = base.as_ref() {
        for c in rx(&INNER, r"(?is)<a\s+([^>]+)>(.*?)</a>").captures_iter(&text) {
            let attrs = attrs_of(&c[1]);
            let Some(href) = attrs.get("href").map(String::as_str).map(str::trim).filter(|h| !h.is_empty()) else { continue };
            if href.starts_with('#') {
                continue;
            }
            let Ok(mut abs) = base.join(href) else { continue };
            if !matches!(abs.scheme(), "http" | "https") || abs.host_str().map(bare) != site_host {
                continue;
            }
            let path = abs.path().to_ascii_lowercase();
            if path == base.path() || ASSET_EXT.iter().any(|x| path.ends_with(x)) || path.starts_with("/cdn-cgi/") {
                continue;
            }
            abs.set_fragment(None);
            abs.set_query(None);
            if f.links.iter().any(|(u, _)| u == abs.as_str()) || f.links.len() >= 24 {
                continue;
            }
            let words = clean(&c[2]);
            let label = if words.is_empty() { attrs.get("title").cloned().unwrap_or_default() } else { words };
            f.links.push((abs.to_string(), label.chars().take(60).collect()));
        }
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><head><title>Alexei Brown — maker</title>
<meta name="author" content="Alexei Brown">
<meta name="description" content="Software, maps and radios.">
</head><body>
<p>Write to Alexei@Qalarc.ai or abuse@example.com. <img src="/img/hero@2x.png" srcset="shot.jpg">
<a href="mailto:hello@qalarc.ai?subject=hi">mail</a> <a href="mailto:your.email@example.com">form</a></p>
<a href="https://github.com/qalarc" rel="me noopener">code</a>
<a href="https://x.com/qalarc">x</a>
<a href="https://bsky.app/profile/qalarc.bsky.social" rel="me">bsky</a>
<a href="https://www.flickr.com/photos/other/">pics</a>
<a href="/about" rel="me">about me</a>
<a href="https://qalarc.ai/blog/post" itemprop="sameAs">post</a>
<a href="tel:+61 400 000 001">call</a>
<a href="https://www.linkedin.com/in/alexei-brown/">work</a>
<p class="p-name">Alexei  Brown</p>
<p>Built in 2024. Phone +61 2 9255 1234, fax +1-800 (555) 0199.</p>
</body></html>"#;

    #[test]
    fn reads_names_contacts_and_the_owners_own_claims() {
        let f = parse("https://qalarc.ai/", PAGE);
        assert_eq!(f.title.as_deref(), Some("Alexei Brown — maker"));
        assert_eq!(f.author.as_deref(), Some("Alexei Brown"));
        assert_eq!(f.description.as_deref(), Some("Software, maps and radios."));
        assert_eq!(f.emails, ["alexei@qalarc.ai", "hello@qalarc.ai"], "lower-cased; placeholders and image names dropped");
        assert_eq!(f.phones, ["+61400000001", "+61292551234", "+18005550199"]);
        let by = |p: &str| f.socials.iter().find(|(x, _, _)| x == p).map(|(_, h, me)| (h.clone(), *me));
        assert_eq!(by("github.com"), Some(("qalarc".into(), true)));
        assert_eq!(by("x.com"), Some(("qalarc".into(), false)), "a plain link is not a claim");
        assert_eq!(by("bsky.app"), Some(("qalarc.bsky.social".into(), true)));
        assert_eq!(by("linkedin.com"), Some(("alexei-brown".into(), false)));
        assert!(f.socials.iter().all(|(p, _, _)| p != "qalarc.ai"), "links back to the site itself are not profiles");
        assert!(f.socials.iter().all(|(_, h, _)| h != "post"), "the site's own paths are not handles");
        assert_eq!(f.socials.len(), 4);
    }

    #[test]
    fn a_h_card_stands_in_for_the_author_meta() {
        static NO_META: OnceLock<regex::Regex> = OnceLock::new();
        let html = rx(&NO_META, r#"(?is)<meta\s+name\s*=\s*"author"\s+content\s*=\s*"[^"]*""#).replace(PAGE, "");
        let f = parse("https://qalarc.ai/", &html);
        assert_eq!(f.author.as_deref(), Some("Alexei Brown"));
    }

    #[test]
    fn obfuscated_addresses_are_left_alone() {
        let f = parse("https://x.example", "<p>alex [at] x.example · noreply@x.example · Firstname@example.com · A.Brown+osint@Lastname.example · a@b.com</p>");
        assert_eq!(f.emails, ["noreply@x.example", "a.brown+osint@lastname.example"], "template names and a code sample's dummy are dropped, real ones kept");
    }

    #[test]
    fn the_other_pages_of_the_site_are_listed() {
        let html = r##"<title>Home</title>
<a href="/about">About us</a> <a href="/about#team">the team</a> <a href="/blog/post?utm=x">A post</a>
<a href="https://qalarc.ai/contact/">Contact</a> <a href="/">Home</a> <a href="/assets/js/app.js">app</a>
<a href="https://github.com/qalarc">code</a> <a href="mailto:hi@qalarc.ai">mail</a> <a href="#top">top</a>
<a href="/legal" title="Legal">&copy; 2026</a>"##;
        let f = parse("https://qalarc.ai/", html);
        assert_eq!(
            f.links,
            [
                ("https://qalarc.ai/about".to_string(), "About us".to_string()),
                ("https://qalarc.ai/blog/post".to_string(), "A post".to_string()),
                ("https://qalarc.ai/contact/".to_string(), "Contact".to_string()),
                ("https://qalarc.ai/legal".to_string(), "&copy; 2026".to_string()),
            ],
            "the site's own pages once each, without fragments or queries; not the page itself, an asset or another site"
        );
        assert_eq!(parse("https://x.example", "<a href='/a'>a</a>").emails, Vec::<String>::new(), "an address-less page reads the same");
    }

    #[test]
    fn only_public_addresses_are_fetched() {
        for ip in ["127.0.0.1", "10.1.2.3", "192.168.1.1", "169.254.169.254", "100.64.0.1", "0.0.0.0", "::1", "fe80::1", "fd00::1", "::ffff:127.0.0.1", "192.0.2.1"] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "8.8.8.8", "2606:4700::1111"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
        assert!(is_local_name("localhost") && is_local_name("nas.local") && is_local_name("router") && is_local_name("a.home.arpa"));
        assert!(!is_local_name("qalarc.ai") && !is_local_name("xn--nxasmq6b.xn--j1amh"));
        assert_eq!(normalize_url("ftp://x.example/a").err().as_deref(), Some("\"ftp\" is not fetched"));
        assert_eq!(normalize_url("javascript:alert(1)").err().as_deref(), Some("\"javascript\" is not fetched"));
        assert_eq!(normalize_url("https://x.example/a#top").unwrap().as_str(), "https://x.example/a");
    }
}
