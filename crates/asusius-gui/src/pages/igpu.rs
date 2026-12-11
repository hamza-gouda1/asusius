// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Integrated GPU monitor page: 120 s synced charts, DRM freq/RC6/throttling stats,
//! per-engine utilizations, and in-place DRM fdinfo client table.

use std::collections::{BTreeSet, HashMap};

use asusius_sys::sampler::{DrmClientEntry, StaticSystemInfo, TelemetrySnapshot};
use gtk4::prelude::*;

use crate::charts::{legend_widget, Chart, ChartConfig, ChartSeriesSpec};
use crate::pages::{
    hero_header, monitor_note, monitor_panel, monitor_scroll_page, stat_cell, PageContext,
};
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_percent, fmt_temp, gpu_vendor_title};

const LINK_TIP: &str = "Negotiated PCIe link (read from sysfs)";

struct StatCells {
    flow: gtk4::FlowBox,
    cells: HashMap<String, (gtk4::Widget, gtk4::Label)>,
}

impl StatCells {
    fn new(min_cols: u32, max_cols: u32) -> Self {
        let flow = gtk4::FlowBox::new();
        flow.set_selection_mode(gtk4::SelectionMode::None);
        flow.set_homogeneous(true);
        flow.set_min_children_per_line(min_cols.max(1));
        flow.set_max_children_per_line(max_cols.max(1));
        flow.set_column_spacing(10);
        flow.set_row_spacing(10);
        Self {
            flow,
            cells: HashMap::new(),
        }
    }

    fn add(&mut self, key: &str, caption: &str, tooltip: Option<&str>) {
        if self.cells.contains_key(key) {
            return;
        }
        let (bx, val) = stat_cell(caption, "–", tooltip);
        self.flow.insert(&bx, -1);
        if let Some(child) = bx.parent() {
            child.set_focusable(false);
            self.cells.insert(key.to_string(), (child, val));
        }
    }

    fn set(&self, key: &str, text: &str) {
        if let Some((_, lbl)) = self.cells.get(key) {
            if lbl.text() != text {
                lbl.set_text(text);
            }
        }
    }

    fn show(&self, key: &str, visible: bool) {
        if let Some((child, _)) = self.cells.get(key) {
            child.set_visible(visible);
        }
    }

    fn set_max_columns(&self, cols: u32) {
        self.flow.set_max_children_per_line(cols.max(1));
    }
}

struct ClientRowWidgets {
    row: gtk4::Box,
    comm_lbl: gtk4::Label,
    pid_lbl: gtk4::Label,
    busy_lbl: gtk4::Label,
}

struct ClientTable {
    root: gtk4::Box,
    head: gtk4::Box,
    head_pid: gtk4::Label,
    empty: gtk4::Label,
    pool: Vec<ClientRowWidgets>,
    show_pid: bool,
}

impl ClientTable {
    fn new() -> Self {
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.add_css_class("gpu-procs");

        let head = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        head.add_css_class("gpu-procs-head");
        let h_proc = make_cell_label("Process", &["stat-caption"], 0.0, None, true, true);
        let head_pid = make_cell_label("PID", &["stat-caption"], 1.0, Some(6), false, false);
        let h_busy = make_cell_label("Render %", &["stat-caption"], 1.0, Some(8), false, false);
        head.append(&h_proc);
        head.append(&head_pid);
        head.append(&h_busy);
        head.set_visible(false);
        root.append(&head);

        let empty = monitor_note("No processes reported.");
        root.append(&empty);

        Self {
            root,
            head,
            head_pid,
            empty,
            pool: Vec::new(),
            show_pid: true,
        }
    }

    fn set_show_pid(&mut self, show: bool) {
        self.show_pid = show;
        self.head_pid.set_visible(show);
        for slot in &self.pool {
            slot.pid_lbl.set_visible(show);
        }
    }

