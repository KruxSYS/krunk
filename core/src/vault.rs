//! Password vault.
//!
//! Key hierarchy:
//!
//! ```text
//! master password --Argon2id(salt, m, t, p)--> KEK (32 bytes, never stored)
//! KEK --XChaCha20-Poly1305--> check record   (proves the password is right)
//! KEK --XChaCha20-Poly1305--> wrapped VK     (random 32-byte vault key)
//!     --KeyWrapper (DPAPI CurrentUser on Windows)--> stored "vaultKey"
//! VK  --XChaCha20-Poly1305, fresh 24-byte nonce, AAD = entry id--> each entry
//! VK  --XChaCha20-Poly1305--> manifest (entry ids + generation)
//!
//! recovery phrase (24 BIP39 words = 256 bits, never stored)
//!     --Argon2id(recovery salt, ≥ the master's cost)--> seed --HPKE DeriveKeyPair--> X25519 key pair
//! VK  --HPKE base (X25519-HKDF-SHA256, HKDF-SHA256, ChaCha20Poly1305) to the public key-->
//!     --KeyWrapper--> stored "recovery.sealed" (format 3, Krunk 0.7.0)
//! ```
//!
//! The recovery slot keeps only the public key, so every save seals the current VK to it: a
//! changed master password (new VK) keeps the phrase valid without knowing it, and a new phrase
//! (new key pair) makes the old one useless. Like the master path it needs the same Windows
//! account (DPAPI).
//!
//! The file is JSON with base64 fields. Writes go to a temp file that is synced and then
//! renamed over the old one, so the vault is never half-written.
//!
//! In memory (0.39.0, [`crate::memseal`]): an unlocked vault keeps passwords, notes, card numbers
//! and billing addresses, the KEK, the VK and sync's part sealed under the process's memory key;
//! they are opened only where they are used, into `Zeroizing` buffers. Origins and usernames stay
//! readable (matching and listing need them). There is no plaintext KEK at all: the password is
//! checked against the key-check record, and the wrapped VK is written as it was read (both are
//! remade only when the keys change). A save re-seals only the logins that changed (a cache of
//! each login's file ciphertext), so it does not open every password. Locking the vault means
//! dropping the [`Vault`].

use crate::memseal::{self, MemKey, SealError, SecretBytes, SecretString};
use crate::urlclean::origin_of;
use argon2::{Algorithm, Argon2, Params, Version};
use base64ct::{Base64, Encoding};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use zeroize::{Zeroize, Zeroizing};

pub mod related;

const FORMAT: u32 = 1;
/// Format 2 (Krunk 0.6.0): the same file plus sealed payment cards. Written only once a
/// card exists, so vaults without cards stay byte-identical to 0.5.2's.
const FORMAT_CARDS: u32 = 2;
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;
const SALT_LEN: usize = 16;
// The browser's name before the rename to Krunk. Part of the vault format:
// changing it would make every existing vault fail to unlock.
const CHECK_PLAINTEXT: &[u8] = b"LightBrowser vault key check v1";
const AAD_CHECK: &[u8] = b"lb-vault:check";
const AAD_VAULT_KEY: &[u8] = b"lb-vault:vault-key";
const AAD_MANIFEST: &[u8] = b"lb-vault:manifest";
const AAD_CARD_PREFIX: &[u8] = b"lb-vault:card:";
/// Format 3 (Krunk 0.7.0): formats 1/2 plus a recovery slot. Written only while a recovery
/// phrase exists, so vaults without one stay readable by 0.6.0.
const FORMAT_RECOVERY: u32 = 3;
/// HPKE `info` of the recovery seal.
const RECOVERY_INFO: &[u8] = b"krunk-vault-recovery-v1";
/// Format 4 (Krunk 0.9.0, sync S5; PROTOCOL §8 says "format 2", which 0.6.0's cards had taken):
/// formats 1–3 plus the sealed sync part. Written only while sync keeps state in the vault, so
/// vaults without it stay readable by 0.8.0.
const FORMAT_SYNC: u32 = 4;
const AAD_SYNC: &[u8] = b"lb-vault:sync";
/// Format 5 (Krunk 0.37.0): formats 1–4 plus sealed addresses (names, postal address, phone,
/// e-mail for form autofill). Written only once an address exists, so vaults without any stay
/// byte-identical to 0.36.2's and readable by it and by Android 0.17.0. An older build opening a
/// format-5 vault stops at the format check ("unsupported format") before anything is written.
const FORMAT_ADDRESSES: u32 = 5;
const AAD_ADDRESS_PREFIX: &[u8] = b"lb-vault:address:";
/// The formats this version opens.
const READ_FORMATS: [u32; 5] = [FORMAT, FORMAT_CARDS, FORMAT_RECOVERY, FORMAT_SYNC, FORMAT_ADDRESSES];

/// Minimum master-password length accepted by `create` and `change_password`.
pub const MIN_MASTER_LEN: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultError {
    /// The master password is wrong (or the header was tampered with).
    WrongPassword,
    /// Too many failed attempts; try again after this many milliseconds.
    RateLimited {
        wait_ms: u64,
    },
    /// The vault file failed authentication or does not parse.
    Corrupt(String),
    /// The key wrapper (DPAPI) failed, e.g. the file came from another user or machine.
    Wrap(String),
    WeakPassword,
    InvalidEntry(&'static str),
    NotFound,
    Io(String),
    Random,
    /// The recovery phrase does not open this vault (0.7.0).
    WrongPhrase,
    /// The vault has no recovery phrase.
    NoRecovery,
}

impl std::fmt::Display for VaultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VaultError::WrongPassword => write!(f, "Wrong master password"),
            VaultError::RateLimited { wait_ms } => {
                write!(f, "Too many attempts; try again in {} s", wait_ms.div_ceil(1000))
            }
            VaultError::Corrupt(m) => write!(f, "Vault file is damaged: {m}"),
            VaultError::Wrap(m) => write!(f, "Vault key cannot be unwrapped on this account/machine: {m}"),
            VaultError::WeakPassword => write!(f, "Master password must be at least {MIN_MASTER_LEN} characters"),
            VaultError::InvalidEntry(m) => write!(f, "Invalid entry: {m}"),
            VaultError::NotFound => write!(f, "Entry not found"),
            VaultError::Io(m) => write!(f, "Vault I/O error: {m}"),
            VaultError::Random => write!(f, "System random number generator failed"),
            VaultError::WrongPhrase => write!(f, "This recovery phrase does not open the vault"),
            VaultError::NoRecovery => write!(f, "This vault has no recovery phrase"),
        }
    }
}

impl std::error::Error for VaultError {}

/// The memory key failed (its guard): reported like a key-wrapping failure.
impl From<SealError> for VaultError {
    fn from(e: SealError) -> Self {
        VaultError::Wrap(e.to_string())
    }
}

pub type VResult<T> = Result<T, VaultError>;

/// Defence-in-depth wrapping of the (already encrypted) vault key. On
/// Windows this is DPAPI with the CurrentUser scope, which makes a copied
/// vault file useless on another account or machine.
pub trait KeyWrapper {
    /// Name stored in the file so a mismatched wrapper is detected.
    fn name(&self) -> &'static str;
    fn protect(&self, data: &[u8]) -> Result<Vec<u8>, String>;
    fn unprotect(&self, data: &[u8]) -> Result<Zeroizing<Vec<u8>>, String>;
}

/// No extra wrapping (tests and non-Windows builds).
pub struct NoWrap;

impl KeyWrapper for NoWrap {
    fn name(&self) -> &'static str {
        "none"
    }
    fn protect(&self, data: &[u8]) -> Result<Vec<u8>, String> {
        Ok(data.to_vec())
    }
    fn unprotect(&self, data: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
        Ok(Zeroizing::new(data.to_vec()))
    }
}

/// Argon2id cost parameters, stored in the vault file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KdfParams {
    /// Memory in KiB.
    pub m_kib: u32,
    pub t: u32,
    pub p: u32,
}

impl Default for KdfParams {
    /// 64 MiB, 3 passes, 1 lane.
    fn default() -> Self {
        KdfParams { m_kib: 64 * 1024, t: 3, p: 1 }
    }
}

impl KdfParams {
    /// Cheap parameters for unit tests only.
    pub fn insecure_for_tests() -> Self {
        KdfParams { m_kib: 64, t: 1, p: 1 }
    }

    /// Upper bounds stop a crafted file from making unlock hang or OOM.
    fn sane(&self) -> bool {
        (8..=4 * 1024 * 1024).contains(&self.m_kib) && (1..=64).contains(&self.t) && (1..=16).contains(&self.p)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct KdfRecord {
    alg: String,
    #[serde(flatten)]
    params: KdfParams,
    salt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sealed {
    nonce: String,
    ct: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SealedEntry {
    id: String,
    nonce: String,
    ct: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VaultFile {
    format: u32,
    kdf: KdfRecord,
    wrap: String,
    check: Sealed,
    /// `wrapper.protect(nonce || AEAD_KEK(VK))`, base64.
    vault_key: String,
    manifest: Sealed,
    entries: Vec<SealedEntry>,
    /// Payment cards (format 2); absent in files without any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    cards: Vec<SealedEntry>,
    /// The recovery slot (format 3); absent without a recovery phrase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recovery: Option<RecoverySlot>,
    /// The sealed sync part (format 4); absent while sync keeps nothing in the vault.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sync: Option<Sealed>,
    /// Addresses (format 5); absent in files without any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    addresses: Vec<SealedEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecoverySlot {
    kdf: KdfRecord,
    /// The X25519 public key the vault key is sealed to.
    public: String,
    /// `wrapper.protect(enc || ct)` of the HPKE seal of the vault key, base64.
    sealed: String,
    /// When the phrase was made (unix ms).
    created: i64,
}

/// The recovery slot of an unlocked vault (no secret in it).
#[derive(Debug, Clone, Copy)]
struct RecoveryKey {
    params: KdfParams,
    salt: [u8; SALT_LEN],
    public: [u8; 32],
    created: i64,
}

/// The recovery cost: the master's, at least the default (the phrase protects the same keys).
fn recovery_params(master: KdfParams) -> KdfParams {
    // (Unit tests with the cheap parameters stay cheap.)
    if cfg!(test) && master == KdfParams::insecure_for_tests() {
        return master;
    }
    let d = KdfParams::default();
    KdfParams { m_kib: master.m_kib.max(d.m_kib), t: master.t.max(d.t), p: master.p.max(d.p) }
}

/// The phrase's key pair (secret, public).
fn recovery_keypair(
    phrase: &crate::recovery::Phrase,
    salt: &[u8; SALT_LEN],
    params: KdfParams,
) -> VResult<(Zeroizing<[u8; 32]>, [u8; 32])> {
    let mut seed = Zeroizing::new([0u8; KEY_LEN]);
    let p = Params::new(params.m_kib, params.t, params.p, Some(KEY_LEN))
        .map_err(|e| VaultError::Corrupt(format!("KDF parameters: {e}")))?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, p)
        .hash_password_into(phrase.entropy(), salt, seed.as_mut())
        .map_err(|e| VaultError::Corrupt(format!("KDF: {e}")))?;
    let (sk, pk) = crate::sync::crypto::hpke_derive_keypair(seed.as_ref());
    Ok((Zeroizing::new(sk), pk))
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    generation: u64,
    ids: Vec<String>,
    /// The card ids, in file order (format 2); absent without cards.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    card_ids: Vec<String>,
    /// SHA-256 of the sealed sync part (format 4), so an older one can't be put back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sync: Option<String>,
    /// The address ids, in file order (format 5); absent without addresses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    address_ids: Vec<String>,
}

/// What sync keeps inside the vault (PROTOCOL §8), sealed under the vault key: `state` is owned
/// by `core::sync` (the vault X25519 key, PAK by epoch, the PAK pins), `dirty` lists the entries
/// changed since sync last pushed them (the PAK queue, so it never sits outside the vault).
///
/// 0.39.0: `state` is sealed under the memory key while the vault is open ([`VaultSync::state`]
/// opens it where sync uses it).
#[derive(Clone, Default)]
pub struct VaultSync {
    pub state: SecretBytes,
    pub dirty: Vec<String>,
}

impl VaultSync {
    pub fn new(state: &[u8], dirty: Vec<String>) -> VResult<VaultSync> {
        Ok(VaultSync { state: SecretBytes::new(state)?, dirty })
    }

    /// The state, opened for its use.
    pub fn state(&self) -> VResult<Zeroizing<Vec<u8>>> {
        Ok(self.state.reveal()?)
    }
}

/// The sync part as the file has it (inside the vault-key seal).
#[derive(Serialize)]
struct VaultSyncOut<'a> {
    state: &'a str,
    dirty: &'a [String],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VaultSyncIn {
    #[serde(with = "zeroizing_b64")]
    state: Zeroizing<Vec<u8>>,
    #[serde(default)]
    dirty: Vec<String>,
}

impl std::fmt::Debug for VaultSync {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultSync")
            .field("state", &format_args!("<{} bytes>", self.state.len()))
            .field("dirty", &self.dirty.len())
            .finish()
    }
}

mod zeroizing_b64 {
    use base64ct::{Base64, Encoding};
    use serde::{Deserialize, Deserializer};
    use zeroize::Zeroizing;

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Zeroizing<Vec<u8>>, D::Error> {
        let text = Zeroizing::new(String::deserialize(d)?);
        Base64::decode_vec(&text).map(Zeroizing::new).map_err(serde::de::Error::custom)
    }
}

fn sync_hash(sealed: &Sealed) -> String {
    b64(&crate::sync::crypto::sha256(&[sealed.nonce.as_bytes(), b".", sealed.ct.as_bytes()]))
}

/// A decrypted payment card (Krunk 0.6.0). The security code is never stored.
#[derive(Clone)]
pub struct Card {
    pub id: String,
    /// Digits only (12–19); sealed in memory.
    pub number: SecretString,
    pub exp_month: u8,
    pub exp_year: u16,
    pub name: String,
    pub nickname: String,
    /// Billing address, free text (optional); sealed in memory.
    pub address: SecretString,
    pub created: i64,
    pub updated: i64,
}

impl std::fmt::Debug for Card {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Card")
            .field("id", &self.id)
            .field("number", &"<redacted>")
            .field("nickname", &self.nickname)
            .finish()
    }
}

#[derive(Serialize)]
struct CardOut<'a> {
    number: &'a str,
    exp_month: u8,
    exp_year: u16,
    name: &'a str,
    nickname: &'a str,
    address: &'a str,
    created: i64,
    updated: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CardIn {
    number: Zeroizing<String>,
    exp_month: u8,
    exp_year: u16,
    name: String,
    nickname: String,
    address: Zeroizing<String>,
    created: i64,
    updated: i64,
}

/// A card as listed (masked: the brand and the last four digits only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CardSummary {
    pub id: String,
    pub nickname: String,
    pub brand: String,
    pub last4: String,
    pub exp_month: u8,
    pub exp_year: u16,
    pub name: String,
    pub has_address: bool,
}

/// The card brand from the number's leading digits (display only).
pub fn card_brand(number: &str) -> &'static str {
    let starts = |p: &str| number.starts_with(p);
    let in_range = |lo: u32, hi: u32, n: usize| {
        number.get(..n).and_then(|s| s.parse::<u32>().ok()).is_some_and(|v| (lo..=hi).contains(&v))
    };
    if number.is_empty() {
        ""
    } else if starts("4") {
        "Visa"
    } else if in_range(51, 55, 2) || in_range(2221, 2720, 4) {
        "Mastercard"
    } else if starts("34") || starts("37") {
        "American Express"
    } else if starts("6011") || starts("65") || in_range(644, 649, 3) {
        "Discover"
    } else if starts("35") {
        "JCB"
    } else if starts("36") || starts("38") || starts("39") || in_range(300, 305, 3) {
        "Diners Club"
    } else if starts("62") {
        "UnionPay"
    } else {
        "Card"
    }
}

/// Digits only, 12–19 of them, passing the Luhn check (spaces and dashes may separate groups).
pub fn normalize_card_number(text: &str) -> Option<String> {
    if text.chars().any(|c| !(c.is_ascii_digit() || c == ' ' || c == '-')) {
        return None;
    }
    let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
    ((12..=19).contains(&digits.len()) && luhn_ok(&digits)).then_some(digits)
}

pub fn luhn_ok(digits: &str) -> bool {
    let mut sum = 0u32;
    for (i, c) in digits.bytes().rev().enumerate() {
        if !c.is_ascii_digit() {
            return false;
        }
        let mut d = u32::from(c - b'0');
        if i % 2 == 1 {
            d *= 2;
            if d > 9 {
                d -= 9;
            }
        }
        sum += d;
    }
    !digits.is_empty() && sum.is_multiple_of(10)
}

fn card_aad(id: &str) -> Vec<u8> {
    let mut v = AAD_CARD_PREFIX.to_vec();
    v.extend_from_slice(id.as_bytes());
    v
}

