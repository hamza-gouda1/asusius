// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;

use asusius_core::models::{FanCurve, Profile, RepoProbeResult, SourceResult, UpdateItem};
use asusius_sys::dbus::{DbusTransport, MockDbusTransport};
use asusius_sys::nvml::NvmlSession;
use asusius_sys::sysfs::{write_via_helper_async, SysfsBackend};
use asusius_sys::updates_runner::{
    diff_package_versions, extract_failed_apt_hosts, filter_selected_items, item_is_waiting,
    parse_fwupd_json, validate_fwupd_launch_target, ApplySelection, FakeUpdatesRunner,
    SystemUpdatesRunner, UpdateRunItem, UpdateRunRecord, UpdateSource, UpdatesHistoryStore,
    UpdatesReport, UpdatesRunner,
};
use proptest::prelude::*;
use tempfile::tempdir;

fn mk_item(id: &str, source: &str, origin: Option<&str>, held: bool, phased: bool) -> UpdateItem {
    let mut extra = BTreeMap::new();
    if let Some(o) = origin {
        extra.insert("origin".into(), serde_json::json!(o));
    }
    if held {
        extra.insert("held".into(), serde_json::json!(true));
    }
    if phased {
        extra.insert("phased".into(), serde_json::json!(true));
    }
    UpdateItem {
        id: id.into(),
        source: source.into(),
        name: id.split(':').nth(1).unwrap_or(id).into(),
        current: Some("1.0".into()),
        available: Some("1.1".into()),
        size: Some(1024),
        security: false,
        description: "desc".into(),
        needs_reboot: false,
        apply_method: "packagekit".into(),
        kind: "pkg".into(),
        extra,
    }
}

macro_rules! source_meta_cases {
    ($($fn_name:ident => ($src:expr, $s:expr, $title:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!($src.as_str(), $s);
                assert_eq!($src.title(), $title);
            }
        )+
    };
}

source_meta_cases! {
    src_apt => (UpdateSource::Apt, "apt", "System packages"),
    src_snap => (UpdateSource::Snap, "snap", "Snaps"),
    src_flatpak => (UpdateSource::Flatpak, "flatpak", "Flatpak apps"),
    src_fwupd => (UpdateSource::Fwupd, "fwupd", "Firmware"),
}

#[test]
fn selection_filtering_waiting_and_version_diffs() {
    let held_item = mk_item(
        "apt:held-pkg",
        "apt",
        Some("archive.ubuntu.com"),
        true,
        false,
    );
    let phased_item = mk_item(
        "apt:phased-pkg",
        "apt",
        Some("archive.ubuntu.com"),
        false,
        true,
    );
    let mut blocker_item = mk_item(
        "apt:blocked",
        "apt",
        Some("archive.ubuntu.com"),
        false,
        false,
    );
    blocker_item.extra.insert(
        "blocker".into(),
        serde_json::json!({"blocker": "phased", "reason": "staged rollout"}),
    );
    let mut reboot_item = mk_item("system:reboot", "system", None, false, false);
    reboot_item.apply_method = "reboot".into();

    assert!(item_is_waiting(&held_item));
    assert!(item_is_waiting(&phased_item));
    assert!(item_is_waiting(&blocker_item));

    let normal_sec = mk_item(
        "apt:openssl",
        "apt",
        Some("security.ubuntu.com"),
        false,
        false,
    );
    let unreachable_ppa = mk_item("apt:custom", "apt", Some("ppa.dead.example"), false, false);
    let snap_ff = mk_item("snap:firefox", "snap", Some("snapcraft.io"), false, false);

    let report = UpdatesReport {
        checked_ts: 100.0,
        sources: vec![SourceResult {
            source: "apt".into(),
            available: true,
            reason: String::new(),
            error: String::new(),
            items: vec![
                held_item,
                phased_item,
                blocker_item,
                reboot_item,
                normal_sec,
                unreachable_ppa,
                snap_ff,
            ],
            info: BTreeMap::new(),
            duration_s: 0.1,
        }],
        reboot_required: false,
        reboot_reasons: Vec::new(),
        preflight: vec![RepoProbeResult {
            origin_url: "https://ppa.dead.example/ubuntu".into(),
            host: "ppa.dead.example".into(),
            reachable: false,
            status_code: None,
            latency_ms: 3000,
            error: Some("timeout".into()),
            skipped: false,
        }],
        fake: true,
        ..Default::default()
    };

    assert_eq!(report.update_count(), 3);

    let sel = ApplySelection {
        excluded_ids: BTreeSet::from(["snap:firefox".into()]),
        excluded_repos: BTreeSet::new(),
        skip_unreachable_repos: true,
        dry_run: true,
        ..Default::default()
    };
    let selected = filter_selected_items(&report, &sel);
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].id, "apt:openssl");

    let before = BTreeMap::from([
        ("apt:a".into(), "1.0".into()),
        ("apt:same".into(), "2.0".into()),
    ]);
    let after = BTreeMap::from([
        ("apt:a".into(), "1.2".into()),
        ("apt:same".into(), "2.0".into()),
        ("apt:new".into(), "0.1".into()),
    ]);
    let diffs = diff_package_versions(&before, &after);
    assert_eq!(diffs.len(), 2);
    assert_eq!(diffs[0].name, "a");
    assert_eq!(diffs[1].name, "new");
}

#[test]
fn updates_history_rotation_corrupt_tolerance_and_cap() {
    let dir = tempdir().unwrap();
    let hpath = dir.path().join("updates-history.jsonl");
    let store = UpdatesHistoryStore::new(hpath.clone()).with_limits(512, 3);

    for i in 1..=6 {
        let rec = UpdateRunRecord {
            started_ts: (i * 100) as f64,
            finished_ts: (i * 100 + 5) as f64,
            trigger: "manual".into(),
            reboot_required: false,
            items: vec![UpdateRunItem {
                id: format!("apt:pkg{i}"),
                source: if i % 2 == 0 {
                    "snap".into()
                } else {
                    "apt".into()
                },
                name: format!("pkg{i}"),
                old_version: Some("1.0".into()),
                new_version: Some(format!("1.{i}")),
                status: "installed".into(),
                error: None,
                ..Default::default()
            }],
            diffs: Vec::new(),
        };
        store.append(&rec).unwrap();
    }
    fs::OpenOptions::new().append(true).open(&hpath).unwrap();
    let mut corrupt = fs::read_to_string(&hpath).unwrap();
    corrupt.push_str("{torn json line\n");
    fs::write(&hpath, corrupt).unwrap();

    let rotated = dir.path().join("updates-history.jsonl.1");
    assert!(
        rotated.exists(),
        "expected >512B history log to rotate to .1"
    );
    let recent = store.read(None, None);
    assert_eq!(recent.len(), 3);
    assert_eq!(recent[0].finished_ts, 605.0);

    let apt_only = store.read(Some("apt"), Some(200.0));
    assert!(apt_only
        .iter()
        .all(|r| r.items.iter().all(|i| i.source == "apt") && r.finished_ts >= 200.0));
}

