//! HTTPS-First (0.35.0): a plain `http://` address to a public site is tried over `https://`
//! first, and the tab falls back to `http://` when the site has no working HTTPS.
//!
//! [`HttpsFirst`] is the decision for one tab's navigation, a pure state machine the host
//! feeds with what the engine reports (the navigation starting, a redirect, the first
//! response, a failure, a certificate error, the 2.2 s timer, the commit). It answers with
//! what to do: go to the `https://` address instead, fall back to the `http://` one, remember
//! the host as an exception, or nothing.
//!
//! Which navigations are upgraded:
//! - `http://` addresses to a public host ([`urlclean::is_public_host`]) on the default port,
//!   when the `httpsFirst` setting is on;
//! - addresses typed without a scheme, which the address bar opens over `https://`
//!   ([`urlclean::input_to_url`]): they always get the fallback, also with the setting off;
//! - never with HTTPS-only mode on (it keeps its own stricter rewrite and interstitial), never
//!   local names and addresses, Krunk's pages or hosts with an exception.
//!
//! When the upgrade fails (a TLS, connection or other network error, a certificate error, a
//! redirect back to `http://` on the same host, or no answer within 2.2 s), the tab goes to the
//! `http://` address once. A server that has started answering over HTTPS is never
//! downgraded; an unknown host, a sign-in prompt or a cancelled load leave the error page.
//!
//! Exceptions: a host that needed the fallback (its `http://` page loaded) is not upgraded
//! again for the rest of the session; a fallback in a later session makes it permanent. The
//! store keeps them in `https_first_exceptions` (never synced) and clearing cookies or site
//! data wipes them.

use crate::storage::{now_ms, DbResult, Store};
use crate::urlclean::{self, LoadFailure};
use rusqlite::{params, OptionalExtension};
use std::collections::HashSet;
use url::Url;

/// The upgrade falls back when no answer started within this time of the navigation's start.
pub const FALLBACK_DELAY_MS: i64 = 2_200;

/// The exceptions table. Run idempotently by the store functions below until the schema
/// migrations create it.
pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS https_first_exceptions(host TEXT PRIMARY KEY, permanent INTEGER NOT NULL DEFAULT 0, last_session TEXT NOT NULL DEFAULT '', fallbacks INTEGER NOT NULL DEFAULT 0, ts INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;";

/// Where one tab's navigation is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum State {
    /// No upgrade in progress (also: the navigation was not eligible).
    #[default]
    Idle,
    /// The navigation goes to `https` instead of `http`. `started`: the `https://` navigation
    /// itself has begun (after a rewrite the cancelled `http://` one may still report);
    /// `response_started`: the server started answering over HTTPS.
    Upgrading { http: String, https: String, started: bool, response_started: bool },
    /// The upgrade failed; the tab is on its way to `http`.
    FallingBack { http: String },
    /// Decided: the page stays where it is.
    Settled,
}

/// What the engine reported about the tab's navigation.
#[derive(Debug, Clone, Copy)]
pub enum Input<'a> {
    /// A top-level navigation (not a redirect) starts at `url`. `schemeless_typed`: the user
    /// typed it without a scheme and the address bar made it `https://`.
    Start {
        url: &'a str,
        schemeless_typed: bool,
        https_first_enabled: bool,
        https_only: bool,
        /// Hosts with an exception (this session's and the permanent ones).
        exceptions: &'a HashSet<String>,
    },
    /// The main-frame response over HTTPS arrived.
    ResponseStarted,
    /// The server redirected the top-level navigation to `to`.
    Redirect { to: &'a str },
    /// The top-level load failed.
    Failed(LoadFailure),
    /// The engine refused the certificate of the top-level navigation.
    CertError,
    /// [`FALLBACK_DELAY_MS`] passed since the navigation started.
    Timer,
    /// The tab loaded `url` successfully.
    Committed { url: &'a str },
}

/// What the host should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// Cancel this navigation and go to this `https://` address instead.
    Rewrite(String),
    /// Go to this `http://` address (it must not be upgraded again: the state machine knows
    /// it when its `Start` arrives).
    FallBack(String),
    /// The `http://` page loaded after a fallback: remember this host
    /// ([`Store::record_https_first_fallback`]).
    RecordException(String),
    Nothing,
}

