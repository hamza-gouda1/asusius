// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Integrated GPU monitor page: 120 s synced charts, DRM freq/RC6/throttling stats,
//! per-engine utilizations, and in-place DRM fdinfo client table.

use std::collections::{BTreeSet, HashMap};

use asusius_sys::sampler::{DrmClientEntry, StaticSystemInfo, TelemetrySnapshot};
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::charts::{legend_widget, Chart, ChartConfig, ChartSeriesSpec, Meter};
use crate::pages::{
    esc, hero_header, hero_kpi_strip, monitor_note, monitor_panel, monitor_scroll_page, stat_cell,
    PageContext,
};
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_percent, fmt_temp, gpu_vendor_title};

const LINK_TIP: &str = "Negotiated PCIe link (read from sysfs)";

pub fn clean_igpu_title(raw: Option<&str>) -> String {
    let Some(r) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return gpu_vendor_title(None, "Intel graphics");
    };
    let clean = r
        .replace("(R)", "")
        .replace("(r)", "")
        .replace("(TM)", "")
        .replace("(tm)", "")
        .replace("Corporation", "")
        .trim()
        .to_string();
    if let (Some(open), Some(close)) = (clean.find('['), clean.rfind(']')) {
        if close > open + 1 {
            let inner = clean[open + 1..close]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if !inner.is_empty() {
                if inner.starts_with("Intel")
                    || inner.starts_with("AMD")
                    || inner.starts_with("Arc")
                {
                    return inner;
                }
                let lower = r.to_ascii_lowercase();
                if lower.contains("intel")
                    || lower.contains("lake")
                    || lower.contains("uhd")
                    || lower.contains("iris")
                    || lower.contains("hd graphics")
                {
                    return format!("Intel {inner}");
                }
                return inner;
            }
        }
    }
    clean.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn make_detail_row(title: &str, tooltip: Option<&str>) -> (adw::ActionRow, gtk4::Label) {
    let row = adw::ActionRow::new();
    row.set_title(&esc(title));
    if let Some(t) = tooltip {
        row.set_tooltip_text(Some(t));
    }
    let val = gtk4::Label::new(Some("–"));
    val.add_css_class("numeric");
    val.add_css_class("dim-label");
    val.set_xalign(1.0);
    val.set_valign(gtk4::Align::Center);
    val.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    row.add_suffix(&val);
    (row, val)
}

