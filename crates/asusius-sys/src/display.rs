// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use asusius_core::{AsusiusError, Result};
use serde::{Deserialize, Serialize};
use zbus::OwnedVariant;

use crate::dbus::SharedBusCell;

pub const MUTTER_DISPLAY_BUS: &str = "org.gnome.Mutter.DisplayConfig";
pub const MUTTER_DISPLAY_PATH: &str = "/org/gnome/Mutter/DisplayConfig";
pub const METHOD_TEMPORARY: u32 = 1;
pub const METHOD_PERSISTENT: u32 = 2;

pub type DisplayFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayMode {
    pub id: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: f64,
    pub preferred_scale: f64,
    pub supported_scales: Vec<f64>,
    pub is_current: bool,
    pub is_preferred: bool,
}

impl DisplayMode {
    pub fn label(&self) -> String {
        if (self.refresh_hz - self.refresh_hz.round()).abs() < 0.05 {
            format!("{:.0} Hz", self.refresh_hz)
        } else {
            format!("{:.2} Hz", self.refresh_hz)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub connector: String,
    pub vendor: String,
    pub product: String,
    pub serial: String,
    pub display_name: String,
    pub is_builtin: bool,
    pub is_primary: bool,
    pub scale: f64,
    pub transform: u32,
    pub x: i32,
    pub y: i32,
    pub vrr_supported: bool,
    pub modes: Vec<DisplayMode>,
}

impl MonitorInfo {
    pub fn current_mode(&self) -> Option<&DisplayMode> {
        self.modes.iter().find(|m| m.is_current)
    }

    pub fn refresh_options(&self) -> Vec<&DisplayMode> {
        let Some(cur) = self.current_mode() else {
            return Vec::new();
        };
        let mut by_key = BTreeMap::<i64, &DisplayMode>::new();
        for m in &self.modes {
            if (m.width, m.height) != (cur.width, cur.height) {
                continue;
            }
            let key = (m.refresh_hz * 10.0).round() as i64;
            let entry = by_key.entry(key).or_insert(m);
            if m.is_current {
                *entry = m;
            }
        }
        let mut out: Vec<&DisplayMode> = by_key.into_values().collect();
        out.sort_by(|a, b| {
            b.refresh_hz
                .partial_cmp(&a.refresh_hz)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogicalMonitorSpec {
    pub x: i32,
    pub y: i32,
    pub scale: f64,
    pub transform: u32,
    pub is_primary: bool,
    pub connectors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayState {
    pub serial: u32,
    pub monitors: Vec<MonitorInfo>,
    pub logical: Vec<LogicalMonitorSpec>,
}

pub fn select_refresh_mode(monitor: &MonitorInfo, target_hz: f64) -> Option<&DisplayMode> {
    if !target_hz.is_finite() {
        return None;
    }
    let cur = monitor.current_mode()?;
    monitor
        .modes
        .iter()
        .filter(|m| m.width == cur.width && m.height == cur.height)
        .filter(|m| (m.refresh_hz - target_hz).abs() <= 0.5)
        .min_by(|a, b| {
            (a.refresh_hz - target_hz)
                .abs()
                .partial_cmp(&(b.refresh_hz - target_hz).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
}

pub type ApplyLogicalMonitor = (
    i32,
    i32,
    f64,
    u32,
    bool,
    Vec<(String, String, HashMap<String, OwnedVariant>)>,
);

pub fn build_apply_config(
    state: &DisplayState,
    connector: &str,
    mode_id: &str,
) -> Result<Vec<ApplyLogicalMonitor>> {
    let mon = state
        .monitors
        .iter()
        .find(|m| m.connector == connector)
        .ok_or_else(|| AsusiusError::Validation(format!("unknown monitor {connector}")))?;
    if !mon.modes.iter().any(|m| m.id == mode_id) {
        return Err(AsusiusError::Validation(format!(
            "unknown mode {mode_id} on {connector}"
        )));
    }
    let mut current_mode = HashMap::<String, String>::new();
    for m in &state.monitors {
        if let Some(cur) = m.current_mode() {
            current_mode.insert(m.connector.clone(), cur.id.clone());
        }
    }
    let mut out = Vec::with_capacity(state.logical.len());
    for l in &state.logical {
        let mut entries = Vec::with_capacity(l.connectors.len());
        for conn in &l.connectors {
            let mid = if conn == connector {
                mode_id.to_string()
            } else {
                current_mode.get(conn).cloned().ok_or_else(|| {
                    AsusiusError::Validation(format!("monitor {conn} has no current mode"))
                })?
            };
            entries.push((conn.clone(), mid, HashMap::new()));
        }
        out.push((l.x, l.y, l.scale, l.transform, l.is_primary, entries));
    }
    Ok(out)
}

pub trait DisplayConfigBackend: Send + Sync {
    fn get_state(&self) -> DisplayFuture<'_, Result<DisplayState>>;
    fn set_mode<'a>(
        &'a self,
        state: &'a DisplayState,
        connector: &'a str,
        mode_id: &'a str,
    ) -> DisplayFuture<'a, Result<()>>;
}

type RawMonitorId = (String, String, String, String);
type RawMode = (
    String,
    i32,
    i32,
    f64,
    f64,
    Vec<f64>,
    HashMap<String, OwnedVariant>,
);
type RawMonitor = (RawMonitorId, Vec<RawMode>, HashMap<String, OwnedVariant>);
type RawLogical = (
    i32,
    i32,
    f64,
    u32,
    bool,
    Vec<RawMonitorId>,
    HashMap<String, OwnedVariant>,
);
type RawDisplayState = (
    u32,
    Vec<RawMonitor>,
    Vec<RawLogical>,
    HashMap<String, OwnedVariant>,
);

#[derive(Default)]
pub struct MutterDisplayConfig {
    session_conn: SharedBusCell,
}

impl MutterDisplayConfig {
    pub fn with_shared_bus(session_conn: SharedBusCell) -> Self {
        Self { session_conn }
    }

    async fn session_conn(&self) -> Result<&zbus::Connection> {
        self.session_conn
            .get_or_try_init(|| async {
                zbus::Connection::session().await.map_err(|e| {
                    AsusiusError::BackendUnavailable(format!("session bus unavailable: {e}"))
                })
            })
            .await
    }
    pub async fn get_state_on(&self, conn: &zbus::Connection) -> Result<DisplayState> {
        let proxy = zbus::proxy::Builder::<zbus::Proxy>::new(conn)
            .destination(MUTTER_DISPLAY_BUS)
            .path(MUTTER_DISPLAY_PATH)
            .interface(MUTTER_DISPLAY_BUS)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .map_err(|e| AsusiusError::Backend(e.to_string()))?;
        let (serial, raw_mons, raw_logical, _props): RawDisplayState = proxy
            .call("GetCurrentState", &())
            .await
            .map_err(|e| AsusiusError::Backend(e.to_string()))?;

        let mut logical = Vec::with_capacity(raw_logical.len());
        let mut coords = HashMap::<String, (i32, i32, f64, u32, bool)>::new();
        for (x, y, scale, transform, primary, specs, _lp) in raw_logical {
            let conns: Vec<String> = specs.into_iter().map(|s| s.0).collect();
            for c in &conns {
                coords.insert(c.clone(), (x, y, scale, transform, primary));
            }
            logical.push(LogicalMonitorSpec {
                x,
                y,
                scale,
                transform,
                is_primary: primary,
                connectors: conns,
            });
        }

        let mut monitors = Vec::with_capacity(raw_mons.len());
        for ((connector, vendor, product, serialno), raw_modes, props) in raw_mons {
            let mut vrr = props
                .get("is-vrr-allowed")
                .and_then(|v| bool::try_from(v.clone()).ok())
                .unwrap_or(false);
            let mut modes = Vec::with_capacity(raw_modes.len());
            for (id, w, h, r, ps, scales, mp) in raw_modes {
                let is_current = mp
                    .get("is-current")
                    .and_then(|v| bool::try_from(v.clone()).ok())
                    .unwrap_or(false);
                let is_preferred = mp
                    .get("is-preferred")
                    .and_then(|v| bool::try_from(v.clone()).ok())
                    .unwrap_or(false);
                let is_var = mp
                    .get("refresh-rate-mode")
                    .and_then(|v| String::try_from(v.clone()).ok())
                    .is_some_and(|s| s == "variable");
                if is_var {
                    vrr = true;
                    if !is_current {
                        continue;
                    }
                }
                modes.push(DisplayMode {
                    id,
                    width: w.max(0) as u32,
                    height: h.max(0) as u32,
                    refresh_hz: r,
                    preferred_scale: ps,
                    supported_scales: scales,
                    is_current,
                    is_preferred,
                });
            }
            let display_name = props
                .get("display-name")
                .and_then(|v| String::try_from(v.clone()).ok())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("{vendor} {product}").trim().to_string());
            let is_builtin = props
                .get("is-builtin")
                .and_then(|v| bool::try_from(v.clone()).ok())
                .unwrap_or(false);
            let (x, y, scale, transform, is_primary) = coords
                .get(&connector)
                .copied()
                .unwrap_or((0, 0, 1.0, 0, false));
            monitors.push(MonitorInfo {
                connector,
                vendor,
                product,
                serial: serialno,
                display_name,
                is_builtin,
                is_primary,
                scale,
                transform,
                x,
                y,
                vrr_supported: vrr,
                modes,
            });
        }

        Ok(DisplayState {
            serial,
            monitors,
            logical,
        })
    }

    pub async fn set_mode_on(
        &self,
        conn: &zbus::Connection,
        state: &DisplayState,
        connector: &str,
        mode_id: &str,
    ) -> Result<()> {
        let logical = build_apply_config(state, connector, mode_id)?;
        let proxy = zbus::proxy::Builder::<zbus::Proxy>::new(conn)
            .destination(MUTTER_DISPLAY_BUS)
            .path(MUTTER_DISPLAY_PATH)
            .interface(MUTTER_DISPLAY_BUS)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .map_err(|e| AsusiusError::Backend(e.to_string()))?;
        let empty_props: HashMap<String, OwnedVariant> = HashMap::new();
        proxy
            .call::<_, _, ()>(
                "ApplyMonitorsConfig",
                &(state.serial, METHOD_PERSISTENT, logical, empty_props),
            )
            .await
            .map_err(|e| AsusiusError::Backend(e.to_string()))
    }
}

impl DisplayConfigBackend for MutterDisplayConfig {
    fn get_state(&self) -> DisplayFuture<'_, Result<DisplayState>> {
        Box::pin(async move {
            let conn = self.session_conn().await?;
            self.get_state_on(conn).await
        })
    }

    fn set_mode<'a>(
        &'a self,
        state: &'a DisplayState,
        connector: &'a str,
        mode_id: &'a str,
    ) -> DisplayFuture<'a, Result<()>> {
        Box::pin(async move {
            let conn = self.session_conn().await?;
            self.set_mode_on(conn, state, connector, mode_id).await
        })
    }
}

#[derive(Debug)]
pub struct FakeDisplayConfig {
    state: Mutex<DisplayState>,
    previous_mode: Mutex<Option<(String, String)>>,
}

impl Default for FakeDisplayConfig {
    fn default() -> Self {
        let mk_mode = |rate: f64, current: bool| DisplayMode {
            id: format!("2560x1600@{rate:.3}"),
            width: 2560,
            height: 1600,
            refresh_hz: rate,
            preferred_scale: 1.6,
            supported_scales: vec![1.0, 1.25, 1.6, 2.0],
            is_current: current,
            is_preferred: rate > 160.0,
        };
        Self {
            state: Mutex::new(DisplayState {
                serial: 1,
                monitors: vec![MonitorInfo {
                    connector: "eDP-1".into(),
                    vendor: "BOE".into(),
                    product: "0x0b5a".into(),
                    serial: "0x00000000".into(),
                    display_name: "Built-in display".into(),
                    is_builtin: true,
                    is_primary: true,
                    scale: 1.6,
                    transform: 0,
                    x: 0,
                    y: 0,
                    vrr_supported: true,
                    modes: vec![
                        mk_mode(165.0, true),
                        mk_mode(120.0, false),
                        mk_mode(60.0, false),
                    ],
                }],
                logical: vec![LogicalMonitorSpec {
                    x: 0,
                    y: 0,
                    scale: 1.6,
                    transform: 0,
                    is_primary: true,
                    connectors: vec!["eDP-1".into()],
                }],
            }),
            previous_mode: Mutex::new(None),
        }
    }
}

impl FakeDisplayConfig {
    pub fn undo_last(&self) -> Result<bool> {
        let prev = self
            .previous_mode
            .lock()
            .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
            .take();
        let Some((connector, old_mode_id)) = prev else {
            return Ok(false);
        };
        let mut st = self
            .state
            .lock()
            .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
        for mon in &mut st.monitors {
            if mon.connector == connector {
                for m in &mut mon.modes {
                    m.is_current = m.id == old_mode_id;
                }
            }
        }
        st.serial = st.serial.saturating_add(1);
        Ok(true)
    }
}

impl DisplayConfigBackend for FakeDisplayConfig {
    fn get_state(&self) -> DisplayFuture<'_, Result<DisplayState>> {
        Box::pin(async move {
            Ok(self
                .state
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
                .clone())
        })
    }

    fn set_mode<'a>(
        &'a self,
        state: &'a DisplayState,
        connector: &'a str,
        mode_id: &'a str,
    ) -> DisplayFuture<'a, Result<()>> {
        Box::pin(async move {
            let _ = build_apply_config(state, connector, mode_id)?;
            let mut st = self
                .state
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
            if let Some(mon) = st.monitors.iter_mut().find(|m| m.connector == connector) {
                if let Some(prev) = mon.current_mode().map(|m| m.id.clone()) {
                    *self
                        .previous_mode
                        .lock()
                        .map_err(|_| AsusiusError::Backend("lock poisoned".into()))? =
                        Some((connector.to_string(), prev));
                }
                for m in &mut mon.modes {
                    m.is_current = m.id == mode_id;
                }
            }
            st.serial = st.serial.saturating_add(1);
            Ok(())
        })
    }
}
