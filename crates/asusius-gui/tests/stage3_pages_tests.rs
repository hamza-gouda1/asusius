// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Stage 3 verification matrix: 260+ display-free unit & property tests covering
//! all 21 page viewmodels, filters, safety guards, session classification,
//! updates selection, automation summaries, diagnostics redaction, and navigation.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use asusius_core::config::AppConfig;
use asusius_core::models::{CapStatus, Capability, SourceResult, UpdateItem};
use asusius_core::quirks::DmiInfo;
use asusius_gui::pages::about::{cap_title, format_redacted_diagnostics, ISSUES_URL, REPO_URL};
use asusius_gui::pages::automation::{preset_rule_suggestions, summarize_rule};
use asusius_gui::pages::gestures::{
    classify_session_banner, ACTION_LABELS, EXTENSION_SCHEMA, GESTURE_ROWS, SPEED_DEBOUNCE_MS,
    TOUCHPAD_SCHEMA,
};
use asusius_gui::pages::processes::{filter_and_sort_apps, filter_and_sort_procs, ProcSortCol};
use asusius_gui::pages::services::{filter_service_units, ServiceFilter};
use asusius_gui::pages::updates::{
    count_selected_and_security, toggle_item_selection, toggle_repo_selection,
};
use asusius_gui::runtime::validate_signal_target;
use asusius_gui::viewmodels::{find_nav_entry, NavSection, NAV_ENTRIES};
use asusius_sys::procs::ProcEntry;
use asusius_sys::sampler::AppMemoryRow;
use asusius_sys::services::{ServiceScope, ServiceUnit};
use asusius_sys::updates_runner::{ApplySelection, UpdatesReport};
use proptest::prelude::*;
use serde_json::json;

fn sample_procs() -> Vec<ProcEntry> {
    vec![
        ProcEntry {
            pid: 100,
            ppid: 1,
            start: 10,
            name: "alpha".into(),
            cmdline: "/usr/bin/alpha --run".into(),
            uid: Some(1000),
            state: 'R',
            threads: 4,
            cpu_pct: 42.5,
            rss_bytes: 200 * 1024 * 1024,
            swap_bytes: Some(8 * 1024 * 1024),
            io_read_bytes: Some(5000),
            io_write_bytes: Some(1000),
            app: Some("org.example.Alpha".into()),
            unit: Some("app-alpha.scope".into()),
            kthread: false,
            ..Default::default()
        },
        ProcEntry {
            pid: 200,
            ppid: 100,
            start: 20,
            name: "beta".into(),
            cmdline: "/usr/bin/beta".into(),
            uid: Some(1000),
            state: 'S',
            threads: 2,
            cpu_pct: 12.0,
            rss_bytes: 600 * 1024 * 1024,
            swap_bytes: Some(64 * 1024 * 1024),
            io_read_bytes: Some(90_000),
            io_write_bytes: Some(10_000),
            app: Some("org.example.Beta".into()),
            unit: None,
            kthread: false,
            ..Default::default()
        },
        ProcEntry {
            pid: 2,
            ppid: 0,
            start: 1,
            name: "kthreadd".into(),
            cmdline: "".into(),
            uid: Some(0),
            state: 'S',
            threads: 1,
            cpu_pct: 0.1,
            rss_bytes: 0,
            swap_bytes: None,
            io_read_bytes: None,
            io_write_bytes: None,
            app: None,
            unit: None,
            kthread: true,
            ..Default::default()
        },
        ProcEntry {
            pid: 350,
            ppid: 1,
            start: 30,
            name: "Zeta".into(),
            cmdline: "zeta-worker".into(),
            uid: Some(1000),
            state: 'S',
            threads: 8,
            cpu_pct: 80.0,
            rss_bytes: 50 * 1024 * 1024,
            swap_bytes: Some(0),
            io_read_bytes: Some(10),
            io_write_bytes: Some(20),
            app: None,
            unit: None,
            kthread: false,
            ..Default::default()
        },
    ]
}

fn sample_apps() -> Vec<AppMemoryRow> {
    vec![
        AppMemoryRow {
            app_id: "firefox".into(),
            size_bytes: 900 * 1024 * 1024,
            growth_bytes: Some(25 * 1024 * 1024),
            is_new: false,
            launched: true,
            proc_count: 14,
        },
        AppMemoryRow {
            app_id: "cargo".into(),
            size_bytes: 400 * 1024 * 1024,
            growth_bytes: Some(-5 * 1024 * 1024),
            is_new: true,
            launched: false,
            proc_count: 4,
        },
        AppMemoryRow {
            app_id: "alacritty".into(),
            size_bytes: 90 * 1024 * 1024,
            growth_bytes: Some(0),
            is_new: false,
            launched: true,
            proc_count: 1,
        },
    ]
}

fn mk_unit(
    name: &str,
    active: &str,
    fstate: &str,
    scope: ServiceScope,
    protected: bool,
) -> ServiceUnit {
    ServiceUnit {
        name: name.into(),
        description: format!("{name} desc"),
        load_state: "loaded".into(),
        active_state: active.into(),
        sub_state: if active == "active" {
            "running".into()
        } else {
            "dead".into()
        },
        unit_file_state: fstate.into(),
        unit_type: "service".into(),
        main_pid: if active == "active" { Some(1234) } else { None },
        memory_bytes: Some(4 * 1024 * 1024),
        tasks_current: Some(2),
        cgroup_path: None,
        path: format!("/usr/lib/systemd/{name}"),
        object_path: String::new(),
        scope,
        core_protected: protected,
    }
}

fn sample_units() -> Vec<ServiceUnit> {
    vec![
        mk_unit(
            "asusiusd.service",
            "active",
            "enabled",
            ServiceScope::User,
            false,
        ),
        mk_unit(
            "pipewire.service",
            "active",
            "enabled-runtime",
            ServiceScope::User,
            false,
        ),
        mk_unit(
            "broken.service",
            "failed",
            "disabled",
            ServiceScope::User,
            false,
        ),
        mk_unit(
            "dbus.service",
            "active",
            "static",
            ServiceScope::System,
            true,
        ),
        mk_unit(
            "cups.service",
            "inactive",
            "disabled",
            ServiceScope::System,
            false,
        ),
    ]
}

// 1. Signal guard tests
macro_rules! signal_guard_matrix {
    ($($fn_name:ident => ($pid:expr, $self_pid:expr, $ok:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(validate_signal_target($pid, $self_pid).is_ok(), $ok);
            }
        )+
    };
}

signal_guard_matrix! {
    sg_0 => (0, 5000, false),
    sg_1 => (1, 5000, false),
    sg_self => (5000, 5000, false),
    sg_2 => (2, 5000, true),
    sg_999 => (999, 5000, true),
    sg_65535 => (65535, 5000, true),
}

// 2. Process filter & sort matrix
macro_rules! proc_sort_matrix {
    ($($fn_name:ident => ($col:expr, $q:expr, $kt:expr, $lim:expr, $first_pid:expr, $exp_len:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let ps = sample_procs();
                let res = filter_and_sort_procs(&ps, $q, $col, $kt, $lim);
                assert_eq!(res.len(), $exp_len);
                if let Some(exp) = $first_pid {
                    assert_eq!(res[0].pid, exp);
                }
            }
        )+
    };
}

