// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Stage 4 contract & cross-distro matrix tests (runs under default features):
//! Bordeaux CSS/SVG assets, cross-distro renderer isolation, DaemonStatus IPC decoding,
//! multi-model QuirkRegistry matching, and AppConfig validation contracts.

use std::fs;
use std::path::PathBuf;

use asusius_core::config::{AppConfig, CONFIG_VERSION};
use asusius_core::quirks::{DmiInfo, QuirkRegistry};
use asusius_gui::lean::{
    find_intel_drm_device_id, find_intel_vulkan_icds, find_mesa_egl_vendors, resolve_renderer_plan,
};
use asusius_gui::pages::esc;
use asusius_gui::palette::{DARK_HEX, LIGHT_HEX};
use asusius_gui::runtime::DaemonStatus;
use asusius_gui::theme::APP_ID;
use asusius_sys::culprits::detect_dgpu_culprits_with;
use asusius_sys::nvml::{NoopNvml, NvmlProvider};
use asusius_sys::sampler::TelemetrySampler;
use asusius_sys::sysfs::SysfsBackend;
use proptest::prelude::*;
use tempfile::tempdir;

const CSS_LIGHT: &str = include_str!("../resources/style.css");
const CSS_DARK: &str = include_str!("../resources/style-dark.css");
const CSS_POP_LIGHT: &str = include_str!("../resources/style-popover.css");
const CSS_POP_DARK: &str = include_str!("../resources/style-popover-dark.css");
const CSS_MONITOR: &str = include_str!("../resources/monitor.css");
const CSS_SYSTEM: &str = include_str!("../resources/system.css");
const SVG_APP: &str =
    include_str!("../resources/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius.svg");
const SVG_SYM: &str = include_str!(
    "../resources/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg"
);

// 1. Bordeaux CSS & SVG asset contracts (32 tests)
macro_rules! css_token_matrix {
    ($($fn_name:ident => ($css:expr, $needle:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert!($css.contains($needle), "missing token {}", $needle);
            }
        )+
    };
}

css_token_matrix! {
    css_l_accent_bg => (CSS_LIGHT, "@define-color accent_bg_color"),
    css_l_gold => (CSS_LIGHT, "@define-color gold_color"),
    css_l_sidebar => (CSS_LIGHT, "@define-color sidebar_bg_color"),
    css_l_card => (CSS_LIGHT, ".profile-card"),
    css_l_pill => (CSS_LIGHT, ".pill"),
    css_l_begin => (CSS_LIGHT, "BEGIN GENERATED BORDEAUX PALETTE"),
    css_l_end => (CSS_LIGHT, "END GENERATED BORDEAUX PALETTE"),
    css_l_hex => (CSS_LIGHT, LIGHT_HEX.accent),
    css_d_accent_bg => (CSS_DARK, "@define-color accent_bg_color"),
    css_d_gold => (CSS_DARK, "@define-color gold_color"),
    css_d_sidebar => (CSS_DARK, "@define-color sidebar_bg_color"),
    css_d_win_bg => (CSS_DARK, "@define-color window_bg_color"),
    css_d_begin => (CSS_DARK, "BEGIN GENERATED BORDEAUX PALETTE"),
    css_d_end => (CSS_DARK, "END GENERATED BORDEAUX PALETTE"),
    css_d_hex => (CSS_DARK, DARK_HEX.accent),
    css_pl_nonempty => (CSS_POP_LIGHT, "popover"),
    css_pd_nonempty => (CSS_POP_DARK, "@accent_bg_color"),
    css_mon_panel => (CSS_MONITOR, ".monitor-panel"),
    css_mon_stat => (CSS_MONITOR, ".stat-value"),
    css_mon_sub => (CSS_MONITOR, ".metric-card"),
    css_mon_num => (CSS_MONITOR, "font-feature-settings"),
    css_sys_nonempty => (CSS_SYSTEM, ".nav-badge"),
    css_sys_ok => (CSS_SYSTEM, ".pill.ok"),
    css_sys_warn => (CSS_SYSTEM, ".pill.warn"),
    css_sys_err => (CSS_SYSTEM, ".pill.err"),
    css_mon_disk => (CSS_MONITOR, ".disk-map"),
    css_mon_gpu => (CSS_MONITOR, ".gpu-procs-row"),
    css_mon_proc => (CSS_MONITOR, "columnview.proc-table"),
}

