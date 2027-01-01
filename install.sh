#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
#
# User-level installer for asusius (pure-Rust binaries + GNOME Shell extension).
# Nothing is downloaded and no root is needed: release binaries are copied into
# ~/.local/share/asusius/bin and launched from ~/.local/bin. Root-only pieces
# (polkit helper) are only PRINTED (--system), never executed. Safe to run repeatedly.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
DATA_HOME=${XDG_DATA_HOME:-$HOME/.local/share}
STATE_HOME=${XDG_STATE_HOME:-$HOME/.local/state}
BIN_DIR=${ASUSIUS_BIN_DIR:-$HOME/.local/bin}
APP_DIR=$DATA_HOME/asusius
BACKUP_DIR=$STATE_HOME/asusius/backup
APP_ID=io.github.hamzagouda.Asusius
EXT_UUID=asusius-quick@hamza-gouda
EXT_DIR=$DATA_HOME/gnome-shell/extensions/$EXT_UUID
CONFIG_HOME=${XDG_CONFIG_HOME:-$HOME/.config}
DAEMON_UNIT=$CONFIG_HOME/systemd/user/asusiusd.service
MARK="managed by asusius install.sh"

# GNOME custom keybinding for the dedicated Armoury Crate key (asus-nb-wmi code 0x38 ->
# KEY_PROG3 (202) -> XKB keycode 210 -> XF86Launch3). See docs/INSTALL.md.
KB_SCHEMA=org.gnome.settings-daemon.plugins.media-keys
KB_ITEM=$KB_SCHEMA.custom-keybinding
KB_BASE=/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings
HOTKEY=${ASUSIUS_HOTKEY:-XF86Launch3}
# Copilot key (Shift+Super+F23; XKB calls F23 XF86TouchpadOff) opens Claude, the mic key toggles music.
COPILOT_KEY=${ASUSIUS_COPILOT_KEY:-<Shift><Super>XF86TouchpadOff}
MIC_KEY=${ASUSIUS_MIC_KEY:-XF86AudioMicMute}
# The Focus Keys GNOME Shell extension (from bordeaux-gnome) raises an app's open window from
# a shortcut; a custom shortcut running a launcher only gets an "is ready" notification on
# Wayland. When it is installed and enabled, the app keys are written into its `bindings`.
FOCUS_UUID=focus-keys@hamza-gouda
FOCUS_SCHEMA=org.gnome.shell.extensions.focus-keys
FOCUS_SCHEMAS=$DATA_HOME/gnome-shell/extensions/$FOCUS_UUID/schemas
CLAUDE_ID=com.anthropic.Claude

BIN_SRC=${ASUSIUS_BIN_SRC:-$ROOT/target/release}

DRY=0 UNINSTALL=0 SYSTEM=0 WITH_EXT=1 WITH_HOTKEY=1 WITH_COPILOT=0 WITH_MIC=0 WITH_FOCUS=1 \
WITH_DAEMON=1 EXT_ENABLED=0 PREBUILT=0 OFFLINE=0

usage() {
    cat <<USAGE
Usage: ./install.sh [--dry-run] [--uninstall] [--system] [--prebuilt] [--offline]
                  [--no-extension] [--no-hotkey] [--hotkey=KEYSYM]
                  [--with-copilot-key] [--copilot-key=ACCEL]
                  [--with-mic-key] [--mic-key=KEYSYM]
                  [--no-focus-keys] [--no-daemon]

  (default)       build locked release binaries and install under ~/.local (no root)
  --dry-run       show what would happen, change nothing
  --uninstall     remove what this script installed (backups are restored)
  --system        also print the exact sudo commands for the polkit helper and policy
                  (they are NOT executed; run them yourself if you want root-only
                  writes through pkexec)
  --prebuilt      install prebuilt binaries from ASUSIUS_BIN_SRC (or target/release)
                  after verifying version and non-QA build flags instead of running cargo
  --offline       pass --offline strictly to cargo build (no network fallback)
  --no-extension  skip the GNOME Shell Quick Settings extension
  --no-hotkey     do not add the GNOME shortcut that opens Asusius from the
                  Armoury Crate key (a custom keybinding named "Asusius", appended to
                  your existing custom shortcuts, removed again by --uninstall)
  --hotkey=KEYSYM use another key than XF86Launch3 for that shortcut. An existing custom
                  shortcut on XF86Launch1 that runs the retired asus-control app is
                  retargeted to Asusius (old values saved, restored by --uninstall)
  --with-copilot-key  opt in to binding the Copilot key to the Claude desktop app
  --no-copilot-key    do not bind the Copilot key (default)
  --copilot-key=ACCEL  other key for that (default <Shift><Super>XF86TouchpadOff)
  --with-mic-key      opt in to binding the mic key to play/pause (silences GNOME mic-mute)
  --no-mic-key        do not bind the mic key (default; leaves GNOME mic-mute untouched)
  --mic-key=KEYSYM  other key for play/pause (default XF86AudioMicMute)
  --no-focus-keys use GNOME custom shortcuts for the app keys even when the Focus Keys
                  extension (bordeaux-gnome) is installed. With it, the Armoury keys
                  (XF86Launch3 and XF86Launch1) and the optional Copilot key go into its
                  shortcut list instead, so a second press brings the open window to the
                  front; our earlier custom shortcuts for them are removed
  --no-daemon     do not install or start asusiusd (the per-user automation and
                  keyboard-effects service). Without it, software keyboard effects and
                  rules run only while you start the daemon yourself, and they do not
                  come back after a restart
USAGE
}

for arg in "$@"; do
    case $arg in
        --dry-run) DRY=1 ;;
        --uninstall) UNINSTALL=1 ;;
        --system) SYSTEM=1 ;;
        --no-extension) WITH_EXT=0 ;;
        --no-hotkey) WITH_HOTKEY=0 ;;
        --hotkey=*) HOTKEY=${arg#--hotkey=} ;;
        --with-copilot-key) WITH_COPILOT=1 ;;
        --no-copilot-key) WITH_COPILOT=0 ;;
        --copilot-key=*) COPILOT_KEY=${arg#--copilot-key=} ;;
        --with-mic-key) WITH_MIC=1 ;;
        --no-mic-key) WITH_MIC=0 ;;
        --mic-key=*) MIC_KEY=${arg#--mic-key=} ;;
        --no-focus-keys) WITH_FOCUS=0 ;;
        --no-daemon) WITH_DAEMON=0 ;;
        --prebuilt) PREBUILT=1 ;;
        --offline) OFFLINE=1 ;;
        -h | --help) usage; exit 0 ;;
        *) echo "unknown option: $arg" >&2; usage >&2; exit 2 ;;
    esac
done

for _v in "$HOTKEY" "$COPILOT_KEY" "$MIC_KEY"; do
    case $_v in
        *[!A-Za-z0-9_\<\>+-]* | "") echo "invalid key value: $_v" >&2; exit 2 ;;
    esac
done

say() { printf '%s\n' "$*"; }
# run a command, or only show it under --dry-run
act() {
    if [ "$DRY" = 1 ]; then say "+ $*"; else "$@"; fi
}
is_ours() { [ -f "$1" ] && grep -Fq "$MARK" "$1" 2>/dev/null; }

