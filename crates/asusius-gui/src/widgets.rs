// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Custom interactive Cairo `DrawingArea`s (`FanCurveCanvas`, `KeyboardPreview`,
//! `EffectSwatch`, `PaletteSwatch`, `ColorSwatch`, `DiskUsageChart`, `HistoryChart`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Instant;

use asusius_core::models::{FanPoint, KbdEffect};
use asusius_sys::disk::DiskScanResult;
use asusius_sys::upower::{HistoryPoint, PowerHistorySeries};
use gtk4::cairo;
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::pango;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::chartmath::{nice_range, GAP_FACTOR};
use crate::charts::{legend_widget, rounded_rect};
use crate::palette::Rgba;
use crate::theme::{connect_style_redraw, is_dark, new_layout, palette, sans_font_desc};
use crate::viewmodels::{
    bubble_rect, clamp_fan_point, fmt_bytes, is_animated, nudge_fan_point,
    pick_contrast_ink_with_ratio, preview_colour, pwm_to_pct, squarify_rects, sunburst_arcs,
    temp_value, FanPreset, FrameGate, SunburstArc, TreemapRect, PALETTES,
};

pub const FAN_CURVE_KEYBOARD_HELP: &str =
    "Move between points with [ and ] (or , and .). Arrow keys nudge the selected point.";

// -- 1. FanCurveCanvas (8-point interactive drag + hover + bubble + keyboard) --

#[allow(clippy::type_complexity)]
struct FanCanvasState {
    points: [FanPoint; 8],
    saved_points: Option<[FanPoint; 8]>,
    selected: usize,
    hovered: Option<usize>,
    drag_idx: Option<usize>,
    live_temp_c: Option<f64>,
    temp_unit: String,
    enabled: bool,
    on_change: Option<Box<dyn Fn(&[FanPoint; 8])>>,
    on_select: Option<Box<dyn Fn(usize)>>,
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
        area.set_content_height(260);
        area.set_hexpand(true);
        area.set_focusable(true);
        area.set_focus_on_click(false);
        area.add_css_class("curve-canvas");
        area.set_accessible_role(gtk4::AccessibleRole::Slider);
        area.set_tooltip_text(Some(FAN_CURVE_KEYBOARD_HELP));

        let state = Rc::new(RefCell::new(FanCanvasState {
            points: FanPreset::Balanced.points(),
            saved_points: None,
            selected: 0,
            hovered: None,
            drag_idx: None,
            live_temp_c: None,
            temp_unit: "C".into(),
            enabled: true,
            on_change: Some(Box::new(on_change)),
            on_select: None,
        }));

        announce_fan_canvas(&area, &state.borrow());
        connect_style_redraw(&area);

        // Hover hit-testing & cursor feedback
        let motion = gtk4::EventControllerMotion::new();
        let st_m = Rc::clone(&state);
        motion.connect_motion(glib::clone!(
            #[weak]
            area,
            move |_, x, y| {
                let (w, h) = (area.width() as f64, area.height() as f64);
                let mut st = st_m.borrow_mut();
                let hit = hit_fan_point(&st.points, x, y, w, h, 16.0);
                if hit != st.hovered {
                    st.hovered = hit;
                    if st.drag_idx.is_none() {
                        area.set_cursor_from_name(hit.map(|_| "grab"));
                    }
                    area.queue_draw();
                }
            }
        ));
        let st_l = Rc::clone(&state);
        motion.connect_leave(glib::clone!(
            #[weak]
            area,
            move |_| {
                let mut st = st_l.borrow_mut();
                if st.hovered.take().is_some() {
                    if st.drag_idx.is_none() {
                        area.set_cursor_from_name(None);
                    }
                    area.queue_draw();
                }
            }
        ));
        area.add_controller(motion);

        // Drag controller
        let drag = gtk4::GestureDrag::new();
        let st_b = Rc::clone(&state);
        drag.connect_drag_begin(glib::clone!(
            #[weak]
            area,
            move |g, x, y| {
                let (w, h) = (area.width() as f64, area.height() as f64);
                let mut st = st_b.borrow_mut();
                if !st.enabled {
                    g.set_state(gtk4::EventSequenceState::Denied);
                    return;
                }
                let hit = hit_fan_point(&st.points, x, y, w, h, 24.0);
                if let Some(best) = hit {
                    st.selected = best;
                    st.drag_idx = Some(best);
                    area.set_cursor_from_name(Some("grabbing"));
                    announce_fan_canvas(&area, &st);
                    if let Some(cb) = st.on_select.as_ref() {
                        let sel = st.selected;
                        cb(sel);
                    }
                    area.queue_draw();
                } else {
                    g.set_state(gtk4::EventSequenceState::Denied);
                }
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
                if !st.enabled {
                    return;
                }
                if let Some(idx) = st.drag_idx {
                    let (temp, pwm) = px_to_fan_point(sx + dx, sy + dy, w, h);
                    clamp_fan_point(&mut st.points, idx, temp, pwm);
                    let copy = st.points;
                    announce_fan_canvas(&area, &st);
                    drop(st);
                    if let Some(cb) = st_u.borrow().on_change.as_ref() {
                        cb(&copy);
                    }
                    area.queue_draw();
                }
            }
        ));

        let st_e = Rc::clone(&state);
        drag.connect_drag_end(glib::clone!(
            #[weak]
            area,
            move |_, _, _| {
                let mut st = st_e.borrow_mut();
                st.drag_idx = None;
                area.set_cursor_from_name(st.hovered.map(|_| "grab"));
            }
        ));
        area.add_controller(drag);

        // Keyboard nudging: [, ], comma, period, arrows (+/-1C, +/-1% PWM)
        let keys = gtk4::EventControllerKey::new();
        let st_k = Rc::clone(&state);
        keys.connect_key_pressed(glib::clone!(
            #[weak]
            area,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                let mut st = st_k.borrow_mut();
                if !st.enabled {
                    return glib::Propagation::Proceed;
                }
                let idx = st.selected.min(7);
                let mut select_changed = false;
                let mut points_changed = false;
                match key {
                    gdk::Key::Left => {
                        nudge_fan_point(&mut st.points, idx, -1, 0);
                        points_changed = true;
                    }
                    gdk::Key::Right => {
                        nudge_fan_point(&mut st.points, idx, 1, 0);
                        points_changed = true;
                    }
                    gdk::Key::Up => {
                        let step = ((255.0_f64 / 100.0).round() as i64).max(2);
                        nudge_fan_point(&mut st.points, idx, 0, step);
                        points_changed = true;
                    }
                    gdk::Key::Down => {
                        let step = -((255.0_f64 / 100.0).round() as i64).max(2);
                        nudge_fan_point(&mut st.points, idx, 0, step);
                        points_changed = true;
                    }
                    gdk::Key::bracketleft | gdk::Key::Prior | gdk::Key::comma => {
                        st.selected = st.selected.saturating_sub(1);
                        select_changed = true;
                    }
                    gdk::Key::bracketright | gdk::Key::Next | gdk::Key::period => {
                        st.selected = (st.selected + 1).min(7);
                        select_changed = true;
                    }
                    _ => return glib::Propagation::Proceed,
                }
                announce_fan_canvas(&area, &st);
                let copy = st.points;
                let sel = st.selected;
                drop(st);
                if points_changed {
                    if let Some(cb) = st_k.borrow().on_change.as_ref() {
                        cb(&copy);
                    }
                }
                if select_changed {
                    if let Some(cb) = st_k.borrow().on_select.as_ref() {
                        cb(sel);
                    }
                }
                area.queue_draw();
                glib::Propagation::Stop
            }
        ));
        area.add_controller(keys);

        let st_destroy = Rc::clone(&state);
        area.connect_destroy(move |_| {
            let mut st = st_destroy.borrow_mut();
            st.on_change = None;
            st.on_select = None;
        });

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
        {
            let mut st = self.state.borrow_mut();
            st.points = pts;
            announce_fan_canvas(&self.area, &st);
        }
        self.area.queue_draw();
    }

    pub fn set_saved_points(&self, pts: Option<[FanPoint; 8]>) {
        self.state.borrow_mut().saved_points = pts;
        self.area.queue_draw();
    }

    pub fn set_temp_unit(&self, unit: &str) {
        self.state.borrow_mut().temp_unit = unit.to_string();
        if self.area.is_mapped() {
            self.area.queue_draw();
        }
    }

    pub fn points(&self) -> [FanPoint; 8] {
        self.state.borrow().points
    }

    pub fn set_selected(&self, idx: usize) {
        {
            let mut st = self.state.borrow_mut();
            st.selected = idx.min(7);
            announce_fan_canvas(&self.area, &st);
        }
        self.area.queue_draw();
    }

    pub fn selected(&self) -> usize {
        self.state.borrow().selected
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.state.borrow_mut().enabled = enabled;
        self.area.queue_draw();
    }

    pub fn set_on_change(&self, cb: impl Fn(&[FanPoint; 8]) + 'static) {
        self.state.borrow_mut().on_change = Some(Box::new(cb));
    }

    pub fn set_on_select(&self, cb: impl Fn(usize) + 'static) {
        self.state.borrow_mut().on_select = Some(Box::new(cb));
    }

    pub fn set_live_temp(&self, temp_c: Option<f64>) {
        self.state.borrow_mut().live_temp_c = temp_c;
        if self.area.is_mapped() {
            self.area.queue_draw();
        }
    }
}

fn announce_fan_canvas(area: &gtk4::DrawingArea, st: &FanCanvasState) {
    let pt = st.points[st.selected.min(7)];
    let label = format!(
        "Fan curve, point {} of 8, {}°C at {:.0}%",
        st.selected.min(7) + 1,
        pt.temp,
        pwm_to_pct(pt.pwm)
    );
    area.update_property(&[
        gtk4::accessible::Property::Label(&label),
        gtk4::accessible::Property::Description(FAN_CURVE_KEYBOARD_HELP),
    ]);
}

const FAN_MARGINS: (f64, f64, f64, f64) = (44.0, 14.0, 14.0, 26.0);

fn fan_point_to_px(pt: FanPoint, w: f64, h: f64) -> (f64, f64) {
    let (pl, pr, pt_m, pb) = FAN_MARGINS;
    let pw = (w - pl - pr).max(10.0);
    let ph = (h - pt_m - pb).max(10.0);
    let x = pl + (((pt.temp as f64) - 20.0) / 90.0).clamp(0.0, 1.0) * pw;
    let y = pt_m + ph - ((pt.pwm as f64) / 255.0).clamp(0.0, 1.0) * ph;
    (x, y)
}

fn px_to_fan_point(x: f64, y: f64, w: f64, h: f64) -> (i64, i64) {
    let (pl, pr, pt_m, pb) = FAN_MARGINS;
    let pw = (w - pl - pr).max(10.0);
    let ph = (h - pt_m - pb).max(10.0);
    let t = (20.0 + ((x - pl) / pw).clamp(0.0, 1.0) * 90.0).round() as i64;
    let p = ((1.0 - ((y - pt_m) / ph).clamp(0.0, 1.0)) * 255.0).round() as i64;
    (t, p)
}

fn hit_fan_point(
    points: &[FanPoint; 8],
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    max_dist: f64,
) -> Option<usize> {
    let mut best = None;
    let mut best_d = f64::INFINITY;
    for (idx, pt) in points.iter().enumerate() {
        let (px, py) = fan_point_to_px(*pt, w, h);
        let d = (px - x).hypot(py - y);
        if d < best_d {
            best_d = d;
            best = Some(idx);
        }
    }
    best.filter(|_| best_d <= max_dist)
}

