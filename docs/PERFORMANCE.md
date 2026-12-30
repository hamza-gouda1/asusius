# Performance and accuracy of the monitor

## Current pure-Rust footprint and QA budgets

The control centre (`asusius-gui`) and background service (`asusiusd`) are compiled natively in Rust with GTK 4, Libadwaita, and Cairo software rendering by default (avoiding Mesa/LLVM/NVIDIA GLVND library mappings). Headless Wayland Mutter QA enforces the following budgets across 21-page sweeps (`cargo run --release -p asusius-gui --features qa -- --measure` and `--soak --soak-sweeps 15`):

- **GUI memory ceilings:** Peak RSS `<= 75 MiB`, Peak PSS `<= 48 MiB`, Peak `Pss_Anon <= 22 MiB`, `SwapPss <= 0.5 MiB`, multi-sweep drift `<= 5 MiB`, and `0` NVIDIA/CUDA library mappings.
- **Background service idle budget (`asusiusd`):** `0.00%` 30 s idle CPU, `< 10 MiB` RSS, `0` open `/dev/nvidia*` file descriptors when the dGPU is in `D3cold`.

### v1.9.0 Verified Footprint & QA (2026-12-30)

Production binaries and local isolated headless Mutter QA (`ASUSIUS_FAKE_WORLD=1`, matching `.github/workflows/ui-qa.yml` isolation) measured on ASUS TUF Gaming F16 (`FX608JHR`, Ubuntu 24.04.5 LTS Wayland, `--release`):

- **Production binaries (without `qa` feature):** `asusius-gui` `6.61 MiB` (`6,932,400` B), `asusius` `4.88 MiB` (`5,111,864` B), `asusiusd` `4.02 MiB` (`4,216,528` B), `asusius-helper` `321 KiB` (`328,952` B, static `#![forbid(unsafe_code)]`).
- **Headless Mutter UI QA (`--qa-audit`, local FX608JHR):** `105/105` page/viewport/scale checks passed across all 21 pages (`0` collisions, `0` horizontal overflows, `0` missing accessible names, `0` NVIDIA mappings, `0` stderr bytes).
- **1-sweep `--measure` (local FX608JHR):** Peak RSS `74.30 MiB`, Peak PSS `50.13 MiB`, Peak `Pss_Anon` `20.73 MiB`, `SwapPss` `0.00 MiB`, drift `+0.00 MiB`, `0` NVIDIA maps, `0` stderr bytes. (Host shared-library pages account for `PSS - Pss_Anon = 29.40 MiB` vs `24.14 MiB` on the clean Ubuntu 24.04 `Full UI QA` CI runner.)
- **5-sweep `--soak` (local FX608JHR):** Peak RSS `75.31 MiB`, Peak PSS `51.09 MiB`, Peak `Pss_Anon` `21.84 MiB`, `SwapPss` `0.00 MiB`, drift `+0.27 MiB`, `0` NVIDIA maps, `0` stderr bytes.
- **Automated test suite (`v1.9.0`):** `2,670` workspace Rust tests (`1` ignored hardware test, `0` failed) + `64` `--features qa` `stage4_qa_tests` (`1` ignored live `/` benchmark, `0` failed) = `2,734` Rust tests, `1,028` GNOME Shell GJS assertions across 7 test scripts (`51 + 602 + 25 + 42 + 49 + 30 + 229`), and `105` headless Mutter UI QA checks (`3,867` verified checks passing).

### v1.8.0 Verified Footprint & QA (2026-12-30)

Production binaries built on ASUS TUF Gaming F16 (`FX608JHR`, Ubuntu 24.04.5 LTS Wayland, `--release`); headless Mutter QA metrics measured on the clean Ubuntu 24.04 `Full UI QA` CI runner (commit `e74531e`, run `52761131843`, identical GUI code):

- **Production binaries (without `qa` feature):** `asusius-gui` `6.54 MiB` (`6,862,192` B), `asusius` `4.86 MiB` (`5,096,888` B), `asusiusd` `4.01 MiB` (`4,209,936` B), `asusius-helper` `321 KiB` (`328,472` B, static `#![forbid(unsafe_code)]`).
- **Headless Mutter UI QA (`--qa-audit`, Ubuntu 24.04 CI):** `105/105` page/viewport/scale checks passed across all 21 pages (`57.25 MiB` RSS, `42.49 MiB` PSS, `19.21 MiB` `Pss_Anon`, `0.00 MiB` swap, `0` NVIDIA maps, `0` stderr bytes).
- **1-sweep `--measure` (Ubuntu 24.04 CI):** Peak RSS `54.47 MiB`, Peak PSS `38.82 MiB`, Peak `Pss_Anon` `14.68 MiB`, `SwapPss` `0.00 MiB`, drift `+0.00 MiB`, `0` violations, `0` stderr bytes.
- **5-sweep `--soak` (Ubuntu 24.04 CI):** Peak RSS `55.52 MiB`, Peak PSS `39.81 MiB`, Peak `Pss_Anon` `15.55 MiB`, `SwapPss` `0.00 MiB`, drift `+0.54 MiB`, `0` violations, `0` stderr bytes.
- **Automated test suite (`v1.8.0`):** `2,643` workspace Rust tests (`1` ignored hardware test, `0` failed) + `64` `--features qa` `stage4_qa_tests` (`1` ignored live `/` benchmark, `0` failed) = `2,707` Rust tests, `1,025` GNOME Shell GJS assertions across 7 test scripts (`51 + 602 + 25 + 42 + 49 + 27 + 229`), and `105` headless Mutter UI QA checks (`3,837` verified checks passing).

### v1.7.0 Verified Footprint & QA (2026-12-28)

