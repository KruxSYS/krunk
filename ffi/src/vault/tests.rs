use super::*;
use lb_core::recovery::Phrase;
use lb_core::vault::{NoWrap, VaultSync};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};

const PW: &str = "correct horse battery";
const FIXTURE_PW: &str = "fixture password";
/// Some time in 2027 (ms).
const T0: i64 = 1_800_000_000_000;
const MINUTE: i64 = 60_000;

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> TestDir {
        let p = std::env::temp_dir().join(format!("krunk-ffi-vault-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        TestDir(p)
    }
    /// The vault folder: not there until `create` makes it.
    fn dir(&self) -> PathBuf {
        self.0.join("krunk-vault")
    }
    fn file(&self) -> PathBuf {
        self.dir().join(VAULT_FILE)
    }
    fn state_file(&self) -> PathBuf {
        self.dir().join(STATE_FILE)
    }
    fn open(&self) -> Arc<KrunkVault> {
        KrunkVault::with_wrapper(self.dir(), Box::new(NoWrap), KdfParams::insecure_for_tests())
    }
    fn open_with(&self, wrapper: BoxedWrapper) -> Arc<KrunkVault> {
        KrunkVault::with_wrapper(self.dir(), wrapper, KdfParams::insecure_for_tests())
    }
    /// A vault file from elsewhere put in place.
    fn install(&self, source: &Path) {
        std::fs::create_dir_all(self.dir()).unwrap();
        std::fs::copy(source, self.file()).unwrap();
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct Switches {
    fail_protect: AtomicBool,
    fail_unprotect: AtomicBool,
}

/// A wrapper that really changes the bytes (XOR) and can be made to fail, as a key store that
/// lost its key does.
struct Flaky {
    name: &'static str,
    switches: Arc<Switches>,
}

impl Flaky {
    fn boxed(name: &'static str) -> (BoxedWrapper, Arc<Switches>) {
        let switches = Arc::new(Switches::default());
        (Box::new(Flaky { name, switches: switches.clone() }), switches)
    }
    fn sharing(name: &'static str, switches: &Arc<Switches>) -> BoxedWrapper {
        Box::new(Flaky { name, switches: switches.clone() })
    }
}

fn xor(data: &[u8]) -> Vec<u8> {
    data.iter().map(|b| b ^ 0x5a).collect()
}

impl KeyWrapper for Flaky {
    fn name(&self) -> &'static str {
        self.name
    }
    fn protect(&self, data: &[u8]) -> Result<Vec<u8>, String> {
        if self.switches.fail_protect.load(Ordering::SeqCst) {
            return Err("test key store: cannot protect".into());
        }
        Ok(xor(data))
    }
    fn unprotect(&self, data: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
        if self.switches.fail_unprotect.load(Ordering::SeqCst) {
            return Err("test key store: key gone".into());
        }
        Ok(Zeroizing::new(xor(data)))
    }
}

fn json(path: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn s(text: &str) -> String {
    text.to_string()
}

/// A secret as Kotlin sends it.
fn b(text: &str) -> Vec<u8> {
    text.as_bytes().to_vec()
}

fn add(v: &KrunkVault, url: &str, user: &str, password: &str, now: i64) -> String {
    v.save_login(s(url), s(user), b(password), now).unwrap()
}

fn users(matches: &[VaultMatch]) -> Vec<(&str, bool)> {
    matches.iter().map(|m| (m.username.as_str(), m.exact)).collect()
}

// ------------------------------------------------------------------------------ create, unlock, lock

#[test]
fn create_makes_an_unlocked_vault_and_never_replaces_one() {
    let dir = TestDir::new("create");
    let v = dir.open();
    assert_eq!(vault_min_password_len(), 8);
    assert_eq!(v.state(), VaultState::None);
    assert_eq!(v.summaries(), Err(VaultFfiError::NoVault));
    assert_eq!(v.unlock(b(PW), T0), Err(VaultFfiError::NoVault));
    assert_eq!(v.unlock_with_key(vec![0; 32]), Err(VaultFfiError::NoVault));
    assert!(!v.has_hint(s("https://bank.example/")));

    assert_eq!(v.create(b("7 chars"), T0), Err(VaultFfiError::WeakPassword));
    assert_eq!(v.state(), VaultState::None);
    assert!(!dir.file().exists());

    v.create(b("8 chars!"), T0).unwrap();
    assert_eq!(v.state(), VaultState::Unlocked);
    assert!(dir.file().is_file());
    assert_eq!(v.summaries().unwrap(), []);
    assert_eq!(json(&dir.file())["wrap"], "none");

    let before = std::fs::read(dir.file()).unwrap();
    assert_eq!(v.create(b("another password"), T0), Err(VaultFfiError::AlreadyExists));
    assert_eq!(v.create(b("short"), T0), Err(VaultFfiError::AlreadyExists));
    // Locked, or seen by a second object: the file is still never replaced.
    v.lock();
    assert_eq!(v.create(b("another password"), T0), Err(VaultFfiError::AlreadyExists));
    assert_eq!(dir.open().create(b("another password"), T0), Err(VaultFfiError::AlreadyExists));
    assert_eq!(std::fs::read(dir.file()).unwrap(), before);
}

#[test]
fn lock_drops_the_vault_and_every_entry_call_says_locked() {
    let dir = TestDir::new("lock");
    let v = dir.open();
    v.create(b(PW), T0).unwrap();
    let id = add(&v, "https://bank.example/login", "alice", "s3cret-one", T0);
    v.lock();
    assert_eq!(v.state(), VaultState::Locked);
    let locked = Err(VaultFfiError::Locked);
    assert_eq!(v.summaries(), locked);
    assert_eq!(v.search(s("bank")), Err(VaultFfiError::Locked));
    assert_eq!(v.entry(id.clone()), Err(VaultFfiError::Locked));
    assert_eq!(v.reveal(id.clone()), Err(VaultFfiError::Locked));
    assert_eq!(v.save_login(s("https://x.example/"), s("u"), b("p"), T0), Err(VaultFfiError::Locked));
    assert_eq!(v.upsert(Some(id.clone()), s("https://x.example/"), s("u"), None, None, T0), Err(VaultFfiError::Locked));
    assert_eq!(v.delete(id.clone()), Err(VaultFfiError::Locked));
    assert_eq!(v.matches_for(s("https://bank.example/")), Err(VaultFfiError::Locked));
    assert_eq!(v.for_http_auth(s("https://bank.example/")), Err(VaultFfiError::Locked));
    assert_eq!(v.secret_for_fill(id.clone(), s("https://bank.example/")), Err(VaultFfiError::Locked));
    assert_eq!(v.save_decision(s("https://bank.example/"), s("alice"), b("x")), Err(VaultFfiError::Locked));
    assert_eq!(v.unlock_key(), Err(VaultFfiError::Locked));
    assert_eq!(v.change_password(b(PW), b("new password 123")), Err(VaultFfiError::Locked));

    v.unlock(b(PW), T0).unwrap();
    assert_eq!(v.state(), VaultState::Unlocked);
    assert_eq!(v.reveal(id).unwrap(), b"s3cret-one");
    // A second object over the same folder starts locked and opens the same vault.
    let again = dir.open();
    assert_eq!(again.state(), VaultState::Locked);
    again.unlock(b(PW), T0).unwrap();
    assert_eq!(again.summaries().unwrap().len(), 1);
}

#[test]
fn a_wrong_password_is_refused_and_slows_the_next_attempt() {
    let dir = TestDir::new("rate");
    let v = dir.open();
    v.create(b(PW), T0).unwrap();
    v.lock();
    assert_eq!(v.retry_wait_ms(T0), 0);

    let delays = [1_000u64, 2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000];
    let mut now = T0;
    for (n, delay) in delays.into_iter().enumerate() {
        assert_eq!(v.unlock(b("wrong password"), now), Err(VaultFfiError::WrongPassword), "attempt {n}");
        assert_eq!(v.state(), VaultState::Locked);
        assert_eq!(v.retry_wait_ms(now), delay);
        // While the delay runs nothing is tried: not even the right password gets in, and the
        // refusal does not count as another failure.
        let early = now + i64::try_from(delay).unwrap() - 1;
        assert_eq!(v.unlock(b(PW), early), Err(VaultFfiError::RateLimited { wait_ms: 1 }));
        assert_eq!(v.retry_wait_ms(early), 1);
        if n == 2 {
            // Kept across a restart of the app.
            let restarted = dir.open();
            assert_eq!(restarted.retry_wait_ms(now), delay);
            assert_eq!(restarted.unlock(b(PW), early), Err(VaultFfiError::RateLimited { wait_ms: 1 }));
        }
        now += i64::try_from(delay).unwrap();
        assert_eq!(v.retry_wait_ms(now), 0);
    }
    // A clock set back does not shorten the wait.
    assert_eq!(v.unlock(b("wrong password"), now), Err(VaultFfiError::WrongPassword));
    assert_eq!(v.retry_wait_ms(now - 5 * MINUTE), 60_000);

    // The side file holds the count and nothing of the passwords tried.
    let state = std::fs::read_to_string(dir.state_file()).unwrap();
    assert_eq!(json(&dir.state_file())["rate"]["failures"], 9);
    assert!(!state.contains("wrong") && !state.contains("horse"));

    // Success resets it, also on disk.
    now += 60_000;
    v.unlock(b(PW), now).unwrap();
    assert_eq!(v.retry_wait_ms(now), 0);
    assert_eq!(json(&dir.state_file())["rate"]["failures"], 0);
    v.lock();
    assert_eq!(v.unlock(b("wrong password"), now), Err(VaultFfiError::WrongPassword));
    assert_eq!(dir.open().retry_wait_ms(now), 1_000);
}

#[test]
fn change_password_swaps_the_password_and_drops_the_biometric_blob() {
    let dir = TestDir::new("change");
    let v = dir.open();
    v.create(b(PW), T0).unwrap();
    let id = add(&v, "https://bank.example/", "alice", "s3cret-one", T0);
    assert_eq!(v.bio_blob(), None);
    v.set_bio_blob(Some(vec![0, 1, 2, 255])).unwrap();
    assert_eq!(v.bio_blob(), Some(vec![0, 1, 2, 255]));
    assert_eq!(dir.open().bio_blob(), Some(vec![0, 1, 2, 255]), "kept in state.json");

    let before = std::fs::read(dir.file()).unwrap();
    assert_eq!(v.change_password(b("not the password"), b("new password 123")), Err(VaultFfiError::WrongPassword));
    assert_eq!(v.change_password(b(PW), b("short")), Err(VaultFfiError::WeakPassword));
    assert_eq!(std::fs::read(dir.file()).unwrap(), before, "a refused change leaves the file alone");
    assert_eq!(v.bio_blob(), Some(vec![0, 1, 2, 255]), "and the blob");

    v.change_password(b(PW), b("new password 123")).unwrap();
    assert_eq!(v.state(), VaultState::Unlocked);
    assert_eq!(v.bio_blob(), None);
    assert_eq!(dir.open().bio_blob(), None);
    assert!(json(&dir.state_file()).get("bio").is_none());
    v.lock();
    assert_eq!(v.unlock(b(PW), T0), Err(VaultFfiError::WrongPassword));
    v.unlock(b("new password 123"), T0 + 1_000).unwrap();
    assert_eq!(v.reveal(id).unwrap(), b"s3cret-one");

    v.set_bio_blob(Some(vec![9])).unwrap();
    v.set_bio_blob(None).unwrap();
    assert_eq!(v.bio_blob(), None);
}

#[test]
fn the_unlock_key_opens_the_vault_until_the_password_changes() {
    let dir = TestDir::new("key");
    let v = dir.open();
    v.create(b(PW), T0).unwrap();
    let id = add(&v, "https://bank.example/", "alice", "s3cret-one", T0);
    let key = v.unlock_key().unwrap();
    assert_eq!(key.len(), 32);
    v.lock();

    let mut wrong = key.clone();
    wrong[31] ^= 0x80;
    assert_eq!(v.unlock_with_key(wrong), Err(VaultFfiError::WrongPassword));
    assert_eq!(v.unlock_with_key(key[..31].to_vec()), Err(VaultFfiError::WrongPassword));
    assert_eq!(v.unlock_with_key(Vec::new()), Err(VaultFfiError::WrongPassword));
    assert_eq!(v.state(), VaultState::Locked);
    assert_eq!(v.retry_wait_ms(T0), 0, "the key path is not rate limited (the key store gates it)");

    v.unlock_with_key(key.clone()).unwrap();
    assert_eq!(v.state(), VaultState::Unlocked);
    assert_eq!(v.reveal(id.clone()).unwrap(), b"s3cret-one");
    // A vault opened by key saves like any other.
    add(&v, "https://mail.example/", "bob", "s3cret-two", T0);
    assert_eq!(v.unlock_key().unwrap(), key);

    v.change_password(b(PW), b("new password 123")).unwrap();
    assert_ne!(v.unlock_key().unwrap(), key);
    v.lock();
    assert_eq!(v.unlock_with_key(key), Err(VaultFfiError::WrongPassword));
    v.unlock(b("new password 123"), T0).unwrap();
    assert_eq!(v.summaries().unwrap().len(), 2);
}

// ------------------------------------------------------------------------------ entries

#[test]
fn entries_are_listed_searched_edited_and_deleted() {
    let dir = TestDir::new("entries");
    let v = dir.open();
    v.create(b(PW), T0).unwrap();
    let alice = add(&v, "https://Bank.example/login?next=1", "Alice", "s3cret-one", T0 + 1);
    let bob = add(&v, "https://mail.example:8443/", "bob", "s3cret-two", T0 + 2);
    let carol = v
        .upsert(None, s("https://shop.example/"), s("carol@bank"), Some(b("pw-3")), Some(s("a note")), T0 + 3)
        .unwrap();

    let list = v.summaries().unwrap();
    assert_eq!(
        list,
        [
            VaultEntrySummary {
                id: alice.clone(),
                origin: s("https://bank.example"),
                username: s("Alice"),
                has_note: false,
                created: T0 + 1,
                updated: T0 + 1,
            },
            VaultEntrySummary {
                id: bob.clone(),
                origin: s("https://mail.example:8443"),
                username: s("bob"),
                has_note: false,
                created: T0 + 2,
                updated: T0 + 2,
            },
            VaultEntrySummary {
                id: carol.clone(),
                origin: s("https://shop.example"),
                username: s("carol@bank"),
                has_note: true,
                created: T0 + 3,
                updated: T0 + 3,
            },
        ]
    );
    let found = |q: &str| -> Vec<String> { v.search(s(q)).unwrap().into_iter().map(|e| e.username).collect() };
    assert_eq!(found(""), ["Alice", "bob", "carol@bank"]);
    assert_eq!(found("  "), ["Alice", "bob", "carol@bank"]);
    assert_eq!(found("BANK"), ["Alice", "carol@bank"], "origin or user name, any case");
    assert_eq!(found("alice"), ["Alice"]);
    assert_eq!(found("8443"), ["bob"]);
    assert_eq!(found("s3cret"), Vec::<String>::new(), "passwords are not searched");
    assert_eq!(found("a note"), Vec::<String>::new(), "nor notes");

    // The detail has the note and no password; reveal has the password.
    let detail = v.entry(carol.clone()).unwrap();
    assert_eq!(
        (detail.origin.as_str(), detail.username.as_str(), detail.note.as_str()),
        ("https://shop.example", "carol@bank", "a note")
    );
    assert_eq!(v.reveal(carol.clone()).unwrap(), b"pw-3");
    assert_eq!(v.entry(s("no-such-id")), Err(VaultFfiError::NotFound));
    assert_eq!(v.reveal(s("no-such-id")), Err(VaultFfiError::NotFound));

    // The same origin and user name again: the same entry with a new password.
    assert_eq!(add(&v, "https://bank.example/other", "Alice", "changed-one", T0 + 10), alice);
    assert_eq!(v.reveal(alice.clone()).unwrap(), b"changed-one");
    assert_eq!(v.summaries().unwrap()[0].updated, T0 + 10);
    assert_eq!(v.summaries().unwrap()[0].created, T0 + 1);

    // Edit: nulls keep the password and the note.
    assert_eq!(
        v.upsert(Some(carol.clone()), s("https://shop.example/"), s("carol"), None, None, T0 + 11).unwrap(),
        carol
    );
    assert_eq!(v.reveal(carol.clone()).unwrap(), b"pw-3");
    assert_eq!(v.entry(carol.clone()).unwrap().note, "a note");
    v.upsert(
        Some(carol.clone()),
        s("https://shop.example/"),
        s("carol"),
        Some(b("pw-4")),
        Some(String::new()),
        T0 + 12,
    )
    .unwrap();
    assert_eq!(v.reveal(carol.clone()).unwrap(), b"pw-4");
    assert!(!v.summaries().unwrap()[2].has_note);

    // Refused input.
    assert!(matches!(
        v.upsert(None, s("https://new.example/"), s("u"), None, None, T0),
        Err(VaultFfiError::InvalidEntry { .. })
    ));
    assert!(matches!(v.save_login(s("about:blank"), s("u"), b("p"), T0), Err(VaultFfiError::InvalidEntry { .. })));
    assert!(matches!(
        v.save_login(s("https://new.example/"), s("u"), Vec::new(), T0),
        Err(VaultFfiError::InvalidEntry { .. })
    ));
    assert_eq!(
        v.upsert(Some(s("no-such-id")), s("https://new.example/"), s("u"), None, None, T0),
        Err(VaultFfiError::NotFound)
    );

    v.delete(bob.clone()).unwrap();
    assert_eq!(v.delete(bob), Err(VaultFfiError::NotFound));
    assert_eq!(found(""), ["Alice", "carol"]);

    // All of it is on disk, sealed.
    let text = std::fs::read_to_string(dir.file()).unwrap();
    for plain in ["changed-one", "pw-4", "Alice", "carol", "bank.example"] {
        assert!(!text.contains(plain), "{plain} in the vault file");
    }
    v.lock();
    v.unlock(b(PW), T0).unwrap();
    assert_eq!(found(""), ["Alice", "carol"]);
    assert_eq!(v.reveal(alice).unwrap(), b"changed-one");
}

#[test]
fn logins_are_offered_and_filled_only_where_they_belong() {
    let dir = TestDir::new("match");
    let v = dir.open();
    v.create(b(PW), T0).unwrap();
    let alice = add(&v, "https://example.com/", "alice", "pw-alice", T0);
    let bob = add(&v, "https://accounts.example.com/", "bob", "pw-bob", T0);
    let carl = add(&v, "http://plain.example/", "carl", "pw-carl", T0);
    let dora = add(&v, "https://example.com:8443/", "dora", "pw-dora", T0);
    let offered = |url: &str| v.matches_for(s(url)).unwrap();

    // The page's own origin.
    assert_eq!(users(&offered("https://example.com/login?x=1")), [("alice", true)]);
    assert_eq!(offered("https://example.com/")[0].id, alice);
    assert_eq!(offered("https://example.com/")[0].origin, "https://example.com");
    // A subdomain with its own login gets only that one, not the whole domain's.
    assert_eq!(users(&offered("https://accounts.example.com/")), [("bob", true)]);
    // A subdomain without one: the same registrable domain's, https only, marked as not exact.
    assert_eq!(users(&offered("https://shop.example.com/")), [("alice", false), ("bob", false), ("dora", false)]);
    // An https login is never offered to an http page, whatever the host.
    assert_eq!(offered("http://example.com/"), []);
    assert_eq!(offered("http://shop.example.com/"), []);
    // An http login: its exact origin only; not its subdomains, not the https site.
    assert_eq!(users(&offered("http://plain.example/form")), [("carl", true)]);
    assert_eq!(offered("http://sub.plain.example/"), []);
    assert_eq!(offered("https://plain.example/"), []);
    assert_eq!(offered("http://plain.example:8080/"), []);
    // Look-alikes and pages without an origin.
    assert_eq!(offered("https://example.com.evil.example/"), []);
    assert_eq!(offered("https://notexample.com/"), []);
    assert_eq!(offered("about:blank"), []);
    assert_eq!(offered("not a url"), []);

    // The fill checks the page again, by the entry's own origin.
    let fill = |id: &String, page: &str| v.secret_for_fill(id.clone(), s(page));
    assert_eq!(
        fill(&alice, "https://example.com/login"),
        Ok(VaultSecret { username: s("alice"), password: s("pw-alice") })
    );
    assert_eq!(fill(&alice, "https://shop.example.com/").unwrap().password, "pw-alice");
    assert_eq!(fill(&alice, "http://example.com/"), Err(VaultFfiError::NotAllowed));
    assert_eq!(fill(&alice, "https://example.com.evil.example/"), Err(VaultFfiError::NotAllowed));
    assert_eq!(fill(&alice, "https://other.example/"), Err(VaultFfiError::NotAllowed));
    assert_eq!(fill(&alice, "about:blank"), Err(VaultFfiError::NotAllowed));
    assert_eq!(fill(&alice, ""), Err(VaultFfiError::NotAllowed));
    assert_eq!(fill(&carl, "http://plain.example/"), Ok(VaultSecret { username: s("carl"), password: s("pw-carl") }));
    assert_eq!(fill(&carl, "https://plain.example/"), Err(VaultFfiError::NotAllowed));
    assert_eq!(fill(&carl, "http://sub.plain.example/"), Err(VaultFfiError::NotAllowed));
    assert_eq!(fill(&bob, "https://accounts.example.com/").unwrap().username, "bob");
    assert_eq!(fill(&s("no-such-id"), "https://example.com/"), Err(VaultFfiError::NotFound));

    // HTTP sign-in: the exact origin only, never the registrable domain.
    let auth = |url: &str| v.for_http_auth(s(url)).unwrap();
    assert_eq!(users(&auth("https://example.com/protected")), [("alice", true)]);
    assert_eq!(users(&auth("https://example.com:8443/")), [("dora", true)]);
    assert_eq!(auth("https://example.com:8443/")[0].id, dora);
    assert_eq!(auth("https://shop.example.com/"), []);
    assert_eq!(auth("http://example.com/"), []);
    assert_eq!(users(&auth("http://plain.example/")), [("carl", true)]);
    assert_eq!(auth("nonsense"), []);
}

#[test]
fn save_decision_is_new_update_or_unchanged() {
    let dir = TestDir::new("decision");
    let v = dir.open();
    v.create(b(PW), T0).unwrap();
    let alice = add(&v, "https://example.com/", "alice", "pw-alice", T0);
    let decide = |url: &str, user: &str, pw: &str| v.save_decision(s(url), s(user), b(pw)).unwrap();
    assert_eq!(decide("https://example.com/login", "alice", "pw-alice"), SaveDecision::Unchanged);
    assert_eq!(decide("https://example.com/login", "alice", "pw-new"), SaveDecision::Update { id: alice });
    assert_eq!(decide("https://example.com/login", "bob", "pw-alice"), SaveDecision::New);
    assert_eq!(decide("https://example.com/login", "Alice", "pw-alice"), SaveDecision::New, "user names are exact");
    // Another origin is another login, also within the same domain.
    assert_eq!(decide("https://shop.example.com/", "alice", "pw-alice"), SaveDecision::New);
    assert_eq!(decide("http://example.com/", "alice", "pw-alice"), SaveDecision::New);
    // Asking changes nothing.
    assert_eq!(v.summaries().unwrap().len(), 1);
}

// ------------------------------------------------------------------------------ hints, lock timer

#[test]
fn hints_say_which_sites_have_logins_while_locked() {
    let dir = TestDir::new("hints");
    let (wrapper, switches) = Flaky::boxed("xor-test");
    let v = dir.open_with(wrapper);
    v.create(b(PW), T0).unwrap();
    let alice = add(&v, "https://bank.example/login", "alice", "pw-alice", T0);
    add(&v, "http://plain.example/", "carl", "pw-carl", T0);

    let check = |v: &KrunkVault, bank: bool| {
        assert_eq!(v.has_hint(s("https://bank.example/account")), bank);
        assert_eq!(v.has_hint(s("https://login.bank.example/")), bank, "same registrable domain, https");
        assert!(!v.has_hint(s("http://bank.example/")));
        assert!(v.has_hint(s("http://plain.example/x")));
        assert!(!v.has_hint(s("http://sub.plain.example/")));
        assert!(!v.has_hint(s("https://plain.example/")));
        assert!(!v.has_hint(s("https://other.example/")));
        assert!(!v.has_hint(s("about:blank")));
    };
    check(&v, true);
    v.lock();
    assert_eq!(v.state(), VaultState::Locked);
    check(&v, true);
    // After a restart, still locked.
    let restarted = dir.open_with(Flaky::sharing("xor-test", &switches));
    assert_eq!(restarted.state(), VaultState::Locked);
    check(&restarted, true);

    // The side file names no site, no user and no key in the clear.
    let state = std::fs::read_to_string(dir.state_file()).unwrap();
    for plain in ["bank", "plain.example", "alice", "carl"] {
        assert!(!state.contains(plain), "{plain} in state.json");
    }
    let parsed = json(&dir.state_file());
    assert_eq!(parsed["hintTags"].as_array().unwrap().len(), 3, "two origins and one https domain");
    assert!(parsed["hintKey"].is_string());

    // Every change rewrites the tags.
    v.unlock(b(PW), T0).unwrap();
    v.delete(alice).unwrap();
    v.lock();
    check(&v, false);
    v.unlock(b(PW), T0).unwrap();
    v.upsert(None, s("https://bank.example/"), s("alice"), Some(b("pw")), None, T0).unwrap();
    v.lock();
    check(&v, true);

    // The device key fails: no hints, and no error.
    switches.fail_unprotect.store(true, Ordering::SeqCst);
    let keyless = dir.open_with(Flaky::sharing("xor-test", &switches));
    assert!(!keyless.has_hint(s("https://bank.example/account")));
    assert!(!keyless.has_hint(s("http://plain.example/x")));
    switches.fail_unprotect.store(false, Ordering::SeqCst);

    // No side file (deleted, or damaged): no hints until the next unlock writes them again.
    std::fs::write(dir.state_file(), b"{ not json").unwrap();
    let fresh = dir.open_with(Flaky::sharing("xor-test", &switches));
    assert!(!fresh.has_hint(s("https://bank.example/account")));
    fresh.unlock(b(PW), T0).unwrap();
    fresh.lock();
    check(&fresh, true);
}

#[test]
fn the_inactivity_lock_counts_from_the_last_use() {
    let dir = TestDir::new("autolock");
    let v = dir.open();
    assert!(!v.autolock_due(T0 + 99 * MINUTE, 15), "no vault: nothing to lock");
    v.create(b(PW), T0).unwrap();
    assert!(!v.autolock_due(T0 + 15 * MINUTE - 1, 15));
    assert!(v.autolock_due(T0 + 15 * MINUTE, 15));
    assert!(v.autolock_due(T0 + MINUTE, 0), "0 counts as one minute");
    assert_eq!(v.state(), VaultState::Unlocked, "the caller locks");

    v.touch(T0 + 10 * MINUTE);
    assert!(!v.autolock_due(T0 + 24 * MINUTE, 15));
    assert!(v.autolock_due(T0 + 25 * MINUTE, 15));
    // A call that carries a time is a use at that time.
    add(&v, "https://bank.example/", "alice", "pw", T0 + 20 * MINUTE);
    assert!(!v.autolock_due(T0 + 34 * MINUTE, 15));
    assert!(v.autolock_due(T0 + 35 * MINUTE, 15));
    // What the engine asks by itself (logins for a page, "is this login new?") is not a use.
    v.matches_for(s("https://bank.example/")).unwrap();
    v.for_http_auth(s("https://bank.example/")).unwrap();
    v.save_decision(s("https://bank.example/"), s("alice"), b("pw")).unwrap();
    assert!(v.autolock_due(T0 + 35 * MINUTE, 15), "still due: nobody used the vault");
    v.touch(T0 + 20 * MINUTE);
    // One without a time (a listing) is a use by the time of the next check.
    v.summaries().unwrap();
    assert!(!v.autolock_due(T0 + 36 * MINUTE, 15));
    assert!(!v.autolock_due(T0 + 50 * MINUTE, 15));
    assert!(v.autolock_due(T0 + 51 * MINUTE, 15));

    v.lock();
    assert!(!v.autolock_due(T0 + 99 * MINUTE, 15), "locked already");
    v.unlock(b(PW), T0 + 100 * MINUTE).unwrap();
    assert!(!v.autolock_due(T0 + 114 * MINUTE, 15));
    assert!(v.autolock_due(T0 + 115 * MINUTE, 15));
}

// ------------------------------------------------------------------------------ the device key

#[test]
fn a_lost_device_key_is_key_lost_and_the_file_stays_as_it_is() {
    let dir = TestDir::new("keylost");
    let (wrapper, switches) = Flaky::boxed("xor-test");
    let v = dir.open_with(wrapper);
    v.create(b(PW), T0).unwrap();
    let id = add(&v, "https://bank.example/", "alice", "s3cret-one", T0);
    let key = v.unlock_key().unwrap();
    v.lock();
    let before = std::fs::read(dir.file()).unwrap();

    switches.fail_unprotect.store(true, Ordering::SeqCst);
    let lost = VaultFfiError::KeyLost { detail: s("test key store: key gone") };
    assert_eq!(v.unlock(b(PW), T0), Err(lost.clone()));
    assert_eq!(v.unlock_with_key(key), Err(lost));
    assert_eq!(v.state(), VaultState::Locked);
    assert_eq!(std::fs::read(dir.file()).unwrap(), before, "byte for byte");
    assert_eq!(v.retry_wait_ms(T0), 0, "not a wrong password");
    // The password is still checked first, so a typo is told apart from a lost key.
    assert_eq!(v.unlock(b("wrong password"), T0), Err(VaultFfiError::WrongPassword));
    assert_eq!(std::fs::read(dir.file()).unwrap(), before);

    // A vault file written under another wrapper (a file from Windows, say) is the same case.
    let other = dir.open();
    assert!(matches!(other.unlock(b(PW), T0 + 5_000), Err(VaultFfiError::KeyLost { .. })));
    assert_eq!(std::fs::read(dir.file()).unwrap(), before);

    // The key store works again: so does the vault.
    switches.fail_unprotect.store(false, Ordering::SeqCst);
    v.unlock(b(PW), T0 + 5_000).unwrap();
    assert_eq!(v.reveal(id).unwrap(), b"s3cret-one");

    // 0.39.0: a save writes the wrapped vault key as it was read (it is remade only when the keys
    // change), so a key store that can't protect right now doesn't stop a save.
    switches.fail_protect.store(true, Ordering::SeqCst);
    let new = v.save_login(s("https://new.example/"), s("u"), b("p"), T0).unwrap();
    switches.fail_protect.store(false, Ordering::SeqCst);
    v.lock();
    v.unlock(b(PW), T0 + 10_000).unwrap();
    assert_eq!(v.reveal(new).unwrap(), b"p");
}

#[test]
fn a_key_store_that_cannot_protect_leaves_no_vault_behind() {
    let dir = TestDir::new("create-fails");
    let (wrapper, switches) = Flaky::boxed("xor-test");
    switches.fail_protect.store(true, Ordering::SeqCst);
    let v = dir.open_with(wrapper);
    assert_eq!(v.create(b(PW), T0), Err(VaultFfiError::KeyLost { detail: s("test key store: cannot protect") }));
    assert_eq!(v.state(), VaultState::None);
    assert!(!dir.file().exists());
    let left: Vec<_> =
        std::fs::read_dir(dir.dir()).map(|d| d.flatten().map(|e| e.file_name()).collect()).unwrap_or_default();
    assert!(left.is_empty(), "left behind: {left:?}");
    assert_eq!(v.summaries(), Err(VaultFfiError::NoVault));

    switches.fail_protect.store(false, Ordering::SeqCst);
    v.create(b(PW), T0).unwrap();
    assert_eq!(v.state(), VaultState::Unlocked);
    assert_eq!(json(&dir.file())["wrap"], "xor-test");
}

#[test]
fn erase_removes_the_vault_and_its_side_file() {
    let dir = TestDir::new("destroy");
    let v = dir.open();
    v.erase().unwrap();
    assert_eq!(v.state(), VaultState::None);

    v.create(b(PW), T0).unwrap();
    add(&v, "https://bank.example/", "alice", "s3cret-one", T0);
    v.set_bio_blob(Some(vec![1, 2, 3])).unwrap();
    v.lock();
    assert_eq!(v.unlock(b("wrong password"), T0), Err(VaultFfiError::WrongPassword));
    assert!(dir.file().exists() && dir.state_file().exists());

    // Locked (the key-lost screen never has the vault open) or unlocked: gone either way.
    v.erase().unwrap();
    assert_eq!(v.state(), VaultState::None);
    assert!(!dir.file().exists() && !dir.state_file().exists());
    assert_eq!(v.bio_blob(), None);
    assert_eq!(v.retry_wait_ms(T0), 0);
    assert!(!v.has_hint(s("https://bank.example/")));
    assert_eq!(v.summaries(), Err(VaultFfiError::NoVault));

    // A new vault starts empty.
    v.create(b("another password"), T0).unwrap();
    assert_eq!(v.summaries().unwrap(), []);
    v.erase().unwrap();
    assert_eq!(v.state(), VaultState::None);
    assert_eq!(v.summaries(), Err(VaultFfiError::NoVault));
}

/// A wrapper that presses "Lock now" while an unlock is at work (the wrapper is called in the
/// middle of it, outside the object's lock).
struct LocksMeanwhile(Mutex<Option<Arc<KrunkVault>>>);

impl KeyWrapper for LocksMeanwhile {
    fn name(&self) -> &'static str {
        "none"
    }
    fn protect(&self, data: &[u8]) -> Result<Vec<u8>, String> {
        Ok(data.to_vec())
    }
    fn unprotect(&self, data: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
        if let Some(v) = self.0.lock().unwrap().as_ref() {
            assert_eq!(v.state(), VaultState::Locked, "state() answers during an unlock");
            v.lock();
        }
        Ok(Zeroizing::new(data.to_vec()))
    }
}

#[test]
fn a_lock_during_an_unlock_wins() {
    let dir = TestDir::new("lock-race");
    let first = dir.open();
    first.create(b(PW), T0).unwrap();
    let key = first.unlock_key().unwrap();
    drop(first);

    let wrapper = Arc::new(LocksMeanwhile(Mutex::new(None)));
    struct Shared(Arc<LocksMeanwhile>);
    impl KeyWrapper for Shared {
        fn name(&self) -> &'static str {
            self.0.name()
        }
        fn protect(&self, data: &[u8]) -> Result<Vec<u8>, String> {
            self.0.protect(data)
        }
        fn unprotect(&self, data: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
            self.0.unprotect(data)
        }
    }
    let v = dir.open_with(Box::new(Shared(wrapper.clone())));
    v.unlock(b(PW), T0).unwrap();
    assert_eq!(v.state(), VaultState::Unlocked);
    v.lock();

    *wrapper.0.lock().unwrap() = Some(v.clone());
    assert_eq!(v.unlock(b(PW), T0), Err(VaultFfiError::Locked));
    assert_eq!(v.state(), VaultState::Locked);
    assert_eq!(v.unlock_with_key(key), Err(VaultFfiError::Locked));
    assert_eq!(v.state(), VaultState::Locked);
    assert_eq!(v.retry_wait_ms(T0), 0, "the password was right");
    // (The wrapper and the vault hold each other: undone so both are freed.)
    *wrapper.0.lock().unwrap() = None;
    v.unlock(b(PW), T0).unwrap();
    assert_eq!(v.state(), VaultState::Unlocked);
}

// ------------------------------------------------------------------------------ the exported path

/// What Kotlin's Keystore wrapper is to the library: an implementation of the exported trait.
#[derive(Default)]
struct ForeignXor {
    missing: AtomicBool,
    throws: AtomicBool,
}

impl VaultKeyWrapper for ForeignXor {
    fn protect(&self, data: Vec<u8>) -> Result<Vec<u8>, WrapError> {
        Ok(xor(&data))
    }
    fn unprotect(&self, data: Vec<u8>) -> Result<Vec<u8>, WrapError> {
        if self.throws.load(Ordering::SeqCst) {
            // What UniFFI makes of an exception the Kotlin side did not declare.
            return Err(uniffi::UnexpectedUniFFICallbackError::new("java.lang.IllegalStateException").into());
        }
        if self.missing.load(Ordering::SeqCst) {
            return Err(WrapError::KeyMissing { detail: s("alias krunk.vault.wrap.v1") });
        }
        Ok(xor(&data))
    }
}

#[test]
fn the_exported_constructor_wraps_with_the_foreign_key_wrapper() {
    let dir = TestDir::new("foreign");
    let wrapper = Arc::new(ForeignXor::default());
    let v = KrunkVault::new(dir.dir().to_string_lossy().into_owned(), wrapper.clone());
    assert_eq!(v.state(), VaultState::None);
    v.create(b(PW), T0).unwrap();
    let id = add(&v, "https://bank.example/", "alice", "s3cret-one", T0);

    // The real cost and the Android wrapper name are in the file.
    let file = json(&dir.file());
    assert_eq!(file["wrap"], "android-keystore");
    assert_eq!(file["format"], 1);
    assert_eq!(
        (file["kdf"]["m_kib"].as_u64(), file["kdf"]["t"].as_u64(), file["kdf"]["p"].as_u64()),
        (Some(65_536), Some(3), Some(1))
    );
    // What the wrapper returned is what is stored: the core's own wrapper reads it back.
    v.lock();
    let core_view =
        Vault::open(&dir.file(), PW, &Flaky { name: "android-keystore", switches: Arc::default() }).unwrap();
    assert_eq!(core_view.entries()[0].password.reveal().unwrap().as_str(), "s3cret-one");
    assert!(matches!(Vault::open(&dir.file(), PW, &NoWrap), Err(VaultError::Wrap(_))), "not without the device key");
    drop(core_view);

    assert!(v.has_hint(s("https://bank.example/")));
    wrapper.missing.store(true, Ordering::SeqCst);
    assert_eq!(
        v.unlock(b(PW), T0),
        Err(VaultFfiError::KeyLost { detail: s("device key missing: alias krunk.vault.wrap.v1") })
    );
    wrapper.throws.store(true, Ordering::SeqCst);
    assert_eq!(
        v.unlock(b(PW), T0),
        Err(VaultFfiError::KeyUnavailable { detail: s("device key failed: java.lang.IllegalStateException") })
    );
    wrapper.throws.store(false, Ordering::SeqCst);
    wrapper.missing.store(false, Ordering::SeqCst);
    v.unlock(b(PW), T0).unwrap();
    assert_eq!(v.reveal(id).unwrap(), b"s3cret-one");
}

#[test]
fn nothing_secret_is_printed_or_kept_in_the_side_file() {
    let dir = TestDir::new("secrets");
    let v = dir.open();
    v.create(b(PW), T0).unwrap();
    let id =
        v.upsert(None, s("https://bank.example/"), s("alice"), Some(b("s3cret-one")), Some(s("pin 4711")), T0).unwrap();
    v.set_bio_blob(Some(b"opaque".to_vec())).unwrap();
    let secret = v.secret_for_fill(id.clone(), s("https://bank.example/")).unwrap();
    let printed = format!("{secret:?} {:?} {v:?}", v.entry(id).unwrap());
    assert!(printed.contains("alice") && printed.contains("<redacted>"));
    for plain in ["s3cret-one", "pin 4711", PW] {
        assert!(!printed.contains(plain), "{plain} printed");
    }
    assert!(!format!("{}", VaultFfiError::RateLimited { wait_ms: 1_500 }).is_empty());
    let state = std::fs::read_to_string(dir.state_file()).unwrap();
    for plain in ["s3cret-one", "pin 4711", PW, "alice", "bank.example"] {
        assert!(!state.contains(plain), "{plain} in state.json");
    }
    let keys: BTreeSet<String> = json(&dir.state_file()).as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["bio", "hintKey", "hintTags", "rate"].map(String::from).into());
}

