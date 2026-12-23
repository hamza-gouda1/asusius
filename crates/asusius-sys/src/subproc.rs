// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::os::unix::process::CommandExt;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use rustix::process::{kill_process_group, set_parent_process_death_signal, setpgid, Pid, Signal};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};

/// Child process placed into its own process group with `PR_SET_PDEATHSIG(SIGTERM)`,
/// killed cleanly (process group + child) when dropped or terminated.
pub struct ManagedChild {
    child: Option<Child>,
    pgid: Option<Pid>,
}

impl ManagedChild {
    pub fn spawn(program: &str, args: &[&str]) -> std::io::Result<Self> {
        let mut std_cmd = std::process::Command::new(program);
        std_cmd
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // SAFETY: Both `set_parent_process_death_signal` and `setpgid` are direct,
        // async-signal-safe kernel syscalls with no allocations or locks.
        unsafe {
            std_cmd.pre_exec(|| {
                let _ = set_parent_process_death_signal(Some(Signal::TERM));
                let _ = setpgid(None, None);
                Ok(())
            });
        }
        let mut cmd = Command::from(std_cmd);
        cmd.kill_on_drop(true);
        let child = cmd.spawn()?;
        let pgid = child.id().and_then(|id| Pid::from_raw(id as i32));
        Ok(Self {
            child: Some(child),
            pgid,
        })
    }

    pub fn id(&self) -> Option<u32> {
        self.child.as_ref().and_then(|c| c.id())
    }

    pub fn take_stdout(&mut self) -> Option<tokio::process::ChildStdout> {
        self.child.as_mut().and_then(|c| c.stdout.take())
    }

    pub fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        match self.child.as_mut() {
            Some(c) => {
                let res = c.try_wait();
                if matches!(res, Ok(Some(_))) {
                    self.pgid = None;
                }
                res
            }
            None => Ok(None),
        }
    }

    pub fn terminate(&mut self) {
        let alive = self.child.as_ref().and_then(|c| c.id()).is_some();
        if let Some(pgid) = self.pgid.take() {
            if alive {
                let _ = kill_process_group(pgid, Signal::TERM);
                let _ = kill_process_group(pgid, Signal::KILL);
            }
        }
        if let Some(child) = self.child.as_mut() {
            if alive {
                let _ = child.start_kill();
            }
        }
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        self.terminate();
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AudioLevels {
    pub bass: f64,
    pub mid: f64,
    pub treble: f64,
    pub full: f64,
}

impl AudioLevels {
    pub fn by_band(&self, band: &str) -> f64 {
        match band {
            "mid" => self.mid,
            "treble" => self.treble,
            "full" => self.full,
            _ => self.bass,
        }
    }
}

/// Hann-windowed Goertzel band analyzer matching Python `src/asusius/effects/audio.py` (11025 Hz mono).
pub fn analyze_pcm_s16le(bytes: &[u8], sample_rate: f64) -> AudioLevels {
    let n = bytes.len() / 2;
    if n < 16 {
        return AudioLevels::default();
    }
    let nf = n as f64;
    let mut samples = Vec::with_capacity(n);
    let mut sum_sq = 0.0_f64;
    for (i, chunk) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let s = i16::from_le_bytes([chunk[0], chunk[1]]) as f64 / 32768.0;
        let hann = 0.5 * (1.0 - (std::f64::consts::TAU * i as f64 / (nf - 1.0)).cos());
        let w = s * hann;
        sum_sq += s * s;
        samples.push(w);
    }

    let full = (sum_sq / nf).sqrt().clamp(0.0, 1.0);
    let band_energy = |freqs: &[f64]| -> f64 {
        let mut acc = 0.0;
        for &f in freqs {
            if f >= sample_rate * 0.49 {
                continue;
            }
            let omega = std::f64::consts::TAU * f / sample_rate;
            let coeff = 2.0 * omega.cos();
            let (mut s_prev, mut s_prev2) = (0.0_f64, 0.0_f64);
            for &x in &samples {
                let s = x + coeff * s_prev - s_prev2;
                s_prev2 = s_prev;
                s_prev = s;
            }
            let power = (s_prev2 * s_prev2 + s_prev * s_prev - coeff * s_prev * s_prev2).max(0.0);
            acc += (power / (nf * nf)).sqrt() * 2.0;
        }
        if freqs.is_empty() {
            0.0
        } else {
            (acc / freqs.len() as f64).clamp(0.0, 1.0)
        }
    };

    let bass = band_energy(&[45.0, 75.0, 110.0, 150.0]);
    let mid = band_energy(&[350.0, 700.0, 1150.0, 1750.0]);
    let treble = band_energy(&[2600.0, 3300.0, 4100.0, 4800.0]);

    AudioLevels {
        bass,
        mid,
        treble,
        full,
    }
}

