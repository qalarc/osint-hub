//! Coverage matrix — turns "comprehensive" into a checklist.
//! Curated major-platform list (grounded on sherlock's 400+ site universe,
//! maigret's list, and the hub's tool coverage); per-entity checked/hit state
//! computed from tasks run + evidence URLs on file.

use nexus_core::Store;
use serde_json::{json, Value};

pub struct Platform {
    pub name: &'static str,
    pub domains: &'static [&'static str],
    pub category: &'static str,
}

/// The curated checklist (~45 majors across categories).
pub const PLATFORMS: &[Platform] = &[
    Platform { name: "GitHub", domains: &["github.com"], category: "dev" },
    Platform { name: "GitLab", domains: &["gitlab.com"], category: "dev" },
    Platform { name: "Bitbucket", domains: &["bitbucket.org"], category: "dev" },
    Platform { name: "Docker Hub", domains: &["hub.docker.com"], category: "dev" },
    Platform { name: "npm", domains: &["npmjs.com"], category: "dev" },
    Platform { name: "PyPI", domains: &["pypi.org"], category: "dev" },
    Platform { name: "X / Twitter", domains: &["x.com", "twitter.com"], category: "social" },
    Platform { name: "Instagram", domains: &["instagram.com"], category: "social" },
    Platform { name: "Facebook", domains: &["facebook.com"], category: "social" },
    Platform { name: "TikTok", domains: &["tiktok.com"], category: "social" },
    Platform { name: "Reddit", domains: &["reddit.com"], category: "social" },
    Platform { name: "YouTube", domains: &["youtube.com"], category: "social" },
    Platform { name: "LinkedIn", domains: &["linkedin.com"], category: "professional" },
    Platform { name: "Pinterest", domains: &["pinterest.com"], category: "social" },
    Platform { name: "Twitch", domains: &["twitch.tv"], category: "social" },
    Platform { name: "Telegram", domains: &["t.me"], category: "social" },
    Platform { name: "Threads", domains: &["threads.net"], category: "social" },
    Platform { name: "Bluesky", domains: &["bsky.app"], category: "social" },
    Platform { name: "Mastodon", domains: &["mastodon.social"], category: "social" },
    Platform { name: "Medium", domains: &["medium.com"], category: "blogging" },
    Platform { name: "DeviantArt", domains: &["deviantart.com"], category: "creative" },
    Platform { name: "ArtStation", domains: &["artstation.com"], category: "creative" },
    Platform { name: "Behance", domains: &["behance.net"], category: "creative" },
    Platform { name: "Dribbble", domains: &["dribbble.com"], category: "creative" },
    Platform { name: "Flickr", domains: &["flickr.com"], category: "creative" },
    Platform { name: "500px", domains: &["500px.com"], category: "creative" },
    Platform { name: "Imgur", domains: &["imgur.com"], category: "creative" },
    Platform { name: "SoundCloud", domains: &["soundcloud.com"], category: "music" },
    Platform { name: "Spotify", domains: &["spotify.com"], category: "music" },
    Platform { name: "Vimeo", domains: &["vimeo.com"], category: "music" },
    Platform { name: "Steam", domains: &["steamcommunity.com"], category: "gaming" },
    Platform { name: "Chess.com", domains: &["chess.com"], category: "gaming" },
    Platform { name: "MyAnimeList", domains: &["myanimelist.net"], category: "gaming" },
    Platform { name: "VK", domains: &["vk.com"], category: "social" },
    Platform { name: "OK.ru", domains: &["ok.ru"], category: "social" },
    Platform { name: "Weibo", domains: &["weibo.com"], category: "social" },
    Platform { name: "Douban", domains: &["douban.com"], category: "social" },
    Platform { name: "Keybase", domains: &["keybase.io"], category: "crypto" },
    Platform { name: "Gravatar", domains: &["gravatar.com", "en.gravatar.com"], category: "identity" },
    Platform { name: "Disqus", domains: &["disqus.com"], category: "identity" },
    Platform { name: "Tinder", domains: &["tinder.com", "gotinder.com"], category: "dating" },
    Platform { name: "Badoo", domains: &["badoo.com"], category: "dating" },
    Platform { name: "OkCupid", domains: &["okcupid.com"], category: "dating" },
    Platform { name: "Plenty of Fish", domains: &["pof.com"], category: "dating" },
    Platform { name: "Match", domains: &["match.com"], category: "dating" },
    Platform { name: "Hinge", domains: &["hinge.co"], category: "dating" },
    Platform { name: "Bumble", domains: &["bumble.com"], category: "dating" },
    Platform { name: "Chaturbate", domains: &["chaturbate.com"], category: "adult" },
    Platform { name: "OnlyFans", domains: &["onlyfans.com"], category: "adult" },
    Platform { name: "F3.cool", domains: &["f3.cool"], category: "adult" },
];

