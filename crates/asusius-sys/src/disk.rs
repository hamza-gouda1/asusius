// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

pub const TOP_FILES_PER_DIR: usize = 8;
pub const TOP_HOGS_PER_DIR: usize = 20;
pub const MAX_RETAINED_HOGS: usize = 16_384;
pub const BUCKETS: [&str; 6] = ["code", "docs", "media", "archives", "binaries", "other"];
const RECLAIMABLE_TAGS: [&str; 9] = [
    "docker",
    "podman",
    "snapd",
    "flatpak",
    "vm",
    "downloads",
    "node_modules",
    "build",
    "cache",
];
const NO_PARENT: u32 = u32::MAX;
const NO_TAG: u8 = u8::MAX;
const BUCKET_OTHER: u8 = 5;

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
pub struct CompactHog {
    pub dir_idx: u32,
    name_start: u32,
    name_len: u16,
    bucket_id: u8,
    pub size: u64,
    pub apparent_size: u64,
    pub mtime: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirNode {
    pub size: u64,
    pub apparent_size: u64,
    pub file_count: u64,
    #[serde(default)]
    pub mtime: u64,
    parent_idx_raw: u32,
    name_start: u32,
    children_start: u32,
    children_len: u32,
    subtree_end: u32,
    name_len: u16,
    reclaimable_id: u8,
}

impl DirNode {
    pub fn parent_idx(&self) -> Option<usize> {
        (self.parent_idx_raw != NO_PARENT).then_some(self.parent_idx_raw as usize)
    }

    pub fn reclaimable_tag(&self) -> Option<&'static str> {
        RECLAIMABLE_TAGS.get(self.reclaimable_id as usize).copied()
    }

    pub fn child_count(&self) -> usize {
        self.children_len as usize
    }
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
    #[serde(default)]
    children_pool: Vec<u32>,
    #[serde(default)]
    name_arena: String,
    #[serde(default)]
    hogs: Vec<CompactHog>,
    #[serde(default)]
    hog_names: String,
    pub buckets: BTreeMap<String, u64>,
}

impl DiskScanResult {
    pub fn node_name(&self, idx: usize) -> &str {
        let Some(node) = self.nodes.get(idx) else {
            return "";
        };
        let start = node.name_start as usize;
        let end = start.saturating_add(node.name_len as usize);
        self.name_arena.get(start..end).unwrap_or("")
    }

    pub fn node_path(&self, idx: usize) -> String {
        if idx == 0 || idx >= self.nodes.len() {
            return self.root.clone();
        }
        let mut parts: Vec<&str> = Vec::new();
        let mut cur = idx;
        while cur != 0 {
            let Some(node) = self.nodes.get(cur) else {
                break;
            };
            parts.push(self.node_name(cur));
            let Some(pidx) = node.parent_idx() else {
                break;
            };
            cur = pidx;
        }
        let base = self.root.trim_end_matches('/');
        let mut out =
            String::with_capacity(base.len() + parts.iter().map(|s| s.len() + 1).sum::<usize>());
        out.push_str(base);
        for part in parts.into_iter().rev() {
            if !part.is_empty() {
                out.push('/');
                out.push_str(part);
            }
        }
        if out.is_empty() {
            "/".into()
        } else {
            out
        }
    }

    pub fn node_children(&self, idx: usize) -> &[u32] {
        let Some(node) = self.nodes.get(idx) else {
            return &[];
        };
        let start = node.children_start as usize;
        let end = start.saturating_add(node.children_len as usize);
        self.children_pool.get(start..end).unwrap_or(&[])
    }

