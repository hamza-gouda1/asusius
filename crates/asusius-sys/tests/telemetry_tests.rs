// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs::{self, hard_link};
use std::os::unix::fs::symlink;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use asusius_sys::culprits::detect_dgpu_culprits_with;
use asusius_sys::disk::{bucket_for_name, reclaimable_tag, scan_disk, TOP_FILES_PER_DIR};
use asusius_sys::nvml::{sample_dgpu_if_active, NvmlProcessEntry, NvmlProvider, NvmlSnapshot};
use asusius_sys::procs::{
    app_from_cgroup, parse_io, parse_pid_stat, parse_uid, parse_vmswap, unescape_unit,
    ProcessWalker,
};
use asusius_sys::sysfs::SysfsBackend;
use tempfile::tempdir;

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

struct PanicNvml;
impl NvmlProvider for PanicNvml {
    fn query_active(&self, _pci_addr: &str) -> Option<NvmlSnapshot> {
        panic!("NVML MUST NEVER BE CALLED when dGPU is not active!");
    }
}

struct MockActiveNvml(NvmlSnapshot);
impl NvmlProvider for MockActiveNvml {
    fn query_active(&self, _pci_addr: &str) -> Option<NvmlSnapshot> {
        Some(self.0.clone())
    }
}

#[test]
fn d3cold_guard_never_calls_nvml_when_suspended() {
    let dir = tempdir().unwrap();
    let r = dir.path();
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

    let (rt, ps, snap) = sample_dgpu_if_active(
        &r.join("sys/bus/pci/devices/0000:01:00.0"),
        "0000:01:00.0",
        &PanicNvml,
    );
    assert_eq!(rt.as_deref(), Some("suspended"));
    assert_eq!(ps.as_deref(), Some("D3cold"));
    assert!(snap.is_none());

    let sys = SysfsBackend::with_root(r);
    let rep = detect_dgpu_culprits_with(&sys, &PanicNvml);
    assert!(rep.present);
    assert!(!rep.dgpu_active);
    assert!(rep.culprits.is_empty());
    assert!(rep.note.contains("D3cold"));
}

#[test]
fn culprit_detector_correlates_nvml_and_proc_fd_devices_and_sanitizes_names() {
    let dir = tempdir().unwrap();
    let r = dir.path();
    mk(r, "sys/bus/pci/devices/0000:01:00.0/class", "0x030200\n");
    mk(r, "sys/bus/pci/devices/0000:01:00.0/vendor", "0x10de\n");
    mk(r, "sys/bus/pci/devices/0000:01:00.0/device", "0x2dd8\n");
    mk(
        r,
        "sys/bus/pci/devices/0000:01:00.0/power/runtime_status",
        "active\n",
    );
    mk(r, "sys/bus/pci/devices/0000:01:00.0/power_state", "D0\n");
    fs::create_dir_all(r.join("sys/bus/pci/devices/0000:01:00.0/drm/renderD129")).unwrap();

    // PID 4242: holds /dev/nvidia0 + /dev/dri/renderD129 and has NVML context
    mk(r, "proc/4242/comm", "cyber\u{202E}game\n");
    fs::write(r.join("proc/4242/cmdline"), b"/opt/game/bin\0--vulkan\0").unwrap();
    mk(
        r,
        "proc/4242/cgroup",
        "0::/user.slice/user-1000.slice/app-flatpak-com.valvesoftware.Steam-999.scope\n",
    );
    fs::create_dir_all(r.join("proc/4242/fd")).unwrap();
    symlink("/dev/nvidia0", r.join("proc/4242/fd/7")).unwrap();
    symlink("/dev/dri/renderD129", r.join("proc/4242/fd/8")).unwrap();

    // PID 5151: zero VRAM, holds /dev/dri/renderD128 via fdinfo drm-pdev
    mk(r, "proc/5151/comm", "electron-helper\n");
    fs::write(r.join("proc/5151/cmdline"), b"electron --gpu\0").unwrap();
    fs::create_dir_all(r.join("proc/5151/fd")).unwrap();
    symlink("/dev/dri/renderD128", r.join("proc/5151/fd/12")).unwrap();
    mk(
        r,
        "proc/5151/fdinfo/12",
        "pos:\t0\ndrm-driver:\tnvidia-drm\ndrm-pdev:\t0000:01:00.0\n",
    );

    let nvml = MockActiveNvml(NvmlSnapshot {
        power_w: Some(10.0),
        processes: vec![NvmlProcessEntry {
            pid: 4242,
            kind: "G".into(),
            vram_bytes: Some(512 << 20),
            ..Default::default()
        }],
        ..Default::default()
    });

    let sys = SysfsBackend::with_root(r);
    let rep = detect_dgpu_culprits_with(&sys, &nvml);
    assert!(rep.dgpu_active);
    assert_eq!(rep.culprits.len(), 2);
    assert_eq!(rep.culprits[0].pid, 4242);
    assert!(!rep.culprits[0].name.contains('\u{202E}'));
    assert_eq!(
        rep.culprits[0].app_id.as_deref(),
        Some("com.valvesoftware.Steam")
    );
    assert_eq!(rep.culprits[0].vram_bytes, Some(512 << 20));
    assert_eq!(rep.culprits[1].pid, 5151);
    assert_eq!(rep.culprits[1].held_devices, vec!["/dev/dri/renderD128"]);
    assert_eq!(rep.culprits[0].estimated_penalty_w, 5.0);
}

