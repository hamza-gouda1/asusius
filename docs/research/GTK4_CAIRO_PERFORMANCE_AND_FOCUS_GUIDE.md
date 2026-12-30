<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<!-- Copyright (C) Hamza Gouda -->

# GTK4 / Libadwaita Engineering Field Guide: Zero-Lag Pure-Cairo Charts & Focus Hygiene

Practical, version-verified patterns for **GTK 4.14.5**, **Libadwaita 1.5.0**, **`gtk4-rs 0.10` (`v4_14`)**, and **`libadwaita 0.8` (`v1_5`)** under a strict low-memory pure-Cairo budget (`Pss_Anon <= 22 MiB`, `0%` idle CPU).

---

## Part 1 — Focus Outlines (`:focus-visible` vs `:focus`) & Container Rings

### 1.1 Crucial GTK4 Difference from Web CSS
In GTK4 (`gtk/gtk/gtkwindow.c`), `gtk_window_set_focus_visible()` propagates `GTK_STATE_FLAG_FOCUS_VISIBLE` (`8192`) to **every ancestor widget up to `GtkWindow`**:

```c
for (widget = priv->focus_widget; widget; widget = gtk_widget_get_parent (widget)) {
  if (priv->focus_visible)
    gtk_widget_set_state_flags (widget, GTK_STATE_FLAG_FOCUS_VISIBLE, FALSE);
  else
    gtk_widget_unset_state_flags (widget, GTK_STATE_FLAG_FOCUS_VISIBLE);
}
```

Verified empirically on GTK 4.14.5 (`Window -> ScrolledWindow -> Viewport -> Box -> Button`):

| Widget | `:focus` (`FOCUSED`) | `:focus-visible` | `:focus-within` |
| --- | --- | --- | --- |
| `GtkWindow` | `False` | **`True`** | `True` |
| `GtkScrolledWindow` | `False` | **`True`** | `True` |
| `GtkViewport` | `False` | **`True`** | `True` |
| `GtkBox` | `False` | **`True`** | `True` |
| `GtkButton` (focused) | **`True`** | **`True`** | `True` |

- **Never write bare `*:focus-visible` or `row:focus-visible` in GTK4 CSS.**
- Every time `GtkWindow:focus-visible` turns `TRUE` (window creation, pressing `Alt`, returning via `Alt+Tab`, or a key press that moves focus), **every matching ancestor** lights up with a focus ring simultaneously.

### 1.2 Container Focus-Fallback Traps
Measured GTK 4.14.5 / Libadwaita 1.5.0 defaults:

| Widget | `focusable` | `can_focus` | `focus_on_click` |
| --- | --- | --- | --- |
| `GtkScrolledWindow` | **`True`** | `True` | `True` |
| `GtkListBox` | **`True`** | `True` | `True` |
| `GtkListBoxRow` / `AdwActionRow` | `True` | `True` | `True` |
| `GtkFlowBoxChild` | `True` | `True` | `True` |
| `GtkWindow`, `GtkViewport`, `GtkFlowBox`, `AdwNavigationSplitView` | `False` | `True` | `True` |

- **Property rule:** `set_focusable(false)` stops *the container itself* from catching focus while keeping children fully keyboard-accessible. **Never** call `set_can_focus(false)` on a container holding interactive widgets — that disables keyboard focus for the entire subtree.
- When a `GtkScrolledWindow` wraps interactive widgets (pages, forms, sidebar), call `scrolled.set_focusable(false)`. `GtkViewport:scroll-to-focus` remains `true` so focused children scroll cleanly into view (WCAG 2.4.11).
- On structural `GtkListBox` widgets whose rows or inner controls handle focus, call `listbox.set_focusable(false)`.

### 1.3 Libadwaita 1.5-Aligned CSS Pattern (WCAG 2.4.7 / 2.4.11)
Always qualify `:focus-visible` with `:focus` on an explicit interactive-leaf allowlist (using `:focus-within` strictly for composite inputs like `entry`, `spinbutton`, and `tabboxchild`):

