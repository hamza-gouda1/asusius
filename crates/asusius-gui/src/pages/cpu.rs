// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! CPU monitor page at 100% parity with `f532e93:cpu.py`: hero header with hybrid P/E summary,
//! stacked Utilisation 120s chart + 10-cell stat grid + RAPL note, structured Caches stat grid,
//! CoreGrid with P/E legend, and Clock & Temperature 120s charts + 4-cell policy grid.

use asusius_sys::sampler::{CacheLevelInfo, StaticSystemInfo, TelemetrySnapshot};
use gtk4::prelude::*;

use crate::chartmath::SeriesRing;
use crate::charts::{legend_widget, Chart, ChartConfig, ChartSeriesSpec, CoreGrid, CoreGridInfo};
use crate::pages::{
    hero_header, monitor_note, monitor_panel, monitor_scroll_page, stat_grid, PageContext,
};
use crate::prefs::load_prefs;
use crate::runtime::SharedTelemetryStore;
use crate::shell::PageWidget;
use crate::viewmodels::{
    fmt_duration, fmt_mhz, fmt_temp, fmt_watts, human_epp, human_gov, temp_value,
};

const WINDOW_S: f64 = 120.0;

fn fmt_count_rate(v: f64) -> String {
    if !v.is_finite() || v < 0.0 {
        return "–".into();
    }
    if v >= 1_000_000.0 {
        format!("{:.2} M /s", v / 1_000_000.0)
    } else if v >= 1_000.0 {
        format!("{:.1} k /s", v / 1_000.0)
    } else {
        format!("{v:.0} /s")
    }
}

fn fmt_cache_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes >= MIB {
        let m = (bytes as f64) / (MIB as f64);
        if (m - m.round()).abs() < 0.05 {
            format!("{m:.0} MiB")
        } else {
            format!("{m:.1} MiB")
        }
    } else {
        format!("{} KiB", bytes / KIB)
    }
}

fn cpu_vendor_meta(
    model: &str,
    driver: Option<&str>,
) -> (&'static str, &'static str, &'static str) {
    let ml = model.to_ascii_lowercase();
    let dl = driver.unwrap_or("").to_ascii_lowercase();
    let is_amd =
        dl.contains("amd") || ml.contains("amd") || ml.contains("ryzen") || ml.contains("epyc");
    if is_amd {
        let pstate_cap = if dl.contains("amd") {
            "amd-pstate"
        } else {
            "P-state status"
        };
        (
            pstate_cap,
            "k10temp / ACPI package sensor",
            "Package power is unavailable: the kernel restricts energy counters to root or this AMD CPU does not expose powercap / hwmon energy.",
        )
    } else {
        let pstate_cap = if dl.contains("intel") {
            "intel_pstate"
        } else {
            "P-state status"
        };
        (
            pstate_cap,
            "coretemp Package thermal sensor",
            "Package power is not measured: the kernel restricts energy counters to root or this CPU does not expose /sys/class/powercap.",
        )
    }
}

fn find_first_label_in(root: &gtk4::Widget) -> Option<gtk4::Label> {
    let mut stack = vec![root.clone()];
    while let Some(w) = stack.pop() {
        if let Some(lbl) = w.downcast_ref::<gtk4::Label>() {
            return Some(lbl.clone());
        }
        let mut c = w.first_child();
        while let Some(ch) = c {
            c = ch.next_sibling();
            stack.push(ch);
        }
    }
    None
}

fn set_stat_cell_tooltip(val_lbl: &gtk4::Label, tip: &str) {
    if let Some(cell_box) = val_lbl.parent() {
        cell_box.set_tooltip_text(Some(tip));
    }
}

fn set_stat_cell_caption(val_lbl: &gtk4::Label, caption: &str) {
    if let Some(cell_box) = val_lbl.parent() {
        if let Some(cap) = cell_box.first_child().and_downcast::<gtk4::Label>() {
            if cap.text() != caption {
                cap.set_text(caption);
            }
        }
    }
}

pub struct CpuPage {
    root: gtk4::ScrolledWindow,
    ctx: PageContext,
    hero_title: gtk4::Label,
    hero_sub: gtk4::Label,
    util_chart: Chart,
    stat_vals: Vec<gtk4::Label>,
    rapl_note: gtk4::Label,
    caches_panel: gtk4::Box,
    cache_flow: gtk4::FlowBox,
    pe_legend: gtk4::FlowBox,
    core_grid: CoreGrid,
    clock_chart: Chart,
    temp_legend: gtk4::FlowBox,
    temp_chart: Chart,
    policy_vals: Vec<gtk4::Label>,
    temp_unit: String,
    last_static: Option<StaticSystemInfo>,
    last_snap: Option<TelemetrySnapshot>,
    hybrid_detected: bool,
}

