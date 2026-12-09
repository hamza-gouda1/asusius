// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Native GTK4 + libadwaita implementations of all 21 Asusius pages
//! (`10` Monitor pages + `11` Control pages).

use std::rc::Rc;

use gtk4::gdk;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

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

#[derive(Clone)]
pub struct PageContext {
    pub hub: Rc<GuiBackendHub>,
    pub navigate: Rc<dyn Fn(&str)>,
    pub toast: Rc<dyn Fn(&str)>,
    pub window: adw::ApplicationWindow,
}

pub fn build_page(key: &str, ctx: PageContext) -> Box<dyn PageWidget> {
    match key {
        "dashboard" => Box::new(dashboard::DashboardPage::new(ctx)),
        "processes" => Box::new(processes::ProcessesPage::new(ctx)),
        "services" => Box::new(services::ServicesPage::new(ctx)),
        "cpu" => Box::new(cpu::CpuPage::new()),
        "memory" => Box::new(memory::MemoryPage::new(ctx)),
        "dgpu" => Box::new(dgpu::DgpuPage::new(ctx)),
        "igpu" => Box::new(igpu::IgpuPage::new()),
        "fanmon" => Box::new(fanmon::FanMonPage::new()),
        "storage" => Box::new(storage::StoragePage::new(ctx)),
        "network" => Box::new(network::NetworkPage::new()),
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
    clamp.set_maximum_size(1160);
    clamp.set_tightening_threshold(760);
    clamp.set_margin_top(16);
    clamp.set_margin_bottom(24);
    clamp.set_margin_start(16);
    clamp.set_margin_end(16);
    clamp.set_child(Some(inner));

    let sc = gtk4::ScrolledWindow::new();
    sc.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    sc.set_vexpand(true);
    sc.set_hexpand(true);
    sc.set_child(Some(&clamp));
    sc
}

pub fn prefs_scroll_page(groups: &[&adw::PreferencesGroup]) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::new();
    for g in groups {
        page.add(*g);
    }
    page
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
    s_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);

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
    for cls in ["ok", "warn", "err", "dim"] {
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
