//! Background tab sleep (low memory, then suspend), optional discard, and
//! the `--mem-report` log. The decisions come from `core::memory::decide`.

use super::Browser;
use crate::ffi::memwatch::{Low, MemWatch};
use crate::ffi::procmem;
use crate::log::info;
use lb_core::memory::{
    decide, needs_wake, pick_low_memory_with, Action, MemorySample, Policy, Stage, TabState,
    LOW_MEMORY_MIN_BACKGROUND_MS,
};
use lb_core::storage::now_ms;
use lb_core::tabs::TabId;
use std::io::Write;

/// Timer: evaluate background tabs.
pub(super) const POWER_TIMER: usize = 7;
/// Timer: periodic `--mem-report` sample.
pub(super) const MEMREPORT_TIMER: usize = 8;
const MEMREPORT_INTERVAL_MS: u32 = 10_000;
/// 0.36.0: how often memory is checked when only the low-memory unload needs the timer.
const LOW_MEMORY_TICK_MS: u32 = 15_000;

thread_local! {
    /// Windows' low-memory notification (made on the first check; `None` if it failed).
    static MEM_WATCH: std::cell::OnceCell<Option<MemWatch>> = const { std::cell::OnceCell::new() };
    /// Memory was low at the last check.
    static LOW_EPISODE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// `--low-memory-test`: when low memory was last signalled.
    static LOW_TEST_LAST: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}

/// Command-line options that affect memory handling.
#[derive(Debug, Clone, Copy, Default)]
pub struct PowerOptions {
    /// Hidden `--sleep-test-seconds=N`: shrink the sleep/discard timers.
    pub sleep_test_seconds: Option<u64>,
    /// `--mem-report`: log the browser's memory to `memory-report.log`.
    pub mem_report: bool,
    /// 0.36.0, hidden `--bounce-test-seconds=N`: bounce-tracker grace, purge interval and timer
    /// in N seconds (`bounce.rs`).
    pub bounce_test_seconds: Option<u64>,
    /// 0.36.0, hidden `--low-memory-test=N`: low memory is signalled every N seconds and the
    /// 10-minute background minimum of the low-memory unload is N seconds.
    pub low_memory_test: Option<u64>,
}

impl PowerOptions {
    pub fn from_args(args: &[String]) -> PowerOptions {
        PowerOptions {
            sleep_test_seconds: args
                .iter()
                .find_map(|a| a.strip_prefix("--sleep-test-seconds=").and_then(|v| v.parse().ok())),
            mem_report: args.iter().any(|a| a == "--mem-report"),
            bounce_test_seconds: super::bounce::test_seconds_from_args(args),
            low_memory_test: args
                .iter()
                .find_map(|a| a.strip_prefix("--low-memory-test=").and_then(|v| v.parse().ok()))
                .filter(|n| *n > 0),
        }
    }
}

impl Browser {
    fn power_policy(&self) -> Policy {
        Policy::from_settings(&self.settings.borrow(), self.power.sleep_test_seconds)
    }

    /// (Re)starts the tab-power timer; called at startup and when the
    /// sleep/discard/low-memory settings change.
    pub(super) fn start_power_timer(&self) {
        let Some(w) = self.app() else { return };
        let p = self.power_policy();
        let timed = p.sleep_after.is_some() || p.discard_after.is_some();
        let low_memory = self.settings.borrow().unload_on_low_memory;
        let mut tick = if timed { Some(p.tick_ms()) } else { None };
        if low_memory {
            let lm = self.power.low_memory_test.map_or(LOW_MEMORY_TICK_MS, |n| (n.min(3600) * 1000).max(1_000) as u32);
            tick = Some(tick.map_or(lm, |t| t.min(lm)));
        }
        match tick {
            Some(t) => w.set_timer(POWER_TIMER, t),
            None => w.kill_timer(super::power::POWER_TIMER),
        }
        if self.power.mem_report {
            w.set_timer(MEMREPORT_TIMER, MEMREPORT_INTERVAL_MS);
        }
        if let Some(n) = self.power.sleep_test_seconds {
            info!("tab sleep test mode: {n} s scale (policy {p:?})");
        }
        if let Some(n) = self.power.low_memory_test {
            info!("low-memory test mode: low memory every {n} s, {n} s in the background before an unload");
        }
    }

