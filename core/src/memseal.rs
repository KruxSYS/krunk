//! Secrets kept encrypted in process memory (Krunk 0.39.0).
//!
//! An unlocked vault used to hold every password, note and card number in plaintext (wiped
//! only at lock), so any dump of the process had them all. Now they stay sealed under a random
//! per-process **memory key** and are opened only where they are used (a fill, a reveal, a
//! save, a sync run), into [`Zeroizing`] buffers that are wiped right after.
//!
//! The memory key itself is never kept in the clear: a [`MemGuard`] turns it into a blob that
//! only this process can turn back, and every use unprotects that blob into a buffer on the
//! stack of [`with_key`], wiped when the closure returns.
//! - Windows: `CryptProtectMemory(CRYPTPROTECTMEMORY_SAME_PROCESS)`. Its key lives in the
//!   kernel (per boot), so a dump of the process holds only the protected blob.
//! - Android: a non-exportable AES key in the Android Keystore (Kotlin, through UniFFI).
//! - Elsewhere (tests, a guard that failed): [`PlainGuard`], the key as it is. [`guard_name`]
//!   says which one is active, for the log.
//!
//! Code running inside the process can still unprotect the key, like any secret the process
//! can use; what this stops is a memory dump (crash dump, debugger, page file) showing secrets.
//!
//! Keys are handed around by reference (`&MemKey`, `&[u8; 32]`) and never moved, so no stale
//! copy is left behind in a moved-from stack slot.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{OnceLock, RwLock};
use zeroize::{Zeroize, Zeroizing};

pub const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
const AAD: &[u8] = b"krunk-mem-v1";

/// The memory key could not be used (its guard failed) or the system RNG failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealError(pub String);

impl std::fmt::Display for SealError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "memory key: {}", self.0)
    }
}

impl std::error::Error for SealError {}

pub type SealResult<T> = Result<T, SealError>;

/// Keeps the 32-byte memory key in a form a dump of the process can't use.
pub trait MemGuard: Send + Sync {
    /// For the log ("dpapi-memory", "android-keystore", "plain").
    fn name(&self) -> &'static str;
    /// The protected form of `key` (any length).
    fn protect(&self, key: &[u8; KEY_LEN]) -> Result<Vec<u8>, String>;
    /// Writes the key `blob` protects into `out` (the caller wipes it).
    fn unprotect(&self, blob: &[u8], out: &mut [u8; KEY_LEN]) -> Result<(), String>;
}

/// No protection: the key as it is (tests, platforms without a guard, a guard that failed).
pub struct PlainGuard;

impl MemGuard for PlainGuard {
    fn name(&self) -> &'static str {
        "plain"
    }
    fn protect(&self, key: &[u8; KEY_LEN]) -> Result<Vec<u8>, String> {
        Ok(key.to_vec())
    }
    fn unprotect(&self, blob: &[u8], out: &mut [u8; KEY_LEN]) -> Result<(), String> {
        if blob.len() != KEY_LEN {
            return Err("bad key blob".into());
        }
        out.copy_from_slice(blob);
        Ok(())
    }
}

struct State {
    guard: &'static dyn MemGuard,
    blob: Vec<u8>,
    /// Why the installed guard is not used (it failed to protect the key).
    fallback: Option<String>,
    /// Secrets kept for the whole process ([`pin`]), sealed under this key; a rotation seals
    /// them again under the new one.
    pinned: Vec<([u8; NONCE_LEN], Vec<u8>)>,
}

impl Drop for State {
    fn drop(&mut self) {
        self.blob.zeroize();
        for (_, ct) in &mut self.pinned {
            ct.zeroize();
        }
    }
}

impl State {
    /// The unprotected key as a cipher (it wipes its copy on drop).
    fn cipher(&self) -> SealResult<XChaCha20Poly1305> {
        let mut raw = Zeroizing::new([0u8; KEY_LEN]);
        self.guard.unprotect(&self.blob, &mut raw).map_err(SealError)?;
        Ok(XChaCha20Poly1305::new((&*raw).into()))
    }
}

fn seal_raw(c: &XChaCha20Poly1305, data: &[u8]) -> SealResult<([u8; NONCE_LEN], Vec<u8>)> {
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|_| SealError("no system randomness".into()))?;
    let ct = c
        .encrypt(&XNonce::from(nonce), Payload { msg: data, aad: AAD })
        .map_err(|_| SealError("encryption failed".into()))?;
    Ok((nonce, ct))
}

