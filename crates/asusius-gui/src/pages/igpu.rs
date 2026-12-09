// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Integrated GPU monitor page: DRM freq/busy/RC6 + fdinfo DRM clients.

use asusius_sys::sampler::{StaticSystemInfo, TelemetrySnapshot};
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::charts::{Chart, ChartConfig, ChartSeriesSpec, Meter};
use crate::pages::{clear_pref_group_rows, esc, kpi_card, monitor_scroll_page, pill_label};
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_percent, fmt_temp};

pub struct IgpuPage {
    root: gtk4::ScrolledWindow,
    busy_val: gtk4::Label,
    busy_sub: gtk4::Label,
    freq_val: gtk4::Label,
    freq_sub: gtk4::Label,
    rc6_val: gtk4::Label,
    rc6_sub: gtk4::Label,
    meter: Meter,
    chart: Chart,
    clients_grp: adw::PreferencesGroup,
    client_rows: Vec<gtk4::Widget>,
    hw_row: adw::ActionRow,
}

impl Default for IgpuPage {
    fn default() -> Self {
        Self::new()
    }
}

impl IgpuPage {
    pub fn new() -> Self {
        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 12);

        let kpis = gtk4::FlowBox::new();
        kpis.set_selection_mode(gtk4::SelectionMode::None);
        kpis.set_homogeneous(true);
        kpis.set_min_children_per_line(1);
        kpis.set_max_children_per_line(3);
        kpis.set_column_spacing(10);
        kpis.set_row_spacing(10);

        let (c1, busy_val, busy_sub) = kpi_card("Render Busy", "–", "DRM engine");
        let (c2, freq_val, freq_sub) = kpi_card("Clock", "–", "Min / Max");
        let (c3, rc6_val, rc6_sub) = kpi_card("Awake / Temp", "–", "RC6 & thermal");
        for c in [&c1, &c2, &c3] {
            kpis.insert(c, -1);
        }
        root_box.append(&kpis);

        let chart_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        chart_box.add_css_class("monitor-panel");
        let meter = Meter::new(420, 8);
        let chart = Chart::new(
            ChartConfig {
                sample_interval_s: 0.5,
                ..ChartConfig::default()
            },
            vec![
                ChartSeriesSpec::new("Render %", "primary", true, false),
                ChartSeriesSpec::new("Awake %", "sage", false, true),
            ],
            420,
            175,
        );
        chart_box.append(meter.widget());
        chart_box.append(chart.widget());
        root_box.append(&chart_box);

        let info_grp = adw::PreferencesGroup::new();
        info_grp.set_title("Adapter");
        let hw_row = adw::ActionRow::new();
        hw_row.set_title("Integrated Graphics");
        hw_row.set_subtitle("Probing DRM card…");
        info_grp.add(&hw_row);
        root_box.append(&info_grp);

        let clients_grp = adw::PreferencesGroup::new();
        clients_grp.set_title("DRM fdinfo Clients");
        root_box.append(&clients_grp);

        Self {
            root: monitor_scroll_page(&root_box),
            busy_val,
            busy_sub,
            freq_val,
            freq_sub,
            rc6_val,
            rc6_sub,
            meter,
            chart,
            clients_grp,
            client_rows: Vec::new(),
            hw_row,
        }
    }
}

impl PageWidget for IgpuPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_static_info(&mut self, info: &StaticSystemInfo) {
        self.hw_row.set_subtitle(&esc(&format!(
            "{} · driver {} · PCI {}",
            info.igpu_name.as_deref().unwrap_or("Integrated GPU"),
            info.igpu_driver.as_deref().unwrap_or("–"),
            info.igpu_pci_addr.as_deref().unwrap_or("–")
        )));
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        let busy = snap.igpu.render_busy_pct.unwrap_or(0.0);
        self.busy_val
            .set_text(&fmt_percent(snap.igpu.render_busy_pct));
        self.busy_sub
            .set_text(snap.igpu.driver.as_deref().unwrap_or("DRM"));
        self.meter
            .set_fraction((busy / 100.0).clamp(0.0, 1.0), busy >= 85.0);

        self.freq_val.set_text(
            &snap
                .igpu
                .act_mhz
                .map(|m| format!("{m} MHz"))
                .unwrap_or_else(|| "–".into()),
        );
        self.freq_sub.set_text(&format!(
            "Req {} · Range {}-{} MHz",
            snap.igpu
                .req_mhz
                .map(|m| m.to_string())
                .unwrap_or_else(|| "–".into()),
            snap.igpu
                .min_mhz
                .map(|m| m.to_string())
                .unwrap_or_else(|| "–".into()),
            snap.igpu
                .max_mhz
                .map(|m| m.to_string())
                .unwrap_or_else(|| "–".into())
        ));
        self.rc6_val.set_text(&fmt_percent(snap.igpu.awake_pct));
        self.rc6_sub
            .set_text(&fmt_temp(snap.igpu.temp_c, temp_unit));

        self.chart.push_values(
            snap.ts,
            &[
                snap.igpu.render_busy_pct.unwrap_or(f64::NAN),
                snap.igpu.awake_pct.unwrap_or(f64::NAN),
            ],
        );

        clear_pref_group_rows(&self.clients_grp, &mut self.client_rows);
        if snap.igpu.clients.is_empty() {
            let r = adw::ActionRow::new();
            r.set_title("No active DRM render clients");
            let w: gtk4::Widget = r.upcast();
            self.clients_grp.add(&w);
            self.client_rows.push(w);
        } else {
            for c in snap.igpu.clients.iter().take(16) {
                let r = adw::ActionRow::new();
                r.set_title(&esc(&format!("{} (PID {})", c.comm, c.pid)));
                r.add_suffix(&pill_label(&format!("{:.1}%", c.render_pct), "dim"));
                let w: gtk4::Widget = r.upcast();
                self.clients_grp.add(&w);
                self.client_rows.push(w);
            }
        }
    }
}