/// HTTPS-First for one tab.
#[derive(Debug, Clone, Default)]
pub struct HttpsFirst {
    state: State,
}

/// The `(http, https, host)` forms of `url` if it may be upgraded: an `http://` address (or,
/// `schemeless`, the `https://` one the address bar made) to a public host. Explicit
/// non-default ports of `http://` addresses are left alone (a server on its own port speaks
/// one protocol there).
fn upgrade_of(url: &str, schemeless: bool) -> Option<(String, String, String)> {
    if crate::blocker::is_internal(url) {
        return None;
    }
    let u = Url::parse(url).ok()?;
    let want = if schemeless { "https" } else { "http" };
    if u.scheme() != want || !u.host().is_some_and(|h| urlclean::is_public_host(&h)) {
        return None;
    }
    if !schemeless && u.port().is_some() {
        return None;
    }
    let host = u.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let mut other = u.clone();
    other.set_scheme(if schemeless { "http" } else { "https" }).ok()?;
    let (http, https) = if schemeless { (other.into(), u.into()) } else { (u.into(), other.into()) };
    Some((http, https, host))
}

/// The lower-case host of `url` without a final dot.
fn host(url: &str) -> Option<String> {
    urlclean::host_of(url).map(|h| h.trim_end_matches('.').to_string())
}

/// Same registrable domain (`www.example.com` and `example.com`).
fn same_site(a: &str, b: &str) -> bool {
    matches!((crate::protection::host_site(a), crate::protection::host_site(b)), (Some(x), Some(y)) if x == y)
}

fn same_host(a: &str, b: &str) -> bool {
    matches!((host(a), host(b)), (Some(x), Some(y)) if x == y)
}

impl Input<'_> {
    /// The input's kind, for the log (no address).
    pub fn kind(&self) -> &'static str {
        match self {
            Input::Start { .. } => "start",
            Input::ResponseStarted => "response",
            Input::Redirect { .. } => "redirect",
            Input::Failed(_) => "failed",
            Input::CertError => "cert-error",
            Input::Timer => "timer",
            Input::Committed { .. } => "committed",
        }
    }
}

impl State {
    /// The state's name, for the log.
    pub fn name(&self) -> &'static str {
        match self {
            State::Idle => "idle",
            State::Upgrading { .. } => "upgrading",
            State::FallingBack { .. } => "falling-back",
            State::Settled => "settled",
        }
    }
}

impl HttpsFirst {
    pub fn state(&self) -> &State {
        &self.state
    }

    /// An upgrade is under way (the host runs the timer then).
    pub fn is_upgrading(&self) -> bool {
        matches!(self.state, State::Upgrading { .. })
    }

    /// The host of the navigation being upgraded or falling back (for the log).
    pub fn host(&self) -> Option<String> {
        match &self.state {
            State::Upgrading { http, .. } | State::FallingBack { http } => host(http),
            _ => None,
        }
    }

    /// Forgets the navigation (the tab stopped loading, say).
    pub fn reset(&mut self) {
        self.state = State::Idle;
    }

    fn fall_back(&mut self, http: String) -> Output {
        self.state = State::FallingBack { http: http.clone() };
        Output::FallBack(http)
    }

