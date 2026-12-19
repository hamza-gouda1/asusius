// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::os::unix::fs::symlink;

use asusius_sys::display::{
    build_apply_config, select_refresh_mode, DisplayConfigBackend, DisplayMode, DisplayState,
    FakeDisplayConfig, LogicalMonitorSpec, MonitorInfo,
};
use asusius_sys::services::{
    cgroup_map, cgroup_root_under, is_core_protected_unit, read_cgroup_stats, refusal_reason,
    template_of, unit_type_of, valid_unit_name, FakeServicesBackend, ServiceAction, ServiceScope,
    ServiceUnit, ServicesBackend,
};
use asusius_sys::upower::{
    classify_upower_kind, upower_state_text, FakeUPower, HistoryRange, LocalVoltageStore,
    PowerDeviceKind, UPowerBackend, VoltageSample, DISPLAY_DEVICE_PATH, MAX_TIMESPAN_S,
};
use proptest::prelude::*;
use tempfile::tempdir;

fn mk_unit(name: &str, scope: ServiceScope) -> ServiceUnit {
    ServiceUnit {
        unit_type: unit_type_of(name),
        core_protected: is_core_protected_unit(name, "", scope),
        name: name.into(),
        description: "Test unit".into(),
        load_state: "loaded".into(),
        active_state: "active".into(),
        sub_state: "running".into(),
        unit_file_state: "enabled".into(),
        main_pid: Some(1234),
        memory_bytes: Some(4096),
        tasks_current: Some(2),
        cgroup_path: None,
        path: format!("/usr/lib/systemd/{}/{name}", scope.as_str()),
        object_path: String::new(),
        scope,
    }
}

macro_rules! protect_cases {
    ($($fn_name:ident => ($name:expr, $path:expr, $scope:expr, $action:expr, $expect_refused:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let mut u = mk_unit($name, $scope);
                u.path = $path.into();
                let res = refusal_reason(&u, $action);
                assert_eq!(res.is_some(), $expect_refused, "unit={} action={:?} res={:?}", $name, $action, res);
            }
        )+
    };
}