    pub fn node_reclaimable_tag(&self, idx: usize) -> Option<&'static str> {
        self.nodes.get(idx).and_then(DirNode::reclaimable_tag)
    }

    pub fn retained_hog_count(&self) -> usize {
        self.hogs.len()
    }

    fn hog_name(&self, hog: &CompactHog) -> &str {
        let start = hog.name_start as usize;
        let end = start.saturating_add(hog.name_len as usize);
        self.hog_names.get(start..end).unwrap_or("")
    }

    pub fn top_hogs_for(&self, view_idx: usize, apparent: bool, limit: usize) -> Vec<TopHog> {
        if limit == 0 {
            return Vec::new();
        }
        let Some(node) = self.nodes.get(view_idx) else {
            return Vec::new();
        };
        let start = view_idx as u32;
        let end = node.subtree_end;
        let mut matches: Vec<&CompactHog> = self
            .hogs
            .iter()
            .filter(|h| h.dir_idx >= start && h.dir_idx < end)
            .collect();
        matches.sort_unstable_by(|a, b| {
            let sa = if apparent { a.apparent_size } else { a.size };
            let sb = if apparent { b.apparent_size } else { b.size };
            sb.cmp(&sa)
                .then_with(|| a.dir_idx.cmp(&b.dir_idx))
                .then_with(|| self.hog_name(a).cmp(self.hog_name(b)))
        });
        matches.truncate(limit);
        matches
            .into_iter()
            .map(|h| {
                let name = self.hog_name(h).to_string();
                let dir_path = self.node_path(h.dir_idx as usize);
                let mut path = String::with_capacity(dir_path.len() + 1 + name.len());
                path.push_str(dir_path.trim_end_matches('/'));
                path.push('/');
                path.push_str(&name);
                let bucket = BUCKETS
                    .get(h.bucket_id as usize)
                    .copied()
                    .unwrap_or("other")
                    .to_string();
                TopHog {
                    path,
                    name,
                    size: h.size,
                    apparent_size: h.apparent_size,
                    mtime: h.mtime,
                    bucket,
                }
            })
            .collect()
    }

    pub fn top_files_for(&self, dir_idx: usize, limit: usize) -> Vec<TopFile> {
        if limit == 0 || dir_idx >= self.nodes.len() {
            return Vec::new();
        }
        let target = dir_idx as u32;
        let mut matches: Vec<&CompactHog> =
            self.hogs.iter().filter(|h| h.dir_idx == target).collect();
        matches.sort_unstable_by(|a, b| {
            b.size
                .cmp(&a.size)
                .then_with(|| self.hog_name(a).cmp(self.hog_name(b)))
        });
        matches.truncate(limit);
        matches
            .into_iter()
            .map(|h| TopFile {
                name: self.hog_name(h).to_string(),
                size: h.size,
                apparent_size: h.apparent_size,
                mtime: h.mtime,
                bucket: BUCKETS
                    .get(h.bucket_id as usize)
                    .copied()
                    .unwrap_or("other")
                    .to_string(),
            })
            .collect()
    }
}

