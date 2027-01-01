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
  <a href="https://github.com/hamza-gouda1/asusius/releases"><img src="https://img.shields.io/github/v/release/hamza-gouda1/asusius" alt="Release"></a>
  <img src="https://img.shields.io/badge/Rust-1.89+-dea584" alt="Rust 1.89+">
  <img src="https://img.shields.io/badge/GTK%204-Libadwaita-4a86cf" alt="GTK 4 + Libadwaita">
  <a href="https://mcpservers.org/servers/hamza-gouda1/asusius"><img src="https://mcpservers.org/badge.svg" alt="Listed on mcpservers.org" height="20"></a>
  <img src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue" alt="License">
</p>

<p align="center">
  <strong>Armoury Crate / G-Helper alternative for ASUS TUF &amp; ROG on Linux — pure Rust, direct <code>/sys</code> (optional <code>asusd</code>), rebootless GPU switching with <a href="https://github.com/OpenGamingCollective/cardwire">cardwire</a>.</strong>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/dashboard-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/dashboard-light.png">
    <img src="docs/screenshots/dashboard-dark.png" alt="Dashboard — Bordeaux Precision Instrument Panel with CPU & GPU utilization hero" width="48%">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/performance-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/performance-light.png">
    <img src="docs/screenshots/performance-dark.png" alt="Performance profiles, Power presets and policy explainer" width="48%">
  </picture>
</p>

<p align="center">
  <a href="docs/QUICKSTART.md">Two-minute hardware-free quickstart</a> · <a href="CHANGELOG.md">Changelog (<code>v1.9.0</code>)</a> · <a href="docs/demo/quickstart.gif">Animated walkthrough</a>
</p>

## Install

**Debian / Ubuntu (`.deb` from GitHub Releases):**

```sh
curl -fLO https://github.com/hamza-gouda1/asusius/releases/download/v1.9.0/asusius_1.9.0_amd64.deb && sudo apt install ./asusius_1.9.0_amd64.deb
```

**From source (user-level under `~/.local`, zero root):**

```sh
git clone --branch main --depth 1 https://github.com/hamza-gouda1/asusius.git
cd asusius
./install.sh --dry-run
./install.sh
# On Wayland, log out and back in once if GNOME Shell does not list the extension yet:
gnome-extensions enable asusius-quick@hamza-gouda
```

Try the GUI safely with simulated hardware first: `ASUSIUS_FAKE_WORLD=1 asusius-gui` ([quickstart](docs/QUICKSTART.md)).

For full distro prerequisites (Ubuntu/Debian, Fedora, Arch Linux, openSUSE), optional root-only polkit helper setup (`./install.sh --system`), and Armoury Crate key bindings (`XF86Launch3`), see [docs/INSTALL.md](docs/INSTALL.md). Packaging definitions live under `packaging/deb/`, `packaging/rpm/asusius.spec`, `packaging/arch/PKGBUILD`, `flake.nix`, and `packaging/flatpak/`.

## Hardware compatibility

