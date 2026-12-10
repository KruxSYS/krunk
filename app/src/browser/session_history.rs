//! Session history on the host (0.36.0, S1/S2): each tab's back/forward list is read from the
//! engine ([`history::GET_COMMAND`]) and stored with the session, and given back to a tab that
//! loads again ([`history::RESTORE_COMMAND`]): after a restart, an unload, Ctrl+Shift+T or
//! "Reopen closed window". The closed tabs and windows are stored too. After two unclean exits
//! in a row, `krunk://restore` lets the user pick what to restore.
//!
//! Snapshots: one call in flight per tab; taken 2 s after the last load end or address change
//! (same-document navigations included), when the tab goes to the background, and before
//! "Unload tab" (which waits for it at most 500 ms). They are cached in memory and written by
//! the 2 s debounced session save, in its transaction. Private tabs are never read. An engine
//! without Krunk's commands: no snapshots, and tabs come back with their address and title (as
//! before 0.36.0).

use super::*;
use lb_core::tabs::history::{self, NavHistory, SessionSave, StartRestore};
use std::collections::HashSet;

/// Wait after a load end or an address change before the snapshot.
const SNAPSHOT_DELAY_MS: i64 = 2000;
/// "Unload tab" waits this long for its snapshot.
const UNLOAD_WAIT_MS: i64 = 500;
/// Tries to give a new tab its list while its browser is still being made.
const RESTORE_TRIES: u32 = 20;

type Waiter = Box<dyn FnOnce(&Browser)>;

#[derive(Default)]
pub(super) struct HistHost {
    /// Lists read since the last save (`None`: delete the stored one), by tab key.
    pending: RefCell<HashMap<String, Option<NavHistory>>>,
    /// Tabs with a call in flight, and what waits for it.
    inflight: RefCell<HashMap<TabId, Vec<Waiter>>>,
    /// Debounce generation per tab.
    generation: RefCell<HashMap<TabId, u32>>,
    /// The engine lacks Krunk's commands (logged once).
    unsupported: Cell<bool>,
    /// The session `krunk://restore` offers (two unclean exits in a row), until the user chose.
    offer: RefCell<Option<SessionV2>>,
}

impl Browser {
    // ---------------------------------------------------------------- snapshots

    /// A snapshot of tab `id` in [`SNAPSHOT_DELAY_MS`] unless something newer comes.
    pub(super) fn history_snapshot_soon(&self, id: TabId) {
        let private = self.tab(id).is_none_or(|t| t.private);
        if !history::may_snapshot(private, !self.history.unsupported.get()) {
            return;
        }
        let g = {
            let mut gens = self.history.generation.borrow_mut();
            let g = gens.entry(id).or_insert(0);
            *g = g.wrapping_add(1);
            *g
        };
        let weak = self.me.clone();
        crate::ffi::cef::post_ui_delayed(SNAPSHOT_DELAY_MS, move || {
            let Some(b) = weak.upgrade() else { return };
            if b.history.generation.borrow().get(&id) == Some(&g) {
                b.history_snapshot(id, None);
            }
        });
    }

    /// Reads tab `id`'s list now; `then` runs when it is stored (or the read failed).
    pub(super) fn history_snapshot(&self, id: TabId, then: Option<Waiter>) {
        let private = self.tab(id).is_none_or(|t| t.private);
        let skip = !history::may_snapshot(private, !self.history.unsupported.get());
        let view = if skip { None } else { self.tab_view(id) };
        let Some(view) = view else {
            if let Some(f) = then {
                f(self);
            }
            return;
        };
        {
            let mut inflight = self.history.inflight.borrow_mut();
            if let Some(waiters) = inflight.get_mut(&id) {
                // One call per tab: this one waits for the call under way.
                waiters.extend(then);
                return;
            }
            inflight.insert(id, then.into_iter().collect());
        }
        let weak = self.me.clone();
        view.devtools_call(history::GET_COMMAND, &serde_json::json!({}), move |r| {
            let Some(b) = weak.upgrade() else { return };
            let waiters = b.history.inflight.borrow_mut().remove(&id).unwrap_or_default();
            match r {
                Ok(v) => b.history_store(id, NavHistory::from_engine(&v)),
                Err(e) if history::command_unsupported(&e) => b.history_unsupported(),
                Err(e) => warning!("tab {id}: its back/forward list could not be read ({e})"),
            }
            for f in waiters {
                f(&b);
            }
        });
    }

