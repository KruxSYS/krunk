//! The PAK collections (S8, PROTOCOL §9.5): `passwords` (the vault's logins) and `never_save`
//! (the "never save passwords on this site" list). They are encrypted under PAK, which only an
//! unlocked vault holds, so they sync only while the vault is unlocked (THREAT_MODEL G4). Their
//! bookkeeping — the pull cursor, what each record last was, the previous versions of logins
//! that lost a conflict — lives in the vault's sealed sync part, never in browser.db.
//!
//! A run has three steps, so that the network part can run off the UI thread, where the open
//! vault lives:
//! 1. [`prepare`] (vault open): what changed here since sync last saw it, encrypted;
//! 2. [`exchange`] (network only): pull the PAK records since the cursor, push the batch;
//! 3. [`finish`] (vault open): record what was pushed, merge what came, one vault write.
//!
//! 0.38.0: steps 1 and 3 read the logins through [`LocalItems`], so the app runs all three on its
//! sync worker against a [`Snapshot`] and only [`apply`]s the result to the open vault. The merge
//! is linear in the records and the logins: 0.37.0 resolved each old tombstone by scanning the
//! whole book and computing a record id for every login, which froze the UI thread for minutes
//! when a full re-pull (the `addresses` catch-up, a rekey) brought every tombstone back.
//!
//! A local change is found by comparing each login's `updated` time (and the never-save list)
//! with what sync last recorded, so nothing is lost if Krunk stops between the steps. Logins merge
//! per entry, the newer edit (`updated`) winning; the losing version is kept inside the vault for
//! 30 days. A login from another device with the same site and user name as one never synced
//! here is adopted under the other device's id instead of being duplicated.
//!
//! `addresses` (0.37.0): the vault's addresses for form autofill, one record per address under
//! its id, the newer edit winning (no previous versions). Devices up to 0.36.2 skip the
//! collection but move the shared cursor past it, so a book without `addresses_primed` pulls
//! everything once more (idempotent for the other collections) before the flag is set.

use super::api::ApiError;
use super::client::{Api, SResult, SyncFail};
use super::dir::DirError;
use super::envelope::{self, b64, unb64, Envelope, KeyKind, RecordPlain, ID_LEN};
use super::hlc::Hlc;
use super::keys::{KeyError, PakState};
use super::AccountId;
use crate::memseal::{SealError, SecretString};
use crate::storage::Store;
use crate::vault::{Address, AddressFields, Entry, KeyWrapper, Vault, VaultSync};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use zeroize::{Zeroize, Zeroizing};

/// The PAK collections this version syncs (`payments` is defined but not synced in 0.9.0;
/// `addresses` since 0.37.0).
pub const COLLECTIONS: [&str; 3] = ["passwords", "never_save", "addresses"];
/// How long a login that lost a conflict is kept (PROTOCOL §9.5).
pub const PREVIOUS_MS: i64 = 30 * 86_400_000;
const PAGE: usize = 500;
const BATCH: usize = 500;
const BATCH_BYTES: usize = 1024 * 1024;

/// What sync knows of the PAK collections (inside [`PakState`], so under the vault key).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PakBook {
    /// The last `seq` pulled of the PAK records.
    #[serde(default)]
    pub pull_seq: u64,
    /// `"<collection>/<natural key>"` → what the record last was.
    #[serde(default)]
    pub items: BTreeMap<String, PakItem>,
    /// Logins that lost a conflict (or were deleted by another device), kept for 30 days.
    #[serde(default)]
    pub previous: Vec<Previous>,
    /// The first run is done: it only pulls and merges (PROTOCOL §10.5), so a login this vault
    /// shares with another device is adopted before anything is pushed.
    #[serde(default)]
    pub primed: bool,
    /// 0.37.0: the records of `addresses` were pulled from the start (see the module notes).
    #[serde(default)]
    pub addresses_primed: bool,
}

impl std::fmt::Debug for PakBook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PakBook")
            .field("pull_seq", &self.pull_seq)
            .field("items", &self.items.len())
            .field("previous", &self.previous.len())
            .finish()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PakItem {
    /// The record id (base64url).
    pub rid: String,
    pub seq: i64,
    pub ver: u64,
    pub deleted: bool,
    /// passwords: the login's `updated` time as sync last saw it (a different one = changed here).
    #[serde(default)]
    pub stamp: i64,
    /// The padded size of the last version (a tombstone keeps it, PROTOCOL §9.4).
    #[serde(default)]
    pub bucket: usize,
}

/// A login's earlier version.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Previous {
    pub id: String,
    pub origin: String,
    pub username: String,
    pub password: Zeroizing<String>,
    pub note: Zeroizing<String>,
    pub updated: i64,
    /// Removed after this time (ms).
    pub until: i64,
}

impl std::fmt::Debug for Previous {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Previous").field("id", &self.id).field("until", &self.until).finish_non_exhaustive()
    }
}

fn key(c: &str, nk: &str) -> String {
    format!("{c}/{nk}")
}

/// Overwrites every string inside `v` (record plaintext with a password in it).
pub(crate) fn wipe(v: &mut Value) {
    match v {
        Value::String(s) => s.zeroize(),
        Value::Array(a) => a.iter_mut().for_each(wipe),
        Value::Object(o) => o.values_mut().for_each(wipe),
        _ => {}
    }
}

