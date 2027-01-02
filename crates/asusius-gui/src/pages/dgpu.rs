// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Discrete GPU monitor page: D3cold-safe state banner, 120 s synced charts,
//! hardware stat grid, named GPU processes table, and wake culprit scanner.

use std::collections::HashMap;
use std::fs;
use std::rc::Rc;

use asusius_core::models::GpuMode;
use asusius_sys::nvml::DGPU_IDLE_BACKOFF_S;
use asusius_sys::sampler::{DgpuSample, StaticSystemInfo, TelemetrySnapshot};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::chartmath::AxisScaleKind;
use crate::charts::{legend_widget, Chart, ChartConfig, ChartRefLine, ChartSeriesSpec, Meter};
use crate::pages::{
    action_button, clear_pref_group_rows, confirm_dialog, esc, hero_header, hero_kpi_strip,
    monitor_note, monitor_panel, monitor_scroll_page, pill_label, set_pill_tone, stat_cell,
    stat_strip, PageContext,
};
use crate::prefs::load_prefs;
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::{
    classify_dgpu_culprits, fmt_bytes, fmt_duration, fmt_percent, fmt_rpm, fmt_temp,
    fmt_temp_range_summary, fmt_watts, gpu_vendor_title, temp_value,
};

const DGPU_LOST_TEXT: &str = "GPU unavailable: the NVIDIA driver lost the GPU (runtime power error). A restart usually recovers it.";
const LINK_TIP: &str =
    "Negotiated PCIe link, current vs maximum (read from sysfs only while awake)";

struct StatCells {
    flow: gtk4::FlowBox,
    cells: HashMap<&'static str, (gtk4::Box, gtk4::Label)>,
}

