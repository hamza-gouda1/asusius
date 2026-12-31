// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use asusius_core::ipc::{IpcOp, IpcRequest, IpcResponse};
use asusius_sys::disk::scan_disk_with_progress;
use asusius_sys::nvml::{
    DgpuStateMachine, DgpuStateOutput, IpcNvmlProvider, NvidiaSmiFallbackProvider, NvmlProvider,
    NvmlSnapshot, DGPU_IDLE_BACKOFF_S, DGPU_IDLE_SAMPLES,
};
use asusius_sys::pci::{format_pci_gpu_name, parse_pci_id_hex, parse_pci_ids_text};
use asusius_sys::procs::{
    inspect_process, parse_statm, recover_full_proc_name, signal_process_safe,
    verify_process_ownership_and_start,
};
use asusius_sys::sampler::{TelemetrySampler, TelemetrySnapshot};
use asusius_sys::sysfs::SysfsBackend;
use asusius_sys::updates_runner::{
    check_system_source, classify_apt_blocker, classify_package_kind, item_is_waiting,
    parse_apt_policy_phased, parse_apt_sim_output, parse_dnf_check_update, parse_dpkg_holds,
    parse_flatpak_list, parse_flatpak_remote_ls, parse_flatpak_size, parse_fwupd_json,
    parse_pacman_qu, AptBlockerFacts, UpdateRunRecord,
};
use asusius_sys::upower::{classify_upower_device, PowerDeviceKind};
use serde_json::json;
use tempfile::tempdir;

