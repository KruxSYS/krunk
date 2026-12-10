//! Bounce-tracker cleanup (Krunk 0.6.0 tracking protection; classified like Firefox and
//! Chromium since 0.36.0, see docs/TRACKING_PROTECTION.md).
//!
//! - Hops: the IO thread records top-level redirects (`NetShared::take_hops`, server bounces);
//!   the tab's navigation hook reports pages that went on by themselves without a gesture
//!   within 10 s of their commit (client bounces, [`Browser::bounce_leaving`]).
//! - Stateful: the hop's answer stored a cookie (the CEF cookie filter,
//!   `NetShared::cookie_saved_since`), or the bounce page wrote a cookie or storage
//!   (`inject/bounce.js` says `stored`).
//! - Activation: a key in the page, a link or popup opened with a gesture, the first trusted
//!   pointer press (`bounce.js` says `activated`); per site, kept 45 days.
//! - A timer moves the hops into the bookkeeping (`core::protection::Bounces`, persisted in the
//!   key-value store) and purges, hourly at every level after a 1-hour grace, the stateful hops
//!   without an activation (`bounce: tracker site=… kind=… state=…` in krunk.log). Bot checks,
//!   sign-in providers and sites on the shield's allowlist are never purged.
//!
//! `--bounce-test-seconds=N` scales the grace, the purge interval and the timer to N seconds.
//! Private tabs record nothing.

use super::Browser;
use crate::ffi::cef::{delete_cookies, NavigationStart, Profile, View};
use crate::log::{info, warning};
use lb_core::cookies::site_of;
use lb_core::protection::{self, BounceKind, Bounces, Leaving, StateKind, BOUNCE_GRACE_MS, CLIENT_BOUNCE_MS};
use lb_core::storage::now_ms;
use lb_core::tabs::TabId;
use lb_core::urlclean;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

pub(super) const BOUNCE_TIMER: usize = 17;
/// Called with the number of sites cleared once the cookies are gone.
pub(super) type CleanDone = Box<dyn FnOnce(&Browser, usize)>;
/// How often the hops are collected and the cleanup checked.
const BOUNCE_TICK_MS: u32 = 10 * 60 * 1000;
const KV_KEY: &str = "bounces";
/// An activation of a site already stored this recently is not written again.
const ACTIVATION_WRITE_MS: i64 = 3600 * 1000;
/// A cookie stored by a top-level answer this long before the commit still belongs to the page
/// (the document's own `Set-Cookie` arrives before it commits).
const COOKIE_BEFORE_COMMIT_MS: i64 = 60_000;

/// What the bounce detection knows about the document a tab shows (UI thread).
#[derive(Debug, Default)]
struct PageState {
    url: String,
    committed_ms: i64,
    /// A key, click or gesture navigation since the commit.
    activated: bool,
    /// What the page stored (`bounce.js`).
    stored: Option<StateKind>,
    /// The last client bounce away from this tab's page: (from URL, to URL, when). The page's
    /// last `stored` (sent as it is left) can arrive after the navigation started.
    bounced: Option<(String, String, i64)>,
    /// 0.36.2: a navigation to a new document started (`on_before_browse`; same-document
    /// changes never pass there): the next commit starts afresh even on the same site.
    new_document: bool,
}

/// How long after a client bounce a late `stored` from the page it left still counts.
const LATE_STORED_MS: i64 = 5_000;

thread_local! {
    static PAGES: RefCell<HashMap<TabId, PageState>> = RefCell::new(HashMap::new());
    /// Site → when its activation was last written to the store.
    static ACTIVATION_WRITTEN: RefCell<HashMap<String, i64>> = RefCell::new(HashMap::new());
}

/// Parses `--bounce-test-seconds=N` (N > 0).
pub fn test_seconds_from_args(args: &[String]) -> Option<u64> {
    args.iter().find_map(|a| a.strip_prefix("--bounce-test-seconds=").and_then(|v| v.parse().ok())).filter(|n| *n > 0)
}

impl Browser {
    fn bounce_test_ms(&self) -> Option<i64> {
        self.power.bounce_test_seconds.map(|n| (n.min(24 * 3600) * 1000) as i64)
    }

    pub(super) fn start_bounce_timer(&self) {
        if let Some(w) = self.app() {
            let tick = self.bounce_test_ms().map_or(BOUNCE_TICK_MS, |ms| ms.max(1_000) as u32);
            w.set_timer(BOUNCE_TIMER, tick);
        }
        if let Some(n) = self.power.bounce_test_seconds {
            info!("bounce trackers: test mode, grace and purge interval {n} s");
        }
    }

