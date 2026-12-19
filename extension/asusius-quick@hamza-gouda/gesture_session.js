// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

import {
    PHASE_BEGIN, PHASE_UPDATE, PHASE_END, SWIPE_DISTANCE, DOMINANCE,
    PINCH_ROTATE_SCALE_MAX, resolveAction,
} from './gesture_logic.js';

const LOCK_DISTANCE = 10;
const GNOME_THRESHOLD_DISTANCE = 16;
const DESKTOP_DISTANCE = 200;
const APP_DISTANCE = 280;
const VOLUME_DISTANCE = 28;
const TAP_WINDOW_MS = 450;
export const ROTATE_STEP_DEG = 15;
export const TAP4_DEDUP_MS = 500;
export const DOUBLE_TAP_MS = 260;
export const STEPPED_ACTIONS = new Set([
    'volume-up', 'volume-down',
    'brightness-up', 'brightness-down',
    'kbd-brightness-up', 'kbd-brightness-down',
]);
const DRAG_ACTIONS = new Set(['show-desktop', 'prev-window', 'next-window']);
const clamp = (value, min, max) => Math.min(max, Math.max(min, value));
const elapsed = (now, before) => (now - before) >>> 0;

/** A captured swipe/pinch keeps its direction and owner until release or cancellation. */
export class GestureSession {
    constructor(settings, actions, input, timers = {}) {
        this._settings = settings;
        this._actions = actions;
        this._input = input;
        this._schedule = timers.schedule ?? ((ms, fn) => setTimeout(fn, ms));
        this._cancelTimer = timers.cancelTimer ?? (id => clearTimeout(id));
        this._swipe = null;
        this._pinch = null;
        this._hold = null;
        this._holdStarted = 0;
        this._lastTap4Source = null;
        this._lastTap4At = 0;
        this._pendingTap4Timer = null;
    }

    cancel() {
        this._hold = null;
        this._pinch = null;
        if (this._pendingTap4Timer !== null) {
            this._cancelTimer(this._pendingTap4Timer);
            this._pendingTap4Timer = null;
        }
        const swipe = this._swipe;
        this._swipe = null;
        if (!swipe)
            return;
        swipe.drag?.end(false, false);
    }

    _actionAllowed(action) {
        if (DRAG_ACTIONS.has(action))
            return this._input.dragAllowed();
        return this._input.mediaAllowed();
    }

    _triggerTap4() {
        const doubleAction = resolveAction(this._settings, 'tap4-double');
        const singleAction = resolveAction(this._settings, 'hold4');
        if (!doubleAction) {
            if (singleAction && this._actionAllowed(singleAction))
                this._actions[singleAction]?.();
            return;
        }
        if (this._pendingTap4Timer !== null) {
            this._cancelTimer(this._pendingTap4Timer);
            this._pendingTap4Timer = null;
            if (this._actionAllowed(doubleAction))
                this._actions[doubleAction]?.();
            return;
        }
        this._pendingTap4Timer = this._schedule(DOUBLE_TAP_MS, () => {
            this._pendingTap4Timer = null;
            if (singleAction && this._actionAllowed(singleAction))
                this._actions[singleAction]?.();
        });
    }

    /**
     * A four-finger tap via Mutter TOUCHPAD_HOLD: fires when HOLD ENDS within
     * TAP_WINDOW_MS with no movement. Deduplicated against faster evdev tap4.
     */
    hold(phase, fingers, time) {
        if (phase === PHASE_BEGIN) {
            const action = fingers === 4
                ? (resolveAction(this._settings, 'hold4') || resolveAction(this._settings, 'tap4-double'))
                : null;
            this._hold = action && this._actionAllowed(action) ? action : null;
            this._holdStarted = time;
            return this._hold !== null;
        }
        const action = this._hold;
        this._hold = null;
        if (!action)
            return false;
        const duration = elapsed(time, this._holdStarted);
        if (phase === PHASE_END && fingers === 4 && duration <= TAP_WINDOW_MS
            && this._actionAllowed(action)) {
            if (this._lastTap4Source === 'evdev' && elapsed(time, this._lastTap4At) <= TAP4_DEDUP_MS)
                return true;
            this._lastTap4Source = 'hold';
            this._lastTap4At = time;
            this._triggerTap4();
        }
        return true;
    }

