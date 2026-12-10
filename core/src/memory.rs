//! Background-tab memory policy: when a live background tab is put into
//! low-memory mode, suspended, or discarded (its browser view closed).
//!
//! The host runs [`decide`] for every tab on a timer and applies the
//! returned action; everything here is pure so it can be unit-tested.

use crate::settings::Settings;

/// Where a live tab is in the sleep sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Stage {
    /// Running normally.
    #[default]
    Awake,
    /// `MemoryUsageTargetLevel = Low` was set.
    LowMemory,
    /// `TrySuspend` succeeded (renderer frozen; resumes on activation).
    Suspended,
}

/// What the host should do with a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    SetLowMemory,
    Suspend,
    /// Close the controller; the tab keeps its URL and reloads when activated.
    Discard,
}

/// Timing policy, in milliseconds of being in the background.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// Low memory after this long; `None` = never sleep.
    pub sleep_after: Option<i64>,
    /// Suspend this long after the low-memory step.
    pub suspend_delay: i64,
    /// Discard after this long; `None` = discard off.
    pub discard_after: Option<i64>,
}

/// Default gap between "low memory" and "suspend".
pub const SUSPEND_DELAY_MS: i64 = 60_000;

impl Policy {
    /// From the settings. `test_seconds` (the hidden `--sleep-test-seconds=N`
    /// option) shrinks the timers for testing: sleep after N s, suspend N s
    /// later, discard (if enabled) after 4·N s.
    pub fn from_settings(s: &Settings, test_seconds: Option<u64>) -> Policy {
        match test_seconds.filter(|n| *n > 0) {
            Some(n) => {
                let n = (n.min(3600) * 1000) as i64;
                Policy {
                    sleep_after: (s.tab_sleep_minutes > 0).then_some(n),
                    suspend_delay: n,
                    discard_after: s.tab_discard_enabled.then_some(4 * n),
                }
            }
            None => Policy {
                sleep_after: (s.tab_sleep_minutes > 0).then_some(i64::from(s.tab_sleep_minutes) * 60_000),
                suspend_delay: SUSPEND_DELAY_MS,
                discard_after: s.tab_discard_enabled.then_some(i64::from(s.tab_discard_minutes) * 60_000),
            },
        }
    }

    /// How often the host should evaluate tabs.
    pub fn tick_ms(&self) -> u32 {
        let shortest = [self.sleep_after, Some(self.suspend_delay), self.discard_after]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(60_000);
        (shortest / 4).clamp(1_000, 15_000) as u32
    }
}

/// Facts about one tab, gathered by the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabState {
    /// Has a browser view (not restored-but-unloaded or already discarded).
    pub live: bool,
    pub active: bool,
    pub pinned: bool,
    /// Sound or (also muted) video playing.
    pub playing_audio: bool,
    /// 0.36.0: the camera, the microphone or a screen share in use (a call).
    pub capturing: bool,
    pub downloading: bool,
    /// DevTools is open for the tab (docked next to it): never sleep or discard it.
    pub inspecting: bool,
    pub private: bool,
    /// The only live private tab: discarding it would end the InPrivate
    /// session (its cookies and storage), so it is never discarded.
    pub last_live_private: bool,
    pub stage: Stage,
    /// Unix ms when the tab was last active (or opened).
    pub last_active: i64,
    /// Unix ms when the current stage was entered.
    pub stage_since: i64,
}

/// Is the tab exempt from every memory action?
pub fn exempt(t: &TabState) -> bool {
    !t.live || t.active || t.pinned || t.playing_audio || t.capturing || t.downloading || t.inspecting
}

/// The next action for a tab at `now`, if any.
pub fn decide(p: &Policy, t: &TabState, now: i64) -> Option<Action> {
    if exempt(t) {
        return None;
    }
    let idle = now.saturating_sub(t.last_active);
    if let Some(d) = p.discard_after {
        if idle >= d && !(t.private && t.last_live_private) {
            return Some(Action::Discard);
        }
    }
    let sleep = p.sleep_after?;
    match t.stage {
        Stage::Awake if idle >= sleep => Some(Action::SetLowMemory),
        Stage::LowMemory if idle >= sleep && now.saturating_sub(t.stage_since) >= p.suspend_delay => {
            Some(Action::Suspend)
        }
        _ => None,
    }
}

