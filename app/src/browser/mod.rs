//! Browser host: owns the window, the shell/popup views and one browser
//! view per live tab, and turns `TabModel` effects into engine calls.
//! All policy (tabs, shortcuts, origins, navigation, layout) lives in core.

use crate::ffi::cef::{
    self as engine, DownloadControl, InternalResponse, KeyPress, LoadingState, Menu, MessageSource, NewWindow, Role,
    Scripts, View, ViewOptions,
};
use crate::ffi::window::{ScreenRect, Window, WindowEvents};
use crate::log::{info, warning};
use crate::paths::DataDirs;
use lb_core::assets;
use lb_core::downloads::Downloads;
use lb_core::keys::{self, Command};
use lb_core::layout;
use lb_core::pages::{self, Page};
use lb_core::protocol::{
    self, Channel, ContentMessage, Envelope, Event, NavState, PopupContent, PopupKind, PopupRect, Request, Sender,
    Source, TabAction, UnlockPurpose, ZoomAction,
};
use lb_core::settings::{Settings, Startup};
use lb_core::storage::{now_ms, Store};
use lb_core::tabs::{CloseMany, Effect, Position, Tab, TabId, TabModel};
use lb_core::urlclean::{self, LoadFailure};
use lb_core::windows::{Bounds, Op, SessionV2, WindowId, Workspace};
use std::borrow::Cow;
use std::cell::{Cell, OnceCell, Ref, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;

const SHELL_URL: &str = "https://shell.krunk.invalid/shell.html";
const POPUP_URL: &str = "https://shell.krunk.invalid/popup.html";
const SESSION_KEY: &str = "session";
/// Timer that saves the session shortly after the last tab change.
const SESSION_TIMER: usize = 1;
/// Zoom watcher: Ctrl+wheel and per-site zoom change the engine's zoom without telling the
/// host (CEF 156 has no zoom callback); the active tab is read every 100 ms while a Krunk
/// window is in front, and the toolbar is updated on a change.
const ZOOM_TIMER: usize = 15;
const ZOOM_WATCH_MS: u32 = 100;
const SESSION_DEBOUNCE_MS: u32 = 2000;
/// The most tabs one hand-over of launch addresses opens (0.12.1).
const MAX_LAUNCH_TABS: usize = 20;

mod account;
mod agent;
mod agent_panel;
mod ai_keys;
mod ai_settings;
mod blocking;
mod bookmarks_bar;
mod bounce;
mod cast;
mod cdp;
mod certs;
mod devtools;
mod dns_host;
mod downloads;
mod drag;
mod ext;
mod favicons;
mod filter_lists;
mod find;
mod flight;
mod frame;
mod hang;
mod hints;
mod http_auth;
mod image_menu;
mod import;
mod input;
mod integrity;
mod jobs;
mod js_dialogs;
mod library;
mod macros;
mod navmenu;
mod omnibox;
#[cfg(feature = "perf-probe")]
mod perf_probe;

/// 0.26.0: "Preload pages for faster browsing" as the engine gets it. Measurement builds:
/// `KRUNK_PERF_OFF=preload` turns it off whatever the setting says (the F-pre A/B).
pub fn preload_effective(s: &Settings) -> bool {
    #[cfg(feature = "perf-probe")]
    if perf_probe::off("preload") {
        return false;
    }
    s.preload_pages
}
mod permissions;
mod pip;
mod pointer;
mod power;
mod scripts_page;
mod segmented;
mod session_history;
mod sessionlog;
mod settings_host;
mod siteinfo;
mod source;
mod spare;
mod spare_tab;
mod status;
mod storage;
mod suggest;
mod sync;
mod tablist;
mod tabpreview;
mod tasks;
mod toolbar;
mod updater;
mod userscripts;
mod vpn;
mod warm;
mod wasm;

pub use power::PowerOptions;
use power::{MEMREPORT_TIMER, POWER_TIMER};
mod vault;
mod vault_recovery;

use settings_host::EXIT_TIMER;

use jobs::{Jobs, APP_JOB};
use vault::{VaultHost, CLIPBOARD_TIMER, VAULT_TIMER};

pub(crate) use blocking::LOG_BLOCKED;
use blocking::{
    Deferred, FilterState, NetShared, TabNet, APP_DEFERRED, APP_FILTERS_READY, APP_SHIELD, SHIELD_TIMER, UPDATE_TIMER,
};
/// Background behind the UI views (matches --bg in common.css).
const UI_BACKGROUND: u32 = 0xFFF3_F4F6;
/// The same in the dark theme: the shell view shows it while it is resized (0.7.2, R6).
const UI_BACKGROUND_DARK: u32 = 0xFF1F_2023;
/// How long a tab switch keeps the old page while the new view has not loaded once, and the
/// pause after its load before the swap (R7). 0.15.0: 500 ms (was 1000), in core.
const REVEAL_TIMEOUT_MS: i64 = lb_core::reveal::REVEAL_TIMEOUT_MS;
/// A frame for the compositor to present what the page drew (0.25.0: was 50).
const REVEAL_SETTLE_MS: i64 = 16;
/// How long the old page stays beneath the new one after a tab switch (0.7.3).
const HIDE_OLD_VIEW_MS: i64 = 100;
/// What a page without a background of its own gets (`Emulation.setDefaultBackgroundColorOverride`).
const PAGE_DEFAULT_WHITE: u32 = 0xFFFF_FFFF;
/// What a popup window shows before its page has painted (0.7.2): `--bg-raised` of the theme,
/// so a menu shown for the first time is never a light box in the dark theme.
const POPUP_BACKGROUND_DARK: u32 = 0xFF2B_2D31;
const POPUP_BACKGROUND_LIGHT: u32 = 0xFFFF_FFFF;

/// What a tab view shows before its page has painted (0.7.0, R7): the theme's page colour
/// (`--bg` in ui/shared/common.css), never black. 0.32.0: the theme alone decides it (Default,
/// Light, Dark); the custom background colour of Settings → Appearance is the chrome's (0.15.0
/// to 0.31 used it here, so Krunk's pages took it on). Web pages that set no background of their
/// own still get white (`Emulation.setDefaultBackgroundColorOverride`, view.rs).
fn theme_background(dark: bool) -> u32 {
    lb_core::color::page_background_argb(dark)
}

/// The engine's default background (`CefSettings.background_color`, 0.15.0) at start: the
/// colour of [`theme_background`] for the saved theme.
pub fn engine_background(s: &Settings) -> u32 {
    let dark = match s.theme {
        lb_core::settings::Theme::Dark => true,
        lb_core::settings::Theme::Light => false,
        lb_core::settings::Theme::System => crate::ffi::window::system_prefers_dark(),
    };
    theme_background(dark)
}

/// Live state of a tab's browser view.
struct TabView {
    view: View,
    /// Set right before the host itself navigates, so the navigation
    /// policy can tell host navigations from page-initiated ones.
    host_navigation: Rc<Cell<bool>>,
    can_go_back: bool,
    can_go_forward: bool,
    /// The engine's last loading state. The tab's own flag follows it, but a view made before
    /// its tab (the new tab page made ahead) reports its load end before the tab exists: the
    /// tab takes this when it adopts the view (0.25.1).
    loading: bool,
    /// The current find-in-page term.
    find_query: String,
    /// Shield counter, cosmetic data and HTTPS-only state of the page.
    net: Rc<TabNet>,
    /// Sleep stage and when it was entered.
    stage: Cell<lb_core::memory::Stage>,
    stage_since: Cell<i64>,
    /// The page is playing audio (never put to sleep).
    audio: Rc<Cell<bool>>,
    /// Media is playing, with or without sound (0.20.1: not put to sleep unless the user
    /// turned `keepMediaTabsAwake` off).
    media: Rc<Cell<bool>>,
    /// The page uses the camera / the microphone (the address bar's chip).
    media_use: Cell<(bool, bool)>,
    /// Downloads in progress started by this tab (never put to sleep).
    downloads: Rc<Cell<u32>>,
    /// DevTools is docked next to the page (open or opening).
    devtools: Cell<bool>,
    /// The view has finished loading once (0.7.0, R7): before that it may show a blank frame,
    /// so a tab switch keeps the old page on screen until then.
    loaded_once: Cell<bool>,
    /// 0.25.0: shown to the engine and drawn since (a switch can bring it on top at once); false
    /// from the moment it is shown again after being hidden until its page says `shown`.
    frame_ready: Cell<bool>,
    /// Until the tab reports an address other than `about:blank`: the engine's empty first
    /// document is not shown in the bar (0.7.2, R1).
    blank_start: Cell<bool>,
    /// The page does not respond (the engine said so; 0.11.0).
    unresponsive: Cell<bool>,
    /// The view started at `about:blank` before its first page (edited headers): that entry
    /// leaves the tab's history once the page is there (0.11.1; Back offered about:blank).
    started_blank: Cell<bool>,
    /// "Wait" was chosen: no prompt until then (ms).
    hang_quiet_until: Cell<i64>,
    /// The last icon handled (its site and a hash of its bytes): an animated or re-announced
    /// icon with the same bytes is not encoded, stored and sent again (0.11.0).
    last_favicon: Cell<u64>,
    /// 0.35.0: how the next recorded visit was made (typed in the address bar, else a link).
    visit_type: Cell<lb_core::frecency::VisitType>,
    /// 0.35.0: the history visit of the page shown, and how long it has been in front (ms):
    /// at a minute it counts as an interesting visit (once).
    visit_id: Cell<Option<i64>>,
    front_ms: Cell<i64>,
}

/// The popup view in its popup window, shared by all frames: it is owned by the frame it
/// is shown for (created hidden at start).
pub(super) struct Popup {
    window: Window,
    view: Option<View>,
    ready: bool,
    /// Content shown now, or waiting for the popup document to be ready.
    content: Option<PopupContent>,
    /// The frame the popup belongs to now.
    owner: Option<WindowId>,
    /// Content posted and not painted yet: the window shows (or moves) once the popup
    /// answers `PopupShown` for it (0.11.0).
    pending: Option<PendingShow>,
    /// What the shown content was asked to hang on (0.15.4): its place is worked out again
    /// from this whenever the popup reports its content's height.
    placed: Option<Placed>,
}

impl Popup {
    /// Open, or about to open for content being painted.
    pub(super) fn open(&self) -> bool {
        self.pending.is_some() || self.window.is_visible()
    }
}

/// A popup's anchor: the rectangle it was asked for (shell CSS px), with the window origin,
/// scale and work area of that moment.
#[derive(Clone, Copy)]
pub(super) struct Placed {
    css: PopupRect,
    anchor: layout::PopupAnchor,
    scale: f64,
    origin: (i32, i32),
    work: layout::Rect,
}

impl Placed {
    /// The popup's window rectangle for content `height_css` high.
    pub(super) fn rect_for(&self, height_css: f64) -> ScreenRect {
        let r = layout::place_popup(
            self.css,
            height_css.clamp(40.0, PopupRect::MAX),
            self.anchor,
            self.scale,
            self.origin,
            self.work,
        )
        .rect;
        ScreenRect { x: r.x, y: r.y, width: r.width, height: r.height }
    }

    /// The height (CSS px) the content can have without leaving its anchor.
    fn room_css(&self) -> f64 {
        layout::popup_room(self.css, self.anchor, self.scale, self.origin, self.work)
    }
}

/// Where a popup goes once its new content is painted.
#[derive(Clone, Copy)]
pub(super) struct PendingShow {
    seq: u64,
    rect: ScreenRect,
    focus: bool,
    /// When it was asked for, and whether the window was hidden then (0.25.5: the address
    /// bar's dropdown logs a slow first show).
    at: std::time::Instant,
    opening: bool,
}

/// How long a popup waits for its paint answer before it shows anyway (a stuck popup
/// renderer must not leave a click without a popup).
const POPUP_PAINT_WAIT_MS: i64 = 250;

/// How a popup opens (0.11.0; `KRUNK_POPUP_GATE`, for the VM check only): `hidden` (default:
/// the window stays hidden until its content is painted), `park` (shown off-screen until
/// then) or `off` (shown at once, as before 0.11.0).
fn popup_gate() -> &'static str {
    static GATE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    GATE.get_or_init(|| match std::env::var("KRUNK_POPUP_GATE").as_deref() {
        Ok("park") => "park".into(),
        Ok("off") => "off".into(),
        _ => "hidden".into(),
    })
}

/// One browser window (frame): its native window, its shell view (tab strip and toolbar)
/// and the shell's tab-row layout for hit testing. Its tabs are in the workspace.
pub(super) struct Frame {
    id: WindowId,
    window: Window,
    shell: RefCell<Option<View>>,
    hit_map: RefCell<Option<lb_core::frame::HitMap>>,
    active: Cell<bool>,
    /// The bookmarks bar shows in this window (laid out with it).
    bar: Cell<bool>,
    /// The zoom factor the toolbar shows (the zoom watcher pushes a change).
    last_zoom: Cell<f64>,
    /// The DPI the frame was last laid out for (0.15.4): a change is noticed even when
    /// Windows sends no DPI message for it (`check_frame_scales`).
    dpi: Cell<u32>,
}

/// Which popup window: the shared one, or the menu over it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PopupSlot {
    Main,
    Menu,
    /// The tab hover card (0.15.0): never activated, so it leaves the other two alone.
    Preview,
    /// The volume bar next to the floating video window (0.7.0, R8).
    Pip,
}

pub struct Browser {
    me: Weak<Browser>,
    /// The hidden application window (timers, worker-thread wake-ups, broadcasts).
    app: OnceCell<Window>,
    /// A frame created before the engine started (it gets the foreground), used for the
    /// first window.
    first_window: Cell<Option<Window>>,
    store: RefCell<Store>,
    settings: RefCell<Settings>,
    ws: RefCell<Workspace>,
    frames: RefCell<Vec<Rc<Frame>>>,
    views: RefCell<HashMap<TabId, TabView>>,
    popup: RefCell<Option<Popup>>,
    /// The task manager's previous byte samples (network rate).
    task_samples: tasks::TaskSamples,
    /// The download-start flight (an icon flying to the downloads button).
    flight: flight::FlightHost,
    /// A second popup window for a menu opened from inside the first one (an item of a
    /// bookmark folder dropdown): the dropdown stays open underneath, as in Chrome.
    menu_popup: RefCell<Option<Popup>>,
    /// The entries the open history menu offers, with its tab (0.8.0): a click can jump to
    /// these only.
    nav_offer: RefCell<Option<(TabId, Vec<i64>)>>,
    /// 0.31.0: the open overflow menu (what it offered, where its button is).
    toolbar: toolbar::ToolbarHost,
    /// Settings → Account (0.8.0).
    account: account::AccountHost,
    sync: sync::SyncHost,
    /// A site's HTTP sign-in dialog (0.8.0).
    http_auth: http_auth::HttpAuthHost,
    /// A page's open JavaScript dialog (0.12.4).
    js_dialogs: js_dialogs::JsDialogHost,
    /// The floating video's volume bar (created when first needed) and its state.
    pip_popup: RefCell<Option<Popup>>,
    /// Tab hover cards and their pictures (0.15.0).
    preview: tabpreview::PreviewHost,
    pip_bar: RefCell<Option<pip::PipBar>>,
    /// The menu popup is being hidden by the host (its deactivation is not the user leaving).
    menu_closing: Cell<bool>,
    /// The request being dispatched came from the menu popup's view.
    request_from: Cell<PopupSlot>,
    /// Numbers the popup contents that wait for their paint answer.
    popup_seq: Cell<u64>,
    /// Until then (ms) a lost activation does not close the popup (0.11.0).
    popup_hold_until: Cell<i64>,
    /// Views the engine is creating for a page's `window.open`, waiting for
    /// their tab's CreateView effect.
    adopted: RefCell<HashMap<TabId, (View, Rc<TabNet>)>>,
    downloads: RefCell<Downloads>,
    /// Downloads fetched in parts (segmented.rs).
    parts_jobs: segmented::PartsJobs,
    /// Engine downloads Krunk gave up (cancelled at their next update).
    abandoned_downloads: RefCell<std::collections::HashSet<u32>>,
    /// 0.30.2: views of closed tabs whose engine downloads still run, hidden on about:blank.
    /// The engine reports a download only to the browser that started it: closing it would
    /// leave the download running unseen (no progress, end, pause or cancel in the list).
    /// Each closes when its last download ends (`download_updated`).
    parked_views: RefCell<HashMap<TabId, ParkedView>>,
    /// Tabs auto-attached to their workers and frames while client hints are off (0.7.0).
    hints_attached: RefCell<std::collections::HashSet<TabId>>,
    /// When the list was loaded, and the addresses of the downloads the last close stopped.
    stopped_by_close: RefCell<(i64, Vec<String>)>,
    /// Running downloads by engine download id: our id and the controls
    /// (known after the first progress update).
    download_ops: RefCell<HashMap<u32, (u32, Option<DownloadControl>)>>,
    /// Button rect of the open bookmarks-bar folder dropdown.
    folder_anchor: Cell<Option<PopupRect>>,
    /// The open folder dropdown's first item in its folder (the bar's overflow, R10).
    folder_offset: Cell<u32>,
    /// The folders (with their offsets) a dropdown went down through, for "‹ Back".
    folder_stack: RefCell<Vec<(i64, u32)>>,
    /// The bookmark favicon probe's queue and log (0.11.0).
    favicon_probe: RefCell<favicons::ProbeState>,
    /// Swallows the click that closed a toolbar popup (see `lb_core::toggle`).
    toggle: RefCell<lb_core::toggle::ToggleGuard>,
    /// The link-status label (the address of the link under the mouse).
    status: status::StatusHost,
    /// Login suggestions under a focused field.
    suggest: suggest::SuggestHost,
    imports: import::ImportHost,
    permissions: permissions::PermissionHost,
    omnibox: omnibox::OmniboxHost,
    /// 0.12.0: the agent panels, the agents, the shared DevTools domains, userscripts,
    /// macros and the engine input they send.
    panel: agent_panel::PanelHost,
    agent: agent::AgentHost,
    cdp: cdp::CdpHost,
    /// The WASM memory inspector's sessions (0.19.0).
    wasm: wasm::WasmHost,
    userscripts: userscripts::UserscriptHost,
    macros: macros::MacroHost,
    input: input::InputHost,
    /// Some tab was given a user agent other than the one the engine started with.
    ua_overridden: Cell<bool>,
    /// Tabs started at about:blank because of edited headers: their real first URL.
    first_url: RefCell<HashMap<TabId, String>>,
    /// The engine's own client hints (read from the shell page once it loaded): the
    /// metadata of an override that changes only the user agent or the language.
    engine_hints: RefCell<Option<lb_core::headers::ClientHints>>,
    /// A tab switch waiting for the new view's first load: (window, old tab, new tab).
    /// Per window (0.11.0; one shared slot let a switch in another window cancel this one's):
    /// the tab still on screen and the tab waiting to be revealed.
    pending_reveal: RefCell<lb_core::reveal::Reveals<WindowId, TabId>>,
    /// 0.15.0: the views of closed tabs kept on screen until the next tab of their window has
    /// painted (`Reveals::keep`); they are no longer in `views`.
    kept_views: RefCell<HashMap<TabId, View>>,
    /// 0.25.0 trace (`KRUNK_PERF_TRACE`): the input that starts a tab change, and the changes
    /// under way (written out once the new tab is on top).
    perf_input: Cell<Option<(&'static str, i64)>>,
    perf_recs: RefCell<HashMap<TabId, lb_core::perftrace::Rec>>,
    /// 0.25.0: tabs woken beneath the page on screen ahead of a likely switch (`warm.rs`).
    warm: RefCell<lb_core::warm::Warm<TabId>>,
    /// 0.25.0: the pre-loaded new tab page (`spare_tab.rs`), and the frame of the one being
    /// adopted.
    spare_tab: RefCell<Option<spare_tab::SpareTab>>,
    spare_tab_parent: Cell<Option<WindowId>>,
    /// The custom-DNS stub, once the settings asked for it.
    dns: RefCell<Option<crate::dns::Engine>>,
    /// Where the shell asked for the shield panel (it grows with its list from there).
    shield_anchor: Cell<Option<PopupRect>>,
    /// The tab krunk://adblock shows the blocked requests of (opened from its shield).
    adblock_source: Cell<Option<TabId>>,
    /// Where the bookmarks bar's menu opened (its editor opens there too).
    bookmark_menu_at: Cell<Option<PopupRect>>,
    dirs: DataDirs,
    filters: Rc<FilterState>,
    /// Blocking state shared with the engine's IO thread.
    net: Arc<NetShared>,
    /// A shield counter update is scheduled.
    shield_pending: Cell<bool>,
    deferred: RefCell<Vec<Deferred>>,
    power: PowerOptions,
    vaults: VaultHost,
    jobs: Jobs,
    /// The last toolbar state sent to each window (`send_nav_changed`).
    last_nav: RefCell<HashMap<WindowId, String>>,
    /// Page titles waiting to be written to history (`library::TITLE_TIMER`), by URL.
    pending_titles: RefCell<std::collections::BTreeMap<String, String>>,
    /// Settings the browser was started with (for "restart required").
    running_settings: Settings,
    restart_after_exit: Cell<bool>,
    exit_clearing: Cell<bool>,
    exit_cleared: Cell<bool>,
    closing: Cell<bool>,
    /// A new-tab page whose address bar must keep the keyboard focus until
    /// the user clicks into the page or navigates.
    address_focus: Cell<Option<TabId>>,
    /// The tab whose video went to the floating window automatically (setting `auto_pip`).
    auto_pip_tab: Cell<Option<TabId>>,
    /// The last tab asked to show a video in the floating window, and when (0.24.2): the
    /// video it replaces leaves PiP still playing, which is not the user's "Back to tab".
    pip_requested: Cell<Option<(TabId, i64)>>,
    /// Extensions (0.6.0).
    ext: ext::ExtHost,
    /// The extension request being dispatched came from the action popup (not the background).
    /// `krunk://sitedata` tabs and the site each was opened for.
    site_data: RefCell<HashMap<TabId, storage::SiteDataBinding>>,
    /// Pointer lock and full screen.
    pointer: pointer::PointerHost,
    /// Krunk's own update check.
    updates: updater::UpdateHost,
    /// Whether the installed files are this release's (0.7.0).
    integrity: integrity::IntegrityHost,
    /// A tab being dragged between windows.
    drag: Cell<Option<drag::TabDrag>>,
    /// When the last email link was opened (ms; 0.11.3).
    last_mailto: Cell<i64>,
    /// PDFs being fetched for the viewer (0.11.3): engine download id → tab, file.
    pdf_views: RefCell<HashMap<u32, (TabId, std::path::PathBuf)>>,
    /// During a tab drag: the other windows (topmost first) as they were at its start, and
    /// the dragged tab as their strips show it.
    drop_windows: RefCell<Vec<lb_core::frame::DropWindow>>,
    drag_ghost: RefCell<Option<lb_core::protocol::TabGhost>>,
    /// A tab drag is creating the window that follows the mouse: it shows without Windows'
    /// fade-in.
    tearing: Cell<bool>,
    /// A hidden frame with its shell loaded, for the next new window (0.11.1).
    spare: RefCell<Option<spare::SpareFrame>>,
    /// `post_shell` goes to the spare's shell only (it has just loaded).
    spare_only: Cell<bool>,
    /// A bookmark dragged out of a folder dropdown (host-driven, like a torn-off tab).
    bar_drag: Cell<Option<drag::BarDrag>>,
    /// The folder dropdown a bookmark menu was opened from (Esc goes back to it).
    menu_from_folder: Cell<Option<i64>>,
    /// The session was saved for the last time (exit): frames are going away, so later saves
    /// would lose their places.
    session_final: Cell<bool>,
    /// 0.36.0: tabs' back/forward lists, closed windows, the restore page.
    history: session_history::HistHost,
    /// "Save image as…" (0.12.2): image addresses whose download asks where to save it next,
    /// with the time they were asked for.
    save_image_as: RefCell<Vec<(String, i64)>>,
    /// The in-browser VPN (0.14.0).
    vpn: vpn::VpnHost,
    cast: cast::CastHost,
}

impl Browser {
    /// Opens the window, the shell and the first tabs. Runs once the engine
    /// is ready.
    pub fn start(
        window: Window,
        dirs: &DataDirs,
        store: Store,
        settings: Settings,
        power: PowerOptions,
        launch: Vec<String>,
    ) -> Result<Rc<Browser>, String> {
        if !window.exists() {
            return Err("The window was closed during start-up".into());
        }
        // What the engine runs with (CEF's switches and Krunk's merged; 0.7.1).
        info!("engine command line: {}", crate::ffi::cef::command_line());
        let running_settings = settings.clone();
        let browser = Rc::new_cyclic(|me| Browser {
            me: me.clone(),
            app: OnceCell::new(),
            first_window: Cell::new(Some(window)),
            store: RefCell::new(store),
            settings: RefCell::new(settings),
            ws: RefCell::new(Workspace::new()),
            frames: RefCell::new(Vec::new()),
            views: RefCell::new(HashMap::new()),
            popup: RefCell::new(None),
            task_samples: tasks::TaskSamples::default(),
            flight: flight::FlightHost::default(),
            menu_popup: RefCell::new(None),
            nav_offer: RefCell::new(None),
            toolbar: toolbar::ToolbarHost::default(),
            account: account::AccountHost::default(),
            sync: sync::SyncHost::default(),
            http_auth: http_auth::HttpAuthHost::default(),
            js_dialogs: js_dialogs::JsDialogHost::default(),
            pip_popup: RefCell::new(None),
            preview: tabpreview::PreviewHost::default(),
            pip_bar: RefCell::new(None),
            menu_closing: Cell::new(false),
            request_from: Cell::new(PopupSlot::Main),
            popup_seq: Cell::new(0),
            popup_hold_until: Cell::new(0),
            adopted: RefCell::new(HashMap::new()),
            downloads: RefCell::new(Downloads::new()),
            parts_jobs: segmented::PartsJobs::default(),
            abandoned_downloads: RefCell::new(Default::default()),
            parked_views: RefCell::new(HashMap::new()),
            hints_attached: RefCell::new(Default::default()),
            stopped_by_close: RefCell::new((0, Vec::new())),
            download_ops: RefCell::new(HashMap::new()),
            folder_anchor: Cell::new(None),
            folder_offset: Cell::new(0),
            folder_stack: RefCell::new(Vec::new()),
            favicon_probe: RefCell::new(favicons::ProbeState::default()),
            toggle: RefCell::new(lb_core::toggle::ToggleGuard::default()),
            status: status::StatusHost::default(),
            suggest: suggest::SuggestHost::default(),
            imports: import::ImportHost::default(),
            permissions: permissions::PermissionHost::default(),
            omnibox: omnibox::OmniboxHost::default(),
            panel: agent_panel::PanelHost::default(),
            agent: agent::AgentHost::default(),
            cdp: cdp::CdpHost::default(),
            wasm: wasm::WasmHost::default(),
            userscripts: userscripts::UserscriptHost::default(),
            macros: macros::MacroHost::default(),
            input: input::InputHost::default(),
            ua_overridden: Cell::new(false),
            first_url: RefCell::new(HashMap::new()),
            engine_hints: RefCell::new(None),
            pending_reveal: RefCell::new(lb_core::reveal::Reveals::default()),
            kept_views: RefCell::new(HashMap::new()),
            perf_input: Cell::new(None),
            perf_recs: RefCell::new(HashMap::new()),
            warm: RefCell::new(lb_core::warm::Warm::default()),
            spare_tab: RefCell::new(None),
            spare_tab_parent: Cell::new(None),
            dns: RefCell::new(None),
            bookmark_menu_at: Cell::new(None),
            adblock_source: Cell::new(None),
            shield_anchor: Cell::new(None),
            dirs: dirs.clone(),
            filters: Rc::new(FilterState::new()),
            net: Arc::new(NetShared::default()),
            shield_pending: Cell::new(false),
            deferred: RefCell::new(Vec::new()),
            power,
            vaults: VaultHost::default(),
            jobs: Jobs::new(),
            last_nav: RefCell::default(),
            pending_titles: RefCell::default(),
            running_settings,
            restart_after_exit: Cell::new(false),
            exit_clearing: Cell::new(false),
            exit_cleared: Cell::new(false),
            closing: Cell::new(false),
            address_focus: Cell::new(None),
            auto_pip_tab: Cell::new(None),
            pip_requested: Cell::new(None),
            ext: ext::ExtHost::new(),
            site_data: RefCell::new(HashMap::new()),
            pointer: pointer::PointerHost::default(),
            updates: updater::UpdateHost::new(dirs.update_status()),
            integrity: integrity::IntegrityHost::default(),
            drag: Cell::new(None),
            last_mailto: Cell::new(0),
            pdf_views: RefCell::new(HashMap::new()),
            drop_windows: RefCell::new(Vec::new()),
            drag_ghost: RefCell::new(None),
            tearing: Cell::new(false),
            spare: RefCell::new(None),
            spare_only: Cell::new(false),
            bar_drag: Cell::new(None),
            menu_from_folder: Cell::new(None),
            session_final: Cell::new(false),
            history: session_history::HistHost::default(),
            save_image_as: RefCell::new(Vec::new()),
            vpn: vpn::VpnHost::default(),
            cast: cast::CastHost::default(),
        });
        let app = Window::create_app(Rc::new(AppEvents(browser.me.clone())))?;
        let _ = browser.app.set(app);
        browser.net.set_notifier(app.notifier());
        // 0.14.0: a VPN that connects at start is the engine's proxy before any page loads and
        // the route of Krunk's own requests before any of them starts (the filter lists,
        // extensions, DNS, updates, sync and the integrity check all come after this).
        let online = browser.init_vpn();
        browser.init_filters();
        browser.init_extensions();
        browser.start_bounce_timer();
        browser.apply_dns();
        browser.init_vault();
        engine::set_internal_server(browser.server());
        let weak = browser.me.clone();
        // Started again without an address (one with addresses hands them over itself:
        // AppEvents::launch); the engine passes no arguments on.
        engine::on_relaunch(move |_args| {
            if let Some(b) = weak.upgrade() {
                info!("Krunk was started again; opening a new tab");
                b.open_launch(&[]);
            }
        });
        engine::set_color_scheme(browser.color_scheme());
        // The popup (menus, prompts, the pointer-lock hint) is created now,
        // hidden: creating its browser later would take the keyboard focus
        // from the page once (a game would see the window lose focus).
        browser.create_popup(window, PopupSlot::Main);
        if online {
            browser.restore_or_open_start(launch);
        } else {
            browser.open_offline_start(launch.len());
        }
        if browser.frames.borrow().is_empty() {
            return Err("Cannot create the browser window".into());
        }
        browser.init_updates();
        import::remove_stale_import_copies();
        browser.init_favicon_probe();
        browser.init_app_identity();
        browser.start_hang_timer();
        browser.init_integrity();
        browser.start_power_timer();
        browser.start_interest_timer();
        browser.init_sync();
        browser.sessionlog_init();
        if let Some(w) = browser.app() {
            w.set_timer(ZOOM_TIMER, ZOOM_WATCH_MS);
        }
        browser.mem_report_line("start");
        Ok(browser)
    }

