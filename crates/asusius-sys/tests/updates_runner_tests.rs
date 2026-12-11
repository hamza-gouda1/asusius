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
    ApplySelection, FakeUpdatesRunner, UpdateRunItem, UpdateRunRecord, UpdateSource,
    UpdatesHistoryStore, UpdatesReport, UpdatesRunner,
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