fn alarm() -> SyncFail {
    SyncFail::Keys(KeyError::Dir(DirError::BadTag))
}

/// The key of a PAK epoch (the head's or a kept older one).
fn pak_for(pak: &PakState, epoch: u32) -> Option<&[u8; 32]> {
    if epoch == pak.pak.pak_epoch {
        return Some(&pak.pak.pak);
    }
    pak.pak_old.iter().find(|k| k.epoch == epoch).map(|k| &*k.key)
}

/// The payload of a login (PROTOCOL §9.5; `id` added so a receiver knows the natural key).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginData {
    id: String,
    origin: String,
    username: String,
    password: Zeroizing<String>,
    #[serde(default)]
    note: Zeroizing<String>,
    created: i64,
    updated: i64,
}

impl LoginData {
    /// The login, its secrets sealed in memory (0.39.0).
    fn into_entry(self) -> SResult<Entry> {
        Ok(Entry {
            id: self.id,
            origin: self.origin,
            username: self.username,
            password: SecretString::take(self.password).map_err(seal_fail)?,
            note: SecretString::take(self.note).map_err(seal_fail)?,
            created: self.created,
            updated: self.updated,
        })
    }
}

fn seal_fail(e: SealError) -> SyncFail {
    SyncFail::Local(e.to_string())
}

/// A login's record payload (its secrets opened for it; the caller wipes the value).
fn login_value(e: &Entry) -> SResult<Value> {
    let password = e.password.reveal().map_err(seal_fail)?;
    let note = e.note.reveal().map_err(seal_fail)?;
    Ok(json!({
        "id": e.id, "origin": e.origin, "username": e.username, "password": password.as_str(),
        "note": note.as_str(), "created": e.created, "updated": e.updated,
    }))
}

/// The payload of an address (0.37.0; `id` is the natural key).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddressData {
    id: String,
    fields: AddressFields,
    created: i64,
    updated: i64,
}

fn address_value(a: &Address) -> Value {
    json!({ "id": a.id, "fields": &a.fields, "created": a.created, "updated": a.updated })
}

/// `a` beats `b`: the later edit; equal times are decided by the content, the same on every device.
fn newer_address(a: &Address, b: &Address) -> bool {
    let text = |x: &Address| Zeroizing::new(serde_json::to_string(&x.fields).unwrap_or_default());
    let (ta, tb) = (text(a), text(b));
    (a.updated, ta.as_str()) >= (b.updated, tb.as_str())
}

fn same_login(a: &Entry, b: &Entry) -> SResult<bool> {
    Ok(a.origin == b.origin
        && a.username == b.username
        && a.password.same_as(&b.password).map_err(seal_fail)?
        && a.note.same_as(&b.note).map_err(seal_fail)?)
}

/// `a` beats `b` (the later edit; equal times are decided by the content, the same way on every
/// device).
fn newer(a: &Entry, b: &Entry) -> SResult<bool> {
    if a.updated != b.updated {
        return Ok(a.updated > b.updated);
    }
    let (ap, an) = (a.password.reveal().map_err(seal_fail)?, a.note.reveal().map_err(seal_fail)?);
    let (bp, bn) = (b.password.reveal().map_err(seal_fail)?, b.note.reveal().map_err(seal_fail)?);
    Ok((ap.as_str(), an.as_str(), a.username.as_str()) >= (bp.as_str(), bn.as_str(), b.username.as_str()))
}

fn keep_previous(book: &mut PakBook, e: &Entry, now_ms: i64) -> SResult<()> {
    book.previous.push(Previous {
        id: e.id.clone(),
        origin: e.origin.clone(),
        username: e.username.clone(),
        password: e.password.reveal().map_err(seal_fail)?,
        note: e.note.reveal().map_err(seal_fail)?,
        updated: e.updated,
        until: now_ms + PREVIOUS_MS,
    });
    Ok(())
}

// ---- 1. prepare ----------------------------------------------------------------------------

struct Pend {
    c: &'static str,
    nk: String,
    rid: String,
    ver: u64,
    deleted: bool,
    stamp: i64,
    bucket: usize,
}

/// What this device sends: the write bodies (envelopes only) and what each one stands for.
#[derive(Default)]
pub struct Outgoing {
    pub writes: Vec<Value>,
    pend: Vec<Pend>,
}

impl Outgoing {
    pub fn is_empty(&self) -> bool {
        self.writes.is_empty()
    }
}

#[allow(clippy::too_many_arguments)]
fn seal_one(
    out: &mut Outgoing,
    pak: &PakState,
    acc: &AccountId,
    c: &'static str,
    nk: &str,
    mut data: Value,
    deleted: bool,
    stamp: i64,
    item: Option<&PakItem>,
    dev: u16,
    hlc: &mut Hlc,
    now_ms: i64,
) -> SResult<()> {
    let epoch = pak.pak.pak_epoch;
    let keys = envelope::collection_keys(&pak.pak.pak, acc, c, epoch);
    let id = envelope::record_id(&keys.ik, nk.as_bytes());
    let plain = RecordPlain { ver: hlc.tick(now_ms.max(0) as u64), dev, deleted, data: data.take() };
    let bucket = if deleted { item.map(|i| i.bucket).filter(|b| *b > 0) } else { None };
    let sealed = envelope::seal_record(&keys.ck, acc, c, &id, epoch, &plain, bucket);
    let mut plain = plain;
    wipe(&mut plain.data);
    let env = sealed?;
    let pad = unb64(&env.ct).map(|x| x.len().saturating_sub(16)).unwrap_or(0);
    out.writes.push(json!({"c": c, "id": env.id, "if_seq": item.map_or(0, |i| i.seq), "envelope": env}));
    out.pend.push(Pend { c, nk: nk.to_string(), rid: b64(&id), ver: plain.ver, deleted, stamp, bucket: pad });
    Ok(())
}

