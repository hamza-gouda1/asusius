// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;

use asusius_gui::chartmath::{axis_span, nice_range, nice_step, segments, window_points};
use asusius_gui::lean::{
    find_intel_drm_device_id, find_intel_vulkan_icds, find_mesa_egl_vendors, resolve_renderer_plan,
};
use asusius_gui::palette::{
    const_hex_rgb, hex_to_rgb, relative_luminance, wcag_contrast_ratio, ChartPalette, Rgba,
};
use asusius_gui::prefs::UiPrefs;
use asusius_gui::viewmodels::{
    clamp_fan_point, find_nav_entry, fmt_bytes, fmt_duration, fmt_mhz, fmt_percent, fmt_rate_bps,
    fmt_rpm, fmt_temp, fmt_watts, format_hex_rgb, nudge_fan_point, parse_hex_color_rgb,
    pick_contrast_ink, squarify_rects, sunburst_arcs, temp_value, FanPreset, NavSection,
    NAV_ENTRIES, SOFTWARE_EFFECTS,
};
use tempfile::tempdir;

macro_rules! const_hex_cases {
    ($($fn_name:ident => ($hex:expr, $r:expr, $g:expr, $b:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let (r, g, b) = const_hex_rgb($hex);
                let (r2, g2, b2) = hex_to_rgb($hex).unwrap();
                assert!((r - $r).abs() < 1e-3 && (g - $g).abs() < 1e-3 && (b - $b).abs() < 1e-3);
                assert!((r - r2).abs() < 1e-9);
                assert!((g - g2).abs() < 1e-9);
                assert!((b - b2).abs() < 1e-9);
            }
        )+
    };
}

const_hex_cases! {
    ch_01 => ("#000000", 0.0, 0.0, 0.0),
    ch_02 => ("#FFFFFF", 1.0, 1.0, 1.0),
    ch_03 => ("#FF0000", 1.0, 0.0, 0.0),
    ch_04 => ("#00FF00", 0.0, 1.0, 0.0),
    ch_05 => ("#0000FF", 0.0, 0.0, 1.0),
    ch_06 => ("#9E2A47", 158.0 / 255.0, 42.0 / 255.0, 71.0 / 255.0),
    ch_07 => ("#7A1C34", 122.0 / 255.0, 28.0 / 255.0, 52.0 / 255.0),
    ch_08 => ("#D2B88E", 210.0 / 255.0, 184.0 / 255.0, 142.0 / 255.0),
    ch_09 => ("#201A1D", 32.0 / 255.0, 26.0 / 255.0, 29.0 / 255.0),
    ch_10 => ("#F8F4EE", 248.0 / 255.0, 244.0 / 255.0, 238.0 / 255.0),
    ch_11 => ("#F3ECEE", 243.0 / 255.0, 236.0 / 255.0, 238.0 / 255.0),
    ch_12 => ("#2B1A1E", 43.0 / 255.0, 26.0 / 255.0, 30.0 / 255.0),
}

macro_rules! hex_invalid_cases {
    ($($fn_name:ident => $s:expr),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert!(hex_to_rgb($s).is_none());
                assert!(parse_hex_color_rgb($s).is_none());
            }
        )+
    };
}

hex_invalid_cases! {
    hi_01 => "",
    hi_02 => "#",
    hi_03 => "#12345",
    hi_04 => "#1234567",
    hi_05 => "#ZZZZZZ",
    hi_06 => "xyz123",
    hi_07 => "#12-456",
    hi_08 => "#12345g",
}

macro_rules! series_role_cases {
    ($($fn_name:ident => ($dark:expr, $role:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let p = ChartPalette::for_dark($dark);
                let c = p.series($role);
                assert!((0.0..=1.0).contains(&c.r));
                assert!((0.0..=1.0).contains(&c.g));
                assert!((0.0..=1.0).contains(&c.b));
                assert_eq!(c.with_alpha(0.5).a, 0.5);
                assert_eq!(Rgba::rgb(c.r, c.g, c.b).a, 1.0);
            }
        )+
    };
}

