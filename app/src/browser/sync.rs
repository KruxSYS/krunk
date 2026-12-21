//! Sync (beta, 0.9.0): `krunk://sync`, Settings → Sync (beta), and the work behind them
//! (`lb_core::sync::client` over WinHTTP).
//!
//! **Opt-in is absolute.** Nothing here sends a request until the user clicks *Turn on sync*:
//! until then the views come from local files only (`account.json`, `sync.json`). Once sync is
//! on, requests go out while `krunk://sync` is open (approvals, devices, keys) and, from S7 on,
//! on the sync schedule. Turning sync off stops all of it.
//!
//! **Secrets.** The passphrase and the recovery key exist in memory during setup only and are
//! shown only in `krunk://sync`. Sync's keys live in `sync.json` (DPAPI, "Krunk sync state v1")
//! and, for passwords, inside the vault. Nothing secret is logged.

use super::Browser;
use crate::ffi::http::{self, ProxyMode};
use crate::ffi::secure::{self, Dpapi, DpapiSync};
use crate::log::{info, warning};
use lb_core::account::Failure;
use lb_core::pages::Page;
use lb_core::protocol::{Event, Request};
use lb_core::storage::now_ms;
use lb_core::sync::api::{self as sapi, ApiError, Backoff, HttpClient, HttpResponse};
use lb_core::sync::client::{
    self, AApproval, AStep, Api, ApprovalItem, DeviceWire, NApproval, NStep, Refresh, SyncFail,
};
use lb_core::sync::coll;
use lb_core::sync::engine::{self, Report, RunOpts};
use lb_core::sync::hlc::Hlc;
use lb_core::sync::keys::{self, KeyError, Me, PakState, RestorePlan, Secret as SyncSecret, SetupPlan};
use lb_core::sync::local;
use lb_core::sync::pak;
use lb_core::sync::poll::{self as spoll, Poll, PollState};
use lb_core::sync::sched::Schedule;
use lb_core::sync::state::{self, parse_account_id, SyncState};
use lb_core::sync::view::{ApprovalRow, Approving, CollectionRow, DeviceRow, LogRow, OnView, RemoteTabs, SyncView};
use lb_core::tabs::TabId;
use lb_core::vault::VaultSync;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use zeroize::Zeroizing;

const TIMEOUT_MS: i32 = 30_000;
const MAX_RESPONSE: usize = 8 * 1024 * 1024;
/// While krunk://sync is open: a tick every 3 s; what it asks is core::sync::poll's schedule.
const POLL_MS: i64 = spoll::TICK_MS;
/// The schedule (PLAN §5.3): a run a minute after start, every 5 minutes, and 30 s after a
/// local change (open tabs wait for the 5-minute run); a 30 s tick checks.
const TICK_MS: i64 = 30_000;
/// A run that has not answered after this long is given up (its flags go; 0.38.0).
const RUN_STUCK_MS: i64 = 10 * 60_000;
/// Sync events kept for Settings → Sync.
const LOG_LEN: usize = 20;

/// What a run is doing (shared with the worker; [`WinHttp`] sets it from the route).
const STEP_IDLE: u8 = 0;
const STEP_CONNECTING: u8 = 1;
const STEP_DOWNLOADING: u8 = 2;
const STEP_UPLOADING: u8 = 3;
const STEP_MERGING: u8 = 4;
const STEP_LINKING: u8 = 5;
const STEP_KEYS: u8 = 6;

fn step_text(step: u8) -> Option<&'static str> {
    match step {
        STEP_CONNECTING => Some("connecting"),
        STEP_DOWNLOADING => Some("downloading"),
        STEP_UPLOADING => Some("uploading"),
        STEP_MERGING => Some("merging"),
        STEP_LINKING => Some("linking a device"),
        STEP_KEYS => Some("checking keys"),
        _ => None,
    }
}
/// The collections a device can switch off, with their labels.
const COLLECTIONS: [(&str, &str); 7] = [
    ("bookmarks", "Bookmarks"),
    ("passwords", "Passwords (while the vault is unlocked)"),
    ("history", "History"),
    ("settings", "Settings"),
    ("pins", "New tab pins"),
    ("allowlist", "Ad-blocker exceptions"),
    ("tabs", "Open tabs"),
];
const SOCKS_TEXT: &str = "Sync can't work through a SOCKS proxy. Change the proxy in Settings → Advanced.";
const OFFLINE_TEXT: &str = "Krunk couldn't reach krunk.kruxsys.com. Check your connection and try again.";

fn base() -> &'static str {
    env!("KRUNK_UPDATE_BASE_URL")
}

/// The transport of `core::sync` on Windows.
struct WinHttp {
    proxy: ProxyMode,
    /// The run's step, set from each request's route (0.38.0).
    step: Option<Arc<AtomicU8>>,
}

impl HttpClient for WinHttp {
    fn call(
        &self,
        method: &str,
        path: &str,
        bearer: Option<&str>,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, String> {
        let agent = format!("Krunk/{}", env!("CARGO_PKG_VERSION"));
        let opts = http::Options {
            proxy: &self.proxy,
            timeout_ms: TIMEOUT_MS,
            user_agent: &agent,
            allow_http: cfg!(feature = "dev-updates"),
        };
        let auth = bearer.map(|t| Zeroizing::new(format!("Bearer {t}")));
        let mut headers = vec![("Content-Type", "application/json"), ("Accept", "application/json")];
        if let Some(a) = &auth {
            headers.push(("Authorization", a.as_str()));
        }
        if let Some(step) = &self.step {
            let s = match (method, path.split(['?', '/']).next().unwrap_or_default()) {
                ("GET", "records") => STEP_DOWNLOADING,
                (_, "records") => STEP_UPLOADING,
                (_, "approvals") => STEP_LINKING,
                _ => STEP_KEYS,
            };
            step.store(s, Ordering::Relaxed);
        }
        let url = format!("{}/api/v1/{path}", base());
        let r = http::request(method, &url, &headers, body, MAX_RESPONSE, &opts)?;
        Ok(HttpResponse { status: r.status as u16, body: r.body, retry_after: r.retry_after, date: r.date })
    }
}

/// Where this device stands with sync.
enum Stage {
    /// Sync is off here (nothing sent). `message`: why it went off, if it did by itself.
    Off(Option<String>),
    Working(String),
    Setup {
        passwords: bool,
        message: Option<String>,
    },
    Join {
        passwords: bool,
        message: Option<String>,
    },
    RestoreConfirm {
        devices: Vec<String>,
        revoked: usize,
    },
    Joining {
        enter_code: bool,
        message: Option<String>,
    },
    On(Option<String>),
    Alarm(String),
}

pub(super) struct SyncHost {
    /// `sync.json` was read (once, lazily; no network).
    loaded: Cell<bool>,
    state: RefCell<Option<SyncState>>,
    stage: RefCell<Stage>,
    /// Bumped by every new action, so answers to an abandoned one are ignored.
    generation: Cell<u32>,
    plan: RefCell<Option<SetupPlan>>,
    restore: RefCell<Option<RestorePlan>>,
    joining: RefCell<Option<NApproval>>,
    /// The approval this device answers, its code once known, and whether passwords are shared.
    approving: RefCell<Option<(AApproval, Option<String>, bool)>>,
    /// The device just approved, and whether it got only the passwords key.
    approving_done: RefCell<Option<(String, bool)>>,
    devices: RefCell<Vec<DeviceWire>>,
    approvals: RefCell<Vec<ApprovalItem>>,
    rotation_pending: Cell<bool>,
    /// What krunk://sync polls when (core::sync::poll).
    poll_state: Cell<PollState>,
    polling: Cell<bool>,
    busy: Cell<bool>,
    // The schedule (S7).
    ticking: Cell<bool>,
    running: Cell<bool>,
    /// When the run in progress started (the stuck-run check).
    run_since: Cell<i64>,
    /// "Sync now" or a change came during a run: one more run after it.
    rerun: Cell<bool>,
    sched: Cell<Schedule>,
    last_ok_ms: Cell<Option<i64>>,
    /// The last run's error the user should see (cleared by a good run).
    last_error: RefCell<Option<String>>,
    /// Sync waits for the user (signed out, a SOCKS proxy, an alarm).
    paused: RefCell<Option<String>>,
    /// The step of the run in progress (written by the worker).
    step: Arc<AtomicU8>,
    step_shown: Cell<u8>,
    progress: Cell<bool>,
    /// When the device link in progress (joining or answering) started.
    link_since: Cell<i64>,
    log: RefCell<VecDeque<LogRow>>,
    /// All of sync's network and crypto work, one job at a time (0.38.0).
    worker: super::jobs::Worker,
    status: RefCell<Option<String>>,
    // Rotation (S9): the user confirmed the devices that stay (or removed one here), and the
    // devices waiting for that confirmation.
    confirm_rotation: Cell<bool>,
    confirm_devices: RefCell<Vec<String>>,
}

impl Default for SyncHost {
    fn default() -> Self {
        SyncHost {
            loaded: Cell::new(false),
            state: RefCell::new(None),
            stage: RefCell::new(Stage::Off(None)),
            generation: Cell::new(0),
            plan: RefCell::new(None),
            restore: RefCell::new(None),
            joining: RefCell::new(None),
            approving: RefCell::new(None),
            approving_done: RefCell::new(None),
            devices: RefCell::new(Vec::new()),
            approvals: RefCell::new(Vec::new()),
            rotation_pending: Cell::new(false),
            poll_state: Cell::new(PollState::default()),
            polling: Cell::new(false),
            busy: Cell::new(false),
            ticking: Cell::new(false),
            running: Cell::new(false),
            run_since: Cell::new(0),
            rerun: Cell::new(false),
            sched: Cell::new(Schedule::default()),
            last_ok_ms: Cell::new(None),
            last_error: RefCell::new(None),
            paused: RefCell::new(None),
            step: Arc::new(AtomicU8::new(STEP_IDLE)),
            step_shown: Cell::new(STEP_IDLE),
            progress: Cell::new(false),
            link_since: Cell::new(0),
            log: RefCell::new(VecDeque::new()),
            worker: super::jobs::Worker::new("krunk-sync"),
            status: RefCell::new(None),
            confirm_rotation: Cell::new(false),
            confirm_devices: RefCell::new(Vec::new()),
        }
    }
}

/// Whether typed text can be the sync passphrase (7 words) or a recovery key at all: checked
/// before the escrow is fetched, which is rate-limited and mailed to the user (0.21.1).
fn secret_shaped(text: &str, recovery: bool) -> bool {
    if recovery {
        lb_core::sync::codes::parse_recovery_key(text).is_ok()
    } else {
        lb_core::sync::keys::looks_like_passphrase(text)
    }
}

const NOT_A_SECRET: &str = "That isn't your sync passphrase: it is 7 words that Krunk showed once when sync was \
     first turned on (or use the recovery key, KRNK-…). Your account and vault passwords don't work here.";

fn fail_text(e: &SyncFail) -> String {
    use lb_core::sync::api::ApiError as A;
    match e {
        SyncFail::Api(A::Offline(_)) => OFFLINE_TEXT.into(),
        SyncFail::Api(A::Unauthorized) => "This device is signed out of the Krunk account. Sign in again in Settings → Account.".into(),
        SyncFail::Api(A::RateLimited(s)) => format!("Too many attempts. Try again in {} s.", (*s).clamp(1, 60)),
        SyncFail::Api(A::Conflict(_)) => "Someone changed sync's keys meanwhile. Try again.".into(),
        SyncFail::Api(A::RotationPending) => {
            "A device was removed, and another device is re-securing sync. Try again in a minute.".into()
        }
        SyncFail::Keys(KeyError::WrongSecret) => "That passphrase or recovery key doesn't open your sync data.".into(),
        SyncFail::Keys(KeyError::SasMismatch) => {
            "The code didn't match, so the request was cancelled. Ask again, and type the 6 digits the other device shows."
                .into()
        }
        SyncFail::Keys(KeyError::Crypto(lb_core::sync::SyncError::WeakKdf)) => {
            "The server offered weaker protection for your passphrase than Krunk accepts, so Krunk stopped.".into()
        }
        SyncFail::Keys(k) if k.is_alarm() => {
            "Sync's keys on the server don't check out. Krunk stopped syncing to keep your data safe.".into()
        }
        _ => "Something went wrong with sync. Try again later.".into(),
    }
}

impl Browser {
    // ---- local state (no network) ------------------------------------------------------------

