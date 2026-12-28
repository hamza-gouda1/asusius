// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';
import St from 'gi://St';

import {DesktopDrag} from './drag_desktop.js';
import {AppDrag} from './drag_switcher.js';
import {decidePauseOrMute} from './gesture_logic.js';

const MEDIA_KEYS = {
    'volume-up': Clutter.KEY_AudioRaiseVolume,
    'volume-down': Clutter.KEY_AudioLowerVolume,
    'volume-mute': Clutter.KEY_AudioMute,
    'mic-mute': Clutter.KEY_AudioMicMute,
    'brightness-up': Clutter.KEY_MonBrightnessUp,
    'brightness-down': Clutter.KEY_MonBrightnessDown,
    'kbd-brightness-up': Clutter.KEY_KbdBrightnessUp,
    'kbd-brightness-down': Clutter.KEY_KbdBrightnessDown,
    'play-pause': Clutter.KEY_AudioPlay,
    'media-next': Clutter.KEY_AudioNext,
    'media-prev': Clutter.KEY_AudioPrev,
};

/** Bind pure gesture state to the existing Shell actors and input devices. */
export function createGestureInput(main, options = {}) {
    const focus = () => global.display.focus_window;
    const actor = window => window.get_compositor_private();
    const windows = () => global.workspace_manager.get_active_workspace().list_windows();
    const switchable = new Set([Meta.WindowType.NORMAL, Meta.WindowType.DIALOG, Meta.WindowType.MODAL_DIALOG]);
    const eligible = window => switchable.has(window.get_window_type()) && !window.skip_taskbar;
    const activeMonitorIndex = () => focus()?.get_monitor() ?? main.layoutManager.primaryIndex;
    const monitor = () => main.layoutManager.monitors[activeMonitorIndex()] ?? main.layoutManager.primaryMonitor;
    const tracker = Shell.WindowTracker.get_default();
    const appWindows = () => {
        const focused = focus();
        const activeMonitor = activeMonitorIndex();
        const byApp = new Map();
        for (const window of windows().sort((a, b) => a.get_stable_sequence() - b.get_stable_sequence())) {
            if (!eligible(window) || window.get_monitor() !== activeMonitor)
                continue;
            const app = tracker.get_window_app(window)?.get_id() ?? window;
            if (window === focused || !byApp.has(app))
                byApp.set(app, window);
        }
        return [...byApp.values()];
    };
    const shared = {
        focus,
        actor,
        activate: window => main.activateWindow(window, global.get_current_time()),
        animationsEnabled: () => St.Settings.get().enable_animations,
        skipEffect: windowActor => main.wm?.skipNextEffect?.(windowActor),
        // Always use onStopped (runs on interruption as well as completion) so interrupted eases cannot wedge drags.
        settle: (windowActor, properties, done) => windowActor.ease({...properties,
            mode: Clutter.AnimationMode.EASE_OUT_CUBIC, onStopped: done}),
    };
    const desktop = new DesktopDrag({...shared, windows,
        eligible: window => eligible(window) && window.can_minimize() && !window.is_on_all_workspaces(),
        tuckOffset: (window, windowActor) => {
            const box = main.layoutManager.monitors[window.get_monitor()] ?? main.layoutManager.primaryMonitor;
            const [px, py] = windowActor.get_pivot_point();
            return {
                x: box.x + box.width / 2 - (windowActor.x + windowActor.translation_x + px * windowActor.width),
                y: box.y + box.height - 48 - (windowActor.y + windowActor.translation_y + py * windowActor.height),
            };
        },
    });
    const group = global.window_group;
    const clipActors = (...actors) => {
        const monitors = main.layoutManager.monitors;
        const box = monitors.length > 1 ? monitor() : null;
        if (!box)
            return null;
        const tracked = actors.map(winActor => {
            const hadClip = winActor.has_clip?.() ?? false;
            const clip = hadClip ? winActor.get_clip() : null;
            const rect = Array.isArray(clip) && clip.length === 4 ? clip : null;
            const sync = () => {
                const sx = winActor.scale_x || 1;
                const sy = winActor.scale_y || 1;
                const tx = winActor.translation_x || 0;
                const ty = winActor.translation_y || 0;
                let x1 = (box.x - (winActor.x + tx)) / sx;
                let y1 = (box.y - (winActor.y + ty)) / sy;
                let x2 = x1 + box.width / sx;
                let y2 = y1 + box.height / sy;
                if (rect) {
                    x1 = Math.max(x1, rect[0]);
                    y1 = Math.max(y1, rect[1]);
                    x2 = Math.min(x2, rect[0] + rect[2]);
                    y2 = Math.min(y2, rect[1] + rect[3]);
                }
                winActor.set_clip(x1, y1, Math.max(0, x2 - x1), Math.max(0, y2 - y1));
            };
            const sig = winActor.connect('notify::translation-x', sync);
            sync();
            return {winActor, hadClip, rect, sig};
        });
        return goneActor => {
            for (const {winActor, hadClip, rect, sig} of tracked) {
                if (winActor === goneActor)
                    continue;
                winActor.disconnect(sig);
                if (hadClip && rect)
                    winActor.set_clip(...rect);
                else
                    winActor.remove_clip();
            }
        };
    };
    const apps = new AppDrag({...shared,
        windows: appWindows,
        width: () => monitor()?.width ?? global.stage?.width ?? global.screen_width,
        stack: () => group.get_children(),
        raise: windowActor => group.set_child_above_sibling(windowActor, null),
        clipActors,
        restoreStack: order => {
            const current = group.get_children();
            const currentSet = new Set(current);
            const orderSet = new Set(order);
            for (const windowActor of order) {
                if (currentSet.has(windowActor))
                    group.set_child_above_sibling(windowActor, null);
            }
            // Keep any windows created mid-drag on top instead of burying them.
            for (const windowActor of current) {
                if (!orderSet.has(windowActor))
                    group.set_child_above_sibling(windowActor, null);
            }
        },
    });

    const prepareOverview = () => {
        apps.cancel();
        desktop.restore(false);
    };
    let keyboard = null;
    let lastMediaMode = null;
    let lastMediaAt = 0;
    let destroyed = false;
    const cancellable = new Gio.Cancellable();
    const emitMedia = action => {
        if (destroyed)
            return;
        const key = MEDIA_KEYS[action];
        if (!key)
            return;
        try {
            const backend = global.stage?.get_context?.()?.get_backend?.()
                ?? Clutter.get_default_backend();
            keyboard ??= backend.get_default_seat()
                .create_virtual_device(Clutter.InputDeviceType.KEYBOARD_DEVICE);
            const now = GLib.get_monotonic_time();
            keyboard.notify_keyval(now, key, Clutter.KeyState.PRESSED);
            keyboard.notify_keyval(now, key, Clutter.KeyState.RELEASED);
        } catch {
            keyboard = null;
        }
    };
    const pauseOrMute = () => {
        if (destroyed)
            return;
        const bus = Gio.DBus.session;
        const nowMs = Math.floor(GLib.get_monotonic_time() / 1000);
        bus.call(
            'org.freedesktop.DBus',
            '/org/freedesktop/DBus',
            'org.freedesktop.DBus',
            'ListNames',
            null,
            null,
            Gio.DBusCallFlags.NONE,
            1000,
            cancellable,
            (conn, res) => {
                if (destroyed || cancellable.is_cancelled())
                    return;
                let names = [];
                try {
                    const reply = conn.call_finish(res);
                    const all = reply.get_child_value(0).deep_unpack();
                    names = all.filter(n => n.startsWith('org.mpris.MediaPlayer2.'));
                } catch {
                    if (destroyed || cancellable.is_cancelled())
                        return;
                    emitMedia('volume-mute');
                    lastMediaMode = 'mute';
                    lastMediaAt = nowMs;
                    return;
                }
                if (!names.length) {
                    const d = decidePauseOrMute([], lastMediaMode, nowMs - lastMediaAt);
                    lastMediaMode = d.nextMode;
                    lastMediaAt = nowMs;
                    emitMedia(d.key);
                    return;
                }
                let remaining = names.length;
                const statuses = [];
                for (const name of names) {
                    bus.call(
                        name,
                        '/org/mpris/MediaPlayer2',
                        'org.freedesktop.DBus.Properties',
                        'Get',
                        new GLib.Variant('(ss)', ['org.mpris.MediaPlayer2.Player', 'PlaybackStatus']),
                        null,
                        Gio.DBusCallFlags.NONE,
                        500,
                        cancellable,
                        (c2, r2) => {
                            if (destroyed || cancellable.is_cancelled())
                                return;
                            try {
                                const val = c2.call_finish(r2).get_child_value(0).unpack().unpack();
                                if (typeof val === 'string')
                                    statuses.push(val);
                            } catch {
                                if (destroyed || cancellable.is_cancelled())
                                    return;
                                // ignore unresponsive player
                            }
                            remaining--;
                            if (remaining === 0) {
                                const curMs = Math.floor(GLib.get_monotonic_time() / 1000);
                                const d = decidePauseOrMute(statuses, lastMediaMode, curMs - lastMediaAt);
                                lastMediaMode = d.nextMode;
                                lastMediaAt = curMs;
                                emitMedia(d.key);
                            }
                        },
                    );
                }
            },
        );
    };
    return {
        desktop,
        apps,
        prepareOverview,
        dragAllowed: () => main.actionMode === Shell.ActionMode.NORMAL &&
            !main.overview.visible && !main.overview.animationInProgress,
        actionAllowed: () => !!(main.actionMode & (Shell.ActionMode.NORMAL | Shell.ActionMode.OVERVIEW)),
        mediaAllowed: () => !!(main.actionMode & (Shell.ActionMode.NORMAL | Shell.ActionMode.OVERVIEW)),
        switchApp: step => {
            desktop.restore();
            apps.cancel();
            if (apps.begin(step))
                apps.end(true);
        },
        media: emitMedia,
        pauseOrMute,
        cycleProfile: options.cycleProfile ?? (() => {}),
        destroy: () => {
            destroyed = true;
            cancellable.cancel();
            keyboard = null;
        },
    };
}
