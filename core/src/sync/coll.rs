//! The AK collections (PROTOCOL §9.5): what each one pushes from local state, how a remote
//! record merges into local state, and the bookmark tree repair.
//!
//! **Natural keys** (the input of the record id, UTF-8): a bookmark's guid as 32 lowercase hex
//! characters; a history entry's normalized URL (§9.6); a setting's name; a pin's URL; an
//! allowlisted host; a device id for `tabs` and `device_meta`.
//!
//! **Conflicts.** A local change that wasn't pushed yet competes with a remote version by time:
//! the change's time (a bookmark's `modified`, else when it was queued) as an HLC value against
//! the record's `ver`; ties go to the higher `dev`. Bookmarks do this per field group: position
//! (parent, sort) and text (title, url) carry their own versions inside the record. History
//! never conflicts: visits are a union.

use super::envelope::RecordPlain;
use super::fracidx;
use super::hlc;
use super::local::{self, SyncItem};
use super::normalize::history_key;
use crate::settings::Settings;
use crate::storage::{DbResult, OTHER_BOOKMARKS, ROOT_GUID_BAR, ROOT_GUID_OTHER};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// The AK collections this version syncs, in the order a first sync pushes them.
pub const AK: [&str; 7] = ["device_meta", "settings", "allowlist", "pins", "bookmarks", "history", "tabs"];

/// The settings that travel (PLAN §5.5, with 0.9.0's names). Everything else is per device.
pub const SYNCED_SETTINGS: [&str; 21] = [
    "searchEngine",
    "customSearchUrl",
    "startup",
    "homepage",
    "bookmarksBar",
    "adblockEnabled",
    "filterLists",
    "customLists",
    // 0.9.0: the protection level (blockThirdPartyCookies is derived from it on each device).
    "protection",
    "httpsOnly",
    // 0.35.0 (Krunk for Android keeps it as stored: Gecko has its own HTTPS-First).
    "httpsFirst",
    "sendDnt",
    "sendGpc",
    "stripTrackingParams",
    "clearOnExit",
    "engineSecurityComponents",
    "vaultAutolockMinutes",
    "offerSavePasswords",
    "askWhereToSave",
    "defaultZoom",
    "theme",
];

/// At most this many history entries are kept on the server; a first sync uploads the last 90
/// days, at most this many URLs (PROTOCOL §10.5).
pub const HISTORY_MAX: usize = 20_000;
pub const HISTORY_FIRST_DAYS: i64 = 90;
const VISITS_KEPT: usize = 20;
const TABS_MAX: usize = 500;

/// Per-run facts the collections need.
pub struct Ctx<'a> {
    pub device_id: &'a str,
    pub dev_short: u16,
    pub now_ms: i64,
    /// This device's name for `device_meta` (until renamed in krunk://sync).
    pub device_name: &'a str,
    /// The first sync of this device (bookmarks are matched by place and title, §10.5).
    pub initial: bool,
}

/// What changed locally by applying remote records (the app refreshes those parts).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Changed {
    pub bookmarks: bool,
    pub history: bool,
    pub settings: bool,
    pub pins: bool,
    pub allowlist: bool,
    pub tabs: bool,
    pub devices: bool,
}

impl Changed {
    pub fn any(&self) -> bool {
        self.bookmarks || self.history || self.settings || self.pins || self.allowlist || self.tabs || self.devices
    }
}

pub fn data_hash(v: &Value) -> String {
    let h = super::crypto::sha256(&[v.to_string().as_bytes()]);
    super::envelope::b64(&h[..16])
}

/// A remote record wins over a local change made at `local_ms`.
fn remote_wins(remote: &RecordPlain, local_ms: i64, my_dev: u16) -> bool {
    let local = hlc::encode(local_ms.max(0) as u64, 0);
    remote.ver > local || (remote.ver == local && remote.dev > my_dev)
}

fn queued_at(conn: &Connection, c: &str, raw: &str) -> DbResult<Option<i64>> {
    conn.query_row(
        "SELECT enqueued_at FROM sync_queue WHERE collection = ?1 AND natural_key = ?2",
        params![c, raw],
        |r| r.get(0),
    )
    .optional()
}

// ---- Keys ----------------------------------------------------------------------------------------

/// The natural keys a queue entry stands for.
pub fn expand(c: &str, raw: &str, ctx: &Ctx) -> Vec<String> {
    match c {
        "history" => history_key(raw).into_iter().collect(),
        "settings" => SYNCED_SETTINGS.iter().map(|s| s.to_string()).collect(),
        "tabs" => vec![ctx.device_id.to_string()],
        _ => vec![raw.to_string()],
    }
}

/// The natural key of a record's data (must match its id, or the record is refused).
pub fn natural_key(c: &str, data: &Value) -> Option<String> {
    let s = |k: &str| data.get(k).and_then(Value::as_str).map(str::to_string);
    match c {
        "bookmarks" => {
            s("guid").filter(|g| g.len() == 32 && g.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
        }
        "history" => s("url").and_then(|u| history_key(&u)),
        "settings" => s("key").filter(|k| SYNCED_SETTINGS.contains(&k.as_str())),
        "pins" => s("url"),
        "allowlist" => s("host"),
        "tabs" | "device_meta" => s("device"),
        _ => None,
    }
}

// ---- Local data (what a push sends) ----------------------------------------------------------------

/// The local data of an item, or `None` when it is gone here (a tombstone is pushed).
pub fn local_data(conn: &Connection, c: &str, nk: &str, item: Option<&SyncItem>, ctx: &Ctx) -> DbResult<Option<Value>> {
    match c {
        "bookmarks" => bookmark_data(conn, nk, item),
        "history" => history_data(conn, nk, item, ctx),
        "settings" => {
            // F-69: a value this version can't read (a newer version's) is not this device's to
            // change: it reports what sync last recorded, so its fallback never goes up over it.
            if settings_refused(conn)?.contains(nk) {
                if let Some(d) = item.and_then(|i| i.extra.get("data")).filter(|d| d.is_object()) {
                    return Ok(Some(d.clone()));
                }
            }
            Ok(settings_json(conn)?.get(nk).cloned().map(|v| json!({"key": nk, "value": v})))
        }
        "pins" => conn
            .query_row("SELECT title, state, position FROM tiles WHERE url = ?1", [nk], |r| {
                Ok(json!({"url": nk, "title": r.get::<_, String>(0)?, "state": if r.get::<_, i64>(1)? == 1 { "pinned" } else { "hidden" },
                    "sort": format!("{:06}", r.get::<_, i64>(2)?)}))
            })
            .optional(),
        "allowlist" => conn
            .query_row("SELECT added FROM adblock_allowlist WHERE host = ?1", [nk], |r| Ok(json!({"host": nk, "added": r.get::<_, i64>(0)?})))
            .optional(),
        "tabs" if nk == ctx.device_id => {
            let raw: Option<String> = conn.query_row("SELECT value FROM kv WHERE key = 'session'", [], |r| r.get(0)).optional()?;
            let s: crate::windows::SessionV2 = raw.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or_default();
            let mut left = TABS_MAX;
            let windows: Vec<Value> = s
                .windows
                .iter()
                .map(|w| {
                    let tabs: Vec<Value> = w.tabs.iter().take(left).map(|t| json!({"url": t.url, "title": t.title})).collect();
                    left -= tabs.len();
                    json!({"tabs": tabs, "active": w.active})
                })
                .collect();
            Ok(Some(json!({"device": nk, "updated": ctx.now_ms, "windows": windows})))
        }
        "device_meta" => {
            let names = meta_map(conn, "device_names")?;
            let name = names.get(nk).and_then(Value::as_str).map(str::to_string).or_else(|| (nk == ctx.device_id).then(|| ctx.device_name.to_string()));
            Ok(name.map(|n| json!({"device": nk, "name": n})))
        }
        _ => Ok(None),
    }
}

/// The parts of a record that must match for "nothing to push" (a tabs record differs only by
/// its time stamp otherwise).
pub fn comparable(c: &str, data: &Value) -> Value {
    let mut d = data.clone();
    if c == "tabs" {
        if let Some(o) = d.as_object_mut() {
            o.remove("updated");
        }
    }
    d
}

fn meta_map(conn: &Connection, key: &str) -> DbResult<serde_json::Map<String, Value>> {
    Ok(local::meta_get(conn, key)?
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default())
}

fn set_meta_map(conn: &Connection, key: &str, m: &serde_json::Map<String, Value>) -> DbResult<()> {
    local::meta_set(conn, key, &Value::Object(m.clone()).to_string())
}

/// The names other devices gave themselves (or were renamed to), by device id.
pub fn device_names(conn: &Connection) -> DbResult<BTreeMap<String, String>> {
    Ok(meta_map(conn, "device_names")?
        .into_iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_string())))
        .collect())
}

