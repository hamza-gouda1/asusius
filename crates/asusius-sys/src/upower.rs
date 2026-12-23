// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Mutex;

use asusius_core::config::{prepare_private_dir, state_dir};
use asusius_core::{AsusiusError, Result};
use serde::{Deserialize, Serialize};
use zbus::OwnedVariant;

use crate::dbus::SharedBusCell;

pub const UPOWER_BUS: &str = "org.freedesktop.UPower";
pub const UPOWER_PATH: &str = "/org/freedesktop/UPower";
pub const UPOWER_DEVICE_IFACE: &str = "org.freedesktop.UPower.Device";
pub const DISPLAY_DEVICE_PATH: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
pub const MAX_TIMESPAN_S: u32 = 604_800; // 7 days
pub const MIN_RESOLUTION_S: u32 = 30;
pub const MAX_VOLTAGE_SAMPLES: usize = 4096;

pub type UPowerFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerDeviceKind {
    LinePower,
    Laptop,
    Ups,
    Peripheral,
    Display,
    Unknown,
}

impl PowerDeviceKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Laptop => "Laptop battery",
            Self::Ups => "UPS",
            Self::Display => "Display device",
            Self::LinePower => "AC adapter",
            Self::Peripheral => "Peripheral",
            Self::Unknown => "Unknown device",
        }
    }
}

pub fn classify_upower_kind(type_id: u32, object_path: &str) -> PowerDeviceKind {
    classify_upower_device(type_id, true, object_path)
}

pub fn classify_upower_device(
    type_id: u32,
    power_supply: bool,
    object_path: &str,
) -> PowerDeviceKind {
    if object_path == DISPLAY_DEVICE_PATH {
        return PowerDeviceKind::Display;
    }
    if !power_supply && type_id == 2 {
        return PowerDeviceKind::Peripheral;
    }
    match type_id {
        1 => PowerDeviceKind::LinePower,
        2 => PowerDeviceKind::Laptop,
        3 => PowerDeviceKind::Ups,
        4..=10 | 12..=28 => PowerDeviceKind::Peripheral,
        _ => PowerDeviceKind::Unknown,
    }
}