    /// The current (most recently used) frame's window.
    fn window(&self) -> Option<Window> {
        self.cur().map(|f| f.window)
    }

    /// The hidden application window: timers and worker-thread notifications.
    fn app(&self) -> Option<Window> {
        self.app.get().copied()
    }

    fn frame(&self, win: WindowId) -> Option<Rc<Frame>> {
        self.frames.try_borrow().ok()?.iter().find(|f| f.id == win).cloned()
    }

    /// The current (most recently used) frame: where new tabs, menus and prompts go.
    fn cur(&self) -> Option<Rc<Frame>> {
        let win = self.ws.try_borrow().ok()?.current()?;
        self.frame(win)
    }

    fn cur_id(&self) -> Option<WindowId> {
        self.ws.try_borrow().ok()?.current()
    }

    fn all_frames(&self) -> Vec<Rc<Frame>> {
        self.frames.try_borrow().map(|f| f.clone()).unwrap_or_default()
    }

    /// The window a tab is in.
    fn window_of(&self, tab: TabId) -> Option<WindowId> {
        self.ws.try_borrow().ok()?.window_of(tab)
    }

    /// Input arrived from `win` (a key, a click into its shell): it is the current window.
    fn make_current(&self, win: WindowId) {
        if let Ok(mut ws) = self.ws.try_borrow_mut() {
            if ws.current() != Some(win) {
                ws.focus(win);
            }
        }
    }

    /// The current window's tab model.
    fn model(&self) -> Option<Ref<'_, TabModel>> {
        let ws = self.ws.try_borrow().ok()?;
        let win = ws.current()?;
        Ref::filter_map(ws, |ws| ws.model(win)).ok()
    }

    /// The active tab id of the current window.
    fn active_id(&self) -> Option<TabId> {
        self.model()?.active_id()
    }

