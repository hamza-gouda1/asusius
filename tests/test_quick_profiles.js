// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda
// Pure-logic and lifecycle tests for the Quick Settings extension.
// Run: gjs -m tests/test_quick_profiles.js

import System from 'system';
import GLib from 'gi://GLib';
import * as P from '../extension/asusius-quick@hamza-gouda/profiles.js';

let failed = 0, passed = 0;
function ok(cond, msg) {
    if (cond) {
        passed++;
    } else {
        failed++;
        print(`FAIL ${msg}`);
    }
}
const eq = (a, b, msg) => ok(JSON.stringify(a) === JSON.stringify(b), `${msg}: ${JSON.stringify(a)} vs ${JSON.stringify(b)}`);

// --- mappings (ids verified against asusd 6.3 introspection)
eq([P.asusdId('balanced'), P.asusdId('performance'), P.asusdId('quiet')], [0, 1, 2], 'asusd ids');
eq([P.asusdProfile(0), P.asusdProfile(1), P.asusdProfile(2), P.asusdProfile(3)],
    ['balanced', 'performance', 'quiet', null], 'asusd names');
eq(P.asusdChoices([3, 2, 0, 1]), ['quiet', 'balanced', 'performance'], 'choices order, id 3 ignored');
eq(P.asusdChoices([0]), ['balanced'], 'partial choices');
eq(P.asusdChoices(null), [], 'null choices');
eq([P.ppdName('quiet'), P.ppdName('balanced')], ['power-saver', 'balanced'], 'ppd names');
eq([P.ppdProfile('power-saver'), P.ppdProfile('performance'), P.ppdProfile('x')], ['quiet', 'performance', null], 'ppd parse');
eq([P.gpuModeName(0), P.gpuModeName(5), P.gpuModeName(6)], ['Hybrid', 'Dedicated (MUX)', null], 'gpu names');
eq([P.cardwireModeName(0), P.cardwireModeName(1), P.cardwireModeName(2), P.cardwireModeName(3), P.cardwireModeName(4)],
    ['Integrated', 'Hybrid', 'Manual', 'Smart', null], 'cardwire gpu names');
eq([P.chargeLabel(80), P.chargeLabel(5), P.chargeLabel(null)], ['Charge limit: 80%', null, null], 'charge label');
eq([P.subtitleFor('quiet', 'asusd'), P.subtitleFor(null, 'asusd'), P.subtitleFor(null, null)],
    ['Quiet', 'Unknown', 'Unavailable'], 'subtitle');
eq([P.isToggleActive('balanced', ['quiet', 'balanced', 'performance']),
    P.isToggleActive('performance', ['quiet', 'balanced', 'performance']),
    P.isToggleActive('quiet', ['quiet', 'balanced']),
    P.isToggleActive('balanced', ['balanced']),
    P.isToggleActive(null, ['balanced'])],
[false, true, true, false, false], 'toggle active states');
eq([P.pickToggleTarget('balanced', ['quiet', 'balanced', 'performance']),
    P.pickToggleTarget('balanced', ['quiet', 'balanced']),
    P.pickToggleTarget('quiet', ['quiet', 'balanced']),
    P.pickToggleTarget('balanced', ['balanced']),
    P.pickToggleTarget('performance', ['quiet', 'balanced', 'performance']),
    P.pickToggleTarget('performance', ['performance']),
    P.pickToggleTarget(null, ['quiet', 'balanced'])],
['performance', 'quiet', 'balanced', null, 'balanced', null, 'quiet'], 'toggle targets');

// --- model with fake sources
class FakeSource extends P.Emitter {
    constructor(profile = null, choices = []) {
        super();
        this.available = profile !== null;
        this.profile = profile;
        this.choices = choices;
        this.destroyed = false;
        this.sets = [];
    }

    set(p, done) {
        this.sets.push(p);
        done(null);
    }

    destroy() {
        this.destroyed = true;
        this.clear();
    }
}

const asusd = new FakeSource('balanced', ['quiet', 'balanced', 'performance']);
const ppd = new FakeSource('performance', ['quiet', 'balanced']);
const model = new P.ProfileModel([{name: 'asusd', source: asusd}, {name: 'ppd', source: ppd}]);
let events = 0;
const sub = model.connect(() => events++);

eq([model.backend, model.profile], ['asusd', 'balanced'], 'asusd preferred');
asusd.profile = 'performance';
asusd.emit();
eq([events, model.profile], [1, 'performance'], 'external change reflected');

