//! Exposure assessment — what a stranger can learn about a person, and where
//! it leads.
//!
//! Modelled on how ARTEX reports a penetration test: every exposure class gets
//! a row saying whether it was *examined*, findings carry a severity, the
//! evidence that justifies them and the fix, and **a class with no entry is
//! unexamined, never clean**. Nothing here talks to the network: it reads what
//! the investigation put on file in the case, so the same case always reads
//! the same. A heuristic, 0–100, where 100 is the most exposed: each point
//! traces to a finding, each finding to evidence.

use nexus_core::{Entity, Evidence, Graph, Store};
use serde_json::{json, Value};

use crate::connectors::identity;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Severity {
    Critical = 0,
    High = 1,
    Medium = 2,
    Low = 3,
}

impl Severity {
    fn label(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Exposed,
    Clear,
    NotChecked,
}

struct Class {
    id: &'static str,
    name: &'static str,
    /// Say in the overall score. 0 = listed, never counted (needs a key the instance lacks).
    weight: f64,
    question: &'static str,
}

const CLASSES: &[Class] = &[
    Class { id: "linkage", name: "Linkability", weight: 0.20, question: "Starting from the name alone, how far does the chain reach?" },
    Class { id: "breach", name: "Breach exposure", weight: 0.15, question: "Is the e-mail address in known breaches?" },
    Class { id: "stealer", name: "Infostealer logs", weight: 0.10, question: "Did an infected machine carry the e-mail address?" },
    Class { id: "registrations", name: "E-mail registrations", weight: 0.10, question: "How many services hold an account for the e-mail?" },
    Class { id: "code", name: "Code history", weight: 0.10, question: "Is the e-mail address in public commit history?" },
    Class { id: "footprint", name: "Account footprint", weight: 0.10, question: "How many accounts tie to this person?" },
    Class { id: "disclosure", name: "What accounts state", weight: 0.10, question: "Name, location, photo or employer published on profiles?" },
    Class { id: "website", name: "Personal website", weight: 0.05, question: "Does a site of theirs publish contact details?" },
    Class { id: "image", name: "Photo exposure", weight: 0.05, question: "Where does the photo appear?" },
    Class { id: "web", name: "People-search & web mentions", weight: 0.05, question: "Pages about the person; where the phone number is published" },
];

struct ClassRow {
    outcome: Outcome,
    score: Option<u32>,
    summary: String,
    /// What would let this class be examined.
    needs: Option<String>,
}

struct Finding {
    class: &'static str,
    severity: Severity,
    title: String,
    detail: String,
    remediation: String,
    evidence: Vec<Value>,
    confidence: f64,
}

fn cap(n: usize, per: usize) -> u32 {
    (n.saturating_mul(per)).min(100) as u32
}

/// Comma list, cut at `n` with a "+k more" tail.
fn list(items: &[String], n: usize) -> String {
    let shown: Vec<String> = items.iter().take(n).cloned().collect();
    let more = items.len().saturating_sub(n);
    format!("{}{}", shown.join(", "), if more > 0 { format!(" +{more} more") } else { String::new() })
}

fn unique(items: impl Iterator<Item = String>) -> Vec<String> {
    items.collect::<std::collections::BTreeSet<_>>().into_iter().collect()
}

fn evidence(store: &Store, id: &str) -> Vec<Evidence> {
    store.list_evidence(id).unwrap_or_default()
}

fn links(evs: &[Evidence], n: usize) -> Vec<Value> {
    evs.iter().filter_map(|e| e.url.clone().map(|u| json!({"title": e.title, "url": u}))).take(n).collect()
}

fn is_likely(h: &Entity) -> bool {
    h.data.get("identity_verdict").and_then(Value::as_str) == Some("likely-match")
}

fn str_of<'a>(e: &'a Entity, key: &str) -> Option<&'a str> {
    e.data.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn platform_of<'a>(p: &'a Entity) -> &'a str {
    p.data.get("platform").or_else(|| p.data.get("host")).and_then(Value::as_str).unwrap_or("a platform")
}

fn host_of<'a>(e: &'a Entity) -> &'a str {
    e.data.get("host").and_then(Value::as_str).unwrap_or(&e.label)
}

/// The handles identity has tied to the person, each with its profiles.
fn vouched(g: &Graph, person_id: &str) -> Vec<(Entity, Vec<Entity>)> {
    identity::handles_of(g, person_id)
        .into_iter()
        .filter(|h| is_likely(h))
        .map(|h| {
            let profiles = identity::profiles_of(g, &h.id);
            (h, profiles)
        })
        .collect()
}

/// Is this account the subject's, as far as the case shows? Either it
/// publishes their name, or they vouched for it (a link from their own
/// profile, site or e-mail). The same handle on another platform is a
/// different account — its owner is unverified.
fn confirmed(person: &Entity, handle: &Entity, p: &Entity) -> bool {
    let named = str_of(p, "display_name").is_some_and(|d| crate::connectors::enrich::same_person_name(d, &person.label));
    let vouched_for = matches!(p.data.get("source").and_then(Value::as_str), Some("gravatar") | Some("linked") | Some("website") | Some("github_commits"))
        || handle.data.get("rel_me").and_then(Value::as_bool).unwrap_or(false);
    named || vouched_for
}

fn row(outcome: Outcome, score: Option<u32>, summary: impl Into<String>) -> ClassRow {
    ClassRow { outcome, score, summary: summary.into(), needs: None }
}

fn unchecked(needs: &str) -> ClassRow {
    ClassRow { outcome: Outcome::NotChecked, score: None, summary: String::from("not examined"), needs: Some(needs.to_string()) }
}

fn finding(
    class: &Class,
    severity: Severity,
    title: String,
    detail: String,
    remediation: &str,
    evidence: Vec<Value>,
    confidence: f64,
) -> Finding {
    Finding { class: class.id, severity, title, detail, remediation: remediation.to_string(), evidence, confidence }
}

fn label(score: u32) -> &'static str {
    match score {
        0..=24 => "low",
        25..=49 => "moderate",
        50..=74 => "high",
        _ => "severe",
    }
}

struct Assessor<'a> {
    store: &'a Store,
    g: &'a Graph,
    person: &'a Entity,
}