```css
button:focus:focus-visible,
row:focus:focus-visible,
flowboxchild:focus:focus-visible,
switch:focus:focus-visible,
checkbutton:focus:focus-visible,
link:focus:focus-visible,
menubutton > button:focus:focus-visible,
dropdown > button:focus:focus-visible,
expander-widget:focus:focus-visible > box > title,
expander > title:focus:focus-visible,
tabbar tabbox > tabboxchild:focus-within:focus-visible,
columnview:focus:focus-visible,
entry:focus-within,
spinbutton:focus-within,
drawingarea.chart:focus:focus-visible,
drawingarea.disk-map:focus:focus-visible,
drawingarea.curve-canvas:focus:focus-visible {
  outline: 2px solid alpha(@gold_color, 0.90);
  outline-offset: -2px; /* inset avoids scroll-container edge clipping */
}

scale:focus:focus-visible > trough {
  outline: 2px solid alpha(@gold_color, 0.90);
  outline-offset: 2px;
}
```

### 1.4 Pointer vs. Keyboard Ergonomics & CSS Priority Layering
- Call `widget.set_focus_on_click(false)` on headerbar buttons, chart canvases, and custom drawing areas so pointer clicks never steal focus or paint outlines on click while `Tab` / arrow navigation stays intact.
- **Never** call `window.set_focus_visible(false)` — that breaks WCAG 2.4.7 keyboard visibility.
- Remember GTK CSS priority order: `PRIORITY_USER (800)` (`~/.config/gtk-4.0/gtk.css`) overrides `PRIORITY_APPLICATION (600)`. Always check user themes for bare `row:focus-visible` rules if a double outline appears on `AdwActionRow` containers while an inner switch/button is focused.

---

## Part 2 — High-Frequency Hover/Crosshair Performance Under `<= 22 MiB Pss_Anon`

### 2.1 Why Naive `GtkDrawingArea` Hover Scrubbing Lags
1. **Full-surface CPU re-rasterization:** Every `queue_draw()` creates a fresh `GskCairoNode` with no dirty-rect caching. Drawing a 1 px vertical crosshair forces Cairo to re-stroke every Bezier curve, rebuild every gradient, and re-shape every Pango axis tick on every motion event.
2. **Heap allocation storms on `connect_motion`:** Cloning ring buffers (`to_slices()` → 2 `Vec<f64>`s per series) on 60–1000 Hz mouse events fragments glibc heap and competes with the main thread.
3. **Mutex contention:** Locking a shared telemetry mutex inside `connect_motion` stalls the UI thread behind background sampler writes.
4. **GTK layout thrashing:** Calling `widget.set_visible()` or changing variable-width `GtkLabel` text triggers `gtk_widget_queue_resize()` all the way up parent boxes, shifting sibling panels underneath the pointer. Calling `set_markup()` parses XML and allocates a fresh `PangoAttrList` on every frame.

### 2.2 Architecture Tradeoff Matrix (800×240 Chart @ 2× HiDPI)

| Approach | Hover CPU / Frame | Steady-State RAM / Chart | Fractional HiDPI Crispness | Verdict for Asusius (`<= 22 MiB`) |
| --- | --- | --- | --- | --- |
| Naive `DrawingArea` full redraw | **High** (8–25 ms) | ~0 KiB | Crisp | Laggy on 3-chart scrub |
| `cairo::RecordingSurface` replay | **High** (re-rasterizes everything!) | ~40 KiB | Crisp | **TRAP — avoid** |
| Persistent `cairo::ImageSurface` cache | Very low (< 0.5 ms) | **3.1 MiB/chart** (15+ MiB for 5 charts!) | Must rescale on factor change | **Blows RAM budget** |
| **Transient hover-only `cairo::ImageSurface` cache** (drop on `leave`/`unmap`) | **< 0.5 ms** (single blit + 1 px hairline + dots) | **0.00 MiB idle / soak** (~0.8–3 MiB only on the 1 hovered chart) | Created at `area.scale_factor()` | **BEST for pure-Cairo renderer** |
| Native GTK 4.14 `WidgetImpl::snapshot` (`GskPath` + cached `gsk::RenderNode`) | **Near 0%** (GPU ubershader + glyph atlas) | ~10–30 KiB | Vector-perfect | Best future option if using `ngl`/`vulkan` renderer |

