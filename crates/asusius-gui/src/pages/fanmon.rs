// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Fans and temperatures monitor page: CPU/GPU fan cards with 2-min & session peaks,
//! 4-series 120 s temperature chart (°C/°F unit-aware), and uncapped in-place sensor grid.

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use asusius_sys::sampler::{StaticSystemInfo, TelemetrySnapshot};
use gtk4::prelude::*;

use crate::chartmath::{AxisScaleKind, SeriesRing};
use crate::charts::{legend_widget, Chart, ChartConfig, ChartSeriesSpec, Meter};
use crate::pages::{
    action_button, hero_header, monitor_note, monitor_panel, monitor_scroll_page, stat_cell,
    stat_strip, PageContext,
};
use crate::prefs::load_prefs;
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_rpm, fmt_temp, fmt_temp_range_summary, gpu_vendor_title, temp_value};

const WINDOW_S: f64 = 120.0;

fn fmt_rpm_axis(v: f64) -> String {
    if !v.is_finite() || v <= 0.0 {
        "0".into()
    } else {
        let k = v / 1000.0;
        if (k - k.round()).abs() < 0.05 {
            format!("{:.0}k", k)
        } else {
            format!("{:.1}k", k)
        }
    }
}

fn ring_min_max(ring: &SeriesRing, min_t: Option<f64>) -> Option<(f64, f64)> {
    ring.min_max_since(min_t)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SensorGroup {
    Cpu,
    Gpu,
    Storage,
    MemoryBoard,
}

impl SensorGroup {
    const ALL: [Self; 4] = [Self::Cpu, Self::Gpu, Self::Storage, Self::MemoryBoard];

    fn title(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Gpu => "GPU",
            Self::Storage => "Storage",
            Self::MemoryBoard => "Memory & board",
        }
    }
}

fn classify_sensor_group(key: &str, label: &str, source: &str) -> SensorGroup {
    if key == "__cpu_pkg" {
        return SensorGroup::Cpu;
    }
    if key == "__dgpu" {
        return SensorGroup::Gpu;
    }
    let hay = format!(
        "{} {}",
        source.to_ascii_lowercase(),
        label.to_ascii_lowercase()
    );
    if [
        "coretemp", "k10temp", "zenpower", "cpu", "package", "tctl", "tdie", "peci",
    ]
    .iter()
    .any(|k| hay.contains(k))
    {
        SensorGroup::Cpu
    } else if ["nvidia", "amdgpu", "nouveau", "i915", "xe", "gpu"]
        .iter()
        .any(|k| hay.contains(k))
    {
        SensorGroup::Gpu
    } else if ["nvme", "drivetemp", "ssd", "hdd", "sata"]
        .iter()
        .any(|k| hay.contains(k))
    {
        SensorGroup::Storage
    } else {
        SensorGroup::MemoryBoard
    }
}

struct StatCells {
    section: gtk4::Box,
    flow: gtk4::FlowBox,
    cells: HashMap<String, (gtk4::Widget, gtk4::Label, Meter)>,
    has_visible: bool,
}

impl StatCells {
    fn new(title: &str, min_cols: u32, max_cols: u32) -> Self {
        let section = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        let cap = gtk4::Label::new(Some(title));
        cap.add_css_class("section-caption");
        cap.set_xalign(0.0);
        section.append(&cap);

        let flow = gtk4::FlowBox::new();
        flow.set_selection_mode(gtk4::SelectionMode::None);
        flow.set_homogeneous(true);
        flow.set_min_children_per_line(min_cols.max(1));
        flow.set_max_children_per_line(max_cols.max(1));
        flow.set_column_spacing(10);
        flow.set_row_spacing(10);
        section.append(&flow);
        section.set_visible(false);
        Self {
            section,
            flow,
            cells: HashMap::new(),
            has_visible: false,
        }
    }

