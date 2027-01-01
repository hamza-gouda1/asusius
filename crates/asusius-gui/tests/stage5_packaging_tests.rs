// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Stage 5 integration tests: version synchronization, pure-Rust packaging metadata,
//! icon invariants, WCAG stylesheet contrast, and stdlib palette/archive tooling.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use asusius_core::quirks::QuirkRegistry;
use asusius_gui::palette::{
    hex_to_rgb, wcag_contrast_ratio, ACCENT_BORDEAUX, ACCENT_MERLOT_DAY, ACCENT_OXBLOOD_NOIR,
    DARK_HEX, LIGHT_HEX,
};
use tempfile::tempdir;

const LIVE_REPO: &str = "hamza-gouda1/asusius";
const DEAD_REPO: &str = "hamza-gouda1/tuf-control";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn read_repo(rel: &str) -> String {
    let p = repo_root().join(rel);
    fs::read_to_string(&p).unwrap_or_else(|e| panic!("failed to read {}: {e}", p.display()))
}

fn extract_line_value<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let trimmed = line.trim();
        trimmed.strip_prefix(prefix).map(str::trim)
    })
}

fn is_semver(s: &str) -> bool {
    let mut parts = s.split('.');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(a), Some(b), Some(c), None) => {
            !a.is_empty()
                && !b.is_empty()
                && !c.is_empty()
                && a.bytes().all(|x| x.is_ascii_digit())
                && b.bytes().all(|x| x.is_ascii_digit())
                && c.bytes().all(|x| x.is_ascii_digit())
        }
        _ => false,
    }
}

fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
}

fn parse_cargo_workspace_version(cargo_toml: &str) -> String {
    let mut in_ws_pkg = false;
    for line in cargo_toml.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_ws_pkg = t == "[workspace.package]";
            continue;
        }
        if in_ws_pkg {
            if let Some(rest) = t.strip_prefix("version") {
                if let Some(rhs) = rest.trim_start().strip_prefix('=') {
                    return rhs.trim().trim_matches('"').to_string();
                }
            }
        }
    }
    panic!("[workspace.package] version missing from Cargo.toml");
}

fn parse_lock_crate_versions(cargo_lock: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let mut in_pkg = false;
    let mut cur_name: Option<String> = None;
    let mut cur_ver: Option<String> = None;
    for line in cargo_lock.lines() {
        let t = line.trim();
        if t == "[[package]]" {
            if let (Some(n), Some(v)) = (cur_name.take(), cur_ver.take()) {
                map.insert(n, v);
            }
            in_pkg = true;
            cur_name = None;
            cur_ver = None;
            continue;
        }
        if !in_pkg {
            continue;
        }
        if let Some(rhs) = t.strip_prefix("name = ") {
            cur_name = Some(rhs.trim_matches('"').to_string());
        } else if let Some(rhs) = t.strip_prefix("version = ") {
            cur_ver = Some(rhs.trim_matches('"').to_string());
        }
    }
    if let (Some(n), Some(v)) = (cur_name.take(), cur_ver.take()) {
        map.insert(n, v);
    }
    map
}

fn parse_metainfo_first_release(xml: &str) -> (String, String) {
    let releases_idx = xml
        .find("<releases>")
        .expect("<releases> missing in metainfo");
    let after = &xml[releases_idx..];
    let rel_idx = after.find("<release ").expect("<release ...> missing");
    let rel_end = after[rel_idx..].find('>').expect("unclosed <release> tag");
    let tag = &after[rel_idx..rel_idx + rel_end];

    let extract_attr = |attr: &str| -> String {
        let needle = format!("{attr}=\"");
        let start = tag
            .find(&needle)
            .unwrap_or_else(|| panic!("missing {attr} attribute in {tag}"))
            + needle.len();
        let end = tag[start..]
            .find('"')
            .unwrap_or_else(|| panic!("unclosed {attr} in {tag}"));
        tag[start..start + end].to_string()
    };

    (extract_attr("version"), extract_attr("date"))
}

fn parse_changelog_first_release(changelog: &str) -> (String, String) {
    for line in changelog.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("## [") {
            if let Some((ver, rhs)) = rest.split_once("] - ") {
                let date = rhs.trim();
                if is_semver(ver) && is_iso_date(date) {
                    return (ver.to_string(), date.to_string());
                }
            }
        }
    }
    panic!("Latest dated release section `## [X.Y.Z] - YYYY-MM-DD` missing in CHANGELOG.md");
}

