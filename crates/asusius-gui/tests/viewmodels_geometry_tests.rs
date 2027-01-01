// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::collections::BTreeSet;

use asusius_gui::charts::{ChartConfig, ChartEmptyState, ChartTier};
use asusius_gui::palette::wcag_contrast_ratio;
use asusius_gui::viewmodels::{
    clamp_fan_point, find_nav_entry, fmt_bytes, fmt_duration, fmt_mhz, fmt_percent, fmt_rate_bps,
    fmt_rpm, fmt_temp, fmt_watts, format_hex_rgb, nudge_fan_point, parse_hex_color_rgb,
    pick_contrast_ink, squarify_rects, sunburst_arcs, temp_value, FanPreset, NavSection,
    NAV_ENTRIES, SOFTWARE_EFFECTS,
};
use proptest::prelude::*;

#[test]
fn nav_entries_exact_21_pages_contract() {
    assert_eq!(NAV_ENTRIES.len(), 21);
    let over = NAV_ENTRIES
        .iter()
        .filter(|e| e.section == NavSection::Overview)
        .count();
    let mon = NAV_ENTRIES
        .iter()
        .filter(|e| e.section == NavSection::Monitor)
        .count();
    let lap = NAV_ENTRIES
        .iter()
        .filter(|e| e.section == NavSection::Laptop)
        .count();
    let auto_n = NAV_ENTRIES
        .iter()
        .filter(|e| e.section == NavSection::Automation)
        .count();
    let sys_n = NAV_ENTRIES
        .iter()
        .filter(|e| e.section == NavSection::System)
        .count();
    assert_eq!((over, mon, lap, auto_n, sys_n), (2, 8, 7, 2, 2));

    let keys: BTreeSet<&str> = NAV_ENTRIES.iter().map(|e| e.key).collect();
    assert_eq!(keys.len(), 21);
    assert!(!find_nav_entry("dashboard").unwrap().parkable);
    for e in &NAV_ENTRIES {
        assert!(!e.title.is_empty());
        assert!(!e.icon_name.is_empty());
        assert!(!e.keywords.is_empty());
        assert!(matches!(e.sample_hz, 1 | 2));
    }
    assert!(find_nav_entry("nonexistent").is_none());
}

macro_rules! nav_key_cases {
    ($($fn_name:ident => ($key:expr, $sec:expr, $hz:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let e = find_nav_entry($key).unwrap();
                assert_eq!(e.section, $sec);
                assert_eq!(e.sample_hz, $hz);
            }
        )+
    };
}

nav_key_cases! {
    nk_dash => ("dashboard", NavSection::Overview, 1),
    nk_procs => ("processes", NavSection::Monitor, 1),
    nk_cpu => ("cpu", NavSection::Monitor, 2),
    nk_mem => ("memory", NavSection::Monitor, 2),
    nk_dgpu => ("dgpu", NavSection::Monitor, 2),
    nk_igpu => ("igpu", NavSection::Monitor, 2),
    nk_fanmon => ("fanmon", NavSection::Monitor, 2),
    nk_storage => ("storage", NavSection::Monitor, 2),
    nk_net => ("network", NavSection::Monitor, 2),
    nk_perf => ("performance", NavSection::Laptop, 1),
    nk_fans => ("fans", NavSection::Laptop, 1),
    nk_gpu => ("gpu", NavSection::Laptop, 1),
    nk_disp => ("display", NavSection::Laptop, 1),
    nk_bat => ("battery", NavSection::Laptop, 1),
    nk_kbd => ("keyboard", NavSection::Laptop, 1),
    nk_gest => ("gestures", NavSection::Laptop, 1),
    nk_auto => ("automation", NavSection::Automation, 1),
    nk_agent => ("agent", NavSection::Automation, 1),
    nk_svcs => ("services", NavSection::System, 1),
    nk_upd => ("updates", NavSection::Overview, 1),
    nk_about => ("about", NavSection::System, 1),
}

macro_rules! fmt_bytes_cases {
    ($($fn_name:ident => ($val:expr, $expect:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(fmt_bytes($val), $expect);
            }
        )+
    };
}

fmt_bytes_cases! {
    fb_0 => (0, "0 B"),
    fb_512 => (512, "512 B"),
    fb_1k => (1024, "1 KiB"),
    fb_1m => (1024 * 1024, "1.0 MiB"),
    fb_15m => (15 * 1024 * 1024, "15.0 MiB"),
    fb_2g => (2 * 1024 * 1024 * 1024, "2.0 GiB"),
    fb_2t => (2 * 1024 * 1024 * 1024 * 1024, "2.00 TiB"),
}