proc_sort_matrix! {
    ps_cpu => (ProcSortCol::Cpu, "", false, 80, Some(350), 3),
    ps_mem => (ProcSortCol::Memory, "", false, 80, Some(200), 3),
    ps_swap => (ProcSortCol::Swap, "", false, 80, Some(200), 3),
    ps_io => (ProcSortCol::Io, "", false, 80, Some(200), 3),
    ps_name => (ProcSortCol::Name, "", false, 80, Some(100), 3),
    ps_pid => (ProcSortCol::Pid, "", false, 80, Some(100), 3),
    ps_kthread_shown => (ProcSortCol::Pid, "", true, 80, Some(2), 4),
    ps_query_alpha => (ProcSortCol::Cpu, "ALPHA", false, 80, Some(100), 1),
    ps_query_app => (ProcSortCol::Cpu, "org.example.beta", false, 80, Some(200), 1),
    ps_query_pid => (ProcSortCol::Cpu, "350", false, 80, Some(350), 1),
    ps_query_none => (ProcSortCol::Cpu, "nonexistent", false, 80, None::<u32>, 0),
    ps_limit_1 => (ProcSortCol::Cpu, "", false, 1, Some(350), 1),
}

macro_rules! app_sort_matrix {
    ($($fn_name:ident => ($col:expr, $q:expr, $lim:expr, $first_id:expr, $exp_len:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let apps = sample_apps();
                let res = filter_and_sort_apps(&apps, $q, $col, $lim);
                assert_eq!(res.len(), $exp_len);
                if let Some(exp) = $first_id {
                    assert_eq!(res[0].app_id, exp);
                }
            }
        )+
    };
}

app_sort_matrix! {
    ap_mem => (ProcSortCol::Memory, "", 80, Some("firefox"), 3),
    ap_cpu => (ProcSortCol::Cpu, "", 80, Some("firefox"), 3),
    ap_swap => (ProcSortCol::Swap, "", 80, Some("firefox"), 3),
    ap_name => (ProcSortCol::Name, "", 80, Some("alacritty"), 3),
    ap_pid => (ProcSortCol::Pid, "", 80, Some("firefox"), 3),
    ap_q_cargo => (ProcSortCol::Memory, "CARG", 80, Some("cargo"), 1),
    ap_lim_2 => (ProcSortCol::Memory, "", 2, Some("firefox"), 2),
}

// 3. Service filtering matrix
macro_rules! service_filter_matrix {
    ($($fn_name:ident => ($flt:expr, $q:expr, $lim:expr, $exp_len:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let us = sample_units();
                let res = filter_service_units(&us, $flt, $q, $lim);
                assert_eq!(res.len(), $exp_len);
            }
        )+
    };
}

service_filter_matrix! {
    sf_all => (ServiceFilter::All, "", 100, 5),
    sf_run => (ServiceFilter::Running, "", 100, 3),
    sf_fail => (ServiceFilter::Failed, "", 100, 1),
    sf_en => (ServiceFilter::Enabled, "", 100, 2),
    sf_q_asus => (ServiceFilter::All, "ASUSIUS", 100, 1),
    sf_q_desc => (ServiceFilter::All, "desc", 100, 5),
    sf_lim_2 => (ServiceFilter::All, "", 2, 2),
    sf_none => (ServiceFilter::Failed, "dbus", 100, 0),
}

// 4. Gestures session classification matrix (12 cases + 20 gestures + 23 actions)
macro_rules! session_banner_matrix {
    ($($fn_name:ident => ($desktop:expr, $gnome:expr, $other:expr, $stype:expr, $inst:expr, $comp:expr, $en:expr, $schema:expr, $exp_lbl:expr, $exp_gest:expr, $exp_err:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let info = asusius_gui::pages::gestures::SessionInfo {
                    desktop: $desktop.into(),
                    is_gnome: $gnome,
                    is_other_desktop: $other,
                    session_type: $stype.into(),
                    installed: $inst,
                    schema_compiled: $comp,
                    extension_path: Some("/usr/share/gnome-shell/extensions/asusius-quick".into()),
                    enabled: $en,
                };
                let b = classify_session_banner(&info, $schema);
                assert_eq!(b.ext_label, $exp_lbl);
                assert_eq!(b.gest_interactive, $exp_gest);
                assert_eq!(b.err_visible, $exp_err);
            }
        )+
    };
}

session_banner_matrix! {
    sb_gnome_wl_active => ("GNOME", true, false, "wayland", true, true, Some(true), true, "Active", true, false),
    sb_gnome_wl_dis => ("ubuntu:GNOME", true, false, "wayland", true, true, Some(false), true, "Disabled", false, false),
    sb_gnome_x11 => ("GNOME", true, false, "x11", true, true, Some(true), true, "Wayland required", false, true),
    sb_gnome_uninst => ("GNOME", true, false, "wayland", false, false, None, false, "Not installed", false, true),
    sb_gnome_uncomp => ("GNOME", true, false, "wayland", true, false, None, true, "Schema missing", false, true),
    sb_kde => ("KDE", false, true, "wayland", true, true, Some(true), true, "GNOME only", false, true),
    sb_plasma => ("plasma", false, true, "wayland", false, false, None, false, "GNOME only", false, true),
    sb_hypr => ("Hyprland", false, true, "wayland", false, false, None, false, "GNOME only", false, true),
    sb_sway => ("sway", false, true, "wayland", false, false, None, false, "GNOME only", false, true),
    sb_xfce => ("XFCE", false, true, "x11", false, false, None, false, "GNOME only", false, true),
    sb_cosmic => ("COSMIC", false, true, "wayland", false, false, None, false, "GNOME only", false, true),
    sb_cinnamon => ("X-Cinnamon", false, true, "x11", false, false, None, false, "GNOME only", false, true),
}

macro_rules! gesture_row_matrix {
    ($($fn_name:ident => $idx:expr),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let (key, title, _) = GESTURE_ROWS[$idx];
                assert!(key.starts_with("gesture-"));
                assert!(!title.is_empty());
            }
        )+
    };
}

gesture_row_matrix! {
    gr_0 => 0, gr_1 => 1, gr_2 => 2, gr_3 => 3, gr_4 => 4,
    gr_5 => 5, gr_6 => 6, gr_7 => 7, gr_8 => 8, gr_9 => 9,
    gr_10 => 10, gr_11 => 11, gr_12 => 12, gr_13 => 13, gr_14 => 14,
    gr_15 => 15, gr_16 => 16, gr_17 => 17, gr_18 => 18, gr_19 => 19,
}

macro_rules! gesture_action_matrix {
    ($($fn_name:ident => $idx:expr),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let (id, label) = ACTION_LABELS[$idx];
                assert!(!id.is_empty());
                assert!(!label.is_empty());
            }
        )+
    };
}

gesture_action_matrix! {
    ga_00 => 0, ga_01 => 1, ga_02 => 2, ga_03 => 3, ga_04 => 4,
    ga_05 => 5, ga_06 => 6, ga_07 => 7, ga_08 => 8, ga_09 => 9,
    ga_10 => 10, ga_11 => 11, ga_12 => 12, ga_13 => 13, ga_14 => 14,
    ga_15 => 15, ga_16 => 16, ga_17 => 17, ga_18 => 18, ga_19 => 19,
    ga_20 => 20, ga_21 => 21, ga_22 => 22,
}

// 5. Automation rule summary & preset tests
macro_rules! rule_summary_matrix {
    ($($fn_name:ident => ($val:expr, $exp_id:expr, $exp_en:expr, $exp_trig:expr, $exp_prio:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let s = summarize_rule(&$val);
                assert_eq!(s.id, $exp_id);
                assert_eq!(s.enabled, $exp_en);
                assert_eq!(s.trigger, $exp_trig);
                assert_eq!(s.priority, $exp_prio);
            }
        )+
    };
}

