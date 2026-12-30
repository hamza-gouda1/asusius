<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<!-- Copyright (C) Hamza Gouda -->

# Asusius Telemetry, Charts, Focus & Performance Problem Ledger

**Audited commit:** `e74531e8648f8211f83e99083118fa92a568d5a1` (`main`, `v1.7.0` workspace version at audit time)
**Audit date:** 2026-12-30
**Resolution status:** All in-repo `P0-1`–`P2-1` defects resolved on `feat/telemetry-chart-perfection` for `v1.9.0`. External desktop theme `~/.config/gtk-4.0/gtk.css` (`bordeaux-gnome` `row:focus-visible`) remains an external follow-up outside this repository.
**Scope:** Focus-ring CSS/widget architecture, hover/scrubbing performance, Memory page, Storage page, and every `DrawingArea` chart across all 21 pages of `asusius-gui`.

This ledger ranks every verified defect from `P0` (severe UX, legibility, or performance fault) through `P2` (consistency, unit, and polish fault), with exact source locations, root causes, observable symptoms, and acceptance criteria.

---

## Summary Table

| ID | Severity | Area | Root Cause | Primary Locations |
| --- | --- | --- | --- | --- |
| `P0-1` | P0 | Focus rings | Bare `*:focus-visible` matches every ancestor up to `GtkWindow` in GTK4 | `style-dark.css:36-45`, `style.css:60-70`, `monitor.css:14-38` |
| `P0-2` | P0 | Hover lag | Per-pixel `to_slices()` allocs, mutex contention, `sample_badge` layout thrash, unconditional full CPU Cairo redraws | `pages/memory.rs:803-848, 1246-1351`, `charts.rs:182-195`, `widgets.rs:1486-1510` |
| `P0-3` | P0 | RAM history & PSI/Swap | `In use + Available ≡ MemTotal` stacked flat brick; swatch mismatch; cramped 70 px plots; 0.5% PSI floor; lying `Swap used` tooltip; idle cursor | `pages/memory.rs:419-588, 1077-1091, 1224-1351` |
| `P0-4` | P0 | Y-axis ticks | Decimal `1-2-2.5-5-10` steps on raw bytes formatted as binary `MiB/s` or `×8` bits/s | `chartmath.rs:13-73`, `pages/memory.rs:556-579`, `pages/storage.rs:122-141`, `pages/network.rs:93-114, 360-377` |
| `P0-5` | P0 | X-axis warm-up & Y ratchet | Prints `"16 s window"` next to `"-90 s  -60 s  -30 s  now"`; monotonic `seen_span` never shrinks after spikes | `charts.rs:633-647, 771-773, 851-897` |
| `P1-1` | P1 | Fans & temps data bug | `"Memory"` trace plots `&store.temp_pkg` (CPU temp) instead of DIMM/memory sensor | `pages/fanmon.rs:250, 268, 326`, `runtime.rs:574` |
| `P1-2` | P1 | Storage readiness gaps | Duplicate Read/Write stats, NVMe `%util` hero trap, buried `await_ms`/SMART, dropped `smart_power_on_hours`, dead rings, 1-way analyzer, contrast bug | `pages/storage.rs:94-299, 607-652, 878-990`, `runtime.rs:387-388`, `widgets.rs:2457, 2476` |
| `P1-3` | P1 | dGPU charts | `°C` and `W` share one unitless Y-axis (hardcoded °C); Graphics MHz crushed under Memory MHz | `pages/dgpu.rs:485-511` |
| `P1-4` | P1 | CPU `CoreGrid` window | Per-core ring cap `90` holds only `45 s` at 2 Hz inside a `60 s` plot | `runtime.rs:487`, `charts.rs:1412` |
| `P1-5` | P1 | Battery charts | `wear_chart` passes invalid `"green"` role (renders pink); `HistoryChart` Power band lacks `0 W` baseline/fill target | `pages/battery.rs:1112`, `widgets.rs:3284-3298` |
| `P2-1` | P2 | Units, legends, churn | Hardcoded °C on sleeping rail & `FanCurveCanvas`; non-round °F ticks; `"2.4k"` fan hover; missing `IfaceCard` swatches; unconditional per-tick updates | `charts.rs:473-482`, `widgets.rs:407-417, 505`, `pages/fanmon.rs:272, 289`, `pages/network.rs:64-130` |