# Keep the first copy of a file that is not ours before replacing it.
backup() {
    local f=$1 name
    [ -e "$f" ] || return 0
    is_ours "$f" && return 0
    name=$(printf '%s' "$f" | tr '/' '_')
    if [ -e "$BACKUP_DIR/$name" ]; then return 0; fi
    say "backing up $f -> $BACKUP_DIR/$name"
    act mkdir -p "$BACKUP_DIR"
    act cp -p "$f" "$BACKUP_DIR/$name"
}

restore() {
    local f=$1 name
    name=$(printf '%s' "$f" | tr '/' '_')
    if [ -e "$BACKUP_DIR/$name" ]; then
        if [ -e "$f" ] || [ -L "$f" ]; then
            say "skipping restore of $f (path occupied by unmanaged file); backup kept at $BACKUP_DIR/$name"
            return 0
        fi
        say "restoring $f"
        act cp -p "$BACKUP_DIR/$name" "$f"
        act rm -f "$BACKUP_DIR/$name"
    fi
}

# Snapshot each replaced asset once, including an absent destination. Reinstalling
# must not overwrite the original; uninstall without a record must leave it alone.
snapshot_asset() {
    local path=$2 slot=$BACKUP_DIR/assets/$1
    [ ! -e "$slot/managed" ] || return 0
    say "saving original $path"
    [ "$DRY" = 0 ] || return 0
    mkdir -p "$slot"
    chmod 0700 "$BACKUP_DIR" "$BACKUP_DIR/assets" "$slot"
    if [ -e "$path" ] || [ -L "$path" ]; then cp -a "$path" "$slot/original"; fi
    touch "$slot/managed"
}

restore_asset() {
    local path=$2 slot=$BACKUP_DIR/assets/$1
    [ -e "$slot/managed" ] || return 0
    say "restoring original $path"
    [ "$DRY" = 0 ] || return 0
    rm -rf -- "$path"
    if [ -e "$slot/original" ] || [ -L "$slot/original" ]; then
        mkdir -p "$(dirname "$path")"
        cp -a "$slot/original" "$path"
    fi
    rm -rf -- "$slot"
}

write_launcher() {
    local path=$1 body=$2
    backup "$path"
    say "launcher $path"
    if [ "$DRY" = 1 ]; then return 0; fi
    mkdir -p "$(dirname "$path")"
    printf '#!/bin/sh\n# %s\n%s\n' "$MARK" "$body" >"$path"
    chmod 0755 "$path"
}

desktop_quote_exec() {
    local s=$1 out="" i ch
    for ((i = 0; i < ${#s}; i++)); do
        ch=${s:i:1}
        case $ch in
            \\) out+='\\\\' ;;
            \") out+='\\\\"' ;;
            \`) out+='\\\\`' ;;
            \$) out+='\\\\$' ;;
            %) out+='%%' ;;
            *) out+="$ch" ;;
        esac
    done
    printf '"%s"' "$out"
}

write_desktop() {
    local src=$ROOT/data/Asusius.desktop dst=$DATA_HOME/applications/$APP_ID.desktop quoted line
    backup "$dst"
    say "desktop entry $dst"
    [ "$DRY" = 0 ] || return 0
    mkdir -p "$(dirname "$dst")"
    quoted=$(desktop_quote_exec "$BIN_DIR/asusius-gui")
    {
        printf '# %s\n' "$MARK"
        while IFS= read -r line || [ -n "$line" ]; do
            case $line in
                Exec=asusius-gui*)
                    printf 'Exec=%s%s\n' "$quoted" "${line#Exec=asusius-gui}" ;;
                *)
                    printf '%s\n' "$line" ;;
            esac
        done <"$src"
    } >"$dst"
}

refresh_caches() {
    if command -v gtk-update-icon-cache >/dev/null 2>&1 && [ "$DRY" = 0 ]; then
        gtk-update-icon-cache -q -t "$DATA_HOME/icons/hicolor" 2>/dev/null || true
    fi
    if command -v update-desktop-database >/dev/null 2>&1 && [ "$DRY" = 0 ]; then
        update-desktop-database -q "$DATA_HOME/applications" 2>/dev/null || true
    fi
}

is_gnome_desktop() {
    local d=${XDG_CURRENT_DESKTOP:-} tok
    [ -z "$d" ] && return 0
    local IFS=:
    for tok in ${d,,}; do
        [ "$tok" = budgie ] && return 1
    done
    for tok in ${d,,}; do
        case $tok in
            gnome | gnome-*) return 0 ;;
        esac
    done
    return 1
}

systemd_user_available() {
    [ -z "${ASUSIUS_NO_SYSTEMD:-}" ] || return 1
    command -v systemctl >/dev/null 2>&1 || return 1
    systemctl --user show-environment >/dev/null 2>&1
}

print_distro_install_hints() {
    cat >&2 <<'HINTS'
Install required system packages first:
  Ubuntu / Debian: sudo apt install cargo rustc pkg-config libgtk-4-dev libadwaita-1-dev libpango1.0-dev libcairo2-dev libglib2.0-bin
  Fedora:          sudo dnf install cargo rust pkgconf-pkg-config gtk4-devel libadwaita-devel pango-devel cairo-devel glib2
  Arch Linux:      sudo pacman -S rust pkgconf gtk4 libadwaita pango cairo glib2
  openSUSE:        sudo zypper install cargo rust pkg-config gtk4-devel libadwaita-devel pango-devel cairo-devel glib2-tools
HINTS
}

have_prebuilt_binaries() {
    local b
    for b in asusius asusius-gui asusiusd asusius-helper; do
        [ -x "$BIN_SRC/$b" ] || return 1
    done
    return 0
}

