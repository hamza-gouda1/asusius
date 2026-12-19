// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{flock, FlockOperation};
use serde::{Deserialize, Serialize};

use crate::error::{AsusiusError, Result};

pub const ANALYTICS_MAX_BYTES: u64 = 1 << 20; // 1 MiB rotation threshold
const MAX_LINE_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DgpuEvidence {
    #[default]
    LegacyBool,
    Active,
    ConfirmedD3Cold,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PowerSample {
    pub ts: f64,
    #[serde(default)]
    pub on_ac: bool,
    #[serde(default)]
    pub on_ac_unknown: bool,
    #[serde(default)]
    pub battery_pct: Option<f64>,
    #[serde(default)]
    pub watts: Option<f64>,
    #[serde(default)]
    pub energy_full_uwh: Option<i64>,
    #[serde(default)]
    pub energy_full_design_uwh: Option<i64>,
    #[serde(default)]
    pub cycle_count: Option<i64>,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub scenario: Option<String>,
    #[serde(default)]
    pub dgpu_active: bool,
    #[serde(default)]
    pub dgpu_evidence: DgpuEvidence,
}

impl PowerSample {
    pub fn is_valid(&self) -> bool {
        self.ts.is_finite()
            && self.ts > 0.0
            && self
                .battery_pct
                .map(|v| v.is_finite() && (0.0..=100.0).contains(&v))
                .unwrap_or(true)
            && self
                .watts
                .map(|v| v.is_finite() && (0.0..=500.0).contains(&v))
                .unwrap_or(true)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SegmentWattSummary {
    pub key: String,
    pub sample_count: usize,
    pub avg_watts: f64,
    pub min_watts: f64,
    pub max_watts: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DegradationPoint {
    pub ts: f64,
    pub health_pct: f64,
    pub wear_pct: f64,
    pub cycle_count: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScreenOnEstimate {
    pub workload: String,
    pub avg_watts: f64,
    #[serde(default)]
    pub sample_count: usize,
    pub estimated_hours_at_current: Option<f64>,
    pub estimated_hours_from_full: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnalyticsSummary {
    pub total_samples: usize,
    pub discharging_samples: usize,
    #[serde(default)]
    pub unknown_ac_samples: usize,
    #[serde(default)]
    pub dgpu_active_samples: usize,
    #[serde(default)]
    pub dgpu_sleeping_samples: usize,
    #[serde(default)]
    pub dgpu_unknown_samples: usize,
    pub avg_discharge_watts: Option<f64>,
    pub dgpu_active_avg_watts: Option<f64>,
    pub dgpu_sleeping_avg_watts: Option<f64>,
    pub by_profile: Vec<SegmentWattSummary>,
    pub by_scenario: Vec<SegmentWattSummary>,
    pub health_trend: Vec<DegradationPoint>,
    pub screen_on_estimates: Vec<ScreenOnEstimate>,
}

pub fn summarize_samples(
    samples: &[PowerSample],
    current_energy_wh: Option<f64>,
    full_energy_wh: Option<f64>,
) -> AnalyticsSummary {
    let mut discharging = Vec::new();
    let mut unknown_ac_samples = 0usize;
    let mut active_w = Vec::new();
    let mut sleep_w = Vec::new();
    let mut dgpu_unknown_samples = 0usize;
    let mut by_profile: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut by_scenario: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut health_trend = Vec::new();
    let mut last_health_day: Option<i64> = None;

    for s in samples {
        if !s.is_valid() {
            continue;
        }
        if let (Some(full), Some(design)) = (s.energy_full_uwh, s.energy_full_design_uwh) {
            if design > 0 && full >= 0 {
                let day = (s.ts / 86400.0).floor() as i64;
                if last_health_day != Some(day) {
                    last_health_day = Some(day);
                    let wear =
                        ((1.0 - (full as f64) / (design as f64)).max(0.0) * 1000.0).round() / 10.0;
                    let health = ((100.0 - wear) * 10.0).round() / 10.0;
                    health_trend.push(DegradationPoint {
                        ts: s.ts,
                        health_pct: health,
                        wear_pct: wear,
                        cycle_count: s.cycle_count,
                    });
                }
            }
        }
        if s.on_ac_unknown {
            unknown_ac_samples += 1;
            continue;
        }
        if !s.on_ac {
            if let Some(w) = s.watts {
                if w > 0.05 {
                    discharging.push(w);
                    match s.dgpu_evidence {
                        DgpuEvidence::Active => active_w.push(w),
                        DgpuEvidence::ConfirmedD3Cold => sleep_w.push(w),
                        DgpuEvidence::Unknown => dgpu_unknown_samples += 1,
                        DgpuEvidence::LegacyBool => {
                            if s.dgpu_active {
                                active_w.push(w);
                            } else {
                                sleep_w.push(w);
                            }
                        }
                    }
                    let prof_key = s.profile.clone().unwrap_or_else(|| "unknown".into());
                    by_profile.entry(prof_key).or_default().push(w);
                    let scen_key = s
                        .scenario
                        .clone()
                        .unwrap_or_else(|| s.profile.clone().unwrap_or_else(|| "default".into()));
                    by_scenario.entry(scen_key).or_default().push(w);
                }
            }
        }
    }

    let prof_summaries = summarize_map(by_profile);
    let scen_summaries = summarize_map(by_scenario);
    let avg_discharge = mean(&discharging);
    let mut estimates = Vec::new();
    for seg in &prof_summaries {
        estimates.push(ScreenOnEstimate {
            workload: format!("Profile: {}", seg.key),
            avg_watts: seg.avg_watts,
            sample_count: seg.sample_count,
            estimated_hours_at_current: current_energy_wh
                .filter(|&e| e > 0.0 && seg.avg_watts > 0.1)
                .map(|e| ((e / seg.avg_watts) * 10.0).round() / 10.0),
            estimated_hours_from_full: full_energy_wh
                .filter(|&e| e > 0.0 && seg.avg_watts > 0.1)
                .map(|e| ((e / seg.avg_watts) * 10.0).round() / 10.0),
        });
    }
    if let Some(w) = mean(&active_w) {
        estimates.push(ScreenOnEstimate {
            workload: "dGPU active".into(),
            avg_watts: (w * 10.0).round() / 10.0,
            sample_count: active_w.len(),
            estimated_hours_at_current: current_energy_wh
                .filter(|&e| e > 0.0 && w > 0.1)
                .map(|e| ((e / w) * 10.0).round() / 10.0),
            estimated_hours_from_full: full_energy_wh
                .filter(|&e| e > 0.0 && w > 0.1)
                .map(|e| ((e / w) * 10.0).round() / 10.0),
        });
    }
    if let Some(w) = mean(&sleep_w) {
        estimates.push(ScreenOnEstimate {
            workload: "dGPU sleeping (D3cold)".into(),
            avg_watts: (w * 10.0).round() / 10.0,
            sample_count: sleep_w.len(),
            estimated_hours_at_current: current_energy_wh
                .filter(|&e| e > 0.0 && w > 0.1)
                .map(|e| ((e / w) * 10.0).round() / 10.0),
            estimated_hours_from_full: full_energy_wh
                .filter(|&e| e > 0.0 && w > 0.1)
                .map(|e| ((e / w) * 10.0).round() / 10.0),
        });
    }

    AnalyticsSummary {
        total_samples: samples.len(),
        discharging_samples: discharging.len(),
        unknown_ac_samples,
        dgpu_active_samples: active_w.len(),
        dgpu_sleeping_samples: sleep_w.len(),
        dgpu_unknown_samples,
        avg_discharge_watts: avg_discharge.map(|w| (w * 10.0).round() / 10.0),
        dgpu_active_avg_watts: mean(&active_w).map(|w| (w * 10.0).round() / 10.0),
        dgpu_sleeping_avg_watts: mean(&sleep_w).map(|w| (w * 10.0).round() / 10.0),
        by_profile: prof_summaries,
        by_scenario: scen_summaries,
        health_trend,
        screen_on_estimates: estimates,
    }
}

fn mean(vals: &[f64]) -> Option<f64> {
    if vals.is_empty() {
        None
    } else {
        Some(vals.iter().sum::<f64>() / (vals.len() as f64))
    }
}

fn summarize_map(map: BTreeMap<String, Vec<f64>>) -> Vec<SegmentWattSummary> {
    map.into_iter()
        .filter_map(|(key, vals)| {
            let avg = mean(&vals)?;
            let min = vals.iter().copied().fold(f64::INFINITY, f64::min);
            let max = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            Some(SegmentWattSummary {
                key,
                sample_count: vals.len(),
                avg_watts: (avg * 10.0).round() / 10.0,
                min_watts: (min * 10.0).round() / 10.0,
                max_watts: (max * 10.0).round() / 10.0,
            })
        })
        .collect()
}

/// Locked, 0600, rotating JSONL store for power and battery analytics.
#[derive(Debug, Clone)]
pub struct AnalyticsStore {
    path: PathBuf,
    max_bytes: u64,
}

impl AnalyticsStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            max_bytes: ANALYTICS_MAX_BYTES,
        }
    }

    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes.max(512);
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock_path(&self) -> PathBuf {
        let mut os = self.path.as_os_str().to_os_string();
        os.push(".lock");
        PathBuf::from(os)
    }

    fn rotated_path(&self) -> PathBuf {
        let mut os = self.path.as_os_str().to_os_string();
        os.push(".1");
        PathBuf::from(os)
    }

    fn acquire_lock(&self) -> Result<File> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
        let lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(libc_o_nofollow())
            .mode(0o600)
            .open(self.lock_path())?;
        flock(&lock_file, FlockOperation::LockExclusive)
            .map_err(|e| AsusiusError::Io(format!("analytics flock failed: {e}")))?;
        Ok(lock_file)
    }

    pub fn append(&self, sample: &PowerSample) -> Result<()> {
        if !sample.is_valid() {
            return Err(AsusiusError::Validation("invalid power sample".into()));
        }
        let mut line = serde_json::to_string(sample)
            .map_err(|e| AsusiusError::Validation(format!("serialize power sample: {e}")))?;
        if line.len() >= MAX_LINE_BYTES {
            return Err(AsusiusError::Validation(
                "power sample exceeds line limit".into(),
            ));
        }
        line.push('\n');
        let _lock = self.acquire_lock()?;
        if let Ok(meta) = fs::symlink_metadata(&self.path) {
            if meta.file_type().is_symlink() {
                return Err(AsusiusError::Io("refusing symlinked analytics file".into()));
            }
            if meta.len().saturating_add(line.len() as u64) > self.max_bytes && meta.len() > 0 {
                fs::rename(&self.path, self.rotated_path())?;
            }
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .custom_flags(libc_o_nofollow())
            .mode(0o600)
            .open(&self.path)?;
        file.write_all(line.as_bytes())?;
        Ok(())
    }

    /// Read all valid samples (newest rotated file + current), skipping torn/corrupted JSONL lines.
    pub fn read_since(&self, since_ts: Option<f64>, limit: usize) -> Result<Vec<PowerSample>> {
        if !self.path.exists() && !self.rotated_path().exists() {
            return Ok(Vec::new());
        }
        let _lock = self.acquire_lock()?;
        let mut out = Vec::new();
        for p in [self.rotated_path(), self.path.clone()] {
            if let Ok(meta) = fs::symlink_metadata(&p) {
                if !meta.file_type().is_file() {
                    continue;
                }
            } else {
                continue;
            }
            let Ok(file) = OpenOptions::new()
                .read(true)
                .custom_flags(libc_o_nofollow())
                .open(&p)
            else {
                continue;
            };
            let reader = BufReader::new(file);
            for line_res in reader.lines() {
                let Ok(line) = line_res else { continue };
                if line.trim().is_empty() || line.len() > MAX_LINE_BYTES {
                    continue;
                }
                if let Ok(sample) = serde_json::from_str::<PowerSample>(&line) {
                    if !sample.is_valid() {
                        continue;
                    }
                    if since_ts.map(|cutoff| sample.ts >= cutoff).unwrap_or(true) {
                        out.push(sample);
                    }
                }
            }
        }
        if limit > 0 && out.len() > limit {
            let drain = out.len() - limit;
            out.drain(..drain);
        }
        Ok(out)
    }
}

fn libc_o_nofollow() -> i32 {
    rustix::fs::OFlags::NOFOLLOW.bits() as i32
}
