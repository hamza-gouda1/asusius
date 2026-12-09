// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Overview / Dashboard page (`can_park = false`).

use std::cell::Cell;
use std::rc::Rc;

use asusius_core::models::Profile;
use asusius_sys::sampler::{StaticSystemInfo, TelemetrySnapshot};
use gtk4::prelude::*;

use crate::charts::{Chart, ChartConfig, ChartSeriesSpec, Meter};
use crate::pages::{kpi_card, monitor_scroll_page, pill_label, set_pill_tone, PageContext};
use crate::runtime::{DaemonStatus, GuiCommand};
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_bytes, fmt_percent, fmt_rpm, fmt_temp, fmt_watts};

pub struct DashboardPage {
    root: gtk4::ScrolledWindow,
    profile_btns: Vec<(Profile, gtk4::ToggleButton)>,
    quiet_sync: Rc<Cell<bool>>,
    cpu_val: gtk4::Label,
    cpu_sub: gtk4::Label,
    mem_val: gtk4::Label,
    mem_sub: gtk4::Label,
    dgpu_val: gtk4::Label,
    dgpu_sub: gtk4::Label,
    igpu_val: gtk4::Label,
    igpu_sub: gtk4::Label,
    fan_val: gtk4::Label,
    fan_sub: gtk4::Label,
    bat_val: gtk4::Label,
    bat_sub: gtk4::Label,
    cpu_meter: Meter,
    mem_meter: Meter,
    util_chart: Chart,
    temp_chart: Chart,
    daemon_pill: gtk4::Label,
    scenario_pill: gtk4::Label,
    gamemode_pill: gtk4::Label,
    fx_pill: gtk4::Label,
    host_label: gtk4::Label,
}

impl DashboardPage {
    pub fn new(ctx: PageContext) -> Self {
        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 14);

        // Hero profile switcher + host strip
        let hero = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        hero.add_css_class("monitor-panel");

        let host_label = gtk4::Label::new(Some("ASUS TUF / ROG Hardware Control"));
        host_label.add_css_class("heading");
        host_label.set_xalign(0.0);
        host_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        hero.append(&host_label);

        let pills_flow = gtk4::FlowBox::new();
        pills_flow.set_selection_mode(gtk4::SelectionMode::None);
        pills_flow.set_min_children_per_line(1);
        pills_flow.set_max_children_per_line(4);
        pills_flow.set_column_spacing(6);
        pills_flow.set_row_spacing(6);
        let daemon_pill = pill_label("Daemon: offline", "dim");
        let scenario_pill = pill_label("No scenario", "dim");
        let gamemode_pill = pill_label("Game Mode off", "dim");
        let fx_pill = pill_label("Aura static", "dim");
        pills_flow.insert(&daemon_pill, -1);
        pills_flow.insert(&scenario_pill, -1);
        pills_flow.insert(&gamemode_pill, -1);
        pills_flow.insert(&fx_pill, -1);
        hero.append(&pills_flow);

        let prof_flow = gtk4::FlowBox::new();
        prof_flow.set_selection_mode(gtk4::SelectionMode::None);
        prof_flow.set_homogeneous(true);
        prof_flow.set_min_children_per_line(1);
        prof_flow.set_max_children_per_line(3);
        prof_flow.set_column_spacing(10);
        prof_flow.set_row_spacing(8);

        let quiet_sync = Rc::new(Cell::new(false));
        let mut profile_btns: Vec<(Profile, gtk4::ToggleButton)> = Vec::new();
        let mut first_btn: Option<gtk4::ToggleButton> = None;

        for (prof, title, desc, icon) in [
            (
                Profile::Quiet,
                "Quiet",
                "Whisper acoustics, power-saving boost",
                "weather-clear-night-symbolic",
            ),
            (
                Profile::Balanced,
                "Balanced",
                "Adaptive acoustics & dynamic boost",
                "power-profile-balanced-symbolic",
            ),
            (
                Profile::Performance,
                "Performance",
                "Maximum thermal & sustained wattage",
                "power-profile-performance-symbolic",
            ),
        ] {
            let b_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
            b_box.set_margin_top(6);
            b_box.set_margin_bottom(6);
            let h = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
            h.append(&gtk4::Image::from_icon_name(icon));
            let t = gtk4::Label::new(Some(title));
            t.add_css_class("card-title");
            h.append(&t);
            b_box.append(&h);
            let s = gtk4::Label::new(Some(desc));
            s.add_css_class("card-sub");
            s.set_xalign(0.0);
            s.set_wrap(true);
            b_box.append(&s);

            let btn = gtk4::ToggleButton::new();
            btn.set_child(Some(&b_box));
            btn.add_css_class("profile-card");
            if let Some(ref g) = first_btn {
                btn.set_group(Some(g));
            } else {
                first_btn = Some(btn.clone());
            }
            let hub = Rc::clone(&ctx.hub);
            let q = Rc::clone(&quiet_sync);
            btn.connect_toggled(move |b| {
                if b.is_active() && !q.get() {
                    hub.send(GuiCommand::SetProfile(prof));
                }
            });
            prof_flow.insert(&btn, -1);
            profile_btns.push((prof, btn));
        }
        hero.append(&prof_flow);
        root_box.append(&hero);