    fn bounces(&self) -> Bounces {
        self.store.borrow().kv_get(KV_KEY).ok().flatten().map(|j| Bounces::from_json(&j)).unwrap_or_default()
    }

    fn save_bounces(&self, b: &Bounces) {
        if let Err(e) = self.store.borrow().kv_set(KV_KEY, &b.to_json()) {
            warning!("bounce trackers: could not save the state: {e}");
        }
    }

    fn bounce_tab_private(&self, id: TabId) -> bool {
        self.tab(id).is_none_or(|t| t.private)
    }

    /// A new tab's view: its user activations (keys, gesture navigations) count for its page.
    pub(super) fn bounce_attach_tab(&self, id: TabId, view: &View) {
        let weak = self.me.clone();
        view.on_user_activation(move || {
            if let Some(b) = weak.upgrade() {
                b.bounce_activation(id);
            }
        });
    }

    /// The tab committed `url` (its address changed).
    pub(super) fn bounce_committed(&self, id: TabId, url: &str) {
        let now = now_ms();
        PAGES.with(|p| {
            let mut p = p.borrow_mut();
            let page = p.entry(id).or_default();
            // A same-site address change (including the same document's history.pushState) keeps
            // what the page did; another site starts afresh.
            let same_site = protection::host_site(&page.url).is_some_and(|s| Some(s) == protection::host_site(url));
            // 0.36.2: a new document starts afresh even on the same site. Before, a click on one
            // page of a site carried over to the site's next page, whose bounce then went unseen.
            if !same_site || std::mem::take(&mut page.new_document) {
                page.activated = false;
                page.stored = None;
            }
            page.url = url.to_string();
            page.committed_ms = now;
        });
    }

    /// The user interacted with tab `id`'s page.
    fn bounce_activation(&self, id: TabId) {
        let url = PAGES.with(|p| {
            let mut p = p.borrow_mut();
            let page = p.get_mut(&id)?;
            page.activated = true;
            Some(page.url.clone())
        });
        let Some(site) = url.as_deref().and_then(protection::host_site) else { return };
        if self.bounce_tab_private(id) {
            return;
        }
        let now = now_ms();
        let fresh = ACTIVATION_WRITTEN.with(|w| w.borrow().get(&site).is_some_and(|t| now - *t < ACTIVATION_WRITE_MS));
        if fresh {
            return;
        }
        let mut b = self.bounces();
        b.activate(&site, now);
        self.save_bounces(&b);
        ACTIVATION_WRITTEN.with(|w| {
            let mut w = w.borrow_mut();
            if w.len() > 1_000 {
                w.clear();
            }
            w.insert(site, now);
        });
    }

    /// Is `origin` the origin of what tab `id` shows (a message from an older document is
    /// ignored)?
    fn bounce_page_is(&self, id: TabId, origin: &str) -> bool {
        PAGES.with(|p| p.borrow().get(&id).and_then(|page| urlclean::origin_of(&page.url)).as_deref() == Some(origin))
    }

    /// `bounce.js`: the first trusted pointer press in the page.
    pub(super) fn bounce_page_activated(&self, id: TabId, origin: &str) {
        if self.bounce_page_is(id, origin) {
            self.bounce_activation(id);
        }
    }

    /// `bounce.js`: the page wrote a cookie or storage.
    pub(super) fn bounce_page_stored(&self, id: TabId, origin: &str, what: StateKind) {
        let now = now_ms();
        // The page that just bounced on, telling as it is left: its hop becomes stateful.
        let late = PAGES.with(|p| {
            let p = p.borrow();
            let (from, to, at) = p.get(&id)?.bounced.clone()?;
            (now - at <= LATE_STORED_MS && urlclean::origin_of(&from).as_deref() == Some(origin))
                .then_some((from, to, at))
        });
        if let Some((from, to, at)) = late {
            let mut b = self.bounces();
            let unmarked = protection::host_site(&from).is_some_and(|s| !b.stateful.contains_key(&s));
            if unmarked {
                if let Some(site) = b.record_bounce(&from, &to, BounceKind::Client, Some(what), at) {
                    info!("bounce: client hop site={site} state={} (reported as the page was left)", what.as_str());
                    self.save_bounces(&b);
                }
            }
            return;
        }
        if !self.bounce_page_is(id, origin) {
            return;
        }
        PAGES.with(|p| {
            if let Some(page) = p.borrow_mut().get_mut(&id) {
                // A cookie is the stronger evidence (the classic tracker id).
                if page.stored != Some(StateKind::Cookie) {
                    page.stored = Some(what);
                }
            }
        });
    }

