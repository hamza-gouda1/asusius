# Changelog

All notable changes to this project. Format follows Keep a Changelog; versions follow SemVer.

## [Unreleased]

## [1.9.0] - 2026-12-30

### Added
- **About Page System Specifications (`asusius-gui`)**: Added a read-only `System specifications` section displaying CPU, RAM/swap/zram (`orig_bytes`, `compr_bytes`, `mem_used_total`), GPUs (strictly without waking D3cold or polling suspended devices, reading `/sys/module/nvidia/version`), storage without serials/WWN, display configuration (GDK on hardware, `FetchDisplayState` in fake mode), battery health, and OS/kernel/session. Included safe fields in plain-text diagnostics and redacted snapshot JSON.
- **Memory & Storage Observability Redesign (`asusius-gui`, `docs/research/`)**: Added a non-overlapping 6-segment `MemoryCompositionBar` (`Apps`, `Shared/GPU`, `Kernel/Wired`, `Compressed`, `Reclaimable Cache`, `Free`), unstacked `RAM history` (`In use` + dashed `Reclaimable cache` below `MemTotal`), PSI semantic status badge, truthful scrubbed `Swap used` ring (`mem_swap_used_gib`), 96 px linked `PSI`/`Swap` charts with a 10% PSI floor, unified Storage KPI strip with linked throughput + `await` latency charts (`store.disk_await_ms`), visible SMART endurance/spare/errors/power-on-hours strip with honest `"Online"` vs SMART-verified `"Healthy"` status, multi-drive selector, parent-device mount annotation, and two-way disk-usage analyzer highlighting. Recorded the full audit ledger, research study notes, and GTK4 telemetry guides under `docs/research/`.
- **Unit-First Chart Engine & CVD-Safe Palette (`asusius-gui`)**: Added Extended Wilkinson unit-first axis stepping (`BinaryBytes`, `DecimalBits`, `BinaryCapacity`, `FahrenheitFromCelsius`), right-anchored fixed X-axes with warm-up `"Collecting"` pills, asymmetric Y-axis hysteresis, a CVD-safe `"teal"` chart accent, zero-alloc `SeriesRing` hover lookups, VSync-coalesced snapped-sample dirty dedupe, transient hover-only `cairo::ImageSurface` static-layer caching, and cycle-free `WeakChart` linked hover.

### Fixed
- **GTK4 Focus Rings, Window Lifecycle & Telemetry Correctness (`asusius-gui`)**: Replaced bare `*:focus-visible` with an explicit `:focus:focus-visible` interactive allowlist and `set_focusable(false)` structural containers (eliminating full-window gold outlines on `Alt+Tab` or button activation); broke `WindowState` strong `Rc` cycles with `connect_destroy` cleanup and weak `spawn_local` event loops; synced `°C`/`°F` changes across all live and newly built pages; fixed `Command Palette` double `ListBoxRow` nesting; subtracted `Shmem` from cache; bound `fanmon.rs` `"Memory"` trace to `store.temp_mem`; split `dgpu.rs` unit-colliding `°C`/`W` and crushed clock charts into synchronized small multiples; expanded CPU `CoreGrid` rings to full 60 s (`TELEMETRY_RING_CAP = 260`); fixed Battery `wear_chart` `"sage"` role and `HistoryChart` `0 W` baseline; corrected exact RPM hover readouts, `DiskUsageChart` depth-2 contrast, and `IfaceCard` color swatches.
- **D3cold Safety, Helper, Redaction, Daemon, CLI & MCP Hardening (`asusius-sys`, `asusius-core`, `asusius-helper`, `asusiusd`, `asusius-cli`)**: Skipped suspended `hwmon` nodes and gated PCI reads on `runtime_status == "active"`; validated helper `sys/` paths lexically before `fs::canonicalize()` and accepted canonical USB `hid-asus` LED backlight paths; adopted portable `rustix::fs::OFlags::NOFOLLOW` with `.create_new(true)` atomic writes; added `/var/home/` support, pure-Rust `redact_ipv6()` (preserving PCI BDFs), strict hostname boundary checks, and placeholder serial denylists; parsed APT `Remv ` conflicts as waiting `"conflict"` and validated Flatpak refs and `snapd` change IDs (`16 MiB` response cap); fixed `i64::MIN` panic and removed `.unwrap()` in `read_nvme_smart_cached`; fixed 6-byte non-ASCII UTF-8 panic in `parse_param_rgb`; added 2 s timeout on IPC `SubscriptionLagged`; guarded GameMode recovery state; added `ctime_nsec` to `ConfigWatcher` and deferred `updates-notified.json` until D-Bus `Notify` succeeds; serialized MCP approval queue operations with `flock` and bounded `serve_stdio()` reads; enforced recursive `redact_json_strings()` and fake-world `NoopNvml` in CLI/MCP; hardened agent flag validation and downgrade grant clearing.
- **GNOME Extension IPC & Release CI Parity (`extension/`, `.github/workflows/release.yml`, `install.sh`, `packaging/udev/`)**: Added 5 s socket timeout, `inp` close, response-gated backoff reset, stale fallback clearing, `lastEvent` clearing, and async `load_contents_async` fallback reads in `ipc.js` (extension version `13`); added `test_ego_compliance.js`, `package_ego_extension.py --check`, `udevadm verify`, `systemd-sysusers --dry-run`, and `libglib2.0-bin` to `release.yml`; updated `install.sh` and `packaging/udev/99-asusius.rules` quoting.

### Changed
- **Documentation & Templates**: Updated `SECURITY.md`, `CONTRIBUTING.md`, `docs/UI.md`, `docs/HARDWARE_TEST.md`, `docs/research/AUDIT_PROBLEMS_2026-12.md`, and `.github/PULL_REQUEST_TEMPLATE.md` to reflect the pure-Rust workspace, updated QA/CI commands, and `v1.9.0` architecture.

## [1.8.0] - 2026-12-30

### Added
- **Full-Width Dashboard Telemetry & Sleeping dGPU Thermal Rail (`asusius-gui`)**: Replaced compact corner Dashboard sparklines with full-width, baseline-anchored hairline sparklines and brass endpoint markers (`sparkline_effective_t0`, zero-alloc `SeriesRing::first_finite_since`). Added `MemoryAllocationRack` (segmented Active / Cache / Swap / Available bar with ruler ticks and `Geist Mono` micro-scale). Balanced the `Temperatures` hero with a responsive divider, 60 s thermal range, `D3cold` badge, and a WCAG AA resting thermal rail with measured `sleeping_rail_layout_y` tick clearance so `20°–100°` labels never clip.
- **Couture Quiet Rims, Morning Parchment Parity & Showcase Refresh (`asusius-gui`, `docs/screenshots/`)**: Added subtle `inset 0 1px 0` specular top highlights and `1px` hairline borders across cards and controls, replaced thick `2px` active outlines on power profiles and scenarios with burgundy washes and inset brass bottom stitches (`0px` hover jump), kept Regular-weight `Geist Mono` tabular numerals without bold monospace font bloat, brought Morning light mode up to warm parchment tokens (`#F6F2EA` / `#EFE9DF` / `#7A1F2B` / `#73531D`), refined Services/Processes hairline dividers and `compute_sidebar_scroll_target` snapping so the `Updates` badge stays unclipped, and refreshed `docs/screenshots/` plus light-mode QA captures.

### Fixed
- **Uninstall Session D-Bus Guard & Test Isolation (`install.sh`, `tests/test_install.sh`)**: Guarded `gnome-extensions` calls during `do_uninstall()` on an active session D-Bus with symmetric `GSETTINGS_BACKEND` handling and unconditional `extension-enabled.state` cleanup, and isolated `XDG_RUNTIME_DIR` plus a `guard-bin` stub in `tests/test_install.sh` so test runs never disable live GNOME Shell extensions.

## [1.7.0] - 2026-12-28

