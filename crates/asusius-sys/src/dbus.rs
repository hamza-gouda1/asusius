// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

pub type SharedBusCell = Arc<tokio::sync::OnceCell<zbus::Connection>>;

pub fn new_shared_bus() -> SharedBusCell {
    Arc::new(tokio::sync::OnceCell::new())
}

pub async fn get_or_connect_system(bus: &SharedBusCell) -> Result<&zbus::Connection> {
    bus.get_or_try_init(zbus::Connection::system)
        .await
        .map_err(|e| AsusiusError::BackendUnavailable(format!("system bus unavailable: {e}")))
}

use asusius_core::models::{
    aura_direction_from_name, aura_speed_from_name, FanCurve, GpuAction, GpuBackend, GpuMode,
    GpuStatus, KbdEffect, KbdPowerZoneState, KbdRgbState, PpdHold, PpdStatus, Profile,
};
use asusius_core::{AsusiusError, Result};
use zbus::OwnedVariant;

pub const ASUSD_BUS: &str = "xyz.ljones.Asusd";
pub const PLATFORM_PATH: &str = "/xyz/ljones";
pub const PLATFORM_IFACE: &str = "xyz.ljones.Platform";
pub const FANCURVES_IFACE: &str = "xyz.ljones.FanCurves";
pub const ARMOURY_PATH: &str = "/xyz/ljones/asus_armoury";
pub const ARMOURY_IFACE: &str = "xyz.ljones.AsusArmoury";
pub const AURA_ROOT: &str = "/xyz/ljones/aura";
pub const AURA_IFACE: &str = "xyz.ljones.Aura";

pub const CARDWIRE_BUS: &str = "org.opengamingcollective.cardwire";
pub const CARDWIRE_PATH: &str = "/org/opengamingcollective/cardwire";
pub const CARDWIRE_MODE_IFACE: &str = "org.opengamingcollective.cardwire.Mode";
pub const CARDWIRE_MANAGER_IFACE: &str = "org.opengamingcollective.cardwire.Manager";

pub const SUPERGFX_BUS: &str = "org.supergfxctl.Daemon";
pub const SUPERGFX_PATH: &str = "/org/supergfxctl/Gfx";
pub const SUPERGFX_IFACE: &str = "org.supergfxctl.Daemon";

/// Choose the GPU mode backend: prefer `cardwire`, fall back to legacy `supergfxd`.
pub fn select_gpu_backend(has_cardwire: bool, has_supergfxd: bool) -> Option<GpuBackend> {
    if has_cardwire {
        Some(GpuBackend::Cardwire)
    } else if has_supergfxd {
        Some(GpuBackend::Supergfxd)
    } else {
        None
    }
}

/// Choose the platform control backend: direct `sysfs` first, then optional `asusd`, then `ppd`.
pub fn select_control_backend(
    has_sysfs: bool,
    has_asusd: bool,
    has_ppd: bool,
) -> Option<&'static str> {
    if has_sysfs {
        Some("sysfs")
    } else if has_asusd {
        Some("asusd (optional)")
    } else if has_ppd {
        Some("ppd")
    } else {
        None
    }
}

/// Check whether `asusd` is both permitted (not disabled by `ASUSIUS_DISABLE_ASUSD`) and owned.
pub async fn asusd_is_running(dbus: &dyn DbusTransport) -> bool {
    if asusius_core::config::asusd_disabled_by_env() {
        return false;
    }
    dbus.name_has_owner(ASUSD_BUS).await.unwrap_or(false)
}

/// Decode `org.opengamingcollective.cardwire.Mode` state into a `GpuStatus`.
pub fn decode_cardwire_status(
    mode_u: u32,
    available_u: Vec<u32>,
    manager_status: Option<String>,
) -> Result<GpuStatus> {
    let mode = GpuMode::from_cardwire_u32(mode_u)?;
    let supported = available_u
        .into_iter()
        .filter_map(|v| GpuMode::from_cardwire_u32(v).ok())
        .collect();
    let dgpu_power = manager_status.filter(|s| !s.trim().is_empty());
    Ok(GpuStatus {
        mode,
        supported,
        pending_mode: None,
        pending_action: None,
        dgpu_power,
        backend: GpuBackend::Cardwire,
    })
}

pub const PPD_UPOWER_BUS: &str = "org.freedesktop.UPower.PowerProfiles";
pub const PPD_UPOWER_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";
pub const PPD_HADESS_BUS: &str = "net.hadess.PowerProfiles";
pub const PPD_HADESS_PATH: &str = "/net/hadess/PowerProfiles";

pub const NM_BUS: &str = "org.freedesktop.NetworkManager";
pub const NM_PATH: &str = "/org/freedesktop/NetworkManager";

pub type RawPowerStates = (Vec<(u32, bool, bool, bool, bool)>,);

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub fn speed_to_name(v: u32) -> &'static str {
    match v {
        0 => "Low",
        1 => "Med",
        2 => "High",
        raw => {
            let candidates = [(0xE1u32, "Low"), (0xEB, "Med"), (0xF5, "High")];
            candidates
                .into_iter()
                .min_by_key(|(b, _)| b.abs_diff(raw))
                .map(|(_, n)| n)
                .unwrap_or("Med")
        }
    }
}

pub fn direction_to_name(v: u32) -> &'static str {
    match v {
        0 => "Right",
        1 => "Left",
        2 => "Up",
        3 => "Down",
        _ => "Right",
    }
}

/// asusd 6.3 reports Pulse as variant index 9 in AllModeData but expects discriminant 10 on write.
pub fn aura_mode_from_dbus(v: u32) -> u32 {
    if v == 9 {
        10
    } else {
        v
    }
}

/// Extract direct child `<node name="...">` elements from D-Bus XML introspection
/// while skipping the root `<node>` tag, ignoring `<interface name="...">` elements,
/// and rejecting DOCTYPE/ENTITY expansion attacks.
pub fn parse_introspect_nodes(xml: &str) -> Result<Vec<String>> {
    if xml.len() > (1 << 20) {
        return Err(AsusiusError::BackendUnavailable(
            "introspection reply exceeds 1 MiB".into(),
        ));
    }
    let stripped = strip_single_doctype(xml);
    if stripped.contains("<!DOCTYPE") || stripped.contains("<!ENTITY") {
        return Err(AsusiusError::BackendUnavailable(
            "unusable introspection DTD/ENTITY reply".into(),
        ));
    }
    let Some(root_start) = stripped.find("<node") else {
        return Ok(Vec::new());
    };
    let Some(root_end_rel) = stripped[root_start..].find('>') else {
        return Ok(Vec::new());
    };
    let interior = &stripped[root_start + root_end_rel + 1..];

    let mut nodes = Vec::new();
    for chunk in interior.split("<node").skip(1) {
        if !chunk
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_whitespace())
        {
            continue;
        }
        let Some(tag_end) = chunk.find('>') else {
            continue;
        };
        let attrs = &chunk[..tag_end];
        if let Some(name) = extract_xml_name_attr(attrs) {
            if !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                nodes.push(name.to_string());
            }
        }
    }
    nodes.sort();
    nodes.dedup();
    Ok(nodes)
}

fn extract_xml_name_attr(attrs: &str) -> Option<&str> {
    for (pat, quote) in [("name=\"", '"'), ("name='", '\'')] {
        let mut rest = attrs;
        while let Some(idx) = rest.find(pat) {
            let before_ok = idx == 0
                || rest[..idx]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_whitespace());
            let after = &rest[idx + pat.len()..];
            if before_ok {
                if let Some(end) = after.find(quote) {
                    return Some(&after[..end]);
                }
            }
            rest = after;
        }
    }
    None
}

