<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<!-- Copyright (C) Hamza Gouda -->

# Industry UI/UX Benchmark & Design-System Study Notes (2027-01)

A permanent reference comparing published design standards from leading engineering and design organizations (**Apple HIG**, **Linear**, **Vercel Geist**, **Stripe**, **GitHub Primer**, **IBM Carbon**, **Grafana/Datadog**, **Mission Center**, **GNOME HIG / Libadwaita 1.5**, **Material Design 3**, and **Nielsen Norman Group**), noting exactly **what Asusius adopts**, **what Asusius deliberately rejects**, and **why**.

Companion documents:
- Problem ledger: [AUDIT_PROBLEMS_2027-01_ROUND2.md](AUDIT_PROBLEMS_2027-01_ROUND2.md)
- Implementation field guide: [UI_UX_SYSTEMS_AND_GTK4_MOTION_GUIDE.md](UI_UX_SYSTEMS_AND_GTK4_MOTION_GUIDE.md)

---

## 1. Apple Human Interface Guidelines (macOS)

- **Core principles:** *Clarity, Deference, Depth* — interface chrome recedes so live content and data lead.
- **Semantic color tokens:** Never bind raw hex literals inside component rules; separate role tokens (`window_bg`, `card_bg`, `fg_0`, `fg_1`, `accent`) so Light and Dark modes adapt atomically.
- **Adaptive sidebars & split views:** Multi-column split views with collapsible sidebars, neutral icon rendering, and **at most two nesting levels** using clean disclosure controls.
- **Reading-order typography:** Visual hierarchy follows top-to-bottom / leading-to-trailing reading order (Large Title / Primary KPI → Secondary KPIs → Body → Caption).
- **Motion:** Purposeful, subtle, interruptible physics-based spring animations (critically damped `ratio ≈ 1.0` for crisp toggles, avoiding gratuitous bounce on desktop tools).

**Asusius decision:** Adopt semantic token discipline, retractable `AdwOverlaySplitView` sidebar with 2-level `Graphics` disclosure, reading-order KPI hierarchy, and restrained desktop motion.

---

## 2. Linear (2024 Redesign & LCH Theme System — Karri Saarinen)

- **Perceptually uniform color space (LCH / OKLCH):** Traditional HSL lightness is perceptually uneven across hues; LCH ensures equal numeric lightness looks equally bright.
- **3-input theme thinking:** Deriving surface ladders systematically from base tone, accent, and contrast avoids ad-hoc hand-picked grays.
- **Calm density:** Replaced boxy, saturated gray panels with quiet monochromatic layers separated by low-opacity hairline borders (`6–12%` alpha), eliminating visual competition with real content.
- **Inverted-L navigation chrome:** Streamlined sidebar and header proportions preserve scan-readiness in dense desktop workflows.
- **Snappy feedback:** Fast `~150 ms` hover and view transitions feel immediate and refined rather than theatrical.

**Asusius decision:** Adopt the calm monochromatic elevation ladder (`#100D0C < #14100F < #1C1615 < #251E1C`), `alpha(#F2ECE4, 0.095)` hairlines, tighter sidebar rhythm, and `~140–170 ms` transitions.

---

## 3. Vercel Geist Design System

- **Swiss clarity & type pairing:** `Geist Sans` for UI copy and headings; `Geist Mono` reserved strictly for code, IDs, and technical literals.
- **Weight restraint:** Caps primary UI weights at `400 / 500 / 600` (omitting heavy `700+`), leaning on size contrast and tight display tracking (`-0.02em`) instead of loudness.
- **Universal tabular numerals (`tnum`):** Applied to tables, counters, timestamps, and live metrics so decimals align vertically with zero horizontal jitter.
- **Isolated status color:** Reserve bright semantic hues for compact dots, pills, or thresholds — never flood whole cards.
- **Explicit rejection — pure `#000000` black canvas:** Vercel's developer web aesthetic uses `#000000` dark surfaces, which creates extreme `21:1` halation (eye bloom/strain, especially with astigmatism) and OLED scroll smear during long desktop monitoring sessions. Asusius uses **warm obsidian (`#14100F` / `#1C1615`)** instead.

**Asusius decision:** Adopt `Geist` (`400/500/600`) + `tnum` on tables/KPIs, tight `-0.02em` hero tracking, compact status pills, and monospace strictly for code/IDs; **reject `#000000`**.

---

## 4. Stripe & GitHub Primer (Data Tables, Spacing & Dark-Mode Optics)

- **Strict `4 px / 8 px` grid:** Consistent rhythm across headers, cards, row heights, and padding.
- **Stripe tabular clarity:** Generous row readability, right-aligned numeric columns, left-aligned text columns, hairline horizontal dividers, and zero heavy vertical cell borders.
- **GitHub Primer dark hierarchy:** Flat border-forward surface elevation separating panels cleanly at high density without relying on invisible dark drop shadows.
- **Irradiation illusion & optical weight compensation:** Bright text on dark backgrounds blooms optically on the retina and appears bolder than dark text on light backgrounds. Pair soft off-white ink (`#F2ECE4` rather than `#FFFFFF`) with regular weight (`400`) on numeric table cells so counters stay crisp without clogging or glare.

**Asusius decision:** Keep `ColumnView` numeric cells in `Geist` weight `400` at `0.94em` (matching `Name` column optical size) with `tnum`, remove the harsh `.proc-frame` top rim seam, and dim zero/idle cells (`opacity: 0.42`).

---

## 5. IBM Carbon Data Visualization, Edward Tufte & Stephen Few

