// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Storage monitor & interactive disk usage analyzer:
//! per-drive 120 s read/write & busy charts + 14-cell hardware grids,
//! uncapped file systems list, and Treemap/Sunburst analyzer with
//! breadcrumbs, paginated folder table, protected-root Trash guard,
//! subtree top hogs, and category breakdown.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use asusius_sys::disk::{reclaimable_tag, scan_disk_with_progress, DiskScanResult, BUCKETS};
use asusius_sys::sampler::{DiskSample, MountSample, TelemetrySnapshot};
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::chartmath::AxisScaleKind;
use crate::charts::{legend_widget, Chart, ChartConfig, ChartRefLine, ChartSeriesSpec, Meter};
use crate::pages::{
    a11y_name, action_button, confirm_dialog, esc, hero_header, monitor_note, monitor_panel,
    monitor_scroll_page, pill_label, set_pill_tone, stat_strip, PageContext,
};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_bytes, fmt_rate_bps, fmt_temp, fmt_thousands};
use crate::widgets::{DiskChartMode, DiskUsageChart};

const SCAN_HEIGHT_WIDE: i32 = 340;
const SCAN_HEIGHT_NARROW: i32 = 230;
const LIST_WIDE_MIN_W: i32 = 330;
const SHARE_METER_W: i32 = 72;
const MENU_W: i32 = 34;
const LIST_PAGE_SIZE: usize = 12;

const PROTECTED_SUBTREES: &[&str] = &[
    "/usr", "/boot", "/etc", "/bin", "/sbin", "/lib", "/lib64", "/var", "/proc", "/sys", "/dev",
    "/run",
];

enum ScanMsg {
    Progress {
        id: u64,
        files: u64,
        bytes: u64,
    },
    Done {
        id: u64,
        res: Result<DiskScanResult, String>,
    },
}

fn set_text_if_changed(lbl: &gtk4::Label, next: &str) {
    if lbl.text() != next {
        lbl.set_text(next);
    }
}

/// Derive parent physical block device name from a partition source path
/// (e.g. `"/dev/nvme0n1p2"` -> `"nvme0n1"`, `"/dev/sda1"` -> `"sda"`).
pub fn parent_block_device(source: &str) -> Option<String> {
    let dev = source.strip_prefix("/dev/")?;
    if dev.is_empty() {
        return None;
    }
    if let Some(base) = dev
        .strip_prefix("nvme")
        .or_else(|| dev.strip_prefix("mmcblk"))
    {
        if let Some(pos) = base.rfind('p') {
            if base[pos + 1..].chars().all(|c| c.is_ascii_digit()) && pos < base.len() - 1 {
                let prefix_len = dev.len() - base.len() + pos;
                return Some(dev[..prefix_len].to_string());
            }
        }
        return Some(dev.to_string());
    }
    let trimmed = dev.trim_end_matches(|c: char| c.is_ascii_digit());
    if !trimmed.is_empty()
        && (trimmed.starts_with("sd") || trimmed.starts_with("vd") || trimmed.starts_with("hd"))
    {
        return Some(trimmed.to_string());
    }
    None
}

struct DrivePanel {
    panel: gtk4::Box,
    health_pill: gtk4::Label,
    top_vals: Vec<gtk4::Label>,
    rate_chart: Chart,
    await_chart: Chart,
    smart_strip: gtk4::Box,
    smart_vals: Vec<gtk4::Label>,
    endurance_meter: Meter,
    spare_meter: Meter,
    detail_vals: BTreeMap<&'static str, gtk4::Label>,
}

fn make_drive_detail_row(title: &str) -> (adw::ActionRow, gtk4::Label) {
    let row = adw::ActionRow::new();
    row.set_title(&esc(title));
    let val = gtk4::Label::new(Some("–"));
    val.add_css_class("numeric");
    val.add_css_class("dim-label");
    val.set_xalign(1.0);
    val.set_valign(gtk4::Align::Center);
    val.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    row.add_suffix(&val);
    (row, val)
}

impl DrivePanel {
    fn new(d: &DiskSample) -> Self {
        let kind_fallback = match d.rotational {
            Some(true) => "HDD",
            Some(false) if d.name.starts_with("nvme") => "NVMe SSD",
            Some(false) => "SSD",
            None => "Drive",
        };
        let title = format!(
            "{} · {}",
            d.name,
            d.model.as_deref().unwrap_or(kind_fallback)
        );
        let health_pill = pill_label("Healthy", "ok");
        let (panel, _) = monitor_panel(&title, None, Some(health_pill.upcast_ref()));

        // Single unified KPI strip (no duplicate Read/Write header readout)
        let (top_strip, top_vals) = crate::pages::hero_kpi_strip(
            &[
                ("Read", "–"),
                ("Write", "–"),
                ("Avg latency", "–"),
                ("Active time", "–"),
                ("Temperature", "–"),
            ],
            2,
            5,
        );
        if let Some(p) = top_vals[2].parent() {
            p.set_tooltip_text(Some(
                "Average request latency (await). NVMe healthy < 1 ms; > 10 ms signals saturation or thermal throttling.",
            ));
        }
        if let Some(p) = top_vals[3].parent() {
            p.set_tooltip_text(Some(
                "Share of time at least one I/O was in flight (%util) and queue depth. Parallel NVMe SSDs can hit 100% active time at low latency.",
            ));
        }
        panel.append(&top_strip);

        let rate_leg = legend_widget(&[
            ("Read", "primary", Some(&[])),
            ("Write", "gold", Some(&[5.0, 3.0])),
        ]);
        panel.append(&rate_leg);

        let rate_chart = Chart::new(
            ChartConfig {
                window_s: 120.0,
                sample_interval_s: 0.5,
                y_fixed: None,
                y_floor: Some(0.0),
                min_span: 1_048_576.0,
                unit_suffix: " B/s".into(),
                monitor: true,
                tooltip: true,
                scale_kind: AxisScaleKind::BinaryBytes,
                ..ChartConfig::default()
            },
            vec![
                ChartSeriesSpec::new("Read", "primary", true, false),
                ChartSeriesSpec::new("Write", "gold", false, false).with_pattern(vec![5.0, 3.0]),
            ],
            420,
            145,
        );
        rate_chart.set_formatter(fmt_rate_bps);
        panel.append(rate_chart.widget());

        let await_leg = legend_widget(&[("Avg latency (ms)", "teal", Some(&[]))]);
        panel.append(&await_leg);
        let await_chart = Chart::new(
            ChartConfig {
                window_s: 120.0,
                sample_interval_s: 0.5,
                y_fixed: None,
                y_floor: Some(0.0),
                min_span: 2.0,
                unit_suffix: " ms".into(),
                monitor: true,
                tooltip: true,
                scale_kind: AxisScaleKind::Decimal,
                ..ChartConfig::default()
            },
            vec![ChartSeriesSpec::new("Latency", "teal", true, false)],
            420,
            96,
        );
        await_chart.set_formatter(|v| {
            if v >= 10.0 || (v - v.round()).abs() < 0.05 {
                format!("{v:.0} ms")
            } else {
                format!("{v:.1} ms")
            }
        });
        await_chart.set_reference_lines(vec![
            ChartRefLine {
                value: 1.0,
                label: Some("1 ms".into()),
                color: "teal",
                dashed: true,
            },
            ChartRefLine {
                value: 10.0,
                label: Some("10 ms warn".into()),
                color: "gold",
                dashed: true,
            },
        ]);
        panel.append(await_chart.widget());

        // Bidirectional linked hover crosshair between Throughput & Latency charts
        Chart::link_hover(&rate_chart, &await_chart);

        // NVMe SMART Health & Endurance strip (shown when SMART / temp thresholds are reported)
        let (smart_strip, smart_vals) = stat_strip(
            &[
                ("Write endurance used", "–"),
                ("Available spare", "–"),
                ("Media errors", "–"),
                ("Power-on hours", "–"),
                ("Thermal limit", "–"),
            ],
            2,
            5,
        );
        if let Some(p) = smart_vals[0].parent() {
            p.set_tooltip_text(Some(
                "NVMe Percentage Used: rated TBW write wear consumed (not filesystem space used).",
            ));
        }
        let endurance_meter = Meter::new(110, 4);
        endurance_meter.widget().set_margin_top(2);
        endurance_meter.widget().set_visible(false);
        if let Some(bx) = smart_vals[0].parent().and_downcast::<gtk4::Box>() {
            bx.append(endurance_meter.widget());
        }
        let spare_meter = Meter::new(110, 4);
        spare_meter.widget().set_margin_top(2);
        spare_meter.widget().set_visible(false);
        if let Some(bx) = smart_vals[1].parent().and_downcast::<gtk4::Box>() {
            bx.append(spare_meter.widget());
        }
        smart_strip.set_visible(false);
        panel.append(&smart_strip);

        let det_list = gtk4::ListBox::new();
        det_list.set_selection_mode(gtk4::SelectionMode::None);
        det_list.set_focusable(false);
        det_list.add_css_class("boxed-list");
        let det_exp = adw::ExpanderRow::new();
        det_exp.set_title(&esc("Device details"));
        det_exp.set_subtitle(&esc("Capacity, controller, scheduler, SMART & serial"));
        det_exp.set_expanded(false);

        let mut detail_vals = BTreeMap::new();
        for (key, cap) in [
            ("kind", "Type"),
            ("capacity", "Capacity"),
            ("sched", "Scheduler"),
            ("qdepth", "Queue depth"),
            ("fw", "Firmware"),
            ("serial", "Serial / WWN"),
            ("boot_io", "Read / Written since boot"),
            ("smart", "SMART status"),
        ] {
            let (row, val) = make_drive_detail_row(cap);
            det_exp.add_row(&row);
            detail_vals.insert(key, val);
        }
        det_list.append(&det_exp);
        panel.append(&det_list);

        Self {
            panel,
            health_pill,
            top_vals,
            rate_chart,
            await_chart,
            smart_strip,
            smart_vals,
            endurance_meter,
            spare_meter,
            detail_vals,
        }
    }

