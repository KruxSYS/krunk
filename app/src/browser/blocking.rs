//! Ad and tracker blocking, privacy headers, tracking-parameter stripping,
//! HTTPS-only mode, HTTPS-First (0.35.0) and the filter-list updater.
//!
//! Hot path: [`TabPolicy::check`] runs on the engine's IO thread for every
//! request of a tab. It touches only in-memory state shared through
//! [`NetShared`] (engine, flags precomputed per navigation) and never the
//! database.

use super::Browser;
use crate::ffi::cef::{self as engine, NetRequest, NetVerdict, RequestPolicy, View};
use crate::ffi::http::{self, ProxyMode};
use crate::ffi::window::AppNotifier;
use crate::log::{info, warning};
use lb_core::assets;
use lb_core::blocker::{self, Allowlist, Blocker, Decision, ResourceKind, ScriptletEngine};
use lb_core::cert_exceptions::{CertProblem, SessionExceptions};
use lb_core::cookies;
use lb_core::embeds::{self, EmbedAllows, EmbedDecision};
use lb_core::filterlists::{self, Rebuilt, SourceSet, UpdateState, MAX_LIST_BYTES};
use lb_core::headers::Headers;
use lb_core::https_first::{self, HttpsFirst, Input as HfInput, Output as HfOutput, State as HfState};
use lb_core::pages::Page;
use lb_core::protection::{self, Protection, Referrer, ThirdPartyCookies, TrackerSet};
use lb_core::protocol::{ContentMessage, Event, PopupContent, Request};
use lb_core::storage::now_ms;
use lb_core::tabs::TabId;
use lb_core::urlclean::{self, LoadFailure, RewriteOptions};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Mutex, OnceLock, RwLock};

/// `WM_APP` code: the filter worker finished.
pub(super) const APP_FILTERS_READY: usize = 1;
/// `WM_APP` code: run deferred tasks.
pub(super) const APP_DEFERRED: usize = 2;
/// `WM_APP` code: a request was blocked (posted from the IO thread).
pub(super) const APP_SHIELD: usize = 4;
/// `WM_APP` code: a tab's document is (or no longer is) a Cloudflare challenge (0.27.1).
pub(super) const APP_CHALLENGE: usize = 7;
/// `WM_APP` code: "Always allow on this site" was clicked on an embed placeholder (0.28.0).
pub(super) const APP_EMBED_ALLOW: usize = 8;
/// Timer: push the shield counter (at most ~4 times a second).
pub(super) const SHIELD_TIMER: usize = 2;
const SHIELD_DEBOUNCE_MS: u32 = 250;
/// Timer: filter-list update check, a minute after start and then hourly
/// (a download happens only when the last check is a day old).
pub(super) const UPDATE_TIMER: usize = 3;
const FIRST_UPDATE_DELAY_MS: u32 = 60_000;
pub(super) const UPDATE_CHECK_INTERVAL_MS: u32 = 60 * 60 * 1000;
/// Rewrites of one navigation chain before giving up (defence in depth;
/// `navigation_rewrite` already reaches a fixed point after one).
const MAX_REWRITES: u8 = 3;
const DOWNLOAD_TIMEOUT_MS: i32 = 30_000;

/// `--log-blocked` (diagnostics): log every blocked request (without its
/// query string) to find what breaks a site.
pub(crate) static LOG_BLOCKED: AtomicBool = AtomicBool::new(false);

/// What a filter rebuild downloads first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Fetching {
    Nothing,
    /// Lists the user added that have no download yet.
    Added,
    /// Every list that is on (the daily update, "Update now").
    All,
}

/// What a reply owed after a rebuild carries.
pub(super) enum Owed {
    /// The settings page's filter status.
    Status,
    /// `{}`, or an error if the list `id` (just added) could not be downloaded.
    Added(String),
    /// The check of the user's filters.
    Report(filterlists::UserFiltersReport),
}

/// A reply owed to a page's request: (its tab, its request id, what it carries).
pub(super) type OwedReply = (Option<TabId>, Option<u32>, Owed);

/// Blocking state of the UI thread (lists, allowlist, updater).
pub(super) struct FilterState {
    pub allowlist: RefCell<Allowlist>,
    pub update: RefCell<UpdateState>,
    pub(super) busy: Cell<bool>,
    rx: RefCell<Option<mpsc::Receiver<Rebuilt>>>,
    /// Replies owed once the engine is rebuilt ("Update now", changes on krunk://adblock).
    pub(super) pending_replies: RefCell<Vec<OwedReply>>,
    /// A rebuild asked for while one runs: started when it finishes.
    queued: Cell<Option<Fetching>>,
    /// "My filters" (kept in the store under `USER_FILTERS_KEY`).
    pub user: RefCell<String>,
    /// Extensions' translated declarativeNetRequest rules (0.6.0).
    pub ext: RefCell<String>,
    /// Hosts the user allowed over plain HTTP this session (HTTPS-only).
    pub http_exceptions: RefCell<HashSet<String>>,
    /// HTTPS-First (0.35.0): hosts not upgraded (this session's fallbacks and the stored
    /// permanent ones), and this run's random session id the store remembers them by.
    pub https_first: RefCell<HashSet<String>>,
    pub https_first_session: String,
    /// Certificates the user continued past for this session, without "Remember" (default
    /// profile) and in private tabs (dropped with the last private tab).
    pub cert_session: RefCell<SessionExceptions>,
    pub cert_private: RefCell<SessionExceptions>,
}

impl FilterState {
    pub fn new() -> FilterState {
        FilterState {
            allowlist: RefCell::new(Allowlist::default()),
            update: RefCell::new(UpdateState::default()),
            busy: Cell::new(false),
            rx: RefCell::new(None),
            pending_replies: RefCell::new(Vec::new()),
            queued: Cell::new(None),
            user: RefCell::new(String::new()),
            ext: RefCell::new(String::new()),
            http_exceptions: RefCell::new(HashSet::new()),
            https_first: RefCell::new(HashSet::new()),
            https_first_session: https_first::new_session_id(),
            cert_session: RefCell::default(),
            cert_private: RefCell::default(),
        }
    }
}

/// Blocking state read by the engine's IO thread for every request.
#[derive(Default)]
pub(super) struct NetShared {
    engine: RwLock<Option<Arc<Blocker>>>,
    enabled: AtomicBool,
    /// Tracking protection (0.6.0): the cookie policy (`ThirdPartyCookies` as u8), the
    /// referrer policy (`Referrer` as u8) and the known-tracker hosts of the privacy lists.
    cookie_policy: AtomicU8,
    referrer_policy: AtomicU8,
    trackers: RwLock<Arc<TrackerSet>>,
    /// Top-level redirects seen by the IO thread (from, to), drained by the bounce timer.
    hops: Mutex<Vec<(String, String)>>,
    /// 0.36.0: sites whose top-level answer stored a cookie lately (site → Unix ms): the
    /// evidence that a redirect hop or a bounce page was stateful (`bounce.rs`).
    cookie_sites: Mutex<HashMap<String, i64>>,
    /// Custom request headers (0.6.0, Settings → Advanced → Request headers).
    headers: RwLock<Arc<Headers>>,
    has_header_rules: AtomicBool,
    notifier: OnceLock<AppNotifier>,
    /// An APP_SHIELD message is on its way to the UI thread.
    shield_posted: AtomicBool,
    /// 0.14.0: the VPN should run and neither it nor its stand-in is the engine's proxy: every
    /// web request is refused (only Krunk's own pages load).
    offline: AtomicBool,
    /// 0.17.0: who may load each installed extension's files from a tab
    /// (`web_accessible_resources`), by extension id.
    ext_access: RwLock<Arc<HashMap<String, lb_core::ext_guard::WebAccess>>>,
    /// 0.18.0: the requests under way, of all tabs (`lb_core::inflight`).
    inflight: Mutex<lb_core::inflight::InFlight>,
    /// 0.22.0: the VPN is for private tabs only: `offline` refuses only their requests.
    offline_private_only: AtomicBool,
    /// 0.28.0 embeds: the effective tracking protection (for the click-to-load decision),
    /// the stored "Always allow on this site" pairs (Settings `embedAllow`) and those just
    /// clicked, for the UI thread to store (top site, embed site).
    embed_protection: RwLock<Arc<Protection>>,
    embed_allow: RwLock<Arc<BTreeMap<String, Vec<String>>>>,
    embed_always: Mutex<Vec<(String, String)>>,
}

impl NetShared {
    pub fn set_ext_access(&self, access: HashMap<String, lb_core::ext_guard::WebAccess>) {
        if let Ok(mut a) = self.ext_access.write() {
            *a = Arc::new(access);
        }
    }

    /// May a tab's request for a file of an extension be answered (IO thread)? An unknown
    /// extension has no files: the answer is "not found" anyway.
    fn ext_request_allowed(&self, url: &str, initiator: &str, top_url: &str) -> bool {
        let Some(id) = lb_core::ext::id_of_url(url) else { return true };
        let Ok(access) = self.ext_access.read() else { return false };
        access.get(&id).is_none_or(|a| lb_core::ext_guard::request_allowed(a, &id, url, initiator, top_url))
    }

