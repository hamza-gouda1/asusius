// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use asusius_core::config::{write_json_atomic, UpdatesConfig};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SchedulerState {
    pub version: u32,
    pub last_check_ts: f64,
    pub last_skipped_metered: bool,
}

pub struct UpdateScheduler {
    state_path: PathBuf,
    state: SchedulerState,
}

impl UpdateScheduler {
    pub fn load(state_dir: &Path) -> Self {
        let state_path = state_dir.join("updates-schedule.json");
        let state = fs::read_to_string(&state_path)
            .ok()
            .and_then(|t| serde_json::from_str::<SchedulerState>(&t).ok())
            .unwrap_or(SchedulerState {
                version: 1,
                last_check_ts: 0.0,
                last_skipped_metered: false,
            });
        Self { state_path, state }
    }

    pub fn state(&self) -> &SchedulerState {
        &self.state
    }

    pub fn is_due_time_only(&self, cfg: &UpdatesConfig, now_s: f64) -> bool {
        if !cfg.enabled {
            return false;
        }
        let interval_s = cfg.interval_h.clamp(6.0, 720.0) * 3600.0;
        self.state.last_check_ts <= 0.0 || (now_s - self.state.last_check_ts) >= interval_s
    }

    pub fn is_due(&self, cfg: &UpdatesConfig, now_s: f64, metered: bool) -> bool {
        if !self.is_due_time_only(cfg, now_s) {
            return false;
        }
        !(cfg.respect_metered && metered)
    }

    pub fn record_run(&mut self, now_s: f64, metered_skipped: bool) {
        if !metered_skipped {
            self.state.last_check_ts = now_s;
        }
        self.state.last_skipped_metered = metered_skipped;
        self.state.version = 1;
        let _ = write_json_atomic(&self.state_path, &self.state, false);
    }
}