    fn sync_load(&self) {
        if self.sync.loaded.replace(true) {
            return;
        }
        match state::load(&self.dirs.sync(), &DpapiSync) {
            Ok(Some(st)) => {
                let stage = match &st.alarm {
                    Some(a) => Stage::Alarm(a.clone()),
                    None => Stage::On(None),
                };
                *self.sync.state.borrow_mut() = Some(st);
                *self.sync.stage.borrow_mut() = stage;
            }
            Ok(None) => {}
            Err(e) => warning!("sync: sync.json could not be read: {e}"),
        }
    }

    pub(super) fn sync_is_on(&self) -> bool {
        self.sync_load();
        self.sync.state.borrow().is_some()
    }

    fn sync_save(&self) {
        if let Some(st) = self.sync.state.borrow().as_ref() {
            if let Err(e) = state::save(&self.dirs.sync(), st, &DpapiSync) {
                warning!("sync: sync.json could not be written: {e}");
            }
        }
    }

    /// The vault's sync part, if the vault is unlocked and holds one.
    fn sync_pak(&self) -> Option<PakState> {
        let v = self.vaults.vault.borrow();
        let part = v.as_ref()?.sync_part()?;
        // Opened for this run only (sealed in the vault, 0.39.0).
        PakState::from_bytes(&part.state().ok()?).ok()
    }

    fn sync_set_pak(&self, pak: Option<&PakState>) {
        let mut v = self.vaults.vault.borrow_mut();
        let Some(vault) = v.as_mut() else { return };
        let part = pak
            .map(|p| VaultSync::new(&p.to_bytes(), vault.sync_part().map(|x| x.dirty.clone()).unwrap_or_default()))
            .transpose();
        if let Err(e) = part.and_then(|part| vault.set_sync_part(part, &Dpapi)) {
            warning!("sync: the vault could not be updated: {e}");
        }
    }

    fn set_sync_stage(&self, stage: Stage) {
        let on = matches!(stage, Stage::On(_));
        *self.sync.stage.borrow_mut() = stage;
        self.push_sync();
        // 0.38.0: sync turned on with krunk://sync open: its devices and the devices asking to
        // join are polled now (before, only after the page was reopened).
        if on && self.sync_open_tabs() {
            self.sync_poll_start();
        }
    }

    fn sync_view(&self) -> SyncView {
        self.sync_load();
        if self.account_ids().is_none() {
            return SyncView::NoAccount;
        }
        match &*self.sync.stage.borrow() {
            Stage::Off(m) => SyncView::Off { message: m.clone() },
            Stage::Working(m) => SyncView::Working { message: m.clone() },
            Stage::Setup { passwords, message } => {
                let plan = self.sync.plan.borrow();
                match plan.as_ref() {
                    Some(p) => SyncView::Setup {
                        passphrase: p.passphrase.to_string(),
                        recovery_key: p.recovery_key.to_string(),
                        passwords: *passwords,
                        message: message.clone(),
                    },
                    None => SyncView::Off { message: None },
                }
            }
            Stage::Join { passwords, message } => SyncView::Join { message: message.clone(), passwords: *passwords },
            Stage::RestoreConfirm { devices, revoked } => {
                SyncView::RestoreConfirm { devices: devices.clone(), revoked: *revoked }
            }
            Stage::Joining { enter_code, message } => {
                SyncView::Joining { enter_code: *enter_code, message: message.clone() }
            }
            Stage::Alarm(m) => SyncView::Alarm { message: m.clone() },
            Stage::On(message) => {
                let st = self.sync.state.borrow();
                let me = st.as_ref().map(|s| s.device_id.clone()).unwrap_or_default();
                let (off, names, remote) = {
                    let store = self.store.borrow();
                    let c = store.sync_conn();
                    (
                        local::off_collections(c),
                        coll::device_names(c).unwrap_or_default(),
                        coll::remote_tabs(c).unwrap_or_default(),
                    )
                };
                let mut devices: Vec<DeviceRow> = self
                    .sync
                    .devices
                    .borrow()
                    .iter()
                    .filter(|d| d.revoked_at.is_none())
                    .map(|d| DeviceRow {
                        id: d.id.clone(),
                        name: names.get(&d.id).cloned().unwrap_or_else(|| lb_core::account::display_label(&d.label)),
                        platform: d.platform.clone(),
                        keys: d.has_keys,
                        me: d.id == me,
                        last_sync: d.last_sync.clone(),
                    })
                    .collect();
                let approvals = self
                    .sync
                    .approvals
                    .borrow()
                    .iter()
                    .filter(|a| a.state == "requested")
                    .map(|a| ApprovalRow {
                        id: a.approval_id.clone(),
                        label: lb_core::account::display_label(&a.device.label),
                        platform: a.device.platform.clone(),
                        country: a.device.country.clone(),
                        passwords_only: a.wants_pak(),
                    })
                    .collect();
                let approving = match (&*self.sync.approving.borrow(), &*self.sync.approving_done.borrow()) {
                    (Some((a, code, _)), _) => Some(Approving {
                        id: a.id.clone(),
                        label: a.device.label.clone(),
                        code: code.clone(),
                        done: false,
                        passwords_only: a.asked_pak,
                    }),
                    (None, Some((label, passwords_only))) => Some(Approving {
                        id: String::new(),
                        label: label.clone(),
                        code: None,
                        done: true,
                        passwords_only: *passwords_only,
                    }),
                    _ => None,
                };
                // This device first, then by name: the order doesn't jump between refreshes.
                devices
                    .sort_by(|a, b| (!a.me, a.name.to_lowercase(), &a.id).cmp(&(!b.me, b.name.to_lowercase(), &b.id)));
                let remote_tabs = remote
                    .iter()
                    .filter(|(id, _)| **id != me && devices.iter().any(|d| d.id == **id))
                    .map(|(id, v)| RemoteTabs {
                        device: devices.iter().find(|d| d.id == *id).map(|d| d.name.clone()).unwrap_or_default(),
                        updated_ms: v["updated"].as_i64().unwrap_or(0),
                        tabs: v["windows"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .flat_map(|w| w["tabs"].as_array().cloned().unwrap_or_default())
                            .map(|t| {
                                (
                                    t["title"].as_str().unwrap_or_default().to_string(),
                                    t["url"].as_str().unwrap_or_default().to_string(),
                                )
                            })
                            .filter(|(_, u)| u.starts_with("https://") || u.starts_with("http://"))
                            .collect(),
                    })
                    .collect();
                let syncing = self.sync.running.get();
                let status = match (syncing, self.sync.status.borrow().clone(), self.sync.last_ok_ms.get()) {
                    (true, _, _) => "Syncing…".to_string(),
                    (false, Some(s), _) => s,
                    (false, None, Some(_)) => "Up to date".into(),
                    (false, None, None) => "Sync is on. The first sync starts shortly.".into(),
                };
                let confirm_devices = self
                    .sync
                    .confirm_devices
                    .borrow()
                    .iter()
                    .map(|id| devices.iter().find(|d| d.id == *id).map_or_else(|| id.clone(), |d| d.name.clone()))
                    .collect();
                let vault_open = self.vault_unlocked();
                let has_pak = vault_open
                    && self
                        .vaults
                        .vault
                        .borrow()
                        .as_ref()
                        .and_then(|v| v.sync_part())
                        .is_some_and(|p| !p.state.is_empty());
                let now = now_ms();
                let sched = self.sync.sched.get();
                let linking = self.sync.approving.borrow().is_some();
                let step = self.sync.step.load(Ordering::Relaxed);
                self.sync.step_shown.set(step);
                let paused = self.sync.paused.borrow().clone();
                let last_error = self.sync.last_error.borrow().clone();
                let (activity, step, retry_at_ms, error) = if syncing {
                    ("syncing", step_text(step).map(str::to_string), None, None)
                } else if linking {
                    ("syncing", Some("linking a device".to_string()), None, None)
                } else if let Some(p) = paused {
                    ("paused", None, None, Some(p))
                } else if sched.wait_until_ms > now {
                    ("retry", None, Some(sched.wait_until_ms), last_error)
                } else if let Some(e) = last_error {
                    ("error", None, None, Some(e))
                } else {
                    ("idle", None, None, None)
                };
                SyncView::On(OnView {
                    status,
                    last_sync_ms: self.sync.last_ok_ms.get(),
                    passwords: has_pak,
                    passwords_locked: self.vault_exists() && !vault_open,
                    devices,
                    approvals,
                    approving,
                    rotation_pending: self.sync.rotation_pending.get(),
                    collections: COLLECTIONS
                        .iter()
                        .map(|(n, l)| CollectionRow {
                            name: n.to_string(),
                            label: l.to_string(),
                            on: !off.iter().any(|o| o == n),
                        })
                        .collect(),
                    message: message.clone(),
                    syncing,
                    remote_tabs,
                    confirm_devices,
                    secure_needed: st.as_ref().is_some_and(|s| s.secure_needed) && !self.sync.rotation_pending.get(),
                    activity: activity.into(),
                    step,
                    retry_at_ms,
                    error,
                    log: self.sync.log.borrow().iter().cloned().collect(),
                })
            }
        }
    }

    /// Every krunk://sync and Settings page gets the view (private ones get nothing).
    pub(super) fn push_sync(&self) {
        let view = self.sync_view();
        let tabs: Vec<(TabId, bool, Page)> = self
            .ws
            .borrow()
            .tabs()
            .filter_map(|(_, t)| match Page::from_url(&t.url) {
                Some(p @ (Page::Sync | Page::Settings)) => Some((t.id, t.private, p)),
                _ => None,
            })
            .collect();
        for (id, private, page) in tabs {
            let v = if private {
                SyncView::Private
            } else if page == Page::Settings {
                view.for_settings()
            } else {
                view.clone()
            };
            if let Some(tv) = self.tab_view(id) {
                tv.post_json(&Event::Sync { view: v }.to_json());
            }
        }
    }

    /// The account was signed out (the server said so): sync stops here too.
    pub(super) fn sync_signed_out(&self) {
        if self.sync.state.borrow().is_some() {
            info!("sync: the account was signed out; sync stops on this device");
        }
        self.push_sync();
    }

    fn sync_open_tabs(&self) -> bool {
        self.ws.borrow().tabs().any(|(_, t)| !t.private && Page::from_url(&t.url) == Some(Page::Sync))
    }

    // ---- requests -------------------------------------------------------------------------------

    pub(super) fn dispatch_sync(&self, tab: Option<TabId>, request: Request, req_id: Option<u32>) {
        let Some(tab) = tab else { return };
        if self.tab(tab).is_some_and(|t| t.private) {
            if let Some(v) = self.tab_view(tab) {
                v.post_json(&Event::Sync { view: SyncView::Private }.to_json());
            }
            return;
        }
        if self.account_ids().is_none() && !matches!(request, Request::SyncState | Request::SyncOpen) {
            self.push_sync();
            return;
        }
        match request {
            Request::SyncState => {
                // A page (re)opened: the list of devices asking to join comes at once.
                let mut ps = self.sync.poll_state.get();
                ps.opened();
                self.sync.poll_state.set(ps);
                self.push_sync();
                if self.sync_is_on() && self.sync_open_tabs() {
                    self.sync_poll_start();
                }
            }
            Request::SyncOpen => self.open_page(Page::Sync),
            Request::SyncTurnOn { passwords } => self.sync_turn_on(passwords),
            Request::SyncSetupConfirm { group, understood } => self.sync_setup_confirm(&group, understood),
            Request::SyncSetupCopy => self.sync_setup_copy(tab, req_id),
            Request::SyncSetupSave => self.sync_setup_save(tab, req_id),
            Request::SyncRestore { secret, vault: true, .. } => self.sync_restore_vault(secret),
            Request::SyncRestore { secret, recovery, .. } => self.sync_restore(secret, recovery),
            Request::SyncSetupVault { password } => self.sync_setup_vault(password),
            Request::SyncRestoreConfirm => self.sync_restore_confirm(),
            Request::SyncJoin { passwords } => self.sync_join(passwords),
            Request::SyncJoinCode { code } => self.sync_join_code(code),
            Request::SyncCancel => self.sync_cancel(),
            Request::SyncApprove { id, share_passwords } => self.sync_approve(&id, share_passwords),
            Request::SyncApproveCancel => self.sync_approve_cancel(),
            Request::SyncRemoveDevice { id } => self.sync_remove_device(id),
            Request::SyncTurnOff { delete_data } => self.sync_turn_off(delete_data),
            Request::SyncNow => {
                if self.sync_is_on() {
                    self.sync_event("Sync now");
                    self.sched(|s| s.asap(now_ms()));
                    self.sync_run();
                }
            }
            Request::SyncCopyLog => self.sync_copy_log(tab, req_id),
            Request::SyncSetCollection { name, on } => self.sync_set_collection(&name, on),
            Request::SyncConfirmRotation => {
                if self.sync_is_on() {
                    self.sync.confirm_rotation.set(true);
                    self.sync.confirm_devices.borrow_mut().clear();
                    self.sched(|s| s.asap(now_ms()));
                    self.sync_run();
                }
            }
            Request::SyncFinishSecuring { secret, recovery } => self.sync_finish_securing(secret, recovery),
            Request::SyncRenameDevice { id, name } => self.sync_rename_device(&id, &name),
            _ => {}
        }
    }

    /// One API job with a fresh access token; answers to an abandoned action are dropped.
    fn sync_call<R: Send + 'static>(
        &self,
        name: &'static str,
        work: impl FnOnce(&Api) -> R + Send + 'static,
        done: impl FnOnce(&Browser, R) + 'static,
    ) {
        let Some(proxy) = self.sync_proxy() else {
            self.sync.busy.set(false);
            self.sync_failed(SOCKS_TEXT.into());
            return;
        };
        let gen = self.sync.generation.get();
        self.refresh_access(false, move |b, token| match token {
            Err(f) => {
                if b.sync.generation.get() == gen {
                    b.sync.busy.set(false);
                    b.sync_failed(match f {
                        Failure::SignedOut => "This device is signed out of the Krunk account.".into(),
                        _ => OFFLINE_TEXT.into(),
                    });
                }
            }
            Ok(t) => b.serial_job(
                &b.sync.worker,
                move || {
                    let _ = name;
                    let http = WinHttp { proxy, step: None };
                    let api = Api { http: &http, token: &t, now_ms: now_ms() };
                    work(&api)
                },
                move |b, r| {
                    if b.sync.generation.get() == gen {
                        done(b, r);
                    }
                },
            ),
        });
    }