asusd.available = false;
asusd.emit();
eq([model.backend, model.profile, model.choices], ['ppd', 'performance', ['quiet', 'balanced']], 'fallback to ppd');
asusd.available = true;
asusd.emit();
eq(model.backend, 'asusd', 'asusd returns');

let err = 'unset';
model.set('quiet', e => { err = e; });
eq([asusd.sets, err], [['quiet'], null], 'set goes to active source');
model.set('bogus', e => { err = e; });
ok(err instanceof Error && asusd.sets.length === 1, 'unknown profile rejected');

model.disconnect(sub);
ok(model.size === 0, 'listener removed');
model.destroy();
ok(asusd.destroyed && ppd.destroyed, 'sources destroyed');
ok(asusd.size === 0 && ppd.size === 0 && model.size === 0, 'zero leaked handlers');
model.destroy(); // idempotent
let late = 'unset';
model.set('quiet', e => { late = e; });
ok(late instanceof Error, 'set after destroy rejected');

const none = new P.ProfileModel([{name: 'asusd', source: new FakeSource()}]);
eq([none.backend, none.profile, none.choices], [null, null, ['quiet', 'balanced', 'performance']], 'nothing available');
none.destroy();

// --- profile OSD: only changes after startup, bursts coalesced (fake clock)
class Clock {
    constructor() {
        this.now = 0;
        this.timers = new Map();
        this.next = 1;
    }

    schedule(ms, fn) {
        const id = this.next++;
        this.timers.set(id, [this.now + ms, fn]);
        return id;
    }

    cancel(id) {
        if (!this.timers.delete(id))
            throw new Error(`cancel of unknown timer ${id}`);
    }

    advance(ms) {
        this.now += ms;
        for (const [id, [at, fn]] of [...this.timers]) {
            if (at <= this.now && this.timers.delete(id))
                fn();
        }
    }
}

{
    const clock = new Clock();
    const shown = [];
    const a2 = new FakeSource(null, []);
    a2.available = false;
    const p2 = new FakeSource(null, []);
    p2.available = false;
    const m2 = new P.ProfileModel([{name: 'asusd', source: a2}, {name: 'ppd', source: p2}]);
    const osd = new P.ProfileAnnouncer(m2, {
        schedule: (ms, fn) => clock.schedule(ms, fn), cancel: id => clock.cancel(id),
        show: p => shown.push(p),
    });
    const setA = profile => {
        a2.available = true;
        a2.profile = profile;
        a2.emit();
    };
    setA('balanced'); // the proxy comes up: startup value, no OSD
    clock.advance(1000);
    eq(shown, [], 'startup profile not announced');
    setA('performance'); // Fn+F5
    clock.advance(299);
    eq(shown, [], 'not before 300 ms');
    clock.advance(1);
    eq(shown, ['performance'], 'change announced');
    setA('quiet');
    clock.advance(100);
    setA('balanced');
    clock.advance(100);
    setA('performance');
    clock.advance(299);
    eq(shown, ['performance'], 'burst still waiting');
    clock.advance(1);
    eq(shown, ['performance', 'performance'], 'burst of three presses: only the last shown');
    a2.emit(); // e.g. charge limit changed, same profile
    clock.advance(1000);
    eq(shown.length, 2, 'unrelated property change not announced');
    setA('quiet');
    a2.available = false; // asusd stops mid-burst; ppd takes over
    p2.available = true;
    p2.profile = 'balanced';
    a2.emit();
    clock.advance(1000);
    eq(shown.length, 2, 'backend switch: baseline only, pending OSD dropped');
    p2.profile = 'quiet';
    p2.emit();
    clock.advance(300);
    eq(shown.slice(-1), ['quiet'], 'ppd fallback change announced');
    p2.profile = 'performance';
    p2.emit();
    ok(osd.pending && clock.timers.size === 1, 'one timer pending');
    osd.destroy();
    ok(!osd.pending && clock.timers.size === 0, 'destroy cancels the pending OSD');
    clock.advance(1000);
    eq([shown.length, osd.shown], [3, 3], 'nothing after destroy');
    osd.destroy(); // idempotent
    ok(m2.size === 0, 'announcer handler removed from model');
    m2.destroy();
}

