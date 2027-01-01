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

use asusius_core::analytics::{AnalyticsSummary, DegradationPoint};
use asusius_core::models::{validate_charge_limit, CapStatus, Capability};
use asusius_sys::sampler::TelemetrySnapshot;
use asusius_sys::sysfs::BatteryHealthSummary;
use asusius_sys::upower::{
    HistoryPoint, HistoryRange, PowerDevice, PowerDeviceKind, PowerHistorySeries,
};
use gtk4::cairo;
use gtk4::gio;
use gtk4::glib;
use gtk4::pango;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::charts::{rounded_rect, Chart, ChartConfig, ChartEmptyState, ChartSeriesSpec};
use crate::pages::{
    a11y_name, action_button, clear_pref_group_rows, esc, info_row, pill_label, prefs_scroll_page,
    PageContext,
};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::theme::{connect_style_redraw, new_layout, palette, sans_font_desc};
use crate::viewmodels::fmt_temp;
use crate::widgets::HistoryChart;

const CHARGE_PRESETS: [i64; 3] = [60, 80, 100];
const CHARGE_DEBOUNCE_MS: u32 = 700;
const AGGREGATE_KEY: &str = "aggregate:all";
const EMPTY_TEXT: &str = "No history recorded for this range yet.";

fn preset_button_label(pct: i64, narrow: bool) -> &'static str {
    if narrow {
        match pct {
            60 => "60%",
            80 => "80%",
            100 => "100%",
            _ => "",
        }
    } else {
        match pct {
            60 => "60% · Desk",
            80 => "80% · Everyday",
            100 => "100% · Travel",
            _ => "",
        }
    }
}

fn preset_icon(pct: i64) -> &'static str {
    match pct {
        60 => "battery-level-60-symbolic",
        80 => "battery-level-80-symbolic",
        100 => "battery-level-100-symbolic",
        _ => "battery-symbolic",
    }
}

fn preset_tooltip(pct: i64) -> &'static str {
    match pct {
        60 => "60% · Desk: best for battery longevity when mostly plugged in",
        80 => "80% · Everyday: balanced lifespan and portable runtime",
        100 => "100% · Travel: full capacity for long trips",
        _ => "Apply charge limit preset",
    }
}

/// Compute primary status headline and caption for the live battery card.
pub fn battery_status_display(
    status: Option<&str>,
    percent: Option<u8>,
    limit: Option<i64>,
    power_w: Option<f64>,
) -> (String, String) {
    let norm = status
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .replace('_', "-");
    let paused_kind = matches!(
        norm.as_str(),
        "not charging" | "not-charging" | "full" | "fully-charged"
    );
    let above_limit = limit.is_some_and(|l| l < 100)
        && percent.is_some_and(|p| i64::from(p) >= limit.unwrap_or(100));
    if paused_kind && above_limit {
        let mut sub = "Your battery is above its charge limit.".to_string();
        if let Some(w) = power_w.filter(|v| v.is_finite() && *v > 0.2) {
            sub.push_str(&format!(" · {w:.1} W"));
        }
        return ("Charging paused · above limit".to_string(), sub);
    }

    let headline = state_text(status);
    let caption = match power_w.filter(|v| v.is_finite()) {
        Some(w) if norm == "charging" => format!("Charging at {w:.1} W"),
        Some(w) if norm == "discharging" => format!("Discharging at {w:.1} W"),
        Some(w) => format!("{w:.1} W"),
        None => "Waiting for power reading".to_string(),
    };
    (headline, caption)
}

#[derive(Clone)]
struct ChargeLimitBar {
    area: gtk4::DrawingArea,
    state: Rc<RefCell<(Option<u8>, Option<i64>)>>,
}

impl ChargeLimitBar {
    fn new() -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_height(28);
        area.set_hexpand(true);
        let state = Rc::new(RefCell::new((None::<u8>, None::<i64>)));
        connect_style_redraw(&area);
        let st = Rc::clone(&state);
        area.set_draw_func(move |_, cr, w, h| {
            let (pct_opt, lim_opt) = *st.borrow();
            draw_charge_limit_bar(cr, w as f64, h as f64, pct_opt, lim_opt);
        });
        Self { area, state }
    }

    fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    fn set_values(&self, percent: Option<u8>, limit: Option<i64>) {
        let mut st = self.state.borrow_mut();
        if *st != (percent, limit) {
            *st = (percent, limit);
            drop(st);
            self.area.queue_draw();
        }
    }
}