    /// The active tab of the current window.
    fn active_tab(&self) -> Option<Ref<'_, Tab>> {
        Ref::filter_map(self.model()?, |m| m.active()).ok()
    }

    /// A tab in any window.
    fn tab(&self, id: TabId) -> Option<Ref<'_, Tab>> {
        Ref::filter_map(self.ws.try_borrow().ok()?, |ws| ws.tab(id)).ok()
    }

    /// Updates a tab's fields wherever it is.
    fn with_tab(&self, id: TabId, f: impl FnOnce(&mut TabModel, TabId)) {
        if let Ok(mut ws) = self.ws.try_borrow_mut() {
            ws.with_tab(id, f);
        }
    }

    // ------------------------------------------------------------ startup

    /// A frame for window `win` (op `CreateWindow`), with its shell.
    fn create_frame(&self, win: WindowId, bounds: Option<Bounds>, maximized: bool) {
        let window = match self.first_window.take() {
            // The frame shown at start-up: put it where the session had it.
            Some(w) => {
                if let Some(b) = bounds {
                    w.move_to(ScreenRect { x: b.x, y: b.y, width: b.width, height: b.height });
                }
                if maximized {
                    w.show(true);
                }
                w
            }
            None if self.adopt_spare(win, bounds, maximized) => return,
            None => {
                let rect = bounds.map(|b| ScreenRect { x: b.x, y: b.y, width: b.width, height: b.height });
                match Window::create_frame("Krunk", rect, false) {
                    Ok(w) => {
                        if self.tearing.get() {
                            w.set_transitions(false);
                        }
                        w.show(maximized);
                        w
                    }
                    Err(e) => {
                        warning!("window {win}: {e}");
                        return;
                    }
                }
            }
        };
        let frame = Rc::new(Frame {
            id: win,
            window,
            shell: RefCell::new(None),
            hit_map: RefCell::new(None),
            active: Cell::new(true),
            bar: Cell::new(false),
            last_zoom: Cell::new(1.0),
            dpi: Cell::new(window.dpi()),
        });
        window.set_events(Rc::new(FrameEvents { b: self.me.clone(), win }));
        self.frames.borrow_mut().push(frame.clone());
        self.apply_frame_theme();
        if let Err(e) = self.create_shell(&frame) {
            warning!("window {win}: {e}");
        }
    }

    fn create_shell(&self, frame: &Frame) -> Result<(), String> {
        let shell = self.new_shell(frame.window, Rc::new(Cell::new(Some(frame.id))))?;
        shell.set_visible(true);
        *frame.shell.borrow_mut() = Some(shell);
        self.layout();
        Ok(())
    }

    /// A shell view in `window`, for the frame whose id `id` holds (none yet: the spare frame).
    fn new_shell(&self, window: Window, id: Rc<Cell<Option<WindowId>>>) -> Result<View, String> {
        let shell = View::new(ViewOptions {
            role: Role::Shell,
            menu: Menu::None,
            private: false,
            scripts: Scripts::default(),
            background: if self.frame_dark() { UI_BACKGROUND_DARK } else { UI_BACKGROUND },
            policy: None,
        });
        shell.on_before_browse(|nav| assets::allow_navigation(Channel::Shell, "", &nav.url, true, nav.redirected));
        let weak = self.me.clone();
        shell.on_load_finished(move |_| {
            if let Some(b) = weak.upgrade() {
                b.probe_engine_hints();
            }
        });
        let weak = self.me.clone();
        let win = id.clone();
        shell.on_open_tab(move |url, _| {
            // Links in the shell never open windows; open them as tabs instead.
            if let (Some(b), Some(win)) = (weak.upgrade(), win.get()) {
                b.make_current(win);
                b.open_url(&url, true, false);
            }
        });
        let weak = self.me.clone();
        let win = id.clone();
        shell.on_message(move |source, json| {
            if let Some(b) = weak.upgrade() {
                match win.get() {
                    Some(win) => b.on_ui_message(Channel::Shell, Some(win), source, json),
                    None => b.spare_message(json),
                }
            }
        });
        let weak = self.me.clone();
        let win = id.clone();
        shell.on_crashed(move |reason| {
            let Some(b) = weak.upgrade() else { return };
            match win.get() {
                Some(win) => {
                    warning!("window {win}: the shell's renderer ended ({reason}); reloading it");
                    if let Some(s) = b.frame(win).and_then(|f| f.shell.borrow().clone()) {
                        s.navigate(SHELL_URL);
                    }
                }
                None => b.spare_crashed(),
            }
        });
        let weak = self.me.clone();
        let win = id.clone();
        shell.on_key(move |key| {
            weak.upgrade().zip(win.get()).is_some_and(|(b, win)| {
                b.make_current(win);
                b.on_key(key)
            })
        });
        // The spare frame's shell never takes the focus: its window is hidden, and the engine
        // focuses a browser that has loaded (0.11.1: the keyboard went to the hidden window).
        let spare = id.get().is_none();
        shell.on_set_focus(move |_| id.get().is_some());
        self.hook_focus(&shell, None);
        let started =
            if spare { shell.start_inactive(window.hwnd(), SHELL_URL) } else { shell.start(window.hwnd(), SHELL_URL) };
        started.map_err(|e| format!("Cannot create the browser window: {e}"))?;
        Ok(shell)
    }

    /// A view getting the focus closes the popup. The exception is the suggestion dropdown
    /// of tab `tab` itself: the engine reports the focus again when it moves into a frame of
    /// another process (a cross-origin iframe), right when that frame's field opened it.
    fn hook_focus(&self, c: &View, tab: Option<TabId>) {
        let weak = self.me.clone();
        c.on_got_focus(move || {
            if let Some(b) = weak.upgrade() {
                if tab.is_some()
                    && matches!(b.popup_kind(), Some(PopupKind::Suggest | PopupKind::CardFill | PopupKind::AddressFill))
                    && b.suggest_open_tab() == tab
                {
                    return;
                }
                b.hide_popup_by_focus_loss();
                // A click into the page (0.7.0, R5): the address bar of its window gives up its
                // selection and shows the page's address again.
                if let Some(id) = tab {
                    if let Some(win) = b.window_of(id) {
                        b.post_shell_to(win, &Event::BlurAddressBar);
                    }
                }
            }
        });
    }

    /// Keys typed into tab `id` (in whichever window it is now).
    fn hook_tab_keys(&self, id: TabId, c: &View) {
        let weak = self.me.clone();
        c.on_key(move |key| {
            weak.upgrade().is_some_and(|b| {
                if let Some(win) = b.window_of(id) {
                    b.make_current(win);
                }
                // 0.12.0: hotkey recording on krunk://scripts, then the macros' hotkeys.
                if b.macro_key(id, key) {
                    return true;
                }
                // krunk://scripts has its own find (its code editor): Ctrl+F, F3 and Ctrl+G go
                // to the page there.
                if matches!(
                    keys::command_for(key.vk, key.ctrl, key.shift, key.alt),
                    Some(Command::Find | Command::FindNext | Command::FindPrev)
                ) && b.tab(id).is_some_and(|t| Page::from_url(&t.url) == Some(Page::Scripts))
                {
                    return false;
                }
                b.on_key(key)
            })
        });
    }

    /// Light/dark preference for web content: `None` follows Windows.
    fn color_scheme(&self) -> Option<bool> {
        match self.settings.borrow().theme {
            lb_core::settings::Theme::System => None,
            lb_core::settings::Theme::Light => Some(false),
            lb_core::settings::Theme::Dark => Some(true),
        }
    }

    /// Krunk was started again: the addresses it was given in new tabs of the current window,
    /// or a new tab; the window comes to the front.
    fn open_launch(&self, urls: &[String]) {
        if let Some(w) = self.window() {
            w.bring_to_front();
        }
        if urls.is_empty() {
            self.new_tab(None, false);
        }
        for u in urls {
            self.new_tab(Some(u), false);
        }
    }

    /// `launch`: the addresses Krunk was started with (a link opened in another app); they open
    /// in new tabs after the restored session, or in the first window instead of its start page.
    fn restore_or_open_start(&self, launch: Vec<String>) {
        // 0.15.0: from the downloads table (storage V9).
        self.load_downloads();
        self.clear_pdf_views();
        let (startup, homepage) = {
            let s = self.settings.borrow();
            (s.startup, s.homepage.clone())
        };
        // Version 2 (every window); a 0.2.x session reads as one window.
        let saved: Option<SessionV2> =
            self.store.borrow().kv_get(SESSION_KEY).ok().flatten().and_then(|j| serde_json::from_str(&j).ok());
        let now = now_ms();
        let monitors: Vec<layout::Monitor> = crate::ffi::window::monitors()
            .into_iter()
            .map(|(a, dpi)| layout::Monitor {
                work: layout::Rect { x: a.x, y: a.y, width: a.width, height: a.height },
                dpi,
            })
            .collect();
        // On a visible monitor, and with the size in DIP it was saved with (0.15.4).
        let fit = |b: Bounds, dpi: Option<u32>| {
            let saved = layout::Rect { x: b.x, y: b.y, width: b.width, height: b.height };
            let r = layout::restore_window(saved, dpi, &monitors);
            Bounds { x: r.x, y: r.y, width: r.width, height: r.height }
        };
        let mut launch = launch.into_iter();
        // 0.36.0: after two unclean exits in a row, krunk://restore offers the session instead
        // of restoring it (a page in it may be what crashes Krunk).
        let offer = self.history_start() == lb_core::tabs::history::StartRestore::Offer
            && startup == Startup::RestoreSession
            && saved.as_ref().is_some_and(|s| !s.windows().is_empty());
        if offer {
            if let Some(s) = saved.clone() {
                info!("start: two or more unclean exits in a row; the session is offered on krunk://restore");
                self.history_set_offer(s);
            }
        }
        let ops = {
            let mut ws = self.ws.borrow_mut();
            let restored = match (startup, &saved) {
                (Startup::RestoreSession, Some(session)) if !offer => ws.restore(session, now, fit),
                _ => Vec::new(),
            };
            // Without restored tabs the window still opens where the last one was (0.15.4):
            // it used to get the default size at every start.
            let (bounds, maximized) = saved
                .as_ref()
                .and_then(|s| s.windows().get(s.focused_index()).cloned())
                .map(|w| (w.bounds.map(|b| fit(b, w.dpi)), w.maximized))
                .unwrap_or((None, false));
            if !restored.is_empty() {
                info!("session restored: {} window(s)", ws.len());
                restored
            } else if offer {
                ws.open_window(&Page::Restore.url(), false, bounds, maximized, now).2
            } else if let Some(first) = launch.next() {
                ws.open_window(&first, false, bounds, maximized, now).2
            } else if startup == Startup::Homepage && !homepage.is_empty() {
                ws.open_window(&homepage, false, bounds, maximized, now).2
            } else {
                ws.open_window("", false, bounds, maximized, now).2
            }
        };
        // Restored tabs show their favicons from the local cache (no network).
        {
            let store = self.store.borrow();
            let mut ws = self.ws.borrow_mut();
            let hosts: Vec<(TabId, String)> =
                ws.tabs().filter_map(|(_, t)| urlclean::host_of(&t.url).map(|h| (t.id, h))).collect();
            for (id, host) in hosts {
                if let Ok(Some(png)) = store.favicon(&host) {
                    ws.with_tab(id, |m, t| m.set_favicon(t, assets::png_data_url(&png)));
                }
            }
        }
        self.apply(ops);
        for url in launch {
            self.new_tab(Some(&url), false);
        }
        // The window used last was restored last; make sure it is in front.
        if let Some(f) = self.cur() {
            f.window.bring_to_front();
        }
    }

    /// 0.14.0: the VPN should connect at start and not even its stand-in could be put in
    /// place: no tab is restored or opened, only Settings → VPN, which says why and how to go
    /// on (Krunk stays offline until the VPN connects or auto-connect is turned off). The saved
    /// session is kept for the next start.
    fn open_offline_start(&self, dropped_launch_urls: usize) {
        self.load_downloads();
        if dropped_launch_urls > 0 {
            warning!("{dropped_launch_urls} address(es) from the command line not opened: the VPN couldn't start");
        }
        let url = Page::Settings.url_with_section(Some("vpn"));
        let ops = self.ws.borrow_mut().open_window(&url, false, None, false, now_ms()).2;
        self.apply(ops);
        if let Some(f) = self.cur() {
            f.window.bring_to_front();
        }
    }

    // ------------------------------------------------------------ effects

    fn apply(&self, ops: Vec<Op>) {
        let t_apply = crate::perf::now();
        let mut exit = false;
        // 0.15.0: a closed tab whose window shows another tab next keeps its page on screen
        // until that one has painted (no black or blank frame between the two).
        let handed = lb_core::reveal::handed_over(&ops);
        // 0.25.0: a plain switch (only activations) tells the shell the new active tab instead
        // of sending every window its whole list.
        let switched: Option<Vec<(WindowId, TabId)>> =
            (!ops.is_empty() && ops.iter().all(|o| matches!(o, Op::Activate { .. }))).then(|| {
                ops.iter()
                    .filter_map(|o| match o {
                        Op::Activate { win, to, .. } => Some((*win, *to)),
                        _ => None,
                    })
                    .collect()
            });
        for op in ops {
            match op {
                Op::CreateWindow { win, bounds, maximized } => self.create_frame(win, bounds, maximized),
                Op::CreateView { win, tab } => self.create_view(win, tab),
                Op::DestroyView { win, tab } => self.destroy_view(tab, handed.contains(&(win, tab)).then_some(win)),
                Op::Activate { win, from, to } => self.activate_view(win, from, to),
                Op::MoveView { tab, from, to } => self.move_view(tab, from, to),
                Op::CloseWindow(win) => self.close_frame(win),
                Op::Exit => exit = true,
            }
        }
        let t_tabs = crate::perf::now();
        match switched {
            Some(wins) => {
                for (win, to) in wins {
                    self.post_shell_to(win, &Event::TabActive { active: to });
                    self.refresh_tab_list(win);
                }
            }
            None => self.send_tabs(),
        }
        let t_nav = crate::perf::now();
        self.send_nav();
        if crate::perf::on() {
            self.perf_applied(t_apply, t_tabs, t_nav);
        }
        // Saved a moment later (0.11.1): a tear-off or a drop doesn't wait for the database.
        // Exit saves right away.
        if exit {
            self.save_session();
            self.begin_exit();
        } else {
            self.schedule_session_save();
        }
    }

    /// Runs a change of the current window's tab model and applies its effects.
    fn update_current(&self, f: impl FnOnce(&mut TabModel) -> Vec<Effect>) {
        let Some(win) = self.cur_id() else { return };
        let ops = self.ws.borrow_mut().update(win, |m| ((), f(m))).map(|(_, ops)| ops).unwrap_or_default();
        self.apply(ops);
    }

    /// Moves a live tab's view (and anything docked to it) into another frame.
    fn move_view(&self, tab: TabId, from: WindowId, to: WindowId) {
        let (Some(view), Some(target)) = (self.tab_view(tab), self.frame(to)) else { return };
        if view.reparent(target.window.hwnd()) {
            info!("tab {tab}: moved from window {from} to window {to}");
        } else {
            warning!("tab {tab}: could not move its view to window {to}");
        }
    }

    /// Closes a frame whose tabs are gone (closed or moved away).
    fn close_frame(&self, win: WindowId) {
        let frame = {
            let mut frames = self.frames.borrow_mut();
            let i = frames.iter().position(|f| f.id == win);
            i.map(|i| frames.remove(i))
        };
        let Some(frame) = frame else { return };
        // 0.25.0: the pre-loaded new tab page lives in a frame; it goes before that frame does.
        self.spare_tab_frame_closing(win);
        // A closed tab's page kept on screen goes with its window (0.15.0).
        let kept = self.pending_reveal.borrow_mut().release_window(win);
        if let Some(v) = kept.and_then(|t| self.kept_views.borrow_mut().remove(&t)) {
            v.close();
        }
        // Krunk's popups (menus, dropdowns, prompts) are owned by the window that last showed
        // them, and Windows destroys owned windows with their owner. Before 0.11.1 a window
        // closed by a tab merge took the popup with it, and from then on no menu opened in any
        // window (the operator saw ⋮ and every context menu go dead while moving tabs). They
        // go to a window that stays first.
        self.rehome_popups(frame.window);
        self.agent_panel_window_closed(win);
        if let Some(s) = frame.shell.borrow_mut().take() {
            s.close();
        }
        frame.window.destroy();
        info!("window {win} closed");
    }

    /// The popups owned by `closing` (a frame about to be destroyed) are hidden and owned by
    /// another frame, or by the hidden application window when none is left.
    fn rehome_popups(&self, _closing: Window) {
        self.hide_menu_popup(false);
        self.hide_tab_preview();
        self.hide_popup();
        let heir = self.all_frames().into_iter().map(|f| (Some(f.id), f.window)).next();
        let Some((owner, window)) = heir.or_else(|| self.app().map(|a| (None, a))) else { return };
        for slot in [PopupSlot::Main, PopupSlot::Menu, PopupSlot::Preview] {
            if let Ok(mut guard) = self.popup_slot(slot).try_borrow_mut() {
                if let Some(p) = guard.as_mut().filter(|p| p.window.exists()) {
                    p.window.set_owner(window);
                    p.owner = owner;
                }
            }
        }
    }

    /// A popup window was destroyed: unless Krunk is closing, its slot empties (the window and
    /// its view are gone) and the next popup creates a new one.
    fn popup_window_gone(&self, slot: PopupSlot) {
        let gone =
            self.popup_slot(slot).try_borrow().ok().is_some_and(|p| p.as_ref().is_some_and(|p| !p.window.exists()));
        if gone && !self.session_final.get() {
            warning!("popup: its window was destroyed; a new one is made for the next popup");
            if let Some(p) = self.popup_slot(slot).borrow_mut().take() {
                if let Some(c) = p.view {
                    c.close();
                }
            }
        }
    }

    /// The first page of a tab that started blank is there: the blank entry before it goes from
    /// the tab's history (Back is not offered for it, as in Chrome).
    fn forget_blank_start(&self, id: TabId) {
        let view = self.views.borrow().get(&id).filter(|v| v.started_blank.replace(false)).map(|v| v.view.clone());
        if let Some(v) = view {
            v.devtools_call("Page.resetNavigationHistory", &serde_json::json!({}), move |r| {
                if r.is_err() {
                    warning!("tab {id}: the blank first entry could not be removed from its history");
                }
            });
        }
    }

    /// A new (not started) tab view, with its network state.
    fn new_tab_view(&self, private: bool) -> (View, Rc<TabNet>) {
        let net = Rc::new(TabNet::new(self.net.clone(), private));
        let scripts = {
            let s = self.settings.borrow();
            #[cfg_attr(not(feature = "perf-probe"), allow(unused_mut))]
            let mut scripts = Scripts {
                page_tokens: s.adblock_enabled,
                login: true,
                audio: true,
                pointer_lock: true,
                notify: true,
                media: true,
            };
            #[cfg(feature = "perf-probe")]
            perf_probe::apply(&mut scripts);
            scripts
        };
        let view = View::new(ViewOptions {
            role: Role::Tab,
            menu: Menu::Page,
            private,
            scripts,
            background: self.tab_background(),
            policy: Some(net.policy()),
        });
        (view, net)
    }

    fn create_view(&self, win: WindowId, id: TabId) {
        let Some(window) = self.frame(win).map(|f| f.window) else { return };
        let (url, private, active) = {
            let ws = self.ws.borrow();
            let Some(m) = ws.model(win) else { return };
            match m.get(id) {
                Some(t) if t.is_live() => (t.url.clone(), t.private, m.active_id() == Some(id)),
                _ => return,
            }
        };
        // 0.25.0: the pre-loaded new tab page made for this id: it only moves into the window.
        if self.views.borrow().contains_key(&id) {
            self.spare_tab_adopted(win, id, active);
            return;
        }
        self.build_view(win, window, id, &url, private, active, false);
    }

    /// Makes, hooks and starts tab `id`'s view in `window` (its frame `win`).
    /// `ahead`: the pre-loaded new tab page, made without taking the keyboard (the engine
    /// activates a new browser's window; 0.11.1's spare frame had the same trap).
    #[allow(clippy::too_many_arguments)]
    fn build_view(
        &self,
        win: WindowId,
        window: Window,
        id: TabId,
        url: &str,
        private: bool,
        active: bool,
        ahead: bool,
    ) {
        let url = url.to_string();
        let adopted = self.adopted.borrow_mut().remove(&id);
        let popup = adopted.is_some();
        let (view, net) = adopted.unwrap_or_else(|| self.new_tab_view(private));
        let host_navigation = Rc::new(Cell::new(false));
        let media = Rc::new(Cell::new(false));
        let media2 = media.clone();
        view.on_media(move |playing| {
            info!("tab {id}: media {}", if playing { "playing" } else { "stopped" });
            media2.set(playing);
        });
        let audio = Rc::new(Cell::new(false));
        let audio2 = audio.clone();
        let weak_audio = self.me.clone();
        view.on_audio(move |playing| {
            info!("tab {id}: audio {}", if playing { "playing" } else { "stopped" });
            audio2.set(playing);
            if let Some(b) = weak_audio.upgrade() {
                b.send_tab_update(id);
            }
        });
        self.hook_tab(id, &view, host_navigation.clone(), net.clone());
        self.hook_blocking(id, &view, net.clone());
        self.ext_attach_tab(id, &view);
        self.userscripts_attach_tab(id, &view);
        self.agent_attach_tab(id, &view);
        self.bounce_attach_tab(id, &view);
        self.hook_downloads(&view, Some(id));
        // A popup's browser is being created by the engine already.
        // 0.36.0: a tab with a stored back/forward list starts blank and gets it back.
        let restore = if popup || ahead { None } else { self.history_for_new_view(id, &url) };
        if !popup {
            host_navigation.set(true);
            // With edited headers the tab starts blank and navigates once the engine has
            // acknowledged the override, so even the first request carries it.
            let first = if self.headers_overridden() {
                self.first_url.borrow_mut().insert(id, url.clone());
                "about:blank".to_string()
            } else if restore.is_some() {
                "about:blank".to_string()
            } else {
                url.clone()
            };
            let started =
                if ahead { view.start_inactive(window.hwnd(), &first) } else { view.start(window.hwnd(), &first) };
            if let Err(e) = started {
                warning!("tab {id}: {e}");
            }
        }
        if let Some(h) = restore {
            self.history_restore(id, h, url.clone(), 0);
        }
        // The active tab's new view is shown at once only if nothing else shows in the window;
        // otherwise the tab switch that follows keeps the old page until this one has loaded
        // (R7: a new view's first frame is blank).
        let other_shown =
            self.views.borrow().iter().any(|(t, v)| *t != id && self.window_of(*t) == Some(win) && v.view.is_visible())
                || self.pending_reveal.borrow().kept_tab_of(win).is_some();
        view.set_visible(active && !window.is_minimized() && !other_shown);
        net.set_tab(id, self.tab(id).is_some_and(|t| t.private));
        self.views.borrow_mut().insert(
            id,
            TabView {
                view,
                host_navigation,
                can_go_back: false,
                can_go_forward: false,
                loading: true,
                find_query: String::new(),
                net,
                stage: Cell::new(lb_core::memory::Stage::Awake),
                stage_since: Cell::new(now_ms()),
                audio,
                media,
                media_use: Cell::new((false, false)),
                downloads: Rc::new(Cell::new(0)),
                devtools: Cell::new(false),
                loaded_once: Cell::new(false),
                frame_ready: Cell::new(false),
                blank_start: Cell::new(!popup && !lb_core::pages::is_blank(&url)),
                unresponsive: Cell::new(false),
                started_blank: Cell::new(self.first_url.borrow().contains_key(&id)),
                hang_quiet_until: Cell::new(0),
                last_favicon: Cell::new(0),
                visit_type: Cell::new(lb_core::frecency::VisitType::Link),
                visit_id: Cell::new(None),
                front_ms: Cell::new(0),
            },
        );
        if active {
            self.layout();
            if self.cur_id() == Some(win) {
                self.focus_active();
            }
        }
        self.send_nav();
    }

    fn hook_tab(&self, id: TabId, c: &View, host_navigation: Rc<Cell<bool>>, net: Rc<TabNet>) {
        self.hook_focus(c, Some(id));
        self.hook_tab_keys(id, c);
        self.hook_permissions(id, c);
        // The address of the document the view shows (the engine's last address change). A
        // popup's tab is recorded with its target before anything is shown there; the
        // navigation policy needs what is really there (0.11.7, audit C3).
        let committed: Rc<RefCell<String>> = Rc::default();
        let committed_nav = committed.clone();

        let weak = self.me.clone();
        let net_start = net.clone();
        c.on_before_browse(move |nav| {
            let t = crate::perf::now();
            let Some(b) = weak.upgrade() else { return false };
            let host = host_navigation.replace(false);
            // An email link (0.11.3): the page stays; the user's email app or site opens.
            if lb_core::mailto::is_mailto(&nav.url) {
                let url = nav.url.clone();
                b.defer(move |b| b.open_mailto(id, &url));
                return false;
            }
            let current = committed_nav.borrow().clone();
            let allow = assets::allow_navigation(Channel::Tab, &current, &nav.url, host, nav.redirected);
            // A server's redirect to an extension's page: only to a web-accessible one (0.17.0).
            let allow = allow && (!nav.redirected || b.ext_redirect_allowed(&nav.url));
            if !allow {
                info!("tab {id}: blocked navigation to an internal or unsupported URL");
                // A tab that shows nothing yet (a popup whose first address was refused) shows
                // about:blank, not the refused address (0.11.7, audit C3).
                if current.is_empty() {
                    b.defer(move |b| {
                        b.with_tab(id, |m, t| {
                            m.set_url(t, "about:blank");
                            m.set_title(t, "");
                        });
                        b.tab_changed(id);
                    });
                }
                return false;
            }
            // 0.24.0: signed in to the account, Krunk signs its own website in; the tab goes on
            // to the sign-in page with a code (or to this address if that fails).
            if b.auto_sign_in_navigation(id, &nav.url) {
                return false;
            }
            if !nav.redirected {
                net_start.note_navigation(&nav.url, host);
            }
            b.bounce_leaving(id, &current, nav, host);
            if let Some(rewritten) = b.navigation_starting(&net_start, &nav.url, nav.redirected) {
                // Cancel and restart at the cleaned/upgraded URL.
                b.defer(move |b| b.navigate_tab(id, &rewritten));
                return false;
            }
            b.with_tab(id, |m, t| m.set_loading(t, true));
            b.tab_changed(id);
            // 0.15.0: the tab goes elsewhere: a sign-in it waits for is refused.
            if !nav.redirected {
                b.defer(move |b| b.http_auth_tab_gone(id));
            }
            // A new page: the old one's pointer lock ends.
            b.release_pointer_of(id, lb_core::pointer_lock::Release::Navigated);
            crate::perf::load_before_browse(id, t, nav.redirected, host, net_start.perf_cost());
            true
        });
        // 0.26.0 load trace: the renderer's cost of Krunk's scripts per page context.
        c.on_perf_context(move |scriptlet_us, script_us| crate::perf::load_scripts(id, scriptlet_us, script_us));
        let weak = self.me.clone();
        let net_cert = net.clone();
        c.on_cert_error(move |seen| weak.upgrade().is_some_and(|b| b.cert_error_seen(id, &net_cert, seen)));
        let weak = self.me.clone();
        c.on_loading(move |state: LoadingState| {
            if !state.loading {
                crate::perf::load_mark(id, crate::perf::Mark::LoadingDone);
            }
            let _s = crate::perf::LoadSpan::handler(id, "loading");
            if let Some(b) = weak.upgrade() {
                if let Some(v) = b.views.try_borrow_mut().ok().as_mut().and_then(|v| v.get_mut(&id)) {
                    v.can_go_back = state.can_go_back;
                    v.can_go_forward = state.can_go_forward;
                    v.loading = state.loading;
                }
                b.with_tab(id, |m, t| m.set_loading(t, state.loading));
                b.tab_changed(id);
                if !state.loading {
                    b.address_focus_loaded(id);
                    b.history_snapshot_soon(id);
                    // Krunk's own pages are revealed by their `ready`, sent once they have
                    // painted (0.15.0): the load can end a frame before that (a #121212 frame
                    // of an unstyled dark canvas on the VM).
                    if !b.tab(id).is_some_and(|t| Page::from_url(&t.url).is_some()) {
                        b.first_load_done(id);
                    }
                }
            }
        });
        let weak = self.me.clone();
        c.on_set_focus(move |from_navigation| weak.upgrade().is_none_or(|b| b.tab_wants_focus(id, from_navigation)));
        let weak = self.me.clone();
        let net_done = net.clone();
        c.on_load_finished(move |error| {
            if let Some(b) = weak.upgrade() {
                let _s = crate::perf::LoadSpan::handler(id, "load_finished");
                b.ext_tab_event("tabUpdated", serde_json::json!({ "tabId": id }));
                b.ext_tab_left_page(id);
                {
                    let _s = crate::perf::LoadSpan::step(id, "navigation_completed");
                    b.navigation_completed(id, &net_done, error.map(LoadFailure::from_net_error));
                }
                if error.is_none() {
                    let _s = crate::perf::LoadSpan::step(id, "preview_loaded");
                    b.preview_loaded(id);
                }
                // Once per top-level navigation, when it loaded.
                if net_done.visit_pending.replace(false) && error.is_none() {
                    b.record_visit(id);
                }
                b.tab_changed(id);
            }
            // After the handlers above: their time is in the line.
            crate::perf::load_done(id, net_done.perf_cost());
        });
        let weak = self.me.clone();
        let net_address = net.clone();
        c.on_address(move |url| {
            let _s = crate::perf::LoadSpan::handler(id, "address");
            committed.replace(url.clone());
            net_address.committed.replace(url.clone());
            if let Some(b) = weak.upgrade() {
                // The engine's empty first document of a tab on its way to another page (edited
                // headers start blank) is not the tab's address: the bar never shows it (R1).
                if b.views.borrow().get(&id).is_some_and(|v| v.blank_start.get()) {
                    if lb_core::pages::is_blank(&url) {
                        return;
                    }
                    if let Some(v) = b.views.borrow().get(&id) {
                        v.blank_start.set(false);
                    }
                    b.forget_blank_start(id);
                }
                crate::perf::load_mark(id, crate::perf::Mark::Commit);
                b.bounce_committed(id, &url);
                b.release_address_focus_unless(id, &url);
                b.hang_navigated(id);
                b.with_tab(id, |m, t| m.set_url(t, &url));
                b.apply_site_mute(id, &url);
                b.apply_notification_setting(id, &url);
                b.tab_changed(id);
                b.history_snapshot_soon(id);
            }
        });
        let weak = self.me.clone();
        c.on_title(move |title| {
            let _s = crate::perf::LoadSpan::handler(id, "title");
            if let Some(b) = weak.upgrade() {
                b.with_tab(id, |m, t| m.set_title(t, &title));
                b.record_title(id);
                b.tab_changed(id);
            }
        });
        let weak = self.me.clone();
        c.on_status(move |text| {
            if let Some(b) = weak.upgrade() {
                b.status_message(id, text);
            }
        });
        let weak = self.me.clone();
        c.on_favicon(move |png| {
            let _s = crate::perf::LoadSpan::handler(id, "favicon");
            if let Some(b) = weak.upgrade() {
                let key = {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    b.tab(id).and_then(|t| urlclean::host_of(&t.url)).hash(&mut h);
                    png.hash(&mut h);
                    h.finish()
                };
                if b.views.borrow().get(&id).is_some_and(|v| v.last_favicon.replace(key) == key) {
                    return;
                }
                b.with_tab(id, |m, t| m.set_favicon(t, assets::png_data_url(&png)));
                {
                    let _s = crate::perf::LoadSpan::step(id, "favicon_cache");
                    b.cache_favicon(id, &png);
                }
                b.send_tab_update(id);
            }
        });
        let weak = self.me.clone();
        c.on_new_window(move |nw| weak.upgrade().and_then(|b| b.open_new_window(id, nw)));
        let weak = self.me.clone();
        c.on_open_tab(move |url, foreground| {
            if let Some(b) = weak.upgrade() {
                b.open_link_in_tab(id, &url, foreground);
            }
        });
        let weak = self.me.clone();
        c.on_find_result(move |active, total| {
            if let Some(b) = weak.upgrade() {
                let win = b.window_of(id);
                if let Some(win) = win.filter(|w| b.ws.borrow().model(*w).is_some_and(|m| m.active_id() == Some(id))) {
                    b.post_shell_to(win, &Event::FindResult { active, total });
                }
            }
        });
        let weak = self.me.clone();
        c.on_message(move |source, json| {
            if let Some(b) = weak.upgrade() {
                b.on_tab_message(id, source, json);
            }
        });
        let weak = self.me.clone();
        c.on_created(move || {
            if let Some(b) = weak.upgrade() {
                b.cdp_forget(id);
                b.wasm_tab_created(id);
                b.ext_tab_created(id);
                b.userscripts_tab_created(id);
                b.hints_attach(id);
                let first = b.first_url.borrow_mut().remove(&id);
                b.apply_user_agent_to_then(id, move |b| {
                    if let Some(url) = first {
                        b.navigate_tab(id, &url);
                    }
                });
                if let (Some(dark), Some(v)) = (b.color_scheme(), b.tab_view(id)) {
                    v.set_color_scheme(Some(dark));
                }
                // The view was made with the theme's colour (what shows before the page has
                // painted, R7, and while it is resized, R6); a page without a background of its
                // own still gets white.
                if let Some(v) = b.tab_view(id).filter(|v| v.background() != PAGE_DEFAULT_WHITE) {
                    v.devtools_method(
                        "Emulation.setDefaultBackgroundColorOverride",
                        &serde_json::json!({ "color": { "r": 255, "g": 255, "b": 255, "a": 1 } }),
                    );
                }
            }
        });
        let weak = self.me.clone();
        c.on_auth(move |challenge, responder| {
            if let Some(b) = weak.upgrade() {
                b.http_auth_challenge(id, challenge, responder);
            }
        });
        let weak = self.me.clone();
        c.on_load_end(move |status| {
            crate::perf::load_end(id, status);
            let _s = crate::perf::LoadSpan::handler(id, "load_end");
            if let Some(b) = weak.upgrade() {
                b.js_dialog_load_end(id);
                b.http_auth_load_end(id, status);
            }
        });
        let weak = self.me.clone();
        c.on_crashed(move |reason| {
            warning!("tab {id}: renderer ended ({reason})");
            if let Some(b) = weak.upgrade() {
                b.release_pointer_of(id, lb_core::pointer_lock::Release::RendererGone);
                b.fullscreen_tab_gone(id);
                // Not inside the engine's callback: the crash page is a new navigation.
                b.defer(move |b| b.show_crashed_page(id));
            }
        });
        let weak = self.me.clone();
        c.on_unresponsive(move |hung| {
            if let Some(b) = weak.upgrade() {
                b.defer(move |b| b.tab_unresponsive(id, hung));
            }
        });
        let weak = self.me.clone();
        c.on_cast(move |name, json| {
            // Not inside the engine's call: it can come while Krunk itself sends a command.
            if let Some(b) = weak.upgrade() {
                b.defer(move |b| b.cast_message(id, &name, &json));
            }
        });
        let weak = self.me.clone();
        c.on_pointer_lock(move |frame, json| {
            if let Some(b) = weak.upgrade() {
                b.pointer_message(id, frame, &json);
            }
        });
        let weak = self.me.clone();
        c.on_view_source(move |url| {
            if let Some(b) = weak.upgrade() {
                b.view_source(id, Some(url));
            }
        });
        self.hook_page_menu(c, source::MenuFrom::Tab(id));
        let weak = self.me.clone();
        c.on_js_dialog(move |req, responder| {
            if let Some(b) = weak.upgrade() {
                b.defer(move |b| b.js_dialog(id, req, responder));
            }
        });
        let weak = self.me.clone();
        c.on_js_dialog_reset(move || {
            if let Some(b) = weak.upgrade() {
                b.defer(move |b| b.js_dialog_reset(id));
            }
        });
        let (weak, weak2) = (self.me.clone(), self.me.clone());
        c.on_cast_menu(
            move || weak.upgrade().is_some_and(|b| b.settings.borrow().casting),
            move || {
                if let Some(b) = weak2.upgrade() {
                    b.defer(move |b| b.cast_open_for(id));
                }
            },
        );
        let weak = self.me.clone();
        c.on_pip_label(move || weak.upgrade().and_then(|b| b.pip_menu_label(id)));
        let weak = self.me.clone();
        c.on_pip_menu(move |x, y, src| {
            if let Some(b) = weak.upgrade() {
                b.defer(move |b| b.pip_menu(id, x, y, src));
            }
        });
        let weak = self.me.clone();
        c.on_inspect(move |at| {
            if let Some(b) = weak.upgrade() {
                b.open_devtools(id, at);
            }
        });
        let weak = self.me.clone();
        c.on_devtools(move |open| {
            if let Some(b) = weak.upgrade() {
                b.devtools_changed(id, open);
            }
        });
        let weak = self.me.clone();
        c.on_fullscreen(move |on| {
            if let Some(b) = weak.upgrade() {
                b.page_fullscreen(id, on);
            }
        });
    }

    /// `hand_over`: the tab closed and its window `win` shows another tab next (0.15.0).
    fn destroy_view(&self, id: TabId, hand_over: Option<WindowId>) {
        self.js_dialog_tab_left(id, true);
        self.cast_tab_gone(id);
        self.http_auth_tab_gone(id);
        self.preview_forget(id);
        // The last private tab: its PDFs go with it (0.11.3). (The model may have dropped the
        // tab already; the views know which are private.)
        let private_views =
            |b: &Self| b.views.borrow().iter().filter(|(t, v)| **t != id && v.view.is_private()).count();
        if self.views.borrow().get(&id).is_some_and(|v| v.view.is_private()) && private_views(self) == 0 {
            self.clear_private_pdfs();
            self.cert_private_closed();
        }
        self.ext_detach_tab(id);
        self.userscripts_detach_tab(id);
        self.agent_tab_gone(id);
        self.macro_tab_gone(id);
        self.input_tab_gone(id);
        self.wasm_tab_gone(id);
        self.cdp_forget(id);
        self.warm.borrow_mut().forget(id);
        self.hints_attached.borrow_mut().remove(&id);
        self.pointer.hints.borrow_mut().forget(id);
        if self.status.tab.get() == Some(id) {
            self.hide_status();
        }
        self.release_pointer_of(id, lb_core::pointer_lock::Release::TabClosed);
        self.fullscreen_tab_gone(id);
        if let Some((v, _)) = self.adopted.borrow_mut().remove(&id) {
            v.close();
        }
        let view = self.views.borrow_mut().remove(&id);
        self.net.forget_tab(id);
        if let Some(v) = view {
            if v.downloads.get() > 0 {
                info!(
                    "tab {id}: closed with {} running downloads, its view stays hidden until they end",
                    v.downloads.get()
                );
                v.view.set_visible(false);
                v.view.set_audio_muted(true);
                v.view.navigate("about:blank");
                self.parked_views.borrow_mut().insert(id, (v.view, v.downloads));
                return;
            }
            match hand_over.filter(|w| self.may_keep_on_screen(*w, id, &v.view)) {
                Some(win) => self.keep_on_screen(win, id, v.view),
                None => v.view.close(),
            }
        }
    }

    /// May the closed tab `id`'s view stay on screen in `win` until the next tab has painted?
    /// Only the page on screen (not one painting beneath it) of a window that is not minimised.
    fn may_keep_on_screen(&self, win: WindowId, id: TabId, view: &View) -> bool {
        let shown = self.pending_reveal.borrow().shown_in(win);
        view.is_visible() && shown.is_none_or(|s| s == id) && self.frame(win).is_some_and(|f| !f.window.is_minimized())
    }

    /// 0.15.0: the closed tab's page stays on screen (silent, without its DevTools) until the
    /// next tab of its window is revealed, at most a moment longer than a switch waits.
    fn keep_on_screen(&self, win: WindowId, id: TabId, view: View) {
        view.set_audio_muted(true);
        if view.devtools_open() {
            view.close_devtools();
        }
        let earlier = self.pending_reveal.borrow_mut().keep(win, id);
        if let Some(e) = earlier.and_then(|e| self.kept_views.borrow_mut().remove(&e)) {
            e.close();
        }
        self.kept_views.borrow_mut().insert(id, view);
        let weak = self.me.clone();
        crate::ffi::cef::post_ui_delayed(REVEAL_TIMEOUT_MS + HIDE_OLD_VIEW_MS + 400, move || {
            if let Some(b) = weak.upgrade() {
                b.release_kept(id);
            }
        });
    }

    /// The kept view of closed tab `id` goes (once).
    fn release_kept(&self, id: TabId) {
        let released = self.pending_reveal.borrow_mut().release(id);
        let view = self.kept_views.borrow_mut().remove(&id);
        if let Some(v) = view {
            if !released {
                crate::log::warning!("tab {id}: a kept view was not tracked");
            }
            v.close();
        }
    }

    /// The view on screen for tab `id`: its own, or the kept view of a closed tab.
    fn screen_view(&self, id: TabId) -> Option<View> {
        self.tab_view(id).or_else(|| self.kept_views.try_borrow().ok()?.get(&id).cloned())
    }

    /// Is tab `id` (live, or closed and kept) in window `win`?
    fn on_screen_in(&self, id: TabId, win: WindowId) -> bool {
        self.window_of(id) == Some(win) || self.pending_reveal.borrow().kept_in(id) == Some(win)
    }

    fn popup_background(&self) -> u32 {
        if self.frame_dark() {
            POPUP_BACKGROUND_DARK
        } else {
            POPUP_BACKGROUND_LIGHT
        }
    }

    /// What a new view shows before its page has painted: the theme's page colour (0.32.0).
    fn tab_background(&self) -> u32 {
        theme_background(self.frame_dark())
    }

    /// Shows `to` on top, then hides `from` (and its DevTools).
    fn swap_views(&self, win: WindowId, from: Option<TabId>, to: TabId) {
        if let Some(t) = self.tab_view(to) {
            let _s = crate::perf::Span::new("set_visible_to");
            t.set_visible(!self.frame(win).is_some_and(|f| f.window.is_minimized()));
        }
        self.warm.borrow_mut().forget(to);
        if let Some(v) = self.views.borrow().get(&to) {
            v.frame_ready.set(v.loaded_once.get());
        }
        if crate::perf::on() {
            self.perf_swapped(to);
        }
        let Some(from) = from.filter(|f| *f != to) else { return };
        // The old page is hidden a moment later (0.7.3): the engine presents the new view's
        // first frame after it is shown (on a GPU that can be a frame late), and until then
        // what shows through it must be the old page beneath, not the window's background.
        let weak = self.me.clone();
        crate::ffi::cef::post_ui_delayed(HIDE_OLD_VIEW_MS, move || {
            let Some(b) = weak.upgrade() else { return };
            // A closed tab's kept page (0.15.0): it goes now.
            if b.kept_views.borrow().contains_key(&from) {
                b.release_kept(from);
                return;
            }
            // Switched back to it in the meantime: it stays.
            let active_again = b
                .window_of(from)
                .is_some_and(|w| b.ws.borrow().model(w).and_then(|m| m.active().map(|t| t.id)) == Some(from));
            // 0.25.0: kept warm (just left, or under the pointer): it stays shown beneath.
            if active_again || b.warm.borrow().contains(from) {
                return;
            }
            if let Some(f) = b.tab_view(from) {
                f.set_visible(false);
                // Its DevTools waits, hidden, until the tab is shown again.
                if f.devtools_open() {
                    f.set_devtools_visible(false);
                }
            }
        });
    }

    // ------------------------------------------------------------ 0.25.0 trace

    /// `apply` is done: its timings go to the tab changes it started.
    fn perf_applied(&self, t_apply: i64, t_tabs: i64, t_nav: i64) {
        let end = crate::ffi::qpc();
        let done: Vec<TabId> = {
            let mut recs = self.perf_recs.borrow_mut();
            for r in recs.values_mut().filter(|r| !r.applied) {
                r.applied = true;
                r.apply_ms = crate::perf::ms_between(t_apply, end);
                r.send_tabs_ms = crate::perf::ms_between(t_tabs, t_nav);
                r.send_nav_ms = crate::perf::ms_between(t_nav, end);
            }
            recs.iter().filter(|(_, r)| r.done()).map(|(t, _)| *t).collect()
        };
        for t in done {
            self.perf_emit(t);
        }
    }

    /// The signal that ends `id`'s wait came (the reveal follows after the settle frame).
    fn perf_wait_end_kind(&self, id: TabId, kind: &'static str) {
        if let Some(r) = self.perf_recs.borrow_mut().get_mut(&id).filter(|r| r.wait_end == "none") {
            r.wait_end = kind;
        }
    }

    /// `id`'s wait is over (`kind`: why, if no signal said so before).
    fn perf_wait_end(&self, id: TabId, kind: Option<&'static str>) {
        if !crate::perf::on() {
            return;
        }
        if let Some(r) = self.perf_recs.borrow_mut().get_mut(&id) {
            if let Some(k) = kind.filter(|_| r.wait_end == "none") {
                r.wait_end = k;
            }
            if let Some(w) = r.wait_qpc {
                r.wait_ms = crate::perf::ms_since(w);
            }
        }
    }

    fn perf_swapped(&self, to: TabId) {
        let done = {
            let mut recs = self.perf_recs.borrow_mut();
            let Some(r) = recs.get_mut(&to) else { return };
            r.swap_qpc = Some(crate::ffi::qpc());
            r.done()
        };
        if done {
            self.perf_emit(to);
        }
    }

    fn perf_emit(&self, id: TabId) {
        if let Some(r) = self.perf_recs.borrow_mut().remove(&id) {
            crate::perf::line(&r.line());
        }
    }

    /// The tab a switch waited for has loaded (or waited long enough): swap the views now.
    fn reveal(&self, to: TabId) {
        let found = self.pending_reveal.borrow_mut().take(to);
        if found.is_some() {
            self.perf_wait_end(to, None);
        }
        self.reveal_found(to, found);
    }

    /// The timeout of a switch to `to` (0.15.0: a timer of an earlier wait does nothing).
    fn reveal_due(&self, to: TabId) {
        let found = self.pending_reveal.borrow_mut().take_if_due(to, now_ms());
        if found.is_some() {
            self.perf_wait_end(to, Some("timeout"));
        }
        self.reveal_found(to, found);
    }

    fn reveal_found(&self, to: TabId, found: Option<(WindowId, TabId)>) {
        let Some((win, from)) = found else { return };
        // Still the window's active tab (else a later switch has taken over).
        if self.ws.borrow().model(win).and_then(|m| m.active().map(|t| t.id)) == Some(to) {
            let from = Some(from).filter(|f| self.on_screen_in(*f, win));
            self.swap_views(win, from, to);
        } else if self.kept_views.borrow().contains_key(&from) {
            self.release_kept(from);
        }
    }

    /// A tab's view painted its first content, or finished a load: ready to be shown.
    fn first_load_done(&self, id: TabId) {
        let first = self.views.borrow().get(&id).is_some_and(|v| !v.loaded_once.replace(true));
        if first && self.pending_reveal.borrow().is_waiting(id) {
            // A frame for the compositor to present the page's first paint.
            let weak = self.me.clone();
            self.perf_wait_end_kind(id, "painted");
            crate::ffi::cef::post_ui_delayed(REVEAL_SETTLE_MS, move || {
                if let Some(b) = weak.upgrade() {
                    b.reveal(id);
                }
            });
        }
    }

    /// 0.25.0: tab `id`'s page drew two frames since it was shown again (`painted.js`).
    fn tab_shown_signal(&self, id: TabId) {
        if let Some(v) = self.views.borrow().get(&id) {
            v.frame_ready.set(v.loaded_once.get());
        }
        if self.pending_reveal.borrow().is_waiting(id) {
            self.perf_wait_end_kind(id, "shown");
            let weak = self.me.clone();
            crate::ffi::cef::post_ui_delayed(REVEAL_SETTLE_MS, move || {
                if let Some(b) = weak.upgrade() {
                    b.reveal(id);
                }
            });
        }
    }

    /// 0.15.2: tab `id`, painted before but out of sight, now renders beneath the page on screen:
    /// no `painted` or `ready` comes again, so two animation frames in the page (the first one
    /// after it was shown has been drawn) and the settle frame tell when it may come on top. A
    /// page that does not answer (hung, a dialog open) waits for the switch's timeout.
    fn reveal_after_frames(&self, id: TabId, view: &View) {
        let Some(since) = self.pending_reveal.borrow().waiting_since(id) else { return };
        let weak = self.me.clone();
        let frames = "new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))";
        view.eval_json(frames, move |_| {
            let Some(b) = weak.upgrade() else { return };
            // An answer for an earlier wait of this tab (one timed out) does nothing.
            if let Some(v) = b.views.borrow().get(&id) {
                v.frame_ready.set(v.loaded_once.get());
            }
            if b.pending_reveal.borrow().waiting_since(id) != Some(since) {
                return;
            }
            b.perf_wait_end_kind(id, "frames");
            crate::ffi::cef::post_ui_delayed(REVEAL_SETTLE_MS, move || {
                if let Some(b) = weak.upgrade() {
                    b.reveal(id);
                }
            });
        });
    }

    fn activate_view(&self, win: WindowId, from: Option<TabId>, to: TabId) {
        let t_act = crate::perf::now();
        if crate::perf::on() {
            let (kind, qpc_in) = match self.perf_input.take() {
                Some((k, q)) => (k, Some(q)),
                None => ("other", None),
            };
            // Changes never brought on top (a later switch took over) are written out unfinished.
            let stale: Vec<lb_core::perftrace::Rec> = {
                let mut recs = self.perf_recs.borrow_mut();
                let ids: Vec<TabId> = recs.iter().filter(|(_, r)| r.applied).map(|(t, _)| *t).collect();
                ids.iter().filter_map(|t| recs.remove(t)).collect()
            };
            for r in stale {
                crate::perf::line(&r.line());
            }
            self.perf_recs.borrow_mut().insert(to, lb_core::perftrace::Rec::new(kind, to, qpc_in));
        }
        // 0.36.0: the tab left keeps its back/forward list as it is now.
        if let Some(f) = from.filter(|f| *f != to) {
            self.history_tab_left(f);
        }
        // The tab left is still on screen: its hover-card picture now (0.15.0).
        if let Some(f) = from.filter(|f| *f != to) {
            {
                let _s = crate::perf::Span::new("preview_leaving");
                self.preview_leaving(f);
            }
        }
        {
            let _s = crate::perf::Span::new("close_ext_popup");
            self.close_ext_popup();
        }
        {
            let _s = crate::perf::Span::new("sessionlog_focus");
            self.sessionlog_focus();
        }
        {
            let _s = crate::perf::Span::new("auto_pip_switch");
            self.auto_pip_switch(from, to);
        }
        {
            let _s = crate::perf::Span::new("ext_tab_event");
            self.ext_tab_event("tabActivated", serde_json::json!({ "tabId": to, "windowId": win }));
        }
        {
            let _s = crate::perf::Span::new("pointer_tab_activated");
            self.pointer_tab_activated(to);
        }
        {
            let _s = crate::perf::Span::new("hide_status");
            self.hide_status();
        }
        if let Some(f) = from.filter(|f| *f != to) {
            {
                let _s = crate::perf::Span::new("js_dialog_tab_left");
                self.js_dialog_tab_left(f, false);
            }
            {
                let _s = crate::perf::Span::new("fullscreen_tab_gone");
                self.fullscreen_tab_gone(f);
            }
        }
        if self.address_focus.get().is_some_and(|held| held != to) {
            self.address_focus.set(None);
        }
        {
            let _s = crate::perf::Span::new("hide_popup");
            self.hide_popup();
        }
        if let Some(f) = from {
            {
                let _s = crate::perf::Span::new("stop_find");
                self.stop_find(f);
            }
        }
        // No gap between the two pages (0.7.0, R7): the new view gets its place while still
        // hidden, is shown on top of the old one, and only then is the old one hidden. (Before,
        // hiding first showed the frame's background for a moment, and the new view was sized
        // after it appeared.) A view that has not loaded once yet (a discarded tab coming back,
        // a new one) would show a blank frame first: the old page stays until it has.
        let t_layout = crate::perf::now();
        self.layout();
        let layout_ms = crate::perf::ms_since(t_layout);
        let old = from.filter(|f| *f != to && self.window_of(*f) == Some(win));
        let minimized = self.frame(win).is_some_and(|f| f.window.is_minimized());
        let ready = self.views.borrow().get(&to).is_some_and(|v| v.loaded_once.get());
        // 0.15.2: a painted tab out of sight (parked, hidden from the engine) has lost its frame
        // too: brought on top at once, its window showed black until the page rendered again
        // (seen between two new tab pages).
        // 0.25.0: also a tab shown again beneath (warm) that has not drawn yet.
        let out_of_sight =
            ready && self.views.borrow().get(&to).is_some_and(|v| !v.view.is_visible() || !v.frame_ready.get());
        // A reveal this window was still waiting for: the page on screen is its old one. After
        // a close (`from` none) it is the closed tab's kept page (0.15.0).
        let begin = self.pending_reveal.borrow_mut().begin(win, old, to);
        // The tab that earlier switch waited for paints beneath no longer.
        if let Some(v) = begin.abandoned.filter(|a| Some(*a) != begin.shown).and_then(|a| self.tab_view(a)) {
            v.set_visible(false);
        }
        let old = begin.shown.filter(|f| *f != to && self.on_screen_in(*f, win)).or(old);
        if crate::perf::on() {
            let path = if minimized {
                "minimized"
            } else if !ready {
                "not_loaded"
            } else if out_of_sight {
                "out_of_sight"
            } else {
                "ready"
            };
            if let Some(r) = self.perf_recs.borrow_mut().get_mut(&to) {
                r.path = path;
            }
        }
        match old.and_then(|f| self.screen_view(f).map(|v| (f, v))) {
            Some((f, above)) if (!ready || out_of_sight) && !minimized => {
                // 0.25.0: a tab that painted before waits at most 150 ms, a new one 500.
                let cap = lb_core::reveal::cap_for(ready);
                self.pending_reveal.borrow_mut().wait(win, f, to, now_ms(), cap);
                if let Some(r) = self.perf_recs.borrow_mut().get_mut(&to) {
                    r.wait_qpc = Some(crate::perf::now());
                }
                // 0.15.0: the new page renders beneath the old one (shown to the engine, so it
                // paints and is not throttled) and comes on top once it has painted.
                if let Some(t) = self.tab_view(to) {
                    if !t.is_visible() {
                        if let Some(v) = self.views.borrow().get(&to) {
                            v.frame_ready.set(false);
                        }
                    }
                    {
                        let _s = crate::perf::Span::new("t_show_beneath");
                        t.show_beneath(&above);
                    }
                    if out_of_sight {
                        {
                            let _s = crate::perf::Span::new("reveal_after_frames");
                            self.reveal_after_frames(to, &t);
                        }
                    }
                }
                let weak = self.me.clone();
                // (A little later than due: a timer never comes too early for its wait.)
                crate::ffi::cef::post_ui_delayed(cap + 10, move || {
                    if let Some(b) = weak.upgrade() {
                        b.reveal_due(to);
                    }
                });
            }
            _ => {
                let _s = crate::perf::Span::new("swap_views");
                self.swap_views(win, old, to)
            }
        }
        // Wake after showing: a frozen page resumes as a visible one.
        {
            let _s = crate::perf::Span::new("wake_tab");
            self.wake_tab(to);
        }
        // 0.25.0: the tab left stays warm a moment (back with a click or Ctrl+Tab).
        if let Some(f) = from.filter(|f| *f != to) {
            {
                let _s = crate::perf::Span::new("warm_tab");
                self.warm_tab(f, lb_core::warm::Slot::Next);
            }
        }
        self.preview_activated(to);
        // A page that does not respond says so when its tab comes to the front (0.11.0).
        self.defer(move |b| b.show_hang_prompt(to));
        // A sign-in the tab waits for shows again with it (0.15.0), after the focus settled.
        {
            let _s = crate::perf::Span::new("http_auth_reshow_soon");
            self.http_auth_reshow_soon();
        }
        let t_layout2 = crate::perf::now();
        self.layout();
        let layout_ms = layout_ms + crate::perf::ms_since(t_layout2);
        if self.cur_id() == Some(win) {
            {
                let _s = crate::perf::Span::new("focus_active");
                self.focus_active();
            }
        }
        {
            let _s = crate::perf::Span::new("update_title");
            self.update_title();
        }
        {
            let _s = crate::perf::Span::new("send_devtools_state");
            self.send_devtools_state(win);
        }
        if crate::perf::on() {
            if let Some(r) = self.perf_recs.borrow_mut().get_mut(&to) {
                r.act_ms = crate::perf::ms_since(t_act);
                r.layout_ms = layout_ms;
            }
        }
    }

    fn tab_view(&self, id: TabId) -> Option<View> {
        self.views.try_borrow().ok()?.get(&id).map(|v| v.view.clone())
    }

    /// The current window's active tab view.
    fn active_view(&self) -> Option<View> {
        let id = self.active_id()?;
        self.tab_view(id)
    }

    /// The active tab view of window `win`.
    fn active_view_of(&self, win: WindowId) -> Option<View> {
        let id = self.ws.try_borrow().ok()?.model(win)?.active_id()?;
        self.tab_view(id)
    }

    /// The current window's shell.
    fn shell(&self) -> Option<View> {
        self.cur()?.shell.try_borrow().ok()?.clone()
    }

    /// New tab pages put the caret in the address bar; other pages get focus.
    fn focus_active(&self) {
        let is_new_tab = self.active_tab().is_some_and(|t| Page::from_url(&t.url) == Some(Page::NewTab));
        if is_new_tab {
            self.focus_address_bar();
        } else if let Some(c) = self.active_view() {
            c.focus();
        }
    }

    fn focus_address_bar(&self) {
        if let Some(s) = self.shell() {
            s.focus();
            s.post_json(&Event::FocusAddressBar.to_json());
        }
    }

    /// Opens the find bar with keyboard focus in it: the shell view must
    /// get focus first, or typing still goes to the page.
    pub(super) fn show_find_bar(&self) {
        if let Some(s) = self.shell() {
            s.focus();
            s.post_json(&Event::ShowFind.to_json());
        }
    }

    // ------------------------------------------------------------ layout & state

    /// Lays out every frame: its shell on top and its active tab below (the whole client
    /// area in full screen).
    fn layout(&self) {
        for f in self.all_frames() {
            self.layout_frame(&f);
            // The DevTools strip and splitter are painted by the frame itself.
            f.window.invalidate();
        }
    }

    /// A frame's shell and content areas; in full screen there is no shell and the content
    /// is the whole client area.
    fn frame_areas(&self, f: &Frame) -> (Option<layout::Rect>, layout::Rect) {
        let (shell, content) = self.frame_areas_full(f);
        // 0.12.0: the agent panel takes the right side; the tab (and its DevTools) the rest.
        match self.panel_split_of(f, content) {
            Some(split) => (shell, split.page),
            None => (shell, content),
        }
    }

    /// [`Browser::frame_areas`] with the agent panel's part included in the content.
    fn frame_areas_full(&self, f: &Frame) -> (Option<layout::Rect>, layout::Rect) {
        let w = f.window;
        let (width, height) = w.client_size();
        if self.is_fullscreen_frame(f.id) {
            return (None, layout::Rect { x: 0, y: 0, width, height });
        }
        let bar = self.bar_shown(f.id);
        f.bar.set(bar);
        let (shell, content) = layout::split_for(width, height, w.scale(), bar, self.compact());
        (Some(shell), content)
    }

    fn layout_frame(&self, f: &Frame) {
        engine::with_batched_moves(|| self.layout_frame_now(f));
    }

    fn layout_frame_now(&self, f: &Frame) {
        let (shell, full) = self.frame_areas_full(f);
        let panel = self.panel_split_of(f, full);
        let content = panel.map_or(full, |p| p.page);
        if let (Some(shell), Some(s)) = (shell, f.shell.borrow().as_ref()) {
            s.set_bounds(shell.x, shell.y, shell.width, shell.height);
        }
        self.layout_panel(f, panel);
        let Some(c) = self.active_view_of(f.id) else { return };
        match self.devtools_split_of(f) {
            Some(split) => {
                let (p, d) = (split.page, split.devtools);
                c.set_bounds(p.x, p.y, p.width, p.height);
                c.set_devtools_bounds(d.x, d.y, d.width, d.height);
                c.set_devtools_visible(!f.window.is_minimized());
            }
            None => {
                c.set_bounds(content.x, content.y, content.width, content.height);
                // Page full screen: the page only.
                if c.devtools_open() {
                    c.set_devtools_visible(false);
                }
            }
        }
    }

    fn tab_changed(&self, id: TabId) {
        {
            let _s = crate::perf::LoadSpan::step(id, "session_save");
            self.schedule_session_save();
        }
        let Some(win) = self.window_of(id) else { return };
        self.send_tab_update(id);
        if self.ws.borrow().model(win).is_some_and(|m| m.active_id() == Some(id)) {
            {
                let _s = crate::perf::LoadSpan::step(id, "send_nav");
                self.send_nav_to(win);
            }
            let _s = crate::perf::LoadSpan::step(id, "update_title");
            self.update_title();
        }
    }

    /// Each frame's title is its active tab's.
    fn update_title(&self) {
        for f in self.all_frames() {
            let title =
                self.ws.borrow().model(f.id).and_then(|m| m.active().map(|t| t.title.clone())).unwrap_or_default();
            f.window.set_title(&if title.is_empty() { "Krunk".to_string() } else { format!("{title} – Krunk") });
        }
    }

    /// Sends an event to every frame's shell (settings, bookmarks bar, downloads …).
    fn post_shell(&self, e: &Event) {
        let json = e.to_json();
        if !self.spare_only.get() {
            for f in self.all_frames() {
                if let Some(s) = f.shell.borrow().as_ref() {
                    s.post_json(&json);
                }
            }
        }
        // The spare frame's shell keeps up, so that it is complete when a window takes it.
        self.post_spare(&json);
    }

    /// Sends an event to one frame's shell.
    fn post_shell_to(&self, win: WindowId, e: &Event) {
        if let Some(s) = self.frame(win).and_then(|f| f.shell.borrow().clone()) {
            s.post_json(&e.to_json());
        }
    }

    /// Every frame's tab strip.
    fn send_tabs(&self) {
        for f in self.all_frames() {
            self.send_tabs_to(f.id);
        }
    }

    /// One tab's entry in its window's strip (title, address, icon, loading, sound).
    fn send_tab_update(&self, id: TabId) {
        let _s = crate::perf::LoadSpan::step(id, "send_tab_update");
        let Some(win) = self.window_of(id) else { return };
        let info = self.ws.try_borrow().ok().and_then(|ws| ws.model(win).and_then(|m| m.info(id)));
        if let Some(mut tab) = info {
            if let Some(v) = self.views.try_borrow().ok().as_ref().and_then(|v| v.get(&id)) {
                tab.audible = v.audio.get();
                tab.muted = v.view.audio_muted();
            }
            tab.auth_pending = self.http_auth_pending(id);
            self.post_shell_to(win, &Event::TabUpdate { tab });
            self.refresh_tab_list(win);
        }
    }

    fn send_tabs_to(&self, win: WindowId) {
        let state = self.ws.try_borrow().ok().and_then(|ws| ws.model(win).map(|m| (m.infos(), m.active_id())));
        if let Some((mut tabs, active)) = state {
            // Sound and mute state live with the views, not the model.
            if let Ok(views) = self.views.try_borrow() {
                for t in tabs.iter_mut() {
                    if let Some(v) = views.get(&t.id) {
                        t.audible = v.audio.get();
                        t.muted = v.view.audio_muted();
                    }
                }
            }
            for t in tabs.iter_mut() {
                t.auth_pending = self.http_auth_pending(t.id);
            }
            self.post_shell_to(win, &Event::Tabs { tabs, active });
            self.refresh_tab_list(win);
        }
    }

    /// The installed copy keeps its app identity registered (0.11.0, the media overlay's name
    /// and icon) and its shortcuts on the same ID; a portable copy changes nothing.
    fn init_app_identity(&self) {
        if !crate::ffi::process::is_installed() {
            return;
        }
        let Ok(exe) = std::env::current_exe() else { return };
        self.spawn_job(
            "app-identity",
            move || (crate::ffi::appid::register_installed(&exe), crate::ffi::default_browser::register(&exe)),
            |_, (done, browser): (Vec<String>, Result<bool, String>)| {
                if !done.is_empty() {
                    info!("app identity: {} set on {}", crate::ffi::appid::APP_ID, done.join(", "));
                }
                match browser {
                    Ok(true) => info!("default browser: Krunk registered with Windows as a browser"),
                    Ok(false) => {}
                    Err(e) => warning!("default browser: registration failed: {e}"),
                }
            },
        );
    }

    /// Is `origin` muted ("Mute site": kind `sound` in the site permissions)?
    fn site_muted(&self, origin: &str) -> bool {
        self.store.try_borrow().ok().and_then(|s| s.permission(origin, "sound").ok().flatten()) == Some(false)
    }

    /// "Mute site" / "Unmute site": remembered for the site, applied to all its tabs now and
    /// to every later navigation to it.
    fn mute_site(&self, id: TabId, mute: bool) {
        let Some(origin) = self.tab(id).and_then(|t| urlclean::origin_of(&t.url)) else { return };
        let r = if mute {
            self.store.borrow().permission_set(&origin, "sound", false, now_ms())
        } else {
            self.store.borrow().permission_remove(&origin, "sound").map(|_| ())
        };
        if let Err(e) = r {
            warning!("mute site: {e}");
        }
        info!("site {origin}: {}", if mute { "muted" } else { "unmuted" });
        let ids: Vec<TabId> = self.views.borrow().keys().copied().collect();
        for tid in ids {
            if self.tab(tid).and_then(|t| urlclean::origin_of(&t.url)).as_deref() == Some(origin.as_str()) {
                if let Some(v) = self.tab_view(tid) {
                    v.set_audio_muted(mute);
                }
            }
        }
        for f in self.all_frames() {
            self.send_tabs_to(f.id);
        }
    }

    /// A tab navigated: a muted site stays muted, another site's tab is unmuted.
    fn apply_site_mute(&self, id: TabId, url: &str) {
        let Some(origin) = urlclean::origin_of(url) else { return };
        let muted = self.site_muted(&origin);
        if let Some(v) = self.tab_view(id) {
            if v.audio_muted() != muted {
                v.set_audio_muted(muted);
            }
        }
    }

    /// Right-click on the caption or the empty strip: Krunk's window menu at the cursor.
    fn show_caption_menu(&self, win: WindowId, sx: i32, sy: i32) {
        let Some(f) = self.frame(win) else { return };
        self.make_current(win);
        let scale = f.window.scale();
        let (ox, oy) = f.window.client_to_screen(0, 0);
        let rect = PopupRect {
            x: (f64::from(sx - ox) / scale).max(0.0),
            y: (f64::from(sy - oy) / scale).max(0.0),
            width: 250.0,
            height: 382.0,
        };
        let can_bookmark_all = self
            .ws
            .borrow()
            .model(win)
            .is_some_and(|m| m.tabs().iter().any(|t| !t.private && lb_core::bookmarks::bookmarkable(&t.url)));
        let content = PopupContent::CaptionMenu {
            maximized: f.window.is_maximized(),
            can_reopen: self.ws.borrow().closed_count() > 0,
            can_bookmark_all,
            can_reopen_window: self.closed_window_count() > 0,
        };
        self.show_popup(content, Some(rect));
    }

    fn nav_state(&self, win: WindowId) -> Option<NavState> {
        let ws = self.ws.try_borrow().ok()?;
        let m = ws.model(win)?;
        let tab = m.active()?;
        let views = self.views.try_borrow().ok()?;
        let view = views.get(&tab.id);
        // A page the engine refused for a certificate error shows an error page: no lock.
        let cert_error = self.tab_view(tab.id).is_some_and(|v| v.has_cert_error());
        let secure = tab.url.starts_with("https://") && !pages::is_pages_origin(&tab.url) && !cert_error;
        let bookmarked = self.store.try_borrow().ok().is_some_and(|s| s.is_bookmarked(&tab.url).unwrap_or(false));
        Some(NavState {
            tab_id: tab.id,
            url: pages::display_url(&tab.url),
            can_go_back: view.is_some_and(|v| v.can_go_back),
            can_go_forward: view.is_some_and(|v| v.can_go_forward),
            loading: tab.loading,
            secure,
            bookmarked,
            blocked: view.map(|v| v.net.blocked()).unwrap_or(0),
            site_allowed: view.is_some_and(|v| v.net.allowed()),
            zoom: {
                let z = view.map(|v| v.view.zoom()).unwrap_or(1.0);
                if let Some(f) = self.frame(win) {
                    f.last_zoom.set(z);
                }
                z
            },
            private: tab.private,
            login_form: view.is_some_and(|v| v.net.login_form.get()),
            login_offer: self.has_login_offer(&tab.url),
            bookmarks_bar: self.bar_shown(win),
            camera: view.is_some_and(|v| v.media_use.get().0),
            microphone: view.is_some_and(|v| v.media_use.get().1),
            videos: view.map(|v| v.net.videos.borrow().len() as u32).unwrap_or(0),
            pip: view.is_some_and(|v| v.net.videos.borrow().iter().any(|x| x.pip)),
        })
    }

    /// The zoom watcher's tick: pushes the toolbar state when the front window's active
    /// tab has a zoom the chip does not show yet.
    fn zoom_tick(&self) {
        let Some(win) = self.cur_id() else { return };
        let Some(f) = self.frame(win) else { return };
        if !f.window.is_foreground() {
            return;
        }
        let Some(c) = self.active_view_of(win) else { return };
        if (c.zoom() - f.last_zoom.get()).abs() > 1e-6 {
            self.send_nav_to(win);
        }
    }

    /// What the user typed (or pasted) into the address bar: an address or a search.
    pub(super) fn navigate_input(&self, input: &str) {
        self.address_suggest_close();
        self.mark_next_visit_typed();
        let template = self.settings.borrow().search_template().to_string();
        let url = urlclean::input_to_url(input, &template);
        self.https_first_note_typed(input, &url);
        self.navigate_active(&url);
    }

    /// Every frame's toolbar (address, buttons, shield) for its active tab.
    fn send_nav(&self) {
        // A permission prompt waiting for its tab to be active.
        self.show_next_permission_prompt();
        for f in self.all_frames() {
            self.send_nav_to(f.id);
        }
    }

    fn send_nav_to(&self, win: WindowId) {
        if let Some(state) = self.nav_state(win) {
            // "Only on the new-tab page": the bar comes or goes with the active tab.
            let relayout = self.frame(win).filter(|f| f.bar.get() != state.bookmarks_bar);
            let json = Event::Nav { state }.to_json();
            if let Some(s) = self.frame(win).and_then(|f| f.shell.borrow().clone()) {
                s.post_json(&json);
            }
            self.last_nav.borrow_mut().insert(win, json);
            if let Some(f) = relayout {
                self.layout_frame(&f);
            }
        }
        self.send_devtools_state(win);
    }

    /// The toolbars whose state changed (0.10.0): blocked-request counts arrive for every tab,
    /// background ones too, and refreshed every window's toolbar several times a second.
    fn send_nav_changed(&self) {
        self.show_next_permission_prompt();
        for f in self.all_frames() {
            let Some(state) = self.nav_state(f.id) else { continue };
            let json = Event::Nav { state }.to_json();
            if self.last_nav.borrow().get(&f.id) != Some(&json) {
                self.send_nav_to(f.id);
            }
        }
    }

    /// The toolbar of `tab`'s window, if `tab` is the tab it shows.
    fn send_nav_if_active(&self, tab: TabId) {
        let Some(win) = self.window_of(tab) else { return };
        if self.ws.borrow().model(win).is_some_and(|m| m.active_id() == Some(tab)) {
            self.send_nav_to(win);
        }
    }

    fn send_shell_config(&self) {
        if !self.settings.borrow().tab_hover_preview {
            self.preview_clear();
        }
        let e = {
            let s = self.settings.borrow();
            Event::ShellConfig {
                theme: s.theme,
                search_name: s.search_name(),
                tab_hover_preview: s.tab_hover_preview,
                appearance: Box::new(s.appearance.clone()),
                colors: lb_core::color::ThemeColors::for_shell(&s.appearance),
            }
        };
        self.post_shell(&e);
    }

    /// Window `win` moved: popups and hints close, its views learn their new place, and the
    /// session saves later.
    fn frame_moved(&self, win: WindowId) {
        let t = crate::perf::now();
        let _done = TraceMove(t, "frame_moved");
        self.hide_popup();
        self.hide_status();
        self.hide_hint();
        self.reapply_pointer();
        if let Some(s) = self.frame(win).and_then(|f| f.shell.borrow().clone()) {
            s.notify_moved();
        }
        if let Some(c) = self.active_view_of(win) {
            c.notify_moved();
        }
        self.schedule_session_save();
    }

    /// Saves the session shortly after the last change (titles and URLs
    /// change often while pages load).
    fn schedule_session_save(&self) {
        if let Some(w) = self.app() {
            w.set_timer(SESSION_TIMER, SESSION_DEBOUNCE_MS);
        }
    }

    /// Saves every window's tabs and place (session v2).
    fn save_session(&self) {
        if self.session_final.get() || self.vpn_holds_session() {
            return;
        }
        let frames = self.all_frames();
        let Ok(ws) = self.ws.try_borrow() else { return };
        if ws.is_empty() {
            return;
        }
        let session = ws.session(|win| match frames.iter().find(|f| f.id == win) {
            Some(f) => {
                let (r, maximized) = f.window.placement();
                lb_core::windows::Placement {
                    bounds: Some(Bounds { x: r.x, y: r.y, width: r.width, height: r.height }),
                    maximized,
                    dpi: Some(f.window.dpi()),
                }
            }
            None => lb_core::windows::Placement::default(),
        });
        drop(ws);
        // 0.36.0: with the tabs' back/forward lists and the closed tabs and windows, in one
        // transaction. While krunk://restore waits for the user, the crashed session stays.
        let json = if self.history_offer_pending() { None } else { serde_json::to_string(&session).ok() };
        self.history_save(json.as_deref());
    }

    /// Where window `win` is, for the session and the closed-window list.
    fn placement_of(&self, win: WindowId) -> lb_core::windows::Placement {
        match self.frame(win) {
            Some(f) => {
                let (r, maximized) = f.window.placement();
                lb_core::windows::Placement {
                    bounds: Some(Bounds { x: r.x, y: r.y, width: r.width, height: r.height }),
                    maximized,
                    dpi: Some(f.window.dpi()),
                }
            }
            None => lb_core::windows::Placement::default(),
        }
    }

    // ------------------------------------------------------------ tab operations

    /// Settings → New tabs: where a new tab of window `win` goes.
    fn new_tab_position(&self, win: WindowId) -> Position {
        match self.settings.borrow().new_tab_position {
            lb_core::settings::NewTabPosition::End => Position::End,
            lb_core::settings::NewTabPosition::AfterCurrent => self
                .ws
                .borrow()
                .model(win)
                .and_then(|m| m.active_id())
                .map(Position::AfterOpener)
                .unwrap_or(Position::End),
        }
    }

    fn new_tab(&self, url: Option<&str>, private: bool) {
        let Some(win) = self.cur_id() else { return };
        // Settings → New tabs: what a plain new tab opens, and where it goes.
        let target = match url {
            Some(u) => u.to_string(),
            None => self.settings.borrow().new_tab_target().unwrap_or_default(),
        };
        let position = self.new_tab_position(win);
        // 0.25.0: a plain new tab takes the pre-loaded new tab page when it matches.
        let spare = if url.is_none() { self.spare_tab_take(&target, private) } else { None };
        let opened = match spare {
            Some(sid) => self.ws.borrow_mut().open_as(win, sid, &target, private, position, true, now_ms()),
            None => self.ws.borrow_mut().open(win, &target, private, position, true, now_ms()),
        };
        let Some((id, effects)) = opened else {
            if let Some(sid) = spare {
                self.spare_tab_discard(sid);
            }
            return;
        };
        // A new-tab page: typing goes to the address bar at once, and the
        // page loading must not take the focus away.
        if url.is_none() {
            self.address_focus.set(Some(id));
        }
        self.apply(effects);
        if url.is_none() {
            self.hold_address_focus(id);
        }
    }

    /// Closes a tab (the close button, Ctrl+W, middle click). A window's last tab closes the
    /// window; the last window's ends Krunk.
    fn close_tab(&self, id: TabId) {
        let ops = self.ws.borrow_mut().close_tab(id, now_ms());
        self.apply(ops);
    }

    /// "Close other tabs" / "Close tabs to the right" of tab `id`, in one change of its window.
    fn close_many(&self, id: TabId, which: CloseMany) {
        let Some(win) = self.window_of(id) else { return };
        let ops = self.ws.borrow_mut().update(win, |m| ((), m.close_many(id, which, now_ms()))).map(|(_, o)| o);
        if let Some(ops) = ops {
            info!(
                "tab {id}: closing {which:?} ({} views)",
                ops.iter().filter(|o| matches!(o, Op::DestroyView { .. })).count()
            );
            self.apply(ops);
        }
    }

    /// A page in tab `opener` opened a window: it becomes a tab next to the
    /// opener, and the engine creates its browser for the returned view.
    fn open_new_window(&self, opener: TabId, nw: &NewWindow) -> Option<(View, windows::Win32::Foundation::HWND)> {
        // The new tab goes into the opener's window.
        let win = self.window_of(opener)?;
        let window = self.frame(win)?.window;
        let private = self.tab(opener).is_some_and(|t| t.private);
        if crate::perf::on() && nw.foreground {
            self.perf_input.set(Some(("link", crate::perf::now())));
        }
        let (id, effects) =
            self.ws.borrow_mut().open(win, &nw.url, private, Position::AfterOpener(opener), nw.foreground, now_ms())?;
        let (view, net) = self.new_tab_view(private);
        // The CreateView effect picks this view up and hooks it.
        self.adopted.borrow_mut().insert(id, (view.clone(), net));
        self.apply(effects);
        Some((view, window.hwnd()))
    }

    /// A link opened "in a new tab" (middle click, Ctrl+click) from tab `opener`.
    /// An email link in tab `tab`: opened where Settings says (the system's email app, or a
    /// webmail site in a new tab). At most one a second: a page can't open a stream of them.
    fn open_mailto(&self, tab: TabId, url: &str) {
        let now = now_ms();
        if now - self.last_mailto.replace(now) < 1000 {
            info!("tab {tab}: email link ignored (another one just now)");
            return;
        }
        let (handler, custom) = {
            let s = self.settings.borrow();
            (s.mail_handler, s.mail_custom_url.clone())
        };
        match lb_core::mailto::target(handler, &custom, url) {
            lb_core::mailto::MailTarget::System(m) => {
                info!("tab {tab}: email link to the system's email app");
                crate::ffi::dialogs::open_mailto(&m);
            }
            lb_core::mailto::MailTarget::Web(w) => {
                info!("tab {tab}: email link to {handler:?}");
                self.open_link_in_tab(tab, &w, true);
            }
        }
    }

    fn open_link_in_tab(&self, opener: TabId, url: &str, foreground: bool) {
        if lb_core::mailto::is_mailto(url) {
            return self.open_mailto(opener, url);
        }
        let ok = url.starts_with("https://") || url.starts_with("http://");
        if !ok || !self.ext_link_allowed(opener, url) {
            return;
        }
        let Some(win) = self.window_of(opener) else { return };
        let private = self.tab(opener).is_some_and(|t| t.private);
        let foreground = match self.settings.borrow().link_tabs {
            lb_core::settings::LinkTabs::Auto => foreground,
            lb_core::settings::LinkTabs::Switch => true,
            lb_core::settings::LinkTabs::Background => false,
        };
        let Some((_, effects)) =
            self.ws.borrow_mut().open(win, url, private, Position::AfterOpener(opener), foreground, now_ms())
        else {
            return;
        };
        self.apply(effects);
    }

    /// Opens `url` (any URL the host may load, e.g. a viewer's file:) in a new tab in front,
    /// next to tab `opener`.
    fn open_tab_after(&self, opener: TabId, url: &str) {
        if !self.ext_link_allowed(opener, url) {
            return;
        }
        let Some(win) = self.window_of(opener) else { return };
        let private = self.tab(opener).is_some_and(|t| t.private);
        let opened = self.ws.borrow_mut().open(win, url, private, Position::AfterOpener(opener), true, now_ms());
        if let Some((_, effects)) = opened {
            self.apply(effects);
        }
    }

    /// Opens an http(s) or built-in URL, in the active tab or a new one.
    fn open_url(&self, url: &str, new_tab: bool, private: bool) {
        // Bookmarks saved before the rename may name the old internal pages.
        let url = &lb_core::pages::migrate_legacy_url(url);
        let ok = url.starts_with("https://") || url.starts_with("http://") || Page::from_url(url).is_some();
        if !ok {
            return;
        }
        if new_tab {
            self.new_tab(Some(url), private);
        } else {
            self.navigate_active(url);
            self.focus_page_after_navigation();
        }
    }

    /// A bookmark, a history entry or a new-tab tile was opened: the page
    /// gets the focus, and the address bar stops editing and shows the new
    /// address (a new-tab page's address-bar hold ends).
    fn focus_page_after_navigation(&self) {
        let Some(id) = self.active_id() else { return };
        self.address_focus.set(None);
        if let Some(c) = self.active_view() {
            c.focus();
        }
        if let Some(s) = self.shell() {
            s.post_json(&Event::AddressNavigated.to_json());
            s.post_json(&Event::BlurAddressBar.to_json());
        }
        let _ = id;
    }

    fn navigate_active(&self, url: &str) {
        let Some(id) = self.active_id() else { return };
        self.navigate_tab(id, url);
    }

    /// Home (Alt+Home, the Home button of 0.16.0): the homepage, or the new tab page when none
    /// is set (`Settings::home_target`), in the active tab; `new_tab` (the button's
    /// middle-click or Ctrl+click): in a new tab in front. `from_button`: the shell had the
    /// focus, so it goes on to where it belongs: the page, with the address bar showing the
    /// new address (as after a bookmark opened from the bar), or the address bar when Home is
    /// the new tab page (as in any new tab).
    fn go_home(&self, new_tab: bool, from_button: bool) {
        let target = self.settings.borrow().home_target();
        if new_tab {
            self.new_tab(Some(&target), false);
        } else {
            self.navigate_active(&target);
        }
        if !from_button {
            return;
        }
        if Page::from_url(&target) == Some(Page::NewTab) {
            let active = self.active_id();
            if let Some(id) = active {
                self.hold_address_focus(id);
            }
        } else if !new_tab {
            self.focus_page_after_navigation();
        }
    }

    /// Built-in pages replace a new-tab page, otherwise open in a new tab. A page needed only
    /// once (downloads, history, settings …) that is already open is switched to instead, in
    /// whichever window it is.
    fn open_page(&self, page: Page) {
        self.open_page_at(page, None);
    }

    /// Opens a page at a section (`settings#privacy`); an open single-instance page is
    /// switched to and sent to that section (a same-document navigation).
    fn open_page_at(&self, page: Page, section: Option<&str>) {
        let url = page.url_with_section(section);
        if page.single_instance() {
            let found = self.ws.borrow().find_page(page);
            if let Some((win, tab)) = found {
                let ops = self
                    .ws
                    .borrow_mut()
                    .update(win, |m| ((), m.activate(tab, now_ms())))
                    .map(|(_, o)| o)
                    .unwrap_or_default();
                self.apply(ops);
                self.focus_window(win);
                if section.is_some() {
                    self.navigate_tab(tab, &url);
                }
                return;
            }
        }
        let on_new_tab = self.active_tab().is_some_and(|t| Page::from_url(&t.url) == Some(Page::NewTab));
        if on_new_tab {
            self.navigate_active(&url);
        } else {
            self.new_tab(Some(&url), false);
        }
    }

    // ------------------------------------------------------------ commands

    fn on_key(&self, key: KeyPress) -> bool {
        // Esc ends the pointer lock (the page does not get it), else page
        // full screen.
        if key.vk == keys::vk::ESCAPE && !key.ctrl && !key.alt && !key.shift {
            // An extension's popup closes first (0.7.0, R21; it takes no activation, so its
            // keys can arrive here).
            if self.ext_popup_open() {
                self.close_ext_popup_because("Esc");
                return true;
            }
            if self.pointer_locked() {
                self.release_pointer(lb_core::pointer_lock::Release::Escape);
                return true;
            }
            if !key.repeat && self.escape_page_fullscreen() {
                return true;
            }
        }
        // Alt+Space: the window's system menu (there is no title bar to
        // receive it natively).
        if key.alt && !key.ctrl && !key.shift && key.vk == 0x20 {
            if let Some(w) = self.window() {
                w.show_system_menu();
            }
            return true;
        }
        let Some(cmd) = keys::command_for(key.vk, key.ctrl, key.shift, key.alt) else { return false };
        // 0.12.0: without AI (or a running macro) these keys belong to the page.
        if (cmd == Command::ToggleAgent && !self.ai_enabled()) || (cmd == Command::StopMacros && !self.macro_running())
        {
            return false;
        }
        // Holding a key down repeats only commands where that makes sense.
        let repeatable = matches!(cmd, Command::ZoomIn | Command::ZoomOut | Command::NextTab | Command::PrevTab);
        if !key.repeat || repeatable {
            self.run_command(cmd);
        }
        true
    }

    fn run_command(&self, cmd: Command) {
        let now = now_ms();
        if crate::perf::on() {
            let kind = match cmd {
                Command::NextTab | Command::PrevTab | Command::SelectTab(_) | Command::LastTab => Some("switch"),
                Command::NewTab => Some("open"),
                Command::CloseTab => Some("close"),
                _ => None,
            };
            if let Some(k) = kind {
                self.perf_input.set(Some((k, crate::perf::now())));
            }
            let load = match cmd {
                Command::Back => Some("back"),
                Command::Forward => Some("forward"),
                Command::Reload | Command::HardReload => Some("reload"),
                _ => None,
            };
            if let (Some(k), Some(id)) = (load, self.active_id()) {
                crate::perf::load_input(id, k, crate::perf::now());
            }
        }
        match cmd {
            Command::ToggleAgent => self.toggle_agent(),
            Command::StopMacros => self.stop_macros("shortcut"),
            Command::NewTab => self.new_tab(None, false),
            Command::NewWindow => self.new_window(),
            Command::NewPrivateTab => self.new_tab(None, true),
            Command::NewPrivateWindow => self.new_private_window(),
            Command::CloseTab => {
                // Bind first: an `if let` scrutinee's `Ref` lives for the whole block.
                let active = self.active_id();
                if let Some(id) = active {
                    self.close_tab(id);
                }
            }
            Command::ReopenClosedTab => {
                let reopened = self.ws.borrow_mut().reopen_closed(now);
                if let Some((_, ops)) = reopened {
                    self.apply(ops);
                }
            }
            Command::NextTab | Command::PrevTab => {
                self.update_current(|m| m.cycle(cmd == Command::NextTab, now));
                self.warm_cycle_target(cmd == Command::NextTab);
            }
            Command::SelectTab(i) => self.update_current(|m| m.activate_index(usize::from(i), now)),
            Command::LastTab => self.update_current(|m| m.activate_last(now)),
            Command::FocusAddressBar => self.focus_address_bar(),
            Command::Reload | Command::HardReload => {
                if let Some(id) = self.active_id() {
                    self.free_stuck_connections(id);
                }
                self.active_load(|c| if cmd == Command::Reload { c.reload() } else { c.hard_reload() });
            }
            Command::Stop => self.stop_active(),
            Command::Back => self.active_load(|c| c.go_back()),
            Command::Forward => self.active_load(|c| c.go_forward()),
            Command::Home => self.go_home(false, false),
            Command::ZoomIn => self.zoom(ZoomAction::In),
            Command::ZoomOut => self.zoom(ZoomAction::Out),
            Command::ZoomReset => self.zoom(ZoomAction::Reset),
            Command::Print => self.active_do(|c| c.print()),
            Command::DevTools => self.toggle_devtools(),
            Command::Fullscreen => self.toggle_fullscreen(),
            Command::TaskManager => self.open_page(Page::Tasks),
            Command::PictureInPicture => self.pip_command(None),
            Command::Cast => self.cast_command(None),
            // The element under the mouse, or DevTools as such when the
            // mouse is not over the page.
            Command::InspectElement => {
                let target = self.active_id().zip(self.active_view());
                if let Some((tab, c)) = target {
                    let at = c.cursor_position();
                    info!("inspect element at {at:?}");
                    self.open_devtools(tab, at);
                }
            }
            Command::History => self.open_page(Page::History),
            Command::ViewSource => {
                if let Some(id) = self.active_id() {
                    self.view_source(id, None);
                }
            }
            Command::Bookmarks => self.open_page(Page::Bookmarks),
            Command::ToggleBookmarksBar => self.toggle_bookmarks_bar(),
            Command::Downloads => self.open_page(Page::Downloads),
            // Wired up in milestone 4 (bookmarks, find in page).
            Command::Bookmark => self.toggle_bookmark(),
            Command::Find => self.show_find_bar(),
            Command::FindNext => self.find_step(false),
            Command::FindPrev => self.find_step(true),
        }
    }

    /// Stop: the engine stops every load of the page (navigation, subresources, sockets
    /// waiting for an answer), and the tab stops showing the spinner at once, even when the
    /// engine had nothing left to stop and so sends no "load ended" (0.25.1: a tab stuck
    /// spinning could not be stopped).
    fn stop_active(&self) {
        let Some(id) = self.active_id() else { return };
        if let Some(view) = self.tab_view(id) {
            view.stop();
        }
        if let Some(v) = self.views.try_borrow_mut().ok().as_mut().and_then(|v| v.get_mut(&id)) {
            v.loading = false;
        }
        self.with_tab(id, |m, t| m.set_loading(t, false));
        self.tab_changed(id);
    }

    fn active_do(&self, f: impl FnOnce(&View)) {
        if let Some(c) = self.active_view() {
            f(&c);
        }
    }

    /// [`Self::active_do`] for a call that loads (back, forward, reload): the load trace notes it.
    fn active_load(&self, f: impl FnOnce(&View)) {
        if let (Some(id), Some(c)) = (self.active_id(), self.active_view()) {
            crate::perf::load_url(id);
            f(&c);
        }
    }

    fn zoom(&self, action: ZoomAction) {
        let default = self.settings.borrow().default_zoom;
        self.active_do(|c| {
            let z = match action {
                ZoomAction::In => layout::next_zoom(c.zoom(), true),
                ZoomAction::Out => layout::next_zoom(c.zoom(), false),
                ZoomAction::Reset => default,
            };
            c.set_zoom(z);
        });
        self.send_nav();
        // Keep the zoom value in an open menu up to date.
        let menu_open =
            self.popup.borrow().as_ref().is_some_and(|p| matches!(p.content, Some(PopupContent::Menu { .. })));
        if menu_open {
            self.show_popup(self.menu_content(), None);
        }
    }

    // ------------------------------------------------------------ messages

    /// A message from a shell (of window `win`) or the popup (`win` = its owner).
    fn on_ui_message(&self, channel: Channel, win: Option<WindowId>, source: &MessageSource, json: &str) {
        if let Some(win) = win {
            self.make_current(win);
        }
        let sender = match protocol::classify(channel, &source.url, source.main_frame) {
            Ok(Source::Privileged(s)) => s,
            _ => {
                warning!("rejected message on {channel:?} channel from an unexpected origin");
                return;
            }
        };
        match protocol::parse_request(sender, json) {
            Ok(env) => {
                *self.ext.request_origin.borrow_mut() = lb_core::ext::id_of_url(&source.url);
                *self.ext.request_url.borrow_mut() = Some(source.url.clone());
                self.dispatch(sender, None, env);
                *self.ext.request_origin.borrow_mut() = None;
                *self.ext.request_url.borrow_mut() = None;
            }
            Err(e) => warning!("rejected {sender:?} message: {e}"),
        }
    }

    fn on_tab_message(&self, id: TabId, source: &MessageSource, json: &str) {
        match protocol::classify(Channel::Tab, &source.url, source.main_frame) {
            Ok(Source::Privileged(sender)) => match protocol::parse_request(sender, json) {
                Ok(env) => {
                    *self.ext.request_origin.borrow_mut() = lb_core::ext::id_of_url(&source.url);
                    *self.ext.request_url.borrow_mut() = Some(source.url.clone());
                    self.dispatch(sender, Some(id), env);
                    *self.ext.request_origin.borrow_mut() = None;
                    *self.ext.request_url.borrow_mut() = None;
                }
                Err(e) => warning!("tab {id}: rejected {sender:?} message: {e}"),
            },
            Ok(Source::Web { origin }) => match protocol::parse_content(json) {
                Ok(msg @ ContentMessage::PageTokens { .. }) => self.page_tokens(id, &origin, msg),
                Ok(ContentMessage::LoginForm {}) => {
                    let net = self.views.borrow().get(&id).map(|v| v.net.clone());
                    if let Some(net) = net {
                        // Only for the page currently shown in the tab.
                        if urlclean::origin_of(&net.top_url()).as_deref() == Some(origin.as_str()) {
                            net.login_form.set(true);
                            self.send_nav_if_active(id);
                        }
                    }
                }
                Ok(ContentMessage::Submit { username, password }) => {
                    self.login_submitted(id, &origin, username, password)
                }
                Ok(ContentMessage::Identifier { username }) => self.login_identifier(id, &origin, username),
                Ok(ContentMessage::RequestFill {}) => self.request_fill(id, Some(&origin)),
                Ok(ContentMessage::NotificationPermission {}) => self.notification_permission_requested(id, &origin),
                Ok(ContentMessage::Media { videos }) => self.media_changed(id, &origin, videos),
                Ok(ContentMessage::PipBackToTab {}) => self.pip_back_to_tab(id),
                Ok(ContentMessage::Painted {}) => {
                    crate::perf::load_mark(id, crate::perf::Mark::Painted);
                    let _s = crate::perf::LoadSpan::handler(id, "painted");
                    self.first_load_done(id);
                }
                Ok(ContentMessage::Shown {}) => self.tab_shown_signal(id),
                // Only the store's own pages (and their tab's address decides what is installed).
                Ok(ContentMessage::ExtStoreClick {}) => {
                    if lb_core::ext::is_store_origin(&origin) {
                        self.ext_store_click(id);
                    }
                }
                Ok(ContentMessage::CardSubmit { number, exp_month, exp_year, name }) => {
                    self.card_submitted(id, &origin, &number, exp_month, exp_year, name)
                }
                Ok(ContentMessage::AddressSubmit { fields }) => self.address_submitted(id, &origin, fields),
                Ok(ContentMessage::FieldFocus {
                    field,
                    rect,
                    autocomplete,
                    passwords,
                    form_text,
                    password_rules,
                    min_length,
                    max_length,
                }) => {
                    let field = self.resolve_field_kind(field, &autocomplete, passwords, &form_text);
                    let attrs = lb_core::passgen::FieldAttrs { rules: password_rules, min_length, max_length };
                    self.field_focus(id, &source.frame_id, &origin, true, field, rect, &attrs)
                }
                Ok(ContentMessage::FieldBlur {}) => self.field_blur(id, &source.frame_id),
                Ok(ContentMessage::Activated {}) => self.bounce_page_activated(id, &origin),
                Ok(ContentMessage::Stored { what }) => self.bounce_page_stored(id, &origin, what),
                Err(_) => {}
            },
            // An http(s) iframe: only its login fields, for its own origin.
            Ok(Source::WebFrame { origin }) => match protocol::parse_content_frame(json) {
                Ok(ContentMessage::FieldFocus {
                    field,
                    rect,
                    autocomplete,
                    passwords,
                    form_text,
                    password_rules,
                    min_length,
                    max_length,
                }) => {
                    let field = self.resolve_field_kind(field, &autocomplete, passwords, &form_text);
                    let attrs = lb_core::passgen::FieldAttrs { rules: password_rules, min_length, max_length };
                    self.field_focus(id, &source.frame_id, &origin, false, field, rect, &attrs)
                }
                Ok(ContentMessage::FieldBlur {}) => self.field_blur(id, &source.frame_id),
                _ => {}
            },
            Err(_) => {}
        }
    }

    /// Sends a reply to whoever asked (a built-in page in tab `tab`).
    fn reply(&self, tab: Option<TabId>, event: Event) {
        if let Some(c) = tab.and_then(|t| self.tab_view(t)) {
            c.post_json(&event.to_json());
        }
    }

    /// Everything a shell shows, to the shell of window `win` that has loaded (and what all
    /// shells share, to all of them).
    fn shell_loaded(&self, win: WindowId) {
        self.send_shell_config();
        self.send_tabs_to(win);
        self.send_nav_to(win);
        self.send_shell_shared();
        self.send_window_state();
        self.pass_shell_hit_tests(win);
        self.send_agent_button_to(win);
        self.send_macro_running_to(win);
        self.send_vpn_to(win);
        self.send_cast_button_to(win);
    }

    /// What every shell shows alike, besides the config: the bookmarks bar, downloads,
    /// update and extension buttons.
    fn send_shell_shared(&self) {
        self.send_bookmarks_bar();
        self.post_shell(&Event::DownloadsChanged { active: self.downloads.borrow().active_count() });
        self.post_shell(&Event::UpdateAvailable { version: self.update_notice() });
        self.ext_send_actions();
    }

    /// The current window is new: a new-tab page activated before its shell finished loading
    /// could not focus the address bar yet.
    fn focus_new_window(&self) {
        let start_tab = self.active_tab().filter(|t| Page::from_url(&t.url) == Some(Page::NewTab)).map(|t| t.id);
        match start_tab {
            Some(id) => self.hold_address_focus(id),
            None => self.focus_active(),
        }
    }

    fn dispatch(&self, sender: Sender, tab: Option<TabId>, env: Envelope) {
        let now = now_ms();
        let Envelope { req_id, request } = env;
        let _stall =
            crate::perf::Stall::named("req", || lb_core::perftrace::variant_name(&format!("{request:?}")).to_string());
        if crate::perf::on() {
            let kind = match &request {
                Request::ActivateTab { .. } => Some("click"),
                Request::NewTab { .. } => Some("open"),
                Request::CloseTab { .. } => Some("close"),
                _ => None,
            };
            if let Some(k) = kind {
                self.perf_input.set(Some((k, crate::perf::now())));
            }
            // 0.26.0: a navigation of the active tab starts here (the load trace).
            let load = match &request {
                Request::Navigate { .. } if sender == Sender::Page(Page::NewTab) => Some("ntp"),
                Request::Navigate { .. } => Some("omnibox"),
                Request::AddressSuggestPick { .. } => Some("suggest"),
                Request::OpenUrl { new_tab: false, .. } => Some("open_url"),
                _ => None,
            };
            if let (Some(k), Some(id)) = (load, self.active_id()) {
                crate::perf::load_input(id, k, crate::perf::now());
            }
        }
        match request {
            Request::Ready => match sender {
                Sender::Ext => {}
                Sender::Agent => self.agent_panel_ready(),
                Sender::Runner => self.macro_runner_ready(),
                Sender::Shell => {
                    // The shell that just loaded is the current window's (its message made it so).
                    let Some(win) = self.cur_id() else { return };
                    self.shell_loaded(win);
                    self.focus_new_window();
                    self.schedule_spare();
                    self.spare_tab_schedule();
                }
                Sender::Popup => {
                    let slot = self.request_slot();
                    let popup = self.popup_slot(slot).borrow().as_ref().and_then(|p| p.view.clone());
                    if let Some(c) = popup {
                        self.send_theme_to(&c);
                    }
                    self.popup_ready(slot);
                }
                Sender::Page(_) => {
                    if let Some(c) = tab.and_then(|t| self.tab_view(t)) {
                        self.send_theme_to(&c);
                    }
                    // Krunk's own page has its theme: the tab switch may show it (R7).
                    if let Some(t) = tab {
                        crate::perf::load_mark(t, crate::perf::Mark::Painted);
                        self.first_load_done(t);
                    }
                }
            },
            Request::NewTab { url, private } => {
                let url = url.filter(|u| u.starts_with("https://") || u.starts_with("http://"));
                self.new_tab(url.as_deref(), private);
                if sender == Sender::Popup {
                    self.hide_popup();
                }
            }
            Request::CloseTab { id } => self.close_tab(id),
            Request::ActivateTab { id } => {
                // 0.15.0: a click on the active tab brings back its hidden sign-in dialog.
                if self.active_id() == Some(id) {
                    self.http_auth_reshow();
                }
                self.update_current(|m| m.activate(id, now))
            }
            Request::MoveTab { id, index } => {
                let Some(win) = self.cur_id() else { return };
                let ops = self.ws.borrow_mut().move_tab(id, win, index as usize, now);
                self.apply(ops);
            }
            Request::DuplicateTab { id } => {
                self.update_current(|m| m.duplicate(id, now).map(|(_, e)| e).unwrap_or_default())
            }
            Request::ReopenClosedTab => self.run_command(Command::ReopenClosedTab),
            Request::ReopenClosedWindow => {
                self.hide_popup();
                self.reopen_closed_window();
            }
            Request::RestoreSessionInfo => self.reply(tab, Event::ok(req_id, self.restore_session_info())),
            Request::RestoreSessionChoose { picks, fresh } => self.restore_session_choose(tab, picks, fresh),
            Request::Navigate { input } => {
                if sender == Sender::Page(Page::NewTab) {
                    // The new tab page's box may send words to another search engine.
                    let template = self.settings.borrow().ntp_search_template().to_string();
                    self.address_suggest_close();
                    let url = urlclean::input_to_url(&input, &template);
                    self.https_first_note_typed(&input, &url);
                    self.mark_next_visit_typed();
                    self.navigate_active(&url);
                } else {
                    self.navigate_input(&input);
                }
                if sender == Sender::Shell || sender == Sender::Page(Page::NewTab) {
                    self.focus_page_after_navigation();
                }
            }
            Request::ShowAddressMenu { x, y, selection, has_text, dirty } => {
                self.show_address_menu(x, y, selection, has_text, dirty)
            }
            Request::AddressMenuAction { action } => self.address_menu_action(action),
            Request::TabMute { id, muted } => {
                if let Some(v) = self.tab_view(id) {
                    v.set_audio_muted(muted);
                    info!("tab {id}: {}", if muted { "muted" } else { "unmuted" });
                }
                self.send_tab_update(id);
            }
            Request::BookmarkAllTabs => {
                self.hide_popup();
                self.bookmark_all_tabs();
            }
            Request::CaptionWindow { action } => {
                self.hide_popup();
                if let Some(w) = self.window() {
                    w.control(action);
                }
            }
            Request::PermissionExceptions => self.reply(tab, Event::ok(req_id, self.permission_exceptions())),
            r @ (Request::DnsStatus | Request::DnsTest { .. } | Request::DnsParse { .. }) => {
                self.dispatch_dns(tab, req_id, r)
            }
            Request::BounceStatus => self.reply(tab, Event::ok(req_id, self.bounce_status())),
            Request::EmbedAllowRemove { site, embed } => self.embed_allow_remove(tab, req_id, &site, &embed),
            Request::BounceCleanNow => self.clean_bounces(Some(Box::new(move |b, n| {
                b.reply(tab, Event::ok(req_id, serde_json::json!({ "cleaned": n })));
            }))),
            Request::PermissionSet { origin, kind, state } => match self.permission_set(&origin, kind, state) {
                Ok(()) => {
                    if sender == Sender::Popup && self.popup_kind() == Some(PopupKind::SiteInfo) {
                        self.show_popup(self.site_info_content(), None);
                    }
                    self.reply(tab, Event::ok(req_id, ()));
                }
                Err(e) => self.reply(tab, Event::err(req_id, e)),
            },
            Request::GetTasks => self.reply(tab, Event::ok(req_id, self.task_rows())),
            Request::KillTask { id } => self.kill_task(tab, req_id, id),
            request @ (Request::SessionList
            | Request::SessionDetail { .. }
            | Request::SessionDelete { .. }
            | Request::SessionClear
            | Request::SessionLogSet { .. }) => self.sessionlog_request(tab, req_id, request),
            Request::Back => self.run_command(Command::Back),
            Request::Forward => self.run_command(Command::Forward),
            Request::Reload => self.run_command(Command::Reload),
            Request::Stop => self.run_command(Command::Stop),
            Request::Home { new_tab } => self.go_home(new_tab, true),
            // The agent panel opens links of its answers: web addresses only.
            Request::OpenUrl { url, .. }
                if sender == Sender::Agent
                    && !url::Url::parse(&url).is_ok_and(|u| matches!(u.scheme(), "http" | "https")) => {}
            Request::OpenUrl { url, new_tab } => self.open_url(&url, new_tab, false),
            Request::OpenPage { page, section } => {
                if let Some(p) = Page::from_name(&page) {
                    self.open_page_at(p, section.as_deref());
                }
            }
            Request::Command { command } => self.run_command(command),
            Request::Zoom { action } => self.zoom(action),
            Request::Print => self.run_command(Command::Print),
            Request::DevTools => self.run_command(Command::DevTools),
            Request::DevToolsDock { dock } => self.set_devtools_dock(dock),
            Request::DevToolsClose => self.close_active_devtools(),
            Request::ShowPopup { popup, rect } => {
                let anchor = match popup {
                    PopupKind::Menu => "menu",
                    PopupKind::SiteInfo => "siteInfo",
                    PopupKind::Downloads => "downloads",
                    PopupKind::Pip => "pip",
                    PopupKind::TabList => "tabList",
                    PopupKind::Vpn => "vpn",
                    PopupKind::Cast => "cast",
                    _ => "shield",
                };
                if self.toggle_suppressed(anchor) {
                    // The click that closed it: stay closed.
                } else if popup.shell_may_open() && rect.is_valid() {
                    match popup {
                        PopupKind::Menu => self.show_popup(self.menu_content(), Some(rect)),
                        PopupKind::Downloads => self.show_popup(self.downloads_content(), Some(rect)),
                        PopupKind::Pip => self.pip_command(Some(rect)),
                        PopupKind::SiteInfo => self.show_site_info(rect),
                        PopupKind::TabList => self.show_tab_list(rect),
                        PopupKind::Vpn => self.show_vpn_popup(rect),
                        PopupKind::Cast => self.show_cast_popup(rect),
                        _ => {
                            self.shield_anchor.set(Some(rect));
                            self.show_shield();
                        }
                    }
                }
            }
            // The volume bar is placed and hidden by the host only.
            Request::HidePopup | Request::PopupResize { .. }
                if matches!(self.request_slot(), PopupSlot::Pip | PopupSlot::Preview) => {}
            Request::PipVolume { tab_id, volume, muted } => self.pip_set_volume(tab_id, volume, muted),
            Request::ExtInstallReply { request_id, accept } => self.ext_install_answer(request_id, accept),
            Request::HidePopup if self.request_slot() == PopupSlot::Menu => {
                // Esc or a click outside the item menu: back to the open folder dropdown.
                self.hide_menu_popup(true);
            }
            Request::HidePopup => self.hide_popup(),
            Request::PopupResize { height } => self.popup_resize(height),
            Request::PopupShown { seq, height } => self.popup_shown(self.request_slot(), seq, height, false),
            Request::ShowFolderItemMenu { id, x, y } => self.show_folder_item_menu(id, x, y),
            Request::MoveBookmarkInFolder { id, parent, index } => self.move_bookmark_in_folder(id, parent, index),
            Request::FolderItemDragOut { id } => {
                if self.folder_dropdown_has(id, true) {
                    self.start_bar_drag(id);
                }
            }
            Request::BookmarkActivePage { parent, index } => self.bookmark_active_page(parent, index),
            Request::AddBookmarkAt { url, parent, index } => self.add_bookmark_at(&url, parent, index),
            Request::TabDragOut { id, offset_x, offset_y, first_x } => {
                if let Some(win) = self.cur_id() {
                    self.start_tab_drag(win, id, offset_x, offset_y, first_x);
                }
            }
            Request::OpenBlockedPage {} => self.open_blocked_page(),
            Request::GetBlocked {} => self.get_blocked(tab, req_id),
            r @ (Request::GetFilterLists {}
            | Request::SetFilterList { .. }
            | Request::AddFilterList { .. }
            | Request::RemoveFilterList { .. }
            | Request::RestoreDefaultLists {}
            | Request::GetUserFilters {}
            | Request::SaveUserFilters { .. }) => self.dispatch_filter_lists(tab, req_id, r),
            Request::ShowBookmarkMenu { id, rect } => self.show_bookmark_menu(id, rect),
            Request::BookmarkMenuAction { id, action } => self.bookmark_menu_action(id, action),
            Request::SaveBookmark { id, parent, title, url } => self.save_bookmark(id, parent, &title, url.as_deref()),
            Request::MoveBookmark { id, parent, index } if sender == Sender::Shell => {
                self.move_bookmark_from_bar(id, parent, index)
            }
            Request::TabHover { id, rect } => self.tab_hover(id, rect),
            Request::TabWarm { id } => self.tab_warm_request(id),
            Request::ShowTabMenu { id, rect } => {
                let state = self.window_of(id).and_then(|w| {
                    let ws = self.ws.borrow();
                    let m = ws.model(w)?;
                    let t = m.get(id)?;
                    let can_unload = t.is_live() && m.active_id() != Some(id);
                    Some((
                        m.len() > 1,
                        !m.close_many_ids(id, CloseMany::Right).is_empty(),
                        t.pinned,
                        can_unload,
                        !m.duplicate_ids().is_empty(),
                    ))
                });
                if let (Some((can_move, can_close_right, pinned, can_unload, has_duplicates)), true) =
                    (state, rect.is_valid())
                {
                    let rect = layout::tab_menu_rect(rect.x, rect.y);
                    let origin = self.tab(id).and_then(|t| urlclean::origin_of(&t.url));
                    let muted_site = origin.as_deref().is_some_and(|o| self.site_muted(o));
                    self.show_popup(
                        PopupContent::TabMenu {
                            tab_id: id,
                            can_move,
                            can_close_right,
                            muted_site,
                            has_site: origin.is_some(),
                            pinned,
                            can_unload,
                            has_duplicates,
                        },
                        Some(rect),
                    );
                }
            }
            Request::ShowNavMenu { forward, rect } => self.show_nav_menu(forward, rect),
            Request::HistoryStepNewTab { forward } => self.history_step_new_tab(forward),
            Request::HttpAuthReply { tab_id, username, password, entry_id } => {
                self.http_auth_reply(tab_id, username, password, entry_id)
            }
            Request::HttpAuthCancel { tab_id } => self.http_auth_cancel(tab_id),
            Request::HttpAuthUnlock { tab_id } => self.http_auth_unlock(tab_id),
            Request::NavToEntry { tab_id, entry_id } => self.nav_to_entry(tab_id, entry_id),
            Request::NavToEntryNewTab { tab_id, entry_id } => self.nav_to_entry_new_tab(tab_id, entry_id),
            Request::TabMenuAction { id, action } => {
                self.hide_popup();
                match action {
                    TabAction::Reload => {
                        if let Some(v) = self.tab_view(id) {
                            v.reload();
                        }
                    }
                    TabAction::Duplicate => {
                        if let Some(win) = self.window_of(id) {
                            let ops = self
                                .ws
                                .borrow_mut()
                                .update(win, |m| ((), m.duplicate(id, now).map(|(_, e)| e).unwrap_or_default()))
                                .map(|(_, o)| o)
                                .unwrap_or_default();
                            self.apply(ops);
                        }
                    }
                    TabAction::MoveToNewWindow => self.move_tab_to_new_window(id),
                    TabAction::Close => self.close_tab(id),
                    TabAction::CloseOthers => self.close_many(id, CloseMany::Others),
                    TabAction::CloseRight => self.close_many(id, CloseMany::Right),
                    TabAction::MuteSite | TabAction::UnmuteSite => self.mute_site(id, action == TabAction::MuteSite),
                    TabAction::Pin | TabAction::Unpin => self.set_tab_pinned(id, action == TabAction::Pin),
                    TabAction::Unload => self.unload_tab(id),
                    TabAction::CloseDuplicates => self.close_duplicate_tabs(id),
                }
            }
            Request::HitMap { map } => {
                if let Some(win) = self.cur_id() {
                    self.set_hit_map(win, map);
                }
            }
            Request::ShellScale { dpr } => {
                if let Some(win) = self.cur_id() {
                    self.shell_scale_reported(win, dpr);
                }
            }
            Request::WindowControl { action } => {
                if let Some(w) = self.window() {
                    w.control(action);
                }
            }
            Request::Quit => self.begin_exit(),
            r @ (Request::GetSettings
            | Request::SaveSettings { .. }
            | Request::ResetSettings
            | Request::PickDownloadFolder
            | Request::DefaultBrowserStatus
            | Request::MakeDefaultBrowser
            | Request::Restart
            | Request::GetAbout
            | Request::GetGpuInfo
            | Request::OpenGpuInternals
            | Request::RepairEngine
            | Request::ImportDetect
            | Request::ImportRun { .. }
            | Request::ImportCsv) => self.dispatch_settings(tab, req_id, r),
            r @ (Request::AccountState { .. }
            | Request::AccountSignIn
            | Request::AccountCancel
            | Request::AccountSignOut
            | Request::AccountManage
            | Request::AccountAddDevice
            | Request::AccountReopen) => self.dispatch_account(tab, r),
            r @ (Request::SyncState
            | Request::SyncOpen
            | Request::SyncTurnOn { .. }
            | Request::SyncSetupConfirm { .. }
            | Request::SyncSetupCopy
            | Request::SyncSetupSave
            | Request::SyncRestore { .. }
            | Request::SyncSetupVault { .. }
            | Request::SyncRestoreConfirm
            | Request::SyncConfirmRotation
            | Request::SyncFinishSecuring { .. }
            | Request::SyncJoin { .. }
            | Request::SyncJoinCode { .. }
            | Request::SyncCancel
            | Request::SyncApprove { .. }
            | Request::SyncApproveCancel
            | Request::SyncRemoveDevice { .. }
            | Request::SyncTurnOff { .. }
            | Request::SyncNow
            | Request::SyncCopyLog
            | Request::SyncSetCollection { .. }
            | Request::SyncRenameDevice { .. }) => self.dispatch_sync(tab, r, req_id),
            Request::GetUpdateStatus => self.reply(tab, Event::ok(req_id, self.update_status())),
            Request::CheckForUpdates => self.check_for_updates(Some((tab, req_id))),
            Request::UpdateReply { choice } => self.update_reply(choice),
            // Prompts and the remaining features arrive in later milestones;
            // the popup still treats a reply as "dismissed" by hiding.
            Request::SavePasswordReply { tab_id, origin, accept, never, username } => {
                self.save_password_reply(tab_id, &origin, accept, never, username)
            }
            Request::FillReply { tab_id, origin, entry_id } => self.fill_reply(tab_id, &origin, entry_id),
            Request::SuggestPick { tab_id, frame_id, entry_id } => self.suggest_pick(tab_id, &frame_id, &entry_id),
            Request::PipPick { tab_id, index } => self.pip_pick(tab_id, index),
            Request::Ext { ext, op, data } => self.ext_page_request(tab, req_id, &ext, &op, data),
            Request::ExtAction { id, rect } => self.ext_action_clicked(&id, rect),
            Request::ShowExtMenu { id, rect } => self.show_ext_menu(&id, rect),
            // 0.31.0: the toolbar's context menus and overflow menu (toolbar.rs).
            Request::ShowToolbarMenu { button, rect } => self.show_toolbar_menu(button, rect),
            Request::ToolbarMenuAction { button, action } => self.toolbar_menu_action(button, action),
            Request::ShowToolbarOverflow { rect, overflowed } => self.show_toolbar_overflow(rect, overflowed),
            Request::OverflowAction { item } => self.overflow_action(&item),
            Request::ToolbarPin { item, pinned } => self.toolbar_pin(&item, pinned),
            Request::ExtMenuAction { id, action } => self.ext_menu_action(&id, action),
            Request::ExtList => self.reply(tab, Event::ok(req_id, self.ext_list_json())),
            Request::ExtInstallFile => self.ext_install_file(tab, req_id),
            Request::ExtInstallFolder => self.ext_install_folder(tab, req_id),
            Request::ExtInstallUrl { url } => self.ext_install_url(tab, req_id, &url),
            Request::ExtSet { id, enabled, private, pinned } => {
                // 0.31.0: "Show in toolbar" (a setting, not part of the extension's state).
                if let Some(p) = pinned {
                    if self.ext.exts.borrow().iter().any(|e| e.installed.id == id) {
                        self.set_ext_pinned(&id, p);
                    }
                }
                self.ext_set(&id, enabled, private);
                self.reply(tab, Event::ok(req_id, self.ext_list_json()));
            }
            Request::ExtRemove { id } => {
                self.ext_remove(&id);
                self.reply(tab, Event::ok(req_id, self.ext_list_json()));
            }
            Request::ExtOpenOptions { id } => self.ext_open_options_request(&id),
            Request::SuggestUnlock { tab_id, frame_id } => self.suggest_unlock(tab_id, &frame_id),
            Request::SuggestGenerate { tab_id, frame_id } => self.suggest_generate(tab_id, &frame_id),
            Request::CardFillPick { tab_id, frame_id, card_id } => self.card_fill_pick(tab_id, &frame_id, &card_id),
            Request::SaveCardReply { tab_id, origin, accept } => self.save_card_reply(tab_id, &origin, accept),
            Request::AddressFillPick { tab_id, frame_id, address_id } => {
                self.address_fill_pick(tab_id, &frame_id, &address_id)
            }
            Request::SaveAddressReply { tab_id, origin, accept } => self.save_address_reply(tab_id, &origin, accept),
            Request::PasswordSavedUndo { entry_id } => self.password_saved_undo(&entry_id),
            Request::PasswordSavedEdit { entry_id } => {
                self.open_page_at(Page::Passwords, Some(&format!("entry={entry_id}")));
            }
            Request::RequestFill => {
                let active = self.active_id();
                if let Some(id) = active {
                    self.request_fill(id, None);
                }
            }
            r @ (Request::VaultStatus
            | Request::VaultSetup { .. }
            | Request::VaultUnlock { .. }
            | Request::VaultLock
            | Request::VaultList
            | Request::VaultReveal { .. }
            | Request::VaultCopy { .. }
            | Request::VaultSave { .. }
            | Request::VaultDelete { .. }
            | Request::VaultChangePassword { .. }
            | Request::VaultRecoveryCreate { .. }
            | Request::VaultRecoveryConfirm { .. }
            | Request::VaultRecoveryCancel
            | Request::VaultRecoveryCopy
            | Request::VaultRecoverySave
            | Request::VaultRecoveryRemove { .. }
            | Request::VaultRecoveryCheck { .. }
            | Request::VaultRecover { .. }
            | Request::GeneratePassword { .. }
            | Request::GetNeverSave
            | Request::NeverSaveRemove { .. }
            | Request::CardList
            | Request::CardSave { .. }
            | Request::CardDelete { .. }
            | Request::CardReveal { .. }
            | Request::CardCopy { .. }
            | Request::AddressList
            | Request::AddressGet { .. }
            | Request::AddressSave { .. }
            | Request::AddressDelete { .. }) => self.dispatch_vault(tab, req_id, r),
            Request::ShieldAllowSite { allow } => self.shield_allow_site(allow),
            r @ (Request::GetAllowlist
            | Request::AllowlistAdd { .. }
            | Request::AllowlistRemove { .. }
            | Request::UpdateFilterLists
            | Request::GetFilterStatus
            | Request::HttpsOnlyProceed { .. }) => self.dispatch_blocking(tab, req_id, r),
            r @ (Request::CertProceed { .. }
            | Request::CertBack {}
            | Request::CertExceptions
            | Request::CertExceptionRemove { .. }) => self.dispatch_certs(tab, req_id, r),
            r @ (Request::StorageList
            | Request::StorageUsage { .. }
            | Request::StorageCookies { .. }
            | Request::StorageDeleteCookie { .. }
            | Request::StorageDeleteSite { .. }
            | Request::StorageDeleteAllCookies
            | Request::StorageClearOrigin { .. }) => self.dispatch_storage(tab, req_id, r),
            Request::PermissionReply { prompt_id, allow, remember } => {
                self.permission_reply(prompt_id, allow, remember)
            }
            Request::AddressSuggest { text, rect, mode } => self.address_suggest(text, rect, mode),
            Request::AddressSuggestSelect { selected } => self.address_suggest_select(selected),
            Request::AddressSuggestPick { url, index } => self.address_suggest_pick(&url, index),
            Request::AddressSuggestRemove { index } => self.address_suggest_remove(index),
            r @ (Request::SiteDataGet {}
            | Request::SitePermissionRemove { .. }
            | Request::SiteDataSet { .. }
            | Request::SiteDataRemove { .. }
            | Request::SiteDataClear { .. }
            | Request::SiteCookieSet { .. }
            | Request::SiteCookiesDelete { .. }) => self.dispatch_site_data(tab, req_id, r),
            Request::OpenSiteData => self.open_site_data(),
            r @ (Request::WasmInfo {} | Request::WasmCall { .. } | Request::WasmHook { .. }) => {
                self.dispatch_wasm(tab, req_id, r)
            }
            Request::OpenWasm => self.open_wasm(),
            Request::HangReply { tab_id, wait } => self.hang_reply(tab_id, wait),
            Request::JsDialogReply { dialog_id, accept, text, block } => {
                self.js_dialog_reply(dialog_id, accept, text, block)
            }
            Request::SourceGet {} => self.source_get(tab, req_id),
            // ---- 0.12.0 ----
            Request::ToggleAgent => self.toggle_agent(),
            Request::StopMacros => self.stop_macros("toolbar"),
            r @ (Request::AgentSend { .. }
            | Request::AgentStop
            | Request::AgentNew
            | Request::AgentScratchClear
            | Request::AgentPasswordShow { .. }
            | Request::AgentPasswordCopy { .. }
            | Request::AgentAnswer { .. }
            | Request::AgentConsent { .. }
            | Request::AgentContinue { .. }
            | Request::AgentSelectModel { .. }
            | Request::AgentModels
            | Request::AgentClose
            | Request::AgentOpenScript { .. }
            | Request::AgentToggleScript { .. }) => {
                if let Some(win) = self.agent_request_window() {
                    self.agent_request(win, req_id, r);
                }
            }
            r @ (Request::MacroCall { .. } | Request::MacroDone { .. }) => self.macro_runner_request(req_id, r),
            r @ (Request::AiProviderSave { .. }
            | Request::AiProviderRemove { .. }
            | Request::AiKeySet { .. }
            | Request::AiKeyRemove { .. }
            | Request::AiTest { .. }
            | Request::AiModels { .. }
            | Request::AiStatus) => self.ai_settings_request(tab, req_id, r),
            r @ (Request::VpnState
            | Request::VpnImport {}
            | Request::VpnRename { .. }
            | Request::VpnRemove { .. }
            | Request::VpnCredentials { .. }
            | Request::VpnConnect { .. }
            | Request::VpnDisconnect {}
            | Request::VpnScope { .. }) => self.dispatch_vpn(sender, tab, req_id, r),
            r @ (Request::CastStart { .. } | Request::CastStop { .. } | Request::CastMedia { .. }) => {
                self.dispatch_cast(req_id, r)
            }
            r @ (Request::ScriptsList
            | Request::ScriptGet { .. }
            | Request::ScriptSave { .. }
            | Request::ScriptToggle { .. }
            | Request::ScriptDelete { .. }
            | Request::ScriptExport { .. }
            | Request::ScriptRunNow { .. }
            | Request::ScriptCheck { .. }
            | Request::MacroSave { .. }
            | Request::MacroDelete { .. }
            | Request::MacroToggle { .. }
            | Request::MacroRun { .. }
            | Request::MacroStop
            | Request::HotkeyCheck { .. }
            | Request::HotkeyRecord { .. }) => self.scripts_request(tab, req_id, r),
            other => self.dispatch_library(sender, tab, req_id, other),
        }
    }

    /// Fallback for requests no milestone implements yet.
    fn not_available(&self, sender: Sender, tab: Option<TabId>, req_id: Option<u32>, request: &Request) {
        info!("{sender:?}: request not implemented yet: {}", request_name(request));
        self.reply(tab, Event::err(req_id, "Not available yet"));
    }

    // ------------------------------------------------------------ popup

    fn menu_content(&self) -> PopupContent {
        let zoom = self.active_view().map(|c| c.zoom()).unwrap_or(1.0);
        let has_video = self
            .active_id()
            .and_then(|id| {
                self.views.try_borrow().ok().map(|v| v.get(&id).is_some_and(|t| !t.net.videos.borrow().is_empty()))
            })
            .unwrap_or(false);
        PopupContent::Menu {
            zoom,
            can_reopen: self.ws.borrow().closed_count() > 0,
            can_reopen_window: self.closed_window_count() > 0,
            has_video,
            update: self.update_notice(),
            account: self.account_menu_label(),
            cast: self.settings.borrow().casting,
        }
    }

    /// Shows `content` in the popup. `rect` is in shell CSS pixels; `None`
    /// keeps the current position (content refresh).
    /// The kind of content the popup shows, if any.
    fn popup_kind(&self) -> Option<PopupKind> {
        self.popup.try_borrow().ok()?.as_ref().and_then(|p| p.content.as_ref().map(PopupContent::kind))
    }

    fn show_popup(&self, content: PopupContent, rect: Option<PopupRect>) {
        self.show_popup_in(PopupSlot::Main, content, rect);
    }

    pub(super) fn popup_slot(&self, slot: PopupSlot) -> &RefCell<Option<Popup>> {
        match slot {
            PopupSlot::Main => &self.popup,
            PopupSlot::Menu => &self.menu_popup,
            PopupSlot::Preview => &self.preview.popup,
            PopupSlot::Pip => &self.pip_popup,
        }
    }

    /// The slot a popup-view request refers to (set while its message is dispatched).
    pub(super) fn request_slot(&self) -> PopupSlot {
        self.request_from.get()
    }

    pub(super) fn show_popup_in(&self, slot: PopupSlot, content: PopupContent, rect: Option<PopupRect>) {
        let Some(main) = self.window() else { return };
        // Another popup of Krunk's replaces an extension's (0.7.0, R21).
        if rect.is_some() && !matches!(slot, PopupSlot::Pip | PopupSlot::Preview) {
            self.close_ext_popup_because("another popup opened");
            // A menu or a prompt: the hover card goes (0.15.0).
            self.hide_tab_preview();
        }
        // A popup window that is gone (destroyed with a window, 0.11.1) is made anew.
        let dead = self.popup_slot(slot).borrow().as_ref().is_some_and(|p| !p.window.exists());
        if dead {
            warning!("popup: its window was gone; making a new one");
            if let Some(p) = self.popup_slot(slot).borrow_mut().take() {
                if let Some(c) = p.view {
                    c.close();
                }
            }
        }
        if self.popup_slot(slot).borrow().is_none() && !self.create_popup(main, slot) {
            return;
        }
        let mut guard = self.popup_slot(slot).borrow_mut();
        let Some(popup) = guard.as_mut() else { return };
        let kind = content.kind();
        let replaced = popup.content.replace(content.clone());
        // An open HTTP sign-in dialog replaced by anything but its own unlock prompt goes out of
        // sight; its request waits for the tab (0.15.0; it was cancelled before).
        let auth_gone = match &replaced {
            Some(PopupContent::HttpAuth { tab_id, .. })
                if !matches!(
                    &content,
                    PopupContent::HttpAuth { .. } | PopupContent::Unlock { purpose: UnlockPurpose::HttpAuth, .. }
                ) =>
            {
                Some(*tab_id)
            }
            _ => None,
        };
        // A page's dialog replaced by anything else: the page gets the dismissal's answer.
        if let Some(PopupContent::JsDialog { dialog_id: gone, .. }) = &replaced {
            let same = matches!(&content, PopupContent::JsDialog { dialog_id, .. } if dialog_id == gone);
            if !same {
                let (weak, gone) = (self.me.clone(), *gone);
                crate::ffi::cef::post_ui(move || {
                    if let Some(b) = weak.upgrade() {
                        b.js_dialog_dismissed(gone);
                    }
                });
            }
        }
        // The cast picker replaced by anything but itself for the same tab: its engine session
        // closes (0.30.0).
        if let Some(PopupContent::Cast { view: gone }) = &replaced {
            let same = matches!(&content, PopupContent::Cast { view } if view.tab_id == gone.tab_id);
            if !same {
                let (weak, tab) = (self.me.clone(), gone.tab_id);
                crate::ffi::cef::post_ui(move || {
                    if let Some(b) = weak.upgrade() {
                        b.cast_picker_gone(tab);
                    }
                });
            }
        }
        if let Some(tab) = auth_gone {
            let weak = self.me.clone();
            crate::ffi::cef::post_ui(move || {
                if let Some(b) = weak.upgrade() {
                    b.http_auth_hidden(tab);
                }
            });
        }
        let mut seq = None;
        let mut room = None;
        if let Some(rect) = rect {
            // Shown for the current window: it belongs to that frame now.
            let owner = self.cur_id();
            if popup.owner != owner {
                popup.window.set_owner(main);
                popup.owner = owner;
            }
            let scale = main.scale();
            let dpi = lb_core::dpi::Scale::new(scale);
            let origin = main.client_to_screen(0, 0);
            // The monitor the anchor is on (a window can span two).
            let work = Window::work_area_at(origin.0 + dpi.px_floor(rect.x), origin.1 + dpi.px_floor(rect.y.max(0.0)));
            let work = layout::Rect { x: work.x, y: work.y, width: work.width, height: work.height };
            let r = layout::popup_screen_rect(rect, scale, origin, work);
            let target = ScreenRect { x: r.x, y: r.y, width: r.width, height: r.height };
            let placed = Placed { css: rect, anchor: kind.anchor(), scale, origin, work };
            popup.placed = Some(placed);
            room = Some(placed.room_css());
            let focus = kind.takes_focus();
            popup.window.set_activatable(focus);
            // The window shows the new content from its first frame (0.11.0): it opens (or
            // moves, when it is open already) once the popup has painted it. A folder dropdown
            // used to show the previously opened folder for a frame or two.
            let gate = slot != PopupSlot::Pip && popup_gate() != "off";
            if gate {
                let n = self.popup_seq.get() + 1;
                self.popup_seq.set(n);
                popup.pending = Some(PendingShow {
                    seq: n,
                    rect: target,
                    focus,
                    at: std::time::Instant::now(),
                    opening: !popup.window.is_visible(),
                });
                seq = Some(n);
                if popup.window.is_visible() {
                    // Shown already (a subfolder or Back in a dropdown): it takes the new place
                    // and size first, so the new content can measure its full height (0.11.1:
                    // going back to a longer list kept the shorter one's height).
                    popup.window.place_hidden(target);
                    if let Some(c) = &popup.view {
                        c.set_bounds(0, 0, r.width, r.height);
                    }
                } else {
                    if popup_gate() == "park" {
                        popup.window.show_at(
                            ScreenRect { x: -32000, y: -32000, width: target.width, height: target.height },
                            focus,
                        );
                    } else {
                        popup.window.place_hidden(target);
                    }
                    if let Some(c) = &popup.view {
                        c.set_bounds(0, 0, r.width, r.height);
                        c.set_visible(true);
                    }
                }
                let weak = self.me.clone();
                crate::ffi::cef::post_ui_delayed(POPUP_PAINT_WAIT_MS, move || {
                    if let Some(b) = weak.upgrade() {
                        b.popup_shown(slot, n, None, true);
                    }
                });
            } else {
                popup.window.show_at(target, focus);
            }
            // The page stays still under Krunk's menus (0.8.0).
            if let Some(i) = [PopupSlot::Main, PopupSlot::Menu].iter().position(|s| *s == slot) {
                let menu = matches!(
                    kind,
                    PopupKind::Menu
                        | PopupKind::NavMenu
                        | PopupKind::TabMenu
                        | PopupKind::ExtMenu
                        | PopupKind::BookmarkFolder
                        | PopupKind::BookmarkMenu
                        | PopupKind::CaptionMenu
                );
                crate::ffi::scroll_lock::set_menu(i, menu.then(|| popup.window.hwnd()));
            }
            if !gate {
                if let Some(c) = &popup.view {
                    c.set_bounds(0, 0, r.width, r.height);
                    c.set_visible(true);
                    if focus {
                        c.focus();
                    }
                }
            }
        }
        if popup.ready {
            if let Some(c) = &popup.view {
                if let Some(max) = room {
                    c.post_json(&Event::PopupRoom { max }.to_json());
                }
                c.post_json(&Event::Popup { content, seq }.to_json());
            }
        }
    }

    /// The popup painted the content numbered `seq` (or it did not answer in time,
    /// `late`): its window goes in place, `height_css` fitted when the content asks for it.
    pub(super) fn popup_shown(&self, slot: PopupSlot, seq: u64, height_css: Option<f64>, late: bool) {
        let Some(main) = self.window() else { return };
        let Ok(mut guard) = self.popup_slot(slot).try_borrow_mut() else { return };
        let Some(p) = guard.as_mut() else { return };
        let Some(pending) = p.pending.filter(|x| x.seq == seq) else { return };
        p.pending = None;
        if late {
            warning!("popup: shown without its paint answer ({} ms)", POPUP_PAINT_WAIT_MS);
        }
        if matches!(&p.content, Some(PopupContent::AddressSuggest { .. })) {
            let ms = pending.at.elapsed().as_millis();
            if pending.opening || ms > 50 {
                info!("address bar: suggestions on screen {ms} ms after the query (opening: {})", pending.opening);
            }
        }
        let mut r = pending.rect;
        if let Some(h) = height_css.filter(|h| h.is_finite()) {
            match p.placed {
                // At its anchor with the content's real height: under its control or at the
                // click when it fits there, moved (a context menu: turned upwards) when not,
                // and as high as the work area, scrolling, when it fits nowhere (0.15.4).
                Some(placed) => r = placed.rect_for(h),
                None => {
                    let work = Window::work_area_at(r.x, r.y);
                    let max = (work.y + work.height - r.y).max(40);
                    r.height = ((h.clamp(40.0, 4096.0) * main.scale()).round() as i32).min(max);
                }
            }
        }
        p.window.show_at(r, pending.focus);
        if let Some(c) = &p.view {
            c.set_bounds(0, 0, r.width, r.height);
            c.set_visible(true);
            if pending.focus {
                c.focus();
            }
        }
    }

    pub(super) fn create_popup(&self, owner: Window, slot: PopupSlot) -> bool {
        let events: Rc<dyn WindowEvents> = match slot {
            PopupSlot::Main => Rc::new(PopupEvents(self.me.clone())),
            PopupSlot::Menu => Rc::new(MenuPopupEvents(self.me.clone())),
            PopupSlot::Preview => Rc::new(tabpreview::PreviewEvents),
            PopupSlot::Pip => Rc::new(pip::PipBarEvents),
        };
        let window = match Window::create_popup(owner, events) {
            Ok(w) => w,
            Err(e) => {
                warning!("popup: {e}");
                return false;
            }
        };
        // The popup always uses the default profile, never a private one.
        let c = View::new(ViewOptions {
            role: Role::Popup,
            menu: Menu::None,
            private: false,
            scripts: Scripts::default(),
            background: self.popup_background(),
            policy: None,
        });
        c.on_before_browse(|nav| assets::allow_navigation(Channel::Popup, "", &nav.url, true, nav.redirected));
        let weak = self.me.clone();
        c.on_message(move |source, json| {
            if let Some(b) = weak.upgrade() {
                let owner = b.popup_slot(slot).try_borrow().ok().and_then(|p| p.as_ref().and_then(|p| p.owner));
                b.request_from.set(slot);
                b.on_ui_message(Channel::Popup, owner, source, json);
                b.request_from.set(PopupSlot::Main);
            }
        });
        let weak = self.me.clone();
        c.on_key(move |key| {
            weak.upgrade().is_some_and(|b| {
                let owner = b.popup_slot(slot).try_borrow().ok().and_then(|p| p.as_ref().and_then(|p| p.owner));
                if let Some(win) = owner {
                    b.make_current(win);
                }
                b.on_key(key)
            })
        });
        // A popup whose renderer ended loads again (as the shell does), so menus keep working.
        let weak = self.me.clone();
        c.on_crashed(move |reason| {
            warning!("popup: its renderer ended ({reason}); reloading it");
            let weak = weak.clone();
            crate::ffi::cef::post_ui(move || {
                let Some(b) = weak.upgrade() else { return };
                let view = b.popup_slot(slot).try_borrow_mut().ok().and_then(|mut guard| {
                    let p = guard.as_mut()?;
                    p.ready = false;
                    p.pending = None;
                    p.view.clone()
                });
                if let Some(c) = view {
                    c.navigate(POPUP_URL);
                }
            });
        });
        if let Err(e) = c.start(window.hwnd(), POPUP_URL) {
            warning!("popup: {e}");
            window.destroy();
            return false;
        }
        let (w, h) = window.client_size();
        c.set_bounds(0, 0, w, h);
        c.set_visible(window.is_visible());
        *self.popup_slot(slot).borrow_mut() = Some(Popup {
            window,
            view: Some(c),
            ready: false,
            content: None,
            owner: None,
            pending: None,
            placed: None,
        });
        true
    }

    fn popup_ready(&self, slot: PopupSlot) {
        let pending = {
            let mut guard = self.popup_slot(slot).borrow_mut();
            let Some(p) = guard.as_mut() else { return };
            p.ready = true;
            if p.open() {
                let room = p.placed.map(|x| x.room_css());
                p.content.clone().zip(p.view.clone()).map(|(content, c)| (content, c, p.pending.map(|x| x.seq), room))
            } else {
                None
            }
        };
        if let Some((content, c, seq, room)) = pending {
            let focus = content.kind().takes_focus();
            if let Some(max) = room {
                c.post_json(&Event::PopupRoom { max }.to_json());
            }
            c.post_json(&Event::Popup { content, seq }.to_json());
            if focus && seq.is_none() {
                c.focus();
            }
        }
    }

    /// The popup lost activation, or another view took the focus: the
    /// popup closes, and the toolbar click that may have caused this does
    /// not reopen it (`toggle`).
    fn hide_popup_by_focus_loss(&self) {
        // A middle-clicked bookmark's new background tab took activation (0.11.0): the
        // dropdown it came from stays open (it gets activation back).
        if now_ms() < self.popup_hold_until.get() {
            return;
        }
        let anchor = self
            .popup
            .try_borrow()
            .ok()
            .and_then(|p| p.as_ref().filter(|p| p.open()).and_then(|p| p.content.as_ref()?.toggle_anchor()));
        if let Some(a) = anchor {
            self.toggle.borrow_mut().closed_by_focus_loss(&a, now_ms() as u64);
        }
        self.hide_popup();
    }

    /// Is this request to open a toolbar popup the click that just closed
    /// it? Then the shell is told it stays closed.
    pub(super) fn toggle_suppressed(&self, anchor: &str) -> bool {
        let suppressed = self.toggle.borrow_mut().suppress(anchor, now_ms() as u64);
        if suppressed {
            self.post_shell(&Event::PopupClosed);
        }
        suppressed
    }

    /// Hides the menu popup (the item menu over a folder dropdown). With `reactivate`, the
    /// dropdown underneath gets the keyboard back; otherwise the caller closes it too.
    pub(super) fn hide_menu_popup(&self, reactivate: bool) {
        self.menu_from_folder.set(None);
        let hidden = {
            let Ok(mut guard) = self.menu_popup.try_borrow_mut() else { return };
            let Some(p) = guard.as_mut() else { return };
            let visible = p.open();
            if visible {
                self.menu_closing.set(true);
                p.window.hide();
                self.menu_closing.set(false);
                if let Some(c) = &p.view {
                    c.post_json(&Event::PopupClear.to_json());
                }
            }
            p.content = None;
            p.pending = None;
            visible
        };
        if hidden && reactivate {
            let main = self
                .popup
                .try_borrow()
                .ok()
                .and_then(|p| p.as_ref().filter(|p| p.window.is_visible()).map(|p| (p.window, p.view.clone())));
            if let Some((w, view)) = main {
                let r = w.rect();
                w.show_at(ScreenRect { x: r.x, y: r.y, width: r.width, height: r.height }, true);
                if let Some(c) = view {
                    c.focus();
                }
            }
        }
    }

    /// Hides the popup (and the menu over it). A hidden prompt counts as dismissed, never
    /// confirmed.
    fn hide_popup(&self) {
        self.hide_menu_popup(false);
        self.menu_from_folder.set(None);
        let (was_visible, content, owner) = {
            let Ok(mut guard) = self.popup.try_borrow_mut() else { return };
            let Some(p) = guard.as_mut() else { return };
            let visible = p.open();
            if visible {
                p.window.hide();
                if let Some(c) = &p.view {
                    c.post_json(&Event::PopupClear.to_json());
                }
            }
            p.pending = None;
            (visible, p.content.take(), p.owner)
        };
        if let Some(c) = &content {
            self.prompt_dismissed(c);
        }
        // A menu or prompt that had pushed a sign-in dialog aside is gone: it comes back (0.15.0;
        // only for the active tab, and only while Krunk has the foreground).
        if was_visible && !matches!(content, Some(PopupContent::HttpAuth { .. })) {
            self.defer(|b| b.http_auth_reshow());
        }
        if was_visible {
            match owner {
                Some(win) => self.post_shell_to(win, &Event::PopupClosed),
                None => self.post_shell(&Event::PopupClosed),
            }
        }
    }

    // ------------------------------------------------------------ internal origins

    /// Request handler for our internal origins: embedded UI files, and the
    /// cached favicons from the database.
    fn server(&self) -> impl Fn(&str) -> InternalResponse + 'static {
        let weak = self.me.clone();
        move |uri: &str| {
            // The new tab page's background image (copied into the profile when picked).
            if let Some(name) = lb_core::assets::ntp_image_request(uri) {
                let bytes = weak.upgrade().and_then(|b| {
                    let want = b.settings.try_borrow().ok()?.ntp.image.clone();
                    (!want.is_empty() && want == name).then(|| std::fs::read(b.dirs.root().join(&want)).ok())?
                });
                return match bytes {
                    Some(body) => InternalResponse {
                        status: 200,
                        reason: "OK",
                        headers: lb_core::assets::ntp_image_headers(&name).to_string(),
                        body: Cow::Owned(body),
                    },
                    None => InternalResponse::not_found(),
                };
            }
            if lb_core::ext::id_of_url(uri).is_some() {
                return weak.upgrade().and_then(|b| b.ext_response(uri)).unwrap_or_else(InternalResponse::not_found);
            }
            // 0.12.0: a step screenshot for the agent panel (in memory, per window's token).
            if let Some(path) = assets::agent_shot_request(uri) {
                return match weak.upgrade().and_then(|b| b.agent_shot(&path)) {
                    Some(jpeg) => InternalResponse {
                        status: 200,
                        reason: "OK",
                        headers: assets::agent_shot_headers().to_string(),
                        body: Cow::Owned(jpeg),
                    },
                    None => InternalResponse::not_found(),
                };
            }
            // A tab's favicon for the strip (the model keeps it as a data: URL).
            if let Some(id) = assets::tab_icon_request(uri) {
                let png = weak
                    .upgrade()
                    .and_then(|b| assets::png_of_data_url(b.ws.try_borrow().ok()?.tab(id)?.favicon.as_deref()?));
                return match png {
                    Some(png) => InternalResponse {
                        status: 200,
                        reason: "OK",
                        headers: assets::favicon_headers().to_string(),
                        body: Cow::Owned(png),
                    },
                    None => InternalResponse::not_found(),
                };
            }
            if let Some(host) = assets::favicon_request(uri) {
                let png = weak.upgrade().and_then(|b| b.store.try_borrow().ok()?.favicon(&host).ok()?);
                return match png {
                    Some(png) => InternalResponse {
                        status: 200,
                        reason: "OK",
                        headers: assets::favicon_headers().to_string(),
                        body: Cow::Owned(png),
                    },
                    None => InternalResponse::not_found(),
                };
            }
            match assets::resolve(uri) {
                Some(asset) => InternalResponse {
                    status: 200,
                    reason: "OK",
                    headers: assets::response_headers(&asset),
                    body: Cow::Borrowed(asset.bytes),
                },
                None => InternalResponse::not_found(),
            }
        }
    }

    // ------------------------------------------------------------ shutdown

    fn shutdown(&self) {
        if self.closing.replace(true) {
            return;
        }
        info!("shutting down");
        if let Some(w) = self.app() {
            w.kill_timer(SESSION_TIMER);
        }
        self.save_session();
        self.flush_titles_now();
        self.save_downloads();
        // 0.15.0: the session log's last events and its end.
        self.sessionlog_shutdown();
        self.shutdown_vault();
        self.relaunch_if_requested();
        let adopted: Vec<View> = self.adopted.borrow_mut().drain().map(|(_, (v, _))| v).collect();
        for v in adopted {
            v.close();
        }
        let views: Vec<TabView> = self.views.borrow_mut().drain().map(|(_, v)| v).collect();
        for v in views {
            v.view.close();
        }
        let parked: Vec<View> = self.parked_views.borrow_mut().drain().map(|(_, (v, _))| v).collect();
        for v in parked {
            v.close();
        }
        if let Some(p) = self.popup.borrow_mut().take() {
            if let Some(c) = p.view {
                c.close();
            }
            p.window.destroy();
        }
        for f in self.all_frames() {
            if let Some(s) = f.shell.borrow_mut().take() {
                s.close();
            }
        }
        // 0.17.0: extensions' own windows and offscreen documents (top-level windows of their
        // own: nothing else closes them).
        self.ext_shutdown();
        self.drop_spare();
        // 0.14.0: the VPN ends with Krunk (the engine keeps pointing at its closed proxy, so
        // nothing goes direct while the last requests end).
        self.vpn_shutdown();
        // The message loop ends when the engine has closed every browser.
        engine::quit_when_closed();
    }

    /// Ends the browser (exit, or the last window closed): every frame goes, and the last
    /// one's destruction shuts the browser down.
    fn destroy_frames(&self) {
        self.save_session();
        self.history_clean_exit();
        self.session_final.set(true);
        for f in self.all_frames() {
            f.window.destroy();
        }
    }
}

