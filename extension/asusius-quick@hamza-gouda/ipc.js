// Copyright (C) Hamza Gouda
// SPDX-License-Identifier: GPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Hamza Gouda
//
// Asynchronous Unix-socket (`ipc.sock`) v1 NDJSON client for asusiusd with
// status.json fallback and exponential-backoff reconnection.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import {Emitter} from './profiles.js';

export const IPC_VERSION = 1;
export const MAX_SERVER_LINE = 1024 * 1024;

export function defaultSocketPath() {
    const rt = GLib.get_user_runtime_dir();
    return GLib.build_filenamev([rt, 'asusius', 'ipc.sock']);
}

export function defaultStatusPath() {
    const rt = GLib.get_user_runtime_dir();
    return GLib.build_filenamev([rt, 'asusius', 'status.json']);
}

export function nextBackoffMs(attempt, baseMs = 500, maxMs = 15000) {
    const exp = Math.min(Math.max(0, attempt), 8);
    return Math.min(maxMs, baseMs * Math.pow(2, exp));
}

export function parseIpcFrame(line) {
    if (typeof line !== 'string' || !line.trim() || line.length > MAX_SERVER_LINE)
        return null;
    try {
        const obj = JSON.parse(line);
        if (!obj || typeof obj !== 'object' || obj.v !== IPC_VERSION)
            return null;
        return obj;
    } catch {
        return null;
    }
}

export function readStatusFile(path) {
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        if (!ok || !bytes)
            return null;
        const text = new TextDecoder('utf-8').decode(bytes);
        const data = JSON.parse(text);
        return data && typeof data === 'object' ? data : null;
    } catch {
        return null;
    }
}

/**
 * Watches `$XDG_RUNTIME_DIR/asusius/ipc.sock` (or an injected path) for push
 * NDJSON events from `asusiusd`, falling back cleanly to `status.json`.
 */
export class DaemonIpcSource extends Emitter {
    constructor(options = {}) {
        super();
        this._sockPath = options.sockPath ?? defaultSocketPath();
        this._statusPath = options.statusPath ?? defaultStatusPath();
        this._baseBackoffMs = options.baseBackoffMs ?? 500;
        this._maxBackoffMs = options.maxBackoffMs ?? 15000;
        this._autoConnect = options.autoConnect ?? true;

        this._destroyed = false;
        this._attempt = 0;
        this._reconnectId = 0;
        this._cancellable = null;
        this._requestCancellables = new Set();
        this._connection = null;
        this._input = null;
        this._output = null;

        this.available = false;
        this.connected = false;
        this.profile = null;
        this.choices = ['quiet', 'balanced', 'performance'];
        this.chargeLimit = null;
        this.activeScenario = null;
        this.lastEvent = null;

        if (this._autoConnect)
            this.connectNow();
    }

    connectNow() {
        if (this._destroyed || this.connected)
            return;
        this._clearReconnect();
        this._dropConnection();
        if (!GLib.file_test(this._sockPath, GLib.FileTest.EXISTS)) {
            this._refreshFallback();
            this._scheduleReconnect();
            return;
        }
        const cancellable = new Gio.Cancellable();
        this._cancellable = cancellable;
        const client = new Gio.SocketClient();
        const addr = Gio.UnixSocketAddress.new(this._sockPath);
        client.connect_async(addr, cancellable, (_c, res) => {
            try {
                const conn = client.connect_finish(res);
                if (this._destroyed || cancellable.is_cancelled()) {
                    conn.close(null);
                    return;
                }
                this._onConnected(conn, cancellable);
            } catch {
                if (!this._destroyed && !cancellable.is_cancelled()) {
                    this._refreshFallback();
                    this._scheduleReconnect();
                }
            }
        });
    }

    _writeAllAsync(stream, bytes, cancellable, cb) {
        if (typeof stream.write_all_async === 'function') {
            stream.write_all_async(bytes, GLib.PRIORITY_DEFAULT, cancellable, (s, res) => {
                try {
                    s.write_all_finish(res);
                    cb(null);
                } catch (e) {
                    cb(e);
                }
            });
        } else {
            try {
                stream.write_all(bytes, cancellable);
                cb(null);
            } catch (e) {
                cb(e);
            }
        }
    }

