//! BetterSettings: a quicker way into the settings (Vencord: BetterSettings).
//!
//! Ported from Vencord `src/plugins/betterSettings/index.tsx` (GPL-3.0-or-later, Copyright (c)
//! 2024 Vendicated and contributors; author Kyuuhachi). Vencord patches Discord's web settings
//! modal three ways, each a setting: `disableFade` (no crossfade when it opens and closes),
//! `eagerLoad` (its pages loaded before the first opening) and `organizeMenu` (the settings
//! cog's right-click menu sorted into submenus by section, with Vencord's own plugins as a
//! submenu that lists the plugins that are on, searchable).
//!
//! **The window** (task P.76). Phoenix's settings are drawn natively by the client: its layer
//! animation, its page loading and the cog's menu are not located, so the first two have
//! nothing to patch and the menu is a window of the plugin's: "Plugins" in the window's title
//! bar ([`MenuKind::TitleBar`], where Vencord's own toolbox sits) lists PhoeCord's built-in
//! plugins in two sections, on and off, each sorted by name, with a search field; a click on a
//! plugin turns it on or off in the config (`Host::set_plugin_enabled`), which is what Vencord's
//! plugin submenu leads to. The window remembers what it switched until the config is read
//! again, and says that some plugins need a Discord restart.
//!
//! Not ported: `disableFade` and `eagerLoad` (the client's settings layer and page loading are
//! not located), the cog's menu itself and its sections (the client's settings pages cannot be
//! opened by a plugin), and each plugin's own settings in the menu (a plugin writes only its
//! own settings; they stay in PhoeCord's settings page).

use phoecord_core::{
    ButtonTone, Event, EventKind, Host, Manifest, MenuEntry, MenuKind, Modal, ModalButton,
    ModalItem, Plugin, UiEvent, Verdict,
};
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};

const PLUGIN_ID: &str = "better_settings";
/// The title bar's button, and the window it opens.
const BUTTON: &str = "better_settings";
const WINDOW: &str = "better_settings";
const FIELD_SEARCH: &str = "search";
const SEARCH: &str = "search";
const CLEAR: &str = "clear";
const CLOSE: &str = "close";
/// The action of a plugin's line.
const TOGGLE: &str = "toggle:";

/// The dots of the lines.
const ON_COLOR: u32 = 0x23A55A;

/// The built-in plugins, `(id, name)`, sorted by name; read once from their manifests.
pub fn plugins() -> &'static [(String, String)] {
    static LIST: OnceLock<Vec<(String, String)>> = OnceLock::new();
    LIST.get_or_init(|| {
        let mut list: Vec<(String, String)> = crate::builtin()
            .iter()
            .map(|p| {
                let m = p.manifest();
                (m.id.clone(), m.name.clone())
            })
            .collect();
        list.sort_by_key(|(id, name)| (name.to_lowercase(), id.clone()));
        list.dedup_by(|a, b| a.0 == b.0);
        list
    })
}

/// Whether `name` or `id` holds `query` (any case); an empty query matches all.
pub fn matches(query: &str, id: &str, name: &str) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty() || name.to_lowercase().contains(&q) || id.contains(&q.replace(' ', "_"))
}

/// What the window shows.
#[derive(Default)]
struct Window {
    /// What is typed in the search field.
    typed: String,
    /// The search applied.
    query: String,
    /// What the window switched, until the config says so itself.
    switched: HashMap<String, bool>,
    note: Option<String>,
}

pub struct BetterSettings {
    manifest: Manifest,
    window: Mutex<Option<Window>>,
}

impl BetterSettings {
    pub fn new() -> BetterSettings {
        let mut m = Manifest::new(
            PLUGIN_ID,
            "BetterSettings",
            env!("CARGO_PKG_VERSION"),
            "Enhances your settings-menu-opening experience",
        );
        m.authors = vec!["Kyuuhachi".into()];
        m.vencord = Some("BetterSettings".into());
        m.menu = vec![MenuEntry::new(BUTTON, "bs-button").in_menu(MenuKind::TitleBar)];
        BetterSettings {
            manifest: m,
            window: Mutex::new(None),
        }
    }

    fn window(&self) -> MutexGuard<'_, Option<Window>> {
        self.window.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn show(&self, host: &mut dyn Host, w: Window) {
        let modal = render(host, &w);
        match host.open_modal(modal) {
            Ok(()) => *self.window() = Some(w),
            Err(e) => {
                host.log(&format!("better_settings: no window ({e})"));
                let title = host.t("bs-button", &[]);
                let body = host.t("bs-no-window", &[]);
                host.notify(&title, &body);
                *self.window() = None;
            }
        }
    }

    fn typed(&self, value: &str) {
        if let Some(w) = self.window().as_mut() {
            w.typed = value.to_string();
        }
    }