fn strip_single_doctype(xml: &str) -> String {
    if let Some(start) = xml.find("<!DOCTYPE") {
        if let Some(end_rel) = xml[start..].find('>') {
            let candidate = &xml[start..start + end_rel + 1];
            if !candidate.contains('[') {
                let mut out = String::with_capacity(xml.len());
                out.push_str(&xml[..start]);
                out.push_str(&xml[start + end_rel + 1..]);
                return out;
            }
        }
    }
    xml.to_string()
}

/// Decide whether `LedMode` should be written to `asusd` for the given target mode and TTL.
pub fn should_write_led_mode(
    cached: Option<(u32, std::time::Instant)>,
    target: u32,
    now: std::time::Instant,
    ttl: std::time::Duration,
) -> bool {
    match cached {
        Some((m, ts)) if m == target => now.saturating_duration_since(ts) >= ttl,
        _ => true,
    }
}

/// High-level D-Bus contract abstraction allowing both `zbus` system bus and unit-test mocks.
pub trait DbusTransport: Send + Sync {
    fn name_has_owner<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<bool>>;
    fn get_profile<'a>(&'a self) -> BoxFuture<'a, Result<(Profile, String)>>;
    fn set_profile<'a>(&'a self, profile: Profile) -> BoxFuture<'a, Result<String>>;
    fn get_battery_threshold<'a>(&'a self) -> BoxFuture<'a, Result<i64>>;
    fn set_battery_threshold<'a>(&'a self, percent: i64) -> BoxFuture<'a, Result<()>>;
    fn get_gpu_status<'a>(&'a self) -> BoxFuture<'a, Result<GpuStatus>>;
    fn set_gpu_mode<'a>(&'a self, mode: GpuMode) -> BoxFuture<'a, Result<GpuAction>>;
    fn get_kbd_rgb<'a>(&'a self) -> BoxFuture<'a, Result<KbdRgbState>>;
    fn set_kbd_effect<'a>(&'a self, effect: &'a KbdEffect) -> BoxFuture<'a, Result<()>>;
    fn get_kbd_brightness<'a>(&'a self) -> BoxFuture<'a, Result<(u32, u32)>>;
    fn set_kbd_brightness<'a>(&'a self, level: u32) -> BoxFuture<'a, Result<()>>;
    fn is_metered<'a>(&'a self) -> BoxFuture<'a, Result<bool>>;

    fn get_fan_curves(&self, _profile: Profile) -> BoxFuture<'_, Result<Vec<FanCurve>>> {
        Box::pin(async {
            Err(AsusiusError::BackendUnavailable(
                "fan curves not implemented on transport".into(),
            ))
        })
    }

    fn set_fan_curve<'a>(
        &'a self,
        _profile: Profile,
        _curve: &'a FanCurve,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async {
            Err(AsusiusError::BackendUnavailable(
                "set_fan_curve not implemented on transport".into(),
            ))
        })
    }

    fn reset_fan_curves(&self, _profile: Profile) -> BoxFuture<'_, Result<()>> {
        Box::pin(async {
            Err(AsusiusError::BackendUnavailable(
                "reset_fan_curves not implemented on transport".into(),
            ))
        })
    }

    fn get_platform_attr<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, Result<i64>> {
        Box::pin(async {
            Err(AsusiusError::BackendUnavailable(
                "get_platform_attr not implemented on transport".into(),
            ))
        })
    }

    fn set_platform_attr<'a>(&'a self, _name: &'a str, _value: i64) -> BoxFuture<'a, Result<()>> {
        Box::pin(async {
            Err(AsusiusError::BackendUnavailable(
                "set_platform_attr not implemented on transport".into(),
            ))
        })
    }

    fn one_shot_full_charge(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async {
            Err(AsusiusError::BackendUnavailable(
                "one_shot_full_charge not implemented on transport".into(),
            ))
        })
    }

    fn get_ppd_profile(&self) -> BoxFuture<'_, Result<String>> {
        Box::pin(async {
            Err(AsusiusError::BackendUnavailable(
                "get_ppd_profile not implemented on transport".into(),
            ))
        })
    }

    fn set_ppd_profile<'a>(&'a self, _profile: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async {
            Err(AsusiusError::BackendUnavailable(
                "set_ppd_profile not implemented on transport".into(),
            ))
        })
    }

    fn get_ppd_status(&self) -> BoxFuture<'_, Result<PpdStatus>> {
        Box::pin(async {
            Err(AsusiusError::BackendUnavailable(
                "get_ppd_status not implemented on transport".into(),
            ))
        })
    }

    fn get_kbd_power_states(&self) -> BoxFuture<'_, Result<Vec<KbdPowerZoneState>>> {
        Box::pin(async {
            Err(AsusiusError::BackendUnavailable(
                "get_kbd_power_states not implemented on transport".into(),
            ))
        })
    }

    fn set_kbd_power_states<'a>(
        &'a self,
        _states: &'a [KbdPowerZoneState],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async {
            Err(AsusiusError::BackendUnavailable(
                "set_kbd_power_states not implemented on transport".into(),
            ))
        })
    }

    fn invalidate_kbd_cache<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

pub struct ZbusTransport {
    conn: zbus::Connection,
    aura_path_cache: tokio::sync::RwLock<Option<String>>,
    last_aura_mode: tokio::sync::RwLock<Option<(u32, std::time::Instant)>>,
    allow_asusd: bool,
}

impl ZbusTransport {
    pub async fn system() -> Result<Self> {
        let conn = zbus::Connection::system().await.map_err(|e| {
            AsusiusError::BackendUnavailable(format!("system bus unavailable: {e}"))
        })?;
        Ok(Self::from_connection(conn))
    }

    pub async fn from_shared_bus(bus: &SharedBusCell) -> Result<Self> {
        let conn = get_or_connect_system(bus).await?;
        Ok(Self::from_connection(conn.clone()))
    }

    pub fn from_connection(conn: zbus::Connection) -> Self {
        Self {
            conn,
            aura_path_cache: tokio::sync::RwLock::new(None),
            last_aura_mode: tokio::sync::RwLock::new(None),
            allow_asusd: !asusius_core::config::asusd_disabled_by_env(),
        }
    }

    pub fn with_asusd_enabled(mut self, enabled: bool) -> Self {
        self.allow_asusd = enabled;
        self
    }

    pub fn connection(&self) -> &zbus::Connection {
        &self.conn
    }

    pub async fn asusd_available(&self) -> bool {
        self.allow_asusd && self.name_has_owner(ASUSD_BUS).await.unwrap_or(false)
    }

    async fn ppd_endpoint(&self) -> Option<(&'static str, &'static str)> {
        if self.name_has_owner(PPD_UPOWER_BUS).await.unwrap_or(false) {
            return Some((PPD_UPOWER_BUS, PPD_UPOWER_PATH));
        }
        if self.name_has_owner(PPD_HADESS_BUS).await.unwrap_or(false) {
            return Some((PPD_HADESS_BUS, PPD_HADESS_PATH));
        }
        None
    }