// --- self-initiated Quick Settings click suppresses matching OSD briefly ---
{
    const clock = new Clock();
    const shown = [];
    const src = new FakeSource('balanced', ['quiet', 'balanced', 'performance']);
    const model = new P.ProfileModel([{name: 'asusd', source: src}]);
    const osd = new P.ProfileAnnouncer(model, {
        schedule: (ms, fn) => clock.schedule(ms, fn), cancel: id => clock.cancel(id),
        now: () => clock.now, show: p => shown.push(p),
    });
    osd.suppress('performance', 2000);
    src.emit(); // unrelated property emit before target profile changes
    src.profile = 'performance';
    src.emit();
    clock.advance(400);
    eq(shown, [], 'suppressed Quick Settings click survives unrelated property emit');
    src.profile = 'quiet';
    src.emit();
    clock.advance(300);
    eq(shown, ['quiet'], 'different hardware profile inside suppression window still emits OSD');
    clock.advance(2000);
    src.profile = 'performance';
    src.emit();
    clock.advance(300);
    eq(shown, ['quiet', 'performance'], 'OSD resumes after suppression window expires');
    osd.destroy();
    model.destroy();
}

// --- extension lifecycle: enable/disable cycles with stand-in sources (no shell needed)
{
    const clock = new Clock();
    const src = new FakeSource('balanced', ['quiet', 'balanced', 'performance']);
    const shown = [];
    let model = null, osd = null;
    const enable = () => {
        model = new P.ProfileModel([{name: 'asusd', source: src}]);
        osd = new P.ProfileAnnouncer(model, {
            schedule: (ms, fn) => clock.schedule(ms, fn), cancel: id => clock.cancel(id),
            show: p => shown.push(p),
        });
    };
    const disable = () => {
        // same order as AsusiusQuickExtension.disable()
        osd.destroy();
        model.destroy();
        osd = model = null;
    };
    for (let i = 0; i < 3; i++) {
        src.destroyed = false;
        enable();
        src.profile = i % 2 ? 'quiet' : 'performance';
        src.emit();
        disable(); // OSD still pending when the extension goes away
    }
    clock.advance(1000);
    eq([shown, clock.timers.size, src.size], [[], 0, 0], 'enable/disable x3: no stray OSD, timer or handler');
}

// --- real Gio sources: read-only smoke (construct, let proxies settle, destroy)
const D = await import('../extension/asusius-quick@hamza-gouda/dbus.js');
const sources = [
    new D.AsusdProfileSource(),
    new D.PpdProfileSource(),
    new D.CardwireGpuSource(),
    new D.SysfsGpuSource(),
];
await new Promise(res => GLib.timeout_add(GLib.PRIORITY_DEFAULT, 800, () => { res(); return GLib.SOURCE_REMOVE; }));
print(`  live: asusd=${sources[0].available}/${sources[0].profile} ppd=${sources[1].available}/${sources[1].profile} cardwire=${sources[2].mode} sysfs=${sources[3].mode}`);
const generation = sources[0]._generation;
sources.forEach(s => s.destroy());
const lateProxy = {connect() { throw new Error('late proxy connected after destroy'); }};
ok(!sources[0]._acceptProxy(lateProxy, generation), 'late async proxy cannot resurrect destroyed source');
ok(sources.slice(0, 3).every(s => s.size === 0 && s._watchId === 0 && s._proxy === null), 'dbus sources fully cleaned up');
ok(sources[3].size === 0 && !sources[3].available && sources[3].mode === null, 'sysfs gpu source fully cleaned up');

// --- ProxySource._update resets stale state when _read returns false ---
{
    const src = new D.AsusdProfileSource();
    src.available = true;
    src.profile = 'performance';
    src.choices = ['quiet', 'balanced', 'performance'];
    src.chargeLimit = 80;
    src._proxy = {get_cached_property: () => undefined};
    src._update();
    eq([src.available, src.profile, src.choices, src.chargeLimit], [false, null, [], null],
        '_update resets stale values when _read returns false');
    src._proxy = null;
    src.destroy();
}