#[tokio::test]
async fn fake_updates_runner_apply_failures_and_advisory_extraction() {
    let runner = FakeUpdatesRunner::default();
    let rep = runner.check(std::path::Path::new("/")).await.unwrap();
    assert_eq!(rep.update_count(), 3);

    let openssl = rep.items()[0].clone();
    let cl = runner.fetch_changelog(&openssl).await.unwrap();
    assert!(cl.advisories.iter().any(|a| a.id == "CVE-2025-12345"));
    assert!(cl.advisories.iter().any(|a| a.id == "USN-9999-1"));

    runner
        .fail_ids
        .lock()
        .unwrap()
        .insert("apt:mesa-vulkan-drivers:amd64".into());
    let run = runner
        .apply(&rep, &ApplySelection::default())
        .await
        .unwrap();
    assert_eq!(
        run.items
            .iter()
            .find(|i| i.id == "apt:openssl:amd64")
            .unwrap()
            .status,
        "installed"
    );
    assert_eq!(
        run.items
            .iter()
            .find(|i| i.id == "apt:mesa-vulkan-drivers:amd64")
            .unwrap()
            .status,
        "failed"
    );
    assert!(run.diffs.iter().any(|d| d.id == "apt:openssl:amd64"));
}

#[tokio::test]
async fn dbus_fan_curves_platform_attrs_sysfs_battery_and_async_helper() {
    let dbus = MockDbusTransport::default();
    let curves = dbus.get_fan_curves(Profile::Balanced).await.unwrap();
    assert_eq!(curves.len(), 2);
    let modified = FanCurve::from_lists(
        "cpu",
        &[30, 40, 50, 60, 70, 80, 90, 95],
        &[30, 50, 80, 120, 160, 200, 240, 255],
        true,
    )
    .unwrap();
    dbus.set_fan_curve(Profile::Balanced, &modified)
        .await
        .unwrap();
    let reloaded = dbus.get_fan_curves(Profile::Balanced).await.unwrap();
    assert_eq!(reloaded[0].points[0].pwm, 30);
    dbus.reset_fan_curves(Profile::Balanced).await.unwrap();
    assert_eq!(
        dbus.get_fan_curves(Profile::Balanced).await.unwrap()[0].points[0].pwm,
        20
    );

    assert_eq!(dbus.get_platform_attr("panel_overdrive").await.unwrap(), 1);
    dbus.set_platform_attr("panel_overdrive", 0).await.unwrap();
    assert_eq!(dbus.get_platform_attr("panel_overdrive").await.unwrap(), 0);
    dbus.one_shot_full_charge().await.unwrap();
    assert_eq!(*dbus.one_shot_count.lock().unwrap(), 1);

    let dir = tempdir().unwrap();
    let bat = dir.path().join("sys/class/power_supply/BAT1");
    fs::create_dir_all(&bat).unwrap();
    fs::write(bat.join("type"), "Battery\n").unwrap();
    fs::write(bat.join("capacity"), "72\n").unwrap();
    fs::write(bat.join("status"), "Discharging\n").unwrap();
    fs::write(bat.join("energy_full"), "81000000\n").unwrap();
    fs::write(bat.join("energy_full_design"), "90000000\n").unwrap();
    fs::write(bat.join("cycle_count"), "42\n").unwrap();
    fs::write(bat.join("voltage_now"), "15400000\n").unwrap();
    fs::write(bat.join("power_now"), "14500000\n").unwrap();
    fs::write(bat.join("charge_control_end_threshold"), "80\n").unwrap();

    let sysfs = SysfsBackend::with_root(dir.path());
    let summary = sysfs.read_battery_health_summary();
    assert_eq!(summary.capacity_pct, Some(72));
    assert_eq!(summary.health_pct, Some(90.0));
    assert_eq!(summary.wear_pct, Some(10.0));
    assert_eq!(summary.cycle_count, Some(42));
    assert_eq!(summary.charge_limit, Some(80));
    assert!((summary.voltage_v.unwrap() - 15.4).abs() < 1e-6);

    // Async helper validation + fake helper execution
    assert!(write_via_helper_async(&[], None, false).await.is_err());
    assert!(
        write_via_helper_async(&[("/etc/passwd".into(), "x".into())], None, false)
            .await
            .is_err()
    );

    let log = dir.path().join("helper.args");
    let script = dir.path().join("fake-helper.sh");
    fs::write(
        &script,
        format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n", log.display()),
    )
    .unwrap();
    let mut perm = fs::metadata(&script).unwrap().permissions();
    perm.set_mode(0o755);
    fs::set_permissions(&script, perm).unwrap();

    write_via_helper_async(
        &[
            (
                "/sys/class/power_supply/BAT1/charge_control_end_threshold".into(),
                "80".into(),
            ),
            (
                "/sys/firmware/acpi/platform_profile".into(),
                "balanced".into(),
            ),
        ],
        Some(&script),
        false,
    )
    .await
    .unwrap();
    let recorded = fs::read_to_string(&log).unwrap();
    assert!(recorded.starts_with("write-batch\n"));

    // NvmlSession starts closed and remains closed cleanly after shutdown_if_open
    let session = NvmlSession::with_lib_name("libnonexistent-nvml-test.so");
    assert!(!session.is_open());
    session.shutdown_if_open();
    assert!(!session.is_open());
}

proptest! {
    #[test]
    fn prop_diff_package_versions_emits_only_changes(
        a1 in "[0-9]\\.[0-9]",
        a2 in "[0-9]\\.[0-9]",
    ) {
        let before = BTreeMap::from([("apt:pkg".into(), a1.clone())]);
        let after = BTreeMap::from([("apt:pkg".into(), a2.clone())]);
        let diffs = diff_package_versions(&before, &after);
        prop_assert_eq!(diffs.len(), usize::from(a1 != a2));
    }
}

#[test]
fn extract_failed_apt_hosts_parses_unique_lowercase_hosts_in_order() {
    let real_err = "\
E: https://repo.protonvpn.com/debian stable/main amd64 python3-proton-vpn-api-core amd64 6.3.0 is not (yet) available (Could not wait for server fd - select (11: Resource temporarily unavailable) [IP: 104.26.4.35 443])\n\
E: https://repo.protonvpn.com/debian stable/main all proton-vpn-cli all 1.1.3 is not (yet) available\n\
E: http://PPA.Example.ORG:8080/ubuntu/pool/main/f/foo_1.0.deb (404 Not Found)";
    assert_eq!(
        extract_failed_apt_hosts(real_err),
        vec![
            "repo.protonvpn.com".to_string(),
            "ppa.example.org".to_string(),
        ]
    );
    assert!(extract_failed_apt_hosts("PackageKit transaction cancelled by user").is_empty());
}