    fn act(&self, host: &mut dyn Host, action: &str) {
        let Some(mut w) = self.window().take() else {
            return;
        };
        w.note = None;
        match action {
            CLOSE => {
                host.close_modal(WINDOW);
                return;
            }
            SEARCH => w.query = w.typed.trim().to_string(),
            CLEAR => {
                w.query.clear();
                w.typed.clear();
            }
            _ => {
                if let Some(id) = action.strip_prefix(TOGGLE)
                    && let Some((id, name)) = plugins().iter().find(|(p, _)| p == id)
                {
                    let on = !is_on(host, &w, id);
                    match host.set_plugin_enabled(id, on) {
                        Ok(()) => {
                            w.switched.insert(id.clone(), on);
                            let key = if on { "bs-turned-on" } else { "bs-turned-off" };
                            w.note = Some(host.t(key, &[("name", name)]));
                        }
                        Err(e) => {
                            w.note = Some(host.t("bs-failed", &[("error", &e)]));
                        }
                    }
                }
            }
        }
        self.show(host, w);
    }
}

impl Default for BetterSettings {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether plugin `id` is on: what the window switched, else the config.
fn is_on(host: &dyn Host, w: &Window, id: &str) -> bool {
    w.switched
        .get(id)
        .copied()
        .or_else(|| host.plugin_enabled(id))
        .unwrap_or(false)
}

/// The window for `w`: the search, then the plugins that are on, then those that are off.
fn render(host: &dyn Host, w: &Window) -> Modal {
    let shown: Vec<&(String, String)> = plugins()
        .iter()
        .filter(|(id, name)| matches(&w.query, id, name))
        .collect();
    let (on, off): (Vec<_>, Vec<_>) = shown.into_iter().partition(|(id, _)| is_on(host, w, id));
    let title = host.t("bs-title", &[("count", &on.len().to_string())]);
    let mut modal = Modal::new(WINDOW, title)
        .with(ModalItem::Muted(host.t("bs-explain", &[])))
        .field(FIELD_SEARCH, host.t("bs-field-search", &[]));
    if !w.query.is_empty() {
        modal = modal.with(ModalItem::Muted(
            host.t("bs-searching", &[("query", &w.query)]),
        ));
    }
    if let Some(note) = &w.note {
        modal = modal.text(note.clone());
    }
    for (section, list, color) in [
        ("bs-section-on", &on, Some(ON_COLOR)),
        ("bs-section-off", &off, None),
    ] {
        if list.is_empty() {
            continue;
        }
        modal = modal.text(host.t(section, &[("count", &list.len().to_string())]));
        for (id, name) in list.iter() {
            modal = modal.with(ModalItem::Entry {
                action: format!("{TOGGLE}{id}"),
                label: name.clone(),
                color,
                icon: None,
                selected: false,
            });
        }
    }
    if on.is_empty() && off.is_empty() {
        modal = modal.with(ModalItem::Muted(host.t("bs-none", &[])));
    }
    modal
        .button(
            ModalButton::new(SEARCH, host.t("bs-search", &[]))
                .tone(ButtonTone::Primary)
                .keep_open(),
        )
        .button(ModalButton::new(CLEAR, host.t("bs-clear", &[])).keep_open())
        .button(ModalButton::new(CLOSE, host.t("bs-close", &[])).tone(ButtonTone::Corner))
}

impl Plugin for BetterSettings {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn wants(&self, event: &EventKind) -> bool {
        matches!(
            event,
            EventKind::Ui { name } if matches!(
                *name,
                "title_bar_action" | "modal_field" | "modal_action" | "modal_closed"
            )
        )
    }

