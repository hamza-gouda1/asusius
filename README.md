<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/brand/asusius-hero-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="docs/brand/asusius-hero-light.svg">
    <img src="docs/brand/asusius-hero-dark.svg" alt="Asusius" width="560">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/hamza-gouda1/asusius/actions/workflows/ci.yml"><img src="https://github.com/hamza-gouda1/asusius/actions/workflows/ci.yml/badge.svg" alt="ci"></a>
  <a href="https://github.com/hamza-gouda1/asusius/actions/workflows/codeql.yml"><img src="https://github.com/hamza-gouda1/asusius/actions/workflows/codeql.yml/badge.svg" alt="CodeQL"></a>
  <a href="https://github.com/hamza-gouda1/asusius/releases/latest"><img src="https://img.shields.io/github/v/release/hamza-gouda1/asusius" alt="Release"></a>
  <img src="https://img.shields.io/badge/Rust-1.89+-dea584" alt="Rust 1.89+">
  <img src="https://img.shields.io/badge/GTK%204-Libadwaita-4a86cf" alt="GTK 4 + Libadwaita">
  <a href="https://mcpservers.org/servers/hamza-gouda1/asusius"><img src="https://mcpservers.org/badge.svg" alt="Listed on mcpservers.org" height="20"></a>
  <img src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue" alt="License">
</p>

A pure-Rust control app for ASUS TUF and ROG laptops on Linux: performance profile, power
limits, fan curves, GPU mode, battery charge limit, keyboard lighting and display options,
in a GTK 4 / Libadwaita interface (`asusius-gui`), a CLI & MCP server (`asusius`), a
low-memory daemon (`asusiusd`), and a GNOME Quick Settings toggle.

<p align="center">
  <img src="docs/screenshots/dashboard-dark.png" alt="Dashboard" width="48%">
  <img src="docs/screenshots/performance-dark.png" alt="Performance" width="48%">
</p>

[Two-minute hardware-free quickstart](docs/QUICKSTART.md) · [Animated app walkthrough](docs/demo/quickstart.gif)

## Features

- **Performance**: Quiet / Balanced / Performance profile; PPT power limits when the
  firmware exposes them.
- **Fans**: 8-point curve per fan and profile (drag or arrow keys), apply / revert / factory reset.
- **Graphics**: Integrated / Hybrid / Ultimate through supergfxd, with the pending-restart state.
- **Battery**: charge limit 20-100 %, one-shot full charge, health.
- **Keyboard**: brightness, hardware effects and daemon-driven software effects with a live preview.
- **Display**: refresh rate (with Undo), panel overdrive.
- **Touchpad & gestures**: touchpad switches, speed and click method; swipe and pinch
  bindings that run through the Quick Settings extension ([GESTURES.md](docs/GESTURES.md)).
- **Monitor & Power Analytics**: a dashboard of live cards and detail pages for processes/apps
  (with End task), per-core CPU, memory, both GPUs, dGPU wake-culprit detection (`asusius culprits`),
  power scenarios (`asusius scenarios`), battery power analytics (`asusius analytics`), storage
  and network. Telemetry is checked against `top`, `free`, `sensors`, `nvidia-smi` and `upower`
  ([PERFORMANCE.md](docs/PERFORMANCE.md)). The dGPU is never woken to read sensors, and per-core CPU
  thermal throttling plus NVMe sysfs/SMART health are tracked natively.
  Measured release Rust CLI startup on FX608JHR (`0.78 ms` `--version`, `8.58 ms` `status --json`),
  idle `asusiusd` (`~2.3 MiB` PSS), and zero-`libnvidia` `asusius-gui` (~`77 MiB` RSS / `~41 MiB` PSS /
  `0.00 MiB` `SwapPss`).
- **Updates & Snapshots**: checks apt (with ~3 s concurrent HEAD/TLS repository pre-flight and per-package
  selection), dnf/dnf5, pacman, zypper inspection, snap (180 s interactive polkit auth timeout),
  Flatpak and firmware via GUI or `asusius updates check|apply`, with `"Security updates only"`
  filtering, CVE/changelog inspection, pre-update JSON manifest export, and post-update version verification.