static RUNNER_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct EnvPathStateGuard {
    old_path: Option<std::ffi::OsString>,
    old_state: Option<std::ffi::OsString>,
}

impl EnvPathStateGuard {
    fn set(bin_dir: &std::path::Path, state_dir: &std::path::Path) -> Self {
        let old_path = std::env::var_os("PATH");
        let old_state = std::env::var_os("ASUSIUS_STATE_DIR");
        let joined = match &old_path {
            Some(p) => format!("{}:{}", bin_dir.display(), p.to_string_lossy()),
            None => bin_dir.display().to_string(),
        };
        std::env::set_var("PATH", joined);
        std::env::set_var("ASUSIUS_STATE_DIR", state_dir);
        Self {
            old_path,
            old_state,
        }
    }
}

impl Drop for EnvPathStateGuard {
    fn drop(&mut self) {
        match &self.old_path {
            Some(v) => std::env::set_var("PATH", v),
            None => std::env::remove_var("PATH"),
        }
        match &self.old_state {
            Some(v) => std::env::set_var("ASUSIUS_STATE_DIR", v),
            None => std::env::remove_var("ASUSIUS_STATE_DIR"),
        }
    }
}

fn write_stub_exe(dir: &std::path::Path, name: &str, body: &str) {
    let p = dir.join(name);
    fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    let mut perm = fs::metadata(&p).unwrap().permissions();
    perm.set_mode(0o755);
    fs::set_permissions(&p, perm).unwrap();
}

#[test]
fn b1_parse_fwupd_json_rejects_missing_blank_and_duplicate_device_ids() {
    let json = r#"{
      "Devices": [
        { "Name": "Missing Id", "Version": "1.0", "Releases": [{ "Version": "1.1" }] },
        { "DeviceId": "   ", "Name": "Blank Id", "Version": "1.0", "Releases": [{ "Version": "1.1" }] },
        { "DeviceId": "dup-1", "Name": "Dup A", "Version": "1.0", "Releases": [{ "Version": "1.1" }] },
        { "DeviceId": "dup-1", "Name": "Dup B", "Version": "1.0", "Releases": [{ "Version": "1.1" }] },
        { "DeviceId": "ok-1", "Name": "System Firmware", "Version": "306", "Releases": [{ "Version": "308" }] }
      ]
    }"#;
    let items = parse_fwupd_json(json).unwrap();
    assert_eq!(items.len(), 5);
    for bad in &items[..4] {
        assert_eq!(bad.apply_method, "fwupd-invalid");
        assert_eq!(
            bad.extra.get("blocked_reason").and_then(|v| v.as_str()),
            Some("Refresh to identify this device.")
        );
    }
    assert_eq!(items[4].id, "fwupd:ok-1");
    assert_eq!(items[4].apply_method, "fwupd");
}

#[tokio::test]
async fn b1_fwupd_launch_blocks_invalid_stale_ids_and_unknown_power_with_zero_spawns() {
    let _lock = RUNNER_ENV_LOCK.lock().await;
    let td = tempdir().unwrap();
    let bin_dir = td.path().join("bin");
    let st_dir = td.path().join("state");
    let sys_dir = td.path().join("sys");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&st_dir).unwrap();
    fs::create_dir_all(sys_dir.join("sys/class/power_supply/AC0")).unwrap();
    fs::create_dir_all(sys_dir.join("sys/class/power_supply/BAT0")).unwrap();
    fs::write(sys_dir.join("sys/class/power_supply/AC0/online"), "1\n").unwrap();
    fs::write(sys_dir.join("sys/class/power_supply/BAT0/capacity"), "80\n").unwrap();
    fs::write(
        sys_dir.join("sys/class/power_supply/BAT0/status"),
        "Charging\n",
    )
    .unwrap();

    let inv_log = td.path().join("fwupd.log");
    write_stub_exe(
        &bin_dir,
        "fwupdmgr",
        &format!("printf '%s\\n' \"$*\" >> \"{}\"\nexit 0", inv_log.display()),
    );
    let _env = EnvPathStateGuard::set(&bin_dir, &st_dir);

    let mut invalid_missing = mk_item("fwupd:", "fwupd", None, false, false);
    invalid_missing.apply_method = "fwupd".into();
    let mut stale_id = mk_item("fwupd:stale-1", "fwupd", None, false, false);
    stale_id.apply_method = "fwupd".into();
    stale_id
        .extra
        .insert("device_id".into(), serde_json::json!("other-1"));
    let mut dup_a = mk_item("fwupd:dup", "fwupd", None, false, false);
    dup_a.apply_method = "fwupd".into();
    dup_a
        .extra
        .insert("device_id".into(), serde_json::json!("dup"));
    let dup_b = dup_a.clone();
    let mut valid = mk_item("fwupd:bios-1", "fwupd", None, false, false);
    valid.apply_method = "fwupd".into();
    valid
        .extra
        .insert("device_id".into(), serde_json::json!("bios-1"));

    let bad_report = UpdatesReport {
        checked_ts: 10.0,
        sources: vec![SourceResult {
            source: "fwupd".into(),
            available: true,
            reason: String::new(),
            error: String::new(),
            items: vec![
                invalid_missing.clone(),
                stale_id.clone(),
                dup_a.clone(),
                dup_b,
            ],
            info: BTreeMap::new(),
            duration_s: 0.0,
        }],
        reboot_required: false,
        reboot_reasons: Vec::new(),
        preflight: Vec::new(),
        fake: true,
        ..Default::default()
    };
    assert!(validate_fwupd_launch_target(&dup_a, &bad_report).is_err());

    let runner = SystemUpdatesRunner::default().with_sysfs(SysfsBackend::with_root(&sys_dir));
    let rec_bad = runner
        .apply(&bad_report, &ApplySelection::default())
        .await
        .unwrap();
    assert!(!inv_log.exists(), "fwupdmgr must not spawn on invalid IDs");
    assert!(rec_bad.items.iter().all(|it| {
        it.status == "failed"
            && it
                .error
                .as_deref()
                .is_some_and(|e| e.contains("Refresh to identify this device."))
    }));

    // Unknown power telemetry -> 0 spawns + "Waiting for power information"
    let empty_sys = td.path().join("empty_sys");
    fs::create_dir_all(&empty_sys).unwrap();
    let runner_unknown_pwr =
        SystemUpdatesRunner::default().with_sysfs(SysfsBackend::with_root(&empty_sys));
    let valid_report = UpdatesReport {
        checked_ts: 10.0,
        sources: vec![SourceResult {
            source: "fwupd".into(),
            available: true,
            reason: String::new(),
            error: String::new(),
            items: vec![valid],
            info: BTreeMap::new(),
            duration_s: 0.0,
        }],
        reboot_required: false,
        reboot_reasons: Vec::new(),
        preflight: Vec::new(),
        fake: true,
        ..Default::default()
    };
    let rec_pwr = runner_unknown_pwr
        .apply(&valid_report, &ApplySelection::default())
        .await
        .unwrap();
    assert!(
        !inv_log.exists(),
        "fwupdmgr must not spawn when AC is unknown"
    );
    assert_eq!(rec_pwr.items[0].status, "failed");
    assert!(rec_pwr.items[0]
        .error
        .as_deref()
        .is_some_and(|e| e.contains("Waiting for power information")));

    // Valid ID + AC=1 + Battery=80% -> launches with exact device ID argument.
    let rec_ok = runner
        .apply(&valid_report, &ApplySelection::default())
        .await
        .unwrap();
    let logged = fs::read_to_string(&inv_log).unwrap();
    assert!(logged.contains("update -y --no-reboot-check bios-1"));
    assert_ne!(rec_ok.items[0].status, "failed");
}

