// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::path::Path;

use asusius_gui::lean::{
    find_intel_drm_device_id, find_intel_vulkan_icds, find_mesa_egl_vendors, resolve_renderer_plan,
};
use asusius_gui::palette::{
    hex_to_rgb, relative_luminance, wcag_contrast_ratio, ACCENT_BORDEAUX, ACCENT_MERLOT_DAY,
    ACCENT_OXBLOOD_NOIR, DARK_HEX, DARK_PALETTE, LIGHT_HEX, LIGHT_PALETTE, MORNING_TASTE_HEX,
    NIGHT_TASTE_HEX,
};
use asusius_gui::prefs::UiPrefs;
use tempfile::tempdir;

macro_rules! wcag_pair_cases {
    ($($fn_name:ident => ($fg_hex:expr, $bg_hex:expr, $min_ratio:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let fg = hex_to_rgb($fg_hex).unwrap();
                let bg = hex_to_rgb($bg_hex).unwrap();
                let ratio = wcag_contrast_ratio(fg, bg);
                assert!(
                    ratio >= $min_ratio,
                    "WCAG contrast {} vs {} = {:.2} < {}",
                    $fg_hex, $bg_hex, ratio, $min_ratio
                );
            }
        )+
    };
}

wcag_pair_cases! {
    wcag_dark_fg0_bg1 => (DARK_HEX.fg_0, DARK_HEX.bg_1, 7.0),
    wcag_dark_fg0_bg2 => (DARK_HEX.fg_0, DARK_HEX.bg_2, 7.0),
    wcag_dark_fg0_bg3 => (DARK_HEX.fg_0, DARK_HEX.bg_3, 7.0),
    wcag_dark_fg0_sidebar => (DARK_HEX.fg_0, DARK_HEX.sidebar, 7.0),
    wcag_dark_fg1_bg1 => (DARK_HEX.fg_1, DARK_HEX.bg_1, 4.5),
    wcag_dark_fg1_bg2 => (DARK_HEX.fg_1, DARK_HEX.bg_2, 4.5),
    wcag_dark_fg1_sidebar => (DARK_HEX.fg_1, DARK_HEX.sidebar, 4.5),
    wcag_dark_on_accent => (DARK_HEX.on_accent, DARK_HEX.accent, 4.5),
    wcag_dark_accent_text_bg1 => (DARK_HEX.accent_text, DARK_HEX.bg_1, 4.5),
    wcag_dark_accent_text_bg2 => (DARK_HEX.accent_text, DARK_HEX.bg_2, 4.5),
    wcag_dark_gold_bg1 => (DARK_HEX.gold, DARK_HEX.bg_1, 4.5),
    wcag_dark_gold_bg2 => (DARK_HEX.gold, DARK_HEX.bg_2, 4.5),

    wcag_light_fg0_bg1 => (LIGHT_HEX.fg_0, LIGHT_HEX.bg_1, 7.0),
    wcag_light_fg0_bg2 => (LIGHT_HEX.fg_0, LIGHT_HEX.bg_2, 7.0),
    wcag_light_fg0_bg3 => (LIGHT_HEX.fg_0, LIGHT_HEX.bg_3, 7.0),
    wcag_light_fg0_sidebar => (LIGHT_HEX.fg_0, LIGHT_HEX.sidebar, 7.0),
    wcag_light_fg1_bg1 => (LIGHT_HEX.fg_1, LIGHT_HEX.bg_1, 4.5),
    wcag_light_fg1_bg2 => (LIGHT_HEX.fg_1, LIGHT_HEX.bg_2, 4.5),
    wcag_light_fg1_sidebar => (LIGHT_HEX.fg_1, LIGHT_HEX.sidebar, 4.5),
    wcag_light_on_accent => (LIGHT_HEX.on_accent, LIGHT_HEX.accent, 4.5),
    wcag_light_accent_text_bg1 => (LIGHT_HEX.accent_text, LIGHT_HEX.bg_1, 4.5),
    wcag_light_accent_text_bg2 => (LIGHT_HEX.accent_text, LIGHT_HEX.bg_2, 4.5),
    wcag_light_gold_bg1 => (LIGHT_HEX.gold, LIGHT_HEX.bg_1, 3.5),
    wcag_light_gold_bg2 => (LIGHT_HEX.gold, LIGHT_HEX.bg_2, 3.5),

    wcag_morning_taste_fg0_bg1 => (MORNING_TASTE_HEX.fg_0, MORNING_TASTE_HEX.bg_1, 7.0),
    wcag_morning_taste_fg0_bg2 => (MORNING_TASTE_HEX.fg_0, MORNING_TASTE_HEX.bg_2, 7.0),
    wcag_morning_taste_fg0_bg3 => (MORNING_TASTE_HEX.fg_0, MORNING_TASTE_HEX.bg_3, 7.0),
    wcag_morning_taste_fg0_sidebar => (MORNING_TASTE_HEX.fg_0, MORNING_TASTE_HEX.sidebar, 7.0),
    wcag_morning_taste_fg1_bg1 => (MORNING_TASTE_HEX.fg_1, MORNING_TASTE_HEX.bg_1, 4.5),
    wcag_morning_taste_fg1_bg2 => (MORNING_TASTE_HEX.fg_1, MORNING_TASTE_HEX.bg_2, 4.5),
    wcag_morning_taste_fg1_sidebar => (MORNING_TASTE_HEX.fg_1, MORNING_TASTE_HEX.sidebar, 4.5),
    wcag_morning_taste_on_accent => (MORNING_TASTE_HEX.on_accent, MORNING_TASTE_HEX.accent, 4.5),
    wcag_morning_taste_accent_text_bg1 => (MORNING_TASTE_HEX.accent_text, MORNING_TASTE_HEX.bg_1, 4.5),
    wcag_morning_taste_accent_text_bg2 => (MORNING_TASTE_HEX.accent_text, MORNING_TASTE_HEX.bg_2, 4.5),
    wcag_morning_taste_gold_bg1 => (MORNING_TASTE_HEX.gold, MORNING_TASTE_HEX.bg_1, 4.5),
    wcag_morning_taste_gold_bg2 => (MORNING_TASTE_HEX.gold, MORNING_TASTE_HEX.bg_2, 4.5),

    wcag_night_taste_fg0_bg1 => (NIGHT_TASTE_HEX.fg_0, NIGHT_TASTE_HEX.bg_1, 7.0),
    wcag_night_taste_fg0_bg2 => (NIGHT_TASTE_HEX.fg_0, NIGHT_TASTE_HEX.bg_2, 7.0),
    wcag_night_taste_fg0_bg3 => (NIGHT_TASTE_HEX.fg_0, NIGHT_TASTE_HEX.bg_3, 7.0),
    wcag_night_taste_fg0_sidebar => (NIGHT_TASTE_HEX.fg_0, NIGHT_TASTE_HEX.sidebar, 7.0),
    wcag_night_taste_fg1_bg1 => (NIGHT_TASTE_HEX.fg_1, NIGHT_TASTE_HEX.bg_1, 4.5),
    wcag_night_taste_fg1_bg2 => (NIGHT_TASTE_HEX.fg_1, NIGHT_TASTE_HEX.bg_2, 4.5),
    wcag_night_taste_fg1_sidebar => (NIGHT_TASTE_HEX.fg_1, NIGHT_TASTE_HEX.sidebar, 4.5),
    wcag_night_taste_on_accent => (NIGHT_TASTE_HEX.on_accent, NIGHT_TASTE_HEX.accent, 4.5),
    wcag_night_taste_accent_text_bg1 => (NIGHT_TASTE_HEX.accent_text, NIGHT_TASTE_HEX.bg_1, 4.5),
    wcag_night_taste_accent_text_bg2 => (NIGHT_TASTE_HEX.accent_text, NIGHT_TASTE_HEX.bg_2, 4.5),
    wcag_night_taste_gold_bg1 => (NIGHT_TASTE_HEX.gold, NIGHT_TASTE_HEX.bg_1, 4.5),
    wcag_night_taste_gold_bg2 => (NIGHT_TASTE_HEX.gold, NIGHT_TASTE_HEX.bg_2, 4.5),
}

