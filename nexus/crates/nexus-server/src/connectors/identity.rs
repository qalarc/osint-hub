//! Identity-confidence scoring — "does this handle belong to this person?"
//!
//! A scanner can only say a profile EXISTS for a handle. Whether that profile
//! is the subject's is a separate judgement, made here from corroborating
//! signals rather than from how many sites lit up (a common handle like
//! `johnf` hits 300 sites and proves nothing).
//!
//!   +55  supplied by the analyst (origin = provided)
//!   +45  vouched for by a profile of the subject (origin = linked) — unless
//!        that profile shows someone else's name, which is worth −45 instead
//!   +45  found by searching the name, and the profile shows that name
//!   +30  a profile of the handle shows the person's name
//!   +35  handle == email local-part (+20 fuzzy)
//!   +30  gravatar profile links a platform the handle is on
//!   +25  email is registered on a platform the handle is on
//!   +15  handle contains the full name (+6 one token)
//!   −25  same platforms light up for most sibling candidates (collisions) —
//!        only −10 once a profile of the handle shows the name, and not at all
//!        for a name-search hit confirmed that way: a platform being popular
//!        says nothing about *existence*, and is no answer to a published name
//!   −20  bare first/last name — collisions almost certain
//!   −35  the handle is the name plus another word ("brendaneich-sudo") —
//!        most often a fan, parody or backup account
//!   −45  a profile of the handle shows a different person's name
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

/// A `uses` edge joins the person and the identifier, whoever drew it.
pub fn joined_by_use(g: &nexus_core::Graph, person_id: &str, id: &str) -> bool {
    g.edges
        .iter()
        .any(|r| r.rel == "uses" && ((r.src == person_id && r.dst == id) || (r.dst == person_id && r.src == id)))
}