#[tokio::test]
async fn b2_cancel_stops_at_dispatch_boundaries_and_lets_committed_fwupd_finish() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let _lock = RUNNER_ENV_LOCK.lock().await;
    let td = tempdir().unwrap();
    let bin_dir = td.path().join("bin");
    let st_dir = td.path().join("state");
    let sys_dir = td.path().join("sys");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&st_dir).unwrap();
    fs::create_dir_all(sys_dir.join("sys/class/power_supply/AC0")).unwrap();
    fs::create_dir_all(sys_dir.join("sys/class/power_supply/BAT0")).unwrap();
    fs::write(sys_dir.join("sys/class/power_supply/AC0/online"), "1\n").unwrap();
    fs::write(sys_dir.join("sys/class/power_supply/BAT0/capacity"), "85\n").unwrap();
    fs::write(
        sys_dir.join("sys/class/power_supply/BAT0/status"),
        "Charging\n",
    )
    .unwrap();

    let call_log = td.path().join("calls.log");
    write_stub_exe(
        &bin_dir,
        "flatpak",
        &format!(
            "if [ \"$1\" = \"list\" ]; then exit 0; fi\n\
             printf 'flatpak:%s\\n' \"$*\" >> \"{}\"\n\
             echo 'Updating app...'\n\
             sleep 0.25",
            call_log.display()
        ),
    );
    write_stub_exe(
        &bin_dir,
        "fwupdmgr",
        &format!(
            "printf 'fwupdmgr:%s\\n' \"$*\" >> \"{}\"\n\
             trap 'printf \"SIGTERM\\n\" >> \"{}\"; exit 143' TERM\n\
             echo 'Writing firmware...'\n\
             sleep 0.25\n\
             printf 'fwupdmgr-done:%s\\n' \"$4\" >> \"{}\"\n\
             exit 0",
            call_log.display(),
            call_log.display(),
            call_log.display()
        ),
    );
    let _env = EnvPathStateGuard::set(&bin_dir, &st_dir);

    let mut fp = mk_item(
        "flatpak:user:org.example.App/x86_64/stable",
        "flatpak",
        None,
        false,
        false,
    );
    fp.apply_method = "flatpak-user".into();
    fp.extra.insert(
        "ref".into(),
        serde_json::json!("org.example.App/x86_64/stable"),
    );

    let mut fw1 = mk_item("fwupd:dev-1", "fwupd", None, false, false);
    fw1.name = "Firmware One".into();
    fw1.apply_method = "fwupd".into();
    fw1.extra
        .insert("device_id".into(), serde_json::json!("dev-1"));

    let mut fw2 = mk_item("fwupd:dev-2", "fwupd", None, false, false);
    fw2.name = "Firmware Two".into();
    fw2.apply_method = "fwupd".into();
    fw2.extra
        .insert("device_id".into(), serde_json::json!("dev-2"));

    let runner = SystemUpdatesRunner::default().with_sysfs(SysfsBackend::with_root(&sys_dir));
    let report = UpdatesReport {
        checked_ts: 10.0,
        sources: vec![
            SourceResult {
                source: "flatpak".into(),
                available: true,
                reason: String::new(),
                error: String::new(),
                items: vec![fp.clone()],
                info: BTreeMap::new(),
                duration_s: 0.0,
            },
            SourceResult {
                source: "fwupd".into(),
                available: true,
                reason: String::new(),
                error: String::new(),
                items: vec![fw1.clone(), fw2.clone()],
                info: BTreeMap::new(),
                duration_s: 0.0,
            },
        ],
        reboot_required: false,
        reboot_reasons: Vec::new(),
        preflight: Vec::new(),
        fake: true,
        ..Default::default()
    };

    // 1) Pre-set cancel -> zero stubs launched, all items marked skipped.
    let pre_cancel = AtomicBool::new(true);
    let r1 = runner
        .apply_with_progress(
            &report,
            &ApplySelection::default(),
            Some(&pre_cancel),
            |_| {},
        )
        .await
        .unwrap();
    assert!(!call_log.exists());
    assert!(r1
        .items
        .iter()
        .all(|i| i.status == "skipped" && i.error.is_none()));

    // 2) Cancel during Flatpak first progress line -> fwupdmgr is never launched or staged.
    let mid_cancel = Arc::new(AtomicBool::new(false));
    let mid_cancel_cb = Arc::clone(&mid_cancel);
    let mut saw_fw_stage = false;
    let r2 = runner
        .apply_with_progress(
            &report,
            &ApplySelection::default(),
            Some(&mid_cancel),
            |p| {
                if p.source == "flatpak" && p.line.contains("Updating app") {
                    mid_cancel_cb.store(true, Ordering::SeqCst);
                }
                if p.stage.contains("Installing firmware") {
                    saw_fw_stage = true;
                }
            },
        )
        .await
        .unwrap();
    assert!(!saw_fw_stage);
    let log2 = fs::read_to_string(&call_log).unwrap();
    assert!(
        !log2.contains("fwupdmgr:"),
        "fwupdmgr ran after cancel: {log2}"
    );
    assert_eq!(r2.items[0].status, "failed");
    assert_eq!(r2.items[1].status, "skipped");
    assert_eq!(r2.items[2].status, "skipped");
    fs::remove_file(&call_log).unwrap();

    // 3) Two firmware devices: cancel during device 1 -> device 1 finishes cleanly (not SIGTERM),
    //    device 2 is never started and marked skipped.
    let fw_only_report = UpdatesReport {
        checked_ts: 10.0,
        sources: vec![SourceResult {
            source: "fwupd".into(),
            available: true,
            reason: String::new(),
            error: String::new(),
            items: vec![fw1, fw2],
            info: BTreeMap::new(),
            duration_s: 0.0,
        }],
        reboot_required: false,
        reboot_reasons: Vec::new(),
        preflight: Vec::new(),
        fake: true,
        ..Default::default()
    };
    let fw_cancel = Arc::new(AtomicBool::new(false));
    let fw_cancel_cb = Arc::clone(&fw_cancel);
    let r3 = runner
        .apply_with_progress(
            &fw_only_report,
            &ApplySelection::default(),
            Some(&fw_cancel),
            |p| {
                if p.source == "fwupd" && p.line.contains("Writing firmware") {
                    fw_cancel_cb.store(true, Ordering::SeqCst);
                }
            },
        )
        .await
        .unwrap();
    let log3 = fs::read_to_string(&call_log).unwrap();
    assert!(
        !log3.contains("SIGTERM"),
        "committed fwupd should not be killed: {log3}"
    );
    assert!(
        log3.contains("fwupdmgr-done:dev-1"),
        "dev-1 should finish: {log3}"
    );
    assert!(!log3.contains("dev-2"), "dev-2 should never start: {log3}");
    assert_ne!(r3.items[0].status, "failed");
    assert_ne!(r3.items[0].status, "skipped");
    assert_eq!(r3.items[1].status, "skipped");
}

