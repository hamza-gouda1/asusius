<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<!-- Copyright (C) Hamza Gouda -->

# UI/UX Systems & GTK4 Motion Field Guide

Reusable design, ergonomics, color-science, and GTK4/Libadwaita 1.5 engineering rules distilled from Asusius Round 2 research (`2027-01`). Pair with `GTK4_CAIRO_PERFORMANCE_AND_FOCUS_GUIDE.md` and `VISUALIZATION_AND_TELEMETRY_STUDY_NOTES.md`.

---

## 1. Dark Mode Color Science & User-Theme Isolation

### 1.1 Warm Obsidian Elevation Ladder (Avoiding Halation & Muddy Mauves)
- **Why not pure black (`#000000`):** 21:1 text contrast triggers **halation** (edge bloom/shimmering, especially tiring with astigmatism) and OLED black-smear during scrolling.
- **Elevation-by-lightness:** Drop shadows vanish on dark canvases; communicate depth by progressively lightening surfaces as they rise toward the user:

| Tier | Role | Hex | OKLCH Feel |
| --- | --- | --- | --- |
| `-1` | Sidebar rail & docked footer | `#100D0C` | Quietest framing chrome |
| `0` | Window & HeaderBar canvas | `#14100F` | Warm espresso-obsidian |
| `+1` | Cards, panels, views, dialogs | `#1C1615` | Subtle lift + `alpha(#F2ECE4, 0.095)` border |
| `+2` | Popovers, menus, thumbnails | `#251E1C` | Highest interactive plane |

- **Ink & chroma discipline:** Use soft warm off-white primary ink (`#F2ECE4`, ~15:1 on `#1C1615`, zero glare) and muted stone secondary ink (`#C4B8AF`). Desaturate dark-mode brand accents (`#D66B79` Bordeaux rose, `#C6A15B` brass, `#5AA9B8` teal) so colors do not optically vibrate against obsidian.

### 1.2 Protecting Dual-Theme Apps from `~/.config/gtk-4.0/gtk.css`
- GTK4 loads `~/.config/gtk-4.0/gtk.css` unconditionally at `GTK_STYLE_PROVIDER_PRIORITY_USER (800)` even when an app calls `AdwStyleManager::set_color_scheme(ForceLight)`. Only `gtk-dark.css` is gated on dark preference.
- **Rule for self-themed dual-mode GTK4 apps:**
  1. Register app base/dark/popover providers at `PRIORITY_USER + 1..4` (above `gtk.css`, only when the app owns a complete, WCAG-verified dual palette).
  2. Define **every** semantic Libadwaita `@define-color` (`warning_*`, `error_*`, `destructive_*`, `success_*`, `headerbar_*`, `sidebar_*`, `secondary_sidebar_*`, `card_shade_color`, `popover_shade_color`, `shade_color`, `scrollbar_outline_color`) in both Light and Dark sheets so zero tokens fall through to user CSS.
  3. Explicitly reset properties where external themes often hardcode gradients or borders (`button.suggested-action` `background-image: none`, `button.destructive-action`, `switch`, `scale`, `popover > contents` `border`, `tooltip.background`, `scrollbar slider`, `selection`).
  4. **Never edit generated brand-sync blocks:** keep `BEGIN/END GENERATED BORDEAUX PALETTE` untouched and place taste overrides (`MORNING_TASTE_HEX`, `NIGHT_TASTE_HEX`) immediately after the `END` marker so `tools/sync_tuf_palette.py --check` always passes.
  5. **Always test Light mode with a real dark `~/.config/gtk-4.0/gtk.css` copied into an isolated `XDG_CONFIG_HOME`** — clean CI containers cannot catch user-theme collisions.

---

## 2. Data-Table & Telemetry Typography

- **Tabular sans-serif (`tnum`) beats monospace in mixed UI tables:**
  - Monospace fonts give narrow letters (`i`, `l`, `1`) the same width as `m` and `W`, look thinner beside `SemiBold` proportional app names, waste horizontal space, and fatigue the eye during scanning.
  - Proportional UI sans (`Geist`) with OpenType `font-feature-settings: "tnum"` aligns every decimal and column rigidly while preserving natural rhythm and comfortable visual weight.
  - **Reserve monospace strictly for:** code snippets, shell commands, logs, hex hashes, device IDs, PCI addresses, and raw readouts inside tight canvas overlays where fixed character counts matter.