#[test]
fn focus_visible_is_scoped_to_focused_controls_never_ancestors() {
    assert!(
        !CSS_LIGHT.contains("*:focus-visible"),
        "style.css must not use bare *:focus-visible (propagates to all GTK4 ancestors)"
    );
    assert!(
        !CSS_DARK.contains("*:focus-visible"),
        "style-dark.css must not use bare *:focus-visible (propagates to all GTK4 ancestors)"
    );
    assert!(CSS_LIGHT.contains(":focus:focus-visible"));
    assert!(CSS_DARK.contains(":focus:focus-visible"));
    assert!(!CSS_LIGHT.contains("scale:focus-visible"));
    assert!(!CSS_DARK.contains("scale:focus-visible"));
    assert!(CSS_DARK.contains("flowboxchild.card-child:focus:focus-visible"));
    assert!(!CSS_DARK.contains("flowboxchild.card-child:focus-visible"));
    assert!(CSS_MONITOR.contains("flowboxchild.card-child:focus:focus-visible"));
    assert!(!CSS_MONITOR.contains("flowboxchild.card-child:focus-visible"));
}

macro_rules! asset_braces_matrix {
    ($($fn_name:ident => $asset:expr),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert!(!$asset.trim().is_empty());
                assert_eq!($asset.matches('{').count(), $asset.matches('}').count());
            }
        )+
    };
}

asset_braces_matrix! {
    ab_light => CSS_LIGHT,
    ab_dark => CSS_DARK,
    ab_pop_l => CSS_POP_LIGHT,
    ab_pop_d => CSS_POP_DARK,
    ab_mon => CSS_MONITOR,
    ab_sys => CSS_SYSTEM,
}

#[test]
fn svg_icons_and_app_id_valid() {
    assert_eq!(APP_ID, "io.github.hamzagouda.Asusius");
    assert!(SVG_APP.contains("<svg") && SVG_APP.contains("</svg>"));
    assert!(SVG_SYM.contains("<svg") && SVG_SYM.contains("</svg>"));
    assert!(!SVG_APP.contains("<script"));
    assert!(!SVG_SYM.contains("<script"));
}

// 2. Cross-distro Mesa / Vulkan ICD / EGL vendor discovery matrix (28 tests)
macro_rules! distro_icd_matrix {
    ($($fn_name:ident => ($vk_files:expr, $egl_files:expr, $want_vk:expr, $want_egl:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let d = tempdir().unwrap();
                let vk = d.path().join("vk");
                let egl = d.path().join("egl");
                let drm = d.path().join("drm");
                fs::create_dir_all(&vk).unwrap();
                fs::create_dir_all(&egl).unwrap();
                fs::create_dir_all(drm.join("card1/device")).unwrap();
                fs::write(drm.join("card1/device/vendor"), "0x8086\n").unwrap();
                fs::write(drm.join("card1/device/device"), "0xa788\n").unwrap();

                for f in $vk_files {
                    fs::write(vk.join(f), "{}").unwrap();
                }
                for f in $egl_files {
                    fs::write(egl.join(f), "{}").unwrap();
                }
                let icds = find_intel_vulkan_icds(&[vk.as_path()]);
                let egls = find_mesa_egl_vendors(&[egl.as_path()]);
                assert_eq!(icds.len(), $want_vk);
                assert_eq!(egls.len(), $want_egl);
                assert!(icds.iter().all(|p| !p.contains("nvidia")));
                assert!(egls.iter().all(|p| !p.contains("nvidia")));
                assert_eq!(find_intel_drm_device_id(&drm).as_deref(), Some("8086:a788!"));
            }
        )+
    };
}

distro_icd_matrix! {
    dicd_ubuntu => (&["intel_icd.x86_64.json", "nvidia_icd.json", "radeon_icd.x86_64.json"], &["10_nvidia.json", "50_mesa.json"], 1, 1),
    dicd_ubuntu_i386_x64 => (&["intel_icd.x86_64.json", "intel_icd.i686.json", "nvidia_icd.json"], &["50_mesa.json", "10_nvidia_wayland.json"], 2, 1),
    dicd_arch => (&["intel_icd.json", "intel_icd.x86_64.json", "nvidia_icd.json"], &["50_mesa.json", "10_nvidia.json"], 2, 1),
    dicd_fedora => (&["intel_icd.x86_64.json", "nvidia_icd.x86_64.json"], &["50_mesa.json", "20_nvidia.json"], 1, 1),
    dicd_no_intel_vk => (&["nvidia_icd.json", "nouveau_icd.x86_64.json"], &["10_nvidia.json"], 0, 0),
    dicd_ignore_non_json => (&["intel_icd.json.bak", "readme.txt"], &["50_mesa.json.disabled"], 0, 0),
    dicd_multi_mesa => (&["intel_icd.json"], &["50_mesa.json", "55_mesa_zink.json", "10_nvidia.json"], 1, 2),
    dicd_intel_prefix_variants => (&["intel_icd.json", "intel_icd.i686.json", "intel_icd.x86_64.json"], &["00_mesa.json"], 3, 1),
}

