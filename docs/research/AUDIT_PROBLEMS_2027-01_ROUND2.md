<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<!-- Copyright (C) Hamza Gouda -->

# Asusius UI/UX Audit Round 2 — Problem Ledger (2027-01)

**Base commit:** `bb1cfe5` (`main`, `v1.9.0` workspace version)
**Audit date:** 2027-01-02
**Source notes:** `build/review-notes.md` (`#11`–`#23`, following resolved Round 1 notes `#1`–`#10`)
**Scope:** Appearance switching & desktop CSS isolation, Night mode surface palette, data-table typography & chrome seams, sidebar navigation & desktop retraction, cross-page KPI hierarchy, calm CPU utilisation charting, Intel hybrid `CoreGrid` topology & analogous dense grids, `--review` done-state archiving, and lightweight pure-Cairo transitions.

This ledger documents every verified root cause from Round 2 with exact source locations, observed symptoms, why existing CI missed it, and concrete acceptance criteria. Companion design principles live in [UI_UX_SYSTEMS_AND_GTK4_MOTION_GUIDE.md](UI_UX_SYSTEMS_AND_GTK4_MOTION_GUIDE.md).

---

## Summary Table

| ID | Notes | Severity | Area | Root Cause | Primary Locations |
| --- | --- | --- | --- | --- | --- |
| `R2-1` | `#14`, `#15` | P0 | Merlot Day (Light mode) | `~/.config/gtk-4.0/gtk.css` at `PRIORITY_USER (800)` unconditionally shadows Asusius `base (600)` and `dark (601)` | `theme.rs:212–236`, `style.css:7–60`, `shell.rs:440–475` |
| `R2-2` | `#17` | P1 | White line in Processes | `.proc-frame` `box-shadow: inset 0 1px 0 @rim_highlight` paints `alpha(#FFFFFF, 0.72)` across zero-padding header | `monitor.css:128–133`, `style-dark.css:85–87`, `style.css:57` |
| `R2-3` | `#16` | P1 | Processes & KPI font | `Geist Mono 400 0.90em` forced beside `Geist SemiBold 0.94em` names and inside `.stat-cell-value` across monitor pages | `monitor.css:156–162`, `style.css:119–137` |
| `R2-4` | `#18` | P1 | Night mode surfaces | No `NIGHT_TASTE_HEX` override after `END GENERATED BORDEAUX PALETTE`; shadowed by `gtk.css` (`800`) | `style-dark.css:6–37`, `palette.rs:24–53, 152–168` |
| `R2-5` | `#11`, `#12`, `#13` | P1 | Sidebar layout & retract | 22 rows (~1,060 px) overflow; `Updates` belongs in bottom-docked `System`; `AdwNavigationSplitView` cannot retract on desktop | `shell.rs:643–781, 868–896`, `viewmodels.rs:46–240` |
| `R2-6` | `#19` | P1 | CPU Utilisation graph | Only `stacked: true` chart: 230 px tall, `dense_grid` (66 cells), `0.38→0.236` opaque fill + 3 thick strokes, endpoint on `series[0]` | `pages/cpu.rs:217–243`, `charts.rs:1203–1294, 1508–1579` |
| `R2-7` | `#20`, `#21`, `#23` | P1 | Monitor KPI hierarchy | CPU/dGPU/iGPU/Memory/Storage use flat `0.90em` mono `stat-strip`; FanMon/Network use oversized `2.60em` | `pages/mod.rs:183–241`, `cpu.rs`, `dgpu.rs`, `igpu.rs`, `memory.rs`, `storage.rs`, `fanmon.rs`, `network.rs` |
| `R2-8` | `#22` | P1 | Hybrid `CoreGrid` & dense grids | `sampler.rs:1138` drops physical `core_id`; `7+7+7+3` splits SMT pairs & mixes P+E; no heat tint or hover; flat sibling grids elsewhere | `sampler.rs:64–74, 1138`, `charts.rs:1798–2055`, `cpu.rs:570–613` |
| `R2-9` | Request | P2 | App transitions & review archive | `navigate_to` pre-evicts outgoing page before `GtkStack` can crossfade; `Graphics` lacks `GtkRevealer`; `ReviewNote` lacks `done` | `shell.rs:855–862, 1414–1423`, `review.rs:55–70, 515–547, 865–1113` |

---

## Detailed Findings

