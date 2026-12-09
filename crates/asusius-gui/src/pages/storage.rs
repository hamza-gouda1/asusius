// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Storage monitor & Interactive Disk Space Analyzer page (Treemap + Sunburst + drill-down).

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use asusius_sys::disk::{DiskScanResult, BUCKETS};
use asusius_sys::sampler::TelemetrySnapshot;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::charts::{Chart, ChartConfig, ChartSeriesSpec, Meter};
use crate::pages::{
    action_button, clear_pref_group_rows, esc, monitor_scroll_page, pill_label, PageContext,
};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_bytes, fmt_rate_bps, fmt_temp};
use crate::widgets::{DiskChartMode, DiskSliceItem, DiskUsageChart, WeakDiskUsageChart};

pub struct StoragePage {
    root: gtk4::ScrolledWindow,
    ctx: PageContext,
    io_chart: Chart,
    mounts_grp: adw::PreferencesGroup,
    mount_rows: Vec<(adw::ActionRow, Meter, gtk4::Label)>,
    scan_status: gtk4::Label,
    scan_btn: gtk4::Button,
    cancel_btn: gtk4::Button,
    up_btn: gtk4::Button,
    crumb_lbl: gtk4::Label,
    disk_chart: DiskUsageChart,
    scan_result: Rc<RefCell<Option<DiskScanResult>>>,
    cur_node: Rc<RefCell<usize>>,
    files_grp: adw::PreferencesGroup,
    file_rows: Vec<gtk4::Widget>,
    buckets_grp: adw::PreferencesGroup,
    bucket_rows: Vec<gtk4::Widget>,
}

impl StoragePage {
    pub fn new(ctx: PageContext) -> Self {
        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 12);

        // Live Disk I/O chart
        let io_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        io_box.add_css_class("monitor-panel");
        let io_hdr = gtk4::Label::new(Some("Block Device Throughput (MiB/s)"));
        io_hdr.add_css_class("heading");
        io_hdr.set_xalign(0.0);
        let io_chart = Chart::new(
            ChartConfig {
                sample_interval_s: 0.5,
                y_fixed: None,
                y_floor: Some(0.0),
                min_span: 5.0,
                unit_suffix: " MiB/s".into(),
                ..ChartConfig::default()
            },
            vec![
                ChartSeriesSpec::new("Read", "sage", true, false),
                ChartSeriesSpec::new("Write", "gold", false, true),
            ],
            420,
            160,
        );
        io_box.append(&io_hdr);
        io_box.append(io_chart.widget());
        root_box.append(&io_box);

        // Pre-built mount pool (up to 8 mounts, zero allocation per tick)
        let mounts_grp = adw::PreferencesGroup::new();
        mounts_grp.set_title(&esc("Filesystems & Drives"));
        let mut mount_rows = Vec::with_capacity(8);
        for _ in 0..8 {
            let row = adw::ActionRow::new();
            row.set_visible(false);
            let m = Meter::new(100, 6);
            let p = pill_label("–", "dim");
            row.add_suffix(m.widget());
            row.add_suffix(&p);
            mounts_grp.add(&row);
            mount_rows.push((row, m, p));
        }
        root_box.append(&mounts_grp);

        // Interactive Disk Analyzer card
        let analyzer = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        analyzer.add_css_class("monitor-panel");
        let a_hdr = gtk4::Label::new(Some("Disk Space Analyzer"));
        a_hdr.add_css_class("heading");
        a_hdr.set_xalign(0.0);
        analyzer.append(&a_hdr);

        let a_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let home_dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let path_entry = gtk4::Entry::new();
        path_entry.set_text(&home_dir.to_string_lossy());
        path_entry.set_width_chars(8);
        path_entry.set_hexpand(true);

        let scan_btn = action_button(
            "Scan",
            "suggested-action",
            Some("folder-saved-search-symbolic"),
        );
        let cancel_btn = action_button(
            "Cancel",
            "destructive-action",
            Some("process-stop-symbolic"),
        );
        cancel_btn.set_sensitive(false);

