// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Discrete GPU monitor page: D3cold sleep card, NVML telemetry, wake culprits.

use std::rc::Rc;

use asusius_sys::sampler::TelemetrySnapshot;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::charts::{Chart, ChartConfig, ChartSeriesSpec, Meter};
use crate::pages::{
    action_button, clear_pref_group_rows, esc, kpi_card, monitor_scroll_page, pill_label,
    set_pill_tone, PageContext,
};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_bytes, fmt_percent, fmt_temp, fmt_watts};

pub struct DgpuPage {
    root: gtk4::ScrolledWindow,
    ctx: PageContext,
    power_pill: gtk4::Label,
    gpu_val: gtk4::Label,
    gpu_sub: gtk4::Label,
    vram_val: gtk4::Label,
    vram_sub: gtk4::Label,
    temp_val: gtk4::Label,
    temp_sub: gtk4::Label,
    clock_val: gtk4::Label,
    clock_sub: gtk4::Label,
    vram_meter: Meter,
    chart: Chart,
    sleep_banner: adw::ActionRow,
    procs_grp: adw::PreferencesGroup,
    proc_rows: Vec<gtk4::Widget>,
    culprits_grp: adw::PreferencesGroup,
    culprit_rows: Vec<gtk4::Widget>,
}

impl DgpuPage {
    pub fn new(ctx: PageContext) -> Self {
        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 12);

        let hdr = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        let ttl = gtk4::Label::new(Some("Discrete GPU State"));
        ttl.add_css_class("heading");
        ttl.set_xalign(0.0);
        ttl.set_hexpand(true);
        ttl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        let power_pill = pill_label("Unknown", "dim");
        let scan_btn = action_button("Scan Culprits", "", Some("edit-find-symbolic"));
        scan_btn.set_tooltip_text(Some("Scan Wake Culprits"));
        let hub = Rc::clone(&ctx.hub);
        scan_btn.connect_clicked(move |_| {
            hub.send(GuiCommand::FetchDgpuCulprits);
        });
        hdr.append(&ttl);
        hdr.append(&power_pill);
        hdr.append(&scan_btn);
        root_box.append(&hdr);

        let sleep_grp = adw::PreferencesGroup::new();
        let sleep_banner = adw::ActionRow::new();
        sleep_banner.set_title("dGPU suspended cleanly (D3cold)");
        sleep_banner.set_subtitle(
            "Nvidia runtime PM is in D3cold — Asusius does not wake the card with NVML.",
        );
        sleep_banner.add_prefix(&gtk4::Image::from_icon_name("weather-clear-night-symbolic"));
        sleep_banner.set_visible(false);
        sleep_grp.add(&sleep_banner);
        root_box.append(&sleep_grp);

        let kpis = gtk4::FlowBox::new();
        kpis.set_selection_mode(gtk4::SelectionMode::None);
        kpis.set_homogeneous(true);
        kpis.set_min_children_per_line(1);
        kpis.set_max_children_per_line(4);
        kpis.set_column_spacing(10);
        kpis.set_row_spacing(10);

        let (c1, gpu_val, gpu_sub) = kpi_card("GPU Load", "–", "Enc / Dec");
        let (c2, vram_val, vram_sub) = kpi_card("VRAM", "–", "Memory util");
        let (c3, temp_val, temp_sub) = kpi_card("Temp & Power", "–", "Watts / Limit");
        let (c4, clock_val, clock_sub) = kpi_card("Clocks", "–", "P-state");
        for c in [&c1, &c2, &c3, &c4] {
            kpis.insert(c, -1);
        }
        root_box.append(&kpis);

        let chart_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        chart_box.add_css_class("monitor-panel");
        let vram_meter = Meter::new(420, 8);
        let chart = Chart::new(
            ChartConfig {
                sample_interval_s: 0.5,
                ..ChartConfig::default()
            },
            vec![
                ChartSeriesSpec::new("Core %", "primary", true, false),
                ChartSeriesSpec::new("Mem %", "gold", false, true),
            ],
            420,
            175,
        );
        chart_box.append(vram_meter.widget());
        chart_box.append(chart.widget());
        root_box.append(&chart_box);

        let procs_grp = adw::PreferencesGroup::new();
        procs_grp.set_title("Active dGPU Processes (NVML)");
        root_box.append(&procs_grp);

        let culprits_grp = adw::PreferencesGroup::new();
        culprits_grp.set_title("dGPU Wake Culprits");
        culprits_grp.set_description(Some(
            "Inspect /dev/nvidia* open FDs without waking a suspended card.",
        ));
        root_box.append(&culprits_grp);

        Self {
            root: monitor_scroll_page(&root_box),
            ctx,
            power_pill,
            gpu_val,
            gpu_sub,
            vram_val,
            vram_sub,
            temp_val,
            temp_sub,
            clock_val,
            clock_sub,
            vram_meter,
            chart,
            sleep_banner,
            procs_grp,
            proc_rows: Vec::new(),
            culprits_grp,
            culprit_rows: Vec::new(),
        }
    }
}

