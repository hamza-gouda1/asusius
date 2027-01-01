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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AxisScaleKind {
    #[default]
    Decimal,
    BinaryBytes,
    DecimalBits,
    BinaryCapacity,
    FahrenheitFromCelsius,
}

/// Extended Wilkinson step preference without repeating-decimal `3`.
pub fn nice_step_wilkinson(span: f64, target: usize) -> f64 {
    if !span.is_finite() || span <= 0.0 {
        return 1.0;
    }
    let t = target.max(1) as f64;
    let raw = span / t;
    let exp = raw.log10().floor();
    let base = 10.0_f64.powf(exp);
    for m in [1.0, 2.0, 2.5, 4.0, 5.0, 10.0] {
        if raw <= m * base + 1e-12 {
            return m * base;
        }
    }
    10.0 * base
}

fn select_unit_scale(val: f64, base: f64, max_pow: u32, prev_max: Option<f64>) -> f64 {
    let pick_for = |x: f64| -> f64 {
        let mut u = 1.0_f64;
        for _ in 0..max_pow {
            if x >= u * base {
                u *= base;
            } else {
                break;
            }
        }
        u
    };
    let fresh_u = pick_for(val.max(0.0));
    if let Some(pm) = prev_max {
        let prev_u = pick_for(pm.max(0.0));
        if prev_u > fresh_u && val >= prev_u * 0.85 {
            return prev_u;
        }
    }
    fresh_u
}

fn binary_capacity_step(span: f64, target: usize) -> f64 {
    if !span.is_finite() || span <= 0.0 {
        return 1.0;
    }
    let raw = span / target.max(1) as f64;
    let candidates = [
        0.25, 0.5, 1.0, 2.0, 4.0, 5.0, 8.0, 10.0, 16.0, 20.0, 32.0, 64.0, 128.0, 256.0, 512.0,
    ];
    for c in candidates {
        if c >= raw - 1e-9 {
            return c;
        }
    }
    nice_step_wilkinson(span, target)
}

