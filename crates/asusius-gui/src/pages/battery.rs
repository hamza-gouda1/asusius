// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Battery page: live status card, debounced 20–100% charge limit, one-shot 100%,
//! health & rolling 7-day dGPU analytics, UPower device groups, and HistoryChart.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use asusius_core::models::{validate_charge_limit, CapStatus, Capability};
use asusius_sys::sampler::TelemetrySnapshot;
use asusius_sys::sysfs::BatteryHealthSummary;
use asusius_sys::upower::{
    HistoryPoint, HistoryRange, PowerDevice, PowerDeviceKind, PowerHistorySeries,
};
use gtk4::gio;
use gtk4::glib;
use gtk4::pango;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{
    a11y_name, action_button, clear_pref_group_rows, esc, info_row, prefs_scroll_page, PageContext,
};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::fmt_temp;
use crate::widgets::HistoryChart;

const CHARGE_PRESETS: [i64; 3] = [60, 80, 100];
const CHARGE_DEBOUNCE_MS: u32 = 700;
const AGGREGATE_KEY: &str = "aggregate:all";
const EMPTY_TEXT: &str = "No history recorded for this range yet.";

fn now_wall_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn charge_limit_hint(value: i64) -> &'static str {
    if value <= 60 {
        "Best for battery lifespan when mostly plugged in"
    } else if value <= 85 {
        "Good balance of lifespan and runtime"
    } else {
        "Full capacity, faster wear when kept at 100%"
    }
}

fn health_label(health_pct: f64) -> &'static str {
    if health_pct >= 90.0 {
        "Excellent"
    } else if health_pct >= 80.0 {
        "Good"
    } else if health_pct >= 65.0 {
        "Fair"
    } else {
        "Worn"
    }
}

/// Concise plain-English longevity recommendation based on battery wear and charge limit.
pub fn battery_wear_guidance(health_pct: Option<f64>, charge_limit: Option<i64>) -> &'static str {
    let capped = charge_limit.is_some_and(|l| l <= 80);
    match health_pct.filter(|v| v.is_finite()) {
        Some(h) if h >= 90.0 => {
            if capped {
                "Minimal wear — your charge cap is actively protecting long-term battery health."
            } else {
                "Minimal wear — consider an 80% cap if mostly plugged in to slow aging."
            }
        }
        Some(h) if h >= 80.0 => {
            "Healthy capacity — keep charge capped at 80% when docked to preserve remaining life."
        }
        Some(h) if h >= 65.0 => {
            "Noticeable wear — capping at 60–80% reduces high-voltage stress on aging cells."
        }
        Some(_) => "Consider battery service soon — keep charge capped and avoid deep discharges.",
        None => {
            if capped {
                "Full charge vs. design capacity — charge limit helps slow long-term wear."
            } else {
                "Full charge vs. design capacity"
            }
        }
    }
}

fn csv_escape_comment(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

/// Format battery charge, power, and voltage history as an RFC-4180 CSV export.
pub fn format_battery_history_csv(
    device_name: &str,
    range_label: &str,
    series: &PowerHistorySeries,
) -> String {
    let mut out = format!(
        "# device={}, range={}\nseries,timestamp_unix,value,state\n",
        csv_escape_comment(device_name),
        csv_escape_comment(range_label)
    );
    for (name, pts) in [
        ("percent", &series.percent),
        ("watts", &series.watts),
        ("voltage", &series.voltage),
    ] {
        for pt in pts {
            if pt.ts.is_finite() && pt.value.is_finite() {
                out.push_str(&format!(
                    "{name},{:.0},{:.4},{}\n",
                    pt.ts, pt.value, pt.state
                ));
            }
        }
    }
    out
}

/// Format battery health summary and history series as structured JSON.
pub fn format_battery_history_json(
    device_name: &str,
    range_label: &str,
    health: Option<&BatteryHealthSummary>,
    series: &PowerHistorySeries,
) -> String {
    serde_json::to_string_pretty(&serde_json::json!({
        "device": device_name,
        "range": range_label,
        "health": health,
        "series": series,
    }))
    .unwrap_or_default()
}

pub fn compute_power_budget(
    discharge_w: Option<f64>,
    cpu_pkg_w: Option<f64>,
    dgpu_w: Option<f64>,
) -> Option<f64> {
    let total = discharge_w.filter(|w| w.is_finite() && *w > 0.5)?;
    let cpu = cpu_pkg_w
        .filter(|w| w.is_finite() && *w >= 0.0)
        .unwrap_or(0.0);
    let gpu = dgpu_w.filter(|w| w.is_finite() && *w >= 0.0).unwrap_or(0.0);
    Some((total - cpu - gpu).max(0.0))
}

fn state_text(status: Option<&str>) -> String {
    let Some(raw) = status else {
        return "–".into();
    };
    let norm = raw.trim().to_ascii_lowercase().replace('_', "-");
    if norm.is_empty() || norm == "unknown" {
        return "–".into();
    }
    match norm.as_str() {
        "charging" => "Charging".into(),
        "discharging" => "Discharging".into(),
        "full" | "fully-charged" | "not charging" | "not-charging" => "Plugged in".into(),
        "empty" => "Empty".into(),
        "pending-charge" => "Pending charge".into(),
        "pending-discharge" => "Pending discharge".into(),
        _ => {
            let mut chars = norm.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => "–".into(),
            }
        }
    }
}

fn device_path_base(d: &PowerDevice) -> String {
    let raw = if d.native_path.is_empty() {
        &d.object_path
    } else {
        &d.native_path
    };
    raw.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .replace('_', " ")
}

fn device_name(d: &PowerDevice) -> String {
    if !d.model.trim().is_empty() {
        return d.model.trim().to_string();
    }
    let kind_lbl = d.kind.label();
    if d.kind != PowerDeviceKind::Unknown {
        return kind_lbl.to_string();
    }
    let base = device_path_base(d);
    if base.is_empty() {
        "Battery".into()
    } else {
        base
    }
}

fn device_subtitle(d: &PowerDevice) -> String {
    let mut parts = vec![state_text(Some(&d.state))];
    if let Some(w) = d.energy_rate_w.filter(|v| v.is_finite()) {
        parts.push(format!("{w:.1} W"));
    }
    if let Some(v) = d.voltage_v.filter(|v| v.is_finite()) {
        parts.push(format!("{v:.2} V"));
    }
    parts.join(" · ")
}

fn device_level_text(d: &PowerDevice) -> String {
    match d.percentage.filter(|v| v.is_finite()) {
        Some(p) => format!("{p:.0}%"),
        None => "Level unknown".into(),
    }
}

fn battery_weight(d: &PowerDevice) -> Option<f64> {
    d.energy_full_wh
        .filter(|v| v.is_finite() && *v > 0.0)
        .or_else(|| d.energy_wh.filter(|v| v.is_finite() && *v > 0.0))
}