impl CpuPage {
    pub fn new(ctx: PageContext) -> Self {
        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
        let temp_unit = load_prefs().temp_unit;

        let (hdr, hero_title, hero_sub, _) = hero_header("Processor", "Loading topology…");
        root_box.append(&hdr);

        // 1. Utilisation panel
        let util_legend = legend_widget(&[
            ("User", "primary", None),
            ("System", "gold", None),
            ("I/O wait", "slate", None),
        ]);
        let (util_panel, _) = monitor_panel(
            "Utilisation",
            None,
            Some(util_legend.upcast_ref::<gtk4::Widget>()),
        );
        let util_chart = Chart::new(
            ChartConfig {
                window_s: WINDOW_S,
                sample_interval_s: 0.5,
                y_fixed: Some((0.0, 100.0)),
                y_floor: Some(0.0),
                min_span: 10.0,
                unit_suffix: "%".into(),
                compact: false,
                stacked: true,
                dense_grid: true,
                monitor: true,
                tooltip: true,
                use_max: true,
            },
            vec![
                ChartSeriesSpec::new("User", "primary", true, false),
                ChartSeriesSpec::new("System", "gold", true, false),
                ChartSeriesSpec::new("I/O wait", "slate", true, false),
            ],
            420,
            230,
        );
        util_chart.set_formatter(|v| format!("{v:.0}%"));
        util_panel.append(util_chart.widget());

        let (stat_fb, stat_vals) = stat_grid(
            &[
                ("Utilisation", "–"),
                ("Average clock", "–"),
                ("Package", "–"),
                ("Package power", "–"),
                ("Load average", "–"),
                ("Uptime", "–"),
                ("Runnable · threads", "–"),
                ("Context switches", "–"),
                ("Interrupts", "–"),
                ("Governor · EPP", "–"),
            ],
            2,
            5,
        );
        let stat_tips = [
            Some("Busy time across all logical CPUs (/proc/stat)"),
            Some("Mean of scaling_cur_freq over all CPUs"),
            Some("CPU package thermal sensor"),
            None,
            Some("1, 5 and 15 minutes (runnable + uninterruptible)"),
            None,
            Some("Runnable now / all threads (/proc/loadavg)"),
            Some("per second"),
            Some("per second"),
            None,
        ];
        for (lbl, tip) in stat_vals.iter().zip(stat_tips.iter()) {
            if let Some(t) = tip {
                set_stat_cell_tooltip(lbl, t);
            }
        }
        util_panel.append(&stat_fb);

        let rapl_note = monitor_note("");
        rapl_note.set_visible(false);
        util_panel.append(&rapl_note);
        root_box.append(&util_panel);

        // 2. Caches panel
        let (caches_panel, _) = monitor_panel("Caches", None, None);
        let cache_flow = gtk4::FlowBox::new();
        cache_flow.set_selection_mode(gtk4::SelectionMode::None);
        cache_flow.set_homogeneous(true);
        cache_flow.set_min_children_per_line(2);
        cache_flow.set_max_children_per_line(4);
        cache_flow.set_column_spacing(10);
        cache_flow.set_row_spacing(10);
        caches_panel.append(&cache_flow);
        caches_panel.set_visible(false);
        root_box.append(&caches_panel);

        // 3. Logical CPUs panel
        let pe_legend = legend_widget(&[
            ("Performance core", "primary", None),
            ("Efficient core", "gold", None),
        ]);
        pe_legend.set_visible(false);
        let (cores_panel, _) = monitor_panel(
            "Logical CPUs",
            None,
            Some(pe_legend.upcast_ref::<gtk4::Widget>()),
        );
        cores_panel.append(&monitor_note(
            "Each tile: usage over the last minute, current clock and the temperature of its physical core.",
        ));
        let core_grid = CoreGrid::new(420, 120);
        cores_panel.append(core_grid.widget());
        root_box.append(&cores_panel);

        // 4. Clock and temperature panel
        let (freq_panel, _) = monitor_panel("Clock and temperature", None, None);
        freq_panel.append(&legend_widget(&[("Average clock (GHz)", "primary", None)]));
        let clock_chart = Chart::new(
            ChartConfig {
                window_s: WINDOW_S,
                sample_interval_s: 0.5,
                y_fixed: None,
                y_floor: Some(0.0),
                min_span: 5.0,
                unit_suffix: " GHz".into(),
                compact: false,
                stacked: false,
                dense_grid: true,
                monitor: true,
                tooltip: true,
                use_max: true,
            },
            vec![ChartSeriesSpec::new("Avg", "primary", true, false)],
            420,
            156,
        );
        clock_chart.set_formatter(|v| {
            if (v - v.round()).abs() < 0.05 {
                format!("{v:.0} GHz")
            } else {
                format!("{v:.2} GHz")
            }
        });
        freq_panel.append(clock_chart.widget());

        let unit_sym = if temp_unit == "F" { "°F" } else { "°C" };
        let temp_legend = legend_widget(&[(&format!("Package {unit_sym}"), "rose", None)]);
        freq_panel.append(&temp_legend);
        let temp_chart = Chart::new(
            ChartConfig {
                window_s: WINDOW_S,
                sample_interval_s: 0.5,
                y_fixed: Some((20.0, 100.0)),
                y_floor: Some(0.0),
                min_span: 20.0,
                unit_suffix: "°".into(),
                compact: false,
                stacked: false,
                dense_grid: true,
                monitor: true,
                tooltip: true,
                use_max: true,
            },
            vec![ChartSeriesSpec::new("Pkg", "rose", true, false)],
            420,
            156,
        );
        let u_init = temp_unit.clone();
        temp_chart.set_formatter(move |v| format!("{:.0}°", temp_value(v, &u_init)));
        freq_panel.append(temp_chart.widget());

        let (policy_fb, policy_vals) = stat_grid(
            &[
                ("Scaling driver", "–"),
                ("P-state", "–"),
                ("Turbo", "–"),
                ("Clock range", "–"),
                ("Thermal throttling", "–"),
                ("Throttle time", "–"),
            ],
            2,
            3,
        );
        freq_panel.append(&policy_fb);
        root_box.append(&freq_panel);

        let page = Self {
            root: monitor_scroll_page(&root_box),
            ctx,
            hero_title,
            hero_sub,
            util_chart,
            stat_vals,
            rapl_note,
            caches_panel,
            cache_flow,
            pe_legend,
            core_grid,
            clock_chart,
            temp_legend,
            temp_chart,
            policy_vals,
            temp_unit,
            last_static: None,
            last_snap: None,
            hybrid_detected: false,
        };
        page.sync_from_store();
        page
    }