### Added
- **Standalone Phase 2 — Expanded `asus-armoury`, Direct USB HID Aura, AC/Battery Idle & DMI Quirks (`asusius-core`, `asusius-sys`, `asusius-helper`, `asusiusd`, `asusius-cli`, `asusius-gui`, `packaging/udev`)**: Expanded `asus-armoury` attribute metadata, bounds validation, and `asus-nb-wmi` fallbacks alongside firmware attribute CLI commands and multi-value controls in `PerformancePage`. Added direct USB HID Aura discovery and packet backend (`crates/asusius-sys/src/hid.rs`) with least-privilege vendor-interface (`bInterfaceProtocol == "00"`) udev rules excluding LampArray PID `0x19B6`. Added AC/battery keyboard idle brightness and power-state controls with cross-DE idle fallback, expanded `data/quirks/models.json` for Zenbook, ProArt, Vivobook, ROG Ally, and 2025/2026 models, and updated `docs/ARCHITECTURE.md`.
- **Non-APT Updates Parity & Mock PackageKit/fwupd End-to-End Tests (`asusius-sys`, `docs/UPDATES.md`)**: Added `dnf4`/`dnf5`, `pacman` (ignored packages), and `zypper` (table/XML with DOCTYPE/ENTITY rejection) update parsing, apply, and distro-aware recovery diagnostics. Extracted `PackageKitBackend` / `SystemPackageKitBackend` with bounded unreachable-host retry, tighter `fwupd` `DeviceId` allowlist and release-level `Flags` parsing, reboot-status propagation during cache pruning, and mock PackageKit/fwupd end-to-end tests.
- **Multi-Distro Packaging Parity, Deterministic EGO Bundler & Publish Runbook (`packaging/`, `extension/`, `tools/`, `tests/`, `docs/`)**: Added `packaging/sysusers/asusius.conf` group parity across Debian, RPM, Arch, Nix, and `install.sh`; hardened GNOME Shell extension teardown and added `tools/package_ego_extension.py` plus `tests/test_ego_compliance.js` (7th GJS suite); and added the AUR, Fedora COPR, `extensions.gnome.org`, signed APT, and Flatpak publish runbook in `docs/RELEASE_CHECKS.md`.
- **QA Screenshot Harness & Pure-Rust Media Refresh (`asusius-gui`, `docs/demo/quickstart.gif`, `docs/screenshots/`, `docs/QUICKSTART.md`)**: Extended `--features qa` `--qa-screenshots` to capture expanded `asus-armoury` controls and scrolled `Power & idle lighting`, re-recorded `docs/demo/quickstart.gif` (7-frame `960x600`, `325.3 KiB`, `FASTOCTREE` 256-color) from the live pure-Rust UI under `ASUSIUS_FAKE_WORLD=1`, refreshed RGB-optimized `1280x800` screenshots, and updated `docs/brand/social-preview.png` for `v1.7.0`.
- **Standalone Battery Charge-Limit Diagnostics (`asusius-sys`, `asusiusd`, `asusius-cli`)**: Parsed `charge_control_end_threshold` (`20..=100`) from `/etc/asusd/asusd.ron` and added warnings in `asusiusd` boot/resume restore logs and `asusius doctor` when `asusd` is inactive and `hardware-state.json` has `battery_limit: None` while `asusd.ron` sets a non-100 limit, or when restoring `charge_control_end_threshold` is deferred/root-only under `NoNewPrivileges=yes`.

### Fixed
- **CLI & MCP Fake-Mode State & Config Isolation (`asusius-cli`)**: Guarded all `update_hardware_state`, `clear_one_shot_charge_state`, `config.json`, `quirks.json`, `active-scenario.json`, `agent*.json`/`agent-audit.log`, and daemon IPC reload/start/scenario-delegation writes so fake sysfs roots targeting host default XDG directories or `ASUSIUS_FAKE_WORLD=1` never touch the user's real state or config. Added canonical path resolution in `McpServer::apply_write` so symlinks and `..` segments cannot bypass the fake-mode guard (verified by `crates/asusius-cli/tests/state_isolation_tests.rs`).
- **Standalone Hardware Safety Guards (`packaging/udev`, `asusius-helper`, `asusius-sys`, `asusiusd`)**: Hardened the `hidraw` vendor-interface udev guard, added read-only checking for `fan_boost_mode`, tightened the HID report descriptor parser, and hardened cross-DE keyboard idle fallbacks.
- **Updates Preflight & Firmware Guards (`asusius-sys`)**: Fixed `deb822` (`Types: deb-src` skipping, CRLF/folded URIs, origin deduplication), IPv6 bracket stripping and RFC 9110 `Host` headers, `Acquire::*::Proxy` / global HTTPS `DIRECT` / `NO_PROXY` handling, and `(host, port)` unreachable-repo matching. Clamped firmware `min_battery_pct` to `100` before casting to `u8` and required ASCII whitespace before XML attribute names so suffix-matching attributes cannot shadow real ones.

### Changed
- **Upstream Power-Limits Probe (`docs/upstream/FX608JHR-power-limits.md`)**: Updated software version, `asusd` inactive/masked status, `nv_base_tgp`/`scalar_increment` details, working attributes, and direct `/sys` evidence commands from the `2026-12-28` read-only `FX608JHR` check (numeric limits left blank pending vendor/kernel data).

## [1.6.0] - 2026-12-25

### Fixed
- **Mode-Switching Lag, UI Bounce & Keyboard RGB `LedMode` Desync (`asusius-sys`, `asusiusd`, `asusius-gui`, `asusius-cli`)**: Added a 2 s self-healing TTL (`should_write_led_mode`) and `invalidate_kbd_cache()` across `DbusTransport`, `ZbusTransport`, and `ReconnectingZbusTransport` so firmware/Fn-key changes never leave hardware `LedMode` stuck. Updated `DaemonRouter` `IpcOp::SetProfile` to honor `already_applied` (preventing double `ppd`/`asusd` writes), invalidate RGB caches, and update `shared_status.profile` immediately before waking the loop; refreshed live profile before notification flash restores. Emitted immediate `ProfileChanged` events from GUI `SetProfile`, unconditionally notified `asusiusd`, and added a `pending_profile` bounce guard + `ProfileChanged`/`ScenarioChanged` handling in `PerformancePage`. Added 250 ms-bounded IPC notifications on all CLI profile write paths. Serialized background metadata refreshes in `refresh_metadata_best_effort` (skipping `fwupdmgr refresh` when firmware is disabled) with `trim_heap()` between steps to keep `asusiusd.service` cgroup peak memory low.
- **Multiarch `:i386` Updates, `dpkg --audit`, Kept-Back Visibility & Post-Apply Cache Sync (`asusius-sys`, `asusius-gui`, `asusius-cli`)**: Added `split_apt_pkg_arch` and `canonical_apt_item_id` (eliminating doubled `apt:libc6:i386:i386` IDs and fixing reboot classification); keyed `parse_apt_show_meta` on `(pkg, arch, ver)` and added arch-aware `classify_packagekit_pkg_ids` matching. Added `parse_dpkg_audit` and `parse_apt_unconfigured` to detect half-configured/unconfigured packages, display a warning banner with copyable `sudo dpkg --configure -a` in `UpdatesPage`, and avoid falsely blaming already-upgraded packages. Emitted kept-back and deferred-phasing packages without `Inst ` lines as waiting items (`apply_method: "none"`) with `apt-cache policy` version backfill (`parse_apt_policy_versions`). Added unconditional post-apply non-networked re-checks (with `prune_installed_from_report` fallback), honest `ok_ids` diffs, `reconcile_diffs_against_report` deduplication, and `last_diffs` clearing on manual refresh.

### Added
- **Standalone Phase 2 — Least-Privilege udev Rules, Direct Sysfs RGB & `asusd.ron` Coexistence Diagnostics (`packaging/`, `install.sh`, `asusius-sys`, `asusiusd`, `asusius-gui`, `asusius-cli`)**: Added `packaging/udev/99-asusius.rules` (group-write only, preferring `asusius` group and falling back to `input` for keyboard RGB, zero world-writable modes) wired into `install.sh`, Debian (`.deb` + `postinst`), RPM, and Arch packaging. Added `is_kbd_rgb_mode_writable()` so `asusiusd`, GUI, and CLI write TUF `kbd_rgb_mode` directly via sysfs before optional `asusd`. Added full-key `parse_asusd_ron_coexistence` / `read_asusd_coexistence_warning` to flag conflicting `change_platform_profile_on_ac`/`change_platform_profile_on_battery` overrides in `asusius doctor` and `PerformancePage`'s policy explainer.

### Changed
- **Dependencies (`Cargo.lock`)**: Refreshed yanked `serde`, `serde_core`, and `serde_derive` from `1.0.229` to `1.0.230`.