fn strip_scale_scroll(scale: &gtk4::Scale) {
    let ctrls = scale.observe_controllers();
    let mut to_remove = Vec::new();
    for idx in 0..ctrls.n_items() {
        if let Some(obj) = ctrls.item(idx) {
            if let Ok(sc) = obj.downcast::<gtk4::EventControllerScroll>() {
                to_remove.push(sc);
            }
        }
    }
    for sc in to_remove {
        scale.remove_controller(&sc);
    }
}

fn make_stat_cell(parent: &gtk4::FlowBox, caption: &str) -> gtk4::Label {
    let cell = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    cell.add_css_class("stat-cell");
    let cap = gtk4::Label::new(Some(caption));
    cap.add_css_class("stat-caption");
    cap.set_xalign(0.0);
    cap.set_wrap(true);
    cap.set_wrap_mode(pango::WrapMode::WordChar);
    let val = gtk4::Label::new(Some("–"));
    val.add_css_class("stat-cell-value");
    val.add_css_class("numeric");
    val.set_xalign(0.0);
    val.set_wrap(true);
    val.set_wrap_mode(pango::WrapMode::WordChar);
    cell.append(&cap);
    cell.append(&val);
    parent.append(&cell);
    if let Some(child) = cell.parent() {
        child.set_focusable(false);
    }
    val
}

fn make_value_row(title: &str, subtitle: &str, numeric: bool) -> (adw::ActionRow, gtk4::Label) {
    let row = adw::ActionRow::new();
    row.set_title(&esc(title));
    if !subtitle.is_empty() {
        row.set_subtitle(&esc(subtitle));
        row.set_subtitle_lines(0);
    }
    let val = gtk4::Label::new(Some("–"));
    if numeric {
        val.add_css_class("numeric");
    }
    val.add_css_class("dim-label");
    val.set_xalign(1.0);
    val.set_halign(gtk4::Align::End);
    val.set_valign(gtk4::Align::Center);
    val.set_wrap(false);
    val.set_single_line_mode(true);
    val.set_ellipsize(pango::EllipsizeMode::End);
    row.add_suffix(&val);
    (row, val)
}

#[derive(Clone)]
struct HistEntry {
    key: String,
    name: String,
    is_aggregate: bool,
    device_path: Option<String>,
}

fn weighted_mean(vals: &[(f64, Option<f64>)]) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    if vals.iter().all(|(_, w)| w.is_some_and(|wt| wt > 0.0)) {
        let wsum: f64 = vals.iter().filter_map(|(_, w)| *w).sum();
        if wsum > 0.0 {
            let num: f64 = vals.iter().map(|(v, w)| v * w.unwrap_or(0.0)).sum();
            return Some(num / wsum);
        }
    }
    Some(vals.iter().map(|(v, _)| *v).sum::<f64>() / (vals.len() as f64))
}

fn aggregate_power_series(collected: &[(PowerDevice, PowerHistorySeries)]) -> PowerHistorySeries {
    if collected.is_empty() {
        return PowerHistorySeries::default();
    }
    let mut weights = Vec::with_capacity(collected.len());
    for (dev, _) in collected {
        weights.push(battery_weight(dev));
    }

    let bucket_series = |get_pts: fn(&PowerHistorySeries) -> &[HistoryPoint],
                         sum_values: bool|
     -> Vec<HistoryPoint> {
        // Bucket timestamps to nearest integer second so batteries sampled slightly apart align cleanly.
        let mut by_t: BTreeMap<i64, Vec<(usize, &HistoryPoint)>> = BTreeMap::new();
        for (idx, (_, ser)) in collected.iter().enumerate() {
            for pt in get_pts(ser) {
                if pt.ts.is_finite() && pt.value.is_finite() {
                    by_t.entry(pt.ts.round() as i64)
                        .or_default()
                        .push((idx, pt));
                }
            }
        }
        let n = collected.len();
        let mut out = Vec::new();
        for (ts_i, entries) in by_t {
            // Require a point from each battery (one per device index)
            let mut per_dev: Vec<Option<&HistoryPoint>> = vec![None; n];
            for (idx, pt) in entries {
                per_dev[idx] = Some(pt);
            }
            if per_dev.iter().any(Option::is_none) {
                continue;
            }
            let pts: Vec<&HistoryPoint> = per_dev.into_iter().flatten().collect();
            let val = if sum_values {
                pts.iter().map(|p| p.value).sum()
            } else {
                let pairs: Vec<(f64, Option<f64>)> = pts
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (p.value, weights[i]))
                    .collect();
                match weighted_mean(&pairs) {
                    Some(v) => v,
                    None => continue,
                }
            };
            let first_st = pts[0].state;
            let state = if pts.iter().all(|p| p.state == first_st) {
                first_st
            } else {
                0
            };
            out.push(HistoryPoint {
                ts: ts_i as f64,
                value: val,
                state,
            });
        }
        out
    };

    PowerHistorySeries {
        percent: bucket_series(|s| &s.percent, false),
        watts: bucket_series(|s| &s.watts, true),
        voltage: bucket_series(|s| &s.voltage, false),
    }
}

fn series_summary(pts: &[HistoryPoint]) -> Option<(f64, f64, f64)> {
    let mut latest: Option<(f64, f64)> = None;
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for p in pts {
        if p.ts.is_finite() && p.value.is_finite() {
            lo = lo.min(p.value);
            hi = hi.max(p.value);
            if latest.is_none_or(|(lt, _)| p.ts >= lt) {
                latest = Some((p.ts, p.value));
            }
        }
    }
    latest.map(|(_, l)| (l, lo, hi))
}

struct UiRefs {
    ctx: PageContext,

    // Live status card
    card_big: gtk4::Label,
    card_state: gtk4::Label,
    card_w: gtk4::Label,
    card_v: gtk4::Label,
    card_cpu: gtk4::Label,

    // Charge limit controls
    limit_top: gtk4::Box,
    big_limit: gtk4::Label,
    limit_hint: gtk4::Label,
    presets_box: gtk4::Box,
    limit_adj: gtk4::Adjustment,
    limit_scale: gtk4::Scale,
    oneshot_row: adw::ActionRow,
    limit_err_row: adw::ActionRow,
    current_limit: Cell<Option<i64>>,
    limit_cap_avail: Cell<Option<bool>>,
    quiet: Cell<bool>,
    pending_timer: RefCell<Option<glib::SourceId>>,

    // Health & analytics
    h_row: adw::ActionRow,
    h_val: gtk4::Label,
    health_bar: gtk4::LevelBar,
    cap_val: gtk4::Label,
    cyc_val: gtk4::Label,
    now_val: gtk4::Label,
    analytics_row: adw::ActionRow,
    analytics_val: gtk4::Label,

