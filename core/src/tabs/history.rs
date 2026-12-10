//! Session history (Krunk 0.36.0, S1): each tab's back/forward list survives a restart, an
//! unload and a close. The engine hands the list over with Krunk's own DevTools commands
//! (`scripts/cef-build/patches/chromium-session-history.patch`): [`GET_COMMAND`] reads it,
//! [`RESTORE_COMMAND`] gives it to a fresh tab, which loads only its current entry.
//!
//! Stored per tab in `browser.db` (`tab_history`, keyed by the tab's `hid`), capped here:
//! - at most [`MAX_ENTRIES`] entries: up to [`MAX_BACK`] before the current one and up to
//!   [`MAX_FORWARD`] after it;
//! - the page state (form contents, scroll position) at most [`MAX_STATE_PER_ENTRY`] per
//!   entry and [`MAX_STATE_PER_TAB`] per tab; over that, the entries farthest from the current
//!   one keep only their address and title;
//! - web pages only (http and https); Krunk's own pages keep their address and title; any
//!   other entry (about:blank, data:, file: …) is left out;
//! - an entry with form data (POST) never keeps its page state and is never sent again.
//!
//! Private tabs are never stored (the host never asks for them). The closed-tab (25) and
//! closed-window (5) lists are stored with the blobs, so Ctrl+Shift+T and "Reopen closed
//! window" work after a restart too. A blob nobody refers to any more is deleted when the
//! session is saved. Clearing history clears all three tables.

use crate::pages::Page;
use crate::storage::{DbResult, Store};
use crate::tabs::ClosedTab;
use crate::windows::{ClosedWindow, WindowSession};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Reads a tab's list from the engine.
pub const GET_COMMAND: &str = "Page.krunkGetNavigationState";
/// Gives a fresh tab a list and loads its current entry.
pub const RESTORE_COMMAND: &str = "Page.krunkRestoreNavigation";

pub const MAX_ENTRIES: usize = 50;
pub const MAX_BACK: usize = 40;
pub const MAX_FORWARD: usize = 10;
pub const MAX_STATE_PER_ENTRY: usize = 64 * 1024;
pub const MAX_STATE_PER_TAB: usize = 1024 * 1024;

/// Kept closed windows ("Reopen closed window").
pub const CLOSED_WINDOWS_CAP: usize = 5;

/// kv key of the clean-exit marker.
pub const RUN_STATE_KEY: &str = "run_state";

/// One entry of a tab's list, as the engine gives and takes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NavEntry {
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub referrer_url: String,
    #[serde(default)]
    pub referrer_policy: i64,
    #[serde(default)]
    pub transition_type: i64,
    /// Unix ms.
    #[serde(default)]
    pub timestamp: f64,
    #[serde(default)]
    pub original_request_url: String,
    #[serde(default)]
    pub has_post_data: bool,
    /// Base64 of the engine's encoded page state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_state: Option<String>,
}

/// A tab's list: the entries and which one it shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NavHistory {
    pub current_index: usize,
    pub entries: Vec<NavEntry>,
}

enum Keep {
    Full,
    AddressOnly,
    Drop,
}

fn keep_of(url: &str) -> Keep {
    // Krunk's own pages first: they have an https address of their own.
    if Page::from_url(url).is_some() {
        Keep::AddressOnly
    } else if url.starts_with("https://") || url.starts_with("http://") {
        Keep::Full
    } else {
        Keep::Drop
    }
}

impl NavHistory {
    /// The engine's answer to [`GET_COMMAND`], capped. `None`: not a list, or nothing worth
    /// keeping.
    pub fn from_engine(v: &serde_json::Value) -> Option<NavHistory> {
        let h: NavHistory = serde_json::from_value(v.clone()).ok()?;
        h.capped()
    }