    /// The tab closed: its requests are forgotten.
    pub fn forget_tab(&self, tab: TabId) {
        if let Ok(mut f) = self.inflight.lock() {
            f.drop_tab(tab);
        }
    }

    /// The lines for krunk.log about requests pending too long (rate-limited there).
    pub fn slow_requests(&self, now: i64) -> Vec<lb_core::inflight::SlowReport> {
        self.inflight.lock().map(|mut f| f.slow(now)).unwrap_or_default()
    }

    pub fn engine(&self) -> Option<Arc<Blocker>> {
        self.engine.read().ok()?.clone()
    }

    pub fn set_engine(&self, engine: Blocker) {
        if let Ok(mut e) = self.engine.write() {
            *e = Some(Arc::new(engine));
        }
    }

    pub fn has_engine(&self) -> bool {
        self.engine.read().is_ok_and(|e| e.is_some())
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Relaxed)
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Relaxed);
    }

    /// Applies the cookie and referrer policies of a protection level (the lists go
    /// through the engine rebuild).
    pub fn set_protection(&self, p: &Protection) {
        let e = p.effective();
        self.cookie_policy.store(cookie_policy_code(e.third_party_cookies), Relaxed);
        self.referrer_policy.store(referrer_code(e.referrer), Relaxed);
        if let Ok(mut w) = self.embed_protection.write() {
            *w = Arc::new(e);
        }
    }

    /// The stored embed allows (Settings `embedAllow`, 0.28.0).
    pub fn set_embed_allow(&self, allow: &BTreeMap<String, Vec<String>>) {
        if let Ok(mut w) = self.embed_allow.write() {
            *w = Arc::new(allow.clone());
        }
    }

    /// The (top site, embed site) pairs "Always allow on this site" added since the last call.
    pub fn take_embed_always(&self) -> Vec<(String, String)> {
        self.embed_always.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default()
    }

    /// IO thread: "Always allow on this site": in force at once, stored by the UI thread.
    fn embed_always(&self, top_site: String, embed_site: String) {
        if let Ok(mut w) = self.embed_allow.write() {
            let mut map = (**w).clone();
            let list = map.entry(top_site.clone()).or_default();
            if !list.contains(&embed_site) {
                list.push(embed_site.clone());
            }
            *w = Arc::new(map);
        }
        if let Ok(mut v) = self.embed_always.lock() {
            v.push((top_site, embed_site));
        }
        if let Some(n) = self.notifier.get() {
            n.notify(APP_EMBED_ALLOW);
        }
    }

    pub fn set_headers(&self, h: &Headers) {
        self.has_header_rules.store(!h.rules.is_empty() || !h.send_client_hints, Relaxed);
        if let Ok(mut w) = self.headers.write() {
            *w = Arc::new(h.clone());
        }
    }

    /// The custom header rules for a page at `top` (cheap when there are none).
    fn header_rules(&self, top: &str) -> Vec<(String, Option<String>)> {
        if !self.has_header_rules.load(Relaxed) {
            return Vec::new();
        }
        let host = urlclean::host_of(top).unwrap_or_default();
        self.headers
            .read()
            .ok()
            .map(|h| {
                let mut out = h.hint_removals();
                out.extend(h.rules_for(&host));
                out
            })
            .unwrap_or_default()
    }

    pub fn set_trackers(&self, t: TrackerSet) {
        if let Ok(mut w) = self.trackers.write() {
            *w = Arc::new(t);
        }
    }

    fn trackers(&self) -> Option<Arc<TrackerSet>> {
        self.trackers.read().ok().map(|t| t.clone())
    }

    /// The redirect hops recorded since the last call.
    pub fn take_hops(&self) -> Vec<(String, String)> {
        self.hops.lock().map(|mut h| std::mem::take(&mut *h)).unwrap_or_default()
    }

    /// 0.36.0: did a top-level answer of `site` store a cookie at or after `since_ms`?
    pub fn cookie_saved_since(&self, site: &str, since_ms: i64) -> bool {
        self.cookie_sites.lock().is_ok_and(|c| c.get(site).is_some_and(|t| *t >= since_ms))
    }

    /// IO thread: a top-level answer from `url` stored a cookie.
    fn note_cookie_site(&self, url: &str) {
        let Some(site) = protection::host_site(url) else { return };
        let now = now_ms();
        if let Ok(mut c) = self.cookie_sites.lock() {
            if c.len() >= MAX_COOKIE_SITES {
                c.retain(|_, t| now - *t <= COOKIE_SITE_KEEP_MS);
            }
            if c.len() < MAX_COOKIE_SITES || c.contains_key(&site) {
                c.insert(site, now);
            }
        }
    }

    /// `private_only` (0.22.0): only private tabs are refused (the VPN is for them only).
    pub fn set_offline(&self, on: bool, private_only: bool) {
        self.offline_private_only.store(private_only, Relaxed);
        self.offline.store(on, Relaxed);
    }

    pub fn set_notifier(&self, n: AppNotifier) {
        let _ = self.notifier.set(n);
    }

    /// IO thread: wake the UI thread to refresh the shield (once per batch).
    fn blocked_one(&self) {
        if !self.shield_posted.swap(true, Relaxed) {
            if let Some(n) = self.notifier.get() {
                n.notify(APP_SHIELD);
            }
        }
    }
}

fn cookie_policy_code(p: ThirdPartyCookies) -> u8 {
    match p {
        ThirdPartyCookies::Off => 0,
        ThirdPartyCookies::Trackers => 1,
        ThirdPartyCookies::All => 2,
    }
}

fn referrer_code(r: Referrer) -> u8 {
    match r {
        Referrer::Full => 0,
        Referrer::Origin => 1,
        Referrer::None => 2,
    }
}

fn referrer_from_code(c: u8) -> Referrer {
    match c {
        1 => Referrer::Origin,
        2 => Referrer::None,
        _ => Referrer::Full,
    }
}

/// Most redirect hops kept between two bounce-timer ticks.
const MAX_HOPS: usize = 256;
/// 0.36.0: the cookie-storing sites kept for the bounce timer (and for how long when full).
const MAX_COOKIE_SITES: usize = 512;
const COOKIE_SITE_KEEP_MS: i64 = 30 * 60 * 1000;

/// Blocked addresses the shield panel lists (the rest are on krunk://adblock).
const SHIELD_RECENT: usize = 6;

/// The part of a tab's network state the IO thread reads.
#[derive(Default)]
struct TabShared {
    /// URL of the top-level navigation in progress or loaded.
    top_url: Mutex<String>,
    /// The address (without fragment) of a navigation the host itself started and allowed:
    /// the address bar, a tab the host opened, an extension's Options. Its document request
    /// may be for an extension's page whatever initiator the engine reports (0.17.0: it
    /// reports an opaque one for a new tab, and the page stayed blank).
    host_nav: Mutex<String>,
    /// The last top-level requests and the `Referer` the engine sent with each (a download
    /// fetched in parts sends the same one).
    navigations: Mutex<std::collections::VecDeque<(String, String)>>,
    /// What was blocked on the page (see `lb_core::blocklog`; memory only).
    blocked_log: Mutex<std::collections::VecDeque<lb_core::blocklog::Entry>>,
    /// Ad blocking is off for this page (allowlisted site).
    allowed: AtomicBool,
    blocked: AtomicU32,
    /// Bytes received by this tab's requests (the task manager's network rate).
    received: AtomicU64,
    /// The tab's id (0 until the view belongs to a tab) and whether it is private.
    id: AtomicU32,
    private: AtomicBool,
    /// The load trace's filtering cost of the navigation under way (0.26.0).
    cost: crate::perf::NetCost,
    /// 0.27.1: the tab's last top-level document was a Cloudflare challenge.
    challenge: AtomicBool,
    /// 0.28.0: the embed placeholders' nonces and the embed sites loaded with "Load" on the
    /// page (forgotten when the tab goes to another page).
    embeds: Mutex<TabEmbeds>,
    /// 0.35.0 HTTPS-First: a top-level response over HTTPS arrived since the upgrade started
    /// (a server that answers is never downgraded).
    https_response: AtomicBool,
}

#[derive(Default)]
struct TabEmbeds {
    nonces: embeds::Nonces,
    session: HashSet<String>,
}

/// The network policy of one tab (runs on the IO thread).
struct TabPolicy {
    net: Arc<NetShared>,
    tab: Arc<TabShared>,
}

