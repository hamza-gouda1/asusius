// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![allow(unsafe_code)]
#![deny(clippy::all)]

//! Process heap memory helpers.

/// Configure glibc's allocator at process startup for a lean desktop GUI:
/// - cap arenas to 1 (`M_ARENA_MAX = -8`)
/// - `mmap`/`munmap` allocations >= 4 KiB directly (`M_MMAP_THRESHOLD = -3`)
///   so transient Cairo surfaces, pixbufs, and glyph buffers return to the OS immediately
/// - trim top-of-heap once 4 KiB is free (`M_TRIM_THRESHOLD = -1`) and set `M_TOP_PAD = 0`.
///
/// No-op on non-glibc targets.
pub fn configure_low_mem_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        extern "C" {
            fn mallopt(param: std::ffi::c_int, value: std::ffi::c_int) -> std::ffi::c_int;
        }
        const M_TRIM_THRESHOLD: std::ffi::c_int = -1;
        const M_TOP_PAD: std::ffi::c_int = -2;
        const M_MMAP_THRESHOLD: std::ffi::c_int = -3;
        const M_ARENA_MAX: std::ffi::c_int = -8;
        // SAFETY: `mallopt` is standard glibc configuration called at the top of `main()`
        // before spawning threads or initializing GTK/GLib.
        unsafe {
            let _ = mallopt(M_ARENA_MAX, 1);
            let _ = mallopt(M_MMAP_THRESHOLD, 4_096);
            let _ = mallopt(M_TRIM_THRESHOLD, 4_096);
            let _ = mallopt(M_TOP_PAD, 0);
        }
    }
}

/// Hint glibc's allocator to release unused freed heap pages back to the kernel.
/// No-op on non-glibc targets.
pub fn trim_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: `malloc_trim(0)` is a thread-safe standard glibc hint that
        // releases free top-of-heap arenas back to the OS without invalidating
        // any live allocation.
        unsafe {
            let _ = malloc_trim(0);
        }
    }
}
