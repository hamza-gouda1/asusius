// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Memory monitor page: pre-seeded 6-minute history, PSI, zram/zswap, top apps.

use asusius_sys::procs::ProcEntry;
use asusius_sys::sampler::{AppMemoryRow, TelemetrySnapshot};
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::charts::{Chart, ChartConfig, ChartSeriesSpec, Meter};
use crate::pages::{esc, kpi_card, monitor_scroll_page, pill_label, PageContext};
use crate::shell::PageWidget;
use crate::viewmodels::fmt_bytes;

pub struct MemoryPage {
    root: gtk4::ScrolledWindow,
    used_val: gtk4::Label,
    used_sub: gtk4::Label,
    cache_val: gtk4::Label,
    cache_sub: gtk4::Label,
    swap_val: gtk4::Label,
    swap_sub: gtk4::Label,
    psi_val: gtk4::Label,
    psi_sub: gtk4::Label,
    meter: Meter,
    chart: Chart,
    breakdown_row: adw::ActionRow,
    zram_row: adw::ActionRow,
    app_rows: Vec<(adw::ActionRow, gtk4::Label)>,
    hub: std::rc::Rc<crate::runtime::GuiBackendHub>,
    seeded: bool,
}

impl MemoryPage {
    pub fn new(ctx: PageContext) -> Self {
        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 12);

        let kpis = gtk4::FlowBox::new();
        kpis.set_selection_mode(gtk4::SelectionMode::None);
        kpis.set_homogeneous(true);
        kpis.set_min_children_per_line(1);
        kpis.set_max_children_per_line(4);
        kpis.set_column_spacing(10);
        kpis.set_row_spacing(10);

        let (c1, used_val, used_sub) = kpi_card("Used RAM", "–", "Loading…");
        let (c2, cache_val, cache_sub) = kpi_card("Cached + Buffers", "–", "Page cache");
        let (c3, swap_val, swap_sub) = kpi_card("Swap", "–", "Total swap");
        let (c4, psi_val, psi_sub) = kpi_card("Pressure (PSI)", "–", "Swap I/O");
        for c in [&c1, &c2, &c3, &c4] {
            kpis.insert(c, -1);
        }
        root_box.append(&kpis);

        let meter_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        meter_box.add_css_class("monitor-panel");
        let meter = Meter::new(420, 10);
        let chart = Chart::new(
            ChartConfig {
                window_s: 360.0,
                sample_interval_s: 1.0,
                ..ChartConfig::default()
            },
            vec![
                ChartSeriesSpec::new("Used %", "primary", true, false),
                ChartSeriesSpec::new("Swap %", "gold", false, true),
            ],
            420,
            180,
        );
        meter_box.append(meter.widget());
        meter_box.append(chart.widget());
        root_box.append(&meter_box);

        let details = adw::PreferencesGroup::new();
        details.set_title("Kernel Memory Breakdown");
        let breakdown_row = adw::ActionRow::new();
        breakdown_row.set_title("Anon / File / Slab / Available");
        let zram_row = adw::ActionRow::new();
        zram_row.set_title(&esc("zram & zswap Compression"));
        details.add(&breakdown_row);
        details.add(&zram_row);
        root_box.append(&details);

        let apps_grp = adw::PreferencesGroup::new();
        apps_grp.set_title("Top Memory Consumers (Apps)");
        let mut app_rows = Vec::with_capacity(12);
        for _ in 0..12 {
            let row = adw::ActionRow::new();
            row.set_visible(false);
            let p = pill_label("0 B", "dim");
            row.add_suffix(&p);
            apps_grp.add(&row);
            app_rows.push((row, p));
        }
        root_box.append(&apps_grp);

        Self {
            root: monitor_scroll_page(&root_box),
            used_val,
            used_sub,
            cache_val,
            cache_sub,
            swap_val,
            swap_sub,
            psi_val,
            psi_sub,
            meter,
            chart,
            breakdown_row,
            zram_row,
            app_rows,
            hub: std::rc::Rc::clone(&ctx.hub),
            seeded: false,
        }
    }
}