impl RequestPolicy for TabPolicy {
    fn check(&self, req: &NetRequest<'_>) -> NetVerdict {
        if req.resource_type == 0 {
            if let Ok(mut n) = self.tab.navigations.lock() {
                if n.len() >= 8 {
                    n.pop_front();
                }
                n.push_back((req.url.to_string(), req.referrer.to_string()));
            }
        }
        if blocker::is_internal(req.url) {
            // Only built-in pages may load from the internal origins.
            let top_level = req.resource_type == 0;
            return if assets::internal_request_allowed(req.url, req.initiator, top_level) {
                NetVerdict::Allow { referrer: None, headers: Vec::new() }
            } else {
                NetVerdict::Block
            };
        }
        // An extension's files (0.17.0): its own documents load them, a web page only what the
        // manifest lists under `web_accessible_resources` for it.
        if req.url.contains(lb_core::ext::HOST_SUFFIX) {
            let top = self.tab.top_url.lock().map(|t| t.clone()).unwrap_or_default();
            let by_host = req.resource_type == 0
                && self.tab.host_nav.lock().is_ok_and(|h| !h.is_empty() && *h == without_fragment(req.url));
            if !by_host && !self.net.ext_request_allowed(req.url, req.initiator, &top) {
                return NetVerdict::Block;
            }
        }
        let own_host =
            || urlclean::host_of(req.url).is_some_and(|h| h == "krunk.invalid" || h.ends_with(".krunk.invalid"));
        let offline = self.net.offline.load(Relaxed)
            && (self.tab.private.load(Relaxed) || !self.net.offline_private_only.load(Relaxed));
        if offline && blocker::is_filterable(req.url) && !own_host() {
            // The VPN couldn't start: nothing leaves (fail-closed), not even past the engine's
            // missing proxy setting.
            return NetVerdict::Block;
        }
        // 0.28.0: a bot check (captcha, anti-bot service) is left alone at every level: no list
        // blocks it and its referrer is the engine's (`lb_core::challenge`).
        let challenge = lb_core::challenge::is_challenge_request(req.url, req.initiator);
        let tab_allowed = self.tab.allowed.load(Relaxed);
        let filterable = blocker::is_filterable(req.url);
        let top = self.tab.top_url.lock().map(|t| t.clone()).unwrap_or_default();
        let sub_frame = req.resource_type == 1;
        // 0.28.0 embeds: a placeholder's button came back (the marked request is answered
        // here, the marker never reaches the site); a forged or stale marker is an ordinary
        // request (the placeholder again).
        if sub_frame && filterable && !tab_allowed {
            if let Some(v) = self.embed_marker(req.url, &top) {
                return v;
            }
        }
        // Embeds the user let load (this page, or always on this site): the frame and what it
        // loads are not list-blocked and say where they are embedded (the origin).
        let embed_allowed = filterable && !tab_allowed && self.embed_allowed(req, &top);
        // Tracking protection: a cross-site request says at most the origin it comes from
        // (nothing in Strict, except to and from video players); off for sites the shield
        // exempts.
        let referrer = if tab_allowed || challenge {
            None
        } else if embed_allowed && sub_frame {
            // (Also replaces the stand-in redirect page's address, which has the marker.)
            urlclean::origin_of(&top).filter(|o| o.starts_with("http")).map(|o| format!("{o}/"))
        } else if embed_allowed {
            protection::trim_referrer(req.referrer, req.url, Referrer::Origin)
        } else {
            embeds::referrer_for(
                req.referrer,
                req.url,
                req.resource_type,
                req.initiator,
                referrer_from_code(self.net.referrer_policy.load(Relaxed)),
            )
        };
        let headers = NetVerdict::Allow { referrer, headers: self.net.header_rules(&top) };
        if tab_allowed || embed_allowed || challenge || !filterable {
            return headers;
        }
        let kind = ResourceKind::from_cef_resource_type(req.resource_type, req.url);
        let listed = match (self.net.enabled(), kind, self.net.engine()) {
            (true, Some(kind), Some(engine)) => match engine.check(req.url, &top, kind) {
                Decision::Allow => None,
                Decision::Block => Some(NetVerdict::Block),
                Decision::Redirect { content_type, body } => Some(NetVerdict::Respond { content_type, body }),
            },
            _ => None,
        };
        let placeholder = if sub_frame {
            self.embed_placeholder(req.url, &top, matches!(listed, Some(NetVerdict::Block)))
        } else {
            None
        };
        let Some(kind) = kind else { return headers };
        let verdict = match (placeholder, listed) {
            (Some(p), _) => p,
            (None, Some(v)) => v,
            (None, None) => return headers,
        };
        if LOG_BLOCKED.load(Relaxed) {
            // No query, no fragment, no `user:password@` (0.11.7, audit C15).
            let clean = urlclean::strip_credentials(req.url);
            let url = clean.split(['?', '#']).next().unwrap_or("");
            let how = if matches!(verdict, NetVerdict::Block) { "blocked" } else { "redirected" };
            crate::log::info!("{how} {kind:?} {url} (page {})", urlclean::host_of(&top).unwrap_or_default());
        }
        if let Ok(mut log) = self.tab.blocked_log.lock() {
            if log.len() >= lb_core::blocklog::MAX_ENTRIES {
                log.pop_front();
            }
            log.push_back(lb_core::blocklog::Entry {
                url: req.url.to_string(),
                page: top.clone(),
                kind,
                redirected: matches!(verdict, NetVerdict::Respond { .. }),
            });
        }
        self.tab.blocked.fetch_add(1, Relaxed);
        self.net.blocked_one();
        verdict
    }

    fn loaded(&self, bytes: u64) {
        self.tab.received.fetch_add(bytes, Relaxed);
    }

    fn started(&self, id: u64, req: &NetRequest<'_>, get: bool) -> bool {
        let (tab, private) = (self.tab.id.load(Relaxed), self.tab.private.load(Relaxed));
        let Ok(mut f) = self.net.inflight.lock() else { return false };
        let around = f.start(id, tab, private, req.url, get, req.resource_type, now_ms());
        drop(f);
        if around {
            // The first few in the log (no address: the tab says enough).
            static LOGGED: AtomicU32 = AtomicU32::new(0);
            if LOGGED.fetch_add(1, Relaxed) < 20 {
                info!(
                    "tab {tab}: a {} request goes around the cache (another tab waits for an answer for the same address)",
                    lb_core::inflight::kind_name(req.resource_type)
                );
            }
        }
        around
    }

    fn answered(&self, id: u64) {
        if let Ok(mut f) = self.net.inflight.lock() {
            f.answered(id);
        }
    }

    fn finished(&self, id: u64) {
        if let Ok(mut f) = self.net.inflight.lock() {
            f.finish(id);
        }
    }

    fn cookie_allowed(&self, url: &str) -> bool {
        let policy = self.net.cookie_policy.load(Relaxed);
        // 0.28.0: a bot check keeps its cookies (its "passed" token lives in them).
        if policy == 0 || self.tab.allowed.load(Relaxed) || lb_core::challenge::is_challenge_url(url) {
            return true;
        }
        let top = self.tab.top_url.lock().map(|t| t.clone()).unwrap_or_default();
        if !cookies::is_third_party(&top, url) {
            return true;
        }
        if policy == 2 {
            return false;
        }
        // Trackers only: a third party the privacy lists name.
        let Some(host) = urlclean::host_of(url) else { return true };
        !self.net.trackers().is_some_and(|t| t.is_tracker(&host))
    }

    fn perf_cost(&self) -> Option<&crate::perf::NetCost> {
        Some(&self.tab.cost)
    }

    fn main_frame_response(&self, url: &str, cf_challenge: bool) {
        if url.starts_with("https://") {
            self.tab.https_response.store(true, Relaxed);
        }
        if self.tab.challenge.swap(cf_challenge, Relaxed) != cf_challenge {
            if let Some(n) = self.net.notifier.get() {
                n.notify(APP_CHALLENGE);
            }
        }
    }

    fn main_frame_cookie_saved(&self, url: &str) {
        // Private tabs leave nothing behind, and their cookies are not the default profile's.
        if !self.tab.private.load(Relaxed) {
            self.net.note_cookie_site(url);
        }
    }

    fn redirected(&self, resource_type: i32, from_url: &str, new_url: &str) {
        if resource_type != 0 {
            return;
        }
        if let Ok(mut h) = self.net.hops.lock() {
            if h.len() < MAX_HOPS {
                h.push((from_url.to_string(), new_url.to_string()));
            }
        }
    }
}

impl TabPolicy {
    /// A sub-frame request with a placeholder's marker: a valid one is used up, the frame's
    /// site allowed for this page (and stored with "always", except in private tabs) and the
    /// frame sent on to the clean address. `None`: no marker, or not a valid one.
    fn embed_marker(&self, url: &str, top: &str) -> Option<NetVerdict> {
        let (clean, marker) = embeds::strip_marker(url);
        let (nonce, always) = marker?;
        let site = protection::host_site(&clean)?;
        {
            let mut e = self.tab.embeds.lock().ok()?;
            if !e.nonces.consume(&nonce, &clean, now_ms()) {
                return None;
            }
            e.session.insert(site.clone());
        }
        if always && !self.tab.private.load(Relaxed) {
            if let Some(top_site) = protection::host_site(top) {
                self.net.embed_always(top_site, site);
            }
        }
        Some(NetVerdict::Respond {
            content_type: "text/html; charset=utf-8".into(),
            body: embeds::redirect_html(&clean).into_bytes(),
        })
    }

    /// Did the user let this frame (by its address) or this request (by the document that
    /// makes it) load on the page? Only third parties: the page's own site is never an embed.
    fn embed_allowed(&self, req: &NetRequest<'_>, top: &str) -> bool {
        let by = if req.resource_type == 1 { req.url } else { req.initiator };
        if by.is_empty() {
            return false;
        }
        let Ok(e) = self.tab.embeds.lock() else { return false };
        let Some(stored) = self.net.embed_allow.read().ok().map(|s| s.clone()) else { return false };
        if e.session.is_empty() && stored.is_empty() {
            return false;
        }
        protection::host_site(by) != protection::host_site(top)
            && (EmbedAllows { stored: &stored, session: &e.session }).allows(top, by)
    }