// --- SysfsGpuSource reads firmware /sys files asynchronously and maps GPU modes ---
{
    const {default: Gio} = await import('gi://Gio');
    const tmp = GLib.dir_make_tmp('asusius-sysfs-gpu-XXXXXX');
    const arm = `${tmp}/sys/class/firmware-attributes/asus-armoury/attributes`;
    GLib.mkdir_with_parents(`${arm}/gpu_mux_mode`, 0o700);
    GLib.mkdir_with_parents(`${arm}/dgpu_disable`, 0o700);
    GLib.file_set_contents(`${arm}/gpu_mux_mode/current_value`, '1\n');
    GLib.file_set_contents(`${arm}/dgpu_disable/current_value`, '0\n');

    const sg = new D.SysfsGpuSource(tmp);
    const waitTick = () => new Promise(res => GLib.timeout_add(GLib.PRIORITY_DEFAULT, 80, () => { res(); return GLib.SOURCE_REMOVE; }));
    await waitTick();
    eq([sg.available, sg.mode], [true, 0], 'SysfsGpuSource maps mux=1, dis=0 -> Hybrid (0)');

    GLib.file_set_contents(`${arm}/dgpu_disable/current_value`, '1\n');
    sg.refresh();
    await waitTick();
    eq([sg.available, sg.mode], [true, 1], 'SysfsGpuSource maps mux=1, dis=1 -> Integrated (1)');

    GLib.file_set_contents(`${arm}/gpu_mux_mode/current_value`, '0\n');
    sg.refresh();
    await waitTick();
    eq([sg.available, sg.mode], [true, 5], 'SysfsGpuSource maps mux=0 -> Dedicated MUX (5)');

    sg.destroy();
    ok(!sg.available && sg.mode === null && sg.size === 0, 'SysfsGpuSource destroy clears state');

    for (const p of [
        `${arm}/gpu_mux_mode/current_value`,
        `${arm}/dgpu_disable/current_value`,
        `${arm}/gpu_mux_mode`,
        `${arm}/dgpu_disable`,
        arm,
        `${tmp}/sys/class/firmware-attributes/asus-armoury`,
        `${tmp}/sys/class/firmware-attributes`,
        `${tmp}/sys/class`,
        `${tmp}/sys`,
        tmp,
    ]) {
        try { Gio.File.new_for_path(p).delete(null); } catch {}
    }
}

// --- GpuModeModel prefers cardwire and falls back to native direct /sys ---
{
    class FakeGpu extends P.Emitter {
        constructor(available, mode) {
            super();
            this.available = available;
            this.mode = mode;
            this.refreshes = 0;
            this.destroyed = false;
        }
        refresh() {
            this.refreshes++;
        }
        destroy() {
            this.destroyed = true;
            this.clear();
        }
    }
    const cw = new FakeGpu(true, 3);
    const sg = new FakeGpu(true, 0);
    const gm = new P.GpuModeModel([
        {name: 'cardwire', source: cw, labelFn: P.cardwireModeName},
        {name: 'sysfs', source: sg, labelFn: P.gpuModeName},
    ]);
    let gpuEvents = 0;
    const subId = gm.connect(() => gpuEvents++);
    eq([gm.backend, gm.modeName, gm.legacy], ['cardwire', 'Smart', false], 'cardwire preferred over sysfs');
    gm.refresh();
    eq([cw.refreshes, sg.refreshes], [1, 1], 'GpuModeModel.refresh delegates to sources');
    cw.available = false;
    cw.emit();
    eq([gm.backend, gm.modeName, gm.legacy, gpuEvents], ['sysfs', 'Hybrid', false, 1], 'fallback to native sysfs');
    cw.available = true;
    cw.mode = 0;
    cw.emit();
    eq([gm.backend, gm.modeName, gm.legacy], ['cardwire', 'Integrated', false], 'cardwire recovery');
    gm.disconnect(subId);
    gm.destroy();
    gm.refresh();
    eq([cw.refreshes, sg.refreshes], [1, 1], 'GpuModeModel.refresh is no-op after destroy');
    ok(cw.destroyed && sg.destroyed && cw.size === 0 && sg.size === 0 && gm.size === 0, 'GpuModeModel cleaned up');
}

// --- CardwireGpuSource._read validates cached Mode property ---
{
    const cw = new D.CardwireGpuSource();
    ok(cw._read({get_cached_property: k => (k === 'Mode' ? {deepUnpack: () => 2} : null)}) && cw.mode === 2,
        'CardwireGpuSource reads valid Mode');
    ok(!cw._read({get_cached_property: () => ({deepUnpack: () => 9})}), 'CardwireGpuSource rejects out-of-range Mode');
    ok(!cw._read({get_cached_property: () => null}), 'CardwireGpuSource handles missing Mode');
    cw._proxy = null;
    cw.destroy();
}

print(`${passed} passed, ${failed} failed`);
System.exit(failed ? 1 : 0);