        // 6 Clickable KPI cards
        let kpi_flow = gtk4::FlowBox::new();
        kpi_flow.set_selection_mode(gtk4::SelectionMode::None);
        kpi_flow.set_homogeneous(true);
        kpi_flow.set_min_children_per_line(1);
        kpi_flow.set_max_children_per_line(3);
        kpi_flow.set_column_spacing(10);
        kpi_flow.set_row_spacing(10);

        let wrap_click = |card: gtk4::Box, target: &'static str, nav: &Rc<dyn Fn(&str)>| {
            let btn = gtk4::Button::new();
            btn.add_css_class("flat");
            btn.set_child(Some(&card));
            let nav_c = Rc::clone(nav);
            btn.connect_clicked(move |_| nav_c(target));
            btn
        };

        let (cpu_card, cpu_val, cpu_sub) = kpi_card("CPU", "–", "Loading…");
        let cpu_meter = Meter::new(140, 6);
        cpu_card.append(cpu_meter.widget());
        kpi_flow.insert(&wrap_click(cpu_card, "cpu", &ctx.navigate), -1);

        let (mem_card, mem_val, mem_sub) = kpi_card("Memory", "–", "Loading…");
        let mem_meter = Meter::new(140, 6);
        mem_card.append(mem_meter.widget());
        kpi_flow.insert(&wrap_click(mem_card, "memory", &ctx.navigate), -1);

        let (dgpu_card, dgpu_val, dgpu_sub) = kpi_card("Discrete GPU", "–", "Checking power…");
        kpi_flow.insert(&wrap_click(dgpu_card, "dgpu", &ctx.navigate), -1);

        let (igpu_card, igpu_val, igpu_sub) = kpi_card("Integrated GPU", "–", "Checking…");
        kpi_flow.insert(&wrap_click(igpu_card, "igpu", &ctx.navigate), -1);

        let (fan_card, fan_val, fan_sub) = kpi_card("Fans & Thermals", "–", "Loading…");
        kpi_flow.insert(&wrap_click(fan_card, "fanmon", &ctx.navigate), -1);

        let (bat_card, bat_val, bat_sub) = kpi_card("Battery & Power", "–", "Loading…");
        kpi_flow.insert(&wrap_click(bat_card, "battery", &ctx.navigate), -1);

        root_box.append(&kpi_flow);

        // Two live 60s Charts side-by-side
        let charts_flow = gtk4::FlowBox::new();
        charts_flow.set_selection_mode(gtk4::SelectionMode::None);
        charts_flow.set_homogeneous(true);
        charts_flow.set_min_children_per_line(1);
        charts_flow.set_max_children_per_line(2);
        charts_flow.set_column_spacing(12);
        charts_flow.set_row_spacing(12);

        let util_chart = Chart::new(
            ChartConfig::default(),
            vec![
                ChartSeriesSpec::new("CPU %", "primary", true, false),
                ChartSeriesSpec::new("Memory %", "sage", false, true),
            ],
            340,
            175,
        );
        let c1_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        c1_box.add_css_class("monitor-panel");
        let c1_hdr = gtk4::Label::new(Some("CPU & Memory Utilisation (60 s)"));
        c1_hdr.add_css_class("heading");
        c1_hdr.set_xalign(0.0);
        c1_box.append(&c1_hdr);
        c1_box.append(util_chart.widget());
        charts_flow.insert(&c1_box, -1);

        let temp_chart = Chart::new(
            ChartConfig {
                y_fixed: None,
                y_floor: Some(25.0),
                min_span: 20.0,
                unit_suffix: "°".into(),
                ..ChartConfig::default()
            },
            vec![
                ChartSeriesSpec::new("CPU Temp", "gold", true, false),
                ChartSeriesSpec::new("dGPU Temp", "rose", false, true),
            ],
            340,
            175,
        );
        let c2_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        c2_box.add_css_class("monitor-panel");
        let c2_hdr = gtk4::Label::new(Some("Thermals (60 s)"));
        c2_hdr.add_css_class("heading");
        c2_hdr.set_xalign(0.0);
        c2_box.append(&c2_hdr);
        c2_box.append(temp_chart.widget());
        charts_flow.insert(&c2_box, -1);

        root_box.append(&charts_flow);

        Self {
            root: monitor_scroll_page(&root_box),
            profile_btns,
            quiet_sync,
            cpu_val,
            cpu_sub,
            mem_val,
            mem_sub,
            dgpu_val,
            dgpu_sub,
            igpu_val,
            igpu_sub,
            fan_val,
            fan_sub,
            bat_val,
            bat_sub,
            cpu_meter,
            mem_meter,
            util_chart,
            temp_chart,
            daemon_pill,
            scenario_pill,
            gamemode_pill,
            fx_pill,
            host_label,
        }
    }
}

