// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

use crate::error::{AsusiusError, Result};

const EMBEDDED_QUIRKS_JSON: &str = include_str!("../../../data/quirks/models.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuPlatform {
    Intel,
    Amd,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FirmwareDriver {
    AsusArmoury,
    AsusNbWmi,
    Generic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RgbTopology {
    WhiteOnly,
    SingleZone,
    FourZone,
    PerKeyHid,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DmiInfo {
    #[serde(default)]
    pub sys_vendor: String,
    #[serde(default)]
    pub product_name: String,
    #[serde(default)]
    pub product_family: String,
    #[serde(default)]
    pub board_name: String,
    #[serde(default)]
    pub bios_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuirkProfile {
    pub id: String,
    pub family: String,
    pub vendor_patterns: Vec<String>,
    pub board_patterns: Vec<String>,
    pub cpu_platform: CpuPlatform,
    pub firmware_driver: FirmwareDriver,
    pub rgb_topology: RgbTopology,
    pub tuf_single_color_breathe: bool,
    pub supports_fan_curves: bool,
    pub supports_mux: bool,
    pub ppt_known_missing_kernel_table: bool,
    #[serde(default)]
    pub notes: String,
}

#[derive(Debug, Clone, Deserialize)]
struct QuirkFile {
    version: u32,
    profiles: Vec<QuirkProfile>,
}

#[derive(Debug, Clone)]
pub struct QuirkRegistry {
    profiles: Vec<QuirkProfile>,
}

impl QuirkRegistry {
    pub fn embedded() -> Result<Self> {
        Self::from_json(EMBEDDED_QUIRKS_JSON)
    }

    pub fn from_json(raw: &str) -> Result<Self> {
        let parsed: QuirkFile = serde_json::from_str(raw)
            .map_err(|e| AsusiusError::Config(format!("invalid quirks table: {e}")))?;
        if parsed.version != 1 {
            return Err(AsusiusError::Config(format!(
                "unsupported quirks version {}",
                parsed.version
            )));
        }
        if parsed.profiles.is_empty() {
            return Err(AsusiusError::Config(
                "quirks table must define at least one profile".into(),
            ));
        }
        Ok(Self {
            profiles: parsed.profiles,
        })
    }

    pub fn profiles(&self) -> &[QuirkProfile] {
        &self.profiles
    }

    /// Match DMI vendor and board/product strings with exact/wildcard specificity ranking.
    pub fn match_dmi(&self, dmi: &DmiInfo) -> &QuirkProfile {
        let mut best: Option<(usize, &QuirkProfile)> = None;
        let board_candidates = [
            dmi.board_name.trim(),
            dmi.product_name.trim(),
            dmi.product_family.trim(),
        ];
        for profile in &self.profiles {
            let vendor_score =
                max_pattern_score(&profile.vendor_patterns, &[dmi.sys_vendor.trim()]);
            let board_score = max_pattern_score(&profile.board_patterns, &board_candidates);
            if vendor_score == 0 || board_score == 0 {
                continue;
            }
            let total = vendor_score * 100 + board_score;
            if best.map(|(s, _)| total > s).unwrap_or(true) {
                best = Some((total, profile));
            }
        }
        best.map(|(_, p)| p).unwrap_or_else(|| {
            self.profiles
                .last()
                .expect("QuirkRegistry always has at least one profile")
        })
    }
}

fn max_pattern_score(patterns: &[String], candidates: &[&str]) -> usize {
    let mut best = 0;
    for pat in patterns {
        for cand in candidates {
            if let Some(score) = wildcard_match_score(pat, cand) {
                best = best.max(score);
            }
        }
    }
    best
}

/// Returns Some(specificity_score >= 1) if `pattern` matches `candidate` case-insensitively.
pub fn wildcard_match_score(pattern: &str, candidate: &str) -> Option<usize> {
    let p = pattern.trim().to_ascii_lowercase();
    let c = candidate.trim().to_ascii_lowercase();
    if p == "*" {
        return Some(1);
    }
    if c.is_empty() {
        return None;
    }
    if let Some(prefix) = p.strip_suffix('*') {
        if c.starts_with(prefix) {
            return Some(prefix.len() + 2);
        }
        return None;
    }
    if p == c {
        return Some(p.len() + 100);
    }
    None
}