fn draw_charge_limit_bar(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    percent: Option<u8>,
    limit: Option<i64>,
) {
    if w < 12.0 || h < 12.0 {
        return;
    }
    let pal = palette();
    let track_h = 8.0;
    let track_y = (h - track_h).max(0.0);
    let r = track_h * 0.5;

    rounded_rect(cr, 0.0, track_y, w, track_h, r);
    cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, 0.22);
    let _ = cr.fill();

    if let Some(pct) = percent {
        let frac = (f64::from(pct) / 100.0).clamp(0.0, 1.0);
        let fw = (w * frac).max(0.0);
        if fw > 1.0 {
            rounded_rect(cr, 0.0, track_y, fw, track_h, r);
            let col = if pct <= 20 { pal.gold } else { pal.fill };
            cr.set_source_rgba(col.r, col.g, col.b, 0.92);
            let _ = cr.fill();
        }
    }

    if let Some(lim) = limit.filter(|&l| (20..100).contains(&l)) {
        let lx = ((lim as f64) / 100.0 * w).clamp(1.0, (w - 1.0).max(1.0));
        cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 0.95);
        cr.set_line_width(2.0);
        cr.move_to(lx, (track_y - 2.0).max(0.0));
        cr.line_to(lx, h);
        let _ = cr.stroke();

        let layout = new_layout(cr);
        layout.set_font_description(Some(&sans_font_desc(9.0, false)));
        layout.set_text(&format!("Limit {lim}%"));
        let (tw, _th) = layout.pixel_size();
        let twf = f64::from(tw);
        let tx = (lx - twf * 0.5).clamp(0.0, (w - twf).max(0.0));
        cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, 0.95);
        cr.move_to(tx.round(), 0.0);
        pangocairo::functions::show_layout(cr, &layout);
    }
}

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
pub(crate) struct HistEntry {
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

fn series_has_finite_points(series: &PowerHistorySeries) -> bool {
    series
        .percent
        .iter()
        .chain(series.watts.iter())
        .chain(series.voltage.iter())
        .any(|pt| pt.ts.is_finite() && pt.value.is_finite())
}

#[derive(Debug, Clone)]
pub(crate) struct DisplayedHistory {
    pub entry_key: String,
    pub device_label: String,
    pub range: HistoryRange,
    pub generation: u64,
    pub series: PowerHistorySeries,
}

#[derive(Debug, Clone)]
enum ActiveHistoryRequest {
    Single {
        entry_key: Option<String>,
        device_label: String,
        device_path: Option<String>,
        range: HistoryRange,
        generation: u64,
    },
    Aggregate {
        entry_key: String,
        device_label: String,
        queue: Vec<PowerDevice>,
        collected: Vec<(PowerDevice, PowerHistorySeries)>,
        had_err: bool,
        range: HistoryRange,
        generation: u64,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum HistoryReplyAction {
    Ignore,
    FetchNext {
        range: HistoryRange,
        device_path: String,
        generation: u64,
    },
    Render {
        series: PowerHistorySeries,
        range: HistoryRange,
        had_err: bool,
        can_export: bool,
    },
}

#[derive(Debug, Default)]
pub(crate) struct BatteryHistoryTracker {
    pub generation: u64,
    active_req: Option<ActiveHistoryRequest>,
    pub displayed: Option<DisplayedHistory>,
}

impl BatteryHistoryTracker {
    pub fn begin_request(
        &mut self,
        entry: Option<&HistEntry>,
        laptops: &[PowerDevice],
        range: HistoryRange,
    ) -> Option<(HistoryRange, Option<String>, u64)> {
        self.displayed = None;
        self.generation = self.generation.saturating_add(1);
        let gen = self.generation;
        match entry {
            Some(e) if e.is_aggregate => {
                let first = laptops.first()?.clone();
                let first_path = first.object_path.clone();
                self.active_req = Some(ActiveHistoryRequest::Aggregate {
                    entry_key: e.key.clone(),
                    device_label: e.name.clone(),
                    queue: laptops.to_vec(),
                    collected: Vec::new(),
                    had_err: false,
                    range,
                    generation: gen,
                });
                Some((range, Some(first_path), gen))
            }
            Some(e) => {
                self.active_req = Some(ActiveHistoryRequest::Single {
                    entry_key: Some(e.key.clone()),
                    device_label: e.name.clone(),
                    device_path: e.device_path.clone(),
                    range,
                    generation: gen,
                });
                Some((range, e.device_path.clone(), gen))
            }
            None => {
                self.active_req = Some(ActiveHistoryRequest::Single {
                    entry_key: None,
                    device_label: "Battery".into(),
                    device_path: None,
                    range,
                    generation: gen,
                });
                Some((range, None, gen))
            }
        }
    }

    pub fn invalidate_for_disappearance(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.active_req = None;
        self.displayed = None;
    }

    pub fn cancel_in_flight(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.active_req = None;
        self.displayed = None;
    }

    pub fn on_loaded(
        &mut self,
        loaded_dev: Option<&str>,
        loaded_range: HistoryRange,
        loaded_gen: u64,
        series: PowerHistorySeries,
        had_err: bool,
        current_entry: Option<&HistEntry>,
    ) -> HistoryReplyAction {
        let Some(req) = self.active_req.take() else {
            return HistoryReplyAction::Ignore;
        };
        if loaded_gen != self.generation {
            self.active_req = Some(req);
            return HistoryReplyAction::Ignore;
        }
        match req {
            ActiveHistoryRequest::Single {
                entry_key,
                device_label,
                device_path,
                range,
                generation,
            } => {
                let dev_matches = match (&device_path, loaded_dev) {
                    (Some(exp), Some(got)) => exp == got,
                    (Some(_), None) => false,
                    (None, _) => true,
                };
                if loaded_range != range || !dev_matches {
                    self.active_req = Some(ActiveHistoryRequest::Single {
                        entry_key,
                        device_label,
                        device_path,
                        range,
                        generation,
                    });
                    return HistoryReplyAction::Ignore;
                }
                let final_key = entry_key
                    .or_else(|| current_entry.map(|e| e.key.clone()))
                    .or_else(|| loaded_dev.map(ToString::to_string))
                    .unwrap_or_else(|| "Battery".into());
                let final_label = current_entry
                    .filter(|e| entry_key_matches(&e.key, &final_key))
                    .map(|e| e.name.clone())
                    .unwrap_or(device_label);
                let has_pts = series_has_finite_points(&series);
                if has_pts {
                    self.displayed = Some(DisplayedHistory {
                        entry_key: final_key,
                        device_label: final_label,
                        range,
                        generation,
                        series: series.clone(),
                    });
                } else {
                    self.displayed = None;
                }
                HistoryReplyAction::Render {
                    series,
                    range,
                    had_err,
                    can_export: has_pts,
                }
            }
            ActiveHistoryRequest::Aggregate {
                entry_key,
                device_label,
                mut queue,
                mut collected,
                had_err: mut agg_err,
                range,
                generation,
            } => {
                let expected_first = queue.first().map(|d| d.object_path.as_str());
                if loaded_range != range || expected_first != loaded_dev || queue.is_empty() {
                    self.active_req = Some(ActiveHistoryRequest::Aggregate {
                        entry_key,
                        device_label,
                        queue,
                        collected,
                        had_err: agg_err,
                        range,
                        generation,
                    });
                    return HistoryReplyAction::Ignore;
                }
                let done_dev = queue.remove(0);
                if had_err {
                    agg_err = true;
                }
                collected.push((done_dev, series));
                if let Some(next_dev) = queue.first().cloned() {
                    let next_path = next_dev.object_path.clone();
                    self.active_req = Some(ActiveHistoryRequest::Aggregate {
                        entry_key,
                        device_label,
                        queue,
                        collected,
                        had_err: agg_err,
                        range,
                        generation,
                    });
                    HistoryReplyAction::FetchNext {
                        range,
                        device_path: next_path,
                        generation,
                    }
                } else {
                    let agg = aggregate_power_series(&collected);
                    let has_pts = series_has_finite_points(&agg);
                    if has_pts {
                        self.displayed = Some(DisplayedHistory {
                            entry_key,
                            device_label,
                            range,
                            generation,
                            series: agg.clone(),
                        });
                    } else {
                        self.displayed = None;
                    }
                    HistoryReplyAction::Render {
                        series: agg,
                        range,
                        had_err: agg_err,
                        can_export: has_pts,
                    }
                }
            }
        }
    }

    pub fn displayed_for_export(
        &self,
        selected_key: Option<&str>,
        selected_range: HistoryRange,
    ) -> Option<&DisplayedHistory> {
        let disp = self.displayed.as_ref()?;
        let sel = selected_key?;
        if disp.entry_key == sel
            && disp.range == selected_range
            && disp.generation == self.generation
            && series_has_finite_points(&disp.series)
        {
            Some(disp)
        } else {
            None
        }
    }
}

fn entry_key_matches(a: &str, b: &str) -> bool {
    a == b
}

struct UiRefs {
    ctx: PageContext,

    // Live status card
    card_big: gtk4::Label,
    card_state: gtk4::Label,
    card_sub: gtk4::Label,
    charge_bar: ChargeLimitBar,
    card_v: gtk4::Label,
    card_cpu: gtk4::Label,

    // Charge limit controls
    limit_top: gtk4::Box,
    big_limit: gtk4::Label,
    custom_pill: gtk4::Label,
    limit_hint: gtk4::Label,
    presets_box: gtk4::Box,
    preset_btns: Vec<(i64, gtk4::Button, gtk4::Label)>,
    limit_adj: gtk4::Adjustment,
    limit_scale: gtk4::Scale,
    oneshot_row: adw::ActionRow,
    oneshot_badge: gtk4::Label,
    fake_mode: bool,
    limit_err_row: adw::ActionRow,
    current_limit: Cell<Option<i64>>,
    last_known_limit: Cell<Option<i64>>,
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

    // Efficiency comparison & wear trend
    eff_group: adw::PreferencesGroup,
    eff_rows: RefCell<Vec<gtk4::Widget>>,
    wear_row: adw::ActionRow,
    wear_val: gtk4::Label,
    wear_chart: Chart,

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
    hist_tracker: RefCell<BatteryHistoryTracker>,
    rebuilding_selector: Cell<bool>,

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

        let card = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        card.add_css_class("tile");
        let card_top = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
        let card_big = gtk4::Label::new(Some("–"));
        card_big.add_css_class("big-scale-value");
        card_big.set_valign(gtk4::Align::Center);
        let status_box = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        status_box.set_hexpand(true);
        status_box.set_valign(gtk4::Align::Center);
        let card_state = gtk4::Label::new(Some("–"));
        card_state.add_css_class("panel-title");
        card_state.set_xalign(0.0);
        card_state.set_wrap(true);
        card_state.set_wrap_mode(pango::WrapMode::WordChar);
        let card_sub = gtk4::Label::new(Some("Reading battery status…"));
        card_sub.add_css_class("stat-sub");
        card_sub.set_xalign(0.0);
        card_sub.set_wrap(true);
        card_sub.set_wrap_mode(pango::WrapMode::WordChar);
        status_box.append(&card_state);
        status_box.append(&card_sub);
        card_top.append(&card_big);
        card_top.append(&status_box);
        card.append(&card_top);

        let charge_bar = ChargeLimitBar::new();
        card.append(charge_bar.widget());
        status_group.add(&card);

        // 2. Charge limit group
        let limit_group = adw::PreferencesGroup::new();
        limit_group.set_title("Charge limit");
        limit_group.set_description(Some(
            "Stopping below 100% slows battery wear when you are mostly plugged in.",
        ));

        let lim_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        lim_box.add_css_class("tile");
        let limit_top = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        let lim_val_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        lim_val_box.set_valign(gtk4::Align::Center);
        let big_limit = gtk4::Label::new(Some("–"));
        big_limit.add_css_class("big-scale-value");
        let custom_pill = pill_label("Custom", "dim");
        custom_pill.set_visible(false);
        lim_val_box.append(&big_limit);
        lim_val_box.append(&custom_pill);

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
        let mut preset_btns = Vec::with_capacity(CHARGE_PRESETS.len());
        for pct in CHARGE_PRESETS {
            let b = gtk4::Button::new();
            let inner = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            inner.set_halign(gtk4::Align::Center);
            inner.set_valign(gtk4::Align::Center);
            let ico = gtk4::Image::from_icon_name(preset_icon(pct));
            ico.set_pixel_size(14);
            let lbl = gtk4::Label::new(Some(preset_button_label(pct, false)));
            inner.append(&ico);
            inner.append(&lbl);
            b.set_child(Some(&inner));
            b.add_css_class("numeric");
            b.set_tooltip_text(Some(preset_tooltip(pct)));
            let adj_w = limit_adj.downgrade();
            b.connect_clicked(move |_| {
                if let Some(a) = adj_w.upgrade() {
                    a.set_value(pct as f64);
                }
            });
            presets_box.append(&b);
            preset_btns.push((pct, b, lbl));
        }
        limit_top.append(&lim_val_box);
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

        let end_labels = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let min_lbl = gtk4::Label::new(Some("20%"));
        min_lbl.add_css_class("caption");
        min_lbl.add_css_class("dim-label");
        min_lbl.add_css_class("numeric");
        let end_spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        end_spacer.set_hexpand(true);
        let max_lbl = gtk4::Label::new(Some("100%"));
        max_lbl.add_css_class("caption");
        max_lbl.add_css_class("dim-label");
        max_lbl.add_css_class("numeric");
        end_labels.append(&min_lbl);
        end_labels.append(&end_spacer);
        end_labels.append(&max_lbl);
        lim_box.append(&end_labels);
        limit_group.add(&lim_box);

        let fake_mode = std::env::var_os("ASUSIUS_FAKE_WORLD").is_some()
            || std::env::var_os("ASUSIUS_FAKE_ROOT").is_some();
        let oneshot_row = adw::ActionRow::new();
        oneshot_row.set_title(&esc("Charge to 100% once"));
        oneshot_row.set_subtitle(&esc(
            "For a long trip. Returns to your charge limit afterwards.",
        ));
        oneshot_row.set_subtitle_lines(0);
        let oneshot_badge = pill_label("Active", "gold");
        oneshot_badge.set_visible(
            !fake_mode
                && asusius_core::config::load_one_shot_charge_state(
                    &asusius_core::config::state_dir(),
                )
                .is_some(),
        );
        oneshot_row.add_suffix(&oneshot_badge);
        let oneshot_btn = action_button("Charge once", "suggested-action", None);
        oneshot_row.add_suffix(&oneshot_btn);

        let limit_err_row = info_row("Charge limit unavailable", "", "dialog-warning-symbolic");
        limit_err_row.set_visible(false);
        limit_group.add(&oneshot_row);
        limit_group.add(&limit_err_row);

        // 3. Health & Analytics
        let health_group = adw::PreferencesGroup::new();
        health_group.set_title("Battery health");
        let (h_row, h_val) =
            make_value_row("Maximum capacity", "Full charge vs. design capacity", true);
        let health_bar = gtk4::LevelBar::for_interval(0.0, 100.0);
        health_bar.set_valign(gtk4::Align::Center);
        health_bar.set_size_request(120, -1);
        h_row.add_suffix(&health_bar);
        let (cap_row, cap_val) = make_value_row("Capacity", "", true);
        let (cyc_row, cyc_val) = make_value_row("Charge cycles", "", true);
        let (analytics_row, analytics_val) = make_value_row(
            "Power analytics",
            "Rolling average discharge and dGPU impact",
            false,
        );
        for r in [&h_row, &cap_row, &cyc_row, &analytics_row] {
            health_group.add(r);
        }

        let tech_exp = adw::ExpanderRow::new();
        tech_exp.set_title(&esc("Technical details"));
        tech_exp.set_subtitle(&esc("Voltage, CPU package and live power breakdown"));
        tech_exp.set_expanded(false);
        let (v_row, card_v) = make_value_row("Voltage", "", true);
        let (cpu_row, card_cpu) = make_value_row("CPU package", "", true);
        let (now_row, now_val) = make_value_row("Live breakdown", "", true);
        tech_exp.add_row(&v_row);
        tech_exp.add_row(&cpu_row);
        tech_exp.add_row(&now_row);
        health_group.add(&tech_exp);

        // 3b. Profile / preset efficiency comparison & wear trend
        let eff_group = adw::PreferencesGroup::new();
        eff_group.set_title(&esc("Efficiency & wear"));
        eff_group.set_description(Some(
            "Observed 7-day discharging draw by profile or preset, screen-on estimates, and daily wear.",
        ));
        let eff_info_btn = gtk4::MenuButton::new();
        eff_info_btn.set_icon_name("help-about-symbolic");
        eff_info_btn.add_css_class("flat");
        eff_info_btn.add_css_class("circular");
        eff_info_btn.set_valign(gtk4::Align::Center);
        a11y_name(&eff_info_btn, "Efficiency measurement details");
        let eff_pop = gtk4::Popover::new();
        let eff_pop_lbl = gtk4::Label::new(Some(
            "Averages come from rolling 7-day discharging samples while power draw is stable. Rows with fewer than 10 samples are marked Provisional.",
        ));
        eff_pop_lbl.set_wrap(true);
        eff_pop_lbl.set_max_width_chars(34);
        eff_pop_lbl.set_margin_top(6);
        eff_pop_lbl.set_margin_bottom(6);
        eff_pop_lbl.set_margin_start(8);
        eff_pop_lbl.set_margin_end(8);
        eff_pop.set_child(Some(&eff_pop_lbl));
        eff_info_btn.set_popover(Some(&eff_pop));
        eff_group.set_header_suffix(Some(&eff_info_btn));

        let collecting_row = adw::ActionRow::new();
        collecting_row.set_title(&esc("Waiting for discharging samples"));
        collecting_row.set_subtitle(&esc(
            "Averages by profile and preset appear once discharging history accumulates.",
        ));
        collecting_row.set_subtitle_lines(0);
        eff_group.add(&collecting_row);

        let (wear_row, wear_val) = make_value_row(
            "Health over time",
            "No daily health snapshots recorded yet.",
            true,
        );
        wear_val.set_text("Collecting…");
        let wear_cfg = ChartConfig {
            window_s: 1.0,
            sample_interval_s: 1.0,
            y_fixed: Some((60.0, 100.0)),
            y_floor: Some(0.0),
            min_span: 5.0,
            unit_suffix: "%".into(),
            compact: true,
            stacked: false,
            dense_grid: false,
            monitor: false,
            tooltip: false,
            use_max: false,
            ..ChartConfig::default()
        };
        let wear_chart = Chart::sparkline(
            wear_cfg,
            vec![ChartSeriesSpec::new("Health", "sage", true, false)],
            38,
        );
        wear_chart.set_empty_state(ChartEmptyState::ReadingSensors);
        wear_chart.widget().set_visible(false);
        wear_row.add_suffix(wear_chart.widget());
        eff_group.add(&wear_row);

        let eff_rows_init: Vec<gtk4::Widget> = vec![collecting_row.upcast()];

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
            &health_group,
            &eff_group,
            &batteries_group,
            &periph_group,
            &ups_group,
            &hist_group,
        ]);

