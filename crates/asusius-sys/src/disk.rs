// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use jwalk::WalkDir;
use serde::{Deserialize, Serialize};

pub const TOP_FILES_PER_DIR: usize = 8;
pub const TOP_HOGS_PER_DIR: usize = 20;
pub const BUCKETS: [&str; 6] = ["code", "docs", "media", "archives", "binaries", "other"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopFile {
    pub name: String,
    pub size: u64,
    #[serde(default)]
    pub apparent_size: u64,
    #[serde(default)]
    pub mtime: u64,
    pub bucket: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopHog {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub apparent_size: u64,
    pub mtime: u64,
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
    #[serde(default)]
    pub mtime: u64,
    pub children: Vec<usize>,
    pub top_files: Vec<TopFile>,
    #[serde(default)]
    pub top_hogs: Vec<TopHog>,
    pub reclaimable_tag: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskScanProgress {
    pub files_scanned: u64,
    pub bytes_scanned: u64,
    pub skipped_count: u64,
    pub mounts_crossed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskScanResult {
    pub root: String,
    pub total_size: u64,
    pub total_apparent_size: u64,
    pub total_files: u64,
    #[serde(default)]
    pub skipped_count: u64,
    #[serde(default)]
    pub mounts_crossed: u64,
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
    if low.contains("/var/lib/snapd") || low.contains("/snap/") || low.ends_with("/snap") {
        return Some("snapd");
    }
    if low.contains("/flatpak") || low.contains("/.var/app") {
        return Some("flatpak");
    }
    if low.contains("/libvirt/images") || low.contains("/gnome-boxes") {
        return Some("vm");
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

fn mtime_secs(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn scan_disk(root: &Path, cancel: Option<&AtomicBool>) -> std::io::Result<DiskScanResult> {
    scan_disk_with_progress(root, cancel, |_| {})
}

/// Streaming parallel `jwalk` disk scanner:
/// - Prunes symlinks and cross-mount directories BEFORE descending into `/proc`/`/sys`/`/mnt`
/// - Streams file stats per directory without holding every file `PathBuf` in memory
/// - Preserves hardlink dedup, sorted descending `children`, and subtree `top_hogs`
pub fn scan_disk_with_progress<F>(
    root: &Path,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> std::io::Result<DiskScanResult>
where
    F: FnMut(DiskScanProgress),
{
    let root_meta = fs::symlink_metadata(root)?;
    let root_dev = root_meta.dev();
    let root_mtime = mtime_secs(&root_meta);

    let skipped_ctr = Arc::new(AtomicU64::new(0));
    let mounts_ctr = Arc::new(AtomicU64::new(0));

    let mut nodes: Vec<DirNode> = vec![DirNode {
        path: root.to_string_lossy().into_owned(),
        name: root
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.to_string_lossy().into_owned()),
        parent_idx: None,
        size: 0,
        apparent_size: 0,
        file_count: 0,
        mtime: root_mtime,
        children: Vec::new(),
        top_files: Vec::new(),
        top_hogs: Vec::new(),
        reclaimable_tag: reclaimable_tag(&root.to_string_lossy()).map(ToString::to_string),
    }];
    let mut dir_idx: HashMap<PathBuf, usize> = HashMap::new();
    dir_idx.insert(root.to_path_buf(), 0);

    let mut seen_inodes: HashSet<(u64, u64)> = HashSet::new();
    let mut buckets: BTreeMap<String, u64> = BUCKETS.iter().map(|&b| (b.to_string(), 0)).collect();
    let mut cancelled = false;
    let mut files_scanned = 0u64;
    let mut bytes_scanned = 0u64;

    let skipped_ref = Arc::clone(&skipped_ctr);
    let mounts_ref = Arc::clone(&mounts_ctr);

    for entry_res in WalkDir::new(root)
        .skip_hidden(false)
        .follow_links(false)
        .sort(true)
        .process_read_dir(move |_depth, _path, _state, children| {
            children.retain(|res| match res {
                Ok(entry) => {
                    let ft = entry.file_type();
                    if ft.is_symlink() {
                        return false;
                    }
                    if ft.is_dir() {
                        match fs::symlink_metadata(entry.path()) {
                            Ok(m) if m.dev() == root_dev => true,
                            Ok(_) => {
                                mounts_ref.fetch_add(1, Ordering::Relaxed);
                                false
                            }
                            Err(_) => {
                                skipped_ref.fetch_add(1, Ordering::Relaxed);
                                false
                            }
                        }
                    } else {
                        true
                    }
                }
                Err(_) => {
                    skipped_ref.fetch_add(1, Ordering::Relaxed);
                    false
                }
            });
        })
    {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            cancelled = true;
            break;
        }
        let Ok(entry) = entry_res else {
            skipped_ctr.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let path = entry.path();
        if path == root {
            continue;
        }
        if entry.file_type().is_dir() {
            if dir_idx.contains_key(&path) {
                continue;
            }
            let mtime = fs::symlink_metadata(&path)
                .map(|m| mtime_secs(&m))
                .unwrap_or(0);
            let parent_idx = path.parent().and_then(|p| dir_idx.get(p).copied());
            let idx = nodes.len();
            let path_str = path.to_string_lossy().into_owned();
            let name = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| path_str.clone());
            dir_idx.insert(path, idx);
            nodes.push(DirNode {
                reclaimable_tag: reclaimable_tag(&path_str).map(ToString::to_string),
                path: path_str,
                name,
                parent_idx,
                size: 0,
                apparent_size: 0,
                file_count: 0,
                mtime,
                children: Vec::new(),
                top_files: Vec::new(),
                top_hogs: Vec::new(),
            });
            if let Some(pidx) = parent_idx {
                nodes[pidx].children.push(idx);
            }
        } else if entry.file_type().is_file() {
            let Ok(meta) = fs::symlink_metadata(&path) else {
                skipped_ctr.fetch_add(1, Ordering::Relaxed);
                continue;
            };
            if meta.dev() != root_dev {
                mounts_ctr.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            if meta.nlink() > 1 && !seen_inodes.insert((meta.dev(), meta.ino())) {
                continue;
            }
            let Some(parent) = path.parent() else {
                continue;
            };
            let Some(&idx) = dir_idx.get(parent) else {
                continue;
            };
            let alloc_bytes = meta.blocks().saturating_mul(512);
            let apparent_bytes = meta.len();
            let mtime = mtime_secs(&meta);
            let name = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let b = bucket_for_name(&name);
            *buckets.entry(b.to_string()).or_default() += alloc_bytes;

            files_scanned = files_scanned.saturating_add(1);
            bytes_scanned = bytes_scanned.saturating_add(alloc_bytes);

            let node = &mut nodes[idx];
            node.size = node.size.saturating_add(alloc_bytes);
            node.apparent_size = node.apparent_size.saturating_add(apparent_bytes);
            node.file_count = node.file_count.saturating_add(1);
            if mtime > node.mtime {
                node.mtime = mtime;
            }
            node.top_files.push(TopFile {
                name: name.clone(),
                size: alloc_bytes,
                apparent_size: apparent_bytes,
                mtime,
                bucket: b.to_string(),
            });
            if node.top_files.len() > TOP_FILES_PER_DIR * 4 {
                node.top_files
                    .sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
                node.top_files.truncate(TOP_FILES_PER_DIR);
            }
            let full_path = path.to_string_lossy().into_owned();
            node.top_hogs.push(TopHog {
                path: full_path,
                name,
                size: alloc_bytes,
                apparent_size: apparent_bytes,
                mtime,
                bucket: b.to_string(),
            });
            if node.top_hogs.len() > TOP_HOGS_PER_DIR * 3 {
                node.top_hogs
                    .sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
                node.top_hogs.truncate(TOP_HOGS_PER_DIR);
            }

            if files_scanned.is_multiple_of(512) {
                on_progress(DiskScanProgress {
                    files_scanned,
                    bytes_scanned,
                    skipped_count: skipped_ctr.load(Ordering::Relaxed),
                    mounts_crossed: mounts_ctr.load(Ordering::Relaxed),
                });
            }
        }
    }

    for node in &mut nodes {
        node.top_files
            .sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
        node.top_files.truncate(TOP_FILES_PER_DIR);
        node.top_hogs
            .sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
        node.top_hogs.truncate(TOP_HOGS_PER_DIR);
    }

    // Bottom-up roll-up (parent_idx < idx holds because WalkDir visits parents before children).
    for idx in (1..nodes.len()).rev() {
        if let Some(pidx) = nodes[idx].parent_idx {
            let (csz, casz, cfc, cmtime) = (
                nodes[idx].size,
                nodes[idx].apparent_size,
                nodes[idx].file_count,
                nodes[idx].mtime,
            );
            let child_hogs = nodes[idx].top_hogs.clone();
            nodes[pidx].size = nodes[pidx].size.saturating_add(csz);
            nodes[pidx].apparent_size = nodes[pidx].apparent_size.saturating_add(casz);
            nodes[pidx].file_count = nodes[pidx].file_count.saturating_add(cfc);
            if cmtime > nodes[pidx].mtime {
                nodes[pidx].mtime = cmtime;
            }
            if !child_hogs.is_empty() {
                nodes[pidx].top_hogs.extend(child_hogs);
                nodes[pidx]
                    .top_hogs
                    .sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
                nodes[pidx].top_hogs.truncate(TOP_HOGS_PER_DIR);
            }
        }
    }

    // Sort every node's children descending by size so UI slices never drop largest folders.
    let sizes: Vec<u64> = nodes.iter().map(|n| n.size).collect();
    let names: Vec<String> = nodes.iter().map(|n| n.name.clone()).collect();
    for node in &mut nodes {
        node.children.sort_by(|&a, &b| {
            sizes[b]
                .cmp(&sizes[a])
                .then_with(|| names[a].cmp(&names[b]))
        });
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
        skipped_count: skipped_ctr.load(Ordering::Relaxed),
        mounts_crossed: mounts_ctr.load(Ordering::Relaxed),
        cancelled,
        nodes,
        buckets,
    })
}
