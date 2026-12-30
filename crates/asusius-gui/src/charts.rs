// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Custom Cairo `DrawingArea` telemetry widgets: `Chart`, `CoreGrid`, `Meter`,
//! `legend_swatch`, and `legend_widget` matching `f532e93:charts.py`.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use gtk4::cairo;
use gtk4::glib;
use gtk4::pango;
use gtk4::prelude::*;

use crate::chartmath::{axis_span, bezier_controls, segments, window_points, SeriesRing};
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
        }
    }
}

#[allow(clippy::type_complexity)]
struct ChartState {
    cfg: ChartConfig,
    tier: ChartTier,
    empty_state: ChartEmptyState,
    series: Vec<ChartSeriesSpec>,
    seen_span: Option<(f64, f64)>,
    hover_x: Option<f64>,
    cursor_ts: Option<f64>,
    kbd_inspecting: bool,
    plot_bounds: Option<(f64, f64, f64, f64, f64, f64)>,
    formatter: Option<Rc<dyn Fn(f64) -> String>>,
    buf_x: Vec<Vec<f64>>,
    buf_y: Vec<Vec<f64>>,
}

#[derive(Clone)]
pub struct Chart {
    area: gtk4::DrawingArea,
    state: Rc<RefCell<ChartState>>,
}

impl Chart {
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
        let tooltip_enabled = !cfg.compact && cfg.tooltip && tier != ChartTier::Sparkline;
        let state = Rc::new(RefCell::new(ChartState {
            cfg,
            tier,
            empty_state: ChartEmptyState::ReadingSensors,
            series,
            seen_span: None,
            hover_x: None,
            cursor_ts: None,
            kbd_inspecting: false,
            plot_bounds: None,
            formatter: None,
            buf_x: vec![Vec::new(); n],
            buf_y: vec![Vec::new(); n],
        }));

        if tooltip_enabled {
            let motion = gtk4::EventControllerMotion::new();
            let st_m = Rc::clone(&state);
            motion.connect_motion(glib::clone!(
                #[weak]
                area,
                move |_, x, _| {
                    let mut st = st_m.borrow_mut();
                    st.hover_x = Some(x);
                    st.kbd_inspecting = false;
                    drop(st);
                    area.queue_draw();
                }
            ));
            let st_l = Rc::clone(&state);
            motion.connect_leave(glib::clone!(
                #[weak]
                area,
                move |_| {
                    st_l.borrow_mut().hover_x = None;
                    area.queue_draw();
                }
            ));
            area.add_controller(motion);

            if tier == ChartTier::Detailed {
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
                        drop(st);
                        area.queue_draw();
                        glib::Propagation::Stop
                    }
                ));
                area.add_controller(keys);
            }
        }

        connect_style_redraw(&area);

        let st_d = Rc::clone(&state);
        area.set_draw_func(move |_, cr, w, h| {
            draw_chart(cr, w as f64, h as f64, &mut st_d.borrow_mut());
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
        self.state.borrow_mut().formatter = Some(Rc::new(f));
        self.area.queue_draw();
    }

    pub fn set_y_fixed(&self, y_fixed: Option<(f64, f64)>) {
        let mut st = self.state.borrow_mut();
        st.cfg.y_fixed = y_fixed;
        st.seen_span = None;
        self.area.queue_draw();
    }

    pub fn set_unit_suffix(&self, suffix: impl Into<String>) {
        self.state.borrow_mut().cfg.unit_suffix = suffix.into();
        self.area.queue_draw();
    }

    pub fn set_series(&self, series: Vec<ChartSeriesSpec>, stacked: bool) {
        let mut st = self.state.borrow_mut();
        let n = series.len();
        st.series = series;
        st.cfg.stacked = stacked;
        st.buf_x = vec![Vec::new(); n];
        st.buf_y = vec![Vec::new(); n];
        st.seen_span = None;
        drop(st);
        self.area.queue_draw();
    }

    pub fn push_values(&self, t: f64, vals: &[f64]) {
        {
            let mut st = self.state.borrow_mut();
            for (ser, &v) in st.series.iter_mut().zip(vals.iter()) {
                ser.ring.push(t, v);
            }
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
        }
        if self.area.is_mapped() {
            self.area.queue_draw();
        }
    }

    pub fn set_window_s(&self, window_s: f64) {
        let mut st = self.state.borrow_mut();
        st.cfg.window_s = window_s.max(5.0);
        st.seen_span = None;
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
        let (times, vals) = ser.ring.to_slices();
        let interval = st.cfg.sample_interval_s.max(0.5);
        let mut best: Option<(f64, f64)> = None;
        for (&t, &v) in times.iter().zip(vals.iter()) {
            let d = (t - ts).abs();
            if d <= interval * 1.6 && best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, v * ser.scale));
            }
        }
        best.map(|(_, v)| v).filter(|v| v.is_finite())
    }

    pub fn clear(&self) {
        let mut st = self.state.borrow_mut();
        for ser in &mut st.series {
            ser.ring.clear();
        }
        st.seen_span = None;
        self.area.queue_draw();
    }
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