fn bucket_id_for_name(file_name: &str) -> u8 {
    let Some((_, ext)) = file_name.rsplit_once('.') else {
        return BUCKET_OTHER;
    };
    let bytes = ext.as_bytes();
    if bytes.is_empty() || bytes.len() > 12 {
        return BUCKET_OTHER;
    }
    let mut buf = [0u8; 16];
    for (dst, &src) in buf.iter_mut().zip(bytes.iter()) {
        *dst = src.to_ascii_lowercase();
    }
    match &buf[..bytes.len()] {
        b"py" | b"pyw" | b"pyi" | b"ipynb" | b"js" | b"mjs" | b"cjs" | b"ts" | b"tsx" | b"jsx"
        | b"c" | b"h" | b"cpp" | b"cxx" | b"cc" | b"hh" | b"hpp" | b"hxx" | b"rs" | b"go"
        | b"java" | b"kt" | b"kts" | b"scala" | b"swift" | b"m" | b"mm" | b"rb" | b"php"
        | b"pl" | b"pm" | b"lua" | b"r" | b"jl" | b"sql" | b"ps1" | b"psm1" | b"sh" | b"bash"
        | b"zsh" | b"fish" | b"ksh" | b"bat" | b"cmd" | b"vbs" | b"asm" | b"s" | b"vue"
        | b"svelte" | b"astro" | b"dart" | b"groovy" | b"gradle" | b"cmake" | b"mk" | b"html"
        | b"htm" | b"css" | b"scss" | b"sass" | b"less" | b"styl" | b"json" | b"jsonc"
        | b"yaml" | b"yml" | b"toml" | b"ini" | b"cfg" | b"conf" | b"xml" | b"xsl" | b"xslt"
        | b"dtd" | b"proto" | b"graphql" | b"gql" | b"vim" | b"el" | b"clj" | b"cljs" | b"ex"
        | b"exs" | b"erl" | b"hs" | b"ml" | b"fs" | b"fsx" | b"vb" | b"pas" | b"dpr" | b"ada"
        | b"f" | b"for" | b"f90" | b"f95" | b"f03" | b"cob" | b"cbl" | b"patch" | b"diff" => 0,
        b"txt" | b"text" | b"md" | b"markdown" | b"rst" | b"adoc" | b"asciidoc" | b"org"
        | b"tex" | b"latex" | b"pdf" | b"doc" | b"docx" | b"docm" | b"dot" | b"dotx" | b"odt"
        | b"rtf" | b"epub" | b"mobi" | b"azw" | b"azw3" | b"fb2" | b"djvu" | b"chm" | b"pages"
        | b"ppt" | b"pptx" | b"pptm" | b"odp" | b"key" | b"xls" | b"xlsx" | b"xlsm" | b"ods"
        | b"csv" | b"tsv" | b"psv" | b"numbers" | b"log" | b"srt" | b"vtt" | b"sub" | b"nfo"
        | b"man" | b"info" => 1,
        b"jpg" | b"jpeg" | b"jpe" | b"jfif" | b"png" | b"gif" | b"webp" | b"bmp" | b"dib"
        | b"tif" | b"tiff" | b"heic" | b"heif" | b"avif" | b"svg" | b"svgz" | b"ico" | b"icns"
        | b"psd" | b"ai" | b"eps" | b"raw" | b"cr2" | b"cr3" | b"nef" | b"arw" | b"dng"
        | b"orf" | b"rw2" | b"mp3" | b"flac" | b"ogg" | b"oga" | b"opus" | b"wav" | b"wave"
        | b"wma" | b"aac" | b"m4a" | b"m4b" | b"m4r" | b"aif" | b"aiff" | b"ape" | b"mid"
        | b"midi" | b"mod" | b"xm" | b"it" | b"s3m" | b"mp4" | b"m4v" | b"mkv" | b"webm"
        | b"avi" | b"mov" | b"wmv" | b"flv" | b"f4v" | b"mpg" | b"mpeg" | b"mpe" | b"m2v"
        | b"3gp" | b"3g2" | b"ogv" | b"mxf" | b"vob" | b"rm" | b"rmvb" | b"asf" | b"divx"
        | b"m2ts" | b"mts" | b"m3u" | b"m3u8" => 2,
        b"zip" | b"zipx" | b"rar" | b"7z" | b"tar" | b"tgz" | b"tbz" | b"tbz2" | b"txz"
        | b"tzst" | b"gz" | b"bz2" | b"bz" | b"xz" | b"lz" | b"lzma" | b"lz4" | b"zst" | b"br"
        | b"arj" | b"cab" | b"lzh" | b"lha" | b"zoo" | b"cpio" | b"iso" | b"dmg" | b"img"
        | b"vhd" | b"vhdx" | b"vmdk" | b"vdi" | b"qcow" | b"qcow2" | b"wim" | b"esd"
        | b"squashfs" | b"snap" | b"xar" | b"zpaq" | b"crx" | b"xpi" => 3,
        b"exe" | b"dll" | b"com" | b"sys" | b"ocx" | b"cpl" | b"msi" | b"msp" | b"mst" | b"app"
        | b"appimage" | b"appx" | b"appxbundle" | b"deb" | b"rpm" | b"pkg" | b"apk" | b"ipa"
        | b"jar" | b"war" | b"ear" | b"class" | b"pyc" | b"pyo" | b"pyd" | b"so" | b"o"
        | b"obj" | b"a" | b"lib" | b"dylib" | b"bin" | b"elf" | b"ko" | b"node" | b"wasm"
        | b"swf" | b"dex" | b"odex" | b"ttf" | b"otf" | b"woff" | b"woff2" | b"eot" | b"rom"
        | b"nes" | b"smc" => 4,
        _ => BUCKET_OTHER,
    }
}

