# Touchpad & gestures

The **Touchpad & gestures** page (Control section) has two halves: the desktop's own
touchpad settings, and bindings that run an action when the Quick Settings extension sees a
touchpad swipe or pinch. The touchpad half works on any GNOME installation; the gesture
bindings need the extension installed and enabled ([INSTALL.md](INSTALL.md)).

## What is configurable

Touchpad settings are plain GSettings under `org.gnome.desktop.peripherals.touchpad`
(the schema ships with `gsettings-desktop-schemas`, wrapped natively via GTK/GLib in
`crates/asusius-gui/src/pages/gestures.rs`):

| Control | Key | Values |
| --- | --- | --- |
| Touchpad (switch) | `send-events` | `enabled`, `disabled`, `disabled-on-external-mouse` |
| Turn off when a mouse is connected | `send-events` | sets `disabled-on-external-mouse` |
| Tap to click | `tap-to-click` | boolean |
| Natural scrolling | `natural-scroll` | boolean |
| Pointer speed | `speed` | −1.0 to 1.0 slider (`Slower` / `Default` / `Faster`), written 700 ms after settling |
| Click method | `click-method` | the schema's own enum (default, none, areas, fingers on GNOME 46) |

The choices are read from the installed schema rather than hardcoded, so the click-method
dropdown follows whatever the desktop allows. If the schema cannot be read, the touchpad
rows are disabled and the page explains why instead.

Gesture bindings live in the extension's `org.gnome.shell.extensions.asusius-quick`
schema. Enable gestures in **Touchpad & gestures**, then choose the actions you want.
The extension defaults to off, and the bindings default to None.

| Gesture | Setting | Tier / Source | Notes |
| --- | --- | --- | --- |
| Three fingers down | `gesture-swipe3-down` | Tier 1 (Mutter) | Desktop only; Show desktop drags windows smoothly |
| Three fingers up | Paired with Show desktop | Tier 1 (Mutter) | Restore tucked windows, or open GNOME Overview |
| Three fingers left / right | `gesture-swipe3-left`, `gesture-swipe3-right` | Tier 1 (Mutter) | App switch drags or custom action |
| Four fingers up / down / left / right | `gesture-swipe4-up`, `gesture-swipe4-down`, `gesture-swipe4-left`, `gesture-swipe4-right` | Tier 1 (Mutter) | Volume, brightness, and keyboard brightness step continuously during travel |
| Four fingers tapped | `gesture-hold4` | Tier 2 (`asusiusd` `evdev`) + Tier 1 fallback | Instant release detection via `/dev/input/eventN` when readable; falls back to Mutter `TOUCHPAD_HOLD` (450 ms) |
| Four fingers double-tapped | `gesture-tap4-double` | Tier 2 (`asusiusd` `evdev`) + Tier 1 fallback | Two quick 4-finger taps within `260 ms` (delays single tap briefly when bound) |
| Pinch in / out | `gesture-pinch-in`, `gesture-pinch-out` | Tier 1 (Mutter) | Reads `get_gesture_pinch_scale()` |
| Rotate clockwise / counter-clockwise | `gesture-rotate-cw`, `gesture-rotate-ccw` | Tier 1 (Mutter) | Reads `get_gesture_pinch_angle_delta()`; stepped volume/brightness fires every `15°`, discrete at `25°` |
| Five-finger tap | `gesture-tap5` | Tier 2 (`asusiusd` `evdev`) | Requires `asusiusd` read access to the touchpad (`input` group) |
| Five-finger swipe up / down / left / right | `gesture-swipe5-up`, `gesture-swipe5-down`, `gesture-swipe5-left`, `gesture-swipe5-right` | Tier 2 (`asusiusd` `evdev`) | Requires `asusiusd` read access to the touchpad |
| Five-finger pinch in / out | `gesture-pinch5-in`, `gesture-pinch5-out` | Tier 2 (`asusiusd` `evdev`) | Requires `asusiusd` read access to the touchpad |

**Show desktop** tucks windows toward the bottom centre of each monitor as your
fingers move. An up swipe brings them back along the same path and refocuses the
previous window. A second down swipe keeps the desktop visible. An incomplete swipe
settles back to where it began. Only windows hidden by Show desktop are restored.
Switching workspaces resets the gesture and restores the previous workspace's windows
in the background. App switching previews the next or previous application on the
focused monitor and active workspace, with one window per app.

The extension uses a Clutter event filter to route configured swipes before GNOME's
workspace and overview handlers. With no tucked windows, three fingers up opens
GNOME Overview.
Once it opens, GNOME handles its own navigation. Entering it resets any gesture
transforms so the overview can lay out the previews using the original geometry.

