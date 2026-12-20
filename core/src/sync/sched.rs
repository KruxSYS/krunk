//! When the background sync runs (S7, 0.38.0). A pure schedule the app asks on each tick, so
//! the rules can be tested: one run at a time (the caller holds `running`), a run never follows
//! a failure sooner than a minute (then 2, 4, 8, 15 minutes, [`Backoff`]), a clean run that asks
//! for another one gets at most [`MAX_FOLLOW_UPS`] in a row, and a local change triggers one run
//! (not one per tick while it stays unsynced).
//!
//! 0.37.0 re-armed "now" after every run with a passwords conflict or a reconcile, and counted a
//! vault change that a run could not clear as due on every tick.

use super::api::Backoff;

/// The first run after start.
pub const START_DELAY_MS: i64 = 60_000;
/// The regular pace.
pub const EVERY_MS: i64 = 5 * 60_000;
/// A local change is sent this long after it was made.
pub const AFTER_CHANGE_MS: i64 = 30_000;
/// Immediate follow-up runs in a row (a first passwords pull, a conflict, a reconcile).
pub const MAX_FOLLOW_UPS: u32 = 3;
/// A clock this far behind the last run's start went back.
const CLOCK_SLACK_MS: i64 = 60_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Schedule {
    /// The next regular run (ms).
    pub next_run_ms: i64,
    /// No run before this (after a failure), unless the user asks.
    pub wait_until_ms: i64,
    pub backoff: Backoff,
    /// When the last run started (local changes made before it were in it).
    pub last_start_ms: i64,
    /// The vault generation the last run saw (a dirty vault counts once per write).
    pub last_vault_gen: Option<u64>,
    follow_ups: u32,
}

impl Schedule {
    /// Sync is on at start: the first run a minute later.
    pub fn started(&mut self, now_ms: i64) {
        self.next_run_ms = now_ms + START_DELAY_MS;
    }

    /// Run as soon as possible (keys just arrived, a setting changed, "Sync now"): also skips a
    /// back-off wait.
    pub fn asap(&mut self, now_ms: i64) {
        self.next_run_ms = now_ms;
        self.wait_until_ms = 0;
    }

    /// Whether a run is due. `changed_at`: the oldest local change queued since the last run
    /// started; `vault_dirty`: the vault's generation while it has unsynced logins.
    pub fn due(&self, now_ms: i64, changed_at: Option<i64>, vault_dirty: Option<u64>) -> bool {
        // The clock went back (a correction, a time zone fix): the times kept are in the future
        // and would hold everything for hours.
        if now_ms + CLOCK_SLACK_MS < self.last_start_ms {
            return true;
        }
        if now_ms < self.wait_until_ms {
            return false;
        }
        now_ms >= self.next_run_ms
            || changed_at.is_some_and(|t| t >= self.last_start_ms && now_ms - t >= AFTER_CHANGE_MS)
            || vault_dirty.is_some_and(|g| self.last_vault_gen != Some(g))
    }

    /// A run starts.
    pub fn run_started(&mut self, now_ms: i64, vault_gen: Option<u64>) {
        self.last_start_ms = now_ms;
        self.last_vault_gen = vault_gen;
        self.next_run_ms = now_ms + EVERY_MS;
    }

    /// A run went through; `again`: it asks for another one at once.
    pub fn succeeded(&mut self, now_ms: i64, again: bool) {
        self.backoff.reset();
        self.wait_until_ms = 0;
        if again && self.follow_ups < MAX_FOLLOW_UPS {
            self.follow_ups += 1;
            self.next_run_ms = now_ms;
        } else {
            self.follow_ups = 0;
        }
    }

    /// A run failed with a retryable error: the wait (≥ a minute) before the next one. `hint`:
    /// a server's `Retry-After`, if longer than the back-off.
    pub fn failed(&mut self, now_ms: i64, hint_ms: Option<i64>) -> i64 {
        self.follow_ups = 0;
        let ms = self.backoff.fail().max(hint_ms.unwrap_or(0)).clamp(Backoff::MIN_MS, Backoff::MAX_MS);
        self.wait_until_ms = now_ms + ms;
        self.next_run_ms = now_ms + ms;
        ms
    }

