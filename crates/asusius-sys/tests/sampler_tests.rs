// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use asusius_sys::nvml::{NvmlProvider, NvmlSnapshot};
use asusius_sys::procs::ProcEntry;
use asusius_sys::sampler::{
    group_apps, AppMemoryTracker, FakeWorld, FakeWorldMode, MemHistory, MemHistorySlot,
    TelemetrySampler, APP_MEM_MAX_GROUPS,
};
use asusius_sys::sysfs::SysfsBackend;
use proptest::prelude::*;
use tempfile::tempdir;

#[derive(Debug)]
struct CountingNvml {
    calls: Arc<AtomicUsize>,
}

impl NvmlProvider for CountingNvml {
    fn query_active(&self, _pci_addr: &str) -> Option<NvmlSnapshot> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Some(NvmlSnapshot {
            name: Some("NVIDIA RTX 5050".into()),
            driver_version: Some("570.124".into()),
            util_pct: Some(42.0),
            mem_util_pct: Some(25.0),
            vram_used_bytes: Some(1_073_741_824),
            vram_total_bytes: Some(8_589_934_592),
            gr_mhz: Some(1800),
            mem_mhz: Some(7000),
            temp_c: Some(61.0),
            power_w: Some(45.5),
            pstate: Some(0),
            enc_util_pct: Some(5.0),
            dec_util_pct: Some(3.0),
            power_limit_w: Some(100.0),
            processes: Vec::new(),
            ..Default::default()
        })
    }
}

fn write_f(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    if let Some(par) = p.parent() {
        fs::create_dir_all(par).unwrap();
    }
    fs::write(p, body).unwrap();
}