    async fn nocache_proxy<'a>(
        &self,
        dest: &'a str,
        path: &'a str,
        iface: &'a str,
    ) -> Result<zbus::Proxy<'a>> {
        zbus::proxy::Builder::new(&self.conn)
            .destination(dest)
            .path(path)
            .interface(iface)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .map_err(|e| AsusiusError::Backend(e.to_string()))
    }

    async fn resolve_aura_path(&self) -> Result<String> {
        if let Some(cached) = self.aura_path_cache.read().await.clone() {
            return Ok(cached);
        }
        if !self.asusd_available().await {
            return Err(AsusiusError::BackendUnavailable(
                "optional asusd not running or disabled".into(),
            ));
        }
        let intro = self
            .conn
            .call_method(
                Some(ASUSD_BUS),
                AURA_ROOT,
                Some("org.freedesktop.DBus.Introspectable"),
                "Introspect",
                &(),
            )
            .await
            .map_err(|e| AsusiusError::Backend(e.to_string()))?;
        let xml: String = intro
            .body()
            .deserialize()
            .map_err(|e| AsusiusError::Backend(e.to_string()))?;
        let nodes = parse_introspect_nodes(&xml)?;
        let first = nodes.first().ok_or_else(|| {
            AsusiusError::BackendUnavailable("no aura device node under /xyz/ljones/aura".into())
        })?;
        let path = format!("{AURA_ROOT}/{first}");
        *self.aura_path_cache.write().await = Some(path.clone());
        Ok(path)
    }

    async fn clear_aura_cache(&self) {
        *self.aura_path_cache.write().await = None;
        *self.last_aura_mode.write().await = None;
    }
}

/// D-Bus transport used when no system bus is available and simulation is disabled.
/// Never fakes success in memory.
#[derive(Debug, Clone)]
pub struct UnavailableDbusTransport {
    reason: String,
}

impl UnavailableDbusTransport {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }

    fn err<T>(&self) -> BoxFuture<'_, Result<T>> {
        let msg = self.reason.clone();
        Box::pin(async move { Err(AsusiusError::BackendUnavailable(msg)) })
    }
}

impl DbusTransport for UnavailableDbusTransport {
    fn name_has_owner<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, Result<bool>> {
        self.err()
    }
    fn get_profile<'a>(&'a self) -> BoxFuture<'a, Result<(Profile, String)>> {
        self.err()
    }
    fn set_profile<'a>(&'a self, _profile: Profile) -> BoxFuture<'a, Result<String>> {
        self.err()
    }
    fn get_battery_threshold<'a>(&'a self) -> BoxFuture<'a, Result<i64>> {
        self.err()
    }
    fn set_battery_threshold<'a>(&'a self, _percent: i64) -> BoxFuture<'a, Result<()>> {
        self.err()
    }
    fn get_gpu_status<'a>(&'a self) -> BoxFuture<'a, Result<GpuStatus>> {
        self.err()
    }
    fn set_gpu_mode<'a>(&'a self, _mode: GpuMode) -> BoxFuture<'a, Result<GpuAction>> {
        self.err()
    }
    fn get_kbd_rgb<'a>(&'a self) -> BoxFuture<'a, Result<KbdRgbState>> {
        self.err()
    }
    fn set_kbd_effect<'a>(&'a self, _effect: &'a KbdEffect) -> BoxFuture<'a, Result<()>> {
        self.err()
    }
    fn get_kbd_brightness<'a>(&'a self) -> BoxFuture<'a, Result<(u32, u32)>> {
        self.err()
    }
    fn set_kbd_brightness<'a>(&'a self, _level: u32) -> BoxFuture<'a, Result<()>> {
        self.err()
    }
    fn is_metered<'a>(&'a self) -> BoxFuture<'a, Result<bool>> {
        self.err()
    }
}

/// Production system-bus transport that lazily connects and reconnects instead of falling back
/// to a mock transport.
pub struct ReconnectingZbusTransport {
    inner: tokio::sync::RwLock<Option<Arc<ZbusTransport>>>,
    last_err: Mutex<Option<String>>,
}

impl ReconnectingZbusTransport {
    pub async fn connect_or_lazy() -> Self {
        match ZbusTransport::system().await {
            Ok(z) => Self {
                inner: tokio::sync::RwLock::new(Some(Arc::new(z))),
                last_err: Mutex::new(None),
            },
            Err(e) => {
                let msg = e.to_string();
                eprintln!(
                    "asusiusd: system D-Bus unavailable ({msg}); retrying on demand (using verified sysfs fallbacks where supported)"
                );
                Self {
                    inner: tokio::sync::RwLock::new(None),
                    last_err: Mutex::new(Some(msg)),
                }
            }
        }
    }

    pub fn disconnected(reason: impl Into<String>) -> Self {
        Self {
            inner: tokio::sync::RwLock::new(None),
            last_err: Mutex::new(Some(reason.into())),
        }
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_err.lock().ok().and_then(|g| g.clone())
    }

    async fn get_or_connect(&self) -> Result<Arc<ZbusTransport>> {
        if let Some(t) = self.inner.read().await.as_ref().cloned() {
            return Ok(t);
        }
        let mut w = self.inner.write().await;
        if let Some(t) = w.as_ref().cloned() {
            return Ok(t);
        }
        match ZbusTransport::system().await {
            Ok(z) => {
                let arc = Arc::new(z);
                *w = Some(Arc::clone(&arc));
                if let Ok(mut g) = self.last_err.lock() {
                    *g = None;
                }
                Ok(arc)
            }
            Err(e) => {
                let msg = e.to_string();
                if let Ok(mut g) = self.last_err.lock() {
                    *g = Some(msg);
                }
                Err(e)
            }
        }
    }

    async fn drop_if_bus_error<T>(&self, res: Result<T>) -> Result<T> {
        if let Err(AsusiusError::BackendUnavailable(_)) = &res {
            let conn = self.inner.read().await.as_ref().map(|t| t.conn.clone());
            let bus_alive = match conn {
                Some(c) => c
                    .call_method(
                        Some("org.freedesktop.DBus"),
                        "/org/freedesktop/DBus",
                        Some("org.freedesktop.DBus"),
                        "GetId",
                        &(),
                    )
                    .await
                    .is_ok(),
                None => false,
            };
            if !bus_alive {
                *self.inner.write().await = None;
            }
        }
        res
    }
}

