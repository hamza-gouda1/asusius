// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! CPU monitor page at 100% parity with `f532e93:cpu.py`: hero header with hybrid P/E summary,
//! stacked Utilisation 120s chart + 10-cell stat grid + RAPL note, structured Caches stat grid,
//! CoreGrid with P/E legend, and Clock & Temperature 120s charts + 4-cell policy grid.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use asusius_sys::sampler::{CacheLevelInfo, StaticSystemInfo, TelemetrySnapshot};
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::chartmath::{AxisScaleKind, SeriesRing};
use crate::charts::{
    legend_widget, Chart, ChartConfig, ChartSeriesSpec, CoreGrid, CoreGridInfo, CoreGridMode,
    LiveLegend,
};
use crate::pages::{
    esc, hero_header, hero_kpi_strip, monitor_note, monitor_panel, monitor_scroll_page, stat_strip,
    PageContext,
};
use crate::prefs::load_prefs;
use crate::runtime::SharedTelemetryStore;
use crate::shell::PageWidget;
use crate::viewmodels::{
    fmt_duration, fmt_mhz, fmt_temp, fmt_temp_range_summary, fmt_watts, human_epp, human_gov,
    temp_value,
};

const WINDOW_S: f64 = 120.0;

pub fn clean_cpu_model(raw: &str) -> String {
    let before_at = raw.split(" @ ").next().unwrap_or(raw);
    let no_marks = before_at
        .replace("(R)", "")
        .replace("(r)", "")
        .replace("(TM)", "")
        .replace("(tm)", "")
        .replace("(C)", "")
        .replace("(c)", "");
    let mut tokens: Vec<&str> = no_marks
        .split_whitespace()
        .filter(|t| !t.eq_ignore_ascii_case("CPU") && !t.eq_ignore_ascii_case("Processor"))
        .collect();
    if tokens.len() >= 3
        && tokens[1].eq_ignore_ascii_case("Gen")
        && tokens[2].eq_ignore_ascii_case("Intel")
        && tokens[0].chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        tokens.drain(0..2);
    }
    tokens.join(" ")
}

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
            "Package power is unavailable: the kernel restricts CPU energy counters to root or this CPU model does not report them.",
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
            "Package power is not measured: the kernel restricts CPU energy counters to root or this CPU model does not report them.",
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

