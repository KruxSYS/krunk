//! The browser settings the agent may read and change (WP-B1).
//!
//! An explicit allow-list of camelCase key paths. Everything about the vault, payment cards,
//! sync, the account, the AI providers and keys, and security-relevant network settings
//! (proxy, DNS, extra flags, user agent, headers, updates, the download folder, custom search
//! or mail templates) is not on it and cannot be read or set.
//!
//! A change goes through a JSON round trip of the whole [`Settings`] (so the stored form and its
//! defaults apply), then [`Settings::validate`]; the restart flag is
//! [`Settings::restart_required`] against the settings before the change.

use crate::protection::Level;
use crate::settings::{
    is_hex_color, ActiveHighlight, BarStyle, BookmarksBar, Density, DevToolsDock, LinkTabs, NewTabPage, NewTabPosition,
    NtpBackground, SearchEngine, Settings, Startup, TabShape, Theme, TileSource, MAX_DOWNLOAD_AUTO_CLEAR_DAYS,
};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::sync::OnceLock;

/// What a key holds, for checks and for the description `get_all` gives the model.
#[derive(Clone, Copy)]
enum Kind {
    Bool,
    Int(i64, i64),
    Num(f64, f64),
    /// `#rrggbb` or empty.
    Color,
    /// An http(s) address (or a krunk:// page the agent may open), or empty.
    Url,
    /// One of these values (serde names of an enum).
    Choice(fn() -> Vec<Value>),
}

struct Key {
    path: &'static str,
    kind: Kind,
    note: &'static str,
}

fn names<T: Serialize>(all: &[T]) -> Vec<Value> {
    all.iter().filter_map(|v| serde_json::to_value(v).ok()).collect()
}

fn themes() -> Vec<Value> {
    names(&[Theme::System, Theme::Light, Theme::Dark])
}
fn densities() -> Vec<Value> {
    names(&[Density::Normal, Density::Compact])
}
fn startups() -> Vec<Value> {
    names(&[Startup::NewTab, Startup::RestoreSession, Startup::Homepage])
}
fn new_tab_pages() -> Vec<Value> {
    names(&[NewTabPage::Krunk, NewTabPage::Homepage, NewTabPage::Blank, NewTabPage::Custom])
}
fn new_tab_positions() -> Vec<Value> {
    names(&[NewTabPosition::End, NewTabPosition::AfterCurrent])
}
fn link_tabs() -> Vec<Value> {
    names(&[LinkTabs::Auto, LinkTabs::Switch, LinkTabs::Background])
}
fn bookmarks_bars() -> Vec<Value> {
    names(&[BookmarksBar::Always, BookmarksBar::NewTab, BookmarksBar::Never])
}
/// The preset engines; `custom` needs a search address, which the agent may not set.
fn search_engines() -> Vec<Value> {
    names(&[
        SearchEngine::DuckDuckGo,
        SearchEngine::Google,
        SearchEngine::Bing,
        SearchEngine::Brave,
        SearchEngine::Startpage,
        SearchEngine::Ecosia,
    ])
}
fn protection_levels() -> Vec<Value> {
    names(&[Level::Standard, Level::Strict, Level::Custom])
}
fn ntp_backgrounds() -> Vec<Value> {
    names(&[NtpBackground::None, NtpBackground::Color, NtpBackground::Image, NtpBackground::Wallpaper])
}
fn tile_sources() -> Vec<Value> {
    names(&[TileSource::MostVisited, TileSource::Custom])
}
fn wallpapers() -> Vec<Value> {
    let mut v = vec![Value::String(String::new())];
    v.extend(crate::assets::wallpapers().into_iter().map(|w| Value::String(w.id)));
    v
}
fn docks() -> Vec<Value> {
    names(&[DevToolsDock::Right, DevToolsDock::Bottom])
}
// 0.15.0: tab and toolbar style.
fn tab_styles() -> Vec<Value> {
    names(&[BarStyle::Solid, BarStyle::Gradient, BarStyle::Ombre, BarStyle::Glass])
}
/// Ombre is for the tab strip only.
fn toolbar_styles() -> Vec<Value> {
    names(&[BarStyle::Solid, BarStyle::Gradient, BarStyle::Glass])
}
fn tab_shapes() -> Vec<Value> {
    names(&[TabShape::Rounded, TabShape::Square, TabShape::Pill])
}
fn highlights() -> Vec<Value> {
    names(&[ActiveHighlight::Fill, ActiveHighlight::Underline, ActiveHighlight::Outline, ActiveHighlight::None])
}
fn presets() -> Vec<Value> {
    let mut v = vec![Value::String(String::new())];
    v.extend(crate::style::PRESETS.iter().map(|p| Value::String(p.id.into())));
    v
}

