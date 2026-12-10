//! SQLite database: schema, migrations and small key/value helpers.
//!
//! One database (`browser.db`) holds history, bookmarks, new-tab tiles,
//! settings and the saved session. Passwords are *never* stored here; they
//! live encrypted in the separate vault file (see `vault`).

use crate::settings::Settings;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

pub use rusqlite::Error as DbError;
pub type DbResult<T> = Result<T, DbError>;

/// Id of the "Bookmarks bar" root folder.
pub const BOOKMARKS_BAR: i64 = 1;
/// Id of the "Other bookmarks" root folder.
pub const OTHER_BOOKMARKS: i64 = 2;

const SCHEMA_VERSION: i64 = 14;
#[cfg(test)]
pub(crate) const SCHEMA_VERSION_FOR_TESTS: i64 = SCHEMA_VERSION;

/// Fixed sync guids of the two root folders (PROTOCOL §9.5): "bar" and "other".
pub const ROOT_GUID_BAR: [u8; 16] = [0x01; 16];
pub const ROOT_GUID_OTHER: [u8; 16] = [0x02; 16];

const SCHEMA_V1: &str = "
CREATE TABLE urls (
    id          INTEGER PRIMARY KEY,
    url         TEXT NOT NULL UNIQUE,
    title       TEXT NOT NULL DEFAULT '',
    visit_count INTEGER NOT NULL DEFAULT 0,
    last_visit  INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE visits (
    id     INTEGER PRIMARY KEY,
    url_id INTEGER NOT NULL REFERENCES urls(id) ON DELETE CASCADE,
    ts     INTEGER NOT NULL
);
CREATE INDEX visits_url_ts ON visits(url_id, ts);
CREATE INDEX visits_ts ON visits(ts);

CREATE TABLE bookmarks (
    id       INTEGER PRIMARY KEY,
    parent   INTEGER REFERENCES bookmarks(id) ON DELETE CASCADE,
    is_folder INTEGER NOT NULL,
    title    TEXT NOT NULL,
    url      TEXT,
    position INTEGER NOT NULL,
    added    INTEGER NOT NULL
);
CREATE INDEX bookmarks_parent ON bookmarks(parent, position);
CREATE INDEX bookmarks_url ON bookmarks(url);
INSERT INTO bookmarks(id, parent, is_folder, title, url, position, added)
    VALUES (1, NULL, 1, 'Bookmarks bar', NULL, 0, 0),
           (2, NULL, 1, 'Other bookmarks', NULL, 1, 0);

-- New-tab tiles the user pinned (state 1, ordered by position) or removed (state 2).
CREATE TABLE tiles (
    url      TEXT PRIMARY KEY,
    title    TEXT NOT NULL DEFAULT '',
    state    INTEGER NOT NULL,
    position INTEGER NOT NULL DEFAULT 0
);

-- Favicons as data: URLs, keyed by host.
CREATE TABLE favicons (
    host TEXT PRIMARY KEY,
    data TEXT NOT NULL
);

CREATE TABLE kv (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

/// v2: favicons are stored as PNG bytes (served from the internal origins)
/// instead of data: URLs.
const SCHEMA_V2: &str = "
DROP TABLE favicons;
CREATE TABLE favicons (
    host    TEXT PRIMARY KEY,
    png     BLOB NOT NULL,
    updated INTEGER NOT NULL
);
";

/// v3: per-site ad-blocking allowlist (it used to live in the settings JSON).
const SCHEMA_V3: &str = "
CREATE TABLE adblock_allowlist (
    host  TEXT PRIMARY KEY,
    added INTEGER NOT NULL
);
";

/// v4: origins where the user chose "Never save passwords" (no secrets).
const SCHEMA_V4: &str = "
CREATE TABLE vault_never (
    origin TEXT PRIMARY KEY,
    added  INTEGER NOT NULL
);
";

// Krunk 0.5.0: the user's answers to site permission prompts (local network access).
const SCHEMA_V5: &str = "
CREATE TABLE site_permissions (
    origin TEXT NOT NULL,
    kind   TEXT NOT NULL,
    allow  INTEGER NOT NULL,
    added  INTEGER NOT NULL,
    PRIMARY KEY (origin, kind)
);
";

// Krunk 0.9.0 (sync S5; PROTOCOL §8 calls it "v5", but v5 was taken by 0.5.0): bookmark guids
// and modification times, and the sync bookkeeping (the single definition, PLAN §5.2):
// - `sync_items`: per synced item, its record id, server seq, version, padding bucket, flags and
//   collection-specific state (`extra`, JSON);
// - `sync_queue`: local changes waiting to be pushed, filled by the triggers below;
// - `sync_meta`: small state. The triggers only queue while `track` = '1' (sync on) and not while
//   the engine applies remote changes (`applying` present, set inside its own transaction). With
//   sync off they write nothing at all.
const SCHEMA_V6: &str = "
ALTER TABLE bookmarks ADD COLUMN guid BLOB;
ALTER TABLE bookmarks ADD COLUMN modified INTEGER NOT NULL DEFAULT 0;
UPDATE bookmarks SET guid = CASE id WHEN 1 THEN x'01010101010101010101010101010101'
                                    WHEN 2 THEN x'02020202020202020202020202020202'
                                    ELSE randomblob(16) END,
                     modified = added;
CREATE UNIQUE INDEX bookmarks_guid ON bookmarks(guid);
CREATE TRIGGER bookmarks_need_guid BEFORE INSERT ON bookmarks WHEN NEW.guid IS NULL OR length(NEW.guid) <> 16
BEGIN SELECT RAISE(ABORT, 'a bookmark needs a 16-byte guid'); END;

CREATE TABLE sync_items (
    collection  TEXT NOT NULL,
    natural_key TEXT NOT NULL,
    record_id   BLOB,
    server_seq  INTEGER NOT NULL DEFAULT 0,
    ver         INTEGER NOT NULL DEFAULT 0,
    bucket      INTEGER NOT NULL DEFAULT 0,
    dirty       INTEGER NOT NULL DEFAULT 0,
    deleted     INTEGER NOT NULL DEFAULT 0,
    origin_sync INTEGER NOT NULL DEFAULT 0,
    extra       TEXT,
    PRIMARY KEY (collection, natural_key)
);
CREATE INDEX sync_items_record ON sync_items(collection, record_id);
CREATE TABLE sync_queue (
    collection  TEXT NOT NULL,
    natural_key TEXT NOT NULL,
    enqueued_at INTEGER NOT NULL,
    PRIMARY KEY (collection, natural_key)
);
CREATE TABLE sync_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

/// The change triggers of v6 (`@TRACK` is replaced by [`TRACKING`]). They insert only when the
/// row isn't queued yet (never `OR REPLACE`: inside an upsert such as `record_visit`'s, SQLite
/// applies the outer statement's conflict policy to the trigger, and a replace would abort it).
/// Each queues the natural key
/// the engine needs: a bookmark's guid (hex), a history URL (as stored; the engine normalizes it),
/// a pinned or hidden tile's URL, an allowlisted host, a never-save origin, and the settings and
/// session records as a whole.
const SYNC_TRIGGERS: &str = "
CREATE TRIGGER sync_q_bookmarks_ins AFTER INSERT ON bookmarks WHEN @TRACK
BEGIN INSERT INTO sync_queue SELECT 'bookmarks', lower(hex(NEW.guid)), @NOW WHERE NOT EXISTS (SELECT 1 FROM sync_queue WHERE collection = 'bookmarks' AND natural_key = lower(hex(NEW.guid))); END;
CREATE TRIGGER sync_q_bookmarks_upd AFTER UPDATE OF parent, position, title, url ON bookmarks WHEN @TRACK
BEGIN INSERT INTO sync_queue SELECT 'bookmarks', lower(hex(NEW.guid)), @NOW WHERE NOT EXISTS (SELECT 1 FROM sync_queue WHERE collection = 'bookmarks' AND natural_key = lower(hex(NEW.guid))); END;
CREATE TRIGGER sync_q_bookmarks_del AFTER DELETE ON bookmarks WHEN @TRACK
BEGIN INSERT INTO sync_queue SELECT 'bookmarks', lower(hex(OLD.guid)), @NOW WHERE NOT EXISTS (SELECT 1 FROM sync_queue WHERE collection = 'bookmarks' AND natural_key = lower(hex(OLD.guid))); END;
CREATE TRIGGER sync_q_visits_ins AFTER INSERT ON visits WHEN @TRACK
BEGIN INSERT INTO sync_queue SELECT 'history', u.url, @NOW FROM urls u WHERE u.id = NEW.url_id
      AND NOT EXISTS (SELECT 1 FROM sync_queue q WHERE q.collection = 'history' AND q.natural_key = u.url); END;
CREATE TRIGGER sync_q_urls_upd AFTER UPDATE OF title ON urls WHEN @TRACK
BEGIN INSERT INTO sync_queue SELECT 'history', NEW.url, @NOW WHERE NOT EXISTS (SELECT 1 FROM sync_queue WHERE collection = 'history' AND natural_key = NEW.url); END;
CREATE TRIGGER sync_q_urls_del AFTER DELETE ON urls WHEN @TRACK
BEGIN INSERT INTO sync_queue SELECT 'history', OLD.url, @NOW WHERE NOT EXISTS (SELECT 1 FROM sync_queue WHERE collection = 'history' AND natural_key = OLD.url); END;
CREATE TRIGGER sync_q_tiles_ins AFTER INSERT ON tiles WHEN @TRACK
BEGIN INSERT INTO sync_queue SELECT 'pins', NEW.url, @NOW WHERE NOT EXISTS (SELECT 1 FROM sync_queue WHERE collection = 'pins' AND natural_key = NEW.url); END;
CREATE TRIGGER sync_q_tiles_upd AFTER UPDATE ON tiles WHEN @TRACK
BEGIN INSERT INTO sync_queue SELECT 'pins', NEW.url, @NOW WHERE NOT EXISTS (SELECT 1 FROM sync_queue WHERE collection = 'pins' AND natural_key = NEW.url);
      INSERT INTO sync_queue SELECT 'pins', OLD.url, @NOW WHERE OLD.url <> NEW.url
      AND NOT EXISTS (SELECT 1 FROM sync_queue WHERE collection = 'pins' AND natural_key = OLD.url); END;
CREATE TRIGGER sync_q_tiles_del AFTER DELETE ON tiles WHEN @TRACK
BEGIN INSERT INTO sync_queue SELECT 'pins', OLD.url, @NOW WHERE NOT EXISTS (SELECT 1 FROM sync_queue WHERE collection = 'pins' AND natural_key = OLD.url); END;
CREATE TRIGGER sync_q_allow_ins AFTER INSERT ON adblock_allowlist WHEN @TRACK
BEGIN INSERT INTO sync_queue SELECT 'allowlist', NEW.host, @NOW WHERE NOT EXISTS (SELECT 1 FROM sync_queue WHERE collection = 'allowlist' AND natural_key = NEW.host); END;
CREATE TRIGGER sync_q_allow_del AFTER DELETE ON adblock_allowlist WHEN @TRACK
BEGIN INSERT INTO sync_queue SELECT 'allowlist', OLD.host, @NOW WHERE NOT EXISTS (SELECT 1 FROM sync_queue WHERE collection = 'allowlist' AND natural_key = OLD.host); END;
CREATE TRIGGER sync_q_never_ins AFTER INSERT ON vault_never WHEN @TRACK
BEGIN INSERT INTO sync_queue SELECT 'never_save', NEW.origin, @NOW WHERE NOT EXISTS (SELECT 1 FROM sync_queue WHERE collection = 'never_save' AND natural_key = NEW.origin); END;
CREATE TRIGGER sync_q_never_del AFTER DELETE ON vault_never WHEN @TRACK
BEGIN INSERT INTO sync_queue SELECT 'never_save', OLD.origin, @NOW WHERE NOT EXISTS (SELECT 1 FROM sync_queue WHERE collection = 'never_save' AND natural_key = OLD.origin); END;
CREATE TRIGGER sync_q_kv_ins AFTER INSERT ON kv WHEN NEW.key IN ('settings', 'session') AND @TRACK
BEGIN INSERT INTO sync_queue SELECT CASE NEW.key WHEN 'settings' THEN 'settings' ELSE 'tabs' END, '*', @NOW WHERE NOT EXISTS (SELECT 1 FROM sync_queue WHERE collection = CASE NEW.key WHEN 'settings' THEN 'settings' ELSE 'tabs' END AND natural_key = '*'); END;
CREATE TRIGGER sync_q_kv_upd AFTER UPDATE ON kv WHEN NEW.key IN ('settings', 'session') AND NEW.value <> OLD.value AND @TRACK
BEGIN INSERT INTO sync_queue SELECT CASE NEW.key WHEN 'settings' THEN 'settings' ELSE 'tabs' END, '*', @NOW WHERE NOT EXISTS (SELECT 1 FROM sync_queue WHERE collection = CASE NEW.key WHEN 'settings' THEN 'settings' ELSE 'tabs' END AND natural_key = '*'); END;
";

/// The triggers' condition: sync is on and the engine isn't applying remote changes.
const TRACKING: &str = "(EXISTS (SELECT 1 FROM sync_meta WHERE key = 'track' AND value = '1') \
     AND NOT EXISTS (SELECT 1 FROM sync_meta WHERE key = 'applying'))";

const NOW_MS: &str = "(CAST(strftime('%s', 'now') AS INTEGER) * 1000)";

fn sync_triggers() -> String {
    SYNC_TRIGGERS.replace("@TRACK", TRACKING).replace("@NOW", NOW_MS)
}

/// `YYYY-MM-DD` of a Unix-millisecond time (UTC; folder names, not display).
pub fn date_ymd(ms: i64) -> String {
    // Howard Hinnant's civil-from-days.
    let days = ms.div_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// Largest favicon we keep.
pub const MAX_FAVICON_BYTES: usize = 48 * 1024;

/// Handle to the browser database.
pub struct Store {
    pub(crate) conn: Connection,
}

/// Runs `f` atomically on `conn` (F-66): in a savepoint, so it is all-or-nothing both on its own
/// and inside a caller's transaction (an import, a sync apply), where a nested `BEGIN` would fail.
pub(crate) fn atomic<R>(
    conn: &rusqlite::Connection,
    f: impl FnOnce(&rusqlite::Connection) -> DbResult<R>,
) -> DbResult<R> {
    conn.execute_batch("SAVEPOINT krunk_atomic")?;
    match f(conn) {
        Ok(r) => {
            conn.execute_batch("RELEASE krunk_atomic")?;
            Ok(r)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK TO krunk_atomic; RELEASE krunk_atomic");
            Err(e)
        }
    }
}

impl Store {
    pub fn open(path: &Path) -> DbResult<Store> {
        Store::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> DbResult<Store> {
        Store::init(Connection::open_in_memory()?)
    }

    /// A database migrated only up to schema version `max` (migration tests).
    #[cfg(test)]
    pub(crate) fn open_at_version(path: &Path, max: i64) -> DbResult<Store> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let mut store = Store { conn };
        store.migrate_to(max)?;
        Ok(store)
    }

    fn init(conn: Connection) -> DbResult<Store> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // Deleted history should really be gone from the file.
        conn.pragma_update(None, "secure_delete", "ON")?;
        // 0.9.0: sync runs on its own connection on a worker thread; wait for the other one.
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        let mut store = Store { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&mut self) -> DbResult<()> {
        self.migrate_to(SCHEMA_VERSION)
    }

    /// Migrates up to schema version `max` (tests stop at an older version to fill it with data).
    fn migrate_to(&mut self, max: i64) -> DbResult<()> {
        let version: i64 = self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version < 1 && max >= 1 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(SCHEMA_V1)?;
            tx.pragma_update(None, "user_version", 1)?;
            tx.commit()?;
        }
        if version < 2 && max >= 2 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(SCHEMA_V2)?;
            tx.pragma_update(None, "user_version", 2)?;
            tx.commit()?;
        }
        if version < 3 && max >= 3 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(SCHEMA_V3)?;
            // Move an allowlist from an older settings record into the table.
            let old: Option<String> =
                tx.query_row("SELECT value FROM kv WHERE key = 'settings'", [], |r| r.get(0)).optional()?;
            if let Some(json) = old {
                let hosts = serde_json::from_str::<serde_json::Value>(&json)
                    .ok()
                    .and_then(|v| v.get("adblockAllowlist").cloned())
                    .and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
                    .unwrap_or_default();
                for h in hosts.iter().filter_map(|h| crate::blocker::normalize_host(h)) {
                    tx.execute("INSERT OR IGNORE INTO adblock_allowlist(host, added) VALUES (?1, 0)", [h])?;
                }
            }
            tx.pragma_update(None, "user_version", 3)?;
            tx.commit()?;
        }
        if version < 4 && max >= 4 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(SCHEMA_V4)?;
            tx.pragma_update(None, "user_version", 4)?;
            tx.commit()?;
        }
        if version < 5 && max >= 5 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(SCHEMA_V5)?;
            tx.pragma_update(None, "user_version", 5)?;
            tx.commit()?;
        }
        if version < 6 && max >= 6 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(SCHEMA_V6)?;
            tx.execute_batch(&sync_triggers())?;
            tx.pragma_update(None, "user_version", 6)?;
            tx.commit()?;
        }
        if version < 7 && max >= 7 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(crate::scripts_store::SCHEMA_V7)?;
            tx.pragma_update(None, "user_version", 7)?;
            tx.commit()?;
        }
        // 0.14.0: the VPN profiles (local only, no sync triggers).
        if version < 8 && max >= 8 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(crate::vpn::SCHEMA_V8)?;
            tx.pragma_update(None, "user_version", 8)?;
            tx.commit()?;
        } else if version >= 8 && max >= 8 {
            crate::vpn::upgrade_v8(&self.conn)?;
        }
        // 0.15.0: the downloads list moves from the `downloads` kv record into a table (paging
        // for krunk://downloads; thousands of entries).
        if version < 9 && max >= 9 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(crate::downloads::SCHEMA_V9)?;
            crate::downloads::upgrade_v9(&tx)?;
            tx.pragma_update(None, "user_version", 9)?;
            tx.commit()?;
        }
        // 0.15.0: session logs (local only, no sync triggers).
        if version < 10 && max >= 10 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(crate::sessionlog::SCHEMA_V10)?;
            tx.pragma_update(None, "user_version", 10)?;
            tx.commit()?;
        }
        // 0.23.0 / Android 0.8.0: each visit names the device it was made on (per-device history).
        if version < 11 && max >= 11 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(crate::history::SCHEMA_V11)?;
            tx.execute_batch(&crate::history::SCHEMA_V11_TRIGGERS.replace("@TRACK", TRACKING).replace("@NOW", NOW_MS))?;
            crate::history::upgrade_v11(&tx)?;
            tx.pragma_update(None, "user_version", 11)?;
            tx.commit()?;
        }
        // 0.25.5: history in rank order, so the address bar's matches stop at the first few
        // instead of sorting the whole table on every keystroke.
        if version < 12 && max >= 12 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(crate::history::SCHEMA_V12)?;
            tx.pragma_update(None, "user_version", 12)?;
            tx.commit()?;
        }
        // 0.35.0: visit types, frecency, input history (local only, no sync triggers) and the
        // HTTPS-First exceptions. Every page gets its frecency from its visits once here.
        if version < 13 && max >= 13 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(crate::history::SCHEMA_V13)?;
            tx.execute_batch(crate::https_first::SCHEMA)?;
            crate::history::recompute_all_frecency(&tx)?;
            tx.pragma_update(None, "user_version", 13)?;
            tx.commit()?;
        }
        // 0.36.0: each tab's back/forward list and the closed tabs and windows (local only, no
        // sync triggers).
        if version < 14 && max >= 14 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(crate::tabs::history::SCHEMA_V14)?;
            tx.pragma_update(None, "user_version", 14)?;
            tx.commit()?;
        }
        Ok(())
    }

    pub fn kv_get(&self, key: &str) -> DbResult<Option<String>> {
        self.conn.query_row("SELECT value FROM kv WHERE key = ?1", [key], |r| r.get(0)).optional()
    }

    pub fn kv_set(&self, key: &str, value: &str) -> DbResult<()> {
        self.conn.execute(
            "INSERT INTO kv(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Writes several rows in one transaction: all of them or none. For rows that only make
    /// sense together (Krunk for Android's session with its per-tab states, 0.1.1).
    pub fn kv_set_many(&mut self, entries: &[(&str, &str)]) -> DbResult<()> {
        let tx = self.conn.transaction()?;
        for (key, value) in entries {
            tx.execute(
                "INSERT INTO kv(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
        }
        tx.commit()
    }

    pub fn kv_delete(&self, key: &str) -> DbResult<()> {
        self.conn.execute("DELETE FROM kv WHERE key = ?1", [key])?;
        Ok(())
    }

    /// Loads settings; a missing or corrupt record yields valid defaults.
    pub fn load_settings(&self) -> DbResult<Settings> {
        Ok(self.kv_get("settings")?.map(|j| Settings::from_json_lenient(&j)).unwrap_or_default())
    }

    /// Saves settings. Callers must have validated them.
    /// F-69: keys this version doesn't know and values it refused stay as stored, unless the
    /// caller changed (or marked edited) that field ([`Settings::to_json_preserving`]).
    pub fn save_settings(&self, s: &Settings) -> DbResult<()> {
        let stored = self.kv_get("settings")?;
        let json = s.to_json_preserving(stored.as_deref()).map_err(|e| DbError::ToSqlConversionFailure(Box::new(e)))?;
        self.kv_set("settings", &json)
    }

    /// Stores a host's favicon (PNG bytes, as captured from the page).
    pub fn set_favicon(&self, host: &str, png: &[u8], now: i64) -> DbResult<()> {
        if png.is_empty() || png.len() > MAX_FAVICON_BYTES || !png.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO favicons(host, png, updated) VALUES (?1, ?2, ?3)
             ON CONFLICT(host) DO UPDATE SET png = excluded.png, updated = excluded.updated",
            params![host, png, now],
        )?;
        Ok(())
    }

    pub fn favicon(&self, host: &str) -> DbResult<Option<Vec<u8>>> {
        self.conn.query_row("SELECT png FROM favicons WHERE host = ?1", [host], |r| r.get(0)).optional()
    }

    pub fn has_favicon(&self, host: &str) -> DbResult<bool> {
        Ok(self.conn.query_row("SELECT 1 FROM favicons WHERE host = ?1", [host], |_| Ok(())).optional()?.is_some())
    }

    /// Same-origin URL of a host's cached favicon, if there is one.
    pub fn favicon_url(&self, host: &str) -> DbResult<Option<String>> {
        Ok(self.has_favicon(host)?.then(|| crate::assets::favicon_url(host)))
    }

    /// All allowlisted hosts, sorted.
    pub fn allowlist(&self) -> DbResult<Vec<String>> {
        let mut stmt = self.conn.prepare_cached("SELECT host FROM adblock_allowlist ORDER BY host")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect()
    }

    /// Adds a host (normalized; invalid names are rejected). Returns the
    /// stored form.
    pub fn allowlist_add(&self, host: &str, now: i64) -> DbResult<String> {
        let h = crate::blocker::normalize_host(host)
            .ok_or_else(|| DbError::InvalidParameterName("Not a valid host name".into()))?;
        self.conn.execute("INSERT OR IGNORE INTO adblock_allowlist(host, added) VALUES (?1, ?2)", params![h, now])?;
        Ok(h)
    }

    pub fn allowlist_remove(&self, host: &str) -> DbResult<bool> {
        let Some(h) = crate::blocker::normalize_host(host) else { return Ok(false) };
        Ok(self.conn.execute("DELETE FROM adblock_allowlist WHERE host = ?1", [h])? > 0)
    }

    /// "Never save passwords" list: exact origins (`scheme://host[:port]`).
    pub fn never_save(&self, origin: &str) -> DbResult<bool> {
        Ok(self
            .conn
            .query_row("SELECT 1 FROM vault_never WHERE origin = ?1", [origin], |_| Ok(()))
            .optional()?
            .is_some())
    }

    pub fn never_save_add(&self, origin: &str, now: i64) -> DbResult<()> {
        let o =
            crate::urlclean::origin_of(origin).ok_or_else(|| DbError::InvalidParameterName("Not an origin".into()))?;
        self.conn.execute("INSERT OR IGNORE INTO vault_never(origin, added) VALUES (?1, ?2)", params![o, now])?;
        Ok(())
    }

    pub fn never_save_remove(&self, origin: &str) -> DbResult<()> {
        self.conn.execute("DELETE FROM vault_never WHERE origin = ?1", [origin])?;
        Ok(())
    }

    pub fn never_save_list(&self) -> DbResult<Vec<String>> {
        let mut stmt = self.conn.prepare_cached("SELECT origin FROM vault_never ORDER BY origin")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect()
    }

    /// Persisted unlock rate limiter (failure count and time; no secrets).
    pub fn load_rate_limiter(&self) -> DbResult<crate::vault::RateLimiter> {
        Ok(self.kv_get("vault_rate")?.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default())
    }

    pub fn save_rate_limiter(&self, r: &crate::vault::RateLimiter) -> DbResult<()> {
        let json = serde_json::to_string(r).map_err(|e| DbError::ToSqlConversionFailure(Box::new(e)))?;
        self.kv_set("vault_rate", &json)
    }

    /// Deletes every stored favicon and returns how many there were. The table has one row per
    /// visited host, so clearing the browsing history has to clear it too (Krunk for Android
    /// does, 0.1.1); icons come back when their sites are visited again.
    pub fn clear_favicons(&self) -> DbResult<usize> {
        self.conn.execute("DELETE FROM favicons", [])
    }

    /// Reclaims space after large deletions.
    pub fn vacuum(&self) -> DbResult<()> {
        self.conn.execute_batch("VACUUM")
    }
}

#[cfg(test)]
impl Store {
    pub(crate) fn kv_set_meta(&self, key: &str, value: &str) {
        self.conn.execute("INSERT OR REPLACE INTO sync_meta(key, value) VALUES (?1, ?2)", params![key, value]).unwrap();
    }
}

/// Escapes `%`, `_` and `\` for a `LIKE ... ESCAPE '\'` pattern.
pub(crate) fn like_pattern(text: &str) -> String {
    let mut p = String::with_capacity(text.len() + 2);
    p.push('%');
    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            p.push('\\');
        }
        p.push(c);
    }
    p.push('%');
    p
}