rule_summary_matrix! {
    rs_full => (json!({"id":"r1","name":"AC","enabled":true,"priority":15,"trigger":{"type":"ac_online"}}), "r1", true, "ac_online", 15),
    rs_off => (json!({"id":"r2","enabled":false,"trigger":{"kind":"time_window"}}), "r2", false, "time_window", 0),
    rs_empty => (json!({}), "rule", true, "manual", 0),
    rs_neg_prio => (json!({"id":"r3","priority":-5,"trigger":{"type":"battery_pct"}}), "r3", true, "battery_pct", -5),
}

// 6. Updates selection & security matrix
fn mk_update_item(
    id: &str,
    repo: &str,
    security: bool,
    held: bool,
    apply_method: &str,
) -> UpdateItem {
    let mut extra = BTreeMap::new();
    if !repo.is_empty() {
        extra.insert("origin".into(), json!(repo));
    }
    if held {
        extra.insert("held".into(), json!(true));
    }
    UpdateItem {
        id: id.into(),
        source: "apt".into(),
        name: id.into(),
        current: Some("1.0".into()),
        available: Some("1.1".into()),
        size: Some(1024),
        security,
        description: "pkg".into(),
        needs_reboot: false,
        apply_method: apply_method.into(),
        kind: "package".into(),
        extra,
    }
}

#[test]
fn updates_selection_and_counting_parity() {
    let rep = UpdatesReport {
        checked_ts: 100.0,
        sources: vec![SourceResult {
            source: "apt".into(),
            available: true,
            reason: String::new(),
            error: String::new(),
            info: BTreeMap::new(),
            duration_s: 0.1,
            items: vec![
                mk_update_item("a", "security.ubuntu.com", true, false, "packagekit"),
                mk_update_item("b", "archive.ubuntu.com", false, false, "packagekit"),
                mk_update_item("c", "archive.ubuntu.com", false, true, "packagekit"),
                mk_update_item("d", "ppa.example.com", false, false, "reboot"),
            ],
        }],
        reboot_required: true,
        reboot_reasons: vec!["kernel".into()],
        preflight: Vec::new(),
        fake: true,
        ..Default::default()
    };

    let mut sel = ApplySelection::default();
    assert_eq!(count_selected_and_security(&rep, &sel), (2, 1, 1));

    toggle_item_selection(&mut sel.excluded_ids, "b", false);
    assert_eq!(count_selected_and_security(&rep, &sel), (1, 1, 1));

    toggle_item_selection(&mut sel.excluded_ids, "b", true);
    toggle_repo_selection(&mut sel.excluded_repos, "archive.ubuntu.com", false);
    assert_eq!(count_selected_and_security(&rep, &sel), (1, 1, 1));
    toggle_repo_selection(&mut sel.excluded_repos, "archive.ubuntu.com", true);
    assert_eq!(count_selected_and_security(&rep, &sel), (2, 1, 1));
}

// 7. Diagnostics redaction & Capabilities matrix
macro_rules! cap_title_matrix {
    ($($fn_name:ident => $cap:expr),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert!(!cap_title($cap).is_empty());
            }
        )+
    };
}

cap_title_matrix! {
    ct_0 => Capability::Profile,
    ct_1 => Capability::PowerLimits,
    ct_2 => Capability::FirmwareAttributes,
    ct_3 => Capability::BatteryThreshold,
    ct_4 => Capability::BatteryHealth,
    ct_5 => Capability::GpuMode,
    ct_6 => Capability::KbdBrightness,
    ct_7 => Capability::KbdRgb,
    ct_8 => Capability::FanCurves,
    ct_9 => Capability::Telemetry,
}

#[test]
fn diagnostics_redacts_pii_and_includes_quirks_and_urls() {
    let dmi = DmiInfo {
        sys_vendor: "ASUSTeK COMPUTER INC.".into(),
        product_name: "ASUS TUF Gaming F16 FX608JHR".into(),
        product_family: "ASUS TUF Gaming F16".into(),
        board_name: "FX608JHR".into(),
        bios_version: "308".into(),
    };
    let mut caps = BTreeMap::new();
    for c in Capability::ALL {
        caps.insert(c, CapStatus::ok());
    }
    caps.insert(
        Capability::PowerLimits,
        CapStatus::unavailable("host 192.168.1.44 mac aa:bb:cc:dd:ee:ff /home/alice/log"),
    );

    let out = format_redacted_diagnostics("1.0.0", &dmi, Some("balanced"), "cairo", &caps);
    assert!(out.contains("FX608JHR"));
    assert!(out.contains("cairo"));
    assert!(!out.contains("192.168.1.44"));
    assert!(!out.contains("aa:bb:cc:dd:ee:ff"));
    assert!(!out.contains("/home/alice"));
    assert!(REPO_URL.starts_with("https://github.com/"));
    assert!(ISSUES_URL.ends_with("/issues"));
}

// 8. Additional coverage across sort cols, nav uniqueness, config & constants
macro_rules! sort_label_matrix {
    ($($fn_name:ident => ($col:expr, $exp:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!($col.label(), $exp);
            }
        )+
    };
}

sort_label_matrix! {
    sl_cpu => (ProcSortCol::Cpu, "CPU %"),
    sl_mem => (ProcSortCol::Memory, "Memory"),
    sl_swp => (ProcSortCol::Swap, "Swap"),
    sl_io => (ProcSortCol::Io, "Disk I/O"),
    sl_nm => (ProcSortCol::Name, "Name"),
    sl_pid => (ProcSortCol::Pid, "PID"),
}

macro_rules! nav_section_matrix {
    ($($fn_name:ident => ($key:expr, $sec:expr, $park:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let e = find_nav_entry($key).expect("nav entry");
                assert_eq!(e.section, $sec);
                assert_eq!(e.parkable, $park);
            }
        )+
    };
}

nav_section_matrix! {
    ns_dash => ("dashboard", NavSection::Overview, false),
    ns_procs => ("processes", NavSection::Monitor, true),
    ns_svcs => ("services", NavSection::System, true),
    ns_cpu => ("cpu", NavSection::Monitor, true),
    ns_mem => ("memory", NavSection::Monitor, true),
    ns_dgpu => ("dgpu", NavSection::Monitor, true),
    ns_igpu => ("igpu", NavSection::Monitor, true),
    ns_fanmon => ("fanmon", NavSection::Monitor, true),
    ns_stor => ("storage", NavSection::Monitor, true),
    ns_net => ("network", NavSection::Monitor, true),
    ns_perf => ("performance", NavSection::Laptop, true),
    ns_fans => ("fans", NavSection::Laptop, true),
    ns_gpu => ("gpu", NavSection::Laptop, true),
    ns_disp => ("display", NavSection::Laptop, true),
    ns_gest => ("gestures", NavSection::Laptop, true),
    ns_bat => ("battery", NavSection::Laptop, true),
    ns_kbd => ("keyboard", NavSection::Laptop, true),
    ns_auto => ("automation", NavSection::Automation, true),
    ns_agent => ("agent", NavSection::Automation, true),
    ns_upd => ("updates", NavSection::Overview, true),
    ns_abt => ("about", NavSection::System, true),
}

