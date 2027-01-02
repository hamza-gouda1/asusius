// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Custom Cairo `DrawingArea` telemetry widgets: `Chart`, `CoreGrid`, `Meter`,
//! `legend_swatch`, and `legend_widget` matching `f532e93:charts.py`.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gtk4::cairo;
use gtk4::glib;
use gtk4::pango;
use gtk4::prelude::*;

use crate::chartmath::{
    axis_span_scaled, bezier_controls, fmt_rel_time, segments, sexagesimal_time_marks,
    AxisScaleKind, SeriesRing,
};
use crate::palette::{ChartPalette, Rgba};
use crate::theme::{
    connect_style_redraw, is_dark, mono_font_desc, new_layout, palette, sans_font_desc,
};
use crate::viewmodels::temp_value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChartTier {
    Sparkline,
    Overview,
    Detailed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChartEmptyState {
    ReadingSensors,
    Sleeping(String),
    Unavailable(String),
}

#[derive(Debug, Clone)]
pub struct ChartSeriesSpec {
    pub label: String,
    pub color: &'static str,
    pub fill: bool,
    pub dashed: bool,
    pub scale: f64,
    pub pattern: Option<Vec<f64>>,
    pub ring: SeriesRing,
}

impl ChartSeriesSpec {
    pub fn new(label: impl Into<String>, color: &'static str, fill: bool, dashed: bool) -> Self {
        Self {
            label: label.into(),
            color,
            fill,
            dashed,
            scale: 1.0,
            pattern: None,
            ring: SeriesRing::new(360),
        }
    }

    pub fn with_scale(mut self, scale: f64) -> Self {
        self.scale = scale;
        self
    }

    pub fn with_pattern(mut self, pat: Vec<f64>) -> Self {
        self.pattern = Some(pat);
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChartRefLine {
    pub value: f64,
    pub label: Option<String>,
    pub color: &'static str,
    pub dashed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CacheKey {
    data_serial: u64,
    w_px: i32,
    h_px: i32,
    scale_factor: i32,
    dark: bool,
    window_bits: u64,
    unit_f: bool,
}

struct CachedStaticSurface {
    key: CacheKey,
    surface: cairo::ImageSurface,
    plot_bounds: Option<(f64, f64, f64, f64, f64, f64)>,
    last_y_span: Option<(f64, f64)>,
}

#[derive(Debug, Clone)]
pub struct ChartConfig {
    pub window_s: f64,
    pub sample_interval_s: f64,
    pub y_fixed: Option<(f64, f64)>,
    pub y_floor: Option<f64>,
    pub min_span: f64,
    pub unit_suffix: String,
    pub compact: bool,
    pub stacked: bool,
    pub dense_grid: bool,
    pub monitor: bool,
    pub tooltip: bool,
    pub use_max: bool,
    pub scale_kind: AxisScaleKind,
    pub show_stacked_total: bool,
}

impl Default for ChartConfig {
    fn default() -> Self {
        Self {
            window_s: 120.0,
            sample_interval_s: 1.0,
            y_fixed: Some((0.0, 100.0)),
            y_floor: Some(0.0),
            min_span: 10.0,
            unit_suffix: "%".into(),
            compact: false,
            stacked: false,
            dense_grid: false,
            monitor: false,
            tooltip: true,
            use_max: true,
            scale_kind: AxisScaleKind::Decimal,
            show_stacked_total: false,
        }
    }
}

#[allow(clippy::type_complexity)]
struct ChartState {
    cfg: ChartConfig,
    tier: ChartTier,
    empty_state: ChartEmptyState,
    series: Vec<ChartSeriesSpec>,
    ref_lines: Vec<ChartRefLine>,
    seen_span: Option<(f64, f64)>,
    hover_x: Option<f64>,
    snapped_hover_ts: Option<f64>,
    hover_active: bool,
    external_hover_cache: bool,
    cursor_ts: Option<f64>,
    kbd_inspecting: bool,
    temp_unit: String,
    plot_bounds: Option<(f64, f64, f64, f64, f64, f64)>,
    last_y_span: Option<(f64, f64)>,
    formatter: Option<Rc<dyn Fn(f64) -> String>>,
    hover_formatter: Option<Rc<dyn Fn(f64) -> String>>,
    on_hover_ts: Option<Rc<dyn Fn(Option<f64>)>>,
    data_serial: u64,
    static_cache: Option<CachedStaticSurface>,
    buf_x: Vec<Vec<f64>>,
    buf_y: Vec<Vec<f64>>,
}

#[derive(Clone)]
pub struct Chart {
    area: gtk4::DrawingArea,
    state: Rc<RefCell<ChartState>>,
}

#[derive(Clone)]
pub struct WeakChart {
    area: glib::WeakRef<gtk4::DrawingArea>,
    state: Weak<RefCell<ChartState>>,
}

impl WeakChart {
    pub fn upgrade(&self) -> Option<Chart> {
        Some(Chart {
            area: self.area.upgrade()?,
            state: self.state.upgrade()?,
        })
    }
}

impl Chart {
    pub fn downgrade(&self) -> WeakChart {
        let area = glib::WeakRef::new();
        area.set(Some(&self.area));
        WeakChart {
            area,
            state: Rc::downgrade(&self.state),
        }
    }

    pub fn link_hover(a: &Chart, b: &Chart) {
        let wb = b.downgrade();
        a.set_on_hover_ts(move |ts| {
            if let Some(other) = wb.upgrade() {
                other.set_hover_cache_hint(ts.is_some());
                other.set_cursor_ts(ts);
            }
        });
        let wa = a.downgrade();
        b.set_on_hover_ts(move |ts| {
            if let Some(other) = wa.upgrade() {
                other.set_hover_cache_hint(ts.is_some());
                other.set_cursor_ts(ts);
            }
        });
    }

    pub fn new(cfg: ChartConfig, series: Vec<ChartSeriesSpec>, width: i32, height: i32) -> Self {
        let tier = if cfg.compact {
            ChartTier::Overview
        } else {
            ChartTier::Detailed
        };
        Self::with_tier(cfg, tier, series, width, height)
    }

    pub fn sparkline(mut cfg: ChartConfig, series: Vec<ChartSeriesSpec>, height: i32) -> Self {
        cfg.compact = true;
        cfg.tooltip = false;
        cfg.dense_grid = false;
        let h = height.clamp(34, 46);
        Self::with_tier(cfg, ChartTier::Sparkline, series, 140, h)
    }

    fn with_tier(
        cfg: ChartConfig,
        tier: ChartTier,
        series: Vec<ChartSeriesSpec>,
        width: i32,
        height: i32,
    ) -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(width.min(240));
        area.set_content_height(height);
        area.set_hexpand(true);
        area.set_vexpand(false);
        area.add_css_class("chart");
        area.set_accessible_role(gtk4::AccessibleRole::Img);

        let n = series.len();
        let hover_enabled = !cfg.compact && tier != ChartTier::Sparkline;
        let state = Rc::new(RefCell::new(ChartState {
            cfg,
            tier,
            empty_state: ChartEmptyState::ReadingSensors,
            series,
            ref_lines: Vec::new(),
            seen_span: None,
            hover_x: None,
            snapped_hover_ts: None,
            hover_active: false,
            external_hover_cache: false,
            cursor_ts: None,
            kbd_inspecting: false,
            temp_unit: "C".into(),
            plot_bounds: None,
            last_y_span: None,
            formatter: None,
            hover_formatter: None,
            on_hover_ts: None,
            data_serial: 1,
            static_cache: None,
            buf_x: vec![Vec::new(); n],
            buf_y: vec![Vec::new(); n],
        }));

        if hover_enabled {
            let pending_x: Rc<Cell<Option<f64>>> = Rc::new(Cell::new(None));
            let tick_armed: Rc<Cell<bool>> = Rc::new(Cell::new(false));
            let motion = gtk4::EventControllerMotion::new();

            let st_e = Rc::clone(&state);
            motion.connect_enter(move |_, x, _| {
                let mut st = st_e.borrow_mut();
                st.hover_active = true;
                st.hover_x = Some(x);
            });

            let st_m = Rc::clone(&state);
            let px_m = Rc::clone(&pending_x);
            let arm_m = Rc::clone(&tick_armed);
            motion.connect_motion(glib::clone!(
                #[weak]
                area,
                move |_, x, _| {
                    px_m.set(Some(x));
                    if !arm_m.replace(true) {
                        let st_t = Rc::clone(&st_m);
                        let px_t = Rc::clone(&px_m);
                        let arm_t = Rc::clone(&arm_m);
                        area.add_tick_callback(move |w, _| {
                            arm_t.set(false);
                            let Some(mx) = px_t.take() else {
                                return glib::ControlFlow::Break;
                            };
                            let (changed, notify) = {
                                let mut st = st_t.borrow_mut();
                                st.hover_active = true;
                                st.hover_x = Some(mx);
                                st.kbd_inspecting = false;
                                let snapped = snap_ts_at_x(&st, mx);
                                let changed = snapped != st.snapped_hover_ts;
                                if changed {
                                    st.snapped_hover_ts = snapped;
                                }
                                let cb = (changed && st.on_hover_ts.is_some())
                                    .then(|| (st.on_hover_ts.clone(), snapped));
                                (changed, cb)
                            };
                            if changed {
                                if let Some((Some(cb), ts)) = notify {
                                    cb(ts);
                                }
                                w.queue_draw();
                            }
                            glib::ControlFlow::Break
                        });
                    }
                }
            ));

            let st_l = Rc::clone(&state);
            let px_l = Rc::clone(&pending_x);
            motion.connect_leave(glib::clone!(
                #[weak]
                area,
                move |_| {
                    px_l.set(None);
                    let (had_hover, cb) = {
                        let mut st = st_l.borrow_mut();
                        let had = st.hover_x.take().is_some() || st.snapped_hover_ts.is_some();
                        st.snapped_hover_ts = None;
                        st.hover_active = false;
                        if !st.external_hover_cache {
                            st.static_cache = None;
                        }
                        let cb = st.on_hover_ts.clone();
                        (had, cb)
                    };
                    if let Some(f) = cb {
                        f(None);
                    }
                    if had_hover {
                        area.queue_draw();
                    }
                }
            ));
            area.add_controller(motion);

            let st_unmap = Rc::clone(&state);
            let px_u = Rc::clone(&pending_x);
            area.connect_unmap(move |_| {
                px_u.set(None);
                let mut st = st_unmap.borrow_mut();
                st.hover_active = false;
                st.external_hover_cache = false;
                st.hover_x = None;
                st.snapped_hover_ts = None;
                st.kbd_inspecting = false;
                st.static_cache = None;
            });

            if tier == ChartTier::Detailed && state.borrow().cfg.tooltip {
                area.set_focusable(true);
                area.set_focus_on_click(false);
                let keys = gtk4::EventControllerKey::new();
                let st_k = Rc::clone(&state);
                keys.connect_key_pressed(glib::clone!(
                    #[weak]
                    area,
                    #[upgrade_or]
                    glib::Propagation::Proceed,
                    move |_, key, _, _| {
                        let mut st = st_k.borrow_mut();
                        let Some((_, _, _, _, t0, t1)) = st.plot_bounds else {
                            return glib::Propagation::Proceed;
                        };
                        let step = st.cfg.sample_interval_s.max(1.0);
                        let cur = st.cursor_ts.unwrap_or(t1);
                        let handled = match key {
                            gtk4::gdk::Key::Left => {
                                st.cursor_ts = Some((cur - step).max(t0));
                                st.kbd_inspecting = true;
                                true
                            }
                            gtk4::gdk::Key::Right => {
                                let next = cur + step;
                                if next >= t1 - 0.1 {
                                    st.cursor_ts = None;
                                    st.kbd_inspecting = false;
                                } else {
                                    st.cursor_ts = Some(next);
                                    st.kbd_inspecting = true;
                                }
                                true
                            }
                            gtk4::gdk::Key::Home => {
                                st.cursor_ts = Some(t0);
                                st.kbd_inspecting = true;
                                true
                            }
                            gtk4::gdk::Key::End | gtk4::gdk::Key::Escape => {
                                st.cursor_ts = None;
                                st.kbd_inspecting = false;
                                true
                            }
                            _ => false,
                        };
                        if !handled {
                            return glib::Propagation::Proceed;
                        }
                        let cb = st.on_hover_ts.clone();
                        let next_ts = st.cursor_ts;
                        drop(st);
                        if let Some(f) = cb {
                            f(next_ts);
                        }
                        area.queue_draw();
                        glib::Propagation::Stop
                    }
                ));
                area.add_controller(keys);
            }
        } else {
            let st_unmap = Rc::clone(&state);
            area.connect_unmap(move |_| {
                let mut st = st_unmap.borrow_mut();
                st.static_cache = None;
            });
        }

        let st_destroy = Rc::clone(&state);
        area.connect_destroy(move |_| {
            let mut st = st_destroy.borrow_mut();
            st.on_hover_ts = None;
            st.formatter = None;
            st.hover_formatter = None;
            st.static_cache = None;
        });

        connect_style_redraw(&area);

        let st_d = Rc::clone(&state);
        area.set_draw_func(move |a, cr, w, h| {
            let sf = a.scale_factor().max(1);
            draw_chart(cr, w as f64, h as f64, sf, &mut st_d.borrow_mut());
        });

        Self { area, state }
    }

    pub fn set_tier(&self, tier: ChartTier) {
        let mut st = self.state.borrow_mut();
        if st.tier != tier {
            st.tier = tier;
            drop(st);
            self.area.queue_draw();
        }
    }

    pub fn set_empty_state(&self, empty_state: ChartEmptyState) {
        let mut st = self.state.borrow_mut();
        if st.empty_state != empty_state {
            st.empty_state = empty_state;
            st.data_serial = st.data_serial.wrapping_add(1);
            st.static_cache = None;
            drop(st);
            if self.area.is_mapped() {
                self.area.queue_draw();
            }
        }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn set_formatter(&self, f: impl Fn(f64) -> String + 'static) {
        let mut st = self.state.borrow_mut();
        st.formatter = Some(Rc::new(f));
        st.data_serial = st.data_serial.wrapping_add(1);
        st.static_cache = None;
        drop(st);
        self.area.queue_draw();
    }

    pub fn set_hover_formatter(&self, f: impl Fn(f64) -> String + 'static) {
        self.state.borrow_mut().hover_formatter = Some(Rc::new(f));
    }

    pub fn set_on_hover_ts(&self, cb: impl Fn(Option<f64>) + 'static) {
        self.state.borrow_mut().on_hover_ts = Some(Rc::new(cb));
    }

    pub fn set_hover_cache_hint(&self, active: bool) {
        let mut st = self.state.borrow_mut();
        st.external_hover_cache = active;
        if !active && !st.hover_active {
            st.static_cache = None;
        }
    }

    pub fn set_reference_lines(&self, lines: Vec<ChartRefLine>) {
        let mut st = self.state.borrow_mut();
        if st.ref_lines == lines {
            return;
        }
        st.ref_lines = lines;
        st.data_serial = st.data_serial.wrapping_add(1);
        st.static_cache = None;
        drop(st);
        if self.area.is_mapped() {
            self.area.queue_draw();
        }
    }

    pub fn set_scale_kind(&self, kind: AxisScaleKind) {
        let mut st = self.state.borrow_mut();
        if st.cfg.scale_kind != kind {
            st.cfg.scale_kind = kind;
            st.seen_span = None;
            st.data_serial = st.data_serial.wrapping_add(1);
            st.static_cache = None;
            drop(st);
            if self.area.is_mapped() {
                self.area.queue_draw();
            }
        }
    }

    pub fn set_temp_unit(&self, unit: &str) {
        let mut st = self.state.borrow_mut();
        if st.temp_unit != unit {
            st.temp_unit = unit.to_string();
            st.data_serial = st.data_serial.wrapping_add(1);
            st.static_cache = None;
            drop(st);
            if self.area.is_mapped() {
                self.area.queue_draw();
            }
        }
    }

    pub fn set_y_fixed(&self, y_fixed: Option<(f64, f64)>) {
        let mut st = self.state.borrow_mut();
        let same = match (st.cfg.y_fixed, y_fixed) {
            (Some((a, b)), Some((c, d))) => (a - c).abs() < 1e-6 && (b - d).abs() < 1e-6,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        st.cfg.y_fixed = y_fixed;
        st.seen_span = None;
        st.data_serial = st.data_serial.wrapping_add(1);
        st.static_cache = None;
        drop(st);
        self.area.queue_draw();
    }

    pub fn set_unit_suffix(&self, suffix: impl Into<String>) {
        let next = suffix.into();
        let mut st = self.state.borrow_mut();
        if st.cfg.unit_suffix != next {
            st.cfg.unit_suffix = next;
            st.data_serial = st.data_serial.wrapping_add(1);
            st.static_cache = None;
            drop(st);
            self.area.queue_draw();
        }
    }

    pub fn set_series(&self, series: Vec<ChartSeriesSpec>, stacked: bool) {
        let mut st = self.state.borrow_mut();
        let n = series.len();
        st.series = series;
        st.cfg.stacked = stacked;
        st.buf_x = vec![Vec::new(); n];
        st.buf_y = vec![Vec::new(); n];
        st.seen_span = None;
        st.data_serial = st.data_serial.wrapping_add(1);
        st.static_cache = None;
        drop(st);
        self.area.queue_draw();
    }

    pub fn push_values(&self, t: f64, vals: &[f64]) {
        {
            let mut st = self.state.borrow_mut();
            for (ser, &v) in st.series.iter_mut().zip(vals.iter()) {
                ser.ring.push(t, v);
            }
            st.data_serial = st.data_serial.wrapping_add(1);
        }
        if self.area.is_mapped() {
            self.area.queue_draw();
        }
    }

    /// Synchronize each series buffer directly from shared background `SeriesRing`s
    /// so no history is lost across page switches.
    pub fn sync_from_rings(&self, rings: &[&SeriesRing]) {
        {
            let mut st = self.state.borrow_mut();
            for (ser, ring) in st.series.iter_mut().zip(rings.iter()) {
                ser.ring.copy_from(ring);
            }
            st.data_serial = st.data_serial.wrapping_add(1);
        }
        if self.area.is_mapped() {
            self.area.queue_draw();
        }
    }

    pub fn set_window_s(&self, window_s: f64) {
        let clamped = window_s.max(5.0);
        let mut st = self.state.borrow_mut();
        if (st.cfg.window_s - clamped).abs() < 1e-6 {
            return;
        }
        st.cfg.window_s = clamped;
        st.seen_span = None;
        st.data_serial = st.data_serial.wrapping_add(1);
        st.static_cache = None;
        drop(st);
        self.area.queue_draw();
    }

    pub fn set_cursor_ts(&self, ts: Option<f64>) {
        let mut st = self.state.borrow_mut();
        if st.cursor_ts != ts {
            st.cursor_ts = ts;
            drop(st);
            if self.area.is_mapped() {
                self.area.queue_draw();
            }
        }
    }

    pub fn ts_at_x(&self, x: f64) -> Option<f64> {
        let st = self.state.borrow();
        let (gl, _gt, pw, _ph, t0, t1) = st.plot_bounds?;
        if pw <= 0.0 || x < gl || x > gl + pw {
            return None;
        }
        Some(t0 + (x - gl) / pw * (t1 - t0))
    }

    pub fn latest_ts(&self) -> Option<f64> {
        let st = self.state.borrow();
        st.series
            .iter()
            .filter_map(|s| s.ring.latest().map(|(t, _)| t))
            .reduce(f64::max)
    }

    pub fn value_at(&self, series_idx: usize, ts: f64) -> Option<f64> {
        let st = self.state.borrow();
        let ser = st.series.get(series_idx)?;
        let interval = st.cfg.sample_interval_s.max(0.5);
        ser.ring
            .nearest_finite_value(ts, interval * 1.6)
            .map(|v| v * ser.scale)
    }

    pub fn clear(&self) {
        let mut st = self.state.borrow_mut();
        for ser in &mut st.series {
            ser.ring.clear();
        }
        st.seen_span = None;
        st.data_serial = st.data_serial.wrapping_add(1);
        st.static_cache = None;
        drop(st);
        self.area.queue_draw();
    }
}

fn snap_ts_at_x(st: &ChartState, x: f64) -> Option<f64> {
    let (gl, _gt, pw, _ph, t0, t1) = st.plot_bounds?;
    if pw <= 0.0 || x < gl - 4.0 || x > gl + pw + 4.0 {
        return None;
    }
    let clamped = x.clamp(gl, gl + pw);
    let ht = t0 + (clamped - gl) / pw * (t1 - t0);
    let max_d = st.cfg.sample_interval_s.max(0.5) * 2.2;
    let mut best_t: Option<f64> = None;
    let mut best_d = f64::INFINITY;
    for ser in &st.series {
        if let Some((st_t, _)) = ser.ring.nearest_sample(ht, max_d) {
            let d = (st_t - ht).abs();
            if d < best_d {
                best_d = d;
                best_t = Some(st_t);
            }
        }
    }
    best_t
}

fn format_chart_val(st: &ChartState, val: f64) -> String {
    if let Some(ref f) = st.formatter {
        return f(val);
    }
    if (val - val.round()).abs() < 0.05 || val.abs() >= 100.0 {
        format!("{val:.0}{}", st.cfg.unit_suffix)
    } else {
        format!("{val:.1}{}", st.cfg.unit_suffix)
    }
}

fn format_hover_val(st: &ChartState, val: f64) -> String {
    if let Some(ref f) = st.hover_formatter {
        return f(val);
    }
    format_chart_val(st, val)
}

/// Adapt the sparkline x-axis start to the earliest sample within the rolling
/// window so trends span edge-to-edge immediately during startup warm-up.
pub fn sparkline_effective_t0(first_t: f64, t1: f64, window_s: f64) -> f64 {
    if first_t.is_finite() && t1.is_finite() && t1 - first_t > 1e-6 && t1 - first_t < window_s {
        first_t
    } else {
        t1 - window_s
    }
}

pub(crate) fn sleeping_rail_layout_y(h: f64, label_h: f64) -> (f64, f64, f64) {
    let lh = label_h.clamp(8.0, (h * 0.45).max(8.0));
    let bottom_pad = if h - lh >= 30.0 { 3.0 } else { 2.0 };
    let tick_label_y = (h - lh - bottom_pad).max(12.0);
    let rail_y = (tick_label_y - 3.5).max(lh + 3.0).floor() + 0.5;
    let cap_y = (rail_y - lh - 3.0).max(1.0);
    (cap_y, rail_y, tick_label_y)
}

fn sleeping_rail_ticks(
    y_fixed: Option<(f64, f64)>,
    is_f: bool,
    wide: bool,
) -> &'static [(f64, &'static str)] {
    if y_fixed == Some((0.0, 100.0)) {
        if wide {
            &[
                (0.0, "0%"),
                (0.25, "25%"),
                (0.50, "50%"),
                (0.75, "75%"),
                (1.0, "100%"),
            ]
        } else {
            &[(0.0, "0%"), (0.50, "50%"), (1.0, "100%")]
        }
    } else {
        match (is_f, wide) {
            (false, true) => &[
                (0.0, "20°"),
                (0.25, "40°"),
                (0.50, "60°"),
                (0.75, "80°"),
                (1.0, "100°"),
            ],
            (false, false) => &[(0.0, "20°"), (0.50, "60°"), (1.0, "100°")],
            (true, true) => &[
                (0.0, "70°"),
                (0.25, "105°"),
                (0.50, "140°"),
                (0.75, "175°"),
                (1.0, "210°"),
            ],
            (true, false) => &[(0.0, "70°"), (0.50, "140°"), (1.0, "210°")],
        }
    }
}

fn draw_sleeping_sparkline_rail(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    msg: &str,
    st: &ChartState,
    pal: &ChartPalette,
    dark: bool,
) {
    let y_fixed = st.cfg.y_fixed;
    let temp_unit = st.temp_unit.as_str();
    let gl = 2.0_f64;
    let gr = 4.0_f64;
    let pw = (w - gl - gr).max(8.0);

    let layout = new_layout(cr);
    layout.set_font_description(Some(&mono_font_desc(7.5, false)));
    let is_f = temp_unit == "F";
    layout.set_text(if y_fixed == Some((0.0, 100.0)) {
        "100%"
    } else if is_f {
        "210°"
    } else {
        "100°"
    });
    let lh = f64::from(layout.pixel_size().1);
    let (cap_y, rail_y, tick_label_y) = sleeping_rail_layout_y(h, lh);

    // Right-aligned calm status caption above the resting rail (WCAG AA >= 4.5:1).
    let caption = if msg.is_empty() { "Sleeping" } else { msg };
    let cap_col = pal.dim.with_alpha(if dark { 0.80 } else { 0.92 });
    layout.set_text(caption);
    let (cw, _) = layout.pixel_size();
    let display_cap = if (cw as f64) > pw - 16.0 && caption.contains('·') {
        caption.split('·').next().unwrap_or(caption).trim()
    } else {
        caption
    };
    draw_text_aligned(
        cr,
        &layout,
        display_cap,
        gl + pw,
        cap_y,
        cap_col,
        "right",
        "top",
    );

    // Subtle 1px dashed horizontal resting thermal rail.
    cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a.max(0.14));
    cr.set_line_width(1.0);
    cr.set_dash(&[4.0, 3.0], 0.0);
    cr.move_to(gl, rail_y);
    cr.line_to(gl + pw, rail_y);
    let _ = cr.stroke();
    cr.set_dash(&[], 0.0);

    // Graduated resting scale ticks below the rail (WCAG AA >= 4.5:1):
    // percentage for 0–100% utilization sparklines, unit-aware °C/°F for thermal rails.
    let ticks = sleeping_rail_ticks(y_fixed, is_f, w >= 210.0);
    let tick_col = pal.dim.with_alpha(if dark { 0.72 } else { 0.88 });
    for &(frac, lbl) in ticks {
        let tx = (gl + frac * pw).round() + 0.5;
        cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a.max(0.18));
        cr.set_line_width(1.0);
        cr.move_to(tx, rail_y - 2.0);
        cr.line_to(tx, rail_y + 2.0);
        let _ = cr.stroke();
        let align = if frac <= 0.01 {
            "left"
        } else if frac >= 0.99 {
            "right"
        } else {
            "center"
        };
        draw_text_aligned(cr, &layout, lbl, tx, tick_label_y, tick_col, align, "top");
    }

    // Quiet hollow brass resting ring near the cold left edge.
    let rx = gl + 8.0;
    cr.set_source_rgba(pal.bg_card.r, pal.bg_card.g, pal.bg_card.b, 1.0);
    cr.arc(rx, rail_y, 4.0, 0.0, std::f64::consts::TAU);
    let _ = cr.fill();
    cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 0.70);
    cr.set_line_width(1.2);
    cr.arc(rx, rail_y, 3.0, 0.0, std::f64::consts::TAU);
    let _ = cr.stroke();
}

