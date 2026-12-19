// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Touchpad & GNOME Shell Quick-Settings extension gestures (`gio::Settings` direct bindings):
//! extension gschemas.compiled discovery, async gnome-extensions status/enable, Budgie:GNOME
//! session check, scroll-safe debounced pointer speed Scale with flush on hide, AppResolver
//! launcher picker, and Quick Settings tile hide switches.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::env;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk4::gio::prelude::*;
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{
    a11y_name, action_button, esc, info_row, pill_label, prefs_scroll_page, set_pill_tone,
    PageContext,
};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;

pub const TOUCHPAD_SCHEMA: &str = "org.gnome.desktop.peripherals.touchpad";
pub const EXTENSION_SCHEMA: &str = "org.gnome.shell.extensions.asusius-quick";
pub const EXTENSION_UUID: &str = "asusius-quick@hamza-gouda";

pub const ACTION_LABELS: [(&str, &str); 23] = [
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
    ("volume-mute", "Mute or unmute"),
    ("pause-or-mute", "Pause media, or mute"),
    ("mic-mute", "Mute microphone"),
    ("brightness-up", "Brightness up"),
    ("brightness-down", "Brightness down"),
    ("kbd-brightness-up", "Keyboard brightness up"),
    ("kbd-brightness-down", "Keyboard brightness down"),
    ("cycle-profile", "Cycle power profile"),
    ("play-pause", "Play or pause"),
    ("media-next", "Next song"),
    ("media-prev", "Previous song"),
];

pub const GESTURE_ROWS: [(&str, &str, Option<&str>); 20] = [
    (
        "gesture-swipe3-down",
        "Three-finger swipe down",
        Some("Desktop only; closing the overview uses built-in shell swipes"),
    ),
    ("gesture-swipe3-left", "Three-finger swipe left", None),
    ("gesture-swipe3-right", "Three-finger swipe right", None),
    (
        "gesture-hold4",
        "Four-finger tap",
        Some("Instant via asusiusd evdev when available, or Mutter hold fallback"),
    ),
    (
        "gesture-tap4-double",
        "Four-finger double-tap",
        Some("Requires asusiusd touchpad access; adds a brief tap window when bound"),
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
    (
        "gesture-rotate-cw",
        "Rotate clockwise",
        Some("Twist fingers clockwise; supports stepped volume or brightness"),
    ),
    (
        "gesture-rotate-ccw",
        "Rotate counter-clockwise",
        Some("Twist fingers counter-clockwise; supports stepped volume or brightness"),
    ),
    (
        "gesture-tap5",
        "Five-finger tap",
        Some("Requires asusiusd touchpad access"),
    ),
    ("gesture-swipe5-up", "Five-finger swipe up", None),
    ("gesture-swipe5-down", "Five-finger swipe down", None),
    ("gesture-swipe5-left", "Five-finger swipe left", None),
    ("gesture-swipe5-right", "Five-finger swipe right", None),
    (
        "gesture-pinch5-in",
        "Five-finger pinch in",
        Some("Draw five fingers together; requires asusiusd touchpad access"),
    ),
    (
        "gesture-pinch5-out",
        "Five-finger pinch out",
        Some("Spread five fingers apart; requires asusiusd touchpad access"),
    ),
];

pub const SPEED_DEBOUNCE_MS: u32 = 700;

const CLICK_LABELS: [(&str, &str); 4] = [
    ("default", "Default"),
    ("none", "None"),
    ("areas", "Areas"),
    ("fingers", "Fingers"),
];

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

fn extension_data_dirs() -> Vec<PathBuf> {
    let home = env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let home_data = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local").join("share"));
    let sys_raw =
        env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in std::iter::once(home_data)
        .chain(std::iter::once(home.join(".local").join("share")))
        .chain(env::split_paths(&sys_raw))
    {
        if raw.as_os_str().is_empty() {
            continue;
        }
        let norm = raw.to_string_lossy().trim_end_matches('/').to_string();
        if seen.insert(norm) {
            out.push(raw);
        }
    }
    out
}

fn find_extension_dir() -> Option<PathBuf> {
    for base in extension_data_dirs() {
        let dir = base
            .join("gnome-shell")
            .join("extensions")
            .join(EXTENSION_UUID);
        if dir.is_dir() {
            return Some(dir);
        }
    }
    None
}

thread_local! {
    static EXT_SCHEMA_CACHE: RefCell<Option<Option<gio::SettingsSchemaSource>>> = const { RefCell::new(None) };
}

fn extension_schema_source() -> Option<gio::SettingsSchemaSource> {
    EXT_SCHEMA_CACHE.with(|cell| {
        if let Some(ref cached) = *cell.borrow() {
            return cached.clone();
        }
        let mut found = None;
        for base in extension_data_dirs() {
            let schemas_dir = base
                .join("gnome-shell")
                .join("extensions")
                .join(EXTENSION_UUID)
                .join("schemas");
            if schemas_dir.join("gschemas.compiled").is_file() {
                let default_src = gio::SettingsSchemaSource::default();
                if let Ok(src) = gio::SettingsSchemaSource::from_directory(
                    &schemas_dir,
                    default_src.as_ref(),
                    false,
                ) {
                    found = Some(src);
                    break;
                }
            }
        }
        *cell.borrow_mut() = Some(found.clone());
        found
    })
}

fn open_extension_settings() -> Option<(gio::Settings, gio::SettingsSchema)> {
    if let Some(src) = gio::SettingsSchemaSource::default() {
        if let Some(schema) = src.lookup(EXTENSION_SCHEMA, true) {
            let gs = gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None);
            return Some((gs, schema));
        }
    }
    if let Some(src) = extension_schema_source() {
        if let Some(schema) = src.lookup(EXTENSION_SCHEMA, true) {
            let gs = gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None);
            return Some((gs, schema));
        }
    }
    None
}

