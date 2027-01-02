// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Main `AdwApplicationWindow` shell, 4 responsive breakpoints, lazy page builder,
//! 30 s page-parking timer with state preservation, interactive header controls,
//! IPC push reactivity, QuickJump (`Ctrl+K`), and `ShortcutsWindow`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use asusius_core::config::{config_path, AppConfig, ConfigPatch};
use asusius_core::ipc::IpcEventKind;
use asusius_core::models::{CapStatus, Capability, Profile};
use asusius_core::quirks::DmiInfo;
use asusius_sys::procs::ProcEntry;
use asusius_sys::sampler::{AppMemoryRow, StaticSystemInfo, TelemetrySnapshot};
use asusius_sys::updates_runner::{read_updates_cache, UpdatesReport};
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::app_info::AppResolver;
use crate::pages::{build_page, esc, PageContext};
use crate::prefs::{load_prefs, save_prefs, UiPrefs};
use crate::runtime::{DaemonStatus, GuiBackendHub, GuiCommand, GuiEvent};
use crate::theme::{app_icon_texture, ThemeStyles, APP_ID};
use crate::viewmodels::{
    battery_icon_name, find_nav_entry, gpu_sidebar_label, gpu_vendor_title, nav_section_heading,
    power_state_text, profile_display_info, NavSection, NAV_ENTRIES,
};

pub const PARK_AFTER_S: u64 = 30;
pub const MAX_LIVE_PAGES: usize = 2;

pub trait PageWidget {
    fn widget(&self) -> gtk4::Widget;
    fn can_park(&self) -> bool {
        true
    }
    fn wants_processes(&self) -> bool {
        false
    }
    fn wants_vmstat(&self) -> bool {
        false
    }
    fn on_shown(&mut self) {}
    fn on_hidden(&mut self) {}
    fn on_disposed(&mut self) {}
    fn on_telemetry(&mut self, _snap: &TelemetrySnapshot, _temp_unit: &str) {}
    fn on_static_info(&mut self, _info: &StaticSystemInfo) {}
    fn on_processes(&mut self, _procs: &[ProcEntry], _apps: &[AppMemoryRow]) {}
    fn on_daemon_status(&mut self, _status: &DaemonStatus) {}
    fn on_event(&mut self, _ev: &GuiEvent) {}
    fn on_breakpoint(&mut self, _level: u8) {}
    fn on_temp_unit_changed(&mut self, _unit: &str) {}
    fn on_refresh(&mut self) {}
    fn save_state(&self) -> Option<serde_json::Value> {
        None
    }
    fn restore_state(&mut self, _state: serde_json::Value) {}
    fn has_unsaved_changes(&self) -> bool {
        false
    }
    fn discard_unsaved_changes(&mut self) {}
}

struct WindowState {
    window: adw::ApplicationWindow,
    stack: gtk4::Stack,
    toast_overlay: adw::ToastOverlay,
    split_view: adw::OverlaySplitView,
    sidebar_list: gtk4::ListBox,
    system_list: gtk4::ListBox,
    sidebar_scroll: gtk4::ScrolledWindow,
    row_titles: HashMap<String, gtk4::Label>,
    page_titles: HashMap<String, String>,
    row_by_key: HashMap<String, gtk4::ListBoxRow>,
    graphics_row: Option<gtk4::ListBoxRow>,
    graphics_chevron: Option<gtk4::Image>,
    graphics_revealers: Vec<(String, gtk4::Revealer)>,
    graphics_expanded: Rc<Cell<bool>>,
    updates_badge: gtk4::Label,
    updates_hdr_btn: gtk4::Button,
    updates_hdr_label: gtk4::Label,
    header_title: adw::WindowTitle,
    profile_chip: gtk4::MenuButton,
    profile_icon: gtk4::Image,
    profile_label: gtk4::Label,
    pw_btn: gtk4::Button,
    pw_icon: gtk4::Image,
    pw_label: gtk4::Label,
    bps: [adw::Breakpoint; 4],
    pages: HashMap<String, Box<dyn PageWidget>>,
    parked_states: HashMap<String, serde_json::Value>,
    park_timers: HashMap<String, glib::SourceId>,
    lru_order: Vec<String>,
    active_key: String,
    prefs: UiPrefs,
    hub: Rc<GuiBackendHub>,
    app_resolver: Rc<AppResolver>,
    app: adw::Application,
    last_static: Option<StaticSystemInfo>,
    last_status: Option<DaemonStatus>,
    last_telemetry: Option<TelemetrySnapshot>,
    last_dmi: Option<DmiInfo>,
    last_caps: Option<BTreeMap<Capability, CapStatus>>,
    last_updates: Option<UpdatesReport>,
    last_services_sys: Option<Vec<asusius_sys::services::ServiceUnit>>,
    bypass_unsaved_prompt: bool,
    suppress_row_select: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteKind {
    Page(&'static str),
    Action(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteEntry {
    pub id: String,
    pub title: &'static str,
    pub keywords: &'static str,
    pub badge: &'static str,
    pub icon_name: &'static str,
    pub kind: PaletteKind,
}

const PALETTE_ACTIONS: [(&str, &str, &str, &str); 17] = [
    (
        "profile:quiet",
        "Set profile: Quiet",
        "quiet profile silent cool low power",
        "power-profile-power-saver-symbolic",
    ),
    (
        "profile:balanced",
        "Set profile: Balanced",
        "balanced profile normal default",
        "power-profile-balanced-symbolic",
    ),
    (
        "profile:performance",
        "Set profile: Performance",
        "performance turbo fast boost gaming profile",
        "power-profile-performance-symbolic",
    ),
    (
        "charge:80",
        "Battery charge limit: 80%",
        "charge limit 80 battery health lifespan",
        "battery-level-80-symbolic",
    ),
    (
        "charge:100",
        "Battery charge limit: 100%",
        "charge limit 100 full trip",
        "battery-level-100-symbolic",
    ),
    (
        "charge:oneshot",
        "Battery: Charge to 100% once",
        "charge oneshot full 100 once trip battery",
        "battery-full-charged-symbolic",
    ),
    (
        "updates:check",
        "Check for system updates",
        "updates check apt snap flatpak fwupd",
        "software-update-available-symbolic",
    ),
    (
        "dgpu:culprits",
        "Find GPU users",
        "nvidia gpu dgpu wake culprit d3cold users",
        "video-display-symbolic",
    ),
    (
        "about:copy",
        "Copy redacted diagnostics",
        "copy diagnostics bug report hardware quirk",
        "edit-copy-symbolic",
    ),
    (
        "gamemode:on",
        "Enable Game Mode",
        "game mode enable auto preset rule",
        "input-gaming-symbolic",
    ),
    (
        "gamemode:off",
        "Disable Game Mode",
        "game mode disable off",
        "input-gaming-symbolic",
    ),
    (
        "scenario:quiet-study",
        "Apply preset: Quiet Study",
        "quiet study silent library preset battery",
        "weather-clear-night-symbolic",
    ),
    (
        "scenario:balanced",
        "Apply preset: Everyday",
        "everyday balanced daily preset",
        "power-profile-balanced-symbolic",
    ),
    (
        "scenario:docked-max",
        "Apply preset: Docked Max",
        "docked max gaming compile performance preset",
        "power-profile-performance-symbolic",
    ),
    (
        "scenario:restore",
        "Restore previous settings",
        "restore preset snapshot performance",
        "edit-undo-symbolic",
    ),
    (
        "prefs:temp",
        "Toggle temperature unit (°C / °F)",
        "celsius fahrenheit temperature unit toggle",
        "thermometer-symbolic",
    ),
    (
        "prefs:theme",
        "Cycle appearance (System / Dark / Light)",
        "theme appearance dark bordeaux light merlot system",
        "weather-clear-night-symbolic",
    ),
];

pub fn all_palette_entries() -> Vec<PaletteEntry> {
    let mut out = Vec::with_capacity(NAV_ENTRIES.len() + PALETTE_ACTIONS.len());
    for entry in &NAV_ENTRIES {
        let badge = match entry.section {
            NavSection::Overview => "Overview",
            NavSection::Monitor => "Monitor",
            NavSection::Laptop => "Laptop",
            NavSection::Automation => "Automation",
            NavSection::System => "System",
        };
        let title = match entry.key {
            "dgpu" => "NVIDIA graphics",
            "igpu" => "Intel graphics",
            "automation" => "Automation rules",
            _ => entry.title,
        };
        out.push(PaletteEntry {
            id: format!("page:{}", entry.key),
            title,
            keywords: entry.keywords,
            badge,
            icon_name: entry.icon_name,
            kind: PaletteKind::Page(entry.key),
        });
    }
    for (act_id, title, keywords, icon_name) in PALETTE_ACTIONS {
        out.push(PaletteEntry {
            id: format!("action:{act_id}"),
            title,
            keywords,
            badge: "Action",
            icon_name,
            kind: PaletteKind::Action(act_id),
        });
    }
    out
}

pub fn filter_palette_entries<'a>(
    entries: &'a [PaletteEntry],
    query: &str,
) -> Vec<&'a PaletteEntry> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return entries.iter().collect();
    }
    let tokens: Vec<&str> = q.split_whitespace().collect();
    entries
        .iter()
        .filter(|e| {
            let t = e.title.to_ascii_lowercase();
            let k = e.keywords.to_ascii_lowercase();
            let id = e.id.to_ascii_lowercase();
            tokens
                .iter()
                .all(|tok| t.contains(tok) || k.contains(tok) || id.contains(tok))
        })
        .collect()
}

#[cfg(feature = "qa")]
pub fn init_app_theme_and_actions(
    app: &adw::Application,
    styles_holder: &Rc<RefCell<Option<Rc<ThemeStyles>>>>,
) {
    let prefs = load_prefs();
    apply_color_scheme(&prefs.scheme);
    if let Some(display) = gtk4::gdk::Display::default() {
        *styles_holder.borrow_mut() = Some(ThemeStyles::install(&display));
    }
    register_app_actions(app);
}

#[cfg(not(feature = "qa"))]
fn init_app_theme_and_actions(
    app: &adw::Application,
    styles_holder: &Rc<RefCell<Option<Rc<ThemeStyles>>>>,
) {
    let prefs = load_prefs();
    apply_color_scheme(&prefs.scheme);
    if let Some(display) = gtk4::gdk::Display::default() {
        *styles_holder.borrow_mut() = Some(ThemeStyles::install(&display));
    }
    register_app_actions(app);
}

pub fn build_application(initial_page: Option<String>) -> adw::Application {
    build_application_with_review(initial_page, crate::review::ReviewLaunchConfig::default())
}

pub fn build_application_with_review(
    initial_page: Option<String>,
    review_cfg: crate::review::ReviewLaunchConfig,
) -> adw::Application {
    let mut builder = adw::Application::builder().application_id(APP_ID);
    if review_cfg.enabled {
        // Allow `--review` to open its own live-review window even when an
        // installed `asusius-gui` instance is already running.
        builder = builder.flags(gio::ApplicationFlags::NON_UNIQUE);
    }
    let app = builder.build();

    let init_page = Rc::new(RefCell::new(initial_page));
    let styles_holder: Rc<RefCell<Option<Rc<ThemeStyles>>>> = Rc::new(RefCell::new(None));
    let active_states: Rc<RefCell<Vec<std::rc::Weak<RefCell<WindowState>>>>> =
        Rc::new(RefCell::new(Vec::new()));

    app.connect_startup(glib::clone!(
        #[strong]
        styles_holder,
        #[strong]
        active_states,
        move |app| {
            init_app_theme_and_actions(app, &styles_holder);
            if let Some(act) = app
                .lookup_action("scheme")
                .and_then(|a| a.downcast::<gio::SimpleAction>().ok())
            {
                let states = Rc::clone(&active_states);
                act.connect_change_state(move |a, val| {
                    let Some(val) = val else { return };
                    if let Some(s) = val.str() {
                        a.set_state(val);
                        apply_color_scheme(s);
                        let mut p = load_prefs();
                        p.scheme = s.to_string();
                        let _ = save_prefs(&p);
                        states
                            .borrow_mut()
                            .retain(|w_weak| w_weak.strong_count() > 0);
                        let live: Vec<_> =
                            states.borrow().iter().filter_map(|w| w.upgrade()).collect();
                        for w_rc in live {
                            w_rc.borrow_mut().prefs.scheme = s.to_string();
                        }
                    }
                });
            }
            if let Some(act) = app
                .lookup_action("temp_unit")
                .and_then(|a| a.downcast::<gio::SimpleAction>().ok())
            {
                let states = Rc::clone(&active_states);
                act.connect_change_state(move |a, val| {
                    let Some(val) = val else { return };
                    if let Some(u) = val.str() {
                        a.set_state(val);
                        let mut p = load_prefs();
                        p.temp_unit = u.to_string();
                        let _ = save_prefs(&p);
                        states
                            .borrow_mut()
                            .retain(|w_weak| w_weak.strong_count() > 0);
                        let live: Vec<_> =
                            states.borrow().iter().filter_map(|w| w.upgrade()).collect();
                        for w_rc in live {
                            let mut st = w_rc.borrow_mut();
                            st.prefs.temp_unit = u.to_string();
                            let snap_opt = st.last_telemetry.clone();
                            let active = st.active_key.clone();
                            for (k, page) in st.pages.iter_mut() {
                                page.on_temp_unit_changed(u);
                                if *k == active {
                                    if let Some(ref snap) = snap_opt {
                                        page.on_telemetry(snap, u);
                                    }
                                }
                            }
                        }
                    }
                });
            }
        }
    ));

    app.connect_activate(move |app| {
        if let Some(win) = app.active_window() {
            win.present();
            return;
        }
        let target = init_page
            .borrow()
            .clone()
            .filter(|k| find_nav_entry(k).is_some())
            .unwrap_or_else(|| "dashboard".to_string());
        let (win, st) = build_main_window_internal(app, &target);
        if review_cfg.enabled {
            let toast_ov = st.borrow().toast_overlay.clone();
            let stack = st.borrow().stack.clone();
            let st_get = Rc::downgrade(&st);
            let get_page = Rc::new(move || {
                st_get
                    .upgrade()
                    .map(|s| {
                        let b = s.borrow();
                        let key = b.active_key.clone();
                        let title = b
                            .page_titles
                            .get(&key)
                            .cloned()
                            .unwrap_or_else(|| key.clone());
                        (key, title)
                    })
                    .unwrap_or_else(|| ("dashboard".into(), "Dashboard".into()))
            });
            let st_nav = Rc::downgrade(&st);
            let nav_fn = Rc::new(move |key: &str| {
                if let Some(s) = st_nav.upgrade() {
                    navigate_to(&s, key);
                }
            });
            let file = review_cfg
                .file
                .clone()
                .unwrap_or_else(crate::review::default_review_file_path);
            crate::review::attach_review_overlay(&win, &toast_ov, &stack, get_page, nav_fn, file);
        }
        active_states.borrow_mut().retain(|w| w.strong_count() > 0);
        active_states.borrow_mut().push(Rc::downgrade(&st));
        win.present();
    });

    app
}

fn apply_color_scheme(scheme: &str) {
    let eff = match std::env::var("ASUSIUS_COLOR_SCHEME")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("dark") => "dark",
        Some("light") => "light",
        _ => scheme,
    };
    let sm = adw::StyleManager::default();
    sm.set_color_scheme(match eff {
        "dark" => adw::ColorScheme::ForceDark,
        "light" => adw::ColorScheme::ForceLight,
        _ => adw::ColorScheme::Default,
    });
}

