// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Custom interactive Cairo `DrawingArea`s (`FanCurveCanvas`, `KeyboardPreview`,
//! `ColorSwatch`, `DiskUsageChart`, `HistoryChart`).

use std::cell::RefCell;
use std::rc::Rc;

use asusius_core::models::FanPoint;
use asusius_sys::upower::PowerHistorySeries;
use gtk4::cairo;
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::charts::rounded_rect;
use crate::palette::Rgba;
use crate::theme::{connect_style_redraw, mono_font_desc, new_layout, palette};
use crate::viewmodels::{
    clamp_fan_point, nudge_fan_point, pick_contrast_ink, squarify_rects, sunburst_arcs, FanPreset,
    SunburstArc, TreemapRect,
};

// -- 1. FanCurveCanvas (8-point interactive drag + keyboard nudging) --

#[allow(clippy::type_complexity)]
struct FanCanvasState {
    points: [FanPoint; 8],
    selected: usize,
    live_temp_c: Option<f64>,
    drag_idx: Option<usize>,
    on_change: Option<Box<dyn Fn(&[FanPoint; 8])>>,
}

#[derive(Clone)]
pub struct FanCurveCanvas {
    area: gtk4::DrawingArea,
    state: Rc<RefCell<FanCanvasState>>,
}

impl FanCurveCanvas {
    pub fn new(on_change: impl Fn(&[FanPoint; 8]) + 'static) -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(240);
        area.set_content_height(210);
        area.set_hexpand(true);
        area.set_focusable(true);
        area.set_accessible_role(gtk4::AccessibleRole::Slider);

        let state = Rc::new(RefCell::new(FanCanvasState {
            points: FanPreset::Balanced.points(),
            selected: 0,
            live_temp_c: None,
            drag_idx: None,
            on_change: Some(Box::new(on_change)),
        }));

        connect_style_redraw(&area);

        // Drag controller
        let drag = gtk4::GestureDrag::new();
        let st_b = Rc::clone(&state);
        drag.connect_drag_begin(glib::clone!(
            #[weak]
            area,
            move |_, x, y| {
                let (w, h) = (area.width() as f64, area.height() as f64);
                let mut st = st_b.borrow_mut();
                let mut best = 0usize;
                let mut best_d = f64::INFINITY;
                for (idx, pt) in st.points.iter().enumerate() {
                    let (px, py) = fan_point_to_px(*pt, w, h);
                    let d = (px - x).hypot(py - y);
                    if d < best_d {
                        best_d = d;
                        best = idx;
                    }
                }
                if best_d <= 28.0 {
                    st.selected = best;
                    st.drag_idx = Some(best);
                } else {
                    st.drag_idx = None;
                }
                area.grab_focus();
                area.queue_draw();
            }
        ));

        let st_u = Rc::clone(&state);
        drag.connect_drag_update(glib::clone!(
            #[weak]
            area,
            move |g, dx, dy| {
                let Some((sx, sy)) = g.start_point() else {
                    return;
                };
                let (w, h) = (area.width() as f64, area.height() as f64);
                let mut st = st_u.borrow_mut();
                if let Some(idx) = st.drag_idx {
                    let (temp, pwm) = px_to_fan_point(sx + dx, sy + dy, w, h);
                    clamp_fan_point(&mut st.points, idx, temp, pwm);
                    let copy = st.points;
                    if let Some(cb) = &st.on_change {
                        cb(&copy);
                    }
                    area.queue_draw();
                }
            }
        ));

        let st_e = Rc::clone(&state);
        drag.connect_drag_end(move |_, _, _| {
            st_e.borrow_mut().drag_idx = None;
        });
        area.add_controller(drag);

        // Keyboard nudging
        let keys = gtk4::EventControllerKey::new();
        let st_k = Rc::clone(&state);
        keys.connect_key_pressed(glib::clone!(
            #[weak]
            area,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                let mut st = st_k.borrow_mut();
                let idx = st.selected;
                let handled = match key {
                    gdk::Key::Left => {
                        nudge_fan_point(&mut st.points, idx, -1, 0);
                        true
                    }
                    gdk::Key::Right => {
                        nudge_fan_point(&mut st.points, idx, 1, 0);
                        true
                    }
                    gdk::Key::Up => {
                        nudge_fan_point(&mut st.points, idx, 0, 5);
                        true
                    }
                    gdk::Key::Down => {
                        nudge_fan_point(&mut st.points, idx, 0, -5);
                        true
                    }
                    gdk::Key::bracketleft | gdk::Key::Prior => {
                        st.selected = st.selected.saturating_sub(1);
                        true
                    }
                    gdk::Key::bracketright | gdk::Key::Next => {
                        st.selected = (st.selected + 1).min(7);
                        true
                    }
                    _ => false,
                };
                if handled {
                    let copy = st.points;
                    if let Some(cb) = &st.on_change {
                        cb(&copy);
                    }
                    area.queue_draw();
                }
                if handled {
                    gtk4::glib::Propagation::Stop
                } else {
                    gtk4::glib::Propagation::Proceed
                }
            }
        ));
        area.add_controller(keys);

