// Copyright (C) Hamza Gouda
// SPDX-License-Identifier: GPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Hamza Gouda
//
// System-bus sources built on Gio.DBusProxy and direct async sysfs. Everything is asynchronous, so the
// shell never blocks on asusd, cardwire, sysfs or power-profiles-daemon.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import {
    Emitter, asusdChoices, asusdId, asusdProfile, ppdName, ppdProfile,
} from './profiles.js';

const ASUSD = 'xyz.ljones.Asusd';
const PLATFORM = 'xyz.ljones.Platform';
const PPD_UPOWER = 'org.freedesktop.UPower.PowerProfiles';
const PPD_UPOWER_PATH = '/org/freedesktop/UPower/PowerProfiles';
const PPD_HADESS = 'net.hadess.PowerProfiles';
const PPD_HADESS_PATH = '/net/hadess/PowerProfiles';
const CARDWIRE = 'org.opengamingcollective.cardwire';
const CARDWIRE_PATH = '/org/opengamingcollective/cardwire';
const CARDWIRE_MODE_IFACE = 'org.opengamingcollective.cardwire.Mode';

/**
 * Watches one bus name and keeps a proxy to one object while it is owned.
 * Subclasses implement _read(proxy), _reset() and optional _signal(name).
 */
class ProxySource extends Emitter {
    constructor(name, path, iface) {
        super();
        this._name = name;
        this._path = path;
        this._iface = iface;
        this._proxy = null;
        this._proxyIds = [];
        this._generation = 0;
        this._destroyed = false;
        this._cancellable = new Gio.Cancellable();
        this.available = false;
        this._watchId = Gio.bus_watch_name(Gio.BusType.SYSTEM, name,
            Gio.BusNameWatcherFlags.NONE,
            () => this._appeared(), () => this._vanished());
    }

    _appeared() {
        if (this._destroyed)
            return;
        const generation = ++this._generation;
        Gio.DBusProxy.new_for_bus(Gio.BusType.SYSTEM, Gio.DBusProxyFlags.NONE, null,
            this._name, this._path, this._iface, this._cancellable, (_o, res) => {
                try {
                    const proxy = Gio.DBusProxy.new_for_bus_finish(res);
                    this._acceptProxy(proxy, generation);
                } catch {
                    return; // cancelled on destroy/vanish, or the service left again
                }
            });
    }

    _acceptProxy(proxy, generation) {
        // Name loss/reappearance and disable can beat asynchronous construction.
        // A late result must never reconnect handlers or resurrect a source.
        if (this._destroyed || generation !== this._generation)
            return false;
        this._drop();
        this._proxy = proxy;
        this._proxyIds.push(proxy.connect('g-properties-changed', () => this._update()));
        this._proxyIds.push(proxy.connect('g-signal', (_p, _s, signal) => this._signal(signal)));
        this._update();
        return true;
    }

    _vanished() {
        ++this._generation;
        this._cancellable.cancel();
        if (!this._destroyed)
            this._cancellable = new Gio.Cancellable();
        this._drop();
        this.available = false;
        this._reset();
        this.emit();
    }

    _drop() {
        if (this._proxy) {
            this._proxyIds.forEach(id => this._proxy.disconnect(id));
            this._proxyIds = [];
            this._proxy = null;
        }
    }

    _update() {
        if (!this._proxy)
            return;
        const ok = this._read(this._proxy);
        if (!ok)
            this._reset();
        this.available = ok;
        this.emit();
    }

    _signal(_name) {}
    _reset() {}

    _cached(prop) {
        return this._proxy?.get_cached_property(prop)?.deepUnpack() ?? null;
    }

