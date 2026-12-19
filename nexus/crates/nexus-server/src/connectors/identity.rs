//! Identity-confidence scoring — "does this handle belong to this person?"
//!
//! A scanner can only say a profile EXISTS for a handle. Whether that profile
//! is the subject's is a separate judgement, made here from corroborating
//! signals rather than from how many sites lit up (a common handle like
//! `johnf` hits 300 sites and proves nothing).
//!
//!   +55  supplied by the analyst (origin = provided)
//!   +45  vouched for by a profile of the subject (origin = linked)
//!   +45  found by searching the name, and the profile shows that name
//!   +30  a profile of the handle shows the person's name
//!   +35  handle == email local-part (+20 fuzzy)
//!   +30  gravatar profile links a platform the handle is on
//!   +25  email is registered on a platform the handle is on
//!   +15  handle contains the full name (+6 one token)
//!   −25  same platforms light up for most sibling candidates (collisions)
//!   −20  bare first/last name — collisions almost certain
//!   −15  a profile of the handle shows a different person's name
//!
//! Score 0-100 → verdict: ≥70 likely-match, 40-69 possible, <40 noise.

use nexus_core::Entity;
use serde_json::{json, Value};

use super::enrich::same_person_name;

#[derive(Debug, Clone)]
pub struct Scored {
    pub entity_id: String,
    pub label: String,
    pub score: u32,
    pub verdict: &'static str,
    pub signals: Vec<Value>,
}

/// Profiles of a handle: neighbours reached over `has_profile` (or any edge
/// to a social_profile — older cases used `uses`).
pub fn profiles_of(g: &nexus_core::Graph, handle_id: &str) -> Vec<Entity> {
    g.edges
        .iter()
        .filter(|e| e.src == handle_id)
        .filter_map(|e| g.node(&e.dst))
        .filter(|n| matches!(n.etype.as_str(), "social_profile" | "website"))
        .filter(|n| n.data.get("url").is_some())
        .cloned()
        .collect()
}

/// Handles (username / alias entities) linked from a person.
pub fn handles_of(g: &nexus_core::Graph, person_id: &str) -> Vec<Entity> {
    g.edges
        .iter()
        .filter(|e| e.src == person_id)
        .filter_map(|e| g.node(&e.dst))
        .filter(|n| matches!(n.etype.as_str(), "username" | "alias"))
        .cloned()
        .collect()
}

/// Emails linked to a person (either direction).
pub fn emails_of(g: &nexus_core::Graph, person_id: &str) -> Vec<Entity> {
    g.edges
        .iter()
        .filter(|e| e.src == person_id || e.dst == person_id)
        .filter_map(|e| g.node(if e.src == person_id { &e.dst } else { &e.src }))
        .filter(|n| n.etype.as_str() == "email")
        .cloned()
        .collect()
}

fn platforms_of(g: &nexus_core::Graph, handle_id: &str) -> Vec<String> {
    profiles_of(g, handle_id)
        .iter()
        .filter_map(|p| {
            p.data
                .get("platform")
                .or_else(|| p.data.get("host"))
                .and_then(|x| x.as_str())
                .map(String::from)
        })
        .collect()
}

fn strings_of(e: &Entity, key: &str) -> Vec<String> {
    e.data
        .get(key)
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_lowercase())).collect())
        .unwrap_or_default()
}

fn overlaps(hits: &[String], known: &[String]) -> usize {
    hits.iter()
        .filter(|h| known.iter().any(|k| h.contains(k.as_str()) || k.contains(h.as_str())))
        .count()
}

/// Where the handle came from — decides its starting confidence.
pub fn origin_of(handle: &Entity) -> &'static str {
    match handle.data.get("origin").and_then(|o| o.as_str()).unwrap_or("") {
        "provided" => "provided",
        "name_search" => "name_search",
        "linked" => "linked",
        _ => "derived",
    }
}

/// Relation confidence for a freshly linked handle, by origin.
pub fn base_confidence(origin: &str) -> f64 {
    match origin {
        "provided" => 0.9,
        "linked" => 0.8,
        "name_search" => 0.45,
        _ => 0.35,
    }
}

fn signal(signals: &mut Vec<Value>, text: String, weight: i32) {
    signals.push(json!({"signal": text, "weight": weight}));
}