- **Match sibling optical sizes:** Keep numeric columns in `ColumnView` at the same `em` size as name columns (`0.94em`), never shrinking numbers down to `0.90em` monospace.
- **Pre-attentive idle dimming:** Apply subtle opacity dimming (`~0.42`) to zero/dash cells (`0.0%`, `0 B/s`, `–`) in dense tables so active consumers pop before the user reads a single number.

---

## 3. Telemetry Visual Hierarchy & Calm Time-Series Charts

### 3.1 Two-Tier Hero KPI Strip vs Below-Chart Metadata
- Never style top-line hero metrics (e.g., CPU `Utilisation`, dGPU `Utilisation`, iGPU `Render busy`, Memory `In use`, Storage `Read`) with compact mono `stat-strip` styling (`0.90em`), and never place a `border-top` rule between a panel title and its hero KPIs.
- Use one consistent scale across **every** monitor page:
  - **Primary KPI (index 0):** `2.0em`, weight `600`, UI sans `tnum`, `letter-spacing: -0.02em`.
  - **Secondary hero KPIs (indices 1..N):** `1.32em`, weight `600`, UI sans `tnum`.
  - **Below-chart metadata strips:** `0.95em`, weight `500`, UI sans `tnum`, separated cleanly by a subtle top rule.

### 3.2 High Data-Ink Time-Series Discipline (Tufte)
- **Avoid the 66-cell graph-paper cage:** Reserve half-step minor horizontal rules only for dense inspection contexts; keep vertical gridlines faint (`~0.45×` horizontal alpha) so the eye reads trends rather than rectangles.
- **Avoid stacked visual overload by default:** A full-width `230 px` 3-layer opaque stacked area (`0.38` alpha + 3 simultaneous thick strokes) turns low idle into a tangled rope and high load into a heavy slab. Default to a **single calm primary curve** (`165–175 px` tall, `0.16→0.02` wash) paired with a **`[Total | Breakdown]`** toggle when series decomposition is needed.
- **Endpoint honesty:** On stacked charts, anchor the live endpoint dot at the **cumulative total** (top contour), not `series[0]`.
- **Zero-padding header seam rule:** Never apply `box-shadow: inset 0 1px 0 @rim_highlight` to a zero-padding `GtkScrolledWindow` hosting a `ColumnView` header — the bright rim sits directly on top of the column titles and reads as a white bug line.

---

## 4. Hybrid Multi-Core CPU & Dense Telemetry Grid UX

### 4.1 Asymmetric Architecture Should Look Asymmetric
- Modern Intel hybrid CPUs combine **P-cores** (with SMT: 2 threads sharing 1 physical core, clock, and temperature) and **E-cores** (single-threaded efficiency clusters).
- Dumping all logical threads into a uniform `7+7+7+3` grid breaks SMT sibling pairs across rows, mixes P and E threads mid-row, duplicates temperatures, and leaves awkward orphan holes.
- **Better model:**
  1. Preserve real Linux `topology/core_id` in telemetry snapshots so SMT pairing works accurately on both Intel and AMD hardware.
  2. Split into labeled **Performance** and **Efficient** clusters with inline summaries (`avg % · avg GHz · max °C`) and balanced column counts (`4×2`, `8×2`, `8×1` — zero orphans).
  3. Default to **Physical Core view** (1 card per physical core; P-cores display a **dual-thread `T0`/`T1` split activity bar**, single clock, single physical temp, and sparkline) with a **`[Cores | All threads]`** toggle for full logical inspection.
  4. Encode load **pre-attentively** with a soft luminance/heat tint (Bordeaux/Brass ramp scaled smoothly by utilization) plus an interactive hover card showing exact thread/user/sys/I/O breakdown (`0%` idle CPU).