fn register_app_actions(app: &adw::Application) {
    let prefs = load_prefs();

    let scheme_act = gio::SimpleAction::new_stateful(
        "scheme",
        Some(glib::VariantTy::STRING),
        &prefs.scheme.to_variant(),
    );
    scheme_act.connect_activate(|act, param| {
        if let Some(v) = param {
            act.change_state(v);
        }
    });
    app.add_action(&scheme_act);

    let temp_act = gio::SimpleAction::new_stateful(
        "temp_unit",
        Some(glib::VariantTy::STRING),
        &prefs.temp_unit.to_variant(),
    );
    temp_act.connect_activate(|act, param| {
        if let Some(v) = param {
            act.change_state(v);
        }
    });
    app.add_action(&temp_act);

    let quit_act = gio::SimpleAction::new("quit", None);
    let app_q = app.clone();
    quit_act.connect_activate(move |_, _| app_q.quit());
    app.add_action(&quit_act);
    app.set_accels_for_action("app.quit", &["<Ctrl>q", "<Ctrl>w"]);
}

#[cfg(feature = "qa")]
#[derive(Clone)]
pub struct QaWindowController {
    window: adw::ApplicationWindow,
    state: Rc<RefCell<WindowState>>,
}

#[cfg(feature = "qa")]
impl QaWindowController {
    pub fn navigate(&self, key: &str) {
        self.state.borrow_mut().bypass_unsaved_prompt = true;
        select_nav_row(&self.state, key);
        self.state.borrow_mut().bypass_unsaved_prompt = false;
    }

    pub fn resize(&self, width: i32, height: i32) {
        if self.window.is_maximized() {
            self.window.unmaximize();
        }
        self.window.set_default_size(width, height);
    }

    pub fn active_allocation(&self) -> (i32, i32) {
        let child = self.state.borrow().stack.visible_child();
        child.map(|w| (w.width(), w.height())).unwrap_or((0, 0))
    }

    pub fn active_widget(&self) -> Option<gtk4::Widget> {
        self.state.borrow().stack.visible_child()
    }

    pub fn window_size(&self) -> (i32, i32) {
        (self.window.width(), self.window.height())
    }

    pub fn live_page_count(&self) -> usize {
        self.state.borrow().pages.len()
    }

    pub fn force_park_inactive(&self) {
        let mut st = self.state.borrow_mut();
        let active = st.active_key.clone();
        let parkable_keys: Vec<String> = st
            .pages
            .iter()
            .filter(|(k, p)| k.as_str() != active && p.can_park())
            .map(|(k, _)| k.clone())
            .collect();
        let mut trimmed = false;
        for key in parkable_keys {
            if let Some(id) = st.park_timers.remove(&key) {
                id.remove();
            }
            if let Some(mut page) = st.pages.remove(&key) {
                if let Some(saved) = page.save_state() {
                    st.parked_states.insert(key.clone(), saved);
                }
                page.on_disposed();
                st.stack.remove(&page.widget());
                trimmed = true;
            }
            st.lru_order.retain(|k| k != &key);
        }
        st.last_services_sys = None;
        st.last_updates = None;
        drop(st);
        if trimmed {
            self.state.borrow().app_resolver.trim_cache();
            asusius_sys::mem::trim_heap();
            glib::idle_add_local_once(asusius_sys::mem::trim_heap);
        }
    }

    pub fn close(&self) {
        self.state.borrow_mut().bypass_unsaved_prompt = true;
        self.window.close();
    }

    pub fn window(&self) -> &adw::ApplicationWindow {
        &self.window
    }
}

#[cfg(feature = "qa")]
pub fn build_main_window_qa(
    app: &adw::Application,
    initial_page: &str,
) -> (adw::ApplicationWindow, QaWindowController) {
    let (window, state) = build_main_window_internal(app, initial_page);
    let ctrl = QaWindowController {
        window: window.clone(),
        state,
    };
    (window, ctrl)
}

pub fn build_main_window(app: &adw::Application, initial_page: &str) -> adw::ApplicationWindow {
    build_main_window_internal(app, initial_page).0
}

fn current_breakpoint_level(win: &adw::ApplicationWindow, bps: &[adw::Breakpoint; 4]) -> u8 {
    let Some(cur) = win.current_breakpoint() else {
        return 0;
    };
    if cur == bps[3] {
        3
    } else if cur == bps[2] {
        2
    } else if cur == bps[1] || cur == bps[0] {
        1
    } else {
        0
    }
}

fn build_profile_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    menu.append(Some("Quiet"), Some("win.set-profile::quiet"));
    menu.append(Some("Balanced"), Some("win.set-profile::balanced"));
    menu.append(Some("Performance"), Some("win.set-profile::performance"));
    menu
}