/// Tools → which platform categories they cover when a scan runs.
fn tool_covers(tool: &str, category: &str) -> bool {
    match tool {
        "sherlock" | "maigret" => matches!(category, "social" | "dev" | "creative" | "music" | "gaming" | "dating" | "adult" | "blogging" | "professional" | "identity" | "crypto"),
        "holehe" => matches!(category, "social" | "professional" | "dating" | "adult"),
        "revimg" => matches!(category, "social" | "creative" | "professional"),
        "subdomain_discovery" | "domain_to_subdomains" => matches!(category, "dev"),
        _ => false,
    }
}

fn domain_of(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or("")
        .trim_start_matches("www.")
        .to_lowercase()
}

/// Build the coverage report for one entity (and, for persons, its derived
/// candidate handles — their hits count toward coverage).
pub fn coverage_for(
    store: &Store,
    case_id: &str,
    entity_id: &str,
    tasks: &[(String, String, Option<String>)], // (kind, status, target)
) -> Result<Value, String> {
    let entity = store
        .get_entity(entity_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("entity {entity_id} not found"))?;
    // evidence URLs in scope: on the entity itself, or on nodes linked from it
    let g = nexus_core::load_graph(store, case_id).map_err(|e| e.to_string())?;
    let mut urls: Vec<(String, String, f64, bool)> = Vec::new(); // (url, label, conf, noisy)
    // Handles swept by the hub in scope. A sweep made inside an investigation
    // is no task of its own — the hub stamps the handle (`swept_at`) — and
    // until 2026-12-26 only a standalone `hub_scan` task counted here, so the
    // matrix read 0% "run more scans" after every investigation's sweeps.
    let mut swept_in_scope = 0usize;
    let mut note_sweep = |node: &nexus_core::Entity| {
        if node.etype.as_str() == "username" && crate::tasks::already_swept(store, node) {
            swept_in_scope += 1;
        }
    };
    let mut collect = |node: &nexus_core::Entity| {
        if let Some(u) = node.data.get("url").and_then(|u| u.as_str()) {
            urls.push((
                u.to_string(),
                node.label.clone(),
                node.confidence,
                node.data.get("noisy").and_then(|n| n.as_bool()).unwrap_or(false),
            ));
        }
    };
    if let Some(me) = g.nodes.iter().find(|n| n.id == entity_id) {
        collect(me);
        note_sweep(me);
    }
    for edge in &g.edges {
        if edge.src == entity_id {
            if let Some(n) = g.nodes.iter().find(|n| n.id == edge.dst) {
                collect(n);
                note_sweep(n);
                // one more hop (candidate → its hits)
                for e2 in &g.edges {
                    if e2.src == n.id {
                        if let Some(h) = g.nodes.iter().find(|x| x.id == e2.dst) {
                            collect(h);
                        }
                    }
                }
            }
        }
    }

    // tools that actually ran in scope
    let mut tools_run: Vec<String> = Vec::new();
    for (kind, status, target) in tasks {
        if target.as_deref() == Some(entity_id) && status == "done" && !tools_run.contains(kind) {
            tools_run.push(kind.clone());
        }
    }
    let hub_ran = tools_run.iter().any(|k| k == "hub_scan") || swept_in_scope > 0;
    let swept = tools_run.iter().any(|k| k == "person_sweep")
        || g.edges.iter().any(|e| {
            e.src == entity_id
                && g
                    .nodes
                    .iter()
                    .any(|n| n.id == e.dst && n.data.get("method").and_then(|m| m.as_str()) == Some("person_sweep"))
        });
    let flowsint_ran = tools_run.iter().any(|k| k == "flowsint_enrich");

    let mut platforms = Vec::new();
    let mut checked_count = 0usize;
    let mut hit_count = 0usize;
    for p in PLATFORMS {
        // hit: any in-scope url on this platform's domains
        let mut hit: Option<(String, f64, bool)> = None;
        for (url, _label, conf, noisy) in &urls {
            let d = domain_of(url);
            if p.domains.iter().any(|pd| d == *pd || d.ends_with(&format!(".{pd}"))) {
                hit = Some((url.clone(), *conf, *noisy));
                break;
            }
        }
        // checked: a tool that covers this platform's category ran in scope
        let checked = (hub_ran || swept) && tool_covers("sherlock", p.category)
            || flowsint_ran && matches!(p.category, "dev");

        let is_hit = hit.is_some();
        if checked {
            checked_count += 1;
        }
        if is_hit {
            hit_count += 1;
        }
        platforms.push(json!({
            "platform": p.name,
            "category": p.category,
            "checked": checked,
            "hit": is_hit,
            "url": hit.as_ref().map(|(u, _, _)| u.clone()),
            "confidence": hit.as_ref().map(|(_, c, _)| c),
            "noisy": hit.as_ref().map(|(_, _, n)| n),
        }));
    }

    let total = PLATFORMS.len();
    Ok(json!({
        "entity": { "id": entity.id, "label": entity.label, "etype": entity.etype },
        "platforms": platforms,
        "tools_run": tools_run,
        "coverage_pct": (checked_count * 100 / total),
        "hits": hit_count,
        "total": total,
    }))
}