    _setProperty(iface, prop, variant, done) {
        if (this._destroyed || !this._proxy) {
            done(new Error('service not running'));
            return;
        }
        const generation = this._generation;
        this._proxy.call('org.freedesktop.DBus.Properties.Set',
            new GLib.Variant('(ssv)', [iface, prop, variant]),
            Gio.DBusCallFlags.NONE, 5000, this._cancellable, (p, res) => {
                if (this._destroyed || generation !== this._generation) {
                    if (!this._destroyed)
                        done(new Error('service disconnected'));
                    return;
                }
                try {
                    p.call_finish(res);
                    done(null);
                } catch (e) {
                    done(e);
                }
            });
    }

    destroy() {
        this._destroyed = true;
        ++this._generation;
        this._cancellable.cancel();
        if (this._watchId) {
            Gio.bus_unwatch_name(this._watchId);
            this._watchId = 0;
        }
        this._drop();
        this.clear();
    }
}

export class AsusdProfileSource extends ProxySource {
    constructor() {
        super(ASUSD, '/xyz/ljones', PLATFORM);
        this.profile = null;
        this.choices = [];
        this.chargeLimit = null;
    }

    _read(proxy) {
        const id = proxy.get_cached_property('PlatformProfile')?.unpack();
        if (id === undefined)
            return false;
        this.profile = asusdProfile(id);
        this.choices = asusdChoices(this._cached('PlatformProfileChoices'));
        this.chargeLimit = proxy.get_cached_property('ChargeControlEndThreshold')?.unpack() ?? null;
        return true;
    }

    _reset() {
        this.profile = null;
        this.choices = [];
        this.chargeLimit = null;
    }

    set(profile, done) {
        const id = asusdId(profile);
        if (id === null) {
            done(new Error('unknown profile'));
            return;
        }
        this._setProperty(PLATFORM, 'PlatformProfile', new GLib.Variant('u', id), done);
    }
}

class PpdEndpointSource extends ProxySource {
    constructor(name, path, iface) {
        super(name, path, iface);
        this.profile = null;
        this.choices = [];
    }

    _read(proxy) {
        const name = proxy.get_cached_property('ActiveProfile')?.unpack();
        if (name === undefined)
            return false;
        this.profile = ppdProfile(name);
        let names = [];
        try {
            names = (proxy.get_cached_property('Profiles')?.deepUnpack() ?? [])
                .map(p => p.Profile?.deepUnpack?.() ?? p.Profile)
                .map(ppdProfile).filter(Boolean);
        } catch {
            names = [];
        }
        this.choices = ['quiet', 'balanced', 'performance'].filter(p => names.includes(p));
        return true;
    }

    _reset() {
        this.profile = null;
        this.choices = [];
    }

    set(profile, done) {
        this._setProperty(this._iface, 'ActiveProfile', new GLib.Variant('s', ppdName(profile)), done);
    }
}

/**
 * Watches both the UPower bus name (power-profiles-daemon >= 0.22 / GNOME 47+)
 * and the legacy net.hadess.PowerProfiles name (GNOME <= 46), preferring the
 * former when both are present.
 */
export class PpdProfileSource extends Emitter {
    constructor() {
        super();
        this._endpoints = [
            new PpdEndpointSource(PPD_UPOWER, PPD_UPOWER_PATH, PPD_UPOWER),
            new PpdEndpointSource(PPD_HADESS, PPD_HADESS_PATH, PPD_HADESS),
        ];
        this._ids = this._endpoints.map(ep => ep.connect(() => this.emit()));
    }

    get _active() {
        return this._endpoints.find(ep => ep.available) ?? null;
    }

    get available() {
        return this._active !== null;
    }

    get profile() {
        return this._active?.profile ?? null;
    }

    get choices() {
        return this._active?.choices ?? [];
    }

    get _watchId() {
        return this._endpoints.some(ep => ep._watchId) ? 1 : 0;
    }

    get _proxy() {
        return this._active?._proxy ?? null;
    }

    set(profile, done) {
        const ep = this._active;
        if (!ep) {
            done(new Error('service not running'));
            return;
        }
        ep.set(profile, done);
    }

