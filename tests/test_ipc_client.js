// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda
// Unit and Unix-socket integration tests for the extension's v1 IPC client.
// Run: gjs -m tests/test_ipc_client.js

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

import {
    DaemonIpcSource, IPC_VERSION, MAX_SERVER_LINE, nextBackoffMs, parseIpcFrame, readStatusFile,
} from '../extension/asusius-quick@hamza-gouda/ipc.js';

let passed = 0;
let failed = 0;
function ok(cond, msg) {
    if (cond) {
        passed++;
    } else {
        failed++;
        print(`FAIL ${msg}`);
    }
}
const eq = (a, b, msg) => ok(JSON.stringify(a) === JSON.stringify(b), `${msg}: ${JSON.stringify(a)} vs ${JSON.stringify(b)}`);

// 1. Exponential backoff calculation
eq(nextBackoffMs(0, 500, 15000), 500, 'backoff attempt 0');
eq(nextBackoffMs(1, 500, 15000), 1000, 'backoff attempt 1');
eq(nextBackoffMs(3, 500, 15000), 4000, 'backoff attempt 3');
eq(nextBackoffMs(10, 500, 15000), 15000, 'backoff capped');

// 2. Frame validation
eq(parseIpcFrame('{"v":1,"event":"profile_changed","data":{"profile":"quiet"}}')?.event, 'profile_changed', 'valid v1 frame');
ok(parseIpcFrame('{"v":2,"event":"profile_changed"}') === null, 'wrong IPC version rejected');
ok(parseIpcFrame('{not json') === null, 'invalid JSON rejected');
ok(parseIpcFrame('   ') === null, 'blank line rejected');
ok(parseIpcFrame('x'.repeat(MAX_SERVER_LINE + 1)) === null, 'oversized server line rejected');

// 3. Fallback status.json reading + event state transitions (without touching real runtime)
const tmpDir = GLib.dir_make_tmp('asusius-gjs-ipc-XXXXXX');
const missingSock = GLib.build_filenamev([tmpDir, 'missing.sock']);
const statusFile = GLib.build_filenamev([tmpDir, 'status.json']);
GLib.file_set_contents(statusFile, JSON.stringify({pid: 999, running: true, profile: 'balanced'}));
eq(readStatusFile(statusFile)?.profile, 'balanced', 'readStatusFile parses JSON');

const manualSrc = new DaemonIpcSource({
    sockPath: missingSock,
    statusPath: statusFile,
    autoConnect: false,
});
manualSrc._refreshFallback();
eq([manualSrc.available, manualSrc.profile], [true, 'balanced'], 'fallback reads status.json');

let updates = 0;
const subId = manualSrc.connect(() => updates++);
manualSrc._handleMessage({v: IPC_VERSION, id: 'gjs-st', ok: true, data: {profile: 'quiet', active_scenario: 'night'}});
eq([manualSrc.profile, manualSrc.activeScenario], ['quiet', 'night'], 'status response updates state');
manualSrc._handleMessage({v: IPC_VERSION, event: 'profile_changed', ts: 1.0, data: {profile: 'performance'}});
manualSrc._handleMessage({v: IPC_VERSION, event: 'scenario_changed', ts: 2.0, data: {id: 'gaming'}});
eq([manualSrc.profile, manualSrc.activeScenario, updates], ['performance', 'gaming', 3], 'events update state');
manualSrc._handleMessage({v: IPC_VERSION, event: 'scenario_changed', ts: 2.1, data: {scenario: 'quiet-study'}});
eq(manualSrc.activeScenario, 'quiet-study', 'scenario_changed reads data.scenario');
manualSrc._handleMessage({v: IPC_VERSION, event: 'scenario_changed', ts: 2.2, data: {scenario: null}});
eq(manualSrc.activeScenario, null, 'scenario_changed clears on null scenario');
manualSrc._handleMessage({v: IPC_VERSION, event: 'state_updated', ts: 2.3, data: {profile: 'quiet', battery_threshold: 80}});
eq([manualSrc.profile, manualSrc.chargeLimit], ['quiet', 80], 'state_updated updates profile and chargeLimit');

const missingStatusSrc = new DaemonIpcSource({
    sockPath: missingSock,
    statusPath: GLib.build_filenamev([tmpDir, 'nonexistent-status.json']),
    autoConnect: false,
});
missingStatusSrc.available = true;
missingStatusSrc.connected = true;
missingStatusSrc._handleMessage({v: IPC_VERSION, event: 'daemon_stopping', ts: 3.0, data: {}});
eq([missingStatusSrc.connected, missingStatusSrc.available], [false, false],
    'daemon_stopping disconnects without forcing available=true');
missingStatusSrc.destroy();

manualSrc.disconnect(subId);
manualSrc.destroy();
manualSrc.destroy(); // idempotent
ok(manualSrc._destroyed && manualSrc.size === 0, 'destroy cleans up cleanly');

// 4. Live Gio.SocketService Unix socket stream + request test
const liveSock = GLib.build_filenamev([tmpDir, 'ipc.sock']);
const service = new Gio.SocketService();
service.add_address(Gio.UnixSocketAddress.new(liveSock), Gio.SocketType.STREAM, Gio.SocketProtocol.DEFAULT, null);