        let st_d = Rc::clone(&state);
        area.set_draw_func(move |_, cr, w, h| {
            draw_fan_curve(cr, w as f64, h as f64, &st_d.borrow());
        });
        Self { area, state }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn set_points(&self, pts: [FanPoint; 8]) {
        self.state.borrow_mut().points = pts;
        self.area.queue_draw();
    }

    pub fn points(&self) -> [FanPoint; 8] {
        self.state.borrow().points
    }

    pub fn set_live_temp(&self, temp_c: Option<f64>) {
        self.state.borrow_mut().live_temp_c = temp_c;
        if self.area.is_mapped() {
            self.area.queue_draw();
        }
    }
}

fn fan_point_to_px(pt: FanPoint, w: f64, h: f64) -> (f64, f64) {
    let (pl, pr, pt_m, pb) = (40.0, 14.0, 12.0, 24.0);
    let pw = (w - pl - pr).max(10.0);
    let ph = (h - pt_m - pb).max(10.0);
    let x = pl + (((pt.temp as f64) - 20.0) / 90.0).clamp(0.0, 1.0) * pw;
    let y = pt_m + ph - ((pt.pwm as f64) / 255.0).clamp(0.0, 1.0) * ph;
    (x, y)
}

fn px_to_fan_point(x: f64, y: f64, w: f64, h: f64) -> (i64, i64) {
    let (pl, pr, pt_m, pb) = (40.0, 14.0, 12.0, 24.0);
    let pw = (w - pl - pr).max(10.0);
    let ph = (h - pt_m - pb).max(10.0);
    let t = (20.0 + ((x - pl) / pw).clamp(0.0, 1.0) * 90.0).round() as i64;
    let p = ((1.0 - ((y - pt_m) / ph).clamp(0.0, 1.0)) * 255.0).round() as i64;
    (t, p)
}