fn draw_fan_curve(cr: &cairo::Context, w: f64, h: f64, st: &FanCanvasState) {
    let pal = palette();
    let dark = is_dark();
    let (pl, pr, pt_m, pb) = FAN_MARGINS;
    let pw = (w - pl - pr).max(10.0);
    let ph = (h - pt_m - pb).max(10.0);
    let layout = new_layout(cr);
    layout.set_font_description(Some(&sans_font_desc(9.0, false)));

    cr.set_line_width(1.0);
    for pct in [0, 25, 50, 75, 100] {
        let y = (pt_m + ph - (f64::from(pct) / 100.0) * ph).round() + 0.5;
        cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a);
        cr.move_to(pl, y);
        cr.line_to(pl + pw, y);
        let _ = cr.stroke();
        layout.set_text(&format!("{pct}%"));
        let (lw, lh) = layout.pixel_size();
        cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, pal.dim.a);
        cr.move_to(
            (pl - (lw as f64) - 6.0).round(),
            (y - (lh as f64) * 0.5).round(),
        );
        pangocairo::functions::show_layout(cr, &layout);
    }

    for temp_c in [20, 40, 60, 80, 100] {
        let x = (pl + ((f64::from(temp_c) - 20.0) / 90.0) * pw).round() + 0.5;
        cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a);
        cr.move_to(x, pt_m);
        cr.line_to(x, pt_m + ph);
        let _ = cr.stroke();
        let disp = temp_value(f64::from(temp_c), &st.temp_unit).round();
        layout.set_text(&format!("{disp:.0}°"));
        let (lw, _) = layout.pixel_size();
        cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, pal.dim.a);
        cr.move_to((x - (lw as f64) * 0.5).round(), (pt_m + ph + 6.0).round());
        pangocairo::functions::show_layout(cr, &layout);
    }

    if let Some(lt) = st.live_temp_c {
        let lx = (pl + ((lt - 20.0) / 90.0).clamp(0.0, 1.0) * pw).round() + 0.5;
        cr.set_dash(&[3.0, 4.0], 0.0);
        cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 0.85);
        cr.move_to(lx, pt_m);
        cr.line_to(lx, pt_m + ph);
        let _ = cr.stroke();
        cr.set_dash(&[], 0.0);

        let unit_sym = if st.temp_unit == "F" { "°F" } else { "°C" };
        let disp_t = temp_value(lt, &st.temp_unit).round();
        layout.set_font_description(Some(&sans_font_desc(9.0, true)));
        layout.set_text(&format!("{disp_t:.0} {unit_sym}"));
        let (tw, th) = layout.pixel_size();
        let (twf, thf) = (f64::from(tw), f64::from(th));
        let pad_x = 5.0;
        let bw = twf + pad_x * 2.0;
        let bh = thf + 4.0;
        let tx = (lx - bw * 0.5).clamp(pl + 2.0, (pl + pw - bw - 2.0).max(pl + 2.0));
        let ty = pt_m + 4.0;
        rounded_rect(cr, tx, ty, bw, bh, 4.0);
        cr.set_source_rgba(pal.bg_card.r, pal.bg_card.g, pal.bg_card.b, 0.90);
        let _ = cr.fill_preserve();
        cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 0.55);
        cr.set_line_width(1.0);
        let _ = cr.stroke();
        cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 1.0);
        cr.move_to((tx + pad_x).round(), (ty + 2.0).round());
        pangocairo::functions::show_layout(cr, &layout);
    }

    if let Some(saved) = st.saved_points {
        if saved != st.points {
            let spts: Vec<(f64, f64)> = saved.iter().map(|&p| fan_point_to_px(p, w, h)).collect();
            if let (Some(&(_, sy0)), Some(&(_, syl))) = (spts.first(), spts.last()) {
                cr.set_dash(&[5.0, 4.0], 0.0);
                cr.set_line_width(1.5);
                cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, 0.55);
                cr.move_to(pl, sy0);
                for &(x, y) in &spts {
                    cr.line_to(x, y);
                }
                cr.line_to(pl + pw, syl);
                let _ = cr.stroke();
                cr.set_dash(&[], 0.0);
            }
        }
    }

    let pts: Vec<(f64, f64)> = st
        .points
        .iter()
        .map(|&p| fan_point_to_px(p, w, h))
        .collect();
    if let (Some(&(_x0, y0)), Some(&(_xl, yl))) = (pts.first(), pts.last()) {
        // Horizontal extension to plot edges + vertical gradient fill under curve
        cr.move_to(pl, y0);
        for &(x, y) in &pts {
            cr.line_to(x, y);
        }
        cr.line_to(pl + pw, yl);
        cr.line_to(pl + pw, pt_m + ph);
        cr.line_to(pl, pt_m + ph);
        cr.close_path();

        let grad = cairo::LinearGradient::new(0.0, pt_m, 0.0, pt_m + ph);
        let base_a = if dark { 0.32 } else { 0.16 };
        let fill_a = if st.enabled { base_a } else { base_a * 0.4 };
        grad.add_color_stop_rgba(0.0, pal.fill.r, pal.fill.g, pal.fill.b, fill_a);
        grad.add_color_stop_rgba(1.0, pal.fill.r, pal.fill.g, pal.fill.b, 0.02);
        let _ = cr.set_source(&grad);
        let _ = cr.fill();

        let line = if st.enabled { pal.line } else { pal.dim };
        cr.set_line_width(2.2);
        cr.set_line_join(cairo::LineJoin::Round);
        cr.set_source_rgba(line.r, line.g, line.b, 1.0);
        cr.move_to(pl, y0);
        for &(x, y) in &pts {
            cr.line_to(x, y);
        }
        cr.line_to(pl + pw, yl);
        let _ = cr.stroke();
    }

    let line = if st.enabled { pal.line } else { pal.dim };
    for (idx, &(x, y)) in pts.iter().enumerate() {
        let is_sel = idx == st.selected;
        let is_hov = st.hovered == Some(idx);
        let rad = if is_sel {
            7.5
        } else if is_hov {
            6.5
        } else {
            5.2
        };
        cr.arc(x, y, rad, 0.0, TAU);
        if is_sel {
            cr.set_source_rgb(pal.gold.r, pal.gold.g, pal.gold.b);
        } else {
            cr.set_source_rgb(pal.point.r, pal.point.g, pal.point.b);
        }
        let _ = cr.fill_preserve();
        cr.set_line_width(if is_sel { 2.4 } else { 2.0 });
        let rim = if is_sel { pal.fg } else { line };
        cr.set_source_rgb(rim.r, rim.g, rim.b);
        let _ = cr.stroke();
    }

    if st.selected < pts.len() {
        let pt = st.points[st.selected];
        let (px, py) = pts[st.selected];
        layout.set_font_description(Some(&sans_font_desc(10.0, true)));
        let disp_pt = temp_value(pt.temp as f64, &st.temp_unit).round();
        layout.set_text(&format!("{disp_pt:.0}° · {:.0}%", pwm_to_pct(pt.pwm)));
        let (tw, th) = layout.pixel_size();
        let (twf, thf) = (f64::from(tw), f64::from(th));
        let (bx, by) = bubble_rect(px, py, twf, thf, pl, pt_m, pl + pw, pt_m + ph);
        let (bw, bh) = (twf + 12.0, thf + 8.0);
        rounded_rect(cr, bx, by, bw, bh, 7.0);
        cr.set_source_rgba(pal.fill.r, pal.fill.g, pal.fill.b, 0.96);
        let _ = cr.fill_preserve();
        cr.set_source_rgba(pal.line.r, pal.line.g, pal.line.b, 0.55);
        cr.set_line_width(1.0);
        let _ = cr.stroke();
        cr.set_source_rgb(1.0, 0.96, 0.95);
        cr.move_to((bx + 6.0).round(), (by + 4.0).round());
        pangocairo::functions::show_layout(cr, &layout);
    }
}

// -- 2. KeyboardPreview, EffectSwatch, PaletteSwatch, ColorSwatch --

#[derive(Clone, Copy)]
enum KeyTag {
    Plain,
    Esc,
    W,
    A,
    S,
    D,
    Spc,
    FnKey,
    Spacer,
}

impl KeyTag {
    fn is_wasd(self) -> bool {
        matches!(self, Self::W | Self::A | Self::S | Self::D)
    }

    fn label(self) -> Option<&'static str> {
        match self {
            Self::Esc => Some("ESC"),
            Self::W => Some("W"),
            Self::A => Some("A"),
            Self::S => Some("S"),
            Self::D => Some("D"),
            _ => None,
        }
    }
}

const ROW0: &[(f64, KeyTag)] = &[
    (1.2, KeyTag::Esc),
    (0.35, KeyTag::Spacer),
    (0.95, KeyTag::Plain),
    (0.95, KeyTag::Plain),
    (0.95, KeyTag::Plain),
    (0.95, KeyTag::Plain),
    (0.25, KeyTag::Spacer),
    (0.95, KeyTag::Plain),
    (0.95, KeyTag::Plain),
    (0.95, KeyTag::Plain),
    (0.95, KeyTag::Plain),
    (0.25, KeyTag::Spacer),
    (0.95, KeyTag::Plain),
    (0.95, KeyTag::Plain),
    (0.95, KeyTag::Plain),
    (0.95, KeyTag::Plain),
    (0.25, KeyTag::Spacer),
    (1.15, KeyTag::Plain),
];

const ROW1: &[(f64, KeyTag)] = &[
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (2.0, KeyTag::Plain),
];

const ROW2: &[(f64, KeyTag)] = &[
    (1.5, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::W),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.5, KeyTag::Plain),
];

const ROW3: &[(f64, KeyTag)] = &[
    (1.75, KeyTag::Plain),
    (1.0, KeyTag::A),
    (1.0, KeyTag::S),
    (1.0, KeyTag::D),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (2.25, KeyTag::Plain),
];

