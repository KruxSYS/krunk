//! Browsing history: recording visits, search and deletion.

use crate::pages;
use crate::storage::{like_pattern, DbResult, Store};
use rusqlite::{params, params_from_iter, OptionalExtension};
use serde::Serialize;

/// One visit as listed on the history page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    /// Visit id (used for deletion).
    pub id: i64,
    pub url: String,
    pub title: String,
    /// Unix ms of this visit.
    pub ts: i64,
    /// Total visits to this URL.
    pub visit_count: i64,
    /// The device the visit was made on (0.23.0): `Some("")` this device, `Some(id)` another
    /// synced device, `None` unknown (synced before devices were recorded).
    pub device: Option<String>,
}

/// Schema v11 (Windows 0.23.0 / Android 0.8.0): the device of each visit, and the other devices'
/// visits deleted here (so the next record from that device doesn't bring them back).
///
/// `visits.device`: `''` = this device (also after a sync re-join under a new id), a sync device
/// id = that device, `'#<short>'` = a device known only by its short id until the engine
/// resolves it, `NULL` = unknown (synced before 0.23.0).
/// Pages the address bar matches typed text against (most visited first).
const SUGGEST_SCAN: u32 = 5000;

pub(crate) const SCHEMA_V12: &str = "
CREATE INDEX IF NOT EXISTS urls_rank ON urls(visit_count DESC, last_visit DESC);
CREATE INDEX IF NOT EXISTS urls_url_rank ON urls(url, visit_count, last_visit);
";

/// Schema v13 (Windows 0.35.0 / Android 0.17.0): how each visit was made and whether it was
/// "interesting" (long enough in front), each page's frecency (see `crate::frecency`), and
/// what the user picked in the address bar for what they typed (input history). All of it
/// stays on this device: the sync triggers watch only visit inserts and deletes and title
/// changes, so none of these columns reaches a sync record.
pub(crate) const SCHEMA_V13: &str = "
ALTER TABLE visits ADD COLUMN vtype INTEGER NOT NULL DEFAULT 0;
ALTER TABLE visits ADD COLUMN interesting INTEGER NOT NULL DEFAULT 0;
ALTER TABLE urls ADD COLUMN frecency REAL NOT NULL DEFAULT 0;
CREATE INDEX urls_frecency ON urls(frecency DESC);
CREATE INDEX urls_url_frec ON urls(url, frecency);
CREATE TABLE input_history (
    input  TEXT NOT NULL,
    url_id INTEGER NOT NULL REFERENCES urls(id) ON DELETE CASCADE,
    uses   REAL NOT NULL,
    last   INTEGER NOT NULL,
    PRIMARY KEY (input, url_id)
) WITHOUT ROWID;
CREATE INDEX input_history_url ON input_history(url_id);
";

/// The longest typed text kept in the input history.
pub const INPUT_MAX_CHARS: usize = 64;

/// Recomputes the stored frecency of the given URL rows from their visits.
pub(crate) fn recompute_frecency(conn: &rusqlite::Connection, url_ids: &[i64]) -> DbResult<()> {
    let mut visits =
        conn.prepare_cached("SELECT ts, vtype, interesting FROM visits WHERE url_id = ?1 ORDER BY ts DESC LIMIT ?2")?;
    let mut count = conn.prepare_cached("SELECT visit_count FROM urls WHERE id = ?1")?;
    let mut set = conn.prepare_cached("UPDATE urls SET frecency = ?2 WHERE id = ?1")?;
    for id in url_ids {
        let samples: Vec<crate::frecency::Sample> = visits
            .query_map(params![id, crate::frecency::PAGE_SAMPLES], |r| {
                Ok(crate::frecency::Sample {
                    ts: r.get(0)?,
                    vtype: crate::frecency::VisitType::from_code(r.get(1)?),
                    interesting: r.get::<_, i64>(2)? != 0,
                })
            })?
            .collect::<DbResult<_>>()?;
        let Some(n) = count.query_row([id], |r| r.get::<_, i64>(0)).optional()? else { continue };
        set.execute(params![id, crate::frecency::page_frecency(&samples, n)])?;
    }
    Ok(())
}

/// Computes every page's frecency in one pass over the visits (the v13 migration, and tools).
pub(crate) fn recompute_all_frecency(conn: &rusqlite::Connection) -> DbResult<usize> {
    use crate::frecency::{page_frecency, Sample, VisitType, PAGE_SAMPLES};
    let counts: std::collections::HashMap<i64, i64> = {
        let mut st = conn.prepare("SELECT id, visit_count FROM urls")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<DbResult<_>>()?
    };
    let mut scores: Vec<(i64, f64)> = Vec::with_capacity(counts.len());
    {
        let mut st = conn.prepare("SELECT url_id, ts, vtype, interesting FROM visits ORDER BY url_id, ts DESC")?;
        let mut rows = st.query([])?;
        let mut current: Option<i64> = None;
        let mut samples: Vec<Sample> = Vec::new();
        let flush = |id: i64, samples: &mut Vec<Sample>, scores: &mut Vec<(i64, f64)>| {
            let n = counts.get(&id).copied().unwrap_or(samples.len() as i64);
            scores.push((id, page_frecency(samples, n)));
            samples.clear();
        };
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            if current != Some(id) {
                if let Some(prev) = current {
                    flush(prev, &mut samples, &mut scores);
                }
                current = Some(id);
            }
            if samples.len() < PAGE_SAMPLES as usize {
                samples.push(Sample {
                    ts: r.get(1)?,
                    vtype: VisitType::from_code(r.get(2)?),
                    interesting: r.get::<_, i64>(3)? != 0,
                });
            }
        }
        if let Some(prev) = current {
            flush(prev, &mut samples, &mut scores);
        }
    }
    let mut set = conn.prepare_cached("UPDATE urls SET frecency = ?2 WHERE id = ?1")?;
    for (id, f) in &scores {
        set.execute(params![id, f])?;
    }
    Ok(scores.len())
}

/// The typed text as the input history keeps it.
pub fn input_key(typed: &str) -> String {
    typed.trim().to_lowercase().chars().take(INPUT_MAX_CHARS).collect()
}

pub(crate) const SCHEMA_V11: &str = "
ALTER TABLE visits ADD COLUMN device TEXT DEFAULT '';
CREATE INDEX visits_device_ts ON visits(device, ts);
CREATE TABLE history_hidden (
    nk     TEXT NOT NULL,
    device TEXT NOT NULL,
    ts     INTEGER NOT NULL,
    PRIMARY KEY (nk, device, ts)
) WITHOUT ROWID;
";

/// A deleted visit of this device queues its page, so the change reaches the other devices.
pub(crate) const SCHEMA_V11_TRIGGERS: &str = "
CREATE TRIGGER sync_q_visits_del AFTER DELETE ON visits WHEN OLD.device = '' AND @TRACK
BEGIN INSERT INTO sync_queue SELECT 'history', u.url, @NOW FROM urls u WHERE u.id = OLD.url_id
      AND NOT EXISTS (SELECT 1 FROM sync_queue q WHERE q.collection = 'history' AND q.natural_key = u.url); END;
";

