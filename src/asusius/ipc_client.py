# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""Unix domain socket (`ipc.sock`) v1 NDJSON client with status.json fallback."""
from __future__ import annotations

import itertools
import json
import math
import socket
import threading
import time
from collections.abc import Callable
from pathlib import Path

from .automation.config import runtime_dir

IPC_VERSION = 1
MAX_CLIENT_LINE = 64 * 1024
MAX_SERVER_LINE = 1024 * 1024
STALE_S = 15.0
_REQ_SEQ = itertools.count(1)


class IpcError(RuntimeError):
    """Error returned by the daemon IPC server or framing validator."""

    def __init__(self, code: str, message: str) -> None:
        super().__init__(f"{code}: {message}")
        self.code = code
        self.message = message


def default_socket_path(runtime: Path | None = None) -> Path:
    return (runtime or runtime_dir()) / "ipc.sock"


def read_status_fallback(status_path: Path, now: float | None = None,
                         mono_now: float | None = None) -> dict:
    """Read `status.json` fallback when the Unix IPC socket is unavailable."""
    try:
        data = json.loads(status_path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {"running": False, "source": "fallback"}
    if not isinstance(data, dict):
        return {"running": False, "source": "fallback"}
    pid = data.get("pid")
    fresh = False
    try:
        if data.get("updated_mono") is not None:
            m_now = time.monotonic() if mono_now is None else mono_now
            mono = float(data["updated_mono"])
            fresh = math.isfinite(mono) and 0 <= m_now - mono < STALE_S
        else:
            t_now = time.time() if now is None else now
            stamp = float(data.get("updated_ts", 0))
            fresh = math.isfinite(stamp) and 0 <= t_now - stamp < STALE_S
    except (ValueError, TypeError, OverflowError):
        fresh = False
    data["running"] = bool(data.get("running", True) and isinstance(pid, int) and fresh)
    data.setdefault("source", "status.json")
    return data


def _read_ndjson_line(sock: socket.socket, buf: bytearray,
                      max_bytes: int = MAX_SERVER_LINE) -> str | None:
    while True:
        nl = buf.find(b"\n")
        if nl != -1:
            if nl > max_bytes:
                raise IpcError("frame_too_large", "IPC server frame exceeded 1 MiB")
            raw = bytes(buf[:nl])
            del buf[: nl + 1]
            return raw.decode("utf-8", errors="strict")
        if len(buf) > max_bytes:
            raise IpcError("frame_too_large", "IPC server frame exceeded 1 MiB")
        chunk = sock.recv(8192)
        if not chunk:
            if not buf:
                return None
            raw = bytes(buf)
            buf.clear()
            return raw.decode("utf-8", errors="strict")
        buf.extend(chunk)


class IpcClient:
    """Synchronous request/response client for `$XDG_RUNTIME_DIR/asusius/ipc.sock`."""

    def __init__(self, sock_path: Path | None = None, runtime: Path | None = None,
                 timeout_s: float = 2.0) -> None:
        self.runtime = runtime or runtime_dir()
        self.sock_path = sock_path or (self.runtime / "ipc.sock")
        self.timeout_s = max(0.05, float(timeout_s))

    def request(self, op: str, params: dict | None = None,
                req_id: str | None = None) -> dict:
        rid = req_id or f"py-{next(_REQ_SEQ)}"
        frame = json.dumps({
            "v": IPC_VERSION,
            "id": rid,
            "op": op,
            "params": params if params is not None else {},
        }, separators=(",", ":")).encode("utf-8") + b"\n"
        if len(frame) - 1 > MAX_CLIENT_LINE:
            raise IpcError("frame_too_large", "IPC request exceeds 64 KiB")

        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(self.timeout_s)
        try:
            sock.connect(str(self.sock_path))
            sock.sendall(frame)
            line = _read_ndjson_line(sock, bytearray())
        finally:
            sock.close()

        if line is None:
            raise IpcError("eof", "IPC server closed connection without response")
        try:
            resp = json.loads(line)
        except ValueError as exc:
            raise IpcError("invalid_json", f"malformed IPC response: {exc}") from exc
        if not isinstance(resp, dict) or resp.get("v") != IPC_VERSION:
            raise IpcError("invalid_version", "unexpected IPC response envelope")
        if not resp.get("ok"):
            err = resp.get("error") or {}
            raise IpcError(str(err.get("code", "error")), str(err.get("message", "IPC failed")))
        data = resp.get("data")
        return data if isinstance(data, dict) else {"value": data}

    def ping(self) -> dict:
        return self.request("ping")

    def status(self) -> dict:
        return self.request("status")

    def set_profile(self, profile: str) -> dict:
        return self.request("set_profile", {"profile": profile})

    def apply_scenario(self, scenario_id: str) -> dict:
        return self.request("apply_scenario", {"id": scenario_id})

    def get_culprits(self) -> dict:
        return self.request("get_culprits")

    def get_analytics(self) -> dict:
        return self.request("get_analytics")

    def reload(self) -> dict:
        return self.request("reload")

    def status_with_fallback(self) -> dict:
        try:
            data = self.status()
            if isinstance(data, dict):
                data.setdefault("source", "ipc")
                return data
        except (OSError, IpcError, ValueError):
            pass
        return read_status_fallback(self.runtime / "status.json")


class IpcSubscriber:
    """Background NDJSON event stream subscriber with exponential backoff reconnect."""

    def __init__(self, on_event: Callable[[dict], None],
                 sock_path: Path | None = None,
                 runtime: Path | None = None,
                 backoff_base: float = 0.25,
                 backoff_max: float = 8.0,
                 on_disconnect: Callable[[], None] | None = None) -> None:
        self.on_event = on_event
        self.on_disconnect = on_disconnect
        self.runtime = runtime or runtime_dir()
        self.sock_path = sock_path or (self.runtime / "ipc.sock")
        self.backoff_base = max(0.05, float(backoff_base))
        self.backoff_max = max(self.backoff_base, float(backoff_max))
        self._stop = threading.Event()
        self._lock = threading.Lock()
        self._sock: socket.socket | None = None
        self._thread: threading.Thread | None = None
        self.connected = False
        self.attempts = 0
        self.events_received = 0

    def next_backoff(self, attempt: int) -> float:
        return min(self.backoff_max, self.backoff_base * (2 ** min(max(0, attempt), 8)))

    def start(self) -> None:
        if self._thread is not None and self._thread.is_alive():
            return
        self._stop.clear()
        self._thread = threading.Thread(target=self._run, name="asusius-ipc-sub", daemon=True)
        self._thread.start()

    def close(self, timeout_s: float = 1.0) -> None:
        self._stop.set()
        with self._lock:
            sock = self._sock
            self._sock = None
        if sock is not None:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                sock.close()
            except OSError:
                pass
        if self._thread is not None and threading.current_thread() is not self._thread:
            self._thread.join(timeout=timeout_s)
        self._thread = None
        self.connected = False

    def _run(self) -> None:
        attempt = 0
        while not self._stop.is_set():
            self.attempts += 1
            sock: socket.socket | None = None
            try:
                if not self.sock_path.exists():
                    raise FileNotFoundError(self.sock_path)
                sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                sock.settimeout(2.0)
                sock.connect(str(self.sock_path))
                with self._lock:
                    if self._stop.is_set():
                        sock.close()
                        return
                    self._sock = sock
                req = json.dumps({"v": IPC_VERSION, "id": "sub", "op": "subscribe", "params": {}},
                                 separators=(",", ":")).encode("utf-8") + b"\n"
                sock.sendall(req)
                buf = bytearray()
                ack_line = _read_ndjson_line(sock, buf)
                if not ack_line:
                    raise IpcError("eof", "no subscribe ack")
                ack = json.loads(ack_line)
                if not ack.get("ok"):
                    raise IpcError("subscribe_failed", "subscribe rejected")

                sock.settimeout(None)
                self.connected = True
                attempt = 0
                while not self._stop.is_set():
                    line = _read_ndjson_line(sock, buf)
                    if line is None:
                        break
                    if not line.strip():
                        continue
                    try:
                        msg = json.loads(line)
                    except ValueError:
                        continue
                    if isinstance(msg, dict) and msg.get("v") == IPC_VERSION and "event" in msg:
                        self.events_received += 1
                        try:
                            self.on_event(msg)
                        except Exception:
                            pass
                        if msg.get("event") == "daemon_stopping":
                            break
            except (OSError, ValueError, IpcError):
                pass
            finally:
                was_connected = self.connected
                self.connected = False
                with self._lock:
                    if self._sock is sock:
                        self._sock = None
                if sock is not None:
                    try:
                        sock.close()
                    except OSError:
                        pass
                if was_connected and self.on_disconnect is not None and not self._stop.is_set():
                    try:
                        self.on_disconnect()
                    except Exception:
                        pass
            if self._stop.is_set():
                break
            delay = self.next_backoff(attempt)
            attempt += 1
            self._stop.wait(delay)
