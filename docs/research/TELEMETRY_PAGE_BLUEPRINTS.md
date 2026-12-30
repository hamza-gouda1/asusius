<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<!-- Copyright (C) Hamza Gouda -->

# Asusius Page-by-Page Telemetry Blueprints & QA Checklist

Authoritative visual, semantic, and interaction specification for every telemetry page in `asusius-gui`, translating the findings in [`VISUALIZATION_AND_TELEMETRY_STUDY_NOTES.md`](VISUALIZATION_AND_TELEMETRY_STUDY_NOTES.md) and [`GTK4_CAIRO_PERFORMANCE_AND_FOCUS_GUIDE.md`](GTK4_CAIRO_PERFORMANCE_AND_FOCUS_GUIDE.md) into concrete Rust/Cairo widgets.

---

## Global Chart Standards (Every Page)
- **Stroke weights (Szafir 2018):** `2.0 px` primary line, `1.75 px` secondary line, `1.0 px` pixel-snapped gridlines (`~1.3:1` contrast).
- **Default series palette (CVD-safe Machado 2009):** `Bordeaux` (`primary`) → `Brass` (`gold`) → `Teal` (`teal`) → `Muted / Slate` with dash redundancy (`solid`, `[5,3]`/`[6,3]`, `[2,3]`, `[8,3,2,3]`).
- **X-axis:** Right-anchored fixed window with sexagesimal ticks (`-60s…now`, `-2m…now`, `-5m…now`), faint session-start hairline during warm-up, truthful `"Collecting · Xs / Xm"` pill (never mixed with full-window ticks).
- **Y-axis:** Unit-first Extended Wilkinson (`BinaryBytes`, `DecimalBits`, `BinaryCapacity`, `FahrenheitFromCelsius`), asymmetric hysteresis (`+12%` fast up; `< 45%` down), ceiling label collision suppression (`14 px`).
- **Hover:** VSync-coalesced `add_tick_callback`, zero-alloc `SeriesRing` lookup, transient hover-only `ImageSurface` dropped on `leave`/`unmap`, linked sibling crosshairs on multi-chart cards, zero-CLS fixed-width tabular readouts.
- **Empty / Sleeping / Error states:** Explicitly distinguish `0` (healthy idle) from `Sleeping (D3cold)` and `Unavailable` (no driver/permission).

---

## 1. Memory (`pages/memory.rs`)
- **3-second hero question:** *"Am I running out of RAM right now (experiencing pressure/thrashing), or is Linux usefully caching files?"*
- **Summary KPIs (4 cards):** `In use` (`MemTotal - MemAvailable`, % of RAM), `Available` (+ cached bytes), `Memory pressure` (`some avg10` + semantic pill: `Healthy` / `Elevated` / `Thrashing`), `Swap used` (of total + zram/zswap compression ratio when active).
- **Memory Composition Bar (non-overlapping, sums strictly to `MemTotal`):** `Apps (Anon)` (`primary`) | `Shared / GPU (Shmem)` (`teal`) | `Kernel / Wired` (`mauve`) | `Compressed` (`rose`, shown if > 0) | `Reclaimable Cache` (`gold`, computed as `max(0, Cached - Shmem)` clamped to `available_bytes` so `Shmem` is never double-counted) | `Free` (hollow dashed bay), with vertical brass tick dividing `In use | Available`.
- **RAM History (`Usage` default):** Unstacked `[0, MemTotal]` (`BinaryCapacity`), dashed `MemTotal` ceiling line, `In use` (`2.0 px` `primary`, subtle `12%` wash), `Reclaimable cache` (`1.75 px` `gold`, dashed `[5,3]`), open canvas headroom above. Inline readout row: `In use`, `Reclaimable cache`, `Available` (`total - used`).
- **RAM History (`Breakdown` mode):** Fixed `[0, MemTotal]`, 4 disjoint toggleable lines with dash redundancy: `Anonymous` (`primary`), `File cache` (`gold` dashed), `Shared / tmpfs` (`teal` dotted), `Kernel slab` (`slate` dash-dot).
- **Pressure & Swap (`96 px` charts):**
  - `Memory stalls`: PSI `some` (`primary`) + `full` (`gold` dashed), minimum floor **`10%`**, `5%` amber reference line.
  - `Swap activity`: `Swap in` (`teal`) + `Swap out` (`gold` dashed), `BinaryBytes` (`64 KiB/s` floor).
  - `Swap used` readout reads from `store.mem_swap_used_gib` at the scrubbed timestamp (100% truthful).