## [1.5.8] - 2026-12-23

### Fixed
- **Daemon `systemd-oomd` Stability & Resource Hygiene (`asusiusd`, `asusius-sys`)**: Eliminated the 6-hourly `systemd-oomd` kills triggered during background update checks (`290.9 MiB` peak) by running `apt`, `flatpak`, and `fwupdmgr` checks sequentially with strict timeouts (`30 s` / `30 s` / `20 s`), `.kill_on_drop(true)`, and `trim_heap()` between steps; removed `MemoryHigh=256M` and `MemorySwapMax=0`, raised `CPUQuota=40%`, and added `ManagedOOMPreference=omit` to `asusiusd.service`. Reaped `AudioMonitor` and `AmbientMonitor` child processes immediately on EOF/error, invalidated `NvidiaSmiFallbackProvider` cache when PCI suspends, bounded `LocalVoltageStore` JSONL appends with periodic compaction, and added a 300 s cooldown on metered-network skips.
- **Profile-Switch Latency & Event-Driven Wakeup (`asusius-sys`, `asusiusd`, `asusius-cli`, `asusius-gui`)**: Switched `ZbusTransport::set_profile`, CLI `set_profile_preferred`, and GUI `SetProfile` to prefer passwordless `power-profiles-daemon` (`ActiveProfile`) before falling back to optional `asusd`, direct sysfs, or `asusius-helper` — removing the `asusd_is_running` gate and the redundant 30 ms sleep + `Reload`. Added legacy `net.hadess.PowerProfiles` D-Bus signal matching and a safe `rustix::event::poll` `POLLPRI` watcher thread on `platform_profile` in `asusiusd`. Verified on FX608JHR: CLI switches dropped from `98–108 ms` to `14.6–34.4 ms`, with end-to-end hardware RGB updates completing in `30.9–46.2 ms`.
- **Keyboard RGB Reliability & Reload Coordination (`asusiusd`, `asusius-sys`, `asusius-cli`, `asusius-gui`)**: Fixed `asusiusd` halting static `"profile"` RGB retries after failure/backoff/`backlight_off`, invalidated RGB caches on profile changes, added writable sysfs fallback with explicit error reporting on root-only `kbd_rgb_mode`, cleared stale `last_written_rgb` when effects turn off, and updated `ZbusTransport` `LedMode` cache only on successful D-Bus writes. Coordinated CLI `kbd hw` by clearing `effects.active` and waiting for `asusiusd` to finish restoring prior state; fixed GUI `apply_aura_mood` ordering, `ActionErr` rollback/refetch, `hardware-state.json` persistence on `asusd` writes, and override notice clarity.
- **Scenario Reconciliation & Cross-Page GUI Fixes (`asusiusd`, `asusius-gui`, `asusius-cli`)**: Reconciled stale manual `active-scenario.json` snapshots when hardware profiles change externally and rejected empty manual applies; offloaded GUI `sampler.sample()`, `walker.walk()`, and `detect_dgpu_culprits_with()` calls onto `spawn_blocking` with panic-safe `ResetFlag` drop guards (`max_blocking_threads(4)`); synced `shell.rs` `last_status` on `IpcPush`; kept `fans.rs` `profile_dd` sensitive during fetch errors/loading; suppressed bogus `FanCurvesLoaded` on failed `ResetFanCurves`; applied extra knobs (`cpu_epp`, `turbo_boost`, `kbd_brightness`, `charge_limit`) in standalone `ApplyScenario`; matched `"Saved"` / `"Saved ·"` in `automation.rs`; respected `DialogError::Dismissed` on `updates.rs` export cancel; scoped `performance.rs` `pending_limit_writes` to limit names; and switched CLI/MCP culprit scans to FD-free `NvidiaSmiFallbackProvider`.
- **GNOME Extension Async IPC & Lazy Fallback (`extension`)**: Switched `ipc.js` socket writes to `write_all_async` (with sync fallback for test mocks), parsed `data.scenario` on `scenario_changed`, handled `state_updated` profile/scenario/charge limit updates, and added a lazy `autoConnect: false` daemon fallback in `ProfileModel` and Quick Settings `chargeLimit` (refreshed on menu open, zero idle reconnect loop).

### Added
- **Privileged Helper Versioning, Drift Detection & Daemon Health Diagnostics (`asusius-helper`, `asusius-cli`, `install.sh`)**: Added `--version`/`-V` and `possible_values` fallback validation in `asusius-helper`; verified helper version in `install.sh --prebuilt` and flagged stale `/usr/libexec/asusius-helper` drift (auto-updating when root or printing the exact `sudo install -Dm755` command); added SHA-256 helper parity, polkit policy `exec.path` verification, daemon health (`state`, `result`, `restarts`, memory, IPC, `effects.error`), sysfs writability, and dGPU power state checks to `asusius doctor`.

## [1.5.7] - 2026-12-20

### Added
- **Direct `/sys` Standalone Phase 1 (`asusius-helper`, `asusius-core`, `asusius-sys`, `asusiusd`, `asusius-cli`, `asusius-gui`, `extension`)**: Made `asusd` strictly optional on modern Linux kernels (6.12+) by routing performance profiles (`/sys/firmware/acpi/platform_profile`, `/sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-*/profile`, and `throttle_thermal_policy` fallback), 8-point custom fan curves (platform `asus_custom_fan_curve` hwmon paths), TUF keyboard RGB and brightness (`kbd_rgb_mode`, `kbd_rgb_state`, `brightness`), battery charge limits (`BAT*/charge_control_end_threshold`), and `asus-armoury` firmware attributes (including reboot GPU MUX `gpu_mux_mode` and `dgpu_disable`) directly through `asusius-sys` and `asusius-helper` (`#![forbid(unsafe_code)]`). Added `ASUSIUS_DISABLE_ASUSD=1`, `HardwareState` boot/resume persistence in `asusiusd` (never fighting an active `asusd`), direct-sysfs guards and honest backend badges in CLI/MCP/GUI/Quick Settings, and `cardwire` (primary) + legacy `supergfxd` (fallback) retained for runtime GPU switching.

### Fixed
- **Helper Canonical Path & Sibling Validation (`asusius-helper`)**: Matched canonical `/sys/devices/platform/<drv>/hwmon/hwmon*/<leaf>` (verifying `asus_custom_fan_curve` / `asus` driver siblings), restricted `platform-profile-<N>` to ASUS drivers with sibling `choices` validation, enforced strict `0|1|2` on `throttle_thermal_policy`, rejected leading zeros and literal `..` segments, failed closed on oversized sibling reads, and checked `BAT*` `type == "Battery"`.
- **Restore Atomicity & Bounds Enforcement (`asusius-sys`, `asusiusd`, `asusius-cli`, `asusius-gui`)**: Failed closed on incomplete `asus-armoury` integer bounds, validated CPU EPP writes, grouped fan-curve restores atomically in `asusiusd` (skipping `pwm*_enable` when curve writes fail or defer under `NoNewPrivileges=yes`), skipped missing live `asus-armoury` nodes, guarded GUI direct-sysfs fan curve edits to the active profile, cleared `one-shot-charge.json` only after threshold writes succeed, and isolated `McpServer::with_dirs` history/analytics paths.

### Changed
- **Optional `asusd`/`asusctl` Packaging & Docs (`packaging/`, `install.sh`, `README.md`, `docs/`)**: Moved `asusctl`/`asusd` to `Suggests`/`optdepends` across Debian, RPM, Arch, Flatpak comments, and installer notes; updated docs to lead with direct `/sys` + `asusius-helper` and document optional `asusd` fallback for older kernels and USB HID lighting.

## [1.5.6] - 2026-12-19

### Added
- **`cardwire` GPU-Mode Backend (`asusius-core`, `asusius-sys`, `asusius-cli`, `asusius-gui`, `extension`)**: Added `GpuBackend` (`Cardwire` primary, `Supergfxd` legacy fallback) and `GpuMode::Manual`/`GpuMode::Smart` with `org.opengamingcollective.cardwire` (`Mode.AvailableModes()`, read/write `Mode`, tolerant `Manager.Status()`) D-Bus support. Probes `cardwire` first for instant, rebootless GPU switching (`GpuAction::Nothing`), falls back cleanly to legacy `supergfxd` only when `cardwire` is absent with explicit legacy labels across CLI diagnostics, MCP, GUI, and GNOME Quick Settings, and protects `cardwired.service` from destructive service actions.