pub fn bucket_for_name(file_name: &str) -> &'static str {
    BUCKETS[bucket_id_for_name(file_name) as usize]
}

fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let n = needle_lower.len();
    if n == 0 {
        return true;
    }
    if haystack.len() < n {
        return false;
    }
    haystack
        .windows(n)
        .any(|w| w.eq_ignore_ascii_case(needle_lower))
}

fn ends_with_ascii_ci(haystack: &[u8], suffix_lower: &[u8]) -> bool {
    let n = suffix_lower.len();
    haystack.len() >= n && haystack[haystack.len() - n..].eq_ignore_ascii_case(suffix_lower)
}

fn reclaimable_tag_id(path_str: &str) -> u8 {
    let bytes = path_str.as_bytes();
    if contains_ascii_ci(bytes, b"/var/lib/docker") {
        return 0;
    }
    if contains_ascii_ci(bytes, b"/containers/storage") {
        return 1;
    }
    if contains_ascii_ci(bytes, b"/var/lib/snapd")
        || contains_ascii_ci(bytes, b"/snap/")
        || ends_with_ascii_ci(bytes, b"/snap")
    {
        return 2;
    }
    if contains_ascii_ci(bytes, b"/flatpak") || contains_ascii_ci(bytes, b"/.var/app") {
        return 3;
    }
    if contains_ascii_ci(bytes, b"/libvirt/images") || contains_ascii_ci(bytes, b"/gnome-boxes") {
        return 4;
    }
    if ends_with_ascii_ci(bytes, b"/downloads") || contains_ascii_ci(bytes, b"/downloads/") {
        return 5;
    }
    let name = match bytes.iter().rposition(|&b| b == b'/') {
        Some(pos) => &bytes[pos + 1..],
        None => bytes,
    };
    if name.eq_ignore_ascii_case(b"node_modules") {
        return 6;
    }
    if name.eq_ignore_ascii_case(b"__pycache__")
        || name.eq_ignore_ascii_case(b".gradle")
        || name.eq_ignore_ascii_case(b".mypy_cache")
        || name.eq_ignore_ascii_case(b".pytest_cache")
        || name.eq_ignore_ascii_case(b".tox")
        || name.eq_ignore_ascii_case(b".next")
        || name.eq_ignore_ascii_case(b".nuxt")
        || name.eq_ignore_ascii_case(b".turbo")
        || name.eq_ignore_ascii_case(b".parcel-cache")
        || name.eq_ignore_ascii_case(b".nox")
        || name.eq_ignore_ascii_case(b".hypothesis")
        || name.eq_ignore_ascii_case(b"target")
    {
        return 7;
    }
    if name.eq_ignore_ascii_case(b".cache") || name.eq_ignore_ascii_case(b"cache") {
        return 8;
    }
    NO_TAG
}

pub fn reclaimable_tag(path_str: &str) -> Option<&'static str> {
    RECLAIMABLE_TAGS
        .get(reclaimable_tag_id(path_str) as usize)
        .copied()
}