- **Interaction:** Bidirectional linked hover/pin across `ram_chart`, `psi_chart`, and `swap_chart` using cycle-free `WeakChart` references; permanently visible fixed-width `sample_badge` (`Live` ↔ `-12s` / `Pinned · -12s`, zero CLS).

## 2. Storage (`pages/storage.rs`)
- **3-second hero question:** *"Is my drive fast and responsive right now, and is my SSD physically healthy (endurance, thermals, zero media errors)?"*
- **Multi-drive switcher:** Linked pill bar (`All drives` + each disk) when `disks.len() > 1`.
- **Per-drive KPI strip (single row, no header duplication):** `Read` (rate + IOPS), `Write` (rate + IOPS), `Avg latency` (`await_ms`), `Active time` (`busy_pct` + `QD`), `Temperature` (`WCTEMP`/`CCTEMP` tooltip).
- **Synchronized small-multiples (linked crosshair):**
  - `Throughput` (`145 px`): `Read` (`primary`, subtle wash) + `Write` (`gold` dashed `[5,3]`), `BinaryBytes` (`1 MiB/s` floor).
  - `Latency` (`96 px`): `Avg latency` (`teal`, `ms`), `2 ms` floor, `1 ms` (NVMe nominal) and `10 ms` (warning) dashed reference guides.
- **NVMe Health & Endurance Strip:** Honest `"Online"` status badge when SMART is unavailable vs SMART-verified `"Healthy"`. `Write endurance used %` (explicitly labeled so never confused with free disk space), `Available spare %`, `Media errors` (`0` ok / `>0` err), `Power-on hours` (`smart_power_on_hours`), `Thermal limit` (`WCTEMP` / `CCTEMP`). Honest `"Requires privileged nvme smart-log"` note inside `Device details` when unavailable.
- **File systems:** Show parent disk badge (`nvme0n1p2` → `nvme0n1`) with `fs_type · source`, warn above `85%`.
- **Disk usage analyzer:** Fixed depth-2 treemap contrast (`0.65` blend), tooltip updates gated on `changed`, **two-way interaction** (hovering folder row highlights map tile; clicking row drills in).

## 3. Processor (`pages/cpu.rs`)
- **Hero question:** *"How hard is the CPU working, at what real clock/power, and is it throttled?"*
- **Utilisation chart:** Stacked `User` (`primary`), `System` (`gold`), `I/O wait` (`teal`), fixed `0–100%`, hover tooltip includes `Total`.
- **CoreGrid:** Per-core rings at `TELEMETRY_RING_CAP = 260` (`130 s` at 2 Hz, giving a full `60 s` tile with zero blank left gap).
- **Clock & Temp:** Asymmetric hysteresis on Clock GHz; `FahrenheitFromCelsius` on Temp when `°F`.

## 4. NVIDIA dGPU (`pages/dgpu.rs`) & Intel iGPU (`pages/igpu.rs`)
- **Hero question:** *"Is the dGPU awake or suspended (`D3cold`), which engine is busy, and is it power/thermally capped?"*
- **D3cold invariant:** Never wake a sleeping dGPU to poll sensors; show calm sleeping empty state.
- **Split dGPU small-multiples (linked crosshairs):**
  - Separate `Temperature` (`20–100°C`, `°F`-aware) and `Power` (`W`, `25 W` floor + dashed `power_limit_w` guide) — never mix `°C` and `W` on one axis!
  - Separate `Graphics clock` (`MHz`) and `Memory clock` (`MHz`) so core clocks aren't crushed flat under 7000+ MHz VRAM clocks.
- **iGPU:** Hysteresis on clock chart; zero-lag hover on both charts.

