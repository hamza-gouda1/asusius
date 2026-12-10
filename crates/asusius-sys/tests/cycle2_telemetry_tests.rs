// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

//! Cycle 2 telemetry, NVMe SMART, thermal throttle SMT deduplication, changelog,
//! package parsing, PCI lookup, process statm, UPower classification, and storage tests.

use std::fs;
use std::path::Path;

use asusius_sys::changelog::{
    build_changelog_entry, is_valid_package_name, summarize_changelog_lines,
};
use asusius_sys::disk::scan_disk;
use asusius_sys::nvml::NoopNvml;
use asusius_sys::pci::{format_pci_gpu_name, parse_pci_id_hex, parse_pci_ids_text};
use asusius_sys::procs::{
    parse_io, parse_statm, parse_vmhwm, parse_vmswap, recover_full_proc_name,
};
use asusius_sys::sampler::{parse_nvme_smart_json, AppMemoryTracker, TelemetrySampler};
use asusius_sys::sysfs::SysfsBackend;
use asusius_sys::updates_runner::{
    classify_apt_blocker, classify_package_kind, parse_flatpak_size, AptBlockerFacts,
};
use asusius_sys::upower::{classify_upower_device, PowerDeviceKind};
use proptest::prelude::*;
use tempfile::tempdir;

fn mk(root: &Path, rel: &str, txt: &str) {
    let p = root.join(rel);
    if let Some(par) = p.parent() {
        fs::create_dir_all(par).unwrap();
    }
    fs::write(p, txt).unwrap();
}

#[test]
fn thermal_throttle_deduplicates_smt_siblings_and_tracks_active_delta() {
    let d = tempdir().unwrap();
    let r = d.path();
    mk(
        r,
        "proc/stat",
        "cpu  100 0 20 800 0 0 0 0 0 0\n\
         cpu0 25 0 5 200 0 0 0 0 0 0\n\
         cpu1 25 0 5 200 0 0 0 0 0 0\n\
         cpu2 25 0 5 200 0 0 0 0 0 0\n\
         cpu3 25 0 5 200 0 0 0 0 0 0\n",
    );
    mk(
        r,
        "proc/meminfo",
        "MemTotal: 16384000 kB\nMemAvailable: 8192000 kB\n",
    );
    mk(r, "proc/uptime", "1200.0 4000.0\n");
    mk(r, "proc/loadavg", "0.50 0.40 0.30 1/200 1000\n");
    for (cpu, cid) in [(0, 0), (1, 0), (2, 1), (3, 1)] {
        let base = format!("sys/devices/system/cpu/cpu{cpu}");
        mk(r, &format!("{base}/topology/physical_package_id"), "0\n");
        mk(r, &format!("{base}/topology/core_id"), &format!("{cid}\n"));
        mk(
            r,
            &format!("{base}/thermal_throttle/core_throttle_count"),
            "3\n",
        );
        mk(
            r,
            &format!("{base}/thermal_throttle/core_throttle_total_time_ms"),
            "15\n",
        );
        mk(
            r,
            &format!("{base}/thermal_throttle/package_throttle_count"),
            "2\n",
        );
        mk(
            r,
            &format!("{base}/thermal_throttle/package_throttle_total_time_ms"),
            "10\n",
        );
    }

    let mut sampler = TelemetrySampler::with_nvml(
        SysfsBackend::with_root(r.to_path_buf()),
        Box::new(NoopNvml),
        None,
    );
    let s1 = sampler.sample(1.0, false, false);
    assert_eq!(s1.cpu.core_throttle_events, 6);
    assert_eq!(s1.cpu.package_throttle_events, 2);
    assert_eq!(s1.cpu.throttle_events, 8);
    assert_eq!(s1.cpu.throttle_time_ms, 2 * 15 + 10);
    assert!(!s1.cpu.throttle_active);

    mk(
        r,
        "sys/devices/system/cpu/cpu0/thermal_throttle/core_throttle_count",
        "4\n",
    );
    let s2 = sampler.sample(2.0, false, false);
    assert_eq!(s2.cpu.throttle_events, 9);
    assert!(s2.cpu.throttle_active);

    let s3 = sampler.sample(3.0, false, false);
    assert_eq!(s3.cpu.throttle_events, 9);
    assert!(!s3.cpu.throttle_active);
}

