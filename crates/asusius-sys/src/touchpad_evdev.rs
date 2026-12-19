// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![deny(clippy::all)]
#![deny(unsafe_code)]

//! Passive Linux `evdev` multi-touch observer (read-only, never grabs or writes `/dev/uinput`).
//!
//! Recognizes gestures that `libinput` drops or delays without interfering with 1-, 2-, or
//! 3-finger input or 4-finger swipes:
//! - Crisp 4-finger tap (`tap4`, 0 ms release delay)
//! - 5-finger tap (`tap5`)
//! - 5-finger directional swipes (`swipe5-up`, `swipe5-down`, `swipe5-left`, `swipe5-right`)
//! - 5-finger pinch (`pinch5-in`, `pinch5-out`)

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(target_os = "linux")]
use std::os::unix::fs::OpenOptionsExt;

const INPUT_PROP_POINTER: usize = 0;
const INPUT_PROP_DIRECT: usize = 1;

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;

const SYN_REPORT: u16 = 0;
const SYN_DROPPED: u16 = 3;

const BTN_LEFT: u16 = 272;
const BTN_TOOL_FINGER: usize = 325;
const BTN_TOOL_QUADTAP: usize = 335;

const ABS_MT_SLOT: usize = 47;
const ABS_MT_POSITION_X: usize = 53;
const ABS_MT_POSITION_Y: usize = 54;
const ABS_MT_TOOL_TYPE: usize = 55;
const ABS_MT_TRACKING_ID: usize = 57;

const MT_TOOL_PALM: i32 = 2;

const MAX_SLOTS: usize = 10;
const DEFAULT_RES_UNITS_PER_MM: f64 = 30.0;

const TAP4_MAX_MS: u64 = 300;
const TAP4_MAX_TRAVEL_MM: f64 = 6.0;
const TAP5_MAX_MS: u64 = 350;
const TAP5_MAX_TRAVEL_MM: f64 = 8.0;
const SWIPE5_MIN_MM: f64 = 12.0;
const SWIPE5_DOMINANCE: f64 = 1.4;
const PINCH5_MIN_START_SPREAD_MM: f64 = 12.0;
const PINCH5_MIN_SPREAD_DELTA_MM: f64 = 7.0;
const PINCH5_IN_RATIO: f64 = 0.78;
const PINCH5_OUT_RATIO: f64 = 1.24;
const PINCH5_VS_TRANSLATION_RATIO: f64 = 0.75;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(C)]
pub struct InputAbsInfo {
    pub value: i32,
    pub minimum: i32,
    pub maximum: i32,
    pub fuzz: i32,
    pub flat: i32,
    pub resolution: i32,
}

#[allow(unsafe_code)]
#[cfg(target_os = "linux")]
fn read_abs_info(fd: std::os::fd::BorrowedFd<'_>, axis: u32) -> Option<InputAbsInfo> {
    use std::os::fd::AsRawFd;

    extern "C" {
        fn ioctl(fd: std::ffi::c_int, request: std::ffi::c_ulong, ...) -> std::ffi::c_int;
    }

    const EVIOCGABS_BASE: std::ffi::c_ulong = 0x8018_4540;
    let req = EVIOCGABS_BASE + std::ffi::c_ulong::from(axis);
    let mut info = InputAbsInfo::default();
    // SAFETY: `fd` is a valid open evdev descriptor, `EVIOCGABS(axis)` writes exactly one
    // `struct input_absinfo` (24 bytes) into `info`, which is properly aligned and initialized.
    let rc = unsafe { ioctl(fd.as_raw_fd(), req, &mut info) };
    (rc == 0).then_some(info)
}

#[cfg(not(target_os = "linux"))]
fn read_abs_info(_fd: std::os::fd::BorrowedFd<'_>, _axis: u32) -> Option<InputAbsInfo> {
    None
}