/// A closed tab's view and its running downloads (`Browser::parked_views`).
type ParkedView = (View, Rc<Cell<u32>>);

/// Window events of the popup window.
struct PopupEvents(Weak<Browser>);

impl WindowEvents for PopupEvents {
    fn activated(&self, active: bool) {
        if !active {
            if let Some(b) = self.0.upgrade() {
                b.hide_popup_by_focus_loss();
            }
        }
    }
    // Activation moving to the menu popup (an item menu over this dropdown) is not the user
    // leaving: the default no-op keeps the dropdown open.

    /// The popup window was destroyed anyway (0.11.1): its slot empties, so the next popup is
    /// made anew instead of being shown in a window that is gone.
    fn destroyed(&self) {
        if let Some(b) = self.0.upgrade() {
            b.defer(|b| b.popup_window_gone(PopupSlot::Main));
        }
    }
}

/// The menu popup: losing activation to the dropdown underneath just closes the menu;
/// losing it to anything else closes both, like a click outside.
struct MenuPopupEvents(Weak<Browser>);

impl WindowEvents for MenuPopupEvents {
    fn activated(&self, active: bool) {
        if active {
            return;
        }
        let Some(b) = self.0.upgrade() else { return };
        if b.menu_closing.get() {
            return;
        }
        b.hide_menu_popup(false);
        b.hide_popup_by_focus_loss();
    }

