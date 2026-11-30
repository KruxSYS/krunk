//! The toolbar's context menus and overflow menu (0.31.0).
//!
//! Right-click on the VPN, AI agent or shield button asks for its menu at the click; the host
//! fills it in from its own state (`ToolbarMenuView`) and acts on a choice only while that
//! button's menu is open. The overflow (puzzle) button lists hidden extensions and hidden
//! built-in buttons (from the settings) plus what the shell had no room for (its list is only a
//! hint: every id is checked here). A choice runs an extension's action with its popup under
//! the overflow button, or asks the shell to do a built-in button's own click
//! (`Event::ToolbarOpen`): the shell knows where each button is.

use super::Browser;
use crate::log::{info, warning};
use lb_core::layout;
use lb_core::pages::Page;
use lb_core::protocol::{
    Event, OverflowItem, PopupContent, PopupKind, PopupRect, ToolbarButton, ToolbarMenuAction, ToolbarMenuView,
    BUILTIN_PREFIX, MAX_OVERFLOW_ITEMS, OVERFLOW_BUILTINS,
};
use std::cell::RefCell;

/// The open overflow menu: its button's rect, what the shell reported as not fitting, and the
/// item ids it offered (a choice or a pin switch acts only on one of them).
#[derive(Default)]
pub(super) struct ToolbarHost {
    overflow: RefCell<Option<Overflow>>,
}

#[derive(Clone)]
struct Overflow {
    rect: PopupRect,
    overflowed: Vec<String>,
    offered: Vec<String>,
}

/// The shown name of a built-in button in the overflow menu.
fn builtin_label(name: &str) -> &'static str {
    match name {
        "home" => "Home",
        "star" => "Bookmark this page",
        "zoom" => "Reset zoom",
        "downloads" => "Downloads",
        "cast" => "Casting",
        "vpn" => "VPN",
        "shield" => "Ad and tracker blocking",
        "agent" => "AI agent",
        "macro" => "Running macro",
        _ => "",
    }
}

/// The built-in buttons the user can hide (Settings → Appearance, "Hide from toolbar").
fn builtin_button(name: &str) -> Option<ToolbarButton> {
    match name {
        "vpn" => Some(ToolbarButton::Vpn),
        "agent" => Some(ToolbarButton::Agent),
        "shield" => Some(ToolbarButton::Shield),
        _ => None,
    }
}

fn button_name(b: ToolbarButton) -> &'static str {
    match b {
        ToolbarButton::Vpn => "vpn",
        ToolbarButton::Agent => "agent",
        ToolbarButton::Shield => "shield",
    }
}

impl Browser {
    /// Is built-in `button` shown on the toolbar (Settings → Appearance)?
    fn button_shown(&self, button: ToolbarButton) -> bool {
        let s = self.settings.borrow();
        match button {
            ToolbarButton::Vpn => s.appearance.show_vpn_button,
            ToolbarButton::Agent => s.appearance.show_agent_button,
            ToolbarButton::Shield => s.appearance.show_shield_button,
        }
    }

    /// Would `button` do anything now (a VPN profile, AI on)? The shield always can.
    fn button_available(&self, button: ToolbarButton) -> bool {
        match button {
            ToolbarButton::Vpn => self.vpn_view().button_available(),
            ToolbarButton::Agent => self.ai_enabled(),
            ToolbarButton::Shield => true,
        }
    }

    /// The VPN profile Connect uses: the active (or last used) one, else the first.
    fn vpn_connect_target(&self) -> Option<String> {
        let v = self.vpn_view();
        v.profiles.iter().find(|p| p.id == v.active).or(v.profiles.first()).map(|p| p.id.clone())
    }

    fn toolbar_menu_view(&self, button: ToolbarButton) -> Option<ToolbarMenuView> {
        if !self.button_available(button) {
            return None;
        }
        Some(match button {
            ToolbarButton::Vpn => {
                let v = self.vpn_view();
                let state = serde_json::to_value(v.status.state)
                    .ok()
                    .and_then(|s| s.as_str().map(str::to_string))
                    .unwrap_or_else(|| "stopped".into());
                ToolbarMenuView::Vpn { state, location: v.location(), can_connect: self.vpn_connect_target().is_some() }
            }
            ToolbarButton::Agent => {
                let win = self.cur_id()?;
                ToolbarMenuView::Agent {
                    open: self.agent_panel_open(win),
                    has_conversation: self.agent_has_conversation(win),
                }
            }
            ToolbarButton::Shield => {
                let host = self.active_tab().and_then(|t| lb_core::urlclean::host_of(&t.url)).unwrap_or_default();
                let (blocked, allowed) = self.shield_state();
                ToolbarMenuView::Shield { host, blocked, allowed, enabled: self.net.enabled() }
            }
        })
    }