fn open_touchpad_settings() -> Option<(gio::Settings, gio::SettingsSchema)> {
    let src = gio::SettingsSchemaSource::default()?;
    let schema = src.lookup(TOUCHPAD_SCHEMA, true)?;
    let gs = gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None);
    Some((gs, schema))
}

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
        let raw_desktop = env::var("XDG_CURRENT_DESKTOP")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| env::var("DESKTOP_SESSION").ok())
            .unwrap_or_default();
        let parts: Vec<&str> = raw_desktop
            .split(':')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let lower: Vec<String> = parts.iter().map(|p| p.to_ascii_lowercase()).collect();
        // Budgie:GNOME sets GNOME for session services, not GNOME Shell.
        let is_gnome = (lower
            .iter()
            .any(|t| t == "gnome" || t == "ubuntu" || t.starts_with("gnome-")))
            && !lower.iter().any(|t| t == "budgie");
        let is_other_desktop = !parts.is_empty()
            && (!is_gnome
                || lower
                    .iter()
                    .any(|t| NON_GNOME_DESKTOPS.contains(&t.as_str())));
        let desktop = if is_gnome && !raw_desktop.is_empty() {
            raw_desktop
        } else if let Some(first) = parts.first() {
            (*first).to_string()
        } else {
            "unknown".into()
        };

        let mut session_type = env::var("XDG_SESSION_TYPE")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if session_type.is_empty() && env::var_os("WAYLAND_DISPLAY").is_some() {
            session_type = "wayland".into();
        }
        if session_type.is_empty() {
            session_type = "unknown".into();
        }

        let ext_dir = find_extension_dir();
        let compiled = ext_dir
            .as_ref()
            .is_some_and(|d| d.join("schemas").join("gschemas.compiled").is_file())
            || schema_available;
        let installed = ext_dir.is_some() || schema_available;

        Self {
            desktop,
            is_gnome,
            is_other_desktop,
            session_type,
            installed,
            schema_compiled: compiled,
            extension_path: ext_dir.map(|p| p.to_string_lossy().into_owned()),
            enabled: (installed && compiled).then_some(true),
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
    if gio::SettingsSchemaSource::default()
        .and_then(|s| s.lookup(schema_id, true))
        .is_some()
    {
        return true;
    }
    if schema_id == EXTENSION_SCHEMA {
        return extension_schema_source()
            .and_then(|s| s.lookup(schema_id, true))
            .is_some();
    }
    false
}

fn speed_text(v: f64) -> String {
    let pct = (v * 100.0).round() as i32;
    if pct > 0 {
        format!("+{pct}%")
    } else if pct < 0 {
        format!("{pct}%")
    } else {
        "Default".into()
    }
}

fn click_label(raw: &str) -> &str {
    CLICK_LABELS
        .iter()
        .find(|(k, _)| *k == raw)
        .map(|(_, l)| *l)
        .unwrap_or(raw)
}

fn action_label(raw: &str) -> &str {
    ACTION_LABELS
        .iter()
        .find(|(k, _)| *k == raw)
        .map(|(_, l)| *l)
        .unwrap_or(raw)
}

fn schema_enum_choices(schema: &gio::SettingsSchema, key: &str) -> Vec<String> {
    if !schema.has_key(key) {
        return Vec::new();
    }
    let skey = schema.key(key);
    let range = skey.range();
    // GSettings range variant is `(sv)`: ("enum", ['a', 'b', ...])
    if let Some((kind, inner)) = range.get::<(String, glib::Variant)>() {
        if kind == "enum" {
            if let Some(arr) = inner.get::<Vec<String>>() {
                return arr;
            }
        }
    }
    Vec::new()
}

fn first_existing_key<'a>(schema: &gio::SettingsSchema, candidates: &[&'a str]) -> Option<&'a str> {
    candidates.iter().copied().find(|k| schema.has_key(k))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GestErrAction {
    None,
    Enable,
    CopyInstall,
}

struct ShellStatusState {
    installed: bool,
    enabled: bool,
    state: String,
    detail: String,
}

struct UiRefs {
    ctx: PageContext,
    on_row: adw::SwitchRow,
    mouse_row: adw::SwitchRow,
    tap_row: adw::SwitchRow,
    natural_row: adw::SwitchRow,
    speed_adj: gtk4::Adjustment,
    speed_scale: gtk4::Scale,
    speed_val: gtk4::Label,
    speed_row: adw::ActionRow,
    click_row: adw::ComboRow,
    pad_err: adw::ActionRow,
    pad_gs: RefCell<Option<(gio::Settings, gio::SettingsSchema)>>,
    click_choices: RefCell<Vec<String>>,

    gest_panel: adw::PreferencesGroup,
    ext_pill: gtk4::Label,
    enable_btn: gtk4::Button,
    enabled_row: adw::SwitchRow,
    bindings_exp: adw::ExpanderRow,
    gesture_rows: RefCell<Vec<(String, adw::ComboRow, Vec<String>)>>,
    app_row: adw::ComboRow,
    app_ids: RefCell<Vec<(String, String)>>,
    gest_err: adw::ActionRow,
    gest_err_btn: gtk4::Button,
    gest_err_action: Cell<GestErrAction>,
    gest_gs: RefCell<Option<(gio::Settings, gio::SettingsSchema)>>,

