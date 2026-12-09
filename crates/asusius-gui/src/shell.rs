// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Main `AdwApplicationWindow` shell, 4 responsive breakpoints, lazy page builder,
//! 30 s page-parking timer, QuickJump (`Ctrl+K`), and `ShortcutsWindow`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use asusius_sys::procs::ProcEntry;
use asusius_sys::sampler::{AppMemoryRow, StaticSystemInfo, TelemetrySnapshot};
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{build_page, PageContext};
use crate::prefs::{load_prefs, save_prefs, UiPrefs};
use crate::runtime::{DaemonStatus, GuiBackendHub, GuiEvent};
use crate::theme::{app_icon_texture, ThemeStyles, APP_ID};
use crate::viewmodels::{find_nav_entry, fmt_watts, NavSection, NAV_ENTRIES};

pub const PARK_AFTER_S: u64 = 30;
pub const MAX_LIVE_PAGES: usize = 2;

pub trait PageWidget {
    fn widget(&self) -> gtk4::Widget;
    fn can_park(&self) -> bool {
        true
    }
    fn on_shown(&mut self) {}
    fn on_hidden(&mut self) {}
    fn on_telemetry(&mut self, _snap: &TelemetrySnapshot, _temp_unit: &str) {}
    fn on_static_info(&mut self, _info: &StaticSystemInfo) {}
    fn on_processes(&mut self, _procs: &[ProcEntry], _apps: &[AppMemoryRow]) {}
    fn on_daemon_status(&mut self, _status: &DaemonStatus) {}
    fn on_event(&mut self, _ev: &GuiEvent) {}
}

struct WindowState {
    window: adw::ApplicationWindow,
    stack: gtk4::Stack,
    toast_overlay: adw::ToastOverlay,
    split_view: adw::NavigationSplitView,
    sidebar_list: gtk4::ListBox,
    header_title: adw::WindowTitle,
    profile_chip: gtk4::Label,
    battery_chip: gtk4::Label,
    pages: HashMap<String, Box<dyn PageWidget>>,
    park_timers: HashMap<String, glib::SourceId>,
    lru_order: Vec<String>,
    active_key: String,
    prefs: UiPrefs,
    hub: Rc<GuiBackendHub>,
    last_static: Option<StaticSystemInfo>,
    last_status: Option<DaemonStatus>,
    last_telemetry: Option<TelemetrySnapshot>,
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
    let app = adw::Application::builder().application_id(APP_ID).build();

    let init_page = Rc::new(RefCell::new(initial_page));
    let styles_holder: Rc<RefCell<Option<Rc<ThemeStyles>>>> = Rc::new(RefCell::new(None));