Measured on ASUS TUF Gaming F16 (`FX608JHR`, Ubuntu 24.04.5 LTS Wayland, kernel `7.0.13-3-liquorix-amd64`, Cairo renderer, `--release`):

- **Production binaries (without `qa` feature):** `asusius-gui` `6.52 MiB` (`6,835,752` B), `asusius` `4.86 MiB` (`5,097,336` B), `asusiusd` `4.02 MiB` (`4,210,448` B), `asusius-helper` `321 KiB` (`328,472` B, static `#![forbid(unsafe_code)]`).
- **Headless Mutter UI QA (`--qa-audit`):** `105/105` page/viewport/scale checks passed across all 21 pages (`0` collisions, `0` horizontal overflows, `0` missing accessible names, `0` NVIDIA mappings, `0` stderr bytes).
- **1-sweep `--measure`:** Peak RSS `73.79 MiB`, Peak PSS `37.00 MiB`, Peak `Pss_Anon` `20.23 MiB`, `SwapPss` `0.00 MiB`, drift `+0.00 MiB`, `0` violations, `0` stderr bytes.
- **5-sweep `--soak`:** Peak RSS `74.55 MiB`, Peak PSS `37.96 MiB`, Peak `Pss_Anon` `21.17 MiB`, `SwapPss` `0.00 MiB`, drift `+0.37 MiB`, `0` violations, `0` stderr bytes.
- **Automated test suite:** `2,625` workspace Rust tests (`1` ignored hardware test, `0` failed) + `64` `--features qa` `stage4_qa_tests` (`1` ignored live `/` benchmark, `0` failed) = `2,689` Rust tests, `1,025` GNOME Shell GJS assertions across 7 test scripts (`51 + 602 + 25 + 42 + 49 + 27 + 229`), and `105` headless Mutter UI QA checks (`3,819` verified checks passing).

### v1.6.0 Verified Footprint & QA (2026-12-25)

Measured on ASUS TUF Gaming F16 (`FX608JHR`, Ubuntu 24.04.5 LTS Wayland, kernel `7.0.13-3-liquorix-amd64`, Cairo renderer, `--release`):

- **Production binaries (without `qa` feature):** `asusius-gui` `6.40 MiB` (`6,707,584` B), `asusius` `4.69 MiB` (`4,917,288` B), `asusiusd` `3.90 MiB` (`4,088,912` B), `asusius-helper` `319 KiB` (`326,296` B, static `#![forbid(unsafe_code)]`).
- **Live mode-switch & RGB latency (FX608JHR, with `asusd` active):**
  - `asusius profile set quiet`: `124.7 ms` (cold) -> kernel `124.8 ms`, `status.json` `124.9 ms`, RGB `124.9 ms`; PPD D-Bus `35.8 ms` -> RGB `54.2 ms`.
  - `asusius profile set performance`: `47.1 ms` -> kernel `47.1 ms`, `status.json` `47.1 ms`, RGB `47.1 ms`; PPD D-Bus `31.0 ms` -> RGB `35.6 ms`.
  - `asusius profile set balanced`: `37.8 ms` -> kernel `37.9 ms`, `status.json` `38.0 ms`, RGB `38.0 ms`; PPD D-Bus `24.1 ms` -> RGB `30.5 ms`.
- **Headless Mutter UI QA (`--qa-audit`):** `105/105` page/viewport/scale checks passed across all 21 pages (`0` collisions, `0` horizontal overflows, `0` missing accessible names, `0` NVIDIA mappings, `0` stderr bytes).
- **1-sweep `--measure`:** Peak RSS `73.34 MiB`, Peak PSS `31.90 MiB`, Peak `Pss_Anon` `19.53 MiB`, `SwapPss` `0.00 MiB`, drift `+0.00 MiB`, `0` violations, `0` stderr bytes.
- **Automated test suite:** `2,572` workspace Rust tests (`1` ignored hardware test, `0` failed), `791` GNOME Shell GJS assertions across 6 test scripts, and `105` headless Mutter UI QA checks (`3,468` verified checks passing).

### v1.5.8 Verified Footprint & QA (2026-12-23)

Measured on ASUS TUF Gaming F16 (`FX608JHR`, Ubuntu 24.04.5 LTS Wayland, kernel `7.0.13-3-liquorix-amd64`, Cairo renderer, `--release`):

- **Production binaries (without `qa` feature):** `asusius-gui` `6.35 MiB` (`6,662,832` B), `asusius` `4.66 MiB` (`4,891,312` B), `asusiusd` `3.85 MiB` (`4,040,952` B), `asusius-helper` `319 KiB` (`326,296` B, static `#![forbid(unsafe_code)]`).
- **Live `asusiusd` service:** `5.97 MiB` settled `VmRSS` (`6,112 kB`), `3.64 MiB` `Pss` (`3,725 kB`), `0.56 MiB` `Pss_Anon` (`576 kB`), `0 kB` `SwapPss`, `4` threads (`asusius-prof` `POLLPRI` watcher), `1` process in cgroup (`1.3M` current, `17.6M` peak, `512.0M` max), `0` restarts, `0` `/dev/nvidia*` file descriptors.
- **Live profile-switch & keyboard RGB latency (before -> after):**
  - `asusius profile set quiet`: `26 ms` -> **`19.4 ms`** (`backend: ppd`), hardware `LedModeData` RGB **`35.4 ms`**, `status.json` **`35.5 ms`**.
  - `asusius profile set performance`: `98 ms` -> **`14.6 ms`** (`backend: ppd`), hardware `LedModeData` RGB **`30.9 ms`**, `status.json` **`31.0 ms`**.
  - `asusius profile set balanced`: `108 ms` -> **`34.4 ms`** (`backend: ppd`), hardware `LedModeData` RGB **`46.2 ms`** (vs. `154.5 ms` baseline), `status.json` **`46.3 ms`**.
