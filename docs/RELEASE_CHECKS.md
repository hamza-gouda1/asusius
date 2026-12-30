# Release checks

Reviewed on 2026-12-30. The automated test suite runs against fake hardware (`ASUSIUS_FAKE_ROOT`, `ASUSIUS_FAKE_WORLD=1`) and recorded system-service transactions; no package updates, firmware flashes or real desktop settings were modified by automated tests.

- **Pure-Rust unit, property, and contract suites** (`cargo test --workspace --locked` + `--features qa` `stage4_qa_tests`): state-machine, hardware sysfs/D-Bus fixture, MCP, IPC, update runner, and soak evaluator tests.
- **Source/parity, packaging metadata, shell, and GJS extension checks:** `parity_gates`, `stage5_packaging_tests` (version sync, contrast, icons, palette sync, udev/sysusers/helper parity, `PKGBUILD`/`.SRCINFO` lockstep, Flatpak D-Bus bus scopes, deterministic EGO zip), `desktop-file-validate`, `appstreamcli validate --no-net`, `udevadm verify packaging/udev/99-asusius.rules`, `systemd-sysusers --dry-run - < packaging/sysusers/asusius.conf`, `shellcheck -S warning`, temporary-home round-trip installer tests (`tests/test_install.sh`), `glib-compile-schemas --strict --dry-run`, `python3 tools/package_ego_extension.py --check`, and 7 GJS ES-module extension suites (`tests/test_*.js`, including `tests/test_ego_compliance.js`).
- **Headless Mutter UI & memory QA** (`asusius-gui --features qa` under isolated Wayland `mutter --headless`): all 21 pages checked across desktop/tablet/narrow viewports (`1280x800`, `700x700`, `420x640`, `390x700`, and `390x700 @ 125%` text scale) for allocation overflow, widget collisions, unexpected horizontal scroll, accessible icon-button names, zero NVIDIA mappings, and zero stderr warnings, plus single-sweep measurement and multi-sweep soak gates.
- **Tooling & provenance checks:** `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, Rust `1.89` MSRV `cargo check --workspace --locked`, and build provenance attestation.
- **Hardware checks on ASUS TUF Gaming F16 (`FX608JHR`):** read-only telemetry, idle `asusiusd` footprint, profile/charge limit persistence, dGPU sleep/wake isolation, and recorded D-Bus/Aura round-trips. Real live PackageKit/fwupd flashes and untested laptop models are called out explicitly below.
- Tracked-text scan found no real home paths or obvious credential patterns.

Update results use installed versions read before and after a transaction. Firmware
is reported as pending a restart only with fwupd staging evidence. Dependency
installation rejects held packages, removal plans and a plan changed since
confirmation. Cancellation is checked before submitting package changes, before
firmware flashing, and between firmware devices. An active flash finishes safely.

Real authenticated PackageKit/fwupd installations, physical shortcut mappings,
physical gesture feel and support on other laptop models remain unverified.
Measured footprint numbers are documented in PERFORMANCE.md; they are not a controlled
comparison with another application.

## Cutting a release

Before tagging, move shipped changes from `[Unreleased]` to a dated version section in
`CHANGELOG.md` and update the AppStream `<releases>` version/date to the publication date.
Verify version sync across `Cargo.toml`, `Cargo.lock`, `extension/asusius-quick@hamza-gouda/metadata.json`,
`packaging/arch/PKGBUILD`, `packaging/arch/.SRCINFO`, `packaging/deb/control`,
`packaging/rpm/asusius.spec`, `flake.nix`, `data/Asusius.metainfo.xml`, and `CHANGELOG.md` via
`cargo test --workspace`, plus desktop/AppStream validation, `udevadm verify`,
`systemd-sysusers --dry-run`, `shellcheck`, `tests/test_install.sh`,
`python3 tools/package_ego_extension.py --check`, and all 7 `gjs` extension tests on the exact
commit to be tagged (and confirm green CI on GitHub first).

Then create a new annotated tag (`git tag -a vX.Y.Z -m "Asusius vX.Y.Z"`), build the clean
deterministic source archive:

    rm -rf dist
    python3 tools/release_archive.py --tag vX.Y.Z --out dist
    (cd dist && sha256sum -c SHA256SUMS)

Publish the `dist/asusius-X.Y.Z.tar.gz` and `dist/SHA256SUMS` assets via the `Release archives`
workflow (or upload directly), then pin `sha256sums` in `packaging/arch/PKGBUILD` before updating
the AUR package. Keep new development under `[Unreleased]`; published tags and archives remain
immutable.

## Distribution & Registry Publish Runbook

All external uploads (AUR, Fedora COPR, `extensions.gnome.org`, APT repo, GitHub Releases) require
explicit maintainer approval on the verified, audited commit.

### 1. Arch AUR (`packaging/arch/`)

1. Pin `sha256sums` in `packaging/arch/PKGBUILD` from the published `dist/SHA256SUMS`.
2. Regenerate `.SRCINFO` from `PKGBUILD`:
   ```sh
   (cd packaging/arch && makepkg --printsrcinfo > .SRCINFO)
   ```
3. Build and lint in a clean Arch chroot (`devtools` + `namcap`):
   ```sh
   (cd packaging/arch && extra-x86_64-build)
   namcap packaging/arch/PKGBUILD packaging/arch/asusius-*.pkg.tar.zst
   tar -tf packaging/arch/asusius-*.pkg.tar.zst | grep -E 'asusius-helper|99-asusius\.rules|asusius\.conf|gschemas\.compiled'
   ```
4. Commit `PKGBUILD`, `.SRCINFO`, and `asusius.install` to the AUR git remote only after approval.

### 2. Fedora RPM / COPR (`packaging/rpm/asusius.spec`)

1. Stage the tagged tarball and vendored Cargo sources (offline mock/COPR build):
   ```sh
   mkdir -p ~/rpmbuild/SOURCES
   cp dist/asusius-X.Y.Z.tar.gz ~/rpmbuild/SOURCES/
   # Optional vendoring inside the unpacked tarball:
   # cargo vendor vendor && tar -cJf ~/rpmbuild/SOURCES/asusius-X.Y.Z-vendor.tar.xz vendor .cargo/config.toml
   ```
2. Build the SRPM and test in a clean `mock` chroot:
   ```sh
   rpmbuild -bs packaging/rpm/asusius.spec
   mock -r fedora-41-x86_64 --rebuild ~/rpmbuild/SRPMS/asusius-X.Y.Z-1.*.src.rpm
   rpmlint packaging/rpm/asusius.spec /var/lib/mock/fedora-41-x86_64/result/asusius-*.rpm
   rpm -qlvp /var/lib/mock/fedora-41-x86_64/result/asusius-*.x86_64.rpm | grep -E 'asusius-helper|99-asusius\.rules|asusius\.conf'
   ```
   (Pass `--with network` to `rpmbuild` only when building without vendored Cargo crates.)
3. Submit the verified SRPM to COPR only after approval:
   ```sh
   copr-cli build <owner>/asusius ~/rpmbuild/SRPMS/asusius-X.Y.Z-1.*.src.rpm
   ```

### 3. GNOME Extensions (`extensions.gnome.org`)

1. Audit and build two independent bundles to confirm deterministic output:
   ```sh
   python3 tools/package_ego_extension.py --out dist/ego1 --check
   python3 tools/package_ego_extension.py --out dist/ego2 --check
   cmp -s dist/ego1/asusius-quick@hamza-gouda.shell-extension.zip \
          dist/ego2/asusius-quick@hamza-gouda.shell-extension.zip
   unzip -l dist/ego1/asusius-quick@hamza-gouda.shell-extension.zip
   ```
   Confirm flat layout (no wrapper folder), raw `schemas/org.gnome.shell.extensions.asusius-quick.gschema.xml`
   only (no `gschemas.compiled` per GNOME 44+ rules), and no `"version"` field inside zipped `metadata.json`.
2. Smoke-test in a nested Wayland shell (`dbus-run-session -- gnome-shell --nested --wayland`) before upload.
3. Upload `asusius-quick@hamza-gouda.shell-extension.zip` to `extensions.gnome.org` only after approval.

### 4. Debian `.deb` & Signed APT Repository (`packaging/deb/`)

1. Build and inspect the `.deb`:
   ```sh
   bash packaging/deb/build-deb.sh dist
   dpkg-deb --info dist/asusius_X.Y.Z_amd64.deb
   dpkg-deb --contents dist/asusius_X.Y.Z_amd64.deb | grep -E 'asusius-helper|99-asusius\.rules|asusius\.conf|gschemas\.compiled|copyright'
   lintian dist/asusius_X.Y.Z_amd64.deb
   ```
2. Generate APT repository metadata and sign with the maintainer's GPG key:
   ```sh
   APT_DIR=dist/apt
   mkdir -p "$APT_DIR/pool/main/a/asusius" "$APT_DIR/dists/stable/main/binary-amd64"
   cp dist/asusius_X.Y.Z_amd64.deb "$APT_DIR/pool/main/a/asusius/"
   (cd "$APT_DIR" && dpkg-scanpackages --multiversion pool/ > dists/stable/main/binary-amd64/Packages)
   gzip -9knf "$APT_DIR/dists/stable/main/binary-amd64/Packages"
   apt-ftparchive -o APT::FTPArchive::Release::Origin="Asusius" \
     -o APT::FTPArchive::Release::Suite="stable" \
     -o APT::FTPArchive::Release::Codename="stable" \
     -o APT::FTPArchive::Release::Architectures="amd64" \
     -o APT::FTPArchive::Release::Components="main" \
     release "$APT_DIR/dists/stable" > "$APT_DIR/dists/stable/Release"
   gpg --armor --export "$APT_KEY_ID" > "$APT_DIR/asusius-archive-keyring.asc"
   gpg --batch --yes -abs -u "$APT_KEY_ID" -o "$APT_DIR/dists/stable/Release.gpg" "$APT_DIR/dists/stable/Release"
   gpg --batch --yes --clearsign -u "$APT_KEY_ID" -o "$APT_DIR/dists/stable/InRelease" "$APT_DIR/dists/stable/Release"
   gpg --verify "$APT_DIR/dists/stable/Release.gpg" "$APT_DIR/dists/stable/Release"
   ```
3. Publish `$APT_DIR` over HTTPS only after approval; users configure deb822 `/etc/apt/sources.list.d/asusius.sources`:
   ```text
   Types: deb
   URIs: https://<repo-host>/apt
   Suites: stable
   Components: main
   Architectures: amd64
   Signed-By: /etc/apt/keyrings/asusius-archive-keyring.asc
   ```

### 5. Flatpak (`packaging/flatpak/io.github.hamzagouda.Asusius.yml`)

```sh
flatpak-cargo-generator Cargo.lock -o cargo-sources.json
flatpak-builder --force-clean --sandbox build-flatpak packaging/flatpak/io.github.hamzagouda.Asusius.yml
flatpak run --command=flatpak-builder-lint org.flatpak.Builder manifest packaging/flatpak/io.github.hamzagouda.Asusius.yml
```
Note: `99-asusius.rules`, the `asusius` group, USB `hidraw`, and `/usr/libexec/asusius-helper` (`pkexec`)
cannot be provisioned inside a Flatpak sandbox and require native distro packages or manual host setup.

### GitHub maintenance notes (resolved in `v0.2.1`)

- **`v0.2.0` GitHub Release (`7b0caa3`)**: superseded by **`v0.2.1`**, with `v0.2.0`
  release notes updated to reference `asusius-0.2.0.tar.gz` and its matching SHA-256.
- **GitHub Issue `#3`**: updated to instruct testers to run `asusius capabilities --json`.