    _onConnected(conn, cancellable) {
        this._connection = conn;
        this._input = new Gio.DataInputStream({
            base_stream: conn.get_input_stream(),
            close_base_stream: false,
        });
        this._output = conn.get_output_stream();
        this.connected = true;
        this.available = true;

        const initFrames =
            `${JSON.stringify({v: IPC_VERSION, id: 'gjs-sub', op: 'subscribe', params: {}})}\n` +
            `${JSON.stringify({v: IPC_VERSION, id: 'gjs-st', op: 'status', params: {}})}\n`;
        const bytes = new TextEncoder().encode(initFrames);
        this._writeAllAsync(this._output, bytes, cancellable, err => {
            if (err) {
                if (!this._destroyed && !cancellable.is_cancelled())
                    this._handleDisconnect();
                return;
            }
            this._readNextLine(cancellable);
        });
    }

    _readNextLine(cancellable) {
        if (this._destroyed || !this._input || cancellable.is_cancelled())
            return;
        this._input.read_line_async(GLib.PRIORITY_DEFAULT, cancellable, (stream, res) => {
            try {
                const [lineBytes] = stream.read_line_finish(res);
                if (lineBytes === null) {
                    this._handleDisconnect();
                    return;
                }
                const line = new TextDecoder('utf-8').decode(lineBytes);
                const msg = parseIpcFrame(line);
                if (msg)
                    this._handleMessage(msg);
                this._readNextLine(cancellable);
            } catch {
                if (!this._destroyed && !cancellable.is_cancelled())
                    this._handleDisconnect();
            }
        });
    }

    _handleMessage(msg) {
        this._attempt = 0;
        if (typeof msg.event === 'string') {
            this.lastEvent = msg;
            if (msg.event === 'profile_changed' && typeof msg.data?.profile === 'string')
                this.profile = msg.data.profile;
            else if (msg.event === 'scenario_changed')
                this.activeScenario = msg.data?.scenario ?? msg.data?.id ?? null;
            else if (msg.event === 'state_updated') {
                if (typeof msg.data?.profile === 'string')
                    this.profile = msg.data.profile;
                if (msg.data?.active_scenario !== undefined)
                    this.activeScenario = msg.data.active_scenario ?? null;
                if (typeof msg.data?.battery_threshold === 'number')
                    this.chargeLimit = msg.data.battery_threshold;
            } else if (msg.event === 'daemon_stopping') {
                this.lastEvent = null;
                this._handleDisconnect();
                return;
            }
            this.available = true;
            this.emit();
            this.lastEvent = null;
        } else if (msg.ok && msg.data && typeof msg.data === 'object') {
            if (typeof msg.data.profile === 'string')
                this.profile = msg.data.profile;
            if (msg.data.active_scenario !== undefined)
                this.activeScenario = msg.data.active_scenario ?? null;
            if (typeof msg.data.battery_threshold === 'number')
                this.chargeLimit = msg.data.battery_threshold;
            this.available = true;
            this.emit();
        }
    }

    refreshFallback() {
        this._refreshFallbackAsync();
    }

    _applyFallbackStatus(st) {
        if (st && st.running !== false) {
            if (typeof st.profile === 'string')
                this.profile = st.profile;
            if (st.active_scenario !== undefined)
                this.activeScenario = st.active_scenario ?? null;
            if (typeof st.battery_threshold === 'number')
                this.chargeLimit = st.battery_threshold;
            this.available = true;
        } else {
            this.available = false;
            this.profile = null;
            this.activeScenario = null;
            this.chargeLimit = null;
        }
        this.emit();
    }

    _refreshFallback() {
        this._applyFallbackStatus(readStatusFile(this._statusPath));
    }

    _refreshFallbackAsync() {
        if (this._destroyed || !this._statusPath)
            return;
        const cancellable = new Gio.Cancellable();
        this._requestCancellables.add(cancellable);
        const file = Gio.File.new_for_path(this._statusPath);
        file.load_contents_async(cancellable, (f, res) => {
            this._requestCancellables.delete(cancellable);
            if (this._destroyed || cancellable.is_cancelled())
                return;
            let st = null;
            try {
                const [ok, bytes] = f.load_contents_finish(res);
                if (ok && bytes) {
                    const data = JSON.parse(new TextDecoder('utf-8').decode(bytes));
                    if (data && typeof data === 'object')
                        st = data;
                }
            } catch {
                st = null;
            }
            this._applyFallbackStatus(st);
        });
    }