/// Rename a device (krunk://sync): kept and queued as its `device_meta` record.
pub fn rename_device(conn: &Connection, device_id: &str, name: &str, now_ms: i64) -> DbResult<()> {
    // Atomic (F-66): the name and its queue entry land together.
    crate::storage::atomic(conn, |tx| {
        let mut m = meta_map(tx, "device_names")?;
        m.insert(device_id.into(), Value::String(name.chars().take(64).collect()));
        set_meta_map(tx, "device_names", &m)?;
        local::enqueue(tx, "device_meta", device_id, now_ms)
    })
}

/// The open tabs of the other devices, as their `tabs` records said.
pub fn remote_tabs(conn: &Connection) -> DbResult<BTreeMap<String, Value>> {
    Ok(meta_map(conn, "remote_tabs")?.into_iter().collect())
}

/// A setting's record data (`{key, value}`) that holds the built-in default. One that no device
/// has a record of yet is not pushed in that state: it says nothing the user chose, and a fresh
/// device syncing first would otherwise reset another device's choices (found on the VM, 0.9.0).
pub fn is_default_setting(data: &Value) -> bool {
    thread_local! {
        static DEFAULTS: serde_json::Map<String, Value> =
            serde_json::to_value(Settings::default()).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default();
    }
    let (Some(k), Some(v)) = (data.get("key").and_then(Value::as_str), data.get("value")) else { return false };
    DEFAULTS.with(|d| d.get(k) == Some(v))
}

/// The settings the stored row has but this version refused (F-69).
fn settings_refused(conn: &Connection) -> DbResult<BTreeSet<String>> {
    let raw: Option<String> =
        conn.query_row("SELECT value FROM kv WHERE key = 'settings'", [], |r| r.get(0)).optional()?;
    Ok(raw.map(|r| Settings::from_json_lenient(&r).preserved.invalid.into_keys().collect()).unwrap_or_default())
}

fn settings_json(conn: &Connection) -> DbResult<serde_json::Map<String, Value>> {
    let raw: Option<String> =
        conn.query_row("SELECT value FROM kv WHERE key = 'settings'", [], |r| r.get(0)).optional()?;
    let s = raw.map(|r| Settings::from_json_lenient(&r)).unwrap_or_default();
    Ok(serde_json::to_value(&s).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default())
}

// ---- Bookmarks ---------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Bm {
    id: i64,
    parent: Option<i64>,
    is_folder: bool,
    title: String,
    url: Option<String>,
    position: i64,
    added: i64,
    modified: i64,
    guid: String,
}

fn bm_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<Bm> {
    let guid: Vec<u8> = r.get(8)?;
    Ok(Bm {
        id: r.get(0)?,
        parent: r.get(1)?,
        is_folder: r.get::<_, i64>(2)? != 0,
        title: r.get(3)?,
        url: r.get(4)?,
        position: r.get(5)?,
        added: r.get(6)?,
        modified: r.get(7)?,
        guid: hex(&guid),
    })
}

const BM_COLS: &str = "id, parent, is_folder, title, url, position, added, modified, guid";

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    s.len()
        .is_multiple_of(2)
        .then(|| (0..s.len()).step_by(2).filter_map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect::<Vec<_>>())
        .filter(|v| v.len() * 2 == s.len())
}

fn is_root_guid(g: &str) -> bool {
    g == hex(&ROOT_GUID_BAR) || g == hex(&ROOT_GUID_OTHER)
}

fn bm_by_guid(conn: &Connection, guid: &str) -> DbResult<Option<Bm>> {
    let Some(raw) = unhex(guid) else { return Ok(None) };
    conn.query_row(&format!("SELECT {BM_COLS} FROM bookmarks WHERE guid = ?1"), [raw], bm_from).optional()
}

fn bm_by_id(conn: &Connection, id: i64) -> DbResult<Option<Bm>> {
    conn.query_row(&format!("SELECT {BM_COLS} FROM bookmarks WHERE id = ?1"), [id], bm_from).optional()
}

fn children(conn: &Connection, parent: i64) -> DbResult<Vec<Bm>> {
    let mut st = conn.prepare(&format!("SELECT {BM_COLS} FROM bookmarks WHERE parent = ?1 ORDER BY position, id"))?;
    let r = st.query_map([parent], bm_from)?;
    r.collect()
}

fn all_bookmarks(conn: &Connection) -> DbResult<Vec<Bm>> {
    let mut st = conn.prepare(&format!("SELECT {BM_COLS} FROM bookmarks"))?;
    let r = st.query_map([], bm_from)?;
    r.collect()
}

fn extra_str(it: Option<&SyncItem>, path: &[&str]) -> Option<String> {
    let mut v = &it?.extra;
    for p in path {
        v = v.get(p)?;
    }
    v.as_str().map(str::to_string)
}