fn draw_brass_endpoint(cr: &cairo::Context, px: f64, py: f64, pal: &ChartPalette) {
    cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 0.22);
    cr.arc(px, py, 5.0, 0.0, std::f64::consts::TAU);
    let _ = cr.fill();

    cr.set_source_rgba(pal.bg_card.r, pal.bg_card.g, pal.bg_card.b, 1.0);
    cr.arc(px, py, 3.4, 0.0, std::f64::consts::TAU);
    let _ = cr.fill();

    cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 1.0);
    cr.arc(px, py, 2.5, 0.0, std::f64::consts::TAU);
    let _ = cr.fill();
}

fn draw_chart(cr: &cairo::Context, w: f64, h: f64, scale_factor: i32, st: &mut ChartState) {
    let pal = palette();
    let dark = is_dark();
    if w < 16.0 || h < 16.0 {
        return;
    }

    match &st.empty_state {
        ChartEmptyState::Sleeping(msg) => {
            st.static_cache = None;
            if st.tier == ChartTier::Sparkline {
                draw_sleeping_sparkline_rail(cr, w, h, msg, st, pal, dark);
                return;
            }
            let layout = new_layout(cr);
            layout.set_font_description(Some(&sans_font_desc(10.0, false)));
            let label = if msg.is_empty() {
                "\u{263E} Sleeping".to_string()
            } else {
                format!("\u{263E} {msg}")
            };
            draw_text_aligned(
                cr,
                &layout,
                &label,
                w * 0.5,
                h * 0.5,
                pal.dim,
                "center",
                "middle",
            );
            return;
        }
        ChartEmptyState::Unavailable(msg) => {
            st.static_cache = None;
            let layout = new_layout(cr);
            layout.set_font_description(Some(&sans_font_desc(10.0, false)));
            let label = if msg.is_empty() {
                "Sensor unavailable"
            } else {
                msg.as_str()
            };
            draw_text_aligned(
                cr,
                &layout,
                label,
                w * 0.5,
                h * 0.5,
                pal.dim,
                "center",
                "middle",
            );
            return;
        }
        ChartEmptyState::ReadingSensors => {}
    }

    let use_cache = (st.hover_active || st.external_hover_cache) && st.tier != ChartTier::Sparkline;
    if use_cache {
        let sf = scale_factor.max(1);
        let w_px = (w.ceil() as i32).max(1) * sf;
        let h_px = (h.ceil() as i32).max(1) * sf;
        let key = CacheKey {
            data_serial: st.data_serial,
            w_px,
            h_px,
            scale_factor: sf,
            dark,
            window_bits: st.cfg.window_s.to_bits(),
            unit_f: st.temp_unit == "F",
        };
        let cache_hit = st.static_cache.as_ref().is_some_and(|c| c.key == key);
        if !cache_hit {
            if let Ok(surface) = cairo::ImageSurface::create(cairo::Format::ARgb32, w_px, h_px) {
                surface.set_device_scale(f64::from(sf), f64::from(sf));
                if let Ok(scr) = cairo::Context::new(&surface) {
                    let bounds = render_static_layer(&scr, w, h, st, pal, dark);
                    st.plot_bounds = bounds;
                    st.static_cache = Some(CachedStaticSurface {
                        key,
                        surface,
                        plot_bounds: bounds,
                        last_y_span: st.last_y_span,
                    });
                }
            }
        }
        if let Some(ref cache) = st.static_cache {
            st.plot_bounds = cache.plot_bounds;
            st.last_y_span = cache.last_y_span;
            let _ = cr.save();
            let _ = cr.set_source_surface(&cache.surface, 0.0, 0.0);
            let _ = cr.paint();
            let _ = cr.restore();
            render_overlay_layer(cr, w, h, st, pal, dark);
            return;
        }
    } else {
        st.static_cache = None;
    }

    st.plot_bounds = render_static_layer(cr, w, h, st, pal, dark);
    render_overlay_layer(cr, w, h, st, pal, dark);
}