- **Command Palette & Export**: `Ctrl+K` jumps to any of the 21 pages or runs 13 quick actions
  (`quiet`, `balanced`, `performance`, `charge 80`, `check updates`, `scan culprits`, `copy diagnostics`,
  Game Mode, temperature/theme toggles), `Alt+1–9` jumps to Monitor pages, and About exports one-click
  anonymized JSON/Markdown system snapshots.
- **Services**: start/stop/restart and enable/disable user and system services, with core units
  protected and systemd's own polkit prompt for system ones.
- **CLI**: `asusius status | profile | limit | battery ...`, `--json`, `--dry-run` on every write.
- **Agent access**: an MCP server (`asusius mcp`) and JSON CLI for agents and scripts.
  Read-only by default; every change is a dry run until you approve it. See below.
- **Quick Settings**: a "Performance" toggle with a profile submenu, GPU mode and charge limit
  readouts. Follows the shell theme.

<p align="center">
  <img src="docs/screenshots/fans-dark.png" alt="Fan curves" width="32%">
  <img src="docs/screenshots/gpu-dark.png" alt="Graphics" width="32%">
  <img src="docs/screenshots/battery-dark.png" alt="Battery" width="32%">
</p>

Hardware-free fake mode can be launched directly with `ASUSIUS_FAKE_WORLD=1 asusius-gui`.

## Comparison

Armoury Crate and G-Helper are Windows programs; this table compares what each offers, not a
drop-in replacement. "Partial" means present but narrower than the original.

| | Armoury Crate (Windows) | G-Helper (Windows) | Asusius (Linux) |
| --- | --- | --- | --- |
| Performance profiles | yes | yes | yes |
| PPT power limits | yes | yes | yes, if firmware exposes them (see limitations) |
| Fan curves | yes | yes | yes |
| GPU mode (Eco / Standard / Ultimate) | yes | yes | yes, via supergfxd |
| Charge limit | yes | yes | yes |
| Keyboard RGB effects | yes (Aura Sync) | yes | partial: single-zone hardware effects plus software effects run by asusiusd; no per-key RGB |
| Automation | Scenario profiles (model dependent) | AC/battery profile, GPU and display rules | Rules for AC/battery, app launches, time windows and profile changes (run by the optional asusiusd daemon) |
| Background operation | ASUS services; footprint not compared here | Single executable; footprint not compared here | Optional asusiusd user service for rules, software effects and update checks; installed by default, skip with --no-daemon |
| Open source | no | yes | yes (GPL-3.0-or-later) |
| Runs on Linux | no | no | yes |