impl Assessor<'_> {
    fn emails(&self) -> Vec<Entity> {
        identity::emails_of(self.g, &self.person.id)
    }

    fn handles(&self) -> Vec<Entity> {
        identity::handles_of(self.g, &self.person.id)
    }

    /// E-mail addresses that are the person's as far as the case shows — not
    /// guesses taken from an organisation's site or a site naming somebody else.
    fn personal_emails(&self) -> Vec<Entity> {
        // typed in at intake counts, whatever a later step stamped on it
        self.emails()
            .into_iter()
            .filter(|e| e.data.get("origin").and_then(Value::as_str) != Some("derived") || identity::given_at_intake(self.g, &self.person.id, &e.id))
            .collect()
    }

    /// Addresses and numbers on file that only a website vouched for: on the
    /// case, left alone by every check until the analyst confirms one
    /// (`POST /api/entities/{id}/confirm`).
    fn unconfirmed(&self) -> Vec<Entity> {
        self.g
            .nodes
            .iter()
            .filter(|n| matches!(n.etype.as_str(), "email" | "phone"))
            .filter(|n| identity::joined_by_use(self.g, &self.person.id, &n.id))
            .filter(|n| !identity::given_at_intake(self.g, &self.person.id, &n.id))
            .filter(|n| n.data.get("origin").and_then(Value::as_str) == Some("derived"))
            .cloned()
            .collect()
    }

    /// Why no e-mail class could be examined.
    fn no_email(&self, what: &str) -> ClassRow {
        if self.emails().is_empty() {
            unchecked(&format!("add an e-mail address — {what}"))
        } else {
            unchecked("only unconfirmed e-mail addresses are on file — listed on an organisation's site or a site that names somebody else; confirm one to have it checked")
        }
    }

    fn neighbours(&self, id: &str, rel: &str, etype: Option<&str>) -> Vec<Entity> {
        self.g
            .edges
            .iter()
            .filter(|e| e.src == id && e.rel == rel)
            .filter_map(|e| self.g.node(&e.dst))
            .filter(|n| etype.is_none_or(|t| n.etype.as_str() == t))
            .cloned()
            .collect()
    }

    fn used(&self, etype: &str) -> Vec<Entity> {
        self.neighbours(&self.person.id, "uses", Some(etype))
    }

    /// What a website lists: e-mail addresses and phone numbers.
    /// Only what the site vouches for: an organisation's contact details and
    /// guesses taken from a site that names somebody else are left out.
    fn site_contact(&self, w: &Entity) -> (Vec<String>, Vec<String>) {
        let linked = |etype: &str| {
            self.neighbours(&w.id, "mentions", Some(etype))
                .into_iter()
                .filter(|n| n.data.get("origin").and_then(Value::as_str) != Some("derived"))
                .map(|n| n.label)
                .collect::<Vec<String>>()
        };
        (linked("email"), linked("phone"))
    }

    /// Websites reached from the person's vouched profiles.
    fn websites(&self, v: &[(Entity, Vec<Entity>)]) -> Vec<Entity> {
        let mut out: Vec<Entity> = Vec::new();
        for (_, profiles) in v {
            for p in profiles {
                for w in self.neighbours(&p.id, "mentions", Some("website")) {
                    if !out.iter().any(|x| x.id == w.id) {
                        out.push(w);
                    }
                }
            }
        }
        out
    }

    /// (the subject's accounts, same-handle accounts whose owner is unverified) per likely handle.
    fn split(&self, v: &[(Entity, Vec<Entity>)]) -> Vec<(Entity, Vec<Entity>, Vec<Entity>)> {
        v.iter()
            .map(|(h, ps)| {
                let (mine, others): (Vec<Entity>, Vec<Entity>) = ps.iter().cloned().partition(|p| confirmed(self.person, h, p));
                (h.clone(), mine, others)
            })
            .collect()
    }

    fn footprint(&self, c: &Class, v: &[(Entity, Vec<Entity>)], swept: bool) -> (ClassRow, Vec<Finding>) {
        if v.is_empty() {
            return (
                if swept {
                    row(Outcome::Clear, Some(0), "no account could be tied to this person")
                } else {
                    unchecked("no sweep has run — run ◆ investigate on the person")
                },
                Vec::new(),
            );
        }
        let split = self.split(v);
        let accounts: usize = split.iter().map(|(_, mine, _)| mine.len()).sum();
        let others: usize = split.iter().map(|(_, _, o)| o.len()).sum();
        let platforms: Vec<String> = unique(split.iter().flat_map(|(_, mine, _)| mine.iter().map(|p| platform_of(p).to_string())));
        let mut findings = Vec::new();
        if accounts >= 5 {
            findings.push(finding(
                c,
                if accounts >= 20 { Severity::High } else { Severity::Medium },
                format!("{accounts} accounts are confirmed as this person's"),
                format!("On {}.", list(&platforms, 14)),
                "Delete what you no longer use. Every account is a place that confirms who you are — and one more password to leak.",
                Vec::new(),
                0.9,
            ));
        }
        for (h, mine, unverified) in &split {
            let claimed = mine.iter().any(|p| str_of(p, "rel_me").is_some() || p.data.get("rel_me").and_then(Value::as_bool).unwrap_or(false));
            if mine.len() >= 4 || (claimed && mine.len() >= 2) {
                let on: Vec<String> = mine.iter().map(|p| platform_of(p).to_string()).collect();
                findings.push(finding(
                    c,
                    if mine.len() >= 6 { Severity::Medium } else { Severity::Low },
                    format!("“{}” is used on {} confirmed platform(s)", h.label, mine.len()),
                    format!("{}.", list(&on, 12)),
                    "One handle found is every handle found. Vary usernames where you would rather not be followed across sites.",
                    mine.iter().filter_map(|p| str_of(p, "url").map(|u| json!({"title": format!("{} @ {}", h.label, platform_of(p)), "url": u}))).take(6).collect(),
                    0.85,
                ));
            }
            if unverified.len() >= 3 {
                let on: Vec<String> = unverified.iter().map(|p| platform_of(p).to_string()).collect();
                findings.push(finding(
                    c,
                    Severity::Low,
                    format!("“{}” is taken on {} other platform(s) by unverified owners", h.label, unverified.len()),
                    format!("Same handle, not shown to be this person: {}.", list(&on, 12)),
                    "None of these need be yours — but a stranger searching the handle finds them under it. Claim the handle where it matters, and report any that impersonate.",
                    unverified.iter().filter_map(|p| str_of(p, "url").map(|u| json!({"title": format!("{} @ {} (unverified)", h.label, platform_of(p)), "url": u}))).take(6).collect(),
                    0.5,
                ));
            }
        }
        (
            row(
                Outcome::Exposed,
                Some((accounts.saturating_mul(10).saturating_add(others.min(40)) as u32).min(100)),
                format!("{accounts} confirmed · {others} same-handle account(s) of unverified owner"),
            ),
            findings,
        )
    }

    fn disclosure(&self, c: &Class, v: &[(Entity, Vec<Entity>)]) -> (ClassRow, Vec<Finding>) {
        if v.is_empty() {
            return (unchecked("no account is tied to this person yet"), Vec::new());
        }
        let split = self.split(v);
        let owned: Vec<(Entity, Vec<Entity>)> = split.iter().map(|(h, mine, _)| (h.clone(), mine.clone())).collect();
        let v: &[(Entity, Vec<Entity>)] = &owned;
        let profiles: Vec<&Entity> = v.iter().flat_map(|(_, ps)| ps.iter()).collect();
        if profiles.is_empty() {
            return (unchecked("no confirmed account states anything yet — enrich the profiles"), Vec::new());
        }
        let named: Vec<&Entity> = profiles
            .iter()
            .copied()
            .filter(|p| str_of(p, "display_name").is_some_and(|d| crate::connectors::enrich::same_person_name(d, &self.person.label)))
            .collect();
        let located: Vec<&Entity> = profiles.iter().copied().filter(|p| str_of(p, "location").is_some()).collect();
        let avatars = profiles.iter().filter(|p| str_of(p, "avatar").is_some()).count();
        let companies: Vec<String> = unique(
            profiles
                .iter()
                .filter_map(|p| str_of(p, "company").map(String::from))
                .chain(self.neighbours(&self.person.id, "works_at", Some("org")).into_iter().map(|o| o.label)),
        );
        let score = 40 * u32::from(!named.is_empty())
            + 30 * u32::from(!located.is_empty())
            + 15 * u32::from(avatars > 0)
            + 15 * u32::from(!companies.is_empty());
        let url_of = |p: &Entity| str_of(p, "url").map(|u| json!({"title": format!("{} @ {}", p.data["username"].as_str().unwrap_or(""), platform_of(p)), "url": u}));
        let mut findings = Vec::new();
        if !located.is_empty() {
            let places: Vec<String> = unique(located.iter().filter_map(|p| str_of(p, "location").map(String::from)));
            findings.push(finding(
                c,
                Severity::Medium,
                format!("{} account(s) state where this person is", located.len()),
                format!("“{}”.", list(&places, 6)),
                "Remove or generalise the location on profiles that do not need it.",
                located.iter().filter_map(|p| url_of(p)).take(6).collect(),
                0.9,
            ));
        }
        if !named.is_empty() {
            findings.push(finding(
                c,
                Severity::Low,
                format!("the full name is published on {} account(s)", named.len()),
                format!("{}.", list(&named.iter().map(|p| platform_of(p).to_string()).collect::<Vec<_>>(), 10)),
                "A display name is what a search matches. An initial or a handle keeps an account out of a name search.",
                named.iter().filter_map(|p| url_of(p)).take(6).collect(),
                0.9,
            ));
        }
        if !companies.is_empty() {
            findings.push(finding(
                c,
                Severity::Low,
                "an employer is public".into(),
                format!("{}.", list(&companies, 6)),
                "Employer plus name plus location is most of a targeted phishing e-mail.",
                Vec::new(),
                0.8,
            ));
        }
        if avatars > 0 {
            findings.push(finding(
                c,
                Severity::Low,
                format!("a photo is public on {avatars} account(s)"),
                "A photo is searchable in its own right — see Photo exposure.".into(),
                "Use a different picture where you would rather not be found by face.",
                Vec::new(),
                0.8,
            ));
        }
        (
            row(
                if score == 0 { Outcome::Clear } else { Outcome::Exposed },
                Some(score),
                format!(
                    "name on {} · location on {} · photo on {} · employer {}",
                    named.len(),
                    located.len(),
                    avatars,
                    if companies.is_empty() { "private" } else { "public" }
                ),
            ),
            findings,
        )
    }

    fn registrations(&self, c: &Class, emails: &[Entity]) -> (ClassRow, Vec<Finding>) {
        if emails.is_empty() {
            return (self.no_email("nothing checks registrations without one"), Vec::new());
        }
        let checked: Vec<&Entity> = emails.iter().filter(|e| e.data.get("registrations").is_some() || e.data.get("scanned_at").is_some()).collect();
        if checked.is_empty() {
            return (unchecked("the registration check did not run on these addresses"), Vec::new());
        }
        let mut findings = Vec::new();
        let mut total = 0usize;
        for e in &checked {
            let regs: Vec<String> = e
                .data
                .get("registrations")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            if regs.is_empty() {
                continue;
            }
            total += regs.len();
            findings.push(finding(
                c,
                if regs.len() >= 20 { Severity::High } else if regs.len() >= 8 { Severity::Medium } else { Severity::Low },
                format!("{} service(s) hold an account for {}", regs.len(), e.label),
                format!("Sign-up checks answered “already registered”: {}.", list(&regs, 14)),
                "Delete the accounts you no longer use. Each one confirms the address is live, and each is a password that may have leaked.",
                evidence(self.store, &e.id)
                    .iter()
                    .filter(|x| x.title.as_deref().is_some_and(|t| t.contains("registered on")))
                    .take(8)
                    .map(|x| json!({"title": x.title, "url": x.url}))
                    .collect(),
                0.8,
            ));
        }
        (
            if total == 0 {
                row(Outcome::Clear, Some(0), format!("none found on {} address(es)", checked.len()))
            } else {
                row(Outcome::Exposed, Some(cap(total, 5)), format!("{total} registration(s) across {} address(es)", checked.len()))
            },
            findings,
        )
    }

    fn breach(&self, c: &Class, emails: &[Entity]) -> (ClassRow, Vec<Finding>) {
        if emails.is_empty() {
            return (self.no_email("breaches are looked up by address"), Vec::new());
        }
        let mut findings = Vec::new();
        let (mut examined, mut total, mut passwords) = (0usize, 0usize, false);
        for e in emails {
            for ev in evidence(self.store, &e.id)
                .iter()
                .filter(|x| x.raw.get("source").and_then(Value::as_str) == Some("hibp"))
            {
                examined += 1;
                let Some(listed) = ev.raw.get("breaches").and_then(Value::as_array) else { continue };
                if listed.is_empty() {
                    continue;
                }
                total += listed.len();
                let names: Vec<String> = listed
                    .iter()
                    .filter_map(|b| b.get("name").and_then(Value::as_str).map(|n| format!("{n} ({})", b.get("date").and_then(Value::as_str).unwrap_or("?"))))
                    .collect();
                let with_pw = listed.iter().any(|b| b.get("data_classes").is_some_and(|d| d.to_string().contains("Password")));
                passwords |= with_pw;
                findings.push(finding(
                    c,
                    if with_pw { Severity::High } else { Severity::Medium },
                    format!("{} in {} breach(es)", e.label, listed.len()),
                    format!("{}.", list(&names, 10)),
                    "Change the password on any account still using one from that period, and turn on two-factor login.",
                    vec![json!({"title": "Have I Been Pwned", "url": format!("https://haveibeenpwned.com/account/{}", e.label)})],
                    0.95,
                ));
            }
        }
        if examined == 0 {
            return (unchecked("breach lookup needs a Have I Been Pwned key (HIBP_API_KEY) — none is set on this instance"), Vec::new());
        }
        (
            if total == 0 {
                row(Outcome::Clear, Some(0), format!("no breach on record for {examined} address(es)"))
            } else {
                row(Outcome::Exposed, Some(if passwords { 90 } else { 60 }), format!("{total} breach(es) across {examined} address(es)"))
            },
            findings,
        )
    }

    fn stealer(&self, c: &Class, emails: &[Entity]) -> (ClassRow, Vec<Finding>) {
        if emails.is_empty() {
            return (self.no_email("stealer logs are looked up by address"), Vec::new());
        }
        let mut findings = Vec::new();
        let (mut examined, mut devices) = (0usize, 0usize);
        for e in emails {
            for ev in evidence(self.store, &e.id)
                .iter()
                .filter(|x| x.raw.get("source").and_then(Value::as_str) == Some("hudsonrock"))
            {
                examined += 1;
                let rows: Vec<String> = ev
                    .raw
                    .get("devices")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|d| serde_json::from_value::<crate::connectors::hudsonrock::StealerHit>(d.clone()).ok())
                            .map(|h| format!("{} · {} · {} · {}", h.date, h.family, h.os, h.computer))
                            .collect()
                    })
                    .unwrap_or_default();
                if rows.is_empty() {
                    continue;
                }
                devices += rows.len();
                findings.push(finding(
                    c,
                    Severity::Critical,
                    format!("{} infected machine(s) carried {}", rows.len(), e.label),
                    format!("{}.", list(&rows, 6)),
                    "Treat every password saved in that browser as public: change them, sign out everywhere, and check the machine for the stealer.",
                    vec![json!({"title": "Hudson Rock free tools", "url": crate::connectors::hudsonrock::LOOKUP_URL})],
                    0.8,
                ));
            }
        }
        if examined == 0 {
            return (unchecked("the stealer-log lookup did not answer"), Vec::new());
        }
        (
            if devices == 0 {
                row(Outcome::Clear, Some(0), format!("none on record for {examined} address(es)"))
            } else {
                row(Outcome::Exposed, Some(100), format!("{devices} device(s) across {examined} address(es)"))
            },
            findings,
        )
    }

    fn code(&self, c: &Class, emails: &[Entity]) -> (ClassRow, Vec<Finding>) {
        if emails.is_empty() {
            return (self.no_email("commit history is searched by address"), Vec::new());
        }
        let mut findings = Vec::new();
        let (mut examined, mut found) = (0usize, 0usize);
        for e in emails {
            for ev in evidence(self.store, &e.id)
                .iter()
                .filter(|x| x.raw.get("source").and_then(Value::as_str) == Some("github_commit_search"))
            {
                examined += 1;
                let Some(login) = ev.raw.get("login").and_then(Value::as_str) else { continue };
                found += 1;
                let name = ev.raw.get("commit_author_name").and_then(Value::as_str).unwrap_or("—");
                findings.push(finding(
                    c,
                    Severity::High,
                    format!("{} is in public commit history ({login})", e.label),
                    format!("The commits carry the author name “{name}”. Anyone cloning a repository has the address, the account and the name together."),
                    "Use the platform's noreply address for new commits and rewrite the history of old ones (git filter-repo).",
                    vec![json!({"title": format!("github.com/{login}"), "url": format!("https://github.com/{login}/")})],
                    0.85,
                ));
            }
        }
        if examined == 0 {
            return (unchecked("GitHub did not answer the commit search (rate limit) — try later, or set GITHUB_TOKEN"), Vec::new());
        }
        (
            if found == 0 {
                row(Outcome::Clear, Some(0), "no commits signed with these addresses")
            } else {
                row(Outcome::Exposed, Some(80), format!("{found} account(s) commit with these addresses"))
            },
            findings,
        )
    }

    fn website(&self, c: &Class, v: &[(Entity, Vec<Entity>)]) -> (ClassRow, Vec<Finding>) {
        let sites = self.websites(v);
        if sites.is_empty() {
            let listed = v.iter().flat_map(|(_, ps)| ps.iter()).filter(|p| p.data.get("website").is_some()).count();
            return (
                if listed > 0 {
                    unchecked("a profile lists a website that could not be read")
                } else {
                    unchecked("no personal website found — add a domain if there is one")
                },
                Vec::new(),
            );
        }
        let mut findings = Vec::new();
        let mut score = 50u32;
        for w in &sites {
            let (mails, phones) = self.site_contact(w);
            let names_subject = w.data.get("names_subject").and_then(Value::as_bool).unwrap_or(false);
            let org = w.data.get("org").and_then(Value::as_bool).unwrap_or(false);
            let whose = if names_subject { "The site names the person (author metadata). " } else { "" };
            let link = vec![json!({"title": w.data.get("title").and_then(Value::as_str).unwrap_or(host_of(w)), "url": w.data["url"]})];
            if org {
                // the organisation's site: its accounts and contacts are not the person's
                findings.push(finding(
                    c,
                    Severity::Low,
                    format!("{host} is an organisation tied to this person's account", host = host_of(w)),
                    "Its contact details and accounts belong to the organisation — recorded, not counted.".into(),
                    "Nothing personal to remove. The link between the account and the organisation is itself public.",
                    link,
                    0.7,
                ));
                continue;
            }
            if mails.is_empty() && phones.is_empty() {
                findings.push(finding(
                    c,
                    Severity::Low,
                    format!("{} is the person's site", host_of(w)),
                    format!("{whose}No e-mail address or phone number in the page."),
                    "Nothing to remove — but the domain is now tied to the person (registration records, certificates).",
                    link,
                    0.8,
                ));
                continue;
            }
            score = 100;
            let mut detail = whose.to_string();
            if !mails.is_empty() {
                detail.push_str(&format!("{} e-mail address(es): {}. ", mails.len(), list(&mails, 4)));
            }
            if !phones.is_empty() {
                detail.push_str(&format!("{} phone number(s): {}. ", phones.len(), list(&phones, 3)));
            }
            findings.push(finding(
                c,
                Severity::High,
                format!("{} publishes contact details", host_of(w)),
                detail.trim().to_string(),
                "A contact form keeps addresses out of the page source — and out of every scraper that reads it.",
                link,
                0.9,
            ));
        }
        (row(Outcome::Exposed, Some(score), format!("{} site(s) tied to this person", sites.len())), findings)
    }

    /// Where the photo appears — as far as a reverse-image search and a page
    /// check can say. A search lists pages with this image *or ones like it*;
    /// a page carries the photo only when its own markup names the photo's
    /// address (the hub's page check). Everything else it lists is a look-alike
    /// or a page that would not be read: reported as what the search ties to
    /// the face, never as the photo appearing there. A record from before the
    /// check existed (no `page_check` on its rows) is read the same way.
    fn image(&self, c: &Class) -> (ClassRow, Vec<Finding>) {
        let images = self.used("image");
        if images.is_empty() {
            return (unchecked("add a photo URL — reverse-image search needs one"), Vec::new());
        }
        let scanned: Vec<&Entity> = images.iter().filter(|i| i.data.get("scanned_at").is_some()).collect();
        if scanned.is_empty() {
            return (unchecked("the photo has not been searched"), Vec::new());
        }
        let (mut carry, mut alike, mut carry_evs, mut alike_evs) = (Vec::<String>::new(), Vec::<String>::new(), Vec::new(), Vec::new());
        let mut unread = 0usize;
        for i in &scanned {
            let mut seen: Vec<String> = Vec::new();
            // newest row first, so a rescanned page is counted by its latest check
            for e in evidence(self.store, &i.id).into_iter().rev().filter(|e| e.kind == "tool_result") {
                let Some(url) = e.url.clone() else { continue };
                if seen.contains(&url) {
                    continue;
                }
                seen.push(url.clone());
                match e.raw.get("page_check").and_then(Value::as_str) {
                    Some("confirmed") => {
                        carry.push(crate::connectors::hub::host_of(&url));
                        carry_evs.push(e);
                    }
                    Some("blocked" | "error") => {
                        unread += 1;
                        alike_evs.push(e);
                    }
                    _ => {
                        alike.push(crate::connectors::hub::host_of(&url));
                        alike_evs.push(e);
                    }
                }
            }
        }
        let listed = carry.len() + alike.len() + unread;
        let mut findings = Vec::new();
        if !carry.is_empty() {
            findings.push(finding(
                c,
                if carry.len() >= 8 { Severity::Medium } else { Severity::Low },
                format!("{} page(s) carry this photo", carry.len()),
                format!("{}.", list(&unique(carry.iter().cloned()), 12)),
                "Old avatars and press photos keep resurfacing. Ask the sites that matter to take them down.",
                links(&carry_evs, 8),
                0.6,
            ));
        }
        if !alike.is_empty() || unread > 0 {
            findings.push(finding(
                c,
                Severity::Low,
                format!("a reverse-image search ties this photo to {} other page(s)", alike.len() + unread),
                format!(
                    "None of the pages read names the photo's own address — look-alikes, as far as the check can tell: {}. A copy kept under another address would not be seen by it{}.",
                    list(&unique(alike.iter().cloned()), 8),
                    if unread > 0 { format!("; {unread} page(s) could not be read to check") } else { String::new() }
                ),
                "Open the pages that could be this person. A face comparison is not part of this check.",
                links(&alike_evs, 8),
                0.3,
            ));
        }
        // a page that carries the photo weighs; that a search ties the face to others is worth a little
        let mut score = cap(carry.len(), 8);
        if listed > carry.len() {
            score = score.saturating_add(5);
        }
        let not_read = if unread > 0 { format!(" ({unread} could not be read)") } else { String::new() };
        let summary = match (carry.len(), alike.len()) {
            (0, 0) if unread == 0 => String::from("searched: no page listed"),
            (0, a) => format!("{a} page(s) listed with images like it — none names the photo's own address{not_read}"),
            (n, _) => format!("{n} page(s) carry this photo ({listed} listed){not_read}"),
        };
        (
            if listed == 0 { row(Outcome::Clear, Some(0), summary) } else { row(Outcome::Exposed, Some(score), summary) },
            findings,
        )
    }

    /// The shortest route on file from the bare name to the most private fact.
    fn linkage(&self, c: &Class, v: &[(Entity, Vec<Entity>)], swept: bool) -> (ClassRow, Vec<Finding>, Vec<Value>) {
        let mut best: Option<(u8, Vec<Value>)> = None;
        let mut named_accounts = 0usize;
        for (h, profiles) in v {
            let origin = identity::origin_of(h);
            if !matches!(origin, "name_search" | "derived") {
                continue; // supplied by the analyst or reached through an e-mail: not the name alone
            }
            let Some(p) = profiles
                .iter()
                .find(|p| str_of(p, "display_name").is_some_and(|d| crate::connectors::enrich::same_person_name(d, &self.person.label)))
            else {
                continue;
            };
            named_accounts += 1;
            let mut chain = vec![
                json!({"kind": "name", "label": self.person.label}),
                json!({
                    "kind": "account",
                    "label": format!("{} on {}", h.label, platform_of(p)),
                    "url": p.data["url"],
                    "how": if origin == "name_search" { "found by searching the name; the profile publishes it" } else { "a guess from the name; the profile publishes it" },
                }),
            ];
            let mut rank = 1u8;
            let site: Option<Entity> = profiles
                .iter()
                .filter_map(|q| self.neighbours(&q.id, "mentions", Some("website")).into_iter().next())
                .find(|w| w.data.get("org").and_then(Value::as_bool) != Some(true));
            if let Some(w) = site {
                chain.push(json!({"kind": "website", "label": host_of(&w), "url": w.data["url"], "how": "listed on the profile"}));
                rank = 2;
                let (mails, phones) = self.site_contact(&w);
                if !mails.is_empty() {
                    chain.push(json!({"kind": "email", "label": list(&mails, 2), "how": "in the page"}));
                    rank = 3;
                }
                if !phones.is_empty() {
                    chain.push(json!({"kind": "phone", "label": list(&phones, 2), "how": "in the page"}));
                    rank = 4;
                }
            }
            if best.as_ref().is_none_or(|(r, _)| rank > *r) {
                best = Some((rank, chain));
            }
        }
        let route = |chain: &[Value]| {
            chain.iter().map(|s| s["label"].as_str().unwrap_or("")).collect::<Vec<_>>().join(" → ")
        };
        let mut findings = Vec::new();
        let (outcome, score, summary) = match best {
            Some((4, ref chain)) => {
                findings.push(finding(
                    c,
                    Severity::Critical,
                    "From the name alone, the chain reaches a phone number".into(),
                    format!("{}.", route(chain)),
                    "Take the number off the site — or keep the account that lists the site from publishing the name.",
                    chain.iter().filter_map(|s| s["url"].as_str().map(|u| json!({"title": s["label"], "url": u}))).collect(),
                    0.85,
                ));
                (Outcome::Exposed, 100, "name → account → website → phone number".to_string())
            }
            Some((3, ref chain)) => {
                findings.push(finding(
                    c,
                    Severity::High,
                    "From the name alone, the chain reaches an e-mail address".into(),
                    format!("{}.", route(chain)),
                    "A contact form instead of an address keeps the chain from reaching it.",
                    chain.iter().filter_map(|s| s["url"].as_str().map(|u| json!({"title": s["label"], "url": u}))).collect(),
                    0.85,
                ));
                (Outcome::Exposed, 85, "name → account → website → e-mail address".to_string())
            }
            Some((2, ref chain)) => {
                findings.push(finding(
                    c,
                    Severity::Medium,
                    "From the name alone, the chain reaches a personal website".into(),
                    format!("{}.", route(chain)),
                    "The domain is now tied to the person: its registration and certificates are one lookup away.",
                    chain.iter().filter_map(|s| s["url"].as_str().map(|u| json!({"title": s["label"], "url": u}))).collect(),
                    0.8,
                ));
                (Outcome::Exposed, 70, "name → account → website".to_string())
            }
            Some(_) => {
                findings.push(finding(
                    c,
                    Severity::Medium,
                    format!("Searching the name finds {named_accounts} account(s) that publish it"),
                    "Nothing further is on file from those accounts — no website, no contact details.".into(),
                    "A different display name on accounts you would rather keep apart keeps them out of a name search.",
                    Vec::new(),
                    0.8,
                ));
                (Outcome::Exposed, 55, format!("name → {named_accounts} account(s) that publish it"))
            }
            None if swept => (Outcome::Clear, 0, "no account publishing the name was found by search or guess".to_string()),
            None => return (unchecked("no sweep has run — run ◆ investigate on the person"), Vec::new(), Vec::new()),
        };
        (row(outcome, Some(score), summary), findings, best.map(|(_, c)| c).unwrap_or_default())
    }

    /// Web mentions — what the searches of an LLM-led investigation turned
    /// up. Examined once a search has run. A result counts against the subject
    /// only where Jev graded it about them; an ungraded result that carries the
    /// name is a mention, and is reported as one.
    /// The person's own phone numbers: given at intake, or joined to them by a `uses`.
    fn phones(&self) -> Vec<Entity> {
        self.g
            .nodes
            .iter()
            .filter(|n| n.etype.as_str() == "phone" && identity::joined_by_use(self.g, &self.person.id, &n.id))
            .cloned()
            .collect()
    }

    /// Where the phone number appears on the open web. Searched for in its
    /// forms, every result read; a page counts only when its own text carries
    /// the number — an engine asked for one number lists pages about others.
    fn number_web(&self, c: &Class) -> (ClassRow, Vec<Finding>) {
        let phones = self.phones();
        if phones.is_empty() {
            return (unchecked("no phone number on file"), Vec::new());
        }
        let published: Vec<Evidence> = phones
            .iter()
            .flat_map(|p| evidence(self.store, &p.id))
            .filter(|e| {
                e.raw.get("source").and_then(Value::as_str) == Some("phone_web")
                    && e.raw.pointer("/state").and_then(Value::as_str) == Some("publishes")
            })
            .collect();
        let searched = |p: &Entity| p.data.get("web").and_then(Value::as_object).map(|w| w.clone()).is_some();
        let stats: Vec<&serde_json::Map<String, Value>> =
            phones.iter().filter(|p| searched(p)).filter_map(|p| p.data.get("web").and_then(Value::as_object)).collect();
        if published.is_empty() && stats.is_empty() {
            return (
                unchecked("the open web has not been searched for the phone number — it is searched when the number is scanned on an instance with a search key"),
                Vec::new(),
            );
        }
        let forms: usize = stats.iter().filter_map(|w| w.get("queries").and_then(Value::as_array)).map(Vec::len).sum();
        let listed: u64 = stats.iter().filter_map(|w| w.get("listed").and_then(Value::as_u64)).sum();
        let unreadable: Vec<String> = stats.iter().filter_map(|w| w.get("could_not_read").and_then(Value::as_array)).flatten().filter_map(Value::as_str).map(String::from).collect();
        let failed: u64 = stats.iter().filter_map(|w| w.get("failed_searches").and_then(Value::as_u64)).sum();
        let read = format!("{forms} form(s) of the number searched · {listed} page(s) listed");
        if !published.is_empty() {
            let url_of = |e: &Evidence| e.url.clone().or_else(|| e.raw.get("url").and_then(Value::as_str).map(String::from));
            let pages: Vec<Value> = published
                .iter()
                .filter_map(|e| url_of(e).map(|u| json!({"title": e.title, "url": u, "found": e.snippet})))
                .take(8)
                .collect();
            let score = if published.len() >= 3 { 60 } else { 40 };
            return (
                row(Outcome::Exposed, Some(score), format!("{} page(s) publish the phone number — {read}", published.len())),
                vec![finding(
                    c,
                    Severity::Medium,
                    format!("The phone number is published on {} page(s)", published.len()),
                    format!("{read}. Each page was read; the number is in its text."),
                    "A published number is one search away for anyone. Where a page is yours, remove the number or replace it with a form; where it is not, ask the site — most honour a removal request for personal numbers.",
                    pages,
                    0.85,
                )],
            );
        }
        if !unreadable.is_empty() || failed > 0 {
            let mut why = Vec::new();
            if !unreadable.is_empty() {
                why.push(format!("{} listed page(s) could not be read ({})", unreadable.len(), list(&unreadable, 4)));
            }
            if failed > 0 {
                why.push(format!("{failed} search(es) did not answer"));
            }
            return (
                row(Outcome::Exposed, Some(10), format!("nothing read publishes the number — {read}; {}", why.join("; "))),
                vec![finding(
                    c,
                    Severity::Low,
                    "The open web was searched for the phone number; some listed pages could not be read".to_string(),
                    format!("{read}. {}", why.join("; ")),
                    "Open the pages by hand from the number's search links before calling this clean.",
                    unreadable.iter().take(6).map(|u| json!({"title": u, "url": u})).collect(),
                    0.4,
                )],
            );
        }
        (row(Outcome::Clear, Some(0), format!("nothing read publishes the phone number — {read}")), Vec::new())
    }

    /// Mentions found by searching the name.
    fn name_web(&self, c: &Class) -> (ClassRow, Vec<Finding>) {
        let results: Vec<Evidence> = evidence(self.store, &self.person.id)
            .into_iter()
            .filter(|e| e.raw.get("source").and_then(Value::as_str) == Some("web_search"))
            .collect();
        if results.is_empty() {
            return (
                unchecked("no web search has run — an LLM-led investigation (agent_investigate) searches the web; it needs a model key on this instance"),
                Vec::new(),
            );
        }
        let queries = unique(results.iter().filter_map(|e| e.raw.get("query").and_then(Value::as_str).map(String::from)));
        let unit = |n: usize| if n == 1 { "query" } else { "queries" };
        let about: Vec<&Evidence> = results
            .iter()
            .filter(|e| e.raw.pointer("/jev/about_subject").and_then(Value::as_bool) == Some(true) && e.confidence >= 0.8)
            .collect();
        // an ungraded result carries `"jev": null` — no key for it on the instance
        let ungraded: Vec<&Evidence> =
            results.iter().filter(|e| e.raw.get("jev").is_none_or(Value::is_null)).collect();
        if !about.is_empty() {
            let titles: Vec<String> = about.iter().filter_map(|e| e.title.clone()).collect();
            let score = if about.len() >= 3 { 50 } else { 30 };
            let findings = vec![finding(
                c,
                Severity::Low,
                format!("{} web page(s) about the subject, found by searching the name", about.len()),
                format!("Searches run: {}. Pages: {}.", list(&queries, 5), list(&titles, 5)),
                "What is public is public: a removal request belongs with each site. Read each page for details you would rather not have joined to your name.",
                about.iter().filter_map(|e| e.url.clone().map(|u| json!({"title": e.title, "url": u}))).take(6).collect(),
                0.75,
            )];
            return (
                row(
                    Outcome::Exposed,
                    Some(score),
                    format!("{} page(s) about the subject, from {} search result(s) across {} {}", about.len(), results.len(), queries.len(), unit(queries.len())),
                ),
                findings,
            );
        }
        // nothing graded about the subject: the name in a result is a mention, not a match
        let name = self.person.label.to_lowercase();
        let mentions: Vec<&Evidence> = ungraded
            .iter()
            .copied()
            .filter(|e| {
                let text = format!("{} {}", e.title.as_deref().unwrap_or(""), e.snippet.as_deref().unwrap_or("")).to_lowercase();
                !name.is_empty() && text.contains(&name)
            })
            .collect();
        if !mentions.is_empty() {
            let titles: Vec<String> = mentions.iter().filter_map(|e| e.title.clone()).collect();
            let findings = vec![finding(
                c,
                Severity::Low,
                format!("{} search result(s) mention the name — none confirmed to be the subject", mentions.len()),
                format!("Searches run: {}. Pages: {}.", list(&queries, 5), list(&titles, 5)),
                "A mention of a name is not the person: read each before relying on it.",
                mentions.iter().filter_map(|e| e.url.clone().map(|u| json!({"title": e.title, "url": u}))).take(6).collect(),
                0.4,
            )];
            return (
                row(
                    Outcome::Exposed,
                    Some(15),
                    format!("{} result(s) mention the name, unconfirmed; {} {}", mentions.len(), queries.len(), unit(queries.len())),
                ),
                findings,
            );
        }
        if ungraded.is_empty() {
            return (
                row(
                    Outcome::Clear,
                    Some(0),
                    format!("{} search result(s) across {} {} — none about the subject", results.len(), queries.len(), unit(queries.len())),
                ),
                Vec::new(),
            );
        }
        (
            ClassRow {
                outcome: Outcome::NotChecked,
                score: None,
                summary: format!("{} search result(s) on file, none graded", results.len()),
                needs: Some(
                    "a Jev key (JEV_API_KEY) grades each result as about the subject or not; without one, read them in the case".to_string(),
                ),
            },
            Vec::new(),
        )
    }

    /// The open web, for the name and for the number: two reads of one class.
    /// Either alone is examined; where both are, the worse score stands.
    fn web(&self, c: &Class) -> (ClassRow, Vec<Finding>) {
        let (names, mut findings) = self.name_web(c);
        let (numbers, number_findings) = self.number_web(c);
        findings.extend(number_findings);
        let examined = |r: &ClassRow| !matches!(r.outcome, Outcome::NotChecked);
        let score = match (names.score, numbers.score) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        if !examined(&names) && !examined(&numbers) {
            let needs = match (names.needs.clone(), numbers.needs.clone()) {
                (Some(a), Some(b)) => Some(format!("{a}; {b}")),
                (a, b) => a.or(b),
            };
            return (ClassRow { outcome: Outcome::NotChecked, score: None, summary: "not examined".into(), needs }, findings);
        }
        let summary = [names.summary, numbers.summary].into_iter().filter(|s| s != "not examined").collect::<Vec<_>>().join(" · ");
        let outcome = if score.unwrap_or(0) > 0 { Outcome::Exposed } else { Outcome::Clear };
        (row(outcome, score, summary), findings)
    }

    fn run(&self) -> Value {
        let own_mail = self.personal_emails();
        let swept = self.handles().iter().any(|h| h.data.get("swept_at").is_some() || h.data.get("no_sweep").is_some());
        let v = vouched(self.g, &self.person.id);
        let mut rows: Vec<(&Class, ClassRow)> = Vec::new();
        let mut findings: Vec<Finding> = Vec::new();
        let mut chain = Vec::new();
        for c in CLASSES {
            let (r, f) = match c.id {
                "linkage" => {
                    let (r, f, ch) = self.linkage(c, &v, swept);
                    chain = ch;
                    (r, f)
                }
                "breach" => self.breach(c, &own_mail),
                "stealer" => self.stealer(c, &own_mail),
                "registrations" => self.registrations(c, &own_mail),
                "code" => self.code(c, &own_mail),
                "footprint" => self.footprint(c, &v, swept),
                "disclosure" => self.disclosure(c, &v),
                "website" => self.website(c, &v),
                "image" => self.image(c),
                "web" => self.web(c),
                _ => (unchecked("not assessed on this instance"), Vec::new()),
            };
            rows.push((c, r));
            findings.extend(f);
        }
        findings.sort_by_key(|f| f.severity);
        let examined = |r: &ClassRow| r.outcome != Outcome::NotChecked;
        let (mut weight, mut weighted) = (0.0f64, 0.0f64);
        for (c, r) in rows.iter().filter(|(_, r)| examined(r)) {
            weight += c.weight;
            weighted += c.weight * r.score.unwrap_or(0) as f64;
        }
        let score = (weight > 0.0).then(|| (weighted / weight).round() as u32);
        json!({
            "person": {"id": self.person.id, "name": self.person.label},
            "generated_at": nexus_core::now_iso(),
            "score": score,
            "label": score.map(label),
            "examined": rows.iter().filter(|(_, r)| examined(r)).count(),
            "classes": rows
                .iter()
                .map(|(c, r)| {
                    json!({
                        "id": c.id, "name": c.name, "question": c.question, "weight": c.weight,
                        "outcome": match r.outcome { Outcome::Exposed => "exposed", Outcome::Clear => "clear", Outcome::NotChecked => "not_checked" },
                        "score": r.score, "summary": r.summary, "needs": r.needs,
                    })
                })
                .collect::<Vec<_>>(),
            "findings": findings
                .iter()
                .map(|f| {
                    json!({
                        "id": format!("{}-{}", f.class, slug(&f.title)),
                        "class": f.class, "severity": f.severity.label(), "title": f.title, "detail": f.detail,
                        "remediation": f.remediation, "evidence": f.evidence, "confidence": f.confidence,
                        "provenance": "observed",
                    })
                })
                .collect::<Vec<_>>(),
            "chain": chain,
            "gaps": rows
                .iter()
                .filter(|(_, r)| !examined(r))
                .map(|(c, r)| json!({"class": c.id, "name": c.name, "needs": r.needs}))
                .collect::<Vec<_>>(),
            "unconfirmed": self
                .unconfirmed()
                .iter()
                .map(|e| json!({"id": e.id, "label": e.label, "etype": e.etype}))
                .collect::<Vec<_>>(),
            "note": "A heuristic read of what is on file in this case: each point traces to a finding, each finding to evidence. A class marked not examined is not clean.",
        })
    }
}

