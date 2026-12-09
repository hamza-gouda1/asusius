// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Custom Cairo `DrawingArea` telemetry widgets: `Chart`, `CoreGrid`, `Meter`, and `legend_swatch`.

use std::cell::RefCell;
use std::rc::Rc;

use gtk4::cairo;
use gtk4::glib;
use gtk4::pango;
use gtk4::prelude::*;

use crate::chartmath::{axis_span, bezier_controls, segments, window_points, SeriesRing};
use crate::palette::{ChartPalette, Rgba};
use crate::theme::{connect_style_redraw, mono_font_desc, new_layout, palette};

#[derive(Debug, Clone)]
pub struct ChartSeriesSpec {
    pub label: String,
    pub color: &'static str,
    pub fill: bool,
    pub dashed: bool,
    pub ring: SeriesRing,
}

impl ChartSeriesSpec {
    pub fn new(label: impl Into<String>, color: &'static str, fill: bool, dashed: bool) -> Self {
        Self {
            label: label.into(),
            color,
            fill,
            dashed,
            ring: SeriesRing::new(360),
        }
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
}

impl Default for ChartConfig {
    fn default() -> Self {
        Self {
            window_s: 60.0,
            sample_interval_s: 1.0,
            y_fixed: Some((0.0, 100.0)),
            y_floor: Some(0.0),
            min_span: 10.0,
            unit_suffix: "%".into(),
            compact: false,
        }
    }
}

struct ChartState {
    cfg: ChartConfig,
    series: Vec<ChartSeriesSpec>,
    seen_span: Option<(f64, f64)>,
    hover_x: Option<f64>,
    buf_x: Vec<f64>,
    buf_y: Vec<f64>,
}

#[derive(Clone)]
pub struct Chart {
    area: gtk4::DrawingArea,
    state: Rc<RefCell<ChartState>>,
}

impl Chart {
    pub fn new(cfg: ChartConfig, series: Vec<ChartSeriesSpec>, width: i32, height: i32) -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(width.min(240));
        area.set_content_height(height);
        area.set_hexpand(true);
        area.set_vexpand(false);
        area.set_accessible_role(gtk4::AccessibleRole::Img);

        let state = Rc::new(RefCell::new(ChartState {
            cfg,
            series,
            seen_span: None,
            hover_x: None,
            buf_x: Vec::with_capacity(128),
            buf_y: Vec::with_capacity(128),
        }));

