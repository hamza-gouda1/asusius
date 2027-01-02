// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Native GTK4 + libadwaita implementations of all 21 Asusius pages
//! (`10` Monitor pages + `11` Control pages).

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use asusius_sys::procs::{ProcEntry, ProcessWalker};
use gtk4::gdk;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::app_info::{AppResolver, ResolvedApp};
use crate::runtime::GuiBackendHub;
use crate::shell::PageWidget;

pub mod about;
pub mod agent;
pub mod automation;
pub mod battery;
pub mod cpu;
pub mod dashboard;
pub mod dgpu;
pub mod display;
pub mod fanmon;
pub mod fans;
pub mod gestures;
pub mod gpu;
pub mod igpu;
pub mod keyboard;
pub mod memory;
pub mod network;
pub mod performance;
pub mod processes;
pub mod services;
pub mod storage;
pub mod updates;

pub type ToastActionCb = Rc<dyn Fn(&str, &str, Box<dyn Fn()>)>;

#[derive(Clone)]
pub struct PageContext {
    pub hub: Rc<GuiBackendHub>,
    pub navigate: Rc<dyn Fn(&str)>,
    pub toast: Rc<dyn Fn(&str)>,
    pub toast_action: ToastActionCb,
    pub set_updates_badge: Rc<dyn Fn(usize)>,
    pub app_resolver: Rc<AppResolver>,
    pub window: adw::ApplicationWindow,
}

pub fn build_page(key: &str, ctx: PageContext) -> Box<dyn PageWidget> {
    match key {
        "dashboard" => Box::new(dashboard::DashboardPage::new(ctx)),
        "processes" => Box::new(processes::ProcessesPage::new(ctx)),
        "services" => Box::new(services::ServicesPage::new(ctx)),
        "cpu" => Box::new(cpu::CpuPage::new(ctx)),
        "memory" => Box::new(memory::MemoryPage::new(ctx)),
        "dgpu" => Box::new(dgpu::DgpuPage::new(ctx)),
        "igpu" => Box::new(igpu::IgpuPage::new(ctx)),
        "fanmon" => Box::new(fanmon::FanMonPage::new(ctx)),
        "storage" => Box::new(storage::StoragePage::new(ctx)),
        "network" => Box::new(network::NetworkPage::new(ctx)),
        "performance" => Box::new(performance::PerformancePage::new(ctx)),
        "fans" => Box::new(fans::FansPage::new(ctx)),
        "gpu" => Box::new(gpu::GpuPage::new(ctx)),
        "display" => Box::new(display::DisplayPage::new(ctx)),
        "gestures" => Box::new(gestures::GesturesPage::new(ctx)),
        "battery" => Box::new(battery::BatteryPage::new(ctx)),
        "keyboard" => Box::new(keyboard::KeyboardPage::new(ctx)),
        "automation" => Box::new(automation::AutomationPage::new(ctx)),
        "agent" => Box::new(agent::AgentPage::new(ctx)),
        "updates" => Box::new(updates::UpdatesPage::new(ctx)),
        "about" => Box::new(about::AboutPage::new(ctx)),
        _ => Box::new(about::AboutPage::new(ctx)),
    }
}

pub fn monitor_scroll_page(inner: &impl IsA<gtk4::Widget>) -> gtk4::ScrolledWindow {
    let clamp = adw::Clamp::new();
    clamp.set_maximum_size(1200);
    clamp.set_tightening_threshold(1000);
    clamp.set_margin_top(20);
    clamp.set_margin_bottom(28);
    clamp.set_margin_start(20);
    clamp.set_margin_end(20);
    clamp.set_child(Some(inner));

    let sc = gtk4::ScrolledWindow::new();
    sc.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    sc.set_vexpand(true);
    sc.set_hexpand(true);
    sc.set_focusable(false);
    sc.set_child(Some(&clamp));
    sc
}

pub fn widen_clamp(root: &impl IsA<gtk4::Widget>, maximum: i32, tightening: i32) {
    let mut stack: Vec<gtk4::Widget> = vec![root.clone().upcast()];
    while let Some(w) = stack.pop() {
        if let Some(clamp) = w.downcast_ref::<adw::Clamp>() {
            clamp.set_maximum_size(maximum);
            clamp.set_tightening_threshold(tightening);
            return;
        }
        let mut child = w.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            stack.push(c);
        }
    }
}