const ROW4: &[(f64, KeyTag)] = &[
    (2.25, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.75, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
];

const ROW5: &[(f64, KeyTag)] = &[
    (1.25, KeyTag::Plain),
    (1.0, KeyTag::FnKey),
    (1.0, KeyTag::Plain),
    (1.25, KeyTag::Plain),
    (5.5, KeyTag::Spc),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
    (1.0, KeyTag::Plain),
];

const KEY_SPEC: &[(f64, &[(f64, KeyTag)])] = &[
    (0.72, ROW0),
    (1.0, ROW1),
    (1.0, ROW2),
    (1.0, ROW3),
    (1.0, ROW4),
    (1.04, ROW5),
];

struct KeyCell {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    px: f64,
    py: f64,
    tag: KeyTag,
}

struct KbdPreviewState {
    effect: KbdEffect,
    brightness: u32,
    breathe: String,
    is_swatch: bool,
    force_preview: bool,
    gate: FrameGate,
    t0: Instant,
    timer: Option<glib::SourceId>,
    timer_ms: u32,
    root_signals: Vec<(gtk4::Window, glib::SignalHandlerId)>,
    geom: Option<((i32, i32), Vec<KeyCell>)>,
}

impl KbdPreviewState {
    fn shown(&self, area: &gtk4::DrawingArea) -> bool {
        if !area.is_mapped() {
            return false;
        }
        let Some(root) = area.root().and_then(|r| r.downcast::<gtk4::Window>().ok()) else {
            return false;
        };
        root.is_visible() && !root.is_suspended()
    }

    fn want_timer(&self, area: &gtk4::DrawingArea) -> bool {
        let lit = self.brightness > 0 || self.is_swatch;
        let anim_allowed = self.force_preview
            || gtk4::Settings::default().is_none_or(|s| s.is_gtk_enable_animations());
        self.shown(area)
            && lit
            && anim_allowed
            && is_animated(&self.effect)
            && !adw::StyleManager::default().is_high_contrast()
    }

    fn stop_timer(&mut self) {
        if let Some(id) = self.timer.take() {
            id.remove();
        }
        self.timer_ms = 0;
    }

    fn drop_root_signals(&mut self) {
        for (win, sid) in self.root_signals.drain(..) {
            win.disconnect(sid);
        }
    }
}

fn sync_kbd_timer(area: &gtk4::DrawingArea, state: &Rc<RefCell<KbdPreviewState>>) {
    let want = state.borrow().want_timer(area);
    let has_timer = state.borrow().timer.is_some();
    if want && !has_timer {
        area.queue_draw();
        arm_kbd_timer(area, state);
    } else if !want && has_timer {
        state.borrow_mut().stop_timer();
    }
}

fn arm_kbd_timer(area: &gtk4::DrawingArea, state: &Rc<RefCell<KbdPreviewState>>) {
    let ms = {
        let mut st = state.borrow_mut();
        st.stop_timer();
        let ms = (st.gate.interval() * 1000.0).round().clamp(16.0, 2000.0) as u32;
        st.timer_ms = ms;
        ms
    };
    let area_w = area.downgrade();
    let st_w = Rc::downgrade(state);
    let src_id =
        glib::timeout_add_local(std::time::Duration::from_millis(u64::from(ms)), move || {
            let (Some(a), Some(st_rc)) = (area_w.upgrade(), st_w.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            let now = st_rc.borrow().t0.elapsed().as_secs_f64();
            let due = st_rc.borrow_mut().gate.due(now);
            if due {
                a.queue_draw();
            }
            let target_ms = (st_rc.borrow().gate.interval() * 1000.0)
                .round()
                .clamp(16.0, 2000.0) as u32;
            if target_ms != st_rc.borrow().timer_ms {
                st_rc.borrow_mut().timer = None;
                arm_kbd_timer(&a, &st_rc);
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    state.borrow_mut().timer = Some(src_id);
}

#[derive(Clone)]
pub struct KeyboardPreview {
    area: gtk4::DrawingArea,
    state: Rc<RefCell<KbdPreviewState>>,
}

impl KeyboardPreview {
    pub fn new(width: i32, height: i32) -> Self {
        Self::new_inner(width.min(460), height.max(120), false)
    }

    pub fn new_swatch() -> Self {
        let sw = Self::new_inner(56, 28, true);
        sw.area.remove_css_class("kbd-preview");
        sw.area.set_hexpand(false);
        sw.area.set_valign(gtk4::Align::Center);
        sw
    }

    fn new_inner(width: i32, height: i32, is_swatch: bool) -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(width.clamp(28, 240));
        area.set_content_height(height);
        area.set_hexpand(!is_swatch);
        if !is_swatch {
            area.add_css_class("kbd-preview");
        }

        let state = Rc::new(RefCell::new(KbdPreviewState {
            effect: KbdEffect::default(),
            brightness: 3,
            breathe: "alternate".to_string(),
            is_swatch,
            force_preview: false,
            gate: FrameGate::default(),
            t0: Instant::now(),
            timer: None,
            timer_ms: 0,
            root_signals: Vec::new(),
            geom: None,
        }));

        connect_style_redraw(&area);

        let st_map = Rc::downgrade(&state);
        area.connect_map(move |a| {
            let Some(st_rc) = st_map.upgrade() else {
                return;
            };
            if let Some(root) = a.root().and_then(|r| r.downcast::<gtk4::Window>().ok()) {
                st_rc.borrow_mut().drop_root_signals();
                let a_w = a.downgrade();
                let s_w = Rc::downgrade(&st_rc);
                let sid_vis = root.connect_visible_notify(move |_| {
                    if let (Some(a), Some(s)) = (a_w.upgrade(), s_w.upgrade()) {
                        sync_kbd_timer(&a, &s);
                    }
                });
                let a_w2 = a.downgrade();
                let s_w2 = Rc::downgrade(&st_rc);
                let sid_susp = root.connect_suspended_notify(move |_| {
                    if let (Some(a), Some(s)) = (a_w2.upgrade(), s_w2.upgrade()) {
                        sync_kbd_timer(&a, &s);
                    }
                });
                let mut st = st_rc.borrow_mut();
                st.root_signals.push((root.clone(), sid_vis));
                st.root_signals.push((root, sid_susp));
            }
            a.queue_draw();
            sync_kbd_timer(a, &st_rc);
        });

        let st_unmap = Rc::downgrade(&state);
        area.connect_unmap(move |_| {
            if let Some(st_rc) = st_unmap.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.stop_timer();
                st.drop_root_signals();
            }
        });

        let st_dest = Rc::downgrade(&state);
        area.connect_destroy(move |_| {
            if let Some(st_rc) = st_dest.upgrade() {
                let mut st = st_rc.borrow_mut();
                st.stop_timer();
                st.drop_root_signals();
            }
        });

        let st_draw = Rc::clone(&state);
        area.set_draw_func(move |_, cr, w, h| {
            let t0 = Instant::now();
            let elapsed = st_draw.borrow().t0.elapsed().as_secs_f64();
            let mut st = st_draw.borrow_mut();
            if st.is_swatch {
                let bri = st.brightness.max(1);
                let col = preview_colour(&st.effect, elapsed, 0.0, bri, &st.breathe);
                rounded_rect(cr, 0.5, 0.5, (w as f64) - 1.0, (h as f64) - 1.0, 8.0);
                cr.set_source_rgb(col.0, col.1, col.2);
                let _ = cr.fill_preserve();
                cr.set_source_rgba(0.5, 0.5, 0.5, 0.35);
                cr.set_line_width(1.0);
                let _ = cr.stroke();
            } else {
                draw_staggered_kbd(cr, w, h, elapsed, &mut st);
            }
            st.gate.add_cost(t0.elapsed().as_secs_f64());
        });

        Self { area, state }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn set_rgb(&self, rgb: [u8; 3], brightness: u32) {
        let eff = {
            let mut cur = self.state.borrow().effect.clone();
            cur.colour1 = rgb;
            cur
        };
        let breathe = self.state.borrow().breathe.clone();
        self.set_effect(&eff, brightness, &breathe);
    }

    /// Override system reduced-motion setting when the user explicitly requests a live preview.
    pub fn set_force_preview(&self, force: bool) {
        {
            let mut st = self.state.borrow_mut();
            if st.force_preview == force {
                return;
            }
            st.force_preview = force;
        }
        self.area.queue_draw();
        sync_kbd_timer(&self.area, &self.state);
    }

    pub fn set_effect(&self, effect: &KbdEffect, brightness: u32, breathe: &str) {
        let bri = brightness.min(3);
        let changed = {
            let st = self.state.borrow();
            st.effect != *effect || st.brightness != bri || st.breathe != breathe
        };
        if !changed {
            return;
        }
        {
            let mut st = self.state.borrow_mut();
            st.effect = effect.clone();
            st.brightness = bri;
            st.breathe = breathe.to_string();
            st.gate.wake();
        }
        self.area.queue_draw();
        sync_kbd_timer(&self.area, &self.state);
    }
}

fn deck_bounds(w: i32, h: i32) -> (f64, f64, f64, f64) {
    let wf = (w as f64).max(40.0);
    let hf = (h as f64).max(40.0);
    let total_hr: f64 = KEY_SPEC.iter().map(|(hr, _)| *hr).sum();
    let target_aspect = 15.6 / total_hr.max(1.0);
    let deck_w = wf.min(hf * target_aspect);
    let deck_h = (deck_w / target_aspect).min(hf);
    let deck_x = (wf - deck_w) * 0.5;
    let deck_y = (hf - deck_h) * 0.5;
    (deck_x, deck_y, deck_w, deck_h)
}

fn ensure_key_geom(st: &mut KbdPreviewState, w: i32, h: i32) -> &[KeyCell] {
    if st.geom.as_ref().is_none_or(|g| g.0 != (w, h)) {
        let (dx, dy, wf, hf) = deck_bounds(w, h);
        let pad_x = if wf >= 380.0 { 14.0 } else { 10.0 };
        let pad_y = 12.0;
        let gap_x = if wf >= 420.0 { 4.0 } else { 2.5 };
        let gap_y = 4.0;
        let inner_w = (wf - 2.0 * pad_x).max(40.0);
        let inner_h = (hf - 2.0 * pad_y).max(40.0);
        let total_hr: f64 = KEY_SPEC.iter().map(|(hr, _)| *hr).sum();
        let unit_h = (inner_h - gap_y * ((KEY_SPEC.len() - 1) as f64)) / total_hr;

        let mut cells = Vec::new();
        let mut y = dy + pad_y;
        for &(hr, row) in KEY_SPEC {
            let kh = (unit_h * hr).max(4.0);
            let n_keys = row
                .iter()
                .filter(|(_, tag)| !matches!(tag, KeyTag::Spacer))
                .count();
            let n_gaps = n_keys.saturating_sub(1);
            let total_u: f64 = row.iter().map(|(u, _)| *u).sum();
            let unit_w = ((inner_w - (n_gaps as f64) * gap_x) / total_u).max(2.0);
            let mut x = dx + pad_x;
            for &(u, tag) in row {
                let ww = u * unit_w;
                if matches!(tag, KeyTag::Spacer) {
                    x += ww;
                } else {
                    cells.push(KeyCell {
                        x,
                        y,
                        w: ww,
                        h: kh,
                        px: (x - dx + ww * 0.5) / wf.max(1.0),
                        py: (y - dy + kh * 0.5) / hf.max(1.0),
                        tag,
                    });
                    x += ww + gap_x;
                }
            }
            y += kh + gap_y;
        }
        st.geom = Some(((w, h), cells));
    }
    &st.geom.as_ref().expect("geom initialized").1
}

fn draw_staggered_kbd(cr: &cairo::Context, w: i32, h: i32, elapsed: f64, st: &mut KbdPreviewState) {
    let (dx, dy, wf, hf) = deck_bounds(w, h);
    let dark = is_dark();

    // Outer brushed chassis + recessed tray well
    rounded_rect(cr, dx, dy, wf, hf, 14.0);
    if dark {
        cr.set_source_rgb(0.06, 0.048, 0.055);
    } else {
        cr.set_source_rgb(0.14, 0.11, 0.12);
    }
    let _ = cr.fill();

    rounded_rect(
        cr,
        dx + 0.5,
        dy + 0.5,
        (wf - 1.0).max(1.0),
        (hf - 1.0).max(1.0),
        14.0,
    );
    cr.set_source_rgba(1.0, 1.0, 1.0, if dark { 0.09 } else { 0.16 });
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    rounded_rect(
        cr,
        dx + 7.0,
        dy + 7.0,
        (wf - 14.0).max(10.0),
        (hf - 14.0).max(10.0),
        9.0,
    );
    if dark {
        cr.set_source_rgb(0.032, 0.026, 0.030);
    } else {
        cr.set_source_rgb(0.075, 0.058, 0.064);
    }
    let _ = cr.fill();

    let eff = st.effect.clone();
    let bri = st.brightness;
    let breathe = st.breathe.clone();
    let wave = eff.mode == 3;
    let vertical = matches!(eff.direction, 2 | 3);
    let flat = if wave {
        None
    } else {
        Some(preview_colour(&eff, elapsed, 0.0, bri, &breathe))
    };

    let cells = ensure_key_geom(st, w, h);
    let mut wave_cache: HashMap<i64, (f64, f64, f64)> = HashMap::new();
    let mut wasd_layout: Option<pango::Layout> = None;

    for cell in cells {
        let col = if let Some(c) = flat {
            c
        } else {
            let pos = if vertical { cell.py } else { cell.px };
            let key = (pos * 1000.0).round() as i64;
            *wave_cache
                .entry(key)
                .or_insert_with(|| preview_colour(&eff, elapsed, pos, bri, &breathe))
        };
        let glow = col.0.max(col.1).max(col.2);
        let rad = (cell.h * 0.28).min(cell.w * 0.25).min(4.2);

        if glow > 0.03 {
            // Soft outer halo diffusing onto the anodized well
            rounded_rect(
                cr,
                cell.x - 2.2,
                cell.y - 1.4,
                cell.w + 4.4,
                cell.h + 3.8,
                rad + 1.8,
            );
            cr.set_source_rgba(col.0, col.1, col.2, 0.16 * glow.min(1.0));
            let _ = cr.fill();

            rounded_rect(
                cr,
                cell.x - 1.0,
                cell.y - 0.6,
                cell.w + 2.0,
                cell.h + 2.0,
                rad + 0.9,
            );
            cr.set_source_rgba(col.0, col.1, col.2, 0.34 * glow.min(1.0));
            let _ = cr.fill();
        }

        rounded_rect(cr, cell.x, cell.y, cell.w, cell.h, rad);
        let (kr, kg, kb) = match cell.tag {
            KeyTag::Esc => (
                0.28 + col.0 * 0.64,
                0.09 + col.1 * 0.42,
                0.14 + col.2 * 0.48,
            ),
            t if t.is_wasd() => (
                0.16 + col.0 * 0.78,
                0.15 + col.1 * 0.78,
                0.16 + col.2 * 0.78,
            ),
            _ => (
                0.12 + col.0 * 0.72,
                0.11 + col.1 * 0.72,
                0.125 + col.2 * 0.72,
            ),
        };
        cr.set_source_rgb(kr, kg, kb);
        let _ = cr.fill_preserve();

        cr.set_line_width(if cell.tag.is_wasd() { 1.2 } else { 0.9 });
        if glow > 0.03 {
            cr.set_source_rgba(
                (0.28 + col.0 * 0.72).min(1.0),
                (0.26 + col.1 * 0.74).min(1.0),
                (0.28 + col.2 * 0.72).min(1.0),
                if cell.tag.is_wasd() { 0.88 } else { 0.64 },
            );
        } else {
            cr.set_source_rgba(1.0, 1.0, 1.0, if cell.tag.is_wasd() { 0.22 } else { 0.11 });
        }
        let _ = cr.stroke();

        // Top bevel catchlight
        if cell.w > 8.0 && cell.h > 8.0 {
            cr.move_to(cell.x + rad, cell.y + 1.2);
            cr.line_to(cell.x + cell.w - rad, cell.y + 1.2);
            cr.set_source_rgba(
                1.0,
                1.0,
                1.0,
                if glow > 0.3 {
                    0.28
                } else if cell.tag.is_wasd() {
                    0.14
                } else {
                    0.08
                },
            );
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        }

        if matches!(cell.tag, KeyTag::Spc) && glow > 0.02 {
            let bar_w = cell.w * 0.42;
            rounded_rect(
                cr,
                cell.x + (cell.w - bar_w) * 0.5,
                cell.y + cell.h * 0.40,
                bar_w,
                2.6,
                1.3,
            );
            cr.set_source_rgba(
                (col.0 + 0.25).min(1.0),
                (col.1 + 0.25).min(1.0),
                (col.2 + 0.25).min(1.0),
                0.96,
            );
            let _ = cr.fill();
        } else if let Some(lbl) = cell.tag.label() {
            if cell.w >= 11.0 && cell.h >= 8.0 {
                let is_multi = lbl.len() > 1;
                let lay = wasd_layout.get_or_insert_with(|| new_layout(cr));
                lay.set_font_description(Some(&sans_font_desc(
                    if is_multi { 6.0 } else { 7.5 },
                    true,
                )));
                lay.set_text(lbl);
                let (tw, th) = lay.pixel_size();
                let luma = 0.299 * kr + 0.587 * kg + 0.114 * kb;
                if luma > 0.56 {
                    cr.set_source_rgba(0.08, 0.06, 0.08, 0.90);
                } else {
                    cr.set_source_rgba(
                        (0.76 + col.0 * 0.24).min(1.0),
                        (0.74 + col.1 * 0.24).min(1.0),
                        (0.75 + col.2 * 0.24).min(1.0),
                        if glow > 0.05 { 0.95 } else { 0.62 },
                    );
                }
                cr.move_to(
                    (cell.x + (cell.w - f64::from(tw)) * 0.5).round(),
                    (cell.y + (cell.h - f64::from(th)) * 0.5 - 0.3).round(),
                );
                pangocairo::functions::show_layout(cr, lay);
            }
        }
    }
}

#[derive(Clone)]
pub struct EffectSwatch {
    inner: KeyboardPreview,
}

impl EffectSwatch {
    pub fn new() -> Self {
        Self {
            inner: KeyboardPreview::new_swatch(),
        }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        self.inner.widget()
    }

    pub fn set_effect(&self, effect: &KbdEffect, brightness: u32, breathe: &str) {
        self.inner.set_effect(effect, brightness, breathe);
    }
}

impl Default for EffectSwatch {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone)]
pub struct PaletteSwatch {
    area: gtk4::DrawingArea,
}

impl PaletteSwatch {
    pub fn new(a: [u8; 3], b: [u8; 3]) -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(30);
        area.set_content_height(20);
        area.set_draw_func(move |_, cr, w, h| {
            let (wf, hf) = (w as f64, h as f64);
            rounded_rect(cr, 0.5, 0.5, (wf - 1.0).max(1.0), (hf - 1.0).max(1.0), 5.0);
            let _ = cr.save();
            cr.clip_preserve();
            cr.set_source_rgb(
                f64::from(a[0]) / 255.0,
                f64::from(a[1]) / 255.0,
                f64::from(a[2]) / 255.0,
            );
            let _ = cr.fill();
            cr.move_to(wf, 0.0);
            cr.line_to(wf, hf);
            cr.line_to(0.0, hf);
            cr.close_path();
            cr.set_source_rgb(
                f64::from(b[0]) / 255.0,
                f64::from(b[1]) / 255.0,
                f64::from(b[2]) / 255.0,
            );
            let _ = cr.fill();
            let _ = cr.restore();
            rounded_rect(cr, 0.5, 0.5, (wf - 1.0).max(1.0), (hf - 1.0).max(1.0), 5.0);
            cr.set_source_rgba(0.5, 0.5, 0.5, 0.35);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        });
        Self { area }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }
}

pub fn palette_buttons(on_pick: impl Fn(usize) + 'static) -> gtk4::Box {
    let bx = gtk4::Box::new(gtk4::Orientation::Horizontal, 2);
    bx.set_valign(gtk4::Align::Center);
    let cb = Rc::new(on_pick);
    for (idx, &(name, a, b)) in PALETTES.iter().enumerate() {
        let swatch = PaletteSwatch::new(a, b);
        let btn = gtk4::Button::new();
        btn.set_child(Some(swatch.widget()));
        btn.set_tooltip_text(Some(name));
        btn.add_css_class("flat");
        btn.add_css_class("palette-button");
        btn.update_property(&[gtk4::accessible::Property::Label(&format!(
            "{name} palette"
        ))]);
        let cb_c = Rc::clone(&cb);
        btn.connect_clicked(move |_| cb_c(idx));
        bx.append(&btn);
    }
    bx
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

/// Visual power mood shared across Dashboard presets, Performance cards, and HeaderBar chips.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerMood {
    Quiet,
    Balanced,
    Performance,
}

impl PowerMood {
    pub fn from_profile(profile: Option<asusius_core::models::Profile>) -> Self {
        use asusius_core::models::Profile;
        match profile {
            Some(Profile::Quiet) => Self::Quiet,
            Some(Profile::Performance) => Self::Performance,
            Some(Profile::Balanced) | None => Self::Balanced,
        }
    }

    pub fn from_scenario(id: &str, profile: Option<asusius_core::models::Profile>) -> Self {
        match id {
            "quiet-study" => Self::Quiet,
            "docked-max" => Self::Performance,
            "balanced" => Self::Balanced,
            _ => Self::from_profile(profile),
        }
    }

    pub fn css_class(self) -> &'static str {
        match self {
            Self::Quiet => "mood-quiet",
            Self::Balanced => "mood-balanced",
            Self::Performance => "mood-performance",
        }
    }

    pub fn tone_class(self) -> &'static str {
        match self {
            Self::Quiet => "tone-quiet",
            Self::Balanced => "tone-balanced",
            Self::Performance => "tone-performance",
        }
    }

    pub fn icon_name(self) -> &'static str {
        match self {
            Self::Quiet => "weather-clear-night-symbolic",
            Self::Balanced => "power-profile-balanced-symbolic",
            Self::Performance => "power-profile-performance-symbolic",
        }
    }

    pub fn lit_bars(self) -> usize {
        match self {
            Self::Quiet => 1,
            Self::Balanced => 2,
            Self::Performance => 3,
        }
    }

    fn color(self) -> Rgba {
        let pal = palette();
        match self {
            Self::Quiet => pal.teal,
            Self::Balanced => pal.gold,
            Self::Performance => pal.line,
        }
    }
}