    /// Right-click on the VPN, agent or shield button: its menu at the click.
    pub(super) fn show_toolbar_menu(&self, button: ToolbarButton, rect: PopupRect) {
        if !rect.is_valid() {
            return;
        }
        match self.toolbar_menu_view(button) {
            Some(menu) => {
                self.show_popup(PopupContent::ToolbarMenu { menu }, Some(layout::toolbar_menu_rect(rect.x, rect.y)))
            }
            None => info!("toolbar menu: the {} button has nothing to offer", button_name(button)),
        }
    }

    /// A choice in that menu: only while that button's menu is open, and only one of its own.
    pub(super) fn toolbar_menu_action(&self, button: ToolbarButton, action: ToolbarMenuAction) {
        let from_its_menu = self.popup.try_borrow().ok().is_some_and(|p| {
            p.as_ref().is_some_and(|p| {
                p.open()
                    && matches!(p.content.as_ref(), Some(PopupContent::ToolbarMenu { menu }) if menu.button() == button)
            })
        });
        self.hide_popup();
        if !from_its_menu || !action.belongs_to(button) {
            warning!("toolbar menu: a choice for a menu that is not open was refused ({action:?})");
            return;
        }
        use ToolbarMenuAction as A;
        match action {
            A::VpnConnect => match self.vpn_connect_target() {
                Some(id) => {
                    if let Err(e) = self.vpn_connect(&id) {
                        info!("vpn: not connected: {e}");
                    }
                }
                None => info!("vpn: no profile to connect with"),
            },
            A::VpnDisconnect => self.vpn_disconnect(),
            A::VpnChangeLocation => self.toolbar_open("vpn"),
            A::VpnSettings => self.open_page_at(Page::Settings, Some("vpn")),
            A::AgentToggle => self.toggle_agent(),
            A::AgentNew => {
                if let Some(win) = self.cur_id() {
                    if !self.agent_panel_open(win) {
                        self.set_agent_panel(win, true);
                    }
                    self.agent_new(win);
                    self.send_agent_button_to(win);
                }
            }
            A::AgentSettings => self.open_page_at(Page::Settings, Some("ai")),
            A::ShieldToggleSite => {
                let (_, allowed) = self.shield_state();
                self.shield_allow_site(!allowed);
            }
            A::AdblockSettings => self.open_page_at(Page::Settings, Some("privacy")),
            A::Hide => self.set_button_shown(button, false),
        }
    }

    fn set_button_shown(&self, button: ToolbarButton, shown: bool) {
        self.change_settings(|s| match button {
            ToolbarButton::Vpn => s.appearance.show_vpn_button = shown,
            ToolbarButton::Agent => s.appearance.show_agent_button = shown,
            ToolbarButton::Shield => s.appearance.show_shield_button = shown,
        });
        info!("toolbar: the {} button {}", button_name(button), if shown { "shown" } else { "hidden" });
    }

    /// Asks the current window's shell to do built-in button `name`'s click.
    fn toolbar_open(&self, name: &str) {
        if let Some(win) = self.cur_id() {
            self.post_shell_to(win, &Event::ToolbarOpen { item: name.to_string() });
        }
    }

    /// The overflow button: hidden extensions and buttons, and what didn't fit, under `rect`
    /// (the button's rect, shell CSS px).
    pub(super) fn show_toolbar_overflow(&self, rect: PopupRect, overflowed: Vec<String>) {
        if !rect.is_valid() {
            return;
        }
        if self.toggle_suppressed("overflow") {
            return;
        }
        let overflowed: Vec<String> = overflowed.into_iter().take(MAX_OVERFLOW_ITEMS).collect();
        let items = self.overflow_items(&overflowed);
        let offered = items.iter().map(|i| i.id.clone()).collect();
        *self.toolbar.overflow.borrow_mut() = Some(Overflow { rect, overflowed, offered });
        let r = PopupRect {
            x: (rect.x + rect.width - layout::OVERFLOW_WIDTH).max(0.0),
            y: rect.y + rect.height + 2.0,
            width: layout::OVERFLOW_WIDTH,
            height: layout::overflow_height(items.len()),
        };
        self.show_popup(PopupContent::ToolbarOverflow { items }, Some(r));
    }