    // UPower device groups
    batteries_group: adw::PreferencesGroup,
    battery_rows: RefCell<Vec<gtk4::Widget>>,
    periph_group: adw::PreferencesGroup,
    periph_rows: RefCell<Vec<gtk4::Widget>>,
    ups_group: adw::PreferencesGroup,
    ups_rows: RefCell<Vec<gtk4::Widget>>,

    // UPower history
    hist_head: gtk4::Box,
    hist_selector: gtk4::DropDown,
    range_flow: gtk4::FlowBox,
    export_btn: adw::SplitButton,
    hist_chart: HistoryChart,
    hist_chart_holder: gtk4::Box,
    hist_legend: gtk4::Widget,
    hist_summary: gtk4::Box,
    summary_rows: [(gtk4::Box, gtk4::Label); 3],
    hist_empty: gtk4::Label,
    hist_note: gtk4::Label,

    cur_range: Cell<HistoryRange>,
    hist_entries: RefCell<Vec<HistEntry>>,
    laptops: RefCell<Vec<PowerDevice>>,
    last_health: RefCell<Option<BatteryHealthSummary>>,
    last_series: RefCell<Option<PowerHistorySeries>>,
    rebuilding_selector: Cell<bool>,
    in_flight_single: Cell<bool>,
    agg_queue: RefCell<Vec<PowerDevice>>,
    agg_collected: RefCell<Vec<(PowerDevice, PowerHistorySeries)>>,
    agg_had_err: Cell<bool>,

    // Live snapshots & unit
    last_snap: RefCell<Option<TelemetrySnapshot>>,
    last_voltage_v: Cell<Option<f64>>,
    temp_unit: RefCell<String>,
}

pub struct BatteryPage {
    root: adw::PreferencesPage,
    ui: Rc<UiRefs>,
}