fn setup_fake_telemetry_tree(root: &Path, dgpu_status: &str) {
    write_f(
        root,
        "proc/cpuinfo",
        "processor\t: 0\nmodel name\t: Intel Core i7-14650HX\ncore id\t\t: 0\n\
         processor\t: 1\nmodel name\t: Intel Core i7-14650HX\ncore id\t\t: 1\n",
    );
    write_f(
        root,
        "proc/stat",
        "cpu  1000 0 200 8800 50 0 0 0\n\
         cpu0 500 0 100 4400 25 0 0 0\n\
         cpu1 500 0 100 4400 25 0 0 0\n",
    );
    write_f(root, "proc/loadavg", "1.25 0.90 0.75 2/320 1234\n");
    write_f(root, "proc/uptime", "7200.5 24000.0\n");
    write_f(
        root,
        "proc/meminfo",
        "MemTotal:       16384000 kB\n\
         MemAvailable:   10240000 kB\n\
         Active(anon):    4096000 kB\n\
         Active(file):    2048000 kB\n\
         Buffers:          256000 kB\n\
         Cached:          3072000 kB\n\
         Slab:             512000 kB\n\
         SwapTotal:       8192000 kB\n\
         SwapFree:        8000000 kB\n",
    );
    write_f(
        root,
        "proc/pressure/memory",
        "some avg10=0.45 avg60=0.20 avg300=0.10 total=100\n\
         full avg10=0.05 avg60=0.01 avg300=0.00 total=10\n",
    );
    write_f(root, "proc/vmstat", "pswpin 100\npswpout 200\n");
    write_f(
        root,
        "sys/block/zram0/mm_stat",
        "10485760 2621440 4194304 0 4194304 0 0 0 0\n",
    );

    write_f(
        root,
        "sys/devices/system/cpu/cpu0/cache/index0/level",
        "1\n",
    );
    write_f(
        root,
        "sys/devices/system/cpu/cpu0/cache/index0/type",
        "Data\n",
    );
    write_f(
        root,
        "sys/devices/system/cpu/cpu0/cache/index0/size",
        "48K\n",
    );
    write_f(
        root,
        "sys/devices/system/cpu/cpu0/cache/index3/level",
        "3\n",
    );
    write_f(
        root,
        "sys/devices/system/cpu/cpu0/cache/index3/type",
        "Unified\n",
    );
    write_f(
        root,
        "sys/devices/system/cpu/cpu0/cache/index3/size",
        "30720K\n",
    );

    write_f(
        root,
        "sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq",
        "2400000\n",
    );
    write_f(
        root,
        "sys/devices/system/cpu/cpu1/cpufreq/scaling_cur_freq",
        "2600000\n",
    );
    write_f(
        root,
        "sys/devices/system/cpu/cpufreq/policy0/scaling_governor",
        "powersave\n",
    );
    write_f(
        root,
        "sys/devices/system/cpu/cpufreq/policy0/energy_performance_preference",
        "balance_performance\n",
    );
    write_f(root, "sys/devices/system/cpu/intel_pstate/no_turbo", "0\n");
    write_f(
        root,
        "sys/class/powercap/intel-rapl:0/energy_uj",
        "100000000\n",
    );

    // Hardware monitors
    write_f(root, "sys/class/hwmon/hwmon0/name", "coretemp\n");
    write_f(root, "sys/class/hwmon/hwmon0/temp1_input", "55000\n");
    write_f(root, "sys/class/hwmon/hwmon0/temp1_label", "Package id 0\n");
    write_f(root, "sys/class/hwmon/hwmon1/name", "asus\n");
    write_f(root, "sys/class/hwmon/hwmon1/fan1_input", "2200\n");
    write_f(root, "sys/class/hwmon/hwmon1/fan1_label", "cpu_fan\n");
    write_f(root, "sys/class/hwmon/hwmon1/fan2_input", "2100\n");
    write_f(root, "sys/class/hwmon/hwmon1/fan2_label", "gpu_fan\n");
    write_f(root, "sys/class/hwmon/hwmon2/name", "nvme\n");
    write_f(root, "sys/class/hwmon/hwmon2/temp1_input", "39000\n");

    // iGPU + dGPU PCI devices
    write_f(root, "sys/bus/pci/devices/0000:00:02.0/class", "0x030000\n");
    write_f(root, "sys/bus/pci/devices/0000:00:02.0/vendor", "0x8086\n");
    write_f(root, "sys/bus/pci/devices/0000:00:02.0/device", "0xa78b\n");
    write_f(
        root,
        "sys/bus/pci/devices/0000:00:02.0/drm/card1/gt_act_freq_mhz",
        "450\n",
    );
    write_f(
        root,
        "sys/bus/pci/devices/0000:00:02.0/drm/card1/gt_cur_freq_mhz",
        "600\n",
    );
    write_f(
        root,
        "sys/bus/pci/devices/0000:00:02.0/drm/card1/gt/gt0/rc6_residency_ms",
        "1000\n",
    );

    write_f(root, "sys/bus/pci/devices/0000:01:00.0/class", "0x030000\n");
    write_f(root, "sys/bus/pci/devices/0000:01:00.0/vendor", "0x10de\n");
    write_f(root, "sys/bus/pci/devices/0000:01:00.0/device", "0x2dd5\n");
    write_f(
        root,
        "sys/bus/pci/devices/0000:01:00.0/power/runtime_status",
        dgpu_status,
    );
    write_f(
        root,
        "sys/bus/pci/devices/0000:01:00.0/power_state",
        if dgpu_status == "active" {
            "D0\n"
        } else {
            "D3cold\n"
        },
    );

    // DRM client fdinfo
    write_f(root, "proc/1460/comm", "gnome-shell\n");
    write_f(
        root,
        "proc/1460/fdinfo/12",
        "pos:\t0\ndrm-driver:\ti915\ndrm-engine-render:\t100000000 ns\n",
    );

    // Disk + mount + net
    write_f(
        root,
        "proc/diskstats",
        " 259       0 nvme0n1 100 0 2000 100 50 0 1000 100 0 500 200\n\
         259       1 nvme0n1p1 10 0 200 10 5 0 100 10 0 50 20\n\
           7       0 loop0 1 0 10 0 0 0 0 0 0 0 0\n",
    );
    write_f(
        root,
        "sys/class/block/nvme0n1/device/model",
        "WD PC SN5000S\n",
    );
    write_f(root, "proc/mounts", "/dev/nvme0n1p5 / ext4 rw 0 0\n");
    write_f(
        root,
        "proc/net/dev",
        "Inter-|   Receive                                                |  Transmit\n\
         face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets\n\
            lo: 1000 10 0 0 0 0 0 0 1000 10 0 0 0 0 0 0\n\
          wlp0: 1000000 100 0 0 0 0 0 0 200000 50 0 0 0 0 0 0\n\
          veth1: 5000 5 0 0 0 0 0 0 5000 5 0 0 0 0 0 0\n",
    );
    write_f(
        root,
        "proc/net/wireless",
        "Inter-| sta-|   Quality        |   Discarded packets\n\
         face | tus | link level noise |  nwid\n\
          wlp0: 0000   55.  -55.  -256        0\n",
    );
    write_f(root, "sys/class/net/wlp0/operstate", "up\n");
    write_f(root, "sys/class/power_supply/BAT1/type", "Battery\n");
    write_f(root, "sys/class/power_supply/BAT1/capacity", "80\n");
    write_f(root, "sys/class/power_supply/BAT1/status", "Discharging\n");
    write_f(root, "sys/class/power_supply/BAT1/power_now", "15000000\n");
    write_f(
        root,
        "sys/class/power_supply/BAT1/voltage_now",
        "15600000\n",
    );
    write_f(
        root,
        "sys/class/power_supply/BAT1/charge_control_end_threshold",
        "80\n",
    );
}