macro_rules! fmt_rate_cases {
    ($($fn_name:ident => ($val:expr, $expect:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(fmt_rate_bps($val), $expect);
            }
        )+
    };
}

fmt_rate_cases! {
    fr_neg => (-10.0, "0 B/s"),
    fr_nan => (f64::NAN, "0 B/s"),
    fr_0 => (0.0, "0 B/s"),
    fr_500 => (500.0, "500 B/s"),
    fr_2k => (2048.0, "2 KiB/s"),
    fr_5m => (5.0 * 1024.0 * 1024.0, "5.0 MiB/s"),
    fr_3g => (3.0 * 1024.0 * 1024.0 * 1024.0, "3.00 GiB/s"),
}

macro_rules! fmt_misc_cases {
    ($($fn_name:ident => ($expr:expr, $expect:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!($expr, $expect);
            }
        )+
    };
}

fmt_misc_cases! {
    fm_mhz_none => (fmt_mhz(None), "–"),
    fm_mhz_nan => (fmt_mhz(Some(f64::NAN)), "–"),
    fm_mhz_450 => (fmt_mhz(Some(450.0)), "450 MHz"),
    fm_mhz_3200 => (fmt_mhz(Some(3200.0)), "3.20 GHz"),
    fm_watts_none => (fmt_watts(None), "–"),
    fm_watts_15 => (fmt_watts(Some(15.44)), "15.4 W"),
    fm_rpm_none => (fmt_rpm(None), "–"),
    fm_rpm_0 => (fmt_rpm(Some(0)), "0 rpm"),
    fm_rpm_850 => (fmt_rpm(Some(850)), "850 rpm"),
    fm_rpm_2400 => (fmt_rpm(Some(2400)), "2,400 rpm"),
    fm_pct_none => (fmt_percent(None), "–"),
    fm_pct_42 => (fmt_percent(Some(42.4)), "42%"),
    fm_temp_none => (fmt_temp(None, "C"), "–"),
    fm_temp_c => (fmt_temp(Some(50.0), "C"), "50 °C"),
    fm_temp_f => (fmt_temp(Some(50.0), "F"), "122 °F"),
    fm_dur_neg => (fmt_duration(-1.0), "–"),
    fm_dur_35 => (fmt_duration(35.0), "35s"),
    fm_dur_90 => (fmt_duration(90.0), "1m 30s"),
    fm_dur_3665 => (fmt_duration(3665.0), "1h 01m"),
}

#[test]
fn temp_value_conversion_and_fan_presets_are_valid() {
    assert!((temp_value(0.0, "F") - 32.0).abs() < 1e-9);
    assert!((temp_value(100.0, "F") - 212.0).abs() < 1e-9);
    assert!((temp_value(42.0, "C") - 42.0).abs() < 1e-9);

    for preset in FanPreset::ALL {
        assert!(!preset.label().is_empty());
        let pts = preset.points();
        let temps: Vec<i64> = pts.iter().map(|p| p.temp).collect();
        let pwms: Vec<i64> = pts.iter().map(|p| p.pwm).collect();
        let curve = asusius_core::models::FanCurve::from_lists("cpu", &temps, &pwms, true).unwrap();
        assert!(curve.validate().is_ok());
    }
}

macro_rules! software_effect_cases {
    ($($fn_name:ident => ($idx:expr, $id:expr, $anim:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(SOFTWARE_EFFECTS[$idx].id, $id);
                assert_eq!(SOFTWARE_EFFECTS[$idx].animated, $anim);
                assert!(!SOFTWARE_EFFECTS[$idx].title.is_empty());
            }
        )+
    };
}

software_effect_cases! {
    se_0 => (0, "profile", false),
    se_1 => (1, "accent", false),
    se_2 => (2, "gradient", true),
    se_3 => (3, "rainbow", true),
    se_4 => (4, "temperature", true),
    se_5 => (5, "cpu", true),
    se_6 => (6, "night", false),
    se_7 => (7, "audio", true),
    se_8 => (8, "spectrum", true),
    se_9 => (9, "ambient", true),
}

macro_rules! hex_rgb_cases {
    ($($fn_name:ident => ($s:expr, $expect:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(parse_hex_color_rgb($s), $expect);
            }
        )+
    };
}

hex_rgb_cases! {
    hr_hash => ("#9E2A47", Some([0x9e, 0x2a, 0x47])),
    hr_nohash => ("ff007a", Some([0xff, 0x00, 0x7a])),
    hr_bad_len => ("#fff", None),
    hr_bad_char => ("#gggggg", None),
    hr_empty => ("", None),
}