impl PageWidget for DashboardPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn can_park(&self) -> bool {
        false
    }

    fn on_static_info(&mut self, info: &StaticSystemInfo) {
        self.host_label.set_text(&format!(
            "{} · {} ({}C/{}T)",
            info.hostname, info.cpu_model, info.cpu_cores_physical, info.cpu_cores_logical
        ));
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        self.cpu_val
            .set_text(&fmt_percent(Some(snap.cpu.total_pct)));
        self.cpu_sub.set_text(&format!(
            "{} · {} · {}",
            fmt_temp(snap.cpu.temp_c, temp_unit),
            fmt_watts(snap.cpu.package_power_w),
            snap.cpu.governor.as_deref().unwrap_or("–")
        ));
        self.cpu_meter.set_fraction(
            (snap.cpu.total_pct / 100.0).clamp(0.0, 1.0),
            snap.cpu.total_pct >= 85.0,
        );

        let mem_pct = snap.mem.used_pct();
        self.mem_val.set_text(&fmt_bytes(snap.mem.used_bytes));
        self.mem_sub.set_text(&format!(
            "{mem_pct:.0}% of {} · Swap {}",
            fmt_bytes(snap.mem.total_bytes),
            fmt_bytes(snap.mem.swap_used_bytes)
        ));
        self.mem_meter
            .set_fraction((mem_pct / 100.0).clamp(0.0, 1.0), mem_pct >= 85.0);

        let pstate = snap.dgpu.power_state.as_deref().unwrap_or("–");
        if pstate == "D3cold" || !snap.dgpu.active {
            self.dgpu_val.set_text(pstate);
            self.dgpu_sub.set_text("Suspended (0 W draw preserved)");
        } else {
            self.dgpu_val.set_text(&fmt_percent(snap.dgpu.util_pct));
            self.dgpu_sub.set_text(&format!(
                "{} · {} · {}",
                fmt_temp(snap.dgpu.temp_c, temp_unit),
                fmt_watts(snap.dgpu.power_w),
                snap.dgpu.name.as_deref().unwrap_or("NVIDIA GPU")
            ));
        }

        self.igpu_val
            .set_text(&fmt_percent(snap.igpu.render_busy_pct));
        self.igpu_sub.set_text(&format!(
            "{} · {} MHz",
            snap.igpu.driver.as_deref().unwrap_or("iGPU"),
            snap.igpu
                .act_mhz
                .map(|m| m.to_string())
                .unwrap_or_else(|| "–".into())
        ));

        let cpu_rpm = snap.fans.rpms.values().next().copied();
        let gpu_rpm = snap.fans.rpms.values().nth(1).copied();
        self.fan_val.set_text(&fmt_rpm(cpu_rpm));
        self.fan_sub.set_text(&format!(
            "2nd fan {} · CPU {}",
            fmt_rpm(gpu_rpm),
            fmt_temp(snap.fans.cpu_temp_c, temp_unit)
        ));

        self.bat_val.set_text(
            &snap
                .battery
                .percent
                .map(|p| format!("{p}%"))
                .unwrap_or_else(|| "AC".into()),
        );
        self.bat_sub.set_text(&format!(
            "{} · {} · Limit {}",
            snap.battery.status.as_deref().unwrap_or("AC"),
            fmt_watts(snap.battery.power_w),
            snap.battery
                .charge_limit
                .map(|l| format!("{l}%"))
                .unwrap_or_else(|| "–".into())
        ));

        self.util_chart
            .push_values(snap.ts, &[snap.cpu.total_pct, mem_pct]);
        let cpu_t = snap.cpu.temp_c.unwrap_or(f64::NAN);
        let dgpu_t = snap.dgpu.temp_c.unwrap_or(f64::NAN);
        self.temp_chart.push_values(snap.ts, &[cpu_t, dgpu_t]);
    }

    fn on_daemon_status(&mut self, status: &DaemonStatus) {
        if status.running {
            set_pill_tone(
                &self.daemon_pill,
                &format!("Daemon: v{}", status.version),
                "ok",
            );
        } else {
            set_pill_tone(&self.daemon_pill, "Daemon: offline", "dim");
        }
        if let Some(ref sc) = status.active_scenario {
            set_pill_tone(&self.scenario_pill, &format!("Scenario: {sc}"), "ok");
        } else {
            set_pill_tone(&self.scenario_pill, "No active scenario", "dim");
        }
        if status.game_mode_active {
            set_pill_tone(&self.gamemode_pill, "Game Mode active", "warn");
        } else {
            set_pill_tone(&self.gamemode_pill, "Game Mode off", "dim");
        }
        if let Some(ref fx) = status.effects.effect {
            set_pill_tone(&self.fx_pill, &format!("FX: {fx}"), "ok");
        } else {
            set_pill_tone(&self.fx_pill, "Aura hardware", "dim");
        }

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
}