#[derive(Debug, Default)]
struct Envelope {
    peak: f64,
    value: f64,
}

impl Envelope {
    fn step(&mut self, raw: f64) -> f64 {
        self.peak = (self.peak * 0.992).max(raw).max(0.02);
        let norm = (raw / self.peak).clamp(0.0, 1.0);
        if norm > self.value {
            self.value = 0.4 * self.value + 0.6 * norm;
        } else {
            self.value = 0.85 * self.value + 0.15 * norm;
        }
        self.value
    }
}

#[derive(Debug, Default)]
struct SharedAudio {
    levels: AudioLevels,
    waiting: Option<String>,
    ebass: Envelope,
    emid: Envelope,
    etreble: Envelope,
    efull: Envelope,
}

pub struct AudioMonitor {
    shared: Arc<Mutex<SharedAudio>>,
    child: Arc<Mutex<Option<ManagedChild>>>,
    reader_task: Option<tokio::task::JoinHandle<()>>,
}

impl AudioMonitor {
    pub fn start() -> Self {
        let shared = Arc::new(Mutex::new(SharedAudio::default()));
        let commands = [
            (
                "parec",
                &[
                    "--device=@DEFAULT_MONITOR@",
                    "--format=s16le",
                    "--channels=1",
                    "--rate=11025",
                    "--latency-msec=30",
                ][..],
            ),
            (
                "pw-record",
                &[
                    "--target=@DEFAULT_MONITOR@",
                    "--format=s16",
                    "--channels=1",
                    "--rate=11025",
                    "-",
                ][..],
            ),
        ];

        for (prog, args) in commands {
            if let Ok(mut child) = ManagedChild::spawn(prog, args) {
                if let Some(mut stdout) = child.take_stdout() {
                    let s_clone = Arc::clone(&shared);
                    let child_slot = Arc::new(Mutex::new(Some(child)));
                    let c_clone = Arc::clone(&child_slot);
                    let handle = tokio::spawn(async move {
                        let mut buf = [0u8; 736 * 2];
                        loop {
                            match stdout.read_exact(&mut buf).await {
                                Ok(_) => {
                                    let raw = analyze_pcm_s16le(&buf, 11025.0);
                                    if let Ok(mut guard) = s_clone.lock() {
                                        let b = guard.ebass.step(raw.bass);
                                        let m = guard.emid.step(raw.mid);
                                        let t = guard.etreble.step(raw.treble);
                                        let f = guard.efull.step(raw.full);
                                        guard.levels = AudioLevels {
                                            bass: b,
                                            mid: m,
                                            treble: t,
                                            full: f,
                                        };
                                        guard.waiting = None;
                                    }
                                }
                                Err(_) => {
                                    // Reap exited/broken audio child immediately to avoid zombie processes.
                                    if let Ok(mut cg) = c_clone.lock() {
                                        if let Some(mut ch) = cg.take() {
                                            ch.terminate();
                                            let _ = ch.try_wait();
                                        }
                                    }
                                    if let Ok(mut guard) = s_clone.lock() {
                                        guard.waiting = Some("waiting for audio stream".into());
                                    }
                                    break;
                                }
                            }
                        }
                    });
                    return Self {
                        shared,
                        child: child_slot,
                        reader_task: Some(handle),
                    };
                }
            }
        }

        if let Ok(mut guard) = shared.lock() {
            guard.waiting = Some("parec / pw-record unavailable".into());
        }
        Self {
            shared,
            child: Arc::new(Mutex::new(None)),
            reader_task: None,
        }
    }

    pub fn snapshot(&self) -> (AudioLevels, Option<String>) {
        match self.shared.lock() {
            Ok(g) => (g.levels, g.waiting.clone()),
            Err(_) => (AudioLevels::default(), None),
        }
    }
}