fn render_static_layer(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    st: &mut ChartState,
    pal: &ChartPalette,
    dark: bool,
) -> Option<(f64, f64, f64, f64, f64, f64)> {
    let mut t1 = f64::NEG_INFINITY;
    for ser in &st.series {
        if let Some((t, _)) = ser.ring.latest() {
            t1 = t1.max(t);
        }
    }
    if !t1.is_finite() {
        let layout = new_layout(cr);
        layout.set_font_description(Some(&sans_font_desc(
            if st.tier == ChartTier::Sparkline {
                9.0
            } else {
                10.0
            },
            false,
        )));
        draw_text_aligned(
            cr,
            &layout,
            if st.tier == ChartTier::Sparkline {
                "Reading…"
            } else {
                "Reading sensors…"
            },
            w * 0.5,
            h * 0.5,
            pal.dim,
            "center",
            "middle",
        );
        return None;
    }
    let is_sparkline = st.tier == ChartTier::Sparkline;
    let window_start = t1 - st.cfg.window_s;
    let mut first_t = f64::INFINITY;
    for ser in &st.series {
        if let Some(ft) = ser.ring.first_finite_since(window_start) {
            first_t = first_t.min(ft);
        }
    }
    let t0 = if is_sparkline {
        sparkline_effective_t0(first_t, t1, st.cfg.window_s)
    } else {
        window_start
    };

    let n_ser = st.series.len();
    if st.buf_x.len() != n_ser {
        st.buf_x = vec![Vec::new(); n_ser];
        st.buf_y = vec![Vec::new(); n_ser];
    }

    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    let mut acc: Option<Vec<f64>> = None;
    let mut finite_count = 0usize;
    let mut first_val: Option<f64> = None;

    for idx in 0..n_ser {
        let mut ox = std::mem::take(&mut st.buf_x[idx]);
        let mut oy = std::mem::take(&mut st.buf_y[idx]);
        st.series[idx].ring.window_points_into(
            t0,
            t1,
            1.0,
            1.0 / (w / 1.5).max(2.0),
            st.cfg.use_max,
            st.cfg.sample_interval_s,
            st.series[idx].scale,
            &mut ox,
            &mut oy,
        );
        if st.cfg.stacked {
            if let Some(ref mut prev) = acc {
                let m = prev.len().min(oy.len());
                for i in 0..m {
                    let a = prev[i];
                    let v = oy[i];
                    prev[i] = if a.is_finite() || v.is_finite() {
                        (if a.is_finite() { a } else { 0.0 })
                            + (if v.is_finite() { v } else { 0.0 })
                    } else {
                        f64::NAN
                    };
                    oy[i] = prev[i];
                }
            } else {
                acc = Some(oy.clone());
            }
        }
        for &v in &oy {
            if v.is_finite() {
                lo = lo.min(v);
                hi = hi.max(v);
                finite_count += 1;
                if first_val.is_none() && idx == 0 {
                    first_val = Some(v);
                }
            }
        }
        st.buf_x[idx] = ox;
        st.buf_y[idx] = oy;
    }

    if finite_count == 1 && st.tier != ChartTier::Sparkline {
        if let Some(val) = first_val.or(hi.is_finite().then_some(hi)) {
            let layout = new_layout(cr);
            layout.set_font_description(Some(&sans_font_desc(11.0, true)));
            let txt = format_chart_val(st, val);
            draw_text_aligned(
                cr,
                &layout,
                &txt,
                w * 0.5,
                h * 0.5 - 8.0,
                pal.fg,
                "center",
                "middle",
            );
            layout.set_font_description(Some(&sans_font_desc(9.5, false)));
            draw_text_aligned(
                cr,
                &layout,
                "Live reading · collecting trend",
                w * 0.5,
                h * 0.5 + 12.0,
                pal.dim,
                "center",
                "middle",
            );
            return None;
        }
    }

    if let Some((_, fixed_hi)) = st.cfg.y_fixed {
        if hi.is_finite() && ((hi - fixed_hi).abs() / fixed_hi.abs().max(1.0)) < 1e-6 {
            hi = fixed_hi;
        }
    }

    let mut target_ticks = if st.cfg.compact {
        3usize
    } else {
        (((h - 28.0) / 30.0) as usize).clamp(2, 6)
    };
    if st.cfg.compact && st.cfg.dense_grid {
        target_ticks = 5;
    }

    let (ymin, ymax, step) = axis_span_scaled(
        st.cfg.scale_kind,
        st.cfg.y_fixed,
        st.cfg.y_floor,
        st.cfg.min_span,
        target_ticks,
        lo,
        hi,
        st.seen_span,
    );
    st.last_y_span = Some((ymin, ymax));
    if st.cfg.y_fixed.is_none() {
        st.seen_span = Some((ymin, ymax));
    }

    let layout = new_layout(cr);
    layout.set_font_description(Some(&sans_font_desc(9.0, false)));

    let mut ticks = Vec::new();
    let mut k = 0usize;
    if !is_sparkline {
        loop {
            let tv = ymin + step * (k as f64);
            if tv > ymax + step * 1e-6 || ticks.len() >= 12 {
                break;
            }
            ticks.push(tv);
            k += 1;
        }
    }
    let texts: Vec<String> = ticks.iter().map(|&t| format_chart_val(st, t)).collect();
    let mut lab_w = 0.0_f64;
    for txt in &texts {
        layout.set_text(txt);
        lab_w = lab_w.max(layout.pixel_size().0 as f64);
    }
    if st.cfg.y_fixed.is_some() && !is_sparkline {
        layout.set_text(&format_chart_val(st, ymax));
        lab_w = lab_w.max(layout.pixel_size().0 as f64);
    }

    let (gl, gr, gt, gb) = if is_sparkline {
        (1.0, 6.0, 5.0, 3.0)
    } else if st.cfg.compact {
        (0.0, lab_w + 8.0, 6.0, 16.0)
    } else if st.cfg.monitor {
        (6.0, lab_w + 14.0, 8.0, 20.0)
    } else {
        (lab_w.max(24.0) + 10.0, 8.0, 8.0, 20.0)
    };
    let pw = (w - gl - gr).max(4.0);
    let ph = (h - gt - gb).max(4.0);
    let span_y = (ymax - ymin).max(1e-9);
    let px_y = |v: f64| gt + (1.0 - (v - ymin) / span_y) * ph;

    // Gridlines & Y labels (omitted for Sparkline)
    cr.set_line_width(1.0);
    let lbl_alpha = if !dark {
        0.90
    } else if st.cfg.compact {
        0.80
    } else {
        pal.dim.a
    };
    let lbl_rgba = Rgba::new(pal.dim.r, pal.dim.g, pal.dim.b, lbl_alpha);

    if !is_sparkline {
        let top_y = px_y(ymax).round() + 0.5;
        let show_ceiling_lbl = st.cfg.y_fixed.is_some()
            && ticks
                .last()
                .is_some_and(|&last_t| (ymax - last_t).abs() > step * 0.08);

        if st.cfg.dense_grid && !st.cfg.compact && ph >= 140.0 {
            cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a * 0.55);
            for ki in 0..ticks.len() {
                let my = px_y(ymin + (ki as f64 + 0.5) * step).round() + 0.5;
                if my > gt && my < gt + ph {
                    cr.move_to(gl, my);
                    cr.line_to(gl + pw, my);
                    let _ = cr.stroke();
                }
            }
        }

        let mut prev_lbl_y = f64::INFINITY;
        for (&tick_v, text) in ticks.iter().zip(texts.iter()) {
            let y = px_y(tick_v).round() + 0.5;
            cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a);
            cr.move_to(gl, y);
            cr.line_to(gl + pw, y);
            let _ = cr.stroke();
            let too_close_prev = (prev_lbl_y - y).abs() < 13.0;
            let too_close_ceil = show_ceiling_lbl && (y - top_y).abs() < 14.0;
            if !too_close_prev && !too_close_ceil {
                if st.cfg.compact {
                    draw_text_aligned(cr, &layout, text, w, y, lbl_rgba, "right", "middle");
                } else if st.cfg.monitor {
                    draw_text_aligned(cr, &layout, text, w - 4.0, y, lbl_rgba, "right", "middle");
                } else {
                    draw_text_aligned(cr, &layout, text, gl - 6.0, y, lbl_rgba, "right", "middle");
                }
                prev_lbl_y = y;
            }
        }

        if show_ceiling_lbl
            || ticks
                .last()
                .is_some_and(|&last_t| last_t < ymax - step * 0.05)
        {
            cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a.max(0.14));
            cr.set_dash(&[3.0, 3.0], 0.0);
            cr.move_to(gl, top_y);
            cr.line_to(gl + pw, top_y);
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
            if show_ceiling_lbl {
                let ceil_txt = format_chart_val(st, ymax);
                if st.cfg.compact {
                    draw_text_aligned(
                        cr, &layout, &ceil_txt, w, top_y, lbl_rgba, "right", "middle",
                    );
                } else if st.cfg.monitor {
                    draw_text_aligned(
                        cr,
                        &layout,
                        &ceil_txt,
                        w - 4.0,
                        top_y,
                        lbl_rgba,
                        "right",
                        "middle",
                    );
                } else {
                    draw_text_aligned(
                        cr,
                        &layout,
                        &ceil_txt,
                        gl - 6.0,
                        top_y,
                        lbl_rgba,
                        "right",
                        "middle",
                    );
                }
            }
        }

        // Right-anchored sexagesimal X-axis ticks (always consistent with true plotted coordinates)
        let ty = gt + ph + if st.cfg.compact { 2.0 } else { 5.0 };
        let x_marks = sexagesimal_time_marks(st.cfg.window_s, pw);
        for &(frac, ref lbl) in &x_marks {
            let x = gl + frac * pw;
            if (st.cfg.dense_grid || !st.cfg.compact) && frac > 0.0 && frac < 1.0 {
                let gx = x.round() + 0.5;
                cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a * 0.45);
                cr.move_to(gx, gt);
                cr.line_to(gx, gt + ph);
                let _ = cr.stroke();
            }
            let align = if frac <= 0.02 {
                "left"
            } else if frac >= 0.98 {
                "right"
            } else {
                "center"
            };
            draw_text_aligned(cr, &layout, lbl, x, ty, lbl_rgba, align, "top");
        }

        // Truthful cold-start shading + vertical session-start hairline (never alters X-axis ticks)
        let elapsed = if first_t.is_finite() {
            (t1 - first_t).max(0.0)
        } else {
            st.cfg.window_s
        };
        if elapsed > 1.0 && elapsed < st.cfg.window_s * 0.92 {
            let start_frac = (1.0 - elapsed / st.cfg.window_s).clamp(0.0, 1.0);
            let sx = (gl + start_frac * pw).round() + 0.5;
            cr.set_source_rgba(
                pal.grid.r,
                pal.grid.g,
                pal.grid.b,
                if dark { 0.04 } else { 0.035 },
            );
            cr.rectangle(gl, gt, (sx - gl).max(0.0), ph);
            let _ = cr.fill();

            cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, 0.28);
            cr.set_line_width(1.0);
            cr.set_dash(&[2.0, 3.0], 0.0);
            cr.move_to(sx, gt);
            cr.line_to(sx, gt + ph);
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);

            if ph >= 56.0 && pw >= 160.0 {
                let win_lbl = fmt_rel_time(st.cfg.window_s);
                let pill_txt = format!(
                    "Collecting · {:.0}s / {}",
                    elapsed.round(),
                    win_lbl.trim_start_matches('-')
                );
                layout.set_font_description(Some(&mono_font_desc(7.5, false)));
                layout.set_text(&pill_txt);
                let (tw, th) = layout.pixel_size();
                let bw = f64::from(tw) + 10.0;
                let bh = f64::from(th) + 4.0;
                if bw < pw - 16.0 {
                    let bx = gl + 6.0;
                    let by = gt + ph - bh - 5.0;
                    rounded_rect(cr, bx, by, bw, bh, 4.0);
                    cr.set_source_rgba(pal.bg_card.r, pal.bg_card.g, pal.bg_card.b, 0.85);
                    let _ = cr.fill_preserve();
                    cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, 0.26);
                    cr.set_line_width(0.8);
                    let _ = cr.stroke();
                    cr.set_source_rgba(
                        pal.dim.r,
                        pal.dim.g,
                        pal.dim.b,
                        if dark { 0.82 } else { 0.92 },
                    );
                    cr.move_to((bx + 5.0).round(), (by + 2.0).round());
                    pangocairo::functions::show_layout(cr, &layout);
                }
                layout.set_font_description(Some(&sans_font_desc(9.0, false)));
            }
        }
    }

    // Reference lines (e.g. PSI 5% warning, NVMe 1 ms / 10 ms, MemTotal ceiling)
    for rline in &st.ref_lines {
        if !rline.value.is_finite() || rline.value < ymin || rline.value > ymax {
            continue;
        }
        let ry = px_y(rline.value).round() + 0.5;
        let col = pal.series(rline.color);
        cr.set_source_rgba(col.r, col.g, col.b, if dark { 0.42 } else { 0.50 });
        cr.set_line_width(1.0);
        if rline.dashed {
            cr.set_dash(&[4.0, 3.0], 0.0);
        }
        cr.move_to(gl, ry);
        cr.line_to(gl + pw, ry);
        let _ = cr.stroke();
        cr.set_dash(&[], 0.0);
        if let Some(ref lbl) = rline.label {
            if !is_sparkline && ph >= 48.0 {
                layout.set_font_description(Some(&mono_font_desc(7.5, false)));
                let (ly, valign) = if ry < gt + 14.0 {
                    (ry + 3.0, "top")
                } else {
                    ((ry - 2.0).max(gt + 2.0), "bottom")
                };
                draw_text_aligned(
                    cr,
                    &layout,
                    lbl,
                    gl + 4.0,
                    ly,
                    col.with_alpha(if dark { 0.78 } else { 0.90 }),
                    "left",
                    valign,
                );
                layout.set_font_description(Some(&sans_font_desc(9.0, false)));
            }
        }
    }

    // Plot series back to front
    let _ = cr.save();
    cr.rectangle(gl, gt - 2.0, pw + 1.0, ph + 4.0);
    cr.clip();

    let base_y = if ymin < 0.0 && 0.0 < ymax {
        px_y(0.0)
    } else {
        gt + ph
    };

    if is_sparkline {
        let base_line_y = (gt + ph).floor() + 0.5;
        let base_a = if dark { 0.12 } else { 0.14 };
        cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, base_a);
        cr.set_line_width(1.0);
        cr.move_to(gl, base_line_y);
        cr.line_to(gl + pw, base_line_y);
        let _ = cr.stroke();
    }

    for idx in (0..n_ser).rev() {
        let xs = &st.buf_x[idx];
        let ys = &st.buf_y[idx];
        if xs.is_empty() {
            continue;
        }
        let col = pal.series(st.series[idx].color);
        let fill = st.series[idx].fill;
        let dashed = st.series[idx].dashed;
        let custom_pat = st.series[idx].pattern.as_deref();

        for (a, b) in segments(ys) {
            if b - a == 1 {
                let py = px_y(ys[a]);
                if is_sparkline {
                    let _ = cr.save();
                    cr.set_source_rgba(col.r, col.g, col.b, col.a * 0.55);
                    cr.set_line_width(if idx == 0 { 1.6 } else { 1.25 });
                    cr.move_to(gl, py);
                    cr.line_to(gl + pw - 2.5, py);
                    let _ = cr.stroke();
                    let _ = cr.restore();
                } else {
                    let px = gl + xs[a] * pw;
                    let _ = cr.save();
                    cr.set_source_rgba(col.r, col.g, col.b, col.a * 0.42);
                    cr.set_line_width(1.25);
                    cr.set_dash(&[4.0, 4.0], 0.0);
                    cr.move_to(gl, py);
                    cr.line_to(gl + pw, py);
                    let _ = cr.stroke();
                    let _ = cr.restore();

                    cr.set_source_rgba(col.r, col.g, col.b, col.a * 0.22);
                    cr.arc(px, py, 5.0, 0.0, std::f64::consts::TAU);
                    let _ = cr.fill();

                    cr.set_source_rgba(col.r, col.g, col.b, col.a);
                    cr.arc(px, py, 2.8, 0.0, std::f64::consts::TAU);
                    let _ = cr.fill();
                }
                continue;
            }
            let pxs: Vec<f64> = xs[a..b].iter().map(|&x| gl + x * pw).collect();
            let vals = &ys[a..b];
            let segs = bezier_controls(&pxs, vals, 0, pxs.len(), px_y);

            if fill {
                cr.move_to(pxs[0], px_y(vals[0]));
                for s in &segs {
                    cr.curve_to(s.x1, s.y1, s.x2, s.y2, s.x3, s.y3);
                }
                if st.cfg.stacked && idx > 0 {
                    let prev_y = &st.buf_y[idx - 1];
                    for i in (0..pxs.len()).rev() {
                        cr.line_to(pxs[i], px_y(stacked_baseline_value(prev_y, a + i)));
                    }
                } else {
                    cr.line_to(pxs[pxs.len() - 1], base_y);
                    cr.line_to(pxs[0], base_y);
                }
                cr.close_path();
                let grad = cairo::LinearGradient::new(0.0, gt, 0.0, gt + ph);
                if is_sparkline {
                    let top_a = if dark { 0.24 } else { 0.16 };
                    grad.add_color_stop_rgba(0.0, col.r, col.g, col.b, top_a);
                    grad.add_color_stop_rgba(1.0, col.r, col.g, col.b, 0.02);
                } else {
                    let top_a = match (st.cfg.stacked, dark) {
                        (false, true) => 0.16,
                        (false, false) => 0.12,
                        (true, true) => 0.22,
                        (true, false) => 0.16,
                    };
                    let bot_a = match (st.cfg.stacked, dark) {
                        (false, _) => 0.02,
                        (true, true) => 0.06,
                        (true, false) => 0.04,
                    };
                    grad.add_color_stop_rgba(0.0, col.r, col.g, col.b, top_a);
                    grad.add_color_stop_rgba(1.0, col.r, col.g, col.b, bot_a);
                }
                let _ = cr.set_source(&grad);
                let _ = cr.fill();
            }

            if let Some(pat) = custom_pat {
                cr.set_dash(pat, 0.0);
            } else if dashed {
                cr.set_dash(&[4.0, 3.0], 0.0);
            } else {
                cr.set_dash(&[], 0.0);
            }
            // Szafir (2018): 2.0px primary / 1.75px secondary halves required ΔE vs 1.5px.
            let stroke_w = if is_sparkline {
                if idx == 0 {
                    1.6
                } else {
                    1.25
                }
            } else if idx == 0 {
                2.0
            } else {
                1.75
            };
            cr.set_line_width(stroke_w);
            cr.set_line_join(cairo::LineJoin::Round);
            cr.set_line_cap(cairo::LineCap::Round);
            cr.set_source_rgba(col.r, col.g, col.b, col.a);
            cr.move_to(pxs[0], px_y(vals[0]));
            for s in &segs {
                cr.curve_to(s.x1, s.y1, s.x2, s.y2, s.x3, s.y3);
            }
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
        }
    }
    let _ = cr.restore();

    // Live endpoint dot on newest sample (cumulative top contour when stacked)
    if let (Some(xs), Some(ys)) = (st.buf_x.first(), st.buf_y.first()) {
        if let (Some(&lx), Some(&ly_base)) = (xs.last(), ys.last()) {
            let ly = if st.cfg.stacked {
                let mut sum = 0.0;
                let mut any = false;
                for s_ys in &st.buf_y {
                    if let Some(&v) = s_ys.last() {
                        if v.is_finite() {
                            sum += v;
                            any = true;
                        }
                    }
                }
                if any {
                    sum
                } else {
                    f64::NAN
                }
            } else {
                ly_base
            };
            if lx.is_finite() && ly.is_finite() {
                let px = if is_sparkline {
                    if ys.iter().filter(|v| v.is_finite()).count() == 1 {
                        gl + pw - 2.5
                    } else {
                        (gl + lx * pw).clamp(gl + 3.0, gl + pw - 2.5)
                    }
                } else {
                    (gl + lx * pw).min(gl + pw - 2.5)
                };
                let py = px_y(ly);
                if is_sparkline {
                    draw_brass_endpoint(cr, px, py, pal);
                } else {
                    let col = pal.series(st.series[0].color);
                    cr.set_source_rgba(pal.bg_card.r, pal.bg_card.g, pal.bg_card.b, 1.0);
                    cr.arc(px, py, 3.8, 0.0, std::f64::consts::TAU);
                    let _ = cr.fill();
                    cr.set_source_rgba(col.r, col.g, col.b, col.a);
                    cr.arc(px, py, 2.8, 0.0, std::f64::consts::TAU);
                    let _ = cr.fill();
                }
            }
        }
    }

    Some((gl, gt, pw, ph, t0, t1))
}