impl DbusTransport for ReconnectingZbusTransport {
    fn name_has_owner<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.name_has_owner(name).await;
            self.drop_if_bus_error(r).await
        })
    }
    fn get_profile<'a>(&'a self) -> BoxFuture<'a, Result<(Profile, String)>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.get_profile().await;
            self.drop_if_bus_error(r).await
        })
    }
    fn set_profile<'a>(&'a self, profile: Profile) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.set_profile(profile).await;
            self.drop_if_bus_error(r).await
        })
    }
    fn get_battery_threshold<'a>(&'a self) -> BoxFuture<'a, Result<i64>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.get_battery_threshold().await;
            self.drop_if_bus_error(r).await
        })
    }
    fn set_battery_threshold<'a>(&'a self, percent: i64) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.set_battery_threshold(percent).await;
            self.drop_if_bus_error(r).await
        })
    }
    fn get_gpu_status<'a>(&'a self) -> BoxFuture<'a, Result<GpuStatus>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.get_gpu_status().await;
            self.drop_if_bus_error(r).await
        })
    }
    fn set_gpu_mode<'a>(&'a self, mode: GpuMode) -> BoxFuture<'a, Result<GpuAction>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.set_gpu_mode(mode).await;
            self.drop_if_bus_error(r).await
        })
    }
    fn get_kbd_rgb<'a>(&'a self) -> BoxFuture<'a, Result<KbdRgbState>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.get_kbd_rgb().await;
            self.drop_if_bus_error(r).await
        })
    }
    fn set_kbd_effect<'a>(&'a self, effect: &'a KbdEffect) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.set_kbd_effect(effect).await;
            self.drop_if_bus_error(r).await
        })
    }
    fn get_kbd_brightness<'a>(&'a self) -> BoxFuture<'a, Result<(u32, u32)>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.get_kbd_brightness().await;
            self.drop_if_bus_error(r).await
        })
    }
    fn set_kbd_brightness<'a>(&'a self, level: u32) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.set_kbd_brightness(level).await;
            self.drop_if_bus_error(r).await
        })
    }
    fn is_metered<'a>(&'a self) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.is_metered().await;
            self.drop_if_bus_error(r).await
        })
    }
    fn get_fan_curves(&self, profile: Profile) -> BoxFuture<'_, Result<Vec<FanCurve>>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.get_fan_curves(profile).await;
            self.drop_if_bus_error(r).await
        })
    }
    fn set_fan_curve<'a>(
        &'a self,
        profile: Profile,
        curve: &'a FanCurve,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.set_fan_curve(profile, curve).await;
            self.drop_if_bus_error(r).await
        })
    }
    fn reset_fan_curves(&self, profile: Profile) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.reset_fan_curves(profile).await;
            self.drop_if_bus_error(r).await
        })
    }
    fn get_platform_attr<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<i64>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.get_platform_attr(name).await;
            self.drop_if_bus_error(r).await
        })
    }
    fn set_platform_attr<'a>(&'a self, name: &'a str, value: i64) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.set_platform_attr(name, value).await;
            self.drop_if_bus_error(r).await
        })
    }
    fn one_shot_full_charge(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.one_shot_full_charge().await;
            self.drop_if_bus_error(r).await
        })
    }
    fn get_ppd_profile(&self) -> BoxFuture<'_, Result<String>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.get_ppd_profile().await;
            self.drop_if_bus_error(r).await
        })
    }
    fn set_ppd_profile<'a>(&'a self, profile: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.set_ppd_profile(profile).await;
            self.drop_if_bus_error(r).await
        })
    }
    fn get_ppd_status(&self) -> BoxFuture<'_, Result<PpdStatus>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.get_ppd_status().await;
            self.drop_if_bus_error(r).await
        })
    }
    fn get_kbd_power_states(&self) -> BoxFuture<'_, Result<Vec<KbdPowerZoneState>>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.get_kbd_power_states().await;
            self.drop_if_bus_error(r).await
        })
    }
    fn set_kbd_power_states<'a>(
        &'a self,
        states: &'a [KbdPowerZoneState],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let t = self.get_or_connect().await?;
            let r = t.set_kbd_power_states(states).await;
            self.drop_if_bus_error(r).await
        })
    }
    fn invalidate_kbd_cache<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some(t) = self.inner.read().await.as_ref() {
                t.invalidate_kbd_cache().await;
            }
        })
    }
}

type RawModeTuple = (u32, u32, (u8, u8, u8), (u8, u8, u8), String, String);

fn tuple_to_kbd_effect(raw: RawModeTuple) -> KbdEffect {
    KbdEffect {
        mode: aura_mode_from_dbus(raw.0),
        zone: raw.1,
        colour1: [raw.2 .0, raw.2 .1, raw.2 .2],
        colour2: [raw.3 .0, raw.3 .1, raw.3 .2],
        speed: aura_speed_from_name(&raw.4),
        direction: aura_direction_from_name(&raw.5),
    }
}

type RawFanTuple = (String, [u8; 8], [u8; 8], bool);

fn valid_attr_name(name: &str) -> Result<()> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(AsusiusError::Validation(format!(
            "bad armoury attribute name {name:?}"
        )));
    }
    Ok(())
}

