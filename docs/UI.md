# User interface

GTK 4 + Libadwaita 1.5 in pure Rust (`gtk4-rs`, `libadwaita-rs`, `#![forbid(unsafe_code)]`). Runs as the user; no root.

    cargo run -p asusius-gui                     # or: asusius-gui
    ASUSIUS_FAKE_WORLD=1 asusius-gui             # simulated laptop telemetry and controls
    ASUSIUS_FAKE_ROOT=/tmp/tree asusius-gui      # fake sysfs tree

`asusius-gui --page KEY` opens a page at startup. The page keys are `dashboard`,
`processes`, `services`, `cpu`, `memory`, `dgpu`, `igpu`, `fanmon`, `storage`, `network`,
`performance`, `fans`, `gpu`, `display`, `gestures`, `battery`, `keyboard`, `automation`,
`agent`, `updates`, and `about`. An unknown key is reported to stderr along with this list.

`ASUSIUS_COLOR_SCHEME=dark|light` forces a scheme; otherwise the system preference is followed.

## Layout

`crates/asusius-gui/`

| File | Role |
| --- | --- |
| `src/main.rs`, `src/lib.rs` | `asusius-gui` entrypoint, `configure_low_mem_allocator()`, opt-in `--features qa` flags |
| `src/shell.rs` | `adw::Application` & `adw::NavigationSplitView` sidebar + `gtk4::Stack` (`MAX_LIVE_PAGES = 2` bounded lifecycle, weak-ref broken widget cycles, `connect_destroy` cleanup), cascading breakpoints (`<= 900`, `<= 720`, `<= 640`, `<= 460` sp), header profile chip and battery readout, toasts |
| `src/runtime.rs` | `RuntimeHub`: async worker channels + `ipc.sock` push subscription + `NoopNvml` isolated telemetry sampler (`TELEMETRY_RING_CAP = 260`, `SeriesRing` zero-alloc views, `temp_mem`, `disk_await_ms`, `mem_swap_used_gib`) |
| `src/charts.rs`, `src/chartmath.rs` | Cairo `Chart` (unit-first Extended Wilkinson ticks, right-anchored fixed X-axis with warm-up pill, asymmetric Y hysteresis, zero-alloc hover + transient hover-only `ImageSurface` static cache, `WeakChart` cycle-free linked hover, stacked areas), `CoreGrid`, `Meter`, `HistoryChart` (`0 W` baseline + hover guide), `DiskUsageChart` (weak-ref treemap/rings) |
| `src/lean.rs` | Pure-Cairo GSK renderer by default (`ASUSIUS_RENDERER=intel-ngl\|intel-vulkan` to opt in), `trim_heap` |
| `src/prefs.rs` | Persistent UI preferences (`°C`/`°F`, sidebar/disk-analyzer state) |
| `src/viewmodels.rs` | Display-free `NAV_ENTRIES`, `History`, `CurveGeometry`, formatting and threshold viewmodels |
| `src/widgets.rs` | `FanCurveCanvas`, `MemoryCompositionBar`, `KeyboardPreview`, `EffectSwatch`, `PaletteSwatch` (Cairo) |
| `src/theme.rs`, `resources/` | Bordeaux GNOME palette (including CVD-safe `"teal"` chart accent), bundled CSS (`style.css`, `style-dark.css`, `style-popover*.css`, `:focus:focus-visible` allowlist), pre-rendered 128×128 PNG icon |
| `src/pages/` | Native modules for all 21 Monitor and Control pages (`dashboard.rs`, `processes.rs`, `services.rs`, `cpu.rs`, `memory.rs`, `dgpu.rs`, `igpu.rs`, `fanmon.rs`, `storage.rs`, `network.rs`, `performance.rs`, `fans.rs`, `gpu.rs`, `display.rs`, `gestures.rs`, `battery.rs`, `keyboard.rs`, `automation.rs`, `agent.rs`, `updates.rs`, `about.rs`) |
| `src/qa.rs` | Opt-in `--features qa` headless audit (`105` checks), `--qa-screenshots`, `smaps_rollup` + `/proc/self/maps` measurement, and multi-sweep leak soak harness (excluded from release binaries) |

## Keyboard & Navigation Shortcuts

