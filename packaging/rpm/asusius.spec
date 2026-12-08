Name:           asusius
Version:        0.4.0
Release:        1%{?dist}
Summary:        Control centre, daemon, CLI, and MCP server for ASUS TUF and ROG laptops

License:        GPL-3.0-or-later
URL:            https://github.com/hamza-gouda1/asusius
Source0:        %{url}/releases/download/v%{version}/%{name}-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  glib2-devel
BuildRequires:  python3-devel
BuildRequires:  python3-pip
BuildRequires:  python3-setuptools
BuildRequires:  python3-wheel

Requires:       python3 >= 3.12
Requires:       python3-gobject
Requires:       python3-cairo
Requires:       gtk4
Requires:       libadwaita
Requires:       hicolor-icon-theme
Requires:       polkit

Recommends:     asusctl
Recommends:     supergfxctl

%description
Asusius provides live telemetry, power profiles, fan curves, GPU mode
switching, battery charge limits, display refresh control, keyboard RGB
effects, system update pre-flight checking, and an MCP agent server for ASUS
TUF and ROG laptops.

%prep
%autosetup

%build
export CARGO_NET_OFFLINE=true
cargo build --release --workspace --locked || cargo build --release --workspace
%pyproject_wheel

%install
%pyproject_install
%pyproject_save_files asusius

install -Dm0755 target/release/asusius %{buildroot}%{_bindir}/asusius
install -Dm0755 target/release/asusiusd %{buildroot}%{_bindir}/asusiusd
install -Dm0755 target/release/asusius-helper %{buildroot}%{_libexecdir}/asusius-helper

install -Dm0644 packaging/polkit/io.github.hamzagouda.asusius.policy \
    %{buildroot}%{_datadir}/polkit-1/actions/io.github.hamzagouda.asusius.policy
install -Dm0644 data/Asusius.desktop \
    %{buildroot}%{_datadir}/applications/io.github.hamzagouda.Asusius.desktop
install -Dm0644 data/Asusius.metainfo.xml \
    %{buildroot}%{_metainfodir}/io.github.hamzagouda.Asusius.metainfo.xml
install -Dm0644 data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius.svg \
    %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius.svg
install -Dm0644 data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg \
    %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg
install -Dm0644 data/systemd/asusiusd.service \
    %{buildroot}%{_userunitdir}/asusiusd.service
install -Dm0644 data/quirks/models.json \
    %{buildroot}%{_datadir}/asusius/quirks/models.json

mkdir -p %{buildroot}%{_datadir}/gnome-shell/extensions/asusius-quick@hamza-gouda
cp -a extension/asusius-quick@hamza-gouda/. \
    %{buildroot}%{_datadir}/gnome-shell/extensions/asusius-quick@hamza-gouda/
glib-compile-schemas \
    %{buildroot}%{_datadir}/gnome-shell/extensions/asusius-quick@hamza-gouda/schemas

%files -f %{pyproject_files}
%license LICENSE
%doc README.md CHANGELOG.md
%{_bindir}/asusius
%{_bindir}/asusiusd
%{_libexecdir}/asusius-helper
%{_datadir}/polkit-1/actions/io.github.hamzagouda.asusius.policy
%{_datadir}/applications/io.github.hamzagouda.Asusius.desktop
%{_metainfodir}/io.github.hamzagouda.Asusius.metainfo.xml
%{_datadir}/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius*.svg
%{_userunitdir}/asusiusd.service
%{_datadir}/asusius/quirks/models.json
%{_datadir}/gnome-shell/extensions/asusius-quick@hamza-gouda

%changelog
* Tue Dec 08 2026 Hamza Gouda <hraafat357@gmail.com> - 0.4.0-1
- Add Rust workspace core, static zero-unsafe helper, IPC daemon, and Group A/B/C upgrades