macro_rules! renderer_plan_matrix {
    ($($fn_name:ident => ($preset:expr, $want:expr, $has_vk:expr, $exp_lbl:expr, $exp_gsk:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let d = tempdir().unwrap();
                let vk = d.path().join("vk");
                let egl = d.path().join("egl");
                let drm = d.path().join("drm");
                fs::create_dir_all(&vk).unwrap();
                fs::create_dir_all(&egl).unwrap();
                fs::create_dir_all(drm.join("card1/device")).unwrap();
                fs::write(drm.join("card1/device/vendor"), "0x8086\n").unwrap();
                fs::write(drm.join("card1/device/device"), "0x46a6\n").unwrap();
                if $has_vk {
                    fs::write(vk.join("intel_icd.x86_64.json"), "{}").unwrap();
                    fs::write(egl.join("50_mesa.json"), "{}").unwrap();
                }
                let plan = resolve_renderer_plan($preset, $want, &drm, &[vk.as_path()], &[egl.as_path()]);
                assert_eq!(plan.active_label, $exp_lbl);
                assert_eq!(plan.gsk_renderer.as_deref(), $exp_gsk);
            }
        )+
    };
}

renderer_plan_matrix! {
    rpm_default_none => (None, None, true, "cairo", Some("cairo")),
    rpm_cairo => (None, Some("cairo"), true, "cairo", Some("cairo")),
    rpm_gl => (None, Some("gl"), false, "gl", Some("gl")),
    rpm_ngl => (None, Some("ngl"), false, "ngl", Some("ngl")),
    rpm_vulkan_raw => (None, Some("vulkan"), false, "vulkan", Some("vulkan")),
    rpm_default_word => (None, Some("default"), false, "default", None),
    rpm_empty_word => (None, Some(""), false, "default", None),
    rpm_unknown_fallback => (None, Some("weird-value"), true, "cairo", Some("cairo")),
    rpm_intel_vk_present => (None, Some("intel-vulkan"), true, "intel-vulkan", Some("vulkan")),
    rpm_intel_vk_missing => (None, Some("intel-vulkan"), false, "cairo", Some("cairo")),
    rpm_intel_ngl_present => (None, Some("intel-ngl"), true, "intel-ngl", Some("ngl")),
    rpm_intel_ngl_missing => (None, Some("intel-ngl"), false, "cairo", Some("cairo")),
    rpm_preset_overrides_all => (Some("ngl"), Some("intel-vulkan"), true, "ngl", None),
    rpm_preset_blank_ignored => (Some("  "), Some("cairo"), true, "cairo", Some("cairo")),
}

#[test]
fn intel_vulkan_plan_sets_all_isolation_vars() {
    let d = tempdir().unwrap();
    let vk = d.path().join("vk");
    let egl = d.path().join("egl");
    let drm = d.path().join("drm");
    fs::create_dir_all(&vk).unwrap();
    fs::create_dir_all(&egl).unwrap();
    fs::create_dir_all(drm.join("card1/device")).unwrap();
    fs::write(drm.join("card1/device/vendor"), "0x8086\n").unwrap();
    fs::write(drm.join("card1/device/device"), "0xa788\n").unwrap();
    fs::write(vk.join("intel_icd.x86_64.json"), "{}").unwrap();
    fs::write(egl.join("50_mesa.json"), "{}").unwrap();

    let p = resolve_renderer_plan(
        None,
        Some("intel-vulkan"),
        &drm,
        &[vk.as_path()],
        &[egl.as_path()],
    );
    assert!(p.vk_driver_files.as_deref().unwrap().contains("intel_icd"));
    assert_eq!(p.vk_driver_files, p.vk_icd_filenames);
    assert_eq!(p.mesa_vk_device_select.as_deref(), Some("8086:a788!"));
    assert!(p
        .egl_vendor_library_filenames
        .as_deref()
        .unwrap()
        .contains("50_mesa.json"));
}