        let treemap_btn = gtk4::ToggleButton::with_label("Treemap");
        treemap_btn.set_active(true);
        let sunburst_btn = gtk4::ToggleButton::with_label("Sunburst");
        sunburst_btn.set_group(Some(&treemap_btn));
        let mode_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        mode_box.add_css_class("linked");
        mode_box.append(&treemap_btn);
        mode_box.append(&sunburst_btn);

        a_bar.append(&path_entry);
        a_bar.append(&scan_btn);
        a_bar.append(&cancel_btn);
        analyzer.append(&a_bar);

        let nav_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let up_btn = action_button("Up", "", Some("go-up-symbolic"));
        up_btn.set_sensitive(false);
        let scan_status = pill_label("Idle", "dim");
        let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        nav_bar.append(&mode_box);
        nav_bar.append(&up_btn);
        nav_bar.append(&spacer);
        nav_bar.append(&scan_status);
        analyzer.append(&nav_bar);

        let crumb_lbl = gtk4::Label::new(Some("Choose a directory and click Scan."));
        crumb_lbl.add_css_class("dim-label");
        crumb_lbl.set_xalign(0.0);
        crumb_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        analyzer.append(&crumb_lbl);

        let scan_result: Rc<RefCell<Option<DiskScanResult>>> = Rc::new(RefCell::new(None));
        let cur_node = Rc::new(RefCell::new(0usize));
        let files_grp = adw::PreferencesGroup::new();
        files_grp.set_title(&esc("Subdirectories & Largest Files"));
        let buckets_grp = adw::PreferencesGroup::new();
        buckets_grp.set_title("Category Breakdown");

        let sr_sel = Rc::clone(&scan_result);
        let cn_sel = Rc::clone(&cur_node);
        let up_sel = up_btn.clone();
        let cr_sel = crumb_lbl.clone();
        let fg_sel = files_grp.clone();
        let bg_sel = buckets_grp.clone();
        let fr_sel: Rc<RefCell<Vec<gtk4::Widget>>> = Rc::new(RefCell::new(Vec::new()));
        let br_sel: Rc<RefCell<Vec<gtk4::Widget>>> = Rc::new(RefCell::new(Vec::new()));
        let chart_holder: Rc<RefCell<Option<WeakDiskUsageChart>>> = Rc::new(RefCell::new(None));

        let fr_c = Rc::clone(&fr_sel);
        let br_c = Rc::clone(&br_sel);
        let ch_c = Rc::clone(&chart_holder);
        let disk_chart = DiskUsageChart::new(glib::clone!(
            #[weak]
            up_sel,
            #[weak]
            cr_sel,
            #[weak]
            fg_sel,
            #[weak]
            bg_sel,
            move |child_idx| {
                let guard = sr_sel.borrow();
                let Some(ref res) = *guard else {
                    return;
                };
                let cur = *cn_sel.borrow();
                if let Some(node) = res.nodes.get(cur) {
                    if let Some(&target_idx) = node.children.get(child_idx) {
                        *cn_sel.borrow_mut() = target_idx;
                        if let Some(dc) = ch_c.borrow().as_ref().and_then(|w| w.upgrade()) {
                            populate_dir_view(
                                res,
                                target_idx,
                                &dc,
                                &up_sel,
                                &cr_sel,
                                &fg_sel,
                                &mut fr_c.borrow_mut(),
                                &bg_sel,
                                &mut br_c.borrow_mut(),
                            );
                        }
                    }
                }
            }
        ));
        *chart_holder.borrow_mut() = Some(disk_chart.downgrade());
        analyzer.append(disk_chart.widget());
        root_box.append(&analyzer);
        root_box.append(&buckets_grp);
        root_box.append(&files_grp);

        let dc1 = disk_chart.clone();
        treemap_btn.connect_toggled(move |b| {
            if b.is_active() {
                dc1.set_mode(DiskChartMode::Treemap);
            }
        });
        let dc2 = disk_chart.clone();
        sunburst_btn.connect_toggled(move |b| {
            if b.is_active() {
                dc2.set_mode(DiskChartMode::Rings);
            }
        });