series_role_cases! {
    sr_d_prim => (true, "primary"),
    sr_d_gold => (true, "gold"),
    sr_d_slate => (true, "slate"),
    sr_d_sage => (true, "sage"),
    sr_d_mauve => (true, "mauve"),
    sr_d_rose => (true, "rose"),
    sr_d_muted => (true, "muted"),
    sr_d_fg => (true, "fg"),
    sr_d_unk => (true, "unknown"),
    sr_l_prim => (false, "primary"),
    sr_l_gold => (false, "gold"),
    sr_l_slate => (false, "slate"),
    sr_l_sage => (false, "sage"),
    sr_l_mauve => (false, "mauve"),
    sr_l_rose => (false, "rose"),
    sr_l_muted => (false, "muted"),
    sr_l_fg => (false, "fg"),
    sr_l_unk => (false, "unknown"),
}

macro_rules! nice_step_matrix {
    ($($fn_name:ident => ($span:expr, $target:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let st = nice_step($span, $target);
                assert!(st.is_finite() && st > 0.0);
            }
        )+
    };
}

nice_step_matrix! {
    nsm_01 => (0.001, 4),
    nsm_02 => (0.05, 4),
    nsm_03 => (0.25, 3),
    nsm_04 => (1.5, 4),
    nsm_05 => (3.0, 5),
    nsm_06 => (7.5, 4),
    nsm_07 => (15.0, 4),
    nsm_08 => (30.0, 4),
    nsm_09 => (60.0, 4),
    nsm_10 => (90.0, 4),
    nsm_11 => (120.0, 6),
    nsm_12 => (250.0, 4),
    nsm_13 => (500.0, 4),
    nsm_14 => (1200.0, 4),
    nsm_15 => (2400.0, 4),
    nsm_16 => (6000.0, 4),
    nsm_17 => (16000.0, 4),
    nsm_18 => (64000.0, 4),
    nsm_19 => (1e6, 4),
    nsm_20 => (1e9, 4),
    nsm_21 => (100.0, 0),
    nsm_22 => (-100.0, 4),
    nsm_23 => (f64::NEG_INFINITY, 4),
    nsm_24 => (0.0, 1),
}

macro_rules! nice_range_matrix {
    ($($fn_name:ident => ($lo:expr, $hi:expr, $floor:expr, $min_span:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let (a, b, s) = nice_range($lo, $hi, $floor, $min_span, 4);
                assert!(a.is_finite() && b.is_finite() && s > 0.0);
                assert!(b > a);
                assert!(b - a >= $min_span - 1e-9);
            }
        )+
    };
}

nice_range_matrix! {
    nrm_01 => (0.0, 1.0, Some(0.0), 1.0),
    nrm_02 => (0.0, 10.0, Some(0.0), 5.0),
    nrm_03 => (15.0, 15.0, Some(0.0), 10.0),
    nrm_04 => (40.0, 80.0, Some(0.0), 10.0),
    nrm_05 => (0.0, 99.9, Some(0.0), 100.0),
    nrm_06 => (-10.0, 10.0, None::<f64>, 5.0),
    nrm_07 => (-100.0, -50.0, None::<f64>, 10.0),
    nrm_08 => (5.0, 2.0, Some(0.0), 4.0),
    nrm_09 => (f64::INFINITY, 10.0, Some(0.0), 5.0),
    nrm_10 => (0.0, f64::NAN, Some(0.0), 5.0),
    nrm_11 => (0.0, 3200.0, Some(0.0), 500.0),
    nrm_12 => (0.0, 64_000.0, Some(0.0), 100.0),
}

macro_rules! fan_nudge_matrix {
    ($($fn_name:ident => ($preset:expr, $idx:expr, $dt:expr, $dp:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let mut pts = $preset.points();
                nudge_fan_point(&mut pts, $idx, $dt, $dp);
                let nt = pts[$idx].temp + $dt;
                let np = pts[$idx].pwm + $dp;
                clamp_fan_point(&mut pts, $idx, nt, np);
                for w in pts.windows(2) {
                    assert!(w[0].temp < w[1].temp);
                    assert!(w[0].pwm <= w[1].pwm);
                }
                assert!(pts[0].temp >= 20 && pts[7].temp <= 110);
                assert!(pts[0].pwm >= 0 && pts[7].pwm <= 255);
            }
        )+
    };
}