// ------------------------------------------------------------------------------ file formats

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/fixtures/vault")
}

/// The recovery phrase of the frozen fixtures.
fn fixture_phrase() -> Phrase {
    Phrase::from_entropy([7; 32])
}

/// Writes a fixture, but never over one that is there (the committed ones are frozen, and the
/// platform ones get replaced by files made on the platforms) unless `KRUNK_REGEN_FIXTURES=1`.
fn write_fixture(from: &Path, to: &Path) {
    assert!(
        !to.exists() || std::env::var("KRUNK_REGEN_FIXTURES").as_deref() == Ok("1"),
        "{} exists; set KRUNK_REGEN_FIXTURES=1 to replace it",
        to.display()
    );
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    std::fs::copy(from, to).unwrap();
}

/// One-off: `vault-format4.json` = the frozen format-3 fixture plus a sync part.
///   cargo test -p krunk_ffi -- --ignored generate_the_format_4_fixture
#[test]
#[ignore = "writes a committed fixture"]
fn generate_the_format_4_fixture() {
    let dir = TestDir::new("gen-f4");
    dir.install(&fixtures().join("vault-format3.json"));
    let mut v = Vault::open(&dir.file(), FIXTURE_PW, &NoWrap).unwrap();
    let part = VaultSync::new(b"fixture sync state", vec![s("0123456789abcdef0123456789abcdef")]).unwrap();
    v.set_sync_part(Some(part), &NoWrap).unwrap();
    drop(v);
    assert_eq!(json(&dir.file())["format"], 4);
    write_fixture(&dir.file(), &fixtures().join("vault-format4.json"));
}