    fn activation_to_popup(&self) {
        if let Some(b) = self.0.upgrade() {
            if !b.menu_closing.get() {
                b.hide_menu_popup(false);
            }
        }
    }

    fn destroyed(&self) {
        if let Some(b) = self.0.upgrade() {
            b.defer(|b| b.popup_window_gone(PopupSlot::Menu));
        }
    }
}

/// Events of the hidden application window: timers, worker-thread wake-ups and
/// system broadcasts.
struct AppEvents(Weak<Browser>);

impl WindowEvents for AppEvents {
    fn launch(&self, addresses: &str) {
        let Some(b) = self.0.upgrade() else { return };
        // Checked again here: any program of the user's could send this message.
        let urls: Vec<String> =
            addresses.lines().filter_map(lb_core::default_browser::launch_url).take(MAX_LAUNCH_TABS).collect();
        info!("Krunk was started again with {} address(es); opening them", urls.len());
        if !urls.is_empty() {
            // Not inside the other process's SendMessage (it may arrive in a modal loop).
            b.defer(move |b| b.open_launch(&urls));
        }
    }

    fn system_theme_changed(&self) {
        if let Some(b) = self.0.upgrade() {
            b.apply_frame_theme();
        }
    }

    fn display_changed(&self) {
        if let Some(b) = self.0.upgrade() {
            b.check_frame_scales_soon();
        }
    }

