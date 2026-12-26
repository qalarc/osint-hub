//! A phone number on the open web.
//!
//! What a number says about itself — its country, its type, the range its
//! prefix was assigned to — is read off its digits. Whether anybody
//! *publishes* it is another question, and the only honest way to answer it
//! is to ask a search engine and then read what comes back: asked for one
//! number, an engine happily lists pages about numbers that merely look like
//! it (measured 2026-12-26: a made-up Australian landline returned a
//! Florida sheriff's post and a robocaller warning). So every result is
//! fetched, and counts only when the page's own text carries the number.
//!
//! What is not done: no public page says whether a number is registered with
//! WhatsApp, Telegram or Signal — all three answer the same page for a number
//! that does not exist as for one that does (measured 2026-12-26) — and this
//! code signs in to nothing.

use nexus_core::Store;
use serde_json::{json, Value};

/// A page the search listed, after it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub title: String,
    pub url: String,
    pub state: State,
    /// the number as the page writes it, with a little of the page around it
    pub excerpt: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// the page's text carries the number
    Publishes,
    /// read: another number, or none
    Other,
    /// could not be read — blocked, gone, or refused (a private address)
    Unreadable,
}

#[derive(Debug, Default)]
pub struct Searched {
    /// the forms asked for
    pub queries: Vec<String>,
    /// distinct pages the search listed
    pub listed: usize,
    /// searches that did not answer
    pub failed: usize,
    pub pages: Vec<Page>,
}

/// How many pages one number is worth reading.
const MAX_PAGES: usize = 8;

/// The forms of a number worth asking for, from the hub's facts: the way it
/// is dialled at home, the same digits unspaced, and the international form.
pub fn queries(data: &Value) -> Vec<String> {
    let fact = |k: &str| data.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let mut out = Vec::new();
    if let Some(local) = fact("Local") {
        out.push(format!("\"{local}\""));
    }
    if let Some(raw) = fact("Raw local").filter(|r| r.chars().count() >= 8) {
        out.push(format!("\"{raw}\""));
    }
    if let Some(intl) = fact("International") {
        out.push(format!("\"{intl}\""));
    }
    out
}

/// Does this page carry the number? → the first way it is written, if so.
pub fn published_in(haystack: &str, data: &Value) -> Option<String> {
    let found = matcher(data)?.captures(haystack)?;
    Some(found.get(1).map_or("", |g| g.as_str()).trim().to_string())
}

/// Two spellings are looked for: the number with its country code or its
/// trunk digit ("0400 000 001", "+61 400 000 001", "(02) 9255 1234"), and
/// the national number written the way people write it, with separators
/// ("202 555 0147", "(202) 555-0147"). A bare run of national digits is not
/// enough: order numbers and IDs look like that.
fn matcher(data: &Value) -> Option<regex::Regex> {
    let fact = |k: &str| data.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let local = fact("Local")?;
    let cc = regex::escape(fact("Country code")?.trim_start_matches('+'));
    let groups: Vec<&str> = local.split(|c: char| !c.is_ascii_digit()).filter(|g| !g.is_empty()).collect();
    let (trunk, groups): (String, Vec<String>) = match groups.first().and_then(|g| g.strip_prefix('0')).filter(|r| !r.is_empty()) {
        Some(rest) => ("0".to_string(), std::iter::once(rest).chain(groups[1..].iter().copied()).map(regex::escape).collect()),
        None if !groups.is_empty() => (String::new(), groups.iter().map(|g| regex::escape(g)).collect()),
        None => return None,
    };
    let sep = r"[\s()./–‑-]*";
    let gap = r"[\s()./–‑-]+";
    let tight = groups.join(sep);
    let spaced = groups.join(gap);
    // `regex` has no look-behind: the neighbours are matched and dropped
    let pattern = if trunk.is_empty() {
        format!(r"(?:^|[^0-9])(\+?{cc}{sep}{tight}|(?:\+?{cc}{gap})?{spaced})(?:[^0-9]|$)")
    } else {
        format!(r"(?:^|[^0-9])(\+?{cc}{sep}{trunk}?{tight}|{trunk}{tight}|(?:\+?{cc}{gap})?{spaced})(?:[^0-9]|$)")
    };
    regex::Regex::new(&pattern).ok()
}