    /// An error while setting up or joining: back to the step before, with the message.
    fn sync_failed(&self, text: String) {
        let next = match &*self.sync.stage.borrow() {
            Stage::On(_) => Stage::On(Some(text)),
            Stage::Alarm(a) => Stage::Alarm(a.clone()),
            Stage::Join { passwords, .. } => Stage::Join { passwords: *passwords, message: Some(text) },
            Stage::Joining { .. } | Stage::RestoreConfirm { .. } => {
                Stage::Join { passwords: false, message: Some(text) }
            }
            Stage::Setup { passwords, .. } => Stage::Setup { passwords: *passwords, message: Some(text) },
            _ => Stage::Off(Some(text)),
        };
        self.set_sync_stage(next);
    }

    fn sync_me(&self) -> Option<(String, lb_core::sync::AccountId, String)> {
        let (account, device, _) = self.account_ids()?;
        let bytes = parse_account_id(&account)?;
        Some((account, bytes, device))
    }

    fn sync_turn_on(&self, passwords: bool) {
        if self.sync_is_on() {
            self.push_sync();
            return;
        }
        let Some((_, acc, device)) = self.sync_me() else { return };
        let passwords = passwords && self.vault_unlocked();
        self.sync.generation.set(self.sync.generation.get().wrapping_add(1));
        info!("sync: turning on (passwords: {passwords})");
        self.set_sync_stage(Stage::Working("Checking your Krunk account…".into()));
        self.sync_call(
            "sync-turn-on",
            move |api| {
                let st = client::state(api)?;
                let short = client::my_short(api, &device)?;
                Ok::<_, SyncFail>((st.keyset_gen.is_some(), short))
            },
            move |b, r| match r {
                Ok((true, _)) => b.set_sync_stage(Stage::Join { passwords, message: None }),
                Ok((false, short)) => {
                    let Some((_, _, device)) = b.sync_me() else { return };
                    match keys::plan_setup(acc, Me { device_id: device, short }, passwords) {
                        Ok(plan) => {
                            *b.sync.plan.borrow_mut() = Some(plan);
                            b.set_sync_stage(Stage::Setup { passwords, message: None });
                        }
                        Err(e) => b.sync_failed(fail_text(&e.into())),
                    }
                }
                Err(e) => {
                    info!("sync: could not turn on ({e})");
                    b.set_sync_stage(Stage::Off(Some(fail_text(&e))));
                }
            },
        );
    }

    fn sync_setup_confirm(&self, group: &str, understood: bool) {
        let passwords = match &*self.sync.stage.borrow() {
            Stage::Setup { passwords, .. } => *passwords,
            _ => return,
        };
        let ok = self.sync.plan.borrow().as_ref().is_some_and(|p| keys::recovery_key_confirmed(&p.recovery_key, group));
        if !understood || !ok {
            let message = if !ok {
                "Type the last group of 4 characters of your recovery key (before the last dash) to show you saved it."
            } else {
                "Tick the box to confirm you understand."
            };
            self.set_sync_stage(Stage::Setup { passwords, message: Some(message.into()) });
            return;
        }
        let Some(plan) = self.sync.plan.borrow_mut().take() else { return };
        let Some((account, _, device)) = self.sync_me() else { return };
        self.set_sync_stage(Stage::Working("Setting up sync…".into()));
        info!("sync: setting up the first device");
        self.sync_call(
            "sync-setup",
            move |api| {
                let r = client::setup(api, &plan);
                (r, plan)
            },
            move |b, (r, plan)| match r {
                Ok((joined, gen)) => {
                    let me = Me { device_id: device, short: plan.me.short };
                    *b.sync.state.borrow_mut() = Some(client::new_state(&account, &me, &joined, gen));
                    b.sync_save();
                    if let Some(p) = &joined.pak {
                        b.sync_set_pak(Some(p));
                    }
                    info!("sync: set up (passwords: {})", joined.pak.is_some());
                    b.sync_started();
                    b.set_sync_stage(Stage::On(Some(
                        "Sync is set up. Keep your passphrase and recovery key safe.".into(),
                    )));
                    b.sync_poll_start();
                }
                Err(SyncFail::Api(lb_core::sync::api::ApiError::Conflict(_))) => {
                    info!("sync: another device set up sync meanwhile");
                    b.set_sync_stage(Stage::Join {
                        passwords,
                        message: Some(
                            "Another device has set up sync meanwhile. Restore or ask it to approve this one.".into(),
                        ),
                    });
                }
                Err(e) => {
                    *b.sync.plan.borrow_mut() = Some(plan);
                    b.set_sync_stage(Stage::Setup { passwords, message: Some(fail_text(&e)) });
                }
            },
        );
    }

    /// The passphrase and recovery key, as one text.
    fn setup_text(&self) -> Option<Zeroizing<String>> {
        let p = self.sync.plan.borrow();
        let p = p.as_ref()?;
        Some(Zeroizing::new(format!(
            "Krunk sync\r\n\r\nPassphrase: {}\r\nRecovery key: {}\r\n\r\nKeep these safe and private. With either one you can restore your synced data \
             on a new device. The Krunk website never asks for them.\r\n",
            *p.passphrase, *p.recovery_key
        )))
    }

