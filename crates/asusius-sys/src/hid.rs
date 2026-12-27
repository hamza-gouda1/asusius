// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![deny(clippy::all)]
#![deny(unsafe_code)]

//! Direct Linux `hidraw` discovery and packet encoding for ASUS USB HID Aura controllers.
//!
//! Devices are classified by parsing `device/report_descriptor` alongside an explicit
//! allow-list of known Aura `0x0B05` USB product IDs so HID LampArray interfaces
//! (such as `0B05:19B6` I2C keyboards) are never misidentified as Aura controllers.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use asusius_core::models::{KbdEffect, KbdPowerZoneState};
use asusius_core::{AsusiusError, Result};
use serde::{Deserialize, Serialize};

pub const ASUS_VID: u16 = 0x0B05;

/// Explicit allow-list of known ASUS USB HID Aura keyboard/lighting PIDs.
/// Excludes I2C LampArray-only controllers such as `0x19B6`.
pub const AURA_USB_PIDS: &[u16] = &[
    0x1854, 0x1866, 0x1869, 0x18C6, 0x1970, 0x1A30, 0x1A9A, 0x1ABE, 0x1B4C,
];

pub const AURA_REPORT_LEN: usize = 17;
pub const AURA_USAGE_PAGE: u16 = 0xFF31;
pub const LAMPARRAY_USAGE_PAGE: u16 = 0x0059;
pub const AURA_REPORT_ID_5D: u8 = 0x5D;
pub const AURA_REPORT_ID_5A: u8 = 0x5A;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HidReportTransport {
    Feature,
    Output,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HidDescriptorCaps {
    pub aura_report_id: Option<u8>,
    pub aura_transport: Option<HidReportTransport>,
    pub has_lamp_array: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AsusHidKind {
    Aura,
    LampArray,
    OtherAsus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsusHidDevice {
    pub hidraw_name: String,
    pub dev_path: PathBuf,
    pub bus_type: u16,
    pub vendor_id: u16,
    pub product_id: u16,
    pub name: String,
    pub phys: String,
    pub kind: AsusHidKind,
    pub aura_report_id: Option<u8>,
    pub aura_transport: Option<HidReportTransport>,
    pub writable: bool,
}

/// Parse a raw HID report descriptor to detect Aura (`0xFF31` with report ID `0x5D`/`0x5A`)
/// and LampArray (`0x0059`) collections without panicking on truncated/malformed input.
pub fn parse_hid_report_descriptor(bytes: &[u8]) -> HidDescriptorCaps {
    let mut caps = HidDescriptorCaps::default();
    let mut usage_page: u32 = 0;
    let mut report_id: Option<u8> = None;
    let mut global_stack: Vec<(u32, Option<u8>)> = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        let b0 = bytes[i];
        if b0 == 0xFE {
            // Long item: [0xFE, data_size, long_item_tag, data...]
            if i + 2 >= bytes.len() {
                break;
            }
            let data_len = usize::from(bytes[i + 1]);
            let next = i.saturating_add(3).saturating_add(data_len);
            if next > bytes.len() {
                break;
            }
            i = next;
            continue;
        }

        let size_code = b0 & 0x03;
        let data_len = match size_code {
            0 => 0,
            1 => 1,
            2 => 2,
            _ => 4,
        };
        let item_type = (b0 >> 2) & 0x03;
        let tag = (b0 >> 4) & 0x0F;
        if i + 1 + data_len > bytes.len() {
            break;
        }
        let data = &bytes[i + 1..i + 1 + data_len];
        let mut val: u32 = 0;
        for (idx, &byte) in data.iter().enumerate() {
            val |= u32::from(byte) << (idx * 8);
        }

        match (item_type, tag) {
            // Global: Usage Page (0x0)
            (1, 0x0) => usage_page = val,
            // Global: Report ID (0x8)
            (1, 0x8) if data_len >= 1 => report_id = Some(data[0]),
            // Global: Push (0xA, byte 0xA4)
            (1, 0xA) if data_len == 0 => {
                if global_stack.len() < 32 {
                    global_stack.push((usage_page, report_id));
                }
            }
            // Global: Pop (0xB, byte 0xB4)
            (1, 0xB) if data_len == 0 => {
                if let Some((up, rid)) = global_stack.pop() {
                    usage_page = up;
                    report_id = rid;
                }
            }
            // Main: Output (0x9) or Feature (0xB)
            (0, 0x9) | (0, 0xB) => {
                if usage_page == u32::from(LAMPARRAY_USAGE_PAGE) {
                    caps.has_lamp_array = true;
                }
                if usage_page == u32::from(AURA_USAGE_PAGE) {
                    if let Some(rid) =
                        report_id.filter(|&r| r == AURA_REPORT_ID_5D || r == AURA_REPORT_ID_5A)
                    {
                        let transport = if tag == 0xB {
                            HidReportTransport::Feature
                        } else {
                            HidReportTransport::Output
                        };
                        let replace = match caps.aura_report_id {
                            None => true,
                            Some(AURA_REPORT_ID_5A) if rid == AURA_REPORT_ID_5D => true,
                            _ => false,
                        };
                        if replace {
                            caps.aura_report_id = Some(rid);
                            caps.aura_transport = Some(transport);
                        }
                    }
                }
            }
            _ => {}
        }

        i += 1 + data_len;
    }

    caps
}

fn parse_hid_id(raw: &str) -> Option<(u16, u16, u16)> {
    let mut parts = raw.trim().split(':');
    let bus = u16::from_str_radix(parts.next()?, 16).ok()?;
    let vid = u32::from_str_radix(parts.next()?, 16).ok()?;
    let pid = u32::from_str_radix(parts.next()?, 16).ok()?;
    if parts.next().is_some() || vid > u32::from(u16::MAX) || pid > u32::from(u16::MAX) {
        return None;
    }
    Some((bus, vid as u16, pid as u16))
}

fn parse_uevent_fields(text: &str) -> (Option<(u16, u16, u16)>, String, String) {
    let mut hid_id = None;
    let mut name = String::new();
    let mut phys = String::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("HID_ID=") {
            hid_id = parse_hid_id(rest);
        } else if let Some(rest) = line.strip_prefix("HID_NAME=") {
            name = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("HID_PHYS=") {
            phys = rest.trim().to_string();
        }
    }
    (hid_id, name, phys)
}

/// Discover ASUSTek (`0x0B05`) `hidraw` devices under `root` and classify Aura vs LampArray.
pub fn discover_asus_hid_devices(root: &Path) -> Vec<AsusHidDevice> {
    let base = root.join("sys/class/hidraw");
    let Ok(rd) = fs::read_dir(&base) else {
        return Vec::new();
    };
    let mut entries: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n.strip_prefix("hidraw")
                    .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            })
        })
        .collect();
    entries.sort();

    let mut out = Vec::new();
    for entry in entries {
        let Some(hidraw_name) = entry
            .file_name()
            .and_then(|n| n.to_str())
            .map(ToString::to_string)
        else {
            continue;
        };
        let dev_dir = entry.join("device");
        let Ok(uevent) = fs::read_to_string(dev_dir.join("uevent")) else {
            continue;
        };
        let (Some((bus_type, vendor_id, product_id)), name, phys) = parse_uevent_fields(&uevent)
        else {
            continue;
        };
        if vendor_id != ASUS_VID {
            continue;
        }
        let desc_bytes = fs::read(dev_dir.join("report_descriptor")).unwrap_or_default();
        let caps = parse_hid_report_descriptor(&desc_bytes);
        let kind = if AURA_USB_PIDS.contains(&product_id) && caps.aura_report_id.is_some() {
            AsusHidKind::Aura
        } else if caps.has_lamp_array {
            AsusHidKind::LampArray
        } else {
            AsusHidKind::OtherAsus
        };
        let dev_path = root.join("dev").join(&hidraw_name);
        let writable = dev_path.exists()
            && OpenOptions::new()
                .read(true)
                .write(true)
                .open(&dev_path)
                .is_ok();
        out.push(AsusHidDevice {
            hidraw_name,
            dev_path,
            bus_type,
            vendor_id,
            product_id,
            name,
            phys,
            kind,
            aura_report_id: caps.aura_report_id,
            aura_transport: caps.aura_transport,
            writable,
        });
    }
    out
}