#[test]
fn dark_palette_dim_meets_wcag_aa_on_night_card() {
    let bg = hex_to_rgb(NIGHT_TASTE_HEX.bg_2).unwrap();
    let d = DARK_PALETTE.dim;
    let blended = (
        d.r * d.a + bg.0 * (1.0 - d.a),
        d.g * d.a + bg.1 * (1.0 - d.a),
        d.b * d.a + bg.2 * (1.0 - d.a),
    );
    let ratio = wcag_contrast_ratio(blended, bg);
    assert!(
        ratio >= 4.5,
        "DARK_PALETTE.dim on NIGHT_TASTE_HEX.bg_2 contrast {ratio:.2} < 4.5"
    );
}

#[test]
fn night_taste_matches_bordeaux_desktop_lightness_and_ladder() {
    assert_eq!(NIGHT_TASTE_HEX.bg_1, DARK_HEX.bg_1);
    assert_eq!(NIGHT_TASTE_HEX.bg_2, DARK_HEX.bg_2);
    assert_eq!(NIGHT_TASTE_HEX.bg_3, DARK_HEX.bg_3);

    let lum = |hex: &str| relative_luminance(hex_to_rgb(hex).unwrap());
    let l_sidebar = lum(NIGHT_TASTE_HEX.sidebar);
    let l_bg1 = lum(NIGHT_TASTE_HEX.bg_1);
    let l_bg2 = lum(NIGHT_TASTE_HEX.bg_2);
    let l_bg3 = lum(NIGHT_TASTE_HEX.bg_3);
    assert!(
        l_sidebar >= 0.009,
        "Night sidebar {} luminance {l_sidebar:.6} < 0.009 (too dark)",
        NIGHT_TASTE_HEX.sidebar
    );
    assert!(
        l_sidebar < l_bg1 && l_bg1 < l_bg2 && l_bg2 < l_bg3,
        "Night elevation ladder not monotonic: sidebar={l_sidebar:.6}, bg_1={l_bg1:.6}, bg_2={l_bg2:.6}, bg_3={l_bg3:.6}"
    );

    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let dark_css = fs::read_to_string(manifest.join("resources/style-dark.css")).unwrap();
    let (_, overrides) = dark_css
        .split_once("/* END GENERATED BORDEAUX PALETTE */")
        .expect("missing END GENERATED BORDEAUX PALETTE marker");

    for token in [
        "@define-color sidebar_bg_color #1E181B;",
        "@define-color window_bg_color #201A1D;",
        "@define-color card_bg_color #2B2327;",
        "@define-color popover_bg_color #362C31;",
        "@define-color accent_color #F2A8BA;",
        "@define-color gold_color #D2B88E;",
        "@define-color mood_quiet_color #63B4C4;",
    ] {
        assert!(
            overrides.contains(token),
            "post-marker style-dark.css missing {token}"
        );
    }
}

