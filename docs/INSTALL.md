# Install

Requirements: Linux, GTK 4, Libadwaita 1.5, Cairo/Pango, and `glib-compile-schemas` (for the GNOME Shell extension), plus a Rust toolchain (`cargo` / `rustc >= 1.89`) when building from source.
For ASUS hardware controls on modern kernels (6.12+): no `asusd` daemon is required. Performance profiles, 8-point `asus_custom_fan_curve` fan curves, TUF `kbd_rgb_*` lighting & brightness, battery charge limits, and `asus-armoury` attributes (including reboot GPU MUX `gpu_mux_mode` and `dgpu_disable`) work directly via kernel `/sys` and the zero-`unsafe` `asusius-helper` polkit helper. [`cardwire`](https://github.com/OpenGamingCollective/cardwire) (recommended for instant, rebootless GPU mode switching via eBPF LSM) or legacy `supergfxd` handles runtime GPU switching. Keep `asusd` (asusctl 6.x) only as an optional fallback for older kernels, ROG per-key RGB, AniMe Matrix, or Slash Lighting. Set `ASUSIUS_DISABLE_ASUSD=1` to force standalone mode even when `asusd` is running. On non-ASUS machines, system monitoring, process/service management, updates, and GNOME gestures remain available.
Nothing is downloaded by the installer; `./install.sh` verifies GTK 4 / Libadwaita / Cargo dependencies upfront and prints exact distro install commands if anything is missing:

- **Ubuntu / Debian**: `sudo apt install cargo rustc pkg-config libgtk-4-dev libadwaita-1-dev libpango1.0-dev libcairo2-dev libglib2.0-bin`
- **Fedora**: `sudo dnf install cargo rust pkgconf-pkg-config gtk4-devel libadwaita-devel pango-devel cairo-devel glib2`
- **Arch Linux**: `sudo pacman -S rust pkgconf gtk4 libadwaita pango cairo glib2`
- **openSUSE**: `sudo zypper install cargo rust pkg-config gtk4-devel libadwaita-devel pango-devel cairo-devel glib2-tools`

## Distribution packages

All native distro packages ship `asusius`, `asusius-gui`, `asusiusd`, `asusius-helper` (`0755`),
`asusius-mcp`, the polkit policy, `packaging/udev/99-asusius.rules`, `packaging/sysusers/asusius.conf`,
and the GNOME Shell extension:

- **Debian / Ubuntu (`.deb`):** `sudo apt install ./asusius_1.9.0_amd64.deb` — `postinst` creates the
  `asusius` system group idempotently (via `systemd-sysusers` with `groupadd --system` fallback),
  compiles the extension schema, refreshes icon/desktop caches, and reloads/triggers `udev` for
  `leds`, `hidraw`, `platform-profile`, and `power_supply`.
- **Fedora / COPR (RPM):** `packaging/rpm/asusius.spec` creates the `asusius` system group in `%pre`,
  installs `/usr/lib/sysusers.d/asusius.conf` and `/usr/lib/udev/rules.d/99-asusius.rules`, validates
  desktop/AppStream metadata in `%check`, and triggers `systemd_user_*` and `udevadm` in `%post`/`%preun`.
- **Arch Linux (AUR):** `packaging/arch/PKGBUILD` installs `/usr/lib/sysusers.d/asusius.conf` and
  `/usr/lib/udev/rules.d/99-asusius.rules` (ALPM hooks create the `asusius` group and reload udev
  automatically; `options=('!lto')` keeps `ring` linking cleanly in `extra-x86_64-build`).
- **Flatpak:** `packaging/flatpak/io.github.hamzagouda.Asusius.yml` talks to system D-Bus daemons
  (`--system-talk-name`) and session display/idle interfaces (`--talk-name`). Host-side
  `99-asusius.rules`, the `asusius` group, `hidraw`, and `/usr/libexec/asusius-helper` (`pkexec`)
  require native distro packages or manual host setup.

For passwordless direct writes to `asus::kbd_backlight`, allow-listed USB HID Aura `hidraw`
devices, `platform_profile`, and `charge_control_end_threshold`, add your user to the `asusius`
group and log out and back in:

    sudo usermod -aG asusius "$USER"

## User install (no root)

    ./install.sh --dry-run     # see what would happen
    ./install.sh               # copies into ~/.local, adds launchers and the .desktop file
    asusius status             # ~/.local/bin must be on PATH
    asusius-gui

Files: `~/.local/share/asusius/`, `~/.local/bin/asusius{,-gui,-mcp,d}`, desktop entry,
app & symbolic icons, metainfo, and the extension in `~/.local/share/gnome-shell/extensions/`.
Files that already exist and are not ours are backed up to `~/.local/state/asusius/backup/`
and restored by `./uninstall.sh` (or `./install.sh --uninstall`). Skip the extension with
`--no-extension` (non-GNOME desktops skip the extension and GNOME shortcuts automatically).
The per-user `asusiusd` service is installed with the configured `--bin-dir` (`ASUSIUS_BIN_DIR`)
in `PATH` and started by default (`--no-daemon` skips it; container/non-systemd environments
install the unit without failing). Its original unit and enabled/active state are restored on
uninstall. `ASUSIUS_NO_SYSTEMD=1` installs files without contacting the manager, for isolated
tests. `XDG_CONFIG_HOME` is respected for the user unit.

## Quick Settings extension

    gnome-extensions enable asusius-quick@hamza-gouda

Targets GNOME Shell 45–49 (hardware-tested on GNOME Shell 46). On Wayland, a newly copied
extension appears only after you log out and back in; if GNOME Shell already lists it, `./install.sh` enables it for you. It talks to `power-profiles-daemon` (kernel `platform_profile`) first and keeps `xyz.ljones.Asusd` as an optional fallback. It never sets colours: it follows the shell theme.
To verify and build a deterministic `extensions.gnome.org` bundle (flat zip, `"version"` stripped,
raw schema XML only per GNOME 44+ rules), run:

    python3 tools/package_ego_extension.py --out dist --check

When the profile changes outside its menu, for example with **Fn+F5** or from another app, it shows the new profile
(Quiet, Balanced or Performance) in an on-screen display like the volume keys do. The value it
reads at startup is not announced, and several presses within 300 ms show only the last one.

## App keys with Focus Keys (recommended)

A GNOME custom shortcut runs a command. On Wayland a command cannot hand the focus to an app that
is already running, so pressing the Armoury key with Asusius open only gives a "Asusius is
ready" notification. The `focus-keys@hamza-gouda` extension from
[bordeaux-gnome](https://github.com/hamza-gouda1/bordeaux-gnome) has the shell raise the window
instead (on any workspace), or start the app when it is not running.

When it is installed for your user **and enabled** (bordeaux-gnome's `./install.sh` does both),
`./install.sh` writes our keys into its shortcut list instead of making custom shortcuts:

| Key | Opens | Flag |
| --- | --- | --- |
| XF86Launch3 (Armoury Crate key, or the `--hotkey` you chose) | Asusius | Default (`--no-hotkey` disables) |
| XF86Launch1 (the other Armoury key code, only with the default `--hotkey`) | Asusius | Default (`--no-hotkey` disables) |
| Copilot key, `<Shift><Super>XF86TouchpadOff` | Claude (`com.anthropic.Claude.desktop`) | Opt-in (`--with-copilot-key`, `--copilot-key=ACCEL`) |

The mic mute key (`XF86AudioMicMute`) and GNOME mic-mute binding are left untouched by default.
Pass `--with-mic-key` (or `--mic-key=KEYSYM`) to bind it to `playerctl play-pause` as a custom shortcut. Entries you
already have are kept; a key used by one of your own custom shortcuts is skipped with a note. Our
entries are listed in `~/.local/state/asusius/backup/focus-keys.added` and `--uninstall`
removes exactly those (the list as it was before is in `focus-keys.orig`).

**Migration from an earlier install:** the custom shortcuts "Asusius" (`.../asusius/`),
"Claude" (`.../asusius-claude/`) and the XF86Launch1 shortcut that was retargeted from the
old "ASUS Armoury Control Center" are removed, so the extension is the only owner of those keys
(the shell gives each key to one grab). `takeover.tsv` is kept, so `--uninstall` still restores
your original "ASUS Armoury Control Center" shortcut and puts it back in the list.

Order: run bordeaux-gnome's `./install.sh` first, then this one; log out and back in once so the
extension starts. Without the extension (or with `--no-focus-keys`) everything below applies
unchanged; running `./install.sh` again after removing the extension brings the custom shortcuts
back.

## Armoury Crate key shortcut (without Focus Keys)

`./install.sh` also adds a GNOME custom shortcut named "Asusius" that runs
`~/.local/bin/asusius-gui` on **XF86Launch3**. The app has a fixed application id, so
pressing the key again does not start a second copy (on Wayland GNOME may only notify you that it
is ready; see Focus Keys above). Your other
custom shortcuts are kept: the entry `.../custom-keybindings/asusius/` is appended to the list,
the previous list is saved to `~/.local/state/asusius/backup/custom-keybindings.list`, and
`--uninstall` removes only our entry. If another custom shortcut already uses the key, ours is not
added. Options: `--no-hotkey` skips it, `--hotkey=XF86Launch1` picks another key.

Why XF86Launch3: the kernel's asus-nb-wmi keymap sends WMI code 0x38 ("Armoury Crate") as KEY_PROG3
(202) from the input device "Asus WMI hotkeys"; XKB maps evdev 202 to keycode 210, `<I210>`, which
`xkb/symbols/inet` defines as XF86Launch3. Check it on your machine: Settings > Keyboard > Keyboard
Shortcuts > add a custom shortcut and press the key (it shows the captured name), or run `xev` from
a terminal, keep its window focused and press the key (look for `keycode 210 ... XF86Launch3`).
If it shows something else (for example XF86Launch1, KEY_PROG1 from WMI 0x86/0x8A, or XF86Launch4),
run `./install.sh --hotkey=<that name>`. Keysyms already bound by GNOME itself are not used.

## Background service permissions

The user service keeps `NoNewPrivileges=yes`. Direct sysfs writes work whenever writable;
root-only changes cannot elevate through the polkit sysfs helper inside the daemon and are
reported as deferred (apply them from the interactive GUI/CLI below, or use optional `asusd` /
`power-profiles-daemon`).

## Root-only writes (polkit helper)

On modern kernels (6.12+), Asusius writes directly to `/sys` and uses the allow-listed
`asusius-helper` through `pkexec` when a sysfs node returns `EACCES`. Optional `asusd` is only
needed for older kernels or USB HID lighting (ROG per-key RGB, AniMe Matrix, Slash Lighting).
`./install.sh --system` prints the exact commands, it never runs them:

    sudo install -Dm0755 ~/.local/share/asusius/bin/asusius-helper /usr/libexec/asusius-helper
    sudo install -Dm0644 packaging/polkit/io.github.hamzagouda.asusius.policy \
        /usr/share/polkit-1/actions/io.github.hamzagouda.asusius.policy
    # Optional least-privilege udev rule + system group (no asusd/pkexec for supported nodes):
    sudo install -Dm0644 packaging/sysusers/asusius.conf /usr/lib/sysusers.d/asusius.conf
    sudo systemd-sysusers /usr/lib/sysusers.d/asusius.conf
    sudo usermod -aG asusius "$USER"  # log out and back in for direct hidraw/profile/battery writes
    sudo install -Dm0644 packaging/udev/99-asusius.rules /usr/lib/udev/rules.d/99-asusius.rules
    sudo udevadm control --reload-rules && sudo udevadm trigger -s leds -s hidraw -s platform-profile -s power_supply

The helper accepts only `write <path> <value>` (or `write-batch`) for: `platform_profile`,
`platform-profile-<N>/profile` (ASUS drivers), `throttle_thermal_policy` (`0|1|2`),
asus-armoury `attributes/*/current_value` (checked against `min_value`/`max_value`/`possible_values`/
`scalar_increment`), `charge_control_end_threshold` (`20–100`), `asus::kbd_backlight` brightness
and `kbd_rgb_*`, and `asus_custom_fan_curve` / `asus` enable hwmon nodes (including canonical
`/sys/devices/platform/...` paths). Paths are resolved with `realpath` and must stay under
`/sys` with `O_NOFOLLOW` traversal. Authorisation is `auth_admin_keep`.

## Uninstall

    ./uninstall.sh
    # If you previously installed the optional root helper / udev / sysusers files (--system), remove them with:
    sudo rm -f /usr/libexec/asusius-helper /usr/lib/asusius/asusius-helper /usr/share/polkit-1/actions/io.github.hamzagouda.asusius.policy /usr/lib/udev/rules.d/99-asusius.rules /usr/lib/sysusers.d/asusius.conf