fn encode_speed_byte(speed: u32) -> u8 {
    match speed {
        0 => 0xE1,
        1 => 0xEB,
        2 => 0xF5,
        0xE1 | 0xEB | 0xF5 => speed as u8,
        _ => 0xEB,
    }
}

fn validate_aura_report_id(report_id: u8) -> Result<()> {
    if report_id == AURA_REPORT_ID_5D || report_id == AURA_REPORT_ID_5A {
        Ok(())
    } else {
        Err(AsusiusError::Validation(format!(
            "unsupported Aura report ID 0x{report_id:02X} (expected 0x5D or 0x5A)"
        )))
    }
}

/// Encode a 17-byte ASUS Aura effect packet (`<report_id> 0xB3 ...`).
pub fn encode_aura_effect_packet(
    report_id: u8,
    effect: &KbdEffect,
) -> Result<[u8; AURA_REPORT_LEN]> {
    validate_aura_report_id(report_id)?;
    effect.validate()?;
    let mut pkt = [0u8; AURA_REPORT_LEN];
    pkt[0] = report_id;
    pkt[1] = 0xB3;
    pkt[2] = effect.zone as u8;
    pkt[3] = effect.mode as u8;
    pkt[4] = effect.colour1[0];
    pkt[5] = effect.colour1[1];
    pkt[6] = effect.colour1[2];
    pkt[7] = encode_speed_byte(effect.speed);
    pkt[8] = effect.direction as u8;
    pkt[9] = 0x00;
    pkt[10] = effect.colour2[0];
    pkt[11] = effect.colour2[1];
    pkt[12] = effect.colour2[2];
    Ok(pkt)
}