impl Drop for AudioMonitor {
    fn drop(&mut self) {
        if let Some(h) = self.reader_task.take() {
            h.abort();
        }
        // `ManagedChild::drop` terminates and kills the process group once.
        if let Ok(mut cg) = self.child.lock() {
            *cg = None;
        }
    }
}

#[derive(Debug, Default)]
struct SharedAmbient {
    rgb: Option<[u8; 3]>,
    waiting: Option<String>,
}

pub struct AmbientMonitor {
    shared: Arc<Mutex<SharedAmbient>>,
    child: Arc<Mutex<Option<ManagedChild>>>,
    reader_task: Option<tokio::task::JoinHandle<()>>,
}

/// Average RGB over 16x9x3 frame ignoring near-black pixels (`r+g+b <= 72`).
pub fn average_frame_rgb(rgb_bytes: &[u8]) -> [u8; 3] {
    let (mut sr, mut sg, mut sb, mut count) = (0u64, 0u64, 0u64, 0u64);
    for px in rgb_bytes.as_chunks::<3>().0 {
        let sum = px[0] as u16 + px[1] as u16 + px[2] as u16;
        if sum > 72 {
            sr += px[0] as u64;
            sg += px[1] as u64;
            sb += px[2] as u64;
            count += 1;
        }
    }
    if count == 0 {
        return [0, 0, 0];
    }
    [
        (sr / count).min(255) as u8,
        (sg / count).min(255) as u8,
        (sb / count).min(255) as u8,
    ]
}

impl AmbientMonitor {
    pub fn start(pipewire_node: Option<u32>) -> Self {
        let shared = Arc::new(Mutex::new(SharedAmbient::default()));
        let Some(node) = pipewire_node else {
            if let Ok(mut g) = shared.lock() {
                g.waiting = Some("no active screencast node".into());
            }
            return Self {
                shared,
                child: Arc::new(Mutex::new(None)),
                reader_task: None,
            };
        };
        let path_arg = format!("path={node}");
        let args = [
            "-q",
            "pipewiresrc",
            &path_arg,
            "!",
            "videorate",
            "!",
            "video/x-raw,framerate=4/1",
            "!",
            "videoscale",
            "!",
            "video/x-raw,format=RGB,width=16,height=9",
            "!",
            "fdsink",
            "fd=1",
        ];
        if let Ok(mut child) = ManagedChild::spawn("gst-launch-1.0", &args) {
            if let Some(mut stdout) = child.take_stdout() {
                let s_clone = Arc::clone(&shared);
                let child_slot = Arc::new(Mutex::new(Some(child)));
                let c_clone = Arc::clone(&child_slot);
                let handle = tokio::spawn(async move {
                    let mut frame = [0u8; 16 * 9 * 3];
                    loop {
                        match stdout.read_exact(&mut frame).await {
                            Ok(_) => {
                                let rgb = average_frame_rgb(&frame);
                                if let Ok(mut g) = s_clone.lock() {
                                    g.rgb = Some(rgb);
                                    g.waiting = None;
                                }
                            }
                            Err(_) => {
                                // Reap exited/broken gst-launch-1.0 immediately to avoid zombies.
                                if let Ok(mut cg) = c_clone.lock() {
                                    if let Some(mut ch) = cg.take() {
                                        ch.terminate();
                                        let _ = ch.try_wait();
                                    }
                                }
                                if let Ok(mut g) = s_clone.lock() {
                                    g.waiting = Some("screencast stream ended".into());
                                }
                                break;
                            }
                        }
                    }
                });
                return Self {
                    shared,
                    child: child_slot,
                    reader_task: Some(handle),
                };
            }
        }
        if let Ok(mut g) = shared.lock() {
            g.waiting = Some("gst-launch-1.0 unavailable".into());
        }
        Self {
            shared,
            child: Arc::new(Mutex::new(None)),
            reader_task: None,
        }
    }

    pub fn snapshot(&self) -> (Option<[u8; 3]>, Option<String>) {
        match self.shared.lock() {
            Ok(g) => (g.rgb, g.waiting.clone()),
            Err(_) => (None, None),
        }
    }
}