pub(crate) fn validate_card(
    number: &str,
    exp_month: u8,
    exp_year: u16,
    name: &str,
    nickname: &str,
    address: &str,
) -> VResult<()> {
    if normalize_card_number(number).as_deref() != Some(number) {
        return Err(VaultError::InvalidEntry("card number"));
    }
    if !(1..=12).contains(&exp_month) || !(2000..=2100).contains(&exp_year) {
        return Err(VaultError::InvalidEntry("expiry"));
    }
    if name.chars().count() > 128 || nickname.chars().count() > 64 || address.len() > 2048 {
        return Err(VaultError::InvalidEntry("card text too long"));
    }
    Ok(())
}

// ------------------------------------------------------------------ addresses (0.37.0)

/// The fields of an address (0.37.0): what form autofill fills for names, postal addresses,
/// phone numbers and e-mail addresses. Every field is optional text and wiped on drop. The same
/// shape is sealed in the vault and synced (collection `addresses`, under PAK).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddressFields {
    #[serde(default)]
    pub given_name: Zeroizing<String>,
    #[serde(default)]
    pub additional_name: Zeroizing<String>,
    #[serde(default)]
    pub family_name: Zeroizing<String>,
    #[serde(default)]
    pub organization: Zeroizing<String>,
    /// Street address, one line per line of the address.
    #[serde(default)]
    pub street: Zeroizing<String>,
    #[serde(default)]
    pub city: Zeroizing<String>,
    /// State, province or region.
    #[serde(default)]
    pub region: Zeroizing<String>,
    #[serde(default)]
    pub postal_code: Zeroizing<String>,
    /// ISO 3166-1 alpha-2 code (`DE`), upper case; may be empty when only a name is known.
    #[serde(default)]
    pub country: Zeroizing<String>,
    #[serde(default)]
    pub country_name: Zeroizing<String>,
    /// One phone number, as typed.
    #[serde(default)]
    pub phone: Zeroizing<String>,
    #[serde(default)]
    pub email: Zeroizing<String>,
    /// The user's label for the entry ("Home", "Work").
    #[serde(default)]
    pub nickname: Zeroizing<String>,
}

impl AddressFields {
    /// Every field with its name (fixed order), for validation, comparison and redaction.
    pub fn named(&self) -> [(&'static str, &str); 13] {
        [
            ("givenName", &self.given_name),
            ("additionalName", &self.additional_name),
            ("familyName", &self.family_name),
            ("organization", &self.organization),
            ("street", &self.street),
            ("city", &self.city),
            ("region", &self.region),
            ("postalCode", &self.postal_code),
            ("country", &self.country),
            ("countryName", &self.country_name),
            ("phone", &self.phone),
            ("email", &self.email),
            ("nickname", &self.nickname),
        ]
    }

    /// The full name ("Ann B. Smith"), from the parts that are set.
    pub fn full_name(&self) -> String {
        [self.given_name.as_str(), self.additional_name.as_str(), self.family_name.as_str()]
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Trims every field, upper-cases the country code and normalises line ends in the street.
    pub fn tidy(&mut self) {
        let fix = |z: &mut Zeroizing<String>| {
            let t = Zeroizing::new(z.trim().to_string());
            *z = t;
        };
        for z in [
            &mut self.given_name,
            &mut self.additional_name,
            &mut self.family_name,
            &mut self.organization,
            &mut self.city,
            &mut self.region,
            &mut self.postal_code,
            &mut self.country_name,
            &mut self.phone,
            &mut self.email,
            &mut self.nickname,
        ] {
            fix(z);
        }
        let street = Zeroizing::new(
            self.street
                .replace("\r\n", "\n")
                .replace('\r', "\n")
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join("\n"),
        );
        self.street = street;
        let country = Zeroizing::new(self.country.trim().to_ascii_uppercase());
        self.country = country;
    }

    /// Nothing but (possibly) a nickname is set.
    pub fn is_empty(&self) -> bool {
        self.named().iter().all(|(n, v)| *n == "nickname" || v.trim().is_empty())
    }
}

impl std::fmt::Debug for AddressFields {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AddressFields(<redacted>)")
    }
}

/// A decrypted address (0.37.0).
#[derive(Clone, PartialEq, Eq)]
pub struct Address {
    pub id: String,
    pub fields: AddressFields,
    pub created: i64,
    pub updated: i64,
}

impl std::fmt::Debug for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Address").field("id", &self.id).finish_non_exhaustive()
    }
}

#[derive(Serialize)]
struct AddressOut<'a> {
    fields: &'a AddressFields,
    created: i64,
    updated: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddressIn {
    fields: AddressFields,
    created: i64,
    updated: i64,
}

/// An address as listed: the name and the city (plus the label), nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddressSummary {
    pub id: String,
    pub nickname: String,
    pub name: String,
    pub city: String,
    pub country: String,
}

/// How a submitted address relates to the stored ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressMatch {
    /// Nothing like it is stored: offer to save it.
    New,
    /// Already stored (every field that was filled in equals the stored one): no offer.
    Same(String),
    /// The same person and place or contact with some other values: offer to update this one.
    Similar(String),
}

/// A phone number reduced for comparisons: the digits, with a leading `+` kept.
pub fn normalize_phone(text: &str) -> String {
    let t = text.trim();
    let mut out: String = t.chars().filter(char::is_ascii_digit).collect();
    if t.starts_with('+') {
        out.insert(0, '+');
    } else if let Some(rest) = out.strip_prefix("00") {
        out = format!("+{rest}");
    }
    out
}

/// Text compared without case, accents of the common Latin letters, punctuation or spacing.
fn loose(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'ä' | 'á' | 'à' | 'â' | 'å' | 'ã' => 'a',
            'ö' | 'ó' | 'ò' | 'ô' | 'õ' | 'ø' => 'o',
            'ü' | 'ú' | 'ù' | 'û' => 'u',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ç' => 'c',
            'ñ' => 'n',
            'ß' => 's',
            c => c,
        })
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn address_field_same(name: &str, a: &str, b: &str) -> bool {
    match name {
        "phone" => normalize_phone(a) == normalize_phone(b),
        "email" => a.trim().eq_ignore_ascii_case(b.trim()),
        _ => loose(a) == loose(b),
    }
}

fn address_aad(id: &str) -> Vec<u8> {
    let mut v = AAD_ADDRESS_PREFIX.to_vec();
    v.extend_from_slice(id.as_bytes());
    v
}

/// The checks every stored address passes: length caps, a plausible country code and at least
/// one field besides the label.
pub fn validate_address(f: &AddressFields) -> VResult<()> {
    if f.is_empty() {
        return Err(VaultError::InvalidEntry("empty address"));
    }
    for (name, v) in f.named() {
        let max = match name {
            "street" => 1024,
            "email" => 254,
            "phone" | "postalCode" => 64,
            "country" => 2,
            _ => 256,
        };
        if v.chars().count() > max {
            return Err(VaultError::InvalidEntry("address text too long"));
        }
        if name != "street" && v.contains(['\n', '\r']) {
            return Err(VaultError::InvalidEntry("line break in an address field"));
        }
    }
    if !f.country.is_empty() && !(f.country.len() == 2 && f.country.bytes().all(|b| b.is_ascii_uppercase())) {
        return Err(VaultError::InvalidEntry("country code"));
    }
    Ok(())
}

/// A login. The password and the note stay sealed in memory ([`SecretString::reveal`] where
/// they are used); origin and username are readable.
#[derive(Clone)]
pub struct Entry {
    pub id: String,
    /// Exact origin (`scheme://host[:port]`) the login belongs to.
    pub origin: String,
    pub username: String,
    pub password: SecretString,
    pub note: SecretString,
    pub created: i64,
    pub updated: i64,
}

impl std::fmt::Debug for Entry {
    // Never print secrets, even in debug output.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entry")
            .field("id", &self.id)
            .field("origin", &self.origin)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// Serialized form of an entry, borrowed so no extra copy of the secret is made.
#[derive(Serialize)]
struct EntryOut<'a> {
    origin: &'a str,
    username: &'a str,
    password: &'a str,
    note: &'a str,
    created: i64,
    updated: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EntryIn {
    origin: String,
    username: String,
    password: Zeroizing<String>,
    note: Zeroizing<String>,
    created: i64,
    updated: i64,
}

/// Entry metadata for listings (no secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntrySummary {
    pub id: String,
    pub origin: String,
    pub username: String,
    pub has_note: bool,
    pub updated: i64,
}

fn random<const N: usize>() -> VResult<[u8; N]> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|_| VaultError::Random)?;
    Ok(b)
}

pub(crate) fn random_id() -> VResult<String> {
    Ok(random::<16>()?.iter().map(|b| format!("{b:02x}")).collect())
}

fn b64(data: &[u8]) -> String {
    Base64::encode_string(data)
}

fn unb64(s: &str) -> VResult<Vec<u8>> {
    Base64::decode_vec(s).map_err(|_| VaultError::Corrupt("bad base64".into()))
}

/// serde errors can quote input; keep only the class (never decrypted data).
fn json_err(e: serde_json::Error) -> VaultError {
    VaultError::Corrupt(format!("invalid data ({:?})", e.classify()))
}

/// The KEK of `password`, written into the caller's buffer (no copy of it is left behind).
fn derive_kek(password: &str, salt: &[u8], p: KdfParams, out: &mut [u8; KEY_LEN]) -> VResult<()> {
    let params = Params::new(p.m_kib, p.t, p.p, Some(KEY_LEN))
        .map_err(|_| VaultError::Corrupt("invalid KDF parameters".into()))?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, out)
        .map_err(|_| VaultError::Corrupt("key derivation failed".into()))
}

/// The key-check record and the wrapped vault key for a KEK and VK (made when the keys are new;
/// every save writes them as they are).
fn key_records(kek: &[u8; KEY_LEN], vk: &[u8; KEY_LEN], wrapper: &dyn KeyWrapper) -> VResult<(Sealed, String)> {
    let check = seal(kek, CHECK_PLAINTEXT, AAD_CHECK)?;
    let sealed_vk = seal(kek, vk, AAD_VAULT_KEY)?;
    let mut inner = Zeroizing::new(unb64(&sealed_vk.nonce)?);
    inner.extend_from_slice(&unb64(&sealed_vk.ct)?);
    let vault_key = b64(&wrapper.protect(&inner).map_err(VaultError::Wrap)?);
    Ok((check, vault_key))
}

/// Whether `password` opens the key-check record.
fn check_password(password: &str, salt: &[u8], params: KdfParams, check: &Sealed) -> bool {
    let mut kek = Zeroizing::new([0u8; KEY_LEN]);
    derive_kek(password, salt, params, &mut kek).is_ok()
        && open_sealed(&kek, check, AAD_CHECK).is_some_and(|c| c.as_slice() == CHECK_PLAINTEXT)
}

/// What changes in a login's file record (`sha256` over its fields and the sealed secrets'
/// ciphertexts): equal means the cached file ciphertext still holds the login as it is.
fn entry_fingerprint(e: &Entry) -> [u8; 32] {
    let (pn, pc) = e.password.fingerprint_bytes();
    let (nn, nc) = e.note.fingerprint_bytes();
    let created = e.created.to_le_bytes();
    let updated = e.updated.to_le_bytes();
    let lens: Vec<u8> =
        [e.origin.len(), e.username.len(), pc.len(), nc.len()].iter().flat_map(|n| (*n as u64).to_le_bytes()).collect();
    crate::sync::crypto::sha256(&[
        &lens,
        e.origin.as_bytes(),
        e.username.as_bytes(),
        &created,
        &updated,
        pn,
        pc,
        nn,
        nc,
    ])
}

fn cipher(key: &[u8; KEY_LEN]) -> XChaCha20Poly1305 {
    // Key length is fixed at 32 bytes, so this cannot fail.
    XChaCha20Poly1305::new_from_slice(key).expect("32-byte key")
}

fn seal(key: &[u8; KEY_LEN], plaintext: &[u8], aad: &[u8]) -> VResult<Sealed> {
    let nonce: [u8; NONCE_LEN] = random()?;
    let ct = cipher(key)
        .encrypt(&XNonce::from(nonce), Payload { msg: plaintext, aad })
        .map_err(|_| VaultError::Corrupt("encryption failed".into()))?;
    Ok(Sealed { nonce: b64(&nonce), ct: b64(&ct) })
}

fn open_sealed(key: &[u8; KEY_LEN], s: &Sealed, aad: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let nonce: [u8; NONCE_LEN] = unb64(&s.nonce).ok()?.try_into().ok()?;
    let ct = unb64(&s.ct).ok()?;
    cipher(key).decrypt(&XNonce::from(nonce), Payload { msg: &ct, aad }).ok().map(Zeroizing::new)
}

fn entry_aad(id: &str) -> Vec<u8> {
    [b"lb-vault:entry:".as_slice(), id.as_bytes()].concat()
}

/// Rate limiting for unlock attempts: after `n` consecutive failures the
/// next attempt must wait `min(2^(n-1), 60)` seconds. The host persists it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimiter {
    pub failures: u32,
    pub last_failure_ms: i64,
}

impl RateLimiter {
    pub const MAX_DELAY_MS: u64 = 60_000;

    pub fn delay_after(failures: u32) -> u64 {
        if failures == 0 {
            0
        } else {
            1000u64.saturating_mul(1u64 << (failures - 1).min(16)).min(Self::MAX_DELAY_MS)
        }
    }

    /// Milliseconds the caller still has to wait before trying again.
    pub fn wait_ms(&self, now_ms: i64) -> u64 {
        let delay = Self::delay_after(self.failures);
        let elapsed = u64::try_from(now_ms.saturating_sub(self.last_failure_ms)).unwrap_or(0);
        // A clock that jumped backwards counts as "no time elapsed".
        delay.saturating_sub(elapsed)
    }

    pub fn record_failure(&mut self, now_ms: i64) {
        self.failures = self.failures.saturating_add(1);
        self.last_failure_ms = now_ms;
    }

    pub fn record_success(&mut self) {
        *self = RateLimiter::default();
    }
}

/// Checks a master password against an unlocked vault (see [`Vault::verifier`]): the key the
/// password derives must open the vault's key-check record. Holds no secret.
#[derive(Clone)]
pub struct Verifier {
    salt: [u8; SALT_LEN],
    params: KdfParams,
    check: Sealed,
}

impl Verifier {
    pub fn verify(&self, password: &str) -> bool {
        check_password(password, &self.salt, self.params, &self.check)
    }
}

/// How a stored login relates to a page (Krunk 0.5.0; since 0.10.1 the same registrable
/// domain only when the page's origin has no logins, see [`Vault::matches_for`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchKind {
    /// Same scheme, host and port.
    Exact,
    /// Same registrable domain (public-suffix list), both https: `accounts.example.com`
    /// for a login saved on `example.com`. An http page only ever gets exact matches, and
    /// an https entry is never offered to an http page.
    Domain,
    /// 0.35.0: a related site's login (both https; see [`related`], e.g. a login saved on
    /// `envato.com` on `themeforest.net`). Offered only when the page's origin has no logins,
    /// as its own labelled row, and filled only when the user picks that row.
    Related,
}

/// The registrable domain of an origin or URL (`login.bank.example` → `bank.example`),
/// from the host the URL parser normalized (punycode, lower case).
pub fn registrable_domain(url: &str) -> Option<String> {
    let host = url::Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    if host.parse::<std::net::IpAddr>().is_ok() {
        return None;
    }
    psl::domain_str(&host).map(str::to_string)
}

/// How the login for `entry_origin` matches a page at `sender_url` (the origin the
/// browser reported for the frame, never one the page claims), or `None`.
pub fn match_kind(entry_origin: &str, sender_url: &str) -> Option<MatchKind> {
    let (a, b) = (origin_of(entry_origin)?, origin_of(sender_url)?);
    let web = |o: &str| o.starts_with("https://") || o.starts_with("http://");
    if !web(&a) || !web(&b) {
        return None;
    }
    if a == b {
        return Some(MatchKind::Exact);
    }
    if !a.starts_with("https://") || !b.starts_with("https://") {
        return None;
    }
    match (registrable_domain(&a), registrable_domain(&b)) {
        (Some(x), Some(y)) if x == y => Some(MatchKind::Domain),
        _ => None,
    }
}

/// Is the login for `entry_origin` a related site's for a page at `sender_url` (both https,
/// different registrable domains that share logins; see [`related`])?
pub fn is_related(entry_origin: &str, sender_url: &str) -> bool {
    let (Some(a), Some(b)) = (origin_of(entry_origin), origin_of(sender_url)) else { return false };
    if !a.starts_with("https://") || !b.starts_with("https://") {
        return false;
    }
    match (registrable_domain(&a), registrable_domain(&b)) {
        (Some(x), Some(y)) => x != y && related::related(&x, &y),
        _ => false,
    }
}

/// [`match_kind`], or [`MatchKind::Related`] for a related site's login.
pub fn offer_kind(entry_origin: &str, sender_url: &str) -> Option<MatchKind> {
    match_kind(entry_origin, sender_url).or_else(|| is_related(entry_origin, sender_url).then_some(MatchKind::Related))
}