pub fn wrap_group_title(group: &adw::PreferencesGroup) {
    let mut stack: Vec<gtk4::Widget> = vec![group.clone().upcast()];
    while let Some(w) = stack.pop() {
        if let Some(lbl) = w.downcast_ref::<gtk4::Label>() {
            if lbl.has_css_class("heading") {
                lbl.set_wrap(true);
                lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
                lbl.set_ellipsize(gtk4::pango::EllipsizeMode::None);
                lbl.set_lines(-1);
                return;
            }
        }
        let mut child = w.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            stack.push(c);
        }
    }
}

pub fn prefs_scroll_page(groups: &[&adw::PreferencesGroup]) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::new();
    for g in groups {
        page.add(*g);
    }
    widen_clamp(&page, 860, 700);
    page
}

/// Shared monitor section panel styled with `.tile` + `.monitor-panel` and `.tile-title` (`f532e93:monitor_base.py`).
pub fn monitor_panel(
    title: &str,
    icon_name: Option<&str>,
    suffix: Option<&gtk4::Widget>,
) -> (gtk4::Box, gtk4::Box) {
    let panel = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    panel.add_css_class("tile");
    panel.add_css_class("monitor-panel");

    let head = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    if let Some(ico) = icon_name {
        let img = gtk4::Image::from_icon_name(ico);
        img.add_css_class("tile-icon");
        head.append(&img);
    }
    let t = gtk4::Label::new(Some(title));
    t.add_css_class("tile-title");
    t.add_css_class("panel-title");
    t.set_xalign(0.0);
    t.set_hexpand(true);
    t.set_wrap(true);
    t.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    head.append(&t);

    let suffix_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    if let Some(s) = suffix {
        suffix_box.append(s);
    }
    head.append(&suffix_box);
    panel.append(&head);
    (panel, suffix_box)
}

pub fn stat_cell(caption: &str, init_val: &str, tooltip: Option<&str>) -> (gtk4::Box, gtk4::Label) {
    let bx = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    bx.add_css_class("stat-cell");
    let cap = gtk4::Label::new(Some(caption));
    cap.add_css_class("stat-caption");
    cap.set_xalign(0.0);
    cap.set_wrap(true);
    cap.set_wrap_mode(gtk4::pango::WrapMode::WordChar);

    let val = gtk4::Label::new(Some(init_val));
    val.add_css_class("stat-cell-value");
    val.add_css_class("numeric");
    val.set_xalign(0.0);
    val.set_wrap(true);
    val.set_wrap_mode(gtk4::pango::WrapMode::WordChar);

    bx.append(&cap);
    bx.append(&val);
    if let Some(tip) = tooltip {
        bx.set_tooltip_text(Some(tip));
    }
    (bx, val)
}

pub fn stat_grid(
    cells: &[(&str, &str)],
    min_per_line: u32,
    max_per_line: u32,
) -> (gtk4::FlowBox, Vec<gtk4::Label>) {
    let fb = gtk4::FlowBox::new();
    fb.set_selection_mode(gtk4::SelectionMode::None);
    fb.set_homogeneous(true);
    fb.set_min_children_per_line(min_per_line.max(1));
    fb.set_max_children_per_line(max_per_line.max(1));
    fb.set_column_spacing(10);
    fb.set_row_spacing(10);
    let mut vals = Vec::with_capacity(cells.len());
    for (cap, init) in cells {
        let (cell, val) = stat_cell(cap, init, None);
        fb.insert(&cell, -1);
        if let Some(child) = cell.parent() {
            child.set_focusable(false);
        }
        vals.push(val);
    }
    (fb, vals)
}

pub fn stat_strip(
    cells: &[(&str, &str)],
    min_per_line: u32,
    max_per_line: u32,
) -> (gtk4::Box, Vec<gtk4::Label>) {
    let wrap = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    wrap.add_css_class("stat-strip");
    let (grid, vals) = stat_grid(cells, min_per_line, max_per_line);
    wrap.append(&grid);
    (wrap, vals)
}

