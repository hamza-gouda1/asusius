// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::path::Path;
use std::time::Duration;

use asusius_core::models::{Capability, GpuMode, KbdEffect, Profile};
use asusius_sys::apt_preflight::{
    discover_apt_origins, parse_deb822_sources, parse_legacy_list, probe_origins, ProxyConfig,
};
use asusius_sys::changelog::{
    build_changelog_entry, is_valid_package_name, summarize_changelog_lines,
};
use asusius_sys::culprits::detect_dgpu_culprits_with;
use asusius_sys::dbus::{
    aura_mode_from_dbus, direction_to_name, parse_introspect_nodes, speed_to_name, DbusTransport,
    MockDbusTransport, PPD_UPOWER_BUS, SUPERGFX_BUS,
};
use asusius_sys::disk::{bucket_for_name, reclaimable_tag};
use asusius_sys::nvml::{NvmlProvider, NvmlSnapshot};
use asusius_sys::procs::{app_from_cgroup, parse_io, parse_pid_stat, parse_uid, parse_vmswap};
use asusius_sys::snapd::{parse_refresh_items, snapd_error, SnapdClient};
use asusius_sys::sysfs::SysfsBackend;
use tempfile::tempdir;

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

struct StubPanicNvml;
impl NvmlProvider for StubPanicNvml {
    fn query_active(&self, _: &str) -> Option<NvmlSnapshot> {
        panic!("NVML invoked unexpectedly");
    }
}

macro_rules! d3cold_state_case {
    ($name:ident, $rt:expr, $ps:expr) => {
        #[test]
        fn $name() {
            let dir = tempdir().unwrap();
            let r = dir.path();
            mk(r, "sys/bus/pci/devices/0000:01:00.0/class", "0x030200\n");
            mk(r, "sys/bus/pci/devices/0000:01:00.0/vendor", "0x10de\n");
            mk(r, "sys/bus/pci/devices/0000:01:00.0/device", "0x2dd8\n");
            mk(
                r,
                "sys/bus/pci/devices/0000:01:00.0/power/runtime_status",
                $rt,
            );
            mk(r, "sys/bus/pci/devices/0000:01:00.0/power_state", $ps);
            let sys = SysfsBackend::with_root(r);
            let rep = detect_dgpu_culprits_with(&sys, &StubPanicNvml);
            assert!(rep.present);
            assert!(!rep.dgpu_active);
            assert!(rep.culprits.is_empty());
        }
    };
}

d3cold_state_case!(dgpu_suspended, "suspended\n", "D3cold\n");
d3cold_state_case!(dgpu_suspending, "suspending\n", "D3hot\n");
d3cold_state_case!(dgpu_resuming, "resuming\n", "D0\n");
d3cold_state_case!(dgpu_error, "error\n", "unknown\n");
d3cold_state_case!(dgpu_unknown, "unknown\n", "D3cold\n");

#[test]
fn sysfs_amd_boost_toggle_works() {
    let dir = tempdir().unwrap();
    let r = dir.path();
    mk(r, "sys/devices/system/cpu/cpufreq/boost", "1\n");
    let sys = SysfsBackend::with_root(r);
    assert_eq!(sys.get_turbo_boost(), Some(true));
    sys.set_turbo_boost(false).unwrap();
    assert_eq!(sys.get_turbo_boost(), Some(false));
    sys.set_turbo_boost(true).unwrap();
    assert_eq!(sys.get_turbo_boost(), Some(true));
}

#[test]
fn sysfs_charge_full_fallback_computes_battery_health() {
    let dir = tempdir().unwrap();
    let r = dir.path();
    mk(r, "sys/class/power_supply/BAT1/type", "Battery\n");
    mk(r, "sys/class/power_supply/BAT1/charge_full", "4500000\n");
    mk(
        r,
        "sys/class/power_supply/BAT1/charge_full_design",
        "5000000\n",
    );
    let sys = SysfsBackend::with_root(r);
    let bh = sys.get_battery_health().unwrap();
    assert_eq!(bh.wear_percent().unwrap(), 10.0);
    assert_eq!(bh.health_percent().unwrap(), 90.0);
}

#[test]
fn sysfs_battery_power_computed_from_current_and_voltage_fallback() {
    let dir = tempdir().unwrap();
    let r = dir.path();
    mk(r, "sys/class/power_supply/BAT0/type", "Battery\n");
    mk(r, "sys/class/power_supply/BAT0/status", "Discharging\n");
    mk(r, "sys/class/power_supply/BAT0/capacity", "65\n");
    mk(r, "sys/class/power_supply/BAT0/current_now", "1000000\n"); // 1A
    mk(r, "sys/class/power_supply/BAT0/voltage_now", "15000000\n"); // 15V
    let sys = SysfsBackend::with_root(r);
    let (pct, st, w) = sys.read_battery_snapshot();
    assert_eq!(pct, Some(65));
    assert_eq!(st.as_deref(), Some("Discharging"));
    assert_eq!(w, Some(15.0));
    assert_eq!(sys.on_ac(), Some(false));
}