fn extra_u64(it: Option<&SyncItem>, path: &[&str]) -> u64 {
    let mut v = match it {
        Some(i) => &i.extra,
        None => return 0,
    };
    for p in path {
        match v.get(p) {
            Some(x) => v = x,
            None => return 0,
        }
    }
    v.as_u64().unwrap_or(0)
}

/// Gives every child of `parent` a sort key consistent with the local order (existing keys are
/// kept where they still fit); writes them into the items' `extra.sort` and queues the children
/// whose key changed. Run before a push.
pub fn prepare_folder(conn: &Connection, parent: i64, now_ms: i64) -> DbResult<()> {
    let kids = children(conn, parent)?;
    let known: Vec<Option<String>> = kids
        .iter()
        .map(|k| {
            local::item(conn, "bookmarks", &k.guid)
                .map(|i| extra_str(i.as_ref(), &["sort"]).filter(|s| fracidx::valid(s)))
        })
        .collect::<DbResult<_>>()?;
    // Keep a known key if it is above the last kept one and below the next known one.
    let mut keep = vec![false; kids.len()];
    let mut last: Option<String> = None;
    for i in 0..kids.len() {
        if let Some(k) = &known[i] {
            let above = last.as_ref().is_none_or(|l| k > l);
            if above {
                keep[i] = true;
                last = Some(k.clone());
            }
        }
    }
    let mut prev: Option<String> = None;
    for i in 0..kids.len() {
        let sort = if keep[i] {
            known[i].clone().unwrap_or_default()
        } else {
            let next = (i + 1..kids.len()).find(|j| keep[*j]).and_then(|j| known[j].clone());
            fracidx::between(prev.as_deref(), next.as_deref())
        };
        let mut it = local::item(conn, "bookmarks", &kids[i].guid)?.unwrap_or_default();
        if extra_str(Some(&it), &["sort"]).as_deref() != Some(sort.as_str()) {
            if !it.extra.is_object() {
                it.extra = json!({});
            }
            it.extra["sort"] = Value::String(sort.clone());
            local::put_item(conn, "bookmarks", &kids[i].guid, &it)?;
            local::enqueue(conn, "bookmarks", &kids[i].guid, now_ms)?;
        }
        prev = Some(sort);
    }
    Ok(())
}

fn bookmark_data(conn: &Connection, nk: &str, item: Option<&SyncItem>) -> DbResult<Option<Value>> {
    if is_root_guid(nk) {
        return Ok(None);
    }
    let Some(b) = bm_by_guid(conn, nk)? else { return Ok(None) };
    let parent_guid = match b.parent {
        Some(p) => bm_by_id(conn, p)?.map(|x| x.guid).unwrap_or_default(),
        None => return Ok(None),
    };
    let sort = extra_str(item, &["sort"]).unwrap_or_else(|| fracidx::between(None, None));
    let synced = item.and_then(|i| i.extra.get("data")).cloned().unwrap_or(Value::Null);
    let same = |k: &str, v: &Value| synced.get(k) == Some(v);
    let pos_same = same("parent_guid", &json!(parent_guid)) && same("sort", &json!(sort));
    let text_same = same("title", &json!(b.title)) && same("url", &json!(b.url));
    let edit = hlc::encode(b.modified.max(b.added).max(0) as u64, 0);
    let v_pos =
        if pos_same { extra_u64(item, &["data", "v_pos"]) } else { edit.max(extra_u64(item, &["data", "v_pos"]) + 1) };
    let v_text = if text_same {
        extra_u64(item, &["data", "v_text"])
    } else {
        edit.max(extra_u64(item, &["data", "v_text"]) + 1)
    };
    Ok(Some(json!({
        "guid": nk, "parent_guid": parent_guid, "kind": if b.is_folder { "folder" } else { "bookmark" },
        "title": b.title, "url": b.url, "sort": sort, "added": b.added, "modified": b.modified,
        "v_pos": v_pos, "v_text": v_text,
    })))
}

/// The first sync of a device: a local bookmark that isn't synced yet and looks the same as a
/// remote one (same parent, kind, url and title) becomes that one (its guid is adopted).
fn adopt_match(conn: &Connection, data: &Value) -> DbResult<Option<Bm>> {
    let parent = data["parent_guid"].as_str().unwrap_or_default();
    let Some(p) = bm_by_guid(conn, parent)? else { return Ok(None) };
    let folder = data["kind"] == "folder";
    for k in children(conn, p.id)? {
        let synced = local::item(conn, "bookmarks", &k.guid)?.is_some_and(|i| i.server_seq > 0);
        if !synced
            && k.is_folder == folder
            && k.title == data["title"].as_str().unwrap_or_default()
            && k.url.as_deref() == data["url"].as_str()
        {
            let remote = data["guid"].as_str().and_then(unhex).unwrap_or_default();
            conn.execute("UPDATE bookmarks SET guid = ?2 WHERE id = ?1", params![k.id, remote])?;
            conn.execute(
                "DELETE FROM sync_items WHERE collection = 'bookmarks' AND natural_key = ?1",
                [k.guid.as_str()],
            )?;
            conn.execute(
                "DELETE FROM sync_queue WHERE collection = 'bookmarks' AND natural_key = ?1",
                [k.guid.as_str()],
            )?;
            return bm_by_id(conn, k.id);
        }
    }
    Ok(None)
}