    fn sync_setup_copy(&self, tab: TabId, req_id: Option<u32>) {
        let (Some(w), Some(text)) = (self.app(), self.setup_text()) else {
            self.reply(Some(tab), Event::err(req_id, "Nothing to copy"));
            return;
        };
        match secure::copy_private(w.hwnd(), &text) {
            Some(seq) => {
                self.vaults.clipboard_seq.set(Some(seq));
                w.set_timer(super::vault::CLIPBOARD_TIMER, super::vault::CLIPBOARD_CLEAR_MS);
                self.reply(Some(tab), Event::ok(req_id, ()));
            }
            None => self.reply(Some(tab), Event::err(req_id, "Could not access the clipboard")),
        }
    }

    fn sync_setup_save(&self, tab: TabId, req_id: Option<u32>) {
        let (Some(w), Some(text)) = (self.window(), self.setup_text()) else {
            self.reply(Some(tab), Event::err(req_id, "Nothing to save"));
            return;
        };
        let Some(path) = crate::ffi::dialogs::save_file(
            w.hwnd(),
            "Save sync recovery",
            "Krunk sync recovery.txt",
            ("Text files", "*.txt"),
            None,
        ) else {
            self.reply(Some(tab), Event::ok(req_id, serde_json::json!({ "saved": false })));
            return;
        };
        match std::fs::write(&path, text.as_bytes()) {
            Ok(()) => self.reply(Some(tab), Event::ok(req_id, serde_json::json!({ "saved": true }))),
            Err(_) => self.reply(Some(tab), Event::err(req_id, "The file could not be written")),
        }
    }

    /// Join with the vault password (0.21.1): the restore path with the account's one secret.
    fn sync_restore_vault(&self, password: lb_core::secret::Secret) {
        if !matches!(&*self.sync.stage.borrow(), Stage::Join { .. }) {
            return;
        }
        let Some((_, acc, _)) = self.sync_me() else { return };
        let secret = SyncSecret::Vault(Zeroizing::new(password.to_string()));
        self.set_sync_stage(Stage::Working("Checking your vault password… (this takes a few seconds)".into()));
        self.sync_call(
            "sync-restore-vault",
            move |api| {
                let plan = client::restore_begin(api, &secret, acc)?;
                let devices = client::devices(api)?;
                Ok::<_, SyncFail>((plan, devices))
            },
            move |b, r| match r {
                Ok((plan, devices)) => {
                    let names: Vec<String> = plan
                        .ak_dir
                        .devices
                        .iter()
                        .map(|d| {
                            devices
                                .iter()
                                .find(|x| x.id == d.id)
                                .map(|x| x.label.clone())
                                .unwrap_or_else(|| format!("Device #{}", d.short))
                        })
                        .collect();
                    let revoked = plan.ak_dir.revoked.len();
                    *b.sync.restore.borrow_mut() = Some(plan);
                    b.set_sync_stage(Stage::RestoreConfirm { devices: names, revoked });
                }
                Err(e) => {
                    info!("sync: vault-password restore failed ({e})");
                    let text = match &e {
                        SyncFail::Keys(KeyError::WrongSecret) => {
                            "That vault password doesn't open your sync data. Type the vault password of your other device."
                                .into()
                        }
                        SyncFail::Keys(KeyError::NoVaultWrap) => "Your other device hasn't switched to the vault password yet. \
                             Update Krunk there and unlock your passwords on it once, then try again."
                            .into(),
                        e => fail_text(e),
                    };
                    b.set_sync_stage(Stage::Join { passwords: false, message: Some(text) });
                }
            },
        );
    }

    /// First device (0.21.1): sync on, protected by the vault password. It must be this
    /// computer's vault password (checked against the vault), so it stays one password.
    fn sync_setup_vault(&self, password: lb_core::secret::Secret) {
        let passwords = match &*self.sync.stage.borrow() {
            Stage::Setup { passwords, .. } => *passwords,
            _ => return,
        };
        let Some((account, acc, device)) = self.sync_me() else { return };
        let Some(short) = self.sync.plan.borrow().as_ref().map(|p| p.me.short) else { return };
        let pw = Zeroizing::new(password.to_string());
        let vault_path = self.dirs.vault();
        self.set_sync_stage(Stage::Working("Turning on sync… (this takes a few seconds)".into()));
        self.sync_call(
            "sync-setup-vault",
            move |api| {
                if lb_core::vault::Vault::open(&vault_path, &pw, &Dpapi).is_err() {
                    return Err(SyncFail::Keys(KeyError::WrongSecret));
                }
                let plan = keys::plan_setup_vault(acc, Me { device_id: device.clone(), short }, &pw)?;
                let (joined, gen) = client::setup(api, &plan)?;
                Ok::<_, SyncFail>((joined, gen, Me { device_id: device, short }))
            },
            move |b, r| match r {
                Ok((joined, gen, me)) => {
                    *b.sync.plan.borrow_mut() = None;
                    *b.sync.state.borrow_mut() = Some(client::new_state(&account, &me, &joined, gen));
                    b.sync_save();
                    if let Some(p) = &joined.pak {
                        b.sync_set_pak(Some(p));
                    }
                    b.sync_started();
                    b.set_sync_stage(Stage::On(Some(
                        "Sync is on. On your other devices, sign in and type this vault password.".into(),
                    )));
                }
                Err(e) => {
                    info!("sync: setup with the vault password failed ({e})");
                    let text = match &e {
                        SyncFail::Keys(KeyError::WrongSecret) => {
                            "That isn't this computer's vault password. Type the password you unlock your passwords with."
                                .into()
                        }
                        e => fail_text(e),
                    };
                    b.set_sync_stage(Stage::Setup { passwords, message: Some(text) });
                }
            },
        );
    }

    /// The vault was created, unlocked or its password changed (0.21.1). With sync on: makes the
    /// vault password the account's one secret when the server has no copy under it yet, the
    /// password changed, or a removal left the keys to re-secure; without the passwords key
    /// here, gets it with this password.
    pub(super) fn sync_vault_password(&self, pw: Zeroizing<String>, changed: bool) {
        if !matches!(&*self.sync.stage.borrow(), Stage::On(_)) || self.sync.running.get() || self.sync.busy.get() {
            return;
        }
        let Some(mut st) = self.sync.state.borrow().clone() else { return };
        let mut pak = self.sync_pak();
        self.sync.busy.set(true);
        self.sync_call(
            "sync-vault-password",
            move |api| {
                let server = client::state(api)?;
                match pak.as_mut() {
                    Some(p) => {
                        if server.escrow_vault && !changed && !st.secure_needed {
                            return Ok(None);
                        }
                        client::set_vault_root(api, &mut st, p, &pw)?;
                    }
                    None => {
                        if !server.escrow_vault {
                            return Ok(None);
                        }
                        let escrow = client::fetch_escrow(api)?;
                        pak = Some(client::add_passwords(api, &mut st, &escrow, &SyncSecret::Vault(pw))?);
                    }
                }
                Ok::<_, SyncFail>(Some((st, pak)))
            },
            |b, r| {
                b.sync.busy.set(false);
                match r {
                    Ok(Some((st, pak))) => {
                        *b.sync.state.borrow_mut() = Some(st);
                        b.sync_save();
                        if let Some(p) = &pak {
                            if b.vault_unlocked() {
                                b.sync_set_pak(Some(p));
                            }
                        }
                        info!("sync: the vault password protects the sync keys");
                        *b.sync.status.borrow_mut() = None;
                        b.sync_soon();
                        b.push_sync();
                    }
                    Ok(None) => {}
                    Err(e) => {
                        info!("sync: the vault password could not be set up for sync ({e})");
                        *b.sync.status.borrow_mut() = Some(fail_text(&e));
                        b.push_sync();
                    }
                }
            },
        );
    }

    fn sync_restore(&self, secret: lb_core::secret::Secret, recovery: bool) {
        if !matches!(&*self.sync.stage.borrow(), Stage::Join { .. }) {
            return;
        }
        let Some((_, acc, _)) = self.sync_me() else { return };
        let secret = Zeroizing::new(secret.to_string());
        let recovery = recovery || secret.trim().to_ascii_uppercase().starts_with("KRNK-");
        if !secret_shaped(&secret, recovery) {
            let passwords = matches!(&*self.sync.stage.borrow(), Stage::Join { passwords: true, .. });
            self.set_sync_stage(Stage::Join { passwords, message: Some(NOT_A_SECRET.into()) });
            return;
        }
        let secret = if recovery { SyncSecret::RecoveryKey(secret) } else { SyncSecret::Passphrase(secret) };
        self.set_sync_stage(Stage::Working(
            "Checking your passphrase or recovery key… (this takes a few seconds)".into(),
        ));
        self.sync_call(
            "sync-restore",
            move |api| {
                let plan = client::restore_begin(api, &secret, acc)?;
                let devices = client::devices(api)?;
                Ok::<_, SyncFail>((plan, devices))
            },
            move |b, r| match r {
                Ok((plan, devices)) => {
                    let names: Vec<String> = plan
                        .ak_dir
                        .devices
                        .iter()
                        .map(|d| {
                            devices
                                .iter()
                                .find(|x| x.id == d.id)
                                .map(|x| x.label.clone())
                                .unwrap_or_else(|| format!("Device #{}", d.short))
                        })
                        .collect();
                    let revoked = plan.ak_dir.revoked.len();
                    *b.sync.restore.borrow_mut() = Some(plan);
                    info!("sync: restore found the keys");
                    b.set_sync_stage(Stage::RestoreConfirm { devices: names, revoked });
                }
                Err(e) => {
                    info!("sync: restore failed ({e})");
                    b.set_sync_stage(Stage::Join { passwords: false, message: Some(fail_text(&e)) });
                }
            },
        );
    }

    fn sync_restore_confirm(&self) {
        let Some(plan) = self.sync.restore.borrow_mut().take() else { return };
        let Some((account, _, device)) = self.sync_me() else { return };
        let with_vault = self.vault_unlocked();
        self.set_sync_stage(Stage::Working("Restoring sync on this device…".into()));
        self.sync_call(
            "sync-restore-finish",
            move |api| {
                let short = client::my_short(api, &device)?;
                let me = Me { device_id: device, short };
                let r = client::restore_finish(api, &plan, &me, with_vault)?;
                Ok::<_, SyncFail>((me, r))
            },
            move |b, r| match r {
                Ok((me, (joined, gen))) => {
                    *b.sync.state.borrow_mut() = Some(client::new_state(&account, &me, &joined, gen));
                    b.sync_save();
                    if let Some(p) = &joined.pak {
                        b.sync_set_pak(Some(p));
                    }
                    info!("sync: restored (passwords: {})", joined.pak.is_some());
                    b.sync_started();
                    b.set_sync_stage(Stage::On(Some("Sync is restored on this device.".into())));
                    b.sync_poll_start();
                }
                Err(e) => {
                    info!("sync: restore failed ({e})");
                    b.set_sync_stage(Stage::Join { passwords: with_vault, message: Some(fail_text(&e)) });
                }
            },
        );
    }

