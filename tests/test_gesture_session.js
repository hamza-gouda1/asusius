// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

import {GestureSession} from '../extension/asusius-quick@hamza-gouda/gesture_session.js';
import {PHASE_BEGIN as BEGIN, PHASE_UPDATE as UPDATE, PHASE_END as END,
    PHASE_CANCEL as CANCEL} from '../extension/asusius-quick@hamza-gouda/gesture_logic.js';

let passed = 0;
function equal(got, want, message) {
    if (JSON.stringify(got) !== JSON.stringify(want))
        throw new Error(`${message}: ${JSON.stringify(got)} vs ${JSON.stringify(want)}`);
    passed++;
}

function fixture(desktopHidden = false) {
    const calls = [];
    const bindings = {'swipe3-down': 'show-desktop', 'swipe3-left': 'next-window',
        'swipe3-right': 'prev-window', 'swipe4-up': 'volume-up', 'swipe4-down': 'volume-down',
        hold4: 'play-pause'};
    const drag = name => ({
        begin: step => calls.push([name, 'begin', step ?? null]),
        update: value => calls.push([name, 'progress', value]),
        end: commit => calls.push([name, 'end', commit]),
        cancel: () => {},
        restore: () => {},
    });
    const input = {
        prepareOverview: () => calls.push('prepare-overview'),
        dragAllowed: () => true,
        mediaAllowed: () => true,
        desktop: {
            ...drag('desktop'),
            begin: returning => {
                if (returning !== desktopHidden)
                    return false;
                calls.push(['desktop', 'begin', returning]);
                return true;
            },
        },
        apps: drag('apps'),
    };
    const settings = {get_boolean: () => true, get_string: key => bindings[key.slice(8)] ?? 'none'};
    const actions = Object.fromEntries(['volume-up', 'volume-down', 'play-pause'].map(
        action => [action, () => calls.push(action)]));
    return {calls, input, session: new GestureSession(settings, actions, input)};
}

