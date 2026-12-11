// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::path::Path;

use asusius_core::analytics::{AnalyticsStore, PowerSample};
use asusius_sys::nvml::{DgpuStateMachine, NvmlProvider};
use asusius_sys::sysfs::{read_trimmed, SysfsBackend};

pub const SAMPLE_INTERVAL_S: f64 = 60.0;

pub struct AnalyticsSampler {
    store: AnalyticsStore,
    last_sample_ts: f64,
    interval_s: f64,
}

impl AnalyticsSampler {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            store: AnalyticsStore::new(state_dir.join("power_analytics.jsonl")),
            last_sample_ts: -SAMPLE_INTERVAL_S,
            interval_s: SAMPLE_INTERVAL_S,
        }
    }

    pub fn with_interval(mut self, interval_s: f64) -> Self {
        self.interval_s = interval_s.clamp(1.0, 3600.0);
        self
    }

    pub fn store(&self) -> &AnalyticsStore {
        &self.store
    }

    /// Capture one power telemetry sample while NEVER calling NVML if the dGPU is sleeping.
    pub fn maybe_sample(
        &mut self,
        sysfs: &SysfsBackend,
        nvml: &dyn NvmlProvider,
        active_scenario: Option<&str>,
        now_s: f64,
    ) -> Option<PowerSample> {
        self.sample_inner(sysfs, active_scenario, now_s, |dev| {
            let dgpu_active = read_trimmed(&dev.dir.join("power/runtime_status"))
                .map(|s| s == "active")
                .unwrap_or(false);
            if dgpu_active {
                let _ = nvml.query_active(&dev.addr);
            }
            dgpu_active
        })
    }

    /// Capture one power telemetry sample without touching NVML or holding GPU FDs.
    /// Reads pure sysfs `power/runtime_status` so background analytics never wake `D3cold`.
    pub fn maybe_sample_with_sm(
        &mut self,
        sysfs: &SysfsBackend,
        _dgpu_sm: &mut DgpuStateMachine,
        active_scenario: Option<&str>,
        now_s: f64,
    ) -> Option<PowerSample> {
        self.sample_inner(sysfs, active_scenario, now_s, |dev| {
            read_trimmed(&dev.dir.join("power/runtime_status"))
                .map(|s| s == "active")
                .unwrap_or(false)
        })
    }

    fn sample_inner<F>(
        &mut self,
        sysfs: &SysfsBackend,
        active_scenario: Option<&str>,
        now_s: f64,
        probe_nvml: F,
    ) -> Option<PowerSample>
    where
        F: FnOnce(&asusius_sys::sysfs::PciDisplayDevice) -> bool,
    {
        if (now_s - self.last_sample_ts) < self.interval_s {
            return None;
        }
        self.last_sample_ts = now_s;

        let (pct, _st, watts) = sysfs.read_battery_snapshot();
        let on_ac = sysfs.on_ac().unwrap_or(false);
        let bh = sysfs.get_battery_health().ok();
        let prof = sysfs.get_profile().ok().map(|p| p.as_str().to_string());

        let nvidia_dev = sysfs
            .display_devices()
            .into_iter()
            .find(|d| d.vendor.eq_ignore_ascii_case("0x10de"));

        let dgpu_active = match &nvidia_dev {
            Some(dev) => probe_nvml(dev),
            None => false,
        };

        let sample = PowerSample {
            ts: now_s,
            on_ac,
            battery_pct: pct.map(|p| p as f64),
            watts,
            energy_full_uwh: bh.as_ref().map(|b| b.energy_full_uwh),
            energy_full_design_uwh: bh.as_ref().map(|b| b.energy_full_design_uwh),
            cycle_count: bh.and_then(|b| b.cycle_count),
            profile: prof,
            scenario: active_scenario.map(ToString::to_string),
            dgpu_active,
        };
        if sample.is_valid() {
            let _ = self.store.append(&sample);
            Some(sample)
        } else {
            None
        }
    }
}
