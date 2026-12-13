// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![cfg(feature = "qa")]
#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Opt-in QA module unit & property tests (`--features qa`).

use std::fs;

use asusius_gui::qa::{
    check_icon_button_a11y, detect_sibling_collisions, evaluate_soak, find_nvidia_gl_mappings,
    format_qa_markdown, parse_proc_status_fallback, parse_smaps_rollup,
    read_dgpu_power_states_under, AuditPageResult, ProcMemSnapshot, QaAuditReport, SoakSample,
    SoakThresholds, WidgetRect, BUDGET_MAX_DRIFT_MIB, BUDGET_MAX_PSS_ANON_MIB, BUDGET_MAX_PSS_MIB,
    BUDGET_MAX_RSS_MIB, BUDGET_MAX_SWAP_PSS_MIB,
};
use proptest::prelude::*;
use tempfile::tempdir;

macro_rules! smaps_matrix {
    ($($fn_name:ident => ($txt:expr, $rss:expr, $pss:expr, $swap:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let s = parse_smaps_rollup($txt);
                assert_eq!(s.rss_kib, $rss);
                assert_eq!(s.pss_kib, $pss);
                assert_eq!(s.swap_pss_kib, $swap);
            }
        )+
    };
}

smaps_matrix! {
    sm_normal => ("Rss:               45000 kB\nPss:               24500 kB\nSwapPss:             512 kB\n", 45000, 24500, 512),
    sm_zero_swap => ("Rss: 30000 kB\nPss: 15000 kB\nSwapPss: 0 kB\n", 30000, 15000, 0),
    sm_anon_fallback => ("Rss: 40960 kB\nPss: 20480 kB\nPss_Anon: 12000 kB\nSwapPss: 100 kB\n", 40960, 20480, 100),
    sm_empty => ("", 0, 0, 0),
    sm_malformed => ("garbage\nRss: nope\nPss:\n", 0, 0, 0),
    sm_tabs => ("Rss:\t51200 kB\nPss:\t25600 kB\nSwapPss:\t1024 kB\n", 51200, 25600, 1024),
    sm_high_swap => ("Rss: 50000 kB\nPss: 28000 kB\nSwapPss: 120000 kB\n", 50000, 28000, 120000),
}

macro_rules! status_fallback_matrix {
    ($($fn_name:ident => ($txt:expr, $rss:expr, $swap:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let s = parse_proc_status_fallback($txt);
                assert_eq!(s.rss_kib, $rss);
                assert_eq!(s.swap_pss_kib, $swap);
                assert_eq!(s.pss_kib, $rss);
            }
        )+
    };
}

status_fallback_matrix! {
    st_ok => ("Name:\tasusius-gui\nVmRSS:\t   48120 kB\nVmSwap:\t    1024 kB\n", 48120, 1024),
    st_no_swap => ("VmRSS:\t22000 kB\n", 22000, 0),
    st_empty => ("", 0, 0),
}

macro_rules! nvidia_maps_matrix {
    ($($fn_name:ident => ($maps:expr, $exp_hits:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let hits = find_nvidia_gl_mappings($maps);
                assert_eq!(hits.len(), $exp_hits);
            }
        )+
    };
}

nvidia_maps_matrix! {
    nvm_clean_mesa => ("7f00-7f01 r-xp 00000000 08:01 101 /usr/lib/x86_64-linux-gnu/libgtk-4.so.1\n7f02-7f03 r-xp 00000000 08:01 102 /usr/lib/x86_64-linux-gnu/libcairo.so.2\n7f04-7f05 r-xp 00000000 08:01 103 /usr/lib/x86_64-linux-gnu/dri/iris_dri.so\n", 0),
    nvm_libnvidia_glcore => ("7f00-7f01 r-xp 00000000 08:01 104 /usr/lib/x86_64-linux-gnu/libnvidia-glcore.so.550\n", 1),
    nvm_egl_nvidia => ("7f00-7f01 r-xp 00000000 08:01 105 /usr/lib/x86_64-linux-gnu/libEGL_nvidia.so.0\n", 1),
    nvm_glx_nvidia => ("7f00-7f01 r-xp 00000000 08:01 106 /usr/lib/x86_64-linux-gnu/libGLX_nvidia.so.0\n", 1),
    nvm_cuda => ("7f00-7f01 r-xp 00000000 08:01 107 /usr/lib/x86_64-linux-gnu/libcuda.so.1\n", 1),
    nvm_icd_json => ("7f00-7f01 r--p 00000000 08:01 108 /usr/share/vulkan/icd.d/nvidia_icd.json\n", 1),
    nvm_dedup_multiple => ("7f00-7f01 r-xp 00000000 08:01 109 /usr/lib/libEGL_nvidia.so.0\n7f01-7f02 r--p 00001000 08:01 109 /usr/lib/libEGL_nvidia.so.0\n7f02-7f03 r-xp 00000000 08:01 110 /usr/lib/libGLX_nvidia.so.0\n", 2),
    nvm_ignores_anon_heap => ("7f00-7f01 rw-p 00000000 00:00 0 [heap]\n7f01-7f02 rw-p 00000000 00:00 0 [stack]\n", 0),
}