#[test]
fn all_release_versions_and_dates_are_synchronized() {
    let cargo_ver = parse_cargo_workspace_version(&read_repo("Cargo.toml"));
    assert!(is_semver(&cargo_ver), "invalid SemVer: {cargo_ver}");

    let lock_versions = parse_lock_crate_versions(&read_repo("Cargo.lock"));
    for crate_name in [
        "asusius-core",
        "asusius-sys",
        "asusius-helper",
        "asusius-cli",
        "asusiusd",
        "asusius-gui",
    ] {
        assert_eq!(
            lock_versions.get(crate_name).map(String::as_str),
            Some(cargo_ver.as_str()),
            "Cargo.lock crate {crate_name} out of sync"
        );
    }

    let pkgbuild = read_repo("packaging/arch/PKGBUILD");
    let pkgbuild_ver = extract_line_value(&pkgbuild, "pkgver=").expect("pkgver missing");

    let srcinfo = read_repo("packaging/arch/.SRCINFO");
    let srcinfo_ver = extract_line_value(&srcinfo, "pkgver =").expect(".SRCINFO pkgver missing");
    let expected_src_url = format!(
        "https://github.com/{LIVE_REPO}/releases/download/v{cargo_ver}/asusius-{cargo_ver}.tar.gz"
    );
    assert!(
        srcinfo.contains(&expected_src_url),
        ".SRCINFO source URL missing {expected_src_url}"
    );

    let deb = read_repo("packaging/deb/control");
    let deb_ver = extract_line_value(&deb, "Version:").expect("deb Version missing");

    let rpm = read_repo("packaging/rpm/asusius.spec");
    let rpm_ver = extract_line_value(&rpm, "Version:").expect("rpm Version missing");

    let flake = read_repo("flake.nix");
    let flake_ver = flake
        .lines()
        .find_map(|line| {
            let t = line.trim();
            t.strip_prefix("version = ")
                .map(|r| r.trim_end_matches(';').trim().trim_matches('"'))
        })
        .expect("flake.nix version missing");

    let (meta_ver, meta_date) =
        parse_metainfo_first_release(&read_repo("data/Asusius.metainfo.xml"));
    assert!(
        is_iso_date(&meta_date),
        "invalid metainfo date: {meta_date}"
    );

    let (chg_ver, chg_date) = parse_changelog_first_release(&read_repo("CHANGELOG.md"));

    let found = [
        ("Cargo.toml", cargo_ver.as_str()),
        ("packaging/arch/PKGBUILD", pkgbuild_ver),
        ("packaging/arch/.SRCINFO", srcinfo_ver),
        ("packaging/deb/control", deb_ver),
        ("packaging/rpm/asusius.spec", rpm_ver),
        ("flake.nix", flake_ver),
        ("data/Asusius.metainfo.xml", meta_ver.as_str()),
        ("CHANGELOG.md", chg_ver.as_str()),
    ];
    for (file, v) in found {
        assert_eq!(
            v, cargo_ver,
            "version mismatch in {file}: got {v}, expected {cargo_ver}"
        );
    }
    assert_eq!(
        meta_date, chg_date,
        "metainfo release date {meta_date} != CHANGELOG date {chg_date}"
    );
}

#[test]
fn python_retirement_and_pure_rust_packaging_invariants() {
    let root = repo_root();
    assert!(
        !root.join("src").exists(),
        "retired src/ directory must be removed"
    );
    assert!(
        !root.join("pyproject.toml").exists(),
        "retired pyproject.toml must be removed"
    );

    let banned_python_tokens = [
        "python3-gi",
        "python-gobject",
        "python3-cairo",
        "python-cairo",
        "python3-build",
        "python-build",
        "pyproject",
        "pip3 install",
    ];
    for manifest in [
        "packaging/deb/control",
        "packaging/deb/build-deb.sh",
        "packaging/rpm/asusius.spec",
        "packaging/arch/PKGBUILD",
        "packaging/arch/.SRCINFO",
        "flake.nix",
        "packaging/flatpak/io.github.hamzagouda.Asusius.yml",
        "install.sh",
    ] {
        let text = read_repo(manifest);
        for token in banned_python_tokens {
            assert!(
                !text.contains(token),
                "retired Python dependency/build token {token:?} found in {manifest}"
            );
        }
    }
}

#[test]
fn metadata_urls_and_mcp_registry_ownership_tag_are_valid() {
    for rel in [
        "README.md",
        "data/Asusius.metainfo.xml",
        "data/systemd/asusiusd.service",
        ".github/ISSUE_TEMPLATE/config.yml",
        "docs/QUICKSTART.md",
    ] {
        let text = read_repo(rel);
        assert!(
            !text.contains(DEAD_REPO),
            "retired repo reference {DEAD_REPO} found in {rel}"
        );
    }

    let readme = read_repo("README.md");
    assert!(readme.contains(&format!(
        "https://github.com/{LIVE_REPO}/actions/workflows/ci.yml"
    )));
    assert!(readme.contains(&format!(
        "https://github.com/{LIVE_REPO}/issues/new?template=hardware_report.yml"
    )));
    assert!(
        readme.contains("<!-- mcp-name: io.github.hamza-gouda1/asusius -->"),
        "MCP Registry ownership marker missing from README.md"
    );

    let meta = read_repo("data/Asusius.metainfo.xml");
    assert!(meta.contains(&format!("https://raw.githubusercontent.com/{LIVE_REPO}/")));

    let service = read_repo("data/systemd/asusiusd.service");
    assert!(service.contains(&format!(
        "Documentation=https://github.com/{LIVE_REPO}/blob/main/"
    )));

    let issue_cfg = read_repo(".github/ISSUE_TEMPLATE/config.yml");
    assert!(issue_cfg.contains(&format!(
        "https://github.com/{LIVE_REPO}/security/advisories/new"
    )));
}