fn apply_bookmark(
    conn: &Connection,
    nk: &str,
    r: &RecordPlain,
    item: Option<&SyncItem>,
    ctx: &Ctx,
    ch: &mut Changed,
) -> DbResult<Value> {
    let mut extra = item.map(|i| i.extra.clone()).filter(Value::is_object).unwrap_or_else(|| json!({}));
    if is_root_guid(nk) {
        return Ok(extra);
    }
    let local = bm_by_guid(conn, nk)?;
    let pending = queued_at(conn, "bookmarks", nk)?;
    if r.deleted {
        if let Some(b) = &local {
            let keep = pending.is_some() && !remote_wins(r, b.modified, ctx.dev_short);
            if !keep {
                // Children that aren't deleted too go to "Other bookmarks" (tree repair places them).
                conn.execute("UPDATE bookmarks SET parent = ?2 WHERE parent = ?1", params![b.id, OTHER_BOOKMARKS])?;
                conn.execute("DELETE FROM bookmarks WHERE id = ?1", [b.id])?;
                local::dequeue(conn, "bookmarks", nk)?;
                ch.bookmarks = true;
            }
        }
        extra["data"] = Value::Null;
        return Ok(extra);
    }
    let d = &r.data;
    let folder = d["kind"] == "folder";
    let url = d["url"].as_str().map(str::to_string);
    if !folder && !url.as_deref().is_some_and(crate::bookmarks::bookmarkable) {
        return Ok(extra);
    }
    let title: String = d["title"].as_str().unwrap_or_default().chars().take(1024).collect();
    let sort = d["sort"].as_str().filter(|s| fracidx::valid(s)).unwrap_or("V").to_string();
    let parent = match d["parent_guid"].as_str() {
        Some(g) => bm_by_guid(conn, g)?.filter(|p| p.is_folder).map(|p| p.id),
        None => None,
    }
    .unwrap_or(OTHER_BOOKMARKS);
    let local = match (local, ctx.initial) {
        (None, true) => adopt_match(conn, d)?,
        (l, _) => l,
    };
    match local {
        None => {
            let guid = unhex(nk).unwrap_or_default();
            let pos: i64 = conn.query_row(
                "SELECT coalesce(max(position), -1) + 1 FROM bookmarks WHERE parent = ?1",
                [parent],
                |x| x.get(0),
            )?;
            conn.execute(
                "INSERT INTO bookmarks(parent, is_folder, title, url, position, added, guid, modified) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![parent, folder, title, if folder { None } else { url }, pos, d["added"].as_i64().unwrap_or(ctx.now_ms), guid, d["modified"].as_i64().unwrap_or(ctx.now_ms)],
            )?;
            extra["sort"] = Value::String(sort);
            ch.bookmarks = true;
        }
        Some(b) => {
            let synced = extra.get("data").cloned().unwrap_or(Value::Null);
            let local_pos_changed = pending.is_some()
                && extra.get("sort").and_then(Value::as_str) != synced.get("sort").and_then(Value::as_str)
                || pending.is_some()
                    && b.parent.and_then(|p| bm_by_id(conn, p).ok().flatten()).map(|p| p.guid)
                        != synced.get("parent_guid").and_then(Value::as_str).map(str::to_string);
            let local_text_changed = pending.is_some()
                && (synced.get("title").and_then(Value::as_str) != Some(b.title.as_str())
                    || synced.get("url").and_then(Value::as_str) != b.url.as_deref());
            let local_ver = hlc::encode(b.modified.max(0) as u64, 0);
            let wins = |remote_v: u64| remote_v > local_ver || (remote_v == local_ver && r.dev > ctx.dev_short);
            if !local_pos_changed || wins(d["v_pos"].as_u64().unwrap_or(r.ver)) {
                if b.parent != Some(parent) {
                    conn.execute("UPDATE bookmarks SET parent = ?2 WHERE id = ?1", params![b.id, parent])?;
                }
                extra["sort"] = Value::String(sort);
                ch.bookmarks = true;
            }
            if (!local_text_changed || wins(d["v_text"].as_u64().unwrap_or(r.ver)))
                && (b.title != title || (!b.is_folder && b.url != url))
            {
                conn.execute(
                    "UPDATE bookmarks SET title = ?2, url = ?3 WHERE id = ?1",
                    params![b.id, title, if b.is_folder { None } else { url }],
                )?;
                ch.bookmarks = true;
            }
        }
    }
    extra["data"] = d.clone();
    Ok(extra)
}

/// The tree repair of PROTOCOL §9.5, deterministic on every device: each synced item goes under
/// the parent its record names when that folder exists (otherwise "Other bookmarks"), items with
/// a pending local move stay where the user put them, a cycle is broken by moving its lowest guid
/// to "Other bookmarks", and siblings are ordered by (`sort`, `guid`).
pub fn repair_tree(conn: &Connection) -> DbResult<()> {
    let all = all_bookmarks(conn)?;
    let by_guid: HashMap<String, &Bm> = all.iter().map(|b| (b.guid.clone(), b)).collect();
    let by_id: HashMap<i64, &Bm> = all.iter().map(|b| (b.id, b)).collect();
    let queued: HashSet<String> =
        local::queue(conn, usize::MAX >> 1)?.into_iter().filter(|(c, _)| c == "bookmarks").map(|(_, k)| k).collect();
    let mut sorts: HashMap<i64, String> = HashMap::new();
    let mut desired: HashMap<i64, i64> = HashMap::new();
    for b in &all {
        let Some(cur) = b.parent else { continue }; // a root
        let it = local::item(conn, "bookmarks", &b.guid)?;
        if let Some(s) = extra_str(it.as_ref(), &["sort"]) {
            sorts.insert(b.id, s);
        }
        let want = match extra_str(it.as_ref(), &["data", "parent_guid"]) {
            Some(g) if !queued.contains(&b.guid) => match by_guid.get(&g) {
                Some(p) if p.is_folder && p.id != b.id => p.id,
                _ => OTHER_BOOKMARKS,
            },
            _ => cur,
        };
        desired.insert(b.id, want);
    }
    // Break cycles: follow parents; a walk that comes back moves its lowest guid out.
    loop {
        let mut broke = false;
        let mut done: HashSet<i64> = HashSet::new();
        for start in desired.keys().copied().collect::<Vec<_>>() {
            if done.contains(&start) {
                continue;
            }
            let mut path = Vec::new();
            let mut seen = HashSet::new();
            let mut cur = start;
            while let Some(p) = desired.get(&cur).copied() {
                if !seen.insert(cur) {
                    let cycle: Vec<i64> = path.iter().copied().skip_while(|x| *x != cur).collect();
                    if let Some(low) =
                        cycle.iter().min_by_key(|id| by_id.get(id).map(|b| b.guid.clone()).unwrap_or_default())
                    {
                        desired.insert(*low, OTHER_BOOKMARKS);
                        broke = true;
                    }
                    break;
                }
                path.push(cur);
                cur = p;
            }
            done.extend(path);
        }
        if !broke {
            break;
        }
    }
    for b in &all {
        if let Some(want) = desired.get(&b.id) {
            if b.parent != Some(*want) {
                conn.execute("UPDATE bookmarks SET parent = ?2 WHERE id = ?1", params![b.id, want])?;
            }
        }
    }
    // Order every folder by (sort, guid); items without a key keep their place after those.
    let mut kids: HashMap<i64, Vec<&Bm>> = HashMap::new();
    for b in &all {
        if let Some(p) = desired.get(&b.id).copied().or(b.parent) {
            kids.entry(p).or_default().push(b);
        }
    }
    for list in kids.values_mut() {
        list.sort_by(|x, y| {
            let kx = sorts.get(&x.id);
            let ky = sorts.get(&y.id);
            match (kx, ky) {
                (Some(a), Some(b)) => a.cmp(b).then(x.guid.cmp(&y.guid)),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => x.position.cmp(&y.position).then(x.id.cmp(&y.id)),
            }
        });
        for (pos, b) in list.iter().enumerate() {
            if b.position != pos as i64 {
                conn.execute("UPDATE bookmarks SET position = ?2 WHERE id = ?1", params![b.id, pos as i64])?;
            }
        }
    }
    Ok(())
}

