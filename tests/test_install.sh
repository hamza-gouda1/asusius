#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
# Exercise install.sh in a throwaway HOME; the real one is never touched.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
export HOME=$T/home XDG_DATA_HOME=$T/home/.local/share XDG_STATE_HOME=$T/home/.local/state
unset ASUSIUS_BIN_DIR DBUS_SESSION_BUS_ADDRESS XDG_CURRENT_DESKTOP XDG_SESSION_TYPE
# Isolate runtime dir and trap any unguarded gnome-extensions call (without a
# session bus, real gnome-extensions falls back to $XDG_RUNTIME_DIR/bus).
mkdir -m 700 "$T/run"
mkdir -p "$T/guard-bin"
export XDG_RUNTIME_DIR=$T/run
export ASUSIUS_GUARD_EXT_LOG=$T/guard-ext.log
cat >"$T/guard-bin/gnome-extensions" <<'STUB'
#!/bin/sh
printf '%s\n' "$*" >>"$ASUSIUS_GUARD_EXT_LOG"
exit 0
STUB
chmod +x "$T/guard-bin/gnome-extensions"
export PATH="$T/guard-bin:$PATH"
# never talk to the real systemd user manager from the tests
export ASUSIUS_NO_SYSTEMD=1 ASUSIUS_SKIP_DEP_CHECK=1 ASUSIUS_SKIP_RUST_BUILD=1
REPO_VER=$(awk '
    /^\[workspace\.package\]/ { in_sec = 1; next }
    /^\[/ { in_sec = 0 }
    in_sec && /^version[[:space:]]*=/ { sub(/^[^"]*"/, "", $0); sub(/".*/, "", $0); print; exit }
' "$ROOT/Cargo.toml")

use_stubs=0
if [ ! -x "$ROOT/target/release/asusius" ] || [ ! -x "$ROOT/target/release/asusius-gui" ] \
    || [ ! -x "$ROOT/target/release/asusiusd" ] || [ ! -x "$ROOT/target/release/asusius-helper" ]; then
    use_stubs=1
elif "$ROOT/target/release/asusius-gui" --help 2>&1 | grep -Fq -- '--qa-audit'; then
    use_stubs=1
elif [[ "$("$ROOT/target/release/asusius" --version 2>&1 || true)" != *"$REPO_VER"* ]]; then
    use_stubs=1
fi

if [ "$use_stubs" = 1 ]; then
    mkdir -p "$T/prebuilt"
    for b in asusius asusius-gui asusiusd asusius-helper; do
        printf '#!/bin/sh\nif [ "${1:-}" = "--version" ]; then echo "%s %s"; elif [ "${1:-}" = "--help" ]; then echo "%s stub help"; else echo "%s %s"; fi\nexit 0\n' "$b" "$REPO_VER" "$b" "$b" "$REPO_VER" >"$T/prebuilt/$b"
        chmod +x "$T/prebuilt/$b"
    done
    export ASUSIUS_BIN_SRC=$T/prebuilt
else
    export ASUSIUS_BIN_SRC=$ROOT/target/release
fi
mkdir -p "$HOME/.local/bin"
# GNOME shortcuts go to a keyfile settings backend inside the temp HOME, never the real dconf
export GSETTINGS_BACKEND=keyfile XDG_CONFIG_HOME=$T/home/.config
KB=org.gnome.settings-daemon.plugins.media-keys
KBP=/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings
HAVE_KB=0
if command -v gsettings >/dev/null 2>&1 && gsettings list-keys "$KB" >/dev/null 2>&1; then
    HAVE_KB=1
    gsettings set "$KB" custom-keybindings "['$KBP/custom0/']"
    gsettings set "$KB.custom-keybinding:$KBP/custom0/" name 'Mine'
    gsettings set "$KB.custom-keybinding:$KBP/custom0/" command 'true'
    gsettings set "$KB.custom-keybinding:$KBP/custom0/" binding '<Super>x'
fi
fail() { echo "FAIL: $*" >&2; exit 1; }

# A match near the start of a large schema listing must not let grep exit early:
# under pipefail that closes the pipe, SIGPIPEs the producer, and hides the match.
streaming_keys() {
    printf 'mic-mute\n'
    for ((i = 0; i < 20000; i++)); do printf 'unused-%d\n' "$i"; done
}
if streaming_keys 2>/dev/null | grep -qx mic-mute >/dev/null; then
    fail "streaming fixture did not reproduce grep -q SIGPIPE"
fi
streaming_keys | grep -x mic-mute >/dev/null || fail "consuming grep missed an early schema key"
if grep -Eq 'list-keys[^|]*\|[[:space:]]*grep[^|]*-q' "$ROOT/install.sh"; then
    fail "gsettings list-keys pipeline still uses early-exit grep -q"
fi

echo "# my own launcher" >"$HOME/.local/bin/asusius"

"$ROOT/install.sh" --dry-run --no-copilot-key --no-mic-key >"$T/dry.txt"
if [ "$HAVE_KB" = 1 ]; then
    grep -q "gsettings set" "$T/dry.txt" || fail "dry run did not show the hotkey commands"
    [ "$(gsettings get "$KB" custom-keybindings)" = "['$KBP/custom0/']" ] || fail "dry run changed shortcuts"
fi
[ ! -e "$XDG_DATA_HOME/asusius" ] || fail "dry run created files"
grep -q "my own" "$HOME/.local/bin/asusius" || fail "dry run touched launcher"

"$ROOT/install.sh" --system --no-copilot-key --no-mic-key >"$T/out.txt"
grep -q "sudo install -Dm0755" "$T/out.txt" || fail "--system did not print sudo commands"
grep -Fq "99-asusius.rules" "$T/out.txt" || fail "--system did not print 99-asusius.rules"
grep -Fq "asusius.conf" "$T/out.txt" || fail "--system did not print asusius.conf"
grep -Fq "systemd-sysusers" "$T/out.txt" || fail "--system did not print systemd-sysusers"
grep -Fq -- "-s hidraw" "$T/out.txt" || fail "--system did not include hidraw udev trigger"
"$ROOT/install.sh" --no-copilot-key --no-mic-key >/dev/null   # second run = idempotent

[ -x "$XDG_DATA_HOME/asusius/bin/asusius" ] || fail "asusius binary missing"
[ -x "$XDG_DATA_HOME/asusius/bin/asusius-gui" ] || fail "asusius-gui binary missing"
[ -x "$XDG_DATA_HOME/asusius/bin/asusiusd" ] || fail "asusiusd binary missing"
[ -x "$XDG_DATA_HOME/asusius/bin/asusius-helper" ] || fail "asusius-helper binary missing"
[ -f "$XDG_DATA_HOME/asusius/quirks/models.json" ] || fail "quirks catalog missing"
[ -x "$HOME/.local/bin/asusius-gui" ] || fail "gui launcher missing"
grep -Fq 'exec ' "$HOME/.local/bin/asusius-gui" || fail "asusius-gui launcher missing exec"
grep -Fq '/asusius-gui "$@"' "$HOME/.local/bin/asusius-gui" \
    || fail "asusius-gui should invoke native binary"
! grep -Fq 'python3' "$HOME/.local/bin/asusius-gui" \
    || fail "asusius-gui launcher still references python3"
! grep -Fq 'python3' "$HOME/.local/bin/asusius" \
    || fail "asusius launcher still references python3"
[ -x "$HOME/.local/bin/asusiusd" ] || fail "daemon launcher missing"
[ -x "$HOME/.local/bin/asusius-mcp" ] || fail "mcp launcher missing"
[ -f "$HOME/.config/systemd/user/asusiusd.service" ] || fail "daemon unit missing"
grep -Fq "Environment=PATH=$HOME/.local/bin:/usr/local/bin:/usr/bin:/bin" \
    "$HOME/.config/systemd/user/asusiusd.service" || fail "daemon unit PATH not updated"
if [ -f "$ROOT/data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg" ]; then
    [ -f "$XDG_DATA_HOME/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg" ] \
        || fail "symbolic icon missing"
fi
[ -f "$XDG_DATA_HOME/gnome-shell/extensions/asusius-quick@hamza-gouda/extension.js" ] || fail "extension missing"
grep -Fqx "Exec=\"$HOME/.local/bin/asusius-gui\"" \
    "$XDG_DATA_HOME/applications/io.github.hamzagouda.Asusius.desktop" || fail "Exec not rewritten"
grep -Fqx "Exec=\"$HOME/.local/bin/asusius-gui\" --page updates" \
    "$XDG_DATA_HOME/applications/io.github.hamzagouda.Asusius.desktop" || fail "Updates action lost its page"
if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$XDG_DATA_HOME/applications/io.github.hamzagouda.Asusius.desktop"
fi
grep -q "my own" "$XDG_STATE_HOME/asusius/backup/${HOME//\//_}_.local_bin_asusius" || fail "launcher not backed up"
"$HOME/.local/bin/asusius" --help >/dev/null || fail "installed CLI does not start"
ASUSIUS_FAKE_ROOT=$T/none "$HOME/.local/bin/asusius" --help >/dev/null || fail "CLI start with fake root"

if [ "$HAVE_KB" = 1 ]; then
    [ "$(gsettings get "$KB" custom-keybindings)" = "['$KBP/custom0/', '$KBP/asusius/']" ] \
        || fail "shortcut not appended exactly once: $(gsettings get "$KB" custom-keybindings)"
    K="$KB.custom-keybinding:$KBP/asusius/"
    [ "$(gsettings get "$K" binding)" = "'XF86Launch3'" ] || fail "wrong binding"
    [ "$(gsettings get "$K" name)" = "'Asusius'" ] || fail "wrong name"
    [ "$(gsettings get "$K" command)" = "'$HOME/.local/bin/asusius-gui'" ] || fail "wrong command"
    [ "$(gsettings get "$KB.custom-keybinding:$KBP/custom0/" binding)" = "'<Super>x'" ] || fail "own shortcut modified"
    grep -q custom0 "$XDG_STATE_HOME/asusius/backup/custom-keybindings.list" || fail "list not backed up"
fi

"$ROOT/install.sh" --no-extension --no-copilot-key --no-mic-key >/dev/null
"$ROOT/uninstall.sh" >/dev/null
if [ "$HAVE_KB" = 1 ]; then
    [ "$(gsettings get "$KB" custom-keybindings)" = "['$KBP/custom0/']" ] || fail "uninstall did not remove only our shortcut"
    [ "$(gsettings get "$KB.custom-keybinding:$KBP/custom0/" name)" = "'Mine'" ] || fail "own shortcut lost"
    "$ROOT/install.sh" --no-hotkey >/dev/null
    [ "$(gsettings get "$KB" custom-keybindings)" = "['$KBP/custom0/']" ] || fail "--no-hotkey still added a shortcut"
    gsettings set "$KB.custom-keybinding:$KBP/custom0/" binding 'XF86Launch3'
    "$ROOT/install.sh" --no-copilot-key --no-mic-key >"$T/conflict.txt"
    grep -q "already used" "$T/conflict.txt" || fail "conflicting shortcut not reported"
    [ "$(gsettings get "$KB" custom-keybindings)" = "['$KBP/custom0/']" ] || fail "conflict still added ours"
    "$ROOT/uninstall.sh" >/dev/null
fi
if [ "$HAVE_KB" = 1 ]; then
    # Launch1 takeover, Copilot key -> Claude, mic key -> play/pause (stubs in the temp HOME)
    mkdir -p "$T/stubbin" "$XDG_DATA_HOME/applications"
    printf '#!/bin/sh\nexit 0\n' >"$T/stubbin/playerctl"; chmod +x "$T/stubbin/playerctl"
    printf '[Desktop Entry]\nName=Claude\nExec=true\nType=Application\n' \
        >"$XDG_DATA_HOME/applications/com.anthropic.Claude.desktop"
    gsettings set "$KB" custom-keybindings "['$KBP/custom0/', '$KBP/asus-control/']"
    A="$KB.custom-keybinding:$KBP/asus-control/"
    gsettings set "$A" name 'ASUS Armoury Control Center'
    gsettings set "$A" command "$HOME/.local/bin/asus-control"
    gsettings set "$A" binding 'Launch1'
    gsettings set "$KB" mic-mute "['XF86AudioMicMute']"
    gsettings set "$KB" mic-mute-static "['XF86AudioMicMute']"
    gsettings set "$KB.custom-keybinding:$KBP/custom0/" binding '<Super>x'
    # Default install does NOT bind Copilot or mic keys even when playerctl/Claude exist
    PATH="$T/stubbin:$PATH" "$ROOT/install.sh" >/dev/null
    case "$(gsettings get "$KB" custom-keybindings)" in
        *asusius-claude* | *asusius-playpause*)
            fail "default install unexpectedly bound Copilot/mic keys" ;;
    esac
    [ "$(gsettings get "$KB" mic-mute)" = "['XF86AudioMicMute']" ] || fail "default install modified mic-mute"
    [ "$(gsettings get "$KB" mic-mute-static)" = "['XF86AudioMicMute']" ] || fail "default install modified mic-mute-static"
    "$ROOT/uninstall.sh" >/dev/null
    PATH="$T/stubbin:$PATH" "$ROOT/install.sh" --dry-run --with-copilot-key --with-mic-key >"$T/dry2.txt"
    grep -q "retargeting" "$T/dry2.txt" || fail "dry run did not mention the takeover"
    [ "$(gsettings get "$A" name)" = "'ASUS Armoury Control Center'" ] || fail "dry run changed the old shortcut"
    PATH="$T/stubbin:$PATH" "$ROOT/install.sh" --with-copilot-key --with-mic-key >/dev/null
    PATH="$T/stubbin:$PATH" "$ROOT/install.sh" --with-copilot-key --with-mic-key >/dev/null   # idempotent
    [ "$(gsettings get "$A" name)" = "'Asusius'" ] || fail "Launch1 shortcut not retargeted"
    [ "$(gsettings get "$A" command)" = "'$HOME/.local/bin/asusius-gui'" ] || fail "Launch1 command not retargeted"
    [ "$(gsettings get "$KB.custom-keybinding:$KBP/asusius-claude/" command)" = "'gtk-launch com.anthropic.Claude'" ] \
        || fail "Copilot shortcut missing"
    [ "$(gsettings get "$KB.custom-keybinding:$KBP/asusius-playpause/" command)" = "'playerctl play-pause'" ] \
        || fail "play/pause shortcut missing"
    [ "$(gsettings get "$KB" mic-mute)" = "@as []" ] || fail "mic-mute not emptied"
    [ "$(gsettings get "$KB" mic-mute-static)" = "@as []" ] || fail "mic-mute-static not emptied"
    n=$(gsettings get "$KB" custom-keybindings | grep -o "asusius-claude" | wc -l)
    [ "$n" = 1 ] || fail "Copilot shortcut added $n times"
    PATH="$T/stubbin:$PATH" "$ROOT/uninstall.sh" >/dev/null
    [ "$(gsettings get "$A" name)" = "'ASUS Armoury Control Center'" ] || fail "old shortcut name not restored"
    [ "$(gsettings get "$A" command)" = "'$HOME/.local/bin/asus-control'" ] || fail "old shortcut command not restored"
    [ "$(gsettings get "$KB" mic-mute-static)" = "['XF86AudioMicMute']" ] || fail "mic-mute-static not restored"
    [ "$(gsettings get "$KB" mic-mute)" = "['XF86AudioMicMute']" ] || fail "mic-mute not restored"
    case "$(gsettings get "$KB" custom-keybindings)" in *asusius*) fail "our shortcuts remain" ;; esac
    PATH="$T/stubbin:$PATH" "$ROOT/install.sh" --no-mic-key --no-copilot-key >/dev/null
    [ "$(gsettings get "$KB" mic-mute-static)" = "['XF86AudioMicMute']" ] || fail "--no-mic-key touched mic-mute"
    "$ROOT/uninstall.sh" >/dev/null
fi
if [ "$HAVE_KB" = 1 ] && command -v glib-compile-schemas >/dev/null 2>&1; then
    # Focus Keys (bordeaux-gnome): with it installed and enabled, the app keys go into its
    # `bindings` and our earlier app custom shortcuts are migrated away. A stub of its schema
    # stands in for the extension.
    FK=org.gnome.shell.extensions.focus-keys
    FKS=$XDG_DATA_HOME/gnome-shell/extensions/focus-keys@hamza-gouda/schemas
    fk() { GSETTINGS_SCHEMA_DIR=$FKS gsettings "$@"; }
    APP_DESKTOP=io.github.hamzagouda.Asusius.desktop
    A="$KB.custom-keybinding:$KBP/asus-control/"
    WANT="['<Control>F9=spotify.desktop', 'XF86Launch3=$APP_DESKTOP', 'XF86Launch1=$APP_DESKTOP', '<Shift><Super>XF86TouchpadOff=com.anthropic.Claude.desktop']"
    kblist() { gsettings get "$KB" custom-keybindings; }
    stub_ext() {
        mkdir -p "$FKS"
        cat >"$FKS/$FK.gschema.xml" <<'XML'
<schemalist><schema id="org.gnome.shell.extensions.focus-keys" path="/org/gnome/shell/extensions/focus-keys/">
<key name="bindings" type="as"><default>[]</default></key>
<key name="cycle-windows" type="b"><default>true</default></key></schema></schemalist>
XML
        glib-compile-schemas "$FKS"
    }
    old_setup() {
        gsettings set "$KB" custom-keybindings "['$KBP/custom0/', '$KBP/asus-control/']"
        gsettings set "$A" name 'ASUS Armoury Control Center'
        gsettings set "$A" command "$HOME/.local/bin/asus-control"
        gsettings set "$A" binding 'Launch1'
        gsettings set "$KB" mic-mute "['XF86AudioMicMute']"
    }
    old_setup
    # 1) an earlier install made custom shortcuts (no extension yet)
    PATH="$T/stubbin:$PATH" "$ROOT/install.sh" --with-copilot-key --with-mic-key >/dev/null
    [ "$(kblist)" = "['$KBP/custom0/', '$KBP/asus-control/', '$KBP/asusius/', '$KBP/asusius-claude/', '$KBP/asusius-playpause/']" ] \
        || fail "custom-shortcut install: $(kblist)"
    # 2) Focus Keys installed but not enabled: still custom shortcuts
    stub_ext
    out=$(PATH="$T/stubbin:$PATH" "$ROOT/install.sh" --with-copilot-key --with-mic-key)
    grep -q "installed but not enabled" <<<"$out" || fail "disabled Focus Keys not reported"
    case "$(kblist)" in *asusius/*) ;; *) fail "disabled Focus Keys still migrated" ;; esac
    # 3) enabled: migrate (dry run first)
    gsettings set org.gnome.shell enabled-extensions "['focus-keys@hamza-gouda']"
    fk set "$FK" bindings "['<Control>F9=spotify.desktop']"
    KFILE=$XDG_CONFIG_HOME/glib-2.0/settings/keyfile
    cp "$KFILE" "$T/kf.pre"
    PATH="$T/stubbin:$PATH" "$ROOT/install.sh" --dry-run --with-copilot-key --with-mic-key >"$T/fk-dry.txt"
    cmp -s "$KFILE" "$T/kf.pre" || fail "Focus Keys dry run changed settings"
    grep -q "Focus Keys takes that key" "$T/fk-dry.txt" || fail "dry run does not show the migration"
    grep -qF "+ gsettings set $FK bindings" "$T/fk-dry.txt" || fail "dry run does not show the bindings write"
    PATH="$T/stubbin:$PATH" "$ROOT/install.sh" --with-copilot-key --with-mic-key >/dev/null
    [ "$(fk get "$FK" bindings)" = "$WANT" ] || fail "Focus Keys bindings: $(fk get "$FK" bindings)"
    [ "$(kblist)" = "['$KBP/custom0/', '$KBP/asusius-playpause/']" ] || fail "migration left: $(kblist)"
    [ "$(gsettings get "$A" name)" = "''" ] || fail "taken-over Launch1 shortcut not reset"
    [ "$(gsettings get "$KB.custom-keybinding:$KBP/asusius/" command)" = "''" ] || fail "old Asusius shortcut not reset"
    grep -q "asus-control/	ASUS Armoury Control Center" "$XDG_STATE_HOME/asusius/backup/takeover.tsv" \
        || fail "takeover.tsv lost"
    [ "$(gsettings get "$KB.custom-keybinding:$KBP/asusius-playpause/" command)" = "'playerctl play-pause'" ] \
        || fail "mic key shortcut lost"
    cp "$KFILE" "$T/kf.1"
    PATH="$T/stubbin:$PATH" "$ROOT/install.sh" --with-copilot-key --with-mic-key >/dev/null
    cmp -s "$KFILE" "$T/kf.1" || fail "Focus Keys re-install not idempotent"
    # 4) uninstall: only our entries go, the old Armoury shortcut and mic-mute come back
    PATH="$T/stubbin:$PATH" "$ROOT/uninstall.sh" >/dev/null
    [ "$(fk get "$FK" bindings)" = "['<Control>F9=spotify.desktop']" ] || fail "uninstall bindings: $(fk get "$FK" bindings)"
    [ "$(kblist)" = "['$KBP/custom0/', '$KBP/asus-control/']" ] || fail "uninstall list: $(kblist)"
    [ "$(gsettings get "$A" name)" = "'ASUS Armoury Control Center'" ] || fail "old shortcut not restored"
    [ "$(gsettings get "$A" command)" = "'$HOME/.local/bin/asus-control'" ] || fail "old command not restored"
    [ "$(gsettings get "$KB" mic-mute)" = "['XF86AudioMicMute']" ] || fail "mic-mute not restored"
    # 5) fresh install straight into Focus Keys; nothing of ours left -> key reset
    fk reset "$FK" bindings
    old_setup
    PATH="$T/stubbin:$PATH" "$ROOT/install.sh" --with-copilot-key --with-mic-key >/dev/null
    [ "$(kblist)" = "['$KBP/custom0/', '$KBP/asusius-playpause/']" ] || fail "fresh Focus Keys install list: $(kblist)"
    case "$(fk get "$FK" bindings)" in *XF86Launch1=*) ;; *) fail "fresh install lacks Launch1" ;; esac
    PATH="$T/stubbin:$PATH" "$ROOT/uninstall.sh" >/dev/null
    [ "$(fk get "$FK" bindings)" = "@as []" ] || fail "bindings value not reset"
    ! grep -q '^bindings=' "$XDG_CONFIG_HOME/glib-2.0/settings/keyfile" \
        || fail "bindings user key still present in keyfile"
    [ "$(kblist)" = "['$KBP/custom0/', '$KBP/asus-control/']" ] || fail "fresh uninstall list: $(kblist)"
    # 6) a foreign shortcut on Launch1 keeps it; --no-focus-keys keeps custom shortcuts
    gsettings set "$A" name 'My launcher'
    gsettings set "$A" command 'true'
    out=$(PATH="$T/stubbin:$PATH" "$ROOT/install.sh" --with-copilot-key --with-mic-key)
    grep -q 'not adding XF86Launch1=.*"My launcher" uses that key' <<<"$out" || fail "Launch1 conflict not reported"
    case "$(fk get "$FK" bindings)" in *XF86Launch1=*) fail "conflicting Launch1 bound" ;; esac
    [ "$(gsettings get "$A" name)" = "'My launcher'" ] || fail "foreign Launch1 shortcut touched"
    PATH="$T/stubbin:$PATH" "$ROOT/uninstall.sh" >/dev/null
    PATH="$T/stubbin:$PATH" "$ROOT/install.sh" --no-focus-keys --with-copilot-key --with-mic-key >/dev/null
    case "$(kblist)" in *asusius/*) ;; *) fail "--no-focus-keys ignored" ;; esac
    [ "$(fk get "$FK" bindings)" = "@as []" ] || fail "--no-focus-keys wrote bindings"
    # 7) the extension removed before our uninstall: no error
    rm -rf "$XDG_DATA_HOME/gnome-shell/extensions/focus-keys@hamza-gouda"
    PATH="$T/stubbin:$PATH" "$ROOT/uninstall.sh" >/dev/null
    gsettings reset org.gnome.shell enabled-extensions
fi
[ ! -e "$XDG_DATA_HOME/asusius" ] || fail "app dir remains"
[ ! -e "$XDG_DATA_HOME/gnome-shell/extensions/asusius-quick@hamza-gouda" ] || fail "extension remains"
[ ! -e "$HOME/.config/systemd/user/asusiusd.service" ] || fail "daemon unit remains"
[ ! -e "$HOME/.local/bin/asusiusd" ] || fail "daemon launcher remains"
grep -q "my own" "$HOME/.local/bin/asusius" || fail "original launcher not restored"
[ ! -e "$HOME/.local/bin/asusius-gui" ] || fail "gui launcher remains"
echo "install tests passed"

# Preserve pre-existing files/directories even after repeated installs. No real
# manager is contacted; a custom XDG config directory is deliberately used.
export XDG_CONFIG_HOME=$T/custom-config
unit=$XDG_CONFIG_HOME/systemd/user/asusiusd.service
ext=$XDG_DATA_HOME/gnome-shell/extensions/asusius-quick@hamza-gouda
mkdir -p "$(dirname "$unit")" "$ext" "$XDG_DATA_HOME/asusius"
printf 'original unit\n' >"$unit"
printf 'original extension\n' >"$ext/original.txt"
printf 'original package\n' >"$XDG_DATA_HOME/asusius/original.txt"
"$ROOT/uninstall.sh" >/dev/null
[ "$(cat "$unit")" = 'original unit' ] || fail "no-state uninstall removed foreign service"
[ -f "$ext/original.txt" ] || fail "no-state uninstall removed foreign extension"
"$ROOT/install.sh" --no-hotkey >/dev/null
"$ROOT/install.sh" --no-hotkey >/dev/null
"$ROOT/uninstall.sh" >/dev/null
[ "$(cat "$unit")" = 'original unit' ] || fail "original daemon unit not restored"
[ "$(cat "$ext/original.txt")" = 'original extension' ] || fail "original extension not restored"
[ -f "$XDG_DATA_HOME/asusius/original.txt" ] || fail "original package not restored"
# Manager interactions are recorded by a stub, with no connection to live systemd.
mkdir -p "$T/manager-bin"
cat >"$T/manager-bin/systemctl" <<'STUB'
#!/bin/sh
printf '%s\n' "$*" >>"$ASUSIUS_TEST_MANAGER_LOG"
case "$*" in
    *is-enabled*) printf 'disabled\n'; exit 1 ;;
    *is-active*) printf 'active\n' ;;
esac
STUB
chmod +x "$T/manager-bin/systemctl"
export ASUSIUS_TEST_MANAGER_LOG=$T/manager.log
ASUSIUS_NO_SYSTEMD='' PATH="$T/manager-bin:$PATH" "$ROOT/install.sh" --no-hotkey >/dev/null
grep -qx -- '--user restart asusiusd.service' "$ASUSIUS_TEST_MANAGER_LOG" || fail "running daemon not restarted on upgrade"
ASUSIUS_NO_SYSTEMD='' PATH="$T/manager-bin:$PATH" "$ROOT/uninstall.sh" >/dev/null
grep -qx -- '--user start asusiusd.service' "$ASUSIUS_TEST_MANAGER_LOG" || fail "previous active state not restored"
[ "$(cat "$unit")" = 'original unit' ] || fail "service restore with manager lost original"

# Container / unreachable user systemd must not fail install or uninstall.
mkdir -p "$T/dead-systemd-bin"
cat >"$T/dead-systemd-bin/systemctl" <<'STUB'
#!/bin/sh
exit 1
STUB
chmod +x "$T/dead-systemd-bin/systemctl"
ASUSIUS_NO_SYSTEMD='' PATH="$T/dead-systemd-bin:$PATH" "$ROOT/install.sh" --no-hotkey --no-extension >"$T/container.txt"
grep -q "systemd user manager not available" "$T/container.txt" || fail "unreachable systemd note missing"
ASUSIUS_NO_SYSTEMD='' PATH="$T/dead-systemd-bin:$PATH" "$ROOT/uninstall.sh" >/dev/null
[ "$(cat "$unit")" = 'original unit' ] || fail "service restore with dead systemd lost original"

# Custom ASUSIUS_BIN_DIR updates asusiusd.service PATH and warns when absent from PATH;
# non-GNOME desktops skip extension & gsettings mutation.
custom_bin=$T/custom-bin
kb_before=""
if [ "$HAVE_KB" = 1 ]; then
    gsettings set "$KB" custom-keybindings "['$KBP/custom0/']"
    kb_before=$(gsettings get "$KB" custom-keybindings)
fi
out=$(ASUSIUS_BIN_DIR="$custom_bin" XDG_CURRENT_DESKTOP=KDE "$ROOT/install.sh")
grep -q "not in your PATH" <<<"$out" || fail "missing PATH warning"
grep -Fq "Environment=PATH=$custom_bin:/usr/local/bin:/usr/bin:/bin" "$unit" || fail "custom BIN_DIR missing from service unit"
[ ! -e "$ext/extension.js" ] || fail "non-GNOME desktop installed GNOME extension"
[ -f "$ext/original.txt" ] || fail "non-GNOME desktop removed existing extension dir"
if [ "$HAVE_KB" = 1 ]; then
    [ "$(gsettings get "$KB" custom-keybindings)" = "$kb_before" ] \
        || fail "non-GNOME desktop mutated gsettings"
fi
ASUSIUS_BIN_DIR="$custom_bin" XDG_CURRENT_DESKTOP=KDE "$ROOT/uninstall.sh" >/dev/null

# Fixture copy with symbolic icon verifies symbolic icon round-trip.
src_copy=$T/src-copy
mkdir -p "$src_copy/data/icons/hicolor/scalable/apps"
cp -a "$ROOT/install.sh" "$ROOT/uninstall.sh" "$ROOT/Cargo.toml" "$ROOT/data" "$ROOT/extension" \
    "$ROOT/packaging" "$src_copy/"
cp "$src_copy/data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius.svg" \
    "$src_copy/data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg"
"$src_copy/install.sh" --no-hotkey >/dev/null
[ -f "$XDG_DATA_HOME/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg" ] \
    || fail "symbolic icon not installed from fixture"
"$src_copy/uninstall.sh" >/dev/null
[ ! -e "$XDG_DATA_HOME/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg" ] \
    || fail "symbolic icon not removed on uninstall"

# Missing cargo / GTK 4 / Libadwaita dependency check fails upfront with distro hints.
mkdir -p "$T/bad-dep-bin" "$T/empty-bin"
for stub in cargo pkg-config ldconfig; do
    printf '#!/bin/sh\nexit 1\n' >"$T/bad-dep-bin/$stub"
    chmod +x "$T/bad-dep-bin/$stub"
done
if ASUSIUS_SKIP_DEP_CHECK='' ASUSIUS_SKIP_RUST_BUILD='' ASUSIUS_BIN_SRC="$T/empty-bin" \
    PATH="$T/bad-dep-bin:$PATH" "$ROOT/install.sh" >"$T/dep.out" 2>"$T/dep.err"; then
    fail "missing dependency check did not fail"
fi
grep -q "sudo apt install" "$T/dep.err" || fail "apt install hint missing"
grep -q "sudo dnf install" "$T/dep.err" || fail "dnf install hint missing"
grep -q "sudo pacman -S" "$T/dep.err" || fail "pacman install hint missing"
grep -q "sudo zypper install" "$T/dep.err" || fail "zypper install hint missing"
echo "asset and service restoration tests passed"

# Launcher code must quote literal installation paths, including shell syntax.
export HOME="$T/home with 'quotes' and \$literal"
export XDG_DATA_HOME=$HOME/.local/share XDG_STATE_HOME=$HOME/.local/state XDG_CONFIG_HOME=$HOME/.config
"$ROOT/install.sh" --no-hotkey --no-daemon >/dev/null
"$HOME/.local/bin/asusius" --help >/dev/null || fail "literal-path CLI launcher failed"
"$HOME/.local/bin/asusius-mcp" --print-config >/dev/null || fail "literal-path MCP launcher failed"
"$ROOT/uninstall.sh" >/dev/null
echo "literal installation path test passed"

# Desktop token filtering (Budgie:GNOME excluded, ubuntu:GNOME included) & gnome-extensions disable on uninstall.
XDG_CURRENT_DESKTOP="Budgie:GNOME" "$ROOT/install.sh" --no-hotkey --no-daemon >/dev/null
[ ! -e "$XDG_DATA_HOME/gnome-shell/extensions/asusius-quick@hamza-gouda/extension.js" ] \
    || fail "Budgie:GNOME incorrectly installed GNOME extension"
mkdir -p "$T/ext-bin"
cat >"$T/ext-bin/gnome-extensions" <<'STUB'
#!/bin/sh
printf '%s\n' "$*" >>"$ASUSIUS_TEST_EXT_LOG"
STUB
chmod +x "$T/ext-bin/gnome-extensions"
export ASUSIUS_TEST_EXT_LOG=$T/ext.log
XDG_CURRENT_DESKTOP="ubuntu:GNOME" "$ROOT/install.sh" --no-hotkey --no-daemon >/dev/null
[ -f "$XDG_DATA_HOME/gnome-shell/extensions/asusius-quick@hamza-gouda/extension.js" ] \
    || fail "ubuntu:GNOME did not install GNOME extension"
env -u GSETTINGS_BACKEND DBUS_SESSION_BUS_ADDRESS="unix:path=$T/run/stub-bus" PATH="$T/ext-bin:$PATH" "$ROOT/uninstall.sh" >/dev/null
grep -qx -- 'disable asusius-quick@hamza-gouda' "$ASUSIUS_TEST_EXT_LOG" \
    || fail "uninstall did not disable managed GNOME extension"
echo "desktop token and extension disable tests passed"

# Headless / keyfile-backend uninstall must clean up extension-enabled.state without touching gnome-extensions.
XDG_CURRENT_DESKTOP="ubuntu:GNOME" "$ROOT/install.sh" --no-hotkey --no-daemon >/dev/null
printf 'enabled\n' >"$XDG_STATE_HOME/asusius/backup/extension-enabled.state"
"$ROOT/uninstall.sh" >/dev/null
[ ! -e "$XDG_STATE_HOME/asusius/backup/extension-enabled.state" ] \
    || fail "headless uninstall left stale extension-enabled.state"

XDG_CURRENT_DESKTOP="ubuntu:GNOME" "$ROOT/install.sh" --no-hotkey --no-daemon >/dev/null
printf 'disabled\n' >"$XDG_STATE_HOME/asusius/backup/extension-enabled.state"
DBUS_SESSION_BUS_ADDRESS="unix:path=$T/run/stub-bus" GSETTINGS_BACKEND=keyfile "$ROOT/uninstall.sh" >/dev/null
[ ! -e "$XDG_STATE_HOME/asusius/backup/extension-enabled.state" ] \
    || fail "keyfile-backend uninstall left stale extension-enabled.state"

# B6: failed upgrade (missing binaries or missing helper) must leave previous binaries runnable.
export HOME=$T/b6-home XDG_DATA_HOME=$T/b6-home/.local/share XDG_STATE_HOME=$T/b6-home/.local/state XDG_CONFIG_HOME=$T/b6-home/.config
mkdir -p "$HOME/.local/bin" "$T/b6-good" "$T/b6-partial"
for b in asusius asusius-gui asusiusd asusius-helper; do
    printf '#!/bin/sh\nif [ "${1:-}" = "--version" ]; then echo "%s %s"; elif [ "${1:-}" = "--help" ]; then echo "%s stub help"; else echo "%s %s"; fi\nexit 0\n' "$b" "$REPO_VER" "$b" "$b" "$REPO_VER" >"$T/b6-good/$b"
    chmod +x "$T/b6-good/$b"
done
for b in asusius asusius-gui asusiusd; do
    printf '#!/bin/sh\necho "%s 2.0.0"\nexit 0\n' "$b" >"$T/b6-partial/$b"
    chmod +x "$T/b6-partial/$b"
done
ASUSIUS_BIN_SRC="$T/b6-good" "$ROOT/install.sh" --no-hotkey --no-extension --no-daemon >/dev/null
if ASUSIUS_BIN_SRC="$T/nonexistent-bin" ASUSIUS_SKIP_RUST_BUILD=1 \
    "$ROOT/install.sh" --no-hotkey --no-extension --no-daemon >/dev/null 2>&1; then
    fail "upgrade with missing prebuilt directory unexpectedly succeeded"
fi
if ASUSIUS_BIN_SRC="$T/b6-partial" ASUSIUS_SKIP_RUST_BUILD=1 \
    "$ROOT/install.sh" --no-hotkey --no-extension --no-daemon >/dev/null 2>&1; then
    fail "upgrade with missing helper unexpectedly succeeded"
fi
mkdir -p "$T/b6-stale-helper"
for b in asusius asusius-gui asusiusd; do
    cp -f "$T/b6-good/$b" "$T/b6-stale-helper/$b"
done
printf '#!/bin/sh\nif [ "${1:-}" = "--version" ]; then echo "asusius-helper 0.0.1"; fi\nexit 0\n' >"$T/b6-stale-helper/asusius-helper"
chmod +x "$T/b6-stale-helper/asusius-helper"
if ASUSIUS_BIN_SRC="$T/b6-stale-helper" ASUSIUS_SKIP_RUST_BUILD=1 \
    "$ROOT/install.sh" --prebuilt --no-hotkey --no-extension --no-daemon >/dev/null 2>&1; then
    fail "prebuilt install with mismatched helper version unexpectedly succeeded"
fi
for b in asusius asusius-gui asusiusd; do
    "$HOME/.local/bin/$b" >/dev/null || fail "previous $b launcher broke after failed upgrade"
done
[ -x "$XDG_DATA_HOME/asusius/bin/asusius-helper" ] || fail "previous helper missing after failed upgrade"
for leftover in "$XDG_DATA_HOME"/asusius.staging.* "$XDG_DATA_HOME"/asusius.prev.*; do
    [ ! -e "$leftover" ] || fail "leftover staging/prev dir: $leftover"
done
echo "B6 atomic staged upgrade tests passed"

# B7: uninstall must never overwrite a user-replaced launcher or desktop file with an old backup.
export HOME=$T/b7-home XDG_DATA_HOME=$T/b7-home/.local/share XDG_STATE_HOME=$T/b7-home/.local/state XDG_CONFIG_HOME=$T/b7-home/.config
mkdir -p "$HOME/.local/bin" "$XDG_DATA_HOME/applications"
b7_launcher=$HOME/.local/bin/asusius
b7_desktop=$XDG_DATA_HOME/applications/io.github.hamzagouda.Asusius.desktop
printf '#!/bin/sh\necho original-launcher\n' >"$b7_launcher"
chmod +x "$b7_launcher"
printf '[Desktop Entry]\nName=OriginalDesktop\nExec=true\n' >"$b7_desktop"
ASUSIUS_BIN_SRC="$T/b6-good" "$ROOT/install.sh" --no-hotkey --no-extension --no-daemon >/dev/null
printf '#!/bin/sh\necho user-replacement-launcher\n' >"$b7_launcher"
chmod +x "$b7_launcher"
printf '[Desktop Entry]\nName=UserReplacementDesktop\nExec=true\n' >"$b7_desktop"
b7_out=$("$ROOT/uninstall.sh")
grep -Fq "keeping $b7_launcher (not ours)" <<<"$b7_out" || fail "B7 did not report keeping user launcher"
grep -Fq "keeping $b7_desktop (not ours)" <<<"$b7_out" || fail "B7 did not report keeping user desktop"
grep -Fq "original backup kept at" <<<"$b7_out" || fail "B7 did not report kept backup location"
grep -Fq "user-replacement-launcher" "$b7_launcher" || fail "B7 overwrote replacement launcher"
grep -Fq "UserReplacementDesktop" "$b7_desktop" || fail "B7 overwrote replacement desktop"
[ -f "$XDG_STATE_HOME/asusius/backup/${HOME//\//_}_.local_bin_asusius" ] || fail "B7 deleted launcher backup"
[ -f "$XDG_STATE_HOME/asusius/backup/${XDG_DATA_HOME//\//_}_applications_io.github.hamzagouda.Asusius.desktop" ] || fail "B7 deleted desktop backup"

# Absent destination after install -> uninstall restores original backup cleanly.
rm -f "$b7_launcher" "$b7_desktop"
"$ROOT/uninstall.sh" >/dev/null
grep -Fq "original-launcher" "$b7_launcher" || fail "B7 did not restore launcher when absent"
grep -Fq "OriginalDesktop" "$b7_desktop" || fail "B7 did not restore desktop when absent"
echo "B7 safe uninstall ownership tests passed"

# E2: prebuilt verification rejects QA binaries & stale versions, --offline refuses online retry,
# and GNOME shortcut/mic-mute ownership stays strictly scoped.
export HOME=$T/e2-home XDG_DATA_HOME=$T/e2-home/.local/share XDG_STATE_HOME=$T/e2-home/.local/state XDG_CONFIG_HOME=$T/e2-home/.config
mkdir -p "$HOME/.local/bin" "$T/e2-qa" "$T/e2-stale" "$T/e2-cargo"

cp -a "$T/b6-good/." "$T/e2-qa/"
printf '#!/bin/sh\nif [ "${1:-}" = "--help" ]; then echo "--qa-audit"; fi\nexit 0\n' >"$T/e2-qa/asusius-gui"
chmod +x "$T/e2-qa/asusius-gui"
if ASUSIUS_SKIP_RUST_BUILD='' ASUSIUS_BIN_SRC="$T/e2-qa" "$ROOT/install.sh" --prebuilt --no-hotkey --no-extension --no-daemon >/dev/null 2>&1; then
    fail "E2 --prebuilt accepted a QA-instrumented binary"
fi

cp -a "$T/b6-good/." "$T/e2-stale/"
printf '#!/bin/sh\nif [ "${1:-}" = "--version" ]; then echo "asusius 0.0.1"; fi\nexit 0\n' >"$T/e2-stale/asusius"
chmod +x "$T/e2-stale/asusius"
if ASUSIUS_SKIP_RUST_BUILD='' ASUSIUS_BIN_SRC="$T/e2-stale" "$ROOT/install.sh" --prebuilt --no-hotkey --no-extension --no-daemon >/dev/null 2>&1; then
    fail "E2 --prebuilt accepted a stale-version binary"
fi

printf '#!/bin/sh\necho "$*" >>"%s"\nexit 1\n' "$T/e2-cargo.log" >"$T/e2-cargo/cargo"
chmod +x "$T/e2-cargo/cargo"
if PATH="$T/e2-cargo:$PATH" ASUSIUS_SKIP_RUST_BUILD='' "$ROOT/install.sh" --offline --no-hotkey --no-extension --no-daemon >/dev/null 2>&1; then
    fail "E2 --offline unexpectedly succeeded when cargo failed"
fi
[ "$(wc -l <"$T/e2-cargo.log")" -eq 1 ] || fail "E2 --offline retried online after offline failure"
grep -Fq -- '--offline' "$T/e2-cargo.log" || fail "E2 --offline did not pass --offline to cargo"

if [ "$HAVE_KB" = 1 ]; then
    export GSETTINGS_BACKEND=keyfile
    mkdir -p "$T/e2-stub"
    printf '#!/bin/sh\nexit 0\n' >"$T/e2-stub/playerctl"
    chmod +x "$T/e2-stub/playerctl"
    gsettings reset "$KB" mic-mute 2>/dev/null || gsettings set "$KB" mic-mute "['XF86AudioMicMute']"
    gsettings set "$KB" mic-mute "['XF86AudioMicMute']"
    gsettings set "$KB" custom-keybindings "['$KBP/custom0/', '$KBP/asusius-personal/']"
    gsettings set "$KB.custom-keybinding:$KBP/custom0/" name 'MicMine'
    gsettings set "$KB.custom-keybinding:$KBP/custom0/" command 'true'
    gsettings set "$KB.custom-keybinding:$KBP/custom0/" binding 'XF86AudioMicMute'
    gsettings set "$KB.custom-keybinding:$KBP/asusius-personal/" name 'UserAsusiusPrefixed'
    gsettings set "$KB.custom-keybinding:$KBP/asusius-personal/" command 'true'
    gsettings set "$KB.custom-keybinding:$KBP/asusius-personal/" binding '<Super>y'

    PATH="$T/e2-stub:$PATH" XDG_CURRENT_DESKTOP="GNOME" ASUSIUS_BIN_SRC="$T/b6-good" \
        "$ROOT/install.sh" --prebuilt --with-mic-key --no-extension --no-daemon >/dev/null
    [ "$(gsettings get "$KB" mic-mute)" = "['XF86AudioMicMute']" ] \
        || fail "E2 mic-key conflict still cleared GNOME mic-mute"

    PATH="$T/e2-stub:$PATH" XDG_CURRENT_DESKTOP="GNOME" "$ROOT/uninstall.sh" >/dev/null
    [ "$(gsettings get "$KB" custom-keybindings)" = "['$KBP/custom0/', '$KBP/asusius-personal/']" ] \
        || fail "E2 uninstall removed foreign $KBP/asusius-personal/: $(gsettings get "$KB" custom-keybindings)"
    [ "$(gsettings get "$KB.custom-keybinding:$KBP/asusius-personal/" name)" = "'UserAsusiusPrefixed'" ] \
        || fail "E2 uninstall reset foreign $KBP/asusius-personal/ keys"
fi
echo "E2 installer verification and scoped GNOME ownership tests passed"

# Regression guard: uninstall without an active DBUS_SESSION_BUS_ADDRESS must
# never invoke gnome-extensions (which would otherwise fall back to
# $XDG_RUNTIME_DIR/bus and disable the live desktop extension).
[ ! -s "$ASUSIUS_GUARD_EXT_LOG" ] \
    || fail "unexpected gnome-extensions call without session bus: $(cat "$ASUSIUS_GUARD_EXT_LOG")"
