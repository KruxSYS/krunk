//! [`View`]: one CEF browser hosted as a child window (the shell strip, the
//! popup, or a tab), with the operations and events the host needs.
//!
//! A view is created first (so the host can register its event callbacks)
//! and then started; CEF reports the browser asynchronously. Calls made in
//! between (bounds, visibility, navigation, close) are remembered and applied
//! when it arrives. Callbacks are looked up through a thread-local registry
//! by a key that the browser's client carries, so a view the host has dropped
//! simply stops receiving events.

use super::client;
use super::net::RequestPolicy;
use super::renderer::TO_PAGE;
use cef::*;
use lb_core::zoom;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    IsWindowVisible, SetWindowPos, ShowWindow, HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SW_HIDE, SW_SHOW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_TABSTOP,
};
use zeroize::Zeroizing;

/// What a view is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The browser chrome (tab strip, address bar).
    Shell,
    /// Menus, the shield panel and prompts.
    Popup,
    /// Web content and the built-in pages.
    Tab,
}

/// The context menu of a view's page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Menu {
    /// None: the browser's own UI (the shell, the popup, extension popups, the macro runner).
    None,
    /// The page menu (tabs): the engine's items plus Krunk's, "Inspect" last.
    Page,
    /// The page menu without what belongs to a page (0.16.0, the AI panel): the engine's
    /// editing items, the link, image and search items; no Back, Forward, Print, "View page
    /// source" or "Inspect" (`lb_core::page_menu`). Nothing applicable: no menu.
    Panel,
}

/// Content scripts for a tab's renderer (passed at creation).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Scripts {
    /// Generic cosmetic filtering: report class names and ids (main frame).
    pub page_tokens: bool,
    /// Login form detection and fill (main frame).
    pub login: bool,
    /// Report whether the page plays audio (all frames).
    pub audio: bool,
    /// The pointer-lock shim (all frames).
    pub pointer_lock: bool,
    /// The `Notification.requestPermission` shim (main frame; Krunk 0.6.0).
    pub notify: bool,
    /// The page's videos for Picture-in-Picture (main frame; Krunk 0.6.0).
    pub media: bool,
}

impl Scripts {
    pub(super) fn to_dictionary(self) -> Option<DictionaryValue> {
        let d = dictionary_value_create()?;
        for (k, v) in [
            ("tokens", self.page_tokens),
            ("login", self.login),
            ("audio", self.audio),
            ("plock", self.pointer_lock),
            ("notify", self.notify),
            ("media", self.media),
        ] {
            d.set_bool(Some(&CefString::from(k)), i32::from(v));
        }
        Some(d)
    }

    pub(super) fn from_dictionary(d: &DictionaryValue) -> Scripts {
        let get = |k: &str| d.bool(Some(&CefString::from(k))) == 1;
        Scripts {
            page_tokens: get("tokens"),
            login: get("login"),
            audio: get("audio"),
            pointer_lock: get("plock"),
            notify: get("notify"),
            media: get("media"),
        }
    }
}

/// How to create a view.
pub struct ViewOptions {
    pub role: Role,
    /// The page's context menu (its commands go to the view's menu events).
    pub menu: Menu,
    /// Use the in-memory private profile.
    pub private: bool,
    pub scripts: Scripts,
    /// Colour behind the page while it loads (0xAARRGGBB; 0 = white).
    pub background: u32,
    /// Network policy (tabs).
    pub policy: Option<Arc<dyn RequestPolicy>>,
}

/// A key press seen before the page gets it.
#[derive(Debug, Clone, Copy)]
pub struct KeyPress {
    pub vk: u32,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub repeat: bool,
}

/// A top-level navigation about to start.
#[derive(Debug, Clone)]
pub struct NavigationStart {
    pub url: String,
    /// The server redirected an earlier navigation to `url`.
    pub redirected: bool,
    /// 0.36.0: the engine reports a user gesture for it (a link the user clicked).
    pub user_gesture: bool,
    /// 0.36.0: back/forward, a reload or a load through the API (not started by the page).
    pub browser_initiated: bool,
}

/// The engine refused a site's certificate for a main-frame navigation.
#[derive(Debug, Clone)]
pub struct CertErrorSeen {
    pub url: String,
    /// The engine's net error (`ERR_CERT_*`).
    pub error: i32,
    /// The leaf certificate's SHA-256 (lower-case hex), when the engine sent it.
    pub sha256: Option<String>,
    /// False when the engine allows no exception (HSTS, pinned keys: no callback).
    pub overridable: bool,
}

/// Loading state of the top-level document.
#[derive(Debug, Clone, Copy)]
pub struct LoadingState {
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
}

/// The frame a message came from, as reported by the engine.
#[derive(Debug, Clone)]
pub struct MessageSource {
    /// The frame's committed URL.
    pub url: String,
    pub main_frame: bool,
    /// The engine's identifier of the sending frame (for a reply to that frame).
    pub frame_id: String,
}

/// Where the page context menu opens a link or a selected address (0.15.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenIn {
    Tab,
    Window,
    PrivateTab,
    /// "Copy link address".
    CopyAddress,
    /// "Copy clean link" (0.35.0).
    CopyCleanLink,
}

/// A page asked for a new window (`window.open`, `target=_blank`).
#[derive(Debug, Clone)]
pub struct NewWindow {
    pub url: String,
    /// `false` for background tabs (middle click, Ctrl+click).
    pub foreground: bool,
}

/// A download about to start. Dropping it without [`DownloadStart::accept`]
/// cancels the download.
pub struct DownloadStart {
    pub id: u32,
    pub url: String,
    /// The address the download was asked for, before redirects (0.12.2).
    pub original_url: String,
    pub suggested_name: String,
    /// The response's MIME type (0.11.3: PDFs open in the viewer).
    pub mime: String,
    pub total: Option<i64>,
    /// The engine resumed this download from an earlier session (it already has bytes, or it
    /// started before this launch): Chromium continues downloads it still had running when
    /// the browser closed.
    pub from_earlier_session: bool,
    pub(super) callback: BeforeDownloadCallback,
}

impl DownloadStart {
    /// Starts the download into `path` (full file path).
    pub fn accept(self, path: &Path) {
        self.callback.cont(Some(&CefString::from(path.to_string_lossy().as_ref())), 0);
    }
}

/// State of a download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadStatus {
    InProgress,
    Paused,
    Completed,
    Cancelled,
    /// Chromium's `DownloadInterruptReason`.
    Interrupted(i32),
}

/// Progress or state change of a download.
pub struct DownloadUpdate {
    pub id: u32,
    pub received: i64,
    pub total: Option<i64>,
    pub path: PathBuf,
    pub status: DownloadStatus,
    pub control: DownloadControl,
}

/// Cancel, pause or resume a running download.
#[derive(Clone)]
pub struct DownloadControl(pub(super) DownloadItemCallback);

impl DownloadControl {
    pub fn cancel(&self) {
        self.0.cancel();
    }
    pub fn pause(&self) {
        self.0.pause();
    }
    pub fn resume(&self) {
        self.0.resume();
    }
}

/// Which kinds of profile data to clear.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClearKinds {
    pub cookies: bool,
    pub cache: bool,
    pub site_data: bool,
}

/// An optional event callback. Taken out while it runs, so a callback that
/// triggers its own event again (re-entrancy) is skipped, not a panic.
pub(super) struct Slot<F: ?Sized>(RefCell<Option<Box<F>>>);

impl<F: ?Sized> Default for Slot<F> {
    fn default() -> Self {
        Slot(RefCell::new(None))
    }
}

impl<F: ?Sized> Slot<F> {
    fn set(&self, f: Box<F>) {
        *self.0.borrow_mut() = Some(f);
    }

    pub(super) fn with<R>(&self, call: impl FnOnce(&mut F) -> R) -> Option<R> {
        let mut f = self.0.borrow_mut().take()?;
        let r = call(&mut f);
        let mut slot = self.0.borrow_mut();
        if slot.is_none() {
            *slot = Some(f);
        }
        Some(r)
    }
}

type NewWindowFn = dyn FnMut(&NewWindow) -> Option<(View, HWND)>;
/// Result of a DevTools protocol call: the result object, or the error.
pub type DevToolsResult = Result<serde_json::Value, String>;
type DevToolsDone = Box<dyn FnOnce(DevToolsResult)>;
/// Where "Inspect" was chosen (view coordinates, DIP), if at an element.
pub type InspectAt = Option<(i32, i32)>;
/// The docked DevTools' place (x, y, width, height) and visibility, kept until it exists.
type DevToolsPlace = (Option<(i32, i32, i32, i32)>, Option<bool>);
/// A DevTools call that gets no answer in this time fails.
const DEVTOOLS_TIMEOUT_MS: i64 = 10_000;
type MessageFn = dyn FnMut(&MessageSource, &str);
type DevToolsEventFn = Rc<RefCell<dyn FnMut(&str, &serde_json::Value)>>;
type DevToolsListener = (u32, &'static [&'static str], DevToolsEventFn);
type SearchLabelFn = dyn FnMut(&str) -> Option<String>;