    /// The facts about every live tab, for the memory decisions.
    fn tab_states(&self) -> Vec<(TabId, TabState)> {
        let keep_media = self.settings.borrow().keep_media_tabs_awake;
        // Shown tabs are exempt: the active tab of every visible (not minimized) window.
        let frames = self.all_frames();
        let shown = |w| frames.iter().any(|f| f.id == w && f.window.is_visible() && !f.window.is_minimized());
        let ws = self.ws.borrow();
        let views = self.views.borrow();
        let active = ws.visible_active_tabs(shown);
        let live_private = views.values().filter(|v| v.view.is_private()).count();
        ws.tabs()
            .filter_map(|(_, t)| {
                let v = views.get(&t.id)?;
                let state = TabState {
                    live: true,
                    active: active.contains(&t.id),
                    pinned: t.pinned,
                    // 0.20.1: also media that plays without sound unless the user turned that
                    // off.
                    playing_audio: v.audio.get() || (keep_media && v.media.get()),
                    // A call: the camera (or a screen share, the engine's video capture) or the
                    // microphone in use.
                    capturing: v.media_use.get() != (false, false),
                    downloading: v.downloads.get() > 0,
                    inspecting: v.devtools.get(),
                    private: t.private,
                    last_live_private: t.private && live_private == 1,
                    stage: v.stage.get(),
                    last_active: t.last_active,
                    stage_since: v.stage_since.get(),
                };
                Some((t.id, state))
            })
            .collect()
    }

    /// Applies the memory policy to every live background tab; then, when memory is low,
    /// unloads one tab (0.36.0).
    pub(super) fn power_tick(&self) {
        self.wake_shown();
        let now = now_ms();
        let policy = self.power_policy();
        let states = self.tab_states();
        let actions: Vec<(TabId, Action)> =
            states.iter().filter_map(|(id, state)| decide(&policy, state, now).map(|a| (*id, a))).collect();
        let discarded = actions.iter().any(|(_, a)| *a == Action::Discard);
        for (id, action) in actions {
            self.apply_power(id, action, now);
        }
        // One unload per tick: a timed one just freed memory too.
        if !discarded && self.settings.borrow().unload_on_low_memory {
            self.low_memory_check(&states, now);
        }
    }

    /// Is memory low now? `--low-memory-test=N` says yes every N seconds.
    fn memory_low(&self, now: i64) -> Option<String> {
        if let Some(n) = self.power.low_memory_test {
            let due = LOW_TEST_LAST.with(|l| {
                let due = now - l.get() >= (n.min(3600) * 1000) as i64;
                if due {
                    l.set(now);
                }
                due
            });
            return due.then(|| "test signal".to_string());
        }
        let low = MEM_WATCH.with(|w| w.get_or_init(MemWatch::new).as_ref().and_then(MemWatch::low))?;
        Some(match low {
            Low::Physical => "Windows reports low memory".to_string(),
            Low::Commit(avail, total) => {
                format!("commit headroom {} MB of {} MB", avail / 1_048_576, total / 1_048_576)
            }
        })
    }

    /// 0.36.0 (S3): while memory is low, the least recently used eligible tab is unloaded.
    fn low_memory_check(&self, states: &[(TabId, TabState)], now: i64) {
        let Some(why) = self.memory_low(now) else {
            if LOW_EPISODE.with(|e| e.replace(false)) && self.power.low_memory_test.is_none() {
                info!("low-memory: memory is fine again");
            }
            return;
        };
        let first = !LOW_EPISODE.with(|e| e.replace(true));
        if first {
            info!("low-memory: {why}");
        }
        let min_ms = self.power.low_memory_test.map_or(LOW_MEMORY_MIN_BACKGROUND_MS, |n| (n.min(3600) * 1000) as i64);
        let tabs: Vec<TabState> = states.iter().map(|(_, s)| *s).collect();
        let pick = pick_low_memory_with(&tabs, now, min_ms);
        match pick.index.map(|i| states[i].0) {
            Some(id) => {
                info!("{}", pick.log_line(Some(id)));
                self.apply_power(id, Action::Discard, now);
            }
            // Said once per low-memory episode (the check runs every tick).
            None if first || self.power.low_memory_test.is_some() => info!("{}", pick.log_line(None)),
            None => {}
        }
    }