/// Encode the 17-byte Aura `LED_SET` packet (`<report_id> 0xB5 ...`).
pub fn encode_aura_set_packet(report_id: u8) -> Result<[u8; AURA_REPORT_LEN]> {
    validate_aura_report_id(report_id)?;
    let mut pkt = [0u8; AURA_REPORT_LEN];
    pkt[0] = report_id;
    pkt[1] = 0xB5;
    Ok(pkt)
}

/// Encode the 17-byte Aura `LED_APPLY` packet (`<report_id> 0xB4 ...`).
pub fn encode_aura_apply_packet(report_id: u8) -> Result<[u8; AURA_REPORT_LEN]> {
    validate_aura_report_id(report_id)?;
    let mut pkt = [0u8; AURA_REPORT_LEN];
    pkt[0] = report_id;
    pkt[1] = 0xB4;
    Ok(pkt)
}

/// Encode the 17-byte Aura brightness packet using the device's discovered report ID (`0x5D` or `0x5A`).
pub fn encode_aura_brightness_packet(report_id: u8, level: u32) -> Result<[u8; AURA_REPORT_LEN]> {
    validate_aura_report_id(report_id)?;
    if level > 3 {
        return Err(AsusiusError::Validation(format!(
            "Aura brightness {level} exceeds 3"
        )));
    }
    let mut pkt = [0u8; AURA_REPORT_LEN];
    pkt[0] = report_id;
    pkt[1] = 0xBA;
    pkt[2] = 0xC5;
    pkt[3] = 0xC4;
    pkt[4] = level as u8;
    Ok(pkt)
}

/// Encode the 17-byte Aura power-state packet (`<report_id> 0xBD 0x01 ...`).
pub fn encode_aura_power_packet(
    report_id: u8,
    states: &[KbdPowerZoneState],
) -> Result<[u8; AURA_REPORT_LEN]> {
    validate_aura_report_id(report_id)?;
    if states.is_empty() {
        return Err(AsusiusError::Validation(
            "Aura power states must not be empty".into(),
        ));
    }
    let zone_flags = |s: &KbdPowerZoneState| -> u8 {
        let mut f = 0u8;
        if s.boot {
            f |= 0x02;
        }
        if s.awake {
            f |= 0x08;
        }
        if s.sleep {
            f |= 0x20;
        }
        if s.shutdown {
            f |= 0x80;
        }
        f
    };
    let mut pkt = [0u8; AURA_REPORT_LEN];
    pkt[0] = report_id;
    pkt[1] = 0xBD;
    pkt[2] = 0x01;
    pkt[3] = zone_flags(&states[0]);
    if let Some(extra) = states.get(1) {
        pkt[4] = zone_flags(extra);
    }
    Ok(pkt)
}