#[tokio::test]
async fn b3_separates_requested_reported_and_observed_versions_honestly() {
    use std::os::unix::fs::PermissionsExt;

    let _guard = RUNNER_ENV_LOCK.lock().await;
    let td = tempdir().unwrap();
    let bin_dir = td.path().join("bin");
    let st_dir = td.path().join("state");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&st_dir).unwrap();

    // Stub flatpak returns 0 on update, and reports controlled installed versions via 5-column TSV.
    let flatpak_stub = bin_dir.join("flatpak");
    fs::write(
        &flatpak_stub,
        r#"#!/bin/sh
set -eu
if [ "${1:-}" = "update" ]; then
  echo "Updating apps"
  exit 0
fi
if [ "${1:-}" = "list" ]; then
  printf "org.example.Same\t1.0\tstable\tx86_64\tuser\n"
  printf "org.example.Expected\t2.0\tstable\tx86_64\tuser\n"
  printf "org.example.Unexpected\t1.9\tstable\tx86_64\tuser\n"
  exit 0
fi
exit 1
"#,
    )
    .unwrap();
    fs::set_permissions(&flatpak_stub, fs::Permissions::from_mode(0o755)).unwrap();

    let _env = EnvPathStateGuard::set(&bin_dir, &st_dir);

    let mk_fp = |app_id: &str, cur: &str, avail: &str, reboot: bool| {
        let fp_ref = format!("{app_id}/x86_64/stable");
        let mut extra = BTreeMap::new();
        extra.insert("ref".into(), serde_json::json!(fp_ref));
        UpdateItem {
            id: format!("flatpak:user:{fp_ref}"),
            source: "flatpak".into(),
            name: app_id.into(),
            current: Some(cur.into()),
            available: Some(avail.into()),
            size: None,
            security: false,
            description: String::new(),
            needs_reboot: reboot,
            apply_method: "flatpak-user".into(),
            kind: "app".into(),
            extra,
        }
    };

    let report = UpdatesReport {
        checked_ts: 100.0,
        sources: vec![SourceResult {
            source: "flatpak".into(),
            available: true,
            reason: String::new(),
            error: String::new(),
            items: vec![
                mk_fp("org.example.Same", "1.0", "2.0", false),
                mk_fp("org.example.Expected", "1.0", "2.0", false),
                mk_fp("org.example.Unexpected", "1.0", "2.0", false),
                mk_fp("org.example.Missing", "1.0", "2.0", false),
                mk_fp("org.example.Reboot", "1.0", "2.0", true),
            ],
            info: BTreeMap::new(),
            duration_s: 0.0,
        }],
        reboot_required: false,
        reboot_reasons: Vec::new(),
        preflight: Vec::new(),
        fake: false,
        ..Default::default()
    };

    let runner = SystemUpdatesRunner::default();
    let rec = runner
        .apply_with_progress(&report, &ApplySelection::default(), None, |_| {})
        .await
        .unwrap();
    let by_name = |n: &str| rec.items.iter().find(|i| i.name == n).unwrap().clone();

    let same = by_name("org.example.Same");
    assert_eq!(same.status, "pending");
    assert_eq!(same.observed_version.as_deref(), Some("1.0"));

    let expected = by_name("org.example.Expected");
    assert_eq!(expected.status, "installed");
    assert_eq!(expected.requested_version.as_deref(), Some("2.0"));
    assert_eq!(expected.observed_version.as_deref(), Some("2.0"));

    let unexpected = by_name("org.example.Unexpected");
    assert_eq!(unexpected.status, "installed");
    assert_eq!(unexpected.requested_version.as_deref(), Some("2.0"));
    assert_eq!(unexpected.observed_version.as_deref(), Some("1.9"));

    let missing = by_name("org.example.Missing");
    assert_eq!(missing.status, "unverified");
    assert_eq!(missing.new_version, None);
    assert_eq!(missing.observed_version, None);
    assert_eq!(missing.requested_version.as_deref(), Some("2.0"));

    let reboot = by_name("org.example.Reboot");
    assert_eq!(reboot.status, "restart");
}

#[tokio::test]
async fn b4_drains_large_stderr_without_stalling_and_times_out_silent_child() {
    use asusius_sys::updates_runner::{stream_command_progress_with_timeout, CancelPolicy};
    use tokio::process::Command;

    // 1) Child emits one stdout line, closes stdout, and writes 512 KiB to stderr (no newlines!).
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        "echo 'Downloading metadata'; exec 1>&-; head -c 524288 /dev/zero | tr '\\0' 'E' >&2",
    ]);
    let mut stages = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        stream_command_progress_with_timeout(
            cmd,
            "flatpak",
            None,
            CancelPolicy::TerminateChild,
            std::time::Duration::from_secs(5),
            &mut |p| stages.push(p.line),
        ),
    )
    .await
    .expect("must not deadlock on full stderr pipe")
    .expect("stderr storm child exited 0");
    assert!(stages.iter().any(|l| l.contains("Downloading metadata")));

    // 2) Silent hanging child exceeds short deadline, reports last confirmed stage, and exits.
    let mut hang_cmd = Command::new("/bin/sh");
    hang_cmd.args(["-c", "echo 'Applying payload'; exec 1>&-; sleep 10"]);
    let err = stream_command_progress_with_timeout(
        hang_cmd,
        "flatpak",
        None,
        CancelPolicy::TerminateChild,
        std::time::Duration::from_millis(250),
        &mut |_| {},
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("Applying payload"),
        "timeout error should preserve last confirmed stage: {err}"
    );
}