fn build_main_window_internal(
    app: &adw::Application,
    initial_page: &str,
) -> (adw::ApplicationWindow, Rc<RefCell<WindowState>>) {
    let win = adw::ApplicationWindow::builder()
        .application(app)
        .title("Asusius")
        .default_width(1020)
        .default_height(660)
        .width_request(360)
        .height_request(480)
        .build();

    let (ev_tx, ev_rx) = async_channel::bounded::<GuiEvent>(256);
    let hub = Rc::new(GuiBackendHub::start(ev_tx));
    let app_resolver = Rc::new(AppResolver::new());
    let fake_mode = std::env::var_os("ASUSIUS_FAKE_WORLD").is_some()
        || std::env::var_os("ASUSIUS_FAKE_ROOT").is_some();

    let split_view = adw::OverlaySplitView::new();
    split_view.set_min_sidebar_width(210.0);
    split_view.set_max_sidebar_width(260.0);
    split_view.set_sidebar_width_fraction(0.24);
    split_view.set_pin_sidebar(false);
    split_view.set_show_sidebar(true);

    // Sidebar toolbar: scrollable primary nav + pinned bottom SYSTEM section (no scrolling for Updates)
    let sidebar_toolbar = adw::ToolbarView::new();
    let sb_header = adw::HeaderBar::new();
    sb_header.add_css_class("main-headerbar");
    let brand_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    brand_box.add_css_class("sidebar-brand");
    if let Some(tex) = app_icon_texture() {
        let img = gtk4::Image::from_paintable(Some(&tex));
        img.set_pixel_size(22);
        brand_box.append(&img);
    }
    let brand_lbl = gtk4::Label::new(Some("Asusius"));
    brand_lbl.add_css_class("brand-title");
    brand_box.append(&brand_lbl);
    sb_header.set_title_widget(Some(&brand_box));

    let sb_hide_btn = gtk4::Button::from_icon_name("sidebar-show-symbolic");
    sb_hide_btn.add_css_class("flat");
    sb_hide_btn.set_valign(gtk4::Align::Center);
    sb_hide_btn.set_focus_on_click(false);
    sb_hide_btn.set_tooltip_text(Some("Hide sidebar (F9)"));
    sb_hide_btn.update_property(&[gtk4::accessible::Property::Label("Hide sidebar")]);
    sb_header.pack_end(&sb_hide_btn);
    sidebar_toolbar.add_top_bar(&sb_header);

    let sidebar_list = gtk4::ListBox::new();
    sidebar_list.set_selection_mode(gtk4::SelectionMode::Single);
    sidebar_list.set_focusable(false);
    sidebar_list.add_css_class("navigation-sidebar");

    let system_list = gtk4::ListBox::new();
    system_list.set_selection_mode(gtk4::SelectionMode::Single);
    system_list.set_focusable(false);
    system_list.add_css_class("navigation-sidebar");

    let updates_badge = gtk4::Label::new(None);
    updates_badge.add_css_class("nav-badge");
    updates_badge.add_css_class("numeric");
    updates_badge.set_valign(gtk4::Align::Center);
    updates_badge.set_visible(false);

    let mut row_by_key: HashMap<String, gtk4::ListBoxRow> = HashMap::new();
    let mut row_titles: HashMap<String, gtk4::Label> = HashMap::new();
    let mut page_titles: HashMap<String, String> = HashMap::new();
    let mut last_section: Option<NavSection> = None;
    let mut graphics_row: Option<gtk4::ListBoxRow> = None;
    let mut graphics_chevron: Option<gtk4::Image> = None;
    let mut graphics_revealers: Vec<(String, gtk4::Revealer)> = Vec::new();
    let graphics_expanded = Rc::new(Cell::new(true));

    for entry in &NAV_ENTRIES {
        let target_list = if entry.section == NavSection::System {
            &system_list
        } else {
            &sidebar_list
        };
        if last_section != Some(entry.section) {
            last_section = Some(entry.section);
            if let Some(heading) = nav_section_heading(entry.section) {
                let hdr_row = gtk4::ListBoxRow::new();
                hdr_row.add_css_class("sidebar-group-header");
                hdr_row.set_selectable(false);
                hdr_row.set_activatable(false);
                hdr_row.set_focusable(false);
                let lbl = gtk4::Label::new(Some(heading));
                lbl.add_css_class("sidebar-section");
                lbl.set_xalign(0.0);
                hdr_row.set_child(Some(&lbl));
                target_list.append(&hdr_row);
            }
        }
        if entry.key == "dgpu" {
            let grp_row = gtk4::ListBoxRow::new();
            grp_row.set_widget_name("group:graphics");
            grp_row.set_selectable(false);
            grp_row.set_activatable(true);
            let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
            hbox.set_margin_top(4);
            hbox.set_margin_bottom(4);
            hbox.set_margin_start(6);
            hbox.set_margin_end(6);
            let ico = gtk4::Image::from_icon_name("video-display-symbolic");
            ico.set_pixel_size(16);
            let lbl = gtk4::Label::new(Some("Graphics"));
            lbl.set_xalign(0.0);
            lbl.set_hexpand(true);
            let chev = gtk4::Image::from_icon_name("pan-down-symbolic");
            chev.set_pixel_size(14);
            chev.add_css_class("dim-label");
            chev.add_css_class("sidebar-chevron");
            hbox.append(&ico);
            hbox.append(&lbl);
            hbox.append(&chev);
            grp_row.set_child(Some(&hbox));
            target_list.append(&grp_row);
            graphics_row = Some(grp_row);
            graphics_chevron = Some(chev);
        }
        let is_gfx_child = matches!(entry.key, "dgpu" | "igpu");
        let row = gtk4::ListBoxRow::new();
        row.set_widget_name(entry.key);
        let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        hbox.set_margin_top(4);
        hbox.set_margin_bottom(4);
        hbox.set_margin_start(if is_gfx_child { 22 } else { 6 });
        hbox.set_margin_end(6);
        let ico = gtk4::Image::from_icon_name(entry.icon_name);
        ico.set_pixel_size(16);
        let lbl = gtk4::Label::new(Some(entry.title));
        lbl.set_xalign(0.0);
        lbl.set_hexpand(true);
        hbox.append(&ico);
        hbox.append(&lbl);
        if entry.key == "updates" {
            hbox.append(&updates_badge);
        }
        if is_gfx_child {
            row.add_css_class("sidebar-subrow");
            hbox.add_css_class("sidebar-subrow-inner");
            let rev = gtk4::Revealer::new();
            rev.set_transition_type(gtk4::RevealerTransitionType::SlideDown);
            rev.set_transition_duration(170);
            rev.set_reveal_child(true);
            rev.set_child(Some(&hbox));
            let row_w = row.downgrade();
            rev.connect_child_revealed_notify(move |r| {
                if !r.reveals_child() && !r.is_child_revealed() {
                    if let Some(rw) = row_w.upgrade() {
                        rw.set_visible(false);
                    }
                }
            });
            row.set_child(Some(&rev));
            graphics_revealers.push((entry.key.to_string(), rev));
        } else {
            row.set_child(Some(&hbox));
        }
        row_by_key.insert(entry.key.to_string(), row.clone());
        row_titles.insert(entry.key.to_string(), lbl);
        let full_title = match entry.key {
            "dgpu" => "NVIDIA graphics",
            "igpu" => "Intel graphics",
            "automation" => "Automation",
            _ => entry.title,
        };
        page_titles.insert(entry.key.to_string(), full_title.to_string());
        target_list.append(&row);
    }

    let sb_scroll = gtk4::ScrolledWindow::new();
    sb_scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    sb_scroll.set_focusable(false);
    sb_scroll.set_vexpand(true);
    sb_scroll.set_child(Some(&sidebar_list));

    let system_dock = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    system_dock.add_css_class("sidebar-system-dock");
    system_dock.append(&system_list);

    let sb_body = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    sb_body.set_vexpand(true);
    sb_body.append(&sb_scroll);
    sb_body.append(&system_dock);
    sidebar_toolbar.set_content(Some(&sb_body));

    if fake_mode {
        let foot = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        foot.add_css_class("sidebar-footer");
        let mode_lbl = gtk4::Label::new(Some("Demo mode · Simulated hardware"));
        mode_lbl.add_css_class("sidebar-mode");
        mode_lbl.set_xalign(0.0);
        mode_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        mode_lbl.set_margin_top(8);
        mode_lbl.set_margin_bottom(10);
        mode_lbl.set_margin_start(16);
        mode_lbl.set_margin_end(12);
        foot.append(&mode_lbl);
        sidebar_toolbar.add_bottom_bar(&foot);
    }

    split_view.set_sidebar(Some(&sidebar_toolbar));

    // Content pane
    let content_toolbar = adw::ToolbarView::new();
    let hdr = adw::HeaderBar::new();
    hdr.add_css_class("main-headerbar");
    let header_title = adw::WindowTitle::new("Dashboard", "");
    hdr.set_title_widget(Some(&header_title));

    let hdr_sidebar_btn = gtk4::Button::from_icon_name("sidebar-show-symbolic");
    hdr_sidebar_btn.add_css_class("flat");
    hdr_sidebar_btn.set_valign(gtk4::Align::Center);
    hdr_sidebar_btn.set_focus_on_click(false);
    hdr_sidebar_btn.set_tooltip_text(Some("Show sidebar (F9)"));
    hdr_sidebar_btn.update_property(&[gtk4::accessible::Property::Label("Show sidebar")]);
    hdr_sidebar_btn.set_visible(false);
    hdr.pack_start(&hdr_sidebar_btn);

    let updates_hdr_btn = gtk4::Button::new();
    updates_hdr_btn.add_css_class("flat");
    updates_hdr_btn.add_css_class("updates-hdr-btn");
    updates_hdr_btn.set_valign(gtk4::Align::Center);
    updates_hdr_btn.set_focus_on_click(false);
    updates_hdr_btn.set_visible(false);
    updates_hdr_btn.update_property(&[gtk4::accessible::Property::Label("Pending updates")]);
    let upd_hdr_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 5);
    upd_hdr_box.append(&gtk4::Image::from_icon_name(
        "software-update-available-symbolic",
    ));
    let updates_hdr_label = gtk4::Label::new(Some("0"));
    updates_hdr_label.add_css_class("numeric");
    upd_hdr_box.append(&updates_hdr_label);
    updates_hdr_btn.set_child(Some(&upd_hdr_box));

    let pw_btn = gtk4::Button::new();
    pw_btn.add_css_class("flat");
    pw_btn.add_css_class("power-indicator-btn");
    pw_btn.set_valign(gtk4::Align::Center);
    pw_btn.set_focus_on_click(false);
    pw_btn.set_tooltip_text(Some("Battery status — open Battery"));
    pw_btn.update_property(&[gtk4::accessible::Property::Label("Battery status")]);
    let pw_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    pw_box.add_css_class("power-indicator");
    pw_box.set_valign(gtk4::Align::Center);
    let pw_icon = gtk4::Image::from_icon_name("battery-level-80-symbolic");
    let pw_label = gtk4::Label::new(Some("AC"));
    pw_box.append(&pw_icon);
    pw_box.append(&pw_label);
    pw_btn.set_child(Some(&pw_box));

    let profile_chip = gtk4::MenuButton::new();
    profile_chip.add_css_class("flat");
    profile_chip.add_css_class("profile-chip");
    profile_chip.set_valign(gtk4::Align::Center);
    profile_chip.set_tooltip_text(Some("Power profile"));
    profile_chip.set_focus_on_click(false);
    profile_chip.set_menu_model(Some(&build_profile_menu()));
    let chip_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let profile_icon = gtk4::Image::from_icon_name("power-profile-balanced-symbolic");
    let profile_label = gtk4::Label::new(Some("Balanced"));
    chip_box.append(&profile_icon);
    chip_box.append(&profile_label);
    profile_chip.set_child(Some(&chip_box));

    let jump_btn = gtk4::Button::from_icon_name("system-search-symbolic");
    jump_btn.set_tooltip_text(Some("Jump to page (Ctrl+K)"));
    jump_btn.set_focus_on_click(false);
    jump_btn.update_property(&[gtk4::accessible::Property::Label("Jump to page")]);

    let menu_btn = gtk4::MenuButton::new();
    menu_btn.set_icon_name("open-menu-symbolic");
    menu_btn.set_tooltip_text(Some("Main menu"));
    menu_btn.set_focus_on_click(false);
    menu_btn.set_menu_model(Some(&build_primary_menu()));

    hdr.pack_end(&menu_btn);
    hdr.pack_end(&jump_btn);
    hdr.pack_end(&profile_chip);
    hdr.pack_end(&updates_hdr_btn);
    hdr.pack_end(&pw_btn);
    content_toolbar.add_top_bar(&hdr);

    let stack = gtk4::Stack::new();
    stack.add_css_class("content-area");
    stack.set_transition_type(gtk4::StackTransitionType::Crossfade);
    stack.set_transition_duration(140);
    stack.set_hhomogeneous(false);
    stack.set_vhomogeneous(false);
    stack.set_vexpand(true);
    stack.set_hexpand(true);
    content_toolbar.set_content(Some(&stack));
    split_view.set_content(Some(&content_toolbar));

    // Sync sidebar retract / reveal buttons across desktop toggle & narrow breakpoints
    {
        let sv_h = split_view.downgrade();
        sb_hide_btn.connect_clicked(move |_| {
            if let Some(sv) = sv_h.upgrade() {
                sv.set_show_sidebar(false);
            }
        });
    }
    {
        let sv_s = split_view.downgrade();
        hdr_sidebar_btn.connect_clicked(move |_| {
            if let Some(sv) = sv_s.upgrade() {
                sv.set_show_sidebar(!sv.shows_sidebar());
            }
        });
    }
    {
        let sb_b = sb_hide_btn.downgrade();
        let hd_b = hdr_sidebar_btn.downgrade();
        let sync_btns = move |sv: &adw::OverlaySplitView| {
            let shown = sv.shows_sidebar();
            let collapsed = sv.is_collapsed();
            if let Some(b) = sb_b.upgrade() {
                b.set_visible(shown);
            }
            if let Some(b) = hd_b.upgrade() {
                b.set_visible(!shown || collapsed);
            }
        };
        let sync1 = sync_btns.clone();
        split_view.connect_show_sidebar_notify(move |sv| sync1(sv));
        let sync2 = sync_btns;
        split_view.connect_collapsed_notify(move |sv| sync2(sv));
    }

    // ToastOverlay wraps full OverlaySplitView cleanly
    let toast_overlay = adw::ToastOverlay::new();
    toast_overlay.set_child(Some(&split_view));
    win.set_content(Some(&toast_overlay));

    // 4 responsive breakpoints matching `f532e93:window.py` (900, 720, 640, 460 sp)
    let make_bp = |w_sp: i32| {
        adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            w_sp as f64,
            adw::LengthUnit::Sp,
        ))
    };
    let bp900 = make_bp(900);
    let bp720 = make_bp(720);
    bp720.add_setter(&split_view, "collapsed", Some(&true.to_value()));
    let bp640 = make_bp(640);
    bp640.add_setter(&split_view, "collapsed", Some(&true.to_value()));
    bp640.add_setter(&pw_label, "visible", Some(&false.to_value()));
    let bp460 = make_bp(460);
    bp460.add_setter(&split_view, "collapsed", Some(&true.to_value()));
    bp460.add_setter(&pw_btn, "visible", Some(&false.to_value()));
    bp460.add_setter(&updates_hdr_btn, "visible", Some(&false.to_value()));
    bp460.add_setter(&profile_chip, "visible", Some(&false.to_value()));
    bp460.add_setter(&jump_btn, "visible", Some(&false.to_value()));

    for bp in [&bp900, &bp720, &bp640, &bp460] {
        win.add_breakpoint(bp.clone());
    }
    let bps = [bp900, bp720, bp640, bp460];

    let state = Rc::new(RefCell::new(WindowState {
        window: win.clone(),
        stack: stack.clone(),
        toast_overlay,
        split_view: split_view.clone(),
        sidebar_list: sidebar_list.clone(),
        system_list: system_list.clone(),
        sidebar_scroll: sb_scroll,
        row_titles,
        page_titles,
        row_by_key: row_by_key.clone(),
        graphics_row,
        graphics_chevron,
        graphics_revealers,
        graphics_expanded: Rc::clone(&graphics_expanded),
        updates_badge,
        updates_hdr_btn: updates_hdr_btn.clone(),
        updates_hdr_label,
        header_title,
        profile_chip,
        profile_icon,
        profile_label,
        pw_btn: pw_btn.clone(),
        pw_icon,
        pw_label,
        bps,
        pages: HashMap::new(),
        parked_states: HashMap::new(),
        park_timers: HashMap::new(),
        lru_order: vec![initial_page.to_string()],
        active_key: initial_page.to_string(),
        prefs: load_prefs(),
        hub: Rc::clone(&hub),
        app_resolver,
        app: app.clone(),
        last_static: None,
        last_status: None,
        last_telemetry: None,
        last_dmi: None,
        last_caps: None,
        last_updates: None,
        last_services_sys: None,
        bypass_unsaved_prompt: false,
        suppress_row_select: false,
    }));

    // Initialize updates badge & cache from disk without blocking
    if let Some(cached) = read_updates_cache() {
        let st_b = state.borrow();
        apply_updates_badge(
            &st_b.updates_badge,
            &st_b.updates_hdr_btn,
            &st_b.updates_hdr_label,
            cached.update_count(),
        );
        drop(st_b);
        state.borrow_mut().last_updates = Some(cached);
    }

    // HeaderBar direct jumps for Updates count & Battery indicator
    {
        let st_u = Rc::downgrade(&state);
        updates_hdr_btn.connect_clicked(move |_| {
            if let Some(st_rc) = st_u.upgrade() {
                select_nav_row(&st_rc, "updates");
            }
        });
    }
    {
        let st_b = Rc::downgrade(&state);
        pw_btn.connect_clicked(move |_| {
            if let Some(st_rc) = st_b.upgrade() {
                select_nav_row(&st_rc, "battery");
            }
        });
    }

    // Defer LRU eviction until GtkStack crossfade completes so the outgoing page stays live during fade
    {
        let st_tr = Rc::downgrade(&state);
        stack.connect_transition_running_notify(move |stk| {
            if stk.is_transition_running() {
                return;
            }
            let Some(st_rc) = st_tr.upgrade() else {
                return;
            };
            let evicted = {
                let mut st = st_rc.borrow_mut();
                let mut any = false;
                while st.pages.len() > MAX_LIVE_PAGES {
                    let active = st.active_key.clone();
                    if !evict_one_lru_except(&mut st, &[&active]) {
                        break;
                    }
                    any = true;
                }
                any
            };
            if evicted {
                st_rc.borrow().app_resolver.trim_cache();
                asusius_sys::mem::trim_heap();
            }
        });
    }

    // Responsive breakpoint change dispatcher
    let st_bp = Rc::downgrade(&state);
    win.connect_current_breakpoint_notify(move |_| {
        let Some(st_rc) = st_bp.upgrade() else {
            return;
        };
        let mut st = st_rc.borrow_mut();
        let lvl = current_breakpoint_level(&st.window, &st.bps);
        let active = st.active_key.clone();
        if let Some(page) = st.pages.get_mut(&active) {
            page.on_breakpoint(lvl);
        }
    });

    // Window visibility / suspension gating -> pause telemetry sampling when hidden
    let hub_vis = Rc::clone(&hub);
    let sync_pause = move |w: &adw::ApplicationWindow| {
        let hidden = !w.is_visible() || w.is_suspended();
        hub_vis.set_sampling_paused(hidden);
    };
    let sv1 = sync_pause.clone();
    win.connect_visible_notify(move |w| sv1(w));
    let sv2 = sync_pause.clone();
    win.connect_suspended_notify(move |w| sv2(w));
    let sv3 = sync_pause;
    win.connect_map(move |w| sv3(w));

    // Collapsible Graphics section toggle on row activation
    let st_gfx = Rc::downgrade(&state);
    sidebar_list.connect_row_activated(move |_, row| {
        if row.widget_name() == "group:graphics" {
            let Some(st_rc) = st_gfx.upgrade() else {
                return;
            };
            let st = st_rc.borrow();
            st.graphics_expanded.set(!st.graphics_expanded.get());
            sync_graphics_rows(&st);
        }
    });

    // Row selection navigation with unsaved-draft guard across primary & docked System lists
    for (list, other_list) in [(&sidebar_list, &system_list), (&system_list, &sidebar_list)] {
        let st_sel = Rc::downgrade(&state);
        let other_w = other_list.downgrade();
        list.connect_row_selected(move |sb, row| {
            let Some(st_rc) = st_sel.upgrade() else {
                return;
            };
            if let Some(r) = row {
                let key = r.widget_name().to_string();
                if find_nav_entry(&key).is_none() {
                    return;
                }
                let (suppress, bypass, prev, has_dirty, win) = {
                    let st = st_rc.borrow();
                    let dirty = !st.bypass_unsaved_prompt
                        && st.active_key != key
                        && st
                            .pages
                            .get(&st.active_key)
                            .is_some_and(|p| p.has_unsaved_changes());
                    (
                        st.suppress_row_select,
                        st.bypass_unsaved_prompt,
                        st.active_key.clone(),
                        dirty,
                        st.window.clone(),
                    )
                };
                if suppress {
                    return;
                }
                if bypass || !has_dirty {
                    if let Some(other) = other_w.upgrade() {
                        st_rc.borrow_mut().suppress_row_select = true;
                        other.unselect_all();
                        st_rc.borrow_mut().suppress_row_select = false;
                    }
                    navigate_to(&st_rc, &key);
                    return;
                }
                let st_dlg = Rc::clone(&st_rc);
                let prev_title = find_nav_entry(&prev).map(|e| e.title).unwrap_or("this page");
                let dlg = adw::AlertDialog::new(
                    Some("Discard unsaved changes?"),
                    Some(&format!(
                        "You have unapplied changes on {prev_title}. Switch pages anyway and discard them?"
                    )),
                );
                dlg.add_response("stay", "Stay");
                dlg.add_response("discard", "Discard changes");
                dlg.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
                dlg.set_default_response(Some("stay"));
                dlg.set_close_response("stay");
                let key_c = key.clone();
                let sb_c = sb.clone();
                let other_c = other_w.clone();
                dlg.connect_response(None, move |_, resp| {
                    if resp == "discard" {
                        {
                            let mut st = st_dlg.borrow_mut();
                            if let Some(p) = st.pages.get_mut(&prev) {
                                p.discard_unsaved_changes();
                            }
                        }
                        if let Some(other) = other_c.upgrade() {
                            st_dlg.borrow_mut().suppress_row_select = true;
                            other.unselect_all();
                            st_dlg.borrow_mut().suppress_row_select = false;
                        }
                        navigate_to(&st_dlg, &key_c);
                    } else {
                        st_dlg.borrow_mut().suppress_row_select = true;
                        let owning_prev = st_dlg.borrow().row_by_key.get(&prev).cloned();
                        if let Some(old_row) = owning_prev {
                            if find_sidebar_row(&sb_c, &prev).is_some() {
                                sb_c.select_row(Some(&old_row));
                            } else if let Some(other) = other_c.upgrade() {
                                sb_c.unselect_all();
                                other.select_row(Some(&old_row));
                            }
                        }
                        st_dlg.borrow_mut().suppress_row_select = false;
                    }
                });
                dlg.present(Some(&win));
            }
        });
    }

    // Window close guard for unsaved changes
    let st_close = Rc::downgrade(&state);
    win.connect_close_request(move |w| {
        let Some(st_rc) = st_close.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let (bypass, has_dirty, active_key) = {
            let st = st_rc.borrow();
            let dirty = st
                .pages
                .get(&st.active_key)
                .is_some_and(|p| p.has_unsaved_changes());
            (st.bypass_unsaved_prompt, dirty, st.active_key.clone())
        };
        if bypass || !has_dirty {
            return glib::Propagation::Proceed;
        }
        let page_title = find_nav_entry(&active_key)
            .map(|e| e.title)
            .unwrap_or("this page");
        let dlg = adw::AlertDialog::new(
            Some("Discard unsaved changes?"),
            Some(&format!(
                "Your unapplied edits on {page_title} will be lost if you close Asusius."
            )),
        );
        dlg.add_response("stay", "Stay");
        dlg.add_response("discard", "Discard & Close");
        dlg.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        dlg.set_default_response(Some("stay"));
        dlg.set_close_response("stay");
        let st_c = Rc::downgrade(&st_rc);
        let w_c = w.clone();
        dlg.connect_response(None, move |_, resp| {
            if resp == "discard" {
                if let Some(st_rc) = st_c.upgrade() {
                    let mut st = st_rc.borrow_mut();
                    if let Some(p) = st.pages.get_mut(&active_key) {
                        p.discard_unsaved_changes();
                    }
                    st.bypass_unsaved_prompt = true;
                }
                w_c.close();
            }
        });
        dlg.present(Some(w));
        glib::Propagation::Stop
    });

    // Cleanly tear down pages, park timers, and background thread on window destroy.
    // Sole strong WindowState owner tied to the window lifecycle; released on destroy so
    // all other closures and the event loop stay Weak without dropping prematurely or leaking.
    let st_owner = RefCell::new(Some(Rc::clone(&state)));
    win.connect_destroy(move |_| {
        if let Some(st_rc) = st_owner.borrow_mut().take() {
            let mut st = st_rc.borrow_mut();
            for (_, id) in st.park_timers.drain() {
                id.remove();
            }
            for (_, mut page) in st.pages.drain() {
                page.on_disposed();
            }
            st.hub.send(GuiCommand::Shutdown);
        }
    });

    // Window actions: profile switch, jump, refresh, shortcuts, about
    let set_prof_act = gio::SimpleAction::new("set-profile", Some(glib::VariantTy::STRING));
    let hub_p = Rc::clone(&hub);
    set_prof_act.connect_activate(move |_, param| {
        if let Some(raw) = param.and_then(|v| v.str()) {
            if let Ok(prof) = Profile::parse(raw) {
                hub_p.send(GuiCommand::SetProfile(prof));
            }
        }
    });
    win.add_action(&set_prof_act);

    let st_jmp = Rc::downgrade(&state);
    let win_j = win.downgrade();
    jump_btn.connect_clicked(move |_| {
        if let (Some(w), Some(s)) = (win_j.upgrade(), st_jmp.upgrade()) {
            show_quick_jump(&w, &s);
        }
    });

    let quick_jump_act = gio::SimpleAction::new("quick-jump", None);
    let st_qj = Rc::downgrade(&state);
    let win_qj = win.downgrade();
    quick_jump_act.connect_activate(move |_, _| {
        if let (Some(w), Some(s)) = (win_qj.upgrade(), st_qj.upgrade()) {
            show_quick_jump(&w, &s);
        }
    });
    win.add_action(&quick_jump_act);
    app.set_accels_for_action("win.quick-jump", &["<Ctrl>k"]);

    let refresh_act = gio::SimpleAction::new("refresh", None);
    let st_ref = Rc::downgrade(&state);
    refresh_act.connect_activate(move |_, _| {
        if let Some(st_rc) = st_ref.upgrade() {
            let mut st = st_rc.borrow_mut();
            let active = st.active_key.clone();
            if let Some(page) = st.pages.get_mut(&active) {
                page.on_refresh();
            }
        }
    });
    win.add_action(&refresh_act);
    app.set_accels_for_action("win.refresh", &["<Ctrl>r", "F5"]);

    let shortcuts_act = gio::SimpleAction::new("shortcuts", None);
    let win_sc = win.downgrade();
    shortcuts_act.connect_activate(move |_, _| {
        if let Some(w) = win_sc.upgrade() {
            show_shortcuts(&w);
        }
    });
    win.add_action(&shortcuts_act);
    app.set_accels_for_action("win.shortcuts", &["<Ctrl>question", "F1"]);

    let toggle_sidebar_act = gio::SimpleAction::new("toggle-sidebar", None);
    let sv_tgl = split_view.downgrade();
    toggle_sidebar_act.connect_activate(move |_, _| {
        if let Some(sv) = sv_tgl.upgrade() {
            sv.set_show_sidebar(!sv.shows_sidebar());
        }
    });
    win.add_action(&toggle_sidebar_act);
    app.set_accels_for_action("win.toggle-sidebar", &["F9", "<Ctrl>backslash"]);

    let about_act = gio::SimpleAction::new("about-page", None);
    let st_ab = Rc::downgrade(&state);
    about_act.connect_activate(move |_, _| {
        if let Some(st_rc) = st_ab.upgrade() {
            select_nav_row(&st_rc, "about");
        }
    });
    win.add_action(&about_act);

    let nav_slot_act = gio::SimpleAction::new("nav-slot", Some(glib::VariantTy::INT32));
    let st_ns = Rc::downgrade(&state);
    nav_slot_act.connect_activate(move |_, param| {
        if let Some(st_rc) = st_ns.upgrade() {
            if let Some(idx) = param.and_then(|v| v.get::<i32>()) {
                if let Some(entry) = NAV_ENTRIES.get(idx as usize) {
                    select_nav_row(&st_rc, entry.key);
                }
            }
        }
    });
    win.add_action(&nav_slot_act);
    for slot in 0..9 {
        let accel = format!("<Alt>{}", slot + 1);
        let detail = format!("win.nav-slot({slot})");
        app.set_accels_for_action(&detail, &[accel.as_str()]);
    }

    // Select initial page
    select_nav_row(&state, initial_page);

    // Consume background events on GTK main thread via async_channel
    let st_ev = Rc::downgrade(&state);
    let win_ev = win.downgrade();
    glib::MainContext::default().spawn_local(async move {
        while let Ok(ev) = ev_rx.recv().await {
            if win_ev.upgrade().is_none() {
                break;
            }
            let Some(st_rc) = st_ev.upgrade() else {
                break;
            };
            dispatch_gui_event(&st_rc, ev);
        }
    });

    (win, state)
}