/// Compact 3-bar ascending Cairo power mood gauge (1/3 Teal, 2/3 Brass, 3/3 Bordeaux).
#[derive(Clone)]
pub struct PowerMoodGauge {
    area: gtk4::DrawingArea,
}

impl PowerMoodGauge {
    pub fn new(mood: PowerMood) -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(22);
        area.set_content_height(16);
        area.set_valign(gtk4::Align::Center);
        area.set_focusable(false);
        area.set_can_target(false);
        connect_style_redraw(&area);
        area.set_draw_func(move |_, cr, w, h| {
            let pal = palette();
            let (wf, hf) = (w as f64, h as f64);
            let bar_w = 4.5_f64.min((wf - 6.0) / 3.0).max(2.5);
            let gap = ((wf - bar_w * 3.0) / 2.0).max(1.5);
            let heights = [hf * 0.42, hf * 0.70, hf * 0.96];
            let lit = mood.lit_bars();
            let accent = mood.color();
            for (i, &bh) in heights.iter().enumerate() {
                let x = (i as f64) * (bar_w + gap);
                let y = hf - bh;
                rounded_rect(cr, x, y, bar_w, bh, 1.8);
                if i < lit {
                    cr.set_source_rgba(accent.r, accent.g, accent.b, 0.95);
                } else {
                    cr.set_source_rgba(pal.fg.r, pal.fg.g, pal.fg.b, 0.16);
                }
                let _ = cr.fill();
            }
        });
        Self { area }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }
}

/// Tiny Cairo spark-slope glyph showing a fan preset's actual 8-point curve profile.
#[derive(Clone)]
pub struct FanPresetCurveGlyph {
    area: gtk4::DrawingArea,
}

impl FanPresetCurveGlyph {
    pub fn new(preset: FanPreset) -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(28);
        area.set_content_height(16);
        area.set_valign(gtk4::Align::Center);
        area.set_focusable(false);
        area.set_can_target(false);
        connect_style_redraw(&area);
        let pts = preset.points();
        let mood = match preset {
            FanPreset::Silent | FanPreset::Cool => PowerMood::Quiet,
            FanPreset::Balanced => PowerMood::Balanced,
            FanPreset::Turbo => PowerMood::Performance,
        };
        area.set_draw_func(move |_, cr, w, h| {
            let (wf, hf) = (w as f64, h as f64);
            if wf < 8.0 || hf < 6.0 {
                return;
            }
            let pad = 1.5;
            let pw = wf - pad * 2.0;
            let ph = hf - pad * 2.0;
            let col = mood.color();

            // Subtle baseline
            cr.set_source_rgba(col.r, col.g, col.b, 0.18);
            cr.set_line_width(1.0);
            cr.move_to(pad, hf - pad);
            cr.line_to(wf - pad, hf - pad);
            let _ = cr.stroke();

            let map_pt = |p: &FanPoint| {
                let tx = ((p.temp - 20) as f64 / 90.0).clamp(0.0, 1.0);
                let py = (p.pwm as f64 / 255.0).clamp(0.0, 1.0);
                (pad + tx * pw, pad + (1.0 - py) * ph)
            };

            let (x0, y0) = map_pt(&pts[0]);
            cr.move_to(x0, hf - pad);
            cr.line_to(x0, y0);
            for p in &pts[1..] {
                let (x, y) = map_pt(p);
                cr.line_to(x, y);
            }
            let (xl, _) = map_pt(&pts[7]);
            cr.line_to(xl, hf - pad);
            cr.close_path();
            cr.set_source_rgba(col.r, col.g, col.b, 0.18);
            let _ = cr.fill();

            cr.move_to(x0, y0);
            for p in &pts[1..] {
                let (x, y) = map_pt(p);
                cr.line_to(x, y);
            }
            cr.set_source_rgba(col.r, col.g, col.b, 0.96);
            cr.set_line_width(1.75);
            cr.set_line_join(cairo::LineJoin::Round);
            cr.set_line_cap(cairo::LineCap::Round);
            let _ = cr.stroke();
        });
        Self { area }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }
}

// -- 3. DiskUsageChart (2-level nested Treemap + 6-ring hierarchical Sunburst) --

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

#[derive(Debug, Clone)]
struct NestTile {
    node_idx: usize,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    depth: usize,
    hue: usize,
}

#[derive(Debug, Clone)]
struct RingSeg {
    node_idx: usize,
    depth: usize,
    a0: f64,
    a1: f64,
    r_in: f64,
    r_out: f64,
    hue: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiskHit {
    Tile(usize),
    Seg(usize),
    Center,
}

const MAX_NEST_DEPTH: usize = 2;
const MAX_RINGS_DEPTH: usize = 6;
const MAX_TILES_PER_LEVEL: usize = 40;
const TILE_GAP: f64 = 1.5;
const RING_CENTER_FRAC: f64 = 0.27;
const MIN_WEDGE_RAD: f64 = 0.008;
const WEDGE_LABEL_SWEEP: f64 = 0.24;
const WEDGE_LABEL_THICK: f64 = 24.0;
const WCAG_AA: f64 = 4.5;

#[allow(clippy::type_complexity)]
struct DiskChartState {
    mode: DiskChartMode,
    // Legacy flat items mode
    items: Vec<DiskSliceItem>,
    rects: Vec<TreemapRect>,
    arcs: Vec<SunburstArc>,
    // Rich hierarchical scan mode
    tree: Option<Arc<DiskScanResult>>,
    view_idx: usize,
    apparent: bool,
    tiles: Vec<NestTile>,
    segs: Vec<RingSeg>,
    center: Option<(f64, f64, f64)>,
    geom_key: Option<(i32, i32, DiskChartMode, usize, bool, u64)>,
    serial: u64,
    hovered: Option<usize>,
    kb_sel: Option<usize>,
    sel: Option<usize>,
    on_select: Option<Box<dyn Fn(usize)>>,
    on_drill: Option<Box<dyn Fn(usize)>>,
    on_hover: Option<Box<dyn Fn(Option<usize>)>>,
    trash_allowed: Option<Box<dyn Fn(&DiskScanResult, usize) -> bool>>,
    trash_action: Option<Box<dyn Fn(usize)>>,
    popover: Option<gtk4::Popover>,
}

#[derive(Clone)]
pub struct WeakDiskUsageChart {
    area: glib::WeakRef<gtk4::DrawingArea>,
    state: Weak<RefCell<DiskChartState>>,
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
        area.set_content_height(248);
        area.set_hexpand(true);
        area.set_focusable(true);
        area.set_focus_on_click(false);
        area.add_css_class("disk-map");
        area.update_property(&[gtk4::accessible::Property::Label("Disk usage map")]);
        connect_style_redraw(&area);

        let state = Rc::new(RefCell::new(DiskChartState {
            mode: DiskChartMode::Treemap,
            items: Vec::new(),
            rects: Vec::new(),
            arcs: Vec::new(),
            tree: None,
            view_idx: 0,
            apparent: false,
            tiles: Vec::new(),
            segs: Vec::new(),
            center: None,
            geom_key: None,
            serial: 0,
            hovered: None,
            kb_sel: None,
            sel: None,
            on_select: Some(Box::new(on_select)),
            on_drill: None,
            on_hover: None,
            trash_allowed: None,
            trash_action: None,
            popover: None,
        }));

        // Hover & dynamic tooltip
        let motion = gtk4::EventControllerMotion::new();
        let st_m = Rc::clone(&state);
        motion.connect_motion(glib::clone!(
            #[weak]
            area,
            move |_, x, y| {
                let (w, h) = (area.width() as f64, area.height() as f64);
                let hit = {
                    let mut st = st_m.borrow_mut();
                    hit_disk_any(&mut st, x, y, w, h)
                };
                let idx = match hit {
                    Some(DiskHit::Tile(i)) | Some(DiskHit::Seg(i)) => Some(i),
                    _ => None,
                };
                let (changed, tip, hover_cb_idx) = {
                    let mut st = st_m.borrow_mut();
                    st.hovered = idx;
                    let eff = idx.or(st.kb_sel);
                    let changed = eff != st.sel;
                    st.sel = eff;
                    let tip = if changed {
                        idx.and_then(|i| disk_tooltip(&st, i))
                    } else {
                        None
                    };
                    (changed, tip, idx)
                };
                if changed {
                    if let Some(ref text) = tip {
                        area.set_tooltip_text(Some(text));
                    } else {
                        area.set_tooltip_text(None);
                    }
                    if let Some(cb) = st_m.borrow().on_hover.as_ref() {
                        cb(hover_cb_idx);
                    }
                    area.queue_draw();
                }
            }
        ));
        let st_l = Rc::clone(&state);
        motion.connect_leave(glib::clone!(
            #[weak]
            area,
            move |_| {
                let changed = {
                    let mut st = st_l.borrow_mut();
                    st.hovered = None;
                    let eff = st.kb_sel;
                    let c = eff != st.sel;
                    st.sel = eff;
                    c
                };
                area.set_tooltip_text(None);
                if changed {
                    if let Some(cb) = st_l.borrow().on_hover.as_ref() {
                        cb(None);
                    }
                    area.queue_draw();
                }
            }
        ));
        area.add_controller(motion);

        // Left / Middle / Right clicks
        let click = gtk4::GestureClick::new();
        click.set_button(0);
        let st_c = Rc::clone(&state);
        click.connect_pressed(glib::clone!(
            #[weak]
            area,
            move |gc, _, x, y| {
                let btn = gc.current_button();
                let (w, h) = (area.width() as f64, area.height() as f64);
                let hit = {
                    let mut st = st_c.borrow_mut();
                    hit_disk_any(&mut st, x, y, w, h)
                };
                if btn == 3 {
                    if let Some(DiskHit::Tile(i)) | Some(DiskHit::Seg(i)) = hit {
                        popup_disk_menu(&area, &st_c, x, y, i);
                    }
                    return;
                }
                if btn == 2 || matches!(hit, Some(DiskHit::Center)) {
                    let parent = {
                        let st = st_c.borrow();
                        st.tree
                            .as_ref()
                            .and_then(|t| t.nodes.get(st.view_idx))
                            .and_then(|n| n.parent_idx())
                    };
                    if let Some(p_idx) = parent {
                        set_disk_view(&area, &st_c, p_idx);
                    }
                    return;
                }
                if btn == 1 {
                    if let Some(DiskHit::Tile(i)) | Some(DiskHit::Seg(i)) = hit {
                        let has_tree = st_c.borrow().tree.is_some();
                        if has_tree {
                            let is_view = st_c.borrow().view_idx == i;
                            if !is_view {
                                set_disk_view(&area, &st_c, i);
                            }
                        } else if let Some(cb) = st_c.borrow().on_select.as_ref() {
                            cb(i);
                        }
                    }
                }
            }
        ));
        area.add_controller(click);

        // Keyboard navigation in tree mode
        let keys = gtk4::EventControllerKey::new();
        let st_k = Rc::clone(&state);
        keys.connect_key_pressed(glib::clone!(
            #[weak]
            area,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                let (siblings, kb, cur_view, parent) = {
                    let st = st_k.borrow();
                    let Some(ref tree) = st.tree else {
                        return glib::Propagation::Proceed;
                    };
                    let sibs = ordered_tree_children(tree, st.view_idx, st.apparent);
                    let parent = tree.nodes.get(st.view_idx).and_then(|n| n.parent_idx());
                    (sibs, st.kb_sel, st.view_idx, parent)
                };
                if siblings.is_empty() && key != gdk::Key::BackSpace {
                    return glib::Propagation::Proceed;
                }
                let pos = kb.and_then(|k| siblings.iter().position(|&c| c == k));
                match key {
                    gdk::Key::Right | gdk::Key::Down => {
                        let next_i = pos.map_or(0, |p| (p + 1).min(siblings.len() - 1));
                        let target = siblings[next_i];
                        {
                            let mut st = st_k.borrow_mut();
                            st.kb_sel = Some(target);
                            st.sel = Some(target);
                        }
                        if let Some(cb) = st_k.borrow().on_hover.as_ref() {
                            cb(Some(target));
                        }
                        area.queue_draw();
                        glib::Propagation::Stop
                    }
                    gdk::Key::Left | gdk::Key::Up => {
                        let next_i = pos.map_or(0, |p| p.saturating_sub(1));
                        let target = siblings[next_i];
                        {
                            let mut st = st_k.borrow_mut();
                            st.kb_sel = Some(target);
                            st.sel = Some(target);
                        }
                        if let Some(cb) = st_k.borrow().on_hover.as_ref() {
                            cb(Some(target));
                        }
                        area.queue_draw();
                        glib::Propagation::Stop
                    }
                    gdk::Key::Home => {
                        let target = siblings[0];
                        {
                            let mut st = st_k.borrow_mut();
                            st.kb_sel = Some(target);
                            st.sel = Some(target);
                        }
                        area.queue_draw();
                        glib::Propagation::Stop
                    }
                    gdk::Key::End => {
                        let target = *siblings.last().unwrap_or(&cur_view);
                        {
                            let mut st = st_k.borrow_mut();
                            st.kb_sel = Some(target);
                            st.sel = Some(target);
                        }
                        area.queue_draw();
                        glib::Propagation::Stop
                    }
                    gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter => {
                        if let Some(target) = kb.or_else(|| siblings.first().copied()) {
                            if target != cur_view {
                                set_disk_view(&area, &st_k, target);
                            }
                        }
                        glib::Propagation::Stop
                    }
                    gdk::Key::BackSpace => {
                        if let Some(p) = parent {
                            set_disk_view(&area, &st_k, p);
                            glib::Propagation::Stop
                        } else {
                            glib::Propagation::Proceed
                        }
                    }
                    gdk::Key::Escape => {
                        let mut st = st_k.borrow_mut();
                        if st.kb_sel.is_some() || st.sel.is_some() {
                            st.kb_sel = None;
                            st.sel = st.hovered;
                            area.queue_draw();
                        }
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            }
        ));
        area.add_controller(keys);

        let st_destroy = Rc::clone(&state);
        area.connect_destroy(move |_| {
            st_destroy.borrow_mut().on_select = None;
        });

        let st_u = Rc::downgrade(&state);
        area.connect_unrealize(move |_| {
            if let Some(st_rc) = st_u.upgrade() {
                if let Some(pop) = st_rc.borrow_mut().popover.take() {
                    pop.unparent();
                }
            }
        });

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
        {
            let mut st = self.state.borrow_mut();
            st.mode = mode;
            st.geom_key = None;
        }
        self.area.queue_draw();
    }

