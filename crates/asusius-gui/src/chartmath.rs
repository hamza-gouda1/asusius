// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Display-free chart math: nice ticks, monotone Fritsch–Carlson cubics, and fixed rings.

use std::collections::VecDeque;

pub const GAP_FACTOR: f64 = 2.6;

pub fn nice_step(span: f64, target: usize) -> f64 {
    if !span.is_finite() || span <= 0.0 {
        return 1.0;
    }
    let t = target.max(1) as f64;
    let raw = span / t;
    let exp = raw.log10().floor();
    let base = 10.0_f64.powf(exp);
    for m in [1.0, 2.0, 2.5, 5.0, 10.0] {
        if raw <= m * base + 1e-12 {
            return m * base;
        }
    }
    10.0 * base
}

pub fn nice_range(
    mut lo: f64,
    mut hi: f64,
    floor: Option<f64>,
    min_span: f64,
    target: usize,
) -> (f64, f64, f64) {
    let min_span = if min_span.is_finite() && min_span > 0.0 {
        min_span
    } else {
        1.0
    };
    if !lo.is_finite() || !hi.is_finite() {
        lo = floor.unwrap_or(0.0);
        hi = lo + min_span;
    }
    if lo > hi {
        std::mem::swap(&mut lo, &mut hi);
    }
    if hi - lo < min_span {
        let mid = (hi + lo) * 0.5;
        lo = mid - min_span * 0.5;
        hi = mid + min_span * 0.5;
    }
    if let Some(f) = floor {
        if lo < f {
            hi += f - lo;
            lo = f;
        }
    }
    let step = nice_step(hi - lo, target);
    let mut a = (lo / step).floor() * step;
    let mut b = (hi / step).ceil() * step;
    if let Some(f) = floor {
        if a < f {
            a = f;
        }
    }
    if b <= a {
        b = a + step;
    }
    (a, b, step)
}

pub fn axis_span(
    y_fixed: Option<(f64, f64)>,
    floor: Option<f64>,
    min_span: f64,
    target: usize,
    lo: f64,
    hi: f64,
    seen: Option<(f64, f64)>,
) -> (f64, f64, f64) {
    if let Some((ymin, ymax)) = y_fixed {
        if hi > ymax {
            return nice_range(ymin, hi, floor, min_span, target);
        }
        return (ymin, ymax, nice_step(ymax - ymin, target));
    }
    let clean_lo = if lo == f64::INFINITY { 0.0 } else { lo };
    let clean_hi = if hi == f64::NEG_INFINITY { 0.0 } else { hi };
    let (mut ymin, mut ymax, mut step) = nice_range(clean_lo, clean_hi, floor, min_span, target);
    if let Some((smin, smax)) = seen {
        ymin = ymin.min(smin);
        ymax = ymax.max(smax);
        step = nice_step(ymax - ymin, target);
    }
    (ymin, ymax, step)
}

/// Bucket-downsample `(t, v)` samples in `[t0, t1]` onto `[0, width]`, inserting `f64::NAN`
/// breaks across pauses exceeding `interval * GAP_FACTOR`.
#[allow(clippy::too_many_arguments)]
pub fn window_points(
    times: &[f64],
    values: &[f64],
    t0: f64,
    t1: f64,
    width: f64,
    bucket_px: f64,
    use_max: bool,
    interval: f64,
    out_x: &mut Vec<f64>,
    out_y: &mut Vec<f64>,
) -> usize {
    out_x.clear();
    out_y.clear();
    let span = t1 - t0;
    if !span.is_finite() || span <= 0.0 || !width.is_finite() || width <= 0.0 {
        return 0;
    }
    let bp = if bucket_px.is_finite() && bucket_px > 0.0 {
        bucket_px
    } else {
        1.5
    };
    let nb = ((width / bp) as isize).max(2) as i64;
    let gap_s = interval * GAP_FACTOR;
    let mut prev_t: Option<f64> = None;
    let mut cur_b: i64 = -1;
    let mut acc = 0.0_f64;
    let mut acc_n: usize = 0;
    let mut acc_x = 0.0_f64;

    let flush = |acc: f64, acc_n: usize, acc_x: f64, ox: &mut Vec<f64>, oy: &mut Vec<f64>| {
        if acc_n > 0 {
            ox.push(acc_x);
            oy.push(if use_max { acc } else { acc / (acc_n as f64) });
        }
    };

    for (&t, &v) in times.iter().zip(values.iter()) {
        if !t.is_finite() || t < t0 {
            continue;
        }
        if t > t1 {
            break;
        }
        if let Some(pt) = prev_t {
            if t - pt > gap_s {
                flush(acc, acc_n, acc_x, out_x, out_y);
                acc_n = 0;
                out_x.push(f64::NAN);
                out_y.push(f64::NAN);
                cur_b = -1;
            }
        }
        prev_t = Some(t);
        let x = ((t - t0) / span) * width;
        if v.is_nan() {
            flush(acc, acc_n, acc_x, out_x, out_y);
            acc_n = 0;
            if out_y.last().is_some_and(|last| !last.is_nan()) {
                out_x.push(f64::NAN);
                out_y.push(f64::NAN);
            }
            cur_b = -1;
            continue;
        }
        let b = ((x / width) * (nb as f64)) as i64;
        if b != cur_b && acc_n > 0 {
            flush(acc, acc_n, acc_x, out_x, out_y);
            acc_n = 0;
        }
        if acc_n == 0 {
            acc = v;
            acc_n = 1;
        } else {
            acc = if use_max { acc.max(v) } else { acc + v };
            acc_n += 1;
        }
        acc_x = x;
        cur_b = b;
    }
    flush(acc, acc_n, acc_x, out_x, out_y);
    out_x.len()
}