    /** Handle a gesture emitted by asusiusd's passive evdev touchpad observer. */
    evdevGesture(gesture, time) {
        if (gesture === 'tap4') {
            if (this._lastTap4Source === 'hold' && elapsed(time, this._lastTap4At) <= TAP4_DEDUP_MS)
                return false;
            const single = resolveAction(this._settings, 'hold4');
            const dbl = resolveAction(this._settings, 'tap4-double');
            if (!single && !dbl)
                return false;
            this._lastTap4Source = 'evdev';
            this._lastTap4At = time;
            this._triggerTap4();
            return true;
        }
        const action = resolveAction(this._settings, gesture);
        if (!action || !this._actionAllowed(action))
            return false;
        this._actions[action]?.();
        return true;
    }

    /** Capture continuous stepped rotation when rotate-cw/ccw maps to a stepped action. */
    pinch(phase, fingers, angleDelta, scale, time) {
        void fingers;
        void time;
        if (phase === PHASE_BEGIN) {
            this.cancel();
            const cw = resolveAction(this._settings, 'rotate-cw');
            const ccw = resolveAction(this._settings, 'rotate-ccw');
            if (!this._input.mediaAllowed() || (!STEPPED_ACTIONS.has(cw) && !STEPPED_ACTIONS.has(ccw))) {
                this._pinch = null;
                return false;
            }
            this._pinch = {cw, ccw, angle: 0, steps: 0, active: false};
            return false;
        }
        const p = this._pinch;
        if (!p)
            return false;
        if (!this._input.mediaAllowed()) {
            const owned = p.active;
            this._pinch = null;
            return owned;
        }
        if (phase !== PHASE_UPDATE) {
            const owned = p.active;
            this._pinch = null;
            return owned;
        }
        const scaleDelta = Number.isFinite(scale) && scale > 0 ? Math.abs(scale - 1.0) : 0;
        if (!p.active && scaleDelta >= PINCH_ROTATE_SCALE_MAX) {
            // Clearly a pinch zoom, release cleanly to tracker.
            this._pinch = null;
            return false;
        }
        if (Number.isFinite(angleDelta))
            p.angle += angleDelta;
        if (!p.active) {
            if (Math.abs(p.angle) < ROTATE_STEP_DEG)
                return false;
            p.active = true;
        }
        const steps = clamp(Math.trunc(p.angle / ROTATE_STEP_DEG), -20, 20);
        const delta = clamp(steps - p.steps, -4, 4);
        p.steps = steps;
        const action = delta > 0 ? p.cw : p.ccw;
        if (delta !== 0 && STEPPED_ACTIONS.has(action)) {
            for (let step = 0; step < Math.abs(delta); step++)
                this._actions[action]?.();
        }
        return true;
    }