/// May the stored login for `entry_origin` be filled into a page whose document is
/// `sender_url`? Exact origin, (https only) the same registrable domain, or (https only, 0.35.0)
/// a related site; see [`offer_kind`]. Only ever asked for an entry the user picked: a related
/// site's login is never filled on its own. Hosts are compared after IDNA normalization, so a
/// look-alike Unicode host never matches the ASCII one.
pub fn fill_allowed(entry_origin: &str, sender_url: &str) -> bool {
    offer_kind(entry_origin, sender_url).is_some()
}

/// The locked-vault index (Krunk 0.5.0): which sites have logins, without the vault's
/// key. Each entry origin and its registrable domain are stored as `HMAC-SHA256(key, ·)`
/// tags; the key is random and kept DPAPI-wrapped in the database, so the tags reveal
/// nothing offline and no more than the browsing history does on the user's own session.
#[derive(Debug, Clone)]
pub struct HintIndex {
    key: Zeroizing<[u8; 32]>,
}

impl HintIndex {
    pub fn new(key: [u8; 32]) -> HintIndex {
        HintIndex { key: Zeroizing::new(key) }
    }

    pub fn random() -> HintIndex {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).expect("system randomness");
        HintIndex::new(key)
    }

    pub fn key(&self) -> &[u8; 32] {
        &self.key
    }

    fn tag(&self, kind: &str, value: &str) -> String {
        use chacha20poly1305::aead::KeyInit;
        use hmac::{Hmac, Mac};
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&*self.key).expect("any key length");
        mac.update(kind.as_bytes());
        mac.update(b":");
        mac.update(value.as_bytes());
        mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The tags to store for a set of entry origins: one per origin, one per registrable
    /// domain of an https origin.
    pub fn tags_for<'a>(&self, origins: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        let mut out = std::collections::BTreeSet::new();
        for o in origins {
            if let Some(origin) = origin_of(o) {
                out.insert(self.tag("origin", &origin));
                if origin.starts_with("https://") {
                    if let Some(d) = registrable_domain(&origin) {
                        out.insert(self.tag("domain", &d));
                    }
                }
            }
        }
        out.into_iter().collect()
    }

    /// Does a page at `url` have logins, by the stored `tags`?
    pub fn has_logins(&self, url: &str, tags: &[String]) -> bool {
        let Some(origin) = origin_of(url) else { return false };
        if tags.contains(&self.tag("origin", &origin)) {
            return true;
        }
        origin.starts_with("https://")
            && registrable_domain(&origin).is_some_and(|d| tags.contains(&self.tag("domain", &d)))
    }

    /// 0.35.0: does a related site of the https page at `url` have logins (the registrable
    /// domains whose logins may be offered there, by their domain tags)?
    pub fn has_related_logins(&self, url: &str, tags: &[String]) -> bool {
        let Some(origin) = origin_of(url).filter(|o| o.starts_with("https://")) else { return false };
        let Some(d) = registrable_domain(&origin) else { return false };
        related::sources_for(&d).iter().any(|s| tags.contains(&self.tag("domain", s)))
    }
}

/// Is a password prompt raised for (`prompt_tab`, `prompt_origin`) still
/// valid now that the user answered? Only if that tab is still the active
/// tab and still shows the same origin.
pub fn prompt_still_valid(prompt_tab: u32, prompt_origin: &str, active_tab: Option<u32>, active_url: &str) -> bool {
    // The same site only: a related site is another site.
    active_tab == Some(prompt_tab) && match_kind(prompt_origin, active_url).is_some()
}

/// Is there a vault at `path`?
/// Does the inactivity lock apply now (0.11.0)? Not while the vault was unlocked with "Remain
/// unlocked this session": then only quitting, locking Windows, sleep and "Lock now" lock it.
pub fn autolock_due(unlocked: bool, remain_this_session: bool, idle_ms: i64, minutes: u32) -> bool {
    unlocked && !remain_this_session && idle_ms >= i64::from(minutes.max(1)) * 60_000
}

pub fn exists(path: &Path) -> bool {
    path.is_file()
}

/// When the vault's recovery phrase was made, read without opening the vault (the locked
/// passwords page offers "Forgot master password?" only with one). Krunk 0.7.0.
pub fn recovery_in_file(path: &Path) -> Option<i64> {
    #[derive(Deserialize)]
    struct Peek {
        #[serde(default)]
        recovery: Option<PeekSlot>,
    }
    #[derive(Deserialize)]
    struct PeekSlot {
        created: i64,
    }
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<Peek>(&text).ok()?.recovery.map(|r| r.created)
}

/// The vault file at `path` holds addresses (0.37.0), read without the key (the count of
/// sealed addresses is not secret: the file's format says as much).
pub fn has_addresses(path: &Path) -> bool {
    #[derive(Deserialize)]
    struct Peek {
        #[serde(default)]
        addresses: Vec<serde_json::Value>,
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Peek>(&t).ok())
        .is_some_and(|p| !p.addresses.is_empty())
}

/// An unlocked vault. Dropping it locks the vault (all key material and
/// plaintext are wiped).
pub struct Vault {
    path: PathBuf,
    params: KdfParams,
    salt: [u8; SALT_LEN],
    /// The KEK, sealed under the memory key: only [`Vault::unlock_key`] opens it.
    kek: SecretBytes,
    /// The vault key, sealed under the memory key.
    vk: SecretBytes,
    /// The file's key-check record and wrapped vault key, written as they are by every save.
    check: Sealed,
    vault_key: String,
    /// Each login's file record as last written or read, by id, with the fingerprint of the
    /// login it holds ([`entry_fingerprint`]); a save re-seals only the logins that changed.
    file_cache: std::collections::HashMap<String, ([u8; 32], SealedEntry)>,
    generation: u64,
    pub(crate) entries: Vec<Entry>,
    pub(crate) cards: Vec<Card>,
    pub(crate) addresses: Vec<Address>,
    recovery: Option<RecoveryKey>,
    sync: Option<VaultSync>,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vault").field("path", &self.path).field("entries", &self.entries.len()).finish()
    }
}

impl Vault {
    /// Creates a new, empty vault at `path` (overwrites nothing: fails if it exists).
    pub fn create(path: &Path, password: &str, params: KdfParams, wrapper: &dyn KeyWrapper) -> VResult<Vault> {
        if password.chars().count() < MIN_MASTER_LEN {
            return Err(VaultError::WeakPassword);
        }
        if path.exists() {
            return Err(VaultError::Io("vault already exists".into()));
        }
        let salt = random::<SALT_LEN>()?;
        let mut kek = Zeroizing::new([0u8; KEY_LEN]);
        derive_kek(password, &salt, params, &mut kek)?;
        let mut vk = Zeroizing::new([0u8; KEY_LEN]);
        getrandom::fill(vk.as_mut()).map_err(|_| VaultError::Random)?;
        let (check, vault_key) = key_records(&kek, &vk, wrapper)?;
        let mut vault = memseal::with_key(|mk| -> VResult<Vault> {
            Ok(Vault {
                path: path.to_path_buf(),
                params,
                salt,
                kek: mk.seal_bytes(kek.as_ref())?,
                vk: mk.seal_bytes(vk.as_ref())?,
                check,
                vault_key,
                file_cache: Default::default(),
                generation: 0,
                entries: Vec::new(),
                cards: Vec::new(),
                addresses: Vec::new(),
                recovery: None,
                sync: None,
            })
        })??;
        vault.save(wrapper)?;
        Ok(vault)
    }

    /// Unlocks the vault at `path`.
    pub fn open(path: &Path, password: &str, wrapper: &dyn KeyWrapper) -> VResult<Vault> {
        let text = Zeroizing::new(std::fs::read_to_string(path).map_err(|e| VaultError::Io(e.to_string()))?);
        Self::open_str(path, &text, password, wrapper)
    }

    /// The file, checked for what this version reads, and its KDF parameters and salt.
    fn parse_file(text: &str, wrapper: &dyn KeyWrapper) -> VResult<(VaultFile, KdfParams, [u8; SALT_LEN])> {
        let file: VaultFile = serde_json::from_str(text).map_err(json_err)?;
        if !READ_FORMATS.contains(&file.format) || file.kdf.alg != "argon2id" {
            return Err(VaultError::Corrupt("unsupported format".into()));
        }
        if file.wrap != wrapper.name() {
            return Err(VaultError::Wrap(format!("file uses '{}' key wrapping", file.wrap)));
        }
        let params = file.kdf.params;
        if !params.sane() {
            return Err(VaultError::Corrupt("unreasonable KDF parameters".into()));
        }
        let salt: [u8; SALT_LEN] =
            unb64(&file.kdf.salt)?.try_into().map_err(|_| VaultError::Corrupt("salt length".into()))?;
        Ok((file, params, salt))
    }

    fn open_str(path: &Path, text: &str, password: &str, wrapper: &dyn KeyWrapper) -> VResult<Vault> {
        let (file, params, salt) = Self::parse_file(text, wrapper)?;
        let mut kek = Zeroizing::new([0u8; KEY_LEN]);
        derive_kek(password, &salt, params, &mut kek)?;
        Self::open_parsed(path, file, params, salt, &kek, wrapper)
    }

    /// Unlocks the vault at `path` with the key [`Vault::unlock_key`] gave earlier instead of the
    /// master password (no Argon2 run). A key that is not this file's (another vault, or the
    /// password changed since) is `WrongPassword`. Krunk for Android 0.3.0, biometric unlock.
    pub fn open_with_key(path: &Path, key: &[u8; KEY_LEN], wrapper: &dyn KeyWrapper) -> VResult<Vault> {
        let text = Zeroizing::new(std::fs::read_to_string(path).map_err(|e| VaultError::Io(e.to_string()))?);
        let (file, params, salt) = Self::parse_file(&text, wrapper)?;
        Self::open_parsed(path, file, params, salt, key, wrapper)
    }

    /// A copy of the key the master password derives (the KEK), for [`Vault::open_with_key`].
    /// It opens this vault until the master password changes, so the caller must keep it as
    /// carefully as the password: Android stores it only encrypted under a key-store key that
    /// needs the user's biometric authentication for every use. Wiped on drop.
    pub fn unlock_key(&self) -> VResult<Zeroizing<[u8; KEY_LEN]>> {
        let mut out = Zeroizing::new([0u8; KEY_LEN]);
        memseal::with_key(|mk| mk.open_key(&self.kek, &mut out))??;
        Ok(out)
    }

    /// The parsed file opened with the key the password derives.
    fn open_parsed(
        path: &Path,
        file: VaultFile,
        params: KdfParams,
        salt: [u8; SALT_LEN],
        kek: &[u8; KEY_LEN],
        wrapper: &dyn KeyWrapper,
    ) -> VResult<Vault> {
        // Key check: wrong password (or tampered salt/params) fails here.
        let check = open_sealed(kek, &file.check, AAD_CHECK).ok_or(VaultError::WrongPassword)?;
        if check.as_slice() != CHECK_PLAINTEXT {
            return Err(VaultError::WrongPassword);
        }

        let wrapped = unb64(&file.vault_key)?;
        let inner = wrapper.unprotect(&wrapped).map_err(VaultError::Wrap)?;
        if inner.len() < NONCE_LEN {
            return Err(VaultError::Corrupt("vault key".into()));
        }
        let (nonce, ct) = inner.split_at(NONCE_LEN);
        let sealed_vk = Sealed { nonce: b64(nonce), ct: b64(ct) };
        let vk_bytes = open_sealed(kek, &sealed_vk, AAD_VAULT_KEY)
            .ok_or_else(|| VaultError::Corrupt("vault key failed authentication".into()))?;
        let mut vk = Zeroizing::new([0u8; KEY_LEN]);
        if vk_bytes.len() != KEY_LEN {
            return Err(VaultError::Corrupt("vault key length".into()));
        }
        vk.copy_from_slice(&vk_bytes);
        drop(vk_bytes);
        memseal::with_key(|mk| Self::with_keys(mk, path, file, params, salt, kek, &vk))?
    }

    /// The vault from its file once the keys are known: every entry and card authenticated, the
    /// secrets sealed under the memory key `mk` as they come out of the file.
    fn with_keys(
        mk: &MemKey,
        path: &Path,
        file: VaultFile,
        params: KdfParams,
        salt: [u8; SALT_LEN],
        kek: &[u8; KEY_LEN],
        vk: &[u8; KEY_LEN],
    ) -> VResult<Vault> {
        let manifest_bytes = open_sealed(vk, &file.manifest, AAD_MANIFEST)
            .ok_or_else(|| VaultError::Corrupt("manifest failed authentication".into()))?;
        let manifest: Manifest = serde_json::from_slice(&manifest_bytes).map_err(json_err)?;
        let ids: Vec<&str> = file.entries.iter().map(|e| e.id.as_str()).collect();
        if manifest.ids.iter().map(String::as_str).ne(ids.iter().copied()) {
            return Err(VaultError::Corrupt("entries were added, removed or reordered".into()));
        }
        let card_ids: Vec<&str> = file.cards.iter().map(|c| c.id.as_str()).collect();
        if manifest.card_ids.iter().map(String::as_str).ne(card_ids.iter().copied()) {
            return Err(VaultError::Corrupt("cards were added, removed or reordered".into()));
        }
        let mut cards = Vec::with_capacity(file.cards.len());
        for sc in &file.cards {
            let pt = open_sealed(vk, &Sealed { nonce: sc.nonce.clone(), ct: sc.ct.clone() }, &card_aad(&sc.id))
                .ok_or_else(|| VaultError::Corrupt("card failed authentication".into()))?;
            let c: CardIn = serde_json::from_slice(&pt).map_err(json_err)?;
            cards.push(Card {
                id: sc.id.clone(),
                number: mk.seal_str(&c.number)?,
                exp_month: c.exp_month,
                exp_year: c.exp_year,
                name: c.name,
                nickname: c.nickname,
                address: mk.seal_str(&c.address)?,
                created: c.created,
                updated: c.updated,
            });
        }
        let address_ids: Vec<&str> = file.addresses.iter().map(|a| a.id.as_str()).collect();
        if manifest.address_ids.iter().map(String::as_str).ne(address_ids.iter().copied()) {
            return Err(VaultError::Corrupt("addresses were added, removed or reordered".into()));
        }
        let mut addresses = Vec::with_capacity(file.addresses.len());
        for sa in &file.addresses {
            let pt = open_sealed(vk, &Sealed { nonce: sa.nonce.clone(), ct: sa.ct.clone() }, &address_aad(&sa.id))
                .ok_or_else(|| VaultError::Corrupt("address failed authentication".into()))?;
            let a: AddressIn = serde_json::from_slice(&pt).map_err(json_err)?;
            addresses.push(Address { id: sa.id.clone(), fields: a.fields, created: a.created, updated: a.updated });
        }

        let mut entries = Vec::with_capacity(file.entries.len());
        let mut file_cache = std::collections::HashMap::with_capacity(file.entries.len());
        for se in file.entries {
            let pt = open_sealed(vk, &Sealed { nonce: se.nonce.clone(), ct: se.ct.clone() }, &entry_aad(&se.id))
                .ok_or_else(|| VaultError::Corrupt("entry failed authentication".into()))?;
            let e: EntryIn = serde_json::from_slice(&pt).map_err(json_err)?;
            let entry = Entry {
                id: se.id.clone(),
                origin: e.origin,
                username: e.username,
                password: mk.seal_str(&e.password)?,
                note: mk.seal_str(&e.note)?,
                created: e.created,
                updated: e.updated,
            };
            file_cache.insert(se.id.clone(), (entry_fingerprint(&entry), se));
            entries.push(entry);
        }
        let recovery = match &file.recovery {
            Some(r) => Some(Self::recovery_key(r)?),
            None => None,
        };
        let sync = match (&file.sync, &manifest.sync) {
            (None, None) => None,
            (Some(sealed), Some(hash)) if sync_hash(sealed) == *hash => {
                let pt = open_sealed(vk, sealed, AAD_SYNC)
                    .ok_or_else(|| VaultError::Corrupt("sync part failed authentication".into()))?;
                let part: VaultSyncIn = serde_json::from_slice(&pt).map_err(json_err)?;
                Some(VaultSync { state: mk.seal_bytes(&part.state)?, dirty: part.dirty })
            }
            _ => return Err(VaultError::Corrupt("the sync part doesn't match the manifest".into())),
        };
        Ok(Vault {
            path: path.to_path_buf(),
            params,
            salt,
            kek: mk.seal_bytes(kek)?,
            vk: mk.seal_bytes(vk)?,
            check: file.check,
            vault_key: file.vault_key,
            file_cache,
            generation: manifest.generation,
            entries,
            cards,
            addresses,
            recovery,
            sync,
        })
    }

    /// New keys (a recovered or changed master password): the key check and the wrapped vault
    /// key are made for them, and the cached file records (sealed under the old vault key) go.
    fn set_keys(
        &mut self,
        mk: &MemKey,
        kek: &[u8; KEY_LEN],
        vk: &[u8; KEY_LEN],
        wrapper: &dyn KeyWrapper,
    ) -> VResult<()> {
        let (check, vault_key) = key_records(kek, vk, wrapper)?;
        self.kek = mk.seal_bytes(kek)?;
        self.vk = mk.seal_bytes(vk)?;
        self.check = check;
        self.vault_key = vault_key;
        self.file_cache.clear();
        Ok(())
    }

