# Two-minute hardware-free quickstart

This launches the pure-Rust Asusius GTK 4 / Libadwaita interface with simulated laptop
data (`ASUSIUS_FAKE_WORLD=1`). It does not need an ASUS laptop, `asusd`, `cardwire`, or legacy `supergfxd`.
It needs Linux, Rust (`cargo`), GTK 4, Libadwaita 1.5, and a running graphical session.

![Animated walkthrough of the simulated dashboard, performance and firmware controls, fan curves,
keyboard lighting and idle controls, and updates. The sidebar identifies this as demo mode with
simulated hardware.](demo/quickstart.gif)

## Run it

On Ubuntu 24.04, install the graphical build dependencies if needed.

```sh
sudo apt install git dbus cargo rustc pkg-config libgtk-4-dev libadwaita-1-dev libpango1.0-dev libcairo2-dev
```

Run this from a terminal in your graphical session. The temporary files are cleaned up
when you close the demo window.

```sh
(
  set -eu
  demo_dir=$(mktemp -d)
  trap 'rm -r -- "$demo_dir"' EXIT
  git clone --branch main --depth 1 https://github.com/hamza-gouda1/asusius.git "$demo_dir/asusius"
  export HOME="$demo_dir/home"
  export XDG_CONFIG_HOME="$HOME/.config"
  export XDG_DATA_HOME="$HOME/.local/share"
  export XDG_STATE_HOME="$HOME/.local/state"
  export XDG_CACHE_HOME="$HOME/.cache"
  export GSETTINGS_BACKEND=keyfile
  export ASUSIUS_FAKE_WORLD=1
  mkdir -p "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_STATE_HOME" "$XDG_CACHE_HOME"
  cd "$demo_dir/asusius"
  cargo build --release -p asusius-gui --locked
  dbus-run-session -- ./target/release/asusius-gui
)
```

The window shows a **Demo mode · Simulated hardware** status row and exercises simulated telemetry
and controls in memory with zero hardware writes. D-Bus is private to this run, and
settings live under the temporary `HOME`. This quickstart does not install the daemon,
GNOME extension, shortcuts, privileged helper, or any system service. It does not validate
hardware compatibility or real firmware behavior.