#[test]
fn telemetry_sampler_d3cold_gate_deltas_and_eviction() {
    let dir = tempdir().unwrap();
    let r = dir.path();
    setup_fake_telemetry_tree(r, "suspended");

    let nvml_calls = Arc::new(AtomicUsize::new(0));
    let shutdown_calls = Arc::new(AtomicUsize::new(0));
    let mut sampler = TelemetrySampler::with_nvml(
        SysfsBackend::with_root(r),
        Box::new(CountingNvml {
            calls: Arc::clone(&nvml_calls),
        }),
        Some(Box::new({
            let s = Arc::clone(&shutdown_calls);
            move || {
                s.fetch_add(1, Ordering::SeqCst);
            }
        })),
    );

    let info = sampler.read_static_info();
    assert_eq!(info.cpu_cores_logical, 2);
    assert_eq!(info.cpu_cores_physical, 2);
    assert!(info
        .cpu_caches
        .iter()
        .any(|c| c.level == 3 && c.size_kb == 30720));

    let s1 = sampler.sample(1000.0, false, true);
    assert_eq!(
        nvml_calls.load(Ordering::SeqCst),
        0,
        "D3cold never queries NVML"
    );
    assert!(shutdown_calls.load(Ordering::SeqCst) >= 1);
    assert!(!s1.dgpu.active);
    assert!(s1.mem.swap_in_pages_s.is_none());
    assert_eq!(s1.disks.len(), 1);
    assert_eq!(s1.disks[0].name, "nvme0n1");
    assert_eq!(sampler.cached_net_ifaces(), 2);

    // Advance counters at t=1002 with want_vmstat=true and dGPU active; drop veth1
    write_f(
        r,
        "proc/stat",
        "cpu  1600 0 300 9050 100 0 0 0\n\
         cpu0 800 0 150 4525 50 0 0 0\n\
         cpu1 800 0 150 4525 50 0 0 0\n",
    );
    write_f(
        r,
        "sys/class/powercap/intel-rapl:0/energy_uj",
        "140000000\n",
    );
    write_f(r, "proc/vmstat", "pswpin 100\npswpout 200\n");
    let _ = sampler.sample(1001.0, true, false); // seeds vmstat baseline

    write_f(r, "proc/vmstat", "pswpin 120\npswpout 280\n");
    write_f(
        r,
        "sys/class/powercap/intel-rapl:0/energy_uj",
        "180000000\n",
    );
    write_f(
        r,
        "sys/bus/pci/devices/0000:01:00.0/power/runtime_status",
        "active\n",
    );
    write_f(
        r,
        "sys/bus/pci/devices/0000:00:02.0/drm/card1/gt/gt0/rc6_residency_ms",
        "1500\n",
    );
    write_f(
        r,
        "proc/1460/fdinfo/12",
        "pos:\t0\ndrm-driver:\ti915\ndrm-engine-render:\t300000000 ns\n",
    );
    write_f(
        r,
        "proc/diskstats",
        " 259       0 nvme0n1 120 0 6000 200 70 0 3000 200 0 1000 400\n",
    );
    write_f(
        r,
        "proc/net/dev",
        "Inter-|   Receive |  Transmit\n\
         face |bytes    packets\n\
          wlp0: 3000000 200 0 0 0 0 0 0 600000 100 0 0 0 0 0 0\n",
    );
    let s2 = sampler.sample(1003.0, true, true);
    assert_eq!(nvml_calls.load(Ordering::SeqCst), 1);
    assert!(s2.dgpu.active);
    assert_eq!(s2.dgpu.temp_c, Some(61.0));
    assert!(s2.mem.swap_out_pages_s.unwrap() > 10.0);
    assert!(s2.cpu.package_power_w.unwrap() > 0.0);
    assert!(s2.disks[0].read_bps > 0.0);
    assert_eq!(
        sampler.cached_net_ifaces(),
        1,
        "vanished veth1 must be evicted"
    );

    // Transition back to D3cold -> shutdown callback fires and NVML NOT queried
    write_f(
        r,
        "sys/bus/pci/devices/0000:01:00.0/power/runtime_status",
        "suspended\n",
    );
    let before_sd = shutdown_calls.load(Ordering::SeqCst);
    let s3 = sampler.sample(1004.0, false, false);
    assert!(!s3.dgpu.active);
    assert_eq!(nvml_calls.load(Ordering::SeqCst), 1);
    assert_eq!(shutdown_calls.load(Ordering::SeqCst), before_sd + 1);
}