- **Headless Mutter UI QA (`--qa-audit`):** `105/105` page/viewport/scale checks passed across all 21 pages (`0` collisions, `0` horizontal overflows, `0` missing accessible names, `0` NVIDIA mappings).
- **Automated test suite:** `2,563` workspace Rust tests (`1` ignored hardware test, `0` failed), `791` GNOME Shell GJS assertions across 6 test scripts, and `105` headless Mutter UI QA checks (`3,459` verified checks passing).

### v1.5.7 Verified Footprint & QA (2026-12-20)

Measured on ASUS TUF Gaming F16 (`FX608JHR`, Ubuntu 24.04 Wayland, Cairo renderer, `--release --locked`):

- **Production binaries (without `qa` feature):** `asusius-gui` `6.31 MiB` (`6,613,552` B), `asusius` `4.63 MiB` (`4,854,920` B), `asusiusd` `3.81 MiB` (`3,992,672` B), `asusius-helper` `314 KiB` (`321,632` B, static `#![forbid(unsafe_code)]`).
- **Headless Mutter UI QA (`--qa-audit`):** `105/105` page/viewport/scale checks passed across all 21 pages (`0` collisions, `0` horizontal overflows, `0` missing accessible names, `0` NVIDIA mappings, `0` stderr bytes).
- **1-sweep `--measure`:** Peak RSS `73.15 MiB`, Peak PSS `45.44 MiB`, Peak `Pss_Anon` `20.11 MiB`, `SwapPss` `0.00 MiB`, drift `0.00 MiB`, `1` live page, `0` violations, `0` stderr bytes.
- **Automated test suite:** `2,551` workspace Rust tests (`1` ignored hardware test, `0` failed) + `64` `--features qa` `stage4_qa_tests` (`1` ignored live `/` benchmark) = `2,615` passing Rust tests, `788` GNOME Shell GJS assertions across 6 test scripts, and `105` headless Mutter UI QA checks (`3,508` total passing checks).

### v1.5.6 Verified Footprint & QA (2026-12-19)

Measured on ASUS TUF Gaming F16 (`FX608JHR`, Ubuntu 24.04 Wayland, Cairo renderer, `--release --locked`):

- **Production binaries (without `qa` feature):** `asusius-gui` `6.23 MiB` (`6,535,592` B), `asusius` `4.48 MiB` (`4,700,968` B), `asusiusd` `3.74 MiB` (`3,926,720` B), `asusius-helper` `311 KiB` (`318,480` B, static `#![forbid(unsafe_code)]`).
- **Live `asusiusd` service:** `5.97 MiB` settled `VmRSS` (`6,112 kB`), `3.70 MiB` `Pss` (`3,789 kB`), `0.63 MiB` `Pss_Anon` (`640 kB`), `0 kB` `SwapPss`, `3` threads, `0` `/dev/nvidia*` file descriptors, `1` passive read-only `/dev/input/event12` FD.
- **Headless Mutter UI QA (`--qa-audit`):** `105/105` page/viewport/scale checks passed across all 21 pages (`0` collisions, `0` horizontal overflows, `0` missing accessible names, `0` NVIDIA mappings, `0` stderr bytes).
- **Automated test suite:** `2,537` workspace Rust tests (`1` ignored hardware test, `0` failed) + `64` `--features qa` unit tests (`1` ignored live `/` benchmark) = `2,601` passing Rust tests, `788` GNOME Shell GJS assertions across 6 test scripts, and `105` headless Mutter UI QA checks (`3,494` total passing checks).

### v1.5.5 Verified Footprint & QA (2026-12-19)

Measured on ASUS TUF Gaming F16 (`FX608JHR`, Ubuntu 24.04 Wayland, Cairo renderer, `--release --locked`):

- **Production binaries (without `qa` feature):** `asusius-gui` `6.23 MiB` (`6,531,224` B), `asusius` `4.48 MiB` (`4,696,280` B), `asusiusd` `3.74 MiB` (`3,922,624` B), `asusius-helper` `311 KiB` (`318,480` B, static `#![forbid(unsafe_code)]`).
- **Live `asusiusd` service:** `5.70 MiB` settled `VmRSS` (`5,832 kB`), `3.51 MiB` `Pss` (`3,592 kB`), `0.62 MiB` `Pss_Anon` (`632 kB`), `0 kB` `SwapPss`, `3` threads, `0` `/dev/nvidia*` file descriptors, `1` passive read-only `/dev/input/event12` FD (touchpad MT Protocol B observer).
- **Headless Mutter UI QA (`--qa-audit`):** `105/105` page/viewport/scale checks passed across all 21 pages (`0` collisions, `0` horizontal overflows, `0` missing accessible names, `0` NVIDIA mappings, `0` stderr bytes).
- **Automated test suite:** `2,527` workspace Rust tests (`1` ignored hardware test, `0` failed) + `64` `--features qa` unit tests (`1` ignored live `/` benchmark) = `2,591` passing Rust tests, `780` GNOME Shell GJS assertions across 6 test scripts, and `105` headless Mutter UI QA checks (`3,476` total passing checks).

### v1.5.4 Verified Footprint & QA (2026-12-19)

Measured on ASUS TUF Gaming F16 (`FX608JHR`, Ubuntu 24.04 Wayland, Cairo renderer, `--release --locked`):

