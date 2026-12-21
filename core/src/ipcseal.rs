//! Sealed messages between the browser process and its renderers (Windows, Krunk 0.39.0).
//!
//! The message bridge carries what pages send (a typed login, the master password from the
//! passwords page or the unlock prompt) and what Krunk sends back to them (a fill, a revealed
//! password). The engine copies every process message several times (its value objects, the IPC
//! buffers) and frees those copies without wiping them, so secrets used to linger in the browser
//! process's memory. Now the bridge seals each message end to end:
//! - each renderer has the browser's public key (on its command line) and seals everything it
//!   sends to it with HPKE (base mode, X25519-HKDF-SHA256, ChaCha20-Poly1305), naming its own
//!   public key (bound into the seal) for answers;
//! - answers that carry a secret are sealed to that renderer's key.
//!
//! The engine only ever sees ciphertext; the plaintext exists where the message is made and
//! where it is used, in buffers that are wiped. The browser's private key is kept sealed under
//! the memory key ([`crate::memseal`]).
//!
//! Format: `[VERSION] [reply key flag] [reply key (32), if flagged] [enc (32)] [ct]`.

use crate::sync::crypto::{self, Sealed};
use zeroize::Zeroizing;

const VERSION: u8 = 1;
const INFO: &[u8] = b"krunk-ipc-v1";
const KEY_LEN: usize = 32;

/// A fresh X25519 key pair (private, public).
pub fn keypair() -> Option<(Zeroizing<[u8; KEY_LEN]>, [u8; KEY_LEN])> {
    let mut ikm = Zeroizing::new([0u8; KEY_LEN]);
    getrandom::fill(ikm.as_mut()).ok()?;
    let (sk, pk) = crypto::hpke_derive_keypair(ikm.as_ref());
    Some((Zeroizing::new(sk), pk))
}

fn info(reply: Option<&[u8; KEY_LEN]>) -> Vec<u8> {
    let mut i = INFO.to_vec();
    if let Some(r) = reply {
        i.extend_from_slice(r);
    }
    i
}

/// Seals `pt` to `to`; `reply` is the sender's public key for answers (bound into the seal).
pub fn seal(to: &[u8; KEY_LEN], reply: Option<&[u8; KEY_LEN]>, pt: &[u8]) -> Option<Vec<u8>> {
    let s = crypto::seal(to, &info(reply), pt).ok()?;
    let mut out = Vec::with_capacity(2 + KEY_LEN * 2 + s.ct.len());
    out.push(VERSION);
    match reply {
        Some(r) => {
            out.push(1);
            out.extend_from_slice(r);
        }
        None => out.push(0),
    }
    out.extend_from_slice(&s.enc);
    out.extend_from_slice(&s.ct);
    Some(out)
}

/// Opens a sealed message with the recipient's private key: the sender's reply key, if it named
/// one, and the plaintext (wiped when dropped).
#[allow(clippy::type_complexity)]
pub fn open(sk: &[u8; KEY_LEN], data: &[u8]) -> Option<(Option<[u8; KEY_LEN]>, Zeroizing<Vec<u8>>)> {
    let (&version, rest) = data.split_first()?;
    if version != VERSION {
        return None;
    }
    let (&flag, mut rest) = rest.split_first()?;
    let reply = match flag {
        0 => None,
        1 => {
            let (r, tail) = rest.split_at_checked(KEY_LEN)?;
            rest = tail;
            Some(<[u8; KEY_LEN]>::try_from(r).ok()?)
        }
        _ => return None,
    };
    let (enc, ct) = rest.split_at_checked(KEY_LEN)?;
    let sealed = Sealed { enc: enc.try_into().ok()?, ct: ct.to_vec() };
    let pt = crypto::open(sk, &info(reply.as_ref()), &sealed).ok()?;
    Some((reply, pt))
}

/// A public key as hex (for a command-line switch) and back.
pub fn key_hex(pk: &[u8; KEY_LEN]) -> String {
    pk.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn key_from_hex(s: &str) -> Option<[u8; KEY_LEN]> {
    let s = s.trim();
    if s.len() != KEY_LEN * 2 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; KEY_LEN];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_with_and_without_a_reply_key() {
        let (bsk, bpk) = keypair().unwrap();
        let (_rsk, rpk) = keypair().unwrap();
        let msg = br#"{"cmd":"vaultUnlock","password":"master pw"}"#;
        let sealed = seal(&bpk, Some(&rpk), msg).unwrap();
        assert!(!sealed.windows(9).any(|w| w == b"master pw"), "ciphertext only");
        let (reply, pt) = open(&bsk, &sealed).unwrap();
        assert_eq!(reply, Some(rpk));
        assert_eq!(&pt[..], msg);
        let plain = seal(&bpk, None, b"x").unwrap();
        assert_eq!(open(&bsk, &plain).map(|(r, p)| (r, p.to_vec())), Some((None, b"x".to_vec())));
    }

    #[test]
    fn wrong_key_or_tampering_fails() {
        let (_bsk, bpk) = keypair().unwrap();
        let (other, _) = keypair().unwrap();
        let (_, rpk) = keypair().unwrap();
        let sealed = seal(&bpk, Some(&rpk), b"secret").unwrap();
        assert!(open(&other, &sealed).is_none());
        let (bsk2, bpk2) = keypair().unwrap();
        let mut s = seal(&bpk2, Some(&rpk), b"secret").unwrap();
        s[3] ^= 1; // the reply key is bound into the seal
        assert!(open(&bsk2, &s).is_none());
        assert!(open(&bsk2, &[]).is_none());
        assert!(open(&bsk2, &[1, 1, 0]).is_none());
    }

    #[test]
    fn keys_as_hex() {
        let (_, pk) = keypair().unwrap();
        assert_eq!(key_from_hex(&key_hex(&pk)), Some(pk));
        assert_eq!(key_from_hex("zz"), None);
        assert_eq!(key_from_hex(&"é".repeat(32)), None);
    }
}