    /// The list with every cap applied (see the module documentation). `None` when no entry
    /// is left.
    pub fn capped(self) -> Option<NavHistory> {
        if self.current_index >= self.entries.len() {
            return None;
        }
        // Scheme strip; the current entry's index follows.
        let mut current = None;
        let mut entries = Vec::new();
        for (i, mut e) in self.entries.into_iter().enumerate() {
            match keep_of(&e.url) {
                Keep::Drop => continue,
                Keep::AddressOnly => {
                    e.page_state = None;
                    e.referrer_url.clear();
                    e.original_request_url.clear();
                }
                Keep::Full => {}
            }
            e.url = crate::urlclean::strip_credentials(&e.url);
            if !e.original_request_url.is_empty() {
                e.original_request_url = crate::urlclean::strip_credentials(&e.original_request_url);
            }
            e.title = e.title.chars().filter(|c| !c.is_control()).take(512).collect();
            if e.has_post_data || e.page_state.as_ref().is_some_and(|s| s.len() > MAX_STATE_PER_ENTRY) {
                e.page_state = None;
            }
            if i <= self.current_index {
                current = Some(entries.len());
            }
            entries.push(e);
        }
        // The current entry was dropped: the one before it (or the first) takes its place.
        let current = current.unwrap_or(0);
        if entries.is_empty() {
            return None;
        }
        // Windowing around the current entry.
        let after = entries.len() - current - 1;
        let fwd = after.min(MAX_FORWARD);
        let back = current.min(MAX_BACK).min(MAX_ENTRIES - 1 - fwd);
        let start = current - back;
        let entries: Vec<NavEntry> = entries.drain(start..=current + fwd).collect();
        let mut h = NavHistory { current_index: back, entries };
        // Page state over the per-tab budget: the farthest entries lose theirs first.
        let mut total: usize = h.entries.iter().filter_map(|e| e.page_state.as_ref()).map(String::len).sum();
        if total > MAX_STATE_PER_TAB {
            let mut order: Vec<usize> = (0..h.entries.len()).collect();
            order.sort_by_key(|&i| std::cmp::Reverse(i.abs_diff(h.current_index)));
            for i in order {
                if total <= MAX_STATE_PER_TAB {
                    break;
                }
                if let Some(s) = h.entries[i].page_state.take() {
                    total -= s.len();
                }
            }
        }
        Some(h)
    }

    /// Worth storing: more than the one page the session's address restores anyway.
    pub fn worth_storing(&self) -> bool {
        self.entries.len() > 1 || self.entries.iter().any(|e| e.page_state.is_some())
    }

    /// The engine can restore it: the current entry is a web page (Krunk's own pages load
    /// through the host).
    pub fn engine_restorable(&self) -> bool {
        self.entries.get(self.current_index).is_some_and(|e| matches!(keep_of(&e.url), Keep::Full))
    }

    /// The address the tab shows.
    pub fn current_url(&self) -> Option<&str> {
        self.entries.get(self.current_index).map(|e| e.url.as_str())
    }

    /// Parameters of [`RESTORE_COMMAND`]. Entries never carry form data to send again.
    pub fn restore_params(&self) -> serde_json::Value {
        let entries: Vec<NavEntry> =
            self.entries.iter().cloned().map(|e| NavEntry { has_post_data: false, ..e }).collect();
        serde_json::json!({ "entries": entries, "currentIndex": self.current_index })
    }
}

/// What a tab that loads again (after a restart, an unload of any kind, Ctrl+Shift+T or "Reopen
/// closed window") gets: its stored list, for [`RESTORE_COMMAND`], or `None`, and it loads `url`
/// as before 0.36.0. Never for a private tab (nothing of it is stored or read), never when the
/// engine lacks the commands or the headers are edited (the tab starts blank for that), and only
/// when the list still ends at the tab's address and that is a web page.
pub fn restore_plan(stored: Option<NavHistory>, url: &str, private: bool, engine_ok: bool) -> Option<NavHistory> {
    if private || !engine_ok {
        return None;
    }
    stored.filter(|h| h.engine_restorable() && h.current_url() == Some(url))
}

/// Whether a tab's list is read from the engine at all: never for private tabs.
pub fn may_snapshot(private: bool, engine_ok: bool) -> bool {
    !private && engine_ok
}

/// Did the call fail because the engine does not have Krunk's command (an engine without the
/// patch)? Then the tab keeps its address and title only.
pub fn command_unsupported(error: &str) -> bool {
    error.contains(GET_COMMAND) || error.contains(RESTORE_COMMAND) || error.contains("wasn't found")
}