    fn recovery_key(r: &RecoverySlot) -> VResult<RecoveryKey> {
        if r.kdf.alg != "argon2id" || !r.kdf.params.sane() {
            return Err(VaultError::Corrupt("recovery parameters".into()));
        }
        let salt: [u8; SALT_LEN] =
            unb64(&r.kdf.salt)?.try_into().map_err(|_| VaultError::Corrupt("recovery salt".into()))?;
        let public: [u8; 32] = unb64(&r.public)?.try_into().map_err(|_| VaultError::Corrupt("recovery key".into()))?;
        Ok(RecoveryKey { params: r.kdf.params, salt, public, created: r.created })
    }

    /// Opens the vault at `path` with its recovery phrase and gives it the new master password
    /// `new` (new salt, new vault key; the phrase stays valid). For a forgotten master password.
    pub fn recover(
        path: &Path,
        phrase: &crate::recovery::Phrase,
        new: &str,
        wrapper: &dyn KeyWrapper,
    ) -> VResult<Vault> {
        if new.chars().count() < MIN_MASTER_LEN {
            return Err(VaultError::WeakPassword);
        }
        let text = Zeroizing::new(std::fs::read_to_string(path).map_err(|e| VaultError::Io(e.to_string()))?);
        let (file, params, salt) = Self::parse_file(&text, wrapper)?;
        let slot = file.recovery.clone().ok_or(VaultError::NoRecovery)?;
        let key = Self::recovery_key(&slot)?;
        let (sk, pk) = recovery_keypair(phrase, &key.salt, key.params)?;
        if pk != key.public {
            return Err(VaultError::WrongPhrase);
        }
        let inner = wrapper.unprotect(&unb64(&slot.sealed)?).map_err(VaultError::Wrap)?;
        if inner.len() <= 32 {
            return Err(VaultError::Corrupt("recovery seal".into()));
        }
        let (enc, ct) = inner.split_at(32);
        let sealed = crate::sync::crypto::Sealed {
            enc: enc.try_into().map_err(|_| VaultError::Corrupt("recovery seal".into()))?,
            ct: ct.to_vec(),
        };
        let vk = crate::sync::crypto::open_key(&sk, RECOVERY_INFO, &sealed)
            .map_err(|_| VaultError::Corrupt("recovery seal failed authentication".into()))?;
        let new_salt = random::<SALT_LEN>()?;
        let mut new_kek = Zeroizing::new([0u8; KEY_LEN]);
        derive_kek(new, &new_salt, params, &mut new_kek)?;
        let mut new_vk = Zeroizing::new([0u8; KEY_LEN]);
        getrandom::fill(new_vk.as_mut()).map_err(|_| VaultError::Random)?;
        let mut vault = memseal::with_key(|mk| -> VResult<Vault> {
            // The old KEK is not known: a placeholder until the new keys are put in.
            let mut vault = Self::with_keys(mk, path, file, params, salt, &[0u8; KEY_LEN], &vk)?;
            vault.salt = new_salt;
            vault.set_keys(mk, &new_kek, &new_vk, wrapper)?;
            Ok(vault)
        })??;
        vault.save(wrapper)?;
        Ok(vault)
    }

    /// Makes `phrase` the vault's recovery phrase (a new key pair: an older phrase stops
    /// working). `now` is unix ms.
    pub fn set_recovery(
        &mut self,
        phrase: &crate::recovery::Phrase,
        now: i64,
        wrapper: &dyn KeyWrapper,
    ) -> VResult<()> {
        let params = recovery_params(self.params);
        let salt = random::<SALT_LEN>()?;
        let (_, public) = recovery_keypair(phrase, &salt, params)?;
        let before = self.recovery.replace(RecoveryKey { params, salt, public, created: now });
        if let Err(e) = self.save(wrapper) {
            self.recovery = before;
            return Err(e);
        }
        Ok(())
    }

    /// Removes the recovery phrase (the file goes back to format 1 or 2).
    pub fn remove_recovery(&mut self, wrapper: &dyn KeyWrapper) -> VResult<()> {
        let before = self.recovery.take();
        if let Err(e) = self.save(wrapper) {
            self.recovery = before;
            return Err(e);
        }
        Ok(())
    }

    /// When the recovery phrase was made, if there is one.
    pub fn recovery_created(&self) -> Option<i64> {
        self.recovery.map(|r| r.created)
    }

    /// Re-checks the master password (for revealing a password).
    pub fn verify_password(&self, password: &str) -> bool {
        check_password(password, &self.salt, self.params, &self.check)
    }

    /// A `Send` copy of what is needed to check the master password (no secret in it), so the
    /// slow Argon2 run can happen off the UI thread.
    pub fn verifier(&self) -> Verifier {
        Verifier { salt: self.salt, params: self.params, check: self.check.clone() }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Goes up with every write of the vault file (sync compares it, 0.38.0).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn summaries(&self) -> Vec<EntrySummary> {
        let mut v: Vec<EntrySummary> = self
            .entries
            .iter()
            .map(|e| EntrySummary {
                id: e.id.clone(),
                origin: e.origin.clone(),
                username: e.username.clone(),
                has_note: !e.note.is_empty(),
                updated: e.updated,
            })
            .collect();
        v.sort_by(|a, b| a.origin.cmp(&b.origin).then_with(|| a.username.cmp(&b.username)));
        v
    }

    /// Logins for a page, matched on the exact origin of `url`.
    pub fn for_origin(&self, url: &str) -> Vec<&Entry> {
        match origin_of(url) {
            Some(o) => self.entries.iter().filter(|e| e.origin == o).collect(),
            None => Vec::new(),
        }
    }

    /// Logins for a page: the page's own origin's, or (only when it has none) the same
    /// registrable domain's (https only) and, after them, related sites' (0.35.0, https only,
    /// marked [`MatchKind::Related`]). Sorted by kind, then username. A vault with logins for
    /// many subdomains of one domain must not offer all of them on each of those sites
    /// (0.10.1). Both sister-subdomain and related-site logins are shown when there is no
    /// exact one: each row names its site, and the user picks.
    pub fn matches_for(&self, url: &str) -> Vec<(&Entry, MatchKind)> {
        let mut v: Vec<(&Entry, MatchKind)> =
            self.entries.iter().filter_map(|e| offer_kind(&e.origin, url).map(|k| (e, k))).collect();
        if v.iter().any(|(_, k)| *k == MatchKind::Exact) {
            v.retain(|(_, k)| *k == MatchKind::Exact);
        }
        v.sort_by(|a, b| {
            a.1.cmp(&b.1).then_with(|| a.0.username.cmp(&b.0.username)).then_with(|| a.0.origin.cmp(&b.0.origin))
        });
        v
    }

    /// Adds a login, or updates the password of an existing one with the
    /// same origin and username. Returns the entry id.
    pub fn save_login(
        &mut self,
        url: &str,
        username: &str,
        password: Zeroizing<String>,
        now: i64,
        wrapper: &dyn KeyWrapper,
    ) -> VResult<String> {
        let origin = origin_of(url).ok_or(VaultError::InvalidEntry("origin"))?;
        validate(username, Some(&password), "")?;
        let password = SecretString::take(password)?;
        let existing = self.entries.iter().position(|e| e.origin == origin && e.username == username);
        let id = match existing {
            Some(i) => {
                self.entries[i].password = password;
                self.entries[i].updated = now;
                self.entries[i].id.clone()
            }
            None => {
                let id = random_id()?;
                self.entries.push(Entry {
                    id: id.clone(),
                    origin,
                    username: username.to_string(),
                    password,
                    note: SecretString::default(),
                    created: now,
                    updated: now,
                });
                id
            }
        };
        self.touched(&id);
        self.save(wrapper)?;
        Ok(id)
    }

    /// Creates (`id == None`) or edits an entry from the passwords page.
    /// `password == None` keeps the stored password.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert(
        &mut self,
        id: Option<&str>,
        url: &str,
        username: &str,
        password: Option<Zeroizing<String>>,
        note: Option<Zeroizing<String>>,
        now: i64,
        wrapper: &dyn KeyWrapper,
    ) -> VResult<String> {
        let origin = origin_of(url).ok_or(VaultError::InvalidEntry("origin"))?;
        validate(username, password.as_deref().map(String::as_str), note.as_deref().map_or("", String::as_str))?;
        let password = password.map(SecretString::take).transpose()?;
        let note = note.map(SecretString::take).transpose()?;
        let id = match id {
            Some(id) => {
                let e = self.entries.iter_mut().find(|e| e.id == id).ok_or(VaultError::NotFound)?;
                e.origin = origin;
                e.username = username.to_string();
                if let Some(p) = password {
                    e.password = p;
                }
                if let Some(n) = note {
                    e.note = n;
                }
                e.updated = now;
                id.to_string()
            }
            None => {
                let password = password.ok_or(VaultError::InvalidEntry("password"))?;
                let id = random_id()?;
                self.entries.push(Entry {
                    id: id.clone(),
                    origin,
                    username: username.to_string(),
                    password,
                    note: note.unwrap_or_default(),
                    created: now,
                    updated: now,
                });
                id
            }
        };
        self.touched(&id);
        self.save(wrapper)?;
        Ok(id)
    }

    // ------------------------------------------------------------ cards (0.6.0)

    pub fn cards(&self) -> &[Card] {
        &self.cards
    }

    pub fn card(&self, id: &str) -> Option<&Card> {
        self.cards.iter().find(|c| c.id == id)
    }

    /// The cards as listed (each number opened for its brand and last four digits).
    pub fn card_summaries(&self) -> VResult<Vec<CardSummary>> {
        if self.cards.is_empty() {
            return Ok(Vec::new());
        }
        memseal::with_key(|mk| {
            self.cards
                .iter()
                .map(|c| {
                    let number = mk.open_str(&c.number)?;
                    Ok(CardSummary {
                        id: c.id.clone(),
                        nickname: c.nickname.clone(),
                        brand: card_brand(&number).to_string(),
                        last4: number.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect(),
                        exp_month: c.exp_month,
                        exp_year: c.exp_year,
                        name: c.name.clone(),
                        has_address: !c.address.is_empty(),
                    })
                })
                .collect()
        })?
    }

    /// A card with this number is already stored.
    pub fn has_card_number(&self, number: &str) -> VResult<bool> {
        if self.cards.is_empty() {
            return Ok(false);
        }
        memseal::with_key(|mk| -> VResult<bool> {
            for c in &self.cards {
                if c.number.len() == number.len() && *mk.open_str(&c.number)? == *number {
                    return Ok(true);
                }
            }
            Ok(false)
        })?
    }

    /// Adds (`id` = `None`) or edits a card; `number`/`address` = `None` keep the stored ones.
    #[allow(clippy::too_many_arguments)]
    pub fn save_card(
        &mut self,
        id: Option<&str>,
        number: Option<Zeroizing<String>>,
        exp_month: u8,
        exp_year: u16,
        name: &str,
        nickname: &str,
        address: Option<Zeroizing<String>>,
        now: i64,
        wrapper: &dyn KeyWrapper,
    ) -> VResult<String> {
        let number = number.map(|n| Zeroizing::new(n.chars().filter(|c| c.is_ascii_digit()).collect::<String>()));
        let id = match id {
            Some(id) => {
                let c = self.cards.iter_mut().find(|c| c.id == id).ok_or(VaultError::NotFound)?;
                let stored_number;
                let number_ref = match &number {
                    Some(n) => n,
                    None => {
                        stored_number = c.number.reveal()?;
                        &stored_number
                    }
                };
                let stored_address;
                let address_ref = match &address {
                    Some(a) => a,
                    None => {
                        stored_address = c.address.reveal()?;
                        &stored_address
                    }
                };
                validate_card(number_ref, exp_month, exp_year, name, nickname, address_ref)?;
                if let Some(n) = number {
                    c.number = SecretString::take(n)?;
                }
                if let Some(a) = address {
                    c.address = SecretString::take(a)?;
                }
                c.exp_month = exp_month;
                c.exp_year = exp_year;
                c.name = name.to_string();
                c.nickname = nickname.to_string();
                c.updated = now;
                c.id.clone()
            }
            None => {
                let number = number.ok_or(VaultError::InvalidEntry("card number"))?;
                let address = address.unwrap_or_default();
                validate_card(&number, exp_month, exp_year, name, nickname, &address)?;
                let id = random_id()?;
                self.cards.push(Card {
                    id: id.clone(),
                    number: SecretString::take(number)?,
                    exp_month,
                    exp_year,
                    name: name.to_string(),
                    nickname: nickname.to_string(),
                    address: SecretString::take(address)?,
                    created: now,
                    updated: now,
                });
                id
            }
        };
        self.save(wrapper)?;
        Ok(id)
    }

    pub fn delete_card(&mut self, id: &str, wrapper: &dyn KeyWrapper) -> VResult<()> {
        let i = self.cards.iter().position(|c| c.id == id).ok_or(VaultError::NotFound)?;
        self.cards.remove(i);
        self.save(wrapper)
    }

    // ------------------------------------------------------------ addresses (0.37.0)

    pub fn addresses(&self) -> &[Address] {
        &self.addresses
    }

    pub fn address(&self, id: &str) -> Option<&Address> {
        self.addresses.iter().find(|a| a.id == id)
    }

    pub fn address_summaries(&self) -> Vec<AddressSummary> {
        self.addresses
            .iter()
            .map(|a| AddressSummary {
                id: a.id.clone(),
                nickname: a.fields.nickname.to_string(),
                name: {
                    let n = a.fields.full_name();
                    if n.is_empty() {
                        a.fields.organization.to_string()
                    } else {
                        n
                    }
                },
                city: a.fields.city.to_string(),
                country: a.fields.country.to_string(),
            })
            .collect()
    }

    /// How `f` (a submitted form) relates to the stored addresses: already there, close to one
    /// (the same name with the same postal code, street, phone or e-mail) or new.
    pub fn address_match(&self, f: &AddressFields) -> AddressMatch {
        let given = f.named();
        for a in &self.addresses {
            let stored = a.fields.named();
            let same = given
                .iter()
                .zip(stored.iter())
                .all(|((n, g), (_, s))| *n == "nickname" || g.trim().is_empty() || address_field_same(n, g, s));
            if same {
                return AddressMatch::Same(a.id.clone());
            }
        }
        let name = loose(&f.full_name());
        for a in &self.addresses {
            if name.is_empty() || loose(&a.fields.full_name()) != name {
                continue;
            }
            let key = |n: &str, g: &str, s: &str| !g.trim().is_empty() && address_field_same(n, g, s);
            let first_line = |t: &str| t.lines().next().unwrap_or_default().to_string();
            if key("postalCode", &f.postal_code, &a.fields.postal_code)
                || key("street", &first_line(&f.street), &first_line(&a.fields.street))
                || key("phone", &f.phone, &a.fields.phone)
                || key("email", &f.email, &a.fields.email)
            {
                return AddressMatch::Similar(a.id.clone());
            }
        }
        AddressMatch::New
    }

    /// Adds (`id` = `None`) or replaces an address; returns its id.
    pub fn save_address(
        &mut self,
        id: Option<&str>,
        mut fields: AddressFields,
        now: i64,
        wrapper: &dyn KeyWrapper,
    ) -> VResult<String> {
        fields.tidy();
        validate_address(&fields)?;
        let id = match id {
            Some(id) => {
                let a = self.addresses.iter_mut().find(|a| a.id == id).ok_or(VaultError::NotFound)?;
                a.fields = fields;
                a.updated = now.max(a.updated + 1);
                a.id.clone()
            }
            None => {
                let id = random_id()?;
                self.addresses.push(Address { id: id.clone(), fields, created: now, updated: now });
                id
            }
        };
        self.touched(&id);
        self.save(wrapper)?;
        Ok(id)
    }

    pub fn delete_address(&mut self, id: &str, wrapper: &dyn KeyWrapper) -> VResult<()> {
        let i = self.addresses.iter().position(|a| a.id == id).ok_or(VaultError::NotFound)?;
        self.addresses.remove(i);
        self.touched(id);
        self.save(wrapper)
    }

    pub fn delete(&mut self, id: &str, wrapper: &dyn KeyWrapper) -> VResult<()> {
        let i = self.entries.iter().position(|e| e.id == id).ok_or(VaultError::NotFound)?;
        self.entries.remove(i);
        self.touched(id);
        self.save(wrapper)
    }

    // ---- Sync (0.9.0) ----------------------------------------------------------------------

    /// While sync keeps state here, an entry change is remembered for the next push.
    fn touched(&mut self, id: &str) {
        if let Some(s) = self.sync.as_mut() {
            if !s.dirty.iter().any(|d| d == id) {
                s.dirty.push(id.to_string());
            }
        }
    }