impl BatteryPage {
    pub fn new(ctx: PageContext) -> Self {
        // 1. Live status card
        let status_group = adw::PreferencesGroup::new();
        status_group.set_title("Battery");

        let card = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
        card.add_css_class("tile");
        let card_top = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        let card_big = gtk4::Label::new(Some("–"));
        card_big.add_css_class("big-scale-value");
        let card_state = gtk4::Label::new(Some("–"));
        card_state.add_css_class("stat-sub");
        card_state.set_xalign(0.0);
        card_state.set_wrap(true);
        card_state.set_wrap_mode(pango::WrapMode::WordChar);
        card_state.set_hexpand(true);
        card_state.set_valign(gtk4::Align::Center);
        card_top.append(&card_big);
        card_top.append(&card_state);
        card.append(&card_top);

        let stats = gtk4::FlowBox::new();
        stats.set_selection_mode(gtk4::SelectionMode::None);
        stats.set_homogeneous(true);
        stats.set_min_children_per_line(1);
        stats.set_max_children_per_line(3);
        stats.set_column_spacing(8);
        stats.set_row_spacing(8);
        let card_w = make_stat_cell(&stats, "Battery power");
        let card_v = make_stat_cell(&stats, "Voltage");
        let card_cpu = make_stat_cell(&stats, "CPU package");
        card.append(&stats);
        status_group.add(&card);

        // 2. Charge limit group
        let limit_group = adw::PreferencesGroup::new();
        limit_group.set_title("Charge limit");
        limit_group.set_description(Some(
            "Stopping below 100% slows battery wear when you are mostly plugged in.",
        ));

        let lim_box = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        lim_box.add_css_class("tile");
        let limit_top = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        let big_limit = gtk4::Label::new(Some("–"));
        big_limit.add_css_class("big-scale-value");
        let limit_hint = gtk4::Label::new(Some(""));
        limit_hint.add_css_class("stat-sub");
        limit_hint.set_xalign(0.0);
        limit_hint.set_wrap(true);
        limit_hint.set_wrap_mode(pango::WrapMode::WordChar);
        limit_hint.set_hexpand(true);
        limit_hint.set_valign(gtk4::Align::Center);

        let presets_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        presets_box.set_valign(gtk4::Align::Center);
        presets_box.add_css_class("linked");

        let limit_adj = gtk4::Adjustment::new(80.0, 20.0, 100.0, 1.0, 5.0, 0.0);
        for pct in CHARGE_PRESETS {
            let b = gtk4::Button::with_label(&format!("{pct}%"));
            b.add_css_class("numeric");
            let adj_w = limit_adj.downgrade();
            b.connect_clicked(move |_| {
                if let Some(a) = adj_w.upgrade() {
                    a.set_value(pct as f64);
                }
            });
            presets_box.append(&b);
        }
        limit_top.append(&big_limit);
        limit_top.append(&limit_hint);
        limit_top.append(&presets_box);
        lim_box.append(&limit_top);

        let limit_scale = gtk4::Scale::new(gtk4::Orientation::Horizontal, Some(&limit_adj));
        limit_scale.set_draw_value(false);
        limit_scale.set_hexpand(true);
        strip_scale_scroll(&limit_scale);
        a11y_name(&limit_scale, "Charge limit");
        for pct in CHARGE_PRESETS {
            limit_scale.add_mark(pct as f64, gtk4::PositionType::Bottom, None);
        }
        lim_box.append(&limit_scale);
        limit_group.add(&lim_box);

        let g_extra = adw::PreferencesGroup::new();
        let oneshot_row = adw::ActionRow::new();
        oneshot_row.set_title(&esc("Charge to 100% once"));
        oneshot_row.set_subtitle(&esc("For a long trip. The limit returns afterwards."));
        let oneshot_btn = action_button("Charge now", "", None);
        let hub_os = Rc::clone(&ctx.hub);
        oneshot_btn.connect_clicked(move |_| hub_os.send(GuiCommand::OneShotFullCharge));
        oneshot_row.add_suffix(&oneshot_btn);

        let limit_err_row = info_row("Charge limit unavailable", "", "dialog-warning-symbolic");
        limit_err_row.set_visible(false);
        g_extra.add(&oneshot_row);
        g_extra.add(&limit_err_row);

        // 3. Health & Analytics
        let health_group = adw::PreferencesGroup::new();
        health_group.set_title("Health");
        let (h_row, h_val) = make_value_row("Health", "Full charge vs. design capacity", true);
        let health_bar = gtk4::LevelBar::for_interval(0.0, 100.0);
        health_bar.set_valign(gtk4::Align::Center);
        health_bar.set_size_request(120, -1);
        h_row.add_suffix(&health_bar);
        let (cap_row, cap_val) = make_value_row("Capacity", "", true);
        let (cyc_row, cyc_val) = make_value_row("Charge cycles", "", true);
        let (now_row, now_val) = make_value_row("Right now", "", true);
        let (analytics_row, analytics_val) = make_value_row(
            "Power analytics",
            "Rolling average discharge and dGPU impact",
            false,
        );
        for r in [&h_row, &cap_row, &cyc_row, &now_row, &analytics_row] {
            health_group.add(r);
        }

        // 4. UPower device groups
        let batteries_group = adw::PreferencesGroup::new();
        batteries_group.set_title("Installed batteries");
        batteries_group.set_visible(false);

        let periph_group = adw::PreferencesGroup::new();
        periph_group.set_title("Peripherals");
        periph_group.set_description(Some(
            "Batteries of devices that report their level through UPower.",
        ));
        periph_group.set_visible(false);

        let ups_group = adw::PreferencesGroup::new();
        ups_group.set_title("UPS");
        ups_group.set_description(Some("Uninterruptible power supplies reported by UPower."));
        ups_group.set_visible(false);

        // 5. History section
        let hist_group = adw::PreferencesGroup::new();
        hist_group.set_title("History");
        hist_group.set_description(Some(
            "Positive power is discharge. Negative power is charging.",
        ));
        let export_menu = gio::Menu::new();
        export_menu.append(Some("Export CSV…"), Some("battery.export-csv"));
        export_menu.append(Some("Export JSON…"), Some("battery.export-json"));
        let export_btn = adw::SplitButton::new();
        let export_inner = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        export_inner.append(&gtk4::Image::from_icon_name("document-save-symbolic"));
        export_inner.append(&gtk4::Label::new(Some("Export")));
        export_btn.set_child(Some(&export_inner));
        export_btn.set_menu_model(Some(&export_menu));
        export_btn.set_valign(gtk4::Align::Center);
        export_btn.set_sensitive(false);
        export_btn.set_tooltip_text(Some(
            "Export recorded charge, power, and voltage history (CSV or JSON)",
        ));
        hist_group.set_header_suffix(Some(&export_btn));
        let hist_tile = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
        hist_tile.add_css_class("tile");

        let hist_head = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        let empty_list = gtk4::StringList::new(&[]);
        let hist_selector = gtk4::DropDown::new(Some(empty_list), gtk4::Expression::NONE);
        hist_selector.set_hexpand(true);
        hist_selector.set_focusable(true);
        hist_selector.set_sensitive(false);
        a11y_name(&hist_selector, "Battery history device");
        hist_head.append(&hist_selector);

        let range_flow = gtk4::FlowBox::new();
        range_flow.set_selection_mode(gtk4::SelectionMode::None);
        range_flow.set_homogeneous(true);
        range_flow.set_min_children_per_line(1);
        range_flow.set_max_children_per_line(4);
        range_flow.set_column_spacing(6);
        range_flow.set_row_spacing(6);
        range_flow.set_hexpand(true);

        let range_buttons: Vec<(HistoryRange, gtk4::ToggleButton)> = {
            let mut first_tb: Option<gtk4::ToggleButton> = None;
            let mut btns = Vec::new();
            for (idx, (lbl, rng)) in [
                ("1h", HistoryRange::H1),
                ("6h", HistoryRange::H6),
                ("24h", HistoryRange::H24),
                ("7d", HistoryRange::D7),
            ]
            .into_iter()
            .enumerate()
            {
                let tb = gtk4::ToggleButton::with_label(lbl);
                tb.add_css_class("preset-chip");
                tb.add_css_class("numeric");
                tb.set_tooltip_text(Some(&format!("Show the last {lbl} of history")));
                if let Some(ref g) = first_tb {
                    tb.set_group(Some(g));
                } else {
                    first_tb = Some(tb.clone());
                }
                if idx == 2 {
                    tb.set_active(true);
                }
                range_flow.append(&tb);
                if let Some(child) = tb.parent() {
                    child.set_focusable(false);
                }
                btns.push((rng, tb));
            }
            btns
        };
        hist_head.append(&range_flow);
        hist_tile.append(&hist_head);

        let hist_chart = HistoryChart::new();
        hist_chart.widget().set_hexpand(true);
        let hist_chart_holder = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        hist_chart_holder.append(hist_chart.widget());
        hist_chart_holder.set_visible(false);
        hist_tile.append(&hist_chart_holder);

        let hist_legend = hist_chart.legend_widget();
        hist_legend.set_visible(false);
        hist_tile.append(&hist_legend);

        let hist_summary = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        hist_summary.set_visible(false);
        let make_sum_row = |caption: &str| {
            let r = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
            r.set_hexpand(true);
            let cap = gtk4::Label::new(Some(caption));
            cap.add_css_class("stat-caption");
            cap.set_xalign(0.0);
            cap.set_hexpand(true);
            let val = gtk4::Label::new(Some("–"));
            val.add_css_class("numeric");
            val.add_css_class("section-caption");
            val.set_xalign(1.0);
            val.set_wrap(true);
            val.set_wrap_mode(pango::WrapMode::WordChar);
            r.append(&cap);
            r.append(&val);
            hist_summary.append(&r);
            (r, val)
        };
        let summary_rows = [
            make_sum_row("Charge level"),
            make_sum_row("Power"),
            make_sum_row("Voltage"),
        ];
        hist_tile.append(&hist_summary);

        let hist_empty = gtk4::Label::new(Some(EMPTY_TEXT));
        hist_empty.add_css_class("monitor-note");
        hist_empty.set_xalign(0.0);
        hist_empty.set_wrap(true);
        hist_empty.set_wrap_mode(pango::WrapMode::WordChar);
        hist_empty.set_visible(false);
        hist_tile.append(&hist_empty);

        let hist_note = gtk4::Label::new(Some("History needs UPower."));
        hist_note.add_css_class("monitor-note");
        hist_note.set_xalign(0.0);
        hist_note.set_wrap(true);
        hist_note.set_wrap_mode(pango::WrapMode::WordChar);
        hist_tile.append(&hist_note);

        hist_group.add(&hist_tile);

        let root = prefs_scroll_page(&[
            &status_group,
            &limit_group,
            &g_extra,
            &health_group,
            &batteries_group,
            &periph_group,
            &ups_group,
            &hist_group,
        ]);

        let ui = Rc::new(UiRefs {
            ctx,
            card_big,
            card_state,
            card_w,
            card_v,
            card_cpu,
            limit_top,
            big_limit,
            limit_hint,
            presets_box,
            limit_adj: limit_adj.clone(),
            limit_scale,
            oneshot_row,
            limit_err_row,
            current_limit: Cell::new(None),
            limit_cap_avail: Cell::new(None),
            quiet: Cell::new(false),
            pending_timer: RefCell::new(None),
            h_row,
            h_val,
            health_bar,
            cap_val,
            cyc_val,
            now_val,
            analytics_row,
            analytics_val,
            batteries_group,
            battery_rows: RefCell::new(Vec::new()),
            periph_group,
            periph_rows: RefCell::new(Vec::new()),
            ups_group,
            ups_rows: RefCell::new(Vec::new()),
            hist_head,
            hist_selector: hist_selector.clone(),
            range_flow,
            export_btn: export_btn.clone(),
            hist_chart,
            hist_chart_holder,
            hist_legend,
            hist_summary,
            summary_rows,
            hist_empty,
            hist_note,
            cur_range: Cell::new(HistoryRange::H24),
            hist_entries: RefCell::new(Vec::new()),
            laptops: RefCell::new(Vec::new()),
            last_health: RefCell::new(None),
            last_series: RefCell::new(None),
            rebuilding_selector: Cell::new(false),
            in_flight_single: Cell::new(false),
            agg_queue: RefCell::new(Vec::new()),
            agg_collected: RefCell::new(Vec::new()),
            agg_had_err: Cell::new(false),
            last_snap: RefCell::new(None),
            last_voltage_v: Cell::new(None),
            temp_unit: RefCell::new("C".into()),
        });

        // Charge limit slider debounced commit (700 ms)
        let ui_lim = Rc::downgrade(&ui);
        limit_adj.connect_value_changed(move |adj| {
            let Some(u) = ui_lim.upgrade() else { return };
            let v = adj.value().round() as i64;
            u.big_limit.set_text(&format!("{v}%"));
            u.limit_hint.set_text(charge_limit_hint(v));
            if u.quiet.get() {
                return;
            }
            if let Some(id) = u.pending_timer.borrow_mut().take() {
                id.remove();
            }
            let ui_t = Rc::downgrade(&u);
            let id = glib::timeout_add_local_once(
                Duration::from_millis(u64::from(CHARGE_DEBOUNCE_MS)),
                move || {
                    if let Some(u2) = ui_t.upgrade() {
                        u2.pending_timer.borrow_mut().take();
                        commit_charge_limit(&u2);
                    }
                },
            );
            *u.pending_timer.borrow_mut() = Some(id);
        });

        // History device selector
        let ui_dev = Rc::downgrade(&ui);
        hist_selector.connect_selected_notify(move |_| {
            let Some(u) = ui_dev.upgrade() else { return };
            if u.rebuilding_selector.get() {
                return;
            }
            request_selected_history(&u);
        });

        // Range chip toggles (linked radio group)
        for (rng, tb) in range_buttons {
            let ui_r = Rc::downgrade(&ui);
            tb.connect_toggled(move |b| {
                if !b.is_active() {
                    return;
                }
                let Some(u) = ui_r.upgrade() else { return };
                if u.cur_range.get() != rng {
                    u.cur_range.set(rng);
                    request_selected_history(&u);
                }
            });
        }

        let export_history = {
            let ui_ex = Rc::downgrade(&ui);
            Rc::new(move |as_json: bool| {
                let Some(u) = ui_ex.upgrade() else { return };
                let Some(series) = u.last_series.borrow().clone() else {
                    (u.ctx.toast)("No battery history loaded to export yet.");
                    return;
                };
                let dev_name = current_hist_entry(&u)
                    .map(|e| e.name)
                    .unwrap_or_else(|| "Battery".to_string());
                let range_lbl = match u.cur_range.get() {
                    HistoryRange::H1 => "1h",
                    HistoryRange::H6 => "6h",
                    HistoryRange::H24 => "24h",
                    HistoryRange::D7 => "7d",
                };
                let (ext, content) = if as_json {
                    let h = u.last_health.borrow().clone();
                    (
                        "json",
                        format_battery_history_json(&dev_name, range_lbl, h.as_ref(), &series),
                    )
                } else {
                    (
                        "csv",
                        format_battery_history_csv(&dev_name, range_lbl, &series),
                    )
                };
                let fd = gtk4::FileDialog::builder()
                    .title("Export Battery History")
                    .initial_name(format!("asusius-battery-history.{ext}"))
                    .build();
                let toast_cb = Rc::clone(&u.ctx.toast);
                fd.save(Some(&u.ctx.window), gio::Cancellable::NONE, move |res| {
                    if let Ok(file) = res {
                        if let Some(path) = file.path() {
                            match std::fs::write(&path, &content) {
                                Ok(()) => toast_cb(&format!(
                                    "Battery history exported to {}",
                                    path.display()
                                )),
                                Err(e) => toast_cb(&format!("History export failed: {e}")),
                            }
                        }
                    }
                });
            })
        };

        let ex_primary = Rc::clone(&export_history);
        export_btn.connect_clicked(move |_| ex_primary(false));

        let bat_actions = gio::SimpleActionGroup::new();
        let ex_csv = Rc::clone(&export_history);
        let a_csv = gio::SimpleAction::new("export-csv", None);
        a_csv.connect_activate(move |_, _| ex_csv(false));
        let ex_json = Rc::clone(&export_history);
        let a_json = gio::SimpleAction::new("export-json", None);
        a_json.connect_activate(move |_, _| ex_json(true));
        bat_actions.add_action(&a_csv);
        bat_actions.add_action(&a_json);
        root.insert_action_group("battery", Some(&bat_actions));

        Self { root, ui }
    }
}

