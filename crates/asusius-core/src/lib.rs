// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

pub mod analytics;
pub mod automation;
pub mod config;
pub mod error;
pub mod ipc;
pub mod mcp;
pub mod models;
pub mod quirks;
pub mod sanitize;
pub mod scenarios;

pub use analytics::DgpuEvidence;
pub use error::{AsusiusError, Result};
pub use models::{
    aura_mode_name, extract_security_advisories, firmware_attr_display_title,
    firmware_attr_read_only, firmware_attr_requires_reboot, firmware_attr_value_label,
    validate_charge_limit, AdvisoryKind, BatteryCapacityUnit, BatteryHealth, CapStatus, Capability,
    ChangelogEntry, FanCurve, FanPoint, FirmwareAttribute, GpuAction, GpuBackend, GpuMode,
    GpuStatus, KbdEffect, PowerLimit, Profile, RepoProbeResult, SecurityAdvisory, SourceResult,
    Telemetry, UpdateItem, UpdateReport,
};
pub use quirks::{CpuPlatform, DmiInfo, FirmwareDriver, QuirkProfile, QuirkRegistry, RgbTopology};
pub use scenarios::{
    build_scenario_plan, builtin_scenarios, GameModeConfig, PowerScenario, ScenarioCapabilities,
    ScenarioFieldConflict, ScenarioFieldStatus, ScenarioFieldStep, ScenarioOwner, ScenarioPlan,
    ScenarioRestoreReport, ScenarioSnapshot,
};
