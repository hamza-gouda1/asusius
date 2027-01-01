%bcond_with network

Name:           asusius
Version:        1.9.0
Release:        1%{?dist}
Summary:        Control centre, daemon, CLI, and MCP server for ASUS TUF and ROG laptops

License:        GPL-3.0-or-later
URL:            https://github.com/hamza-gouda1/asusius
Source0:        %{url}/releases/download/v%{version}/%{name}-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  glib2-devel
BuildRequires:  systemd-rpm-macros
BuildRequires:  desktop-file-utils
BuildRequires:  appstream
BuildRequires:  pkgconfig(gtk4)
BuildRequires:  pkgconfig(libadwaita-1)
BuildRequires:  pkgconfig(cairo)
BuildRequires:  pkgconfig(pangocairo)

Requires(pre):  shadow-utils
Requires:       gtk4
Requires:       libadwaita
Requires:       cairo
Requires:       pango
Requires:       hicolor-icon-theme
Requires:       polkit

Suggests:       asusctl
Suggests:       cardwire
Suggests:       supergfxctl
Suggests:       power-profiles-daemon
Suggests:       tuned-ppd
Suggests:       fwupd
Suggests:       flatpak
Suggests:       gnome-shell

%description
Asusius provides a pure-Rust GTK 4 / Libadwaita control centre, live telemetry,
power profiles, fan curves, GPU mode switching, battery charge limits, display
refresh control, keyboard RGB effects, system update pre-flight checking, and an
MCP agent server for ASUS TUF and ROG laptops.

%prep
%autosetup

%build
# Offline RPM builds require vendored Cargo sources configured in .cargo/config.toml.
export ASUSIUS_HELPER_BIN=%{_libexecdir}/asusius-helper
export CARGO_INCREMENTAL=0
%if %{with network}
cargo build --release --workspace --locked
%else
export CARGO_NET_OFFLINE=true
cargo build --release --workspace --locked --offline
%endif

%install
install -Dm0755 target/release/asusius %{buildroot}%{_bindir}/asusius
install -Dm0755 target/release/asusius-gui %{buildroot}%{_bindir}/asusius-gui
install -Dm0755 target/release/asusiusd %{buildroot}%{_bindir}/asusiusd
install -Dm0755 target/release/asusius-helper %{buildroot}%{_libexecdir}/asusius-helper
ln -s asusius %{buildroot}%{_bindir}/asusius-mcp

install -Dm0644 packaging/polkit/io.github.hamzagouda.asusius.policy \
    %{buildroot}%{_datadir}/polkit-1/actions/io.github.hamzagouda.asusius.policy
sed -i 's|/usr/libexec/asusius-helper|%{_libexecdir}/asusius-helper|g' \
    %{buildroot}%{_datadir}/polkit-1/actions/io.github.hamzagouda.asusius.policy
install -Dm0644 data/Asusius.desktop \
    %{buildroot}%{_datadir}/applications/io.github.hamzagouda.Asusius.desktop
install -Dm0644 data/Asusius.metainfo.xml \
    %{buildroot}%{_metainfodir}/io.github.hamzagouda.Asusius.metainfo.xml
install -Dm0644 data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius.svg \
    %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius.svg
install -Dm0644 data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg \
    %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg
install -d %{buildroot}%{_datadir}/icons/hicolor/scalable/actions
install -m0644 data/icons/hicolor/scalable/actions/asusius-*-symbolic.svg \
    %{buildroot}%{_datadir}/icons/hicolor/scalable/actions/
install -Dm0644 data/systemd/asusiusd.service \
    %{buildroot}%{_userunitdir}/asusiusd.service
install -Dm0644 data/quirks/models.json \
    %{buildroot}%{_datadir}/asusius/quirks/models.json
install -Dm0644 packaging/udev/99-asusius.rules \
    %{buildroot}%{_udevrulesdir}/99-asusius.rules
install -Dm0644 packaging/sysusers/asusius.conf \
    %{buildroot}%{_sysusersdir}/asusius.conf