    fn add(&mut self, key: &str, caption: &str, tooltip: Option<&str>) {
        if self.cells.contains_key(key) {
            return;
        }
        let (bx, val) = stat_cell(caption, "–", tooltip);
        let meter = Meter::new(110, 4);
        meter.widget().set_margin_top(2);
        meter.widget().set_visible(false);
        bx.append(meter.widget());
        self.flow.insert(&bx, -1);
        if let Some(child) = bx.parent() {
            child.set_focusable(false);
            self.cells.insert(key.to_string(), (child, val, meter));
        }
    }

    fn set_temp(&self, key: &str, text: &str, temp_c: Option<f64>) {
        if let Some((_, lbl, meter)) = self.cells.get(key) {
            if lbl.text() != text {
                lbl.set_text(text);
            }
            if let Some(t) = temp_c.filter(|v| v.is_finite()) {
                let frac = ((t - 20.0) / 80.0).clamp(0.0, 1.0);
                meter.set_fraction(frac, t >= 80.0);
                meter.widget().set_visible(true);
            } else {
                meter.widget().set_visible(false);
            }
        }
    }

    fn show(&self, key: &str, visible: bool) {
        if let Some((child, _, _)) = self.cells.get(key) {
            child.set_visible(visible);
        }
    }

    fn set_section_visible(&mut self, visible: bool) {
        if self.has_visible != visible {
            self.has_visible = visible;
            self.section.set_visible(visible);
        }
    }

    fn set_max_columns(&self, cols: u32) {
        self.flow.set_max_children_per_line(cols.max(1));
    }
}

struct FanCard {
    pair_row: gtk4::Box,
    val_lbl: gtk4::Label,
    temp_lbl: gtk4::Label,
    chart: Chart,
    peak_2m_val: gtk4::Label,
    peak_sess_val: gtk4::Label,
}

impl FanCard {
    fn new(title: &str, color: &'static str) -> (gtk4::Box, Self) {
        let (panel, _) = monitor_panel(title, None, None);

        let pair_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        pair_row.set_hexpand(true);

        let big = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        big.set_hexpand(true);
        let val_lbl = gtk4::Label::new(Some("–"));
        val_lbl.add_css_class("hero-kpi-primary");
        val_lbl.add_css_class("numeric");
        val_lbl.set_xalign(0.0);
        let unit_lbl = gtk4::Label::new(Some("rpm"));
        unit_lbl.add_css_class("stat-unit");
        unit_lbl.set_valign(gtk4::Align::End);
        big.append(&val_lbl);
        big.append(&unit_lbl);
        pair_row.append(&big);

        let temp_lbl = gtk4::Label::new(Some("–"));
        temp_lbl.add_css_class("hero-kpi-secondary");
        temp_lbl.add_css_class("numeric");
        temp_lbl.set_xalign(1.0);
        temp_lbl.set_valign(gtk4::Align::Center);
        pair_row.append(&temp_lbl);
        panel.append(&pair_row);

        let chart = Chart::new(
            ChartConfig {
                window_s: WINDOW_S,
                sample_interval_s: 0.5,
                y_fixed: Some((0.0, 7000.0)),
                y_floor: Some(0.0),
                min_span: 1000.0,
                unit_suffix: " rpm".into(),
                monitor: true,
                ..ChartConfig::default()
            },
            vec![ChartSeriesSpec::new("rpm", color, true, false)],
            360,
            150,
        );
        chart.set_formatter(fmt_rpm_axis);
        chart.set_hover_formatter(|v| fmt_rpm(Some(v.round().max(0.0) as u32)));
        panel.append(chart.widget());

        let (strip, vals) = stat_strip(&[("2-min peak", "–"), ("Session peak", "–")], 1, 2);
        panel.append(&strip);
        let mut iter = vals.into_iter();
        let peak_2m_val = iter.next().unwrap();
        let peak_sess_val = iter.next().unwrap();

        (
            panel,
            Self {
                pair_row,
                val_lbl,
                temp_lbl,
                chart,
                peak_2m_val,
                peak_sess_val,
            },
        )
    }
}