    fn sync_from_store(&self) {
        let arc = self.ctx.hub.telemetry_store();
        let Ok(store) = arc.lock() else {
            return;
        };
        self.sync_with_store(&store);
    }

    fn sync_with_store(&self, store: &SharedTelemetryStore) {
        self.util_chart
            .sync_from_rings(&[&store.cpu_user, &store.cpu_sys, &store.cpu_iowait]);
        self.clock_chart.sync_from_rings(&[&store.cpu_mhz]);
        self.temp_chart.sync_from_rings(&[&store.cpu_temp]);
    }

    fn rebuild_caches(&self, caches: &[CacheLevelInfo]) {
        while let Some(child) = self.cache_flow.first_child() {
            self.cache_flow.remove(&child);
        }
        if caches.is_empty() {
            self.caches_panel.set_visible(false);
            return;
        }
        let mut sorted = caches.to_vec();
        sorted.sort_by(|a, b| a.level.cmp(&b.level).then_with(|| a.kind.cmp(&b.kind)));
        for c in &sorted {
            let cap = format!("L{} · {}", c.level, c.kind);
            let total_bytes = c.size_kb.saturating_mul(1024);
            let per_inst_bytes = total_bytes / u64::from(c.count.max(1));
            let val = format!("{} × {}", c.count, fmt_cache_bytes(per_inst_bytes));
            let tip = format!("{} total", fmt_cache_bytes(total_bytes));
            let (cell, _) = crate::pages::stat_cell(&cap, &val, Some(&tip));
            self.cache_flow.insert(&cell, -1);
            if let Some(child) = cell.parent() {
                child.set_focusable(false);
            }
        }
        self.caches_panel.set_visible(true);
    }

