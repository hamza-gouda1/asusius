// Copyright (C) Hamza Gouda
// SPDX-License-Identifier: GPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Hamza Gouda
//
// Performance profile toggle (Quiet / Balanced / Performance) in Quick Settings,
// an OSD naming the new profile whenever it changes outside the menu too
// (e.g. Fn+F5), and optional touchpad gestures bound in the settings. Uses
// power-profiles-daemon (kernel platform_profile) with optional asusd fallback.

import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import Gio from 'gi://Gio';
import Clutter from 'gi://Clutter';
import Meta from 'gi://Meta';

import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import {QuickMenuToggle, SystemIndicator} from 'resource:///org/gnome/shell/ui/quickSettings.js';

import {
    AsusdProfileSource, CardwireGpuSource, PpdProfileSource, SysfsGpuSource,
} from './dbus.js';
import {GestureWatcher, shellActions} from './gestures.js';
import {createGestureInput} from './gesture_input.js';
import {createDaemonIpcSource} from './ipc.js';
import {
    GpuModeModel, ICONS, LABELS, PROFILES, ProfileAnnouncer, ProfileModel, cardwireModeName,
    chargeLabel, gpuModeName, isToggleActive, pickToggleTarget, subtitleFor,
} from './profiles.js';

const APP_DESKTOP_ID = 'io.github.hamzagouda.Asusius.desktop';
const APP_SYMBOLIC_ICON = 'io.github.hamzagouda.Asusius-symbolic';


/**
 * Hide one stock Quick Settings toggle while active and restore it cleanly on
 * disable or when the setting/precondition flips off. Null-guarded against Shell
 * versions or panels that omit or replace the target item.
 */
class QuickTileHider {
    constructor({settings, key, findToggle, shouldHide = () => true, restoreVisibility}) {
        this._settings = settings;
        this._key = key;
        this._findToggle = findToggle;
        this._shouldHide = shouldHide;
        this._restoreVisibility = restoreVisibility;
        this._quickSettings = Main.panel?.statusArea?.quickSettings ?? null;
        this._toggle = null;
        this._hideIdleId = 0;
        this._visibilityId = 0;
        this._destroyId = 0;
        this._settingsId = 0;
        this._indicatorAddedId = 0;
        this._destroyed = false;
    }

    enable() {
        this._settingsId = this._settings.connect(`changed::${this._key}`, () => this.sync());
        this._watchIndicators();
        this.sync();
    }

    _watchIndicators() {
        if (this._destroyed || this._toggle || this._indicatorAddedId)
            return;
        const indicators = this._quickSettings?._indicators;
        if (indicators) {
            const sig = GObject.signal_lookup('child-added', indicators.constructor.$gtype)
                ? 'child-added'
                : 'actor-added';
            this._indicatorAddedId = indicators.connect(sig, () => this.sync());
        }
    }

    _unwatchIndicators() {
        if (this._indicatorAddedId) {
            this._quickSettings?._indicators?.disconnect(this._indicatorAddedId);
            this._indicatorAddedId = 0;
        }
    }

    sync() {
        if (this._destroyed)
            return;
        if (!this._settings.get_boolean(this._key) || !this._shouldHide()) {
            this._restore();
            return;
        }

        if (this._toggle) {
            if (this._toggle.visible)
                this._toggle.hide();
            return;
        }

        const toggle = this._quickSettings ? this._findToggle(this._quickSettings) : null;
        if (!toggle) {
            this._watchIndicators();
            return;
        }

        this._unwatchIndicators();
        this._toggle = toggle;
        this._visibilityId = toggle.connect('notify::visible', () => {
            if (!toggle.visible || this._hideIdleId || this._toggle !== toggle)
                return;

            // Let GNOME finish syncing before hiding the tile again.
            this._hideIdleId = GLib.idle_add(GLib.PRIORITY_HIGH_IDLE, () => {
                this._hideIdleId = 0;
                if (!this._destroyed && this._toggle === toggle)
                    toggle.hide();
                return GLib.SOURCE_REMOVE;
            });
            GLib.Source.set_name_by_id(this._hideIdleId, '[asusius-quick] hide stock tile');
        });
        this._destroyId = toggle.connect('destroy', () => this._onToggleDestroyed());
        toggle.hide();
    }