fn mtime_secs(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn push_arena_name(arena: &mut String, name: &str) -> Option<(u32, u16)> {
    let mut clipped = name;
    if clipped.len() > u16::MAX as usize {
        let mut end = u16::MAX as usize;
        while end > 0 && !clipped.is_char_boundary(end) {
            end -= 1;
        }
        clipped = &clipped[..end];
    }
    let start = u32::try_from(arena.len()).ok()?;
    let len = u16::try_from(clipped.len()).ok()?;
    arena.push_str(clipped);
    Some((start, len))
}

struct PendingHog {
    dir_idx: u32,
    name: String,
    bucket_id: u8,
    size: u64,
    apparent_size: u64,
    mtime: u64,
}

impl PendingHog {
    #[inline]
    fn key(&self) -> (u64, u64, u64) {
        (
            self.size.max(self.apparent_size),
            self.apparent_size,
            self.size,
        )
    }
}

fn trim_pending_hogs(pending: &mut Vec<PendingHog>) -> (u64, u64, u64) {
    if pending.len() > MAX_RETAINED_HOGS {
        let mid = MAX_RETAINED_HOGS;
        pending.select_nth_unstable_by(mid, |a, b| {
            b.key()
                .cmp(&a.key())
                .then_with(|| a.dir_idx.cmp(&b.dir_idx))
        });
        pending.truncate(MAX_RETAINED_HOGS);
    }
    pending
        .iter()
        .map(PendingHog::key)
        .min()
        .unwrap_or((0, 0, 0))
}

pub fn scan_disk(root: &Path, cancel: Option<&AtomicBool>) -> std::io::Result<DiskScanResult> {
    scan_disk_with_progress(root, cancel, |_| {})
}

/// Zero-extra-thread, arena-backed iterative DFS disk scanner:
/// - Keeps at most one open directory FD at a time (no Rayon/jwalk worker pools)
/// - Prunes symlinks and cross-mount directories before descending
/// - Deduplicates hardlinks via a temporary `HashSet<u64>` dropped before returning
/// - Stores directory names in one contiguous `String` arena and children in a CSR `Vec<u32>`
/// - Maintains a globally bounded `CompactHog` table for subtree top-hog queries
pub fn scan_disk_with_progress<F>(
    root: &Path,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> std::io::Result<DiskScanResult>
where
    F: FnMut(DiskScanProgress),
{
    let root_meta = fs::metadata(root)?;
    let root_dev = root_meta.dev();
    let root_str = root.to_string_lossy().into_owned();

    let mut nodes: Vec<DirNode> = Vec::new();
    let mut name_arena = String::new();
    let mut stack: Vec<(u32, PathBuf, u64)> =
        vec![(NO_PARENT, root.to_path_buf(), mtime_secs(&root_meta))];
    let mut local_subs: Vec<(u32, PathBuf, u64)> = Vec::new();
    let mut seen_inodes: HashSet<u64> = HashSet::new();
    let mut bucket_totals = [0u64; 6];
    let mut pending_hogs: Vec<PendingHog> = Vec::new();
    let mut min_hog_key = (0u64, 0u64, 0u64);

    let mut skipped_count = 0u64;
    let mut mounts_crossed = 0u64;
    let mut cancelled = false;
    let mut files_scanned = 0u64;
    let mut bytes_scanned = 0u64;

    while let Some((parent_idx_raw, dir_path, dir_mtime)) = stack.pop() {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            cancelled = true;
            break;
        }
        let Ok(my_idx) = u32::try_from(nodes.len()) else {
            skipped_count = skipped_count.saturating_add(1);
            continue;
        };
        let is_root = parent_idx_raw == NO_PARENT;
        let dir_path_lossy = dir_path.to_string_lossy();
        let dir_name = dir_path
            .file_name()
            .map(|s| s.to_string_lossy())
            .unwrap_or_else(|| dir_path_lossy.as_ref().into());
        let (name_start, name_len) = push_arena_name(&mut name_arena, &dir_name).unwrap_or((0, 0));
        let reclaimable_id = reclaimable_tag_id(&dir_path_lossy);

        nodes.push(DirNode {
            size: 0,
            apparent_size: 0,
            file_count: 0,
            mtime: dir_mtime,
            parent_idx_raw,
            name_start,
            children_start: 0,
            children_len: 0,
            subtree_end: my_idx.saturating_add(1),
            name_len,
            reclaimable_id,
        });
        if !is_root {
            nodes[parent_idx_raw as usize].children_len = nodes[parent_idx_raw as usize]
                .children_len
                .saturating_add(1);
        }

        let rd = match fs::read_dir(&dir_path) {
            Ok(r) => r,
            Err(_) => {
                skipped_count = skipped_count.saturating_add(1);
                continue;
            }
        };

        local_subs.clear();
        let mut entry_counter = 0u32;
        for res in rd {
            entry_counter = entry_counter.wrapping_add(1);
            if entry_counter.is_multiple_of(64) && cancel.is_some_and(|c| c.load(Ordering::Relaxed))
            {
                cancelled = true;
                break;
            }
            let Ok(entry) = res else {
                skipped_count = skipped_count.saturating_add(1);
                continue;
            };
            let Ok(ft) = entry.file_type() else {
                skipped_count = skipped_count.saturating_add(1);
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                let meta = match entry.metadata() {
                    Ok(m) => m,
                    Err(_) => {
                        skipped_count = skipped_count.saturating_add(1);
                        continue;
                    }
                };
                if meta.dev() != root_dev {
                    mounts_crossed = mounts_crossed.saturating_add(1);
                    continue;
                }
                local_subs.push((my_idx, entry.path(), mtime_secs(&meta)));
            } else if ft.is_file() {
                let meta = match entry.metadata() {
                    Ok(m) => m,
                    Err(_) => {
                        skipped_count = skipped_count.saturating_add(1);
                        continue;
                    }
                };
                if meta.dev() != root_dev {
                    mounts_crossed = mounts_crossed.saturating_add(1);
                    continue;
                }
                if meta.nlink() > 1 && !seen_inodes.insert(meta.ino()) {
                    continue;
                }
                let alloc_bytes = meta.blocks().saturating_mul(512);
                let apparent_bytes = meta.len();
                let mtime = mtime_secs(&meta);
                let fname_os = entry.file_name();
                let fname_lossy = fname_os.to_string_lossy();
                let b_id = bucket_id_for_name(&fname_lossy);
                bucket_totals[b_id as usize] =
                    bucket_totals[b_id as usize].saturating_add(alloc_bytes);

                files_scanned = files_scanned.saturating_add(1);
                bytes_scanned = bytes_scanned.saturating_add(alloc_bytes);

                let node = &mut nodes[my_idx as usize];
                node.size = node.size.saturating_add(alloc_bytes);
                node.apparent_size = node.apparent_size.saturating_add(apparent_bytes);
                node.file_count = node.file_count.saturating_add(1);
                if mtime > node.mtime {
                    node.mtime = mtime;
                }

                let hog_key = (alloc_bytes.max(apparent_bytes), apparent_bytes, alloc_bytes);
                if pending_hogs.len() < MAX_RETAINED_HOGS || hog_key > min_hog_key {
                    pending_hogs.push(PendingHog {
                        dir_idx: my_idx,
                        name: fname_lossy.into_owned(),
                        bucket_id: b_id,
                        size: alloc_bytes,
                        apparent_size: apparent_bytes,
                        mtime,
                    });
                    if pending_hogs.len() >= MAX_RETAINED_HOGS * 2 {
                        min_hog_key = trim_pending_hogs(&mut pending_hogs);
                    }
                }

                if files_scanned.is_multiple_of(512) {
                    on_progress(DiskScanProgress {
                        files_scanned,
                        bytes_scanned,
                        skipped_count,
                        mounts_crossed,
                    });
                }
            }
        }
        if cancelled {
            break;
        }
        for sub in local_subs.drain(..).rev() {
            stack.push(sub);
        }
    }

    drop(local_subs);
    drop(stack);
    drop(seen_inodes);

    // Bottom-up roll-up (parent_idx < idx holds because DFS pushes parent before children).
    for idx in (1..nodes.len()).rev() {
        let pidx_raw = nodes[idx].parent_idx_raw;
        if pidx_raw == NO_PARENT {
            continue;
        }
        let pidx = pidx_raw as usize;
        let (csz, casz, cfc, cmtime, cend) = (
            nodes[idx].size,
            nodes[idx].apparent_size,
            nodes[idx].file_count,
            nodes[idx].mtime,
            nodes[idx].subtree_end,
        );
        let parent = &mut nodes[pidx];
        parent.size = parent.size.saturating_add(csz);
        parent.apparent_size = parent.apparent_size.saturating_add(casz);
        parent.file_count = parent.file_count.saturating_add(cfc);
        if cmtime > parent.mtime {
            parent.mtime = cmtime;
        }
        if cend > parent.subtree_end {
            parent.subtree_end = cend;
        }
    }

    // Build flat CSR child pool (zero per-node Vec heap allocations).
    let mut offset = 0u32;
    for node in &mut nodes {
        node.children_start = offset;
        offset = offset.saturating_add(node.children_len);
        node.children_len = 0;
    }
    let mut children_pool = vec![0u32; offset as usize];
    for idx in 1..nodes.len() {
        let pidx_raw = nodes[idx].parent_idx_raw;
        if pidx_raw == NO_PARENT {
            continue;
        }
        let parent = &mut nodes[pidx_raw as usize];
        let pos = parent.children_start.saturating_add(parent.children_len) as usize;
        if let Some(slot) = children_pool.get_mut(pos) {
            *slot = idx as u32;
            parent.children_len = parent.children_len.saturating_add(1);
        }
    }

    // Sort each node's children slice in place descending by on-disk size, tie-broken by name.
    for idx in 0..nodes.len() {
        let start = nodes[idx].children_start as usize;
        let len = nodes[idx].children_len as usize;
        if len <= 1 {
            continue;
        }
        let end = start + len;
        children_pool[start..end].sort_unstable_by(|&a, &b| {
            let na = &nodes[a as usize];
            let nb = &nodes[b as usize];
            nb.size.cmp(&na.size).then_with(|| {
                let sa = name_arena
                    .get(na.name_start as usize..na.name_start as usize + na.name_len as usize)
                    .unwrap_or("");
                let sb = name_arena
                    .get(nb.name_start as usize..nb.name_start as usize + nb.name_len as usize)
                    .unwrap_or("");
                sa.cmp(sb)
            })
        });
    }

    // Pack globally bounded largest files into contiguous arena.
    pending_hogs.sort_unstable_by(|a, b| {
        b.key()
            .cmp(&a.key())
            .then_with(|| b.size.cmp(&a.size))
            .then_with(|| a.dir_idx.cmp(&b.dir_idx))
            .then_with(|| a.name.cmp(&b.name))
    });
    pending_hogs.truncate(MAX_RETAINED_HOGS);

    let mut hog_names = String::new();
    let mut hogs = Vec::with_capacity(pending_hogs.len());
    for h in pending_hogs.drain(..) {
        if let Some((name_start, name_len)) = push_arena_name(&mut hog_names, &h.name) {
            hogs.push(CompactHog {
                dir_idx: h.dir_idx,
                name_start,
                name_len,
                bucket_id: h.bucket_id,
                size: h.size,
                apparent_size: h.apparent_size,
                mtime: h.mtime,
            });
        }
    }
    drop(pending_hogs);

    let buckets: BTreeMap<String, u64> = BUCKETS
        .iter()
        .enumerate()
        .map(|(i, &b)| (b.to_string(), bucket_totals[i]))
        .collect();

    let (total_size, total_apparent_size, total_files) = nodes
        .first()
        .map(|r| (r.size, r.apparent_size, r.file_count))
        .unwrap_or((0, 0, 0));

    nodes.shrink_to_fit();
    children_pool.shrink_to_fit();
    name_arena.shrink_to_fit();
    hogs.shrink_to_fit();
    hog_names.shrink_to_fit();
    crate::mem::trim_heap();

    Ok(DiskScanResult {
        root: root_str,
        total_size,
        total_apparent_size,
        total_files,
        skipped_count,
        mounts_crossed,
        cancelled,
        nodes,
        children_pool,
        name_arena,
        hogs,
        hog_names,
        buckets,
    })
}