/// A new random tab key (16 hex digits).
pub fn new_hid() -> String {
    let mut b = [0u8; 8];
    if getrandom::fill(&mut b).is_err() {
        // No system randomness: time and a counter are still unique within this profile.
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let t = crate::storage::now_ms() as u64;
        b = (t.rotate_left(20) ^ n).to_le_bytes();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A key as [`new_hid`] makes them (a session from disk is checked before it is used).
pub fn valid_hid(h: &str) -> bool {
    h.len() == 16 && h.bytes().all(|c| c.is_ascii_hexdigit())
}

// ---- clean-exit marker ----

/// `kv['run_state']`: set while Krunk runs, cleared at a clean exit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunState {
    pub running: bool,
    /// Unclean exits in a row before this start.
    pub unclean_streak: u32,
}

/// What a start does with the saved session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartRestore {
    /// As set in Settings (a clean exit, or the first unclean one).
    AsSet,
    /// Two or more unclean exits in a row: the "Restore tabs?" page lets the user choose.
    Offer,
}

impl RunState {
    /// The state to write at start, from the one the last run left.
    pub fn started(prev: Option<RunState>) -> RunState {
        let prev = prev.unwrap_or_default();
        let streak = if prev.running { prev.unclean_streak.saturating_add(1) } else { 0 };
        RunState { running: true, unclean_streak: streak }
    }

    pub fn choice(&self) -> StartRestore {
        if self.unclean_streak >= 2 {
            StartRestore::Offer
        } else {
            StartRestore::AsSet
        }
    }

    pub fn clean_exit() -> RunState {
        RunState { running: false, unclean_streak: 0 }
    }
}

// ---- storage (schema v14) ----

