// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![deny(clippy::all)]

pub mod apt_preflight;
pub mod changelog;
pub mod culprits;
pub mod dbus;
pub mod disk;
pub mod display;
pub mod hid;
pub mod mem;
pub mod nvml;
pub mod pci;
pub mod procs;
pub mod sampler;
pub mod services;
pub mod snapd;
pub mod subproc;
pub mod sysfs;
pub mod touchpad_evdev;
pub mod updates_runner;
pub mod upower;