        let ui = Rc::new(UiRefs {
            ctx,
            card_big,
            card_state,
            card_sub,
            charge_bar,
            card_v,
            card_cpu,
            limit_top,
            big_limit,
            custom_pill,
            limit_hint,
            presets_box,
            preset_btns,
            limit_adj: limit_adj.clone(),
            limit_scale,
            oneshot_row,
            oneshot_badge,
            fake_mode,
            limit_err_row,
            current_limit: Cell::new(None),
            last_known_limit: Cell::new(None),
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
            eff_group,
            eff_rows: RefCell::new(eff_rows_init),
            wear_row,
            wear_val,
            wear_chart,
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
            hist_tracker: RefCell::new(BatteryHistoryTracker::default()),
            rebuilding_selector: Cell::new(false),
            last_snap: RefCell::new(None),
            last_voltage_v: Cell::new(None),
            temp_unit: RefCell::new("C".into()),
        });

        // Charge limit slider debounced commit (700 ms)
        let ui_lim = Rc::downgrade(&ui);
        limit_adj.connect_value_changed(move |adj| {
            let Some(u) = ui_lim.upgrade() else { return };
            let v = adj.value().round() as i64;
            sync_limit_visuals(&u, v);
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

        let ui_os = Rc::downgrade(&ui);
        oneshot_btn.connect_clicked(move |_| {
            let Some(u) = ui_os.upgrade() else { return };
            flush_charge_limit(&u);
            u.oneshot_badge.set_visible(true);
            u.ctx.hub.send(GuiCommand::OneShotFullCharge);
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
                let sel_key = current_hist_entry(&u).map(|e| e.key);
                let cur_rng = u.cur_range.get();
                let disp = {
                    let tr = u.hist_tracker.borrow();
                    tr.displayed_for_export(sel_key.as_deref(), cur_rng)
                        .cloned()
                };
                let Some(disp) = disp else {
                    (u.ctx.toast)("Battery history is still loading for the selected device.");
                    return;
                };
                let range_lbl = match disp.range {
                    HistoryRange::H1 => "1h",
                    HistoryRange::H6 => "6h",
                    HistoryRange::H24 => "24h",
                    HistoryRange::D7 => "7d",
                };
                let (ext, content) = if as_json {
                    let h = u.last_health.borrow().clone();
                    (
                        "json",
                        format_battery_history_json(
                            &disp.device_label,
                            range_lbl,
                            h.as_ref(),
                            &disp.series,
                        ),
                    )
                } else {
                    (
                        "csv",
                        format_battery_history_csv(&disp.device_label, range_lbl, &disp.series),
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

fn sync_limit_visuals(ui: &UiRefs, value: i64) {
    ui.big_limit.set_text(&format!("{value}%"));
    ui.limit_hint.set_text(charge_limit_hint(value));
    let is_preset = CHARGE_PRESETS.contains(&value);
    ui.custom_pill.set_visible(!is_preset);
    for (pct, btn, _) in &ui.preset_btns {
        if *pct == value {
            btn.add_css_class("suggested-action");
        } else {
            btn.remove_css_class("suggested-action");
        }
    }
    let bat_pct = ui
        .last_snap
        .borrow()
        .as_ref()
        .and_then(|s| s.battery.percent);
    ui.charge_bar.set_values(bat_pct, Some(value));
}

fn commit_charge_limit(ui: &UiRefs) {
    let raw = ui.limit_adj.value().round() as i64;
    match validate_charge_limit(raw) {
        Ok(v) => {
            if ui.current_limit.get() != Some(v) {
                ui.current_limit.set(Some(v));
                if v < 100 {
                    ui.oneshot_badge.set_visible(false);
                }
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
                "Not available right now: charge_control_end_threshold could not be read (optional asusd fallback unavailable). Press Refresh."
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

    let active_limit = snap
        .battery
        .charge_limit
        .or_else(|| ui.last_known_limit.get())
        .or_else(|| ui.current_limit.get());
    if snap.battery.charge_limit.is_some() {
        ui.last_known_limit.set(snap.battery.charge_limit);
    }

    let (headline, caption) = battery_status_display(
        snap.battery.status.as_deref(),
        snap.battery.percent,
        active_limit,
        snap.battery.power_w,
    );
    ui.card_state.set_text(&headline);
    ui.card_sub.set_text(&caption);
    ui.charge_bar.set_values(snap.battery.percent, active_limit);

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
        ui.hist_tracker.borrow_mut().cancel_in_flight();
        ui.export_btn.set_sensitive(false);
    } else {
        ui.hist_head.set_visible(true);
    }
}

fn request_selected_history(ui: &UiRefs) {
    let entry = current_hist_entry(ui);
    let range = ui.cur_range.get();
    ui.hist_legend.set_visible(false);
    ui.hist_summary.set_visible(false);
    ui.hist_chart_holder.set_visible(false);
    ui.hist_empty.set_text("Loading battery history…");
    ui.hist_empty.set_visible(true);
    ui.export_btn.set_sensitive(false);

    let laptops = ui.laptops.borrow().clone();
    let req = ui
        .hist_tracker
        .borrow_mut()
        .begin_request(entry.as_ref(), &laptops, range);
    if let Some((r, device_path, generation)) = req {
        ui.ctx.hub.send(GuiCommand::FetchUPowerDeviceHistory {
            range: r,
            device_path,
            generation,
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
        ui.export_btn.set_sensitive(false);
        for (_, lbl) in &ui.summary_rows {
            lbl.set_text("–");
        }
        return;
    }

    let sel_key = current_hist_entry(ui).map(|e| e.key);
    let ready = ui
        .hist_tracker
        .borrow()
        .displayed_for_export(sel_key.as_deref(), range)
        .is_some();
    ui.export_btn.set_sensitive(ready);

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
    let prev_still_exists = prev_key
        .as_deref()
        .is_some_and(|pk| entries.iter().any(|e| e.key == pk));
    let sel_idx = prev_key
        .as_deref()
        .and_then(|pk| entries.iter().position(|e| e.key == pk))
        .unwrap_or(0);
    ui.hist_selector.set_selected(sel_idx as u32);
    ui.rebuilding_selector.set(false);
    if prev_key.is_some() && !prev_still_exists {
        ui.hist_tracker.borrow_mut().invalidate_for_disappearance();
        ui.export_btn.set_sensitive(false);
        request_selected_history(ui);
    }
}

impl PageWidget for BatteryPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        if !self.ui.fake_mode {
            let active = asusius_core::config::load_one_shot_charge_state(
                &asusius_core::config::state_dir(),
            )
            .is_some();
            self.ui.oneshot_badge.set_visible(active);
        }
        self.ui.ctx.hub.send(GuiCommand::FetchCapabilities);
        self.ui.ctx.hub.send(GuiCommand::FetchBatteryAnalytics);
        request_selected_history(&self.ui);
    }

    fn on_hidden(&mut self) {
        flush_charge_limit(&self.ui);
        self.ui.hist_tracker.borrow_mut().cancel_in_flight();
        self.ui.export_btn.set_sensitive(false);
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
        for (pct, _, lbl) in &self.ui.preset_btns {
            lbl.set_text(preset_button_label(*pct, narrow));
        }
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
                device_path,
                series,
                range,
                generation,
                err,
            } => {
                if devices.is_empty() && err.is_some() {
                    set_history_available(&self.ui, false, false);
                    return;
                }
                rebuild_upower_inventory(&self.ui, devices);
                let cur_entry = current_hist_entry(&self.ui);
                let action = self.ui.hist_tracker.borrow_mut().on_loaded(
                    device_path.as_deref(),
                    *range,
                    *generation,
                    series.clone(),
                    err.is_some(),
                    cur_entry.as_ref(),
                );
                match action {
                    HistoryReplyAction::Ignore => {}
                    HistoryReplyAction::FetchNext {
                        range: r,
                        device_path: dp,
                        generation: g,
                    } => {
                        self.ui.ctx.hub.send(GuiCommand::FetchUPowerDeviceHistory {
                            range: r,
                            device_path: Some(dp),
                            generation: g,
                        });
                    }
                    HistoryReplyAction::Render {
                        series: ser,
                        range: r,
                        had_err,
                        can_export,
                    } => {
                        render_history_series(&self.ui, ser, r, had_err);
                        let sel_key = current_hist_entry(&self.ui).map(|e| e.key);
                        let still_valid = can_export
                            && self
                                .ui
                                .hist_tracker
                                .borrow()
                                .displayed_for_export(sel_key.as_deref(), self.ui.cur_range.get())
                                .is_some();
                        self.ui.export_btn.set_sensitive(still_valid);
                    }
                }
            }
            GuiEvent::BatteryAnalyticsLoaded { health, summary } => {
                *self.ui.last_health.borrow_mut() = Some((**health).clone());
                self.ui.last_voltage_v.set(health.voltage_v);
                render_live_card(&self.ui);

                if let Some(lim) = health.charge_limit {
                    self.ui.current_limit.set(Some(lim));
                    self.ui.last_known_limit.set(Some(lim));
                    self.ui.quiet.set(true);
                    self.ui.limit_adj.set_value(lim as f64);
                    self.ui.quiet.set(false);
                    sync_limit_visuals(&self.ui, lim);
                    update_limit_availability(&self.ui, None);
                    render_live_card(&self.ui);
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
                        self.ui.cap_val.set_text(&format!(
                            "{full:.1} of {design:.1} {}",
                            health.capacity_unit.as_str()
                        ));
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
                            if summary.dgpu_sleeping_samples > 0 {
                                parts.push(format!(
                                    "dGPU asleep {off:.1} W (n={})",
                                    summary.dgpu_sleeping_samples
                                ));
                            } else {
                                parts.push(format!("dGPU asleep {off:.1} W"));
                            }
                        }
                        if let Some(on) = summary.dgpu_active_avg_watts.filter(|w| w.is_finite()) {
                            if summary.dgpu_active_samples > 0 {
                                parts.push(format!(
                                    "dGPU awake {on:.1} W (n={})",
                                    summary.dgpu_active_samples
                                ));
                            } else {
                                parts.push(format!("dGPU awake {on:.1} W"));
                            }
                        }
                        self.ui.analytics_row.set_subtitle(&esc(&parts.join(" · ")));
                    }
                }
                rebuild_efficiency_and_wear(&self.ui, summary);
            }
            GuiEvent::ActionOk(msg)
                if self.ui.pending_timer.borrow().is_none()
                    && (msg.contains("One-shot") || msg.contains("Charge limit")) =>
            {
                if msg.contains("One-shot") {
                    self.ui.oneshot_badge.set_visible(true);
                } else if !self.ui.fake_mode {
                    let active = asusius_core::config::load_one_shot_charge_state(
                        &asusius_core::config::state_dir(),
                    )
                    .is_some();
                    self.ui.oneshot_badge.set_visible(active);
                } else if self.ui.current_limit.get().is_some_and(|v| v < 100) {
                    self.ui.oneshot_badge.set_visible(false);
                }
                self.ui.ctx.hub.send(GuiCommand::FetchBatteryAnalytics);
            }
            GuiEvent::ActionErr(_) if self.ui.pending_timer.borrow().is_none() => {
                if !self.ui.fake_mode {
                    let active = asusius_core::config::load_one_shot_charge_state(
                        &asusius_core::config::state_dir(),
                    )
                    .is_some();
                    self.ui.oneshot_badge.set_visible(active);
                }
                // Re-sync charge limit from hardware if a write failed.
                self.ui.ctx.hub.send(GuiCommand::FetchBatteryAnalytics);
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct EfficiencyRowSpec {
    title: String,
    subtitle: String,
    watts_text: String,
    bar_fraction: f64,
}

fn friendly_segment_label(prefix: &str, key: &str) -> String {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        format!("{prefix} · Unknown")
    } else {
        format!("{prefix} · {trimmed}")
    }
}

fn format_efficiency_rows(summary: &AnalyticsSummary) -> Vec<EfficiencyRowSpec> {
    let mut entries: Vec<(String, &asusius_core::analytics::SegmentWattSummary)> = Vec::new();
    for s in &summary.by_profile {
        if s.avg_watts.is_finite() && s.avg_watts > 0.0 && s.sample_count > 0 {
            entries.push((friendly_segment_label("Profile", &s.key), s));
        }
    }
    for s in &summary.by_scenario {
        if s.avg_watts.is_finite() && s.avg_watts > 0.0 && s.sample_count > 0 {
            entries.push((friendly_segment_label("Preset", &s.key), s));
        }
    }
    let max_avg = entries
        .iter()
        .map(|(_, s)| s.avg_watts)
        .fold(0.0_f64, f64::max)
        .max(1.0);

    entries
        .into_iter()
        .map(|(title, s)| {
            let range = if s.min_watts.is_finite() && s.max_watts.is_finite() {
                format!("{:.1}–{:.1} W", s.min_watts, s.max_watts)
            } else {
                format!("{:.1} W", s.avg_watts)
            };
            let sample_tag = if s.sample_count < 10 {
                format!("Provisional · n={}", s.sample_count)
            } else {
                format!("n={}", s.sample_count)
            };
            EfficiencyRowSpec {
                title,
                subtitle: format!("{range} · {sample_tag}"),
                watts_text: format!("{:.1} W", s.avg_watts),
                bar_fraction: (s.avg_watts / max_avg).clamp(0.0, 1.0),
            }
        })
        .collect()
}

fn format_screen_on_rows(summary: &AnalyticsSummary) -> Vec<(String, String, String)> {
    summary
        .screen_on_estimates
        .iter()
        .filter(|e| e.avg_watts.is_finite() && e.avg_watts > 0.0 && e.sample_count > 0)
        .map(|e| {
            let mut parts = vec![format!("{:.1} W avg · n={}", e.avg_watts, e.sample_count)];
            if let Some(full_h) = e.estimated_hours_from_full.filter(|h| h.is_finite()) {
                parts.push(format!("{full_h:.1} h from full"));
            }
            let val = e
                .estimated_hours_at_current
                .filter(|h| h.is_finite())
                .map_or_else(|| "–".into(), |h| format!("{h:.1} h left"));
            (
                format!("Estimated screen-on · {}", e.workload),
                parts.join(" · "),
                val,
            )
        })
        .collect()
}

fn format_wear_summary(trend: &[DegradationPoint]) -> (String, String, bool) {
    let valid: Vec<&DegradationPoint> = trend
        .iter()
        .filter(|p| p.health_pct.is_finite() && p.wear_pct.is_finite())
        .collect();
    match valid.as_slice() {
        [] => (
            "No daily health snapshots recorded yet.".into(),
            "Collecting…".into(),
            false,
        ),
        [only] => (
            format!(
                "Baseline recorded · {:.1}% health ({:.1}% wear)",
                only.health_pct, only.wear_pct
            ),
            format!("{:.1}%", only.health_pct),
            false,
        ),
        [first, .., last] => {
            let delta = last.health_pct - first.health_pct;
            (
                format!(
                    "{:.1}% to {:.1}% across {} days ({delta:+.1}%)",
                    first.health_pct,
                    last.health_pct,
                    valid.len()
                ),
                format!("{:.1}%", last.health_pct),
                true,
            )
        }
    }
}

fn rebuild_efficiency_and_wear(ui: &UiRefs, summary: &AnalyticsSummary) {
    if ui.wear_row.parent().is_some() {
        ui.eff_group.remove(&ui.wear_row);
    }
    clear_pref_group_rows(&ui.eff_group, &mut ui.eff_rows.borrow_mut());

    let eff_specs = format_efficiency_rows(summary);
    let est_rows = format_screen_on_rows(summary);

    let mut new_widgets: Vec<gtk4::Widget> = Vec::new();
    if eff_specs.is_empty() && est_rows.is_empty() {
        let row = adw::ActionRow::new();
        row.set_title(&esc("Waiting for discharging samples"));
        row.set_subtitle(&esc(
            "Averages by profile and preset appear once discharging history accumulates.",
        ));
        row.set_subtitle_lines(0);
        ui.eff_group.add(&row);
        new_widgets.push(row.upcast());
    } else {
        for spec in eff_specs {
            let (row, val_lbl) = make_value_row(&spec.title, &spec.subtitle, true);
            val_lbl.set_text(&spec.watts_text);
            let bar = gtk4::LevelBar::for_interval(0.0, 1.0);
            bar.set_value(spec.bar_fraction);
            bar.set_valign(gtk4::Align::Center);
            bar.set_size_request(88, -1);
            row.add_suffix(&bar);
            ui.eff_group.add(&row);
            new_widgets.push(row.upcast());
        }
        for (title, sub, val_txt) in est_rows {
            let (row, val_lbl) = make_value_row(&title, &sub, true);
            val_lbl.set_text(&val_txt);
            ui.eff_group.add(&row);
            new_widgets.push(row.upcast());
        }
    }
    *ui.eff_rows.borrow_mut() = new_widgets;

    let (wear_sub, wear_txt, show_chart) = format_wear_summary(&summary.health_trend);
    ui.wear_row.set_subtitle(&esc(&wear_sub));
    ui.wear_val.set_text(&wear_txt);
    ui.wear_chart.clear();
    if show_chart {
        let valid: Vec<&DegradationPoint> = summary
            .health_trend
            .iter()
            .filter(|p| p.health_pct.is_finite())
            .collect();
        let lo = valid
            .iter()
            .map(|p| p.health_pct)
            .fold(f64::INFINITY, f64::min)
            .floor()
            .clamp(0.0, 95.0);
        let hi = (valid
            .iter()
            .map(|p| p.health_pct)
            .fold(f64::NEG_INFINITY, f64::max)
            .ceil()
            + 1.0)
            .min(100.0)
            .max(lo + 5.0);
        ui.wear_chart.set_y_fixed(Some((lo, hi)));
        ui.wear_chart
            .set_window_s(valid.len().saturating_sub(1).max(1) as f64);
        for (idx, pt) in valid.iter().enumerate() {
            ui.wear_chart.push_values(idx as f64, &[pt.health_pct]);
        }
        ui.wear_chart.widget().set_visible(true);
    } else {
        ui.wear_chart.widget().set_visible(false);
    }
    ui.eff_group.add(&ui.wear_row);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_dev(path: &str, name: &str) -> PowerDevice {
        PowerDevice {
            object_path: path.into(),
            kind: asusius_sys::upower::PowerDeviceKind::Laptop,
            model: name.into(),
            vendor: "ASUSTeK".into(),
            native_path: name.into(),
            serial: String::new(),
            is_present: true,
            percentage: Some(80.0),
            state: "discharging".into(),
            energy_wh: Some(64.0),
            energy_full_wh: Some(80.0),
            energy_full_design_wh: Some(90.0),
            energy_rate_w: Some(12.0),
            voltage_v: Some(15.4),
            time_to_empty_s: Some(18000),
            time_to_full_s: None,
            power_supply: true,
            is_rechargeable: true,
        }
    }

    fn mk_entry(path: &str, name: &str, agg: bool) -> HistEntry {
        HistEntry {
            key: if agg {
                AGGREGATE_KEY.into()
            } else {
                path.into()
            },
            name: name.into(),
            is_aggregate: agg,
            device_path: (!agg).then(|| path.into()),
        }
    }

    fn mk_series(val: f64) -> PowerHistorySeries {
        PowerHistorySeries {
            percent: vec![HistoryPoint {
                ts: 1000.0,
                value: val,
                state: 2,
            }],
            watts: vec![HistoryPoint {
                ts: 1000.0,
                value: 12.0,
                state: 2,
            }],
            voltage: vec![],
        }
    }

    #[test]
    fn battery_status_display_flags_paused_above_limit_calmly() {
        let (title, sub) =
            battery_status_display(Some("Not charging"), Some(82), Some(80), Some(0.0));
        assert_eq!(title, "Charging paused · above limit");
        assert_eq!(sub, "Your battery is above its charge limit.");

        let (t2, s2) = battery_status_display(Some("Discharging"), Some(65), Some(80), Some(11.4));
        assert_eq!(t2, "Discharging");
        assert_eq!(s2, "Discharging at 11.4 W");

        let (t3, s3) =
            battery_status_display(Some("Not charging"), Some(100), Some(100), Some(0.0));
        assert_eq!(t3, "Plugged in");
        assert_eq!(s3, "0.0 W");
    }

    #[test]
    fn c3_battery_history_tags_device_range_generation_and_guards_export() {
        let mut tracker = BatteryHistoryTracker::default();
        let entry_a = mk_entry("/org/upower/BAT0", "Main Battery", false);
        let entry_b = mk_entry("/org/upower/BAT1", "Aux Battery", false);

        // 1) A -> B switch at SAME range invalidates export and rejects delayed A reply.
        let (r1, dp1, gen1) = tracker
            .begin_request(Some(&entry_a), &[], HistoryRange::H24)
            .unwrap();
        assert_eq!(r1, HistoryRange::H24);
        assert_eq!(dp1.as_deref(), Some("/org/upower/BAT0"));

        let (r2, dp2, gen2) = tracker
            .begin_request(Some(&entry_b), &[], HistoryRange::H24)
            .unwrap();
        assert_eq!(r2, HistoryRange::H24);
        assert_eq!(dp2.as_deref(), Some("/org/upower/BAT1"));
        assert!(gen2 > gen1);
        assert!(tracker
            .displayed_for_export(Some(&entry_b.key), HistoryRange::H24)
            .is_none());

        assert_eq!(
            tracker.on_loaded(
                Some("/org/upower/BAT0"),
                HistoryRange::H24,
                gen1,
                mk_series(55.0),
                false,
                Some(&entry_b),
            ),
            HistoryReplyAction::Ignore
        );
        // Even a spoofed gen2 with BAT0 device_path must be ignored while B is requested.
        assert_eq!(
            tracker.on_loaded(
                Some("/org/upower/BAT0"),
                HistoryRange::H24,
                gen2,
                mk_series(55.0),
                false,
                Some(&entry_b),
            ),
            HistoryReplyAction::Ignore
        );

        match tracker.on_loaded(
            Some("/org/upower/BAT1"),
            HistoryRange::H24,
            gen2,
            mk_series(91.0),
            false,
            Some(&entry_b),
        ) {
            HistoryReplyAction::Render { can_export, .. } => assert!(can_export),
            other => panic!("unexpected action: {other:?}"),
        }

        // Export uses BAT1 displayed identity; CSV and JSON headers carry BAT1 label + 24h range.
        let disp = tracker
            .displayed_for_export(Some(&entry_b.key), HistoryRange::H24)
            .unwrap();
        let csv = format_battery_history_csv(&disp.device_label, "24h", &disp.series);
        assert!(csv.contains("# device=Aux Battery, range=24h"), "{csv}");
        let json_txt = format_battery_history_json(&disp.device_label, "24h", None, &disp.series);
        let parsed: serde_json::Value = serde_json::from_str(&json_txt).unwrap();
        assert_eq!(parsed["device"], "Aux Battery");
        assert_eq!(parsed["range"], "24h");

        // 2) Range change immediately disables export until 7d arrives.
        let (_, _, gen3) = tracker
            .begin_request(Some(&entry_b), &[], HistoryRange::D7)
            .unwrap();
        assert!(tracker
            .displayed_for_export(Some(&entry_b.key), HistoryRange::D7)
            .is_none());
        assert_eq!(
            tracker.on_loaded(
                Some("/org/upower/BAT1"),
                HistoryRange::H24,
                gen3,
                mk_series(91.0),
                false,
                Some(&entry_b),
            ),
            HistoryReplyAction::Ignore
        );

        // 3) Device disappearance invalidates displayed series cleanly.
        tracker.invalidate_for_disappearance();
        assert!(tracker
            .displayed_for_export(Some(&entry_b.key), HistoryRange::D7)
            .is_none());

        // 4) Aggregate requests step through laptops sequentially with generation tag.
        let laptops = vec![
            mk_dev("/org/upower/BAT0", "BAT0"),
            mk_dev("/org/upower/BAT1", "BAT1"),
        ];
        let agg_entry = mk_entry("", "All batteries", true);
        let (_, first_p, agg_gen) = tracker
            .begin_request(Some(&agg_entry), &laptops, HistoryRange::H6)
            .unwrap();
        assert_eq!(first_p.as_deref(), Some("/org/upower/BAT0"));
        assert_eq!(
            tracker.on_loaded(
                Some("/org/upower/BAT0"),
                HistoryRange::H6,
                agg_gen,
                mk_series(70.0),
                false,
                Some(&agg_entry),
            ),
            HistoryReplyAction::FetchNext {
                range: HistoryRange::H6,
                device_path: "/org/upower/BAT1".into(),
                generation: agg_gen,
            }
        );
        match tracker.on_loaded(
            Some("/org/upower/BAT1"),
            HistoryRange::H6,
            agg_gen,
            mk_series(80.0),
            false,
            Some(&agg_entry),
        ) {
            HistoryReplyAction::Render {
                series,
                range,
                can_export,
                ..
            } => {
                assert_eq!(range, HistoryRange::H6);
                assert!(can_export);
                assert_eq!(series.percent.len(), 1);
            }
            other => panic!("expected aggregate render, got {other:?}"),
        }
    }

    #[test]
    fn efficiency_and_wear_formatting_handles_provisional_and_trend_states() {
        use asusius_core::analytics::{ScreenOnEstimate, SegmentWattSummary};

        let mut summary = AnalyticsSummary {
            unknown_ac_samples: 0,
            dgpu_unknown_samples: 0,
            total_samples: 25,
            discharging_samples: 20,
            avg_discharge_watts: Some(12.0),
            dgpu_sleeping_avg_watts: Some(10.5),
            dgpu_sleeping_samples: 15,
            dgpu_active_avg_watts: Some(24.0),
            dgpu_active_samples: 5,
            by_profile: vec![
                SegmentWattSummary {
                    key: "Quiet".into(),
                    sample_count: 14,
                    avg_watts: 10.0,
                    min_watts: 8.2,
                    max_watts: 12.1,
                },
                SegmentWattSummary {
                    key: "Balanced".into(),
                    sample_count: 6,
                    avg_watts: 20.0,
                    min_watts: 15.0,
                    max_watts: 25.0,
                },
            ],
            by_scenario: vec![SegmentWattSummary {
                key: "Everyday".into(),
                sample_count: 12,
                avg_watts: 12.0,
                min_watts: 9.5,
                max_watts: 16.0,
            }],
            health_trend: Vec::new(),
            screen_on_estimates: vec![ScreenOnEstimate {
                workload: "dGPU asleep".into(),
                avg_watts: 10.5,
                sample_count: 15,
                estimated_hours_at_current: Some(5.2),
                estimated_hours_from_full: Some(7.6),
            }],
        };

        let rows = format_efficiency_rows(&summary);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].title, "Profile · Quiet");
        assert!(rows[0].subtitle.contains("n=14"));
        assert!(!rows[0].subtitle.contains("Provisional"));
        assert!((rows[0].bar_fraction - 0.5).abs() < 1e-6);
        assert!(rows[1].subtitle.contains("Provisional · n=6"));
        assert!((rows[1].bar_fraction - 1.0).abs() < 1e-6);
        assert_eq!(rows[2].title, "Preset · Everyday");

        let est = format_screen_on_rows(&summary);
        assert_eq!(est.len(), 1);
        assert_eq!(est[0].2, "5.2 h left");

        assert_eq!(
            format_wear_summary(&summary.health_trend),
            (
                "No daily health snapshots recorded yet.".into(),
                "Collecting…".into(),
                false
            )
        );
        summary.health_trend.push(DegradationPoint {
            ts: 100.0,
            health_pct: 98.4,
            wear_pct: 1.6,
            cycle_count: Some(12),
        });
        let (sub1, val1, chart1) = format_wear_summary(&summary.health_trend);
        assert!(sub1.contains("Baseline recorded"));
        assert_eq!(val1, "98.4%");
        assert!(!chart1);

        summary.health_trend.push(DegradationPoint {
            ts: 86_500.0,
            health_pct: 97.9,
            wear_pct: 2.1,
            cycle_count: Some(13),
        });
        let (sub2, val2, chart2) = format_wear_summary(&summary.health_trend);
        assert!(sub2.contains("98.4% to 97.9% across 2 days (-0.5%)"));
        assert_eq!(val2, "97.9%");
        assert!(chart2);
    }
}