impl DbusTransport for ZbusTransport {
    fn name_has_owner<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let reply = self
                .conn
                .call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus"),
                    "NameHasOwner",
                    &(name,),
                )
                .await
                .map_err(|e| AsusiusError::BackendUnavailable(e.to_string()))?;
            reply
                .body()
                .deserialize::<bool>()
                .map_err(|e| AsusiusError::Backend(e.to_string()))
        })
    }

    fn get_profile<'a>(&'a self) -> BoxFuture<'a, Result<(Profile, String)>> {
        Box::pin(async move {
            if self.asusd_available().await {
                let proxy = self
                    .nocache_proxy(ASUSD_BUS, PLATFORM_PATH, PLATFORM_IFACE)
                    .await?;
                let id: u32 = proxy
                    .get_property("PlatformProfile")
                    .await
                    .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                return Ok((Profile::from_asusd_id(id)?, "asusd".into()));
            }
            if let Some((bus, path)) = self.ppd_endpoint().await {
                let proxy = self.nocache_proxy(bus, path, bus).await?;
                let raw: String = proxy
                    .get_property("ActiveProfile")
                    .await
                    .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                return Ok((Profile::parse(&raw)?, "ppd".into()));
            }
            Err(AsusiusError::BackendUnavailable(
                "neither optional asusd nor power-profiles-daemon on system bus".into(),
            ))
        })
    }

    fn set_profile<'a>(&'a self, profile: Profile) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            // Prefer passwordless power-profiles-daemon first: fast (~10-20ms) and avoids
            // blocking on optional asusd's synchronous fan-curve / armoury updates.
            if let Some((bus, path)) = self.ppd_endpoint().await {
                if let Ok(proxy) = self.nocache_proxy(bus, path, bus).await {
                    if proxy
                        .set_property("ActiveProfile", profile.ppd_name())
                        .await
                        .is_ok()
                    {
                        return Ok("ppd".into());
                    }
                }
            }
            if self.asusd_available().await {
                let proxy = self
                    .nocache_proxy(ASUSD_BUS, PLATFORM_PATH, PLATFORM_IFACE)
                    .await?;
                proxy
                    .set_property("PlatformProfile", profile.asusd_id())
                    .await
                    .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                return Ok("asusd".into());
            }
            Err(AsusiusError::BackendUnavailable(
                "neither power-profiles-daemon nor optional asusd on system bus".into(),
            ))
        })
    }

    fn get_battery_threshold<'a>(&'a self) -> BoxFuture<'a, Result<i64>> {
        Box::pin(async move {
            if !self.asusd_available().await {
                return Err(AsusiusError::BackendUnavailable("asusd not running".into()));
            }
            let proxy = self
                .nocache_proxy(ASUSD_BUS, PLATFORM_PATH, PLATFORM_IFACE)
                .await?;
            let val: u8 = proxy
                .get_property("ChargeControlEndThreshold")
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            Ok(i64::from(val))
        })
    }

    fn set_battery_threshold<'a>(&'a self, percent: i64) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            asusius_core::validate_charge_limit(percent)?;
            if !self.asusd_available().await {
                return Err(AsusiusError::BackendUnavailable("asusd not running".into()));
            }
            let proxy = self
                .nocache_proxy(ASUSD_BUS, PLATFORM_PATH, PLATFORM_IFACE)
                .await?;
            proxy
                .set_property("ChargeControlEndThreshold", percent as u8)
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            Ok(())
        })
    }

    fn get_gpu_status<'a>(&'a self) -> BoxFuture<'a, Result<GpuStatus>> {
        Box::pin(async move {
            let has_cardwire = self.name_has_owner(CARDWIRE_BUS).await.unwrap_or(false);
            let has_supergfx = if has_cardwire {
                false
            } else {
                self.name_has_owner(SUPERGFX_BUS).await.unwrap_or(false)
            };
            match select_gpu_backend(has_cardwire, has_supergfx) {
                Some(GpuBackend::Cardwire) => {
                    let mode_proxy = self
                        .nocache_proxy(CARDWIRE_BUS, CARDWIRE_PATH, CARDWIRE_MODE_IFACE)
                        .await?;
                    let mode_u: u32 = mode_proxy
                        .get_property("Mode")
                        .await
                        .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                    let available_u: Vec<u32> = mode_proxy
                        .call("AvailableModes", &())
                        .await
                        .unwrap_or_default();
                    let manager_status = match self
                        .nocache_proxy(CARDWIRE_BUS, CARDWIRE_PATH, CARDWIRE_MANAGER_IFACE)
                        .await
                    {
                        Ok(mgr) => mgr.call::<_, _, String>("Status", &()).await.ok(),
                        Err(_) => None,
                    };
                    decode_cardwire_status(mode_u, available_u, manager_status)
                }
                Some(GpuBackend::Supergfxd) => {
                    let proxy = self
                        .nocache_proxy(SUPERGFX_BUS, SUPERGFX_PATH, SUPERGFX_IFACE)
                        .await?;
                    let mode_u: u32 = proxy
                        .call("Mode", &())
                        .await
                        .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                    let supported_u: Vec<u32> =
                        proxy.call("Supported", &()).await.unwrap_or_default();
                    let pending_u: Option<u32> = proxy.call("PendingMode", &()).await.ok();
                    let action_u: Option<u32> = proxy.call("PendingUserAction", &()).await.ok();
                    let power: Option<String> = proxy.call("Power", &()).await.ok();

                    let pending_mode = pending_u
                        .and_then(|v| GpuMode::from_u32(v).ok())
                        .filter(|&m| m != GpuMode::None);
                    let pending_action = action_u
                        .and_then(|v| GpuAction::from_u32(v).ok())
                        .filter(|&a| a != GpuAction::Nothing);
                    Ok(GpuStatus {
                        mode: GpuMode::from_u32(mode_u)?,
                        supported: supported_u
                            .into_iter()
                            .filter_map(|v| GpuMode::from_u32(v).ok())
                            .collect(),
                        pending_mode,
                        pending_action,
                        dgpu_power: power,
                        backend: GpuBackend::Supergfxd,
                    })
                }
                None => Err(AsusiusError::BackendUnavailable(
                    "neither cardwire nor supergfxd is running".into(),
                )),
            }
        })
    }

    fn set_gpu_mode<'a>(&'a self, mode: GpuMode) -> BoxFuture<'a, Result<GpuAction>> {
        Box::pin(async move {
            let has_cardwire = self.name_has_owner(CARDWIRE_BUS).await.unwrap_or(false);
            let has_supergfx = if has_cardwire {
                false
            } else {
                self.name_has_owner(SUPERGFX_BUS).await.unwrap_or(false)
            };
            match select_gpu_backend(has_cardwire, has_supergfx) {
                Some(GpuBackend::Cardwire) => {
                    let raw = mode.to_cardwire_u32().ok_or_else(|| {
                        AsusiusError::Validation(format!(
                            "GPU mode '{}' is not supported by cardwire",
                            mode.as_str()
                        ))
                    })?;
                    let mode_proxy = self
                        .nocache_proxy(CARDWIRE_BUS, CARDWIRE_PATH, CARDWIRE_MODE_IFACE)
                        .await?;
                    mode_proxy
                        .set_property("Mode", raw)
                        .await
                        .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                    Ok(GpuAction::Nothing)
                }
                Some(GpuBackend::Supergfxd) => {
                    let raw = mode.to_supergfx_u32().ok_or_else(|| {
                        AsusiusError::Validation(format!(
                            "GPU mode '{}' is not supported by legacy supergfxd",
                            mode.as_str()
                        ))
                    })?;
                    let proxy = self
                        .nocache_proxy(SUPERGFX_BUS, SUPERGFX_PATH, SUPERGFX_IFACE)
                        .await?;
                    let act: u32 = proxy
                        .call("SetMode", &(raw,))
                        .await
                        .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                    GpuAction::from_u32(act)
                }
                None => Err(AsusiusError::BackendUnavailable(
                    "neither cardwire nor supergfxd is running".into(),
                )),
            }
        })
    }

    fn get_kbd_rgb<'a>(&'a self) -> BoxFuture<'a, Result<KbdRgbState>> {
        Box::pin(async move {
            let aura_path = self.resolve_aura_path().await?;
            let prop_proxy = self
                .nocache_proxy(ASUSD_BUS, &aura_path, "org.freedesktop.DBus.Properties")
                .await?;
            let reply: Result<HashMap<String, OwnedVariant>> = prop_proxy
                .call("GetAll", &(AURA_IFACE,))
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()));
            let props = match reply {
                Ok(m) => m,
                Err(e) => {
                    self.clear_aura_cache().await;
                    return Err(e);
                }
            };
            let mode = props
                .get("LedMode")
                .and_then(|v| u32::try_from(v.clone()).ok())
                .map(aura_mode_from_dbus)
                .unwrap_or(0);
            let mode_data = props
                .get("LedModeData")
                .and_then(|v| RawModeTuple::try_from(v.clone()).ok())
                .map(tuple_to_kbd_effect)
                .unwrap_or_default();
            let supported_modes = props
                .get("SupportedBasicModes")
                .and_then(|v| Vec::<u32>::try_from(v.clone()).ok())
                .map(|vs| vs.into_iter().map(aura_mode_from_dbus).collect())
                .unwrap_or_default();
            let device_type = props
                .get("DeviceType")
                .and_then(|v| u32::try_from(v.clone()).ok())
                .unwrap_or(0);
            let brightness = props
                .get("Brightness")
                .and_then(|v| u32::try_from(v.clone()).ok())
                .unwrap_or(0);
            let supported_brightness = props
                .get("SupportedBrightness")
                .and_then(|v| Vec::<u32>::try_from(v.clone()).ok())
                .unwrap_or_else(|| vec![0, 1, 2, 3]);

            let aura_proxy = self
                .nocache_proxy(ASUSD_BUS, &aura_path, AURA_IFACE)
                .await?;
            let raw_all: HashMap<u32, RawModeTuple> = aura_proxy
                .call("AllModeData", &())
                .await
                .unwrap_or_default();
            let builtins = raw_all
                .into_iter()
                .map(|(k, v)| (aura_mode_from_dbus(k), tuple_to_kbd_effect(v)))
                .collect();

            *self.last_aura_mode.write().await = Some((mode, std::time::Instant::now()));
            Ok(KbdRgbState {
                mode,
                mode_data,
                supported_modes,
                device_type,
                brightness,
                supported_brightness,
                builtins,
            })
        })
    }

    fn set_kbd_effect<'a>(&'a self, effect: &'a KbdEffect) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            effect.validate()?;
            let aura_path = self.resolve_aura_path().await?;
            let proxy = self
                .nocache_proxy(ASUSD_BUS, &aura_path, AURA_IFACE)
                .await?;
            let payload = (
                effect.mode,
                effect.zone,
                (effect.colour1[0], effect.colour1[1], effect.colour1[2]),
                (effect.colour2[0], effect.colour2[1], effect.colour2[2]),
                speed_to_name(effect.speed),
                direction_to_name(effect.direction),
            );
            if let Err(e) = proxy.set_property("LedModeData", payload).await {
                self.clear_aura_cache().await;
                return Err(AsusiusError::Backend(e.to_string()));
            }
            let cached_mode = *self.last_aura_mode.read().await;
            let now = std::time::Instant::now();
            if should_write_led_mode(
                cached_mode,
                effect.mode,
                now,
                std::time::Duration::from_secs(2),
            ) && proxy.set_property("LedMode", effect.mode).await.is_ok()
            {
                *self.last_aura_mode.write().await = Some((effect.mode, now));
            }
            Ok(())
        })
    }

    fn invalidate_kbd_cache<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            *self.last_aura_mode.write().await = None;
        })
    }

    fn get_kbd_brightness<'a>(&'a self) -> BoxFuture<'a, Result<(u32, u32)>> {
        Box::pin(async move {
            let aura_path = self.resolve_aura_path().await?;
            let proxy = self
                .nocache_proxy(ASUSD_BUS, &aura_path, AURA_IFACE)
                .await?;
            let bri: u32 = match proxy.get_property("Brightness").await {
                Ok(v) => v,
                Err(e) => {
                    self.clear_aura_cache().await;
                    return Err(AsusiusError::Backend(e.to_string()));
                }
            };
            let levels: Vec<u32> = proxy
                .get_property("SupportedBrightness")
                .await
                .unwrap_or_default();
            let max = levels.into_iter().max().unwrap_or(3).max(1);
            Ok((bri, max))
        })
    }

    fn set_kbd_brightness<'a>(&'a self, level: u32) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let aura_path = self.resolve_aura_path().await?;
            let proxy = self
                .nocache_proxy(ASUSD_BUS, &aura_path, AURA_IFACE)
                .await?;
            if let Err(e) = proxy.set_property("Brightness", level).await {
                self.clear_aura_cache().await;
                return Err(AsusiusError::Backend(e.to_string()));
            }
            Ok(())
        })
    }

    fn is_metered<'a>(&'a self) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let proxy = self.nocache_proxy(NM_BUS, NM_PATH, NM_BUS).await?;
            let num: u32 = proxy
                .get_property("Metered")
                .await
                .map_err(|e| AsusiusError::BackendUnavailable(e.to_string()))?;
            Ok(matches!(num, 1 | 3))
        })
    }

    fn get_fan_curves(&self, profile: Profile) -> BoxFuture<'_, Result<Vec<FanCurve>>> {
        Box::pin(async move {
            if !self.asusd_available().await {
                return Err(AsusiusError::BackendUnavailable("asusd not running".into()));
            }
            let proxy = self
                .nocache_proxy(ASUSD_BUS, PLATFORM_PATH, FANCURVES_IFACE)
                .await?;
            let rows: Vec<RawFanTuple> = proxy
                .call("FanCurveData", &(profile.asusd_id(),))
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            let mut out = Vec::with_capacity(rows.len());
            for (fan, pwms, temps, enabled) in rows {
                let temps_i: Vec<i64> = temps.into_iter().map(i64::from).collect();
                let pwms_i: Vec<i64> = pwms.into_iter().map(i64::from).collect();
                out.push(FanCurve::from_lists(fan, &temps_i, &pwms_i, enabled)?);
            }
            Ok(out)
        })
    }

    fn set_fan_curve<'a>(
        &'a self,
        profile: Profile,
        curve: &'a FanCurve,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            curve.validate()?;
            if !self.asusd_available().await {
                return Err(AsusiusError::BackendUnavailable("asusd not running".into()));
            }
            let mut pwms = [0u8; 8];
            let mut temps = [0u8; 8];
            for (idx, pt) in curve.points.iter().enumerate() {
                pwms[idx] = pt.pwm as u8;
                temps[idx] = pt.temp as u8;
            }
            let payload = (
                profile.asusd_id(),
                (curve.fan.as_str(), pwms, temps, curve.enabled),
            );
            let proxy = self
                .nocache_proxy(ASUSD_BUS, PLATFORM_PATH, FANCURVES_IFACE)
                .await?;
            proxy
                .call::<_, _, ()>("SetFanCurve", &payload)
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))
        })
    }

    fn reset_fan_curves(&self, profile: Profile) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            if !self.asusd_available().await {
                return Err(AsusiusError::BackendUnavailable("asusd not running".into()));
            }
            let proxy = self
                .nocache_proxy(ASUSD_BUS, PLATFORM_PATH, FANCURVES_IFACE)
                .await?;
            proxy
                .call::<_, _, ()>("SetCurvesToDefaults", &(profile.asusd_id(),))
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))
        })
    }

    fn get_platform_attr<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<i64>> {
        Box::pin(async move {
            valid_attr_name(name)?;
            if !self.asusd_available().await {
                return Err(AsusiusError::BackendUnavailable("asusd not running".into()));
            }
            let path = format!("{ARMOURY_PATH}/{name}");
            let proxy = self.nocache_proxy(ASUSD_BUS, &path, ARMOURY_IFACE).await?;
            let val: i32 = proxy
                .get_property("CurrentValue")
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            Ok(i64::from(val))
        })
    }

    fn set_platform_attr<'a>(&'a self, name: &'a str, value: i64) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            valid_attr_name(name)?;
            if !self.asusd_available().await {
                return Err(AsusiusError::BackendUnavailable("asusd not running".into()));
            }
            let path = format!("{ARMOURY_PATH}/{name}");
            let proxy = self.nocache_proxy(ASUSD_BUS, &path, ARMOURY_IFACE).await?;
            let val_i32 = i32::try_from(value).map_err(|_| {
                AsusiusError::Validation(format!("{name}: {value} out of i32 range"))
            })?;
            proxy
                .set_property("CurrentValue", val_i32)
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))
        })
    }

    fn one_shot_full_charge(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            if !self.asusd_available().await {
                return Err(AsusiusError::BackendUnavailable("asusd not running".into()));
            }
            let proxy = self
                .nocache_proxy(ASUSD_BUS, PLATFORM_PATH, PLATFORM_IFACE)
                .await?;
            proxy
                .call::<_, _, ()>("OneShotFullCharge", &())
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))
        })
    }

    fn get_ppd_profile(&self) -> BoxFuture<'_, Result<String>> {
        Box::pin(async move {
            let (bus, path) = self.ppd_endpoint().await.ok_or_else(|| {
                AsusiusError::BackendUnavailable("power-profiles-daemon unavailable".into())
            })?;
            let proxy = self.nocache_proxy(bus, path, bus).await?;
            let raw: String = proxy
                .get_property("ActiveProfile")
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            Ok(raw)
        })
    }

    fn set_ppd_profile<'a>(&'a self, profile: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if !matches!(profile, "power-saver" | "balanced" | "performance") {
                return Err(AsusiusError::Validation(format!(
                    "invalid PPD profile {profile:?}"
                )));
            }
            let (bus, path) = self.ppd_endpoint().await.ok_or_else(|| {
                AsusiusError::BackendUnavailable("power-profiles-daemon unavailable".into())
            })?;
            let proxy = self.nocache_proxy(bus, path, bus).await?;
            proxy
                .set_property("ActiveProfile", profile)
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))
        })
    }

    fn get_ppd_status(&self) -> BoxFuture<'_, Result<PpdStatus>> {
        Box::pin(async move {
            let (bus, path) = self.ppd_endpoint().await.ok_or_else(|| {
                AsusiusError::BackendUnavailable("power-profiles-daemon unavailable".into())
            })?;
            let prop_proxy = self
                .nocache_proxy(bus, path, "org.freedesktop.DBus.Properties")
                .await?;
            let props: HashMap<String, OwnedVariant> = prop_proxy
                .call("GetAll", &(bus,))
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            let str_prop = |k: &str| {
                props
                    .get(k)
                    .and_then(|v| String::try_from(v.clone()).ok())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            };
            let active_profile = str_prop("ActiveProfile");
            let degraded = str_prop("PerformanceDegraded");
            let inhibited = str_prop("PerformanceInhibited");
            let mut holds = Vec::new();
            if let Some(raw_holds) = props
                .get("ActiveProfileHolds")
                .and_then(|v| Vec::<HashMap<String, OwnedVariant>>::try_from(v.clone()).ok())
            {
                for item in raw_holds {
                    let s = |k: &str| {
                        item.get(k)
                            .and_then(|v| String::try_from(v.clone()).ok())
                            .unwrap_or_default()
                    };
                    let application_id = s("ApplicationId");
                    let profile = s("Profile");
                    let reason = s("Reason");
                    if !application_id.is_empty() || !profile.is_empty() || !reason.is_empty() {
                        holds.push(PpdHold {
                            application_id,
                            profile,
                            reason,
                        });
                    }
                }
            }
            Ok(PpdStatus {
                active_profile,
                degraded,
                inhibited,
                holds,
            })
        })
    }

    fn get_kbd_power_states(&self) -> BoxFuture<'_, Result<Vec<KbdPowerZoneState>>> {
        Box::pin(async move {
            let aura_path = self.resolve_aura_path().await?;
            let proxy = self
                .nocache_proxy(ASUSD_BUS, &aura_path, AURA_IFACE)
                .await?;
            let zones: Vec<u32> = proxy
                .get_property("SupportedPowerZones")
                .await
                .unwrap_or_default();
            if zones.is_empty() {
                return Err(AsusiusError::BackendUnavailable(
                    "power-state lighting unsupported".into(),
                ));
            }
            let (raw,): RawPowerStates = match proxy.get_property("LedPower").await {
                Ok(v) => v,
                Err(e) => {
                    self.clear_aura_cache().await;
                    return Err(AsusiusError::BackendUnavailable(e.to_string()));
                }
            };
            Ok(raw
                .into_iter()
                .map(|(zone, boot, awake, sleep, shutdown)| KbdPowerZoneState {
                    zone,
                    boot,
                    awake,
                    sleep,
                    shutdown,
                })
                .collect())
        })
    }

    fn set_kbd_power_states<'a>(
        &'a self,
        states: &'a [KbdPowerZoneState],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let aura_path = self.resolve_aura_path().await?;
            let proxy = self
                .nocache_proxy(ASUSD_BUS, &aura_path, AURA_IFACE)
                .await?;
            let entries: Vec<(u32, bool, bool, bool, bool)> = states
                .iter()
                .map(|s| (s.zone, s.boot, s.awake, s.sleep, s.shutdown))
                .collect();
            if let Err(e) = proxy.set_property("LedPower", (entries,)).await {
                self.clear_aura_cache().await;
                return Err(AsusiusError::Backend(e.to_string()));
            }
            Ok(())
        })
    }
}