    /// The click-to-load placeholder for a sub-frame document, if it gets one (allowed embeds
    /// never get here).
    fn embed_placeholder(&self, url: &str, top: &str, list_blocked: bool) -> Option<NetVerdict> {
        let protection = self.net.embed_protection.read().ok()?.clone();
        let (stored, session) = (BTreeMap::new(), HashSet::new());
        let allows = EmbedAllows { stored: &stored, session: &session };
        if embeds::embed_decision(&protection, top, url, list_blocked, &allows) != EmbedDecision::Placeholder {
            return None;
        }
        let (clean, _) = embeds::strip_marker(url);
        let now = now_ms();
        let mut e = self.tab.embeds.lock().ok()?;
        let nonce = e.nonces.issue(&clean, now);
        let always = (!self.tab.private.load(Relaxed)).then(|| e.nonces.issue(&clean, now));
        drop(e);
        Some(NetVerdict::Respond {
            content_type: "text/html; charset=utf-8".into(),
            body: embeds::placeholder_html(&clean, &nonce, always.as_deref()).into_bytes(),
        })
    }
}

/// Per-tab network state (UI thread), with the part shared with the IO thread.
fn without_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

pub(super) struct TabNet {
    io: Arc<TabShared>,
    net: Arc<NetShared>,
    /// The page has a login form (key icon in the address bar).
    pub login_form: Cell<bool>,
    /// The page's videos as the media script reports them (Picture-in-Picture, 0.6.0).
    pub videos: RefCell<Vec<lb_core::protocol::VideoInfo>>,
    /// Site-specific cosmetic CSS and generic-hide data for the page.
    pub css: RefCell<String>,
    pub generichide: Cell<bool>,
    pub exceptions: RefCell<HashSet<String>>,
    /// The address of the document the tab shows (the engine's last address change), not of
    /// a navigation that only started.
    pub committed: RefCell<String>,
    /// HTTPS-only: the http:// URL the current navigation was upgraded from.
    pub upgraded_from: RefCell<Option<String>>,
    /// The (https URL, http URL) of an upgrade we just issued.
    pending_upgrade: RefCell<Option<(String, String)>>,
    /// A rewrite navigation we issued and its chain length.
    rewriting: Cell<bool>,
    rewrites: Cell<u8>,
    /// A top-level navigation started and has not been recorded in history
    /// (a page can stop and start loading several times).
    pub visit_pending: Cell<bool>,
    /// The blocked count last written to the log.
    logged_blocked: Cell<u32>,
    /// The certificate error the tab hit last, kept while its interstitial shows: "Continue
    /// anyway" must match it.
    pub cert_problem: RefCell<Option<CertProblem>>,
    /// That error was just refused: the failed load shows the interstitial.
    pub cert_refused: Cell<bool>,
    /// HTTPS-First (0.35.0): the decision for the tab's navigation.
    https_first: RefCell<HttpsFirst>,
    /// The `https://` address the address bar made of input typed without a scheme, until its
    /// navigation starts.
    typed_schemeless: RefCell<Option<String>>,
    /// Counts the upgrades' timers: only the latest one may fall back.
    https_first_timer: Cell<u32>,
}

impl TabNet {
    /// A top-level navigation passed the navigation rules: remembered when the host started
    /// it, forgotten otherwise (see `TabShared::host_nav`).
    pub fn note_navigation(&self, url: &str, host: bool) {
        if let Ok(mut h) = self.io.host_nav.lock() {
            *h = if host { without_fragment(url).to_string() } else { String::new() };
        }
    }

    pub fn new(net: Arc<NetShared>, private: bool) -> TabNet {
        TabNet {
            io: Arc::new(TabShared { private: AtomicBool::new(private), ..TabShared::default() }),
            net,
            login_form: Cell::new(false),
            videos: RefCell::new(Vec::new()),
            css: RefCell::new(String::new()),
            generichide: Cell::new(false),
            exceptions: RefCell::new(HashSet::new()),
            committed: RefCell::new(String::new()),
            upgraded_from: RefCell::new(None),
            pending_upgrade: RefCell::new(None),
            rewriting: Cell::new(false),
            rewrites: Cell::new(0),
            visit_pending: Cell::new(false),
            logged_blocked: Cell::new(0),
            cert_problem: RefCell::new(None),
            cert_refused: Cell::new(false),
            https_first: RefCell::new(HttpsFirst::default()),
            typed_schemeless: RefCell::new(None),
            https_first_timer: Cell::new(0),
        }
    }

    /// 0.27.1: the tab shows a Cloudflare challenge (its last top-level response said so).
    pub fn challenge(&self) -> bool {
        self.io.challenge.load(Relaxed)
    }

    /// The tab the view belongs to (0 before it belongs to one).
    pub fn tab_id(&self) -> TabId {
        self.io.id.load(Relaxed)
    }

    /// The request policy for this tab's view.
    pub fn policy(&self) -> Arc<dyn RequestPolicy> {
        Arc::new(TabPolicy { net: self.net.clone(), tab: self.io.clone() })
    }

    pub fn blocked(&self) -> u32 {
        self.io.blocked.load(Relaxed)
    }

    /// The load trace's counters of this tab's requests (0.26.0).
    pub fn perf_cost(&self) -> &crate::perf::NetCost {
        &self.io.cost
    }

    /// The view belongs to tab `id` now (its requests are counted for it, 0.18.0).
    pub fn set_tab(&self, id: TabId, private: bool) {
        self.io.id.store(id, Relaxed);
        self.io.private.store(private, Relaxed);
    }

    /// The tab's requests under way and the age of the oldest.
    pub fn pending(&self, now: i64) -> lb_core::inflight::Pending {
        let id = self.io.id.load(Relaxed);
        self.net.inflight.lock().map(|f| f.pending(id, now)).unwrap_or_default()
    }

    /// Bytes this tab's requests received so far.
    pub fn received(&self) -> u64 {
        self.io.received.load(Relaxed)
    }

    /// What was blocked on the page so far (oldest first).
    pub fn blocked_entries(&self) -> Vec<lb_core::blocklog::Entry> {
        self.io.blocked_log.lock().map(|l| l.iter().cloned().collect()).unwrap_or_default()
    }

    /// The `Referer` the engine sent with its last top-level request for `url`: `Some("")`
    /// for none, `None` if the request was not seen.
    pub fn engine_referrer(&self, url: &str) -> Option<String> {
        let n = self.io.navigations.lock().ok()?;
        n.iter().rev().find(|(u, _)| u == url).map(|(_, r)| r.clone())
    }

    pub fn allowed(&self) -> bool {
        self.io.allowed.load(Relaxed)
    }

    pub fn top_url(&self) -> String {
        self.io.top_url.lock().map(|t| t.clone()).unwrap_or_default()
    }
}

impl Browser {
    // ------------------------------------------------------------ startup

    /// Loads the allowlist and the engine (from cache if valid, otherwise
    /// compiled on a worker) and schedules the daily update check.
    pub(super) fn init_filters(&self) {
        let enabled = self.settings.borrow().adblock_enabled;
        let f = &self.filters;
        self.net.set_enabled(enabled);
        self.net.set_protection(&self.settings.borrow().protection);
        self.net.set_embed_allow(&self.settings.borrow().embed_allow);
        self.net.set_headers(&self.settings.borrow().headers);
        self.load_trackers();
        *f.allowlist.borrow_mut() = Allowlist::new(self.store.borrow().allowlist().unwrap_or_default());
        match self.store.borrow().permanent_https_first_exceptions() {
            Ok(hosts) => f.https_first.borrow_mut().extend(hosts),
            Err(e) => warning!("https-first exceptions: {e}"),
        }
        *f.user.borrow_mut() =
            self.store.borrow().kv_get(filterlists::USER_FILTERS_KEY).ok().flatten().unwrap_or_default();
        if !enabled {
            info!("ad blocking is off");
            self.push_preconnect_block();
            return;
        }
        let state = std::fs::read_to_string(self.dirs.filters().join("state.json"))
            .map(|j| UpdateState::from_json(&j))
            .unwrap_or_default();
        let key = filterlists::cache_key_for(&self.filter_sources().sources(), &state);
        let t = std::time::Instant::now();
        let cached =
            std::fs::read(self.dirs.engine_cache()).ok().and_then(|data| Blocker::deserialize(&data, key).ok());
        info!("filter lists: {}", state.schedule_note(now_ms()));
        *f.update.borrow_mut() = state;
        let scriptlets = std::fs::read(self.dirs.scriptlet_cache())
            .ok()
            .filter(|b| ScriptletEngine::stored_key(b) == Some(blocker::scriptlet_key(key)));
        match (cached, scriptlets) {
            (Some(engine), Some(scriptlets)) => {
                info!(
                    "filter engine loaded from cache in {} ms; scriptlet engine {} KB",
                    t.elapsed().as_millis(),
                    scriptlets.len() / 1024
                );
                self.net.set_engine(engine);
                self.set_scriptlet_engine(Some(scriptlets));
                self.push_preconnect_block();
            }
            (cached, _) => {
                info!("filter engine cache missing or stale; compiling");
                if let Some(engine) = cached {
                    // Block with it meanwhile; the scriptlets come with the rebuild.
                    self.net.set_engine(engine);
                }
                self.spawn_filter_job_forced(Fetching::Added, true);
            }
        }
        if let Some(w) = self.app() {
            w.set_timer(UPDATE_TIMER, FIRST_UPDATE_DELAY_MS);
        }
    }