    fn update(&self, d: &DiskSample, temp_unit: &str) {
        let r_s = format!("{} · {:.0}/s", fmt_rate_bps(d.read_bps), d.read_iops);
        let w_s = format!("{} · {:.0}/s", fmt_rate_bps(d.write_bps), d.write_iops);
        let lat_s = d
            .await_ms
            .map(|ms| format!("{ms:.2} ms"))
            .unwrap_or_else(|| "–".into());
        let act_s = format!("{:.0}% · QD {}", d.busy_pct, d.queue_depth);
        let tmp_s = fmt_temp(d.temp_c, temp_unit);

        set_text_if_changed(&self.top_vals[0], &r_s);
        set_text_if_changed(&self.top_vals[1], &w_s);
        set_text_if_changed(&self.top_vals[2], &lat_s);
        set_text_if_changed(&self.top_vals[3], &act_s);
        set_text_if_changed(&self.top_vals[4], &tmp_s);

        let has_smart_health = d.smart_media_errors.is_some()
            || d.smart_percentage_used.is_some()
            || d.smart_available_spare.is_some();
        let (health_label, health_tone) = match (
            d.smart_media_errors,
            d.temp_c,
            d.temp_max_c,
            d.temp_crit_c,
            d.smart_percentage_used,
        ) {
            (Some(e), _, _, _, _) if e > 0 => ("Media errors", "err"),
            (_, Some(t), _, Some(c), _) if t >= c => ("Critical temp", "err"),
            (_, _, _, _, Some(u)) if u >= 80 => ("High wear", "warn"),
            (_, Some(t), Some(m), _, _) if t >= m => ("Warm", "warn"),
            _ => match d.nvme_state.as_deref() {
                Some("live") if has_smart_health => ("Healthy", "ok"),
                Some("live") => ("Online", "ok"),
                Some(other) => (other, "dim"),
                None if has_smart_health => ("Healthy", "ok"),
                None => ("Online", "dim"),
            },
        };
        if self.health_pill.text() != health_label {
            set_pill_tone(&self.health_pill, health_label, health_tone);
        }

        let has_smart = d.smart_percentage_used.is_some()
            || d.smart_available_spare.is_some()
            || d.smart_media_errors.is_some()
            || d.smart_power_on_hours.is_some()
            || d.temp_max_c.is_some()
            || d.temp_crit_c.is_some();
        self.smart_strip.set_visible(has_smart);
        if has_smart {
            set_text_if_changed(
                &self.smart_vals[0],
                &d.smart_percentage_used
                    .map(|u| format!("{u}%"))
                    .unwrap_or_else(|| "–".into()),
            );
            if let Some(u) = d.smart_percentage_used {
                self.endurance_meter
                    .set_fraction((f64::from(u) / 100.0).clamp(0.0, 1.0), u >= 80);
                self.endurance_meter.widget().set_visible(true);
            } else {
                self.endurance_meter.widget().set_visible(false);
            }
            set_text_if_changed(
                &self.smart_vals[1],
                &d.smart_available_spare
                    .map(|s| format!("{s}%"))
                    .unwrap_or_else(|| "–".into()),
            );
            if let Some(s) = d.smart_available_spare {
                self.spare_meter
                    .set_fraction((f64::from(s) / 100.0).clamp(0.0, 1.0), s <= 20);
                self.spare_meter.widget().set_visible(true);
            } else {
                self.spare_meter.widget().set_visible(false);
            }
            set_text_if_changed(
                &self.smart_vals[2],
                &d.smart_media_errors
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "–".into()),
            );
            set_text_if_changed(
                &self.smart_vals[3],
                &d.smart_power_on_hours
                    .map(|h| format!("{} h", fmt_thousands(h)))
                    .unwrap_or_else(|| "–".into()),
            );
            let lim_txt = match (d.temp_max_c, d.temp_crit_c) {
                (Some(w), Some(c)) => format!(
                    "{} / {}",
                    fmt_temp(Some(w), temp_unit),
                    fmt_temp(Some(c), temp_unit)
                ),
                (Some(w), None) => fmt_temp(Some(w), temp_unit),
                (None, Some(c)) => fmt_temp(Some(c), temp_unit),
                (None, None) => "–".into(),
            };
            set_text_if_changed(&self.smart_vals[4], &lim_txt);
        }

        let set_det = |k: &str, v: &str| {
            if let Some(lbl) = self.detail_vals.get(k) {
                set_text_if_changed(lbl, v);
            }
        };

        let kind = match d.rotational {
            Some(true) => "HDD",
            Some(false) if d.name.starts_with("nvme") => "NVMe SSD",
            Some(false) => "SSD",
            None => "–",
        };
        set_det("kind", kind);
        set_det(
            "capacity",
            &d.capacity_bytes
                .map(fmt_bytes)
                .unwrap_or_else(|| "–".into()),
        );
        set_det("sched", d.scheduler.as_deref().unwrap_or("–"));
        set_det("qdepth", &d.queue_depth.to_string());
        let fw_txt = match (&d.firmware_rev, &d.nvme_transport) {
            (Some(fw), Some(tr)) => format!("{fw} ({tr})"),
            (Some(fw), None) => fw.clone(),
            (None, Some(tr)) => tr.clone(),
            (None, None) => "–".into(),
        };
        set_det("fw", &fw_txt);
        let serial_wwn = match (&d.serial, &d.wwn) {
            (Some(s), Some(w)) => format!("{s} · {w}"),
            (Some(s), None) => s.clone(),
            (None, Some(w)) => w.clone(),
            (None, None) => "–".into(),
        };
        set_det("serial", &serial_wwn);
        set_det(
            "boot_io",
            &format!(
                "{} / {}",
                fmt_bytes(d.total_read_bytes),
                fmt_bytes(d.total_written_bytes)
            ),
        );

        let mut smart_parts = Vec::new();
        if let Some(used) = d.smart_percentage_used {
            smart_parts.push(format!("{used}% wear"));
        }
        if let Some(spare) = d.smart_available_spare {
            smart_parts.push(format!("{spare}% spare"));
        }
        if let Some(errs) = d.smart_media_errors {
            smart_parts.push(format!("{errs} media errors"));
        }
        if let Some(hrs) = d.smart_power_on_hours {
            smart_parts.push(format!("{} h", fmt_thousands(hrs)));
        }
        let smart_txt = if smart_parts.is_empty() {
            "Requires privileged nvme smart-log".to_string()
        } else {
            smart_parts.join(" · ")
        };
        set_det("smart", &smart_txt);
    }
}

struct MountSlot {
    row: gtk4::Box,
    usage_lbl: gtk4::Label,
    meta_lbl: gtk4::Label,
    meter: Meter,
}

struct FolderRowCells {
    row: gtk4::Box,
    share_w: gtk4::Widget,
    size_w: gtk4::Widget,
    items_w: gtk4::Widget,
    mod_w: gtk4::Widget,
    actions_w: gtk4::Widget,
}

struct ColumnSizes {
    share: gtk4::SizeGroup,
    size: gtk4::SizeGroup,
    items: gtk4::SizeGroup,
    mod_date: gtk4::SizeGroup,
    actions: gtk4::SizeGroup,
}

impl ColumnSizes {
    fn new() -> Self {
        Self {
            share: gtk4::SizeGroup::new(gtk4::SizeGroupMode::Horizontal),
            size: gtk4::SizeGroup::new(gtk4::SizeGroupMode::Horizontal),
            items: gtk4::SizeGroup::new(gtk4::SizeGroupMode::Horizontal),
            mod_date: gtk4::SizeGroup::new(gtk4::SizeGroupMode::Horizontal),
            actions: gtk4::SizeGroup::new(gtk4::SizeGroupMode::Horizontal),
        }
    }

    fn add_row(&self, cells: &FolderRowCells) {
        self.share.add_widget(&cells.share_w);
        self.size.add_widget(&cells.size_w);
        self.items.add_widget(&cells.items_w);
        self.mod_date.add_widget(&cells.mod_w);
        self.actions.add_widget(&cells.actions_w);
    }

    fn remove_row(&self, cells: &FolderRowCells) {
        self.share.remove_widget(&cells.share_w);
        self.size.remove_widget(&cells.size_w);
        self.items.remove_widget(&cells.items_w);
        self.mod_date.remove_widget(&cells.mod_w);
        self.actions.remove_widget(&cells.actions_w);
    }
}

struct StorageInner {
    ctx: PageContext,
    sub_lbl: gtk4::Label,
    disks_box: gtk4::Box,
    drive_switcher: gtk4::Box,
    selected_drive: Option<String>,
    switcher_key: Vec<String>,
    drives: BTreeMap<String, DrivePanel>,
    fs_rows_box: gtk4::Box,
    fs_slots: BTreeMap<String, MountSlot>,
    fs_empty: gtk4::Label,
    fs_key: Option<Vec<(String, u64)>>,
    scan_btn: gtk4::Button,
    folder_row: adw::ActionRow,
    crumbs_row: gtk4::Box,
    up_btn: gtk4::Button,
    crumbs_flow: gtk4::FlowBox,
    toggles_row: gtk4::Box,
    units_disk: gtk4::ToggleButton,
    units_app: gtk4::ToggleButton,
    mode_tree: gtk4::ToggleButton,
    mode_rings: gtk4::ToggleButton,
    strip: gtk4::Box,
    prog_lab: gtk4::Label,
    scan_note: gtk4::Label,
    mid_box: gtk4::Box,
    dmap: DiskUsageChart,
    list_wrap: gtk4::Box,
    list_box: gtk4::Box,
    head_items: gtk4::Label,
    head_mod: gtk4::Label,
    list_note: gtk4::Label,
    list_nav: gtk4::Box,
    prev_btn: gtk4::Button,
    next_btn: gtk4::Button,
    col_sizes: ColumnSizes,
    folder_rows: Vec<FolderRowCells>,
    row_for_idx: BTreeMap<usize, gtk4::Box>,
    sel_row: Option<gtk4::Box>,
    hogs_box: gtk4::Box,
    buckets_box: gtk4::Box,
    folder: String,
    scanning: bool,
    scan_seq: Arc<AtomicU64>,
    cancel_flag: Option<Arc<AtomicBool>>,
    pending_folder: Option<String>,
    scan_result: Option<Arc<DiskScanResult>>,
    view_idx: usize,
    apparent: bool,
    mode: DiskChartMode,
    list_offset: usize,
    level: u8,
    temp_unit: String,
    last_snap: Option<TelemetrySnapshot>,
    destroyed: bool,
}