#[test]
fn icon_assets_and_svg_url_references_are_valid() {
    let icon = read_repo("data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius.svg");
    let res_icon = read_repo(
        "crates/asusius-gui/resources/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius.svg",
    );
    assert_eq!(
        icon, res_icon,
        "app SVG drifted between data/ and resources/"
    );
    assert!(!icon.contains("\"TC\""));
    assert!(icon.contains("viewBox=\"0 0 128 128\""));
    assert!(icon.contains("<svg") && icon.contains("</svg>"));

    // Check foreground emblem contrast against dial surface midtone
    let emblem_contrast = wcag_contrast_ratio(
        hex_to_rgb("#FFF6E8").unwrap(),
        hex_to_rgb("#912240").unwrap(),
    );
    assert!(
        emblem_contrast >= 4.5,
        "dial emblem contrast {emblem_contrast:.2} < 4.5"
    );

    let sym =
        read_repo("data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg");
    let res_sym = read_repo(
        "crates/asusius-gui/resources/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg",
    );
    assert_eq!(
        sym, res_sym,
        "symbolic SVG drifted between data/ and resources/"
    );
    assert!(sym.contains("viewBox=\"0 0 16 16\""));
    assert!(sym.contains("fill=\"#241f31\""));
    assert!(!sym.contains("<linearGradient"));
    assert!(!sym.contains("<radialGradient"));
    assert!(!sym.contains("<filter"));
    assert!(!sym.contains("stroke="));

    let png_bytes = fs::read(repo_root().join(
        "crates/asusius-gui/resources/icons/hicolor/128x128/apps/io.github.hamzagouda.Asusius.png",
    ))
    .expect("pre-rendered 128x128 PNG app icon missing");
    assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(png_bytes.len() >= 24);
    assert_eq!(&png_bytes[12..16], b"IHDR");
    let png_w = u32::from_be_bytes(png_bytes[16..20].try_into().unwrap());
    let png_h = u32::from_be_bytes(png_bytes[20..24].try_into().unwrap());
    assert_eq!((png_w, png_h), (128, 128));

    for svg_rel in [
        "data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius.svg",
        "data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg",
        "docs/brand/asusius-hero-dark.svg",
        "docs/brand/asusius-hero-light.svg",
    ] {
        let svg = read_repo(svg_rel);
        let mut ids = BTreeSet::new();
        let mut search = svg.as_str();
        while let Some(pos) = search.find("id=\"") {
            let rest = &search[pos + 4..];
            if let Some(end) = rest.find('"') {
                ids.insert(rest[..end].to_string());
                search = &rest[end + 1..];
            } else {
                break;
            }
        }
        let mut u = svg.as_str();
        while let Some(pos) = u.find("url(#") {
            let rest = &u[pos + 5..];
            if let Some(end) = rest.find(')') {
                let target = &rest[..end];
                assert!(ids.contains(target), "broken url(#{target}) in {svg_rel}");
                u = &rest[end + 1..];
            } else {
                break;
            }
        }
    }

    for action_svg in [
        "asusius-cpu-symbolic.svg",
        "asusius-memory-symbolic.svg",
        "asusius-dgpu-symbolic.svg",
        "asusius-igpu-symbolic.svg",
        "asusius-fan-symbolic.svg",
        "asusius-fan-curve-symbolic.svg",
        "asusius-gpu-mode-symbolic.svg",
    ] {
        let data_txt = read_repo(&format!("data/icons/hicolor/scalable/actions/{action_svg}"));
        let res_txt = read_repo(&format!(
            "crates/asusius-gui/resources/icons/hicolor/scalable/actions/{action_svg}"
        ));
        assert_eq!(
            data_txt, res_txt,
            "symbolic action icon drift: {action_svg}"
        );
        assert!(data_txt.contains("viewBox=\"0 0 16 16\""), "{action_svg}");
        assert!(data_txt.contains("fill=\"#241f31\""), "{action_svg}");
        assert!(!data_txt.contains("<linearGradient"), "{action_svg}");
        assert!(!data_txt.contains("<radialGradient"), "{action_svg}");
        assert!(!data_txt.contains("<filter"), "{action_svg}");
        assert!(!data_txt.contains("stroke="), "{action_svg}");
    }
}

#[test]
fn bundled_quirks_catalog_matches_models_json() {
    let json_text = read_repo("data/quirks/models.json");
    let from_disk = QuirkRegistry::from_json(&json_text).expect("valid models.json");
    let embedded = QuirkRegistry::embedded().expect("valid embedded quirks");
    assert_eq!(from_disk.profiles(), embedded.profiles());
    assert!(!embedded.profiles().is_empty());
}

fn mix_rgb(top: (f64, f64, f64), base: (f64, f64, f64), alpha: f64) -> (f64, f64, f64) {
    (
        top.0 * alpha + base.0 * (1.0 - alpha),
        top.1 * alpha + base.1 * (1.0 - alpha),
        top.2 * alpha + base.2 * (1.0 - alpha),
    )
}

