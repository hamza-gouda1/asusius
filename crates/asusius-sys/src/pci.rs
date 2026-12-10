// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Cached PCI vendor/device lookup against `/usr/share/misc/pci.ids` and `/usr/share/hwdata/pci.ids`.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::sync::{Mutex, OnceLock};

const PCI_IDS_PATHS: [&str; 3] = [
    "/usr/share/misc/pci.ids",
    "/usr/share/hwdata/pci.ids",
    "/usr/share/pci.ids",
];

type PciCacheMap = HashMap<(u16, u16), Option<String>>;
static PCI_CACHE: OnceLock<Mutex<PciCacheMap>> = OnceLock::new();

pub fn parse_pci_id_hex(raw: &str) -> Option<u16> {
    let s = raw.trim().trim_start_matches("0x").trim_start_matches("0X");
    u16::from_str_radix(s, 16).ok()
}

pub fn parse_pci_ids_text(text: &str) -> HashMap<(u16, Option<u16>), String> {
    let mut map = HashMap::new();
    let mut cur_vendor: Option<u16> = None;
    for raw_line in text.lines() {
        if raw_line.is_empty() || raw_line.starts_with('#') {
            continue;
        }
        if raw_line.starts_with("\t\t") {
            continue;
        }
        if let Some(rest) = raw_line.strip_prefix('\t') {
            if let Some(vid) = cur_vendor {
                if let Some((did_s, name)) = rest.split_once(char::is_whitespace) {
                    if let Ok(did) = u16::from_str_radix(did_s.trim(), 16) {
                        let clean = name.trim();
                        if !clean.is_empty() {
                            map.insert((vid, Some(did)), clean.to_string());
                        }
                    }
                }
            }
            continue;
        }
        if let Some((vid_s, name)) = raw_line.split_once(char::is_whitespace) {
            if vid_s.len() == 4 && vid_s.bytes().all(|b| b.is_ascii_hexdigit()) {
                if let Ok(vid) = u16::from_str_radix(vid_s, 16) {
                    cur_vendor = Some(vid);
                    let clean = name.trim();
                    if !clean.is_empty() {
                        map.insert((vid, None), clean.to_string());
                    }
                    continue;
                }
            }
        }
        cur_vendor = None;
    }
    map
}

fn lookup_in_pci_ids_file(
    path: &str,
    vid: u16,
    did: u16,
) -> Option<(Option<String>, Option<String>)> {
    let file = fs::File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(8 * 1024, file);
    let mut line = String::new();
    let mut in_vendor = false;
    let mut vname: Option<String> = None;
    let mut dname: Option<String> = None;

    loop {
        line.clear();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 {
            break;
        }
        let raw_line = line.trim_end_matches(['\r', '\n']);
        if raw_line.is_empty() || raw_line.starts_with('#') || raw_line.starts_with("\t\t") {
            continue;
        }
        if let Some(rest) = raw_line.strip_prefix('\t') {
            if in_vendor {
                if let Some((did_s, name)) = rest.split_once(char::is_whitespace) {
                    if let Ok(parsed_did) = u16::from_str_radix(did_s.trim(), 16) {
                        if parsed_did == did {
                            let clean = name.trim();
                            if !clean.is_empty() {
                                dname = Some(clean.to_string());
                            }
                            break;
                        }
                    }
                }
            }
            continue;
        }
        if let Some((vid_s, name)) = raw_line.split_once(char::is_whitespace) {
            if vid_s.len() == 4 && vid_s.bytes().all(|b| b.is_ascii_hexdigit()) {
                if let Ok(parsed_vid) = u16::from_str_radix(vid_s, 16) {
                    if parsed_vid == vid {
                        in_vendor = true;
                        let clean = name.trim();
                        if !clean.is_empty() {
                            vname = Some(clean.to_string());
                        }
                        continue;
                    }
                    if in_vendor {
                        break;
                    }
                }
            }
        }
        if in_vendor {
            break;
        }
    }
    if vname.is_some() || dname.is_some() {
        Some((vname, dname))
    } else {
        None
    }
}

/// Clean marketing/brackets from `pci.ids` names, e.g. `"NVIDIA Corporation GB207M [GeForce RTX 5050 Max-Q]"`.
pub fn format_pci_gpu_name(vendor_name: Option<&str>, dev_name: Option<&str>) -> Option<String> {
    let raw = dev_name?;
    if let (Some(l), Some(r)) = (raw.find('['), raw.rfind(']')) {
        if r > l + 1 {
            let inner = raw[l + 1..r].trim();
            if !inner.is_empty() {
                if let Some(v) = vendor_name {
                    let short_v = v
                        .split_whitespace()
                        .next()
                        .unwrap_or(v)
                        .trim_end_matches(',');
                    if !inner
                        .to_ascii_lowercase()
                        .contains(&short_v.to_ascii_lowercase())
                    {
                        return Some(format!("{short_v} {inner}"));
                    }
                }
                return Some(inner.to_string());
            }
        }
    }
    if let Some(v) = vendor_name {
        let short_v = v
            .split_whitespace()
            .next()
            .unwrap_or(v)
            .trim_end_matches(',');
        if !raw
            .to_ascii_lowercase()
            .contains(&short_v.to_ascii_lowercase())
        {
            return Some(format!("{short_v} {raw}"));
        }
    }
    Some(raw.to_string())
}

pub fn lookup_pci_device_name(vendor_hex: &str, device_hex: &str) -> Option<String> {
    let vid = parse_pci_id_hex(vendor_hex)?;
    let did = parse_pci_id_hex(device_hex)?;
    let cache = PCI_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(cached) = guard.get(&(vid, did)) {
            return cached.clone();
        }
    }
    let mut resolved = None;
    for path in PCI_IDS_PATHS {
        if let Some((vname, dname)) = lookup_in_pci_ids_file(path, vid, did) {
            resolved = format_pci_gpu_name(vname.as_deref(), dname.as_deref());
            if resolved.is_some() {
                break;
            }
        }
    }
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= 64 {
            guard.clear();
        }
        guard.insert((vid, did), resolved.clone());
    }
    resolved
}