    pub fn set_items(&self, items: Vec<DiskSliceItem>) {
        {
            let mut st = self.state.borrow_mut();
            st.tree = None;
            st.items = items;
            st.rects.clear();
            st.arcs.clear();
            st.tiles.clear();
            st.segs.clear();
            st.hovered = None;
            st.sel = None;
            st.geom_key = None;
        }
        self.area.queue_draw();
    }

    pub fn set_tree(&self, tree: Arc<DiskScanResult>, view_idx: usize, apparent: bool) {
        {
            let mut st = self.state.borrow_mut();
            st.tree = Some(tree);
            st.view_idx = view_idx;
            st.apparent = apparent;
            st.serial = st.serial.wrapping_add(1);
            st.geom_key = None;
            st.hovered = None;
            st.kb_sel = None;
            st.sel = None;
        }
        self.area.queue_draw();
    }

    pub fn set_apparent(&self, apparent: bool) {
        {
            let mut st = self.state.borrow_mut();
            if st.apparent == apparent {
                return;
            }
            st.apparent = apparent;
            st.geom_key = None;
        }
        self.area.queue_draw();
    }

    pub fn drill(&self, view_idx: usize) {
        set_disk_view(&self.area, &self.state, view_idx);
    }

    pub fn up(&self) -> bool {
        let parent = {
            let st = self.state.borrow();
            st.tree
                .as_ref()
                .and_then(|t| t.nodes.get(st.view_idx))
                .and_then(|n| n.parent_idx())
        };
        if let Some(p) = parent {
            set_disk_view(&self.area, &self.state, p);
            true
        } else {
            false
        }
    }

    pub fn set_on_drill(&self, cb: impl Fn(usize) + 'static) {
        self.state.borrow_mut().on_drill = Some(Box::new(cb));
    }

    pub fn set_on_hover(&self, cb: impl Fn(Option<usize>) + 'static) {
        self.state.borrow_mut().on_hover = Some(Box::new(cb));
    }

    pub fn set_external_highlight(&self, idx: Option<usize>) {
        let changed = {
            let mut st = self.state.borrow_mut();
            let eff = idx.or(st.hovered).or(st.kb_sel);
            let c = eff != st.sel;
            st.sel = eff;
            c
        };
        if changed && self.area.is_mapped() {
            self.area.queue_draw();
        }
    }

    pub fn set_trash_handlers(
        &self,
        allowed: impl Fn(&DiskScanResult, usize) -> bool + 'static,
        action: impl Fn(usize) + 'static,
    ) {
        let mut st = self.state.borrow_mut();
        st.trash_allowed = Some(Box::new(allowed));
        st.trash_action = Some(Box::new(action));
    }

    /// Release all cached items, rectangles, and arcs immediately when hidden/parked.
    pub fn clear(&self) {
        let mut st = self.state.borrow_mut();
        st.items.clear();
        st.items.shrink_to_fit();
        st.tree = None;
        st.rects.clear();
        st.rects.shrink_to_fit();
        st.arcs.clear();
        st.arcs.shrink_to_fit();
        st.tiles.clear();
        st.tiles.shrink_to_fit();
        st.segs.clear();
        st.segs.shrink_to_fit();
        st.center = None;
        st.geom_key = None;
        st.hovered = None;
        st.kb_sel = None;
        st.sel = None;
        if let Some(pop) = st.popover.take() {
            pop.unparent();
        }
    }
}

fn set_disk_view(area: &gtk4::DrawingArea, state: &Rc<RefCell<DiskChartState>>, view_idx: usize) {
    {
        let mut st = state.borrow_mut();
        st.view_idx = view_idx;
        st.serial = st.serial.wrapping_add(1);
        st.geom_key = None;
        st.hovered = None;
        st.kb_sel = None;
        st.sel = None;
        st.tiles.clear();
        st.segs.clear();
        st.center = None;
    }
    area.queue_draw();
    if let Some(cb) = state.borrow().on_drill.as_ref() {
        cb(view_idx);
    }
    if let Some(cb) = state.borrow().on_select.as_ref() {
        cb(view_idx);
    }
}

fn node_size(tree: &DiskScanResult, idx: usize, apparent: bool) -> u64 {
    tree.nodes
        .get(idx)
        .map_or(0, |n| if apparent { n.apparent_size } else { n.size })
}

fn ordered_tree_children(tree: &DiskScanResult, idx: usize, apparent: bool) -> Vec<usize> {
    if idx >= tree.nodes.len() {
        return Vec::new();
    }
    let mut pairs: Vec<(usize, u64)> = tree
        .node_children(idx)
        .iter()
        .map(|&c| {
            let ci = c as usize;
            (ci, node_size(tree, ci, apparent))
        })
        .filter(|(_, sz)| *sz > 0)
        .collect();
    if apparent {
        pairs.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    }
    pairs
        .into_iter()
        .take(MAX_TILES_PER_LEVEL)
        .map(|(c, _)| c)
        .collect()
}

fn tile_header_height(depth: usize, w: f64, h: f64) -> f64 {
    match depth {
        0 => 0.0,
        1 => {
            if w >= 60.0 && h >= 44.0 {
                34.0
            } else if w >= 42.0 && h >= 22.0 {
                20.0
            } else {
                0.0
            }
        }
        _ => {
            if w >= 48.0 && h >= 32.0 {
                26.0
            } else if w >= 36.0 && h >= 18.0 {
                16.0
            } else {
                0.0
            }
        }
    }
}

fn ensure_tree_geom(st: &mut DiskChartState, w: f64, h: f64) {
    let Some(tree) = st.tree.clone() else {
        return;
    };
    let key = (
        w.round() as i32,
        h.round() as i32,
        st.mode,
        st.view_idx,
        st.apparent,
        st.serial,
    );
    if st.geom_key == Some(key) {
        return;
    }
    st.tiles.clear();
    st.segs.clear();
    st.center = None;
    match st.mode {
        DiskChartMode::Treemap => {
            nest_treemap_tiles(
                &tree,
                st.view_idx,
                0.0,
                0.0,
                w,
                h,
                0,
                0,
                st.apparent,
                &mut st.tiles,
            );
        }
        DiskChartMode::Rings => {
            let (segs, ctr) = build_rings_geom(&tree, st.view_idx, w, h, st.apparent);
            st.segs = segs;
            st.center = Some(ctr);
        }
    }
    st.geom_key = Some(key);
}

#[allow(clippy::too_many_arguments)]
fn nest_treemap_tiles(
    tree: &DiskScanResult,
    idx: usize,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    depth: usize,
    hue: usize,
    apparent: bool,
    out: &mut Vec<NestTile>,
) {
    if idx >= tree.nodes.len() {
        return;
    }
    out.push(NestTile {
        node_idx: idx,
        x,
        y,
        w,
        h,
        depth,
        hue,
    });
    if depth >= MAX_NEST_DEPTH || w.min(h) < 5.0 || out.len() >= 2048 {
        return;
    }
    let children = ordered_tree_children(tree, idx, apparent);
    if children.is_empty() {
        return;
    }
    let header = tile_header_height(depth, w, h);
    let top = y + header.max(TILE_GAP);
    let ix = x + TILE_GAP;
    let iw = (w - 2.0 * TILE_GAP).max(0.0);
    let ih = (h - header.max(TILE_GAP) - TILE_GAP).max(0.0);
    if iw <= 0.0 || ih <= 0.0 {
        return;
    }
    let mut sizes: Vec<f64> = children
        .iter()
        .map(|&c| node_size(tree, c, apparent) as f64)
        .collect();
    let mut indices: Vec<Option<usize>> = children.into_iter().map(Some).collect();
    let shown_sum: f64 = sizes.iter().sum();
    let own_sz = node_size(tree, idx, apparent) as f64;
    let unshown = (own_sz - shown_sum).max(0.0);
    if unshown > 0.5 {
        let insert_at = sizes
            .iter()
            .position(|&s| s < unshown)
            .unwrap_or(sizes.len());
        sizes.insert(insert_at, unshown);
        indices.insert(insert_at, None);
    }
    let rects = squarify_rects(&sizes, ix, top, iw, ih);
    for (slot_i, r) in rects.into_iter().enumerate() {
        let Some(child_opt) = indices.get(r.index).copied() else {
            continue;
        };
        let Some(child) = child_opt else {
            continue;
        };
        let child_hue = if depth > 0 { hue } else { slot_i % 6 };
        nest_treemap_tiles(
            tree,
            child,
            r.x,
            r.y,
            r.w,
            r.h,
            depth + 1,
            child_hue,
            apparent,
            out,
        );
    }
}

fn ring_depth(tree: &DiskScanResult, idx: usize, depth: usize, apparent: bool) -> usize {
    if depth >= MAX_RINGS_DEPTH {
        return depth;
    }
    let mut best = depth;
    for c in ordered_tree_children(tree, idx, apparent) {
        best = best.max(ring_depth(tree, c, depth + 1, apparent));
        if best >= MAX_RINGS_DEPTH {
            break;
        }
    }
    best
}

fn build_rings_geom(
    tree: &DiskScanResult,
    view_idx: usize,
    w: f64,
    h: f64,
    apparent: bool,
) -> (Vec<RingSeg>, (f64, f64, f64)) {
    let mut segs = Vec::new();
    let cx = w * 0.5;
    let cy = h * 0.5;
    let outer = (w.min(h) * 0.5 - 4.0).max(12.0);
    let center_r = outer * RING_CENTER_FRAC;
    let used = ring_depth(tree, view_idx, 0, apparent).max(1);
    let ring_t = (outer - center_r) / (used as f64);

    #[allow(clippy::too_many_arguments)]
    fn push_wedge(
        tree: &DiskScanResult,
        idx: usize,
        a0: f64,
        a1: f64,
        depth: usize,
        used: usize,
        center_r: f64,
        ring_t: f64,
        apparent: bool,
        segs: &mut Vec<RingSeg>,
    ) {
        if depth > used || segs.len() >= 2048 {
            return;
        }
        let pos = ordered_tree_children(tree, idx, apparent);
        if pos.is_empty() {
            return;
        }
        let total = node_size(tree, idx, apparent) as f64;
        if total <= 0.0 {
            return;
        }
        let span = a1 - a0;
        let r_in = center_r + ((depth - 1) as f64) * ring_t;
        let r_out = r_in + ring_t;
        let mut angle = a0;
        for (i, c) in pos.into_iter().enumerate() {
            if segs.len() >= 2048 {
                return;
            }
            let sweep = span * (node_size(tree, c, apparent) as f64) / total;
            let hue = i % 6;
            segs.push(RingSeg {
                node_idx: c,
                depth,
                a0: angle,
                a1: angle + sweep,
                r_in,
                r_out,
                hue,
            });
            push_wedge(
                tree,
                c,
                angle,
                angle + sweep,
                depth + 1,
                used,
                center_r,
                ring_t,
                apparent,
                segs,
            );
            angle += sweep;
        }
    }

    push_wedge(
        tree,
        view_idx,
        -FRAC_PI_2,
        1.5 * PI,
        1,
        used,
        center_r,
        ring_t,
        apparent,
        &mut segs,
    );
    (segs, (cx, cy, center_r))
}

fn hit_disk_any(st: &mut DiskChartState, x: f64, y: f64, w: f64, h: f64) -> Option<DiskHit> {
    if st.tree.is_some() {
        ensure_tree_geom(st, w, h);
        match st.mode {
            DiskChartMode::Treemap => {
                for t in st.tiles.iter().rev() {
                    if x >= t.x && x <= t.x + t.w && y >= t.y && y <= t.y + t.h {
                        return Some(DiskHit::Tile(t.node_idx));
                    }
                }
                None
            }
            DiskChartMode::Rings => {
                let (cx, cy, center_r) = st.center?;
                let dx = x - cx;
                let dy = y - cy;
                let rad = dx.hypot(dy);
                if rad <= center_r {
                    return Some(DiskHit::Center);
                }
                let mut ang = dy.atan2(dx);
                if ang < -FRAC_PI_2 {
                    ang += TAU;
                }
                for seg in st.segs.iter().rev() {
                    if rad >= seg.r_in && rad <= seg.r_out && ang >= seg.a0 && ang <= seg.a1 {
                        return Some(DiskHit::Seg(seg.node_idx));
                    }
                }
                None
            }
        }
    } else {
        match st.mode {
            DiskChartMode::Treemap => st
                .rects
                .iter()
                .find(|r| x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h)
                .map(|r| DiskHit::Tile(r.index)),
            DiskChartMode::Rings => {
                let dx = x - w * 0.5;
                let dy = y - h * 0.5;
                let rad = dx.hypot(dy);
                let mut ang = dy.atan2(dx);
                if ang < 0.0 {
                    ang += TAU;
                }
                st.arcs
                    .iter()
                    .find(|a| {
                        rad >= a.inner_r
                            && rad <= a.outer_r
                            && ang >= a.start_rad
                            && ang <= a.end_rad
                    })
                    .map(|a| DiskHit::Seg(a.index))
            }
        }
    }
}

fn disk_tooltip(st: &DiskChartState, idx: usize) -> Option<String> {
    if let Some(ref tree) = st.tree {
        let node = tree.nodes.get(idx)?;
        let raw = node_size(tree, idx, st.apparent);
        let mut lines = vec![tree.node_path(idx)];
        let mut size_line = fmt_bytes(raw);
        if let Some(pi) = node.parent_idx() {
            if pi < tree.nodes.len() {
                let psize = node_size(tree, pi, st.apparent);
                if psize > 0 {
                    let share = 100.0 * (raw as f64) / (psize as f64);
                    size_line = format!("{size_line} · {share:.0}% of {}", tree.node_name(pi));
                }
            }
        }
        lines.push(size_line);
        let item_word = if node.file_count == 1 {
            "item"
        } else {
            "items"
        };
        lines.push(format!("{} {item_word}", node.file_count));
        Some(lines.join("\n"))
    } else {
        st.items
            .get(idx)
            .map(|it| format!("{}\n{}", it.label, fmt_bytes(it.bytes)))
    }
}

fn popup_disk_menu(
    area: &gtk4::DrawingArea,
    state: &Rc<RefCell<DiskChartState>>,
    x: f64,
    y: f64,
    node_idx: usize,
) {
    let (path, trash_ok) = {
        let st = state.borrow();
        let Some(ref tree) = st.tree else {
            return;
        };
        if node_idx >= tree.nodes.len() {
            return;
        }
        let allowed = st.trash_allowed.as_ref().is_some_and(|f| f(tree, node_idx));
        (tree.node_path(node_idx), allowed)
    };

    let pop = {
        let mut st = state.borrow_mut();
        if let Some(existing) = st.popover.as_ref() {
            existing.set_child(None::<&gtk4::Widget>);
            existing.clone()
        } else {
            let p = gtk4::Popover::new();
            p.set_has_arrow(false);
            p.set_autohide(true);
            p.set_parent(area);
            st.popover = Some(p.clone());
            p
        }
    };

    let bx = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    bx.set_margin_top(4);
    bx.set_margin_bottom(4);

    let open_btn = gtk4::Button::with_label("Open in Files");
    open_btn.add_css_class("flat");
    let p_open = path.clone();
    let pop_w1 = pop.downgrade();
    open_btn.connect_clicked(move |_| {
        let uri = gio::File::for_path(&p_open).uri();
        let _ = gio::AppInfo::launch_default_for_uri(&uri, None::<&gio::AppLaunchContext>);
        if let Some(p) = pop_w1.upgrade() {
            p.popdown();
        }
    });
    bx.append(&open_btn);

    let copy_btn = gtk4::Button::with_label("Copy Path");
    copy_btn.add_css_class("flat");
    let p_copy = path;
    let pop_w2 = pop.downgrade();
    copy_btn.connect_clicked(move |_| {
        if let Some(disp) = gdk::Display::default() {
            disp.clipboard().set_text(&p_copy);
        }
        if let Some(p) = pop_w2.upgrade() {
            p.popdown();
        }
    });
    bx.append(&copy_btn);

    if state.borrow().trash_action.is_some() {
        let trash_btn = gtk4::Button::with_label("Move to Trash");
        trash_btn.add_css_class("flat");
        trash_btn.set_sensitive(trash_ok);
        if !trash_ok {
            trash_btn.set_tooltip_text(Some("Trash is unavailable for this folder."));
        }
        let st_t = Rc::downgrade(state);
        let pop_w3 = pop.downgrade();
        trash_btn.connect_clicked(move |_| {
            if let Some(st_rc) = st_t.upgrade() {
                if let Some(cb) = st_rc.borrow().trash_action.as_ref() {
                    cb(node_idx);
                }
            }
            if let Some(p) = pop_w3.upgrade() {
                p.popdown();
            }
        });
        bx.append(&trash_btn);
    }

    pop.set_child(Some(&bx));
    pop.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    pop.popup();
}

fn slice_color(idx: usize) -> Rgba {
    let pal = palette();
    let choices = [pal.line, pal.gold, pal.sage, pal.slate, pal.mauve, pal.rose];
    choices[idx % choices.len()]
}

fn blend_rgb(a: (f64, f64, f64), b: (f64, f64, f64), t: f64) -> (f64, f64, f64) {
    (
        b.0 + (a.0 - b.0) * t,
        b.1 + (a.1 - b.1) * t,
        b.2 + (a.2 - b.2) * t,
    )
}

fn tile_plate_rgb(bg: (f64, f64, f64), ink: (f64, f64, f64)) -> (f64, f64, f64) {
    let want = if ink.0 < 0.5 {
        (0.95, 0.92, 0.94)
    } else {
        (0.11, 0.08, 0.10)
    };
    blend_rgb(want, bg, 0.85)
}

fn draw_empty_disk(cr: &cairo::Context, w: f64, h: f64, title: &str, sub: Option<&str>) {
    let pal = palette();
    let lay = new_layout(cr);
    lay.set_font_description(Some(&sans_font_desc(10.0, false)));
    lay.set_width(((w - 32.0).max(10.0) * f64::from(pango::SCALE)) as i32);
    lay.set_text(title);
    let (lw, lh) = lay.pixel_size();
    cr.set_source_rgba(pal.line.r, pal.line.g, pal.line.b, 1.0);
    cr.move_to(
        ((w - f64::from(lw)) * 0.5).round(),
        ((h - f64::from(lh)) * 0.5 - if sub.is_some() { 6.0 } else { 0.0 }).round(),
    );
    pangocairo::functions::show_layout(cr, &lay);
    if let Some(sub_txt) = sub {
        let lay2 = new_layout(cr);
        lay2.set_font_description(Some(&sans_font_desc(8.5, false)));
        lay2.set_width(((w - 32.0).max(10.0) * f64::from(pango::SCALE)) as i32);
        lay2.set_wrap(pango::WrapMode::WordChar);
        lay2.set_text(sub_txt);
        let (sw, _) = lay2.pixel_size();
        cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, pal.dim.a);
        cr.move_to(
            ((w - f64::from(sw)) * 0.5).round(),
            ((h - f64::from(lh)) * 0.5 + f64::from(lh) + 8.0).round(),
        );
        pangocairo::functions::show_layout(cr, &lay2);
    }
}

