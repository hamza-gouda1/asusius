// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use asusius_core::models::{extract_security_advisories, ChangelogEntry};
use asusius_core::sanitize::strip_ansi_and_controls;

pub const MAX_CHANGELOG_BYTES: usize = 32 * 1024;

pub fn is_valid_package_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'.' | b'-' | b':')
        })
        && !name.starts_with('-')
}

pub fn build_changelog_entry(
    package: &str,
    source: &str,
    from_version: Option<&str>,
    to_version: Option<&str>,
    raw_text: &str,
    fetched_ts: u64,
) -> ChangelogEntry {
    let clean_text = strip_ansi_and_controls(raw_text, MAX_CHANGELOG_BYTES);
    let advisories = extract_security_advisories(&clean_text);
    let summary = summarize_changelog_lines(&clean_text, 40);
    ChangelogEntry {
        package: package.to_string(),
        source: source.to_string(),
        from_version: from_version.map(ToString::to_string),
        to_version: to_version.map(ToString::to_string),
        summary,
        advisories,
        fetched_ts,
    }
}

pub fn summarize_changelog_lines(clean_text: &str, max_lines: usize) -> String {
    let mut kept = Vec::new();
    for line in clean_text.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() && kept.last().map(|s: &String| s.is_empty()).unwrap_or(true) {
            continue;
        }
        kept.push(trimmed.to_string());
        if kept.len() >= max_lines {
            break;
        }
    }
    kept.join("\n")
}