fn make_detail_row(title: &str) -> (adw::ActionRow, gtk4::Label) {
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

pub struct CpuPage {
    root: gtk4::ScrolledWindow,
    ctx: PageContext,
    hero_title: gtk4::Label,
    hero_sub: gtk4::Label,
    hero_strip: gtk4::FlowBox,
    hero_vals: Vec<gtk4::Label>,
    util_breakdown: Rc<Cell<bool>>,
    util_legend: LiveLegend,
    util_chart: Chart,
    sub_vals: Vec<gtk4::Label>,
    rapl_note: gtk4::Label,
    hybrid_lbl: gtk4::Label,
    pe_legend: gtk4::FlowBox,
    core_meta_row: gtk4::Box,
    core_grid: CoreGrid,
    clock_chart: Chart,
    temp_legend: gtk4::FlowBox,
    temp_chart: Chart,
    throttle_vals: Vec<gtk4::Label>,
    detail_vals: Vec<gtk4::Label>,
    pstate_row: adw::ActionRow,
    caches_exp: adw::ExpanderRow,
    cache_rows: RefCell<Vec<gtk4::Widget>>,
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

        // 1. Utilisation panel: calm Total default with [Total | Breakdown] toggle
        let util_breakdown = Rc::new(Cell::new(false));
        let util_legend = LiveLegend::new(&[
            ("User", "primary", None),
            ("System", "gold", None),
            ("I/O wait", "teal", None),
        ]);
        util_legend.flow.set_visible(false);

        let util_mode_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        util_mode_box.add_css_class("linked");
        let total_btn = gtk4::ToggleButton::with_label("Total");
        total_btn.set_active(true);
        let brk_btn = gtk4::ToggleButton::with_label("Breakdown");
        brk_btn.set_group(Some(&total_btn));
        util_mode_box.append(&total_btn);
        util_mode_box.append(&brk_btn);

        let (util_panel, _) = monitor_panel(
            "Utilisation",
            None,
            Some(util_mode_box.upcast_ref::<gtk4::Widget>()),
        );
        let (hero_strip, hero_vals) = hero_kpi_strip(
            &[
                ("Utilisation", "–"),
                ("Temperature", "–"),
                ("Package power", "–"),
                ("Average clock", "–"),
            ],
            2,
            4,
        );
        set_stat_cell_tooltip(
            &hero_vals[0],
            "Busy time across all logical CPUs (/proc/stat)",
        );
        set_stat_cell_tooltip(&hero_vals[1], "CPU package thermal sensor");
        set_stat_cell_tooltip(&hero_vals[3], "Mean of scaling_cur_freq over all CPUs");
        util_panel.append(&hero_strip);
        util_panel.append(&util_legend.flow);

        let util_chart = Chart::new(
            ChartConfig {
                window_s: WINDOW_S,
                sample_interval_s: 0.5,
                y_fixed: Some((0.0, 100.0)),
                y_floor: Some(0.0),
                min_span: 10.0,
                unit_suffix: "%".into(),
                compact: false,
                stacked: false,
                dense_grid: false,
                monitor: true,
                tooltip: true,
                use_max: true,
                show_stacked_total: false,
                ..ChartConfig::default()
            },
            vec![ChartSeriesSpec::new("Total", "primary", true, false)],
            420,
            170,
        );
        util_chart.set_formatter(|v| format!("{v:.0}%"));
        util_panel.append(util_chart.widget());

        {
            let mode_flag = Rc::clone(&util_breakdown);
            let leg_w = util_legend.flow.downgrade();
            let chart_c = util_chart.clone();
            let hub_c = Rc::clone(&ctx.hub);
            brk_btn.connect_toggled(move |b| {
                let want_brk = b.is_active();
                mode_flag.set(want_brk);
                if let Some(lw) = leg_w.upgrade() {
                    lw.set_visible(want_brk);
                }
                if want_brk {
                    chart_c.set_series(
                        vec![
                            ChartSeriesSpec::new("User", "primary", true, false),
                            ChartSeriesSpec::new("System", "gold", true, false),
                            ChartSeriesSpec::new("I/O wait", "teal", true, false),
                        ],
                        true,
                    );
                } else {
                    chart_c.set_series(
                        vec![ChartSeriesSpec::new("Total", "primary", true, false)],
                        false,
                    );
                }
                if let Ok(store) = hub_c.telemetry_store().lock() {
                    if want_brk {
                        chart_c.sync_from_rings(&[
                            &store.cpu_user,
                            &store.cpu_sys,
                            &store.cpu_iowait,
                        ]);
                    } else {
                        chart_c.sync_from_rings(&[&store.cpu_total]);
                    }
                }
            });
        }

        let (sub_strip, sub_vals) = stat_strip(
            &[
                ("Load average", "–"),
                ("Uptime", "–"),
                ("Runnable · threads", "–"),
            ],
            2,
            3,
        );
        set_stat_cell_tooltip(
            &sub_vals[0],
            "1, 5 and 15 minutes (runnable + uninterruptible)",
        );
        set_stat_cell_tooltip(&sub_vals[2], "Runnable now / all threads (/proc/loadavg)");
        util_panel.append(&sub_strip);

        let rapl_note = monitor_note("");
        rapl_note.set_visible(false);
        util_panel.append(&rapl_note);
        root_box.append(&util_panel);

        // 2. Logical CPUs panel (promoted ABOVE caches & technical counters)
        let pe_legend = legend_widget(&[
            ("Performance core", "primary", None),
            ("Efficient core", "gold", None),
        ]);
        pe_legend.set_hexpand(true);
        pe_legend.set_visible(false);
        let hybrid_lbl = gtk4::Label::new(None);
        hybrid_lbl.add_css_class("section-caption");
        hybrid_lbl.add_css_class("numeric");
        hybrid_lbl.set_xalign(0.0);
        hybrid_lbl.set_valign(gtk4::Align::Center);
        hybrid_lbl.set_wrap(false);
        hybrid_lbl.set_visible(false);
        let core_mode_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        core_mode_box.add_css_class("linked");
        let phys_btn = gtk4::ToggleButton::with_label("Cores");
        phys_btn.set_active(true);
        let log_btn = gtk4::ToggleButton::with_label("All threads");
        log_btn.set_group(Some(&phys_btn));
        core_mode_box.append(&phys_btn);
        core_mode_box.append(&log_btn);

        let (cores_panel, _) = monitor_panel(
            "CPU cores",
            None,
            Some(core_mode_box.upcast_ref::<gtk4::Widget>()),
        );
        let core_meta_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        core_meta_row.append(&hybrid_lbl);
        core_meta_row.append(&pe_legend);
        cores_panel.append(&core_meta_row);
        cores_panel.append(&monitor_note(
            "Grouped by P/E cluster with load tinting, dual-thread SMT bars, clock and core temperature. Hover any core for details.",
        ));
        let core_grid = CoreGrid::new(420, 120);
        {
            let cg = core_grid.clone();
            log_btn.connect_toggled(move |b| {
                cg.set_mode(if b.is_active() {
                    CoreGridMode::Logical
                } else {
                    CoreGridMode::Physical
                });
            });
        }
        cores_panel.append(core_grid.widget());
        root_box.append(&cores_panel);

        // 3. Clock and temperature panel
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
                ..ChartConfig::default()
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
                scale_kind: if temp_unit == "F" {
                    AxisScaleKind::FahrenheitFromCelsius
                } else {
                    AxisScaleKind::Decimal
                },
                ..ChartConfig::default()
            },
            vec![ChartSeriesSpec::new("Pkg", "rose", true, false)],
            420,
            156,
        );
        let u_init = temp_unit.clone();
        temp_chart.set_formatter(move |v| format!("{:.0}°", temp_value(v, &u_init)));
        freq_panel.append(temp_chart.widget());

        let (throttle_strip, throttle_vals) = stat_strip(
            &[
                ("2-min temp range", "–"),
                ("Thermal throttling", "–"),
                ("Throttle time", "–"),
            ],
            2,
            3,
        );
        freq_panel.append(&throttle_strip);
        root_box.append(&freq_panel);

        // 4. Collapsed technical details (Counters/Governor + Caches)
        let tech_grp = adw::PreferencesGroup::new();
        let counters_exp = adw::ExpanderRow::new();
        counters_exp.set_title(&esc("Counters, governor & scaling"));
        counters_exp.set_subtitle(&esc("Interrupts, context switches, driver and clock range"));
        counters_exp.set_expanded(false);

        let (ctx_row, ctx_val) = make_detail_row("Context switches");
        let (irq_row, irq_val) = make_detail_row("Interrupts");
        let (gov_row, gov_val) = make_detail_row("Governor · EPP");
        let (drv_row, drv_val) = make_detail_row("Scaling driver");
        let (pstate_row, pstate_val) = make_detail_row("P-state");
        let (turbo_row, turbo_val) = make_detail_row("Turbo");
        let (range_row, range_val) = make_detail_row("Clock range");
        for r in [
            &ctx_row,
            &irq_row,
            &gov_row,
            &drv_row,
            &pstate_row,
            &turbo_row,
            &range_row,
        ] {
            counters_exp.add_row(r);
        }
        tech_grp.add(&counters_exp);

        let caches_exp = adw::ExpanderRow::new();
        caches_exp.set_title(&esc("Cache hierarchy"));
        caches_exp.set_subtitle(&esc("L1 · L2 · L3"));
        caches_exp.set_expanded(false);
        caches_exp.set_visible(false);
        tech_grp.add(&caches_exp);
        root_box.append(&tech_grp);

        let page = Self {
            root: monitor_scroll_page(&root_box),
            ctx,
            hero_title,
            hero_sub,
            hero_strip,
            hero_vals,
            util_breakdown,
            util_legend,
            util_chart,
            sub_vals,
            rapl_note,
            hybrid_lbl,
            pe_legend,
            core_meta_row,
            core_grid,
            clock_chart,
            temp_legend,
            temp_chart,
            throttle_vals,
            detail_vals: vec![
                ctx_val, irq_val, gov_val, drv_val, pstate_val, turbo_val, range_val,
            ],
            pstate_row,
            caches_exp,
            cache_rows: RefCell::new(Vec::new()),
            temp_unit,
            last_static: None,
            last_snap: None,
            hybrid_detected: false,
        };
        Chart::link_hover(&page.util_chart, &page.clock_chart);
        Chart::link_hover(&page.clock_chart, &page.temp_chart);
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
        if self.util_breakdown.get() {
            self.util_chart
                .sync_from_rings(&[&store.cpu_user, &store.cpu_sys, &store.cpu_iowait]);
        } else {
            self.util_chart.sync_from_rings(&[&store.cpu_total]);
        }
        self.clock_chart.sync_from_rings(&[&store.cpu_mhz]);
        self.temp_chart.sync_from_rings(&[&store.cpu_temp]);
    }

    fn rebuild_caches(&self, caches: &[CacheLevelInfo]) {
        {
            let mut rows = self.cache_rows.borrow_mut();
            for w in rows.drain(..) {
                self.caches_exp.remove(&w);
            }
        }
        if caches.is_empty() {
            self.caches_exp.set_visible(false);
            return;
        }
        let mut sorted = caches.to_vec();
        sorted.sort_by(|a, b| a.level.cmp(&b.level).then_with(|| a.kind.cmp(&b.kind)));
        let mut levels = Vec::new();
        for c in &sorted {
            let cap = format!("L{} · {}", c.level, c.kind);
            let total_bytes = c.size_kb.saturating_mul(1024);
            let per_inst_bytes = total_bytes / u64::from(c.count.max(1));
            let val = format!("{} × {}", c.count, fmt_cache_bytes(per_inst_bytes));
            let (row, val_lbl) = make_detail_row(&cap);
            val_lbl.set_text(&val);
            row.set_tooltip_text(Some(&format!("{} total", fmt_cache_bytes(total_bytes))));
            let w: gtk4::Widget = row.upcast();
            self.caches_exp.add_row(&w);
            self.cache_rows.borrow_mut().push(w);
            let lvl_tag = format!("L{}", c.level);
            if !levels.contains(&lvl_tag) {
                levels.push(lvl_tag);
            }
        }
        self.caches_exp.set_subtitle(&esc(&levels.join(" · ")));
        self.caches_exp.set_visible(true);
    }

    fn update_header(&self) {
        let Some(ref info) = self.last_static else {
            return;
        };
        let title = if info.cpu_model.is_empty() {
            "Processor".to_string()
        } else {
            clean_cpu_model(&info.cpu_model)
        };
        if self.hero_title.text() != title {
            self.hero_title.set_text(&title);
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
                let p_phys = info.cpu_cores_physical.saturating_sub(e_cnt as u32);
                let topo = format!("{p_phys}P ({p_cnt}T) + {e_cnt}E ({e_cnt}T)");
                sub.push_str(&format!(" · {topo}"));
                self.hybrid_lbl.set_text(&topo);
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

        let u_s = format!("{:.1}%", snap.cpu.user_pct);
        let s_s = format!("{:.1}%", snap.cpu.sys_pct);
        let i_s = format!("{:.1}%", snap.cpu.iowait_pct);
        self.util_legend.set_values(&[&u_s, &s_s, &i_s]);

        // Hero strip
        self.hero_vals[0].set_text(&format!("{:.1}%", snap.cpu.total_pct));
        self.hero_vals[1].set_text(&fmt_temp(snap.cpu.temp_c, &self.temp_unit));
        set_stat_cell_tooltip(&self.hero_vals[1], temp_tip);
        self.hero_vals[2].set_text(
            &snap
                .cpu
                .package_power_w
                .map(|w| fmt_watts(Some(w)))
                .unwrap_or_else(|| "Unavailable".into()),
        );
        self.hero_vals[3].set_text(&fmt_mhz(snap.cpu.avg_mhz));

        // Sub strip below utilisation chart
        self.sub_vals[0].set_text(&format!(
            "{:.2} · {:.2} · {:.2}",
            snap.cpu.load_1, snap.cpu.load_5, snap.cpu.load_15
        ));
        self.sub_vals[1].set_text(&fmt_duration(snap.uptime_s));
        let threads_str = match (snap.cpu.runnable_threads, snap.cpu.total_threads) {
            (Some(r), Some(t)) => format!("{r} · {t}"),
            _ => "–".into(),
        };
        self.sub_vals[2].set_text(&threads_str);

        if snap.cpu.package_power_w.is_none() || snap.cpu.rapl_root_only {
            self.rapl_note.set_text(rapl_msg);
            self.rapl_note.set_visible(true);
        } else {
            self.rapl_note.set_visible(false);
        }

        // CoreGrid + hybrid legend (P-cores first, E-cores second)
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
        self.hybrid_lbl.set_visible(self.hybrid_detected);
        self.update_header();

        let mut p_idx = 0u32;
        let mut core_infos: Vec<CoreGridInfo> = snap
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
                    .unwrap_or_else(|| SeriesRing::new(120));
                CoreGridInfo {
                    cpu_idx: i as u32,
                    kind: c.core_type.clone(),
                    core_id: c.core_id.or(Some(i as u32)),
                    thread,
                    pct: c.total_pct,
                    mhz: c.mhz,
                    temp_c: c.temp_c,
                    ring,
                }
            })
            .collect();
        core_infos.sort_by_key(|info| info.kind.as_deref() == Some("E"));
        let temp_stats = store_guard.as_ref().and_then(|s| {
            let min_t = (s.latest_mono_t > 0.0).then_some((s.latest_mono_t - WINDOW_S).max(0.0));
            s.cpu_temp.stats_since(min_t)
        });
        drop(store_guard);
        self.core_grid.update_cores(&core_infos, &self.temp_unit);

        // 2-min temperature range & thermal throttling readout under Clock & temperature
        let range_txt = fmt_temp_range_summary(temp_stats, &self.temp_unit);
        if self.throttle_vals[0].text() != range_txt {
            self.throttle_vals[0].set_text(&range_txt);
        }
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
        self.throttle_vals[1].set_text(&th_txt);
        self.throttle_vals[2].set_text(&format!("{} ms", snap.cpu.throttle_time_ms));

        // Collapsed Counters, governor & scaling expander
        self.detail_vals[0].set_text(
            &snap
                .cpu
                .ctx_switches_s
                .map(fmt_count_rate)
                .unwrap_or_else(|| "–".into()),
        );
        self.detail_vals[1].set_text(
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
        self.detail_vals[2].set_text(&gov_str);
        self.detail_vals[2].set_tooltip_text(Some(&raw_gov_tip));
        self.detail_vals[3].set_text(snap.cpu.driver.as_deref().unwrap_or("–"));
        self.pstate_row.set_title(&esc(pstate_cap));
        self.detail_vals[4].set_text(snap.cpu.pstate_status.as_deref().unwrap_or("not in use"));
        self.detail_vals[5].set_text(
            snap.cpu
                .turbo_enabled
                .map(|t| if t { "enabled" } else { "disabled" })
                .unwrap_or("–"),
        );
        let range_txt = match (snap.cpu.min_mhz, snap.cpu.max_mhz) {
            (Some(lo), Some(hi)) => format!("{} – {}", fmt_mhz(Some(lo)), fmt_mhz(Some(hi))),
            _ => "–".into(),
        };
        self.detail_vals[6].set_text(&range_txt);
    }
}