/// Existing visits: a profile that never synced history made every one of them here; on one
/// that did, local and synced visits can't be told apart any more, so they are "unknown" until
/// an upgraded device claims its own.
pub(crate) fn upgrade_v11(tx: &rusqlite::Transaction<'_>) -> DbResult<()> {
    tx.execute(
        "UPDATE visits SET device = NULL WHERE EXISTS (SELECT 1 FROM sync_items WHERE collection = 'history')",
        [],
    )?;
    Ok(())
}

/// Which visits a history view, a search or a clear covers (0.23.0).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HistoryFilter {
    #[default]
    All,
    ThisDevice,
    /// Visits whose device isn't known.
    Unknown,
    /// Another device, by its sync device id.
    Device(String),
}

impl HistoryFilter {
    /// `""`/`"all"`, `"this"`, `"unknown"`, else a device id.
    pub fn parse(s: &str) -> HistoryFilter {
        match s {
            "" | "all" => HistoryFilter::All,
            "this" => HistoryFilter::ThisDevice,
            "unknown" => HistoryFilter::Unknown,
            id => HistoryFilter::Device(id.to_string()),
        }
    }

    pub fn key(&self) -> &str {
        match self {
            HistoryFilter::All => "all",
            HistoryFilter::ThisDevice => "this",
            HistoryFilter::Unknown => "unknown",
            HistoryFilter::Device(id) => id,
        }
    }

    /// The SQL parameters of [`FILTER_SQL`]: kind and device id.
    fn params(&self) -> (&'static str, &str) {
        match self {
            HistoryFilter::All => ("all", ""),
            HistoryFilter::ThisDevice => ("this", ""),
            HistoryFilter::Unknown => ("unknown", ""),
            HistoryFilter::Device(id) => ("dev", id.as_str()),
        }
    }
}

/// The filter as SQL on `visits v`, with `?{K}` the kind and `?{D}` the device id.
fn filter_sql(k: usize, d: usize) -> String {
    format!(
        "(?{k} = 'all' OR (?{k} = 'this' AND v.device = '') \
         OR (?{k} = 'unknown' AND (v.device IS NULL OR v.device LIKE '#%')) OR (?{k} = 'dev' AND v.device = ?{d}))"
    )
}

/// A visit's stored device as the API reports it (`'#short'` not resolved yet = unknown).
fn device_out(d: Option<String>) -> Option<String> {
    d.filter(|d| !d.starts_with('#'))
}

/// A device that has visits in the history (the history page's filter).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryDevice {
    /// `"this"`, `"unknown"` or a sync device id (a [`HistoryFilter`] key).
    pub key: String,
    /// The device's name from sync (`None` for this device, unknown, or a device without one).
    pub name: Option<String>,
    pub visits: i64,
}

/// Only real web pages go into history (no built-in pages, data:, about:).
pub fn should_record(url: &str) -> bool {
    (url.starts_with("http://") || url.starts_with("https://"))
        && !pages::is_pages_origin(url)
        && !pages::is_shell_origin(url)
        && url.len() <= 8192
}

/// The URL to store for a completed top-level navigation, or `None` if it
/// must not be recorded (private tab, built-in page, non-web URL). Tracking
/// parameters are stripped first.
pub fn visit_url(url: &str, private: bool) -> Option<String> {
    if private || !should_record(url) {
        return None;
    }
    let url = crate::urlclean::strip_credentials(url);
    Some(crate::urlclean::strip_tracking_params(&url).unwrap_or(url))
}

impl Store {
    /// Records a navigation to `url` at `ts`. Returns the visit id, or `None`
    /// if the URL is not recorded at all.
    pub fn record_visit(&self, url: &str, title: &str, ts: i64) -> DbResult<Option<i64>> {
        self.record_visit_as(url, title, ts, crate::frecency::VisitType::Link)
    }

    /// [`Store::record_visit`] with how the user got there (0.35.0: weighs the page's
    /// frecency, see `crate::frecency`).
    pub fn record_visit_as(
        &self,
        url: &str,
        title: &str,
        ts: i64,
        vtype: crate::frecency::VisitType,
    ) -> DbResult<Option<i64>> {
        if !should_record(url) {
            return Ok(None);
        }
        // Atomic (F-66): the URL row and its visit land together or not at all.
        crate::storage::atomic(&self.conn, |tx| {
            tx.execute(
                "INSERT INTO urls(url, title, visit_count, last_visit) VALUES (?1, ?2, 1, ?3)
             ON CONFLICT(url) DO UPDATE SET
                visit_count = visit_count + 1,
                last_visit = max(last_visit, excluded.last_visit),
                title = CASE WHEN excluded.title <> '' THEN excluded.title ELSE title END",
                params![url, title, ts],
            )?;
            let url_id: i64 = tx.query_row("SELECT id FROM urls WHERE url = ?1", [url], |r| r.get(0))?;
            // As in Firefox, a visit to a bookmarked page weighs like one from a bookmark.
            let vtype = if vtype == crate::frecency::VisitType::Link
                && tx.query_row("SELECT EXISTS (SELECT 1 FROM bookmarks WHERE url = ?1)", [url], |r| {
                    r.get::<_, bool>(0)
                })? {
                crate::frecency::VisitType::Bookmark
            } else {
                vtype
            };
            tx.execute(
                "INSERT INTO visits(url_id, ts, device, vtype) VALUES (?1, ?2, '', ?3)",
                params![url_id, ts, vtype.code()],
            )?;
            let visit = tx.last_insert_rowid();
            recompute_frecency(tx, &[url_id])?;
            Ok(Some(visit))
        })
    }

    /// The visit `visit_id` kept the page in front long enough to count as interesting
    /// (0.35.0): its weight rises and the page's frecency is recomputed. Nothing if it is gone.
    pub fn mark_visit_interesting(&self, visit_id: i64) -> DbResult<()> {
        crate::storage::atomic(&self.conn, |tx| {
            let url_id: Option<i64> = tx
                .query_row("SELECT url_id FROM visits WHERE id = ?1 AND interesting = 0", [visit_id], |r| r.get(0))
                .optional()?;
            if let Some(url_id) = url_id {
                tx.execute("UPDATE visits SET interesting = 1 WHERE id = ?1", [visit_id])?;
                recompute_frecency(tx, &[url_id])?;
            }
            Ok(())
        })
    }

    /// Marks the newest visit to `url` as a redirect (a page that only passed the user on).
    pub fn mark_last_visit_redirect(&self, url: &str) -> DbResult<()> {
        self.mark_hop_visit_redirect(url, i64::MIN).map(|_| ())
    }