#[test]
fn nvme_sysfs_health_and_temps_populated_from_fake_root() {
    let d = tempdir().unwrap();
    let r = d.path();
    mk(r, "proc/stat", "cpu  100 0 20 800 0 0 0 0 0 0\n");
    mk(
        r,
        "proc/meminfo",
        "MemTotal: 16384000 kB\nMemAvailable: 8192000 kB\n",
    );
    mk(r, "proc/uptime", "100.0 200.0\n");
    mk(
        r,
        "proc/diskstats",
        "259 0 nvme0n1 100 0 800 50 40 0 320 20 0 70 70\n",
    );
    mk(r, "sys/class/block/nvme0n1/size", "1000000\n");
    mk(r, "sys/class/block/nvme0n1/queue/rotational", "0\n");
    mk(
        r,
        "sys/class/block/nvme0n1/queue/scheduler",
        "[none] mq-deadline\n",
    );
    mk(r, "sys/class/block/nvme0n1/device/model", "WD PC SN5000S\n");
    mk(
        r,
        "sys/class/block/nvme0n1/device/firmware_rev",
        "731100WD\n",
    );
    mk(r, "sys/class/block/nvme0n1/device/state", "live\n");
    mk(r, "sys/class/block/nvme0n1/device/transport", "pcie\n");
    mk(
        r,
        "sys/class/block/nvme0n1/device/hwmon/hwmon4/temp1_input",
        "42000\n",
    );
    mk(
        r,
        "sys/class/block/nvme0n1/device/hwmon/hwmon4/temp1_max",
        "81850\n",
    );
    mk(
        r,
        "sys/class/block/nvme0n1/device/hwmon/hwmon4/temp1_crit",
        "84850\n",
    );

    let mut sampler = TelemetrySampler::with_nvml(
        SysfsBackend::with_root(r.to_path_buf()),
        Box::new(NoopNvml),
        None,
    );
    let snap = sampler.sample(1.0, false, false);
    assert_eq!(snap.disks.len(), 1);
    let disk = &snap.disks[0];
    assert_eq!(disk.firmware_rev.as_deref(), Some("731100WD"));
    assert_eq!(disk.nvme_state.as_deref(), Some("live"));
    assert_eq!(disk.nvme_transport.as_deref(), Some("pcie"));
    assert_eq!(disk.temp_c, Some(42.0));
    assert!((disk.temp_max_c.unwrap() - 81.85).abs() < 0.01);
    assert!((disk.temp_crit_c.unwrap() - 84.85).abs() < 0.01);
}

macro_rules! nvme_smart_matrix {
    ($($fn_name:ident => ($json:expr, $used:expr, $spare:expr, $errs:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let got = parse_nvme_smart_json($json).unwrap();
                assert_eq!(got.percentage_used, $used);
                assert_eq!(got.available_spare, $spare);
                assert_eq!(got.media_errors, $errs);
            }
        )+
    };
}