## 5. Fans & Temperatures (`pages/fanmon.rs`) & Fan Curves (`pages/fans.rs`)
- **Data accuracy:** `"Memory"` trace binds strictly to `store.temp_mem` (`memory_temp_c` / `dimm_temp_c`), never `store.temp_pkg`; GPU temperature binds to `store.temp_gpu` with honest `"Unavailable"` / `"Sleeping"` labels.
- **CVD-safe 4-series temps:** `CPU` (`primary` solid), `GPU` (`gold` dashed), `NVMe` (`teal` dotted), `Memory` (`muted` dash-dot).
- **Units & tooltips:** Initialize `temp_unit` from `load_prefs().temp_unit`; use `FahrenheitFromCelsius` in `°F` mode; fan hover tooltips show exact RPM (`2,450 rpm`) while Y-axis stays compact (`0, 2k, 4k, 6k`).
- **`FanCurveCanvas`:** Respect `°F` in X-axis ticks (`70°..210°`) and selected-point tooltip bubble.

## 6. Network (`pages/network.rs`)
- **Scales:** `BinaryBytes` (`64 KiB/s` / `1 MiB/s` floor) in `Bytes/s` mode; `DecimalBits` (`125 KB/s` = `1 Mbps` / `10 Mbps` floor) in `Bits/s` mode.
- **Legends:** Matching `legend_swatch_style` icons beside `Receive` (`primary`) and `Send` (`gold`) on every `IfaceCard`.

## 7. Battery (`pages/battery.rs`) & Dashboard (`pages/dashboard.rs`)
- **`wear_chart`:** Valid `"sage"` palette key (not `"green"`).
- **`HistoryChart`:** Cached sorted `sample_times`, crisp `0 W` dashed baseline on Power band, fill anchored to `py_zero`, lightweight coalesced pointer hover guide.
- **Dashboard:** Sleeping GPU thermal rail respects `°F` (`70°..210°` vs `20°..100°`); sparklines benefit from asymmetric hysteresis.

## 8. About (`pages/about.rs`) — System Specifications Blueprint
- **Hero question:** *"What hardware, firmware, memory, storage, and software stack is Asusius running on — without waking the dGPU or leaking serials?"*
- **Read-only `System specifications` group:**
  - **Processor:** CPU model, core/thread topology, cache summary.
  - **Memory:** usable RAM, swap total, and zram (`orig_bytes`, `compr_bytes`, `mem_used_total` compression ratio).
  - **Graphics:** iGPU/dGPU models and driver versions (reads `/sys/module/nvidia/version` without waking D3cold or polling suspended devices).
  - **Storage:** drive models, capacities, and interface — **never** serial numbers or WWNs.
  - **Display:** active monitors/resolution/refresh via GDK on hardware, or `FetchDisplayState` in fake mode.
  - **Battery health:** design vs full capacity, wear/health %, cycle count via `FetchBatteryAnalytics`.
  - **OS / Kernel / Session:** distro, kernel release, desktop/display server.
- **Fake-mode & export safety:** Guard `status.json` fallback behind `!is_fake_mode()`; replay cached `(last_dmi, last_caps)` in `navigate_to()`. Echo only safe, redacted specification fields in plain-text diagnostics and snapshot JSON.

---

## Adversarial QA Checklist
1. Switch `°C` ↔ `°F` across Dashboard (sleeping dGPU), CPU, dGPU, Fans & Temps, Fan Curves — verify zero mixed units.
2. Scrub `ram_chart` (`1m`, `2m`, `5m`), `psi_chart`, `swap_chart`, `rate_chart`, and `await_chart` — verify `< 1 ms` fluidity, zero layout shift, truthful `Swap used`.
3. Double-click actions and `Alt+Tab` away and back — verify zero outer window / pane / scrollview gold outlines.
4. `Tab` through interactive controls — verify crisp `2 px` inset gold (dark) / wine (light) ring strictly on the single focused widget.
5. Run headless Mutter `--qa-audit` (`105/105`), `--measure`, and `--soak --soak-sweeps 5` — verify `RSS <= 75 MiB`, `PSS <= 48 MiB`, `Pss_Anon <= 22 MiB`, `SwapPss <= 0.5 MiB`, drift `<= 5 MiB`, `0` NVIDIA maps, `0` stderr bytes.
6. Visually inspect both Dark and Light captures across `memory`, `storage`, `cpu`, `dgpu`, `igpu`, `fanmon`, `network`, `battery`, and `dashboard`.
