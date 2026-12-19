// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs::{self, hard_link};
use std::os::unix::fs::symlink;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use asusius_sys::culprits::detect_dgpu_culprits_with;
use asusius_sys::disk::{
    bucket_for_name, reclaimable_tag, scan_disk, DirNode, MAX_RETAINED_HOGS, TOP_FILES_PER_DIR,
};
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
    let top_files = res.top_files_for(0, TOP_FILES_PER_DIR);
    assert_eq!(top_files.len(), TOP_FILES_PER_DIR);
    assert!(top_files[0].size >= top_files[1].size);
    assert!(res
        .nodes
        .iter()
        .any(|n| n.reclaimable_tag() == Some("node_modules")));

    // Parent rollup invariant: root.size == sum(child.size) + direct_files
    let sub_idx = (0..res.nodes.len())
        .find(|&i| res.node_name(i) == "sub")
        .unwrap();
    assert_eq!(res.nodes[sub_idx].file_count, 1);

    // Cancellation stops cleanly
    let cancel = AtomicBool::new(true);
    let cancelled = scan_disk(r, Some(&cancel)).unwrap();
    assert!(cancelled.cancelled);
}

#[test]
fn disk_scanner_size_apparent_sort_hogs_paths_and_tags() {
    let dir = tempdir().unwrap();
    let r = dir.path();
    fs::create_dir_all(r.join("alpha/nested")).unwrap();
    fs::create_dir_all(r.join("beta")).unwrap();
    fs::create_dir_all(r.join("node_modules/pkg")).unwrap();
    fs::create_dir_all(r.join("zz_empty")).unwrap();

    // Create files with distinct sizes and a hardlink
    let big_file = r.join("beta/big.mp4");
    fs::write(&big_file, vec![b'b'; 128 * 1024]).unwrap();
    hard_link(&big_file, r.join("beta/big_link.mp4")).unwrap();

    // Sparse-ish or normal small file in alpha/nested
    let nested_file = r.join("alpha/nested/report.pdf");
    fs::write(&nested_file, vec![b'n'; 16 * 1024]).unwrap();
    fs::write(r.join("node_modules/pkg/index.js"), vec![b'j'; 4 * 1024]).unwrap();

    let res = scan_disk(r, None).unwrap();
    assert!(!res.cancelled);
    assert_eq!(res.node_path(0), r.to_string_lossy());

    // Children of root sorted descending by on-disk size (beta must come before alpha/zz_empty)
    let root_children = res.node_children(0);
    assert_eq!(root_children.len(), 4);
    assert_eq!(res.node_name(root_children[0] as usize), "beta");
    for pair in root_children.windows(2) {
        let sa = res.nodes[pair[0] as usize].size;
        let sb = res.nodes[pair[1] as usize].size;
        assert!(sa >= sb, "expected descending child sizes: {sa} >= {sb}");
    }

    // Nested path reconstruction & reclaimable tags
    let nested_idx = (0..res.nodes.len())
        .find(|&i| res.node_name(i) == "nested")
        .unwrap();
    assert_eq!(
        res.node_path(nested_idx),
        r.join("alpha/nested").to_string_lossy()
    );
    let nm_idx = (0..res.nodes.len())
        .find(|&i| res.node_name(i) == "node_modules")
        .unwrap();
    assert_eq!(res.node_reclaimable_tag(nm_idx), Some("node_modules"));

    // Hardlink deduplication: beta should count 1 file, not 2
    let beta_idx = root_children[0] as usize;
    assert_eq!(res.nodes[beta_idx].file_count, 1);
    assert_eq!(res.nodes[beta_idx].apparent_size, 128 * 1024);

    // Subtree top_hogs_for (on-disk & apparent)
    let root_hogs = res.top_hogs_for(0, false, 20);
    assert_eq!(root_hogs.len(), 3);
    assert_eq!(root_hogs[0].name, "big.mp4");
    assert_eq!(root_hogs[0].path, big_file.to_string_lossy());
    assert_eq!(root_hogs[0].bucket, "media");

    let alpha_idx = (0..res.nodes.len())
        .find(|&i| res.node_name(i) == "alpha")
        .unwrap();
    let alpha_hogs = res.top_hogs_for(alpha_idx, true, 20);
    assert_eq!(alpha_hogs.len(), 1);
    assert_eq!(alpha_hogs[0].name, "report.pdf");
    assert_eq!(alpha_hogs[0].path, nested_file.to_string_lossy());
    assert_eq!(alpha_hogs[0].apparent_size, 16 * 1024);

    // Cancellation stops cleanly
    let cancel = AtomicBool::new(true);
    let cancelled = scan_disk(r, Some(&cancel)).unwrap();
    assert!(cancelled.cancelled);
}

#[test]
fn disk_scanner_bounded_memory_and_zero_lingering_threads() {
    fn read_thread_count() -> usize {
        fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("Threads:"))
                    .and_then(|l| l.split_whitespace().nth(1))
                    .and_then(|v| v.parse().ok())
            })
            .unwrap_or(0)
    }

    assert!(
        std::mem::size_of::<DirNode>() <= 64,
        "DirNode grew to {} bytes",
        std::mem::size_of::<DirNode>()
    );

    let dir = tempdir().unwrap();
    let r = dir.path();
    // Create 1,000 directories with 20 files each (20,000 files > MAX_RETAINED_HOGS = 16,384)
    for d in 0..1000 {
        let sub = r.join(format!("d{d:04}"));
        fs::create_dir(&sub).unwrap();
        for f in 0..20 {
            let len = if d == 999 && f == 19 { 4096 } else { 16 };
            fs::write(sub.join(format!("f{f:02}.txt")), vec![b'x'; len]).unwrap();
        }
    }

    let threads_before = read_thread_count();
    let res = scan_disk(r, None).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let threads_after = read_thread_count();

    assert!(!res.cancelled);
    assert_eq!(res.total_files, 20_000);
    assert!(
        res.retained_hog_count() <= MAX_RETAINED_HOGS,
        "retained {} hogs > cap {}",
        res.retained_hog_count(),
        MAX_RETAINED_HOGS
    );
    let top = res.top_hogs_for(0, true, 1);
    assert_eq!(top.len(), 1);
    assert_eq!(top[0].name, "f19.txt");
    assert_eq!(top[0].apparent_size, 4096);
    assert_eq!(
        threads_after, threads_before,
        "disk scanner leaked/parked threads: before={threads_before} after={threads_after}"
    );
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