fn mk_sample_full(sweep: usize, rss: f64, pss: f64, pss_anon: f64, swap: f64) -> SoakSample {
    SoakSample {
        sweep,
        elapsed_s: sweep as f64,
        rss_mib: rss,
        pss_mib: pss,
        pss_anon_mib: pss_anon,
        swap_pss_mib: swap,
        live_pages: 1,
    }
}

fn mk_sample(sweep: usize, rss: f64, pss: f64, swap: f64) -> SoakSample {
    mk_sample_full(sweep, rss, pss, (pss * 0.45).min(20.0), swap)
}

macro_rules! soak_eval_matrix {
    ($($fn_name:ident => ($samples:expr, $nv:expr, $exp_ok:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let rep = evaluate_soak(
                    "cairo",
                    $samples,
                    $nv,
                    &[("0000:01:00.0".into(), "D3cold".into())],
                    &SoakThresholds::default(),
                );
                assert_eq!(rep.passed, $exp_ok, "violations: {:?}", rep.violations);
            }
        )+
    };
}

soak_eval_matrix! {
    se_pass_flat => (&[mk_sample(1, 38.0, 18.0, 0.0), mk_sample(2, 39.0, 19.0, 0.0), mk_sample(3, 39.2, 19.1, 0.0)], &[], true),
    se_pass_within_5mib_drift => (&[mk_sample(1, 38.0, 18.0, 0.0), mk_sample(2, 40.0, 20.0, 0.0), mk_sample(3, 44.5, 22.0, 0.0)], &[], true),
    se_fail_empty => (&[], &[], false),
    se_fail_rss_high => (&[mk_sample(1, 75.1, 30.0, 0.0)], &[], false),
    se_fail_pss_high => (&[mk_sample(1, 55.0, 48.1, 0.0)], &[], false),
    se_fail_pss_anon_high => (&[mk_sample_full(1, 55.0, 38.0, 22.1, 0.0)], &[], false),
    se_fail_swap_high => (&[mk_sample(1, 45.0, 22.0, 0.6)], &[], false),
    se_fail_drift_leak => (&[mk_sample(1, 35.0, 18.0, 0.0), mk_sample(2, 36.0, 19.0, 0.0), mk_sample(3, 42.0, 25.0, 0.0)], &[], false),
    se_fail_nvidia_map => (&[mk_sample(1, 38.0, 18.0, 0.0)], &["/usr/lib/libEGL_nvidia.so.0".into()], false),
    se_boundary_exact => (&[mk_sample(1, 75.0, 48.0, 0.5), mk_sample(2, 75.0, 48.0, 0.5), mk_sample(3, 75.0, 48.0, 0.5)], &[], true),
    se_fail_combined_swap_drift => (&[mk_sample(1, 38.0, 18.0, 0.0), mk_sample(2, 39.0, 19.0, 0.0), mk_sample(3, 41.0, 20.0, 3.5)], &[], false),
}

#[test]
fn dgpu_power_state_reader_inspects_only_nvidia_pci_devices() {
    let d = tempdir().unwrap();
    let p_nv = d.path().join("0000:01:00.0");
    let p_intel = d.path().join("0000:00:02.0");
    fs::create_dir_all(&p_nv).unwrap();
    fs::create_dir_all(&p_intel).unwrap();
    fs::write(p_nv.join("vendor"), "0x10de\n").unwrap();
    fs::write(p_nv.join("power_state"), "D3cold\n").unwrap();
    fs::write(p_intel.join("vendor"), "0x8086\n").unwrap();
    fs::write(p_intel.join("power_state"), "D0\n").unwrap();

    let res = read_dgpu_power_states_under(d.path());
    assert_eq!(res, vec![("0000:01:00.0".into(), "D3cold".into())]);
}