Hardware-tested by the author on **ASUS TUF Gaming F16 (`FX608JHR`)**, Ubuntu 24.04, GNOME Wayland 46. Other ASUS TUF/ROG models and generic Linux laptops are community-reported rather than author-tested — run `asusius capabilities --json` and open a [hardware report](https://github.com/hamza-gouda1/asusius/issues/new?template=hardware_report.yml) to add verified results.

| Model | Status | Notes |
| :--- | :--- | :--- |
| TUF Gaming F16 FX608JHR | Tested | Power limits unavailable (missing kernel table entry); everything else verified |
| Other TUF / ROG laptops (kernel 6.12+, standalone) | Supported via `/sys` | Performance profiles (`platform_profile` / `platform-profile-<N>` / `throttle_thermal_policy`), 8-point `asus_custom_fan_curve`, TUF `kbd_rgb_*` + brightness, `charge_control_end_threshold`, and `asus-armoury` (including reboot GPU MUX `gpu_mux_mode` and `dgpu_disable`) work directly via `/sys` and `asusius-helper` without `asusd` |
| Older kernels or ROG per-key RGB / AniMe / Slash (`asusd` optional) | Optional fallback | Keep `asusd` installed only if your kernel lacks sysfs interfaces or you need USB HID lighting (ROG per-key RGB, AniMe Matrix, Slash Lighting); set `ASUSIUS_DISABLE_ASUSD=1` to force standalone `/sys` mode |
| Generic Linux laptops (non-ASUS / no `asusd`) | Partial (Monitor, Updates, Services, Gestures) | CPU/memory/GPU/storage/network monitoring, process control, system/user services, updates, and GNOME touchpad gestures work without ASUS hardware; ASUS profile/fan/RGB/charge-limit controls remain unavailable or fall back to standard `platform_profile`/PPD |

## Features

### Hardware & Thermal Control (`LAPTOP`)
- **Performance & Custom Power Presets**: Switch firmware profiles (`Quiet`, `Balanced`, `Performance`)
  or coordinated **Power presets** (`Everyday`, `Docked Max`, `Quiet Study`, plus a full
  `New / Duplicate / Edit / Delete` custom preset editor). Includes per-game preset overrides via an
  installed/running app picker, ownership-tagged state restoration (`Manual` vs `GameMode` vs
  `CLI`), scoped field-level conflict-safe restore, capability-gated CPU boost & EPP tuning, and an
  expandable `"What controls this?"` power policy explainer. PPT power limits are shown only when the
  firmware exposes valid bounds.
- **Fan Curves**: 8-point curves keyed independently by `(profile, fan)` with saved-vs-draft overlay,
  live temperature marker, per-fan hardware verification readback, thermal airflow guardrails, arrow
  key / drag editing, apply / revert / factory reset.
- **GPU Mode & dGPU Sleep Assistant**: Instant, rebootless switching (`Integrated` / `Hybrid` /
  `Smart` / `Manual`) via **`cardwire`** (`org.opengamingcollective.cardwire`, eBPF LSM), with
  automatic fallback to Asusius's native direct `/sys` firmware switching (`Integrated` / `Hybrid` / `Ultimate`) when
  `cardwire` is absent. Inspect calm `D3cold` sleeping state without waking the GPU and classify
  wake culprits (`mutter`, user apps) with guided Sleep Assistant actions (`asusius culprits`).
- **Display**: Per-monitor selector on multi-display setups, **automatic AC / battery refresh rate
  switching** with safe restore and automation triggers, live GNOME `variable-refresh-rate` (VRR)
  toggle, and panel overdrive.
- **Battery & Efficiency Analytics**: 20–100% charge limit slider, one-shot full charge (`Charge to
  100% once`), `energy_*` (Wh) / `charge_*` (Ah) unit-accurate UPower telemetry, **Profile & Preset
  7-day efficiency comparison**, daily health wear trend, screen-on runtime estimates, and CSV/JSON
  history exports.

<p align="center">
  <img src="docs/screenshots/fans-dark.png" alt="Fan curves with saved overlay and live temperature marker" width="32%">
  <img src="docs/screenshots/gpu-dark.png" alt="GPU mode and dGPU Wake Culprits" width="32%">
  <img src="docs/screenshots/battery-dark.png" alt="Battery limit, efficiency comparison and wear trend" width="32%">
</p>

### Keyboard, Automation & Updates
- **Keyboard Lighting**: Single-zone deck preview with `ESC`/`WASD` legends, immediate hardware
  colour transitions, built-in hardware effects + 10 daemon-driven software effects, Bordeaux Atelier
  moods (`Bordeaux Atelier`, `Tuscan Brass`, `Profile-Linked`, `Warm Study`, `Stealth Off`),
  journaled recovery, and AC/battery idle timeout & power-state lighting where supported by
  firmware.
- **Automation (`Rules`)**: Declarative rule engine with AC/battery, battery threshold, running
  app/game, and time triggers; installed & running application picker; and an offline **Interactive
  Rule Simulator** (`Simulate changes` / `Test rules now`) to preview rule precedence, conflicts,
  and restoration plans.
- **Updates & Maintenance**: Unified APT, Flatpak, Snap, PackageKit, fwupd, and kernel/NVIDIA
  mismatch scanner with live PackageKit `RefreshCache` & `flatpak remote-ls --updates` metadata
  refresh, `All / Security` quick filter, accurate APT phasing detection & candidate repository host
  matching, ~3 s Happy Eyeballs concurrent repo pre-flight, CVE changelog inspection, pre-dispatch
  safe cancellation (letting active `fwupd` writes finish), and post-apply version verification.

<p align="center">
  <img src="docs/screenshots/keyboard-effects-dark.png" alt="Keyboard lighting deck and effects" width="32%">
  <img src="docs/screenshots/updates-dark.png" alt="Updates dashboard with security filter" width="32%">
  <img src="docs/screenshots/automation-dark.png" alt="Automation rules and simulator" width="32%">
</p>

### System Monitor (`MONITOR`, `SYSTEM`) & GNOME Integration
- **3-Tier Monitor Visuals**: Sparklines, Overview panels, and Detailed interactive `1m / 2m / 5m`
  Cairo charts across **Processes** (grouped apps, on-demand tree, End task, priority control, live
  `Pause/Resume` toggle), **Processor** (24-thread P/E core grid, governor/EPP, SMT-deduped
  thermal throttling), **Memory** (full 5-minute 2 Hz rings, swap/zram, PSI), **NVIDIA / Intel GPUs**
  (never wakes `D3cold` via `NoopNvml` in GUI + scoped daemon probing), **Fans & temperatures**,
  **Storage** (NVMe health + zero-thread arena-backed disk treemap & rings), and **Network** (`Bytes/s` vs
  `Bits/s` toggle).
- **Services**: Start/stop/restart/enable/disable user & system systemd units with critical-unit
  protection and a lazy inline `journalctl` recent log viewer for the selected unit.
- **Command Palette & Diagnostics**: `Ctrl+K` Command Palette (`Search pages and actions…`),
  `Alt+1–9` quick Monitor jumps, `asusius doctor [--hardware-report]`, and one-click anonymised
  JSON/Markdown snapshots on **About**.
- **GNOME Quick Settings & Touchpad Gestures**: Top-bar profile toggle with `Fn+F5` OSD
  sync, GPU mode (`cardwire` / direct `/sys`) & charge limit readouts, and 3/4/5-finger swipe,
  pinch, rotation, and instant 4/5-finger tap bindings ([GESTURES.md](docs/GESTURES.md)).

<p align="center">
  <img src="docs/screenshots/memory-dark.png" alt="Memory monitor — 6-segment composition bar, unstacked history, PSI and swap" width="48%">
  <img src="docs/screenshots/storage-dark.png" alt="Storage monitor — synced NVMe throughput, await latency, SMART health and analyzer" width="48%">
</p>

## Comparison

Armoury Crate and G-Helper are Windows programs; this table compares what each offers, not a
drop-in replacement. "Partial" means present but narrower than the original.

| | Armoury Crate (Windows) | G-Helper (Windows) | Asusius (Linux) |
| --- | --- | --- | --- |
| Performance profiles | yes | yes | yes (profiles + custom coordinated presets) |
| PPT power limits | yes | yes | yes, when firmware exposes bounds (see limitations) |
| Fan curves | yes | yes | yes (8-point per profile/fan + draft overlay & verify) |
| GPU mode (Eco / Standard / Ultimate) | yes | yes | yes (`cardwire` rebootless, native direct `/sys` fallback) + wake-culprit finder |
| Charge limit | yes | yes | yes (+ one-shot 100%, wear trend & efficiency analytics) |
| Display refresh & VRR | yes | yes | yes (auto AC/battery refresh rate + GNOME VRR) |
| Keyboard RGB effects | yes (Aura Sync) | yes | partial: single-zone hardware + 10 daemon effects; no per-key RGB |
| Automation | Scenario profiles (model dependent) | AC/battery profile, GPU and display rules | AC/battery, battery %, app/game & time rules + simulator (`asusiusd`) |
| Background operation | ASUS services | Single executable | Optional `asusiusd` user service (`5.97 MiB` settled RSS, skip with `--no-daemon`) |
| Open source | no | yes | yes (GPL-3.0-or-later) |
| Runs on Linux | no | no | yes |

Comparison sources checked 2026-11-01: [G-Helper README](https://github.com/seerge/g-helper) and
[ASUS Armoury Crate documentation](https://www.asus.com/support/faq/1043747/).
Features and firmware support vary by model; this is not a full parity claim.

## Usage

    asusius status
    asusius doctor
    asusius --version
    asusius profile set quiet --dry-run
    asusius battery limit 80
    asusius-gui

Development without hardware: `ASUSIUS_FAKE_WORLD=1 asusius-gui` or
`ASUSIUS_FAKE_ROOT=/tmp/tree asusius status` (see [docs/UI.md](docs/UI.md)).

## Limitations

- **Power limits require support for the model in the kernel driver.** On the tested FX608JHR,
  PPT attributes read `ENODEV` and `asusd` reports `-1`, consistent with a missing power-limit table
  entry. Sliders remain hidden when real bounds are unavailable; draft details are documented in
  [docs/upstream/FX608JHR-power-limits.md](docs/upstream/FX608JHR-power-limits.md).
- Fan curves exist only for fans the firmware lists; through plain sysfs only the active profile's
  curve can be edited.
- Keyboard: per-key RGB is not supported. Hardware effects are single-zone, and software effects
  write one colour across the deck through `asusiusd`. Firmware hardware Breathe displays one colour
  only on TUF, so Two-colour Breathe uses the software two-colour gradient engine instead.
- GPU mode switching is instant and rebootless with `cardwire` (eBPF LSM). When `cardwire` is absent, Asusius switches firmware modes (`gpu_mux_mode` / `dgpu_disable`) directly via `/sys` and `asusius-helper` (restart required).
- The Quick Settings extension targets GNOME Shell 45–49 (hardware-tested on GNOME Shell 46); X11
  and other laptop models remain community-reported.
- Real `fwupd` firmware flashing is never executed automatically in tests; verified `fwupd` updates
  display restart/confirmation states distinctly from confirmed version bumps.

## Measured Footprint (`v1.9.0`)

Verified on ASUS TUF Gaming F16 (`FX608JHR`, Ubuntu 24.04.5 LTS Wayland; [PERFORMANCE.md](docs/PERFORMANCE.md)):

| Component | Binary Size | Memory / Runtime Footprint | Notes |
| --- | --- | --- | --- |
| `asusius-gui` | `6.61 MiB` | `105/105` Mutter QA (`0` stderr, `0` NVIDIA maps); local `--measure` `Pss_Anon` `20.73 MiB` / `0.00 MiB` swap; 5-sweep `--soak` `Pss_Anon` `21.84 MiB` / `+0.27 MiB` drift | Scoped `:focus:focus-visible`, zero-alloc hover cache, unit-first ticks, 6-segment `MemoryCompositionBar`, Storage latency/SMART strip, About `System specifications` |
| `asusiusd` | `4.02 MiB` | Direct `hidraw` Aura + cross-DE idle fallback | `0` `/dev/nvidia*` FDs idle, optional (not required for `platform_profile`/PPD) |
| `asusius` CLI / MCP | `4.88 MiB` | Pure-Rust CLI & stdio MCP server | FD-free culprit helper, `flock`-serialized MCP approvals, recursive JSON redaction |
| `asusius-helper` | `321 KiB` | On-demand `pkexec` target | Static `#![forbid(unsafe_code)]`, lexical path validation before canonicalization |
| **QA Verification** | — | **`3,867` verified checks passing** | `2,670` workspace Rust tests, `64` QA unit tests, `1,028` GJS checks (7 suites), `105/105` Mutter UI QA |

## Agent access

External tools interact through a structured protocol rather than the window. `asusius mcp` is a
standard-library stdio Model Context Protocol (MCP) server exposing read tools (status, telemetry,
processes, fan curves, battery health, automation dry-run evaluation, capability explanations),
guarded write tools for profiles, presets, charge limit and keyboard lighting, and explicit high-risk
tools for fan curves, GPU mode, power limits and restoring defaults.

    asusius mcp --print-config          # client config snippet
    asusius agent grant control-basic   # allow change requests (each one approved by you)
    asusius agent pending | approve ID | deny ID | audit | revoke

- Read-only by default; elevation happens only on explicit grant (`Agent access` or `agent grant`).
- Writes execute as dry runs unless `dry_run: false` **and** approved once per call or via a
  time-boxed `control-basic` grant (`--for 1h`). High-risk tools always require per-call confirmation.
- Firmware bounds, path/command rejection, untrusted string sanitisation, per-tool rate limits, an
  audit log, and a one-click kill switch (`Revoke all`) are enforced consistently across GUI, CLI,
  and MCP.

<p align="center">
  <img src="docs/screenshots/agent-access-dark.png" alt="Agent access and approval gate" width="60%">
</p>

Full specification and threat model: [docs/AGENT_API.md](docs/AGENT_API.md).

[![Asusius — listed on Serverdex](https://serverdex.io/brand/badge.svg)](https://serverdex.io/server/io-github-hamza-gouda1-asusius?utm_source=badge)

## Architecture

Six-crate Rust workspace (`asusius-core`, `asusius-sys`, `asusius-helper`, `asusius-cli`, `asusiusd`,
`asusius-gui`) sharing one capability-aware scenario & validation core:

```
 GTK 4 app (asusius-gui)  |  Rust CLI/MCP (asusius)  |  GNOME Quick Settings extension
   (NoopNvml + Cairo)     |                          |    (ipc.sock v1 NDJSON + D-Bus)
           |              +------------+-------------+
           +---------------------------+
                                       |
                            asusius-sys / asusiusd
                                       |
     +---------------------------------+---------------------------------+
 sysfs / proc / disk              D-Bus (cardwire / legacy         Optional asusd (older kernels,
 (primary on 6.12+ kernels)       PPD, UPower)                     ROG per-key / AniMe / Slash)
                                       |
                  direct write -> EACCES -> pkexec asusius-helper (0-unsafe static Rust)
```

Details: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/UI.md](docs/UI.md).

## Safety model

- Every write validates against firmware min/max bounds before dispatch; `--dry-run` never mutates state.
- Explicit confirmation dialogs protect fan curves, GPU mode transitions, and high-risk actions.
- The GUI and CLI run unprivileged; privileged sysfs writes are isolated inside `asusius-helper`
  (`#![forbid(unsafe_code)]`, `openat`/`O_NOFOLLOW`, zero shell, `polkit` `auth_admin_keep`).
- Tests and simulations run under isolated temp fixtures (`ASUSIUS_FAKE_WORLD=1`) and refuse host
  sysfs writes.

## Development

    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo clippy -p asusius-gui --all-targets --features qa -- -D warnings
    cargo test --workspace --locked
    cargo test -p asusius-gui --features qa --test stage4_qa_tests --locked
    shellcheck -S warning install.sh uninstall.sh tests/test_install.sh packaging/deb/build-deb.sh packaging/deb/postinst && bash tests/test_install.sh
    desktop-file-validate data/Asusius.desktop && appstreamcli validate --no-net data/Asusius.metainfo.xml
    udevadm verify packaging/udev/99-asusius.rules
    systemd-sysusers --dry-run - < packaging/sysusers/asusius.conf
    gjs -m tests/test_quick_profiles.js
    gjs -m tests/test_gestures.js
    gjs -m tests/test_desktop_drag.js
    gjs -m tests/test_app_drag.js
    gjs -m tests/test_gesture_session.js
    gjs -m tests/test_ipc_client.js
    gjs -m tests/test_ego_compliance.js
    python3 tools/package_ego_extension.py --check

## Credits and license

Written by Hamza Gouda. Built on the work of the [OpenGamingCollective/cardwire](https://github.com/OpenGamingCollective/cardwire)
and asus-linux (`asusd`) projects and the kernel's `asus-wmi` and `asus-armoury`
drivers; this project is not affiliated with ASUS. Version 3 or, at your option, any later version
(SPDX: GPL-3.0-or-later). See [LICENSE](LICENSE).

<!-- mcp-name: io.github.hamza-gouda1/asusius -->