#[test]
fn vaults_of_formats_2_3_and_4_keep_everything_this_app_does_not_show() {
    for format in [2u64, 3, 4] {
        let dir = TestDir::new(&format!("format{format}"));
        let source = fixtures().join(format!("vault-format{format}.json"));
        dir.install(&source);
        assert_eq!(json(&dir.file())["format"], format);

        // What the core sees before: the reference.
        let (card, recovery, sync, alice) = {
            let v = Vault::open(&dir.file(), FIXTURE_PW, &NoWrap).unwrap();
            assert_eq!(v.cards().len(), 1, "format {format}");
            assert_eq!(v.recovery_created().is_some(), format >= 3);
            assert_eq!(v.sync_part().is_some(), format >= 4);
            let alice = v.entries().iter().find(|e| e.username == "alice").unwrap().id.clone();
            (v.cards()[0].clone(), v.recovery_created(), v.sync_part().cloned(), alice)
        };

        // Through the Android object: add a login, edit one, lock.
        let v = dir.open();
        assert_eq!(v.state(), VaultState::Locked);
        v.unlock(b(FIXTURE_PW), T0).unwrap();
        assert_eq!(v.reveal(alice.clone()).unwrap(), b"s3cret-one");
        let carol = add(&v, "https://new.example/", "carol", "s3cret-three", T0 + 1);
        let edited = v
            .upsert(
                Some(alice.clone()),
                s("https://bank.example/"),
                s("alice"),
                Some(b("changed-one")),
                Some(s("edited on Android")),
                T0 + 2,
            )
            .unwrap();
        assert_eq!(edited, alice);
        v.lock();
        assert_eq!(json(&dir.file())["format"], format, "the format number stays");
        assert_eq!(json(&dir.file())["wrap"], "none");

        // What the core sees after.
        let after = Vault::open(&dir.file(), FIXTURE_PW, &NoWrap).unwrap();
        let logins: BTreeSet<(String, String)> =
            after.entries().iter().map(|e| (e.username.clone(), e.password.reveal().unwrap().to_string())).collect();
        let want: BTreeSet<(String, String)> =
            [("alice", "changed-one"), ("bob", "s3cret-two"), ("carol", "s3cret-three")]
                .iter()
                .map(|(u, p)| (u.to_string(), p.to_string()))
                .collect();
        assert_eq!(logins, want);
        assert_eq!(after.entry(&alice).unwrap().note.reveal().unwrap().as_str(), "edited on Android");
        let kept = &after.cards()[0];
        assert_eq!(after.cards().len(), 1);
        assert_eq!(
            (
                &kept.id,
                kept.number.reveal().unwrap().as_str(),
                kept.exp_month,
                kept.exp_year,
                &kept.name,
                &kept.nickname,
                kept.address.reveal().unwrap().as_str(),
                kept.created,
                kept.updated
            ),
            (
                &card.id,
                card.number.reveal().unwrap().as_str(),
                card.exp_month,
                card.exp_year,
                &card.name,
                &card.nickname,
                card.address.reveal().unwrap().as_str(),
                card.created,
                card.updated
            ),
            "format {format}: the card"
        );
        assert_eq!(after.recovery_created(), recovery, "format {format}: the recovery slot");
        match (after.sync_part(), &sync) {
            (None, None) => {}
            (Some(now), Some(before)) => {
                assert_eq!(*now.state().unwrap(), *before.state().unwrap(), "the sync state");
                // The two entries changed here are queued for sync's next push, after what was
                // queued already: that is the core's rule for a vault that syncs.
                let mut queue = before.dirty.clone();
                queue.extend([carol.clone(), alice.clone()]);
                assert_eq!(now.dirty, queue);
            }
            _ => panic!("format {format}: the sync part came or went"),
        }
        drop(after);

        if format >= 3 {
            // The phrase still recovers the vault (on a copy: recovery rewrites the file).
            let copy = TestDir::new(&format!("format{format}-recover"));
            copy.install(&dir.file());
            let wrong = Phrase::from_entropy([8; 32]);
            assert_eq!(
                Vault::recover(&copy.file(), &wrong, "recovered password", &NoWrap).unwrap_err(),
                VaultError::WrongPhrase
            );
            let recovered = Vault::recover(&copy.file(), &fixture_phrase(), "recovered password", &NoWrap).unwrap();
            assert_eq!(recovered.entries().len(), 3);
            assert_eq!(recovered.cards().len(), 1);
            assert_eq!(recovered.recovery_created(), recovery);
            assert_eq!(
                recovered.sync_part().map(|p| p.state().unwrap().to_vec()),
                sync.as_ref().map(|p| p.state().unwrap().to_vec())
            );
            drop(recovered);
            assert_eq!(json(&copy.file())["format"], format);
            let reopened = copy.open();
            reopened.unlock(b("recovered password"), T0).unwrap();
            assert_eq!(reopened.reveal(alice.clone()).unwrap(), b"changed-one");
        }
    }
}