impl StorageInner {
    fn sync_drive_charts(&self) {
        let store_arc = self.ctx.hub.telemetry_store();
        if let Ok(store) = store_arc.lock() {
            let _ = store.latest_mono_t;
            for (name, dp) in &self.drives {
                if let (Some(rr), Some(wr)) = (
                    store.disk_read_bps.get(name),
                    store.disk_write_bps.get(name),
                ) {
                    dp.rate_chart.sync_from_rings(&[rr, wr]);
                }
                if let Some(ar) = store.disk_await_ms.get(name) {
                    dp.await_chart.sync_from_rings(&[ar]);
                }
            }
        };
    }

    fn apply_drive_filter(&self) {
        for (name, dp) in &self.drives {
            let show = self
                .selected_drive
                .as_deref()
                .is_none_or(|sel| sel == name.as_str());
            dp.panel.set_visible(show);
        }
    }

    fn rebuild_drive_switcher(
        &mut self,
        names: &[String],
        weak_self: &std::rc::Weak<RefCell<Self>>,
    ) {
        while let Some(c) = self.drive_switcher.first_child() {
            self.drive_switcher.remove(&c);
        }
        if names.len() <= 1 {
            self.drive_switcher.set_visible(false);
            self.selected_drive = None;
            return;
        }
        let linked = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        linked.add_css_class("linked");
        let all_btn = gtk4::ToggleButton::with_label("All drives");
        all_btn.set_active(self.selected_drive.is_none());
        let w_all = weak_self.clone();
        all_btn.connect_toggled(move |b| {
            if b.is_active() {
                if let Some(rc) = w_all.upgrade() {
                    let mut st = rc.borrow_mut();
                    st.selected_drive = None;
                    st.apply_drive_filter();
                }
            }
        });
        linked.append(&all_btn);
        for name in names {
            let tb = gtk4::ToggleButton::with_label(name);
            tb.set_group(Some(&all_btn));
            tb.set_active(self.selected_drive.as_deref() == Some(name.as_str()));
            let w_d = weak_self.clone();
            let dname = name.clone();
            tb.connect_toggled(move |b| {
                if b.is_active() {
                    if let Some(rc) = w_d.upgrade() {
                        let mut st = rc.borrow_mut();
                        st.selected_drive = Some(dname.clone());
                        st.apply_drive_filter();
                    }
                }
            });
            linked.append(&tb);
        }
        self.drive_switcher.append(&linked);
        self.drive_switcher.set_visible(true);
    }

    fn update_folder_row(&self) {
        self.folder_row.set_title(&esc(&self.folder));
        self.folder_row.set_tooltip_text(Some(&self.folder));
    }

    fn set_scanning_ui(&mut self, running: bool) {
        self.scanning = running;
        self.scan_btn
            .set_label(if running { "Cancel" } else { "Analyse" });
        self.scan_btn.set_tooltip_text(Some(if running {
            "Cancel the running scan"
        } else {
            "Analyse disk space in the selected folder"
        }));
        self.strip.set_visible(running);
        if !running {
            self.prog_lab.set_text("Scanning…");
        }
    }

    fn cancel_scan(&mut self) {
        self.pending_folder = None;
        if let Some(ref flag) = self.cancel_flag {
            flag.store(true, Ordering::SeqCst);
        }
        self.ctx.hub.send(GuiCommand::CancelDiskScan);
    }

    fn metric(&self, res: &DiskScanResult, idx: usize) -> u64 {
        res.nodes.get(idx).map_or(0, |n| {
            if self.apparent {
                n.apparent_size
            } else {
                n.size
            }
        })
    }

    fn refresh_analyzer(&mut self, weak_self: &std::rc::Weak<RefCell<Self>>) {
        let has = self.scan_result.is_some();
        self.toggles_row.set_visible(has);
        self.crumbs_row.set_visible(has);
        self.fill_crumbs();
        self.fill_list(weak_self);
        self.fill_hogs();
        self.fill_buckets();
    }

    fn fill_crumbs(&self) {
        clear_box(&self.crumbs_flow);
        let Some(ref res) = self.scan_result else {
            self.up_btn.set_sensitive(false);
            return;
        };
        self.up_btn.set_sensitive(self.view_idx != 0);

        let mut chain: Vec<(usize, String)> = Vec::new();
        let mut cur = Some(self.view_idx);
        while let Some(i) = cur {
            if let Some(n) = res.nodes.get(i) {
                let lbl = if i == 0 {
                    root_label(&res.root)
                } else {
                    res.node_name(i).to_string()
                };
                chain.push((i, lbl));
                cur = n.parent_idx();
            } else {
                break;
            }
        }
        chain.reverse();

        for (idx, name) in chain {
            if idx == self.view_idx {
                let cur_lbl = gtk4::Label::new(Some(&name));
                cur_lbl.add_css_class("disk-crumb-cur");
                cur_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                cur_lbl.set_max_width_chars(18);
                cur_lbl.set_tooltip_text(Some(&name));
                self.crumbs_flow.insert(&cur_lbl, -1);
                if let Some(c) = cur_lbl.parent() {
                    c.set_focusable(false);
                }
                continue;
            }
            let inner_lbl = gtk4::Label::new(Some(&name));
            inner_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            inner_lbl.set_max_width_chars(18);
            let btn = gtk4::Button::new();
            btn.set_child(Some(&inner_lbl));
            btn.add_css_class("flat");
            btn.add_css_class("disk-crumb");
            if idx < res.nodes.len() {
                btn.set_tooltip_text(Some(&res.node_path(idx)));
            }
            let dmap_w = self.dmap.downgrade();
            btn.connect_clicked(move |_| {
                if let Some(dmap) = dmap_w.upgrade() {
                    dmap.drill(idx);
                }
            });
            self.crumbs_flow.insert(&btn, -1);
            if let Some(c) = btn.parent() {
                c.set_focusable(false);
            }
        }
    }

    fn clear_list_rows(&mut self) {
        for cells in self.folder_rows.drain(..) {
            self.col_sizes.remove_row(&cells);
            self.list_box.remove(&cells.row);
        }
        self.row_for_idx.clear();
        self.sel_row = None;
    }