    fn overflow_items(&self, overflowed: &[String]) -> Vec<OverflowItem> {
        let mut items = Vec::new();
        // Extensions, in the toolbar's order: hidden ones, and pinned ones without room.
        for a in self.ext_actions() {
            if !a.pinned || overflowed.contains(&a.id) {
                items.push(OverflowItem {
                    id: a.id,
                    name: a.title,
                    icon: a.icon,
                    badge: a.badge,
                    badge_color: a.badge_color,
                    pinned: a.pinned,
                    can_pin: true,
                });
            }
        }
        // Built-in buttons, in the toolbar's order. A hidden one only while it would do something;
        // one without room as the shell says (it only gets the shell's own click back).
        for name in OVERFLOW_BUILTINS {
            let id = format!("{BUILTIN_PREFIX}{name}");
            let hidden = builtin_button(name).is_some_and(|b| self.button_available(b) && !self.button_shown(b));
            if !hidden && !overflowed.contains(&id) {
                continue;
            }
            let badge = match name {
                "shield" => Some(self.shield_state().0),
                "downloads" => Some(self.downloads.borrow().active_count()),
                _ => None,
            }
            .filter(|n| *n > 0)
            .map(|n| if n > 99 { "99+".to_string() } else { n.to_string() })
            .unwrap_or_default();
            items.push(OverflowItem {
                id,
                name: builtin_label(name).to_string(),
                icon: None,
                badge,
                badge_color: String::new(),
                pinned: !hidden,
                can_pin: builtin_button(name).is_some(),
            });
        }
        items.truncate(MAX_OVERFLOW_ITEMS);
        items
    }

    /// Was `item` offered by the overflow menu that is open now?
    fn overflow_offered(&self, item: &str) -> Option<Overflow> {
        let open = self.popup_kind() == Some(PopupKind::ToolbarOverflow);
        let o = self.toolbar.overflow.borrow().clone()?;
        (open && o.offered.iter().any(|i| i == item)).then_some(o)
    }

    /// A row of the overflow menu: an extension's action (its popup under the overflow
    /// button), or the built-in button's own click (by the shell).
    pub(super) fn overflow_action(&self, item: &str) {
        let Some(o) = self.overflow_offered(item) else {
            warning!("overflow menu: an item it did not offer was refused");
            return;
        };
        self.hide_popup();
        match item.strip_prefix(BUILTIN_PREFIX) {
            Some(name) => self.toolbar_open(name),
            None => self.ext_action_clicked(item, o.rect),
        }
    }

    /// The pin switch of an overflow row. The menu stays open with the new state.
    pub(super) fn toolbar_pin(&self, item: &str, pinned: bool) {
        let Some(o) = self.overflow_offered(item) else {
            warning!("overflow menu: a pin for an item it did not offer was refused");
            return;
        };
        match item.strip_prefix(BUILTIN_PREFIX) {
            Some(name) => match builtin_button(name) {
                Some(b) => self.set_button_shown(b, pinned),
                None => return,
            },
            None => {
                let installed = self.ext.exts.borrow().iter().any(|e| e.installed.id == item);
                if !installed {
                    return;
                }
                self.set_ext_pinned(item, pinned);
            }
        }
        // The same menu again, with the new state (a row pinned back stays listed while the
        // shell has no room for it; the shell re-asks when its layout changes).
        let items = self.overflow_items(&o.overflowed);
        let mut offered = o.offered.clone();
        for i in &items {
            if !offered.contains(&i.id) {
                offered.push(i.id.clone());
            }
        }
        *self.toolbar.overflow.borrow_mut() = Some(Overflow { offered, ..o });
        self.show_popup(PopupContent::ToolbarOverflow { items }, None);
    }

    /// Extension `id` on the toolbar or in the overflow menu only (its menu's "Hide from
    /// toolbar", the overflow menu's switch, krunk://extensions).
    pub(super) fn set_ext_pinned(&self, id: &str, pinned: bool) {
        let mut ok = false;
        self.change_settings(|s| ok = s.appearance.set_pinned(id, pinned));
        if ok {
            info!(
                "extension {}: {}",
                self.ext_name(id),
                if pinned { "on the toolbar" } else { "hidden from the toolbar" }
            );
        }
    }
}