        let motion = gtk4::EventControllerMotion::new();
        let st_m = Rc::clone(&state);
        motion.connect_motion(glib::clone!(
            #[weak]
            area,
            move |_, x, _| {
                st_m.borrow_mut().hover_x = Some(x);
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

        connect_style_redraw(&area);

        let st_d = Rc::clone(&state);
        area.set_draw_func(move |_, cr, w, h| {
            draw_chart(cr, w as f64, h as f64, &mut st_d.borrow_mut());
        });

        Self { area, state }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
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

    pub fn set_window_s(&self, window_s: f64) {
        self.state.borrow_mut().cfg.window_s = window_s.max(5.0);
        self.state.borrow_mut().seen_span = None;
        self.area.queue_draw();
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

fn draw_chart(cr: &cairo::Context, w: f64, h: f64, st: &mut ChartState) {
    let pal = palette();
    if w < 16.0 || h < 16.0 {
        return;
    }

    let pad_l = if st.cfg.compact { 6.0 } else { 42.0 };
    let pad_r = 8.0;
    let pad_t = 6.0;
    let pad_b = if st.cfg.compact { 6.0 } else { 18.0 };
    let pw = (w - pad_l - pad_r).max(4.0);
    let ph = (h - pad_t - pad_b).max(4.0);

    // Find global time bounds and visible data range
    let mut t1 = f64::NEG_INFINITY;
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for ser in &st.series {
        if let Some((t, _)) = ser.ring.latest() {
            t1 = t1.max(t);
        }
    }
    if !t1.is_finite() {
        let layout = new_layout(cr);
        layout.set_font_description(Some(&mono_font_desc(9.0, false)));
        draw_text(
            cr,
            &layout,
            "Waiting for samples",
            w * 0.5,
            h * 0.5,
            pal.dim,
            true,
        );
        return;
    }
    let t0 = t1 - st.cfg.window_s;
    for ser in &st.series {
        let (ts, vs) = ser.ring.to_slices();
        for (&t, &v) in ts.iter().zip(vs.iter()) {
            if t >= t0 && t <= t1 && v.is_finite() {
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
    }

    let (ymin, ymax, step) = axis_span(
        st.cfg.y_fixed,
        st.cfg.y_floor,
        st.cfg.min_span,
        4,
        lo,
        hi,
        st.seen_span,
    );
    if st.cfg.y_fixed.is_none() {
        st.seen_span = Some((ymin, ymax));
    }

    let span_y = (ymax - ymin).max(1e-6);
    let px_y = |v: f64| pad_t + ph - ((v - ymin) / span_y) * ph;

    // Horizontal gridlines & axis labels
    let layout = new_layout(cr);
    layout.set_font_description(Some(&mono_font_desc(8.0, false)));
    cr.set_line_width(1.0);
    let mut tick = ymin;
    let mut guard = 0;
    while tick <= ymax + step * 0.01 && guard < 12 {
        let y = px_y(tick).round() + 0.5;
        cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a);
        cr.move_to(pad_l, y);
        cr.line_to(pad_l + pw, y);
        let _ = cr.stroke();
        if !st.cfg.compact {
            let lbl = if (tick - tick.round()).abs() < 0.05 {
                format!("{tick:.0}{}", st.cfg.unit_suffix)
            } else {
                format!("{tick:.1}{}", st.cfg.unit_suffix)
            };
            draw_text(cr, &layout, &lbl, pad_l - 4.0, y - 5.0, pal.dim, false);
        }
        tick += step;
        guard += 1;
    }

    // Clip to plot area
    let _ = cr.save();
    cr.rectangle(pad_l, pad_t - 1.0, pw, ph + 2.0);
    cr.clip();

    // Draw series in reverse order so series[0] renders cleanly on top
    for idx in (0..st.series.len()).rev() {
        let (ts, vs) = st.series[idx].ring.to_slices();
        let col = pal.series(st.series[idx].color);
        let fill = st.series[idx].fill;
        let dashed = st.series[idx].dashed;
        let mut ox = std::mem::take(&mut st.buf_x);
        let mut oy = std::mem::take(&mut st.buf_y);
        window_points(
            &ts,
            &vs,
            t0,
            t1,
            pw,
            1.5,
            true,
            st.cfg.sample_interval_s,
            &mut ox,
            &mut oy,
        );
        for x in &mut ox {
            if !x.is_nan() {
                *x += pad_l;
            }
        }
        for (a, b) in segments(&oy) {
            if b - a < 2 {
                continue;
            }
            let segs = bezier_controls(&ox, &oy, a, b, px_y);
            if fill {
                cr.move_to(ox[a], px_y(oy[a]));
                for s in &segs {
                    cr.curve_to(s.x1, s.y1, s.x2, s.y2, s.x3, s.y3);
                }
                cr.line_to(ox[b - 1], pad_t + ph);
                cr.line_to(ox[a], pad_t + ph);
                cr.close_path();
                let grad = cairo::LinearGradient::new(0.0, pad_t, 0.0, pad_t + ph);
                grad.add_color_stop_rgba(0.0, col.r, col.g, col.b, 0.24);
                grad.add_color_stop_rgba(1.0, col.r, col.g, col.b, 0.02);
                let _ = cr.set_source(&grad);
                let _ = cr.fill();
            }
            if dashed {
                cr.set_dash(&[4.0, 3.0], 0.0);
            } else {
                cr.set_dash(&[], 0.0);
            }
            cr.set_line_width(1.75);
            cr.set_source_rgba(col.r, col.g, col.b, col.a);
            cr.move_to(ox[a], px_y(oy[a]));
            for s in &segs {
                cr.curve_to(s.x1, s.y1, s.x2, s.y2, s.x3, s.y3);
            }
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
        }
        st.buf_x = ox;
        st.buf_y = oy;
    }

    // Hover crosshair + crisp latest point
    if let Some(hx) = st.hover_x {
        if hx >= pad_l && hx <= pad_l + pw {
            cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 0.55);
            cr.set_line_width(1.0);
            cr.move_to(hx, pad_t);
            cr.line_to(hx, pad_t + ph);
            let _ = cr.stroke();
        }
    }
    let _ = cr.restore();
}

fn draw_text(
    cr: &cairo::Context,
    layout: &pango::Layout,
    text: &str,
    x: f64,
    y: f64,
    col: Rgba,
    centered: bool,
) {
    layout.set_text(text);
    let (lw, lh) = layout.pixel_size();
    let dx = if centered {
        x - (lw as f64) * 0.5
    } else {
        x - (lw as f64)
    };
    let dy = if centered { y - (lh as f64) * 0.5 } else { y };
    cr.set_source_rgba(col.r, col.g, col.b, col.a);
    cr.move_to(dx, dy);
    pangocairo::functions::show_layout(cr, layout);
}

// -- CoreGrid (all logical CPU cores rendered in a single Cairo widget) --

#[derive(Clone)]
pub struct CoreGrid {
    area: gtk4::DrawingArea,
    loads: Rc<RefCell<Vec<f64>>>,
}

impl CoreGrid {
    pub fn new(width: i32, height: i32) -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(width.min(240));
        area.set_content_height(height);
        area.set_hexpand(true);
        let loads = Rc::new(RefCell::new(Vec::<f64>::new()));

        connect_style_redraw(&area);
        let l = Rc::clone(&loads);
        area.set_draw_func(move |_, cr, w, h| {
            draw_core_grid(cr, w as f64, h as f64, &l.borrow());
        });
        Self { area, loads }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn update(&self, core_loads: &[f64]) {
        {
            let mut l = self.loads.borrow_mut();
            l.clear();
            l.extend_from_slice(core_loads);
        }
        if self.area.is_mapped() {
            self.area.queue_draw();
        }
    }
}

fn draw_core_grid(cr: &cairo::Context, w: f64, h: f64, loads: &[f64]) {
    let pal = palette();
    if loads.is_empty() || w < 16.0 || h < 16.0 {
        return;
    }
    let n = loads.len();
    let cols = if n >= 16 { 8 } else { n.clamp(1, 6) };
    let rows = n.div_ceil(cols);
    let gap = 4.0;
    let cw = ((w - gap * ((cols as f64) - 1.0)) / (cols as f64)).max(8.0);
    let ch = ((h - gap * ((rows as f64) - 1.0)) / (rows as f64)).max(10.0);
    let layout = new_layout(cr);
    layout.set_font_description(Some(&mono_font_desc(8.0, false)));

    for (idx, &pct) in loads.iter().enumerate() {
        let c = idx % cols;
        let r = idx / cols;
        let x = (c as f64) * (cw + gap);
        let y = (r as f64) * (ch + gap);
        let frac = (pct / 100.0).clamp(0.0, 1.0);
        rounded_rect(cr, x, y, cw, ch, 4.0);
        cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a * 1.4);
        let _ = cr.fill();

        if frac > 0.01 {
            let fill_h = ch * frac;
            rounded_rect(cr, x, y + ch - fill_h, cw, fill_h, 3.0);
            let col = if pct >= 85.0 { pal.rose } else { pal.fill };
            cr.set_source_rgba(col.r, col.g, col.b, 0.65);
            let _ = cr.fill();
        }

        let lbl = format!("{pct:.0}%");
        draw_text(cr, &layout, &lbl, x + cw * 0.5, y + ch * 0.5, pal.fg, true);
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

// -- Legend swatch --

pub fn legend_swatch(color_role: &'static str, dashed: bool) -> gtk4::DrawingArea {
    let sw = gtk4::DrawingArea::new();
    sw.set_content_width(16);
    sw.set_content_height(10);
    sw.set_valign(gtk4::Align::Center);
    connect_style_redraw(&sw);
    sw.set_draw_func(move |_, cr, w, h| {
        let pal: &ChartPalette = palette();
        let col = pal.series(color_role);
        cr.set_source_rgba(col.r, col.g, col.b, col.a);
        cr.set_line_width(2.0);
        if dashed {
            cr.set_dash(&[4.0, 2.5], 0.0);
        }
        cr.move_to(0.0, (h as f64) * 0.5);
        cr.line_to(w as f64, (h as f64) * 0.5);
        let _ = cr.stroke();
    });
    sw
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