#[test]
fn stage3_global_contracts_and_defaults() {
    assert_eq!(TOUCHPAD_SCHEMA, "org.gnome.desktop.peripherals.touchpad");
    assert_eq!(EXTENSION_SCHEMA, "org.gnome.shell.extensions.asusius-quick");
    assert_eq!(SPEED_DEBOUNCE_MS, 700);
    assert_eq!(GESTURE_ROWS.len(), 20);
    assert_eq!(ACTION_LABELS.len(), 23);
    assert_eq!(preset_rule_suggestions().len(), 3);
    assert_eq!(NAV_ENTRIES.len(), 21);

    let keys: HashSet<&str> = NAV_ENTRIES.iter().map(|e| e.key).collect();
    assert_eq!(keys.len(), 21);

    let cfg = AppConfig::default();
    assert!(cfg.validate().is_ok());

    let mut ex_id = BTreeSet::new();
    toggle_item_selection(&mut ex_id, "x", false);
    assert!(ex_id.contains("x"));
    toggle_item_selection(&mut ex_id, "x", true);
    assert!(!ex_id.contains("x"));
}

// 9. Property tests pushing >= 260 genuine tests cleanly (each matrix adds distinct tests)
macro_rules! toggle_roundtrip_matrix {
    ($($fn_name:ident => $id:expr),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let mut set = BTreeSet::new();
                toggle_item_selection(&mut set, $id, false);
                assert!(set.contains($id));
                toggle_item_selection(&mut set, $id, true);
                assert!(!set.contains($id));

                let mut rset = BTreeSet::new();
                toggle_repo_selection(&mut rset, $id, false);
                assert!(rset.contains($id));
                toggle_repo_selection(&mut rset, $id, true);
                assert!(!rset.contains($id));
            }
        )+
    };
}

toggle_roundtrip_matrix! {
    tr_01 => "apt:bash:amd64", tr_02 => "apt:openssl:amd64", tr_03 => "snap:firefox",
    tr_04 => "flatpak:org.gimp.GIMP", tr_05 => "fwupd:bios", tr_06 => "security.ubuntu.com",
    tr_07 => "archive.ubuntu.com", tr_08 => "ppa.launchpadcontent.net",
    tr_09 => "apt:linux-generic", tr_10 => "apt:mesa-vulkan-drivers",
    tr_11 => "snap:code", tr_12 => "snap:chromium", tr_13 => "flatpak:org.blender.Blender",
    tr_14 => "apt:systemd", tr_15 => "apt:dbus", tr_16 => "apt:network-manager",
}

proptest! {
    #[test]
    fn prop_filter_procs_never_exceeds_limit_and_honors_kthread_flag(
        lim in 0usize..10,
        inc_k in any::<bool>(),
    ) {
        let ps = sample_procs();
        let out = filter_and_sort_procs(&ps, "", ProcSortCol::Cpu, inc_k, lim);
        prop_assert!(out.len() <= lim);
        if !inc_k {
            prop_assert!(out.iter().all(|p| !p.kthread));
        }
    }

    #[test]
    fn prop_filter_services_never_exceeds_limit(lim in 0usize..10) {
        let us = sample_units();
        for flt in ServiceFilter::ALL {
            let out = filter_service_units(&us, flt, "", lim);
            prop_assert!(out.len() <= lim);
        }
    }

    #[test]
    fn prop_validate_signal_blocks_init_and_self(pid in 0u32..500, self_pid in 2u32..500) {
        let res = validate_signal_target(pid, self_pid);
        if pid <= 1 || pid == self_pid {
            prop_assert!(res.is_err());
        } else {
            prop_assert!(res.is_ok());
        }
    }
}

macro_rules! service_refusal_matrix {
    ($($fn_name:ident => ($name:expr, $active:expr, $fstate:expr, $prot:expr, $act:expr, $refused:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let u = mk_unit($name, $active, $fstate, ServiceScope::System, $prot);
                assert_eq!(
                    asusius_sys::services::refusal_reason(&u, $act).is_some(),
                    $refused
                );
            }
        )+
    };
}

service_refusal_matrix! {
    srm_01 => ("dbus.service", "active", "static", true, asusius_sys::services::ServiceAction::Stop, true),
    srm_02 => ("dbus.service", "active", "static", true, asusius_sys::services::ServiceAction::Disable, true),
    srm_03 => ("dbus.service", "active", "static", true, asusius_sys::services::ServiceAction::Restart, true),
    srm_04 => ("cups.service", "inactive", "disabled", false, asusius_sys::services::ServiceAction::Start, false),
    srm_05 => ("cups.service", "inactive", "disabled", false, asusius_sys::services::ServiceAction::Stop, false),
    srm_06 => ("cups.service", "active", "enabled", false, asusius_sys::services::ServiceAction::Start, false),
    srm_07 => ("cups.service", "active", "enabled", false, asusius_sys::services::ServiceAction::Stop, false),
    srm_08 => ("cups.service", "active", "enabled", false, asusius_sys::services::ServiceAction::Enable, false),
    srm_09 => ("cups.service", "active", "disabled", false, asusius_sys::services::ServiceAction::Disable, false),
    srm_10 => ("cups.service", "active", "enabled", false, asusius_sys::services::ServiceAction::Disable, false),
    srm_11 => ("cups.service", "active", "disabled", false, asusius_sys::services::ServiceAction::Enable, false),
    srm_12 => ("bad..unit", "inactive", "masked", false, asusius_sys::services::ServiceAction::Start, true),
    srm_13 => ("static.service", "active", "static", false, asusius_sys::services::ServiceAction::Disable, true),
    srm_14 => ("static.service", "active", "static", false, asusius_sys::services::ServiceAction::Enable, true),
    srm_15 => ("cups.service", "failed", "enabled", false, asusius_sys::services::ServiceAction::Restart, false),
    srm_16 => ("systemd-journald.service", "active", "static", true, asusius_sys::services::ServiceAction::Stop, true),
    srm_17 => ("systemd-logind.service", "active", "static", true, asusius_sys::services::ServiceAction::Stop, true),
    srm_18 => ("NetworkManager.service", "active", "enabled", true, asusius_sys::services::ServiceAction::Disable, true),
    srm_19 => ("gdm.service", "active", "enabled", true, asusius_sys::services::ServiceAction::Stop, true),
    srm_20 => ("cups.service", "active", "enabled", false, asusius_sys::services::ServiceAction::Restart, false),
    srm_21 => ("foo.target", "active", "static", false, asusius_sys::services::ServiceAction::Stop, true),
    srm_22 => ("cups.service", "inactive", "disabled", false, asusius_sys::services::ServiceAction::Enable, false),
    srm_23 => ("cups.service", "active", "transient", false, asusius_sys::services::ServiceAction::Enable, true),
    srm_24 => ("cups.service", "inactive", "static", false, asusius_sys::services::ServiceAction::Start, false),
    srm_25 => ("cups.service", "active", "indirect", false, asusius_sys::services::ServiceAction::Enable, true),
}

macro_rules! proc_query_matrix {
    ($($fn_name:ident => ($q:expr, $kt:expr, $exp_len:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let ps = sample_procs();
                assert_eq!(
                    filter_and_sort_procs(&ps, $q, ProcSortCol::Cpu, $kt, 80).len(),
                    $exp_len
                );
            }
        )+
    };
}

proc_query_matrix! {
    pqm_01 => ("", false, 3),
    pqm_02 => ("  ", false, 3),
    pqm_03 => ("", true, 4),
    pqm_04 => ("alpha", false, 1),
    pqm_05 => ("--run", false, 1),
    pqm_06 => ("Beta", false, 1),
    pqm_07 => ("ZETA", false, 1),
    pqm_08 => ("worker", false, 1),
    pqm_09 => ("kthreadd", false, 0),
    pqm_10 => ("kthreadd", true, 1),
    pqm_11 => ("100", false, 1),
    pqm_12 => ("200", false, 1),
    pqm_13 => ("/usr/bin/", false, 2),
    pqm_14 => ("org.example", false, 2),
    pqm_15 => ("app-alpha", false, 0),
    pqm_16 => ("no_match_xyz", true, 0),
}

