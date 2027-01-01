// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! GPU mode page (`cardwire` primary, native Asusius direct `/sys` fallback): pending-switch Banner,
//! canonical GPU_UI_ORDER CheckButton selector with Current/Instant/After restart
//! pills, instant rebootless switching on cardwire, reboot confirmation on
//! direct `/sys` (`asus-armoury` / `asus-nb-wmi`), and Discrete GPU D3cold-safe telemetry + Wake culprits.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use asusius_core::models::{GpuAction, GpuBackend, GpuMode, GpuStatus, Profile};
use asusius_sys::sampler::TelemetrySnapshot;
use gtk4::glib;
use gtk4::pango;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{
    a11y_name, action_button, clear_pref_group_rows, confirm_dialog, esc, info_row, pill_label,
    prefs_scroll_page, PageContext,
};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::{classify_dgpu_culprits, fmt_temp, fmt_watts};
use crate::widgets::PowerMood;

const GPU_UI_ORDER: [GpuMode; 8] = [
    GpuMode::Integrated,
    GpuMode::Hybrid,
    GpuMode::Smart,
    GpuMode::Manual,
    GpuMode::AsusMuxDgpu,
    GpuMode::Vfio,
    GpuMode::AsusEgpu,
    GpuMode::NvidiaNoModeset,
];

const DGPU_LOST_TEXT: &str =
    "GPU unavailable: the NVIDIA driver lost the GPU (runtime power error). A restart usually recovers it.";

fn gpu_mode_info(m: GpuMode) -> (&'static str, &'static str) {
    match m {
        GpuMode::Integrated => (
            "Integrated",
            "Dedicated GPU powered off for longest battery life",
        ),
        GpuMode::Hybrid => ("Hybrid", "Dedicated GPU wakes on demand (recommended)"),
        GpuMode::Smart => (
            "Smart",
            "Automatically keeps desktop apps on the iGPU and lets games use the dGPU",
        ),
        GpuMode::Manual => (
            "Manual",
            "Control per-application GPU access rules manually",
        ),
        GpuMode::AsusMuxDgpu => (
            "Ultimate",
            "Dedicated GPU drives the display directly for lowest latency",
        ),
        GpuMode::NvidiaNoModeset => ("NVIDIA no modeset", "Legacy mode"),
        GpuMode::Vfio => ("VFIO", "Dedicated GPU passed through to a VM"),
        GpuMode::AsusEgpu => ("eGPU", "External GPU"),
        GpuMode::None => ("Unknown", ""),
    }
}

fn gpu_mode_badge(m: GpuMode) -> (&'static str, Option<&'static str>) {
    match m {
        GpuMode::Integrated => (
            "power-profile-power-saver-symbolic",
            Some(PowerMood::Quiet.css_class()),
        ),
        GpuMode::Hybrid | GpuMode::Smart => (
            "applications-graphics-symbolic",
            Some(PowerMood::Balanced.css_class()),
        ),
        GpuMode::AsusMuxDgpu => (
            "video-display-symbolic",
            Some(PowerMood::Performance.css_class()),
        ),
        _ => ("video-display-symbolic", None),
    }
}

fn needs_via_hybrid(backend: GpuBackend, current: GpuMode, target: GpuMode) -> bool {
    backend == GpuBackend::Sysfs
        && matches!(
            (current, target),
            (GpuMode::AsusMuxDgpu, GpuMode::Integrated)
                | (GpuMode::Integrated, GpuMode::AsusMuxDgpu)
        )
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SwitchNeed {
    Instant,
    Reboot,
    CancelPending,
}

fn gpu_switch_requirement(backend: GpuBackend, current: GpuMode, target: GpuMode) -> SwitchNeed {
    if current == target {
        SwitchNeed::CancelPending
    } else if backend == GpuBackend::Cardwire {
        SwitchNeed::Instant
    } else {
        SwitchNeed::Reboot
    }
}

fn gpu_action_text(action: Option<GpuAction>, pending: Option<GpuMode>) -> Option<String> {
    let target = pending
        .map(|m| format!(" to switch to {}", gpu_mode_info(m).0))
        .unwrap_or_default();
    match action {
        Some(GpuAction::Reboot) => Some(format!("After restart{target}")),
        Some(GpuAction::Logout) => Some(format!("Pending log out{target}")),
        Some(GpuAction::SwitchToIntegrated) => Some("Switch to Integrated first".into()),
        Some(GpuAction::AsusEgpuDisable) => Some("Disconnect the eGPU first".into()),
        Some(GpuAction::Nothing) | None => pending.map(|_| format!("Pending switch{target}")),
    }
}

fn humanize_dgpu_state(raw: Option<&str>, power_state: Option<&str>) -> &'static str {
    let r = raw.unwrap_or("").trim().to_ascii_lowercase();
    let p = power_state.unwrap_or("").trim().to_ascii_lowercase();
    if r == "error" {
        return "Unavailable (lost by the driver)";
    }
    if r == "active" {
        return "Awake";
    }
    if r == "suspended" || p == "d3cold" {
        return "Sleeping (D3cold)";
    }
    match r.as_str() {
        "off" => "Powered off",
        "disabled" => "Disabled in firmware",
        "mux-discreet" | "mux-discrete" => "Driving the display",
        "suspending" => "Going to sleep",
        "resuming" => "Waking up",
        _ => "–",
    }
}