    pub fn step(&mut self, input: Input<'_>) -> Output {
        match input {
            Input::Start { url, schemeless_typed, https_first_enabled, https_only, exceptions } => {
                // Our own navigations arriving: the upgrade we asked for, then the fallback.
                match &mut self.state {
                    State::Upgrading { https, started, .. }
                        if !*started && url.starts_with("https://") && same_host(url, https) =>
                    {
                        *started = true;
                        return Output::Nothing;
                    }
                    State::FallingBack { http } if url.starts_with("http://") && same_host(url, http) => {
                        return Output::Nothing;
                    }
                    _ => {}
                }
                self.state = State::Idle;
                if https_only {
                    return Output::Nothing;
                }
                let Some((http, https, host)) = upgrade_of(url, schemeless_typed) else { return Output::Nothing };
                if exceptions.contains(&host) {
                    self.state = State::Settled;
                    // Typed without a scheme: straight to the address that works.
                    return if schemeless_typed { Output::FallBack(http) } else { Output::Nothing };
                }
                if schemeless_typed {
                    self.state = State::Upgrading { http, https, started: true, response_started: false };
                    Output::Nothing
                } else if https_first_enabled {
                    self.state =
                        State::Upgrading { http, https: https.clone(), started: false, response_started: false };
                    Output::Rewrite(https)
                } else {
                    Output::Nothing
                }
            }
            Input::ResponseStarted => {
                if let State::Upgrading { response_started, .. } = &mut self.state {
                    *response_started = true;
                }
                Output::Nothing
            }
            Input::Redirect { to } => match &mut self.state {
                State::Upgrading { http, https, started, .. } => {
                    *started = true;
                    if to.starts_with("http://") && same_host(to, https) {
                        // Sent back to http: upgrading that again would loop.
                        let http = http.clone();
                        self.fall_back(http)
                    } else if to.starts_with("https://") {
                        Output::Nothing
                    } else {
                        // Elsewhere over plain HTTP (or another scheme): not ours to decide.
                        self.state = State::Settled;
                        Output::Nothing
                    }
                }
                State::FallingBack { http } => {
                    // The http site sends us to its https: a slow but working HTTPS site.
                    if to.starts_with("https://") && same_host(to, http) {
                        self.state = State::Settled;
                    }
                    Output::Nothing
                }
                _ => Output::Nothing,
            },
            Input::Failed(failure) => match &self.state {
                // (Before it started: the cancelled http navigation reporting.)
                State::Upgrading { http, started: true, response_started, .. } => match failure {
                    LoadFailure::Cancelled => Output::Nothing,
                    LoadFailure::HostNotFound | LoadFailure::AuthRequired => {
                        self.state = State::Settled;
                        Output::Nothing
                    }
                    LoadFailure::Tls | LoadFailure::Connection | LoadFailure::Other => {
                        if *response_started {
                            self.state = State::Settled;
                            Output::Nothing
                        } else {
                            let http = http.clone();
                            self.fall_back(http)
                        }
                    }
                },
                _ => Output::Nothing,
            },
            Input::CertError | Input::Timer => match &self.state {
                State::Upgrading { http, response_started: false, .. } => {
                    let http = http.clone();
                    self.fall_back(http)
                }
                _ => Output::Nothing,
            },
            // Only a commit on the site being upgraded counts: when the host switches to the
            // fallback, the engine reports the stopped https load as finished, with the tab's
            // previous page (a new tab page, another site) as what is committed (found on the VM,
            // 0.35.0: that settled the fallback and the exception was never recorded).
            Input::Committed { url } => match &self.state {
                State::Upgrading { started: true, https, .. } => {
                    if same_site(url, https) {
                        self.state = State::Settled;
                    }
                    Output::Nothing
                }
                // While falling back only the http page counts. An https "commit" here is the
                // stopped upgrade being reported (the engine names the typed https address as
                // the tab's; found on the VM, 0.35.0); the site sending us on to its https is
                // the Redirect input above.
                State::FallingBack { http } if url.starts_with("http://") && same_site(url, http) => {
                    let h = host(http);
                    self.state = State::Settled;
                    h.map_or(Output::Nothing, Output::RecordException)
                }
                State::FallingBack { .. } => Output::Nothing,
                _ => Output::Nothing,
            },
        }
    }
}