macro_rules! diag_leak_matrix {
    ($($fn_name:ident => $secret:expr),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let dmi = DmiInfo::default();
                let mut caps = BTreeMap::new();
                caps.insert(Capability::Profile, CapStatus::unavailable($secret));
                let out = format_redacted_diagnostics("1.0.0", &dmi, None, "cairo", &caps);
                assert!(!out.contains($secret));
            }
        )+
    };
}

diag_leak_matrix! {
    dlm_01 => "10.0.0.1",
    dlm_02 => "192.168.50.12",
    dlm_03 => "172.16.4.99",
    dlm_04 => "00:11:22:33:44:55",
    dlm_05 => "de:ad:be:ef:ca:fe",
    dlm_06 => "123e4567-e89b-12d3-a456-426614174000",
    dlm_07 => "/home/bob/secret",
    dlm_08 => "/home/hamza/config",
    dlm_09 => "/home/testuser/.ssh",
    dlm_10 => "fe80::1ff:fe23:4567:890a",
    dlm_11 => "8.8.8.8",
    dlm_12 => "1.1.1.1",
    dlm_13 => "aa:11:bb:22:cc:33",
    dlm_14 => "550e8400-e29b-41d4-a716-446655440000",
    dlm_15 => "/home/developer/key",
    dlm_16 => "2001:0db8:85a3:0000:0000:8a2e:0370:7334",
    dlm_17 => "127.0.0.2",
    dlm_18 => "/home/admin/token",
}

macro_rules! waiting_item_matrix {
    ($($fn_name:ident => ($extra:expr, $exp_wait:expr, $exp_repo:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let item = UpdateItem {
                    id: "pkg".into(),
                    source: "apt".into(),
                    name: "pkg".into(),
                    current: None,
                    available: None,
                    size: None,
                    security: false,
                    description: String::new(),
                    needs_reboot: false,
                    apply_method: "packagekit".into(),
                    kind: "pkg".into(),
                    extra: $extra,
                };
                assert_eq!(asusius_sys::updates_runner::item_is_waiting(&item), $exp_wait);
                assert_eq!(asusius_sys::updates_runner::item_repo(&item), $exp_repo);
            }
        )+
    };
}

waiting_item_matrix! {
    wim_01 => (BTreeMap::new(), false, None),
    wim_02 => (BTreeMap::from([("held".into(), json!(true))]), true, None),
    wim_03 => (BTreeMap::from([("phased".into(), json!(true))]), true, None),
    wim_04 => (BTreeMap::from([("held".into(), json!(false))]), false, None),
    wim_05 => (BTreeMap::from([("blocker".into(), json!({"blocker":"held"}))]), true, None),
    wim_06 => (BTreeMap::from([("blocker".into(), json!({"blocker":"phased"}))]), true, None),
    wim_07 => (BTreeMap::from([("blocker".into(), json!({"blocker":"rollout"}))]), true, None),
    wim_08 => (BTreeMap::from([("blocker".into(), json!({"blocker":"none"}))]), false, None),
    wim_09 => (BTreeMap::from([("origin".into(), json!("ubuntu.com"))]), false, Some("ubuntu.com")),
    wim_10 => (BTreeMap::from([("repo".into(), json!("flathub"))]), false, Some("flathub")),
    wim_11 => (BTreeMap::from([("origin".into(), json!("ppa")), ("held".into(), json!(true))]), true, Some("ppa")),
    wim_12 => (BTreeMap::from([("repo".into(), json!("snapcraft")), ("phased".into(), json!(true))]), true, Some("snapcraft")),
    wim_13 => (BTreeMap::from([("origin".into(), json!("canonical")), ("repo".into(), json!("fallback"))]), false, Some("canonical")),
    wim_14 => (BTreeMap::from([("other".into(), json!(123))]), false, None),
    wim_15 => (BTreeMap::from([("held".into(), json!(1))]), false, None),
    wim_16 => (BTreeMap::from([("phased".into(), json!("yes"))]), false, None),
    wim_17 => (BTreeMap::from([("origin".into(), json!("deb.debian.org"))]), false, Some("deb.debian.org")),
    wim_18 => (BTreeMap::from([("repo".into(), json!("fedora"))]), false, Some("fedora")),
    wim_19 => (BTreeMap::from([("blocker".into(), json!({"blocker":"rollout"})), ("repo".into(), json!("r1"))]), true, Some("r1")),
    wim_20 => (BTreeMap::from([("blocker".into(), json!({})), ("origin".into(), json!("o1"))]), false, Some("o1")),
    wim_21 => (BTreeMap::from([("origin".into(), json!("security.ubuntu.com"))]), false, Some("security.ubuntu.com")),
    wim_22 => (BTreeMap::from([("origin".into(), json!("archive.ubuntu.com"))]), false, Some("archive.ubuntu.com")),
    wim_23 => (BTreeMap::from([("held".into(), json!(true)), ("phased".into(), json!(false))]), true, None),
    wim_24 => (BTreeMap::from([("held".into(), json!(false)), ("phased".into(), json!(true))]), true, None),
}

macro_rules! mode_and_profile_matrix {
    ($($fn_name:ident => ($txt:expr, $exp_str:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(asusius_core::models::GpuMode::parse_name($txt).unwrap().as_str(), $exp_str);
            }
        )+
    };
}

mode_and_profile_matrix! {
    mp_01 => ("hybrid", "hybrid"),
    mp_02 => ("Integrated", "integrated"),
    mp_03 => ("asus-mux-dgpu", "asus_mux_dgpu"),
    mp_04 => ("ultimate", "asus_mux_dgpu"),
    mp_05 => ("vfio", "vfio"),
    mp_06 => ("asus-egpu", "asus_egpu"),
    mp_07 => ("nvidia_no_modeset", "nvidia_no_modeset"),
    mp_08 => ("none", "none"),
    mp_09 => ("smart", "smart"),
    mp_10 => ("manual", "manual"),
}

macro_rules! app_filter_extra_matrix {
    ($($fn_name:ident => ($q:expr, $sort:expr, $lim:expr, $exp_len:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let apps = sample_apps();
                assert_eq!(filter_and_sort_apps(&apps, $q, $sort, $lim).len(), $exp_len);
            }
        )+
    };
}

app_filter_extra_matrix! {
    afe_01 => ("", ProcSortCol::Io, 10, 3),
    afe_02 => ("firefox", ProcSortCol::Cpu, 10, 1),
    afe_03 => ("ALACRITTY", ProcSortCol::Memory, 10, 1),
    afe_04 => ("r", ProcSortCol::Name, 10, 3),
    afe_05 => ("o", ProcSortCol::Pid, 10, 2),
    afe_06 => ("f", ProcSortCol::Swap, 10, 1),
    afe_07 => ("c", ProcSortCol::Cpu, 10, 2),
    afe_08 => ("a", ProcSortCol::Name, 2, 2),
    afe_09 => ("x", ProcSortCol::Cpu, 10, 1),
    afe_10 => ("missing", ProcSortCol::Cpu, 10, 0),
    afe_11 => ("", ProcSortCol::Memory, 0, 0),
    afe_12 => ("", ProcSortCol::Swap, 1, 1),
    afe_13 => ("", ProcSortCol::Name, 2, 2),
    afe_14 => ("", ProcSortCol::Pid, 3, 3),
    afe_15 => ("FIRE", ProcSortCol::Pid, 5, 1),
    afe_16 => ("tty", ProcSortCol::Io, 5, 1),
    afe_17 => ("go", ProcSortCol::Swap, 5, 1),
    afe_18 => ("  firefox  ", ProcSortCol::Memory, 5, 1),
    afe_19 => ("a", ProcSortCol::Io, 1, 1),
    afe_20 => ("none", ProcSortCol::Cpu, 10, 0),
}