cargo_workspace_version() {
    awk '
        /^\[workspace\.package\]/ { in_sec = 1; next }
        /^\[/ { in_sec = 0 }
        in_sec && /^version[[:space:]]*=/ {
            sub(/^[^"]*"/, "", $0)
            sub(/".*/, "", $0)
            print
            exit
        }
    ' "$ROOT/Cargo.toml"
}

verify_prebuilt_binaries() {
    local expected_ver ver_out helper_ver gui_help
    have_prebuilt_binaries || {
        echo "Missing prebuilt Rust binaries in $BIN_SRC" >&2
        return 1
    }
    expected_ver=$(cargo_workspace_version)
    ver_out=$("$BIN_SRC/asusius" --version 2>&1 || true)
    if [ -n "$expected_ver" ] && [[ "$ver_out" != *"$expected_ver"* ]]; then
        echo "Prebuilt binary version mismatch in $BIN_SRC: expected $expected_ver, got '$ver_out'" >&2
        return 1
    fi
    helper_ver=$("$BIN_SRC/asusius-helper" --version 2>&1 || true)
    if [ -n "$expected_ver" ] && [[ "$helper_ver" != *"$expected_ver"* ]]; then
        echo "Prebuilt helper version mismatch in $BIN_SRC: expected $expected_ver, got '$helper_ver'" >&2
        return 1
    fi
    gui_help=$("$BIN_SRC/asusius-gui" --help 2>&1 || true)
    if [[ "$gui_help" == *"--qa-audit"* ]]; then
        echo "Refusing QA-instrumented binary ($BIN_SRC/asusius-gui) for production install; rebuild without --features qa" >&2
        return 1
    fi
    return 0
}

have_shared_lib() {
    local pat=$1
    command -v ldconfig >/dev/null 2>&1 || return 1
    ldconfig -p 2>/dev/null | grep -Fq "$pat"
}

check_deps() {
    [ -z "${ASUSIUS_SKIP_DEP_CHECK:-}" ] || return 0
    local missing=()
    if [ "$PREBUILT" = 0 ] && [ -z "${ASUSIUS_SKIP_RUST_BUILD:-}" ]; then
        if ! command -v cargo >/dev/null 2>&1; then
            missing+=("cargo (Rust toolchain)")
        fi
        if command -v pkg-config >/dev/null 2>&1; then
            pkg-config --exists gtk4 || missing+=("gtk4 development headers")
            pkg-config --exists libadwaita-1 || missing+=("libadwaita-1 development headers")
        elif ! have_shared_lib libgtk-4.so.1 || ! have_shared_lib libadwaita-1.so.0; then
            missing+=("GTK 4 / Libadwaita libraries and pkg-config")
        fi
    else
        if command -v pkg-config >/dev/null 2>&1; then
            pkg-config --exists gtk4 || have_shared_lib libgtk-4.so.1 || missing+=("gtk4 library")
            pkg-config --exists libadwaita-1 || have_shared_lib libadwaita-1.so.0 || missing+=("libadwaita-1 library")
        elif ! have_shared_lib libgtk-4.so.1 || ! have_shared_lib libadwaita-1.so.0; then
            missing+=("GTK 4 / Libadwaita shared libraries")
        fi
    fi

    if [ "${#missing[@]}" -gt 0 ]; then
        echo "Missing required runtime/build dependencies: ${missing[*]}" >&2
        print_distro_install_hints
        if [ "$DRY" = 0 ]; then
            exit 1
        fi
    fi

    if [ "$WITH_EXT" = 1 ] && is_gnome_desktop && ! command -v glib-compile-schemas >/dev/null 2>&1; then
        say "WARNING: glib-compile-schemas not found; extension schemas will remain uncompiled."
        say "  Ubuntu/Debian: sudo apt install libglib2.0-bin | Fedora/Arch: glib2 | openSUSE: glib2-tools"
    fi

    if ! command -v asusd >/dev/null 2>&1 && ! command -v asusctl >/dev/null 2>&1; then
        say "note: optional asusd/asusctl not found; modern kernels (6.12+) expose profiles, fan curves, TUF RGB, battery limits, and asus-armoury directly via /sys and asusius-helper."
    fi
    if ! command -v cardwired >/dev/null 2>&1 && ! command -v cardwire >/dev/null 2>&1 \
        && [ ! -e /sys/class/firmware-attributes/asus-armoury/attributes/gpu_mux_mode ] \
        && [ ! -e /sys/class/firmware-attributes/asus-armoury/attributes/dgpu_disable ]; then
        say "note: cardwire and firmware GPU MUX attributes not found; install cardwire for instant GPU mode switching."
    fi
    if ! command -v pkexec >/dev/null 2>&1; then
        say "note: pkexec (polkit) not found; privileged direct sysfs writes will not elevate."
    fi
}

install_extension() {
    local src=$ROOT/extension/$EXT_UUID
    if ! is_gnome_desktop; then
        say "extension: skipped (desktop is '${XDG_CURRENT_DESKTOP}', not GNOME)"
        return 0
    fi
    say "extension $EXT_DIR"
    snapshot_asset extension "$EXT_DIR"
    act rm -rf "$EXT_DIR"
    act mkdir -p "$EXT_DIR"
    act cp -r "$src/." "$EXT_DIR/"
    if [ -d "$EXT_DIR/schemas" ]; then
        if command -v glib-compile-schemas >/dev/null 2>&1; then
            act glib-compile-schemas "$EXT_DIR/schemas"
        else
            say "WARNING: glib-compile-schemas not found; skipping schema compilation for $EXT_UUID (extension settings will fail until compiled)."
        fi
    fi
    if [ "$DRY" = 0 ] && [ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ] \
            && [ -z "${GSETTINGS_BACKEND:-}" ] \
            && command -v gnome-extensions >/dev/null 2>&1; then
        if gnome-extensions list 2>/dev/null | grep -qxF "$EXT_UUID"; then
            if [ ! -e "$BACKUP_DIR/extension-enabled.state" ]; then
                mkdir -p "$BACKUP_DIR"
                if gnome-extensions list --enabled 2>/dev/null | grep -qxF "$EXT_UUID"; then
                    printf 'enabled\n' >"$BACKUP_DIR/extension-enabled.state"
                else
                    printf 'disabled\n' >"$BACKUP_DIR/extension-enabled.state"
                fi
            fi
            if gnome-extensions enable "$EXT_UUID" >/dev/null 2>&1; then
                EXT_ENABLED=1
                say "extension $EXT_UUID enabled"
            fi
        fi
    fi
}

# -- GNOME custom shortcuts -----------------------------------------------------------
# Current custom-keybindings list, one path per line (empty when unset).
kb_list() {
    local raw
    raw=$(gsettings get "$KB_SCHEMA" custom-keybindings 2>/dev/null) || return 1
    case $raw in
        *"["*"]"*) ;;
        *) return 0 ;;
    esac
    raw=${raw#*[}
    raw=${raw%]*}
    [ -n "$raw" ] || return 0
    printf '%s\n' "$raw" | awk -F"'" '{for (i = 2; i <= NF; i += 2) print $i}'
}

# Write the list given as arguments back as a GVariant string array.
kb_write() {
    local out="" p
    for p in "$@"; do out="$out${out:+, }'$p'"; done
    act gsettings set "$KB_SCHEMA" custom-keybindings "[$out]"
}

kb_available() {
    command -v gsettings >/dev/null 2>&1 || return 1
    gsettings list-keys "$KB_SCHEMA" >/dev/null 2>&1
}

# value of one key of a custom shortcut without the surrounding quotes
kb_get() { gsettings get "$KB_ITEM:$1" "$2" 2>/dev/null | sed "s/^'//; s/'\$//"; }

KB_CUR=() KB_NEW=()

# add_shortcut SLUG NAME COMMAND BINDING: appends one shortcut of ours unless another custom
# shortcut already uses the same key. Returns 1 when skipped due to conflict.
add_shortcut() {
    local slug=$1 name=$2 cmd=$3 bind=$4 p other path added_log=$BACKUP_DIR/added-keybindings.list
    path="$KB_BASE/$slug/"
    for p in "${KB_CUR[@]}"; do
        [ -n "$p" ] && [ "$p" != "$path" ] || continue
        other=$(kb_get "$p" binding)
        if [ "${other#XF86}" = "${bind#XF86}" ]; then
            say "shortcut: $bind is already used by your custom shortcut $p, not adding \"$name\""
            return 1
        fi
    done
    say "shortcut $bind -> $cmd (GNOME shortcut \"$name\")"
    act gsettings set "$KB_ITEM:$path" name "$name"
    act gsettings set "$KB_ITEM:$path" command "$cmd"
    act gsettings set "$KB_ITEM:$path" binding "$bind"
    if [ "$DRY" = 0 ]; then
        mkdir -p "$BACKUP_DIR"
        if [ ! -e "$added_log" ] || ! grep -qxF "$path" "$added_log"; then
            printf '%s\n' "$path" >>"$added_log"
        fi
    fi
    KB_NEW+=("$path")
}

# The owner's old shortcut on XF86Launch1 that opens the retired asus-control app is retargeted
# to Asusius (MODE retarget) or, when Focus Keys takes the key, removed (MODE remove: the
# path goes to MIGRATE). Its old name/command/binding are kept in takeover.tsv for uninstall.
takeover_launch1() {
    local mode=${1:-retarget} p n c b tsv=$BACKUP_DIR/takeover.tsv
    # Taken over earlier and since removed by a Focus Keys install: bring it back as Asusius.
    if [ "$mode" = retarget ] && [ -e "$tsv" ]; then
        while IFS=$'\t' read -r p n c b; do
            [ -n "$p" ] || continue
            case " ${KB_CUR[*]} " in *" $p "*) continue ;; esac
            say "shortcut $b: re-adding \"Asusius\" ($BIN_DIR/asusius-gui)"
            act gsettings set "$KB_ITEM:$p" name 'Asusius'
            act gsettings set "$KB_ITEM:$p" command "$BIN_DIR/asusius-gui"
            act gsettings set "$KB_ITEM:$p" binding "$b"
            KB_NEW+=("$p")
        done <"$tsv"
    fi
    for p in "${KB_CUR[@]}"; do
        [ -n "$p" ] || continue
        case $p in "$KB_BASE"/asusius*) continue ;; esac
        n=$(kb_get "$p" binding)
        [ "${n#XF86}" = Launch1 ] || continue
        n=$(kb_get "$p" name)
        c=$(kb_get "$p" command)
        if [ -e "$tsv" ] && grep -q "^$p	" "$tsv"; then
            : # ours since an earlier run (retargeted to Asusius)
        else
            case "$c|$n" in
                *asus-control*|*Armoury*) ;;
                *) say "shortcut: XF86Launch1 is used by \"$n\" ($c), left alone"; continue ;;
            esac
        fi
        if [ ! -e "$tsv" ] || ! grep -q "^$p	" "$tsv"; then
            act mkdir -p "$BACKUP_DIR"
            if [ "$DRY" = 1 ]; then
                say "+ save old shortcut \"$n\" to $tsv"
            else
                printf '%s\t%s\t%s\tXF86Launch1\n' "$p" "$n" "$c" >>"$tsv"
            fi
        fi
        if [ "$mode" = remove ]; then
            MIGRATE+=("$p")
            continue
        fi
        say "shortcut XF86Launch1: retargeting \"$n\" -> \"Asusius\" ($BIN_DIR/asusius-gui)"
        act gsettings set "$KB_ITEM:$p" name 'Asusius'
        act gsettings set "$KB_ITEM:$p" command "$BIN_DIR/asusius-gui"
    done
}