### Changed
- **Release Packaging & `.deb` Distribution (`.github/workflows/release.yml`, `README.md`, `docs/`)**: Added attested Debian `.deb` builds to the `Release archives` workflow, updated Flatpak/Debian/RPM/Arch packaging metadata with `cardwire` (and legacy `supergfxctl` fallback), documented `cardwire` vs. legacy `supergfxd` requirements across `docs/`, and tightened the top of `README.md` around the one-line promise, hero screenshots, `.deb` install command, and honest hardware compatibility notes.

### Fixed
- **Disk-Scanner Hog-Pruning Tie-Breaking (`asusius-sys`)**: Broke ties by apparent size when pruning the capped `CompactHog` table.

## [1.5.5] - 2026-12-19

### Added
- **Passive `evdev` Touchpad Gesture Observer (`asusius-sys`, `asusiusd`, `asusius-core`)**: Added `IpcEventKind::TouchpadGesture` (`"touchpad_gesture"`) and a passive, read-only MT Protocol B observer (`O_NONBLOCK`, `AsyncFd`, zero `EVIOCGRAB`, zero extra OS threads, `0.00%` idle CPU) in `asusius-sys::touchpad_evdev`. Recognizes instant 4-finger tap (`0 ms` release detection) and 5-finger tap, 4-way swipe, and pinch in/out gestures while ignoring 1–3 finger contacts, 4-finger swipes, physical clicks, and palms so `libinput` and Mutter remain untouched.
- **Expanded Gesture Actions, Stepped Dials & Lazy IPC Intake (`extension`)**: Added MPRIS-aware `pause-or-mute` (pauses active playback or resumes within 5 minutes, otherwise toggles system mute), `volume-mute`, `mic-mute`, screen and keyboard brightness controls, and `cycle-profile` with OSD feedback; added two-direction rotation gestures (`rotate-cw`, `rotate-ccw`) with continuous `15°` stepped dial support; generalized continuous stepped 4-finger swipes across all four directions; and wired lazy `ipc.sock` consumption only while `gesture-enabled` is `true` (deduplicating instant 4-finger tap against Mutter hold within `500 ms` and adding optional 4-finger double-tap).
- **Expanded Gesture Settings & Live `evdev` Status (`asusius-gui`, `docs`)**: Updated `GesturesPage` to expose all 20 gesture bindings and 23 actions, surface live touchpad `evdev` readability status in the Gesture bindings header, and documented all Mutter and `asusiusd` `evdev` gestures and `input` group permissions in `docs/GESTURES.md`.

## [1.5.4] - 2026-12-19

### Changed
- **Zero-Thread Arena-Backed Disk Scanner (`Storage`, `asusius-sys`)**: Replaced `jwalk` and `rayon` (dropping 9 crates from `Cargo.lock`) with a single-thread iterative DFS scanner backed by a contiguous `name_arena: String`, flat CSR `children_pool: Vec<u32>`, compact `DirNode`, zero-allocation bucket/reclaimable-tag helpers, temporary hardlink `HashSet<u64>` dropped before returning, in-place child sorting, globally capped `CompactHog` table (`16,384` entries) with on-demand subtree `top_hogs_for()`, `shrink_to_fit()`, and `trim_heap()`. Eliminates per-directory cloning of full-path `TopHog` lists and persistent worker-pool thread arenas.

### Fixed
- **`StoragePage` Parking & Lifecycle Eviction (`asusius-gui`)**: Fixed `StoragePage::can_park()` returning `false` whenever a scan result was loaded (previously pinning the scan tree permanently in memory). Changed `can_park()` to `!scanning`, persisted only lightweight UI state (`folder`, `apparent`, `mode`), cleared `dmap`/`scan_result` and trimmed the heap in `finish_scan()`, `on_disposed()`, and `Drop`, and updated `shell.rs::schedule_park()` to retry transiently busy pages once idle. Live `/` scan (`2.56M` inodes, Cairo): peak RSS dropped from **`967.1 MiB` `VmHWM` (`941.3 MiB` `Rss+SwapPss`)** to **`93.4 MiB`** (`65.6 MiB` PSS, `30.67 s`), settling at `92.6 MiB` on Storage and dropping to **`75.0 MiB` RSS / `47.2 MiB` PSS** (`+5.8 MiB` above `69.2 MiB` baseline, `0` scan threads) `35 s` after switching to Processes.
- **Full Memory, Thread, FD & Lifecycle Audit (`asusius-gui`, `asusius-sys`, `asusiusd`)**: Broke strong GObject-`Rc` cycles in Automation rule editor dialogs and `Performance` preset editor; disconnected and removed CSS providers in `ThemeStyles::Drop`; pruned/shrunk caches in `AppResolver`, `Processes`, and `Memory`; guarded `set_from_gicon` with equality checks; added `UpdatesPage::can_park()`; stopped `ReconnectingZbusTransport::drop_if_bus_error` from tearing down healthy bus connections on absent optional peers; switched short-lived D-Bus proxies to `CacheProperties::No`; added `NvmlProvider::shutdown_if_open()` and dropped stderr reader threads in `run_cmd_with_timeout`; bounded `prev_drm_engines`/`prev_disks`/`cached_nvme_smart`/`prev_net` maps; guarded `ManagedChild::terminate()` against recycled PIDs after reap; added `ProcessWalker::clear()` on daemon idle transitions; added `.kill_on_drop(true)` and PackageKit stream `None`/timeout guards; enabled `configure_low_mem_allocator()` and `.max_blocking_threads(4)` in `asusiusd`; hardened `accept_task` and `SubscriberHub` (closed-sender pruning, 64-client cap, 5 s write timeouts); added 60 s backoff in `query_mutter_idle_ms`; removed redundant 30 Hz `kbd_idle` and duplicate `step_one_shot_charge` calls; and shared `display_bus` on `LiveAutomationSink`.

## [1.5.3] - 2026-12-18

### Fixed
- **Live APT, Flatpak & Firmware Metadata Refresh (`Updates`, `asusius-sys`, `asusiusd`)**: Subscribe to and await PackageKit `ErrorCode` and `Finished` signals when calling `RefreshCache(true)` (bounded by `45s` normally or `20s` when APT preflight detects unreachable hosts, with `Cancel` + `2s` lock-release grace), track the newest file timestamp across `/var/lib/apt/lists/` alongside `pkgcache.bin` and `update-success-stamp`, query `flatpak remote-ls --updates` directly during metadata refreshes with `--cached` fallback, and run metadata refresh across **Check for updates**, initial >6h checks, `Ctrl+K` `updates:check`, and non-interactive `asusiusd` background checks.

## [1.5.2] - 2026-12-16

### Fixed
- **Keyboard Backlight Stability Across AC Transitions & Notification Flashes (`asusiusd`)**: Prevent notification flash frames from writing `[0, 0, 0]` black, wake `asusiusd` immediately on D-Bus `Notify` and UPower `OnBattery` transitions, step active notification flashes at `20 fps` (`<= 60 ms`), clear `last_written_rgb` when backlight brightness wakes from zero or AC state changes, and raise `asusiusd.service` `MemoryHigh` from `160M` to `256M`.
- **Custom Battery Charge Limit Persistence Across One-Shot 100% Charge (`Battery`, `asusiusd`, `CLI`, `MCP`)**: Flush pending slider changes before enabling `Charge to 100% once`, keep `asusd` D-Bus config synchronized from CLI/MCP/GUI writes so `/etc/asusd/asusd.ron` reflects custom limits (`20%–99%`), persist the baseline threshold in `one-shot-charge.json`, and restore custom limits cleanly if `asusd` snaps back to a mismatched default (`80%`), completes a full charge, unplugs, or resumes below `100%`.

## [1.5.1] - 2026-12-13