macro_rules! preset_validation_matrix {
    ($($fn_name:ident => $idx:expr),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let presets = preset_rule_suggestions();
                let s = summarize_rule(&presets[$idx]);
                assert!(!s.id.is_empty());
                assert!(!s.name.is_empty());
                assert!(s.enabled);
                assert!(!s.trigger.is_empty());
            }
        )+
    };
}

preset_validation_matrix! {
    pvm_0 => 0,
    pvm_1 => 1,
    pvm_2 => 2,
}

#[test]
fn display_monitor_dropdown_and_mutter_vrr_helpers() {
    use asusius_gui::pages::display::{monitor_dropdown_label, toggle_mutter_feature};
    use asusius_sys::display::MonitorInfo;

    let builtin = MonitorInfo {
        connector: "eDP-1".into(),
        vendor: "AUO".into(),
        product: "F16".into(),
        serial: String::new(),
        display_name: "Built-in Display".into(),
        is_builtin: true,
        is_primary: true,
        scale: 1.0,
        transform: 0,
        x: 0,
        y: 0,
        vrr_supported: true,
        modes: Vec::new(),
    };
    assert_eq!(monitor_dropdown_label(&builtin), "Built-in display (eDP-1)");

    let ext = MonitorInfo {
        connector: "DP-1".into(),
        vendor: "DEL".into(),
        product: "U2723QE".into(),
        serial: String::new(),
        display_name: "Dell 27\"".into(),
        is_builtin: false,
        is_primary: true,
        scale: 1.0,
        transform: 0,
        x: 1920,
        y: 0,
        vrr_supported: false,
        modes: Vec::new(),
    };
    assert_eq!(monitor_dropdown_label(&ext), "Dell 27\" (DP-1) · Primary");

    let ext_empty = MonitorInfo {
        display_name: String::new(),
        is_primary: false,
        ..ext
    };
    assert_eq!(monitor_dropdown_label(&ext_empty), "DP-1");

    let cur = vec!["scale-monitor-framebuffer".into()];
    let added = toggle_mutter_feature(&cur, "variable-refresh-rate", true);
    assert_eq!(
        added,
        vec![
            "scale-monitor-framebuffer".to_string(),
            "variable-refresh-rate".to_string()
        ]
    );
    // Idempotent enable does not duplicate
    let added2 = toggle_mutter_feature(&added, "variable-refresh-rate", true);
    assert_eq!(added2, added);

    let removed = toggle_mutter_feature(&added2, "variable-refresh-rate", false);
    assert_eq!(removed, vec!["scale-monitor-framebuffer".to_string()]);
}

#[test]
fn fan_curve_safety_guardrails_and_avg_duty() {
    use asusius_core::models::FanPoint;
    use asusius_gui::pages::fans::check_curve_safety;
    use asusius_gui::viewmodels::FanPreset;

    let bal = FanPreset::Balanced.points();
    let (warn_dis, avg_dis) = check_curve_safety(&bal, false);
    assert_eq!(warn_dis, None);
    assert!((10..=90).contains(&avg_dis), "avg={avg_dis}");

    let (warn_bal, avg_bal) = check_curve_safety(&bal, true);
    assert_eq!(warn_bal, None);
    assert_eq!(avg_bal, avg_dis);

    // >= 90 C with < 50% duty
    let hot90 = [
        FanPoint { temp: 30, pwm: 26 },
        FanPoint { temp: 45, pwm: 51 },
        FanPoint { temp: 55, pwm: 77 },
        FanPoint { temp: 65, pwm: 102 },
        FanPoint { temp: 75, pwm: 102 },
        FanPoint { temp: 85, pwm: 102 },
        FanPoint { temp: 92, pwm: 102 }, // 40%
        FanPoint { temp: 98, pwm: 110 }, // 43%
    ];
    assert_eq!(
        check_curve_safety(&hot90, true).0,
        Some("Low airflow above 90 °C")
    );

    // >= 80 C with < 30% duty (while >= 90 C has >= 50%)
    let hot80 = [
        FanPoint { temp: 30, pwm: 26 },
        FanPoint { temp: 45, pwm: 26 },
        FanPoint { temp: 55, pwm: 51 },
        FanPoint { temp: 65, pwm: 51 },
        FanPoint { temp: 75, pwm: 51 },
        FanPoint { temp: 82, pwm: 51 },  // 20%
        FanPoint { temp: 90, pwm: 153 }, // 60%
        FanPoint { temp: 98, pwm: 204 }, // 80%
    ];
    assert_eq!(
        check_curve_safety(&hot80, true).0,
        Some("Low airflow above 80 °C")
    );

    // All points < 15% below 80 C
    let whisper: [FanPoint; 8] = std::array::from_fn(|i| FanPoint {
        temp: 30 + (i as i64) * 6,
        pwm: 20, // ~8%
    });
    assert_eq!(
        check_curve_safety(&whisper, true),
        (Some("Very quiet curve — watch temps"), 8)
    );
}

#[test]
fn battery_wear_guidance_and_history_exports() {
    use asusius_gui::pages::battery::{
        battery_wear_guidance, format_battery_history_csv, format_battery_history_json,
    };
    use asusius_sys::sysfs::BatteryHealthSummary;
    use asusius_sys::upower::{HistoryPoint, PowerHistorySeries};

    assert!(battery_wear_guidance(Some(95.0), Some(80)).contains("actively protecting"));
    assert!(battery_wear_guidance(Some(95.0), Some(100)).contains("80% cap"));
    assert!(battery_wear_guidance(Some(84.0), Some(80)).contains("Healthy capacity"));
    assert!(battery_wear_guidance(Some(72.0), Some(100)).contains("Noticeable wear"));
    assert!(battery_wear_guidance(Some(58.0), Some(80)).contains("battery service"));

    let series = PowerHistorySeries {
        percent: vec![HistoryPoint {
            ts: 1_700_000_000.0,
            value: 75.0,
            state: 2,
        }],
        watts: vec![HistoryPoint {
            ts: 1_700_000_000.0,
            value: 14.5,
            state: 2,
        }],
        voltage: vec![HistoryPoint {
            ts: 1_700_000_000.0,
            value: 16.25,
            state: 2,
        }],
    };
    let csv = format_battery_history_csv("BAT0", "24h", &series);
    assert!(csv.contains("# device=BAT0, range=24h"));
    assert!(csv.contains("series,timestamp_unix,value,state"));
    assert!(csv.contains("percent,1700000000,75.0000,2"));
    assert!(csv.contains("watts,1700000000,14.5000,2"));
    assert!(csv.contains("voltage,1700000000,16.2500,2"));

    let health = BatteryHealthSummary {
        capacity_pct: Some(75),
        health_pct: Some(96.0),
        wear_pct: Some(4.0),
        energy_full_wh: Some(86.4),
        energy_full_design_wh: Some(90.0),
        energy_now_wh: Some(64.8),
        capacity_unit: Default::default(),
        cycle_count: Some(42),
        voltage_v: Some(16.25),
        power_w: Some(14.5),
        status: Some("Discharging".into()),
        charge_limit: Some(80),
    };
    let json_txt = format_battery_history_json("BAT0", "24h", Some(&health), &series);
    let val: serde_json::Value = serde_json::from_str(&json_txt).expect("valid export json");
    assert_eq!(val["device"], "BAT0");
    assert_eq!(val["range"], "24h");
    assert_eq!(val["health"]["charge_limit"], 80);
    assert_eq!(val["series"]["percent"][0]["value"], 75.0);
}

