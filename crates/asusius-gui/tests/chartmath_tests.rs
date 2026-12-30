// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use asusius_gui::chartmath::{
    axis_span, axis_span_scaled, bezier_controls, fmt_rel_time, monotone_tangents, nice_range,
    nice_step, nice_step_wilkinson, segments, sexagesimal_time_marks, window_points, AxisScaleKind,
    SeriesRing, GAP_FACTOR,
};
use proptest::prelude::*;

macro_rules! nice_step_cases {
    ($($fn_name:ident => ($span:expr, $target:expr, $expect:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let s = nice_step($span, $target);
                assert!((s - $expect).abs() < 1e-9, "got {s} want {}", $expect);
            }
        )+
    };
}

nice_step_cases! {
    ns_zero => (0.0, 4, 1.0),
    ns_neg => (-5.0, 4, 1.0),
    ns_nan => (f64::NAN, 4, 1.0),
    ns_inf => (f64::INFINITY, 4, 1.0),
    ns_0_4 => (0.4, 4, 0.1),
    ns_1 => (1.0, 4, 0.25),
    ns_4 => (4.0, 4, 1.0),
    ns_8 => (8.0, 4, 2.0),
    ns_10 => (10.0, 4, 2.5),
    ns_20 => (20.0, 4, 5.0),
    ns_40 => (40.0, 4, 10.0),
    ns_100 => (100.0, 4, 25.0),
    ns_400 => (400.0, 4, 100.0),
    ns_1000 => (1000.0, 4, 250.0),
    ns_10000 => (10000.0, 4, 2500.0),
}

macro_rules! nice_range_cases {
    ($($fn_name:ident => ($lo:expr, $hi:expr, $floor:expr, $min_span:expr, $target:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let (a, b, step) = nice_range($lo, $hi, $floor, $min_span, $target);
                assert!(a.is_finite() && b.is_finite() && step > 0.0);
                assert!(b > a);
                assert!(b - a >= $min_span - 1e-9);
                if let Some(f) = $floor {
                    assert!(a >= f - 1e-9);
                }
            }
        )+
    };
}

nice_range_cases! {
    nr_basic => (12.0, 84.0, Some(0.0), 10.0, 4),
    nr_equal => (50.0, 50.0, Some(0.0), 10.0, 4),
    nr_inverted => (90.0, 10.0, Some(0.0), 10.0, 4),
    nr_below_floor => (-20.0, 5.0, Some(0.0), 10.0, 4),
    nr_no_floor_neg => (-45.0, -5.0, None::<f64>, 5.0, 4),
    nr_nan => (f64::NAN, f64::NAN, Some(0.0), 5.0, 4),
    nr_tiny_span => (0.01, 0.04, Some(0.0), 0.1, 4),
    nr_huge => (0.0, 64_000_000_000.0, Some(0.0), 1000.0, 4),
}

macro_rules! axis_span_cases {
    ($($fn_name:ident => ($fixed:expr, $lo:expr, $hi:expr, $seen:expr, $exp_a:expr, $exp_b:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let (a, b, step) = axis_span($fixed, Some(0.0), 10.0, 4, $lo, $hi, $seen);
                assert!(step > 0.0);
                assert!(a <= $exp_a + 1e-6);
                assert!(b >= $exp_b - 1e-6);
            }
        )+
    };
}

axis_span_cases! {
    as_fixed_normal => (Some((0.0, 100.0)), 10.0, 65.0, None::<(f64, f64)>, 0.0, 100.0),
    as_fixed_spike_widens => (Some((0.0, 100.0)), 10.0, 145.0, None::<(f64, f64)>, 0.0, 150.0),
    as_free_widens_seen => (None::<(f64, f64)>, 10.0, 30.0, Some((0.0, 120.0)), 0.0, 120.0),
    as_free_inf => (None::<(f64, f64)>, f64::INFINITY, f64::NEG_INFINITY, None::<(f64, f64)>, 0.0, 10.0),
}