    qs_group: adw::PreferencesGroup,
    hide_pm_row: adw::SwitchRow,
    hide_nl_row: adw::SwitchRow,
    pm_key: RefCell<Option<String>>,
    nl_key: RefCell<Option<String>>,

    quiet: Cell<bool>,
    speed_timer: RefCell<Option<glib::SourceId>>,
    shell_status: RefCell<Option<ShellStatusState>>,
    gest_interactive: Cell<bool>,
}

pub struct GesturesPage {
    root: adw::PreferencesPage,
    ui: Rc<UiRefs>,
}

impl GesturesPage {
    pub fn new(ctx: PageContext) -> Self {
        let pad_pair = open_touchpad_settings();
        let gest_pair = open_extension_settings();

        // 1. Touchpad group
        let pad_panel = adw::PreferencesGroup::new();
        pad_panel.set_title("Touchpad");

        let on_row = adw::SwitchRow::new();
        on_row.set_title("Touchpad");
        let mouse_row = adw::SwitchRow::new();
        mouse_row.set_title("Turn off when a mouse is connected");
        mouse_row
            .set_subtitle("The built-in touchpad sleeps while an external mouse is plugged in");
        let tap_row = adw::SwitchRow::new();
        tap_row.set_title("Tap to click");
        let natural_row = adw::SwitchRow::new();
        natural_row.set_title("Natural scrolling");
        natural_row.set_subtitle("Content moves the way a finger does, like on a phone");

        let speed_adj = gtk4::Adjustment::new(0.0, -1.0, 1.0, 0.05, 0.25, 0.0);
        let speed_scale = gtk4::Scale::new(gtk4::Orientation::Horizontal, Some(&speed_adj));
        speed_scale.set_draw_value(false);
        speed_scale.set_hexpand(true);
        // Remove scroll controllers so scrolling the PreferencesPage never shifts pointer speed
        let ctrls = speed_scale.observe_controllers();
        let mut to_remove = Vec::new();
        for idx in 0..ctrls.n_items() {
            if let Some(obj) = ctrls.item(idx) {
                if let Ok(sc_ctrl) = obj.downcast::<gtk4::EventControllerScroll>() {
                    to_remove.push(sc_ctrl);
                }
            }
        }
        for c in to_remove {
            speed_scale.remove_controller(&c);
        }
        a11y_name(&speed_scale, "Pointer speed");

        let speed_val = gtk4::Label::new(Some("Default"));
        speed_val.add_css_class("numeric");
        speed_val.add_css_class("dim-label");
        speed_val.set_xalign(1.0);
        speed_val.set_valign(gtk4::Align::Center);

        let slider_col = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        slider_col.set_hexpand(true);
        slider_col.append(&speed_scale);
        let scale_marks = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        for (lbl_txt, align) in [
            ("Slower", gtk4::Align::Start),
            ("Default", gtk4::Align::Center),
            ("Faster", gtk4::Align::End),
        ] {
            let l = gtk4::Label::new(Some(lbl_txt));
            l.add_css_class("caption");
            l.add_css_class("dim-label");
            l.set_hexpand(true);
            l.set_halign(align);
            scale_marks.append(&l);
        }
        slider_col.append(&scale_marks);

        let speed_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        speed_box.set_valign(gtk4::Align::Center);
        speed_box.set_size_request(210, -1);
        speed_box.append(&speed_val);
        speed_box.append(&slider_col);

        let speed_row = adw::ActionRow::new();
        speed_row.set_title("Pointer speed");
        speed_row.set_subtitle("Adjust pointer speed.");
        speed_row.add_suffix(&speed_box);

        let click_row = adw::ComboRow::new();
        click_row.set_title("Click method");
        click_row.set_subtitle("What a press in the button area does");

        let pad_err = info_row(
            "Touchpad settings unavailable",
            "Could not open your desktop touchpad settings, so these controls are off.",
            "dialog-warning-symbolic",
        );
        pad_err.set_visible(false);

        pad_panel.add(&on_row);
        pad_panel.add(&mouse_row);
        pad_panel.add(&tap_row);
        pad_panel.add(&natural_row);
        pad_panel.add(&speed_row);
        pad_panel.add(&click_row);
        pad_panel.add(&pad_err);

        // 2. Gestures group
        let gest_panel = adw::PreferencesGroup::new();
        gest_panel.set_title("Gestures");
        gest_panel.set_description(Some("Custom swipes can override desktop gestures."));

        let ext_row = adw::ActionRow::new();
        ext_row.set_title("Shell extension");
        ext_row.set_subtitle("Quick-settings tile that runs the gestures");
        let ext_pill = pill_label("Checking…", "dim");
        let enable_btn = action_button("Enable", "suggested-action", None);
        enable_btn.set_visible(false);
        ext_row.add_suffix(&ext_pill);
        ext_row.add_suffix(&enable_btn);
        gest_panel.add(&ext_row);

        let enabled_row = adw::SwitchRow::new();
        enabled_row.set_title("Gestures enabled");
        enabled_row.set_subtitle("Run the selected action after each configured gesture");
        gest_panel.add(&enabled_row);

        let bindings_exp = adw::ExpanderRow::new();
        bindings_exp.set_title("Gesture bindings");
        bindings_exp.set_subtitle("Swipes, pinches, rotation, and 4/5-finger taps");
        bindings_exp.set_expanded(false);
        gest_panel.add(&bindings_exp);

        let app_row = adw::ComboRow::new();
        app_row.set_title("App to launch");
        app_row.set_subtitle("Used by gestures set to “Launch an app”");
        app_row.set_model(Some(&gtk4::StringList::new(&["None"])));

        let gest_err = info_row("Gestures unavailable", "", "dialog-warning-symbolic");
        gest_err.set_visible(false);
        let gest_err_btn = action_button("Enable extension", "suggested-action", None);
        gest_err_btn.set_visible(false);
        gest_err.add_suffix(&gest_err_btn);

        // 3. Quick Settings group
        let qs_group = adw::PreferencesGroup::new();
        qs_group.set_title("Quick Settings");
        qs_group.set_description(Some(
            "What the shell extension does to the Quick Settings panel",
        ));

        let hide_pm_row = adw::SwitchRow::new();
        hide_pm_row.set_title("Hide GNOME's Power Mode tile");
        hide_pm_row.set_subtitle(
            "Asusius already includes a Power Mode toggle that updates your hardware profile directly, avoiding duplicate buttons in Quick Settings",
        );
        hide_pm_row.set_subtitle_lines(0);
        qs_group.add(&hide_pm_row);

        let hide_nl_row = adw::SwitchRow::new();
        hide_nl_row.set_title("Hide GNOME's Night Light tile");
        hide_nl_row.set_subtitle(
            "Keeps the Quick Settings menu tidy while this extension runs; Night Light keeps working from GNOME Settings",
        );
        hide_nl_row.set_subtitle_lines(0);
        qs_group.set_margin_bottom(18);
        qs_group.add(&hide_nl_row);

        let ui = Rc::new(UiRefs {
            ctx,
            on_row: on_row.clone(),
            mouse_row: mouse_row.clone(),
            tap_row: tap_row.clone(),
            natural_row: natural_row.clone(),
            speed_adj: speed_adj.clone(),
            speed_scale,
            speed_val,
            speed_row,
            click_row: click_row.clone(),
            pad_err,
            pad_gs: RefCell::new(pad_pair),
            click_choices: RefCell::new(Vec::new()),
            gest_panel: gest_panel.clone(),
            ext_pill,
            enable_btn: enable_btn.clone(),
            enabled_row: enabled_row.clone(),
            bindings_exp: bindings_exp.clone(),
            gesture_rows: RefCell::new(Vec::new()),
            app_row: app_row.clone(),
            app_ids: RefCell::new(vec![(String::new(), "None".into())]),
            gest_err,
            gest_err_btn: gest_err_btn.clone(),
            gest_err_action: Cell::new(GestErrAction::None),
            gest_gs: RefCell::new(gest_pair),
            qs_group: qs_group.clone(),
            hide_pm_row: hide_pm_row.clone(),
            hide_nl_row: hide_nl_row.clone(),
            pm_key: RefCell::new(None),
            nl_key: RefCell::new(None),
            quiet: Cell::new(true),
            speed_timer: RefCell::new(None),
            shell_status: RefCell::new(None),
            gest_interactive: Cell::new(false),
        });

        ensure_gesture_rows(&ui);
        ui.bindings_exp.add_row(&ui.app_row);
        ui.gest_panel.add(&ui.gest_err);

        let ui_err_btn = Rc::downgrade(&ui);
        gest_err_btn.connect_clicked(move |btn| {
            let Some(u) = ui_err_btn.upgrade() else {
                return;
            };
            match u.gest_err_action.get() {
                GestErrAction::Enable => {
                    btn.set_sensitive(false);
                    u.enable_btn.set_sensitive(false);
                    u.ctx.hub.send(GuiCommand::EnableExtension);
                }
                GestErrAction::CopyInstall => {
                    btn.clipboard().set_text("./install.sh");
                    (u.ctx.toast)("Copied install command (./install.sh)");
                }
                GestErrAction::None => {}
            }
        });

        // Wire touchpad signals
        let ui_se1 = Rc::downgrade(&ui);
        on_row.connect_active_notify(move |_| {
            if let Some(u) = ui_se1.upgrade() {
                on_send_events(&u);
            }
        });
        let ui_se2 = Rc::downgrade(&ui);
        mouse_row.connect_active_notify(move |_| {
            if let Some(u) = ui_se2.upgrade() {
                on_send_events(&u);
            }
        });

        let ui_tap = Rc::downgrade(&ui);
        tap_row.connect_active_notify(move |r| {
            let Some(u) = ui_tap.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let on = r.is_active();
            let gs_opt = u.pad_gs.borrow().as_ref().map(|(g, _)| g.clone());
            if let Some(gs) = gs_opt {
                if let Err(e) = gs.set_boolean("tap-to-click", on) {
                    (u.ctx.toast)(&format!("Failed to update tap to click: {e}"));
                    refresh_all(&u);
                } else {
                    (u.ctx.toast)(if on {
                        "Tap to click on"
                    } else {
                        "Tap to click off"
                    });
                }
            }
        });

        let ui_nat = Rc::downgrade(&ui);
        natural_row.connect_active_notify(move |r| {
            let Some(u) = ui_nat.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let on = r.is_active();
            let gs_opt = u.pad_gs.borrow().as_ref().map(|(g, _)| g.clone());
            if let Some(gs) = gs_opt {
                if let Err(e) = gs.set_boolean("natural-scroll", on) {
                    (u.ctx.toast)(&format!("Failed to update natural scrolling: {e}"));
                    refresh_all(&u);
                } else {
                    (u.ctx.toast)(if on {
                        "Natural scrolling on"
                    } else {
                        "Natural scrolling off"
                    });
                }
            }
        });

        let ui_sp = Rc::downgrade(&ui);
        speed_adj.connect_value_changed(move |adj| {
            let Some(u) = ui_sp.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let v = adj.value().clamp(-1.0, 1.0);
            u.speed_val.set_label(&speed_text(v));
            schedule_speed_commit(&u);
        });

        let ui_clk = Rc::downgrade(&ui);
        click_row.connect_selected_notify(move |r| {
            let Some(u) = ui_clk.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let idx = r.selected() as usize;
            let val_opt = u.click_choices.borrow().get(idx).cloned();
            let gs_opt = u.pad_gs.borrow().as_ref().map(|(g, _)| g.clone());
            if let (Some(val), Some(gs)) = (val_opt, gs_opt) {
                if let Err(e) = gs.set_string("click-method", &val) {
                    (u.ctx.toast)(&format!("Failed to update click method: {e}"));
                    refresh_all(&u);
                } else {
                    (u.ctx.toast)(&format!("Click method set to {}", click_label(&val)));
                }
            }
        });

        // Wire extension enable button
        let ui_en_btn = Rc::downgrade(&ui);
        enable_btn.connect_clicked(move |btn| {
            let Some(u) = ui_en_btn.upgrade() else { return };
            btn.set_sensitive(false);
            u.ctx.hub.send(GuiCommand::EnableExtension);
        });

        // Wire gestures enabled switch
        let ui_ge = Rc::downgrade(&ui);
        enabled_row.connect_active_notify(move |r| {
            let Some(u) = ui_ge.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let on = r.is_active();
            let gs_opt = u.gest_gs.borrow().as_ref().map(|(g, _)| g.clone());
            if let Some(gs) = gs_opt {
                if let Err(e) = gs.set_boolean("gesture-enabled", on) {
                    (u.ctx.toast)(&format!("Failed to toggle gestures: {e}"));
                    refresh_all(&u);
                } else {
                    update_gesture_sensitivity(&u);
                    (u.ctx.toast)(if on { "Gestures on" } else { "Gestures off" });
                }
            }
        });

        // Wire App to launch ComboRow
        let ui_app = Rc::downgrade(&ui);
        app_row.connect_selected_notify(move |r| {
            let Some(u) = ui_app.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let idx = r.selected() as usize;
            let chosen = u.app_ids.borrow().get(idx).cloned();
            let gs_opt = u.gest_gs.borrow().as_ref().map(|(g, _)| g.clone());
            if let (Some((app_id, name)), Some(gs)) = (chosen, gs_opt) {
                if let Err(e) = gs.set_string("gesture-launch-app", &app_id) {
                    (u.ctx.toast)(&format!("Failed to set app: {e}"));
                    refresh_all(&u);
                } else if app_id.is_empty() {
                    (u.ctx.toast)("Launch app gesture does nothing");
                } else {
                    (u.ctx.toast)(&format!("Launch app gesture starts {name}"));
                }
            }
        });

        // Wire Quick Settings switches
        let ui_pm = Rc::downgrade(&ui);
        hide_pm_row.connect_active_notify(move |r| {
            let Some(u) = ui_pm.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let on = r.is_active();
            let key_opt = u.pm_key.borrow().clone();
            let gs_opt = u.gest_gs.borrow().as_ref().map(|(g, _)| g.clone());
            if let (Some(key), Some(gs)) = (key_opt, gs_opt) {
                if let Err(e) = gs.set_boolean(&key, on) {
                    (u.ctx.toast)(&format!("Failed to update Power Mode tile setting: {e}"));
                    refresh_all(&u);
                } else {
                    (u.ctx.toast)(if on {
                        "GNOME's Power Mode tile hidden"
                    } else {
                        "GNOME's Power Mode tile shown"
                    });
                }
            }
        });

        let ui_nl = Rc::downgrade(&ui);
        hide_nl_row.connect_active_notify(move |r| {
            let Some(u) = ui_nl.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let on = r.is_active();
            let key_opt = u.nl_key.borrow().clone();
            let gs_opt = u.gest_gs.borrow().as_ref().map(|(g, _)| g.clone());
            if let (Some(key), Some(gs)) = (key_opt, gs_opt) {
                if let Err(e) = gs.set_boolean(&key, on) {
                    (u.ctx.toast)(&format!("Failed to update Night Light tile setting: {e}"));
                    refresh_all(&u);
                } else {
                    (u.ctx.toast)(if on {
                        "GNOME's Night Light tile hidden"
                    } else {
                        "GNOME's Night Light tile shown"
                    });
                }
            }
        });

        ui.quiet.set(false);
        refresh_all(&ui);

        Self {
            root: prefs_scroll_page(&[&pad_panel, &gest_panel, &qs_group]),
            ui,
        }
    }
}