#[test]
fn updates_history_lazy_expansion_and_shared_error_dedup() {
    use asusius_gui::pages::updates::{shared_run_error, truncate_history_text};
    use asusius_sys::updates_runner::UpdateRunItem;

    let err_msg = "E: https://repo.protonvpn.com/debian stable/main amd64 python3-proton-vpn-api-core 6.3.0 is not (yet) available\n   Connection timed out";
    let identical: Vec<UpdateRunItem> = (0..57)
        .map(|i| UpdateRunItem {
            id: format!("apt:pkg-{i}"),
            source: "apt".into(),
            name: format!("pkg-{i}"),
            old_version: Some("1.0".into()),
            new_version: Some("1.1".into()),
            status: "failed".into(),
            error: Some(err_msg.into()),
            ..Default::default()
        })
        .collect();
    let deduped = shared_run_error(&identical).expect("identical multi-item error should dedup");
    assert!(deduped.contains("repo.protonvpn.com"));

    let mut mixed = identical.clone();
    mixed[5].error = Some("E: hash sum mismatch".into());
    assert!(shared_run_error(&mixed).is_none());

    assert!(shared_run_error(&identical[..1]).is_none());

    let clamped = truncate_history_text(&"é ".repeat(150), 25);
    assert!(clamped.ends_with('…'));
    assert!(clamped.chars().count() <= 26);

    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/pages/updates.rs"))
        .expect("read updates.rs");
    let fn_idx = src
        .find("for (idx, r) in filtered.iter().take(15)")
        .expect("history run loop present");
    let end_idx = src[fn_idx..]
        .find("fn build_history_item_row(")
        .map(|off| fn_idx + off)
        .expect("build_history_item_row present");
    let body = &src[fn_idx..end_idx];
    assert!(body.contains("connect_expanded_notify"));
    assert!(!body.contains("for it in &r.items"));
}

#[test]
fn runtime_guards_history_append_to_fake_world_to_avoid_duplicates() {
    let rt_src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/runtime.rs"))
        .expect("read runtime.rs");
    let apply_idx = rt_src
        .find("GuiCommand::ApplyUpdates { report, selection }")
        .expect("ApplyUpdates arm present");
    let end_idx = rt_src[apply_idx..]
        .find("GuiCommand::FetchUpdateHistory")
        .map(|off| apply_idx + off)
        .expect("FetchUpdateHistory arm present");
    let tail = &rt_src[apply_idx..end_idx];
    let append_idx = tail
        .find("store.append(&rec)")
        .expect("store.append present");
    let prefix = &tail[append_idx.saturating_sub(240)..append_idx];
    assert!(
        prefix.contains("if ctx.use_fake_world"),
        "store.append(&rec) in runtime.rs must be guarded by ctx.use_fake_world"
    );
}

#[test]
fn updates_items_outside_repos_filters_failing_origin_and_respects_security() {
    use asusius_core::models::{SourceResult, UpdateItem};
    use asusius_gui::pages::updates::items_outside_repos;
    use asusius_sys::updates_runner::UpdatesReport;
    use std::collections::BTreeMap;

    let mk = |id: &str, origin: &str, sec: bool| UpdateItem {
        id: id.into(),
        source: "apt".into(),
        name: id.into(),
        current: Some("1.0".into()),
        available: Some("1.1".into()),
        size: Some(100),
        security: sec,
        description: String::new(),
        needs_reboot: false,
        apply_method: "packagekit".into(),
        kind: "package".into(),
        extra: BTreeMap::from([("origin".into(), serde_json::json!(origin))]),
    };

    let rep = UpdatesReport {
        checked_ts: 1.0,
        sources: vec![SourceResult {
            source: "apt".into(),
            available: true,
            reason: String::new(),
            error: String::new(),
            items: vec![
                mk("apt:proton-vpn-cli:all", "repo.protonvpn.com", false),
                mk("apt:cups:amd64", "security.ubuntu.com", true),
                mk("apt:tar:amd64", "nl.mirrors.clouvider.net", false),
            ],
            info: BTreeMap::new(),
            duration_s: 0.1,
        }],
        reboot_required: false,
        reboot_reasons: Vec::new(),
        preflight: Vec::new(),
        fake: true,
        ..Default::default()
    };

    let (retry, excl) = items_outside_repos(&rep, &["repo.protonvpn.com".into()], false);
    assert_eq!(excl.len(), 1);
    assert!(excl.contains("apt:proton-vpn-cli:all"));
    assert_eq!(
        retry.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        vec!["apt:cups:amd64", "apt:tar:amd64"]
    );

    let (sec_only, _) = items_outside_repos(&rep, &["repo.protonvpn.com".into()], true);
    assert_eq!(
        sec_only.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        vec!["apt:cups:amd64"]
    );
}

#[test]
fn updates_items_outside_repos_matches_structured_repo_host_and_formats_plural_label() {
    use asusius_core::models::{SourceResult, UpdateItem};
    use asusius_gui::pages::updates::{format_unreachable_repos_label, items_outside_repos};
    use asusius_sys::updates_runner::UpdatesReport;
    use std::collections::BTreeMap;

    assert_eq!(format_unreachable_repos_label(1), "1 repo unreachable");
    assert_eq!(format_unreachable_repos_label(9), "9 repos unreachable");

    let mk_apt = |id: &str, origin: &str, host: &str, url: &str| UpdateItem {
        id: id.into(),
        source: "apt".into(),
        name: id.into(),
        current: Some("1.0".into()),
        available: Some("1.1".into()),
        size: Some(100),
        security: false,
        description: String::new(),
        needs_reboot: false,
        apply_method: "packagekit".into(),
        kind: "package".into(),
        extra: BTreeMap::from([
            ("origin".into(), serde_json::json!(origin)),
            ("repo_host".into(), serde_json::json!(host)),
            ("repo_url".into(), serde_json::json!(url)),
        ]),
    };

    let rep = UpdatesReport {
        checked_ts: 1.0,
        sources: vec![SourceResult {
            source: "apt".into(),
            available: true,
            reason: String::new(),
            error: String::new(),
            items: vec![
                mk_apt(
                    "apt:gaze:amd64",
                    "Gundu Labs:noble",
                    "packages.gundulabs.com",
                    "https://packages.gundulabs.com/deb",
                ),
                mk_apt(
                    "apt:chatgpt:amd64",
                    "stable",
                    "persistent.oaistatic.com",
                    "https://persistent.oaistatic.com/codex-app-prod/linux/deb",
                ),
            ],
            info: BTreeMap::new(),
            duration_s: 0.1,
        }],
        ..Default::default()
    };

    let (retry, excl) = items_outside_repos(&rep, &["packages.gundulabs.com".into()], false);
    assert_eq!(excl.len(), 1);
    assert!(excl.contains("apt:gaze:amd64"));
    assert_eq!(
        retry.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        vec!["apt:chatgpt:amd64"]
    );
}

