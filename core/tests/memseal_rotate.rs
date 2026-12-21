//! The memory key rotates once nothing sealed is alive (its own process: no other test's
//! secrets are around).

use lb_core::memseal::{self, SecretString};

#[test]
fn rotates_when_idle_and_keeps_working() {
    let pinned = memseal::pin(b"long-lived key").unwrap();
    let s = SecretString::new("before").unwrap();
    assert!(!memseal::rotate_if_idle(), "a live secret blocks it");
    let copy = s.clone();
    drop(s);
    assert!(!memseal::rotate_if_idle(), "the clone is alive too");
    assert_eq!(copy.reveal().unwrap().as_str(), "before");
    drop(copy);
    assert_eq!(memseal::live_count(), 0);
    assert!(memseal::rotate_if_idle(), "nothing alive: a fresh key");
    let t = SecretString::new("after").unwrap();
    assert_eq!(t.reveal().unwrap().as_str(), "after");
    assert!(SecretString::default().reveal().unwrap().is_empty());
    assert_eq!(&memseal::open_pinned(pinned).unwrap()[..], b"long-lived key", "sealed again, not lost");
}