static KEYS: &[Key] = &[
    Key { path: "theme", kind: Kind::Choice(themes), note: "" },
    Key { path: "appearance.accent", kind: Kind::Color, note: "empty = the theme's colour" },
    Key { path: "appearance.toolbarColor", kind: Kind::Color, note: "empty = the theme's colour" },
    Key { path: "appearance.stripColor", kind: Kind::Color, note: "tab strip; empty = the theme's colour" },
    Key { path: "appearance.backgroundColor", kind: Kind::Color, note: "empty = the theme's colour" },
    Key { path: "appearance.density", kind: Kind::Choice(densities), note: "tab strip density" },
    Key { path: "appearance.uiFontPx", kind: Kind::Int(12, 16), note: "font size of Krunk's own interface" },
    Key { path: "appearance.roundedTabs", kind: Kind::Bool, note: "" },
    Key { path: "appearance.showDownloadsButton", kind: Kind::Bool, note: "" },
    Key { path: "appearance.showZoomChip", kind: Kind::Bool, note: "" },
    Key { path: "appearance.showExtensionsButton", kind: Kind::Bool, note: "" },
    // 0.16.0
    Key {
        path: "appearance.showHomeButton",
        kind: Kind::Bool,
        note: "a Home button after Reload; it opens `homepage` (the new tab page when that is empty)",
    },
    // 0.31.0: the toolbar's built-in buttons (a hidden one is in the toolbar's overflow menu).
    Key { path: "appearance.showVpnButton", kind: Kind::Bool, note: "shown once a VPN profile exists" },
    Key { path: "appearance.showAgentButton", kind: Kind::Bool, note: "shown while AI is on" },
    Key { path: "appearance.showShieldButton", kind: Kind::Bool, note: "" },
    // Not `appearance.extensionPins` (0.31.0): it is keyed by the profile's extension ids, and
    // which extensions show on the toolbar is the user's call, not the agent's.

    // 0.15.0
    Key {
        path: "appearance.preset",
        kind: Kind::Choice(presets),
        note: "a ready-made style: sets the tab and toolbar style keys below; empty = your own",
    },
    // 0.32.0
    Key {
        path: "appearance.presetBase",
        kind: Kind::Choice(presets),
        note: "display only: the style a changed look started from (setting `appearance.preset` sets it)",
    },
    Key {
        path: "appearance.tabStyle",
        kind: Kind::Choice(tab_styles),
        note: "ombre spreads the gradient across the tabs",
    },
    Key { path: "appearance.toolbarStyle", kind: Kind::Choice(toolbar_styles), note: "" },
    Key { path: "appearance.gradientFrom", kind: Kind::Color, note: "gradient start; empty = from the accent" },
    Key { path: "appearance.gradientVia", kind: Kind::Color, note: "gradient middle; empty = two colours" },
    Key { path: "appearance.gradientTo", kind: Kind::Color, note: "gradient end; empty = from the accent" },
    Key { path: "appearance.gradientAngle", kind: Kind::Int(0, 360), note: "degrees" },
    Key { path: "appearance.tabShape", kind: Kind::Choice(tab_shapes), note: "" },
    Key { path: "appearance.tabRadius", kind: Kind::Int(0, 16), note: "px, for rounded tabs" },
    Key { path: "appearance.activeHighlight", kind: Kind::Choice(highlights), note: "how the active tab stands out" },
    Key { path: "appearance.accentGlow", kind: Kind::Bool, note: "a glow around the active tab" },
    Key { path: "appearance.barBorders", kind: Kind::Bool, note: "thin lines under the toolbar and the bookmarks bar" },
    // 0.15.2
    Key {
        path: "appearance.activeOutlineColor",
        kind: Kind::Color,
        note: "the active tab's outline (activeHighlight outline); empty = the accent",
    },
    Key { path: "appearance.activeOutlineWidth", kind: Kind::Int(1, 4), note: "px" },
    Key { path: "appearance.tabTextColor", kind: Kind::Color, note: "the other tabs' titles; empty = automatic" },
    Key { path: "appearance.activeTabTextColor", kind: Kind::Color, note: "the active tab's title; empty = automatic" },
    Key { path: "defaultZoom", kind: Kind::Num(0.25, 5.0), note: "1 = 100 %" },
    Key { path: "startup", kind: Kind::Choice(startups), note: "what Krunk opens when it starts" },
    Key { path: "homepage", kind: Kind::Url, note: "an http or https address" },
    Key { path: "newTabPage", kind: Kind::Choice(new_tab_pages), note: "custom opens newTabUrl" },
    Key { path: "newTabUrl", kind: Kind::Url, note: "an http(s) address or a krunk:// page" },
    Key { path: "newTabPosition", kind: Kind::Choice(new_tab_positions), note: "" },
    Key { path: "linkTabs", kind: Kind::Choice(link_tabs), note: "whether a link opened in a new tab becomes active" },
    Key { path: "bookmarksBar", kind: Kind::Choice(bookmarks_bars), note: "" },
    Key { path: "searchEngine", kind: Kind::Choice(search_engines), note: "" },
    Key {
        path: "searchSuggestions",
        kind: Kind::Bool,
        note: "suggestions from the search engine while typing (0.15.0)",
    },
    Key { path: "tabSleepMinutes", kind: Kind::Int(0, 1440), note: "0 = never" },
    Key {
        path: "keepMediaTabsAwake",
        kind: Kind::Bool,
        note: "tabs with playing media (also muted) are not put to sleep",
    },
    Key { path: "tabDiscardEnabled", kind: Kind::Bool, note: "unload background tabs" },
    Key { path: "tabDiscardMinutes", kind: Kind::Int(1, 1440), note: "must be longer than tabSleepMinutes" },
    Key {
        path: "unloadOnLowMemory",
        kind: Kind::Bool,
        note: "unload the least recently used background tab when Windows runs low on memory (0.36.0)",
    },
    Key { path: "tabHoverPreview", kind: Kind::Bool, note: "a preview card when the pointer rests on a tab (0.15.0)" },
    Key { path: "autoPip", kind: Kind::Bool, note: "picture-in-picture when leaving a tab that plays video" },
    Key { path: "adblockEnabled", kind: Kind::Bool, note: "" },
    Key {
        path: "httpsFirst",
        kind: Kind::Bool,
        note: "try HTTPS first and fall back to HTTP when a site has no working HTTPS (0.35.0)",
    },
    Key { path: "sendDnt", kind: Kind::Bool, note: "Do Not Track header" },
    Key { path: "sendGpc", kind: Kind::Bool, note: "Global Privacy Control" },
    Key { path: "protection.level", kind: Kind::Choice(protection_levels), note: "tracking protection" },
    Key { path: "pdfInBrowser", kind: Kind::Bool, note: "" },
    Key { path: "downloadConnections", kind: Kind::Int(1, 16), note: "connections per large download" },
    Key {
        path: "downloadAutoClearDays",
        kind: Kind::Int(0, MAX_DOWNLOAD_AUTO_CLEAR_DAYS as i64),
        note: "remove finished downloads from the list after this many days; 0 = never (0.15.0)",
    },
    Key { path: "ntp.background", kind: Kind::Choice(ntp_backgrounds), note: "new tab page background" },
    Key { path: "ntp.backgroundColor", kind: Kind::Color, note: "" },
    Key { path: "ntp.imageDim", kind: Kind::Int(0, 80), note: "percent" },
    Key { path: "ntp.imageBlur", kind: Kind::Int(0, 20), note: "px" },
    Key { path: "ntp.wallpaper", kind: Kind::Choice(wallpapers), note: "used when ntp.background is wallpaper" },
    Key { path: "ntp.tiles", kind: Kind::Choice(tile_sources), note: "" },
    Key { path: "ntp.columns", kind: Kind::Int(1, 12), note: "" },
    Key { path: "ntp.rows", kind: Kind::Int(1, 6), note: "" },
    Key { path: "ntp.showShortcuts", kind: Kind::Bool, note: "" },
    Key { path: "ntp.showSearch", kind: Kind::Bool, note: "" },
    Key { path: "ntp.showTiles", kind: Kind::Bool, note: "" },
    Key { path: "devtoolsDock", kind: Kind::Choice(docks), note: "" },
    Key { path: "userscripts.enabled", kind: Kind::Bool, note: "" },
    Key { path: "macros.enabled", kind: Kind::Bool, note: "" },
    Key { path: "hardwareAcceleration", kind: Kind::Bool, note: "needs a restart" },
];