// ---- History ------------------------------------------------------------------------------------------

/// Local `urls` rows whose normalized URL is `nk` (the same page can be stored under variants).
/// (id, url, title, visit_count, last_visit)
type UrlRow = (i64, String, String, i64, i64);

fn url_rows(conn: &Connection, nk: &str) -> DbResult<Vec<UrlRow>> {
    let row =
        |r: &rusqlite::Row<'_>| -> DbResult<UrlRow> { Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)) };
    // The exact row first, never capped (0.22.3): with one `url = ?1 OR <same site>` query
    // capped at 200 rows, a site with more pages than that could leave the exact row out; the
    // apply then inserted it again and the UNIQUE constraint stopped every sync run.
    let mut out: Vec<UrlRow> = conn
        .prepare("SELECT id, url, title, visit_count, last_visit FROM urls WHERE url = ?1")?
        .query_map([nk], row)?
        .collect::<DbResult<_>>()?;
    // Then variants of the same page stored under another spelling: the same page with query
    // parameters `history_key` strips (tracking) or a fragment. 0.38.1: these are index ranges
    // on `url` (the UNIQUE index). 0.22.3–0.38.0 compared `lower(url)` over the whole site,
    // which no index serves: every call read all of `urls`, twice per pulled history record,
    // inside the pull's write transaction; with a big history a sync run held browser.db
    // locked for many minutes and the UI thread waited on it ("Not Responding"). Stored URLs
    // come from the engine already canonical (lower-case scheme and host, no default port),
    // so a case-insensitive whole-site match found nothing more.
    let page = &nk[..nk.find(['?', '#']).unwrap_or(nk.len())];
    let mut st = conn.prepare_cached(
        "SELECT id, url, title, visit_count, last_visit FROM urls
         WHERE (url = ?1 OR (url >= ?1 || '?' AND url < ?1 || '@') OR (url >= ?1 || '#' AND url < ?1 || '$'))
           AND url <> ?2 LIMIT 2000",
    )?;
    let variants = st.query_map(params![page, nk], row)?;
    for v in variants {
        let v = v?;
        if history_key(&v.1).as_deref() == Some(nk) {
            out.push(v);
        }
    }
    Ok(out)
}

/// The local visits of these `urls` rows: (visit id, device, ts), newest first. `device`: `''`
/// this device, a sync device id, `'#short'` (to be resolved), `None` unknown.
type LocalVisit = (i64, Option<String>, i64);

fn local_visits(conn: &Connection, ids: &[i64]) -> DbResult<Vec<LocalVisit>> {
    let mut out = Vec::new();
    let mut st =
        conn.prepare_cached("SELECT id, device, ts FROM visits WHERE url_id = ?1 ORDER BY ts DESC LIMIT 2000")?;
    for id in ids {
        let r = st.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        out.extend(r.collect::<DbResult<Vec<LocalVisit>>>()?);
    }
    out.sort_unstable_by_key(|v| std::cmp::Reverse(v.2));
    Ok(out)
}

fn newest(mut v: Vec<i64>) -> Vec<i64> {
    v.sort_unstable_by(|a, b| b.cmp(a));
    v.dedup();
    v.truncate(VISITS_KEPT);
    v
}

/// The per-device part of a history record (0.23.0): device id → `{"v": owner's change time,
/// "t": [its newest visits]}`. Only the owner changes its entry; the others copy it, and the
/// higher `v` wins, so a stale copy never brings back visits the owner deleted. Older clients
/// don't know it and read `visits`, the union, as before.
type By = serde_json::Map<String, Value>;

fn by_of(d: Option<&Value>) -> By {
    d.and_then(|d| d.get("by")).and_then(Value::as_object).cloned().unwrap_or_default()
}

fn entry_v(e: &Value) -> i64 {
    e.get("v").and_then(Value::as_i64).unwrap_or(0)
}

fn entry_t(e: &Value) -> Vec<i64> {
    e.get("t")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_i64).take(VISITS_KEPT).collect())
        .unwrap_or_default()
}