### Audit & release polish notes (`v1.9.0`, 2026-12-30)

- Overhauled telemetry charts, hover latency, focus rings, Memory, and Storage across all 21 GUI pages: explicit `:focus:focus-visible` allowlist and `set_focusable(false)` structural containers, zero-alloc pointer scrubbing with transient hover-only `cairo::ImageSurface` static-layer caching, unit-first Extended Wilkinson ticks, right-anchored warm-up X-axes, asymmetric Y hysteresis, CVD-safe `"teal"` chart accent, 6-segment `MemoryCompositionBar` with unstacked RAM history and truthful scrubbed `Swap used` ring, linked Storage throughput + `await` latency charts with visible SMART strip and two-way analyzer, split dGPU temp/power and clock charts, full 60 s `CoreGrid`, dedicated `temp_mem` binding, and °F/exact RPM consistency.
- Added a read-only `System specifications` section on the About page (CPU, RAM/swap/zram, GPUs without waking D3cold, storage without serials/WWN, display, battery health, OS/kernel/session) and included safe fields in plain-text diagnostics and redacted JSON snapshots.
- Completed a four-angle release audit fixing window lifecycle `Rc` cycles, cross-page temp-unit sync, D3cold `hwmon`/PCI guards, lexical helper validation before canonicalization, portable `OFlags::NOFOLLOW` atomic writes, pure-Rust IPv6 redaction preserving PCI BDFs, APT `Remv ` conflict parsing, `snapd` change ID validation, UTF-8 RGB parsing panic, IPC `SubscriptionLagged` timeout, `flock`-serialized MCP approvals, FD-free culprit scans routed through `asusius-sys`, recursive CLI JSON redaction, and GNOME Shell extension IPC (`v13`) timeout/backoff/async fallback hardening plus release workflow CI parity.
- Updated `SECURITY.md`, `CONTRIBUTING.md`, `docs/UI.md`, `docs/HARDWARE_TEST.md`, `docs/research/AUDIT_PROBLEMS_2026-12.md`, and `.github/PULL_REQUEST_TEMPLATE.md` to match the pure-Rust workspace.