#[test]
fn stylesheet_dark_secondary_text_and_checkmarks_meet_wcag_contrast() {
    let dark_css = read_repo("crates/asusius-gui/resources/style-dark.css");
    let light_css = read_repo("crates/asusius-gui/resources/style.css");

    let fg = hex_to_rgb(DARK_HEX.fg_0).unwrap();
    let bg1 = hex_to_rgb(DARK_HEX.bg_1).unwrap();
    let card = hex_to_rgb(DARK_HEX.bg_2).unwrap();
    let sidebar = hex_to_rgb(DARK_HEX.sidebar).unwrap();
    let popover = hex_to_rgb(DARK_HEX.bg_3).unwrap();
    let accent_dark = hex_to_rgb(DARK_HEX.accent).unwrap();

    let surfaces = [
        ("window", bg1),
        ("card", card),
        ("sidebar", sidebar),
        ("popover", popover),
        ("stat cell", mix_rgb(fg, card, 0.035)),
        ("entry on window", mix_rgb(fg, bg1, 0.10)),
        ("entry on card", mix_rgb(fg, card, 0.10)),
        ("selected popover row", mix_rgb(accent_dark, popover, 0.38)),
    ];

    for selector in [".dim-label", "entry > text > placeholder"] {
        let opacity: f64 = dark_css
            .lines()
            .find_map(|line| {
                let t = line.trim();
                if t.starts_with(selector) && t.contains("opacity:") {
                    let after = t.split("opacity:").nth(1)?;
                    let num = after.split(';').next()?.trim();
                    num.parse::<f64>().ok()
                } else {
                    None
                }
            })
            .unwrap_or_else(|| panic!("opacity rule missing for {selector}"));

        for (name, surface) in surfaces {
            let text = mix_rgb(fg, surface, opacity);
            let ratio = wcag_contrast_ratio(text, surface);
            assert!(
                ratio >= 4.5,
                "{selector} contrast {ratio:.2} < 4.5 on dark surface {name}"
            );
        }
    }

    // Light checked checkmark uses accent_fg_color on accent_bg_color; dark uses gold_color.
    assert!(light_css.contains("color: @accent_fg_color;"));
    assert!(dark_css.contains("color: @gold_color;"));
    let light_ratio = wcag_contrast_ratio(
        hex_to_rgb(LIGHT_HEX.on_accent).unwrap(),
        hex_to_rgb(LIGHT_HEX.accent).unwrap(),
    );
    let dark_ratio = wcag_contrast_ratio(
        hex_to_rgb(DARK_HEX.gold).unwrap(),
        hex_to_rgb(DARK_HEX.accent).unwrap(),
    );
    assert!(
        light_ratio >= 3.0,
        "light checkmark contrast {light_ratio:.2}"
    );
    assert!(dark_ratio >= 3.0, "dark checkmark contrast {dark_ratio:.2}");
}

#[test]
fn merlot_day_chart_dim_focus_and_dark_card_border_meet_wcag() {
    use asusius_gui::palette::LIGHT_PALETTE;

    let light_bg2 = hex_to_rgb(LIGHT_HEX.bg_2).unwrap();
    let light_bg3 = hex_to_rgb(LIGHT_HEX.bg_3).unwrap();
    let light_accent = hex_to_rgb(LIGHT_HEX.accent).unwrap();
    let dim_rgb = (
        LIGHT_PALETTE.dim.r * LIGHT_PALETTE.dim.a + light_bg2.0 * (1.0 - LIGHT_PALETTE.dim.a),
        LIGHT_PALETTE.dim.g * LIGHT_PALETTE.dim.a + light_bg2.1 * (1.0 - LIGHT_PALETTE.dim.a),
        LIGHT_PALETTE.dim.b * LIGHT_PALETTE.dim.a + light_bg2.2 * (1.0 - LIGHT_PALETTE.dim.a),
    );
    let dim_ratio = wcag_contrast_ratio(dim_rgb, light_bg2);
    assert!(
        dim_ratio >= 4.5,
        "Merlot-Day chart dim label contrast {dim_ratio:.2} < 4.5"
    );

    let focus_ratio = wcag_contrast_ratio(light_accent, light_bg3);
    assert!(
        focus_ratio >= 3.0,
        "Merlot-Day focus ring on raised surface contrast {focus_ratio:.2} < 3.0"
    );

    let tick_ratio = wcag_contrast_ratio(light_accent, light_bg2);
    assert!(
        tick_ratio >= 4.5,
        "Merlot-Day active tick contrast {tick_ratio:.2} < 4.5"
    );

    let dark_bg2 = hex_to_rgb(DARK_HEX.bg_2).unwrap();
    let dark_accent_border = mix_rgb(hex_to_rgb(DARK_HEX.accent_text).unwrap(), dark_bg2, 0.72);
    let dark_border_ratio = wcag_contrast_ratio(dark_accent_border, dark_bg2);
    assert!(
        dark_border_ratio >= 3.0,
        "Dark active card border contrast {dark_border_ratio:.2} < 3.0"
    );
}