# -- Focus Keys extension ---------------------------------------------------------------
MIGRATE=()

focus_gs() { GSETTINGS_SCHEMA_DIR="$FOCUS_SCHEMAS${GSETTINGS_SCHEMA_DIR:+:$GSETTINGS_SCHEMA_DIR}" gsettings "$@"; }
focus_schema() {
    [ -f "$FOCUS_SCHEMAS/gschemas.compiled" ] &&
        focus_gs list-keys "$FOCUS_SCHEMA" 2>/dev/null | grep -x bindings >/dev/null
}

# True when the extension is installed for this user (with its schema) and enabled.
focus_available() {
    [ "$WITH_FOCUS" = 1 ] && focus_schema || return 1
    case $(gsettings get org.gnome.shell enabled-extensions 2>/dev/null) in
        *"'$FOCUS_UUID'"*) return 0 ;;
    esac
    say "shortcuts: Focus Keys is installed but not enabled, using custom shortcuts (enable it, then run this again)"
    return 1
}

claude_installed() {
    [ -e "$DATA_HOME/applications/$CLAUDE_ID.desktop" ] || [ -e "/usr/share/applications/$CLAUDE_ID.desktop" ]
}

focus_gvariant_lines() {
    local raw=$1
    case $raw in
        *"["*"]"*) ;;
        *) return 0 ;;
    esac
    raw=${raw#*[}
    raw=${raw%]*}
    [ -n "$raw" ] || return 0
    printf '%s\n' "$raw" | awk -F"'" '{for (i = 2; i <= NF; i += 2) print $i}'
}

focus_gvariant_format() {
    local out="" item
    for item in "$@"; do
        out="$out${out:+, }'$item'"
    done
    printf '[%s]' "$out"
}

focus_norm() {
    local rest=${1,,} mod mods=() sorted="" k
    rest=${rest#"${rest%%[![:space:]]*}"}
    rest=${rest%"${rest##*[![:space:]]}"}
    while [[ $rest =~ ^\<([^>]+)\>(.*)$ ]]; do
        mod=${BASH_REMATCH[1]}
        rest=${BASH_REMATCH[2]}
        case $mod in
            ctrl | ctl | primary) mod=control ;;
            mod1) mod=alt ;;
            mod4) mod=super ;;
        esac
        case " ${mods[*]:-} " in *" $mod "*) ;; *) mods+=("$mod") ;; esac
    done
    k=${rest#"${rest%%[![:space:]]*}"}
    k=${k%"${k##*[![:space:]]}"}
    k=${k#xf86}
    if [ "${#mods[@]}" -gt 0 ]; then
        mapfile -t mods < <(printf '%s\n' "${mods[@]}" | sort)
        for mod in "${mods[@]}"; do sorted+="<$mod>"; done
    fi
    printf '%s%s' "$sorted" "$k"
}

# focus_merge CURRENT IGNORED ENTRY...: CURRENT is the bindings value (GVariant text), IGNORED
# the custom-shortcut paths (one per line) that are being removed. Prints the merged list, then
# "add|have|skip<TAB>entry[<TAB>why]" per entry. A key that already has an entry (the user's own
# choice) or is used by another GNOME custom shortcut is skipped.
focus_merge() {
    local cur_raw=$1 ignored_raw=$2 item k e have_line
    shift 2
    local cur=() have_keys=() taken_keys=() taken_names=() out_lines=()
    mapfile -t cur < <(focus_gvariant_lines "$cur_raw")
    for item in "${cur[@]}"; do
        [ -n "$item" ] || continue
        if [[ $item == *=* ]]; then
            have_keys+=("$(focus_norm "${item%=*}")")
        fi
    done

    local ignored_list=()
    mapfile -t ignored_list <<<"$ignored_raw"
    local p skip_p b
    if kb_available; then
        local all_kb=()
        mapfile -t all_kb < <(kb_list 2>/dev/null || true)
        for p in "${all_kb[@]}"; do
            [ -n "$p" ] || continue
            skip_p=0
            for e in "${ignored_list[@]}"; do
                if [ "$p" = "$e" ]; then skip_p=1; break; fi
            done
            [ "$skip_p" = 0 ] || continue
            b=$(kb_get "$p" binding)
            if [ -n "$b" ]; then
                taken_keys+=("$(focus_norm "$b")")
                taken_names+=("$(kb_get "$p" name)")
            fi
        done
    fi

    local idx found_have found_taken
    for e in "$@"; do
        k=$(focus_norm "${e%=*}")
        found_have=0
        for have_line in "${cur[@]}"; do
            if [ "$have_line" = "$e" ]; then
                found_have=1
                out_lines+=("$(printf 'have\t%s' "$e")")
                break
            fi
        done
        [ "$found_have" = 0 ] || continue

        for have_line in "${have_keys[@]}"; do
            if [ "$have_line" = "$k" ]; then
                found_have=1
                out_lines+=("$(printf 'skip\t%s\tthat key already has a Focus Keys shortcut' "$e")")
                break
            fi
        done
        [ "$found_have" = 0 ] || continue

        found_taken=-1
        for idx in "${!taken_keys[@]}"; do
            if [ "${taken_keys[$idx]}" = "$k" ]; then
                found_taken=$idx
                break
            fi
        done
        if [ "$found_taken" -ge 0 ]; then
            out_lines+=("$(printf 'skip\t%s\tthe GNOME custom shortcut "%s" uses that key' "$e" "${taken_names[$found_taken]}")")
        else
            cur+=("$e")
            have_keys+=("$k")
            out_lines+=("$(printf 'add\t%s' "$e")")
        fi
    done

    focus_gvariant_format "${cur[@]}"
    printf '\n'
    for have_line in "${out_lines[@]}"; do
        printf '%s\n' "$have_line"
    done
}

# Our earlier custom shortcuts for the app keys; Focus Keys replaces them.
collect_migrate() {
    local p
    for p in "${KB_CUR[@]}"; do
        case $p in
            "$KB_BASE/asusius/") MIGRATE+=("$p") ;;
            "$KB_BASE/asusius-claude/") [ "$WITH_COPILOT" = 1 ] && MIGRATE+=("$p") ;;
        esac
    done
    if [ "$HOTKEY" = XF86Launch3 ]; then takeover_launch1 remove; fi
}