    destroy() {
        this._endpoints.forEach((ep, i) => {
            ep.disconnect(this._ids[i]);
            ep.destroy();
        });
        this._ids = [];
        this.clear();
    }
}

/** cardwire current GPU mode (cached Mode property, updated via PropertiesChanged). */
export class CardwireGpuSource extends ProxySource {
    constructor() {
        super(CARDWIRE, CARDWIRE_PATH, CARDWIRE_MODE_IFACE);
        this.mode = null;
    }

    _read(proxy) {
        const val = proxy.get_cached_property('Mode');
        if (!val)
            return false;
        const mode = val.deepUnpack();
        if (!Number.isInteger(mode) || mode < 0 || mode > 3)
            return false;
        this.mode = mode;
        return true;
    }

    _reset() {
        this.mode = null;
    }
}

/**
 * Native Asusius direct /sys GPU mode reader (asus-armoury / asus-nb-wmi).
 * Reads gpu_mux_mode and dgpu_disable asynchronously without D-Bus daemons.
 */
export class SysfsGpuSource extends Emitter {
    constructor(root = '') {
        super();
        this._root = root.replace(/\/+$/, '');
        this.available = false;
        this.mode = null;
        this._destroyed = false;
        this._generation = 0;
        this._cancellable = new Gio.Cancellable();
        this.refresh();
    }

    _readIntAsync(relPaths, done) {
        let idx = 0;
        const generation = this._generation;
        const tryNext = () => {
            if (this._destroyed || generation !== this._generation)
                return;
            if (idx >= relPaths.length) {
                done(null);
                return;
            }
            const fullPath = `${this._root}${relPaths[idx++]}`;
            const file = Gio.File.new_for_path(fullPath);
            file.load_contents_async(this._cancellable, (f, res) => {
                if (this._destroyed || generation !== this._generation)
                    return;
                try {
                    const [ok, bytes] = f.load_contents_finish(res);
                    if (ok && bytes) {
                        const text = new TextDecoder('utf-8').decode(bytes).trim();
                        if (/^-?\d+$/.test(text)) {
                            done(parseInt(text, 10));
                            return;
                        }
                    }
                } catch {
                    // Missing or unreadable sysfs path — try fallback.
                }
                tryNext();
            });
        };
        tryNext();
    }

    refresh() {
        if (this._destroyed)
            return;
        const generation = ++this._generation;
        const muxPaths = [
            '/sys/class/firmware-attributes/asus-armoury/attributes/gpu_mux_mode/current_value',
            '/sys/devices/platform/asus-nb-wmi/gpu_mux_mode',
        ];
        const disPaths = [
            '/sys/class/firmware-attributes/asus-armoury/attributes/dgpu_disable/current_value',
            '/sys/devices/platform/asus-nb-wmi/dgpu_disable',
        ];
        let mux = undefined;
        let dis = undefined;
        const finalize = () => {
            if (this._destroyed || generation !== this._generation)
                return;
            if (mux === undefined || dis === undefined)
                return;
            let nextAvail = false;
            let nextMode = null;
            if (mux !== null || dis !== null) {
                nextAvail = true;
                if (mux === 0)
                    nextMode = 5; // Dedicated (MUX)
                else if (dis === 1)
                    nextMode = 1; // Integrated
                else
                    nextMode = 0; // Hybrid
            }
            if (nextAvail !== this.available || nextMode !== this.mode) {
                this.available = nextAvail;
                this.mode = nextMode;
                this.emit();
            }
        };
        this._readIntAsync(muxPaths, v => {
            mux = v;
            finalize();
        });
        this._readIntAsync(disPaths, v => {
            dis = v;
            finalize();
        });
    }

    destroy() {
        if (this._destroyed)
            return;
        this._destroyed = true;
        this._generation++;
        this._cancellable.cancel();
        this.available = false;
        this.mode = null;
        this.clear();
    }
}