### 2.3 The 4-Pillar Zero-Lag Pure-Cairo Pattern
1. **Zero-alloc ring queries:** Iterate `VecDeque::as_slices()` directly. Use `partition_point()` binary search for `nearest_sample(ts, max_dist)` ($O(\log N)$, `0` allocs) and `window_points_into()` writing straight into pre-allocated scratch buffers `buf_x` / `buf_y`.
2. **VSync-coalesced motion (`add_tick_callback`) + dirty-index dedup:**
   - Inside `connect_motion`: store `Some(x)` in a `Cell<Option<f64>>` and arm a **one-shot** `widget.add_tick_callback(...)` returning `glib::ControlFlow::Break`.
   - Inside the tick callback: map `x` → snapped sample timestamp `snapped_t`; skip `queue_draw()` and label callbacks completely when `snapped_t == last_snapped_t`.
   - On pointer stop, `ControlFlow::Break` removes the callback → **`0%` idle CPU**.
3. **Transient hover-only static-layer `ImageSurface`:**
   - Key: `(data_serial, width_px, height_px, scale_factor, is_dark, window_bits)`.
   - While `hover_active || external_cache_hint`: render gridlines, reference lines, ticks, curves, and gradients once into an `ImageSurface` at device scale; on each crosshair frame, `blit` the cached surface + draw only the pixel-snapped (`Antialias::None`, `x.floor() + 0.5`) crosshair, dots, and floating tooltip pill.
   - On `leave` (when unpinned) and `unmap`: set `static_cache = None` immediately so idle memory returns to `0.00 MiB`. Attach `connect_unmap` and `connect_destroy` **unconditionally** (outside `if hover_enabled`) and clear caches + callbacks so `Rc<RefCell<...>>` cycles break on page or window disposal.
4. **Zero-CLS readouts:**
   - Never toggle `set_visible()` on hover pills/badges. Keep a fixed-width slot (`width_chars`, `xalign`) and update text/tone in place with string-equality guards (`if lbl.text() != next`).
   - Apply `font-feature-settings: "tnum"` (and `font-variant-numeric: tabular-nums`) once in CSS so live digits never jitter horizontally.
   - Use **regular-weight** monospace only (`font-weight: 400`) under strict RAM budgets so GTK/fontconfig does not map a second bold monospace `.ttf` face (+~1.5 MiB RSS).

---

## Part 3 — Widget & Window `Rc` Lifecycle Hygiene

1. **Cycle-free linked hover (`WeakChart`):** Sibling charts sharing a hover crosshair (e.g., `Memory` RAM/PSI/Swap, `Storage` Throughput/Latency, `dGPU` Temp/Power and clocks) store weak references (`WeakChart`), never strong `Rc` cross-references. Disposing any page releases its charts immediately even while other pages stay live.
2. **Weak `WindowState` in closures & async loops:** Window actions, `close_request`, and `spawn_local` IPC/event loops capture `Rc::downgrade(&state)` (and a weak window handle), exiting cleanly when `win.upgrade().is_none()`.
3. **Explicit `connect_destroy` teardown:**
   - `win.connect_destroy` drains `park_timers`, invokes `on_disposed()` on live pages, clears the page map, and sends `GuiCommand::Shutdown`.
   - Custom Cairo canvases (`Chart`, `FanCurveCanvas`, `DiskUsageChart`) clear stored callbacks and transient surfaces inside `connect_destroy` unconditionally (not gated on hover flags).
4. **Cross-page preference sync:** Broadcast mutable global preferences (e.g., `°C` / `°F` via `on_temp_unit_changed`) to all live pages and initialize newly constructed pages from `load_prefs()`.
