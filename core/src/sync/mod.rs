//! End-to-end encrypted sync: the crypto core (docs/sync/PROTOCOL.md).
//!
//! Pure functions only: no I/O, no clock, no network. The app wires this up in milestone S6,
//! and Android uses the same code through UniFFI. Every label is in [`labels`]; every format
//! is pinned by the frozen test vectors in `core/tests/fixtures/sync/`.

pub mod api;
pub mod client;
pub mod codes;
pub mod coll;
pub mod crypto;
pub mod dir;
pub mod engine;
pub mod envelope;
pub mod fracidx;
pub mod hlc;
pub mod keys;
pub mod labels;
pub mod local;
pub mod normalize;
pub mod pak;
pub mod poll;
pub mod rotate;
pub mod sas;
pub mod sched;
pub mod state;
pub mod view;

#[cfg(test)]
mod vectors;

/// `account_id`: 16 raw bytes (a UUIDv4 from the server), bound into every salt, AAD and MAC.
pub type AccountId = [u8; 16];

/// Why a sync crypto operation was refused. Never carries secret material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncError {
    /// Input that doesn't parse, or has the wrong length or version.
    Malformed(&'static str),
    /// Authentication failed: wrong key, tampered or swapped data.
    Auth,
    /// KDF parameters below the built-in floor (PROTOCOL §5.1).
    WeakKdf,
    /// A public key whose Diffie-Hellman result would be all zeros (low order).
    LowOrderKey,
    /// The OS random generator failed.
    Random,
    /// Larger than the protocol allows.
    TooLarge,
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SyncError::Malformed(what) => write!(f, "malformed {what}"),
            SyncError::Auth => f.write_str("authentication failed"),
            SyncError::WeakKdf => f.write_str("key-derivation parameters below the minimum"),
            SyncError::LowOrderKey => f.write_str("invalid public key"),
            SyncError::Random => f.write_str("random number generator failed"),
            SyncError::TooLarge => f.write_str("too large"),
        }
    }
}

impl std::error::Error for SyncError {}

#[cfg(test)]
mod engine_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod memserver;
#[cfg(test)]
mod pak_tests;
#[cfg(test)]
mod rotate_tests;
