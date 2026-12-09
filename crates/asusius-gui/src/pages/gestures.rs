// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Touchpad & GNOME Shell Quick-Settings extension gestures (`gio::Settings` direct bindings).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::gio::prelude::*;
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{esc, pill_label, prefs_scroll_page, set_pill_tone, PageContext};
use crate::shell::PageWidget;

pub const TOUCHPAD_SCHEMA: &str = "org.gnome.desktop.peripherals.touchpad";
pub const EXTENSION_SCHEMA: &str = "org.gnome.shell.extensions.asusius-quick";

pub const ACTION_LABELS: [(&str, &str); 15] = [
    ("none", "None"),
    ("overview", "Overview"),
    ("app-grid", "App grid"),
    ("show-desktop", "Show desktop"),
    ("switch-windows", "Switch window"),
    ("prev-workspace", "Previous workspace"),
    ("next-workspace", "Next workspace"),
    ("launch-app", "Launch an app"),
    ("prev-window", "Previous app"),
    ("next-window", "Next app"),
    ("volume-up", "Volume up"),
    ("volume-down", "Volume down"),
    ("play-pause", "Play or pause"),
    ("media-next", "Next song"),
    ("media-prev", "Previous song"),
];

pub const GESTURE_ROWS: [(&str, &str, Option<&str>); 10] = [
    (
        "gesture-swipe3-down",
        "Three-finger swipe down",
        Some("Only fires on the desktop: while the overview is up the shell closes it itself"),
    ),
    ("gesture-swipe3-left", "Three-finger swipe left", None),
    ("gesture-swipe3-right", "Three-finger swipe right", None),
    (
        "gesture-hold4",
        "Four-finger tap",
        Some("Tap the touchpad with four fingers to run the action"),
    ),
    ("gesture-swipe4-up", "Four-finger swipe up", None),
    ("gesture-swipe4-down", "Four-finger swipe down", None),
    ("gesture-swipe4-left", "Four-finger swipe left", None),
    ("gesture-swipe4-right", "Four-finger swipe right", None),
    (
        "gesture-pinch-in",
        "Pinch in",
        Some("Fingers drawn together, the pinch shrinking"),
    ),
    (
        "gesture-pinch-out",
        "Pinch out",
        Some("Fingers spread apart, the pinch growing"),
    ),
];

pub const SPEED_DEBOUNCE_MS: u32 = 700;

const NON_GNOME_DESKTOPS: &[&str] = &[
    "kde",
    "plasma",
    "xfce",
    "hyprland",
    "sway",
    "river",
    "niri",
    "lxqt",
    "lxde",
    "mate",
    "cinnamon",
    "x-cinnamon",
    "cosmic",
    "i3",
    "openbox",
    "enlightenment",
    "pantheon",
    "deepin",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub desktop: String,
    pub is_gnome: bool,
    pub is_other_desktop: bool,
    pub session_type: String,
    pub installed: bool,
    pub schema_compiled: bool,
    pub extension_path: Option<String>,
    pub enabled: Option<bool>,
}