    /// A top-level navigation of tab `id` is starting, away from `current` (what it shows):
    /// a client bounce when the page goes on by itself soon after its commit.
    pub(super) fn bounce_leaving(&self, id: TabId, current: &str, nav: &NavigationStart, host: bool) {
        let now = now_ms();
        let Some((committed_ms, activated, stored)) = PAGES.with(|p| {
            p.borrow_mut().get_mut(&id).map(|page| {
                page.new_document = true;
                (page.committed_ms, page.activated, page.stored)
            })
        }) else {
            return;
        };
        let leaving = Leaving {
            committed_ms,
            now_ms: now,
            gesture: nav.user_gesture,
            activated_since_commit: activated,
            redirected: nav.redirected,
            host: host || nav.browser_initiated,
        };
        if !leaving.is_client_bounce(CLIENT_BOUNCE_MS) || self.bounce_tab_private(id) {
            return;
        }
        let Some(site) = protection::host_site(current) else { return };
        PAGES.with(|p| {
            if let Some(page) = p.borrow_mut().get_mut(&id) {
                page.bounced = Some((current.to_string(), nav.url.clone(), now));
            }
        });
        self.bounce_hop_visit(id, current, committed_ms);
        let state = stored.or_else(|| {
            self.net.cookie_saved_since(&site, committed_ms - COOKIE_BEFORE_COMMIT_MS).then_some(StateKind::Cookie)
        });
        let mut b = self.bounces();
        if let Some(site) = b.record_bounce(current, &nav.url, BounceKind::Client, state, now) {
            info!(
                "bounce: client hop site={site} after {} ms state={}",
                now - committed_ms,
                state.map_or("none", StateKind::as_str)
            );
            self.save_bounces(&b);
        }
    }

    /// 0.36.2 (C1): tab `id`'s page `hop` (committed at `committed_ms`) went on by itself: its
    /// visit becomes a redirect visit (weight 20, its frecency recomputed), and a typed or bookmark
    /// intent goes on to the page it leads to (the destination keeps its own type otherwise).
    fn bounce_hop_visit(&self, id: TabId, hop: &str, committed_ms: i64) {
        let Some(prev) = self.bounce_mark_redirect_visit(hop, committed_ms - 1_000) else { return };
        if let Some(carry) = lb_core::frecency::carried_through_redirect(prev) {
            if let Some(v) = self.views.borrow().get(&id) {
                v.visit_type.set(carry);
            }
        }
    }

    /// Marks this device's visit of `url` made since `since_ms` as a redirect visit; the type it
    /// had, if there was one.
    fn bounce_mark_redirect_visit(&self, url: &str, since_ms: i64) -> Option<lb_core::frecency::VisitType> {
        let clean = lb_core::history::visit_url(url, false)?;
        let store = self.store.try_borrow().ok()?;
        match store.mark_hop_visit_redirect(&clean, since_ms) {
            Ok(prev) => {
                if prev.is_some() {
                    info!("history: a bounce hop's visit counts as a redirect visit");
                }
                prev
            }
            Err(e) => {
                warning!("history: {e}");
                None
            }
        }
    }

    /// Moves the IO thread's hops into the store; returns the bookkeeping.
    fn collect_hops(&self) -> Bounces {
        let hops = self.net.take_hops();
        let mut b = self.bounces();
        let now = now_ms();
        // The hops were taken since the last tick: their cookies were stored since then too.
        let tick = self.bounce_test_ms().unwrap_or(i64::from(BOUNCE_TICK_MS));
        let since = now - tick - COOKIE_BEFORE_COMMIT_MS;
        let mut added = 0;
        let mut stateful = 0;
        for (from, to) in &hops {
            // C1: a server redirect's address has no visit of its own (it never loads); only a
            // recent one, if there is, becomes a redirect visit. Nothing is invented.
            self.bounce_mark_redirect_visit(from, since);
            let state = protection::host_site(from)
                .filter(|s| self.net.cookie_saved_since(s, since))
                .map(|_| StateKind::Cookie);
            if b.record_bounce(from, to, BounceKind::Server, state, now).is_some() {
                added += 1;
                stateful += usize::from(state.is_some());
            }
        }
        if added > 0 {
            info!(
                "bounce trackers: {added} redirect hop(s) noted, {stateful} stored a cookie ({} sites watched)",
                b.hops.len()
            );
            self.save_bounces(&b);
        }
        b
    }