// ------------------------------------------------------------------------------ platform files

const PLATFORM_LOGINS: [(&str, &str, &str); 2] =
    [("https://bank.example", "alice", "s3cret-one"), ("https://mail.example:8443", "bob", "s3cret-two")];

fn platform(name: &str) -> PathBuf {
    fixtures().join("platform").join(name)
}

/// One-off: the STAND-INS for the platform files, made by the core on Linux (see the README in
/// the fixture folder). The real ones come from a Windows VM and from the Android emulator.
///   cargo test -p krunk_ffi -- --ignored generate_the_platform_stand_ins
#[test]
#[ignore = "writes committed fixtures"]
fn generate_the_platform_stand_ins() {
    for (name, order, base) in [
        ("vault-windows-inner.json", [0, 1], 1_794_000_000_000i64),
        ("vault-android-inner.json", [1, 0], 1_794_100_000_000),
    ] {
        let dir = TestDir::new(&format!("gen-{name}"));
        std::fs::create_dir_all(dir.dir()).unwrap();
        // The cost both apps use for a new vault.
        let mut v = Vault::create(&dir.file(), FIXTURE_PW, KdfParams::default(), &NoWrap).unwrap();
        for (n, i) in order.into_iter().enumerate() {
            let (origin, user, password) = PLATFORM_LOGINS[i];
            v.save_login(origin, user, Zeroizing::new(s(password)), base + 1_000 * i64::try_from(n).unwrap(), &NoWrap)
                .unwrap();
        }
        drop(v);
        write_fixture(&dir.file(), &platform(name));
    }
}