impl SessionInfo {
    pub fn detect(schema_available: bool) -> Self {
        let xdg = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        let desktop_low = xdg.to_ascii_lowercase();
        let tokens: Vec<&str> = desktop_low.split(':').filter(|s| !s.is_empty()).collect();
        let is_gnome = tokens.iter().any(|t| t.contains("gnome") || *t == "ubuntu");
        let is_other_desktop = !is_gnome && tokens.iter().any(|t| NON_GNOME_DESKTOPS.contains(t));
        let session_type = std::env::var("XDG_SESSION_TYPE")
            .unwrap_or_else(|_| "wayland".into())
            .to_ascii_lowercase();

        Self {
            desktop: if xdg.is_empty() {
                "unknown".into()
            } else {
                xdg
            },
            is_gnome,
            is_other_desktop,
            session_type,
            installed: schema_available,
            schema_compiled: schema_available,
            extension_path: None,
            enabled: schema_available.then_some(true),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionBanner {
    pub ext_label: &'static str,
    pub pad_applicable: bool,
    pub gest_interactive: bool,
    pub show_qs_group: bool,
    pub err_visible: bool,
    pub err_title: String,
    pub err_subtitle: String,
}

pub fn classify_session_banner(info: &SessionInfo, schema_available: bool) -> SessionBanner {
    if info.is_other_desktop {
        return SessionBanner {
            ext_label: "GNOME only",
            pad_applicable: false,
            gest_interactive: false,
            show_qs_group: false,
            err_visible: true,
            err_title: format!("GNOME Shell features unavailable on {}", info.desktop),
            err_subtitle: "Quick Settings and touchpad extension gestures require GNOME Shell on Wayland. Power profiles, fan curves, and battery limits still work normally on this desktop.".into(),
        };
    }

    if !info.installed && !schema_available {
        return SessionBanner {
            ext_label: "Not installed",
            pad_applicable: true,
            gest_interactive: false,
            show_qs_group: false,
            err_visible: true,
            err_title: "Gestures unavailable".into(),
            err_subtitle: "The asusius-quick shell extension is not installed. Run install.sh or install your distro package, then log out and back in if needed.".into(),
        };
    }

    if info.installed && (!info.schema_compiled || !schema_available) {
        let path = info
            .extension_path
            .as_deref()
            .unwrap_or("the extension folder");
        return SessionBanner {
            ext_label: "Schema missing",
            pad_applicable: true,
            gest_interactive: false,
            show_qs_group: false,
            err_visible: true,
            err_title: "Extension schema not compiled".into(),
            err_subtitle: format!(
                "Found extension files in {path}, but compiled GSettings schemas are missing."
            ),
        };
    }

    if info.session_type == "x11" {
        return SessionBanner {
            ext_label: "Wayland required",
            pad_applicable: true,
            gest_interactive: false,
            show_qs_group: true,
            err_visible: true,
            err_title: "Touchpad gestures require Wayland".into(),
            err_subtitle: "The Quick Settings switcher works on X11, while 3- and 4-finger touchpad gestures require GNOME on Wayland.".into(),
        };
    }

    SessionBanner {
        ext_label: if info.enabled == Some(true) {
            "Active"
        } else {
            "Disabled"
        },
        pad_applicable: true,
        gest_interactive: info.enabled.unwrap_or(true),
        show_qs_group: true,
        err_visible: false,
        err_title: String::new(),
        err_subtitle: String::new(),
    }
}

pub fn lookup_schema(schema_id: &str) -> bool {
    gio::SettingsSchemaSource::default()
        .and_then(|s| s.lookup(schema_id, true))
        .is_some()
}

pub struct GesturesPage {
    root: adw::PreferencesPage,
    ext_pill: gtk4::Label,
    err_row: adw::ActionRow,
    speed_timer: Rc<RefCell<Option<glib::SourceId>>>,
    ctx: PageContext,
}

impl GesturesPage {
    pub fn new(ctx: PageContext) -> Self {
        let speed_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        let quiet = Rc::new(Cell::new(true));

        let pad_ok = lookup_schema(TOUCHPAD_SCHEMA);
        let ext_ok = lookup_schema(EXTENSION_SCHEMA);
        let sess = SessionInfo::detect(ext_ok);
        let banner = classify_session_banner(&sess, ext_ok);

        let g_status = adw::PreferencesGroup::new();
        g_status.set_title(&esc("Desktop & Extension"));
        let ext_row = adw::ActionRow::new();
        ext_row.set_title("asusius-quick GNOME Shell Extension");
        ext_row.set_subtitle(&esc(&format!(
            "Desktop: {} ({})",
            sess.desktop, sess.session_type
        )));
        let ext_pill = pill_label(
            banner.ext_label,
            if banner.err_visible { "warn" } else { "ok" },
        );
        ext_row.add_suffix(&ext_pill);
        g_status.add(&ext_row);

        let err_row = adw::ActionRow::new();
        err_row.set_title(&esc(&banner.err_title));
        err_row.set_subtitle(&esc(&banner.err_subtitle));
        err_row.set_subtitle_lines(0);
        err_row.set_visible(banner.err_visible);
        g_status.add(&err_row);

        // Touchpad standard settings
        let g_pad = adw::PreferencesGroup::new();
        g_pad.set_title("Touchpad");
        g_pad.set_sensitive(pad_ok && banner.pad_applicable);
        if pad_ok {
            let gs = gio::Settings::new(TOUCHPAD_SCHEMA);

            for (key, title) in [
                ("tap-to-click", "Tap to click"),
                ("natural-scroll", "Natural scrolling"),
                ("two-finger-scrolling-enabled", "Two-finger scrolling"),
            ] {
                let sw = adw::SwitchRow::new();
                sw.set_title(title);
                sw.set_active(gs.boolean(key));
                let gs_c = gs.clone();
                let q_c = Rc::clone(&quiet);
                sw.connect_active_notify(move |s| {
                    if !q_c.get() {
                        let _ = gs_c.set_boolean(key, s.is_active());
                    }
                });
                g_pad.add(&sw);
            }

            let spd = adw::SpinRow::with_range(-1.0, 1.0, 0.1);
            spd.set_title("Pointer speed");
            spd.set_digits(1);
            spd.set_value(gs.double("speed"));
            let st_rc = Rc::clone(&speed_timer);
            let gs_sp = gs.clone();
            let q_sp = Rc::clone(&quiet);
            spd.connect_value_notify(move |row| {
                if q_sp.get() {
                    return;
                }
                if let Some(old) = st_rc.borrow_mut().take() {
                    old.remove();
                }
                let val = row.value();
                let g = gs_sp.clone();
                let st_inner = Rc::clone(&st_rc);
                let id = glib::timeout_add_local_once(
                    std::time::Duration::from_millis(u64::from(SPEED_DEBOUNCE_MS)),
                    move || {
                        st_inner.borrow_mut().take();
                        let _ = g.set_double("speed", val);
                    },
                );
                *st_rc.borrow_mut() = Some(id);
            });
            g_pad.add(&spd);
        } else {
            let miss = adw::ActionRow::new();
            miss.set_title("Touchpad GSettings schema unavailable");
            miss.set_subtitle(TOUCHPAD_SCHEMA);
            g_pad.add(&miss);
        }

        // Extension Gestures
        let g_gest = adw::PreferencesGroup::new();
        g_gest.set_title("Touchpad Gestures (asusius-quick)");
        g_gest.set_sensitive(ext_ok && banner.gest_interactive);
        if ext_ok {
            let gs_ext = gio::Settings::new(EXTENSION_SCHEMA);
            let act_titles: Vec<&str> = ACTION_LABELS.iter().map(|(_, t)| *t).collect();
            for (g_key, g_title, g_sub) in GESTURE_ROWS {
                let row = adw::ComboRow::new();
                row.set_title(g_title);
                if let Some(sub) = g_sub {
                    row.set_subtitle(sub);
                    row.set_subtitle_lines(0);
                }
                row.set_model(Some(&gtk4::StringList::new(&act_titles)));
                let cur = gs_ext.string(g_key).to_string();
                let idx = ACTION_LABELS
                    .iter()
                    .position(|(id, _)| *id == cur)
                    .unwrap_or(0);
                row.set_selected(idx as u32);
                let gs_e = gs_ext.clone();
                let q_e = Rc::clone(&quiet);
                row.connect_selected_notify(move |r| {
                    if q_e.get() {
                        return;
                    }
                    if let Some((act_id, _)) = ACTION_LABELS.get(r.selected() as usize) {
                        let _ = gs_e.set_string(g_key, act_id);
                    }
                });
                g_gest.add(&row);
            }
        } else {
            let miss = adw::ActionRow::new();
            miss.set_title("Extension gestures schema not installed");
            miss.set_subtitle(EXTENSION_SCHEMA);
            g_gest.add(&miss);
        }

        quiet.set(false);
        set_pill_tone(
            &ext_pill,
            banner.ext_label,
            if banner.err_visible { "warn" } else { "ok" },
        );

        Self {
            root: prefs_scroll_page(&[&g_status, &g_pad, &g_gest]),
            ext_pill,
            err_row,
            speed_timer,
            ctx,
        }
    }
}

impl Drop for GesturesPage {
    fn drop(&mut self) {
        if let Some(id) = self.speed_timer.borrow_mut().take() {
            id.remove();
        }
    }
}

impl PageWidget for GesturesPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_hidden(&mut self) {
        if let Some(id) = self.speed_timer.borrow_mut().take() {
            id.remove();
        }
    }

    fn on_shown(&mut self) {
        let _ = (&self.ext_pill, &self.err_row, &self.ctx);
    }
}