    /// 0.36.2 (C1): a bounce hop. This device's newest visit to `url` made at or after
    /// `since_ms` (the hop's own visit, not an older one) becomes a redirect visit (weight 20),
    /// and only that page's frecency is recomputed. Returns the type the visit had (so a typed or
    /// bookmark intent can go on to the destination), or `None` when there is no such visit (a
    /// server redirect's address never loads and has none; nothing is invented for it). Visit
    /// types stay local: `vtype` changes fire no sync trigger.
    pub fn mark_hop_visit_redirect(&self, url: &str, since_ms: i64) -> DbResult<Option<crate::frecency::VisitType>> {
        crate::storage::atomic(&self.conn, |tx| {
            let row: Option<(i64, i64, i64)> = tx
                .query_row(
                    "SELECT v.id, v.url_id, v.vtype FROM visits v JOIN urls u ON u.id = v.url_id
                     WHERE u.url = ?1 AND v.device = '' AND v.ts >= ?2 ORDER BY v.ts DESC LIMIT 1",
                    params![url, since_ms],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((visit, url_id, vtype)) = row else { return Ok(None) };
            let redirect = crate::frecency::VisitType::Redirect.code();
            if vtype != redirect {
                tx.execute("UPDATE visits SET vtype = ?2 WHERE id = ?1", params![visit, redirect])?;
                recompute_frecency(tx, &[url_id])?;
            }
            Ok(Some(crate::frecency::VisitType::from_code(vtype)))
        })
    }

    /// Recomputes every page's frecency (after a bulk import or for tests).
    pub fn recompute_all_frecency(&self) -> DbResult<usize> {
        crate::storage::atomic(&self.conn, recompute_all_frecency)
    }

    /// The stored frecency of `url` (0.0 when it is not in the history).
    pub fn frecency_of(&self, url: &str) -> DbResult<f64> {
        Ok(self
            .conn
            .query_row("SELECT frecency FROM urls WHERE url = ?1", [url], |r| r.get(0))
            .optional()?
            .unwrap_or(0.0))
    }

    // ----- input history (0.35.0) -----

    /// The user picked `url` in the address bar after typing `typed`: that pick ranks first
    /// the next time. Earlier picks for the same text fade (×0.9) so a new habit wins soon.
    pub fn record_input_pick(&self, typed: &str, url: &str, now: i64) -> DbResult<()> {
        let key = input_key(typed);
        if key.is_empty() {
            return Ok(());
        }
        crate::storage::atomic(&self.conn, |tx| {
            let Some(url_id) =
                tx.query_row("SELECT id FROM urls WHERE url = ?1", [url], |r| r.get::<_, i64>(0)).optional()?
            else {
                return Ok(());
            };
            tx.execute(
                "UPDATE input_history SET uses = uses * 0.9 WHERE input = ?1 AND url_id <> ?2",
                params![key, url_id],
            )?;
            tx.execute(
                "INSERT INTO input_history(input, url_id, uses, last) VALUES (?1, ?2, 1, ?3)
                 ON CONFLICT(input, url_id) DO UPDATE SET uses = uses + 1, last = excluded.last",
                params![key, url_id, now],
            )?;
            Ok(())
        })
    }

    /// Pages the user picked before for text that starts with `typed` (best first): `(url, title)`.
    pub fn input_history_matches(&self, typed: &str, limit: u32) -> DbResult<Vec<(String, String)>> {
        let key = input_key(typed);
        if key.is_empty() {
            return Ok(Vec::new());
        }
        let hi = format!("{key}\u{10FFFF}");
        let mut st = self.conn.prepare_cached(
            "SELECT u.url, u.title FROM input_history i JOIN urls u ON u.id = i.url_id
             WHERE i.input >= ?1 AND i.input < ?2
             GROUP BY i.url_id ORDER BY max(i.uses) DESC, max(i.last) DESC LIMIT ?3",
        )?;
        let rows = st.query_map(params![key, hi, limit], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect()
    }

    /// Updates the title once the page has reported it.
    pub fn set_title(&self, url: &str, title: &str) -> DbResult<()> {
        if !title.is_empty() {
            self.conn.execute("UPDATE urls SET title = ?2 WHERE url = ?1", params![url, title])?;
        }
        Ok(())
    }

    /// Several pages' titles in one transaction (0.10.0: the browser collects title changes and
    /// writes them every few seconds on a worker).
    pub fn set_titles(&mut self, titles: &[(String, String)]) -> DbResult<()> {
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached("UPDATE urls SET title = ?2 WHERE url = ?1")?;
            for (url, title) in titles.iter().filter(|(_, t)| !t.is_empty()) {
                stmt.execute(params![url, title])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Visits matching `text` in URL or title, newest first. `before` pages
    /// through results (exclusive upper bound on the timestamp).
    pub fn query_history(&self, text: &str, before: Option<i64>, limit: u32) -> DbResult<Vec<HistoryEntry>> {
        self.query_history_in(text, before, limit, &HistoryFilter::All)
    }

    /// [`Store::query_history`] inside a device filter (0.23.0).
    pub fn query_history_in(
        &self,
        text: &str,
        before: Option<i64>,
        limit: u32,
        filter: &HistoryFilter,
    ) -> DbResult<Vec<HistoryEntry>> {
        let limit = limit.clamp(1, 1000);
        let before = before.unwrap_or(i64::MAX);
        let pattern = like_pattern(text.trim());
        let (k, d) = filter.params();
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT v.id, u.url, u.title, v.ts, u.visit_count, v.device
             FROM visits v JOIN urls u ON u.id = v.url_id
             WHERE v.ts < ?1 AND (u.url LIKE ?2 ESCAPE '\\' OR u.title LIKE ?2 ESCAPE '\\') AND {}
             ORDER BY v.ts DESC, v.id DESC LIMIT ?3",
            filter_sql(4, 5)
        ))?;
        let rows = stmt.query_map(params![before, pattern, limit, k, d], entry)?;
        rows.collect()
    }

    /// A page of visits matching `text` in URL or title, newest first, strictly after the cursor
    /// `before` = (timestamp, visit id) of the last row of the page before (Krunk for Android
    /// 0.4.0). Unlike [`Store::query_history`], whose cursor is the timestamp alone, visits that
    /// share a millisecond are neither skipped nor repeated across pages.
    pub fn query_history_page(
        &self,
        text: &str,
        before: Option<(i64, i64)>,
        limit: u32,
    ) -> DbResult<Vec<HistoryEntry>> {
        self.query_history_page_in(text, before, limit, &HistoryFilter::All)
    }

    /// [`Store::query_history_page`] inside a device filter (Android 0.8.0).
    pub fn query_history_page_in(
        &self,
        text: &str,
        before: Option<(i64, i64)>,
        limit: u32,
        filter: &HistoryFilter,
    ) -> DbResult<Vec<HistoryEntry>> {
        let limit = limit.clamp(1, 1000);
        let (ts, id) = before.unwrap_or((i64::MAX, i64::MAX));
        let pattern = like_pattern(text.trim());
        let (k, d) = filter.params();
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT v.id, u.url, u.title, v.ts, u.visit_count, v.device
             FROM visits v JOIN urls u ON u.id = v.url_id
             WHERE (v.ts < ?1 OR (v.ts = ?1 AND v.id < ?2))
               AND (u.url LIKE ?3 ESCAPE '\\' OR u.title LIKE ?3 ESCAPE '\\') AND {}
             ORDER BY v.ts DESC, v.id DESC LIMIT ?4",
            filter_sql(5, 6)
        ))?;
        let rows = stmt.query_map(params![ts, id, pattern, limit, k, d], entry)?;
        rows.collect()
    }