pub struct FanMonPage {
    root: gtk4::ScrolledWindow,
    ctx: PageContext,
    header_box: gtk4::Box,
    pills_box: gtk4::Box,
    sub_lbl: gtk4::Label,
    fans_flow: gtk4::FlowBox,
    cpu_fan: FanCard,
    gpu_fan: FanCard,
    missing_note: gtk4::Label,
    temp_chart: Chart,
    temp_range_vals: Vec<gtk4::Label>,
    sensor_groups: HashMap<SensorGroup, StatCells>,
    sensors_known: HashMap<String, SensorGroup>,
    session_peak_cpu: f64,
    session_peak_gpu: f64,
    temp_unit: String,
    last_snap: Option<TelemetrySnapshot>,
    dgpu_name: Option<String>,
}

impl FanMonPage {
    pub fn new(ctx: PageContext) -> Self {
        let body = gtk4::Box::new(gtk4::Orientation::Vertical, 16);

        let (header_box, _title_lbl, sub_lbl, pills_box) = hero_header("Fans and temperatures", "");
        let edit_btn = action_button(
            "Edit fan curves",
            "pill-button",
            Some("document-edit-symbolic"),
        );
        let nav = Rc::clone(&ctx.navigate);
        edit_btn.connect_clicked(move |_| {
            (nav)("fans");
        });
        pills_box.append(&edit_btn);
        body.append(&header_box);

        let fans_flow = gtk4::FlowBox::new();
        fans_flow.set_selection_mode(gtk4::SelectionMode::None);
        fans_flow.set_homogeneous(true);
        fans_flow.set_min_children_per_line(1);
        fans_flow.set_max_children_per_line(2);
        fans_flow.set_column_spacing(14);
        fans_flow.set_row_spacing(14);

        let (cpu_panel, cpu_fan) = FanCard::new("CPU fan", "primary");
        let (gpu_panel, gpu_fan) = FanCard::new("GPU fan", "gold");
        fans_flow.insert(&cpu_panel, -1);
        if let Some(c) = cpu_panel.parent() {
            c.set_focusable(false);
        }
        fans_flow.insert(&gpu_panel, -1);
        if let Some(c) = gpu_panel.parent() {
            c.set_focusable(false);
        }
        body.append(&fans_flow);

        let missing_note = monitor_note("");
        missing_note.set_visible(false);
        body.append(&missing_note);

        let temp_unit = load_prefs().temp_unit;

        // Temperatures 4-series panel + All sensors grid (CVD-safe Bordeaux/Brass/Teal/Muted)
        let temp_legend = legend_widget(&[
            ("CPU package", "primary", Some(&[])),
            ("GPU", "gold", Some(&[6.0, 3.0])),
            ("NVMe", "teal", Some(&[2.0, 3.0])),
            ("Memory", "muted", Some(&[8.0, 3.0, 2.0, 3.0])),
        ]);
        let (temp_panel, _) = monitor_panel("Temperatures", None, None);
        let temp_chart = Chart::new(
            ChartConfig {
                window_s: WINDOW_S,
                sample_interval_s: 0.5,
                y_fixed: Some((20.0, 100.0)),
                y_floor: Some(0.0),
                min_span: 20.0,
                unit_suffix: "°C".into(),
                monitor: true,
                scale_kind: if temp_unit == "F" {
                    AxisScaleKind::FahrenheitFromCelsius
                } else {
                    AxisScaleKind::Decimal
                },
                ..ChartConfig::default()
            },
            vec![
                ChartSeriesSpec::new("CPU", "primary", false, false),
                ChartSeriesSpec::new("GPU", "gold", false, true).with_pattern(vec![6.0, 3.0]),
                ChartSeriesSpec::new("NVMe", "teal", false, true).with_pattern(vec![2.0, 3.0]),
                ChartSeriesSpec::new("Memory", "muted", false, true)
                    .with_pattern(vec![8.0, 3.0, 2.0, 3.0]),
            ],
            420,
            170,
        );
        Self::apply_temp_chart_formatter(&temp_chart, &temp_unit);
        temp_panel.append(&temp_legend);
        temp_panel.append(temp_chart.widget());
        let (temp_range_strip, temp_range_vals) =
            stat_strip(&[("CPU 2-min range", "–"), ("GPU 2-min range", "–")], 2, 2);
        temp_panel.append(&temp_range_strip);
        temp_panel.append(&monitor_note(
            "The dGPU temperature is only read while it is awake. The fans are set by the firmware from its curve; edit the curves in Fan curves.",
        ));
        body.append(&temp_panel);

        // Uncapped All sensors panel grouped by subsystem with inline thermal bars
        let (sensors_panel, _) = monitor_panel("All sensors", None, None);
        let sensors_stack = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
        let mut sensor_groups = HashMap::with_capacity(4);
        for grp in SensorGroup::ALL {
            let cells = StatCells::new(grp.title(), 1, 4);
            sensors_stack.append(&cells.section);
            sensor_groups.insert(grp, cells);
        }
        sensors_panel.append(&sensors_stack);
        body.append(&sensors_panel);

        let mut page = Self {
            root: monitor_scroll_page(&body),
            ctx,
            header_box,
            pills_box,
            sub_lbl,
            fans_flow,
            cpu_fan,
            gpu_fan,
            missing_note,
            temp_chart,
            temp_range_vals,
            sensor_groups,
            sensors_known: HashMap::new(),
            session_peak_cpu: 0.0,
            session_peak_gpu: 0.0,
            temp_unit,
            last_snap: None,
            dgpu_name: None,
        };
        page.sync_charts_and_peaks();
        page
    }

