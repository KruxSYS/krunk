//! The memory key renewed while some sealed values live on (an automatic lock), with a guard that
//! has one place for the key, as on Android: its own process, one test.

use lb_core::login_memory::{PendingLogins, Verifiers};
use lb_core::memseal::{self, MemGuard, SecretString, KEY_LEN};
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

/// One slot: protecting a new key loses the one before.
struct Slot(Arc<Mutex<[u8; KEY_LEN]>>);

impl MemGuard for Slot {
    fn name(&self) -> &'static str {
        "one slot"
    }
    fn protect(&self, key: &[u8; KEY_LEN]) -> Result<Vec<u8>, String> {
        *self.0.lock().unwrap() = *key;
        Ok(b"slot".to_vec())
    }
    fn unprotect(&self, _: &[u8], out: &mut [u8; KEY_LEN]) -> Result<(), String> {
        *out = *self.0.lock().unwrap();
        Ok(())
    }
}

#[test]
fn what_outlives_an_automatic_lock_moves_to_the_new_key() {
    let slot = Arc::new(Mutex::new([0u8; KEY_LEN]));
    assert!(memseal::install(Box::new(Slot(slot.clone()))));
    let pinned = memseal::pin(b"ipc key").unwrap();
    let mut verifiers = Verifiers::new();
    verifiers.learn("https://a.example", "me", "s3cret");
    let mut held = PendingLogins::default();
    held.hold("https://b.example", 1, "me", Zeroizing::new("held one".into()), 1);
    let mut empty = SecretString::default();
    let vault = SecretString::new("a vault password").unwrap();
    let before = *slot.lock().unwrap();

    let renew = |v: &mut Verifiers, h: &mut PendingLogins, e: &mut SecretString| {
        let mut keep: Vec<_> = v.sealed_mut().chain(h.sealed_mut()).collect();
        keep.push(e.sealed_mut());
        memseal::rotate_keeping(&mut keep)
    };
    assert!(!renew(&mut verifiers, &mut held, &mut empty), "the vault is still open");
    assert_eq!(*slot.lock().unwrap(), before, "nothing changed");
    assert!(verifiers.knows("https://a.example", "me", "s3cret"));
    drop(vault);

    assert!(!memseal::rotate_if_idle(), "the survivors are not named");
    assert!(renew(&mut verifiers, &mut held, &mut empty));
    assert_ne!(*slot.lock().unwrap(), before, "a fresh key");
    assert!(verifiers.knows("https://a.example", "me", "s3cret"));
    assert!(!verifiers.knows("https://a.example", "me", "other"));
    assert_eq!(held.take_all(2)[0].password.reveal().unwrap().as_str(), "held one");
    assert_eq!(&memseal::open_pinned(pinned).unwrap()[..], b"ipc key");
    assert!(empty.is_empty());
    verifiers.clear();
    assert_eq!(memseal::live_count(), 0);
    assert!(memseal::rotate_if_idle());
}