/// The logins and addresses a PAK run reads: the open vault, or a [`Snapshot`] of them.
pub trait LocalItems {
    fn entries(&self) -> &[Entry];
    fn addresses(&self) -> &[Address];
}

impl LocalItems for Vault {
    fn entries(&self) -> &[Entry] {
        Vault::entries(self)
    }
    fn addresses(&self) -> &[Address] {
        Vault::addresses(self)
    }
}

/// A copy of the vault's logins and addresses, taken on the thread that holds the vault, so a
/// run can prepare and merge elsewhere (0.38.0). `generation` tells whether the vault was written
/// meanwhile: then the merge is dropped and redone by the next run.
#[derive(Clone, Default)]
pub struct Snapshot {
    pub entries: Vec<Entry>,
    pub addresses: Vec<Address>,
    pub generation: u64,
}

impl Snapshot {
    pub fn of(vault: &Vault) -> Snapshot {
        Snapshot {
            entries: vault.entries().to_vec(),
            addresses: vault.addresses().to_vec(),
            generation: vault.generation(),
        }
    }
}

impl LocalItems for Snapshot {
    fn entries(&self) -> &[Entry] {
        &self.entries
    }
    fn addresses(&self) -> &[Address] {
        &self.addresses
    }
}

/// Step 1 (vault open): every login and never-save origin that changed here since sync last saw
/// it, encrypted under PAK.
pub fn prepare<L: LocalItems + ?Sized>(
    vault: &L,
    pak: &PakState,
    never: &[String],
    acc: &AccountId,
    dev: u16,
    hlc: &mut Hlc,
    now_ms: i64,
) -> SResult<Outgoing> {
    // One memory-key use for the whole step (nested reveals reuse it).
    crate::memseal::with_key(|_| prepare_inner(vault, pak, never, acc, dev, hlc, now_ms)).map_err(seal_fail)?
}

fn prepare_inner<L: LocalItems + ?Sized>(
    vault: &L,
    pak: &PakState,
    never: &[String],
    acc: &AccountId,
    dev: u16,
    hlc: &mut Hlc,
    now_ms: i64,
) -> SResult<Outgoing> {
    let book = &pak.book;
    let mut out = Outgoing { writes: Vec::new(), pend: Vec::new() };
    if !book.primed {
        return Ok(out);
    }
    for e in vault.entries() {
        let item = book.items.get(&key("passwords", &e.id));
        if item.is_some_and(|i| !i.deleted && i.stamp == e.updated) {
            continue;
        }
        seal_one(&mut out, pak, acc, "passwords", &e.id, login_value(e)?, false, e.updated, item, dev, hlc, now_ms)?;
    }
    for a in vault.addresses() {
        let item = book.items.get(&key("addresses", &a.id));
        if item.is_some_and(|i| !i.deleted && i.stamp == a.updated) {
            continue;
        }
        seal_one(&mut out, pak, acc, "addresses", &a.id, address_value(a), false, a.updated, item, dev, hlc, now_ms)?;
    }
    let entry_ids: HashSet<&str> = vault.entries().iter().map(|e| e.id.as_str()).collect();
    let address_ids: HashSet<&str> = vault.addresses().iter().map(|a| a.id.as_str()).collect();
    let never_set: HashSet<&str> = never.iter().map(String::as_str).collect();
    for (k, item) in &book.items {
        if item.deleted || item.seq == 0 {
            continue;
        }
        let gone = match k.split_once('/') {
            Some(("passwords", id)) => (!entry_ids.contains(id)).then_some(("passwords", id)),
            Some(("never_save", o)) => (!never_set.contains(o)).then_some(("never_save", o)),
            Some(("addresses", id)) => (!address_ids.contains(id)).then_some(("addresses", id)),
            _ => None,
        };
        if let Some((c, nk)) = gone {
            seal_one(&mut out, pak, acc, c, nk, json!({ "nk": nk }), true, 0, Some(item), dev, hlc, now_ms)?;
        }
    }
    for o in never {
        let item = book.items.get(&key("never_save", o));
        if item.is_some_and(|i| !i.deleted) {
            continue;
        }
        seal_one(
            &mut out,
            pak,
            acc,
            "never_save",
            o,
            json!({"origin": o, "added": now_ms}),
            false,
            0,
            item,
            dev,
            hlc,
            now_ms,
        )?;
    }
    Ok(out)
}

// ---- 2. exchange ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct PullWire {
    records: Vec<Pulled>,
    has_more: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Pulled {
    pub seq: i64,
    pub envelope: Envelope,
}

#[derive(Deserialize)]
struct BatchWire {
    results: Vec<Value>,
}