fn render_overlay_layer(
    cr: &cairo::Context,
    w: f64,
    _h: f64,
    st: &ChartState,
    pal: &ChartPalette,
    dark: bool,
) {
    let is_sparkline = st.tier == ChartTier::Sparkline;
    if is_sparkline {
        return;
    }
    let Some((gl, gt, pw, ph, t0, t1)) = st.plot_bounds else {
        return;
    };
    let (ymin, ymax) = st
        .last_y_span
        .or(st.cfg.y_fixed)
        .or(st.seen_span)
        .unwrap_or((0.0, st.cfg.min_span.max(1.0)));
    let span_y = (ymax - ymin).max(1e-9);
    let px_y = |v: f64| gt + (1.0 - (v - ymin) / span_y) * ph;
    let max_d = st.cfg.sample_interval_s.max(0.5) * 2.2;

    // Synchronized page inspect cursor (Memory / Storage / dGPU linked crosshairs)
    if let Some(cts) = st.cursor_ts {
        if cts >= t0 - 1e-6 && cts <= t1 + 1e-6 {
            let cx = (gl + (cts - t0) / st.cfg.window_s * pw).floor() + 0.5;
            let _ = cr.save();
            cr.set_antialias(cairo::Antialias::None);
            cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 0.62);
            cr.set_line_width(1.0);
            cr.move_to(cx, gt);
            cr.line_to(cx, gt + ph);
            let _ = cr.stroke();
            let _ = cr.restore();

            let mut cum = 0.0_f64;
            for ser in &st.series {
                if let Some(raw_v) = ser.ring.nearest_finite_value(cts, max_d) {
                    let mut v = raw_v * ser.scale;
                    if st.cfg.stacked {
                        cum += v;
                        v = cum;
                    }
                    let col = pal.series(ser.color);
                    let py = px_y(v).clamp(gt, gt + ph);
                    cr.set_source_rgba(pal.bg_card.r, pal.bg_card.g, pal.bg_card.b, 1.0);
                    cr.arc(cx, py, 4.2, 0.0, std::f64::consts::TAU);
                    let _ = cr.fill();
                    cr.set_source_rgba(col.r, col.g, col.b, 1.0);
                    cr.arc(cx, py, 3.0, 0.0, std::f64::consts::TAU);
                    let _ = cr.fill();
                }
            }
        }
    }

    // Hover or keyboard vertical guide & readout tooltip card
    let snap_t = if !st.cfg.compact && st.cfg.tooltip {
        st.snapped_hover_ts.or(if st.kbd_inspecting {
            st.cursor_ts
        } else {
            None
        })
    } else {
        None
    };
    let draw_hover_guide = snap_t.is_some() && snap_t != st.cursor_ts;
    let Some(snap_t) = snap_t else {
        return;
    };
    if snap_t < t0 - 1e-6 || snap_t > t1 + 1e-6 {
        return;
    }

    let sx = gl + (snap_t - t0) / st.cfg.window_s * pw;
    let sline = sx.floor() + 0.5;
    if draw_hover_guide {
        let _ = cr.save();
        cr.set_antialias(cairo::Antialias::None);
        cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 0.62);
        cr.set_line_width(1.0);
        cr.move_to(sline, gt);
        cr.line_to(sline, gt + ph);
        let _ = cr.stroke();
        let _ = cr.restore();
    }

    let ago = (t1 - snap_t).max(0.0);
    let mut rows = vec![if ago < 0.6 {
        "Now".to_string()
    } else {
        format!("{ago:.0}s ago")
    }];
    let mut cum = 0.0_f64;
    let mut any_finite = false;
    for ser in &st.series {
        let val_opt = ser
            .ring
            .nearest_finite_value(snap_t, max_d)
            .map(|v| v * ser.scale);
        if let Some(v) = val_opt {
            any_finite = true;
            cum += v;
            let py = px_y(if st.cfg.stacked { cum } else { v }).clamp(gt, gt + ph);
            let col = pal.series(ser.color);
            cr.set_source_rgba(pal.bg_card.r, pal.bg_card.g, pal.bg_card.b, 1.0);
            cr.arc(sline, py, 4.2, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
            cr.set_source_rgba(col.r, col.g, col.b, 1.0);
            cr.arc(sline, py, 3.0, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        }
        let val_str = match val_opt {
            Some(v) => format_hover_val(st, v),
            None => "–".into(),
        };
        if ser.label.is_empty() {
            rows.push(val_str);
        } else {
            rows.push(format!("{}  {val_str}", ser.label));
        }
    }
    if st.cfg.stacked && st.cfg.show_stacked_total && any_finite {
        rows.push(format!("Total  {}", format_hover_val(st, cum)));
    }

    let layout = new_layout(cr);
    layout.set_font_description(Some(&sans_font_desc(9.0, false)));
    let tip_body = rows.join("\n");
    layout.set_text(&tip_body);
    let (tw, th) = layout.pixel_size();
    let card_w = (tw as f64) + 14.0;
    let card_h = (th as f64) + 8.0;
    let mut bx = if sx + 12.0 + card_w < gl + pw {
        sx + 12.0
    } else {
        sx - card_w - 12.0
    };
    bx = bx.clamp(2.0, (w - card_w - 2.0).max(2.0));
    let by = gt + 4.0;
    rounded_rect(cr, bx, by, card_w, card_h, 6.0);
    if dark {
        cr.set_source_rgba(pal.bg_card.r, pal.bg_card.g, pal.bg_card.b, 0.96);
    } else {
        cr.set_source_rgba(0.99, 0.98, 0.96, 0.97);
    }
    let _ = cr.fill_preserve();
    cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, 0.50);
    cr.set_line_width(1.0);
    let _ = cr.stroke();
    cr.set_source_rgba(pal.fg.r, pal.fg.g, pal.fg.b, 0.96);
    cr.move_to((bx + 7.0).round(), (by + 4.0).round());
    pangocairo::functions::show_layout(cr, &layout);
}

#[allow(clippy::too_many_arguments)]
fn draw_text_aligned(
    cr: &cairo::Context,
    layout: &pango::Layout,
    text: &str,
    x: f64,
    y: f64,
    col: Rgba,
    halign: &str,
    valign: &str,
) {
    layout.set_text(text);
    let (lw, lh) = layout.pixel_size();
    let dx = match halign {
        "right" => x - (lw as f64),
        "center" => x - (lw as f64) * 0.5,
        _ => x,
    };
    let dy = match valign {
        "bottom" => y - (lh as f64),
        "middle" => y - (lh as f64) * 0.5,
        _ => y,
    };
    cr.set_source_rgba(col.r, col.g, col.b, col.a);
    cr.move_to(dx.round(), dy.round());
    pangocairo::functions::show_layout(cr, layout);
}

// -- CoreGrid (Clustered P/E hybrid topology with Physical SMT pairing, heat tint, hover) --

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreGridMode {
    Physical,
    Logical,
}

#[derive(Debug, Clone)]
pub struct CoreGridInfo {
    pub cpu_idx: u32,
    pub kind: Option<String>,
    pub core_id: Option<u32>,
    pub thread: u32,
    pub pct: f64,
    pub mhz: Option<f64>,
    pub temp_c: Option<f64>,
    pub ring: SeriesRing,
}

#[derive(Debug, Clone)]
pub struct CoreClusterCell {
    pub label: String,
    pub badge: String,
    pub is_ecore: bool,
    pub pct: f64,
    pub thread_pcts: Vec<f64>,
    pub mhz: Option<f64>,
    pub temp_c: Option<f64>,
    pub ring: SeriesRing,
}

fn average_rings(a: &SeriesRing, b: &SeriesRing) -> SeriesRing {
    if a.is_empty() {
        return b.clone();
    }
    if b.is_empty() {
        return a.clone();
    }
    let mut out = SeriesRing::new(a.len().max(b.len()).max(120));
    let (ta, va) = a.to_slices();
    let (_, vb) = b.to_slices();
    for (i, (&t, &v1)) in ta.iter().zip(va.iter()).enumerate() {
        let v2 = vb.get(i).copied().unwrap_or(v1);
        out.push(t, (v1 + v2) * 0.5);
    }
    out
}

pub fn build_core_clusters(
    infos: &[CoreGridInfo],
    mode: CoreGridMode,
) -> (Vec<CoreClusterCell>, Vec<CoreClusterCell>) {
    let mut p_raw: Vec<&CoreGridInfo> = Vec::new();
    let mut e_raw: Vec<&CoreGridInfo> = Vec::new();
    for info in infos {
        if info.kind.as_deref() == Some("E") {
            e_raw.push(info);
        } else {
            p_raw.push(info);
        }
    }

    let make_logical =
        |items: &[&CoreGridInfo], prefix: &str, is_e: bool| -> Vec<CoreClusterCell> {
            items
                .iter()
                .enumerate()
                .map(|(idx, info)| CoreClusterCell {
                    label: format!("CPU {}", info.cpu_idx),
                    badge: if info.kind.as_deref() == Some("P") {
                        format!("P · T{}", info.thread)
                    } else if info.kind.as_deref() == Some("E") {
                        format!("{prefix}{idx}")
                    } else {
                        String::new()
                    },
                    is_ecore: is_e,
                    pct: info.pct,
                    thread_pcts: vec![info.pct],
                    mhz: info.mhz,
                    temp_c: info.temp_c,
                    ring: info.ring.clone(),
                })
                .collect()
        };

    if mode == CoreGridMode::Logical {
        return (
            make_logical(&p_raw, "P", false),
            make_logical(&e_raw, "E", true),
        );
    }

    // Physical mode: pair SMT siblings sharing the same physical core_id
    let mut p_groups: Vec<(u32, Vec<&CoreGridInfo>)> = Vec::new();
    for info in &p_raw {
        let key = info.core_id.unwrap_or(info.cpu_idx);
        if let Some((_, bucket)) = p_groups.iter_mut().find(|(k, _)| *k == key) {
            bucket.push(info);
        } else {
            p_groups.push((key, vec![info]));
        }
    }
    let has_any_hybrid = !e_raw.is_empty() && !p_raw.is_empty();
    let p_cells = p_groups
        .into_iter()
        .enumerate()
        .map(|(idx, (_, mut group))| {
            group.sort_by_key(|c| c.cpu_idx);
            let n = group.len().max(1) as f64;
            let pct = group.iter().map(|c| c.pct).sum::<f64>() / n;
            let thread_pcts: Vec<f64> = group.iter().map(|c| c.pct).collect();
            let mhz_vals: Vec<f64> = group.iter().filter_map(|c| c.mhz).collect();
            let mhz = (!mhz_vals.is_empty())
                .then(|| mhz_vals.iter().sum::<f64>() / mhz_vals.len() as f64);
            let temp_c = group
                .iter()
                .filter_map(|c| c.temp_c)
                .fold(None::<f64>, |acc, t| Some(acc.map_or(t, |a| a.max(t))));
            let ring = if group.len() >= 2 {
                average_rings(&group[0].ring, &group[1].ring)
            } else {
                group[0].ring.clone()
            };
            let label = if has_any_hybrid {
                format!("P{idx}")
            } else {
                format!("Core {idx}")
            };
            let badge = if group.len() >= 2 {
                format!(
                    "{}T · #{}·{}",
                    group.len(),
                    group[0].cpu_idx,
                    group[1].cpu_idx
                )
            } else {
                format!("CPU {}", group[0].cpu_idx)
            };
            CoreClusterCell {
                label,
                badge,
                is_ecore: false,
                pct,
                thread_pcts,
                mhz,
                temp_c,
                ring,
            }
        })
        .collect();

    let e_cells = e_raw
        .into_iter()
        .enumerate()
        .map(|(idx, info)| CoreClusterCell {
            label: format!("E{idx}"),
            badge: format!("CPU {}", info.cpu_idx),
            is_ecore: true,
            pct: info.pct,
            thread_pcts: vec![info.pct],
            mhz: info.mhz,
            temp_c: info.temp_c,
            ring: info.ring.clone(),
        })
        .collect();

    (p_cells, e_cells)
}