### Audit & release polish notes (`v1.8.0`, 2026-12-30)

- Upgraded the pure-Rust GTK 4 cockpit UI with full-width, baseline-anchored Dashboard sparklines (`sparkline_effective_t0`, zero-alloc `SeriesRing::first_finite_since`), a segmented `MemoryAllocationRack`, a balanced `Temperatures` hero with a WCAG AA sleeping RTX 5050 `D3cold` thermal rail and measured `sleeping_rail_layout_y` tick clearance (`20°–100°` unclipped), Couture Quiet `inset 0 1px 0` specular card rims and inset brass active-profile indicators (`0px` hover jump), warm Morning parchment light-mode parity, hairline table dividers, `compute_sidebar_scroll_target` snapping, and refreshed dark/light showcase screenshots (`docs/screenshots/`).
- Kept Regular-weight `Geist Mono` tabular numerals without loading bold monospace font faces; Ubuntu 24.04 CI `Full UI QA` (`e74531e`) passed `105/105` (`--measure` `54.47 MiB` RSS / `38.82 MiB` PSS / `14.68 MiB` `Pss_Anon` / `0.00 MiB` swap; 5-sweep `--soak` `55.52 MiB` / `+0.54 MiB` drift).
- Guarded `uninstall.sh` `gnome-extensions` calls on an active session D-Bus with symmetric `GSETTINGS_BACKEND` handling and unconditional `extension-enabled.state` cleanup, and isolated `XDG_RUNTIME_DIR` plus a `guard-bin` stub in `tests/test_install.sh`.