#[tokio::test]
async fn b5_excluded_unreachable_hosts_and_metadata_refresh_tracking() {
    use asusius_sys::updates_runner::excluded_unreachable_hosts;

    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    fs::create_dir_all(&sys_dir).unwrap();
    let runner = SystemUpdatesRunner::default();
    let cached_rep = runner
        .check_with_options(&sys_dir, false, true)
        .await
        .unwrap();
    assert!(!cached_rep.metadata_refreshed);
    assert!(cached_rep
        .metadata_refresh_note
        .as_deref()
        .is_some_and(|n| n.contains("cached")));

    let mut reach_item = mk_item("apt:ok-pkg:amd64", "apt", Some("1.0"), false, false);
    reach_item.extra.insert(
        "origin".into(),
        serde_json::json!("https://archive.ubuntu.com/ubuntu"),
    );
    let mut unreach_item = mk_item("apt:bad-pkg:amd64", "apt", Some("1.0"), false, false);
    unreach_item.extra.insert(
        "origin".into(),
        serde_json::json!("https://offline.mirror.test/deb"),
    );

    let report = UpdatesReport {
        checked_ts: 200.0,
        sources: vec![SourceResult {
            source: "apt".into(),
            available: true,
            reason: String::new(),
            error: String::new(),
            items: vec![reach_item, unreach_item],
            info: BTreeMap::new(),
            duration_s: 0.1,
        }],
        preflight: vec![
            RepoProbeResult {
                origin_url: "https://archive.ubuntu.com/ubuntu".into(),
                host: "archive.ubuntu.com".into(),
                reachable: true,
                status_code: Some(200),
                latency_ms: 20,
                error: None,
                skipped: false,
            },
            RepoProbeResult {
                origin_url: "https://offline.mirror.test/deb".into(),
                host: "offline.mirror.test".into(),
                reachable: false,
                status_code: None,
                latency_ms: 3000,
                error: Some("connection timed out".into()),
                skipped: false,
            },
        ],
        metadata_refreshed: true,
        metadata_refresh_note: Some("queried configured sources".into()),
        ..Default::default()
    };

    assert_eq!(
        excluded_unreachable_hosts(&report),
        vec!["offline.mirror.test".to_string()]
    );
    let kept = filter_selected_items(
        &report,
        &ApplySelection {
            skip_unreachable_repos: true,
            ..Default::default()
        },
    );
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].id, "apt:ok-pkg:amd64");
}

#[test]
fn apt_policy_origins_and_phased_inst_selectability_work_on_real_outputs() {
    use asusius_sys::updates_runner::{
        annotate_apt_items_from_policy, excluded_unreachable_hosts, item_unreachable_host,
        parse_apt_policy_origins, parse_apt_sim_output,
    };

    let sim_text = "\
The following packages have been kept back:
  libnvidia-cfg1-580
The following packages will be upgraded:
  chatgpt dirmngr gaze
3 upgraded, 0 newly installed, 0 to remove and 1 not upgraded.
Inst dirmngr [2.4.4-2ubuntu17.6] (2.4.4-2ubuntu17.7 Ubuntu:24.04/noble-updates [amd64])
Inst chatgpt [26.1209.22210] (26.1209.41427 stable [amd64])
Inst gaze [0.6.1-1~ubuntu24.04] (0.6.2-1~ubuntu24.04 Gundu Labs:noble [amd64])
";
    let policy_text = "\
dirmngr:
  Installed: 2.4.4-2ubuntu17.6
  Candidate: 2.4.4-2ubuntu17.7
  Version table:
     2.4.4-2ubuntu17.7 500 (phased 90%)
        500 https://nl.mirrors.clouvider.net/ubuntu noble-updates/main amd64 Packages
 *** 2.4.4-2ubuntu17.6 500
        500 https://nl.mirrors.clouvider.net/ubuntu noble-security/main amd64 Packages
        100 /var/lib/dpkg/status
chatgpt:
  Installed: 26.1209.22210
  Candidate: 26.1209.41427
  Version table:
     26.1209.41427 500
        500 https://persistent.oaistatic.com/codex-app-prod/linux/deb stable/main amd64 Packages
 *** 26.1209.22210 100
        100 /var/lib/dpkg/status
gaze:
  Installed: 0.6.1-1~ubuntu24.04
  Candidate: 0.6.2-1~ubuntu24.04
  Version table:
     0.6.2-1~ubuntu24.04 500
        500 https://packages.gundulabs.com/deb noble/main amd64 Packages
 *** 0.6.1-1~ubuntu24.04 100
        100 /var/lib/dpkg/status
";

    let origins = parse_apt_policy_origins(policy_text);
    assert_eq!(
        origins.get("dirmngr").cloned(),
        Some((
            "https://nl.mirrors.clouvider.net/ubuntu".into(),
            "nl.mirrors.clouvider.net".into()
        ))
    );
    assert_eq!(
        origins.get("chatgpt").cloned(),
        Some((
            "https://persistent.oaistatic.com/codex-app-prod/linux/deb".into(),
            "persistent.oaistatic.com".into()
        ))
    );
    assert_eq!(
        origins.get("gaze").cloned(),
        Some((
            "https://packages.gundulabs.com/deb".into(),
            "packages.gundulabs.com".into()
        ))
    );

    let holds = BTreeSet::new();
    let safe_names = BTreeSet::from(["chatgpt".into(), "dirmngr".into(), "gaze".into()]);
    let mut items = parse_apt_sim_output(sim_text, &holds, Some(&safe_names));
    annotate_apt_items_from_policy(&mut items, policy_text);

    // Non-held Inst item emitted by apt-get must NOT be blocked by phased < 100%.
    let dirmngr = items.iter().find(|i| i.name == "dirmngr").unwrap();
    assert!(!item_is_waiting(dirmngr));
    assert!(!dirmngr.extra.contains_key("blocker"));
    assert_eq!(
        dirmngr.extra.get("repo_host").and_then(|v| v.as_str()),
        Some("nl.mirrors.clouvider.net")
    );

    // Ensure "stable" origin tag on chatgpt never falsely matches tailscale's "/stable/ubuntu" path.
    let report = UpdatesReport {
        checked_ts: 300.0,
        sources: vec![SourceResult {
            source: "apt".into(),
            available: true,
            reason: String::new(),
            error: String::new(),
            items,
            info: BTreeMap::new(),
            duration_s: 0.1,
        }],
        preflight: vec![
            RepoProbeResult {
                origin_url: "https://persistent.oaistatic.com/codex-app-prod/linux/deb".into(),
                host: "persistent.oaistatic.com".into(),
                reachable: true,
                status_code: Some(404),
                latency_ms: 100,
                error: None,
                skipped: false,
            },
            RepoProbeResult {
                origin_url: "https://packages.gundulabs.com/deb".into(),
                host: "packages.gundulabs.com".into(),
                reachable: false,
                status_code: None,
                latency_ms: 5000,
                error: Some("Timed out after 5s".into()),
                skipped: false,
            },
            RepoProbeResult {
                origin_url: "https://pkgs.tailscale.com/stable/ubuntu".into(),
                host: "pkgs.tailscale.com".into(),
                reachable: false,
                status_code: None,
                latency_ms: 5000,
                error: Some("Timed out after 5s".into()),
                skipped: false,
            },
        ],
        ..Default::default()
    };

    assert_eq!(
        excluded_unreachable_hosts(&report),
        vec!["packages.gundulabs.com".to_string()]
    );
    let chatgpt = report
        .items()
        .into_iter()
        .find(|i| i.name == "chatgpt")
        .unwrap();
    assert_eq!(item_unreachable_host(&report, chatgpt), None);
    let gaze = report
        .items()
        .into_iter()
        .find(|i| i.name == "gaze")
        .unwrap();
    assert_eq!(
        item_unreachable_host(&report, gaze),
        Some("packages.gundulabs.com")
    );

    let kept = filter_selected_items(
        &report,
        &ApplySelection {
            skip_unreachable_repos: true,
            ..Default::default()
        },
    );
    assert_eq!(
        kept.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
        vec!["chatgpt", "dirmngr"]
    );
}