fn core_cluster_cols(avail_w: f64, count: usize, min_w: f64, gap: f64) -> usize {
    let raw = (((avail_w + gap) / (min_w + gap)).floor() as usize).max(1);
    if count >= 8 && raw >= 8 {
        8
    } else if count >= 4 && raw >= 4 {
        4
    } else if count >= 2 && raw >= 2 {
        2
    } else {
        raw.min(count.max(1)).max(1)
    }
}

fn core_grid_layout_height(
    w: f64,
    p_len: usize,
    e_len: usize,
    mode: CoreGridMode,
) -> (usize, usize, i32) {
    let gap = CoreGrid::GAP as f64;
    let ch = CoreGrid::CELL_H as f64;
    let min_w = if mode == CoreGridMode::Physical {
        172.0
    } else {
        142.0
    };
    let head_h = 22.0;
    let sec_gap = 14.0;
    let p_cols = if p_len > 0 {
        core_cluster_cols(w.max(200.0), p_len, min_w, gap)
    } else {
        1
    };
    let e_cols = if e_len > 0 {
        core_cluster_cols(w.max(200.0), e_len, min_w, gap)
    } else {
        1
    };
    let mut h = 0.0;
    if p_len > 0 {
        let rows = p_len.div_ceil(p_cols) as f64;
        if e_len > 0 {
            h += head_h;
        }
        h += rows * ch + (rows - 1.0).max(0.0) * gap;
    }
    if e_len > 0 {
        if p_len > 0 {
            h += sec_gap + head_h;
        }
        let rows = e_len.div_ceil(e_cols) as f64;
        h += rows * ch + (rows - 1.0).max(0.0) * gap;
    }
    (p_cols, e_cols, h.ceil().max(CoreGrid::CELL_H as f64) as i32)
}

#[derive(Clone)]
struct CoreHitRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    cell: CoreClusterCell,
}

#[derive(Clone)]
pub struct CoreGrid {
    area: gtk4::DrawingArea,
    infos: Rc<RefCell<Vec<CoreGridInfo>>>,
    temp_unit: Rc<RefCell<String>>,
    mode: Rc<std::cell::Cell<CoreGridMode>>,
    last_w: Rc<std::cell::Cell<f64>>,
    hover_idx: Rc<std::cell::Cell<Option<usize>>>,
}

impl CoreGrid {
    const CELL_H: i32 = 88;
    const GAP: i32 = 8;

    pub fn new(width: i32, height: i32) -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(width.min(240));
        area.set_content_height(height.max(Self::CELL_H));
        area.set_hexpand(true);
        area.set_focus_on_click(false);
        let infos = Rc::new(RefCell::new(Vec::<CoreGridInfo>::new()));
        let temp_unit = Rc::new(RefCell::new("C".to_string()));
        let mode = Rc::new(std::cell::Cell::new(CoreGridMode::Physical));
        let last_w = Rc::new(std::cell::Cell::new(width.max(420) as f64));
        let hits = Rc::new(RefCell::new(Vec::<CoreHitRect>::new()));
        let hover_idx = Rc::new(std::cell::Cell::new(None::<usize>));

        let infos_r = Rc::clone(&infos);
        let mode_r = Rc::clone(&mode);
        let lw_r = Rc::clone(&last_w);
        area.connect_resize(move |a, w, _| {
            lw_r.set(w.max(200) as f64);
            let (p_cells, e_cells) = build_core_clusters(&infos_r.borrow(), mode_r.get());
            let (_, _, want_h) =
                core_grid_layout_height(w as f64, p_cells.len(), e_cells.len(), mode_r.get());
            if a.content_height() != want_h {
                a.set_content_height(want_h);
            }
        });

        let motion = gtk4::EventControllerMotion::new();
        let hits_m = Rc::clone(&hits);
        let hover_m = Rc::clone(&hover_idx);
        let area_m = area.downgrade();
        motion.connect_motion(move |_, x, y| {
            let found = hits_m
                .borrow()
                .iter()
                .position(|r| x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h);
            if hover_m.get() != found {
                hover_m.set(found);
                if let Some(a) = area_m.upgrade() {
                    a.queue_draw();
                }
            }
        });
        let hover_l = Rc::clone(&hover_idx);
        let area_l = area.downgrade();
        motion.connect_leave(move |_| {
            if hover_l.get().is_some() {
                hover_l.set(None);
                if let Some(a) = area_l.upgrade() {
                    a.queue_draw();
                }
            }
        });
        area.add_controller(motion);

        connect_style_redraw(&area);
        let infos_d = Rc::clone(&infos);
        let unit_d = Rc::clone(&temp_unit);
        let mode_d = Rc::clone(&mode);
        let hits_d = Rc::clone(&hits);
        let hover_d = Rc::clone(&hover_idx);
        area.set_draw_func(move |_, cr, w, h| {
            draw_core_grid(
                cr,
                w as f64,
                h as f64,
                &infos_d.borrow(),
                &unit_d.borrow(),
                mode_d.get(),
                &mut hits_d.borrow_mut(),
                hover_d.get(),
            );
        });
        Self {
            area,
            infos,
            temp_unit,
            mode,
            last_w,
            hover_idx,
        }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn set_mode(&self, next: CoreGridMode) {
        if self.mode.get() != next {
            self.mode.set(next);
            self.hover_idx.set(None);
            let (p_cells, e_cells) = build_core_clusters(&self.infos.borrow(), next);
            let (_, _, want_h) =
                core_grid_layout_height(self.last_w.get(), p_cells.len(), e_cells.len(), next);
            if self.area.content_height() != want_h {
                self.area.set_content_height(want_h);
            }
            if self.area.is_mapped() {
                self.area.queue_draw();
            }
        }
    }

    pub fn update(&self, core_loads: &[f64]) {
        {
            let mut list = self.infos.borrow_mut();
            let now_t = list
                .first()
                .and_then(|c| c.ring.latest().map(|(t, _)| t + 1.0))
                .unwrap_or(1.0);
            if list.len() != core_loads.len() {
                *list = core_loads
                    .iter()
                    .enumerate()
                    .map(|(i, &p)| {
                        let mut ring = SeriesRing::new(120);
                        ring.push(now_t, p);
                        CoreGridInfo {
                            cpu_idx: i as u32,
                            kind: None,
                            core_id: Some(i as u32),
                            thread: 0,
                            pct: p,
                            mhz: None,
                            temp_c: None,
                            ring,
                        }
                    })
                    .collect();
            } else {
                for (c, &p) in list.iter_mut().zip(core_loads.iter()) {
                    c.pct = p;
                    c.ring.push(now_t, p);
                }
            }
            let (p_cells, e_cells) = build_core_clusters(&list, self.mode.get());
            let (_, _, want_h) = core_grid_layout_height(
                self.last_w.get(),
                p_cells.len(),
                e_cells.len(),
                self.mode.get(),
            );
            if self.area.content_height() != want_h {
                self.area.set_content_height(want_h);
            }
        }
        if self.area.is_mapped() {
            self.area.queue_draw();
        }
    }