mkdir -p %{buildroot}%{_datadir}/gnome-shell/extensions/asusius-quick@hamza-gouda
cp -a extension/asusius-quick@hamza-gouda/. \
    %{buildroot}%{_datadir}/gnome-shell/extensions/asusius-quick@hamza-gouda/
rm -f %{buildroot}%{_datadir}/gnome-shell/extensions/asusius-quick@hamza-gouda/schemas/gschemas.compiled
glib-compile-schemas \
    %{buildroot}%{_datadir}/gnome-shell/extensions/asusius-quick@hamza-gouda/schemas

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/io.github.hamzagouda.Asusius.desktop
appstreamcli validate --no-net %{buildroot}%{_metainfodir}/io.github.hamzagouda.Asusius.metainfo.xml

%pre
if ! getent group asusius >/dev/null 2>&1; then
    if command -v systemd-sysusers >/dev/null 2>&1; then
        printf 'g asusius -\n' | systemd-sysusers - >/dev/null 2>&1 || true
    fi
    if ! getent group asusius >/dev/null 2>&1 && command -v groupadd >/dev/null 2>&1; then
        groupadd -r asusius || getent group asusius >/dev/null 2>&1
    fi
fi
exit 0

%post
%systemd_user_post asusiusd.service
if [ -d /run/udev ] && command -v udevadm >/dev/null 2>&1; then
    udevadm control --reload-rules >/dev/null 2>&1 || true
    udevadm trigger --subsystem-match=leds --subsystem-match=hidraw --subsystem-match=platform-profile --subsystem-match=power_supply >/dev/null 2>&1 || true
fi

%preun
%systemd_user_preun asusiusd.service

%files
%license LICENSE
%doc README.md CHANGELOG.md
%{_bindir}/asusius
%{_bindir}/asusius-gui
%{_bindir}/asusius-mcp
%{_bindir}/asusiusd
%attr(0755,root,root) %{_libexecdir}/asusius-helper
%{_datadir}/polkit-1/actions/io.github.hamzagouda.asusius.policy
%{_datadir}/applications/io.github.hamzagouda.Asusius.desktop
%{_metainfodir}/io.github.hamzagouda.Asusius.metainfo.xml
%{_datadir}/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius*.svg
%{_datadir}/icons/hicolor/scalable/actions/asusius-*-symbolic.svg
%{_userunitdir}/asusiusd.service
%{_datadir}/asusius/quirks/models.json
%{_udevrulesdir}/99-asusius.rules
%{_sysusersdir}/asusius.conf
%{_datadir}/gnome-shell/extensions/asusius-quick@hamza-gouda

%changelog
* Wed Dec 30 2026 Hamza Gouda <hraafat357@gmail.com> - 1.9.0-1
- Overhaul telemetry charts, focus rings, Memory and Storage observability, and hover latency across all 21 GUI pages (explicit :focus:focus-visible allowlist and non-focusable structural containers, zero-alloc pointer scrubbing with transient hover-only ImageSurface static cache, unit-first Extended Wilkinson ticks, right-anchored warm-up X-axis, asymmetric Y hysteresis, CVD-safe teal accent, 6-segment MemoryCompositionBar, unstacked RAM history with truthful scrubbed Swap used and PSI floor, linked Storage throughput/await charts with visible SMART strip and two-way analyzer, split dGPU temp/power and clock charts, full 60 s CoreGrid, temp_mem binding, and °F/rpm consistency); add read-only System specifications section to About page; fix window lifecycle Rc cycles, temp-unit sync, D3cold hwmon/PCI safety guards, lexical helper validation, portable O_NOFOLLOW writes, pure-Rust IPv6 redaction, APT Remv conflict parsing, snapd validation, UTF-8 RGB panic, IPC lag timeout, flock-serialized MCP approvals, and CLI redaction; harden GNOME extension IPC timeout/backoff/async fallback (v13) and release CI checks; update SECURITY.md, UI.md, CONTRIBUTING.md, HARDWARE_TEST.md, PR template, and audit ledger

