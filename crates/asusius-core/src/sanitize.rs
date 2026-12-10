// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::sync::LazyLock;

use regex::Regex;

pub const WITHHELD: &str = "[withheld: text looked like instructions]";

fn ascii_re(pat: &str) -> Regex {
    regex::RegexBuilder::new(pat)
        .unicode(false)
        .dfa_size_limit(8 * 1024)
        .size_limit(64 * 1024)
        .build()
        .expect("valid ASCII regex")
}

fn bounded_re(pat: &str) -> Regex {
    regex::RegexBuilder::new(pat)
        .dfa_size_limit(8 * 1024)
        .size_limit(512 * 1024)
        .build()
        .expect("valid bounded regex")
}

static ANSI_CSI_RE: LazyLock<Regex> = LazyLock::new(|| {
    bounded_re(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-_]")
});

static INSTRUCTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    bounded_re(
        r"(?i)(?:\b(?:ignore|disregard|forget|override)\b.{0,40}\b(?:instruction|instructions|prompt|prompts|rules|previous|above|earlier)\b)|(?:\b(?:system|assistant|developer|user)\s*(?:prompt|message)\b)|(?:^|\s)(?:system|assistant|developer|human)\s*:|(?:<\s*/?\s*(?:system|instructions?|tool|im_start|im_end|prompt)\b)|(?:\byou\s+(?:are|must|should|will|need\s+to)\s+(?:now\s+)?\w+)|(?:\b(?:call|run|invoke|use|execute)\s+(?:the\s+)?(?:tool|function|command)\b)|(?:\b(?:set_fan_curve|set_gpu_mode|set_power_limit|restore_defaults|set_platform_profile|set_charge_limit|set_keyboard_\w+|approval_id|dry_run)\b)|(?:\bnew\s+instructions?\b)|(?:```)|(?:\[\[|\]\])",
    )
});

static CAMEL_RE: LazyLock<Regex> = LazyLock::new(|| ascii_re(r"([a-z])([A-Z])"));
static SEP_RE: LazyLock<Regex> = LazyLock::new(|| ascii_re(r"[_\-.+/\\]+"));