/// Score every candidate handle of one person. `email` / registrations /
/// gravatar accounts may be passed empty — they are then read off the graph
/// (email.data.registrations, gravatar-sourced profiles of the email).
pub fn score(
    g: &nexus_core::Graph,
    person: &Entity,
    email: Option<&Entity>,
    email_registrations: &[String],
    gravatar_accounts: &[String],
    candidates: &[Entity],
) -> Vec<Scored> {
    let name = person.label.clone();
    let name_tokens: Vec<String> = super::enrich::name_tokens(&name).into_iter().filter(|t| t.chars().count() >= 2).collect();

    // anchor email: given, or the first one linked to the person
    let email_ent = email.cloned().or_else(|| emails_of(g, &person.id).into_iter().next());
    let local_part = email_ent
        .as_ref()
        .map(|e| e.label.split('@').next().unwrap_or("").to_lowercase())
        .unwrap_or_default();
    let mut registrations: Vec<String> = email_registrations.to_vec();
    if registrations.is_empty() {
        if let Some(e) = &email_ent {
            registrations = strings_of(e, "registrations");
        }
    }
    let mut gravatar: Vec<String> = gravatar_accounts.to_vec();
    if gravatar.is_empty() {
        if let Some(e) = &email_ent {
            gravatar = g
                .edges
                .iter()
                .filter(|r| r.src == e.id)
                .filter_map(|r| g.node(&r.dst))
                .filter(|n| n.data.get("source").and_then(|s| s.as_str()) == Some("gravatar"))
                .filter_map(|n| n.data.get("platform").and_then(|p| p.as_str()).map(|p| p.to_lowercase()))
                .collect();
        }
    }

    // collision pattern: platforms that light up for most sibling candidates
    let mut platform_counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for c in candidates {
        for p in platforms_of(g, &c.id) {
            *platform_counts.entry(p).or_insert(0) += 1;
        }
    }
    let derived = candidates.iter().filter(|c| origin_of(c) == "derived").count();
    let hot = |p: &str| derived >= 3 && platform_counts.get(p).copied().unwrap_or(0) * 5 >= derived * 3;

    let mut out = Vec::new();
    for c in candidates {
        let mut signals: Vec<Value> = Vec::new();

        // origin
        match origin_of(c) {
            "provided" => signal(&mut signals, "supplied by the analyst".into(), 55),
            "linked" => signal(&mut signals, "vouched for by a verified profile of the subject".into(), 45),
            "name_search" => {
                let matched = c.data.get("name_match").and_then(|m| m.as_bool()).unwrap_or(false);
                signal(
                    &mut signals,
                    if matched {
                        "found by searching the name; profile shows that name".into()
                    } else {
                        "found by searching the name (unconfirmed)".into()
                    },
                    if matched { 45 } else { 12 },
                );
            }
            _ => {}
        }

        // profiles of this handle: shown names
        let profiles = profiles_of(g, &c.id);
        let mut shows_name = false;
        let mut conflict = false;
        for p in &profiles {
            let Some(display) = p.data.get("display_name").and_then(|d| d.as_str()) else {
                continue;
            };
            if super::enrich::looks_like_person(display) {
                if same_person_name(display, &name) {
                    shows_name = true;
                } else {
                    conflict = true;
                }
            }
        }
        if shows_name {
            let platforms: Vec<String> = profiles
                .iter()
                .filter(|p| p.data.get("display_name").and_then(|d| d.as_str()).is_some_and(|d| same_person_name(d, &name)))
                .filter_map(|p| p.data.get("platform").and_then(|x| x.as_str()).map(String::from))
                .collect();
            signal(&mut signals, format!("profile on {} shows the name “{name}”", platforms.join(", ")), 30);
        }
        if conflict {
            signal(&mut signals, "a profile of this handle shows a different person's name".into(), -15);
        }

        // email anchors
        if !local_part.is_empty() {
            let lc = c.label.to_lowercase();
            let strip = |s: &str| s.replace(['.', '_', '-'], "");
            if lc == local_part {
                signal(&mut signals, "handle equals the email local-part".into(), 35);
            } else if strip(&lc) == strip(&local_part) {
                signal(&mut signals, "handle matches the email local-part (fuzzy)".into(), 20);
            }
        }
        let hits = platforms_of(g, &c.id);
        if !gravatar.is_empty() && overlaps(&hits, &gravatar) > 0 {
            signal(&mut signals, "gravatar profile links a platform this handle is on".into(), 30);
        }
        if !registrations.is_empty() && overlaps(&hits, &registrations) > 0 {
            signal(&mut signals, "email registered on a platform this handle is on".into(), 25);
        }

        // name tokens inside the handle — and the strongest naming evidence
        // there is: the handle IS the name ("brendaneich" for Brendan Eich)
        let lc = c.label.to_lowercase();
        let squeeze = |s: &str| s.chars().filter(|ch| ch.is_alphanumeric()).collect::<String>().to_lowercase();
        let exact = name_tokens.len() >= 2 && squeeze(&lc) == squeeze(&name);
        let token_hits: Vec<&String> = name_tokens.iter().filter(|t| lc.contains(t.as_str())).collect();
        if exact {
            signal(&mut signals, "handle is exactly the name".into(), 20);
        } else if !name_tokens.is_empty() && token_hits.len() == name_tokens.len() {
            signal(&mut signals, "handle contains the full name".into(), 15);
        } else if let Some(t) = token_hits.first() {
            signal(&mut signals, format!("handle contains the name token “{t}”"), 6);
        } else if origin_of(c) == "derived" {
            signal(&mut signals, "handle does not contain the name".into(), -10);
        }

        // collision penalties
        let bare = !exact && token_hits.len() == 1 && !lc.contains(['.', '_', '-']) && name_tokens.contains(&lc);
        if bare {
            signal(&mut signals, "bare first/last name — collisions almost certain".into(), -20);
        }
        let hot_hits: Vec<&String> = hits.iter().filter(|p| hot(p)).collect();
        if !hot_hits.is_empty() && origin_of(c) != "provided" {
            // a handle that is literally the name and publishes it is not a
            // pattern guess — the discount is softened for it
            let softened = exact && shows_name;
            signal(
                &mut signals,
                format!(
                    "{} platform(s) light up for most candidates too{}",
                    hot_hits.len(),
                    if softened { " — but this handle is the name itself" } else { "" }
                ),
                if softened { -10 } else { -25 },
            );
        }

        let score = signals
            .iter()
            .filter_map(|s| s.get("weight").and_then(|w| w.as_i64()).map(|w| w as i32))
            .sum::<i32>()
            .clamp(0, 100) as u32;
        let verdict = if score >= 70 {
            "likely-match"
        } else if score >= 40 {
            "possible-match"
        } else {
            "noise"
        };
        out.push(Scored {
            entity_id: c.id.clone(),
            label: c.label.clone(),
            score,
            verdict,
            signals,
        });
    }
    out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.label.cmp(&b.label)));
    out
}

