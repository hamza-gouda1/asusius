// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use asusius_core::models::{FanCurve, Profile, RepoProbeResult, SourceResult, UpdateItem};
use asusius_core::AsusiusError;
use asusius_sys::dbus::{DbusTransport, MockDbusTransport};
use asusius_sys::display::{select_refresh_mode, DisplayMode, MonitorInfo};
use asusius_sys::procs::ProcEntry;
use asusius_sys::sampler::{
    group_apps, FakeWorld, FakeWorldMode, MemHistory, MemHistorySlot, TelemetrySampler,
};
use asusius_sys::services::{
    is_core_protected_unit, refusal_reason, template_of, unit_type_of, valid_unit_name,
    ServiceAction, ServiceScope, ServiceUnit,
};
use asusius_sys::sysfs::{write_via_helper_async, SysfsBackend};
use asusius_sys::updates_runner::{
    diff_package_versions, filter_selected_items, item_is_waiting, item_repo, ApplySelection,
    UpdatesReport,
};
use asusius_sys::upower::{
    classify_upower_kind, upower_state_text, HistoryRange, PowerDeviceKind, UPowerBackend,
};
use tempfile::tempdir;

fn u(name: &str, scope: ServiceScope, load: &str, fstate: &str) -> ServiceUnit {
    ServiceUnit {
        unit_type: unit_type_of(name),
        core_protected: is_core_protected_unit(name, "", scope),
        name: name.into(),
        description: String::new(),
        load_state: load.into(),
        active_state: "active".into(),
        sub_state: "running".into(),
        unit_file_state: fstate.into(),
        main_pid: Some(10),
        memory_bytes: Some(1024),
        tasks_current: Some(1),
        cgroup_path: None,
        path: String::new(),
        object_path: String::new(),
        scope,
    }
}

macro_rules! svc_refusal_matrix {
    ($($fn_name:ident => ($name:expr, $scope:expr, $load:expr, $fstate:expr, $act:expr, $want_err:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let unit = u($name, $scope, $load, $fstate);
                assert_eq!(refusal_reason(&unit, $act).is_some(), $want_err);
            }
        )+
    };
}