fan_nudge_matrix! {
    fn_01 => (FanPreset::Silent, 0, -50, -50),
    fn_02 => (FanPreset::Silent, 0, 50, 50),
    fn_03 => (FanPreset::Silent, 3, -20, 40),
    fn_04 => (FanPreset::Silent, 7, 50, 50),
    fn_05 => (FanPreset::Balanced, 0, -10, 10),
    fn_06 => (FanPreset::Balanced, 2, 15, -30),
    fn_07 => (FanPreset::Balanced, 5, -15, 30),
    fn_08 => (FanPreset::Balanced, 7, 30, -20),
    fn_09 => (FanPreset::Cool, 1, 20, 100),
    fn_10 => (FanPreset::Cool, 4, -30, -100),
    fn_11 => (FanPreset::Cool, 6, 15, 20),
    fn_12 => (FanPreset::Turbo, 0, 10, 50),
    fn_13 => (FanPreset::Turbo, 3, -10, -50),
    fn_14 => (FanPreset::Turbo, 6, 10, 20),
    fn_15 => (FanPreset::Turbo, 7, -30, -30),
}

macro_rules! fmt_bytes_matrix {
    ($($fn_name:ident => ($val:expr, $suffix:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert!(fmt_bytes($val).ends_with($suffix));
            }
        )+
    };
}

fmt_bytes_matrix! {
    fbm_01 => (1, " B"),
    fbm_02 => (1023, " B"),
    fbm_03 => (1024, " KiB"),
    fbm_04 => (500 * 1024, " KiB"),
    fbm_05 => (1024 * 1024, " MiB"),
    fbm_06 => (768 * 1024 * 1024, " MiB"),
    fbm_07 => (1024 * 1024 * 1024, " GiB"),
    fbm_08 => (16 * 1024 * 1024 * 1024, " GiB"),
    fbm_09 => (1024 * 1024 * 1024 * 1024, " TiB"),
    fbm_10 => (8 * 1024 * 1024 * 1024 * 1024, " TiB"),
}

macro_rules! fmt_rate_matrix {
    ($($fn_name:ident => ($val:expr, $suffix:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert!(fmt_rate_bps($val).ends_with($suffix));
            }
        )+
    };
}

fmt_rate_matrix! {
    frm_01 => (0.0, " B/s"),
    frm_02 => (900.0, " B/s"),
    frm_03 => (1024.0, " KiB/s"),
    frm_04 => (256.0 * 1024.0, " KiB/s"),
    frm_05 => (1024.0 * 1024.0, " MiB/s"),
    frm_06 => (150.0 * 1024.0 * 1024.0, " MiB/s"),
    frm_07 => (1024.0 * 1024.0 * 1024.0, " GiB/s"),
    frm_08 => (f64::INFINITY, "0 B/s"),
    frm_09 => (-999.0, "0 B/s"),
}

macro_rules! fmt_temp_matrix {
    ($($fn_name:ident => ($c:expr, $u:expr, $expect:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(fmt_temp($c, $u), $expect);
            }
        )+
    };
}

fmt_temp_matrix! {
    ftm_01 => (Some(0.0), "C", "0 °C"),
    ftm_02 => (Some(0.0), "F", "32 °F"),
    ftm_03 => (Some(37.0), "C", "37 °C"),
    ftm_04 => (Some(100.0), "F", "212 °F"),
    ftm_05 => (Some(85.0), "C", "85 °C"),
    ftm_06 => (Some(85.0), "F", "185 °F"),
    ftm_07 => (None, "C", "–"),
    ftm_08 => (None, "F", "–"),
    ftm_09 => (Some(f64::NAN), "C", "–"),
    ftm_10 => (Some(f64::INFINITY), "F", "–"),
}

macro_rules! fmt_mhz_matrix {
    ($($fn_name:ident => ($v:expr, $expect:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(fmt_mhz($v), $expect);
            }
        )+
    };
}

fmt_mhz_matrix! {
    fmm_01 => (None, "–"),
    fmm_02 => (Some(f64::NAN), "–"),
    fmm_03 => (Some(300.0), "300 MHz"),
    fmm_04 => (Some(999.0), "999 MHz"),
    fmm_05 => (Some(1000.0), "1.00 GHz"),
    fmm_06 => (Some(2450.0), "2.45 GHz"),
    fmm_07 => (Some(5200.0), "5.20 GHz"),
}

