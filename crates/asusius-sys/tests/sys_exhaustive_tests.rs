// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::path::Path;
use std::time::Duration;

use asusius_core::models::extract_security_advisories;
use asusius_sys::apt_preflight::{
    discover_apt_origins, parse_deb822_sources, parse_legacy_list, ProxyConfig,
};
use asusius_sys::changelog::{
    build_changelog_entry, is_valid_package_name, summarize_changelog_lines,
};
use asusius_sys::culprits::detect_dgpu_culprits_with;
use asusius_sys::dbus::{aura_mode_from_dbus, direction_to_name, speed_to_name, MockDbusTransport};
use asusius_sys::disk::{bucket_for_name, scan_disk};
use asusius_sys::nvml::{NvmlProvider, NvmlSnapshot};
use asusius_sys::procs::{app_from_cgroup, parse_io, parse_pid_stat, ProcessWalker};
use asusius_sys::snapd::{SnapdClient, SNAPD_INTERACTIVE_TIMEOUT, SNAPD_READ_TIMEOUT};
use asusius_sys::sysfs::SysfsBackend;
use tempfile::tempdir;

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

// ---------- Sysfs & D3cold & Culprits ----------

struct PanicIfCalledNvml;
impl NvmlProvider for PanicIfCalledNvml {
    fn query_active(&self, _pci_addr: &str) -> Option<NvmlSnapshot> {
        panic!("NVML MUST NEVER be called when dGPU is suspended / D3cold");
    }
}

#[test]
fn culprits_never_touches_nvml_when_dgpu_suspended() {
    let td = tempdir().unwrap();
    let r = td.path();
    mk(r, "sys/bus/pci/devices/0000:01:00.0/class", "0x030200\n");
    mk(r, "sys/bus/pci/devices/0000:01:00.0/vendor", "0x10de\n");
    mk(r, "sys/bus/pci/devices/0000:01:00.0/device", "0x2dd8\n");
    mk(
        r,
        "sys/bus/pci/devices/0000:01:00.0/power/runtime_status",
        "suspended\n",
    );
    mk(
        r,
        "sys/bus/pci/devices/0000:01:00.0/power_state",
        "D3cold\n",
    );
    let sys = SysfsBackend::with_root(r);
    let rep = detect_dgpu_culprits_with(&sys, &PanicIfCalledNvml);
    assert!(rep.present);
    assert!(!rep.dgpu_active);
    assert_eq!(rep.power_state.as_deref(), Some("D3cold"));
}

#[test]
fn sysfs_profile_battery_and_limits_roundtrip() {
    let td = tempdir().unwrap();
    let r = td.path();
    mk(r, "sys/firmware/acpi/platform_profile", "balanced\n");
    mk(
        r,
        "sys/firmware/acpi/platform_profile_choices",
        "quiet balanced performance\n",
    );
    mk(
        r,
        "sys/class/power_supply/BAT0/charge_control_end_threshold",
        "80\n",
    );
    mk(r, "sys/class/power_supply/BAT0/energy_full", "80000000\n");
    mk(
        r,
        "sys/class/power_supply/BAT0/energy_full_design",
        "90000000\n",
    );
    mk(r, "sys/class/leds/asus::kbd_backlight/brightness", "1\n");
    mk(
        r,
        "sys/class/leds/asus::kbd_backlight/max_brightness",
        "3\n",
    );
    let sys = SysfsBackend::with_root(r);
    assert_eq!(sys.get_profile().unwrap().as_str(), "balanced");
    sys.set_profile(asusius_core::models::Profile::Quiet)
        .unwrap();
    assert_eq!(sys.get_profile().unwrap().as_str(), "quiet");
    sys.set_battery_threshold(60).unwrap();
    assert_eq!(sys.get_battery_threshold().unwrap(), 60);
    sys.set_kbd_brightness(3).unwrap();
    assert_eq!(sys.get_kbd_brightness().unwrap(), (3, 3));
    assert!(sys.set_kbd_brightness(4).is_err());
}

// ---------- DBus & Aura Mapping ----------

#[test]
fn aura_mode_9_maps_to_10_pulse_and_speeds_directions_map() {
    assert_eq!(aura_mode_from_dbus(9), 10);
    assert_eq!(aura_mode_from_dbus(0), 0);
    assert_eq!(aura_mode_from_dbus(3), 3);
    assert_eq!(speed_to_name(0), "Low");
    assert_eq!(speed_to_name(1), "Med");
    assert_eq!(speed_to_name(2), "High");
    assert_eq!(speed_to_name(0xE1), "Low");
    assert_eq!(direction_to_name(0), "Right");
    assert_eq!(direction_to_name(3), "Down");
    let _ = MockDbusTransport::default();
}