    fn sync_join(&self, passwords: bool) {
        if !matches!(&*self.sync.stage.borrow(), Stage::Join { .. }) {
            return;
        }
        let with_vault = passwords && self.vault_unlocked();
        self.set_sync_stage(Stage::Working("Asking your other devices…".into()));
        self.sync_call(
            "sync-join",
            move |api| NApproval::start(api, with_vault),
            move |b, r| match r {
                Ok(n) => {
                    b.sync_event("Asked another device for the keys");
                    *b.sync.joining.borrow_mut() = Some(n);
                    b.set_sync_stage(Stage::Joining { enter_code: false, message: None });
                    b.sync_poll_start();
                }
                Err(e) => b.set_sync_stage(Stage::Join { passwords, message: Some(fail_text(&e)) }),
            },
        );
    }

    fn sync_join_code(&self, code: String) {
        if !matches!(&*self.sync.stage.borrow(), Stage::Joining { enter_code: true, .. }) {
            return;
        }
        let Some(mut n) = self.sync.joining.borrow_mut().take() else { return };
        self.set_sync_stage(Stage::Joining { enter_code: false, message: Some("Checking the code…".into()) });
        self.sync_call(
            "sync-join-code",
            move |api| {
                let r = n.confirm(api, &code);
                (r, n)
            },
            move |b, (r, n)| match r {
                Ok(()) => {
                    *b.sync.joining.borrow_mut() = Some(n);
                    b.set_sync_stage(Stage::Joining {
                        enter_code: false,
                        message: Some("Waiting for the keys…".into()),
                    });
                }
                Err(e) => {
                    info!("sync: the code did not match; the request was cancelled");
                    b.set_sync_stage(Stage::Join { passwords: false, message: Some(fail_text(&e)) });
                }
            },
        );
    }

    fn sync_cancel(&self) {
        self.sync.generation.set(self.sync.generation.get().wrapping_add(1));
        self.sync.busy.set(false);
        *self.sync.plan.borrow_mut() = None;
        *self.sync.restore.borrow_mut() = None;
        if let Some(n) = self.sync.joining.borrow_mut().take() {
            self.sync_call("sync-join-cancel", move |api| n.cancel(api), |_, _| {});
        }
        let on = self.sync_is_on();
        self.set_sync_stage(if on { Stage::On(None) } else { Stage::Off(None) });
    }

    fn sync_approve(&self, id: &str, share: bool) {
        if !matches!(&*self.sync.stage.borrow(), Stage::On(_)) || self.sync.approving.borrow().is_some() {
            return;
        }
        let Some(item) = self.sync.approvals.borrow().iter().find(|a| a.approval_id == id).cloned() else { return };
        let has_pak = self.vault_unlocked() && self.sync_pak().is_some();
        // A device that syncs asks for the passwords key only: there is nothing to give without
        // the open vault (0.21.1).
        if item.wants_pak() && !has_pak {
            self.set_sync_stage(Stage::On(Some(
                "Unlock your passwords first (Passwords in the menu), then approve: the device asks for them.".into(),
            )));
            return;
        }
        let share = (share || item.wants_pak()) && has_pak;
        *self.sync.approving_done.borrow_mut() = None;
        self.sync_call(
            "sync-approve",
            move |api| AApproval::respond(api, &item),
            move |b, r| match r {
                Ok(a) => {
                    b.sync_event(format!(
                        "Linking a device that asks {}",
                        if a.asked_pak { "for the passwords key" } else { "to join" }
                    ));
                    *b.sync.approving.borrow_mut() = Some((a, None, share));
                    b.push_sync();
                }
                Err(e) => {
                    info!("sync: answering the request failed ({e})");
                    b.sync_poll_failed(&e);
                    b.set_sync_stage(Stage::On(Some(fail_text(&e))));
                }
            },
        );
    }

    fn sync_approve_cancel(&self) {
        if let Some((a, _, _)) = self.sync.approving.borrow_mut().take() {
            self.sync_call("sync-approve-cancel", move |api| a.cancel(api), |_, _| {});
        }
        *self.sync.approving_done.borrow_mut() = None;
        self.push_sync();
    }

    fn sync_remove_device(&self, id: String) {
        if !self.sync_is_on() {
            return;
        }
        self.sync_call(
            "sync-remove-device",
            move |api| api.post_empty(&format!("devices/{id}/revoke"), &serde_json::json!({})),
            |b, r| {
                match r {
                    Ok(()) => {
                        b.sync_event("A device was removed");
                        b.sync.rotation_pending.set(true);
                        // Started here: the rotation needs no second confirmation, and runs now.
                        b.sync.confirm_rotation.set(true);
                        b.sync_soon();
                        b.set_sync_stage(Stage::On(Some(
                            "The device is removed. Krunk re-secures your sync with new keys.".into(),
                        )));
                        b.sync_run();
                    }
                    Err(e) => b.set_sync_stage(Stage::On(Some(fail_text(&e)))),
                }
                b.sync_refresh_soon();
            },
        );
    }

    /// Off on this device: its sync keys go (sync.json, the vault's part). The account and the
    /// other devices are unaffected; this device stays listed until removed.
    fn sync_turn_off(&self, delete_data: bool) {
        self.sync.generation.set(self.sync.generation.get().wrapping_add(1));
        // Answers to jobs still running are dropped (generation), so their flags go now.
        self.sync.busy.set(false);
        self.sync.running.set(false);
        self.sync.confirm_rotation.set(false);
        self.sync.confirm_devices.borrow_mut().clear();
        *self.sync.state.borrow_mut() = None;
        if let Err(e) = std::fs::remove_file(self.dirs.sync()) {
            if e.kind() != std::io::ErrorKind::NotFound {
                warning!("sync: sync.json could not be deleted: {e}");
            }
        }
        if self.vault_unlocked() {
            self.sync_set_pak(None);
        }
        let forgot = self.store.borrow_mut().sync_forget(delete_data);
        match forgot {
            Ok(n) if delete_data => {
                info!("sync: removed {n} synced items from this device");
                self.send_bookmarks_bar();
                self.send_nav();
                self.push_ntp_config();
            }
            Ok(_) => {}
            Err(e) => warning!("sync: sync's records could not be cleared: {e}"),
        }
        self.sync.last_ok_ms.set(None);
        *self.sync.status.borrow_mut() = None;
        *self.sync.last_error.borrow_mut() = None;
        *self.sync.paused.borrow_mut() = None;
        self.sync.sched.set(Schedule::default());
        self.sync.link_since.set(0);
        *self.sync.joining.borrow_mut() = None;
        *self.sync.approving.borrow_mut() = None;
        self.sync.devices.borrow_mut().clear();
        self.sync.approvals.borrow_mut().clear();
        info!("sync: turned off on this device (delete synced data: {delete_data})");
        self.set_sync_stage(Stage::Off(Some("Sync is off on this device.".into())));
    }

    /// The vault was unlocked: a pending removal of sync's part (turned off while locked).
    pub(super) fn sync_vault_unlocked(&self) {
        if !self.sync_is_on() && self.sync_pak().is_some() {
            self.sync_set_pak(None);
        }
        // Passwords that waited for the vault come with the next tick.
        if self.sync_is_on() && self.sync_pak().is_some() {
            self.sync_soon();
        }
        self.push_sync();
    }

    // ---- while krunk://sync is open ------------------------------------------------------------

    fn sync_poll_start(&self) {
        if self.sync.polling.replace(true) {
            return;
        }
        self.sync_poll();
    }

    fn sync_poll_later(&self) {
        let weak = self.me.clone();
        crate::ffi::cef::post_ui_delayed(POLL_MS, move || {
            if let Some(b) = weak.upgrade() {
                b.sync_poll();
            }
        });
    }

    /// One round: the approval being run, the open requests, and now and then the devices and
    /// the keys. Stops when no krunk://sync is open (nothing runs in the background in S6).
    fn sync_poll(&self) {
        let joining = matches!(&*self.sync.stage.borrow(), Stage::Joining { .. });
        if !self.sync_open_tabs() || !(joining || self.sync_is_on()) {
            self.sync.polling.set(false);
            return;
        }
        if self.sync.busy.get() || self.sync.running.get() {
            self.sync_poll_later();
            return;
        }
        let approving = self.sync.approving.borrow().is_some();
        let now = now_ms();
        // A device link ends: done, cancelled, gone on the server, or out of time here.
        let linking = (joining && self.sync.joining.borrow().is_some()) || approving;
        if !linking {
            self.sync.link_since.set(0);
        } else if self.sync.link_since.get() == 0 {
            self.sync.link_since.set(now);
        } else if spoll::link_expired(self.sync.link_since.get(), now) {
            self.sync.link_since.set(0);
            self.sync_event("Device link ran out of time and was stopped");
            if joining {
                if let Some(n) = self.sync.joining.borrow_mut().take() {
                    self.sync_call("sync-join-cancel", move |api| n.cancel(api), |_, _| {});
                }
                self.set_sync_stage(Stage::Join {
                    passwords: false,
                    message: Some("The request ran out of time. Ask again.".into()),
                });
            } else {
                if let Some((a, _, _)) = self.sync.approving.borrow_mut().take() {
                    self.sync_call("sync-approve-cancel", move |api| a.cancel(api), |_, _| {});
                }
                self.set_sync_stage(Stage::On(Some("The request ran out of time.".into())));
            }
            self.sync_poll_later();
            return;
        }
        let mut ps = self.sync.poll_state.get();
        let what = spoll::next(&mut ps, now, joining, approving);
        self.sync.poll_state.set(ps);
        match what {
            Poll::Join => self.sync_poll_join(),
            Poll::Approving => self.sync_poll_approving(),
            Poll::Refresh => self.sync_poll_refresh(),
            Poll::Approvals => self.sync_poll_approvals(),
            Poll::Wait => {}
        }
        self.sync_poll_later();
    }

    /// The next tick refreshes the directories and devices.
    fn sync_refresh_soon(&self) {
        let mut ps = self.sync.poll_state.get();
        ps.last_refresh_ms = 0;
        self.sync.poll_state.set(ps);
    }

    /// A poll's error: a 429 pauses the page's polling for its Retry-After, any other one for
    /// longer each time (3 s … 1 min; 0.38.0).
    fn sync_poll_failed(&self, e: &SyncFail) {
        let mut ps = self.sync.poll_state.get();
        if let SyncFail::Api(ApiError::RateLimited(s)) = e {
            ps.rate_limited(now_ms(), (*s).min(60));
            self.sync_event(format!("The server asks to wait {s} s"));
        } else {
            let ms = ps.failed(now_ms());
            info!("sync: a poll failed ({e}); the next in {} s", ms / 1000);
        }
        self.sync.poll_state.set(ps);
    }

    fn sync_poll_ok(&self) {
        let mut ps = self.sync.poll_state.get();
        ps.ok();
        self.sync.poll_state.set(ps);
    }