fn make_value_row(title: &str, numeric: bool) -> (adw::ActionRow, gtk4::Label) {
    let row = adw::ActionRow::new();
    row.set_title(&esc(title));
    row.set_subtitle_lines(0);
    let val = gtk4::Label::new(Some("–"));
    if numeric {
        val.add_css_class("numeric");
    }
    val.add_css_class("dim-label");
    val.set_xalign(1.0);
    val.set_halign(gtk4::Align::End);
    val.set_valign(gtk4::Align::Center);
    val.set_wrap(false);
    val.set_single_line_mode(true);
    val.set_ellipsize(pango::EllipsizeMode::End);
    row.add_suffix(&val);
    (row, val)
}

struct UiRefs {
    ctx: PageContext,
    banner: adw::Banner,
    modes_grp: adw::PreferencesGroup,
    switch_btn: gtk4::Button,
    unavail_row: adw::ActionRow,
    mode_rows: RefCell<Vec<gtk4::Widget>>,
    checks: RefCell<Vec<(GpuMode, gtk4::CheckButton)>>,
    status: RefCell<Option<GpuStatus>>,
    switching: Cell<bool>,

    power_row: adw::ActionRow,
    power_val: gtk4::Label,
    temp_row: adw::ActionRow,
    temp_val: gtk4::Label,
    draw_row: adw::ActionRow,
    draw_val: gtk4::Label,
    dgpu_grp: adw::PreferencesGroup,
    culprit_row: adw::ActionRow,
    culprit_val: gtk4::Label,
    assistant_row: adw::ActionRow,
    quiet_btn: gtk4::Button,
    closeable_rows: RefCell<Vec<gtk4::Widget>>,

    last_snap: RefCell<Option<TelemetrySnapshot>>,
    temp_unit: RefCell<String>,
}

pub struct GpuPage {
    root: gtk4::Box,
    ui: Rc<UiRefs>,
}