fn draw_disk_chart(cr: &cairo::Context, w: f64, h: f64, st: &mut DiskChartState) {
    if w < 24.0 || h < 24.0 {
        return;
    }
    if st.tree.is_some() {
        ensure_tree_geom(st, w, h);
        match st.mode {
            DiskChartMode::Treemap => draw_tree_treemap(cr, w, h, st),
            DiskChartMode::Rings => draw_tree_rings(cr, st),
        }
        return;
    }

    if st.items.is_empty() {
        draw_empty_disk(cr, w, h, "Scan a folder to map its disk usage", None);
        return;
    }
    let weights: Vec<f64> = st.items.iter().map(|i| i.bytes as f64).collect();
    let layout = new_layout(cr);
    layout.set_font_description(Some(&sans_font_desc(8.0, false)));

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
                    let (ink, _) = pick_contrast_ink_with_ratio((col.r, col.g, col.b));
                    layout.set_text(&st.items[r.index].label);
                    cr.set_source_rgb(ink.0, ink.1, ink.2);
                    cr.move_to((r.x + 6.0).round(), (r.y + 6.0).round());
                    pangocairo::functions::show_layout(cr, &layout);
                }
            }
        }
        DiskChartMode::Rings => {
            let outer = (w.min(h) * 0.45).max(20.0);
            let inner = outer * 0.45;
            let cx = w * 0.5;
            let cy = h * 0.5;
            st.arcs = sunburst_arcs(&weights, 0.0, TAU, inner, outer);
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

pub fn treemap_blend_factor(depth: usize) -> f64 {
    if depth <= 1 {
        0.91
    } else {
        0.65
    }
}

fn draw_tree_treemap(cr: &cairo::Context, w: f64, h: f64, st: &DiskChartState) {
    let Some(ref tree) = st.tree else {
        return;
    };
    let pal = palette();
    let bg = (pal.bg_card.r, pal.bg_card.g, pal.bg_card.b);
    if st.tiles.len() <= 1 {
        let size = fmt_bytes(node_size(tree, st.view_idx, st.apparent));
        draw_empty_disk(
            cr,
            w,
            h,
            "No subfolders to map",
            Some(&format!("{size} in this folder")),
        );
        return;
    }

    for t in &st.tiles {
        if t.depth == 0 || t.w.min(t.h) < 2.0 {
            continue;
        }
        let col = slice_color(t.hue);
        let blended = blend_rgb((col.r, col.g, col.b), bg, treemap_blend_factor(t.depth));
        cr.set_source_rgb(blended.0, blended.1, blended.2);
        let rad = 2.0_f64.min(t.w * 0.25).min(t.h * 0.25).max(0.0);
        rounded_rect(
            cr,
            t.x + 1.0,
            t.y + 1.0,
            (t.w - 2.0).max(1.0),
            (t.h - 2.0).max(1.0),
            rad,
        );
        let _ = cr.fill();
    }

    let name_l = new_layout(cr);
    name_l.set_font_description(Some(&sans_font_desc(9.5, true)));
    name_l.set_single_paragraph_mode(true);
    name_l.set_ellipsize(pango::EllipsizeMode::End);

    let size_l = new_layout(cr);
    size_l.set_font_description(Some(&sans_font_desc(8.5, false)));
    size_l.set_single_paragraph_mode(true);
    size_l.set_ellipsize(pango::EllipsizeMode::End);

    for t in &st.tiles {
        let band = tile_header_height(t.depth, t.w, t.h);
        if band <= 0.0 {
            continue;
        }
        if t.node_idx >= tree.nodes.len() {
            continue;
        }
        let name = tree.node_name(t.node_idx);
        let col = slice_color(t.hue);
        let blended = blend_rgb((col.r, col.g, col.b), bg, treemap_blend_factor(t.depth));
        let (ink, contrast) = pick_contrast_ink_with_ratio(blended);
        let lx = t.x + 6.0;
        let ly = t.y + 4.0;
        let avail = ((t.w - 12.0).max(4.0) * f64::from(pango::SCALE)) as i32;
        name_l.set_width(avail);
        name_l.set_text(if name.is_empty() { "…" } else { name });
        size_l.set_width(avail);
        size_l.set_text(&fmt_bytes(node_size(tree, t.node_idx, st.apparent)));
        let (nw, nh) = name_l.pixel_size();
        let (sw, sh) = size_l.pixel_size();
        if f64::from(nh) > band - 6.0 {
            continue;
        }
        let show_size = f64::from(nh + sh) <= band - 6.0;
        let _ = cr.save();
        cr.rectangle(
            t.x + 2.0,
            t.y + 2.0,
            (t.w - 4.0).max(1.0),
            (band - 4.0).max(1.0),
        );
        cr.clip();
        if contrast < WCAG_AA {
            let pw = (if show_size { nw.max(sw) } else { nw }) as f64 + 8.0;
            let ph = (if show_size { nh + sh } else { nh }) as f64 + 2.0;
            let plate = tile_plate_rgb(blended, ink);
            cr.set_source_rgb(plate.0, plate.1, plate.2);
            rounded_rect(cr, lx - 4.0, ly - 2.0, pw, ph, 3.0);
            let _ = cr.fill();
        }
        cr.set_source_rgb(ink.0, ink.1, ink.2);
        cr.move_to(lx.round(), ly.round());
        pangocairo::functions::show_layout(cr, &name_l);
        if show_size {
            cr.move_to(lx.round(), (ly + f64::from(nh)).round());
            pangocairo::functions::show_layout(cr, &size_l);
        }
        let _ = cr.restore();
    }

    if let Some(sel) = st.sel {
        for t in &st.tiles {
            if t.node_idx == sel {
                cr.set_source_rgb(pal.gold.r, pal.gold.g, pal.gold.b);
                cr.set_line_width(2.0);
                rounded_rect(
                    cr,
                    t.x + 1.5,
                    t.y + 1.5,
                    (t.w - 3.0).max(1.0),
                    (t.h - 3.0).max(1.0),
                    2.0,
                );
                let _ = cr.stroke();
            }
        }
    }
}

fn draw_tree_rings(cr: &cairo::Context, st: &DiskChartState) {
    let Some(ref tree) = st.tree else {
        return;
    };
    let Some((cx, cy, center_r)) = st.center else {
        return;
    };
    let pal = palette();
    let bg = (pal.bg_card.r, pal.bg_card.g, pal.bg_card.b);

    for seg in &st.segs {
        if seg.a1 - seg.a0 < MIN_WEDGE_RAD {
            continue;
        }
        let col = slice_color(seg.hue);
        let alpha = (0.86 - 0.11 * (seg.depth.saturating_sub(1) as f64)).max(0.32);
        let r_in = seg.r_in + 0.5;
        let r_out = (seg.r_out - 0.5).max(r_in + 0.5);
        cr.new_path();
        cr.arc(cx, cy, r_out, seg.a0, seg.a1);
        cr.arc_negative(cx, cy, r_in, seg.a1, seg.a0);
        cr.close_path();
        cr.set_source_rgba(col.r, col.g, col.b, alpha);
        let _ = cr.fill_preserve();
        cr.set_source_rgb(bg.0, bg.1, bg.2);
        cr.set_line_width(1.2);
        let _ = cr.stroke();
    }

    // Depth-1 readable labels when wedge span is spacious enough
    let wl = new_layout(cr);
    wl.set_font_description(Some(&sans_font_desc(8.0, false)));
    wl.set_ellipsize(pango::EllipsizeMode::End);
    for seg in &st.segs {
        let sweep = seg.a1 - seg.a0;
        let thick = seg.r_out - seg.r_in;
        if seg.depth != 1 || sweep < WEDGE_LABEL_SWEEP || thick < WEDGE_LABEL_THICK {
            continue;
        }
        if seg.node_idx >= tree.nodes.len() {
            continue;
        }
        let mid = (seg.a0 + seg.a1) * 0.5;
        let mr = (seg.r_in + seg.r_out) * 0.5;
        let avail_w = (sweep * mr * 0.7).max(24.0);
        wl.set_width((avail_w * f64::from(pango::SCALE)) as i32);
        wl.set_text(tree.node_name(seg.node_idx));
        let (ww, wh) = wl.pixel_size();
        let tx = cx + mid.cos() * mr - f64::from(ww) * 0.5;
        let ty = cy + mid.sin() * mr - f64::from(wh) * 0.5;
        let col = slice_color(seg.hue);
        let blended = blend_rgb((col.r, col.g, col.b), bg, 0.86);
        let (ink, contrast) = pick_contrast_ink_with_ratio(blended);
        if contrast < WCAG_AA {
            let plate = tile_plate_rgb(blended, ink);
            cr.set_source_rgb(plate.0, plate.1, plate.2);
            rounded_rect(
                cr,
                tx - 3.0,
                ty - 1.0,
                f64::from(ww) + 6.0,
                f64::from(wh) + 2.0,
                3.0,
            );
            let _ = cr.fill();
        }
        cr.set_source_rgb(ink.0, ink.1, ink.2);
        cr.move_to(tx.round(), ty.round());
        pangocairo::functions::show_layout(cr, &wl);
    }

    // Center summary readout
    if st.view_idx < tree.nodes.len() {
        let avail = ((2.0 * center_r - 16.0).max(20.0) * f64::from(pango::SCALE)) as i32;
        let total_l = new_layout(cr);
        total_l.set_font_description(Some(&sans_font_desc(11.5, true)));
        total_l.set_ellipsize(pango::EllipsizeMode::End);
        total_l.set_width(avail);
        total_l.set_text(&fmt_bytes(node_size(tree, st.view_idx, st.apparent)));
        let (tw, th) = total_l.pixel_size();
        cr.set_source_rgb(pal.line.r, pal.line.g, pal.line.b);
        cr.move_to(
            (cx - f64::from(tw) * 0.5).round(),
            (cy - f64::from(th) * 0.5 - if center_r >= 44.0 { 7.0 } else { 0.0 }).round(),
        );
        pangocairo::functions::show_layout(cr, &total_l);
        if center_r >= 44.0 {
            let name_l = new_layout(cr);
            name_l.set_font_description(Some(&sans_font_desc(8.5, false)));
            name_l.set_ellipsize(pango::EllipsizeMode::End);
            name_l.set_width(avail);
            name_l.set_text(tree.node_name(st.view_idx));
            let (nw, _) = name_l.pixel_size();
            cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, pal.dim.a);
            cr.move_to(
                (cx - f64::from(nw) * 0.5).round(),
                (cy + f64::from(th) * 0.5 + 2.0).round(),
            );
            pangocairo::functions::show_layout(cr, &name_l);
        }
    }

    if let Some(sel) = st.sel {
        for seg in &st.segs {
            if seg.node_idx == sel {
                cr.new_path();
                cr.arc(cx, cy, seg.r_out, seg.a0, seg.a1);
                cr.arc_negative(cx, cy, seg.r_in, seg.a1, seg.a0);
                cr.close_path();
                cr.set_source_rgb(pal.gold.r, pal.gold.g, pal.gold.b);
                cr.set_line_width(2.0);
                let _ = cr.stroke();
            }
        }
    }
}

