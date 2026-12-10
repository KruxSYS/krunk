//! Tracking protection (Krunk 0.6.0): the Standard / Strict / Custom levels and what each
//! one switches on, the known-tracker hosts taken from the privacy filter lists (for the
//! third-party cookie policy), referrer trimming for cross-site requests, and the
//! bookkeeping of bounce trackers (sites only ever seen as a redirect hop). The engine
//! calls are in the app; everything here is pure. See `docs/TRACKING_PROTECTION.md`.

use crate::cookies::site_of;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// The bundled list ids the levels switch on and off.
pub const CRYPTOMINING_LIST: &str = "nocoin";
pub const FINGERPRINTING_LIST: &str = "krunk-fingerprinting";
/// The bundled lists that are not on the filter-lists page: the levels manage them.
pub const EXTRA_LISTS: &[&str] = &[CRYPTOMINING_LIST, FINGERPRINTING_LIST];
/// The lists whose network rules name known trackers (the cookie policy "Trackers").
pub const TRACKER_LISTS: &[&str] = &["easyprivacy", "ublock-privacy"];

/// How long a redirect hop counts (a hop older than this is forgotten).
pub const BOUNCE_WINDOW_MS: i64 = 7 * 24 * 3600 * 1000;
/// 0.36.0: a hop younger than this is left alone (Firefox's and Chromium's 1-hour grace): the
/// redirect chain may still be in flight and the user may still interact with the site.
pub const BOUNCE_GRACE_MS: i64 = 3600 * 1000;
/// 0.36.0: the cleanup runs hourly at every level (Standard and Strict alike).
pub const BOUNCE_INTERVAL_MS: i64 = 3600 * 1000;
/// Kept for callers of the per-level names (both are hourly since 0.36.0).
pub const BOUNCE_INTERVAL_STANDARD_MS: i64 = BOUNCE_INTERVAL_MS;
pub const BOUNCE_INTERVAL_STRICT_MS: i64 = BOUNCE_INTERVAL_MS;
/// 0.36.0: how long a user activation (click, key, link with a gesture) on a site protects it.
pub const ACTIVATION_TTL_MS: i64 = 45 * 24 * 3600 * 1000;
/// 0.36.0: a top-level navigation without a gesture this soon after the page committed is a
/// client bounce (a script's or a meta refresh's redirect).
pub const CLIENT_BOUNCE_MS: i64 = 10_000;
/// Most sites kept in the activation map (oldest dropped first).
const MAX_ACTIVATION_SITES: usize = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum Level {
    #[default]
    Standard,
    Strict,
    Custom,
}

/// Which third-party requests lose their cookies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ThirdPartyCookies {
    Off,
    /// Only requests to hosts the privacy lists name (EasyPrivacy, uBO privacy).
    #[default]
    Trackers,
    /// Every third-party request (and `document.cookie` through the engine switch,
    /// which needs a restart).
    All,
}

/// What a cross-site request may say about the page it comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum Referrer {
    /// The engine's default (`strict-origin-when-cross-origin`: the origin for cross-origin
    /// requests, the full URL within the site).
    Full,
    /// The origin only, for every cross-site request.
    #[default]
    Origin,
    /// Nothing, for every cross-site request.
    None,
}

/// The tracking-protection settings. Standard and Strict are presets: the other fields
/// are what the user chose for Custom (kept while a preset is active, so switching back
/// restores them).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Protection {
    pub level: Level,
    /// Block known fingerprinting scripts (`krunk-fingerprinting`).
    pub fingerprinting: bool,
    /// Block cryptominers (NoCoin).
    pub cryptomining: bool,
    pub third_party_cookies: ThirdPartyCookies,
    /// Remove tracking parameters (`utm_*`, `fbclid`, …) from navigations.
    pub strip_params: bool,
    pub referrer: Referrer,
    /// Clear the cookies and storage of bounce trackers periodically.
    pub bounce_cleanup: bool,
    /// 0.28.0: social-media widgets (embedded posts, like buttons, comments) are
    /// click-to-load placeholders (`core::embeds`).
    pub social_embeds: bool,
}

impl Default for Protection {
    fn default() -> Protection {
        Protection::preset(Level::Standard)
    }
}