impl GpuPage {
    pub fn new(ctx: PageContext) -> Self {
        let banner = adw::Banner::new("");
        banner.set_revealed(false);

        let modes_grp = adw::PreferencesGroup::new();
        modes_grp.set_title("GPU mode");
        modes_grp.set_description(Some(
            "Select a mode below. cardwire applies changes immediately; Asusius direct /sys takes effect after a restart.",
        ));
        let switch_btn = action_button("Switch…", "suggested-action", None);
        switch_btn.set_sensitive(false);
        switch_btn.set_tooltip_text(Some("Select a different GPU mode below to switch"));
        modes_grp.set_header_suffix(Some(&switch_btn));

        let unavail_row = info_row("GPU switching unavailable", "", "dialog-warning-symbolic");
        unavail_row.set_visible(false);
        modes_grp.add(&unavail_row);

        let dgpu_grp = adw::PreferencesGroup::new();
        dgpu_grp.set_title("Discrete GPU");
        let scan_btn = action_button("Find GPU users", "flat", Some("edit-find-symbolic"));
        let hub_scan = Rc::clone(&ctx.hub);
        scan_btn.connect_clicked(move |_| hub_scan.send(GuiCommand::FetchDgpuCulprits));
        dgpu_grp.set_header_suffix(Some(&scan_btn));

        let assistant_row = info_row(
            "Sleep Assistant",
            "Find GPU users to see whether your desktop compositor or user apps are keeping the dedicated GPU awake.",
            "night-light-symbolic",
        );
        let quiet_btn = action_button("Quiet profile", "pill-button", None);
        quiet_btn.set_tooltip_text(Some("Switch power profile to Quiet to save battery"));
        quiet_btn.set_visible(false);
        let hub_q = Rc::clone(&ctx.hub);
        quiet_btn.connect_clicked(move |_| hub_q.send(GuiCommand::SetProfile(Profile::Quiet)));
        assistant_row.add_suffix(&quiet_btn);
        dgpu_grp.add(&assistant_row);

        let (power_row, power_val) = make_value_row("State", false);
        let (temp_row, temp_val) = make_value_row("Temperature", true);
        let (draw_row, draw_val) = make_value_row("Power draw", true);
        let (culprit_row, culprit_val) = make_value_row("Wake culprits", false);
        for r in [&power_row, &temp_row, &draw_row, &culprit_row] {
            dgpu_grp.add(r);
        }

        let page = prefs_scroll_page(&[&modes_grp, &dgpu_grp]);
        page.set_vexpand(true);

        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.append(&banner);
        root.append(&page);

        let ui = Rc::new(UiRefs {
            ctx,
            banner,
            modes_grp,
            switch_btn: switch_btn.clone(),
            unavail_row,
            mode_rows: RefCell::new(Vec::new()),
            checks: RefCell::new(Vec::new()),
            status: RefCell::new(None),
            switching: Cell::new(false),
            power_row,
            power_val,
            temp_row,
            temp_val,
            draw_row,
            draw_val,
            dgpu_grp,
            culprit_row,
            culprit_val,
            assistant_row,
            quiet_btn,
            closeable_rows: RefCell::new(Vec::new()),
            last_snap: RefCell::new(None),
            temp_unit: RefCell::new("C".into()),
        });

        let ui_sw = Rc::downgrade(&ui);
        switch_btn.connect_clicked(move |_| {
            let Some(u) = ui_sw.upgrade() else { return };
            trigger_switch(&u);
        });

        Self { root, ui }
    }
}

fn selected_target_mode(ui: &UiRefs) -> Option<GpuMode> {
    ui.checks
        .borrow()
        .iter()
        .find(|(_, chk)| chk.is_active())
        .map(|(m, _)| *m)
}

fn sync_switch_button(ui: &UiRefs) {
    let target = selected_target_mode(ui);
    let st_opt = ui.status.borrow().clone();
    let sensitive = !ui.switching.get()
        && match (st_opt, target) {
            (Some(st), Some(t)) => t != st.pending_mode.unwrap_or(st.mode),
            _ => false,
        };
    ui.switch_btn.set_sensitive(sensitive);
    let tip = match (ui.switching.get(), sensitive, target) {
        (true, _, _) => "GPU mode switch in progress…".to_string(),
        (false, true, Some(t)) => format!("Switch GPU mode to {}", gpu_mode_info(t).0),
        _ => "Currently active mode — choose another option below to switch".to_string(),
    };
    ui.switch_btn.set_tooltip_text(Some(&tip));
}

fn trigger_switch(ui: &Rc<UiRefs>) {
    if ui.switching.get() {
        return;
    }
    let Some(st) = ui.status.borrow().clone() else {
        return;
    };
    let Some(target) = selected_target_mode(ui) else {
        return;
    };
    let name = gpu_mode_info(target).0;
    if needs_via_hybrid(st.backend, st.mode, target) {
        let cur_name = gpu_mode_info(st.mode).0;
        let body = format!(
            "Direct firmware switching between {cur_name} and {name} is a two-step change so the display MUX and dGPU power state stay safe. Switch to Hybrid and restart first, then choose {name}."
        );
        let ui_confirm = Rc::downgrade(ui);
        confirm_dialog(
            &ui.ctx.window,
            "Switch via Hybrid first?",
            &body,
            "Switch to Hybrid",
            true,
            move || {
                let Some(u) = ui_confirm.upgrade() else {
                    return;
                };
                u.switching.set(true);
                sync_switch_button(&u);
                u.ctx.hub.send(GuiCommand::SetGpuMode(GpuMode::Hybrid));
            },
        );
        return;
    }
    let need = gpu_switch_requirement(st.backend, st.mode, target);
    let body = match need {
        SwitchNeed::Instant => {
            format!(
                "Switch to {name} now? cardwire applies this change immediately with no logout or restart required."
            )
        }
        SwitchNeed::Reboot => {
            let mut msg = format!(
                "{name} changes the display wiring (MUX). It takes effect only after a restart. Save your work first."
            );
            if target == GpuMode::AsusMuxDgpu {
                msg.push_str(" The dGPU stays on in this mode, so battery life drops.");
            }
            msg
        }
        SwitchNeed::CancelPending => {
            format!("Cancel the pending switch and stay on {name}.")
        }
    };
    let confirm_lbl = match need {
        SwitchNeed::Instant => "Switch now",
        SwitchNeed::Reboot => "Switch and restart later",
        SwitchNeed::CancelPending => "Keep current mode",
    };

    let ui_confirm = Rc::downgrade(ui);
    confirm_dialog(
        &ui.ctx.window,
        &format!("Switch to {name}?"),
        &body,
        confirm_lbl,
        need == SwitchNeed::Reboot,
        move || {
            let Some(u) = ui_confirm.upgrade() else {
                return;
            };
            u.switching.set(true);
            sync_switch_button(&u);
            u.ctx.hub.send(GuiCommand::SetGpuMode(target));
        },
    );
}