- **`Ctrl+K`**: Actionable Command Palette — search all 21 pages or run 17 quick actions (`quiet`, `balanced`, `performance`, `charge 80`, `charge 100`, `charge:oneshot`, `check updates`, `scan culprits`, `copy diagnostics`, `enable/disable game mode`, `restore scenario`, toggle `°C`/`°F`, cycle appearance).
- **`Alt+1` … `Alt+9`**: Jump directly to the top nine sidebar pages (`Dashboard`, `Updates`, and Monitor pages through `Storage`).
- **`Ctrl+R` / `F5`**: Trigger on-demand refresh on the active page.
- **`[`, `]`, `,`, `.`, Arrow keys**: Navigate and adjust fan curve points directly on the Fan Curve canvas.

`data/`: desktop file, metainfo, scalable app icon.

## Rules the UI follows

- No blocking work on the main thread. Every controller call goes through `run_bg`; the
  backends carry their own D-Bus/subprocess timeouts. Display changes use async Gio.
- Nothing is invented. Power limits show sliders only when the firmware reports min and
  max; otherwise the reason from `Controller.capabilities()` is shown (on a TUF with
  `EnablePptGroup` off that is "no PPT values (-1)").
- Confirmation dialogs guard the risky writes: power limits, fan curves (apply and factory
  reset), GPU mode (with a restart warning for MUX changes), update installation
  (including firmware warnings), restart requests and high-risk agent approvals.
  Rule deletion and stopping `asusiusd` from Automation or Keyboard also ask for confirmation.
  Profile, charge limit, keyboard and refresh rate apply directly with a toast
  (refresh rate has Undo).
- Every write ends in a toast with the result or the real error (`humanize_error`).
- With `ASUSIUS_FAKE_ROOT` set, only the fake backend and a fake display config exist.
  Dialogs and toasts say so.
- Popovers, dropdowns and menus are one rounded surface: `resources/style-popover.css` (and `style-popover-dark.css`) is loaded
  above user stylesheets (`STYLE_PROVIDER_PRIORITY_USER + 1`) and only clears the popover
  node itself, because a user `gtk.css` rule like `window, .background { background-color:
  … }` also matches `popover.background` and filled the whole popup surface (shadow margin
  and arrow area) as a dark rectangle behind the list. Check with `--user-theme --popovers`.
- Focus rings use `:focus:focus-visible` on an explicit interactive-control allowlist
  (never bare `*:focus-visible`), and structural scroll/list containers call
  `set_focusable(false)` so GTK4's ancestor `GTK_STATE_FLAG_FOCUS_VISIBLE` propagation
  never outlines the whole window, split view, or scroll pane on `Alt+Tab` return or
  button activation.
- The dGPU is never woken to read sensors: NVML (or `nvidia-smi`) is only used while the
  dGPU's runtime PM state is `active`, and released when it idles so it can sleep again.
- Nothing is cut off. Text wraps (or ellipsizes with the full text in a tooltip); numbers and
  their units use no-break spaces (`viewmodels::nb`) so a reading never splits across lines.
  Secondary text is 72 % opacity on light (about 5:1, WCAG AA) and the softer 55 % on dark.
- One width class drives the responsive layout: `WindowState::responsive(fn)` calls `fn(level)`
  now and on every breakpoint change (0 wide, 1 up to 900 sp, 2 up to 720 sp, 3 up to 640 sp,
  4 up to 460 sp). Process table columns drop out, button rows stack and the header sheds the
  battery readout as the window narrows; the minimum window width is 360 px. Do not add
  breakpoint setters after the fact: one added once a breakpoint is active is not applied.
- Controls that have no text of their own (switches, scales, radio buttons, icon-only
  buttons) get an accessible name and icon-only buttons a tooltip.
- Monitor values come from `asusius-sys` (`/proc`, `/sys`, NVML; no Python runtime).
  A reading that is missing is a gap in the graph, never a zero; what needs root (RAPL
  package power, NVMe SMART log, per-process network) says so.

## Pages