    _onToggleDestroyed() {
        if (this._hideIdleId) {
            GLib.Source.remove(this._hideIdleId);
            this._hideIdleId = 0;
        }
        this._visibilityId = 0;
        this._destroyId = 0;
        this._toggle = null;
        if (!this._destroyed)
            this._watchIndicators();
    }

    _restore() {
        if (!this._toggle)
            return;

        if (this._hideIdleId) {
            GLib.Source.remove(this._hideIdleId);
            this._hideIdleId = 0;
        }
        const toggle = this._toggle;
        this._toggle = null;
        if (this._visibilityId)
            toggle.disconnect(this._visibilityId);
        if (this._destroyId)
            toggle.disconnect(this._destroyId);
        this._visibilityId = 0;
        this._destroyId = 0;
        this._restoreVisibility(toggle);
        if (!this._destroyed)
            this._watchIndicators();
    }

    destroy() {
        this._destroyed = true;
        this._unwatchIndicators();
        if (this._settingsId) {
            this._settings.disconnect(this._settingsId);
            this._settingsId = 0;
        }
        this._restore();
        this._settings = null;
        this._quickSettings = null;
    }
}

const ProfileToggle = GObject.registerClass(
class AsusiusProfileToggle extends QuickMenuToggle {
    _init(model, asusd, gpu, announcer, daemonFallback = null) {
        super._init({
            title: 'Performance',
            iconName: ICONS.balanced,
            toggleMode: false,
        });
        this._model = model;
        this._asusd = asusd;
        this._gpu = gpu;
        this._announcer = announcer;
        this._daemonFallback = daemonFallback;
        this._items = new Map();

        this.menu.setHeader(
            Gio.ThemedIcon.new_from_names([APP_SYMBOLIC_ICON, ICONS.balanced]),
            'Performance', 'ASUS platform profile');

        this._profileSection = new PopupMenu.PopupMenuSection();
        this.menu.addMenuItem(this._profileSection);
        for (const profile of PROFILES) {
            const item = new PopupMenu.PopupImageMenuItem(LABELS[profile], ICONS[profile]);
            item.connect('activate', () => this._choose(profile));
            this._items.set(profile, item);
            this._profileSection.addMenuItem(item);
        }

        this._infoSeparator = new PopupMenu.PopupSeparatorMenuItem();
        this.menu.addMenuItem(this._infoSeparator);
        this._gpuItem = new PopupMenu.PopupMenuItem('', {reactive: false, can_focus: false});
        this._chargeItem = new PopupMenu.PopupMenuItem('', {reactive: false, can_focus: false});
        this.menu.addMenuItem(this._gpuItem);
        this.menu.addMenuItem(this._chargeItem);

        this.menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());
        const open = new PopupMenu.PopupImageMenuItem('Open Asusius',
            Gio.ThemedIcon.new_from_names([APP_SYMBOLIC_ICON, 'preferences-system-symbolic']));
        open.connect('activate', () => this._openApp());
        this.menu.addMenuItem(open);

        this.connect('clicked', () => {
            const want = pickToggleTarget(this._model.profile, this._model.choices);
            if (want)
                this._choose(want);
            else
                this.sync();
        });

        this._ids = [
            [this._model, this._model.connect(() => this.sync())],
            [this._asusd, this._asusd.connect(() => this.sync())],
            [this._gpu, this._gpu.connect(() => this.sync())],
        ];
        if (this._daemonFallback)
            this._ids.push([this._daemonFallback, this._daemonFallback.connect(() => this.sync())]);
        this._menuOpenId = this.menu.connect('open-state-changed', (_m, open) => {
            if (!open)
                return;
            this._daemonFallback?.refreshFallback();
            this._gpu?.refresh?.();
        });
        this.sync();
    }

    _choose(profile) {
        if (!this._model.choices.includes(profile)) {
            this.sync();
            return;
        }
        this._announcer?.suppress(profile);
        this._model.set(profile, err => {
            if (err) {
                this._announcer?.clearSuppression();
                this.sync();
                Main.notifyError('Asusius', `Could not switch profile: ${err.message}`);
            }
        });
    }

    _openApp() {
        this.menu.close();
        try {
            const info = Gio.DesktopAppInfo.new(APP_DESKTOP_ID);
            if (info)
                info.launch([], global.create_app_launch_context(0, -1));
            else
                Main.notifyError('Asusius', 'The Asusius app is not installed.');
        } catch (e) {
            Main.notifyError('Asusius', `Could not start the app: ${e.message}`);
        }
    }

    sync() {
        const profile = this._model.profile;
        const choices = this._model.choices;
        const known = !!profile;
        const hasPerf = choices.includes('performance');
        this.title = hasPerf ? 'Performance' : 'Power Mode';
        this.visible = this._model.backend !== null;
        this.checked = isToggleActive(profile, choices);
        this.subtitle = subtitleFor(profile, this._model.backend);
        this.iconName = ICONS[profile] ?? ICONS.balanced;
        this.menu.setHeader(
            Gio.ThemedIcon.new_from_names([APP_SYMBOLIC_ICON, this.iconName]),
            this.title,
            this._model.backend === 'asusd'
                ? 'Optional asusd fallback'
                : this._model.backend === 'daemon'
                    ? 'Asusius Daemon (IPC fallback)'
                    : 'Power Profiles Daemon (platform_profile)');
        for (const [name, item] of this._items) {
            item.visible = choices.includes(name);
            item.setOrnament(known && name === profile
                ? PopupMenu.Ornament.CHECK : PopupMenu.Ornament.NONE);
        }
        const gpuName = this._gpu.modeName ?? gpuModeName(this._gpu.mode);
        const gpuSuffix = gpuName && this._gpu.legacy ? ' (legacy)' : '';
        this._gpuItem.visible = !!gpuName;
        this._gpuItem.label.text = gpuName ? `GPU mode: ${gpuName}${gpuSuffix}` : '';
        const fallbackCharge = this._daemonFallback?.available ? this._daemonFallback.chargeLimit : null;
        const chargeVal = this._asusd.chargeLimit ?? fallbackCharge ?? null;
        const charge = chargeLabel(chargeVal);
        this._chargeItem.visible = !!charge;
        this._chargeItem.label.text = charge ?? '';
        this._infoSeparator.visible = !!(gpuName || charge);
    }

    destroy() {
        if (this._menuOpenId && this.menu) {
            this.menu.disconnect(this._menuOpenId);
            this._menuOpenId = 0;
        }
        for (const [obj, id] of this._ids ?? [])
            obj.disconnect(id);
        this._ids = [];
        this._announcer = null;
        this._model = null;
        this._asusd = null;
        this._gpu = null;
        this._daemonFallback = null;
        this._items?.clear();
        this.menu?.close(false);
        super.destroy();
    }
});