fn sync_dgpu_sleeping_visibility(ui: &UiRefs, asleep: bool) {
    ui.assistant_row.set_visible(!asleep);
    ui.temp_row.set_visible(!asleep);
    ui.draw_row.set_visible(!asleep);
    ui.culprit_row.set_visible(!asleep);
}

fn render_dgpu_telemetry(ui: &UiRefs) {
    let snap_opt = ui.last_snap.borrow().clone();
    let Some(snap) = snap_opt else {
        return;
    };
    let unit = ui.temp_unit.borrow().clone();
    let runtime = snap.dgpu.runtime_status.as_deref();
    let pstate = snap.dgpu.power_state.as_deref();
    let asleep =
        runtime.is_some_and(|r| r != "active") || (!snap.dgpu.active && runtime != Some("active"));

    sync_dgpu_sleeping_visibility(ui, asleep);
    if asleep {
        ui.temp_val.set_text("–");
        ui.draw_val.set_text("–");
    } else {
        ui.temp_val.set_text(&fmt_temp(snap.dgpu.temp_c, &unit));
        ui.draw_val.set_text(&fmt_watts(snap.dgpu.power_w));
    }

    if runtime == Some("error") {
        ui.power_row.set_subtitle(&esc(DGPU_LOST_TEXT));
    } else if asleep {
        ui.power_row.set_subtitle(&esc(
            "Discrete GPU is asleep and drawing almost no power. Sensors are paused while asleep.",
        ));
    } else {
        ui.power_row.set_subtitle("");
    }
    if runtime.is_some() || pstate.is_some() {
        ui.power_val.set_text(humanize_dgpu_state(runtime, pstate));
    }
}