/// Deterministic in-memory mock transport for unit and contract tests.
#[derive(Debug)]
pub struct MockDbusTransport {
    pub owners: Mutex<BTreeMap<String, bool>>,
    pub profile: Mutex<Profile>,
    pub threshold: Mutex<i64>,
    pub gpu_status: Mutex<GpuStatus>,
    pub metered: Mutex<bool>,
    pub kbd_effects: Mutex<Vec<KbdEffect>>,
    pub kbd_rgb: Mutex<KbdRgbState>,
    pub kbd_brightness: Mutex<(u32, u32)>,
    pub fail_kbd_writes: Mutex<bool>,
    pub fan_curves: Mutex<BTreeMap<Profile, Vec<FanCurve>>>,
    pub platform_attrs: Mutex<BTreeMap<String, i64>>,
    pub one_shot_count: Mutex<u32>,
    pub ppd_profile: Mutex<String>,
    pub ppd_holds: Mutex<Vec<PpdHold>>,
    pub kbd_power_states: Mutex<Vec<KbdPowerZoneState>>,
}

fn default_mock_curves() -> BTreeMap<Profile, Vec<FanCurve>> {
    use asusius_core::models::FanPoint;
    let pts = |offset: i64| {
        [30, 40, 50, 60, 70, 80, 90, 95]
            .into_iter()
            .zip([20, 40, 70, 110, 150, 190, 230, 255])
            .map(|(t, p)| FanPoint {
                temp: t,
                pwm: (p + offset).clamp(0, 255),
            })
            .collect::<Vec<_>>()
    };
    let mut map = BTreeMap::new();
    for (prof, off) in [
        (Profile::Quiet, -20),
        (Profile::Balanced, 0),
        (Profile::Performance, 20),
    ] {
        map.insert(
            prof,
            vec![
                FanCurve {
                    fan: "cpu".into(),
                    points: pts(off),
                    enabled: true,
                },
                FanCurve {
                    fan: "gpu".into(),
                    points: pts(off),
                    enabled: true,
                },
            ],
        );
    }
    map
}