#[test]
fn light_palette_dim_meets_wcag_aa_on_morning_parchment_card() {
    let bg = hex_to_rgb(MORNING_TASTE_HEX.bg_2).unwrap();
    let d = LIGHT_PALETTE.dim;
    let blended = (
        d.r * d.a + bg.0 * (1.0 - d.a),
        d.g * d.a + bg.1 * (1.0 - d.a),
        d.b * d.a + bg.2 * (1.0 - d.a),
    );
    let ratio = wcag_contrast_ratio(blended, bg);
    assert!(
        ratio >= 4.5,
        "LIGHT_PALETTE.dim on MORNING_TASTE_HEX.bg_2 contrast {ratio:.2} < 4.5"
    );
}

#[test]
fn cvd_teal_series_meets_wcag_aa_on_dark_and_light_cards() {
    let dark_bg = hex_to_rgb(NIGHT_TASTE_HEX.bg_2).unwrap();
    let light_bg = hex_to_rgb(MORNING_TASTE_HEX.bg_2).unwrap();
    let d_ratio = wcag_contrast_ratio(
        (
            DARK_PALETTE.teal.r,
            DARK_PALETTE.teal.g,
            DARK_PALETTE.teal.b,
        ),
        dark_bg,
    );
    let l_ratio = wcag_contrast_ratio(
        (
            LIGHT_PALETTE.teal.r,
            LIGHT_PALETTE.teal.g,
            LIGHT_PALETTE.teal.b,
        ),
        light_bg,
    );
    assert!(d_ratio >= 4.5, "dark teal contrast {d_ratio:.2} < 4.5");
    assert!(l_ratio >= 4.5, "light teal contrast {l_ratio:.2} < 4.5");
    assert_eq!(DARK_PALETTE.series("teal"), DARK_PALETTE.teal);
    assert_eq!(LIGHT_PALETTE.series("teal"), LIGHT_PALETTE.teal);
}