    fn update_clients(&mut self, clients: &[DrmClientEntry]) {
        let mut active_rows: Vec<&DrmClientEntry> = clients
            .iter()
            .filter(|c| c.render_pct >= 0.05 || clients.len() <= 12)
            .take(16)
            .collect();
        if active_rows.is_empty() && !clients.is_empty() {
            active_rows = clients.iter().take(16).collect();
        }

        if active_rows.is_empty() {
            self.head.set_visible(false);
            self.empty.set_visible(true);
            for slot in &self.pool {
                slot.row.set_visible(false);
            }
            return;
        }

        self.empty.set_visible(false);
        self.head.set_visible(true);

        while self.pool.len() < active_rows.len() {
            let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
            row.add_css_class("gpu-procs-row");
            let comm_lbl = make_cell_label("", &["numeric"], 0.0, None, true, true);
            let pid_lbl =
                make_cell_label("", &["dim-label", "numeric"], 1.0, Some(6), false, false);
            let busy_lbl = make_cell_label("", &["numeric"], 1.0, Some(8), false, false);
            pid_lbl.set_visible(self.show_pid);
            row.append(&comm_lbl);
            row.append(&pid_lbl);
            row.append(&busy_lbl);
            self.root.append(&row);
            self.pool.push(ClientRowWidgets {
                row,
                comm_lbl,
                pid_lbl,
                busy_lbl,
            });
        }

        for (i, slot) in self.pool.iter().enumerate() {
            if let Some(client) = active_rows.get(i) {
                let comm = if client.comm.is_empty() {
                    format!("pid {}", client.pid)
                } else {
                    client.comm.clone()
                };
                if slot.comm_lbl.text() != comm {
                    slot.comm_lbl.set_text(&comm);
                }
                let pid_txt = client.pid.to_string();
                if slot.pid_lbl.text() != pid_txt {
                    slot.pid_lbl.set_text(&pid_txt);
                }
                let pct_txt = format!("{:.1} %", client.render_pct);
                if slot.busy_lbl.text() != pct_txt {
                    slot.busy_lbl.set_text(&pct_txt);
                }
                slot.pid_lbl.set_visible(self.show_pid);
                slot.row.set_visible(true);
            } else {
                slot.row.set_visible(false);
            }
        }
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

fn engine_display_label(key: &str) -> &str {
    match key {
        "Render" | "render" | "rcs" => "Render/3D",
        "Blitter" | "copy" | "bcs" => "Blitter",
        "Video" | "video" | "vcs" => "Video",
        "VideoEnhance" | "video-enhance" | "vecs" => "Video enhance",
        "Compute" | "compute" | "ccs" => "Compute",
        other => other,
    }
}

pub struct IgpuPage {
    root: gtk4::ScrolledWindow,
    ctx: PageContext,
    header_box: gtk4::Box,
    title_lbl: gtk4::Label,
    sub_lbl: gtk4::Label,
    util_chart: Chart,
    clock_chart: Chart,
    stats: StatCells,
    engines_panel: gtk4::Box,
    engines_grid: StatCells,
    engines_known: BTreeSet<String>,
    clients_table: ClientTable,
    temp_unit: String,
    last_snap: Option<TelemetrySnapshot>,
    static_name: Option<String>,
    static_driver: Option<String>,
    static_pci: Option<String>,
}

impl IgpuPage {
    pub fn new(ctx: PageContext) -> Self {
        let body = gtk4::Box::new(gtk4::Orientation::Vertical, 16);

        let (header_box, title_lbl, sub_lbl, _pills) =
            hero_header(&gpu_vendor_title(None, "Intel graphics"), "");
        body.append(&header_box);

        // Utilisation % panel
        let util_legend = legend_widget(&[("Render busy %", "primary", None)]);
        let (util_panel, _) = monitor_panel("Utilisation", None, Some(util_legend.upcast_ref()));
        let util_chart = Chart::new(
            ChartConfig {
                window_s: 120.0,
                sample_interval_s: 0.5,
                y_fixed: Some((0.0, 100.0)),
                y_floor: Some(0.0),
                min_span: 10.0,
                unit_suffix: "%".into(),
                monitor: true,
                ..ChartConfig::default()
            },
            vec![ChartSeriesSpec::new("Render", "primary", true, false)],
            420,
            180,
        );
        util_panel.append(util_chart.widget());

        let mut stats = StatCells::new(2, 4);
        for (key, cap, tip) in [
            ("util", "Render busy", None),
            ("act_mhz", "Actual clock", Some("gt_act_freq_mhz")),
            ("req_mhz", "Requested clock", Some("gt_cur_freq_mhz")),
            ("range", "Range", Some("min – max MHz")),
            (
                "awake_rc6",
                "Active / Deep sleep",
                Some("Share of time awake vs RC6 deep power-gating"),
            ),
            (
                "clients",
                "Active apps (DRM)",
                Some("Processes with active GPU render/video handles"),
            ),
            ("throttle", "Throttling", Some("throttle_reason_status")),
            ("link", "PCIe link", Some(LINK_TIP)),
            ("driver", "Driver", None),
            ("temp", "Temperature", None),
        ] {
            stats.add(key, cap, tip);
        }
        util_panel.append(&stats.flow);
        util_panel.append(&monitor_note(
            "Utilisation is summed from the per-client engine time the DRM driver (i915 / xe / amdgpu) publishes in /proc/<pid>/fdinfo, for processes this app may read (your session). The iGPU shares system memory.",
        ));
        body.append(&util_panel);

        // Clock frequency MHz panel
        let clock_legend = legend_widget(&[("Actual MHz", "primary", None)]);
        let (clock_panel, _) =
            monitor_panel("Clock frequency", None, Some(clock_legend.upcast_ref()));
        let clock_chart = Chart::new(
            ChartConfig {
                window_s: 120.0,
                sample_interval_s: 0.5,
                y_fixed: None,
                y_floor: Some(0.0),
                min_span: 1600.0,
                unit_suffix: " MHz".into(),
                monitor: true,
                ..ChartConfig::default()
            },
            vec![ChartSeriesSpec::new("Actual MHz", "primary", true, false)],
            420,
            130,
        );
        clock_panel.append(clock_chart.widget());
        body.append(&clock_panel);

        // Per-engine utilizations panel
        let (engines_panel, _) = monitor_panel("Engines", None, None);
        let engines_grid = StatCells::new(2, 5);
        engines_panel.append(&engines_grid.flow);
        engines_panel.set_visible(false);
        body.append(&engines_panel);

        // DRM clients panel
        let (clients_panel, _) = monitor_panel("Processes using the iGPU", None, None);
        let clients_table = ClientTable::new();
        clients_panel.append(&clients_table.root);
        body.append(&clients_panel);

        let page = Self {
            root: monitor_scroll_page(&body),
            ctx,
            header_box,
            title_lbl,
            sub_lbl,
            util_chart,
            clock_chart,
            stats,
            engines_panel,
            engines_grid,
            engines_known: BTreeSet::new(),
            clients_table,
            temp_unit: "C".into(),
            last_snap: None,
            static_name: None,
            static_driver: None,
            static_pci: None,
        };
        page.sync_charts();
        page
    }

    fn sync_charts(&self) {
        let store_arc = self.ctx.hub.telemetry_store();
        if let Ok(store) = store_arc.lock() {
            let _ = store.latest_mono_t;
            self.util_chart.sync_from_rings(&[&store.igpu_util]);
            self.clock_chart.sync_from_rings(&[&store.igpu_act_mhz]);
        };
    }

    fn apply_snapshot(&mut self, snap: &TelemetrySnapshot) {
        let ig = &snap.igpu;
        let display_name = ig
            .name
            .as_deref()
            .or(self.static_name.as_deref())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                gpu_vendor_title(
                    ig.name.as_deref().or(self.static_name.as_deref()),
                    "Intel graphics",
                )
            });
        if self.title_lbl.text() != display_name {
            self.title_lbl.set_text(&display_name);
        }

        if !ig.present {
            self.sub_lbl.set_text(
                "No integrated graphics device is reported by the kernel, so this page has nothing to show.",
            );
            for k in [
                "util",
                "act_mhz",
                "req_mhz",
                "range",
                "awake_rc6",
                "clients",
                "throttle",
                "link",
                "driver",
                "temp",
            ] {
                self.stats.set(k, "–");
            }
            self.engines_panel.set_visible(false);
            self.clients_table.update_clients(&[]);
            return;
        }

        let drv = ig
            .driver
            .as_deref()
            .or(self.static_driver.as_deref())
            .unwrap_or("–");
        let pci = ig
            .pci_addr
            .as_deref()
            .or(self.static_pci.as_deref())
            .unwrap_or("–");
        self.sub_lbl
            .set_text(&format!("{drv} · {pci} · shares system memory"));

        self.stats.set("util", &fmt_percent(ig.render_busy_pct));
        let act_txt = match ig.act_mhz {
            Some(0) => "0 MHz (asleep)".to_string(),
            Some(m) => format!("{m} MHz"),
            None => "–".to_string(),
        };
        self.stats.set("act_mhz", &act_txt);
        self.stats.set(
            "req_mhz",
            &ig.req_mhz
                .map(|m| format!("{m} MHz"))
                .unwrap_or_else(|| "–".into()),
        );
        let min_s = ig
            .min_mhz
            .map(|m| m.to_string())
            .unwrap_or_else(|| "–".into());
        let max_s = ig
            .max_mhz
            .map(|m| m.to_string())
            .unwrap_or_else(|| "–".into());
        self.stats.set("range", &format!("{min_s} – {max_s} MHz"));

        let awake_s = fmt_percent(ig.awake_pct);
        let rc6_s = fmt_percent(ig.rc6_pct);
        self.stats.set("awake_rc6", &format!("{awake_s} / {rc6_s}"));

        let n_clients = if ig.client_count > 0 {
            ig.client_count
        } else {
            ig.clients.len()
        };
        self.stats.set("clients", &n_clients.to_string());

        let thr_txt = if ig.throttling.is_empty() {
            "None".to_string()
        } else {
            ig.throttling.join(", ")
        };
        self.stats.set("throttle", &thr_txt);
        let show_link = ig.pcie_link.as_deref().is_some_and(|l| {
            let t = l.trim();
            !t.is_empty()
                && !t.eq_ignore_ascii_case("unknown")
                && !t.starts_with("Unknown")
                && !t.ends_with("x0")
                && !t.ends_with("×0")
        });
        self.stats.show("link", show_link);
        if show_link {
            self.stats
                .set("link", ig.pcie_link.as_deref().unwrap_or("–"));
        }
        self.stats.set("driver", drv);
        self.stats
            .set("temp", &fmt_temp(ig.temp_c, &self.temp_unit));

        // Per-engine utilizations in-place without widget churn
        if ig.engines.is_empty() {
            self.engines_panel.set_visible(false);
        } else {
            self.engines_panel.set_visible(true);
            let active_keys: BTreeSet<String> = ig.engines.keys().cloned().collect();
            for old in &self.engines_known {
                if !active_keys.contains(old) {
                    self.engines_grid.show(old, false);
                }
            }
            for (k, &val) in &ig.engines {
                if !self.engines_known.contains(k) {
                    self.engines_known.insert(k.clone());
                    self.engines_grid.add(k, engine_display_label(k), None);
                }
                self.engines_grid.show(k, true);
                self.engines_grid.set(k, &format!("{val:.1}%"));
            }
        }

        // In-place DRM client rows
        self.clients_table.update_clients(&ig.clients);
    }
}

impl PageWidget for IgpuPage {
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
    }

    fn on_static_info(&mut self, info: &StaticSystemInfo) {
        self.static_name = info.igpu_name.clone();
        self.static_driver = info.igpu_driver.clone();
        self.static_pci = info.igpu_pci_addr.clone();
        if let Some(ref name) = info.igpu_name {
            self.title_lbl.set_text(name);
        }
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        self.temp_unit = temp_unit.to_string();
        self.last_snap = Some(snap.clone());
        self.sync_charts();
        self.apply_snapshot(snap);
    }

    fn on_temp_unit_changed(&mut self, unit: &str) {
        self.temp_unit = unit.to_string();
        if let Some(snap) = self.last_snap.clone() {
            self.apply_snapshot(&snap);
        }
    }

    fn on_breakpoint(&mut self, level: u8) {
        self.header_box.set_orientation(if level >= 2 {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.stats.set_max_columns(if level >= 2 { 2 } else { 4 });
        self.engines_grid
            .set_max_columns(if level >= 2 { 2 } else { 5 });
        self.clients_table.set_show_pid(level < 3);
    }
}