/// Parse Linux sysfs hex capability bitmasks (big-endian word order, `usize`-bit words).
pub fn parse_sysfs_bitmask(raw: &str, bit: usize) -> bool {
    let word_bits = usize::BITS as usize;
    let target_word = bit / word_bits;
    let target_bit = bit % word_bits;
    for (idx, tok) in raw.split_whitespace().rev().enumerate() {
        if idx == target_word {
            return u64::from_str_radix(tok, 16)
                .map(|w| (w & (1u64 << target_bit)) != 0)
                .unwrap_or(false);
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq)]
pub struct TouchpadDeviceInfo {
    pub event_path: PathBuf,
    pub name: String,
    pub readable: bool,
    pub max_slots: u8,
    pub res_x: f64,
    pub res_y: f64,
    pub width_mm: f64,
    pub height_mm: f64,
}

fn axis_resolution(info: Option<InputAbsInfo>) -> (f64, f64) {
    let Some(a) = info else {
        return (DEFAULT_RES_UNITS_PER_MM, 100.0);
    };
    let span = f64::from(a.maximum.saturating_sub(a.minimum));
    if a.resolution > 0 {
        let res = f64::from(a.resolution);
        let width_mm = if span > 0.0 { span / res } else { 100.0 };
        (res, width_mm)
    } else if span > 0.0 {
        (span / 100.0, 100.0)
    } else {
        (DEFAULT_RES_UNITS_PER_MM, 100.0)
    }
}

/// Discover the primary Linux MT pointer touchpad under `sys_root/class/input`.
/// Prefers a readable device if multiple match; still returns an unreadable match so the GUI
/// can prompt the user about `input` group membership.
pub fn discover_touchpad(sys_root: &Path, dev_root: &Path) -> Option<TouchpadDeviceInfo> {
    let input_dir = sys_root.join("class/input");
    let rd = fs::read_dir(input_dir).ok()?;
    let mut events: Vec<(String, PathBuf)> = rd
        .flatten()
        .filter_map(|ent| {
            let name = ent.file_name().into_string().ok()?;
            if name.starts_with("event") && name[5..].bytes().all(|b| b.is_ascii_digit()) {
                Some((name, ent.path()))
            } else {
                None
            }
        })
        .collect();
    events.sort_by(|a, b| {
        let na: u32 = a.0[5..].parse().unwrap_or(u32::MAX);
        let nb: u32 = b.0[5..].parse().unwrap_or(u32::MAX);
        na.cmp(&nb).then_with(|| a.0.cmp(&b.0))
    });

    let mut fallback: Option<TouchpadDeviceInfo> = None;
    for (ev_name, ev_sys_path) in events {
        let dev_dir = ev_sys_path.join("device");
        let props = fs::read_to_string(dev_dir.join("properties")).unwrap_or_default();
        if !parse_sysfs_bitmask(&props, INPUT_PROP_POINTER)
            || parse_sysfs_bitmask(&props, INPUT_PROP_DIRECT)
        {
            continue;
        }
        let abs = fs::read_to_string(dev_dir.join("capabilities/abs")).unwrap_or_default();
        if !parse_sysfs_bitmask(&abs, ABS_MT_SLOT)
            || !parse_sysfs_bitmask(&abs, ABS_MT_POSITION_X)
            || !parse_sysfs_bitmask(&abs, ABS_MT_POSITION_Y)
            || !parse_sysfs_bitmask(&abs, ABS_MT_TRACKING_ID)
        {
            continue;
        }
        let key = fs::read_to_string(dev_dir.join("capabilities/key")).unwrap_or_default();
        if !parse_sysfs_bitmask(&key, BTN_TOOL_QUADTAP)
            && !parse_sysfs_bitmask(&key, BTN_TOOL_FINGER)
        {
            continue;
        }
        let name = fs::read_to_string(dev_dir.join("name"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| ev_name.clone());
        let event_path = dev_root.join("input").join(&ev_name);

        match OpenOptions::new().read(true).open(&event_path) {
            Ok(file) => {
                use std::os::fd::AsFd;
                let fd = file.as_fd();
                let abs_x = read_abs_info(fd, ABS_MT_POSITION_X as u32);
                let abs_y = read_abs_info(fd, ABS_MT_POSITION_Y as u32);
                let abs_slot = read_abs_info(fd, ABS_MT_SLOT as u32);
                let (res_x, width_mm) = axis_resolution(abs_x);
                let (res_y, height_mm) = axis_resolution(abs_y);
                let max_slots = abs_slot
                    .map(|s| s.maximum.saturating_add(1).clamp(1, MAX_SLOTS as i32) as u8)
                    .unwrap_or(5);
                return Some(TouchpadDeviceInfo {
                    event_path,
                    name,
                    readable: true,
                    max_slots,
                    res_x,
                    res_y,
                    width_mm,
                    height_mm,
                });
            }
            Err(_) => {
                if fallback.is_none() {
                    fallback = Some(TouchpadDeviceInfo {
                        event_path,
                        name,
                        readable: false,
                        max_slots: 5,
                        res_x: DEFAULT_RES_UNITS_PER_MM,
                        res_y: DEFAULT_RES_UNITS_PER_MM,
                        width_mm: 100.0,
                        height_mm: 70.0,
                    });
                }
            }
        }
    }
    fallback
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputEvent {
    pub tv_sec: i64,
    pub tv_usec: i64,
    pub ev_type: u16,
    pub code: u16,
    pub value: i32,
}

#[cfg(target_pointer_width = "64")]
pub const INPUT_EVENT_SIZE: usize = 24;
#[cfg(target_pointer_width = "32")]
pub const INPUT_EVENT_SIZE: usize = 16;

/// Safely decode Linux `struct input_event` records from raw bytes.
pub fn parse_input_events(buf: &[u8], out: &mut Vec<InputEvent>) {
    for chunk in buf.as_chunks::<INPUT_EVENT_SIZE>().0 {
        #[cfg(target_pointer_width = "64")]
        {
            let tv_sec = i64::from_ne_bytes(chunk[0..8].try_into().unwrap());
            let tv_usec = i64::from_ne_bytes(chunk[8..16].try_into().unwrap());
            let ev_type = u16::from_ne_bytes(chunk[16..18].try_into().unwrap());
            let code = u16::from_ne_bytes(chunk[18..20].try_into().unwrap());
            let value = i32::from_ne_bytes(chunk[20..24].try_into().unwrap());
            out.push(InputEvent {
                tv_sec,
                tv_usec,
                ev_type,
                code,
                value,
            });
        }
        #[cfg(target_pointer_width = "32")]
        {
            let tv_sec = i32::from_ne_bytes(chunk[0..4].try_into().unwrap()) as i64;
            let tv_usec = i32::from_ne_bytes(chunk[4..8].try_into().unwrap()) as i64;
            let ev_type = u16::from_ne_bytes(chunk[8..10].try_into().unwrap());
            let code = u16::from_ne_bytes(chunk[10..12].try_into().unwrap());
            let value = i32::from_ne_bytes(chunk[12..16].try_into().unwrap());
            out.push(InputEvent {
                tv_sec,
                tv_usec,
                ev_type,
                code,
                value,
            });
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvdevGesture {
    Tap4,
    Tap5,
    Swipe5Up,
    Swipe5Down,
    Swipe5Left,
    Swipe5Right,
    Pinch5In,
    Pinch5Out,
}

impl EvdevGesture {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Tap4 => "tap4",
            Self::Tap5 => "tap5",
            Self::Swipe5Up => "swipe5-up",
            Self::Swipe5Down => "swipe5-down",
            Self::Swipe5Left => "swipe5-left",
            Self::Swipe5Right => "swipe5-right",
            Self::Pinch5In => "pinch5-in",
            Self::Pinch5Out => "pinch5-out",
        }
    }

    pub fn fingers(&self) -> u8 {
        match self {
            Self::Tap4 => 4,
            _ => 5,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct SlotState {
    tracking_id: i32,
    x: i32,
    y: i32,
    is_palm: bool,
    start_x: i32,
    start_y: i32,
    snap_active: bool,
}

impl SlotState {
    fn reset() -> Self {
        Self {
            tracking_id: -1,
            x: 0,
            y: 0,
            is_palm: false,
            start_x: 0,
            start_y: 0,
            snap_active: false,
        }
    }

    fn is_active_finger(&self) -> bool {
        self.tracking_id >= 0 && !self.is_palm
    }
}

/// Zero-allocation Linux MT Protocol B gesture recognizer for gestures `libinput` drops or
/// delays: instant `tap4`, `tap5`, `swipe5-*`, and `pinch5-*`. Never emits for 1–3 fingers or
/// 4-finger swipes.
pub struct TouchpadGestureRecognizer {
    slots: [SlotState; MAX_SLOTS],
    current_slot: usize,
    res_x: f64,
    res_y: f64,
    episode_active: bool,
    episode_start_ms: u64,
    peak_fingers: u8,
    poisoned: bool,
    start_cx: f64,
    start_cy: f64,
    start_spread_mm: f64,
    max_travel_mm: f64,
    last_dx_mm: f64,
    last_dy_mm: f64,
    last_spread_mm: f64,
}

impl TouchpadGestureRecognizer {
    pub fn new(res_x: f64, res_y: f64) -> Self {
        Self {
            slots: [SlotState::reset(); MAX_SLOTS],
            current_slot: 0,
            res_x: if res_x > 0.0 {
                res_x
            } else {
                DEFAULT_RES_UNITS_PER_MM
            },
            res_y: if res_y > 0.0 {
                res_y
            } else {
                DEFAULT_RES_UNITS_PER_MM
            },
            episode_active: false,
            episode_start_ms: 0,
            peak_fingers: 0,
            poisoned: false,
            start_cx: 0.0,
            start_cy: 0.0,
            start_spread_mm: 0.0,
            max_travel_mm: 0.0,
            last_dx_mm: 0.0,
            last_dy_mm: 0.0,
            last_spread_mm: 0.0,
        }
    }

    fn reset_slots(&mut self) {
        self.slots = [SlotState::reset(); MAX_SLOTS];
        self.current_slot = 0;
    }

    fn reset_episode(&mut self) {
        self.episode_active = false;
        self.episode_start_ms = 0;
        self.peak_fingers = 0;
        self.poisoned = false;
        self.start_cx = 0.0;
        self.start_cy = 0.0;
        self.start_spread_mm = 0.0;
        self.max_travel_mm = 0.0;
        self.last_dx_mm = 0.0;
        self.last_dy_mm = 0.0;
        self.last_spread_mm = 0.0;
        for s in &mut self.slots {
            s.snap_active = false;
        }
    }

    fn active_finger_count(&self) -> u8 {
        self.slots.iter().filter(|s| s.is_active_finger()).count() as u8
    }

    fn snapshot_active(&mut self) {
        let mut sx = 0.0;
        let mut sy = 0.0;
        let mut n = 0usize;
        for s in &mut self.slots {
            if s.is_active_finger() {
                s.start_x = s.x;
                s.start_y = s.y;
                s.snap_active = true;
                sx += f64::from(s.x);
                sy += f64::from(s.y);
                n += 1;
            } else {
                s.snap_active = false;
            }
        }
        if n == 0 {
            return;
        }
        let nf = n as f64;
        self.start_cx = sx / nf;
        self.start_cy = sy / nf;
        let mut spread = 0.0;
        for s in &self.slots {
            if s.snap_active {
                let dx_mm = (f64::from(s.x) - self.start_cx) / self.res_x;
                let dy_mm = (f64::from(s.y) - self.start_cy) / self.res_y;
                spread += dx_mm.hypot(dy_mm);
            }
        }
        self.start_spread_mm = spread / nf;
        self.last_spread_mm = self.start_spread_mm;
        self.last_dx_mm = 0.0;
        self.last_dy_mm = 0.0;
        self.max_travel_mm = 0.0;
    }

    fn update_motion(&mut self) {
        let mut sx = 0.0;
        let mut sy = 0.0;
        let mut n = 0usize;
        let mut max_t = self.max_travel_mm;
        for s in &self.slots {
            if s.snap_active && s.is_active_finger() {
                let tx = (f64::from(s.x - s.start_x)) / self.res_x;
                let ty = (f64::from(s.y - s.start_y)) / self.res_y;
                let d = tx.hypot(ty);
                if d > max_t {
                    max_t = d;
                }
                sx += f64::from(s.x);
                sy += f64::from(s.y);
                n += 1;
            }
        }
        self.max_travel_mm = max_t;
        if n == 0 {
            return;
        }
        let nf = n as f64;
        let cx = sx / nf;
        let cy = sy / nf;
        self.last_dx_mm = (cx - self.start_cx) / self.res_x;
        self.last_dy_mm = (cy - self.start_cy) / self.res_y;
        let mut spread = 0.0;
        for s in &self.slots {
            if s.snap_active && s.is_active_finger() {
                let dx_mm = (f64::from(s.x) - cx) / self.res_x;
                let dy_mm = (f64::from(s.y) - cy) / self.res_y;
                spread += dx_mm.hypot(dy_mm);
            }
        }
        self.last_spread_mm = spread / nf;
    }

    fn classify_end(&self, dur_ms: u64) -> Option<EvdevGesture> {
        if self.poisoned {
            return None;
        }
        match self.peak_fingers {
            4 => {
                if dur_ms <= TAP4_MAX_MS && self.max_travel_mm <= TAP4_MAX_TRAVEL_MM {
                    Some(EvdevGesture::Tap4)
                } else {
                    None
                }
            }
            5 => {
                if dur_ms <= TAP5_MAX_MS && self.max_travel_mm <= TAP5_MAX_TRAVEL_MM {
                    return Some(EvdevGesture::Tap5);
                }
                let spread_delta = self.last_spread_mm - self.start_spread_mm;
                let abs_spread_delta = spread_delta.abs();
                let trans_mm = self.last_dx_mm.hypot(self.last_dy_mm);
                if self.start_spread_mm >= PINCH5_MIN_START_SPREAD_MM
                    && abs_spread_delta >= PINCH5_MIN_SPREAD_DELTA_MM
                    && abs_spread_delta >= PINCH5_VS_TRANSLATION_RATIO * trans_mm
                {
                    let ratio = self.last_spread_mm / self.start_spread_mm;
                    if ratio <= PINCH5_IN_RATIO {
                        return Some(EvdevGesture::Pinch5In);
                    }
                    if ratio >= PINCH5_OUT_RATIO {
                        return Some(EvdevGesture::Pinch5Out);
                    }
                }
                let abs_x = self.last_dx_mm.abs();
                let abs_y = self.last_dy_mm.abs();
                if abs_x >= abs_y {
                    if abs_x >= SWIPE5_MIN_MM && abs_x >= SWIPE5_DOMINANCE * abs_y {
                        return Some(if self.last_dx_mm > 0.0 {
                            EvdevGesture::Swipe5Right
                        } else {
                            EvdevGesture::Swipe5Left
                        });
                    }
                } else if abs_y >= SWIPE5_MIN_MM && abs_y >= SWIPE5_DOMINANCE * abs_x {
                    return Some(if self.last_dy_mm > 0.0 {
                        EvdevGesture::Swipe5Down
                    } else {
                        EvdevGesture::Swipe5Up
                    });
                }
                None
            }
            _ => None,
        }
    }

    pub fn feed(&mut self, ev: InputEvent) -> Option<EvdevGesture> {
        match ev.ev_type {
            EV_ABS => match ev.code as usize {
                ABS_MT_SLOT => {
                    if ev.value >= 0 && (ev.value as usize) < MAX_SLOTS {
                        self.current_slot = ev.value as usize;
                    }
                }
                ABS_MT_TRACKING_ID => {
                    let s = &mut self.slots[self.current_slot];
                    s.tracking_id = ev.value;
                    if ev.value < 0 {
                        s.is_palm = false;
                    }
                }
                ABS_MT_POSITION_X => {
                    self.slots[self.current_slot].x = ev.value;
                }
                ABS_MT_POSITION_Y => {
                    self.slots[self.current_slot].y = ev.value;
                }
                ABS_MT_TOOL_TYPE => {
                    let is_palm = ev.value == MT_TOOL_PALM;
                    self.slots[self.current_slot].is_palm = is_palm;
                    if is_palm {
                        self.poisoned = true;
                    }
                }
                _ => {}
            },
            EV_KEY => {
                if ev.code == BTN_LEFT && ev.value != 0 && self.episode_active {
                    self.poisoned = true;
                }
            }
            EV_SYN => {
                if ev.code == SYN_DROPPED {
                    self.reset_slots();
                    self.reset_episode();
                    return None;
                }
                if ev.code != SYN_REPORT {
                    return None;
                }
                let ev_ms = (ev.tv_sec.max(0) as u64)
                    .saturating_mul(1000)
                    .saturating_add((ev.tv_usec.max(0) as u64) / 1000);
                let fc = self.active_finger_count();
                if fc > 0 && !self.episode_active {
                    self.episode_active = true;
                    self.episode_start_ms = ev_ms;
                    self.peak_fingers = fc;
                    self.poisoned = self.slots.iter().any(|s| s.tracking_id >= 0 && s.is_palm);
                    if fc == 4 || fc == 5 {
                        self.snapshot_active();
                    }
                    return None;
                }
                if self.episode_active {
                    if self.slots.iter().any(|s| s.tracking_id >= 0 && s.is_palm) {
                        self.poisoned = true;
                    }
                    if fc > self.peak_fingers {
                        self.peak_fingers = fc;
                        if fc == 4 || fc == 5 {
                            self.snapshot_active();
                        }
                    } else if fc == self.peak_fingers && (fc == 4 || fc == 5) {
                        self.update_motion();
                    } else if fc == 0 {
                        let dur_ms = ev_ms.saturating_sub(self.episode_start_ms);
                        let out = self.classify_end(dur_ms);
                        self.reset_episode();
                        return out;
                    }
                }
            }
            _ => {}
        }
        None
    }
}

#[cfg(target_os = "linux")]
fn open_nonblock_read(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(path)
}

#[allow(unsafe_code)]
#[cfg(target_os = "linux")]
fn register_async_fd(file: File) -> io::Result<tokio::io::unix::AsyncFd<File>> {
    // SAFETY: `file` is an owned, open non-blocking evdev descriptor that remains valid
    // and exclusively owned by the returned `AsyncFd` until `AsyncFd` is dropped.
    unsafe { tokio::io::unix::AsyncFd::register(file).map_err(io::Error::from) }
}

#[cfg(not(target_os = "linux"))]
fn open_nonblock_read(_path: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "evdev is only supported on Linux",
    ))
}

/// Passive epoll-driven touchpad observer (zero extra OS threads, 0.00% idle CPU).
/// Invokes `on_gesture` only when a recognized Tier 2 gesture completes.
/// Exits cleanly if no touchpad exists or read permission is denied.
pub async fn run_touchpad_observer<F>(mut on_gesture: F)
where
    F: FnMut(EvdevGesture) + Send,
{
    #[cfg(not(target_os = "linux"))]
    {
        let _ = &mut on_gesture;
        return;
    }

    #[cfg(target_os = "linux")]
    loop {
        let Some(info) = discover_touchpad(Path::new("/sys"), Path::new("/dev")) else {
            return;
        };
        if !info.readable {
            return;
        }
        let file = match open_nonblock_read(&info.event_path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return,
            Err(_) => {
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
        };
        let Ok(async_fd) = register_async_fd(file) else {
            return;
        };
        let mut recognizer = TouchpadGestureRecognizer::new(info.res_x, info.res_y);
        let mut raw_buf = [0u8; INPUT_EVENT_SIZE * 64];
        let mut events = Vec::with_capacity(64);
        let mut carry = [0u8; INPUT_EVENT_SIZE];
        let mut carry_len = 0usize;

        let retry = loop {
            let Ok(mut guard) = async_fd.readable().await else {
                break false;
            };
            let mut should_retry = false;
            loop {
                match guard.get_inner().read(&mut raw_buf) {
                    Ok(0) => {
                        should_retry = true;
                        break;
                    }
                    Ok(n) => {
                        events.clear();
                        let mut start = 0usize;
                        if carry_len > 0 {
                            let need = INPUT_EVENT_SIZE - carry_len;
                            if n < need {
                                carry[carry_len..carry_len + n].copy_from_slice(&raw_buf[..n]);
                                carry_len += n;
                                continue;
                            }
                            carry[carry_len..INPUT_EVENT_SIZE].copy_from_slice(&raw_buf[..need]);
                            parse_input_events(&carry, &mut events);
                            carry_len = 0;
                            start = need;
                        }
                        let rem = n - start;
                        let aligned = rem - (rem % INPUT_EVENT_SIZE);
                        if aligned > 0 {
                            parse_input_events(&raw_buf[start..start + aligned], &mut events);
                        }
                        let tail = rem - aligned;
                        if tail > 0 {
                            carry[..tail].copy_from_slice(&raw_buf[start + aligned..n]);
                            carry_len = tail;
                        }
                        for ev in events.drain(..) {
                            if let Some(g) = recognizer.feed(ev) {
                                on_gesture(g);
                            }
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        guard.clear_ready();
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        should_retry = true;
                        break;
                    }
                }
            }
            if should_retry {
                break true;
            }
        };

        if !retry {
            return;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn mk_ev(ms: u64, ev_type: u16, code: u16, value: i32) -> InputEvent {
        InputEvent {
            tv_sec: (ms / 1000) as i64,
            tv_usec: ((ms % 1000) * 1000) as i64,
            ev_type,
            code,
            value,
        }
    }

    fn feed_all(rec: &mut TouchpadGestureRecognizer, evs: &[InputEvent]) -> Vec<EvdevGesture> {
        evs.iter().filter_map(|&e| rec.feed(e)).collect()
    }

    fn touch_down(slot: i32, tid: i32, x: i32, y: i32, ms: u64) -> [InputEvent; 4] {
        [
            mk_ev(ms, EV_ABS, ABS_MT_SLOT as u16, slot),
            mk_ev(ms, EV_ABS, ABS_MT_TRACKING_ID as u16, tid),
            mk_ev(ms, EV_ABS, ABS_MT_POSITION_X as u16, x),
            mk_ev(ms, EV_ABS, ABS_MT_POSITION_Y as u16, y),
        ]
    }

    fn touch_move(slot: i32, x: i32, y: i32, ms: u64) -> [InputEvent; 3] {
        [
            mk_ev(ms, EV_ABS, ABS_MT_SLOT as u16, slot),
            mk_ev(ms, EV_ABS, ABS_MT_POSITION_X as u16, x),
            mk_ev(ms, EV_ABS, ABS_MT_POSITION_Y as u16, y),
        ]
    }

    fn touch_up(slot: i32, ms: u64) -> [InputEvent; 2] {
        [
            mk_ev(ms, EV_ABS, ABS_MT_SLOT as u16, slot),
            mk_ev(ms, EV_ABS, ABS_MT_TRACKING_ID as u16, -1),
        ]
    }

    fn syn(ms: u64) -> InputEvent {
        mk_ev(ms, EV_SYN, SYN_REPORT, 0)
    }

    #[test]
    fn parse_sysfs_bitmask_matches_real_ascp1200_masks() {
        // Real masks from FX608JHR ASCP1200:00 093A:3016 Touchpad
        assert!(parse_sysfs_bitmask("5", INPUT_PROP_POINTER));
        assert!(!parse_sysfs_bitmask("5", INPUT_PROP_DIRECT));
        assert!(parse_sysfs_bitmask("5", 2)); // INPUT_PROP_BUTTONPAD
        assert!(parse_sysfs_bitmask("e520 10000 0 0 0 0", BTN_TOOL_FINGER));
        assert!(parse_sysfs_bitmask("e520 10000 0 0 0 0", BTN_TOOL_QUADTAP));
        assert!(!parse_sysfs_bitmask("e520 10000 0 0 0 0", 273)); // BTN_RIGHT
        assert!(parse_sysfs_bitmask("2e0800000000003", ABS_MT_SLOT));
        assert!(parse_sysfs_bitmask("2e0800000000003", ABS_MT_POSITION_X));
        assert!(parse_sysfs_bitmask("2e0800000000003", ABS_MT_POSITION_Y));
        assert!(parse_sysfs_bitmask("2e0800000000003", ABS_MT_TRACKING_ID));
    }

    #[test]
    fn discover_touchpad_picks_pointer_mt_and_ignores_touchscreen() {
        let td = tempdir().unwrap();
        let sys_root = td.path().join("sys");
        let dev_root = td.path().join("dev");
        fs::create_dir_all(dev_root.join("input")).unwrap();

        // event0: direct touchscreen (must be ignored)
        let ts = sys_root.join("class/input/event0/device");
        fs::create_dir_all(ts.join("capabilities")).unwrap();
        fs::write(ts.join("name"), "Touchscreen\n").unwrap();
        fs::write(ts.join("properties"), "2\n").unwrap();
        fs::write(ts.join("capabilities/abs"), "2e0800000000003\n").unwrap();
        fs::write(ts.join("capabilities/key"), "e520 10000 0 0 0 0\n").unwrap();
        fs::write(dev_root.join("input/event0"), b"").unwrap();

        // event3: pointer MT touchpad (must be picked)
        let tp = sys_root.join("class/input/event3/device");
        fs::create_dir_all(tp.join("capabilities")).unwrap();
        fs::write(tp.join("name"), "ASCP1200 Touchpad\n").unwrap();
        fs::write(tp.join("properties"), "5\n").unwrap();
        fs::write(tp.join("capabilities/abs"), "2e0800000000003\n").unwrap();
        fs::write(tp.join("capabilities/key"), "e520 10000 0 0 0 0\n").unwrap();
        fs::write(dev_root.join("input/event3"), b"").unwrap();

        let info = discover_touchpad(&sys_root, &dev_root).expect("should find touchpad");
        assert_eq!(info.name, "ASCP1200 Touchpad");
        assert_eq!(info.event_path, dev_root.join("input/event3"));
        assert!(info.readable);
    }

    #[test]
    fn parse_input_events_roundtrips_bytes() {
        let mut buf = Vec::new();
        #[cfg(target_pointer_width = "64")]
        {
            buf.extend_from_slice(&42i64.to_ne_bytes());
            buf.extend_from_slice(&123_000i64.to_ne_bytes());
            buf.extend_from_slice(&EV_ABS.to_ne_bytes());
            buf.extend_from_slice(&(ABS_MT_SLOT as u16).to_ne_bytes());
            buf.extend_from_slice(&3i32.to_ne_bytes());
        }
        #[cfg(target_pointer_width = "32")]
        {
            buf.extend_from_slice(&42i32.to_ne_bytes());
            buf.extend_from_slice(&123_000i32.to_ne_bytes());
            buf.extend_from_slice(&EV_ABS.to_ne_bytes());
            buf.extend_from_slice(&(ABS_MT_SLOT as u16).to_ne_bytes());
            buf.extend_from_slice(&3i32.to_ne_bytes());
        }
        let mut out = Vec::new();
        parse_input_events(&buf, &mut out);
        assert_eq!(
            out,
            vec![InputEvent {
                tv_sec: 42,
                tv_usec: 123_000,
                ev_type: EV_ABS,
                code: ABS_MT_SLOT as u16,
                value: 3,
            }]
        );
    }

    #[test]
    fn crisp_4finger_tap_and_staggered_landing_emit_tap4() {
        let mut rec = TouchpadGestureRecognizer::new(31.0, 31.0);
        let mut evs = Vec::new();
        for i in 0..4 {
            evs.extend_from_slice(&touch_down(i, i + 1, 1000 + i * 300, 1000, 100));
        }
        evs.push(syn(100));
        for i in 0..4 {
            evs.extend_from_slice(&touch_up(i, 180));
        }
        evs.push(syn(180));
        assert_eq!(feed_all(&mut rec, &evs), vec![EvdevGesture::Tap4]);

        // Staggered 4-finger landing (40 ms stagger, lift at 280 ms -> dur 180 ms)
        evs.clear();
        evs.extend_from_slice(&touch_down(0, 10, 1000, 1000, 100));
        evs.extend_from_slice(&touch_down(1, 11, 1300, 1000, 100));
        evs.push(syn(100));
        evs.extend_from_slice(&touch_down(2, 12, 1600, 1000, 140));
        evs.extend_from_slice(&touch_down(3, 13, 1900, 1000, 140));
        evs.push(syn(140));
        for i in 0..4 {
            evs.extend_from_slice(&touch_up(i, 280));
        }
        evs.push(syn(280));
        assert_eq!(feed_all(&mut rec, &evs), vec![EvdevGesture::Tap4]);
    }

    #[test]
    fn slow_hold_swipe_click_palm_and_123_fingers_do_not_emit_tap4() {
        let mut rec = TouchpadGestureRecognizer::new(31.0, 31.0);

        // Slow 4-finger hold (350 ms > 300 ms)
        let mut evs = Vec::new();
        for i in 0..4 {
            evs.extend_from_slice(&touch_down(i, i + 1, 1000 + i * 300, 1000, 0));
        }
        evs.push(syn(0));
        for i in 0..4 {
            evs.extend_from_slice(&touch_up(i, 350));
        }
        evs.push(syn(350));
        assert!(feed_all(&mut rec, &evs).is_empty());

        // 4-finger swipe (> 6 mm = > 186 units at 31 u/mm)
        evs.clear();
        for i in 0..4 {
            evs.extend_from_slice(&touch_down(i, i + 10, 1000 + i * 300, 1000, 0));
        }
        evs.push(syn(0));
        for i in 0..4 {
            evs.extend_from_slice(&touch_move(i, 1000 + i * 300, 1300, 80));
        }
        evs.push(syn(80));
        for i in 0..4 {
            evs.extend_from_slice(&touch_up(i, 120));
        }
        evs.push(syn(120));
        assert!(feed_all(&mut rec, &evs).is_empty());

        // 1/2/3-finger taps must never emit
        for n in 1..=3 {
            evs.clear();
            for i in 0..n {
                evs.extend_from_slice(&touch_down(i, i + 20, 1000 + i * 300, 1000, 0));
            }
            evs.push(syn(0));
            for i in 0..n {
                evs.extend_from_slice(&touch_up(i, 80));
            }
            evs.push(syn(80));
            assert!(feed_all(&mut rec, &evs).is_empty());
        }

        // Physical BTN_LEFT click poisons tap4
        evs.clear();
        for i in 0..4 {
            evs.extend_from_slice(&touch_down(i, i + 30, 1000 + i * 300, 1000, 0));
        }
        evs.push(syn(0));
        evs.push(mk_ev(40, EV_KEY, BTN_LEFT, 1));
        evs.push(syn(40));
        evs.push(mk_ev(80, EV_KEY, BTN_LEFT, 0));
        for i in 0..4 {
            evs.extend_from_slice(&touch_up(i, 80));
        }
        evs.push(syn(80));
        assert!(feed_all(&mut rec, &evs).is_empty());

        // Palm poisons episode
        evs.clear();
        for i in 0..4 {
            evs.extend_from_slice(&touch_down(i, i + 40, 1000 + i * 300, 1000, 0));
        }
        evs.push(mk_ev(0, EV_ABS, ABS_MT_TOOL_TYPE as u16, MT_TOOL_PALM));
        evs.push(syn(0));
        for i in 0..4 {
            evs.extend_from_slice(&touch_up(i, 80));
        }
        evs.push(syn(80));
        assert!(feed_all(&mut rec, &evs).is_empty());
    }

    #[test]
    fn syn_dropped_recovers_cleanly_for_next_gesture() {
        let mut rec = TouchpadGestureRecognizer::new(31.0, 31.0);
        let mut evs = Vec::new();
        for i in 0..4 {
            evs.extend_from_slice(&touch_down(i, i + 1, 1000 + i * 300, 1000, 0));
        }
        evs.push(syn(0));
        evs.push(mk_ev(20, EV_SYN, SYN_DROPPED, 0));
        assert!(feed_all(&mut rec, &evs).is_empty());

        // Clean episode after drop
        evs.clear();
        for i in 0..4 {
            evs.extend_from_slice(&touch_down(i, i + 10, 1000 + i * 300, 1000, 100));
        }
        evs.push(syn(100));
        for i in 0..4 {
            evs.extend_from_slice(&touch_up(i, 180));
        }
        evs.push(syn(180));
        assert_eq!(feed_all(&mut rec, &evs), vec![EvdevGesture::Tap4]);
    }

    #[test]
    fn five_finger_tap_swipes_diagonal_and_pinches() {
        let mut rec = TouchpadGestureRecognizer::new(31.0, 31.0);
        let base_pts = [
            (1000, 1200),
            (1500, 900),
            (2000, 800),
            (2500, 900),
            (3000, 1200),
        ];

        // Tap5
        let mut evs = Vec::new();
        for (i, &(x, y)) in base_pts.iter().enumerate() {
            evs.extend_from_slice(&touch_down(i as i32, i as i32 + 1, x, y, 0));
        }
        evs.push(syn(0));
        for i in 0..5 {
            evs.extend_from_slice(&touch_up(i, 100));
        }
        evs.push(syn(100));
        assert_eq!(feed_all(&mut rec, &evs), vec![EvdevGesture::Tap5]);

        // Swipe5 directions (700 units ≈ 22.6 mm)
        for (dx, dy, expected) in [
            (0, -700, Some(EvdevGesture::Swipe5Up)),
            (0, 700, Some(EvdevGesture::Swipe5Down)),
            (-700, 0, Some(EvdevGesture::Swipe5Left)),
            (700, 0, Some(EvdevGesture::Swipe5Right)),
            (600, 600, None), // diagonal rejected
        ] {
            evs.clear();
            for (i, &(x, y)) in base_pts.iter().enumerate() {
                evs.extend_from_slice(&touch_down(i as i32, i as i32 + 10, x, y, 0));
            }
            evs.push(syn(0));
            for (i, &(x, y)) in base_pts.iter().enumerate() {
                evs.extend_from_slice(&touch_move(i as i32, x + dx, y + dy, 200));
            }
            evs.push(syn(200));
            for i in 0..5 {
                evs.extend_from_slice(&touch_up(i, 400));
            }
            evs.push(syn(400));
            let got = feed_all(&mut rec, &evs);
            assert_eq!(got.first().copied(), expected, "dx={dx} dy={dy}");
        }

        // Pinch5In & Pinch5Out
        let cx = 2000.0;
        let cy = 1000.0;
        for (scale, expected) in [
            (0.60, EvdevGesture::Pinch5In),
            (1.45, EvdevGesture::Pinch5Out),
        ] {
            evs.clear();
            for (i, &(x, y)) in base_pts.iter().enumerate() {
                evs.extend_from_slice(&touch_down(i as i32, i as i32 + 20, x, y, 0));
            }
            evs.push(syn(0));
            for (i, &(x, y)) in base_pts.iter().enumerate() {
                let nx = (cx + (f64::from(x) - cx) * scale) as i32;
                let ny = (cy + (f64::from(y) - cy) * scale) as i32;
                evs.extend_from_slice(&touch_move(i as i32, nx, ny, 250));
            }
            evs.push(syn(250));
            for i in 0..5 {
                evs.extend_from_slice(&touch_up(i, 420));
            }
            evs.push(syn(420));
            assert_eq!(feed_all(&mut rec, &evs), vec![expected]);
        }
    }
}