fn flat_visits(d: Option<&Value>) -> Vec<i64> {
    d.and_then(|d| d.get("visits"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default()
}

fn history_data(conn: &Connection, nk: &str, item: Option<&SyncItem>, ctx: &Ctx) -> DbResult<Option<Value>> {
    let rows = url_rows(conn, nk)?;
    if rows.is_empty() {
        return Ok(None);
    }
    let ids: Vec<i64> = rows.iter().map(|r| r.0).collect();
    let local = local_visits(conn, &ids)?;
    let prev = item.and_then(|i| i.extra.get("data")).filter(|d| d.is_object());
    let mut by = by_of(prev);
    // This device's entry: its own visits here; a new `v` only when they changed.
    let own = newest(local.iter().filter(|v| v.1.as_deref() == Some("")).map(|v| v.2).collect());
    let prev_own = by.get(ctx.device_id).map(entry_t);
    match &prev_own {
        Some(p) if *p == own => {}
        None if own.is_empty() => {}
        _ => {
            let v = ctx.now_ms.max(by.get(ctx.device_id).map(entry_v).unwrap_or(0) + 1);
            by.insert(ctx.device_id.to_string(), json!({"v": v, "t": own}));
        }
    }
    // The union for clients before 0.23.0, without this device's visits it deleted.
    let removed: HashSet<i64> = prev_own.unwrap_or_default().into_iter().filter(|t| !own.contains(t)).collect();
    let mut visits: Vec<i64> = local.iter().map(|v| v.2).collect();
    visits.extend(flat_visits(prev).into_iter().filter(|t| !removed.contains(t)));
    let visits = newest(visits);
    let count: i64 = rows
        .iter()
        .map(|r| r.3)
        .sum::<i64>()
        .max(prev.and_then(|d| d["count"].as_i64()).unwrap_or(0))
        .max(visits.len() as i64);
    let title = rows.iter().max_by_key(|r| r.4).map(|r| r.2.clone()).unwrap_or_default();
    let mut out = json!({"url": nk, "title": title, "visits": visits, "count": count});
    if !by.is_empty() {
        out["by"] = Value::Object(by);
    }
    Ok(Some(out))
}

fn apply_history(
    conn: &Connection,
    nk: &str,
    r: &RecordPlain,
    item: Option<&SyncItem>,
    ctx: &Ctx,
    ch: &mut Changed,
) -> DbResult<Value> {
    let mut extra = item.map(|i| i.extra.clone()).filter(Value::is_object).unwrap_or_else(|| json!({}));
    let rows = url_rows(conn, nk)?;
    if r.deleted {
        // Deleted elsewhere: gone here too, unless visited here after the deletion.
        let (del_ms, _) = hlc::decode(r.ver);
        let newer = rows.iter().any(|x| x.4 > del_ms as i64);
        if !newer {
            for x in &rows {
                conn.execute("DELETE FROM urls WHERE id = ?1", [x.0])?;
            }
            ch.history |= !rows.is_empty();
        }
        extra["data"] = Value::Null;
        return Ok(extra);
    }
    let d = &r.data;
    let prev = item.and_then(|i| i.extra.get("data")).filter(|d| d.is_object());
    let title: String = d["title"].as_str().unwrap_or_default().chars().take(1024).collect();
    let id: i64 = match rows.iter().find(|x| x.1 == nk).or(rows.first()) {
        Some(x) => x.0,
        None => {
            // Never fails on an existing row (the lookup above is bounded for variants).
            conn.execute(
                "INSERT INTO urls(url, title, visit_count, last_visit) VALUES (?1, ?2, 0, 0)
                 ON CONFLICT(url) DO NOTHING",
                params![nk, title],
            )?;
            conn.query_row("SELECT id FROM urls WHERE url = ?1", [nk], |r| r.get(0))?
        }
    };
    let mut ids: Vec<i64> = rows.iter().map(|x| x.0).collect();
    if !ids.contains(&id) {
        ids.push(id);
    }
    let mut local = local_visits(conn, &ids)?;
    let local_last = local.iter().map(|v| v.2).max().unwrap_or(0);
    let hidden: HashSet<i64> = {
        let mut st = conn.prepare_cached("SELECT ts FROM history_hidden WHERE nk = ?1")?;
        let r = st.query_map([nk], |r| r.get(0))?;
        r.collect::<DbResult<_>>()?
    };
    let mut changed = false;

    // Per-device entries: each newer one replaces that device's visits here (in its window).
    let mut by = by_of(prev);
    for (dev, e) in by_of(Some(d)) {
        if dev == ctx.device_id || by.get(&dev).is_some_and(|p| entry_v(p) >= entry_v(&e)) {
            continue; // this device's own visits are its own; an older copy changes nothing
        }
        let t = entry_t(&e);
        let oldest = t.iter().copied().min();
        for v in local.iter().filter(|v| v.1.as_deref() == Some(dev.as_str())) {
            if !t.contains(&v.2) && oldest.is_none_or(|o| v.2 >= o) {
                conn.execute("DELETE FROM visits WHERE id = ?1", [v.0])?;
                changed = true;
            }
        }
        for ts in t.iter().filter(|ts| !hidden.contains(ts)) {
            if local.iter().any(|v| v.1.as_deref() == Some(dev.as_str()) && v.2 == *ts) {
                continue;
            }
            // A visit kept without its device (synced before 0.23.0) is this one.
            if let Some(v) = local.iter().find(|v| v.2 == *ts && v.1.as_deref().is_none_or(|x| x.starts_with('#'))) {
                conn.execute("UPDATE visits SET device = ?2 WHERE id = ?1", params![v.0, dev])?;
            } else {
                conn.execute("INSERT INTO visits(url_id, ts, device) VALUES (?1, ?2, ?3)", params![id, ts, dev])?;
            }
            changed = true;
        }
        by.insert(dev, e);
    }
    if changed {
        local = local_visits(conn, &ids)?;
    }

    // The union: visits no entry names come from a client before 0.23.0. Those newer than what
    // this device knew of the page are the writer's; older ones are unknown.
    let named: HashSet<i64> = by.values().flat_map(entry_t).chain(local.iter().map(|v| v.2)).collect();
    let prev_max = prev.map(|p| flat_visits(Some(p)).into_iter().max().unwrap_or(0));
    let writer = if r.dev == ctx.dev_short { String::new() } else { format!("#{}", r.dev) };
    for ts in flat_visits(Some(d)).into_iter().take(VISITS_KEPT) {
        if named.contains(&ts) || hidden.contains(&ts) {
            continue;
        }
        let device = match prev_max {
            Some(m) if d.get("by").is_none() && ts > m => Some(writer.clone()),
            _ => None,
        };
        conn.execute("INSERT INTO visits(url_id, ts, device) VALUES (?1, ?2, ?3)", params![id, ts, device])?;
        changed = true;
    }

    let last: i64 =
        conn.query_row("SELECT coalesce(max(v.ts), 0) FROM visits v WHERE v.url_id = ?1", [id], |r| r.get(0))?;
    let count = d["count"].as_i64().unwrap_or(0);
    conn.execute(
        "UPDATE urls SET visit_count = max(visit_count, ?2), last_visit = ?3,
                title = CASE WHEN ?4 THEN ?5 ELSE title END WHERE id = ?1",
        params![id, count, last, last > local_last || local_last == 0, title],
    )?;
    // 0.35.0: the page's frecency follows its visits (synced ones count as link visits).
    crate::history::recompute_frecency(conn, &[id])?;
    // Every visit of the page went (its devices deleted theirs): the page goes here too.
    for x in &ids {
        if conn.query_row("SELECT NOT EXISTS (SELECT 1 FROM visits WHERE url_id = ?1)", [x], |r| r.get::<_, bool>(0))? {
            conn.execute("DELETE FROM urls WHERE id = ?1", [x])?;
            changed = true;
        }
    }
    ch.history |= changed;
    let mut data = d.clone();
    if by.is_empty() {
        if let Some(o) = data.as_object_mut() {
            o.remove("by");
        }
    } else {
        data["by"] = Value::Object(by);
    }
    extra["data"] = data;
    Ok(extra)
}

/// Visits a client before 0.23.0 brought are kept as `'#short'` (the writer's short device id);
/// once per run they get the device's id from the account's device list.
pub fn resolve_visit_devices(conn: &Connection, devices: &[(u16, String)], own_short: u16) -> DbResult<bool> {
    let mut changed = false;
    for (short, id) in devices {
        let dev = if *short == own_short { "" } else { id.as_str() };
        changed |=
            conn.execute("UPDATE visits SET device = ?2 WHERE device = ?1", params![format!("#{short}"), dev])? > 0;
    }
    Ok(changed)
}

pub fn has_unresolved_visits(conn: &Connection) -> DbResult<bool> {
    // A range (not `LIKE '#%'`) so `visits_device_ts` serves it instead of a scan of every visit.
    conn.query_row("SELECT EXISTS (SELECT 1 FROM visits WHERE device >= '#' AND device < '$')", [], |r| r.get(0))
}

// ---- Settings, pins, allowlist, tabs, device names ------------------------------------------------------

fn apply_setting(
    conn: &Connection,
    nk: &str,
    r: &RecordPlain,
    item: Option<&SyncItem>,
    ctx: &Ctx,
    ch: &mut Changed,
) -> DbResult<Value> {
    let mut extra = item.map(|i| i.extra.clone()).filter(Value::is_object).unwrap_or_else(|| json!({}));
    if r.deleted || !SYNCED_SETTINGS.contains(&nk) {
        return Ok(extra);
    }
    let value = r.data.get("value").cloned().unwrap_or(Value::Null);
    let mut cur = settings_json(conn)?;
    let pending = queued_at(conn, "settings", "*")?;
    let local_changed = extra.get("data").and_then(|d| d.get("value")) != cur.get(nk);
    if let (Some(t), true) = (pending, local_changed) {
        if !remote_wins(r, t, ctx.dev_short) {
            extra["data"] = r.data.clone();
            return Ok(extra);
        }
    }
    if cur.get(nk) != Some(&value) {
        cur.insert(nk.into(), value);
        let json = Value::Object(cur).to_string();
        let s = Settings::from_json_lenient(&json);
        if s.validate().is_ok() {
            // F-69: a value this version can't read (from a newer version or another platform)
            // and keys it doesn't know stay in the row as they came; only the typed fields are
            // normalized.
            let out = s.to_json_preserving(Some(&json)).unwrap_or(json);
            conn.execute("INSERT INTO kv(key, value) VALUES ('settings', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value", [out])?;
            ch.settings = true;
        }
    }
    extra["data"] = r.data.clone();
    Ok(extra)
}

fn apply_pin(
    conn: &Connection,
    nk: &str,
    r: &RecordPlain,
    item: Option<&SyncItem>,
    ctx: &Ctx,
    ch: &mut Changed,
) -> DbResult<Value> {
    let mut extra = item.map(|i| i.extra.clone()).filter(Value::is_object).unwrap_or_else(|| json!({}));
    if let Some(t) = queued_at(conn, "pins", nk)? {
        if !remote_wins(r, t, ctx.dev_short) {
            extra["data"] = r.data.clone();
            return Ok(extra);
        }
    }
    if r.deleted {
        ch.pins |= conn.execute("DELETE FROM tiles WHERE url = ?1", [nk])? > 0;
        extra["data"] = Value::Null;
        return Ok(extra);
    }
    let d = &r.data;
    let state = if d["state"] == "pinned" { 1 } else { 2 };
    let pos: i64 = d["sort"].as_str().and_then(|s| s.parse().ok()).unwrap_or(999);
    conn.execute(
        "INSERT INTO tiles(url, title, state, position) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(url) DO UPDATE SET title = excluded.title, state = excluded.state, position = excluded.position",
        params![nk, d["title"].as_str().unwrap_or_default(), state, pos],
    )?;
    ch.pins = true;
    extra["data"] = d.clone();
    Ok(extra)
}

fn apply_allow(
    conn: &Connection,
    nk: &str,
    r: &RecordPlain,
    item: Option<&SyncItem>,
    ctx: &Ctx,
    ch: &mut Changed,
) -> DbResult<Value> {
    let mut extra = item.map(|i| i.extra.clone()).filter(Value::is_object).unwrap_or_else(|| json!({}));
    if let Some(t) = queued_at(conn, "allowlist", nk)? {
        if !remote_wins(r, t, ctx.dev_short) {
            extra["data"] = r.data.clone();
            return Ok(extra);
        }
    }
    if r.deleted {
        ch.allowlist |= conn.execute("DELETE FROM adblock_allowlist WHERE host = ?1", [nk])? > 0;
        extra["data"] = Value::Null;
    } else if let Some(host) = crate::blocker::normalize_host(nk) {
        ch.allowlist |= conn.execute(
            "INSERT OR IGNORE INTO adblock_allowlist(host, added) VALUES (?1, ?2)",
            params![host, r.data["added"].as_i64().unwrap_or(ctx.now_ms)],
        )? > 0;
        extra["data"] = r.data.clone();
    }
    Ok(extra)
}

fn apply_meta_map(conn: &Connection, key: &str, nk: &str, r: &RecordPlain, value: Option<Value>) -> DbResult<bool> {
    let mut m = meta_map(conn, key)?;
    let before = m.get(nk).cloned();
    match (r.deleted, value) {
        (false, Some(v)) => {
            m.insert(nk.into(), v);
        }
        _ => {
            m.remove(nk);
        }
    }
    let changed = m.get(nk) != before.as_ref();
    set_meta_map(conn, key, &m)?;
    Ok(changed)
}

/// Merges one remote record into local state. Returns the item's new `extra`.
pub fn apply(
    conn: &Connection,
    c: &str,
    nk: &str,
    r: &RecordPlain,
    item: Option<&SyncItem>,
    ctx: &Ctx,
    ch: &mut Changed,
) -> DbResult<Value> {
    match c {
        "bookmarks" => apply_bookmark(conn, nk, r, item, ctx, ch),
        "history" => apply_history(conn, nk, r, item, ctx, ch),
        "settings" => apply_setting(conn, nk, r, item, ctx, ch),
        "pins" => apply_pin(conn, nk, r, item, ctx, ch),
        "allowlist" => apply_allow(conn, nk, r, item, ctx, ch),
        "tabs" => {
            // Each device writes only its own; others are shown read-only.
            if nk != ctx.device_id {
                ch.tabs |= apply_meta_map(conn, "remote_tabs", nk, r, Some(r.data.clone()))?;
            }
            Ok(json!({"data": r.data}))
        }
        "device_meta" => {
            let name = r.data.get("name").and_then(Value::as_str).map(|s| Value::String(s.chars().take(64).collect()));
            if nk != ctx.device_id || queued_at(conn, "device_meta", nk)?.is_none() {
                ch.devices |= apply_meta_map(conn, "device_names", nk, r, name)?;
            }
            Ok(json!({"data": r.data}))
        }
        _ => Ok(Value::Null),
    }
}

/// Everything local that a first sync (or a full reconcile) offers, queued (PROTOCOL §10.5):
/// all bookmarks, folders before their contents; the last 90 days of history, at most 20,000
/// URLs; every synced setting; pins; the allowlist; this device's tabs and name.
pub fn enqueue_all(conn: &Connection, ctx: &Ctx) -> DbResult<()> {
    let t = ctx.now_ms;
    local::enqueue(conn, "device_meta", ctx.device_id, t)?;
    local::enqueue(conn, "settings", "*", t)?;
    let mut st = conn.prepare("SELECT host FROM adblock_allowlist")?;
    for h in st.query_map([], |r| r.get::<_, String>(0))? {
        local::enqueue(conn, "allowlist", &h?, t)?;
    }
    let mut st = conn.prepare("SELECT url FROM tiles")?;
    for u in st.query_map([], |r| r.get::<_, String>(0))? {
        local::enqueue(conn, "pins", &u?, t)?;
    }
    // Bookmarks breadth first (a parent is pushed before its children).
    let mut level = vec![crate::storage::BOOKMARKS_BAR, OTHER_BOOKMARKS];
    while !level.is_empty() {
        let mut next = Vec::new();
        for p in level {
            prepare_folder(conn, p, t)?;
            for k in children(conn, p)? {
                local::enqueue(conn, "bookmarks", &k.guid, t)?;
                if k.is_folder {
                    next.push(k.id);
                }
            }
        }
        level = next;
    }
    let since = t - HISTORY_FIRST_DAYS * 86_400_000;
    let mut st = conn.prepare("SELECT url FROM urls WHERE last_visit >= ?1 ORDER BY last_visit DESC LIMIT ?2")?;
    for u in st.query_map(params![since, HISTORY_MAX as i64], |r| r.get::<_, String>(0))? {
        local::enqueue(conn, "history", &u?, t)?;
    }
    local::enqueue(conn, "tabs", "*", t)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_setting_is_either_synced_or_device_local() {
        // A new setting must be sorted into one of the two lists (PLAN §5.5); this fails otherwise.
        const LOCAL: &[&str] = &[
            // 0.12.0: the AI agent (providers are per device; keys are never in settings),
            // userscripts and macros are local only.
            "ai",
            "macros",
            "userscripts",
            "appearance",
            "autoPip",
            "blockThirdPartyCookies",
            "checkUpdatesAutomatically",
            "devtoolsDock",
            "devtoolsSizeBottom",
            "devtoolsSizeRight",
            "dns",
            "downloadConnections",
            "downloadDir",
            "extraFlags",
            "filterListsRev",
            "defaultsVersion",
            "hardwareAcceleration",
            "headers",
            "linkTabs",
            "newTabPage",
            "newTabPosition",
            "newTabUrl",
            "ntp",
            "ntpSearchUrl",
            "offerSaveCards",
            "offerSaveAddresses",
            "passgen",
            "permissions",
            "protectedContent",
            "proxy",
            "tabDiscardEnabled",
            "tabDiscardMinutes",
            // 0.36.0: this machine's memory.
            "unloadOnLowMemory",
            "tabSleepMinutes",
            "userAgent",
            // 0.11.0: how this device's unlock lasts is this device's choice.
            "vaultRemainUnlocked",
            // 0.11.3: PDFs and email links depend on this device's apps.
            "pdfInBrowser",
            "mailHandler",
            "mailCustomUrl",
            // 0.14.0: the VPN (its profiles are in this device's database only).
            "vpn",
            // 0.15.0: hover cards, address-bar suggestions, download clean-up and session logs
            // are this device's choices (session logs never leave it).
            "tabHoverPreview",
            "searchSuggestions",
            "downloadAutoClearDays",
            "sessionLog",
            // 0.20.1: keeping media tabs awake is about this device's memory (it was in
            // neither list, so it never synced: this only says so).
            "keepMediaTabsAwake",
            // 0.26.0: "Preload pages" is this device's (the synced key set, shared with
            // Krunk for Android, stays as it is).
            "preloadPages",
            // 0.28.0: embeds allowed per site stay on this device (Windows only for now).
            "embedAllow",
            // 0.30.0: casting searches this device's network (Windows; Android has its own).
            "casting",
        ];
        let v = serde_json::to_value(Settings::default()).unwrap();
        let unsorted: Vec<&String> = v
            .as_object()
            .unwrap()
            .keys()
            .filter(|k| !SYNCED_SETTINGS.contains(&k.as_str()) && !LOCAL.contains(&k.as_str()))
            .collect();
        assert!(unsorted.is_empty(), "settings in neither list: {unsorted:?}");
        for s in SYNCED_SETTINGS {
            assert!(v.get(s).is_some(), "{s} is not a setting");
        }
    }

    #[test]
    fn natural_keys() {
        let g = "00112233445566778899aabbccddeeff";
        assert_eq!(natural_key("bookmarks", &json!({"guid": g})).as_deref(), Some(g));
        assert_eq!(natural_key("bookmarks", &json!({"guid": g.to_uppercase()})), None);
        assert_eq!(
            natural_key("history", &json!({"url": "HTTPS://Example.com/a?utm_source=x"})).as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(natural_key("settings", &json!({"key": "proxy"})), None, "a device-local setting never travels");
        assert_eq!(natural_key("settings", &json!({"key": "homepage"})).as_deref(), Some("homepage"));
        assert_eq!(natural_key("tabs", &json!({"device": "d1"})).as_deref(), Some("d1"));
    }

    /// 0.38.1 (the 0.38.0 hang, seen in the user's dump): the per-record history lookups of a
    /// pull must use indexes, never read all of `urls` or `visits`.
    #[test]
    fn history_lookups_use_indexes() {
        let s = crate::storage::Store::open_in_memory().unwrap();
        let c = s.sync_conn();
        let plan = |sql: &str| -> String {
            let mut st = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let rows = st.query_map([], |r| r.get::<_, String>(3)).unwrap();
            rows.map(Result::unwrap).collect::<Vec<_>>().join("; ")
        };
        let variants = plan(
            "SELECT id, url, title, visit_count, last_visit FROM urls
             WHERE (url = 'p' OR (url >= 'p' || '?' AND url < 'p' || '@') OR (url >= 'p' || '#' AND url < 'p' || '$'))
               AND url <> 'n' LIMIT 2000",
        );
        assert!(!variants.contains("SCAN urls"), "{variants}");
        let devices = plan("SELECT EXISTS (SELECT 1 FROM visits WHERE device >= '#' AND device < '$')");
        assert!(!devices.contains("SCAN visits"), "{devices}");
    }

    #[test]
    fn url_rows_finds_the_page_and_its_variants_only() {
        let s = crate::storage::Store::open_in_memory().unwrap();
        for (u, t) in [
            ("https://example.com/a", 1),
            ("https://example.com/a?utm_source=x", 2),
            ("https://example.com/a#top", 3),
            ("https://example.com/a?id=5", 4),
            ("https://example.com/ab", 5),
            ("https://example.com/a/b", 6),
            ("https://example.com/", 7),
        ] {
            s.record_visit(u, "", t).unwrap();
        }
        let urls = |nk: &str| -> Vec<String> {
            let mut v: Vec<String> = url_rows(s.sync_conn(), nk).unwrap().into_iter().map(|r| r.1).collect();
            v.sort();
            v
        };
        assert_eq!(
            urls("https://example.com/a"),
            ["https://example.com/a", "https://example.com/a#top", "https://example.com/a?utm_source=x"]
        );
        assert_eq!(urls("https://example.com/a?id=5"), ["https://example.com/a?id=5"]);
        assert_eq!(urls("https://example.com/"), ["https://example.com/"]);
        // A page that has no row of its own still finds its stored variant.
        s.record_visit("https://example.com/c?fbclid=y", "", 8).unwrap();
        assert_eq!(urls("https://example.com/c"), ["https://example.com/c?fbclid=y"]);
    }
}