fn key(path: &str) -> Option<&'static Key> {
    KEYS.iter().find(|k| k.path == path)
}

/// The allowed key paths (`theme`, `appearance.showZoomChip`, …).
pub fn allowed_keys() -> &'static [&'static str] {
    static NAMES: OnceLock<Vec<&'static str>> = OnceLock::new();
    NAMES.get_or_init(|| KEYS.iter().map(|k| k.path).collect())
}

/// The value at a dotted path of a JSON object.
fn lookup<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(v, |cur, part| cur.get(part))
}

fn lookup_mut<'a>(v: &'a mut Value, path: &str) -> Option<&'a mut Value> {
    path.split('.').try_fold(v, |cur, part| cur.get_mut(part))
}

/// The allowed settings with their values and, for choices, the allowed values:
/// `{"theme": {"value": "system", "values": ["system","light","dark"]}, …}`. Numbers carry
/// `type`, `min` and `max`; every entry may carry a `note`.
pub fn get_all(s: &Settings) -> Value {
    let all = serde_json::to_value(s).unwrap_or(Value::Null);
    let mut out = Map::new();
    for k in KEYS {
        let mut e = Map::new();
        e.insert("value".into(), lookup(&all, k.path).cloned().unwrap_or(Value::Null));
        match k.kind {
            Kind::Bool => {
                e.insert("type".into(), json!("boolean"));
            }
            Kind::Int(min, max) => {
                e.insert("type".into(), json!("integer"));
                e.insert("min".into(), json!(min));
                e.insert("max".into(), json!(max));
            }
            Kind::Num(min, max) => {
                e.insert("type".into(), json!("number"));
                e.insert("min".into(), json!(min));
                e.insert("max".into(), json!(max));
            }
            Kind::Color => {
                e.insert("type".into(), json!("colour #rrggbb or empty"));
            }
            Kind::Url => {
                e.insert("type".into(), json!("address"));
            }
            Kind::Choice(values) => {
                e.insert("values".into(), Value::Array(values()));
            }
        }
        if !k.note.is_empty() {
            e.insert("note".into(), json!(k.note));
        }
        out.insert(k.path.into(), Value::Object(e));
    }
    Value::Object(out)
}