    /// Sync (0.9.0): what other devices changed, in one write: entries put by id (created or
    /// replaced, keeping their own times), entries removed, and sync's new part. These changes
    /// are not remembered for a push. An entry that fails the usual checks is skipped; the ids
    /// of the skipped ones are returned.
    ///
    /// 0.37.0: addresses the same way (`address_puts` already checked by sync).
    pub fn sync_apply(
        &mut self,
        puts: Vec<Entry>,
        removes: &[String],
        address_puts: Vec<Address>,
        address_removes: &[String],
        part: VaultSync,
        wrapper: &dyn KeyWrapper,
    ) -> VResult<Vec<String>> {
        let entries_before = self.entries.clone();
        let addresses_before = self.addresses.clone();
        let sync_before = self.sync.clone();
        // Indexed (0.38.0): a full re-pull puts thousands of logins at once.
        let mut at: std::collections::HashMap<String, usize> =
            self.addresses.iter().enumerate().map(|(i, x)| (x.id.clone(), i)).collect();
        for a in address_puts {
            match at.get(&a.id) {
                Some(&i) => self.addresses[i] = a,
                None => {
                    at.insert(a.id.clone(), self.addresses.len());
                    self.addresses.push(a);
                }
            }
        }
        let gone: std::collections::HashSet<&str> = address_removes.iter().map(String::as_str).collect();
        self.addresses.retain(|x| !gone.contains(x.id.as_str()));
        let mut at: std::collections::HashMap<String, usize> =
            self.entries.iter().enumerate().map(|(i, x)| (x.id.clone(), i)).collect();
        let mut skipped = Vec::new();
        // The checks need the secrets' lengths in characters: one memory-key use for the batch.
        let valid: Vec<bool> = memseal::with_key(|mk| -> VResult<Vec<bool>> {
            puts.iter()
                .map(|e| Ok(validate(&e.username, Some(&mk.open_str(&e.password)?), &mk.open_str(&e.note)?).is_ok()))
                .collect()
        })??;
        for (e, valid) in puts.into_iter().zip(valid) {
            let id_ok = e.id.len() == 32 && e.id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
            let ok = id_ok && origin_of(&e.origin).as_deref() == Some(e.origin.as_str()) && valid;
            if !ok {
                skipped.push(e.id.clone());
                continue;
            }
            match at.get(&e.id) {
                Some(&i) => self.entries[i] = e,
                None => {
                    at.insert(e.id.clone(), self.entries.len());
                    self.entries.push(e);
                }
            }
        }
        let gone: std::collections::HashSet<&str> = removes.iter().map(String::as_str).collect();
        self.entries.retain(|x| !gone.contains(x.id.as_str()));
        self.sync = Some(part);
        if let Err(err) = self.save(wrapper) {
            self.entries = entries_before;
            self.addresses = addresses_before;
            self.sync = sync_before;
            return Err(err);
        }
        Ok(skipped)
    }

    /// Sync's part of the vault, if sync keeps state here.
    pub fn sync_part(&self) -> Option<&VaultSync> {
        self.sync.as_ref()
    }

    /// Replaces sync's part (or removes it with `None`: the file goes back to format 1–3) and
    /// writes the vault.
    pub fn set_sync_part(&mut self, part: Option<VaultSync>, wrapper: &dyn KeyWrapper) -> VResult<()> {
        let before = std::mem::replace(&mut self.sync, part);
        if let Err(e) = self.save(wrapper) {
            self.sync = before;
            return Err(e);
        }
        Ok(())
    }

    /// Changes the master password: new salt, new KEK *and* a new vault key,
    /// with every entry re-encrypted, written atomically.
    pub fn change_password(&mut self, old: &str, new: &str, wrapper: &dyn KeyWrapper) -> VResult<()> {
        if !self.verify_password(old) {
            return Err(VaultError::WrongPassword);
        }
        if new.chars().count() < MIN_MASTER_LEN {
            return Err(VaultError::WeakPassword);
        }
        let salt = random::<SALT_LEN>()?;
        let mut kek = Zeroizing::new([0u8; KEY_LEN]);
        derive_kek(new, &salt, self.params, &mut kek)?;
        let mut vk = Zeroizing::new([0u8; KEY_LEN]);
        getrandom::fill(vk.as_mut()).map_err(|_| VaultError::Random)?;
        let old_state = (
            self.salt,
            self.kek.clone(),
            self.vk.clone(),
            self.check.clone(),
            self.vault_key.clone(),
            self.file_cache.clone(),
        );
        let r = memseal::with_key(|mk| -> VResult<()> {
            self.set_keys(mk, &kek, &vk, wrapper)?;
            self.salt = salt;
            self.save_with(mk, wrapper)
        })
        .map_err(VaultError::from)
        .and_then(|r| r);
        if let Err(e) = r {
            // Keep the in-memory state consistent with the file on disk.
            (self.salt, self.kek, self.vk, self.check, self.vault_key, self.file_cache) = old_state;
            return Err(e);
        }
        Ok(())
    }

    /// Writes the file atomically: changed logins, the cards, addresses and sync's part sealed
    /// afresh, unchanged logins as cached.
    pub(crate) fn save(&mut self, wrapper: &dyn KeyWrapper) -> VResult<()> {
        memseal::with_key(|mk| self.save_with(mk, wrapper))?
    }

    fn save_with(&mut self, mk: &MemKey, wrapper: &dyn KeyWrapper) -> VResult<()> {
        let generation = self.generation + 1;
        let mut vk = Zeroizing::new([0u8; KEY_LEN]);
        mk.open_key(&self.vk, &mut vk)?;
        let vk: &[u8; KEY_LEN] = &vk;

        let mut cache = std::collections::HashMap::with_capacity(self.entries.len());
        let mut entries = Vec::with_capacity(self.entries.len());
        for e in &self.entries {
            let fp = entry_fingerprint(e);
            let sealed = match self.file_cache.get(&e.id) {
                Some((cached, se)) if *cached == fp && se.id == e.id => se.clone(),
                _ => {
                    let password = mk.open_str(&e.password)?;
                    let note = mk.open_str(&e.note)?;
                    let pt = json_buffer(
                        &EntryOut {
                            origin: &e.origin,
                            username: &e.username,
                            password: &password,
                            note: &note,
                            created: e.created,
                            updated: e.updated,
                        },
                        e.origin.len() + e.username.len() + password.len() + note.len(),
                    )?;
                    let s = seal(vk, &pt, &entry_aad(&e.id))?;
                    SealedEntry { id: e.id.clone(), nonce: s.nonce, ct: s.ct }
                }
            };
            cache.insert(e.id.clone(), (fp, sealed.clone()));
            entries.push(sealed);
        }
        let mut cards = Vec::with_capacity(self.cards.len());
        for c in &self.cards {
            let number = mk.open_str(&c.number)?;
            let address = mk.open_str(&c.address)?;
            let pt = json_buffer(
                &CardOut {
                    number: &number,
                    exp_month: c.exp_month,
                    exp_year: c.exp_year,
                    name: &c.name,
                    nickname: &c.nickname,
                    address: &address,
                    created: c.created,
                    updated: c.updated,
                },
                number.len() + address.len() + c.name.len() + c.nickname.len(),
            )?;
            let s = seal(vk, &pt, &card_aad(&c.id))?;
            cards.push(SealedEntry { id: c.id.clone(), nonce: s.nonce, ct: s.ct });
        }
        let mut addresses = Vec::with_capacity(self.addresses.len());
        for a in &self.addresses {
            let mut pt = Zeroizing::new(Vec::new());
            serde_json::to_writer(&mut *pt, &AddressOut { fields: &a.fields, created: a.created, updated: a.updated })
                .map_err(|_| VaultError::Corrupt("encoding failed".into()))?;
            let s = seal(vk, &pt, &address_aad(&a.id))?;
            addresses.push(SealedEntry { id: a.id.clone(), nonce: s.nonce, ct: s.ct });
        }
        let sync = match &self.sync {
            Some(v) => {
                let state = mk.open_bytes(&v.state)?;
                let text = Zeroizing::new(Base64::encode_string(&state));
                drop(state);
                let pt = json_buffer(&VaultSyncOut { state: &text, dirty: &v.dirty }, text.len() + 64 * v.dirty.len())?;
                Some(seal(vk, &pt, AAD_SYNC)?)
            }
            None => None,
        };
        let manifest = Manifest {
            generation,
            ids: self.entries.iter().map(|e| e.id.clone()).collect(),
            card_ids: self.cards.iter().map(|c| c.id.clone()).collect(),
            sync: sync.as_ref().map(sync_hash),
            address_ids: self.addresses.iter().map(|a| a.id.clone()).collect(),
        };
        let manifest = seal(
            vk,
            &serde_json::to_vec(&manifest).map_err(|_| VaultError::Corrupt("encoding failed".into()))?,
            AAD_MANIFEST,
        )?;
        let recovery = match &self.recovery {
            Some(r) => {
                let sealed = crate::sync::crypto::seal(&r.public, RECOVERY_INFO, vk)
                    .map_err(|_| VaultError::Corrupt("recovery key".into()))?;
                let mut inner = Zeroizing::new(sealed.enc.to_vec());
                inner.extend_from_slice(&sealed.ct);
                Some(RecoverySlot {
                    kdf: KdfRecord { alg: "argon2id".into(), params: r.params, salt: b64(&r.salt) },
                    public: b64(&r.public),
                    sealed: b64(&wrapper.protect(&inner).map_err(VaultError::Wrap)?),
                    created: r.created,
                })
            }
            None => None,
        };
        let file = VaultFile {
            format: if !addresses.is_empty() {
                FORMAT_ADDRESSES
            } else if sync.is_some() {
                FORMAT_SYNC
            } else if recovery.is_some() {
                FORMAT_RECOVERY
            } else if cards.is_empty() {
                FORMAT
            } else {
                FORMAT_CARDS
            },
            kdf: KdfRecord { alg: "argon2id".into(), params: self.params, salt: b64(&self.salt) },
            wrap: wrapper.name().into(),
            check: self.check.clone(),
            vault_key: self.vault_key.clone(),
            manifest,
            entries,
            cards,
            recovery,
            sync,
            addresses,
        };
        let json = serde_json::to_vec_pretty(&file).map_err(|_| VaultError::Corrupt("encoding failed".into()))?;
        write_atomic(&self.path, &json).map_err(|e| VaultError::Io(e.to_string()))?;
        self.generation = generation;
        self.file_cache = cache;
        Ok(())
    }
}

/// `value` as JSON in a wiped buffer big enough for any escaping of `text_len` bytes of strings
/// (`\uXXXX` is six bytes per byte), so it never grows and leaves a copy in freed memory.
fn json_buffer<T: Serialize>(value: &T, text_len: usize) -> VResult<Zeroizing<Vec<u8>>> {
    let mut pt = Zeroizing::new(Vec::with_capacity(text_len * 6 + 256));
    serde_json::to_writer(&mut *pt, value).map_err(|_| VaultError::Corrupt("encoding failed".into()))?;
    Ok(pt)
}

impl Drop for Vault {
    fn drop(&mut self) {
        // Entries' secret fields are Zeroizing; also wipe the usernames.
        for e in &mut self.entries {
            e.username.zeroize();
            e.origin.zeroize();
        }
    }
}

fn validate(username: &str, password: Option<&str>, note: &str) -> VResult<()> {
    if username.chars().count() > crate::protocol::MAX_USERNAME_CHARS {
        return Err(VaultError::InvalidEntry("username too long"));
    }
    if let Some(p) = password {
        if p.is_empty() || p.chars().count() > crate::protocol::MAX_PASSWORD_CHARS {
            return Err(VaultError::InvalidEntry("password length"));
        }
    }
    if note.len() > 16 * 1024 {
        return Err(VaultError::InvalidEntry("note too long"));
    }
    Ok(())
}

