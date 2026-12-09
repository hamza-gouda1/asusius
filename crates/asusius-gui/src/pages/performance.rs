// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Performance page: profile cards, power scenarios, Smart Game Mode, PPT limits & firmware attributes.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use asusius_core::config::AppConfig;
use asusius_core::models::{FirmwareAttribute, PowerLimit, Profile};
use asusius_core::scenarios::builtin_scenarios;
use asusius_sys::sampler::TelemetrySnapshot;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{
    action_button, clear_pref_group_rows, esc, pill_label, prefs_scroll_page, PageContext,
};
use crate::runtime::{DaemonStatus, GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_temp, fmt_watts};

pub struct PerformancePage {
    root: adw::PreferencesPage,
    ctx: PageContext,
    profile_btns: Vec<(Profile, gtk4::ToggleButton)>,
    quiet_sync: Rc<Cell<bool>>,
    live_temp_pill: gtk4::Label,
    live_watts_pill: gtk4::Label,
    live_gov_pill: gtk4::Label,
    scen_group: adw::PreferencesGroup,
    scen_rows: Vec<gtk4::Widget>,
    limits_group: adw::PreferencesGroup,
    limit_rows: Vec<gtk4::Widget>,
    attrs_group: adw::PreferencesGroup,
    attr_rows: Vec<gtk4::Widget>,
    gm_enabled: adw::SwitchRow,
    gm_ac: adw::SwitchRow,
    gm_procs: adw::EntryRow,
    cur_cfg: Rc<RefCell<AppConfig>>,
}