### `R2-1` (`#14`, `#15`): Switching to Merlot Day leaves the window dark and only recolors the Performance chip
- **Evidence:** Notes `#14`–`#17` logged `(light)` from `review.rs:1205` (`is_dark() == false`), proving `app.scheme::light`, `save_prefs`, and `adw::StyleManager::set_color_scheme(ForceLight)` all ran cleanly and `ThemeStyles::sync()` removed `style-dark.css`.
- **Root cause:** GTK4 loads `~/.config/gtk-4.0/gtk.css` unconditionally at `GTK_STYLE_PROVIDER_PRIORITY_USER (800)` even under `ForceLight` (GTK only gates `gtk-dark.css` on dark mode). `ThemeStyles::install` (`theme.rs:212–236`) installed `base` at `600` (`PRIORITY_APPLICATION`) and `dark` at `601`, so the user's dark Bordeaux GNOME `gtk.css` shadowed every Libadwaita `@define-color` (`window_bg_color`, `view_bg_color`, `headerbar_bg_color`, `sidebar_bg_color`, `card_bg_color`, `popover_bg_color`, `accent_*`).
- **Why only Performance changed:** `mood_perf_color`, `mood_balanced_color`, `mood_quiet_color`, `gold_color`, `tile_border`, and `rim_highlight` are Asusius-private tokens absent from `gtk.css`. When `style-dark.css` was removed, `.profile-chip.tone-performance` switched to dark burgundy text (`#7A1F2B`) on a still-dark `#2B2327` headerbar while every Libadwaita surface stayed dark.
- **Secondary leaks in `~/.config/gtk-4.0/gtk.css` (hardcoded dark rules not using `@define-color`):**
  - Missing Light `@define-color`s in `style.css`: `warning_*`, `error_*`, `destructive_*`, `success_*`, `headerbar_border_color`, `headerbar_shade_color`, `headerbar_darker_shade_color`, `sidebar_shade_color`, `sidebar_border_color`, `secondary_sidebar_*`, `card_shade_color`, `popover_shade_color`, `shade_color`, `scrollbar_outline_color`.
  - Hardcoded dark rules: `.card, card, list.boxed-list` shadow, `button.suggested-action` gradient/shadow, `button.destructive-action` colors, `switch` trough/slider gradients, `scale` trough/highlight/slider, `popover > contents` border (`#42353B`), `tooltip.background`, `scrollbar slider`, `selection`.
- **Why CI missed it:** Headless QA (`qa.rs`) runs inside an isolated `XDG_CONFIG_HOME` with no `~/.config/gtk-4.0/gtk.css`.
- **Acceptance criteria:** Lift `ThemeStyles` priorities to `PRIORITY_USER + 1..4`, define all Light/Dark Libadwaita semantic tokens, explicitly override the leaked widget rules in both `style.css` and `style-dark.css`, and add an automated headless screenshot regression test with a copied dark `gtk.css` inside isolated `$T/cfg-gtk/gtk-4.0/gtk.css`.

### `R2-2` (`#17`): Stark white horizontal line above `GtkColumnViewTitle` in Processes
- **Locations:** `crates/asusius-gui/resources/monitor.css:128–133`, `style-dark.css:85–87`, `style.css:57`.
- **Root cause:** `.proc-frame` is a zero-padding `GtkScrolledWindow` sitting flush against `columnview.proc-table > header`. It applied `box-shadow: inset 0 1px 0 @rim_highlight`, where Light `@rim_highlight` is `alpha(#FFFFFF, 0.72)`. Under `R2-1` that drew a bright 1 px white seam across a dark table header; even in clean Light/Dark mode a bright inset rim directly above a shaded column header looks like a rendering glitch.
- **Acceptance criteria:** Remove `box-shadow: inset 0 1px 0 @rim_highlight` from `.proc-frame` in both `monitor.css` and `style-dark.css` (affecting both Processes and Services cleanly).

### `R2-3` (`#16`): Uncomfortable thin monospace font on Processes table numbers and monitor stat cells
- **Locations:** `monitor.css:156–162`, `style.css:119–137`, `theme.rs:43–55`.
- **Root cause:** `columnview.proc-table label.numeric` forced `Geist Mono` weight `400` at `0.90em` directly beside `Geist SemiBold` `0.94em` app names, and `.stat-cell-value` / `.mono-num` forced `Geist Mono 400 0.90em/0.85em` onto ordinary UI numbers. Verified directly against the installed `Geist-SemiBold.ttf`: `Geist` natively ships OpenType `tnum` (tabular numerals).
- **Acceptance criteria:** Remove `font-family: "@MONO@", monospace` from `columnview.proc-table label.numeric` (match `0.94em` UI sans + `tnum`), `.stat-cell-value` (`0.95em` weight `500` UI sans + `tnum`), `.scale-value`, `.mono-num`, `.live-pill.numeric`, `.power-indicator label`, and `.quick-pill.gold label`. Reserve monospace strictly for literal code, logs, device IDs, and PCI addresses (`.mono`, `.device-id`, `.cmd`, `.prog-log`, `.curve-readout`). Dim zero/idle process table cells (`.cell-idle`).