#[derive(Default)]
pub(super) struct Events {
    pub before_browse: Slot<dyn FnMut(&NavigationStart) -> bool>,
    /// A certificate error: return true to continue past it (an exception the user made).
    pub cert_error: Slot<dyn FnMut(&CertErrorSeen) -> bool>,
    pub loading: Slot<dyn FnMut(LoadingState)>,
    pub load_finished: Slot<dyn FnMut(Option<i32>)>,
    pub load_start: Slot<dyn FnMut()>,
    pub address: Slot<dyn FnMut(String)>,
    pub title: Slot<dyn FnMut(String)>,
    /// The page's status text (the address of the link under the mouse, or empty).
    pub status: Slot<dyn FnMut(String)>,
    pub favicon: Slot<dyn FnMut(Vec<u8>)>,
    pub new_window: Slot<NewWindowFn>,
    pub open_tab: Slot<dyn FnMut(String, bool)>,
    pub key: Slot<dyn FnMut(KeyPress) -> bool>,
    /// 0.36.0 (bounce trackers): the user interacted with the page (a key while it has the
    /// focus, a link or popup opened with a gesture).
    pub user_activation: Slot<dyn FnMut()>,
    pub got_focus: Slot<dyn FnMut()>,
    pub set_focus: Slot<dyn FnMut(bool) -> bool>,
    pub message: Slot<MessageFn>,
    pub find: Slot<dyn FnMut(i32, i32)>,
    pub download_start: Slot<dyn FnMut(DownloadStart)>,
    pub download_update: Slot<dyn FnMut(DownloadUpdate)>,
    pub created: Slot<dyn FnMut()>,
    pub crashed: Slot<dyn FnMut(String)>,
    pub audio: Slot<dyn FnMut(bool)>,
    /// 0.20.1: media is playing in some frame, with or without sound.
    pub media: Slot<dyn FnMut(bool)>,
    /// A frame's pointer-lock message: (frame identifier, JSON).
    pub pointer: Slot<dyn FnMut(String, String)>,
    /// 0.26.0 load trace: a page context's start cost (µs scriptlets, µs page scripts).
    pub perf_ctx: Slot<dyn FnMut(u32, u32)>,
    /// 0.30.0: a message from the engine's cast bridge: (name, JSON).
    pub cast: Slot<dyn FnMut(String, String)>,
    pub fullscreen: Slot<dyn FnMut(bool)>,
    /// "Inspect" in the page's context menu, at this point of the page (DIP).
    pub inspect: Slot<dyn FnMut(InspectAt)>,
    /// The docked DevTools opened (true) or closed.
    pub devtools: Slot<dyn FnMut(bool)>,
    /// The engine asks for a permission (Krunk 0.5.0: local network; 0.6.0: every type):
    /// the prompt id, the requesting origin and the request bits.
    pub permission: Slot<dyn FnMut(u64, String, u32)>,
    /// The engine withdrew a permission prompt (the page navigated away).
    pub permission_gone: Slot<dyn FnMut(u64)>,
    /// `getUserMedia` / `getDisplayMedia` (Krunk 0.6.0): the request id, the origin and the
    /// media access bits.
    pub media_access: Slot<dyn FnMut(u64, String, u32)>,
    /// The page started or stopped using the camera (video) / the microphone (audio).
    pub media_use: Slot<dyn FnMut(bool, bool)>,
    /// A site asks for HTTP authentication (0.8.0); the responder answers it once.
    pub auth: Slot<dyn FnMut(AuthChallenge, AuthResponder)>,
    /// The main frame finished loading with this HTTP status (0.8.0).
    pub load_end: Slot<dyn FnMut(i32)>,
    /// The page stopped responding (true, after about 15 s without handling input) or
    /// recovered / ended (false) (0.11.0).
    pub unresponsive: Slot<dyn FnMut(bool)>,
    /// "View page source" in the page's context menu (0.11.0): the page's address.
    pub view_source: Slot<dyn FnMut(String)>,
    /// The label of "Search <engine> for …" for a selection (0.11.0), `None` for none.
    pub search_label: Slot<SearchLabelFn>,
    /// That item was chosen: the selected text.
    pub search_selection: Slot<dyn FnMut(String)>,
    /// "Open in new tab/window/private tab" for a link or a selected address (0.15.2).
    pub open_selection: Slot<dyn FnMut(OpenIn, String)>,
    /// A page's JavaScript dialog (0.12.4); the host answers it through the responder.
    pub js_dialog: Slot<dyn FnMut(JsDialogRequest, JsDialogResponder)>,
    /// The engine dropped the page's open dialog (navigation, close): hide it unanswered.
    pub js_dialog_reset: Slot<dyn FnMut()>,
    /// An image item of the context menu was chosen (0.12.2): the image's address.
    pub image_menu: Slot<dyn FnMut(lb_core::image_menu::ImageAction, String)>,
    /// The context menu is for a video (0.22.0): the Picture-in-Picture item's label, `None`
    /// hides it.
    pub pip_label: Slot<dyn FnMut() -> Option<String>>,
    /// The Picture-in-Picture item was chosen: the menu's point (view DIP) and the video's
    /// address.
    pub pip_menu: Slot<dyn FnMut(i32, i32, String)>,
    /// 0.30.0: whether the page menu offers "Cast…" (casting on), and the item chosen.
    pub cast_enabled: Slot<dyn FnMut() -> bool>,
    pub cast_menu: Slot<dyn FnMut()>,
}

/// An HTTP authentication challenge of a site (0.8.0): Basic or Digest from a server, never a
/// proxy (those are refused as before). `realm` is the server's text, untrusted.
#[derive(Debug, Clone)]
pub struct AuthChallenge {
    pub origin_url: String,
    pub realm: String,
    pub scheme: String,
}

/// How long a held HTTP authentication callback may wait for an answer (0.22.0). A challenge
/// that waits for a background tab or a hidden dialog holds its request, and with it a
/// connection of the engine's per-host pool; after this it is refused by the watchdog.
pub const AUTH_TIMEOUT_MS: i64 = 120_000;

/// The callback slot an [`AuthResponder`] and its watchdog share: whoever takes it first answers.
#[derive(Clone)]
struct AuthSlot(Arc<Mutex<Option<cef::AuthCallback>>>);

// SAFETY: CEF's auth callback is a reference-counted object whose Continue and Cancel may be
// called on any thread; the slot only moves it between the IO and UI threads, behind a mutex.
unsafe impl Send for AuthSlot {}
unsafe impl Sync for AuthSlot {}

impl AuthSlot {
    fn take(&self) -> Option<cef::AuthCallback> {
        self.0.lock().ok().and_then(|mut s| s.take())
    }
}

/// Answers an HTTP authentication challenge exactly once. Dropped without an answer, it
/// cancels (the page then shows the server's 401 page). Unanswered after [`AUTH_TIMEOUT_MS`],
/// the watchdog cancels it (0.22.0).
pub struct AuthResponder(AuthSlot);

impl AuthResponder {
    pub(super) fn new(cb: cef::AuthCallback) -> AuthResponder {
        let slot = AuthSlot(Arc::new(Mutex::new(Some(cb))));
        let watchdog = slot.clone();
        super::post_io_delayed(AUTH_TIMEOUT_MS, move || {
            use cef::ImplAuthCallback;
            if let Some(cb) = watchdog.take() {
                crate::log::warning!("http auth: a sign-in waited {} s unanswered; refused", AUTH_TIMEOUT_MS / 1000);
                cb.cancel();
            }
        });
        AuthResponder(slot)
    }

    /// Still waiting (neither answered nor refused by the watchdog)?
    pub fn is_live(&self) -> bool {
        self.0 .0.lock().is_ok_and(|s| s.is_some())
    }

    pub fn answer(self, username: &str, password: &str) {
        use cef::ImplAuthCallback;
        if let Some(cb) = self.0.take() {
            cb.cont(Some(&cef::CefString::from(username)), Some(&cef::CefString::from(password)));
        }
    }

    pub fn cancel(self) {
        use cef::ImplAuthCallback;
        if let Some(cb) = self.0.take() {
            cb.cancel();
        }
    }
}

impl Drop for AuthResponder {
    fn drop(&mut self) {
        use cef::ImplAuthCallback;
        if let Some(cb) = self.0.take() {
            cb.cancel();
        }
    }
}

/// A page's JavaScript dialog (0.12.4, `lb_core::js_dialog`): what it asks, raw from the page.
#[derive(Debug, Clone)]
pub struct JsDialogRequest {
    pub kind: lb_core::js_dialog::JsDialogKind,
    pub origin_url: String,
    pub message: String,
    pub default_text: String,
}

/// Answers a page's dialog exactly once. Dropped without an answer, it gives the answer for a
/// dialog nobody saw (`JsDialogKind::unseen_answer`: leaving goes ahead): the page never waits
/// for a dialog that isn't there, and never keeps the user on it with one.
pub struct JsDialogResponder {
    cb: Option<cef::JsdialogCallback>,
    kind: lb_core::js_dialog::JsDialogKind,
}

impl JsDialogResponder {
    pub(super) fn new(cb: cef::JsdialogCallback, kind: lb_core::js_dialog::JsDialogKind) -> JsDialogResponder {
        JsDialogResponder { cb: Some(cb), kind }
    }

    pub fn answer(mut self, accept: bool, text: &str) {
        if let Some(cb) = self.cb.take() {
            use cef::ImplJsdialogCallback;
            cb.cont(std::os::raw::c_int::from(accept), Some(&cef::CefString::from(text)));
        }
    }

    /// The user dismissed the prompt (Esc, a click elsewhere): alert acknowledged, everything
    /// else refused (the page stays).
    pub fn dismiss(mut self) {
        if let Some(cb) = self.cb.take() {
            use cef::ImplJsdialogCallback;
            cb.cont(std::os::raw::c_int::from(self.kind.dismissed_answer()), Some(&cef::CefString::from("")));
        }
    }

    /// The engine dropped the dialog itself (the page navigated or closed): nothing to answer.
    pub fn disarm(mut self) {
        self.cb.take();
    }
}

impl Drop for JsDialogResponder {
    fn drop(&mut self) {
        if let Some(cb) = self.cb.take() {
            use cef::ImplJsdialogCallback;
            cb.cont(std::os::raw::c_int::from(self.kind.unseen_answer()), Some(&cef::CefString::from("")));
        }
    }
}

impl std::fmt::Debug for JsDialogResponder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "JsDialogResponder({:?})", self.kind)
    }
}

impl std::fmt::Debug for AuthResponder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthResponder")
    }
}

/// Remembered until the browser exists.
#[derive(Default)]
struct Pending {
    bounds: Option<(i32, i32, i32, i32)>,
    visible: Option<bool>,
    /// 0.15.0: shown beneath this window (`View::show_beneath`) once the browser exists.
    beneath: Option<isize>,
    url: Option<String>,
    focus: bool,
    close: bool,
}