protect_cases! {
    prot_dbus_stop => ("dbus.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_dbus_broker_stop => ("dbus-broker.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_dbus_sock_disable => ("dbus.socket", "", ServiceScope::System, ServiceAction::Disable, true),
    prot_systemd_journald_stop => ("systemd-journald.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_systemd_logind_restart => ("systemd-logind.service", "", ServiceScope::System, ServiceAction::Restart, true),
    prot_systemd_udevd_stop => ("systemd-udevd.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_polkit_stop => ("polkit.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_nm_stop => ("NetworkManager.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_nm_disp_restart => ("NetworkManager-dispatcher.service", "", ServiceScope::System, ServiceAction::Restart, true),
    prot_wpa_stop => ("wpa_supplicant.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_iwd_disable => ("iwd.service", "", ServiceScope::System, ServiceAction::Disable, true),
    prot_gdm_stop => ("gdm.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_gdm3_restart => ("gdm3.service", "", ServiceScope::System, ServiceAction::Restart, true),
    prot_sddm_stop => ("sddm.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_lightdm_stop => ("lightdm.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_user_template_stop => ("user@1000.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_getty_tty1_stop => ("getty@tty1.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_autovt_tty2_stop => ("autovt@tty2.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_asusd_stop => ("asusd.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_cardwired_restart => ("cardwired.service", "", ServiceScope::System, ServiceAction::Restart, true),
    prot_supergfxd_restart => ("supergfxd.service", "", ServiceScope::System, ServiceAction::Restart, true),
    prot_ppd_stop => ("power-profiles-daemon.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_asusiusd_user_stop => ("asusiusd.service", "", ServiceScope::User, ServiceAction::Stop, true),
    prot_gnome_shell_user_stop => ("org.gnome.Shell@wayland.service", "", ServiceScope::User, ServiceAction::Stop, true),
    prot_pipewire_user_restart => ("pipewire-pulse.service", "", ServiceScope::User, ServiceAction::Restart, true),
    prot_portal_user_stop => ("xdg-desktop-portal.service", "", ServiceScope::User, ServiceAction::Stop, true),
    prot_ssh_stop => ("ssh.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_sshd_disable => ("sshd.service", "", ServiceScope::System, ServiceAction::Disable, true),
    prot_ufw_stop => ("ufw.service", "", ServiceScope::System, ServiceAction::Stop, true),
    prot_alias_path_prot => ("display-link.service", "/usr/lib/systemd/system/gdm.service", ServiceScope::System, ServiceAction::Stop, true),
    prot_start_allowed => ("NetworkManager.service", "", ServiceScope::System, ServiceAction::Start, false),
    allow_cups_stop => ("cups.service", "", ServiceScope::System, ServiceAction::Stop, false),
    allow_cups_restart => ("cups.service", "", ServiceScope::System, ServiceAction::Restart, false),
    allow_cups_disable => ("cups.service", "", ServiceScope::System, ServiceAction::Disable, false),
    allow_bluetooth_stop => ("bluetooth.service", "", ServiceScope::System, ServiceAction::Stop, false),
    allow_docker_start => ("docker.service", "", ServiceScope::System, ServiceAction::Start, false),
    allow_docker_enable => ("docker.service", "", ServiceScope::System, ServiceAction::Enable, false),
    allow_custom_user_stop => ("my-worker.service", "", ServiceScope::User, ServiceAction::Stop, false),
    allow_timer_stop => ("apt-daily.timer", "", ServiceScope::System, ServiceAction::Stop, false),
    reject_slice_type => ("system.slice", "", ServiceScope::System, ServiceAction::Stop, true),
    reject_mount_type => ("boot-efi.mount", "", ServiceScope::System, ServiceAction::Stop, true),
    reject_scope_type => ("init.scope", "", ServiceScope::System, ServiceAction::Stop, true),
    reject_bad_unit_name => ("bad unit!.service", "", ServiceScope::System, ServiceAction::Start, true),
    reject_empty_unit_name => ("", "", ServiceScope::System, ServiceAction::Start, true),
}

#[test]
fn unit_state_labels_tones_and_refusal_edge_cases() {
    let mut u = mk_unit("custom.service", ServiceScope::User);
    assert_eq!(u.state_text(), "Running");
    assert_eq!(u.state_tone(), "ok");
    assert_eq!(u.enabled_text(), "Enabled");

    u.active_state = "failed".into();
    assert_eq!(u.state_text(), "Failed");
    assert_eq!(u.state_tone(), "err");

    u.active_state = "activating".into();
    assert_eq!(u.state_text(), "Activating");
    assert_eq!(u.state_tone(), "warn");

    u.active_state = "inactive".into();
    u.unit_file_state = "static".into();
    assert_eq!(u.state_text(), "Stopped");
    assert_eq!(u.state_tone(), "dim");
    assert_eq!(u.enabled_text(), "Static");
    assert!(refusal_reason(&u, ServiceAction::Enable).is_some());
    assert!(refusal_reason(&u, ServiceAction::Disable).is_some());

    u.load_state = "masked".into();
    assert!(refusal_reason(&u, ServiceAction::Start).is_some());

    assert_eq!(template_of("getty@tty1.service"), "getty@.service");
    assert_eq!(template_of("plain.service"), "plain.service");
    assert!(valid_unit_name("user@1000.service"));
    assert!(!valid_unit_name("../evil.service"));
}

#[test]
fn cgroup_stats_and_tree_walk_respect_depth_and_ignore_symlinks() {
    let dir = tempdir().unwrap();
    let r = dir.path();
    let user_cg = cgroup_root_under(r, ServiceScope::User, 1000);
    let svc = user_cg.join("app.slice/my-app.service");
    fs::create_dir_all(&svc).unwrap();
    fs::write(svc.join("memory.current"), "67108864\n").unwrap();
    fs::write(svc.join("cgroup.procs"), "3100\n2900\n4100\n").unwrap();

    let escape = dir.path().join("outside");
    fs::create_dir_all(&escape).unwrap();
    symlink(&escape, user_cg.join("evil.service")).unwrap();

    let (mem, pid, tasks) = read_cgroup_stats(&svc);
    assert_eq!(mem, Some(67_108_864));
    assert_eq!(pid, Some(2900));
    assert_eq!(tasks, Some(3));

    let map = cgroup_map(&user_cg, 4);
    assert!(map.contains_key("my-app.service"));
    assert!(!map.contains_key("evil.service"));
}

#[tokio::test]
async fn fake_services_backend_lifecycle_and_core_protection() {
    let backend = FakeServicesBackend::default();
    let sys_units = backend
        .list_units(ServiceScope::System, false)
        .await
        .unwrap();
    let cups = sys_units
        .iter()
        .find(|u| u.name == "cups.service")
        .unwrap()
        .clone();
    backend.act(&cups, ServiceAction::Stop).await.unwrap();
    let updated = backend
        .list_units(ServiceScope::System, false)
        .await
        .unwrap();
    assert_eq!(
        updated
            .iter()
            .find(|u| u.name == "cups.service")
            .unwrap()
            .active_state,
        "inactive"
    );

    let gdm = sys_units
        .iter()
        .find(|u| u.name == "gdm.service")
        .unwrap()
        .clone();
    assert!(backend.act(&gdm, ServiceAction::Stop).await.is_err());

    let user_units = backend.list_units(ServiceScope::User, false).await.unwrap();
    let custom = user_units
        .iter()
        .find(|u| u.name == "my-custom.service")
        .unwrap()
        .clone();
    backend.act(&custom, ServiceAction::Start).await.unwrap();
    let det = backend.details(&cups).await;
    assert!(det.fragment.is_some());
}

fn sample_monitor() -> MonitorInfo {
    MonitorInfo {
        connector: "eDP-1".into(),
        vendor: "BOE".into(),
        product: "Panel".into(),
        serial: "1".into(),
        display_name: "Built-in".into(),
        is_builtin: true,
        is_primary: true,
        scale: 1.5,
        transform: 0,
        x: 0,
        y: 0,
        vrr_supported: true,
        modes: vec![
            DisplayMode {
                id: "2560x1600@165.00".into(),
                width: 2560,
                height: 1600,
                refresh_hz: 165.01,
                preferred_scale: 1.5,
                supported_scales: vec![1.0, 1.5],
                is_current: true,
                is_preferred: true,
            },
            DisplayMode {
                id: "2560x1600@120.00".into(),
                width: 2560,
                height: 1600,
                refresh_hz: 120.0,
                preferred_scale: 1.5,
                supported_scales: vec![1.0, 1.5],
                is_current: false,
                is_preferred: false,
            },
            DisplayMode {
                id: "2560x1600@60.00".into(),
                width: 2560,
                height: 1600,
                refresh_hz: 60.02,
                preferred_scale: 1.5,
                supported_scales: vec![1.0, 1.5],
                is_current: false,
                is_preferred: false,
            },
            DisplayMode {
                id: "1920x1200@60.00".into(),
                width: 1920,
                height: 1200,
                refresh_hz: 60.0,
                preferred_scale: 1.0,
                supported_scales: vec![1.0],
                is_current: false,
                is_preferred: false,
            },
        ],
    }
}

macro_rules! display_rate_cases {
    ($($name:ident => ($target:expr, $expect_id:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $name() {
                let mon = sample_monitor();
                let found = select_refresh_mode(&mon, $target).map(|m| m.id.as_str());
                assert_eq!(found, $expect_id);
            }
        )+
    };
}

display_rate_cases! {
    disp_exact_165 => (165.0, Some("2560x1600@165.00")),
    disp_exact_120 => (120.0, Some("2560x1600@120.00")),
    disp_near_60 => (60.0, Some("2560x1600@60.00")),
    disp_within_half_hz => (119.6, Some("2560x1600@120.00")),
    disp_outside_half_hz => (90.0, None),
    disp_nan_rejected => (f64::NAN, None),
}

#[tokio::test]
async fn display_apply_config_and_undo_flow() {
    let mon = sample_monitor();
    let opts = mon.refresh_options();
    assert_eq!(opts.len(), 3);
    assert_eq!(opts[0].id, "2560x1600@165.00");
    assert_eq!(opts[1].label(), "120 Hz");

    let fake = FakeDisplayConfig::default();
    let st0 = fake.get_state().await.unwrap();
    assert_eq!(st0.monitors[0].current_mode().unwrap().refresh_hz, 165.0);
    fake.set_mode(&st0, "eDP-1", "2560x1600@60.000")
        .await
        .unwrap();
    let st1 = fake.get_state().await.unwrap();
    assert_eq!(
        st1.monitors[0].current_mode().unwrap().id,
        "2560x1600@60.000"
    );

    assert!(fake.undo_last().unwrap());
    let st2 = fake.get_state().await.unwrap();
    assert_eq!(
        st2.monitors[0].current_mode().unwrap().id,
        "2560x1600@165.000"
    );

    let empty_state = DisplayState {
        serial: 1,
        monitors: vec![mon],
        logical: vec![LogicalMonitorSpec {
            x: 0,
            y: 0,
            scale: 1.5,
            transform: 0,
            is_primary: true,
            connectors: vec!["eDP-1".into()],
        }],
    };
    assert!(build_apply_config(&empty_state, "HDMI-1", "x").is_err());
    assert!(build_apply_config(&empty_state, "eDP-1", "nonexistent").is_err());
    assert!(build_apply_config(&empty_state, "eDP-1", "2560x1600@120.00").is_ok());
}

macro_rules! upower_kind_cases {
    ($($fn_name:ident => ($id:expr, $path:expr, $expect:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(classify_upower_kind($id, $path), $expect);
            }
        )+
    };
}

upower_kind_cases! {
    up_kind_display => (2, DISPLAY_DEVICE_PATH, PowerDeviceKind::Display),
    up_kind_line => (1, "/org/freedesktop/UPower/devices/line_power_ADP0", PowerDeviceKind::LinePower),
    up_kind_laptop => (2, "/org/freedesktop/UPower/devices/battery_BAT0", PowerDeviceKind::Laptop),
    up_kind_ups => (3, "/org/freedesktop/UPower/devices/ups_hiddev0", PowerDeviceKind::Ups),
    up_kind_mouse => (4, "/org/freedesktop/UPower/devices/mouse_0", PowerDeviceKind::Peripheral),
    up_kind_kbd => (5, "/org/freedesktop/UPower/devices/keyboard_0", PowerDeviceKind::Peripheral),
    up_kind_phone => (12, "/org/freedesktop/UPower/devices/phone_0", PowerDeviceKind::Peripheral),
    up_kind_headset => (22, "/org/freedesktop/UPower/devices/headset_0", PowerDeviceKind::Peripheral),
    up_kind_media_player => (11, "/org/freedesktop/UPower/devices/other", PowerDeviceKind::Unknown),
    up_kind_unknown => (99, "/org/freedesktop/UPower/devices/other", PowerDeviceKind::Unknown),
}

#[tokio::test]
async fn upower_fake_history_and_local_voltage_store_retention() {
    assert_eq!(upower_state_text(1), "charging");
    assert_eq!(upower_state_text(2), "discharging");
    assert_eq!(upower_state_text(4), "fully-charged");
    assert_eq!(upower_state_text(99), "unknown");
    assert_eq!(HistoryRange::D7.timespan_secs(), MAX_TIMESPAN_S);

    let fake = FakeUPower::default();
    let devs = fake.enumerate_devices().await.unwrap();
    assert_eq!(devs.len(), 3);
    let hist = fake
        .get_history(
            "/org/freedesktop/UPower/devices/battery_BAT1",
            HistoryRange::H1,
        )
        .await
        .unwrap();
    assert!(!hist.percent.is_empty());
    assert_eq!(hist.percent.len(), hist.voltage.len());

    let dir = tempdir().unwrap();
    let vpath = dir.path().join("voltage.jsonl");
    fs::write(&vpath, "not-valid-json\n{\"ts\": NaN}\n").unwrap();
    let store = LocalVoltageStore::new(vpath.clone()).with_limits(5, 3600.0);

    // Record old sample + 6 newer samples: old pruned by retention, 6 trimmed to 5 by max_samples
    store
        .record(VoltageSample {
            ts: 100.0,
            device: "BAT1".into(),
            voltage_v: 14.9,
            state: 2,
        })
        .unwrap();
    for i in 1..=6 {
        store
            .record(VoltageSample {
                ts: 10_000.0 + (i as f64) * 60.0,
                device: "BAT1".into(),
                voltage_v: 15.0 + (i as f64) * 0.05,
                state: 1,
            })
            .unwrap();
    }
    let retained = store.read_all(Some("BAT1"), Some(10_360.0));
    assert_eq!(retained.len(), 5);
    assert!(retained.iter().all(|s| s.ts >= 10_120.0));
    assert!(store
        .record(VoltageSample {
            ts: f64::NAN,
            device: "BAT1".into(),
            voltage_v: 15.0,
            state: 1,
        })
        .is_err());
}

proptest! {
    #[test]
    fn prop_valid_unit_names_and_templates_never_panic(s in "[A-Za-z0-9_.@-]{1,40}\\.service") {
        let _ = is_core_protected_unit(&s, "", ServiceScope::System);
        let tmpl = template_of(&s);
        prop_assert!(tmpl.ends_with(".service"));
    }

    #[test]
    fn prop_upower_state_and_kind_always_defined(id in 0u32..128, state in 0u32..32) {
        let k = classify_upower_kind(id, "/org/freedesktop/UPower/devices/test");
        prop_assert!(!k.label().is_empty());
        prop_assert!(!upower_state_text(state).is_empty());
    }
}