impl Protection {
    /// The settings a level stands for (Custom: the Standard values as a starting point).
    pub fn preset(level: Level) -> Protection {
        match level {
            Level::Strict => Protection {
                level,
                fingerprinting: true,
                cryptomining: true,
                third_party_cookies: ThirdPartyCookies::All,
                strip_params: true,
                referrer: Referrer::None,
                bounce_cleanup: true,
                social_embeds: true,
            },
            Level::Standard | Level::Custom => Protection {
                level,
                fingerprinting: false,
                cryptomining: true,
                third_party_cookies: ThirdPartyCookies::Trackers,
                strip_params: true,
                referrer: Referrer::Origin,
                bounce_cleanup: true,
                social_embeds: false,
            },
        }
    }

    /// What is in force: the preset for Standard and Strict, the stored choices for Custom.
    pub fn effective(&self) -> Protection {
        match self.level {
            Level::Custom => self.clone(),
            level => Protection::preset(level),
        }
    }

    /// Settings saved before 0.6.0 had two toggles; the defaults become Standard, anything
    /// else is kept as a Custom configuration.
    pub fn from_legacy(block_third_party_cookies: bool, strip_tracking_params: bool) -> Protection {
        if block_third_party_cookies && strip_tracking_params {
            return Protection::default();
        }
        Protection {
            level: Level::Custom,
            third_party_cookies: if block_third_party_cookies {
                ThirdPartyCookies::All
            } else {
                ThirdPartyCookies::Off
            },
            strip_params: strip_tracking_params,
            ..Protection::preset(Level::Custom)
        }
    }

    /// The bundled lists this configuration adds to the user's filter lists.
    pub fn extra_lists(&self) -> Vec<&'static str> {
        let e = self.effective();
        let mut v = Vec::new();
        if e.cryptomining {
            v.push(CRYPTOMINING_LIST);
        }
        if e.fingerprinting {
            v.push(FINGERPRINTING_LIST);
        }
        v
    }

    /// How often bounce trackers are cleaned (0.36.0: hourly at every level).
    pub fn bounce_interval_ms(&self) -> i64 {
        BOUNCE_INTERVAL_MS
    }
}

/// The hosts the privacy lists block outright (`||host^` network rules): a request to one
/// of them, or to a subdomain, is a request to a known tracker.
#[derive(Debug, Default, Clone)]
pub struct TrackerSet {
    hosts: HashSet<String>,
}

impl TrackerSet {
    /// Collects the hosts from filter-list texts. Only plain `||host^` rules count (with
    /// or without options): exceptions, paths, wildcards and cosmetic rules are skipped.
    pub fn from_lists<'a>(texts: impl IntoIterator<Item = &'a str>) -> TrackerSet {
        let mut hosts = HashSet::new();
        for text in texts {
            for line in text.lines() {
                let Some(rest) = line.strip_prefix("||") else { continue };
                let Some(end) = rest.find('^') else { continue };
                let host = &rest[..end];
                let after = &rest[end + 1..];
                let plain_host = !host.is_empty()
                    && host.len() <= 253
                    && host.contains('.')
                    && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
                let no_path = after.is_empty() || after.starts_with('$');
                if plain_host && no_path {
                    hosts.insert(host.to_ascii_lowercase());
                }
            }
        }
        TrackerSet { hosts }
    }

    pub fn len(&self) -> usize {
        self.hosts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }

    /// Is `host` (or a parent domain of it) a known tracker?
    pub fn is_tracker(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let mut h = host.as_str();
        loop {
            if self.hosts.contains(h) {
                return true;
            }
            match h.find('.') {
                Some(i) if i + 1 < h.len() => h = &h[i + 1..],
                _ => return false,
            }
        }
    }
}

/// The `Referer` a request should carry under `policy`: `None` leaves the engine's
/// choice alone (same-site requests, no referrer, the Full policy); `Some("")` drops
/// it; `Some(origin)` trims it to the origin (with a trailing slash, as browsers send it).
pub fn trim_referrer(referrer: &str, url: &str, policy: Referrer) -> Option<String> {
    if policy == Referrer::Full || referrer.is_empty() {
        return None;
    }
    let from = url::Url::parse(referrer).ok()?;
    let to = url::Url::parse(url).ok()?;
    if !matches!(from.scheme(), "http" | "https") {
        return None;
    }
    let same_site = match (from.host_str(), to.host_str()) {
        (Some(a), Some(b)) => site_of(a) == site_of(b),
        _ => false,
    };
    if same_site {
        return None;
    }
    match policy {
        Referrer::None => Some(String::new()),
        Referrer::Origin => {
            let origin = from.origin().ascii_serialization();
            let trimmed = format!("{origin}/");
            (trimmed != referrer).then_some(trimmed)
        }
        Referrer::Full => None,
    }
}