impl Drop for BatteryPage {
    fn drop(&mut self) {
        if let Some(id) = self.ui.pending_timer.borrow_mut().take() {
            id.remove();
        }
    }
}

fn commit_charge_limit(ui: &UiRefs) {
    let raw = ui.limit_adj.value().round() as i64;
    match validate_charge_limit(raw) {
        Ok(v) => {
            if ui.current_limit.get() != Some(v) {
                ui.current_limit.set(Some(v));
                ui.ctx.hub.send(GuiCommand::SetChargeLimit(v));
            }
        }
        Err(e) => {
            (ui.ctx.toast)(&format!("Invalid charge limit: {e}"));
        }
    }
}

fn flush_charge_limit(ui: &UiRefs) {
    if let Some(id) = ui.pending_timer.borrow_mut().take() {
        id.remove();
        commit_charge_limit(ui);
    }
}

fn update_limit_availability(ui: &UiRefs, cap: Option<&CapStatus>) {
    if let Some(c) = cap {
        ui.limit_cap_avail.set(Some(c.available));
        if !c.available {
            ui.limit_scale.set_sensitive(false);
            ui.presets_box.set_sensitive(false);
            ui.oneshot_row.set_sensitive(false);
            let msg = if c.reason.is_empty() {
                "Not available right now: the charge limit could not be read. Check that the asusd service is running, then press Refresh."
            } else {
                &c.reason
            };
            ui.limit_err_row.set_subtitle(&esc(msg));
            ui.limit_err_row.set_tooltip_text(Some(msg));
            ui.limit_err_row.set_visible(true);
            return;
        }
    }
    if ui.limit_cap_avail.get() == Some(true) || ui.current_limit.get().is_some() {
        ui.limit_err_row.set_visible(false);
        ui.limit_err_row.set_tooltip_text(None);
        ui.limit_scale.set_sensitive(true);
        ui.presets_box.set_sensitive(true);
        ui.oneshot_row.set_sensitive(true);
    }
}