#[test]
fn window_points_downsamples_max_vs_mean_and_inserts_gap_nans() {
    let ts = vec![0.0, 0.5, 1.0, 1.5, 10.0, 10.5, 11.0];
    let vs = vec![10.0, 90.0, 20.0, 40.0, 30.0, 60.0, 50.0];
    let mut ox = Vec::new();
    let mut oy = Vec::new();

    // Gap between 1.5 and 10.0 exceeds 1.0 * GAP_FACTOR (2.6)
    let n = window_points(&ts, &vs, 0.0, 12.0, 120.0, 1.5, true, 1.0, &mut ox, &mut oy);
    assert!(n >= 4);
    let runs = segments(&oy);
    assert_eq!(runs.len(), 2, "pause must split line into 2 segments");
    assert!(oy.iter().any(|y| y.is_nan()));
    assert!((GAP_FACTOR - 2.6).abs() < 1e-9);

    let mut mx = Vec::new();
    let mut my = Vec::new();
    window_points(
        &ts[..2],
        &vs[..2],
        0.0,
        10.0,
        10.0,
        10.0,
        false,
        1.0,
        &mut mx,
        &mut my,
    );
    assert_eq!(my, vec![50.0]);

    window_points(
        &ts[..2],
        &vs[..2],
        0.0,
        10.0,
        10.0,
        10.0,
        true,
        1.0,
        &mut mx,
        &mut my,
    );
    assert_eq!(my, vec![90.0]);
}

#[test]
fn window_points_handles_explicit_nan_and_bad_bounds() {
    let ts = vec![1.0, 2.0, 3.0, 4.0];
    let vs = vec![10.0, f64::NAN, 30.0, 40.0];
    let mut ox = Vec::new();
    let mut oy = Vec::new();
    window_points(&ts, &vs, 0.0, 5.0, 100.0, 1.5, true, 1.0, &mut ox, &mut oy);
    assert_eq!(segments(&oy).len(), 2);

    assert_eq!(
        window_points(&ts, &vs, 5.0, 5.0, 100.0, 1.5, true, 1.0, &mut ox, &mut oy),
        0
    );
    assert_eq!(
        window_points(&ts, &vs, 0.0, 5.0, 0.0, 1.5, true, 1.0, &mut ox, &mut oy),
        0
    );
}

macro_rules! segments_cases {
    ($($fn_name:ident => ($ys:expr, $expect:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(segments($ys), $expect);
            }
        )+
    };
}

segments_cases! {
    seg_empty => (&[], vec![]),
    seg_all_nan => (&[f64::NAN, f64::NAN], vec![]),
    seg_single_run => (&[1.0, 2.0, 3.0], vec![(0, 3)]),
    seg_leading_nan => (&[f64::NAN, 1.0, 2.0], vec![(1, 3)]),
    seg_trailing_nan => (&[1.0, 2.0, f64::NAN], vec![(0, 2)]),
    seg_three_runs => (&[1.0, f64::NAN, 2.0, 3.0, f64::NAN, 4.0], vec![(0, 1), (2, 4), (5, 6)]),
}

#[test]
fn monotone_tangents_and_bezier_controls_pass_through_endpoints() {
    let xs = vec![0.0, 10.0, 20.0, 30.0];
    let ys = vec![0.0, 50.0, 50.0, 100.0];
    let m = monotone_tangents(&xs, &ys, 0, xs.len());
    assert_eq!(m.len(), 4);
    assert!(m.iter().all(|t| t.is_finite() && *t >= 0.0));

    let segs = bezier_controls(&xs, &ys, 0, xs.len(), |y| 100.0 - y);
    assert_eq!(segs.len(), 3);
    assert!((segs[0].x3 - 10.0).abs() < 1e-9);
    assert!((segs[0].y3 - 50.0).abs() < 1e-9);
    assert!((segs[2].y3 - 0.0).abs() < 1e-9);
    assert!(bezier_controls(&xs, &ys, 0, 1, |y| y).is_empty());
}

macro_rules! series_ring_cases {
    ($($fn_name:ident => ($cap:expr, $count:expr, $exp_len:expr, $exp_first_t:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let mut r = SeriesRing::new($cap);
                for i in 0..$count {
                    r.push(i as f64, (i * 2) as f64);
                }
                assert_eq!(r.len(), $exp_len);
                let (ts, vs) = r.to_slices();
                assert_eq!(ts.first().copied(), Some($exp_first_t));
                assert_eq!(vs.len(), $exp_len);
            }
        )+
    };
}