---

## P0 — Critical Defects

### `P0-1`: Golden border outlines appear around the entire window, split view, sidebar, and scroll pane
- **Locations:**
  - `crates/asusius-gui/resources/style-dark.css:36-45` (`*:focus-visible` and `scale:focus-visible > trough`)
  - `crates/asusius-gui/resources/style.css:60-70` (`*:focus-visible` and `scale:focus-visible > trough`)
  - `crates/asusius-gui/resources/style-dark.css:60-64` (`flowboxchild.card-child:focus-visible > .metric-card`)
  - `crates/asusius-gui/resources/monitor.css:14-20, 36-39` (`flowboxchild.card-child:focus-visible`)
  - Focusable containers: `GtkScrolledWindow` and `GtkListBox` default to `focusable = true` in GTK 4.14.5 (`pages/mod.rs` `monitor_scroll_page()`, `shell.rs` `sidebar_scroll` and `sidebar_list`).
  - Pointer-triggered `grab_focus()`: `pages/memory.rs:858` (`ram_chart`), `widgets.rs:137` (`FanCurveCanvas`), `widgets.rs:1553` (`DiskUsageChart`).
  - **External user-theme note (do not edit from Asusius):** `~/.config/gtk-4.0/gtk.css:328-338` (Bordeaux desktop theme, loaded at `GTK_STYLE_PROVIDER_PRIORITY_USER = 800`, above Asusius's `PRIORITY_APPLICATION = 600`) uses `row:focus-visible` without `:focus`. It does **not** style `*`/`window`/`scrolledwindow`, so it is not responsible for the window/pane border, but it can paint a double gold ring on an enclosing `AdwActionRow` when a child control holds keyboard focus.
- **Root cause:** Unlike Web CSS, GTK4's `gtk_window_set_focus_visible()` propagates `GTK_STATE_FLAG_FOCUS_VISIBLE` up **every ancestor widget to `GtkWindow`**. Pointer clicks temporarily mask this by setting `window:focus-visible = FALSE`. Returning from outside the app (`Alt+Tab`/WM focus), pressing `Alt`, or triggering a key/double-action focus fallback flips `window:focus-visible = TRUE`, lighting up `window`, `NavigationSplitView`, `ToolbarView`, `ScrolledWindow`, `Viewport`, `Box`, and `ListBox` simultaneously in 2 px `#D2B88E` gold (dark) or wine (light).
- **Observable symptom:** Double-clicking an action that disables/rebuilds a control, or switching windows and returning, paints a golden outline around every edge of the app window and inner panes.
- **Fix criteria:**
  - Replace `*:focus-visible` with an explicit Libadwaita-style allowlist using `:focus:focus-visible` and `outline-offset: -2px` (inset so scroll viewports never clip focus rings).
  - Keep `scale:focus:focus-visible > trough` with `outline-offset: 2px`.
  - Update `flowboxchild.card-child:focus-visible` to `:focus:focus-visible`.
  - Set `set_focusable(false)` (leaving `can_focus = true`) on page `ScrolledWindow`s, `sidebar_scroll`, and `sidebar_list`.
  - Set `set_focus_on_click(false)` on chart canvases, headerbar buttons, and interactive drawing areas so mouse clicks never paint focus rings or strand focus, while full keyboard `Tab` / arrow navigation remains WCAG 2.4.7 / 2.4.11 compliant.

### `P0-2`: Severe hover lag on Memory page and stutter across all interactive `Chart`s
- **Locations:**
  - `crates/asusius-gui/src/pages/memory.rs:803-848` (`EventControllerMotion` calling `nearest_sample_ts()` on every pixel)
  - `crates/asusius-gui/src/pages/memory.rs:968-981` (`nearest_sample_ts()` locking `Mutex<SharedTelemetryStore>` + `to_slices()` allocating two `Vec<f64>`s up to 610 elems)
  - `crates/asusius-gui/src/pages/memory.rs:1246-1351` (`refresh_readout()` locking mutex again, allocating 12–16 more `Vec`s, unconditional `set_text()` on 7–9 labels, `sample_badge.set_visible()` layout thrash across `duo_box`, and full redraw of all 3 charts)
  - `crates/asusius-gui/src/charts.rs:182-195` (`Chart::with_tier` calling `area.queue_draw()` unconditionally on every pixel of pointer motion, including pure vertical motion)
  - `crates/asusius-gui/src/charts.rs:662, 1136, 1174, 1191` (`draw_chart()` calling `ser.ring.to_slices()` up to **4 times per series per frame**, plus rebuilding `pango::Layout`, `FontDescription`, `LinearGradient`, and Fritsch–Carlson Bezier `Vec`s from scratch)
  - `crates/asusius-gui/src/widgets.rs:1486-1520` (`DiskUsageChart` calling `disk_tooltip()` and `set_tooltip_text()` on every pixel even while inside the same tile/wedge)
- **Observable symptom:** Visible pointer-to-crosshair lag and frame drops while scrubbing `ram_chart` (especially in `5m` mode where 600 samples compress below 1 px/sample), layout jump of the `Pressure & swap` header when `"Selected sample"` appears/disappears, and sluggish hover tooltips on CPU/dGPU/iGPU/Fans/Storage/Network charts.
- **Fix criteria:**
  - Zero heap allocations on pointer motion (`SeriesRing::nearest_sample`, `step_sample_ts`, `min_max_since`, `window_points_into` reading `VecDeque` directly via `as_slices()` / iteration).
  - VSync-locked one-shot `Widget::add_tick_callback` motion coalescing with snapped-sample dirty-index deduplication (`0%` idle CPU).
  - Transient hover-only `cairo::ImageSurface` static-layer cache inside `Chart`, created on hover enter (or data tick while hovered) and **dropped immediately on `leave` / `unmap`** (`0.00 MiB` steady-state/soak `Pss_Anon`, `< 0.5 ms` hover redraw).
  - Remove `set_visible()` toggling on `sample_badge` and `latest_btn` side effects that resize parent containers; use fixed `width_chars` + `tabular-nums` + string-equality guards on every label.
  - Gate `DiskUsageChart::set_tooltip_text()` behind `if changed`.

### `P0-3`: RAM history & Pressure/Swap panels obscure memory health
- **Locations:**
  - `crates/asusius-gui/src/pages/memory.rs:1077-1091` (`apply_ram_view` stacking `In use` + `Available` with `stacked = true` and `fill = true`)
  - `crates/asusius-gui/src/pages/memory.rs:1224-1243` (legend swatch mismatch: `In use` uses solid square `■` while `Available` uses dashed line `--` next to `10.4 GiB`, producing `10.4 GiB -- Available`)
  - `crates/asusius-gui/src/pages/memory.rs:517-579` (`psi_chart` and `swap_chart` only `70 px` tall → `42 px` plot height crowding 4 tick labels; `min_span: 0.5` magnifies healthy `0.0–0.6%` PSI noise; neither chart accepts pointer hover)
  - `crates/asusius-gui/src/pages/memory.rs:584-588, 1340-1346` (`Swap used` tooltip promises `"Measured at the selected sample"`, yet code always prints `st.last_snap.mem.swap_used_bytes`)
  - `crates/asusius-gui/src/pages/memory.rs:999-1019` (`resolve_selected_ts` returns `Some(last)` when idle, drawing a permanent grey vertical cursor line at the right edge even when not inspecting)
- **Root cause:** Because `used_bytes = total_bytes - available_bytes`, stacking `Available` onto `In use` fills 100% of the chart with two opaque gradients and locks the top contour to a dead-flat ceiling (`MemTotal`), wasting the highest-salience visual edge on a constant. `SharedTelemetryStore` also lacked a `mem_swap_used_gib` history ring and a clean non-overlapping `mem_reclaim_cache_gib` ring.
- **Fix criteria:**
  - Add a non-overlapping 6-segment `MemoryCompositionBar` (`Apps (Anon)`, `Shared/GPU (Shmem)`, `Kernel/Wired`, `Compressed (zram/zswap)`, `Reclaimable Cache`, `Free`) summing strictly to `MemTotal` with a brass `In use | Available` boundary tick.
  - Default `RAM history` (`Usage`) to **unstacked** `In use` (`2.0 px` Bordeaux + subtle `12%` wash) + dashed `Reclaimable cache` (`1.75 px` Brass) below a dashed `MemTotal` ceiling line, leaving open headroom canvas above.
  - Add PSI semantic status badge (`Healthy` / `Elevated` / `Thrashing`) and zram/zswap compression ratio summary.
  - Raise `psi_chart` and `swap_chart` to `96 px`, raise PSI minimum floor to `10%` with a `5%` amber reference line, add `mem_swap_used_gib` ring so scrubbed `Swap used` is truthful, and enable bidirectional linked hover across all 3 charts.
  - Return `None` for cursor when neither hovering nor pinning.

### `P0-4`: Decimal `nice_step` vs Binary (`MiB/s`) & Bits (`Mbps`) mismatch
- **Locations:** `crates/asusius-gui/src/chartmath.rs:13-73`; callers in `pages/memory.rs:556-579`, `pages/storage.rs:122-141`, `pages/network.rs:93-114, 360-377`.
- **Root cause:** `axis_span()` picks decimal `[1, 2, 2.5, 5, 10] × 10^k` steps on raw bytes/s (e.g. `50_000_000 B/s`). `fmt_rate_bps()` then divides by `1,048,576` (binary MiB), producing ugly repeating/fractional ticks:
  - Memory Swap: `0 B/s`, **`47.7 MiB/s`**, **`95.4 MiB/s`**, **`143.1 MiB/s`** (and `500 B/s / 1000 B/s / 1 KiB/s` at idle).
  - Storage: `0 B/s`, **`2.4 MiB/s`**, **`4.8 MiB/s`**, **`7.2 MiB/s`**, **`9.5 MiB/s`** at idle.
  - Network: **`24 / 49 / 73 / 98 KiB/s`** (`IfaceCard`) and **`244 / 488 / 732 / 977 KiB/s`** (`agg_chart`).
- **Fix criteria:** Unit-first Extended Wilkinson stepping (`AxisScaleKind::BinaryBytes`, `DecimalBits`, `BinaryCapacity`, `FahrenheitFromCelsius`) choosing the display unit **before** computing nice steps `[1, 2, 2.5, 5, 4]`.

### `P0-5`: Contradictory cold-start X-axis & monotonic `seen_span` Y-axis ratchet
- **Locations:** `crates/asusius-gui/src/charts.rs:633-647, 771-773, 851-897`.
- **Root cause:**
  - `draw_chart` always maps pixel `gl` to `t1 - window_s`, yet during the first 85% of warm-up replaces only the leftmost tick label with `"{elapsed} s window"`, printing **`16 s window   -90 s   -60 s   -30 s   now`** (two conflicting time scales on one axis!).
  - Measuring `"85 s window"` widens `gap`, causing intermediate ticks to vanish during warm-up and pop back later.
  - `if st.cfg.y_fixed.is_none() { st.seen_span = Some((ymin.min(smin), ymax.max(smax))); }` locks the Y-axis ceiling to the highest spike ever seen until the user switches time ranges.
- **Fix criteria:** Right-anchored fixed X-axis with consistent sexagesimal ticks (`-2m, -1m30s, -1m, -30s, now`), faint vertical session-start hairline, and truthful `"Collecting · 16s / 2m"` pill. Asymmetric hysteresis: immediate scale-up with `12%` headroom; scale-down when window peak falls below `45%` of current ceiling.

---

## P1 — Functional, Data & Readiness Defects

### `P1-1`: Fans & Temperatures `"Memory"` trace plots CPU temperature
- **Locations:** `crates/asusius-gui/src/pages/fanmon.rs:250, 268, 326` + `crates/asusius-gui/src/runtime.rs:574`.
- **Root cause:** `temp_chart` labels Series 3 `"Memory"`, but syncs `&store.temp_pkg`, which `runtime.rs:574` populates from `snap.cpu.temp_c` instead of `snap.fans.memory_temp_c.or(snap.mem.dimm_temp_c)`.
- **Fix criteria:** Add `store.temp_mem` ring fed from `snap.fans.memory_temp_c.or(snap.mem.dimm_temp_c)` and bind Series 3 to `&store.temp_mem`.

### `P1-2`: Storage page observability & usability gaps
- **Locations:** `crates/asusius-gui/src/pages/storage.rs:94-299, 607-652, 878-990`, `runtime.rs:387-388`, `widgets.rs:2457, 2476`.
- **Defects:**
  1. Duplicate live Read/Write values in `rate_legend` header and `top_strip`.
  2. `Busy %` (`io_ticks`) elevated as the second hero chart — misleads on parallel NVMe SSDs (hits 100% busy at queue depth 1 with `<0.2 ms` latency).
  3. True NVMe saturation (`await_ms`, `queue_depth`) and SMART health (`percentage_used`, `available_spare`, `media_errors`) buried inside collapsed `Device details`.
  4. `smart_power_on_hours` collected in `DiskSample` (`sampler.rs:345, 2020`) but never displayed anywhere.
  5. Unprivileged missing SMART fields silently fall back to `"Healthy"` in `Device details` instead of stating that privileged `nvme smart-log` is required.
  6. `store.disk_read` and `store.disk_write` (MiB/s rings) populated every tick but read by zero pages.
  7. No multi-drive selector bar when `disks.len() > 1`; mounts not annotated with their parent physical device.
  8. Analyzer map→table highlighting is one-way; hovering/clicking a table row does not highlight or drill into the map.
  9. `DiskUsageChart` depth-2 treemap tiles fill with blend `0.65` (`widgets.rs:2457`) while contrast calculation hardcodes `0.91` (`widgets.rs:2476`).
- **Fix criteria:** Single unified KPI strip, `rate_chart` + `await_chart` (`store.disk_await_ms`) linked small multiples, demoted `Active time` KPI with NVMe tooltip, visible SMART endurance/spare/errors/power-on-hours/thermal limit strip, parent-device mount annotation, fixed depth-2 contrast, and two-way analyzer table↔map interaction.

### `P1-3`: dGPU unit collision & squashed Graphics clock
- **Locations:** `crates/asusius-gui/src/pages/dgpu.rs:485-511`.
- **Defects:**
  - `thermals_chart` plots temperature (`°C`) and power (`W`) on a single unitless Y-axis (`unit_suffix: ""`) and ignores `temp_unit == "F"`.
  - `clocks_chart` plots Graphics clock (`210–2500 MHz`) and Memory clock (`7000–8000+ MHz`) on one shared scale, crushing core clock changes flat near the bottom.
- **Fix criteria:** Split into synchronized small multiples (`temp_chart` + `power_chart`, `gr_clock_chart` + `mem_clock_chart`) with linked hover crosshairs and °F support.

### `P1-4`: CPU `CoreGrid` ring capacity leaves 25% of every tile permanently blank
- **Locations:** `crates/asusius-gui/src/runtime.rs:487` (`SeriesRing::new(90)`), `crates/asusius-gui/src/charts.rs:1412` (`t0 = t1 - 60.0`).
- **Root cause:** At 2 Hz sampling on the CPU page, `90` samples hold only `45 s`, leaving the leftmost `15 s` (`25%`) of every `60 s` core sparkline permanently empty.
- **Fix criteria:** Allocate per-core rings with `TELEMETRY_RING_CAP` (`>= 120` samples at 2 Hz = full `60 s` window).

### `P1-5`: Battery `wear_chart` invalid color & `HistoryChart` Power band baseline
- **Locations:** `crates/asusius-gui/src/pages/battery.rs:1112`, `crates/asusius-gui/src/widgets.rs:2754, 2989-2999, 3284-3298`.
- **Defects:**
  - `wear_chart` passes color `"green"`, which `ChartPalette::series()` does not recognize, silently falling back to pink/Bordeaux instead of `"sage"`.
  - `HistoryChart` Power band draws no `0 W` baseline when signed (+/-) and fills to the band bottom (`-max W`) instead of `0 W`.
  - `HistoryChart` tooltip query runs `collect_sample_times()` (alloc + sort) on every query; pointer hover shows no vertical guide line.
- **Fix criteria:** Pass `"sage"`; draw `0 W` dashed baseline and anchor fill to `py_zero`; cache sorted `sample_times` in `set_data()`; add lightweight pointer hover guide.

---

## P2 — Polish, Units & Consistency Defects

- **`P2-1a`:** `draw_sleeping_sparkline_rail` (`charts.rs:473-482`) hardcodes `"20° 40° 60° 80° 100°"` Celsius even in `°F` mode.
- **`P2-1b`:** `FanCurveCanvas` (`widgets.rs:407-417, 505`) converts live temp badge to `°F`, while X-axis ticks and selected-point bubble stay in `°C`.
- **`P2-1c`:** `cpu.rs` and `fanmon.rs` temperature charts display non-round `°F` ticks (`68°, 104°, 140°, 176°, 212°`); `fanmon.rs:272, 289` initializes formatter with `"C"` instead of `load_prefs().temp_unit`.
- **`P2-1d`:** `cpu_fan.chart` and `gpu_fan.chart` hover tooltips reuse `fmt_rpm_axis`, displaying imprecise `"2.4k"` instead of exact `"2,450 rpm"`.
- **`P2-1e`:** `cpu.rs` `util_chart` stacked hover tooltip omits `"Total"`.
- **`P2-1f`:** `network.rs` `IfaceCard` has no color swatches distinguishing Receive vs Send traces.
- **`P2-1g`:** `pages/memory.rs:1626-1628` calls `set_y_fixed()` unconditionally on every 2 Hz tick; `pages/storage.rs:212-231` mutates labels and `set_pill_tone()` CSS classes unconditionally on every tick.
- **`P2-1h`:** `pages/cpu.rs` / `runtime.rs` name `store.cpu_mhz` stores **GHz** (`m / 1000.0`).
- **`P2-1i`:** `palette.rs` lacked a CVD-safe `"teal"` chart accent (`#5AA9B8` dark / `#1F6473` light), forcing charts to pair `primary + sage` (deuteranopia collision) or `teal + slate`.

---

## Verification Checklist
- [x] In-repo `:focus:focus-visible` allowlist and `set_focusable(false)` container hygiene implemented (`aa41934`, `03cfa8b`). External `bordeaux-gnome` `templates/gtk-4.0.css.tmpl` `row:focus-visible` tracked separately outside this repo.
- [x] Zero heap allocations during chart pointer motion, snapped-sample dirty dedupe, and transient hover-only `cairo::ImageSurface` static cache (`dca84dd`, `03cfa8b`).
- [x] `Memory`: non-overlapping 6-segment `MemoryCompositionBar`, unstacked `In use` + dashed `Reclaimable cache`, truthful scrubbed `Swap used`, PSI floor `>= 10%`, zero-CLS badge (`e28a7dc`, `b94aa9a`, `03cfa8b`).
- [x] `Storage`: binary-nice throughput + `await` latency synced charts, visible SMART endurance/spare/errors/power-on-hours with honest `"Online"` vs SMART-verified `"Healthy"`, two-way analyzer (`76136b1`, `03cfa8b`).
- [x] All monitor pages: unit-first Extended Wilkinson ticks, truthful cold-start X-axis, `°F` consistency, valid `"sage"`/`"teal"` palette roles, `temp_mem` wired, full 60 s `CoreGrid`, `WeakChart` hover-cycle cleanup (`dca84dd`, `08bbe68`, `f279dc0`, `fa54e97`, `38ad438`, `03cfa8b`).
- [x] Final `v1.9.0` isolated headless Mutter QA (`105/105`, `0` stderr, `0` NVIDIA maps; local FX608JHR `--measure` `Pss_Anon 20.73 MiB`, `SwapPss 0.00 MiB`, `RSS 74.30 MiB`, `PSS 50.13 MiB` due to host shared-lib pages; 5-sweep `--soak` `Pss_Anon 21.84 MiB`, `drift +0.27 MiB`, `RSS 75.31 MiB`, `PSS 51.09 MiB` — authoritative gate enforced on Ubuntu 24.04 CI) and live FX608JHR read-only verification (`status`, `capabilities`, `telemetry`, redacted `doctor --hardware-report` with zero host/user/home leaks) recorded on the release commit.