fn render_live_card(ui: &UiRefs) {
    let snap_opt = ui.last_snap.borrow().clone();
    let Some(snap) = snap_opt else {
        return;
    };
    let unit = ui.temp_unit.borrow().clone();
    let pct_txt = snap
        .battery
        .percent
        .map(|p| format!("{p}%"))
        .unwrap_or_else(|| "–".into());
    ui.card_big.set_text(&pct_txt);
    ui.card_state
        .set_text(&state_text(snap.battery.status.as_deref()));

    ui.card_w.set_text(
        &snap
            .battery
            .power_w
            .filter(|w| w.is_finite())
            .map(|w| format!("{w:.1} W"))
            .unwrap_or_else(|| "–".into()),
    );
    let v_opt = snap
        .battery
        .voltage_v
        .or_else(|| ui.last_voltage_v.get())
        .filter(|v| v.is_finite());
    ui.card_v.set_text(
        &v_opt
            .map(|v| format!("{v:.2} V"))
            .unwrap_or_else(|| "–".into()),
    );

    let cpu_txt = match (
        snap.cpu.package_power_w.filter(|w| w.is_finite()),
        snap.cpu.temp_c.filter(|t| t.is_finite()),
    ) {
        (Some(w), Some(t)) => format!("{w:.1} W · {}", fmt_temp(Some(t), &unit)),
        (Some(w), None) => format!("{w:.1} W"),
        (None, Some(t)) => fmt_temp(Some(t), &unit),
        (None, None) => "–".into(),
    };
    ui.card_cpu.set_text(&cpu_txt);

    let st_low = snap
        .battery
        .status
        .as_deref()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "–".into());
    let w_str = snap
        .battery
        .power_w
        .filter(|w| w.is_finite())
        .map(|w| format!("{w:.1} W"))
        .unwrap_or_else(|| "–".into());
    let mut now_parts = vec![pct_txt, st_low.clone(), w_str];
    if st_low == "discharging" {
        if let Some(other_w) = compute_power_budget(
            snap.battery.power_w,
            snap.cpu.package_power_w,
            snap.dgpu.power_w,
        ) {
            if let Some(cpu_w) = snap.cpu.package_power_w.filter(|w| w.is_finite()) {
                now_parts.push(format!(
                    "CPU {cpu_w:.1} W · Platform & Display {other_w:.1} W"
                ));
            } else {
                now_parts.push(format!("Platform & Display {other_w:.1} W"));
            }
        }
    }
    ui.now_val.set_text(&now_parts.join(" · "));
}

fn current_hist_entry(ui: &UiRefs) -> Option<HistEntry> {
    let entries = ui.hist_entries.borrow();
    if entries.is_empty() {
        return None;
    }
    let idx = ui.hist_selector.selected() as usize;
    entries.get(idx).cloned()
}

fn set_history_available(ui: &UiRefs, have: bool, device_count_zero_upower_ok: bool) {
    ui.hist_note.set_visible(!have);
    if !have {
        ui.hist_note.set_text(if device_count_zero_upower_ok {
            "No battery devices reported."
        } else {
            "Charge history requires the desktop power service (UPower)."
        });
        ui.hist_head.set_visible(false);
        ui.hist_chart_holder.set_visible(false);
        ui.hist_legend.set_visible(false);
        ui.hist_summary.set_visible(false);
        ui.hist_empty.set_visible(false);
        *ui.last_series.borrow_mut() = None;
        ui.export_btn.set_sensitive(false);
    } else {
        ui.hist_head.set_visible(true);
    }
}

fn request_selected_history(ui: &UiRefs) {
    let Some(entry) = current_hist_entry(ui) else {
        return;
    };
    let range = ui.cur_range.get();
    ui.hist_legend.set_visible(false);
    ui.hist_summary.set_visible(false);
    ui.hist_chart_holder.set_visible(false);
    ui.hist_empty.set_text("Loading battery history…");
    ui.hist_empty.set_visible(true);

    ui.agg_queue.borrow_mut().clear();
    ui.agg_collected.borrow_mut().clear();
    ui.agg_had_err.set(false);
    ui.in_flight_single.set(false);

    if entry.is_aggregate {
        let laptops = ui.laptops.borrow().clone();
        if let Some(first) = laptops.first().cloned() {
            *ui.agg_queue.borrow_mut() = laptops;
            ui.ctx.hub.send(GuiCommand::FetchUPowerDeviceHistory {
                range,
                device_path: Some(first.object_path),
            });
        }
    } else {
        ui.in_flight_single.set(true);
        ui.ctx.hub.send(GuiCommand::FetchUPowerDeviceHistory {
            range,
            device_path: entry.device_path,
        });
    }
}

fn render_history_series(
    ui: &UiRefs,
    series: PowerHistorySeries,
    range: HistoryRange,
    had_err: bool,
) {
    let mut tmin = f64::INFINITY;
    let mut tmax = f64::NEG_INFINITY;
    let mut has_pts = false;
    for pt in series
        .percent
        .iter()
        .chain(series.watts.iter())
        .chain(series.voltage.iter())
    {
        if pt.ts.is_finite() && pt.value.is_finite() {
            has_pts = true;
            tmin = tmin.min(pt.ts);
            tmax = tmax.max(pt.ts);
        }
    }

    if !has_pts {
        let msg = if had_err {
            "Could not load battery history."
        } else {
            EMPTY_TEXT
        };
        ui.hist_empty.set_text(msg);
        ui.hist_empty.set_visible(true);
        ui.hist_chart_holder.set_visible(false);
        ui.hist_legend.set_visible(false);
        ui.hist_summary.set_visible(false);
        ui.hist_chart.set_empty_text(msg);
        *ui.last_series.borrow_mut() = None;
        ui.export_btn.set_sensitive(false);
        for (_, lbl) in &ui.summary_rows {
            lbl.set_text("–");
        }
        return;
    }

    *ui.last_series.borrow_mut() = Some(series.clone());
    ui.export_btn.set_sensitive(true);

    if had_err {
        ui.hist_empty.set_text("Some history could not be loaded.");
        ui.hist_empty.set_visible(true);
    } else {
        ui.hist_empty.set_visible(false);
    }

    let now = now_wall_s();
    let target_span = f64::from(range.timespan_secs());
    let (t_end, span_s) = if tmax >= now - target_span && tmax <= now + 120.0 {
        (now.max(tmax), target_span)
    } else {
        (tmax, (tmax - tmin).max(60.0))
    };

    ui.hist_chart
        .set_data(t_end, span_s, series.clone(), Vec::new());
    ui.hist_chart_holder.set_visible(true);
    ui.hist_legend.set_visible(true);
    ui.hist_summary.set_visible(true);

    let specs: [(&[HistoryPoint], &str, usize); 3] = [
        (&series.percent, "%", 0),
        (&series.watts, " W", 1),
        (&series.voltage, " V", 2),
    ];
    for (idx, (pts, unit, prec)) in specs.into_iter().enumerate() {
        let (row, lbl) = &ui.summary_rows[idx];
        if let Some((latest, lo, hi)) = series_summary(pts) {
            row.set_visible(true);
            lbl.set_text(&format!(
                "latest {latest:.prec$}{unit} · min {lo:.prec$}{unit} · max {hi:.prec$}{unit}"
            ));
        } else {
            row.set_visible(false);
            lbl.set_text("–");
        }
    }
}

