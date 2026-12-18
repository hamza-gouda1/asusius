# Release checks

Reviewed on 2026-12-18. The automated test suite runs against fake hardware (`ASUSIUS_FAKE_ROOT`, `ASUSIUS_FAKE_WORLD=1`) and recorded system-service transactions; no package updates, firmware flashes or real desktop settings were modified by automated tests.

- **Pure-Rust unit, property, and contract suites** (`cargo test --workspace --locked` + `--features qa` `stage4_qa_tests`): state-machine, hardware sysfs/D-Bus fixture, MCP, IPC, update runner, and soak evaluator tests.
- **Source/parity, packaging metadata, shell, and GJS extension checks:** `parity_gates`, `stage5_packaging_tests` (version sync, contrast, icons, palette sync), `desktop-file-validate`, `appstreamcli validate --no-net`, `shellcheck -S warning`, temporary-home round-trip installer tests (`tests/test_install.sh`), `glib-compile-schemas --strict --dry-run`, and 6 GJS ES-module extension suites (`tests/test_*.js`).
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
Verify version sync across `Cargo.toml`, `Cargo.lock`, `packaging/arch/PKGBUILD`,
`packaging/arch/.SRCINFO`, `packaging/deb/control`, `packaging/rpm/asusius.spec`,
`flake.nix`, `data/Asusius.metainfo.xml`, and `CHANGELOG.md` via `cargo test --workspace`,
plus desktop/AppStream validation, `shellcheck`, `tests/test_install.sh`, and all 6 `gjs`
extension tests on the exact commit to be tagged (and confirm green CI on GitHub first).

Then create a new annotated tag (`git tag -a vX.Y.Z -m "Asusius vX.Y.Z"`), build the clean
deterministic source archive:

    rm -rf dist
    python3 tools/release_archive.py --tag vX.Y.Z --out dist
    (cd dist && sha256sum -c SHA256SUMS)

Publish the `dist/asusius-X.Y.Z.tar.gz` and `dist/SHA256SUMS` assets via the `Release archives`
workflow (or upload directly), then pin `sha256sums` in `packaging/arch/PKGBUILD` before updating
the AUR package. Keep new development under `[Unreleased]`; published tags and archives remain
immutable.

### GitHub maintenance notes (resolved in `v0.2.1`)

- **`v0.2.0` GitHub Release (`7b0caa3`)**: superseded by **`v0.2.1`**, with `v0.2.0`
  release notes updated to reference `asusius-0.2.0.tar.gz` and its matching SHA-256.
- **GitHub Issue `#3`**: updated to instruct testers to run `asusius capabilities --json`.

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