#[test]
fn apt_sim_blockers_holds_phased_and_packagekit_deps_parse_accurately() {
    let dpkg_status = "\
Package: linux-image-generic
Status: hold ok installed

Package: mesa-vulkan-drivers
Status: install ok installed
";
    let holds = parse_dpkg_holds(dpkg_status);
    assert!(holds.contains("linux-image-generic"));
    assert!(!holds.contains("mesa-vulkan-drivers"));

    let safe = BTreeSet::from(["mesa-vulkan-drivers".to_string()]);
    let sim = "\
The following packages have been kept back:
  nvidia-driver-570
The following NEW packages will be installed:
  linux-headers-6.17.0-14-generic
The following packages will be upgraded:
  mesa-vulkan-drivers linux-image-generic
Inst mesa-vulkan-drivers [25.0.0] (25.0.1 Ubuntu:24.04/noble-updates [amd64])
Inst linux-headers-6.17.0-14-generic [6.17.0-12.12] (6.17.0-14.14 Ubuntu:24.04/noble-security [amd64])
Inst linux-image-generic [6.17.0-12] (6.17.0-14 Ubuntu:24.04/noble-updates [amd64])
";
    let items = parse_apt_sim_output(sim, &holds, Some(&safe));
    let mesa = items
        .iter()
        .find(|i| i.name == "mesa-vulkan-drivers")
        .unwrap();
    assert_eq!(mesa.apply_method, "packagekit");
    assert_eq!(mesa.current.as_deref(), Some("25.0.0"));
    assert_eq!(mesa.available.as_deref(), Some("25.0.1"));
    assert_eq!(mesa.kind, "package");

    let hdr = items
        .iter()
        .find(|i| i.name == "linux-headers-6.17.0-14-generic")
        .unwrap();
    assert!(hdr.security);
    assert_eq!(hdr.kind, "kernel");

    let held = items
        .iter()
        .find(|i| i.name == "linux-image-generic")
        .unwrap();
    assert_eq!(held.extra.get("held").and_then(|v| v.as_bool()), Some(true));
    assert!(item_is_waiting(held));

    let phased = parse_apt_policy_phased(
        "curl:\n  Installed: 8.5\n  Candidate: 8.6 (phased 30%)\n  Version table:\n",
    );
    assert_eq!(phased.get("curl").copied(), Some(30));

    let blocker = classify_apt_blocker(
        "foo",
        &AptBlockerFacts {
            kept_back: true,
            phased_pct: Some(25),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        blocker.get("blocker").and_then(|v| v.as_str()),
        Some("phased")
    );
    assert!(classify_package_kind("nvidia-dkms-570").1);
}

#[test]
fn flatpak_fwupd_dnf_pacman_and_system_parsers_work_accurately() {
    assert_eq!(parse_flatpak_size("12.5 MB"), Some(12_500_000));
    let installed = parse_flatpak_list("org.mozilla.firefox\t134.0\tstable\tx86_64\tsystem\n");
    let fp = parse_flatpak_remote_ls(
        "org.mozilla.firefox\t135.0\tstable\tx86_64\tflathub\t21.0 MB\n",
        "system",
        &installed,
    );
    assert_eq!(fp.len(), 1);
    assert_eq!(fp[0].current.as_deref(), Some("134.0"));
    assert_eq!(fp[0].available.as_deref(), Some("135.0"));
    assert_eq!(fp[0].apply_method, "flatpak-system");

    let fw_json = r#"{
      "Devices": [
        {
          "DeviceId": "uefi-1",
          "Name": "System Firmware",
          "Version": "306",
          "Plugin": "uefi_capsule",
          "Releases": [
            {
              "Version": "308",
              "Summary": "BIOS security update (CVE-2025-1234)",
              "Flags": ["require-ac"],
              "Uri": "https://fwupd.org/downloads/bios308.cab"
            }
          ]
        }
      ]
    }"#;
    let fw = parse_fwupd_json(fw_json).unwrap();
    assert_eq!(fw.len(), 1);
    assert_eq!(fw[0].source, "fwupd");
    assert_eq!(
        fw[0].extra.get("require_ac").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        fw[0].extra.get("bios").and_then(|v| v.as_bool()),
        Some(true)
    );

    let dnf = parse_dnf_check_update("mesa-dri-drivers.x86_64   25.0.1-1.fc42   updates\n");
    assert_eq!(dnf.len(), 1);
    assert_eq!(dnf[0].available.as_deref(), Some("25.0.1-1.fc42"));

    let pac = parse_pacman_qu("linux 6.14.1.arch1-1 -> 6.14.2.arch1-1\n");
    assert_eq!(pac.len(), 1);
    assert_eq!(pac[0].current.as_deref(), Some("6.14.1.arch1-1"));
    assert_eq!(pac[0].available.as_deref(), Some("6.14.2.arch1-1"));

    let td = tempdir().unwrap();
    fs::create_dir_all(td.path().join("var/run")).unwrap();
    fs::write(
        td.path().join("var/run/reboot-required"),
        "*** System restart required ***\n",
    )
    .unwrap();
    fs::write(
        td.path().join("var/run/reboot-required.pkgs"),
        "linux-image-6.17\n",
    )
    .unwrap();
    let sys_res = check_system_source(td.path(), Some("6.17.0-generic"));
    assert!(sys_res.items.iter().any(|i| i.apply_method == "reboot"));

    let legacy_rec: UpdateRunRecord =
        serde_json::from_str(r#"{"start": 100.0, "end": 120.0, "trigger": "manual", "items": []}"#)
            .unwrap();
    assert_eq!(legacy_rec.started_ts, 100.0);
    assert_eq!(legacy_rec.finished_ts, 120.0);
}

#[test]
fn pci_ids_parser_extracts_vendor_and_device_names() {
    let txt = "\
10de  NVIDIA Corporation
\t2d18  GB207M [GeForce RTX 5050 Max-Q / Mobile]
8086  Intel Corporation
\ta788  Raptor Lake-S UHD Graphics
";
    assert_eq!(parse_pci_id_hex("0x10de"), Some(0x10de));
    assert_eq!(parse_pci_id_hex("0x2d18"), Some(0x2d18));
    let map = parse_pci_ids_text(txt);
    assert_eq!(
        format_pci_gpu_name(
            map.get(&(0x10de, None)).map(String::as_str),
            map.get(&(0x10de, Some(0x2d18))).map(String::as_str)
        )
        .as_deref(),
        Some("NVIDIA GeForce RTX 5050 Max-Q / Mobile")
    );
}

#[test]
fn dgpu_state_machine_respects_d3cold_lost_unsupported_and_ipc_non_fallback() {
    let td = tempdir().unwrap();
    let pci = td.path().join("pci0000:01:00.0");
    fs::create_dir_all(pci.join("power")).unwrap();

    fs::write(pci.join("power/runtime_status"), "suspended\n").unwrap();
    fs::write(pci.join("power_state"), "D3cold\n").unwrap();
    let mut sm = DgpuStateMachine::with_probes(false);
    let out1 = sm.sample(&pci, "0000:01:00.0", 10.0);
    assert_eq!(out1.state_label, "suspended");
    assert!(!out1.active);

    fs::write(pci.join("power/runtime_status"), "error\n").unwrap();
    let out2 = sm.sample(&pci, "0000:01:00.0", 11.0);
    assert_eq!(out2.state_label, "lost");
    assert!(!out2.active);

    fs::write(pci.join("power/runtime_status"), "unsupported\n").unwrap();
    let out3 = sm.sample(&pci, "0000:01:00.0", 12.0);
    assert_eq!(out3.state_label, "unsupported");
    assert!(!out3.active);

    // Mock Unix socket answering IpcOp::DgpuSample with idle-released snapshot
    let sock_path = td.path().join("ipc.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let srv = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut line = String::new();
            let _ = BufReader::new(&stream).read_line(&mut line);
            let req: IpcRequest = serde_json::from_str(&line).unwrap();
            assert_eq!(req.op, IpcOp::DgpuSample);
            let out = DgpuStateOutput {
                state_label: "idle-released".into(),
                runtime_status: Some("active".into()),
                power_state: Some("D0".into()),
                active: true,
                snapshot: Some(NvmlSnapshot {
                    name: Some("RTX 5050".into()),
                    driver_version: Some("590.48.01".into()),
                    source: Some("idle-released".into()),
                    ..Default::default()
                }),
            };
            let resp = IpcResponse::ok(req.id, serde_json::to_value(out).unwrap());
            let _ = writeln!(stream, "{}", serde_json::to_string(&resp).unwrap());
        }
    });
    let prov = IpcNvmlProvider::new(sock_path, false);
    let snap = prov.query_active("0000:01:00.0").unwrap();
    assert_eq!(snap.source.as_deref(), Some("idle-released"));
    assert_eq!(snap.name.as_deref(), Some("RTX 5050"));
    assert_eq!(DGPU_IDLE_SAMPLES, 3);
    assert_eq!(DGPU_IDLE_BACKOFF_S, 30.0);
    let _ = srv.join();
}