### Fixed
- **Immediate Keyboard Colour Transitions (`asusiusd`, `Keyboard`)**: Apply profile-linked and software keyboard colour changes immediately without waiting for the 10 s idle debounce or throttling consecutive transitions, and emit profile-change notifications promptly.
- **Processes & Services Selection Crash Fix (`Processes`, `Services`)**: Move all GTK `ListStore`/`TreeListModel`/`SingleSelection` splices, clears, and notification thaws outside `RefCell` borrows using a `Cell<bool>` rebuild guard so clicking a row never panics on refresh or page switch, backed by headless QA row-selection regression coverage.
- **Updates Phasing, Host Matching & UI Hardening (`Updates`, `asusius-sys`)**: Stop marking ready-to-upgrade APT `Inst` packages as blocked by Ubuntu phasing, extract candidate repository URL/host metadata from `apt-cache policy` so unreachable-source filtering and partial retries match real APT repositories, defer History filter rebuilds out of `DropDown` signal handlers, disable the empty `Security 0` filter, sort selectable updates above held items, fix plural repo labels, and remove the 60 s cache short-circuit on manual update checks.

## [1.5.0] - 2026-12-13

### Added
- **Bordeaux Precision Instrument Panel Redesign & Dial Brand**: Rebuilt visual hierarchy across all 21 pages with a clean 4-group sidebar (`MONITOR`, `LAPTOP`, `AUTOMATION`, `SYSTEM`), 3-tier Cairo charts (sparkline, overview, detailed), 7 matched `16 px` symbolic hardware icons, refined typography and semantic Merlot-Day contrast, intentional sleeping/collecting empty states, and the Bordeaux dial emblem across app icons and assets.
- **AC/Battery Automatic Refresh Rate (`Display`, `Automation`)**: Configure separate panel refresh rates on AC and battery with automatic restore and automation rule support.
- **Custom Power Preset Editor, CPU Tuning & Power Policy Explainer (`Performance`)**: Create, duplicate, edit, and delete custom coordinated presets; adjust capability-gated CPU turbo boost and EPP; inspect active firmware profile, desktop power mode, and holds under `"What controls this?"`.
- **Profile & Preset Efficiency Comparison + Wear Trend (`Battery`)**: Compare 7-day discharging draw across profiles and presets alongside screen-on estimates and daily health wear trends.
- **Installed/Running App Picker, Per-Game Preset Overrides & Interactive Rule Simulator (`Performance`, `Automation`)**: Pick running user processes or installed applications directly, bind specific presets per game (taking priority over launcher wrappers), and test automation rules, conflicts, and restoration offline.
- **Monitor Workflow Enhancements (`Services`, `Processes`, `Network`)**: View latest `journalctl` entries lazily per service, pause/resume live process snapshots without losing updates, and toggle network throughput between `Bytes/s` and `Bits/s`.

### Fixed
- **Scenario Ownership, Scoped Snapshots & Daemon Reliability**: Separated `Manual`, `GameMode`, and `CLI` preset ownership so manual presets survive idle daemon ticks, restricted restore writes to fields actually touched while preserving subsequent manual hardware edits, enforced recovery snapshots before mutations, and removed silent production `MockDbusTransport` fallbacks.
- **Updates, Fans & Telemetry Hardening**: Validated non-empty unique firmware device IDs and fresh power state before `fwupd` handoff, added pre-dispatch cancellation checks allowing committed firmware writes to finish cleanly, keyed fan-curve drafts by `(profile, fan)` with per-fan verification readback, preserved full 5-minute 2 Hz memory/PSI/swap history, offloaded GPU fallback probes cleanly, and paired Linux `energy_*` (Wh) vs `charge_*` (Ah) units accurately.
- **Config Patches, Packaging & Simulation Isolation**: Switched GUI settings pages to atomic field-level `ConfigPatch` updates with daemon reload reporting, isolated `ASUSIUS_FAKE_WORLD` writes completely from host sysfs, staged upgrades atomically in `install.sh` with unmanaged backup protection on uninstall, unified helper paths for Arch/Nix/CI, and expanded `--qa-audit` collision and `390 px @ 125%` layout checks.

## [1.1.0] - 2026-12-11

### Added
- **Dashboard Laptop Readiness & Workflows**: Added a plain-English Readiness strip with contextual 1-click actions on `Dashboard`, upgraded `Power & thermal workflows` into 3-across coordinated preset cards (`Quiet Study`, `Balanced`, `Docked Max`) with `Ctrl+K` Command Palette actions, and wired unsaved-draft navigation/close confirmation on `Fan curves`.
- **dGPU Sleep Assistant (`GPU mode`, `NVIDIA graphics`)**: Classifies processes waking the discrete GPU into display-compositor handles vs user apps and offers guided one-click mitigation without opening NVML inside `asusius-gui`.
- **Keyboard Aura Moods & Luminous Deck (`Keyboard`, `asusius kbd mood`)**: Upgraded `KeyboardPreview` with luminance scaling, chassis underglow, and `ESC`/`WASD` legends alongside one-click Bordeaux Atelier Aura Moods.
- **Multi-Display Selector & Live GNOME VRR (`Display`)**: Added per-monitor selector for multi-screen setups and a live `org.gnome.mutter` `variable-refresh-rate` switch with non-GNOME fallback guidance.
- **Fan Curve Safety Guardrails & Battery Export (`Fan curves`, `Battery`)**: Added thermal low-airflow safety guardrails and average duty readout on fan curves, plus battery wear longevity guidance and CSV/JSON history exports.
- **Restored Full CLI Subcommand Parity (`asusius-cli`)**: Restored `limit`, `daemon`, `automation`, `kbd`, `agent`, `services` (`--user` / `--scope`), expanded `updates` subcommands, full `doctor` system/tools/services/extension matrix, GPU-enriched `telemetry`, and clean human formatting free of raw Rust `Debug` tokens.

### Fixed
- **Live `asusiusd` D3cold, Idle CPU & Swap Hygiene**: Replaced persistent `NvmlSession` holds with short-lived scoped probing (strictly `0` `/dev/nvidia*` FDs idle so `asusius culprits` never self-flags `asusiusd`), dropped idle static-RGB wakeups to `0 Hz` (`0.033%` CPU vs `1.1%`), and fixed `MemoryMax` swap thrashing (`0 kB` swap, `4.83 MiB` RSS).
- **GUI Memory Stability & Zero Stderr Warnings**: Eliminated GTK `GtkLabel`/`AdwPreferencesGroup` width/markup stderr warnings (`0` bytes across `--qa-audit`, `--soak`, and `--qa-screenshots`), fixed process app-grouping/PWA dedup and instant `Services`/`About` loading, shared system/session `zbus` connections, skipped unnecessary TLS preflight on passive update checks, and trimmed parked caches (`75.27 MiB` RSS / `+0.97 MiB` drift across 5 live sweeps; `-2.86 MiB` drift over 10-minute `336`-sweep soak).

## [1.0.0] - 2026-12-09

### Added
- **Pure-Rust GTK 4 / Libadwaita GUI (`crates/asusius-gui`)**: Replaced the Python UI with a zero-`unsafe` (`#![forbid(unsafe_code)]`) native Rust binary featuring full 21-page parity against `v0.4.0`, 7 custom Cairo widgets (fan-curve editor, live sparkline/history charts, 24-core P/E grid, storage treemap/rings, staggered 6-row keyboard preview, gauges), in-process `NoopNvml` isolation (live NVML telemetry + dGPU culprits queried over `asusiusd` `ipc.sock` with `nvidia-smi` fallback and `idle-released` D3cold backoff), actionable `Ctrl+K` Command Palette (`13` executable quick actions + `Alt+1–9` page slots), live `CulpritsChanged` / `UpdatesChanged` / `ProfileChanged` IPC push sync, opt-in `--features qa` responsive audit (`63/63 PASS`), `--qa-screenshots` capture, and multi-sweep `SwapPss` leak soak harness (excluded from release binaries).
  - Restored full Updates backend (`asusius-sys/updates_runner.rs` + CLI `asusius updates check|apply`) executing APT/PackageKit D-Bus, Flatpak, fwupd, Snap, kernel/NVIDIA mismatch checks, `apt-get changelog` CVE/USN parsing, post-apply `verify` version diffing, daemon background schedule/notifications, `"Security updates only"` filter, and pre-update JSON manifest export.
  - Restored live Automation engine evaluation in `asusiusd`, multi-setting `ScenarioSnapshot` apply/restore, all 10 software keyboard effects × 41 parameters, uppercase `"CPU"`/`"GPU"` fan-curve editing, per-directory extension `gschemas.compiled` discovery, canonical `agent-audit.log`, shared `.desktop`/autostart `AppResolver` icons, SMT-deduped CPU `thermal_throttle` telemetry, NVMe sysfs/SMART health, residual Platform & Display battery wattage, and one-click JSON/Markdown redacted snapshot export on About.