    /// UPDATE_TIMER: download the lists if the last check is a day old.
    /// Runs hourly, so a browser left open for days still updates.
    pub(super) fn scheduled_filter_check(&self) {
        let now = now_ms();
        let (due, note) = {
            let u = self.filters.update.borrow();
            (u.update_due(now), u.schedule_note(now))
        };
        if due && self.net.enabled() && !self.filters.busy.get() {
            info!("filter lists: {note}; updating");
            self.update_filter_lists(None);
        }
    }

    /// 0.26.0: hands the engine the hosts it must never preconnect to or pre-resolve
    /// (`lb_core::preconnect_block`): from the lists in use, made on a worker (the lists are
    /// large); empty at once when ad blocking is off. Called whenever the lists or the switch
    /// change. A newer call wins over a slower older one.
    pub(super) fn push_preconnect_block(&self) {
        static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let gen = GENERATION.fetch_add(1, Relaxed) + 1;
        // Measurement builds: KRUNK_PERF_OFF=preconnect-block hands the engine an empty set
        // (0.26.0 A/B of its cost).
        #[cfg(feature = "perf-probe")]
        let off = super::perf_probe::off("preconnect-block");
        #[cfg(not(feature = "perf-probe"))]
        let off = false;
        if off || !self.settings.borrow().adblock_enabled {
            engine::set_blocked_hosts(&[]);
            return;
        }
        let dir = self.dirs.filters();
        let sources = self.filter_sources();
        let state = self.filters.update.borrow().clone();
        let spawned = std::thread::Builder::new().name("preconnect-block".into()).spawn(move || {
            let texts = filterlists::current_texts(&dir, &sources.sources(), &state);
            let hosts = lb_core::preconnect_block::blocked_hosts(texts.iter().map(|(_, t)| t.as_str()));
            engine::post_ui_from_any(move || {
                if GENERATION.load(Relaxed) == gen {
                    engine::set_blocked_hosts(&hosts);
                }
            });
        });
        if spawned.is_err() {
            warning!("preconnect: could not start the blocked-host worker");
        }
    }

    /// Everything the engine is built from, as the settings and "My filters" say now.
    /// The known-tracker hosts for the cookie policy, from the privacy lists' current
    /// texts (a download or the bundled copy).
    pub(super) fn load_trackers(&self) {
        let ids: Vec<String> = protection::TRACKER_LISTS.iter().map(|s| s.to_string()).collect();
        let texts = filterlists::current_texts(
            &self.dirs.filters(),
            &filterlists::Sources::builtin(&ids),
            &self.filters.update.borrow(),
        );
        let t = TrackerSet::from_lists(texts.iter().map(|(_, t)| t.as_str()));
        info!("tracking protection: {} known tracker hosts", t.len());
        self.net.set_trackers(t);
    }

    pub(super) fn filter_sources(&self) -> SourceSet {
        let s = self.settings.borrow();
        SourceSet {
            builtin: s.effective_filter_lists(),
            custom: s.custom_lists.clone(),
            user: self.filters.user.borrow().clone(),
            ext: self.filters.ext.borrow().clone(),
        }
    }

    /// The extensions' rules changed: rebuild the engine when they differ (0.6.0).
    pub(super) fn set_ext_filters(&self, text: String) {
        if *self.filters.ext.borrow() == text {
            return;
        }
        let rules = filterlists::rule_count(&text);
        *self.filters.ext.borrow_mut() = text;
        if self.settings.borrow().adblock_enabled {
            info!("extensions: {rules} network rule(s) in the blocker");
            self.spawn_filter_job(Fetching::Nothing);
        }
    }

    /// Starts the worker that (optionally downloads and) rebuilds the engine.
    pub(super) fn spawn_filter_job(&self, fetching: Fetching) {
        self.spawn_filter_job_forced(fetching, false);
    }

    /// Like [`Browser::spawn_filter_job`]; `force` compiles even if the
    /// lists did not change (the scriptlet engine cache is missing). While a rebuild runs,
    /// another one is queued (it reads the sources when it starts).
    fn spawn_filter_job_forced(&self, fetching: Fetching, force: bool) {
        let f = &self.filters;
        if f.busy.replace(true) {
            f.queued.set(Some(f.queued.get().map_or(fetching, |q| q.max(fetching))));
            return;
        }
        let Some(window) = self.app() else {
            f.busy.set(false);
            return;
        };
        let notifier = window.notifier();
        let dir = self.dirs.filters();
        let cache_path = self.dirs.engine_cache();
        let scriptlet_path = self.dirs.scriptlet_cache();
        let sources = self.filter_sources();
        let route = self.own_route();
        let mut state = f.update.borrow().clone();
        let current_key = if force { None } else { self.net.engine().map(|e| e.key()) };
        let (tx, rx) = mpsc::channel();
        *f.rx.borrow_mut() = Some(rx);
        let skip_reason = (fetching != Fetching::Nothing && route.is_none()).then(|| {
            self.own_route_skipped("Updates are skipped while a SOCKS proxy is configured (it would bypass the proxy)")
        });
        if let Some(reason) = &skip_reason {
            state.last_error = Some(reason.clone());
        }
        let download = fetching != Fetching::Nothing && skip_reason.is_none();
        let only_added = fetching == Fetching::Added;
        let spawned = std::thread::Builder::new().name("filter-lists".into()).spawn(move || {
            let _ = std::fs::create_dir_all(&dir);
            // Without a route nothing is downloaded (`download` is false).
            let mode = route.unwrap_or_else(ProxyMode::system);
            let fetch = move |url: &str| http::get(url, MAX_LIST_BYTES, &mode, DOWNLOAD_TIMEOUT_MS);
            let fetch_ref: &dyn Fn(&str) -> Result<Vec<u8>, String> = &fetch;
            let r = filterlists::rebuild_sources(
                &dir,
                &sources.sources(),
                state,
                download.then_some(fetch_ref),
                only_added,
                current_key,
                now_ms(),
            );
            if let Some(cache) = &r.cache {
                let _ = lb_core::vault::write_atomic(&cache_path, cache);
            }
            if let Some(scriptlets) = &r.scriptlets {
                let _ = lb_core::vault::write_atomic(&scriptlet_path, scriptlets);
            }
            let _ = lb_core::vault::write_atomic(&dir.join("state.json"), r.state.to_json().as_bytes());
            let _ = tx.send(r);
            notifier.notify(APP_FILTERS_READY);
        });
        if spawned.is_err() {
            f.busy.set(false);
            warning!("could not start the filter-list worker");
        }
    }

    /// The worker finished: swap in the new engine (UI thread).
    pub(super) fn filters_ready(&self) {
        let f = &self.filters;
        let result = f.rx.borrow().as_ref().and_then(|rx| rx.try_recv().ok());
        let Some(r) = result else { return };
        f.busy.set(false);
        if let Some(engine) = r.engine {
            info!("filter engine rebuilt; scriptlet engine {} KB", r.scriptlets.as_ref().map_or(0, |s| s.len() / 1024));
            self.net.set_engine(engine);
            self.set_scriptlet_engine(r.scriptlets);
            self.push_preconnect_block();
        }
        let checked = r.state.last_check_ms != f.update.borrow().last_check_ms;
        if let Some(e) = &r.state.last_error {
            warning!("filter-list update: {e}");
        } else if checked {
            info!("filter lists checked; {}", r.state.schedule_note(now_ms()));
        }
        *f.update.borrow_mut() = r.state;
        if checked {
            self.load_trackers();
        }
        if let Some(next) = f.queued.take() {
            // The sources changed meanwhile: the replies wait for the engine that has them.
            self.spawn_filter_job(next);
            return;
        }
        self.answer_filter_replies();
    }

    /// Answers the replies owed after a rebuild (also when no rebuild could start).
    pub(super) fn answer_filter_replies(&self) {
        let replies: Vec<_> = self.filters.pending_replies.borrow_mut().drain(..).collect();
        let mut failed = Vec::new();
        for (tab, req_id, owed) in replies {
            let event = match owed {
                Owed::Status => Event::ok(req_id, self.filter_status()),
                Owed::Report(r) => Event::ok(req_id, r),
                Owed::Added(id) => {
                    let state = self.filters.update.borrow();
                    if state.downloaded.contains_key(&id) {
                        Event::ok(req_id, serde_json::json!({}))
                    } else {
                        let why = state.errors.get(&id).cloned().or_else(|| state.last_error.clone());
                        failed.push(id);
                        Event::err(
                            req_id,
                            format!("Could not add the list: {}", why.as_deref().unwrap_or("no download")),
                        )
                    }
                }
            };
            self.reply(tab, event);
        }
        // A list that could not be downloaded is not kept.
        if !failed.is_empty() {
            self.change_settings(|s| s.custom_lists.retain(|l| !failed.contains(&filterlists::custom_id(&l.url))));
        }
    }