fn slug(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 40 {
            break;
        }
    }
    out.trim_matches('-').to_string()
}

/// The exposure report for one person in a case.
pub fn assess(store: &Store, case_id: &str, person_id: &str) -> Result<Value, String> {
    let person = store.get_entity(person_id).map_err(|e| e.to_string())?.ok_or_else(|| format!("person {person_id} not found"))?;
    if person.case_id != case_id {
        return Err("person is not in this case".into());
    }
    let g = nexus_core::load_graph(store, case_id).map_err(|e| e.to_string())?;
    Ok(Assessor { store, g: &g, person: &person }.run())
}

/// The report as a document: findings with their fix, the class table, the
/// chain, and what was not examined.
pub fn markdown(r: &Value) -> String {
    let count = |key: &str| r[key].as_array().map(Vec::len).unwrap_or(0);
    let mut out = format!("# Exposure assessment — {}\n\n", r["person"]["name"].as_str().unwrap_or("subject"));
    out.push_str(&format!("_{} · ", r["generated_at"].as_str().unwrap_or("")));
    match r["score"].as_u64() {
        Some(s) => out.push_str(&format!("Exposure {s}/100 ({}) · ", r["label"].as_str().unwrap_or(""))),
        None => out.push_str("Exposure not scored — nothing examined · "),
    }
    out.push_str(&format!("{} finding(s) · {} class(es) not examined_\n\n", count("findings"), count("gaps")));

    out.push_str("## Findings\n\n");
    if count("findings") == 0 {
        out.push_str("Nothing exposed on file.\n\n");
    }
    for f in r["findings"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "### [{}] {}\n\n",
            f["severity"].as_str().unwrap_or("").to_uppercase(),
            f["title"].as_str().unwrap_or("")
        ));
        if let Some(d) = f["detail"].as_str().filter(|d| !d.is_empty()) {
            out.push_str(&format!("{d}\n\n"));
        }
        out.push_str(&format!("**Fix:** {}\n\n", f["remediation"].as_str().unwrap_or("")));
        let cited: Vec<String> = f["evidence"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| e["url"].as_str().map(|u| format!("[{}]({})", e["title"].as_str().unwrap_or(u), u)))
            .collect();
        if !cited.is_empty() {
            out.push_str(&format!("Evidence: {}\n\n", cited.join(" · ")));
        }
    }

    out.push_str("## Exposure by class\n\n");
    for c in r["classes"].as_array().into_iter().flatten() {
        let state = match c["outcome"].as_str() {
            Some("exposed") => c["score"].as_u64().map(|s| format!("{s}/100")).unwrap_or_default(),
            Some("clear") => "clear".into(),
            _ => "not examined".into(),
        };
        out.push_str(&format!("- **{}** — {state}: {}\n", c["name"].as_str().unwrap_or(""), c["summary"].as_str().unwrap_or("")));
    }
    out.push('\n');

    let chain: Vec<&str> = r["chain"].as_array().into_iter().flatten().map(|s| s["label"].as_str().unwrap_or("")).collect();
    if chain.len() > 1 {
        out.push_str(&format!("## The chain\n\n{}\n\n", chain.join(" → ")));
    }
    if count("gaps") > 0 {
        out.push_str("## Not examined\n\n");
        for gap in r["gaps"].as_array().into_iter().flatten() {
            out.push_str(&format!("- **{}** — {}\n", gap["name"].as_str().unwrap_or(""), gap["needs"].as_str().unwrap_or("")));
        }
        out.push('\n');
    }
    out.push_str(&format!("{}\n", r["note"].as_str().unwrap_or("")));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::{EType, NewEntity, NewEvidence, NewRelation};

    fn setup() -> (Store, String) {
        let store = Store::open_memory().unwrap();
        let case = store.create_case("exposure", "", &[]).unwrap();
        (store, case.id)
    }

    fn ent(store: &Store, case: &str, etype: EType, label: &str, data: Value) -> Entity {
        store.add_entity(case, NewEntity::new(etype, label).with_confidence(0.8).with_data(data)).unwrap().entity
    }

    fn rel(store: &Store, case: &str, a: &Entity, b: &Entity, r: &str) {
        store.add_relation(NewRelation::new(case, &a.id, &b.id, r)).unwrap();
    }

    fn ev(store: &Store, case: &str, e: &Entity, title: &str, raw: Value) {
        store.add_evidence(NewEvidence::new(case, &e.id, "tool_result").with_title(title).with_raw(raw)).unwrap();
    }

    fn class<'a>(r: &'a Value, id: &str) -> &'a Value {
        r["classes"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap()
    }

    /// A search result on file for the person, its confidence following the
    /// grading the way it does when an investigation files one.
    fn web_ev(store: &Store, case: &str, p: &Entity, title: &str, url: &str, snippet: &str, jev: Option<Value>) {
        let conf = match jev.as_ref().and_then(|j| j["about_subject"].as_bool()) {
            Some(true) => 0.9,
            Some(false) => 0.1,
            None => 0.5,
        };
        store
            .add_evidence(
                NewEvidence::new(case, &p.id, "web_result")
                    .with_title(title)
                    .with_url(url)
                    .with_snippet(snippet)
                    .with_raw(json!({"source": "web_search", "query": "\"Alexei Brown\"", "jev": jev}))
                    .with_confidence(conf),
            )
            .unwrap();
    }

    #[test]
    fn web_mentions_come_from_search_evidence_and_say_how_sure_they_are() {
        // graded about the subject by Jev
        let (store, case) = setup();
        let p = ent(&store, &case, EType::Person, "Alexei Brown", json!({}));
        web_ev(&store, &case, &p, "A founder's story", "https://news.example.com/a", "Alexei Brown on building a company", Some(json!({"about_subject": true, "confidence": 0.93})));
        web_ev(&store, &case, &p, "A namesake's blog", "https://blog.example.com/b", "Alexei Brown writes about cooking", Some(json!({"about_subject": false, "confidence": 0.88})));
        let r = assess(&store, &case, &p.id).unwrap();
        assert_eq!((class(&r, "web")["outcome"].as_str(), class(&r, "web")["score"].as_u64()), (Some("exposed"), Some(30)));
        assert!(r["findings"].as_array().unwrap().iter().any(|f| f["title"].as_str().unwrap().starts_with("1 web page(s) about the subject")));
        assert_eq!(r["examined"], 1);

        // every result graded, none about the subject
        let (store, case) = setup();
        let p = ent(&store, &case, EType::Person, "Alexei Brown", json!({}));
        web_ev(&store, &case, &p, "Someone else", "https://x.example/c", "Alexei Brown is a common name", Some(json!({"about_subject": false, "confidence": 0.9})));
        let r = assess(&store, &case, &p.id).unwrap();
        assert_eq!((class(&r, "web")["outcome"].as_str(), class(&r, "web")["score"].as_u64()), (Some("clear"), Some(0)));

        // no Jev on the instance: the name in a result is a mention, not a match
        let (store, case) = setup();
        let p = ent(&store, &case, EType::Person, "Alexei Brown", json!({}));
        web_ev(&store, &case, &p, "Alexei Brown — profile", "https://dir.example.com/d", "Contact details for Alexei Brown", None);
        let r = assess(&store, &case, &p.id).unwrap();
        assert_eq!((class(&r, "web")["outcome"].as_str(), class(&r, "web")["score"].as_u64()), (Some("exposed"), Some(15)), "unconfirmed, and said to be");
        assert!(r["findings"].as_array().unwrap().iter().any(|f| f["title"].as_str().unwrap().contains("mention the name")));

        // ungraded and not even the name: unexamined, with what would examine it
        let (store, case) = setup();
        let p = ent(&store, &case, EType::Person, "Alexei Brown", json!({}));
        web_ev(&store, &case, &p, "Unrelated", "https://u.example.com/e", "Nothing to do with anyone", None);
        let r = assess(&store, &case, &p.id).unwrap();
        assert_eq!(class(&r, "web")["outcome"], "not_checked");
        assert!(class(&r, "web")["needs"].as_str().unwrap().contains("JEV_API_KEY"));
    }

    #[test]
    fn a_number_on_the_open_web_is_read_by_its_pages_not_by_its_results() {
        // searched in its forms, every page read, none publishes it: examined, clear
        let (store, case) = setup();
        let p = ent(&store, &case, EType::Person, "Alexei Brown", json!({}));
        let phone = ent(
            &store,
            &case,
            EType::Phone,
            "+61400000001",
            json!({"origin": "provided", "web": {"queries": ["a", "b", "c"], "listed": 10, "read": 8, "publishes": 0, "other": 8, "unreadable": 0,
                "failed_searches": 0, "could_not_read": []}}),
        );
        rel(&store, &case, &p, &phone, "uses");
        let r = assess(&store, &case, &p.id).unwrap();
        assert_eq!((class(&r, "web")["outcome"].as_str(), class(&r, "web")["score"].as_u64()), (Some("clear"), Some(0)));
        assert!(class(&r, "web")["summary"].as_str().unwrap().contains("nothing read publishes the phone number"));

        // a page whose text carries the number
        ev(
            &store,
            &case,
            &phone,
            "Publishes this number: A club's contact page",
            json!({"source": "phone_web", "state": "publishes", "url": "https://club.example/contact", "snippet": "Call 0400 000 001"}),
        );
        let r = assess(&store, &case, &p.id).unwrap();
        assert_eq!((class(&r, "web")["outcome"].as_str(), class(&r, "web")["score"].as_u64()), (Some("exposed"), Some(40)));
        let f = r["findings"].as_array().unwrap().iter().find(|f| f["title"].as_str() == Some("The phone number is published on 1 page(s)")).expect("the finding");
        assert_eq!(f["severity"], "medium");
        assert_eq!(f["evidence"][0]["url"], "https://club.example/contact");

        // listed but unreadable: said so, and not called clean
        let (store, case) = setup();
        let p = ent(&store, &case, EType::Person, "Alexei Brown", json!({}));
        let phone = ent(
            &store,
            &case,
            EType::Phone,
            "+61400000001",
            json!({"origin": "provided", "web": {"queries": ["a"], "listed": 3, "read": 3, "publishes": 0, "other": 2, "unreadable": 1,
                "failed_searches": 0, "could_not_read": ["https://wall.example/x"]}}),
        );
        rel(&store, &case, &p, &phone, "uses");
        let r = assess(&store, &case, &p.id).unwrap();
        assert_eq!((class(&r, "web")["outcome"].as_str(), class(&r, "web")["score"].as_u64()), (Some("exposed"), Some(10)));
        assert!(r["findings"].as_array().unwrap().iter().any(|f| f["title"].as_str().unwrap().contains("could not be read")));

        // never searched for: unexamined, with what would examine it
        let (store, case) = setup();
        let p = ent(&store, &case, EType::Person, "Alexei Brown", json!({}));
        let phone = ent(&store, &case, EType::Phone, "+61400000001", json!({"origin": "provided"}));
        rel(&store, &case, &p, &phone, "uses");
        let r = assess(&store, &case, &p.id).unwrap();
        assert_eq!(class(&r, "web")["outcome"], "not_checked");
        assert!(class(&r, "web")["needs"].as_str().unwrap().contains("phone number"));
    }

    #[test]
    fn an_address_typed_in_at_intake_stays_the_subjects_whatever_a_later_step_stamped() {
        let (store, case) = setup();
        let p = ent(&store, &case, EType::Person, "Alexei Brown", json!({}));
        // intake drew the edge; a website pivot then re-labelled the address as its own find
        let mail = ent(
            &store,
            &case,
            EType::Email,
            "team@qalarc.com",
            json!({"origin": "derived", "registrations": ["protonmail.ch"], "scanned_at": "2026-12-22T00:00:00Z"}),
        );
        store
            .add_relation(NewRelation::new(&case, &p.id, &mail.id, "uses").with_confidence(0.9).with_source("intake"))
            .unwrap();
        let r = assess(&store, &case, &p.id).unwrap();
        let by_name = |r: &Value, name: &str| r["classes"].as_array().unwrap().iter().find(|c| c["name"] == name).cloned().unwrap();
        assert_eq!(by_name(&r, "E-mail registrations")["outcome"], "exposed", "{r}");
        assert!(r["unconfirmed"].as_array().unwrap().is_empty(), "nothing left to confirm: {r}");

        // without that word from the analyst it is a website's claim, and stays unexamined
        let (store, case) = setup();
        let p = ent(&store, &case, EType::Person, "Alexei Brown", json!({}));
        let mail = ent(&store, &case, EType::Email, "info@example.org", json!({"origin": "derived", "registrations": ["x.com"]}));
        store
            .add_relation(NewRelation::new(&case, &p.id, &mail.id, "uses").with_confidence(0.5).with_source("website"))
            .unwrap();
        let r = assess(&store, &case, &p.id).unwrap();
        assert_eq!(by_name(&r, "E-mail registrations")["outcome"], "not_checked", "{r}");
        assert_eq!(r["unconfirmed"][0]["label"], "info@example.org", "listed for the analyst to confirm: {r}");
    }

    #[test]
    fn a_subject_with_everything_on_file() {
        let (store, case) = setup();
        let p = ent(&store, &case, EType::Person, "Alexei Brown", json!({}));
        let mail = ent(
            &store, &case, EType::Email, "alexei@qalarc.ai",
            json!({"registrations": ["github.com", "gitlab.com", "instagram.com", "adobe.com", "discord.com"], "scanned_at": "2026-12-20T00:00:00Z"}),
        );
        rel(&store, &case, &p, &mail, "uses");
        ev(&store, &case, &mail, "HIBP: 2 breaches", json!({"source": "hibp", "breaches": [
            {"name": "LinkedIn", "date": "2012-05-05", "data_classes": ["Passwords"]}, {"name": "Ashley Madison", "date": "2015-07-19"}]}));
        ev(&store, &case, &mail, "Infostealer logs: 1 infected device(s) carried this e-mail", json!({"source": "hudsonrock", "devices": [
            {"computer": "DESKTOP-1", "os": "Windows 10", "date": "2024/05/13 02:34:56", "family": "Lumma", "ips": 1}]}));
        ev(&store, &case, &mail, "GitHub: “qalarc” commits with this e-mail", json!({"source": "github_commit_search", "login": "qalarc", "commit_author_name": "Alexei Brown", "found": true}));

        let h = ent(&store, &case, EType::Username, "qalarc", json!({"origin": "name_search", "identity_verdict": "likely-match", "identity_score": 95, "swept_at": "2026-12-20T00:00:00Z"}));
        rel(&store, &case, &p, &h, "uses");
        let gh = ent(&store, &case, EType::SocialProfile, "qalarc @ github.com", json!({
            "platform": "github.com", "url": "https://github.com/qalarc", "username": "qalarc", "display_name": "Alexei Brown",
            "location": "Sydney", "avatar": "https://avatars.githubusercontent.com/u/1", "website": "https://qalarc.ai", "company": "Qalarc"}));
        rel(&store, &case, &h, &gh, "has_profile");
        let gl = ent(&store, &case, EType::SocialProfile, "qalarc @ gitlab.com", json!({"platform": "gitlab.com", "url": "https://gitlab.com/qalarc", "username": "qalarc"}));
        rel(&store, &case, &h, &gl, "has_profile");
        let site = ent(&store, &case, EType::Website, "qalarc.ai", json!({"host": "qalarc.ai", "url": "https://qalarc.ai/", "title": "Alexei Brown", "names_subject": true}));
        rel(&store, &case, &gh, &site, "mentions");
        let phone = ent(&store, &case, EType::Phone, "+61400000001", json!({"origin": "linked"}));
        rel(&store, &case, &p, &phone, "uses");
        rel(&store, &case, &site, &mail, "mentions");
        rel(&store, &case, &site, &phone, "mentions");
        let img = ent(&store, &case, EType::Image, "https://qalarc.ai/me.jpg", json!({"url": "https://qalarc.ai/me.jpg", "scanned_at": "2026-12-20T00:00:00Z", "pages": 3, "listed": 3}));
        rel(&store, &case, &p, &img, "uses");
        for host in ["news.example.com", "blog.example.net", "forum.example.org"] {
            let url = format!("https://{host}/a-post");
            store
                .add_evidence(NewEvidence::new(&case, &img.id, "tool_result").with_title("revimg: yandex").with_url(&url).with_raw(json!({"page_check": "confirmed", "photo_on_page": true})))
                .unwrap();
        }

        let r = assess(&store, &case, &p.id).unwrap();
        for (id, outcome, score) in [
            ("linkage", "exposed", 100),
            ("breach", "exposed", 90),
            ("stealer", "exposed", 100),
            ("registrations", "exposed", 25),
            ("code", "exposed", 80),
            ("footprint", "exposed", 11), // one confirmed account ×10, one same-handle account ×1
            ("disclosure", "exposed", 100),
            ("website", "exposed", 100),
            ("image", "exposed", 24),
        ] {
            assert_eq!((class(&r, id)["outcome"].as_str(), class(&r, id)["score"].as_u64()), (Some(outcome), Some(score)), "{id}");
        }
        assert_eq!(class(&r, "web")["outcome"], "not_checked", "no web search has run");
        let chain: Vec<&str> = r["chain"].as_array().unwrap().iter().map(|s| s["kind"].as_str().unwrap()).collect();
        assert_eq!(chain, ["name", "account", "website", "email", "phone"]);
        let sev: Vec<&str> = r["findings"].as_array().unwrap().iter().map(|f| f["severity"].as_str().unwrap()).collect();
        assert_eq!(sev[..2], ["critical", "critical"], "worst first: {sev:?}");
        assert_eq!(r["score"], json!(75), "weighted over the examined classes only (the web class now carries 0.05, taken from linkability)");
        let titles: Vec<&str> = r["findings"].as_array().unwrap().iter().map(|f| f["title"].as_str().unwrap()).collect();
        assert!(!titles.iter().any(|t| t.starts_with("2 accounts")), "a same-handle account is not the person's: {titles:?}");
        assert_eq!(class(&r, "footprint")["summary"], "1 confirmed · 1 same-handle account(s) of unverified owner");
        assert_eq!(r["label"], "severe");
        assert_eq!(r["gaps"].as_array().unwrap().len(), 1);
        let md = markdown(&r);
        assert!(md.starts_with("# Exposure assessment — Alexei Brown"), "{md}");
        assert!(md.contains("### [CRITICAL] From the name alone, the chain reaches a phone number"));
        assert!(md.contains("Alexei Brown → qalarc on github.com → qalarc.ai → alexei@qalarc.ai → +61400000001"));
    }

    /// A reverse-image search lists pages with this image or ones like it. Only
    /// a page whose own markup names the photo's address carries it; the rest
    /// are reported as what the search ties the face to — never as the photo
    /// appearing there (2026-12-23: 15 look-alikes read as "15 pages carry this
    /// photo", 100/100).
    #[test]
    fn look_alikes_are_not_pages_that_carry_the_photo() {
        let (store, case) = setup();
        let p = ent(&store, &case, EType::Person, "Rowan Vale", json!({}));
        let img = ent(
            &store,
            &case,
            EType::Image,
            "https://media.licdn.com/dms/image/v2/ABC/photo",
            json!({"url": "https://media.licdn.com/dms/image/v2/ABC/photo", "scanned_at": "2026-12-23T00:00:00Z"}),
        );
        rel(&store, &case, &p, &img, "uses");
        let row = |url: &str, check: Option<&str>| {
            let mut e = NewEvidence::new(&case, &img.id, "tool_result").with_title("revimg: yandex").with_url(url);
            if let Some(c) = check {
                e = e.with_raw(json!({"page_check": c, "photo_on_page": c == "confirmed"}));
            }
            store.add_evidence(e).unwrap();
        };
        for i in 0..9 {
            row(&format!("https://lookalike{i}.example/a"), Some("up"));
        }
        row("https://walled.example/in/someone", Some("blocked"));
        // from before the check existed: listed, not known to carry
        row("https://old.example/page", None);

        let r = assess(&store, &case, &p.id).unwrap();
        let image = class(&r, "image");
        assert_eq!((image["outcome"].as_str(), image["score"].as_u64()), (Some("exposed"), Some(5)), "{image}");
        assert_eq!(image["summary"], "10 page(s) listed with images like it — none names the photo's own address (1 could not be read)");
        let titles = |r: &Value| -> Vec<String> { r["findings"].as_array().unwrap().iter().map(|f| f["title"].as_str().unwrap().to_string()).collect() };
        assert_eq!(titles(&r).iter().filter(|t| t.starts_with("a reverse-image search ties this photo to")).count(), 1, "{:?}", titles(&r));
        assert!(!titles(&r).iter().any(|t| t.contains("carry this photo")), "{:?}", titles(&r));
        assert!(!markdown(&r).contains("carry this photo"));

        // one page does carry it
        row("https://press.example.org/rowan", Some("confirmed"));
        let r = assess(&store, &case, &p.id).unwrap();
        let image = class(&r, "image");
        assert_eq!((image["outcome"].as_str(), image["score"].as_u64()), (Some("exposed"), Some(13)), "{image}");
        assert_eq!(image["summary"], "1 page(s) carry this photo (12 listed) (1 could not be read)");
        assert!(titles(&r).iter().any(|t| t == "1 page(s) carry this photo"), "{:?}", titles(&r));
    }

    #[test]
    fn a_bare_subject_is_unexamined_never_clean() {
        let (store, case) = setup();
        let p = ent(&store, &case, EType::Person, "Nobody Yet", json!({}));
        let r = assess(&store, &case, &p.id).unwrap();
        assert!(r["score"].is_null(), "nothing examined, nothing scored");
        assert_eq!(r["classes"].as_array().unwrap().len(), CLASSES.len());
        assert!(r["classes"].as_array().unwrap().iter().all(|c| c["outcome"] == "not_checked" && c["needs"].is_string()));
        assert!(r["findings"].as_array().unwrap().is_empty());
        assert!(markdown(&r).contains("Exposure not scored — nothing examined"));
    }

    #[test]
    fn a_swept_guess_that_is_nobodys_is_clear_not_exposed() {
        let (store, case) = setup();
        let p = ent(&store, &case, EType::Person, "Alexei Brown", json!({}));
        let guess = ent(&store, &case, EType::Username, "alexeibrown", json!({"origin": "derived", "identity_verdict": "noise", "identity_score": 10, "swept_at": "2026-12-20T00:00:00Z"}));
        rel(&store, &case, &p, &guess, "uses");
        let r = assess(&store, &case, &p.id).unwrap();
        assert_eq!(class(&r, "footprint")["outcome"], "clear");
        assert_eq!(class(&r, "linkage")["outcome"], "clear");
        assert_eq!(class(&r, "disclosure")["outcome"], "not_checked");
        assert_eq!(r["score"], json!(0), "the two examined classes read clean");
    }

    #[test]
    fn a_checked_address_with_nothing_found_is_clear() {
        let (store, case) = setup();
        let p = ent(&store, &case, EType::Person, "Alexei Brown", json!({}));
        let mail = ent(&store, &case, EType::Email, "zzq@gmail.com", json!({"scanned_at": "2026-12-20T00:00:00Z"}));
        rel(&store, &case, &p, &mail, "uses");
        ev(&store, &case, &mail, "GitHub: no commits signed with this e-mail", json!({"source": "github_commit_search", "found": false}));
        ev(&store, &case, &mail, "Infostealer logs: none on record", json!({"source": "hudsonrock", "devices": []}));
        let r = assess(&store, &case, &p.id).unwrap();
        for id in ["registrations", "code", "stealer"] {
            assert_eq!(class(&r, id)["outcome"], "clear", "{id}");
        }
        assert_eq!(class(&r, "breach")["outcome"], "not_checked", "no HIBP key on the instance");
    }

    #[test]
    fn an_unconfirmed_address_is_not_the_persons() {
        let (store, case) = setup();
        let p = ent(&store, &case, EType::Person, "Alexei Brown", json!({}));
        let guess = ent(&store, &case, EType::Email, "hello@qalarc.com", json!({"origin": "derived", "scanned_at": "2026-12-20T00:00:00Z", "registrations": ["x.example"]}));
        rel(&store, &case, &p, &guess, "uses");
        let r = assess(&store, &case, &p.id).unwrap();
        for id in ["registrations", "breach", "stealer", "code"] {
            assert_eq!(class(&r, id)["outcome"], "not_checked", "{id}");
            assert!(class(&r, id)["needs"].as_str().unwrap().starts_with("only unconfirmed e-mail"), "{id}");
        }
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("From the name alone, the chain reaches a phone number"), "from-the-name-alone-the-chain-reaches-a");
        assert_eq!(list(&["a".into(), "b".into(), "c".into()], 2), "a, b +1 more");
        assert_eq!(cap(40, 4), 100);
    }
}
