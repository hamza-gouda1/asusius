// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda
// Automated EGO (extensions.gnome.org) compliance & teardown checks.
// Run: gjs -m tests/test_ego_compliance.js

import GLib from 'gi://GLib';
import System from 'system';

import {GestureWatcher} from '../extension/asusius-quick@hamza-gouda/gestures.js';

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

const extDir = GLib.build_filenamev([GLib.get_current_dir(), 'extension', 'asusius-quick@hamza-gouda']);

function readText(rel) {
    const path = GLib.build_filenamev([extDir, rel]);
    const [loaded, bytes] = GLib.file_get_contents(path);
    if (!loaded)
        throw new Error(`failed to read ${path}`);
    return new TextDecoder('utf-8').decode(bytes);
}

function stripComments(src) {
    return src
        .replace(/\/\*[\s\S]*?\*\//g, ' ')
        .replace(/(^|[^:])\/\/.*$/gm, '$1');
}

// 1. metadata.json checks
const meta = JSON.parse(readText('metadata.json'));
ok(meta.uuid === 'asusius-quick@hamza-gouda', 'metadata uuid matches directory');
const uuidDomain = String(meta.uuid).split('@').slice(1).join('@').toLowerCase();
const uuidLabels = uuidDomain.split('.');
const usesGnomeNamespace = uuidLabels.length >= 2 &&
    uuidLabels[uuidLabels.length - 2] === 'gnome' &&
    uuidLabels[uuidLabels.length - 1] === 'org';
ok(!usesGnomeNamespace, 'metadata uuid avoids gnome.org namespace');
ok(typeof meta.url === 'string' && meta.url.startsWith('https://'), 'metadata url is https');
ok(Array.isArray(meta['shell-version']) && meta['shell-version'].length > 0, 'shell-version non-empty');
ok(meta['shell-version'].every(v => {
    const n = Number(v);
    return Number.isInteger(n) && n >= 45 && n <= 49;
}), 'shell-version entries are 45..49');
ok(String(meta['settings-schema']).startsWith('org.gnome.shell.extensions.'), 'settings-schema prefix valid');

// 2. Schema XML exists and matches metadata
const schemaXml = readText(`schemas/${meta['settings-schema']}.gschema.xml`);
ok(schemaXml.includes(`id="${meta['settings-schema']}"`), 'schema XML id matches settings-schema');
ok(schemaXml.includes('path="/org/gnome/shell/extensions/asusius-quick/"'), 'schema XML path valid');

// 3. Static JS scan across all extension modules
const jsModules = [
    'dbus.js', 'desktop.js', 'drag_desktop.js', 'drag_switcher.js',
    'extension.js', 'gesture_input.js', 'gesture_logic.js', 'gesture_session.js',
    'gestures.js', 'ipc.js', 'profiles.js',
];
const forbidden = [
    ['legacy imports.*', /\bimports\.(?:gi|misc|ui|mainloop|byteArray|signals)\b/],
    ['eval()', /\beval\s*\(/],
    ['new Function()', /\bnew\s+Function\s*\(/],
    ['setTimeout()', /\bsetTimeout\s*\(/],
    ['setInterval()', /\bsetInterval\s*\(/],
    ['clearTimeout()', /\bclearTimeout\s*\(/],
    ['clearInterval()', /\bclearInterval\s*\(/],
    ['pkexec', /\bpkexec\b/],
    ['Gio.Subprocess', /\bGio\.Subprocess\b/],
    ['GLib.spawn_*', /\bGLib\.spawn_/],
    ['disallowed gi:// import', /['"]gi:\/\/(?:Gtk|Gdk|Adw|Soup)(?:\b|['"])/],
    ['ExtensionUtils', /\bExtensionUtils\b/],
    ['Mainloop', /\bMainloop\b/],
    ['ByteArray', /\bByteArray\b/],
    ['global.log()', /\bglobal\.log\s*\(/],
    ['print()', /(?<![.\w$])print\s*\(/],
    ['console.log()', /\bconsole\.log\s*\(/],
];

const codeByName = new Map();
for (const file of jsModules) {
    const code = stripComments(readText(file));
    codeByName.set(file, code);
    for (const [label, re] of forbidden)
        ok(!re.test(code), `${file} has no forbidden pattern: ${label}`);
    if (code.includes('GLib.timeout_add') || code.includes('GLib.idle_add'))
        ok(code.includes('GLib.Source.remove'), `${file} removes GLib sources via GLib.Source.remove`);
}

// 4. Relative import reachability from extension.js
const seen = new Set();
const queue = ['extension.js'];
const importRe = /(?:import|export)\s+(?:[^'"]*?\s+from\s+)?['"]\.\/([^'"]+\.js)['"]/g;
while (queue.length > 0) {
    const cur = queue.pop();
    if (seen.has(cur))
        continue;
    seen.add(cur);
    const code = codeByName.get(cur) ?? '';
    for (const match of code.matchAll(importRe)) {
        const dep = match[1];
        ok(codeByName.has(dep), `${cur} imports known module ${dep}`);
        if (!seen.has(dep))
            queue.push(dep);
    }
}
for (const file of jsModules)
    ok(seen.has(file), `${file} is reachable from extension.js`);

// 5. Teardown invariants
const extCode = codeByName.get('extension.js');
ok(/export\s+default\s+class\s+\w+\s+extends\s+Extension\b/.test(extCode), 'extension.js exports Extension subclass');
ok(extCode.includes('this._settings = null'), 'extension.js nulls this._settings on disable');
const dbusCode = codeByName.get('dbus.js');
ok(dbusCode.includes('Gio.bus_unwatch_name'), 'dbus.js unwatches bus names');
const giCode = codeByName.get('gesture_input.js');
ok(giCode.includes('new Gio.Cancellable()') && giCode.includes('cancellable.cancel()'),
    'gesture_input.js cancels pauseOrMute D-Bus calls on destroy');
const ipcCode = codeByName.get('ipc.js');
ok(ipcCode.includes('_requestCancellables') && ipcCode.includes('c.cancel()'),
    'ipc.js cancels in-flight request cancellables on destroy');

// 6. Runtime test: GestureWatcher.disable() destroys actions even when enable() was never called
{
    let destroyed = 0;
    const watcher = new GestureWatcher({
        settings: {get_boolean: () => false, get_string: () => 'none'},
        stage: {connect: () => 1, disconnect: () => {}},
        actions: {destroy: () => { destroyed++; }},
        clutter: {EventType: {TOUCHPAD_SWIPE: 14, TOUCHPAD_PINCH: 13}, EVENT_PROPAGATE: false, EVENT_STOP: true},
        log: () => {},
        debug: () => {},
    });
    watcher.disable();
    ok(destroyed === 1, 'GestureWatcher.disable() calls actions.destroy() even without prior enable()');
}

print(`${passed} passed, ${failed} failed`);
System.exit(failed ? 1 : 0);