    /// The devices with visits here, this device first, then by name; unknown last (0.23.0).
    pub fn history_devices(&self) -> DbResult<Vec<HistoryDevice>> {
        let names = crate::sync::coll::device_names(&self.conn)?;
        let mut st = self.conn.prepare(
            "SELECT CASE WHEN device = '' THEN 'this' WHEN device IS NULL OR device LIKE '#%' THEN 'unknown'
                    ELSE device END AS k, count(*) FROM visits GROUP BY k",
        )?;
        let mut out: Vec<HistoryDevice> = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<DbResult<Vec<_>>>()?
            .into_iter()
            .map(|(key, visits)| HistoryDevice { name: names.get(&key).cloned(), key, visits })
            .collect();
        let rank = |d: &HistoryDevice| match d.key.as_str() {
            "this" => 0,
            "unknown" => 2,
            _ => 1,
        };
        out.sort_by(|a, b| {
            rank(a).cmp(&rank(b)).then_with(|| {
                a.name.as_deref().unwrap_or("").to_lowercase().cmp(&b.name.as_deref().unwrap_or("").to_lowercase())
            })
        });
        Ok(out)
    }

    /// Deletes individual visits. This device's are deleted on the other devices too; another
    /// device's only here (they stay hidden when that device's record comes again).
    pub fn delete_visits(&mut self, ids: &[i64]) -> DbResult<usize> {
        let tx = self.conn.transaction()?;
        let rows = {
            let mut st = tx.prepare_cached(
                "SELECT v.id, v.url_id, u.url, v.device, v.ts FROM visits v JOIN urls u ON u.id = v.url_id WHERE v.id = ?1",
            )?;
            let mut rows = Vec::new();
            for id in ids {
                if let Some(r) = st.query_row([id], visit_row).optional()? {
                    rows.push(r);
                }
            }
            rows
        };
        let n = delete_rows(&tx, &rows, false)?;
        tx.commit()?;
        Ok(n)
    }

    /// Deletes every visit to `url` and the URL itself.
    pub fn delete_url(&self, url: &str) -> DbResult<()> {
        self.conn.execute("DELETE FROM urls WHERE url = ?1", [url])?;
        Ok(())
    }

    /// Deletes visits with `from <= ts < to`.
    pub fn delete_history_range(&mut self, from: i64, to: i64) -> DbResult<usize> {
        let tx = self.conn.transaction()?;
        let n = tx.execute("DELETE FROM visits WHERE ts >= ?1 AND ts < ?2", params![from, to])?;
        recount(&tx)?;
        // 0.35.0: what was picked in the address bar in that time goes too.
        tx.execute("DELETE FROM input_history WHERE last >= ?1 AND last < ?2", params![from, to])?;
        recompute_all_frecency(&tx)?;
        tx.commit()?;
        Ok(n)
    }

    /// Deletes visits with `from <= ts < to` inside a device filter. [`HistoryFilter::All`] is
    /// [`Store::delete_history_range`]; a narrower filter deletes this device's visits everywhere
    /// and another device's only here.
    pub fn delete_history_range_in(&mut self, from: i64, to: i64, filter: &HistoryFilter) -> DbResult<usize> {
        if *filter == HistoryFilter::All {
            return self.delete_history_range(from, to);
        }
        let tx = self.conn.transaction()?;
        let (k, d) = filter.params();
        let rows = {
            let mut st = tx.prepare(&format!(
                "SELECT v.id, v.url_id, u.url, v.device, v.ts FROM visits v JOIN urls u ON u.id = v.url_id
                 WHERE v.ts >= ?1 AND v.ts < ?2 AND {}",
                filter_sql(3, 4)
            ))?;
            let r = st.query_map(params![from, to, k, d], visit_row)?;
            r.collect::<DbResult<Vec<_>>>()?
        };
        let n = delete_rows(&tx, &rows, false)?;
        tx.commit()?;
        Ok(n)
    }

    pub fn clear_history(&mut self) -> DbResult<()> {
        let tx = self.conn.transaction()?;
        tx.execute_batch(
            "DELETE FROM visits; DELETE FROM urls; DELETE FROM history_hidden;\n             DELETE FROM tab_history; DELETE FROM closed_tabs; DELETE FROM closed_windows;",
        )?;
        tx.commit()
    }

    /// Clears the history of one device filter (0.23.0). "All" clears everything on every
    /// device ([`Store::clear_history`]); "this device" its own visits here and on the other
    /// devices; another device's (or the unknown) visits are cleared only here.
    pub fn clear_history_in(&mut self, filter: &HistoryFilter) -> DbResult<usize> {
        if *filter == HistoryFilter::All {
            let n = self.visit_total()? as usize;
            self.clear_history()?;
            return Ok(n);
        }
        self.delete_history_range_in(i64::MIN, i64::MAX, filter)
    }

    /// Web origins (`scheme://host[:port]`) with a visit at or after
    /// `since` (all visits if `None`), for clearing their site data.
    pub fn visited_origins(&self, since: Option<i64>) -> DbResult<Vec<String>> {
        let mut stmt =
            self.conn.prepare("SELECT DISTINCT u.url FROM urls u JOIN visits v ON v.url_id = u.id WHERE v.ts >= ?1")?;
        let rows = stmt.query_map([since.unwrap_or(i64::MIN)], |r| r.get::<_, String>(0))?;
        let mut origins: Vec<String> = rows
            .filter_map(Result::ok)
            .filter_map(|u| url::Url::parse(&u).ok())
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .map(|u| u.origin().ascii_serialization())
            .collect();
        origins.sort();
        origins.dedup();
        Ok(origins)
    }

    /// Every visited web origin with its most recent visit (0.6.0: the site-data
    /// page's "last used").
    pub fn visited_origins_last(&self) -> DbResult<Vec<(String, i64)>> {
        let mut stmt = self.conn.prepare("SELECT url, last_visit FROM urls WHERE visit_count > 0")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut last: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
        for (u, t) in rows.filter_map(Result::ok) {
            let Some(u) = url::Url::parse(&u).ok().filter(|u| matches!(u.scheme(), "http" | "https")) else { continue };
            let e = last.entry(u.origin().ascii_serialization()).or_insert(0);
            *e = (*e).max(t);
        }
        Ok(last.into_iter().collect())
    }

    /// The most recent visit for `url`, if any.
    pub fn last_visit(&self, url: &str) -> DbResult<Option<i64>> {
        self.conn
            .query_row("SELECT last_visit FROM urls WHERE url = ?1 AND visit_count > 0", [url], |r| r.get(0))
            .optional()
    }

    /// Number of visits in the database (for tests and the about page).
    pub fn visit_total(&self) -> DbResult<i64> {
        self.conn.query_row("SELECT count(*) FROM visits", [], |r| r.get(0))
    }