/// The result of a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    /// The change takes effect after a restart.
    pub restart: bool,
}

/// A number, also when the model sent it as a string (`"8"`; 0.15.1).
fn number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str().and_then(|s| s.trim().parse::<f64>().ok())).filter(|f| f.is_finite())
}

/// Checks `value` against the key's kind (the value itself is never echoed).
fn check(k: &Key, value: &Value) -> Result<Value, String> {
    match k.kind {
        Kind::Bool => value
            .as_bool()
            .or_else(|| match value.as_str().map(str::trim) {
                Some("true") => Some(true),
                Some("false") => Some(false),
                _ => None,
            })
            .map(Value::Bool)
            .ok_or_else(|| "the value must be true or false".to_string()),
        Kind::Int(min, max) => {
            let n = number(value)
                .filter(|f| f.fract() == 0.0 && f.abs() < 1e15)
                .map(|f| f as i64)
                .ok_or_else(|| "the value must be a whole number".to_string())?;
            if (min..=max).contains(&n) {
                Ok(json!(n))
            } else {
                Err(format!("the value must be between {min} and {max}"))
            }
        }
        Kind::Num(min, max) => match number(value) {
            Some(n) if n.is_finite() && (min..=max).contains(&n) => Ok(json!(n)),
            _ => Err(format!("the value must be a number between {min} and {max}")),
        },
        Kind::Color => match value.as_str() {
            Some(c) if is_hex_color(c) => Ok(json!(c)),
            _ => Err("the value must be a colour like #2563eb, or empty".into()),
        },
        Kind::Url => {
            let t = value.as_str().ok_or_else(|| "the value must be an address".to_string())?.trim();
            if t.is_empty() {
                return Ok(json!(""));
            }
            if t.len() > 2048 || t.chars().any(char::is_control) {
                return Err("the address is not valid".into());
            }
            super::pages::may_navigate(t).map_err(|e| e.to_string())?;
            Ok(json!(t))
        }
        Kind::Choice(values) => {
            let all = values();
            if all.contains(value) {
                Ok(value.clone())
            } else {
                Err(format!("the value must be one of {}", Value::Array(all)))
            }
        }
    }
}