/// What the server answered.
#[derive(Debug, Default)]
pub struct Exchanged {
    pub pulled: Vec<Pulled>,
    /// The cursor after the pull.
    pub pull_seq: u64,
    /// The pull went below the purge horizon and started over (a full reconcile).
    pub full: bool,
    /// One answer per write (`None`: not sent, writes were frozen).
    pub results: Vec<Option<Value>>,
    /// The PAK collections are frozen until the passwords key is rotated (423).
    pub frozen: bool,
    /// The cursor the pull started from (0.37.0: 0 completes the `addresses` catch-up).
    pub started_at: u64,
    /// The server refused the `addresses` writes (a server without the collection): they were
    /// left out and stay pending.
    pub addresses_refused: bool,
}

/// Step 2 (network): pull the PAK records since `since`, then push `writes`.
pub fn exchange(api: &Api, since: u64, writes: &[Value]) -> SResult<Exchanged> {
    let mut ex = Exchanged { started_at: since, ..Default::default() };
    let mut since = since as i64;
    let mut restarted = false;
    loop {
        let page: PullWire = match api.get(&format!("records?since={since}&limit={PAGE}&k=pak")) {
            Ok(p) => p,
            Err(SyncFail::Api(ApiError::Gone)) if !restarted => {
                ex.full = true;
                restarted = true;
                since = 0;
                ex.pulled.clear();
                continue;
            }
            Err(e) => return Err(e),
        };
        for r in page.records {
            since = since.max(r.seq);
            if r.envelope.k == KeyKind::Pak {
                ex.pulled.push(r);
            }
        }
        if !page.has_more {
            break;
        }
    }
    ex.pull_seq = since.max(0) as u64;
    let mut i = 0;
    while i < writes.len() {
        let mut bytes = 0;
        let mut j = i;
        while j < writes.len() && j - i < BATCH && (j == i || bytes < BATCH_BYTES) {
            bytes += writes[j]["envelope"]["ct"].as_str().map_or(0, str::len);
            j += 1;
        }
        let is_address = |w: &Value| w["c"] == "addresses";
        let mut answer = api.post::<BatchWire>("records/batch", &json!({"writes": &writes[i..j]}));
        let mut sent: Vec<bool> = vec![true; j - i];
        // 0.37.0: a server without the `addresses` collection refuses the whole batch (400):
        // send the rest without them once, so logins keep syncing; they stay pending.
        if matches!(answer, Err(SyncFail::Api(ApiError::BadRequest(_)))) && writes[i..j].iter().any(is_address) {
            sent = writes[i..j].iter().map(|w| !is_address(w)).collect();
            let rest: Vec<&Value> = writes[i..j].iter().filter(|w| !is_address(w)).collect();
            ex.addresses_refused = true;
            answer = if rest.is_empty() {
                Ok(BatchWire { results: Vec::new() })
            } else {
                api.post::<BatchWire>("records/batch", &json!({ "writes": rest }))
            };
        }
        match answer {
            Ok(b) => {
                let mut res = b.results.into_iter();
                for was_sent in sent {
                    ex.results.push(if was_sent { res.next() } else { None });
                }
            }
            Err(SyncFail::Api(ApiError::RotationPending)) => {
                ex.frozen = true;
                break;
            }
            Err(e) => return Err(e),
        }
        i = j;
    }
    ex.results.resize(writes.len(), None);
    Ok(ex)
}

// ---- 3. finish -----------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PakReport {
    pub pulled: usize,
    pub pushed: usize,
    pub conflicts: usize,
    /// Logins were added, changed or removed here.
    pub passwords: bool,
    /// The never-save list changed here.
    pub never_save: bool,
    /// Addresses were added, changed or removed here (0.37.0).
    pub addresses: bool,
    /// Records that didn't pass the checks (skipped).
    pub skipped: usize,
    pub frozen: bool,
    pub full: bool,
}

/// What the merge does to the vault, collected for one write.
#[derive(Default)]
struct Changes {
    puts: BTreeMap<String, Entry>,
    removes: BTreeSet<String>,
    address_puts: BTreeMap<String, Address>,
    address_removes: BTreeSet<String>,
}

/// A login with a given site and user name: one of the vault's as it was, or one put meanwhile.
enum Twin {
    Vault(usize),
    Put(String),
}

/// A collection's id key and its record ids → natural keys.
type RidMap = ([u8; 32], HashMap<[u8; ID_LEN], String>);