impl StatCells {
    fn new(specs: &[(&'static str, &'static str, Option<&'static str>)]) -> Self {
        let flow = gtk4::FlowBox::new();
        flow.set_selection_mode(gtk4::SelectionMode::None);
        flow.set_homogeneous(true);
        flow.set_min_children_per_line(2);
        flow.set_max_children_per_line(4);
        flow.set_column_spacing(10);
        flow.set_row_spacing(10);

        let mut cells = HashMap::with_capacity(specs.len());
        for &(key, caption, tooltip) in specs {
            let (bx, val) = stat_cell(caption, "–", tooltip);
            flow.insert(&bx, -1);
            if let Some(child) = bx.parent() {
                child.set_focusable(false);
                cells.insert(key, (bx, val));
            }
        }
        Self { flow, cells }
    }

    fn set(&self, key: &str, text: &str) {
        if let Some((_, lbl)) = self.cells.get(key) {
            if lbl.text() != text {
                lbl.set_text(text);
            }
        }
    }

    fn set_with_tooltip(&self, key: &str, text: &str, tooltip: Option<&str>) {
        if let Some((bx, lbl)) = self.cells.get(key) {
            if lbl.text() != text {
                lbl.set_text(text);
            }
            bx.set_tooltip_text(tooltip);
        }
    }

    fn set_max_columns(&self, cols: u32) {
        self.flow.set_max_children_per_line(cols.max(1));
    }
}

#[derive(Clone, PartialEq)]
struct GpuProcRow {
    pid: u32,
    name: String,
    kind: String,
    vram_bytes: Option<u64>,
    vram_txt: String,
    sm_pct: Option<f64>,
}

struct ProcTable {
    root: gtk4::Box,
    empty: gtk4::Label,
    pid_labels: Vec<gtk4::Label>,
    last_key: Option<(Option<u64>, Vec<GpuProcRow>)>,
    show_pid: bool,
}

impl ProcTable {
    fn new() -> Self {
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.add_css_class("gpu-procs");
        let empty = monitor_note("No processes reported.");
        root.append(&empty);
        Self {
            root,
            empty,
            pid_labels: Vec::new(),
            last_key: None,
            show_pid: true,
        }
    }

    fn set_show_pid(&mut self, show: bool) {
        self.show_pid = show;
        for lbl in &self.pid_labels {
            lbl.set_visible(show);
        }
    }

    fn set_rows(&mut self, rows: Vec<GpuProcRow>, vram_total_bytes: Option<u64>) {
        let next_key = (vram_total_bytes, rows.clone());
        if self.last_key.as_ref() == Some(&next_key) {
            return;
        }
        self.last_key = Some(next_key);
        self.pid_labels.clear();
        while let Some(child) = self.root.first_child() {
            self.root.remove(&child);
        }
        if rows.is_empty() {
            self.root.append(&self.empty);
            return;
        }

        let show_sm = rows.iter().any(|r| r.sm_pct.is_some());
        let max_row_vram = rows.iter().filter_map(|r| r.vram_bytes).max().unwrap_or(0);
        let denom = vram_total_bytes
            .filter(|&v| v > 0)
            .unwrap_or(max_row_vram.max(1));

        let head = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        head.add_css_class("gpu-procs-head");
        let h_proc = make_cell_label("Process", &["stat-caption"], 0.0, None, true, true);
        let h_pid = make_cell_label("PID", &["stat-caption"], 1.0, Some(6), false, false);
        let h_type = make_cell_label("Type", &["stat-caption"], 1.0, Some(5), false, false);
        let h_vram = make_cell_label("VRAM", &["stat-caption"], 1.0, Some(9), false, false);
        self.pid_labels.push(h_pid.clone());
        head.append(&h_proc);
        head.append(&h_pid);
        head.append(&h_type);
        head.append(&h_vram);
        if show_sm {
            let h_sm = make_cell_label("SM%", &["stat-caption"], 1.0, Some(6), false, false);
            head.append(&h_sm);
        }
        self.root.append(&head);

        for pr in rows {
            let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
            row.add_css_class("gpu-procs-row");
            let c_name = make_cell_label(&pr.name, &[], 0.0, None, true, true);
            let c_pid = make_cell_label(
                &pr.pid.to_string(),
                &["dim-label", "numeric"],
                1.0,
                Some(6),
                false,
                false,
            );
            let c_kind = make_cell_label(&pr.kind, &["numeric"], 1.0, Some(5), false, false);
            let meter = Meter::new(64, 5);
            meter.widget().set_valign(gtk4::Align::Center);
            let frac = pr
                .vram_bytes
                .map(|b| (b as f64 / denom as f64).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            meter.set_fraction(frac, frac >= 0.75);
            let c_vram = make_cell_label(&pr.vram_txt, &["numeric"], 1.0, Some(9), false, false);
            self.pid_labels.push(c_pid.clone());
            row.append(&c_name);
            row.append(&c_pid);
            row.append(&c_kind);
            row.append(meter.widget());
            row.append(&c_vram);
            if show_sm {
                let sm_txt = pr
                    .sm_pct
                    .map(|v| format!("{v:.0}%"))
                    .unwrap_or_else(|| "–".into());
                let c_sm = make_cell_label(&sm_txt, &["numeric"], 1.0, Some(6), false, false);
                row.append(&c_sm);
            }
            self.root.append(&row);
        }
        self.set_show_pid(self.show_pid);
    }
}

fn make_cell_label(
    text: &str,
    classes: &[&str],
    xalign: f32,
    width_chars: Option<i32>,
    hexpand: bool,
    wrap: bool,
) -> gtk4::Label {
    let lbl = gtk4::Label::new(Some(text));
    for cls in classes {
        lbl.add_css_class(cls);
    }
    lbl.set_xalign(xalign);
    lbl.set_hexpand(hexpand);
    if let Some(wc) = width_chars {
        lbl.set_width_chars(wc);
    }
    if wrap {
        lbl.set_wrap(true);
        lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    }
    lbl
}

fn read_proc_comm(pid: u32) -> String {
    fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("pid {pid}"))
}

fn format_pcie_link(d: &DgpuSample) -> String {
    let cur = match (d.pcie_gen, d.pcie_width) {
        (Some(g), Some(w)) => Some(format!("Gen{g} ×{w}")),
        (Some(g), None) => Some(format!("Gen{g}")),
        (None, Some(w)) => Some(format!("×{w}")),
        (None, None) => None,
    };
    let max = match (d.pcie_max_gen, d.pcie_max_width) {
        (Some(g), Some(w)) => Some(format!("Gen{g} ×{w}")),
        (Some(g), None) => Some(format!("Gen{g}")),
        (None, Some(w)) => Some(format!("×{w}")),
        (None, None) => None,
    };
    match (cur, max) {
        (Some(c), Some(m)) => format!("{c} (max {m})"),
        (Some(c), None) => c,
        (None, Some(m)) => format!("(max {m})"),
        (None, None) => "–".into(),
    }
}

fn format_source(src: Option<&str>) -> &'static str {
    match src {
        Some("nvml") => "NVML via asusiusd IPC",
        Some("nvidia-smi") => "nvidia-smi",
        Some("fake") => "fake",
        Some("idle-released") => "NVML via asusiusd IPC",
        Some("cached") => "cached",
        _ => "–",
    }
}

fn monitor_chart_cfg(
    y_fixed: Option<(f64, f64)>,
    y_floor: Option<f64>,
    min_span: f64,
    unit_suffix: &str,
    dense_grid: bool,
) -> ChartConfig {
    ChartConfig {
        window_s: 120.0,
        sample_interval_s: 0.5,
        y_fixed,
        y_floor,
        min_span,
        unit_suffix: unit_suffix.to_string(),
        dense_grid,
        monitor: true,
        ..ChartConfig::default()
    }
}

pub struct DgpuPage {
    root: gtk4::ScrolledWindow,
    ctx: PageContext,
    header_box: gtk4::Box,
    pills_box: gtk4::Box,
    title_lbl: gtk4::Label,
    sub_lbl: gtk4::Label,
    state_pill: gtk4::Label,
    banner_lbl: gtk4::Label,
    sleeping_box: gtk4::Box,
    awake_box: gtk4::Box,
    sleep_title_lbl: gtk4::Label,
    sleep_mode_row: adw::ActionRow,
    sleep_last_row: adw::ActionRow,
    sleep_act_row: adw::ActionRow,
    sleep_pci_row: adw::ActionRow,
    sleep_rt_row: adw::ActionRow,
    sleep_drv_row: adw::ActionRow,
    sleep_src_row: adw::ActionRow,
    top_strip_vals: Vec<gtk4::Label>,
    util_chart: Chart,
    vram_chart: Chart,
    gr_clock_chart: Chart,
    mem_clock_chart: Chart,
    temp_chart: Chart,
    power_chart: Chart,
    therm_range_vals: Vec<gtk4::Label>,
    video_panel: gtk4::Box,
    video_chart: Chart,
    stats: StatCells,
    procs: ProcTable,
    culprits_grp: adw::PreferencesGroup,
    culprit_rows: Vec<gtk4::Widget>,
    temp_unit: String,
    last_snap: Option<TelemetrySnapshot>,
    last_active_dgpu: Option<DgpuSample>,
    last_active_ts: Option<f64>,
    idle_released_since: Option<f64>,
    static_name: Option<String>,
    static_driver: Option<String>,
    static_pci: Option<String>,
    static_vram_total: Option<u64>,
    static_max_gr: Option<u32>,
    video_seen: bool,
}

impl DgpuPage {
    pub fn new(ctx: PageContext) -> Self {
        let body = gtk4::Box::new(gtk4::Orientation::Vertical, 16);

        let (header_box, title_lbl, sub_lbl, pills_box) =
            hero_header(&gpu_vendor_title(None, "NVIDIA graphics"), "");
        let state_pill = pill_label("Unknown", "dim");
        pills_box.append(&state_pill);
        body.append(&header_box);

        let banner_lbl = monitor_note("");
        banner_lbl.add_css_class("monitor-callout");
        banner_lbl.set_visible(false);
        body.append(&banner_lbl);

        // Calm sleeping view (no empty charts or dashed placeholder cells)
        let sleeping_box = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
        sleeping_box.set_visible(false);

        let sleep_card = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
        sleep_card.add_css_class("tile");
        sleep_card.add_css_class("monitor-panel");
        let sleep_ico = gtk4::Image::from_icon_name("weather-clear-night-symbolic");
        sleep_ico.set_pixel_size(32);
        sleep_ico.set_valign(gtk4::Align::Start);
        sleep_card.append(&sleep_ico);
        let sleep_txt = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        sleep_txt.set_hexpand(true);
        let sleep_title_lbl = gtk4::Label::new(Some("NVIDIA graphics · Sleeping"));
        sleep_title_lbl.add_css_class("panel-title");
        sleep_title_lbl.set_xalign(0.0);
        sleep_title_lbl.set_wrap(true);
        let sleep_sub = monitor_note(
            "Powered down (D3cold) to save battery. Sensors are not polled while asleep so the GPU stays off.",
        );
        sleep_txt.append(&sleep_title_lbl);
        sleep_txt.append(&sleep_sub);
        sleep_card.append(&sleep_txt);
        sleeping_box.append(&sleep_card);

        let sleep_grp = adw::PreferencesGroup::new();
        let sleep_mode_row = adw::ActionRow::new();
        sleep_mode_row.set_title("Graphics mode");
        sleep_mode_row.set_subtitle("Checking graphics mode…");
        let sleep_mode_btn = action_button("GPU mode…", "flat", None);
        let nav_mode = Rc::clone(&ctx.navigate);
        sleep_mode_btn.connect_clicked(move |_| nav_mode("gpu"));
        sleep_mode_row.add_suffix(&sleep_mode_btn);
        sleep_grp.add(&sleep_mode_row);

        let sleep_last_row = adw::ActionRow::new();
        sleep_last_row.set_title("Last active");
        sleep_last_row.set_subtitle("Not woken since Asusius opened");
        sleep_grp.add(&sleep_last_row);

        let sleep_act_row = adw::ActionRow::new();
        sleep_act_row.set_title("GPU activity");
        sleep_act_row.set_subtitle("No processes inspected yet");
        sleep_act_row.set_subtitle_lines(0);
        let sleep_scan_btn =
            action_button("Find GPU users", "pill-button", Some("edit-find-symbolic"));
        let hub_sleep_scan = Rc::clone(&ctx.hub);
        sleep_scan_btn.connect_clicked(move |_| {
            hub_sleep_scan.send(GuiCommand::FetchDgpuCulprits);
        });
        sleep_act_row.add_suffix(&sleep_scan_btn);
        sleep_grp.add(&sleep_act_row);
        sleeping_box.append(&sleep_grp);

        let sleep_det_grp = adw::PreferencesGroup::new();
        let sleep_det_exp = adw::ExpanderRow::new();
        sleep_det_exp.set_title("Technical details");
        sleep_det_exp.set_expanded(false);
        let make_sleep_detail = |title: &str| {
            let r = adw::ActionRow::new();
            r.set_title(title);
            r.set_subtitle("–");
            r.add_css_class("property");
            sleep_det_exp.add_row(&r);
            r
        };
        let sleep_pci_row = make_sleep_detail("PCI address");
        let sleep_rt_row = make_sleep_detail("Runtime power state");
        let sleep_drv_row = make_sleep_detail("Driver");
        let sleep_src_row = make_sleep_detail("Telemetry source");
        sleep_det_grp.add(&sleep_det_exp);
        sleeping_box.append(&sleep_det_grp);
        body.append(&sleeping_box);

        // Awake telemetry view
        let awake_box = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
        body.append(&awake_box);

        let (top_strip, top_strip_vals) = hero_kpi_strip(
            &[
                ("Utilisation", "–"),
                ("VRAM", "–"),
                ("Temperature", "–"),
                ("Power", "–"),
            ],
            2,
            4,
        );

        // Utilisation % panel
        let util_legend = legend_widget(&[("GPU", "primary", None)]);
        let (util_panel, _) = monitor_panel("Utilisation", None, Some(util_legend.upcast_ref()));
        util_panel.append(&top_strip);
        let util_chart = Chart::new(
            monitor_chart_cfg(Some((0.0, 100.0)), Some(0.0), 10.0, "%", false),
            vec![ChartSeriesSpec::new("GPU", "primary", true, false)],
            420,
            170,
        );
        util_panel.append(util_chart.widget());

        let stats = StatCells::new(&[
            ("state", "State", None),
            ("runtime", "Runtime PM", None),
            ("link", "PCIe link", Some(LINK_TIP)),
            ("driver", "Driver", None),
            (
                "pstate",
                "Performance state",
                Some("P0 fastest … P8/P12 idle"),
            ),
            ("temp", "Temperature", None),
            (
                "power",
                "Power",
                Some("Current draw and sustained power limit"),
            ),
            ("fan", "GPU fan", None),
            (
                "clocks",
                "Clocks",
                Some("Core clock (max boost) · Memory clock"),
            ),
            ("source", "Telemetry source", None),
            ("util", "GPU busy", None),
            ("vram", "VRAM used", None),
        ]);
        awake_box.append(&util_panel);

        // Conditional Video Encode / Decode panel
        let video_legend = legend_widget(&[("Encode", "primary", None), ("Decode", "gold", None)]);
        let (video_panel, _) = monitor_panel(
            "Video Encode / Decode",
            None,
            Some(video_legend.upcast_ref()),
        );
        let video_chart = Chart::new(
            monitor_chart_cfg(Some((0.0, 100.0)), Some(0.0), 10.0, "%", false),
            vec![
                ChartSeriesSpec::new("Encode", "primary", false, false),
                ChartSeriesSpec::new("Decode", "gold", false, false),
            ],
            420,
            110,
        );
        video_panel.append(video_chart.widget());
        video_panel.set_visible(false);
        awake_box.append(&video_panel);

        // VRAM usage % panel
        let vram_legend = legend_widget(&[("VRAM usage", "slate", None)]);
        let (vram_panel, _) = monitor_panel("VRAM usage", None, Some(vram_legend.upcast_ref()));
        let vram_chart = Chart::new(
            monitor_chart_cfg(Some((0.0, 100.0)), Some(0.0), 10.0, "%", true),
            vec![ChartSeriesSpec::new("VRAM", "slate", true, false)],
            420,
            125,
        );
        vram_panel.append(vram_chart.widget());
        awake_box.append(&vram_panel);

        let temp_unit = load_prefs().temp_unit;

        // Split Clocks panel (Graphics vs Memory on independent scales)
        let (clocks_panel, _) = monitor_panel("Clocks", None, None);
        clocks_panel.append(&legend_widget(&[("Graphics MHz", "primary", Some(&[]))]));
        let gr_clock_chart = Chart::new(
            monitor_chart_cfg(None, Some(0.0), 1000.0, " MHz", false),
            vec![ChartSeriesSpec::new("Graphics", "primary", true, false)],
            420,
            96,
        );
        clocks_panel.append(gr_clock_chart.widget());
        clocks_panel.append(&legend_widget(&[("Memory MHz", "gold", Some(&[]))]));
        let mem_clock_chart = Chart::new(
            monitor_chart_cfg(None, Some(0.0), 1000.0, " MHz", false),
            vec![ChartSeriesSpec::new("Memory", "gold", true, false)],
            420,
            96,
        );
        clocks_panel.append(mem_clock_chart.widget());
        Chart::link_hover(&gr_clock_chart, &mem_clock_chart);
        awake_box.append(&clocks_panel);

        // Split Temperature & Power panel (independent units & scales, °F-aware)
        let (therm_panel, _) = monitor_panel("Temperature & Power", None, None);
        therm_panel.append(&legend_widget(&[("Temperature", "rose", Some(&[]))]));
        let mut temp_cfg = monitor_chart_cfg(Some((20.0, 100.0)), Some(0.0), 20.0, "°", false);
        temp_cfg.scale_kind = if temp_unit == "F" {
            AxisScaleKind::FahrenheitFromCelsius
        } else {
            AxisScaleKind::Decimal
        };
        let temp_chart = Chart::new(
            temp_cfg,
            vec![ChartSeriesSpec::new("Temp", "rose", true, false)],
            420,
            105,
        );
        Self::apply_temp_formatter(&temp_chart, &temp_unit);
        therm_panel.append(temp_chart.widget());
        therm_panel.append(&legend_widget(&[("Power (W)", "gold", Some(&[]))]));
        let power_chart = Chart::new(
            monitor_chart_cfg(None, Some(0.0), 25.0, " W", false),
            vec![ChartSeriesSpec::new("Power", "gold", true, false)],
            420,
            105,
        );
        power_chart.set_formatter(|v| {
            if (v - v.round()).abs() < 0.05 {
                format!("{v:.0} W")
            } else {
                format!("{v:.1} W")
            }
        });
        therm_panel.append(power_chart.widget());
        Chart::link_hover(&temp_chart, &power_chart);
        let (therm_range_strip, therm_range_vals) = stat_strip(
            &[("2-min temp range", "–"), ("2-min power range", "–")],
            2,
            2,
        );
        therm_panel.append(&therm_range_strip);
        awake_box.append(&therm_panel);

        // Processes panel
        let (procs_panel, _) = monitor_panel("Processes using the dGPU", None, None);
        let procs = ProcTable::new();
        procs_panel.append(&procs.root);
        procs_panel.append(&monitor_note(
            "A process listed here with a few MiB (often the compositor) holds a context on the GPU; that alone can keep it from sleeping.",
        ));
        awake_box.append(&procs_panel);

        // Wake culprits / GPU users panel
        let scan_btn = action_button("Find GPU users", "pill-button", Some("edit-find-symbolic"));
        scan_btn.set_tooltip_text(Some(
            "Inspect /dev/nvidia* open file descriptors without waking a suspended card",
        ));
        let hub_scan = Rc::clone(&ctx.hub);
        scan_btn.connect_clicked(move |_| {
            hub_scan.send(GuiCommand::FetchDgpuCulprits);
        });
        let (culprits_panel, _) = monitor_panel("GPU users", None, Some(scan_btn.upcast_ref()));
        let culprits_grp = adw::PreferencesGroup::new();
        let init_row = adw::ActionRow::new();
        init_row.set_title(&esc("No GPU user scan run yet"));
        init_row.set_subtitle(&esc(
            "Click Find GPU users to inspect /dev/nvidia* without waking a suspended card.",
        ));
        let init_w: gtk4::Widget = init_row.upcast();
        culprits_grp.add(&init_w);
        culprits_panel.append(&culprits_grp);
        awake_box.append(&culprits_panel);

        // Collapsed Technical details disclosure when awake
        let awake_det_grp = adw::PreferencesGroup::new();
        let awake_det_exp = adw::ExpanderRow::new();
        awake_det_exp.set_title("Technical details");
        awake_det_exp.set_expanded(false);
        let stats_wrap = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        stats_wrap.set_margin_top(10);
        stats_wrap.set_margin_bottom(10);
        stats_wrap.set_margin_start(12);
        stats_wrap.set_margin_end(12);
        stats_wrap.append(&stats.flow);
        let stats_row = adw::PreferencesRow::new();
        stats_row.set_activatable(false);
        stats_row.set_child(Some(&stats_wrap));
        awake_det_exp.add_row(&stats_row);
        awake_det_grp.add(&awake_det_exp);
        awake_box.append(&awake_det_grp);

        let mut page = Self {
            root: monitor_scroll_page(&body),
            ctx,
            header_box,
            pills_box,
            title_lbl,
            sub_lbl,
            state_pill,
            banner_lbl,
            sleeping_box,
            awake_box,
            sleep_title_lbl,
            sleep_mode_row,
            sleep_last_row,
            sleep_act_row,
            sleep_pci_row,
            sleep_rt_row,
            sleep_drv_row,
            sleep_src_row,
            top_strip_vals,
            util_chart,
            vram_chart,
            gr_clock_chart,
            mem_clock_chart,
            temp_chart,
            power_chart,
            therm_range_vals,
            video_panel,
            video_chart,
            stats,
            procs,
            culprits_grp,
            culprit_rows: vec![init_w],
            temp_unit,
            last_snap: None,
            last_active_dgpu: None,
            last_active_ts: None,
            idle_released_since: None,
            static_name: None,
            static_driver: None,
            static_pci: None,
            static_vram_total: None,
            static_max_gr: None,
            video_seen: false,
        };
        page.sync_charts();
        page
    }