impl PageWidget for CpuPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.sync_from_store();
    }

    fn on_breakpoint(&mut self, level: u8) {
        self.hero_strip
            .set_max_children_per_line(if level >= 2 { 2 } else { 4 });
        self.core_meta_row.set_orientation(if level >= 2 {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.core_meta_row
            .set_spacing(if level >= 2 { 4 } else { 10 });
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
        self.temp_chart.set_scale_kind(if u_c == "F" {
            AxisScaleKind::FahrenheitFromCelsius
        } else {
            AxisScaleKind::Decimal
        });
        self.temp_chart
            .set_formatter(move |v| format!("{:.0}°", temp_value(v, &u_c)));
        if let Some(ref snap) = self.last_snap.clone() {
            self.render_telemetry(snap);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_cpu_model_strips_trademarks_gen_and_freq() {
        assert_eq!(
            clean_cpu_model("14th Gen Intel(R) Core(TM) i7-14650HX CPU @ 2.20GHz"),
            "Intel Core i7-14650HX"
        );
        assert_eq!(
            clean_cpu_model("Intel(R) Core(TM) i7-14650HX"),
            "Intel Core i7-14650HX"
        );
        assert_eq!(
            clean_cpu_model("AMD Ryzen 9 7945HX Processor"),
            "AMD Ryzen 9 7945HX"
        );
    }
}