/// How a site bounced the user on (0.36.0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BounceKind {
    /// An HTTP redirect answered the top-level request.
    Server,
    /// The page committed and navigated on by itself (script, meta refresh) without a user
    /// gesture within [`CLIENT_BOUNCE_MS`].
    Client,
}

impl BounceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BounceKind::Server => "server",
            BounceKind::Client => "client",
        }
    }
}

/// What a bouncing site stored (0.36.0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StateKind {
    /// A cookie (the hop's `Set-Cookie`, or `document.cookie` on the bounce page).
    Cookie,
    /// `localStorage`, `sessionStorage` or IndexedDB on the bounce page.
    Storage,
}

impl StateKind {
    pub fn as_str(self) -> &'static str {
        match self {
            StateKind::Cookie => "cookie",
            StateKind::Storage => "storage",
        }
    }
}

/// A bounce that stored something: the evidence a tracker needs (0.36.0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateMark {
    /// When (Unix ms).
    pub ms: i64,
    pub kind: BounceKind,
    pub state: StateKind,
}

/// A site classified as a bounce tracker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tracker {
    pub site: String,
    pub kind: BounceKind,
    pub state: StateKind,
}

impl Tracker {
    /// The krunk.log line (the site only, never a full address).
    pub fn log_line(&self) -> String {
        format!("bounce: tracker site={} kind={} state={}", self.site, self.kind.as_str(), self.state.as_str())
    }
}

/// Bounce trackers (0.6.0; classified like Firefox and Chromium do since 0.36.0): sites the user
/// passed through as a redirect (server) or as a page that went on by itself (client), that
/// stored a cookie or storage on the way, and that the user has not interacted with in 45 days.
/// Stateless hops are watched but never classified.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Bounces {
    /// Site (registrable domain) → when it was last seen as a hop (Unix ms).
    pub hops: BTreeMap<String, i64>,
    pub last_cleanup_ms: i64,
    /// Sites cleaned so far (for the settings page).
    pub cleaned_total: u32,
    /// 0.36.0: site → its last user activation (Unix ms; kept [`ACTIVATION_TTL_MS`]).
    #[serde(default)]
    pub activation: BTreeMap<String, i64>,
    /// 0.36.0: site → its last bounce that stored something.
    #[serde(default)]
    pub stateful: BTreeMap<String, StateMark>,
    /// 0.36.0: the activation map was seeded once from the history (an update from a version
    /// without activations must not purge the sites the user has been using).
    #[serde(default)]
    pub activation_seeded: bool,
}