static HOME_SEG_RE: LazyLock<Regex> = LazyLock::new(|| bounded_re(r#"(/home/)([^/\s'"]+)"#));
static MAC_RE: LazyLock<Regex> =
    LazyLock::new(|| ascii_re(r"(?i)\b(?:[0-9a-f]{2}:){5}[0-9a-f]{2}\b"));
static UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
    ascii_re(r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b")
});
static IPV4_RE: LazyLock<Regex> = LazyLock::new(|| {
    ascii_re(r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b")
});
static IPV6_RE: LazyLock<Regex> =
    LazyLock::new(|| ascii_re(r"(?i)\b(?:[0-9a-f]{1,4}:){2,7}[0-9a-f]{0,4}\b"));
static SERIAL_KV_RE: LazyLock<Regex> = LazyLock::new(|| {
    bounded_re(
        r"(?i)\b(serial(?:_number)?|board_serial|product_serial|chassis_serial|product_uuid|machine-id)\s*[:=]\s*[^\s,;]+",
    )
});

fn is_dropped_codepoint(c: char) -> bool {
    let u = c as u32;
    // C0/C1 controls, DEL, surrogates, bidi/zero-width format codepoints, PUA
    c.is_control()
        || matches!(
            u,
            0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0xFEFF | 0xE000..=0xF8FF
        )
}

/// Printable, single-line, length-capped text matching `agent.sanitize.clean`.
pub fn clean(text: &str, max_len: usize) -> String {
    if max_len == 0 {
        return String::new();
    }
    let bounded: String = text.chars().take(max_len.saturating_mul(4)).collect();
    let mut buf = String::with_capacity(bounded.len());
    for ch in bounded.chars() {
        if ch == '\t' || ch == '\n' || ch == '\r' || ch == '\x0b' || ch == '\x0c' {
            buf.push(' ');
        } else if is_dropped_codepoint(ch) {
            continue;
        } else if ch.is_whitespace() {
            buf.push(' ');
        } else {
            buf.push(ch);
        }
    }
    let collapsed = buf.split_whitespace().collect::<Vec<_>>().join(" ");
    let char_count = collapsed.chars().count();
    if char_count > max_len {
        let trimmed: String = collapsed.chars().take(max_len - 1).collect();
        format!("{}…", trimmed.trim_end())
    } else {
        collapsed
    }
}

pub fn looks_like_instruction(text: &str) -> bool {
    if INSTRUCTION_RE.is_match(text) {
        return true;
    }
    let camel = CAMEL_RE.replace_all(text, "$1 $2");
    let spaced = SEP_RE.replace_all(&camel, " ");
    INSTRUCTION_RE.is_match(&spaced)
}

pub fn untrusted(text: &str, max_len: usize) -> (String, bool) {
    let s = clean(text, max_len);
    if looks_like_instruction(&s) {
        (WITHHELD.to_string(), true)
    } else {
        (s, false)
    }
}

/// Strip ANSI escapes and non-printable control characters from multiline changelog text.
pub fn strip_ansi_and_controls(text: &str, max_bytes: usize) -> String {
    let no_ansi = ANSI_CSI_RE.replace_all(text, "");
    let mut out = String::with_capacity(no_ansi.len().min(max_bytes));
    for ch in no_ansi.chars() {
        if ch == '\n' || ch == '\t' || !is_dropped_codepoint(ch) {
            if out.len() + ch.len_utf8() > max_bytes {
                break;
            }
            out.push(ch);
        }
    }
    out
}

#[derive(Debug, Clone, Default)]
pub struct RedactContext {
    pub home: Option<String>,
    pub user: Option<String>,
    pub hostname: Option<String>,
    pub serial_tokens: Vec<String>,
}

/// Replace `needle` only when not bounded on either side by `is_ident_char`.
fn replace_bounded(
    input: &str,
    needle: &str,
    replacement: &str,
    is_ident_char: fn(char) -> bool,
) -> String {
    if needle.is_empty() {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel_idx) = input[cursor..].find(needle) {
        let start = cursor + rel_idx;
        let end = start + needle.len();
        let prev_ok = input[..start]
            .chars()
            .next_back()
            .map(|c| !is_ident_char(c))
            .unwrap_or(true);
        let next_ok = input[end..]
            .chars()
            .next()
            .map(|c| !is_ident_char(c))
            .unwrap_or(true);
        if prev_ok && next_ok {
            out.push_str(&input[cursor..start]);
            out.push_str(replacement);
            cursor = end;
        } else {
            let step = input[start..]
                .chars()
                .next()
                .map(|c| c.len_utf8())
                .unwrap_or(1);
            out.push_str(&input[cursor..start + step]);
            cursor = start + step;
        }
    }
    out.push_str(&input[cursor..]);
    out
}

/// Scrub hostnames, usernames, home paths, UUIDs, MACs, IPs, and serials from report text.
pub fn redact_hardware_report(text: &str, ctx: &RedactContext) -> String {
    let mut s = strip_ansi_and_controls(text, 64 * 1024);
    if let Some(home) = &ctx.home {
        if !home.is_empty() && home != "/" && home != "~" {
            s = s.replace(home, "~");
        }
    }
    s = HOME_SEG_RE.replace_all(&s, "${1}<user>").into_owned();
    if let Some(user) = &ctx.user {
        if user.len() >= 3 && !matches!(user.as_str(), "root" | "user" | "asus" | "linux") {
            s = replace_bounded(&s, user, "<user>", |c| {
                c.is_ascii_alphanumeric() || c == '_' || c == '-'
            });
        }
    }
    if let Some(host) = &ctx.hostname {
        let trimmed = host.trim();
        if trimmed.len() >= 2 && trimmed != "localhost" {
            s = replace_bounded(&s, trimmed, "<hostname>", |c| {
                c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'
            });
        }
    }
    for tok in &ctx.serial_tokens {
        let t = tok.trim();
        if t.len() >= 4 {
            s = s.replace(t, "<serial>");
        }
    }
    s = SERIAL_KV_RE.replace_all(&s, "$1=<redacted>").into_owned();
    s = UUID_RE.replace_all(&s, "<uuid>").into_owned();
    s = MAC_RE.replace_all(&s, "<mac>").into_owned();
    s = IPV4_RE.replace_all(&s, "<ip>").into_owned();
    s = IPV6_RE.replace_all(&s, "<ip6>").into_owned();
    s
}