    /// Hands the scriptlet engine (or, with `None`, just the allowlist and
    /// the on/off state) to the renderers.
    pub(super) fn set_scriptlet_engine(&self, bytes: Option<Vec<u8>>) {
        let bytes = bytes.and_then(|b| ScriptletEngine::stored_key(&b).map(|k| (k, b)));
        let allow = self.filters.allowlist.borrow().hosts();
        crate::ffi::cef::set_scriptlets(bytes, allow, self.net.enabled());
    }

    /// "Update now" (settings page) or the scheduled daily check.
    pub(super) fn update_filter_lists(&self, reply_to: Option<(Option<TabId>, Option<u32>)>) {
        if !self.net.enabled() {
            if let Some((tab, req_id)) = reply_to {
                self.reply(tab, Event::err(req_id, "Ad blocking is turned off"));
            }
            return;
        }
        if let Some((tab, req_id)) = reply_to {
            self.filters.pending_replies.borrow_mut().push((tab, req_id, Owed::Status));
        }
        self.spawn_filter_job(Fetching::All);
    }

    fn filter_status(&self) -> serde_json::Value {
        self.filter_status_with(&Default::default())
    }

    /// The lists (with their rule counts from `rules`, by id), the last update and "My
    /// filters" (settings page and krunk://adblock).
    pub(super) fn filter_status_with(&self, rules: &std::collections::BTreeMap<String, usize>) -> serde_json::Value {
        let state = self.filters.update.borrow();
        let set = self.filter_sources();
        serde_json::json!({
            "enabled": self.net.enabled(),
            "lastCheck": (state.last_check_ms > 0).then_some(state.last_check_ms),
            "lastError": state.last_error,
            "busy": self.filters.busy.get(),
            "lists": filterlists::list_infos(&set, &state, rules),
            "userRules": filterlists::rule_count(&set.user),
        })
    }

    // ------------------------------------------------------------ per tab

    /// Cosmetic filtering for a new tab view (request blocking and the
    /// privacy scripts are part of the view's options).
    pub(super) fn hook_blocking(&self, id: TabId, c: &View, net: Rc<TabNet>) {
        let weak = self.me.clone();
        let c2 = c.clone();
        c.on_load_start(move || {
            crate::perf::load_mark(id, crate::perf::Mark::LoadStart);
            let _s = crate::perf::LoadSpan::handler(id, "load_start");
            let Some(b) = weak.upgrade() else { return };
            b.apply_default_zoom(&c2);
            if !b.net.enabled() || net.allowed() {
                return;
            }
            let css = net.css.borrow().clone();
            if !css.is_empty() {
                c2.execute_script(&assets::style_injection_script(&css));
            }
        });
    }

    /// A top-level navigation is starting in a tab, after the internal-page policy
    /// allowed it. Returns `Some(url)` if the navigation must be cancelled
    /// and restarted at `url` (tracking parameters, HTTPS upgrade).
    pub(super) fn navigation_starting(&self, net: &TabNet, uri: &str, redirected: bool) -> Option<String> {
        // HTTPS-only: the site sent our upgrade back to http:// - show the
        // interstitial rather than upgrading again in an endless loop.
        let in_flight = net.upgraded_from.borrow().is_some();
        if let Some(page) = urlclean::https_only_downgrade(in_flight, redirected, uri) {
            *net.upgraded_from.borrow_mut() = None;
            net.pending_upgrade.borrow_mut().take();
            return Some(page);
        }
        // Our own rewrite arriving: keep the chain count, else start over.
        if !net.rewriting.replace(false) {
            net.rewrites.set(0);
        }
        let pending = net.pending_upgrade.borrow_mut().take();
        *net.upgraded_from.borrow_mut() = pending.filter(|(https, _)| https == uri).map(|(_, http)| http);

        if !blocker::is_internal(uri) && net.rewrites.get() < MAX_REWRITES {
            let opts = {
                let s = self.settings.borrow();
                RewriteOptions { strip_tracking: s.strip_tracking_params, https_only: s.https_only }
            };
            if let Some(rw) = urlclean::navigation_rewrite(uri, opts, &self.filters.http_exceptions.borrow()) {
                net.rewrites.set(net.rewrites.get() + 1);
                net.rewriting.set(true);
                if rw.upgraded {
                    let http = urlclean::navigation_rewrite(
                        uri,
                        RewriteOptions { strip_tracking: opts.strip_tracking, https_only: false },
                        &HashSet::new(),
                    )
                    .map(|r| r.url)
                    .unwrap_or_else(|| uri.to_string());
                    *net.pending_upgrade.borrow_mut() = Some((rw.url.clone(), http));
                }
                return Some(rw.url);
            }
        }
        if let Some(url) = self.https_first_starting(net, uri, redirected) {
            return Some(url);
        }

        // A real navigation: reset the shield and prepare cosmetic filters.
        if let Ok(mut top) = net.io.top_url.lock() {
            // Embeds loaded with "Load" are for that page only (0.28.0).
            if without_fragment(&top) != without_fragment(uri) {
                if let Ok(mut e) = net.io.embeds.lock() {
                    e.session.clear();
                }
            }
            *top = uri.to_string();
        }
        net.io.blocked.store(0, Relaxed);
        if let Ok(mut log) = net.io.blocked_log.lock() {
            log.clear();
        }
        net.logged_blocked.set(0);
        net.visit_pending.set(true);
        net.login_form.set(false);
        net.videos.borrow_mut().clear();
        let host = urlclean::host_of(uri).unwrap_or_default();
        let allowed = !host.is_empty() && self.filters.allowlist.borrow().contains(&host);
        net.io.allowed.store(allowed, Relaxed);
        let (css, generichide, exceptions) = match self.net.engine() {
            Some(e) if self.net.enabled() && !allowed && blocker::is_filterable(uri) => {
                let c = e.cosmetic(uri);
                (c.css, c.generichide, c.exceptions)
            }
            _ => (String::new(), true, HashSet::new()),
        };
        *net.css.borrow_mut() = css;
        net.generichide.set(generichide);
        *net.exceptions.borrow_mut() = exceptions;
        None
    }

    /// Loading stopped (`failure` is `None` on success): if an HTTPS upgrade
    /// failed, show the interstitial.
    pub(super) fn navigation_completed(&self, id: TabId, net: &TabNet, failure: Option<LoadFailure>) {
        let blocked = net.blocked();
        if blocked > net.logged_blocked.replace(blocked) {
            info!("tab {id}: {blocked} requests blocked on this page");
        }
        let upgraded = net.upgraded_from.borrow().clone();
        if failure.is_none() {
            // The upgrade is done; later http:// links upgrade afresh.
            *net.upgraded_from.borrow_mut() = None;
        }
        let cert_refused = net.cert_refused.replace(false);
        self.https_first_completed(id, net, failure);
        if let Some(page) = urlclean::https_only_fallback(upgraded.as_deref(), failure) {
            *net.upgraded_from.borrow_mut() = None;
            self.defer(move |b| b.navigate_tab(id, &page));
        } else if cert_refused && failure.is_some() {
            self.show_cert_interstitial(id, net);
        }
    }

    /// Generic cosmetic filtering: the page reported its classes and ids.
    pub(super) fn page_tokens(&self, id: TabId, origin: &str, msg: ContentMessage) {
        let ContentMessage::PageTokens { classes, ids } = msg else { return };
        let Some((c, net)) = self.views.borrow().get(&id).map(|v| (v.view.clone(), v.net.clone())) else {
            return;
        };
        // Only for the page currently loaded in this tab.
        let current = urlclean::origin_of(&net.top_url());
        if current.as_deref() != Some(origin) || !self.net.enabled() || net.allowed() || net.generichide.get() {
            return;
        }
        let selectors = match self.net.engine() {
            Some(e) => e.generic_selectors(&classes, &ids, &net.exceptions.borrow()),
            None => return,
        };
        if !selectors.is_empty() {
            c.execute_script(&assets::style_injection_script(&blocker::hide_css(selectors.iter())));
        }
    }

    // ------------------------------------------------------------ embeds (0.28.0)

    /// "Always allow on this site" was clicked on embed placeholders (APP_EMBED_ALLOW): store
    /// the pairs in the settings (they are in force on the IO thread already).
    pub(super) fn embed_allows_pending(&self) {
        let pairs = self.net.take_embed_always();
        if pairs.is_empty() {
            return;
        }
        let missing = {
            let s = self.settings.borrow();
            pairs.iter().any(|(top, embed)| !s.embed_allow.get(top).is_some_and(|v| v.contains(embed)))
        };
        if !missing {
            return;
        }
        if let Err(e) = self.try_change_settings(|s| {
            for (top, embed) in pairs {
                let list = s.embed_allow.entry(top).or_default();
                if !list.contains(&embed) {
                    list.push(embed);
                }
            }
        }) {
            warning!("storing an embed allow: {e}");
        }
    }