impl PerformancePage {
    pub fn new(ctx: PageContext) -> Self {
        let cur_cfg = Rc::new(RefCell::new(AppConfig::default()));
        let quiet_sync = Rc::new(Cell::new(false));

        // 1. Profile Cards
        let g_prof = adw::PreferencesGroup::new();
        g_prof.set_title("Power Profile");
        g_prof.set_description(Some("Sets fan behaviour and firmware power targets."));

        let cards_flow = gtk4::FlowBox::new();
        cards_flow.set_selection_mode(gtk4::SelectionMode::None);
        cards_flow.set_homogeneous(true);
        cards_flow.set_min_children_per_line(1);
        cards_flow.set_max_children_per_line(3);
        cards_flow.set_column_spacing(10);
        cards_flow.set_row_spacing(10);

        let mut profile_btns = Vec::new();
        let mut first: Option<gtk4::ToggleButton> = None;
        for (prof, title, desc, icon) in [
            (
                Profile::Quiet,
                "Quiet",
                "Quiet fan curve & low power ceiling",
                "weather-clear-night-symbolic",
            ),
            (
                Profile::Balanced,
                "Balanced",
                "Balanced everyday acoustics & turbo",
                "power-profile-balanced-symbolic",
            ),
            (
                Profile::Performance,
                "Performance",
                "Sustained CPU/GPU boost headroom",
                "power-profile-performance-symbolic",
            ),
        ] {
            let bx = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
            let top = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
            top.append(&gtk4::Image::from_icon_name(icon));
            let ttl = gtk4::Label::new(Some(title));
            ttl.add_css_class("card-title");
            top.append(&ttl);
            bx.append(&top);
            let sub = gtk4::Label::new(Some(desc));
            sub.add_css_class("card-sub");
            sub.set_xalign(0.0);
            sub.set_wrap(true);
            bx.append(&sub);

            let btn = gtk4::ToggleButton::new();
            btn.set_child(Some(&bx));
            btn.add_css_class("profile-card");
            if let Some(ref g) = first {
                btn.set_group(Some(g));
            } else {
                first = Some(btn.clone());
            }
            let hub = Rc::clone(&ctx.hub);
            let q = Rc::clone(&quiet_sync);
            btn.connect_toggled(move |b| {
                if b.is_active() && !q.get() {
                    hub.send(GuiCommand::SetProfile(prof));
                }
            });
            cards_flow.insert(&btn, -1);
            profile_btns.push((prof, btn));
        }
        g_prof.add(&cards_flow);

        let pills_box = gtk4::FlowBox::new();
        pills_box.set_selection_mode(gtk4::SelectionMode::None);
        pills_box.set_min_children_per_line(1);
        pills_box.set_max_children_per_line(4);
        pills_box.set_column_spacing(8);
        pills_box.set_row_spacing(6);
        pills_box.set_margin_top(10);
        let live_temp_pill = pill_label("–", "dim");
        let live_watts_pill = pill_label("–", "dim");
        let live_gov_pill = pill_label("–", "dim");
        pills_box.insert(&live_temp_pill, -1);
        pills_box.insert(&live_watts_pill, -1);
        pills_box.insert(&live_gov_pill, -1);
        g_prof.add(&pills_box);

        // 2. Power Scenarios
        let scen_group = adw::PreferencesGroup::new();
        scen_group.set_title("Power Scenarios");
        scen_group.set_description(Some(
            "One-click coordinated profiles (profile + EPP + turbo + brightness).",
        ));
        let restore_btn = action_button("Restore Balanced", "", Some("edit-undo-symbolic"));
        let hub_rs = Rc::clone(&ctx.hub);
        restore_btn.connect_clicked(move |_| hub_rs.send(GuiCommand::RestoreScenario));
        scen_group.set_header_suffix(Some(&restore_btn));

        let mut scen_rows = Vec::new();
        for sc in builtin_scenarios() {
            let row = adw::ActionRow::new();
            row.set_title(&esc(&sc.name));
            row.set_subtitle(&esc(&sc.description));
            row.set_subtitle_lines(0);
            let apply_btn = action_button("Apply", "suggested-action", None);
            let sc_id = sc.id.clone();
            let hub_s = Rc::clone(&ctx.hub);
            apply_btn.connect_clicked(move |_| {
                hub_s.send(GuiCommand::ApplyScenario(sc_id.clone()));
            });
            row.add_suffix(&apply_btn);
            let w: gtk4::Widget = row.upcast();
            scen_group.add(&w);
            scen_rows.push(w);
        }

        // 3. Smart Game Mode
        let gm_group = adw::PreferencesGroup::new();
        gm_group.set_title("Smart Game Mode");
        gm_group.set_description(Some(
            "Automatically switches to Performance when full-screen or listed processes launch.",
        ));
        let gm_save_btn = action_button("Save", "suggested-action", None);
        gm_group.set_header_suffix(Some(&gm_save_btn));

        let gm_enabled = adw::SwitchRow::new();
        gm_enabled.set_title("Enable Smart Game Mode");
        let gm_ac = adw::SwitchRow::new();
        gm_ac.set_title("Require AC power");
        gm_ac.set_subtitle("Only activate Game Mode when charger is connected");
        let gm_procs = adw::EntryRow::new();
        gm_procs.set_title("Custom game processes (comma-separated)");
        gm_group.add(&gm_enabled);
        gm_group.add(&gm_ac);
        gm_group.add(&gm_procs);

        let cfg_s = Rc::clone(&cur_cfg);
        let hub_gm = Rc::clone(&ctx.hub);
        gm_save_btn.connect_clicked(glib::clone!(
            #[weak]
            gm_enabled,
            #[weak]
            gm_ac,
            #[weak]
            gm_procs,
            move |_| {
                let mut cfg = cfg_s.borrow().clone();
                cfg.game_mode.enabled = gm_enabled.is_active();
                cfg.game_mode.require_ac = gm_ac.is_active();
                cfg.game_mode.custom_process_names = gm_procs
                    .text()
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                *cfg_s.borrow_mut() = cfg.clone();
                hub_gm.send(GuiCommand::SaveAppConfig {
                    config: cfg,
                    reload_daemon: true,
                });
            }
        ));

        // 4. Hardware Power Limits
        let limits_group = adw::PreferencesGroup::new();
        limits_group.set_title("Firmware Power Limits (PPT)");
        limits_group.set_description(Some(
            "Strictly validated against asus-armoury firmware min/max bounds.",
        ));

        // 5. Firmware Attributes
        let attrs_group = adw::PreferencesGroup::new();
        attrs_group.set_title("Firmware Attributes");

        Self {
            root: prefs_scroll_page(&[
                &g_prof,
                &scen_group,
                &gm_group,
                &limits_group,
                &attrs_group,
            ]),
            ctx,
            profile_btns,
            quiet_sync,
            live_temp_pill,
            live_watts_pill,
            live_gov_pill,
            scen_group,
            scen_rows,
            limits_group,
            limit_rows: Vec::new(),
            attrs_group,
            attr_rows: Vec::new(),
            gm_enabled,
            gm_ac,
            gm_procs,
            cur_cfg,
        }
    }
}

fn rebuild_limits(
    grp: &adw::PreferencesGroup,
    rows: &mut Vec<gtk4::Widget>,
    limits: &[PowerLimit],
    ctx: &PageContext,
) {
    clear_pref_group_rows(grp, rows);
    if limits.is_empty() {
        let r = adw::ActionRow::new();
        r.set_title("No firmware power limits exposed");
        r.set_subtitle("Kernel asus-armoury power limits unavailable on this model/driver.");
        let w: gtk4::Widget = r.upcast();
        grp.add(&w);
        rows.push(w);
        return;
    }
    for lim in limits {
        if !lim.bounded() {
            continue;
        }
        let lo = lim.min.unwrap_or(0) as f64;
        let hi = lim.max.unwrap_or(100) as f64;
        let step = lim.increment.max(1) as f64;
        let cur = lim.current.unwrap_or(lim.default.unwrap_or(lo as i64)) as f64;

        let sr = adw::SpinRow::with_range(lo, hi, step);
        sr.set_title(&esc(if lim.display_name.is_empty() {
            &lim.name
        } else {
            &lim.display_name
        }));
        sr.set_subtitle(&esc(&format!("{} · Bounds [{lo:.0}, {hi:.0}]", lim.name)));
        sr.set_value(cur);

        let apply_b = action_button("Apply", "", None);
        let lim_name = lim.name.clone();
        let hub = Rc::clone(&ctx.hub);
        apply_b.connect_clicked(glib::clone!(
            #[weak]
            sr,
            move |_| {
                hub.send(GuiCommand::SetPowerLimit {
                    name: lim_name.clone(),
                    value: sr.value().round() as i64,
                });
            }
        ));
        sr.add_suffix(&apply_b);
        let w: gtk4::Widget = sr.upcast();
        grp.add(&w);
        rows.push(w);
    }
}