impl Default for MockDbusTransport {
    fn default() -> Self {
        let mut owners = BTreeMap::new();
        owners.insert(ASUSD_BUS.into(), true);
        owners.insert(SUPERGFX_BUS.into(), true);
        owners.insert(PPD_UPOWER_BUS.into(), true);
        let mut attrs = BTreeMap::new();
        attrs.insert("panel_overdrive".into(), 1);
        Self {
            owners: Mutex::new(owners),
            profile: Mutex::new(Profile::Balanced),
            threshold: Mutex::new(80),
            gpu_status: Mutex::new(GpuStatus {
                mode: GpuMode::Hybrid,
                supported: vec![GpuMode::Integrated, GpuMode::Hybrid],
                pending_mode: None,
                pending_action: None,
                dgpu_power: Some("suspended".into()),
                backend: GpuBackend::Supergfxd,
            }),
            metered: Mutex::new(false),
            kbd_effects: Mutex::new(Vec::new()),
            kbd_rgb: Mutex::new(KbdRgbState::default()),
            kbd_brightness: Mutex::new((3, 3)),
            fail_kbd_writes: Mutex::new(false),
            fan_curves: Mutex::new(default_mock_curves()),
            platform_attrs: Mutex::new(attrs),
            one_shot_count: Mutex::new(0),
            ppd_profile: Mutex::new("balanced".into()),
            ppd_holds: Mutex::new(Vec::new()),
            kbd_power_states: Mutex::new(vec![KbdPowerZoneState {
                zone: 1,
                boot: true,
                awake: true,
                sleep: true,
                shutdown: false,
            }]),
        }
    }
}

impl MockDbusTransport {
    /// Mock transport configured with `cardwire` as the active GPU mode backend.
    pub fn with_cardwire() -> Self {
        let mock = Self::default();
        if let Ok(mut owners) = mock.owners.lock() {
            owners.insert(CARDWIRE_BUS.into(), true);
            owners.insert(SUPERGFX_BUS.into(), false);
        }
        if let Ok(mut st) = mock.gpu_status.lock() {
            st.mode = GpuMode::Hybrid;
            st.supported = vec![GpuMode::Integrated, GpuMode::Hybrid, GpuMode::Smart];
            st.pending_mode = None;
            st.pending_action = None;
            st.backend = GpuBackend::Cardwire;
        }
        mock
    }
}