impl PageWidget for GpuPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.ui.ctx.hub.send(GuiCommand::FetchGpuStatus);
        self.ui.ctx.hub.send(GuiCommand::FetchDgpuCulprits);
    }

    fn on_refresh(&mut self) {
        self.on_shown();
    }

    fn on_temp_unit_changed(&mut self, unit: &str) {
        *self.ui.temp_unit.borrow_mut() = unit.to_string();
        render_dgpu_telemetry(&self.ui);
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        *self.ui.temp_unit.borrow_mut() = temp_unit.to_string();
        *self.ui.last_snap.borrow_mut() = Some(snap.clone());
        render_dgpu_telemetry(&self.ui);
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        match ev {
            GuiEvent::GpuStatusLoaded(res) => {
                self.ui.switching.set(false);
                match res {
                    Ok(st) => {
                        *self.ui.status.borrow_mut() = Some(st.clone());
                        let desc = match st.backend {
                            GpuBackend::Cardwire => {
                                "Managed by cardwire (eBPF LSM). Changes take effect immediately without logging out or restarting."
                            }
                            GpuBackend::Sysfs => {
                                "Managed directly by Asusius via firmware /sys (asus-armoury / asus-nb-wmi). Changes take effect after a restart."
                            }
                        };
                        self.ui.modes_grp.set_description(Some(desc));
                        self.ui.unavail_row.set_visible(false);
                        self.ui.unavail_row.set_tooltip_text(None);
                        {
                            let mut rows = self.ui.mode_rows.borrow_mut();
                            clear_pref_group_rows(&self.ui.modes_grp, &mut rows);
                        }
                        self.ui.checks.borrow_mut().clear();

                        let mut modes: Vec<GpuMode> = GPU_UI_ORDER
                            .iter()
                            .copied()
                            .filter(|m| st.supported.contains(m))
                            .collect();
                        if modes.is_empty() {
                            modes.push(st.mode);
                        }

                        let active_selection = st.pending_mode.unwrap_or(st.mode);
                        let mut first_chk: Option<gtk4::CheckButton> = None;
                        let mut new_checks = Vec::new();
                        let mut new_rows = Vec::new();

                        for mode in modes {
                            let (title, sub) = gpu_mode_info(mode);
                            let row = adw::ActionRow::new();
                            row.set_title(&esc(title));
                            row.set_subtitle(&esc(sub));
                            row.set_subtitle_lines(0);

                            let chk = gtk4::CheckButton::new();
                            chk.set_valign(gtk4::Align::Center);
                            a11y_name(&chk, title);
                            if let Some(ref g) = first_chk {
                                chk.set_group(Some(g));
                            } else {
                                first_chk = Some(chk.clone());
                            }
                            chk.set_active(mode == active_selection);

                            let ui_c = Rc::downgrade(&self.ui);
                            chk.connect_toggled(move |_| {
                                if let Some(u) = ui_c.upgrade() {
                                    sync_switch_button(&u);
                                }
                            });

                            row.add_prefix(&chk);
                            let (badge_icon, mood_cls) = gpu_mode_badge(mode);
                            let badge = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
                            badge.add_css_class("mood-icon-badge");
                            if let Some(cls) = mood_cls {
                                badge.add_css_class(cls);
                            }
                            badge.set_valign(gtk4::Align::Center);
                            badge.append(&gtk4::Image::from_icon_name(badge_icon));
                            row.add_prefix(&badge);
                            row.set_activatable_widget(Some(&chk));

                            if mode == st.mode {
                                row.add_suffix(&pill_label("Current", "accent"));
                            } else if st.pending_mode == Some(mode) {
                                let pill_txt = if st.pending_action == Some(GpuAction::Reboot) {
                                    "After restart"
                                } else {
                                    "Pending log out"
                                };
                                row.add_suffix(&pill_label(pill_txt, "gold"));
                            } else if needs_via_hybrid(st.backend, st.mode, mode) {
                                row.add_suffix(&pill_label("Via Hybrid first", "gold"));
                            } else {
                                let consequence =
                                    match gpu_switch_requirement(st.backend, st.mode, mode) {
                                        SwitchNeed::Instant => Some("Instant"),
                                        SwitchNeed::Reboot => Some("Requires restart"),
                                        SwitchNeed::CancelPending => None,
                                    };
                                if let Some(pill_txt) = consequence {
                                    row.add_suffix(&pill_label(pill_txt, ""));
                                }
                            }

                            let w: gtk4::Widget = row.upcast();
                            self.ui.modes_grp.add(&w);
                            new_rows.push(w);
                            new_checks.push((mode, chk));
                        }

                        *self.ui.mode_rows.borrow_mut() = new_rows;
                        *self.ui.checks.borrow_mut() = new_checks;

                        let banner_txt = if st.pending_mode.is_some() {
                            gpu_action_text(st.pending_action, st.pending_mode)
                        } else {
                            None
                        };
                        if let Some(txt) = banner_txt {
                            self.ui
                                .banner
                                .set_title(&format!("{txt} · save your work first"));
                            self.ui.banner.set_revealed(true);
                        } else {
                            self.ui.banner.set_title("");
                            self.ui.banner.set_revealed(false);
                        }

                        if self.ui.last_snap.borrow().is_none() {
                            if let Some(ref p) = st.dgpu_power {
                                self.ui
                                    .power_val
                                    .set_text(humanize_dgpu_state(Some(p), None));
                            }
                        }
                        sync_switch_button(&self.ui);
                    }
                    Err(e) => {
                        *self.ui.status.borrow_mut() = None;
                        self.ui.banner.set_revealed(false);
                        self.ui.unavail_row.set_subtitle(&esc(
                            "Not available right now: neither cardwire nor firmware GPU controls (gpu_mux_mode / dgpu_disable) were detected.",
                        ));
                        self.ui.unavail_row.set_tooltip_text(Some(e));
                        self.ui.unavail_row.set_visible(true);
                        for w in self.ui.mode_rows.borrow().iter() {
                            w.set_visible(false);
                        }
                        self.ui.switch_btn.set_sensitive(false);
                    }
                }
            }
            GuiEvent::DgpuCulpritsLoaded(rep) => {
                clear_pref_group_rows(&self.ui.dgpu_grp, &mut self.ui.closeable_rows.borrow_mut());
                let analysis = classify_dgpu_culprits(rep);
                let asleep = !rep.present || !rep.dgpu_active;
                sync_dgpu_sleeping_visibility(&self.ui, asleep);
                self.ui.assistant_row.set_title(&esc(&analysis.headline));
                self.ui.assistant_row.set_subtitle(&esc(&analysis.guidance));
                self.ui
                    .quiet_btn
                    .set_visible(rep.present && rep.dgpu_active);

                if !rep.present {
                    self.ui.culprit_val.set_text("None");
                    self.ui.culprit_row.set_subtitle("");
                } else if !rep.dgpu_active {
                    self.ui.culprit_val.set_text("Sleeping (D3cold)");
                    self.ui.culprit_row.set_subtitle(&esc(&rep.note));
                    if self.ui.last_snap.borrow().is_none() {
                        self.ui.power_val.set_text("Sleeping (D3cold)");
                        self.ui.power_row.set_subtitle(&esc(
                            "Discrete GPU is asleep and drawing almost no power. Sensors are paused while asleep.",
                        ));
                    }
                } else {
                    let n = rep.culprits.len();
                    self.ui
                        .culprit_val
                        .set_text(&format!("{n} process{}", if n == 1 { "" } else { "es" }));
                    if rep.culprits.is_empty() {
                        self.ui.culprit_row.set_subtitle(&esc(&rep.note));
                    } else {
                        let summary: Vec<String> = rep
                            .culprits
                            .iter()
                            .take(3)
                            .map(|c| format!("{} ({})", c.name, c.pid))
                            .collect();
                        self.ui.culprit_row.set_subtitle(&esc(&summary.join(", ")));
                    }

                    for app in analysis.closeable_apps.iter().take(5) {
                        let row = adw::ActionRow::new();
                        row.set_title(&esc(&format!("{} (PID {})", app.name, app.pid)));
                        row.set_subtitle(&esc(&format!(
                            "User app keeping GPU awake · ~{:.1} W",
                            app.penalty_w
                        )));
                        row.set_subtitle_lines(0);
                        let close_btn = action_button("Close app", "destructive-action", None);
                        let win_c = self.ui.ctx.window.clone();
                        let hub_c = Rc::clone(&self.ui.ctx.hub);
                        let pid = app.pid;
                        let name_c = app.name.clone();
                        close_btn.connect_clicked(move |_| {
                            let hub_k = Rc::clone(&hub_c);
                            let name_k = name_c.clone();
                            confirm_dialog(
                                &win_c,
                                &format!("Close {name_k}?"),
                                &format!(
                                    "Sends a polite quit signal (SIGTERM) to {name_k} (PID {pid}) so it can save work and release the NVIDIA GPU."
                                ),
                                "Close app",
                                true,
                                move || {
                                    hub_k.send(GuiCommand::SignalProcess {
                                        pid,
                                        starttime: 0,
                                        force_kill: false,
                                    });
                                    let hub_re = Rc::clone(&hub_k);
                                    glib::timeout_add_local_once(
                                        std::time::Duration::from_millis(1200),
                                        move || hub_re.send(GuiCommand::FetchDgpuCulprits),
                                    );
                                },
                            );
                        });
                        row.add_suffix(&close_btn);
                        let w: gtk4::Widget = row.upcast();
                        self.ui.dgpu_grp.add(&w);
                        self.ui.closeable_rows.borrow_mut().push(w);
                    }
                }
            }
            GuiEvent::ActionErr(_) => {
                self.ui.switching.set(false);
                sync_switch_button(&self.ui);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cardwire_switches_are_instant_and_sysfs_requires_reboot() {
        assert_eq!(
            gpu_switch_requirement(GpuBackend::Cardwire, GpuMode::Hybrid, GpuMode::Integrated),
            SwitchNeed::Instant
        );
        assert_eq!(
            gpu_switch_requirement(GpuBackend::Cardwire, GpuMode::Hybrid, GpuMode::Smart),
            SwitchNeed::Instant
        );
        assert_eq!(
            gpu_switch_requirement(GpuBackend::Cardwire, GpuMode::Smart, GpuMode::Smart),
            SwitchNeed::CancelPending
        );
        assert_eq!(
            gpu_switch_requirement(GpuBackend::Sysfs, GpuMode::Hybrid, GpuMode::Integrated),
            SwitchNeed::Reboot
        );
        assert_eq!(
            gpu_switch_requirement(GpuBackend::Sysfs, GpuMode::Hybrid, GpuMode::AsusMuxDgpu),
            SwitchNeed::Reboot
        );
        assert_eq!(gpu_mode_info(GpuMode::Smart).0, "Smart");
        assert_eq!(gpu_mode_info(GpuMode::Manual).0, "Manual");
    }
}