    fn update_header(&self) {
        let Some(ref info) = self.last_static else {
            return;
        };
        let title = if info.cpu_model.is_empty() {
            "Processor"
        } else {
            &info.cpu_model
        };
        if self.hero_title.text() != title {
            self.hero_title.set_text(title);
        }
        let mut sub = format!(
            "{} thread{} · {} core{}",
            info.cpu_cores_logical,
            if info.cpu_cores_logical == 1 { "" } else { "s" },
            info.cpu_cores_physical,
            if info.cpu_cores_physical == 1 {
                ""
            } else {
                "s"
            },
        );
        if let Some(ref snap) = self.last_snap {
            let p_cnt = snap
                .cpu
                .per_core
                .iter()
                .filter(|c| c.core_type.as_deref() == Some("P"))
                .count();
            let e_cnt = snap
                .cpu
                .per_core
                .iter()
                .filter(|c| c.core_type.as_deref() == Some("E"))
                .count();
            if p_cnt > 0 && e_cnt > 0 {
                // Physical P-cores (2 threads per P-core on SMT) + E-cores
                let p_phys = info.cpu_cores_physical.saturating_sub(e_cnt as u32);
                sub.push_str(&format!(" ({p_phys} performance + {e_cnt} efficient)"));
            }
        }
        if self.hero_sub.text() != sub {
            self.hero_sub.set_text(&sub);
        }
    }