fn apply_updates_badge(
    badge: &gtk4::Label,
    hdr_btn: &gtk4::Button,
    hdr_lbl: &gtk4::Label,
    count: usize,
) {
    if count > 0 {
        let txt = if count > 99 {
            "99+".to_string()
        } else {
            count.to_string()
        };
        badge.set_label(&txt);
        badge.set_visible(true);
        hdr_lbl.set_label(&txt);
        hdr_btn.set_visible(true);
        let tip = if count == 1 {
            "1 update available — open Updates".to_string()
        } else {
            format!("{count} updates available — open Updates")
        };
        badge.set_tooltip_text(Some(&tip));
        hdr_btn.set_tooltip_text(Some(&tip));
    } else {
        badge.set_label("");
        badge.set_visible(false);
        badge.set_tooltip_text(None);
        hdr_lbl.set_label("0");
        hdr_btn.set_visible(false);
        hdr_btn.set_tooltip_text(None);
    }
}

fn sync_graphics_rows(st: &WindowState) {
    let dgpu_ok = st
        .last_static
        .as_ref()
        .is_none_or(|info| info.dgpu_pci_addr.is_some() || info.dgpu_name.is_some());
    let igpu_ok = st
        .last_static
        .as_ref()
        .is_none_or(|info| info.igpu_pci_addr.is_some() || info.igpu_name.is_some());
    let expanded = st.graphics_expanded.get();
    if let Some(ref grp) = st.graphics_row {
        grp.set_visible(dgpu_ok || igpu_ok);
    }
    if let Some(ref chev) = st.graphics_chevron {
        if expanded {
            chev.remove_css_class("chevron-collapsed");
        } else {
            chev.add_css_class("chevron-collapsed");
        }
    }
    for (k, rev) in &st.graphics_revealers {
        let allowed = if k == "dgpu" { dgpu_ok } else { igpu_ok };
        let show = allowed && expanded;
        if let Some(row) = st.row_by_key.get(k) {
            if show {
                row.set_visible(true);
                rev.set_reveal_child(true);
            } else {
                rev.set_reveal_child(false);
                if !rev.is_child_revealed() {
                    row.set_visible(false);
                }
            }
        }
    }
}