#[test]
fn css_resources_and_icons_match_canonical_repo_assets() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.parent().unwrap().parent().unwrap();

    for css in [
        "style.css",
        "style-dark.css",
        "style-popover.css",
        "style-popover-dark.css",
        "monitor.css",
        "system.css",
    ] {
        let a = manifest.join("resources").join(css);
        assert!(a.is_file(), "missing CSS resource {}", a.display());
    }
    let light_css = fs::read_to_string(manifest.join("resources/style.css")).unwrap();
    let dark_css = fs::read_to_string(manifest.join("resources/style-dark.css")).unwrap();
    assert!(light_css.contains("/* BEGIN GENERATED BORDEAUX PALETTE */"));
    assert!(light_css.contains("/* END GENERATED BORDEAUX PALETTE */"));
    assert!(dark_css.contains("/* BEGIN GENERATED BORDEAUX PALETTE */"));
    assert!(dark_css.contains("/* END GENERATED BORDEAUX PALETTE */"));

    for icon in [
        "io.github.hamzagouda.Asusius.svg",
        "io.github.hamzagouda.Asusius-symbolic.svg",
    ] {
        let res = fs::read(
            manifest
                .join("resources/icons/hicolor/scalable/apps")
                .join(icon),
        )
        .unwrap();
        let data = fs::read(root.join("data/icons/hicolor/scalable/apps").join(icon)).unwrap();
        assert_eq!(res, data, "icon drift detected for {icon}");
    }
    assert_eq!(ACCENT_BORDEAUX, "#9E2A47");
    assert_eq!(ACCENT_OXBLOOD_NOIR, "#A82A3E");
    assert_eq!(ACCENT_MERLOT_DAY, "#7A1C34");
}

#[test]
fn lean_renderer_discovers_distro_icds_excludes_nvidia_and_isolates_vulkan_ngl() {
    let dir = tempdir().unwrap();
    let vk_dir = dir.path().join("vulkan/icd.d");
    let egl_dir = dir.path().join("glvnd/egl_vendor.d");
    let drm_dir = dir.path().join("sys/class/drm");
    fs::create_dir_all(&vk_dir).unwrap();
    fs::create_dir_all(&egl_dir).unwrap();
    fs::create_dir_all(drm_dir.join("card1/device")).unwrap();
    fs::create_dir_all(drm_dir.join("card0/device")).unwrap();

    fs::write(vk_dir.join("intel_icd.x86_64.json"), "{}").unwrap();
    fs::write(vk_dir.join("nvidia_icd.json"), "{}").unwrap();
    fs::write(egl_dir.join("10_nvidia.json"), "{}").unwrap();
    fs::write(egl_dir.join("50_mesa.json"), "{}").unwrap();
    fs::write(egl_dir.join("55_nvidia_mesa.json"), "{}").unwrap();

    fs::write(drm_dir.join("card0/device/vendor"), "0x10de\n").unwrap();
    fs::write(drm_dir.join("card0/device/device"), "0x2dd5\n").unwrap();
    fs::write(drm_dir.join("card1/device/vendor"), "0x8086\n").unwrap();
    fs::write(drm_dir.join("card1/device/device"), "0xa78b\n").unwrap();

    let icds = find_intel_vulkan_icds(&[vk_dir.as_path()]);
    assert_eq!(icds.len(), 1);
    assert!(icds[0].ends_with("intel_icd.x86_64.json"));

    let egls = find_mesa_egl_vendors(&[egl_dir.as_path()]);
    assert_eq!(egls.len(), 1);
    assert!(egls[0].ends_with("50_mesa.json"));

    assert_eq!(
        find_intel_drm_device_id(&drm_dir).as_deref(),
        Some("8086:a78b!")
    );

    let plan_vk = resolve_renderer_plan(
        None,
        Some("intel-vulkan"),
        &drm_dir,
        &[vk_dir.as_path()],
        &[egl_dir.as_path()],
    );
    assert_eq!(plan_vk.active_label, "intel-vulkan");
    assert_eq!(plan_vk.gsk_renderer.as_deref(), Some("vulkan"));
    assert_eq!(plan_vk.mesa_vk_device_select.as_deref(), Some("8086:a78b!"));
    assert!(plan_vk
        .vk_driver_files
        .as_deref()
        .unwrap()
        .contains("intel_icd"));
    assert!(!plan_vk
        .egl_vendor_library_filenames
        .as_deref()
        .unwrap()
        .contains("nvidia"));

    let plan_ngl = resolve_renderer_plan(
        None,
        Some("intel-ngl"),
        &drm_dir,
        &[vk_dir.as_path()],
        &[egl_dir.as_path()],
    );
    assert_eq!(plan_ngl.active_label, "intel-ngl");
    assert_eq!(plan_ngl.gsk_renderer.as_deref(), Some("ngl"));

    let empty = dir.path().join("empty");
    let fb = resolve_renderer_plan(
        None,
        Some("intel-vulkan"),
        &empty,
        &[empty.as_path()],
        &[empty.as_path()],
    );
    assert_eq!(fb.gsk_renderer.as_deref(), Some("cairo"));
}