/// The page as one place to look in: its visible text first, then its
/// markup with the usual spaces put back — a number can sit in a `tel:` link
/// or a schema.org field that the text drops.
fn haystack(html: &str) -> String {
    let text = crate::agent::html_to_text(html, 400_000);
    let markup = html.replace("&nbsp;", " ").replace("&#160;", " ").replace("&#xA0;", " ");
    format!("{text}\n{markup}")
}

/// A result's address, if it is a page rather than the engine's own redirect
/// to one (those addresses say nothing about where they go).
fn page_url(link: &str) -> Option<String> {
    let (scheme, rest) = link.split_once("://")?;
    if !matches!(scheme, "http" | "https") || rest.is_empty() {
        return None;
    }
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    let redirect = (host.ends_with("google.com") && path.starts_with("goto"))
        || (host.ends_with("bing.com") && path.starts_with("ck/"))
        || (host.ends_with("duckduckgo.com") && path.starts_with("l/"));
    if redirect {
        return None;
    }
    Some(link.trim().split('#').next().unwrap_or("").to_string())
}

/// One key per page: hosts are case-insensitive, as is an empty path.
fn page_key(url: &str) -> String {
    url.split('#').next().unwrap_or(url).trim_end_matches('/').to_ascii_lowercase()
}

/// Ask for each form of the number; keep the distinct pages listed. Pages
/// whose title or snippet already carries the number are read first.
pub async fn find_pages(
    http: &reqwest::Client,
    search: &crate::connectors::websearch::WebSearch,
    data: &Value,
    queries: &[String],
) -> Searched {
    let mut out = Searched { queries: queries.to_vec(), ..Default::default() };
    let mut seen = std::collections::HashSet::new();
    let mut listed: Vec<(String, String, String, bool)> = Vec::new(); // url, title, snippet, names the number
    for q in queries {
        match search.search(http, q, None).await {
            Ok(results) => {
                for r in results {
                    let Some(url) = page_url(&r.link) else { continue };
                    if !seen.insert(page_key(&url)) {
                        continue;
                    }
                    let names = published_in(&format!("{} {}", r.title, r.content), data).is_some();
                    listed.push((url, r.title, r.content, names));
                }
            }
            Err(_) => out.failed += 1,
        }
    }
    out.listed = listed.len();
    listed.sort_by_key(|(_, _, _, names)| !*names);
    for (url, title, _, _) in listed.into_iter().take(MAX_PAGES) {
        out.pages.push(match crate::connectors::website::fetch(&url).await {
            Ok((final_url, html)) => {
                let hay = haystack(&html);
                match published_in(&hay, data) {
                    Some(form) => Page {
                        title: if title.trim().is_empty() { host_of(&final_url) } else { title },
                        url: final_url,
                        state: State::Publishes,
                        excerpt: Some(excerpt(&hay, &form)),
                    },
                    None => Page { title, url: final_url, state: State::Other, excerpt: None },
                }
            }
            Err(_) => Page { title, url, state: State::Unreadable, excerpt: None },
        });
    }
    out
}

fn host_of(url: &str) -> String {
    url.split_once("://").map_or(url, |(_, rest)| rest.split('/').next().unwrap_or(rest)).trim_start_matches("www.").to_string()
}