### Audit & release polish notes (`v1.7.0`, 2026-12-28)

- Expanded standalone direct `/sys` and USB HID hardware coverage across `asus-armoury` metadata/bounds and `asus-nb-wmi` fallbacks, firmware attribute CLI commands and multi-value `PerformancePage` controls, direct `hidraw` Aura discovery/packet lighting (vendor interface protocol `00` udev guard, excluding LampArray PID `0x19B6`), AC/battery keyboard idle brightness and power-state controls with cross-DE idle fallback, and DMI quirks for Zenbook, ProArt, Vivobook, ROG Ally, and 2025/2026 models.
- Hardened non-APT updates parsing and recovery parity (`dnf4`/`dnf5`, `pacman`, `zypper`), `deb822`/IPv6/proxy/`NO_PROXY` preflight checks, and `PackageKitBackend`/`fwupd` transaction guards (including battery threshold clamping to `100` and whitespace-bounded XML attribute matching) backed by mock end-to-end tests.
- Added `systemd-sysusers` group parity across Debian, RPM, Arch, Nix, and `install.sh`, hardened GNOME Shell extension teardown with a deterministic `tools/package_ego_extension.py` bundler and `tests/test_ego_compliance.js`, and documented the multi-registry publish runbook (AUR, COPR, EGO, APT, Flatpak).
- Refreshed `docs/demo/quickstart.gif` (7-frame `960x600`, `325.3 KiB`) and RGB-optimized `docs/screenshots/*.png` from the live pure-Rust UI, and updated `docs/upstream/FX608JHR-power-limits.md` against the `2026-12-28` read-only hardware check (`asusd` inactive/masked, numeric limits left blank).
- Isolated `asusius-cli` and `McpServer` hardware-state writes (`hardware-state.json`, `one-shot-charge.json`, `active-scenario.json`, and `kbd hw` config/IPC reloads) from fake sysfs roots and `ASUSIUS_FAKE_WORLD=1` with regression coverage in `crates/asusius-cli/tests/state_isolation_tests.rs`, and added standalone battery charge-limit gap and privilege-deferral diagnostics to `asusius doctor` and `asusiusd`.