fn draw_sleeping_sparkline_rail(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    msg: &str,
    pal: &ChartPalette,
    dark: bool,
) {
    let gl = 2.0_f64;
    let gr = 4.0_f64;
    let pw = (w - gl - gr).max(8.0);

    let layout = new_layout(cr);
    layout.set_font_description(Some(&mono_font_desc(7.5, false)));
    layout.set_text("100°");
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

    // Graduated thermal scale ticks below the rail (WCAG AA >= 4.5:1).
    let ticks: &[(f64, &str)] = if w >= 210.0 {
        &[
            (0.0, "20°"),
            (0.25, "40°"),
            (0.50, "60°"),
            (0.75, "80°"),
            (1.0, "100°"),
        ]
    } else {
        &[(0.0, "20°"), (0.50, "60°"), (1.0, "100°")]
    };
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

fn draw_chart(cr: &cairo::Context, w: f64, h: f64, st: &mut ChartState) {
    let pal = palette();
    let dark = is_dark();
    if w < 16.0 || h < 16.0 {
        return;
    }

    match &st.empty_state {
        ChartEmptyState::Sleeping(msg) => {
            if st.tier == ChartTier::Sparkline {
                draw_sleeping_sparkline_rail(cr, w, h, msg, pal, dark);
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
        return;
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
        let (ts, mut vs) = st.series[idx].ring.to_slices();
        let scale = st.series[idx].scale;
        if (scale - 1.0).abs() > f64::EPSILON {
            for v in &mut vs {
                *v *= scale;
            }
        }
        let mut ox = std::mem::take(&mut st.buf_x[idx]);
        let mut oy = std::mem::take(&mut st.buf_y[idx]);
        window_points(
            &ts,
            &vs,
            t0,
            t1,
            1.0,
            1.0 / (w / 1.5).max(2.0),
            st.cfg.use_max,
            st.cfg.sample_interval_s,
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
            return;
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
        (((h - 28.0) / 30.0) as usize).clamp(3, 6)
    };
    if st.cfg.compact && st.cfg.dense_grid {
        target_ticks = 6;
    }

    let (ymin, ymax, step) = axis_span(
        st.cfg.y_fixed,
        st.cfg.y_floor,
        st.cfg.min_span,
        target_ticks,
        lo,
        hi,
        st.seen_span,
    );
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
        if st.cfg.dense_grid && !st.cfg.compact && ph >= 140.0 {
            cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a * 0.6);
            for ki in 0..ticks.len() {
                let my = px_y(ymin + (ki as f64 + 0.5) * step).round() + 0.5;
                if my > gt && my < gt + ph {
                    cr.move_to(gl, my);
                    cr.line_to(gl + pw, my);
                    let _ = cr.stroke();
                }
            }
        }

        for (&tick_v, text) in ticks.iter().zip(texts.iter()) {
            let y = px_y(tick_v).round() + 0.5;
            cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a);
            cr.move_to(gl, y);
            cr.line_to(gl + pw, y);
            let _ = cr.stroke();
            if st.cfg.compact {
                draw_text_aligned(cr, &layout, text, w, y, lbl_rgba, "right", "middle");
            } else if st.cfg.monitor {
                draw_text_aligned(cr, &layout, text, w - 4.0, y, lbl_rgba, "right", "middle");
            } else {
                draw_text_aligned(cr, &layout, text, gl - 6.0, y, lbl_rgba, "right", "middle");
            }
        }

        if ticks
            .last()
            .is_some_and(|&last_t| last_t < ymax - step * 0.05)
        {
            let y = px_y(ymax).round() + 0.5;
            cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a);
            cr.set_dash(&[2.0, 3.0], 0.0);
            cr.move_to(gl, y);
            cr.line_to(gl + pw, y);
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
        }

        // X-axis time marks & vertical gridlines
        let ty = gt + ph + if st.cfg.compact { 2.0 } else { 5.0 };
        let marks: &[f64] = if st.cfg.compact {
            &[0.0, 0.5, 1.0]
        } else {
            &[0.0, 0.25, 0.5, 0.75, 1.0]
        };
        let elapsed = if first_t.is_finite() {
            (t1 - first_t).max(0.0)
        } else {
            st.cfg.window_s
        };
        let end_sample_lbl = if elapsed > 1.0 && elapsed < st.cfg.window_s * 0.85 {
            format!("{:.0} s window", elapsed.round())
        } else {
            format!("-{:.0} s", st.cfg.window_s)
        };
        layout.set_text(&end_sample_lbl);
        let label_w = layout.pixel_size().0 as f64;
        let gap = 1.5 * label_w + 8.0;
        let label_marks: &[f64] = if pw * 0.5 < gap {
            &[0.0, 1.0]
        } else if pw * 0.25 < gap {
            &[0.0, 0.5, 1.0]
        } else {
            marks
        };
        for &frac in marks {
            let x = gl + frac * pw;
            if (st.cfg.dense_grid || !st.cfg.compact) && frac > 0.0 && frac < 1.0 {
                let gx = x.round() + 0.5;
                cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a);
                cr.move_to(gx, gt);
                cr.line_to(gx, gt + ph);
                let _ = cr.stroke();
            }
            if label_marks.iter().any(|m| (m - frac).abs() < 1e-4) {
                let lbl = if (frac - 1.0).abs() < 1e-4 {
                    "now".to_string()
                } else if frac < 1e-4 && elapsed > 1.0 && elapsed < st.cfg.window_s * 0.85 {
                    end_sample_lbl.clone()
                } else {
                    format!("-{:.0} s", (st.cfg.window_s * (1.0 - frac)).round())
                };
                let align = if frac < 1e-4 {
                    "left"
                } else if frac > 0.999 {
                    "right"
                } else {
                    "center"
                };
                draw_text_aligned(cr, &layout, &lbl, x, ty, lbl_rgba, align, "top");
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
                    cr.set_line_width(if idx == 0 { 1.4 } else { 1.1 });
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
                    cr.arc(px, py, 2.6, 0.0, std::f64::consts::TAU);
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
                    let below = &st.buf_y[idx - 1][a..b];
                    for i in (0..pxs.len()).rev() {
                        let bv = below
                            .get(i)
                            .copied()
                            .filter(|v| v.is_finite())
                            .unwrap_or(0.0);
                        cr.line_to(pxs[i], px_y(bv));
                    }
                } else {
                    cr.line_to(pxs[pxs.len() - 1], base_y);
                    cr.line_to(pxs[0], base_y);
                }
                cr.close_path();
                let grad = cairo::LinearGradient::new(0.0, gt, 0.0, gt + ph);
                if is_sparkline {
                    let top_a = if dark { 0.26 } else { 0.18 };
                    grad.add_color_stop_rgba(0.0, col.r, col.g, col.b, top_a);
                    grad.add_color_stop_rgba(1.0, col.r, col.g, col.b, 0.02);
                } else {
                    let top_a = match (st.cfg.stacked, dark) {
                        (false, true) => 0.40,
                        (false, false) => 0.26,
                        (true, true) => 0.55,
                        (true, false) => 0.38,
                    };
                    grad.add_color_stop_rgba(0.0, col.r, col.g, col.b, top_a);
                    grad.add_color_stop_rgba(
                        1.0,
                        col.r,
                        col.g,
                        col.b,
                        top_a * if st.cfg.stacked { 0.70 } else { 0.22 },
                    );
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
            let stroke_w = if is_sparkline {
                if idx == 0 {
                    1.6
                } else {
                    1.25
                }
            } else if st.cfg.compact {
                1.6
            } else {
                1.8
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

    // Live endpoint dot on newest sample of primary series (unclipped so brass halo stays crisp)
    if let (Some(xs), Some(ys)) = (st.buf_x.first(), st.buf_y.first()) {
        if let (Some(&lx), Some(&ly)) = (xs.last(), ys.last()) {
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
                    cr.set_source_rgba(col.r, col.g, col.b, col.a);
                    cr.arc(px, py, 2.8, 0.0, std::f64::consts::TAU);
                    let _ = cr.fill();
                }
            }
        }
    }

    st.plot_bounds = Some((gl, gt, pw, ph, t0, t1));

    // Synchronized page inspect cursor
    if let Some(cts) = st.cursor_ts {
        if cts >= t0 - 1e-6 && cts <= t1 + 1e-6 {
            let cx = (gl + (cts - t0) / st.cfg.window_s * pw).round() + 0.5;
            cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, 0.58);
            cr.set_line_width(1.0);
            cr.move_to(cx, gt);
            cr.line_to(cx, gt + ph);
            let _ = cr.stroke();
            let mut cum = 0.0_f64;
            for ser in &st.series {
                let (times, vals) = ser.ring.to_slices();
                let mut best: Option<(f64, f64)> = None;
                for (&t, &v) in times.iter().zip(vals.iter()) {
                    let d = (t - cts).abs();
                    if d <= st.cfg.sample_interval_s * 2.0 && best.is_none_or(|(bd, _)| d < bd) {
                        best = Some((d, v * ser.scale));
                    }
                }
                if let Some((_, mut v)) = best {
                    if v.is_finite() {
                        if st.cfg.stacked {
                            cum += v;
                            v = cum;
                        }
                        let col = pal.series(ser.color);
                        cr.set_source_rgba(col.r, col.g, col.b, 1.0);
                        cr.arc(cx, px_y(v), 2.8, 0.0, std::f64::consts::TAU);
                        let _ = cr.fill();
                    }
                }
            }
        }
    }

    // Hover or keyboard vertical guide & readout tooltip card
    let inspect_target_t = if !is_sparkline && !st.cfg.compact && st.cfg.tooltip {
        if let Some(hx) = st.hover_x {
            let clamped_x = hx.clamp(gl, gl + pw);
            Some(t0 + (clamped_x - gl) / pw * st.cfg.window_s)
        } else if st.kbd_inspecting {
            st.cursor_ts
        } else {
            None
        }
    } else {
        None
    };
    if let Some(ht) = inspect_target_t {
        let max_d = st.cfg.sample_interval_s.max(0.5) * 2.2;
        let mut best_t: Option<f64> = None;
        let mut best_dist = f64::INFINITY;
        for ser in &st.series {
            let (times, _) = ser.ring.to_slices();
            for &t in &times {
                let d = (t - ht).abs();
                if d < best_dist && d <= max_d {
                    best_dist = d;
                    best_t = Some(t);
                }
            }
        }
        if let Some(snap_t) = best_t {
            let sx = gl + (snap_t - t0) / st.cfg.window_s * pw;
            let sline = sx.round() + 0.5;
            cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 0.55);
            cr.set_line_width(1.0);
            cr.move_to(sline, gt);
            cr.line_to(sline, gt + ph);
            let _ = cr.stroke();

            let ago = (t1 - snap_t).max(0.0);
            let mut rows = vec![format!("{ago:.0} s ago")];
            for ser in &st.series {
                let (times, vals) = ser.ring.to_slices();
                let nearest_v = times
                    .iter()
                    .zip(vals.iter())
                    .filter(|(&t, &v)| (t - snap_t).abs() <= max_d && v.is_finite())
                    .min_by(|(ta, _), (tb, _)| {
                        (*ta - snap_t)
                            .abs()
                            .partial_cmp(&(*tb - snap_t).abs())
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .map(|(_, &v)| v * ser.scale);
                let val_str = match nearest_v {
                    Some(v) => format_chart_val(st, v),
                    None => "–".into(),
                };
                if ser.label.is_empty() {
                    rows.push(val_str);
                } else {
                    rows.push(format!("{} {val_str}", ser.label));
                }
            }
            let tip_body = rows.join("\n");
            layout.set_text(&tip_body);
            let (tw, th) = layout.pixel_size();
            let card_w = (tw as f64) + 12.0;
            let card_h = (th as f64) + 8.0;
            let mut bx = if sx + 10.0 + card_w < gl + pw {
                sx + 10.0
            } else {
                sx - card_w - 10.0
            };
            bx = bx.clamp(2.0, (w - card_w - 2.0).max(2.0));
            let by = gt + 4.0;
            rounded_rect(cr, bx, by, card_w, card_h, 6.0);
            if dark {
                cr.set_source_rgba(pal.bg_card.r, pal.bg_card.g, pal.bg_card.b, 0.94);
            } else {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.96);
            }
            let _ = cr.fill_preserve();
            cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, 0.45);
            let _ = cr.stroke();
            cr.set_source_rgba(pal.fg.r, pal.fg.g, pal.fg.b, 0.95);
            cr.move_to((bx + 6.0).round(), (by + 4.0).round());
            pangocairo::functions::show_layout(cr, &layout);
        }
    }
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