impl Drop for GesturesPage {
    fn drop(&mut self) {
        if let Some(id) = self.ui.speed_timer.borrow_mut().take() {
            id.remove();
        }
    }
}

impl PageWidget for GesturesPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        refresh_all(&self.ui);
        self.ui.ctx.hub.send(GuiCommand::CheckExtensionStatus);
    }

    fn on_hidden(&mut self) {
        // Flush pending debounced pointer speed write on hide
        if let Some(id) = self.ui.speed_timer.borrow_mut().take() {
            id.remove();
            commit_speed_now(&self.ui);
        }
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        if let GuiEvent::ExtensionStatusLoaded {
            installed,
            enabled,
            state,
            detail,
        } = ev
        {
            *self.ui.shell_status.borrow_mut() = Some(ShellStatusState {
                installed: *installed,
                enabled: *enabled,
                state: state.clone(),
                detail: detail.clone(),
            });
            self.ui.enable_btn.set_sensitive(true);
            refresh_all(&self.ui);
        }
    }
}

fn ensure_gesture_rows(ui: &Rc<UiRefs>) {
    if !ui.gesture_rows.borrow().is_empty() {
        return;
    }
    let schema_opt = ui.gest_gs.borrow().as_ref().map(|(_, s)| s.clone());
    let Some(schema) = schema_opt else {
        return;
    };

    let mut rows = Vec::new();
    for (g_key, g_title, g_sub) in GESTURE_ROWS {
        if !schema.has_key(g_key) {
            continue;
        }
        let mut choices = schema_enum_choices(&schema, g_key);
        if choices.is_empty() {
            choices = ACTION_LABELS
                .iter()
                .map(|(id, _)| (*id).to_string())
                .collect();
        }
        let labels: Vec<&str> = choices.iter().map(|c| action_label(c)).collect();
        let row = adw::ComboRow::new();
        row.set_title(g_title);
        if let Some(sub) = g_sub {
            row.set_subtitle(sub);
            row.set_subtitle_lines(0);
        }
        row.set_model(Some(&gtk4::StringList::new(&labels)));

        let ui_w = Rc::downgrade(ui);
        let key_owned = g_key.to_string();
        let title_owned = g_title.to_string();
        let choices_c = choices.clone();
        row.connect_selected_notify(move |r| {
            let Some(u) = ui_w.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let idx = r.selected() as usize;
            let action = choices_c.get(idx).map(String::as_str).unwrap_or("none");
            let gs_opt = u.gest_gs.borrow().as_ref().map(|(g, _)| g.clone());
            if let Some(gs) = gs_opt {
                if let Err(e) = gs.set_string(&key_owned, action) {
                    (u.ctx.toast)(&format!("Failed to update {title_owned}: {e}"));
                    refresh_all(&u);
                } else {
                    (u.ctx.toast)(&format!("{title_owned} set to {}", action_label(action)));
                }
            }
        });
        ui.bindings_exp.add_row(&row);
        rows.push((g_key.to_string(), row, choices));
    }
    *ui.gesture_rows.borrow_mut() = rows;
}