    /// BOUNCE_TIMER: collect the hops, and clean when the interval has passed (hourly at every
    /// level since 0.36.0).
    pub(super) fn bounce_tick(&self) {
        // Pages of closed tabs are forgotten.
        let live: HashSet<TabId> = self.views.borrow().keys().copied().collect();
        PAGES.with(|p| p.borrow_mut().retain(|id, _| live.contains(id)));
        let b = self.collect_hops();
        let p = self.settings.borrow().protection.clone();
        let interval = self.bounce_test_ms().unwrap_or_else(|| p.bounce_interval_ms());
        if p.effective().bounce_cleanup && b.cleanup_due(now_ms(), interval) {
            self.clean_bounces(None);
        }
    }

    /// What the settings page shows.
    pub(super) fn bounce_status(&self) -> serde_json::Value {
        let b = self.collect_hops();
        serde_json::json!({
            "watched": b.hops.len(),
            "stateful": b.stateful.len(),
            "cleanedTotal": b.cleaned_total,
            "lastCleanupMs": b.last_cleanup_ms,
        })
    }

    /// Sites never purged: bot checks and sign-in providers (0.28.0; their cookies wiped means
    /// the check or the sign-in starts over) and sites on the shield's allowlist.
    fn bounce_exempt_sites(&self) -> impl Fn(&str) -> bool {
        let allowed: HashSet<String> =
            self.filters.allowlist.borrow().hosts().iter().map(|h| site_of(h.trim_start_matches("*."))).collect();
        move |site: &str| lb_core::challenge::bounce_exempt(site) || allowed.contains(site)
    }

    /// Clears the cookies and storage of every bounce tracker due; `done` gets the number of
    /// sites.
    pub(super) fn clean_bounces(&self, done: Option<CleanDone>) {
        let mut b = self.collect_hops();
        let now = now_ms();
        if !b.activation_seeded {
            // Updated from a version without activations: what the user visited in the last 45
            // days counts as activated, so nothing in use is purged by the new rule.
            let since = now - protection::ACTIVATION_TTL_MS;
            let visited = protection::sites_of(&self.store.borrow().visited_origins(Some(since)).unwrap_or_default());
            b.seed_activation(&visited, now);
            info!("bounce trackers: {} site(s) from the history count as activated", visited.len());
        }
        let grace = self.bounce_test_ms().unwrap_or(BOUNCE_GRACE_MS);
        let trackers = b.trackers(now, grace, self.bounce_exempt_sites());
        if trackers.is_empty() {
            b.last_cleanup_ms = now;
            self.save_bounces(&b);
            if let Some(done) = done {
                done(self, 0);
            }
            return;
        }
        for t in &trackers {
            info!("{}", t.log_line());
        }
        let due: Vec<String> = trackers.into_iter().map(|t| t.site).collect();
        info!("bounce trackers: clearing {} site(s)", due.len());
        // 0.36.0: only origins with their host (an IP site's "www." origin made the engine
        // delete every cookie of the profile).
        let origins: Vec<String> = due.iter().flat_map(|s| protection::purge_origins(s)).collect();
        let sites: HashSet<String> = due.iter().cloned().collect();
        let weak = self.me.clone();
        let done = Rc::new(RefCell::new(done));
        let count = due.len();
        b.cleared(&due, now);
        self.save_bounces(&b);
        // 0.36.2: the cookies first, counted as they go; then the sites' other storage. (Before,
        // the storage clearing ran first and also took the cookies, so the count said 0.)
        delete_cookies(
            Profile::Default,
            move |c| sites.contains(&c.site()),
            move |gone| {
                let Some(b) = weak.upgrade() else { return };
                if let Some(shell) = b.shell() {
                    for origin in &origins {
                        shell.devtools_call(
                            "Storage.clearDataForOrigin",
                            &serde_json::json!({ "origin": origin, "storageTypes": "all" }),
                            |_| {},
                        );
                    }
                }
                info!("{}", protection::purge_log_line(count, gone.len(), origins.len()));
                if let Some(done) = done.borrow_mut().take() {
                    done(&b, count);
                }
            },
        );
    }
}
