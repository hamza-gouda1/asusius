<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<!-- Copyright (C) Hamza Gouda -->

# Study Notes: Data Visualization Science & Linux Systems Observability

A reusable engineering reference synthesized from peer-reviewed visualization literature, color-science models, Linux kernel documentation, and industry monitoring systems (Apple, Microsoft, Netdata, Datadog, Grafana, Brendan Gregg).

---

## 1. Graphical Perception & Chart Selection

### 1.1 Perceptual Accuracy Hierarchy
- **Cleveland & McGill (1984)**, *JASA*, *"Graphical Perception: Theory, Experimentation, and Application to the Development of Graphical Methods"* (replicated by **Heer & Bostock, ACM CHI 2010**, $|\log_2(\text{est}/\text{true})|$):
  1. Position along a **common scale** (most accurate)
  2. Position along **non-aligned scales**
  3. Length, direction/slope, angle
  4. Area
  5. Volume, curvature
  6. Shading, color saturation (least accurate)
- **Takeaway:** Always anchor comparable time series on a common baseline ($y = 0$). Stacked layers above layer 0 sit on shifting, unaligned baselines, degrading rapid value comparison.

### 1.2 The Sine Illusion in Stacked Area Charts
- **VanderPlas & Hofmann (2015)**, *JCGS*, *"Signs of the Sine Illusion — Why We Need to Care"*:
  - Humans perceive band thickness by **orthogonal (shortest perpendicular) distance** rather than true vertical ($y$-axis) distance. On steep slopes, a constant-magnitude layer visually pinches thin.
- **Takeaway:** When stacking is genuinely justified (part-to-total composition mode), put the **most stable** layer on the bottom and the most volatile on top to minimize vertical wave propagation.

### 1.3 Series Cardinality & Micro-Chart Height Knees
- **Javed, McDonnel & Elmqvist (2010)**, *IEEE TVCG (InfoVis)*, *"Graphical Perception of Multiple Time Series"*:
  - **2–3 (max 4) series:** Shared-space overlaid line graphs excel because direct vertical comparison avoids cross-panel eye travel.
  - **4–8+ series:** Occlusion collapses readability; switch to **small multiples** sharing a unified X-axis (no dual Y-axes!).
- **Heer, Kong & Agrawala (2009)**, *ACM CHI*, *"Sizing the Horizon"*:
  - Line and mirrored charts hit a sharp estimation accuracy knee at **24 px plot height**. Keep small-multiple plots `>= 28–36 px` tall (`68+ px` when Y-ticks are rendered).