struct StatCells {
    flow: gtk4::FlowBox,
    cells: HashMap<String, (gtk4::Widget, gtk4::Label, Option<Meter>)>,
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
        self.add_inner(key, caption, tooltip, false);
    }

    fn add_with_meter(&mut self, key: &str, caption: &str, tooltip: Option<&str>) {
        self.add_inner(key, caption, tooltip, true);
    }

    fn add_inner(&mut self, key: &str, caption: &str, tooltip: Option<&str>, with_meter: bool) {
        if self.cells.contains_key(key) {
            return;
        }
        let (bx, val) = stat_cell(caption, "–", tooltip);
        let meter = if with_meter {
            let m = Meter::new(110, 4);
            m.widget().set_margin_top(2);
            bx.append(m.widget());
            Some(m)
        } else {
            None
        };
        self.flow.insert(&bx, -1);
        if let Some(child) = bx.parent() {
            child.set_focusable(false);
            self.cells.insert(key.to_string(), (child, val, meter));
        }
    }

    fn set(&self, key: &str, text: &str) {
        if let Some((_, lbl, _)) = self.cells.get(key) {
            if lbl.text() != text {
                lbl.set_text(text);
            }
        }
    }

    fn set_meter(&self, key: &str, frac: f64, warn: bool) {
        if let Some((_, _, Some(meter))) = self.cells.get(key) {
            meter.set_fraction(frac, warn);
        }
    }

    fn show(&self, key: &str, visible: bool) {
        if let Some((child, _, _)) = self.cells.get(key) {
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
    meter: Meter,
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
            let comm_lbl = make_cell_label("", &[], 0.0, None, true, true);
            let pid_lbl =
                make_cell_label("", &["dim-label", "numeric"], 1.0, Some(6), false, false);
            let meter = Meter::new(64, 5);
            meter.widget().set_valign(gtk4::Align::Center);
            let busy_lbl = make_cell_label("", &["numeric"], 1.0, Some(8), false, false);
            pid_lbl.set_visible(self.show_pid);
            row.append(&comm_lbl);
            row.append(&pid_lbl);
            row.append(meter.widget());
            row.append(&busy_lbl);
            self.root.append(&row);
            self.pool.push(ClientRowWidgets {
                row,
                comm_lbl,
                pid_lbl,
                meter,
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
                slot.meter.set_fraction(
                    (client.render_pct / 100.0).clamp(0.0, 1.0),
                    client.render_pct >= 80.0,
                );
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
    hero_vals: Vec<gtk4::Label>,
    stats: StatCells,
    engines_panel: gtk4::Box,
    engines_grid: StatCells,
    engines_known: BTreeSet<String>,
    clients_table: ClientTable,
    det_driver: gtk4::Label,
    det_pci: gtk4::Label,
    det_link_row: adw::ActionRow,
    det_link: gtk4::Label,
    det_range: gtk4::Label,
    det_throttle: gtk4::Label,
    temp_unit: String,
    last_snap: Option<TelemetrySnapshot>,
    static_name: Option<String>,
    static_driver: Option<String>,
    static_pci: Option<String>,
}

impl IgpuPage {
    pub fn new(ctx: PageContext) -> Self {
        let body = gtk4::Box::new(gtk4::Orientation::Vertical, 16);

        let (header_box, title_lbl, sub_lbl, _pills) = hero_header(
            &gpu_vendor_title(None, "Intel graphics"),
            "Integrated graphics · Shares system memory",
        );
        body.append(&header_box);

        // Utilisation % panel
        let util_legend = legend_widget(&[("Render busy %", "primary", None)]);
        let (util_panel, _) = monitor_panel("Utilisation", None, Some(util_legend.upcast_ref()));
        let (hero_strip, hero_vals) = hero_kpi_strip(
            &[
                ("Render busy", "–"),
                ("Actual clock", "–"),
                ("Active / Sleep", "–"),
                ("Temperature", "–"),
            ],
            2,
            4,
        );
        util_panel.append(&hero_strip);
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
            170,
        );
        util_panel.append(util_chart.widget());

        let mut stats = StatCells::new(2, 4);
        for (key, cap, tip) in [
            ("util", "Render busy", None),
            ("act_mhz", "Actual clock", Some("Current GPU frequency")),
            (
                "req_mhz",
                "Requested clock",
                Some("Requested GPU frequency"),
            ),
            (
                "awake_rc6",
                "Active / Deep sleep",
                Some("Share of time awake vs RC6 deep power-gating"),
            ),
            (
                "clients",
                "Active apps",
                Some("Processes with active GPU render/video handles"),
            ),
            ("temp", "Temperature", None),
        ] {
            stats.add(key, cap, tip);
        }
        stats.show("req_mhz", false);
        stats.show("temp", false);
        util_panel.append(&stats.flow);
        util_panel.append(&monitor_note(
            "Utilisation reflects graphics work across apps in your user session. Integrated graphics shares system RAM.",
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

        // Collapsed Technical details
        let det_list = gtk4::ListBox::new();
        det_list.set_selection_mode(gtk4::SelectionMode::None);
        det_list.add_css_class("boxed-list");
        det_list.set_focusable(false);
        let det_exp = adw::ExpanderRow::new();
        det_exp.set_title(&esc("Technical details"));
        det_exp.set_subtitle(&esc("Driver, bus address, clock range & throttling"));
        det_exp.set_expanded(false);
        let (drv_row, det_driver) = make_detail_row("Driver", None);
        let (pci_row, det_pci) = make_detail_row("PCI address", None);
        let (det_link_row, det_link) = make_detail_row("PCIe link", Some(LINK_TIP));
        det_link_row.set_visible(false);
        let (range_row, det_range) = make_detail_row("Clock range", Some("min – max MHz"));
        let (thr_row, det_throttle) = make_detail_row("Throttling", None);
        for r in [&drv_row, &pci_row, &det_link_row, &range_row, &thr_row] {
            det_exp.add_row(r);
        }
        det_list.append(&det_exp);
        body.append(&det_list);

        let page = Self {
            root: monitor_scroll_page(&body),
            ctx,
            header_box,
            title_lbl,
            sub_lbl,
            util_chart,
            clock_chart,
            hero_vals,
            stats,
            engines_panel,
            engines_grid,
            engines_known: BTreeSet::new(),
            clients_table,
            det_driver,
            det_pci,
            det_link_row,
            det_link,
            det_range,
            det_throttle,
            temp_unit: crate::prefs::load_prefs().temp_unit,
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
        let display_name = clean_igpu_title(ig.name.as_deref().or(self.static_name.as_deref()));
        if self.title_lbl.text() != display_name {
            self.title_lbl.set_text(&display_name);
        }

        if !ig.present {
            self.sub_lbl
                .set_text("No integrated graphics device is reported by the kernel.");
            self.util_chart
                .set_empty_state(crate::charts::ChartEmptyState::Unavailable(
                    "No integrated GPU detected".to_string(),
                ));
            self.clock_chart
                .set_empty_state(crate::charts::ChartEmptyState::Unavailable(
                    "No integrated GPU detected".to_string(),
                ));
            for lbl in &self.hero_vals {
                lbl.set_text("–");
            }
            for k in ["util", "act_mhz", "awake_rc6", "clients"] {
                self.stats.set(k, "–");
            }
            self.stats.show("req_mhz", false);
            self.stats.show("temp", false);
            self.det_driver.set_text("–");
            self.det_pci.set_text("–");
            self.det_link_row.set_visible(false);
            self.det_range.set_text("–");
            self.det_throttle.set_text("–");
            self.engines_panel.set_visible(false);
            self.clients_table.update_clients(&[]);
            return;
        }

        self.sub_lbl
            .set_text("Integrated graphics · Shares system memory");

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

        let util_txt = fmt_percent(ig.render_busy_pct);
        self.hero_vals[0].set_text(&util_txt);
        self.stats.set("util", &util_txt);
        let act_txt = match ig.act_mhz {
            Some(0) => "0 MHz (asleep)".to_string(),
            Some(m) => format!("{m} MHz"),
            None => "–".to_string(),
        };
        self.hero_vals[1].set_text(&act_txt);
        self.stats.set("act_mhz", &act_txt);

        self.stats.show("req_mhz", ig.req_mhz.is_some());
        if let Some(req) = ig.req_mhz {
            self.stats.set("req_mhz", &format!("{req} MHz"));
        }

        let awake_s = fmt_percent(ig.awake_pct);
        let rc6_s = fmt_percent(ig.rc6_pct);
        let ar_txt = format!("{awake_s} / {rc6_s}");
        self.hero_vals[2].set_text(&ar_txt);
        self.stats.set("awake_rc6", &ar_txt);

        let n_clients = if ig.client_count > 0 {
            ig.client_count
        } else {
            ig.clients.len()
        };
        self.stats.set("clients", &n_clients.to_string());

        self.stats.show("temp", ig.temp_c.is_some());
        if let Some(t) = ig.temp_c {
            let t_txt = fmt_temp(Some(t), &self.temp_unit);
            self.hero_vals[3].set_text(&t_txt);
            self.stats.set("temp", &t_txt);
        } else {
            self.hero_vals[3].set_text("–");
        }

        let min_s = ig
            .min_mhz
            .map(|m| m.to_string())
            .unwrap_or_else(|| "–".into());
        let max_s = ig
            .max_mhz
            .map(|m| m.to_string())
            .unwrap_or_else(|| "–".into());
        self.det_range.set_text(&format!("{min_s} – {max_s} MHz"));

        let thr_txt = if ig.throttling.is_empty() {
            "None".to_string()
        } else {
            ig.throttling.join(", ")
        };
        self.det_throttle.set_text(&thr_txt);
        let show_link = ig.pcie_link.as_deref().is_some_and(|l| {
            let t = l.trim();
            !t.is_empty()
                && !t.eq_ignore_ascii_case("unknown")
                && !t.starts_with("Unknown")
                && !t.ends_with("x0")
                && !t.ends_with("×0")
        });
        self.det_link_row.set_visible(show_link);
        if show_link {
            self.det_link
                .set_text(ig.pcie_link.as_deref().unwrap_or("–"));
        }
        self.det_driver.set_text(drv);
        self.det_pci.set_text(pci);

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
                    self.engines_grid
                        .add_with_meter(k, engine_display_label(k), None);
                }
                self.engines_grid.show(k, true);
                self.engines_grid.set(k, &format!("{val:.1}%"));
                self.engines_grid
                    .set_meter(k, (val / 100.0).clamp(0.0, 1.0), val >= 85.0);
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
            self.title_lbl.set_text(&clean_igpu_title(Some(name)));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_igpu_title_strips_codenames_and_trademarks() {
        assert_eq!(
            clean_igpu_title(Some("Intel Corporation Raptor Lake-S GT1 [UHD Graphics]")),
            "Intel UHD Graphics"
        );
        assert_eq!(
            clean_igpu_title(Some("Alder Lake-P GT2 [Iris Xe Graphics] (rev 02)")),
            "Intel Iris Xe Graphics"
        );
        assert_eq!(
            clean_igpu_title(Some("Intel(R) UHD Graphics")),
            "Intel UHD Graphics"
        );
        assert_eq!(clean_igpu_title(None), "Intel graphics");
    }
}