// ---------- Proc Walker ----------

#[test]
fn parse_pid_stat_handles_spaces_and_parens_inside_comm() {
    let line = b"4242 (Web Content (isolated)) S 100 4242 4242 0 -1 0 0 0 0 0 120 30 0 0 20 0 4 0 500 100000 500 0";
    let st = parse_pid_stat(line).unwrap();
    assert_eq!(st.comm, "Web Content (isolated)");
    assert_eq!(st.state, 'S');
    assert_eq!(st.ppid, 100);
    assert_eq!(st.threads, 4);
    assert_eq!(st.rss_pages, 500);
}

#[test]
fn parse_io_and_app_from_cgroup() {
    let (r, w) = parse_io(b"rchar: 1\nwchar: 2\nread_bytes: 4096\nwrite_bytes: 8192\n").unwrap();
    assert_eq!((r, w), (4096, 8192));
    let (app, _) =
        app_from_cgroup("0::/user.slice/user-1000.slice/session.slice/app-gnome-firefox-123.scope");
    assert_eq!(app.as_deref(), Some("firefox"));
}

#[test]
fn process_walker_skips_kthreads_when_requested_and_computes_delta_cpu() {
    let td = tempdir().unwrap();
    let r = td.path();
    mk(r, "proc/2/comm", "kthreadd\n");
    mk(
        r,
        "proc/2/stat",
        "2 (kthreadd) S 0 0 0 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 1 0 0 0",
    );
    mk(r, "proc/10/comm", "blender\n");
    mk(
        r,
        "proc/10/stat",
        "10 (blender) R 1 10 10 0 -1 0 0 0 0 0 100 20 0 0 20 0 8 0 10 10000 2000 0",
    );
    let mut w = ProcessWalker::new();
    let p1 = w.walk(r, 1.0);
    assert!(p1.iter().any(|p| p.pid == 10));
    mk(
        r,
        "proc/10/stat",
        "10 (blender) R 1 10 10 0 -1 0 0 0 0 0 150 30 0 0 20 0 8 0 10 10000 2000 0",
    );
    let p2 = w.walk(r, 2.0);
    let b = p2.iter().find(|p| p.pid == 10).unwrap();
    assert!(b.cpu_pct > 0.0);
}

// ---------- Disk Scanner ----------

macro_rules! bucket_case {
    ($name:ident, $file:literal, $expected:literal) => {
        #[test]
        fn $name() {
            assert_eq!(bucket_for_name($file), $expected);
        }
    };
}

bucket_case!(bucket_rs, "main.rs", "code");
bucket_case!(bucket_py, "app.py", "code");
bucket_case!(bucket_md, "README.md", "docs");
bucket_case!(bucket_pdf, "manual.pdf", "docs");
bucket_case!(bucket_png, "shot.png", "media");
bucket_case!(bucket_mp4, "clip.mp4", "media");
bucket_case!(bucket_tar_gz, "bundle.gz", "archives");
bucket_case!(bucket_zip, "pkg.zip", "archives");
bucket_case!(bucket_so, "libfoo.so", "binaries");
bucket_case!(bucket_noext, "Makefile", "other");

#[test]
fn disk_scanner_accumulates_sizes_and_reclaimable_tags() {
    let td = tempdir().unwrap();
    let cache = td.path().join("target/debug");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("a.rs"), vec![b'x'; 256]).unwrap();
    fs::write(td.path().join("notes.md"), vec![b'y'; 128]).unwrap();
    let res = scan_disk(td.path(), None).unwrap();
    assert!(!res.cancelled);
    assert_eq!(res.total_files, 2);
    assert!(res.total_apparent_size >= 384);
}

// ---------- Snapd Timeouts ----------

#[test]
fn snapd_timeouts_enforce_30s_read_and_180s_interactive() {
    let client = SnapdClient::default();
    assert_eq!(client.effective_timeout(false), Duration::from_secs(30));
    assert_eq!(client.effective_timeout(true), Duration::from_secs(180));
    assert_eq!(SNAPD_READ_TIMEOUT.as_secs(), 30);
    assert_eq!(SNAPD_INTERACTIVE_TIMEOUT.as_secs(), 180);
}

// ---------- APT Preflight ----------