    /// The settings page removed an embed allow (replies with the settings).
    pub(super) fn embed_allow_remove(&self, tab: Option<TabId>, req_id: Option<u32>, site: &str, embed: &str) {
        let result = self.try_change_settings(|s| {
            if let Some(list) = s.embed_allow.get_mut(site) {
                list.retain(|e| e != embed);
                if list.is_empty() {
                    s.embed_allow.remove(site);
                }
            }
        });
        match result {
            Ok(()) => {
                let s = self.settings.borrow().clone();
                self.reply(tab, Event::ok(req_id, serde_json::json!({ "settings": s })));
            }
            Err(e) => self.reply(tab, Event::err(req_id, &e)),
        }
    }

    // ------------------------------------------------------------ shield

    /// Requests were blocked (APP_SHIELD from the IO thread): refresh the
    /// shield soon.
    pub(super) fn shield_changed(&self) {
        self.net.shield_posted.store(false, Relaxed);
        if !self.shield_pending.replace(true) {
            if let Some(w) = self.app() {
                w.set_timer(SHIELD_TIMER, SHIELD_DEBOUNCE_MS);
            }
        }
    }

    pub(super) fn shield_timer(&self) {
        if let Some(w) = self.app() {
            w.kill_timer(SHIELD_TIMER);
        }
        self.shield_pending.set(false);
        self.send_nav_changed();
        let shield_open =
            self.popup.borrow().as_ref().is_some_and(|p| matches!(p.content, Some(PopupContent::Shield { .. })));
        if shield_open {
            self.show_shield();
        }
    }

    /// `(blocked, site allowed)` for the active tab.
    pub(super) fn shield_state(&self) -> (u32, bool) {
        let Some(id) = self.active_id() else { return (0, false) };
        self.views
            .try_borrow()
            .ok()
            .and_then(|v| v.get(&id).map(|v| (v.net.blocked(), v.net.allowed())))
            .unwrap_or((0, false))
    }

    pub(super) fn shield_content(&self) -> PopupContent {
        let host = self.active_tab().and_then(|t| urlclean::host_of(&t.url)).unwrap_or_default();
        let (blocked, allowed) = self.shield_state();
        let entries = self
            .active_id()
            .and_then(|id| self.views.borrow().get(&id).map(|v| v.net.blocked_entries()))
            .unwrap_or_default();
        let all = lb_core::blocklog::summarize(&entries);
        let recent = all.iter().take(SHIELD_RECENT).map(|(i, _)| i.clone()).collect();
        PopupContent::Shield { host, blocked, allowed, enabled: self.net.enabled(), recent, distinct: all.len() as u32 }
    }

    /// The shield panel, sized for its list of blocked addresses.
    pub(super) fn show_shield(&self) {
        let content = self.shield_content();
        let rows = match &content {
            PopupContent::Shield { recent, .. } => recent.len(),
            _ => 0,
        };
        let rect = self.shield_anchor.get().map(|a| lb_core::layout::shield_rect(a, rows));
        self.show_popup(content, rect);
    }

    /// Shield panel "Show all": krunk://adblock for the active tab.
    pub(super) fn open_blocked_page(&self) {
        self.hide_popup();
        let Some(source) = self.active_id() else { return };
        self.adblock_source.set(Some(source));
        // Open already (another tab's list, or the lists): it shows this tab's now.
        let open = self.ws.borrow().find_page(Page::Adblock);
        if let Some((_, tab)) = open {
            if let Some(v) = self.tab_view(tab) {
                v.reload();
            }
        }
        self.open_page(Page::Adblock);
    }

    /// krunk://adblock asks what was blocked on its source tab: grouped, with the filter that
    /// matched each address (looked up on a worker thread, see `Blocker::explain`).
    pub(super) fn get_blocked(&self, tab: Option<TabId>, req_id: Option<u32>) {
        let source = self.adblock_source.get().filter(|s| self.tab(*s).is_some());
        let (host, entries) = match source {
            Some(s) => (
                self.tab(s).and_then(|t| urlclean::host_of(&t.url)).unwrap_or_default(),
                self.views.borrow().get(&s).map(|v| v.net.blocked_entries()).unwrap_or_default(),
            ),
            None => (String::new(), Vec::new()),
        };
        let summary = lb_core::blocklog::summarize(&entries);
        let requests: Vec<(String, String, ResourceKind)> = summary
            .iter()
            .map(|(_, i)| (entries[*i].url.clone(), entries[*i].page.clone(), entries[*i].kind))
            .collect();
        let items: Vec<lb_core::blocklog::Item> = summary.into_iter().map(|(i, _)| i).collect();
        let lists = filterlists::current_texts(
            &self.dirs.filters(),
            &self.filter_sources().sources(),
            &self.filters.update.borrow(),
        );
        let enabled = self.net.enabled();
        let alive = source.is_some();
        self.spawn_job(
            "explain-blocked",
            move || {
                let lists: Vec<(&str, &str)> = lists.iter().map(|(i, t)| (i.as_str(), t.as_str())).collect();
                let reqs: Vec<(&str, &str, ResourceKind)> =
                    requests.iter().map(|(u, p, k)| (u.as_str(), p.as_str(), *k)).collect();
                Blocker::explain(&lists, &reqs)
            },
            move |b, explained| {
                let items: Vec<_> = items
                    .into_iter()
                    .zip(explained)
                    .map(|(mut i, e)| {
                        if let Some(e) = e {
                            i.list = (!e.list.is_empty()).then(|| b.list_name(&e.list));
                            i.rule = Some(e.rule);
                        }
                        i
                    })
                    .collect();
                b.reply(
                    tab,
                    Event::ok(
                        req_id,
                        serde_json::json!({ "host": host, "source": alive, "enabled": enabled, "items": items }),
                    ),
                );
            },
        );
    }

    /// Shield toggle: allow (or block again) ads on the active tab's site,
    /// then reload it.
    pub(super) fn shield_allow_site(&self, allow: bool) {
        let Some(host) = self.active_tab().and_then(|t| urlclean::host_of(&t.url)) else { return };
        if allow {
            match self.store.borrow().allowlist_add(&host, now_ms()) {
                Ok(h) => {
                    self.filters.allowlist.borrow_mut().insert(&h);
                }
                Err(e) => warning!("allowlist: {e}"),
            }
        } else {
            // Remove whichever entry covers this host (it may be a parent domain).
            let entry = self.filters.allowlist.borrow().matching(&host).map(str::to_string);
            if let Some(entry) = entry {
                let _ = self.store.borrow().allowlist_remove(&entry);
                self.filters.allowlist.borrow_mut().remove(&entry);
            }
        }
        self.set_scriptlet_engine(None);
        self.hide_popup();
        self.run_command(lb_core::keys::Command::Reload);
    }

    /// Settings-page allowlist and filter commands.
    pub(super) fn dispatch_blocking(&self, tab: Option<TabId>, req_id: Option<u32>, request: Request) {
        match request {
            Request::GetAllowlist => self.reply_db(tab, req_id, self.store.borrow().allowlist()),
            Request::AllowlistAdd { host } => {
                let r = self.store.borrow().allowlist_add(&host, now_ms());
                if let Ok(h) = &r {
                    self.filters.allowlist.borrow_mut().insert(h);
                }
                self.set_scriptlet_engine(None);
                self.reply_db(tab, req_id, r);
            }
            Request::AllowlistRemove { host } => {
                let r = self.store.borrow().allowlist_remove(&host);
                self.filters.allowlist.borrow_mut().remove(&host);
                self.set_scriptlet_engine(None);
                self.reply_db(tab, req_id, r);
            }
            Request::UpdateFilterLists => self.update_filter_lists(Some((tab, req_id))),
            Request::GetFilterStatus => self.reply(tab, Event::ok(req_id, self.filter_status())),
            Request::HttpsOnlyProceed { url } => self.https_only_proceed(tab, &url),
            _ => {}
        }
    }

    /// "Continue to HTTP site" on the interstitial: allow this host over
    /// HTTP for the rest of the session and load the page once.
    fn https_only_proceed(&self, tab: Option<TabId>, url: &str) {
        let Some(tab) = tab else { return };
        let valid = url.starts_with("http://") && urlclean::host_of(url).is_some();
        let on_interstitial = self.tab(tab).is_some_and(|t| Page::from_url(&t.url) == Some(Page::HttpsOnly));
        if !valid || !on_interstitial {
            return;
        }
        if let Some(host) = urlclean::host_of(url) {
            self.filters.http_exceptions.borrow_mut().insert(host);
        }
        self.navigate_tab(tab, url);
    }

    /// Navigates a specific tab as the host. No borrow is held while the
    /// engine runs: it may call back into the browser synchronously.
    /// Before the host navigates or reloads a tab: a page that waits for six or more answers
    /// may hold all of a host's connections, and the tab's own next request to that host
    /// would queue behind them for ever (measured on Windows, docs/NETWORK.md). Stopping the
    /// page's loads frees them.
    pub(super) fn free_stuck_connections(&self, id: TabId) {
        let stuck = self.views.borrow().get(&id).and_then(|v| {
            let p = v.net.pending(lb_core::storage::now_ms());
            (p.waiting >= lb_core::inflight::STUCK_WAITING).then(|| (v.view.clone(), p.waiting))
        });
        if let Some((view, waiting)) = stuck {
            info!("tab {id}: {waiting} requests without an answer are stopped before the tab goes on");
            view.stop();
        }
    }

