// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use asusius_core::models::{GpuAction, GpuMode, GpuStatus, KbdEffect, Profile};
use asusius_core::{AsusiusError, Result};

pub const ASUSD_BUS: &str = "xyz.ljones.Asusd";
pub const PLATFORM_PATH: &str = "/xyz/ljones";
pub const PLATFORM_IFACE: &str = "xyz.ljones.Platform";
pub const FANCURVES_IFACE: &str = "xyz.ljones.FanCurves";
pub const ARMOURY_PATH: &str = "/xyz/ljones/asus_armoury";
pub const ARMOURY_IFACE: &str = "xyz.ljones.AsusArmoury";
pub const AURA_ROOT: &str = "/xyz/ljones/aura";
pub const AURA_IFACE: &str = "xyz.ljones.Aura";

pub const SUPERGFX_BUS: &str = "org.supergfxctl.Daemon";
pub const SUPERGFX_PATH: &str = "/org/supergfxctl/Gfx";
pub const SUPERGFX_IFACE: &str = "org.supergfxctl.Daemon";

pub const PPD_UPOWER_BUS: &str = "org.freedesktop.UPower.PowerProfiles";
pub const PPD_UPOWER_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";
pub const PPD_HADESS_BUS: &str = "net.hadess.PowerProfiles";
pub const PPD_HADESS_PATH: &str = "/net/hadess/PowerProfiles";

pub const NM_BUS: &str = "org.freedesktop.NetworkManager";
pub const NM_PATH: &str = "/org/freedesktop/NetworkManager";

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

/// Extract child node names from D-Bus XML introspection while rejecting DOCTYPE/ENTITY attacks.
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
    let mut nodes = Vec::new();
    for chunk in stripped.split("<node ") {
        if let Some(idx) = chunk.find("name=\"") {
            let rest = &chunk[idx + 6..];
            if let Some(end) = rest.find('"') {
                let name = &rest[..end];
                if !name.is_empty() {
                    nodes.push(name.to_string());
                }
            }
        }
    }
    nodes.sort();
    nodes.dedup();
    Ok(nodes)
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

/// High-level D-Bus contract abstraction allowing both `zbus` system bus and unit-test mocks.
pub trait DbusTransport: Send + Sync {
    fn name_has_owner<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<bool>>;
    fn get_profile<'a>(&'a self) -> BoxFuture<'a, Result<(Profile, String)>>;
    fn set_profile<'a>(&'a self, profile: Profile) -> BoxFuture<'a, Result<String>>;
    fn get_battery_threshold<'a>(&'a self) -> BoxFuture<'a, Result<i64>>;
    fn set_battery_threshold<'a>(&'a self, percent: i64) -> BoxFuture<'a, Result<()>>;
    fn get_gpu_status<'a>(&'a self) -> BoxFuture<'a, Result<GpuStatus>>;
    fn set_gpu_mode<'a>(&'a self, mode: GpuMode) -> BoxFuture<'a, Result<GpuAction>>;
    fn set_kbd_effect<'a>(&'a self, effect: &'a KbdEffect) -> BoxFuture<'a, Result<()>>;
    fn is_metered<'a>(&'a self) -> BoxFuture<'a, Result<bool>>;
}

pub struct ZbusTransport {
    conn: zbus::Connection,
}

impl ZbusTransport {
    pub async fn system() -> Result<Self> {
        let conn = zbus::Connection::system().await.map_err(|e| {
            AsusiusError::BackendUnavailable(format!("system bus unavailable: {e}"))
        })?;
        Ok(Self { conn })
    }