/// Unified two-tier hero KPI strip placed above a monitor page's primary chart (no top rule):
/// item 0 uses `.hero-kpi-primary` (2.0em, weight 600, tnum); items 1..N use `.hero-kpi-secondary`
/// (1.32em, weight 600, tnum) so the primary metric leads clearly without dwarfing companions.
pub fn hero_kpi_strip(
    cells: &[(&str, &str)],
    min_per_line: u32,
    max_per_line: u32,
) -> (gtk4::FlowBox, Vec<gtk4::Label>) {
    let fb = gtk4::FlowBox::new();
    fb.add_css_class("hero-kpi-strip");
    fb.set_selection_mode(gtk4::SelectionMode::None);
    fb.set_homogeneous(false);
    fb.set_min_children_per_line(min_per_line.max(1));
    fb.set_max_children_per_line(max_per_line.max(1));
    fb.set_column_spacing(20);
    fb.set_row_spacing(8);
    let mut vals = Vec::with_capacity(cells.len());
    for (idx, (cap, init)) in cells.iter().enumerate() {
        let bx = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        bx.set_valign(gtk4::Align::End);
        let cap_lbl = gtk4::Label::new(Some(cap));
        cap_lbl.add_css_class("hero-kpi-label");
        cap_lbl.set_xalign(0.0);
        cap_lbl.set_wrap(true);
        cap_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);

        let val_lbl = gtk4::Label::new(Some(init));
        val_lbl.add_css_class(if idx == 0 {
            "hero-kpi-primary"
        } else {
            "hero-kpi-secondary"
        });
        val_lbl.add_css_class("numeric");
        val_lbl.set_xalign(0.0);
        val_lbl.set_wrap(true);
        val_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);

        bx.append(&cap_lbl);
        bx.append(&val_lbl);
        fb.insert(&bx, -1);
        if let Some(child) = bx.parent() {
            child.set_focusable(false);
        }
        vals.push(val_lbl);
    }
    (fb, vals)
}

pub fn attention_banner(title: &str, button_label: Option<&str>) -> adw::Banner {
    let banner = adw::Banner::new(&esc(title));
    if let Some(lbl) = button_label {
        banner.set_button_label(Some(lbl));
    }
    banner.set_revealed(false);
    banner
}

pub fn monitor_note(text: &str) -> gtk4::Label {
    let lbl = gtk4::Label::new(Some(text));
    lbl.add_css_class("monitor-note");
    lbl.set_xalign(0.0);
    lbl.set_wrap(true);
    lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    lbl
}

pub fn hero_header(
    title: &str,
    subtitle: &str,
) -> (gtk4::Box, gtk4::Label, gtk4::Label, gtk4::Box) {
    let bx = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    let titles = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    titles.set_hexpand(true);
    let t = gtk4::Label::new(Some(title));
    t.add_css_class("hero-heading");
    t.set_xalign(0.0);
    t.set_wrap(true);
    t.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    let s = gtk4::Label::new(Some(subtitle));
    s.add_css_class("section-caption");
    s.set_xalign(0.0);
    s.set_wrap(true);
    s.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    titles.append(&t);
    titles.append(&s);
    bx.append(&titles);

    let pills = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    pills.set_valign(gtk4::Align::Center);
    bx.append(&pills);
    (bx, t, s, pills)
}

pub fn a11y_name(widget: &(impl IsA<gtk4::Widget> + IsA<gtk4::Accessible>), text: &str) {
    widget.update_property(&[gtk4::accessible::Property::Label(text)]);
    widget.set_widget_name(&format!("a11y:{text}"));
}

pub fn kpi_card(title: &str, init_val: &str, sub: &str) -> (gtk4::Box, gtk4::Label, gtk4::Label) {
    let card = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    card.add_css_class("card");
    card.set_margin_top(2);
    card.set_margin_bottom(2);
    card.set_margin_start(2);
    card.set_margin_end(2);

    let pad = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    pad.set_margin_top(12);
    pad.set_margin_bottom(12);
    pad.set_margin_start(14);
    pad.set_margin_end(14);

    let t_lbl = gtk4::Label::new(Some(title));
    t_lbl.add_css_class("stat-title");
    t_lbl.set_xalign(0.0);

    let v_lbl = gtk4::Label::new(Some(init_val));
    v_lbl.add_css_class("stat-value");
    v_lbl.add_css_class("numeric");
    v_lbl.set_xalign(0.0);

    let s_lbl = gtk4::Label::new(Some(sub));
    s_lbl.add_css_class("stat-sub");
    s_lbl.set_xalign(0.0);
    s_lbl.set_wrap(true);
    s_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);

    pad.append(&t_lbl);
    pad.append(&v_lbl);
    pad.append(&s_lbl);
    card.append(&pad);
    (card, v_lbl, s_lbl)
}

