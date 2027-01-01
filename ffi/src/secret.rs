//! Secrets on their way across the boundary (Android 0.19.1): UTF-8 bytes, not strings. Kotlin can
//! wipe a `ByteArray`, never a `String`. On this side the bytes move into a wiped buffer at once;
//! UniFFI's own transfer buffers are zeroed by the allocator when they are freed (`wipe`).

use zeroize::{Zeroize, Zeroizing};

/// The bytes were not UTF-8. Says nothing about them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NotUtf8;

/// A secret from Kotlin as text; the buffer is moved, not copied.
pub(crate) fn text(bytes: Vec<u8>) -> Result<Zeroizing<String>, NotUtf8> {
    String::from_utf8(bytes).map(Zeroizing::new).map_err(|e| {
        // The error holds the bytes: wiped, and never formatted.
        e.into_bytes().zeroize();
        NotUtf8
    })
}

/// A secret for Kotlin; the buffer is moved, not copied.
pub(crate) fn bytes(mut text: Zeroizing<String>) -> Vec<u8> {
    std::mem::take(&mut *text).into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_moves_in_and_out_without_a_copy() {
        let given = "pässwörd 🔑".as_bytes().to_vec();
        let at = given.as_ptr();
        let t = text(given).unwrap();
        assert_eq!(t.as_str(), "pässwörd 🔑");
        assert_eq!(t.as_ptr(), at, "the same buffer");
        let back = bytes(t);
        assert_eq!(back.as_ptr(), at);
        assert_eq!(back, "pässwörd 🔑".as_bytes());
    }

    #[test]
    fn what_is_not_utf8_is_refused_without_quoting_it() {
        for bad in [b"s3cret\xff".to_vec(), vec![0xC3], vec![0xED, 0xA0, 0x80]] {
            let e = text(bad).unwrap_err();
            assert_eq!(format!("{e:?}"), "NotUtf8");
        }
        assert_eq!(text(Vec::new()).unwrap().as_str(), "");
    }
}
