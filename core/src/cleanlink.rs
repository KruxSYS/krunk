//! "Copy clean link" (Krunk 0.35.0): a link without the parameters that only tell a site who
//! shared it and where it came from.
//!
//! A shared link has no page that could break, so this strips more than the navigation
//! stripping in [`crate::urlclean`]: its list, plus Firefox's "strip on share" list
//! (`assets/strip-on-share/StripOnShare.json`, MPL-2.0, from Firefox's
//! `toolkit/components/antitracking/StripOnShareLists/MPL2/`; the version is pinned in
//! `assets/strip-on-share/strip-on-share.lock`). Its global parameters apply everywhere, its
//! per-site ones on the listed sites (`schemelessSites`: the site and its subdomains) and hosts
//! (`hosts`: that host only). Firefox's second, LGPL-licensed list is not used. Parameter names
//! compare without case, as in Firefox.

use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use url::Url;

const LIST: &str = include_str!("../../assets/strip-on-share/StripOnShare.json");

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    #[serde(default)]
    is_global: bool,
    #[serde(default)]
    query_params: Vec<String>,
    #[serde(default)]
    schemeless_sites: Vec<String>,
    #[serde(default)]
    hosts: Vec<String>,
}

/// The list, ready to look up.
struct Rules {
    global: HashSet<String>,
    /// Site (registrable domain or listed host) → its parameters.
    sites: HashMap<String, HashSet<String>>,
    hosts: HashMap<String, HashSet<String>>,
}

fn rules() -> &'static Rules {
    static RULES: OnceLock<Rules> = OnceLock::new();
    RULES.get_or_init(|| {
        let entries: HashMap<String, Entry> = serde_json::from_str(LIST).unwrap_or_default();
        let mut r = Rules { global: HashSet::new(), sites: HashMap::new(), hosts: HashMap::new() };
        for e in entries.into_values() {
            let params: HashSet<String> = e.query_params.iter().map(|p| p.to_ascii_lowercase()).collect();
            if e.is_global {
                r.global.extend(params.iter().cloned());
            }
            for s in e.schemeless_sites {
                r.sites.entry(s.to_ascii_lowercase()).or_default().extend(params.iter().cloned());
            }
            for h in e.hosts {
                r.hosts.entry(h.to_ascii_lowercase()).or_default().extend(params.iter().cloned());
            }
        }
        r
    })
}

/// How many parameters the bundled list knows (for tests and the notices).
pub fn list_size() -> usize {
    let r = rules();
    r.global.len()
        + r.sites.values().map(HashSet::len).sum::<usize>()
        + r.hosts.values().map(HashSet::len).sum::<usize>()
}

/// Does the share list strip `name` on `host`?
fn listed(host: &str, name: &str) -> bool {
    let r = rules();
    let name = name.to_ascii_lowercase();
    if r.global.contains(&name) {
        return true;
    }
    if r.hosts.get(host).is_some_and(|p| p.contains(&name)) {
        return true;
    }
    // The host and every parent domain (`smile.amazon.de` → `amazon.de`).
    let mut h = host;
    loop {
        if r.sites.get(h).is_some_and(|p| p.contains(&name)) {
            return true;
        }
        match h.split_once('.') {
            Some((_, rest)) if rest.contains('.') || r.sites.contains_key(rest) => h = rest,
            _ => return false,
        }
    }
}

/// `url` as a clean link to share: tracking parameters of the navigation list and of the share
/// list removed, everything else (other parameters in their order and encoding, the fragment)
/// as it was. A URL with nothing to remove, or that is not http(s), comes back unchanged.
pub fn clean_link(url: &str) -> String {
    let base = crate::urlclean::strip_tracking_params(url).unwrap_or_else(|| url.to_string());
    let Ok(mut parsed) = Url::parse(&base) else { return base };
    if !matches!(parsed.scheme(), "http" | "https") {
        return base;
    }
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let Some(query) = parsed.query() else { return base };
    let mut removed = false;
    let kept: Vec<String> = query
        .split('&')
        .filter(|pair| {
            if pair.is_empty() {
                return false;
            }
            let raw = pair.split('=').next().unwrap_or("");
            // Firefox lists some names both raw and percent-encoded (`__cft__[0]`, `__cft__%5B0%5D`).
            let decoded = percent_decode(raw);
            let strip = listed(&host, raw) || listed(&host, &decoded);
            removed |= strip;
            !strip
        })
        .map(str::to_string)
        .collect();
    if !removed {
        return base;
    }
    let joined = kept.join("&");
    parsed.set_query(if kept.is_empty() { None } else { Some(&joined) });
    parsed.into()
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("{s}=").as_bytes()).next().map(|(k, _)| k.into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundled_list_loads() {
        assert!(list_size() > 200, "{}", list_size());
        assert!(rules().global.contains("utm_source"));
    }

    #[test]
    fn amazon_links_lose_their_referral_parameters() {
        assert_eq!(
            clean_link("https://www.amazon.de/dp/B0C1234567?crid=2X9&dib=eyJ2&keywords=lamp&sprefix=lam&th=1&psc=1"),
            "https://www.amazon.de/dp/B0C1234567?th=1"
        );
        let c = clean_link("https://www.amazon.com/dp/B0C1234567?crid=2X9&dib=eyJ2&th=1");
        assert!(!c.contains("crid") && !c.contains("dib="), "{c}");
        assert!(c.starts_with("https://www.amazon.com/dp/B0C1234567"));
    }

    #[test]
    fn facebook_linkedin_and_spotify() {
        assert_eq!(
            clean_link("https://www.facebook.com/somepage/posts/123?__cft__[0]=AZW&__tn__=%2CO%2CP-R"),
            "https://www.facebook.com/somepage/posts/123"
        );
        assert_eq!(
            clean_link("https://www.facebook.com/somepage/posts/123?__cft__%5B0%5D=AZW&id=7"),
            "https://www.facebook.com/somepage/posts/123?id=7"
        );
        assert_eq!(
            clean_link("https://www.linkedin.com/posts/someone_activity-1?rcm=ACoA&lipi=urn%3Ali&utm_source=share"),
            "https://www.linkedin.com/posts/someone_activity-1"
        );
        assert_eq!(
            clean_link("https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC?si=a1b2c3d4"),
            "https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC"
        );
        // Per-site parameters stay on other sites.
        assert_eq!(clean_link("https://example.com/a?si=1&rcm=2"), "https://example.com/a?si=1&rcm=2");
    }

    #[test]
    fn global_and_navigation_lists_and_untouched_urls() {
        assert_eq!(
            clean_link("https://news.example/a?utm_medium=x&fbclid=y&id=3#top"),
            "https://news.example/a?id=3#top"
        );
        // Upper case names too.
        assert_eq!(clean_link("https://news.example/a?UTM_SOURCE=x"), "https://news.example/a");
        for u in [
            "https://example.com/page?id=1#x",
            "https://example.com/",
            "mailto:a@b.example",
            "krunk://settings",
            "not a url",
        ] {
            assert_eq!(clean_link(u), u);
        }
        // Idempotent.
        let once = clean_link("https://www.amazon.com/dp/X?crid=1&utm_source=2&q=3");
        assert_eq!(clean_link(&once), once);
    }
}