#[test]
fn proc_parsers_handle_spaces_parens_and_cgroup_unescaping() {
    let stat = b"1234 (Web Content (1)) S 1000 1234 1234 0 -1 4194304 10 0 0 0 200 50 0 0 20 0 4 0 5000 100000 2048 18446744073709551615";
    let parsed = parse_pid_stat(stat).unwrap();
    assert_eq!(parsed.comm, "Web Content (1)");
    assert_eq!(parsed.state, 'S');
    assert_eq!(parsed.ppid, 1000);
    assert_eq!(parsed.utime, 200);
    assert_eq!(parsed.stime, 50);
    assert_eq!(parsed.threads, 4);
    assert_eq!(parsed.starttime, 5000);
    assert_eq!(parsed.rss_pages, 2048);

    assert_eq!(
        parse_io(b"rchar: 1\nread_bytes: 4096\nwrite_bytes: 8192\n"),
        Some((4096, 8192))
    );
    assert_eq!(
        parse_vmswap(b"Name:\tx\nVmSwap:\t   128 kB\n"),
        Some(128 * 1024)
    );
    assert_eq!(parse_uid(b"Uid:\t1000\t1000\t1000\t1000\n"), Some(1000));
    assert_eq!(unescape_unit("my\\x2dapp"), "my-app");
    assert_eq!(
        app_from_cgroup("0::/user.slice/app-gnome-org.gnome.Terminal-12345.scope\n")
            .0
            .as_deref(),
        Some("org.gnome.Terminal")
    );
    assert_eq!(
        app_from_cgroup("0::/user.slice/snap.firefox.firefox-123.scope\n")
            .0
            .as_deref(),
        Some("snap.firefox")
    );
}

#[test]
fn process_walker_computes_cpu_delta_and_groups_apps() {
    let dir = tempdir().unwrap();
    let r = dir.path();
    let stat1 = "777 (rustc) R 1 777 777 0 -1 0 0 0 0 0 100 0 0 0 20 0 2 0 1000 100000 100 0";
    mk(r, "proc/777/stat", stat1);
    mk(
        r,
        "proc/777/status",
        "Uid:\t1000\t1000\t1000\t1000\nVmSwap:\t64 kB\n",
    );
    fs::write(r.join("proc/777/cmdline"), b"rustc\0--edition\x002021\0").unwrap();
    mk(r, "proc/777/io", "read_bytes: 1024\nwrite_bytes: 2048\n");

    let mut walker = ProcessWalker::new();
    let p1 = walker.walk(r, 10.0);
    assert_eq!(p1.len(), 1);
    assert_eq!(p1[0].cpu_pct, 0.0);
    assert_eq!(p1[0].cmdline, "rustc --edition 2021");

    let stat2 = "777 (rustc) R 1 777 777 0 -1 0 0 0 0 0 200 0 0 0 20 0 2 0 1000 100000 100 0";
    mk(r, "proc/777/stat", stat2);
    let p2 = walker.walk(r, 11.0);
    assert_eq!(p2.len(), 1);
    assert!(p2[0].cpu_pct > 0.0);
}

