// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

pub mod app_info;
pub mod chartmath;
pub mod charts;
pub mod lean;
pub mod pages;
pub mod palette;
pub mod prefs;
#[cfg(feature = "qa")]
pub mod qa;
pub mod review;
pub mod runtime;
pub mod shell;
pub mod theme;
pub mod viewmodels;
pub mod widgets;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