impl PageWidget for MemoryPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_static_info(&mut self, info: &asusius_sys::sampler::StaticSystemInfo) {
        if self.seeded || info.mem_total_bytes == 0 {
            return;
        }
        self.seeded = true;
        let total = info.mem_total_bytes as f64;
        let swap_total = info.swap_total_bytes.max(1) as f64;
        for slot in self.hub.mem_history_snapshot() {
            let pct = ((slot.used_bytes as f64) / total * 100.0).clamp(0.0, 100.0);
            let spct = if info.swap_total_bytes > 0 {
                ((slot.swap_used_bytes as f64) / swap_total * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            };
            self.chart.push_values(slot.ts, &[pct, spct]);
        }
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, _temp_unit: &str) {
        let pct = snap.mem.used_pct();
        self.used_val.set_text(&fmt_bytes(snap.mem.used_bytes));
        self.used_sub
            .set_text(&format!("{pct:.0}% of {}", fmt_bytes(snap.mem.total_bytes)));
        self.cache_val
            .set_text(&fmt_bytes(snap.mem.cached_bytes + snap.mem.buffers_bytes));
        self.cache_sub.set_text(&format!(
            "Cached {} · Buffers {}",
            fmt_bytes(snap.mem.cached_bytes),
            fmt_bytes(snap.mem.buffers_bytes)
        ));
        self.swap_val.set_text(&fmt_bytes(snap.mem.swap_used_bytes));
        self.swap_sub
            .set_text(&format!("of {}", fmt_bytes(snap.mem.swap_total_bytes)));
        self.psi_val.set_text(
            &snap
                .mem
                .psi_some_avg10
                .map(|p| format!("{p:.2}%"))
                .unwrap_or_else(|| "–".into()),
        );
        self.psi_sub.set_text(&format!(
            "in {:.0}/s · out {:.0}/s",
            snap.mem.swap_in_pages_s.unwrap_or(0.0),
            snap.mem.swap_out_pages_s.unwrap_or(0.0)
        ));

        self.meter
            .set_fraction((pct / 100.0).clamp(0.0, 1.0), pct >= 85.0);
        let swap_pct = if snap.mem.swap_total_bytes > 0 {
            (snap.mem.swap_used_bytes as f64) / (snap.mem.swap_total_bytes as f64) * 100.0
        } else {
            0.0
        };
        self.chart.push_values(snap.ts, &[pct, swap_pct]);

        self.breakdown_row.set_subtitle(&esc(&format!(
            "Anon {} · File {} · Slab {} · Avail {}",
            fmt_bytes(snap.mem.active_anon_bytes),
            fmt_bytes(snap.mem.active_file_bytes),
            fmt_bytes(snap.mem.slab_bytes),
            fmt_bytes(snap.mem.available_bytes),
        )));
        self.zram_row.set_subtitle(&esc(&format!(
            "zram {} -> {} · zswap stored {}",
            snap.mem
                .zram_orig_bytes
                .map(fmt_bytes)
                .unwrap_or_else(|| "–".into()),
            snap.mem
                .zram_compr_bytes
                .map(fmt_bytes)
                .unwrap_or_else(|| "–".into()),
            snap.mem
                .zswap_stored_bytes
                .map(fmt_bytes)
                .unwrap_or_else(|| "–".into()),
        )));
    }

    fn on_processes(&mut self, _procs: &[ProcEntry], apps: &[AppMemoryRow]) {
        let mut sorted: Vec<&AppMemoryRow> = apps.iter().collect();
        sorted.sort_by_key(|a| std::cmp::Reverse(a.size_bytes));
        for (i, (row, pill)) in self.app_rows.iter().enumerate() {
            if let Some(app) = sorted.get(i) {
                row.set_title(&esc(&app.app_id));
                let growth = app
                    .growth_bytes
                    .map(|g| {
                        if g >= 0 {
                            format!("+{}", fmt_bytes(g as u64))
                        } else {
                            format!("-{}", fmt_bytes((-g) as u64))
                        }
                    })
                    .unwrap_or_else(|| "0 B".into());
                row.set_subtitle(&esc(&format!("{} proc(s) · Δ {growth}", app.proc_count)));
                pill.set_text(&fmt_bytes(app.size_bytes));
                row.set_visible(true);
            } else {
                row.set_visible(false);
            }
        }
    }
}