#[test]
fn hex_format_and_geometry_edge_cases() {
    assert_eq!(
        ChartEmptyState::ReadingSensors,
        ChartEmptyState::ReadingSensors
    );
    assert_ne!(
        ChartEmptyState::Sleeping("Sleeping".into()),
        ChartEmptyState::Unavailable("Unavailable".into())
    );
    assert_ne!(ChartTier::Sparkline, ChartTier::Detailed);
    assert!(ChartConfig::default().tooltip);

    assert_eq!(format_hex_rgb([0x9e, 0x2a, 0x47]), "#9e2a47");
    assert!(squarify_rects(&[], 0.0, 0.0, 100.0, 100.0).is_empty());
    assert!(squarify_rects(&[0.0, -5.0, f64::NAN], 0.0, 0.0, 100.0, 100.0).is_empty());
    assert!(squarify_rects(&[10.0], 0.0, 0.0, 0.0, 100.0).is_empty());
    assert!(sunburst_arcs(&[], 0.0, std::f64::consts::TAU, 10.0, 50.0).is_empty());
    assert!(sunburst_arcs(&[10.0], 2.0, 1.0, 10.0, 50.0).is_empty());
    assert!(sunburst_arcs(&[10.0], 0.0, std::f64::consts::TAU, 50.0, 50.0).is_empty());
}

proptest! {
    #[test]
    fn prop_fan_point_clamping_always_preserves_monotonicity(
        idx in 0usize..8,
        nt in 0i64..150,
        np in -20i64..300,
    ) {
        let mut pts = FanPreset::Balanced.points();
        clamp_fan_point(&mut pts, idx, nt, np);
        nudge_fan_point(&mut pts, idx, 3, -10);
        for w in pts.windows(2) {
            prop_assert!(w[0].temp < w[1].temp);
            prop_assert!(w[0].pwm <= w[1].pwm);
        }
        prop_assert!(pts[0].temp >= 20 && pts[7].temp <= 110);
        prop_assert!(pts[0].pwm >= 0 && pts[7].pwm <= 255);
    }

    #[test]
    fn prop_squarify_conserves_area_and_stays_inside_bounds(
        weights in prop::collection::vec(1.0f64..1000.0, 1..20),
        w in 50.0f64..800.0,
        h in 50.0f64..600.0,
    ) {
        let rects = squarify_rects(&weights, 10.0, 20.0, w, h);
        prop_assert_eq!(rects.len(), weights.len());
        let mut sum = 0.0;
        for r in &rects {
            prop_assert!(r.x >= 9.999 && r.y >= 19.999);
            prop_assert!(r.x + r.w <= 10.0 + w + 1e-4);
            prop_assert!(r.y + r.h <= 20.0 + h + 1e-4);
            prop_assert!(r.w >= 0.0 && r.h >= 0.0);
            sum += r.w * r.h;
        }
        prop_assert!((sum - w * h).abs() < 1e-3);
    }

    #[test]
    fn prop_sunburst_arcs_partition_circle_without_overlap(
        weights in prop::collection::vec(1.0f64..1000.0, 1..20),
    ) {
        let arcs = sunburst_arcs(&weights, 0.0, std::f64::consts::TAU, 30.0, 100.0);
        prop_assert_eq!(arcs.len(), weights.len());
        let mut prev_end = 0.0;
        for a in &arcs {
            prop_assert!((a.start_rad - prev_end).abs() < 1e-6);
            prop_assert!(a.end_rad > a.start_rad);
            prev_end = a.end_rad;
        }
        prop_assert!((prev_end - std::f64::consts::TAU).abs() < 1e-5);
    }

    #[test]
    fn prop_pick_contrast_ink_always_maximizes_contrast_above_crossover(
        r in 0.0f64..=1.0,
        g in 0.0f64..=1.0,
        b in 0.0f64..=1.0,
    ) {
        let ink = pick_contrast_ink((r, g, b));
        let alt = if ink.0 > 0.5 {
            (0.14, 0.09, 0.11)
        } else {
            (0.96, 0.94, 0.95)
        };
        let ratio = wcag_contrast_ratio(ink, (r, g, b));
        let alt_ratio = wcag_contrast_ratio(alt, (r, g, b));
        prop_assert!(ratio >= alt_ratio);
        prop_assert!(ratio >= 3.9, "ratio {:.2} < 3.9 on ({r},{g},{b})", ratio);
    }
}