        let hub_s = Rc::clone(&ctx.hub);
        scan_btn.connect_clicked(glib::clone!(
            #[weak]
            cancel_btn,
            #[weak]
            scan_status,
            #[weak]
            path_entry,
            move |sb| {
                let p = PathBuf::from(path_entry.text().as_str());
                sb.set_sensitive(false);
                cancel_btn.set_sensitive(true);
                scan_status.set_text("Scanning…");
                hub_s.send(GuiCommand::StartDiskScan(p));
            }
        ));

        let hub_c = Rc::clone(&ctx.hub);
        cancel_btn.connect_clicked(glib::clone!(
            #[weak]
            scan_status,
            move |cb_c| {
                cb_c.set_sensitive(false);
                scan_status.set_text("Cancelling…");
                hub_c.send(GuiCommand::CancelDiskScan);
            }
        ));

        let sr_up = Rc::clone(&scan_result);
        let cn_up = Rc::clone(&cur_node);
        let dc_up = disk_chart.downgrade();
        let fr_up = Rc::clone(&fr_sel);
        let br_up = Rc::clone(&br_sel);
        up_btn.connect_clicked(glib::clone!(
            #[weak]
            crumb_lbl,
            #[weak]
            files_grp,
            #[weak]
            buckets_grp,
            move |up_c| {
                let guard = sr_up.borrow();
                let Some(ref res) = *guard else {
                    return;
                };
                let cur = *cn_up.borrow();
                if let Some(p_idx) = res.nodes.get(cur).and_then(|n| n.parent_idx) {
                    *cn_up.borrow_mut() = p_idx;
                    if let Some(dc) = dc_up.upgrade() {
                        populate_dir_view(
                            res,
                            p_idx,
                            &dc,
                            up_c,
                            &crumb_lbl,
                            &files_grp,
                            &mut fr_up.borrow_mut(),
                            &buckets_grp,
                            &mut br_up.borrow_mut(),
                        );
                    }
                }
            }
        ));