- **Stage 5 Packaging & Version Integrity (`stage5_packaging_tests`, `parity_gates`)**: Automated zero-stub & zero-dead-CSS parity gates (`20/20` CSS classes wired), SemVer synchronization, AppStream/SVG glyph checks, WCAG dark/light contrast verification, and Bordeaux palette/archive tooling checks into Cargo tests (`2,442` Rust tests + `427` GJS assertions + `63` headless Mutter audit checks = `2,932` automated checks).

### Changed
- **Zero Python Runtime Dependency**: Retired `src/asusius/`, `pyproject.toml`, and legacy Python unit tests in favor of pure-Rust binaries (`asusius`, `asusius-gui`, `asusiusd`, `asusius-helper`) across `install.sh`, `.deb`, `.rpm`, Arch `PKGBUILD`, Nix `flake.nix`, and Flatpak.
- **PyPI (`0.3.4`) → Pure-Rust (`1.0.0`) Migration**: Previously installed Python/pip `asusius` packages should be uninstalled (`pip uninstall asusius`) before switching to native `1.0.0` binaries installed via `./install.sh` or distro packages (`asusius-mcp` remains a symlink/alias for `asusius mcp` with identical stdio JSON-RPC contracts).

### Fixed
- **Aura D-Bus Discovery & Readback (`asusius-sys`)**: Fixed `parse_introspect_nodes()` so root `<node>` and `<interface>` attributes no longer shadow `/xyz/ljones/aura/tuf`, cached the resolved object path with `CacheProperties::No`, added `get_kbd_rgb()` (`AllModeData` readback), `get_kbd_brightness()`, `set_kbd_brightness()`, and safe `audio`/`ambient` subprocess monitors (`kill_on_drop`, `PR_SET_PDEATHSIG`, process-group teardown).
- **Daemon RGB Parity, Reload & Idle CPU (`asusiusd`)**: Restored full 10-effect parity (`profile`, `accent`, `gradient`, `rainbow`, `temperature`, `cpu`, `night`, `audio`, `spectrum`, `ambient`) with nested `effects.params.<name>` lookup, notification flash overlay, `DaemonStatus.effects`, `AllModeData[0]` static-color preservation/restore, `SIGHUP` (`systemctl --user reload asusiusd`) + config watch + `IpcOp::Reload` instant wakeup, `brightness == 0` pause, and dynamic RGB loop throttling.
- **Root Helper Canonical LED Paths (`asusius-helper`, `helper.py`)**: Permitted canonical `sys/devices/platform/<drv>/leds/<led>/{brightness,kbd_rgb_mode,kbd_rgb_state}` sysfs paths alongside `sys/class/leds/...`.

## [0.4.0] - 2026-12-08

### Added
- **Rust Workspace & Core Crates**: Added Cargo workspace (`asusius-core`, `asusius-sys`, `asusius-helper`, `asusius-cli`, `asusiusd`) preserving full Python fallback parity and exact 24-tool MCP schema parity (`io.github.hamza-gouda1/asusius`).
- **Zero-Unsafe Root Helper**: Implemented `crates/asusius-helper` (`#![forbid(unsafe_code)]`) with `openat`/`O_NOFOLLOW`, `/sys` containment, leaf-name validation, and sibling firmware bounds checks matching `helper.py`.
- **Daemon & Versioned Unix IPC**: Added `asusiusd` with `flock`-locked `daemon.lock`, atomic `0600` `ipc.sock` (`SO_PEERCRED` UID check, v1 NDJSON request/event stream, bounded 64-event client channels), Smart Game Mode with atomic state restore, 60 Hz RGB effects, `PrepareForSleep` handling, and `status.json` fallback clients in Python and GNOME Shell GJS.
- **Diagnostics, Quirks, Scenarios & Culprits**: Added `data/quirks/models.json` DMI matching, `PowerScenario` switching with atomic restore (`asusius scenarios`), `PowerAnalytics` JSONL tracking (`asusius analytics`), dGPU wake-culprit scanner (`asusius culprits`), redacted hardware reports (`asusius doctor --hardware-report`), and 3 matching read-only MCP tools.
- **Updates & Maintenance**: Added per-item and per-repo update selection, concurrent APT repository HEAD/TLS pre-flight probing, 180s interactive `snapd` auth timeout handling, sanitized CVE/changelog inspection, and post-update run diffs.
- **Renderer & Multi-Distro Packaging**: Added Intel-only Vulkan/NGL renderer isolation (`ASUSIUS_RENDERER=intel-vulkan|intel-ngl`) alongside Debian `.deb`, RPM `.spec`, Arch `PKGBUILD`/`.SRCINFO`, Nix `flake.nix`, and Flatpak packaging definitions.

## [0.3.4] - 2026-12-08

### Fixed
- **Updates**: Parsed per-package APT/PackageKit download failures (`is not (yet) available` and `Failed to fetch`), excluded unreachable packages (and multi-arch siblings) for bounded retry so healthy updates still install, and attributed errors per package instead of stamping one repository failure across every item in the batch.
- **APT Metadata**: Retained third-party APT repository origins (`origin`/`label`/`site`) in `check_python_apt()` when `Release` metadata omits `Suite`/`Codename` (`pf.archive == ""`).

## [0.3.3] - 2026-12-07

### Added
- Added Official MCP Registry (`registry.modelcontextprotocol.io`) PyPI ownership verification metadata (`mcp-name`) in `README.md`.

## [0.3.2] - 2026-12-07

### Added
- `asusius --version` (`-V`) flag and read-only, home/user/serial-redacted `asusius doctor [--json]` diagnostic report for bug and hardware reports.
- Custom `1280x640` Open Graph social preview card (`docs/brand/social-preview.png`) and `<branding>` primary palette metadata in AppStream metainfo.

### Changed
- Synced the shared palette with Bordeaux GNOME: obsidian charcoal dark surfaces, crisp light-theme contrast, WCAG AA chart axis/empty-state contrast, dashed multi-series strokes, and high-contrast palette tokens.
- Consolidated workflow updates manually (removing `.github/dependabot.yml`), split release verification from publish permissions, expanded Ruff linting to `["E", "F", "UP"]`, and tightened wheel/packaging CI gates.
- Pruned 74 unreferenced PNGs in `docs/screenshots/`, losslessly stripped opaque alpha channels on kept PNGs (`9.23 MiB` -> `1.33 MiB`), and defaulted headless screenshot generators to `build/screenshots/`.

### Fixed
- **Effects & Daemon**: Avoided per-frame `fsync()` storms in `KbdWriter` and `status.json`, restored keyboard mode properly after notification flashes even without a base effect, wired `AmbientEffect` `boost` into `ScreenColourSource`, skipped GPU telemetry for CPU-only temperature effects, and exited `watch_upower` `GLib.MainLoop` cleanly on stop.
- **Agent & MCP**: Fixed `agent-notify` startup deadlock (`_lock` held across `ready.set()`), fail-closed backward clock jumps in approvals, gated and rate-limited `prompts/get` and `asusius://docs/safety`, sanitized `rules[].trigger.names[]`, propagated `withheld_fields`, and bounded `since` digits.
- **Backends, Telemetry & Updates**: Mapped `asusd` profile `3 -> Quiet`, added thread locks and PPD/UPower `PowerProfiles` fallback, validated `MinValue`/`MaxValue`/`ScalarIncrement`/`PossibleValues` and sysfs bool/int inputs, hardened `dGPU` sleep guards and 30s idle backoff, added USB-C PD detection, guarded zypper XML entity expansion / `Content-Length` / apt globs / Flatpak refs, and expanded critical systemd unit protection.
- **UI & Extension**: Fixed broken `DaemonClient` import in `DashboardPage` onboarding, cached `theme_accent` off per-frame preview ticks, wired live keyboard hardware preview updates, fixed VRR mode matching and missing symbolic icons, added destructive confirmation when stopping `asusiusd`, fixed horizontal workspace drags, GNOME 45 `actor-added` fallback, inverted drag settle duration, and `Extension.disable()` cleanup.
- **Packaging & Installer**: Aligned Arch `PKGBUILD` helper path to `/usr/lib/asusius/asusius-helper` with matching polkit policy rewrite, added `post_remove` and accurate `optdepends`, refined `is_gnome_desktop` token parsing (excluding Budgie), switched `is_ours` to `grep -Fq`, and disabled managed extension on uninstall.