    app.connect_startup(glib::clone!(
        #[strong]
        styles_holder,
        move |app| {
            init_app_theme_and_actions(app, &styles_holder);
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
        let win = build_main_window(app, &target);
        win.present();
    });

    app
}

fn apply_color_scheme(scheme: &str) {
    let sm = adw::StyleManager::default();
    sm.set_color_scheme(match scheme {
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
        if let Some(s) = param.and_then(|v| v.str()) {
            act.set_state(&s.to_variant());
            apply_color_scheme(s);
            let mut p = load_prefs();
            p.scheme = s.to_string();
            let _ = save_prefs(&p);
        }
    });
    app.add_action(&scheme_act);

    let temp_act = gio::SimpleAction::new_stateful(
        "temp_unit",
        Some(glib::VariantTy::STRING),
        &prefs.temp_unit.to_variant(),
    );
    temp_act.connect_activate(|act, param| {
        if let Some(u) = param.and_then(|v| v.str()) {
            act.set_state(&u.to_variant());
            let mut p = load_prefs();
            p.temp_unit = u.to_string();
            let _ = save_prefs(&p);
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
        let sb = self.state.borrow().sidebar_list.clone();
        if let Some(row) = find_sidebar_row(&sb, key) {
            sb.select_row(Some(&row));
        } else {
            navigate_to(&self.state, key);
        }
    }

    pub fn resize(&self, width: i32, height: i32) {
        self.window.set_default_size(width, height);
    }

    pub fn active_allocation(&self) -> (i32, i32) {
        let child = self.state.borrow().stack.visible_child();
        child.map(|w| (w.width(), w.height())).unwrap_or((0, 0))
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
                page.on_hidden();
                st.stack.remove(&page.widget());
                trimmed = true;
            }
            st.lru_order.retain(|k| k != &key);
        }
        drop(st);
        if trimmed {
            asusius_sys::mem::trim_heap();
        }
    }

    pub fn close(&self) {
        self.window.close();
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

fn build_main_window_internal(
    app: &adw::Application,
    initial_page: &str,
) -> (adw::ApplicationWindow, Rc<RefCell<WindowState>>) {
    let win = adw::ApplicationWindow::builder()
        .application(app)
        .title("Asusius")
        .default_width(1160)
        .default_height(740)
        .width_request(340)
        .height_request(440)
        .build();

    let (ev_tx, ev_rx) = async_channel::bounded::<GuiEvent>(256);
    let hub = Rc::new(GuiBackendHub::start(ev_tx));

    let split_view = adw::NavigationSplitView::new();
    split_view.set_min_sidebar_width(210.0);
    split_view.set_max_sidebar_width(260.0);
    split_view.set_sidebar_width_fraction(0.24);

    // Sidebar page
    let sidebar_page = adw::NavigationPage::builder().title("Asusius").build();
    let sidebar_toolbar = adw::ToolbarView::new();
    let sb_header = adw::HeaderBar::new();
    let brand_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    if let Some(tex) = app_icon_texture() {
        let img = gtk4::Image::from_paintable(Some(&tex));
        img.set_pixel_size(22);
        brand_box.append(&img);
    }
    let brand_lbl = gtk4::Label::new(Some("Asusius"));
    brand_lbl.add_css_class("heading");
    brand_box.append(&brand_lbl);
    sb_header.set_title_widget(Some(&brand_box));

    let jump_btn = gtk4::Button::from_icon_name("system-search-symbolic");
    jump_btn.set_tooltip_text(Some("Quick jump (Ctrl+K)"));
    sb_header.pack_end(&jump_btn);
    sidebar_toolbar.add_top_bar(&sb_header);

    let sidebar_list = gtk4::ListBox::new();
    sidebar_list.set_selection_mode(gtk4::SelectionMode::Single);
    sidebar_list.add_css_class("navigation-sidebar");

    let mut row_by_key: HashMap<String, gtk4::ListBoxRow> = HashMap::new();
    let mut last_section: Option<NavSection> = None;
    for entry in &NAV_ENTRIES {
        if last_section != Some(entry.section) {
            last_section = Some(entry.section);
            let hdr_row = gtk4::ListBoxRow::new();
            hdr_row.set_selectable(false);
            hdr_row.set_activatable(false);
            let lbl = gtk4::Label::new(Some(match entry.section {
                NavSection::Monitor => "MONITOR",
                NavSection::Control => "CONTROL",
            }));
            lbl.add_css_class("sidebar-section");
            lbl.set_xalign(0.0);
            hdr_row.set_child(Some(&lbl));
            sidebar_list.append(&hdr_row);
        }
        let row = gtk4::ListBoxRow::new();
        row.set_widget_name(entry.key);
        let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        hbox.set_margin_top(6);
        hbox.set_margin_bottom(6);
        hbox.set_margin_start(6);
        hbox.set_margin_end(6);
        let ico = gtk4::Image::from_icon_name(entry.icon_name);
        let lbl = gtk4::Label::new(Some(entry.title));
        lbl.set_xalign(0.0);
        lbl.set_hexpand(true);
        hbox.append(&ico);
        hbox.append(&lbl);
        row.set_child(Some(&hbox));
        row_by_key.insert(entry.key.to_string(), row.clone());
        sidebar_list.append(&row);
    }

    let sb_scroll = gtk4::ScrolledWindow::new();
    sb_scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    sb_scroll.set_child(Some(&sidebar_list));
    sidebar_toolbar.set_content(Some(&sb_scroll));
    sidebar_page.set_child(Some(&sidebar_toolbar));
    split_view.set_sidebar(Some(&sidebar_page));

    // Content page
    let content_page = adw::NavigationPage::builder().title("Overview").build();
    let content_toolbar = adw::ToolbarView::new();
    let hdr = adw::HeaderBar::new();
    let header_title = adw::WindowTitle::new("Overview", "");
    hdr.set_title_widget(Some(&header_title));

    let profile_chip = gtk4::Label::new(Some("Balanced"));
    profile_chip.add_css_class("pill");
    profile_chip.add_css_class("dim");
    hdr.pack_start(&profile_chip);

    let battery_chip = gtk4::Label::new(Some("–"));
    battery_chip.add_css_class("pill");
    battery_chip.add_css_class("dim");

    let menu_btn = gtk4::MenuButton::new();
    menu_btn.set_icon_name("open-menu-symbolic");
    menu_btn.set_tooltip_text(Some("Preferences & shortcuts"));
    menu_btn.set_menu_model(Some(&build_primary_menu()));

    hdr.pack_end(&menu_btn);
    hdr.pack_end(&battery_chip);
    content_toolbar.add_top_bar(&hdr);

    let stack = gtk4::Stack::new();
    stack.set_transition_type(gtk4::StackTransitionType::Crossfade);
    stack.set_transition_duration(140);
    stack.set_hhomogeneous(false);
    stack.set_vhomogeneous(false);
    stack.set_vexpand(true);
    stack.set_hexpand(true);

    let toast_overlay = adw::ToastOverlay::new();
    toast_overlay.set_child(Some(&stack));
    content_toolbar.set_content(Some(&toast_overlay));
    content_page.set_child(Some(&content_toolbar));
    split_view.set_content(Some(&content_page));

    win.set_content(Some(&split_view));

    // All 4 responsive Adw.Breakpoints matching window.py (900, 720, 640, 460 sp).
    // Note: AdwBreakpoint instances are mutually exclusive in Libadwaita (only the
    // narrowest matching breakpoint is active), so narrower breakpoints must repeat
    // all wider setters.
    for width_sp in [900i32, 720, 640, 460] {
        let bp = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            width_sp as f64,
            adw::LengthUnit::Sp,
        ));
        if width_sp <= 720 {
            bp.add_setter(&split_view, "collapsed", Some(&true.to_value()));
        }
        if width_sp <= 640 {
            bp.add_setter(&battery_chip, "visible", Some(&false.to_value()));
        }
        if width_sp <= 460 {
            bp.add_setter(&profile_chip, "visible", Some(&false.to_value()));
        }
        win.add_breakpoint(bp);
    }

    let state = Rc::new(RefCell::new(WindowState {
        window: win.clone(),
        stack,
        toast_overlay,
        split_view,
        sidebar_list: sidebar_list.clone(),
        header_title,
        profile_chip,
        battery_chip,
        pages: HashMap::new(),
        park_timers: HashMap::new(),
        lru_order: vec![initial_page.to_string()],
        active_key: initial_page.to_string(),
        prefs: load_prefs(),
        hub,
        last_static: None,
        last_status: None,
        last_telemetry: None,
    }));

    // Row selection navigation
    let st_sel = Rc::clone(&state);
    sidebar_list.connect_row_selected(move |_, row| {
        if let Some(r) = row {
            let key = r.widget_name().to_string();
            if find_nav_entry(&key).is_some() {
                navigate_to(&st_sel, &key);
            }
        }
    });

    // QuickJump button + Ctrl+K action
    let st_jmp = Rc::clone(&state);
    let win_j = win.clone();
    jump_btn.connect_clicked(move |_| show_quick_jump(&win_j, &st_jmp));

    let quick_jump_act = gio::SimpleAction::new("quick-jump", None);
    let st_qj = Rc::clone(&state);
    let win_qj = win.clone();
    quick_jump_act.connect_activate(move |_, _| show_quick_jump(&win_qj, &st_qj));
    win.add_action(&quick_jump_act);
    app.set_accels_for_action("win.quick-jump", &["<Ctrl>k"]);

    let shortcuts_act = gio::SimpleAction::new("shortcuts", None);
    let win_sc = win.clone();
    shortcuts_act.connect_activate(move |_, _| show_shortcuts(&win_sc));
    win.add_action(&shortcuts_act);
    app.set_accels_for_action("win.shortcuts", &["<Ctrl>question", "F1"]);

    // Select initial page
    if let Some(row) = row_by_key.get(initial_page) {
        sidebar_list.select_row(Some(row));
    } else {
        navigate_to(&state, initial_page);
    }

    // Consume background events on GTK main thread via async_channel
    glib::MainContext::default().spawn_local(glib::clone!(
        #[weak]
        win,
        #[strong]
        state,
        async move {
            let _keep_win = &win;
            while let Ok(ev) = ev_rx.recv().await {
                dispatch_gui_event(&state, ev);
            }
        }
    ));

    (win, state)
}

fn navigate_to(state: &Rc<RefCell<WindowState>>, key: &str) {
    let Some(entry) = find_nav_entry(key) else {
        return;
    };
    let built_page = {
        let st = state.borrow();
        if st.pages.contains_key(key) {
            None
        } else {
            let toast_ov = st.toast_overlay.clone();
            let sb = st.sidebar_list.clone();
            let st_nav = Rc::downgrade(state);
            let ctx = PageContext {
                hub: Rc::clone(&st.hub),
                navigate: Rc::new(move |target| {
                    let row_opt = find_sidebar_row(&sb, target);
                    if let Some(row) = row_opt {
                        sb.select_row(Some(&row));
                    } else if let Some(s_rc) = st_nav.upgrade() {
                        navigate_to(&s_rc, target);
                    }
                }),
                toast: Rc::new(move |msg| {
                    toast_ov.add_toast(adw::Toast::new(msg));
                }),
                window: st.window.clone(),
            };
            drop(st);
            Some(build_page(key, ctx))
        }
    };

    let (old_key, evicted) = {
        let mut st = state.borrow_mut();
        let prev = st.active_key.clone();
        if let Some(id) = st.park_timers.remove(key) {
            id.remove();
        }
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
                    page.on_telemetry(snap, &tu);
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
        if let Some(new_page) = st.pages.get_mut(key) {
            new_page.on_shown();
        }
        st.stack.set_visible_child_name(key);
        st.header_title.set_title(entry.title);
        st.active_key = key.to_string();
        st.lru_order.retain(|k| k != key);
        st.lru_order.push(key.to_string());
        st.split_view.set_show_content(true);
        st.hub.set_page_demand(
            matches!(key, "processes" | "memory"),
            key == "memory",
            entry.sample_hz,
        );

        let mut evicted_any = false;
        while st.pages.len() > MAX_LIVE_PAGES {
            let victim = st
                .lru_order
                .iter()
                .find(|k| {
                    k.as_str() != st.active_key && st.pages.get(*k).is_some_and(|p| p.can_park())
                })
                .cloned();
            let Some(vkey) = victim else {
                break;
            };
            if let Some(id) = st.park_timers.remove(&vkey) {
                id.remove();
            }
            if let Some(mut page) = st.pages.remove(&vkey) {
                page.on_hidden();
                st.stack.remove(&page.widget());
                evicted_any = true;
            }
            st.lru_order.retain(|k| k != &vkey);
        }

        (prev, evicted_any)
    };

    if evicted {
        asusius_sys::mem::trim_heap();
    }

    if old_key != key {
        schedule_park(state, &old_key);
    }
}

fn schedule_park(state: &Rc<RefCell<WindowState>>, key: &str) {
    let can_park = {
        let st = state.borrow();
        st.pages.get(key).is_some_and(|p| p.can_park())
    };
    if !can_park {
        return;
    }
    let key_owned = key.to_string();
    let st_w = Rc::downgrade(state);
    let id = glib::timeout_add_seconds_local_once(PARK_AFTER_S as u32, move || {
        let mut parked = false;
        if let Some(st_rc) = st_w.upgrade() {
            let mut st = st_rc.borrow_mut();
            st.park_timers.remove(&key_owned);
            if st.active_key != key_owned && st.pages.get(&key_owned).is_some_and(|p| p.can_park())
            {
                if let Some(mut page) = st.pages.remove(&key_owned) {
                    page.on_hidden();
                    st.stack.remove(&page.widget());
                    parked = true;
                }
                st.lru_order.retain(|k| k != &key_owned);
            }
        }
        if parked {
            asusius_sys::mem::trim_heap();
        }
    });
    state.borrow_mut().park_timers.insert(key.to_string(), id);
}

fn dispatch_gui_event(state: &Rc<RefCell<WindowState>>, ev: GuiEvent) {
    let mut st = state.borrow_mut();
    st.prefs = load_prefs();
    let temp_unit = st.prefs.temp_unit.clone();
    match &ev {
        GuiEvent::StaticInfo(info) => {
            for p in st.pages.values_mut() {
                p.on_static_info(info);
            }
            st.last_static = Some((**info).clone());
        }
        GuiEvent::Telemetry(snap) => {
            let bat = match snap.battery.percent {
                Some(pct) => format!("{pct}% · {}", fmt_watts(snap.battery.power_w)),
                None => "AC".into(),
            };
            st.battery_chip.set_text(&bat);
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
            if let Some(ref prof) = ds.profile {
                let mut ch = prof.chars();
                let title = match ch.next() {
                    Some(c) => c.to_uppercase().collect::<String>() + ch.as_str(),
                    None => prof.clone(),
                };
                st.profile_chip.set_text(&title);
            }
            for p in st.pages.values_mut() {
                p.on_daemon_status(ds);
            }
            st.last_status = Some((**ds).clone());
        }
        GuiEvent::ActionOk(msg) => {
            st.toast_overlay.add_toast(adw::Toast::new(msg));
            for p in st.pages.values_mut() {
                p.on_event(&ev);
            }
        }
        GuiEvent::ActionErr(err) => {
            let t = adw::Toast::new(err);
            t.set_timeout(5);
            st.toast_overlay.add_toast(t);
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
    let scheme = gio::Menu::new();
    scheme.append(Some("Follow System"), Some("app.scheme::system"));
    scheme.append(Some("Dark (Bordeaux)"), Some("app.scheme::dark"));
    scheme.append(Some("Light (Merlot-Day)"), Some("app.scheme::light"));
    root.append_section(Some("Appearance"), &scheme);

    let units = gio::Menu::new();
    units.append(Some("Celsius (°C)"), Some("app.temp_unit::C"));
    units.append(Some("Fahrenheit (°F)"), Some("app.temp_unit::F"));
    root.append_section(Some("Temperature"), &units);

    let app_sec = gio::Menu::new();
    app_sec.append(Some("Keyboard Shortcuts"), Some("win.shortcuts"));
    app_sec.append(Some("Quit"), Some("app.quit"));
    root.append_section(None, &app_sec);
    root
}

fn show_quick_jump(parent: &adw::ApplicationWindow, state: &Rc<RefCell<WindowState>>) {
    let dlg = adw::Dialog::builder()
        .title("Jump to Page")
        .content_width(360)
        .content_height(380)
        .build();
    let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    vbox.set_margin_top(12);
    vbox.set_margin_bottom(12);
    vbox.set_margin_start(12);
    vbox.set_margin_end(12);

    let search = gtk4::SearchEntry::new();
    search.set_placeholder_text(Some("Search pages or settings…"));
    vbox.append(&search);

    let list = gtk4::ListBox::new();
    list.add_css_class("boxed-list");
    for entry in &NAV_ENTRIES {
        let row = gtk4::ListBoxRow::new();
        row.set_widget_name(entry.key);
        let ar = adw::ActionRow::new();
        ar.set_title(&glib::markup_escape_text(entry.title));
        ar.set_subtitle(&glib::markup_escape_text(entry.keywords));
        ar.set_activatable(false);
        row.set_child(Some(&ar));
        list.append(&row);
    }
    let sc = gtk4::ScrolledWindow::new();
    sc.set_vexpand(true);
    sc.set_child(Some(&list));
    vbox.append(&sc);

    let l_f = list.clone();
    search.connect_search_changed(move |se| {
        let q = se.text().to_ascii_lowercase();
        let mut idx = 0;
        while let Some(row) = l_f.row_at_index(idx) {
            let key = row.widget_name().to_string();
            let vis = q.is_empty()
                || find_nav_entry(&key).is_some_and(|e| {
                    e.title.to_ascii_lowercase().contains(&q)
                        || e.keywords.to_ascii_lowercase().contains(&q)
                        || e.key.contains(&q)
                });
            row.set_visible(vis);
            idx += 1;
        }
    });

    let st_a = Rc::clone(state);
    let dlg_a = dlg.clone();
    list.connect_row_activated(move |_, row| {
        let key = row.widget_name().to_string();
        if find_nav_entry(&key).is_some() {
            if let Some(sb_row) = find_sidebar_row(&st_a.borrow().sidebar_list, &key) {
                st_a.borrow().sidebar_list.select_row(Some(&sb_row));
            } else {
                navigate_to(&st_a, &key);
            }
        }
        dlg_a.close();
    });

    let dlg_s = dlg.clone();
    let st_s = Rc::clone(state);
    let l_s = list;
    search.connect_activate(move |_| {
        let mut idx = 0;
        while let Some(row) = l_s.row_at_index(idx) {
            if row.is_visible() {
                let key = row.widget_name().to_string();
                if let Some(sb_row) = find_sidebar_row(&st_s.borrow().sidebar_list, &key) {
                    st_s.borrow().sidebar_list.select_row(Some(&sb_row));
                }
                break;
            }
            idx += 1;
        }
        dlg_s.close();
    });

    dlg.set_child(Some(&vbox));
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
    let grp = gtk4::ShortcutsGroup::builder().title("Navigation").build();
    grp.add_shortcut(
        &gtk4::ShortcutsShortcut::builder()
            .title("Quick jump")
            .accelerator("<Ctrl>k")
            .build(),
    );
    grp.add_shortcut(
        &gtk4::ShortcutsShortcut::builder()
            .title("Keyboard shortcuts")
            .accelerator("<Ctrl>question")
            .build(),
    );
    grp.add_shortcut(
        &gtk4::ShortcutsShortcut::builder()
            .title("Quit")
            .accelerator("<Ctrl>q")
            .build(),
    );
    sec.add_group(&grp);
    sw.add_section(&sec);
    sw.present();
}