impl DbusTransport for MockDbusTransport {
    fn name_has_owner<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            Ok(*self
                .owners
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
                .get(name)
                .unwrap_or(&false))
        })
    }

    fn get_profile<'a>(&'a self) -> BoxFuture<'a, Result<(Profile, String)>> {
        Box::pin(async move {
            let p = *self
                .profile
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
            Ok((p, "asusd".into()))
        })
    }

    fn set_profile<'a>(&'a self, profile: Profile) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            *self
                .profile
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))? = profile;
            Ok("asusd".into())
        })
    }

    fn get_battery_threshold<'a>(&'a self) -> BoxFuture<'a, Result<i64>> {
        Box::pin(async move {
            Ok(*self
                .threshold
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?)
        })
    }

    fn set_battery_threshold<'a>(&'a self, percent: i64) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            asusius_core::validate_charge_limit(percent)?;
            *self
                .threshold
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))? = percent;
            Ok(())
        })
    }

    fn get_gpu_status<'a>(&'a self) -> BoxFuture<'a, Result<GpuStatus>> {
        Box::pin(async move {
            let (has_cardwire, has_supergfx) = {
                let owners = self
                    .owners
                    .lock()
                    .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
                (
                    *owners.get(CARDWIRE_BUS).unwrap_or(&false),
                    *owners.get(SUPERGFX_BUS).unwrap_or(&false),
                )
            };
            let backend = select_gpu_backend(has_cardwire, has_supergfx).ok_or_else(|| {
                AsusiusError::BackendUnavailable("neither cardwire nor supergfxd is running".into())
            })?;
            let mut st = self
                .gpu_status
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
                .clone();
            st.backend = backend;
            if backend == GpuBackend::Cardwire {
                st.pending_mode = None;
                st.pending_action = None;
            }
            Ok(st)
        })
    }

    fn set_gpu_mode<'a>(&'a self, mode: GpuMode) -> BoxFuture<'a, Result<GpuAction>> {
        Box::pin(async move {
            let (has_cardwire, has_supergfx) = {
                let owners = self
                    .owners
                    .lock()
                    .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
                (
                    *owners.get(CARDWIRE_BUS).unwrap_or(&false),
                    *owners.get(SUPERGFX_BUS).unwrap_or(&false),
                )
            };
            let backend = select_gpu_backend(has_cardwire, has_supergfx).ok_or_else(|| {
                AsusiusError::BackendUnavailable("neither cardwire nor supergfxd is running".into())
            })?;
            let mut st = self
                .gpu_status
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
            match backend {
                GpuBackend::Cardwire => {
                    mode.to_cardwire_u32().ok_or_else(|| {
                        AsusiusError::Validation(format!(
                            "GPU mode '{}' is not supported by cardwire",
                            mode.as_str()
                        ))
                    })?;
                    st.mode = mode;
                    st.pending_mode = None;
                    st.pending_action = None;
                    st.backend = GpuBackend::Cardwire;
                    Ok(GpuAction::Nothing)
                }
                GpuBackend::Supergfxd => {
                    mode.to_supergfx_u32().ok_or_else(|| {
                        AsusiusError::Validation(format!(
                            "GPU mode '{}' is not supported by legacy supergfxd",
                            mode.as_str()
                        ))
                    })?;
                    st.pending_mode = Some(mode);
                    let act = if mode == GpuMode::AsusMuxDgpu {
                        GpuAction::Reboot
                    } else {
                        GpuAction::Logout
                    };
                    st.pending_action = Some(act);
                    st.backend = GpuBackend::Supergfxd;
                    Ok(act)
                }
            }
        })
    }

    fn get_kbd_rgb<'a>(&'a self) -> BoxFuture<'a, Result<KbdRgbState>> {
        Box::pin(async move {
            Ok(self
                .kbd_rgb
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
                .clone())
        })
    }

    fn set_kbd_effect<'a>(&'a self, effect: &'a KbdEffect) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            effect.validate()?;
            if *self
                .fail_kbd_writes
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
            {
                return Err(AsusiusError::Backend("mock Aura write failure".into()));
            }
            self.kbd_effects
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
                .push(effect.clone());
            let mut rgb = self
                .kbd_rgb
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
            rgb.mode = effect.mode;
            rgb.mode_data = effect.clone();
            rgb.builtins.insert(effect.mode, effect.clone());
            Ok(())
        })
    }

    fn get_kbd_brightness<'a>(&'a self) -> BoxFuture<'a, Result<(u32, u32)>> {
        Box::pin(async move {
            Ok(*self
                .kbd_brightness
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?)
        })
    }

    fn set_kbd_brightness<'a>(&'a self, level: u32) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut b = self
                .kbd_brightness
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
            b.0 = level.min(b.1);
            Ok(())
        })
    }

    fn is_metered<'a>(&'a self) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            Ok(*self
                .metered
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?)
        })
    }

    fn get_ppd_profile(&self) -> BoxFuture<'_, Result<String>> {
        Box::pin(async move {
            Ok(self
                .ppd_profile
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
                .clone())
        })
    }

    fn set_ppd_profile<'a>(&'a self, profile: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if !matches!(profile, "power-saver" | "balanced" | "performance") {
                return Err(AsusiusError::Validation(format!(
                    "invalid PPD profile {profile:?}"
                )));
            }
            *self
                .ppd_profile
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))? = profile.to_string();
            Ok(())
        })
    }

    fn get_ppd_status(&self) -> BoxFuture<'_, Result<PpdStatus>> {
        Box::pin(async move {
            let active = self
                .ppd_profile
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
                .clone();
            let holds = self
                .ppd_holds
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
                .clone();
            Ok(PpdStatus {
                active_profile: (!active.is_empty()).then_some(active),
                degraded: None,
                inhibited: None,
                holds,
            })
        })
    }

    fn get_kbd_power_states(&self) -> BoxFuture<'_, Result<Vec<KbdPowerZoneState>>> {
        Box::pin(async move {
            Ok(self
                .kbd_power_states
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
                .clone())
        })
    }

    fn set_kbd_power_states<'a>(
        &'a self,
        states: &'a [KbdPowerZoneState],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            *self
                .kbd_power_states
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))? = states.to_vec();
            Ok(())
        })
    }

    fn get_fan_curves(&self, profile: Profile) -> BoxFuture<'_, Result<Vec<FanCurve>>> {
        Box::pin(async move {
            let map = self
                .fan_curves
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
            Ok(map.get(&profile).cloned().unwrap_or_default())
        })
    }

    fn set_fan_curve<'a>(
        &'a self,
        profile: Profile,
        curve: &'a FanCurve,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            curve.validate()?;
            let mut map = self
                .fan_curves
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
            let entry = map.entry(profile).or_default();
            if let Some(slot) = entry.iter_mut().find(|c| c.fan == curve.fan) {
                *slot = curve.clone();
            } else {
                entry.push(curve.clone());
            }
            Ok(())
        })
    }

    fn reset_fan_curves(&self, profile: Profile) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let mut map = self
                .fan_curves
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
            if let Some(orig) = default_mock_curves().remove(&profile) {
                map.insert(profile, orig);
            }
            Ok(())
        })
    }

    fn get_platform_attr<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<i64>> {
        Box::pin(async move {
            valid_attr_name(name)?;
            let attrs = self
                .platform_attrs
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
            attrs
                .get(name)
                .copied()
                .ok_or_else(|| AsusiusError::BackendUnavailable(format!("unknown attr {name}")))
        })
    }

    fn set_platform_attr<'a>(&'a self, name: &'a str, value: i64) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            valid_attr_name(name)?;
            self.platform_attrs
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
                .insert(name.to_string(), value);
            Ok(())
        })
    }

    fn one_shot_full_charge(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let mut c = self
                .one_shot_count
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
            *c += 1;
            Ok(())
        })
    }
}

pub async fn reboot_system_interactive() -> Result<()> {
    let conn = zbus::Connection::system()
        .await
        .map_err(|e| AsusiusError::BackendUnavailable(format!("system bus unavailable: {e}")))?;
    let proxy = zbus::proxy::Builder::<zbus::Proxy>::new(&conn)
        .destination("org.freedesktop.login1")
        .path("/org/freedesktop/login1")
        .interface("org.freedesktop.login1.Manager")
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map_err(|e| AsusiusError::Backend(e.to_string()))?;
    proxy
        .call_with_flags::<_, _, ()>(
            "Reboot",
            zbus::proxy::MethodFlags::ALLOW_INTERACTIVE_AUTH,
            &(true,),
        )
        .await
        .map(|_| ())
        .map_err(|e| AsusiusError::Backend(format!("Reboot cancelled or failed: {e}")))
}

#[cfg(test)]
mod ppd_status_tests {
    use super::*;

    #[tokio::test]
    async fn mock_dbus_get_ppd_status_returns_profile_and_holds() {
        let m = MockDbusTransport::default();
        m.ppd_holds.lock().unwrap().push(PpdHold {
            application_id: "org.gnome.Settings".into(),
            profile: "performance".into(),
            reason: "Compiling".into(),
        });
        let st = m.get_ppd_status().await.unwrap();
        assert_eq!(st.active_profile.as_deref(), Some("balanced"));
        assert_eq!(st.holds.len(), 1);
        assert_eq!(st.holds[0].application_id, "org.gnome.Settings");
    }
}