fn add_toast(overlay: &adw::ToastOverlay, msg: &str, timeout: u32) {
    let t = adw::Toast::new(&esc(msg));
    t.set_timeout(timeout);
    overlay.add_toast(t);
}

fn add_toast_action(
    overlay: &adw::ToastOverlay,
    msg: &str,
    btn_label: &str,
    on_click: Box<dyn Fn()>,
) {
    let t = adw::Toast::new(&esc(msg));
    t.set_button_label(Some(btn_label));
    t.set_timeout(6);
    t.connect_button_clicked(move |_| on_click());
    overlay.add_toast(t);
}

pub(crate) fn compute_page_demand(
    active_key: &str,
    page_wants_procs: bool,
    page_wants_vmstat: bool,
    sample_hz: u8,
) -> (bool, bool, u8) {
    let want_procs = active_key == "processes" || page_wants_procs;
    let want_vmstat = active_key == "memory" || page_wants_vmstat;
    (want_procs, want_vmstat, sample_hz)
}

fn sync_active_page_demand(st: &WindowState) {
    let sample_hz = find_nav_entry(&st.active_key).map_or(1, |e| e.sample_hz);
    let (p_procs, p_vmstat) = st
        .pages
        .get(&st.active_key)
        .map_or((false, false), |p| (p.wants_processes(), p.wants_vmstat()));
    let (wp, wv, hz) = compute_page_demand(&st.active_key, p_procs, p_vmstat, sample_hz);
    st.hub.set_page_demand(wp, wv, hz);
}

pub(crate) fn select_lru_victim(
    lru_order: &[String],
    keep_keys: &[&str],
    can_park: impl Fn(&str) -> bool,
) -> Option<String> {
    lru_order
        .iter()
        .find(|k| !keep_keys.contains(&k.as_str()) && can_park(k.as_str()))
        .cloned()
}

fn evict_one_lru(st: &mut WindowState, keep_key: &str) -> bool {
    evict_one_lru_except(st, &[keep_key])
}

fn evict_one_lru_except(st: &mut WindowState, keep_keys: &[&str]) -> bool {
    let victim = select_lru_victim(&st.lru_order, keep_keys, |k| {
        st.pages.get(k).is_some_and(|p| p.can_park())
    });
    let Some(vkey) = victim else {
        return false;
    };
    if let Some(id) = st.park_timers.remove(&vkey) {
        id.remove();
    }
    if let Some(mut page) = st.pages.remove(&vkey) {
        if let Some(saved) = page.save_state() {
            st.parked_states.insert(vkey.clone(), saved);
        }
        page.on_disposed();
        st.stack.remove(&page.widget());
    }
    if vkey == "services" {
        st.last_services_sys = None;
    } else if vkey == "updates" {
        st.last_updates = None;
    }
    st.lru_order.retain(|k| k != &vkey);
    true
}

fn select_nav_row(state: &Rc<RefCell<WindowState>>, key: &str) {
    let (primary_sb, system_sb, primary_row, system_row) = {
        let st = state.borrow();
        let pr = find_sidebar_row(&st.sidebar_list, key);
        let sr = find_sidebar_row(&st.system_list, key);
        (st.sidebar_list.clone(), st.system_list.clone(), pr, sr)
    };
    if let Some(row) = primary_row {
        {
            let mut st = state.borrow_mut();
            st.suppress_row_select = true;
            system_sb.unselect_all();
            st.suppress_row_select = false;
        }
        if primary_sb.selected_row().as_ref() == Some(&row) {
            navigate_to(state, key);
        } else {
            primary_sb.select_row(Some(&row));
        }
    } else if let Some(row) = system_row {
        {
            let mut st = state.borrow_mut();
            st.suppress_row_select = true;
            primary_sb.unselect_all();
            st.suppress_row_select = false;
        }
        if system_sb.selected_row().as_ref() == Some(&row) {
            navigate_to(state, key);
        } else {
            system_sb.select_row(Some(&row));
        }
    } else {
        navigate_to(state, key);
    }
}