Comparison sources checked 2026-11-01: [G-Helper README](https://github.com/seerge/g-helper) and
[ASUS Armoury Crate documentation](https://www.asus.com/support/faq/1043747/).
Features and firmware support vary by model; this is not a full parity claim.

## Hardware compatibility

Only one model has been tested by the author. The other rows are what the design expects, not results.
Run `asusius capabilities --json` on your laptop and open a
[hardware report](https://github.com/hamza-gouda1/asusius/issues/new?template=hardware_report.yml)
so this table can be filled in with real results.

| Model | Status | Notes |
| :--- | :--- | :--- |
| TUF Gaming F16 FX608JHR | Tested | Power limits unavailable (missing kernel table entry); everything else works |
| Other TUF / ROG laptops with asusd | Untested | Expected to work where `asusd` and `supergfxd` expose the same D-Bus interfaces |
| ASUS laptops via kernel sysfs (without `asusd`) | Partial (experimental) | `platform_profile`, battery charge threshold, and supported `asus-armoury`/`asus::kbd_backlight` controls can work directly or via the optional polkit helper; full multi-point fan curves and Aura modes rely on `asusd` |
| Generic Linux laptops (non-ASUS / no `asusd`) | Partial (Monitor, Updates, Services, Gestures) | CPU/memory/GPU/storage/network monitoring, process control, system/user services, updates, and GNOME touchpad gestures work without ASUS hardware; ASUS profile/fan/RGB/charge-limit controls remain unavailable or fall back to standard `platform_profile`/PPD |

## Limitations

- **Power limits require support for the model in the kernel driver.** On the tested FX608JHR,
  PPT attributes read ENODEV and asusd reports -1, consistent with a missing power-limit table
  entry. Sliders remain hidden when real bounds are unavailable. `EnablePptGroup` is a separate
  per-profile tuning switch; enabling it cannot supply missing kernel bounds.
  The draft upstream request for the FX608JHR is in
  [docs/upstream/FX608JHR-power-limits.md](docs/upstream/FX608JHR-power-limits.md).
- Fan curves exist only for fans the firmware lists; through plain sysfs only the active profile's
  curve can be edited.
- Keyboard: per-key RGB is not supported. Hardware effects are single-zone, and the software effects
  work by writing one colour to the whole keyboard a few times a second (asusiusd).
- Keyboard (TUF): hardware Breathe shows only one colour (asusd keeps Colour 2, but it never reaches
  the keys), so the app's "Two colours" switch drives the software two-colour gradient
  (Gradient breathing) instead.
- GPU mode changes need a log-out or reboot; supergfxd decides, the app only shows the required action.
- The D-Bus names and signatures were checked read-only against asusd 6.3.5 and supergfxd; the write
  paths have been tested with a recording transport and a fake sysfs tree, not exercised on every
  model. Daemons were introspected on one TUF laptop only.
- Tested on one machine only: ASUS TUF F16 FX608JHR on Ubuntu 24.04, GNOME Wayland; other models and
  X11 sessions are untested.
- Real PackageKit, snap, Flatpak and fwupd installations have not been exercised in this
  development; tests simulate transactions and verify installed-version results. Firmware
  pending a restart is reported separately from a confirmed installed version.
- The GUI and Shell integration target Wayland; X11 is untested.
- Hardware-tested on GNOME Shell 46 (Ubuntu 24.04); the Quick Settings extension targets GNOME Shell 45–49.

## Install

Try the released GUI with simulated data first: [two-minute hardware-free quickstart](docs/QUICKSTART.md).

    git clone --branch main --depth 1 https://github.com/hamza-gouda1/asusius.git
    cd asusius
    ./install.sh --dry-run
    ./install.sh      # builds and installs Rust release binaries cleanly under ~/.local
    # On Wayland, log out and back in first if GNOME Shell does not list the new extension yet:
    gnome-extensions enable asusius-quick@hamza-gouda

Install instructions pin the tested release tag. Contributors can clone `main` with
`git clone --branch main https://github.com/hamza-gouda1/asusius.git`; see [CONTRIBUTING.md](CONTRIBUTING.md).

Distro packaging definitions live under `packaging/deb/`, `packaging/rpm/asusius.spec`,
`packaging/arch/PKGBUILD`, `flake.nix`, and `packaging/flatpak/`. See [docs/INSTALL.md](docs/INSTALL.md)
for prerequisite packages across Ubuntu/Debian, Fedora, Arch Linux and openSUSE. `./install.sh` checks required GTK 4 / Libadwaita / Cargo
dependencies upfront, installs at user level under `~/.local` with no root and no downloads,
and prints the optional root-only polkit helper commands with `./install.sh --system`.

### Migrating from PyPI (`0.3.4`) to Pure Rust (`v1.0.0`)

As of `v1.0.0`, Asusius has retired its Python package (`pyproject.toml` / `src/asusius/`) and runs natively with zero Python runtime dependency. If you previously installed `0.3.4` via `pip`:

    pip uninstall asusius
    ./install.sh --system   # or install a native .deb / .rpm / AUR / Nix / Flatpak package

`asusius-mcp` remains available as a launcher/symlink to `asusius mcp` with identical stdio JSON-RPC contracts and ownership metadata.

By default, the installer binds the Armoury Crate key (`XF86Launch3`) to Asusius (and
retargets an existing `XF86Launch1` shortcut only if it still points to the retired
`asus-control` app). Your microphone mute key (`XF86AudioMicMute`) and Copilot key are left
untouched unless you explicitly opt in with `--with-mic-key` or `--with-copilot-key`. With
the Focus Keys extension from bordeaux-gnome installed and enabled, app shortcuts go into
its shortcut list instead, so a second press raises the open window instead of showing an
"Asusius is ready" notification; without it they are standard GNOME custom shortcuts. Skip
hotkeys with `--no-hotkey`, or pick another key with `--hotkey=KEYSYM`. The Quick Settings
extension also shows the new profile in an OSD when Fn+F5 changes it. Details in
[docs/INSTALL.md](docs/INSTALL.md).

## Usage

    asusius status
    asusius doctor
    asusius --version
    asusius profile set quiet --dry-run
    asusius battery limit 80
    asusius-gui

Development without hardware: `ASUSIUS_FAKE_ROOT=/tmp/tree asusius status` (see
[docs/UI.md](docs/UI.md)).

## Agent access

Agents use the app through a protocol instead of a window. `asusius mcp` is a Model
Context Protocol server (JSON-RPC over stdio, standard library only) with read tools
(status, telemetry, processes, fan curves, battery health, automation rules, "why is this
unavailable"), write tools for profile, charge limit and keyboard, and high-risk tools for
fan curves, GPU mode, power limits and restoring defaults.

    asusius mcp --print-config          # client config snippet
    asusius agent grant control-basic   # allow change requests (each one approved by you)
    asusius agent pending | approve ID | deny ID | audit | revoke

- Read-only by default; only you raise the level (Agent access page or `agent grant`).
- Writes are dry runs unless `dry_run: false` **and** you approved: once per call, or with a
  time-boxed grant (`--for 1h`) for the basic tools. High-risk tools are off until you enable
  them and always ask per call.
- Hardware bounds enforced through the same Controller, rate limits, strict schemas with no
  path or command parameters, untrusted process names cleaned and marked, an audit log,
  and a kill switch (`asusius agent revoke`, **Revoke all** on the page).

<p align="center">
  <img src="docs/screenshots/agent-access-dark.png" alt="Agent access" width="60%">
</p>

Tools, safety model, threat model and an example session: [docs/AGENT_API.md](docs/AGENT_API.md).

[![Asusius — listed on Serverdex](https://serverdex.io/brand/badge.svg)](https://serverdex.io/server/io-github-hamza-gouda1-asusius?utm_source=badge)

## Architecture

```
 GTK 4 app (asusius-gui)  |  Rust CLI/MCP (asusius)  |  GNOME Quick Settings extension
   (NoopNvml + Cairo)     |                          |    (ipc.sock v1 NDJSON + D-Bus)
           |              +------------+-------------+
           +---------------------------+
                                       |
                            asusius-sys / asusiusd
                                       |
     +---------------------------------+---------------------------------+
 D-Bus (asusd,                    sysfs / proc / jwalk             asusctl CLI
 supergfxd, PPD, UPower)          (+ writer)                       (allow-listed args)
                                       |
                  direct write -> EACCES -> pkexec asusius-helper (0-unsafe static Rust)
```

Details: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/UI.md](docs/UI.md).

## Safety model

- Every write is validated against the firmware's own min/max before it is sent; dry runs never write.
- Confirmation dialogs for power limits, fan curves and GPU mode.
- The app runs as you. Privileged work is done by `asusd`, or by a tiny root helper that only
  accepts exact sysfs paths and values, resolves symlinks, uses no shell, and sits behind a
  polkit prompt (`auth_admin_keep`). It is optional and installed by you.
- The CLI wrapper uses an argument allow-list and no shell. Tests run on a fake tree and never touch hardware.

## Development

    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo clippy -p asusius-gui --all-targets --features qa -- -D warnings
    cargo test --workspace --locked
    cargo test -p asusius-gui --features qa --test stage4_qa_tests --locked
    shellcheck -S warning install.sh uninstall.sh tests/test_install.sh packaging/deb/build-deb.sh packaging/deb/postinst && bash tests/test_install.sh
    desktop-file-validate data/Asusius.desktop && appstreamcli validate --no-net data/Asusius.metainfo.xml
    gjs -m tests/test_quick_profiles.js
    gjs -m tests/test_gestures.js
    gjs -m tests/test_desktop_drag.js
    gjs -m tests/test_app_drag.js
    gjs -m tests/test_gesture_session.js
    gjs -m tests/test_ipc_client.js

## Credits and license

Written by Hamza Gouda. Built on the work of the asus-linux project (asusd, supergfxd) and the
kernel's asus-wmi and asus-armoury drivers; this project is not affiliated with ASUS.
Version 3 or, at your option, any later version (SPDX: GPL-3.0-or-later). See [LICENSE](LICENSE).

<!-- mcp-name: io.github.hamza-gouda1/asusius -->
