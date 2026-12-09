//! Related sites (Krunk 0.35.0): sites that share their logins, from Apple's
//! password-manager-resources (`assets/password-rules/shared-credentials.json`, MIT, pinned in
//! `password-rules.lock`). A `shared` group's sites use each other's logins; a `from`→`to`
//! group means logins saved on a `from` site work on the `to` sites (a site that moved), not
//! the reverse. Everything is compared by registrable domain.

use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;

const SHARED_JSON: &str = include_str!("../../../assets/password-rules/shared-credentials.json");

#[derive(serde::Deserialize)]
struct Group {
    #[serde(default)]
    shared: Vec<String>,
    #[serde(default)]
    from: Vec<String>,
    #[serde(default)]
    to: Vec<String>,
}

fn domain(d: &str) -> Option<String> {
    let d = d.trim().trim_end_matches('.').to_ascii_lowercase();
    psl::domain_str(&d).map(str::to_string)
}

/// Registrable domain of a page → the registrable domains whose logins may be offered there.
fn table() -> &'static HashMap<String, Vec<String>> {
    static TABLE: OnceLock<HashMap<String, Vec<String>>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let groups: Vec<Group> = serde_json::from_str(SHARED_JSON).unwrap_or_default();
        let mut map: HashMap<String, BTreeSet<String>> = HashMap::new();
        let mut link = |source: &str, target: &str| {
            if let (Some(s), Some(t)) = (domain(source), domain(target)) {
                if s != t {
                    map.entry(t).or_default().insert(s);
                }
            }
        };
        for g in &groups {
            for a in &g.shared {
                for b in &g.shared {
                    link(a, b);
                }
            }
            for f in &g.from {
                for t in &g.to {
                    link(f, t);
                }
            }
        }
        map.into_iter().map(|(k, v)| (k, v.into_iter().collect())).collect()
    })
}

/// The registrable domains whose logins may be offered on a page of registrable domain
/// `page_domain` (never `page_domain` itself).
pub fn sources_for(page_domain: &str) -> &'static [String] {
    table().get(page_domain).map(Vec::as_slice).unwrap_or(&[])
}

/// May logins saved on registrable domain `entry_domain` be offered on `page_domain`?
pub fn related(entry_domain: &str, page_domain: &str) -> bool {
    sources_for(page_domain).iter().any(|s| s == entry_domain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_and_directions() {
        assert!(table().len() > 100, "{} sites", table().len());
        // A `shared` group works both ways.
        assert!(related("envato.com", "themeforest.net") && related("themeforest.net", "envato.com"));
        // `from`→`to` only forwards: 6play.fr's logins on m6.fr, not m6.fr's on 6play.fr.
        assert!(related("6play.fr", "m6.fr"));
        assert!(!related("m6.fr", "6play.fr"));
        assert!(!related("envato.com", "envato.com"), "the same domain is not related to itself");
        assert!(!related("envato.com", "m6.fr"));
        assert!(sources_for("example.invalid").is_empty());
    }
}