fn navigate_to(state: &Rc<RefCell<WindowState>>, key: &str) {
    let Some(entry) = find_nav_entry(key) else {
        return;
    };
    let already_built = state.borrow().pages.contains_key(key);
    if !already_built {
        let mut pre_evicted = false;
        {
            let mut st = state.borrow_mut();
            // Keep the outgoing active page alive so GtkStack can crossfade cleanly;
            // excess pages are evicted right after transition finishes (or immediately if disabled).
            let prev = st.active_key.clone();
            while st.pages.len() >= MAX_LIVE_PAGES {
                if !evict_one_lru_except(&mut st, &[key, &prev]) {
                    break;
                }
                pre_evicted = true;
            }
        }
        if pre_evicted {
            state.borrow().app_resolver.trim_cache();
            asusius_sys::mem::trim_heap();
        }
    }
    let built_page = {
        let st = state.borrow();
        if st.pages.contains_key(key) {
            None
        } else {
            let toast_ov_w = st.toast_overlay.downgrade();
            let toast_ov2_w = st.toast_overlay.downgrade();
            let badge_lbl_w = st.updates_badge.downgrade();
            let hdr_upd_w = st.updates_hdr_btn.downgrade();
            let hdr_upd_lbl_w = st.updates_hdr_label.downgrade();
            let st_nav = Rc::downgrade(state);
            let ctx = PageContext {
                hub: Rc::clone(&st.hub),
                navigate: Rc::new(move |target| {
                    if let Some(s_rc) = st_nav.upgrade() {
                        select_nav_row(&s_rc, target);
                    }
                }),
                toast: Rc::new(move |msg| {
                    if let Some(toast_ov) = toast_ov_w.upgrade() {
                        add_toast(&toast_ov, msg, 3);
                    }
                }),
                toast_action: Rc::new(move |msg, label, cb| {
                    if let Some(toast_ov2) = toast_ov2_w.upgrade() {
                        add_toast_action(&toast_ov2, msg, label, cb);
                    }
                }),
                set_updates_badge: Rc::new(move |count| {
                    if let (Some(badge_lbl), Some(hb), Some(hl)) = (
                        badge_lbl_w.upgrade(),
                        hdr_upd_w.upgrade(),
                        hdr_upd_lbl_w.upgrade(),
                    ) {
                        apply_updates_badge(&badge_lbl, &hb, &hl, count);
                    }
                }),
                app_resolver: Rc::clone(&st.app_resolver),
                window: st.window.clone(),
            };
            drop(st);
            Some(build_page(key, ctx))
        }
    };

    let (old_key, evicted, reveal_row) = {
        let mut st = state.borrow_mut();
        let prev = st.active_key.clone();
        if let Some(id) = st.park_timers.remove(key) {
            id.remove();
        }
        let restored_val = st.parked_states.remove(key);
        if let Some(mut page) = built_page {
            if !st.pages.contains_key(key) {
                if let Some(info) = st.last_static.as_ref() {
                    page.on_static_info(info);
                }
                if let Some(ds) = st.last_status.as_ref() {
                    page.on_daemon_status(ds);
                }
                if let Some(snap) = st.last_telemetry.as_ref() {
                    let tu = st.prefs.temp_unit.clone();
                    page.on_temp_unit_changed(&tu);
                    page.on_telemetry(snap, &tu);
                } else {
                    page.on_temp_unit_changed(&st.prefs.temp_unit);
                }
                if let (Some(dmi), Some(caps)) = (st.last_dmi.as_ref(), st.last_caps.as_ref()) {
                    page.on_event(&GuiEvent::CapabilitiesLoaded {
                        dmi: dmi.clone(),
                        caps: caps.clone(),
                    });
                }
                if key == "updates" {
                    if let Some(rep) = st.last_updates.as_ref() {
                        page.on_event(&GuiEvent::UpdatesChecked(Ok(rep.clone())));
                    }
                }
                if let Some(saved) = restored_val {
                    page.restore_state(saved);
                }
                st.stack.add_named(&page.widget(), Some(key));
                st.pages.insert(key.to_string(), page);
            }
        }
        if prev != key {
            if let Some(old_page) = st.pages.get_mut(&prev) {
                old_page.on_hidden();
            }
        }
        let bp_lvl = current_breakpoint_level(&st.window, &st.bps);
        let cached_svc = if key == "services" {
            st.last_services_sys.clone()
        } else {
            None
        };
        if let Some(new_page) = st.pages.get_mut(key) {
            new_page.on_shown();
            new_page.on_breakpoint(bp_lvl);
            if let Some(units) = cached_svc {
                new_page.on_event(&GuiEvent::ServicesLoaded {
                    scope: asusius_sys::services::ServiceScope::System,
                    units: Ok(units),
                });
            }
        }
        st.stack.set_visible_child_name(key);
        if matches!(key, "dgpu" | "igpu") && !st.graphics_expanded.get() {
            st.graphics_expanded.set(true);
            sync_graphics_rows(&st);
        }
        let dyn_title = st
            .page_titles
            .get(key)
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| {
                st.row_titles
                    .get(key)
                    .map(|l| l.text().to_string())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| entry.title.to_string());
        st.header_title.set_title(&dyn_title);
        st.active_key = key.to_string();
        st.lru_order.retain(|k| k != key);
        st.lru_order.push(key.to_string());
        if st.split_view.is_collapsed() {
            st.split_view.set_show_sidebar(false);
        }
        sync_active_page_demand(&st);

        let mut evicted_any = false;
        let transitioning = st.stack.is_transition_running();
        while st.pages.len() > MAX_LIVE_PAGES {
            let active = st.active_key.clone();
            let evicted = if transitioning && prev != active {
                evict_one_lru_except(&mut st, &[active.as_str(), prev.as_str()])
            } else {
                evict_one_lru(&mut st, &active)
            };
            if !evicted {
                break;
            }
            evicted_any = true;
        }

        let reveal = if entry.section == NavSection::System {
            None
        } else {
            st.row_by_key.get(key).cloned()
        };
        (prev, evicted_any, reveal)
    };

    if let Some(row) = reveal_row {
        let sb_scroll = state.borrow().sidebar_scroll.clone();
        let sb_list = state.borrow().sidebar_list.clone();
        glib::idle_add_local_once(move || {
            let adj = sb_scroll.vadjustment();
            if let Some(bounds) = row.compute_bounds(&sb_list) {
                let y = f64::from(bounds.y());
                let h = f64::from(bounds.height());
                if let Some(target) =
                    compute_sidebar_scroll_target(y, h, adj.value(), adj.page_size(), adj.upper())
                {
                    adj.set_value(target);
                }
            }
        });
    }

    if evicted {
        state.borrow().app_resolver.trim_cache();
        asusius_sys::mem::trim_heap();
        glib::idle_add_local_once(asusius_sys::mem::trim_heap);
    }

    if old_key != key {
        schedule_park(state, &old_key);
    }
}

pub(crate) fn compute_sidebar_scroll_target(
    y: f64,
    h: f64,
    val: f64,
    page_h: f64,
    upper: f64,
) -> Option<f64> {
    let max_scroll = (upper - page_h).max(0.0);
    if page_h <= 1.0 || max_scroll <= 0.5 {
        return None;
    }
    if upper - (y + h) <= 104.0 {
        return ((val - max_scroll).abs() > 0.5).then_some(max_scroll);
    }
    if y <= 56.0 {
        return (val > 0.5).then_some(0.0);
    }
    const SCROLL_MARGIN: f64 = 48.0;
    if y - SCROLL_MARGIN < val {
        Some((y - SCROLL_MARGIN).clamp(0.0, max_scroll))
    } else if y + h + SCROLL_MARGIN > val + page_h {
        Some((y + h + SCROLL_MARGIN - page_h).clamp(0.0, max_scroll))
    } else {
        None
    }
}