impl Bounces {
    pub fn from_json(json: &str) -> Bounces {
        serde_json::from_str(json).unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// A top-level request to `from_url` was redirected to `to_url`: the first site is a
    /// hop unless the redirect stays within the site (www → apex, http → https).
    pub fn record_hop(&mut self, from_url: &str, to_url: &str, now_ms: i64) -> bool {
        self.record_bounce(from_url, to_url, BounceKind::Server, None, now_ms).is_some()
    }

    /// 0.36.0: `from_url` bounced the user on to `to_url` (`kind`), storing `state` on the way.
    /// Returns the hop's site; `None` when it is no hop (same site, not a web address).
    pub fn record_bounce(
        &mut self,
        from_url: &str,
        to_url: &str,
        kind: BounceKind,
        state: Option<StateKind>,
        now_ms: i64,
    ) -> Option<String> {
        let (from, to) = (host_site(from_url)?, host_site(to_url)?);
        if from == to {
            return None;
        }
        self.hops.insert(from.clone(), now_ms);
        if let Some(state) = state {
            self.stateful.insert(from.clone(), StateMark { ms: now_ms, kind, state });
        }
        Some(from)
    }

    /// 0.36.0: the user interacted with a page of `site` (a click, a key, a link followed with
    /// a gesture).
    pub fn activate(&mut self, site: &str, now_ms: i64) {
        if site.is_empty() {
            return;
        }
        self.activation.insert(site.to_string(), now_ms);
        if self.activation.len() > MAX_ACTIVATION_SITES {
            if let Some(oldest) = self.activation.iter().min_by_key(|(_, t)| **t).map(|(s, _)| s.clone()) {
                self.activation.remove(&oldest);
            }
        }
    }

    /// Did the user interact with `site` within the last 45 days?
    pub fn activated(&self, site: &str, now_ms: i64) -> bool {
        self.activation.get(site).is_some_and(|t| now_ms - *t <= ACTIVATION_TTL_MS)
    }

    /// Once (an update from a version without activations): every site of the history counts
    /// as activated now, so nothing the user has been using is purged by the new rule.
    pub fn seed_activation(&mut self, sites: &HashSet<String>, now_ms: i64) {
        if self.activation_seeded {
            return;
        }
        for site in sites {
            self.activation.entry(site.clone()).or_insert(now_ms);
        }
        self.activation_seeded = true;
    }

    /// Forgets what is too old (hops past the window, activations past 45 days, stored-state
    /// marks of sites no longer watched) and returns the bounce trackers due for purging:
    /// stateful hops seen at least `grace_ms` ago, with no activation in 45 days, not `exempt`.
    pub fn trackers(&mut self, now_ms: i64, grace_ms: i64, exempt: impl Fn(&str) -> bool) -> Vec<Tracker> {
        self.hops.retain(|_, t| now_ms - *t <= BOUNCE_WINDOW_MS);
        self.activation.retain(|_, t| now_ms - *t <= ACTIVATION_TTL_MS);
        let hops = &self.hops;
        self.stateful.retain(|s, m| hops.contains_key(s) && now_ms - m.ms <= BOUNCE_WINDOW_MS);
        let mut due: Vec<Tracker> = self
            .hops
            .iter()
            .filter(|(site, t)| now_ms - **t >= grace_ms && !self.activated(site, now_ms) && !exempt(site))
            .filter_map(|(site, _)| {
                let m = self.stateful.get(site)?;
                Some(Tracker { site: site.clone(), kind: m.kind, state: m.state })
            })
            .collect();
        due.sort_by(|a, b| a.site.cmp(&b.site));
        due
    }

    /// The listed sites were cleared.
    pub fn cleared(&mut self, sites: &[String], now_ms: i64) {
        for s in sites {
            self.hops.remove(s);
            self.stateful.remove(s);
        }
        self.cleaned_total = self.cleaned_total.saturating_add(sites.len() as u32);
        self.last_cleanup_ms = now_ms;
    }

    pub fn cleanup_due(&self, now_ms: i64, interval_ms: i64) -> bool {
        now_ms - self.last_cleanup_ms >= interval_ms
    }
}

/// What the host knows about a top-level navigation that leaves a committed page (0.36.0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Leaving {
    /// When the page committed (Unix ms; 0 = nothing committed yet).
    pub committed_ms: i64,
    pub now_ms: i64,
    /// The engine reported a user gesture for this navigation.
    pub gesture: bool,
    /// The user clicked or typed in the page since it committed.
    pub activated_since_commit: bool,
    /// A server redirect (a hop of its own, recorded on the network side).
    pub redirected: bool,
    /// Krunk started it (address bar, back/forward, a tab it opened, a reload).
    pub host: bool,
}

impl Leaving {
    /// A client bounce: the page went on by itself, without a gesture, within `window_ms`
    /// ([`CLIENT_BOUNCE_MS`]) of its commit.
    pub fn is_client_bounce(&self, window_ms: i64) -> bool {
        self.committed_ms > 0
            && !self.gesture
            && !self.activated_since_commit
            && !self.redirected
            && !self.host
            && (0..=window_ms).contains(&(self.now_ms - self.committed_ms))
    }
}