Monitor: Dashboard (clickable utilization-first CPU and RTX 5050 hero sparklines with live temp/clock minis, sleeping dGPU state, direct one-shot 100% battery quick pill, deduplicated 5-card secondary grid, and visual `Power moods` strip with 3-bar gauges), Processes (apps grouped
by systemd scope plus one "System processes" group, flat view, `Pause`/`Resume` live snapshot toggle, columns CPU, Memory,
Swap (VmSwap), Drive (read + write), GPU, GPU memory and PID, each header carrying the
machine-wide figure; sort, filter; Stop = SIGTERM and Force Stop =
SIGKILL, both confirmed, refused for PID 1 and Asusius itself; app names and icons come
from the cgroup scope, the .desktop id, StartupWMClass or the executable), Services (system
and user systemd units, search/filter/sort, collapsed lazy **Recent logs** journalctl viewer, and safe polkit-mediated start/stop/restart/enable/disable
actions), Processor (stacked user/system/iowait, 24-CPU
grid with labeled **8P (16T) + 8E (8T)** cores, full 60 s per-core sparklines, clock, temperatures, load, governor/EPP), Memory (6-segment non-overlapping `MemoryCompositionBar`, unstacked `In use` + dashed `Reclaimable cache` below `MemTotal` ceiling, Breakdown view, 5-minute full-resolution 2 Hz history, linked zero-lag hover & sample pinning across RAM/PSI/Swap, truthful scrubbed `Swap used`, PSI status badge, `App memory` per-app RSS and growth tracking, zram/zswap summary),
NVIDIA graphics and Intel graphics (split synchronized small-multiple charts for temp/power and graphics/memory clocks with linked hover and °F support, VRAM, engines, processes; calm moon sleeping presentation; a dGPU whose runtime PM
state is `error` shows "GPU unavailable: the NVIDIA driver lost the GPU" and is never polled),
Fans & temps (both fans with exact RPM hover readouts,
all temperature sensors including dedicated `temp_mem` binding, link to Fan curves), Storage (unified KPI strip, synced throughput + `await` latency charts, demoted `Active time` indicator, visible SMART endurance/spare/errors/power-on-hours strip with honest unprivileged status, multi-drive selector, parent-device mount annotation, two-way interactive disk-usage analyzer), Network (per-interface `Bytes/s | Bits/s` toggle with color swatches; virtual interfaces hidden by default; connected-first layout).

Graph axes use unit-first Extended Wilkinson stepping (`BinaryBytes`, `DecimalBits`, `BinaryCapacity`, `FahrenheitFromCelsius`) so ticks always land on clean display-unit values: percentages are 0 to 100, memory and VRAM 0 to the
total, temperatures 20 to 100 °C (rounded in °F), fans 0 to 7k rpm; rates, clocks, and power start
from a generous minimum span with asymmetric hysteresis (immediate scale-up with 12 % headroom, scale-down when window peak stays below 45 %). The time axis is right-anchored and fixed (consistent sexagesimal ticks plus a warm-up `"Collecting · Xs / Ym"` pill during cold start).