    fn session_locked(&self) {
        if let Some(b) = self.0.upgrade() {
            b.lock_vault("Windows session locked");
            b.sessionlog_focus();
        }
    }

    fn suspending(&self) {
        if let Some(b) = self.0.upgrade() {
            b.lock_vault("system suspend");
        }
    }

    fn timer(&self, id: usize) {
        let Some(b) = self.0.upgrade() else { return };
        match id {
            SESSION_TIMER => {
                if let Some(w) = b.app() {
                    w.kill_timer(SESSION_TIMER);
                }
                b.save_session();
            }
            SHIELD_TIMER => b.shield_timer(),
            library::TITLE_TIMER => b.flush_titles(),
            POWER_TIMER => b.power_tick(),
            library::INTEREST_TIMER => b.interest_tick(),
            MEMREPORT_TIMER => b.mem_report_line("tick"),
            pointer::HINT_TIMER => b.hint_tick(),
            status::STATUS_TIMER => b.status_tick(),
            updater::APP_UPDATE_TIMER => b.update_timer(),
            updater::UPDATE_PROGRESS_TIMER => b.update_progress_timer(),
            VAULT_TIMER => b.vault_timer(),
            EXIT_TIMER => b.finish_exit(),
            CLIPBOARD_TIMER => b.clipboard_timer(),
            drag::DRAG_TIMER => b.drag_tick(),
            drag::BAR_DRAG_TIMER => b.bar_drag_timer(),
            spare::SPARE_TIMER => b.spare_timer(),
            tabpreview::PREVIEW_TIMER => b.preview_timer(),
            warm::WARM_TIMER => b.warm_tick(),
            spare_tab::SPARE_TAB_TIMER => b.spare_tab_timer(),
            segmented::PARTS_TIMER => b.parts_tick(),
            sessionlog::SAMPLE_TIMER => b.sessionlog_sample(),
            sessionlog::FLUSH_TIMER => b.sessionlog_flush(),
            ZOOM_TIMER => b.zoom_tick(),
            hang::HANG_TIMER => b.hang_tick(),
            bounce::BOUNCE_TIMER => b.bounce_tick(),
            pip::PIP_TIMER => b.pip_tick(),
            ext::EXT_POPUP_TIMER => b.ext_popup_tick(),
            UPDATE_TIMER => {
                if let Some(w) = b.app() {
                    w.set_timer(UPDATE_TIMER, blocking::UPDATE_CHECK_INTERVAL_MS);
                }
                b.scheduled_filter_check();
            }
            _ => {}
        }
    }

