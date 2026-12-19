//! Person sweep — comprehensive name-driven OSINT.
//! Derives username-handle candidates from a person's name and fans out
//! scanner sweeps per candidate (sherlock/maigret via the hub), plus
//! name-level search dorks. Authorized-use investigations only.


/// Username-handle candidates derived from a full name ("Alexei Brown").
/// Deterministic, capped, deduped. Mirrors the conventions real people use
/// across platforms (initial+surname, dotted/underscored concatenations…).
pub fn handle_candidates(full_name: &str) -> Vec<String> {
    let parts: Vec<String> = full_name
        .split_whitespace()
        .map(|p| {
            p.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() < 2 {
        return vec![];
    }
    let f = &parts[0];
    let l = parts[parts.len() - 1].clone();
    let fi = f.chars().next().map(|c| c.to_string()).unwrap_or_default();
    let _li = l.chars().next().map(|c| c.to_string()).unwrap_or_default();

    let mut out = Vec::new();
    let mut push = |c: String| {
        if c.len() >= 3 && !out.contains(&c) {
            out.push(c);
        }
    };
    push(format!("{f}.{l}"));
    push(format!("{f}_{l}"));
    push(format!("{f}{l}"));
    push(format!("{fi}{l}"));
    push(format!("{l}{fi}"));
    push(format!("{f}{}", &l[..1]));
    push(l.clone());
    out.truncate(6);
    out
}

/// Name-level search dorks (recorded as pivots; no scraping).
pub fn name_dorks(full_name: &str) -> Vec<(String, String)> {
    let q = |s: &str| urlencode(s);
    vec![
        ("Google exact".into(), format!("https://www.google.com/search?q=%22{}%22", q(full_name))),
        ("Google News".into(), format!("https://news.google.com/search?q=%22{}%22", q(full_name))),
        ("LinkedIn".into(), format!("https://www.linkedin.com/search/results/all/?keywords={}", q(full_name))),
        ("OpenCorporates".into(), format!("https://opencorporates.com/companies?q={}", q(full_name))),
        ("Pastebin".into(), format!("https://www.google.com/search?q=%22{}%22+site:pastebin.com", q(full_name))),
        ("Court/records dork".into(), format!("https://www.google.com/search?q=%22{}%22+(site:ecourts.gov.in+OR+site:pacermonitor.com+OR+%22court+records%22)", q(full_name))),
        ("Username dork".into(), format!("https://www.google.com/search?q=intext:%22{}%22+(site:github.com+OR+site:x.com+OR+site:reddit.com+OR+site:t.me)", q(full_name))),
    ]
}

pub fn urlencode(s: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_are_deterministic_and_capped() {
        let c = handle_candidates("Alexei Brown");
        assert!(c.contains(&"alexei.brown".to_string()));
        assert!(c.contains(&"abrown".to_string()));
        assert!(c.len() <= 6);
        assert_eq!(c, handle_candidates("alexei  brown!"));
        assert!(handle_candidates("Cher").is_empty(), "single names have no handle convention");
    }
}