/// The logins of the vault file `name`, opened through the Android object without a device
/// wrap. Ids, times and the order of the entries are the file's own business.
fn platform_logins(name: &str) -> BTreeSet<(String, String, String)> {
    let dir = TestDir::new(&format!("platform-{name}"));
    dir.install(&platform(name));
    let v = dir.open();
    v.unlock(b(FIXTURE_PW), T0).unwrap();
    let logins = v
        .summaries()
        .unwrap()
        .into_iter()
        .map(|e| {
            let password = String::from_utf8(v.reveal(e.id).unwrap()).unwrap();
            (e.origin, e.username, password)
        })
        .collect();
    v.lock();
    assert_eq!(std::fs::read(dir.file()).unwrap(), std::fs::read(platform(name)).unwrap(), "reading changes nothing");
    logins
}

#[test]
fn vaults_written_on_windows_and_on_android_hold_the_same_logins() {
    let expected: BTreeSet<(String, String, String)> =
        PLATFORM_LOGINS.iter().map(|(o, u, p)| (s(o), s(u), s(p))).collect();
    assert_eq!(platform_logins("vault-windows-inner.json"), expected, "Windows");
    assert_eq!(platform_logins("vault-android-inner.json"), expected, "Android");
}

#[test]
fn platform_vaults_as_written_do_not_open_off_their_machine() {
    for (written, inner) in [
        ("vault-windows-dpapi.json", "vault-windows-inner.json"),
        ("vault-android-keystore.json", "vault-android-inner.json"),
    ] {
        if !platform(written).exists() {
            // Not made yet (see the README): nothing to check for this platform.
            eprintln!("skipped: {written} is not in the fixture folder");
            continue;
        }
        let (as_written, twin) = (json(&platform(written)), json(&platform(inner)));
        let wrap = as_written["wrap"].as_str().unwrap().to_string();
        assert_ne!(wrap, "none", "{written}");
        assert_eq!(twin["wrap"], "none", "{inner}");
        // Only the platform wrap differs: everything sealed under the password and the vault key
        // is the same text in both files.
        for part in ["format", "kdf", "check", "manifest", "entries"] {
            assert_eq!(as_written[part], twin[part], "{written}: {part}");
        }
        assert_ne!(as_written["vaultKey"], twin["vaultKey"], "{written}");

        let dir = TestDir::new(&format!("platform-{written}"));
        dir.install(&platform(written));
        // This machine's wrapper of that name cannot unwrap another machine's blob.
        let (wrapper, switches) = Flaky::boxed(Box::leak(wrap.into_boxed_str()));
        switches.fail_unprotect.store(true, Ordering::SeqCst);
        let v = dir.open_with(wrapper);
        assert_eq!(v.state(), VaultState::Locked);
        assert!(matches!(v.unlock(b(FIXTURE_PW), T0), Err(VaultFfiError::KeyLost { .. })), "{written}");
        assert_eq!(v.state(), VaultState::Locked);
        // Nor does a build with another wrapper (or none).
        assert!(matches!(dir.open().unlock(b(FIXTURE_PW), T0), Err(VaultFfiError::KeyLost { .. })), "{written}");
        assert_eq!(
            std::fs::read(dir.file()).unwrap(),
            std::fs::read(platform(written)).unwrap(),
            "{written}: untouched"
        );
    }
}