fn schedule_speed_commit(ui: &Rc<UiRefs>) {
    if let Some(old) = ui.speed_timer.borrow_mut().take() {
        old.remove();
    }
    let ui_w = Rc::downgrade(ui);
    let id = glib::timeout_add_local_once(
        std::time::Duration::from_millis(u64::from(SPEED_DEBOUNCE_MS)),
        move || {
            let Some(u) = ui_w.upgrade() else { return };
            u.speed_timer.borrow_mut().take();
            commit_speed_now(&u);
        },
    );
    *ui.speed_timer.borrow_mut() = Some(id);
}

fn commit_speed_now(ui: &Rc<UiRefs>) {
    let gs_opt = ui.pad_gs.borrow().as_ref().map(|(g, _)| g.clone());
    let Some(gs) = gs_opt else {
        return;
    };
    let v = ui.speed_adj.value().clamp(-1.0, 1.0);
    if (gs.double("speed") - v).abs() < 1e-6 {
        return;
    }
    if let Err(e) = gs.set_double("speed", v) {
        (ui.ctx.toast)(&format!("Failed to set touchpad speed: {e}"));
        refresh_all(ui);
    } else {
        (ui.ctx.toast)(&format!("Touchpad speed {}", speed_text(v)));
    }
}

fn on_send_events(ui: &Rc<UiRefs>) {
    if ui.quiet.get() {
        return;
    }
    let gs_opt = ui.pad_gs.borrow().as_ref().map(|(g, _)| g.clone());
    let Some(gs) = gs_opt else {
        return;
    };
    let value = if !ui.on_row.is_active() {
        "disabled"
    } else if ui.mouse_row.is_active() {
        "disabled-on-external-mouse"
    } else {
        "enabled"
    };
    if gs.string("send-events") == value {
        return;
    }
    if let Err(e) = gs.set_string("send-events", value) {
        (ui.ctx.toast)(&format!("Failed to update touchpad state: {e}"));
        refresh_all(ui);
    } else {
        ui.mouse_row.set_sensitive(value != "disabled");
        let msg = match value {
            "disabled-on-external-mouse" => "Touchpad off while a mouse is connected",
            "enabled" => "Touchpad on",
            _ => "Touchpad off",
        };
        (ui.ctx.toast)(msg);
    }
}