fn draw_fan_curve(cr: &cairo::Context, w: f64, h: f64, st: &FanCanvasState) {
    let pal = palette();
    let (pl, pr, pt_m, pb) = (40.0, 14.0, 12.0, 24.0);
    let pw = (w - pl - pr).max(10.0);
    let ph = (h - pt_m - pb).max(10.0);
    let layout = new_layout(cr);
    layout.set_font_description(Some(&mono_font_desc(8.0, false)));

    cr.set_line_width(1.0);
    for pct in [0, 25, 50, 75, 100] {
        let y = pt_m + ph - (f64::from(pct) / 100.0) * ph;
        cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a);
        cr.move_to(pl, y);
        cr.line_to(pl + pw, y);
        let _ = cr.stroke();
        layout.set_text(&format!("{pct}%"));
        let (lw, _) = layout.pixel_size();
        cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, pal.dim.a);
        cr.move_to(pl - (lw as f64) - 5.0, y - 5.0);
        pangocairo::functions::show_layout(cr, &layout);
    }

    for temp in [20, 40, 60, 80, 100] {
        let x = pl + ((f64::from(temp) - 20.0) / 90.0) * pw;
        cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a);
        cr.move_to(x, pt_m);
        cr.line_to(x, pt_m + ph);
        let _ = cr.stroke();
        layout.set_text(&format!("{temp}°"));
        let (lw, _) = layout.pixel_size();
        cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, pal.dim.a);
        cr.move_to(x - (lw as f64) * 0.5, pt_m + ph + 4.0);
        pangocairo::functions::show_layout(cr, &layout);
    }

    if let Some(lt) = st.live_temp_c {
        let lx = pl + ((lt - 20.0) / 90.0).clamp(0.0, 1.0) * pw;
        cr.set_dash(&[4.0, 3.0], 0.0);
        cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 0.85);
        cr.move_to(lx, pt_m);
        cr.line_to(lx, pt_m + ph);
        let _ = cr.stroke();
        cr.set_dash(&[], 0.0);
    }

    // Curve polyline + fill
    let pts: Vec<(f64, f64)> = st
        .points
        .iter()
        .map(|&p| fan_point_to_px(p, w, h))
        .collect();
    if let Some(&(x0, y0)) = pts.first() {
        cr.move_to(x0, y0);
        for &(x, y) in pts.iter().skip(1) {
            cr.line_to(x, y);
        }
        cr.line_to(pts.last().map(|p| p.0).unwrap_or(x0), pt_m + ph);
        cr.line_to(x0, pt_m + ph);
        cr.close_path();
        cr.set_source_rgba(pal.fill.r, pal.fill.g, pal.fill.b, 0.16);
        let _ = cr.fill();

        cr.set_line_width(2.0);
        cr.set_source_rgba(pal.line.r, pal.line.g, pal.line.b, 1.0);
        cr.move_to(x0, y0);
        for &(x, y) in pts.iter().skip(1) {
            cr.line_to(x, y);
        }
        let _ = cr.stroke();
    }

    for (idx, &(x, y)) in pts.iter().enumerate() {
        let sel = idx == st.selected;
        cr.arc(
            x,
            y,
            if sel { 6.5 } else { 4.8 },
            0.0,
            std::f64::consts::TAU,
        );
        let col = if sel { pal.gold } else { pal.point };
        cr.set_source_rgba(col.r, col.g, col.b, 1.0);
        let _ = cr.fill();
        cr.arc(
            x,
            y,
            if sel { 6.5 } else { 4.8 },
            0.0,
            std::f64::consts::TAU,
        );
        cr.set_source_rgba(pal.line.r, pal.line.g, pal.line.b, 1.0);
        cr.set_line_width(1.6);
        let _ = cr.stroke();
    }
}

// -- 2. KeyboardPreview + ColorSwatch --

#[derive(Clone)]
pub struct KeyboardPreview {
    area: gtk4::DrawingArea,
    color_state: Rc<RefCell<([u8; 3], u32)>>,
}

impl KeyboardPreview {
    pub fn new(width: i32, height: i32) -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(width.min(240));
        area.set_content_height(height);
        area.set_hexpand(true);
        let color_state = Rc::new(RefCell::new(([158, 42, 71], 3)));
        connect_style_redraw(&area);
        let st = Rc::clone(&color_state);
        area.set_draw_func(move |_, cr, w, h| {
            let (rgb, bri) = *st.borrow();
            draw_kbd_preview(cr, w as f64, h as f64, rgb, bri);
        });
        Self { area, color_state }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn set_rgb(&self, rgb: [u8; 3], brightness: u32) {
        *self.color_state.borrow_mut() = (rgb, brightness.min(3));
        if self.area.is_mapped() {
            self.area.queue_draw();
        }
    }
}