// -- 4. HistoryChart (3 stacked bands + state washes + gap-breaking + hover/kb tooltip) --

#[derive(Debug, Clone, PartialEq)]
pub struct HistoryStateBand {
    pub t0: f64,
    pub t1: f64,
    pub label: String,
    pub tint: (f64, f64, f64),
}

struct HistoryChartState {
    series: PowerHistorySeries,
    states: Vec<HistoryStateBand>,
    t_end: f64,
    span_s: f64,
    empty_text: String,
    empty: bool,
    plot_right: f64,
    kb_t: Option<f64>,
    hover_t: Option<f64>,
    cursor_idx: Option<usize>,
    sample_times: Vec<f64>,
    gap_step: [f64; 3],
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

const HC_TOP_PAD: f64 = 4.0;
const HC_STATE_H: f64 = 16.0;
const HC_BAND_GAP: f64 = 6.0;
const HC_TIME_H: f64 = 16.0;
const HC_LEFT_PAD: f64 = 6.0;
const HC_GUTTER: f64 = 42.0;

impl HistoryChart {
    pub fn new() -> Self {
        let area = gtk4::DrawingArea::new();
        area.set_content_width(240);
        area.set_content_height(184);
        area.set_hexpand(true);
        area.set_focusable(false);
        area.set_can_focus(false);
        area.set_focus_on_click(false);
        area.set_has_tooltip(true);
        area.add_css_class("chart");
        area.update_property(&[gtk4::accessible::Property::Label("Battery history chart")]);

        let state = Rc::new(RefCell::new(HistoryChartState {
            series: PowerHistorySeries::default(),
            states: Vec::new(),
            t_end: 0.0,
            span_s: 1.0,
            empty_text: "No power history recorded yet".to_string(),
            empty: true,
            plot_right: HC_LEFT_PAD + 100.0,
            kb_t: None,
            hover_t: None,
            cursor_idx: None,
            sample_times: Vec::new(),
            gap_step: [f64::INFINITY; 3],
        }));

        connect_style_redraw(&area);

        // Coalesced pointer hover vertical guide (zero allocs)
        let motion = gtk4::EventControllerMotion::new();
        let st_m = Rc::clone(&state);
        motion.connect_motion(glib::clone!(
            #[weak]
            area,
            move |_, x, _| {
                let changed = {
                    let mut st = st_m.borrow_mut();
                    if st.empty
                        || st.sample_times.is_empty()
                        || x < HC_LEFT_PAD
                        || x > st.plot_right
                    {
                        st.hover_t.take().is_some()
                    } else {
                        let t0 = st.t_end - st.span_s;
                        let width = (st.plot_right - HC_LEFT_PAD).max(1.0);
                        let raw = t0 + (x - HC_LEFT_PAD) * st.span_s / width;
                        let snapped = nearest_time(&st.sample_times, raw);
                        if st.hover_t != Some(snapped) {
                            st.hover_t = Some(snapped);
                            true
                        } else {
                            false
                        }
                    }
                };
                if changed {
                    area.queue_draw();
                }
            }
        ));
        let st_l = Rc::clone(&state);
        motion.connect_leave(glib::clone!(
            #[weak]
            area,
            move |_| {
                if st_l.borrow_mut().hover_t.take().is_some() {
                    area.queue_draw();
                }
            }
        ));
        area.add_controller(motion);

        // Native tooltip readout for pointer hover and keyboard cursor (uses cached sample_times)
        let st_t = Rc::clone(&state);
        area.connect_query_tooltip(move |_, x, _y, keyboard, tooltip| {
            let st = st_t.borrow();
            if st.empty || st.sample_times.is_empty() {
                return false;
            }
            if !keyboard && (f64::from(x) < HC_LEFT_PAD || f64::from(x) > st.plot_right) {
                return false;
            }
            let t0 = st.t_end - st.span_s;
            let width = (st.plot_right - HC_LEFT_PAD).max(1.0);
            let target_t = if keyboard {
                st.kb_t
                    .unwrap_or_else(|| *st.sample_times.last().unwrap_or(&st.t_end))
            } else {
                let raw = t0 + (f64::from(x) - HC_LEFT_PAD) * st.span_s / width;
                let nearest = nearest_time(&st.sample_times, raw);
                if (nearest - raw).abs() > st.span_s * 10.0 / width {
                    return false;
                }
                nearest
            };
            let snapped = nearest_time(&st.sample_times, target_t);
            let text = format_history_tooltip(&st.series, snapped);
            tooltip.set_text(Some(&text));
            true
        });

        let keys = gtk4::EventControllerKey::new();
        let st_k = Rc::clone(&state);
        keys.connect_key_pressed(glib::clone!(
            #[weak]
            area,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                let mut st = st_k.borrow_mut();
                if st.empty {
                    return glib::Propagation::Proceed;
                }
                let t0 = st.t_end - st.span_s;
                let times = collect_sample_times(&st.series, t0, st.t_end);
                if times.is_empty() {
                    return glib::Propagation::Proceed;
                }
                match key {
                    gdk::Key::Escape => {
                        if st.kb_t.take().is_none() {
                            return glib::Propagation::Proceed;
                        }
                        st.cursor_idx = None;
                    }
                    gdk::Key::Home => {
                        st.kb_t = Some(times[0]);
                        st.cursor_idx = Some(0);
                    }
                    gdk::Key::End => {
                        let last = times.len() - 1;
                        st.kb_t = Some(times[last]);
                        st.cursor_idx = Some(last);
                    }
                    gdk::Key::Left | gdk::Key::Right => {
                        let step: isize = if key == gdk::Key::Left { -1 } else { 1 };
                        let cur_i = st
                            .kb_t
                            .map(|kt| nearest_time_idx(&times, kt))
                            .unwrap_or(if step < 0 { times.len() - 1 } else { 0 });
                        let next_i =
                            (cur_i as isize + step).clamp(0, (times.len() - 1) as isize) as usize;
                        st.kb_t = Some(times[next_i]);
                        st.cursor_idx = Some(next_i);
                    }
                    _ => return glib::Propagation::Proceed,
                }
                drop(st);
                area.queue_draw();
                area.trigger_tooltip_query();
                glib::Propagation::Stop
            }
        ));
        area.add_controller(keys);

        let st_d = Rc::clone(&state);
        area.set_draw_func(move |_, cr, w, h| {
            draw_history_chart(cr, w as f64, h as f64, &mut st_d.borrow_mut());
        });

        Self { area, state }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn set_series(&self, series: PowerHistorySeries) {
        let mut tmin = f64::INFINITY;
        let mut tmax = f64::NEG_INFINITY;
        for pt in series
            .percent
            .iter()
            .chain(series.watts.iter())
            .chain(series.voltage.iter())
        {
            if pt.ts.is_finite() && pt.value.is_finite() {
                tmin = tmin.min(pt.ts);
                tmax = tmax.max(pt.ts);
            }
        }
        let (t_end, span_s) = if tmin.is_finite() && tmax.is_finite() {
            (tmax, (tmax - tmin).max(60.0))
        } else {
            (0.0, 1.0)
        };
        let states = derive_state_bands(&series);
        self.set_data(t_end, span_s, series, states);
    }

    pub fn set_data(
        &self,
        t_end: f64,
        span_s: f64,
        series: PowerHistorySeries,
        states: Vec<HistoryStateBand>,
    ) {
        let has_pts = [&series.percent, &series.watts, &series.voltage]
            .iter()
            .any(|v| v.iter().any(|p| p.value.is_finite()));
        let states = if states.is_empty() && has_pts {
            derive_state_bands(&series)
        } else {
            states
        };
        let span = span_s.max(1.0);
        let limit = (span / 10.0).clamp(120.0, 7200.0);
        {
            let mut st = self.state.borrow_mut();
            st.t_end = t_end;
            st.span_s = span;
            st.gap_step = [
                compute_gap_step(&series.percent).min(limit),
                compute_gap_step(&series.watts).min(limit),
                compute_gap_step(&series.voltage).min(limit),
            ];
            st.series = series;
            st.states = states;
            st.empty = !has_pts;
            st.sample_times = collect_sample_times(&st.series, t_end - span, t_end);
            if st.empty || st.kb_t.is_some_and(|t| t < t_end - span || t > t_end) {
                st.kb_t = None;
                st.cursor_idx = None;
            }
            if st.empty {
                st.hover_t = None;
            }
            self.area.set_focusable(!st.empty);
            self.area.set_can_focus(!st.empty);
        }
        self.area.queue_draw();
    }

    pub fn set_empty_text(&self, text: &str) {
        {
            let mut st = self.state.borrow_mut();
            st.empty_text = text.to_string();
            st.empty = true;
            st.kb_t = None;
            st.cursor_idx = None;
            self.area.set_focusable(false);
            self.area.set_can_focus(false);
        }
        self.area.queue_draw();
    }

    pub fn cursor_idx(&self) -> Option<usize> {
        self.state.borrow().cursor_idx
    }