const openConns = [];
const srvSig = service.connect('incoming', (_svc, conn) => {
    openConns.push(conn);
    const inp = new Gio.DataInputStream({base_stream: conn.get_input_stream(), close_base_stream: false});
    const out = conn.get_output_stream();
    const readLoop = () => {
        inp.read_line_async(GLib.PRIORITY_DEFAULT, null, (s, r) => {
            try {
                const [bytes] = s.read_line_finish(r);
                if (!bytes)
                    return;
                const req = JSON.parse(new TextDecoder('utf-8').decode(bytes));
                if (req.op === 'subscribe') {
                    const ack = `${JSON.stringify({v: 1, id: req.id, ok: true, data: {subscribed: true}})}\n`;
                    const ev = `${JSON.stringify({v: 1, event: 'profile_changed', ts: 1.0, data: {profile: 'performance'}})}\n`;
                    out.write_all(new TextEncoder().encode(ack + ev), null);
                } else if (req.op === 'status') {
                    const resp = `${JSON.stringify({v: 1, id: req.id, ok: true, data: {profile: 'performance'}})}\n`;
                    out.write_all(new TextEncoder().encode(resp), null);
                } else if (req.op === 'ping') {
                    const resp = `${JSON.stringify({v: 1, id: req.id, ok: true, data: {pong: true}})}\n`;
                    out.write_all(new TextEncoder().encode(resp), null);
                }
                readLoop();
            } catch {
                // client closed
            }
        });
    };
    readLoop();
    return false;
});
service.start();

const loop = GLib.MainLoop.new(null, false);
const liveSrc = new DaemonIpcSource({
    sockPath: liveSock,
    statusPath: statusFile,
    autoConnect: true,
});

let pingReply = null;
let liveDone = false;
const liveCheckId = liveSrc.connect(() => {
    if (liveSrc.lastEvent?.event === 'profile_changed' && !liveDone) {
        liveDone = true;
        liveSrc.request('ping', {}, (err, data) => {
            ok(err === null && data?.pong === true, 'one-shot request ping succeeds');
            pingReply = data;
            loop.quit();
        });
    }
});
const timeoutId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 3000, () => {
    loop.quit();
    return GLib.SOURCE_REMOVE;
});
loop.run();
GLib.source_remove(timeoutId);
liveSrc.disconnect(liveCheckId);
liveSrc.destroy();

service.disconnect(srvSig);
for (const c of openConns) {
    try {
        c.close(null);
    } catch {
        // ignore
    }
}
service.stop();
service.close();

ok(liveDone && pingReply?.pong === true, 'live Unix socket push event + ping verified');
eq(liveSrc.profile, 'performance', 'live profile updated from event stream');
ok(liveSrc.connected === false && liveSrc.size === 0, 'live source destroyed without leaks');

// 5. Pending request() is cancelled cleanly on destroy() and never invokes late callback.
{
    const cancelSrc = new DaemonIpcSource({
        sockPath: liveSock,
        statusPath: statusFile,
        autoConnect: false,
    });
    let lateCalled = false;
    cancelSrc.request('status', {}, () => { lateCalled = true; });
    ok(cancelSrc._requestCancellables.size === 1, 'pending request registers cancellable');
    cancelSrc.destroy();
    ok(cancelSrc._requestCancellables.size === 0, 'destroy cancels and clears pending request cancellables');
    const waitLoop = GLib.MainLoop.new(null, false);
    let waitId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 80, () => {
        waitId = 0;
        waitLoop.quit();
        return GLib.SOURCE_REMOVE;
    });
    waitLoop.run();
    if (waitId)
        GLib.Source.remove(waitId);
    ok(!lateCalled, 'cancelled request callback does not fire after destroy');
}

try {
    GLib.unlink(missingSock);
} catch { /* ignore */ }
try {
    GLib.unlink(liveSock);
} catch { /* ignore */ }
try {
    GLib.unlink(statusFile);
} catch { /* ignore */ }
try {
    GLib.rmdir(tmpDir);
} catch { /* ignore */ }

const extPath = GLib.build_filenamev([
    GLib.get_current_dir(), 'extension', 'asusius-quick@hamza-gouda', 'extension.js',
]);
const [loadedExt, extBytes] = GLib.file_get_contents(extPath);
ok(loadedExt, 'read extension.js for E3 IPC loop guard');
const extSource = loadedExt ? new TextDecoder('utf-8').decode(extBytes) : '';
ok(!extSource.includes('new DaemonIpcSource'),
    'E3 extension.js must not eagerly construct an unused DaemonIpcSource reconnect loop');

// 6. Stale fallback state clears when daemon stops, and backoff does not reset before a valid frame.
{
    const staleSrc = new DaemonIpcSource({
        sockPath: missingSock,
        statusPath: statusFile,
        autoConnect: false,
    });
    staleSrc._applyFallbackStatus({running: true, profile: 'quiet', active_scenario: 's1', battery_threshold: 80});
    eq(staleSrc.chargeLimit, 80, 'fallback captures charge limit when running');
    staleSrc._applyFallbackStatus({running: false});
    ok(staleSrc.available === false && staleSrc.chargeLimit === null && staleSrc.profile === null && staleSrc.activeScenario === null,
        'fallback clears stale chargeLimit, profile, and scenario when stopped');

    staleSrc._attempt = 3;
    staleSrc._handleMessage({v: IPC_VERSION, ok: true, data: {profile: 'balanced'}});
    eq(staleSrc._attempt, 0, 'backoff resets only after valid v1 frame');
    staleSrc.destroy();
}

print(`${passed} passed, ${failed} failed`);
if (failed)
    System.exit(1);