fn draw_kbd_preview(cr: &cairo::Context, w: f64, h: f64, rgb: [u8; 3], bri: u32) {
    let pal = palette();
    let pad = 8.0;
    let kw = (w - pad * 2.0).max(40.0);
    let kh = (h - pad * 2.0).max(30.0);
    rounded_rect(cr, pad, pad, kw, kh, 10.0);
    cr.set_source_rgba(pal.bg_card.r, pal.bg_card.g, pal.bg_card.b, 0.95);
    let _ = cr.fill();

    let glow = if bri == 0 {
        0.06
    } else {
        0.25 + (f64::from(bri) / 3.0) * 0.70
    };
    let (rr, gg, bb) = (
        f64::from(rgb[0]) / 255.0,
        f64::from(rgb[1]) / 255.0,
        f64::from(rgb[2]) / 255.0,
    );

    let cols = 14usize;
    let rows = 5usize;
    let gap = 3.0;
    let inset = 10.0;
    let key_w = ((kw - inset * 2.0 - gap * ((cols - 1) as f64)) / (cols as f64)).max(4.0);
    let key_h = ((kh - inset * 2.0 - gap * ((rows - 1) as f64)) / (rows as f64)).max(4.0);
    for r in 0..rows {
        for c in 0..cols {
            if r == rows - 1 && (4..=8).contains(&c) && c != 4 {
                continue;
            }
            let w_mult = if r == rows - 1 && c == 4 { 5.0 } else { 1.0 };
            let x = pad + inset + (c as f64) * (key_w + gap);
            let y = pad + inset + (r as f64) * (key_h + gap);
            let rect_w = key_w * w_mult + gap * (w_mult - 1.0);
            rounded_rect(cr, x, y, rect_w, key_h, 3.0);
            cr.set_source_rgba(rr, gg, bb, glow * 0.25);
            let _ = cr.fill();
            rounded_rect(cr, x, y, rect_w, key_h, 3.0);
            cr.set_source_rgba(rr, gg, bb, glow);
            cr.set_line_width(1.2);
            let _ = cr.stroke();
        }
    }
}

#[derive(Clone)]
pub struct ColorSwatch {
    area: gtk4::DrawingArea,
    rgb: Rc<RefCell<[u8; 3]>>,
}

impl ColorSwatch {
    pub fn new(initial: [u8; 3], size: i32) -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(size);
        area.set_content_height(size);
        area.set_valign(gtk4::Align::Center);
        let rgb = Rc::new(RefCell::new(initial));
        let r = Rc::clone(&rgb);
        area.set_draw_func(move |_, cr, w, h| {
            let [c0, c1, c2] = *r.borrow();
            rounded_rect(cr, 1.0, 1.0, (w as f64) - 2.0, (h as f64) - 2.0, 5.0);
            cr.set_source_rgb(
                f64::from(c0) / 255.0,
                f64::from(c1) / 255.0,
                f64::from(c2) / 255.0,
            );
            let _ = cr.fill();
        });
        Self { area, rgb }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn set_rgb(&self, rgb: [u8; 3]) {
        *self.rgb.borrow_mut() = rgb;
        if self.area.is_mapped() {
            self.area.queue_draw();
        }
    }
}