fn build_device_row(d: &PowerDevice) -> gtk4::Widget {
    let row = adw::ActionRow::new();
    row.set_title(&esc(&device_name(d)));
    row.set_subtitle(&esc(&device_subtitle(d)));
    row.set_subtitle_lines(0);
    let val = gtk4::Label::new(Some(&device_level_text(d)));
    val.add_css_class("numeric");
    val.add_css_class("dim-label");
    val.set_xalign(1.0);
    val.set_valign(gtk4::Align::Center);
    row.add_suffix(&val);
    row.upcast()
}

fn rebuild_upower_inventory(ui: &UiRefs, devices: &[PowerDevice]) {
    let mut laptops = Vec::new();
    let mut peripherals = Vec::new();
    let mut ups = Vec::new();

    for d in devices {
        if !d.is_present {
            continue;
        }
        match d.kind {
            PowerDeviceKind::LinePower | PowerDeviceKind::Display | PowerDeviceKind::Unknown => {}
            PowerDeviceKind::Laptop => laptops.push(d.clone()),
            PowerDeviceKind::Peripheral => peripherals.push(d.clone()),
            PowerDeviceKind::Ups => ups.push(d.clone()),
        }
    }

    *ui.laptops.borrow_mut() = laptops.clone();

    let shown_laptops: &[PowerDevice] = if laptops.len() > 1 { &laptops } else { &[] };
    for (grp, store_ref, list) in [
        (&ui.batteries_group, &ui.battery_rows, shown_laptops),
        (&ui.periph_group, &ui.periph_rows, peripherals.as_slice()),
        (&ui.ups_group, &ui.ups_rows, ups.as_slice()),
    ] {
        {
            let mut rows = store_ref.borrow_mut();
            clear_pref_group_rows(grp, &mut rows);
            for d in list {
                let w = build_device_row(d);
                grp.add(&w);
                rows.push(w);
            }
        }
        grp.set_visible(!list.is_empty());
    }

    let have = !laptops.is_empty() || !peripherals.is_empty() || !ups.is_empty();
    set_history_available(ui, have, true);
    if !have {
        ui.hist_entries.borrow_mut().clear();
        ui.hist_selector.set_sensitive(false);
        return;
    }

    let mut entries = Vec::new();
    for d in &laptops {
        entries.push(HistEntry {
            key: d.object_path.clone(),
            name: device_name(d),
            is_aggregate: false,
            device_path: Some(d.object_path.clone()),
        });
    }
    if laptops.len() >= 2 {
        entries.push(HistEntry {
            key: AGGREGATE_KEY.into(),
            name: "All batteries".into(),
            is_aggregate: true,
            device_path: None,
        });
    }
    for d in &peripherals {
        entries.push(HistEntry {
            key: d.object_path.clone(),
            name: device_name(d),
            is_aggregate: false,
            device_path: Some(d.object_path.clone()),
        });
    }
    for d in &ups {
        entries.push(HistEntry {
            key: d.object_path.clone(),
            name: device_name(d),
            is_aggregate: false,
            device_path: Some(d.object_path.clone()),
        });
    }

    // Disambiguate repeated names
    let dev_by_path: BTreeMap<&str, &PowerDevice> = laptops
        .iter()
        .chain(peripherals.iter())
        .chain(ups.iter())
        .map(|d| (d.object_path.as_str(), d))
        .collect();
    let mut seen = BTreeSet::new();
    for e in &mut entries {
        if !seen.insert(e.name.clone()) {
            if let Some(dp) = e.device_path.as_deref().and_then(|p| dev_by_path.get(p)) {
                let base = device_path_base(dp);
                if !base.is_empty() && base != e.name {
                    e.name = format!("{} ({base})", e.name);
                }
            }
            seen.insert(e.name.clone());
        }
    }

    let old_sig: Vec<(String, String)> = ui
        .hist_entries
        .borrow()
        .iter()
        .map(|e| (e.key.clone(), e.name.clone()))
        .collect();
    let new_sig: Vec<(String, String)> = entries
        .iter()
        .map(|e| (e.key.clone(), e.name.clone()))
        .collect();
    if old_sig == new_sig {
        return;
    }

    let prev_key = current_hist_entry(ui).map(|e| e.key);
    *ui.hist_entries.borrow_mut() = entries.clone();

    ui.rebuilding_selector.set(true);
    let name_refs: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    ui.hist_selector
        .set_model(Some(&gtk4::StringList::new(&name_refs)));
    ui.hist_selector.set_sensitive(!entries.is_empty());
    let sel_idx = prev_key
        .as_deref()
        .and_then(|pk| entries.iter().position(|e| e.key == pk))
        .unwrap_or(0);
    ui.hist_selector.set_selected(sel_idx as u32);
    ui.rebuilding_selector.set(false);
}