/// Writes `data` to `path` via a synced temp file and a rename.
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remain_unlocked_this_session_skips_the_inactivity_lock() {
        let min = 60_000;
        // Unchecked: today's auto-lock after the set minutes.
        assert!(!autolock_due(true, false, 14 * min, 15));
        assert!(autolock_due(true, false, 15 * min, 15));
        // Checked: never by inactivity, however long.
        assert!(!autolock_due(true, true, 24 * 60 * min, 15));
        // Locked already: nothing to do; a zero setting counts as one minute.
        assert!(!autolock_due(false, false, 99 * min, 15));
        assert!(autolock_due(true, false, min, 0));
    }

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(name: &str) -> TestDir {
            let p = std::env::temp_dir().join(format!("lb-vault-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            TestDir(p)
        }
        fn file(&self) -> PathBuf {
            self.0.join("vault.json")
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const PW: &str = "correct horse battery";
    const SECRET: &str = "hunter2-SuperSecret!";

    fn z(s: &str) -> Zeroizing<String> {
        Zeroizing::new(s.to_string())
    }

    fn fast_vault(dir: &TestDir) -> Vault {
        let mut v = Vault::create(&dir.file(), PW, KdfParams::insecure_for_tests(), &NoWrap).unwrap();
        v.save_login("https://bank.example/login", "alice", z(SECRET), 1, &NoWrap).unwrap();
        v.save_login("https://mail.example:8443/", "bob", z("p2"), 2, &NoWrap).unwrap();
        v
    }

    // ------------------------------------------------------------ addresses (0.37.0)

    fn ann() -> AddressFields {
        AddressFields {
            given_name: z(" Ann "),
            family_name: z("Smith"),
            organization: z("ACME"),
            street: z("1 Main St\r\n\r\nFlat 2 "),
            city: z("Springfield"),
            region: z("IL"),
            postal_code: z("62701"),
            country: z("us"),
            country_name: z("United States"),
            phone: z("+1 (555) 010-0100"),
            email: z("Ann@Example.com"),
            nickname: z("Home"),
            ..Default::default()
        }
    }

    #[test]
    fn addresses_round_trip_and_the_format_moves_only_with_them() {
        let dir = TestDir::new("addresses");
        let mut v = fast_vault(&dir);
        // Format 4 (a sync part) without addresses: no address key in the file.
        v.set_sync_part(
            Some(VaultSync { state: SecretBytes::new(z("state").as_bytes()).unwrap(), dirty: vec![] }),
            &NoWrap,
        )
        .unwrap();
        let before = std::fs::read_to_string(dir.file()).unwrap();
        assert!(before.contains("\"format\": 4") && !before.contains("addresses") && !before.contains("addressIds"));
        let id = v.save_address(None, ann(), 10, &NoWrap).unwrap();
        let text = std::fs::read_to_string(dir.file()).unwrap();
        assert!(text.contains("\"format\": 5") && text.contains("\"addresses\""), "format 5 once an address exists");
        assert!(!text.contains("Springfield") && !text.contains("Smith") && !text.contains("555"), "sealed");
        assert_eq!(v.sync_part().unwrap().dirty, vec![id.clone()], "in the sync queue");
        // Tidied: trimmed, the street's empty lines gone, the country code upper case.
        let a = v.address(&id).unwrap();
        assert_eq!((a.fields.given_name.as_str(), a.fields.street.as_str()), ("Ann", "1 Main St\nFlat 2"));
        assert_eq!(a.fields.country.as_str(), "US");
        let v2 = Vault::open(&dir.file(), PW, &NoWrap).unwrap();
        assert_eq!(v2.addresses().len(), 1);
        assert_eq!(v2.address(&id).unwrap().fields, a.fields);
        assert_eq!(v2.entries().len(), 2, "the logins are kept");
        let s = &v2.address_summaries()[0];
        assert_eq!((s.name.as_str(), s.city.as_str(), s.nickname.as_str()), ("Ann Smith", "Springfield", "Home"));
        // Debug output never shows the values.
        assert!(!format!("{:?}", v2.addresses()).contains("Springfield"));
        // The last one deleted: back to format 4, no trace of addresses.
        let mut v2 = v2;
        v2.delete_address(&id, &NoWrap).unwrap();
        let after = std::fs::read_to_string(dir.file()).unwrap();
        assert!(after.contains("\"format\": 4") && !after.contains("addresses") && !after.contains("addressIds"));
        // Without sync or anything else: format 1 stays format 1.
        let dir1 = TestDir::new("addresses-f1");
        let mut v1 = fast_vault(&dir1);
        let id1 = v1.save_address(None, ann(), 3, &NoWrap).unwrap();
        v1.delete_address(&id1, &NoWrap).unwrap();
        let f1 = std::fs::read_to_string(dir1.file()).unwrap();
        assert!(f1.contains("\"format\": 1") && !f1.contains("address"), "the 0.5.2 layout");
    }

    #[test]
    fn a_reader_without_format_5_refuses_the_vault_and_writes_nothing() {
        let dir = TestDir::new("addresses-old-reader");
        let mut v = fast_vault(&dir);
        v.save_address(None, ann(), 10, &NoWrap).unwrap();
        drop(v);
        let bytes = std::fs::read(dir.file()).unwrap();
        // 0.36.2 and Android 0.17.0 accept formats 1–4: the same check with their list.
        let file: VaultFile = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(file.format, FORMAT_ADDRESSES);
        assert!(
            ![FORMAT, FORMAT_CARDS, FORMAT_RECOVERY, FORMAT_SYNC].contains(&file.format),
            "an older build stops here"
        );
        // A format this version doesn't know is refused the same way, and the file stays as it was.
        let newer = String::from_utf8(bytes.clone()).unwrap().replace("\"format\": 5", "\"format\": 6");
        std::fs::write(dir.file(), &newer).unwrap();
        let e = Vault::open(&dir.file(), PW, &NoWrap).unwrap_err();
        assert_eq!(e, VaultError::Corrupt("unsupported format".into()));
        assert_eq!(std::fs::read_to_string(dir.file()).unwrap(), newer, "nothing written");
    }

    #[test]
    fn a_tampered_address_list_is_caught() {
        let dir = TestDir::new("addresses-tamper");
        let mut v = fast_vault(&dir);
        v.save_address(None, ann(), 10, &NoWrap).unwrap();
        let mut b = ann();
        b.given_name = z("Bob");
        v.save_address(None, b, 11, &NoWrap).unwrap();
        drop(v);
        let mut json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.file()).unwrap()).unwrap();
        json["addresses"].as_array_mut().unwrap().pop();
        std::fs::write(dir.file(), serde_json::to_string(&json).unwrap()).unwrap();
        assert!(matches!(Vault::open(&dir.file(), PW, &NoWrap), Err(VaultError::Corrupt(_))));
    }

    #[test]
    fn address_checks_and_matching() {
        let dir = TestDir::new("addresses-match");
        let mut v = fast_vault(&dir);
        assert_eq!(normalize_phone("+49 (30) 123-45"), "+493012345");
        assert_eq!(normalize_phone("0049 30 12345"), "+493012345");
        assert!(
            v.save_address(None, AddressFields { nickname: z("x"), ..Default::default() }, 1, &NoWrap).is_err(),
            "empty"
        );
        let bad = AddressFields { given_name: z("A"), country: z("Germany"), ..Default::default() };
        assert!(v.save_address(None, bad, 1, &NoWrap).is_err(), "a country code is two letters");
        let long = AddressFields { given_name: z(&"x".repeat(300)), ..Default::default() };
        assert!(v.save_address(None, long, 1, &NoWrap).is_err(), "too long");
        let id = v.save_address(None, ann(), 1, &NoWrap).unwrap();
        // The same values typed differently: already stored.
        let mut same = AddressFields {
            given_name: z("ann"),
            family_name: z("SMITH"),
            postal_code: z("62701"),
            phone: z("+15550100100"),
            email: z("ann@example.com"),
            ..Default::default()
        };
        assert_eq!(v.address_match(&same), AddressMatch::Same(id.clone()));
        // The same person at the same postal code with a new street: an update.
        same.street = z("9 Elm Rd");
        assert_eq!(v.address_match(&same), AddressMatch::Similar(id.clone()));
        // Someone else: new.
        let other = AddressFields { given_name: z("Carl"), postal_code: z("62701"), ..Default::default() };
        assert_eq!(v.address_match(&other), AddressMatch::New);
        // An edit replaces the fields and moves `updated` on.
        let mut f = ann();
        f.city = z("Chicago");
        v.save_address(Some(&id), f, 1, &NoWrap).unwrap();
        assert_eq!(v.address(&id).unwrap().fields.city.as_str(), "Chicago");
        assert!(v.address(&id).unwrap().updated > 1);
        assert_eq!(v.delete_address("nope", &NoWrap), Err(VaultError::NotFound));
    }

    // ------------------------------------------------------------ recovery phrase (0.7.0)

    fn phrase(byte: u8) -> crate::recovery::Phrase {
        crate::recovery::Phrase::from_entropy([byte; 32])
    }

    #[test]
    fn the_recovery_cost_is_at_least_the_masters() {
        let d = KdfParams::default();
        assert_eq!(recovery_params(KdfParams { m_kib: 1024, t: 1, p: 1 }), d);
        let strong = KdfParams { m_kib: 256 * 1024, t: 4, p: 2 };
        assert_eq!(recovery_params(strong), strong);
        assert_eq!(
            recovery_params(KdfParams { m_kib: 128 * 1024, t: 2, p: 1 }),
            KdfParams { m_kib: 128 * 1024, t: 3, p: 1 }
        );
    }

    #[test]
    fn a_recovery_phrase_opens_the_vault_and_sets_a_new_password() {
        let dir = TestDir::new("recovery");
        let mut v = fast_vault(&dir);
        v.save_card(None, Some(z("4111111111111111")), 12, 2030, "A", "", None, 3, &NoWrap).unwrap();
        assert_eq!(v.recovery_created(), None);
        assert_eq!(recovery_in_file(&dir.file()), None);
        v.set_recovery(&phrase(0x42), 77, &NoWrap).unwrap();
        assert_eq!(v.recovery_created(), Some(77));
        assert_eq!(recovery_in_file(&dir.file()), Some(77));
        let text = std::fs::read_to_string(dir.file()).unwrap();
        assert!(
            text.contains("\"format\": 3") && text.contains("\"recovery\"") && text.contains("\"cards\""),
            "format 3, cards kept"
        );
        // Neither the phrase nor its bits are in the file.
        let p = phrase(0x42);
        assert!(!text.contains(&p.words()[0]) && !text.contains(&b64(p.entropy())));
        drop(v);
        // The master password still opens it and sees the slot.
        assert_eq!(Vault::open(&dir.file(), PW, &NoWrap).unwrap().recovery_created(), Some(77));
        // Forgotten password: the phrase opens it with a new one.
        let v = Vault::recover(&dir.file(), &phrase(0x42), "a brand new master", &NoWrap).unwrap();
        assert_eq!(v.entries().len(), 2);
        assert_eq!(v.entries()[0].password.reveal().unwrap().as_str(), SECRET);
        assert_eq!(v.cards().len(), 1);
        assert_eq!(v.recovery_created(), Some(77), "the phrase stays");
        drop(v);
        assert_eq!(
            Vault::open(&dir.file(), PW, &NoWrap).unwrap_err(),
            VaultError::WrongPassword,
            "the old password is gone"
        );
        let v = Vault::open(&dir.file(), "a brand new master", &NoWrap).unwrap();
        assert_eq!(v.entries().len(), 2);
        // The phrase still works after that (a second recovery).
        drop(v);
        assert!(Vault::recover(&dir.file(), &phrase(0x42), "third password!", &NoWrap).is_ok());
        // Short new passwords are refused before anything happens.
        assert_eq!(Vault::recover(&dir.file(), &phrase(0x42), "short", &NoWrap).unwrap_err(), VaultError::WeakPassword);
    }

    #[test]
    fn a_wrong_or_replaced_phrase_fails_and_a_password_change_keeps_it_valid() {
        let dir = TestDir::new("recovery2");
        let mut v = fast_vault(&dir);
        assert_eq!(
            Vault::recover(&dir.file(), &phrase(1), "new password 1", &NoWrap).unwrap_err(),
            VaultError::NoRecovery
        );
        v.set_recovery(&phrase(1), 1, &NoWrap).unwrap();
        assert_eq!(
            Vault::recover(&dir.file(), &phrase(2), "new password 1", &NoWrap).unwrap_err(),
            VaultError::WrongPhrase
        );
        // A master password change rotates the vault key; the phrase still opens it.
        v.change_password(PW, "changed password", &NoWrap).unwrap();
        drop(v);
        let mut v = Vault::recover(&dir.file(), &phrase(1), "after change 1", &NoWrap).unwrap();
        assert_eq!(v.entries().len(), 2);
        // A new phrase: the old one stops working.
        v.set_recovery(&phrase(3), 2, &NoWrap).unwrap();
        drop(v);
        assert_eq!(
            Vault::recover(&dir.file(), &phrase(1), "after change 2", &NoWrap).unwrap_err(),
            VaultError::WrongPhrase
        );
        let mut v = Vault::recover(&dir.file(), &phrase(3), "after change 3", &NoWrap).unwrap();
        // Removed: back to the 0.6.0 layout, readable by older versions.
        v.remove_recovery(&NoWrap).unwrap();
        let text = std::fs::read_to_string(dir.file()).unwrap();
        assert!(text.contains("\"format\": 1") && !text.contains("recovery"));
        drop(v);
        assert_eq!(
            Vault::recover(&dir.file(), &phrase(3), "after change 4", &NoWrap).unwrap_err(),
            VaultError::NoRecovery
        );
        assert!(Vault::open(&dir.file(), "after change 3", &NoWrap).is_ok());
    }

    #[test]
    fn a_tampered_recovery_slot_is_refused() {
        let dir = TestDir::new("recovery3");
        let mut v = fast_vault(&dir);
        v.set_recovery(&phrase(9), 1, &NoWrap).unwrap();
        drop(v);
        let good = std::fs::read_to_string(dir.file()).unwrap();
        let mut file: serde_json::Value = serde_json::from_str(&good).unwrap();
        // Another public key: the phrase no longer matches it.
        let mut other = file.clone();
        other["recovery"]["public"] = serde_json::json!(b64(&[7u8; 32]));
        std::fs::write(dir.file(), serde_json::to_string(&other).unwrap()).unwrap();
        assert_eq!(
            Vault::recover(&dir.file(), &phrase(9), "new password 9", &NoWrap).unwrap_err(),
            VaultError::WrongPhrase
        );
        // A changed seal: fails authentication, nothing is written.
        let sealed = file["recovery"]["sealed"].as_str().unwrap().to_string();
        let mut bytes = unb64(&sealed).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        file["recovery"]["sealed"] = serde_json::json!(b64(&bytes));
        let tampered = serde_json::to_string(&file).unwrap();
        std::fs::write(dir.file(), &tampered).unwrap();
        assert!(matches!(
            Vault::recover(&dir.file(), &phrase(9), "new password 9", &NoWrap),
            Err(VaultError::Corrupt(_))
        ));
        assert_eq!(std::fs::read_to_string(dir.file()).unwrap(), tampered, "untouched");
        // Unknown fields in the slot are refused like everywhere else.
        let mut extra: serde_json::Value = serde_json::from_str(&good).unwrap();
        extra["recovery"]["phrase"] = serde_json::json!("abandon");
        std::fs::write(dir.file(), serde_json::to_string(&extra).unwrap()).unwrap();
        assert!(matches!(Vault::open(&dir.file(), PW, &NoWrap), Err(VaultError::Corrupt(_))));
    }

    #[test]
    fn older_vaults_get_a_recovery_phrase() {
        // A format 1 (0.5.x) and a format 2 (0.6.0) vault: both open, take a phrase (format 3)
        // and recover.
        for cards in [false, true] {
            let dir = TestDir::new(if cards { "recovery-f2" } else { "recovery-f1" });
            let mut v = fast_vault(&dir);
            if cards {
                v.save_card(None, Some(z("5500000000000004")), 1, 2031, "B", "", None, 3, &NoWrap).unwrap();
            }
            drop(v);
            let before = std::fs::read_to_string(dir.file()).unwrap();
            assert!(before.contains(if cards { "\"format\": 2" } else { "\"format\": 1" }));
            let mut v = Vault::open(&dir.file(), PW, &NoWrap).unwrap();
            v.set_recovery(&phrase(5), 1, &NoWrap).unwrap();
            drop(v);
            let v = Vault::recover(&dir.file(), &phrase(5), "migrated password", &NoWrap).unwrap();
            assert_eq!((v.entries().len(), v.cards().len()), (2, usize::from(cards)));
        }
    }

    #[test]
    fn cards_round_trip_and_the_format_stays_put_without_them() {
        let dir = TestDir::new("cards");
        let mut v = fast_vault(&dir);
        let before = std::fs::read_to_string(dir.file()).unwrap();
        assert!(
            before.contains("\"format\": 1") && !before.contains("cards") && !before.contains("cardIds"),
            "no card: the 0.5.2 layout"
        );
        assert_eq!(card_brand("4111111111111111"), "Visa");
        assert_eq!(card_brand("5500000000000004"), "Mastercard");
        assert_eq!(card_brand("378282246310005"), "American Express");
        assert_eq!(card_brand("6011111111111117"), "Discover");
        assert_eq!(normalize_card_number("4111 1111 1111 1111").as_deref(), Some("4111111111111111"));
        assert!(normalize_card_number("4111 1111 1111 1112").is_none(), "Luhn");
        assert!(normalize_card_number("4111x111").is_none() && normalize_card_number("41111111111").is_none());
        let id = v
            .save_card(
                None,
                Some(z("4111 1111 1111 1111")),
                12,
                2030,
                "Alice Example",
                "Visa work",
                Some(z("1 Main St")),
                5,
                &NoWrap,
            )
            .unwrap();
        assert!(v.save_card(None, Some(z("1234")), 12, 2030, "", "", None, 5, &NoWrap).is_err(), "bad number");
        assert!(
            v.save_card(None, Some(z("4111111111111111")), 13, 2030, "", "", None, 5, &NoWrap).is_err(),
            "bad month"
        );
        let after = std::fs::read_to_string(dir.file()).unwrap();
        assert!(after.contains("\"format\": 2") && after.contains("\"cards\""), "format 2 once a card exists");
        assert!(!after.contains("4111") && !after.contains("Alice"), "nothing in clear");
        let s = &v.card_summaries().unwrap()[0];
        assert_eq!(
            (s.brand.as_str(), s.last4.as_str(), s.exp_month, s.exp_year, s.nickname.as_str(), s.has_address),
            ("Visa", "1111", 12, 2030, "Visa work", true)
        );
        assert!(v.has_card_number("4111111111111111").unwrap() && !v.has_card_number("5500000000000004").unwrap());
        drop(v);
        let mut v2 = Vault::open(&dir.file(), PW, &NoWrap).unwrap();
        assert_eq!(v2.cards().len(), 1);
        assert_eq!(*v2.card(&id).unwrap().number.reveal().unwrap(), "4111111111111111");
        assert_eq!(*v2.card(&id).unwrap().address.reveal().unwrap(), "1 Main St");
        // Edit keeps the number and address when they are not given.
        v2.save_card(Some(&id), None, 1, 2031, "Alice E.", "Visa", None, 6, &NoWrap).unwrap();
        assert_eq!(v2.card(&id).unwrap().number.reveal().unwrap().as_str(), "4111111111111111");
        assert_eq!(v2.card(&id).unwrap().exp_year, 2031);
        assert_eq!(v2.entries().len(), 2, "logins untouched");
        v2.delete_card(&id, &NoWrap).unwrap();
        assert!(v2.cards().is_empty());
        let gone = std::fs::read_to_string(dir.file()).unwrap();
        assert!(gone.contains("\"format\": 1"), "back to format 1 without cards");
        // A card list tampered with (a card removed from the file) is caught by the manifest.
        v2.save_card(None, Some(z("5500000000000004")), 3, 2029, "", "", None, 7, &NoWrap).unwrap();
        let text = std::fs::read_to_string(dir.file()).unwrap();
        let mut json: serde_json::Value = serde_json::from_str(&text).unwrap();
        json["cards"] = serde_json::json!([]);
        assert!(matches!(Vault::open_str(&dir.file(), &json.to_string(), PW, &NoWrap), Err(VaultError::Corrupt(_))));
    }

    #[test]
    fn round_trip_with_default_params() {
        let dir = TestDir::new("rt");
        let params = KdfParams::default();
        assert!(params.m_kib >= 64 * 1024 && params.t >= 3 && params.p == 1);
        let mut v = Vault::create(&dir.file(), PW, params, &NoWrap).unwrap();
        let id = v.save_login("https://bank.example/login?x=1", "alice", z(SECRET), 10, &NoWrap).unwrap();
        drop(v);
        let v = Vault::open(&dir.file(), PW, &NoWrap).unwrap();
        let e = v.entry(&id).unwrap();
        assert_eq!(e.origin, "https://bank.example");
        assert_eq!(e.username, "alice");
        assert_eq!(e.password.reveal().unwrap().as_str(), SECRET);
        let text = std::fs::read_to_string(dir.file()).unwrap();
        assert!(text.contains("\"m_kib\": 65536"), "parameters stored with the vault");
    }

    #[test]
    fn wrong_password_rejected() {
        let dir = TestDir::new("wrong");
        drop(fast_vault(&dir));
        assert_eq!(Vault::open(&dir.file(), "wrong password", &NoWrap).unwrap_err(), VaultError::WrongPassword);
        assert_eq!(Vault::open(&dir.file(), "", &NoWrap).unwrap_err(), VaultError::WrongPassword);
        assert!(Vault::open(&dir.file(), PW, &NoWrap).is_ok());
    }

    #[test]
    fn no_plaintext_in_file() {
        let dir = TestDir::new("plain");
        drop(fast_vault(&dir));
        let bytes = std::fs::read(dir.file()).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        for needle in [SECRET, PW, "alice", "bank.example", "hunter2"] {
            assert!(!text.contains(needle), "{needle} leaked into the vault file");
        }
        assert!(!dir.0.join("vault.tmp").exists(), "temp file cleaned up by rename");
    }

    fn tamper(dir: &TestDir, f: impl FnOnce(&mut serde_json::Value)) {
        let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.file()).unwrap()).unwrap();
        f(&mut v);
        std::fs::write(dir.file(), serde_json::to_vec(&v).unwrap()).unwrap();
    }

    fn flip_b64(s: &str) -> String {
        let mut bytes = Base64::decode_vec(s).unwrap();
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0x01;
        Base64::encode_string(&bytes)
    }

    #[test]
    fn tampered_ciphertext_rejected() {
        let dir = TestDir::new("tamper-ct");
        drop(fast_vault(&dir));
        tamper(&dir, |v| {
            let ct = v["entries"][0]["ct"].as_str().unwrap().to_string();
            v["entries"][0]["ct"] = flip_b64(&ct).into();
        });
        assert!(matches!(Vault::open(&dir.file(), PW, &NoWrap), Err(VaultError::Corrupt(_))));
    }

    #[test]
    fn swapped_or_removed_entries_rejected() {
        let dir = TestDir::new("tamper-swap");
        drop(fast_vault(&dir));
        let orig = std::fs::read(dir.file()).unwrap();
        // Swap the ciphertexts of two entries (AAD binds each to its id).
        tamper(&dir, |v| {
            let a = v["entries"][0].clone();
            let b = v["entries"][1].clone();
            v["entries"][0]["ct"] = b["ct"].clone();
            v["entries"][0]["nonce"] = b["nonce"].clone();
            v["entries"][1]["ct"] = a["ct"].clone();
            v["entries"][1]["nonce"] = a["nonce"].clone();
        });
        assert!(matches!(Vault::open(&dir.file(), PW, &NoWrap), Err(VaultError::Corrupt(_))));
        // Drop an entry (the manifest lists all ids).
        std::fs::write(dir.file(), &orig).unwrap();
        tamper(&dir, |v| {
            v["entries"].as_array_mut().unwrap().pop();
        });
        assert!(matches!(Vault::open(&dir.file(), PW, &NoWrap), Err(VaultError::Corrupt(_))));
    }

    #[test]
    fn tampered_header_rejected() {
        let dir = TestDir::new("tamper-hdr");
        drop(fast_vault(&dir));
        let orig = std::fs::read(dir.file()).unwrap();
        // Salt changed -> different KEK -> key check fails.
        tamper(&dir, |v| {
            let s = v["kdf"]["salt"].as_str().unwrap().to_string();
            v["kdf"]["salt"] = flip_b64(&s).into();
        });
        assert_eq!(Vault::open(&dir.file(), PW, &NoWrap).unwrap_err(), VaultError::WrongPassword);
        // KDF parameters changed.
        std::fs::write(dir.file(), &orig).unwrap();
        tamper(&dir, |v| v["kdf"]["t"] = 2.into());
        assert_eq!(Vault::open(&dir.file(), PW, &NoWrap).unwrap_err(), VaultError::WrongPassword);
        // Absurd parameters are refused before any work is done.
        std::fs::write(dir.file(), &orig).unwrap();
        tamper(&dir, |v| v["kdf"]["m_kib"] = u32::MAX.into());
        assert!(matches!(Vault::open(&dir.file(), PW, &NoWrap), Err(VaultError::Corrupt(_))));
        // Wrapped vault key changed.
        std::fs::write(dir.file(), &orig).unwrap();
        tamper(&dir, |v| {
            let s = v["vaultKey"].as_str().unwrap().to_string();
            v["vaultKey"] = flip_b64(&s).into();
        });
        assert!(matches!(Vault::open(&dir.file(), PW, &NoWrap), Err(VaultError::Corrupt(_))));
        // Check record changed.
        std::fs::write(dir.file(), &orig).unwrap();
        tamper(&dir, |v| {
            let s = v["check"]["ct"].as_str().unwrap().to_string();
            v["check"]["ct"] = flip_b64(&s).into();
        });
        assert_eq!(Vault::open(&dir.file(), PW, &NoWrap).unwrap_err(), VaultError::WrongPassword);
        // Unknown fields / wrapper mismatch.
        std::fs::write(dir.file(), &orig).unwrap();
        tamper(&dir, |v| v["wrap"] = "dpapi".into());
        assert!(matches!(Vault::open(&dir.file(), PW, &NoWrap), Err(VaultError::Wrap(_))));
    }

    #[test]
    fn nonces_are_unique() {
        let dir = TestDir::new("nonces");
        let mut v = fast_vault(&dir);
        // Same plaintext twice must still give different nonces/ciphertexts.
        v.save_login("https://c.example/", "same", z("same"), 3, &NoWrap).unwrap();
        v.save_login("https://d.example/", "same", z("same"), 3, &NoWrap).unwrap();
        // 0.39.0: unchanged records are written as they are (the same nonce with the same
        // ciphertext, which is no reuse); a nonce never seals two different ciphertexts, and every
        // changed record and every manifest gets a fresh one.
        let mut by_nonce: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let mut manifests = std::collections::HashSet::new();
        let mut entry_nonces = std::collections::HashSet::new();
        for i in 0..5 {
            v.save_login("https://c.example/", "same", z(&format!("changed {i}")), 4 + i, &NoWrap).unwrap();
            let f: VaultFile = serde_json::from_slice(&std::fs::read(dir.file()).unwrap()).unwrap();
            let all = f
                .entries
                .iter()
                .map(|e| (e.nonce.clone(), e.ct.clone()))
                .chain([(f.check.nonce, f.check.ct), (f.manifest.nonce.clone(), f.manifest.ct)])
                .collect::<Vec<_>>();
            for (n, ct) in all {
                assert_eq!(Base64::decode_vec(&n).unwrap().len(), NONCE_LEN);
                let prev = by_nonce.entry(n).or_insert_with(|| ct.clone());
                assert_eq!(*prev, ct, "a nonce sealed two different ciphertexts");
            }
            assert!(manifests.insert(f.manifest.nonce), "fresh manifest nonce");
            entry_nonces.extend(f.entries.iter().map(|e| e.nonce.clone()));
        }
        // fast_vault's two logins and d.example unchanged, c.example sealed afresh 5 times.
        assert_eq!(entry_nonces.len(), 3 + 5);
    }

    #[test]
    fn unlocked_secrets_stay_sealed_in_memory() {
        let dir = TestDir::new("sealed-mem");
        fast_vault(&dir);
        let v = Vault::open(&dir.file(), PW, &NoWrap).unwrap();
        let e = &v.for_origin("https://bank.example/")[0];
        let (_, ct) = e.password.fingerprint_bytes();
        assert!(!ct.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()), "no plaintext password in the entry");
        assert_eq!(e.password.reveal().unwrap().as_str(), SECRET);
        // The KEK is not kept in the clear: the verifier works from the key-check record.
        assert!(v.verifier().verify(PW));
        assert!(!v.verifier().verify("not the password"));
        // A save after a change re-seals only that login; reopening gives every secret back.
        let id = e.id.clone();
        let mut v = v;
        v.upsert(Some(&id), "https://bank.example/", "alice", None, Some(z("a note")), 9, &NoWrap).unwrap();
        let again = Vault::open(&dir.file(), PW, &NoWrap).unwrap();
        let a = &again.for_origin("https://bank.example/")[0];
        assert_eq!(a.password.reveal().unwrap().as_str(), SECRET);
        assert_eq!(a.note.reveal().unwrap().as_str(), "a note");
        assert_eq!(again.for_origin("https://mail.example:8443/")[0].password.reveal().unwrap().as_str(), "p2");
    }

    #[test]
    fn master_password_change() {
        let dir = TestDir::new("change");
        let mut v = fast_vault(&dir);
        let before = std::fs::read_to_string(dir.file()).unwrap();
        assert_eq!(v.change_password("nope nope", "new password 123", &NoWrap), Err(VaultError::WrongPassword));
        assert_eq!(v.change_password(PW, "short", &NoWrap), Err(VaultError::WeakPassword));
        assert_eq!(std::fs::read_to_string(dir.file()).unwrap(), before, "failed change leaves file intact");

        v.change_password(PW, "new password 123", &NoWrap).unwrap();
        drop(v);
        let after = std::fs::read_to_string(dir.file()).unwrap();
        let (b, a): (VaultFile, VaultFile) =
            (serde_json::from_str(&before).unwrap(), serde_json::from_str(&after).unwrap());
        assert_ne!(b.kdf.salt, a.kdf.salt, "new salt");
        assert_ne!(b.entries[0].ct, a.entries[0].ct, "entries re-encrypted");
        assert_eq!(Vault::open(&dir.file(), PW, &NoWrap).unwrap_err(), VaultError::WrongPassword);
        let v = Vault::open(&dir.file(), "new password 123", &NoWrap).unwrap();
        assert_eq!(v.entries().len(), 2);
        assert_eq!(v.for_origin("https://bank.example/other")[0].password.reveal().unwrap().as_str(), SECRET);
        assert!(v.verify_password("new password 123"));
        assert!(!v.verify_password(PW));
    }

    #[test]
    fn exact_origin_matching() {
        let dir = TestDir::new("origin");
        let v = fast_vault(&dir);
        assert_eq!(v.for_origin("https://bank.example/anything").len(), 1);
        assert!(v.for_origin("http://bank.example/").is_empty(), "scheme");
        assert!(v.for_origin("https://evil.bank.example/").is_empty(), "subdomain");
        assert!(v.for_origin("https://bank.example.evil.com/").is_empty(), "suffix");
        assert!(v.for_origin("https://mail.example/").is_empty(), "port");
        assert_eq!(v.for_origin("https://mail.example:8443/inbox").len(), 1);
        assert!(v.for_origin("data:text/html,x").is_empty());
    }

    #[test]
    fn edit_update_delete() {
        let dir = TestDir::new("edit");
        let mut v = fast_vault(&dir);
        // Saving the same origin+username updates instead of duplicating.
        let id = v.save_login("https://bank.example/", "alice", z("rotated"), 5, &NoWrap).unwrap();
        assert_eq!(v.entries().len(), 2);
        assert_eq!(v.entry(&id).unwrap().password.reveal().unwrap().as_str(), "rotated");
        v.upsert(Some(&id), "https://bank.example/", "alice2", None, Some(z("note")), 6, &NoWrap).unwrap();
        assert_eq!(v.entry(&id).unwrap().password.reveal().unwrap().as_str(), "rotated", "None keeps password");
        assert_eq!(v.entry(&id).unwrap().note.reveal().unwrap().as_str(), "note");
        // Editing without a note (the page sends null when the field is left empty) keeps it.
        v.upsert(Some(&id), "https://bank.example/", "alice3", None, None, 7, &NoWrap).unwrap();
        assert_eq!(v.entry(&id).unwrap().note.reveal().unwrap().as_str(), "note", "None keeps note");
        assert_eq!(v.entry(&id).unwrap().username, "alice3");
        assert!(v.upsert(None, "not a url", "x", Some(z("p")), None, 7, &NoWrap).is_err());
        assert!(v.upsert(None, "https://x.example/", "x", Some(z("")), None, 7, &NoWrap).is_err());
        v.delete(&id, &NoWrap).unwrap();
        assert_eq!(v.delete(&id, &NoWrap), Err(VaultError::NotFound));
        drop(v);
        let v = Vault::open(&dir.file(), PW, &NoWrap).unwrap();
        assert_eq!(v.summaries().len(), 1);
        assert!(!format!("{:?}", v.entries()).contains("p2"), "Debug redacts passwords");
    }

    #[test]
    fn create_rules() {
        let dir = TestDir::new("create");
        assert_eq!(
            Vault::create(&dir.file(), "short", KdfParams::insecure_for_tests(), &NoWrap).unwrap_err(),
            VaultError::WeakPassword
        );
        drop(fast_vault(&dir));
        assert!(Vault::create(&dir.file(), PW, KdfParams::insecure_for_tests(), &NoWrap).is_err());
    }

    struct XorWrap;
    impl KeyWrapper for XorWrap {
        fn name(&self) -> &'static str {
            "xor-test"
        }
        fn protect(&self, d: &[u8]) -> Result<Vec<u8>, String> {
            Ok(d.iter().map(|b| b ^ 0x5a).collect())
        }
        fn unprotect(&self, d: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
            Ok(Zeroizing::new(d.iter().map(|b| b ^ 0x5a).collect()))
        }
    }

    struct FailingWrap;
    impl KeyWrapper for FailingWrap {
        fn name(&self) -> &'static str {
            "xor-test"
        }
        fn protect(&self, _: &[u8]) -> Result<Vec<u8>, String> {
            Err("no".into())
        }
        fn unprotect(&self, _: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
            Err("other machine".into())
        }
    }

    #[test]
    fn key_wrapper_is_required() {
        let dir = TestDir::new("wrap");
        let mut v = Vault::create(&dir.file(), PW, KdfParams::insecure_for_tests(), &XorWrap).unwrap();
        v.save_login("https://a.example/", "u", z("p"), 1, &XorWrap).unwrap();
        drop(v);
        assert!(Vault::open(&dir.file(), PW, &XorWrap).is_ok());
        // Simulates DPAPI failing on another machine: password alone is not enough.
        assert!(matches!(Vault::open(&dir.file(), PW, &FailingWrap), Err(VaultError::Wrap(_))));
        assert!(matches!(Vault::open(&dir.file(), PW, &NoWrap), Err(VaultError::Wrap(_))));
    }

    #[test]
    fn fill_requires_exact_origin() {
        let e = "https://bank.example";
        assert!(fill_allowed(e, "https://bank.example/login?next=/"));
        assert!(fill_allowed(e, "https://BANK.example:443/"));
        assert_eq!(
            match_kind(e, "https://bank.example:8443/"),
            Some(MatchKind::Domain),
            "another port: the same site, a domain match"
        );
        assert!(!fill_allowed(e, "http://bank.example/"), "scheme");
        // 0.5: the same registrable domain matches too (https only).
        assert_eq!(match_kind(e, "https://login.bank.example/"), Some(MatchKind::Domain), "subdomain");
        assert_eq!(
            match_kind("https://login.bank.example", "https://bank.example/"),
            Some(MatchKind::Domain),
            "parent domain"
        );
        assert_eq!(match_kind(e, "https://bank.example/x"), Some(MatchKind::Exact));
        assert_eq!(match_kind("http://bank.example", "http://login.bank.example/"), None, "http: exact only");
        assert_eq!(match_kind("http://bank.example", "https://bank.example/"), None, "an http entry never fills https");
        assert_eq!(match_kind("https://a.github.io", "https://b.github.io/"), None, "github.io is a public suffix");
        assert_eq!(match_kind("https://192.168.1.5", "https://192.168.1.6/"), None, "addresses have no domain");
        assert!(!fill_allowed(e, "https://bank.example.evil.com/"), "suffix");
        assert!(!fill_allowed(e, "https://evilbank.example/"), "prefix");
        // Cyrillic 'а' look-alike: normalizes to punycode, never equals the ASCII host.
        assert!(!fill_allowed("https://apple.com", "https://аpple.com/"));
        assert!(!fill_allowed("https://apple.com", "https://xn--pple-43d.com/"));
        assert!(fill_allowed("https://xn--pple-43d.com", "https://аpple.com/"), "same IDN host matches itself");
        // Opaque or non-web origins never match.
        assert!(!fill_allowed("null", "data:text/html,x"));
        assert!(!fill_allowed("file:///C:/x", "file:///C:/x"));
        assert!(!fill_allowed(e, "not a url"));
    }

    #[test]
    fn matches_are_exact_else_domain() {
        let dir = TestDir::new("matches");
        let mut v = Vault::create(&dir.file(), PW, KdfParams::insecure_for_tests(), &NoWrap).unwrap();
        v.save_login("https://accounts.example.com/", "sub-user", z("p"), 1, &NoWrap).unwrap();
        v.save_login("https://example.com/login", "bob", z("p"), 2, &NoWrap).unwrap();
        v.save_login("https://example.com/login", "alice", z("p"), 3, &NoWrap).unwrap();
        v.save_login("https://other.example/", "x", z("p"), 4, &NoWrap).unwrap();
        v.save_login("http://example.com/", "plain", z("p"), 5, &NoWrap).unwrap();
        let m: Vec<(String, MatchKind)> =
            v.matches_for("https://example.com/").into_iter().map(|(e, k)| (e.username.clone(), k)).collect();
        assert_eq!(
            m,
            vec![("alice".into(), MatchKind::Exact), ("bob".into(), MatchKind::Exact)],
            "the page's own logins hide the sister subdomains'"
        );
        // A sister subdomain without logins of its own gets the domain's, never other domains'.
        let sister: Vec<(String, MatchKind)> =
            v.matches_for("https://mail.example.com/").into_iter().map(|(e, k)| (e.username.clone(), k)).collect();
        assert_eq!(
            sister,
            vec![
                ("alice".into(), MatchKind::Domain),
                ("bob".into(), MatchKind::Domain),
                ("sub-user".into(), MatchKind::Domain)
            ]
        );
        let sub: Vec<String> =
            v.matches_for("https://accounts.example.com/").into_iter().map(|(e, _)| e.username.clone()).collect();
        assert_eq!(sub, vec!["sub-user"]);
        let http: Vec<String> =
            v.matches_for("http://example.com/").into_iter().map(|(e, _)| e.username.clone()).collect();
        assert_eq!(http, vec!["plain"], "an http page gets only its exact http entry");
        assert!(v.matches_for("https://evil.example/").is_empty());
    }

    #[test]
    fn related_sites_share_logins() {
        // A `shared` group: both ways, https only.
        assert_eq!(match_kind("https://account.envato.com", "https://themeforest.net/"), None);
        assert_eq!(offer_kind("https://account.envato.com", "https://themeforest.net/"), Some(MatchKind::Related));
        assert_eq!(offer_kind("https://themeforest.net", "https://www.envato.com/"), Some(MatchKind::Related));
        assert_eq!(offer_kind("http://envato.com", "https://themeforest.net/"), None, "http entry");
        assert_eq!(offer_kind("https://envato.com", "http://themeforest.net/"), None, "http page");
        // `from`→`to`: forwards only.
        assert_eq!(offer_kind("https://www.6play.fr", "https://www.m6.fr/"), Some(MatchKind::Related));
        assert_eq!(offer_kind("https://www.m6.fr", "https://www.6play.fr/"), None);
        // A picked related row may be filled; a prompt never carries over to a related site.
        assert!(fill_allowed("https://envato.com", "https://themeforest.net/login"));
        assert!(!prompt_still_valid(1, "https://envato.com", Some(1), "https://themeforest.net/"));
        assert!(!fill_allowed("https://envato.com", "https://themeforest.net.evil.example/"));

        let dir = TestDir::new("related");
        let mut v = Vault::create(&dir.file(), PW, KdfParams::insecure_for_tests(), &NoWrap).unwrap();
        v.save_login("https://envato.com/", "env-user", z("p"), 1, &NoWrap).unwrap();
        v.save_login("https://forum.themeforest.net/", "forum-user", z("p"), 2, &NoWrap).unwrap();
        fn rows(v: &Vault, url: &str) -> Vec<(String, MatchKind)> {
            v.matches_for(url).into_iter().map(|(e, k)| (e.username.clone(), k)).collect()
        }
        assert_eq!(
            rows(&v, "https://themeforest.net/"),
            vec![("forum-user".into(), MatchKind::Domain), ("env-user".into(), MatchKind::Related)],
            "the site's own domain first, then the related site's"
        );
        v.save_login("https://themeforest.net/", "own", z("p"), 3, &NoWrap).unwrap();
        assert_eq!(
            rows(&v, "https://themeforest.net/"),
            vec![("own".into(), MatchKind::Exact)],
            "an exact login hides both"
        );
        assert!(rows(&v, "http://themeforest.net/").is_empty());

        // The locked-vault index answers for related sites separately.
        let idx = HintIndex::new([7u8; 32]);
        let tags = idx.tags_for(["https://envato.com"]);
        assert!(!idx.has_logins("https://themeforest.net/", &tags));
        assert!(idx.has_related_logins("https://themeforest.net/", &tags));
        assert!(!idx.has_related_logins("http://themeforest.net/", &tags));
        assert!(!idx.has_related_logins("https://example.com/", &tags));
    }

    #[test]
    fn hint_index_tags_sites_without_the_vault_key() {
        let idx = HintIndex::new([7u8; 32]);
        let tags = idx.tags_for(["https://accounts.example.com", "http://plain.example"]);
        assert_eq!(tags.len(), 3, "origin + domain for https, origin only for http");
        assert!(tags.iter().all(|t| t.len() == 64 && t.chars().all(|c| c.is_ascii_hexdigit())));
        assert!(idx.has_logins("https://accounts.example.com/login", &tags), "exact origin");
        assert!(idx.has_logins("https://www.example.com/", &tags), "same registrable domain");
        assert!(!idx.has_logins("http://www.example.com/", &tags), "http page: no domain match");
        assert!(idx.has_logins("http://plain.example/", &tags));
        assert!(!idx.has_logins("https://plain.example/", &tags), "the http entry does not count for https");
        assert!(!idx.has_logins("https://other.example/", &tags));
        // Another key gives other tags: a stolen tag list says nothing without the key.
        let other = HintIndex::new([8u8; 32]);
        assert!(!other.has_logins("https://accounts.example.com/", &tags));
        assert_ne!(other.tags_for(["https://accounts.example.com"]), tags);
        assert!(!tags.iter().any(|t| t.contains("example")), "tags are opaque");
        assert_ne!(HintIndex::random().key(), HintIndex::random().key());
    }

    #[test]
    fn prompts_are_revalidated() {
        assert!(prompt_still_valid(3, "https://a.example", Some(3), "https://a.example/next"));
        assert!(!prompt_still_valid(3, "https://a.example", Some(4), "https://a.example/"), "tab switched");
        assert!(!prompt_still_valid(3, "https://a.example", Some(3), "https://b.example/"), "navigated away");
        assert!(!prompt_still_valid(3, "https://a.example", None, "https://a.example/"));
    }

    #[test]
    fn verifier_off_thread() {
        let dir = TestDir::new("verifier");
        let v = fast_vault(&dir);
        let ver = v.verifier();
        let ok = std::thread::spawn(move || (ver.verify(PW), ver.verify("nope"))).join().unwrap();
        assert_eq!(ok, (true, false));
    }

    #[test]
    fn failed_password_change_keeps_old_vault() {
        let dir = TestDir::new("change-fail");
        let mut v = Vault::create(&dir.file(), PW, KdfParams::insecure_for_tests(), &XorWrap).unwrap();
        v.save_login("https://a.example/", "alice", z(SECRET), 1, &XorWrap).unwrap();
        let before = std::fs::read(dir.file()).unwrap();

        // 1. Failure before anything is written (key wrapping fails).
        assert!(matches!(v.change_password(PW, "new password 1", &FailingWrap), Err(VaultError::Wrap(_))));
        assert_eq!(std::fs::read(dir.file()).unwrap(), before, "file untouched");
        assert!(v.verify_password(PW), "in-memory key reverted");

        // 2. Failure while writing: the temp file cannot be created.
        std::fs::create_dir(dir.0.join("vault.tmp")).unwrap();
        assert!(matches!(v.change_password(PW, "new password 2", &XorWrap), Err(VaultError::Io(_))));
        assert_eq!(std::fs::read(dir.file()).unwrap(), before, "file untouched");
        assert!(v.verify_password(PW));
        std::fs::remove_dir(dir.0.join("vault.tmp")).unwrap();

        // The old vault still opens with the old password and its data.
        drop(v);
        let v = Vault::open(&dir.file(), PW, &XorWrap).unwrap();
        assert_eq!(v.for_origin("https://a.example/")[0].password.reveal().unwrap().as_str(), SECRET);
        assert!(Vault::open(&dir.file(), "new password 1", &XorWrap).is_err());
    }

    #[test]
    fn file_never_contains_plaintext_after_edits() {
        let dir = TestDir::new("leak");
        let mut v = fast_vault(&dir);
        let id = v.save_login("https://shop.example/", "carol@example.org", z("Correct-Horse-42"), 3, &NoWrap).unwrap();
        v.upsert(
            Some(&id),
            "https://shop.example/",
            "carol@example.org",
            None,
            Some(z("recovery code 9911")),
            4,
            &NoWrap,
        )
        .unwrap();
        v.change_password(PW, "another master pw", &NoWrap).unwrap();
        let bytes = std::fs::read(dir.file()).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        for needle in
            ["carol", "Correct-Horse-42", "recovery code", "shop.example", "another master pw", PW, "alice", SECRET]
        {
            assert!(!text.contains(needle), "{needle} found in vault file");
        }
    }

    #[test]
    fn rate_limiter_backoff() {
        let mut r = RateLimiter::default();
        assert_eq!(r.wait_ms(0), 0);
        r.record_failure(1_000);
        assert_eq!(r.wait_ms(1_000), 1_000);
        assert_eq!(r.wait_ms(1_600), 400);
        assert_eq!(r.wait_ms(2_000), 0);
        r.record_failure(2_000);
        assert_eq!(r.wait_ms(2_000), 2_000);
        for _ in 0..3 {
            r.record_failure(10_000);
        }
        assert_eq!(r.wait_ms(10_000), 16_000);
        for _ in 0..40 {
            r.record_failure(20_000);
        }
        assert_eq!(r.wait_ms(20_000), RateLimiter::MAX_DELAY_MS);
        // Clock going backwards does not bypass the delay.
        assert_eq!(r.wait_ms(0), RateLimiter::MAX_DELAY_MS);
        r.record_success();
        assert_eq!(r.wait_ms(20_000), 0);
        // Strictly increasing up to the cap.
        let delays: Vec<u64> = (1..=8).map(RateLimiter::delay_after).collect();
        assert!(delays.windows(2).all(|w| w[0] < w[1] || w[1] == RateLimiter::MAX_DELAY_MS));
    }

    // ------------------------------------------------- unlock key (Android 0.3.0, biometric)

    #[test]
    fn the_unlock_key_reopens_the_vault_until_the_password_changes() {
        let dir = TestDir::new("unlock-key");
        let mut v = fast_vault(&dir);
        let key = v.unlock_key().unwrap();
        let again = Vault::open_with_key(&dir.file(), &key, &NoWrap).unwrap();
        assert_eq!(again.entries().len(), 2);
        assert_eq!(again.for_origin("https://bank.example/")[0].password.reveal().unwrap().as_str(), SECRET);
        assert!(again.verify_password(PW), "the reopened vault has the same key");
        assert_eq!(*again.unlock_key().unwrap(), *key);
        drop(again);

        // A wrong key is a wrong password, and leaves the file alone.
        let before = std::fs::read(dir.file()).unwrap();
        let mut wrong = *key;
        wrong[0] ^= 1;
        assert_eq!(Vault::open_with_key(&dir.file(), &wrong, &NoWrap).unwrap_err(), VaultError::WrongPassword);
        assert_eq!(Vault::open_with_key(&dir.file(), &[0u8; 32], &NoWrap).unwrap_err(), VaultError::WrongPassword);
        assert_eq!(std::fs::read(dir.file()).unwrap(), before);

        // A vault opened by key can be changed and saved like any other.
        let mut by_key = Vault::open_with_key(&dir.file(), &key, &NoWrap).unwrap();
        by_key.save_login("https://new.example/", "carol", z("x-pass-1"), 5, &NoWrap).unwrap();
        drop(by_key);
        assert_eq!(Vault::open(&dir.file(), PW, &NoWrap).unwrap().entries().len(), 3);

        // After a password change the old key no longer opens the vault; the new one does.
        v.change_password(PW, "new password 123", &NoWrap).unwrap();
        assert_eq!(Vault::open_with_key(&dir.file(), &key, &NoWrap).unwrap_err(), VaultError::WrongPassword);
        let new_key = v.unlock_key().unwrap();
        assert_ne!(*new_key, *key);
        assert_eq!(Vault::open_with_key(&dir.file(), &new_key, &NoWrap).unwrap().entries().len(), 2);
    }

    #[test]
    fn the_unlock_key_path_still_needs_the_key_wrapper() {
        struct Failing;
        impl KeyWrapper for Failing {
            fn name(&self) -> &'static str {
                "none"
            }
            fn protect(&self, data: &[u8]) -> Result<Vec<u8>, String> {
                Ok(data.to_vec())
            }
            fn unprotect(&self, _: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
                Err("key gone".into())
            }
        }
        let dir = TestDir::new("unlock-key-wrap");
        let key = fast_vault(&dir).unlock_key().unwrap();
        assert_eq!(Vault::open_with_key(&dir.file(), &key, &Failing).unwrap_err(), VaultError::Wrap("key gone".into()));
    }

    // ---------------------------------------------------------------- format 4 (0.9.0, S5)

    fn fixture(f: u32, dir: &TestDir) -> PathBuf {
        let src =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/vault/vault-format{f}.json"));
        std::fs::copy(src, dir.file()).unwrap();
        dir.file()
    }
    const FIXTURE_PW: &str = "fixture password";

    fn format_of(path: &Path) -> u64 {
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        v["format"].as_u64().unwrap()
    }

    fn part(bytes: &[u8]) -> VaultSync {
        VaultSync::new(bytes, Vec::new()).unwrap()
    }

    #[test]
    fn frozen_0_8_0_vaults_open_and_keep_their_format() {
        for f in [1u32, 2, 3] {
            let dir = TestDir::new(&format!("fixture-f{f}"));
            let path = fixture(f, &dir);
            let mut v = Vault::open(&path, FIXTURE_PW, &NoWrap).unwrap();
            let users: Vec<&str> = v.entries().iter().map(|e| e.username.as_str()).collect();
            assert_eq!(users, ["alice", "bob"], "format {f}");
            assert_eq!(&*v.entries()[0].password.reveal().unwrap(), "s3cret-one");
            assert_eq!(v.cards().len(), usize::from(f >= 2));
            assert_eq!(v.recovery_created().is_some(), f >= 3);
            assert!(v.sync_part().is_none());
            // A change without sync keeps the format (0.8.0 still reads the file).
            v.save_login("https://new.example/", "carol", z("x-pass-1"), 5, &NoWrap).unwrap();
            assert_eq!(format_of(&path), u64::from(f));
            assert!(!std::fs::read_to_string(&path).unwrap().contains("\"sync\""));
        }
    }

    #[test]
    fn the_sync_part_round_trips_tracks_changes_and_goes_away() {
        let dir = TestDir::new("sync-part");
        let path = fixture(3, &dir);
        let mut v = Vault::open(&path, FIXTURE_PW, &NoWrap).unwrap();
        v.set_sync_part(Some(part(b"pak state")), &NoWrap).unwrap();
        assert_eq!(format_of(&path), 4);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("pak state") && !text.contains(&Base64::encode_string(b"pak state")), "sealed");
        // Changes while sync keeps state are remembered (the PAK queue lives in the vault).
        let alice = v.entries()[0].id.clone();
        v.save_login("https://bank.example/", "alice", z("changed"), 9, &NoWrap).unwrap();
        let new = v.upsert(None, "https://shop.example/", "dave", Some(z("dave-pass")), None, 10, &NoWrap).unwrap();
        let bob = v.entries()[1].id.clone();
        v.delete(&bob, &NoWrap).unwrap();
        v.save_login("https://bank.example/", "alice", z("changed again"), 11, &NoWrap).unwrap();
        drop(v);
        let mut v = Vault::open(&path, FIXTURE_PW, &NoWrap).unwrap();
        let p = v.sync_part().unwrap().clone();
        assert_eq!(&*p.state().unwrap(), b"pak state");
        assert_eq!(p.dirty, vec![alice.clone(), new.clone(), bob.clone()], "each id once, in order");
        assert_eq!(v.recovery_created(), Some(1_793_000_300_000), "the recovery slot stays");
        // Turning sync off removes the part: back to format 3.
        v.set_sync_part(None, &NoWrap).unwrap();
        assert_eq!(format_of(&path), 3);
        drop(v);
        let mut v = Vault::open(&path, FIXTURE_PW, &NoWrap).unwrap();
        assert!(v.sync_part().is_none());
        v.save_login("https://x.example/", "x", z("x-pass-1"), 12, &NoWrap).unwrap();
        assert!(v.sync_part().is_none(), "no tracking without sync");
        assert_eq!(format_of(&path), 3);
    }

    #[test]
    fn a_swapped_or_missing_sync_part_is_refused() {
        let dir = TestDir::new("sync-swap");
        let path = fixture(1, &dir);
        let mut v = Vault::open(&path, FIXTURE_PW, &NoWrap).unwrap();
        v.set_sync_part(Some(part(b"old")), &NoWrap).unwrap();
        let old: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        v.set_sync_part(Some(part(b"new")), &NoWrap).unwrap();
        drop(v);
        let good = std::fs::read(&path).unwrap();
        // An older sync part put back into the newer file.
        tamper(&dir, |f| f["sync"] = old["sync"].clone());
        assert!(matches!(Vault::open(&path, FIXTURE_PW, &NoWrap), Err(VaultError::Corrupt(_))));
        // The part removed (the manifest still names it).
        std::fs::write(&path, &good).unwrap();
        tamper(&dir, |f| {
            f.as_object_mut().unwrap().remove("sync");
            f["format"] = 1.into();
        });
        assert!(matches!(Vault::open(&path, FIXTURE_PW, &NoWrap), Err(VaultError::Corrupt(_))));
        // Its ciphertext changed.
        std::fs::write(&path, &good).unwrap();
        tamper(&dir, |f| {
            let ct = f["sync"]["ct"].as_str().unwrap().to_string();
            f["sync"]["ct"] = flip_b64(&ct).into();
        });
        assert!(matches!(Vault::open(&path, FIXTURE_PW, &NoWrap), Err(VaultError::Corrupt(_))));
        // A part added to a file whose manifest has none.
        let dir2 = TestDir::new("sync-add");
        let p2 = fixture(1, &dir2);
        tamper(&dir2, |f| f["sync"] = old["sync"].clone());
        assert!(matches!(Vault::open(&p2, FIXTURE_PW, &NoWrap), Err(VaultError::Corrupt(_))));
        std::fs::write(&path, &good).unwrap();
        assert_eq!(&*Vault::open(&path, FIXTURE_PW, &NoWrap).unwrap().sync_part().unwrap().state().unwrap(), b"new");
    }
}