pub(crate) fn park_decision(is_active: bool, can_park: bool) -> ParkDecision {
    if is_active {
        ParkDecision::SkipActive
    } else if can_park {
        ParkDecision::ParkNow
    } else {
        ParkDecision::RetryLater
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParkDecision {
    SkipActive,
    ParkNow,
    RetryLater,
}

fn schedule_park(state: &Rc<RefCell<WindowState>>, key: &str) {
    if key == "dashboard" {
        return;
    }
    let present = {
        let mut st = state.borrow_mut();
        if let Some(old_id) = st.park_timers.remove(key) {
            old_id.remove();
        }
        st.pages.contains_key(key)
    };
    if !present {
        return;
    }
    let key_owned = key.to_string();
    let st_w = Rc::downgrade(state);
    let id = glib::timeout_add_seconds_local_once(PARK_AFTER_S as u32, move || {
        let mut parked = false;
        let mut retry = false;
        if let Some(st_rc) = st_w.upgrade() {
            {
                let mut st = st_rc.borrow_mut();
                st.park_timers.remove(&key_owned);
                let is_active = st.active_key == key_owned;
                let decision = st
                    .pages
                    .get(&key_owned)
                    .map(|p| park_decision(is_active, p.can_park()));
                match decision {
                    Some(ParkDecision::ParkNow) => {
                        if let Some(mut page) = st.pages.remove(&key_owned) {
                            if let Some(saved) = page.save_state() {
                                st.parked_states.insert(key_owned.clone(), saved);
                            }
                            page.on_disposed();
                            st.stack.remove(&page.widget());
                            parked = true;
                        }
                        if key_owned == "services" {
                            st.last_services_sys = None;
                        } else if key_owned == "updates" {
                            st.last_updates = None;
                        }
                        st.lru_order.retain(|k| k != &key_owned);
                    }
                    Some(ParkDecision::RetryLater) => {
                        retry = true;
                    }
                    Some(ParkDecision::SkipActive) | None => {}
                }
            }
            if parked {
                st_rc.borrow().app_resolver.trim_cache();
                asusius_sys::mem::trim_heap();
                glib::idle_add_local_once(asusius_sys::mem::trim_heap);
            } else if retry {
                schedule_park(&st_rc, &key_owned);
            }
        }
    });
    state.borrow_mut().park_timers.insert(key.to_string(), id);
}

fn update_profile_chip_ui(st: &WindowState, prof: Option<&str>) {
    let (label, icon) = profile_display_info(prof);
    st.profile_label.set_text(label);
    st.profile_icon.set_icon_name(Some(icon));
    for cls in ["tone-quiet", "tone-balanced", "tone-performance"] {
        st.profile_chip.remove_css_class(cls);
    }
    let mood = crate::widgets::PowerMood::from_profile(prof.and_then(|p| Profile::parse(p).ok()));
    st.profile_chip.add_css_class(mood.tone_class());
}

fn dispatch_gui_event(state: &Rc<RefCell<WindowState>>, ev: GuiEvent) {
    let mut st = state.borrow_mut();
    let temp_unit = st.prefs.temp_unit.clone();
    match &ev {
        GuiEvent::StaticInfo(info) => {
            if let Some(lbl) = st.row_titles.get("dgpu") {
                let short = gpu_sidebar_label(info.dgpu_name.as_deref(), "NVIDIA");
                lbl.set_text(&short);
            }
            if let Some(lbl) = st.row_titles.get("igpu") {
                let short = gpu_sidebar_label(info.igpu_name.as_deref(), "Intel");
                lbl.set_text(&short);
            }
            st.page_titles.insert(
                "dgpu".to_string(),
                gpu_vendor_title(info.dgpu_name.as_deref(), "NVIDIA graphics"),
            );
            st.page_titles.insert(
                "igpu".to_string(),
                gpu_vendor_title(info.igpu_name.as_deref(), "Intel graphics"),
            );
            for p in st.pages.values_mut() {
                p.on_static_info(info);
            }
            st.last_static = Some((**info).clone());
            sync_graphics_rows(&st);
        }
        GuiEvent::Telemetry(snap) => {
            let txt = power_state_text(
                snap.battery.percent,
                snap.battery.status.as_deref(),
                snap.battery.power_w,
            );
            let ico = battery_icon_name(snap.battery.percent, snap.battery.status.as_deref());
            st.pw_label.set_text(&txt);
            st.pw_icon.set_icon_name(Some(ico));
            st.pw_btn
                .set_tooltip_text(Some(&format!("{txt} — open Battery")));
            let active = st.active_key.clone();
            if let Some(page) = st.pages.get_mut(&active) {
                page.on_telemetry(snap, &temp_unit);
            }
            st.last_telemetry = Some((**snap).clone());
        }
        GuiEvent::Processes { procs, apps } => {
            let active = st.active_key.clone();
            if let Some(page) = st.pages.get_mut(&active) {
                page.on_processes(procs, apps);
            }
        }
        GuiEvent::DaemonStatus(ds) => {
            update_profile_chip_ui(&st, ds.profile.as_deref());
            for p in st.pages.values_mut() {
                p.on_daemon_status(ds);
            }
            st.last_status = Some((**ds).clone());
        }
        GuiEvent::UpdatesChecked(Ok(rep)) => {
            apply_updates_badge(
                &st.updates_badge,
                &st.updates_hdr_btn,
                &st.updates_hdr_label,
                rep.update_count(),
            );
            st.last_updates = Some(rep.clone());
            for p in st.pages.values_mut() {
                p.on_event(&ev);
            }
        }
        GuiEvent::ServicesLoaded {
            scope,
            units: Ok(list),
        } => {
            if *scope == asusius_sys::services::ServiceScope::System {
                st.last_services_sys = Some(list.clone());
            }
            for p in st.pages.values_mut() {
                p.on_event(&ev);
            }
        }
        GuiEvent::CapabilitiesLoaded { dmi, caps } => {
            st.last_dmi = Some(dmi.clone());
            st.last_caps = Some(caps.clone());
            for p in st.pages.values_mut() {
                p.on_event(&ev);
            }
        }
        GuiEvent::IpcPush(ipc_ev) => {
            match ipc_ev.event {
                IpcEventKind::ProfileChanged => {
                    if let Some(p) = ipc_ev.data.get("profile").and_then(|v| v.as_str()) {
                        update_profile_chip_ui(&st, Some(p));
                        if let Some(ref mut last) = st.last_status {
                            last.profile = Some(p.to_string());
                        }
                    }
                }
                IpcEventKind::ScenarioChanged => {
                    if let Some(p) = ipc_ev.data.get("profile").and_then(|v| v.as_str()) {
                        update_profile_chip_ui(&st, Some(p));
                        if let Some(ref mut last) = st.last_status {
                            last.profile = Some(p.to_string());
                        }
                    }
                    if let Some(ref mut last) = st.last_status {
                        if let Some(sc_v) = ipc_ev.data.get("scenario") {
                            last.active_scenario = sc_v.as_str().map(ToString::to_string);
                        } else if let Some(id_v) = ipc_ev.data.get("id") {
                            last.active_scenario = id_v.as_str().map(ToString::to_string);
                        }
                    }
                }
                IpcEventKind::UpdatesChanged => {
                    if let Some(cnt) = ipc_ev.data.get("count").and_then(|v| v.as_u64()) {
                        apply_updates_badge(
                            &st.updates_badge,
                            &st.updates_hdr_btn,
                            &st.updates_hdr_label,
                            cnt as usize,
                        );
                    } else if let Some(cached) = read_updates_cache() {
                        apply_updates_badge(
                            &st.updates_badge,
                            &st.updates_hdr_btn,
                            &st.updates_hdr_label,
                            cached.update_count(),
                        );
                    }
                }
                IpcEventKind::CulpritsChanged => {
                    if st.active_key == "dgpu" || st.active_key == "dashboard" {
                        st.hub.send(GuiCommand::FetchDgpuCulprits);
                    }
                }
                IpcEventKind::EffectsChanged => {
                    if let Some(ref mut last) = st.last_status {
                        if let Some(r) = ipc_ev.data.get("running").and_then(|v| v.as_bool()) {
                            last.effects.running = r;
                        }
                        if let Some(ev_eff) = ipc_ev.data.get("effect") {
                            last.effects.effect = ev_eff.as_str().map(ToString::to_string);
                        }
                        if let Some(ev_rgb) = ipc_ev.data.get("rgb") {
                            last.effects.rgb = ev_rgb.as_str().map(ToString::to_string);
                        }
                        if let Some(ev_err) = ipc_ev.data.get("error") {
                            last.effects.error = ev_err.as_str().map(ToString::to_string);
                        }
                        if let Some(ev_w) = ipc_ev.data.get("waiting") {
                            last.effects.waiting = ev_w.as_str().map(ToString::to_string);
                        }
                        if let Some(ov) = ipc_ev.data.get("override").and_then(|v| v.as_bool()) {
                            last.effects.overridden = ov;
                        }
                        if let Some(bo) = ipc_ev.data.get("backlight_off").and_then(|v| v.as_bool())
                        {
                            last.effects.backlight_off = bo;
                        }
                    }
                }
                IpcEventKind::StateUpdated => {
                    if let Some(p) = ipc_ev.data.get("profile").and_then(|v| v.as_str()) {
                        update_profile_chip_ui(&st, Some(p));
                        if let Some(ref mut last) = st.last_status {
                            last.profile = Some(p.to_string());
                        }
                    }
                    if let Some(ref mut last) = st.last_status {
                        if let Some(sc_v) = ipc_ev.data.get("active_scenario") {
                            last.active_scenario = sc_v.as_str().map(ToString::to_string);
                        }
                    }
                }
                IpcEventKind::DaemonStopping
                | IpcEventKind::SubscriptionLagged
                | IpcEventKind::TouchpadGesture => {}
            }
            for p in st.pages.values_mut() {
                p.on_event(&ev);
            }
        }
        GuiEvent::ActionOk(msg) => {
            add_toast(&st.toast_overlay, msg, 3);
            for p in st.pages.values_mut() {
                p.on_event(&ev);
            }
        }
        GuiEvent::ActionErr(err) => {
            add_toast(&st.toast_overlay, err, 6);
            for p in st.pages.values_mut() {
                p.on_event(&ev);
            }
        }
        _ => {
            for p in st.pages.values_mut() {
                p.on_event(&ev);
            }
        }
    }
}

fn build_primary_menu() -> gio::Menu {
    let root = gio::Menu::new();

    let nav_sec = gio::Menu::new();
    nav_sec.append(Some("Search pages & actions…"), Some("win.quick-jump"));
    nav_sec.append(Some("Refresh"), Some("win.refresh"));
    root.append_section(None, &nav_sec);

    let prof_sub = build_profile_menu();
    root.append_submenu(Some("Power profile"), &prof_sub);

    let scheme = gio::Menu::new();
    scheme.append(Some("Follow System"), Some("app.scheme::system"));
    scheme.append(Some("Dark (Bordeaux)"), Some("app.scheme::dark"));
    scheme.append(Some("Light (Merlot-Day)"), Some("app.scheme::light"));
    root.append_submenu(Some("Appearance"), &scheme);

    let units = gio::Menu::new();
    units.append(Some("Celsius (°C)"), Some("app.temp_unit::C"));
    units.append(Some("Fahrenheit (°F)"), Some("app.temp_unit::F"));
    root.append_submenu(Some("Temperature"), &units);

    let app_sec = gio::Menu::new();
    app_sec.append(Some("Keyboard Shortcuts"), Some("win.shortcuts"));
    app_sec.append(Some("About Asusius"), Some("win.about-page"));
    app_sec.append(Some("Quit"), Some("app.quit"));
    root.append_section(None, &app_sec);
    root
}

fn execute_palette_item(state: &Rc<RefCell<WindowState>>, id: &str) {
    if let Some(key) = id.strip_prefix("page:") {
        if find_nav_entry(key).is_some() {
            select_nav_row(state, key);
        }
        return;
    }
    let Some(act_id) = id.strip_prefix("action:") else {
        return;
    };
    let (hub, toast_overlay, app, prefs_clone, dmi, caps, status) = {
        let st = state.borrow();
        (
            Rc::clone(&st.hub),
            st.toast_overlay.clone(),
            st.app.clone(),
            st.prefs.clone(),
            st.last_dmi.clone().unwrap_or_default(),
            st.last_caps.clone().unwrap_or_default(),
            st.last_status.clone(),
        )
    };
    match act_id {
        "profile:quiet" => hub.send(GuiCommand::SetProfile(Profile::Quiet)),
        "profile:balanced" => hub.send(GuiCommand::SetProfile(Profile::Balanced)),
        "profile:performance" => hub.send(GuiCommand::SetProfile(Profile::Performance)),
        "charge:80" => hub.send(GuiCommand::SetChargeLimit(80)),
        "charge:100" => hub.send(GuiCommand::SetChargeLimit(100)),
        "charge:oneshot" => hub.send(GuiCommand::OneShotFullCharge),
        "updates:check" => {
            let skip_unreachable = AppConfig::load(Some(&config_path()))
                .map(|c| c.updates.skip_unreachable)
                .unwrap_or(false);
            hub.send(GuiCommand::RefreshUpdates {
                refresh_metadata: true,
                skip_unreachable,
            });
            add_toast(
                &toast_overlay,
                "Refreshing package lists and checking updates…",
                3,
            );
        }
        "dgpu:culprits" => {
            hub.send(GuiCommand::FetchDgpuCulprits);
            add_toast(
                &toast_overlay,
                "Checking which apps are using NVIDIA graphics…",
                3,
            );
        }
        "about:copy" => {
            let txt = crate::pages::about::format_redacted_diagnostics(
                env!("CARGO_PKG_VERSION"),
                &dmi,
                status.as_ref().and_then(|s| s.profile.as_deref()),
                "GTK4",
                &caps,
            );
            if let Some(disp) = gtk4::gdk::Display::default() {
                disp.clipboard().set_text(&txt);
                add_toast(
                    &toast_overlay,
                    "Redacted diagnostics copied to clipboard",
                    3,
                );
            }
        }
        "gamemode:on" | "gamemode:off" => {
            hub.send(GuiCommand::PatchAppConfig {
                patch: ConfigPatch::SetGameModeEnabled {
                    expected: None,
                    value: act_id == "gamemode:on",
                },
                reload_daemon: true,
            });
            add_toast(
                &toast_overlay,
                if act_id == "gamemode:on" {
                    "Game Mode enabled"
                } else {
                    "Game Mode disabled"
                },
                3,
            );
        }
        "scenario:quiet-study" | "scenario:balanced" | "scenario:docked-max" => {
            if let Some(sid) = act_id.strip_prefix("scenario:") {
                let name = match sid {
                    "quiet-study" => "Quiet Study",
                    "docked-max" => "Docked Max",
                    _ => "Everyday",
                };
                hub.send(GuiCommand::ApplyScenario(sid.to_string()));
                add_toast(&toast_overlay, &format!("Applying {name} preset…"), 3);
            }
        }
        "scenario:restore" => hub.send(GuiCommand::RestoreScenario),
        "prefs:temp" => {
            let next = if prefs_clone.temp_unit == "F" {
                "C"
            } else {
                "F"
            };
            app.activate_action("temp_unit", Some(&glib::Variant::from(next)));
        }
        "prefs:theme" => {
            let cur_scheme = app
                .action_state("scheme")
                .and_then(|v| v.str().map(str::to_string))
                .unwrap_or_else(|| prefs_clone.scheme.clone());
            let next = match cur_scheme.as_str() {
                "system" => "dark",
                "dark" => "light",
                _ => "system",
            };
            app.activate_action("scheme", Some(&glib::Variant::from(next)));
        }
        _ => {}
    }
}

fn show_quick_jump(parent: &adw::ApplicationWindow, state: &Rc<RefCell<WindowState>>) {
    let dlg = adw::Dialog::builder()
        .title("Command palette")
        .content_width(450)
        .content_height(480)
        .build();

    let tv = adw::ToolbarView::new();
    let hb = adw::HeaderBar::new();
    tv.add_top_bar(&hb);

    let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    vbox.set_margin_top(8);
    vbox.set_margin_bottom(12);
    vbox.set_margin_start(14);
    vbox.set_margin_end(14);

    let search = gtk4::SearchEntry::new();
    search.set_placeholder_text(Some("Search pages and actions…"));
    vbox.append(&search);

    let entries = Rc::new(all_palette_entries());
    let list = gtk4::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk4::SelectionMode::Single);
    list.set_focusable(false);
    for entry in entries.iter() {
        let ar = adw::ActionRow::new();
        ar.set_widget_name(&entry.id);
        let dyn_title = match entry.kind {
            PaletteKind::Page(key) => state
                .borrow()
                .page_titles
                .get(key)
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| entry.title.to_string()),
            PaletteKind::Action(_) => entry.title.to_string(),
        };
        ar.set_title(&esc(&dyn_title));
        ar.set_subtitle(&esc(entry.keywords));
        ar.add_prefix(&gtk4::Image::from_icon_name(entry.icon_name));
        let pill = gtk4::Label::new(Some(entry.badge));
        pill.add_css_class("pill");
        if matches!(entry.kind, PaletteKind::Action(_)) {
            pill.add_css_class("accent");
        } else {
            pill.add_css_class("dim");
        }
        pill.set_valign(gtk4::Align::Center);
        ar.add_suffix(&pill);
        ar.set_activatable(true);
        list.append(&ar);
    }
    if let Some(first) = list.row_at_index(0) {
        list.select_row(Some(&first));
    }

    let sc = gtk4::ScrolledWindow::new();
    sc.set_vexpand(true);
    sc.set_focusable(false);
    sc.set_child(Some(&list));
    vbox.append(&sc);

    let l_f = list.clone();
    let ents_f = Rc::clone(&entries);
    search.connect_search_changed(move |se| {
        let q = se.text().to_string();
        let vis_ids: std::collections::HashSet<&str> = filter_palette_entries(&ents_f, &q)
            .into_iter()
            .map(|e| e.id.as_str())
            .collect();
        let mut idx = 0;
        let mut first_vis: Option<gtk4::ListBoxRow> = None;
        while let Some(row) = l_f.row_at_index(idx) {
            let id = row.widget_name().to_string();
            let vis = vis_ids.contains(id.as_str());
            row.set_visible(vis);
            if vis && first_vis.is_none() {
                first_vis = Some(row);
            }
            idx += 1;
        }
        l_f.select_row(first_vis.as_ref());
    });

    let st_a = Rc::clone(state);
    let dlg_a = dlg.clone();
    list.connect_row_activated(move |_, row| {
        let id = row.widget_name().to_string();
        execute_palette_item(&st_a, &id);
        dlg_a.close();
    });

    let dlg_s = dlg.clone();
    let st_s = Rc::clone(state);
    let l_s = list;
    search.connect_activate(move |_| {
        if let Some(sel) = l_s.selected_row().filter(|r| r.is_visible()) {
            let id = sel.widget_name().to_string();
            execute_palette_item(&st_s, &id);
        }
        dlg_s.close();
    });

    tv.set_content(Some(&vbox));
    dlg.set_child(Some(&tv));
    dlg.present(Some(parent));
    search.grab_focus();
}