    fn on_event(&self, host: &mut dyn Host, event: Event<'_>) -> Verdict {
        match event {
            Event::Ui(UiEvent::TitleBarAction { entry: BUTTON, .. }) => {
                self.show(host, Window::default())
            }
            Event::Ui(UiEvent::ModalField {
                modal: WINDOW,
                field: FIELD_SEARCH,
                value,
            }) => self.typed(value),
            Event::Ui(UiEvent::ModalAction {
                modal: WINDOW,
                action,
            }) => self.act(host, action),
            Event::Ui(UiEvent::ModalClosed { modal: WINDOW, .. }) => *self.window() = None,
            _ => {}
        }
        Verdict::Pass
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rec;
    use phoecord_core::CloseReason;

    fn host() -> Rec {
        let mut h = Rec {
            draws_modals: true,
            ..Rec::default()
        };
        h.plugins.insert("jump_to_top".into(), true);
        h.plugins.insert("better_search".into(), true);
        h
    }

    fn open(p: &BetterSettings, h: &mut Rec) {
        p.on_event(
            h,
            Event::Ui(UiEvent::TitleBarAction {
                entry: BUTTON,
                channel_id: None,
            }),
        );
    }

    fn click(p: &BetterSettings, h: &mut Rec, action: &str) {
        p.on_event(
            h,
            Event::Ui(UiEvent::ModalAction {
                modal: WINDOW,
                action,
            }),
        );
    }

    fn search(p: &BetterSettings, h: &mut Rec, value: &str) {
        p.on_event(
            h,
            Event::Ui(UiEvent::ModalField {
                modal: WINDOW,
                field: FIELD_SEARCH,
                value,
            }),
        );
        click(p, h, SEARCH);
    }

    /// The window's body as it reads: section lines and plugin lines with a mark when on.
    fn lines(m: &Modal) -> Vec<String> {
        m.body
            .iter()
            .filter_map(|i| match i {
                ModalItem::Text(t) => Some(t.clone()),
                ModalItem::Entry { label, color, .. } => Some(format!(
                    "{}{label}",
                    if color.is_some() { "+ " } else { "- " }
                )),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_list_is_every_builtin_plugin_once_sorted_by_name() {
        let list = plugins();
        assert!(list.len() > 100);
        assert!(list.iter().any(|(id, _)| id == PLUGIN_ID));
        let names: Vec<String> = list.iter().map(|(_, n)| n.to_lowercase()).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
        let mut ids: Vec<&String> = list.iter().map(|(id, _)| id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), list.len());
    }

    #[test]
    fn a_search_matches_names_and_ids_in_any_case() {
        assert!(matches("", "jump_to_top", "JumpToTop"));
        assert!(matches("jumpto", "jump_to_top", "JumpToTop"));
        assert!(matches("jump to", "jump_to_top", "JumpToTop"));
        assert!(!matches("search", "jump_to_top", "JumpToTop"));
    }

    #[test]
    fn the_window_lists_the_plugins_that_are_on_first() {
        let p = BetterSettings::new();
        let mut h = host();
        open(&p, &mut h);
        let m = h.modals.last().unwrap();
        assert_eq!(m.title, "PhoeCord plugins (2 on)");
        let l = lines(m);
        assert_eq!(l[0], "On (2)");
        assert_eq!(l[1], "+ BetterSearch");
        assert_eq!(l[2], "+ JumpToTop");
        assert!(l[3].starts_with("Off ("));
        assert!(l[4..].iter().all(|x| x.starts_with("- ")));
    }

    #[test]
    fn a_click_turns_a_plugin_on_or_off_in_the_config() {
        let p = BetterSettings::new();
        let mut h = host();
        open(&p, &mut h);
        click(&p, &mut h, "toggle:permissions_viewer");
        assert_eq!(h.plugins.get("permissions_viewer"), Some(&true));
        let m = h.modals.last().unwrap();
        assert_eq!(m.title, "PhoeCord plugins (3 on)");
        assert!(lines(m).contains(&"PermissionsViewer is on.".into()));
        click(&p, &mut h, "toggle:jump_to_top");
        assert_eq!(h.plugins.get("jump_to_top"), Some(&false));
        // An id that is not a built-in plugin changes nothing.
        click(&p, &mut h, "toggle:nope");
        assert!(!h.plugins.contains_key("nope"));
    }

    #[test]
    fn the_search_narrows_the_list_and_show_all_clears_it() {
        let p = BetterSettings::new();
        let mut h = host();
        open(&p, &mut h);
        search(&p, &mut h, "jump");
        let l = lines(h.modals.last().unwrap());
        assert_eq!(l, vec!["On (1)", "+ JumpToTop"]);
        search(&p, &mut h, "no plugin is called this");
        let m = h.modals.last().unwrap();
        assert!(
            m.body
                .contains(&ModalItem::Muted("No plugin matches.".into()))
        );
        click(&p, &mut h, CLEAR);
        assert!(lines(h.modals.last().unwrap()).len() > 100);
    }

    #[test]
    fn a_closed_window_ignores_late_clicks() {
        let p = BetterSettings::new();
        let mut h = host();
        open(&p, &mut h);
        p.on_event(
            &mut h,
            Event::Ui(UiEvent::ModalClosed {
                modal: WINDOW,
                reason: CloseReason::Escape,
            }),
        );
        click(&p, &mut h, "toggle:permissions_viewer");
        assert!(!h.plugins.contains_key("permissions_viewer"));
    }

    #[test]
    fn without_a_window_it_says_so_and_it_speaks_russian() {
        let p = BetterSettings::new();
        let mut h = Rec::default();
        open(&p, &mut h);
        assert_eq!(h.notes[0].1, "This build cannot draw the window.");
        let mut h = host();
        h.lang = "ru";
        open(&p, &mut h);
        let m = h.modals.last().unwrap();
        assert_eq!(m.title, "Плагины PhoeCord (включено: 2)");
        assert_eq!(lines(m)[0], "Включены (2)");
    }
}