pub(crate) const SCHEMA_V14: &str = "
CREATE TABLE IF NOT EXISTS tab_history(hid TEXT PRIMARY KEY, data TEXT NOT NULL, updated INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS closed_tabs(id INTEGER PRIMARY KEY, hid TEXT, url TEXT NOT NULL, title TEXT NOT NULL,
  idx INTEGER NOT NULL, closed_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS closed_windows(id INTEGER PRIMARY KEY, data TEXT NOT NULL, closed_at INTEGER NOT NULL);
";

/// One save: the session record, the blobs that changed (`None` deletes), and the closed lists.
#[derive(Debug, Default)]
pub struct SessionSave<'a> {
    pub session_json: Option<&'a str>,
    pub changed: Vec<(String, Option<NavHistory>)>,
    pub closed_tabs: Vec<ClosedTab>,
    pub closed_windows: Vec<ClosedWindow>,
    /// Every key still in use (open tabs); the closed lists' keys are added.
    pub live_hids: HashSet<String>,
}

fn window_hids(w: &WindowSession) -> impl Iterator<Item = &String> {
    w.tabs.iter().filter_map(|t| t.hid.as_ref())
}

impl Store {
    /// Writes a session save in one transaction and deletes blobs nobody refers to.
    pub fn save_session_history(&mut self, save: &SessionSave) -> DbResult<()> {
        let now = crate::storage::now_ms();
        let tx = self.conn.transaction()?;
        if let Some(json) = save.session_json {
            tx.execute(
                "INSERT INTO kv(key, value) VALUES ('session', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [json],
            )?;
        }
        for (hid, h) in &save.changed {
            match h.as_ref().and_then(|h| serde_json::to_string(h).ok()) {
                Some(data) => {
                    tx.execute(
                        "INSERT INTO tab_history(hid, data, updated) VALUES (?1, ?2, ?3)
                         ON CONFLICT(hid) DO UPDATE SET data = excluded.data, updated = excluded.updated",
                        params![hid, data, now],
                    )?;
                }
                None => {
                    tx.execute("DELETE FROM tab_history WHERE hid = ?1", [hid])?;
                }
            }
        }
        tx.execute("DELETE FROM closed_tabs", [])?;
        let tab_skip = save.closed_tabs.len().saturating_sub(crate::tabs::CLOSED_STACK_CAP);
        for c in save.closed_tabs.iter().skip(tab_skip) {
            tx.execute(
                "INSERT INTO closed_tabs(hid, url, title, idx, closed_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![c.hid, crate::urlclean::strip_credentials(&c.url), c.title, c.index as i64, now],
            )?;
        }
        tx.execute("DELETE FROM closed_windows", [])?;
        let win_skip = save.closed_windows.len().saturating_sub(CLOSED_WINDOWS_CAP);
        for w in save.closed_windows.iter().skip(win_skip) {
            if let Ok(data) = serde_json::to_string(&w.window) {
                tx.execute("INSERT INTO closed_windows(data, closed_at) VALUES (?1, ?2)", params![data, w.closed_at])?;
            }
        }
        // The sweep: blobs of tabs that are neither open nor in a closed list.
        let mut keep: HashSet<&str> = save.live_hids.iter().map(String::as_str).collect();
        keep.extend(save.closed_tabs.iter().skip(tab_skip).filter_map(|c| c.hid.as_deref()));
        for w in save.closed_windows.iter().skip(win_skip) {
            keep.extend(window_hids(&w.window).map(String::as_str));
        }
        let stored: Vec<String> = {
            let mut st = tx.prepare("SELECT hid FROM tab_history")?;
            let r = st.query_map([], |r| r.get::<_, String>(0))?;
            r.collect::<DbResult<Vec<_>>>()?
        };
        for hid in stored.iter().filter(|h| !keep.contains(h.as_str())) {
            tx.execute("DELETE FROM tab_history WHERE hid = ?1", [hid])?;
        }
        tx.commit()
    }

    /// A tab's stored list.
    pub fn tab_history(&self, hid: &str) -> DbResult<Option<NavHistory>> {
        let data: Option<String> =
            self.conn.query_row("SELECT data FROM tab_history WHERE hid = ?1", [hid], |r| r.get(0)).optional()?;
        Ok(data.and_then(|d| serde_json::from_str(&d).ok()))
    }

    /// The closed tabs (oldest first) and closed windows (oldest first) saved last time.
    pub fn closed_lists(&self) -> DbResult<(Vec<ClosedTab>, Vec<ClosedWindow>)> {
        let tabs = {
            let mut st = self.conn.prepare("SELECT hid, url, title, idx FROM closed_tabs ORDER BY id")?;
            let r = st.query_map([], |r| {
                Ok(ClosedTab {
                    hid: r.get::<_, Option<String>>(0)?.filter(|h| valid_hid(h)),
                    url: r.get(1)?,
                    title: r.get(2)?,
                    index: r.get::<_, i64>(3)?.max(0) as usize,
                })
            })?;
            r.collect::<DbResult<Vec<_>>>()?
        };
        let windows = {
            let mut st = self.conn.prepare("SELECT data, closed_at FROM closed_windows ORDER BY id")?;
            let r = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            r.filter_map(Result::ok)
                .filter_map(|(d, at)| {
                    serde_json::from_str::<WindowSession>(&d).ok().map(|window| ClosedWindow { window, closed_at: at })
                })
                .collect()
        };
        Ok((tabs, windows))
    }

    /// Clears every stored list and the closed lists (Clear browsing data → history).
    pub fn clear_session_history(&self) -> DbResult<()> {
        self.conn.execute_batch("DELETE FROM tab_history; DELETE FROM closed_tabs; DELETE FROM closed_windows;")
    }

    /// Marks this run as started and returns the state (with the unclean-exit streak).
    pub fn run_started(&self) -> DbResult<RunState> {
        let prev = self.kv_get(RUN_STATE_KEY)?.and_then(|j| serde_json::from_str::<RunState>(&j).ok());
        let s = RunState::started(prev);
        self.kv_set(RUN_STATE_KEY, &serde_json::to_string(&s).unwrap_or_default())?;
        Ok(s)
    }

    /// Marks a clean exit.
    pub fn run_ended(&self) -> DbResult<()> {
        self.kv_set(RUN_STATE_KEY, &serde_json::to_string(&RunState::clean_exit()).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(url: &str) -> NavEntry {
        NavEntry {
            url: url.into(),
            title: url.into(),
            referrer_url: String::new(),
            referrer_policy: 0,
            transition_type: 0,
            timestamp: 0.0,
            original_request_url: String::new(),
            has_post_data: false,
            page_state: Some("AAAA".into()),
        }
    }

    fn pages(n: usize) -> Vec<NavEntry> {
        (0..n).map(|i| e(&format!("https://a.example/{i}"))).collect()
    }

    #[test]
    fn the_window_keeps_40_back_and_10_forward_at_most_50() {
        let h = NavHistory { current_index: 70, entries: pages(100) }.capped().unwrap();
        assert_eq!(h.entries.len(), MAX_ENTRIES);
        assert_eq!(h.entries[h.current_index].url, "https://a.example/70");
        assert_eq!(h.entries.len() - h.current_index - 1, MAX_FORWARD);
        assert_eq!(h.current_index, 39, "40 back + current + 10 forward is 51: one fewer back");
        // Few forward entries: up to 40 back.
        let h = NavHistory { current_index: 99, entries: pages(100) }.capped().unwrap();
        assert_eq!((h.current_index, h.entries.len()), (MAX_BACK, MAX_BACK + 1));
        // Short lists stay as they are.
        let h = NavHistory { current_index: 1, entries: pages(3) }.capped().unwrap();
        assert_eq!((h.current_index, h.entries.len()), (1, 3));
        // A bad index is no list.
        assert!(NavHistory { current_index: 3, entries: pages(3) }.capped().is_none());
    }

    #[test]
    fn other_schemes_are_dropped_and_own_pages_keep_only_the_address() {
        let mut entries = vec![e("about:blank"), e("https://a.example/"), e(&Page::History.url())];
        entries.push(e("data:text/html,x"));
        entries.push(e("https://b.example/"));
        // Current = the data: entry (index 3): the entry before it takes its place.
        let h = NavHistory { current_index: 3, entries }.capped().unwrap();
        let urls: Vec<&str> = h.entries.iter().map(|e| e.url.as_str()).collect();
        assert_eq!(urls, vec!["https://a.example/", Page::History.url().as_str(), "https://b.example/"]);
        assert_eq!(h.current_index, 1);
        assert!(h.entries[1].page_state.is_none(), "own pages: address and title only");
        assert!(h.entries[0].page_state.is_some());
        assert!(!h.engine_restorable(), "the current entry is Krunk's own page");
        assert!(NavHistory { current_index: 0, entries: vec![e("about:blank")] }.capped().is_none());
    }

    #[test]
    fn page_state_caps_per_entry_per_tab_and_post_data() {
        let mut entries = pages(30);
        entries[0].page_state = Some("x".repeat(MAX_STATE_PER_ENTRY + 1));
        entries[1].has_post_data = true;
        for x in entries.iter_mut().skip(2) {
            x.page_state = Some("y".repeat(60 * 1024));
        }
        let h = NavHistory { current_index: 15, entries }.capped().unwrap();
        assert!(h.entries[0].page_state.is_none(), "over 64 KiB");
        assert!(h.entries[1].page_state.is_none(), "form data never kept");
        let total: usize = h.entries.iter().filter_map(|e| e.page_state.as_ref()).map(String::len).sum();
        assert!(total <= MAX_STATE_PER_TAB, "{total}");
        assert!(h.entries[15].page_state.is_some(), "the current entry keeps its state");
        assert_eq!(h.entries.len(), 26, "15 back, current, 10 forward");
        assert!(h.entries[2].page_state.is_none(), "the farthest lose theirs first");
        assert!(h.entries[16].page_state.is_some(), "the nearest keep theirs");
        // Never sent again with form data.
        let p = h.restore_params();
        assert!(p["entries"].as_array().unwrap().iter().all(|e| e["hasPostData"] == false));
        assert_eq!(p["currentIndex"], 15);
    }

    #[test]
    fn credentials_are_stripped_and_the_engine_answer_parses() {
        let v = serde_json::json!({
            "currentIndex": 0,
            "entries": [{ "url": "https://u:p@a.example/x", "title": "A", "referrerUrl": "", "referrerPolicy": 3,
              "transitionType": 1, "timestamp": 1.7e12, "originalRequestUrl": "https://u:p@a.example/x",
              "hasPostData": false }]
        });
        let h = NavHistory::from_engine(&v).unwrap();
        assert_eq!(h.entries[0].url, "https://a.example/x");
        assert_eq!(h.entries[0].original_request_url, "https://a.example/x");
        assert!(!h.worth_storing(), "one page without state: the session's address is enough");
        assert!(h.engine_restorable());
        assert!(command_unsupported("'Page.krunkGetNavigationState' wasn't found"));
        assert!(!command_unsupported("the page is not open"));
    }

    #[test]
    fn a_discarded_tab_gets_its_list_back_and_a_private_one_never() {
        // A tab unloaded (by its menu or the memory policy) keeps its key; its list was stored
        // when it went to the background. Loading it again restores that list.
        let mut s = Store::open_in_memory().unwrap();
        let mut m = crate::tabs::TabModel::new();
        let (a, _) = m.open("https://a.example/1", false, crate::tabs::Position::End, true, true, 0);
        let (b, _) = m.open("https://b.example/", false, crate::tabs::Position::End, false, true, 0);
        let hid = m.get(a).unwrap().hid.clone();
        let list = NavHistory { current_index: 1, entries: vec![e("https://a.example/0"), e("https://a.example/1")] };
        s.save_session_history(&SessionSave {
            changed: vec![(hid.clone(), Some(list.clone()))],
            live_hids: [hid.clone()].into_iter().collect(),
            ..Default::default()
        })
        .unwrap();
        m.activate(b, 1);
        assert_eq!(m.unload(a), vec![crate::tabs::Effect::DestroyView(a)]);
        let effects = m.activate(a, 2);
        assert!(effects.contains(&crate::tabs::Effect::CreateView(a)), "it loads again when shown");
        let t = m.get(a).unwrap();
        assert_eq!(t.hid, hid, "the key survives the unload");
        let plan = restore_plan(s.tab_history(&t.hid).unwrap(), &t.url, t.private, true);
        assert_eq!(plan, Some(list.clone()), "restored through the engine command");
        // Not when the engine lacks the command, or the list ends elsewhere.
        assert!(restore_plan(Some(list.clone()), &t.url, false, false).is_none());
        assert!(restore_plan(Some(list.clone()), "https://a.example/0", false, true).is_none());
        // A private tab: never read, never restored, never kept by the sweep.
        assert!(!may_snapshot(true, true) && may_snapshot(false, true));
        assert!(restore_plan(Some(list), "https://a.example/1", true, true).is_none());
        let mut ws = crate::windows::Workspace::new();
        let (w, _, _) = ws.open_window("https://x.example/", false, None, false, 0);
        let (p, _) = ws.open(w, "https://secret.example/", true, crate::tabs::Position::End, true, 0).unwrap();
        let phid = ws.tab(p).unwrap().hid.clone();
        s.save_session_history(&SessionSave {
            changed: vec![(
                phid.clone(),
                Some(NavHistory { current_index: 0, entries: vec![e("https://secret.example/")] }),
            )],
            live_hids: ws.referenced_hids(),
            ..Default::default()
        })
        .unwrap();
        assert!(s.tab_history(&phid).unwrap().is_none(), "a private tab's list is swept even if one were written");
    }

    #[test]
    fn hids_are_valid_and_unique() {
        let a = new_hid();
        assert!(valid_hid(&a) && a != new_hid());
        assert!(!valid_hid("x'; DROP") && !valid_hid(""));
    }

    #[test]
    fn crash_streak() {
        // First start ever, then a clean exit.
        let s = RunState::started(None);
        assert_eq!((s.running, s.unclean_streak, s.choice()), (true, 0, StartRestore::AsSet));
        let s = RunState::started(Some(RunState::clean_exit()));
        assert_eq!(s.unclean_streak, 0);
        // One unclean exit: restore as set (as before 0.36.0).
        let one = RunState::started(Some(s));
        assert_eq!((one.unclean_streak, one.choice()), (1, StartRestore::AsSet));
        // Two in a row: the page.
        let two = RunState::started(Some(one));
        assert_eq!((two.unclean_streak, two.choice()), (2, StartRestore::Offer));
        assert_eq!(RunState::started(Some(two)).choice(), StartRestore::Offer);
        // A clean exit resets it.
        assert_eq!(RunState::started(Some(RunState::clean_exit())).choice(), StartRestore::AsSet);
    }

    #[test]
    fn storage_round_trip_caps_and_sweep() {
        let mut s = Store::open_in_memory().unwrap();
        let h = NavHistory { current_index: 1, entries: pages(3) };
        let closed: Vec<ClosedTab> = (0..30)
            .map(|i| ClosedTab {
                url: format!("https://c.example/{i}"),
                title: "C".into(),
                index: i,
                hid: Some(format!("{i:016x}")),
            })
            .collect();
        let win = |hid: &str| ClosedWindow {
            window: WindowSession {
                tabs: vec![crate::tabs::SessionTab {
                    url: "https://w.example/".into(),
                    title: "W".into(),
                    hid: Some(hid.into()),
                    pinned: false,
                }],
                active: 0,
                bounds: None,
                maximized: false,
                dpi: None,
            },
            closed_at: 1,
        };
        let windows: Vec<ClosedWindow> = (0..7).map(|i| win(&format!("{:016x}", 100 + i))).collect();
        let mut changed: Vec<(String, Option<NavHistory>)> = Vec::new();
        for hid in [
            "aaaaaaaaaaaaaaaa",
            "bbbbbbbbbbbbbbbb",
            &format!("{:016x}", 29),
            &format!("{:016x}", 0),
            &format!("{:016x}", 106),
        ] {
            changed.push((hid.to_string(), Some(h.clone())));
        }
        let save = SessionSave {
            session_json: Some("{\"tabs\":[]}"),
            changed,
            closed_tabs: closed,
            closed_windows: windows,
            live_hids: ["aaaaaaaaaaaaaaaa".to_string()].into_iter().collect(),
        };
        s.save_session_history(&save).unwrap();
        assert_eq!(s.kv_get("session").unwrap().as_deref(), Some("{\"tabs\":[]}"));
        assert_eq!(s.tab_history("aaaaaaaaaaaaaaaa").unwrap(), Some(h.clone()), "open tab");
        assert!(s.tab_history("bbbbbbbbbbbbbbbb").unwrap().is_none(), "nobody refers to it: swept");
        assert!(s.tab_history(&format!("{:016x}", 29)).unwrap().is_some(), "newest closed tab");
        assert!(s.tab_history(&format!("{:016x}", 106)).unwrap().is_some(), "newest closed window");
        let (tabs, wins) = s.closed_lists().unwrap();
        assert_eq!(tabs.len(), crate::tabs::CLOSED_STACK_CAP);
        assert_eq!(tabs.last().unwrap().url, "https://c.example/29");
        assert_eq!(tabs[0].url, "https://c.example/5", "the oldest go");
        assert_eq!(wins.len(), CLOSED_WINDOWS_CAP);
        assert_eq!(wins.last().unwrap().window.tabs[0].hid.as_deref(), Some(format!("{:016x}", 106).as_str()));
        // The oldest closed tab (0) is no longer kept: its blob goes at the next save.
        let save = SessionSave {
            closed_tabs: tabs,
            closed_windows: wins,
            live_hids: save.live_hids.clone(),
            ..Default::default()
        };
        s.save_session_history(&save).unwrap();
        assert!(s.tab_history(&format!("{:016x}", 0)).unwrap().is_none());
        assert!(s.tab_history(&format!("{:016x}", 29)).unwrap().is_some());
        // A `None` change deletes.
        let save2 = SessionSave {
            changed: vec![("aaaaaaaaaaaaaaaa".into(), None)],
            live_hids: save.live_hids.clone(),
            ..Default::default()
        };
        s.save_session_history(&save2).unwrap();
        assert!(s.tab_history("aaaaaaaaaaaaaaaa").unwrap().is_none());
        // Clearing history clears all three tables.
        s.save_session_history(&SessionSave {
            changed: vec![("aaaaaaaaaaaaaaaa".into(), Some(h))],
            closed_tabs: save.closed_tabs.clone(),
            live_hids: save.live_hids.clone(),
            ..Default::default()
        })
        .unwrap();
        s.clear_history().unwrap();
        assert!(s.tab_history("aaaaaaaaaaaaaaaa").unwrap().is_none());
        assert_eq!(s.closed_lists().unwrap().0.len(), 0);
        // Run marker through the store.
        assert_eq!(s.run_started().unwrap().unclean_streak, 0);
        assert_eq!(s.run_started().unwrap().unclean_streak, 1);
        s.run_ended().unwrap();
        assert_eq!(s.run_started().unwrap().unclean_streak, 0);
    }
}