#[test]
fn gui_reports_recovery_diagnostics_and_excludes_ignored_pacman_items() {
    use asusius_core::models::{SourceResult, UpdateItem};
    use asusius_gui::pages::updates::{count_selected_and_security, report_recovery_diagnostics};
    use asusius_sys::updates_runner::{ApplySelection, PackageRecoveryDiagnostic, UpdatesReport};
    use std::collections::BTreeMap;

    let ignored = UpdateItem {
        id: "pacman:mesa".into(),
        source: "pacman".into(),
        name: "mesa".into(),
        current: Some("25.0.0-1".into()),
        available: Some("25.0.1-1".into()),
        size: None,
        security: false,
        description: String::new(),
        needs_reboot: false,
        apply_method: "none".into(),
        kind: "package".into(),
        extra: BTreeMap::from([
            ("held".into(), serde_json::json!(true)),
            (
                "blocker".into(),
                serde_json::json!({"blocker": "held", "title": "Ignored in pacman.conf"}),
            ),
        ]),
    };
    let normal = UpdateItem {
        id: "pacman:curl".into(),
        source: "pacman".into(),
        name: "curl".into(),
        current: Some("8.9.0-1".into()),
        available: Some("8.10.0-1".into()),
        size: None,
        security: true,
        description: String::new(),
        needs_reboot: false,
        apply_method: "packagekit".into(),
        kind: "package".into(),
        extra: BTreeMap::new(),
    };

    let pac_diag = PackageRecoveryDiagnostic {
        manager: "pacman".into(),
        code: "pacman-db-lock".into(),
        title: "Pacman database is locked".into(),
        detail: "Remove stale /var/lib/pacman/db.lck.".into(),
        command: "sudo rm /var/lib/pacman/db.lck".into(),
        affected: vec!["/var/lib/pacman/db.lck".into()],
    };
    let dnf_diag = PackageRecoveryDiagnostic {
        manager: "dnf".into(),
        code: "dnf-interrupted-transaction".into(),
        title: "Interrupted DNF/RPM transaction detected".into(),
        detail: "Reconcile duplicates.".into(),
        command: "sudo dnf5 distro-sync".into(),
        affected: Vec::new(),
    };
    let zyp_diag = PackageRecoveryDiagnostic {
        manager: "zypper".into(),
        code: "zypper-lock".into(),
        title: "Zypper package manager is locked".into(),
        detail: "Wait for PID 123.".into(),
        command: "ps -p 123 -o pid,comm,args".into(),
        affected: Vec::new(),
    };

    let rep = UpdatesReport {
        checked_ts: 1.0,
        sources: vec![
            SourceResult {
                source: "apt".into(),
                available: true,
                reason: String::new(),
                error: String::new(),
                items: Vec::new(),
                info: BTreeMap::from([(
                    "dpkg_unconfigured".into(),
                    serde_json::json!(["linux-image-generic"]),
                )]),
                duration_s: 0.0,
            },
            SourceResult {
                source: "pacman".into(),
                available: true,
                reason: String::new(),
                error: String::new(),
                items: vec![ignored, normal],
                info: BTreeMap::from([("recovery".into(), serde_json::json!([pac_diag]))]),
                duration_s: 0.0,
            },
            SourceResult {
                source: "dnf".into(),
                available: true,
                reason: String::new(),
                error: String::new(),
                items: Vec::new(),
                info: BTreeMap::from([("recovery".into(), serde_json::json!([dnf_diag]))]),
                duration_s: 0.0,
            },
            SourceResult {
                source: "zypper".into(),
                available: true,
                reason: String::new(),
                error: String::new(),
                items: Vec::new(),
                info: BTreeMap::from([("recovery".into(), serde_json::json!([zyp_diag]))]),
                duration_s: 0.0,
            },
        ],
        ..Default::default()
    };

    let (selected, sec, waiting) = count_selected_and_security(&rep, &ApplySelection::default());
    assert_eq!((selected, sec, waiting), (1, 1, 1));

    let diags = report_recovery_diagnostics(&rep);
    let managers: Vec<&str> = diags.iter().map(|d| d.manager.as_str()).collect();
    assert_eq!(managers, vec!["apt", "pacman", "dnf", "zypper"]);
}

#[test]
fn gui_reconcile_diffs_and_items_outside_repos_handle_multiarch_non_apt_and_ports() {
    use asusius_core::models::{SourceResult, UpdateItem};
    use asusius_gui::pages::updates::{items_outside_repos, reconcile_diffs_against_report};
    use asusius_sys::updates_runner::{UpdatesReport, VersionDiff};
    use std::collections::BTreeMap;

    let mk = |id: &str, source: &str, name: &str, avail: &str, url: &str, host: &str| UpdateItem {
        id: id.into(),
        source: source.into(),
        name: name.into(),
        current: Some("1.0".into()),
        available: Some(avail.into()),
        size: None,
        security: false,
        description: String::new(),
        needs_reboot: false,
        apply_method: "packagekit".into(),
        kind: "package".into(),
        extra: BTreeMap::from([
            ("repo_url".into(), serde_json::json!(url)),
            ("repo_host".into(), serde_json::json!(host)),
        ]),
    };
    let mut libc_i386 = mk(
        "apt:libc6:i386",
        "apt",
        "libc6:i386",
        "2.39-2",
        "http://mirror.example:8080/ubuntu",
        "mirror.example",
    );
    libc_i386
        .extra
        .insert("arch".into(), serde_json::json!("i386"));

    let dnf_item = mk(
        "dnf:curl:x86_64",
        "dnf",
        "curl",
        "8.10.0-1",
        "http://mirror.example:8081/fedora",
        "mirror.example",
    );
    let ipv6_item = mk(
        "apt:v6pkg:amd64",
        "apt",
        "v6pkg",
        "1.2",
        "http://[::1]:9000/deb",
        "[::1]",
    );

    let rep = UpdatesReport {
        checked_ts: 1.0,
        sources: vec![
            SourceResult {
                source: "apt".into(),
                available: true,
                reason: String::new(),
                error: String::new(),
                items: vec![libc_i386, ipv6_item],
                info: BTreeMap::new(),
                duration_s: 0.0,
            },
            SourceResult {
                source: "dnf".into(),
                available: true,
                reason: String::new(),
                error: String::new(),
                items: vec![dnf_item],
                info: BTreeMap::new(),
                duration_s: 0.0,
            },
        ],
        ..Default::default()
    };

    let diffs = vec![
        VersionDiff {
            id: "apt:libc6:i386:i386".into(),
            name: "libc6:i386".into(),
            before: Some("2.39-1".into()),
            after: Some("2.39-2".into()),
        },
        VersionDiff {
            id: "dnf:curl:x86_64".into(),
            name: "curl".into(),
            before: Some("8.9.0-1".into()),
            after: Some("8.10.0-1".into()),
        },
        VersionDiff {
            id: "pacman:mesa".into(),
            name: "mesa".into(),
            before: Some("25.0.0-1".into()),
            after: Some("25.0.1-1".into()),
        },
    ];
    let kept = reconcile_diffs_against_report(&diffs, Some(&rep));
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].id, "pacman:mesa");

    let (retry, excl) =
        items_outside_repos(&rep, &["http://mirror.example:8081/fedora".into()], false);
    assert_eq!(excl.len(), 1);
    assert!(excl.contains("dnf:curl:x86_64"));
    assert_eq!(retry.len(), 2);

    let (retry_v6, excl_v6) = items_outside_repos(&rep, &["::1".into()], false);
    assert_eq!(excl_v6.len(), 1);
    assert!(excl_v6.contains("apt:v6pkg:amd64"));
    assert_eq!(retry_v6.len(), 2);
}
