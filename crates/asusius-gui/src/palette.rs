// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Bordeaux GNOME shared palette tokens and WCAG contrast helpers.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteHex {
    pub accent: &'static str,
    pub accent_text: &'static str,
    pub bg_1: &'static str,
    pub bg_2: &'static str,
    pub bg_3: &'static str,
    pub fg_0: &'static str,
    pub fg_1: &'static str,
    pub gold: &'static str,
    pub on_accent: &'static str,
    pub sidebar: &'static str,
}

// BEGIN GENERATED BORDEAUX PALETTE
pub const DARK_HEX: PaletteHex = PaletteHex {
    accent: "#9E2A47",
    accent_text: "#F2A8BA",
    bg_1: "#201A1D",
    bg_2: "#2B2327",
    bg_3: "#362C31",
    fg_0: "#F3ECEE",
    fg_1: "#CFC3C6",
    gold: "#D2B88E",
    on_accent: "#FFF5F6",
    sidebar: "#292125",
};

pub const LIGHT_HEX: PaletteHex = PaletteHex {
    accent: "#7A1C34",
    accent_text: "#7A1C34",
    bg_1: "#F8F4EE",
    bg_2: "#FDFBF7",
    bg_3: "#E6DDCF",
    fg_0: "#2B1A1E",
    fg_1: "#5A454A",
    gold: "#936E38",
    on_accent: "#FFF7F2",
    sidebar: "#EFE8DD",
};

pub const ACCENT_BORDEAUX: &str = "#9E2A47";
pub const ACCENT_OXBLOOD_NOIR: &str = "#A82A3E";
pub const ACCENT_MERLOT_DAY: &str = "#7A1C34";
// END GENERATED BORDEAUX PALETTE

/// Taste Blueprint v2.1 Morning (warm parchment) tokens used by Cairo charts
/// and widgets while keeping the generated Bordeaux GNOME block in sync with CI.
pub const MORNING_TASTE_HEX: PaletteHex = PaletteHex {
    accent: "#7A1F2B",
    accent_text: "#7A1F2B",
    bg_1: "#F6F2EA",
    bg_2: "#EFE9DF",
    bg_3: "#E6DDD0",
    fg_0: "#1A1513",
    fg_1: "#594E48",
    gold: "#73531D",
    on_accent: "#FAF6F0",
    sidebar: "#EFE9DF",
};

/// Bordeaux Night Classic tokens (elevation ladder: sidebar #1E181B < window #201A1D
/// < card/view #2B2327 < popover #362C31) matching the Bordeaux GNOME desktop surfaces
/// while keeping the generated Bordeaux block intact for `tools/sync_tuf_palette.py --check`.
pub const NIGHT_TASTE_HEX: PaletteHex = PaletteHex {
    accent: "#9E2A47",
    accent_text: "#F2A8BA",
    bg_1: "#201A1D",
    bg_2: "#2B2327",
    bg_3: "#362C31",
    fg_0: "#F3ECEE",
    fg_1: "#CFC3C6",
    gold: "#D2B88E",
    on_accent: "#FFF5F6",
    sidebar: "#1E181B",
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

impl Rgba {
    pub const fn new(r: f64, g: f64, b: f64, a: f64) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgb(r: f64, g: f64, b: f64) -> Self {
        Self { r, g, b, a: 1.0 }
    }

    pub const fn with_alpha(self, a: f64) -> Self {
        Self { a, ..self }
    }
}

pub fn hex_to_rgb(hex: &str) -> Option<(f64, f64, f64)> {
    let s = hex.strip_prefix('#').unwrap_or(hex);
    if s.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some((
        f64::from(r) / 255.0,
        f64::from(g) / 255.0,
        f64::from(b) / 255.0,
    ))
}

const fn const_hex_nibble(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => 10 + (b - b'a'),
        b'A'..=b'F' => 10 + (b - b'A'),
        _ => 0,
    }
}