## [0.3.1] - 2026-11-22

### Added
- Sticky telemetry formatters (`fmt.sticky_bytes`, `fmt.sticky_rate`) with hysteresis to
  prevent unit churn on oscillating readouts.
- Keyboard navigation (`Left`/`Right`/`Home`/`End`/`Escape`), hairline cursor, and accessible
  labels in the UPower battery `HistoryChart`.
- Bounded-timeout D-Bus helper (`dbusutil.connect_bus_sync`) and read-only backend write
  validation (`validate_write`) on `--dry-run`.
- GNOME 49 runtime feature detection in the Quick Settings extension.
- GitHub Actions hardening: workflow `concurrency`, Python 3.13 pure-Python CI job, push/PR
  `--quick` UI QA gating, pre-release Ruff + unit test gates, and build provenance attestation.

### Changed
- Expanded `[tool.ruff.lint]` to `select = ["E", "F"]` across `src`, `tests`, and `tools`.
- Consolidated process table column definitions and header tooltips into `process_rows.py`,
  preserved parked monitor page state across 30 s rebuilds, and cached CPU `scaling_governor`
  off the GTK main thread.
- Updated `CONTRIBUTING.md`, `docs/ARCHITECTURE.md`, `docs/UI.md`, and `docs/RELEASE_CHECKS.md`.

### Fixed
- Pre-threshold rounding in telemetry and update formatters (`fmt.bytes_`, `fmt.rate`,
  `fmt.bits`, `fmt.mhz`, `fmt.count`, `fmt.hours`, `human_size`, `fmt_speed`).
- Fan-key collisions (`"CPU Fan"` vs `"CPU Opt"`) in `sensors.py`, `CoreGrid` `°F` per-core
  temperatures, and Battery range-chip toggle guard.
- `nvidia-smi` rate-limited ring gaps and idle heuristics, update scheduler lock contention and
  private `0o700`/`0o600` lockfiles, silent daemon scheduler exceptions, proc/sysfs/network/MCP
  edge cases, treemap hover overriding keyboard focus, and UI singular/plural copy.

## [0.3.0] - 2026-11-17

### Added
- Storage disk usage analyzer with cancellable scans, treemap and rings views,
  folder navigation, largest files, drive IOPS, latency, and hardware details.
- CPU cache topology and governor/EPP policy groups, separate zram counters,
  and PCIe link and video-engine readings where the GPU exposes them.
- Grouped running apps and an on-demand process tree with live process details,
  command copying, identity-checked stop actions, and priority controls.
- UPower battery, UPS and peripheral inventory, per-device charge and power
  history, and local voltage history with bounded storage.
- Memory usage and breakdown history, pressure and swap activity, pinned samples,
  and an optional app memory panel with comparable growth readings.

### Changed
- Monitor charts use denser grids and more of the available plotting space.
- Process trees expand on demand to reduce retained widget memory.
- Fake hardware and UI QA cover populated disk scans, battery histories,
  missing devices, and RAM and app memory scenarios.

### Fixed
- Touchpad speed stays stable when scrolling or refreshing settings.
- Nested disk map labels, chart scales, compact page titles and narrow controls
  remain readable. Preference headings and keyboard effect names wrap at 360 px.
- Asusius appears in running apps regardless of its launcher.
- Unreadable GPU runtime status prevents an NVIDIA probe, and RAPL power readings
  handle counter wraparound.
- Memory rates reset across gaps, app growth uses comparable readings, and desktop
  application indexing runs on the GTK thread.
- Package-update filename matching avoids polynomial regular-expression backtracking.

### Validation scope
- Hardware validation remains limited to one ASUS TUF F16 FX608JHR on Ubuntu 24.04
  with GNOME Wayland. Other laptop models and authenticated package and firmware
  update transactions need independent validation.

## [0.2.1] - 2026-11-14

### Added
- Brand assets: refreshed application icon, GNOME symbolic icon
  (`io.github.hamzagouda.Asusius-symbolic.svg`), and dark/light README hero headers.
- Upfront runtime dependency checks in `install.sh` (`python3 >= 3.12`, GTK 4,
  libadwaita, PangoCairo, `glib-compile-schemas`) with per-distro package install hints.
- Packaging and CI gates for desktop/AppStream validation, wheel/sdist build checks,
  and version synchronization across package metadata, AppStream, Arch `PKGBUILD`,
  and `asusius.__version__`.
- Optional `[qa]` extra in `pyproject.toml` (including `Pillow`) and Arch `asusius.install`
  post-install setup instructions.

### Changed
- **Safer keybind defaults**: `install.sh` no longer binds `XF86AudioMicMute` or the
  Copilot key unless `--with-mic-key` or `--with-copilot-key` is passed explicitly.
- GNOME Shell extension installation checks the active desktop environment, attempts
  `gnome-extensions enable` when already registered, and gives explicit Wayland re-login
  guidance instead of silently skipping missing schema compilers.
- Arch `PKGBUILD` moves `asusctl` to `optdepends` alongside `gst-plugins-base`,
  `gst-python`, `playerctl`, and `python-numpy`.
- Expanded GNOME Shell compatibility metadata and refreshed documentation for hardware
  compatibility, agent grants, and release verification.

### Fixed
- `asusius-gui` wrapper now executes `python3 -m asusius.ui "$@"` cleanly instead of
  running `-c` (fixing `sys.argv[0]` / process metadata).
- `install.sh` substitutes the chosen `--bin-dir` into `asusiusd.service`, excludes
  `.mimosa`/`__pycache__` when copying sources, guards `systemctl --user` in
  non-systemd/container environments, installs symbolic icons cleanly, and warns on
  leftover elevated helpers during `--uninstall`.
- `pyproject.toml` bundles UI SVG icon assets in package data; CI avoids PEP 668
  `--user` pip failures on Ubuntu 24.04 and handles fork PR checkouts gracefully.

## [0.2.0] - 2026-11-12

### Changed
- The touchpad gesture for play/pause media is now a four-finger tap; it replaces the
  hold-and-release gesture from 0.1.2.

### Added
- Media next/previous song actions are available as touchpad gestures.
- GNOME's Night Light tile is hidden while the Quick Settings extension runs, next to
  the Power Mode tile it already hides.

### Fixed
- The snap update check is resilient: a snapd failure no longer breaks the update flow.

### Rebrand — TUF Control is now Asusius
- Full rename of the project, binaries, service, extension and paths:
  `tuf-control`/`tuf-control-gui`/`tuf-controld`/`tuf-control-mcp` →
  `asusius`/`asusius-gui`/`asusiusd`/`asusius-mcp`;
  `tuf-controld.service` → `asusiusd.service`;
  `tuf-control-quick@hamza-gouda` → `asusius-quick@hamza-gouda`;
  `~/.local/share/tuf-control` → `~/.local/share/asusius`;
  `~/.local/state/tuf-control` → `~/.local/state/asusius`.
- Migration: the installer writes only the new names; TUF Control 0.1.x files are not
  removed automatically. Uninstall the old version first (`./install.sh --uninstall`
  from a 0.1.x checkout) or remove the old launchers in `~/.local/bin`, the old
  extension folder and `~/.config/systemd/user/tuf-controld.service` by hand. Data
  under `~/.local/state/tuf-control` is not migrated; copy it to
  `~/.local/state/asusius` to keep update history and backups.

## [0.1.2] - 2026-11-07

- Keep the MCP session open after malformed input and restrict approval polling to
  the server session that requested it.
- Use three fingers down to show the desktop and up to restore the previous window.
  An up swipe still opens GNOME Overview when there are no tucked windows.
- Tuck windows toward the bottom of their monitor and restore them along the same
  path. Both directions follow the touchpad until release, and switching workspaces
  clears the preview without pulling focus back to the previous workspace.
- Track finger movement directly in the desktop toggle and previous/next app previews.
  Restore window transforms before the overview opens, and add four-finger volume
  swipes and hold-and-release play/pause.


## [0.1.1] - 2026-11-04