* Wed Dec 30 2026 Hamza Gouda <hraafat357@gmail.com> - 1.8.0-1
- Upgrade pure-Rust GTK 4 UI to full-width Dashboard sparklines, segmented MemoryAllocationRack, balanced Temperatures hero with sleeping RTX 5050 D3cold thermal rail and unclipped tick layout, Couture Quiet inset specular rims and brass active profile indicators, Morning parchment light-mode parity, refined table dividers and sidebar scroll snapping, and refreshed showcase screenshots; guard uninstall.sh gnome-extensions calls on session D-Bus and isolate tests/test_install.sh XDG_RUNTIME_DIR to protect live desktop extensions

* Mon Dec 28 2026 Hamza Gouda <hraafat357@gmail.com> - 1.7.0-1
- Expand standalone direct /sys and USB HID hardware coverage (asus-armoury metadata/bounds and asus-nb-wmi fallback, firmware attribute CLI commands and multi-value Performance controls, direct hidraw Aura discovery and packet backend excluding 0x19B6 with vendor-interface udev guard, AC/battery keyboard idle brightness and power-state controls with cross-DE idle fallback, and expanded DMI quirks catalog for Zenbook, ProArt, Vivobook, ROG Ally, and 2025/2026 models); harden non-APT updates parsing/recovery parity (dnf4/dnf5, pacman, zypper), deb822/IPv6/proxy/NO_PROXY preflight, and PackageKit/fwupd transaction guards with mock e2e tests; isolate CLI/MCP hardware-state writes from fake sysfs roots and ASUSIUS_FAKE_WORLD=1 and warn on standalone battery charge-limit gaps/privilege deferral in doctor and asusiusd; add sysusers group parity across distro targets, EGO teardown hardening with deterministic zip bundler, and AUR/COPR/EGO/APT/Flatpak publish runbook; refresh pure-Rust quickstart.gif and UI screenshots and update FX608JHR power-limits probe
* Fri Dec 25 2026 Hamza Gouda <hraafat357@gmail.com> - 1.6.0-1
- Eliminate mode-switching UI bounce and RGB LedMode desync with a 2 s self-healing TTL cache, immediate IPC SetProfile status sync (skipping redundant writes when already applied), immediate GUI ProfileChanged emission with pending-profile poll guard, CLI IPC notifications, and serialized background metadata refreshes; fix all four Updates page bugs (multiarch :i386 ID/show/policy/PackageKit matching, dpkg --audit and orphan Conf warnings with copyable repair command, kept-back/phased waiting items with policy version backfill, and unconditional post-apply cache reconciliation/deduplication); add Standalone Phase 2 least-privilege udev rules (99-asusius.rules) with direct writable kbd_rgb_mode preference and asusd.ron coexistence conflict warnings in doctor and PerformancePage; refresh yanked serde 1.0.229 to 1.0.230

* Wed Dec 23 2026 Hamza Gouda <hraafat357@gmail.com> - 1.5.8-1
- Eliminate 6-hourly systemd-oomd kills in asusiusd by serializing background update checks with timeouts and kill_on_drop, removing MemorySwapMax=0, raising CPUQuota=40%, and adding ManagedOOMPreference=omit; add event-driven platform_profile POLLPRI and legacy PPD D-Bus wakeup; prefer passwordless PPD profile switching across sys, CLI, and GUI (FX608JHR CLI switch 98-108 ms -> 14.6-34.4 ms, end-to-end hardware RGB 30.9-46.2 ms); fix RGB retry backoff, writable sysfs fallback, LedMode cache, and manual kbd hw reload coordination; reconcile stale manual scenarios; offload blocking GUI samplers to spawn_blocking and fix keyboard/fans/performance/automation/updates page bugs; add async IPC writes and lazy daemon fallback in Quick Settings; add --version, helper drift, and daemon health checks to helper, install.sh, and doctor