The preview moves the existing compositor actors. Release uses a short ease-out
transition, and GNOME's reduced-motion setting makes the committed action immediate.
Volume changes in steps during travel through GNOME's media keys. A four-finger tap —
four fingers down and lifted again within 450 ms, without moving — triggers play/pause.
Moving into a swipe, changing the finger count, or resting past the window cancels it:
the window is timed by the extension, because Mutter reports the contact as a hold, not
a tap. Next and previous song ride the same media keys, so any player exposing media
keys (playerctl, GNOME's MPRIS handling) responds to them.

Other bindings include Overview, App grid, Switch window, Previous or Next workspace,
Launch an app, Volume up/down/mute, **Pause media, or mute** (pauses an active MPRIS player, or
resumes one paused within the last 5 minutes, otherwise toggles system mute), Microphone mute,
Screen brightness up/down, Keyboard brightness up/down, Cycle power profile, and Next or Previous
song. Use **App to launch** to choose the target for the launch-app action.

### Tier 2 passive `evdev` observer (`asusiusd`)

When `asusiusd` can read the laptop's pointer multitouch touchpad under `/dev/input/eventN`
(normally via membership in the `input` group), it runs a passive, read-only, epoll-driven MT
Protocol B recognizer (`O_NONBLOCK`, zero `EVIOCGRAB`, zero extra OS threads, `0.00%` idle CPU).
It ignores 1–3 finger contacts and 4-finger swipes so `libinput` and Mutter remain completely
unaffected, and broadcasts `touchpad_gesture` events over `ipc.sock` to the shell extension only
when gestures are enabled:

- Instant **4-finger tap** (`tap4`, deduplicated against Mutter `TOUCHPAD_HOLD` within `500 ms`)
- **4-finger double-tap** (`tap4-double`)
- **5-finger tap**, **5-finger swipes** (4 directions), and **5-finger pinch in/out**

The extension connects to `ipc.sock` lazily only while `gesture-enabled` is `true` and tears down
the socket cleanly when disabled. If `/dev/input/eventN` is not readable, `asusiusd` exits the
observer quietly and the extension continues using all Tier 1 Mutter gestures.
The installed schema supplies the available choices, including when an older version
of the extension is present.

The page writes both schemas directly through `gio::Settings` (`crates/asusius-gui/src/pages/gestures.rs`).

## What needs the extension installed

`install.sh` copies the extension to `~/.local/share/gnome-shell/extensions/` and compiles
its schema in place (`glib-compile-schemas`), so install.sh is what makes the bindings
reachable; then `gnome-extensions enable asusius-quick@hamza-gouda` (GNOME Shell 45–49,
Wayland). The page chains the extension's schema directory onto the default schema source,
so it can tell you which state you are in: the **Shell extension** row reads Installed or
Not installed, and without the extension the gesture rows are replaced by a note to run
install.sh and enable the extension. The touchpad half needs nothing beyond a normal GNOME
install.

## Testing

From the repository root:

    gjs -m tests/test_gestures.js                                # decision maths, schema, watcher
    gjs -m tests/test_desktop_drag.js
    gjs -m tests/test_app_drag.js
    gjs -m tests/test_gesture_session.js

Pinch reads `Clutter.Event.get_gesture_pinch_scale()` (1.0 at BEGIN), not motion deltas;
see the [Mutter API documentation](https://gnome.pages.gitlab.gnome.org/mutter/clutter/method.Event.get_gesture_pinch_scale.html).

The gjs tests load `gesture_logic.js` and `gestures.js` outside the shell — the watcher
runs against a fake stage and fake events, and the Clutter constants are checked against
the real typelib when `GI_TYPELIB_PATH` exposes it, otherwise mutter 46's verified values
stand in.

## Limitations (honest)

- A configured three-finger horizontal binding takes priority over GNOME's workspace
  swipe. Leave it set to None to keep GNOME's workspace switching in that direction.
- The playback binding (`gesture-hold4`) fires instantaneously via `asusiusd` passive `evdev`
  when `/dev/input/eventN` is readable; otherwise it falls back to Mutter `TOUCHPAD_HOLD` (lift
  within `450 ms` without movement). Five-finger gestures require `input` group read access.
- Bindings apply live only while the extension is enabled — it is the extension that reads
  them per gesture. With the extension off or not installed nothing listens, and after
  installing it on Wayland a log-out and log-in is needed before it can be enabled.
- Wayland only; hardware-tested on GNOME Shell 46 with runtime feature detection targeting GNOME Shell 45–49; X11 sessions are untested.
- Tested on one machine only (ASUS TUF F16 FX608JHR, Ubuntu 24.04).