#[test]
fn latest_apt_lists_mtime_prefers_newest_list_file_and_ignores_special_entries() {
    use std::time::{Duration, UNIX_EPOCH};

    use asusius_sys::updates_runner::latest_apt_lists_mtime;

    let td = tempdir().unwrap();
    let root = td.path();
    fs::create_dir_all(root.join("var/cache/apt")).unwrap();
    fs::create_dir_all(root.join("var/lib/apt/periodic")).unwrap();
    fs::create_dir_all(root.join("var/lib/apt/lists/partial")).unwrap();
    fs::create_dir_all(root.join("var/lib/apt/lists/auxfiles")).unwrap();

    let set_ts = |rel: &str, secs: u64| {
        let p = root.join(rel);
        let f = fs::File::create(&p).unwrap();
        f.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    };

    set_ts("var/cache/apt/pkgcache.bin", 1_000_000);
    set_ts("var/lib/apt/periodic/update-success-stamp", 1_100_000);
    let pkg_ts = 1_500_000u64;
    set_ts(
        "var/lib/apt/lists/downloads.claude.ai_claude-desktop_apt_stable_dists_stable_main_binary-amd64_Packages",
        pkg_ts,
    );
    // Special lock/partial/auxfiles entries must never count as refreshed repo metadata.
    set_ts("var/lib/apt/lists/lock", 2_000_000);
    set_ts("var/lib/apt/lists/partial/tmp", 2_100_000);
    set_ts("var/lib/apt/lists/auxfiles/extra", 2_200_000);

    let got = latest_apt_lists_mtime(root).expect("mtime should exist");
    assert!(
        (got - pkg_ts as f64).abs() < 1.0,
        "expected Packages mtime {pkg_ts}, got {got}"
    );
}

#[test]
fn pk_refresh_timeout_bounds_unreachable_repo_wait() {
    use std::time::Duration;

    use asusius_sys::updates_runner::pk_refresh_timeout;

    assert_eq!(pk_refresh_timeout(&[]), Duration::from_secs(45));

    let all_ok = vec![RepoProbeResult {
        origin_url: "https://downloads.claude.ai/claude-desktop/apt/stable".into(),
        host: "downloads.claude.ai".into(),
        reachable: true,
        status_code: Some(200),
        latency_ms: 120,
        error: None,
        skipped: false,
    }];
    assert_eq!(pk_refresh_timeout(&all_ok), Duration::from_secs(45));

    let mut with_bad = all_ok;
    with_bad.push(RepoProbeResult {
        origin_url: "https://repo.protonvpn.com/debian".into(),
        host: "repo.protonvpn.com".into(),
        reachable: false,
        status_code: None,
        latency_ms: 5000,
        error: Some("Timed out after 5s".into()),
        skipped: false,
    });
    assert_eq!(pk_refresh_timeout(&with_bad), Duration::from_secs(20));
}

#[tokio::test]
async fn check_with_sources_and_mode_honors_disabled_system_source() {
    let td = tempdir().unwrap();
    let runner = SystemUpdatesRunner::default();
    let mut sources = BTreeMap::new();
    sources.insert("system".into(), false);
    sources.insert("apt".into(), false);
    sources.insert("snap".into(), false);
    sources.insert("flatpak".into(), false);
    sources.insert("firmware".into(), false);
    let rep = runner
        .check_with_sources_and_mode(td.path(), false, true, false, Some(&sources))
        .await
        .unwrap();
    assert!(rep.sources.is_empty());
}

#[test]
fn multiarch_i386_parsing_show_meta_policy_and_packagekit_matching() {
    use asusius_sys::updates_runner::{
        annotate_apt_items_from_policy, canonical_apt_item_id, classify_packagekit_pkg_ids,
        parse_apt_show_meta, parse_apt_sim_output, split_apt_pkg_arch,
    };

    assert_eq!(
        split_apt_pkg_arch("libc6:i386", Some("i386")),
        ("libc6".into(), "i386".into())
    );
    assert_eq!(
        canonical_apt_item_id("apt:libc6:i386:i386", None),
        "apt:libc6:i386"
    );
    assert_eq!(
        canonical_apt_item_id("apt:libc6:amd64", None),
        "apt:libc6:amd64"
    );

    let sim = "\
The following packages will be upgraded:
  libc6 libc6:i386
2 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst libc6 [2.39-0ubuntu8.13] (2.39-0ubuntu8.14 Ubuntu:24.04/noble-updates [amd64])
Inst libc6:i386 [2.39-0ubuntu8.13] (2.39-0ubuntu8.14 Ubuntu:24.04/noble-updates [i386])
";
    let holds = BTreeSet::new();
    let mut items = parse_apt_sim_output(sim, &holds, None);
    assert_eq!(items.len(), 2);

    let amd = items.iter().find(|i| i.name == "libc6").unwrap();
    assert_eq!(amd.id, "apt:libc6:amd64");
    assert!(amd.needs_reboot);

    let i386 = items.iter().find(|i| i.name == "libc6:i386").unwrap();
    assert_eq!(i386.id, "apt:libc6:i386");
    assert!(i386.needs_reboot);

    let show_txt = "\
Package: libc6
Architecture: amd64
Version: 2.39-0ubuntu8.14
Size: 3260120
Description-en: GNU C Library: Shared libraries (amd64)

Package: libc6
Architecture: i386
Version: 2.39-0ubuntu8.14
Size: 3012216
Description-en: GNU C Library: Shared libraries (i386)
";
    let meta = parse_apt_show_meta(show_txt);
    assert_eq!(
        meta.get(&("libc6".into(), "i386".into(), "2.39-0ubuntu8.14".into()))
            .cloned(),
        Some((
            "GNU C Library: Shared libraries (i386)".into(),
            Some(3012216)
        ))
    );
    assert_eq!(
        meta.get(&("libc6".into(), "amd64".into(), "2.39-0ubuntu8.14".into()))
            .cloned(),
        Some((
            "GNU C Library: Shared libraries (amd64)".into(),
            Some(3260120)
        ))
    );

    let policy = "\
libc6:i386:
  Installed: 2.39-0ubuntu8.13
  Candidate: 2.39-0ubuntu8.14
  Version table:
     2.39-0ubuntu8.14 500
        500 https://nl.mirrors.clouvider.net/ubuntu noble-updates/main i386 Packages
";
    annotate_apt_items_from_policy(&mut items, policy);
    let i386_after = items.iter().find(|i| i.name == "libc6:i386").unwrap();
    assert_eq!(
        i386_after.extra.get("repo_host").and_then(|v| v.as_str()),
        Some("nl.mirrors.clouvider.net")
    );

    let pk_ids = vec![
        "libc6;2.39-0ubuntu8.14;amd64;ubuntu-noble-updates-main".into(),
        "libc6;2.39-0ubuntu8.14;i386;ubuntu-noble-updates-main".into(),
        "other;1.0;amd64;ubuntu-noble-updates-main".into(),
    ];
    let only_i386 = vec![i386_after];
    let (upd, inst) = classify_packagekit_pkg_ids(&pk_ids, &only_i386, &BTreeSet::new());
    assert_eq!(
        upd,
        vec!["libc6;2.39-0ubuntu8.14;i386;ubuntu-noble-updates-main"]
    );
    assert!(inst.is_empty());
}