#[allow(unsafe_code)]
#[cfg(target_os = "linux")]
fn send_feature_report_ioctl(
    fd: std::os::fd::BorrowedFd<'_>,
    buf: &mut [u8],
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;

    extern "C" {
        fn ioctl(fd: std::ffi::c_int, request: std::ffi::c_ulong, ...) -> std::ffi::c_int;
    }

    // Linux `_IOC(_IOC_WRITE | _IOC_READ, 'H', 0x06, len)`.
    let len = buf.len() as std::ffi::c_ulong;
    let req: std::ffi::c_ulong = 0xC000_0000 | (len << 16) | (0x48 << 8) | 0x06;
    // SAFETY: `fd` is a valid open Linux hidraw character device descriptor, `req` encodes
    // `HIDIOCSFEATURE(buf.len())`, and `buf` points to a valid initialized mutable slice of
    // exactly `buf.len()` bytes.
    let rc = unsafe { ioctl(fd.as_raw_fd(), req, buf.as_mut_ptr()) };
    if rc < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
fn send_feature_report_ioctl(
    _fd: std::os::fd::BorrowedFd<'_>,
    _buf: &mut [u8],
) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "HIDIOCSFEATURE is only supported on Linux",
    ))
}

fn open_hidraw_rw(dev: &AsusHidDevice) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true);
    opts.open(&dev.dev_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            AsusiusError::PrivilegeRequired(format!(
                "no permission to write {} (add user to asusius group or install 99-asusius.rules)",
                dev.dev_path.display()
            ))
        } else {
            AsusiusError::Backend(format!("open {} failed: {e}", dev.dev_path.display()))
        }
    })
}

fn send_report(
    file: &mut File,
    dev_path: &Path,
    report: &[u8; AURA_REPORT_LEN],
    transport: HidReportTransport,
) -> Result<()> {
    use std::os::fd::AsFd;
    use std::os::unix::fs::FileTypeExt;

    let is_char_dev = file
        .metadata()
        .map(|m| m.file_type().is_char_device())
        .unwrap_or(false);
    let res = if transport == HidReportTransport::Feature && is_char_dev {
        let mut buf = *report;
        send_feature_report_ioctl(file.as_fd(), &mut buf)
    } else {
        file.write_all(report)
    };
    res.map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            AsusiusError::PrivilegeRequired(format!(
                "no permission to write {}",
                dev_path.display()
            ))
        } else {
            AsusiusError::Backend(format!(
                "hidraw write to {} failed: {e}",
                dev_path.display()
            ))
        }
    })
}

fn aura_params(dev: &AsusHidDevice) -> Result<(u8, HidReportTransport)> {
    let rid = dev.aura_report_id.ok_or_else(|| {
        AsusiusError::BackendUnavailable("HID device lacks Aura report ID".into())
    })?;
    let transport = dev.aura_transport.unwrap_or(HidReportTransport::Feature);
    Ok((rid, transport))
}

pub fn write_aura_effect(dev: &AsusHidDevice, effect: &KbdEffect, save: bool) -> Result<()> {
    let (rid, transport) = aura_params(dev)?;
    let pkt = encode_aura_effect_packet(rid, effect)?;
    let set_pkt = encode_aura_set_packet(rid)?;
    let apply_pkt = encode_aura_apply_packet(rid)?;
    let mut file = open_hidraw_rw(dev)?;
    send_report(&mut file, &dev.dev_path, &pkt, transport)?;
    send_report(&mut file, &dev.dev_path, &set_pkt, transport)?;
    if save {
        send_report(&mut file, &dev.dev_path, &apply_pkt, transport)?;
    }
    Ok(())
}