### Audit & release polish notes (`v1.5.0`, 2026-12-13)

- Separated `Manual`, `GameMode`, and `CLI` scenario ownership, scoped snapshot restoration to touched fields while preserving subsequent manual hardware edits, enforced recovery snapshots before mutations, and restricted `MockDbusTransport` strictly to explicit test/simulation modes.
- Validated non-empty unique `fwupd` `DeviceId` targets and fresh AC/battery power telemetry before firmware handoff, added pre-dispatch cancellation checks allowing committed firmware transactions to finish cleanly, and unified version-verification and unreachable-source exclusion (`Skip packages from unreachable sources`).
- Bound Fan curves drafts to `(profile, fan)` with monotonic request IDs and independent per-fan backend verification, isolated `ASUSIUS_FAKE_WORLD` writes completely from host sysfs, switched GUI config saves to atomic field-level `ConfigPatch` updates, and expanded `--qa-audit` collision and `390 px @ 125%` layout gates.
- Completed the Bordeaux Precision Instrument Panel 21-page redesign (with dial icon emblem) and added AC/battery automatic refresh rates, custom preset editor + per-game overrides, CPU boost/EPP tuning, Battery efficiency & wear comparisons, interactive rule simulator, service journal logs, process pause, and network bit-rate toggle.

### Audit & release polish notes (`v0.3.4`, 2026-12-08)

- Isolated unreachable third-party APT downloads in `pk_update` (bounded retry excluding
  failed packages and multi-arch siblings, skipping non-retryable PackageKit error codes
  and cancellation) and attributed errors per package in `actions.apply` and `verify.verify`.
- Retained third-party APT `origin`/`label`/`site` metadata in `apt.check_python_apt()`
  when `archive` is empty.

### Audit & release polish notes (`v0.3.2`, 2026-12-07)

- Fixed per-frame `fsync()` storms in `KbdWriter`/`status.json`, notification flash restoration
  without a base effect, `agent-notify` startup lock deadlock, backward clock jump approvals,
  and MCP `prompts/get` / trigger sanitization / `since` bounds.
- Enforced D-Bus `asusd` profile `3 -> Quiet` mapping, `MinValue`/`MaxValue`/`ScalarIncrement`
  validation, PPD/UPower fallback, dGPU sleep guards and idle backoff, USB-C PD detection,
  zypper XML entity hardening, and expanded critical systemd unit protection.
- Fixed Dashboard `asusiusd` onboarding import, chart contrast and multi-series dash patterns,
  GNOME Shell extension horizontal workspace drags / GNOME 45 compatibility / `disable()`
  cleanup, Arch `/usr/lib/asusius/asusius-helper` polkit path, and added `asusius --version`
  and redacted `asusius doctor`.
- Consolidated CI workflow updates manually, enabled Ruff `UP` rules, pruned 74 unreferenced
  screenshots (`9.23 MiB` -> `1.33 MiB`), and added `docs/brand/social-preview.png`.

### Audit & CI hardening notes (`v0.3.1`, 2026-11-22)

- Fixed telemetry unit churn (`fmt.sticky_bytes`, `fmt.sticky_rate`, pre-threshold rounding),
  fan-key collisions in `sensors.py`, `CoreGrid` `°F` formatting, and Battery range-chip toggle guard
  plus keyboard history navigation.
- Hardened D-Bus connect timeouts, update lockfile permissions (`0o700`/`0o600`), scheduler lock
  separation, read-only `dry_run` write validation, sysfs/proc/NVML/MCP edge cases, UI parked-page
  state preservation, and GNOME 49 Shell feature detection.
- Upgraded CI/release workflows (`concurrency`, Python 3.13 pure-Python leg, PR/push `--quick` UI QA
  gate, pre-release Ruff + unit test gates, and build provenance attestation) and expanded
  `[tool.ruff.lint]` to `select = ["E", "F"]` across `src`, `tests`, and `tools`.