series_ring_cases! {
    sr_cap1 => (1, 5, 1, 4.0),
    sr_cap3 => (3, 5, 3, 2.0),
    sr_cap10_under => (10, 4, 4, 0.0),
    sr_cap360_over => (360, 400, 360, 40.0),
}

#[test]
fn series_ring_first_finite_since_handles_empty_nan_and_boundaries() {
    let mut empty = SeriesRing::new(8);
    assert_eq!(empty.first_finite_since(0.0), None);

    empty.push(1.0, f64::NAN);
    empty.push(2.0, f64::NAN);
    assert_eq!(empty.first_finite_since(0.0), None);

    empty.push(5.0, 10.0);
    empty.push(10.0, 20.0);
    assert_eq!(empty.first_finite_since(0.0), Some(5.0));
    assert_eq!(empty.first_finite_since(5.0), Some(5.0));
    assert_eq!(empty.first_finite_since(5.1), Some(10.0));
    assert_eq!(empty.first_finite_since(11.0), None);
}

proptest! {
    #[test]
    fn prop_fritsch_carlson_monotone_stays_within_endpoint_bounds(
        y0 in 0.0f64..100.0,
        dy1 in 0.0f64..50.0,
        dy2 in 0.0f64..50.0,
        dy3 in 0.0f64..50.0,
    ) {
        let xs = [0.0, 10.0, 20.0, 30.0];
        let ys = [y0, y0 + dy1, y0 + dy1 + dy2, y0 + dy1 + dy2 + dy3];
        let segs = bezier_controls(&xs, &ys, 0, 4, |v| v);
        for (i, s) in segs.iter().enumerate() {
            // Cubic Bernstein control points y1, y2 of monotone Hermite spline stay bounded
            // inside [ys[i], ys[i+1]] -> zero overshoot!
            prop_assert!(s.y1 >= ys[i] - 1e-6 && s.y1 <= ys[i + 1] + 1e-6);
            prop_assert!(s.y2 >= ys[i] - 1e-6 && s.y2 <= ys[i + 1] + 1e-6);
        }
    }

    #[test]
    fn prop_nice_range_covers_finite_bounds(a in -1000.0f64..1000.0, b in -1000.0f64..1000.0) {
        let (lo, hi, step) = nice_range(a, b, None, 1.0, 4);
        let rmin = a.min(b);
        let rmax = a.max(b);
        prop_assert!(step > 0.0 && lo.is_finite() && hi.is_finite());
        prop_assert!(lo <= rmin + 1e-6 && hi >= rmax - 1e-6);
    }
}

#[test]
fn binary_bytes_ticks_align_to_exact_mib_not_decimal_fractions() {
    let mib = 1024.0 * 1024.0;
    // Previously nice_step on raw bytes picked 50_000_000 B/s -> 47.7 / 95.4 / 143.1 MiB/s.
    let (ymin, ymax, step) = axis_span_scaled(
        AxisScaleKind::BinaryBytes,
        None,
        Some(0.0),
        mib,
        3,
        0.0,
        150_000_000.0,
        None,
    );
    assert_eq!(ymin, 0.0);
    let step_mib = step / mib;
    let ymax_mib = ymax / mib;
    assert!(
        (step_mib - step_mib.round()).abs() < 1e-9,
        "step_mib={step_mib} must be integer MiB/s"
    );
    assert!(
        (ymax_mib - ymax_mib.round()).abs() < 1e-9,
        "ymax_mib={ymax_mib} must be integer MiB/s"
    );
    assert!(ymax >= 150_000_000.0);
}

#[test]
fn decimal_bits_ticks_align_to_round_mbps() {
    // 10 MB/s = 80 Mbps
    let (ymin, ymax, step) = axis_span_scaled(
        AxisScaleKind::DecimalBits,
        None,
        Some(0.0),
        125_000.0,
        4,
        0.0,
        10_000_000.0,
        None,
    );
    assert_eq!(ymin, 0.0);
    let step_mbps = (step * 8.0) / 1_000_000.0;
    let ymax_mbps = (ymax * 8.0) / 1_000_000.0;
    assert!(
        (step_mbps - step_mbps.round()).abs() < 1e-9,
        "step_mbps={step_mbps}"
    );
    assert!(
        (ymax_mbps - ymax_mbps.round()).abs() < 1e-9,
        "ymax_mbps={ymax_mbps}"
    );
}