    fn sync_poll_join(&self) {
        let Some(mut n) = self.sync.joining.borrow_mut().take() else { return };
        let Some((account, acc, device)) = self.sync_me() else { return };
        self.sync.busy.set(true);
        self.sync_call(
            "sync-join-poll",
            move |api| {
                let name = format!("Krunk on Windows ({})", crate::ffi::window::windows_build());
                let step = n.poll(api, &acc, &device, &name);
                let finished = match &step {
                    Ok(NStep::Ready) => Some(n.finish(api, acc, &device).and_then(|(j, p)| {
                        let gen = client::state(api)?.keyset_gen.unwrap_or_default();
                        Ok((j, p, gen))
                    })),
                    _ => None,
                };
                (step, finished, n)
            },
            move |b, (step, finished, n)| {
                b.sync.busy.set(false);
                if step.is_ok() {
                    b.sync_poll_ok();
                }
                match (step, finished) {
                    (_, Some(Ok((joined, payload, gen)))) => {
                        let Some((_, _, device)) = b.sync_me() else { return };
                        let me = Me { device_id: device, short: payload.dev_short };
                        *b.sync.state.borrow_mut() = Some(client::new_state(&account, &me, &joined, gen));
                        b.sync_save();
                        if let Some(p) = &joined.pak {
                            b.sync_set_pak(Some(p));
                        }
                        b.sync_event(format!("This device got the keys (passwords: {})", joined.pak.is_some()));
                        b.sync_started();
                        b.set_sync_stage(Stage::On(Some("This device is approved and syncs now.".into())));
                    }
                    (_, Some(Err(e))) => {
                        info!("sync: the keys did not check out ({e})");
                        b.set_sync_stage(Stage::Join { passwords: false, message: Some(fail_text(&e)) });
                    }
                    (Ok(NStep::EnterCode), None) => {
                        *b.sync.joining.borrow_mut() = Some(n);
                        if !matches!(&*b.sync.stage.borrow(), Stage::Joining { enter_code: true, .. }) {
                            b.set_sync_stage(Stage::Joining { enter_code: true, message: None });
                        }
                    }
                    (Ok(NStep::Gone), None) => {
                        b.sync_event("The request to join was cancelled or ran out of time");
                        b.set_sync_stage(Stage::Join {
                            passwords: false,
                            message: Some("The request was cancelled or ran out of time. Ask again.".into()),
                        });
                    }
                    (Ok(_), None) => *b.sync.joining.borrow_mut() = Some(n),
                    (Err(e), None) => {
                        b.sync_poll_failed(&e);
                        *b.sync.joining.borrow_mut() = Some(n);
                        info!("sync: waiting for the approval ({e})");
                    }
                }
            },
        );
    }

    fn sync_poll_approving(&self) {
        let Some((mut a, code, share)) = self.sync.approving.borrow_mut().take() else { return };
        let Some((_, acc, device)) = self.sync_me() else { return };
        let Some(st) = self.sync.state.borrow().clone() else { return };
        let pak = if share { self.sync_pak().map(|p| p.pak) } else { None };
        self.sync.busy.set(true);
        self.sync_call(
            "sync-approve-poll",
            move |api| {
                let step = a.poll(api, &acc, &device);
                let admitted = match &step {
                    // A device that syncs gets the passwords key only (0.21.1); ak_dir stays.
                    Ok(AStep::Confirmed) if a.asked_pak => Some(match pak.as_ref() {
                        Some(p) => a.admit_pak(api, &st, p).map(|()| None),
                        None => Err(SyncFail::BadAnswer("the passwords are locked")),
                    }),
                    Ok(AStep::Confirmed) => Some(a.admit(api, &st, pak.as_ref()).map(Some)),
                    _ => None,
                };
                (step, admitted, a)
            },
            move |b, (step, admitted, a)| {
                b.sync.busy.set(false);
                if step.is_ok() {
                    b.sync_poll_ok();
                }
                match (step, admitted) {
                    (_, Some(Ok(None))) => {
                        b.sync_event("Another device got the passwords key");
                        *b.sync.approving_done.borrow_mut() = Some((a.device.label.clone(), true));
                        b.sync_refresh_soon();
                        b.push_sync();
                    }
                    (_, Some(Ok(Some(pin)))) => {
                        if let Some(st) = b.sync.state.borrow_mut().as_mut() {
                            st.ak = Some(pin);
                        }
                        b.sync_save();
                        b.sync_event(format!("A new device was approved (passwords shared: {share})"));
                        *b.sync.approving_done.borrow_mut() = Some((a.device.label.clone(), false));
                        b.sync_refresh_soon();
                        b.push_sync();
                    }
                    // A 429 while polling: the approval goes on after the wait.
                    (Err(SyncFail::Api(ApiError::RateLimited(sec))), None) => {
                        b.sync_poll_failed(&SyncFail::Api(ApiError::RateLimited(sec)));
                        *b.sync.approving.borrow_mut() = Some((a, code, share));
                    }
                    (_, Some(Err(e))) | (Err(e), None) => {
                        b.sync_event(format!("The device link failed: {}", fail_text(&e)));
                        b.set_sync_stage(Stage::On(Some(fail_text(&e))));
                    }
                    (Ok(AStep::ShowCode(c)), None) => {
                        let changed = code.as_deref() != Some(c.as_str());
                        *b.sync.approving.borrow_mut() = Some((a, Some(c), share));
                        if changed {
                            b.push_sync();
                        }
                    }
                    (Ok(AStep::Gone), None) => {
                        b.sync_event("The device link was cancelled or ran out of time");
                        b.set_sync_stage(Stage::On(Some(
                            "The new device cancelled, or the request ran out of time.".into(),
                        )));
                    }
                    (Ok(_), None) => *b.sync.approving.borrow_mut() = Some((a, code, share)),
                }
            },
        );
    }

    fn sync_poll_approvals(&self) {
        self.sync.busy.set(true);
        self.sync_call("sync-approvals", client::approvals, |b, r| {
            b.sync.busy.set(false);
            match &r {
                Err(e) => b.sync_poll_failed(e),
                Ok(_) => b.sync_poll_ok(),
            }
            if let Ok(list) = r {
                let changed =
                    list.iter().map(|a| &a.approval_id).ne(b.sync.approvals.borrow().iter().map(|a| &a.approval_id));
                *b.sync.approvals.borrow_mut() = list;
                if changed {
                    b.push_sync();
                }
            }
        });
    }

    /// The devices, the state and the keys (following the directories, PROTOCOL §4.4).
    fn sync_poll_refresh(&self) {
        let Some(mut st) = self.sync.state.borrow().clone() else { return };
        let mut pak = self.sync_pak();
        self.sync.busy.set(true);
        self.sync_call(
            "sync-refresh",
            move |api| {
                let r = client::refresh(api, &mut st, pak.as_mut());
                let devices = client::devices(api);
                let server = client::state(api);
                (r, st, pak, devices, server)
            },
            |b, (r, st, pak, devices, server)| {
                b.sync.busy.set(false);
                if let Ok(d) = devices {
                    *b.sync.devices.borrow_mut() = d;
                }
                if let Ok(s) = server {
                    b.sync.rotation_pending.set(s.rotation.ak || s.rotation.pak);
                }
                match r {
                    Ok(Refresh::SelfRevoked) => {
                        info!("sync: this device was removed from sync");
                        b.sync_turn_off(false);
                        b.set_sync_stage(Stage::Off(Some(
                            "This device was removed from sync on another device.".into(),
                        )));
                    }
                    Ok(Refresh::Changed) => {
                        *b.sync.state.borrow_mut() = Some(st);
                        b.sync_save();
                        if let Some(p) = &pak {
                            b.sync_set_pak(Some(p));
                        }
                        b.push_sync();
                    }
                    Ok(Refresh::Unchanged) => {
                        b.sync_poll_ok();
                        b.push_sync();
                    }
                    Err(e) if matches!(&e, SyncFail::Keys(k) if k.is_alarm()) => {
                        let text = fail_text(&e);
                        warning!("sync: security alarm ({e}); writes stopped");
                        if let Some(s) = b.sync.state.borrow_mut().as_mut() {
                            s.alarm = Some(text.clone());
                        }
                        b.sync_save();
                        b.set_sync_stage(Stage::Alarm(text));
                    }
                    Err(e) => {
                        b.sync_poll_failed(&e);
                        info!("sync: refresh skipped ({e})");
                    }
                }
            },
        );
    }
}

impl Browser {
    // ---- the schedule (S7) ------------------------------------------------------------------------

    /// At start: if sync is on here (sync.json exists), the first run is a minute away. Nothing
    /// is sent otherwise.
    pub(super) fn init_sync(&self) {
        if self.sync_is_on() {
            if let Err(e) = self.store.borrow().sync_set_tracking(true) {
                warning!("sync: tracking could not start: {e}");
            }
            self.sched(|s| s.started(now_ms()));
            self.sync_tick_start();
        }
    }

    /// This device just got the keys: local changes are tracked from now on, and the first
    /// sync runs at once.
    fn sync_started(&self) {
        if let Err(e) = self.store.borrow().sync_set_tracking(true) {
            warning!("sync: tracking could not start: {e}");
        }
        self.sched(|s| s.asap(now_ms()));
        self.sync_tick_start();
        self.sync_run();
    }

    /// Changes the schedule (a `Cell`, so never borrowed across a call).
    fn sched<R>(&self, f: impl FnOnce(&mut Schedule) -> R) -> R {
        let mut s = self.sync.sched.get();
        let r = f(&mut s);
        self.sync.sched.set(s);
        r
    }

    /// The next tick runs (a setting, a device, the vault changed); a back-off wait still holds.
    fn sync_soon(&self) {
        self.sched(|s| s.next_run_ms = now_ms());
    }

    /// One line of the sync activity: Settings → Sync shows the last ones, krunk.log has all.
    fn sync_event(&self, text: impl Into<String>) {
        let text = text.into();
        info!("sync: {text}");
        let mut log = self.sync.log.borrow_mut();
        if log.len() == LOG_LEN {
            log.pop_front();
        }
        log.push_back(LogRow { t_ms: now_ms(), text });
    }

    fn sync_copy_log(&self, tab: TabId, req_id: Option<u32>) {
        let rows: Vec<LogRow> = self.sync.log.borrow().iter().cloned().collect();
        let text = format!(
            "Krunk {} sync activity (UTC)\n{}",
            env!("CARGO_PKG_VERSION"),
            lb_core::sync::view::log_text(&rows)
        );
        match self.app() {
            Some(w) if secure::copy_text(w.hwnd(), &text) => self.reply(Some(tab), Event::ok(req_id, ())),
            _ => self.reply(Some(tab), Event::err(req_id, "Could not access the clipboard")),
        }
    }