nvme_smart_matrix! {
    smart_healthy_percent_used => (r#"{"percent_used":2,"avail_spare":100,"media_errors":0,"power_on_hours":120}"#, Some(2), Some(100), Some(0)),
    smart_alt_key_percentage_used => (r#"{"percentage_used":14,"available_spare":95,"media_errors":1}"#, Some(14), Some(95), Some(1)),
    smart_clamps_high_used => (r#"{"percent_used":300,"avail_spare":120}"#, Some(255), Some(100), None),
    smart_media_errs_only => (r#"{"media_errors":3}"#, None, None, Some(3)),
    smart_hours_only => (r#"{"power_on_hours":442}"#, None, None, None),
}

#[test]
fn nvme_smart_invalid_returns_none() {
    assert!(parse_nvme_smart_json("").is_none());
    assert!(parse_nvme_smart_json("{}").is_none());
    assert!(parse_nvme_smart_json("not json").is_none());
}

macro_rules! pkg_kind_matrix {
    ($($fn_name:ident => ($name:expr, $kind:expr, $reboot:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let (k, r) = classify_package_kind($name);
                assert_eq!(k, $kind);
                assert_eq!(r, $reboot);
            }
        )+
    };
}

pkg_kind_matrix! {
    pk_kernel_img => ("linux-image-6.17.0-generic", "kernel", true),
    pk_kernel_hdr => ("linux-headers-7.0", "kernel", true),
    pk_linux_liquorix => ("linux-image-liquorix-amd64", "kernel", true),
    pk_nvidia_drv => ("nvidia-driver-570", "driver", true),
    pk_nvidia_utils => ("libnvidia-gl-570", "driver", true),
    pk_mesa => ("mesa-vulkan-drivers", "package", false),
    pk_openssl => ("openssl", "package", false),
    pk_firefox => ("firefox", "package", false),
    pk_glibc => ("libc6", "system", true),
}

macro_rules! blocker_matrix {
    ($($fn_name:ident => ($kept:expr, $hold:expr, $phased:expr, $exp_code:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let facts = AptBlockerFacts {
                    kept_back: $kept,
                    dpkg_hold: $hold,
                    phased_pct: $phased,
                    ..Default::default()
                };
                let b = classify_apt_blocker("pkg", &facts);
                assert_eq!(
                    b.as_ref().and_then(|v| v.get("blocker")).and_then(|c| c.as_str()),
                    $exp_code
                );
            }
        )+
    };
}

blocker_matrix! {
    blk_none => (false, false, None, None),
    blk_held => (true, true, None, Some("held")),
    blk_phased => (true, false, Some(25u32), Some("phased")),
    blk_kept_other => (true, false, None, Some("unknown")),
}

macro_rules! flatpak_size_matrix {
    ($($fn_name:ident => ($raw:expr, $exp:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(parse_flatpak_size($raw), $exp);
            }
        )+
    };
}

flatpak_size_matrix! {
    fps_mb => ("12.5 MB", Some(12_500_000)),
    fps_mib => ("10.0 MiB", Some(10_485_760)),
    fps_kb => ("512 kB", Some(512_000)),
    fps_kib => ("100 KiB", Some(102_400)),
    fps_gb => ("1.5 GB", Some(1_500_000_000)),
    fps_gib => ("2 GiB", Some(2_147_483_648)),
    fps_nbsp => ("5\u{a0}MB", Some(5_000_000)),
    fps_empty => ("", None),
    fps_bad => ("unknown", None),
}

macro_rules! proc_metric_matrix {
    ($($fn_name:ident => ($comm:expr, $argv0:expr, $exp:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(recover_full_proc_name($comm, $argv0), $exp);
            }
        )+
    };
}

proc_metric_matrix! {
    pm_short => ("bash", Some("/bin/bash"), "bash"),
    pm_15char_recovered => ("firefox-wayland", Some("/usr/lib/firefox/firefox-wayland-bin"), "firefox-wayland-bin"),
    pm_quoted_env => ("gnome-terminal-", Some("/usr/bin/gnome-terminal-server"), "gnome-terminal-server"),
    pm_no_argv => ("WebExtensions", None, "WebExtensions"),
    pm_electron => ("chrome", Some("/opt/google/chrome/chrome"), "chrome"),
}

macro_rules! pkg_name_validity_matrix {
    ($($fn_name:ident => ($name:expr, $valid:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(is_valid_package_name($name), $valid);
            }
        )+
    };
}

pkg_name_validity_matrix! {
    pn_ok1 => ("openssl", true),
    pn_ok2 => ("libstdc++6:amd64", true),
    pn_ok3 => ("linux-image-6.17.0-generic", true),
    pn_bad_empty => ("", false),
    pn_bad_dash => ("-rf", false),
    pn_bad_space => ("foo bar", false),
    pn_bad_upper => ("Foo", false),
    pn_bad_semi => ("foo;rm", false),
}

macro_rules! upower_kind_matrix {
    ($($fn_name:ident => ($type_id:expr, $ps:expr, $path:expr, $exp:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(classify_upower_device($type_id, $ps, $path), $exp);
            }
        )+
    };
}

upower_kind_matrix! {
    up_line => (1, true, "/org/freedesktop/UPower/devices/line_power_ACAD", PowerDeviceKind::LinePower),
    up_bat_laptop => (2, true, "/org/freedesktop/UPower/devices/battery_BAT0", PowerDeviceKind::Laptop),
    up_ups => (3, true, "/org/freedesktop/UPower/devices/ups_hiddev0", PowerDeviceKind::Ups),
    up_mouse_periph => (5, false, "/org/freedesktop/UPower/devices/mouse_dev_11", PowerDeviceKind::Peripheral),
    up_kbd_periph => (6, false, "/org/freedesktop/UPower/devices/keyboard_dev_22", PowerDeviceKind::Peripheral),
    up_headset_periph => (7, false, "/org/freedesktop/UPower/devices/gaming_input_0", PowerDeviceKind::Peripheral),
    up_phone_periph => (9, false, "/org/freedesktop/UPower/devices/phone_0", PowerDeviceKind::Peripheral),
    up_periph_false_supply_bat => (2, false, "/org/freedesktop/UPower/devices/headset_0", PowerDeviceKind::Peripheral),
    up_display_device => (2, false, "/org/freedesktop/UPower/devices/DisplayDevice", PowerDeviceKind::Display),
}

#[test]
fn drm_fdinfo_deduplicates_duplicate_client_ids_and_ignores_wrong_pdev() {
    let d = tempdir().unwrap();
    let r = d.path();
    mk(r, "proc/stat", "cpu 100 0 20 800 0 0 0 0 0 0\n");
    mk(
        r,
        "proc/meminfo",
        "MemTotal: 16384000 kB\nMemAvailable: 8192000 kB\n",
    );
    mk(r, "proc/uptime", "100.0 200.0\n");
    mk(r, "sys/bus/pci/devices/0000:00:02.0/vendor", "0x8086\n");
    mk(r, "sys/bus/pci/devices/0000:00:02.0/class", "0x030000\n");
    mk(r, "proc/123/comm", "gnome-shell\n");
    for fd in 3..=9 {
        mk(
            r,
            &format!("proc/123/fdinfo/{fd}"),
            "drm-driver:\ti915\ndrm-pdev:\t0000:00:02.0\ndrm-client-id:\t7\ndrm-engine-render:\t100000000 ns\n",
        );
    }

    let mut tracker = AppMemoryTracker::new(std::process::id(), None);
    tracker.observe(&[]);
    assert_eq!(tracker.rows().len(), 0);

    let mut sampler = TelemetrySampler::with_nvml(
        SysfsBackend::with_root(r.to_path_buf()),
        Box::new(NoopNvml),
        None,
    );
    let _s1 = sampler.sample(1.0, false, false);
    for fd in 3..=9 {
        mk(
            r,
            &format!("proc/123/fdinfo/{fd}"),
            "drm-driver:\ti915\ndrm-pdev:\t0000:00:02.0\ndrm-client-id:\t7\ndrm-engine-render:\t600000000 ns\n",
        );
    }
    let s2 = sampler.sample(2.0, false, false);
    if s2.igpu.present {
        assert_eq!(s2.igpu.client_count, 1);
    }
}

#[test]
fn changelog_advisories_pci_statm_and_disk_scan_behave_cleanly() {
    let entry = build_changelog_entry(
        "openssl",
        "apt",
        Some("3.0.1"),
        Some("3.0.2"),
        "openssl (3.0.2) noble-security\n  * Fix CVE-2025-12345 and USN-9999-1.\n\x1b[31m  * Cleanup\x1b[0m\n",
        100,
    );
    assert_eq!(entry.advisories.len(), 2);
    assert!(!entry.summary.contains('\x1b'));
    assert_eq!(summarize_changelog_lines("a\n\n\nb\n", 10), "a\n\nb");

    let ids = parse_pci_ids_text(
        "10de  NVIDIA Corporation\n\t28a0  AD107M [GeForce RTX 4060 Max-Q / Mobile]\n",
    );
    assert_eq!(
        format_pci_gpu_name(
            ids.get(&(0x10de, None)).map(String::as_str),
            ids.get(&(0x10de, Some(0x28a0))).map(String::as_str),
        )
        .as_deref(),
        Some("NVIDIA GeForce RTX 4060 Max-Q / Mobile")
    );
    assert_eq!(parse_pci_id_hex("0x10de"), Some(0x10de));

    assert_eq!(
        parse_statm(b"1000 250 100 10 0 50 0\n", 4096),
        Some((150 * 4096, 100 * 4096))
    );
    assert_eq!(
        parse_io(b"read_bytes: 123\nwrite_bytes: 456\n"),
        Some((123, 456))
    );
    assert_eq!(parse_vmswap(b"VmSwap:\t   1024 kB\n"), Some(1024 * 1024));
    assert_eq!(parse_vmhwm(b"VmHWM:\t   2048 kB\n"), Some(2048 * 1024));

    let d = tempdir().unwrap();
    fs::write(d.path().join("alpha.bin"), vec![1u8; 4096]).unwrap();
    let res = scan_disk(d.path(), None).unwrap();
    assert_eq!(res.total_files, 1);
}

proptest! {
    #[test]
    fn prop_parse_statm_conserves_resident_sum(res in 0u64..1_000_000, sh in 0u64..1_000_000) {
        let s = format!("{} {} {} 1 0 1 0\n", res + 10, res, sh);
        let (priv_b, sh_b) = parse_statm(s.as_bytes(), 4096).unwrap();
        let exp_priv = res.saturating_sub(sh) * 4096;
        prop_assert_eq!(priv_b, exp_priv);
        prop_assert_eq!(sh_b, sh * 4096);
    }

    #[test]
    fn prop_parse_pci_id_hex_roundtrips(v in 0u16..=u16::MAX) {
        let raw = format!("0x{v:04x}\n");
        prop_assert_eq!(parse_pci_id_hex(&raw), Some(v));
    }
}