### `R2-4` (`#18`): Night mode background colors lack atelier warmth and depth
- **Locations:** `crates/asusius-gui/resources/style-dark.css:6–37`, `crates/asusius-gui/src/palette.rs:24–53, 152–168`.
- **Root cause:** Morning already uses a post-marker `MORNING_TASTE_HEX` override (`#F6F2EA` / `#EFE9DF` / `#E6DDD0`) so `ci/brand-palette` (`tools/sync_tuf_palette.py --check`) stays green against `bordeaux-gnome`. Night had no equivalent override, staying on lighter dusty-mauve `#201A1D` / `#2B2327` (and at runtime on Hamza's desktop was further altered by `gtk.css` overriding `view_bg_color` to `#191416` and `headerbar_bg_color` to `#2B2327`).
- **Acceptance criteria:** Keep `BEGIN/END GENERATED BORDEAUX PALETTE` untouched; add `NIGHT_TASTE_HEX` in `palette.rs` and post-marker Night overrides in `style-dark.css` using a calmer warm-obsidian elevation ladder (`sidebar #100D0C` < `window/headerbar #14100F` < `card/view/dialog #1C1615` < `popover #251E1C`, `fg_0 #F2ECE4`, `fg_1 #C4B8AF`, `accent_text #D66B79`, `gold #C6A15B`), with full WCAG AA/AAA unit tests.

### `R2-5` (`#11`, `#12`, `#13`): Sidebar overflow, `Updates` placement, and missing retract button
- **Locations:** `shell.rs:643–781, 868–896`, `viewmodels.rs:46–240`.
- **Root cause:**
  - Round 1 moved `updates` into `NavSection::Overview` right below `dashboard`, which broke conceptual grouping (`Updates` belongs in `System`).
  - Full sidebar holds 22 item rows + 4 section headers + headerbar (~1,060 px), overflowing `660 px`, `800 px`, and even `1144 px` height windows so bottom `System` rows needed scrolling.
  - `adw::NavigationSplitView` only supports `collapsed` + `show_content` — it has **no** desktop sidebar retract API.
- **Acceptance criteria:** Return `updates` to `NavSection::System` (between `services` and `about`), dock the entire `SYSTEM` section (`Services`, `Updates`, `About`) in a pinned bottom container inside the sidebar (always visible without scrolling), and switch to `adw::OverlaySplitView` with a retract button in the sidebar headerbar, a show/toggle button in the content headerbar (visible when collapsed or hidden), and `F9` / `Ctrl+\` shortcuts.

### `R2-6` (`#19`): Processor `Utilisation` graph feels visually overwhelming
- **Locations:** `crates/asusius-gui/src/pages/cpu.rs:217–243`, `crates/asusius-gui/src/charts.rs:1203–1294, 1508–1579`.
- **Root cause:** CPU `util_chart` is the **only** `stacked: true` chart in the app, the tallest full-width canvas (`230 px`), uses `dense_grid: true` (`ph >= 140` activates half-step minor horizontal rules → **11 horizontal + 5 full-opacity vertical lines = 66-cell cage**), paints a `2.4×` heavier stacked fill (`0.38→0.236` dark / `0.26→0.161` light that never fades), strokes 3 opaque lines on top simultaneously (tangling into a rope at low idle), draws the live endpoint dot on `series[0]` (`User`) rather than total, and lacks linked hover with `clock_chart` / `temp_chart`.
- **Acceptance criteria:** Lower height to `170 px`, set `dense_grid: false`, soften vertical gridlines globally (`0.45×` alpha), soften stacked fills (`0.22→0.06` dark / `0.16→0.04` light), draw stacked endpoint dot at the total, default `Utilisation` to a calm single-series **`Total`** curve with a `[Total | Breakdown]` toggle for stacked `User`/`System`/`I/O wait`, and link hover across `util_chart`, `clock_chart`, and `temp_chart`.

### `R2-7` (`#20`, `#21`, `#23`): Flat or inconsistent KPI hierarchy across monitor pages
- **Locations:** `pages/mod.rs:183–241`, `cpu.rs`, `dgpu.rs`, `igpu.rs`, `memory.rs`, `storage.rs`, `fanmon.rs`, `network.rs`.
- **Root cause:** CPU (`Utilisation`), dGPU (`Utilisation`), iGPU (`Render busy` buried below chart), Memory (`In use`), and Storage (`Read`) rendered top-line KPIs with `.stat-cell-value` (`0.90em` regular mono — smaller than body text!), with an awkward `border-top` separating titles from hero metrics. Meanwhile `fanmon.rs` and `network.rs` used oversized `2.60em` `.stat-value`.
- **Acceptance criteria:** Introduce shared `hero_kpi_strip` (`2.0em` weight `600` UI sans `tnum` for primary metric, `1.32em` weight `600` UI sans `tnum` for secondary hero metrics, zero `border-top`), roll it out across all 7 telemetry monitor pages (plus normalize `fanmon.rs` / `network.rs` down from `2.60em`), and keep `.stat-strip` strictly for below-chart metadata strips. Add `on_breakpoint` to `CpuPage`.

### `R2-8` (`#22`): Hybrid `CoreGrid` topology gaps & analogous dense telemetry grids
- **Locations:** `crates/asusius-sys/src/sampler.rs:64–74, 1138`, `crates/asusius-gui/src/charts.rs:1798–2055`, `crates/asusius-gui/src/pages/cpu.rs:570–613`.
- **Root cause:** `sampler.rs:1138` read `topology/core_id` (`phys_id`) then discarded it — `CpuCoreTick` lacked `core_id: Option<u32>`. `cpu.rs` faked SMT indices with `p_idx % 2` and dumped 24 tiles into 7 columns (`7 + 7 + 7 + 3`), splitting P-core SMT sibling pairs across row breaks, mixing P-threads and E-cores on row 2, duplicating physical temps, leaving 4 empty holes, and rendering static un-tinted non-interactive boxes.
- **Analogous grids across the app:**
  - `fanmon.rs` `All sensors`: flat uncapped 4-col dump mixing CPU/GPU/NVMe/ACPI/RAM with no thermal bars.
  - `igpu.rs` `Engines` & client table: text-only engine `%` with no bars; `.numeric` accidentally applied to `comm_lbl`.
  - `dgpu.rs` process table: `.numeric` accidentally applied to `c_name`; hardcoded `"–"` `SM%` column; no VRAM share bars.
  - `memory.rs` `MemoryCompositionBar`, `App memory`, and 18-field details: no hover on composition bar, no share bars on top apps, ungrouped 18-cell details wall.
  - `storage.rs` SMART strip: text-only endurance/spare metrics.
  - `network.rs` Wi-Fi quality: text-only dBm/quality.
  - `processes.rs`: idle `0.0%` / `0 B/s` / `–` cells have the same visual weight as active consumers.
- **Acceptance criteria:** Expose `core_id: Option<u32>` in `CpuCoreTick`, group `CoreGrid` into balanced `Performance (8P · 16T)` and `Efficient (8E · 8T)` clusters with `[Cores | All threads]` toggle, dual-thread `T0`/`T1` split bars, pre-attentive heat tinting, and interactive hover tooltips; apply matching visual-first upgrades to every analogous grid above.

### `R2-9`: Transitions & `--review` done-note archiving
- **Locations:** `shell.rs:855–862, 1414–1423`, `services.rs:470–474`, `review.rs:55–70, 515–547, 865–1113`.
- **Root cause:** Main `GtkStack` ran `TransitionType::None (0ms)` because `navigate_to` pre-evicted the outgoing page before switching (`MAX_LIVE_PAGES = 2`), leaving nothing to crossfade from. The `Graphics` submenu swapped `set_visible` without `GtkRevealer`. `ReviewNote` had no `done` field, forcing resolved comments to stay pinned on screen or be deleted.
- **Acceptance criteria:** Use `StackTransitionType::Crossfade (150ms)` with `transition-running`-deferred LRU eviction (keeping `MAX_LIVE_PAGES == 2` and instant `force_park_inactive()` in QA), `GtkRevealer (170ms)` + CSS chevron rotation on `Graphics`, `150ms` Crossfade on `Services`, Couture Quiet `160–220ms` hover transitions, and `#[serde(default)] pub done: bool` in `review.rs` hiding resolved pins/rows by default while keeping them saved in `.json` and a `## Resolved (Done)` Markdown section with a live `Show done (M)` toggle.