    swipe(phase, fingers, dx, dy, time) {
        if (phase === PHASE_BEGIN) {
            this.cancel();
            if (fingers !== 3 && fingers !== 4)
                return false;
            const dirs = fingers === 3 ? ['left', 'right', 'down'] : ['up', 'down', 'left', 'right'];
            const bindings = Object.fromEntries(dirs.map(direction =>
                [direction, resolveAction(this._settings, `swipe${fingers}-${direction}`)]));
            if (fingers === 3) {
                if (!Object.values(bindings).some(Boolean) || !this._input.dragAllowed())
                    return false;
            } else if (!this._input.mediaAllowed() || !Object.values(bindings).some(
                action => STEPPED_ACTIONS.has(action))) {
                return false;
            }
            this._swipe = {fingers, bindings, dx: 0, dy: 0, progress: 0,
                velocity: 0, time, volumeSteps: 0};
            return false; // let native handlers reset their state at BEGIN
        }

        const swipe = this._swipe;
        if (!swipe)
            return false;
        if (swipe.fingers !== fingers
            || !(fingers === 3 ? this._input.dragAllowed() : this._input.mediaAllowed())) {
            const owned = Boolean(swipe.direction);
            this.cancel();
            return owned;
        }
        if (phase !== PHASE_UPDATE) {
            this._swipe = null;
            if (!swipe.direction)
                return false; // never locked a direction: release cleanly to native/tracker
            const commit = phase === PHASE_END && (
                swipe.progress >= 0.35 ||
                (swipe.progress >= 0.12 && swipe.velocity >= 0.45 && elapsed(time, swipe.time) <= 100));
            if (swipe.drag)
                swipe.drag.end(commit);
            else if (phase === PHASE_END && fingers === 3 && swipe.action) {
                const horizontal = swipe.direction === 'left' || swipe.direction === 'right';
                const primary = Math.abs(horizontal ? swipe.dx : swipe.dy);
                const cross = Math.abs(horizontal ? swipe.dy : swipe.dx);
                if (primary >= SWIPE_DISTANCE && primary >= DOMINANCE * cross && swipe.progress > 0)
                    this._actions[swipe.action]?.();
            }
            return true;
        }

        swipe.dx += dx;
        swipe.dy += dy;
        if (!swipe.direction) {
            const x = Math.abs(swipe.dx), y = Math.abs(swipe.dy);
            // Propagate pre-lock motion so GNOME's TouchpadSwipeGesture keeps initial
            // deltas instead of starving on 45-degree diagonals or short workspace moves.
            if (Math.max(x, y) < LOCK_DISTANCE)
                return false;
            if (Math.max(x, y) < 1.25 * Math.min(x, y)) {
                if (Math.hypot(x, y) >= GNOME_THRESHOLD_DISTANCE)
                    this._swipe = null;
                return false;
            }
            swipe.direction = x > y ? (swipe.dx < 0 ? 'left' : 'right')
                : (swipe.dy < 0 ? 'up' : 'down');
            const desktopSwipe = fingers === 3 && swipe.bindings.down === 'show-desktop' &&
                (swipe.direction === 'up' || swipe.direction === 'down');
            swipe.action = desktopSwipe ? null : swipe.bindings[swipe.direction];
            if (desktopSwipe) {
                this._input.apps.cancel();
                if (this._input.desktop.begin(swipe.direction === 'up'))
                    swipe.drag = this._input.desktop;
            }
            // Release unbound directions to GNOME. Only 'up' resets tucked desktop previews
            // for Overview; horizontal workspace swipes must leave tucked windows alone.
            if (fingers === 3 && !swipe.action && !swipe.drag &&
                    !(desktopSwipe && swipe.direction === 'down')) {
                this._swipe = null;
                if (swipe.direction === 'up')
                    this._input.prepareOverview();
                return false;
            }
            if (fingers === 4 && !STEPPED_ACTIONS.has(swipe.action)) {
                this._swipe = null;
                return false;
            }
            if (['prev-window', 'next-window'].includes(swipe.action)) {
                this._input.desktop.restore();
                this._input.apps.cancel();
                swipe.drag = this._input.apps;
                swipe.drag.begin(swipe.action === 'next-window' ? 1 : -1);
            }
        }

        if (fingers === 4) {
            const horizontal = swipe.direction === 'left' || swipe.direction === 'right';
            const axisTravel = horizontal ? swipe.dx : swipe.dy;
            const steps = clamp(Math.trunc(axisTravel / VOLUME_DISTANCE), -20, 20);
            const delta = clamp(steps - swipe.volumeSteps, -4, 4);
            swipe.volumeSteps = steps;
            const negDir = horizontal ? 'left' : 'up';
            const posDir = horizontal ? 'right' : 'down';
            const action = swipe.bindings[delta < 0 ? negDir : posDir];
            if (delta !== 0 && STEPPED_ACTIONS.has(action)) {
                for (let step = 0; step < Math.abs(delta); step++)
                    this._actions[action]?.();
            }
            return true;
        }

        const horizontal = swipe.direction === 'left' || swipe.direction === 'right';
        const sign = swipe.direction === 'left' || swipe.direction === 'up' ? -1 : 1;
        swipe.progress = clamp(sign * (horizontal ? swipe.dx : swipe.dy)
            / (horizontal ? APP_DISTANCE : DESKTOP_DISTANCE), 0, 1);
        swipe.velocity = sign * (horizontal ? dx : dy) / Math.max(1, elapsed(time, swipe.time));
        swipe.time = time;
        swipe.drag?.update(swipe.progress);
        return true;
    }
}