pub(super) struct ViewInner {
    /// The renderer's process id (reported by the renderer; 0 until then).
    pub(super) renderer_pid: Cell<u32>,
    /// The engine's answer to "this page isn't responding" (0.11.0): wait or end the page.
    pub(super) hang: RefCell<Option<cef::UnresponsiveProcessCallback>>,
    pub key: u64,
    pub role: Role,
    pub menu: Menu,
    pub private: bool,
    pub scripts: Scripts,
    pub background: u32,
    pub policy: Option<Arc<dyn RequestPolicy>>,
    browser: RefCell<Option<Browser>>,
    pending: RefCell<Pending>,
    started: Cell<bool>,
    closed: Cell<bool>,
    /// Net error of the current load cycle (reported when loading stops).
    pub load_error: Cell<Option<i32>>,
    /// The certificate error of the latest navigation (the engine cancelled it), until the
    /// next navigation starts: the lock popup explains it.
    pub cert_error: RefCell<Option<lb_core::certinfo::SslReport>>,
    /// Frames (by identifier) that report playing audio.
    audible_frames: RefCell<std::collections::HashSet<String>>,
    /// Frames that play media without sound (0.20.1).
    silent_frames: RefCell<std::collections::HashSet<String>>,
    /// A tab view out of sight (0.7.4): its window stays shown, outside the frame's client
    /// area, instead of being hidden (see `set_visible`).
    parked: Cell<bool>,
    /// The place the layout gave the view (child-window pixels).
    bounds: Cell<Option<(i32, i32, i32, i32)>>,
    /// Open permission prompts the host still has to answer, by prompt id: the engine's
    /// callback and the requesting origin.
    pub(super) permission_prompts: RefCell<std::collections::HashMap<u64, (PermissionPromptCallback, String)>>,
    /// Media access requests waiting for the host's answer: the callback and the bits asked.
    pub(super) media_prompts: RefCell<std::collections::HashMap<u64, (MediaAccessCallback, u32)>>,
    pub(super) media_next: Cell<u64>,
    devtools_id: Cell<i32>,
    /// DevTools protocol calls in flight: method (for error logs) and the
    /// callback waiting for the result, if any.
    devtools_calls: RefCell<HashMap<i32, (String, Option<DevToolsDone>)>>,
    /// The DevTools events the listener handles; others are not parsed (0.10.0).
    /// DevTools event listeners (0.12.0: extensions, userscripts and the agent each have
    /// their own): an id, the methods it wants and the callback.
    devtools_listeners: RefCell<Vec<DevToolsListener>>,
    devtools_listener_id: Cell<u32>,
    devtools_observer: RefCell<Option<Registration>>,
    /// The docked DevTools browser, once it exists, and its place until then.
    devtools: RefCell<Option<Browser>>,
    devtools_pending: Cell<DevToolsPlace>,
    pub ev: Events,
}

thread_local! {
    static VIEWS: RefCell<HashMap<u64, Weak<ViewInner>>> = RefCell::new(HashMap::new());
    static NEXT_KEY: Cell<u64> = const { Cell::new(1) };
}

/// The live view registered under `key` (UI thread).
pub(super) fn lookup(key: u64) -> Option<Rc<ViewInner>> {
    VIEWS.with(|v| v.borrow().get(&key).and_then(Weak::upgrade))
}

impl Drop for ViewInner {
    fn drop(&mut self) {
        let _ = VIEWS.try_with(|v| v.borrow_mut().remove(&self.key));
        // Waiting DevTools calls fail (later, not inside whatever dropped us).
        for (_, (_, done)) in self.devtools_calls.borrow_mut().drain() {
            if let Some(d) = done {
                super::post_ui(move || d(Err("the page was closed".into())));
            }
        }
        // The host let go of the view: its browser goes too.
        if let Some(b) = self.browser.borrow_mut().take() {
            if let Some(h) = b.host() {
                h.close_browser(1);
            }
        }
    }
}

/// Handle to one browser view (cheap to clone; UI thread only).
#[derive(Clone)]
pub struct View(pub(super) Rc<ViewInner>);

impl View {
    /// Registers a new view. Set its event callbacks, then call
    /// [`View::start`] (or hand it to a popup request).
    pub fn new(options: ViewOptions) -> View {
        let key = NEXT_KEY.with(|k| {
            let key = k.get();
            k.set(key + 1);
            key
        });
        let inner = Rc::new(ViewInner {
            key,
            role: options.role,
            menu: options.menu,
            private: options.private,
            scripts: options.scripts,
            background: options.background,
            policy: options.policy,
            browser: RefCell::new(None),
            pending: RefCell::new(Pending::default()),
            started: Cell::new(false),
            closed: Cell::new(false),
            load_error: Cell::new(None),
            cert_error: RefCell::new(None),
            permission_prompts: RefCell::new(std::collections::HashMap::new()),
            media_prompts: RefCell::new(std::collections::HashMap::new()),
            media_next: Cell::new(0),
            audible_frames: RefCell::new(std::collections::HashSet::new()),
            silent_frames: RefCell::new(std::collections::HashSet::new()),
            parked: Cell::new(false),
            bounds: Cell::new(None),
            devtools_id: Cell::new(0),
            renderer_pid: Cell::new(0),
            hang: RefCell::new(None),
            devtools_calls: RefCell::new(HashMap::new()),
            devtools_listeners: RefCell::new(Vec::new()),
            devtools_listener_id: Cell::new(0),
            devtools_observer: RefCell::new(None),
            devtools: RefCell::new(None),
            devtools_pending: Cell::new((None, None)),
            ev: Events::default(),
        });
        VIEWS.with(|v| v.borrow_mut().insert(key, Rc::downgrade(&inner)));
        View(inner)
    }

    /// Creates the browser as a hidden child of `parent`, loading `url`.
    pub fn start(&self, parent: HWND, url: &str) -> Result<(), String> {
        self.start_with(parent, url, true)
    }

    /// [`View::start`] without activating `parent` (the engine shows a new browser's widget
    /// with activation; 0.11.1: a hidden spare frame took the keyboard from the user's
    /// window). The host window keeps `WS_EX_NOACTIVATE` until [`View::allow_activation`].
    pub fn start_inactive(&self, parent: HWND, url: &str) -> Result<(), String> {
        self.start_with(parent, url, false)
    }