        Self {
            root: monitor_scroll_page(&root_box),
            ctx,
            io_chart,
            mounts_grp,
            mount_rows,
            scan_status,
            scan_btn,
            cancel_btn,
            up_btn,
            crumb_lbl,
            disk_chart,
            scan_result,
            cur_node,
            files_grp,
            file_rows: Vec::new(),
            buckets_grp,
            bucket_rows: Vec::new(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn populate_dir_view(
    res: &DiskScanResult,
    idx: usize,
    chart: &DiskUsageChart,
    up_btn: &gtk4::Button,
    crumb_lbl: &gtk4::Label,
    files_grp: &adw::PreferencesGroup,
    file_rows: &mut Vec<gtk4::Widget>,
    buckets_grp: &adw::PreferencesGroup,
    bucket_rows: &mut Vec<gtk4::Widget>,
) {
    let Some(node) = res.nodes.get(idx) else {
        return;
    };
    up_btn.set_sensitive(node.parent_idx.is_some());
    crumb_lbl.set_text(&format!(
        "{} · {} ({} files)",
        node.path,
        fmt_bytes(node.size),
        node.file_count
    ));

    let items: Vec<DiskSliceItem> = node
        .children
        .iter()
        .filter_map(|&ci| {
            res.nodes.get(ci).map(|ch| DiskSliceItem {
                label: ch.name.clone(),
                bytes: ch.size,
                is_dir: true,
            })
        })
        .collect();
    chart.set_items(items);

    clear_pref_group_rows(files_grp, file_rows);
    for &ci in node.children.iter().take(12) {
        if let Some(ch) = res.nodes.get(ci) {
            let r = adw::ActionRow::new();
            r.set_title(&esc(&ch.name));
            r.set_subtitle(&esc(&format!("{} file(s)", ch.file_count)));
            if let Some(ref tag) = ch.reclaimable_tag {
                r.add_suffix(&pill_label(tag, "warn"));
            }
            r.add_suffix(&pill_label(&fmt_bytes(ch.size), "dim"));
            let w: gtk4::Widget = r.upcast();
            files_grp.add(&w);
            file_rows.push(w);
        }
    }
    for tf in node.top_files.iter().take(6) {
        let r = adw::ActionRow::new();
        r.set_title(&esc(&tf.name));
        r.set_subtitle(&esc(&format!("file · {}", tf.bucket)));
        r.add_suffix(&pill_label(&fmt_bytes(tf.size), "dim"));
        let w: gtk4::Widget = r.upcast();
        files_grp.add(&w);
        file_rows.push(w);
    }

    clear_pref_group_rows(buckets_grp, bucket_rows);
    for b in BUCKETS {
        let sz = res.buckets.get(b).copied().unwrap_or(0);
        if sz == 0 {
            continue;
        }
        let r = adw::ActionRow::new();
        r.set_title(&esc(b));
        r.add_suffix(&pill_label(&fmt_bytes(sz), "dim"));
        let w: gtk4::Widget = r.upcast();
        buckets_grp.add(&w);
        bucket_rows.push(w);
    }
}

impl Drop for StoragePage {
    fn drop(&mut self) {
        self.ctx.hub.send(GuiCommand::CancelDiskScan);
    }
}

impl PageWidget for StoragePage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_hidden(&mut self) {
        self.ctx.hub.send(GuiCommand::CancelDiskScan);
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        let read_mibs: f64 = snap.disks.iter().map(|d| d.read_bps).sum::<f64>() / (1024.0 * 1024.0);
        let write_mibs: f64 =
            snap.disks.iter().map(|d| d.write_bps).sum::<f64>() / (1024.0 * 1024.0);
        self.io_chart.push_values(snap.ts, &[read_mibs, write_mibs]);

        let disk_summary: String = snap
            .disks
            .iter()
            .take(3)
            .map(|d| {
                format!(
                    "{}: R {} / W {} ({})",
                    d.name,
                    fmt_rate_bps(d.read_bps),
                    fmt_rate_bps(d.write_bps),
                    fmt_temp(d.temp_c, temp_unit)
                )
            })
            .collect::<Vec<_>>()
            .join(" · ");
        if !disk_summary.is_empty() {
            self.mounts_grp.set_description(Some(&esc(&disk_summary)));
        }

        for (i, (row, meter, pill)) in self.mount_rows.iter().enumerate() {
            if let Some(m) = snap.mounts.get(i) {
                row.set_title(&esc(&m.mount_point));
                row.set_subtitle(&esc(&format!(
                    "{} ({}) · {} free",
                    m.source,
                    m.fs_type,
                    fmt_bytes(m.avail_bytes)
                )));
                let frac = if m.total_bytes > 0 {
                    (m.used_bytes as f64 / m.total_bytes as f64).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                meter.set_fraction(frac, frac >= 0.9);
                pill.set_text(&format!(
                    "{} / {}",
                    fmt_bytes(m.used_bytes),
                    fmt_bytes(m.total_bytes)
                ));
                row.set_visible(true);
            } else {
                row.set_visible(false);
            }
        }
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        if let GuiEvent::DiskScanDone(res) = ev {
            self.scan_btn.set_sensitive(true);
            self.cancel_btn.set_sensitive(false);
            match res {
                Ok(scan) => {
                    self.scan_status
                        .set_text(if scan.cancelled { "Cancelled" } else { "Done" });
                    *self.cur_node.borrow_mut() = 0;
                    populate_dir_view(
                        scan,
                        0,
                        &self.disk_chart,
                        &self.up_btn,
                        &self.crumb_lbl,
                        &self.files_grp,
                        &mut self.file_rows,
                        &self.buckets_grp,
                        &mut self.bucket_rows,
                    );
                    *self.scan_result.borrow_mut() = Some(scan.clone());
                }
                Err(e) => {
                    self.scan_status.set_text("Failed");
                    (self.ctx.toast)(e);
                }
            }
        }
    }
}