pub fn pill_label(text: &str, tone: &str) -> gtk4::Label {
    let lbl = gtk4::Label::new(Some(text));
    lbl.add_css_class("pill");
    if !tone.is_empty() {
        lbl.add_css_class(tone);
    }
    lbl.set_valign(gtk4::Align::Center);
    lbl
}

pub fn set_pill_tone(lbl: &gtk4::Label, text: &str, tone: &str) {
    lbl.set_text(text);
    for cls in ["ok", "warn", "err", "dim", "sleeping"] {
        lbl.remove_css_class(cls);
    }
    if !tone.is_empty() {
        lbl.add_css_class(tone);
    }
}

/// Escape plain text for libadwaita properties that parse Pango markup
/// (`AdwPreferencesGroup` titles/descriptions and `AdwPreferencesRow` titles/subtitles).
pub fn esc(s: &str) -> String {
    gtk4::glib::markup_escape_text(s).to_string()
}

pub fn info_row(title: &str, subtitle: &str, icon_name: &str) -> adw::ActionRow {
    let row = adw::ActionRow::new();
    row.set_title(&esc(title));
    if !subtitle.is_empty() {
        row.set_subtitle(&esc(subtitle));
    }
    row.set_subtitle_lines(0);
    if !icon_name.is_empty() {
        row.add_prefix(&gtk4::Image::from_icon_name(icon_name));
    }
    row
}

pub fn action_button(label: &str, css_class: &str, icon_name: Option<&str>) -> gtk4::Button {
    let btn = if let Some(ico) = icon_name {
        let bx = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        bx.append(&gtk4::Image::from_icon_name(ico));
        bx.append(&gtk4::Label::new(Some(label)));
        let b = gtk4::Button::new();
        b.set_child(Some(&bx));
        b
    } else {
        gtk4::Button::with_label(label)
    };
    if !css_class.is_empty() {
        btn.add_css_class(css_class);
    }
    btn.set_valign(gtk4::Align::Center);
    btn
}

pub fn confirm_dialog<F>(
    parent: &adw::ApplicationWindow,
    heading: &str,
    body: &str,
    confirm_label: &str,
    destructive: bool,
    on_confirm: F,
) where
    F: Fn() + 'static,
{
    let dlg = adw::AlertDialog::new(Some(heading), Some(body));
    dlg.add_response("cancel", "Cancel");
    dlg.add_response("confirm", confirm_label);
    dlg.set_response_appearance(
        "confirm",
        if destructive {
            adw::ResponseAppearance::Destructive
        } else {
            adw::ResponseAppearance::Suggested
        },
    );
    dlg.set_default_response(Some("cancel"));
    dlg.set_close_response("cancel");
    dlg.connect_response(None, move |_, resp| {
        if resp == "confirm" {
            on_confirm();
        }
    });
    dlg.present(Some(parent));
}

pub fn rgba_from_rgb(rgb: [u8; 3]) -> gdk::RGBA {
    gdk::RGBA::new(
        f32::from(rgb[0]) / 255.0,
        f32::from(rgb[1]) / 255.0,
        f32::from(rgb[2]) / 255.0,
        1.0,
    )
}