#[test]
fn sync_tuf_palette_and_release_archive_tools_work_without_src_asusius() {
    let root = repo_root();
    let td = tempdir().unwrap();
    let source = td.path().join("source");
    let target = td.path().join("target");
    fs::create_dir_all(source.join("tokens")).unwrap();
    fs::create_dir_all(target.join("crates/asusius-gui/src")).unwrap();
    fs::create_dir_all(target.join("crates/asusius-gui/resources")).unwrap();

    fs::write(
        target.join("crates/asusius-gui/src/palette.rs"),
        "// header\n// BEGIN GENERATED BORDEAUX PALETTE\npub const OLD: &str = \"#000000\";\n// END GENERATED BORDEAUX PALETTE\n// footer\n",
    )
    .unwrap();
    for css in ["style.css", "style-dark.css"] {
        fs::write(
            target.join("crates/asusius-gui/resources").join(css),
            "/* fixture */\n@define-color old #000000;\n.tile { padding: 16px; }\n",
        )
        .unwrap();
    }

    let tokens_toml = format!(
        "[variant.Bordeaux.palette]\naccent = \"{}\"\naccent-text = \"{}\"\nbg-1 = \"{}\"\nbg-2 = \"{}\"\nbg-3 = \"{}\"\nfg-0 = \"{}\"\nfg-1 = \"{}\"\ngold = \"{}\"\non-accent = \"{}\"\nsidebar = \"{}\"\n\
[variant.Merlot-Day.palette]\naccent = \"{}\"\naccent-text = \"{}\"\nbg-1 = \"{}\"\nbg-2 = \"{}\"\nbg-3 = \"{}\"\nfg-0 = \"{}\"\nfg-1 = \"{}\"\ngold = \"{}\"\non-accent = \"{}\"\nsidebar = \"{}\"\n\
[variant.Oxblood-Noir.palette]\naccent = \"{ACCENT_OXBLOOD_NOIR}\"\n",
        DARK_HEX.accent, DARK_HEX.accent_text, DARK_HEX.bg_1, DARK_HEX.bg_2, DARK_HEX.bg_3,
        DARK_HEX.fg_0, DARK_HEX.fg_1, DARK_HEX.gold, DARK_HEX.on_accent, DARK_HEX.sidebar,
        LIGHT_HEX.accent, LIGHT_HEX.accent_text, LIGHT_HEX.bg_1, LIGHT_HEX.bg_2, LIGHT_HEX.bg_3,
        LIGHT_HEX.fg_0, LIGHT_HEX.fg_1, LIGHT_HEX.gold, LIGHT_HEX.on_accent, LIGHT_HEX.sidebar,
    );
    fs::write(source.join("tokens/tokens.toml"), &tokens_toml).unwrap();

    let script = root.join("tools/sync_tuf_palette.py");
    let check_stale = Command::new("python3")
        .args([
            script.to_str().unwrap(),
            "--source",
            source.to_str().unwrap(),
            "--target",
            target.to_str().unwrap(),
            "--check",
        ])
        .output()
        .unwrap();
    assert_eq!(check_stale.status.code(), Some(1), "expected stale exit=1");

    let repair = Command::new("python3")
        .args([
            script.to_str().unwrap(),
            "--source",
            source.to_str().unwrap(),
            "--target",
            target.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        repair.status.success(),
        "repair failed: {}",
        String::from_utf8_lossy(&repair.stderr)
    );

    let check_clean = Command::new("python3")
        .args([
            script.to_str().unwrap(),
            "--source",
            source.to_str().unwrap(),
            "--target",
            target.to_str().unwrap(),
            "--check",
        ])
        .output()
        .unwrap();
    assert!(
        check_clean.status.success(),
        "clean check failed after repair"
    );

    let generated_rs =
        fs::read_to_string(target.join("crates/asusius-gui/src/palette.rs")).unwrap();
    assert!(generated_rs.contains(&format!(
        "pub const ACCENT_BORDEAUX: &str = \"{ACCENT_BORDEAUX}\";"
    )));
    assert!(generated_rs.contains(&format!(
        "pub const ACCENT_MERLOT_DAY: &str = \"{ACCENT_MERLOT_DAY}\";"
    )));

    // Invalid hex colour fails without mutating target
    fs::write(
        source.join("tokens/tokens.toml"),
        tokens_toml.replace(LIGHT_HEX.gold, "invalid"),
    )
    .unwrap();
    let bad = Command::new("python3")
        .args([
            script.to_str().unwrap(),
            "--source",
            source.to_str().unwrap(),
            "--target",
            target.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!bad.status.success(), "invalid hex must fail");
    assert_eq!(
        fs::read_to_string(target.join("crates/asusius-gui/src/palette.rs")).unwrap(),
        generated_rs,
        "failed run mutated palette.rs"
    );

    // release_archive.py repo detection & invalid tag guard (stdlib only)
    let archive_script = root.join("tools/release_archive.py");
    let py_check = r#"
import importlib.util, sys
from pathlib import Path
spec = importlib.util.spec_from_file_location("ra", sys.argv[1])
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)
repo = Path(sys.argv[2])
assert mod._is_project_repository(repo)
assert mod._is_project_repository(Path("/tmp/Asusius"))
for bad in ("--all", "../main", "v1.2.3/../../bad", "main"):
    try:
        mod.build_archive(repo, bad, Path("unused"))
        raise AssertionError(f"accepted bad tag {bad}")
    except ValueError:
        pass
"#;
    let ra_out = Command::new("python3")
        .arg("-c")
        .arg(py_check)
        .arg(&archive_script)
        .arg(&root)
        .output()
        .unwrap();
    assert!(
        ra_out.status.success(),
        "release_archive validation failed: {}",
        String::from_utf8_lossy(&ra_out.stderr)
    );
}

#[test]
fn udev_rules_are_least_privilege_and_packaged_everywhere() {
    let rules = read_repo("packaging/udev/99-asusius.rules");
    assert!(rules.contains("TEST==\"brightness\""));
    assert!(rules.contains("kbd_rgb_mode"));
    assert!(rules.contains("kbd_rgb_state"));
    assert!(rules.contains("platform_profile"));
    assert!(rules.contains("charge_control_end_threshold"));

    // Explicit USB HID Aura allow-list: must exclude 19b6, restrict to vendor interface protocol 00,
    // and never grant `input` group on hidraw.
    assert!(rules.contains("ATTRS{bInterfaceClass}==\"03\""));
    assert!(rules.contains("ATTRS{bInterfaceProtocol}==\"00\""));
    assert!(rules.contains("ENV{ASUSIUS_HIDRAW_VENDOR_IFACE}=\"1\""));
    assert!(rules.contains("ENV{ASUSIUS_HIDRAW_VENDOR_IFACE}==\"1\""));
    assert!(rules.contains("SUBSYSTEM==\"hidraw\", SUBSYSTEMS==\"usb\""));
    assert!(rules.contains("ATTRS{idVendor}==\"0b05\""));
    assert!(rules.contains("ATTRS{idProduct}==\"1854|1866|1869|18c6|1970|1a30|1a9a|1abe|1b4c\""));
    assert!(rules.contains("GROUP=\"asusius\", MODE=\"0660\""));
    assert!(
        !rules.to_ascii_lowercase().contains("19b6"),
        "I2C LampArray PID 19b6 must not be granted hidraw write access"
    );
    for rule_block in rules.split("\n\n") {
        if rule_block.contains("SUBSYSTEM==\"hidraw\"") {
            assert!(
                !rule_block.contains("input"),
                "hidraw rule must not grant input group access"
            );
            if rule_block.contains("GROUP=") || rule_block.contains("MODE=") {
                assert!(
                    rule_block.contains("ATTRS{idProduct}=="),
                    "hidraw rule must match an explicit PID allow-list"
                );
                assert!(
                    rule_block.contains("ENV{ASUSIUS_HIDRAW_VENDOR_IFACE}==\"1\""),
                    "hidraw rule must require vendor interface protocol 00 ENV guard"
                );
            }
        }
    }

    for forbidden in ["0666", "666", "0777", "777", "a+w", "o+w"] {
        assert!(
            !rules.contains(forbidden),
            "forbidden world-writable token {forbidden:?} in 99-asusius.rules"
        );
    }
    for manifest in [
        "packaging/deb/build-deb.sh",
        "packaging/rpm/asusius.spec",
        "packaging/arch/PKGBUILD",
        "flake.nix",
        "install.sh",
    ] {
        assert!(
            read_repo(manifest).contains("99-asusius.rules"),
            "{manifest} does not install/reference 99-asusius.rules"
        );
    }
}

#[test]
fn sysusers_group_and_helper_permissions_parity_across_distros() {
    let sysusers = read_repo("packaging/sysusers/asusius.conf");
    assert!(
        sysusers.lines().any(|l| l.trim() == "g asusius -"),
        "packaging/sysusers/asusius.conf must declare `g asusius -`"
    );

    for manifest in [
        "packaging/deb/build-deb.sh",
        "packaging/rpm/asusius.spec",
        "packaging/arch/PKGBUILD",
        "flake.nix",
        "install.sh",
    ] {
        let text = read_repo(manifest);
        assert!(
            text.contains("asusius.conf"),
            "{manifest} does not install/reference asusius.conf"
        );
        assert!(
            text.contains("0755") && text.contains("asusius-helper"),
            "{manifest} must install asusius-helper with 0755 permissions"
        );
    }

    let postinst = read_repo("packaging/deb/postinst");
    assert!(postinst.contains("getent group asusius"));
    assert!(postinst.contains("systemd-sysusers"));
    assert!(postinst.contains("groupadd --system asusius"));
    for subsys in ["leds", "hidraw", "platform-profile", "power_supply"] {
        assert!(
            postinst.contains(&format!("--subsystem-match={subsys}")),
            "deb postinst missing udevadm trigger for {subsys}"
        );
    }

    let spec = read_repo("packaging/rpm/asusius.spec");
    for required in [
        "BuildRequires:  systemd-rpm-macros",
        "BuildRequires:  desktop-file-utils",
        "BuildRequires:  appstream",
        "Requires(pre):  shadow-utils",
        "ASUSIUS_HELPER_BIN=%{_libexecdir}/asusius-helper",
        "%{_sysusersdir}/asusius.conf",
        "%attr(0755,root,root) %{_libexecdir}/asusius-helper",
        "%check",
        "desktop-file-validate",
        "appstreamcli validate --no-net",
        "%pre",
        "getent group asusius",
        "groupadd -r asusius",
        "%post",
        "%systemd_user_post asusiusd.service",
        "%preun",
        "%systemd_user_preun asusiusd.service",
    ] {
        assert!(spec.contains(required), "asusius.spec missing {required:?}");
    }
    for subsys in ["leds", "hidraw", "platform-profile", "power_supply"] {
        assert!(
            spec.contains(&format!("--subsystem-match={subsys}")),
            "asusius.spec missing udevadm trigger for {subsys}"
        );
    }

    let deb_ctrl = read_repo("packaging/deb/control");
    assert!(deb_ctrl.contains("pkexec | policykit-1"));
    for sugg in [
        "asusctl",
        "cardwire",
        "power-profiles-daemon",
        "fwupd",
        "flatpak",
    ] {
        assert!(
            deb_ctrl.contains(sugg),
            "deb/control missing Suggests {sugg}"
        );
    }
    assert!(
        !deb_ctrl.contains("supergfxctl"),
        "abandoned supergfxctl must not appear in deb/control"
    );

    let arch_install = read_repo("packaging/arch/asusius.install");
    assert!(
        !arch_install.contains("groupadd") && !arch_install.contains("useradd"),
        "arch asusius.install should delegate group creation to ALPM sysusers.d hook"
    );
    assert!(arch_install.contains("usermod -aG asusius"));
    assert!(arch_install.contains("/usr/lib/sysusers.d/asusius.conf"));

    let policy_path = repo_root().join("packaging/polkit/io.github.hamzagouda.asusius.policy");
    let xml_check = Command::new("python3")
        .arg("-c")
        .arg(
            "import sys, xml.etree.ElementTree as ET; \
             root = ET.parse(sys.argv[1]).getroot(); \
             ann = root.find('.//annotate[@key=\"org.freedesktop.policykit.exec.path\"]'); \
             assert ann is not None and ann.text == '/usr/libexec/asusius-helper', ann; \
             assert root.findtext('.//allow_any') == 'auth_admin'; \
             assert root.findtext('.//allow_inactive') == 'auth_admin'; \
             assert root.findtext('.//allow_active') == 'auth_admin_keep'",
        )
        .arg(&policy_path)
        .output()
        .expect("python3 polkit XML check");
    assert!(
        xml_check.status.success(),
        "polkit policy XML invalid: {}",
        String::from_utf8_lossy(&xml_check.stderr)
    );
}

#[test]
fn arch_pkgbuild_and_srcinfo_are_in_lockstep() {
    let root = repo_root();
    let py = r#"
import re, sys
from pathlib import Path

pkgbuild = Path(sys.argv[1]).read_text(encoding="utf-8")
srcinfo = Path(sys.argv[2]).read_text(encoding="utf-8")

def parse_pkgbuild_scalar(name):
    m = re.search(rf"^{name}=(.*)$", pkgbuild, re.M)
    assert m, f"missing {name} in PKGBUILD"
    return m.group(1).strip().strip("'\"")

def parse_pkgbuild_array(name):
    m = re.search(rf"^{name}=\((.*?)\)", pkgbuild, re.M | re.S)
    assert m, f"missing {name} array in PKGBUILD"
    body = m.group(1)
    return re.findall(r"'([^']*)'|\"([^\"]*)\"", body)

def flatten(pairs):
    return [a or b for a, b in pairs]

def parse_srcinfo():
    out = {}
    for line in srcinfo.splitlines():
        s = line.strip()
        if not s or "=" not in s:
            continue
        k, v = s.split("=", 1)
        out.setdefault(k.strip(), []).append(v.strip())
    return out

si = parse_srcinfo()
pkgver = parse_pkgbuild_scalar("pkgver")
pkgrel = parse_pkgbuild_scalar("pkgrel")
pkgname = parse_pkgbuild_scalar("pkgname")
url = parse_pkgbuild_scalar("url")
install = parse_pkgbuild_scalar("install").replace("$pkgname", pkgname)

assert si["pkgver"] == [pkgver], (si.get("pkgver"), pkgver)
assert si["pkgrel"] == [pkgrel], (si.get("pkgrel"), pkgrel)
assert si["url"] == [url], (si.get("url"), url)
assert si["install"] == [install], (si.get("install"), install)
assert si["arch"] == flatten(parse_pkgbuild_array("arch")), "arch mismatch"
assert si["license"] == flatten(parse_pkgbuild_array("license")), "license mismatch"
assert si["makedepends"] == flatten(parse_pkgbuild_array("makedepends")), "makedepends mismatch"
assert si["depends"] == flatten(parse_pkgbuild_array("depends")), "depends mismatch"
assert si["optdepends"] == flatten(parse_pkgbuild_array("optdepends")), "optdepends mismatch"
assert si["options"] == flatten(parse_pkgbuild_array("options")), "options mismatch"
assert si["sha256sums"] == flatten(parse_pkgbuild_array("sha256sums")), "sha256sums mismatch"

expanded_sources = [
    s.replace("$url", url).replace("$pkgver", pkgver).replace("$pkgname", pkgname)
    for s in flatten(parse_pkgbuild_array("source"))
]
assert si["source"] == expanded_sources, (si.get("source"), expanded_sources)
"#;
    let out = Command::new("python3")
        .arg("-c")
        .arg(py)
        .arg(root.join("packaging/arch/PKGBUILD"))
        .arg(root.join("packaging/arch/.SRCINFO"))
        .output()
        .expect("python3 PKGBUILD/.SRCINFO check");
    assert!(
        out.status.success(),
        "PKGBUILD/.SRCINFO mismatch: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn flatpak_manifest_is_valid_yaml_with_correct_dbus_bus_scopes() {
    let manifest = repo_root().join("packaging/flatpak/io.github.hamzagouda.Asusius.yml");
    let py = r#"
import sys, yaml
from pathlib import Path

data = yaml.safe_load(Path(sys.argv[1]).read_text(encoding="utf-8"))
assert data["id"] == "io.github.hamzagouda.Asusius"
assert data["command"] == "asusius-gui"
args = set(data["finish-args"])
assert "--system-talk-name=org.supergfxctl.Daemon" not in args, "abandoned supergfxd must not be requested"

system_services = [
    "xyz.ljones.Asusd",
    "org.opengamingcollective.cardwire",
    "org.freedesktop.UPower",
    "org.freedesktop.UPower.PowerProfiles",
    "net.hadess.PowerProfiles",
    "org.freedesktop.PackageKit",
    "org.freedesktop.fwupd",
]
for svc in system_services:
    assert f"--system-talk-name={svc}" in args, f"missing --system-talk-name={svc}"
    assert f"--talk-name={svc}" not in args, f"system service {svc} wrongly on session bus --talk-name"

session_services = [
    "org.freedesktop.Flatpak",
    "org.gnome.Mutter.DisplayConfig",
    "org.gnome.Mutter.IdleMonitor",
    "org.freedesktop.ScreenSaver",
]
for svc in session_services:
    assert f"--talk-name={svc}" in args, f"missing session --talk-name={svc}"

cmds = "\n".join(data["modules"][0]["build-commands"])
for needle in [
    "target/release/asusius-gui",
    "target/release/asusius ",
    "target/release/asusiusd",
    "data/Asusius.desktop",
    "data/Asusius.metainfo.xml",
    "data/quirks/models.json",
    "LICENSE",
]:
    assert needle in cmds, f"flatpak build-commands missing {needle!r}"
"#;
    let out = Command::new("python3")
        .arg("-c")
        .arg(py)
        .arg(&manifest)
        .output()
        .expect("python3 flatpak YAML check");
    assert!(
        out.status.success(),
        "flatpak manifest invalid: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn ego_extension_zip_is_deterministic_and_review_compliant() {
    let root = repo_root();
    let script = root.join("tools/package_ego_extension.py");
    let td1 = tempdir().unwrap();
    let td2 = tempdir().unwrap();

    for out_dir in [td1.path(), td2.path()] {
        let out = Command::new("python3")
            .args([
                script.to_str().unwrap(),
                "--source",
                root.join("extension/asusius-quick@hamza-gouda")
                    .to_str()
                    .unwrap(),
                "--out",
                out_dir.to_str().unwrap(),
                "--check",
            ])
            .output()
            .expect("package_ego_extension.py failed to execute");
        assert!(
            out.status.success(),
            "EGO packager failed: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let z1 = td1
        .path()
        .join("asusius-quick@hamza-gouda.shell-extension.zip");
    let z2 = td2
        .path()
        .join("asusius-quick@hamza-gouda.shell-extension.zip");
    assert_eq!(
        fs::read(&z1).unwrap(),
        fs::read(&z2).unwrap(),
        "EGO extension zip must be byte-for-byte deterministic"
    );

    let py = r#"
import json, sys, zipfile
with zipfile.ZipFile(sys.argv[1], "r") as zf:
    names = sorted(zf.namelist())
    assert "metadata.json" in names
    assert "extension.js" in names
    assert "schemas/org.gnome.shell.extensions.asusius-quick.gschema.xml" in names
    assert "schemas/gschemas.compiled" not in names, "EGO zip must omit gschemas.compiled"
    assert not any(n.startswith(".") or "/." in n or n.startswith("asusius-quick@") for n in names), names
    meta = json.loads(zf.read("metadata.json").decode("utf-8"))
    assert "version" not in meta, "EGO zip metadata.json must omit manual version"
    assert meta["uuid"] == "asusius-quick@hamza-gouda"
    assert len([n for n in names if n.endswith(".js")]) == 11, names
"#;
    let chk = Command::new("python3")
        .arg("-c")
        .arg(py)
        .arg(&z1)
        .output()
        .expect("python3 zip verification");
    assert!(
        chk.status.success(),
        "EGO zip validation failed: {}",
        String::from_utf8_lossy(&chk.stderr)
    );
}