#[test]
fn mem_history_ring_wraparound_and_clear() {
    let mut ring = MemHistory::new(4);
    for i in 0..7 {
        ring.push(MemHistorySlot {
            ts: i as f64,
            used_bytes: i * 1000,
            cached_bytes: 500,
            swap_used_bytes: 0,
            psi_some: None,
            swap_in_s: None,
            swap_out_s: None,
        });
    }
    assert_eq!(ring.len(), 4);
    assert_eq!(ring.items().front().unwrap().ts, 3.0);
    assert_eq!(ring.items().back().unwrap().ts, 6.0);
    ring.clear();
    assert!(ring.is_empty());

    let mut default_ring = MemHistory::default();
    for i in 0..605 {
        default_ring.push(MemHistorySlot {
            ts: i as f64 * 0.5,
            used_bytes: i * 1000,
            cached_bytes: 500,
            swap_used_bytes: 0,
            psi_some: None,
            swap_in_s: None,
            swap_out_s: None,
        });
    }
    assert!(
        default_ring.len() >= 601,
        "MemHistory::default must retain >= 601 samples for 2 Hz 5-minute window, got {}",
        default_ring.len()
    );
}

fn mk_proc(
    pid: u32,
    ppid: u32,
    start: u64,
    rss: u64,
    app: Option<&str>,
    unit: Option<&str>,
) -> ProcEntry {
    ProcEntry {
        pid,
        ppid,
        start,
        name: format!("proc{pid}"),
        cmdline: String::new(),
        uid: Some(1000),
        state: 'S',
        threads: 1,
        cpu_pct: 1.0,
        rss_bytes: rss,
        swap_bytes: None,
        io_read_bytes: None,
        io_write_bytes: None,
        app: app.map(ToString::to_string),
        unit: unit.map(ToString::to_string),
        kthread: false,
        ..Default::default()
    }
}