#[test]
fn sysfs_empty_root_gracefully_reports_unavailable() {
    let dir = tempdir().unwrap();
    let sys = SysfsBackend::with_root(dir.path());
    let caps = sys.probe();
    assert!(!caps[&Capability::Profile].available);
    assert!(!caps[&Capability::BatteryThreshold].available);
    assert!(!caps[&Capability::FanCurves].available);
    assert!(sys.get_profile().is_err());
    assert!(sys.get_limits().is_err());
    assert!(sys.get_battery_threshold().is_err());
    assert!(sys.get_fan_curves().is_err());
    assert!(sys.set_turbo_boost(true).is_err());
    assert!(sys.set_cpu_epp("power").is_err());
}

#[test]
fn sysfs_profile_rejects_unoffered_firmware_choice() {
    let dir = tempdir().unwrap();
    mk(
        dir.path(),
        "sys/firmware/acpi/platform_profile",
        "balanced\n",
    );
    mk(
        dir.path(),
        "sys/firmware/acpi/platform_profile_choices",
        "quiet balanced\n",
    );
    let sys = SysfsBackend::with_root(dir.path());
    assert!(sys.set_profile(Profile::Performance).is_err());
    sys.set_profile(Profile::Quiet).unwrap();
    assert_eq!(sys.get_profile().unwrap(), Profile::Quiet);
}

macro_rules! pkg_name_case {
    ($name:ident, $pkg:expr, $valid:expr) => {
        #[test]
        fn $name() {
            assert_eq!(is_valid_package_name($pkg), $valid);
        }
    };
}

pkg_name_case!(pkg_ok_1, "openssl", true);
pkg_name_case!(pkg_ok_2, "g++", true);
pkg_name_case!(pkg_ok_3, "libstdc++6:amd64", true);
pkg_name_case!(pkg_ok_4, "linux-image-6.8.0-45-generic", true);
pkg_name_case!(pkg_bad_empty, "", false);
pkg_name_case!(pkg_bad_dash, "-evil", false);
pkg_name_case!(pkg_bad_space, "foo bar", false);
pkg_name_case!(pkg_bad_semi, "foo;id", false);
pkg_name_case!(pkg_bad_upper, "OpenSSL", false);
pkg_name_case!(pkg_bad_slash, "../etc", false);

macro_rules! cgroup_case {
    ($name:ident, $cg:expr, $expected:expr) => {
        #[test]
        fn $name() {
            assert_eq!(app_from_cgroup($cg).0.as_deref(), $expected);
        }
    };
}

cgroup_case!(
    cg_gnome,
    "0::/user.slice/app-gnome-firefox-1234.scope\n",
    Some("firefox")
);
cgroup_case!(
    cg_flatpak,
    "0::/user.slice/app-flatpak-org.gimp.GIMP-55.scope\n",
    Some("org.gimp.GIMP")
);
cgroup_case!(
    cg_kde,
    "0::/user.slice/app-kde-konsole-9.scope\n",
    Some("konsole")
);
cgroup_case!(
    cg_dbus,
    "0::/user.slice/app-dbus-:1.2-org.gnome.Nautilus@0.service\n",
    Some("org.gnome.Nautilus")
);
cgroup_case!(
    cg_snap,
    "0::/user.slice/snap.spotify.spotify-12.scope\n",
    Some("snap.spotify")
);
cgroup_case!(cg_none, "0::/system.slice/systemd-journald.service\n", None);

#[test]
fn proc_parsers_reject_truncated_and_malformed_inputs() {
    assert!(parse_pid_stat(b"").is_none());
    assert!(parse_pid_stat(b"123 (no_close S 1").is_none());
    assert!(parse_pid_stat(b"123 (x) S 1 2 3").is_none());
    assert!(parse_io(b"read_bytes: nope\n").is_none());
    assert!(parse_vmswap(b"Name: bash\n").is_none());
    assert!(parse_uid(b"Name: bash\n").is_none());
}

#[test]
fn snapd_refresh_parser_classifies_base_kernel_and_app() {
    let inst = vec![serde_json::json!({"name": "core22", "version": "20250101"})];
    let ref_items = vec![
        serde_json::json!({"name": "core22", "version": "20260101", "type": "base", "revision": 100}),
        serde_json::json!({"name": "pc-kernel", "version": "6.8.1", "type": "kernel", "revision": 200}),
        serde_json::json!({"name": "code", "version": "1.99", "type": "app", "revision": 300}),
    ];
    let items = parse_refresh_items(&inst, &ref_items);
    assert_eq!(items.len(), 3);
    let core = items.iter().find(|i| i.name == "core22").unwrap();
    assert_eq!(core.kind, "runtime");
    assert_eq!(core.current.as_deref(), Some("20250101"));
    let kern = items.iter().find(|i| i.name == "pc-kernel").unwrap();
    assert_eq!(kern.kind, "kernel");
    assert!(kern.needs_reboot);
    let code = items.iter().find(|i| i.name == "code").unwrap();
    assert_eq!(code.kind, "app");
    assert!(!code.needs_reboot);
}

