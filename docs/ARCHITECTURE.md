# Architecture

Asusius `v1.5.8` is a pure-Rust six-crate Cargo workspace paired with a GNOME Shell Quick
Settings GJS extension (zero Python runtime dependency).

## Workspace Crates

1. `crates/asusius-core`: pure domain models (`Profile`, `PowerLimit`, `FanCurve`, `GpuMode`,
   `BatteryHealth`, `PowerScenario`, `AnalyticsStore`, `DmiQuirks` from `data/quirks/models.json`),
   firmware bounds validation, sanitization, v1 NDJSON IPC frames, and the 24-tool MCP schema catalog.
2. `crates/asusius-sys`: direct `/sys`/`ASUSIUS_FAKE_ROOT` sysfs backend (primary on 6.12+
   kernels) plus `zbus` system D-Bus client (`cardwire` primary / legacy `supergfxd` fallback,
   `power-profiles-daemon`, `systemd1`, `UPower`, `PackageKit`, `fwupd`, and optional `asusd`), D3cold-safe `libloading` NVML sampler + `NoopNvml`
   isolation + dGPU wake-culprit detector, parallel `/proc` `ProcessWalker`, zero-thread
   arena-backed disk scanner, passive read-only `evdev` touchpad gesture observer, and
   `snapd`/APT pre-flight readers.
3. `crates/asusius-helper`: zero-`unsafe` (`#![forbid(unsafe_code)]`) static polkit root
   helper using `openat`/`O_NOFOLLOW`, leaf-name equality, canonicalized platform hwmon
   (`asus_custom_fan_curve` / `asus` enable), `platform-profile-<N>` class,
   `throttle_thermal_policy`, platform LED, virtual `asus-armoury`, and ACPI `BAT*` validation,
   parent-dirfd sibling bounds checks, and strict ASCII digit parsing.
4. `crates/asusius-cli`: `<1 ms` `--version` CLI + `doctor --hardware-report` + JSON-RPC stdio
   MCP server (`asusius mcp` / `asusius-mcp` alias).
5. `crates/asusiusd`: async Tokio daemon running Smart Game Mode (atomic persistent snapshot
   and restore on exit/`SIGTERM`/`PrepareForSleep`), full 10-effect software/hardware Aura RGB
   engine with `SIGHUP` + config hot-reload, power analytics logging, update scheduler, and local
   Unix socket server (`ipc.sock`).
6. `crates/asusius-gui`: `#![forbid(unsafe_code)]` GTK 4 (`gtk4-rs`) + Libadwaita (`libadwaita-rs`)
   control centre with 21 native pages, 7 custom Cairo widgets, `NoopNvml` dGPU isolation (culprits
   fetched over `ipc.sock`), low-memory allocator tuning, and opt-in `--features qa` headless audit
   and multi-sweep leak soak harness (excluded from release binaries).

## Backend order

For GPU mode switching, Asusius probes `org.opengamingcollective.cardwire` first (instant
rebootless switching via eBPF LSM) and falls back to legacy `org.supergfxctl.Daemon`
(`supergfxd`) only when `cardwire` is absent. Reboot-time GPU MUX (`gpu_mux_mode`) and
`dgpu_disable` are controlled directly via `asus-armoury` in `/sys`.

For all kernel-exposed ASUS controls (performance profiles via `platform_profile` /
`platform-profile-<N>` / `throttle_thermal_policy`, 8-point `asus_custom_fan_curve` fan curves,
TUF `kbd_rgb_*` lighting & brightness, battery `charge_control_end_threshold`, and `asus-armoury`
attributes), **direct `/sys` (plus `asusius-helper` on `EACCES`) is primary**. `asusd` is strictly
optional as a fallback for older kernels or USB HID hardware (ROG per-key RGB, AniMe Matrix,
Slash Lighting), and can be bypassed explicitly with `ASUSIUS_DISABLE_ASUSD=1`.

When `asusd` is absent (or disabled via `ASUSIUS_DISABLE_ASUSD=1`), `asusiusd` restores persisted
hardware settings from `$XDG_STATE_HOME/asusius/hardware-state.json` on startup and
`PrepareForSleep(false)` resume, skipping unchanged knobs (avoiding spurious `pending_reboot`
flags) and skipping restoration whenever `asusd` is active so the two never fight.

When `ASUSIUS_FAKE_ROOT` or `ASUSIUS_FAKE_WORLD=1` is set only the fake backend is constructed, so
real hardware, D-Bus, and `asusctl` are never touched.

## Privilege model

Reads need no privileges. Writes try direct `/sys` writes first (handling user-writable nodes
with zero elevation) and report `PrivilegeRequired` on `EACCES`. Interactive GUI and CLI flows
invoke `/usr/libexec/asusius-helper` through `pkexec` (`auth_admin_keep`) when `asusd` is absent
or disabled; when the user explicitly opts into `asusd`, optional D-Bus writes remain available.

The shipped `asusiusd` user unit keeps `NoNewPrivileges=yes`. Direct sysfs writes succeed when
writable; root-only writes that cannot elevate under `NoNewPrivileges=yes` are recorded cleanly
as deferred without failing startup or calling `pkexec`.

### Unix socket IPC (`ipc.sock`, `v: 1`)

- Directory `$XDG_RUNTIME_DIR/asusius/` is mode `0700`. The daemon acquires an exclusive
  `flock` on `daemon.lock` **before** unlinking any stale `ipc.sock`, binds inside an atomic
  `0700` staging directory, sets `0600` permissions, and `rename`s into place.
- Peer credentials are verified on every connection via kernel `SO_PEERCRED` (caller UID must
  match daemon real UID). Request lines are bounded at `64 KiB`, responses/events at `1 MiB`,
  and subscriber channels at `64` buffered frames with slow-reader eviction.
- Clients (`asusius watch`, `asusius-gui`, and `extension/asusius-quick@hamza-gouda/ipc.js`)
  use exponential-backoff reconnection and fall back cleanly to `status.json` when the socket
  is unavailable.