macro_rules! fmt_dur_matrix {
    ($($fn_name:ident => ($s:expr, $expect:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(fmt_duration($s), $expect);
            }
        )+
    };
}

fmt_dur_matrix! {
    fdm_01 => (-1.0, "–"),
    fdm_02 => (f64::NAN, "–"),
    fdm_03 => (0.0, "0s"),
    fdm_04 => (59.0, "59s"),
    fdm_05 => (60.0, "1m 00s"),
    fdm_06 => (605.0, "10m 05s"),
    fdm_07 => (3600.0, "1h 00m"),
    fdm_08 => (7380.0, "2h 03m"),
}

macro_rules! squarify_cases {
    ($($fn_name:ident => ($w:expr, $width:expr, $height:expr, $exp_len:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let rects = squarify_rects($w, 0.0, 0.0, $width, $height);
                assert_eq!(rects.len(), $exp_len);
                let area: f64 = rects.iter().map(|r| r.w * r.h).sum();
                if $exp_len > 0 {
                    assert!((area - $width * $height).abs() < 1e-2);
                }
            }
        )+
    };
}

squarify_cases! {
    sq_1 => (&[100.0], 200.0, 100.0, 1),
    sq_2 => (&[50.0, 50.0], 200.0, 100.0, 2),
    sq_3 => (&[60.0, 30.0, 10.0], 300.0, 200.0, 3),
    sq_5 => (&[100.0, 80.0, 40.0, 20.0, 5.0], 400.0, 300.0, 5),
    sq_tall => (&[40.0, 30.0, 20.0, 10.0], 100.0, 400.0, 4),
    sq_skip_zeros => (&[50.0, 0.0, 50.0, -1.0], 200.0, 200.0, 2),
}

macro_rules! contrast_ink_cases {
    ($($fn_name:ident => ($r:expr, $g:expr, $b:expr, $min_cr:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let bg = ($r, $g, $b);
                let ink = pick_contrast_ink(bg);
                let alt = if ink.0 > 0.5 {
                    (0.14, 0.09, 0.11)
                } else {
                    (0.96, 0.94, 0.95)
                };
                assert!(wcag_contrast_ratio(ink, bg) >= wcag_contrast_ratio(alt, bg));
                assert!(wcag_contrast_ratio(ink, bg) >= $min_cr);
            }
        )+
    };
}

contrast_ink_cases! {
    ci_black => (0.0, 0.0, 0.0, 4.5),
    ci_white => (1.0, 1.0, 1.0, 4.5),
    ci_bordeaux => (0.62, 0.16, 0.28, 4.5),
    ci_gold => (0.82, 0.72, 0.56, 4.5),
    ci_midgray => (0.5, 0.5, 0.5, 4.3),
    ci_red => (0.9, 0.1, 0.1, 3.6),
    ci_crimson => (0.72, 0.14, 0.22, 4.5),
    ci_green => (0.1, 0.85, 0.2, 4.5),
    ci_blue => (0.15, 0.35, 0.9, 4.5),
}

macro_rules! sunburst_cases {
    ($($fn_name:ident => ($w:expr, $exp_len:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let arcs = sunburst_arcs($w, 0.0, std::f64::consts::TAU, 20.0, 80.0);
                assert_eq!(arcs.len(), $exp_len);
                if !$w.is_empty() && $exp_len > 0 {
                    assert!((arcs.last().unwrap().end_rad - std::f64::consts::TAU).abs() < 1e-6);
                }
            }
        )+
    };
}

sunburst_cases! {
    sb_1 => (&[10.0], 1),
    sb_2 => (&[75.0, 25.0], 2),
    sb_4 => (&[40.0, 30.0, 20.0, 10.0], 4),
    sb_skip_bad => (&[10.0, 0.0, f64::NAN, 10.0], 2),
}