/// The sentence the number sits in, when there is one.
fn excerpt(hay: &str, form: &str) -> String {
    let Some(at) = hay.find(form) else { return form.to_string() };
    let chars: Vec<char> = hay.chars().collect();
    let at = hay[..at].chars().count();
    let from = at.saturating_sub(70);
    let to = (at + form.chars().count() + 70).min(chars.len());
    let mut s: String = chars[from..to].iter().collect();
    if from > 0 {
        s.insert(0, '…');
    }
    if to < chars.len() {
        s.push('…');
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What came of asking the open web about a number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// this instance has no search key: the search links are for trying by hand
    NotConfigured,
    /// searched lately; that answer stands
    Recent,
    /// searched: the line that says what was found
    Searched(String),
}

impl Outcome {
    /// The line for the log — always worth one.
    pub fn line(&self) -> Option<&str> {
        match self {
            Outcome::NotConfigured => Some("open web: not searched — this instance has no search key; the search links are for trying by hand"),
            Outcome::Recent => None,
            Outcome::Searched(line) => Some(line),
        }
    }
}

/// Search the open web for this number, read what comes back, file what
/// publishes it. No log is taken: the answer is returned and the caller says it.
pub async fn on_the_web(
    http: &reqwest::Client,
    cfg: &crate::config::ConnectorCfg,
    store: &Store,
    case_id: &str,
    phone: &nexus_core::Entity,
) -> Result<Outcome, String> {
    let Some(search) = crate::connectors::websearch::WebSearch::new(cfg) else {
        return Ok(Outcome::NotConfigured);
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let fresh = cfg.websearch_cache_hours * 3600;
    if fresh > 0 {
        if let Some(at) = phone.data.get("web_searched_unix").and_then(Value::as_u64) {
            if now.saturating_sub(at) < fresh {
                return Ok(Outcome::Recent);
            }
        }
    }
    let queries = queries(&phone.data);
    if queries.is_empty() {
        return Ok(Outcome::Recent);
    }
    let found = find_pages(http, &search, &phone.data, &queries).await;
    let publishes = found.pages.iter().filter(|p| p.state == State::Publishes).count();
    let other = found.pages.iter().filter(|p| p.state == State::Other).count();
    let unreadable = found.pages.len() - publishes - other;

    for page in found.pages.iter().filter(|p| p.state == State::Publishes) {
        let host = host_of(&page.url);
        let title = format!("Publishes this number: {}", page.title.chars().take(80).collect::<String>());
        let shown = page.excerpt.clone().unwrap_or_default();
        crate::connectors::hub::add_evidence_once(
            store,
            case_id,
            &phone.id,
            "web_page",
            &title,
            Some(&page.url),
            &shown.chars().take(240).collect::<String>(),
            json!({"source": "phone_web", "state": "publishes", "host": host}),
            0.85,
        )?;
        // the page joins the graph, joined to the number it publishes
        let label = if page.title.trim().is_empty() { host.clone() } else { page.title.chars().take(60).collect::<String>() };
        let site = store.add_entity(
            case_id,
            nexus_core::NewEntity::new(nexus_core::EType::Website, &label).with_data(json!({
                "host": host, "url": page.url, "title": page.title, "source": "phone_web", "publishes": phone.label,
            })),
        )
        .map_err(|e| e.to_string())?;
        let linked = store
            .list_entity_relations(&site.entity.id)
            .map(|rs| rs.iter().any(|r| r.dst == phone.id && r.rel == "mentions"))
            .unwrap_or(false);
        if !linked {
            store
                .add_relation(
                    nexus_core::NewRelation::new(case_id, &site.entity.id, &phone.id, "mentions").with_source("phone_web").with_confidence(0.85),
                )
                .map_err(|e| e.to_string())?;
        }
    }

    let mut data = phone.data.clone();
    if let Some(o) = data.as_object_mut() {
        o.insert("web_searched_at".into(), json!(nexus_core::now_iso()));
        o.insert("web_searched_unix".into(), json!(now));
        o.insert(
            "web".into(),
            json!({
                "queries": found.queries, "listed": found.listed, "read": found.pages.len(),
                "publishes": publishes, "other": other, "unreadable": unreadable, "failed_searches": found.failed,
                "could_not_read": found.pages.iter().filter(|p| p.state == State::Unreadable).map(|p| p.url.clone()).collect::<Vec<_>>(),
            }),
        );
    }
    store
        .update_entity(&phone.id, nexus_core::EntityPatch { label: None, data: Some(data), pinned: None, confidence: None })
        .map_err(|e| e.to_string())?;

    let mut parts = vec![format!("{} form(s) of the number searched", queries.len())];
    if publishes > 0 {
        parts.push(format!("{publishes} page(s) read publish it"));
    } else {
        parts.push("nothing read publishes it".to_string());
    }
    parts.push(format!("{} listed", found.listed));
    if other > 0 {
        parts.push(format!("{other} about other numbers"));
    }
    if unreadable > 0 {
        parts.push(format!("{unreadable} could not be read"));
    }
    if found.failed > 0 {
        parts.push(format!("{} search(es) did not answer", found.failed));
    }
    Ok(Outcome::Searched(format!("open web: {}", parts.join(" · "))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn au_mobile() -> Value {
        json!({"Local": "0400 000 001", "Raw local": "0400000001", "E164": "+61400000001", "International": "+61 400 000 001", "Country code": "+61"})
    }

    #[test]
    fn three_forms_are_asked_for() {
        assert_eq!(queries(&au_mobile()), ["\"0400 000 001\"", "\"0400000001\"", "\"+61 400 000 001\""]);
        assert!(queries(&json!({})).is_empty(), "no facts, nothing to ask");
    }

    #[test]
    fn a_page_publishes_the_number_in_the_ways_it_is_written() {
        let d = au_mobile();
        for text in ["call 0400 000 001 today", "+61400000001", "tel:+61 400 000 001", "(+61) 400 000 001", "61 400000001", "on 4000 0000 1? no: 400 000 001"] {
            assert!(published_in(text, &d).is_some(), "{text}");
        }
        for text in ["order 400000001 shipped", "0400 000 002", "call 029255 1234", "+61 400 000 00", "a400000001", "04000000011"] {
            assert!(published_in(text, &d).is_none(), "{text}");
        }
        // a landline in parentheses, and a number with no trunk digit
        let landline = json!({"Local": "02 9255 1234", "Country code": "+61"});
        assert!(published_in("Phone (02) 9255 1234, fax +1-800-555-0199.", &landline).is_some());
        let us = json!({"Local": "202 555 0147", "Country code": "+1"});
        for text in ["(202) 555-0147", "+1 202 555 0147", "202.555.0147"] {
            assert!(published_in(text, &us).is_some(), "{text}");
        }
        assert!(published_in("ref 2025550147", &us).is_none(), "a bare run of digits is an ID until shown otherwise");
    }

    #[test]
    fn the_markup_is_looked_in_too_and_the_engines_redirects_are_not_pages() {
        let d = au_mobile();
        assert!(published_in(&haystack("<p>Call us</p><a href=\"tel:+61400000001\">now</a>"), &d).is_some());
        assert_eq!(page_url("https://a.example/x?y=1#top").as_deref(), Some("https://a.example/x?y=1"));
        assert_eq!(page_url("https://www.google.com/goto?url=xyz"), None, "the engine's redirect, not a page");
        assert_eq!(page_url("https://www.bing.com/ck/a?!&&p=40a"), None);
        assert_eq!(page_url("https://duckduckgo.com/l/?uddg=x"), None);
        assert_eq!(page_url("https://a.example/l/?page=2").as_deref(), Some("https://a.example/l/?page=2"));
        assert_eq!(page_url("ftp://a.example/x"), None);
        assert_eq!(page_url("A.example/"), None);
        assert_eq!(page_key("https://A.example/"), page_key("https://a.example"));
        assert!(excerpt("Shipping is free. Call 0400 000 001 and ask for Ada. Thanks", "0400 000 001").contains("ask for Ada"));
    }
}