impl Drop for AmbientMonitor {
    fn drop(&mut self) {
        if let Some(h) = self.reader_task.take() {
            h.abort();
        }
        // `ManagedChild::drop` terminates and kills the process group once.
        if let Ok(mut cg) = self.child.lock() {
            *cg = None;
        }
    }
}

/// Compute local `(weekday 0=Mon..6=Sun, minutes_of_day 0..1440)` using TZif binary
/// transitions from `/etc/localtime` without `libc::localtime_r` or `unsafe` FFI.
pub fn local_weekday_and_minutes(unix_secs: i64) -> (usize, u32) {
    let offset = fs::read("/etc/localtime")
        .ok()
        .and_then(|bytes| tzif_utc_offset_secs(&bytes, unix_secs))
        .unwrap_or(0);
    let local_total = unix_secs.saturating_add(offset as i64);
    let days = local_total.div_euclid(86_400);
    let secs = local_total.rem_euclid(86_400);
    // 1970-01-01 (day 0) was Thursday (index 3 in Mon=0..Sun=6).
    let weekday = (days + 3).rem_euclid(7) as usize;
    (weekday, (secs / 60) as u32)
}

/// Compute local minutes of day (`0..1440`) using TZif binary transitions from
/// `/etc/localtime` without `libc::localtime_r` or `unsafe` FFI, falling back to UTC.
pub fn local_minutes_of_day(unix_secs: i64) -> u32 {
    local_weekday_and_minutes(unix_secs).1
}

pub fn tzif_utc_offset_secs(data: &[u8], unix_secs: i64) -> Option<i32> {
    if data.len() < 44 || &data[0..4] != b"TZif" {
        return None;
    }
    let version = data[4];
    let (hdr_off, is_64) = if version == b'2' || version == b'3' {
        // Locate second TZif header for 64-bit timestamps.
        if let Some(pos) = data[44..].windows(4).position(|w| w == b"TZif") {
            (44 + pos, true)
        } else {
            (0, false)
        }
    } else {
        (0, false)
    };
    if data.len() < hdr_off + 44 || &data[hdr_off..hdr_off + 4] != b"TZif" {
        return None;
    }
    let u32_be = |off: usize| -> usize {
        u32::from_be_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]) as usize
    };
    let isutcnt = u32_be(hdr_off + 20);
    let isstdcnt = u32_be(hdr_off + 24);
    let leapcnt = u32_be(hdr_off + 28);
    let timecnt = u32_be(hdr_off + 32);
    let typecnt = u32_be(hdr_off + 36);
    if typecnt == 0 {
        return None;
    }
    let t_size = if is_64 { 8 } else { 4 };
    let times_off = hdr_off + 44;
    let types_off = times_off.checked_add(timecnt.checked_mul(t_size)?)?;
    let ttinfo_off = types_off.checked_add(timecnt)?;
    let _end_need = ttinfo_off
        .checked_add(typecnt.checked_mul(6)?)?
        .checked_add(leapcnt * (t_size + 4) + isstdcnt + isutcnt)?;
    if data.len() < ttinfo_off + typecnt * 6 {
        return None;
    }

    let mut chosen_type = 0usize;
    if timecnt > 0 {
        let mut idx = None;
        for i in 0..timecnt {
            let off = times_off + i * t_size;
            let ts = if is_64 {
                i64::from_be_bytes(data[off..off + 8].try_into().ok()?)
            } else {
                i32::from_be_bytes(data[off..off + 4].try_into().ok()?) as i64
            };
            if ts <= unix_secs {
                idx = Some(i);
            } else {
                break;
            }
        }
        if let Some(i) = idx {
            chosen_type = data[types_off + i] as usize;
        }
    }
    let rec_off = ttinfo_off + chosen_type.min(typecnt - 1) * 6;
    Some(i32::from_be_bytes(
        data[rec_off..rec_off + 4].try_into().ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn managed_child_terminate_is_idempotent_after_reap() {
        let mut child = ManagedChild::spawn("true", &[]).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut exited = false;
        while std::time::Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                exited = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(exited, "expected `true` child to exit and be reaped");
        assert!(child.pgid.is_none(), "pgid must be cleared after reap");
        child.terminate();
        child.terminate();
    }
}