fn update_gesture_sensitivity(ui: &Rc<UiRefs>) {
    let schema_ok = ui.gest_gs.borrow().is_some();
    let allowed = schema_ok && ui.gest_interactive.get();
    let live = allowed && ui.enabled_row.is_active();
    ui.enabled_row.set_sensitive(allowed);
    ui.bindings_exp.set_sensitive(live);
    for (_, row, _) in ui.gesture_rows.borrow().iter() {
        row.set_sensitive(live);
    }
    ui.app_row.set_sensitive(live);
    ui.hide_pm_row.set_sensitive(allowed);
    ui.hide_nl_row.set_sensitive(allowed);
}

fn refresh_all(ui: &Rc<UiRefs>) {
    if ui.pad_gs.borrow().is_none() {
        *ui.pad_gs.borrow_mut() = open_touchpad_settings();
    }
    if ui.gest_gs.borrow().is_none() {
        *ui.gest_gs.borrow_mut() = open_extension_settings();
        if ui.gest_gs.borrow().is_some() {
            ensure_gesture_rows(ui);
            ui.bindings_exp.remove(&ui.app_row);
            ui.bindings_exp.add_row(&ui.app_row);
        }
    }

    let schema_available = ui.gest_gs.borrow().is_some();
    let info = SessionInfo::detect(schema_available);
    let base_banner = classify_session_banner(&info, schema_available);

    // Refine banner with async gnome-extensions info when available
    let (ext_label, ext_tone, show_enable, gest_interactive, show_qs, err_vis, err_title, err_sub) = {
        let ss = ui.shell_status.borrow();
        if info.is_other_desktop || !info.installed || !info.schema_compiled || !schema_available {
            (
                base_banner.ext_label,
                if base_banner.err_visible {
                    "warn"
                } else {
                    "ok"
                },
                false,
                base_banner.gest_interactive,
                base_banner.show_qs_group,
                base_banner.err_visible,
                base_banner.err_title.clone(),
                base_banner.err_subtitle.clone(),
            )
        } else if let Some(ref st) = *ss {
            let low_det = st.detail.to_ascii_lowercase();
            let state_up = st.state.to_ascii_uppercase();
            let x11 = info.session_type == "x11";
            if !st.installed
                && (low_det.contains("does not exist") || low_det.contains("not found"))
            {
                (
                    "Relogin required",
                    "warn",
                    false,
                    false,
                    false,
                    true,
                    "Restart GNOME Shell session".into(),
                    "Extension files are installed, but GNOME Shell has not discovered them yet. Log out and back in, then open Asusius again.".into(),
                )
            } else if state_up == "ERROR" {
                (
                    "Error",
                    "err",
                    false,
                    false,
                    false,
                    true,
                    "Shell extension failed to load".into(),
                    if st.detail.is_empty() {
                        format!("Check journalctl for gnome-shell or run gnome-extensions info {EXTENSION_UUID}.")
                    } else {
                        st.detail.clone()
                    },
                )
            } else if state_up == "OUT_OF_DATE" {
                (
                    "Out of date",
                    "warn",
                    false,
                    false,
                    false,
                    true,
                    "Shell version mismatch".into(),
                    "The installed extension metadata does not match this GNOME Shell version. Update Asusius or reinstall the extension.".into(),
                )
            } else if st.installed
                && !st.enabled
                && (state_up.contains("INACTIVE")
                    || state_up.contains("DISABLED")
                    || state_up == "INITIALIZED")
            {
                (
                    "Disabled",
                    "warn",
                    true,
                    true,
                    true,
                    true,
                    "Shell extension is disabled".into(),
                    "Click Enable above to activate the asusius-quick GNOME Shell extension without leaving Asusius.".into(),
                )
            } else if x11 {
                (
                    "Active (X11)",
                    "warn",
                    false,
                    false,
                    true,
                    true,
                    "Touchpad gestures require Wayland".into(),
                    "The Quick Settings switcher works on X11, while 3- and 4-finger touchpad gestures only run in a GNOME Wayland session.".into(),
                )
            } else if st.enabled {
                (
                    "Active",
                    "ok",
                    false,
                    true,
                    true,
                    false,
                    String::new(),
                    String::new(),
                )
            } else {
                (
                    "Installed",
                    "ok",
                    false,
                    true,
                    true,
                    false,
                    String::new(),
                    String::new(),
                )
            }
        } else {
            (
                base_banner.ext_label,
                if base_banner.err_visible {
                    "warn"
                } else {
                    "ok"
                },
                false,
                base_banner.gest_interactive,
                base_banner.show_qs_group,
                base_banner.err_visible,
                base_banner.err_title.clone(),
                base_banner.err_subtitle.clone(),
            )
        }
    };

    ui.quiet.set(true);

    // Hydrate Touchpad
    let pad_ok = base_banner.pad_applicable && ui.pad_gs.borrow().is_some();
    ui.on_row.set_sensitive(pad_ok);
    ui.mouse_row.set_sensitive(pad_ok);
    ui.tap_row.set_sensitive(pad_ok);
    ui.natural_row.set_sensitive(pad_ok);
    ui.speed_row.set_sensitive(pad_ok);
    ui.speed_scale.set_sensitive(pad_ok);
    ui.click_row.set_sensitive(pad_ok);

    if !base_banner.pad_applicable {
        ui.pad_err.set_title("Touchpad settings apply to GNOME");
        ui.pad_err.set_subtitle(&esc(&format!(
            "You are running {}. Touchpad settings here use GNOME's desktop schema and do not affect {}; configure your touchpad in your desktop settings instead.",
            info.desktop, info.desktop
        )));
        ui.pad_err.set_visible(true);
    } else if let Some((ref gs, ref schema)) = *ui.pad_gs.borrow() {
        ui.pad_err.set_visible(false);
        let se = gs.string("send-events");
        ui.on_row.set_active(se != "disabled");
        ui.mouse_row.set_active(se == "disabled-on-external-mouse");
        ui.mouse_row.set_sensitive(se != "disabled");
        ui.tap_row.set_active(gs.boolean("tap-to-click"));
        ui.natural_row.set_active(gs.boolean("natural-scroll"));
        let sp = gs.double("speed").clamp(-1.0, 1.0);
        ui.speed_adj.set_value(sp);
        ui.speed_val.set_label(&speed_text(sp));

        let mut choices = schema_enum_choices(schema, "click-method");
        if choices.is_empty() {
            choices = CLICK_LABELS.iter().map(|(k, _)| (*k).to_string()).collect();
        }
        let lbls: Vec<&str> = choices.iter().map(|c| click_label(c)).collect();
        ui.click_row.set_model(Some(&gtk4::StringList::new(&lbls)));
        let cur_click = gs.string("click-method").to_string();
        let sel_c = choices.iter().position(|c| c == &cur_click).unwrap_or(0);
        ui.click_row.set_selected(sel_c as u32);
        *ui.click_choices.borrow_mut() = choices;
    } else {
        ui.pad_err.set_title("Touchpad settings unavailable");
        ui.pad_err.set_subtitle(
            "The desktop's touchpad schema could not be read, so the controls are off. Restart Asusius to try again.",
        );
        ui.pad_err.set_visible(true);
    }

    // Hydrate Extension banner + gestures + QS group
    if env::var_os("ASUSIUS_FAKE_WORLD").is_none() {
        let evdev_sub = match asusius_sys::touchpad_evdev::discover_touchpad(
            Path::new("/sys"),
            Path::new("/dev"),
        ) {
            Some(info) if info.readable => {
                format!(
                    "Swipes, pinches, rotation, and instant 4/5-finger gestures ({})",
                    info.name
                )
            }
            Some(_) => {
                "Add user to the input group for instant 4-finger tap and 5-finger gestures".into()
            }
            None => "Swipes, pinches, rotation, and four-finger tap".into(),
        };
        ui.bindings_exp.set_subtitle(&esc(&evdev_sub));
    }
    set_pill_tone(&ui.ext_pill, ext_label, ext_tone);
    ui.enable_btn.set_visible(show_enable);
    ui.gest_err.set_visible(err_vis);
    if err_vis {
        ui.gest_err.set_title(&esc(&err_title));
        ui.gest_err.set_subtitle(&esc(&err_sub));
    }
    let err_action = if show_enable {
        ui.gest_err_btn.set_label("Enable extension");
        ui.gest_err_btn.set_sensitive(true);
        GestErrAction::Enable
    } else if err_vis && !info.is_other_desktop && (!info.installed || !schema_available) {
        ui.gest_err_btn.set_label("Copy install steps");
        ui.gest_err_btn.set_sensitive(true);
        GestErrAction::CopyInstall
    } else {
        GestErrAction::None
    };
    ui.gest_err_action.set(err_action);
    ui.gest_err_btn
        .set_visible(err_action != GestErrAction::None);
    ui.gest_interactive.set(gest_interactive);

    if let Some((ref gs, ref schema)) = *ui.gest_gs.borrow() {
        if base_banner.pad_applicable {
            ui.enabled_row.set_active(gs.boolean("gesture-enabled"));
            for (key, row, choices) in ui.gesture_rows.borrow().iter() {
                let cur = gs.string(key).to_string();
                let pos = choices.iter().position(|c| c == &cur).unwrap_or(0);
                row.set_selected(pos as u32);
            }

            // Populate Launch App picker via AppResolver
            let cur_app = gs.string("gesture-launch-app").to_string();
            let mut apps: Vec<(String, String)> = vec![(String::new(), "None".into())];
            let mut seen = BTreeSet::new();
            for ra in ui.ctx.app_resolver.all_launchable_apps() {
                if let Some(did) = ra.desktop_id {
                    if seen.insert(did.clone()) {
                        apps.push((did, ra.display_name));
                    }
                }
            }
            if !cur_app.is_empty() && !seen.contains(&cur_app) {
                apps.push((cur_app.clone(), cur_app.clone()));
            }
            if *ui.app_ids.borrow() != apps {
                let app_labels: Vec<&str> = apps.iter().map(|(_, n)| n.as_str()).collect();
                ui.app_row
                    .set_model(Some(&gtk4::StringList::new(&app_labels)));
                *ui.app_ids.borrow_mut() = apps.clone();
            }
            let sel_app = apps.iter().position(|(id, _)| id == &cur_app).unwrap_or(0);
            ui.app_row.set_selected(sel_app as u32);

            // Quick Settings keys
            let pm_k = first_existing_key(schema, &["hide-power-mode", "hide-power-mode-tile"]);
            let nl_k = first_existing_key(schema, &["hide-night-light", "hide-night-light-tile"]);
            *ui.pm_key.borrow_mut() = pm_k.map(ToString::to_string);
            *ui.nl_key.borrow_mut() = nl_k.map(ToString::to_string);
            ui.hide_pm_row.set_visible(pm_k.is_some());
            if let Some(k) = pm_k {
                ui.hide_pm_row.set_active(gs.boolean(k));
            }
            ui.hide_nl_row.set_visible(nl_k.is_some());
            if let Some(k) = nl_k {
                ui.hide_nl_row.set_active(gs.boolean(k));
            }
            ui.qs_group
                .set_visible(show_qs && (pm_k.is_some() || nl_k.is_some()));
        } else {
            ui.enabled_row.set_active(false);
            ui.qs_group.set_visible(false);
        }
    } else {
        ui.enabled_row.set_active(false);
        ui.qs_group.set_visible(false);
    }

    ui.quiet.set(false);
    update_gesture_sensitivity(ui);
    let _ = Path::new("."); // keep Path import cleanly used if needed
}