install_focus_bindings() {
    local entries=("$HOTKEY=$APP_ID.desktop") cur merged new verb entry why added=$BACKUP_DIR/focus-keys.added
    if [ "$HOTKEY" = XF86Launch3 ]; then entries+=("XF86Launch1=$APP_ID.desktop"); fi
    if [ "$WITH_COPILOT" = 1 ]; then
        if claude_installed; then
            entries+=("$COPILOT_KEY=$CLAUDE_ID.desktop")
        else
            say "shortcut: Claude desktop entry not found, skipping the Copilot key"
        fi
    fi
    cur=$(focus_gs get "$FOCUS_SCHEMA" bindings)
    if [ ! -e "$BACKUP_DIR/focus-keys.orig" ]; then
        act mkdir -p "$BACKUP_DIR"
        if [ "$DRY" = 1 ]; then
            say "+ save the Focus Keys bindings to $BACKUP_DIR/focus-keys.orig"
        else
            printf '%s\n' "$cur" >"$BACKUP_DIR/focus-keys.orig"
        fi
    fi
    merged=$(focus_merge "$cur" "$(printf '%s\n' "${MIGRATE[@]}")" "${entries[@]}")
    new=$(head -1 <<<"$merged")
    while IFS=$'\t' read -r verb entry why; do
        case $verb in
            add | have)
                [ "$verb" = have ] || say "Focus Keys: ${entry%=*} -> ${entry##*=} (brings the open window to the front)"
                if [ "$DRY" = 0 ] && ! grep -qxF "$entry" "$added" 2>/dev/null; then
                    printf '%s\n' "$entry" >>"$added"
                fi ;;
            skip) say "Focus Keys: not adding $entry: $why" ;;
        esac
    done < <(sed 1d <<<"$merged")
    if [ "$new" != "$cur" ]; then
        if [ "$DRY" = 1 ]; then say "+ gsettings set $FOCUS_SCHEMA bindings $new"; else focus_gs set "$FOCUS_SCHEMA" bindings "$new"; fi
    fi
}

uninstall_focus_bindings() {
    local added=$BACKUP_DIR/focus-keys.added left cur_list=() left_list=() e ours_line keep_item
    [ -e "$added" ] || return 0
    if focus_schema; then
        mapfile -t cur_list < <(focus_gvariant_lines "$(focus_gs get "$FOCUS_SCHEMA" bindings)")
        for e in "${cur_list[@]}"; do
            [ -n "$e" ] || continue
            keep_item=1
            while IFS= read -r ours_line || [ -n "$ours_line" ]; do
                if [ "$e" = "$ours_line" ]; then
                    keep_item=0
                    break
                fi
            done <"$added"
            if [ "$keep_item" = 1 ]; then
                left_list+=("$e")
            fi
        done
        if [ "${#left_list[@]}" = 0 ]; then
            left="RESET"
        else
            left=$(focus_gvariant_format "${left_list[@]}")
        fi
        say "removing our Focus Keys shortcuts (yours are kept)"
        if [ "$DRY" = 1 ]; then
            say "+ gsettings $([ "$left" = RESET ] && echo "reset $FOCUS_SCHEMA bindings" || echo "set $FOCUS_SCHEMA bindings $left")"
        elif [ "$left" = RESET ]; then
            focus_gs reset "$FOCUS_SCHEMA" bindings
        else
            focus_gs set "$FOCUS_SCHEMA" bindings "$left"
        fi
    fi
    act rm -f "$added" "$BACKUP_DIR/focus-keys.orig"
}

# Stop GNOME from toggling the microphone on the mic key so it can pause/resume music instead.
claim_mic_key() {
    local k tsv=$BACKUP_DIR/media-keys.tsv v
    if [ ! -e "$tsv" ]; then
        act mkdir -p "$BACKUP_DIR"
        if [ "$DRY" = 1 ]; then
            say "+ save mic-mute / mic-mute-static to $tsv"
        else
            for k in mic-mute mic-mute-static; do
                gsettings list-keys "$KB_SCHEMA" | grep -x "$k" >/dev/null || continue
                v=$(gsettings get "$KB_SCHEMA" "$k")
                printf '%s\t%s\n' "$k" "$v" >>"$tsv"
            done
        fi
    fi
    for k in mic-mute mic-mute-static; do
        gsettings list-keys "$KB_SCHEMA" | grep -x "$k" >/dev/null || continue
        act gsettings set "$KB_SCHEMA" "$k" '[]'
    done
}