    fn render_telemetry(&mut self, snap: &TelemetrySnapshot) {
        let arc = self.ctx.hub.telemetry_store();
        let store_guard = arc.lock().ok();
        if let Some(ref store) = store_guard {
            self.sync_with_store(store);
        }

        let model = self
            .last_static
            .as_ref()
            .map(|s| s.cpu_model.as_str())
            .unwrap_or("");
        let (pstate_cap, temp_tip, rapl_msg) = cpu_vendor_meta(model, snap.cpu.driver.as_deref());

        self.stat_vals[0].set_text(&format!("{:.1}%", snap.cpu.total_pct));
        self.stat_vals[1].set_text(&fmt_mhz(snap.cpu.avg_mhz));
        self.stat_vals[2].set_text(&fmt_temp(snap.cpu.temp_c, &self.temp_unit));
        set_stat_cell_tooltip(&self.stat_vals[2], temp_tip);
        self.stat_vals[3].set_text(
            &snap
                .cpu
                .package_power_w
                .map(|w| fmt_watts(Some(w)))
                .unwrap_or_else(|| "needs root".into()),
        );
        self.stat_vals[4].set_text(&format!(
            "{:.2} · {:.2} · {:.2}",
            snap.cpu.load_1, snap.cpu.load_5, snap.cpu.load_15
        ));
        self.stat_vals[5].set_text(&fmt_duration(snap.uptime_s));
        let threads_str = match (snap.cpu.runnable_threads, snap.cpu.total_threads) {
            (Some(r), Some(t)) => format!("{r} · {t}"),
            _ => "–".into(),
        };
        self.stat_vals[6].set_text(&threads_str);
        self.stat_vals[7].set_text(
            &snap
                .cpu
                .ctx_switches_s
                .map(fmt_count_rate)
                .unwrap_or_else(|| "–".into()),
        );
        self.stat_vals[8].set_text(
            &snap
                .cpu
                .interrupts_s
                .map(fmt_count_rate)
                .unwrap_or_else(|| "–".into()),
        );
        let raw_gov_tip;
        let gov_str = if snap.cpu.policy_groups.is_empty() {
            let gv = snap.cpu.governor.as_deref().unwrap_or("–");
            let ep = snap.cpu.epp.as_deref().unwrap_or("–");
            raw_gov_tip = format!("Governor: {gv} · Energy Performance Preference: {ep}");
            format!("{} · {}", human_gov(gv), human_epp(ep))
        } else {
            let full: Vec<String> = snap
                .cpu
                .policy_groups
                .iter()
                .map(|g| {
                    let gv = g.governor.as_deref().unwrap_or("–");
                    let ep = g.epp.as_deref().unwrap_or("–");
                    if g.cpus.is_empty() {
                        format!("{gv} · {ep}")
                    } else {
                        format!("{gv} · {ep} (CPUs {})", g.cpus)
                    }
                })
                .collect();
            raw_gov_tip = full.join("\n");

            let mut uniq: Vec<(&str, &str)> = Vec::new();
            for g in &snap.cpu.policy_groups {
                let gv = g.governor.as_deref().unwrap_or("–");
                let ep = g.epp.as_deref().unwrap_or("–");
                if !uniq.contains(&(gv, ep)) {
                    uniq.push((gv, ep));
                }
            }
            if uniq.len() == 1 {
                let (gv, ep) = uniq[0];
                format!("{} · {}", human_gov(gv), human_epp(ep))
            } else {
                uniq.iter()
                    .map(|(gv, ep)| format!("{} · {}", human_gov(gv), human_epp(ep)))
                    .collect::<Vec<_>>()
                    .join(" / ")
            }
        };
        self.stat_vals[9].set_text(&gov_str);
        set_stat_cell_tooltip(&self.stat_vals[9], &raw_gov_tip);

        if snap.cpu.package_power_w.is_none() || snap.cpu.rapl_root_only {
            self.rapl_note.set_text(rapl_msg);
            self.rapl_note.set_visible(true);
        } else {
            self.rapl_note.set_visible(false);
        }

        // CoreGrid + hybrid legend
        let has_p = snap
            .cpu
            .per_core
            .iter()
            .any(|c| c.core_type.as_deref() == Some("P"));
        let has_e = snap
            .cpu
            .per_core
            .iter()
            .any(|c| c.core_type.as_deref() == Some("E"));
        self.hybrid_detected = has_p && has_e;
        self.pe_legend.set_visible(self.hybrid_detected);
        self.update_header();

        let mut p_idx = 0u32;
        let core_infos: Vec<CoreGridInfo> = snap
            .cpu
            .per_core
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let thread = if c.core_type.as_deref() == Some("P") {
                    let t = p_idx % 2;
                    p_idx += 1;
                    t
                } else {
                    0
                };
                let ring = store_guard
                    .as_ref()
                    .and_then(|s| s.cores.get(&(i as u32)).cloned())
                    .unwrap_or_else(|| SeriesRing::new(90));
                CoreGridInfo {
                    cpu_idx: i as u32,
                    kind: c.core_type.clone(),
                    core_id: Some(i as u32),
                    thread,
                    pct: c.total_pct,
                    mhz: c.mhz,
                    temp_c: c.temp_c,
                    ring,
                }
            })
            .collect();
        drop(store_guard);
        self.core_grid.update_cores(&core_infos, &self.temp_unit);

        // Policy grid
        self.policy_vals[0].set_text(snap.cpu.driver.as_deref().unwrap_or("–"));
        set_stat_cell_caption(&self.policy_vals[1], pstate_cap);
        self.policy_vals[1].set_text(snap.cpu.pstate_status.as_deref().unwrap_or("not in use"));
        self.policy_vals[2].set_text(
            snap.cpu
                .turbo_enabled
                .map(|t| if t { "enabled" } else { "disabled" })
                .unwrap_or("–"),
        );
        let range_txt = match (snap.cpu.min_mhz, snap.cpu.max_mhz) {
            (Some(lo), Some(hi)) => format!("{} – {}", fmt_mhz(Some(lo)), fmt_mhz(Some(hi))),
            _ => "–".into(),
        };
        self.policy_vals[3].set_text(&range_txt);
        let th_txt = if snap.cpu.throttle_events == 0 {
            "None".to_string()
        } else {
            let active = if snap.cpu.throttle_active {
                " (ACTIVE)"
            } else {
                ""
            };
            format!(
                "{} core / {} pkg{active}",
                snap.cpu.core_throttle_events, snap.cpu.package_throttle_events
            )
        };
        self.policy_vals[4].set_text(&th_txt);
        self.policy_vals[5].set_text(&format!("{} ms", snap.cpu.throttle_time_ms));
    }
}

impl PageWidget for CpuPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.sync_from_store();
    }

    fn on_static_info(&mut self, info: &StaticSystemInfo) {
        self.last_static = Some(info.clone());
        self.update_header();
        self.rebuild_caches(&info.cpu_caches);
        if let Some(ref snap) = self.last_snap.clone() {
            self.render_telemetry(snap);
        }
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        if self.temp_unit != temp_unit {
            self.on_temp_unit_changed(temp_unit);
        }
        self.last_snap = Some(snap.clone());
        self.render_telemetry(snap);
    }

    fn on_temp_unit_changed(&mut self, unit: &str) {
        self.temp_unit = unit.to_string();
        let sym = if unit == "F" { "°F" } else { "°C" };
        if let Some(lbl) = find_first_label_in(self.temp_legend.upcast_ref::<gtk4::Widget>()) {
            lbl.set_text(&format!("Package {sym}"));
        }
        let u_c = unit.to_string();
        self.temp_chart
            .set_formatter(move |v| format!("{:.0}°", temp_value(v, &u_c)));
        if let Some(ref snap) = self.last_snap.clone() {
            self.render_telemetry(snap);
        }
    }
}
