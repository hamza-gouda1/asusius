// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use jwalk::WalkDir;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

pub const TOP_FILES_PER_DIR: usize = 8;
pub const BUCKETS: [&str; 6] = ["code", "docs", "media", "archives", "binaries", "other"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopFile {
    pub name: String,
    pub size: u64,
    pub bucket: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirNode {
    pub path: String,
    pub name: String,
    pub parent_idx: Option<usize>,
    pub size: u64,
    pub apparent_size: u64,
    pub file_count: u64,
    pub children: Vec<usize>,
    pub top_files: Vec<TopFile>,
    pub reclaimable_tag: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskScanResult {
    pub root: String,
    pub total_size: u64,
    pub total_apparent_size: u64,
    pub total_files: u64,
    pub cancelled: bool,
    pub nodes: Vec<DirNode>,
    pub buckets: BTreeMap<String, u64>,
}

pub fn bucket_for_name(file_name: &str) -> &'static str {
    let Some((_, ext)) = file_name.rsplit_once('.') else {
        return "other";
    };
    match ext.to_ascii_lowercase().as_str() {
        "py" | "pyw" | "pyi" | "ipynb" | "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" | "c"
        | "h" | "cpp" | "cxx" | "cc" | "hh" | "hpp" | "hxx" | "rs" | "go" | "java" | "kt"
        | "kts" | "scala" | "swift" | "m" | "mm" | "rb" | "php" | "pl" | "pm" | "lua" | "r"
        | "jl" | "sql" | "ps1" | "psm1" | "sh" | "bash" | "zsh" | "fish" | "ksh" | "bat"
        | "cmd" | "vbs" | "asm" | "s" | "vue" | "svelte" | "astro" | "dart" | "groovy"
        | "gradle" | "cmake" | "mk" | "html" | "htm" | "css" | "scss" | "sass" | "less"
        | "styl" | "json" | "jsonc" | "yaml" | "yml" | "toml" | "ini" | "cfg" | "conf" | "xml"
        | "xsl" | "xslt" | "dtd" | "proto" | "graphql" | "gql" | "vim" | "el" | "clj" | "cljs"
        | "ex" | "exs" | "erl" | "hs" | "ml" | "fs" | "fsx" | "vb" | "pas" | "dpr" | "ada"
        | "f" | "for" | "f90" | "f95" | "f03" | "cob" | "cbl" | "patch" | "diff" => "code",
        "txt" | "text" | "md" | "markdown" | "rst" | "adoc" | "asciidoc" | "org" | "tex"
        | "latex" | "pdf" | "doc" | "docx" | "docm" | "dot" | "dotx" | "odt" | "rtf" | "epub"
        | "mobi" | "azw" | "azw3" | "fb2" | "djvu" | "chm" | "pages" | "ppt" | "pptx" | "pptm"
        | "odp" | "key" | "xls" | "xlsx" | "xlsm" | "ods" | "csv" | "tsv" | "psv" | "numbers"
        | "log" | "srt" | "vtt" | "sub" | "nfo" | "man" | "info" => "docs",
        "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "gif" | "webp" | "bmp" | "dib" | "tif"
        | "tiff" | "heic" | "heif" | "avif" | "svg" | "svgz" | "ico" | "icns" | "psd" | "ai"
        | "eps" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng" | "orf" | "rw2" | "mp3"
        | "flac" | "ogg" | "oga" | "opus" | "wav" | "wave" | "wma" | "aac" | "m4a" | "m4b"
        | "m4r" | "aif" | "aiff" | "ape" | "mid" | "midi" | "mod" | "xm" | "it" | "s3m" | "mp4"
        | "m4v" | "mkv" | "webm" | "avi" | "mov" | "wmv" | "flv" | "f4v" | "mpg" | "mpeg"
        | "mpe" | "m2v" | "3gp" | "3g2" | "ogv" | "mxf" | "vob" | "rm" | "rmvb" | "asf"
        | "divx" | "m2ts" | "mts" | "m3u" | "m3u8" => "media",
        "zip" | "zipx" | "rar" | "7z" | "tar" | "tgz" | "tbz" | "tbz2" | "txz" | "tzst" | "gz"
        | "bz2" | "bz" | "xz" | "lz" | "lzma" | "lz4" | "zst" | "br" | "arj" | "cab" | "lzh"
        | "lha" | "zoo" | "cpio" | "iso" | "dmg" | "img" | "vhd" | "vhdx" | "vmdk" | "vdi"
        | "qcow" | "qcow2" | "wim" | "esd" | "squashfs" | "snap" | "xar" | "zpaq" | "crx"
        | "xpi" => "archives",
        "exe" | "dll" | "com" | "sys" | "ocx" | "cpl" | "msi" | "msp" | "mst" | "app"
        | "appimage" | "appx" | "appxbundle" | "deb" | "rpm" | "pkg" | "apk" | "ipa" | "jar"
        | "war" | "ear" | "class" | "pyc" | "pyo" | "pyd" | "so" | "o" | "obj" | "a" | "lib"
        | "dylib" | "bin" | "elf" | "ko" | "node" | "wasm" | "swf" | "dex" | "odex" | "ttf"
        | "otf" | "woff" | "woff2" | "eot" | "rom" | "nes" | "smc" => "binaries",
        _ => "other",
    }
}

pub fn reclaimable_tag(path_str: &str) -> Option<&'static str> {
    let low = path_str.to_ascii_lowercase();
    if low.contains("/var/lib/docker") {
        return Some("docker");
    }
    if low.contains("/containers/storage") {
        return Some("podman");
    }
    if low.contains("/var/lib/snapd") {
        return Some("snapd");
    }
    if low.contains("/flatpak") {
        return Some("flatpak");
    }
    if low.ends_with("/downloads") || low.contains("/downloads/") {
        return Some("downloads");
    }
    let name = low.rsplit('/').next().unwrap_or("");
    if matches!(name, "node_modules") {
        return Some("node_modules");
    }
    if matches!(
        name,
        "__pycache__"
            | ".gradle"
            | ".mypy_cache"
            | ".pytest_cache"
            | ".tox"
            | ".next"
            | ".nuxt"
            | ".turbo"
            | ".parcel-cache"
            | ".nox"
            | ".hypothesis"
            | "target"
    ) {
        return Some("build");
    }
    if matches!(name, ".cache" | "cache") {
        return Some("cache");
    }
    None
}

struct RawFileRecord {
    parent_dir: PathBuf,
    name: String,
    dev: u64,
    ino: u64,
    nlink: u64,
    alloc_bytes: u64,
    apparent_bytes: u64,
}

/// Parallel `jwalk` + `rayon` disk scanner preserving mount-boundary, hardlink dedup, and top-8 invariants.
pub fn scan_disk(root: &Path, cancel: Option<&AtomicBool>) -> std::io::Result<DiskScanResult> {
    let root_meta = fs::symlink_metadata(root)?;
    let root_dev = root_meta.dev();

    let mut dirs: Vec<PathBuf> = vec![root.to_path_buf()];
    let mut raw_files: Vec<PathBuf> = Vec::new();
    let mut cancelled = false;

    for entry_res in WalkDir::new(root)
        .skip_hidden(false)
        .follow_links(false)
        .sort(true)
        .process_read_dir(move |_depth, _path, _state, children| {
            children.retain(|res| match res {
                Ok(entry) => {
                    if entry.file_type().is_symlink() {
                        return false;
                    }
                    true
                }
                Err(_) => false,
            });
        })
    {
        if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
            cancelled = true;
            break;
        }
        let Ok(entry) = entry_res else { continue };
        let path = entry.path();
        if path == root {
            continue;
        }
        if entry.file_type().is_dir() {
            if let Ok(m) = fs::symlink_metadata(&path) {
                if m.dev() == root_dev {
                    dirs.push(path);
                }
            }
        } else if entry.file_type().is_file() {
            raw_files.push(path);
        }
    }

    let file_records: Vec<RawFileRecord> = raw_files
        .into_par_iter()
        .filter_map(|p| {
            let meta = fs::symlink_metadata(&p).ok()?;
            if meta.dev() != root_dev {
                return None;
            }
            let parent_dir = p.parent()?.to_path_buf();
            let name = p.file_name()?.to_string_lossy().into_owned();
            Some(RawFileRecord {
                parent_dir,
                name,
                dev: meta.dev(),
                ino: meta.ino(),
                nlink: meta.nlink(),
                alloc_bytes: meta.blocks().saturating_mul(512),
                apparent_bytes: meta.len(),
            })
        })
        .collect();

    dirs.sort();
    dirs.dedup();
    let mut dir_idx: HashMap<PathBuf, usize> = HashMap::with_capacity(dirs.len());
    let mut nodes: Vec<DirNode> = Vec::with_capacity(dirs.len());
    for (idx, d) in dirs.iter().enumerate() {
        dir_idx.insert(d.clone(), idx);
        let parent_idx = if idx == 0 {
            None
        } else {
            d.parent().and_then(|p| dir_idx.get(p).copied())
        };
        let path_str = d.to_string_lossy().into_owned();
        let name = d
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path_str.clone());
        nodes.push(DirNode {
            reclaimable_tag: reclaimable_tag(&path_str).map(ToString::to_string),
            path: path_str,
            name,
            parent_idx,
            size: 0,
            apparent_size: 0,
            file_count: 0,
            children: Vec::new(),
            top_files: Vec::new(),
        });
    }
    for idx in 1..nodes.len() {
        if let Some(pidx) = nodes[idx].parent_idx {
            nodes[pidx].children.push(idx);
        }
    }

    let mut seen_inodes: HashSet<(u64, u64)> = HashSet::new();
    let mut buckets: BTreeMap<String, u64> = BUCKETS.iter().map(|&b| (b.to_string(), 0)).collect();

    for rec in file_records {
        let Some(&idx) = dir_idx.get(&rec.parent_dir) else {
            continue;
        };
        if rec.nlink > 1 && !seen_inodes.insert((rec.dev, rec.ino)) {
            continue;
        }
        let b = bucket_for_name(&rec.name);
        *buckets.entry(b.to_string()).or_default() += rec.alloc_bytes;
        let node = &mut nodes[idx];
        node.size = node.size.saturating_add(rec.alloc_bytes);
        node.apparent_size = node.apparent_size.saturating_add(rec.apparent_bytes);
        node.file_count = node.file_count.saturating_add(1);
        node.top_files.push(TopFile {
            name: rec.name,
            size: rec.alloc_bytes,
            bucket: b.to_string(),
        });
    }

    for node in &mut nodes {
        node.top_files
            .sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
        if node.top_files.len() > TOP_FILES_PER_DIR {
            node.top_files.truncate(TOP_FILES_PER_DIR);
        }
    }

    // Bottom-up roll-up (because dirs are sorted, parent_idx < child_idx holds).
    for idx in (1..nodes.len()).rev() {
        if let Some(pidx) = nodes[idx].parent_idx {
            let (csz, casz, cfc) = (
                nodes[idx].size,
                nodes[idx].apparent_size,
                nodes[idx].file_count,
            );
            nodes[pidx].size = nodes[pidx].size.saturating_add(csz);
            nodes[pidx].apparent_size = nodes[pidx].apparent_size.saturating_add(casz);
            nodes[pidx].file_count = nodes[pidx].file_count.saturating_add(cfc);
        }
    }

    let (total_size, total_apparent_size, total_files) = nodes
        .first()
        .map(|r| (r.size, r.apparent_size, r.file_count))
        .unwrap_or((0, 0, 0));

    Ok(DiskScanResult {
        root: root.to_string_lossy().into_owned(),
        total_size,
        total_apparent_size,
        total_files,
        cancelled,
        nodes,
        buckets,
    })
}