    fn history_unsupported(&self) {
        if !self.history.unsupported.replace(true) {
            warning!(
                "session history: this engine cannot read a tab's back/forward list; tabs keep their address only"
            );
        }
    }

    /// Caches a read list for the next save (a tab that only has its one page deletes it).
    fn history_store(&self, id: TabId, h: Option<NavHistory>) {
        let Some(hid) = self.tab(id).filter(|t| !t.private).map(|t| t.hid.clone()) else { return };
        let keep = h.filter(NavHistory::worth_storing);
        self.history.pending.borrow_mut().insert(hid, keep);
        self.schedule_session_save();
    }

    /// The tab went to the background: its list now (scroll position, form contents).
    pub(super) fn history_tab_left(&self, id: TabId) {
        if self.tab_view(id).is_some() {
            self.history_snapshot(id, None);
        }
    }

    /// The stored list of a tab key: the one read since the last save, else the database's.
    fn history_of(&self, hid: &str) -> Option<NavHistory> {
        if let Some(h) = self.history.pending.borrow().get(hid) {
            return h.clone();
        }
        self.store.try_borrow().ok()?.tab_history(hid).ok().flatten()
    }

    // ---------------------------------------------------------------- restore

    /// Before tab `id`'s view starts: the list it gets back, if the engine can take it. The
    /// view then starts at about:blank and [`Browser::history_restore`] follows.
    pub(super) fn history_for_new_view(&self, id: TabId, url: &str) -> Option<NavHistory> {
        let (hid, private) = self.tab(id).map(|t| (t.hid.clone(), t.private))?;
        // A private tab's list is never read, not even from the cache.
        let stored = if private { None } else { self.history_of(&hid) };
        let engine_ok = !self.history.unsupported.get() && !self.headers_overridden();
        history::restore_plan(stored, url, private, engine_ok)
    }

    /// Gives tab `id` (started at about:blank) its list; on any failure it loads `url`.
    pub(super) fn history_restore(&self, id: TabId, h: NavHistory, url: String, tries: u32) {
        let weak = self.me.clone();
        crate::ffi::cef::post_ui_delayed(if tries == 0 { 50 } else { 150 }, move || {
            let Some(b) = weak.upgrade() else { return };
            let Some(view) = b.tab_view(id) else {
                if tries < RESTORE_TRIES && b.tab(id).is_some() {
                    b.history_restore(id, h, url, tries + 1);
                }
                return;
            };
            let params = h.restore_params();
            let weak = b.me.clone();
            let again = view.clone();
            let n = h.entries.len();
            view.devtools_call(history::RESTORE_COMMAND, &params, move |r| {
                let Err(e) = r else {
                    info!("tab {id}: back/forward list restored ({n} entries)");
                    return;
                };
                let Some(b) = weak.upgrade() else { return };
                // The blank start is not committed yet, or the browser is still being made.
                let early = e == "the page is not open" || e.contains("history of its own");
                if early && tries < RESTORE_TRIES {
                    b.history_restore(id, h, url, tries + 1);
                    return;
                }
                if history::command_unsupported(&e) {
                    b.history_unsupported();
                } else {
                    warning!("tab {id}: its back/forward list could not be restored ({e}); the page only");
                }
                again.navigate(&url);
            });
        });
    }

    // ---------------------------------------------------------------- saving