    fn app_message(&self, code: usize) {
        let Some(b) = self.0.upgrade() else { return };
        match code {
            APP_FILTERS_READY => b.filters_ready(),
            APP_DEFERRED => b.run_deferred(),
            APP_JOB => b.jobs_ready(),
            APP_SHIELD => b.shield_changed(),
            blocking::APP_CHALLENGE => b.cdp_challenges_changed(),
            blocking::APP_EMBED_ALLOW => b.embed_allows_pending(),
            flight::APP_VSYNC => b.flight_tick(),
            vpn::APP_VPN => b.vpn_status_ready(),
            _ => {}
        }
    }
}

/// Events of one browser window (frame).
struct FrameEvents {
    b: Weak<Browser>,
    win: WindowId,
}

impl WindowEvents for FrameEvents {
    fn devtools_chrome(&self) -> Option<crate::ffi::window::DevToolsChrome> {
        self.b.upgrade().and_then(|b| b.devtools_chrome(self.win))
    }

    fn background_dark(&self) -> bool {
        self.b.upgrade().is_some_and(|b| b.frame_dark())
    }

    fn strip_clicked(&self, button: lb_core::layout::StripButton) {
        if let Some(b) = self.b.upgrade() {
            b.strip_clicked(self.win, button);
        }
    }