pub fn write_aura_brightness(dev: &AsusHidDevice, level: u32) -> Result<()> {
    let (rid, transport) = aura_params(dev)?;
    let pkt = encode_aura_brightness_packet(rid, level)?;
    let mut file = open_hidraw_rw(dev)?;
    send_report(&mut file, &dev.dev_path, &pkt, transport)
}

pub fn write_aura_power_states(dev: &AsusHidDevice, states: &[KbdPowerZoneState]) -> Result<()> {
    let (rid, transport) = aura_params(dev)?;
    let pkt = encode_aura_power_packet(rid, states)?;
    let mut file = open_hidraw_rw(dev)?;
    send_report(&mut file, &dev.dev_path, &pkt, transport)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_decode(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn real_fx608jhr_descriptor_is_lamparray_not_aura() {
        let fx608_desc = hex_decode(
            "0501090ca10185081500250109c69501750181067507810309c77501910275079103c00630ff0982a101855f19002aff00150026ff007508953fb100c005590901a10185010902a1020903150027ffff000075109501b10309040905090609070908150027ffffff7f75209505b103c085020920a1020921150027ffff000075109501b102c085030922a1020921150027ffff000075109501b10209230924092509270926150027ffffff7f75209505b10209280929092a092b092c092d150026ff0075089506b102c085040950a102090309551500250875089502b1020921150027ffff000075109508b10209510952095309540951095209530954095109520953095409510952095309540951095209530954095109520953095409510952095309540951095209530954150026ff0075089520b102c085050960a10209551500250875089501b10209610962150027ffff000075109502b1020951095209530954150026ff0075089504b102c0850b0970a10209711500250175089501b102c0c0",
        );
        let caps = parse_hid_report_descriptor(&fx608_desc);
        assert!(caps.has_lamp_array);
        assert_eq!(caps.aura_report_id, None);
        assert_eq!(caps.aura_transport, None);
    }

    #[test]
    fn parses_aura_feature_5d_and_output_5a_and_handles_truncated_bytes() {
        // Usage Page 0xFF31, Report ID 0x5D, Feature (0xB1 0x02)
        let desc_5d = [0x06, 0x31, 0xFF, 0x85, 0x5D, 0xB1, 0x02];
        let c5d = parse_hid_report_descriptor(&desc_5d);
        assert_eq!(c5d.aura_report_id, Some(0x5D));
        assert_eq!(c5d.aura_transport, Some(HidReportTransport::Feature));
        assert!(!c5d.has_lamp_array);

        // Usage Page 0xFF31, Report ID 0x5A, Output (0x91 0x02)
        let desc_5a = [0x06, 0x31, 0xFF, 0x85, 0x5A, 0x91, 0x02];
        let c5a = parse_hid_report_descriptor(&desc_5a);
        assert_eq!(c5a.aura_report_id, Some(0x5A));
        assert_eq!(c5a.aura_transport, Some(HidReportTransport::Output));

        // Truncated short/long items must never panic
        assert_eq!(
            parse_hid_report_descriptor(&[0x06, 0x31]),
            HidDescriptorCaps::default()
        );
        assert_eq!(
            parse_hid_report_descriptor(&[0xFE, 0x10]),
            HidDescriptorCaps::default()
        );
        assert_eq!(
            parse_hid_report_descriptor(&[0xFE, 0x05, 0x01, 0x02]),
            HidDescriptorCaps::default()
        );
    }

    #[test]
    fn aura_packet_encoders_match_protocol_and_use_discovered_report_id() {
        let eff = KbdEffect {
            mode: 1,
            zone: 0,
            colour1: [158, 42, 71],
            colour2: [210, 184, 142],
            speed: 2,
            direction: 1,
        };
        let p = encode_aura_effect_packet(0x5D, &eff).unwrap();
        assert_eq!(p[0], 0x5D);
        assert_eq!(p[1], 0xB3);
        assert_eq!(p[2], 0);
        assert_eq!(p[3], 1);
        assert_eq!(&p[4..7], &[158, 42, 71]);
        assert_eq!(p[7], 0xF5);
        assert_eq!(p[8], 1);
        assert_eq!(&p[10..13], &[210, 184, 142]);

        let p_low = encode_aura_effect_packet(
            0x5D,
            &KbdEffect {
                speed: 0,
                ..eff.clone()
            },
        )
        .unwrap();
        assert_eq!(p_low[7], 0xE1);
        let p_med = encode_aura_effect_packet(0x5D, &KbdEffect { speed: 1, ..eff }).unwrap();
        assert_eq!(p_med[7], 0xEB);

        assert_eq!(&encode_aura_set_packet(0x5D).unwrap()[..2], &[0x5D, 0xB5]);
        assert_eq!(&encode_aura_apply_packet(0x5D).unwrap()[..2], &[0x5D, 0xB4]);
        assert_eq!(&encode_aura_set_packet(0x5A).unwrap()[..2], &[0x5A, 0xB5]);
        assert_eq!(&encode_aura_apply_packet(0x5A).unwrap()[..2], &[0x5A, 0xB4]);

        let bri_5d = encode_aura_brightness_packet(0x5D, 2).unwrap();
        assert_eq!(&bri_5d[..5], &[0x5D, 0xBA, 0xC5, 0xC4, 2]);
        let bri_5a = encode_aura_brightness_packet(0x5A, 3).unwrap();
        assert_eq!(&bri_5a[..5], &[0x5A, 0xBA, 0xC5, 0xC4, 3]);
        assert!(encode_aura_brightness_packet(0x5D, 4).is_err());

        let pwr = encode_aura_power_packet(
            0x5D,
            &[KbdPowerZoneState {
                zone: 0,
                boot: true,
                awake: true,
                sleep: false,
                shutdown: true,
            }],
        )
        .unwrap();
        assert_eq!(&pwr[..4], &[0x5D, 0xBD, 0x01, 0x02 | 0x08 | 0x80]);
        assert!(encode_aura_power_packet(0x5D, &[]).is_err());
    }

    #[test]
    fn parses_push_pop_global_stack_and_handles_empty_or_deep_stacks() {
        // Usage Page 0xFF31, Report ID 0x5D, Push (0xA4), Usage Page 0x0001, Report ID 0x01,
        // Pop (0xB4), Feature (0xB1 0x02) -> restores 0xFF31 / 0x5D.
        let desc = [
            0x06, 0x31, 0xFF, 0x85, 0x5D, 0xA4, 0x05, 0x01, 0x85, 0x01, 0xB4, 0xB1, 0x02,
        ];
        let caps = parse_hid_report_descriptor(&desc);
        assert_eq!(caps.aura_report_id, Some(0x5D));
        assert_eq!(caps.aura_transport, Some(HidReportTransport::Feature));

        // Empty-stack Pop must be ignored cleanly without panicking.
        let empty_pop = [0xB4, 0x06, 0x31, 0xFF, 0x85, 0x5A, 0x91, 0x02];
        let c_empty = parse_hid_report_descriptor(&empty_pop);
        assert_eq!(c_empty.aura_report_id, Some(0x5A));
        assert_eq!(c_empty.aura_transport, Some(HidReportTransport::Output));

        // Deeply nested Push (beyond 32-entry cap) must stay bounded and never panic.
        let mut deep = vec![0x06, 0x31, 0xFF, 0x85, 0x5D];
        deep.extend(std::iter::repeat_n(0xA4, 48));
        deep.extend(std::iter::repeat_n(0xB4, 48));
        deep.extend([0xB1, 0x02]);
        let c_deep = parse_hid_report_descriptor(&deep);
        assert_eq!(c_deep.aura_report_id, Some(0x5D));
    }

    #[test]
    fn public_aura_encoders_reject_invalid_report_ids() {
        let eff = KbdEffect::default();
        let states = [KbdPowerZoneState {
            zone: 0,
            boot: true,
            awake: true,
            sleep: false,
            shutdown: false,
        }];
        for bad in [0x00u8, 0x5F, 0xFF] {
            assert!(encode_aura_effect_packet(bad, &eff).is_err());
            assert!(encode_aura_set_packet(bad).is_err());
            assert!(encode_aura_apply_packet(bad).is_err());
            assert!(encode_aura_brightness_packet(bad, 1).is_err());
            assert!(encode_aura_power_packet(bad, &states).is_err());
        }
    }
}