    fn fill_list(&mut self, weak_self: &std::rc::Weak<RefCell<Self>>) {
        self.clear_list_rows();
        self.list_nav.set_visible(false);

        let Some(res) = self.scan_result.clone() else {
            self.list_note
                .set_text("Scan a folder to list its folders.");
            self.list_note.set_visible(true);
            return;
        };
        if self.view_idx >= res.nodes.len() {
            self.list_note
                .set_text("Scan a folder to list its folders.");
            self.list_note.set_visible(true);
            return;
        }
        self.list_note.set_visible(false);

        let total = self.metric(&res, self.view_idx).max(1);
        let raw_kids = res.node_children(self.view_idx);
        let sorted_apparent: Vec<u32>;
        let kids: &[u32] = if self.apparent {
            let mut v = raw_kids.to_vec();
            v.sort_unstable_by(|&a, &b| {
                let ma = self.metric(&res, a as usize);
                let mb = self.metric(&res, b as usize);
                mb.cmp(&ma)
                    .then_with(|| res.node_name(a as usize).cmp(res.node_name(b as usize)))
            });
            sorted_apparent = v;
            &sorted_apparent
        } else {
            raw_kids
        };

        let max_start = kids.len().saturating_sub(1) / LIST_PAGE_SIZE * LIST_PAGE_SIZE;
        self.list_offset = self.list_offset.min(max_start);
        let start = self.list_offset;
        let end = (start + LIST_PAGE_SIZE).min(kids.len());

        if kids.len() > LIST_PAGE_SIZE {
            self.list_nav.set_visible(true);
            self.prev_btn.set_sensitive(start > 0);
            self.next_btn.set_sensitive(end < kids.len());
            self.list_note
                .set_text(&format!("Folders {}–{} of {}", start + 1, end, kids.len()));
            self.list_note.set_visible(true);
        } else if kids.is_empty() {
            self.list_note.set_text("No subfolders in this directory.");
            self.list_note.set_visible(true);
        }

        for &c_idx_u32 in &kids[start..end] {
            let c_idx = c_idx_u32 as usize;
            let Some(n) = res.nodes.get(c_idx) else {
                continue;
            };
            let val = self.metric(&res, c_idx);
            let cname = res.node_name(c_idx);
            let cpath = res.node_path(c_idx);
            let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
            row.set_margin_top(2);
            row.set_margin_bottom(2);
            row.add_css_class("disk-map-row");

            let name_lbl = gtk4::Label::new(Some(cname));
            name_lbl.set_xalign(0.0);
            name_lbl.set_hexpand(true);
            name_lbl.set_wrap(true);
            name_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);

            let meter = Meter::new(SHARE_METER_W, 8);
            meter.widget().set_content_width(SHARE_METER_W);
            meter.widget().set_valign(gtk4::Align::Center);
            meter.set_fraction((val as f64) / (total as f64), false);

            let size_lbl = gtk4::Label::new(Some(&fmt_bytes(val)));
            size_lbl.add_css_class("numeric");
            size_lbl.add_css_class("stat-sub");
            size_lbl.set_xalign(1.0);

            let items_lbl = gtk4::Label::new(Some(&n.file_count.to_string()));
            items_lbl.add_css_class("numeric");
            items_lbl.add_css_class("stat-sub");
            items_lbl.set_xalign(1.0);

            let mod_lbl = gtk4::Label::new(Some(&format_mtime(n.mtime)));
            mod_lbl.add_css_class("numeric");
            mod_lbl.add_css_class("stat-sub");
            mod_lbl.set_xalign(1.0);

            let menu_btn = build_row_menu(
                c_idx,
                cname,
                &cpath,
                trash_allowed_for(&res, c_idx),
                &self.dmap,
                weak_self,
            );

            row.append(&name_lbl);
            row.append(meter.widget());
            row.append(&size_lbl);
            row.append(&items_lbl);
            row.append(&mod_lbl);
            row.append(&menu_btn);

            // Two-way analyzer interaction: hover highlights map tile, left-click drills in
            {
                let dmap_h = self.dmap.downgrade();
                let motion = gtk4::EventControllerMotion::new();
                motion.connect_enter(move |_, _, _| {
                    if let Some(d) = dmap_h.upgrade() {
                        d.set_external_highlight(Some(c_idx));
                    }
                });
                let dmap_l = self.dmap.downgrade();
                motion.connect_leave(move |_| {
                    if let Some(d) = dmap_l.upgrade() {
                        d.set_external_highlight(None);
                    }
                });
                row.add_controller(motion);

                let dmap_c = self.dmap.downgrade();
                let click = gtk4::GestureClick::new();
                click.set_button(1);
                click.connect_released(move |_, _, _, _| {
                    if let Some(d) = dmap_c.upgrade() {
                        d.drill(c_idx);
                    }
                });
                name_lbl.add_controller(click);
            }

            self.list_box.append(&row);
            self.row_for_idx.insert(c_idx, row.clone());

            let cells = FolderRowCells {
                row,
                share_w: meter.widget().clone().upcast(),
                size_w: size_lbl.upcast(),
                items_w: items_lbl.upcast(),
                mod_w: mod_lbl.upcast(),
                actions_w: menu_btn.upcast(),
            };
            self.col_sizes.add_row(&cells);
            self.folder_rows.push(cells);
        }
        self.apply_row_levels();
    }

    fn fill_hogs(&self) {
        clear_box(&self.hogs_box);
        let Some(ref res) = self.scan_result else {
            self.hogs_box.set_visible(false);
            return;
        };
        let hogs = res.top_hogs_for(self.view_idx, self.apparent, 6);
        if hogs.is_empty() {
            self.hogs_box.set_visible(false);
            return;
        }

        let cap = gtk4::Label::new(Some("Largest files in subtree"));
        cap.add_css_class("stat-caption");
        cap.set_xalign(0.0);
        cap.set_wrap(true);
        cap.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        self.hogs_box.append(&cap);

        let flow = gtk4::FlowBox::new();
        flow.set_selection_mode(gtk4::SelectionMode::None);
        flow.set_homogeneous(true);
        flow.set_column_spacing(6);
        flow.set_row_spacing(4);
        flow.set_max_children_per_line(3);
        flow.add_css_class("disk-hogs");

        for hog in hogs {
            let sz = if self.apparent {
                hog.apparent_size
            } else {
                hog.size
            };
            let tag = reclaimable_tag(&hog.path).unwrap_or(hog.bucket.as_str());
            let chip = gtk4::Button::new();
            let bx = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
            bx.set_margin_start(4);
            bx.set_margin_end(4);
            bx.set_margin_top(2);
            bx.set_margin_bottom(2);

            let name_lbl = gtk4::Label::new(Some(&hog.name));
            name_lbl.set_xalign(0.0);
            name_lbl.set_hexpand(true);
            name_lbl.set_max_width_chars(24);
            name_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);

            let size_lbl = gtk4::Label::new(Some(&fmt_bytes(sz)));
            size_lbl.add_css_class("numeric");
            size_lbl.add_css_class("stat-sub");
            size_lbl.set_xalign(1.0);

            bx.append(&name_lbl);
            bx.append(&size_lbl);
            chip.set_child(Some(&bx));
            chip.set_tooltip_text(Some(&format!("{}\n{} · {tag}", hog.path, fmt_bytes(sz))));
            a11y_name(&chip, &format!("{} · {}", hog.name, fmt_bytes(sz)));

            let parent_dir = Path::new(&hog.path)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| hog.path.clone());
            chip.connect_clicked(move |_| {
                open_in_files(&parent_dir);
            });
            flow.insert(&chip, -1);
            if let Some(c) = chip.parent() {
                c.set_focusable(false);
            }
        }
        self.hogs_box.append(&flow);
        self.hogs_box.set_visible(true);
    }

    fn fill_buckets(&self) {
        clear_box(&self.buckets_box);
        let Some(ref res) = self.scan_result else {
            self.buckets_box.set_visible(false);
            return;
        };
        let non_zero: Vec<(&str, u64)> = BUCKETS
            .iter()
            .filter_map(|&b| {
                let sz = res.buckets.get(b).copied().unwrap_or(0);
                (sz > 0).then_some((b, sz))
            })
            .collect();
        if non_zero.is_empty() {
            self.buckets_box.set_visible(false);
            return;
        }

        let cap = gtk4::Label::new(Some("Category breakdown"));
        cap.add_css_class("stat-caption");
        cap.set_xalign(0.0);
        self.buckets_box.append(&cap);

        let flow = gtk4::FlowBox::new();
        flow.set_selection_mode(gtk4::SelectionMode::None);
        flow.set_homogeneous(false);
        flow.set_column_spacing(6);
        flow.set_row_spacing(4);
        flow.set_max_children_per_line(6);
        flow.add_css_class("disk-pills");

        for (bucket, sz) in non_zero {
            let pill = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            pill.add_css_class("disk-pill");
            let k_lbl = gtk4::Label::new(Some(bucket));
            k_lbl.add_css_class("stat-caption");
            let v_lbl = gtk4::Label::new(Some(&fmt_bytes(sz)));
            v_lbl.add_css_class("numeric");
            v_lbl.add_css_class("stat-sub");
            pill.append(&k_lbl);
            pill.append(&v_lbl);
            flow.insert(&pill, -1);
            if let Some(c) = pill.parent() {
                c.set_focusable(false);
            }
        }
        self.buckets_box.append(&flow);
        self.buckets_box.set_visible(true);
    }

    fn apply_row_levels(&self) {
        let show_mod = self.level < 2;
        let show_items = self.level < 3;
        self.head_mod.set_visible(show_mod);
        self.head_items.set_visible(show_items);
        for r in &self.folder_rows {
            r.mod_w.set_visible(show_mod);
            r.items_w.set_visible(show_items);
        }
    }

    fn apply_level(&self) {
        let narrow = self.level >= 2;
        let stacked = self.level >= 1;
        self.toggles_row.set_orientation(if narrow {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.mid_box.set_orientation(if stacked {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.mid_box.set_homogeneous(!stacked);
        self.dmap.widget().set_content_height(if narrow {
            SCAN_HEIGHT_NARROW
        } else {
            SCAN_HEIGHT_WIDE
        });
        self.list_wrap
            .set_size_request(if stacked { -1 } else { LIST_WIDE_MIN_W }, -1);
        self.apply_row_levels();
    }

    fn apply_snapshot(
        &mut self,
        snap: &TelemetrySnapshot,
        weak_self: &std::rc::Weak<RefCell<Self>>,
    ) {
        let active_disks: BTreeSet<String> = snap.disks.iter().map(|d| d.name.clone()).collect();
        let gone: Vec<String> = self
            .drives
            .keys()
            .filter(|k| !active_disks.contains(*k))
            .cloned()
            .collect();
        for k in gone {
            if let Some(dp) = self.drives.remove(&k) {
                self.disks_box.remove(&dp.panel);
            }
        }

        let mut tot_r = 0.0_f64;
        let mut tot_w = 0.0_f64;
        for d in &snap.disks {
            tot_r += d.read_bps;
            tot_w += d.write_bps;
            if !self.drives.contains_key(&d.name) {
                let dp = DrivePanel::new(d);
                self.disks_box.append(&dp.panel);
                self.drives.insert(d.name.clone(), dp);
            }
            if let Some(dp) = self.drives.get(&d.name) {
                dp.update(d, &self.temp_unit);
            }
        }
        let mut names: Vec<String> = snap.disks.iter().map(|d| d.name.clone()).collect();
        names.sort();
        if self.switcher_key != names {
            if self
                .selected_drive
                .as_ref()
                .is_some_and(|sel| !names.contains(sel))
            {
                self.selected_drive = None;
            }
            self.switcher_key = names.clone();
            self.rebuild_drive_switcher(&names, weak_self);
        }
        self.apply_drive_filter();
        self.sync_drive_charts();

        let n_disks = snap.disks.len();
        set_text_if_changed(
            &self.sub_lbl,
            &format!(
                "{n_disks} physical disk{} · read {} · write {}",
                if n_disks == 1 { "" } else { "s" },
                fmt_rate_bps(tot_r),
                fmt_rate_bps(tot_w)
            ),
        );

        let key: Vec<(String, u64)> = snap
            .mounts
            .iter()
            .map(|m| (m.mount_point.clone(), m.used_bytes >> 20))
            .collect();
        if self.fs_key.as_ref() != Some(&key) {
            self.fs_key = Some(key);
            self.fill_fs(&snap.mounts, weak_self);
        }
    }

    fn fill_fs(&mut self, mounts: &[MountSample], weak_self: &std::rc::Weak<RefCell<Self>>) {
        if mounts.is_empty() {
            for slot in self.fs_slots.values() {
                self.fs_rows_box.remove(&slot.row);
            }
            self.fs_slots.clear();
            if self.fs_empty.parent().is_none() {
                self.fs_rows_box.append(&self.fs_empty);
            }
            self.fs_empty.set_visible(true);
            return;
        }
        if self.fs_empty.parent().is_some() {
            self.fs_rows_box.remove(&self.fs_empty);
        }

        let active: BTreeSet<String> = mounts.iter().map(|m| m.mount_point.clone()).collect();
        let gone: Vec<String> = self
            .fs_slots
            .keys()
            .filter(|k| !active.contains(*k))
            .cloned()
            .collect();
        for k in gone {
            if let Some(slot) = self.fs_slots.remove(&k) {
                self.fs_rows_box.remove(&slot.row);
            }
        }

        let mut prev: Option<gtk4::Widget> = None;
        for m in mounts {
            let frac = if m.total_bytes > 0 {
                (m.used_bytes as f64 / m.total_bytes as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let usage_txt = format!(
                "{} of {} · {} free",
                fmt_bytes(m.used_bytes),
                fmt_bytes(m.total_bytes),
                fmt_bytes(m.avail_bytes)
            );
            let meta_txt = match parent_block_device(&m.source) {
                Some(parent) => format!("{} · {} · on {}", m.fs_type, m.source, parent),
                None => format!("{} · {}", m.fs_type, m.source),
            };

            if let Some(slot) = self.fs_slots.get(&m.mount_point) {
                set_text_if_changed(&slot.usage_lbl, &usage_txt);
                set_text_if_changed(&slot.meta_lbl, &meta_txt);
                slot.meter.set_fraction(frac, frac > 0.85);
            } else {
                let row = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
                let top = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
                let mp_lbl = gtk4::Label::new(Some(&m.mount_point));
                mp_lbl.add_css_class("fs-mount");
                mp_lbl.set_xalign(0.0);
                mp_lbl.set_hexpand(true);
                mp_lbl.set_wrap(true);
                mp_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);

                let usage_lbl = gtk4::Label::new(Some(&usage_txt));
                usage_lbl.add_css_class("numeric");
                usage_lbl.add_css_class("stat-sub");
                usage_lbl.set_xalign(1.0);
                usage_lbl.set_wrap(true);
                usage_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);

                let analyze = gtk4::Button::from_icon_name("system-search-symbolic");
                a11y_name(&analyze, &format!("Analyse space on {}", m.mount_point));
                analyze.set_tooltip_text(Some(&format!("Analyse space on {}", m.mount_point)));
                analyze.set_valign(gtk4::Align::Center);
                let mp = m.mount_point.clone();
                let w_s = weak_self.clone();
                analyze.connect_clicked(move |_| {
                    start_scan(&w_s, &mp);
                });

                top.append(&mp_lbl);
                top.append(&usage_lbl);
                top.append(&analyze);
                row.append(&top);

                let meta_lbl = gtk4::Label::new(Some(&meta_txt));
                meta_lbl.add_css_class("dim-label");
                meta_lbl.add_css_class("stat-sub");
                meta_lbl.set_xalign(0.0);
                meta_lbl.set_wrap(true);
                meta_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
                row.append(&meta_lbl);

                let meter = Meter::new(220, 8);
                meter.widget().set_hexpand(true);
                meter.set_fraction(frac, frac > 0.85);
                row.append(meter.widget());

                self.fs_rows_box.append(&row);
                self.fs_slots.insert(
                    m.mount_point.clone(),
                    MountSlot {
                        row,
                        usage_lbl,
                        meta_lbl,
                        meter,
                    },
                );
            }
            if let Some(slot) = self.fs_slots.get(&m.mount_point) {
                self.fs_rows_box
                    .reorder_child_after(&slot.row, prev.as_ref());
                prev = Some(slot.row.clone().upcast());
            }
        }
    }
}

fn build_row_menu(
    c_idx: usize,
    name: &str,
    path: &str,
    trash_ok: bool,
    dmap: &DiskUsageChart,
    weak_self: &std::rc::Weak<RefCell<StorageInner>>,
) -> gtk4::MenuButton {
    let menu = gtk4::MenuButton::new();
    menu.set_icon_name("view-more-symbolic");
    menu.set_focusable(true);
    a11y_name(&menu, &format!("Actions for {name}"));
    menu.set_tooltip_text(Some(&format!("Actions for {name}")));
    menu.set_valign(gtk4::Align::Center);
    menu.set_size_request(MENU_W, -1);

    let pop = gtk4::Popover::new();
    pop.set_autohide(true);
    pop.set_has_arrow(false);

    let bx = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    bx.set_margin_top(4);
    bx.set_margin_bottom(4);

    let analyze_btn = gtk4::Button::with_label("Analyse");
    analyze_btn.add_css_class("flat");
    let dmap_w = dmap.downgrade();
    let pop_w1 = pop.downgrade();
    analyze_btn.connect_clicked(move |_| {
        if let Some(p) = pop_w1.upgrade() {
            p.popdown();
        }
        if let Some(d) = dmap_w.upgrade() {
            d.drill(c_idx);
        }
    });
    bx.append(&analyze_btn);

    let open_btn = gtk4::Button::with_label("Open in Files");
    open_btn.add_css_class("flat");
    let open_p = path.to_string();
    let pop_w2 = pop.downgrade();
    open_btn.connect_clicked(move |_| {
        if let Some(p) = pop_w2.upgrade() {
            p.popdown();
        }
        open_in_files(&open_p);
    });
    bx.append(&open_btn);

    let copy_btn = gtk4::Button::with_label("Copy Path");
    copy_btn.add_css_class("flat");
    let copy_p = path.to_string();
    let pop_w3 = pop.downgrade();
    copy_btn.connect_clicked(move |_| {
        if let Some(p) = pop_w3.upgrade() {
            p.popdown();
        }
        if let Some(disp) = gdk::Display::default() {
            disp.clipboard().set_text(&copy_p);
        }
    });
    bx.append(&copy_btn);

    let trash_btn = gtk4::Button::with_label("Move to Trash");
    trash_btn.add_css_class("flat");
    trash_btn.set_sensitive(trash_ok);
    if !trash_ok {
        trash_btn.set_tooltip_text(Some("Trash is unavailable for this folder."));
    }
    let w_s = weak_self.clone();
    let pop_w4 = pop.downgrade();
    trash_btn.connect_clicked(move |_| {
        if let Some(p) = pop_w4.upgrade() {
            p.popdown();
        }
        prompt_trash(&w_s, c_idx);
    });
    bx.append(&trash_btn);

    pop.set_child(Some(&bx));
    menu.set_popover(Some(&pop));
    menu
}

fn start_scan(weak_self: &std::rc::Weak<RefCell<StorageInner>>, folder: &str) {
    let Some(st_rc) = weak_self.upgrade() else {
        return;
    };
    let (sid, cancel_flag, folder_owned) = {
        let mut st = st_rc.borrow_mut();
        if st.destroyed || folder.is_empty() {
            return;
        }
        if st.scanning {
            st.pending_folder = Some(folder.to_string());
            st.cancel_scan();
            return;
        }
        st.folder = folder.to_string();
        st.update_folder_row();
        st.scan_note.set_visible(false);
        st.set_scanning_ui(true);
        let sid = st.scan_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let cancel_flag = Arc::new(AtomicBool::new(false));
        st.cancel_flag = Some(Arc::clone(&cancel_flag));
        (sid, cancel_flag, folder.to_string())
    };

    let (tx, rx) = async_channel::unbounded::<ScanMsg>();
    let scan_path_buf = PathBuf::from(&folder_owned);
    let cancel_bg = Arc::clone(&cancel_flag);
    std::thread::Builder::new()
        .name("asusius-disk-scan".into())
        .spawn(move || {
            let mut last_emit = Instant::now();
            let res = scan_disk_with_progress(&scan_path_buf, Some(cancel_bg.as_ref()), |prog| {
                if last_emit.elapsed().as_millis() >= 100 {
                    last_emit = Instant::now();
                    let _ = tx.try_send(ScanMsg::Progress {
                        id: sid,
                        files: prog.files_scanned,
                        bytes: prog.bytes_scanned,
                    });
                }
            })
            .map_err(|e| e.to_string());
            let _ = tx.send_blocking(ScanMsg::Done { id: sid, res });
        })
        .ok();

    let w_recv = weak_self.clone();
    glib::MainContext::default().spawn_local(async move {
        while let Ok(msg) = rx.recv().await {
            let Some(st_rc) = w_recv.upgrade() else {
                break;
            };
            match msg {
                ScanMsg::Progress { id, files, bytes } => {
                    let st = st_rc.borrow();
                    if st.destroyed || !st.scanning || st.scan_seq.load(Ordering::SeqCst) != id {
                        continue;
                    }
                    let plural = if files == 1 { "" } else { "s" };
                    st.prog_lab.set_text(&format!(
                        "Scanning… {files} file{plural} · {}",
                        fmt_bytes(bytes)
                    ));
                }
                ScanMsg::Done { id, res } => {
                    finish_scan(&w_recv, id, res);
                    break;
                }
            }
        }
    });
}

fn finish_scan(
    weak_self: &std::rc::Weak<RefCell<StorageInner>>,
    sid: u64,
    res: Result<DiskScanResult, String>,
) {
    let Some(st_rc) = weak_self.upgrade() else {
        return;
    };
    let (pending, toast_msg) = {
        let mut st = st_rc.borrow_mut();
        if st.destroyed || st.scan_seq.load(Ordering::SeqCst) != sid {
            return;
        }
        let was_cancelled = st
            .cancel_flag
            .take()
            .is_some_and(|f| f.load(Ordering::SeqCst));
        st.set_scanning_ui(false);
        let pending = st.pending_folder.take();
        if let Some(ref next) = pending {
            (Some(next.clone()), None)
        } else {
            match res {
                Ok(scan) => {
                    if was_cancelled || scan.cancelled {
                        (None, Some("Scan cancelled".to_string()))
                    } else {
                        st.dmap.clear();
                        st.scan_result = None;
                        let arc_res = Arc::new(scan);
                        let apparent = st.apparent;
                        st.dmap.set_tree(Arc::clone(&arc_res), 0, apparent);
                        st.view_idx = 0;
                        st.list_offset = 0;
                        st.scan_result = Some(Arc::clone(&arc_res));
                        st.refresh_analyzer(weak_self);

                        let mut omissions = Vec::new();
                        if arc_res.skipped_count > 0 {
                            let u = if arc_res.skipped_count == 1 {
                                "unreadable entry"
                            } else {
                                "unreadable entries"
                            };
                            omissions.push(format!("{} {u}", arc_res.skipped_count));
                        }
                        if arc_res.mounts_crossed > 0 {
                            let m = if arc_res.mounts_crossed == 1 {
                                "mount point"
                            } else {
                                "mount points"
                            };
                            omissions.push(format!("{} {m}", arc_res.mounts_crossed));
                        }
                        if !omissions.is_empty() {
                            st.scan_note
                                .set_text(&format!("Skipped {}.", omissions.join(" and ")));
                            st.scan_note.set_visible(true);
                        }
                        let root_sz = st.metric(&arc_res, 0);
                        (
                            None,
                            Some(format!("Scan finished · {}", fmt_bytes(root_sz))),
                        )
                    }
                }
                Err(err) => (None, Some(err)),
            }
        }
    };

    asusius_sys::mem::trim_heap();
    if let Some(msg) = toast_msg {
        if let Some(st_rc) = weak_self.upgrade() {
            (st_rc.borrow().ctx.toast)(&msg);
        }
    }
    if let Some(next_folder) = pending {
        start_scan(weak_self, &next_folder);
    }
}

fn open_browse_dialog(weak_self: &std::rc::Weak<RefCell<StorageInner>>) {
    let Some(st_rc) = weak_self.upgrade() else {
        return;
    };
    let (window, cur_folder) = {
        let st = st_rc.borrow();
        (st.ctx.window.clone(), st.folder.clone())
    };
    let dlg = gtk4::FileDialog::builder()
        .title("Choose a folder to analyse")
        .build();
    if !cur_folder.is_empty() {
        dlg.set_initial_folder(Some(&gio::File::for_path(&cur_folder)));
    }
    let w_cb = weak_self.clone();
    dlg.select_folder(Some(&window), gio::Cancellable::NONE, move |res| {
        if let Ok(file) = res {
            if let Some(path) = file.path() {
                start_scan(&w_cb, &path.to_string_lossy());
            }
        }
    });
}

fn prompt_trash(weak_self: &std::rc::Weak<RefCell<StorageInner>>, idx: usize) {
    let Some(st_rc) = weak_self.upgrade() else {
        return;
    };
    let (window, res_arc, path, root_path, dev_ino) = {
        let st = st_rc.borrow();
        if st.destroyed {
            return;
        }
        let Some(ref res) = st.scan_result else {
            return;
        };
        if !trash_allowed_for(res, idx) {
            return;
        }
        if idx >= res.nodes.len() {
            return;
        }
        let node_path = res.node_path(idx);
        let meta = fs::symlink_metadata(&node_path).ok();
        let id = meta.map(|m| (m.dev(), m.ino()));
        (
            st.ctx.window.clone(),
            Arc::clone(res),
            node_path,
            res.root.clone(),
            id,
        )
    };

    let w_yes = weak_self.clone();
    confirm_dialog(
        &window,
        "Move to Trash?",
        &format!("{path} and its contents will be moved to the Trash."),
        "Move to Trash",
        true,
        move || {
            let Some(st_rc) = w_yes.upgrade() else {
                return;
            };
            {
                let st = st_rc.borrow();
                if st.destroyed
                    || st
                        .scan_result
                        .as_ref()
                        .is_none_or(|cur| !Arc::ptr_eq(cur, &res_arc))
                {
                    return;
                }
            }
            let p_bg = path.clone();
            let (tx, rx) = async_channel::bounded::<Result<(), String>>(1);
            std::thread::Builder::new()
                .name("asusius-trash".into())
                .spawn(move || {
                    let r = (|| -> Result<(), String> {
                        if is_protected_path(&p_bg) {
                            return Err("This location cannot be moved to the Trash.".into());
                        }
                        let canon = fs::canonicalize(&p_bg).map_err(|e| e.to_string())?;
                        if canon != Path::new(&p_bg) {
                            return Err("Refusing to trash symlink or non-canonical path.".into());
                        }
                        let meta = fs::symlink_metadata(&p_bg).map_err(|e| e.to_string())?;
                        let uid = rustix::process::getuid().as_raw();
                        if !meta.is_dir()
                            || meta.uid() != uid
                            || dev_ino.is_some_and(|id| (meta.dev(), meta.ino()) != id)
                        {
                            return Err(
                                "The selected folder changed or is owned by another user.".into()
                            );
                        }
                        gio::File::for_path(&p_bg)
                            .trash(gio::Cancellable::NONE)
                            .map_err(|e| e.to_string())
                    })();
                    let _ = tx.send_blocking(r);
                })
                .ok();

            let w_done = w_yes.clone();
            let res_chk = Arc::clone(&res_arc);
            let root_rescan = root_path.clone();
            glib::MainContext::default().spawn_local(async move {
                if let Ok(outcome) = rx.recv().await {
                    let Some(st_rc) = w_done.upgrade() else {
                        return;
                    };
                    let (toast_fn, should_rescan) = {
                        let st = st_rc.borrow();
                        if st.destroyed {
                            return;
                        }
                        let same = st
                            .scan_result
                            .as_ref()
                            .is_some_and(|cur| Arc::ptr_eq(cur, &res_chk))
                            && !st.scanning;
                        (Rc::clone(&st.ctx.toast), same)
                    };
                    match outcome {
                        Ok(()) => {
                            (toast_fn)("Moved to Trash");
                            if should_rescan {
                                start_scan(&w_done, &root_rescan);
                            }
                        }
                        Err(e) => {
                            (toast_fn)(&e);
                        }
                    }
                }
            });
        },
    );
}

fn normalize_path(raw: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(s) => out.push(s),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        out
    }
}

fn is_protected_path(raw: &str) -> bool {
    let norm = normalize_path(raw);
    let norm_s = norm.to_string_lossy();
    if norm_s == "/" || norm_s == "/home" {
        return true;
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home_norm = normalize_path(&home.to_string_lossy());
        if norm == home_norm {
            return true;
        }
    }
    PROTECTED_SUBTREES.iter().any(|&root| {
        let rp = Path::new(root);
        norm == rp || norm.starts_with(rp)
    })
}

fn is_fake_env() -> bool {
    std::env::var_os("ASUSIUS_FAKE_WORLD").is_some()
        || std::env::var_os("ASUSIUS_FAKE_ROOT").is_some()
        || std::env::var_os("ASUSIUS_FAKE").is_some()
}

fn trash_allowed_for(res: &DiskScanResult, idx: usize) -> bool {
    if idx == 0 || is_fake_env() || idx >= res.nodes.len() {
        return false;
    }
    !is_protected_path(&res.node_path(idx))
}

pub(crate) fn storage_can_park(scanning: bool) -> bool {
    !scanning
}

fn default_folder(snap: Option<&TelemetrySnapshot>) -> String {
    if is_fake_env() {
        if let Some(h) = std::env::var_os("HOME") {
            let p = PathBuf::from(h);
            if p.is_dir() {
                return p.to_string_lossy().into_owned();
            }
        }
    }
    if let Some(s) = snap {
        if s.mounts.iter().any(|m| m.mount_point == "/") {
            return "/".into();
        }
        if let Some(first) = s.mounts.first() {
            return first.mount_point.clone();
        }
    }
    std::env::var_os("HOME")
        .map(|h| h.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".into())
}

fn open_in_files(path: &str) {
    let uri = gio::File::for_path(path).uri();
    let _ = gio::AppInfo::launch_default_for_uri(&uri, None::<&gio::AppLaunchContext>);
}

fn clear_box(container: &impl IsA<gtk4::Widget>) {
    let w: &gtk4::Widget = container.as_ref();
    if let Some(fb) = w.downcast_ref::<gtk4::FlowBox>() {
        while let Some(c) = fb.first_child() {
            fb.remove(&c);
        }
    } else if let Some(bx) = w.downcast_ref::<gtk4::Box>() {
        while let Some(c) = bx.first_child() {
            bx.remove(&c);
        }
    }
}

fn format_mtime(mtime: u64) -> String {
    if mtime == 0 {
        return "–".into();
    }
    glib::DateTime::from_unix_local(mtime as i64)
        .ok()
        .and_then(|dt| dt.format("%Y-%m-%d").ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "–".into())
}

fn root_label(root_path: &str) -> String {
    let trimmed = root_path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".into()
    } else {
        Path::new(trimmed)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".into())
    }
}

pub struct StoragePage {
    root: gtk4::ScrolledWindow,
    header_box: gtk4::Box,
    inner: Rc<RefCell<StorageInner>>,
}

impl StoragePage {
    pub fn new(ctx: PageContext) -> Self {
        let body = gtk4::Box::new(gtk4::Orientation::Vertical, 16);

        let (header_box, _title_lbl, sub_lbl, _pills) = hero_header("Storage", "");
        body.append(&header_box);

        let drive_switcher = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        drive_switcher.set_visible(false);
        body.append(&drive_switcher);

        let disks_box = gtk4::Box::new(gtk4::Orientation::Vertical, 16);
        body.append(&disks_box);

        // File systems panel (mounts & capacity overview)
        let scan_folder_btn = gtk4::Button::with_label("Analyse folder…");
        scan_folder_btn.set_tooltip_text(Some("Choose a folder and analyse disk usage"));
        scan_folder_btn.add_css_class("flat");
        scan_folder_btn.set_valign(gtk4::Align::Center);
        let (fs_panel, _) = monitor_panel("File systems", None, Some(scan_folder_btn.upcast_ref()));
        let fs_rows_box = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        let fs_empty = monitor_note("No block-device file systems mounted.");
        fs_empty.set_visible(false);
        fs_panel.append(&fs_rows_box);
        body.append(&fs_panel);

        // Disk usage analyser panel
        let scan_btn = action_button(
            "Analyse",
            "suggested-action",
            Some("system-search-symbolic"),
        );
        scan_btn.set_tooltip_text(Some("Analyse disk space in the selected folder"));
        let (analyzer_panel, _) =
            monitor_panel("Disk usage analyser", None, Some(scan_btn.upcast_ref()));

        let initial_folder = default_folder(ctx.hub.latest_telemetry().as_ref());
        let folder_list = gtk4::ListBox::new();
        folder_list.set_selection_mode(gtk4::SelectionMode::None);
        folder_list.add_css_class("boxed-list");
        folder_list.set_focusable(false);

        let folder_row = adw::ActionRow::new();
        folder_row.set_title(&esc(&initial_folder));
        folder_row.set_title_lines(0);
        folder_row.set_tooltip_text(Some(&initial_folder));
        folder_row.set_subtitle(&esc("Pick any folder to map what is using the space"));
        folder_row.set_subtitle_lines(0);
        folder_row.add_prefix(&gtk4::Image::from_icon_name("folder-open-symbolic"));

        let browse_btn = gtk4::Button::with_label("Browse…");
        browse_btn.set_tooltip_text(Some("Choose a folder to analyse"));
        browse_btn.add_css_class("flat");
        browse_btn.set_valign(gtk4::Align::Center);
        folder_row.add_suffix(&browse_btn);
        folder_list.append(&folder_row);
        analyzer_panel.append(&folder_list);

        // Breadcrumbs row
        let crumbs_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let up_btn = gtk4::Button::from_icon_name("go-up-symbolic");
        a11y_name(&up_btn, "Up one level");
        up_btn.set_tooltip_text(Some("Up one level (Backspace on the map)"));
        up_btn.set_valign(gtk4::Align::Center);
        crumbs_row.append(&up_btn);

        let crumbs_flow = gtk4::FlowBox::new();
        crumbs_flow.set_selection_mode(gtk4::SelectionMode::None);
        crumbs_flow.set_homogeneous(false);
        crumbs_flow.set_column_spacing(2);
        crumbs_flow.set_row_spacing(2);
        crumbs_flow.set_max_children_per_line(24);
        crumbs_flow.add_css_class("disk-crumbs");
        crumbs_flow.set_hexpand(true);
        crumbs_flow.set_valign(gtk4::Align::Center);
        crumbs_row.append(&crumbs_flow);
        crumbs_row.set_visible(false);
        analyzer_panel.append(&crumbs_row);

        // Units (Disk / Apparent) & Mode (Treemap / Rings) toggles
        let toggles_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        toggles_row.set_visible(false);
        let units_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        units_box.add_css_class("linked");
        let units_disk = gtk4::ToggleButton::with_label("Disk");
        units_disk.set_active(true);
        units_disk.set_tooltip_text(Some("On-disk bytes (sparse files count less)"));
        let units_app = gtk4::ToggleButton::with_label("Apparent");
        units_app.set_group(Some(&units_disk));
        units_app.set_tooltip_text(Some("Real byte counts of the file contents"));
        units_box.append(&units_disk);
        units_box.append(&units_app);

        let mode_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        mode_box.add_css_class("linked");
        let mode_tree = gtk4::ToggleButton::with_label("Treemap");
        mode_tree.set_active(true);
        mode_tree.set_tooltip_text(Some("Nested rectangles, area = size"));
        let mode_rings = gtk4::ToggleButton::with_label("Rings");
        mode_rings.set_group(Some(&mode_tree));
        mode_rings.set_tooltip_text(Some("Sunburst wedges around the folder size"));
        mode_box.append(&mode_tree);
        mode_box.append(&mode_rings);

        toggles_row.append(&units_box);
        toggles_row.append(&mode_box);
        analyzer_panel.append(&toggles_row);

        // Live progress strip
        let strip = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let prog_lab = gtk4::Label::new(Some("Scanning…"));
        prog_lab.add_css_class("stat-sub");
        prog_lab.set_xalign(0.0);
        prog_lab.set_hexpand(true);
        prog_lab.set_wrap(true);
        prog_lab.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        strip.append(&prog_lab);

        let cancel_btn = gtk4::Button::from_icon_name("process-stop-symbolic");
        a11y_name(&cancel_btn, "Cancel the scan");
        cancel_btn.set_tooltip_text(Some("Cancel the scan"));
        cancel_btn.set_valign(gtk4::Align::Center);
        strip.append(&cancel_btn);
        strip.set_visible(false);
        analyzer_panel.append(&strip);

        let scan_note = monitor_note("");
        scan_note.set_visible(false);
        analyzer_panel.append(&scan_note);

        // Mid box: DiskUsageChart + paginated synced folder table
        let mid_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        mid_box.set_homogeneous(true);
        let dmap = DiskUsageChart::new(|_| {});
        dmap.widget().set_content_height(SCAN_HEIGHT_WIDE);
        dmap.widget().set_valign(gtk4::Align::Start);
        mid_box.append(dmap.widget());

        let list_wrap = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        list_wrap.set_size_request(LIST_WIDE_MIN_W, -1);
        list_wrap.set_valign(gtk4::Align::Start);

        let col_sizes = ColumnSizes::new();
        let head_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        head_box.add_css_class("disk-map-head");
        let h_folder = gtk4::Label::new(Some("Folder"));
        h_folder.add_css_class("stat-caption");
        h_folder.set_xalign(0.0);
        h_folder.set_hexpand(true);
        h_folder.set_wrap(true);
        h_folder.set_wrap_mode(gtk4::pango::WrapMode::WordChar);

        let h_share = gtk4::Label::new(Some("Share"));
        h_share.add_css_class("stat-caption");
        let h_size = gtk4::Label::new(Some("Size"));
        h_size.add_css_class("stat-caption");
        h_size.set_xalign(1.0);
        let head_items = gtk4::Label::new(Some("Items"));
        head_items.add_css_class("stat-caption");
        head_items.set_xalign(1.0);
        let head_mod = gtk4::Label::new(Some("Modified"));
        head_mod.add_css_class("stat-caption");
        head_mod.set_xalign(1.0);
        let h_actions = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        h_actions.set_width_request(MENU_W);

        col_sizes.share.add_widget(&h_share);
        col_sizes.size.add_widget(&h_size);
        col_sizes.items.add_widget(&head_items);
        col_sizes.mod_date.add_widget(&head_mod);
        col_sizes.actions.add_widget(&h_actions);

        head_box.append(&h_folder);
        head_box.append(&h_share);
        head_box.append(&h_size);
        head_box.append(&head_items);
        head_box.append(&head_mod);
        head_box.append(&h_actions);

        let list_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        list_box.append(&head_box);
        let list_note = monitor_note("Scan a folder to list its folders.");
        list_box.append(&list_note);
        list_wrap.append(&list_box);

        let list_nav = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let prev_btn = gtk4::Button::with_label("Previous");
        let next_btn = gtk4::Button::with_label("Next");
        list_nav.append(&prev_btn);
        list_nav.append(&next_btn);
        list_nav.set_visible(false);
        list_wrap.append(&list_nav);
        mid_box.append(&list_wrap);
        analyzer_panel.append(&mid_box);

        let hogs_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        hogs_box.set_visible(false);
        analyzer_panel.append(&hogs_box);

        let buckets_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        buckets_box.set_visible(false);
        analyzer_panel.append(&buckets_box);

        body.append(&analyzer_panel);

        body.append(&monitor_note(
            "Rates come from /proc/diskstats (512-byte sectors) over the sampling interval; busy is the share of time the device had I/O in flight.",
        ));

        let inner = Rc::new(RefCell::new(StorageInner {
            ctx,
            sub_lbl,
            disks_box,
            drive_switcher,
            selected_drive: None,
            switcher_key: Vec::new(),
            drives: BTreeMap::new(),
            fs_rows_box,
            fs_slots: BTreeMap::new(),
            fs_empty,
            fs_key: None,
            scan_btn: scan_btn.clone(),
            folder_row,
            crumbs_row,
            up_btn: up_btn.clone(),
            crumbs_flow,
            toggles_row,
            units_disk: units_disk.clone(),
            units_app: units_app.clone(),
            mode_tree: mode_tree.clone(),
            mode_rings: mode_rings.clone(),
            strip,
            prog_lab,
            scan_note,
            mid_box,
            dmap: dmap.clone(),
            list_wrap,
            list_box,
            head_items,
            head_mod,
            list_note,
            list_nav,
            prev_btn: prev_btn.clone(),
            next_btn: next_btn.clone(),
            col_sizes,
            folder_rows: Vec::new(),
            row_for_idx: BTreeMap::new(),
            sel_row: None,
            hogs_box,
            buckets_box,
            folder: initial_folder,
            scanning: false,
            scan_seq: Arc::new(AtomicU64::new(0)),
            cancel_flag: None,
            pending_folder: None,
            scan_result: None,
            view_idx: 0,
            apparent: false,
            mode: DiskChartMode::Treemap,
            list_offset: 0,
            level: 0,
            temp_unit: crate::prefs::load_prefs().temp_unit,
            last_snap: None,
            destroyed: false,
        }));

        // Wire DiskUsageChart callbacks using weak refs
        let w_drill = Rc::downgrade(&inner);
        dmap.set_on_drill(move |idx| {
            if let Some(st_rc) = w_drill.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.view_idx = idx;
                st.list_offset = 0;
                st.fill_crumbs();
                st.fill_list(&w_drill);
                st.fill_hogs();
            }
        });

        let w_hov = Rc::downgrade(&inner);
        dmap.set_on_hover(move |opt_idx| {
            if let Some(st_rc) = w_hov.upgrade() {
                let mut st = st_rc.borrow_mut();
                if let Some(prev) = st.sel_row.take() {
                    prev.remove_css_class("disk-map-row-sel");
                }
                if let Some(idx) = opt_idx {
                    if let Some(row) = st.row_for_idx.get(&idx).cloned() {
                        row.add_css_class("disk-map-row-sel");
                        st.sel_row = Some(row);
                    }
                }
            }
        });

        let w_trash = Rc::downgrade(&inner);
        dmap.set_trash_handlers(trash_allowed_for, move |idx| {
            prompt_trash(&w_trash, idx);
        });

        let w_scan = Rc::downgrade(&inner);
        scan_btn.connect_clicked(move |_| {
            if let Some(st_rc) = w_scan.upgrade() {
                let (scanning, folder) = {
                    let st = st_rc.borrow();
                    (st.scanning, st.folder.clone())
                };
                if scanning {
                    st_rc.borrow_mut().cancel_scan();
                } else {
                    start_scan(&w_scan, &folder);
                }
            }
        });

        let w_cancel = Rc::downgrade(&inner);
        cancel_btn.connect_clicked(move |_| {
            if let Some(st_rc) = w_cancel.upgrade() {
                st_rc.borrow_mut().cancel_scan();
            }
        });

        let w_browse1 = Rc::downgrade(&inner);
        browse_btn.connect_clicked(move |_| {
            open_browse_dialog(&w_browse1);
        });

        let w_browse2 = Rc::downgrade(&inner);
        scan_folder_btn.connect_clicked(move |_| {
            open_browse_dialog(&w_browse2);
        });

        let dmap_up = dmap.downgrade();
        up_btn.connect_clicked(move |_| {
            if let Some(d) = dmap_up.upgrade() {
                d.up();
            }
        });

        let w_prev = Rc::downgrade(&inner);
        prev_btn.connect_clicked(move |_| {
            if let Some(st_rc) = w_prev.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.list_offset = st.list_offset.saturating_sub(LIST_PAGE_SIZE);
                st.fill_list(&w_prev);
            }
        });

        let w_next = Rc::downgrade(&inner);
        next_btn.connect_clicked(move |_| {
            if let Some(st_rc) = w_next.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.list_offset = st.list_offset.saturating_add(LIST_PAGE_SIZE);
                st.fill_list(&w_next);
            }
        });

        let w_ud = Rc::downgrade(&inner);
        units_disk.connect_toggled(move |b| {
            if !b.is_active() {
                return;
            }
            if let Some(st_rc) = w_ud.upgrade() {
                let mut st = st_rc.borrow_mut();
                if st.apparent {
                    st.apparent = false;
                    st.dmap.set_apparent(false);
                    st.list_offset = 0;
                    st.refresh_analyzer(&w_ud);
                }
            }
        });

        let w_ua = Rc::downgrade(&inner);
        units_app.connect_toggled(move |b| {
            if !b.is_active() {
                return;
            }
            if let Some(st_rc) = w_ua.upgrade() {
                let mut st = st_rc.borrow_mut();
                if !st.apparent {
                    st.apparent = true;
                    st.dmap.set_apparent(true);
                    st.list_offset = 0;
                    st.refresh_analyzer(&w_ua);
                }
            }
        });

        let w_mt = Rc::downgrade(&inner);
        mode_tree.connect_toggled(move |b| {
            if !b.is_active() {
                return;
            }
            if let Some(st_rc) = w_mt.upgrade() {
                let mut st = st_rc.borrow_mut();
                if st.mode != DiskChartMode::Treemap {
                    st.mode = DiskChartMode::Treemap;
                    st.dmap.set_mode(DiskChartMode::Treemap);
                }
            }
        });

        let w_mr = Rc::downgrade(&inner);
        mode_rings.connect_toggled(move |b| {
            if !b.is_active() {
                return;
            }
            if let Some(st_rc) = w_mr.upgrade() {
                let mut st = st_rc.borrow_mut();
                if st.mode != DiskChartMode::Rings {
                    st.mode = DiskChartMode::Rings;
                    st.dmap.set_mode(DiskChartMode::Rings);
                }
            }
        });

        Self {
            root: monitor_scroll_page(&body),
            header_box,
            inner,
        }
    }
}