#[test]
fn app_memory_grouping_growth_eviction_and_partial_cap() {
    let procs1 = vec![
        mk_proc(
            100,
            1,
            10,
            100_000,
            Some("firefox"),
            Some("app-gnome-firefox-100.scope"),
        ),
        mk_proc(101, 100, 11, 50_000, None, None),
        mk_proc(
            200,
            1,
            12,
            80_000,
            Some("code"),
            Some("app-gnome-code-200.scope"),
        ),
    ];
    let grouped = group_apps(&procs1, 9999, None);
    assert_eq!(grouped["firefox"].len(), 2);
    assert_eq!(grouped["code"].len(), 1);

    let mut tracker = AppMemoryTracker::new(9999, None);
    tracker.observe(&procs1);
    assert_eq!(tracker.group_count, 2);
    assert!(!tracker.coverage_partial);
    let ff1 = tracker
        .rows()
        .iter()
        .find(|r| r.app_id == "firefox")
        .unwrap();
    assert_eq!(ff1.size_bytes, 150_000);
    assert_eq!(ff1.growth_bytes, None);
    assert!(!ff1.is_new);

    // Grow firefox, remove code -> code evicted, firefox shows +50_000 growth
    let procs2 = vec![
        mk_proc(
            100,
            1,
            10,
            150_000,
            Some("firefox"),
            Some("app-gnome-firefox-100.scope"),
        ),
        mk_proc(101, 100, 11, 50_000, None, None),
    ];
    tracker.observe(&procs2);
    assert_eq!(tracker.baseline_count, 1);
    let ff2 = tracker
        .rows()
        .iter()
        .find(|r| r.app_id == "firefox")
        .unwrap();
    assert_eq!(ff2.growth_bytes, Some(50_000));

    // > MAX_GROUPS triggers bounded partial coverage
    let mut big = Vec::new();
    for i in 0..(APP_MEM_MAX_GROUPS + 10) {
        let p = 1000 + i as u32;
        big.push(mk_proc(
            p,
            1,
            10,
            10_000,
            Some(&format!("app{i}")),
            Some("app-x.scope"),
        ));
    }
    tracker.observe(&big);
    assert!(tracker.coverage_partial);
    assert!(tracker.baseline_count <= APP_MEM_MAX_GROUPS);
}

macro_rules! fake_world_mode_cases {
    ($($fn_name:ident => $mode:expr),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let mut fw = FakeWorld::new($mode);
                let st = fw.static_info();
                assert_eq!(st.cpu_cores_logical, 24);
                let s1 = fw.advance(100.0);
                let s2 = fw.advance(101.0);
                assert!((0.0..=100.0).contains(&s1.cpu.total_pct));
                assert!(s2.mem.used_bytes <= s2.mem.total_bytes);
                assert_eq!(s1.cpu.per_core.len(), 24);
            }
        )+
    };
}

fake_world_mode_cases! {
    fw_normal => FakeWorldMode::Normal,
    fw_high_load => FakeWorldMode::HighLoad,
    fw_low_battery => FakeWorldMode::LowBattery,
    fw_dgpu_sleep => FakeWorldMode::DgpuSleeping,
    fw_dgpu_active => FakeWorldMode::DgpuActive,
    fw_stress_long => FakeWorldMode::StressLongNames,
}

proptest! {
    #[test]
    fn prop_fake_world_metrics_stay_finite_and_bounded(t in 0.0f64..1e6) {
        let mut fw = FakeWorld::new(FakeWorldMode::DgpuActive);
        let s = fw.advance(t);
        prop_assert!(s.cpu.total_pct.is_finite() && (0.0..=100.0).contains(&s.cpu.total_pct));
        prop_assert!(s.mem.used_pct().is_finite() && s.mem.used_bytes <= s.mem.total_bytes);
        prop_assert!(s.dgpu.util_pct.unwrap_or(0.0) <= 100.0);
    }
}