#[test]
fn stage2_additional_invariants_across_modules() {
    assert!((relative_luminance((1.0, 1.0, 1.0)) - 1.0).abs() < 1e-9);
    assert!((relative_luminance((0.0, 0.0, 0.0)) - 0.0).abs() < 1e-9);
    assert_eq!(fmt_watts(Some(0.0)), "0.0 W");
    assert_eq!(fmt_rpm(Some(0)), "0 RPM");
    assert_eq!(fmt_percent(Some(100.0)), "100%");
    assert!((temp_value(20.0, "F") - 68.0).abs() < 1e-9);
    assert_eq!(format_hex_rgb([0, 0, 0]), "#000000");
    assert_eq!(format_hex_rgb([255, 255, 255]), "#ffffff");
    assert_eq!(SOFTWARE_EFFECTS.len(), 10);
    assert_eq!(
        NAV_ENTRIES
            .iter()
            .filter(|e| e.section == NavSection::Monitor && e.parkable)
            .count(),
        9
    );
    assert!(find_nav_entry("about").unwrap().parkable);
    assert_eq!(axis_span(None, Some(0.0), 10.0, 4, 0.0, 5.0, None).0, 0.0);
    assert_eq!(segments(&[0.0, 1.0]), vec![(0, 2)]);
    let mut ox = Vec::new();
    let mut oy = Vec::new();
    assert_eq!(
        window_points(
            &[1.0, 2.0],
            &[10.0, 20.0],
            0.0,
            5.0,
            50.0,
            1.5,
            true,
            1.0,
            &mut ox,
            &mut oy
        ),
        2
    );

    let dir = tempdir().unwrap();
    let d_empty = dir.path().join("empty");
    fs::create_dir_all(&d_empty).unwrap();
    assert!(find_intel_vulkan_icds(&[d_empty.as_path()]).is_empty());
    assert!(find_mesa_egl_vendors(&[d_empty.as_path()]).is_empty());
    assert!(find_intel_drm_device_id(&d_empty).is_none());
    assert_eq!(
        resolve_renderer_plan(None, Some("cairo"), &d_empty, &[&d_empty], &[&d_empty]).active_label,
        "cairo"
    );
    let p = UiPrefs {
        scheme: "light".into(),
        temp_unit: "F".into(),
        ..Default::default()
    };
    let p_path = dir.path().join("prefs.json");
    p.save_to(&p_path).unwrap();
    assert_eq!(UiPrefs::load_from(&p_path), p);
}

macro_rules! hex_roundtrip_matrix {
    ($($fn_name:ident => ($r:expr, $g:expr, $b:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let hex = format_hex_rgb([$r, $g, $b]);
                assert_eq!(parse_hex_color_rgb(&hex), Some([$r, $g, $b]));
                assert_eq!(parse_hex_color_rgb(&hex.to_ascii_uppercase()), Some([$r, $g, $b]));
            }
        )+
    };
}

hex_roundtrip_matrix! {
    hx_01 => (0, 0, 0),
    hx_02 => (255, 255, 255),
    hx_03 => (158, 42, 71),
    hx_04 => (209, 184, 143),
    hx_05 => (224, 90, 122),
    hx_06 => (127, 174, 159),
    hx_07 => (176, 152, 200),
    hx_08 => (163, 180, 204),
    hx_09 => (18, 12, 16),
    hx_10 => (42, 28, 36),
    hx_11 => (64, 128, 192),
    hx_12 => (1, 2, 3),
    hx_13 => (254, 253, 252),
    hx_14 => (16, 32, 48),
    hx_15 => (120, 45, 90),
    hx_16 => (240, 200, 100),
}

macro_rules! temp_conv_matrix {
    ($($fn_name:ident => ($c:expr, $exp_f:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert!((temp_value($c, "C") - $c).abs() < 1e-9);
                assert!((temp_value($c, "F") - $exp_f).abs() < 1e-9);
            }
        )+
    };
}

temp_conv_matrix! {
    tc_m40 => (-40.0, -40.0),
    tc_0 => (0.0, 32.0),
    tc_20 => (20.0, 68.0),
    tc_25 => (25.0, 77.0),
    tc_35 => (35.0, 95.0),
    tc_45 => (45.0, 113.0),
    tc_55 => (55.0, 131.0),
    tc_65 => (65.0, 149.0),
    tc_75 => (75.0, 167.0),
    tc_85 => (85.0, 185.0),
    tc_95 => (95.0, 203.0),
    tc_100 => (100.0, 212.0),
}