    fn apply_power(&self, id: TabId, action: Action, now: i64) {
        let Some(c) = self.tab_view(id) else { return };
        match action {
            Action::SetLowMemory => {
                c.set_memory_low(true);
                self.set_stage(id, Stage::LowMemory, now);
                self.with_tab(id, |m, t| m.set_asleep(t, true));
                self.send_tab_update(id);
                info!("tab {id}: low memory");
            }
            Action::Suspend => {
                // The second stage does not freeze the page: in CEF 156 a
                // windowed browser never repaints after an unfreeze
                // (Page.setWebLifecycleState). It collects garbage again; the
                // engine throttles the hidden page meanwhile (since 0.10.0:
                // background tabs are hidden from it, see view.rs set_visible).
                c.set_memory_low(true);
                self.set_stage(id, Stage::Suspended, now);
                info!("tab {id}: asleep (second stage)");
                self.mem_report_line("suspend");
            }
            Action::Discard => {
                info!("tab {id}: discarded");
                let ops = match self.window_of(id) {
                    Some(win) => {
                        self.ws.borrow_mut().update(win, |m| ((), m.unload(id))).map(|(_, o)| o).unwrap_or_default()
                    }
                    None => Vec::new(),
                };
                self.apply(ops);
                self.mem_report_line("discard");
            }
        }
    }

    fn set_stage(&self, id: TabId, stage: Stage, now: i64) {
        if let Some(v) = self.views.borrow().get(&id) {
            v.stage.set(stage);
            v.stage_since.set(now);
        }
    }

    /// Activation: back to normal memory and resumed. 0.32.0: the strip's asleep mark goes too.
    pub(super) fn wake_tab(&self, id: TabId) {
        let Some((c, stage)) = self.views.borrow().get(&id).map(|v| (v.view.clone(), v.stage.get())) else {
            return;
        };
        if needs_wake(stage) {
            c.set_memory_low(false);
            self.set_stage(id, Stage::Awake, now_ms());
            info!("tab {id}: woken ({stage:?})");
        }
        let marked = self.ws.borrow().tabs().any(|(_, t)| t.id == id && t.asleep);
        if marked {
            self.with_tab(id, |m, t| m.set_asleep(t, false));
            self.send_tab_update(id);
        }
    }

    /// 0.32.0: the active tab of every shown window is awake. The power timer reaches the
    /// active tab of a minimized window; it woke only on a tab switch, so it stayed in low
    /// memory (and looked asleep) after the window came back.
    pub(super) fn wake_shown(&self) {
        let frames = self.all_frames();
        let shown = |w| frames.iter().any(|f| f.id == w && f.window.is_visible() && !f.window.is_minimized());
        let active = self.ws.borrow().visible_active_tabs(shown);
        for id in active {
            self.wake_tab(id);
        }
    }

    // ------------------------------------------------------------ --mem-report

    fn memory_sample(&self) -> MemorySample {
        let procs = procmem::browser_tree();
        let renderers = procs.iter().filter(|p| p.kind == procmem::Kind::Renderer).count();
        let tabs = self.ws.borrow().tabs().count();
        let views = self.views.borrow();
        let stages: Vec<Stage> = views.values().map(|v| v.stage.get()).collect();
        MemorySample {
            tabs,
            live: views.len(),
            asleep: stages.iter().filter(|s| **s != Stage::Awake).count(),
            suspended: stages.iter().filter(|s| **s == Stage::Suspended).count(),
            unloaded: tabs.saturating_sub(views.len()),
            processes: procs.len(),
            renderers,
            working_set: procs.iter().map(|p| p.working_set).sum(),
            private: procs.iter().map(|p| p.private).sum(),
        }
    }

    /// Appends a sample to `memory-report.log` (only with `--mem-report`).
    pub(super) fn mem_report_line(&self, label: &str) {
        if !self.power.mem_report {
            return;
        }
        let line = self.memory_sample().line(now_ms(), label);
        let path = self.dirs.root().join("memory-report.log");
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{line}");
        }
    }
}