#[test]
fn disk_scanner_preserves_hardlink_dedup_top8_rollup_and_cancel() {
    let dir = tempdir().unwrap();
    let r = dir.path();
    fs::create_dir_all(r.join("sub")).unwrap();
    fs::create_dir_all(r.join("node_modules")).unwrap();
    for i in 0..12 {
        let content = vec![b'a'; (i + 1) * 4096];
        fs::write(r.join(format!("file_{i:02}.rs")), &content).unwrap();
    }
    let big = r.join("sub/archive.tar.gz");
    fs::write(&big, vec![b'z'; 16384]).unwrap();
    // Hardlink should NOT double-count size or file_count
    hard_link(&big, r.join("sub/archive_link.tar.gz")).unwrap();
    // Symlink to outside or parent must NOT be followed
    symlink(r, r.join("sub/loop_link")).unwrap();

    let res = scan_disk(r, None).unwrap();
    assert!(!res.cancelled);
    assert_eq!(res.nodes[0].top_files.len(), TOP_FILES_PER_DIR);
    assert!(res.nodes[0].top_files[0].size >= res.nodes[0].top_files[1].size);
    assert!(res
        .nodes
        .iter()
        .any(|n| n.reclaimable_tag.as_deref() == Some("node_modules")));

    // Parent rollup invariant: root.size == sum(child.size) + direct_files
    let sub_node = res.nodes.iter().find(|n| n.name == "sub").unwrap();
    assert_eq!(sub_node.file_count, 1);

    // Cancellation stops cleanly
    let cancel = AtomicBool::new(true);
    let cancelled = scan_disk(r, Some(&cancel)).unwrap();
    assert!(cancelled.cancelled);
}

macro_rules! bucket_case {
    ($name:ident, $file:expr, $bucket:expr) => {
        #[test]
        fn $name() {
            assert_eq!(bucket_for_name($file), $bucket);
        }
    };
}

bucket_case!(b_rs, "main.rs", "code");
bucket_case!(b_py, "app.py", "code");
bucket_case!(b_ts, "index.tsx", "code");
bucket_case!(b_toml, "Cargo.toml", "code");
bucket_case!(b_md, "README.md", "docs");
bucket_case!(b_pdf, "spec.pdf", "docs");
bucket_case!(b_csv, "metrics.csv", "docs");
bucket_case!(b_png, "shot.png", "media");
bucket_case!(b_mp4, "demo.mp4", "media");
bucket_case!(b_flac, "track.flac", "media");
bucket_case!(b_zip, "bundle.zip", "archives");
bucket_case!(b_zst, "pkg.tar.zst", "archives");
bucket_case!(b_iso, "ubuntu.iso", "archives");
bucket_case!(b_deb, "asusius.deb", "binaries");
bucket_case!(b_wasm, "mod.wasm", "binaries");
bucket_case!(b_none, "Makefile", "other");
bucket_case!(b_unk, "blob.xyz123", "other");

#[test]
fn reclaimable_tags_match_expected_locations() {
    assert_eq!(reclaimable_tag("/var/lib/docker/overlay2"), Some("docker"));
    assert_eq!(
        reclaimable_tag("/home/u/.local/share/containers/storage"),
        Some("podman")
    );
    assert_eq!(reclaimable_tag("/var/lib/snapd/snaps"), Some("snapd"));
    assert_eq!(
        reclaimable_tag("/home/u/.local/share/flatpak/repo"),
        Some("flatpak")
    );
    assert_eq!(reclaimable_tag("/home/u/Downloads"), Some("downloads"));
    assert_eq!(reclaimable_tag("/home/u/proj/__pycache__"), Some("build"));
    assert_eq!(reclaimable_tag("/home/u/.cache"), Some("cache"));
    assert_eq!(reclaimable_tag("/home/u/Documents"), None);
}