const ProfileIndicator = GObject.registerClass(
class AsusiusProfileIndicator extends SystemIndicator {
    _init(model, asusd, gpu, announcer, daemonFallback = null) {
        super._init();
        this._toggle = new ProfileToggle(model, asusd, gpu, announcer, daemonFallback);
        this.quickSettingsItems.push(this._toggle);
    }

    destroy() {
        this.quickSettingsItems.forEach(item => item.destroy());
        this.quickSettingsItems = [];
        super.destroy();
    }
});

export default class AsusiusQuickExtension extends Extension {
    enable() {
        try {
            // The schema id is passed explicitly: a session that cached the extension's
            // pre-gestures metadata (without "settings-schema") would otherwise hand
            // getSettings() an undefined id here.
            this._settings = this.getSettings('org.gnome.shell.extensions.asusius-quick');
            const settings = this._settings;

            this._asusd = new AsusdProfileSource();
            this._ppd = new PpdProfileSource();
            // Lazy fallback: read status.json without spinning an idle reconnect loop.
            this._daemonFallback = createDaemonIpcSource({autoConnect: false});
            this._daemonFallback.refreshFallback();
            this._sysfsGpu = new SysfsGpuSource();
            this._gpu = new GpuModeModel([
                {name: 'cardwire', source: new CardwireGpuSource(), labelFn: cardwireModeName},
                {name: 'sysfs', source: this._sysfsGpu, labelFn: gpuModeName},
            ]);
            this._model = new ProfileModel([
                {name: 'ppd', source: this._ppd},
                {name: 'asusd', source: this._asusd},
                {name: 'daemon', source: this._daemonFallback},
            ]);
            // GNOME shows nothing when Fn+F5 or another app switches the
            // profile: show the new one in an OSD, like the volume keys do.
            this._announcer = new ProfileAnnouncer(this._model, {
                schedule: (ms, fn) => {
                    const id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
                        fn();
                        return GLib.SOURCE_REMOVE;
                    });
                    GLib.Source.set_name_by_id(id, '[asusius-quick] profile osd');
                    return id;
                },
                cancel: id => GLib.Source.remove(id),
                show: profile => {
                    const icon = Gio.ThemedIcon.new_from_names([ICONS[profile] ?? ICONS.balanced, APP_SYMBOLIC_ICON]);
                    const label = LABELS[profile] ?? profile;
                    if (typeof Main.osdWindowManager.showAll === 'function')
                        Main.osdWindowManager.showAll(icon, label, null);
                    else
                        Main.osdWindowManager.show(-1, icon, label, null);
                },
            });
            this._indicator = new ProfileIndicator(
                this._model, this._asusd, this._gpu, this._announcer, this._daemonFallback);
            Main.panel?.statusArea?.quickSettings?.addExternalIndicator(this._indicator);