/// A key store in the three states Kotlin can report.
struct ForeignFailing(Mutex<Option<WrapError>>);

impl VaultKeyWrapper for ForeignFailing {
    fn protect(&self, data: Vec<u8>) -> Result<Vec<u8>, WrapError> {
        Ok(xor(&data))
    }
    fn unprotect(&self, data: Vec<u8>) -> Result<Vec<u8>, WrapError> {
        match self.0.lock().unwrap().clone() {
            Some(e) => Err(e),
            None => Ok(xor(&data)),
        }
    }
}

#[test]
fn a_key_store_that_only_failed_is_not_a_lost_key() {
    let dir = TestDir::new("key-unavailable");
    let wrapper = Arc::new(ForeignFailing(Mutex::new(None)));
    let v = KrunkVault::new(dir.dir().to_string_lossy().into_owned(), wrapper.clone());
    v.create(b(PW), T0).unwrap();
    v.lock();
    let before = std::fs::read(dir.file()).unwrap();

    // The key store did not answer: nothing is known about the key. Not "key lost".
    *wrapper.0.lock().unwrap() = Some(WrapError::Failed { detail: s("KeyStoreException") });
    assert!(matches!(v.unlock(b(PW), T0), Err(VaultFfiError::KeyUnavailable { .. })));
    // The key store says the key is gone or dead: key lost.
    *wrapper.0.lock().unwrap() = Some(WrapError::KeyMissing { detail: s("no key") });
    assert!(matches!(v.unlock(b(PW), T0), Err(VaultFfiError::KeyLost { .. })));
    *wrapper.0.lock().unwrap() = Some(WrapError::KeyInvalidated { detail: s("invalidated") });
    assert!(matches!(v.unlock(b(PW), T0), Err(VaultFfiError::KeyLost { .. })));
    assert_eq!(std::fs::read(dir.file()).unwrap(), before, "the file is never touched");
    assert_eq!(v.retry_wait_ms(T0), 0, "none of them counts as a wrong password");
    // It works again: so does the vault.
    *wrapper.0.lock().unwrap() = None;
    v.unlock(b(PW), T0).unwrap();
}