/// Given for the person at intake: a `uses` edge between them that intake
/// drew. That word stands whatever a later step stamped on the identifier.
pub fn given_at_intake(g: &nexus_core::Graph, person_id: &str, id: &str) -> bool {
    g.edges.iter().any(|r| {
        r.rel == "uses"
            && ((r.src == person_id && r.dst == id) || (r.dst == person_id && r.src == id))
            && r.source.as_deref() == Some("intake")
    })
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

    // Whose name each handle's profiles show, and which handle a profile
    // belongs to (a "linked" handle is vouched for by the profile it was
    // found on). A conflict is either a shown name that is the subject's
    // neither, or the one enrichment recorded as such (`name_conflict`).
    let norm = |u: &str| u.trim().trim_end_matches('/').to_lowercase();
    let mut handle_of_profile: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut conflicts: std::collections::HashMap<String, Vec<(String, String)>> = std::collections::HashMap::new();
    for c in candidates {
        for p in profiles_of(g, &c.id) {
            if let Some(u) = p.data.get("url").and_then(|x| x.as_str()) {
                handle_of_profile.entry(norm(u)).or_insert_with(|| c.id.clone());
            }
            let platform = p.data.get("platform").or_else(|| p.data.get("host")).and_then(|x| x.as_str()).unwrap_or("");
            let other = p
                .data
                .get("name_conflict")
                .and_then(|x| x.as_str())
                .or_else(|| {
                    p.data
                        .get("display_name")
                        .and_then(|d| d.as_str())
                        .filter(|d| super::enrich::looks_like_person(d) && !same_person_name(d, &name))
                })
                .map(String::from);
            if let Some(n) = other {
                conflicts.entry(c.id.clone()).or_default().push((platform.to_string(), n));
            }
        }
    }
    let dedup = |items: Vec<String>| -> Vec<String> { items.into_iter().collect::<std::collections::BTreeSet<_>>().into_iter().collect() };

    let mut out = Vec::new();
    for c in candidates {
        let mut signals: Vec<Value> = Vec::new();

        // origin
        match origin_of(c) {
            "provided" => signal(&mut signals, "supplied by the analyst".into(), 55),
            "linked" => {
                let found_on = c.data.get("linked_via").and_then(|x| x.as_str()).and_then(|u| handle_of_profile.get(&norm(u))).cloned();
                let stranger = found_on.is_some_and(|s| s != c.id && conflicts.contains_key(&s));
                if stranger {
                    signal(&mut signals, "linked from a profile that shows another person's name".into(), -45);
                } else {
                    signal(&mut signals, "vouched for by a profile of the subject".into(), 45);
                }
            }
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
        for p in &profiles {
            let Some(display) = p.data.get("display_name").and_then(|d| d.as_str()) else {
                continue;
            };
            if super::enrich::looks_like_person(display) && same_person_name(display, &name) {
                shows_name = true;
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
        if let Some(list) = conflicts.get(&c.id) {
            let names = dedup(list.iter().map(|(_, n)| format!("“{n}”")).collect());
            let platforms = dedup(list.iter().map(|(p, _)| p.clone()).filter(|p| !p.is_empty()).collect());
            signal(
                &mut signals,
                format!("profile on {} shows another person's name — {}", platforms.join(", "), names.join(", ")),
                -45,
            );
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
        // the strongest link an address gives: the subject's own e-mail signs
        // this account's commits — whoever runs the account holds that address.
        // An address merely listed on a website gives no such word.
        if let Some(addr) = c.data.get("linked_via").and_then(Value::as_str).and_then(|v| v.strip_prefix("github-commits:")) {
            let own = emails_of(g, &person.id).into_iter().any(|e| {
                e.label.eq_ignore_ascii_case(addr)
                    && (e.data.get("origin").and_then(Value::as_str) != Some("derived") || given_at_intake(g, &person.id, &e.id))
            });
            if own {
                signal(&mut signals, format!("the subject's own e-mail {addr} signs this account's commits"), 40);
            }
        }

        // name tokens inside the handle — and the strongest naming evidence
        // there is: the handle IS the name ("brendaneich" for Brendan Eich)
        let lc = c.label.to_lowercase();
        let squeeze = |s: &str| s.chars().filter(|ch| ch.is_alphanumeric()).collect::<String>().to_lowercase();
        let sq = squeeze(&lc);
        let nsq = squeeze(&name);
        let exact = name_tokens.len() >= 2 && sq == nsq;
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
        // the name plus another word ("brendaneich-sudo") is most often a fan,
        // parody or backup account — never read it as the person's own
        if !exact && name_tokens.len() >= 2 && !nsq.is_empty() {
            let extra = sq.find(&nsq).map(|i| {
                let mut rest = format!("{}{}", &sq[..i], &sq[i + nsq.len()..]);
                rest.retain(|ch| ch.is_alphabetic()); // a number is not a word
                rest
            });
            if let Some(w) = extra.filter(|w| w.chars().count() >= 3) {
                signal(&mut signals, format!("handle adds the word “{w}” to the name — often a fan, parody or backup account"), -35);
            }
        }

        // collision penalties
        let bare = !exact && token_hits.len() == 1 && !lc.contains(['.', '_', '-']) && name_tokens.contains(&lc);
        if bare {
            signal(&mut signals, "bare first/last name — collisions almost certain".into(), -20);
        }
        let hot_hits: Vec<&String> = hits.iter().filter(|p| hot(p)).collect();
        let by_name_search = origin_of(c) == "name_search" && c.data.get("name_match").and_then(|m| m.as_bool()).unwrap_or(false);
        // a popular platform says nothing about *existence*; once the handle's
        // own profiles publish the name that is the evidence, and it is not
        // discounted — fully so for a name-search hit confirmed that way
        let discount = if by_name_search && shows_name {
            0
        } else if shows_name {
            -10
        } else {
            -25
        };
        if !hot_hits.is_empty() && origin_of(c) != "provided" && discount != 0 {
            signal(
                &mut signals,
                format!(
                    "{} platform(s) light up for most candidates too{}",
                    hot_hits.len(),
                    if discount == -10 { " — but a profile of this handle shows the name" } else { "" }
                ),
                discount,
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

    /// The strongest link an address gives: the subject's own e-mail signs an
    /// account's commits. An address a website merely listed gives no such word.
    #[test]
    fn an_account_the_subjects_own_address_signs_commits_for_is_theirs() {
        let store = nexus_core::Store::open_memory().unwrap();
        let c = store.create_case("t", "", &[]).unwrap();
        let person = store.add_entity(&c.id, NewEntity::new(EType::Person, "Alexei Brown")).unwrap().entity;
        let mk = |etype, label: &str, data: Value| {
            store.add_entity(&c.id, NewEntity::new(etype, label).with_data(data)).unwrap().entity
        };
        let mut nodes = vec![person.clone()];
        let mut edges = Vec::new();
        for (login, addr, origin) in [("team-qalarc", "team@qalarc.com", "provided"), ("info-user", "info@example.org", "derived")] {
            let mail = mk(EType::Email, addr, json!({"origin": origin}));
            let h = mk(EType::Username, login, json!({"origin": "linked", "linked_via": format!("github-commits:{addr}")}));
            for e in [
                store.add_relation(NewRelation::new(&c.id, &person.id, &mail.id, "uses")).unwrap(),
                store.add_relation(NewRelation::new(&c.id, &person.id, &h.id, "uses")).unwrap(),
            ] {
                edges.push(e);
            }
            nodes.extend([mail, h]);
        }
        let g = Graph { nodes, edges };
        let scored = score(&g, &person, None, &[], &[], &handles_of(&g, &person.id));
        let by = |l: &str| scored.iter().find(|s| s.label == l).unwrap();
        let own = by("team-qalarc");
        assert!(own.signals.iter().any(|s| s["signal"] == "the subject's own e-mail team@qalarc.com signs this account's commits"), "{own:?}");
        assert_eq!(own.verdict, "likely-match", "{own:?}");
        let listed = by("info-user");
        assert!(listed.signals.iter().all(|s| s["signal"].as_str().is_none_or(|t| !t.contains("signs this account's commits"))), "{listed:?}");
        assert!(listed.score < 75, "{listed:?}");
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

    /// A handle linked to a person, with its profiles: `(platform, url, data)`.
    #[allow(clippy::too_many_arguments)]
    fn add_handle(
        store: &nexus_core::Store,
        case: &str,
        person: &Entity,
        label: &str,
        origin: &str,
        data: Value,
        profiles: &[(&str, &str, Value)],
        nodes: &mut Vec<Entity>,
        edges: &mut Vec<nexus_core::Relation>,
    ) -> Entity {
        let mut data = data;
        data["origin"] = json!(origin);
        let h = store
            .add_entity(case, NewEntity::new(EType::Username, label).with_data(data))
            .unwrap()
            .entity;
        for (platform, url, pdata) in profiles {
            let mut pdata = pdata.clone();
            pdata["platform"] = json!(platform);
            pdata["url"] = json!(url);
            let p = store
                .add_entity(case, NewEntity::new(EType::SocialProfile, &format!("{label} @ {platform}")).with_data(pdata))
                .unwrap()
                .entity;
            edges.push(store.add_relation(NewRelation::new(case, &h.id, &p.id, "has_profile")).unwrap());
            nodes.push(p);
        }
        edges.push(store.add_relation(NewRelation::new(case, &person.id, &h.id, "uses")).unwrap());
        nodes.push(h.clone());
        h
    }

    fn person_case(name: &str) -> (nexus_core::Store, String, Entity) {
        let store = nexus_core::Store::open_memory().unwrap();
        let c = store.create_case("t", "", &[]).unwrap();
        let person = store.add_entity(&c.id, NewEntity::new(EType::Person, name)).unwrap().entity;
        (store, c.id, person)
    }

    /// The self-proof: a name search finds "qalarc" for Alexei Brown and a
    /// second platform publishes the name — while GitHub and Hugging Face also
    /// light up for every pattern guess. Popular platforms must not cancel it.
    #[test]
    fn a_name_search_hit_confirmed_on_a_second_platform_is_likely_despite_popular_platforms() {
        let (store, case, person) = person_case("Alexei Brown");
        let (mut nodes, mut edges) = (vec![person.clone()], Vec::new());
        add_handle(
            &store, &case, &person, "qalarc", "name_search", json!({"name_match": true}),
            &[
                ("github.com", "https://github.com/qalarc", json!({"display_name": "Qalarc"})),
                ("huggingface.co", "https://huggingface.co/qalarc", json!({"display_name": "Alexei Brown"})),
            ],
            &mut nodes, &mut edges,
        );
        for guess in ["abrown", "browna", "alexeib"] {
            add_handle(
                &store, &case, &person, guess, "derived", json!({}),
                &[
                    ("github.com", &format!("https://github.com/{guess}"), json!({})),
                    ("huggingface.co", &format!("https://huggingface.co/{guess}"), json!({})),
                ],
                &mut nodes, &mut edges,
            );
        }
        let g = Graph { nodes, edges };
        let scored = score(&g, &person, None, &[], &[], &handles_of(&g, &person.id));
        assert_eq!(scored[0].label, "qalarc", "{scored:?}");
        assert_eq!(scored[0].verdict, "likely-match", "{:?}", scored[0]);
        assert!(scored[0].signals.iter().all(|s| s["weight"] != -25), "{:?}", scored[0]);
        assert!(scored[1..].iter().all(|s| s.verdict == "noise"), "{scored:?}");
    }

    /// Enrichment records a stranger's name as `name_conflict`; it used to be
    /// ignored and the stranger outranked the subject's real account.
    #[test]
    fn a_recorded_name_conflict_is_a_strong_negative_and_names_the_stranger() {
        let (store, case, person) = person_case("Alexei Brown");
        let (mut nodes, mut edges) = (vec![person.clone()], Vec::new());
        add_handle(
            &store, &case, &person, "alexeib", "derived", json!({}),
            &[("github.com", "https://github.com/alexeib", json!({"name_conflict": "Alexei Baevski"}))],
            &mut nodes, &mut edges,
        );
        let g = Graph { nodes, edges };
        let scored = score(&g, &person, None, &[], &[], &handles_of(&g, &person.id));
        assert_eq!(scored[0].verdict, "noise", "{scored:?}");
        let text = scored[0].signals.iter().map(|s| s["signal"].as_str().unwrap_or("").to_string()).collect::<Vec<_>>().join(" | ");
        assert!(text.contains("Alexei Baevski"), "{text}");
    }

    /// A handle spawned from a stranger's profile page gets no voucher; one
    /// spawned from the subject's own profile does.
    #[test]
    fn a_handle_linked_from_a_strangers_profile_gets_no_voucher() {
        let (store, case, person) = person_case("Alexei Brown");
        let (mut nodes, mut edges) = (vec![person.clone()], Vec::new());
        add_handle(
            &store, &case, &person, "qalarc", "provided", json!({}),
            &[("github.com", "https://github.com/qalarc", json!({"display_name": "Qalarc"}))],
            &mut nodes, &mut edges,
        );
        add_handle(
            &store, &case, &person, "alexeib", "derived", json!({}),
            &[("github.com", "https://github.com/alexeib", json!({"name_conflict": "Alexei Baevski"}))],
            &mut nodes, &mut edges,
        );
        add_handle(
            &store, &case, &person, "alexei_baevski", "linked",
            json!({"linked_via": "https://github.com/alexeib/"}), &[],
            &mut nodes, &mut edges,
        );
        add_handle(
            &store, &case, &person, "fivelidz", "linked",
            json!({"linked_via": "https://github.com/qalarc"}), &[],
            &mut nodes, &mut edges,
        );
        let g = Graph { nodes, edges };
        let scored = score(&g, &person, None, &[], &[], &handles_of(&g, &person.id));
        let stranger = scored.iter().find(|s| s.label == "alexei_baevski").unwrap();
        assert_eq!(stranger.verdict, "noise", "{stranger:?}");
        assert!(stranger.signals.iter().any(|s| s["weight"] == -45), "{stranger:?}");
        let own = scored.iter().find(|s| s.label == "fivelidz").unwrap();
        assert!(own.score >= 45 && own.verdict == "possible-match", "{own:?}");
    }

    /// "brendaneich-sudo" publishes the name — it is still a parody account.
    /// A number is not a word: "brendaneich2" is not read that way.
    #[test]
    fn a_handle_that_adds_a_word_to_the_name_is_not_taken_for_the_person() {
        let (store, case, person) = person_case("Brendan Eich");
        let (mut nodes, mut edges) = (vec![person.clone()], Vec::new());
        for label in ["brendaneich-sudo", "brendaneich2"] {
            add_handle(
                &store, &case, &person, label, "name_search", json!({"name_match": true}),
                &[("github.com", &format!("https://github.com/{label}"), json!({"display_name": "Brendan Eich"}))],
                &mut nodes, &mut edges,
            );
        }
        let g = Graph { nodes, edges };
        let scored = score(&g, &person, None, &[], &[], &handles_of(&g, &person.id));
        let parody = scored.iter().find(|s| s.label == "brendaneich-sudo").unwrap();
        assert_eq!(parody.verdict, "possible-match", "{parody:?}");
        assert!(parody.signals.iter().any(|s| s["signal"].as_str().is_some_and(|t| t.contains("“sudo”"))), "{parody:?}");
        let numbered = scored.iter().find(|s| s.label == "brendaneich2").unwrap();
        assert_eq!(numbered.verdict, "likely-match", "{numbered:?}");
    }
}