fn rebuild_attrs(
    grp: &adw::PreferencesGroup,
    rows: &mut Vec<gtk4::Widget>,
    attrs: &[FirmwareAttribute],
    ctx: &PageContext,
) {
    clear_pref_group_rows(grp, rows);
    let shown: Vec<&FirmwareAttribute> = attrs
        .iter()
        .filter(|a| !a.name.starts_with("ppt_"))
        .take(16)
        .collect();
    if shown.is_empty() {
        let r = adw::ActionRow::new();
        r.set_title("No toggleable firmware attributes exposed");
        let w: gtk4::Widget = r.upcast();
        grp.add(&w);
        rows.push(w);
        return;
    }
    for a in shown {
        if a.possible_values.len() == 2
            && a.possible_values.contains(&"0".to_string())
            && a.possible_values.contains(&"1".to_string())
        {
            let sw = adw::SwitchRow::new();
            sw.set_title(&esc(if a.display_name.is_empty() {
                &a.name
            } else {
                &a.display_name
            }));
            sw.set_subtitle(&esc(&a.name));
            let is_on = a
                .current
                .as_ref()
                .and_then(|v| {
                    v.as_i64()
                        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                })
                .unwrap_or(0)
                != 0;
            sw.set_active(is_on);
            let attr_name = a.name.clone();
            let hub = Rc::clone(&ctx.hub);
            sw.connect_active_notify(move |s| {
                hub.send(GuiCommand::SetPlatformAttr {
                    name: attr_name.clone(),
                    value: i64::from(s.is_active()),
                });
            });
            let w: gtk4::Widget = sw.upcast();
            grp.add(&w);
            rows.push(w);
        } else {
            let r = adw::ActionRow::new();
            r.set_title(&esc(if a.display_name.is_empty() {
                &a.name
            } else {
                &a.display_name
            }));
            r.set_subtitle(&esc(&format!(
                "{} = {}",
                a.name,
                a.current
                    .as_ref()
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "–".into())
            )));
            let w: gtk4::Widget = r.upcast();
            grp.add(&w);
            rows.push(w);
        }
    }
}

impl PageWidget for PerformancePage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.ctx.hub.send(GuiCommand::FetchPowerAndFirmware);
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        self.live_temp_pill
            .set_text(&fmt_temp(snap.cpu.temp_c, temp_unit));
        self.live_watts_pill
            .set_text(&fmt_watts(snap.cpu.package_power_w));
        self.live_gov_pill.set_text(&format!(
            "{} · {}",
            snap.cpu.governor.as_deref().unwrap_or("–"),
            snap.cpu.epp.as_deref().unwrap_or("–")
        ));
    }

    fn on_daemon_status(&mut self, status: &DaemonStatus) {
        if let Some(ref p_str) = status.profile {
            if let Ok(parsed) = Profile::parse(p_str) {
                self.quiet_sync.set(true);
                for (prof, btn) in &self.profile_btns {
                    if *prof == parsed && !btn.is_active() {
                        btn.set_active(true);
                    }
                }
                self.quiet_sync.set(false);
            }
        }
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        if let GuiEvent::PowerAndFirmwareLoaded {
            limits,
            attrs,
            config,
        } = ev
        {
            *self.cur_cfg.borrow_mut() = (**config).clone();
            self.gm_enabled.set_active(config.game_mode.enabled);
            self.gm_ac.set_active(config.game_mode.require_ac);
            self.gm_procs
                .set_text(&config.game_mode.custom_process_names.join(", "));

            clear_pref_group_rows(&self.scen_group, &mut self.scen_rows);
            for sc in config.all_scenarios() {
                let r = adw::ActionRow::new();
                r.set_title(&esc(&sc.name));
                r.set_subtitle(&esc(&sc.description));
                r.set_subtitle_lines(0);
                let b = action_button("Apply", "suggested-action", None);
                let sid = sc.id.clone();
                let hub = Rc::clone(&self.ctx.hub);
                b.connect_clicked(move |_| hub.send(GuiCommand::ApplyScenario(sid.clone())));
                r.add_suffix(&b);
                let w: gtk4::Widget = r.upcast();
                self.scen_group.add(&w);
                self.scen_rows.push(w);
            }

            rebuild_limits(&self.limits_group, &mut self.limit_rows, limits, &self.ctx);
            rebuild_attrs(&self.attrs_group, &mut self.attr_rows, attrs, &self.ctx);
        }
    }
}