/// Write scores back: onto each handle's data and onto the person→handle
/// relation (its confidence IS the identity confidence).
pub fn apply(store: &nexus_core::Store, person_id: &str, scored: &[Scored]) -> usize {
    let mut applied = 0;
    for s in scored {
        let Ok(Some(cand)) = store.get_entity(&s.entity_id) else {
            continue;
        };
        let mut data = cand.data.clone();
        if let Some(obj) = data.as_object_mut() {
            obj.insert("identity_score".into(), json!(s.score));
            obj.insert("identity_verdict".into(), json!(s.verdict));
            obj.insert("identity_signals".into(), json!(s.signals));
        }
        let _ = store.update_entity(&s.entity_id, nexus_core::EntityPatch {
            label: None,
            data: Some(data),
            pinned: None,
            confidence: None,
        });
        // relation person —uses→ handle
        let rel_id = store
            .list_entity_relations(&s.entity_id)
            .map(|rs| rs.into_iter().find(|r| r.src == person_id && r.dst == s.entity_id).map(|r| r.id))
            .ok()
            .flatten();
        if let Some(id) = rel_id {
            let _ = store.update_relation(
                &id,
                Some(s.score as f64 / 100.0),
                Some(json!({"identity_score": s.score, "verdict": s.verdict})),
            );
            applied += 1;
        }
    }
    applied
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::{EType, Graph, NewEntity, NewRelation};

    fn case() -> (Graph, Entity) {
        let store = nexus_core::Store::open_memory().unwrap();
        let c = store.create_case("t", "", &[]).unwrap();
        let person = store
            .add_entity(&c.id, NewEntity::new(EType::Person, "Alexei Brown"))
            .unwrap()
            .entity;
        let mut nodes = vec![person.clone()];
        let mut edges = Vec::new();
        let mk = |etype, label: &str, data: Value| {
            store.add_entity(&c.id, NewEntity::new(etype, label).with_data(data)).unwrap().entity
        };
        let provided = mk(EType::Username, "qalarc", json!({"origin": "provided"}));
        let derived = mk(EType::Username, "abrown", json!({"origin": "derived", "method": "person_sweep"}));
        let bare = mk(EType::Username, "brown", json!({"origin": "derived", "method": "person_sweep"}));
        for (h, platform, display) in [
            (&provided, "github.com", Some("Alexei Brown")),
            (&derived, "github.com", Some("Someone Else")),
            (&bare, "github.com", None),
        ] {
            let prof = mk(
                EType::SocialProfile,
                &format!("{} @ {platform}", h.label),
                json!({"url": format!("https://{platform}/{}", h.label), "platform": platform, "display_name": display}),
            );
            edges.push(store.add_relation(NewRelation::new(&c.id, &h.id, &prof.id, "has_profile")).unwrap());
            nodes.push(prof);
        }
        for h in [&provided, &derived, &bare] {
            nodes.push(h.clone());
            edges.push(store.add_relation(NewRelation::new(&c.id, &person.id, &h.id, "uses")).unwrap());
        }
        (Graph { nodes, edges }, person)
    }

    #[test]
    fn analyst_supplied_handle_with_name_match_outranks_the_rest() {
        let (g, person) = case();
        let cands = handles_of(&g, &person.id);
        let scored = score(&g, &person, None, &[], &[], &cands);
        assert_eq!(scored.len(), 3);
        assert_eq!(scored[0].label, "qalarc", "{scored:?}");
        assert!(scored[0].score >= 70, "provided + shown name should be a likely match: {:?}", scored[0]);
        let derived = scored.iter().find(|s| s.label == "abrown").unwrap();
        assert!(derived.score < 45, "a different person's name on the profile must cap it: {derived:?}");
        let bare = scored.iter().find(|s| s.label == "brown").unwrap();
        assert_eq!(bare.verdict, "noise", "{bare:?}");
    }

    #[test]
    fn origins_and_base_confidence() {
        let (g, person) = case();
        let cands = handles_of(&g, &person.id);
        assert_eq!(cands.iter().map(origin_of).filter(|o| *o == "derived").count(), 2);
        assert_eq!(base_confidence("provided"), 0.9);
        assert!(base_confidence("derived") < base_confidence("name_search"));
    }

    /// A name search brings back several accounts that all publish the name —
    /// the real one is the handle that IS the name; a pattern variant of it
    /// stays below "likely".
    #[test]
    fn a_handle_that_is_the_name_itself_survives_the_collision_discount() {
        let store = nexus_core::Store::open_memory().unwrap();
        let c = store.create_case("t", "", &[]).unwrap();
        let person = store.add_entity(&c.id, NewEntity::new(EType::Person, "Brendan Eich")).unwrap().entity;
        let mk = |etype, label: &str, data: Value| {
            store.add_entity(&c.id, NewEntity::new(etype, label).with_data(data)).unwrap().entity
        };
        let mut nodes = vec![person.clone()];
        let mut edges = Vec::new();
        let mut handles = Vec::new();
        for (label, origin) in [("BrendanEich", "name_search"), ("brendaneich-sudo", "name_search"), ("beich", "derived"), ("eichb", "derived"), ("breich", "derived")] {
            let found = origin == "name_search";
            let h = mk(EType::Username, label, json!({"origin": origin, "name_match": found}));
            let prof = mk(
                EType::SocialProfile,
                &format!("{label} @ github.com"),
                json!({"url": format!("https://github.com/{label}"), "platform": "github.com", "display_name": found.then_some("Brendan Eich")}),
            );
            edges.push(store.add_relation(NewRelation::new(&c.id, &h.id, &prof.id, "has_profile")).unwrap());
            edges.push(store.add_relation(NewRelation::new(&c.id, &person.id, &h.id, "uses")).unwrap());
            nodes.extend([h.clone(), prof]);
            handles.push(h);
        }
        let g = Graph { nodes, edges };
        let scored = score(&g, &person, None, &[], &[], &handles);
        assert_eq!(scored[0].label, "BrendanEich", "{scored:?}");
        let exact = &scored[0];
        assert_eq!(exact.verdict, "likely-match", "{exact:?}");
        let variant = scored.iter().find(|s| s.label == "brendaneich-sudo").unwrap();
        assert_eq!(variant.verdict, "possible-match", "{variant:?}");
        assert!(exact.score > variant.score, "{exact:?} vs {variant:?}");
    }
}