impl PageWidget for BatteryPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.ui.ctx.hub.send(GuiCommand::FetchCapabilities);
        self.ui.ctx.hub.send(GuiCommand::FetchBatteryAnalytics);
        let entry = current_hist_entry(&self.ui);
        let range = self.ui.cur_range.get();
        if let Some(e) = entry {
            if e.is_aggregate {
                request_selected_history(&self.ui);
            } else {
                self.ui.in_flight_single.set(true);
                self.ui.ctx.hub.send(GuiCommand::FetchUPowerDeviceHistory {
                    range,
                    device_path: e.device_path,
                });
            }
        } else {
            self.ui.in_flight_single.set(true);
            self.ui.ctx.hub.send(GuiCommand::FetchUPowerDeviceHistory {
                range,
                device_path: None,
            });
        }
    }

    fn on_hidden(&mut self) {
        flush_charge_limit(&self.ui);
        self.ui.agg_queue.borrow_mut().clear();
        self.ui.agg_collected.borrow_mut().clear();
        *self.ui.last_series.borrow_mut() = None;
        self.ui.export_btn.set_sensitive(false);
        self.ui.in_flight_single.set(false);
    }

    fn on_refresh(&mut self) {
        self.on_shown();
    }

    fn on_breakpoint(&mut self, level: u8) {
        let narrow = level >= 3;
        self.ui.limit_top.set_orientation(if narrow {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.ui.presets_box.set_halign(if narrow {
            gtk4::Align::Start
        } else {
            gtk4::Align::Fill
        });
        self.ui.hist_head.set_orientation(if narrow {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.ui
            .range_flow
            .set_max_children_per_line(if narrow { 2 } else { 4 });
        for (row, val) in &self.ui.summary_rows {
            row.set_orientation(if narrow {
                gtk4::Orientation::Vertical
            } else {
                gtk4::Orientation::Horizontal
            });
            row.set_spacing(if narrow { 2 } else { 8 });
            val.set_xalign(if narrow { 0.0 } else { 1.0 });
        }
    }

    fn on_temp_unit_changed(&mut self, unit: &str) {
        *self.ui.temp_unit.borrow_mut() = unit.to_string();
        render_live_card(&self.ui);
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        *self.ui.temp_unit.borrow_mut() = temp_unit.to_string();
        *self.ui.last_snap.borrow_mut() = Some(snap.clone());
        render_live_card(&self.ui);
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        match ev {
            GuiEvent::CapabilitiesLoaded { caps, .. } => {
                update_limit_availability(&self.ui, caps.get(&Capability::BatteryThreshold));
            }
            GuiEvent::UPowerLoaded {
                devices,
                series,
                range,
                err,
            } => {
                if devices.is_empty() && err.is_some() {
                    set_history_available(&self.ui, false, false);
                    return;
                }
                let prev_entries_empty = self.ui.hist_entries.borrow().is_empty();
                rebuild_upower_inventory(&self.ui, devices);
                if *range != self.ui.cur_range.get() {
                    return;
                }

                // If aggregate queue is active, collect per-laptop series sequentially
                let has_agg = !self.ui.agg_queue.borrow().is_empty();
                if has_agg {
                    let next_opt = {
                        let mut q = self.ui.agg_queue.borrow_mut();
                        if q.is_empty() {
                            None
                        } else {
                            let done_dev = q.remove(0);
                            if err.is_some() {
                                self.ui.agg_had_err.set(true);
                            }
                            self.ui
                                .agg_collected
                                .borrow_mut()
                                .push((done_dev, series.clone()));
                            q.first().cloned()
                        }
                    };
                    if let Some(next_dev) = next_opt {
                        self.ui.ctx.hub.send(GuiCommand::FetchUPowerDeviceHistory {
                            range: *range,
                            device_path: Some(next_dev.object_path),
                        });
                    } else {
                        let collected = std::mem::take(&mut *self.ui.agg_collected.borrow_mut());
                        let agg = aggregate_power_series(&collected);
                        render_history_series(&self.ui, agg, *range, self.ui.agg_had_err.get());
                    }
                    return;
                }

                if self.ui.in_flight_single.get() || prev_entries_empty {
                    self.ui.in_flight_single.set(false);
                    render_history_series(&self.ui, series.clone(), *range, err.is_some());
                }
            }
            GuiEvent::BatteryAnalyticsLoaded { health, summary } => {
                *self.ui.last_health.borrow_mut() = Some((**health).clone());
                self.ui.last_voltage_v.set(health.voltage_v);
                render_live_card(&self.ui);

                if let Some(lim) = health.charge_limit {
                    self.ui.current_limit.set(Some(lim));
                    self.ui.quiet.set(true);
                    self.ui.limit_adj.set_value(lim as f64);
                    self.ui.quiet.set(false);
                    self.ui.big_limit.set_text(&format!("{lim}%"));
                    self.ui.limit_hint.set_text(charge_limit_hint(lim));
                    update_limit_availability(&self.ui, None);
                } else if self.ui.limit_cap_avail.get() == Some(false) {
                    update_limit_availability(&self.ui, None);
                }

                self.ui.h_row.set_subtitle(&esc(battery_wear_guidance(
                    health.health_pct,
                    health.charge_limit,
                )));

                if let Some(hp) = health.health_pct.filter(|v| v.is_finite()) {
                    self.ui
                        .h_val
                        .set_text(&format!("{hp:.0}% · {}", health_label(hp)));
                    self.ui.health_bar.set_value(hp.clamp(0.0, 100.0));
                } else {
                    self.ui.h_val.set_text("Unavailable");
                    self.ui.health_bar.set_value(0.0);
                }

                match (
                    health.energy_full_wh.filter(|v| v.is_finite()),
                    health.energy_full_design_wh.filter(|v| v.is_finite()),
                ) {
                    (Some(full), Some(design)) => {
                        self.ui
                            .cap_val
                            .set_text(&format!("{full:.1} of {design:.1} Wh"));
                    }
                    _ => self.ui.cap_val.set_text("–"),
                }

                match health.cycle_count {
                    Some(c) if c > 0 => self.ui.cyc_val.set_text(&c.to_string()),
                    Some(_) => self.ui.cyc_val.set_text("Not reported"),
                    None if health.energy_full_wh.is_some() => {
                        self.ui.cyc_val.set_text("Not reported")
                    }
                    None => self.ui.cyc_val.set_text("–"),
                }

                match summary.avg_discharge_watts.filter(|w| w.is_finite()) {
                    None => {
                        self.ui.analytics_val.set_text("Collecting…");
                        self.ui
                            .analytics_row
                            .set_subtitle(&esc("Rolling samples will appear here."));
                    }
                    Some(avg_w) => {
                        self.ui.analytics_val.set_text(&format!("{avg_w:.1} W avg"));
                        let mut parts =
                            vec![format!("{} discharge samples", summary.discharging_samples)];
                        if let Some(off) = summary.dgpu_sleeping_avg_watts.filter(|w| w.is_finite())
                        {
                            parts.push(format!("dGPU asleep {off:.1} W"));
                        }
                        if let Some(on) = summary.dgpu_active_avg_watts.filter(|w| w.is_finite()) {
                            parts.push(format!("dGPU awake {on:.1} W"));
                        }
                        self.ui.analytics_row.set_subtitle(&esc(&parts.join(" · ")));
                    }
                }
            }
            GuiEvent::ActionErr(_) if self.ui.pending_timer.borrow().is_none() => {
                // Re-sync charge limit from hardware if a write failed.
                self.ui.ctx.hub.send(GuiCommand::FetchBatteryAnalytics);
            }
            _ => {}
        }
    }
}