pub fn segments(ys: &[f64]) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut start: Option<usize> = None;
    for (i, &y) in ys.iter().enumerate() {
        if y.is_nan() {
            if let Some(s) = start.take() {
                if i > s {
                    runs.push((s, i));
                }
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        if ys.len() > s {
            runs.push((s, ys.len()));
        }
    }
    runs
}

pub fn monotone_tangents(xs: &[f64], ys: &[f64], a: usize, b: usize) -> Vec<f64> {
    let n = b.saturating_sub(a);
    if n == 0 {
        return Vec::new();
    }
    if n < 2 {
        return vec![0.0];
    }
    let mut d = Vec::with_capacity(n - 1);
    for i in a..(b - 1) {
        let dx = xs[i + 1] - xs[i];
        d.push(if dx.abs() > 1e-12 {
            (ys[i + 1] - ys[i]) / dx
        } else {
            0.0
        });
    }
    let mut m = vec![0.0; n];
    m[0] = d[0];
    m[n - 1] = d[n - 2];
    for i in 1..(n - 1) {
        if d[i - 1] * d[i] > 0.0 {
            m[i] = (d[i - 1] + d[i]) * 0.5;
        }
    }
    for i in 0..(n - 1) {
        if d[i] == 0.0 {
            m[i] = 0.0;
            m[i + 1] = 0.0;
            continue;
        }
        let al = m[i] / d[i];
        let be = m[i + 1] / d[i];
        let s = al * al + be * be;
        if s > 9.0 {
            let t = 3.0 / s.sqrt();
            m[i] = t * al * d[i];
            m[i + 1] = t * be * d[i];
        }
    }
    m
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BezierSeg {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub x3: f64,
    pub y3: f64,
}

pub fn bezier_controls<F>(xs: &[f64], ys: &[f64], a: usize, b: usize, px_y: F) -> Vec<BezierSeg>
where
    F: Fn(f64) -> f64,
{
    if b.saturating_sub(a) < 2 {
        return Vec::new();
    }
    let m = monotone_tangents(xs, ys, a, b);
    let mut out = Vec::with_capacity(b - a - 1);
    for (j, i) in (a..(b - 1)).enumerate() {
        let h = xs[i + 1] - xs[i];
        let y0 = ys[i];
        let y1 = ys[i + 1];
        let c1 = y0 + m[j] * h / 3.0;
        let c2 = y1 - m[j + 1] * h / 3.0;
        out.push(BezierSeg {
            x1: xs[i] + h / 3.0,
            y1: px_y(c1),
            x2: xs[i + 1] - h / 3.0,
            y2: px_y(c2),
            x3: xs[i + 1],
            y3: px_y(y1),
        });
    }
    out
}

#[derive(Debug, Clone)]
pub struct SeriesRing {
    cap: usize,
    times: VecDeque<f64>,
    values: VecDeque<f64>,
}

impl SeriesRing {
    pub fn new(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            cap,
            times: VecDeque::new(),
            values: VecDeque::new(),
        }
    }

    /// Copy samples from another ring while reusing this ring's existing heap capacity.
    pub fn copy_from(&mut self, other: &Self) {
        self.cap = other.cap;
        self.times.clear();
        self.times.extend(other.times.iter().copied());
        self.values.clear();
        self.values.extend(other.values.iter().copied());
    }

    pub fn push(&mut self, t: f64, v: f64) {
        if !t.is_finite() {
            return;
        }
        if let Some(&last_t) = self.times.back() {
            if t <= last_t {
                if (last_t - t).abs() < 1e-6 {
                    if let Some(last_v) = self.values.back_mut() {
                        *last_v = v;
                    }
                }
                return;
            }
        }
        if self.times.len() >= self.cap {
            self.times.pop_front();
            self.values.pop_front();
        }
        self.times.push_back(t);
        self.values.push_back(v);
    }

    pub fn len(&self) -> usize {
        self.times.len()
    }

    pub fn is_empty(&self) -> bool {
        self.times.is_empty()
    }

    pub fn latest(&self) -> Option<(f64, f64)> {
        Some((*self.times.back()?, *self.values.back()?))
    }

    pub fn first_finite_since(&self, min_t: f64) -> Option<f64> {
        for (&t, &v) in self.times.iter().zip(self.values.iter()) {
            if t >= min_t && v.is_finite() {
                return Some(t);
            }
        }
        None
    }

    pub fn to_slices(&self) -> (Vec<f64>, Vec<f64>) {
        (
            self.times.iter().copied().collect(),
            self.values.iter().copied().collect(),
        )
    }

    pub fn clear(&mut self) {
        self.times.clear();
        self.values.clear();
    }
}