    pub fn update_cores(&self, new_infos: &[CoreGridInfo], unit: &str) {
        {
            *self.temp_unit.borrow_mut() = unit.to_string();
            let mut list = self.infos.borrow_mut();
            list.clear();
            list.extend_from_slice(new_infos);
            let (p_cells, e_cells) = build_core_clusters(&list, self.mode.get());
            let (_, _, want_h) = core_grid_layout_height(
                self.last_w.get(),
                p_cells.len(),
                e_cells.len(),
                self.mode.get(),
            );
            if self.area.content_height() != want_h {
                self.area.set_content_height(want_h);
            }
        }
        if self.area.is_mapped() {
            self.area.queue_draw();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_cluster_summary(
    cr: &cairo::Context,
    lay: &pango::Layout,
    title: &str,
    cells: &[CoreClusterCell],
    y: f64,
    w: f64,
    rgb: Rgba,
    temp_unit: &str,
    pal: &ChartPalette,
) {
    let n = cells.len().max(1) as f64;
    let avg_pct = cells.iter().map(|c| c.pct).sum::<f64>() / n;
    let mhz_vals: Vec<f64> = cells.iter().filter_map(|c| c.mhz).collect();
    let max_temp = cells
        .iter()
        .filter_map(|c| c.temp_c)
        .fold(None::<f64>, |acc, t| Some(acc.map_or(t, |a| a.max(t))));
    let mut parts = vec![format!("avg {avg_pct:.0}%")];
    if !mhz_vals.is_empty() {
        let avg_ghz = (mhz_vals.iter().sum::<f64>() / mhz_vals.len() as f64) / 1000.0;
        parts.push(format!("{avg_ghz:.2} GHz"));
    }
    if let Some(t) = max_temp {
        parts.push(format!("max {:.0}°", temp_value(t, temp_unit)));
    }
    let small = sans_font_desc(9.0, false);
    lay.set_font_description(Some(&small));
    draw_text_aligned(cr, lay, title, 2.0, y + 3.0, rgb, "left", "top");
    draw_text_aligned(
        cr,
        lay,
        &parts.join(" · "),
        w - 2.0,
        y + 3.0,
        pal.dim,
        "right",
        "top",
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_core_grid(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    infos: &[CoreGridInfo],
    temp_unit: &str,
    mode: CoreGridMode,
    hits: &mut Vec<CoreHitRect>,
    hover_idx: Option<usize>,
) {
    let pal = palette();
    let dark = is_dark();
    hits.clear();
    if infos.is_empty() || w < 24.0 {
        return;
    }
    let (p_cells, e_cells) = build_core_clusters(infos, mode);
    let (p_cols, e_cols, _) = core_grid_layout_height(w, p_cells.len(), e_cells.len(), mode);
    let gap = CoreGrid::GAP as f64;
    let ch = CoreGrid::CELL_H as f64;
    let head_h = 22.0;
    let sec_gap = 14.0;
    let is_hybrid = !p_cells.is_empty() && !e_cells.is_empty();

    let lay = new_layout(cr);
    let small = sans_font_desc(9.0, false);
    let big = sans_font_desc(10.0, true);

    let mut latest_t = f64::NEG_INFINITY;
    for info in infos {
        if let Some((t, _)) = info.ring.latest() {
            latest_t = latest_t.max(t);
        }
    }
    let t1 = if latest_t.is_finite() { latest_t } else { 60.0 };
    let t0 = t1 - 60.0;

    let mut ox = Vec::with_capacity(64);
    let mut oy = Vec::with_capacity(64);
    let mut y_cursor = 0.0_f64;

    let groups: [(&str, &[CoreClusterCell], usize, Rgba); 2] = [
        ("Performance cores", &p_cells, p_cols, pal.line),
        ("Efficient cores", &e_cells, e_cols, pal.gold),
    ];

    for (gtitle, cells, cols, rgb) in groups {
        if cells.is_empty() {
            continue;
        }
        if is_hybrid {
            draw_cluster_summary(cr, &lay, gtitle, cells, y_cursor, w, rgb, temp_unit, pal);
            y_cursor += head_h;
        }
        let cols = cols.max(1);
        let cw = ((w - gap * ((cols - 1) as f64)) / (cols as f64)).max(40.0);
        for (idx, cell) in cells.iter().enumerate() {
            let r = idx / cols;
            let c = idx % cols;
            let x0 = (c as f64) * (cw + gap);
            let y0 = y_cursor + (r as f64) * (ch + gap);
            let hit_i = hits.len();
            let hovered = hover_idx == Some(hit_i);
            hits.push(CoreHitRect {
                x: x0,
                y: y0,
                w: cw,
                h: ch,
                cell: cell.clone(),
            });

            // Pre-attentive load-intensity heat tint
            let heat = (cell.pct / 100.0).clamp(0.0, 1.0);
            rounded_rect(cr, x0, y0, cw, ch, 10.0);
            let base_a = if dark { 0.032 } else { 0.035 };
            if dark {
                cr.set_source_rgba(1.0, 1.0, 1.0, base_a);
            } else {
                cr.set_source_rgba(0.16, 0.10, 0.09, base_a);
            }
            let _ = cr.fill();

            if heat > 0.02 {
                rounded_rect(cr, x0, y0, cw, ch, 10.0);
                let tint_a = if dark {
                    0.04 + heat * 0.18
                } else {
                    0.03 + heat * 0.14
                };
                cr.set_source_rgba(rgb.r, rgb.g, rgb.b, tint_a);
                let _ = cr.fill();
            }

            // Sparkline (height 26px at bottom)
            let (gx, gy, gw, gh) = (x0 + 1.0, y0 + ch - 28.0, (cw - 2.0).max(4.0), 26.0);
            if !cell.ring.is_empty() {
                cell.ring
                    .window_points_into(t0, t1, gw, 2.0, true, 1.0, 1.0, &mut ox, &mut oy);
                for (a, b) in segments(&oy) {
                    if b - a < 2 {
                        continue;
                    }
                    let pts: Vec<(f64, f64)> = (a..b)
                        .map(|i| (gx + ox[i], gy + gh - (oy[i].clamp(0.0, 100.0) / 100.0) * gh))
                        .collect();
                    cr.move_to(pts[0].0, gy + gh);
                    for &(px, py) in &pts {
                        cr.line_to(px, py);
                    }
                    cr.line_to(pts[pts.len() - 1].0, gy + gh);
                    cr.close_path();
                    cr.set_source_rgba(rgb.r, rgb.g, rgb.b, if dark { 0.24 } else { 0.16 });
                    let _ = cr.fill();

                    cr.move_to(pts[0].0, pts[0].1);
                    for &(px, py) in &pts[1..] {
                        cr.line_to(px, py);
                    }
                    cr.set_source_rgba(rgb.r, rgb.g, rgb.b, 0.92);
                    cr.set_line_width(1.25);
                    let _ = cr.stroke();
                }
            }

            // Border (subtle brass outline on hover)
            rounded_rect(cr, x0 + 0.5, y0 + 0.5, cw - 1.0, ch - 1.0, 10.0);
            if hovered {
                cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 0.85);
                cr.set_line_width(1.4);
            } else {
                cr.set_source_rgba(
                    pal.grid.r,
                    pal.grid.g,
                    pal.grid.b,
                    if dark { 0.10 } else { 0.12 },
                );
                cr.set_line_width(1.0);
            }
            let _ = cr.stroke();

            // Row 1: Core label + badge
            lay.set_font_description(Some(&small));
            draw_text_aligned(
                cr,
                &lay,
                &cell.label,
                x0 + 10.0,
                y0 + 6.0,
                pal.dim,
                "left",
                "top",
            );
            if !cell.badge.is_empty() {
                draw_text_aligned(
                    cr,
                    &lay,
                    &cell.badge,
                    x0 + cw - 9.0,
                    y0 + 6.0,
                    Rgba::new(rgb.r, rgb.g, rgb.b, 0.92),
                    "right",
                    "top",
                );
            }

            // Row 2: % + GHz · temp
            lay.set_font_description(Some(&big));
            draw_text_aligned(
                cr,
                &lay,
                &format!("{:.0}%", cell.pct),
                x0 + 10.0,
                y0 + 22.0,
                pal.fg,
                "left",
                "top",
            );
            lay.set_font_description(Some(&small));
            let mut sub = match cell.mhz {
                Some(m) if m > 0.0 => format!("{:.2} GHz", m / 1000.0),
                _ => "–".into(),
            };
            if let Some(tc) = cell.temp_c.filter(|t| t.is_finite()) {
                sub.push_str(&format!(" · {:.0}°", temp_value(tc, temp_unit)));
            }
            draw_text_aligned(
                cr,
                &lay,
                &sub,
                x0 + cw - 9.0,
                y0 + 25.0,
                pal.dim,
                "right",
                "top",
            );

            // Row 3: Dual-thread T0/T1 split activity bar for paired physical SMT cores
            if cell.thread_pcts.len() >= 2 && cw >= 96.0 {
                let bx = x0 + 10.0;
                let by = y0 + 44.0;
                let bw = ((cw - 24.0) * 0.5).max(16.0);
                let bh = 4.0;
                for (ti, &tp) in cell.thread_pcts.iter().take(2).enumerate() {
                    let tx = bx + (ti as f64) * (bw + 4.0);
                    rounded_rect(cr, tx, by, bw, bh, 2.0);
                    cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, 0.16);
                    let _ = cr.fill();
                    let fw = (bw * (tp / 100.0).clamp(0.0, 1.0)).max(0.0);
                    if fw > 0.5 {
                        rounded_rect(cr, tx, by, fw, bh, 2.0);
                        let alpha = if ti == 0 { 0.90 } else { 0.62 };
                        cr.set_source_rgba(rgb.r, rgb.g, rgb.b, alpha);
                        let _ = cr.fill();
                    }
                }
            }
        }
        let rows = cells.len().div_ceil(cols) as f64;
        y_cursor += rows * ch + (rows - 1.0).max(0.0) * gap + sec_gap;
    }

    // Floating hover tooltip card
    if let Some(hi) = hover_idx {
        if let Some(hr) = hits.get(hi) {
            let mut tip_parts = vec![format!("{} · {:.1}%", hr.cell.label, hr.cell.pct)];
            if hr.cell.thread_pcts.len() >= 2 {
                tip_parts.push(format!(
                    "T0 {:.0}% / T1 {:.0}%",
                    hr.cell.thread_pcts[0], hr.cell.thread_pcts[1]
                ));
            }
            if let Some(m) = hr.cell.mhz.filter(|v| *v > 0.0) {
                tip_parts.push(format!("{:.2} GHz", m / 1000.0));
            }
            if let Some(t) = hr.cell.temp_c.filter(|v| v.is_finite()) {
                tip_parts.push(format!(
                    "{:.0}°{}",
                    temp_value(t, temp_unit),
                    if temp_unit == "F" { "F" } else { "C" }
                ));
            }
            let txt = tip_parts.join("  ·  ");
            lay.set_font_description(Some(&small));
            lay.set_text(&txt);
            let (tw, th) = lay.pixel_size();
            let pw = f64::from(tw) + 16.0;
            let ph = f64::from(th) + 10.0;
            let tx = (hr.x + (hr.w - pw) * 0.5).clamp(2.0, (w - pw - 2.0).max(2.0));
            let ty = if hr.y >= ph + 6.0 {
                hr.y - ph - 4.0
            } else {
                (hr.y + hr.h + 4.0).min((h - ph - 2.0).max(2.0))
            };
            rounded_rect(cr, tx, ty, pw, ph, 7.0);
            if dark {
                cr.set_source_rgba(0.09, 0.075, 0.07, 0.96);
            } else {
                cr.set_source_rgba(0.10, 0.08, 0.075, 0.94);
            }
            let _ = cr.fill_preserve();
            cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 0.55);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
            cr.set_source_rgba(0.95, 0.93, 0.89, 1.0);
            cr.move_to(tx + 8.0, ty + 5.0);
            pangocairo::functions::show_layout(cr, &lay);
        }
    }
}

// -- Meter (horizontal bar) --

#[derive(Clone)]
pub struct Meter {
    area: gtk4::DrawingArea,
    fraction: Rc<RefCell<(f64, bool)>>,
}

impl Meter {
    pub fn new(width: i32, height: i32) -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(width.min(220));
        area.set_content_height(height);
        area.set_hexpand(width >= 200);
        let fraction = Rc::new(RefCell::new((0.0_f64, false)));
        connect_style_redraw(&area);
        let f = Rc::clone(&fraction);
        area.set_draw_func(move |_, cr, w, h| {
            let (val, warn) = *f.borrow();
            let pal = palette();
            rounded_rect(cr, 0.0, 0.0, w as f64, h as f64, (h as f64) * 0.45);
            cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, 0.14);
            let _ = cr.fill();
            let fw = ((w as f64) * val.clamp(0.0, 1.0)).max(0.0);
            if fw > 1.0 {
                rounded_rect(cr, 0.0, 0.0, fw, h as f64, (h as f64) * 0.45);
                let col = if warn { pal.rose } else { pal.fill };
                cr.set_source_rgba(col.r, col.g, col.b, 0.9);
                let _ = cr.fill();
            }
        });
        Self { area, fraction }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn set_fraction(&self, frac: f64, warn: bool) {
        *self.fraction.borrow_mut() = (frac.clamp(0.0, 1.0), warn);
        if self.area.is_mapped() {
            self.area.queue_draw();
        }
    }
}

// -- Legend swatch & FlowBox Legend --

pub fn legend_swatch(color_role: &'static str, dashed: bool) -> gtk4::DrawingArea {
    legend_swatch_pattern(color_role, if dashed { Some(&[4.0, 2.5]) } else { None })
}

pub fn legend_swatch_pattern(
    color_role: &'static str,
    pattern: Option<&'static [f64]>,
) -> gtk4::DrawingArea {
    legend_swatch_style(color_role, pattern, pattern.is_none())
}

/// Crisp Cairo legend swatch matching the plotted mark: solid filled square,
/// hollow dashed square (for "Available" / headroom), or exact line+dash sample.
pub fn legend_swatch_style(
    color_role: &'static str,
    pattern: Option<&'static [f64]>,
    filled: bool,
) -> gtk4::DrawingArea {
    let sw = gtk4::DrawingArea::new();
    let is_line = !filled && pattern.is_some();
    sw.set_content_width(if is_line { 18 } else { 10 });
    sw.set_content_height(10);
    sw.set_valign(gtk4::Align::Center);
    connect_style_redraw(&sw);
    sw.set_draw_func(move |_, cr, w, h| {
        let pal: &ChartPalette = palette();
        let col = pal.series(color_role);
        cr.set_source_rgba(col.r, col.g, col.b, col.a);
        if let Some(pat) = pattern {
            if filled {
                rounded_rect(cr, 0.0, 0.0, w as f64, h as f64, 3.0);
                let _ = cr.fill();
            } else if pat.is_empty() {
                cr.set_line_width(2.0);
                cr.set_line_cap(cairo::LineCap::Round);
                cr.move_to(1.0, (h as f64) * 0.5);
                cr.line_to((w as f64) - 1.0, (h as f64) * 0.5);
                let _ = cr.stroke();
            } else {
                cr.set_line_width(2.0);
                cr.set_dash(pat, 0.0);
                cr.move_to(0.0, (h as f64) * 0.5);
                cr.line_to(w as f64, (h as f64) * 0.5);
                let _ = cr.stroke();
                cr.set_dash(&[], 0.0);
            }
        } else if filled {
            rounded_rect(cr, 0.0, 0.0, w as f64, h as f64, 3.0);
            let _ = cr.fill();
        } else {
            rounded_rect(cr, 0.5, 0.5, (w as f64) - 1.0, (h as f64) - 1.0, 2.5);
            cr.set_line_width(1.2);
            cr.set_dash(&[2.5, 2.0], 0.0);
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
        }
    });
    sw
}

pub fn legend_widget(items: &[(&str, &'static str, Option<&'static [f64]>)]) -> gtk4::FlowBox {
    let fb = gtk4::FlowBox::new();
    fb.set_selection_mode(gtk4::SelectionMode::None);
    fb.set_column_spacing(14);
    fb.set_row_spacing(2);
    fb.set_max_children_per_line(items.len().max(1) as u32);
    fb.set_homogeneous(false);
    fb.set_valign(gtk4::Align::Center);
    fb.add_css_class("chart-legend");
    for &(text, role, pat) in items {
        let bx = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        bx.append(&legend_swatch_pattern(role, pat));
        let lbl = gtk4::Label::new(Some(text));
        lbl.set_xalign(0.0);
        lbl.set_wrap(true);
        lbl.set_wrap_mode(pango::WrapMode::WordChar);
        bx.append(&lbl);
        fb.insert(&bx, -1);
        if let Some(child) = bx.parent() {
            child.set_focusable(false);
        }
    }
    fb
}

#[derive(Clone)]
pub struct LiveLegend {
    pub flow: gtk4::FlowBox,
    values: Vec<gtk4::Label>,
}

impl LiveLegend {
    pub fn new(items: &[(&str, &'static str, Option<&'static [f64]>)]) -> Self {
        let flow = gtk4::FlowBox::new();
        flow.set_selection_mode(gtk4::SelectionMode::None);
        flow.set_column_spacing(16);
        flow.set_row_spacing(4);
        flow.set_max_children_per_line(items.len().max(1) as u32);
        flow.set_homogeneous(false);
        flow.set_valign(gtk4::Align::Center);
        flow.add_css_class("chart-legend");
        let mut values = Vec::with_capacity(items.len());
        for &(text, role, pat) in items {
            let bx = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            bx.append(&legend_swatch_pattern(role, pat));
            let lbl = gtk4::Label::new(Some(text));
            lbl.set_xalign(0.0);
            let val = gtk4::Label::new(Some("–"));
            val.add_css_class("numeric");
            val.set_xalign(0.0);
            bx.append(&lbl);
            bx.append(&val);
            flow.insert(&bx, -1);
            if let Some(child) = bx.parent() {
                child.set_focusable(false);
            }
            values.push(val);
        }
        Self { flow, values }
    }

    pub fn set_values(&self, vals: &[&str]) {
        for (lbl, &txt) in self.values.iter().zip(vals.iter()) {
            if lbl.text() != txt {
                lbl.set_text(txt);
            }
        }
    }
}

pub(crate) fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let rad = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let pi = std::f64::consts::PI;
    cr.new_sub_path();
    cr.arc(x + w - rad, y + rad, rad, -pi * 0.5, 0.0);
    cr.arc(x + w - rad, y + h - rad, rad, 0.0, pi * 0.5);
    cr.arc(x + rad, y + h - rad, rad, pi * 0.5, pi);
    cr.arc(x + rad, y + rad, rad, pi, pi * 1.5);
    cr.close_path();
}