/// Changes one allowed setting; validates the whole result with [`Settings::validate`].
pub fn set(s: &mut Settings, key_path: &str, value: Value) -> Result<Changed, String> {
    let k = key(key_path).ok_or_else(|| "this setting can't be read or changed by the agent".to_string())?;
    let value = check(k, &value)?;
    let mut all = serde_json::to_value(&*s).map_err(|_| "the settings could not be read".to_string())?;
    let slot = lookup_mut(&mut all, k.path).ok_or_else(|| "this setting can't be changed".to_string())?;
    *slot = value;
    let mut new: Settings =
        serde_json::from_value(all).map_err(|_| "the value doesn't fit this setting".to_string())?;
    if k.path.starts_with("protection.") {
        new.sync_protection();
    }
    // 0.15.0: a preset sets the style keys, as on the settings page.
    if k.path == "appearance.preset" {
        if let Some(p) = crate::style::preset(&new.appearance.preset) {
            p.apply(&mut new.appearance);
        }
    }
    if let Err(errs) = new.validate() {
        let msg = errs.iter().map(|e| e.message.as_str()).collect::<Vec<_>>().join("; ");
        return Err(format!("the value is not valid: {msg}"));
    }
    let restart = new.restart_required(s);
    *s = new;
    Ok(Changed { restart })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every leaf path of the settings JSON (arrays count as leaves).
    fn leaf_paths(v: &Value, prefix: &str, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    let p = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                    leaf_paths(x, &p, out);
                }
            }
            _ => out.push(prefix.to_string()),
        }
    }

    const EXCLUDED: &[&str] = &[
        "vault",
        "password",
        "card",
        "payment",
        "passgen",
        "offersave",
        "sync",
        "account",
        "proxy",
        // 0.14.0: the VPN (whether Krunk's traffic goes through it is the user's choice alone).
        "vpn",
        "dns",
        "extraflags",
        "useragent",
        "headers",
        "checkupdates",
        "downloaddir",
        "askwheretosave",
        "customsearchurl",
        "ntpsearchurl",
        "mailhandler",
        "mailcustomurl",
        "permissions",
        "clearonexit",
        "protectedcontent",
        "enginesecuritycomponents",
        "httpsonly",
        "filterlists",
        "customlists",
        "devtoolssize",
        // 0.15.0: the session log (what the user did and when) is private, like history; the
        // agent can't read it or turn it on.
        "sessionlog",
    ];

    /// Lower-case words of a camelCase dotted path (`tabDiscardEnabled` → tab, discard, enabled).
    fn words(path: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for part in path.split('.') {
            let mut cur = String::new();
            for c in part.chars() {
                if c.is_ascii_uppercase() && !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                cur.push(c.to_ascii_lowercase());
            }
            if !cur.is_empty() {
                out.push(cur);
            }
        }
        out
    }

    /// A pattern matches at a word start ("card" in `offerSaveCards`, not in `tabDiscardEnabled`).
    fn excluded(path: &str) -> bool {
        // 0.31.0: whether the toolbar shows the VPN button says nothing about the VPN itself.
        if path == "appearance.showVpnButton" {
            return false;
        }
        let w = words(path);
        w.first().is_some_and(|f| f == "ai")
            || EXCLUDED.iter().any(|p| (0..w.len()).any(|i| w[i..].concat().starts_with(p)))
    }

    #[test]
    fn exclusion_matcher() {
        assert!(excluded("offerSaveCards") && excluded("devtoolsSizeRight") && excluded("ai.maxSteps"));
        assert!(excluded("vaultAutolockMinutes") && excluded("headers.acceptLanguage") && excluded("dns.mode"));
        assert!(!excluded("tabDiscardEnabled") && !excluded("theme") && !excluded("autoPip"));
        assert!(excluded("sessionLog.enabled") && excluded("sessionLog.retentionDays"));
        assert!(!excluded("searchSuggestions") && !excluded("appearance.accentGlow"));
    }

    #[test]
    fn allowed_keys_exist_and_are_clean() {
        let all = serde_json::to_value(Settings::default()).unwrap();
        let mut leaves = Vec::new();
        leaf_paths(&all, "", &mut leaves);
        for k in allowed_keys() {
            assert!(leaves.iter().any(|l| l == k), "{k} is not a setting");
            assert!(!excluded(k), "{k} must not be allowed");
        }
        assert_eq!(allowed_keys().len(), KEYS.len());
        let got = get_all(&Settings::default());
        assert_eq!(got.as_object().unwrap().len(), KEYS.len());
        assert_eq!(got["theme"]["value"], "system");
        assert_eq!(got["theme"]["values"], json!(["system", "light", "dark"]));
        assert_eq!(got["tabSleepMinutes"]["type"], "integer");
        assert_eq!(got["tabSleepMinutes"]["max"], 1440);
        assert_eq!(got["protection.level"]["values"], json!(["standard", "strict", "custom"]));
        assert!(!got["searchEngine"]["values"].as_array().unwrap().contains(&json!("custom")));
        assert_eq!(got["hardwareAcceleration"]["note"], "needs a restart");
    }

    #[test]
    fn excluded_keys_absent_and_refused() {
        let mut s = Settings::default();
        let all = serde_json::to_value(&s).unwrap();
        let mut leaves = Vec::new();
        leaf_paths(&all, "", &mut leaves);
        let got = get_all(&s);
        // 0.31.0: the VPN *button* is an appearance setting (no VPN detail): out of this check.
        let text =
            got.to_string().to_ascii_lowercase().replace("appearance.showvpnbutton", "").replace("vpn profile", "");
        let mut n = 0;
        for l in leaves.iter().filter(|l| excluded(l)) {
            n += 1;
            assert!(got.get(l.as_str()).is_none(), "{l} readable");
            let before = s.clone();
            assert!(set(&mut s, l, json!("x")).is_err(), "{l} settable");
            assert!(set(&mut s, l, json!(true)).is_err(), "{l} settable");
            assert_eq!(s, before);
        }
        assert!(n > 30, "{n} excluded leaves");
        for word in
            ["vault", "proxy", "vpn", "useragent", "extraflags", "providers", "systempromptextra", "customsearchurl"]
        {
            assert!(!text.contains(word), "{word} in get_all");
        }
        // Also the whole objects and odd forms of the keys.
        for k in [
            "ai",
            "ai.enabled",
            "ai.providers",
            "vpn",
            "vpn.autoConnect",
            "vpn.showButton",
            "appearance.extensionPins",
            "dns",
            "headers",
            "passgen",
            "permissions",
            "sessionLog",
            "sessionLog.enabled",
            "sessionLog.retentionDays",
            "Theme",
            "theme ",
            "",
        ] {
            assert!(set(&mut s, k, json!(false)).is_err(), "{k}");
        }
        // Keys that are not allowed even though they look harmless.
        for k in ["ntp.image", "userscripts.privateTabs", "devtoolsSizeRight", "filterListsRev", "stripTrackingParams"]
        {
            assert!(set(&mut s, k, json!(1)).is_err(), "{k}");
        }
    }

    /// A valid value different from the current one.
    fn other_value(kind: Kind, current: &Value) -> Value {
        match kind {
            Kind::Bool => json!(!current.as_bool().unwrap()),
            Kind::Int(min, max) => {
                if current.as_i64() == Some(max) {
                    json!(min)
                } else {
                    json!(max)
                }
            }
            Kind::Num(..) => json!(1.5),
            Kind::Color => json!("#123abc"),
            Kind::Url => json!("https://example.org/start"),
            Kind::Choice(values) => values().into_iter().find(|v| v != current).unwrap(),
        }
    }

    #[test]
    fn every_allowed_key_round_trips() {
        for k in KEYS {
            let mut s = Settings::default();
            let cur = get_all(&s)[k.path]["value"].clone();
            let v = other_value(k.kind, &cur);
            let r = set(&mut s, k.path, v.clone());
            assert!(r.is_ok(), "{}: {r:?}", k.path);
            let now = get_all(&s)[k.path]["value"].clone();
            match k.kind {
                Kind::Num(..) => assert_eq!(now.as_f64(), v.as_f64(), "{}", k.path),
                _ => assert_eq!(now, v, "{}", k.path),
            }
            assert!(s.validate().is_ok(), "{}", k.path);
        }
    }

    #[test]
    fn invalid_values_refused() {
        let mut s = Settings::default();
        let before = s.clone();
        for (k, v) in [
            ("theme", json!("purple")),
            ("theme", json!(1)),
            ("theme", json!(null)),
            ("searchEngine", json!("custom")),
            ("appearance.uiFontPx", json!(30)),
            ("appearance.uiFontPx", json!("14.5")),
            ("appearance.uiFontPx", json!(13.5)),
            ("appearance.accent", json!("red")),
            ("appearance.accent", json!("#12345")),
            ("defaultZoom", json!(10)),
            ("defaultZoom", json!("big")),
            ("tabSleepMinutes", json!(-1)),
            ("tabSleepMinutes", json!(99999)),
            ("downloadConnections", json!(0)),
            ("adblockEnabled", json!("yes")),
            ("homepage", json!("javascript:alert(1)")),
            ("homepage", json!("file:///C:/x")),
            ("homepage", json!("krunk://passwords")),
            ("homepage", json!("https://krunk.invalid/passwords.html")),
            ("newTabUrl", json!("krunk://sync")),
            ("newTabUrl", json!("data:text/html,x")),
            ("ntp.wallpaper", json!("no-such-wallpaper")),
            ("protection.level", json!("off")),
        ] {
            assert!(set(&mut s, k, v.clone()).is_err(), "{k} = {v}");
            assert_eq!(s, before, "{k} changed");
        }
        // Valid alone, invalid with the rest: the whole result is validated.
        s.tab_discard_enabled = true;
        s.tab_discard_minutes = 30;
        assert!(set(&mut s, "tabSleepMinutes", json!(60)).unwrap_err().contains("longer than the sleep"));
        // A homepage start needs a homepage; krunk:// is not a homepage.
        let mut s = Settings::default();
        assert!(set(&mut s, "homepage", json!("krunk://settings")).is_err());
        // newTabUrl is checked by Settings::validate once the page is custom.
        assert!(set(&mut s, "newTabUrl", json!("krunk://settings")).is_ok());
        assert!(set(&mut s, "newTabPage", json!("custom")).is_ok());
        assert_eq!(s.new_tab_target().as_deref(), Some("https://krunk.invalid/settings.html"));
    }

    #[test]
    fn restart_flag_and_derived_fields() {
        let mut s = Settings::default();
        assert_eq!(set(&mut s, "theme", json!("dark")), Ok(Changed { restart: false }));
        assert_eq!(s.theme, Theme::Dark);
        assert_eq!(set(&mut s, "hardwareAcceleration", json!(false)), Ok(Changed { restart: true }));
        assert!(!s.hardware_acceleration);
        assert_eq!(set(&mut s, "hardwareAcceleration", json!(true)), Ok(Changed { restart: true }));
        // Strict protection blocks all third-party cookies (an engine switch: restart).
        let mut s = Settings::default();
        let r = set(&mut s, "protection.level", json!("strict")).unwrap();
        assert_eq!(s.protection.level, Level::Strict);
        let mut want = s.clone();
        want.sync_protection();
        assert_eq!(s, want, "derived fields follow the level");
        assert_eq!(r.restart, s.block_third_party_cookies);
        // Other fields are untouched by a change.
        let mut s = Settings { proxy: "socks5://127.0.0.1:9050".into(), ..Settings::default() };
        set(&mut s, "ntp.columns", json!(8)).unwrap();
        assert_eq!(s.ntp.columns, 8);
        assert_eq!(s.proxy, "socks5://127.0.0.1:9050");
    }

    #[test]
    fn style_keys_and_presets() {
        let mut s = Settings::default();
        set(&mut s, "appearance.preset", json!("sunset")).unwrap();
        assert_eq!(s.appearance.preset, "sunset");
        assert_eq!(s.appearance.tab_style, BarStyle::Ombre);
        assert_eq!(s.appearance.gradient_from, "#f97316");
        assert_eq!(s.appearance.preset_base, "sunset", "0.32.0: the base of later changes");
        assert!(set(&mut s, "appearance.presetBase", json!("plaid")).is_err());
        set(&mut s, "appearance.presetBase", json!("")).unwrap();
        assert!(set(&mut s, "appearance.preset", json!("plaid")).is_err());
        assert!(set(&mut s, "appearance.toolbarStyle", json!("ombre")).is_err());
        assert!(set(&mut s, "appearance.tabRadius", json!(17)).is_err());
        assert!(set(&mut s, "appearance.gradientAngle", json!(361)).is_err());
        assert!(set(&mut s, "downloadAutoClearDays", json!(3651)).is_err());
        set(&mut s, "downloadAutoClearDays", json!(30)).unwrap();
        set(&mut s, "searchSuggestions", json!(false)).unwrap();
        set(&mut s, "tabHoverPreview", json!(false)).unwrap();
        assert_eq!((s.download_auto_clear_days, s.search_suggestions, s.tab_hover_preview), (30, false, false));
        let got = get_all(&s);
        assert_eq!(got["appearance.toolbarStyle"]["values"], json!(["solid", "gradient", "glass"]));
        assert_eq!(got["appearance.preset"]["values"][0], "");
        assert!(got.get("sessionLog.enabled").is_none());
    }

    #[test]
    fn settings_json_round_trip_is_lossless() {
        let s = Settings::default();
        let back: Settings = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }
}