    /// The session save's history part: the cached lists, the closed lists, and every key in
    /// use (a session waiting on `krunk://restore` keeps its tabs' lists).
    pub(super) fn history_save(&self, session_json: Option<&str>) {
        let (closed_tabs, closed_windows, mut live) = {
            let Ok(ws) = self.ws.try_borrow() else { return };
            let (t, w) = ws.closed_lists();
            (t, w, ws.referenced_hids())
        };
        if let Some(offer) = self.history.offer.borrow().as_ref() {
            for w in offer.windows() {
                live.extend(w.tabs.into_iter().filter_map(|t| t.hid));
            }
        }
        let changed: Vec<(String, Option<NavHistory>)> = self.history.pending.borrow_mut().drain().collect();
        let save = SessionSave { session_json, changed, closed_tabs, closed_windows, live_hids: live };
        let Ok(mut store) = self.store.try_borrow_mut() else {
            // Put the lists back for the next save.
            self.history.pending.borrow_mut().extend(save.changed);
            return;
        };
        if let Err(e) = store.save_session_history(&save) {
            warning!("session: could not be saved ({e})");
        }
    }

    /// History cleared (Clear browsing data, clear-on-exit): the stored lists and the closed
    /// tabs and windows go too.
    pub(super) fn history_cleared(&self) {
        self.history.pending.borrow_mut().clear();
        self.ws.borrow_mut().clear_closed();
        if let Ok(store) = self.store.try_borrow() {
            let _ = store.clear_session_history();
        }
        self.schedule_session_save();
    }

    /// At start: the closed lists saved last time, and what to do with the saved session.
    pub(super) fn history_start(&self) -> StartRestore {
        let (choice, lists) = {
            let store = self.store.borrow();
            let run = store.run_started().unwrap_or_default();
            if run.unclean_streak > 0 {
                info!("start: {} unclean exit(s) in a row before this one", run.unclean_streak);
            }
            (run.choice(), store.closed_lists().unwrap_or_default())
        };
        self.ws.borrow_mut().set_closed_lists(lists.0, lists.1);
        choice
    }

    /// The clean-exit marker (the last save).
    pub(super) fn history_clean_exit(&self) {
        if let Ok(store) = self.store.try_borrow() {
            let _ = store.run_ended();
        }
    }

    /// The session `krunk://restore` offers.
    pub(super) fn history_set_offer(&self, s: SessionV2) {
        self.history.offer.replace(Some(s));
    }

    pub(super) fn history_offer_pending(&self) -> bool {
        self.history.offer.borrow().is_some()
    }

    // ---------------------------------------------------------------- krunk://restore

    pub(super) fn restore_session_info(&self) -> serde_json::Value {
        let offer = self.history.offer.borrow();
        let windows: Vec<serde_json::Value> = offer
            .as_ref()
            .map(|s| s.windows())
            .unwrap_or_default()
            .iter()
            .map(|w| {
                let tabs: Vec<serde_json::Value> = w
                    .tabs
                    .iter()
                    .map(|t| {
                        serde_json::json!({
                            "title": t.title,
                            "url": lb_core::pages::display_url(&t.url),
                            "pinned": t.pinned,
                        })
                    })
                    .collect();
                serde_json::json!({ "tabs": tabs, "active": w.active })
            })
            .collect();
        serde_json::json!({ "windows": windows })
    }