pub const fn const_hex_rgb(hex: &str) -> (f64, f64, f64) {
    let bytes = hex.as_bytes();
    let off = if bytes.len() == 7 && bytes[0] == b'#' {
        1
    } else {
        0
    };
    let r = (const_hex_nibble(bytes[off]) << 4) | const_hex_nibble(bytes[off + 1]);
    let g = (const_hex_nibble(bytes[off + 2]) << 4) | const_hex_nibble(bytes[off + 3]);
    let b = (const_hex_nibble(bytes[off + 4]) << 4) | const_hex_nibble(bytes[off + 5]);
    (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChartPalette {
    pub line: Rgba,
    pub fill: Rgba,
    pub grid: Rgba,
    pub dim: Rgba,
    pub gold: Rgba,
    pub point: Rgba,
    pub bg_card: Rgba,
    pub fg: Rgba,
    pub slate: Rgba,
    pub teal: Rgba,
    pub sage: Rgba,
    pub mauve: Rgba,
    pub rose: Rgba,
    pub muted: Rgba,
}

const fn rgba_from_hex(hex: &str, a: f64) -> Rgba {
    let (r, g, b) = const_hex_rgb(hex);
    Rgba::new(r, g, b, a)
}

pub const DARK_PALETTE: ChartPalette = ChartPalette {
    line: rgba_from_hex(NIGHT_TASTE_HEX.accent_text, 1.0),
    fill: rgba_from_hex(NIGHT_TASTE_HEX.accent, 1.0),
    grid: rgba_from_hex(NIGHT_TASTE_HEX.fg_0, 0.08),
    dim: rgba_from_hex(NIGHT_TASTE_HEX.fg_1, 0.78),
    gold: rgba_from_hex(NIGHT_TASTE_HEX.gold, 1.0),
    point: rgba_from_hex(NIGHT_TASTE_HEX.on_accent, 1.0),
    bg_card: rgba_from_hex(NIGHT_TASTE_HEX.bg_2, 1.0),
    fg: rgba_from_hex(NIGHT_TASTE_HEX.fg_0, 1.0),
    slate: Rgba::rgb(0.56, 0.68, 0.84),
    teal: rgba_from_hex("#63B4C4", 1.0),
    sage: Rgba::rgb(0.55, 0.76, 0.62),
    mauve: Rgba::rgb(0.76, 0.58, 0.82),
    rose: Rgba::rgb(0.95, 0.62, 0.55),
    muted: Rgba::rgb(0.62, 0.55, 0.57),
};

pub const LIGHT_PALETTE: ChartPalette = ChartPalette {
    line: rgba_from_hex(MORNING_TASTE_HEX.accent_text, 1.0),
    fill: rgba_from_hex(MORNING_TASTE_HEX.accent, 1.0),
    grid: rgba_from_hex(MORNING_TASTE_HEX.fg_0, 0.11),
    dim: rgba_from_hex(MORNING_TASTE_HEX.fg_1, 0.94),
    gold: rgba_from_hex(MORNING_TASTE_HEX.gold, 1.0),
    point: rgba_from_hex(MORNING_TASTE_HEX.bg_2, 1.0),
    bg_card: rgba_from_hex(MORNING_TASTE_HEX.bg_2, 1.0),
    fg: rgba_from_hex(MORNING_TASTE_HEX.fg_0, 1.0),
    slate: Rgba::rgb(0.24, 0.38, 0.58),
    teal: rgba_from_hex("#1F6473", 1.0),
    sage: Rgba::rgb(0.20, 0.47, 0.32),
    mauve: Rgba::rgb(0.50, 0.30, 0.58),
    rose: Rgba::rgb(0.78, 0.33, 0.25),
    muted: Rgba::rgb(0.42, 0.35, 0.38),
};

impl ChartPalette {
    pub fn for_dark(dark: bool) -> &'static Self {
        if dark {
            &DARK_PALETTE
        } else {
            &LIGHT_PALETTE
        }
    }

    pub fn series(&self, name: &str) -> Rgba {
        match name {
            "primary" => self.line,
            "gold" => self.gold,
            "slate" => self.slate,
            "teal" => self.teal,
            "sage" => self.sage,
            "mauve" => self.mauve,
            "rose" => self.rose,
            "muted" => self.muted,
            "fg" => self.fg,
            _ => self.line,
        }
    }
}

fn srgb_to_linear(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub fn relative_luminance(rgb: (f64, f64, f64)) -> f64 {
    0.2126 * srgb_to_linear(rgb.0) + 0.7152 * srgb_to_linear(rgb.1) + 0.0722 * srgb_to_linear(rgb.2)
}

pub fn wcag_contrast_ratio(fg: (f64, f64, f64), bg: (f64, f64, f64)) -> f64 {
    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}