static GUARD: OnceLock<Box<dyn MemGuard>> = OnceLock::new();
static STATE: RwLock<Option<State>> = RwLock::new(None);
/// Non-empty sealed values alive (see [`rotate_if_idle`]).
static LIVE: AtomicUsize = AtomicUsize::new(0);
/// Outermost `with_key` batches running on any thread (a rotation waits for none).
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// Installs the platform's guard. Call it once at start-up, before anything is sealed; `false`
/// if a guard was installed already or the memory key exists already (then the call has no
/// effect). The guard is first used (the key made and protected) at the first seal.
pub fn install(guard: Box<dyn MemGuard>) -> bool {
    let fresh = STATE.read().map(|s| s.is_none()).unwrap_or(false);
    fresh && GUARD.set(guard).is_ok()
}

/// A new memory key.
fn new_key() -> Zeroizing<[u8; KEY_LEN]> {
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    if getrandom::fill(key.as_mut()).is_err() {
        // No randomness at all: nothing else in the vault works either. A key of zeros keeps
        // this total (sealing still fails later on its own nonce).
        key.zeroize();
    }
    key
}

/// `key` protected by the installed guard (or plain, with the reason). A guard with one place for
/// the key (Android's page) overwrites the previous key here.
fn protect_key(key: &[u8; KEY_LEN]) -> State {
    if let Some(g) = GUARD.get() {
        match g.protect(key) {
            Ok(blob) => {
                // A guard that can't give the key back is useless: check it once.
                let mut back = Zeroizing::new([0u8; KEY_LEN]);
                match g.unprotect(&blob, &mut back) {
                    Ok(()) if *back == *key => {
                        return State { guard: g.as_ref(), blob, fallback: None, pinned: Vec::new() }
                    }
                    Ok(()) => return plain_state(key, Some(format!("{} gave a different key back", g.name()))),
                    Err(e) => return plain_state(key, Some(format!("{}: {e}", g.name()))),
                }
            }
            Err(e) => return plain_state(key, Some(format!("{}: {e}", g.name()))),
        }
    }
    plain_state(key, None)
}

fn new_state() -> State {
    protect_key(&new_key())
}

fn plain_state(key: &[u8; KEY_LEN], fallback: Option<String>) -> State {
    static PLAIN: PlainGuard = PlainGuard;
    State { guard: &PLAIN, blob: key.to_vec(), fallback, pinned: Vec::new() }
}

/// Runs `f` on the current state, making it first if needed. `batch`: counts an outermost
/// `with_key` as active while the lock is held, so a rotation either sees it or came before.
fn with_state<R>(batch: bool, f: impl FnOnce(&State) -> R) -> R {
    {
        let g = STATE.read().unwrap_or_else(|e| e.into_inner());
        if let Some(st) = g.as_ref() {
            if batch {
                ACTIVE.fetch_add(1, Ordering::SeqCst);
            }
            return f(st);
        }
    }
    let mut g = STATE.write().unwrap_or_else(|e| e.into_inner());
    if batch {
        ACTIVE.fetch_add(1, Ordering::SeqCst);
    }
    let st = g.get_or_insert_with(new_state);
    f(st)
}

/// The guard in use (it makes the memory key on the first call) and, when the installed one
/// failed, why.
pub fn guard_name() -> (&'static str, Option<String>) {
    with_state(false, |s| (s.guard.name(), s.fallback.clone()))
}

/// Replaces the memory key with a fresh one when no sealed value is alive any more (the vault
/// was locked and nothing else holds a secret), so anything sealed under the old key that is
/// still lying in freed memory can't be opened. `true` if it rotated.
pub fn rotate_if_idle() -> bool {
    rotate_keeping(&mut [])
}