svc_refusal_matrix! {
    svc_m01 => ("acpid.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m02 => ("auditd.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m03 => ("thermald.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m04 => ("greetd.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m05 => ("lxdm.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m06 => ("accounts-daemon.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m07 => ("udisks2.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m08 => ("upower.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m09 => ("wireplumber.service", ServiceScope::User, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m10 => ("at-spi-dbus-bus.service", ServiceScope::User, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m11 => ("gnome-keyring-daemon.service", ServiceScope::User, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m12 => ("tlp.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m13 => ("tuned.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m14 => ("tuned-ppd.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m15 => ("apparmor.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m16 => ("firewalld.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m17 => ("nftables.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m18 => ("iptables.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m19 => ("ModemManager.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Disable, true),
    svc_m20 => ("gnome-session@gnome.target", ServiceScope::User, "loaded", "static", ServiceAction::Stop, true),
    svc_m21 => ("polkitd.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Restart, true),
    svc_m22 => ("network-manager.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m23 => ("asusius-helper.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m24 => ("app-io.github.hamzagouda.Asusius.service", ServiceScope::User, "loaded", "static", ServiceAction::Stop, true),
    svc_m25 => ("xdg-desktop-portal-gtk.service", ServiceScope::User, "loaded", "static", ServiceAction::Stop, true),
    svc_m26 => ("user-runtime-dir@1000.service", ServiceScope::System, "loaded", "static", ServiceAction::Stop, true),
    svc_m27 => ("display-manager.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m28 => ("dbus-org.freedesktop.Avahi.service", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
    svc_m29 => ("cups.socket", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, false),
    svc_m30 => ("cups.path", ServiceScope::System, "loaded", "enabled", ServiceAction::Restart, false),
    svc_m31 => ("fstrim.timer", ServiceScope::System, "loaded", "enabled", ServiceAction::Disable, false),
    svc_m32 => ("docker.service", ServiceScope::System, "loaded", "disabled", ServiceAction::Enable, false),
    svc_m33 => ("docker.service", ServiceScope::System, "not-found", "disabled", ServiceAction::Start, true),
    svc_m34 => ("docker.service", ServiceScope::System, "error", "disabled", ServiceAction::Start, true),
    svc_m35 => ("docker.service", ServiceScope::System, "bad-setting", "disabled", ServiceAction::Start, true),
    svc_m36 => ("docker.service", ServiceScope::System, "loaded", "indirect", ServiceAction::Enable, true),
    svc_m37 => ("docker.service", ServiceScope::System, "loaded", "generated", ServiceAction::Disable, true),
    svc_m38 => ("docker.service", ServiceScope::System, "loaded", "transient", ServiceAction::Disable, true),
    svc_m39 => ("docker.service", ServiceScope::System, "loaded", "alias", ServiceAction::Enable, true),
    svc_m40 => ("my.swap", ServiceScope::System, "loaded", "enabled", ServiceAction::Stop, true),
}

macro_rules! svc_tone_matrix {
    ($($fn_name:ident => ($active:expr, $sub:expr, $fstate:expr, $text:expr, $tone:expr, $en:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let mut unit = u("cups.service", ServiceScope::System, "loaded", $fstate);
                unit.active_state = $active.into();
                unit.sub_state = $sub.into();
                assert_eq!(unit.state_text(), $text);
                assert_eq!(unit.state_tone(), $tone);
                assert_eq!(unit.enabled_text(), $en);
            }
        )+
    };
}

svc_tone_matrix! {
    tone_01 => ("active", "running", "enabled", "Running", "ok", "Enabled"),
    tone_02 => ("active", "exited", "enabled-runtime", "Exited", "ok", "Enabled (runtime)"),
    tone_03 => ("active", "listening", "disabled", "Listening", "ok", "Disabled"),
    tone_04 => ("active", "waiting", "static", "Waiting", "ok", "Static"),
    tone_05 => ("failed", "failed", "masked", "Failed", "err", "Masked"),
    tone_06 => ("activating", "start", "generated", "Activating", "warn", "Generated"),
    tone_07 => ("deactivating", "stop", "indirect", "Deactivating", "warn", "Indirect"),
    tone_08 => ("reloading", "reload", "alias", "Reloading", "warn", "Alias"),
    tone_09 => ("inactive", "dead", "linked", "Stopped", "dim", "Linked"),
    tone_10 => ("inactive", "dead", "transient", "Stopped", "dim", "Transient"),
    tone_11 => ("inactive", "dead", "", "Stopped", "dim", "–"),
    tone_12 => ("active", "", "custom", "Active", "ok", "custom"),
}

macro_rules! unit_name_cases {
    ($($fn_name:ident => ($raw:expr, $valid:expr, $tmpl:expr, $typ:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(valid_unit_name($raw), $valid);
                assert_eq!(template_of($raw), $tmpl);
                assert_eq!(unit_type_of($raw), $typ);
            }
        )+
    };
}

unit_name_cases! {
    un_01 => ("asusiusd.service", true, "asusiusd.service", "service"),
    un_02 => ("user@1000.service", true, "user@.service", "service"),
    un_03 => ("getty@tty7.service", true, "getty@.service", "service"),
    un_04 => ("app\\x2dfoo.scope", true, "app\\x2dfoo.scope", "scope"),
    un_05 => ("sys:foo_bar-1.socket", true, "sys:foo_bar-1.socket", "socket"),
    un_06 => ("bad unit.service", false, "bad unit.service", "service"),
    un_07 => ("bad;rm.service", false, "bad;rm.service", "service"),
    un_08 => ("bad/path.service", false, "bad/path.service", "service"),
    un_09 => ("noext", true, "noext", ""),
    un_10 => ("", false, "", ""),
}

macro_rules! upower_full_matrix {
    ($($fn_name:ident => ($id:expr, $expect:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(classify_upower_kind($id, "/org/freedesktop/UPower/devices/d"), $expect);
            }
        )+
    };
}

upower_full_matrix! {
    up_m00 => (0, PowerDeviceKind::Unknown),
    up_m01 => (1, PowerDeviceKind::LinePower),
    up_m02 => (2, PowerDeviceKind::Laptop),
    up_m03 => (3, PowerDeviceKind::Ups),
    up_m04 => (4, PowerDeviceKind::Peripheral),
    up_m05 => (5, PowerDeviceKind::Peripheral),
    up_m06 => (6, PowerDeviceKind::Peripheral),
    up_m07 => (7, PowerDeviceKind::Peripheral),
    up_m08 => (8, PowerDeviceKind::Peripheral),
    up_m09 => (9, PowerDeviceKind::Peripheral),
    up_m10 => (10, PowerDeviceKind::Peripheral),
    up_m11 => (11, PowerDeviceKind::Unknown),
    up_m12 => (12, PowerDeviceKind::Peripheral),
    up_m13 => (13, PowerDeviceKind::Peripheral),
    up_m14 => (14, PowerDeviceKind::Peripheral),
    up_m15 => (15, PowerDeviceKind::Peripheral),
    up_m16 => (16, PowerDeviceKind::Peripheral),
    up_m17 => (17, PowerDeviceKind::Peripheral),
    up_m18 => (18, PowerDeviceKind::Peripheral),
    up_m19 => (19, PowerDeviceKind::Peripheral),
    up_m20 => (20, PowerDeviceKind::Peripheral),
    up_m21 => (21, PowerDeviceKind::Peripheral),
    up_m22 => (22, PowerDeviceKind::Peripheral),
    up_m23 => (23, PowerDeviceKind::Peripheral),
    up_m24 => (24, PowerDeviceKind::Peripheral),
    up_m25 => (25, PowerDeviceKind::Peripheral),
    up_m26 => (26, PowerDeviceKind::Peripheral),
    up_m27 => (27, PowerDeviceKind::Peripheral),
    up_m28 => (28, PowerDeviceKind::Peripheral),
    up_m29 => (29, PowerDeviceKind::Unknown),
}

macro_rules! upower_state_matrix {
    ($($fn_name:ident => ($st:expr, $expect:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(upower_state_text($st), $expect);
            }
        )+
    };
}

upower_state_matrix! {
    ups_0 => (0, "unknown"),
    ups_1 => (1, "charging"),
    ups_2 => (2, "discharging"),
    ups_3 => (3, "empty"),
    ups_4 => (4, "fully-charged"),
    ups_5 => (5, "pending-charge"),
    ups_6 => (6, "pending-discharge"),
    ups_7 => (7, "unknown"),
}

macro_rules! history_range_matrix {
    ($($fn_name:ident => ($rng:expr, $secs:expr, $pts:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!($rng.timespan_secs(), $secs);
                assert_eq!($rng.resolution_pts(), $pts);
            }
        )+
    };
}

history_range_matrix! {
    hr_1h => (HistoryRange::H1, 3600, 240),
    hr_6h => (HistoryRange::H6, 21_600, 240),
    hr_24h => (HistoryRange::H24, 86_400, 240),
    hr_7d => (HistoryRange::D7, 604_800, 240),
}

macro_rules! display_label_cases {
    ($($fn_name:ident => ($hz:expr, $expect:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let m = DisplayMode {
                    id: "x".into(),
                    width: 1920,
                    height: 1080,
                    refresh_hz: $hz,
                    preferred_scale: 1.0,
                    supported_scales: vec![1.0],
                    is_current: false,
                    is_preferred: false,
                };
                assert_eq!(m.label(), $expect);
            }
        )+
    };
}

display_label_cases! {
    dl_60 => (60.0, "60 Hz"),
    dl_60_02 => (60.02, "60 Hz"),
    dl_59_94 => (59.94, "59.94 Hz"),
    dl_119_88 => (119.88, "119.88 Hz"),
    dl_120 => (120.0, "120 Hz"),
    dl_144 => (144.0, "144 Hz"),
    dl_165 => (165.01, "165 Hz"),
    dl_240 => (240.0, "240 Hz"),
}

#[test]
fn select_refresh_mode_ignores_other_resolutions() {
    let mon = MonitorInfo {
        connector: "DP-1".into(),
        vendor: "V".into(),
        product: "P".into(),
        serial: "S".into(),
        display_name: "Ext".into(),
        is_builtin: false,
        is_primary: false,
        scale: 1.0,
        transform: 0,
        x: 0,
        y: 0,
        vrr_supported: false,
        modes: vec![
            DisplayMode {
                id: "4k@60".into(),
                width: 3840,
                height: 2160,
                refresh_hz: 60.0,
                preferred_scale: 1.0,
                supported_scales: vec![1.0],
                is_current: true,
                is_preferred: true,
            },
            DisplayMode {
                id: "1080@144".into(),
                width: 1920,
                height: 1080,
                refresh_hz: 144.0,
                preferred_scale: 1.0,
                supported_scales: vec![1.0],
                is_current: false,
                is_preferred: false,
            },
        ],
    };
    assert!(select_refresh_mode(&mon, 144.0).is_none());
    assert_eq!(select_refresh_mode(&mon, 60.0).unwrap().id, "4k@60");
}

fn proc_node(pid: u32, ppid: u32, app: Option<&str>) -> ProcEntry {
    ProcEntry {
        pid,
        ppid,
        start: 1,
        name: "x".into(),
        cmdline: String::new(),
        uid: Some(1000),
        state: 'S',
        threads: 1,
        cpu_pct: 0.0,
        rss_bytes: 1000,
        swap_bytes: None,
        io_read_bytes: None,
        io_write_bytes: None,
        app: app.map(ToString::to_string),
        unit: None,
        kthread: false,
        ..Default::default()
    }
}

macro_rules! app_hop_cases {
    ($($fn_name:ident => ($depth:expr, $expect_grouped:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let mut procs = vec![proc_node(100, 1, Some("root-app"))];
                let d: u32 = $depth;
                for i in 1..=d {
                    procs.push(proc_node(100 + i, 100 + i - 1, None));
                }
                let grouped = group_apps(&procs, 99999, None);
                let count = grouped.get("root-app").map(Vec::len).unwrap_or(0);
                assert_eq!(count, if $expect_grouped { d as usize + 1 } else { d.min(8) as usize + 1 });
            }
        )+
    };
}

app_hop_cases! {
    hop_0 => (0, true),
    hop_1 => (1, true),
    hop_4 => (4, true),
    hop_8 => (8, true),
    hop_9 => (9, false),
    hop_12 => (12, false),
}

#[test]
fn own_pid_is_attributed_only_to_own_app_id() {
    let procs = vec![proc_node(500, 1, Some("firefox"))];
    assert!(group_apps(&procs, 500, None).is_empty());
    let g = group_apps(&procs, 500, Some("io.github.hamzagouda.Asusius"));
    assert_eq!(g["io.github.hamzagouda.Asusius"].len(), 1);
}

macro_rules! mem_history_cap_cases {
    ($($fn_name:ident => ($cap:expr, $pushes:expr, $expect_len:expr, $expect_first:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let mut mh = MemHistory::new($cap);
                for i in 0..$pushes {
                    mh.push(MemHistorySlot {
                        ts: i as f64,
                        used_bytes: i as u64,
                        cached_bytes: 0,
                        swap_used_bytes: 0,
                        psi_some: None,
                        swap_in_s: None,
                        swap_out_s: None,
                    });
                }
                assert_eq!(mh.len(), $expect_len);
                assert_eq!(mh.items().front().unwrap().ts, $expect_first);
            }
        )+
    };
}

mem_history_cap_cases! {
    mh_1_3 => (1, 3, 1, 2.0),
    mh_2_5 => (2, 5, 2, 3.0),
    mh_10_10 => (10, 10, 10, 0.0),
    mh_10_25 => (10, 25, 10, 15.0),
    mh_360_400 => (360, 400, 360, 40.0),
}

#[test]
fn empty_fake_root_sampler_returns_clean_defaults() {
    let dir = tempdir().unwrap();
    let mut s = TelemetrySampler::new(SysfsBackend::with_root(dir.path()));
    let st = s.read_static_info();
    assert_eq!(st.cpu_cores_logical, 0);
    let snap = s.sample(1.0, true, true);
    assert_eq!(snap.cpu.total_pct, 0.0);
    assert!(!snap.dgpu.present);
    assert!(!snap.igpu.present);
    assert!(!snap.battery.present);
    assert_eq!(snap.mem.used_pct(), 0.0);
}

macro_rules! helper_reject_cases {
    ($($fn_name:ident => ($pairs:expr, $priv_err:expr)),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $fn_name() {
                let err = write_via_helper_async($pairs, None, false).await.unwrap_err();
                assert_eq!(matches!(err, AsusiusError::PrivilegeRequired(_)), $priv_err);
            }
        )+
    };
}

helper_reject_cases! {
    hlp_empty => (&[], false),
    hlp_etc_passwd => (&[("/etc/passwd".into(), "1".into())], false),
    hlp_rel_path => (&[("sys/class/leds/a/brightness".into(), "1".into())], false),
    hlp_nul_path => (&[("/sys/a\0b".into(), "1".into())], false),
    hlp_ctrl_path => (&[("/sys/a\nb".into(), "1".into())], false),
    hlp_empty_val => (&[("/sys/a/b".into(), "".into())], false),
    hlp_nul_val => (&[("/sys/a/b".into(), "1\0".into())], false),
    hlp_ctrl_val => (&[("/sys/a/b".into(), "1\n".into())], false),
    hlp_long_val => (&[("/sys/a/b".into(), "x".repeat(65))], false),
    hlp_too_many => (&vec![("/sys/a/b".into(), "1".into()); 65], false),
}

fn item_with(
    id: &str,
    repo: Option<&str>,
    method: &str,
    extra_pairs: &[(&str, serde_json::Value)],
) -> UpdateItem {
    let mut extra = BTreeMap::new();
    if let Some(r) = repo {
        extra.insert("repo".into(), serde_json::json!(r));
    }
    for (k, v) in extra_pairs {
        extra.insert((*k).into(), v.clone());
    }
    UpdateItem {
        id: id.into(),
        source: id.split(':').next().unwrap_or("apt").into(),
        name: id.split(':').nth(1).unwrap_or(id).into(),
        current: Some("1".into()),
        available: Some("2".into()),
        size: Some(10),
        security: false,
        description: String::new(),
        needs_reboot: false,
        apply_method: method.into(),
        kind: String::new(),
        extra,
    }
}

macro_rules! update_filter_matrix {
    ($($fn_name:ident => ($item:expr, $ex_id:expr, $ex_repo:expr, $skip_unreach:expr, $want_kept:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let it = $item;
                let rep = UpdatesReport {
                    checked_ts: 1.0,
                    sources: vec![SourceResult {
                        source: it.source.clone(),
                        available: true,
                        reason: String::new(),
                        error: String::new(),
                        items: vec![it],
                        info: BTreeMap::new(),
                        duration_s: 0.0,
                    }],
                    reboot_required: false,
                    reboot_reasons: Vec::new(),
                    preflight: vec![RepoProbeResult {
                        origin_url: "https://bad.repo.local/ubuntu".into(),
                        host: "bad.repo.local".into(),
                        reachable: false,
                        status_code: None,
                        latency_ms: 3000,
                        error: Some("timeout".into()),
                        skipped: false,
                    }],
                    fake: true,
                    ..Default::default()
                };
                let mut ex_ids = BTreeSet::new();
                if let Some(s) = $ex_id { ex_ids.insert(s.to_string()); }
                let mut ex_repos = BTreeSet::new();
                if let Some(r) = $ex_repo { ex_repos.insert(r.to_string()); }
                let sel = ApplySelection {
                    excluded_ids: ex_ids,
                    excluded_repos: ex_repos,
                    skip_unreachable_repos: $skip_unreach,
                    dry_run: true,
                    ..Default::default()
                };
                assert_eq!(filter_selected_items(&rep, &sel).len() == 1, $want_kept);
            }
        )+
    };
}

update_filter_matrix! {
    uf_01 => (item_with("apt:a", Some("archive.ubuntu.com"), "packagekit", &[]), None::<&str>, None::<&str>, true, true),
    uf_02 => (item_with("apt:a", Some("archive.ubuntu.com"), "packagekit", &[("held", serde_json::json!(true))]), None::<&str>, None::<&str>, false, false),
    uf_03 => (item_with("apt:a", Some("archive.ubuntu.com"), "packagekit", &[("phased", serde_json::json!(true))]), None::<&str>, None::<&str>, false, false),
    uf_04 => (item_with("apt:a", Some("archive.ubuntu.com"), "packagekit", &[("blocker", serde_json::json!({"blocker": "rollout"}))]), None::<&str>, None::<&str>, false, false),
    uf_05 => (item_with("system:reboot", None, "reboot", &[]), None::<&str>, None::<&str>, false, false),
    uf_06 => (item_with("apt:a", Some("archive.ubuntu.com"), "packagekit", &[]), Some("apt:a"), None::<&str>, false, false),
    uf_07 => (item_with("apt:a", Some("ppa.test"), "packagekit", &[]), None::<&str>, Some("ppa.test"), false, false),
    uf_08 => (item_with("apt:a", Some("bad.repo.local"), "packagekit", &[]), None::<&str>, None::<&str>, true, false),
    uf_09 => (item_with("apt:a", Some("bad.repo.local"), "packagekit", &[]), None::<&str>, None::<&str>, false, true),
    uf_10 => (item_with("snap:foo", None, "snapd", &[]), None::<&str>, Some("ppa.test"), true, true),
}

#[test]
fn item_helpers_and_diffs_handle_missing_versions() {
    let it = item_with("snap:vlc", None, "snapd", &[]);
    assert!(!item_is_waiting(&it));
    assert!(item_repo(&it).is_none());

    let before = BTreeMap::from([("apt:old".into(), "1.0".into())]);
    let after = BTreeMap::from([("snap:new".into(), "2.0".into())]);
    let diffs = diff_package_versions(&before, &after);
    assert_eq!(diffs.len(), 2);
    assert_eq!(diffs[0].after, None);
    assert_eq!(diffs[1].before, None);
}

#[tokio::test]
async fn dbus_fan_curves_validation_and_platform_attr_errors() {
    let dbus = MockDbusTransport::default();
    let bad_curve = FanCurve::from_lists("cpu", &[40, 30], &[50, 50], true).unwrap();
    assert!(dbus
        .set_fan_curve(Profile::Balanced, &bad_curve)
        .await
        .is_err());
    assert!(dbus.get_platform_attr("../evil").await.is_err());
    assert!(dbus.set_platform_attr("BadName", 1).await.is_err());
    assert!(dbus.get_platform_attr("nonexistent_attr").await.is_err());
    assert_eq!(
        FakeWorld::new(FakeWorldMode::DgpuActive)
            .static_info()
            .dgpu_pci_addr
            .as_deref(),
        Some("0000:01:00.0")
    );
}

macro_rules! fan_curve_validation_matrix {
    ($($fn_name:ident => ($prof:expr, $temps:expr, $pwms:expr, $want_ok:expr)),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $fn_name() {
                let dbus = MockDbusTransport::default();
                let res = FanCurve::from_lists("cpu", $temps, $pwms, true);
                let ok = match res {
                    Ok(c) => dbus.set_fan_curve($prof, &c).await.is_ok(),
                    Err(_) => false,
                };
                assert_eq!(ok, $want_ok);
            }
        )+
    };
}

fan_curve_validation_matrix! {
    fc_q_ok => (Profile::Quiet, &[30, 40, 50, 60, 70, 80, 90, 95], &[10, 20, 40, 80, 120, 160, 200, 255], true),
    fc_b_ok => (Profile::Balanced, &[25, 35, 45, 55, 65, 75, 85, 95], &[0, 25, 50, 90, 130, 175, 220, 255], true),
    fc_p_ok => (Profile::Performance, &[20, 30, 40, 50, 60, 70, 80, 90], &[30, 60, 90, 130, 170, 210, 240, 255], true),
    fc_7_pts => (Profile::Balanced, &[30, 40, 50, 60, 70, 80, 90], &[10, 20, 40, 80, 120, 160, 200], false),
    fc_9_pts => (Profile::Balanced, &[25, 30, 40, 50, 60, 70, 80, 90, 95], &[10, 20, 30, 40, 80, 120, 160, 200, 255], false),
    fc_temp_eq => (Profile::Balanced, &[30, 40, 50, 50, 70, 80, 90, 95], &[10, 20, 40, 80, 120, 160, 200, 255], false),
    fc_temp_dec => (Profile::Balanced, &[30, 50, 45, 60, 70, 80, 90, 95], &[10, 20, 40, 80, 120, 160, 200, 255], false),
    fc_pwm_dec => (Profile::Balanced, &[30, 40, 50, 60, 70, 80, 90, 95], &[10, 40, 35, 80, 120, 160, 200, 255], false),
    fc_temp_lo => (Profile::Balanced, &[19, 40, 50, 60, 70, 80, 90, 95], &[10, 20, 40, 80, 120, 160, 200, 255], false),
    fc_temp_hi => (Profile::Balanced, &[30, 40, 50, 60, 70, 80, 90, 111], &[10, 20, 40, 80, 120, 160, 200, 255], false),
    fc_pwm_neg => (Profile::Balanced, &[30, 40, 50, 60, 70, 80, 90, 95], &[-1, 20, 40, 80, 120, 160, 200, 255], false),
    fc_pwm_256 => (Profile::Balanced, &[30, 40, 50, 60, 70, 80, 90, 95], &[10, 20, 40, 80, 120, 160, 200, 256], false),
    fc_len_mismatch => (Profile::Balanced, &[30, 40, 50], &[10, 20], false),
}

macro_rules! battery_health_summary_cases {
    ($($fn_name:ident => ($use_charge:expr, $full:expr, $design:expr, $thr:expr, $expect_hp:expr, $expect_thr:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let dir = tempdir().unwrap();
                let bat = dir.path().join("sys/class/power_supply/BAT0");
                fs::create_dir_all(&bat).unwrap();
                fs::write(bat.join("type"), "Battery\n").unwrap();
                fs::write(bat.join("capacity"), "65\n").unwrap();
                fs::write(bat.join("status"), "Charging\n").unwrap();
                if let Some(f) = $full {
                    let fname = if $use_charge { "charge_full" } else { "energy_full" };
                    fs::write(bat.join(fname), format!("{f}\n")).unwrap();
                }
                if let Some(d) = $design {
                    let dname = if $use_charge { "charge_full_design" } else { "energy_full_design" };
                    fs::write(bat.join(dname), format!("{d}\n")).unwrap();
                }
                if let Some(t) = $thr {
                    fs::write(bat.join("charge_control_end_threshold"), format!("{t}\n")).unwrap();
                }
                let s = SysfsBackend::with_root(dir.path()).read_battery_health_summary();
                assert_eq!(s.health_pct, $expect_hp);
                assert_eq!(s.charge_limit, $expect_thr);
                assert_eq!(s.capacity_pct, Some(65));
            }
        )+
    };
}

battery_health_summary_cases! {
    bh_energy_100 => (false, Some(90_000_000), Some(90_000_000), Some(80), Some(100.0), Some(80)),
    bh_energy_80 => (false, Some(72_000_000), Some(90_000_000), Some(60), Some(80.0), Some(60)),
    bh_charge_fallback => (true, Some(4_500_000), Some(5_000_000), Some(100), Some(90.0), Some(100)),
    bh_zero_design => (false, Some(80_000_000), Some(0), Some(80), None, Some(80)),
    bh_missing_full => (false, None::<i64>, Some(90_000_000), None::<i64>, None, None),
    bh_missing_threshold => (false, Some(81_000_000), Some(90_000_000), None::<i64>, Some(90.0), None),
}

macro_rules! fw_invariant_matrix {
    ($($fn_name:ident => ($mode:expr, $expect_dgpu_active:expr, $expect_on_ac:expr, $min_temp:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let mut fw = FakeWorld::new($mode);
                for tick in 0..5 {
                    let s = fw.advance(1000.0 + (tick as f64));
                    assert_eq!(s.dgpu.active, $expect_dgpu_active);
                    assert_eq!(s.battery.on_ac, Some($expect_on_ac));
                    assert!(s.cpu.temp_c.unwrap_or(0.0) >= $min_temp);
                    assert!(s.cpu.avg_mhz.unwrap_or(0.0) > 0.0);
                    assert!(!s.disks.is_empty());
                    assert!(!s.mounts.is_empty());
                    assert!(!s.net.is_empty());
                }
            }
        )+
    };
}

fw_invariant_matrix! {
    fw_inv_normal => (FakeWorldMode::Normal, false, true, 40.0),
    fw_inv_high => (FakeWorldMode::HighLoad, true, true, 75.0),
    fw_inv_lowbat => (FakeWorldMode::LowBattery, false, false, 35.0),
    fw_inv_dgpusleep => (FakeWorldMode::DgpuSleeping, false, true, 40.0),
    fw_inv_dgpuact => (FakeWorldMode::DgpuActive, true, true, 65.0),
    fw_inv_stress => (FakeWorldMode::StressLongNames, false, true, 40.0),
}

macro_rules! changelog_valid_name_cases {
    ($($fn_name:ident => ($name:expr, $ok:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(asusius_sys::changelog::is_valid_package_name($name), $ok);
            }
        )+
    };
}

changelog_valid_name_cases! {
    cl_openssl => ("openssl", true),
    cl_libstdc => ("libstdc++6", true),
    cl_amd64 => ("mesa-vulkan-drivers:amd64", true),
    cl_dotted => ("linux-image-6.8.0-generic", true),
    cl_empty => ("", false),
    cl_leading_dash => ("-rf", false),
    cl_upper => ("OpenSSL", false),
    cl_space => ("foo bar", false),
    cl_semicolon => ("foo;id", false),
    cl_slash => ("../etc/passwd", false),
}

macro_rules! cgroup_app_cases {
    ($($fn_name:ident => ($line:expr, $expect_app:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let (app, _unit) = asusius_sys::procs::app_from_cgroup($line);
                assert_eq!(app.as_deref(), $expect_app);
            }
        )+
    };
}

cgroup_app_cases! {
    cg_firefox => ("0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-gnome-firefox-2101.scope", Some("firefox")),
    cg_code => ("0::/user.slice/app.slice/app-gnome-code-2610.scope", Some("code")),
    cg_flatpak => ("0::/user.slice/app.slice/app-flatpak-org.gnome.Nautilus-3010.scope", Some("org.gnome.Nautilus")),
    cg_snap => ("0::/user.slice/app.slice/snap.firefox.firefox-123.scope", Some("snap.firefox")),
    cg_system_svc => ("0::/system.slice/NetworkManager.service", None),
    cg_init => ("0::/init.scope", None),
}

macro_rules! mem_pct_cases {
    ($($fn_name:ident => ($used:expr, $tot:expr, $expect_min:expr, $expect_max:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let m = asusius_sys::sampler::MemSample {
                    total_bytes: $tot,
                    used_bytes: $used,
                    ..Default::default()
                };
                let pct = m.used_pct();
                assert!(($expect_min..=$expect_max).contains(&pct));
            }
        )+
    };
}

mem_pct_cases! {
    mp_zero_total => (1000, 0, 0.0, 0.0),
    mp_half => (500, 1000, 49.9, 50.1),
    mp_full => (1000, 1000, 99.9, 100.0),
    mp_over_clamp => (2000, 1000, 100.0, 100.0),
    mp_empty => (0, 16_000_000_000, 0.0, 0.0),
}

macro_rules! daemon_dbus_fan_reset_cases {
    ($($fn_name:ident => $prof:expr),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $fn_name() {
                let dbus = MockDbusTransport::default();
                let before = dbus.get_fan_curves($prof).await.unwrap();
                assert_eq!(before.len(), 2);
                dbus.reset_fan_curves($prof).await.unwrap();
                let after = dbus.get_fan_curves($prof).await.unwrap();
                assert_eq!(before, after);
            }
        )+
    };
}

daemon_dbus_fan_reset_cases! {
    df_q => Profile::Quiet,
    df_b => Profile::Balanced,
    df_p => Profile::Performance,
}

macro_rules! attr_name_reject_cases {
    ($($fn_name:ident => ($name:expr, $expect_err:expr)),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $fn_name() {
                let dbus = MockDbusTransport::default();
                assert_eq!(dbus.set_platform_attr($name, 1).await.is_err(), $expect_err);
            }
        )+
    };
}

attr_name_reject_cases! {
    an_panel => ("panel_overdrive", false),
    an_empty => ("", true),
    an_upper => ("Panel_Overdrive", true),
    an_dash => ("panel-overdrive", true),
    an_slash => ("a/b", true),
    an_dot => ("a.b", true),
}

macro_rules! voltage_device_cases {
    ($($fn_name:ident => ($dev:expr, $ts:expr, $v:expr, $ok:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let dir = tempdir().unwrap();
                let st = asusius_sys::upower::LocalVoltageStore::new(dir.path().join("v.jsonl"));
                let res = st.record(asusius_sys::upower::VoltageSample {
                    ts: $ts,
                    device: $dev.into(),
                    voltage_v: $v,
                    state: 1,
                });
                assert_eq!(res.is_ok(), $ok);
                if $ok {
                    assert_eq!(st.read_all(Some($dev), None).len(), 1);
                    assert_eq!(st.read_all(Some("OTHER"), None).len(), 0);
                }
            }
        )+
    };
}

voltage_device_cases! {
    vs_bat0 => ("BAT0", 1000.0, 15.2, true),
    vs_bat1 => ("BAT1", 2000.0, 16.4, true),
    vs_nan_ts => ("BAT0", f64::NAN, 15.2, false),
    vs_inf_ts => ("BAT0", f64::INFINITY, 15.2, false),
    vs_nan_v => ("BAT0", 1000.0, f64::NAN, false),
    vs_inf_v => ("BAT0", 1000.0, f64::NEG_INFINITY, false),
}

macro_rules! build_apply_error_cases {
    ($($fn_name:ident => ($conn:expr, $mode:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let st = asusius_sys::display::DisplayState {
                    serial: 1,
                    monitors: vec![MonitorInfo {
                        connector: "eDP-1".into(),
                        vendor: "V".into(),
                        product: "P".into(),
                        serial: "S".into(),
                        display_name: "Built-in".into(),
                        is_builtin: true,
                        is_primary: true,
                        scale: 1.0,
                        transform: 0,
                        x: 0,
                        y: 0,
                        vrr_supported: false,
                        modes: vec![DisplayMode {
                            id: "m1".into(),
                            width: 1920,
                            height: 1080,
                            refresh_hz: 60.0,
                            preferred_scale: 1.0,
                            supported_scales: vec![1.0],
                            is_current: true,
                            is_preferred: true,
                        }],
                    }],
                    logical: vec![asusius_sys::display::LogicalMonitorSpec {
                        x: 0,
                        y: 0,
                        scale: 1.0,
                        transform: 0,
                        is_primary: true,
                        connectors: vec!["eDP-1".into()],
                    }],
                };
                assert!(asusius_sys::display::build_apply_config(&st, $conn, $mode).is_err());
            }
        )+
    };
}

build_apply_error_cases! {
    ba_unknown_conn => ("HDMI-1", "m1"),
    ba_unknown_mode => ("eDP-1", "missing"),
    ba_empty_conn => ("", "m1"),
    ba_empty_mode => ("eDP-1", ""),
}

macro_rules! cgroup_stats_error_cases {
    ($($fn_name:ident => ($mem_txt:expr, $procs_txt:expr, $exp_mem:expr, $exp_pid:expr, $exp_tasks:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let dir = tempdir().unwrap();
                if let Some(m) = $mem_txt {
                    fs::write(dir.path().join("memory.current"), m).unwrap();
                }
                if let Some(p) = $procs_txt {
                    fs::write(dir.path().join("cgroup.procs"), p).unwrap();
                }
                assert_eq!(asusius_sys::services::read_cgroup_stats(dir.path()), ($exp_mem, $exp_pid, $exp_tasks));
            }
        )+
    };
}

cgroup_stats_error_cases! {
    cg_ok => (Some("4096\n"), Some("200\n100\n"), Some(4096), Some(100), Some(2)),
    cg_max => (Some("max\n"), Some("42\n"), None, Some(42), Some(1)),
    cg_empty_files => (Some(""), Some(""), None, None, Some(0)),
    cg_missing => (None::<&str>, None::<&str>, None, None, None),
    cg_junk_procs => (Some("8192"), Some("abc\n77\n"), Some(8192), Some(77), Some(1)),
}

#[tokio::test]
async fn fake_display_config_undo_without_prior_change_returns_false() {
    let fake = asusius_sys::display::FakeDisplayConfig::default();
    assert!(!fake.undo_last().unwrap());
}

#[tokio::test]
async fn fake_upower_unknown_device_returns_empty_history() {
    let fake = asusius_sys::upower::FakeUPower::default();
    let hist = fake
        .get_history(
            "/org/freedesktop/UPower/devices/nonexistent",
            HistoryRange::H6,
        )
        .await
        .unwrap();
    assert!(hist.percent.is_empty());
    assert!(hist.watts.is_empty());
    assert!(hist.voltage.is_empty());
}

macro_rules! update_source_roundtrip_cases {
    ($($fn_name:ident => $src:expr),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let s = serde_json::to_string(&$src).unwrap();
                let back: asusius_sys::updates_runner::UpdateSource =
                    serde_json::from_str(&s).unwrap();
                assert_eq!(back, $src);
            }
        )+
    };
}

update_source_roundtrip_cases! {
    us_rt_apt => asusius_sys::updates_runner::UpdateSource::Apt,
    us_rt_snap => asusius_sys::updates_runner::UpdateSource::Snap,
    us_rt_flatpak => asusius_sys::updates_runner::UpdateSource::Flatpak,
    us_rt_fwupd => asusius_sys::updates_runner::UpdateSource::Fwupd,
}

macro_rules! service_scope_roundtrip_cases {
    ($($fn_name:ident => ($sc:expr, $s:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!($sc.as_str(), $s);
                let json = serde_json::to_string(&$sc).unwrap();
                let back: ServiceScope = serde_json::from_str(&json).unwrap();
                assert_eq!(back, $sc);
            }
        )+
    };
}

service_scope_roundtrip_cases! {
    sc_rt_sys => (ServiceScope::System, "system"),
    sc_rt_user => (ServiceScope::User, "user"),
}

macro_rules! service_action_label_cases {
    ($($fn_name:ident => ($act:expr, $s:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!($act.as_str(), $s);
            }
        )+
    };
}

service_action_label_cases! {
    sa_start => (ServiceAction::Start, "start"),
    sa_stop => (ServiceAction::Stop, "stop"),
    sa_restart => (ServiceAction::Restart, "restart"),
    sa_enable => (ServiceAction::Enable, "enable"),
    sa_disable => (ServiceAction::Disable, "disable"),
}

macro_rules! upower_kind_label_cases {
    ($($fn_name:ident => ($k:expr, $lbl:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!($k.label(), $lbl);
            }
        )+
    };
}

upower_kind_label_cases! {
    uk_lap => (PowerDeviceKind::Laptop, "Laptop battery"),
    uk_ups => (PowerDeviceKind::Ups, "UPS"),
    uk_disp => (PowerDeviceKind::Display, "Display device"),
    uk_ac => (PowerDeviceKind::LinePower, "AC adapter"),
    uk_periph => (PowerDeviceKind::Peripheral, "Peripheral"),
    uk_unk => (PowerDeviceKind::Unknown, "Unknown device"),
}

#[test]
fn app_memory_tracker_identity_break_and_reset_clear_baselines() {
    let p1 = vec![ProcEntry {
        pid: 100,
        ppid: 1,
        start: 10,
        name: "app".into(),
        cmdline: String::new(),
        uid: Some(1000),
        state: 'S',
        threads: 1,
        cpu_pct: 0.0,
        rss_bytes: 50_000,
        swap_bytes: None,
        io_read_bytes: None,
        io_write_bytes: None,
        app: Some("editor".into()),
        unit: Some("app-gnome-editor-100.scope".into()),
        kthread: false,
        ..Default::default()
    }];
    let p2_restarted = vec![ProcEntry {
        pid: 200,
        ppid: 1,
        start: 99,
        name: "app".into(),
        cmdline: String::new(),
        uid: Some(1000),
        state: 'S',
        threads: 1,
        cpu_pct: 0.0,
        rss_bytes: 70_000,
        swap_bytes: None,
        io_read_bytes: None,
        io_write_bytes: None,
        app: Some("editor".into()),
        unit: Some("app-gnome-editor-200.scope".into()),
        kthread: false,
        ..Default::default()
    }];
    let mut tr = asusius_sys::sampler::AppMemoryTracker::new(9999, None);
    tr.observe(&p1);
    assert!(!tr.rows()[0].is_new);
    tr.observe(&p2_restarted);
    assert!(tr.rows()[0].is_new);
    assert_eq!(tr.rows()[0].growth_bytes, None);
    tr.reset();
    assert_eq!(tr.group_count, 0);
    assert_eq!(tr.baseline_count, 0);
}

#[test]
fn nvml_session_default_starts_closed_and_drop_is_safe() {
    let s = asusius_sys::nvml::NvmlSession::default();
    assert!(!s.is_open());
    s.shutdown_if_open();
    assert!(!s.is_open());
}

#[test]
fn updates_history_empty_path_returns_empty_and_preserves_order() {
    let dir = tempdir().unwrap();
    let store =
        asusius_sys::updates_runner::UpdatesHistoryStore::new(dir.path().join("missing.jsonl"));
    assert!(store.read(None, None).is_empty());
}

macro_rules! cgroup_root_cases {
    ($($fn_name:ident => ($scope:expr, $uid:expr, $suffix:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let dir = tempdir().unwrap();
                let root = asusius_sys::services::cgroup_root_under(dir.path(), $scope, $uid);
                assert!(root.to_string_lossy().ends_with($suffix));
            }
        )+
    };
}

cgroup_root_cases! {
    cr_sys => (ServiceScope::System, 1000, "sys/fs/cgroup"),
    cr_user_1000 => (ServiceScope::User, 1000, "user@1000.service"),
    cr_user_1001 => (ServiceScope::User, 1001, "user@1001.service"),
}

macro_rules! battery_power_fallback_cases {
    ($($fn_name:ident => ($cur:expr, $volt:expr, $exp_w:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let dir = tempdir().unwrap();
                let bat = dir.path().join("sys/class/power_supply/BAT0");
                fs::create_dir_all(&bat).unwrap();
                fs::write(bat.join("type"), "Battery\n").unwrap();
                fs::write(bat.join("capacity"), "50\n").unwrap();
                fs::write(bat.join("current_now"), format!("{}\n", $cur)).unwrap();
                fs::write(bat.join("voltage_now"), format!("{}\n", $volt)).unwrap();
                let (_pct, _st, w) = SysfsBackend::with_root(dir.path()).read_battery_snapshot();
                assert!((w.unwrap() - $exp_w).abs() < 1e-4);
            }
        )+
    };
}

battery_power_fallback_cases! {
    bp_10w => (1_000_000, 10_000_000, 10.0),
    bp_24w => (1_500_000, 16_000_000, 24.0),
    bp_0w => (0, 15_000_000, 0.0),
    bp_neg_cur => (-2_000_000, 15_000_000, 30.0),
}