#[test]
fn igpu_fdinfo_deduplicates_by_client_id_and_filters_drm_pdev() {
    let td = tempdir().unwrap();
    let r = td.path();
    let igpu = r.join("sys/bus/pci/devices/0000:00:02.0");
    fs::create_dir_all(igpu.join("drm/card1/gt/gt0")).unwrap();
    fs::write(igpu.join("class"), "0x030000\n").unwrap();
    fs::write(igpu.join("vendor"), "0x8086\n").unwrap();
    fs::write(igpu.join("device"), "0xa788\n").unwrap();
    fs::write(
        igpu.join("uevent"),
        "DRIVER=i915\nPCI_SLOT_NAME=0000:00:02.0\n",
    )
    .unwrap();
    fs::write(igpu.join("drm/card1/gt/gt0/rps_act_freq_mhz"), "400\n").unwrap();
    fs::write(igpu.join("drm/card1/gt/gt0/rps_cur_freq_mhz"), "700\n").unwrap();

    fs::create_dir_all(r.join("proc/4242/fdinfo")).unwrap();
    fs::write(r.join("proc/4242/comm"), "chromium\n").unwrap();
    fs::write(r.join("proc/stat"), "cpu 100 0 50 1000 0 0 0 0\n").unwrap();
    fs::write(r.join("proc/uptime"), "100.0 50.0\n").unwrap();

    // 4 duplicated FDs with identical drm-client-id on iGPU + 1 FD on dGPU (must be ignored)
    let fdinfo_igpu = "\
drm-driver:\ti915
drm-client-id:\t77
drm-pdev:\t0000:00:02.0
drm-engine-render:\t200000000 ns
";
    let fdinfo_dgpu = "\
drm-driver:\tnvidia-drm
drm-client-id:\t99
drm-pdev:\t0000:01:00.0
drm-engine-render:\t500000000 ns
";
    for fd in 10..14 {
        fs::write(r.join(format!("proc/4242/fdinfo/{fd}")), fdinfo_igpu).unwrap();
    }
    fs::write(r.join("proc/4242/fdinfo/19"), fdinfo_dgpu).unwrap();

    let sysfs = SysfsBackend::with_root(r);
    let mut sampler = TelemetrySampler::new(sysfs);
    let _s1: TelemetrySnapshot = sampler.sample(1.0, false, false);

    // Advance render-ns by 0.25s over 1.0s => should be 25% (NOT 4 * 25% = 100%)
    let fdinfo_igpu2 = "\
drm-driver:\ti915
drm-client-id:\t77
drm-pdev:\t0000:00:02.0
drm-engine-render:\t450000000 ns
";
    for fd in 10..14 {
        fs::write(r.join(format!("proc/4242/fdinfo/{fd}")), fdinfo_igpu2).unwrap();
    }
    let s2 = sampler.sample(2.0, false, false);
    let busy = s2.igpu.render_busy_pct.unwrap_or(0.0);
    assert!(
        (busy - 25.0).abs() < 2.0,
        "expected deduplicated ~25%, got {busy}"
    );
    assert_eq!(s2.igpu.client_count, 1);
    assert_eq!(s2.igpu.req_mhz, Some(700));
}

