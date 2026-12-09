// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Fans & Thermal Sensors monitor page.

use asusius_sys::sampler::TelemetrySnapshot;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::charts::{Chart, ChartConfig, ChartSeriesSpec};
use crate::pages::{clear_pref_group_rows, esc, kpi_card, monitor_scroll_page, pill_label};
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_rpm, fmt_temp};

pub struct FanMonPage {
    root: gtk4::ScrolledWindow,
    cpu_fan_val: gtk4::Label,
    cpu_fan_sub: gtk4::Label,
    gpu_fan_val: gtk4::Label,
    gpu_fan_sub: gtk4::Label,
    temp_val: gtk4::Label,
    temp_sub: gtk4::Label,
    chart: Chart,
    sensors_grp: adw::PreferencesGroup,
    sensor_rows: Vec<gtk4::Widget>,
}

impl Default for FanMonPage {
    fn default() -> Self {
        Self::new()
    }
}

impl FanMonPage {
    pub fn new() -> Self {
        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 12);

        let kpis = gtk4::FlowBox::new();
        kpis.set_selection_mode(gtk4::SelectionMode::None);
        kpis.set_homogeneous(true);
        kpis.set_min_children_per_line(1);
        kpis.set_max_children_per_line(3);
        kpis.set_column_spacing(10);
        kpis.set_row_spacing(10);

        let (c1, cpu_fan_val, cpu_fan_sub) = kpi_card("CPU Fan", "–", "Session peak");
        let (c2, gpu_fan_val, gpu_fan_sub) = kpi_card("GPU Fan", "–", "Session peak");
        let (c3, temp_val, temp_sub) = kpi_card("CPU / NVMe Temp", "–", "Thermal zones");
        for c in [&c1, &c2, &c3] {
            kpis.insert(c, -1);
        }
        root_box.append(&kpis);

        let chart_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        chart_box.add_css_class("monitor-panel");
        let c_hdr = gtk4::Label::new(Some("Fan Speeds (RPM)"));
        c_hdr.add_css_class("heading");
        c_hdr.set_xalign(0.0);
        let chart = Chart::new(
            ChartConfig {
                sample_interval_s: 0.5,
                y_fixed: None,
                y_floor: Some(0.0),
                min_span: 1000.0,
                unit_suffix: " RPM".into(),
                ..ChartConfig::default()
            },
            vec![
                ChartSeriesSpec::new("Fan 1", "primary", true, false),
                ChartSeriesSpec::new("Fan 2", "gold", false, true),
            ],
            420,
            180,
        );
        chart_box.append(&c_hdr);
        chart_box.append(chart.widget());
        root_box.append(&chart_box);

        let sensors_grp = adw::PreferencesGroup::new();
        sensors_grp.set_title("Hardware Thermal Sensors");
        root_box.append(&sensors_grp);

        Self {
            root: monitor_scroll_page(&root_box),
            cpu_fan_val,
            cpu_fan_sub,
            gpu_fan_val,
            gpu_fan_sub,
            temp_val,
            temp_sub,
            chart,
            sensors_grp,
            sensor_rows: Vec::new(),
        }
    }
}

impl PageWidget for FanMonPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        let mut iter = snap.fans.rpms.iter();
        let first = iter.next();
        let second = iter.next();

        self.cpu_fan_val.set_text(&fmt_rpm(first.map(|(_, v)| *v)));
        if let Some((k, _)) = first {
            let peak = snap.fans.session_peaks.get(k).copied();
            self.cpu_fan_sub
                .set_text(&format!("{k} · Peak {}", fmt_rpm(peak)));
        }

        self.gpu_fan_val.set_text(&fmt_rpm(second.map(|(_, v)| *v)));
        if let Some((k, _)) = second {
            let peak = snap.fans.session_peaks.get(k).copied();
            self.gpu_fan_sub
                .set_text(&format!("{k} · Peak {}", fmt_rpm(peak)));
        }

        self.temp_val
            .set_text(&fmt_temp(snap.fans.cpu_temp_c, temp_unit));
        self.temp_sub.set_text(&format!(
            "NVMe {} · Memory {}",
            fmt_temp(snap.fans.nvme_temp_c, temp_unit),
            fmt_temp(snap.fans.memory_temp_c, temp_unit)
        ));

        self.chart.push_values(
            snap.ts,
            &[
                first.map(|(_, v)| f64::from(*v)).unwrap_or(f64::NAN),
                second.map(|(_, v)| f64::from(*v)).unwrap_or(f64::NAN),
            ],
        );

        clear_pref_group_rows(&self.sensors_grp, &mut self.sensor_rows);
        for tr in snap.fans.readings.iter().take(24) {
            let r = adw::ActionRow::new();
            r.set_title(&esc(&tr.label));
            r.set_subtitle(&esc(&tr.source));
            let tone = if tr.temp_c >= 88.0 {
                "err"
            } else if tr.temp_c >= 75.0 {
                "warn"
            } else {
                "dim"
            };
            r.add_suffix(&pill_label(&fmt_temp(Some(tr.temp_c), temp_unit), tone));
            let w: gtk4::Widget = r.upcast();
            self.sensors_grp.add(&w);
            self.sensor_rows.push(w);
        }
    }
}