/// Like [`rotate_if_idle`] when some sealed values have to outlive the lock: `keep` names them
/// all, and they are sealed again under the new key. Nothing changes (`false`) while any other
/// sealed value is alive (a sync run finishing on its worker) or a batch runs.
pub fn rotate_keeping(keep: &mut [&mut SecretBytes]) -> bool {
    let kept = keep.iter().filter(|s| !s.is_empty()).count();
    if LIVE.load(Ordering::SeqCst) != kept || CURRENT.with(|c| c.borrow().is_some()) {
        return false;
    }
    let mut g = STATE.write().unwrap_or_else(|e| e.into_inner());
    if LIVE.load(Ordering::SeqCst) != kept || ACTIVE.load(Ordering::SeqCst) != 0 {
        return false;
    }
    let key = new_key();
    let mut pinned = Vec::new();
    let mut resealed = Vec::with_capacity(keep.len());
    if let Some(old) = g.as_ref() {
        // Everything is sealed under the new key before the guard gets it: a guard with one place
        // for the key loses the old one then, and a failure up to there changes nothing.
        let Ok(oc) = old.cipher() else { return false };
        let nc = XChaCha20Poly1305::new((&*key).into());
        let again = |nonce: &[u8; NONCE_LEN], ct: &[u8]| -> Option<([u8; NONCE_LEN], Vec<u8>)> {
            let pt = oc.decrypt(&XNonce::from(*nonce), Payload { msg: ct, aad: AAD }).map(Zeroizing::new).ok()?;
            seal_raw(&nc, &pt).ok()
        };
        for (nonce, ct) in &old.pinned {
            let Some(s) = again(nonce, ct) else { return false };
            pinned.push(s);
        }
        for s in keep.iter().filter(|s| !s.is_empty()) {
            let Some(s) = again(&s.nonce, &s.ct) else { return false };
            resealed.push(s);
        }
    }
    // The old state is dropped here (its blob and pinned ciphertexts wiped).
    let mut next = protect_key(&key);
    next.pinned = pinned;
    *g = Some(next);
    for (s, (nonce, ct)) in keep.iter_mut().filter(|s| !s.is_empty()).zip(resealed) {
        s.ct.zeroize();
        s.nonce = nonce;
        s.ct = ct.into_boxed_slice();
    }
    true
}

/// Keeps `data` sealed for the whole process (a long-lived key, such as the browser's IPC key):
/// it does not hold up a rotation, which seals it again. Returns its handle for [`open_pinned`].
pub fn pin(data: &[u8]) -> SealResult<usize> {
    let mut g = STATE.write().unwrap_or_else(|e| e.into_inner());
    let st = g.get_or_insert_with(new_state);
    let sealed = seal_raw(&st.cipher()?, data)?;
    st.pinned.push(sealed);
    Ok(st.pinned.len() - 1)
}

/// The pinned secret `id`, opened (wiped when dropped).
pub fn open_pinned(id: usize) -> SealResult<Zeroizing<Vec<u8>>> {
    with_state(false, |st| {
        let (nonce, ct) = st.pinned.get(id).ok_or_else(|| SealError("no such pinned secret".into()))?;
        st.cipher()?
            .decrypt(&XNonce::from(*nonce), Payload { msg: ct, aad: AAD })
            .map(Zeroizing::new)
            .map_err(|_| SealError("a pinned secret failed authentication".into()))
    })
}

/// Non-empty sealed values alive right now (diagnostics and tests).
pub fn live_count() -> usize {
    LIVE.load(Ordering::SeqCst)
}

/// The memory key, unprotected for one batch of work (see [`with_key`]). Not `Clone`; it lives
/// only while the outermost `with_key` of its thread runs and is wiped when that returns.
pub struct MemKey {
    cipher: XChaCha20Poly1305,
}

thread_local! {
    /// The key of the `with_key` running on this thread, if any (nested calls reuse it).
    static CURRENT: std::cell::RefCell<Option<std::rc::Rc<MemKey>>> = const { std::cell::RefCell::new(None) };
}

/// Clears [`CURRENT`] when the outermost `with_key` ends (also on unwind); the key is wiped when
/// its last reference goes.
struct Reset;