// -- 3. DiskUsageChart (Treemap + Sunburst Rings) --

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskChartMode {
    Treemap,
    Rings,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiskSliceItem {
    pub label: String,
    pub bytes: u64,
    pub is_dir: bool,
}

#[allow(clippy::type_complexity)]
struct DiskChartState {
    mode: DiskChartMode,
    items: Vec<DiskSliceItem>,
    rects: Vec<TreemapRect>,
    arcs: Vec<SunburstArc>,
    hovered: Option<usize>,
    on_select: Option<Box<dyn Fn(usize)>>,
}

#[derive(Clone)]
pub struct WeakDiskUsageChart {
    area: glib::WeakRef<gtk4::DrawingArea>,
    state: std::rc::Weak<RefCell<DiskChartState>>,
}

impl WeakDiskUsageChart {
    pub fn upgrade(&self) -> Option<DiskUsageChart> {
        Some(DiskUsageChart {
            area: self.area.upgrade()?,
            state: self.state.upgrade()?,
        })
    }
}

#[derive(Clone)]
pub struct DiskUsageChart {
    area: gtk4::DrawingArea,
    state: Rc<RefCell<DiskChartState>>,
}

impl DiskUsageChart {
    pub fn downgrade(&self) -> WeakDiskUsageChart {
        WeakDiskUsageChart {
            area: self.area.downgrade(),
            state: Rc::downgrade(&self.state),
        }
    }

    pub fn new(on_select: impl Fn(usize) + 'static) -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(240);
        area.set_content_height(240);
        area.set_hexpand(true);
        connect_style_redraw(&area);

        let state = Rc::new(RefCell::new(DiskChartState {
            mode: DiskChartMode::Treemap,
            items: Vec::new(),
            rects: Vec::new(),
            arcs: Vec::new(),
            hovered: None,
            on_select: Some(Box::new(on_select)),
        }));

        let motion = gtk4::EventControllerMotion::new();
        let st_m = Rc::clone(&state);
        motion.connect_motion(glib::clone!(
            #[weak]
            area,
            move |_, x, y| {
                let (w, h) = (area.width() as f64, area.height() as f64);
                let mut st = st_m.borrow_mut();
                let hit = hit_disk_chart(&st, x, y, w, h);
                if hit != st.hovered {
                    st.hovered = hit;
                    area.queue_draw();
                }
            }
        ));
        let st_l = Rc::clone(&state);
        motion.connect_leave(glib::clone!(
            #[weak]
            area,
            move |_| {
                st_l.borrow_mut().hovered = None;
                area.queue_draw();
            }
        ));
        area.add_controller(motion);

        let click = gtk4::GestureClick::new();
        let st_c = Rc::clone(&state);
        click.connect_released(glib::clone!(
            #[weak]
            area,
            move |_, _, x, y| {
                let (w, h) = (area.width() as f64, area.height() as f64);
                let st = st_c.borrow();
                if let Some(idx) = hit_disk_chart(&st, x, y, w, h) {
                    if let Some(cb) = &st.on_select {
                        cb(idx);
                    }
                }
            }
        ));
        area.add_controller(click);

        let st_d = Rc::clone(&state);
        area.set_draw_func(move |_, cr, w, h| {
            draw_disk_chart(cr, w as f64, h as f64, &mut st_d.borrow_mut());
        });

        Self { area, state }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn set_mode(&self, mode: DiskChartMode) {
        self.state.borrow_mut().mode = mode;
        self.area.queue_draw();
    }

    pub fn set_items(&self, items: Vec<DiskSliceItem>) {
        let mut st = self.state.borrow_mut();
        st.items = items;
        st.rects.clear();
        st.arcs.clear();
        st.hovered = None;
        self.area.queue_draw();
    }

    /// Release all cached items, rectangles, and arcs immediately when hidden/parked.
    pub fn clear(&self) {
        let mut st = self.state.borrow_mut();
        st.items.clear();
        st.rects.clear();
        st.arcs.clear();
        st.hovered = None;
    }
}

fn hit_disk_chart(st: &DiskChartState, x: f64, y: f64, w: f64, h: f64) -> Option<usize> {
    match st.mode {
        DiskChartMode::Treemap => st
            .rects
            .iter()
            .find(|r| x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h)
            .map(|r| r.index),
        DiskChartMode::Rings => {
            let dx = x - w * 0.5;
            let dy = y - h * 0.5;
            let rad = dx.hypot(dy);
            let mut ang = dy.atan2(dx);
            if ang < 0.0 {
                ang += std::f64::consts::TAU;
            }
            st.arcs
                .iter()
                .find(|a| {
                    rad >= a.inner_r && rad <= a.outer_r && ang >= a.start_rad && ang <= a.end_rad
                })
                .map(|a| a.index)
        }
    }
}

fn slice_color(idx: usize) -> Rgba {
    let pal = palette();
    let choices = [pal.fill, pal.slate, pal.sage, pal.gold, pal.mauve, pal.rose];
    choices[idx % choices.len()]
}

fn draw_disk_chart(cr: &cairo::Context, w: f64, h: f64, st: &mut DiskChartState) {
    let pal = palette();
    if st.items.is_empty() || w < 24.0 || h < 24.0 {
        let layout = new_layout(cr);
        layout.set_font_description(Some(&mono_font_desc(9.0, false)));
        layout.set_text("No directory breakdown");
        let (lw, lh) = layout.pixel_size();
        cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, pal.dim.a);
        cr.move_to((w - lw as f64) * 0.5, (h - lh as f64) * 0.5);
        pangocairo::functions::show_layout(cr, &layout);
        return;
    }
    let weights: Vec<f64> = st.items.iter().map(|i| i.bytes as f64).collect();
    let layout = new_layout(cr);
    layout.set_font_description(Some(&mono_font_desc(8.0, false)));

    match st.mode {
        DiskChartMode::Treemap => {
            st.rects = squarify_rects(&weights, 4.0, 4.0, (w - 8.0).max(4.0), (h - 8.0).max(4.0));
            for r in &st.rects {
                let col = slice_color(r.index);
                let hov = st.hovered == Some(r.index);
                let gap = 1.5;
                if r.w <= gap * 2.0 || r.h <= gap * 2.0 {
                    continue;
                }
                rounded_rect(
                    cr,
                    r.x + gap,
                    r.y + gap,
                    r.w - gap * 2.0,
                    r.h - gap * 2.0,
                    4.0,
                );
                cr.set_source_rgba(col.r, col.g, col.b, if hov { 0.96 } else { 0.80 });
                let _ = cr.fill();
                if r.w > 54.0 && r.h > 22.0 {
                    let ink = pick_contrast_ink((col.r, col.g, col.b));
                    layout.set_text(&st.items[r.index].label);
                    cr.set_source_rgb(ink.0, ink.1, ink.2);
                    cr.move_to(r.x + 6.0, r.y + 6.0);
                    pangocairo::functions::show_layout(cr, &layout);
                }
            }
        }
        DiskChartMode::Rings => {
            let outer = (w.min(h) * 0.45).max(20.0);
            let inner = outer * 0.45;
            let cx = w * 0.5;
            let cy = h * 0.5;
            st.arcs = sunburst_arcs(&weights, 0.0, std::f64::consts::TAU, inner, outer);
            for a in &st.arcs {
                let col = slice_color(a.index);
                let hov = st.hovered == Some(a.index);
                cr.new_path();
                cr.arc(cx, cy, a.outer_r, a.start_rad, a.end_rad);
                cr.arc_negative(cx, cy, a.inner_r, a.end_rad, a.start_rad);
                cr.close_path();
                cr.set_source_rgba(col.r, col.g, col.b, if hov { 0.96 } else { 0.82 });
                let _ = cr.fill();
            }
        }
    }
}

// -- 4. HistoryChart (3-band UPower history + keyboard cursor) --

struct HistoryChartState {
    series: PowerHistorySeries,
    cursor_idx: Option<usize>,
}

#[derive(Clone)]
pub struct HistoryChart {
    area: gtk4::DrawingArea,
    state: Rc<RefCell<HistoryChartState>>,
}

impl Default for HistoryChart {
    fn default() -> Self {
        Self::new()
    }
}

impl HistoryChart {
    pub fn new() -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(240);
        area.set_content_height(220);
        area.set_hexpand(true);
        area.set_focusable(true);
        area.set_has_tooltip(true);

        let state = Rc::new(RefCell::new(HistoryChartState {
            series: PowerHistorySeries::default(),
            cursor_idx: None,
        }));

        connect_style_redraw(&area);

        let keys = gtk4::EventControllerKey::new();
        let st_k = Rc::clone(&state);
        keys.connect_key_pressed(glib::clone!(
            #[weak]
            area,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                let mut st = st_k.borrow_mut();
                let len = st.series.percent.len();
                if len == 0 {
                    return gtk4::glib::Propagation::Proceed;
                }
                let cur = st.cursor_idx.unwrap_or(len - 1);
                let next = match key {
                    gdk::Key::Left => Some(cur.saturating_sub(1)),
                    gdk::Key::Right => Some((cur + 1).min(len - 1)),
                    gdk::Key::Home => Some(0),
                    gdk::Key::End => Some(len - 1),
                    gdk::Key::Escape => {
                        st.cursor_idx = None;
                        area.queue_draw();
                        return gtk4::glib::Propagation::Stop;
                    }
                    _ => None,
                };
                if let Some(i) = next {
                    st.cursor_idx = Some(i);
                    area.queue_draw();
                    gtk4::glib::Propagation::Stop
                } else {
                    gtk4::glib::Propagation::Proceed
                }
            }
        ));
        area.add_controller(keys);

        let st_d = Rc::clone(&state);
        area.set_draw_func(move |_, cr, w, h| {
            draw_history_chart(cr, w as f64, h as f64, &st_d.borrow());
        });

        Self { area, state }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn set_series(&self, series: PowerHistorySeries) {
        let mut st = self.state.borrow_mut();
        st.series = series;
        st.cursor_idx = None;
        self.area.queue_draw();
    }

    pub fn cursor_idx(&self) -> Option<usize> {
        self.state.borrow().cursor_idx
    }
}