#[test]
fn snapd_unavailable_socket_returns_unavailable_source() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let client = SnapdClient::new("/tmp/definitely-missing-snapd-test.sock");
    let res = rt.block_on(client.check());
    assert!(!res.available);
    assert!(snapd_error(&serde_json::json!({"type":"sync"})).is_none());
}

#[test]
fn apt_preflight_deduplicates_duplicate_origins_and_skips_bad_files() {
    let dir = tempdir().unwrap();
    mk(
        dir.path(),
        "etc/apt/sources.list",
        "deb http://archive.ubuntu.com/ubuntu noble main\n\
         deb-src http://archive.ubuntu.com/ubuntu/ noble main\n",
    );
    mk(
        dir.path(),
        "etc/apt/sources.list.d/extra.sources",
        "Types: deb\nURIs: https://ppa.launchpadcontent.net/foo/bar/ubuntu\nSuites: noble\n",
    );
    let origins = discover_apt_origins(dir.path());
    assert_eq!(origins.len(), 2);
    assert!(parse_legacy_list("# commented\n   \ninvalid line\n").is_empty());
    assert!(parse_deb822_sources("Enabled: false\nURIs: https://x.example\n").is_empty());
}

#[tokio::test]
async fn apt_preflight_marks_connection_refused_port_unreachable_quickly() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener); // immediately closed -> ECONNREFUSED

    let dir = tempdir().unwrap();
    mk(
        dir.path(),
        "etc/apt/sources.list",
        &format!("deb http://127.0.0.1:{port}/repo noble main\n"),
    );
    let origins = discover_apt_origins(dir.path());
    let res = probe_origins(&origins, &ProxyConfig::default(), Duration::from_secs(2)).await;
    assert_eq!(res.len(), 1);
    assert!(!res[0].reachable);
    assert!(res[0].error.is_some());
}

#[test]
fn changelog_line_summarizer_collapses_blank_runs_and_caps_lines() {
    let raw = "\n\nline 1\n\n\nline 2\nline 3\nline 4\n";
    let sum = summarize_changelog_lines(raw, 3);
    assert_eq!(sum, "line 1\n\nline 2");
    let entry = build_changelog_entry("curl", "apt", Some("1.0"), Some("1.1"), "CVE-2026-9999", 10);
    assert_eq!(entry.advisories.len(), 1);
}

#[tokio::test]
async fn mock_dbus_tracks_missing_owners_and_rejects_invalid_thresholds() {
    let mock = MockDbusTransport::default();
    assert!(mock.name_has_owner(SUPERGFX_BUS).await.unwrap());
    assert!(mock.name_has_owner(PPD_UPOWER_BUS).await.unwrap());
    assert!(!mock.name_has_owner("org.example.Missing").await.unwrap());
    assert!(mock.set_battery_threshold(105).await.is_err());
    assert!(mock.set_gpu_mode(GpuMode::Integrated).await.is_ok());
    assert!(mock
        .set_kbd_effect(&KbdEffect {
            mode: 999,
            zone: 0,
            colour1: [0, 0, 0],
            colour2: [0, 0, 0],
            speed: 0,
            direction: 0,
        })
        .await
        .is_err());
    assert_eq!(aura_mode_from_dbus(9), 10);
    assert_eq!(speed_to_name(2), "High");
    assert_eq!(direction_to_name(2), "Up");
    assert!(parse_introspect_nodes(&"x".repeat((1 << 20) + 5)).is_err());
}

macro_rules! extra_bucket_case {
    ($name:ident, $file:expr, $bucket:expr) => {
        #[test]
        fn $name() {
            assert_eq!(bucket_for_name($file), $bucket);
        }
    };
}

extra_bucket_case!(eb_cpp, "engine.cpp", "code");
extra_bucket_case!(eb_go, "server.go", "code");
extra_bucket_case!(eb_sh, "install.sh", "code");
extra_bucket_case!(eb_yaml, "ci.yml", "code");
extra_bucket_case!(eb_txt, "notes.txt", "docs");
extra_bucket_case!(eb_epub, "book.epub", "docs");
extra_bucket_case!(eb_webp, "logo.webp", "media");
extra_bucket_case!(eb_mkv, "clip.mkv", "media");
extra_bucket_case!(eb_7z, "data.7z", "archives");
extra_bucket_case!(eb_qcow2, "vm.qcow2", "archives");
extra_bucket_case!(eb_so, "libfoo.so", "binaries");
extra_bucket_case!(eb_rpm, "pkg.rpm", "binaries");

#[test]
fn reclaimable_tags_cover_target_and_cache() {
    assert_eq!(reclaimable_tag("/home/u/repo/target"), Some("build"));
    assert_eq!(reclaimable_tag("/home/u/.mypy_cache"), Some("build"));
    assert_eq!(reclaimable_tag("/var/cache"), Some("cache"));
}