    /// The vault's generation while it holds logins sync has not sent (and passwords sync).
    fn sync_vault_dirty(&self) -> Option<u64> {
        let v = self.vaults.vault.borrow();
        let vault = v.as_ref()?;
        vault.sync_part().filter(|p| !p.dirty.is_empty())?;
        Some(vault.generation())
    }

    fn sync_tick_start(&self) {
        if !self.sync.ticking.replace(true) {
            self.sync_tick_later();
        }
    }

    fn sync_tick_later(&self) {
        let weak = self.me.clone();
        crate::ffi::cef::post_ui_delayed(TICK_MS, move || {
            if let Some(b) = weak.upgrade() {
                b.sync_tick();
            }
        });
    }

    fn sync_tick(&self) {
        if !self.sync_is_on() {
            self.sync.ticking.set(false);
            return;
        }
        let now = now_ms();
        // A run that never answered (it cannot: every request has a timeout) must not stop
        // sync for good.
        if (self.sync.running.get() || self.sync.busy.get()) && now - self.sync.run_since.get() > RUN_STUCK_MS {
            warning!("sync: a run did not finish in {} min; it is given up", RUN_STUCK_MS / 60_000);
            self.sync_event("A sync step did not finish in 10 minutes and was given up");
            self.sync.running.set(false);
            self.sync.busy.set(false);
        }
        let sched = self.sync.sched.get();
        // Changes made since the last run started (the ones before were in it).
        let changed: Option<i64> = self
            .store
            .borrow()
            .sync_conn()
            .query_row(
                "SELECT min(enqueued_at) FROM sync_queue WHERE collection <> 'tabs' AND enqueued_at >= ?1",
                [sched.last_start_ms],
                |r| r.get(0),
            )
            .ok()
            .flatten();
        if sched.due(now, changed, self.sync_vault_dirty()) {
            self.sync_run();
        }
        self.sync_tick_later();
    }

    /// While a run is in progress and a sync page is open: its step, once a second.
    fn sync_progress_start(&self) {
        if self.sync.progress.replace(true) {
            return;
        }
        self.sync_progress_later();
    }

    fn sync_progress_later(&self) {
        let weak = self.me.clone();
        crate::ffi::cef::post_ui_delayed(1_000, move || {
            if let Some(b) = weak.upgrade() {
                if !b.sync.running.get() {
                    b.sync.progress.set(false);
                    return;
                }
                let step = b.sync.step.load(Ordering::Relaxed);
                if step != b.sync.step_shown.get() {
                    b.push_sync();
                }
                b.sync_progress_later();
            }
        });
    }

    fn sync_set_running(&self, on: bool) {
        self.sync.running.set(on);
        self.sync.step.store(if on { STEP_CONNECTING } else { STEP_IDLE }, Ordering::Relaxed);
        if on {
            self.sync.run_since.set(now_ms());
            self.sync_progress_start();
        }
    }

    fn sync_set_collection(&self, name: &str, on: bool) {
        if !self.sync_is_on() || !COLLECTIONS.iter().any(|(n, _)| *n == name) {
            return;
        }
        let r = {
            let store = self.store.borrow();
            let c = store.sync_conn();
            let mut off = local::off_collections(c);
            off.retain(|n| n != name);
            if !on {
                off.push(name.to_string());
            }
            // Switched back on: everything again (what changed meanwhile merges in).
            local::meta_set(c, "off", &serde_json::to_string(&off).unwrap_or_default()).and_then(|()| {
                if on {
                    local::meta_set(c, "reconcile", "1")
                } else {
                    Ok(())
                }
            })
        };
        if let Err(e) = r {
            warning!("sync: the collection setting could not be saved: {e}");
        }
        info!("sync: {name} {}", if on { "on" } else { "off" });
        self.sync_soon();
        self.push_sync();
    }

    fn sync_rename_device(&self, id: &str, name: &str) {
        let name = name.trim();
        if !self.sync_is_on() || name.is_empty() || name.chars().any(char::is_control) {
            self.push_sync();
            return;
        }
        let known = self.sync.devices.borrow().iter().any(|d| d.id == id && d.revoked_at.is_none());
        if known {
            if let Err(e) = coll::rename_device(self.store.borrow().sync_conn(), id, name, now_ms()) {
                warning!("sync: the device could not be renamed: {e}");
            }
            self.sync_soon();
        }
        self.push_sync();
    }

    /// One sync run on the sync worker, with its own connection to browser.db. Runs never
    /// overlap with each other or with the keys polling of krunk://sync; a trigger during a run
    /// makes one more run after it.
    fn sync_run(&self) {
        if self.sync.running.get() || self.sync.busy.get() {
            self.sync.rerun.set(true);
            return;
        }
        if !matches!(&*self.sync.stage.borrow(), Stage::On(_)) {
            return;
        }
        let Some(mut st) = self.sync.state.borrow().clone() else { return };
        let Some(proxy) = self.sync_proxy() else {
            *self.sync.status.borrow_mut() = Some(SOCKS_TEXT.into());
            if self.sync.paused.replace(Some(SOCKS_TEXT.into())).is_none() {
                self.sync_event("Paused: a SOCKS proxy is set");
            }
            self.sched(|s| s.stopped(now_ms()));
            self.push_sync();
            return;
        };
        *self.sync.paused.borrow_mut() = None;
        self.sync.rerun.set(false);
        let off = local::off_collections(self.store.borrow().sync_conn());
        let db = self.dirs.database();
        let name = format!("Krunk on Windows ({})", crate::ffi::window::windows_build());
        let confirm_rotation = self.sync.confirm_rotation.get();
        // With the vault open, a pending passwords-key rotation (or a rekey left) runs too.
        let mut pak_state =
            if off.iter().any(|c| c == "passwords") || !self.vault_unlocked() { None } else { self.sync_pak() };
        let vault_gen = self.sync_vault_dirty();
        self.sched(|s| s.run_started(now_ms(), vault_gen));
        self.sync_set_running(true);
        self.sync_event("Sync started");
        self.push_sync();
        let step = self.sync.step.clone();
        self.refresh_access(false, move |b, token| match token {
            Err(f) => {
                let e = match f {
                    Failure::SignedOut => SyncFail::Api(ApiError::Unauthorized),
                    _ => SyncFail::Api(ApiError::Offline("no token".into())),
                };
                b.sync_ran(Err(e), None, None);
            }
            Ok(t) => b.serial_job(
                &b.sync.worker,
                move || {
                    let http = WinHttp { proxy, step: Some(step) };
                    let api = Api { http: &http, token: &t, now_ms: now_ms() };
                    let opts = RunOpts { device_name: &name, off: &off, max_rounds: 20, confirm_rotation };
                    let r = lb_core::storage::Store::open(&db)
                        .map_err(|e| SyncFail::Local(e.to_string()))
                        .and_then(|mut store| engine::run(&api, &mut store, &mut st, &opts));
                    let pak_changed = match (&r, pak_state.as_mut()) {
                        (Ok(_), Some(p)) => match lb_core::sync::rotate::pak_maintenance(&api, &mut st, p) {
                            Ok(changed) => changed,
                            Err(e) => {
                                info!("sync: passwords key maintenance skipped ({e})");
                                false
                            }
                        },
                        _ => false,
                    };
                    (r, st, pak_state.filter(|_| pak_changed))
                },
                |b, (r, st, pak)| b.sync_ran(r, Some(st), pak),
            ),
        });
    }

    fn sync_ran(&self, r: Result<Report, SyncFail>, after: Option<SyncState>, pak: Option<PakState>) {
        self.sync_set_running(false);
        let now = now_ms();
        // Sync was turned off (or on anew) meanwhile: the answer belongs to nobody.
        let same = matches!((&*self.sync.state.borrow(), &after), (Some(a), Some(b)) if a.device_id == b.device_id && a.account_id == b.account_id);
        if after.is_some() && !same {
            self.push_sync();
            return;
        }
        // The state is consistent after each step of a run (a rotation's new key, a cursor), so
        // it is kept even when a later step failed.
        if let Some(after) = after {
            *self.sync.state.borrow_mut() = Some(after);
            self.sync_save();
        }
        if let Some(p) = &pak {
            if self.vault_unlocked() {
                self.sync_set_pak(Some(p));
            }
        }
        match r {
            Ok(report) => {
                *self.sync.last_error.borrow_mut() = None;
                self.sync.last_ok_ms.set(Some(now));
                self.sync.rotation_pending.set(report.frozen);
                *self.sync.status.borrow_mut() =
                    report.frozen.then(|| "Securing your account after a device was removed…".to_string());
                if let Some(e) = report.rotated {
                    self.sync_event(format!("Rotated the account key (epoch {e})"));
                    self.sync.confirm_rotation.set(false);
                }
                *self.sync.confirm_devices.borrow_mut() = report.confirm.clone();
                if !report.confirm.is_empty() {
                    *self.sync.status.borrow_mut() =
                        Some("A removed device had added another device. Check the list below.".into());
                }
                self.sync_event(format!(
                    "Sync done: {} in, {} out{}{}",
                    report.pulled,
                    report.pushed,
                    if report.conflicts > 0 { format!(", {} merged", report.conflicts) } else { String::new() },
                    if report.queue_left > 0 {
                        format!(", {} left for the next run", report.queue_left)
                    } else {
                        String::new()
                    },
                ));
                info!(
                    "sync: run done (pulled {}, pushed {}, conflicts {}, full {}, frozen {}, left {}, passwords waiting {})",
                    report.pulled,
                    report.pushed,
                    report.conflicts,
                    report.full,
                    report.frozen,
                    report.queue_left,
                    report.pak_waiting
                );
                self.sync_apply_changes(&report);
                if !self.sync_pak_run() {
                    let again = report.queue_left > 0 || self.sync.rerun.replace(false);
                    self.sched(|s| s.succeeded(now, again));
                }
            }
            Err(e) => {
                let text = self.sync_run_failed(&e, now);
                *self.sync.status.borrow_mut() = Some(text);
            }
        }
        self.push_sync();
    }

    // ---- passwords (S8): only while the vault is unlocked -------------------------------------------