fn draw_history_chart(cr: &cairo::Context, w: f64, h: f64, st: &HistoryChartState) {
    let pal = palette();
    if st.series.percent.is_empty() || w < 24.0 || h < 24.0 {
        let layout = new_layout(cr);
        layout.set_font_description(Some(&mono_font_desc(9.0, false)));
        layout.set_text("No power history recorded");
        let (lw, lh) = layout.pixel_size();
        cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, pal.dim.a);
        cr.move_to((w - lw as f64) * 0.5, (h - lh as f64) * 0.5);
        pangocairo::functions::show_layout(cr, &layout);
        return;
    }

    type HistoryBand<'a> = (
        &'a str,
        &'a [asusius_sys::upower::HistoryPoint],
        Rgba,
        Option<(f64, f64)>,
    );
    let bands: [HistoryBand<'_>; 3] = [
        ("Charge %", &st.series.percent, pal.line, Some((0.0, 100.0))),
        ("Power W", &st.series.watts, pal.gold, None),
        ("Voltage V", &st.series.voltage, pal.slate, None),
    ];

    let pl = 44.0;
    let pw = (w - pl - 8.0).max(10.0);
    let band_h = ((h - 16.0) / 3.0).max(20.0);
    let layout = new_layout(cr);
    layout.set_font_description(Some(&mono_font_desc(7.5, false)));

    let tmin = st.series.percent.first().map(|p| p.ts).unwrap_or(0.0);
    let tmax = st
        .series
        .percent
        .last()
        .map(|p| p.ts.max(tmin + 1.0))
        .unwrap_or(tmin + 1.0);

    for (bi, (title, pts, col, fixed)) in bands.iter().enumerate() {
        let top = 6.0 + (bi as f64) * band_h;
        let inner_h = (band_h - 10.0).max(8.0);
        layout.set_text(title);
        cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, pal.dim.a);
        cr.move_to(4.0, top + 2.0);
        pangocairo::functions::show_layout(cr, &layout);

        if pts.is_empty() {
            continue;
        }
        let (vmin, vmax) = fixed.unwrap_or_else(|| {
            let mut lo = f64::INFINITY;
            let mut hi = f64::NEG_INFINITY;
            for p in *pts {
                lo = lo.min(p.value);
                hi = hi.max(p.value);
            }
            if (hi - lo).abs() < 1e-6 {
                (lo - 1.0, hi + 1.0)
            } else {
                (lo, hi)
            }
        });
        let span_v = (vmax - vmin).max(1e-6);

        cr.set_source_rgba(col.r, col.g, col.b, 0.95);
        cr.set_line_width(1.6);
        for (i, pt) in pts.iter().enumerate() {
            let x = pl + ((pt.ts - tmin) / (tmax - tmin)).clamp(0.0, 1.0) * pw;
            let y = top + inner_h - ((pt.value - vmin) / span_v).clamp(0.0, 1.0) * inner_h;
            if i == 0 {
                cr.move_to(x, y);
            } else {
                cr.line_to(x, y);
            }
        }
        let _ = cr.stroke();
    }

    if let Some(ci) = st.cursor_idx.filter(|&i| i < st.series.percent.len()) {
        let t = st.series.percent[ci].ts;
        let x = pl + ((t - tmin) / (tmax - tmin)).clamp(0.0, 1.0) * pw;
        cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 0.85);
        cr.set_line_width(1.2);
        cr.move_to(x, 4.0);
        cr.line_to(x, h - 6.0);
        let _ = cr.stroke();
    }
}