#[test]
fn asymmetric_hysteresis_holds_normal_jitter_and_shrinks_after_spike() {
    let (y0, y1, _) = axis_span_scaled(
        AxisScaleKind::Decimal,
        None,
        Some(0.0),
        10.0,
        4,
        0.0,
        100.0,
        None,
    );
    assert_eq!(y0, 0.0);
    assert!(y1 >= 100.0);

    // Peak at 60% of ceiling -> hold steady
    let (_, held, _) = axis_span_scaled(
        AxisScaleKind::Decimal,
        None,
        Some(0.0),
        10.0,
        4,
        0.0,
        y1 * 0.60,
        Some((y0, y1)),
    );
    assert!((held - y1).abs() < 1e-9);

    // Peak drops to 10% of ceiling -> shrink back down (no permanent ratchet!)
    let (_, shrunk, _) = axis_span_scaled(
        AxisScaleKind::Decimal,
        None,
        Some(0.0),
        10.0,
        4,
        0.0,
        10.0,
        Some((y0, y1)),
    );
    assert!(shrunk < y1 * 0.5, "expected shrink from {y1}, got {shrunk}");
}

#[test]
fn fahrenheit_axis_produces_round_degree_ticks() {
    let (ymin, ymax, step) = axis_span_scaled(
        AxisScaleKind::FahrenheitFromCelsius,
        Some((20.0, 100.0)),
        None,
        20.0,
        4,
        20.0,
        85.0,
        None,
    );
    let step_f = step * 1.8;
    let ymin_f = ymin * 1.8 + 32.0;
    let ymax_f = ymax * 1.8 + 32.0;
    assert!((step_f - step_f.round()).abs() < 1e-9, "step_f={step_f}");
    assert!((ymin_f - ymin_f.round()).abs() < 1e-9, "ymin_f={ymin_f}");
    assert!((ymax_f - ymax_f.round()).abs() < 1e-9, "ymax_f={ymax_f}");
}

#[test]
fn binary_capacity_and_sexagesimal_time_marks_are_clean() {
    let (_, ymax, step) = axis_span_scaled(
        AxisScaleKind::BinaryCapacity,
        Some((0.0, 15.2)),
        Some(0.0),
        2.0,
        4,
        0.0,
        10.4,
        None,
    );
    assert!((ymax - 15.2).abs() < 1e-9);
    assert!([4.0, 5.0, 2.0].contains(&step), "unexpected step={step}");

    let w_step = nice_step_wilkinson(12.0, 3);
    assert_eq!(w_step, 4.0);

    assert_eq!(fmt_rel_time(0.0), "now");
    assert_eq!(fmt_rel_time(30.0), "-30s");
    assert_eq!(fmt_rel_time(90.0), "-1m30s");
    assert_eq!(fmt_rel_time(120.0), "-2m");
    let marks = sexagesimal_time_marks(120.0, 420.0);
    assert_eq!(marks.first().unwrap().1, "-2m");
    assert_eq!(marks.last().unwrap().1, "now");
}

#[test]
fn series_ring_zero_alloc_helpers_match_expected_samples() {
    let mut ring = SeriesRing::new(16);
    for i in 0..10 {
        ring.push(i as f64, (i * 10) as f64);
    }
    assert_eq!(ring.nearest_sample(4.2, 1.0), Some((4.0, 40.0)));
    assert_eq!(ring.nearest_sample(20.0, 1.0), None);
    assert_eq!(ring.nearest_finite_value(5.6, 1.5), Some(60.0));
    assert_eq!(ring.step_sample_ts(4.0, 2.0, -1), Some(3.0));
    assert_eq!(ring.step_sample_ts(4.0, 2.0, 1), Some(5.0));
    assert_eq!(ring.step_sample_ts(2.0, 2.0, -1), Some(2.0));
    assert_eq!(ring.min_max_since(Some(3.0)), Some((30.0, 90.0)));

    let mut ox = Vec::new();
    let mut oy = Vec::new();
    let n = ring.window_points_into(2.0, 9.0, 1.0, 1.0 / 50.0, true, 1.0, 2.0, &mut ox, &mut oy);
    assert_eq!(n, 8);
    assert_eq!(oy[0], 40.0);
    assert_eq!(*oy.last().unwrap(), 180.0);
}