    /// Clicks into the view activate its window again (after [`View::start_inactive`]).
    pub fn allow_activation(&self) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_NOACTIVATE,
        };
        if let Some(h) = self.hwnd() {
            // SAFETY: reading and writing the extended style of our own browser's host window.
            unsafe {
                let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
                SetWindowLongPtrW(h, GWL_EXSTYLE, ex & !(WS_EX_NOACTIVATE.0 as isize));
            }
        }
    }

    fn start_with(&self, parent: HWND, url: &str, activate: bool) -> Result<(), String> {
        if self.0.started.replace(true) {
            return Ok(());
        }
        if self.0.private {
            super::private_context().ok_or("could not create the private profile")?;
            // 0.14.0: not before the private profile's preferences (the VPN's proxy) are in
            // place: CEF initializes a new context asynchronously.
            let view = self.clone();
            let url = url.to_string();
            super::when_private_ready(move || {
                if view.0.closed.get() {
                    return;
                }
                let Some(context) = super::PRIVATE_CONTEXT.with(|c| c.borrow().clone()) else { return };
                if let Err(e) = view.create_browser(parent, &url, activate, Some(context)) {
                    crate::log::warning!("private tab: {e}");
                }
            });
            return Ok(());
        }
        self.create_browser(parent, url, activate, None)
    }

    fn create_browser(
        &self,
        parent: HWND,
        url: &str,
        activate: bool,
        context: Option<RequestContext>,
    ) -> Result<(), String> {
        let mut window_info = child_window_info(parent);
        if !activate {
            window_info.ex_style = windows::Win32::UI::WindowsAndMessaging::WS_EX_NOACTIVATE.0;
        }
        let mut client = client::for_view(&self.0);
        let settings = self.browser_settings();
        let mut extra = self.0.scripts.to_dictionary();
        if let Some(d) = extra.as_mut() {
            super::scriptlets::add_to_extra_info(d);
            super::hints::add_to_extra_info(d);
        }
        let ok = browser_host_create_browser(
            Some(&window_info),
            Some(&mut client),
            Some(&CefString::from(url)),
            Some(&settings),
            extra.as_mut(),
            context.clone().as_mut(),
        );
        if ok != 1 {
            return Err("the engine could not create a browser".into());
        }
        Ok(())
    }

    pub(super) fn browser_settings(&self) -> BrowserSettings {
        BrowserSettings { background_color: self.0.background, ..Default::default() }
    }

    pub(super) fn mark_started(&self) {
        self.0.started.set(true);
    }

    pub fn is_private(&self) -> bool {
        self.0.private
    }

    fn browser(&self) -> Option<Browser> {
        self.0.browser.borrow().clone()
    }

    fn host(&self) -> Option<BrowserHost> {
        self.browser()?.host()
    }

    /// The browser's own child window, once it exists.
    pub fn window_handle(&self) -> Option<HWND> {
        self.hwnd()
    }

    /// The colour the view was created with (`ViewOptions::background`).
    pub fn background(&self) -> u32 {
        self.0.background
    }

    fn hwnd(&self) -> Option<HWND> {
        let h = self.host()?.window_handle();
        (!h.0.is_null()).then(|| HWND(h.0.cast()))
    }

    // ------------------------------------------------------------ lifecycle

    /// The browser exists (`on_after_created`): apply what was asked for so far.
    pub(super) fn attach(inner: &Rc<ViewInner>, browser: &Browser) {
        *inner.browser.borrow_mut() = Some(browser.clone());
        let view = View(inner.clone());
        let pending = std::mem::take(&mut *inner.pending.borrow_mut());
        if pending.close {
            view.close();
            return;
        }
        if let Some((x, y, w, h)) = pending.bounds {
            view.set_bounds(x, y, w, h);
        }
        if let Some(url) = pending.url {
            view.navigate(&url);
        }
        match pending.beneath {
            Some(above) if pending.visible != Some(true) && view.place_beneath(HWND(above as _)) => {}
            _ => view.set_visible(pending.visible.unwrap_or(false)),
        }
        if pending.focus {
            view.focus();
        }
        inner.ev.created.with(|f| f());
    }

    pub(super) fn detach(inner: &ViewInner) {
        inner.browser.borrow_mut().take();
        inner.closed.set(true);
    }

    /// Closes the browser (its child window is destroyed).
    pub fn close(&self) {
        if self.0.closed.replace(true) {
            return;
        }
        match self.host() {
            Some(h) => h.close_browser(1),
            None => self.0.pending.borrow_mut().close = true,
        }
    }

    // ------------------------------------------------------------ window

    /// Moves the browser's child window into another frame. The browser, its page, history
    /// and request context stay as they are: nothing reloads (verified on Windows 11 with
    /// CEF 156, see .pipeline/evidence-0.3.0/spike).
    pub fn reparent(&self, parent: HWND) -> bool {
        let Some(h) = self.hwnd() else { return false };
        // SAFETY: both windows belong to this (UI) thread.
        if unsafe { windows::Win32::UI::WindowsAndMessaging::SetParent(h, Some(parent)) }.is_err() {
            return false;
        }
        // Docked DevTools goes along.
        if let Some(d) = self.devtools_hwnd() {
            // SAFETY: as above.
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::SetParent(d, Some(parent)) };
            if let Some(dh) = self.0.devtools.borrow().as_ref().and_then(|b| b.host()) {
                dh.notify_move_or_resize_started();
                dh.was_resized();
            }
        }
        if let Some(host) = self.host() {
            host.notify_move_or_resize_started();
            host.was_resized();
        }
        true
    }

    /// The frame's DPI changed (0.15.4): the engine reads the screen's scale again and lays
    /// the page out for the view's size, also when that size in pixels did not change.
    pub fn scale_changed(&self) {
        for host in [self.host(), self.0.devtools.borrow().as_ref().and_then(|b| b.host())].into_iter().flatten() {
            host.notify_screen_info_changed();
            host.was_resized();
        }
    }

    pub fn set_bounds(&self, x: i32, y: i32, width: i32, height: i32) {
        let (width, height) = (width.max(0), height.max(0));
        self.0.bounds.set(Some((x, y, width, height)));
        match self.hwnd() {
            // A parked tab keeps its size (ready to be shown) but stays out of sight.
            Some(h) if self.0.parked.get() => move_child(h, PARK_X, 0, width, height),
            Some(h) => move_child(h, x, y, width, height),
            None => self.0.pending.borrow_mut().bounds = Some((x, y, width, height)),
        }
    }

    /// A tab view is parked instead of hidden (0.7.4): its window stays shown, moved outside
    /// the frame's client area. A hidden window can lose what the GPU drew for it, and shown
    /// again its first frame was empty: the white flash of a tab switch on GPU machines. A
    /// parked view keeps its last frame, so moving it back shows the page at once.
    fn park(&self, h: HWND, parked: bool) {
        self.0.parked.set(parked);
        let (x, y, w, hh) = self.0.bounds.get().unwrap_or((0, 0, 0, 0));
        let (x, z, flags) = if parked {
            (PARK_X, None, SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW)
        } else {
            (x, Some(HWND_TOP), SWP_NOACTIVATE | SWP_SHOWWINDOW)
        };
        // SAFETY: the browser's own child window.
        unsafe {
            let _ = SetWindowPos(h, z, x, if parked { 0 } else { y }, w, hh, flags);
        }
    }

    /// Shows or hides the view. A shown view goes on top of its siblings: the tab switch shows
    /// the new page over the old one before hiding that (0.7.0, R7).
    ///
    /// Moving or hiding CEF's window hides nothing from the engine; `was_hidden` does, since
    /// 0.10.0 (scripts/cef-build/patches/krunk-windowed-hidden.patch): the engine hides the
    /// page's own content window, and the page is throttled like a background tab in Chrome
    /// (no animation frames, timers once a second, lower priority) until it is shown again.
    /// Hiding the widget window instead does not work: shown again, it stays blank (0.7.0).
    pub fn set_visible(&self, visible: bool) {
        match (self.hwnd(), self.host()) {
            (Some(h), Some(host)) if self.0.role == Role::Tab && (!visible || self.0.bounds.get().is_some()) => {
                {
                    let _s = crate::perf::Span::new(if visible { "show_park" } else { "hide_park" });
                    self.park(h, !visible);
                }
                let _s = crate::perf::Span::new(if visible { "show_was_hidden" } else { "hide_was_hidden" });
                host.was_hidden(i32::from(!visible));
            }
            (Some(h), Some(host)) => {
                // SAFETY: the browser's own child window.
                unsafe {
                    if visible {
                        let _ = SetWindowPos(
                            h,
                            Some(HWND_TOP),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                        );
                    } else {
                        let _ = ShowWindow(h, SW_HIDE);
                    }
                }
                host.was_hidden(i32::from(!visible));
            }
            _ => {
                let mut p = self.0.pending.borrow_mut();
                p.visible = Some(visible);
                p.beneath = None;
            }
        }
    }

    /// 0.15.0: shows a tab view just beneath `above` (the page still on screen): shown to the
    /// engine, the page renders and paints its first frames out of sight, unthrottled; a later
    /// `set_visible(true)` brings it on top with its content ready (no blank or black frame).
    /// Before the browser exists this is remembered for its creation.
    pub fn show_beneath(&self, above: &View) {
        let Some(a) = above.hwnd() else { return };
        if self.hwnd().is_some() {
            if !self.place_beneath(a) {
                self.set_visible(false);
            }
            return;
        }
        let mut p = self.0.pending.borrow_mut();
        p.visible = Some(false);
        p.beneath = Some(a.0 as isize);
    }

    /// Puts the tab view in its place right beneath window `above`; `false` when it cannot
    /// (no place yet, not a tab, or `above` is gone).
    fn place_beneath(&self, above: HWND) -> bool {
        let (Some(h), Some(host), Some((x, y, w, hh))) = (self.hwnd(), self.host(), self.0.bounds.get()) else {
            return false;
        };
        if self.0.role != Role::Tab {
            return false;
        }
        // SAFETY: the browser's own child window and a sibling of it (or a window that is gone:
        // the call then fails and changes nothing).
        let ok = {
            let _s = crate::perf::Span::new("beneath_setwindowpos");
            unsafe { SetWindowPos(h, Some(above), x, y, w, hh, SWP_NOACTIVATE | SWP_SHOWWINDOW) }.is_ok()
        };
        if ok {
            self.0.parked.set(false);
            let _s = crate::perf::Span::new("beneath_was_hidden");
            host.was_hidden(0);
        }
        ok
    }

    /// Shown (or asked to be shown before the browser exists).
    pub fn is_visible(&self) -> bool {
        match self.hwnd() {
            // SAFETY: a plain query on the browser's own window.
            Some(h) => !self.0.parked.get() && unsafe { IsWindowVisible(h) }.as_bool(),
            None => self.0.pending.borrow().visible == Some(true),
        }
    }

    pub fn focus(&self) {
        match self.host() {
            Some(h) => h.set_focus(1),
            None => self.0.pending.borrow_mut().focus = true,
        }
    }

    /// Is the keyboard focus in this view (its window or one inside it)?
    pub fn has_focus(&self) -> bool {
        let Some(h) = self.hwnd() else { return false };
        // SAFETY: plain queries; no focus or a window that is gone gives false.
        unsafe {
            let focus = windows::Win32::UI::Input::KeyboardAndMouse::GetFocus();
            !focus.is_invalid() && (focus == h || windows::Win32::UI::WindowsAndMessaging::IsChild(h, focus).as_bool())
        }
    }

    /// The main window moved: close `<select>` dropdowns and the like.
    pub fn notify_moved(&self) {
        if let Some(h) = self.host() {
            h.notify_move_or_resize_started();
        }
    }

    // ------------------------------------------------------------ navigation

    pub fn navigate(&self, url: &str) {
        match self.browser().and_then(|b| b.main_frame()) {
            Some(f) => f.load_url(Some(&CefString::from(url))),
            None => self.0.pending.borrow_mut().url = Some(url.to_string()),
        }
    }

    pub fn go_back(&self) {
        if let Some(b) = self.browser() {
            b.go_back();
        }
    }

    pub fn go_forward(&self) {
        if let Some(b) = self.browser() {
            b.go_forward();
        }
    }

    pub fn reload(&self) {
        if let Some(b) = self.browser() {
            b.reload();
        }
    }

    /// Reload bypassing the cache.
    pub fn hard_reload(&self) {
        if let Some(b) = self.browser() {
            b.reload_ignore_cache();
        }
    }

    pub fn stop(&self) {
        if let Some(b) = self.browser() {
            b.stop_load();
        }
    }

    // ------------------------------------------------------------ page

    /// Zoom factor (1.0 = 100 %).
    pub fn zoom(&self) -> f64 {
        self.host().map(|h| zoom::level_to_factor(h.zoom_level())).unwrap_or(1.0)
    }

    pub fn set_zoom(&self, factor: f64) {
        if let Some(h) = self.host() {
            h.set_zoom_level(zoom::factor_to_level(factor));
        }
    }

    /// Sends a JSON message to the page's `__lbHost` listeners (main frame).
    pub fn post_json(&self, json: &str) {
        let Some(frame) = self.browser().and_then(|b| b.main_frame()) else { return };
        let Some(mut message) = process_message_create(Some(&CefString::from(TO_PAGE))) else { return };
        if let Some(args) = message.argument_list() {
            args.set_string(0, Some(&CefString::from(json)));
        }
        frame.send_process_message(ProcessId::RENDERER, Some(&mut message));
    }

    /// Like [`View::post_json`] for a message with a secret in it (a fill, a revealed password):
    /// sealed to the main frame's renderer (0.39.0), so the engine's copies are ciphertext.
    pub fn post_secret_json(&self, json: &str) {
        let Some(frame) = self.browser().and_then(|b| b.main_frame()) else { return };
        let id = CefString::from(&frame.identifier()).to_string();
        self.post_secret_to(&frame, &id, json);
    }

    /// Like [`View::post_json_to_frame`] for a message with a secret in it (sealed).
    pub fn post_secret_json_to_frame(&self, frame_id: &str, json: &str) -> bool {
        let Some(frame) = self.browser().and_then(|b| b.frame_by_identifier(Some(&CefString::from(frame_id)))) else {
            return false;
        };
        if frame.is_valid() != 1 {
            return false;
        }
        self.post_secret_to(&frame, frame_id, json);
        true
    }

    fn post_secret_to(&self, frame: &Frame, frame_id: &str, json: &str) {
        match super::ipc::sealed_message(frame_id, json) {
            Some(mut message) => frame.send_process_message(ProcessId::RENDERER, Some(&mut message)),
            None => {
                // The frame never sent a sealed message (no key to seal to): sent as before.
                crate::log::warning!("secret message sent unsealed: frame {frame_id} has no renderer key");
                let Some(mut message) = process_message_create(Some(&CefString::from(TO_PAGE))) else { return };
                if let Some(args) = message.argument_list() {
                    args.set_string(0, Some(&CefString::from(json)));
                }
                frame.send_process_message(ProcessId::RENDERER, Some(&mut message));
            }
        }
    }

    /// The committed URL of one frame, if it still exists.
    pub fn frame_url(&self, frame_id: &str) -> Option<String> {
        let frame = self.browser()?.frame_by_identifier(Some(&CefString::from(frame_id)))?;
        (frame.is_valid() == 1).then(|| CefString::from(&frame.url()).to_string())
    }

    /// Sends a pointer-lock event (JSON) to one frame; `false` if the frame
    /// is gone.
    pub fn send_to_frame(&self, frame_id: &str, json: &str) -> bool {
        let Some(frame) = self.browser().and_then(|b| b.frame_by_identifier(Some(&CefString::from(frame_id)))) else {
            return false;
        };
        if frame.is_valid() != 1 {
            return false;
        }
        let Some(mut message) = process_message_create(Some(&CefString::from(super::renderer::POINTER_TO_FRAME)))
        else {
            return false;
        };
        if let Some(args) = message.argument_list() {
            args.set_string(0, Some(&CefString::from(json)));
        }
        frame.send_process_message(ProcessId::RENDERER, Some(&mut message));
        true
    }

    /// Is this frame still part of the page?
    pub fn frame_live(&self, frame_id: &str) -> bool {
        self.browser()
            .and_then(|b| b.frame_by_identifier(Some(&CefString::from(frame_id))))
            .is_some_and(|f| f.is_valid() == 1)
    }

    /// Leaves page-requested full screen.
    pub fn exit_fullscreen(&self) {
        if let Some(h) = self.host() {
            h.exit_fullscreen(1);
        }
    }

    /// The view's window in screen coordinates (physical pixels).
    pub fn screen_rect(&self) -> Option<(i32, i32, i32, i32)> {
        let hwnd = self.hwnd()?;
        let mut r = windows::Win32::Foundation::RECT::default();
        // SAFETY: the browser's own window and a local out pointer.
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut r) }.ok()?;
        Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
    }

    /// Runs `js` in the main frame's page context.
    pub fn execute_script(&self, js: &str) {
        if let Some(f) = self.browser().and_then(|b| b.main_frame()) {
            f.execute_java_script(Some(&CefString::from(js)), None, 0);
        }
    }

    /// Find in page: a new search, or the next/previous match of the same one.
    pub fn find(&self, text: &str, forward: bool, find_next: bool) {
        if let Some(h) = self.host() {
            h.find(Some(&CefString::from(text)), i32::from(forward), 0, i32::from(find_next));
        }
    }

    pub fn stop_find(&self) {
        if let Some(h) = self.host() {
            h.stop_finding(1);
        }
    }

    pub fn print(&self) {
        if let Some(h) = self.host() {
            h.print();
        }
    }

    /// Downloads `url` through this browser (its profile and cookies), like a link the page
    /// was told to download.
    pub fn start_download(&self, url: &str) {
        if let Some(h) = self.host() {
            h.start_download(Some(&CefString::from(url)));
        }
    }

    // ------------------------------------------------------------ docked DevTools

    /// Opens DevTools as a child window of the frame `parent`, next to this view (place it
    /// with [`View::set_devtools_bounds`]); with `at` (view coordinates, DIP) the element
    /// there is selected. An open DevTools is focused and inspects that element instead.
    pub fn show_devtools_docked(&self, parent: HWND, at: Option<(i32, i32)>) {
        let Some(h) = self.host() else { return };
        let (x, y, w, hh) = self.0.devtools_pending.get().0.unwrap_or((0, 0, 0, 0));
        // CEF takes the size from the rect but not the position; the host places it.
        let window_info = WindowInfo { runtime_style: RuntimeStyle::ALLOY, ..Default::default() }
            .set_as_child(sys::HWND(parent.0.cast()), &Rect { x, y, width: w, height: hh });
        let mut client = client::for_tool(self.0.key);
        let point = at.map(|(x, y)| Point { x, y });
        h.show_dev_tools(Some(&window_info), Some(&mut client), Some(&BrowserSettings::default()), point.as_ref());
    }

    /// Is the docked DevTools open (its browser exists)?
    pub fn devtools_open(&self) -> bool {
        self.0.devtools.borrow().is_some()
    }

    fn devtools_hwnd(&self) -> Option<HWND> {
        let h = self.0.devtools.borrow().as_ref()?.host()?.window_handle();
        (!h.0.is_null()).then(|| HWND(h.0.cast()))
    }

    pub fn set_devtools_bounds(&self, x: i32, y: i32, width: i32, height: i32) {
        let (width, height) = (width.max(0), height.max(0));
        let (_, visible) = self.0.devtools_pending.get();
        self.0.devtools_pending.set((Some((x, y, width, height)), visible));
        if let Some(h) = self.devtools_hwnd() {
            move_child(h, x, y, width, height);
        }
    }

    pub fn set_devtools_visible(&self, visible: bool) {
        let (bounds, _) = self.0.devtools_pending.get();
        self.0.devtools_pending.set((bounds, Some(visible)));
        let host = self.0.devtools.borrow().as_ref().and_then(|b| b.host());
        if let (Some(h), Some(host)) = (self.devtools_hwnd(), host) {
            // SAFETY: the DevTools browser's own child window.
            let _ = unsafe { ShowWindow(h, if visible { SW_SHOW } else { SW_HIDE }) };
            host.was_hidden(i32::from(!visible));
        }
    }

    pub fn close_devtools(&self) {
        if let Some(h) = self.host() {
            h.close_dev_tools();
        }
    }

    /// The docked DevTools exists: put it where the host wants it.
    pub(super) fn devtools_attach(inner: &Rc<ViewInner>, browser: &Browser) {
        *inner.devtools.borrow_mut() = Some(browser.clone());
        let view = View(inner.clone());
        let (bounds, visible) = inner.devtools_pending.get();
        if let Some((x, y, w, h)) = bounds {
            view.set_devtools_bounds(x, y, w, h);
        }
        view.set_devtools_visible(visible.unwrap_or(true));
        inner.ev.devtools.with(|f| f(true));
    }

    pub(super) fn devtools_detach(inner: &ViewInner, browser: &Browser) {
        let mine = inner.devtools.borrow().as_ref().is_some_and(|b| b.identifier() == browser.identifier());
        if mine {
            inner.devtools.borrow_mut().take();
            inner.devtools_pending.set((None, None));
            inner.ev.devtools.with(|f| f(false));
        }
    }

    /// The mouse position in this view (DIP), if it is over the view.
    pub fn cursor_position(&self) -> Option<(i32, i32)> {
        use windows::Win32::Foundation::{POINT, RECT};
        use windows::Win32::Graphics::Gdi::ScreenToClient;
        use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetCursorPos};
        let hwnd = self.hwnd()?;
        let mut p = POINT::default();
        let mut r = RECT::default();
        // SAFETY: plain queries on the browser's own window.
        unsafe {
            GetCursorPos(&mut p).ok()?;
            let _ = ScreenToClient(hwnd, &mut p);
            GetClientRect(hwnd, &mut r).ok()?;
        }
        if p.x < 0 || p.y < 0 || p.x >= r.right || p.y >= r.bottom {
            return None;
        }
        // The view's CSS pixels: the DPI scale times "Text size" (as `Window::scale`).
        // SAFETY: plain query.
        let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) }.max(96);
        let scale = lb_core::dpi::Scale::new(f64::from(dpi) / 96.0 * crate::ffi::window::ui_factor()).factor();
        Some(((f64::from(p.x) / scale) as i32, (f64::from(p.y) / scale) as i32))
    }

    /// What the engine reports about the page's connection: the visible navigation entry's
    /// SSL status, with the certificate chain as DER. A navigation the engine refused for a
    /// certificate error has no entry of its own: that error is reported instead.
    pub fn ssl_report(&self) -> Option<lb_core::certinfo::SslReport> {
        let from_entry = self.host().and_then(|h| h.visible_navigation_entry()).and_then(|e| {
            let s = e.sslstatus()?;
            let url = CefString::from(&e.url()).to_string();
            Some(client::ssl_report(
                url,
                s.is_secure_connection() != 0,
                s.cert_status(),
                s.sslversion(),
                s.content_status(),
                s.x509_certificate(),
            ))
        });
        match from_entry {
            Some(r) if !r.chain.is_empty() || self.0.cert_error.borrow().is_none() => Some(r),
            _ => self.0.cert_error.borrow().clone().or(from_entry),
        }
    }

    /// The latest navigation was refused for a certificate error (the engine's error page
    /// shows), or the page is there past one ("Continue anyway"; the engine then remembers
    /// the decision for the session and reports the error bits on the entry only): the
    /// address bar must not show a lock.
    pub fn has_cert_error(&self) -> bool {
        if self.0.cert_error.borrow().is_some() {
            return true;
        }
        self.host()
            .and_then(|h| h.visible_navigation_entry())
            .and_then(|e| e.sslstatus())
            .is_some_and(|s| !lb_core::certinfo::cert_status_names(*s.cert_status().as_ref() as i32 as u32).is_empty())
    }

    /// Calls a DevTools protocol method on this browser (fire and forget).
    pub fn devtools_method(&self, method: &str, params: &serde_json::Value) {
        self.send_devtools(method, params, None, DEVTOOLS_TIMEOUT_MS);
    }

    /// Calls a DevTools protocol method; `done` gets the result object or
    /// the error (also when the browser is gone or no answer came in time).
    pub fn devtools_call(&self, method: &str, params: &serde_json::Value, done: impl FnOnce(DevToolsResult) + 'static) {
        self.send_devtools(method, params, Some(Box::new(done)), DEVTOOLS_TIMEOUT_MS);
    }

    /// As [`View::devtools_call`], for a call that may take long (0.19.0: a scan of a large
    /// WebAssembly memory): `done` gets the time-out error after `timeout_ms`.
    pub fn devtools_call_for(
        &self,
        method: &str,
        params: &serde_json::Value,
        timeout_ms: i64,
        done: impl FnOnce(DevToolsResult) + 'static,
    ) {
        self.send_devtools(method, params, Some(Box::new(done)), timeout_ms);
    }

    /// Calls a DevTools method on an attached target's session (flat mode: a worker or an
    /// out-of-process frame the page auto-attached, 0.7.0). Fire and forget; failures are
    /// logged.
    pub fn devtools_session_method(&self, session_id: &str, method: &str, params: &serde_json::Value) {
        let what = format!("{method} (session {})", &session_id[..session_id.len().min(8)]);
        self.devtools_session_call(session_id, method, params, DEVTOOLS_TIMEOUT_MS, move |r| match r {
            Ok(_) => crate::log::info!("DevTools {what}: ok"),
            Err(e) => crate::log::warning!("DevTools {what}: {e}"),
        });
    }

    /// A DevTools method on an attached target's session whose result is wanted (0.19.0: the
    /// WASM inspector in a worker). `done` always runs: with the result, the error, or after
    /// the time limit.
    pub fn devtools_session_call(
        &self,
        session_id: &str,
        method: &str,
        params: &serde_json::Value,
        timeout_ms: i64,
        done: impl FnOnce(DevToolsResult) + 'static,
    ) {
        let Some(h) = self.host() else { return done(Err("the page is not open".into())) };
        if self.0.devtools_observer.borrow().is_none() {
            let mut observer = client::devtools_observer(self.0.key);
            *self.0.devtools_observer.borrow_mut() = h.add_dev_tools_message_observer(Some(&mut observer));
        }
        let id = self.0.devtools_id.get() + 1;
        self.0.devtools_id.set(id);
        self.0.devtools_calls.borrow_mut().insert(id, (format!("{method} (session)"), Some(Box::new(done))));
        let message = serde_json::json!({ "id": id, "sessionId": session_id, "method": method, "params": params });
        if h.send_dev_tools_message(Some(message.to_string().as_bytes())) == 0 {
            crate::log::warning!("DevTools method {method} (session) could not be sent");
            if let Some((_, Some(done))) = self.0.devtools_calls.borrow_mut().remove(&id) {
                done(Err("the engine refused the call".into()));
            }
            return;
        }
        let key = self.0.key;
        super::post_ui_delayed(timeout_ms, move || {
            let late = lookup(key).and_then(|v| v.devtools_calls.borrow_mut().remove(&id));
            if let Some((method, Some(done))) = late {
                crate::log::warning!("DevTools method {method} timed out");
                done(Err("no answer from the engine".into()));
            }
        });
    }

    fn send_devtools(&self, method: &str, params: &serde_json::Value, done: Option<DevToolsDone>, timeout_ms: i64) {
        let fail = |done: Option<DevToolsDone>, why: &str| {
            if let Some(d) = done {
                d(Err(why.to_string()));
            }
        };
        let Some(h) = self.host() else { return fail(done, "the page is not open") };
        // Wiped when done: the agent's fill_password sends a password in a call (0.16.0).
        let text = zeroize::Zeroizing::new(params.to_string());
        let Some(value) = parse_json(Some(&CefString::from(text.as_str())), JsonParserOptions::RFC) else {
            return fail(done, "bad parameters");
        };
        let Some(mut dict) = value.dictionary() else { return fail(done, "bad parameters") };
        let id = self.0.devtools_id.get() + 1;
        self.0.devtools_id.set(id);
        if self.0.devtools_observer.borrow().is_none() {
            let mut observer = client::devtools_observer(self.0.key);
            *self.0.devtools_observer.borrow_mut() = h.add_dev_tools_message_observer(Some(&mut observer));
        }
        let waits = done.is_some();
        self.0.devtools_calls.borrow_mut().insert(id, (method.to_string(), done));
        if h.execute_dev_tools_method(id, Some(&CefString::from(method)), Some(&mut dict)) == 0 {
            let call = self.0.devtools_calls.borrow_mut().remove(&id);
            crate::log::warning!("DevTools method {method} could not be sent");
            return fail(call.and_then(|c| c.1), "the engine refused the call");
        }
        if waits {
            let key = self.0.key;
            super::post_ui_delayed(timeout_ms, move || {
                let late = lookup(key).and_then(|v| v.devtools_calls.borrow_mut().remove(&id));
                if let Some((method, Some(done))) = late {
                    crate::log::warning!("DevTools method {method} timed out");
                    done(Err("no answer from the engine".into()));
                }
            });
        }
    }

    /// Background-tab sleep, first stage (the view is already hidden): a
    /// full garbage collection of the page's JavaScript heap. (A simulated
    /// memory-pressure signal would reach every renderer, the visible tab's
    /// included, and left it unable to paint.)
    pub fn set_memory_low(&self, low: bool) {
        if low {
            self.devtools_method("HeapProfiler.collectGarbage", &serde_json::json!({}));
        }
    }

    /// `prefers-color-scheme` for this browser's pages: `None` follows
    /// Windows. (The profile-wide colour scheme of CEF does not reach web
    /// content in Alloy-style browsers.)
    pub fn set_color_scheme(&self, dark: Option<bool>) {
        let value = match dark {
            None => "",
            Some(true) => "dark",
            Some(false) => "light",
        };
        self.devtools_method(
            "Emulation.setEmulatedMedia",
            &serde_json::json!({ "features": [{ "name": "prefers-color-scheme", "value": value }] }),
        );
    }

    /// Overrides the user agent of this browser (`None` = the default).
    /// The OS process of this view's renderer, as the renderer reported it (0 until then).
    pub fn renderer_pid(&self) -> u32 {
        self.0.renderer_pid.get()
    }

    /// CEF's browser identifier (the task manager maps it to a task).
    pub fn browser_id(&self) -> Option<i32> {
        self.browser().map(|b| b.identifier())
    }

    /// Mutes or unmutes the page's sound (the page's own `muted` state is untouched).
    pub fn set_audio_muted(&self, muted: bool) {
        if let Some(h) = self.host() {
            h.set_audio_muted(i32::from(muted));
        }
    }

    pub fn audio_muted(&self) -> bool {
        self.host().is_some_and(|h| h.is_audio_muted() != 0)
    }

    /// Evaluates `expression` in the page (a promise is awaited) and hands back its JSON
    /// value, or `None` when it threw or the call failed.
    pub fn eval_json(&self, expression: &str, done: impl FnOnce(Option<serde_json::Value>) + 'static) {
        let params = serde_json::json!({ "expression": expression, "awaitPromise": true, "returnByValue": true });
        self.devtools_call("Runtime.evaluate", &params, move |r| {
            let value = r.ok().and_then(|v| {
                if v.get("exceptionDetails").is_some() {
                    return None;
                }
                v.get("result")?.get("value").cloned()
            });
            done(value);
        });
    }

    /// `Emulation.setUserAgentOverride` with the parameters from `core::headers`
    /// (`{userAgent: ""}` clears the override); `done` runs once the engine acknowledged
    /// it, so a navigation started after it carries the override.
    pub fn set_user_agent_override(&self, params: &serde_json::Value, done: impl FnOnce(bool) + 'static) {
        self.devtools_call("Emulation.setUserAgentOverride", params, move |r| done(r.is_ok()));
    }

    // ------------------------------------------------------------ events

    /// A top-level navigation is starting; return `false` to cancel it.
    pub fn on_before_browse(&self, f: impl FnMut(&NavigationStart) -> bool + 'static) {
        self.0.ev.before_browse.set(Box::new(f));
    }

    /// The engine refused a site's certificate; return true to continue anyway.
    pub fn on_cert_error(&self, f: impl FnMut(&CertErrorSeen) -> bool + 'static) {
        self.0.ev.cert_error.set(Box::new(f));
    }

    /// Loading started or stopped, or the history changed.
    pub fn on_loading(&self, f: impl FnMut(LoadingState) + 'static) {
        self.0.ev.loading.set(Box::new(f));
    }

    /// Loading stopped: `None` on success, else Chromium's net error code.
    pub fn on_load_finished(&self, f: impl FnMut(Option<i32>) + 'static) {
        self.0.ev.load_finished.set(Box::new(f));
    }

    /// A new top-level document committed (before DOMContentLoaded).
    pub fn on_load_start(&self, f: impl FnMut() + 'static) {
        self.0.ev.load_start.set(Box::new(f));
    }

    pub fn on_address(&self, f: impl FnMut(String) + 'static) {
        self.0.ev.address.set(Box::new(f));
    }

    pub fn on_title(&self, f: impl FnMut(String) + 'static) {
        self.0.ev.title.set(Box::new(f));
    }

    /// The link under the mouse (`CefDisplayHandler::OnStatusMessage`), empty when none.
    pub fn on_status(&self, f: impl FnMut(String) + 'static) {
        self.0.ev.status.set(Box::new(f));
    }

    /// The page's favicon as PNG bytes (empty when it has none).
    pub fn on_favicon(&self, f: impl FnMut(Vec<u8>) + 'static) {
        self.0.ev.favicon.set(Box::new(f));
    }

    /// The page opens a window. Return a new (not started) view and its
    /// parent window to adopt it (the engine creates the browser, keeping
    /// `window.opener`), or `None` to refuse.
    pub fn on_new_window(&self, f: impl FnMut(&NewWindow) -> Option<(View, HWND)> + 'static) {
        self.0.ev.new_window.set(Box::new(f));
    }

    /// A link should open in a new tab (`(url, foreground)`): middle click,
    /// or any new window from the shell and popup.
    pub fn on_open_tab(&self, f: impl FnMut(String, bool) + 'static) {
        self.0.ev.open_tab.set(Box::new(f));
    }

    /// Key down before the page sees it; return `true` if handled.
    pub fn on_key(&self, f: impl FnMut(KeyPress) -> bool + 'static) {
        self.0.ev.key.set(Box::new(f));
    }

    /// 0.36.0: the user interacted with the page shown (bounce-tracker activation): a key
    /// while it has the focus, a navigation, link or popup with a user gesture.
    pub fn on_user_activation(&self, f: impl FnMut() + 'static) {
        self.0.ev.user_activation.set(Box::new(f));
    }

    pub fn on_got_focus(&self, f: impl FnMut() + 'static) {
        self.0.ev.got_focus.set(Box::new(f));
    }

    /// The engine asks whether the page may reach the local network: (prompt id, requesting
    /// origin, loopback only). Answer with `answer_permission`.
    pub fn on_permission(&self, f: impl FnMut(u64, String, u32) + 'static) {
        self.0.ev.permission.set(Box::new(f));
    }

    pub fn on_media_access(&self, f: impl FnMut(u64, String, u32) + 'static) {
        self.0.ev.media_access.set(Box::new(f));
    }

    pub fn on_media_use(&self, f: impl FnMut(bool, bool) + 'static) {
        self.0.ev.media_use.set(Box::new(f));
    }

    /// Answers a media access request (`getUserMedia`, `getDisplayMedia`): everything asked
    /// for, or nothing.
    pub fn answer_media(&self, id: u64, allow: bool) -> bool {
        let Some((cb, bits)) = self.0.media_prompts.borrow_mut().remove(&id) else { return false };
        cb.cont(if allow { bits } else { 0 });
        true
    }

    /// Sets the engine's own notification permission for `origin` (the engine never asks the
    /// embedder for it in Alloy style, so Krunk's answer is written into its content settings;
    /// `None` resets it to "ask").
    pub fn set_notifications_setting(&self, origin: &str, allow: Option<bool>) {
        let Some(ctx) = self.host().and_then(|h| h.request_context()) else { return };
        let url = CefString::from(origin);
        let value = match allow {
            Some(true) => ContentSettingValues::ALLOW,
            Some(false) => ContentSettingValues::BLOCK,
            None => ContentSettingValues::DEFAULT,
        };
        ctx.set_content_setting(Some(&url), Some(&url), ContentSettingTypes::NOTIFICATIONS, value);
    }

    /// The engine withdrew the prompt (navigation): the host's prompt should go too.
    pub fn on_permission_gone(&self, f: impl FnMut(u64) + 'static) {
        self.0.ev.permission_gone.set(Box::new(f));
    }

    /// Answers an open permission prompt; false when the engine no longer waits for it.
    /// Chromium stores the answer in its own content settings (`Preferences`) and would never
    /// ask again; the host keeps its own per-site choice, so the engine's record is reset right
    /// after the answer was taken, and every later request comes back through the host.
    pub fn answer_permission(&self, prompt_id: u64, allow: bool) -> bool {
        let Some((cb, origin)) = self.0.permission_prompts.borrow_mut().remove(&prompt_id) else { return false };
        cb.cont(if allow { PermissionRequestResult::ACCEPT } else { PermissionRequestResult::DENY });
        let view = View(self.0.clone());
        super::post_ui_delayed(100, move || {
            let Some(ctx) = view.host().and_then(|h| h.request_context()) else { return };
            let url = CefString::from(origin.as_str());
            // Every type Krunk decides itself: the engine must ask again next time.
            for kind in [
                ContentSettingTypes::LOCAL_NETWORK,
                ContentSettingTypes::LOOPBACK_NETWORK,
                ContentSettingTypes::LOCAL_NETWORK_ACCESS,
                ContentSettingTypes::GEOLOCATION,
                ContentSettingTypes::MEDIASTREAM_CAMERA,
                ContentSettingTypes::MEDIASTREAM_MIC,
                ContentSettingTypes::CLIPBOARD_READ_WRITE,
                ContentSettingTypes::MIDI_SYSEX,
            ] {
                ctx.set_content_setting(Some(&url), Some(&url), kind, ContentSettingValues::DEFAULT);
            }
        });
        true
    }

    /// The engine is about to focus this browser (`true`: because a page is
    /// loading, `false`: a click or other system focus). Return `false` to
    /// refuse.
    pub fn on_set_focus(&self, f: impl FnMut(bool) -> bool + 'static) {
        self.0.ev.set_focus.set(Box::new(f));
    }

    /// A message from the page's `__lbHost.postMessage`. The JSON may hold a
    /// password; it is wiped after the callback.
    pub fn on_message(&self, f: impl FnMut(&MessageSource, &str) + 'static) {
        self.0.ev.message.set(Box::new(f));
    }

    /// Find results: `(active match, total)`.
    pub fn on_find_result(&self, f: impl FnMut(i32, i32) + 'static) {
        self.0.ev.find.set(Box::new(f));
    }

    pub fn on_download_start(&self, f: impl FnMut(DownloadStart) + 'static) {
        self.0.ev.download_start.set(Box::new(f));
    }

    pub fn on_download_update(&self, f: impl FnMut(DownloadUpdate) + 'static) {
        self.0.ev.download_update.set(Box::new(f));
    }

    /// The browser exists (bounds, visibility and navigation were applied).
    pub fn on_created(&self, f: impl FnMut() + 'static) {
        self.0.ev.created.set(Box::new(f));
    }

    /// The page started or stopped playing audio (any frame).
    pub fn on_audio(&self, f: impl FnMut(bool) + 'static) {
        self.0.ev.audio.set(Box::new(f));
    }

    /// The page started or stopped playing media, with or without sound (any frame; 0.20.1).
    pub fn on_media(&self, f: impl FnMut(bool) + 'static) {
        self.0.ev.media.set(Box::new(f));
    }

    /// Adds a listener for DevTools protocol events (after a domain was enabled with a method
    /// call) of the `methods` named; returns its id for [`View::remove_devtools_listener`]. An
    /// enabled domain sends much more (console messages, frame events) and none of that is
    /// parsed. Several listeners may want the same method; each gets it.
    pub fn add_devtools_listener(
        &self,
        methods: &'static [&'static str],
        f: impl FnMut(&str, &serde_json::Value) + 'static,
    ) -> u32 {
        let id = self.0.devtools_listener_id.get() + 1;
        self.0.devtools_listener_id.set(id);
        let f: DevToolsEventFn = Rc::new(RefCell::new(f));
        self.0.devtools_listeners.borrow_mut().push((id, methods, f));
        id
    }

    #[allow(dead_code)] // 0.12.0 spine: for listeners that end before their view
    pub fn remove_devtools_listener(&self, id: u32) {
        self.0.devtools_listeners.borrow_mut().retain(|(i, _, _)| *i != id);
    }

    /// The extensions' listener (one per tab; kept for its callers).
    pub fn on_devtools_event(
        &self,
        methods: &'static [&'static str],
        mut f: impl FnMut(String, serde_json::Value) + 'static,
    ) {
        self.add_devtools_listener(methods, move |m, v| f(m.to_string(), v.clone()));
    }

    /// The same browser view.
    pub fn same(&self, other: &View) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// 0.26.0 load trace: a renderer reported a page context's start cost (µs in uBO's
    /// scriptlets, µs in Krunk's page scripts).
    pub fn on_perf_context(&self, f: impl FnMut(u32, u32) + 'static) {
        self.0.ev.perf_ctx.set(Box::new(f));
    }

    /// 0.30.0: the engine's cast bridge sent `(name, JSON)` (see `lb_core::cast`).
    pub fn on_cast(&self, f: impl FnMut(String, String) + 'static) {
        self.0.ev.cast.set(Box::new(f));
    }

    /// 0.30.0: a command to the engine's cast bridge for this browser (the `krunk.cast`
    /// pseudo-preference). False when the engine refused it (casting off, no such browser, the
    /// picker closed).
    pub fn cast_command(&self, command: &lb_core::cast::Command) -> bool {
        let Some(id) = self.browser_id() else { return false };
        let (Some(mut global), Some(value), Some(mut dict)) =
            (request_context_get_global_context(), value_create(), dictionary_value_create())
        else {
            return false;
        };
        let (strings, number) = command.fields();
        for (k, v) in strings {
            dict.set_string(Some(&CefString::from(k)), Some(&CefString::from(v.as_str())));
        }
        if let Some(n) = number {
            dict.set_double(Some(&CefString::from("value")), n);
        }
        dict.set_int(Some(&CefString::from("browser")), id);
        value.set_dictionary(Some(&mut dict));
        super::app::set_krunk_pref(&mut global, lb_core::cast::PREF, value)
    }

    /// A frame sent a pointer-lock message: `(frame identifier, JSON)`.
    pub fn on_pointer_lock(&self, f: impl FnMut(String, String) + 'static) {
        self.0.ev.pointer.set(Box::new(f));
    }

    /// The page entered or left full screen (`requestFullscreen`).
    pub fn on_fullscreen(&self, f: impl FnMut(bool) + 'static) {
        self.0.ev.fullscreen.set(Box::new(f));
    }

    /// The renderer process of this view ended unexpectedly.
    pub fn on_view_source(&self, f: impl FnMut(String) + 'static) {
        self.0.ev.view_source.set(Box::new(f));
    }

    pub fn on_search_label(&self, f: impl FnMut(&str) -> Option<String> + 'static) {
        self.0.ev.search_label.set(Box::new(f));
    }

    pub fn on_search_selection(&self, f: impl FnMut(String) + 'static) {
        self.0.ev.search_selection.set(Box::new(f));
    }

    pub fn on_open_selection(&self, f: impl FnMut(OpenIn, String) + 'static) {
        self.0.ev.open_selection.set(Box::new(f));
    }

    pub fn on_js_dialog(&self, f: impl FnMut(JsDialogRequest, JsDialogResponder) + 'static) {
        self.0.ev.js_dialog.set(Box::new(f));
    }

    pub fn on_js_dialog_reset(&self, f: impl FnMut() + 'static) {
        self.0.ev.js_dialog_reset.set(Box::new(f));
    }

    pub fn on_image_menu(&self, f: impl FnMut(lb_core::image_menu::ImageAction, String) + 'static) {
        self.0.ev.image_menu.set(Box::new(f));
    }

    /// 0.30.0: the page menu's "Cast…": shown while `enabled` says so; `chosen` opens the picker.
    pub fn on_cast_menu(&self, enabled: impl FnMut() -> bool + 'static, chosen: impl FnMut() + 'static) {
        self.0.ev.cast_enabled.set(Box::new(enabled));
        self.0.ev.cast_menu.set(Box::new(chosen));
    }

    pub fn on_pip_label(&self, f: impl FnMut() -> Option<String> + 'static) {
        self.0.ev.pip_label.set(Box::new(f));
    }

    pub fn on_pip_menu(&self, f: impl FnMut(i32, i32, String) + 'static) {
        self.0.ev.pip_menu.set(Box::new(f));
    }

    /// The main frame's current document as HTML (the source viewer's fallback when the
    /// address cannot be loaded again, 0.11.0). `None` without a page.
    pub fn main_frame_source(&self, done: impl FnOnce(Option<String>) + 'static) {
        match self.browser().and_then(|b| b.main_frame()) {
            Some(f) => {
                let mut v = super::client::source_visitor(Box::new(done));
                f.source(Some(&mut v));
            }
            None => done(None),
        }
    }

    pub fn on_inspect(&self, f: impl FnMut(Option<(i32, i32)>) + 'static) {
        self.0.ev.inspect.set(Box::new(f));
    }

    pub fn on_devtools(&self, f: impl FnMut(bool) + 'static) {
        self.0.ev.devtools.set(Box::new(f));
    }

    pub fn on_unresponsive(&self, f: impl FnMut(bool) + 'static) {
        self.0.ev.unresponsive.set(Box::new(f));
    }

    /// The engine's own flag (0.11.0): input sent to the page has waited for its renderer longer
    /// than the hang watcher allows (15 s). The engine sets it even while it does not report the
    /// hang: it never calls OnRenderProcessUnresponsive while a DevTools session is attached,
    /// and Krunk keeps one on every tab.
    pub fn is_unresponsive(&self) -> bool {
        self.host().is_some_and(|h| h.is_render_process_unresponsive() != 0)
    }

    /// Ends this view's renderer process (Close page on a hung page; the crash event follows).
    /// The engine's callback when it has one, else the process by its id.
    pub fn end_renderer(&self) -> bool {
        if let Some(cb) = self.0.hang.borrow_mut().take() {
            cb.terminate();
            return true;
        }
        let pid = self.0.renderer_pid.get();
        pid != 0 && crate::ffi::process::terminate(pid)
    }

    /// "Wait": the engine asks again if the page still does not respond.
    pub fn hang_wait(&self) {
        if let Some(cb) = self.0.hang.borrow_mut().take() {
            cb.wait();
        }
    }

    pub fn on_crashed(&self, f: impl FnMut(String) + 'static) {
        self.0.ev.crashed.set(Box::new(f));
    }

    pub fn on_auth(&self, f: impl FnMut(AuthChallenge, AuthResponder) + 'static) {
        self.0.ev.auth.set(Box::new(f));
    }

    pub fn on_load_end(&self, f: impl FnMut(i32) + 'static) {
        self.0.ev.load_end.set(Box::new(f));
    }
}