- **Production binaries (without `qa` feature):** `asusius-gui` `6.21 MiB` (`6,514,632` B), `asusius` `4.48 MiB` (`4,695,744` B), `asusiusd` `3.71 MiB` (`3,891,136` B), `asusius-helper` `311 KiB` (`318,480` B, static `#![forbid(unsafe_code)]`).
- **Live `asusiusd` service:** `6.09 MiB` settled `VmRSS` (`6,240 kB`), `3.64 MiB` `Pss` (`3,724 kB`), `0.65 MiB` `Pss_Anon` (`664 kB`), `0 kB` `SwapPss`, `3` threads, `0` `/dev/nvidia*` file descriptors.
- **Headless Mutter UI QA (`--qa-audit`):** `105/105` page/viewport/scale checks passed across all 21 pages (`0` collisions, `0` horizontal overflows, `0` missing accessible names, `0` NVIDIA mappings, `0` stderr bytes).
- **1-sweep `--measure`:** Peak RSS `72.84 MiB`, Peak PSS `46.66 MiB`, Peak `Pss_Anon` `19.71 MiB`, `SwapPss` `0.00 MiB`, drift `0.00 MiB`, `1` live page, `0` stderr bytes.
- **5-sweep 21-page `--soak`:** Local FX608JHR Peak RSS `73.20 MiB`, Peak PSS `47.00 MiB`, Peak `Pss_Anon` `20.25 MiB`, `SwapPss` `0.00 MiB`, drift `+0.13 MiB`, `0` violations, `0` stderr bytes.
- **Live `/` disk usage scan benchmark (`2.56M` inodes, Cairo, `30.67 s`):**

  | Stage | RSS (MiB) | PSS (MiB) | `Pss_Anon` (MiB) | `SwapPss` (MiB) | Threads | Live Pages |
  | --- | ---: | ---: | ---: | ---: | ---: | --- |
  | Previous `v1.5.3` live process (pinned after `/` scan) | `282.8` (`967.1` `VmHWM`) | `257.0` | `246.0` | `658.5` (`941.3` `Rss+SwapPss`) | `9` | pinned |
  | `v1.5.4` Baseline (Dashboard) | `69.2` | `41.3` | `15.5` | `0.0` | `8` | — |
  | `v1.5.4` Peak during `/` scan | `93.4` | `65.6` | `40.1` | `0.0` | `11` | — |
  | `v1.5.4` Settled on Storage | `92.6` | `64.7` | `39.2` | `0.0` | `8` | `2` |
  | `v1.5.4` `35 s` after switching to Processes | `75.0` | `47.2` | `21.6` | `0.0` | `7` | `2` |

  `post_scan_disk_threads=[]`, `post_park_disk_threads=[]`. Peak RSS dropped **90.3%** vs `v1.5.3` `VmHWM` and settled within `+5.8 MiB` of idle baseline after the real 30 s park timer fired.
- **Automated test suite:** `2,501` workspace Rust tests (`1` ignored hardware test in `rgb_dbus_subproc_tests.rs`, `0` failed) + `64` `--features qa` unit tests (`1` ignored live `/` benchmark) = `2,565` passing Rust tests, `429` GNOME Shell GJS assertions across 6 test scripts, and `105` headless Mutter UI QA checks (`3,099` total passing checks).

### v1.5.3 Verified Footprint & QA (2026-12-18)

Measured on ASUS TUF Gaming F16 (`FX608JHR`, Ubuntu 24.04 Wayland, Cairo renderer, `--release --locked --offline`):

- **Production binaries (without `qa` feature):** `asusius-gui` `6.30 MiB`, `asusius` `4.48 MiB`, `asusiusd` `3.71 MiB`, `asusius-helper` `311 KiB` (static `#![forbid(unsafe_code)]`).
- **Live `asusiusd` service:** `6.39 MiB` settled `VmRSS` (`0 kB` swap), `0.00%` idle CPU, `0` `/dev/nvidia*` file descriptors.
- **Headless Mutter UI QA (`--qa-audit`):** `105/105` page/viewport/scale checks passed across all 21 pages (`0` collisions, `0` horizontal overflows, `0` missing accessible names, `0` NVIDIA mappings, `0` stderr bytes).
- **5-sweep 21-page `--soak`:** Local FX608JHR Peak RSS `73.68 MiB`, Peak PSS `38.64 MiB`, Peak `Pss_Anon` `19.98 MiB`, `SwapPss` `0.00 MiB`, drift `+0.41 MiB`, `0` violations, `0` stderr bytes.
- **Automated test suite:** `2,493` workspace Rust tests (`1` ignored hardware test in `rgb_dbus_subproc_tests.rs`, `0` failed) + `64` `--features qa` unit tests = `2,557` passing Rust tests, `429` GNOME Shell GJS assertions across 6 test scripts, and `105` headless Mutter UI QA checks (`3,091` total passing checks).

### v1.5.2 Verified Footprint & QA (2026-12-16)

Measured on ASUS TUF Gaming F16 (`FX608JHR`, Ubuntu 24.04 Wayland, Cairo renderer, `--release --locked --offline`):

- **Production binaries (without `qa` feature):** `asusius-gui` `6.28 MiB`, `asusius` `4.45 MiB`, `asusiusd` `3.67 MiB`, `asusius-helper` `311 KiB` (static `#![forbid(unsafe_code)]`).
- **Headless Mutter UI QA (`--qa-audit`):** `105/105` page/viewport/scale checks passed across all 21 pages (`0` collisions, `0` horizontal overflows, `0` missing accessible names, `0` NVIDIA mappings, `0` stderr bytes).
- **5-sweep 21-page `--soak`:** Local FX608JHR Peak RSS `73.45 MiB`, Peak PSS `43.29 MiB`, Peak `Pss_Anon` `20.27 MiB`, `SwapPss` `0.00 MiB`, drift `+0.55 MiB`, `0` violations, `0` stderr bytes.
- **Automated test suite:** `2,491` workspace Rust tests (`1` ignored hardware test in `rgb_dbus_subproc_tests.rs`, `0` failed) + `64` `--features qa` unit tests = `2,555` passing Rust tests, `429` GNOME Shell GJS assertions across 6 test scripts, and `105` headless Mutter UI QA checks (`3,089` total passing checks).