    pub(super) fn navigate_tab(&self, id: TabId, url: &str) {
        self.free_stuck_connections(id);
        let view = self.views.borrow().get(&id).map(|v| {
            v.host_navigation.set(true);
            v.view.clone()
        });
        if let Some(view) = view {
            crate::perf::load_url(id);
            view.navigate(url);
        }
    }
}

// ------------------------------------------------------------ HTTPS-First (0.35.0)

impl Browser {
    /// A top-level navigation (`redirected`: a server's redirect) after the other rewrites:
    /// `Some(url)` to cancel it and go to `url` instead (the `https://` upgrade, or the
    /// `http://` fallback after a redirect back to http).
    fn https_first_starting(&self, net: &TabNet, uri: &str, redirected: bool) -> Option<String> {
        if redirected {
            return self.https_first_step(net, HfInput::Redirect { to: uri }, "redirect to http");
        }
        if net.rewrites.get() >= MAX_REWRITES {
            net.https_first.borrow_mut().reset();
            return None;
        }
        let schemeless =
            net.typed_schemeless.borrow_mut().take().is_some_and(|typed| urlclean::same_origin(&typed, uri));
        let (enabled, https_only) = {
            let s = self.settings.borrow();
            (s.https_first, s.https_only)
        };
        let (was_unstarted, host_before) = {
            let m = net.https_first.borrow();
            (matches!(m.state(), HfState::Upgrading { started: false, .. }), m.host())
        };
        let exceptions = self.filters.https_first.borrow().clone();
        let start = HfInput::Start {
            url: uri,
            schemeless_typed: schemeless,
            https_first_enabled: enabled,
            https_only,
            exceptions: &exceptions,
        };
        let target = self.https_first_step(net, start, "exception");
        let (upgrading, host) = {
            let m = net.https_first.borrow();
            (m.is_upgrading(), m.host())
        };
        if upgrading {
            net.io.https_response.store(false, Relaxed);
            // A new upgrade (not ours arriving after the rewrite): its timer starts.
            if !(was_unstarted && host_before == host) {
                info!("https-first: upgrade host={}", host.unwrap_or_default());
                self.https_first_arm(net);
            }
        }
        if target.is_some() {
            net.rewrites.set(net.rewrites.get() + 1);
            net.rewriting.set(true);
        }
        target
    }

    /// The tab's load ended (`failure` `None`: it loaded): a failed upgrade falls back, a loaded
    /// fallback makes an exception.
    fn https_first_completed(&self, id: TabId, net: &TabNet, failure: Option<LoadFailure>) {
        let target = match failure {
            Some(f) => {
                self.https_first_response(net);
                let reason = format!("{f:?}").to_ascii_lowercase();
                self.https_first_step(net, HfInput::Failed(f), &reason)
            }
            None => {
                let url = net.committed.borrow().clone();
                self.https_first_step(net, HfInput::Committed { url: &url }, "")
            }
        };
        if let Some(http) = target {
            self.defer(move |b| b.navigate_tab(id, &http));
        }
    }

    /// The engine refused the certificate of tab `id`'s navigation: true when that was an
    /// HTTPS-First upgrade, which then falls back to http instead of showing the certificate
    /// interstitial (HTTPS-only and typed `https://` addresses keep it).
    pub(super) fn https_first_cert_error(&self, id: TabId, net: &TabNet) -> bool {
        if !net.https_first.borrow().is_upgrading() {
            return false;
        }
        self.https_first_response(net);
        match self.https_first_step(net, HfInput::CertError, "certificate") {
            Some(http) => {
                self.defer(move |b| b.navigate_tab(id, &http));
                true
            }
            None => false,
        }
    }

    /// What the user typed into the address bar becomes `url` in the active tab: remembered
    /// when it had no scheme and became `https://` (it always gets the fallback).
    pub(super) fn https_first_note_typed(&self, input: &str, url: &str) {
        let Some(id) = self.active_id() else { return };
        let typed =
            (url.starts_with("https://") && urlclean::schemeless_http(input).is_some()).then(|| url.to_string());
        if let Some(v) = self.views.borrow().get(&id) {
            *v.net.typed_schemeless.borrow_mut() = typed;
        }
    }

    /// Clearing cookies or site data: every exception goes.
    pub(super) fn https_first_clear(&self) {
        self.filters.https_first.borrow_mut().clear();
        if let Err(e) = self.store.borrow().clear_https_first_exceptions() {
            warning!("clearing https-first exceptions: {e}");
        }
    }

    /// Feeds the tab's state machine; logs the decision (the host only, never a path) and
    /// keeps an exception. Returns where the tab must go now (an upgrade or a fallback).
    fn https_first_step(&self, net: &TabNet, input: HfInput<'_>, reason: &str) -> Option<String> {
        let (out, host, settled) = {
            let mut m = net.https_first.borrow_mut();
            let falling_back = matches!(m.state(), HfState::FallingBack { .. });
            let before = m.host();
            let (from, kind) = (m.state().name(), input.kind());
            // The scheme and host of an address the input names (never a path), for the log.
            let to = match &input {
                HfInput::Start { url, .. } | HfInput::Redirect { to: url } | HfInput::Committed { url } => {
                    url::Url::parse(url)
                        .ok()
                        .map(|u| format!(" {}://{}", u.scheme(), u.host_str().unwrap_or("")))
                        .unwrap_or_default()
                }
                HfInput::Failed(f) => format!(" {f:?}"),
                _ => String::new(),
            };
            let out = m.step(input);
            // 0.35.0: every transition of an upgrade, for VM diagnostics (host only).
            if from != "idle" && (from != m.state().name() || kind != "start") {
                info!("https-first: {kind}{to} in {from} -> {}", m.state().name());
            }
            let settled = falling_back && *m.state() == HfState::Settled;
            (out, m.host().or(before), settled)
        };
        match out {
            HfOutput::Rewrite(https) => Some(https),
            HfOutput::FallBack(http) => {
                info!("https-first: fallback({reason}) host={}", urlclean::host_of(&http).unwrap_or_default());
                Some(http)
            }
            HfOutput::RecordException(h) => {
                self.https_first_record(net, &h);
                None
            }
            HfOutput::Nothing => {
                if settled {
                    info!("https-first: settled host={}", host.unwrap_or_default());
                }
                None
            }
        }
    }

    fn https_first_record(&self, net: &TabNet, host: &str) {
        self.filters.https_first.borrow_mut().insert(host.to_string());
        // Private tabs leave no trace in the store.
        let kind = if net.io.private.load(Relaxed) {
            "this session, private"
        } else {
            match self.store.borrow().record_https_first_fallback(host, &self.filters.https_first_session) {
                Ok(true) => "permanent",
                Ok(false) => "this session",
                Err(e) => {
                    warning!("https-first exceptions: {e}");
                    "this session"
                }
            }
        };
        info!("https-first: exception host={host} ({kind})");
    }

    /// A response over HTTPS arrived on the IO thread since the upgrade started.
    fn https_first_response(&self, net: &TabNet) {
        if net.io.https_response.load(Relaxed) {
            net.https_first.borrow_mut().step(HfInput::ResponseStarted);
        }
    }

    /// Starts the upgrade's timer: no answer within 2.2 s falls back.
    fn https_first_arm(&self, net: &TabNet) {
        let id = net.tab_id();
        if id == 0 {
            return;
        }
        let n = net.https_first_timer.get().wrapping_add(1);
        net.https_first_timer.set(n);
        let weak = self.me.clone();
        engine::post_ui_delayed(https_first::FALLBACK_DELAY_MS, move || {
            if let Some(b) = weak.upgrade() {
                b.https_first_timer_fired(id, n);
            }
        });
    }

    fn https_first_timer_fired(&self, id: TabId, n: u32) {
        let Some((net, loading)) = self.views.borrow().get(&id).map(|v| (v.net.clone(), v.loading)) else { return };
        if net.https_first_timer.get() != n || !net.https_first.borrow().is_upgrading() {
            return;
        }
        // Stopped (by the user, say): nothing to fall back from.
        if !loading {
            net.https_first.borrow_mut().reset();
            return;
        }
        self.https_first_response(&net);
        if let Some(http) = self.https_first_step(&net, HfInput::Timer, "timeout") {
            self.navigate_tab(id, &http);
        }
    }
}

/// Deferred work (run after the current engine callback returns).
pub(super) type Deferred = Box<dyn FnOnce(&Browser)>;

impl Browser {
    pub(super) fn defer(&self, f: impl FnOnce(&Browser) + 'static) {
        self.deferred.borrow_mut().push(Box::new(f));
        if let Some(w) = self.app() {
            w.notifier().notify(APP_DEFERRED);
        }
    }

    pub(super) fn run_deferred(&self) {
        let tasks: Vec<Deferred> = self.deferred.borrow_mut().drain(..).collect();
        for t in tasks {
            let _stall = crate::perf::Stall::new("deferred");
            t(self);
        }
    }
}