install_hotkey() {
    local raw p k keep=()
    if ! is_gnome_desktop; then
        say "shortcuts: skipped (desktop is '${XDG_CURRENT_DESKTOP}', not GNOME)"
        return 0
    fi
    if ! kb_available; then
        say "shortcuts: gsettings or the GNOME media-keys schema is missing, skipping"
        return 0
    fi
    if ! raw=$(kb_list); then
        say "shortcuts: cannot read $KB_SCHEMA custom-keybindings, skipping"
        return 0
    fi
    mapfile -t KB_CUR <<<"$raw"
    if [ ! -e "$BACKUP_DIR/custom-keybindings.list" ]; then
        act mkdir -p "$BACKUP_DIR"
        if [ "$DRY" = 1 ]; then
            say "+ save current custom-keybindings list to $BACKUP_DIR/custom-keybindings.list"
        else
            printf '%s\n' "${KB_CUR[@]}" >"$BACKUP_DIR/custom-keybindings.list"
        fi
    fi
    if focus_available; then
        # Focus Keys raises the open window; our app custom shortcuts would only launch
        # (and clash with its grabs), so they go.
        collect_migrate
        for p in "${MIGRATE[@]}"; do
            say "shortcut: removing \"$(kb_get "$p" name)\" on $(kb_get "$p" binding) ($p), Focus Keys takes that key"
            for k in name command binding; do act gsettings reset "$KB_ITEM:$p" "$k"; done
        done
        install_focus_bindings
    else
        add_shortcut asusius "Asusius" "$BIN_DIR/asusius-gui" "$HOTKEY" || true
        if [ "$HOTKEY" = XF86Launch3 ]; then takeover_launch1; fi
        if [ "$WITH_COPILOT" = 1 ]; then
            if claude_installed; then
                add_shortcut asusius-claude "Claude" "gtk-launch $CLAUDE_ID" "$COPILOT_KEY" || true
            else
                say "shortcut: Claude desktop entry not found, skipping the Copilot key"
            fi
        fi
    fi
    if [ "$WITH_MIC" = 1 ]; then
        if command -v playerctl >/dev/null 2>&1; then
            if add_shortcut asusius-playpause "Play/pause music" "playerctl play-pause" "$MIC_KEY"; then
                claim_mic_key
            else
                say "shortcut: mic key conflict; leaving GNOME mic-mute untouched"
            fi
        else
            say "shortcut: playerctl not found, skipping the mic key"
        fi
    fi
    for p in "${KB_CUR[@]}" "${KB_NEW[@]}"; do
        [ -n "$p" ] || continue
        case " ${keep[*]:-} " in *" $p "*) continue ;; esac
        case " ${MIGRATE[*]:-} " in *" $p "*) continue ;; esac
        keep+=("$p")
    done
    if [ "${#KB_NEW[@]}" -gt 0 ] || [ "${#MIGRATE[@]}" -gt 0 ]; then kb_write "${keep[@]}"; fi
}

uninstall_hotkey() {
    local cur=() keep=() p k v n c b found=0 raw added_log=$BACKUP_DIR/added-keybindings.list is_ours_kb
    kb_available || return 0
    raw=$(kb_list) || return 0
    mapfile -t cur <<<"$raw"
    for p in "${cur[@]}"; do
        [ -n "$p" ] || continue
        is_ours_kb=0
        if [ -e "$added_log" ]; then
            grep -qxF "$p" "$added_log" && is_ours_kb=1
        else
            case $p in
                "$KB_BASE/asusius/" | "$KB_BASE/asusius-claude/" | "$KB_BASE/asusius-playpause/")
                    is_ours_kb=1 ;;
            esac
        fi
        if [ "$is_ours_kb" = 1 ]; then
            found=1
            for k in name command binding; do act gsettings reset "$KB_ITEM:$p" "$k"; done
        else
            keep+=("$p")
        fi
    done
    if [ "$found" = 1 ]; then
        say "removing our GNOME shortcuts (other custom shortcuts are untouched)"
    fi
    if [ -e "$BACKUP_DIR/takeover.tsv" ]; then
        while IFS=$'\t' read -r p n c b; do
            [ -n "$p" ] || continue
            say "restoring your shortcut \"$n\""
            act gsettings set "$KB_ITEM:$p" name "$n"
            act gsettings set "$KB_ITEM:$p" command "$c"
            act gsettings set "$KB_ITEM:$p" binding "$b"
            # A Focus Keys install took it out of the list; put it back.
            case " ${keep[*]:-} " in *" $p "*) ;; *) keep+=("$p"); found=1 ;; esac
        done <"$BACKUP_DIR/takeover.tsv"
        act rm -f "$BACKUP_DIR/takeover.tsv"
    fi
    if [ "$found" = 1 ]; then kb_write "${keep[@]}"; fi
    uninstall_focus_bindings
    if [ -e "$BACKUP_DIR/media-keys.tsv" ]; then
        while IFS=$'\t' read -r k v; do
            [ -n "$k" ] || continue
            say "restoring $KB_SCHEMA $k"
            act gsettings set "$KB_SCHEMA" "$k" "$v"
        done <"$BACKUP_DIR/media-keys.tsv"
        act rm -f "$BACKUP_DIR/media-keys.tsv"
    fi
    act rm -f "$added_log" "$BACKUP_DIR/custom-keybindings.list"
}

print_system() {
    local helper_src=$APP_DIR/bin/asusius-helper
    if [ ! -e "$helper_src" ]; then
        helper_src=$BIN_SRC/asusius-helper
    fi
    cat <<SYS

Optional, root-only part (NOT executed by this script). It lets the app write
root-only sysfs attributes through pkexec when a direct write is refused. The helper
only accepts an allow-list of exact sysfs paths and validated values. Run:

  sudo install -Dm0755 "$helper_src" /usr/libexec/asusius-helper
  sudo install -Dm0644 "$ROOT/packaging/polkit/io.github.hamzagouda.asusius.policy" /usr/share/polkit-1/actions/io.github.hamzagouda.asusius.policy
  # Optional least-privilege udev rule + system group for direct passwordless sysfs/hidraw writes (no asusd/pkexec):
  sudo install -Dm0644 "$ROOT/packaging/sysusers/asusius.conf" /usr/lib/sysusers.d/asusius.conf
  sudo systemd-sysusers /usr/lib/sysusers.d/asusius.conf
  sudo usermod -aG asusius "\$USER"  # log out and back in for direct hidraw/profile/battery writes
  sudo install -Dm0644 "$ROOT/packaging/udev/99-asusius.rules" /usr/lib/udev/rules.d/99-asusius.rules
  sudo udevadm control --reload-rules && sudo udevadm trigger -s leds -s hidraw -s platform-profile -s power_supply

Remove again with:

  sudo rm -f /usr/libexec/asusius-helper /usr/share/polkit-1/actions/io.github.hamzagouda.asusius.policy /usr/lib/udev/rules.d/99-asusius.rules /usr/lib/sysusers.d/asusius.conf
SYS
}

systemd_escape_env_path() {
    local bin_dir=${1//%/%%} path_val escaped
    path_val="$bin_dir:/usr/local/bin:/usr/bin:/bin"
    case $path_val in
        *[[:space:]\"\\]*)
            escaped=${path_val//\\/\\\\}
            escaped=${escaped//\"/\\\"}
            printf 'Environment="PATH=%s"' "$escaped"
            ;;
        *)
            printf 'Environment=PATH=%s' "$path_val"
            ;;
    esac
}

install_daemon() {
    local state=$BACKUP_DIR/daemon-state enabled active env_line line
    snapshot_asset daemon "$DAEMON_UNIT"
    say "daemon $DAEMON_UNIT"
    if [ "$DRY" = 0 ]; then
        mkdir -p "$(dirname "$DAEMON_UNIT")"
        env_line=$(systemd_escape_env_path "$BIN_DIR")
        {
            printf '# %s\n' "$MARK"
            while IFS= read -r line || [ -n "$line" ]; do
                case $line in
                    Environment=PATH=*)
                        printf '%s\n' "$env_line" ;;
                    *)
                        printf '%s\n' "$line" ;;
                esac
            done <"$ROOT/data/systemd/asusiusd.service"
        } >"$DAEMON_UNIT"
    fi
    if [ "$DRY" = 0 ] && systemd_user_available; then
        active=$(systemctl --user is-active asusiusd.service 2>/dev/null) || true
        if [ ! -f "$state" ]; then
            enabled=$(systemctl --user is-enabled asusiusd.service 2>/dev/null) || true
            printf '%s\n%s\n' "$enabled" "$active" >"$state"
            chmod 0600 "$state"
        fi
        act systemctl --user daemon-reload
        if [ "$active" = active ]; then
            act systemctl --user enable asusiusd.service
            act systemctl --user restart asusiusd.service
        else
            act systemctl --user enable --now asusiusd.service
        fi
    elif [ "$DRY" = 0 ] && [ -z "${ASUSIUS_NO_SYSTEMD:-}" ]; then
        say "daemon: systemd user manager not available (container or non-systemd session); unit written to $DAEMON_UNIT"
        say "  enable later in a systemd session with: systemctl --user enable --now asusiusd.service"
    fi
}

restore_daemon_state() {
    local state=$BACKUP_DIR/daemon-state enabled active
    [ -f "$state" ] && [ "$DRY" = 0 ] || return 0
    systemd_user_available || return 0
    enabled=$(sed -n '1p' "$state")
    active=$(sed -n '2p' "$state")
    systemctl --user daemon-reload
    case $enabled in
        enabled) systemctl --user enable asusiusd.service ;;
        enabled-runtime) systemctl --user enable --runtime asusiusd.service ;;
    esac
    if [ "$active" = active ]; then systemctl --user start asusiusd.service; fi
    rm -f "$state"
}