### v1.5.1 Baseline Measurements (2026-12-13)

Measured on ASUS TUF Gaming F16 (`FX608JHR`, Ubuntu 24.04 Wayland, Cairo renderer) and Ubuntu 24.04 CI (`--release --locked`):

- **Production binaries (without `qa` feature):** `asusius-gui` `6.28 MiB`, `asusius` `4.44 MiB`, `asusiusd` `3.66 MiB`, `asusius-helper` `311 KiB` (static `#![forbid(unsafe_code)]`).
- **Live `asusiusd` service:** `6.18 MiB` `VmRSS` (`0 kB` swap), `0.00%` idle CPU, `0` `/dev/nvidia*` file descriptors.
- **Headless Mutter UI QA (`--qa-audit`):** `105/105` page/viewport/scale checks passed across all 21 pages (`0` collisions, `0` horizontal overflows, `0` missing accessible names, `0` stderr bytes).
- **5-sweep 21-page `--soak`:** Local FX608JHR Peak RSS `73.81 MiB`, Peak PSS `44.50 MiB`, Peak `Pss_Anon` `20.45 MiB`, `SwapPss` `0.00 MiB`, drift `+0.86 MiB`, `0` violations; Ubuntu 24.04 CI Peak RSS `53.79 MiB`, Peak PSS `38.41 MiB`, Peak `Pss_Anon` `14.50 MiB`, `SwapPss` `0.00 MiB`.
- **Automated test suite:** `2,485` workspace Rust tests (`+ 64` `--features qa` unit tests = `2,549`), `429` GNOME Shell GJS assertions across 6 test scripts, and `105` headless Mutter UI QA checks.

## Historical Python baseline (2026-10-23, retired)

Measured on the owner's laptop for the retired 17-page Python implementation: ASUS TUF F16 (FX608JHR), i7-14650HX (24 threads, 8 P + 8 E
cores), Intel Raptor Lake-S UHD iGPU + NVIDIA RTX 5050 Laptop dGPU (driver 580.178.04), one
NVMe SSD, Ubuntu 24.04 (GTK 4.14, libadwaita 1.5, Python 3.12), kernel 7.0 liquorix,
1920×1200 panel at scale 1. Date: 2026-10-23.

### Historical Python memory and CPU (retired)

`python3 tests/ui/measure.py --idle 60` runs the GUI in its default **real** mode (reads
/proc, /sys, NVML and the system D-Bus daemons, writes nothing) inside a private
`mutter --headless` session, waits on the Dashboard, visits every page, and returns to the
Dashboard. RSS is what `ps -o rss` shows; PSS splits shared library pages between processes.

| | RSS | PSS | CPU (one core) |
|---|---|---|---|
| **Asusius, Dashboard, idle 60 s** | **107 MB** | 60 MB | **1.2 %** |
| Asusius, after visiting all 17 pages, back on Dashboard | 116 MB | 69 MB | 1.3 % |
| Asusius, Processor page (2 Hz) | | | 2.7 % |
| Asusius, Processes page (600 processes, walk every 2 s) | 119 MB | | 1.3 % |
| Mission Center 1.x flatpak (app + `magpie` helper), same machine | 154 + 56–64 = **~210–218 MB** | | 2.0 % + 7.1 % (ps lifetime average) |
| Empty Python + GTK 4 + libadwaita window (Cairo renderer) | 67 MB | 25 MB | |
| Empty Python + GTK 4 + libadwaita window (GL renderer) | 172 MB | 60 MB | |
| Asusius with the GL renderer (`ASUSIUS_RENDERER=gl`) | 217 MB | 103 MB | 1.0 % |
| … GL, NVIDIA EGL vendor library excluded | 186 MB | 93 MB | 0.9 % |
| Previous Asusius build (installed copy, GL, all pages eager) | 265 MB | 156 MB | |

These historical measurements used different sampling windows and are not a controlled
benchmark against Mission Center. The sampler itself costs 4–6 ms per tick (all sources, one thread).

### What dominates, and what was done

- **The GL renderer was the largest item (~110 MB).** GTK's `ngl` renderer maps Mesa's
  `libgallium` and `libLLVM` (45 MB resident) and, through GLVND, NVIDIA's EGL libraries
  (`libnvidia-eglcore`, `libnvidia-gpucomp`, 28 MB). For an app that redraws a few small
  charts once or twice a second this buys nothing, so the app now selects GTK's **Cairo**
  renderer unless `GSK_RENDERER` or `ASUSIUS_RENDERER=gl` says otherwise
  (`ui/lean.py`). Idle CPU is within 0.2 % of GL; page switches cost a few % more for a
  moment. On a HiDPI panel software rendering costs more; switch back if it matters.
- **The Python + GTK baseline (~67 MB RSS, half shared libraries) is outside the app-owned
  data structures.** Everything the app adds is about 40 MB: controller, D-Bus proxies,
  the nine dashboard cards, the telemetry store, fonts and icons.
- **Lazy pages.** Pages are imported and built on first visit (`window.LazyPages`).
  Monitor detail pages are destroyed 30 s after you leave them and rebuilt (in tens of ms)
  when you come back; history lives in the shared store, not the page. After page switches
  the window runs `gc.collect()` and glibc `malloc_trim(0)` so freed heap returns to the
  kernel. The Processes page drops its rows and stops the walk when hidden.
- **One timer.** A single `LiveHub` timer drives every source: 1 Hz (a
  `timeout_add_seconds` timer that GLib batches with other wake-ups), 2 Hz while a detail
  page is visible, stopped while the window is hidden or minimised (`Gtk.Window:suspended`).
  Reading runs on the existing worker pool, never two ticks at once; results are committed
  on the main loop.