### Fixed
- Bind approvals to server sessions and show launcher identity; protect important audit
  history from routine-call floods and validate sysfs writes against the opened attribute.
- Restore original keyboard lighting after crashes and refresh capabilities when services
  appear after startup. Protect thermal services and pause unreadable GPU telemetry.
- Retry failed update notifications, eliminate click-watch busy polling, bound package
  diagnostics and firmware transfers, and preserve complete firmware device identities.
- Confirm rule deletion and shared-service stops; improve fan-editor accessibility,
  startup-page diagnostics, background-check controls and process-column explanations.
- Generate shared app colours from Bordeaux tokens and keep state and token files private.
- Preserve shortcut backup and schema detection when settings listings are streamed.

### Added
- Full scheduled UI QA, source archive/checksum automation, pinned installation instructions,
  AppStream screenshots and fixture coverage for the primary package resolver.

## [0.1.0] - 2026-11-02

### Added
- Touchpad & gestures: a Control page for the touchpad (on/off with the
  turn-off-when-a-mouse-is-connected option, tap to click, natural scrolling, speed slider
  with a 700 ms debounce, click method) and for the Quick Settings extension's touchpad
  gestures: a swipe or pinch completed on the stage runs the action it is bound to (overview,
  app grid, show desktop, window switch, workspace switch, launch an app) and every event is
  propagated, so GNOME keeps its own 3-finger gestures; bindings are read per gesture, so a
  change applies live. Gestures default to off (`gesture-enabled` false, every binding
  `none`); the extension (GNOME Shell 46, Wayland) must be installed and enabled for them to
  act, and the page says so when it is not.
- Updates: every apply is verified against the installed versions afterwards (dpkg-query,
  snapd, flatpak, fwupd) and reported per item — Installed, Installs on restart, Still
  pending with the reason, Failed with the backend's error; "Updates installed" is never
  claimed while versions did not move ("6 of 7 installed, 1 still pending" instead).
- Updates: kept-back packages say why in plain language (new packages a plain upgrade never
  installs, a dpkg hold, a held dependency, Ubuntu's phased rollout, a dependency conflict)
  with the exact terminal command; the fixable case gets an "Install with dependencies"
  action (PackageKit InstallPackages of the simulation's new packages) behind a confirmation
  that lists every package. Nothing is ever removed and held packages are never touched.
- Updates: a live progress panel while updates install — per service phase, progress bar,
  current package, speed and time remaining (PackageKit signals, snapd change polling, the
  fwupd download), a scrolling log, elapsed time, a waiting-for-authentication state and
  Cancel where the backend allows it. A worker thread feeds it at 4 fps; the window never
  freezes.
- Updates: a persistent history at `~/.local/state/tuf-control/updates-history.jsonl` (0600,
  rotated at 1 MiB) with per-item verified results; a History section on the page (source
  filter, since-yesterday summary), `tuf-control updates history [--since 7d] [--json]`, a
  read-only `get_update_history` agent tool, and "detected" entries for updates installed
  outside this app.
- Updates: the desktop notification from the background check now opens the app on the
  Updates page when clicked (a `default` notification action; `tuf-control-gui --page KEY`
  and a matching desktop action were added).
- Quick Settings: the extension hides GNOME's built-in Power Mode tile while it runs —
  our Power Mode tile switches the same platform profile through asusd (with
  power-profiles-daemon as fallback), so the shell's own one is redundant. Matched by
  the tile's GObject class name (GNOME 46's is PowerProfilesToggle), restored when the
  extension is disabled. A switch on the Touchpad & gestures page brings the system
  tile back; disabling the extension restores it.
- Touchpad gestures actually fire: Mutter 14 names the finger-count getter
  `get_touchpad_gesture_finger_count` (the engine called a getter that does not exist,
  so every gesture threw before it could run), and the swipe threshold now matches the
  hardware — measured on the FX608JHR, a natural three-finger swipe accumulates ~73 px,
  so the floor is 50 px with 1.4× axis dominance (was 120 px / 1.5×, which no real
  swipe reached). Gestures log to the journal (`[asusius-gesture]`) so a miss says why.
  "Show desktop" is a toggle: the app that was focused when everything minimised is
  remembered, and the next three-finger swipe down — on the desktop, or while the
  overview is up (the shell closes it, this restores the app) — restores the windows that were visible on that workspace.
  A three-finger swipe down in the overview only toggles when Show desktop did the
  minimising; otherwise the shell keeps its own gesture.
- `install.sh` installs and enables `tuf-controld` (the per-user automation and
  keyboard-effects daemon, previously not wired up: after a restart, software keyboard
  effects and automation rules did not come back and background update checks only ran
  while the app was open). `--no-daemon` skips it; `--uninstall` stops and removes it.
  `TUF_CONTROL_NO_SYSTEMD=1` installs the unit without touching the user manager (used
  by the test harness).
- Quick Settings extension: an OSD names the new performance profile (Quiet / Balanced /
  Performance) when it changes outside the menu, e.g. Fn+F5 through asusd, with the
  power-profiles-daemon fallback too. Not for the startup value; bursts within 300 ms show only
  the last. `ProfileAnnouncer` in `profiles.js`, tested with a fake clock and enable/disable cycles.
- `install.sh`: when the Focus Keys extension (bordeaux-gnome) is installed and enabled, the
  Armoury keys (XF86Launch3, XF86Launch1) and the Copilot key go into its `bindings` (merged,
  recorded, removed again by `--uninstall`) so a press raises the open window instead of a
  "TUF Control is ready" notification. An earlier install is migrated: our TUF Control and
  Claude custom shortcuts and the retargeted XF86Launch1 one are removed; `takeover.tsv` is kept
  and `--uninstall` puts the original Armoury shortcut back in the list. `--no-focus-keys` keeps
  custom shortcuts. The mic key stays a custom shortcut.
- System monitor: `tuf_control.telemetry` (/proc, /sys, NVML via ctypes; one sampler, ring
  buffers), a new Dashboard with live cards, and Processes, Processor, Memory, NVIDIA graphics,
  Intel graphics, Fans & temps, Storage and Network pages. Pages build on first visit; Cairo
  renderer by default. 107 MB RSS / 1.2 % CPU idle on the Dashboard (docs/PERFORMANCE.md).
- `tests/hardware/validate_telemetry.py` (read-only cross-check against top, free, sensors,
  nvidia-smi, upower, sysfs) and `tests/ui/measure.py` (RSS and idle CPU, headless).
- `install.sh`: GNOME custom shortcut "TUF Control" (XF86Launch3, the Armoury Crate key) that opens
  or raises the app; appended to existing custom shortcuts, removed alone by `--uninstall`;
  `--no-hotkey`, `--hotkey=KEYSYM`.
- GNOME Shell 46 Quick Settings extension `tuf-control-quick@hamza-gouda`: Performance toggle
  with a Quiet / Balanced / Performance submenu, asusd with power-profiles-daemon fallback,
  GPU mode and charge limit readouts, "Open TUF Control".
- Polkit helper (`src/tuf_control/helper.py`, installed as `/usr/libexec/tuf-control-helper`) and
  policy `io.github.hamzagouda.tuf-control`: allow-listed sysfs writes only, validated against
  firmware bounds. The sysfs backend uses it only after a direct write fails with EACCES.
- `install.sh` / `uninstall.sh`: user-level install into `~/.local`, `--dry-run`, `--uninstall`,
  backups, `--system` prints (never runs) the sudo commands. `tests/test_install.sh`.
- README with comparison table, safety model and architecture; `docs/INSTALL.md`; CI workflow.

### Fixed
- Installer preserves original package, extension, icon, metadata and daemon files across
  repeated installs, restores previous service state, and retains the Updates desktop action.
- Gesture pinch recognition uses Clutter's cumulative scale; show-desktop restores the exact
  active-workspace window set and disconnects handlers when disabled.
- D-Bus backend, verified against asusd 6.3.5 by read-only introspection:
  `ResetProfileCurves` does not exist, the method is `SetCurvesToDefaults`;
  `SetFanCurve` takes `(u, (s, (yyyyyyyy), (yyyyyyyy), b))`, not byte arrays;
  aura `LedModeData` is `(uu(yyy)(yyy)ss)` with speed/direction as names, not integers.

- Core models, D-Bus / sysfs / asusctl backends, controller, CLI and GTK 4 / Libadwaita UI.