#[test]
fn proc_statm_name_recovery_uid_starttime_and_disk_scan_safety() {
    // 100 resident pages, 25 shared pages at 4096 bytes/page => 75*4096 private
    let (priv_b, sh_b) = parse_statm(b"200 100 25 10 0 50 0\n", 4096).unwrap();
    assert_eq!(priv_b, 75 * 4096);
    assert_eq!(sh_b, 25 * 4096);

    assert_eq!(
        recover_full_proc_name(
            "chromium-browse",
            Some("/usr/lib/chromium/chromium-browser")
        ),
        "chromium-browser"
    );

    let td = tempdir().unwrap();
    let r = td.path();
    let uid = rustix::process::getuid().as_raw();
    fs::create_dir_all(r.join("proc/5555")).unwrap();
    fs::write(
        r.join("proc/5555/stat"),
        "5555 (demo-worker-longname) S 1 5555 5555 0 -1 4194304 10 0 0 0 10 5 0 0 20 5 2 0 987654 100000 100 18446744073709551615\n",
    )
    .unwrap();
    fs::write(
        r.join("proc/5555/status"),
        format!("Name:\tdemo-worker\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n"),
    )
    .unwrap();
    fs::write(
        r.join("proc/5555/cmdline"),
        b"/opt/demo-worker-longname\0--flag\0",
    )
    .unwrap();
    fs::write(r.join("proc/5555/statm"), b"200 80 20 0 0 0 0\n").unwrap();
    fs::write(r.join("proc/uptime"), "100.0 0.0\n").unwrap();

    let det = inspect_process(r, 5555, Some(987654));
    assert!(det.alive && !det.reused);
    assert_eq!(det.name, "demo-worker-longname");
    assert_eq!(det.nice, 5);

    // Mismatched starttime rejects TOCTOU PID reuse
    let err = verify_process_ownership_and_start(r, 5555, Some(111111), 99999, uid).unwrap_err();
    assert!(err.contains("reused"));

    // Fake-mode signal succeeds without touching real kernel
    let ok_msg = signal_process_safe(r, 5555, Some(987654), false, true).unwrap();
    assert!(ok_msg.contains("Simulated SIGTERM"));

    // Disk scanner sorts children descending & captures top_hogs + reclaimable tags
    let disk_root = td.path().join("home");
    fs::create_dir_all(disk_root.join(".var/app/org.example")).unwrap();
    fs::create_dir_all(disk_root.join("big")).unwrap();
    fs::write(disk_root.join("big/video.mp4"), vec![0u8; 64_000]).unwrap();
    fs::write(
        disk_root.join(".var/app/org.example/cache.bin"),
        vec![0u8; 8_000],
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    let scan = scan_disk_with_progress(&disk_root, Some(&cancel), |_| {}).unwrap();
    assert_eq!(scan.node_name(scan.node_children(0)[0] as usize), "big");
    assert!(!scan.top_hogs_for(0, false, 20).is_empty());

    // UPower peripheral classification
    assert_eq!(
        classify_upower_device(2, false, "/org/freedesktop/UPower/devices/mouse_hidpp"),
        PowerDeviceKind::Peripheral
    );
    assert_eq!(
        classify_upower_device(2, true, "/org/freedesktop/UPower/devices/battery_BAT0"),
        PowerDeviceKind::Laptop
    );
    let _ = json!({});
    let _ = Duration::from_millis(1);
}

static FAKE_SMI_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn c5_nvidia_smi_fallback_times_out_and_reaps_stalled_child() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = FAKE_SMI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let td = tempdir().unwrap();
    let r = td.path();
    let pci = r.join("sys/bus/pci/devices/0000:01:00.0/power");
    fs::create_dir_all(&pci).unwrap();
    fs::write(pci.join("runtime_status"), "active\n").unwrap();

    let fake_smi = r.join("fake-nvidia-smi");
    fs::write(&fake_smi, "#!/bin/sh\nsleep 10\n").unwrap();
    fs::set_permissions(&fake_smi, fs::Permissions::from_mode(0o755)).unwrap();

    let prov = NvidiaSmiFallbackProvider::with_config(
        fake_smi.to_string_lossy().into_owned(),
        r,
        Duration::from_millis(150),
        0.0,
    );
    let t0 = std::time::Instant::now();
    let res = prov.query_active("0000:01:00.0");
    let elapsed = t0.elapsed();
    assert!(res.is_none(), "stalled nvidia-smi must return None");
    assert!(
        elapsed < Duration::from_millis(700),
        "timed-out nvidia-smi took {elapsed:?}"
    );
}