/// Does activating a tab in `stage` need a wake-up (normal memory level,
/// resume)?
pub fn needs_wake(stage: Stage) -> bool {
    stage != Stage::Awake
}

/// 0.36.0: a tab must have been in the background this long before a low-memory unload.
pub const LOW_MEMORY_MIN_BACKGROUND_MS: i64 = 10 * 60_000;

/// Why a live tab was not unloaded on low memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Skip {
    Active,
    Pinned,
    /// Playing sound or (also muted) video.
    Media,
    /// Using the camera, the microphone or sharing the screen.
    Capturing,
    Downloading,
    /// DevTools is open for it.
    Inspected,
    /// The only live private tab (unloading it would end the private session).
    LastPrivate,
    /// In the background for less than the minimum.
    Recent,
}

impl Skip {
    pub fn as_str(self) -> &'static str {
        match self {
            Skip::Active => "active",
            Skip::Pinned => "pinned",
            Skip::Media => "media",
            Skip::Capturing => "capturing",
            Skip::Downloading => "downloading",
            Skip::Inspected => "devtools",
            Skip::LastPrivate => "last private",
            Skip::Recent => "recent",
        }
    }
}

/// Why `t` may not be unloaded on low memory (`None`: it may). Tabs without a view are not
/// counted at all.
pub fn low_memory_skip(t: &TabState, now: i64, min_background_ms: i64) -> Option<Skip> {
    if t.active {
        Some(Skip::Active)
    } else if t.pinned {
        Some(Skip::Pinned)
    } else if t.playing_audio {
        Some(Skip::Media)
    } else if t.capturing {
        Some(Skip::Capturing)
    } else if t.downloading {
        Some(Skip::Downloading)
    } else if t.inspecting {
        Some(Skip::Inspected)
    } else if t.private && t.last_live_private {
        Some(Skip::LastPrivate)
    } else if now.saturating_sub(t.last_active) < min_background_ms {
        Some(Skip::Recent)
    } else {
        None
    }
}

/// The low-memory choice: which tab to unload (an index into the slice given), how long it
/// was idle, and what was skipped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LowMemoryPick {
    pub index: Option<usize>,
    pub idle_ms: i64,
    /// Skipped live tabs per reason, in [`Skip`] order.
    pub skipped: Vec<(Skip, usize)>,
}

impl LowMemoryPick {
    pub fn skipped_total(&self) -> usize {
        self.skipped.iter().map(|(_, n)| n).sum()
    }

    /// `skipped M (pinned 1, recent 2)` for the log line.
    pub fn skipped_text(&self) -> String {
        let parts: Vec<String> = self.skipped.iter().map(|(s, n)| format!("{} {n}", s.as_str())).collect();
        if parts.is_empty() {
            "skipped 0".into()
        } else {
            format!("skipped {} ({})", self.skipped_total(), parts.join(", "))
        }
    }

    /// The krunk.log line for unloading tab `tab` (`low-memory: discard tab N (lru, idle Xs);
    /// skipped M (…)`), or for finding nothing to unload.
    pub fn log_line(&self, tab: Option<crate::tabs::TabId>) -> String {
        match tab {
            Some(id) => {
                format!("low-memory: discard tab {id} (lru, idle {}s); {}", self.idle_ms / 1000, self.skipped_text())
            }
            None => format!("low-memory: nothing to discard; {}", self.skipped_text()),
        }
    }
}

/// 0.36.0 (Windows reports low memory): the least recently used live tab that may be unloaded.
/// Skips the active, pinned, media, downloading and DevTools-inspected tabs, the last live
/// private tab and tabs in the background for less than `min_background_ms`
/// ([`LOW_MEMORY_MIN_BACKGROUND_MS`]; the test switch scales it).
pub fn pick_low_memory_with(tabs: &[TabState], now: i64, min_background_ms: i64) -> LowMemoryPick {
    let mut skipped = std::collections::BTreeMap::new();
    let mut best: Option<(usize, i64)> = None;
    for (i, t) in tabs.iter().enumerate().filter(|(_, t)| t.live) {
        if let Some(why) = low_memory_skip(t, now, min_background_ms) {
            *skipped.entry(why).or_insert(0) += 1;
            continue;
        }
        if best.is_none_or(|(_, last)| t.last_active < last) {
            best = Some((i, t.last_active));
        }
    }
    LowMemoryPick {
        index: best.map(|(i, _)| i),
        idle_ms: best.map_or(0, |(_, last)| now.saturating_sub(last)),
        skipped: skipped.into_iter().collect(),
    }
}