    fn apply_temp_chart_formatter(chart: &Chart, unit: &str) {
        let u = unit.to_string();
        chart.set_scale_kind(if u == "F" {
            AxisScaleKind::FahrenheitFromCelsius
        } else {
            AxisScaleKind::Decimal
        });
        chart.set_formatter(move |v| {
            let conv = temp_value(v, &u);
            let sym = if u == "F" { "°F" } else { "°C" };
            format!("{conv:.0}{sym}")
        });
    }

    fn sync_charts_and_peaks(&mut self) -> (Option<f64>, Option<f64>) {
        let store_arc = self.ctx.hub.telemetry_store();
        let mut cpu_win_peak = None;
        let mut gpu_win_peak = None;
        if let Ok(store) = store_arc.lock() {
            let now = store.latest_mono_t;
            let min_t = (now > 0.0).then_some((now - WINDOW_S).max(0.0));
            if let Some((_, max_w)) = ring_min_max(&store.fan_cpu, None) {
                self.session_peak_cpu = self.session_peak_cpu.max(max_w);
            }
            if let Some((_, max_w)) = ring_min_max(&store.fan_gpu, None) {
                self.session_peak_gpu = self.session_peak_gpu.max(max_w);
            }
            cpu_win_peak = ring_min_max(&store.fan_cpu, min_t).map(|(_, hi)| hi);
            gpu_win_peak = ring_min_max(&store.fan_gpu, min_t).map(|(_, hi)| hi);

            self.cpu_fan.chart.sync_from_rings(&[&store.fan_cpu]);
            self.gpu_fan.chart.sync_from_rings(&[&store.fan_gpu]);
            self.temp_chart.sync_from_rings(&[
                &store.temp_cpu,
                &store.temp_gpu,
                &store.temp_ssd,
                &store.temp_mem,
            ]);
            let cpu_t_txt =
                fmt_temp_range_summary(store.temp_cpu.stats_since(min_t), &self.temp_unit);
            let gpu_t_txt =
                fmt_temp_range_summary(store.temp_gpu.stats_since(min_t), &self.temp_unit);
            if self.temp_range_vals.len() >= 2 {
                if self.temp_range_vals[0].text() != cpu_t_txt {
                    self.temp_range_vals[0].set_text(&cpu_t_txt);
                }
                if self.temp_range_vals[1].text() != gpu_t_txt {
                    self.temp_range_vals[1].set_text(&gpu_t_txt);
                }
            }
        }
        (cpu_win_peak, gpu_win_peak)
    }