    fn apply_temp_formatter(chart: &Chart, unit: &str) {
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

    fn sync_charts(&mut self) {
        let store_arc = self.ctx.hub.telemetry_store();
        if let Ok(store) = store_arc.lock() {
            let _ = store.latest_mono_t;
            self.util_chart.sync_from_rings(&[&store.dgpu_util]);
            self.vram_chart.sync_from_rings(&[&store.dgpu_vram_pct]);
            self.gr_clock_chart.sync_from_rings(&[&store.dgpu_gr_mhz]);
            self.mem_clock_chart.sync_from_rings(&[&store.dgpu_mem_mhz]);
            self.temp_chart.sync_from_rings(&[&store.dgpu_temp]);
            self.power_chart.sync_from_rings(&[&store.dgpu_power]);
            self.video_chart
                .sync_from_rings(&[&store.dgpu_enc, &store.dgpu_dec]);
            if !store.dgpu_enc.is_empty() || !store.dgpu_dec.is_empty() {
                self.video_seen = true;
            }
            let min_t =
                (store.latest_mono_t > 0.0).then_some((store.latest_mono_t - 120.0).max(0.0));
            let t_txt = fmt_temp_range_summary(store.dgpu_temp.stats_since(min_t), &self.temp_unit);
            let p_txt = match store.dgpu_power.stats_since(min_t) {
                Some((lo, hi, _)) if (hi - lo).abs() < 0.2 => format!("Steady {lo:.1} W"),
                Some((lo, hi, avg)) => format!("{lo:.0}–{hi:.0} W · avg {avg:.1} W"),
                None => "–".into(),
            };
            if self.therm_range_vals.len() >= 2 {
                if self.therm_range_vals[0].text() != t_txt {
                    self.therm_range_vals[0].set_text(&t_txt);
                }
                if self.therm_range_vals[1].text() != p_txt {
                    self.therm_range_vals[1].set_text(&p_txt);
                }
            }
        };
    }

    fn fill_active_metrics(&self, d: &DgpuSample, snap: &TelemetrySnapshot) {
        let util_txt = fmt_percent(d.util_pct);
        self.stats.set("util", &util_txt);
        let v_used = d.vram_used_bytes;
        let v_tot = d.vram_total_bytes.or(self.static_vram_total);
        let vram_txt = match (v_used, v_tot) {
            (Some(u), Some(t)) => format!("{} of {}", fmt_bytes(u), fmt_bytes(t)),
            (Some(u), None) => fmt_bytes(u),
            _ => "–".into(),
        };
        self.stats.set("vram", &vram_txt);

        let temp_txt = fmt_temp(d.temp_c, &self.temp_unit);
        let w_txt = fmt_watts(d.power_w);
        if self.top_strip_vals.len() >= 4 {
            self.top_strip_vals[0].set_text(&util_txt);
            self.top_strip_vals[1].set_text(&vram_txt);
            self.top_strip_vals[2].set_text(&temp_txt);
            self.top_strip_vals[3].set_text(&w_txt);
        }

        let gr_str = d
            .gr_mhz
            .map(|m| m.to_string())
            .unwrap_or_else(|| "–".into());
        let max_gr_str = d
            .max_gr_mhz
            .or(self.static_max_gr)
            .map(|m| m.to_string())
            .unwrap_or_else(|| "–".into());
        let mem_str = d
            .mem_mhz
            .map(|m| format!("{m} MHz"))
            .unwrap_or_else(|| "–".into());
        self.stats.set(
            "clocks",
            &format!("Core {gr_str} MHz (Boost {max_gr_str}) · VRAM {mem_str}"),
        );

        self.stats.set("temp", &fmt_temp(d.temp_c, &self.temp_unit));
        let power_txt = match d.power_limit_w {
            Some(lim) => {
                self.power_chart.set_reference_lines(vec![ChartRefLine {
                    value: lim,
                    label: Some(format!("Limit {lim:.0} W")),
                    color: "muted",
                    dashed: true,
                }]);
                format!("{} (Limit {})", fmt_watts(d.power_w), fmt_watts(Some(lim)))
            }
            None => {
                self.power_chart.set_reference_lines(Vec::new());
                format!("{} (Limit N/A)", fmt_watts(d.power_w))
            }
        };
        self.stats.set("power", &power_txt);
        self.stats.set(
            "pstate",
            &d.pstate
                .map(|p| format!("P{p}"))
                .unwrap_or_else(|| "–".into()),
        );

        let (fan_txt, fan_tip) = match d.fan_pct {
            Some(pct) => (format!("{pct} %"), None),
            None => match snap.fans.gpu_fan_rpm {
                Some(rpm) => (
                    format!("{} (laptop fan)", fmt_rpm(Some(rpm))),
                    Some("Laptop GPUs report no fan to NVML; this is the GPU fan from the ASUS hwmon"),
                ),
                None => (
                    "not reported".into(),
                    Some("Laptop GPUs report no fan to NVML; this is the GPU fan from the ASUS hwmon"),
                ),
            },
        };
        self.stats.set_with_tooltip("fan", &fan_txt, fan_tip);
        self.stats.set(
            "driver",
            d.driver_version
                .as_deref()
                .or(self.static_driver.as_deref())
                .unwrap_or("–"),
        );
        self.stats.set("link", &format_pcie_link(d));
    }

    fn clear_active_metrics(&self) {
        for key in ["util", "vram", "clocks", "temp", "power", "pstate", "fan"] {
            self.stats.set(key, "–");
        }
        self.stats
            .set("driver", self.static_driver.as_deref().unwrap_or("–"));
        self.stats.set("link", "–");
    }

    fn apply_snapshot(&mut self, snap: &TelemetrySnapshot) {
        let d = &snap.dgpu;
        let vendor = gpu_vendor_title(
            d.name.as_deref().or(self.static_name.as_deref()),
            "NVIDIA graphics",
        );
        let title = d
            .name
            .as_deref()
            .or(self.static_name.as_deref())
            .unwrap_or(&vendor);
        if self.title_lbl.text() != title {
            self.title_lbl.set_text(title);
        }

        let state_lbl = d.state_label.as_deref().unwrap_or("");
        let rt = d.runtime_status.as_deref();
        let ps = d.power_state.as_deref().unwrap_or("D3cold");

        // 1. Driver lost / PCI runtime power error (checked before missing-backend)
        if state_lbl == "lost" || rt == Some("error") {
            self.sub_lbl.set_text(&format!(
                "{vendor} is unavailable until the laptop restarts."
            ));
            set_pill_tone(&self.state_pill, "Driver lost", "err");
            self.sleeping_box.set_visible(false);
            self.awake_box.set_visible(false);
            self.banner_lbl.set_text(DGPU_LOST_TEXT);
            self.banner_lbl.set_visible(true);
            self.stats.set("state", "Driver lost");
            self.stats.set("runtime", "error · driver lost the GPU");
            self.stats.set("source", format_source(d.source.as_deref()));
            self.clear_active_metrics();
            self.video_panel.set_visible(false);
            self.procs.set_rows(Vec::new(), None);
            self.idle_released_since = None;
            return;
        }

        // 2. Absent or unsupported
        if !d.present || state_lbl == "unavailable" || state_lbl == "unsupported" {
            self.sub_lbl.set_text(&format!(
                "No readings from {vendor}. Check that the driver is installed and working, then reopen this page."
            ));
            set_pill_tone(&self.state_pill, "Unavailable", "warn");
            self.sleeping_box.set_visible(false);
            self.awake_box.set_visible(false);
            self.banner_lbl.set_text(&format!(
                "No readings from {vendor}. Check that the driver is installed and working, then reopen this page."
            ));
            self.banner_lbl.set_visible(true);
            self.stats.set("state", "Unavailable");
            self.stats.set("runtime", rt.unwrap_or("–"));
            self.stats.set("source", "–");
            self.clear_active_metrics();
            self.video_panel.set_visible(false);
            self.procs.set_rows(Vec::new(), None);
            self.idle_released_since = None;
            return;
        }

        let pci_addr = d
            .pci_addr
            .as_deref()
            .or(self.static_pci.as_deref())
            .unwrap_or("PCI");
        let src_label = format_source(d.source.as_deref());
        self.sub_lbl
            .set_text(&format!("{pci_addr} · read through {src_label}"));
        self.stats.set(
            "runtime",
            &format!("{} · {ps}", rt.unwrap_or("no runtime PM")),
        );
        self.stats.set("source", src_label);

        // 3. Sleeping (D3cold) — calm dedicated sleeping presentation, never poll or wake!
        if state_lbl == "suspended" || state_lbl == "sleeping" || ps == "D3cold" || !d.active {
            let pill_txt = if ps == "D3cold" || ps.is_empty() {
                "Sleeping (D3cold)".to_string()
            } else {
                format!("Sleeping ({ps})")
            };
            let short_name = title
                .replace("NVIDIA GeForce ", "GeForce ")
                .replace(" Laptop GPU", "");
            set_pill_tone(&self.state_pill, "Sleeping", "sleeping");
            self.sleep_title_lbl
                .set_text(&format!("{short_name} · Sleeping"));
            let last_txt = match self.last_active_ts {
                Some(lt) => format!("{} ago", fmt_duration((snap.ts - lt).max(0.0))),
                None => "Not woken since Asusius opened".to_string(),
            };
            self.sleep_last_row.set_subtitle(&esc(&last_txt));
            self.sleep_pci_row.set_subtitle(&esc(pci_addr));
            self.sleep_rt_row
                .set_subtitle(&esc(&format!("{} · {ps}", rt.unwrap_or("suspended"))));
            self.sleep_drv_row.set_subtitle(&esc(d
                .driver_version
                .as_deref()
                .or(self.static_driver.as_deref())
                .unwrap_or("nvidia")));
            self.sleep_src_row.set_subtitle(&esc(src_label));
            self.stats.set("state", &pill_txt);
            self.banner_lbl.set_visible(false);
            self.sleeping_box.set_visible(true);
            self.awake_box.set_visible(false);
            self.clear_active_metrics();
            self.video_panel.set_visible(false);
            self.procs.set_rows(Vec::new(), None);
            self.idle_released_since = None;
            return;
        }

        // 4. Idle, released
        self.sleeping_box.set_visible(false);
        self.awake_box.set_visible(true);
        if state_lbl == "idle-released" || d.source.as_deref() == Some("idle-released") {
            let start = *self.idle_released_since.get_or_insert(snap.ts);
            let elapsed = (snap.ts - start).max(0.0);
            let left = (DGPU_IDLE_BACKOFF_S - elapsed).max(0.0);
            let age = self
                .last_active_ts
                .map(|lt| (snap.ts - lt).max(0.0))
                .unwrap_or(elapsed);

            set_pill_tone(&self.state_pill, "Idle, released", "dim");
            self.stats.set("state", "Idle, released");
            self.banner_lbl.set_text(&format!(
                "The GPU is awake but idle. Polling is paused so the driver can put it to sleep; next check in {left:.0} s. Figures below are from the last check, {age:.0} s ago."
            ));
            self.banner_lbl.set_visible(true);
            if let Some(ref prev) = self.last_active_dgpu {
                self.fill_active_metrics(prev, snap);
            } else {
                self.fill_active_metrics(d, snap);
            }
            self.video_panel.set_visible(false);
            self.procs.set_rows(Vec::new(), None);
            return;
        }

        // 5. Awake
        self.idle_released_since = None;
        self.last_active_dgpu = Some(d.clone());
        self.last_active_ts = Some(snap.ts);

        set_pill_tone(&self.state_pill, "Awake", "ok");
        self.stats.set("state", "Awake");
        self.banner_lbl.set_visible(false);
        self.fill_active_metrics(d, snap);

        if d.enc_util_pct.is_some() || d.dec_util_pct.is_some() {
            self.video_seen = true;
        }
        self.video_panel.set_visible(self.video_seen);

        let mut sorted_procs = d.processes.clone();
        sorted_procs.sort_by(|a, b| {
            b.vram_bytes
                .unwrap_or(0)
                .cmp(&a.vram_bytes.unwrap_or(0))
                .then_with(|| a.pid.cmp(&b.pid))
        });
        let rows: Vec<GpuProcRow> = sorted_procs
            .into_iter()
            .take(16)
            .map(|pr| {
                let name = pr
                    .name
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| read_proc_comm(pr.pid));
                let kind = if pr.kind.is_empty() {
                    "–".into()
                } else {
                    pr.kind
                };
                let vram_txt = pr.vram_bytes.map(fmt_bytes).unwrap_or_else(|| "–".into());
                GpuProcRow {
                    pid: pr.pid,
                    name,
                    kind,
                    vram_bytes: pr.vram_bytes,
                    vram_txt,
                    sm_pct: None,
                }
            })
            .collect();
        self.procs
            .set_rows(rows, d.vram_total_bytes.or(self.static_vram_total));
    }
}

impl PageWidget for DgpuPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.sync_charts();
        if let Some(snap) = self
            .last_snap
            .clone()
            .or_else(|| self.ctx.hub.latest_telemetry())
        {
            self.apply_snapshot(&snap);
            self.last_snap = Some(snap);
        }
        self.ctx.hub.send(GuiCommand::FetchGpuStatus);
        self.ctx.hub.send(GuiCommand::FetchDgpuCulprits);
    }

    fn on_static_info(&mut self, info: &StaticSystemInfo) {
        self.static_name = info.dgpu_name.clone();
        self.static_driver = info.dgpu_driver.clone();
        self.static_pci = info.dgpu_pci_addr.clone();
        self.static_vram_total = info.dgpu_vram_total_bytes;
        self.static_max_gr = info.dgpu_max_gr_mhz;
        if let Some(ref name) = info.dgpu_name {
            self.title_lbl.set_text(name);
        }
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        if self.temp_unit != temp_unit {
            self.temp_unit = temp_unit.to_string();
            Self::apply_temp_formatter(&self.temp_chart, &self.temp_unit);
        }
        self.last_snap = Some(snap.clone());
        self.sync_charts();
        self.apply_snapshot(snap);
    }

    fn on_temp_unit_changed(&mut self, unit: &str) {
        self.temp_unit = unit.to_string();
        Self::apply_temp_formatter(&self.temp_chart, &self.temp_unit);
        if let Some(snap) = self.last_snap.clone() {
            self.sync_charts();
            self.apply_snapshot(&snap);
        }
    }

    fn on_breakpoint(&mut self, level: u8) {
        self.header_box.set_orientation(if level >= 2 {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.pills_box.set_halign(if level >= 2 {
            gtk4::Align::Start
        } else {
            gtk4::Align::End
        });
        self.stats.set_max_columns(if level >= 2 { 2 } else { 4 });
        self.procs.set_show_pid(level < 3);
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        if let GuiEvent::GpuStatusLoaded(Ok(st)) = ev {
            let mode_txt = match st.mode {
                GpuMode::Hybrid => "Hybrid (switchable)",
                GpuMode::Integrated => "Integrated only",
                GpuMode::Smart => "Smart (auto dGPU routing)",
                GpuMode::Manual => "Manual (per-app rules)",
                GpuMode::NvidiaNoModeset => "No-modeset NVIDIA",
                GpuMode::Vfio => "VFIO passthrough",
                GpuMode::AsusEgpu => "External GPU",
                GpuMode::AsusMuxDgpu => "Dedicated MUX",
                GpuMode::None => "Unknown",
            };
            self.sleep_mode_row.set_subtitle(&esc(mode_txt));
        } else if let GuiEvent::DgpuCulpritsLoaded(rep) = ev {
            clear_pref_group_rows(&self.culprits_grp, &mut self.culprit_rows);
            let analysis = classify_dgpu_culprits(rep);
            self.sleep_act_row.set_subtitle(&esc(&analysis.headline));
            let diag = adw::ActionRow::new();
            diag.set_title(&esc(&analysis.headline));
            diag.set_subtitle(&esc(&analysis.guidance));
            diag.set_subtitle_lines(0);
            if rep.dgpu_active {
                let mode_btn = action_button("GPU mode…", "flat", None);
                let nav = Rc::clone(&self.ctx.navigate);
                mode_btn.connect_clicked(move |_| nav("gpu"));
                diag.add_suffix(&mode_btn);
            }
            let diag_w: gtk4::Widget = diag.upcast();
            self.culprits_grp.add(&diag_w);
            self.culprit_rows.push(diag_w);

            for c in analysis.all.iter().take(20) {
                let r = adw::ActionRow::new();
                r.set_title(&esc(&format!("{} (PID {})", c.name, c.pid)));
                let held = if c.held_devices.is_empty() {
                    "none".to_string()
                } else {
                    c.held_devices.join(", ")
                };
                let role_note = if c.is_compositor {
                    "Compositor display handle"
                } else if c.is_closeable_user_app {
                    "Closeable user app"
                } else {
                    "System service"
                };
                r.set_subtitle(&esc(&format!("{role_note} · {} · held: {held}", c.reason)));
                r.set_subtitle_lines(0);
                if c.is_compositor {
                    r.add_suffix(&pill_label("Compositor", "dim"));
                } else {
                    r.add_suffix(&pill_label(&format!("~{:.1} W", c.penalty_w), "warn"));
                }
                if c.is_closeable_user_app {
                    let close_btn = action_button("Close", "destructive-action", None);
                    let win_c = self.ctx.window.clone();
                    let hub_c = Rc::clone(&self.ctx.hub);
                    let pid = c.pid;
                    let name_c = c.name.clone();
                    close_btn.connect_clicked(move |_| {
                        let hub_k = Rc::clone(&hub_c);
                        let name_k = name_c.clone();
                        confirm_dialog(
                            &win_c,
                            &format!("Close {name_k}?"),
                            &format!(
                                "Sends a polite quit signal (SIGTERM) to {name_k} (PID {pid}) so it can exit and allow the discrete GPU to enter D3cold sleep."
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
                    r.add_suffix(&close_btn);
                }
                let w: gtk4::Widget = r.upcast();
                self.culprits_grp.add(&w);
                self.culprit_rows.push(w);
            }
        }
    }
}