#[test]
fn a_clock_that_was_ahead_does_not_hold_the_vault_shut() {
    let dir = TestDir::new("clock-back");
    let v = dir.open();
    v.create(b(PW), T0).unwrap();
    v.lock();
    // One wrong password while the clock is a day ahead.
    let ahead = T0 + 86_400_000;
    assert_eq!(v.unlock(b("wrong password"), ahead), Err(VaultFfiError::WrongPassword));
    // The clock is put right: the one-second delay is served from now, not for a day.
    assert!(matches!(v.unlock(b(PW), T0), Err(VaultFfiError::RateLimited { wait_ms }) if wait_ms <= 1_000));
    v.unlock(b(PW), T0 + 1_000).unwrap();
}

#[test]
fn an_unlock_of_an_open_vault_keeps_the_open_one() {
    let dir = TestDir::new("unlock-open");
    let v = dir.open();
    v.create(b(PW), T0).unwrap();
    let id = add(&v, "https://bank.example/", "alice", "s3cret-one", T0);
    v.unlock(b(PW), T0).unwrap();
    assert_eq!(v.state(), VaultState::Unlocked);
    assert_eq!(v.reveal(id).unwrap(), b"s3cret-one");
}

/// 0.19.1: passwords are UTF-8 bytes. Bytes that are not text are refused by every call that takes
/// one; nothing is changed, counted as an attempt or said about them.
#[test]
fn a_password_that_is_not_utf8_is_refused_everywhere() {
    let bad = || b"s3cret-\xff\xfe".to_vec();
    let refused = |e: VaultFfiError| {
        assert_eq!(e, VaultFfiError::NotText);
        for text in [e.to_string(), format!("{e:?}")] {
            assert!(!text.contains("s3cret") && !text.contains("255"), "{text}");
        }
    };
    let dir = TestDir::new("not-utf8");
    let v = dir.open();
    refused(v.create(bad(), T0).unwrap_err());
    assert_eq!(v.state(), VaultState::None, "no vault was made");
    v.create(b(PW), T0).unwrap();
    let id = add(&v, "https://bank.example/", "alice", "s3cret-one", T0);
    let before = std::fs::read(dir.file()).unwrap();

    refused(v.save_login(s("https://bank.example/"), s("alice"), bad(), T0).unwrap_err());
    refused(v.upsert(Some(id.clone()), s("https://bank.example/"), s("x"), Some(bad()), None, T0).unwrap_err());
    refused(v.save_decision(s("https://bank.example/"), s("alice"), bad()).unwrap_err());
    refused(v.change_password(bad(), b("another password")).unwrap_err());
    refused(v.change_password(b(PW), bad()).unwrap_err());
    assert_eq!(std::fs::read(dir.file()).unwrap(), before, "the file is untouched");
    assert_eq!(v.reveal(id).unwrap(), b"s3cret-one");

    v.lock();
    refused(v.unlock(bad(), T0).unwrap_err());
    assert_eq!(v.state(), VaultState::Locked);
    assert_eq!(v.retry_wait_ms(T0), 0, "not a wrong password");
    v.unlock(b(PW), T0).unwrap();
}