Laptop: Performance (3-card firmware profile triad with 3-bar mood gauges, `"What controls this?"` policy explainer, visual `Power presets` including `Everyday` + New/Duplicate/Edit/Delete modal editor, capability-gated CPU boost/EPP, Game mode with installed/running app picker and per-game preset overrides, collapsed Advanced power limits), Fan curves (8-point curve per fan and profile, mini-curve preset glyphs, gold dashed live-temp marker, independent per-fan confirmation; Apply / Revert / Factory), GPU mode (Integrated / Hybrid / Smart / Manual instant rebootless switching via `cardwire`, or native Asusius direct `/sys` fallback with Integrated / Hybrid / Ultimate and guided two-step `Via Hybrid first` switching between Ultimate and Integrated;
pending-restart banner; collapsed sleeping dGPU summary),
Display (per-monitor selector, refresh rate with battery-saving/high-refresh cues, AC/Battery automatic refresh-rate rules, panel overdrive, GNOME VRR switch), Touchpad & gestures (touchpad
send-events, tap to click, natural scrolling, **Pointer speed**, click method; swipe and pinch bindings
for the Quick Settings extension's gestures, off by default; see [GESTURES.md](GESTURES.md)),
Battery (charge limit 20–100 with icon-tagged 60/80/100 presets, one-shot `Charge to 100% once` with `Active` badge, health, **Efficiency & wear** profile/preset comparison and wear sparkline, multi-device UPower
history chart with unit-safe Wh/Ah handling), Keyboard (brightness, hardware & software effects, luminous preview, AC/battery idle timeout and firmware power-zone switches; see
[EFFECTS.md](EFFECTS.md)). Automation: Rules (`asusiusd` service, rules with enable switches and an
"Active" badge, add/edit dialog with app picker and dry-run Test, collapsed Interactive rule simulator, recent activity; see
[AUTOMATION.md](AUTOMATION.md)), Agent access (access levels, standing approval guardrail, pending one-time approvals, high-risk confirmation,
Revoke all and audit log; see [AGENT_API.md](AGENT_API.md)). Overview & System: Updates (pinned under Overview and surfaced as a compact HeaderBar pill when pending; package list first, `[All] [Security]` filter, `Skip packages from unreachable sources`, pre-dispatch cancellation, DeviceId/power checks before `fwupd`, live progress,
installed-version verification, transaction history and a restart banner; see
[UPDATES.md](UPDATES.md)), About (`Laptop model`, read-only `System specifications` covering CPU, RAM/swap/zram, GPUs without waking D3cold, storage without serials/WWN, display, battery health, and OS/kernel/session, support table per capability).

## Controller additions used by the UI

`get/set_kbd_brightness`, `get_kbd_rgb`, `set_kbd_effect`, `get_fan_curves(profile)`,
`set_fan_curve`, `reset_fan_curves`, `get_gpu_status`, `set_gpu_mode` (returns the required
user action), `get_attributes`, `set_attribute`, `one_shot_full_charge`. The sysfs backend
can only read and write the active profile's fan curve; the Fan curves page follows the active
profile and says so when another one is picked.

D-Bus names and signatures: `asusd` 6.3.5 (`SetFanCurve(u, (s, (yyyyyyyy), (yyyyyyyy), b))`,
`SetCurvesToDefaults(u)` — there is no `ResetProfileCurves` — `OneShotFullCharge()`, aura
`LedModeData` is `(uu(yyy)(yyy)ss)` with speed and direction as enum *names*
("Low"/"Med"/"High", "Right"/"Left"/"Up"/"Down")), primary GPU mode backend
`org.opengamingcollective.cardwire` at `/org/opengamingcollective/cardwire`
(`org.opengamingcollective.cardwire.Mode`: `AvailableModes() -> au`, read/write `Mode: u`
where `0 = Integrated`, `1 = Hybrid`, `2 = Manual`, `3 = Smart`;
`org.opengamingcollective.cardwire.Manager`: `Status()`), with native direct `/sys` fallback
(`gpu_mux_mode` / `dgpu_disable` via `asusius-helper`) when `cardwire` is absent. The keyboard
`LedModeData`/`Brightness` writes were run against asusd 6.3.5 on the FX608JHR (byte-identical
to `asusctl aura effect`, read back after each Apply); the other write calls have only been
tested against a recording transport.

`asusius-gui --review [--review-file PATH]` (or `ASUSIUS_REVIEW=1`) enables a zero-overhead-when-off
live UI review mode (`NON_UNIQUE`, so it always opens its own window alongside a running instance):
toggle **Highlight** (or `Ctrl+Shift+P`), hover any widget, use `Shift`/`Ctrl` + scroll wheel
(or `[` / `]`, or `↑ Parent` / `↓ Child` inside the comment popover) to expand/shrink parent selection
without hijacking normal scrolling, click to attach or inline-edit a categorized comment (`Fix`,
`Design`, `Copy`, `Bug`), press `Ctrl+Enter` to save, and auto-save numbered notes with exact Rust
source file hints to `build/review-notes.md` (+ `.json` sidecar) with one-click Markdown **Copy**.
Resolved notes can be marked done (**Done** / **Reopen**), stay saved in `build/review-notes.json`
and under `## Resolved (Done)` in `build/review-notes.md`, and are hidden by default on the canvas
and in the Notes popover until toggled with **Show done**.

## Tests and headless QA lint

```sh
cargo test --workspace --locked
cargo test -p asusius-gui --features qa --test stage4_qa_tests --locked
cargo build -p asusius-gui --features qa --release --locked
```

Inside a private headless Wayland session (`dbus-run-session` + `mutter --headless --no-x11 --virtual-monitor 1280x800`), `--features qa` supports three non-destructive gates:

- `--qa-audit [--qa-scenario populated|startup] [--qa-text-scale 1.25] --qa-report build/qa_audit.md`: exercises all 21 pages across `1280x800` (desktop), `700x700` (tablet), `420x640`, `390x700`, and `390x700 @ 125% text scale` (narrow) viewports (`105` responsive geometry, sibling/overlay collision, horizontal scroll, accessible icon-button name, and `/proc/self/maps` NVIDIA isolation checks) with zero stderr warnings.
- `--measure --qa-report build/qa_measure.md`: captures single-sweep RSS, PSS, `Pss_Anon`, `SwapPss`, and `/proc/self/maps` after visiting all 21 pages (both `ASUSIUS_FAKE_WORLD=1` and read-only real FX608JHR telemetry).
- `--soak --soak-sweeps N [--soak-seconds S] --qa-report build/qa_soak.md`: cycles across all 21 pages continuously and verifies `RSS <= 75 MiB`, `PSS <= 48 MiB`, `Pss_Anon <= 22 MiB`, `SwapPss <= 0.5 MiB`, sweep drift `<= 5 MiB`, and `0` NVIDIA/CUDA library mappings.

Opt-in `--features qa` code is excluded from default release builds (`asusius-gui --soak` fails with an unknown argument error on packaged/release binaries).