    fn apply_snapshot(
        &mut self,
        snap: &TelemetrySnapshot,
        cpu_win_peak: Option<f64>,
        gpu_win_peak: Option<f64>,
    ) {
        let cpu_rpm = snap
            .fans
            .cpu_fan_rpm
            .or_else(|| snap.fans.rpms.get("cpu_fan").copied())
            .or_else(|| snap.fans.rpms.values().next().copied());
        let gpu_rpm = snap
            .fans
            .gpu_fan_rpm
            .or_else(|| snap.fans.rpms.get("gpu_fan").copied())
            .or_else(|| snap.fans.rpms.values().nth(1).copied());

        if let Some(r) = cpu_rpm {
            self.session_peak_cpu = self.session_peak_cpu.max(f64::from(r));
        }
        if let Some(r) = gpu_rpm {
            self.session_peak_gpu = self.session_peak_gpu.max(f64::from(r));
        }

        // Update CPU fan card
        self.cpu_fan
            .val_lbl
            .set_text(&cpu_rpm.map(|r| r.to_string()).unwrap_or_else(|| "–".into()));
        let cpu_t = snap.fans.cpu_temp_c.or(snap.cpu.temp_c);
        self.cpu_fan
            .temp_lbl
            .set_text(&fmt_temp(cpu_t, &self.temp_unit));
        let cpu_peak_2m = cpu_win_peak.map(|v| v.round().max(0.0) as u32);
        self.cpu_fan
            .peak_2m_val
            .set_text(&fmt_rpm(cpu_peak_2m.or(cpu_rpm)));
        let cpu_sess =
            (self.session_peak_cpu > 0.0).then_some(self.session_peak_cpu.round().max(0.0) as u32);
        self.cpu_fan
            .peak_sess_val
            .set_text(&fmt_rpm(cpu_sess.or(cpu_rpm)));

        // Update GPU fan card
        self.gpu_fan
            .val_lbl
            .set_text(&gpu_rpm.map(|r| r.to_string()).unwrap_or_else(|| "–".into()));
        let dgpu_t = snap.fans.dgpu_temp_c.or(snap.dgpu.temp_c);
        let gpu_fallback_lbl =
            if !snap.dgpu.present || snap.dgpu.state_label.as_deref() == Some("lost") {
                "Unavailable"
            } else {
                "Sleeping"
            };
        if let Some(t) = dgpu_t {
            self.gpu_fan.temp_lbl.remove_css_class("hero-temp-status");
            self.gpu_fan.temp_lbl.add_css_class("hero-kpi-secondary");
            self.gpu_fan
                .temp_lbl
                .set_text(&fmt_temp(Some(t), &self.temp_unit));
        } else {
            self.gpu_fan.temp_lbl.remove_css_class("hero-kpi-secondary");
            self.gpu_fan.temp_lbl.add_css_class("hero-temp-status");
            self.gpu_fan.temp_lbl.set_text(gpu_fallback_lbl);
        }
        let dgpu_t_txt = match dgpu_t {
            Some(t) => fmt_temp(Some(t), &self.temp_unit),
            None => gpu_fallback_lbl.into(),
        };
        let gpu_peak_2m = gpu_win_peak.map(|v| v.round().max(0.0) as u32);
        self.gpu_fan
            .peak_2m_val
            .set_text(&fmt_rpm(gpu_peak_2m.or(gpu_rpm)));
        let gpu_sess =
            (self.session_peak_gpu > 0.0).then_some(self.session_peak_gpu.round().max(0.0) as u32);
        self.gpu_fan
            .peak_sess_val
            .set_text(&fmt_rpm(gpu_sess.or(gpu_rpm)));

        // Missing-fan explanatory note
        let mut missing = Vec::new();
        if cpu_rpm.is_none() {
            missing.push("CPU");
        }
        if gpu_rpm.is_none() {
            missing.push("GPU");
        }
        if missing.is_empty() {
            self.missing_note.set_visible(false);
        } else {
            let plural = if missing.len() == 1 { "" } else { "s" };
            self.missing_note.set_text(&format!(
                "No sensor for: {} fan{plural}.",
                missing.join(", ")
            ));
            self.missing_note.set_visible(true);
        }

        // Uncapped All sensors grid grouped by subsystem, updated in-place
        let mut entries: Vec<(SensorGroup, String, String, String, Option<f64>)> = Vec::new();
        entries.push((
            SensorGroup::Cpu,
            "__cpu_pkg".into(),
            "CPU package".into(),
            fmt_temp(cpu_t, &self.temp_unit),
            cpu_t,
        ));
        let dgpu_title = gpu_vendor_title(
            snap.dgpu.name.as_deref().or(self.dgpu_name.as_deref()),
            "dGPU",
        );
        entries.push((
            SensorGroup::Gpu,
            "__dgpu".into(),
            dgpu_title,
            dgpu_t_txt,
            dgpu_t,
        ));
        let mut label_counts: HashMap<&str, usize> = HashMap::new();
        for tr in &snap.fans.readings {
            *label_counts.entry(tr.label.as_str()).or_insert(0) += 1;
        }
        for tr in &snap.fans.readings {
            let key = format!("{}::{}", tr.source, tr.label);
            let dup = label_counts.get(tr.label.as_str()).copied().unwrap_or(0) > 1;
            let cap = if !dup || tr.source.is_empty() {
                tr.label.clone()
            } else {
                format!("{} ({})", tr.label, tr.source)
            };
            let grp = classify_sensor_group(&key, &tr.label, &tr.source);
            entries.push((
                grp,
                key,
                cap,
                fmt_temp(Some(tr.temp_c), &self.temp_unit),
                Some(tr.temp_c),
            ));
        }

        let active_keys: BTreeSet<String> =
            entries.iter().map(|(_, k, _, _, _)| k.clone()).collect();
        for (old_key, old_grp) in &self.sensors_known {
            if !active_keys.contains(old_key) {
                if let Some(grid) = self.sensor_groups.get(old_grp) {
                    grid.show(old_key, false);
                }
            }
        }
        let mut group_has_any: HashMap<SensorGroup, bool> = HashMap::new();
        for (grp, key, cap, val, temp_c) in &entries {
            if !self.sensors_known.contains_key(key) {
                self.sensors_known.insert(key.clone(), *grp);
                if let Some(grid) = self.sensor_groups.get_mut(grp) {
                    grid.add(key, cap, None);
                }
            }
            if let Some(grid) = self.sensor_groups.get(grp) {
                grid.show(key, true);
                grid.set_temp(key, val, *temp_c);
            }
            group_has_any.insert(*grp, true);
        }
        for grp in SensorGroup::ALL {
            if let Some(grid) = self.sensor_groups.get_mut(&grp) {
                grid.set_section_visible(group_has_any.get(&grp).copied().unwrap_or(false));
            }
        }

        let n_fans = snap
            .fans
            .rpms
            .len()
            .max(usize::from(cpu_rpm.is_some()) + usize::from(gpu_rpm.is_some()));
        let n_sensors = entries.len();
        self.sub_lbl.set_text(&format!(
            "{n_fans} fan{} · {n_sensors} temperature sensor{}",
            if n_fans == 1 { "" } else { "s" },
            if n_sensors == 1 { "" } else { "s" }
        ));
    }
}