impl Drop for Reset {
    fn drop(&mut self) {
        CURRENT.with(|c| c.borrow_mut().take());
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Runs `f` with the memory key: one unprotect for the whole batch. Calls nested inside `f` on
/// the same thread (a [`SecretString::reveal`] deep in a sync merge) reuse the same key, so a
/// caller wraps a big job in one `with_key` and the guard runs once.
pub fn with_key<R>(f: impl FnOnce(&MemKey) -> R) -> SealResult<R> {
    if let Some(key) = CURRENT.with(|c| c.borrow().clone()) {
        return Ok(f(&key));
    }
    let mut raw = Zeroizing::new([0u8; KEY_LEN]);
    let r = with_state(true, |st| st.guard.unprotect(&st.blob, &mut raw));
    // From here the batch counts as active; `Reset` ends it (also on an error or unwind).
    let _reset = Reset;
    r.map_err(SealError)?;
    // The cipher keeps its own copy of the key and wipes it on drop (the `zeroize` feature).
    let key = std::rc::Rc::new(MemKey { cipher: XChaCha20Poly1305::new((&*raw).into()) });
    raw.zeroize();
    CURRENT.with(|c| *c.borrow_mut() = Some(key.clone()));
    Ok(f(&key))
}

impl MemKey {
    pub fn seal_bytes(&self, data: &[u8]) -> SealResult<SecretBytes> {
        if data.is_empty() {
            return Ok(SecretBytes::default());
        }
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|_| SealError("no system randomness".into()))?;
        let ct = self
            .cipher
            .encrypt(&XNonce::from(nonce), Payload { msg: data, aad: AAD })
            .map_err(|_| SealError("encryption failed".into()))?;
        LIVE.fetch_add(1, Ordering::SeqCst);
        Ok(SecretBytes { nonce, ct: ct.into_boxed_slice() })
    }

    pub fn seal_str(&self, s: &str) -> SealResult<SecretString> {
        self.seal_bytes(s.as_bytes()).map(SecretString)
    }

    pub fn open_bytes(&self, s: &SecretBytes) -> SealResult<Zeroizing<Vec<u8>>> {
        if s.ct.is_empty() {
            return Ok(Zeroizing::new(Vec::new()));
        }
        self.cipher
            .decrypt(&XNonce::from(s.nonce), Payload { msg: &s.ct, aad: AAD })
            .map(Zeroizing::new)
            .map_err(|_| SealError("a sealed secret failed authentication".into()))
    }

    pub fn open_str(&self, s: &SecretString) -> SealResult<Zeroizing<String>> {
        let mut bytes = self.open_bytes(&s.0)?;
        // Moves the buffer (no copy); only `seal_str` makes these, so it is UTF-8.
        let v = std::mem::take(&mut *bytes);
        String::from_utf8(v).map(Zeroizing::new).map_err(|e| {
            let mut v = e.into_bytes();
            v.zeroize();
            SealError("a sealed string is not UTF-8".into())
        })
    }

    /// The 32 bytes `s` holds (a key), written into `out`.
    pub fn open_key(&self, s: &SecretBytes, out: &mut [u8; KEY_LEN]) -> SealResult<()> {
        let v = self.open_bytes(s)?;
        if v.len() != KEY_LEN {
            return Err(SealError("a sealed key has the wrong length".into()));
        }
        out.copy_from_slice(&v);
        Ok(())
    }
}

/// Bytes sealed under the memory key. The empty value is kept as nothing (no key needed). The
/// ciphertext is wiped when the value goes, so a later key rotation leaves nothing behind that
/// the current key opens.
#[derive(Default)]
pub struct SecretBytes {
    nonce: [u8; NONCE_LEN],
    ct: Box<[u8]>,
}

impl Clone for SecretBytes {
    fn clone(&self) -> Self {
        if !self.ct.is_empty() {
            LIVE.fetch_add(1, Ordering::SeqCst);
        }
        SecretBytes { nonce: self.nonce, ct: self.ct.clone() }
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        if !self.ct.is_empty() {
            self.ct.zeroize();
            LIVE.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl SecretBytes {
    pub fn new(data: &[u8]) -> SealResult<SecretBytes> {
        with_key(|k| k.seal_bytes(data))?
    }

    pub fn reveal(&self) -> SealResult<Zeroizing<Vec<u8>>> {
        if self.is_empty() {
            return Ok(Zeroizing::new(Vec::new()));
        }
        with_key(|k| k.open_bytes(self))?
    }

    pub fn is_empty(&self) -> bool {
        self.ct.is_empty()
    }

    /// The length of the secret (ciphertexts give it away anyway).
    pub fn len(&self) -> usize {
        self.ct.len().saturating_sub(TAG_LEN)
    }
}

impl std::fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecretBytes(<{} bytes sealed>)", self.len())
    }
}

/// A string sealed under the memory key: a password, a note, a card number.
#[derive(Clone, Default)]
pub struct SecretString(SecretBytes);

impl SecretString {
    pub fn new(s: &str) -> SealResult<SecretString> {
        with_key(|k| k.seal_str(s))?
    }

    /// Seals `s` and wipes it.
    pub fn take(mut s: Zeroizing<String>) -> SealResult<SecretString> {
        let out = SecretString::new(&s);
        s.zeroize();
        out
    }

    /// The plaintext, for the place it is used; wiped when dropped.
    pub fn reveal(&self) -> SealResult<Zeroizing<String>> {
        if self.is_empty() {
            return Ok(Zeroizing::new(String::new()));
        }
        with_key(|k| k.open_str(self))?
    }