impl PageWidget for DgpuPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.ctx.hub.send(GuiCommand::FetchDgpuCulprits);
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        let pstate = snap.dgpu.power_state.as_deref().unwrap_or("–");
        let suspended = pstate == "D3cold" || !snap.dgpu.active;
        self.sleep_banner.set_visible(suspended);
        set_pill_tone(
            &self.power_pill,
            &format!(
                "{pstate} · {}",
                snap.dgpu.runtime_status.as_deref().unwrap_or("–")
            ),
            if suspended { "ok" } else { "warn" },
        );

        if suspended {
            self.gpu_val.set_text(pstate);
            self.gpu_sub.set_text("Suspended");
            self.vram_val.set_text("0 B");
            self.vram_sub.set_text(
                &snap
                    .dgpu
                    .vram_total_bytes
                    .map(fmt_bytes)
                    .unwrap_or_else(|| "–".into()),
            );
            self.temp_val.set_text("–");
            self.temp_sub.set_text("0.0 W");
            self.clock_val.set_text("–");
            self.clock_sub.set_text("Idle");
            self.vram_meter.set_fraction(0.0, false);
            return;
        }

        self.gpu_val.set_text(&fmt_percent(snap.dgpu.util_pct));
        self.gpu_sub.set_text(&format!(
            "Enc {} · Dec {}",
            fmt_percent(snap.dgpu.enc_util_pct),
            fmt_percent(snap.dgpu.dec_util_pct)
        ));
        let v_used = snap.dgpu.vram_used_bytes.unwrap_or(0);
        let v_tot = snap.dgpu.vram_total_bytes.unwrap_or(0);
        self.vram_val.set_text(&fmt_bytes(v_used));
        self.vram_sub.set_text(&format!("of {}", fmt_bytes(v_tot)));
        if v_tot > 0 {
            let frac = (v_used as f64 / v_tot as f64).clamp(0.0, 1.0);
            self.vram_meter.set_fraction(frac, frac >= 0.9);
        }

        self.temp_val
            .set_text(&fmt_temp(snap.dgpu.temp_c, temp_unit));
        self.temp_sub.set_text(&format!(
            "{} / {}",
            fmt_watts(snap.dgpu.power_w),
            fmt_watts(snap.dgpu.power_limit_w)
        ));
        self.clock_val.set_text(
            &snap
                .dgpu
                .gr_mhz
                .map(|m| format!("{m} MHz"))
                .unwrap_or_else(|| "–".into()),
        );
        self.clock_sub.set_text(&format!(
            "Mem {} MHz · P{}",
            snap.dgpu
                .mem_mhz
                .map(|m| m.to_string())
                .unwrap_or_else(|| "–".into()),
            snap.dgpu
                .pstate
                .map(|p| p.to_string())
                .unwrap_or_else(|| "–".into())
        ));
        self.chart.push_values(
            snap.ts,
            &[
                snap.dgpu.util_pct.unwrap_or(f64::NAN),
                snap.dgpu.mem_util_pct.unwrap_or(f64::NAN),
            ],
        );

        clear_pref_group_rows(&self.procs_grp, &mut self.proc_rows);
        if snap.dgpu.processes.is_empty() {
            let r = adw::ActionRow::new();
            r.set_title("No active compute/graphics clients");
            let w: gtk4::Widget = r.upcast();
            self.procs_grp.add(&w);
            self.proc_rows.push(w);
        } else {
            for proc_item in snap.dgpu.processes.iter().take(16) {
                let r = adw::ActionRow::new();
                r.set_title(&esc(&format!("PID {} ({})", proc_item.pid, proc_item.kind)));
                r.add_suffix(&pill_label(
                    &proc_item
                        .vram_bytes
                        .map(fmt_bytes)
                        .unwrap_or_else(|| "–".into()),
                    "dim",
                ));
                let w: gtk4::Widget = r.upcast();
                self.procs_grp.add(&w);
                self.proc_rows.push(w);
            }
        }
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        if let GuiEvent::DgpuCulpritsLoaded(rep) = ev {
            clear_pref_group_rows(&self.culprits_grp, &mut self.culprit_rows);
            if rep.culprits.is_empty() {
                let r = adw::ActionRow::new();
                r.set_title("No wake culprits detected");
                r.set_subtitle(&esc(&rep.note));
                let w: gtk4::Widget = r.upcast();
                self.culprits_grp.add(&w);
                self.culprit_rows.push(w);
            } else {
                for c in rep.culprits.iter().take(20) {
                    let r = adw::ActionRow::new();
                    r.set_title(&esc(&format!("{} (PID {})", c.name, c.pid)));
                    r.set_subtitle(&esc(&format!(
                        "{} · held: {}",
                        c.reason,
                        c.held_devices.join(", ")
                    )));
                    r.set_subtitle_lines(0);
                    r.add_suffix(&pill_label(
                        &format!("~{:.1} W", c.estimated_penalty_w),
                        "warn",
                    ));
                    let w: gtk4::Widget = r.upcast();
                    self.culprits_grp.add(&w);
                    self.culprit_rows.push(w);
                }
            }
        }
    }
}