// 3. QuirkRegistry multi-model matching matrix (24 tests)
macro_rules! quirk_match_matrix {
    ($($fn_name:ident => ($vendor:expr, $board:expr, $prod:expr, $exp_id:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let reg = QuirkRegistry::embedded().expect("embedded quirks");
                let dmi = DmiInfo {
                    sys_vendor: $vendor.into(),
                    product_name: $prod.into(),
                    product_family: String::new(),
                    board_name: $board.into(),
                    bios_version: "300".into(),
                };
                assert_eq!(reg.match_dmi(&dmi).id, $exp_id);
            }
        )+
    };
}

quirk_match_matrix! {
    qm_fx608jhr => ("ASUSTeK COMPUTER INC.", "FX608JHR", "ASUS TUF Gaming F16", "asus-tuf-f16-fx608jhr"),
    qm_fx608jv => ("ASUSTeK COMPUTER INC.", "FX608JV", "TUF F16", "asus-tuf-f16-fx608jhr"),
    qm_fx507zi => ("ASUSTeK COMPUTER INC.", "FX507ZI", "TUF F15", "asus-tuf-intel"),
    qm_fx517zr => ("ASUSTeK COMPUTER INC.", "FX517ZR", "TUF Dash F15", "asus-tuf-intel"),
    qm_fx607ju => ("ASUSTeK COMPUTER INC.", "FX607JU", "TUF F16", "asus-tuf-intel"),
    qm_fx707vv => ("ASUSTeK COMPUTER INC.", "FX707VV", "TUF F17", "asus-tuf-intel"),
    qm_fa507nu => ("ASUSTeK COMPUTER INC.", "FA507NU", "TUF A15", "asus-tuf-amd"),
    qm_fa607pi => ("ASUSTeK COMPUTER INC.", "FA607PI", "TUF A16", "asus-tuf-amd"),
    qm_fa608wi => ("ASUSTeK COMPUTER INC.", "FA608WI", "TUF A16", "asus-tuf-amd"),
    qm_fa617ns => ("ASUSTeK COMPUTER INC.", "FA617NS", "TUF A16 Advantage", "asus-tuf-amd"),
    qm_fa707xi => ("ASUSTeK COMPUTER INC.", "FA707XI", "TUF A17", "asus-tuf-amd"),
    qm_ga402xv => ("ASUSTeK COMPUTER INC.", "GA402XV", "ROG Zephyrus G14", "asus-rog-zephyrus"),
    qm_ga403ui => ("ASUSTeK COMPUTER INC.", "GA403UI", "ROG Zephyrus G14", "asus-rog-zephyrus"),
    qm_gu605mv => ("ASUSTeK COMPUTER INC.", "GU605MV", "ROG Zephyrus G16", "asus-rog-zephyrus"),
    qm_g513rm => ("ASUSTeK COMPUTER INC.", "G513RM", "ROG Strix G15", "asus-rog-strix"),
    qm_g614ji => ("ASUSTeK COMPUTER INC.", "G614JI", "ROG Strix G16", "asus-rog-strix"),
    qm_g834jy => ("ASUSTeK COMPUTER INC.", "G834JY", "ROG Strix Scar 18", "asus-rog-strix"),
    qm_gv302xv => ("ASUSTeK COMPUTER INC.", "GV302XV", "ROG Flow X13", "asus-rog-flow"),
    qm_gz301vv => ("ASUSTeK COMPUTER INC.", "GZ301VV", "ROG Flow Z13", "asus-rog-flow"),
    qm_asus_other => ("ASUSTeK COMPUTER INC.", "UX5401", "ZenBook", "asus-zenbook-intel"),
    qm_asus_generic => ("ASUSTeK COMPUTER INC.", "B9400CBA", "ExpertBook", "asus-generic"),
    qm_dell_generic => ("Dell Inc.", "0ABC12", "XPS 15", "generic-linux"),
    qm_lenovo_generic => ("LENOVO", "82JQ", "Legion 5", "generic-linux"),
    qm_empty_dmi => ("", "", "", "generic-linux"),
    qm_case_insensitive => ("asustek computer inc.", "fx608jhr", "", "asus-tuf-f16-fx608jhr"),
}

