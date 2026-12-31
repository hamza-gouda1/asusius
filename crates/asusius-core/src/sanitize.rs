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

static HOME_SEG_RE: LazyLock<Regex> =
    LazyLock::new(|| bounded_re(r#"(/(?:var/)?home/)([^/\s'"]+)"#));
static MAC_RE: LazyLock<Regex> =
    LazyLock::new(|| ascii_re(r"(?i)\b(?:[0-9a-f]{2}:){5}[0-9a-f]{2}\b"));
static UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
    ascii_re(r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b")
});
static IPV4_RE: LazyLock<Regex> = LazyLock::new(|| {
    ascii_re(r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b")
});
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
                c.is_ascii_alphanumeric() || c == '_' || c == '-'
            });
        }
    }
    for tok in &ctx.serial_tokens {
        let t = tok.trim();
        let low = t.to_ascii_lowercase();
        if t.len() >= 4
            && !matches!(
                low.as_str(),
                "none" | "null" | "0000" | "default string" | "to be filled by o.e.m." | "asus"
            )
        {
            s = s.replace(t, "<serial>");
        }
    }
    s = SERIAL_KV_RE.replace_all(&s, "$1=<redacted>").into_owned();
    s = UUID_RE.replace_all(&s, "<uuid>").into_owned();
    s = MAC_RE.replace_all(&s, "<mac>").into_owned();
    s = redact_ipv6(&s);
    s = IPV4_RE.replace_all(&s, "<ip>").into_owned();
    s
}

/// Replaces valid RFC 4291 IPv6 literals (including compressed `::` and optional `%zone`)
/// with `<ip6>` without corrupting PCI BDFs (`0000:01:00.0`) or `HH:MM:SS` timestamps.
pub fn redact_ipv6(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let ch = input[i..].chars().next().unwrap_or('\0');
        let is_start = ch.is_ascii_hexdigit() || ch == ':';
        let prev_ok = if i == 0 {
            true
        } else {
            let pb = bytes[i - 1];
            !pb.is_ascii_alphanumeric() && pb != b'_'
        };
        if is_start && prev_ok {
            let mut end = i;
            let mut colons = 0usize;
            while end < bytes.len() {
                let b = bytes[end];
                if b.is_ascii_hexdigit() || b == b'.' {
                    end += 1;
                } else if b == b':' {
                    colons += 1;
                    end += 1;
                } else {
                    break;
                }
            }
            if colons >= 2 {
                // Trim trailing sentence punctuation (e.g. `fe80::1.`).
                let mut addr_end = end;
                while addr_end > i && bytes[addr_end - 1] == b'.' {
                    addr_end -= 1;
                }
                let candidate = &input[i..addr_end];
                let next_ok = if end >= bytes.len() {
                    true
                } else {
                    let nb = bytes[end];
                    !nb.is_ascii_alphanumeric() && nb != b'_'
                };
                if next_ok && candidate.parse::<std::net::Ipv6Addr>().is_ok() {
                    out.push_str("<ip6>");
                    let mut after = addr_end;
                    // Consume optional IPv6 zone identifier (e.g. `%wlp0s20f3`).
                    if after < bytes.len() && bytes[after] == b'%' {
                        let mut zend = after + 1;
                        while zend < bytes.len() {
                            let zb = bytes[zend];
                            if zb.is_ascii_alphanumeric() || zb == b'_' || zb == b'-' || zb == b'.'
                            {
                                zend += 1;
                            } else {
                                break;
                            }
                        }
                        if zend > after + 1 {
                            after = zend;
                        }
                    }
                    i = after;
                    continue;
                }
            }
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Recursively redact every string leaf in a JSON value while keeping JSON syntax valid.
pub fn redact_json_strings(val: &mut serde_json::Value, ctx: &RedactContext) {
    match val {
        serde_json::Value::String(s) => {
            *s = redact_hardware_report(s, ctx);
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                redact_json_strings(item, ctx);
            }
        }
        serde_json::Value::Object(map) => {
            for v in map.values_mut() {
                redact_json_strings(v, ctx);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_hardware_report_handles_ipv6_bdf_fqdn_var_home_and_placeholders() {
        let ctx = RedactContext {
            home: Some("/var/home/alice".into()),
            user: Some("alice".into()),
            hostname: Some("myhost".into()),
            serial_tokens: vec!["Default string".into(), "SN998877".into()],
        };
        let raw = "path=/var/home/alice/.local host=myhost.local pci=0000:01:00.0 time=12:34:56 \
                   ip6a=fe80::1%eth0 ip6b=::1 ip6c=2001:db8::1 full=fe80:0000:0000:0000:0202:b3ff:fe1e:8329 \
                   note=Default string sn=SN998877";
        let out = redact_hardware_report(raw, &ctx);
        assert!(out.contains("path=~/.local"), "{out}");
        assert!(out.contains("host=<hostname>.local"), "{out}");
        assert!(out.contains("pci=0000:01:00.0"), "{out}");
        assert!(out.contains("time=12:34:56"), "{out}");
        assert!(out.contains("ip6a=<ip6>"), "{out}");
        assert!(out.contains("ip6b=<ip6>"), "{out}");
        assert!(out.contains("ip6c=<ip6>"), "{out}");
        assert!(out.contains("full=<ip6>"), "{out}");
        assert!(out.contains("note=Default string"), "{out}");
        assert!(out.contains("sn=<serial>"), "{out}");
        assert!(!out.contains("alice"), "{out}");
        assert!(!out.contains("myhost"), "{out}");
        assert!(!out.contains("SN998877"), "{out}");
    }

    #[test]
    fn redact_json_strings_preserves_valid_json_when_leaf_ends_with_serial_kv() {
        let ctx = RedactContext {
            home: Some("/home/alice".into()),
            user: Some("alice".into()),
            hostname: Some("testhost".into()),
            serial_tokens: Vec::new(),
        };
        let mut val = serde_json::json!({
            "note": "serial=ABC123",
            "nested": ["pci=0000:01:00.0", "host=testhost"]
        });
        redact_json_strings(&mut val, &ctx);
        let serialized = serde_json::to_string(&val).unwrap();
        let reparsed: serde_json::Value = serde_json::from_str(&serialized).unwrap();
        assert_eq!(reparsed["note"].as_str().unwrap(), "serial=<redacted>");
        assert_eq!(reparsed["nested"][0].as_str().unwrap(), "pci=0000:01:00.0");
        assert_eq!(reparsed["nested"][1].as_str().unwrap(), "host=<hostname>");
    }
}
