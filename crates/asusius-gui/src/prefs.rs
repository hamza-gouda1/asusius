// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Persisted GUI preferences (`scheme`, `temp_unit`, `dismissed_setup`).

use std::fs;
use std::path::{Path, PathBuf};

use asusius_core::config::{config_dir, write_json_atomic};
use asusius_core::Result;
use serde::{Deserialize, Serialize};

pub const VALID_SCHEMES: [&str; 3] = ["system", "dark", "light"];
pub const VALID_TEMP_UNITS: [&str; 2] = ["C", "F"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiPrefs {
    #[serde(default = "default_scheme")]
    pub scheme: String,
    #[serde(default = "default_temp_unit")]
    pub temp_unit: String,
    #[serde(default)]
    pub dismissed_setup: bool,
}

fn default_scheme() -> String {
    "system".into()
}

fn default_temp_unit() -> String {
    "C".into()
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            scheme: default_scheme(),
            temp_unit: default_temp_unit(),
            dismissed_setup: false,
        }
    }
}

impl UiPrefs {
    pub fn normalize(mut self) -> Self {
        if !VALID_SCHEMES.contains(&self.scheme.as_str()) {
            self.scheme = default_scheme();
        }
        if !VALID_TEMP_UNITS.contains(&self.temp_unit.as_str()) {
            self.temp_unit = default_temp_unit();
        }
        self
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str::<Self>(&raw)
            .map(Self::normalize)
            .unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        write_json_atomic(path, &self.clone().normalize(), true)
    }
}

pub fn prefs_path() -> PathBuf {
    config_dir().join("ui.json")
}

pub fn load_prefs() -> UiPrefs {
    UiPrefs::load_from(&prefs_path())
}

pub fn save_prefs(prefs: &UiPrefs) -> Result<()> {
    prefs.save_to(&prefs_path())
}