/// [`pick_low_memory_with`] with the 10-minute minimum.
pub fn pick_low_memory(tabs: &[TabState], now: i64) -> LowMemoryPick {
    pick_low_memory_with(tabs, now, LOW_MEMORY_MIN_BACKGROUND_MS)
}

/// 0.36.0: is the system's commit headroom low? Below 5 % of the commit limit or below 512 MB
/// available (`GlobalMemoryStatusEx`: available and total page file). Unknown (0 total): no.
pub fn commit_low(avail_commit: u64, total_commit: u64) -> bool {
    total_commit > 0 && (avail_commit < 512 * 1_048_576 || avail_commit.saturating_mul(100) < total_commit * 5)
}

/// All processes descended from `root` (children, grandchildren, ...),
/// given `(pid, parent pid)` pairs from a process snapshot. Robust against
/// cycles caused by PID reuse.
pub fn descendants(root: u32, procs: &[(u32, u32)]) -> Vec<u32> {
    let mut out = Vec::new();
    let mut frontier = vec![root];
    let mut seen = std::collections::HashSet::from([root]);
    while let Some(p) = frontier.pop() {
        for &(pid, parent) in procs {
            if parent == p && pid != parent && seen.insert(pid) {
                out.push(pid);
                frontier.push(pid);
            }
        }
    }
    out.sort_unstable();
    out
}

/// The parent chain from `pid` up to `root` (0.14.0, the VPN proxy's owner check): `pid`, its
/// parent, … up to but without `root`; `None` when `root` is not an ancestor (or the chain loops
/// or is longer than 32).
pub fn chain_to(pid: u32, root: u32, procs: &[(u32, u32)]) -> Option<Vec<u32>> {
    let parent_of = |p: u32| procs.iter().find(|(x, _)| *x == p).map(|(_, parent)| *parent);
    let mut chain = Vec::new();
    let mut cur = pid;
    while cur != root {
        if chain.len() >= 32 || chain.contains(&cur) {
            return None;
        }
        chain.push(cur);
        cur = parent_of(cur).filter(|p| *p != 0)?;
    }
    (!chain.is_empty()).then_some(chain)
}

/// One line of the `--mem-report` log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemorySample {
    pub tabs: usize,
    pub live: usize,
    pub asleep: usize,
    pub suspended: usize,
    pub unloaded: usize,
    pub processes: usize,
    pub renderers: usize,
    /// Summed working set of the browser process tree, bytes.
    pub working_set: u64,
    /// Summed private bytes (commit charge), bytes.
    pub private: u64,
}