impl StoragePage {
    fn cleanup(&self) {
        let mut st = self.inner.borrow_mut();
        if st.destroyed {
            return;
        }
        st.destroyed = true;
        st.cancel_scan();
        st.clear_list_rows();
        clear_box(&st.crumbs_flow);
        clear_box(&st.hogs_box);
        clear_box(&st.buckets_box);
        for (_, dp) in std::mem::take(&mut st.drives) {
            st.disks_box.remove(&dp.panel);
        }
        for (_, slot) in std::mem::take(&mut st.fs_slots) {
            st.fs_rows_box.remove(&slot.row);
        }
        st.dmap.clear();
        st.scan_result = None;
        st.last_snap = None;
        st.fs_key = None;
        drop(st);
        asusius_sys::mem::trim_heap();
    }
}

impl Drop for StoragePage {
    fn drop(&mut self) {
        self.cleanup();
    }
}

impl PageWidget for StoragePage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn can_park(&self) -> bool {
        storage_can_park(self.inner.borrow().scanning)
    }

    fn on_disposed(&mut self) {
        self.cleanup();
    }

    fn save_state(&self) -> Option<serde_json::Value> {
        let st = self.inner.borrow();
        let mode = match st.mode {
            DiskChartMode::Treemap => "treemap",
            DiskChartMode::Rings => "rings",
        };
        Some(serde_json::json!({
            "folder": st.folder,
            "apparent": st.apparent,
            "mode": mode,
        }))
    }

    fn restore_state(&mut self, state: serde_json::Value) {
        let Some(obj) = state.as_object() else {
            return;
        };
        let (folder_opt, apparent_opt, mode_opt) = (
            obj.get("folder")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            obj.get("apparent").and_then(|v| v.as_bool()),
            obj.get("mode").and_then(|v| v.as_str()),
        );
        let (units_btn, mode_btn) = {
            let mut st = self.inner.borrow_mut();
            if let Some(folder) = folder_opt {
                st.folder = folder;
                st.update_folder_row();
            }
            let ub = apparent_opt.map(|app| {
                st.apparent = app;
                st.dmap.set_apparent(app);
                if app {
                    st.units_app.clone()
                } else {
                    st.units_disk.clone()
                }
            });
            let mb = mode_opt.map(|m| {
                let dm = if m == "rings" {
                    DiskChartMode::Rings
                } else {
                    DiskChartMode::Treemap
                };
                st.mode = dm;
                st.dmap.set_mode(dm);
                match dm {
                    DiskChartMode::Treemap => st.mode_tree.clone(),
                    DiskChartMode::Rings => st.mode_rings.clone(),
                }
            });
            (ub, mb)
        };
        if let Some(b) = units_btn {
            b.set_active(true);
        }
        if let Some(b) = mode_btn {
            b.set_active(true);
        }
    }

    fn on_shown(&mut self) {
        let w = Rc::downgrade(&self.inner);
        let mut st = self.inner.borrow_mut();
        st.sync_drive_charts();
        let snap = st
            .last_snap
            .clone()
            .or_else(|| st.ctx.hub.latest_telemetry());
        if let Some(s) = snap {
            st.apply_snapshot(&s, &w);
            st.last_snap = Some(s);
        }
    }

    fn on_hidden(&mut self) {
        let mut st = self.inner.borrow_mut();
        if st.scanning {
            st.cancel_scan();
        }
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        let w = Rc::downgrade(&self.inner);
        let mut st = self.inner.borrow_mut();
        st.temp_unit = temp_unit.to_string();
        st.last_snap = Some(snap.clone());
        st.apply_snapshot(snap, &w);
    }

    fn on_temp_unit_changed(&mut self, unit: &str) {
        let w = Rc::downgrade(&self.inner);
        let mut st = self.inner.borrow_mut();
        st.temp_unit = unit.to_string();
        if let Some(snap) = st.last_snap.clone() {
            st.apply_snapshot(&snap, &w);
        }
    }

    fn on_breakpoint(&mut self, level: u8) {
        self.header_box.set_orientation(if level >= 2 {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        let mut st = self.inner.borrow_mut();
        st.level = level;
        st.apply_level();
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        if let GuiEvent::DiskScanDone(res) = ev {
            let sid = self.inner.borrow().scan_seq.load(Ordering::SeqCst);
            let w = Rc::downgrade(&self.inner);
            finish_scan(&w, sid, res.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_can_park_allows_parking_after_scan_completes() {
        assert!(storage_can_park(false));
        assert!(!storage_can_park(true));
    }

    #[test]
    fn protected_paths_and_trash_guard() {
        assert!(is_protected_path("/"));
        assert!(is_protected_path("/home"));
        assert!(is_protected_path("/usr/bin"));
        assert!(!is_protected_path("/tmp/some-user-cache-dir"));
        let td = tempfile::tempdir().unwrap();
        let scan = asusius_sys::disk::scan_disk(td.path(), None).unwrap();
        assert!(!trash_allowed_for(&scan, 0));
        assert!(!trash_allowed_for(&scan, 999));
    }

    #[test]
    fn parent_block_device_and_treemap_contrast_helpers() {
        assert_eq!(
            parent_block_device("/dev/nvme0n1p2").as_deref(),
            Some("nvme0n1")
        );
        assert_eq!(
            parent_block_device("/dev/nvme1n1p1").as_deref(),
            Some("nvme1n1")
        );
        assert_eq!(
            parent_block_device("/dev/mmcblk0p3").as_deref(),
            Some("mmcblk0")
        );
        assert_eq!(parent_block_device("/dev/sda1").as_deref(), Some("sda"));
        assert_eq!(parent_block_device("/dev/vda2").as_deref(), Some("vda"));
        assert_eq!(parent_block_device("tmpfs"), None);
        assert!((crate::widgets::treemap_blend_factor(1) - 0.91).abs() < 1e-9);
        assert!((crate::widgets::treemap_blend_factor(2) - 0.65).abs() < 1e-9);
    }
}