/// The origins whose data a bounce-tracker purge of `site` clears (`Storage.clearDataForOrigin`):
/// `https://site`, `https://www.site` and `http://site`, but only those whose host parses back
/// to exactly that host. The engine deletes **every** cookie of the profile for an origin
/// without a host (its cookie filter then has no host name), and `www.` in front of an IP
/// address is no valid host: before 0.36.0 purging an IP-address site (`127.0.0.1`, `[::1]`)
/// cleared all cookies (found on the VM, 0.36.0).
pub fn purge_origins(site: &str) -> Vec<String> {
    let mut out = Vec::new();
    if site.is_empty() || site.contains(['/', '?', '#', '@']) {
        return out;
    }
    let is_ip = site.parse::<std::net::Ipv4Addr>().is_ok() || site.starts_with('[');
    let mut candidates = vec![("https", site.to_string()), ("http", site.to_string())];
    if !is_ip {
        candidates.insert(1, ("https", format!("www.{site}")));
    }
    for (scheme, host) in candidates {
        let origin = format!("{scheme}://{host}");
        let ok = url::Url::parse(&origin)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .is_some_and(|h| !h.is_empty() && h.eq_ignore_ascii_case(&host));
        if ok {
            out.push(origin);
        }
    }
    out
}

/// 0.36.2: the log line after a bounce-tracker purge. The cookies are deleted (and counted)
/// first; the sites' other storage is cleared afterwards, so the number is what really went.
pub fn purge_log_line(sites: usize, cookies_deleted: usize, origins_cleared: usize) -> String {
    let s = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    format!(
        "bounce trackers: {} cleared: {} deleted, storage of {} cleared",
        s(sites, "site", "sites"),
        s(cookies_deleted, "cookie", "cookies"),
        s(origins_cleared, "origin", "origins")
    )
}

/// The registrable domain of a web URL's host.
pub fn host_site(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    u.host_str().map(site_of)
}

/// The sites (registrable domains) of a list of origins.
pub fn sites_of(origins: &[String]) -> HashSet<String> {
    origins.iter().filter_map(|o| host_site(o)).collect()
}

#[cfg(test)]
mod tests {

    #[test]
    fn purge_log_line_says_what_went() {
        assert_eq!(
            purge_log_line(1, 2, 2),
            "bounce trackers: 1 site cleared: 2 cookies deleted, storage of 2 origins cleared"
        );
        assert_eq!(
            purge_log_line(2, 1, 6),
            "bounce trackers: 2 sites cleared: 1 cookie deleted, storage of 6 origins cleared"
        );
        assert_eq!(
            purge_log_line(1, 0, 1),
            "bounce trackers: 1 site cleared: 0 cookies deleted, storage of 1 origin cleared"
        );
    }

    #[test]
    fn purge_origins_never_name_an_origin_without_its_host() {
        assert_eq!(
            purge_origins("tracker.example"),
            vec!["https://tracker.example", "https://www.tracker.example", "http://tracker.example"]
        );
        // IP addresses: no www. variant (it parses to no host, and the engine then deletes every
        // cookie of the profile).
        assert_eq!(purge_origins("127.0.0.1"), vec!["https://127.0.0.1", "http://127.0.0.1"]);
        assert_eq!(purge_origins("[::1]"), vec!["https://[::1]", "http://[::1]"]);
        assert!(url::Url::parse("https://www.127.0.0.1")
            .map(|u| u.host_str().map(str::to_string))
            .ok()
            .flatten()
            .is_none_or(|h| h != "www.127.0.0.1"));
        // Nothing that is not a plain host.
        for bad in ["", "a/b", "x@y", "::1", "a?b", "a#b"] {
            assert!(
                purge_origins(bad)
                    .iter()
                    .all(|o| url::Url::parse(o).unwrap().host_str().is_some_and(|h| !h.is_empty())),
                "{bad}"
            );
        }
        assert!(purge_origins("").is_empty() && purge_origins("a/b").is_empty());
    }

    use super::*;

    #[test]
    fn levels_are_presets_and_custom_keeps_choices() {
        let std = Protection::default();
        assert_eq!(std.level, Level::Standard);
        assert_eq!(std.third_party_cookies, ThirdPartyCookies::Trackers);
        assert!(!std.fingerprinting && std.cryptomining && std.strip_params && std.bounce_cleanup);
        assert_eq!(std.referrer, Referrer::Origin);
        let strict = Protection::preset(Level::Strict);
        assert!(strict.fingerprinting);
        assert_eq!((strict.third_party_cookies, strict.referrer), (ThirdPartyCookies::All, Referrer::None));
        // A Custom choice survives a preset.
        let mut p = Protection {
            level: Level::Custom,
            fingerprinting: true,
            referrer: Referrer::Full,
            ..Protection::default()
        };
        assert_eq!(p.effective(), p);
        p.level = Level::Standard;
        assert_eq!(p.effective(), Protection::preset(Level::Standard), "Standard ignores the stored choices");
        assert!(p.fingerprinting, "…but keeps them for later");
        assert_eq!(p.extra_lists(), [CRYPTOMINING_LIST]);
        p.level = Level::Strict;
        assert_eq!(p.extra_lists(), [CRYPTOMINING_LIST, FINGERPRINTING_LIST]);
        assert_eq!(p.bounce_interval_ms(), BOUNCE_INTERVAL_STRICT_MS);
    }