    set(profile, done = null) {
        this.request('set_profile', {profile}, err => {
            if (this._destroyed)
                return;
            if (!err) {
                this.profile = profile;
                this.emit();
            }
            done?.(err ?? null);
        });
    }

    _handleDisconnect() {
        this._dropConnection();
        this.connected = false;
        this._refreshFallback();
        this._scheduleReconnect();
    }

    _scheduleReconnect() {
        if (this._destroyed || this._reconnectId)
            return;
        const delayMs = nextBackoffMs(this._attempt++, this._baseBackoffMs, this._maxBackoffMs);
        const id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, delayMs, () => {
            this._reconnectId = 0;
            if (!this._destroyed)
                this.connectNow();
            return GLib.SOURCE_REMOVE;
        });
        GLib.Source.set_name_by_id(id, '[asusius-quick] ipc reconnect');
        this._reconnectId = id;
    }

    _clearReconnect() {
        if (this._reconnectId) {
            GLib.Source.remove(this._reconnectId);
            this._reconnectId = 0;
        }
    }

    _dropConnection() {
        if (this._cancellable) {
            this._cancellable.cancel();
            this._cancellable = null;
        }
        try {
            this._input?.close(null);
        } catch {
            // ignore
        }
        this._input = null;
        this._output = null;
        try {
            this._connection?.close(null);
        } catch {
            // ignore
        }
        this._connection = null;
    }

    request(op, params = {}, done = null) {
        if (this._destroyed || !GLib.file_test(this._sockPath, GLib.FileTest.EXISTS)) {
            done?.(new Error('IPC socket unavailable'));
            return;
        }
        const cancellable = new Gio.Cancellable();
        this._requestCancellables.add(cancellable);
        const client = new Gio.SocketClient();
        client.set_timeout(5);
        const addr = Gio.UnixSocketAddress.new(this._sockPath);
        let conn = null;
        let inp = null;
        let finished = false;
        const finish = (err, data) => {
            if (finished)
                return;
            finished = true;
            this._requestCancellables.delete(cancellable);
            try {
                inp?.close(null);
            } catch {
                // ignore
            }
            inp = null;
            try {
                conn?.close(null);
            } catch {
                // ignore
            }
            conn = null;
            if (!this._destroyed && !cancellable.is_cancelled())
                done?.(err, data);
        };
        client.connect_async(addr, cancellable, (_c, res) => {
            try {
                conn = client.connect_finish(res);
                if (this._destroyed || cancellable.is_cancelled()) {
                    finish(new Error('cancelled'));
                    return;
                }
                const req = `${JSON.stringify({v: IPC_VERSION, id: `gjs-${Date.now()}`, op, params})}\n`;
                const bytes = new TextEncoder().encode(req);
                inp = new Gio.DataInputStream({
                    base_stream: conn.get_input_stream(),
                    close_base_stream: true,
                });
                this._writeAllAsync(conn.get_output_stream(), bytes, cancellable, writeErr => {
                    if (writeErr || this._destroyed || cancellable.is_cancelled()) {
                        finish(writeErr ?? new Error('cancelled'));
                        return;
                    }
                    inp.read_line_async(GLib.PRIORITY_DEFAULT, cancellable, (s, r2) => {
                        if (this._destroyed || cancellable.is_cancelled()) {
                            finish(new Error('cancelled'));
                            return;
                        }
                        try {
                            const [lineBytes] = s.read_line_finish(r2);
                            const resp = lineBytes ? parseIpcFrame(new TextDecoder('utf-8').decode(lineBytes)) : null;
                            if (resp && resp.ok)
                                finish(null, resp.data ?? {});
                            else
                                finish(new Error(resp?.error?.message ?? 'IPC request failed'));
                        } catch (e) {
                            finish(e);
                        }
                    });
                });
            } catch (e) {
                finish(e);
            }
        });
    }

    destroy() {
        if (this._destroyed)
            return;
        this._destroyed = true;
        this._clearReconnect();
        for (const c of [...this._requestCancellables])
            c.cancel();
        this._requestCancellables.clear();
        this._dropConnection();
        this.connected = false;
        this.available = false;
        this.clear();
    }
}

export function createDaemonIpcSource(options = {}) {
    return new DaemonIpcSource(options);
}