    /// Recent URLs whose URL or title starts a word with `prefix`, for
    /// address-bar suggestions.
    pub fn suggest(&self, prefix: &str, limit: u32) -> DbResult<Vec<(String, String)>> {
        if prefix.trim().is_empty() {
            return Ok(Vec::new());
        }
        let pattern = like_pattern(prefix.trim());
        // 0.25.5: among the most visited pages only (in rank order, `urls_rank`), so text that
        // matches little no longer reads the whole history on every keystroke. Rarer pages
        // still come up by their site (`pages_starting_with`).
        // 0.35.0: in frecency order (recent, typed and bookmarked visits first), the top rows of
        // the `urls_frecency` index.
        let mut stmt = self.conn.prepare_cached(
            "SELECT url, title FROM
               (SELECT url, title, frecency FROM urls INDEXED BY urls_frecency
                ORDER BY frecency DESC LIMIT ?3)
             WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\'
             ORDER BY frecency DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![pattern, limit.min(20), SUGGEST_SCAN], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect()
    }

    /// History pages whose address starts with `start` once its scheme and `www.` are ignored
    /// (`start`: lowercase, no scheme), highest frecency first: `(url, title, frecency)`. The
    /// address bar finds the site the user is typing with it (0.10.2; by frecency since 0.35.0).
    pub fn pages_starting_with(&self, start: &str, limit: u32) -> DbResult<Vec<(String, String, f64)>> {
        if start.is_empty() {
            return Ok(Vec::new());
        }
        // Prefix ranges on an address index that also holds the rank (0.25.5; four LIKEs read
        // the whole table on every keystroke); titles only for the rows kept. Browsers store scheme and host in lowercase, as `start` is.
        let lo: Vec<String> =
            ["https://", "http://", "https://www.", "http://www."].iter().map(|p| format!("{p}{start}")).collect();
        let hi: Vec<String> = lo.iter().map(|l| format!("{l}\u{10FFFF}")).collect();
        let mut stmt = self.conn.prepare_cached(
            "SELECT u.url, u.title, u.frecency FROM
               (SELECT id FROM urls INDEXED BY urls_url_frec
                WHERE (url >= ?1 AND url < ?2) OR (url >= ?3 AND url < ?4)
                   OR (url >= ?5 AND url < ?6) OR (url >= ?7 AND url < ?8)
                ORDER BY frecency DESC LIMIT ?9) t
             JOIN urls u ON u.id = t.id
             ORDER BY u.frecency DESC",
        )?;
        let rows = stmt
            .query_map(params![lo[0], hi[0], lo[1], hi[1], lo[2], hi[2], lo[3], hi[3], limit.min(500)], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
        rows.collect()
    }

    /// Up to `per_url` most recent visit timestamps per URL, for frecency.
    pub(crate) fn recent_visits(&self, url_ids: &[i64], per_url: u32) -> DbResult<Vec<Vec<i64>>> {
        let mut stmt = self.conn.prepare_cached("SELECT ts FROM visits WHERE url_id = ?1 ORDER BY ts DESC LIMIT ?2")?;
        url_ids.iter().map(|id| stmt.query_map(params![id, per_url], |r| r.get(0))?.collect()).collect()
    }

    /// Removes the given URLs (all visits) in one go.
    pub fn delete_urls(&self, urls: &[String]) -> DbResult<()> {
        if urls.is_empty() {
            return Ok(());
        }
        let marks = vec!["?"; urls.len()].join(",");
        self.conn.execute(&format!("DELETE FROM urls WHERE url IN ({marks})"), params_from_iter(urls))?;
        Ok(())
    }
}

fn entry(r: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        id: r.get(0)?,
        url: r.get(1)?,
        title: r.get(2)?,
        ts: r.get(3)?,
        visit_count: r.get(4)?,
        device: device_out(r.get(5)?),
    })
}

/// (visit id, url id, url, device, ts)
type VisitRow = (i64, i64, String, Option<String>, i64);

fn visit_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<VisitRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
}

/// Deletes visits. This device's are queued for sync by their trigger; another device's are
/// remembered in `history_hidden` (unless `everywhere`). A page left without visits is deleted
/// on every device only when one of this device's visits went (or `everywhere`); otherwise only
/// here, without a tombstone (that would delete the other device's own visits).
fn delete_rows(tx: &rusqlite::Transaction<'_>, rows: &[VisitRow], everywhere: bool) -> DbResult<usize> {
    let mut n = 0;
    let mut own_urls = std::collections::HashSet::new();
    let mut urls = std::collections::BTreeSet::new();
    {
        let mut del = tx.prepare_cached("DELETE FROM visits WHERE id = ?1")?;
        let mut hide = tx.prepare_cached("INSERT OR IGNORE INTO history_hidden(nk, device, ts) VALUES (?1, ?2, ?3)")?;
        for (id, url_id, url, device, ts) in rows {
            urls.insert(*url_id);
            if device.as_deref() == Some("") {
                own_urls.insert(*url_id);
            } else if !everywhere {
                let nk = crate::sync::normalize::history_key(url).unwrap_or_else(|| url.clone());
                hide.execute(params![nk, device.as_deref().unwrap_or("?"), ts])?;
            }
            n += del.execute([id])?;
        }
    }
    if !everywhere {
        let quiet: Vec<i64> = {
            let mut empty = tx.prepare_cached("SELECT NOT EXISTS (SELECT 1 FROM visits WHERE url_id = ?1)")?;
            let mut q = Vec::new();
            for id in urls.iter().filter(|u| !own_urls.contains(u)) {
                if empty.query_row([id], |r| r.get::<_, bool>(0))? {
                    q.push(*id);
                }
            }
            q
        };
        if !quiet.is_empty() {
            // As the sync engine applies: the triggers don't queue a tombstone.
            let was = crate::sync::local::meta_get(tx, "applying")?;
            crate::sync::local::meta_set(tx, "applying", "1")?;
            for id in &quiet {
                tx.execute("DELETE FROM urls WHERE id = ?1", [id])?;
            }
            if was.is_none() {
                tx.execute("DELETE FROM sync_meta WHERE key = 'applying'", [])?;
            }
        }
    }
    recount(tx)?;
    let ids: Vec<i64> = urls.into_iter().collect();
    recompute_frecency(tx, &ids)?;
    Ok(n)
}