/// Unit-first Extended Wilkinson axis scaling with asymmetric hysteresis
/// (scales up immediately with 12% headroom; scales down once window peak < 45% of ceiling).
#[allow(clippy::too_many_arguments)]
pub fn axis_span_scaled(
    kind: AxisScaleKind,
    y_fixed: Option<(f64, f64)>,
    floor: Option<f64>,
    min_span: f64,
    target: usize,
    lo: f64,
    hi: f64,
    prev_span: Option<(f64, f64)>,
) -> (f64, f64, f64) {
    let min_span = if min_span.is_finite() && min_span > 0.0 {
        min_span
    } else {
        1.0
    };
    let clean_lo = if lo.is_finite() {
        lo
    } else {
        floor.unwrap_or(0.0)
    };
    let clean_hi = if hi.is_finite() {
        hi
    } else {
        clean_lo + min_span
    };

    match kind {
        AxisScaleKind::BinaryBytes => {
            if let Some((ymin, ymax)) = y_fixed {
                if clean_hi <= ymax {
                    let u = select_unit_scale(ymax, 1024.0, 4, None);
                    let step_d = nice_step_wilkinson((ymax - ymin) / u, target);
                    return (ymin, ymax, step_d * u);
                }
            }
            let data_hi = clean_hi.max(0.0);
            let prev_max = prev_span
                .map(|(_, pm)| pm)
                .filter(|&pm| pm.is_finite() && pm > 0.0);
            let ceil = match prev_max {
                Some(pm) if data_hi <= pm * 0.95 && data_hi >= pm * 0.45 && pm >= min_span => pm,
                _ => (data_hi * 1.12).max(min_span),
            };
            let u = select_unit_scale(ceil, 1024.0, 4, prev_max);
            let ceil_d = ceil / u;
            let step_d = nice_step_wilkinson(ceil_d, target);
            let ymax_d = (ceil_d / step_d).ceil().max(1.0) * step_d;
            let ymax = ymax_d * u;
            (0.0, ymax, step_d * u)
        }
        AxisScaleKind::DecimalBits => {
            let data_hi_bits = clean_hi.max(0.0) * 8.0;
            let min_span_bits = min_span * 8.0;
            let prev_max_bits = prev_span
                .map(|(_, pm)| pm * 8.0)
                .filter(|&pm| pm.is_finite() && pm > 0.0);
            let ceil_bits = match prev_max_bits {
                Some(pm)
                    if data_hi_bits <= pm * 0.95
                        && data_hi_bits >= pm * 0.45
                        && pm >= min_span_bits =>
                {
                    pm
                }
                _ => (data_hi_bits * 1.12).max(min_span_bits),
            };
            let u = select_unit_scale(ceil_bits, 1000.0, 3, prev_max_bits);
            let ceil_d = ceil_bits / u;
            let step_d = nice_step_wilkinson(ceil_d, target);
            let ymax_d = (ceil_d / step_d).ceil().max(1.0) * step_d;
            (0.0, (ymax_d * u) / 8.0, (step_d * u) / 8.0)
        }
        AxisScaleKind::BinaryCapacity => {
            if let Some((ymin, ymax)) = y_fixed {
                if clean_hi <= ymax {
                    let step = binary_capacity_step(ymax - ymin, target);
                    return (ymin, ymax, step);
                }
            }
            let data_hi = clean_hi.max(min_span);
            let step = binary_capacity_step(data_hi, target);
            let ymax = (data_hi / step).ceil().max(1.0) * step;
            (floor.unwrap_or(0.0), ymax, step)
        }
        AxisScaleKind::FahrenheitFromCelsius => {
            let c_to_f = |c: f64| c * 1.8 + 32.0;
            let f_to_c = |f: f64| (f - 32.0) / 1.8;
            let (base_lo, base_hi) = if let Some((ymin, ymax)) = y_fixed {
                if clean_hi <= ymax {
                    (c_to_f(ymin), c_to_f(ymax))
                } else {
                    (c_to_f(ymin), c_to_f(clean_hi))
                }
            } else {
                (c_to_f(clean_lo), c_to_f(clean_hi))
            };
            let (a_f, b_f, step_f) = nice_range(base_lo, base_hi, None, min_span * 1.8, target);
            (f_to_c(a_f), f_to_c(b_f), step_f / 1.8)
        }
        AxisScaleKind::Decimal => {
            if let Some((ymin, ymax)) = y_fixed {
                if clean_hi > ymax {
                    return nice_range(ymin, clean_hi, floor, min_span, target);
                }
                return (ymin, ymax, nice_step_wilkinson(ymax - ymin, target));
            }
            let (mut ymin, mut ymax, mut step) =
                nice_range(clean_lo, clean_hi, floor, min_span, target);
            if let Some((pmin, pmax)) = prev_span {
                if pmax.is_finite() && pmax > pmin {
                    let hold_hi = clean_hi <= pmax * 0.95 && clean_hi >= pmax * 0.45;
                    let hold_lo = clean_lo >= pmin;
                    if hold_hi && hold_lo {
                        ymin = pmin;
                        ymax = pmax;
                        step = nice_step_wilkinson(ymax - ymin, target);
                    } else if clean_hi > pmax * 0.95 {
                        let (na, nb, ns) = nice_range(
                            clean_lo.min(pmin),
                            clean_hi * 1.12,
                            floor,
                            min_span,
                            target,
                        );
                        ymin = na;
                        ymax = nb;
                        step = ns;
                    }
                }
            }
            (ymin, ymax, step)
        }
    }
}

/// Format compact relative time offset (`-2m`, `-1m30s`, `-45s`, `now`).
pub fn fmt_rel_time(secs_ago: f64) -> String {
    let s = secs_ago.round() as i64;
    if s <= 0 {
        return "now".into();
    }
    if s < 60 {
        return format!("-{s}s");
    }
    let m = s / 60;
    let rem = s % 60;
    if rem == 0 {
        format!("-{m}m")
    } else {
        format!("-{m}m{rem:02}s")
    }
}