sh_quote() {
    printf "'%s'" "${1//\'/\'\"\'\"\'}"
}

install_rust_binaries() {
    local b stage_dir prev_dir
    if [ "$PREBUILT" = 1 ] || [ -n "${ASUSIUS_SKIP_RUST_BUILD:-}" ]; then
        if ! have_prebuilt_binaries; then
            echo "Missing prebuilt Rust binaries in $BIN_SRC" >&2
            if [ "$DRY" = 0 ]; then exit 1; fi
        elif [ "$DRY" = 0 ]; then
            verify_prebuilt_binaries || exit 1
        else
            say "+ verify prebuilt Rust binaries in $BIN_SRC"
        fi
    else
        if command -v cargo >/dev/null 2>&1; then
            say "building Rust release binaries"
            if [ "$DRY" = 0 ]; then
                if [ "$OFFLINE" = 1 ]; then
                    CARGO_INCREMENTAL=0 cargo build --manifest-path "$ROOT/Cargo.toml" --release --workspace --locked --offline
                else
                    CARGO_INCREMENTAL=0 cargo build --manifest-path "$ROOT/Cargo.toml" --release --workspace --locked --offline >/dev/null 2>&1 \
                        || CARGO_INCREMENTAL=0 cargo build --manifest-path "$ROOT/Cargo.toml" --release --workspace --locked
                fi
                BIN_SRC=$ROOT/target/release
                verify_prebuilt_binaries || exit 1
            else
                if [ "$OFFLINE" = 1 ]; then
                    say "+ cargo build --release --workspace --locked --offline"
                else
                    say "+ cargo build --release --workspace --locked"
                fi
            fi
        else
            echo "cargo is required unless --prebuilt is passed with prebuilt binaries in $BIN_SRC" >&2
            if [ "$DRY" = 0 ]; then exit 1; fi
        fi
    fi
    if [ "$DRY" = 0 ]; then
        stage_dir="${APP_DIR}.staging.$$"
        prev_dir="${APP_DIR}.prev.$$"
        rm -rf -- "$stage_dir" "$prev_dir"
        mkdir -p "$(dirname "$APP_DIR")" "$stage_dir/bin" "$stage_dir/quirks"
        for b in asusius asusius-gui asusiusd asusius-helper; do
            if [ ! -x "$BIN_SRC/$b" ]; then
                echo "Missing executable binary: $BIN_SRC/$b" >&2
                rm -rf -- "$stage_dir"
                exit 1
            fi
            if ! install -Dm0755 "$BIN_SRC/$b" "$stage_dir/bin/$b"; then
                rm -rf -- "$stage_dir"
                exit 1
            fi
        done
        if [ -f "$ROOT/data/quirks/models.json" ]; then
            if ! install -Dm0644 "$ROOT/data/quirks/models.json" "$stage_dir/quirks/models.json"; then
                rm -rf -- "$stage_dir"
                exit 1
            fi
        fi
        for b in asusius asusius-gui asusiusd asusius-helper; do
            if [ ! -x "$stage_dir/bin/$b" ]; then
                echo "Staged binary validation failed: $stage_dir/bin/$b" >&2
                rm -rf -- "$stage_dir"
                exit 1
            fi
        done
        if [ -f "$ROOT/data/quirks/models.json" ] && [ ! -f "$stage_dir/quirks/models.json" ]; then
            echo "Staged quirks validation failed: $stage_dir/quirks/models.json" >&2
            rm -rf -- "$stage_dir"
            exit 1
        fi
        if [ -e "$APP_DIR" ] || [ -L "$APP_DIR" ]; then
            mv -- "$APP_DIR" "$prev_dir"
        fi
        if ! mv -- "$stage_dir" "$APP_DIR"; then
            if [ -e "$prev_dir" ] && [ ! -e "$APP_DIR" ]; then
                mv -- "$prev_dir" "$APP_DIR" || true
            fi
            rm -rf -- "$stage_dir"
            echo "Failed to switch staged install into $APP_DIR" >&2
            exit 1
        fi
        if [ ! -x "$APP_DIR/bin/asusius" ]; then
            rm -rf -- "$APP_DIR"
            if [ -e "$prev_dir" ]; then
                mv -- "$prev_dir" "$APP_DIR" || true
            fi
            echo "Installed binary validation failed after switch" >&2
            exit 1
        fi
        rm -rf -- "$prev_dir"
    else
        say "+ stage and validate Rust binaries -> $APP_DIR/bin/"
    fi
}