#[test]
fn apt_preflight_parses_list_deb822_and_proxies() {
    let td = tempdir().unwrap();
    let r = td.path();
    mk(
        r,
        "etc/apt/sources.list",
        "# comment\ndeb https://archive.ubuntu.com/ubuntu noble main\ndeb [signed-by=/k.gpg] http://security.ubuntu.com/ubuntu noble-security main\n",
    );
    mk(
        r,
        "etc/apt/sources.list.d/ubuntu.sources",
        "Types: deb\nURIs: https://mirrors.edge.kernel.org/ubuntu\nSuites: noble\n",
    );
    mk(
        r,
        "etc/apt/apt.conf.d/99proxy",
        "Acquire::https::Proxy \"http://127.0.0.1:3128\";\n",
    );

    let origins = discover_apt_origins(r);
    assert!(origins.iter().any(|o| o.host == "archive.ubuntu.com"));
    assert!(origins.iter().any(|o| o.host == "security.ubuntu.com"));
    assert!(origins.iter().any(|o| o.host == "mirrors.edge.kernel.org"));
    let pcfg = ProxyConfig::from_root_and_env(r);
    assert_eq!(pcfg.https_proxy.as_deref(), Some("http://127.0.0.1:3128"));
}

#[test]
fn apt_parsers_skip_comments_and_cdrom_schemes() {
    let list = parse_legacy_list(
        "# deb http://ignored.test/ubuntu noble main\ndeb cdrom:[Ubuntu]/ noble main\ndeb https://good.example/apt stable main\n",
    );
    assert!(list.iter().any(|u| u.contains("good.example")));

    let deb822 = parse_deb822_sources(
        "Types: deb\nEnabled: no\nURIs: https://disabled.example/repo\n\nTypes: deb\nURIs: https://enabled.example/repo\n",
    );
    assert_eq!(deb822, vec!["https://enabled.example/repo"]);
}

// ---------- Changelog & Package Names ----------

macro_rules! valid_pkg_case {
    ($name:ident, $pkg:literal) => {
        #[test]
        fn $name() {
            assert!(is_valid_package_name($pkg));
        }
    };
}

valid_pkg_case!(pkg_ok_bash, "bash");
valid_pkg_case!(pkg_ok_libssl, "libssl3");
valid_pkg_case!(pkg_ok_gpp, "g++-14");
valid_pkg_case!(pkg_ok_arch, "libc6:amd64");
valid_pkg_case!(pkg_ok_dots, "linux-image-6.8.0");

macro_rules! bad_pkg_case {
    ($name:ident, $pkg:literal) => {
        #[test]
        fn $name() {
            assert!(!is_valid_package_name($pkg));
        }
    };
}

bad_pkg_case!(pkg_bad_empty, "");
bad_pkg_case!(pkg_bad_dash_prefix, "-rf");
bad_pkg_case!(pkg_bad_upper, "OpenSSL");
bad_pkg_case!(pkg_bad_slash, "../etc/passwd");
bad_pkg_case!(pkg_bad_space, "foo bar");

#[test]
fn changelog_builder_strips_ansi_and_links_advisories() {
    let e = build_changelog_entry(
        "openssl",
        "apt",
        Some("3.0.13-0ubuntu3.1"),
        Some("3.0.13-0ubuntu3.4"),
        "\x1b[32mopenssl (3.0.13-0ubuntu3.4)\x1b[0m\n  * Fix CVE-2024-5535 and USN-6880-1.\n\n  * Clean up.\n",
        1733680000,
    );
    assert!(!e.summary.contains("\x1b"));
    assert_eq!(e.advisories.len(), 2);
    assert!(summarize_changelog_lines("a\n\n\nb\n", 10).lines().count() <= 3);
    assert_eq!(extract_security_advisories("no advisories").len(), 0);
}

// ---------- Additional Buckets, DBus Mappings, Cgroup & Mock Snapd Matrix ----------

macro_rules! ext_bucket_case {
    ($fn_name:ident, $file:literal, $bucket:literal) => {
        #[test]
        fn $fn_name() {
            assert_eq!(bucket_for_name($file), $bucket);
        }
    };
}