impl PageWidget for FanMonPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        let (c_pk, g_pk) = self.sync_charts_and_peaks();
        if let Some(snap) = self
            .last_snap
            .clone()
            .or_else(|| self.ctx.hub.latest_telemetry())
        {
            self.apply_snapshot(&snap, c_pk, g_pk);
            self.last_snap = Some(snap);
        }
    }

    fn on_static_info(&mut self, info: &StaticSystemInfo) {
        self.dgpu_name = info.dgpu_name.clone();
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        if self.temp_unit != temp_unit {
            self.temp_unit = temp_unit.to_string();
            Self::apply_temp_chart_formatter(&self.temp_chart, &self.temp_unit);
        }
        self.last_snap = Some(snap.clone());
        let (c_pk, g_pk) = self.sync_charts_and_peaks();
        self.apply_snapshot(snap, c_pk, g_pk);
    }

    fn on_temp_unit_changed(&mut self, unit: &str) {
        self.temp_unit = unit.to_string();
        Self::apply_temp_chart_formatter(&self.temp_chart, &self.temp_unit);
        if let Some(snap) = self.last_snap.clone() {
            let (c_pk, g_pk) = self.sync_charts_and_peaks();
            self.apply_snapshot(&snap, c_pk, g_pk);
        }
    }

    fn on_breakpoint(&mut self, level: u8) {
        let stacked = level >= 2;
        self.header_box.set_orientation(if stacked {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.pills_box.set_halign(if stacked {
            gtk4::Align::Start
        } else {
            gtk4::Align::End
        });
        for card in [&self.cpu_fan, &self.gpu_fan] {
            card.pair_row.set_orientation(if stacked {
                gtk4::Orientation::Vertical
            } else {
                gtk4::Orientation::Horizontal
            });
            card.pair_row.set_spacing(if stacked { 4 } else { 12 });
            card.temp_lbl.set_xalign(if stacked { 0.0 } else { 1.0 });
        }
        self.fans_flow
            .set_max_children_per_line(if stacked { 1 } else { 2 });
        let sensor_cols = if stacked { 2 } else { 4 };
        for grid in self.sensor_groups.values() {
            grid.set_max_columns(sensor_cols);
        }
    }

    fn save_state(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({
            "session_peak": {
                "cpu": self.session_peak_cpu,
                "gpu": self.session_peak_gpu,
            }
        }))
    }

    fn restore_state(&mut self, state: serde_json::Value) {
        if let Some(peaks) = state.get("session_peak").and_then(|v| v.as_object()) {
            if let Some(c) = peaks.get("cpu").and_then(|v| v.as_f64()) {
                if c.is_finite() && c >= 0.0 {
                    self.session_peak_cpu = self.session_peak_cpu.max(c);
                }
            }
            if let Some(g) = peaks.get("gpu").and_then(|v| v.as_f64()) {
                if g.is_finite() && g >= 0.0 {
                    self.session_peak_gpu = self.session_peak_gpu.max(g);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_sensor_group_routes_subsystems() {
        assert_eq!(
            classify_sensor_group("__cpu_pkg", "CPU package", ""),
            SensorGroup::Cpu
        );
        assert_eq!(
            classify_sensor_group("coretemp::Core 0", "Core 0", "coretemp"),
            SensorGroup::Cpu
        );
        assert_eq!(
            classify_sensor_group("__dgpu", "GeForce RTX 5050", ""),
            SensorGroup::Gpu
        );
        assert_eq!(
            classify_sensor_group("i915::edge", "edge", "i915"),
            SensorGroup::Gpu
        );
        assert_eq!(
            classify_sensor_group("nvme::Composite", "Composite", "nvme"),
            SensorGroup::Storage
        );
        assert_eq!(
            classify_sensor_group("spd5118::DIMM", "DIMM", "spd5118"),
            SensorGroup::MemoryBoard
        );
    }
}