    /// After an AK run: the PAK collections. The vault's logins are copied here; encrypting,
    /// the exchange and the merge run on the sync worker; only the result is written into the
    /// vault here (0.38.0: 0.37.0 merged on this thread and froze with many old tombstones).
    /// `false`: nothing started.
    fn sync_pak_run(&self) -> bool {
        let off = local::off_collections(self.store.borrow().sync_conn());
        if off.iter().any(|c| c == "passwords") || !self.vault_unlocked() {
            return false;
        }
        let Some(pak_state) = self.sync_pak() else { return false };
        let Some(st) = self.sync.state.borrow().clone() else { return false };
        let Ok(acc) = st.account_bytes() else { return false };
        let never = self.store.borrow().never_save_list().unwrap_or_default();
        let snap = {
            let v = self.vaults.vault.borrow();
            let Some(vault) = v.as_ref() else { return false };
            pak::Snapshot::of(vault)
        };
        let Some(proxy) = self.sync_proxy() else { return false };
        let generation = snap.generation;
        let primed = pak_state.book.primed;
        let dev = st.dev_short;
        let mut hlc = Hlc::new(st.hlc);
        self.sync_set_running(true);
        let step = self.sync.step.clone();
        self.refresh_access(false, move |b, token| match token {
            Err(_) => {
                b.sync_set_running(false);
                b.sched(|s| s.succeeded(now_ms(), false));
                b.push_sync();
            }
            Ok(t) => b.serial_job(
                &b.sync.worker,
                move || {
                    let http = WinHttp { proxy, step: Some(step.clone()) };
                    let api = Api { http: &http, token: &t, now_ms: now_ms() };
                    let mut pak_state = pak_state;
                    let started = std::time::Instant::now();
                    let r = pak::prepare(&snap, &pak_state, &never, &acc, dev, &mut hlc, now_ms())
                        .and_then(|out| {
                            let ex = pak::exchange(&api, pak_state.book.pull_seq, &out.writes)?;
                            step.store(STEP_MERGING, Ordering::Relaxed);
                            pak::merge(&snap, &mut pak_state, never, &acc, out, ex, &mut hlc, now_ms())
                        })
                        .map(|m| (m, pak_state, hlc));
                    (r, started.elapsed().as_millis() as u64)
                },
                move |b, (r, took_ms)| b.sync_pak_ran(r, generation, primed, took_ms),
            ),
        });
        true
    }

    fn sync_pak_ran(
        &self,
        r: Result<(pak::Merged, PakState, Hlc), SyncFail>,
        generation: u64,
        primed: bool,
        took_ms: u64,
    ) {
        self.sync_set_running(false);
        let now = now_ms();
        let (merged, pak_state, hlc) = match r {
            Ok(x) => x,
            Err(e) => {
                self.sync_event(format!("Passwords sync failed: {}", fail_text(&e)));
                info!("sync: passwords run failed ({e})");
                if matches!(&e, SyncFail::Keys(k) if k.is_alarm()) {
                    let text = self.sync_run_failed(&e, now);
                    *self.sync.status.borrow_mut() = Some(text);
                } else {
                    self.sched(|s| s.succeeded(now, false));
                }
                self.push_sync();
                return;
            }
        };
        // Turned off meanwhile: nothing is merged (the next run catches up).
        if !self.sync_is_on() {
            self.push_sync();
            return;
        }
        let finished = {
            let store = self.store.borrow();
            let mut v = self.vaults.vault.borrow_mut();
            match v.as_mut() {
                // Locked meanwhile: the next run with the vault open catches up.
                None => None,
                // A login was saved meanwhile: the merge saw the logins before it. Dropped; the
                // next run (at once) merges again (what was pushed comes back as a conflict).
                Some(vault) if vault.generation() != generation => Some(Err(None)),
                Some(vault) => Some(pak::apply(vault, &pak_state, &store, merged, &Dpapi).map_err(Some)),
            }
        };
        let again = match finished {
            None => false,
            Some(Ok(rep)) => {
                if let Some(st) = self.sync.state.borrow_mut().as_mut() {
                    st.hlc = st.hlc.max(hlc.last());
                }
                self.sync_save();
                self.sync_event(format!(
                    "Passwords done: {} in, {} out{} ({} ms)",
                    rep.pulled,
                    rep.pushed,
                    if rep.conflicts > 0 { format!(", {} merged", rep.conflicts) } else { String::new() },
                    took_ms
                ));
                info!(
                    "sync: passwords done (pulled {}, pushed {}, conflicts {}, skipped {}, frozen {}, {} ms)",
                    rep.pulled, rep.pushed, rep.conflicts, rep.skipped, rep.frozen, took_ms
                );
                if rep.passwords || rep.addresses {
                    self.push_vault_state();
                }
                // The first run only pulled: what is left here goes up soon (a few times at most).
                !primed || rep.conflicts > 0 || !pak_state.book.addresses_primed
            }
            Some(Err(None)) => {
                self.sync_event("Passwords changed during the run; merging again");
                true
            }
            Some(Err(Some(e))) => {
                warning!("sync: passwords could not be merged ({e})");
                self.sync_event(format!("Passwords could not be merged: {}", fail_text(&e)));
                if matches!(&e, SyncFail::Keys(k) if k.is_alarm()) {
                    let text = self.sync_run_failed(&e, now);
                    *self.sync.status.borrow_mut() = Some(text);
                }
                false
            }
        };
        let again = again || self.sync.rerun.replace(false);
        self.sched(|s| s.succeeded(now, again));
        self.push_sync();
    }

    /// What the schedule does after a failed run, and the status line for it.
    fn sync_run_failed(&self, e: &SyncFail, now: i64) -> String {
        // The kind of failure; the wait comes from the schedule's back-off (≥ 1 min).
        let next = match e {
            SyncFail::Api(api) => sapi::next_step(api, &mut Backoff::default()),
            SyncFail::Local(_) | SyncFail::BadAnswer(_) => sapi::Next::RetryIn(0),
            SyncFail::Keys(k) if !k.is_alarm() => sapi::Next::RetryIn(0),
            SyncFail::Keys(_) | SyncFail::Reset => sapi::Next::Stop,
        };
        let text = match (e, next) {
            (SyncFail::Keys(k), _) if k.is_alarm() => {
                let text = fail_text(e);
                warning!("sync: security alarm during a run ({e}); writes stopped");
                if let Some(s) = self.sync.state.borrow_mut().as_mut() {
                    s.alarm = Some(text.clone());
                }
                self.sync_save();
                *self.sync.stage.borrow_mut() = Stage::Alarm(text.clone());
                self.sched(|s| s.stopped(now));
                *self.sync.paused.borrow_mut() = Some(text.clone());
                text
            }
            (SyncFail::Reset, _) => {
                self.sched(|s| s.stopped(now));
                "Sync was reset from another device. Turn sync off and on again on this device.".into()
            }
            (_, sapi::Next::RetryIn(hint)) => {
                let hint = matches!(e, SyncFail::Api(ApiError::RateLimited(_))).then_some(hint);
                let ms = self.sched(|s| s.failed(now, hint));
                let min = (ms + 59_999) / 60_000;
                match e {
                    SyncFail::Api(ApiError::Offline(_)) => format!("Offline — will retry in {min} min"),
                    // The reason too (0.22.0): the bare retry line hid what failed.
                    _ => format!("{} Sync will try again in {min} min.", fail_text(e)),
                }
            }
            (_, sapi::Next::SignedOut) => {
                self.sched(|s| s.stopped(now));
                let text: String =
                    "This device is signed out of the Krunk account. Sign in again in Settings → Account.".into();
                *self.sync.paused.borrow_mut() = Some(text.clone());
                text
            }
            (_, sapi::Next::Frozen) => {
                self.sched(|s| s.stopped(now));
                self.sync.rotation_pending.set(true);
                "Securing your account after a device was removed…".into()
            }
            (_, sapi::Next::Reconcile) => {
                // A full catch-up at once (a few times at most, then the regular pace).
                self.sched(|s| s.succeeded(now, true));
                "Catching up…".into()
            }
            (_, sapi::Next::Stop) => {
                self.sched(|s| s.stopped(now));
                fail_text(e)
            }
        };
        self.sync_event(format!("Sync failed: {text} ({e})"));
        // While waiting to retry, the page shows the time itself: the reason alone.
        let retry = matches!(next, sapi::Next::RetryIn(_)) && !matches!(e, SyncFail::Keys(k) if k.is_alarm());
        *self.sync.last_error.borrow_mut() = Some(if retry { fail_text(e) } else { text.clone() });
        text
    }

    /// What a run changed here reaches the open windows and pages.
    fn sync_apply_changes(&self, r: &Report) {
        let ch = r.changed;
        if ch.settings {
            let loaded = self.store.borrow().load_settings();
            match loaded {
                Ok(mut new) if new.validate().is_ok() => {
                    new.sync_protection();
                    let old = std::mem::replace(&mut *self.settings.borrow_mut(), new.clone());
                    self.apply_settings(&old, &new);
                }
                Ok(_) => warning!("sync: synced settings did not validate; they apply after a restart"),
                Err(e) => warning!("sync: settings could not be read: {e}"),
            }
        }
        if ch.bookmarks {
            self.send_bookmarks_bar();
            self.send_nav();
        }
        if ch.pins {
            self.push_ntp_config();
        }
    }
}

impl Browser {
    /// "Finish securing" (S9): a new escrow anchor at the rotated heads, with the passphrase or
    /// the recovery key (Argon2id on a worker).
    fn sync_finish_securing(&self, secret: lb_core::secret::Secret, recovery: bool) {
        if !matches!(&*self.sync.stage.borrow(), Stage::On(_)) || self.sync.running.get() || self.sync.busy.get() {
            return;
        }
        let Some(mut st) = self.sync.state.borrow().clone() else { return };
        let mut pak = if self.vault_unlocked() { self.sync_pak() } else { None };
        let secret = Zeroizing::new(secret.to_string());
        let recovery = recovery || secret.trim().to_ascii_uppercase().starts_with("KRNK-");
        if !secret_shaped(&secret, recovery) {
            *self.sync.status.borrow_mut() = Some(NOT_A_SECRET.into());
            self.push_sync();
            return;
        }
        let secret = if recovery { SyncSecret::RecoveryKey(secret) } else { SyncSecret::Passphrase(secret) };
        // `busy` keeps runs and the keys polling away while the directories change.
        self.sync.busy.set(true);
        *self.sync.status.borrow_mut() = Some("Checking your passphrase or recovery key…".into());
        self.push_sync();
        self.sync_call(
            "sync-finish-securing",
            move |api| {
                let r = client::finish_securing(api, &mut st, pak.as_mut(), &secret);
                (r, st, pak)
            },
            |b, (r, st, pak)| {
                b.sync.busy.set(false);
                match r {
                    Ok(()) => {
                        *b.sync.state.borrow_mut() = Some(st);
                        b.sync_save();
                        if let Some(p) = &pak {
                            b.sync_set_pak(Some(p));
                        }
                        info!("sync: finished securing (new anchor)");
                        *b.sync.status.borrow_mut() = None;
                        b.set_sync_stage(Stage::On(Some("Your account is secured with the new keys.".into())));
                    }
                    Err(e) => {
                        info!("sync: finish securing failed ({e})");
                        *b.sync.status.borrow_mut() = None;
                        if matches!(&e, SyncFail::Keys(k) if k.is_alarm()) {
                            let text = b.sync_run_failed(&e, now_ms());
                            *b.sync.status.borrow_mut() = Some(text);
                            b.push_sync();
                        } else {
                            b.set_sync_stage(Stage::On(Some(fail_text(&e))));
                        }
                    }
                }
            },
        );
    }
}