fn find_sidebar_row(list: &gtk4::ListBox, key: &str) -> Option<gtk4::ListBoxRow> {
    let mut idx = 0;
    while let Some(row) = list.row_at_index(idx) {
        if row.widget_name() == key {
            return Some(row);
        }
        idx += 1;
    }
    None
}

fn show_shortcuts(parent: &adw::ApplicationWindow) {
    let sw = gtk4::ShortcutsWindow::builder()
        .transient_for(parent)
        .modal(true)
        .build();
    let sec = gtk4::ShortcutsSection::builder()
        .section_name("shortcuts")
        .visible(true)
        .build();

    let grp = gtk4::ShortcutsGroup::builder()
        .title("Navigation & actions")
        .build();
    for (title, accel) in [
        ("Toggle sidebar", "F9 <Ctrl>backslash"),
        ("Command palette & quick jump", "<Ctrl>k"),
        ("Jump to top pages 1–9", "<Alt>1 <Alt>2 <Alt>3"),
        ("Refresh active page", "<Ctrl>r F5"),
        ("Keyboard shortcuts", "<Ctrl>question F1"),
        ("Quit", "<Ctrl>q <Ctrl>w"),
    ] {
        grp.add_shortcut(
            &gtk4::ShortcutsShortcut::builder()
                .title(title)
                .accelerator(accel)
                .build(),
        );
    }
    sec.add_group(&grp);

    let fc_grp = gtk4::ShortcutsGroup::builder()
        .title("Fan curve editor")
        .build();
    for (title, accel) in [
        (
            "Select previous / next point",
            "bracketleft bracketright comma period",
        ),
        ("Adjust temperature", "Left Right"),
        ("Adjust fan duty", "Up Down"),
    ] {
        fc_grp.add_shortcut(
            &gtk4::ShortcutsShortcut::builder()
                .title(title)
                .accelerator(accel)
                .build(),
        );
    }
    sec.add_group(&fc_grp);

    sw.add_section(&sec);
    sw.present();
}

#[cfg(test)]
mod tests {
    use super::{
        compute_page_demand, compute_sidebar_scroll_target, park_decision, select_lru_victim,
        PageWidget, ParkDecision,
    };
    use crate::runtime::GuiBackendHub;
    use std::cell::Cell;
    use std::sync::atomic::Ordering;

    #[test]
    fn c6_compute_page_demand_reflects_visible_page_state() {
        assert_eq!(
            compute_page_demand("dashboard", false, false, 1),
            (false, false, 1)
        );
        assert_eq!(
            compute_page_demand("processes", true, false, 2),
            (true, false, 2)
        );
        assert_eq!(
            compute_page_demand("memory", false, true, 2),
            (false, true, 2)
        );
        assert_eq!(
            compute_page_demand("memory", true, true, 2),
            (true, true, 2)
        );
    }

    struct DummyDemandPage {
        procs: bool,
        vmstat: bool,
        disposed: Cell<usize>,
        hidden: Cell<usize>,
    }

    impl PageWidget for DummyDemandPage {
        fn widget(&self) -> gtk4::Widget {
            panic!("unused in non-display demand test")
        }
        fn wants_processes(&self) -> bool {
            self.procs
        }
        fn wants_vmstat(&self) -> bool {
            self.vmstat
        }
        fn on_hidden(&mut self) {
            self.hidden.set(self.hidden.get() + 1);
        }
        fn on_disposed(&mut self) {
            self.disposed.set(self.disposed.get() + 1);
        }
    }

    #[test]
    fn c6_parking_or_disposing_background_page_never_clears_visible_page_demand() {
        let hub = GuiBackendHub::new_for_test();

        let mut mem_page = DummyDemandPage {
            procs: true,
            vmstat: true,
            disposed: Cell::new(0),
            hidden: Cell::new(0),
        };
        let mut proc_page = DummyDemandPage {
            procs: true,
            vmstat: false,
            disposed: Cell::new(0),
            hidden: Cell::new(0),
        };

        // 1) Memory (app_open=true) -> Processes -> park/dispose Memory after 30s
        let (wp, wv, hz) = compute_page_demand(
            "memory",
            mem_page.wants_processes(),
            mem_page.wants_vmstat(),
            2,
        );
        hub.set_page_demand(wp, wv, hz);
        mem_page.on_hidden();
        proc_page.on_shown();
        let (wp, wv, hz) = compute_page_demand(
            "processes",
            proc_page.wants_processes(),
            proc_page.wants_vmstat(),
            2,
        );
        hub.set_page_demand(wp, wv, hz);
        // Simulate park expiry disposing mem_page in background: must keep want_processes == true.
        mem_page.on_disposed();
        assert_eq!(mem_page.disposed.get(), 1);
        assert!(hub.want_processes.load(Ordering::Relaxed));
        assert!(!hub.want_vmstat.load(Ordering::Relaxed));

        // 2) Processes -> Memory (app_open=true) -> park/dispose Processes after 30s
        proc_page.on_hidden();
        mem_page.on_shown();
        let (wp, wv, hz) = compute_page_demand(
            "memory",
            mem_page.wants_processes(),
            mem_page.wants_vmstat(),
            2,
        );
        hub.set_page_demand(wp, wv, hz);
        proc_page.on_disposed();
        assert_eq!(proc_page.disposed.get(), 1);
        assert!(hub.want_processes.load(Ordering::Relaxed));
        assert!(hub.want_vmstat.load(Ordering::Relaxed));
    }

    #[test]
    fn park_decision_handles_active_idle_and_busy_pages() {
        assert_eq!(park_decision(true, true), ParkDecision::SkipActive);
        assert_eq!(park_decision(true, false), ParkDecision::SkipActive);
        assert_eq!(park_decision(false, true), ParkDecision::ParkNow);
        assert_eq!(park_decision(false, false), ParkDecision::RetryLater);
    }

    #[test]
    fn sidebar_scroll_target_snaps_cleanly_at_bottom_and_top() {
        // Already fits inside viewport
        assert_eq!(
            compute_sidebar_scroll_target(700.0, 40.0, 0.0, 800.0, 760.0),
            None
        );
        // Services near bottom snaps all the way to max_scroll so Updates badge is unclipped
        assert_eq!(
            compute_sidebar_scroll_target(860.0, 40.0, 200.0, 700.0, 1000.0),
            Some(300.0)
        );
        // Already at bottom -> no-op
        assert_eq!(
            compute_sidebar_scroll_target(860.0, 40.0, 300.0, 700.0, 1000.0),
            None
        );
        // Top row snaps cleanly to 0
        assert_eq!(
            compute_sidebar_scroll_target(12.0, 40.0, 120.0, 700.0, 1000.0),
            Some(0.0)
        );
        // Mid row already comfortably visible -> no-op
        assert_eq!(
            compute_sidebar_scroll_target(400.0, 40.0, 200.0, 700.0, 1000.0),
            None
        );
        // Mid row near bottom edge reveals with margin
        assert_eq!(
            compute_sidebar_scroll_target(820.0, 40.0, 100.0, 700.0, 1000.0),
            Some(208.0)
        );
    }

    #[test]
    fn select_lru_victim_protects_crossfade_pair_and_evicts_third_page() {
        let lru = vec!["cpu".to_string(), "memory".to_string(), "dgpu".to_string()];
        // During crossfade between memory (prev) and dgpu (active), cpu is evicted immediately.
        assert_eq!(
            select_lru_victim(&lru, &["dgpu", "memory"], |_| true),
            Some("cpu".to_string())
        );
        // With only the active + outgoing pair left, neither is evicted during crossfade.
        let pair = vec!["memory".to_string(), "dgpu".to_string()];
        assert_eq!(
            select_lru_victim(&pair, &["dgpu", "memory"], |_| true),
            None
        );
        // Once crossfade finishes, only active is protected so oldest idle page is evicted.
        assert_eq!(
            select_lru_victim(&pair, &["dgpu"], |_| true),
            Some("memory".to_string())
        );
        // Non-parkable oldest page is skipped for the next parkable older page.
        assert_eq!(
            select_lru_victim(&lru, &["dgpu"], |k| k != "cpu"),
            Some("memory".to_string())
        );
    }
}