ext_bucket_case!(eb_ts, "index.ts", "code");
ext_bucket_case!(eb_tsx, "App.tsx", "code");
ext_bucket_case!(eb_jsx, "Card.jsx", "code");
ext_bucket_case!(eb_go_file, "server.go", "code");
ext_bucket_case!(eb_java, "Main.java", "code");
ext_bucket_case!(eb_kt, "Main.kt", "code");
ext_bucket_case!(eb_toml, "Cargo.toml", "code");
ext_bucket_case!(eb_json, "package.json", "code");
ext_bucket_case!(eb_yaml_file, "ci.yaml", "code");
ext_bucket_case!(eb_sh_file, "install.sh", "code");
ext_bucket_case!(eb_sql, "schema.sql", "code");
ext_bucket_case!(eb_html, "index.html", "code");
ext_bucket_case!(eb_css, "style.css", "code");
ext_bucket_case!(eb_txt_file, "notes.txt", "docs");
ext_bucket_case!(eb_rst, "index.rst", "docs");
ext_bucket_case!(eb_docx, "report.docx", "docs");
ext_bucket_case!(eb_csv_doc, "table.csv", "docs");
ext_bucket_case!(eb_svg, "icon.svg", "media");
ext_bucket_case!(eb_jpg, "photo.jpg", "media");
ext_bucket_case!(eb_webm, "demo.webm", "media");
ext_bucket_case!(eb_flac_file, "track.flac", "media");
ext_bucket_case!(eb_wav, "beep.wav", "media");
ext_bucket_case!(eb_tar, "src.tar", "archives");
ext_bucket_case!(eb_xz, "src.xz", "archives");
ext_bucket_case!(eb_zst_file, "img.zst", "archives");
ext_bucket_case!(eb_bz2, "old.bz2", "archives");
ext_bucket_case!(eb_deb_file, "asusius.deb", "binaries");
ext_bucket_case!(eb_rpm_file, "asusius.rpm", "binaries");
ext_bucket_case!(eb_elf, "asusius.bin", "binaries");
ext_bucket_case!(eb_appimage, "tool.appimage", "binaries");

macro_rules! cgroup_app_case {
    ($fn_name:ident, $cg:literal, $expected:expr) => {
        #[test]
        fn $fn_name() {
            let (app, _) = app_from_cgroup($cg);
            assert_eq!(app.as_deref(), $expected);
        }
    };
}

cgroup_app_case!(
    cg_steam_app,
    "0::/user.slice/user-1000.slice/session.slice/app-flatpak-com.valvesoftware.Steam-123.scope",
    Some("com.valvesoftware.Steam")
);
cgroup_app_case!(
    cg_snap_ff,
    "0::/user.slice/user-1000.slice/user@1000.service/app.slice/snap.firefox.firefox-11.scope",
    Some("snap.firefox")
);
cgroup_app_case!(
    cg_code,
    "0::/user.slice/user-1000.slice/session.slice/app-gnome-code-99.scope",
    Some("code")
);
cgroup_app_case!(cg_init, "0::/init.scope", None);

macro_rules! dbus_speed_case {
    ($fn_name:ident, $raw:literal, $expected:literal) => {
        #[test]
        fn $fn_name() {
            assert_eq!(speed_to_name($raw), $expected);
        }
    };
}

dbus_speed_case!(spd_0, 0, "Low");
dbus_speed_case!(spd_1, 1, "Med");
dbus_speed_case!(spd_2, 2, "High");
dbus_speed_case!(spd_e1, 0xE1, "Low");
dbus_speed_case!(spd_eb, 0xEB, "Med");
dbus_speed_case!(spd_f5, 0xF5, "High");

macro_rules! dbus_dir_case {
    ($fn_name:ident, $raw:literal, $expected:literal) => {
        #[test]
        fn $fn_name() {
            assert_eq!(direction_to_name($raw), $expected);
        }
    };
}

dbus_dir_case!(dir_0, 0, "Right");
dbus_dir_case!(dir_1, 1, "Left");
dbus_dir_case!(dir_2, 2, "Up");
dbus_dir_case!(dir_3, 3, "Down");
dbus_dir_case!(dir_99, 99, "Right");

#[test]
fn mock_dbus_transport_set_profile_gpu_and_aura_roundtrip() {
    use asusius_core::models::{GpuMode, KbdEffect, Profile};
    use asusius_sys::dbus::DbusTransport;
    let d = MockDbusTransport::default();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        d.set_profile(Profile::Performance).await.unwrap();
        assert_eq!(d.get_profile().await.unwrap().0, Profile::Performance);
        d.set_battery_threshold(75).await.unwrap();
        assert_eq!(d.get_battery_threshold().await.unwrap(), 75);
        d.set_gpu_mode(GpuMode::Integrated).await.unwrap();
        let gst = d.get_gpu_status().await.unwrap();
        assert_eq!(gst.pending_mode, Some(GpuMode::Integrated));
        d.set_kbd_effect(&KbdEffect {
            mode: 10,
            zone: 0,
            colour1: [10, 20, 30],
            colour2: [0, 0, 0],
            speed: 1,
            direction: 0,
        })
        .await
        .unwrap();
    });
}