// -- CoreGrid (`168x74` per-core mini sparkline cards with P/E badge, MHz, temp) --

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

#[derive(Clone)]
pub struct CoreGrid {
    area: gtk4::DrawingArea,
    infos: Rc<RefCell<Vec<CoreGridInfo>>>,
    temp_unit: Rc<RefCell<String>>,
    cols: Rc<RefCell<usize>>,
}

impl CoreGrid {
    const CELL_W: i32 = 168;
    const CELL_H: i32 = 82;
    const GAP: i32 = 8;

    pub fn new(width: i32, height: i32) -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(width.min(240));
        area.set_content_height(height.max(Self::CELL_H));
        area.set_hexpand(true);
        let infos = Rc::new(RefCell::new(Vec::<CoreGridInfo>::new()));
        let temp_unit = Rc::new(RefCell::new("C".to_string()));
        let cols = Rc::new(RefCell::new(4usize));

        let infos_r = Rc::clone(&infos);
        let cols_r = Rc::clone(&cols);
        area.connect_resize(move |a, w, _| {
            let new_cols = ((w + Self::GAP) / (Self::CELL_W + Self::GAP)).max(1) as usize;
            let n = infos_r.borrow().len().max(1);
            let rows = n.div_ceil(new_cols).max(1) as i32;
            let want_h = rows * (Self::CELL_H + Self::GAP) - Self::GAP;
            if *cols_r.borrow() != new_cols || a.content_height() != want_h {
                *cols_r.borrow_mut() = new_cols;
                a.set_content_height(want_h);
            }
        });