#[test]
fn markdown_report_formats_audit_and_soak_sections() {
    let audit = QaAuditReport {
        passed: false,
        renderer: "cairo".into(),
        pages_checked: 21,
        scenario: "populated".into(),
        results: vec![AuditPageResult {
            key: "storage".into(),
            width: 420,
            height: 640,
            allocated_w: 440,
            allocated_h: 600,
            overflow_x: true,
            ok: false,
            note: "overflow".into(),
            text_scale: 1.0,
            scenario: "populated".into(),
            collisions: vec!["btnA overlaps btnB by 12x8px".into()],
            hscroll_overflows: Vec::new(),
            missing_a11y: Vec::new(),
        }],
        memory: ProcMemSnapshot {
            rss_kib: 40960,
            pss_kib: 20480,
            swap_pss_kib: 0,
            rss_anon_kib: 15000,
            rss_file_kib: 25960,
        },
        nvidia_mappings: Vec::new(),
        dgpu_power_states: vec![("0000:01:00.0".into(), "D3cold".into())],
    };
    let soak = evaluate_soak(
        "cairo",
        &[mk_sample(1, 40.0, 20.0, 0.0), mk_sample(2, 40.2, 20.1, 0.0)],
        &[],
        &[("0000:01:00.0".into(), "D3cold".into())],
        &SoakThresholds::default(),
    );
    let md = format_qa_markdown(Some(&audit), Some(&soak));
    assert!(md.contains("Layout & Responsive Audit (FAILED)"));
    assert!(md.contains("Memory Soak Gate (PASSED)"));
    assert!(md.contains("storage"));
    assert!(md.contains("D3cold"));
    assert!(md.contains("collisions=1"));
}

#[test]
fn qa1_unified_budgets_and_collision_and_a11y_helpers() {
    let d = SoakThresholds::default();
    assert_eq!(d.max_rss_mib, BUDGET_MAX_RSS_MIB);
    assert_eq!(d.max_pss_mib, BUDGET_MAX_PSS_MIB);
    assert_eq!(d.max_pss_anon_mib, BUDGET_MAX_PSS_ANON_MIB);
    assert_eq!(d.max_swap_pss_mib, BUDGET_MAX_SWAP_PSS_MIB);
    assert_eq!(d.max_drift_mib, BUDGET_MAX_DRIFT_MIB);

    let non_overlapping = vec![
        WidgetRect {
            name: "a".into(),
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 32.0,
            interactive: true,
        },
        WidgetRect {
            name: "b".into(),
            x: 108.0,
            y: 0.0,
            w: 100.0,
            h: 32.0,
            interactive: true,
        },
    ];
    assert!(detect_sibling_collisions(&non_overlapping, 2.0).is_empty());

    let overlapping = vec![
        WidgetRect {
            name: "toolbar".into(),
            x: 10.0,
            y: 10.0,
            w: 120.0,
            h: 36.0,
            interactive: true,
        },
        WidgetRect {
            name: "chart".into(),
            x: 40.0,
            y: 20.0,
            w: 200.0,
            h: 120.0,
            interactive: false,
        },
    ];
    let hits = detect_sibling_collisions(&overlapping, 2.0);
    assert_eq!(hits.len(), 1);
    assert!(hits[0].contains("toolbar overlaps chart by 90x26px"));

    assert!(check_icon_button_a11y("btn", true, None, None).is_none());
    assert!(check_icon_button_a11y("btn", false, Some("Refresh"), None).is_none());
    assert!(check_icon_button_a11y("btn", false, None, Some("Refresh")).is_none());
    assert!(check_icon_button_a11y("btn", false, Some("  "), None).is_some());
}

macro_rules! mib_conversion_matrix {
    ($($fn_name:ident => ($kib:expr, $exp_mib:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let s = ProcMemSnapshot {
                    rss_kib: $kib,
                    pss_kib: $kib / 2,
                    swap_pss_kib: 0,
                    rss_anon_kib: 0,
                    rss_file_kib: 0,
                };
                assert!((s.rss_mib() - $exp_mib).abs() < 1e-6);
                assert!((s.total_mib() - $exp_mib).abs() < 1e-6);
            }
        )+
    };
}