### 4.2 Extending Visual-First Density Across Sibling Pages
- **Sensors (`All sensors`):** Group by subsystem (`CPU`, `GPU`, `Storage`, `Memory & Board`) with inline thermal range bars (`20–100 °C`).
- **GPU Engines & Processes:** Add inline proportional utilization/VRAM `Meter` bars; never attach `.numeric` to process name labels; omit permanently empty columns (`SM%` when N/A).
- **Memory:** Pair composition bar segments with interactive hover tooltips (exact GiB & `%`); add share bars to top apps; organize 18-field `/proc/meminfo` details into labeled groups (`Processes`, `File cache`, `Kernel`, `Swap & VM`).
- **Storage SMART & Wi-Fi:** Pair endurance/spare percentages with compact visual status bars and Wi-Fi dBm text with a 4-bar signal strength glyph.

---

## 5. Adaptive Navigation & Lightweight Pure-Cairo Motion

### 5.1 Collapsible Desktop Sidebar + Pinned System Section
- **`AdwOverlaySplitView` vs `AdwNavigationSplitView`:** Use `AdwNavigationSplitView` only for mobile-style master-detail drill-downs. Use **`AdwOverlaySplitView`** when users must retract/hide the sidebar on desktop as well as use an overlay drawer on narrow viewports (`pin_sidebar = false` auto-hides the drawer when crossing into `collapsed = true` and restores it when widening).
- Pack a retract button inside the sidebar headerbar and a show/toggle button at the start of the content headerbar (visible when collapsed or hidden), bound to `F9` and `Ctrl+\`.
- **Preventing bottom-section scroll burial:** Dock the `System` group (`Services`, `Updates`, `About`) in a pinned bottom container below the scrollable main `ListBox` (sharing `.navigation-sidebar` styling and synchronizing single selection across both lists via a re-entrancy guard). Pending update badges remain visible without scrolling at every viewport height while keeping `Updates` semantically under `System`.

### 5.2 Smooth Pure-Cairo Transitions (`0%` Idle CPU, `MAX_LIVE_PAGES = 2`)
Under pure-Cairo software rendering, avoid heavy `SlideLeftRight` whole-page transitions and never animate layout-affecting properties (`width`, `height`, `margin`, `padding`). Prefer:
1. **`GtkStack` `Crossfade` (`150 ms`):** Defer LRU page eviction until `stack.connect_transition_running_notify` reports `false` (keeping the outgoing page protected during the fade, or evicting immediately when animations are disabled). Keep `force_park_inactive()` synchronous for QA/soak gates.
2. **`GtkRevealer` (`SlideDown`, `170 ms`) for sidebar submenus:** Move `min-height` and vertical padding from `.navigation-sidebar > row.sidebar-subrow` onto the revealed inner box so closed rows leave zero `36 px` ghost gap; hide the row only when `!reveals_child() && !is_child_revealed()`. Rotate a single `pan-down-symbolic` chevron via CSS `transform: rotate(-90deg)`.
3. **Couture Quiet micro-transitions (`160–220 ms cubic-bezier(0.22, 1, 0.36, 1)`):** Only compositor/paint-friendly properties (`background-color`, `border-color`, `box-shadow`, `color`, `opacity`, `transform`). Native GTK/Libadwaita transitions automatically honor `gtk-enable-animations = false` (Reduce Motion).

---

## 6. Verification & Regression Checklist
- [ ] `python3 tools/sync_tuf_palette.py --source <bordeaux-gnome> --target . --check` exits `0`.
- [ ] WCAG AA/AAA matrix passes for **both** `MORNING_TASTE_HEX` and `NIGHT_TASTE_HEX`.
- [ ] Headless Wayland `--qa-audit`: `105/105`, `0` stderr bytes, `0` NVIDIA maps.
- [ ] Headless Wayland `--soak`: `RSS <= 75 MiB`, `PSS <= 48 MiB`, `Pss_Anon <= 22 MiB`, `SwapPss <= 0.5 MiB`, drift `<= 5 MiB` (confirms crossfade deferred eviction causes zero leaks).
- [ ] Merlot-Day regression test WITH a real dark `~/.config/gtk-4.0/gtk.css` copied into isolated `XDG_CONFIG_HOME`: zero dark bleed on surfaces, switches, scales, buttons, or popovers; zero white seam above `GtkColumnViewTitle`.
- [ ] Visual inspection of Dark, Light, Narrow, and key monitor pages (`Dashboard`, `Processes`, `Processor`, `Memory`, `dGPU`, `iGPU`, `Fans`, `Storage`, `Network`).