    /// A failure that waits for the user (signed out, an alarm): the regular pace only.
    pub fn stopped(&mut self, now_ms: i64) {
        self.follow_ups = 0;
        self.next_run_ms = now_ms + EVERY_MS;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 0.38.0 busy-loop check: with the server failing every time, ticking every 30 s for
    /// an hour starts few runs, never two within a minute, and the gaps grow to 15 minutes.
    #[test]
    fn an_error_never_triggers_an_immediate_rerun() {
        let mut s = Schedule::default();
        let t0 = 1_000_000;
        s.started(t0);
        let mut starts = Vec::new();
        let mut t = t0;
        while t < t0 + 3_600_000 {
            // A local change stays queued and the vault stays dirty: they must not bypass it.
            if s.due(t, Some(t0), Some(7)) {
                s.run_started(t, Some(7));
                starts.push(t);
                let wait = s.failed(t, None);
                assert!(wait >= 60_000);
            }
            t += 30_000;
        }
        let gaps: Vec<i64> = starts.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps.iter().all(|g| *g >= 60_000), "{gaps:?}");
        assert!(gaps.windows(2).all(|w| w[1] >= w[0]), "gaps grow: {gaps:?}");
        assert_eq!(*gaps.last().unwrap(), 900_000, "capped at 15 minutes: {gaps:?}");
        assert!(starts.len() <= 9, "{} runs in an hour", starts.len());
    }

    #[test]
    fn a_run_that_asks_again_gets_a_few_follow_ups_then_the_regular_pace() {
        let mut s = Schedule::default();
        let mut t = 1_000_000;
        s.asap(t);
        let mut runs = 0;
        for _ in 0..100 {
            if s.due(t, None, None) {
                s.run_started(t, None);
                runs += 1;
                s.succeeded(t, true); // e.g. a passwords conflict every time
            }
            t += 30_000;
        }
        // 1 + 3 follow-ups, then one every 5 minutes (each with its follow-ups again).
        let minutes = 100 * 30 / 60;
        assert!(runs <= 4 + (minutes / 5) * 4, "{runs}");
        assert!(runs >= 4);
    }

    #[test]
    fn a_change_or_a_dirty_vault_triggers_one_run_not_one_per_tick() {
        let mut s = Schedule::default();
        let t0 = 1_000_000;
        s.started(t0);
        s.run_started(t0, Some(3));
        s.succeeded(t0, false);
        // The vault was written (gen 4) and a bookmark changed after the run.
        let t = t0 + 40_000;
        assert!(s.due(t, Some(t0 + 5_000), None), "a change 35 s old");
        assert!(!s.due(t, Some(t0 + 20_000), None), "a change 20 s old waits");
        assert!(s.due(t, None, Some(4)), "the vault changed since");
        s.run_started(t, Some(4));
        s.succeeded(t, false);
        // The run could not clear either (passwords off, a record left): not due again.
        assert!(!s.due(t + 30_000, Some(t0 + 5_000), Some(4)));
        assert!(!s.due(t + 60_000, Some(t0 + 5_000), Some(4)));
        assert!(s.due(t + EVERY_MS, None, None), "the regular pace still runs");
    }

    #[test]
    fn a_clock_that_goes_back_does_not_hold_sync_for_hours() {
        let mut s = Schedule::default();
        let t = 1_000_000_000;
        s.run_started(t, None);
        s.failed(t, None);
        // Seen on the test VM (0.38.0): the clock went back 8 hours.
        let back = t - 8 * 3_600_000;
        assert!(s.due(back, None, None));
        s.run_started(back, None);
        s.succeeded(back, false);
        assert!(!s.due(back + 30_000, None, None), "then the regular pace from the new time");
        assert!(s.due(back + EVERY_MS, None, None));
    }

    #[test]
    fn sync_now_skips_the_back_off() {
        let mut s = Schedule::default();
        let t = 1_000_000;
        s.run_started(t, None);
        s.failed(t, Some(600_000));
        assert!(!s.due(t + 60_000, None, None));
        s.asap(t + 60_000);
        assert!(s.due(t + 60_000, None, None));
    }
}