- **Line charts over stacked areas by default:** Stacked layers above index `0` lose a flat baseline; viewers judge perpendicular band thickness rather than vertical value (*sine illusion*, VanderPlas & Hofmann 2015). Prefer single clean lines or unstacked comparisons with an explicit toggle for breakdowns.
- **Data-ink ratio & dashboard clutter (Tufte / Few):** Remove redundant borders, heavy minor sub-grids, and opaque decorative fills; keep gridlines thin and recessive (`~0.45×` alpha on vertical rules).
- **Aspect ratio honesty (Cleveland):** Banking time-series slopes prevents overly tall/compressed canvases from exaggerating idle noise or flattening real spikes.
- **WCAG 1.4.11 accessibility:** Maintain `≥ 3:1` contrast on meaningful graphic strokes/UI boundaries alongside dash/shape redundancy so color is never the sole channel.

**Asusius decision:** Lower CPU `Utilisation` from `230 px` to `170 px`, disable `dense_grid` minor sub-rules, soften vertical gridlines globally, default to a single calm `Total` curve with `[Total | Breakdown]`, and anchor stacked endpoint dots at the cumulative total.

---

## 6. Grafana, Datadog & Mission Center (Telemetry & Hybrid CPU UX)

- **Inverted-pyramid hierarchy & USE/RED signals:** Put macro health (**Utilization, Saturation, Errors**) at the top-left; tuck granular tables, raw logs, and secondary diagnostics lower or behind progressive disclosure.
- **1-second Stat panels:** Primary figure + unit + subtle contextual trend/sparkline; never paint an entire panel loud red for a single threshold crossing.
- **Solving multi-core overload (Miller's Law, 4–7 chunks):**
  - Uniform flat grids break down at `24+` logical threads, especially on Intel hybrid CPUs (`P-cores` with SMT vs single-threaded `E-cores`).
  - Mission Center's toggleable overview/per-thread grid pattern works best when upgraded with **topological clustering**: separate **Performance** and **Efficient** banks with inline cluster summaries (`avg % · avg GHz · max °C`), pair SMT siblings cleanly into physical cores using real Linux `topology/core_id`, encode activity pre-attentively with subtle heat tinting, and offer drill-down hover cards plus a `[Cores | All threads]` toggle.

**Asusius decision:** Roll out unified `hero_kpi_strip` (`2.0em` primary / `1.32em` secondary) across all monitor pages, expose `core_id` in `CpuCoreTick`, cluster `CoreGrid` into `8P + 8E` bands, and extend visual-first cues to sensors, GPU engines/processes, memory breakdown, SMART wear, and Wi-Fi signal.

---

## 7. GNOME HIG / Libadwaita 1.5, Material Design 3 & Nielsen Norman Group (Navigation & Desktop Motion)

- **`AdwOverlaySplitView` vs `AdwNavigationSplitView`:** Use `AdwOverlaySplitView` for a sidebar that must **both** retract on wide desktop windows and collapse into an overlay drawer on narrow viewports (`AdwBreakpoint`).
- **Pinned bottom navigation utility area:** Keep a vertical `GtkBox` with an expanding `GtkScrolledWindow` above a stationary docked bottom section so critical bottom-group items (`System`: `Services`, `Updates`, `About`) never require scrolling.
- **Desktop motion pacing (NN/g & M3):** Desktop transitions must be **faster** than mobile because larger viewports magnify lag and users work in long sessions:
  - Micro-interactions (hover, border, active tint): **`100–160 ms`** (Couture Quiet `160–220 ms` border/tint ease-out).
  - View crossfades: **`140–160 ms`** (`GtkStack` `Crossfade`).
  - Drawer / submenu reveals: **`170–220 ms`** (`GtkRevealer` `SlideDown`, `cubic-bezier(0.22, 1, 0.36, 1)`).
  - Reduced motion: automatically collapse spatial movement via native `gtk-enable-animations = false`.
- **Pure-Cairo (`GSK_RENDERER=cairo`) constraint:** Avoid animating layout-affecting CSS properties (`width`, `height`, `margin`, `padding`) and heavy full-window slides; defer `MAX_LIVE_PAGES = 2` LRU eviction until `transition-running` turns `false` and verify zero leaks under `--soak`.

---

## 8. Decision Ledger (Benchmark → Asusius Round 2)

| External Benchmark | Adopted Pattern | Asusius Implementation |
| --- | --- | --- |
| Linear OKLCH + Warm Obsidian | Calmed surface elevation ladder, hairline borders | `NIGHT_TASTE_HEX` (`#100D0C < #14100F < #1C1615 < #251E1C`) |
| Apple HIG semantic tokens | Self-contained dual theme isolated from user overrides | `ThemeStyles` at `PRIORITY_USER + 1..4` + complete Light/Dark tokens |
| Vercel Geist + Stripe + Primer | `Geist` `tnum` tables, weight `400`, idle dimming | `monitor.css` `proc-table label.numeric` (`0.94em` sans `tnum`, `.cell-idle`) |
| Tufte + Few + IBM Carbon | High data-ink lines over opaque stacked slabs | `cpu.rs` `170 px`, `dense_grid: false`, `[Total | Breakdown]`, faint V-grid |
| Grafana + Mission Center + Miller's Law | 2-tier KPI hero + clustered hybrid P/E cores | `hero_kpi_strip` (`2.0em`/`1.32em`) + physical SMT `CoreGrid` |
| GNOME HIG / Libadwaita 1.5 | Retractable desktop sidebar + pinned `System` dock | `AdwOverlaySplitView` (`F9`/`Ctrl+\`) + `.sidebar-system-dock` |
| NN/g + M3 desktop motion | Snappy `140–220 ms` non-layout transitions | `GtkStack` `Crossfade (140 ms)`, `GtkRevealer (170 ms)`, Couture Quiet CSS |