* Sun Dec 20 2026 Hamza Gouda <hraafat357@gmail.com> - 1.5.7-1
- Make asusd strictly optional on modern Linux kernels (6.12+) by routing performance profiles (platform_profile class and throttle_thermal_policy fallback), 8-point custom fan curves (platform asus_custom_fan_curve hwmon), TUF keyboard RGB and brightness, battery charge limit, and asus-armoury firmware attributes (including reboot GPU MUX) directly through asusius-sys and asusius-helper with boot/resume persistence in asusiusd; harden helper canonical path and sibling validation; keep cardwire (primary) and legacy supergfxd (fallback) for runtime GPU switching

* Sat Dec 19 2026 Hamza Gouda <hraafat357@gmail.com> - 1.5.6-1
- Add OpenGamingCollective/cardwire D-Bus GPU mode backend (org.opengamingcollective.cardwire) with instant rebootless Integrated/Hybrid/Manual/Smart switching across core, sys, CLI/MCP, GUI, and Quick Settings, keeping supergfxd as legacy fallback; protect cardwired.service; break disk-scanner hog-pruning ties by apparent size; build attested .deb packages in Release archives workflow; and tighten README for laptop owners

* Sat Dec 19 2026 Hamza Gouda <hraafat357@gmail.com> - 1.5.5-1
- Add passive evdev touchpad gesture observer in asusiusd for instant 4-finger tap, 4-finger double-tap, and 5-finger tap/swipe/pinch gestures, expand GNOME Shell extension with MPRIS-aware pause-or-mute, brightness, profile cycling, and stepped 15-degree rotation dials, and expose all 20 gestures and 23 actions in GesturesPage

* Sat Dec 19 2026 Hamza Gouda <hraafat357@gmail.com> - 1.5.4-1
- Replace jwalk/rayon disk scanner with a zero-thread arena-backed DFS scanner, fix StoragePage parking and shell retry scheduling (full / scan peak RSS 93.4 MiB vs 967.1 MiB VmHWM, returning to 75.0 MiB after parking), and complete GUI/sys/daemon memory, thread, FD, and lifecycle audit

* Fri Dec 18 2026 Hamza Gouda <hraafat357@gmail.com> - 1.5.3-1
- Await PackageKit RefreshCache signals with unreachable-host timeout caps, add live Flatpak remote-ls checks, track latest /var/lib/apt/lists timestamps, and trigger metadata refresh on GUI, command palette, and daemon update checks
* Wed Dec 16 2026 Hamza Gouda <hraafat357@gmail.com> - 1.5.2-1
- Keep keyboard lighting active across AC plug/unplug and notification flashes, persist and restore custom battery charge limits across Charge to 100% once, and raise asusiusd MemoryHigh to 256M
* Sun Dec 13 2026 Hamza Gouda <hraafat357@gmail.com> - 1.5.1-1
- Apply keyboard colour changes immediately, eliminate re-entrant selection crashes in Processes and Services, and fix APT phasing detection, host matching, and filter handling in Updates
* Sun Dec 13 2026 Hamza Gouda <hraafat357@gmail.com> - 1.5.0-1
- Redesign all 21 pages with the Bordeaux Precision Instrument Panel layout and dial icon, harden preset/restore ownership, firmware updates, fan drafts, memory rings, and atomic config patches, and add AC/battery auto refresh rate, custom preset editor, per-game overrides, battery efficiency comparison, interactive rule simulator, and service journal logs
* Fri Dec 11 2026 Hamza Gouda <hraafat357@gmail.com> - 1.1.0-1
- Eliminate daemon D3cold NVML FD leaks and idle wakeups, restore full CLI subcommands, refine Atelier UX clarity, and add Workflows, Keyboard Aura Moods, dGPU Sleep Assistant, multi-display VRR toggle, fan safety guardrails, and battery history exports

* Wed Dec 09 2026 Hamza Gouda <hraafat357@gmail.com> - 1.0.0-1
- Replace Python GTK4 UI with pure-Rust asusius-gui and drop Python runtime dependencies