/// A random id for this run of the browser (exceptions remember the session they were made in).
pub fn new_session_id() -> String {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        // Not secret, only different per run.
        b[..8].copy_from_slice(&now_ms().to_le_bytes());
        b[8..12].copy_from_slice(&std::process::id().to_le_bytes());
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl Store {
    fn https_first_table(&self) -> DbResult<()> {
        self.conn.execute_batch(SCHEMA)
    }

    /// The tab fell back to `http://` on `host` in session `session_id`. The first fallback
    /// makes a session exception (kept in memory by the host, stored with `permanent` 0); one
    /// in a later session makes it permanent. Returns whether it is permanent now.
    pub fn record_https_first_fallback(&self, host: &str, session_id: &str) -> DbResult<bool> {
        self.https_first_table()?;
        let row: Option<(bool, String)> = self
            .conn
            .query_row("SELECT permanent, last_session FROM https_first_exceptions WHERE host = ?1", [host], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let permanent = row.is_some_and(|(p, last)| p || last != session_id);
        self.conn.execute(
            "INSERT INTO https_first_exceptions(host, permanent, last_session, fallbacks, ts)
             VALUES (?1, ?2, ?3, 1, ?4)
             ON CONFLICT(host) DO UPDATE SET
                permanent = excluded.permanent, last_session = excluded.last_session,
                fallbacks = fallbacks + 1, ts = excluded.ts",
            params![host, permanent, session_id, now_ms()],
        )?;
        Ok(permanent)
    }

    /// The hosts that are never upgraded (loaded at startup).
    pub fn permanent_https_first_exceptions(&self) -> DbResult<Vec<String>> {
        self.https_first_table()?;
        let mut st = self.conn.prepare("SELECT host FROM https_first_exceptions WHERE permanent != 0 ORDER BY host")?;
        let rows = st.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
        Ok(rows)
    }

    /// Forgets every exception (clearing cookies or site data).
    pub fn clear_https_first_exceptions(&self) -> DbResult<()> {
        self.https_first_table()?;
        self.conn.execute("DELETE FROM https_first_exceptions", [])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start<'a>(url: &'a str, ex: &'a HashSet<String>) -> Input<'a> {
        Input::Start { url, schemeless_typed: false, https_first_enabled: true, https_only: false, exceptions: ex }
    }

    fn typed<'a>(url: &'a str, ex: &'a HashSet<String>) -> Input<'a> {
        Input::Start { url, schemeless_typed: true, https_first_enabled: false, https_only: false, exceptions: ex }
    }

    /// A machine whose upgrade of http://example.com/a has started.
    fn upgrading() -> HttpsFirst {
        let ex = HashSet::new();
        let mut m = HttpsFirst::default();
        assert_eq!(m.step(start("http://example.com/a", &ex)), Output::Rewrite("https://example.com/a".into()));
        assert_eq!(m.step(start("https://example.com/a", &ex)), Output::Nothing);
        assert_eq!(
            m.state(),
            &State::Upgrading {
                http: "http://example.com/a".into(),
                https: "https://example.com/a".into(),
                started: true,
                response_started: false,
            }
        );
        m
    }

    const FB: &str = "http://example.com/a";

    fn falling_back() -> HttpsFirst {
        let mut m = upgrading();
        assert_eq!(m.step(Input::Timer), Output::FallBack(FB.into()));
        m
    }

    #[test]
    fn upgrades_public_http_and_settles_on_commit() {
        let mut m = upgrading();
        assert!(m.is_upgrading());
        assert_eq!(m.host().as_deref(), Some("example.com"));
        assert_eq!(m.step(Input::ResponseStarted), Output::Nothing);
        assert_eq!(m.step(Input::Committed { url: "https://example.com/a" }), Output::Nothing);
        assert_eq!(m.state(), &State::Settled);
        // Later inputs of that navigation change nothing.
        for i in [Input::Timer, Input::CertError, Input::Failed(LoadFailure::Connection), Input::ResponseStarted] {
            assert_eq!(m.step(i), Output::Nothing);
            assert_eq!(m.state(), &State::Settled);
        }
        // Port 80 is the default one: upgraded too.
        let ex = HashSet::new();
        let mut m = HttpsFirst::default();
        assert_eq!(m.step(start("http://example.com:80/", &ex)), Output::Rewrite("https://example.com/".into()));
    }

    #[test]
    fn exempt_and_ineligible_navigations() {
        let ex = HashSet::new();
        for url in [
            "http://localhost/",
            "http://localhost:8080/",
            "http://app.localhost/",
            "http://printer.local/",
            "http://nas.lan/",
            "http://svc.internal/",
            "http://router.home.arpa/",
            "http://intranet/",
            "http://site.test/",
            "http://10.1.2.3/",
            "http://172.20.0.1/",
            "http://192.168.0.10/",
            "http://127.0.0.1/",
            "http://169.254.0.1/",
            "http://[::1]/",
            "http://[fd12::1]/",
            "http://[fe80::1]/",
            "http://example.com:8080/",
            "https://example.com/",
            "https://krunk.invalid/settings.html",
            "https://shell.krunk.invalid/shell.html",
            "about:blank",
            "file:///C:/a.html",
            "ftp://example.com/",
            "data:text/html,hi",
        ] {
            let mut m = HttpsFirst::default();
            assert_eq!(m.step(start(url, &ex)), Output::Nothing, "{url}");
            assert_eq!(m.state(), &State::Idle, "{url}");
        }
        // Public IP addresses are upgraded.
        let mut m = HttpsFirst::default();
        assert_eq!(m.step(start("http://8.8.8.8/", &ex)), Output::Rewrite("https://8.8.8.8/".into()));
    }

    #[test]
    fn setting_off_leaves_http_links_but_not_typed_addresses() {
        let ex = HashSet::new();
        let mut m = HttpsFirst::default();
        let off = Input::Start {
            url: "http://example.com/",
            schemeless_typed: false,
            https_first_enabled: false,
            https_only: false,
            exceptions: &ex,
        };
        assert_eq!(m.step(off), Output::Nothing);
        assert_eq!(m.state(), &State::Idle);
        // Typed `example.com` (opened as https) gets the fallback with the setting off.
        assert_eq!(m.step(typed("https://example.com/", &ex)), Output::Nothing);
        assert_eq!(
            m.state(),
            &State::Upgrading {
                http: "http://example.com/".into(),
                https: "https://example.com/".into(),
                started: true,
                response_started: false,
            }
        );
        assert_eq!(m.step(Input::Failed(LoadFailure::Connection)), Output::FallBack("http://example.com/".into()));
        // Typed with a port: the same port over http.
        let mut m = HttpsFirst::default();
        m.step(typed("https://example.com:8443/x", &ex));
        assert_eq!(m.step(Input::Timer), Output::FallBack("http://example.com:8443/x".into()));
        // Typed local names are never https in the first place.
        let mut m = HttpsFirst::default();
        assert_eq!(m.step(typed("http://nas.lan/", &ex)), Output::Nothing);
        assert_eq!(m.state(), &State::Idle);
    }

    #[test]
    fn https_only_takes_precedence() {
        let ex = HashSet::new();
        for schemeless in [false, true] {
            let url = if schemeless { "https://example.com/" } else { "http://example.com/" };
            let mut m = upgrading();
            let i = Input::Start {
                url,
                schemeless_typed: schemeless,
                https_first_enabled: true,
                https_only: true,
                exceptions: &ex,
            };
            // A new navigation (not the upgrade arriving: a different host).
            let i2 = Input::Start {
                url: "http://other.org/",
                schemeless_typed: false,
                https_first_enabled: true,
                https_only: true,
                exceptions: &ex,
            };
            assert_eq!(m.step(i2), Output::Nothing);
            assert_eq!(m.state(), &State::Idle);
            assert_eq!(m.step(i), Output::Nothing);
            assert_eq!(m.state(), &State::Idle);
            assert_eq!(m.step(Input::Timer), Output::Nothing);
            assert_eq!(m.step(Input::CertError), Output::Nothing);
        }
    }

    #[test]
    fn exceptions_skip_the_upgrade() {
        let ex: HashSet<String> = ["example.com".to_string()].into();
        let mut m = HttpsFirst::default();
        assert_eq!(m.step(start("http://example.com/a", &ex)), Output::Nothing);
        assert_eq!(m.state(), &State::Settled);
        // Typed: straight to http.
        assert_eq!(m.step(typed("https://example.com/", &ex)), Output::FallBack("http://example.com/".into()));
        assert_eq!(m.state(), &State::Settled);
        // That http navigation arriving is not upgraded either.
        assert_eq!(m.step(start("http://example.com/", &ex)), Output::Nothing);
        // Only that host.
        assert_eq!(m.step(start("http://www.example.com/", &ex)), Output::Rewrite("https://www.example.com/".into()));
    }

    #[test]
    fn failures_while_upgrading() {
        for f in [LoadFailure::Tls, LoadFailure::Connection, LoadFailure::Other] {
            let mut m = upgrading();
            assert_eq!(m.step(Input::Failed(f)), Output::FallBack(FB.into()), "{f:?}");
            assert_eq!(m.state(), &State::FallingBack { http: FB.into() });
            // Only once.
            assert_eq!(m.step(Input::Failed(f)), Output::Nothing);
            assert_eq!(m.step(Input::Timer), Output::Nothing);
        }
        for f in [LoadFailure::HostNotFound, LoadFailure::AuthRequired] {
            let mut m = upgrading();
            assert_eq!(m.step(Input::Failed(f)), Output::Nothing, "{f:?}");
            assert_eq!(m.state(), &State::Settled);
            assert_eq!(m.step(Input::Timer), Output::Nothing);
        }
        // Cancelled: the error page (or the user's stop) stands; nothing changes.
        let mut m = upgrading();
        assert_eq!(m.step(Input::Failed(LoadFailure::Cancelled)), Output::Nothing);
        assert!(m.is_upgrading());
    }

    #[test]
    fn the_cancelled_http_navigation_reporting_is_ignored() {
        let ex = HashSet::new();
        let mut m = HttpsFirst::default();
        m.step(start("http://example.com/a", &ex));
        for i in [
            Input::Failed(LoadFailure::Cancelled),
            Input::Failed(LoadFailure::Connection),
            Input::Failed(LoadFailure::HostNotFound),
            Input::Committed { url: "https://previous.example/" },
        ] {
            assert_eq!(m.step(i), Output::Nothing);
            assert!(matches!(m.state(), State::Upgrading { started: false, .. }));
        }
        // The timer still applies.
        assert_eq!(m.step(Input::Timer), Output::FallBack(FB.into()));
    }

    #[test]
    fn a_server_that_answered_is_never_downgraded() {
        let mut m = upgrading();
        m.step(Input::ResponseStarted);
        assert_eq!(m.step(Input::Timer), Output::Nothing);
        assert_eq!(m.step(Input::CertError), Output::Nothing);
        assert!(m.is_upgrading());
        assert_eq!(m.step(Input::Failed(LoadFailure::Connection)), Output::Nothing);
        assert_eq!(m.state(), &State::Settled);
    }

    #[test]
    fn timer_and_certificate_errors() {
        let mut m = upgrading();
        assert_eq!(m.step(Input::Timer), Output::FallBack(FB.into()));
        let mut m = upgrading();
        assert_eq!(m.step(Input::CertError), Output::FallBack(FB.into()));
        // Not upgrading: nothing.
        let mut m = HttpsFirst::default();
        assert_eq!(m.step(Input::Timer), Output::Nothing);
        assert_eq!(m.step(Input::CertError), Output::Nothing);
        assert_eq!(m.step(Input::ResponseStarted), Output::Nothing);
        assert_eq!(m.state(), &State::Idle);
    }

    #[test]
    fn redirects_while_upgrading() {
        // Back to http on the same host: a downgrade loop.
        let mut m = upgrading();
        assert_eq!(m.step(Input::Redirect { to: "http://example.com/b" }), Output::FallBack(FB.into()));
        // To https elsewhere: followed, still upgrading.
        let mut m = upgrading();
        assert_eq!(m.step(Input::Redirect { to: "https://www.example.com/a" }), Output::Nothing);
        assert!(m.is_upgrading());
        assert_eq!(m.step(Input::Timer), Output::FallBack(FB.into()));
        // To another site over http: settled, not ours.
        let mut m = upgrading();
        assert_eq!(m.step(Input::Redirect { to: "http://other.org/" }), Output::Nothing);
        assert_eq!(m.state(), &State::Settled);
        // A redirect before the upgrade's Start was seen marks it started.
        let ex = HashSet::new();
        let mut m = HttpsFirst::default();
        m.step(start("http://example.com/a", &ex));
        m.step(Input::Redirect { to: "https://example.com/b" });
        assert!(matches!(m.state(), State::Upgrading { started: true, .. }));
    }

    #[test]
    fn after_a_fallback() {
        let ex = HashSet::new();
        // The http navigation arriving is not upgraded again.
        let mut m = falling_back();
        assert_eq!(m.step(start(FB, &ex)), Output::Nothing);
        assert_eq!(m.state(), &State::FallingBack { http: FB.into() });
        // The stale https failure changes nothing.
        assert_eq!(m.step(Input::Failed(LoadFailure::Cancelled)), Output::Nothing);
        assert_eq!(m.step(Input::Failed(LoadFailure::Tls)), Output::Nothing);
        assert_eq!(m.step(Input::CertError), Output::Nothing);
        // An http redirect on the way: still falling back.
        assert_eq!(m.step(Input::Redirect { to: "http://example.com/home" }), Output::Nothing);
        // The http page loaded: an exception for the host.
        assert_eq!(
            m.step(Input::Committed { url: "http://example.com/home" }),
            Output::RecordException("example.com".into())
        );
        assert_eq!(m.state(), &State::Settled);

        // The http site redirects to its https: slow but working, no exception, no timer.
        let mut m = falling_back();
        m.step(start(FB, &ex));
        assert_eq!(m.step(Input::Redirect { to: "https://example.com/a" }), Output::Nothing);
        assert_eq!(m.state(), &State::Settled);
        assert_eq!(m.step(Input::Timer), Output::Nothing);
        assert_eq!(m.step(Input::Committed { url: "https://example.com/a" }), Output::Nothing);

        // To https elsewhere: still falling back; an https commit makes no exception (and a
        // new navigation starts over).
        let mut m = falling_back();
        assert_eq!(m.step(Input::Redirect { to: "https://www.example.com/" }), Output::Nothing);
        assert!(matches!(m.state(), State::FallingBack { .. }));
        assert_eq!(m.step(Input::Committed { url: "https://www.example.com/" }), Output::Nothing);
        assert!(matches!(m.state(), State::FallingBack { .. }));

        // A new navigation elsewhere starts over.
        let mut m = falling_back();
        assert_eq!(m.step(start("http://other.org/", &ex)), Output::Rewrite("https://other.org/".into()));
        assert_eq!(m.host().as_deref(), Some("other.org"));
    }

    /// Found on the VM (0.35.0): when the host switches to the fallback, the engine reports
    /// the stopped https load as finished with the tab's previous page committed (here the new
    /// tab page). That must not settle the fallback: the http commit still records the
    /// exception.
    #[test]
    fn a_stray_commit_of_the_previous_page_does_not_settle_the_fallback() {
        let ex = HashSet::new();
        let mut m = HttpsFirst::default();
        assert_eq!(m.step(typed("https://neverssl.com/", &ex)), Output::Nothing);
        assert_eq!(m.step(Input::Timer), Output::FallBack("http://neverssl.com/".into()));
        assert_eq!(m.step(Input::Failed(LoadFailure::Cancelled)), Output::Nothing);
        assert_eq!(m.step(Input::Committed { url: "https://krunk.invalid/newtab.html" }), Output::Nothing);
        // The engine reports the stopped upgrade as loaded, under the typed https address.
        assert_eq!(m.step(Input::Committed { url: "https://neverssl.com/" }), Output::Nothing);
        assert!(matches!(m.state(), State::FallingBack { .. }));
        assert_eq!(m.step(start("http://neverssl.com/", &ex)), Output::Nothing);
        assert_eq!(
            m.step(Input::Committed { url: "http://neverssl.com/" }),
            Output::RecordException("neverssl.com".into())
        );
        // Upgrading: a commit of another site's page does not settle it either.
        let mut m = upgrading();
        assert_eq!(m.step(Input::Committed { url: "https://krunk.invalid/newtab.html" }), Output::Nothing);
        assert!(m.is_upgrading());
        m.step(Input::Committed { url: "https://example.com/a" });
        assert_eq!(m.state(), &State::Settled);
    }

    /// The VM sequence (0.35.0): the https attempt is refused, Krunk falls back, the stopped
    /// upgrade reports its failure late, the http page commits and the host is kept; the next
    /// visit to it in the session (a link, a typed http:// address) is not upgraded at all.
    /// (The engine's own HTTPS-Upgrades, which redirected the fallback back to https, is off:
    /// `settings::DISABLED_FEATURES`.)
    #[test]
    fn the_fallen_back_host_stays_http_for_the_session() {
        let mut ex = HashSet::new();
        let mut m = HttpsFirst::default();
        assert_eq!(m.step(typed("https://httponly.example.com/a", &ex)), Output::Nothing);
        assert_eq!(
            m.step(Input::Failed(LoadFailure::Connection)),
            Output::FallBack("http://httponly.example.com/a".into())
        );
        assert_eq!(m.step(start("http://httponly.example.com/a", &ex)), Output::Nothing);
        assert_eq!(m.step(Input::Failed(LoadFailure::Connection)), Output::Nothing, "the stopped upgrade, late");
        assert_eq!(m.step(Input::Failed(LoadFailure::Cancelled)), Output::Nothing);
        assert_eq!(
            m.step(Input::Committed { url: "http://httponly.example.com/a" }),
            Output::RecordException("httponly.example.com".into())
        );
        ex.insert("httponly.example.com".to_string());
        // Second visit: no upgrade, no timer.
        assert_eq!(m.step(start("http://httponly.example.com/b", &ex)), Output::Nothing);
        assert!(!m.is_upgrading());
        // Typed without a scheme: straight to http.
        assert_eq!(
            m.step(typed("https://httponly.example.com/c", &ex)),
            Output::FallBack("http://httponly.example.com/c".into())
        );
        // Another host is still upgraded; once the exceptions are cleared, so is this one.
        assert_eq!(m.step(start("http://example.com/", &ex)), Output::Rewrite("https://example.com/".into()));
        ex.clear();
        assert_eq!(
            m.step(start("http://httponly.example.com/a", &ex)),
            Output::Rewrite("https://httponly.example.com/a".into())
        );
    }

    #[test]
    fn new_navigations_reset_the_state() {
        let ex = HashSet::new();
        let mut m = upgrading();
        // A link to https: not eligible, back to idle; the old timer no longer applies.
        assert_eq!(m.step(start("https://news.example.org/", &ex)), Output::Nothing);
        assert_eq!(m.state(), &State::Idle);
        assert_eq!(m.step(Input::Timer), Output::Nothing);
        // The same https address again once the upgrade started is a new navigation too.
        let mut m = upgrading();
        assert_eq!(m.step(start("https://example.com/a", &ex)), Output::Nothing);
        assert_eq!(m.state(), &State::Idle);
        let mut m = upgrading();
        m.reset();
        assert_eq!(m.state(), &State::Idle);
    }

    #[test]
    fn exceptions_are_session_then_permanent() {
        let s = Store::open_in_memory().unwrap();
        assert!(s.permanent_https_first_exceptions().unwrap().is_empty());
        // First fallback: this session only.
        assert!(!s.record_https_first_fallback("example.com", "s1").unwrap());
        assert!(!s.record_https_first_fallback("example.com", "s1").unwrap());
        assert!(s.permanent_https_first_exceptions().unwrap().is_empty());
        // Again in a later session: permanent, and it stays so.
        assert!(s.record_https_first_fallback("example.com", "s2").unwrap());
        assert!(s.record_https_first_fallback("example.com", "s2").unwrap());
        assert!(!s.record_https_first_fallback("other.org", "s2").unwrap());
        assert_eq!(s.permanent_https_first_exceptions().unwrap(), vec!["example.com".to_string()]);
        let (fallbacks, last): (i64, String) = s
            .conn
            .query_row(
                "SELECT fallbacks, last_session FROM https_first_exceptions WHERE host = 'example.com'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((fallbacks, last.as_str()), (4, "s2"));
        assert!(s.record_https_first_fallback("other.org", "s3").unwrap());
        assert_eq!(s.permanent_https_first_exceptions().unwrap().len(), 2);
        // Clearing wipes them all.
        s.clear_https_first_exceptions().unwrap();
        assert!(s.permanent_https_first_exceptions().unwrap().is_empty());
        assert!(!s.record_https_first_fallback("example.com", "s3").unwrap());
        // The table statement is idempotent.
        s.conn.execute_batch(SCHEMA).unwrap();
    }

    #[test]
    fn session_ids_differ() {
        let (a, b) = (new_session_id(), new_session_id());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }
}