// -- MemoryAllocationRack (full-width Bordeaux -> Brass segmented allocation bar + micro-scale) --

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemoryRackSample {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub cache_bytes: u64,
    pub available_bytes: u64,
    pub swap_used_bytes: u64,
    pub swap_total_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemoryRackSegments {
    pub active_frac: f64,
    pub cache_frac: f64,
    pub swap_frac: f64,
    pub free_frac: f64,
    pub active_pct: f64,
    pub cache_pct: f64,
    pub avail_pct: f64,
}

pub fn compute_memory_rack_segments(s: MemoryRackSample) -> Option<MemoryRackSegments> {
    if s.total_bytes == 0 {
        return None;
    }
    let active_b = s.used_bytes.min(s.total_bytes);
    let headroom_b = s.total_bytes.saturating_sub(active_b);
    let cache_b = s.cache_bytes.min(headroom_b);
    let free_b = headroom_b.saturating_sub(cache_b);
    let swap_b = if s.swap_total_bytes > 0 {
        s.swap_used_bytes
    } else {
        0
    };
    let denom = (s.total_bytes as f64) + (swap_b as f64);
    let total_f = s.total_bytes as f64;
    let avail_b = s.available_bytes.min(s.total_bytes);
    Some(MemoryRackSegments {
        active_frac: (active_b as f64) / denom,
        cache_frac: (cache_b as f64) / denom,
        swap_frac: (swap_b as f64) / denom,
        free_frac: (free_b as f64) / denom,
        active_pct: (active_b as f64) / total_f * 100.0,
        cache_pct: (cache_b as f64) / total_f * 100.0,
        avail_pct: (avail_b as f64) / total_f * 100.0,
    })
}

#[derive(Clone)]
pub struct MemoryAllocationRack {
    area: gtk4::DrawingArea,
    sample: Rc<RefCell<MemoryRackSample>>,
}

impl MemoryAllocationRack {
    pub fn new(height: i32) -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(140);
        area.set_content_height(height.clamp(34, 46));
        area.set_hexpand(true);
        area.set_vexpand(false);
        area.add_css_class("mem-rack");
        area.set_accessible_role(gtk4::AccessibleRole::Img);

        let sample = Rc::new(RefCell::new(MemoryRackSample::default()));
        connect_style_redraw(&area);
        let st = Rc::clone(&sample);
        area.set_draw_func(move |_, cr, w, h| {
            draw_memory_rack(cr, w as f64, h as f64, *st.borrow());
        });
        Self { area, sample }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn set_sample(&self, next: MemoryRackSample) {
        let changed = {
            let mut cur = self.sample.borrow_mut();
            if *cur == next {
                false
            } else {
                *cur = next;
                true
            }
        };
        if changed {
            if let Some(segs) = compute_memory_rack_segments(next) {
                const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
                let cache_gib = (next.cache_bytes as f64) / GIB;
                let swap_gib = if next.swap_total_bytes > 0 {
                    (next.swap_used_bytes as f64) / GIB
                } else {
                    0.0
                };
                let label = if next.swap_total_bytes > 0 && next.swap_used_bytes > 0 {
                    format!(
                        "Memory allocation: {:.0}% active, {:.1} GiB cache, {:.1} GiB swap, {:.0}% available",
                        segs.active_pct, cache_gib, swap_gib, segs.avail_pct
                    )
                } else {
                    format!(
                        "Memory allocation: {:.0}% active, {:.1} GiB cache, {:.0}% available",
                        segs.active_pct, cache_gib, segs.avail_pct
                    )
                };
                self.area
                    .update_property(&[gtk4::accessible::Property::Label(&label)]);
            }
            if self.area.is_mapped() {
                self.area.queue_draw();
            }
        }
    }
}

fn draw_memory_rack(cr: &cairo::Context, w: f64, h: f64, sample: MemoryRackSample) {
    let pal = palette();
    let dark = is_dark();
    if w < 24.0 || h < 20.0 {
        return;
    }

    let x0 = 1.0_f64;
    let bar_w = (w - 2.0).max(8.0);
    let bar_y = 4.0_f64;
    let bar_h = 12.0_f64;
    let rad = 3.5_f64;

    // Recessed full track trough
    rounded_rect(cr, x0, bar_y, bar_w, bar_h, rad);
    cr.set_source_rgba(
        pal.grid.r,
        pal.grid.g,
        pal.grid.b,
        if dark { 0.06 } else { 0.05 },
    );
    let _ = cr.fill_preserve();
    cr.set_source_rgba(
        pal.grid.r,
        pal.grid.g,
        pal.grid.b,
        if dark { 0.14 } else { 0.16 },
    );
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    let Some(segs) = compute_memory_rack_segments(sample) else {
        let lay = new_layout(cr);
        lay.set_font_description(Some(&mono_font_desc(7.5, false)));
        draw_text_aligned(
            cr,
            &lay,
            "Reading memory…",
            x0,
            bar_y + bar_h + 6.0,
            pal.dim,
            "left",
            "top",
        );
        return;
    };

    // Partition bar width across non-zero segments with crisp 2px gaps
    let raw = [
        segs.active_frac,
        segs.cache_frac,
        segs.swap_frac,
        segs.free_frac,
    ];
    let present: Vec<usize> = (0..4).filter(|&i| raw[i] > 1e-6).collect();
    let gap = 2.0_f64;
    let total_gaps = gap * (present.len().saturating_sub(1) as f64);
    let avail_w = (bar_w - total_gaps).max(0.0);
    let mut widths = [0.0_f64; 4];
    for &i in &present {
        widths[i] = raw[i] * avail_w;
    }
    // Guarantee non-zero segments remain visible (e.g. 0.1 GiB swap) by borrowing from the largest.
    let min_seg = 4.0_f64;
    if avail_w > min_seg * (present.len() as f64) {
        let mut deficit = 0.0_f64;
        for &i in &present {
            if widths[i] < min_seg {
                deficit += min_seg - widths[i];
                widths[i] = min_seg;
            }
        }
        if deficit > 0.0 {
            if let Some(&largest) = present.iter().max_by(|&&a, &&b| {
                widths[a]
                    .partial_cmp(&widths[b])
                    .unwrap_or(std::cmp::Ordering::Equal)
            }) {
                widths[largest] = (widths[largest] - deficit).max(min_seg);
            }
        }
    }

    let swap_col = if dark {
        pal.line.with_alpha(0.88)
    } else {
        pal.rose.with_alpha(0.88)
    };
    let mut cur_x = x0;
    for &i in &present {
        let sw = widths[i];
        if sw <= 0.5 {
            continue;
        }
        match i {
            0 => {
                // Active: solid Bordeaux + subtle top sheen
                rounded_rect(cr, cur_x, bar_y, sw, bar_h, rad);
                cr.set_source_rgba(pal.fill.r, pal.fill.g, pal.fill.b, 0.96);
                let _ = cr.fill();
                let sheen_a = if dark { 0.16 } else { 0.28 };
                cr.set_source_rgba(1.0, 1.0, 1.0, sheen_a);
                cr.set_line_width(0.8);
                cr.move_to(cur_x + 2.0, bar_y + 0.9);
                cr.line_to((cur_x + sw - 2.0).max(cur_x + 2.0), bar_y + 0.9);
                let _ = cr.stroke();
            }
            1 => {
                // Cache: Antique Brass
                rounded_rect(cr, cur_x, bar_y, sw, bar_h, rad);
                cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 0.86);
                let _ = cr.fill();
            }
            2 => {
                // Swap: Warm Rose-Copper
                rounded_rect(cr, cur_x, bar_y, sw, bar_h, rad);
                cr.set_source_rgba(swap_col.r, swap_col.g, swap_col.b, swap_col.a);
                let _ = cr.fill();
            }
            _ => {
                // Available headroom: hollow recessed dashed bay
                rounded_rect(
                    cr,
                    cur_x + 0.5,
                    bar_y + 0.5,
                    (sw - 1.0).max(1.0),
                    bar_h - 1.0,
                    rad,
                );
                cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, 0.32);
                cr.set_line_width(1.0);
                cr.set_dash(&[3.0, 2.5], 0.0);
                let _ = cr.stroke();
                cr.set_dash(&[], 0.0);
            }
        }
        cur_x += sw + gap;
    }

    // Subtle 3px ruler tick marks at 25 / 50 / 75% under the bar
    cr.set_source_rgba(
        pal.grid.r,
        pal.grid.g,
        pal.grid.b,
        if dark { 0.22 } else { 0.24 },
    );
    cr.set_line_width(1.0);
    for frac in [0.25_f64, 0.50, 0.75] {
        let tx = (x0 + frac * bar_w).round() + 0.5;
        cr.move_to(tx, bar_y + bar_h + 1.0);
        cr.line_to(tx, bar_y + bar_h + 4.0);
        let _ = cr.stroke();
    }

    // Geist Mono micro-scale legend band
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let cache_gib = (sample.cache_bytes as f64) / GIB;
    let swap_gib = if sample.swap_total_bytes > 0 {
        (sample.swap_used_bytes as f64) / GIB
    } else {
        0.0
    };
    let show_swap = sample.swap_total_bytes > 0 && sample.swap_used_bytes > 0;

    let lay = new_layout(cr);
    lay.set_font_description(Some(&mono_font_desc(7.5, false)));

    let text_y = (bar_y + bar_h + 7.0).min((h - 12.0).max(bar_y + bar_h + 4.0));
    let text_col = pal.dim.with_alpha(if dark { 0.80 } else { 0.92 });
    let sw_sz = 5.0_f64;
    let item_gap = 8.0_f64;
    let swatch_gap = 4.0_f64;

    let measure_item = |lay: &pango::Layout, txt: &str| -> f64 {
        lay.set_text(txt);
        sw_sz + swatch_gap + (lay.pixel_size().0 as f64)
    };

    let act_txt = format!("Act {:.0}%", segs.active_pct);
    let cache_full = format!("Cache {cache_gib:.1}G");
    let cache_short = format!("Cch {cache_gib:.1}G");
    let swap_txt = format!("Swap {swap_gib:.1}G");
    let avail_txt = format!("Avail {:.0}%", segs.avail_pct);

    let act_w = measure_item(&lay, &act_txt);
    let avail_w_px = measure_item(&lay, &avail_txt);
    let swap_w = measure_item(&lay, &swap_txt);
    let cache_full_w = measure_item(&lay, &cache_full);
    let cache_short_w = measure_item(&lay, &cache_short);

    let can_fit_swap = show_swap
        && w >= 265.0
        && act_w + item_gap + cache_full_w + item_gap + swap_w + 10.0 + avail_w_px <= bar_w;
    let use_full_cache =
        can_fit_swap || act_w + item_gap + cache_full_w + 10.0 + avail_w_px <= bar_w;
    let cache_txt = if use_full_cache {
        cache_full.as_str()
    } else {
        cache_short.as_str()
    };
    let cache_w = if use_full_cache {
        cache_full_w
    } else {
        cache_short_w
    };
    let show_cache = act_w + item_gap + cache_w + 10.0 + avail_w_px <= bar_w;

    let draw_item = |x: f64, txt: &str, col: Rgba, hollow: bool| {
        lay.set_text(txt);
        let (_, lh) = lay.pixel_size();
        let sy = text_y + ((lh as f64) - sw_sz) * 0.5;
        if hollow {
            rounded_rect(cr, x + 0.5, sy + 0.5, sw_sz - 1.0, sw_sz - 1.0, 1.2);
            cr.set_source_rgba(col.r, col.g, col.b, 0.72);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        } else {
            rounded_rect(cr, x, sy, sw_sz, sw_sz, 1.2);
            cr.set_source_rgba(col.r, col.g, col.b, col.a);
            let _ = cr.fill();
        }
        cr.set_source_rgba(text_col.r, text_col.g, text_col.b, text_col.a);
        cr.move_to((x + sw_sz + swatch_gap).round(), text_y.round());
        pangocairo::functions::show_layout(cr, &lay);
    };

    let mut lx = x0;
    draw_item(lx, &act_txt, pal.fill, false);
    lx += act_w + item_gap;
    if show_cache {
        draw_item(lx, cache_txt, pal.gold, false);
        lx += cache_w + item_gap;
    }
    if can_fit_swap {
        draw_item(lx, &swap_txt, swap_col, false);
    }

    let rx = (x0 + bar_w - avail_w_px).max(x0);
    draw_item(rx, &avail_txt, pal.dim, true);
}

// -- MemoryCompositionBar (non-overlapping 6-segment Linux /proc/meminfo bar) --

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemoryComposition {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub apps_bytes: u64,
    pub shmem_bytes: u64,
    pub kernel_wired_bytes: u64,
    pub compressed_bytes: u64,
    pub cache_bytes: u64,
    pub free_bytes: u64,
}

/// Partition Linux memory into 6 non-overlapping buckets summing strictly to `total_bytes`,
/// avoiding `Shmem` / `Dirty` double-counting inside `Cached`.
pub fn compute_memory_composition(
    m: &asusius_sys::sampler::MemSample,
) -> Option<MemoryComposition> {
    if m.total_bytes == 0 {
        return None;
    }
    let total = m.total_bytes;
    let avail = m.available_bytes.min(total);
    let used = total.saturating_sub(avail);

    let raw_apps = if m.anon_bytes > 0 {
        m.anon_bytes
    } else {
        m.active_anon_bytes
    };
    let apps = raw_apps.min(used);
    let rem_u1 = used.saturating_sub(apps);

    let shmem = m.shmem_bytes.min(rem_u1);
    let rem_u2 = rem_u1.saturating_sub(shmem);

    let zram_mem: u64 = m.zram_devices.iter().map(|d| d.mem_used_total).sum();
    let zswap_mem = m.zswap_pool_bytes.unwrap_or(0);
    let compressed = zram_mem.saturating_add(zswap_mem).min(rem_u2);
    let kernel_wired = rem_u2.saturating_sub(compressed);

    // Reclaimable cache = clean file cache + buffers + SReclaimable + dirty + writeback (excluding Shmem).
    let clean_file = m
        .cached_bytes
        .saturating_sub(m.shmem_bytes)
        .saturating_sub(m.dirty_bytes)
        .saturating_sub(m.writeback_bytes);
    let raw_cache = clean_file
        .saturating_add(m.dirty_bytes)
        .saturating_add(m.writeback_bytes)
        .saturating_add(m.buffers_bytes)
        .saturating_add(m.sreclaimable_bytes);
    let cache = raw_cache.min(avail);
    let free = avail.saturating_sub(cache);

    Some(MemoryComposition {
        total_bytes: total,
        used_bytes: used,
        apps_bytes: apps,
        shmem_bytes: shmem,
        kernel_wired_bytes: kernel_wired,
        compressed_bytes: compressed,
        cache_bytes: cache,
        free_bytes: free,
    })
}

/// Classify Linux PSI `/proc/pressure/memory` `avg10` percentages into semantic UI pills.
pub fn classify_psi_pressure(
    some_avg10: Option<f64>,
    full_avg10: Option<f64>,
) -> (&'static str, &'static str) {
    match (some_avg10, full_avg10) {
        (None, None) => ("Unavailable", "dim"),
        (s, f) => {
            let sv = s.unwrap_or(0.0);
            let fv = f.unwrap_or(0.0);
            if sv >= 25.0 || fv >= 10.0 {
                ("Thrashing", "err")
            } else if sv >= 5.0 || fv >= 1.0 {
                ("Elevated", "warn")
            } else {
                ("Healthy", "ok")
            }
        }
    }
}

#[derive(Clone)]
pub struct MemoryCompositionBar {
    area: gtk4::DrawingArea,
    comp: Rc<RefCell<Option<MemoryComposition>>>,
}

impl MemoryCompositionBar {
    pub fn new(height: i32) -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(220);
        area.set_content_height(height.clamp(46, 68));
        area.set_hexpand(true);
        area.set_vexpand(false);
        area.set_focus_on_click(false);
        area.add_css_class("mem-comp-bar");
        area.set_accessible_role(gtk4::AccessibleRole::Img);

        let comp = Rc::new(RefCell::new(None::<MemoryComposition>));
        let hover_idx = Rc::new(RefCell::new(None::<usize>));
        let seg_rects = Rc::new(RefCell::new(Vec::<(f64, f64, usize)>::new()));
        connect_style_redraw(&area);
        let st = Rc::clone(&comp);
        let hv = Rc::clone(&hover_idx);
        let sr = Rc::clone(&seg_rects);
        area.set_draw_func(move |_, cr, w, h| {
            draw_memory_composition_bar(
                cr,
                w as f64,
                h as f64,
                *st.borrow(),
                *hv.borrow(),
                &mut sr.borrow_mut(),
            );
        });

        let motion = gtk4::EventControllerMotion::new();
        {
            let hv_m = Rc::clone(&hover_idx);
            let sr_m = Rc::clone(&seg_rects);
            let aw = area.downgrade();
            motion.connect_motion(move |_, x, y| {
                let next = if (2.0..=26.0).contains(&y) {
                    sr_m.borrow()
                        .iter()
                        .find(|(x0, x1, _)| x >= *x0 && x <= *x1)
                        .map(|&(_, _, idx)| idx)
                } else {
                    None
                };
                let changed = {
                    let mut cur = hv_m.borrow_mut();
                    if *cur != next {
                        *cur = next;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    if let Some(a) = aw.upgrade() {
                        a.queue_draw();
                    }
                }
            });
        }
        {
            let hv_l = Rc::clone(&hover_idx);
            let aw = area.downgrade();
            motion.connect_leave(move |_| {
                if hv_l.borrow_mut().take().is_some() {
                    if let Some(a) = aw.upgrade() {
                        a.queue_draw();
                    }
                }
            });
        }
        area.add_controller(motion);

        Self { area, comp }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn set_sample(&self, next: Option<MemoryComposition>) {
        let changed = {
            let mut cur = self.comp.borrow_mut();
            if *cur == next {
                false
            } else {
                *cur = next;
                true
            }
        };
        if changed {
            if let Some(c) = next {
                const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
                let lbl = format!(
                    "Memory composition: Apps {:.1} GiB, Shared {:.1} GiB, Kernel {:.1} GiB, Cache {:.1} GiB, Free {:.1} GiB",
                    c.apps_bytes as f64 / GIB,
                    c.shmem_bytes as f64 / GIB,
                    c.kernel_wired_bytes as f64 / GIB,
                    c.cache_bytes as f64 / GIB,
                    c.free_bytes as f64 / GIB,
                );
                self.area
                    .update_property(&[gtk4::accessible::Property::Label(&lbl)]);
            }
            if self.area.is_mapped() {
                self.area.queue_draw();
            }
        }
    }
}

fn draw_memory_composition_bar(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    comp: Option<MemoryComposition>,
    hover_idx: Option<usize>,
    seg_rects: &mut Vec<(f64, f64, usize)>,
) {
    seg_rects.clear();
    let pal = palette();
    let dark = is_dark();
    if w < 40.0 || h < 30.0 {
        return;
    }

    let x0 = 1.0_f64;
    let bar_w = (w - 2.0).max(16.0);
    let bar_y = 6.0_f64;
    let bar_h = 16.0_f64;
    let rad = 4.0_f64;

    rounded_rect(cr, x0, bar_y, bar_w, bar_h, rad);
    cr.set_source_rgba(
        pal.grid.r,
        pal.grid.g,
        pal.grid.b,
        if dark { 0.06 } else { 0.05 },
    );
    let _ = cr.fill_preserve();
    cr.set_source_rgba(
        pal.grid.r,
        pal.grid.g,
        pal.grid.b,
        if dark { 0.14 } else { 0.16 },
    );
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    let Some(c) = comp else {
        let lay = new_layout(cr);
        lay.set_font_description(Some(&mono_font_desc(7.5, false)));
        draw_text_aligned(
            cr,
            &lay,
            "Reading memory composition…",
            x0,
            bar_y + bar_h + 10.0,
            pal.dim,
            "left",
            "top",
        );
        return;
    };

    let tot = (c.total_bytes.max(1)) as f64;
    let seg_specs: [(&str, u64, Rgba, bool); 6] = [
        ("Apps", c.apps_bytes, pal.fill, false),
        ("Shared", c.shmem_bytes, pal.teal, false),
        ("Kernel", c.kernel_wired_bytes, pal.mauve, false),
        ("Zram", c.compressed_bytes, pal.rose, false),
        ("Cache", c.cache_bytes, pal.gold, false),
        ("Free", c.free_bytes, pal.dim, true),
    ];

    let present: Vec<usize> = seg_specs
        .iter()
        .enumerate()
        .filter(|&(_, s)| s.1 > 0)
        .map(|(i, _)| i)
        .collect();
    let gap = 2.0_f64;
    let total_gaps = gap * (present.len().saturating_sub(1) as f64);
    let avail_w = (bar_w - total_gaps).max(0.0);
    let mut widths = [0.0_f64; 6];
    for &i in &present {
        widths[i] = (seg_specs[i].1 as f64 / tot) * avail_w;
    }
    let min_seg = 4.0_f64;
    if avail_w > min_seg * (present.len() as f64) {
        let mut deficit = 0.0_f64;
        for &i in &present {
            if widths[i] < min_seg {
                deficit += min_seg - widths[i];
                widths[i] = min_seg;
            }
        }
        if deficit > 0.0 {
            if let Some(&largest) = present
                .iter()
                .max_by(|&&a, &&b| widths[a].total_cmp(&widths[b]))
            {
                widths[largest] = (widths[largest] - deficit).max(min_seg);
            }
        }
    }

    let mut cur_x = x0;
    let mut split_x: Option<f64> = None;
    for &i in &present {
        let sw = widths[i];
        if sw <= 0.5 {
            continue;
        }
        seg_rects.push((cur_x, cur_x + sw, i));
        let is_hovered = hover_idx == Some(i);
        let dim_mul = if hover_idx.is_some() && !is_hovered {
            0.55
        } else {
            1.0
        };
        let (_, _, col, hollow) = seg_specs[i];
        if hollow {
            rounded_rect(
                cr,
                cur_x + 0.5,
                bar_y + 0.5,
                (sw - 1.0).max(1.0),
                bar_h - 1.0,
                rad,
            );
            cr.set_source_rgba(
                col.r,
                col.g,
                col.b,
                if is_hovered { 0.80 } else { 0.36 * dim_mul },
            );
            cr.set_line_width(if is_hovered { 1.4 } else { 1.0 });
            cr.set_dash(&[3.0, 2.5], 0.0);
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
        } else {
            rounded_rect(cr, cur_x, bar_y, sw, bar_h, rad);
            cr.set_source_rgba(col.r, col.g, col.b, 0.92 * dim_mul);
            let _ = cr.fill();
            if is_hovered {
                rounded_rect(
                    cr,
                    cur_x + 0.5,
                    bar_y + 0.5,
                    (sw - 1.0).max(1.0),
                    bar_h - 1.0,
                    rad,
                );
                cr.set_source_rgba(pal.fg.r, pal.fg.g, pal.fg.b, 0.65);
                cr.set_line_width(1.2);
                let _ = cr.stroke();
            }
        }
        if i <= 3 {
            split_x = Some(cur_x + sw + gap * 0.5);
        }
        cur_x += sw + gap;
    }

    // Crisp vertical brass divider separating In use | Available
    if let Some(sx) = split_x {
        let lx = sx.round() + 0.5;
        cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 0.95);
        cr.set_line_width(1.5);
        cr.move_to(lx, bar_y - 3.0);
        cr.line_to(lx, bar_y + bar_h + 3.0);
        let _ = cr.stroke();
    }