macro_rules! renderer_mode_cases {
    ($($fn_name:ident => ($preset:expr, $want:expr, $exp_lbl:expr, $exp_gsk:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let d = Path::new("/nonexistent-asusius-test");
                let p = resolve_renderer_plan($preset, $want, d, &[d], &[d]);
                assert_eq!(p.active_label, $exp_lbl);
                assert_eq!(p.gsk_renderer.as_deref(), $exp_gsk);
            }
        )+
    };
}

renderer_mode_cases! {
    rm_preset_wins => (Some("ngl"), Some("cairo"), "ngl", None),
    rm_default_empty => (None, Some(""), "default", None),
    rm_default_word => (None, Some("default"), "default", None),
    rm_none_env => (None, None, "cairo", Some("cairo")),
    rm_cairo => (None, Some("cairo"), "cairo", Some("cairo")),
    rm_gl => (None, Some("gl"), "gl", Some("gl")),
    rm_ngl => (None, Some("ngl"), "ngl", Some("ngl")),
    rm_vulkan => (None, Some("vulkan"), "vulkan", Some("vulkan")),
    rm_unknown_falls_back_cairo => (None, Some("weird"), "cairo", Some("cairo")),
    rm_fallback_intel_vk_no_icd => (None, Some("intel-vulkan"), "cairo", Some("cairo")),
    rm_fallback_intel_ngl_no_egl => (None, Some("intel-ngl"), "cairo", Some("cairo")),
}

macro_rules! prefs_normalize_cases {
    ($($fn_name:ident => ($s:expr, $t:expr, $d:expr, $es:expr, $et:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let p = UiPrefs { scheme: $s.into(), temp_unit: $t.into(), dismissed_setup: $d }.normalize();
                assert_eq!(p.scheme, $es);
                assert_eq!(p.temp_unit, $et);
                assert_eq!(p.dismissed_setup, $d);
            }
        )+
    };
}

prefs_normalize_cases! {
    pn_sys_c => ("system", "C", false, "system", "C"),
    pn_dark_f => ("dark", "F", true, "dark", "F"),
    pn_light_c => ("light", "C", false, "light", "C"),
    pn_bad_scheme => ("neon", "C", false, "system", "C"),
    pn_bad_temp => ("dark", "K", true, "dark", "C"),
    pn_both_bad => ("", "", false, "system", "C"),
}

#[test]
fn prefs_save_and_corrupt_load_roundtrip() {
    let dir = tempdir().unwrap();
    let p = dir.path().join("ui.json");
    assert_eq!(UiPrefs::load_from(&p), UiPrefs::default());

    let custom = UiPrefs {
        scheme: "dark".into(),
        temp_unit: "F".into(),
        dismissed_setup: true,
    };
    custom.save_to(&p).unwrap();
    assert_eq!(UiPrefs::load_from(&p), custom);

    fs::write(&p, "{corrupt json").unwrap();
    assert_eq!(UiPrefs::load_from(&p), UiPrefs::default());
}