do_install() {
    local bin_literal sym_icon helper_found=0 helper
    check_deps
    say "installing asusius for $USER ($([ "$DRY" = 1 ] && echo dry run || echo for real))"
    snapshot_asset package "$APP_DIR"
    install_rust_binaries
    bin_literal=$(sh_quote "$APP_DIR/bin")
    write_launcher "$BIN_DIR/asusius" \
        "exec $bin_literal/asusius \"\$@\""
    write_launcher "$BIN_DIR/asusius-mcp" \
        "exec $bin_literal/asusius mcp \"\$@\""
    write_launcher "$BIN_DIR/asusius-gui" \
        "exec $bin_literal/asusius-gui \"\$@\""
    write_launcher "$BIN_DIR/asusiusd" \
        "exec $bin_literal/asusiusd \"\$@\""
    write_desktop
    snapshot_asset icon "$DATA_HOME/icons/hicolor/scalable/apps/$APP_ID.svg"
    snapshot_asset metainfo "$DATA_HOME/metainfo/$APP_ID.metainfo.xml"
    act install -Dm0644 "$ROOT/data/icons/hicolor/scalable/apps/$APP_ID.svg" \
        "$DATA_HOME/icons/hicolor/scalable/apps/$APP_ID.svg"
    sym_icon=$ROOT/data/icons/hicolor/scalable/apps/$APP_ID-symbolic.svg
    if [ -f "$sym_icon" ]; then
        snapshot_asset icon_symbolic "$DATA_HOME/icons/hicolor/scalable/apps/$APP_ID-symbolic.svg"
        act install -Dm0644 "$sym_icon" \
            "$DATA_HOME/icons/hicolor/scalable/apps/$APP_ID-symbolic.svg"
    fi
    for action_ico in "$ROOT"/data/icons/hicolor/scalable/actions/asusius-*-symbolic.svg; do
        [ -f "$action_ico" ] || continue
        local abase
        abase=$(basename "$action_ico")
        snapshot_asset "action_${abase%.svg}" "$DATA_HOME/icons/hicolor/scalable/actions/$abase"
        act install -Dm0644 "$action_ico" "$DATA_HOME/icons/hicolor/scalable/actions/$abase"
    done
    act install -Dm0644 "$ROOT/data/Asusius.metainfo.xml" "$DATA_HOME/metainfo/$APP_ID.metainfo.xml"
    if [ "$WITH_EXT" = 1 ]; then install_extension; fi
    if [ "$WITH_DAEMON" = 1 ]; then install_daemon; fi
    refresh_caches
    if [ "$WITH_HOTKEY" = 1 ]; then install_hotkey; fi
    say
    case ":$PATH:" in
        *":$BIN_DIR:"*) say "done. Run: asusius status" ;;
        *)
            say "done. Run: $BIN_DIR/asusius status"
            say "WARNING: $BIN_DIR is not in your PATH. Add it to your shell profile (~/.bashrc or ~/.zshrc):"
            say "  export PATH=\"$BIN_DIR:\$PATH\"" ;;
    esac
    if [ "$WITH_DAEMON" = 1 ] && [ "$DRY" = 0 ] && systemd_user_available; then
        say "daemon: asusiusd unit enabled (automation, keyboard effects and update"
        say "  checks run at login; systemctl --user status asusiusd shows it)"
    fi
    if [ "$WITH_EXT" = 1 ] && is_gnome_desktop; then
        if [ "$EXT_ENABLED" = 1 ]; then
            say "Quick Settings extension enabled ($EXT_UUID)."
        elif [ "${XDG_SESSION_TYPE:-}" = x11 ]; then
            say "Quick Settings extension copied; restart GNOME Shell (Alt+F2 -> r) or log out and in, then run:"
            say "  gnome-extensions enable $EXT_UUID"
        else
            say "Quick Settings extension copied; on Wayland log out and back in first, then enable it with:"
            say "  gnome-extensions enable $EXT_UUID"
        fi
    fi
    if [ "${XDG_SESSION_TYPE:-}" = x11 ]; then
        say "note: X11 session detected; GNOME Wayland is recommended for native touchpad gesture handling."
    fi
    local local_helper="$APP_DIR/bin/asusius-helper"
    for helper in /usr/libexec/asusius-helper /usr/lib/asusius/asusius-helper /usr/local/libexec/asusius-helper; do
        if [ -e "$helper" ]; then
            helper_found=1
            if [ -f "$local_helper" ] && ! cmp -s "$local_helper" "$helper"; then
                if [ "$(id -u)" -eq 0 ] && [ "$DRY" = 0 ]; then
                    act install -Dm0755 "$local_helper" "$helper"
                    say "updated privileged helper: $helper"
                else
                    say "WARNING: stale privileged helper detected at $helper (differs from $local_helper)"
                    say "  update it with: sudo install -Dm755 \"$local_helper\" \"$helper\""
                fi
            fi
        fi
    done
    if [ "$SYSTEM" = 0 ] && [ "$helper_found" = 0 ]; then
        say "note: optional root-only sysfs writes through pkexec need the helper (run ./install.sh --system to inspect sudo commands)."
    fi
}

do_uninstall() {
    say "removing asusius for $USER"
    local f helper found_helpers=() bname
    # the unit file goes no matter what; the manager is only told when we may talk to it
    if [ -e "$BACKUP_DIR/assets/daemon/managed" ]; then
        if [ "$DRY" = 0 ] && systemd_user_available; then
            act systemctl --user disable --now asusiusd.service || true
        fi
        restore_asset daemon "$DAEMON_UNIT"
        if [ "$DRY" = 0 ] && systemd_user_available; then
            act systemctl --user daemon-reload || true
        fi
    fi
    for f in "$BIN_DIR/asusius" "$BIN_DIR/asusius-gui" "$BIN_DIR/asusius-mcp" \
             "$BIN_DIR/asusiusd" \
             "$DATA_HOME/applications/$APP_ID.desktop"; do
        if is_ours "$f"; then
            act rm -f "$f"
            restore "$f"
        elif [ -e "$f" ] || [ -L "$f" ]; then
            say "keeping $f (not ours)"
            bname=$(printf '%s' "$f" | tr '/' '_')
            if [ -e "$BACKUP_DIR/$bname" ]; then
                say "original backup kept at $BACKUP_DIR/$bname"
            fi
        else
            restore "$f"
        fi
    done
    restore_asset icon "$DATA_HOME/icons/hicolor/scalable/apps/$APP_ID.svg"
    restore_asset icon_symbolic "$DATA_HOME/icons/hicolor/scalable/apps/$APP_ID-symbolic.svg"
    for slot in "$BACKUP_DIR"/assets/action_*; do
        [ -e "$slot/managed" ] || continue
        local abase
        abase=$(basename "$slot")
        abase="${abase#action_}.svg"
        restore_asset "action_${abase%.svg}" "$DATA_HOME/icons/hicolor/scalable/actions/$abase"
    done
    restore_asset metainfo "$DATA_HOME/metainfo/$APP_ID.metainfo.xml"
    restore_asset package "$APP_DIR"
    if [ "$DRY" = 0 ] && [ -e "$BACKUP_DIR/assets/extension/managed" ]; then
        if [ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ] && [ -z "${GSETTINGS_BACKEND:-}" ] \
                && command -v gnome-extensions >/dev/null 2>&1; then
            local ext_was_enabled=0
            if [ -e "$BACKUP_DIR/extension-enabled.state" ] && [ "$(sed -n '1p' "$BACKUP_DIR/extension-enabled.state")" = "enabled" ]; then
                ext_was_enabled=1
            fi
            if [ "$ext_was_enabled" = 0 ]; then
                gnome-extensions disable "$EXT_UUID" >/dev/null 2>&1 || true
            fi
        fi
        rm -f "$BACKUP_DIR/extension-enabled.state"
    fi
    restore_asset extension "$EXT_DIR"
    restore_daemon_state
    refresh_caches
    uninstall_hotkey
    for helper in /usr/libexec/asusius-helper /usr/lib/asusius/asusius-helper /usr/local/libexec/asusius-helper; do
        if [ -e "$helper" ]; then found_helpers+=("$helper"); fi
    done
    if [ "${#found_helpers[@]}" -gt 0 ]; then
        say "WARNING: root-level helper still installed: ${found_helpers[*]}"
        say "  remove it with: sudo rm -f /usr/libexec/asusius-helper /usr/lib/asusius/asusius-helper /usr/share/polkit-1/actions/io.github.hamzagouda.asusius.policy /usr/lib/udev/rules.d/99-asusius.rules /usr/lib/sysusers.d/asusius.conf"
    fi
    say "done. Original files and managed shortcuts were restored; app configuration was retained."
}

if [ "$UNINSTALL" = 1 ]; then do_uninstall; else do_install; fi
if [ "$SYSTEM" = 1 ]; then print_system; fi