/// Recomputes visit counts after visits were deleted and drops URLs with no
/// visits left.
fn recount(tx: &rusqlite::Transaction<'_>) -> DbResult<()> {
    tx.execute_batch(
        "UPDATE urls SET
            visit_count = (SELECT count(*) FROM visits WHERE url_id = urls.id),
            last_visit = coalesce((SELECT max(ts) FROM visits WHERE url_id = urls.id), 0);
         DELETE FROM urls WHERE visit_count = 0;",
    )
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_page_reached_only_as_a_bounce_hop_ranks_below_one_link_visit() {
        let s = Store::open_in_memory().unwrap();
        s.record_visit_as("https://news.example/story", "Story", NOW - 5_000, crate::frecency::VisitType::Link)
            .unwrap();
        // The hop loaded (its visit was recorded as a link), then went on by itself.
        s.record_visit_as("https://track.example/r?id=1", "Track", NOW - 2_000, crate::frecency::VisitType::Link)
            .unwrap();
        let before_other = s.frecency_of("https://news.example/story").unwrap();
        let prev = s.mark_hop_visit_redirect("https://track.example/r?id=1", NOW - 3_000).unwrap();
        assert_eq!(prev, Some(crate::frecency::VisitType::Link));
        let hop = s.frecency_of("https://track.example/r?id=1").unwrap();
        let link = s.frecency_of("https://news.example/story").unwrap();
        assert!(hop < link, "hop {hop} must rank below one link visit {link}");
        assert!((crate::frecency::score_at(hop, NOW) - 20.0).abs() < 1e-3);
        assert_eq!(link, before_other, "only the hop's frecency is recomputed");
        let rows = s.suggest("https://", 10).unwrap();
        let pos = |u: &str| rows.iter().position(|(url, _)| url == u);
        assert!(pos("https://news.example/story") < pos("https://track.example/r?id=1"), "{rows:?}");
        // Marking again changes nothing and reports the redirect type.
        assert_eq!(
            s.mark_hop_visit_redirect("https://track.example/r?id=1", NOW - 3_000).unwrap(),
            Some(crate::frecency::VisitType::Redirect)
        );
        assert_eq!(s.frecency_of("https://track.example/r?id=1").unwrap(), hop);
    }

    #[test]
    fn only_the_hops_own_recent_visit_is_marked() {
        let s = Store::open_in_memory().unwrap();
        // A week-old typed visit of the same address stays typed: the hop's visit is the recent one.
        s.record_visit_as("https://t.example/x", "T", NOW - 7 * DAY, crate::frecency::VisitType::Typed).unwrap();
        // A bounce that left before its page loaded has no visit since the commit: nothing marked.
        assert_eq!(s.mark_hop_visit_redirect("https://t.example/x", NOW - 10_000).unwrap(), None);
        assert_eq!(
            s.conn.query_row("SELECT vtype FROM visits", [], |r| r.get::<_, i64>(0)).unwrap(),
            crate::frecency::VisitType::Typed.code()
        );
        // A server redirect's address was never visited: no row is invented.
        assert_eq!(s.mark_hop_visit_redirect("https://never.example/", i64::MIN).unwrap(), None);
        assert_eq!(s.conn.query_row("SELECT count(*) FROM visits", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        // Typed hop: the type is handed back for the destination.
        s.record_visit_as("https://t.example/x", "T", NOW, crate::frecency::VisitType::Typed).unwrap();
        assert_eq!(
            s.mark_hop_visit_redirect("https://t.example/x", NOW - 1_000).unwrap(),
            Some(crate::frecency::VisitType::Typed)
        );
        assert_eq!(
            crate::frecency::carried_through_redirect(crate::frecency::VisitType::Typed),
            Some(crate::frecency::VisitType::Typed)
        );
        // No sync queue entry for the type change (vtype stays local).
        assert_eq!(s.conn.query_row("SELECT count(*) FROM sync_queue", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }

    use super::*;

    const DAY: i64 = 86_400_000;

    fn seeded() -> Store {
        let s = Store::open_in_memory().unwrap();
        s.record_visit("https://rust-lang.org/", "Rust Programming Language", 1000).unwrap();
        s.record_visit("https://docs.rs/serde", "serde - Docs.rs", 2000).unwrap();
        s.record_visit("https://rust-lang.org/", "Rust", 3000).unwrap();
        s.record_visit("https://example.com/100%_off", "Sale", 4000).unwrap();
        s
    }

    #[test]
    fn pages_by_time_and_id() {
        let s = Store::open_in_memory().unwrap();
        for n in 0..7 {
            s.record_visit(&format!("https://example.com/{n}"), "T", 5000).unwrap();
        }
        s.record_visit("https://example.com/older", "Older", 4000).unwrap();
        let mut ids = Vec::new();
        let mut before = None;
        loop {
            let page = s.query_history_page("", before, 3).unwrap();
            let Some(last) = page.last() else { break };
            before = Some((last.ts, last.id));
            ids.extend(page.iter().map(|e| e.id));
        }
        assert_eq!(ids.len(), 8, "every visit once");
        assert!(ids.windows(2).all(|w| w[0] > w[1]) || ids[..7].windows(2).all(|w| w[0] > w[1]));
        assert_eq!(s.query_history_page("older", None, 10).unwrap().len(), 1);
        assert_eq!(s.query_history_page("100%", None, 10).unwrap().len(), 0, "LIKE wildcards are escaped");
        // The same rows, in the same order, as the query by time alone gives in one page.
        let all: Vec<i64> = s.query_history("", None, 100).unwrap().iter().map(|e| e.id).collect();
        assert_eq!(all, ids);
    }

    #[test]
    fn titles_in_one_batch() {
        let mut s = seeded();
        let titles = vec![
            ("https://rust-lang.org/".to_string(), "(3) Rust".to_string()),
            ("https://docs.rs/serde".to_string(), String::new()),
            ("https://never.visited/".to_string(), "Not recorded".to_string()),
        ];
        s.set_titles(&titles).unwrap();
        let all = s.query_history("", None, 100).unwrap();
        assert!(all.iter().filter(|e| e.url == "https://rust-lang.org/").all(|e| e.title == "(3) Rust"));
        assert!(
            all.iter().any(|e| e.url == "https://docs.rs/serde" && e.title == "serde - Docs.rs"),
            "empty titles are skipped"
        );
        assert!(all.iter().all(|e| e.url != "https://never.visited/"), "no new rows");
    }

    #[test]
    fn records_and_counts() {
        let s = seeded();
        let all = s.query_history("", None, 100).unwrap();
        assert_eq!(all.len(), 4);
        assert_eq!(all[0].ts, 4000);
        let rust: Vec<_> = all.iter().filter(|e| e.url == "https://rust-lang.org/").collect();
        assert_eq!(rust.len(), 2);
        assert!(rust.iter().all(|e| e.visit_count == 2 && e.title == "Rust"));
        assert_eq!(s.last_visit("https://rust-lang.org/").unwrap(), Some(3000));
    }

    #[test]
    fn visit_policy() {
        assert_eq!(
            visit_url("https://a.example/?utm_source=x&id=1", false).as_deref(),
            Some("https://a.example/?id=1")
        );
        assert_eq!(visit_url("https://a.example/", true), None, "private tabs are never recorded");
        assert_eq!(visit_url(&crate::pages::Page::History.url(), false), None);
        assert_eq!(visit_url("https://shell.krunk.invalid/shell.html", false), None);
        assert_eq!(visit_url("about:blank", false), None);
        assert_eq!(
            visit_url("https://u:pw@a.example/", false).as_deref(),
            Some("https://a.example/"),
            "no credentials"
        );
    }

    #[test]
    fn skips_internal_and_non_web_urls() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.record_visit(&crate::pages::Page::Settings.url(), "Settings", 1).unwrap(), None);
        assert_eq!(s.record_visit("about:blank", "", 1).unwrap(), None);
        assert_eq!(s.record_visit("data:text/html,hi", "", 1).unwrap(), None);
        assert_eq!(s.visit_total().unwrap(), 0);
    }

    #[test]
    fn search_by_title_and_url_with_wildcards_escaped() {
        let s = seeded();
        let r = s.query_history("docs", None, 100).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].url, "https://docs.rs/serde");
        assert_eq!(s.query_history("RUST", None, 100).unwrap().len(), 2);
        // '%' and '_' are literal, not wildcards.
        assert_eq!(s.query_history("100%_", None, 100).unwrap().len(), 1);
        assert_eq!(s.query_history("%", None, 100).unwrap().len(), 1);
        assert_eq!(s.query_history("_", None, 100).unwrap().len(), 1);
        // Paging.
        let page = s.query_history("", Some(3000), 100).unwrap();
        assert_eq!(page.iter().map(|e| e.ts).collect::<Vec<_>>(), vec![2000, 1000]);
    }

    #[test]
    fn delete_single_visit_recounts() {
        let mut s = seeded();
        let rust = s.query_history("rust-lang", None, 10).unwrap();
        let newest = rust[0].id;
        assert_eq!(s.delete_visits(&[newest]).unwrap(), 1);
        let rust = s.query_history("rust-lang", None, 10).unwrap();
        assert_eq!(rust.len(), 1);
        assert_eq!(rust[0].visit_count, 1);
        assert_eq!(s.last_visit("https://rust-lang.org/").unwrap(), Some(1000));
        // Deleting the last visit removes the URL completely.
        s.delete_visits(&[rust[0].id]).unwrap();
        assert_eq!(s.last_visit("https://rust-lang.org/").unwrap(), None);
        assert!(s.suggest("rust", 5).unwrap().is_empty());
    }

    #[test]
    fn delete_time_range() {
        let mut s = Store::open_in_memory().unwrap();
        for d in 0..10 {
            s.record_visit(&format!("https://site{d}.example/"), "", d * DAY).unwrap();
        }
        s.record_visit("https://site1.example/", "", 9 * DAY + 5).unwrap();
        // Delete days 2..5 (half-open).
        assert_eq!(s.delete_history_range(2 * DAY, 5 * DAY).unwrap(), 3);
        let left: Vec<_> = s.query_history("", None, 100).unwrap().into_iter().map(|e| e.ts / DAY).collect();
        assert_eq!(left, vec![9, 9, 8, 7, 6, 5, 1, 0]);
        assert_eq!(s.last_visit("https://site3.example/").unwrap(), None);
        // site1 keeps its recount after an unrelated range deletion.
        s.delete_history_range(9 * DAY + 1, 10 * DAY).unwrap();
        assert_eq!(s.last_visit("https://site1.example/").unwrap(), Some(DAY));
        s.clear_history().unwrap();
        assert_eq!(s.visit_total().unwrap(), 0);
    }

    #[test]
    fn delete_url_cascades_visits() {
        let s = seeded();
        s.delete_url("https://rust-lang.org/").unwrap();
        assert_eq!(s.visit_total().unwrap(), 2);
        s.delete_urls(&["https://docs.rs/serde".to_string()]).unwrap();
        assert_eq!(s.visit_total().unwrap(), 1);
    }

    #[test]
    fn origins_for_clearing_site_data() {
        let s = Store::open_in_memory().unwrap();
        s.record_visit("https://a.example/x", "", 1_000).unwrap();
        s.record_visit("https://a.example/y?q=1", "", 2_000).unwrap();
        s.record_visit("http://b.example:8080/", "", 3_000).unwrap();
        s.record_visit("https://c.example/", "", 500).unwrap();
        assert_eq!(
            s.visited_origins(None).unwrap(),
            ["http://b.example:8080", "https://a.example", "https://c.example"]
        );
        assert_eq!(s.visited_origins(Some(1_500)).unwrap(), ["http://b.example:8080", "https://a.example"]);
        assert!(s.visited_origins(Some(9_000)).unwrap().is_empty());
    }

    /// A 0.22.x / Android 0.7.4 profile: v10, visits without devices. Nothing is lost; a profile
    /// that never synced history owns them all, one that did has them as "unknown".
    #[test]
    fn pages_starting_with_every_scheme_and_www_most_visited_first() {
        let s = Store::open_in_memory().unwrap();
        for (url, n) in [
            ("https://www.news.example/a", 1),
            ("http://news.example/b", 3),
            ("https://news.example/", 2),
            ("http://www.news.example/c", 4),
            ("https://newer.example/", 1),
            ("https://www.other.example/news", 9),
        ] {
            for i in 0..n {
                s.record_visit(url, "", 1000 + i).unwrap();
            }
        }
        let got: Vec<String> = s.pages_starting_with("news.", 10).unwrap().into_iter().map(|r| r.0).collect();
        assert_eq!(
            got,
            [
                "http://www.news.example/c",
                "http://news.example/b",
                "https://news.example/",
                "https://www.news.example/a"
            ]
        );
        assert_eq!(s.pages_starting_with("new", 10).unwrap().len(), 5);
        assert_eq!(s.pages_starting_with("new", 2).unwrap().len(), 2);
        assert!(s.pages_starting_with("zz", 10).unwrap().is_empty());
    }

    #[test]
    fn upgrade_to_v11_keeps_every_visit() {
        for synced in [false, true] {
            let dir = std::env::temp_dir().join(format!("krunk-hist-v11-{}-{synced}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("browser.db");
            {
                let s = Store::open_at_version(&path, 10).unwrap();
                s.conn.execute_batch(
                    "INSERT INTO urls(id, url, title, visit_count, last_visit) VALUES (1, 'https://a.example/', 'A', 2, 2000);
                     INSERT INTO visits(url_id, ts) VALUES (1, 1000), (1, 2000);",
                ).unwrap();
                if synced {
                    s.conn
                        .execute(
                            "INSERT INTO sync_items(collection, natural_key, record_id, server_seq, ver, bucket)
                         VALUES ('history', 'https://a.example/', x'00', 1, 1, 0)",
                            [],
                        )
                        .unwrap();
                }
            }
            let s = Store::open(&path).unwrap();
            let v: i64 = s.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
            assert!(v >= 11, "upgraded to {v}");
            assert_eq!(s.visit_total().unwrap(), 2);
            let all = s.query_history_in("", None, 10, &HistoryFilter::All).unwrap();
            assert_eq!(all.len(), 2);
            let mine = s.query_history_in("", None, 10, &HistoryFilter::ThisDevice).unwrap().len();
            let unknown = s.query_history_in("", None, 10, &HistoryFilter::Unknown).unwrap().len();
            assert_eq!((mine, unknown), if synced { (0, 2) } else { (2, 0) });
            // New visits are this device's.
            s.record_visit("https://a.example/", "A", 3000).unwrap();
            assert_eq!(
                s.query_history_in("", None, 10, &HistoryFilter::ThisDevice).unwrap()[0].device.as_deref(),
                Some("")
            );
        }
    }

    // ---------------------------------------------------------------- 0.35.0: frecency, input history

    const NOW: i64 = 1_765_000_000_000;

    #[test]
    fn suggestions_rank_by_frecency_not_visit_count() {
        let s = Store::open_in_memory().unwrap();
        // 200 visits, all of them eight months ago.
        for i in 0..200 {
            s.record_visit("https://oldsite.example/", "Old site", NOW - 240 * DAY - i * 3_600_000).unwrap();
        }
        // Once a day this week.
        for d in 0..7 {
            s.record_visit("https://dailysite.example/", "Daily site", NOW - d * DAY).unwrap();
        }
        let urls: Vec<String> = s.suggest("site", 5).unwrap().into_iter().map(|r| r.0).collect();
        assert_eq!(urls, ["https://dailysite.example/", "https://oldsite.example/"]);
        let pages: Vec<String> = s.pages_starting_with("", 5).unwrap().into_iter().map(|r| r.0).collect();
        assert!(pages.is_empty(), "an empty start matches nothing");
        let old = s.pages_starting_with("old", 5).unwrap();
        assert_eq!(old.len(), 1);
        assert!((old[0].2 - s.frecency_of("https://oldsite.example/").unwrap()).abs() < 1e-9);
    }

    #[test]
    fn typed_bookmark_and_interesting_visits_weigh_more() {
        let s = Store::open_in_memory().unwrap();
        s.record_visit_as("https://a.example/", "A", NOW, crate::frecency::VisitType::Link).unwrap();
        s.record_visit_as("https://b.example/", "B", NOW, crate::frecency::VisitType::Typed).unwrap();
        let fa = s.frecency_of("https://a.example/").unwrap();
        let fb = s.frecency_of("https://b.example/").unwrap();
        assert!((crate::frecency::score_at(fa, NOW) - 50.0).abs() < 1e-6);
        assert!((crate::frecency::score_at(fb, NOW) - 100.0).abs() < 1e-6);
        // Interesting: a link visit counts as much as a typed one.
        let id = s.record_visit("https://c.example/", "C", NOW).unwrap().unwrap();
        s.mark_visit_interesting(id).unwrap();
        s.mark_visit_interesting(id).unwrap();
        assert!((crate::frecency::score_at(s.frecency_of("https://c.example/").unwrap(), NOW) - 100.0).abs() < 1e-6);
        // A page that only passed the user on drops to the low weight.
        s.mark_last_visit_redirect("https://a.example/").unwrap();
        assert!((crate::frecency::score_at(s.frecency_of("https://a.example/").unwrap(), NOW) - 20.0).abs() < 1e-6);
        assert_eq!(s.frecency_of("https://nowhere.example/").unwrap(), 0.0);
    }

    #[test]
    fn deleting_visits_recomputes_frecency() {
        let mut s = Store::open_in_memory().unwrap();
        s.record_visit_as("https://a.example/", "A", NOW - DAY, crate::frecency::VisitType::Typed).unwrap();
        s.record_visit("https://a.example/", "A", NOW).unwrap();
        let before = s.frecency_of("https://a.example/").unwrap();
        s.delete_history_range(NOW - 2 * DAY, NOW - DAY / 2).unwrap();
        let after = s.frecency_of("https://a.example/").unwrap();
        assert!(after < before);
        assert!((crate::frecency::score_at(after, NOW) - 50.0).abs() < 1e-6);
    }

    #[test]
    fn input_history_ranks_the_pick_and_fades_old_ones() {
        let s = Store::open_in_memory().unwrap();
        s.record_visit("https://github.com/krunk/browser", "Krunk", NOW).unwrap();
        s.record_visit("https://gitlab.com/", "GitLab", NOW).unwrap();
        assert!(s.input_history_matches("gi", 3).unwrap().is_empty());
        s.record_input_pick("Gi", "https://github.com/krunk/browser", NOW).unwrap();
        // The same and a shorter text find it; a different one doesn't.
        assert_eq!(s.input_history_matches("gi", 3).unwrap()[0].0, "https://github.com/krunk/browser");
        assert_eq!(s.input_history_matches("g", 3).unwrap()[0].0, "https://github.com/krunk/browser");
        assert!(s.input_history_matches("gl", 3).unwrap().is_empty());
        // A page not in the history is not recorded.
        s.record_input_pick("gi", "https://unknown.example/", NOW).unwrap();
        assert_eq!(s.input_history_matches("gi", 3).unwrap().len(), 1);
        // A new habit: two picks of GitLab beat one (faded) pick of GitHub.
        s.record_input_pick("gi", "https://gitlab.com/", NOW + 1).unwrap();
        s.record_input_pick("gi", "https://gitlab.com/", NOW + 2).unwrap();
        let got: Vec<String> = s.input_history_matches("gi", 3).unwrap().into_iter().map(|r| r.0).collect();
        assert_eq!(got, ["https://gitlab.com/", "https://github.com/krunk/browser"]);
        // Gone with the page, and with a cleared time range.
        s.delete_url("https://gitlab.com/").unwrap();
        assert_eq!(s.input_history_matches("gi", 3).unwrap().len(), 1);
        let mut s = s;
        s.delete_history_range(NOW - DAY, NOW + DAY).unwrap();
        assert!(s.input_history_matches("gi", 3).unwrap().is_empty());
        assert_eq!(input_key("  AbC "), "abc");
        assert_eq!(input_key(&"x".repeat(100)).len(), INPUT_MAX_CHARS);
    }

    #[test]
    fn v12_history_migrates_to_v13_with_scores() {
        let dir = std::env::temp_dir().join(format!("lb-v12-frecency-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("browser.db");
        {
            let s = Store::open_at_version(&path, 12).unwrap();
            s.conn
                .execute_batch(&format!(
                    "INSERT INTO urls(id, url, title, visit_count, last_visit) VALUES
                       (1, 'https://old.example/', 'Old', 3, {o}), (2, 'https://new.example/', 'New', 2, {n});
                     INSERT INTO visits(url_id, ts, device) VALUES (1, {o}, ''), (1, {o}, ''), (1, {o}, ''),
                       (2, {n}, ''), (2, {n}, NULL);",
                    o = NOW - 300 * DAY,
                    n = NOW - DAY
                ))
                .unwrap();
        }
        let s = Store::open(&path).unwrap();
        let v: i64 = s.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, crate::storage::SCHEMA_VERSION_FOR_TESTS);
        let n: i64 = s.conn.query_row("SELECT count(*) FROM visits", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 5);
        let devices: i64 =
            s.conn.query_row("SELECT count(*) FROM visits WHERE device IS NULL", [], |r| r.get(0)).unwrap();
        assert_eq!(devices, 1, "the visits keep their devices");
        assert!(s.frecency_of("https://new.example/").unwrap() > s.frecency_of("https://old.example/").unwrap());
        assert!(s.frecency_of("https://old.example/").unwrap() > 0.0);
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frecency_and_picks_never_reach_sync() {
        let s = Store::open_in_memory().unwrap();
        s.conn.execute("INSERT INTO sync_meta(key, value) VALUES ('track', '1')", []).unwrap();
        let id = s.record_visit("https://a.example/", "A", NOW).unwrap().unwrap();
        let queued =
            |s: &Store| -> i64 { s.conn.query_row("SELECT count(*) FROM sync_queue", [], |r| r.get(0)).unwrap() };
        assert_eq!(queued(&s), 1, "a new visit is queued as before");
        s.conn.execute("DELETE FROM sync_queue", []).unwrap();
        let ctx =
            crate::sync::coll::Ctx { device_id: "dev", dev_short: 1, now_ms: NOW, device_name: "d", initial: false };
        let record =
            |s: &Store| crate::sync::coll::local_data(&s.conn, "history", "https://a.example/", None, &ctx).unwrap();
        let before = record(&s);
        s.mark_visit_interesting(id).unwrap();
        s.mark_last_visit_redirect("https://a.example/").unwrap();
        s.record_input_pick("a", "https://a.example/", NOW).unwrap();
        s.recompute_all_frecency().unwrap();
        assert_eq!(queued(&s), 0, "nothing of it is queued for sync");
        assert_eq!(record(&s), before, "the history record is byte for byte the same");
    }
}