/// One merge: the changes so far and the indexes that keep it linear (0.38.0).
struct Work<'a> {
    entries: &'a [Entry],
    addresses: &'a [Address],
    entry_at: HashMap<&'a str, usize>,
    address_at: HashMap<&'a str, usize>,
    /// (origin, user name) → the logins with them.
    twins: HashMap<(String, String), Vec<Twin>>,
    /// (collection, record id) → the book key that had it when it was last seen.
    book_rid: HashMap<(&'static str, String), String>,
    /// (collection, epoch) → the id key and record id → natural key of every local login or
    /// address, built the first time a tombstone without a natural key needs it.
    local_rid: HashMap<(&'static str, u32), RidMap>,
    /// (collection, epoch) → its keys (two HKDFs, once per run, not per record).
    keys: HashMap<(&'static str, u32), std::rc::Rc<envelope::CollectionKeys>>,
    ch: Changes,
}

impl<'a> Work<'a> {
    fn new<L: LocalItems + ?Sized>(local: &'a L, book: &PakBook) -> Work<'a> {
        let entries = local.entries();
        let addresses = local.addresses();
        let mut twins: HashMap<(String, String), Vec<Twin>> = HashMap::new();
        for (i, e) in entries.iter().enumerate() {
            twins.entry((e.origin.clone(), e.username.clone())).or_default().push(Twin::Vault(i));
        }
        let mut book_rid = HashMap::new();
        for (k, item) in &book.items {
            let Some((c, _)) = k.split_once('/') else { continue };
            let Some(c) = COLLECTIONS.iter().copied().find(|x| *x == c) else { continue };
            // The first key in book order wins, as the scan it replaces did.
            book_rid.entry((c, item.rid.clone())).or_insert_with(|| k.clone());
        }
        Work {
            entries,
            addresses,
            entry_at: entries.iter().enumerate().map(|(i, e)| (e.id.as_str(), i)).collect(),
            address_at: addresses.iter().enumerate().map(|(i, a)| (a.id.as_str(), i)).collect(),
            twins,
            book_rid,
            local_rid: HashMap::new(),
            keys: HashMap::new(),
            ch: Changes::default(),
        }
    }

    /// The login as it stands after the changes so far.
    fn current(&self, id: &str) -> Option<&Entry> {
        if self.ch.removes.contains(id) {
            return None;
        }
        self.ch.puts.get(id).or_else(|| self.entry_at.get(id).map(|&i| &self.entries[i]))
    }

    fn put(&mut self, e: Entry) {
        self.ch.removes.remove(&e.id);
        self.twins.entry((e.origin.clone(), e.username.clone())).or_default().push(Twin::Put(e.id.clone()));
        for ((c, _), (ik, map)) in self.local_rid.iter_mut() {
            if *c == "passwords" {
                map.entry(envelope::record_id(ik, e.id.as_bytes())).or_insert_with(|| e.id.clone());
            }
        }
        self.ch.puts.insert(e.id.clone(), e);
    }

    fn remove(&mut self, id: &str) {
        self.ch.puts.remove(id);
        self.ch.removes.insert(id.to_string());
    }

    /// Another login with the site and user name of `remote` (the vault's as they were first,
    /// then the ones put meanwhile), not removed.
    fn twin(&self, nk: &str, remote: &Entry) -> Option<Entry> {
        let list = self.twins.get(&(remote.origin.clone(), remote.username.clone()))?;
        list.iter()
            .filter_map(|t| match t {
                Twin::Vault(i) => Some(&self.entries[*i]),
                Twin::Put(id) => {
                    self.ch.puts.get(id).filter(|e| e.origin == remote.origin && e.username == remote.username)
                }
            })
            .find(|e| e.id != nk && !self.ch.removes.contains(&e.id))
            .cloned()
    }

    /// The address as it stands after the changes so far.
    fn current_address(&self, id: &str) -> Option<&Address> {
        if self.ch.address_removes.contains(id) {
            return None;
        }
        self.ch.address_puts.get(id).or_else(|| self.address_at.get(id).map(|&i| &self.addresses[i]))
    }

    fn put_address(&mut self, a: Address) {
        self.ch.address_removes.remove(&a.id);
        for ((c, _), (ik, map)) in self.local_rid.iter_mut() {
            if *c == "addresses" {
                map.entry(envelope::record_id(ik, a.id.as_bytes())).or_insert_with(|| a.id.clone());
            }
        }
        self.ch.address_puts.insert(a.id.clone(), a);
    }

    fn remove_address(&mut self, id: &str) {
        self.ch.address_puts.remove(id);
        self.ch.address_removes.insert(id.to_string());
    }

    /// The natural key the book has for a record id of collection `c`.
    fn known(&self, book: &PakBook, c: &'static str, rid: &str) -> Option<String> {
        let prefix_len = c.len() + 1;
        // Every id the book had or got during this merge is in the index; an id never seen
        // is not in the book.
        let k = self.book_rid.get(&(c, rid.to_string()))?;
        if book.items.get(k).is_some_and(|i| i.rid == rid) {
            return Some(k[prefix_len..].to_string());
        }
        // That key's record moved on to another id meanwhile: look for another key, rare.
        let prefix = format!("{c}/");
        book.items
            .iter()
            .find(|(k, i)| k.starts_with(&prefix) && i.rid == rid)
            .map(|(k, _)| k[prefix_len..].to_string())
    }

    /// The local login or address whose record id is `rid` (one HMAC per local item per run).
    fn local_named(&mut self, c: &'static str, epoch: u32, ik: &[u8; 32], rid: &[u8]) -> Option<String> {
        let (entries, addresses, ch) = (self.entries, self.addresses, &self.ch);
        let (_, map) = self.local_rid.entry((c, epoch)).or_insert_with(|| {
            let ids: Vec<&String> = match c {
                "passwords" => entries.iter().map(|e| &e.id).chain(ch.puts.keys()).collect(),
                _ => addresses.iter().map(|a| &a.id).chain(ch.address_puts.keys()).collect(),
            };
            let map = ids.into_iter().map(|n| (envelope::record_id(ik, n.as_bytes()), n.clone())).collect();
            (*ik, map)
        });
        map.get(rid).cloned()
    }
}

/// Step 3 (vault open): what was pushed is recorded, what came is merged; one vault write (the
/// never-save list in browser.db is written first, so a failed vault write only repeats work).
#[allow(clippy::too_many_arguments)]
pub fn finish(
    vault: &mut Vault,
    pak: &mut PakState,
    store: &Store,
    acc: &AccountId,
    out: Outgoing,
    ex: Exchanged,
    hlc: &mut Hlc,
    now_ms: i64,
    wrapper: &dyn KeyWrapper,
) -> SResult<PakReport> {
    let never = store.never_save_list()?;
    let merged = merge(&*vault, pak, never, acc, out, ex, hlc, now_ms)?;
    apply(vault, pak, store, merged, wrapper)
}

/// What [`merge`] decided, for [`apply`].
pub struct Merged {
    ch: Changes,
    never_before: Vec<String>,
    never_now: Vec<String>,
    report: PakReport,
    now_ms: i64,
}

impl Merged {
    pub fn report(&self) -> &PakReport {
        &self.report
    }
}

/// Step 3a (no vault needed, only its logins): records what was pushed and merges what came into
/// `pak`'s book and a set of changes. Linear in the records and the logins.
#[allow(clippy::too_many_arguments)]
pub fn merge<L: LocalItems + ?Sized>(
    local: &L,
    pak: &mut PakState,
    never: Vec<String>,
    acc: &AccountId,
    out: Outgoing,
    ex: Exchanged,
    hlc: &mut Hlc,
    now_ms: i64,
) -> SResult<Merged> {
    crate::memseal::with_key(|_| merge_inner(local, pak, never, acc, out, ex, hlc, now_ms)).map_err(seal_fail)?
}

#[allow(clippy::too_many_arguments)]
fn merge_inner<L: LocalItems + ?Sized>(
    local: &L,
    pak: &mut PakState,
    never: Vec<String>,
    acc: &AccountId,
    out: Outgoing,
    ex: Exchanged,
    hlc: &mut Hlc,
    now_ms: i64,
) -> SResult<Merged> {
    let mut report = PakReport { frozen: ex.frozen, full: ex.full, ..Default::default() };
    let mut incoming: Vec<Pulled> = ex.pulled;
    for (p, res) in out.pend.into_iter().zip(ex.results) {
        let Some(res) = res else { continue };
        if res["status"] == "ok" {
            let seq = res["seq"].as_i64().unwrap_or(0);
            pak.book.items.insert(
                key(p.c, &p.nk),
                PakItem { rid: p.rid, seq, ver: p.ver, deleted: p.deleted, stamp: p.stamp, bucket: p.bucket },
            );
            report.pushed += 1;
        } else {
            report.conflicts += 1;
            if let Some(cur) = res.get("current").filter(|c| !c.is_null()) {
                let envelope: Envelope =
                    serde_json::from_value(cur["envelope"].clone()).map_err(|_| SyncFail::BadAnswer("conflict"))?;
                incoming.push(Pulled { seq: cur["seq"].as_i64().unwrap_or(0), envelope });
            }
        }
    }
    let mut w = Work::new(local, &pak.book);
    let mut never_now = never.clone();
    for r in &incoming {
        if merge_one(&mut w, pak, acc, r, &mut never_now, hlc, now_ms, &mut report)? {
            report.pulled += 1;
        }
    }
    pak.book.previous.retain(|p| p.until > now_ms);
    // Everything pulled was merged (a freeze stops only the writes).
    pak.book.pull_seq = ex.pull_seq;
    // 0.37.0: records of `addresses` an older version moved past are pulled once more: a pull
    // from the start completes the catch-up, any other one sends the next run back to 0.
    if !pak.book.addresses_primed {
        if ex.started_at == 0 {
            pak.book.addresses_primed = true;
        } else {
            pak.book.pull_seq = 0;
        }
    }
    pak.book.primed = true;
    let ch = w.ch;
    report.passwords = !ch.puts.is_empty() || !ch.removes.is_empty();
    report.addresses = !ch.address_puts.is_empty() || !ch.address_removes.is_empty();
    Ok(Merged { ch, never_before: never, never_now, report, now_ms })
}

/// Step 3b (vault open): the never-save list first (idempotent), then one vault write with the
/// changes and `pak` (the book [`merge`] updated).
pub fn apply(
    vault: &mut Vault,
    pak: &PakState,
    store: &Store,
    merged: Merged,
    wrapper: &dyn KeyWrapper,
) -> SResult<PakReport> {
    let Merged { ch, never_before, never_now, mut report, now_ms } = merged;
    for o in never_now.iter().filter(|o| !never_before.contains(o)) {
        store.never_save_add(o, now_ms)?;
        report.never_save = true;
    }
    for o in never_before.iter().filter(|o| !never_now.contains(o)) {
        store.never_save_remove(o)?;
        report.never_save = true;
    }
    let part = VaultSync::new(&pak.to_bytes(), Vec::new()).map_err(|e| SyncFail::Local(e.to_string()))?;
    let skipped = vault
        .sync_apply(
            ch.puts.into_values().collect(),
            &ch.removes.into_iter().collect::<Vec<_>>(),
            ch.address_puts.into_values().collect(),
            &ch.address_removes.into_iter().collect::<Vec<_>>(),
            part,
            wrapper,
        )
        .map_err(|e| SyncFail::Local(e.to_string()))?;
    report.skipped += skipped.len();
    Ok(report)
}

/// Merges one PAK record; `false` when it was not for this run (an unknown collection, an older
/// version than the one applied).
#[allow(clippy::too_many_arguments)]
fn merge_one(
    w: &mut Work<'_>,
    pak: &mut PakState,
    acc: &AccountId,
    r: &Pulled,
    never: &mut Vec<String>,
    hlc: &mut Hlc,
    now_ms: i64,
    report: &mut PakReport,
) -> SResult<bool> {
    let env = &r.envelope;
    let Some(c) = COLLECTIONS.iter().copied().find(|c| *c == env.c) else { return Ok(false) };
    let Some(root) = pak_for(pak, env.e) else {
        if env.e < pak.pak.pak_epoch {
            // An epoch whose rekey is finished: never opened again (a replay of an old key).
            return Ok(false);
        }
        // A newer passwords key than ours: the directories must be followed first.
        return Err(SyncFail::Keys(KeyError::Dir(DirError::Gap)));
    };
    let keys =
        w.keys.entry((c, env.e)).or_insert_with(|| envelope::collection_keys(root, acc, c, env.e).into()).clone();
    let mut plain = envelope::open_record(&keys.ck, acc, env).map_err(|_| alarm())?;
    let rid = unb64(&env.id)?;
    let bucket = unb64(&env.ct).map(|ct| ct.len().saturating_sub(16)).unwrap_or(0);
    let nk = if plain.deleted {
        // A tombstone names its natural key; one from an older client is found by its record id.
        let named = plain.data.get("nk").and_then(Value::as_str).map(str::to_string);
        match named {
            Some(n) => {
                if envelope::record_id(&keys.ik, n.as_bytes()).as_slice() != rid.as_slice() {
                    return Err(alarm());
                }
                n
            }
            None => match w.known(&pak.book, c, &env.id) {
                Some(k) => k,
                None => {
                    let found = match c {
                        "passwords" | "addresses" => w.local_named(c, env.e, &keys.ik, &rid),
                        _ => never
                            .iter()
                            .find(|n| envelope::record_id(&keys.ik, n.as_bytes()).as_slice() == rid.as_slice())
                            .cloned(),
                    };
                    match found {
                        Some(n) => n,
                        None => return Ok(false),
                    }
                }
            },
        }
    } else {
        let nk = match c {
            "passwords" | "addresses" => plain.data["id"].as_str().map(str::to_string),
            _ => plain.data["origin"].as_str().map(str::to_string),
        };
        let Some(nk) = nk else {
            wipe(&mut plain.data);
            report.skipped += 1;
            return Ok(false);
        };
        if envelope::record_id(&keys.ik, nk.as_bytes()).as_slice() != rid.as_slice() {
            wipe(&mut plain.data);
            return Err(alarm());
        }
        nk
    };
    let k = key(c, &nk);
    let item = pak.book.items.get(&k).cloned();
    if let Some(it) = &item {
        if plain.ver <= it.ver {
            // This device's own write coming back, or an older version (a replay): nothing to do.
            wipe(&mut plain.data);
            if let Some(i) = pak.book.items.get_mut(&k) {
                if r.seq > i.seq {
                    // The same version under a new id (a rekey): follow it.
                    i.seq = r.seq;
                    i.rid = env.id.clone();
                    w.book_rid.insert((c, env.id.clone()), k.clone());
                }
            }
            return Ok(false);
        }
    }
    hlc.observe(plain.ver, now_ms.max(0) as u64);
    let mut stamp = item.as_ref().map_or(0, |i| i.stamp);
    match c {
        "passwords" => {
            let local = w.current(&nk).cloned();
            let changed_here = match (&local, &item) {
                (Some(l), Some(i)) => i.deleted || l.updated != i.stamp,
                (Some(_), None) => true,
                (None, Some(i)) => !i.deleted,
                (None, None) => false,
            };
            if plain.deleted {
                match local {
                    Some(l) if !changed_here => {
                        keep_previous(&mut pak.book, &l, now_ms)?;
                        w.remove(&nk);
                    }
                    // Edited here meanwhile: the edit wins over the deletion (pushed next).
                    _ => {}
                }
            } else {
                let data = std::mem::take(&mut plain.data);
                let parsed: Result<LoginData, _> = serde_json::from_value(data);
                let Ok(remote) = parsed else {
                    report.skipped += 1;
                    return Ok(false);
                };
                let remote = remote.into_entry()?;
                if remote.id != nk {
                    return Err(alarm());
                }
                match local {
                    None => {
                        // A login new here for a site and user name this vault already has (saved
                        // on two devices): one login on every device, under the smaller id, with
                        // the newer content; the other id is deleted everywhere.
                        let twin = if item.is_none() { w.twin(&nk, &remote) } else { None };
                        if let Some(t) = twin {
                            let keep = if nk < t.id { nk.clone() } else { t.id.clone() };
                            let remote_won = newer(&remote, &t)?;
                            let created = remote.created.min(t.created);
                            let (win, lose) = if remote_won { (remote, t.clone()) } else { (t.clone(), remote) };
                            if !same_login(&win, &lose)? {
                                keep_previous(&mut pak.book, &lose, now_ms)?;
                            }
                            stamp = if keep == nk && remote_won { win.updated } else { 0 };
                            if keep != t.id {
                                w.remove(&t.id);
                            }
                            w.put(Entry { id: keep, created, ..win });
                        } else {
                            // New here (or deleted here and edited there: the edit wins).
                            stamp = remote.updated;
                            w.put(remote);
                        }
                    }
                    Some(l) => {
                        let remote_wins = !changed_here || newer(&remote, &l)?;
                        if remote_wins {
                            if changed_here && !same_login(&l, &remote)? {
                                keep_previous(&mut pak.book, &l, now_ms)?;
                            }
                            stamp = remote.updated;
                            w.put(remote);
                        } else if !same_login(&l, &remote)? {
                            // The local edit is newer: kept (and pushed next); the remote one is
                            // the previous version.
                            keep_previous(&mut pak.book, &remote, now_ms)?;
                        }
                    }
                }
            }
        }
        "addresses" => {
            let local = w.current_address(&nk).cloned();
            let changed_here = match (&local, &item) {
                (Some(l), Some(i)) => i.deleted || l.updated != i.stamp,
                (Some(_), None) => true,
                (None, Some(i)) => !i.deleted,
                (None, None) => false,
            };
            if plain.deleted {
                // Edited here meanwhile: the edit wins over the deletion (pushed next).
                if local.is_some() && !changed_here {
                    w.remove_address(&nk);
                }
            } else {
                let data = std::mem::take(&mut plain.data);
                let Ok(d) = serde_json::from_value::<AddressData>(data) else {
                    report.skipped += 1;
                    return Ok(false);
                };
                if d.id != nk {
                    return Err(alarm());
                }
                let mut fields = d.fields;
                fields.tidy();
                let id_ok = nk.len() == 32 && nk.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
                if !id_ok || crate::vault::validate_address(&fields).is_err() {
                    report.skipped += 1;
                    return Ok(false);
                }
                let remote = Address { id: nk.clone(), fields, created: d.created, updated: d.updated };
                let remote_wins = match &local {
                    None => true,
                    Some(l) => !changed_here || newer_address(&remote, l),
                };
                if remote_wins {
                    stamp = remote.updated;
                    w.put_address(remote);
                }
            }
        }
        _ => {
            let present = never.contains(&nk);
            let changed_here = match &item {
                Some(i) => present == i.deleted,
                None => present,
            };
            if plain.deleted {
                if present && !changed_here {
                    never.retain(|o| *o != nk);
                }
            } else if crate::urlclean::origin_of(&nk).as_deref() != Some(nk.as_str()) {
                report.skipped += 1;
                return Ok(false);
            } else if !present {
                never.push(nk.clone());
            }
            wipe(&mut plain.data);
        }
    }
    w.book_rid.insert((c, env.id.clone()), k.clone());
    pak.book
        .items
        .insert(k, PakItem { rid: env.id.clone(), seq: r.seq, ver: plain.ver, deleted: plain.deleted, stamp, bucket });
    Ok(true)
}

// ---- One run (the test client, the tests) ----------------------------------------------------

/// The three steps in a row, for a caller that holds the vault on the same thread. `pak` is the
/// vault's sync state; it is written back with the vault.
#[allow(clippy::too_many_arguments)]
pub fn run(
    api: &Api,
    vault: &mut Vault,
    pak: &mut PakState,
    store: &Store,
    st: &mut super::state::SyncState,
    off: &[String],
    wrapper: &dyn KeyWrapper,
) -> SResult<PakReport> {
    if off.iter().any(|c| c == "passwords") {
        return Ok(PakReport::default());
    }
    // A pending passwords-key rotation, or a rekey left over, comes first.
    if super::rotate::pak_maintenance(api, st, pak)? {
        let part = VaultSync::new(&pak.to_bytes(), vault.sync_part().map(|p| p.dirty.clone()).unwrap_or_default())
            .map_err(|e| SyncFail::Local(e.to_string()))?;
        vault.set_sync_part(Some(part), wrapper).map_err(|e| SyncFail::Local(e.to_string()))?;
    }
    let acc = st.account_bytes().map_err(|_| SyncFail::BadAnswer("account id"))?;
    let mut hlc = Hlc::new(st.hlc);
    let mut total = PakReport::default();
    // A first run only pulls; the next one pushes what is left, and a conflict is retried at once
    // (as the app's schedule does).
    for _ in 0..3 {
        let primed = pak.book.primed;
        let never = store.never_save_list()?;
        let out = prepare(vault, pak, &never, &acc, st.dev_short, &mut hlc, api.now_ms)?;
        let ex = exchange(api, pak.book.pull_seq, &out.writes)?;
        let r = finish(vault, pak, store, &acc, out, ex, &mut hlc, api.now_ms, wrapper)?;
        total.pulled += r.pulled;
        total.pushed += r.pushed;
        total.conflicts += r.conflicts;
        total.skipped += r.skipped;
        total.passwords |= r.passwords;
        total.never_save |= r.never_save;
        total.addresses |= r.addresses;
        total.frozen |= r.frozen;
        total.full |= r.full;
        // (A run that sent the cursor back for the `addresses` catch-up goes on at once.)
        if primed && r.conflicts == 0 && pak.book.addresses_primed {
            break;
        }
    }
    st.hlc = hlc.last();
    Ok(total)
}