### 1.4 Data-Ink Ratio, Expressiveness & Whitespace Headroom
- **Edward Tufte (1983/2001)**, *The Visual Display of Quantitative Information*: maximize $\text{Data-Ink} / \text{Total Ink}$. Because $\text{Available} \equiv \text{Total} - \text{Used}$, filling the complement paints redundant ink carrying zero extra bits of information.
- **Tamara Munzner (2014)**, *Visualization Analysis and Design*: Expressiveness (show all and only the data's true relationships — never imply two conflicting time scales on one axis) and Effectiveness (match channel precision to attribute importance).
- **Stephen Few (2004/2006)**, *Show Me the Numbers* / *Information Dashboard Design*: Negative space between `Used` and the `Total` ceiling is a *functional signal* representing remaining headroom. Reserve loud semantic colors (amber/red) strictly for threshold breaches so dashboards pass the 5-second glance test.

---

## 2. Axis Scaling, Tick Algorithms & Cold-Start Windows

### 2.1 Extended Wilkinson & Nice Numbers
- **Paul Heckbert (1990)**, *Graphics Gems*, pp. 61–63: constrains tick steps to $\{1, 2, 5\} \times 10^k$. Fast, but can leave excessive whitespace or awkward densities.
- **Talbot, Lin & Hanrahan (2010)**, *IEEE TVCG (InfoVis)*, *"An Extension of Wilkinson's Algorithm for Positioning Tick Labels on Axes"* (extending **Wilkinson 2005**):
  - Step preference set $Q = \{1, 5, 2, 2.5, 4, 3\}$ (drop `3` for telemetry rates to prevent repeating decimals → `{1, 2, 2.5, 5, 4}`).
  - Weighted score: $\text{Score} = 0.2\,S_{\text{sim}} + 0.25\,S_{\text{cov}} + 0.5\,S_{\text{den}} + 0.05\,S_{\text{leg}}$ balancing simplicity, data coverage, tick density, and physical label legibility (rejecting overlapping labels within `< 14 px`).

### 2.2 Unit-First Stepping (Eliminating `47.7 / 95.4 / 143.1 MiB/s`)
Never run decimal `nice_step` on raw bytes and then format in base-1024 (`50e6 / 1024² = 47.68 MiB/s`) or multiply by 8 (`bits/s`).

1. Compute target ceiling: `ceil = max(peak * 1.12, min_floor)`.
2. Pick **one** display unit $U$ *before* stepping:
   - **Binary bytes/s (`KiB/s`, `MiB/s`, `GiB/s`):** $U = 1024^p$. Apply hysteresis: drop down a unit only when `ceil < 0.85 * prev_u`.
   - **Decimal bits/s (`Kbps`, `Mbps`, `Gbps`):** convert `bytes * 8`, pick $U = 1000^p$, run nice stepping in bits, return ticks divided by `8`.
   - **RAM/VRAM capacity:** binary/clean steps `[0.5, 1, 2, 4, 5, 8, 10, 16, 32]` in GiB; keep exact hardware ceiling line (`15.2 GiB`) and suppress interior tick labels within `< 14 px` of the ceiling.
   - **Fahrenheit from Celsius:** convert bounds `°C → °F`, run nice stepping in `°F`, return bounds divided back to `°C` so displayed labels are exact round integers (`60°, 100°, 140°, 180°, 220°F`).
3. Run Extended Wilkinson in display-unit space `[0, ceil / U]`, then scale ticks back by $U$.

### 2.3 Domain Floors & Asymmetric Hysteresis
- **Domain floors** prevent idle noise from masquerading as saturation:
  - Percentages (`CPU`, `VRAM`, `Disk Active`): fixed `[0, 100%]`.
  - Linux **PSI Memory Stalls**: minimum ceiling **`10%`** (`0.0–0.6%` healthy churn stays flat at bottom; expands to `25% / 50% / 100%` only under real pressure).
  - Disk throughput: `>= 1 MiB/s` floor.
  - Network throughput: `>= 64 KiB/s` (or `500 Kbps`) floor; Swap I/O: `>= 64 KiB/s`.
  - Disk latency (`await`): `>= 2 ms` floor with subtle `1 ms` (NVMe nominal) and `10 ms` (saturation warning) reference lines.
- **Asymmetric scale hysteresis** (eliminating both Y-axis jitter and permanent spike lock-in):
  - **Scale UP immediately** when `peak > ymax * 0.95` (add `12%` headroom).
  - **Hold** when `0.45 * ymax <= peak <= 0.95 * ymax`.
  - **Scale DOWN** when `peak < ymax * 0.45` (once transient spikes leave the visible window).
- **Bi-symmetric log (optional diagnostic toggle only):** **Webber (2012)**, *Measurement Science & Technology*: $\text{symlog}(x) = \operatorname{sgn}(x)\ln(|x/\lambda| + 1)$ stays smooth across zero; keep **linear zero-based** as default for honest ratio/slope perception.

### 2.4 Right-Anchored Cold-Start Windows & Sexagesimal Time Ticks
- Never mix a partial elapsed label (`16 s window`) with full-window tick marks (`-90 s, -60 s, -30 s, now`).
- **Standard strip-chart rule:** Pre-allocate fixed ring capacity for window $W$; map timestamps strictly by true age relative to `now` anchored at the right edge ($x = x_{\max} - \frac{t_{\text{now}} - t}{W} w$). Slope angles and scroll velocity remain physically invariant from second 1. Draw unrecorded left slots empty behind a faint vertical session-start hairline and show a truthful status pill (`Collecting · 16s / 2m`).
- Choose X-axis ticks from human sexagesimal steps `{1s, 2s, 5s, 10s, 15s, 30s, 60s, 120s, 300s, 600s}` targeting `clamp(plot_w / 90, 3, 6)` labels.

---

## 3. Color Science, Stroke Width & CVD Accessibility

### 3.1 Stroke Thickness & Perceptual Color Difference
- **Stone, Szafir & Setlur (2014)**, *IS&T CIC* & **Szafir (2018)**, *IEEE TVCG*, *"Modeling Color Difference for Visualization Design"*:
  - Standard CIELAB $\Delta E$ was measured on large patches and breaks down for thin lines:
    $$ND_L(p, s) = \frac{p}{0.0742 - 0.0023/s}, \quad ND_a(p, s) = \frac{p}{0.0623 - 0.0015/s}, \quad ND_b(p, s) = \frac{p}{0.0425 - 0.0009/s}$$
  - At 96 dpi / 60 cm viewing distance:
    - **`1.0 px` (`0.025°`)**: below the $L^*$ asymptote — color discriminability collapses!
    - **`1.5 px` (`0.038°`)**: $ND_{50,L} = 37.0$, $ND_{50,a} = 22.0$, $ND_{50,b} = 26.7$.
    - **`2.0 px` (`0.051°`)**: $ND_{50,L} = 17.4$, $ND_{50,a} = 15.3$, $ND_{50,b} = 20.3$ — **halves required $\Delta E$**.
- **Rule:** Never draw colored data lines at `1.0 px`. Use **`2.0 px` primary** and **`1.75 px` secondary** (with dash redundancy when `>= 2` series share a plot).

### 3.2 Positive vs. Negative Polarity
- **Piepenbrock, Mayr, Mund & Buchner (2013 *Ergonomics*, 2014 *Human Factors*):** Positive polarity (dark ink on light surface) increases depth of field and acuity, especially for small glyphs. In dark mode, maintain crisp `2.0 px` strokes and `>= 5.5:1` contrast on axis numerals.

### 3.3 Verified Editorial Palette (OKLCH, WCAG 2.1 & Machado 2009 CVD)
Based on **Ottosson (2020)** OKLCH, **Okabe & Ito (2002/2008)** CUD, **Harrower & Brewer (2003)** ColorBrewer, and **WCAG 2.1** (`SC 1.4.3 >= 4.5:1` text, `SC 1.4.11 >= 3.0:1` non-text).

**Dark Mode (`#151110` base / `#1C1615` card — `#2B2327` in Bordeaux GTK):**

| Role | Hex | OKLCH $(L, C, H)$ | Contrast vs `#151110` | Contrast vs `#1C1615` |
| --- | --- | --- | --- | --- |
| Gridlines (Ground) | `#352C29` | `(0.30, 0.014, 39°)` | `1.38:1` | `1.31:1` |
| Axis Tick Text | `#9D9188` | `(0.66, 0.019, 59°)` | `6.11:1` | `5.82:1` |
| Series 1 — **Bordeaux** | `#D66B79` | `(0.66, 0.135, 13°)` | `5.57:1` | `5.31:1` |
| Series 2 — **Brass** | `#C6A15B` | `(0.73, 0.099, 82°)` | `7.73:1` | `7.36:1` |
| Series 3 — **Teal** | `#5AA9B8` | `(0.69, 0.081, 211°)` | `6.97:1` | `6.64:1` |
| Reference / Ceiling | `#DDD3CA` | `(0.87, 0.017, 65°)` | `12.72:1` | `12.12:1` |

**Morning Parchment Light Mode (`#F6F2EA` base / `#EFE9DF` card):**

| Role | Hex | OKLCH $(L, C, H)$ | Contrast vs `#F6F2EA` | Contrast vs `#EFE9DF` |
| --- | --- | --- | --- | --- |
| Gridlines (Ground) | `#D8CFC3` | `(0.86, 0.019, 75°)` | `1.38:1` | `1.28:1` |
| Axis Tick Text | `#635952` | `(0.47, 0.017, 57°)` | `6.10:1` | `5.64:1` |
| Series 1 — **Bordeaux** | `#7A1F2B` | `(0.39, 0.125, 18°)` | `9.14:1` | `8.45:1` |
| Series 2 — **Brass** | `#73531D` | `(0.47, 0.081, 77°)` | `6.30:1` | `5.83:1` |
| Series 3 — **Teal** | `#1F6473` | `(0.47, 0.071, 215°)` | `6.01:1` | `5.56:1` |
| Series 4 — **Slate** | `#364A6B` | `(0.41, 0.061, 260°)` | `8.01:1` | `7.40:1` |

**CVD Pairing Rules (Machado 2009 simulation):**
- **Gold-standard 3-series triad:** `Bordeaux → Brass → Teal` (dark min $\Delta E = 20.9$ protan / $26.6$ deutan / $53.3$ protan; light min $\Delta E = 18.0$ deutan / $26.6$ protan / $48.1$ protan).
- **Avoid pairing without lightness + dash separation:**
  - `Bordeaux + Sage` (deutan $\Delta E = 11.8$ dark / `16.8` light).
  - `Teal + Slate` (deutan $\Delta E = 4.7$ dark / `8.2–9.2` light).
  - Light `Bordeaux + Charcoal` (protan $\Delta E = 7.5$ — use dashed warm muted ink for a 4th trace).
- **Redundant encoding:** Always pair distinct hues with distinct dash patterns (`solid`, `[6,3]`, `[2,3]`, `[8,3,2,3]`).

---

## 4. Interactive Latency, Linked Brushing & Cognitive Load

- **Liu & Heer (2014)**, *IEEE TVCG (InfoVis)*, *"The Effects of Interactive Latency on Exploratory Visual Analysis"*: `500 ms` of interactive delay significantly reduces exploration breadth and insight rate, with a **negative carry-over effect** even after returning to a fast tool.
- **Card, Robertson & Mackinlay (1991)** & **Jakob Nielsen (1993)**: `100 ms` = perceptual fusion limit for direct manipulation; continuous crosshair scrubbing requires **`<= 16.67 ms` (60 Hz) / `<= 8.33 ms` (120 Hz)**.
- **Becker & Cleveland (1987)** (*Technometrics*) & **Roberts (2007)** (*CMV*): Linked brushing across coordinated views lets users trace an anomaly across correlated metrics (e.g., Memory PSI spike ↔ Swap I/O ↔ Disk Latency) without manual mental alignment.
- **Chandler & Sweller (1991/1992)** (Split-Attention Effect): Inline header legends with real drawn Cairo swatches (never ASCII `--` dashes!) and fixed-height, `tabular-nums`, zero-layout-shift (`0.00 px` CLS) hover readouts eliminate eye travel and cursor drift.

---

## 5. Linux Systems Observability Semantics

### 5.1 Brendan Gregg's USE Method (*Systems Performance*, 2nd Ed.)
For every physical resource, surface **Utilization**, **Saturation**, and **Errors** — never utilization alone:
- High utilization *without* saturation is efficient (e.g. RAM 90% full of droppable page cache with 0% PSI).
- *"CPU Utilization is Wrong"*: always pair CPU `%` with real clock (`GHz`), package power (`W`), and throttle state (`thermal_throttle`).

### 5.2 Exact Non-Overlapping Linux Memory Buckets (`/proc/meminfo`, Zram, Zswap)
- Canonical used RAM (Linux 3.14+ `si_mem_available`): **`Used = MemTotal - MemAvailable`** (never `MemTotal - MemFree`).
- **Avoid double-counting `Shmem` and `Dirty`/`Writeback` inside `Cached`!**
  - `Apps (Anon)` = `AnonPages` (process heap/stack; must be swapped, cannot be dropped)
  - `Shared / tmpfs / GPU` = `Shmem` (cannot be dropped)
  - `Compressed RAM Pool` = zram `mem_used_total` (`/sys/block/zram*/mm_stat`) + zswap `pool_total_size`
  - `Kernel / Wired` = `SUnreclaim + PageTables + KernelStack` (+ residual allocated so `used` reconciles cleanly)
  - `Reclaimable Cache` = `max(0, Cached - Shmem - Dirty - Writeback) + Dirty + Writeback + Buffers + SReclaimable` (show `Dirty+Writeback` tooltip or sub-metric for write bottlenecks)
  - `Free` = `MemFree` (residual to `MemTotal`)
- Note on zram: zram inflates `SwapTotal`/`SwapUsed` in `/proc/meminfo` while consuming physical RAM (`mem_used_total`). Always report `orig_data_size / mem_used_total` as the effective compression ratio.

### 5.3 Linux PSI Thresholds (`/proc/pressure/memory`)
References: Johannes Weiner (`docs.kernel.org/accounting/psi.html`), Android `lmkd` (`70 ms / 1000 ms = 7%` `some` trigger), Fedora `systemd-oomd` (`60%` sustained `30 s`).

| UI State | `some avg10` | `full avg10` | User Experience |
| --- | --- | --- | --- |
| **Healthy** (`ok`) | `< 5%` | `< 1%` | Instant desktop response; full RAM is doing useful caching |
| **Elevated** (`warn`) | `5% – 25%` | `1% – 10%` | Reclaim contention; perceptible micro-stutters begin (~7%) |
| **Thrashing** (`err`) | `> 25%` | `> 10%` | Severe stalls; all non-idle tasks blocking on memory/swap |

### 5.4 Linux Storage (`/proc/diskstats`) & NVMe SMART Log `02h`
- **Why `%util` (`io_ticks`) misleads on parallel NVMe SSDs:** `ΔField13 / ΔT_ms × 100` reports `100%` whenever *at least 1* I/O is in flight. Parallel NVMe drives with 64K queues hit `100%` active time at queue depth 1–2 with `< 0.2 ms` latency. Treat `%util` strictly as a secondary *"Active time"* KPI; elevate **`await` latency (ms)**, **Throughput (MiB/s)**, **IOPS**, and **Queue Depth (`aqu-sz`)**.
- **`/proc/diskstats` formulas over interval $\Delta T$:**
  - Read / Write throughput: $(\Delta\text{Field}_6 \times 512) / \Delta T_s$, $(\Delta\text{Field}_{10} \times 512) / \Delta T_s$
  - Read / Write IOPS: $\Delta\text{Field}_4 / \Delta T_s$, $\Delta\text{Field}_8 / \Delta T_s$
  - `r_await` = $\Delta\text{Field}_7 / \Delta\text{Field}_4$ ms; `w_await` = $\Delta\text{Field}_{11} / \Delta\text{Field}_8$ ms (`< 1 ms` nominal NVMe, `1–5 ms` heavy, `> 10–20 ms` bottleneck/throttle)
  - `aqu-sz` = $\Delta\text{Field}_{14} / \Delta T_{\text{ms}}$
- **NVMe SMART / Health Information Log (`02h`):**
  - `Critical Warning` bitmask: `0x01` spare low, `0x02` temp warning/crit, `0x04` reliability degraded, `0x08` read-only media, `0x10` volatile backup failed.
  - `Percentage Used` (`0–100%+`): label explicitly **"Write endurance used"** (never confuse with filesystem space!).
  - `Available Spare` vs threshold; `Media and Data Integrity Errors` (must be `0`; non-zero = back up immediately!).
  - `Composite Temperature` vs real `WCTEMP` / `CCTEMP` / `TMT1` / `TMT2` thresholds.
  - `Data Units Read / Written` (`1 unit = 512,000 bytes`); `Power-On Hours`.

### 5.5 Industry Monitoring UX Takeaways
- **Apple Activity Monitor & HIG:** Green/amber/red memory pressure teaches "full RAM is OK if pressure is low"; avoid dual Y-axes; pair small multiples with tabular proof.
- **Microsoft Windows Task Manager:** Clear horizontal memory composition bar; GPU multi-engine split (`3D`, `Copy`, `Video Decode`, `Video Encode`); Disk shows Speed + Latency + Active time side by side.
- **Netdata:** 1 s granularity, synchronized multi-chart crosshairs, explicit `0` vs `No Data` distinction.
- **Datadog & Grafana:** 3-tier triage hierarchy (Golden signals → Breakdowns → Specs/Diagnostics), 10–15% subtle area wash, humanized metric titles.
- **GNOME Disks anti-pattern to avoid:** Legacy ATA SMART tables grey out NVMe wear/spare/multi-temp fields and hide media errors behind a binary `"Disk is OK"` label.