{
    const {session, calls} = fixture();
    session.swipe(BEGIN, 3, 0, 0, 0);
    session.swipe(UPDATE, 3, 0, 80, 100);
    session.swipe(UPDATE, 3, 0, -40, 170);
    session.swipe(END, 3, 0, 0, 300);
    equal(calls, [['desktop', 'begin', false], ['desktop', 'progress', 0.4],
        ['desktop', 'progress', 0.2], ['desktop', 'end', false]],
    'desktop tracks reversal before release and cancels below threshold');
}
{
    const {session, calls} = fixture();
    session.swipe(BEGIN, 3, 0, 0, 0);
    session.swipe(UPDATE, 3, -56, 0, 60);
    session.swipe(END, 3, 0, 0, 65);
    equal(calls, [['apps', 'begin', 1], ['apps', 'progress', 0.2],
        ['apps', 'end', true]], 'a deliberate left flick selects the next app');
    calls.length = 0;
    session.swipe(BEGIN, 3, 0, 0, 100);
    session.swipe(UPDATE, 3, 140, 0, 150);
    session.swipe(CANCEL, 3, 0, 0, 160);
    equal(calls, [['apps', 'begin', -1], ['apps', 'progress', 0.5],
        ['apps', 'end', false]], 'right previews the previous app and cancellation keeps focus');
}
{
    const {session, calls} = fixture();
    session.swipe(BEGIN, 3, 0, 0, 0);
    equal(session.swipe(UPDATE, 3, 0, -40, 40), false, 'up movement propagates to GNOME');
    equal(calls, ['prepare-overview'], 'up forwards its first movement to the native overview');
    equal(session.swipe(END, 3, 0, 0, 80), false, 'up release belongs to GNOME');
}
{
    const {session, calls} = fixture(true);
    session.swipe(BEGIN, 3, 0, 0, 0);
    equal(session.swipe(UPDATE, 3, 0, 120, 100), true, 'down is consumed on the tucked desktop');
    session.swipe(END, 3, 0, 0, 110);
    equal(calls, [], 'a second down does not reopen windows');

    session.swipe(BEGIN, 3, 0, 0, 200);
    equal(session.swipe(UPDATE, 3, 0, -120, 300), true, 'up restores instead of opening Overview');
    equal(session.swipe(END, 3, 0, 0, 310), true, 'the return gesture owns its release');
    equal(calls, [['desktop', 'begin', true], ['desktop', 'progress', 0.6],
        ['desktop', 'end', true]], 'up commits a return along the tuck path');
}
{
    const {session, calls, input} = fixture();
    input.dragAllowed = () => false;
    equal(session.swipe(BEGIN, 3, 0, 0, 0), false, 'overview gestures bypass the desktop owner');
    equal(calls, [], 'overview never holds native input');
}
{
    const {session, calls} = fixture();
    session.hold(BEGIN, 4, 0);
    session.swipe(BEGIN, 4, 0, 0, 70);
    session.swipe(UPDATE, 4, 0, -57, 120);
    session.swipe(UPDATE, 4, 0, 29, 160);
    session.swipe(END, 4, 0, 0, 180);
    session.hold(END, 4, 200);
    equal(calls, ['volume-up', 'volume-up', 'volume-down'],
        'volume steps during travel, reverses, and a swipe cancels the pending tap');
    session.hold(BEGIN, 4, 300);
    session.hold(END, 4, 440);
    equal(calls.at(-1), 'play-pause', 'a four-finger tap fires at release inside the window');
    session.hold(BEGIN, 4, 500);
    session.hold(END, 4, 1050);
    equal(calls.filter(action => action === 'play-pause').length, 1,
        'a rest past the window never fires');
    session.hold(BEGIN, 4, 1100);
    session.hold(END, 3, 1200);
    equal(calls.filter(action => action === 'play-pause').length, 1,
        'a finger count change cancels the tap');
    session.hold(BEGIN, 4, 1300);
    session.hold(CANCEL, 4, 1400);
    equal(calls.filter(action => action === 'play-pause').length, 1, 'cancelled hold never triggers');
}
{
    const {session, calls} = fixture();
    session.hold(BEGIN, 4, 0);
    session.hold(END, 4, 450);
    equal(calls, ['play-pause'], 'exactly 450 ms still counts as a tap');
}
{
    const {session, calls} = fixture();
    session.hold(BEGIN, 4, 0);
    session.hold(END, 4, 451);
    equal(calls, [], '451 ms is a rest, not a tap');
}
{
    const {session, calls} = fixture();
    session.swipe(BEGIN, 3, 0, 0, 0);
    session.swipe(UPDATE, 3, 0, 70, 40);
    session.cancel();
    equal(session.swipe(END, 3, 0, 0, 70), false, 'interruption releases ownership');
    equal(calls.at(-1), ['desktop', 'end', false], 'interruption cancels the preview');
}
{
    const {session, calls} = fixture();
    equal(session.swipe(BEGIN, 3, 0, 0, 0), false, 'BEGIN never steals input ahead of GNOME');
    equal(session.swipe(UPDATE, 3, 4, 4, 10), false, 'sub-10px movement propagates');
    equal(session.swipe(UPDATE, 3, 18, 18, 20), false, 'diagonal >= 16px yields back to GNOME');
    equal(calls, [], 'pre-lock and diagonal movement do not trigger prepareOverview or drags');
}
{
    const {input, actions} = fixture();
    const calls = [];
    input.prepareOverview = () => calls.push('prepare-overview');
    const workspaceSettings = {
        get_boolean: () => true,
        get_string: k => (k === 'gesture-swipe3-down' ? 'show-desktop' : 'none'),
    };
    const wsSession = new GestureSession(workspaceSettings, actions, input);
    wsSession.swipe(BEGIN, 3, 0, 0, 0);
    equal(wsSession.swipe(UPDATE, 3, 30, 0, 10), false, 'unbound horizontal swipe propagates');
    equal(calls, [], 'unbound horizontal workspace swipe does not call prepareOverview');
    wsSession.swipe(END, 3, 0, 0, 20);
    wsSession.swipe(BEGIN, 3, 0, 0, 30);
    equal(wsSession.swipe(UPDATE, 3, 0, -30, 40), false, 'unbound up swipe propagates to GNOME');
    equal(calls, ['prepare-overview'], 'only unbound up swipe calls prepareOverview');
}
{
    const {input} = fixture();
    input.dragAllowed = () => false;
    input.mediaAllowed = () => true;
    const fired = [];
    let holdAction = 'show-desktop';
    const settings = {
        get_boolean: () => true,
        get_string: k => (k === 'gesture-hold4' ? holdAction : 'none'),
    };
    const actions = {
        'show-desktop': () => fired.push('show-desktop'),
        'next-window': () => fired.push('next-window'),
        'play-pause': () => fired.push('play-pause'),
    };
    const gs = new GestureSession(settings, actions, input);
    gs.hold(BEGIN, 4, 0);
    gs.hold(END, 4, 100);
    holdAction = 'next-window';
    gs.hold(BEGIN, 4, 200);
    gs.hold(END, 4, 300);
    equal(fired, [], 'hold4 ignores drag/window bindings when dragAllowed is false');
    holdAction = 'play-pause';
    gs.hold(BEGIN, 4, 400);
    gs.hold(END, 4, 500);
    equal(fired, ['play-pause'], 'hold4 still triggers media bindings while mediaAllowed is true');
}
{
    // Stepped 4-finger horizontal brightness & vertical kbd-brightness + stepped rotation
    const calls = [];
    const bindings = {
        'swipe4-left': 'brightness-down',
        'swipe4-right': 'brightness-up',
        'swipe4-up': 'kbd-brightness-up',
        'swipe4-down': 'kbd-brightness-down',
        'rotate-cw': 'volume-up',
        'rotate-ccw': 'volume-down',
    };
    const {input} = fixture();
    const settings = {get_boolean: () => true, get_string: k => bindings[k.slice(8)] ?? 'none'};
    const actions = Object.fromEntries(
        ['brightness-up', 'brightness-down', 'kbd-brightness-up', 'kbd-brightness-down', 'volume-up', 'volume-down']
            .map(a => [a, () => calls.push(a)]),
    );
    const gs = new GestureSession(settings, actions, input);
    gs.swipe(BEGIN, 4, 0, 0, 0);
    equal(gs.swipe(UPDATE, 4, 57, 0, 50), true, 'horizontal stepped 4-finger swipe is consumed');
    gs.swipe(END, 4, 0, 0, 80);
    gs.swipe(BEGIN, 4, 0, 0, 100);
    gs.swipe(UPDATE, 4, 0, -29, 130);
    gs.swipe(END, 4, 0, 0, 150);
    gs.pinch(BEGIN, 2, 0, 1.0, 200);
    equal(gs.pinch(UPDATE, 2, 10, 1.0, 210), false, 'sub-15 deg rotation stays uncaptured');
    equal(gs.pinch(UPDATE, 2, 21, 1.0, 220), true, 'rotation >= 15 deg captures and steps');
    gs.pinch(UPDATE, 2, -16, 1.0, 230);
    gs.pinch(END, 2, 0, 1.0, 240);
    equal(calls, ['brightness-up', 'brightness-up', 'kbd-brightness-up', 'volume-up', 'volume-up', 'volume-down'],
        '4-finger brightness/kbd-brightness and stepped dial rotation fire cleanly');
}
{
    // evdev tap4 instant fire, dedup against hold(4) in both directions, double-tap timer, and 5-finger dispatch
    const calls = [];
    const scheduled = [];
    const cancelled = [];
    let nextId = 1;
    const timers = {
        schedule: (ms, fn) => {
            const id = nextId++;
            scheduled.push({id, ms, fn});
            return id;
        },
        cancelTimer: id => cancelled.push(id),
    };
    const bindings = {hold4: 'pause-or-mute', tap5: 'mic-mute', 'swipe5-up': 'cycle-profile'};
    const {input} = fixture();
    const settings = {get_boolean: () => true, get_string: k => bindings[k.slice(8)] ?? 'none'};
    const actions = Object.fromEntries(
        ['pause-or-mute', 'mic-mute', 'cycle-profile', 'volume-mute'].map(a => [a, () => calls.push(a)]),
    );
    const gs = new GestureSession(settings, actions, input, timers);

    // Without tap4-double bound, tap4 fires immediately (no timer)
    equal(gs.evdevGesture('tap4', 100), true, 'evdev tap4 fires immediately');
    equal([calls, scheduled.length], [['pause-or-mute'], 0], 'no double-tap delay when unbound');
    // hold(4) arriving 200ms later is deduplicated
    gs.hold(BEGIN, 4, 150);
    gs.hold(END, 4, 300);
    equal(calls, ['pause-or-mute'], 'hold4 after evdev tap4 within 500 ms is deduped');

    // Reverse order: hold(4) first, evdev tap4 within 500ms deduped
    gs.hold(BEGIN, 4, 1000);
    gs.hold(END, 4, 1100);
    equal(gs.evdevGesture('tap4', 1200), false, 'evdev tap4 after hold4 within 500 ms is deduped');
    equal(calls.length, 2, 'only one tap fired for hold+evdev pair');

    // 5-finger gestures dispatch directly
    equal(gs.evdevGesture('tap5', 2000), true, 'tap5 dispatches');
    equal(gs.evdevGesture('swipe5-up', 2100), true, 'swipe5-up dispatches');
    equal(calls.slice(2), ['mic-mute', 'cycle-profile'], '5-finger actions ran');

    // With tap4-double bound: single tap waits, second tap cancels timer and runs double action
    bindings['tap4-double'] = 'volume-mute';
    gs.evdevGesture('tap4', 3000);
    equal([calls.length, scheduled.length], [4, 1], 'single tap schedules 260ms timer');
    scheduled[0].fn();
    equal(calls.at(-1), 'pause-or-mute', 'expired timer fires single-tap action');
    gs.evdevGesture('tap4', 4000);
    gs.evdevGesture('tap4', 4150);
    equal([cancelled.length, calls.at(-1)], [1, 'volume-mute'], 'second tap cancels timer and fires double-tap');
}
{
    // Without timers supplied (no global setTimeout in GJS), single tap fires without throwing.
    const calls = [];
    const bindings = {hold4: 'pause-or-mute', 'tap4-double': 'volume-mute'};
    const {input} = fixture();
    const settings = {get_boolean: () => true, get_string: k => bindings[k.slice(8)] ?? 'none'};
    const actions = {
        'pause-or-mute': () => calls.push('pause-or-mute'),
        'volume-mute': () => calls.push('volume-mute'),
    };
    const gs = new GestureSession(settings, actions, input);
    equal(gs.evdevGesture('tap4', 100), true, 'tap4 without timers succeeds without setTimeout');
    equal(calls, ['pause-or-mute'], 'tap4 without timers fires single-tap immediately');
}

print(`gesture session: ${passed} passed, 0 failed`);