    fn frame_hit(&self, x: i32, y: i32) -> lb_core::frame::Hit {
        self.b.upgrade().map(|b| b.frame_hit_at(self.win, x, y)).unwrap_or(lb_core::frame::Hit::Client)
    }

    fn caption_state(&self, hover: Option<lb_core::protocol::CaptionButton>, pressed: bool) {
        if let Some(b) = self.b.upgrade() {
            b.post_shell_to(self.win, &Event::CaptionState { hover, pressed });
        }
    }

    fn maximized_changed(&self, _maximized: bool) {
        if let Some(b) = self.b.upgrade() {
            b.send_window_state();
            b.schedule_session_save();
        }
    }

    fn activated(&self, active: bool) {
        let Some(b) = self.b.upgrade() else { return };
        if let Some(f) = b.frame(self.win) {
            f.active.set(active);
        }
        b.sessionlog_focus();
        // While a tab is dragged, Windows passes activation back and forth between the source
        // and the dragged window: keep that out of the tab strips (the drop settles it).
        if b.drag.get().is_some() {
            return;
        }
        if active {
            b.make_current(self.win);
            b.send_nav_to(self.win);
            b.http_auth_window_activated();
            // 0.32.0: back from minimized: its active tab wakes at once (not at the next tick).
            b.wake_shown();
        } else {
            // Alt+Tab or a click into another window ends the lock.
            b.release_pointer(lb_core::pointer_lock::Release::WindowDeactivated);
            b.hide_tab_preview();
        }
        b.send_window_state();
    }

    fn raw_mouse(&self, dx: i32, dy: i32) {
        if let Some(b) = self.b.upgrade() {
            b.raw_mouse(dx, dy);
        }
    }

    fn splitter_at(&self, x: i32, y: i32) -> Option<bool> {
        let b = self.b.upgrade()?;
        if b.panel_splitter_at(self.win, x, y) {
            return Some(true);
        }
        b.splitter_at(self.win, x, y)
    }

    fn splitter_drag(&self, x: i32, y: i32, done: bool) {
        if let Some(b) = self.b.upgrade() {
            b.any_splitter_drag(self.win, x, y, done);
        }
    }

    fn activation_to_popup(&self) {
        let Some(b) = self.b.upgrade() else { return };
        // The popup took activation without showing something to answer
        // (it is being created, or shows the pointer-lock hint): give the
        // window and the page back the focus.
        // While the popup is being shown (borrowed by show_popup, which
        // activates it on purpose) this is not a stray activation.
        let Ok(popup) = b.popup.try_borrow() else { return };
        let showing = popup.as_ref().is_some_and(|p| p.open());
        drop(popup);
        // An extension's popup keeps the activation it was given (0.17.0): its page may have
        // fields to type in (a wallet's password). It used to be taken back at once, so
        // every key went to the page underneath.
        let passive = !showing && !b.ext_popup_has_activation();
        if passive {
            let win = self.win;
            b.defer(move |b| {
                if let Some(f) = b.frame(win) {
                    f.window.bring_to_front();
                }
                if b.pointer_locked() {
                    if let Some(v) = b.active_view_of(win) {
                        v.focus();
                    }
                } else {
                    b.focus_active();
                }
            });
        }
    }

    fn caption_menu(&self, x: i32, y: i32) -> bool {
        let Some(b) = self.b.upgrade() else { return false };
        b.show_caption_menu(self.win, x, y);
        true
    }

    fn size_loop(&self, active: bool) {
        let Some(b) = self.b.upgrade() else { return };
        if active {
            b.hide_popup();
            b.hide_status();
            b.hide_hint();
        } else {
            b.schedule_session_save();
        }
    }

    fn resized(&self, _width: i32, _height: i32) {
        let Some(b) = self.b.upgrade() else { return };
        b.hide_popup();
        b.hide_status();
        b.hide_hint();
        if let Some(f) = b.frame(self.win) {
            // A new size can come with a new scale (0.15.4).
            if f.window.dpi() != f.dpi.get() {
                b.frame_dpi_changed(self.win);
            } else {
                b.layout_frame(&f);
            }
        }
        b.reapply_pointer();
        b.schedule_session_save();
    }

    fn display_changed(&self) {
        if let Some(b) = self.b.upgrade() {
            b.check_frame_scales_soon();
        }
    }

    fn dpi_changed(&self) {
        // Unless the resize that came with the message has done it already.
        if let Some(b) = self.b.upgrade() {
            b.check_frame_scales();
        }
    }

    fn minimized(&self, minimized: bool) {
        let Some(b) = self.b.upgrade() else { return };
        b.hide_status();
        b.sessionlog_focus();
        if minimized {
            b.release_pointer(lb_core::pointer_lock::Release::WindowDeactivated);
        }
        b.hide_popup();
        // Hidden views use less CPU and memory.
        if let Some(c) = b.active_view_of(self.win) {
            c.set_visible(!minimized);
            if c.devtools_open() {
                c.set_devtools_visible(!minimized);
            }
        }
        if let Some(s) = b.frame(self.win).and_then(|f| f.shell.borrow().clone()) {
            s.set_visible(!minimized);
        }
    }

    fn moved(&self) {
        let Some(b) = self.b.upgrade() else { return };
        // A window following a tab drag moves on every mouse move: the drop does this once.
        if b.drag.get().is_some_and(|d| d.dragged() == self.win) {
            return;
        }
        b.frame_moved(self.win);
    }

    fn follow_mouse(&self, released: bool) {
        if let Some(b) = self.b.upgrade() {
            b.drag_mouse(released);
        }
    }

    fn got_focus(&self) {
        // Keyboard shortcuts arrive through the views, so the frame must never keep the focus
        // itself. CEF moves the focus later, though, and focusing a view also activates its
        // window: a request for a window that has lost activation meanwhile would take it back
        // (two windows then took turns, endlessly). So: next turn, and only if this window is
        // still the active one; not during a tab drag (the drop focuses the right window).
        let Some(b) = self.b.upgrade() else { return };
        if b.drag.get().is_some() {
            return;
        }
        let win = self.win;
        b.defer(move |b| {
            if b.frame(win).is_some_and(|f| f.window.is_foreground()) {
                b.make_current(win);
                b.focus_active();
            }
        });
    }

    fn close_requested(&self) -> bool {
        let Some(b) = self.b.upgrade() else { return true };
        info!("window {}: close requested ({} open)", self.win, b.frames.borrow().len());
        if b.frames.borrow().len() > 1 {
            // Another window stays open: this one goes with its tabs.
            let place = b.placement_of(self.win);
            let ops = b.ws.borrow_mut().close_window(self.win, place, now_ms());
            b.apply(ops);
            return false;
        }
        // The last window: Krunk exits. With clear-on-exit, close only after the data has
        // been cleared.
        if b.settings.borrow().clear_on_exit.any() && !b.exit_cleared.get() {
            b.begin_exit();
            return false;
        }
        true
    }

    fn destroyed(&self) {
        let Some(b) = self.b.upgrade() else { return };
        info!("window {} destroyed", self.win);
        // The last window: save the session while it still has its place.
        let only_this = {
            let frames = b.frames.borrow();
            frames.len() == 1 && frames[0].id == self.win
        };
        if only_this {
            b.save_session();
            b.history_clean_exit();
            b.session_final.set(true);
        }
        let last = {
            let mut frames = b.frames.borrow_mut();
            frames.retain(|f| f.id != self.win);
            frames.is_empty()
        };
        if last {
            b.shutdown();
        }
    }
}

/// Short name of a request for logs (never its contents).
fn request_name(r: &Request) -> String {
    serde_json::to_value(r)
        .ok()
        .and_then(|v| v.get("cmd").and_then(|c| c.as_str()).map(String::from))
        .unwrap_or_else(|| "?".into())
}

/// 0.25.0 trace: a window move's or drag step's handling time, written when it ends.
pub(super) struct TraceMove(pub i64, pub &'static str);

impl Drop for TraceMove {
    fn drop(&mut self) {
        if self.0 != 0 {
            crate::perf::line(&lb_core::perftrace::move_line(self.0, self.1, crate::perf::ms_since(self.0)));
        }
    }
}