mib_conversion_matrix! {
    mcm_0 => (0, 0.0),
    mcm_1 => (1024, 1.0),
    mcm_10 => (10 * 1024, 10.0),
    mcm_20 => (20 * 1024, 20.0),
    mcm_30 => (30 * 1024, 30.0),
    mcm_40 => (40 * 1024, 40.0),
    mcm_50 => (50 * 1024, 50.0),
    mcm_64 => (64 * 1024, 64.0),
    mcm_70 => (70 * 1024, 70.0),
    mcm_128 => (128 * 1024, 128.0),
}

macro_rules! soak_custom_threshold_matrix {
    ($($fn_name:ident => ($max_rss:expr, $max_pss:expr, $max_swap:expr, $max_drift:expr, $allow_nv:expr, $exp_ok:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let lim = SoakThresholds {
                    max_rss_mib: $max_rss,
                    max_pss_mib: $max_pss,
                    max_pss_anon_mib: 30.0,
                    max_swap_pss_mib: $max_swap,
                    max_drift_mib: $max_drift,
                    allow_nvidia_maps: $allow_nv,
                };
                let rep = evaluate_soak(
                    "intel-vulkan",
                    &[
                        mk_sample(1, 49.0, 27.0, 1.0),
                        mk_sample(2, 50.0, 28.0, 1.0),
                        mk_sample(3, 52.0, 29.0, 1.0),
                    ],
                    &["/usr/lib/libnvidia-tls.so.550".into()],
                    &[],
                    &lim,
                );
                assert_eq!(rep.passed, $exp_ok);
            }
        )+
    };
}

soak_custom_threshold_matrix! {
    sct_01 => (70.0, 40.0, 4.0, 5.0, false, false),
    sct_02 => (70.0, 40.0, 4.0, 5.0, true, true),
    sct_03 => (51.0, 40.0, 4.0, 5.0, true, false),
    sct_04 => (70.0, 28.5, 4.0, 5.0, true, false),
    sct_05 => (70.0, 40.0, 0.5, 5.0, true, false),
    sct_06 => (70.0, 40.0, 4.0, 1.5, true, false),
    sct_07 => (80.0, 45.0, 5.0, 10.0, true, true),
    sct_08 => (52.0, 29.0, 1.0, 2.0, true, true),
    sct_09 => (52.0, 29.0, 1.0, 2.0, false, false),
    sct_10 => (60.0, 30.0, 2.0, 3.0, true, true),
    sct_11 => (60.0, 28.0, 2.0, 3.0, true, false),
    sct_12 => (60.0, 30.0, 0.9, 3.0, true, false),
    sct_13 => (60.0, 30.0, 2.0, 1.9, true, false),
    sct_14 => (51.9, 30.0, 2.0, 3.0, true, false),
    sct_15 => (100.0, 100.0, 10.0, 20.0, true, true),
    sct_16 => (100.0, 100.0, 10.0, 20.0, false, false),
    sct_17 => (55.0, 32.0, 1.0, 5.0, true, true),
    sct_18 => (55.0, 32.0, 1.0, 2.0, true, true),
    sct_19 => (55.0, 32.0, 1.0, 0.0, true, false),
    sct_20 => (70.0, 40.0, 4.0, 5.0, true, true),
}

proptest! {
    #[test]
    fn prop_smaps_parser_roundtrips_arbitrary_kib(rss in 0u64..1_000_000, pss in 0u64..1_000_000, swap in 0u64..100_000) {
        let txt = format!("Rss: {rss} kB\nPss: {pss} kB\nSwapPss: {swap} kB\n");
        let s = parse_smaps_rollup(&txt);
        prop_assert_eq!(s.rss_kib, rss);
        prop_assert_eq!(s.pss_kib, pss);
        prop_assert_eq!(s.swap_pss_kib, swap);
    }

    #[test]
    fn prop_evaluate_soak_accepts_bounded_low_memory_runs(
        rss in 15.0f64..60.0,
        pss in 10.0f64..35.0,
        swap in 0.0f64..0.5,
    ) {
        let samples = vec![
            mk_sample(1, rss, pss, swap),
            mk_sample(2, rss + 0.5, pss + 0.3, swap),
            mk_sample(3, rss + 1.0, pss + 0.5, swap),
        ];
        let rep = evaluate_soak("cairo", &samples, &[], &[], &SoakThresholds::default());
        prop_assert!(rep.passed);
    }
}
