// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! CPU monitor page: total/core utilisation, frequency, governor/EPP, RAPL power, caches.

use asusius_sys::sampler::{StaticSystemInfo, TelemetrySnapshot};
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::charts::{Chart, ChartConfig, ChartSeriesSpec, CoreGrid};
use crate::pages::{esc, kpi_card, monitor_scroll_page};
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_mhz, fmt_percent, fmt_temp, fmt_watts};

pub struct CpuPage {
    root: gtk4::ScrolledWindow,
    pct_val: gtk4::Label,
    pct_sub: gtk4::Label,
    temp_val: gtk4::Label,
    temp_sub: gtk4::Label,
    freq_val: gtk4::Label,
    freq_sub: gtk4::Label,
    pwr_val: gtk4::Label,
    pwr_sub: gtk4::Label,
    chart: Chart,
    cores: CoreGrid,
    model_row: adw::ActionRow,
    topo_row: adw::ActionRow,
    cache_row: adw::ActionRow,
    load_row: adw::ActionRow,
    per_core_buf: Vec<f64>,
}

impl Default for CpuPage {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuPage {
    pub fn new() -> Self {
        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 12);

        let kpis = gtk4::FlowBox::new();
        kpis.set_selection_mode(gtk4::SelectionMode::None);
        kpis.set_homogeneous(true);
        kpis.set_min_children_per_line(1);
        kpis.set_max_children_per_line(4);
        kpis.set_column_spacing(10);
        kpis.set_row_spacing(10);

        let (c1, pct_val, pct_sub) = kpi_card("CPU Utilisation", "–", "User / Sys");
        let (c2, temp_val, temp_sub) = kpi_card("Package Temp", "–", "Thermal zone");
        let (c3, freq_val, freq_sub) = kpi_card("Frequency", "–", "Governor");
        let (c4, pwr_val, pwr_sub) = kpi_card("Package Power", "–", "RAPL / EPP");
        for c in [&c1, &c2, &c3, &c4] {
            kpis.insert(c, -1);
        }
        root_box.append(&kpis);

        let chart_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        chart_box.add_css_class("monitor-panel");
        let c_hdr = gtk4::Label::new(Some("CPU History (2 Hz)"));
        c_hdr.add_css_class("heading");
        c_hdr.set_xalign(0.0);
        let chart = Chart::new(
            ChartConfig {
                sample_interval_s: 0.5,
                ..ChartConfig::default()
            },
            vec![
                ChartSeriesSpec::new("Total %", "primary", true, false),
                ChartSeriesSpec::new("System %", "gold", false, true),
            ],
            420,
            180,
        );
        chart_box.append(&c_hdr);
        chart_box.append(chart.widget());
        root_box.append(&chart_box);

        let cores_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        cores_box.add_css_class("monitor-panel");
        let cg_hdr = gtk4::Label::new(Some("Logical Cores"));
        cg_hdr.add_css_class("heading");
        cg_hdr.set_xalign(0.0);
        let cores = CoreGrid::new(420, 120);
        cores_box.append(&cg_hdr);
        cores_box.append(cores.widget());
        root_box.append(&cores_box);

        let grp = adw::PreferencesGroup::new();
        grp.set_title("Processor Details");
        let model_row = adw::ActionRow::new();
        model_row.set_title("Model");
        let topo_row = adw::ActionRow::new();
        topo_row.set_title(&esc("Topology & Turbo"));
        let cache_row = adw::ActionRow::new();
        cache_row.set_title("CPU Caches");
        let load_row = adw::ActionRow::new();
        load_row.set_title("Load Average (1m / 5m / 15m)");
        for r in [&model_row, &topo_row, &cache_row, &load_row] {
            grp.add(r);
        }
        root_box.append(&grp);

        Self {
            root: monitor_scroll_page(&root_box),
            pct_val,
            pct_sub,
            temp_val,
            temp_sub,
            freq_val,
            freq_sub,
            pwr_val,
            pwr_sub,
            chart,
            cores,
            model_row,
            topo_row,
            cache_row,
            load_row,
            per_core_buf: Vec::new(),
        }
    }
}

impl PageWidget for CpuPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_static_info(&mut self, info: &StaticSystemInfo) {
        self.model_row.set_subtitle(&esc(&info.cpu_model));
        self.topo_row.set_subtitle(&esc(&format!(
            "{} physical cores · {} logical threads",
            info.cpu_cores_physical, info.cpu_cores_logical
        )));
        let caches: Vec<String> = info
            .cpu_caches
            .iter()
            .map(|c| format!("L{} {} {} KiB (x{})", c.level, c.kind, c.size_kb, c.count))
            .collect();
        let cache_str = if caches.is_empty() {
            "–".to_string()
        } else {
            caches.join(" · ")
        };
        self.cache_row.set_subtitle(&esc(&cache_str));
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        self.pct_val
            .set_text(&fmt_percent(Some(snap.cpu.total_pct)));
        self.pct_sub.set_text(&format!(
            "User {:.0}% · Sys {:.0}% · IOwait {:.0}%",
            snap.cpu.user_pct, snap.cpu.sys_pct, snap.cpu.iowait_pct
        ));
        self.temp_val
            .set_text(&fmt_temp(snap.cpu.temp_c, temp_unit));
        self.temp_sub.set_text(
            snap.cpu
                .turbo_enabled
                .map(|t| {
                    if t {
                        "Turbo Boost on"
                    } else {
                        "Turbo Boost off"
                    }
                })
                .unwrap_or("Thermal sensor"),
        );
        self.freq_val.set_text(&fmt_mhz(snap.cpu.avg_mhz));
        self.freq_sub
            .set_text(snap.cpu.governor.as_deref().unwrap_or("–"));
        self.pwr_val.set_text(&fmt_watts(snap.cpu.package_power_w));
        self.pwr_sub
            .set_text(&format!("EPP: {}", snap.cpu.epp.as_deref().unwrap_or("–")));

        self.load_row.set_subtitle(&esc(&format!(
            "{:.2} · {:.2} · {:.2}",
            snap.cpu.load_1, snap.cpu.load_5, snap.cpu.load_15
        )));

        self.chart
            .push_values(snap.ts, &[snap.cpu.total_pct, snap.cpu.sys_pct]);
        self.per_core_buf.clear();
        self.per_core_buf
            .extend(snap.cpu.per_core.iter().map(|c| c.total_pct));
        self.cores.update(&self.per_core_buf);
    }
}