impl ViewInner {
    /// A DevTools protocol call finished: failures are logged, a waiting
    /// callback gets the result.
    pub(super) fn devtools_event(&self, method: &str, params: &[u8]) {
        // Collected first: a listener may add or remove listeners.
        let wanted: Vec<DevToolsEventFn> = self
            .devtools_listeners
            .borrow()
            .iter()
            .filter(|(_, methods, _)| methods.contains(&method))
            .map(|(_, _, f)| f.clone())
            .collect();
        if wanted.is_empty() {
            return;
        }
        let value = serde_json::from_slice(params).unwrap_or(serde_json::Value::Null);
        for f in wanted {
            // A listener that is already running (an event inside its own callback) skips it.
            if let Ok(mut f) = f.try_borrow_mut() {
                f(method, &value);
            }
        }
    }

    /// The answer to a call in an attached target's session ([`View::devtools_session_call`]).
    pub(super) fn devtools_session_result(&self, id: i32, result: DevToolsResult) {
        let done = self.devtools_calls.borrow_mut().remove(&id);
        if let Some((_, Some(done))) = done {
            done(result);
        }
    }

    pub(super) fn devtools_result(&self, id: i32, success: bool, result: &[u8]) {
        let Some((method, done)) = self.devtools_calls.borrow_mut().remove(&id) else { return };
        if !success {
            let text = String::from_utf8_lossy(&result[..result.len().min(300)]).into_owned();
            // Callers that handle the error log it themselves if needed.
            if done.is_none() {
                crate::log::warning!("DevTools method {method} failed: {text}");
            }
            if let Some(d) = done {
                let message = serde_json::from_slice::<serde_json::Value>(result)
                    .ok()
                    .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(str::to_string))
                    .unwrap_or(text);
                d(Err(message));
            }
            return;
        }
        if let Some(d) = done {
            d(serde_json::from_slice(result).map_err(|e| e.to_string()));
        }
    }

    /// A frame reported its audio state (`frame` = None: forget all frames,
    /// e.g. a new top-level document).
    /// `level`: 2 = audio, 1 = media without sound, 0 = nothing.
    pub(super) fn frame_audio(&self, frame: Option<String>, level: i32) {
        let (before, after, media_before, media_after) = {
            let mut set = self.audible_frames.borrow_mut();
            let mut silent = self.silent_frames.borrow_mut();
            let before = !set.is_empty();
            let media_before = before || !silent.is_empty();
            match frame {
                Some(f) => {
                    if level >= 2 {
                        set.insert(f.clone());
                    } else {
                        set.remove(&f);
                    }
                    if level == 1 {
                        silent.insert(f);
                    } else {
                        silent.remove(&f);
                    }
                }
                None => {
                    set.clear();
                    silent.clear();
                }
            }
            (before, !set.is_empty(), media_before, !set.is_empty() || !silent.is_empty())
        };
        if before != after {
            self.ev.audio.with(|f| f(after));
        }
        if media_before != media_after {
            self.ev.media.with(|f| f(media_after));
        }
    }

    /// Wipes our copy of a page message after the callback ran.
    pub(super) fn deliver_message(&self, source: &MessageSource, json: Zeroizing<String>) {
        self.ev.message.with(|f| f(source, &json));
    }
}