- **Storage.** One shared time ring (`array('d')`) and one `array('f')` per series, 300
  slots (120 s at 2 Hz, 5 min at 1 Hz): about 4 KB per hundred series-seconds, ~150 KB in
  total on this machine. No per-sample objects, no numpy. A missing reading is NaN and is
  drawn as a gap, never as zero.
- **Drawing.** Charts read the rings in place, downsample to the pixel width (max per
  bucket, so spikes survive), and draw monotone cubic curves (Fritsch–Carlson) that pass
  through every sample and cannot overshoot. They redraw only on a new sample or on hover.
  The 24-CPU grid is one widget, not 24.
- **Cheap sources.** Slow sensors are read less often: extra NVMe sensors (an NVMe admin
  command each, ~0.6 ms), the DIMM sensor (I2C, ~0.9 ms) and the ACPI zone every 5 s,
  the last value held in between. DRM client fds are rediscovered every 10 s (a 17 ms
  `/proc/*/fd` scan); each tick reads one fdinfo per client (~1 ms).

### Keyboard page preview

Before: while the page was visible the preview widget called `queue_draw()` from a frame-clock
tick callback unconditionally, and the software-effect section also pushed a new `KbdEffect`
every 50 ms: ~500 draws/s in the headless harness (the display rate) at **78-80 %** of a core,
even for a static colour. Now (`python3 tests/ui/measure.py --fake --keyboard --idle 15
--renderer cairo`):

| Keyboard page visible | before | after |
|---|---|---|
| hardware effect (static) | 79.8 % (495 draws/s) | **0.9 %** (0 draws/s) |
| software effect, static colour (Accent) | 80.3 % (499/s) | **1.0 %** (0/s) |
| software effect, animated (Rainbow) | 77.9 % (513/s) | **4.7 %** (14.8/s) |

(The Dashboard-idle baseline of the sampler is about 1 %.) What changed (`FrameGate` in
`ui/viewmodels.py`, `KeyboardPreview` in `ui/widgets.py`, `ui/pages/keyboard_effects.py`):
static effects draw once (on change, resize or theme switch); animated ones draw from a
`GLib` timer at 15 fps (10 when the average draw takes over 20 ms) instead of the frame clock;
`set_effect` is a no-op when the effect and brightness are unchanged; key geometry is cached
per size and the colour is computed once per frame (per column or row for the rainbow wave);
the software preview timer runs at 15 fps and backs off to 4 Hz after 30 frames with an
unchanged colour, touching the swatch, hex label and keyboard widget only when the colour
moved; both timers are removed when the page is unmapped or the window is hidden or suspended.

Running the sampler in `asusiusd` instead of the GUI would not save memory (the GUI
still needs GTK) and would make the daemon wake every second even with no window open, so
the sampler stays in the GUI and stops with it.

## Power rule for the NVIDIA GPU

Any NVML call or `nvidia-smi` run resumes a runtime-suspended GPU. The sampler reads
`/sys/bus/pci/devices/<addr>/power/runtime_status` and `power_state` first (reading these
does not resume the device). Not `active` → reported as *Sleeping (D3cold)*, nothing else is
touched. Awake → NVML (ctypes on `libnvidia-ml.so.1`, kept open only while the GPU is
busy). Awake but idle for three samples (utilisation < 1 %, no compute process) → the NVML
session is closed and polling backs off for 30 s so the driver can suspend it; the page
shows the last reading and its age. `nvidia-smi` is only a fallback when NVML is missing,
and then at most every 5 s. During these measurements the dGPU stayed `active` because other
clients held it (gnome-shell has a context on it, and the previously installed Asusius
build ran `nvidia-smi` every second); the sleeping path is covered by a unit test with a
suspended runtime state and an NVML stub that fails if called.

## Accuracy: validation against independent tools

`PYTHONPATH=src python3 tests/hardware/validate_telemetry.py --markdown` (read-only; it
starts two busy loops and an unprivileged disk reader for the first 10 s so the windows
are not idle). Result on the machine above: **44 checks, 0 failures**. Physical interfaces
shown; the virtual ones (docker0, virbr0, a bridge, enp0s31f6 unplugged) also matched.