    pub fn connection(&self) -> &zbus::Connection {
        &self.conn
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
            if self.name_has_owner(ASUSD_BUS).await.unwrap_or(false) {
                let proxy = zbus::Proxy::new(&self.conn, ASUSD_BUS, PLATFORM_PATH, PLATFORM_IFACE)
                    .await
                    .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                let id: u32 = proxy
                    .get_property("PlatformProfile")
                    .await
                    .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                return Ok((Profile::from_asusd_id(id)?, "asusd".into()));
            }
            if let Some((bus, path)) = self.ppd_endpoint().await {
                let proxy = zbus::Proxy::new(&self.conn, bus, path, bus)
                    .await
                    .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                let raw: String = proxy
                    .get_property("ActiveProfile")
                    .await
                    .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                return Ok((Profile::parse(&raw)?, "ppd".into()));
            }
            Err(AsusiusError::BackendUnavailable(
                "neither asusd nor power-profiles-daemon on system bus".into(),
            ))
        })
    }

    fn set_profile<'a>(&'a self, profile: Profile) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            if self.name_has_owner(ASUSD_BUS).await.unwrap_or(false) {
                let proxy = zbus::Proxy::new(&self.conn, ASUSD_BUS, PLATFORM_PATH, PLATFORM_IFACE)
                    .await
                    .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                proxy
                    .set_property("PlatformProfile", profile.asusd_id())
                    .await
                    .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                return Ok("asusd".into());
            }
            if let Some((bus, path)) = self.ppd_endpoint().await {
                let proxy = zbus::Proxy::new(&self.conn, bus, path, bus)
                    .await
                    .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                proxy
                    .set_property("ActiveProfile", profile.ppd_name())
                    .await
                    .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                return Ok("ppd".into());
            }
            Err(AsusiusError::BackendUnavailable(
                "neither asusd nor power-profiles-daemon on system bus".into(),
            ))
        })
    }

    fn get_battery_threshold<'a>(&'a self) -> BoxFuture<'a, Result<i64>> {
        Box::pin(async move {
            if !self.name_has_owner(ASUSD_BUS).await.unwrap_or(false) {
                return Err(AsusiusError::BackendUnavailable("asusd not running".into()));
            }
            let proxy = zbus::Proxy::new(&self.conn, ASUSD_BUS, PLATFORM_PATH, PLATFORM_IFACE)
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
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
            if !self.name_has_owner(ASUSD_BUS).await.unwrap_or(false) {
                return Err(AsusiusError::BackendUnavailable("asusd not running".into()));
            }
            let proxy = zbus::Proxy::new(&self.conn, ASUSD_BUS, PLATFORM_PATH, PLATFORM_IFACE)
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            proxy
                .set_property("ChargeControlEndThreshold", percent as u8)
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            Ok(())
        })
    }

    fn get_gpu_status<'a>(&'a self) -> BoxFuture<'a, Result<GpuStatus>> {
        Box::pin(async move {
            if !self.name_has_owner(SUPERGFX_BUS).await.unwrap_or(false) {
                return Err(AsusiusError::BackendUnavailable(
                    "supergfxd not running".into(),
                ));
            }
            let proxy = zbus::Proxy::new(&self.conn, SUPERGFX_BUS, SUPERGFX_PATH, SUPERGFX_IFACE)
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            let mode_u: u32 = proxy
                .call("Mode", &())
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            let supported_u: Vec<u32> = proxy.call("Supported", &()).await.unwrap_or_default();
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
            })
        })
    }

    fn set_gpu_mode<'a>(&'a self, mode: GpuMode) -> BoxFuture<'a, Result<GpuAction>> {
        Box::pin(async move {
            if !self.name_has_owner(SUPERGFX_BUS).await.unwrap_or(false) {
                return Err(AsusiusError::BackendUnavailable(
                    "supergfxd not running".into(),
                ));
            }
            let proxy = zbus::Proxy::new(&self.conn, SUPERGFX_BUS, SUPERGFX_PATH, SUPERGFX_IFACE)
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            let act: u32 = proxy
                .call("SetMode", &(mode as u32,))
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            GpuAction::from_u32(act)
        })
    }

    fn set_kbd_effect<'a>(&'a self, effect: &'a KbdEffect) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            effect.validate()?;
            if !self.name_has_owner(ASUSD_BUS).await.unwrap_or(false) {
                return Err(AsusiusError::BackendUnavailable("asusd not running".into()));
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
                AsusiusError::BackendUnavailable(
                    "no aura device node under /xyz/ljones/aura".into(),
                )
            })?;
            let aura_path = format!("{AURA_ROOT}/{first}");
            let proxy = zbus::Proxy::new(&self.conn, ASUSD_BUS, aura_path, AURA_IFACE)
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            let payload = (
                effect.mode,
                effect.zone,
                (effect.colour1[0], effect.colour1[1], effect.colour1[2]),
                (effect.colour2[0], effect.colour2[1], effect.colour2[2]),
                speed_to_name(effect.speed),
                direction_to_name(effect.direction),
            );
            proxy
                .set_property("LedModeData", payload)
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            Ok(())
        })
    }

    fn is_metered<'a>(&'a self) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let proxy = zbus::Proxy::new(&self.conn, NM_BUS, NM_PATH, NM_BUS)
                .await
                .map_err(|e| AsusiusError::BackendUnavailable(e.to_string()))?;
            let num: u32 = proxy
                .get_property("Metered")
                .await
                .map_err(|e| AsusiusError::BackendUnavailable(e.to_string()))?;
            Ok(matches!(num, 1 | 3))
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
}

impl Default for MockDbusTransport {
    fn default() -> Self {
        let mut owners = BTreeMap::new();
        owners.insert(ASUSD_BUS.into(), true);
        owners.insert(SUPERGFX_BUS.into(), true);
        owners.insert(PPD_UPOWER_BUS.into(), true);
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
            }),
            metered: Mutex::new(false),
            kbd_effects: Mutex::new(Vec::new()),
        }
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
            Ok(self
                .gpu_status
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
                .clone())
        })
    }

    fn set_gpu_mode<'a>(&'a self, mode: GpuMode) -> BoxFuture<'a, Result<GpuAction>> {
        Box::pin(async move {
            let mut st = self
                .gpu_status
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
            st.pending_mode = Some(mode);
            let act = if mode == GpuMode::AsusMuxDgpu {
                GpuAction::Reboot
            } else {
                GpuAction::Logout
            };
            st.pending_action = Some(act);
            Ok(act)
        })
    }

    fn set_kbd_effect<'a>(&'a self, effect: &'a KbdEffect) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            effect.validate()?;
            self.kbd_effects
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
                .push(effect.clone());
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
}