    /// The user's choice on `krunk://restore` (from tab `tab`).
    pub(super) fn restore_session_choose(&self, tab: Option<TabId>, picks: Vec<Vec<usize>>, fresh: bool) {
        let Some(offer) = self.history.offer.borrow_mut().take() else { return };
        if fresh {
            info!("restore page: starting fresh");
            self.schedule_session_save();
            return;
        }
        let mut windows = Vec::new();
        for (w, picked) in offer.windows().into_iter().zip(picks.iter()) {
            let set: HashSet<usize> = picked.iter().copied().collect();
            let active_tab = w.tabs.get(w.active).cloned();
            let tabs: Vec<_> =
                w.tabs.into_iter().enumerate().filter(|(i, _)| set.contains(i)).map(|(_, t)| t).collect();
            if tabs.is_empty() {
                continue;
            }
            let active = active_tab.and_then(|a| tabs.iter().position(|t| *t == a)).unwrap_or(0);
            windows.push(lb_core::windows::WindowSession { tabs, active, ..w });
        }
        let n: usize = windows.iter().map(|w| w.tabs.len()).sum();
        info!("restore page: restoring {} window(s), {n} tab(s)", windows.len());
        if windows.is_empty() {
            self.schedule_session_save();
            return;
        }
        let focused = windows.len() - 1;
        let session = SessionV2 { windows, focused, version: lb_core::windows::SESSION_VERSION, ..Default::default() };
        let ops = self.ws.borrow_mut().restore(&session, now_ms(), |b, _| b);
        self.apply(ops);
        // The restore page itself goes (its window too when it was the only tab there).
        if let Some(t) = tab {
            self.close_tab(t);
        }
    }

    // ---------------------------------------------------------------- tab actions

    pub(super) fn reopen_closed_window(&self) {
        let reopened = self.ws.borrow_mut().reopen_closed_window(now_ms(), |b, _| b);
        if let Some((win, ops)) = reopened {
            info!("window {win}: reopened with its tabs");
            self.apply(ops);
        }
    }

    pub(super) fn closed_window_count(&self) -> usize {
        self.ws.borrow().closed_windows_count()
    }

    pub(super) fn set_tab_pinned(&self, id: TabId, pinned: bool) {
        let changed = self.with_window_of(id, |m| m.set_pinned(id, pinned));
        if changed {
            info!("tab {id}: {}", if pinned { "pinned" } else { "unpinned" });
            self.send_tabs();
            self.schedule_session_save();
        }
    }

    /// "Unload tab": its list first (at most [`UNLOAD_WAIT_MS`]), then the view goes.
    pub(super) fn unload_tab(&self, id: TabId) {
        let done = Rc::new(Cell::new(false));
        let go = move |b: &Browser, done: &Cell<bool>| {
            if done.replace(true) {
                return;
            }
            let Some(win) = b.window_of(id) else { return };
            let ops = b.ws.borrow_mut().update(win, |m| ((), m.unload(id))).map(|(_, o)| o).unwrap_or_default();
            if !ops.is_empty() {
                info!("tab {id}: unloaded from its menu");
            }
            b.apply(ops);
        };
        let d1 = done.clone();
        self.history_snapshot(id, Some(Box::new(move |b: &Browser| go(b, &d1))));
        let weak = self.me.clone();
        crate::ffi::cef::post_ui_delayed(UNLOAD_WAIT_MS, move || {
            if let Some(b) = weak.upgrade() {
                go(&b, &done);
            }
        });
    }

    pub(super) fn close_duplicate_tabs(&self, id: TabId) {
        let Some(win) = self.window_of(id) else { return };
        let ops = self.ws.borrow_mut().update(win, |m| ((), m.close_duplicates(now_ms()))).map(|(_, o)| o);
        if let Some(ops) = ops {
            info!(
                "tab {id}: closing duplicate tabs ({} views)",
                ops.iter().filter(|o| matches!(o, Op::DestroyView { .. })).count()
            );
            self.apply(ops);
        }
    }

    /// Runs `f` on the model of the window tab `id` is in.
    fn with_window_of<T: Default>(&self, id: TabId, f: impl FnOnce(&mut TabModel) -> T) -> T {
        let Some(win) = self.window_of(id) else { return T::default() };
        self.ws.borrow_mut().update(win, |m| (f(m), Vec::new())).map(|(t, _)| t).unwrap_or_default()
    }
}