#[test]
fn c5_nvidia_smi_fallback_refuses_to_wake_suspended_pci_device() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = FAKE_SMI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let td = tempdir().unwrap();
    let r = td.path();
    let pci = r.join("sys/bus/pci/devices/0000:01:00.0/power");
    fs::create_dir_all(&pci).unwrap();
    fs::write(pci.join("runtime_status"), "suspended\n").unwrap();

    let marker = r.join("invoked");
    let fake_smi = r.join("fake-nvidia-smi");
    fs::write(
        &fake_smi,
        format!("#!/bin/sh\ntouch {}\nexit 0\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&fake_smi, fs::Permissions::from_mode(0o755)).unwrap();

    let prov = NvidiaSmiFallbackProvider::with_config(
        fake_smi.to_string_lossy().into_owned(),
        r,
        Duration::from_millis(500),
        0.0,
    );
    assert!(prov.query_active("0000:01:00.0").is_none());
    assert!(
        !marker.exists(),
        "suspended PCI device must never invoke nvidia-smi"
    );
}

#[test]
fn nvidia_smi_fallback_invalidates_cache_when_pci_suspends() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = FAKE_SMI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let td = tempdir().unwrap();
    let r = td.path();
    let pci = r.join("sys/bus/pci/devices/0000:01:00.0/power");
    fs::create_dir_all(&pci).unwrap();
    fs::write(pci.join("runtime_status"), "active\n").unwrap();

    let fake_smi = r.join("fake-nvidia-smi");
    fs::write(
        &fake_smi,
        "#!/bin/sh\necho 'Fake GPU, 570.00, 12, 5, 100, 8192, 48, 15.0, 100.0, 1200, P4, 6000, 2400, 0, 4, 8'\n",
    )
    .unwrap();
    fs::set_permissions(&fake_smi, fs::Permissions::from_mode(0o755)).unwrap();

    let prov = NvidiaSmiFallbackProvider::with_config(
        fake_smi.to_string_lossy().into_owned(),
        r,
        Duration::from_millis(500),
        10.0,
    );
    assert!(prov.query_active("0000:01:00.0").is_some());

    // Even inside the 10s cache window, suspending the dGPU must immediately drop the cached snapshot.
    fs::write(pci.join("runtime_status"), "suspended\n").unwrap();
    assert!(prov.query_active("0000:01:00.0").is_none());
}

#[test]
fn c5_ipc_nvml_provider_is_nonblocking_on_stalled_socket_and_avoids_duplicate_workers() {
    let td = tempdir().unwrap();
    let sock_path = td.path().join("stalled.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let keep_open = std::sync::Arc::new(AtomicBool::new(true));
    let keep_srv = std::sync::Arc::clone(&keep_open);
    let srv = std::thread::spawn(move || {
        // Hold accepted connection open without writing response to simulate stalled daemon.
        if let Ok((stream, _)) = listener.accept() {
            while keep_srv.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(20));
            }
            drop(stream);
        }
    });

    let prov = IpcNvmlProvider::new(sock_path, false);
    let t0 = std::time::Instant::now();
    let first = prov.query_active("0000:01:00.0");
    let d1 = t0.elapsed();
    assert!(first.is_none());
    assert!(
        d1 < Duration::from_millis(300),
        "first stalled query_active blocked for {d1:?}"
    );
    assert_eq!(prov.worker_spawn_count("0000:01:00.0"), 1);

    // Immediate repeated calls while worker is still waiting on 350ms socket timeout must not spawn duplicates.
    let t1 = std::time::Instant::now();
    let second = prov.query_active("0000:01:00.0");
    let d2 = t1.elapsed();
    assert!(second.is_none());
    assert!(
        d2 < Duration::from_millis(300),
        "second stalled query_active blocked for {d2:?}"
    );
    assert_eq!(prov.worker_spawn_count("0000:01:00.0"), 1);

    keep_open.store(false, std::sync::atomic::Ordering::Relaxed);
    let _ = srv.join();
}