| Source | Check | Ours | Reference | Tolerance | Result |
|---|---|---|---|---|---|
| CPU | total % vs same-window /proc/stat (max of 10) | diff 0.04 | | 0.5 pt | OK |
| CPU | per-core % vs same-window /proc/stat (max) | diff 0.76 | | 1 pt (1 jiffy) | OK |
| CPU | total % vs `top -bn2` (mean of 3) | diff 0.25 | | 5 pt | OK |
| CPU | average clock vs /proc/cpuinfo (mean of 10) | 2167 MHz | 2263 MHz | 15 % | OK |
| Disk | nvme0n1 read rate vs /sys/block/nvme0n1/stat | rel. err 0.02 % | | 5 % | OK |
| Network | wlp0s20f3 rx/tx vs /sys/class/net/*/statistics | rel. err 0 % | | 5 % | OK |
| Memory | total, used, available, free, buff/cache, swap vs `free -b` | identical | | 64 MiB | OK |
| Sensors | CPU fan / GPU fan vs `sensors -j` | 6200 / 2800 rpm | 6200 / 2800 | 300 rpm | OK |
| Sensors | CPU package, NVMe composite vs `sensors -j` | 67.0 / 42.85 °C | 67.0 / 42.85 | 3 / 2 °C | OK |
| NVIDIA | util, VRAM used/total, temp, power, clocks, P-state vs `nvidia-smi` | 0 %, 11.94/8151 MiB, 49 °C, 3.44 W, 180/405 MHz, P8 | 0 %, 12/8151, 49, 3.44, 180/405, P8 | 10 pt, 32 MiB, 2 °C, 2 W, 30 MHz, exact | OK |
| iGPU | requested clock vs sysfs; actual within [0, RP0]; busy ≤ awake | 533 MHz | 533 MHz | | OK |
| Battery | charge, voltage, power, energy full vs `upower -i` | 90 %, 16.92 V, 0 W, 79.17 Wh | 90, 16.93, 0, 79.17 | 1 %, 0.15 V, 1.5 W, 0.1 Wh | OK |
| Processes | RSS of the 5 largest vs `ps -o rss` | max diff 0 KiB | | 512 KiB | OK |

Discrepancies found and fixed while validating:

- NVMe temperature was 5 °C behind `sensors` under load because all NVMe sensors were held
  for 5 s. The composite sensor (the one shown on the cards) is now read every tick.
- The clock comparison was first made right after the load stopped (clocks falling) and
  failed; it is now made from paired reads inside the sampling windows.
- `gt_act_freq_mhz` flips between 0 (GT asleep in RC6) and the running clock between two
  reads, so it is range-checked instead of compared; the requested clock is compared.
- NVML memory uses `nvmlDeviceGetMemoryInfo_v2`, which matches `nvidia-smi` (the v1 call
  counts ~450 MiB of driver reservation as used).

Known limits, stated in the UI where they apply:

- iGPU utilisation is the render engine time from DRM fdinfo of processes this user may
  read (the desktop session); system-wide PMU counters need `perf_event_paranoid <= 0`.
  A client that exits between two ticks loses its last interval.
- CPU package power (RAPL) is root-only since kernel 5.10; the app says so instead of
  showing a number.
- `/proc/pressure` does not exist on this kernel (PSI not built in or `psi=0`): shown as
  not available.
- The firmware reports no maximum fan speed, so "% of max" is relative to the highest
  speed seen this session, and labelled that way. NVML reports no fan on laptop GPUs; the
  ASUS `gpu_fan` reading is shown instead.
- Per-process disk I/O is only readable for your own processes; per-process network use
  would need root (eBPF) and is not shown.

## v0.4.0 Rust workspace and Intel-only renderer measurements (2026-12-08)

Measured on the same FX608JHR laptop (Ubuntu 24.04, Python 3.12, release binaries built
with `cargo build --release --workspace --offline`):

### Binary footprint & idle daemon memory

| Component | Artifact size | Idle RSS (3 s) | Idle PSS (3 s) | Threads / 3 s CPU |
|---|---|---|---|---|
| Rust `asusius` CLI & MCP server | 4,430,224 B (4.22 MiB) | — | — | — |
| Rust `asusiusd` daemon (temp XDG) | 2,456,184 B (2.34 MiB) | **4.46 MiB** | **2.31 MiB** | 3 / 0.0 ms |
| Rust `asusius-helper` (static, 0-`unsafe`) | 347,168 B (339 KiB) | — | — | — |
| Python `asusius.daemon --dry-run` (temp XDG) | — | 21.41 MiB | 11.77 MiB | 2 / 0.0 ms |

### CLI startup, host `/proc`, disk scan & APT pre-flight latencies

| Workload (host FX608JHR) | Rust (`--release`) | Python 3.12 | Notes |
|---|---|---|---|
| `asusius --version` (5-run median) | **0.78 ms** (0.66–1.10) | 52.16 ms (51.14–53.53) | 66.9× faster |
| `asusius status --json` (5-run median) | **8.58 ms** (8.40–9.18) | 152.17 ms (148.96–161.47) | 17.7× faster |
| `asusius capabilities --json` (5-run median) | **7.00 ms** (6.74–7.50) | 144.64 ms (140.22–209.13) | 20.7× faster |
| `asusius culprits --json` (5-run median) | **47.47 ms** (45.99–49.07) | 123.84 ms (107.18–128.88) | 2.6× faster |
| Host `/proc` walk (555 procs, 5-run median) | **1.30 ms** | 5.91 ms | 4.5× faster |
| Disk scan (`~/.local/share`, 27,200 files, 3.19 GB, 3-run median) | **42.30 ms** (`jwalk` + `rayon`) | 89.81 ms | 2.1× faster |
| Live APT pre-flight probe (14 repos, 3 s timeout) | **3003.6 ms** | 3322.4 ms | Caught `repo.protonvpn.com` timeout in 3.0 s |

### GTK 4 Intel-only renderer gate (`ui/lean.py`)

To avoid GLVND loading `10_nvidia.json` when using hardware acceleration, `ASUSIUS_RENDERER=intel-ngl`
and `ASUSIUS_RENDERER=intel-vulkan` pin `VK_DRIVER_FILES`/`VK_ICD_FILENAMES`, `MESA_VK_DEVICE_SELECT`,
and `__EGL_VENDOR_LIBRARY_FILENAMES` to Intel/Mesa across distro paths (`/usr/share/vulkan/icd.d/intel_icd*.json`,
`/usr/share/glvnd/egl_vendor.d/*mesa*.json`). Empirically tested on FX608JHR (`2.5–3.5 s` window open):

| Mode | Fake root RSS / PSS (`nvidia_so` in maps) | Real FX608JHR RSS / PSS | 3.5 s CPU |
|---|---|---|---|
| `cairo` (**kept default**) | 110.10 / **64.53 MiB** (`[]`) | 130.76 / **85.02 MiB** | 1090.0 ms |
| `intel-vulkan` (opt-in) | 140.12 / 96.18 MiB (`[]`, `libvulkan_intel.so`) | 169.07 / 124.96 MiB (+39.94 MiB PSS) | 1950.0 ms |
| `intel-ngl` (opt-in) | 185.86 / 128.86 MiB (`[]`, `libEGL_mesa.so.0.0.0`) | 206.27 / 149.25 MiB (+64.23 MiB PSS) | 980.0 ms |

Both hardware modes completely eliminated NVIDIA GL/EGL graphics mappings (`[]` under fake root),
while adding +39.94 to +64.23 MiB PSS over Cairo on real hardware (above the +35 MiB default gate),
so `cairo` stays the default and `intel-vulkan` / `intel-ngl` remain explicit opt-ins.

## v1.0.0 Pure-Rust GUI (`asusius-gui`) & 10-Minute Soak (2026-12-11)

Measured on the same FX608JHR laptop (Ubuntu 24.04, GTK 4.14.5, libadwaita 1.5.0, mutter 46.2
headless Wayland, `target/release/asusius-gui` built with `--features qa` using fat LTO,
`opt-level = "z"`, strip, `configure_low_mem_allocator()`, and `trim_heap()`):

| Build / Workload | RSS | PSS | `Pss_Anon` | `SwapPss` | NVIDIA Maps | Notes |
|---|---|---|---|---|---|---|
| Live `v0.4.0` Python GTK4 GUI (PID `1618366`, Cairo) | 261.1 MiB | 219.3 MiB | 208.2 MiB | **125.4 MiB** | `0` | Python heap + Swap bloat |
| `v1.0.0` Rust `asusius-gui` (`--qa-audit`, 63 checks) | **68.06 MiB** | **32.55 MiB** | — | **0.00 MiB** | `0` | All 21 pages across 3 widths |
| `v1.0.0` Rust `asusius-gui` (`--measure`, 21-page sweep) | **70.59 MiB** | **33.72 MiB** | **18.53 MiB** | **0.00 MiB** | `0` | Zero stderr warnings |
| `v1.0.0` Rust `asusius-gui` 10m soak — Sweep 1 (1.50 s) | 70.30 MiB | 35.61 MiB | 18.19 MiB | 0.00 MiB | `0` | Initial 21-page sweep |
| `v1.0.0` Rust `asusius-gui` 10m soak — Sweep 190 (295.1 s) | 72.95 MiB | 38.25 MiB | 20.85 MiB | 0.00 MiB | `0` | Mid-soak steady state |
| `v1.0.0` Rust `asusius-gui` 10m soak — Sweep 378 / Peak (600.4 s) | **74.26 MiB** | **39.55 MiB** | **22.16 MiB** | **0.00 MiB** | `0` | `7,938` page builds, `+3.49 MiB` drift, `0` violations |

Release binaries (`cargo build --workspace --release --locked`, `qa` feature excluded):
- `asusius-gui`: **5.8 MiB** (6,070,696 B)
- `asusius`: **3.9 MiB** (4,072,192 B)
- `asusiusd`: **3.4 MiB** (3,594,512 B)
- `asusius-helper`: **306 KiB** (312,968 B, static `#![forbid(unsafe_code)]`)

Key drivers of the **11.2× private heap reduction** (`208.2 MiB` -> `18.53 MiB`) and bounded
10-minute memory curve:
1. **`NoopNvml` isolation:** `asusius-gui` never loads `libnvidia-ml.so.1` or `libcuda.so`
   in-process (eliminating the `~92 MiB` CUDA driver mapping) and queries dGPU telemetry and
   wake culprits over `ipc.sock` from `asusiusd`.
2. **Bounded page lifecycle (`MAX_LIVE_PAGES = 2`) & weak-ref closures:** `shell.rs`,
   `charts.rs`, `widgets.rs`, `storage.rs`, and `agent.rs` break widget/closure reference
   cycles with `glib::clone!(#[weak] ...)`, pre-evict LRU pages before page construction,
   and return freed heap via `trim_heap()` (`mallopt` 4 KiB thresholds + `M_ARENA_MAX=1`).

## v1.1.0 Live FX608JHR Benchmarks & Stability (2026-12-11)

Verified side-by-side on the same ASUS TUF Gaming F16 (`FX608JHR`) laptop:

| Metric / Workload | Python `f532e93` | Rust `v1.0.0` | Rust `v1.1.0` | Improvement |
|---|---:|---:|---:|---|
| CLI `--version` (median) | `77.17 ms` | `1.09 ms` | **`0.62 ms`** | `124.5×` faster than Python |
| MCP `init` + `tools/list` | `58.38 ms` | `0.80 ms` | **`1.00 ms`** | `58.4×` faster than Python |
| CLI `status` / `status --json` | `254.08 / 193.32 ms` | `5.47 / 5.99 ms` | **`5.34 / 5.22 ms`** | `47.6×` faster than Python |
| `asusiusd` idle CPU (30s static) | — | `1.1%` (`1 Hz` RGB loop) | **`0.033%`** | `~33×` lower CPU |
| `asusiusd` idle `/dev/nvidia*` FDs | — | `6` *(blocked D3cold)* | **`0`** | Full D3cold sleep restoration |
| `asusiusd` RSS / Swap | — | `9.80 MiB` / `15.41 MiB` | **`4.83 MiB` / `0 kB`** | Eliminated swap spill |
| GUI 5-sweep `--soak` Peak RSS / `Pss_Anon` / Drift | `173.73 / 108.75 / +10.23 MiB` | `79.50 / 27.20 / +6.49 MiB` | **`75.27 / 21.94 / +0.97 MiB`** | Bounded live soak |
| GUI 10m `--soak` (`336` sweeps, `7,056` builds) | — | — | **Peak RSS `76.71 MiB` / Peak PSS `47.15 MiB` / Drift `-2.86 MiB`** | `0` stderr, `0` NVIDIA maps |