/// Characters outside ASCII cross the boundary as they are, both ways.
#[test]
fn passwords_of_any_script_survive_the_boundary() {
    let dir = TestDir::new("utf8");
    let v = dir.open();
    let master = "Zugfahrt-über-Köln 🚆";
    v.create(b(master), T0).unwrap();
    let pw = "пароль\"\\\n\u{0} 密码 🔑";
    let id = add(&v, "https://bank.example/", "alice", pw, T0);
    v.lock();
    v.unlock(b(master), T0).unwrap();
    assert_eq!(v.reveal(id.clone()).unwrap(), pw.as_bytes());
    assert_eq!(v.save_decision(s("https://bank.example/"), s("alice"), b(pw)).unwrap(), SaveDecision::Unchanged);
    assert_eq!(v.secret_for_fill(id, s("https://bank.example/login")).unwrap().password, pw);
}

// ------------------------------------------------------- the vault password for sync (0.19.1)

/// The memory key is one per process, and the sealed values of tests running beside this one hold
/// it: runs the test `name` again in a process of its own. `true` in there.
pub(crate) fn alone(name: &str) -> bool {
    if std::env::var_os("KRUNK_TEST_ALONE").is_some() {
        // The guard the app uses.
        crate::memguard::install();
        return true;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--test-threads=1"])
        .env("KRUNK_TEST_ALONE", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("1 passed"), "{name}: {text}");
    false
}

#[test]
fn the_password_waits_for_sync_only_while_the_vault_is_open_with_it() {
    let dir = TestDir::new("for-sync");
    let v = dir.open();
    assert_eq!(v.waiting_for_sync(), None);
    v.create(b(PW), T0).unwrap();
    let (first, changed) = v.waiting_for_sync().unwrap();
    assert!(!changed, "made, not changed");

    // Open already: that password was not checked, so sync must not get it.
    v.unlock(b("whatever it is"), T0).unwrap();
    assert_eq!(v.take_for_sync(first).unwrap().as_str(), PW);

    v.lock();
    assert_eq!(v.unlock(b("wrong password"), T0), Err(VaultFfiError::WrongPassword));
    assert_eq!(v.waiting_for_sync(), None, "a wrong password is not kept");
    v.unlock(b(PW), T0 + 5_000).unwrap();
    let key = v.unlock_key().unwrap();
    assert!(v.waiting_for_sync().is_some_and(|(id, changed)| id != first && !changed));

    v.lock();
    v.unlock_with_key(key).unwrap();
    assert_eq!(v.waiting_for_sync(), None, "the fingerprint brings no password");

    assert_eq!(v.change_password(b("wrong password"), b("another password")), Err(VaultFfiError::WrongPassword));
    assert_eq!(v.waiting_for_sync(), None);
    v.change_password(b(PW), b("another password")).unwrap();
    let (id, changed) = v.waiting_for_sync().unwrap();
    assert!(changed);
    assert_eq!(v.take_for_sync(id).unwrap().as_str(), "another password");
    v.erase().unwrap();
    assert_eq!(v.waiting_for_sync(), None);
}

#[test]
fn sync_gets_the_password_once() {
    let dir = TestDir::new("for-sync-once");
    let v = dir.open();
    v.create(b(PW), T0).unwrap();
    let (old, _) = v.waiting_for_sync().unwrap();
    assert_eq!(v.take_for_sync(old).unwrap().as_str(), PW);
    assert!(v.take_for_sync(old).is_none(), "taken");
    assert_eq!(v.waiting_for_sync(), None);

    // A call that still works with the older one neither gets nor ends the newer one.
    v.change_password(b(PW), b("another password")).unwrap();
    assert!(v.take_for_sync(old).is_none());
    for how in [ForSync::Done, ForSync::NextUnlock, ForSync::NextRun] {
        v.end_for_sync(old, how);
    }
    let (new, changed) = v.waiting_for_sync().unwrap();
    assert!(changed);
    v.end_for_sync(new, ForSync::NextRun);
    assert_eq!(v.waiting_for_sync(), Some((new, true)), "no connection: it waits");
    v.end_for_sync(new, ForSync::Done);
    assert_eq!(v.waiting_for_sync(), None);
    assert!(v.take_for_sync(new).is_none());
}

#[test]
fn a_lock_drops_the_waiting_password_and_remembers_a_change() {
    let dir = TestDir::new("for-sync-lock");
    let v = dir.open();
    v.create(b(PW), T0).unwrap();
    let (id, _) = v.waiting_for_sync().unwrap();
    v.lock();
    assert_eq!(v.waiting_for_sync(), None);
    assert!(v.take_for_sync(id).is_none(), "gone with the lock");
    v.unlock(b(PW), T0).unwrap();
    assert!(!v.waiting_for_sync().unwrap().1);

    // Changed, and locked before sync heard of it: the next unlock passes it on as a change,
    // until sync is through with it.
    v.change_password(b(PW), b("another password")).unwrap();
    v.lock();
    v.unlock(b("another password"), T0).unwrap();
    let (id, changed) = v.waiting_for_sync().unwrap();
    assert!(changed);
    v.end_for_sync(id, ForSync::NextUnlock);
    assert_eq!(v.waiting_for_sync(), None);
    v.lock();
    v.unlock(b("another password"), T0).unwrap();
    let (id, changed) = v.waiting_for_sync().unwrap();
    assert!(changed, "a failed call doesn't make it an old password");
    v.end_for_sync(id, ForSync::Done);
    v.lock();
    v.unlock(b("another password"), T0).unwrap();
    assert!(!v.waiting_for_sync().unwrap().1, "told");
}

#[test]
fn a_waiting_password_does_not_hold_the_memory_key_at_a_lock() {
    if !alone("vault::tests::a_waiting_password_does_not_hold_the_memory_key_at_a_lock") {
        return;
    }
    let dir = TestDir::new("for-sync-key");
    let v = dir.open();
    v.create(b(PW), T0).unwrap();
    add(&v, "https://bank.example/", "alice", "s3cret-one", T0);
    assert!(v.waiting_for_sync().is_some());
    assert!(lb_core::memseal::live_count() > 1);
    v.lock();
    assert_eq!(lb_core::memseal::live_count(), 0, "nothing sealed outlives the lock");
    assert!(!v.key_due(), "the key was renewed at the lock");

    // Something else holds a sealed value when the lock comes (sync's copy of the logins): the
    // key follows as soon as that is gone.
    v.unlock(b(PW), T0).unwrap();
    let held = lb_core::memseal::SecretString::new("sync's copy").unwrap();
    v.lock();
    assert!(v.key_due());
    v.renew_memory_key();
    assert!(v.key_due(), "still held");
    drop(held);
    v.renew_memory_key();
    assert!(!v.key_due());
    v.unlock(b(PW), T0).unwrap();
    let id = v.summaries().unwrap()[0].id.clone();
    assert_eq!(v.reveal(id).unwrap(), b"s3cret-one");

    // A change sync never heard of: past the lock there is no password for it, sealed or not, only
    // the fact that there was a change. The next unlock brings the password again.
    v.change_password(b(PW), b("another password")).unwrap();
    assert!(v.waiting_for_sync().unwrap().1);
    v.lock();
    assert_eq!(lb_core::memseal::live_count(), 0, "no password is kept for the change");
    assert_eq!(v.waiting_for_sync(), None);
    v.unlock(b("another password"), T0).unwrap();
    assert!(v.waiting_for_sync().unwrap().1, "still a change");
}