            // Touchpad gestures, off until 'gesture-enabled' says otherwise. The
            // settings are read per gesture, so changed bindings need no restart.
            const cycleProfile = () => {
                const choices = this._model?.choices ?? [];
                if (!choices.length)
                    return;
                const cur = this._model.profile;
                const idx = choices.indexOf(cur);
                const next = choices[(idx + 1) % choices.length];
                // Do not suppress announcer so GNOME OSD displays the new profile.
                this._model.set(next, err => {
                    if (err)
                        Main.notifyError('Asusius', `Could not switch profile: ${err.message}`);
                });
            };
            this._gestureInput = createGestureInput(Main, {cycleProfile});
            this._gestures = new GestureWatcher({
                settings,
                stage: global.stage,
                actions: shellActions(Main, Meta, settings, this._gestureInput),
                input: this._gestureInput,
                createIpc: createDaemonIpcSource,
                clutter: Clutter,
            });
            const resetGestureMotion = () => {
                this._gestures.cancel();
                this._gestureInput.prepareOverview();
            };
            this._overviewGestureId = Main.overview.connect('showing', resetGestureMotion);
            this._workspaceGestureId = global.workspace_manager.connect(
                'active-workspace-changed', resetGestureMotion);
            this._gestures.enable();

            // One Power Mode selector is enough: hide GNOME's stock tile only while
            // Asusius has an active backend (ppd or optional asusd) to replace it.
            this._hider = new QuickTileHider({
                settings,
                key: 'hide-power-mode',
                findToggle: qs => qs._powerProfiles?.quickSettingsItems?.[0] ?? null,
                shouldHide: () => this._model?.backend !== null,
                restoreVisibility: toggle => {
                    if (typeof toggle._sync === 'function')
                        toggle._sync();
                    else
                        toggle.visible = true;
                },
            });
            this._hiderModelId = this._model.connect(() => this._hider?.sync());
            this._hider.enable();

            this._nightLightHider = new QuickTileHider({
                settings,
                key: 'hide-night-light',
                findToggle: qs => qs._nightLight?.quickSettingsItems?.[0] ?? null,
                restoreVisibility: toggle => {
                    const supported = global.backend?.get_monitor_manager?.()?.night_light_supported;
                    if (typeof supported === 'boolean')
                        toggle.visible = supported;
                    else
                        toggle.show();
                },
            });
            this._nightLightHider.enable();
        } catch (e) {
            this.disable();
            throw e;
        }
    }

    disable() {
        if (this._hiderModelId && this._model)
            this._model.disconnect(this._hiderModelId);
        this._hiderModelId = 0;
        this._nightLightHider?.destroy();
        this._nightLightHider = null;
        this._hider?.destroy();
        this._hider = null;
        if (this._overviewGestureId)
            Main.overview.disconnect(this._overviewGestureId);
        this._overviewGestureId = 0;
        if (this._workspaceGestureId)
            global.workspace_manager.disconnect(this._workspaceGestureId);
        this._workspaceGestureId = 0;
        this._gestures?.disable();
        this._gestureInput?.destroy();
        this._gestureInput = null;
        this._gestures = null;
        this._announcer?.destroy();
        this._announcer = null;
        // Destroying the indicator removes its quick settings items from the grid.
        this._indicator?.destroy();
        this._indicator = null;
        this._model?.destroy();
        this._model = null;
        this._daemonFallback?.destroy();
        this._daemonFallback = null;
        this._gpu?.destroy();
        this._gpu = null;
        this._sysfsGpu = null;
        this._asusd?.destroy();
        this._asusd = null;
        this._ppd?.destroy();
        this._ppd = null;
        this._settings = null;
    }
}