impl MemorySample {
    pub fn line(&self, now_ms: i64, label: &str) -> String {
        format!(
            "{now_ms} {label}: tabs={} live={} asleep={} suspended={} unloaded={} processes={} renderers={} working_set_mb={:.1} private_mb={:.1}",
            self.tabs,
            self.live,
            self.asleep,
            self.suspended,
            self.unloaded,
            self.processes,
            self.renderers,
            self.working_set as f64 / 1_048_576.0,
            self.private as f64 / 1_048_576.0
        )
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn parent_chains() {
        // 1 = Krunk, 2 = its network service, 3 = a child of that, 9 = another program, 7 = a loop.
        let procs = [(1, 100), (2, 1), (3, 2), (9, 100), (7, 8), (8, 7), (5, 0)];
        assert_eq!(chain_to(2, 1, &procs), Some(vec![2]));
        assert_eq!(chain_to(3, 1, &procs), Some(vec![3, 2]));
        assert_eq!(chain_to(1, 1, &procs), None, "the root itself is no child");
        assert_eq!(chain_to(9, 1, &procs), None);
        assert_eq!(chain_to(7, 1, &procs), None);
        assert_eq!(chain_to(5, 1, &procs), None);
        assert_eq!(chain_to(42, 1, &procs), None, "not running");
    }

    use super::*;

    const MIN: i64 = 60_000;

    fn policy() -> Policy {
        Policy { sleep_after: Some(5 * MIN), suspend_delay: MIN, discard_after: Some(30 * MIN) }
    }

    fn bg(stage: Stage, last_active: i64, stage_since: i64) -> TabState {
        TabState {
            live: true,
            active: false,
            pinned: false,
            playing_audio: false,
            capturing: false,
            downloading: false,
            inspecting: false,
            private: false,
            last_live_private: false,
            stage,
            last_active,
            stage_since,
        }
    }

    #[test]
    fn sleep_sequence() {
        let p = policy();
        let t = bg(Stage::Awake, 0, 0);
        assert_eq!(decide(&p, &t, 5 * MIN - 1), None);
        assert_eq!(decide(&p, &t, 5 * MIN), Some(Action::SetLowMemory));
        let low = bg(Stage::LowMemory, 0, 5 * MIN);
        assert_eq!(decide(&p, &low, 5 * MIN + 30_000), None, "suspend waits for the delay");
        assert_eq!(decide(&p, &low, 6 * MIN), Some(Action::Suspend));
        let susp = bg(Stage::Suspended, 0, 6 * MIN);
        assert_eq!(decide(&p, &susp, 20 * MIN), None, "nothing more until discard time");
        assert_eq!(decide(&p, &susp, 30 * MIN), Some(Action::Discard));
    }

    #[test]
    fn exemptions() {
        let p = policy();
        let late = 60 * MIN;
        for (name, t) in [
            ("active", TabState { active: true, ..bg(Stage::Awake, 0, 0) }),
            ("pinned", TabState { pinned: true, ..bg(Stage::Awake, 0, 0) }),
            ("audio", TabState { playing_audio: true, ..bg(Stage::LowMemory, 0, 0) }),
            ("call", TabState { capturing: true, ..bg(Stage::LowMemory, 0, 0) }),
            ("download", TabState { downloading: true, ..bg(Stage::Awake, 0, 0) }),
            ("devtools open", TabState { inspecting: true, ..bg(Stage::Awake, 0, 0) }),
            ("not live", TabState { live: false, ..bg(Stage::Awake, 0, 0) }),
        ] {
            assert_eq!(decide(&p, &t, late), None, "{name}");
            assert!(exempt(&t), "{name}");
        }
    }

    #[test]
    fn discard_off_or_sleep_off() {
        let no_discard = Policy { discard_after: None, ..policy() };
        assert_eq!(decide(&no_discard, &bg(Stage::Suspended, 0, 0), 999 * MIN), None);
        let no_sleep = Policy { sleep_after: None, ..policy() };
        assert_eq!(decide(&no_sleep, &bg(Stage::Awake, 0, 0), 10 * MIN), None);
        assert_eq!(decide(&no_sleep, &bg(Stage::Awake, 0, 0), 30 * MIN), Some(Action::Discard));
    }

    #[test]
    fn last_private_tab_keeps_its_session() {
        let p = policy();
        let mut t = bg(Stage::Suspended, 0, 0);
        t.private = true;
        t.last_live_private = true;
        assert_eq!(decide(&p, &t, 60 * MIN), None, "never discards the last live private tab");
        t.last_live_private = false;
        assert_eq!(decide(&p, &t, 60 * MIN), Some(Action::Discard), "another private tab keeps the session");
        // Sleeping is fine for private tabs.
        let mut s = bg(Stage::Awake, 0, 0);
        s.private = true;
        s.last_live_private = true;
        assert_eq!(decide(&p, &s, 5 * MIN), Some(Action::SetLowMemory));
    }

    #[test]
    fn idle_is_measured_from_last_activation() {
        let p = policy();
        let t = bg(Stage::Awake, 100 * MIN, 0);
        assert_eq!(decide(&p, &t, 104 * MIN), None);
        assert_eq!(decide(&p, &t, 105 * MIN), Some(Action::SetLowMemory));
        // Clock going backwards never triggers anything.
        assert_eq!(decide(&p, &t, 0), None);
    }

    #[test]
    fn policy_from_settings_and_test_scaling() {
        let s = Settings::default();
        let p = Policy::from_settings(&s, None);
        assert_eq!(p.sleep_after, Some(5 * MIN));
        assert_eq!(p.discard_after, None, "discard is off by default");
        assert_eq!(p.suspend_delay, SUSPEND_DELAY_MS);
        let s2 = Settings { tab_discard_enabled: true, tab_discard_minutes: 30, tab_sleep_minutes: 0, ..s.clone() };
        let p2 = Policy::from_settings(&s2, None);
        assert_eq!((p2.sleep_after, p2.discard_after), (None, Some(30 * MIN)));
        let t = Policy::from_settings(&Settings { tab_discard_enabled: true, ..s.clone() }, Some(10));
        assert_eq!((t.sleep_after, t.suspend_delay, t.discard_after), (Some(10_000), 10_000, Some(40_000)));
        assert_eq!(Policy::from_settings(&s, Some(0)), p, "0 = not in test mode");
        assert!(t.tick_ms() >= 1_000 && t.tick_ms() <= 2_500);
        assert_eq!(p.tick_ms(), 15_000);
    }

    #[test]
    fn process_tree() {
        // 10 = us; 20 = an engine subprocess; 21..23 = its children; 30 = unrelated.
        let procs = [(10, 1), (20, 10), (21, 20), (22, 20), (23, 22), (30, 1), (31, 30)];
        assert_eq!(descendants(10, &procs), vec![20, 21, 22, 23]);
        assert_eq!(descendants(99, &procs), Vec::<u32>::new());
        // PID reuse can create a cycle; it must terminate.
        assert_eq!(descendants(1, &[(2, 1), (1, 2)]), vec![2]);
    }

    #[test]
    fn sample_line() {
        let s = MemorySample {
            tabs: 10,
            live: 3,
            asleep: 2,
            suspended: 1,
            unloaded: 7,
            processes: 9,
            renderers: 4,
            working_set: 300 * 1_048_576,
            private: 150 * 1_048_576,
        };
        assert_eq!(
            s.line(5, "tick"),
            "5 tick: tabs=10 live=3 asleep=2 suspended=1 unloaded=7 processes=9 renderers=4 working_set_mb=300.0 private_mb=150.0"
        );
    }

    #[test]
    fn low_memory_picks_the_least_recently_used() {
        let now = 100 * MIN;
        let tabs = [
            bg(Stage::Awake, 80 * MIN, 0),
            bg(Stage::Suspended, 20 * MIN, 0),
            bg(Stage::LowMemory, 50 * MIN, 0),
            TabState { live: false, ..bg(Stage::Awake, 0, 0) },
        ];
        let p = pick_low_memory(&tabs, now);
        assert_eq!(p.index, Some(1), "the oldest live one; a tab without a view is never picked");
        assert_eq!(p.idle_ms, 80 * MIN);
        assert_eq!(p.skipped_total(), 0, "a tab without a view is not counted");
        assert_eq!(p.log_line(Some(7)), "low-memory: discard tab 7 (lru, idle 4800s); skipped 0");
        assert_eq!(pick_low_memory(&[], now), LowMemoryPick::default());
    }

    #[test]
    fn low_memory_skip_reasons() {
        let now = 100 * MIN;
        let old = bg(Stage::Awake, 0, 0);
        for (why, t) in [
            (Skip::Active, TabState { active: true, ..old }),
            (Skip::Pinned, TabState { pinned: true, ..old }),
            (Skip::Media, TabState { playing_audio: true, ..old }),
            (Skip::Capturing, TabState { capturing: true, ..old }),
            (Skip::Downloading, TabState { downloading: true, ..old }),
            (Skip::Inspected, TabState { inspecting: true, ..old }),
            (Skip::LastPrivate, TabState { private: true, last_live_private: true, ..old }),
            (Skip::Recent, bg(Stage::Awake, now - LOW_MEMORY_MIN_BACKGROUND_MS + 1, 0)),
        ] {
            assert_eq!(low_memory_skip(&t, now, LOW_MEMORY_MIN_BACKGROUND_MS), Some(why), "{why:?}");
            let p = pick_low_memory(&[t], now);
            assert_eq!((p.index, p.skipped.clone()), (None, vec![(why, 1)]), "{why:?}");
        }
        // Exactly the minimum in the background is enough.
        let edge = bg(Stage::Awake, now - LOW_MEMORY_MIN_BACKGROUND_MS, 0);
        assert_eq!(pick_low_memory(&[edge], now).index, Some(0));
    }

    #[test]
    fn low_memory_last_private_tab() {
        let now = 100 * MIN;
        let private = |last| TabState { private: true, last_live_private: last, ..bg(Stage::Awake, 0, 0) };
        assert_eq!(pick_low_memory(&[private(true)], now).index, None, "the private session stays");
        assert_eq!(pick_low_memory(&[private(false)], now).index, Some(0), "another private tab keeps it");
        // A normal tab used more recently goes before the last private one is even considered.
        let tabs = [private(true), bg(Stage::Awake, 50 * MIN, 0)];
        assert_eq!(pick_low_memory(&tabs, now).index, Some(1));
    }

    #[test]
    fn low_memory_order_and_summary() {
        let now = 100 * MIN;
        let tabs = [
            TabState { pinned: true, ..bg(Stage::Awake, 0, 0) },
            TabState { pinned: true, ..bg(Stage::Awake, 1, 0) },
            TabState { active: true, ..bg(Stage::Awake, 2, 0) },
            bg(Stage::Awake, 99 * MIN, 0),
            bg(Stage::Awake, 40 * MIN, 0),
            bg(Stage::Awake, 30 * MIN, 0),
        ];
        let p = pick_low_memory(&tabs, now);
        assert_eq!(p.index, Some(5), "pinned and active tabs are older but kept");
        assert_eq!(p.skipped, vec![(Skip::Active, 1), (Skip::Pinned, 2), (Skip::Recent, 1)]);
        assert_eq!(
            p.log_line(Some(12)),
            "low-memory: discard tab 12 (lru, idle 4200s); skipped 4 (active 1, pinned 2, recent 1)"
        );
        // The test switch scales the minimum: 5 s.
        let p = pick_low_memory_with(&tabs, now, 5_000);
        assert_eq!((p.index, p.skipped.len()), (Some(5), 2));
        let none = pick_low_memory(&tabs[..3], now);
        assert_eq!(none.log_line(None), "low-memory: nothing to discard; skipped 3 (active 1, pinned 2)");
    }

    #[test]
    fn low_memory_one_at_a_time_in_lru_order() {
        // One pick per check: the host unloads it (no view any more), the next check takes the
        // next least recently used tab, until only kept tabs are left.
        let now = 100 * MIN;
        let mut tabs = vec![
            bg(Stage::Awake, 60 * MIN, 0),
            bg(Stage::Awake, 10 * MIN, 0),
            TabState { active: true, ..bg(Stage::Awake, 0, 0) },
            bg(Stage::Suspended, 30 * MIN, 0),
        ];
        let mut order = Vec::new();
        while let Some(i) = pick_low_memory(&tabs, now).index {
            order.push(i);
            tabs[i].live = false;
        }
        assert_eq!(order, [1, 3, 0]);
        assert_eq!(pick_low_memory(&tabs, now).skipped, vec![(Skip::Active, 1)]);
    }

    #[test]
    fn commit_headroom() {
        const MB: u64 = 1_048_576;
        assert!(!commit_low(0, 0), "unknown");
        assert!(commit_low(511 * MB, 64_000 * MB), "below 512 MB");
        assert!(!commit_low(4_000 * MB, 64_000 * MB), "6 % and 4 GB");
        assert!(commit_low(3_000 * MB, 64_000 * MB), "below 5 %");
        assert!(!commit_low(600 * MB, 8_000 * MB), "7.5 % and over 512 MB");
    }

    #[test]
    fn unload_on_low_memory_is_on_by_default() {
        assert!(Settings::default().unload_on_low_memory);
        assert!(!Settings::from_json_lenient(r#"{"unloadOnLowMemory":false}"#).unload_on_low_memory);
        assert!(Settings::from_json_lenient(r#"{"theme":"dark"}"#).unload_on_low_memory, "old files: on");
    }

    #[test]
    fn wake() {
        assert!(!needs_wake(Stage::Awake));
        assert!(needs_wake(Stage::LowMemory));
        assert!(needs_wake(Stage::Suspended));
    }
}