pub fn upower_state_text(state_id: u32) -> &'static str {
    match state_id {
        1 => "charging",
        2 => "discharging",
        3 => "empty",
        4 => "fully-charged",
        5 => "pending-charge",
        6 => "pending-discharge",
        _ => "unknown",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PowerDevice {
    pub object_path: String,
    pub kind: PowerDeviceKind,
    pub native_path: String,
    pub model: String,
    pub vendor: String,
    pub serial: String,
    pub is_present: bool,
    pub is_rechargeable: bool,
    pub power_supply: bool,
    pub percentage: Option<f64>,
    pub state: String,
    pub energy_wh: Option<f64>,
    pub energy_full_wh: Option<f64>,
    pub energy_full_design_wh: Option<f64>,
    pub energy_rate_w: Option<f64>,
    pub voltage_v: Option<f64>,
    pub time_to_empty_s: Option<i64>,
    pub time_to_full_s: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryPoint {
    pub ts: f64,
    pub value: f64,
    pub state: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum HistoryRange {
    H1,
    H6,
    H24,
    D7,
}

impl HistoryRange {
    pub fn timespan_secs(self) -> u32 {
        match self {
            Self::H1 => 3600,
            Self::H6 => 6 * 3600,
            Self::H24 => 24 * 3600,
            Self::D7 => MAX_TIMESPAN_S,
        }
    }

    pub fn resolution_pts(self) -> u32 {
        240
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PowerHistorySeries {
    pub percent: Vec<HistoryPoint>,
    pub watts: Vec<HistoryPoint>,
    pub voltage: Vec<HistoryPoint>,
}

pub trait UPowerBackend: Send + Sync {
    fn enumerate_devices(&self) -> UPowerFuture<'_, Result<Vec<PowerDevice>>>;
    fn get_history<'a>(
        &'a self,
        device_path: &'a str,
        range: HistoryRange,
    ) -> UPowerFuture<'a, Result<PowerHistorySeries>>;
}

#[derive(Default)]
pub struct UPowerDbus {
    sys_conn: SharedBusCell,
}

impl UPowerDbus {
    pub fn with_shared_bus(sys_conn: SharedBusCell) -> Self {
        Self { sys_conn }
    }

    async fn system_conn(&self) -> Result<&zbus::Connection> {
        self.sys_conn
            .get_or_try_init(|| async {
                zbus::Connection::system().await.map_err(|e| {
                    AsusiusError::BackendUnavailable(format!("system bus unavailable: {e}"))
                })
            })
            .await
    }
    fn prop_f64(props: &HashMap<String, OwnedVariant>, key: &str) -> Option<f64> {
        props
            .get(key)
            .and_then(|v| f64::try_from(v.clone()).ok())
            .filter(|x| x.is_finite())
    }

    fn prop_str(props: &HashMap<String, OwnedVariant>, key: &str) -> String {
        props
            .get(key)
            .and_then(|v| String::try_from(v.clone()).ok())
            .unwrap_or_default()
    }

    fn prop_bool(props: &HashMap<String, OwnedVariant>, key: &str) -> bool {
        props
            .get(key)
            .and_then(|v| bool::try_from(v.clone()).ok())
            .unwrap_or(false)
    }

    fn prop_u32(props: &HashMap<String, OwnedVariant>, key: &str) -> Option<u32> {
        props.get(key).and_then(|v| u32::try_from(v.clone()).ok())
    }

    fn prop_i64(props: &HashMap<String, OwnedVariant>, key: &str) -> Option<i64> {
        props.get(key).and_then(|v| i64::try_from(v.clone()).ok())
    }

    async fn fetch_series(
        conn: &zbus::Connection,
        device_path: &str,
        kind: &str,
        timespan: u32,
        resolution: u32,
    ) -> Result<Vec<HistoryPoint>> {
        let proxy = zbus::proxy::Builder::<zbus::Proxy>::new(conn)
            .destination(UPOWER_BUS)
            .path(device_path)
            .interface(UPOWER_DEVICE_IFACE)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .map_err(|e| AsusiusError::Backend(e.to_string()))?;
        let res = timespan.clamp(MIN_RESOLUTION_S, MAX_TIMESPAN_S);
        let pts_target = resolution.max(10);
        let rows: Vec<(u32, f64, u32)> = proxy
            .call("GetHistory", &(kind, res, pts_target))
            .await
            .map_err(|e| AsusiusError::Backend(e.to_string()))?;
        let mut pts: Vec<HistoryPoint> = rows
            .into_iter()
            .filter(|(_, val, _)| val.is_finite() && *val >= 0.0)
            .map(|(ts, mut value, state)| {
                if kind == "rate" && state == 1 {
                    value = -value.abs();
                }
                HistoryPoint {
                    ts: f64::from(ts),
                    value,
                    state,
                }
            })
            .collect();
        pts.sort_by(|a, b| a.ts.partial_cmp(&b.ts).unwrap_or(std::cmp::Ordering::Equal));
        Ok(pts)
    }
}

impl UPowerDbus {
    pub async fn enumerate_devices_on(&self, conn: &zbus::Connection) -> Result<Vec<PowerDevice>> {
        let mgr = zbus::proxy::Builder::<zbus::Proxy>::new(conn)
            .destination(UPOWER_BUS)
            .path(UPOWER_PATH)
            .interface(UPOWER_BUS)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .map_err(|e| AsusiusError::Backend(e.to_string()))?;
        let mut paths: Vec<String> = mgr
            .call::<_, _, Vec<zbus::OwnedObjectPath>>("EnumerateDevices", &())
            .await
            .map_err(|e| AsusiusError::BackendUnavailable(e.to_string()))?
            .into_iter()
            .map(|p| p.as_str().to_string())
            .collect();
        if !paths.iter().any(|p| p == DISPLAY_DEVICE_PATH) {
            paths.push(DISPLAY_DEVICE_PATH.into());
        }

        let mut out = Vec::with_capacity(paths.len());
        for path in paths {
            let Ok(prop_proxy) = zbus::proxy::Builder::<zbus::Proxy>::new(conn)
                .destination(UPOWER_BUS)
                .path(path.as_str())
                .interface("org.freedesktop.DBus.Properties")
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await
            else {
                continue;
            };
            let Ok(props) = prop_proxy
                .call::<_, _, HashMap<String, OwnedVariant>>("GetAll", &(UPOWER_DEVICE_IFACE,))
                .await
            else {
                continue;
            };
            let type_id = Self::prop_u32(&props, "Type").unwrap_or(0);
            let state_id = Self::prop_u32(&props, "State").unwrap_or(0);
            let power_supply = Self::prop_bool(&props, "PowerSupply");
            out.push(PowerDevice {
                kind: classify_upower_device(type_id, power_supply, &path),
                object_path: path,
                native_path: Self::prop_str(&props, "NativePath"),
                model: Self::prop_str(&props, "Model"),
                vendor: Self::prop_str(&props, "Vendor"),
                serial: Self::prop_str(&props, "Serial"),
                is_present: Self::prop_bool(&props, "IsPresent"),
                is_rechargeable: Self::prop_bool(&props, "IsRechargeable"),
                power_supply,
                percentage: Self::prop_f64(&props, "Percentage").filter(|&v| v >= 0.0),
                state: upower_state_text(state_id).into(),
                energy_wh: Self::prop_f64(&props, "Energy").filter(|&v| v >= 0.0),
                energy_full_wh: Self::prop_f64(&props, "EnergyFull").filter(|&v| v >= 0.0),
                energy_full_design_wh: Self::prop_f64(&props, "EnergyFullDesign")
                    .filter(|&v| v >= 0.0),
                energy_rate_w: Self::prop_f64(&props, "EnergyRate").filter(|&v| v >= 0.0),
                voltage_v: Self::prop_f64(&props, "Voltage").filter(|&v| v >= 0.0),
                time_to_empty_s: Self::prop_i64(&props, "TimeToEmpty").filter(|&t| t > 0),
                time_to_full_s: Self::prop_i64(&props, "TimeToFull").filter(|&t| t > 0),
            });
        }
        Ok(out)
    }

    pub async fn get_history_on(
        &self,
        conn: &zbus::Connection,
        device_path: &str,
        range: HistoryRange,
    ) -> Result<PowerHistorySeries> {
        let span = range.timespan_secs();
        let res = range.resolution_pts();
        let (percent_res, watts_res, voltage_res) = tokio::join!(
            Self::fetch_series(conn, device_path, "charge", span, res),
            Self::fetch_series(conn, device_path, "rate", span, res),
            Self::fetch_series(conn, device_path, "voltage", span, res),
        );
        let percent = percent_res?;
        let watts = watts_res.unwrap_or_default();
        let voltage = voltage_res.unwrap_or_default();
        Ok(PowerHistorySeries {
            percent,
            watts,
            voltage,
        })
    }
}

impl UPowerBackend for UPowerDbus {
    fn enumerate_devices(&self) -> UPowerFuture<'_, Result<Vec<PowerDevice>>> {
        Box::pin(async move {
            let conn = self.system_conn().await?;
            self.enumerate_devices_on(conn).await
        })
    }

    fn get_history<'a>(
        &'a self,
        device_path: &'a str,
        range: HistoryRange,
    ) -> UPowerFuture<'a, Result<PowerHistorySeries>> {
        Box::pin(async move {
            let conn = self.system_conn().await?;
            self.get_history_on(conn, device_path, range).await
        })
    }
}

#[derive(Debug)]
pub struct FakeUPower {
    pub devices: Mutex<Vec<PowerDevice>>,
    pub history: Mutex<BTreeMap<String, PowerHistorySeries>>,
}

impl Default for FakeUPower {
    fn default() -> Self {
        let bat_path = "/org/freedesktop/UPower/devices/battery_BAT1".to_string();
        let devices = vec![
            PowerDevice {
                object_path: "/org/freedesktop/UPower/devices/line_power_ADP0".into(),
                kind: PowerDeviceKind::LinePower,
                native_path: "ADP0".into(),
                model: String::new(),
                vendor: String::new(),
                serial: String::new(),
                is_present: true,
                is_rechargeable: false,
                power_supply: true,
                percentage: None,
                state: "unknown".into(),
                energy_wh: None,
                energy_full_wh: None,
                energy_full_design_wh: None,
                energy_rate_w: None,
                voltage_v: None,
                time_to_empty_s: None,
                time_to_full_s: None,
            },
            PowerDevice {
                object_path: bat_path.clone(),
                kind: PowerDeviceKind::Laptop,
                native_path: "BAT1".into(),
                model: "ASUS Battery".into(),
                vendor: "ASUSTeK".into(),
                serial: "0001".into(),
                is_present: true,
                is_rechargeable: true,
                power_supply: true,
                percentage: Some(74.0),
                state: "discharging".into(),
                energy_wh: Some(64.2),
                energy_full_wh: Some(86.8),
                energy_full_design_wh: Some(90.0),
                energy_rate_w: Some(14.6),
                voltage_v: Some(15.48),
                time_to_empty_s: Some(15_800),
                time_to_full_s: None,
            },
            PowerDevice {
                object_path: "/org/freedesktop/UPower/devices/mouse_dev_1".into(),
                kind: PowerDeviceKind::Peripheral,
                native_path: "hidpp_battery_0".into(),
                model: "Logitech G Pro".into(),
                vendor: "Logitech".into(),
                serial: String::new(),
                is_present: true,
                is_rechargeable: true,
                power_supply: false,
                percentage: Some(85.0),
                state: "discharging".into(),
                energy_wh: None,
                energy_full_wh: None,
                energy_full_design_wh: None,
                energy_rate_w: None,
                voltage_v: None,
                time_to_empty_s: None,
                time_to_full_s: None,
            },
        ];
        let mut percent = Vec::new();
        let mut watts = Vec::new();
        let mut voltage = Vec::new();
        let base_ts = 1_700_000_000.0;
        for i in 0..60 {
            let ts = base_ts + (i as f64) * 60.0;
            let state = if i < 20 { 1 } else { 2 };
            percent.push(HistoryPoint {
                ts,
                value: if state == 1 {
                    65.0 + (i as f64) * 0.5
                } else {
                    75.0 - ((i - 20) as f64) * 0.2
                },
                state,
            });
            watts.push(HistoryPoint {
                ts,
                value: if state == 1 {
                    32.0
                } else {
                    15.0 + ((i % 7) as f64)
                },
                state,
            });
            voltage.push(HistoryPoint {
                ts,
                value: 15.2 + (i as f64) * 0.005,
                state,
            });
        }
        let mut history = BTreeMap::new();
        history.insert(
            bat_path,
            PowerHistorySeries {
                percent,
                watts,
                voltage,
            },
        );
        Self {
            devices: Mutex::new(devices),
            history: Mutex::new(history),
        }
    }
}

impl UPowerBackend for FakeUPower {
    fn enumerate_devices(&self) -> UPowerFuture<'_, Result<Vec<PowerDevice>>> {
        Box::pin(async move {
            Ok(self
                .devices
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
                .clone())
        })
    }

    fn get_history<'a>(
        &'a self,
        device_path: &'a str,
        range: HistoryRange,
    ) -> UPowerFuture<'a, Result<PowerHistorySeries>> {
        Box::pin(async move {
            let guard = self
                .history
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
            let Some(full) = guard.get(device_path) else {
                return Ok(PowerHistorySeries::default());
            };
            let span = f64::from(range.timespan_secs());
            let cutoff = full
                .percent
                .last()
                .map(|p| p.ts - span)
                .unwrap_or(f64::NEG_INFINITY);
            Ok(PowerHistorySeries {
                percent: full
                    .percent
                    .iter()
                    .filter(|p| p.ts >= cutoff)
                    .cloned()
                    .collect(),
                watts: full
                    .watts
                    .iter()
                    .filter(|p| p.ts >= cutoff)
                    .cloned()
                    .collect(),
                voltage: full
                    .voltage
                    .iter()
                    .filter(|p| p.ts >= cutoff)
                    .cloned()
                    .collect(),
            })
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoltageSample {
    pub ts: f64,
    pub device: String,
    pub voltage_v: f64,
    #[serde(default)]
    pub state: u32,
}

#[derive(Debug, Clone)]
pub struct LocalVoltageStore {
    path: PathBuf,
    max_samples: usize,
    retention_s: f64,
}

impl Default for LocalVoltageStore {
    fn default() -> Self {
        Self::new(state_dir().join("voltage.jsonl"))
    }
}

impl LocalVoltageStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            max_samples: MAX_VOLTAGE_SAMPLES,
            retention_s: f64::from(MAX_TIMESPAN_S),
        }
    }

    pub fn with_limits(mut self, max_samples: usize, retention_s: f64) -> Self {
        self.max_samples = max_samples.max(1);
        self.retention_s = retention_s.max(60.0);
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read_all(&self, device: Option<&str>, now_s: Option<f64>) -> Vec<VoltageSample> {
        let Ok(f) = fs::File::open(&self.path) else {
            return Vec::new();
        };
        let cutoff = now_s
            .map(|t| t - self.retention_s)
            .unwrap_or(f64::NEG_INFINITY);
        let mut out = Vec::new();
        for line in BufReader::new(f).lines().map_while(|l| l.ok()) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(s) = serde_json::from_str::<VoltageSample>(trimmed) {
                if s.ts.is_finite()
                    && s.voltage_v.is_finite()
                    && s.ts >= cutoff
                    && device.is_none_or(|d| s.device == d)
                {
                    out.push(s);
                }
            }
        }
        out.sort_by(|a, b| a.ts.partial_cmp(&b.ts).unwrap_or(std::cmp::Ordering::Equal));
        if out.len() > self.max_samples {
            let drop_n = out.len() - self.max_samples;
            out.drain(..drop_n);
        }
        out
    }

    pub fn record(&self, sample: VoltageSample) -> Result<()> {
        if !sample.ts.is_finite() || !sample.voltage_v.is_finite() {
            return Err(AsusiusError::Validation(
                "voltage sample must contain finite timestamp and voltage".into(),
            ));
        }
        if let Some(parent) = self.path.parent() {
            prepare_private_dir(parent)?;
        }
        let cur_len = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        let compact_threshold = (self.max_samples as u64).saturating_mul(110);
        if cur_len < compact_threshold {
            let line =
                serde_json::to_string(&sample).map_err(|e| AsusiusError::Io(e.to_string()))?;
            let mut f = OpenOptions::new()
                .create(true)
                .append(true)
                .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
                .mode(0o600)
                .open(&self.path)?;
            writeln!(f, "{line}")?;
            return Ok(());
        }
        let mut existing = self.read_all(None, Some(sample.ts));
        existing.push(sample);
        if existing.len() > self.max_samples {
            let drop_n = existing.len() - self.max_samples;
            existing.drain(..drop_n);
        }
        self.rewrite_atomic(&existing)
    }

    fn rewrite_atomic(&self, samples: &[VoltageSample]) -> Result<()> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| AsusiusError::Io("voltage path has no parent".into()))?;
        prepare_private_dir(parent)?;
        let tmp = parent.join(format!(".voltage.tmp.{}", std::process::id()));
        {
            let mut f = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
                .mode(0o600)
                .open(&tmp)?;
            for s in samples {
                if let Ok(line) = serde_json::to_string(s) {
                    writeln!(f, "{line}")?;
                }
            }
            f.flush()?;
        }
        if let Err(e) = fs::rename(&tmp, &self.path) {
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }
}