    /// Whether the secret is `s` (opened only for the comparison).
    pub fn matches(&self, s: &str) -> SealResult<bool> {
        if self.is_empty() || s.is_empty() {
            return Ok(self.is_empty() && s.is_empty());
        }
        if self.len() != s.len() {
            return Ok(false);
        }
        Ok(ct_eq(self.reveal()?.as_bytes(), s.as_bytes()))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Length in bytes (UTF-8).
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether `self` and `other` hold the same text.
    pub fn same_as(&self, other: &SecretString) -> SealResult<bool> {
        if self.len() != other.len() {
            return Ok(false);
        }
        if self.is_empty() {
            return Ok(true);
        }
        with_key(|k| -> SealResult<bool> { Ok(ct_eq(k.open_str(self)?.as_bytes(), k.open_str(other)?.as_bytes())) })?
    }

    /// The sealed bytes, for [`rotate_keeping`].
    pub fn sealed_mut(&mut self) -> &mut SecretBytes {
        &mut self.0
    }

    /// Bytes that change whenever the sealed value is replaced (the ciphertext), for caches.
    pub(crate) fn fingerprint_bytes(&self) -> (&[u8], &[u8]) {
        (&self.0.nonce, &self.0.ct)
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretString(<sealed>)")
    }
}

/// Constant-time comparison of two equally long byte strings.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_round_trip_and_hide_their_text() {
        let s = SecretString::new("hunter2-secret").unwrap();
        assert_eq!(&*s.reveal().unwrap(), "hunter2-secret");
        assert_eq!(s.len(), 14);
        assert!(!s.0.ct.windows(7).any(|w| w == b"hunter2"), "ciphertext, not text");
        assert!(s.matches("hunter2-secret").unwrap());
        assert!(!s.matches("hunter2-secreT").unwrap());
        assert!(!s.matches("short").unwrap());
        let t = SecretString::new("hunter2-secret").unwrap();
        assert!(s.same_as(&t).unwrap());
        assert_ne!(s.fingerprint_bytes(), t.fingerprint_bytes(), "fresh nonce each time");
        assert!(!s.same_as(&SecretString::new("other").unwrap()).unwrap());
    }

    #[test]
    fn empty_values_need_no_key() {
        let e = SecretString::default();
        assert!(e.is_empty());
        assert_eq!(&*e.reveal().unwrap(), "");
        assert!(e.matches("").unwrap());
        assert!(!e.matches("x").unwrap());
        assert!(SecretString::new("").unwrap().is_empty());
    }

    #[test]
    fn a_tampered_secret_fails() {
        let mut s = SecretBytes::new(b"card 4111").unwrap();
        let mut ct = s.ct.to_vec();
        ct[0] ^= 1;
        s.ct = ct.into_boxed_slice();
        assert!(s.reveal().is_err());
    }

    #[test]
    fn keys_open_into_a_buffer() {
        let s = SecretBytes::new(&[7u8; KEY_LEN]).unwrap();
        let mut out = [0u8; KEY_LEN];
        with_key(|k| k.open_key(&s, &mut out)).unwrap().unwrap();
        assert_eq!(out, [7u8; KEY_LEN]);
        let short = SecretBytes::new(&[1, 2, 3]).unwrap();
        assert!(with_key(|k| k.open_key(&short, &mut out)).unwrap().is_err());
    }

    #[test]
    fn nested_uses_share_the_key() {
        let outer = with_key(|k| {
            let s = k.seal_str("inner").unwrap();
            // Nested: no second unprotect needed, same key.
            let again = SecretString::new("again").unwrap();
            (s.reveal().unwrap().to_string(), again.reveal().unwrap().to_string())
        })
        .unwrap();
        assert_eq!(outer, ("inner".to_string(), "again".to_string()));
        assert!(CURRENT.with(|c| c.borrow().is_none()), "cleared after the outer call");
    }

    #[test]
    fn rotation_waits_for_live_secrets() {
        // Other tests run in parallel and keep secrets alive: only the refusal is certain.
        let s = SecretString::new("kept").unwrap();
        assert!(live_count() >= 1);
        assert!(!rotate_if_idle(), "a live secret blocks rotation");
        assert_eq!(s.reveal().unwrap().as_str(), "kept");
        let inside = with_key(|_| rotate_if_idle()).unwrap();
        assert!(!inside, "never inside a batch");
    }

    #[test]
    fn plain_guard_round_trips() {
        let g = PlainGuard;
        let blob = g.protect(&[3u8; KEY_LEN]).unwrap();
        let mut out = [0u8; KEY_LEN];
        g.unprotect(&blob, &mut out).unwrap();
        assert_eq!(out, [3u8; KEY_LEN]);
    }
}