/// Current time in Unix milliseconds.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_ymd_is_civil_utc() {
        assert_eq!(date_ymd(0), "1970-01-01");
        assert_eq!(date_ymd(1_794_000_000_000), "2026-11-06");
        assert_eq!(date_ymd(951_782_400_000), "2000-02-29");
    }

    #[test]
    fn opens_and_migrates_idempotently() {
        let dir = std::env::temp_dir().join(format!("lb-store-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("browser.db");
        {
            let s = Store::open(&path).unwrap();
            s.kv_set("a", "1").unwrap();
        }
        let s = Store::open(&path).unwrap();
        assert_eq!(s.kv_get("a").unwrap().as_deref(), Some("1"));
        drop(s);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn settings_persist() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.load_settings().unwrap(), Settings::default());
        let custom = Settings { https_only: true, tab_sleep_minutes: 12, ..Settings::default() };
        s.save_settings(&custom).unwrap();
        assert_eq!(s.load_settings().unwrap(), custom);
        s.kv_set("settings", "{broken").unwrap();
        assert_eq!(s.load_settings().unwrap(), Settings::default());
    }

    #[test]
    fn allowlist_crud() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.allowlist_add("WWW.Example.com", 1).unwrap(), "www.example.com");
        assert_eq!(s.allowlist_add("*.news.org", 1).unwrap(), "news.org");
        s.allowlist_add("news.org", 2).unwrap();
        assert!(s.allowlist_add("bad host", 1).is_err());
        assert_eq!(s.allowlist().unwrap(), ["news.org", "www.example.com"]);
        assert!(s.allowlist_remove("NEWS.org").unwrap());
        assert!(!s.allowlist_remove("news.org").unwrap());
        assert_eq!(s.allowlist().unwrap(), ["www.example.com"]);
    }

    #[test]
    fn v3_migrates_settings_allowlist() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(SCHEMA_V1).unwrap();
        c.execute_batch(SCHEMA_V2).unwrap();
        c.pragma_update(None, "user_version", 2).unwrap();
        c.execute(
            "INSERT INTO kv(key, value) VALUES ('settings', ?1)",
            [r#"{"adblockAllowlist":["Shop.example","not valid"],"httpsOnly":true}"#],
        )
        .unwrap();
        let s = Store::init(c).unwrap();
        assert_eq!(s.allowlist().unwrap(), ["shop.example"]);
        assert!(s.load_settings().unwrap().https_only, "other settings kept");
    }

    #[test]
    fn never_save_list_and_rate_limiter() {
        let s = Store::open_in_memory().unwrap();
        s.never_save_add("https://bank.example/login?x=1", 1).unwrap();
        assert!(s.never_save("https://bank.example").unwrap());
        assert!(!s.never_save("https://bank.example:8443").unwrap());
        assert!(s.never_save_add("data:text/html,x", 1).is_err());
        assert_eq!(s.never_save_list().unwrap(), ["https://bank.example"]);
        s.never_save_remove("https://bank.example").unwrap();
        assert!(s.never_save_list().unwrap().is_empty());

        let mut r = s.load_rate_limiter().unwrap();
        assert_eq!(r.failures, 0);
        r.record_failure(5000);
        r.record_failure(6000);
        s.save_rate_limiter(&r).unwrap();
        let back = s.load_rate_limiter().unwrap();
        assert_eq!(back, r);
        assert_eq!(back.wait_ms(6000), 2000, "delay survives a restart");
    }

    #[test]
    fn like_escaping() {
        assert_eq!(like_pattern("50%_a\\b"), "%50\\%\\_a\\\\b%");
    }

    #[test]
    fn favicons_only_accept_png() {
        let s = Store::open_in_memory().unwrap();
        s.set_favicon("a.com", b"<svg onload=alert(1)>", 1).unwrap();
        assert_eq!(s.favicon("a.com").unwrap(), None);
        assert_eq!(s.favicon_url("a.com").unwrap(), None);
        let png = b"\x89PNG\r\n\x1a\nxyz";
        s.set_favicon("a.com", png, 1).unwrap();
        assert_eq!(s.favicon("a.com").unwrap().as_deref(), Some(&png[..]));
        assert_eq!(s.favicon_url("a.com").unwrap().as_deref(), Some("/favicon?host=a.com"));
        s.set_favicon("big.com", &[png.as_slice(), &[0u8; MAX_FAVICON_BYTES]].concat(), 1).unwrap();
        assert_eq!(s.favicon("big.com").unwrap(), None);
    }

    #[test]
    fn migrates_v1_database() {
        let dir = std::env::temp_dir().join(format!("lb-migrate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("old.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(SCHEMA_V1).unwrap();
            c.pragma_update(None, "user_version", 1).unwrap();
            c.execute(
                "INSERT INTO urls(url, title, visit_count, last_visit) VALUES ('https://a.example/', 'A', 1, 5)",
                [],
            )
            .unwrap();
        }
        let s = Store::open(&path).unwrap();
        assert_eq!(s.last_visit("https://a.example/").unwrap(), Some(5), "data kept");
        s.set_favicon("a.example", b"\x89PNG\r\n\x1a\n", 1).unwrap();
        let v: i64 = s.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        drop(s);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // ---------------------------------------------------------------- v6 (0.9.0, sync S5)

    /// A copy of a frozen fixture in a fresh temporary folder.
    fn fixture_copy(name: &str, tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("lb-fixture-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/storage").join(name);
        let path = dir.join("browser.db");
        std::fs::copy(src, &path).unwrap();
        (dir, path)
    }

    fn count(s: &Store, sql: &str) -> i64 {
        s.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn a_0_8_0_database_migrates_to_v6_without_losing_anything() {
        let (dir, path) = fixture_copy("browser-v5-0.8.0.db", "v5");
        {
            let c = Connection::open(&path).unwrap();
            let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
            assert_eq!(v, 5, "the fixture is a 0.8.0 (v5) database");
        }
        let s = Store::open(&path).unwrap();
        assert_eq!(count(&s, "PRAGMA user_version"), SCHEMA_VERSION);
        // Every row is still there.
        assert_eq!(count(&s, "SELECT count(*) FROM bookmarks"), 11);
        assert_eq!(count(&s, "SELECT count(*) FROM urls"), 3);
        assert_eq!(count(&s, "SELECT count(*) FROM visits"), 6);
        assert_eq!(count(&s, "SELECT count(*) FROM tiles"), 3);
        assert_eq!(s.allowlist().unwrap(), vec!["example.org".to_string()]);
        assert_eq!(s.never_save_list().unwrap(), vec!["https://never.example".to_string()]);
        assert_eq!(s.permission("http://localhost:8094", "lna").unwrap(), Some(true));
        assert!(s.favicon("example.com").unwrap().is_some());
        assert_eq!(s.load_settings().unwrap().homepage, "https://start.example/");
        assert!(s.kv_get("session").unwrap().unwrap().contains("https://example.com/"));
        let tree = s.bookmark_tree().unwrap();
        assert_eq!(tree.len(), 2);
        // Guids: the roots fixed, every other one 16 random bytes, all unique; modified = added.
        let root = |id: i64| -> Vec<u8> {
            s.conn.query_row("SELECT guid FROM bookmarks WHERE id = ?1", [id], |r| r.get(0)).unwrap()
        };
        assert_eq!(root(BOOKMARKS_BAR), ROOT_GUID_BAR.to_vec());
        assert_eq!(root(OTHER_BOOKMARKS), ROOT_GUID_OTHER.to_vec());
        assert_eq!(count(&s, "SELECT count(DISTINCT guid) FROM bookmarks WHERE length(guid) = 16"), 11);
        assert_eq!(count(&s, "SELECT count(*) FROM bookmarks WHERE modified <> added"), 0);
        // The sync tables exist and are empty; nothing was queued (sync is off).
        for t in ["sync_items", "sync_queue", "sync_meta"] {
            assert_eq!(count(&s, &format!("SELECT count(*) FROM {t}")), 0, "{t}");
        }
        // Reopening is a no-op.
        drop(s);
        let s = Store::open(&path).unwrap();
        assert_eq!(count(&s, "SELECT count(DISTINCT guid) FROM bookmarks"), 11);
        drop(s);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn new_bookmarks_get_guids_and_raw_inserts_without_one_fail() {
        let mut s = Store::open_in_memory().unwrap();
        let a = s.add_bookmark(BOOKMARKS_BAR, "A", "https://a.example/").unwrap();
        let f = s.add_folder(OTHER_BOOKMARKS, "F").unwrap();
        let g = |id: i64| -> Vec<u8> {
            s.conn.query_row("SELECT guid FROM bookmarks WHERE id = ?1", [id], |r| r.get(0)).unwrap()
        };
        assert_eq!(g(a).len(), 16);
        assert_ne!(g(a), g(f));
        assert_eq!(g(BOOKMARKS_BAR), ROOT_GUID_BAR.to_vec(), "a new database gets the fixed root guids too");
        let raw = s.conn.execute(
            "INSERT INTO bookmarks(parent, is_folder, title, url, position, added) VALUES (1, 0, 'x', 'https://x.example/', 9, 0)",
            [],
        );
        assert!(raw.is_err(), "an insert without a guid is refused");
        // An edit and a move update `modified`.
        s.conn.execute("UPDATE bookmarks SET modified = 0", []).unwrap();
        s.edit_bookmark(a, "A2", None).unwrap();
        s.move_bookmark(f, BOOKMARKS_BAR, 0).unwrap();
        assert_eq!(count(&s, "SELECT count(*) FROM bookmarks WHERE modified > 0"), 2);
    }

    fn queue(s: &Store) -> Vec<(String, String)> {
        let mut st =
            s.conn.prepare("SELECT collection, natural_key FROM sync_queue ORDER BY collection, natural_key").unwrap();
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.collect::<DbResult<_>>().unwrap()
    }

    fn guid_hex(s: &Store, id: i64) -> String {
        s.conn.query_row("SELECT lower(hex(guid)) FROM bookmarks WHERE id = ?1", [id], |r| r.get(0)).unwrap()
    }

    /// 0.10.0: page titles are collected by URL and written in one batch on a worker's own
    /// connection (`Store::set_titles`). With sync on, each changed URL is queued once for the
    /// history collection, however often its title changed; private pages never reach the batch.
    #[test]
    fn batched_titles_on_a_second_connection_queue_history_once_per_url() {
        let path = std::env::temp_dir().join(format!("krunk-titles-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let ui = Store::open(&path).unwrap();
        ui.sync_set_tracking(true).unwrap();
        ui.record_visit("https://a.example/", "A", 1).unwrap();
        ui.record_visit("https://b.example/", "B", 2).unwrap();
        ui.conn.execute("DELETE FROM sync_queue", []).unwrap();
        // What the app's collector hands over: one entry per URL (a BTreeMap), the latest title.
        let mut collected = std::collections::BTreeMap::new();
        for (u, t) in
            [("https://a.example/", "(1) A"), ("https://a.example/", "(2) A"), ("https://b.example/", "(1) B")]
        {
            if let Some(clean) = crate::history::visit_url(u, false) {
                collected.insert(clean, t.to_string());
            }
        }
        assert!(
            crate::history::visit_url("https://private.example/", true).is_none(),
            "private pages are never collected"
        );
        let titles: Vec<(String, String)> = collected.into_iter().collect();
        let mut worker = Store::open(&path).unwrap();
        worker.set_titles(&titles).unwrap();
        worker.set_titles(&titles).unwrap();
        assert_eq!(
            queue(&ui),
            vec![
                ("history".to_string(), "https://a.example/".to_string()),
                ("history".into(), "https://b.example/".into())
            ]
        );
        let all = ui.query_history("", None, 10).unwrap();
        assert!(all.iter().any(|e| e.url == "https://a.example/" && e.title == "(2) A"));
        drop((ui, worker));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn changes_are_queued_only_while_sync_tracks_them() {
        let mut s = Store::open_in_memory().unwrap();
        // Sync off: nothing is queued, whatever changes.
        let a = s.add_bookmark(BOOKMARKS_BAR, "A", "https://a.example/").unwrap();
        s.record_visit("https://h.example/", "H", 5).unwrap();
        s.pin_site("https://p.example/", "P").unwrap();
        s.allowlist_add("allow.example", 1).unwrap();
        s.never_save_add("https://n.example/", 1).unwrap();
        s.save_settings(&Settings::default()).unwrap();
        s.kv_set("session", "{}").unwrap();
        assert!(queue(&s).is_empty(), "sync off: no queue");

        s.kv_set_meta("track", "1");
        let folder = s.add_folder(BOOKMARKS_BAR, "F").unwrap();
        let child = s.add_bookmark(folder, "C", "https://c.example/").unwrap();
        s.edit_bookmark(a, "A renamed", None).unwrap();
        s.record_visit("https://h.example/", "H", 6).unwrap();
        s.pin_site("https://p2.example/", "P2").unwrap();
        s.allowlist_add("allow2.example", 2).unwrap();
        s.never_save_add("https://n2.example/", 2).unwrap();
        let st = Settings { homepage: "https://home.example/".into(), ..Default::default() };
        s.save_settings(&st).unwrap();
        s.kv_set("session", r#"{"tabs":[]}"#).unwrap();
        let (fa, fc, ff) = (guid_hex(&s, a), guid_hex(&s, child), guid_hex(&s, folder));
        let mut want = vec![
            ("allowlist".to_string(), "allow2.example".to_string()),
            ("bookmarks".into(), fa.clone()),
            ("bookmarks".into(), fc.clone()),
            ("bookmarks".into(), ff.clone()),
            ("history".into(), "https://h.example/".into()),
            ("never_save".into(), "https://n2.example".into()),
            ("pins".into(), "https://p2.example/".into()),
            ("settings".into(), "*".into()),
            ("tabs".into(), "*".into()),
        ];
        want.sort();
        assert_eq!(queue(&s), want);

        // Deleting a folder queues it and its children (the foreign-key cascade fires the trigger).
        s.conn.execute("DELETE FROM sync_queue", []).unwrap();
        s.delete_bookmark(folder).unwrap();
        let mut got: Vec<String> = queue(&s).into_iter().map(|q| q.1).collect();
        got.sort();
        let mut both = vec![fc.clone(), ff.clone()];
        both.sort();
        assert_eq!(got, both);

        // A move queues the moved item and only the siblings whose place changed.
        s.conn.execute("DELETE FROM sync_queue", []).unwrap();
        let b = s.add_bookmark(BOOKMARKS_BAR, "B", "https://b.example/").unwrap();
        let c = s.add_bookmark(BOOKMARKS_BAR, "C", "https://c2.example/").unwrap();
        s.conn.execute("DELETE FROM sync_queue", []).unwrap();
        s.move_bookmark(c, BOOKMARKS_BAR, 1).unwrap();
        let mut got: Vec<String> = queue(&s).into_iter().map(|q| q.1).collect();
        got.sort();
        let mut moved = vec![guid_hex(&s, b), guid_hex(&s, c)];
        moved.sort();
        assert_eq!(got, moved, "a ({}) kept its place and isn't queued", fa);

        // History deletion queues the URL; clearing the queue, then applying remote changes
        // (`applying`) queues nothing.
        s.conn.execute("DELETE FROM sync_queue", []).unwrap();
        s.delete_url("https://h.example/").unwrap();
        assert_eq!(queue(&s), vec![("history".to_string(), "https://h.example/".to_string())]);
        s.conn.execute("DELETE FROM sync_queue", []).unwrap();
        s.kv_set_meta("applying", "1");
        s.add_bookmark(OTHER_BOOKMARKS, "Remote", "https://r.example/").unwrap();
        s.allowlist_remove("allow2.example").unwrap();
        assert!(queue(&s).is_empty(), "remote changes are not queued again");
        s.conn.execute("DELETE FROM sync_meta WHERE key = 'applying'", []).unwrap();
        s.allowlist_remove("allow.example").unwrap();
        assert_eq!(queue(&s), vec![("allowlist".to_string(), "allow.example".to_string())]);
    }
}

/// F-66 and F-69 (Android 0.6.0): multi-statement writes are all-or-nothing, and settings
/// survive values this version can't read.
#[cfg(test)]
mod f66_f69_tests {
    use super::*;
    use crate::settings::{SearchEngine, Settings, Theme};

    fn count(s: &Store, sql: &str) -> i64 {
        s.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// A trigger that makes the statement it names fail, as a full disk or a crash would.
    fn fail_on(s: &Store, sql: &str) {
        s.conn.execute_batch(sql).unwrap();
    }

    #[test]
    fn record_visit_failing_at_the_visit_leaves_no_url_row() {
        let s = Store::open_in_memory().unwrap();
        fail_on(&s, "CREATE TEMP TRIGGER f BEFORE INSERT ON visits BEGIN SELECT RAISE(ABORT, 'injected'); END;");
        assert!(s.record_visit("https://a.example/", "A", 5).is_err());
        assert_eq!(count(&s, "SELECT count(*) FROM urls"), 0, "no URL without its visit");
        // An existing URL keeps its count too.
        s.conn.execute_batch("DROP TRIGGER f").unwrap();
        s.record_visit("https://a.example/", "A", 5).unwrap();
        fail_on(&s, "CREATE TEMP TRIGGER f BEFORE INSERT ON visits BEGIN SELECT RAISE(ABORT, 'injected'); END;");
        assert!(s.record_visit("https://a.example/", "A", 6).is_err());
        assert_eq!(count(&s, "SELECT visit_count FROM urls"), 1);
        assert_eq!(count(&s, "SELECT last_visit FROM urls"), 5);
    }

    #[test]
    fn reorder_tiles_failing_part_way_keeps_the_old_order() {
        let s = Store::open_in_memory().unwrap();
        s.pin_site("https://a.example/", "A").unwrap();
        s.pin_site("https://b.example/", "B").unwrap();
        fail_on(
            &s,
            "CREATE TEMP TRIGGER f BEFORE UPDATE ON tiles WHEN new.url = 'https://a.example/'
             BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        );
        let urls = vec!["https://b.example/".to_string(), "https://a.example/".to_string()];
        assert!(s.reorder_tiles(&urls).is_err());
        let order: Vec<String> = s.pinned_tiles(10).unwrap().into_iter().map(|t| t.url).collect();
        assert_eq!(order, vec!["https://a.example/", "https://b.example/"], "b's move was rolled back");
    }

    #[test]
    fn edit_tile_failing_keeps_the_tile_it_would_replace() {
        let s = Store::open_in_memory().unwrap();
        s.pin_site("https://a.example/", "A").unwrap();
        s.pin_site("https://b.example/", "B").unwrap();
        fail_on(&s, "CREATE TEMP TRIGGER f BEFORE UPDATE ON tiles BEGIN SELECT RAISE(ABORT, 'injected'); END;");
        assert!(s.edit_tile("https://a.example/", "https://b.example/", "A2").is_err());
        assert_eq!(count(&s, "SELECT count(*) FROM tiles"), 2, "b was not deleted");
    }

    #[test]
    fn toggle_bookmark_failing_part_way_removes_none() {
        let mut s = Store::open_in_memory().unwrap();
        let first = s.add_bookmark(BOOKMARKS_BAR, "A", "https://a.example/").unwrap();
        s.add_bookmark(OTHER_BOOKMARKS, "A again", "https://a.example/").unwrap();
        fail_on(
            &s,
            &format!(
                "CREATE TEMP TRIGGER f BEFORE DELETE ON bookmarks WHEN old.id <> {first}
                 BEGIN SELECT RAISE(ABORT, 'injected'); END;"
            ),
        );
        assert!(s.toggle_bookmark("https://a.example/", "A").is_err());
        assert_eq!(s.bookmarks_for_url("https://a.example/").unwrap().len(), 2, "both bookmarks still there");
        s.conn.execute_batch("DROP TRIGGER f").unwrap();
        assert!(!s.toggle_bookmark("https://a.example/", "A").unwrap());
        assert!(s.bookmarks_for_url("https://a.example/").unwrap().is_empty());
        assert!(s.toggle_bookmark("https://a.example/", "A").unwrap());
    }

    fn stored(s: &Store) -> serde_json::Value {
        serde_json::from_str(&s.kv_get("settings").unwrap().unwrap()).unwrap()
    }

    #[test]
    fn an_unknown_key_round_trips() {
        let s = Store::open_in_memory().unwrap();
        s.kv_set(
            "settings",
            r#"{"homepage":"https://h.example/","fromTheFuture":{"x":1},"appearance":{"newKnob":true}}"#,
        )
        .unwrap();
        let mut st = s.load_settings().unwrap();
        assert_eq!(st.homepage, "https://h.example/");
        assert!(st.preserved.unknown.contains_key("fromTheFuture"));
        st.https_only = !st.https_only;
        s.save_settings(&st).unwrap();
        let v = stored(&s);
        assert_eq!(v["fromTheFuture"], serde_json::json!({"x": 1}));
        assert_eq!(v["appearance"]["newKnob"], serde_json::json!(true));
        assert_eq!(v["httpsOnly"], serde_json::json!(st.https_only));
    }

    #[test]
    fn a_newer_value_keeps_the_other_fields_and_is_written_back_raw() {
        let s = Store::open_in_memory().unwrap();
        s.kv_set(
            "settings",
            r#"{"searchEngine":"engineFromTheFuture","homepage":"https://h.example/","theme":"dark","appearance":{"tabShape":"hexagon"}}"#,
        )
        .unwrap();
        let st = s.load_settings().unwrap();
        assert_eq!(st.homepage, "https://h.example/", "not reset");
        assert_eq!(st.theme, Theme::Dark, "not reset");
        assert_eq!(st.search_engine, Settings::default().search_engine, "falls back in memory");
        assert_eq!(st.preserved.invalid.get("searchEngine"), Some(&serde_json::json!("engineFromTheFuture")));
        assert!(st.preserved.invalid.contains_key("appearance.tabShape"));
        // Saving another change never writes the fallback over the newer value.
        let mut changed = st.clone();
        changed.homepage = "https://other.example/".into();
        s.save_settings(&changed).unwrap();
        let v = stored(&s);
        assert_eq!(v["searchEngine"], "engineFromTheFuture");
        assert_eq!(v["appearance"]["tabShape"], "hexagon");
        assert_eq!(v["homepage"], "https://other.example/");
        // A fresh Settings (as the Windows settings page sends) keeps them too.
        let page = Settings { homepage: "https://third.example/".into(), theme: Theme::Dark, ..Settings::default() };
        s.save_settings(&page).unwrap();
        assert_eq!(stored(&s)["searchEngine"], "engineFromTheFuture");
    }

    #[test]
    fn a_user_who_picks_the_shown_default_gets_it_stored() {
        let s = Store::open_in_memory().unwrap();
        s.kv_set("settings", r#"{"searchEngine":"engineFromTheFuture"}"#).unwrap();
        let mut st = s.load_settings().unwrap();
        st.search_engine = SearchEngine::Google; // the value already shown
        st.mark_edited("searchEngine");
        s.save_settings(&st).unwrap();
        assert_eq!(stored(&s)["searchEngine"], serde_json::to_value(SearchEngine::Google).unwrap());
        assert!(s.load_settings().unwrap().preserved.invalid.is_empty());
        // A changed value needs no mark.
        s.kv_set("settings", r#"{"searchEngine":"engineFromTheFuture"}"#).unwrap();
        let mut st = s.load_settings().unwrap();
        st.search_engine = SearchEngine::DuckDuckGo;
        s.save_settings(&st).unwrap();
        assert_eq!(stored(&s)["searchEngine"], serde_json::to_value(SearchEngine::DuckDuckGo).unwrap());
    }

    #[test]
    fn an_invalid_value_from_validation_stays_stored() {
        let s = Store::open_in_memory().unwrap();
        s.kv_set("settings", r#"{"homepage":"not a url","theme":"light"}"#).unwrap();
        let st = s.load_settings().unwrap();
        assert_eq!(st.homepage, Settings::default().homepage);
        assert_eq!(st.theme, Theme::Light);
        s.save_settings(&st).unwrap();
        assert_eq!(stored(&s)["homepage"], "not a url", "never written back as a reset");
    }

    #[test]
    fn retired_keys_are_still_migrated_and_dropped() {
        let s = Store::open_in_memory().unwrap();
        s.kv_set("settings", r#"{"showBookmarksBar":false}"#).unwrap();
        let st = s.load_settings().unwrap();
        assert_eq!(st.bookmarks_bar, crate::settings::BookmarksBar::Never);
        s.save_settings(&st).unwrap();
        assert!(stored(&s).get("showBookmarksBar").is_none());
    }
}