    pub fn legend_widget(&self) -> gtk4::Widget {
        legend_widget(&[
            ("Charge %", "primary", None),
            ("Power W", "gold", None),
            ("Voltage V", "sage", None),
        ])
        .upcast()
    }
}

fn derive_state_bands(series: &PowerHistorySeries) -> Vec<HistoryStateBand> {
    let pal = palette();
    let pts = if !series.percent.is_empty() {
        &series.percent
    } else if !series.watts.is_empty() {
        &series.watts
    } else {
        &series.voltage
    };
    if pts.len() < 2 {
        return Vec::new();
    }
    let label_tint = |s: u32| -> Option<(&'static str, (f64, f64, f64))> {
        match s {
            1 => Some(("Charging", (pal.sage.r, pal.sage.g, pal.sage.b))),
            2 => Some(("Discharging", (pal.line.r, pal.line.g, pal.line.b))),
            4 => Some(("Full", (pal.gold.r, pal.gold.g, pal.gold.b))),
            _ => None,
        }
    };
    let mut out = Vec::new();
    let mut cur_start = pts[0].ts;
    let mut cur_state = pts[0].state;
    let mut prev_ts = pts[0].ts;
    for pt in &pts[1..] {
        if pt.state != cur_state || (pt.ts - prev_ts) > 1800.0 {
            if let Some((lbl, tint)) = label_tint(cur_state) {
                if prev_ts > cur_start {
                    out.push(HistoryStateBand {
                        t0: cur_start,
                        t1: pt.ts,
                        label: lbl.to_string(),
                        tint,
                    });
                }
            }
            cur_start = pt.ts;
            cur_state = pt.state;
        }
        prev_ts = pt.ts;
    }
    if let Some((lbl, tint)) = label_tint(cur_state) {
        if prev_ts > cur_start {
            out.push(HistoryStateBand {
                t0: cur_start,
                t1: prev_ts,
                label: lbl.to_string(),
                tint,
            });
        }
    }
    out
}

fn compute_gap_step(pts: &[HistoryPoint]) -> f64 {
    if pts.len() < 2 {
        return f64::INFINITY;
    }
    let mut steps: Vec<f64> = pts
        .windows(2)
        .filter_map(|w| {
            let dt = w[1].ts - w[0].ts;
            (dt > 0.0 && dt.is_finite()).then_some(dt)
        })
        .collect();
    if steps.is_empty() {
        return f64::INFINITY;
    }
    steps.sort_by(|a, b| a.total_cmp(b));
    steps[steps.len() / 2] * GAP_FACTOR
}

fn collect_sample_times(series: &PowerHistorySeries, t0: f64, t1: f64) -> Vec<f64> {
    let mut out: Vec<f64> = series
        .percent
        .iter()
        .chain(series.watts.iter())
        .chain(series.voltage.iter())
        .filter(|p| p.ts >= t0 && p.ts <= t1 && p.value.is_finite())
        .map(|p| p.ts)
        .collect();
    out.sort_by(|a, b| a.total_cmp(b));
    out.dedup_by(|a, b| (*a - *b).abs() < 0.01);
    out
}

fn nearest_time(times: &[f64], target: f64) -> f64 {
    times[nearest_time_idx(times, target)]
}

fn nearest_time_idx(times: &[f64], target: f64) -> usize {
    let mut best = 0usize;
    let mut best_d = f64::INFINITY;
    for (i, &t) in times.iter().enumerate() {
        let d = (t - target).abs();
        if d < best_d {
            best_d = d;
            best = i;
        }
    }
    best
}

fn nearest_val(pts: &[HistoryPoint], target: f64) -> Option<f64> {
    pts.iter()
        .filter(|p| p.value.is_finite() && (p.ts - target).abs() <= 15.0)
        .min_by(|a, b| (a.ts - target).abs().total_cmp(&(b.ts - target).abs()))
        .map(|p| p.value)
}

fn fmt_axis_num(v: f64, unit: &str) -> String {
    let mut s = format!("{v:.2}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    format!("{s}{unit}")
}

fn fmt_clock(ts: f64, span_s: f64) -> String {
    let Ok(dt) = glib::DateTime::from_unix_local(ts.round() as i64) else {
        return "–".to_string();
    };
    let fmt = if span_s >= 48.0 * 3600.0 {
        "%d %b %H:%M"
    } else {
        "%H:%M"
    };
    dt.format(fmt)
        .map(|s| s.to_string())
        .unwrap_or_else(|_| "–".to_string())
}

fn format_history_tooltip(series: &PowerHistorySeries, t: f64) -> String {
    let header = glib::DateTime::from_unix_local(t.round() as i64)
        .ok()
        .and_then(|dt| dt.format("%d %b %H:%M:%S").ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("{t:.0}s"));
    let mut lines = vec![header];
    if let Some(p) = nearest_val(&series.percent, t) {
        lines.push(format!("Charge · {}", fmt_axis_num(p, "%")));
    }
    if let Some(w) = nearest_val(&series.watts, t) {
        lines.push(format!("Power · {}", fmt_axis_num(w, " W")));
    }
    if let Some(v) = nearest_val(&series.voltage, t) {
        lines.push(format!("Voltage · {}", fmt_axis_num(v, " V")));
    }
    lines.join("\n")
}

fn band_axis_range(key_idx: usize, pts: &[HistoryPoint]) -> Option<(f64, f64)> {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for p in pts {
        if p.value.is_finite() {
            lo = lo.min(p.value);
            hi = hi.max(p.value);
        }
    }
    if !lo.is_finite() || !hi.is_finite() {
        return None;
    }
    match key_idx {
        0 => Some((0.0, 100.0)),
        1 => {
            let a = if lo < 0.0 {
                -nice_range(0.0, -lo, Some(0.0), 1.0, 1).1
            } else {
                0.0
            };
            let b = if hi > 0.0 || lo >= 0.0 {
                nice_range(0.0, hi.max(1.0), Some(0.0), 1.0, 2).1
            } else {
                0.0
            };
            Some((a, b))
        }
        _ => {
            let pad = ((hi - lo) * 0.15).max(0.05);
            let (a, b, _) = nice_range(lo - pad, hi + pad, None, 0.5, 2);
            Some((a, b))
        }
    }
}

fn draw_history_chart(cr: &cairo::Context, w: f64, h: f64, st: &mut HistoryChartState) {
    if w < 24.0 || h < 24.0 {
        return;
    }
    let pal = palette();
    let dark = is_dark();
    let layout = new_layout(cr);
    layout.set_font_description(Some(&sans_font_desc(9.0, false)));

    if st.empty {
        layout.set_text(if st.empty_text.is_empty() {
            "No power history recorded yet"
        } else {
            &st.empty_text
        });
        let (tw, th) = layout.pixel_size();
        cr.set_source_rgba(
            pal.dim.r,
            pal.dim.g,
            pal.dim.b,
            if dark { 0.72 } else { 0.85 },
        );
        cr.move_to(
            ((w - f64::from(tw)) * 0.5).round(),
            ((h - f64::from(th)) * 0.5).round(),
        );
        pangocairo::functions::show_layout(cr, &layout);
        return;
    }

    type BandSpec<'a> = (
        &'a [HistoryPoint],
        Rgba,
        Option<&'a str>,
        Option<&'a str>,
        &'a str,
        f64,
    );
    let bands: [BandSpec<'_>; 3] = [
        (
            &st.series.percent,
            pal.line,
            Some("100%"),
            Some("0%"),
            "%",
            st.gap_step[0],
        ),
        (&st.series.watts, pal.gold, None, None, " W", st.gap_step[1]),
        (
            &st.series.voltage,
            pal.sage,
            None,
            None,
            " V",
            st.gap_step[2],
        ),
    ];

    let axes: [Option<(f64, f64)>; 3] = [
        band_axis_range(0, &st.series.percent),
        band_axis_range(1, &st.series.watts),
        band_axis_range(2, &st.series.voltage),
    ];

    let mut gutter = HC_GUTTER;
    for (i, (_, _, top_fix, bot_fix, unit, _)) in bands.iter().enumerate() {
        if let Some((lo, hi)) = axes[i] {
            for (val, fixed) in [(lo, *bot_fix), (hi, *top_fix)] {
                let lbl = fixed.map_or_else(|| fmt_axis_num(val, unit), str::to_string);
                layout.set_text(&lbl);
                gutter = gutter.max(f64::from(layout.pixel_size().0) + 10.0);
            }
        }
    }

    let plot_r = (w - gutter).max(HC_LEFT_PAD + 10.0);
    st.plot_right = plot_r;
    let pw = (plot_r - HC_LEFT_PAD).max(1.0);
    let plot_top = HC_TOP_PAD + HC_STATE_H;
    let n_bands = bands.len() as f64;
    let band_h = ((h - plot_top - HC_TIME_H - HC_BAND_GAP * (n_bands - 1.0)) / n_bands).max(10.0);
    let t0 = st.t_end - st.span_s;
    let t1 = st.t_end;
    let span = (t1 - t0).max(1.0);
    let bot_y = plot_top + band_h * n_bands + HC_BAND_GAP * (n_bands - 1.0);

    // State wash bands across all three plots
    let wash_a = if dark { 0.10 } else { 0.07 };
    for b in &st.states {
        if b.t1 <= t0 || b.t0 >= t1 {
            continue;
        }
        let x0 = HC_LEFT_PAD + ((b.t0.max(t0) - t0) / span) * pw;
        let x1 = HC_LEFT_PAD + ((b.t1.min(t1) - t0) / span) * pw;
        cr.rectangle(x0, HC_TOP_PAD, (x1 - x0).max(1.0), bot_y - HC_TOP_PAD);
        cr.set_source_rgba(b.tint.0, b.tint.1, b.tint.2, wash_a);
        let _ = cr.fill();

        layout.set_text(&b.label);
        let (lw, _) = layout.pixel_size();
        if x1 - x0 >= f64::from(lw) + 8.0 {
            cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, 0.9);
            cr.move_to(
                (x0 + 3.0).min(plot_r - f64::from(lw) - 2.0).round(),
                (HC_TOP_PAD + 2.0).round(),
            );
            pangocairo::functions::show_layout(cr, &layout);
        }
    }

    // Three stacked mini-plots with gap breaking + gradient fills
    let mut band_y = plot_top;
    for (i, (pts, col, top_fix, bot_fix, unit, gap_thresh)) in bands.iter().enumerate() {
        cr.set_line_width(1.0);
        cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, pal.grid.a);
        for gy in [(band_y.round() + 0.5), ((band_y + band_h).round() + 0.5)] {
            cr.move_to(HC_LEFT_PAD, gy);
            cr.line_to(plot_r, gy);
            let _ = cr.stroke();
        }

        let (top_lbl, bot_lbl) = match axes[i] {
            None => ("–".to_string(), "–".to_string()),
            Some((lo, hi)) => (
                top_fix.map_or_else(|| fmt_axis_num(hi, unit), str::to_string),
                bot_fix.map_or_else(|| fmt_axis_num(lo, unit), str::to_string),
            ),
        };
        for (lbl, ly, top_align) in [
            (&top_lbl, band_y + 1.0, true),
            (&bot_lbl, band_y + band_h - 1.0, false),
        ] {
            layout.set_text(lbl);
            let (lw, lh) = layout.pixel_size();
            let draw_y = if top_align { ly } else { ly - f64::from(lh) };
            cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, 0.95);
            cr.move_to(((w - 3.0) - f64::from(lw)).round(), draw_y.round());
            pangocairo::functions::show_layout(cr, &layout);
        }

        if let Some((lo, hi)) = axes[i] {
            let vspan = (hi - lo).max(1e-6);
            // Draw crisp dashed 0 W reference baseline when Power band spans negative & positive
            if i == 1 && lo < 0.0 && hi > 0.0 {
                let y0 = (band_y + (1.0 - (0.0 - lo) / vspan) * band_h).floor() + 0.5;
                cr.set_source_rgba(pal.dim.r, pal.dim.g, pal.dim.b, 0.45);
                cr.set_line_width(1.0);
                cr.set_dash(&[3.0, 3.0], 0.0);
                cr.move_to(HC_LEFT_PAD, y0);
                cr.line_to(plot_r, y0);
                let _ = cr.stroke();
                cr.set_dash(&[], 0.0);
            }
            let base_y = if i == 1 && lo < 0.0 && hi > 0.0 {
                band_y + (1.0 - (0.0 - lo) / vspan) * band_h
            } else {
                band_y + band_h
            };
            let mut runs: Vec<Vec<(f64, f64)>> = Vec::new();
            let mut cur_run: Vec<(f64, f64)> = Vec::new();
            let mut prev_t: Option<f64> = None;
            for pt in *pts {
                if let Some(pt_t) = prev_t {
                    if pt.ts - pt_t > *gap_thresh && !cur_run.is_empty() {
                        runs.push(std::mem::take(&mut cur_run));
                    }
                }
                prev_t = Some(pt.ts);
                if !pt.value.is_finite() {
                    if !cur_run.is_empty() {
                        runs.push(std::mem::take(&mut cur_run));
                    }
                    continue;
                }
                let px = HC_LEFT_PAD + ((pt.ts - t0) / span) * pw;
                let fy = (1.0 - (pt.value - lo) / vspan).clamp(0.0, 1.0);
                cur_run.push((px, band_y + fy * band_h));
            }
            if !cur_run.is_empty() {
                runs.push(cur_run);
            }

            let _ = cr.save();
            cr.rectangle(HC_LEFT_PAD, band_y - 1.0, pw + 1.0, band_h + 2.0);
            cr.clip();
            for run in runs {
                if run.is_empty() {
                    continue;
                }
                cr.move_to(run[0].0, run[0].1);
                for &(px, py) in run.iter().skip(1) {
                    cr.line_to(px, py);
                }
                if run.len() >= 2 {
                    cr.line_to(run.last().unwrap().0, base_y);
                    cr.line_to(run[0].0, base_y);
                    cr.close_path();
                    let grad = cairo::LinearGradient::new(0.0, band_y, 0.0, band_y + band_h);
                    let top_a = if dark { 0.24 } else { 0.14 };
                    grad.add_color_stop_rgba(0.0, col.r, col.g, col.b, top_a);
                    grad.add_color_stop_rgba(1.0, col.r, col.g, col.b, top_a * 0.18);
                    let _ = cr.set_source(&grad);
                    let _ = cr.fill();

                    cr.move_to(run[0].0, run[0].1);
                    for &(px, py) in run.iter().skip(1) {
                        cr.line_to(px, py);
                    }
                    cr.set_source_rgb(col.r, col.g, col.b);
                    cr.set_line_width(1.6);
                    cr.set_line_join(cairo::LineJoin::Round);
                    cr.set_line_cap(cairo::LineCap::Round);
                    let _ = cr.stroke();
                } else {
                    cr.set_source_rgb(col.r, col.g, col.b);
                    cr.arc(run[0].0, run[0].1, 1.8, 0.0, TAU);
                    let _ = cr.fill();
                }
            }
            let _ = cr.restore();
        }
        band_y += band_h + HC_BAND_GAP;
    }

    // Shared X clock axis
    let ty = bot_y + 4.0;
    let l0 = fmt_clock(t0, st.span_s);
    let lm = fmt_clock(t0 + span * 0.5, st.span_s);
    let l1 = fmt_clock(t1, st.span_s);
    layout.set_text(&l0);
    let w0 = f64::from(layout.pixel_size().0);
    layout.set_text(&lm);
    let wm = f64::from(layout.pixel_size().0);
    layout.set_text(&l1);
    let w1 = f64::from(layout.pixel_size().0);

    let labels: Vec<(&str, f64)> = if HC_LEFT_PAD + w0 + 16.0 + wm + 16.0 + w1 <= plot_r {
        vec![
            (&l0, HC_LEFT_PAD),
            (&lm, (HC_LEFT_PAD + plot_r) * 0.5 - wm * 0.5),
            (&l1, plot_r - w1),
        ]
    } else {
        vec![(&l0, HC_LEFT_PAD), (&l1, plot_r - w1)]
    };
    cr.set_source_rgb(pal.dim.r, pal.dim.g, pal.dim.b);
    for (lbl, lx) in labels {
        layout.set_text(lbl);
        cr.move_to(lx.round(), ty.round());
        pangocairo::functions::show_layout(cr, &layout);
    }

    if let Some(kt) = st.kb_t.or(st.hover_t).filter(|&t| t >= t0 && t <= t1) {
        let kx = (HC_LEFT_PAD + ((kt - t0) / span) * pw).floor() + 0.5;
        let _ = cr.save();
        cr.set_antialias(cairo::Antialias::None);
        cr.set_source_rgba(pal.gold.r, pal.gold.g, pal.gold.b, 0.72);
        cr.set_line_width(1.0);
        cr.move_to(kx, plot_top);
        cr.line_to(kx, bot_y);
        let _ = cr.stroke();
        let _ = cr.restore();
    }
}