#[test]
fn dpkg_audit_apt_unconfigured_and_kept_back_waiting_items() {
    use asusius_sys::updates_runner::{
        annotate_apt_items_from_policy, parse_apt_sim_output, parse_apt_unconfigured,
        parse_dpkg_audit,
    };

    let audit_txt = "\
The following packages have been unpacked but not yet configured.
They must be configured using dpkg --configure or the configure
menu option in dselect for them to work:
 linux-headers-generic Generic Linux kernel headers

The following packages are only half configured, probably due to problems
configuring them the first time.  The configuration should be retried using
dpkg --configure <package> or the configure menu option in dselect:
 linux-headers-6.8.0-163-generic Linux kernel headers for version 6.8.0
 linux-image-6.8.0-163-generic Signed kernel image generic
";
    assert_eq!(
        parse_dpkg_audit(audit_txt),
        vec![
            "linux-headers-6.8.0-163-generic",
            "linux-headers-generic",
            "linux-image-6.8.0-163-generic",
        ]
    );

    let sim_txt = "\
The following packages have been kept back:
  libnvidia-cfg1-580 nvidia-driver-580
0 upgraded, 0 newly installed, 0 to remove and 2 not upgraded.
3 not fully installed or removed.
Conf linux-headers-generic (6.8.0-163.163 Ubuntu:24.04/noble-updates [amd64])
Conf linux-image-6.8.0-163-generic (6.8.0-163.163 Ubuntu:24.04/noble-updates [amd64])
";
    assert_eq!(
        parse_apt_unconfigured(sim_txt),
        vec!["linux-headers-generic", "linux-image-6.8.0-163-generic"]
    );

    let holds = BTreeSet::new();
    let mut items = parse_apt_sim_output(sim_txt, &holds, None);
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(item_is_waiting));
    assert!(items.iter().all(|i| i.apply_method == "none"));

    let policy = "\
libnvidia-cfg1-580:
  Installed: 580.178.04-0ubuntu0.24.04.1
  Candidate: 580.196.07-0ubuntu0.24.04.1
  Version table:
     580.196.07-0ubuntu0.24.04.1 500
        500 https://nl.mirrors.clouvider.net/ubuntu noble-updates/restricted amd64 Packages
";
    annotate_apt_items_from_policy(&mut items, policy);
    let nv = items
        .iter()
        .find(|i| i.name == "libnvidia-cfg1-580")
        .unwrap();
    assert_eq!(nv.current.as_deref(), Some("580.178.04-0ubuntu0.24.04.1"));
    assert_eq!(nv.available.as_deref(), Some("580.196.07-0ubuntu0.24.04.1"));

    let rep = UpdatesReport {
        checked_ts: 1.0,
        sources: vec![SourceResult {
            source: "apt".into(),
            available: true,
            reason: String::new(),
            error: String::new(),
            items,
            info: BTreeMap::new(),
            duration_s: 0.1,
        }],
        ..Default::default()
    };
    assert_eq!(rep.update_count(), 0);
    assert!(filter_selected_items(&rep, &ApplySelection::default()).is_empty());
}

#[tokio::test]
async fn apply_with_progress_reconciles_already_installed_apt_without_pk_error() {
    let _lock = RUNNER_ENV_LOCK.lock().await;
    let td = tempdir().unwrap();
    let bin_dir = td.path().join("bin");
    let st_dir = td.path().join("state");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&st_dir).unwrap();

    write_stub_exe(
        &bin_dir,
        "dpkg-query",
        "printf 'libc6:i386\\t2.39-0ubuntu8.14\\n'",
    );
    write_stub_exe(&bin_dir, "dpkg", "exit 0");
    let _env = EnvPathStateGuard::set(&bin_dir, &st_dir);

    let item = UpdateItem {
        id: "apt:libc6:i386:i386".into(), // legacy doubled ID
        source: "apt".into(),
        name: "libc6:i386".into(),
        current: Some("2.39-0ubuntu8.13".into()),
        available: Some("2.39-0ubuntu8.14".into()),
        size: Some(3_012_216),
        security: false,
        description: "GNU C Library".into(),
        needs_reboot: false,
        apply_method: "packagekit".into(),
        kind: "system".into(),
        extra: BTreeMap::from([("arch".into(), serde_json::json!("i386"))]),
    };
    let report = UpdatesReport {
        checked_ts: 10.0,
        sources: vec![SourceResult {
            source: "apt".into(),
            available: true,
            reason: String::new(),
            error: String::new(),
            items: vec![item],
            info: BTreeMap::new(),
            duration_s: 0.0,
        }],
        ..Default::default()
    };
    let rec = SystemUpdatesRunner::default()
        .apply_with_progress(&report, &ApplySelection::default(), None, |_| {})
        .await
        .unwrap();
    assert_eq!(rec.items.len(), 1);
    assert_eq!(rec.items[0].status, "installed");
    assert_eq!(rec.items[0].error, None);
    assert_eq!(
        rec.items[0].observed_version.as_deref(),
        Some("2.39-0ubuntu8.14")
    );
}