    // Responsive Geist Mono micro-legend row underneath (or inline hover detail pill)
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let lay = new_layout(cr);
    lay.set_font_description(Some(&mono_font_desc(7.5, false)));
    let text_col = pal.dim.with_alpha(if dark { 0.84 } else { 0.94 });
    let text_y = (bar_y + bar_h + 9.0).min((h - 14.0).max(bar_y + bar_h + 5.0));
    let sw_sz = 6.0_f64;

    if let Some(hi) = hover_idx.filter(|&i| i < seg_specs.len()) {
        let (name, bytes, col, hollow) = seg_specs[hi];
        let gib = bytes as f64 / GIB;
        let pct = (bytes as f64 / tot) * 100.0;
        let size_txt = if gib >= 0.1 || bytes == 0 {
            format!("{gib:.2} GiB")
        } else {
            format!("{:.0} MiB", bytes as f64 / (1024.0 * 1024.0))
        };
        let detail = format!("{name} · {size_txt} ({pct:.1}%)");
        lay.set_text(&detail);
        let (tw, th) = lay.pixel_size();
        let pill_w = (sw_sz + 6.0 + f64::from(tw) + 12.0).min((w - 2.0).max(20.0));
        let pill_h = (f64::from(th) + 4.0).max(14.0);
        let anchor_x = seg_rects
            .iter()
            .find(|(_, _, idx)| *idx == hi)
            .map(|(xa, xb, _)| (xa + xb) * 0.5)
            .unwrap_or(x0);
        let px = (anchor_x - pill_w * 0.5).clamp(x0, (w - pill_w - 1.0).max(x0));
        let py = (text_y - 2.0).min((h - pill_h).max(bar_y + bar_h + 2.0));
        rounded_rect(cr, px, py, pill_w, pill_h, 4.0);
        cr.set_source_rgba(
            pal.grid.r,
            pal.grid.g,
            pal.grid.b,
            if dark { 0.22 } else { 0.12 },
        );
        let _ = cr.fill();
        let sy = py + (pill_h - sw_sz) * 0.5;
        if hollow {
            rounded_rect(cr, px + 6.0 + 0.5, sy + 0.5, sw_sz - 1.0, sw_sz - 1.0, 1.5);
            cr.set_source_rgba(col.r, col.g, col.b, 0.85);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        } else {
            rounded_rect(cr, px + 6.0, sy, sw_sz, sw_sz, 1.5);
            cr.set_source_rgba(col.r, col.g, col.b, col.a);
            let _ = cr.fill();
        }
        cr.set_source_rgba(pal.fg.r, pal.fg.g, pal.fg.b, 0.96);
        cr.move_to((px + 6.0 + sw_sz + 5.0).round(), (py + 2.0).round());
        pangocairo::functions::show_layout(cr, &lay);
        return;
    }

    let mut lx = x0;
    for &(name, bytes, col, hollow) in &seg_specs {
        if bytes == 0 && name == "Zram" {
            continue;
        }
        let gib = bytes as f64 / GIB;
        let txt = if gib >= 0.1 || bytes == 0 {
            format!("{name} {gib:.1}G")
        } else {
            format!("{name} {:.0}M", bytes as f64 / (1024.0 * 1024.0))
        };
        lay.set_text(&txt);
        let (tw, th) = lay.pixel_size();
        let item_w = sw_sz + 4.0 + f64::from(tw);
        if lx + item_w > w - 2.0 {
            break;
        }
        let sy = text_y + (f64::from(th) - sw_sz) * 0.5;
        if hollow {
            rounded_rect(cr, lx + 0.5, sy + 0.5, sw_sz - 1.0, sw_sz - 1.0, 1.5);
            cr.set_source_rgba(col.r, col.g, col.b, 0.72);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        } else {
            rounded_rect(cr, lx, sy, sw_sz, sw_sz, 1.5);
            cr.set_source_rgba(col.r, col.g, col.b, col.a);
            let _ = cr.fill();
        }
        cr.set_source_rgba(text_col.r, text_col.g, text_col.b, text_col.a);
        cr.move_to((lx + sw_sz + 4.0).round(), text_y.round());
        pangocairo::functions::show_layout(cr, &lay);
        lx += item_w + 12.0;
    }
}

fn stacked_baseline_value(prev_y: &[f64], idx: usize) -> f64 {
    prev_y
        .get(idx)
        .copied()
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_composition_sums_strictly_to_total_without_double_counting_shmem() {
        assert!(compute_memory_composition(&asusius_sys::sampler::MemSample::default()).is_none());
        let gib = 1024_u64 * 1024 * 1024;
        let m = asusius_sys::sampler::MemSample {
            total_bytes: 16 * gib,
            available_bytes: 5 * gib,
            used_bytes: 11 * gib,
            anon_bytes: 8 * gib,
            shmem_bytes: gib,
            cached_bytes: 5 * gib, // includes 1 GiB shmem + 0.5 GiB dirty
            dirty_bytes: gib / 2,
            buffers_bytes: gib / 2,
            sreclaimable_bytes: gib / 2,
            ..Default::default()
        };
        let c = compute_memory_composition(&m).unwrap();
        let sum = c.apps_bytes
            + c.shmem_bytes
            + c.kernel_wired_bytes
            + c.compressed_bytes
            + c.cache_bytes
            + c.free_bytes;
        assert_eq!(sum, m.total_bytes);
        assert_eq!(
            c.apps_bytes + c.shmem_bytes + c.kernel_wired_bytes + c.compressed_bytes,
            c.used_bytes
        );
        assert_eq!(c.cache_bytes + c.free_bytes, 5 * gib);
    }

    #[test]
    fn psi_pressure_classification_matches_kernel_and_lmkd_bands() {
        assert_eq!(classify_psi_pressure(None, None), ("Unavailable", "dim"));
        assert_eq!(
            classify_psi_pressure(Some(0.2), Some(0.0)),
            ("Healthy", "ok")
        );
        assert_eq!(
            classify_psi_pressure(Some(7.0), Some(0.2)),
            ("Elevated", "warn")
        );
        assert_eq!(
            classify_psi_pressure(Some(2.0), Some(1.5)),
            ("Elevated", "warn")
        );
        assert_eq!(
            classify_psi_pressure(Some(30.0), Some(2.0)),
            ("Thrashing", "err")
        );
        assert_eq!(
            classify_psi_pressure(Some(10.0), Some(12.0)),
            ("Thrashing", "err")
        );
    }

    #[test]
    fn stacked_baseline_falls_back_safely_when_previous_series_is_shorter() {
        let short_prev = [12.0, f64::NAN, 8.5];
        // Within bounds and finite
        assert_eq!(stacked_baseline_value(&short_prev, 0), 12.0);
        assert_eq!(stacked_baseline_value(&short_prev, 2), 8.5);
        // Non-finite value falls back to 0.0
        assert_eq!(stacked_baseline_value(&short_prev, 1), 0.0);
        // Out of bounds (both partial overlap a < len < b and completely past len <= a)
        assert_eq!(stacked_baseline_value(&short_prev, 3), 0.0);
        assert_eq!(stacked_baseline_value(&short_prev, 10), 0.0);
        assert_eq!(stacked_baseline_value(&[], 4), 0.0);
    }

    #[test]
    fn sparkline_effective_t0_stretches_warmup_and_rolls_after_window() {
        assert!((sparkline_effective_t0(10.0, 15.0, 60.0) - 10.0).abs() < 1e-9);
        assert!((sparkline_effective_t0(10.0, 70.0, 60.0) - 10.0).abs() < 1e-9);
        assert!((sparkline_effective_t0(10.0, 90.0, 60.0) - 30.0).abs() < 1e-9);
        assert!((sparkline_effective_t0(10.0, 10.0, 60.0) - (-50.0)).abs() < 1e-9);
        assert!((sparkline_effective_t0(f64::NAN, 100.0, 60.0) - 40.0).abs() < 1e-9);
    }

    #[test]
    fn memory_rack_segments_sum_to_one_and_clamp_properly() {
        assert!(compute_memory_rack_segments(MemoryRackSample::default()).is_none());

        let gib = 1024_u64 * 1024 * 1024;
        let typical = compute_memory_rack_segments(MemoryRackSample {
            total_bytes: 16 * gib,
            used_bytes: 8 * gib,
            cache_bytes: 4 * gib,
            available_bytes: 8 * gib,
            swap_used_bytes: 2 * gib,
            swap_total_bytes: 8 * gib,
        })
        .unwrap();
        let sum = typical.active_frac + typical.cache_frac + typical.swap_frac + typical.free_frac;
        assert!((sum - 1.0).abs() < 1e-9, "sum={sum}");
        assert!((typical.active_pct - 50.0).abs() < 1e-9);
        assert!((typical.avail_pct - 50.0).abs() < 1e-9);
        assert!(typical.swap_frac > 0.0);

        let no_swap_dev = compute_memory_rack_segments(MemoryRackSample {
            total_bytes: 16 * gib,
            used_bytes: 10 * gib,
            cache_bytes: 12 * gib,
            available_bytes: 6 * gib,
            swap_used_bytes: gib,
            swap_total_bytes: 0,
        })
        .unwrap();
        assert_eq!(no_swap_dev.swap_frac, 0.0);
        assert_eq!(no_swap_dev.free_frac, 0.0);
        let sum2 = no_swap_dev.active_frac + no_swap_dev.cache_frac + no_swap_dev.free_frac;
        assert!((sum2 - 1.0).abs() < 1e-9);
        assert!((no_swap_dev.cache_pct - 37.5).abs() < 1e-9);
    }

    #[test]
    fn sleeping_rail_layout_keeps_labels_inside_bounds() {
        for (h, lh) in [(44.0_f64, 12.0_f64), (44.0, 15.0), (40.0, 12.0)] {
            let (cap_y, rail_y, tick_label_y) = sleeping_rail_layout_y(h, lh);
            assert!(
                tick_label_y + lh <= h - 1.5,
                "tick clipped: h={h} lh={lh} tick_label_y={tick_label_y}"
            );
            assert!(
                rail_y + 2.0 <= tick_label_y,
                "rail touches tick: h={h} lh={lh} rail_y={rail_y} tick_label_y={tick_label_y}"
            );
            assert!(
                cap_y >= 1.0,
                "caption clipped top: h={h} lh={lh} cap_y={cap_y}"
            );
            assert!(
                cap_y + lh <= rail_y - 1.5,
                "caption touches rail: h={h} lh={lh} cap_y={cap_y} rail_y={rail_y}"
            );
        }
    }

    #[test]
    fn sleeping_rail_ticks_match_utilization_or_thermal_axis() {
        let pct_wide: Vec<&str> = sleeping_rail_ticks(Some((0.0, 100.0)), false, true)
            .iter()
            .map(|(_, l)| *l)
            .collect();
        assert_eq!(pct_wide, vec!["0%", "25%", "50%", "75%", "100%"]);

        let pct_narrow: Vec<&str> = sleeping_rail_ticks(Some((0.0, 100.0)), true, false)
            .iter()
            .map(|(_, l)| *l)
            .collect();
        assert_eq!(pct_narrow, vec!["0%", "50%", "100%"]);

        let c_wide: Vec<&str> = sleeping_rail_ticks(Some((20.0, 100.0)), false, true)
            .iter()
            .map(|(_, l)| *l)
            .collect();
        assert_eq!(c_wide, vec!["20°", "40°", "60°", "80°", "100°"]);

        let f_wide: Vec<&str> = sleeping_rail_ticks(Some((20.0, 100.0)), true, true)
            .iter()
            .map(|(_, l)| *l)
            .collect();
        assert_eq!(f_wide, vec!["70°", "105°", "140°", "175°", "210°"]);
    }

    #[test]
    fn core_grid_pairs_8p16t_and_8e8t_without_dropping_threads() {
        let mut infos = Vec::new();
        for i in 0..16u32 {
            infos.push(CoreGridInfo {
                cpu_idx: i,
                kind: Some("P".into()),
                core_id: Some(i / 2),
                thread: i % 2,
                pct: 30.0 + (i as f64),
                mhz: Some(4200.0),
                temp_c: Some(60.0 + (i / 2) as f64),
                ring: SeriesRing::new(120),
            });
        }
        for i in 16..24u32 {
            infos.push(CoreGridInfo {
                cpu_idx: i,
                kind: Some("E".into()),
                core_id: Some(8 + (i - 16)),
                thread: 0,
                pct: 10.0 + (i as f64),
                mhz: Some(2800.0),
                temp_c: Some(50.0),
                ring: SeriesRing::new(120),
            });
        }
        let (p_phys, e_phys) = build_core_clusters(&infos, CoreGridMode::Physical);
        assert_eq!(p_phys.len(), 8);
        assert_eq!(e_phys.len(), 8);
        assert_eq!(p_phys[0].label, "P0");
        assert_eq!(p_phys[0].thread_pcts.len(), 2);
        assert_eq!(e_phys[0].label, "E0");

        let (p_log, e_log) = build_core_clusters(&infos, CoreGridMode::Logical);
        assert_eq!(p_log.len(), 16);
        assert_eq!(e_log.len(), 8);
    }
}