macro_rules! fan_point_invariants_matrix {
    ($($fn_name:ident => ($preset:expr, $pt_idx:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let pts = $preset.points();
                let pt = pts[$pt_idx];
                assert!((20..=110).contains(&pt.temp));
                assert!((0..=255).contains(&pt.pwm));
                if $pt_idx > 0 {
                    assert!(pt.temp > pts[$pt_idx - 1].temp);
                    assert!(pt.pwm >= pts[$pt_idx - 1].pwm);
                }
            }
        )+
    };
}

fan_point_invariants_matrix! {
    fpi_s0 => (FanPreset::Silent, 0), fpi_s1 => (FanPreset::Silent, 1), fpi_s2 => (FanPreset::Silent, 2), fpi_s3 => (FanPreset::Silent, 3),
    fpi_s4 => (FanPreset::Silent, 4), fpi_s5 => (FanPreset::Silent, 5), fpi_s6 => (FanPreset::Silent, 6), fpi_s7 => (FanPreset::Silent, 7),
    fpi_b0 => (FanPreset::Balanced, 0), fpi_b1 => (FanPreset::Balanced, 1), fpi_b2 => (FanPreset::Balanced, 2), fpi_b3 => (FanPreset::Balanced, 3),
    fpi_b4 => (FanPreset::Balanced, 4), fpi_b5 => (FanPreset::Balanced, 5), fpi_b6 => (FanPreset::Balanced, 6), fpi_b7 => (FanPreset::Balanced, 7),
    fpi_c0 => (FanPreset::Cool, 0), fpi_c1 => (FanPreset::Cool, 1), fpi_c2 => (FanPreset::Cool, 2), fpi_c3 => (FanPreset::Cool, 3),
    fpi_c4 => (FanPreset::Cool, 4), fpi_c5 => (FanPreset::Cool, 5), fpi_c6 => (FanPreset::Cool, 6), fpi_c7 => (FanPreset::Cool, 7),
    fpi_t0 => (FanPreset::Turbo, 0), fpi_t1 => (FanPreset::Turbo, 1), fpi_t2 => (FanPreset::Turbo, 2), fpi_t3 => (FanPreset::Turbo, 3),
    fpi_t4 => (FanPreset::Turbo, 4), fpi_t5 => (FanPreset::Turbo, 5), fpi_t6 => (FanPreset::Turbo, 6), fpi_t7 => (FanPreset::Turbo, 7),
}

macro_rules! nav_entry_invariants_matrix {
    ($($fn_name:ident => $idx:expr),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let e = NAV_ENTRIES[$idx];
                assert!(!e.key.is_empty());
                assert!(!e.title.is_empty());
                assert!(e.icon_name.ends_with("-symbolic"));
                assert!(!e.keywords.is_empty());
                assert!((1..=2).contains(&e.sample_hz));
                assert_eq!(find_nav_entry(e.key).unwrap().title, e.title);
            }
        )+
    };
}

nav_entry_invariants_matrix! {
    nei_00 => 0, nei_01 => 1, nei_02 => 2, nei_03 => 3, nei_04 => 4, nei_05 => 5, nei_06 => 6,
    nei_07 => 7, nei_08 => 8, nei_09 => 9, nei_10 => 10, nei_11 => 11, nei_12 => 12, nei_13 => 13,
    nei_14 => 14, nei_15 => 15, nei_16 => 16, nei_17 => 17, nei_18 => 18, nei_19 => 19, nei_20 => 20,
}

macro_rules! software_effect_meta_matrix {
    ($($fn_name:ident => ($idx:expr, $id:expr, $anim:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let fx = SOFTWARE_EFFECTS[$idx];
                assert_eq!(fx.id, $id);
                assert_eq!(fx.animated, $anim);
                assert!(!fx.title.is_empty());
                assert!(!fx.description.is_empty());
            }
        )+
    };
}

software_effect_meta_matrix! {
    sem_0 => (0, "profile", false),
    sem_1 => (1, "accent", false),
    sem_2 => (2, "gradient", true),
    sem_3 => (3, "rainbow", true),
    sem_4 => (4, "temperature", true),
    sem_5 => (5, "cpu", true),
    sem_6 => (6, "night", false),
    sem_7 => (7, "audio", true),
    sem_8 => (8, "spectrum", true),
    sem_9 => (9, "ambient", true),
}