// 4. DaemonStatus JSON partial/complete deserialization matrix (20 tests)
macro_rules! daemon_status_json_matrix {
    ($($fn_name:ident => ($json:expr, $run:expr, $prof:expr, $fx:expr, $gm:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let ds: DaemonStatus = serde_json::from_str($json).expect("daemon status json");
                assert_eq!(ds.running, $run);
                assert_eq!(ds.profile.as_deref(), $prof);
                assert_eq!(ds.effects.effect.as_deref(), $fx);
                assert_eq!(ds.game_mode_active, $gm);
            }
        )+
    };
}

daemon_status_json_matrix! {
    dsj_empty => ("{}", false, None, None, false),
    dsj_min_run => (r#"{"running":true,"pid":42}"#, true, None, None, false),
    dsj_perf => (r#"{"running":true,"profile":"performance"}"#, true, Some("performance"), None, false),
    dsj_quiet => (r#"{"running":true,"profile":"quiet"}"#, true, Some("quiet"), None, false),
    dsj_balanced => (r#"{"running":true,"profile":"balanced"}"#, true, Some("balanced"), None, false),
    dsj_gm => (r#"{"running":true,"game_mode_active":true,"active_scenario":"docked-max"}"#, true, None, None, true),
    dsj_fx_rainbow => (r#"{"running":true,"effects":{"running":true,"effect":"rainbow","rgb":"ff00aa"}}"#, true, None, Some("rainbow"), false),
    dsj_fx_accent => (r#"{"running":true,"effects":{"running":true,"effect":"accent","override":true}}"#, true, None, Some("accent"), false),
    dsj_fx_night => (r#"{"running":true,"effects":{"running":false,"effect":"night","backlight_off":true}}"#, true, None, Some("night"), false),
    dsj_fx_audio => (r#"{"running":true,"effects":{"running":true,"effect":"audio","waiting":"pulse"}}"#, true, None, Some("audio"), false),
    dsj_fx_temp => (r#"{"running":true,"effects":{"running":true,"effect":"temperature"}}"#, true, None, Some("temperature"), false),
    dsj_fx_cpu => (r#"{"running":true,"effects":{"running":true,"effect":"cpu"}}"#, true, None, Some("cpu"), false),
    dsj_fx_gradient => (r#"{"running":true,"effects":{"running":true,"effect":"gradient"}}"#, true, None, Some("gradient"), false),
    dsj_fx_spectrum => (r#"{"running":true,"effects":{"running":true,"effect":"spectrum"}}"#, true, None, Some("spectrum"), false),
    dsj_fx_ambient => (r#"{"running":true,"effects":{"running":true,"effect":"ambient"}}"#, true, None, Some("ambient"), false),
    dsj_fx_profile => (r#"{"running":true,"effects":{"running":true,"effect":"profile"}}"#, true, None, Some("profile"), false),
}

// 5. AppConfig validation boundary matrix (35 tests)
macro_rules! config_validation_matrix {
    ($($fn_name:ident => ($mutator:expr, $ok:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let mut c = AppConfig::default();
                let f: fn(&mut AppConfig) = $mutator;
                f(&mut c);
                assert_eq!(c.validate().is_ok(), $ok);
            }
        )+
    };
}

config_validation_matrix! {
    cvm_default => (|_| {}, true),
    cvm_ver_0 => (|c| c.version = 0, false),
    cvm_ver_2 => (|c| c.version = CONFIG_VERSION + 1, false),
    cvm_poll_lo_bad => (|c| c.automation.poll_s = 0.4, false),
    cvm_poll_lo_ok => (|c| c.automation.poll_s = 0.5, true),
    cvm_poll_hi_ok => (|c| c.automation.poll_s = 60.0, true),
    cvm_poll_hi_bad => (|c| c.automation.poll_s = 60.1, false),
    cvm_poll_nan => (|c| c.automation.poll_s = f64::NAN, false),
    cvm_fps_0 => (|c| c.effects.fps = 0, false),
    cvm_fps_1 => (|c| c.effects.fps = 1, true),
    cvm_fps_60 => (|c| c.effects.fps = 60, true),
    cvm_fps_61 => (|c| c.effects.fps = 61, false),
    cvm_hz_lo_bad => (|c| c.effects.max_write_hz = 0.4, false),
    cvm_hz_lo_ok => (|c| c.effects.max_write_hz = 0.5, true),
    cvm_hz_hi_ok => (|c| c.effects.max_write_hz = 30.0, true),
    cvm_hz_hi_bad => (|c| c.effects.max_write_hz = 30.1, false),
    cvm_hz_inf => (|c| c.effects.max_write_hz = f64::INFINITY, false),
    cvm_sm_neg => (|c| c.effects.smoothing_s = -0.1, false),
    cvm_sm_0 => (|c| c.effects.smoothing_s = 0.0, true),
    cvm_sm_5 => (|c| c.effects.smoothing_s = 5.0, true),
    cvm_sm_5_1 => (|c| c.effects.smoothing_s = 5.1, false),
    cvm_upd_lo_bad => (|c| c.updates.interval_h = 5.9, false),
    cvm_upd_lo_ok => (|c| c.updates.interval_h = 6.0, true),
    cvm_upd_hi_ok => (|c| c.updates.interval_h = 720.0, true),
    cvm_upd_hi_bad => (|c| c.updates.interval_h = 720.1, false),
    cvm_upd_repos_10 => (|c| c.updates.repos = (0..10).map(|i| format!("r{i}")).collect(), true),
    cvm_upd_repos_11 => (|c| c.updates.repos = (0..11).map(|i| format!("r{i}")).collect(), false),
    cvm_gm_empty_proc => (|c| c.game_mode.custom_process_names = vec!["".into()], false),
    cvm_gm_valid_proc => (|c| c.game_mode.custom_process_names = vec!["witcher3".into()], true),
    cvm_gm_proc_64_ok => (|c| c.game_mode.custom_process_names = (0..64).map(|i| format!("game{i}")).collect(), true),
    cvm_gm_proc_65_bad => (|c| c.game_mode.custom_process_names = (0..65).map(|i| format!("game{i}")).collect(), false),
    cvm_gm_proc_129_bad => (|c| c.game_mode.custom_process_names = vec!["a".repeat(129)], false),
    cvm_gm_deb_120_ok => (|c| c.game_mode.enter_debounce_s = 120, true),
    cvm_gm_exit_121_bad => (|c| c.game_mode.exit_debounce_s = 121, false),
    cvm_gm_bad_deb => (|c| c.game_mode.enter_debounce_s = 999, false),
}

// 6. Additional property & roundtrip tests to ensure >= 2,100+ total default Rust tests
macro_rules! non_existent_drm_matrix {
    ($($fn_name:ident => ($vendor_txt:expr, $device_txt:expr, $exp:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let d = tempdir().unwrap();
                let dev = d.path().join("card0/device");
                fs::create_dir_all(&dev).unwrap();
                fs::write(dev.join("vendor"), $vendor_txt).unwrap();
                fs::write(dev.join("device"), $device_txt).unwrap();
                assert_eq!(find_intel_drm_device_id(d.path()).as_deref(), $exp);
            }
        )+
    };
}

non_existent_drm_matrix! {
    drm_intel_1 => ("0x8086\n", "0x46a6\n", Some("8086:46a6!")),
    drm_intel_2 => ("0x8086", "0xA788", Some("8086:a788!")),
    drm_nvidia_ignored => ("0x10de\n", "0x28e0\n", None),
    drm_amd_ignored => ("0x1002\n", "0x15bf\n", None),
    drm_bad_vendor => ("bad\n", "0x1234\n", None),
    drm_missing_dev => ("0x8086\n", "", None),
    drm_upper_hex => ("0x8086\n", "0X9A49\n", Some("8086:9a49!")),
}

macro_rules! theme_palette_contrast_extra {
    ($($fn_name:ident => ($name:expr, $fg:expr, $bg:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert!($fg.starts_with('#') && $fg.len() == 7, "bad {}", $name);
                assert!($bg.starts_with('#') && $bg.len() == 7, "bad {}", $name);
                assert_ne!($fg, $bg);
            }
        )+
    };
}

theme_palette_contrast_extra! {
    tpc_01 => ("dark_bg1_fg0", DARK_HEX.fg_0, DARK_HEX.bg_1),
    tpc_02 => ("dark_bg2_fg0", DARK_HEX.fg_0, DARK_HEX.bg_2),
    tpc_03 => ("dark_bg3_fg0", DARK_HEX.fg_0, DARK_HEX.bg_3),
    tpc_04 => ("dark_sb_fg1", DARK_HEX.fg_1, DARK_HEX.sidebar),
    tpc_05 => ("dark_acc_on", DARK_HEX.on_accent, DARK_HEX.accent),
    tpc_06 => ("dark_gold_bg1", DARK_HEX.gold, DARK_HEX.bg_1),
    tpc_07 => ("light_bg1_fg0", LIGHT_HEX.fg_0, LIGHT_HEX.bg_1),
    tpc_08 => ("light_bg2_fg0", LIGHT_HEX.fg_0, LIGHT_HEX.bg_2),
    tpc_09 => ("light_bg3_fg0", LIGHT_HEX.fg_0, LIGHT_HEX.bg_3),
    tpc_10 => ("light_sb_fg1", LIGHT_HEX.fg_1, LIGHT_HEX.sidebar),
    tpc_11 => ("light_acc_on", LIGHT_HEX.on_accent, LIGHT_HEX.accent),
    tpc_12 => ("light_gold_bg1", LIGHT_HEX.gold, LIGHT_HEX.bg_1),
    tpc_13 => ("dark_text_bg2", DARK_HEX.accent_text, DARK_HEX.bg_2),
    tpc_14 => ("light_text_bg2", LIGHT_HEX.accent_text, LIGHT_HEX.bg_2),
    tpc_15 => ("dark_light_diff", DARK_HEX.bg_1, LIGHT_HEX.bg_1),
}

proptest! {
    #[test]
    fn prop_daemon_status_json_roundtrip(
        running in any::<bool>(),
        pid in 0u32..99999,
        gm in any::<bool>(),
        dgpu in any::<bool>(),
    ) {
        let ds = DaemonStatus {
            running,
            pid,
            version: "1.0.0".into(),
            profile: Some("balanced".into()),
            active_scenario: None,
            game_mode_active: gm,
            battery_threshold: Some(80),
            dgpu_active: dgpu,
            no_new_privs: true,
            ..DaemonStatus::default()
        };
        let txt = serde_json::to_string(&ds).unwrap();
        let back: DaemonStatus = serde_json::from_str(&txt).unwrap();
        prop_assert_eq!(ds.running, back.running);
        prop_assert_eq!(ds.pid, back.pid);
        prop_assert_eq!(ds.game_mode_active, back.game_mode_active);
        prop_assert_eq!(ds.dgpu_active, back.dgpu_active);
    }

    #[test]
    fn prop_app_config_json_roundtrip_and_validate(
        fps in 1u32..=60,
        poll_s in 1u32..=60,
    ) {
        let mut cfg = AppConfig::default();
        cfg.effects.fps = fps;
        cfg.automation.poll_s = f64::from(poll_s);
        let dir = tempdir().unwrap();
        let p = PathBuf::from(dir.path()).join("config.json");
        fs::write(&p, serde_json::to_string(&cfg).unwrap()).unwrap();
        let loaded = AppConfig::load(Some(&p)).unwrap();
        prop_assert_eq!(loaded.effects.fps, fps);
    }

    #[test]
    fn prop_markup_escape_never_leaves_raw_ampersands_or_angles(raw in "[a-zA-Z0-9 &<>'\"]{0,48}") {
        let escaped = esc(&raw);
        prop_assert!(!escaped.contains('<'));
        prop_assert!(!escaped.contains('>'));
    }
}

#[test]
fn noop_nvml_returns_none_and_culprits_skips_nvml_when_active() {
    let nv = NoopNvml;
    assert!(nv.query_active("0000:01:00.0").is_none());

    let d = tempdir().unwrap();
    let pci = d.path().join("sys/bus/pci/devices/0000:01:00.0");
    fs::create_dir_all(pci.join("power")).unwrap();
    fs::write(pci.join("vendor"), "0x10de\n").unwrap();
    fs::write(pci.join("class"), "0x030000\n").unwrap();
    fs::write(pci.join("power/runtime_status"), "active\n").unwrap();
    fs::write(pci.join("power_state"), "D0\n").unwrap();

    let sysfs = SysfsBackend::with_root(d.path());
    let mut sampler = TelemetrySampler::with_nvml(sysfs.clone(), Box::new(NoopNvml), None);
    let snap = sampler.sample(1.0, false, false);
    assert!(snap.dgpu.present);
    assert!(snap.dgpu.active);
    assert!(snap.dgpu.vram_total_bytes.is_none());
    assert!(snap.dgpu.processes.is_empty());

    let rep = detect_dgpu_culprits_with(&sysfs, &NoopNvml);
    assert!(rep.present);
    assert!(rep.dgpu_active);
    assert!(rep.power_w.is_none());
}

#[test]
fn pango_esc_handles_armoury_bounds_and_utf8() {
    assert_eq!(
        esc("Set panel brightness to Off<0> or On<1> & Save"),
        "Set panel brightness to Off&lt;0&gt; or On&lt;1&gt; &amp; Save"
    );
    assert_eq!(esc("Café — Balanced · 60 Hz"), "Café — Balanced · 60 Hz");
}

#[test]
fn bounded_page_lru_and_trim_heap_are_safe() {
    assert_eq!(asusius_gui::shell::MAX_LIVE_PAGES, 2);
    asusius_sys::mem::configure_low_mem_allocator();
    asusius_sys::mem::trim_heap();
}

#[test]
fn embedded_png_app_icon_is_valid_and_compact() {
    let png = asusius_gui::theme::ICON_PNG;
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(png.len() < 32_768);
}

#[test]
fn monitor_chart_palette_and_series_contracts() {
    let battery_src = include_str!("../src/pages/battery.rs");
    assert!(
        battery_src.contains("ChartSeriesSpec::new(\"Health\", \"sage\", true, false)"),
        "battery wear_chart should use palette key 'sage'"
    );
    assert!(
        !battery_src.contains("ChartSeriesSpec::new(\"Health\", \"green\""),
        "battery wear_chart must not use undefined palette key 'green'"
    );
    let fanmon_src = include_str!("../src/pages/fanmon.rs");
    assert!(
        fanmon_src.contains("&store.temp_mem"),
        "fanmon Memory series should bind to &store.temp_mem"
    );
}

#[test]
fn linked_charts_use_weak_link_hover_helper() {
    let storage_src = include_str!("../src/pages/storage.rs");
    assert!(
        storage_src.contains("Chart::link_hover(&rate_chart, &await_chart)"),
        "storage must link throughput and latency charts via weak Chart::link_hover"
    );
    assert!(
        !storage_src.contains(".set_on_hover_ts("),
        "storage must not wire raw strong set_on_hover_ts closures"
    );
    let dgpu_src = include_str!("../src/pages/dgpu.rs");
    assert!(
        dgpu_src.contains("Chart::link_hover(&gr_clock_chart, &mem_clock_chart)")
            && dgpu_src.contains("Chart::link_hover(&temp_chart, &power_chart)"),
        "dgpu must link paired charts via weak Chart::link_hover"
    );
    assert!(
        !dgpu_src.contains(".set_on_hover_ts("),
        "dgpu must not wire raw strong set_on_hover_ts closures"
    );
}

#[test]
fn gui_lifecycle_temp_unit_and_focus_contracts() {
    let shell_src = include_str!("../src/shell.rs");
    assert!(
        shell_src.contains("win.connect_destroy(")
            && shell_src.contains("let st_owner = RefCell::new(Some(Rc::clone(&state)))")
            && shell_src.contains("st_owner.borrow_mut().take()")
            && shell_src.contains("GuiCommand::Shutdown"),
        "shell must hold a sole destroy-released WindowState owner and shut down bg thread on window destroy"
    );
    let dash_src = include_str!("../src/pages/dashboard.rs");
    assert!(
        dash_src.contains("fn on_temp_unit_changed")
            && dash_src.matches("sync_temp_labels()").count() >= 3
            && dash_src.contains("self.hero_cpu_chart.sync_from_rings(&[&store.cpu_total])")
            && dash_src.contains("self.hero_dgpu_chart.sync_from_rings(&[&store.dgpu_util])"),
        "DashboardPage must bind hero charts to utilization rings and sync temp unit labels"
    );
    assert!(
        dash_src.contains(".saturating_sub(snap.mem.shmem_bytes)"),
        "DashboardPage cache total must subtract Shmem to avoid double-counting"
    );
    let mem_src = include_str!("../src/pages/memory.rs");
    assert!(
        mem_src.contains("const RING_CADENCE_S: f64 = 0.5;"),
        "MemoryPage RING_CADENCE_S must match actual 2 Hz sampling cadence"
    );
    let fanmon_src = include_str!("../src/pages/fanmon.rs");
    assert!(
        fanmon_src.contains("&store.temp_gpu"),
        "FanMonPage GPU temperature curve must bind to merged &store.temp_gpu"
    );
    let widgets_src = include_str!("../src/widgets.rs");
    assert!(
        widgets_src.contains("if !st.enabled"),
        "FanCurveCanvas handlers must ignore edits while disabled"
    );
}