/// Window info for a hidden child browser of `parent`.
pub(super) fn child_window_info(parent: HWND) -> WindowInfo {
    WindowInfo {
        style: (WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | WS_TABSTOP).0,
        parent_window: sys::HWND(parent.0.cast()),
        bounds: Rect { x: 0, y: 0, width: 0, height: 0 },
        runtime_style: RuntimeStyle::ALLOY,
        ..Default::default()
    }
}

/// Where a parked tab view sits (child-window x): far left of any frame's client area.
const PARK_X: i32 = -32000;

thread_local! {
    /// The window-position batch of [`with_batched_moves`], while one is open.
    static MOVES: Cell<Option<windows::Win32::UI::WindowsAndMessaging::HDWP>> = const { Cell::new(None) };
}

/// Moves the views laid out in `f` together, in one `DeferWindowPos` batch (0.7.2, R6): the
/// shell, the page and DevTools of a resized window change size in the same step instead of
/// one after the other.
pub fn with_batched_moves<R>(f: impl FnOnce() -> R) -> R {
    use windows::Win32::UI::WindowsAndMessaging::{BeginDeferWindowPos, EndDeferWindowPos};
    // SAFETY: a batch for this thread's windows, ended below.
    let batch = unsafe { BeginDeferWindowPos(4) }.ok();
    let outer = MOVES.with(|m| m.replace(batch));
    let r = f();
    if let Some(h) = MOVES.with(|m| m.replace(outer)) {
        // SAFETY: the batch begun above (DeferWindowPos may have replaced the handle).
        let _ = unsafe { EndDeferWindowPos(h) };
    }
    r
}

/// Moves one of the engine's child windows, into the open batch if there is one.
fn move_child(h: HWND, x: i32, y: i32, width: i32, height: i32) {
    use windows::Win32::UI::WindowsAndMessaging::DeferWindowPos;
    let flags = SWP_NOZORDER | SWP_NOACTIVATE;
    if let Some(batch) = MOVES.with(|m| m.get()) {
        // SAFETY: the engine's child window of this thread, added to our open batch.
        match unsafe { DeferWindowPos(batch, h, None, x, y, width, height, flags) } {
            Ok(next) => {
                MOVES.with(|m| m.set(Some(next)));
                return;
            }
            // A failed DeferWindowPos ends the batch; the remaining moves go one by one.
            Err(_) => MOVES.with(|m| m.set(None)),
        }
    }
    // SAFETY: the engine's own child window; no z-order change.
    unsafe {
        let _ = SetWindowPos(h, None, x, y, width, height, flags);
    }
}