        connect_style_redraw(&area);
        let infos_d = Rc::clone(&infos);
        let unit_d = Rc::clone(&temp_unit);
        let cols_d = Rc::clone(&cols);
        area.set_draw_func(move |_, cr, w, h| {
            draw_core_grid(
                cr,
                w as f64,
                h as f64,
                &infos_d.borrow(),
                &unit_d.borrow(),
                *cols_d.borrow(),
            );
        });
        Self {
            area,
            infos,
            temp_unit,
            cols,
        }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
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
                        let mut ring = SeriesRing::new(90);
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
            let c_cnt = (*self.cols.borrow()).max(1);
            let rows = list.len().max(1).div_ceil(c_cnt) as i32;
            let want_h = rows * (Self::CELL_H + Self::GAP) - Self::GAP;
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
            let c_cnt = (*self.cols.borrow()).max(1);
            let rows = list.len().max(1).div_ceil(c_cnt) as i32;
            let want_h = rows * (Self::CELL_H + Self::GAP) - Self::GAP;
            if self.area.content_height() != want_h {
                self.area.set_content_height(want_h);
            }
        }
        if self.area.is_mapped() {
            self.area.queue_draw();
        }
    }
}

fn draw_core_grid(
    cr: &cairo::Context,
    w: f64,
    _h: f64,
    infos: &[CoreGridInfo],
    temp_unit: &str,
    cols: usize,
) {
    let pal = palette();
    let dark = is_dark();
    if infos.is_empty() || w < 24.0 {
        return;
    }
    let cols = cols.max(1);
    let gap = CoreGrid::GAP as f64;
    let ch = CoreGrid::CELL_H as f64;
    let cw = ((w - gap * ((cols - 1) as f64)) / (cols as f64)).max(40.0);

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
    let mut seen_cores = BTreeSet::new();
    for info in infos {
        if let Some(cid) = info.core_id {
            seen_cores.insert(cid);
        }
    }
    let _ = seen_cores;

    for (idx, info) in infos.iter().enumerate() {
        let r = idx / cols;
        let c = idx % cols;
        let x0 = (c as f64) * (cw + gap);
        let y0 = (r as f64) * (ch + gap);

        rounded_rect(cr, x0, y0, cw, ch, 10.0);
        if dark {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.04);
        } else {
            cr.set_source_rgba(0.20, 0.08, 0.10, 0.045);
        }
        let _ = cr.fill();

        let is_ecore = info.kind.as_deref() == Some("E");
        let rgb = if is_ecore { pal.gold } else { pal.line };

        // Lower sparkline (height 28px)
        let (gx, gy, gw, gh) = (x0 + 1.0, y0 + ch - 30.0, (cw - 2.0).max(4.0), 28.0);
        let (ts, vs) = info.ring.to_slices();
        if !ts.is_empty() {
            window_points(&ts, &vs, t0, t1, gw, 2.0, true, 1.0, &mut ox, &mut oy);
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
                cr.set_source_rgba(rgb.r, rgb.g, rgb.b, if dark { 0.30 } else { 0.20 });
                let _ = cr.fill();

                cr.move_to(pts[0].0, pts[0].1);
                for &(px, py) in &pts[1..] {
                    cr.line_to(px, py);
                }
                cr.set_source_rgba(rgb.r, rgb.g, rgb.b, 0.95);
                cr.set_line_width(1.2);
                let _ = cr.stroke();
            }
        }

        // Top row: CPU N + P/E-core tag
        lay.set_font_description(Some(&small));
        draw_text_aligned(
            cr,
            &lay,
            &format!("CPU {}", info.cpu_idx),
            x0 + 10.0,
            y0 + 6.0,
            pal.dim,
            "left",
            "top",
        );
        if let Some(ref k) = info.kind {
            let tag = if k == "P" {
                format!("P-core · T{}", info.thread)
            } else {
                format!("{k}-core")
            };
            draw_text_aligned(
                cr,
                &lay,
                &tag,
                x0 + cw - 9.0,
                y0 + 6.0,
                Rgba::new(rgb.r, rgb.g, rgb.b, 0.92),
                "right",
                "top",
            );
        }

        // Second row: big % on left, GHz · temp on right
        lay.set_font_description(Some(&big));
        draw_text_aligned(
            cr,
            &lay,
            &format!("{:.0}%", info.pct),
            x0 + 10.0,
            y0 + 22.0,
            pal.fg,
            "left",
            "top",
        );
        lay.set_font_description(Some(&small));
        let mut sub = match info.mhz {
            Some(m) if m > 0.0 => format!("{:.2} GHz", m / 1000.0),
            _ => "–".into(),
        };
        if let Some(tc) = info.temp_c.filter(|t| t.is_finite()) {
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
    let sw = gtk4::DrawingArea::new();
    sw.set_content_width(if pattern.is_some() { 16 } else { 10 });
    sw.set_content_height(10);
    sw.set_valign(gtk4::Align::Center);
    connect_style_redraw(&sw);
    sw.set_draw_func(move |_, cr, w, h| {
        let pal: &ChartPalette = palette();
        let col = pal.series(color_role);
        cr.set_source_rgba(col.r, col.g, col.b, col.a);
        if let Some(pat) = pattern {
            cr.set_line_width(2.0);
            if !pat.is_empty() {
                cr.set_dash(pat, 0.0);
            }
            cr.move_to(0.0, (h as f64) * 0.5);
            cr.line_to(w as f64, (h as f64) * 0.5);
            let _ = cr.stroke();
        } else {
            rounded_rect(cr, 0.0, 0.0, w as f64, h as f64, 3.0);
            let _ = cr.fill();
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