pub fn rgb_from_rgba(rgba: &gdk::RGBA) -> [u8; 3] {
    [
        (rgba.red() * 255.0).round().clamp(0.0, 255.0) as u8,
        (rgba.green() * 255.0).round().clamp(0.0, 255.0) as u8,
        (rgba.blue() * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

pub fn clear_listbox(list: &gtk4::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

pub fn clear_pref_group_rows(group: &adw::PreferencesGroup, rows: &mut Vec<gtk4::Widget>) {
    for w in rows.drain(..) {
        group.remove(&w);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPickerItem {
    pub is_running: bool,
    pub title: String,
    pub subtitle: String,
    pub token: String,
}

fn current_uid_from_proc() -> Option<u32> {
    let raw = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

pub fn collect_app_picker_items(
    procs: &[ProcEntry],
    own_uid: Option<u32>,
    installed: &[ResolvedApp],
) -> Vec<AppPickerItem> {
    let mut items = Vec::new();
    let mut seen_run = BTreeSet::new();
    let mut run_entries: Vec<AppPickerItem> = Vec::new();

    for p in procs {
        if p.kthread {
            continue;
        }
        if let (Some(u), Some(pu)) = (own_uid, p.uid) {
            if u != pu {
                continue;
            }
        }
        let name = p.name.trim();
        if name.is_empty() || name.eq_ignore_ascii_case("asusius-gui") {
            continue;
        }
        let key = name.to_ascii_lowercase();
        if !seen_run.insert(key) {
            continue;
        }
        let cmd = p.cmdline.trim();
        let sub = if cmd.is_empty() {
            format!("Running process · PID {}", p.pid)
        } else if cmd.chars().count() > 64 {
            let cut: String = cmd.chars().take(63).collect();
            format!("Running · {cut}…")
        } else {
            format!("Running · {cmd}")
        };
        run_entries.push(AppPickerItem {
            is_running: true,
            title: name.to_string(),
            subtitle: sub,
            token: name.to_string(),
        });
    }
    run_entries.sort_by(|a, b| {
        a.title
            .to_ascii_lowercase()
            .cmp(&b.title.to_ascii_lowercase())
    });
    items.extend(run_entries);

    let mut seen_inst = BTreeSet::new();
    let mut inst_entries: Vec<AppPickerItem> = Vec::new();
    for ra in installed {
        let Some(did) = ra.desktop_id.as_deref().map(str::trim) else {
            continue;
        };
        if did.is_empty() || !seen_inst.insert(did.to_ascii_lowercase()) {
            continue;
        }
        let title = if ra.display_name.trim().is_empty() {
            did.to_string()
        } else {
            ra.display_name.clone()
        };
        inst_entries.push(AppPickerItem {
            is_running: false,
            title,
            subtitle: format!("Installed · {did}"),
            token: did.to_string(),
        });
    }
    inst_entries.sort_by(|a, b| {
        a.title
            .to_ascii_lowercase()
            .cmp(&b.title.to_ascii_lowercase())
    });
    items.extend(inst_entries);
    items
}

pub fn append_csv_token(existing: &str, token: &str) -> String {
    let tok = token.trim();
    if tok.is_empty() {
        return existing.to_string();
    }
    let mut parts: Vec<String> = existing
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    if !parts.iter().any(|p| p.eq_ignore_ascii_case(tok)) {
        parts.push(tok.to_string());
    }
    parts.join(", ")
}

/// Modal picker combining running user processes and installed desktop applications.
pub fn open_app_picker_dialog(ctx: &PageContext, title: &str, on_pick: impl Fn(String) + 'static) {
    let win = adw::Window::new();
    win.set_title(Some(title));
    win.set_transient_for(Some(&ctx.window));
    win.set_modal(true);
    win.set_default_size(460, 540);

    let bar = adw::HeaderBar::new();
    let cancel_btn = action_button("Cancel", "", None);
    let win_c = win.downgrade();
    cancel_btn.connect_clicked(move |_| {
        if let Some(w) = win_c.upgrade() {
            w.close();
        }
    });
    bar.pack_start(&cancel_btn);

    let search = gtk4::SearchEntry::new();
    search.set_placeholder_text(Some("Filter running or installed apps…"));
    search.set_margin_top(10);
    search.set_margin_start(14);
    search.set_margin_end(14);

    let list = gtk4::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk4::SelectionMode::None);
    list.set_focusable(false);
    list.set_margin_top(10);
    list.set_margin_bottom(14);
    list.set_margin_start(14);
    list.set_margin_end(14);

    let sc = gtk4::ScrolledWindow::new();
    sc.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    sc.set_vexpand(true);
    sc.set_focusable(false);
    sc.set_child(Some(&list));

    let body = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    body.append(&search);
    body.append(&sc);

    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&bar);
    tv.set_content(Some(&body));
    win.set_content(Some(&tv));

    let procs = if std::env::var_os("ASUSIUS_FAKE_WORLD").is_some() {
        Vec::new()
    } else {
        ProcessWalker::new().walk(std::path::Path::new("/"), 0.0)
    };
    let installed = ctx.app_resolver.all_launchable_apps();
    let items = Rc::new(collect_app_picker_items(
        &procs,
        current_uid_from_proc(),
        &installed,
    ));
    let on_pick: Rc<dyn Fn(String)> = Rc::new(on_pick);

    let populate = {
        let list = list.downgrade();
        let items = Rc::clone(&items);
        let on_pick = Rc::clone(&on_pick);
        let win = win.downgrade();
        move |query: &str| {
            let Some(list_w) = list.upgrade() else { return };
            clear_listbox(&list_w);
            let q = query.trim().to_ascii_lowercase();
            let mut count = 0usize;
            for item in items.iter() {
                if !q.is_empty()
                    && !item.title.to_ascii_lowercase().contains(&q)
                    && !item.subtitle.to_ascii_lowercase().contains(&q)
                    && !item.token.to_ascii_lowercase().contains(&q)
                {
                    continue;
                }
                let row = adw::ActionRow::new();
                row.set_title(&esc(&item.title));
                row.set_subtitle(&esc(&item.subtitle));
                row.set_activatable(true);
                let icon_name = if item.is_running {
                    "system-run-symbolic"
                } else {
                    "application-x-executable-symbolic"
                };
                row.add_prefix(&gtk4::Image::from_icon_name(icon_name));
                let pick_btn = action_button("Select", "flat", None);
                pick_btn.set_valign(gtk4::Align::Center);
                let tok = item.token.clone();
                let cb = Rc::clone(&on_pick);
                let w_close = win.clone();
                pick_btn.connect_clicked(move |_| {
                    cb(tok.clone());
                    if let Some(w) = w_close.upgrade() {
                        w.close();
                    }
                });
                let tok2 = item.token.clone();
                let cb2 = Rc::clone(&on_pick);
                let w_close2 = win.clone();
                row.connect_activated(move |_| {
                    cb2(tok2.clone());
                    if let Some(w) = w_close2.upgrade() {
                        w.close();
                    }
                });
                row.add_suffix(&pick_btn);
                list_w.append(&row);
                count += 1;
                if count >= 80 {
                    break;
                }
            }
            if count == 0 {
                let empty = adw::ActionRow::new();
                empty.set_title(&esc("No matching apps found"));
                empty.set_subtitle(&esc("Type any executable name or desktop id manually."));
                list_w.append(&empty);
            }
        }
    };

    populate("");
    let populate_rc = Rc::new(populate);
    let p_s = Rc::clone(&populate_rc);
    search.connect_search_changed(move |e| p_s(&e.text()));

    // Keep Rc alive on window; drop happens naturally on close.
    let _ = BTreeMap::<String, ()>::new();
    win.present();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_picker_collects_user_processes_and_dedupes_csv_tokens() {
        let procs = vec![
            ProcEntry {
                pid: 10,
                name: "reaper".into(),
                cmdline: "/usr/bin/reaper SteamLaunch".into(),
                uid: Some(1000),
                kthread: false,
                ..Default::default()
            },
            ProcEntry {
                pid: 11,
                name: "kworker/0:0".into(),
                uid: Some(0),
                kthread: true,
                ..Default::default()
            },
            ProcEntry {
                pid: 12,
                name: "Hades.exe".into(),
                cmdline: "Z:\\games\\Hades.exe".into(),
                uid: Some(1000),
                kthread: false,
                ..Default::default()
            },
        ];
        let installed = vec![ResolvedApp {
            display_name: "Steam".into(),
            icon: None,
            desktop_id: Some("com.valvesoftware.Steam".into()),
        }];
        let items = collect_app_picker_items(&procs, Some(1000), &installed);
        assert_eq!(items.len(), 3);
        assert!(items[0].is_running);
        assert_eq!(items[0].token, "Hades.exe");
        assert!(!items[2].is_running);
        assert_eq!(items[2].token, "com.valvesoftware.Steam");

        assert_eq!(
            append_csv_token("gamescope, hades.exe", "Hades.exe"),
            "gamescope, hades.exe"
        );
        assert_eq!(
            append_csv_token("gamescope", "com.valvesoftware.Steam"),
            "gamescope, com.valvesoftware.Steam"
        );
    }
}