/// Generate clean right-anchored sexagesimal time ticks `(frac_0_to_1, label)`.
pub fn sexagesimal_time_marks(window_s: f64, plot_w: f64) -> Vec<(f64, String)> {
    let w = window_s.max(5.0);
    let target = ((plot_w / 88.0).floor() as usize).clamp(2, 6);
    let steps = [1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0];
    let raw = w / (target.saturating_sub(1).max(1) as f64);
    let step = steps
        .iter()
        .copied()
        .find(|&s| s >= raw - 1e-9)
        .unwrap_or(600.0);
    let mut marks = Vec::new();
    let mut ago = 0.0_f64;
    while ago <= w + 1e-6 && marks.len() < 8 {
        let frac = (1.0 - ago / w).clamp(0.0, 1.0);
        marks.push((frac, fmt_rel_time(ago)));
        ago += step;
    }
    marks.reverse();
    if marks.first().is_none_or(|(f, _)| *f > 0.08) {
        marks.insert(0, (0.0, fmt_rel_time(w)));
    }
    marks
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

    pub fn iter(&self) -> impl Iterator<Item = (f64, f64)> + '_ {
        self.times.iter().copied().zip(self.values.iter().copied())
    }

    /// Zero-allocation binary search for the sample nearest `ts` within `max_dist`.
    pub fn nearest_sample(&self, ts: f64, max_dist: f64) -> Option<(f64, f64)> {
        if !ts.is_finite() || self.times.is_empty() {
            return None;
        }
        let idx = self.times.partition_point(|&t| t < ts);
        let mut best: Option<(f64, f64, f64)> = None;
        for cand in [idx.checked_sub(1), Some(idx)].into_iter().flatten() {
            if let (Some(&t), Some(&v)) = (self.times.get(cand), self.values.get(cand)) {
                let d = (t - ts).abs();
                if d <= max_dist && best.is_none_or(|(bd, _, _)| d < bd) {
                    best = Some((d, t, v));
                }
            }
        }
        best.map(|(_, t, v)| (t, v))
    }

    /// Zero-allocation nearest finite sample lookup.
    pub fn nearest_finite_value(&self, ts: f64, max_dist: f64) -> Option<f64> {
        if !ts.is_finite() || self.times.is_empty() {
            return None;
        }
        let idx = self.times.partition_point(|&t| t < ts);
        let mut best: Option<(f64, f64)> = None;
        for offset in [-2_isize, -1, 0, 1, 2] {
            let cand = idx as isize + offset;
            if cand < 0 {
                continue;
            }
            let c = cand as usize;
            if let (Some(&t), Some(&v)) = (self.times.get(c), self.values.get(c)) {
                if !v.is_finite() {
                    continue;
                }
                let d = (t - ts).abs();
                if d <= max_dist && best.is_none_or(|(bd, _)| d < bd) {
                    best = Some((d, v));
                }
            }
        }
        best.map(|(_, v)| v)
    }

    /// Zero-allocation neighbor stepping within `[earliest, latest]`.
    pub fn step_sample_ts(&self, cur: f64, earliest: f64, delta: isize) -> Option<f64> {
        let len = self.times.len();
        if len == 0 {
            return None;
        }
        let start = self.times.partition_point(|&t| t < earliest);
        if start >= len {
            return None;
        }
        let mut best_idx = start;
        let mut best_d = f64::INFINITY;
        for (i, &t) in self.times.iter().enumerate().take(len).skip(start) {
            let d = (t - cur).abs();
            if d < best_d {
                best_d = d;
                best_idx = i;
            }
        }
        let next = (best_idx as isize + delta).clamp(start as isize, (len - 1) as isize) as usize;
        self.times.get(next).copied()
    }

    /// Zero-allocation min/max scan over finite values with `t >= min_t`.
    pub fn min_max_since(&self, min_t: Option<f64>) -> Option<(f64, f64)> {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for (&t, &v) in self.times.iter().zip(self.values.iter()) {
            if let Some(mt) = min_t {
                if t < mt {
                    continue;
                }
            }
            if v.is_finite() {
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
        (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
    }

    /// Zero-allocation `(min, max, avg)` scan over finite values with `t >= min_t`.
    pub fn stats_since(&self, min_t: Option<f64>) -> Option<(f64, f64, f64)> {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        let mut sum = 0.0_f64;
        let mut count = 0usize;
        for (&t, &v) in self.times.iter().zip(self.values.iter()) {
            if let Some(mt) = min_t {
                if t < mt {
                    continue;
                }
            }
            if v.is_finite() {
                lo = lo.min(v);
                hi = hi.max(v);
                sum += v;
                count += 1;
            }
        }
        (count > 0 && lo.is_finite() && hi.is_finite()).then_some((lo, hi, sum / count as f64))
    }

    /// Zero-allocation bucket downsampling directly from the ring buffer.
    #[allow(clippy::too_many_arguments)]
    pub fn window_points_into(
        &self,
        t0: f64,
        t1: f64,
        width: f64,
        bucket_px: f64,
        use_max: bool,
        interval: f64,
        scale: f64,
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

        let start = self.times.partition_point(|&t| t < t0);
        for i in start..self.times.len() {
            let t = self.times[i];
            if !t.is_finite() {
                continue;
            }
            if t > t1 {
                break;
            }
            let v = self.values[i] * scale;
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

#[cfg(test)]
mod stats_tests {
    use super::SeriesRing;

    #[test]
    fn stats_since_computes_min_max_avg_and_skips_nan_and_old_samples() {
        let mut r = SeriesRing::new(16);
        assert_eq!(r.stats_since(None), None);
        r.push(1.0, 10.0);
        r.push(5.0, 80.0);
        r.push(10.0, f64::NAN);
        r.push(15.0, 90.0);
        r.push(20.0, 100.0);

        let (lo, hi, avg) = r.stats_since(Some(5.0)).unwrap();
        assert_eq!((lo, hi), (80.0, 100.0));
        assert!((avg - 90.0).abs() < 1e-9);
        assert_eq!(r.stats_since(Some(25.0)), None);
    }
}