    #[test]
    fn legacy_toggles_migrate() {
        assert_eq!(Protection::from_legacy(true, true), Protection::default());
        let p = Protection::from_legacy(false, true);
        assert_eq!((p.level, p.third_party_cookies, p.strip_params), (Level::Custom, ThirdPartyCookies::Off, true));
        let p = Protection::from_legacy(true, false);
        assert_eq!((p.level, p.third_party_cookies, p.strip_params), (Level::Custom, ThirdPartyCookies::All, false));
        let json = serde_json::to_string(&Protection::preset(Level::Strict)).unwrap();
        assert!(json.contains("\"level\":\"strict\"") && json.contains("\"thirdPartyCookies\":\"all\""));
        let back: Protection = serde_json::from_str(r#"{"level":"custom","referrer":"none"}"#).unwrap();
        assert_eq!((back.level, back.referrer, back.cryptomining), (Level::Custom, Referrer::None, true));
    }

    #[test]
    fn tracker_hosts_from_list_rules() {
        let list = "! comment\n||tracker.example^\n||ads.example^$third-party\n@@||good.example^\n||cdn.example^/pixel.gif\n||*.wild.example^\n##.ad\n||UPPER.example^$script,3p\nnot-a-rule\n||localhost^\n";
        let t = TrackerSet::from_lists([list]);
        assert_eq!(t.len(), 3, "{:?}", t.hosts);
        assert!(t.is_tracker("tracker.example") && t.is_tracker("a.b.tracker.example") && t.is_tracker("ADS.example."));
        assert!(t.is_tracker("upper.example"));
        assert!(!t.is_tracker("good.example") && !t.is_tracker("cdn.example") && !t.is_tracker("example"));
        assert!(!t.is_tracker("nottracker.example"), "only a parent domain matches, not a suffix");
        assert!(TrackerSet::default().is_empty());
    }

    #[test]
    fn referrer_trimming() {
        let page = "https://news.example/story?id=1";
        assert_eq!(
            trim_referrer(page, "https://cdn.news.example/a.js", Referrer::Origin),
            None,
            "same site: untouched"
        );
        assert_eq!(
            trim_referrer(page, "https://tracker.example/p", Referrer::Origin),
            Some("https://news.example/".into())
        );
        assert_eq!(trim_referrer(page, "https://tracker.example/p", Referrer::None), Some(String::new()));
        assert_eq!(trim_referrer(page, "https://tracker.example/p", Referrer::Full), None);
        assert_eq!(
            trim_referrer("https://news.example/", "https://other.example/", Referrer::Origin),
            None,
            "already the origin"
        );
        assert_eq!(trim_referrer("", "https://other.example/", Referrer::None), None);
        assert_eq!(trim_referrer("krunk://newtab", "https://other.example/", Referrer::None), None);
        assert_eq!(
            trim_referrer("https://a.example:8443/x", "https://b.example/", Referrer::Origin),
            Some("https://a.example:8443/".into())
        );
    }

    const T0: i64 = 1_000_000_000_000;
    const DAY: i64 = 24 * 3600 * 1000;

    fn sites(t: &[Tracker]) -> Vec<&str> {
        t.iter().map(|t| t.site.as_str()).collect()
    }

    #[test]
    fn bounce_bookkeeping() {
        let mut b = Bounces::default();
        assert!(b.record_hop("https://go.tracker.example/r?u=1", "https://shop.example/", T0));
        assert!(!b.record_hop("http://shop.example/", "https://www.shop.example/", T0), "within the site");
        assert!(!b.record_hop("krunk://newtab", "https://shop.example/", T0));
        assert_eq!(
            b.record_bounce(
                "https://c.tracker2.example/p",
                "https://shop.example/",
                BounceKind::Client,
                Some(StateKind::Storage),
                T0
            ),
            Some("tracker2.example".into())
        );
        assert_eq!(b.hops.len(), 2);
        b.cleared(&["tracker2.example".to_string()], T0 + 5);
        assert!(!b.hops.contains_key("tracker2.example") && !b.stateful.contains_key("tracker2.example"));
        assert_eq!((b.cleaned_total, b.last_cleanup_ms), (1, T0 + 5));
        assert!(!b.cleanup_due(T0 + 10, BOUNCE_INTERVAL_MS));
        assert!(b.cleanup_due(T0 + 5 + BOUNCE_INTERVAL_MS, BOUNCE_INTERVAL_MS));
        assert_eq!(
            Protection::preset(Level::Standard).bounce_interval_ms(),
            BOUNCE_INTERVAL_MS,
            "hourly at every level"
        );
        let json = b.to_json();
        assert_eq!(Bounces::from_json(&json), b);
        assert_eq!(Bounces::from_json("garbage"), Bounces::default());
    }

    #[test]
    fn only_stateful_bounces_are_trackers() {
        let mut b = Bounces::default();
        b.record_bounce(
            "https://go.cookie.example/r",
            "https://shop.example/",
            BounceKind::Server,
            Some(StateKind::Cookie),
            T0,
        );
        b.record_bounce(
            "https://c.store.example/p",
            "https://shop.example/",
            BounceKind::Client,
            Some(StateKind::Storage),
            T0,
        );
        b.record_bounce("https://plain.example/r", "https://shop.example/", BounceKind::Server, None, T0);
        b.record_bounce("https://c.plain2.example/", "https://shop.example/", BounceKind::Client, None, T0);
        let due = b.trackers(T0 + BOUNCE_GRACE_MS, BOUNCE_GRACE_MS, |_| false);
        assert_eq!(sites(&due), ["cookie.example", "store.example"], "stateless hops are not classified");
        assert_eq!(due[0].log_line(), "bounce: tracker site=cookie.example kind=server state=cookie");
        assert_eq!(due[1].log_line(), "bounce: tracker site=store.example kind=client state=storage");
        assert!(b.hops.contains_key("plain.example"), "a stateless hop stays watched");
        // A later stateless hop keeps the earlier evidence.
        b.record_bounce("https://go.cookie.example/r", "https://shop.example/", BounceKind::Server, None, T0 + 1);
        assert_eq!(b.stateful["cookie.example"].ms, T0);
    }

    #[test]
    fn grace_period() {
        let mut b = Bounces::default();
        b.record_bounce("https://t.example/", "https://shop.example/", BounceKind::Server, Some(StateKind::Cookie), T0);
        assert!(b.trackers(T0 + BOUNCE_GRACE_MS - 1, BOUNCE_GRACE_MS, |_| false).is_empty(), "within the grace");
        assert_eq!(sites(&b.trackers(T0 + BOUNCE_GRACE_MS, BOUNCE_GRACE_MS, |_| false)), ["t.example"]);
        // A new bounce starts the grace again; the test switch scales it.
        b.record_bounce("https://t.example/", "https://shop.example/", BounceKind::Server, None, T0 + DAY);
        assert!(b.trackers(T0 + DAY + 1_000, BOUNCE_GRACE_MS, |_| false).is_empty());
        assert_eq!(sites(&b.trackers(T0 + DAY + 5_000, 5_000, |_| false)), ["t.example"]);
        // Hops past the window are forgotten with their evidence.
        assert!(b.trackers(T0 + DAY + BOUNCE_WINDOW_MS + 1, BOUNCE_GRACE_MS, |_| false).is_empty());
        assert!(b.hops.is_empty() && b.stateful.is_empty());
    }

    #[test]
    fn activation_within_and_past_45_days() {
        let mut b = Bounces::default();
        b.activate("t.example", T0);
        b.record_bounce(
            "https://t.example/",
            "https://shop.example/",
            BounceKind::Client,
            Some(StateKind::Cookie),
            T0 + DAY,
        );
        let at = T0 + DAY + BOUNCE_GRACE_MS;
        assert!(b.activated("t.example", at));
        assert!(b.trackers(at, BOUNCE_GRACE_MS, |_| false).is_empty(), "activated within 45 days");
        let late = T0 + ACTIVATION_TTL_MS + 1;
        b.record_bounce(
            "https://t.example/",
            "https://shop.example/",
            BounceKind::Client,
            Some(StateKind::Cookie),
            late - BOUNCE_GRACE_MS,
        );
        assert!(!b.activated("t.example", late));
        assert_eq!(sites(&b.trackers(late, BOUNCE_GRACE_MS, |_| false)), ["t.example"], "activation past 45 days");
        assert!(!b.activation.contains_key("t.example"), "an expired activation is forgotten");
        b.activate("", T0);
        assert!(b.activation.is_empty());
    }

    #[test]
    fn exemptions_are_respected() {
        let mut b = Bounces::default();
        for host in ["challenges.cloudflare.com", "accounts.idp.example", "t.example"] {
            b.record_bounce(
                &format!("https://{host}/"),
                "https://shop.example/",
                BounceKind::Server,
                Some(StateKind::Cookie),
                T0,
            );
        }
        let exempt = |s: &str| s == "cloudflare.com" || s == "idp.example";
        assert_eq!(sites(&b.trackers(T0 + BOUNCE_GRACE_MS, BOUNCE_GRACE_MS, exempt)), ["t.example"]);
        assert!(b.hops.contains_key("cloudflare.com"), "an exempt site is never purged, only skipped");
    }

    #[test]
    fn seeding_activation_once() {
        let mut b = Bounces::default();
        let visited: HashSet<String> = sites_of(&["https://www.used.example".to_string()]);
        b.seed_activation(&visited, T0);
        assert!(b.activated("used.example", T0) && b.activation_seeded);
        b.activation.clear();
        b.seed_activation(&visited, T0);
        assert!(b.activation.is_empty(), "only once");
    }

    #[test]
    fn old_json_parses() {
        // 0.35.0 and older: no activation, stateful or seeded fields.
        let old = r#"{"hops":{"tracker.example":1000},"lastCleanupMs":5,"cleanedTotal":3}"#;
        let b = Bounces::from_json(old);
        assert_eq!((b.hops.len(), b.last_cleanup_ms, b.cleaned_total), (1, 5, 3));
        assert!(b.activation.is_empty() && b.stateful.is_empty() && !b.activation_seeded);
        let mut b2 = b.clone();
        b2.activate("x.example", 9);
        b2.record_bounce("https://t.example/", "https://x.example/", BounceKind::Client, Some(StateKind::Storage), 9);
        let json = b2.to_json();
        assert!(json.contains("\"activation\":{\"x.example\":9}"), "{json}");
        assert!(
            json.contains("\"stateful\":{\"t.example\":{\"ms\":9,\"kind\":\"client\",\"state\":\"storage\"}}"),
            "{json}"
        );
        assert_eq!(Bounces::from_json(&json), b2);
    }

    #[test]
    fn client_bounce_rule() {
        let base = Leaving { committed_ms: T0, now_ms: T0 + 2_000, ..Leaving::default() };
        assert!(base.is_client_bounce(CLIENT_BOUNCE_MS));
        assert!(!Leaving { now_ms: T0 + CLIENT_BOUNCE_MS + 1, ..base }.is_client_bounce(CLIENT_BOUNCE_MS), "too late");
        assert!(Leaving { now_ms: T0 + CLIENT_BOUNCE_MS, ..base }.is_client_bounce(CLIENT_BOUNCE_MS));
        assert!(!Leaving { gesture: true, ..base }.is_client_bounce(CLIENT_BOUNCE_MS));
        assert!(!Leaving { activated_since_commit: true, ..base }.is_client_bounce(CLIENT_BOUNCE_MS));
        assert!(!Leaving { redirected: true, ..base }.is_client_bounce(CLIENT_BOUNCE_MS), "a server hop");
        assert!(!Leaving { host: true, ..base }.is_client_bounce(CLIENT_BOUNCE_MS), "Krunk's own navigation");
        assert!(!Leaving { committed_ms: 0, ..base }.is_client_bounce(CLIENT_BOUNCE_MS), "nothing committed");
        assert!(!Leaving { now_ms: T0 - 1, ..base }.is_client_bounce(CLIENT_BOUNCE_MS), "clock went back");
    }
}
