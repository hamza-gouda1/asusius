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
        this._connection = null;
        this._input = null;
        this._output = null;

        this.available = false;
        this.connected = false;
        this.profile = null;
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

    _onConnected(conn, cancellable) {
        this._connection = conn;
        this._input = new Gio.DataInputStream({
            base_stream: conn.get_input_stream(),
            close_base_stream: false,
        });
        this._output = conn.get_output_stream();
        this.connected = true;
        this.available = true;
        this._attempt = 0;

        const initFrames =
            `${JSON.stringify({v: IPC_VERSION, id: 'gjs-sub', op: 'subscribe', params: {}})}\n` +
            `${JSON.stringify({v: IPC_VERSION, id: 'gjs-st', op: 'status', params: {}})}\n`;
        try {
            const bytes = new TextEncoder().encode(initFrames);
            this._output.write_all(bytes, cancellable);
            this._readNextLine(cancellable);
        } catch {
            this._handleDisconnect();
        }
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
        if (typeof msg.event === 'string') {
            this.lastEvent = msg;
            if (msg.event === 'profile_changed' && typeof msg.data?.profile === 'string')
                this.profile = msg.data.profile;
            else if (msg.event === 'scenario_changed')
                this.activeScenario = msg.data?.id ?? null;
            else if (msg.event === 'state_updated' && typeof msg.data?.profile === 'string')
                this.profile = msg.data.profile;
            else if (msg.event === 'daemon_stopping') {
                this._handleDisconnect();
                return;
            }
            this.available = true;
            this.emit();
        } else if (msg.ok && msg.data && typeof msg.data === 'object') {
            if (typeof msg.data.profile === 'string')
                this.profile = msg.data.profile;
            if (msg.data.active_scenario !== undefined)
                this.activeScenario = msg.data.active_scenario ?? null;
            this.available = true;
            this.emit();
        }
    }

    _refreshFallback() {
        const st = readStatusFile(this._statusPath);
        if (st && st.running !== false) {
            if (typeof st.profile === 'string')
                this.profile = st.profile;
            this.available = true;
        } else {
            this.available = false;
        }
        this.emit();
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
            GLib.source_remove(this._reconnectId);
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
        const client = new Gio.SocketClient();
        const addr = Gio.UnixSocketAddress.new(this._sockPath);
        client.connect_async(addr, cancellable, (_c, res) => {
            let conn = null;
            try {
                conn = client.connect_finish(res);
                const req = `${JSON.stringify({v: IPC_VERSION, id: `gjs-${Date.now()}`, op, params})}\n`;
                conn.get_output_stream().write_all(new TextEncoder().encode(req), cancellable);
                const inp = new Gio.DataInputStream({
                    base_stream: conn.get_input_stream(),
                    close_base_stream: true,
                });
                inp.read_line_async(GLib.PRIORITY_DEFAULT, cancellable, (s, r2) => {
                    try {
                        const [lineBytes] = s.read_line_finish(r2);
                        const resp = lineBytes ? parseIpcFrame(new TextDecoder('utf-8').decode(lineBytes)) : null;
                        if (resp && resp.ok)
                            done?.(null, resp.data ?? {});
                        else
                            done?.(new Error(resp?.error?.message ?? 'IPC request failed'));
                    } catch (e) {
                        done?.(e);
                    } finally {
                        try {
                            conn?.close(null);
                        } catch {
                            // ignore
                        }
                    }
                });
            } catch (e) {
                try {
                    conn?.close(null);
                } catch {
                    // ignore
                }
                done?.(e);
            }
        });
    }

    destroy() {
        if (this._destroyed)
            return;
        this._destroyed = true;
        this._clearReconnect();
        this._dropConnection();
        this.connected = false;
        this.available = false;
        this.clear();
    }
}

export function createDaemonIpcSource(options = {}) {
    return new DaemonIpcSource(options);
}
