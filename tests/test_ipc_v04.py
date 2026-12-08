# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""Tests for the v0.4.0 Unix IPC NDJSON client and subscriber."""
from __future__ import annotations

import json
import os
import socket
import tempfile
import threading
import time
import unittest
from pathlib import Path

from asusius.automation.service import DaemonClient
from asusius.ipc_client import (
    MAX_CLIENT_LINE,
    IpcClient,
    IpcError,
    IpcSubscriber,
    read_status_fallback,
)


def _start_mock_unix_server(sock_path: Path, handler):
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(str(sock_path))
    os.chmod(sock_path, 0o600)
    srv.listen(8)
    srv.settimeout(0.2)
    stop = threading.Event()

    def loop():
        while not stop.is_set():
            try:
                conn, _ = srv.accept()
            except TimeoutError:
                continue
            except OSError:
                break
            t = threading.Thread(target=handler, args=(conn, stop), daemon=True)
            t.start()

    thread = threading.Thread(target=loop, daemon=True)
    thread.start()
    return srv, stop, thread


class IpcClientTests(unittest.TestCase):
    def test_request_response_roundtrip_and_methods(self):
        with tempfile.TemporaryDirectory() as tmp:
            sock_path = Path(tmp) / "ipc.sock"
            seen_ops: list[tuple[str, dict]] = []

            def handle(conn: socket.socket, _stop: threading.Event):
                with conn:
                    line = conn.makefile("r", encoding="utf-8").readline()
                    req = json.loads(line)
                    seen_ops.append((req["op"], req.get("params", {})))
                    resp = {"v": 1, "id": req["id"], "ok": True, "data": {"op": req["op"]}}
                    conn.sendall((json.dumps(resp) + "\n").encode("utf-8"))

            srv, stop, thread = _start_mock_unix_server(sock_path, handle)
            try:
                client = IpcClient(sock_path=sock_path, runtime=Path(tmp))
                self.assertEqual(client.ping()["op"], "ping")
                self.assertEqual(client.status()["op"], "status")
                self.assertEqual(client.set_profile("performance")["op"], "set_profile")
                self.assertEqual(client.apply_scenario("gaming")["op"], "apply_scenario")
                self.assertEqual(client.get_culprits()["op"], "get_culprits")
                self.assertEqual(client.get_analytics()["op"], "get_analytics")
                self.assertEqual(client.reload()["op"], "reload")
                self.assertEqual(
                    seen_ops,
                    [
                        ("ping", {}),
                        ("status", {}),
                        ("set_profile", {"profile": "performance"}),
                        ("apply_scenario", {"id": "gaming"}),
                        ("get_culprits", {}),
                        ("get_analytics", {}),
                        ("reload", {}),
                    ],
                )
            finally:
                stop.set()
                srv.close()
                thread.join(timeout=1.0)

    def test_error_version_and_frame_size_guards(self):
        with tempfile.TemporaryDirectory() as tmp:
            sock_path = Path(tmp) / "ipc.sock"
            client = IpcClient(sock_path=sock_path, runtime=Path(tmp))
            with self.assertRaises(IpcError) as ctx:
                client.request("ping", {"blob": "x" * (MAX_CLIENT_LINE + 16)})
            self.assertEqual(ctx.exception.code, "frame_too_large")

            mode = ["err"]

            def handle(conn: socket.socket, _stop: threading.Event):
                with conn:
                    req = json.loads(conn.makefile("r", encoding="utf-8").readline())
                    if mode[0] == "err":
                        resp = {
                            "v": 1,
                            "id": req["id"],
                            "ok": False,
                            "error": {"code": "invalid_params", "message": "bad profile"},
                        }
                        conn.sendall((json.dumps(resp) + "\n").encode("utf-8"))
                    elif mode[0] == "bad_ver":
                        conn.sendall(b'{"v":99,"id":"1","ok":true,"data":{}}\n')
                    elif mode[0] == "bad_json":
                        conn.sendall(b"{broken\n")

            srv, stop, thread = _start_mock_unix_server(sock_path, handle)
            try:
                with self.assertRaises(IpcError) as c1:
                    client.ping()
                self.assertEqual(c1.exception.code, "invalid_params")

                mode[0] = "bad_ver"
                with self.assertRaises(IpcError) as c2:
                    client.ping()
                self.assertEqual(c2.exception.code, "invalid_version")

                mode[0] = "bad_json"
                with self.assertRaises(IpcError) as c3:
                    client.ping()
                self.assertEqual(c3.exception.code, "invalid_json")
            finally:
                stop.set()
                srv.close()
                thread.join(timeout=1.0)

    def test_status_fallback_fresh_and_stale(self):
        with tempfile.TemporaryDirectory() as tmp:
            rt = Path(tmp)
            st_file = rt / "status.json"
            client = IpcClient(runtime=rt)
            self.assertFalse(client.status_with_fallback()["running"])

            now = time.time()
            st_file.write_text(json.dumps({"pid": 123, "running": True, "updated_ts": now,
                                           "profile": "quiet"}))
            st = client.status_with_fallback()
            self.assertTrue(st["running"])
            self.assertEqual(st["profile"], "quiet")

            stale = read_status_fallback(st_file, now=now + 60.0)
            self.assertFalse(stale["running"])

    def test_daemon_client_prefers_ipc_and_falls_back(self):
        with tempfile.TemporaryDirectory() as tmp:
            rt = Path(tmp)
            sock_path = rt / "ipc.sock"
            st_file = rt / "status.json"
            st_file.write_text(json.dumps({"pid": os.getpid(), "running": True,
                                           "updated_ts": time.time(), "source": "file"}))
            dc = DaemonClient(runtime=rt, alive=lambda pid: pid == os.getpid())
            self.assertEqual(dc.status()["source"], "file")

            def handle(conn: socket.socket, _stop: threading.Event):
                with conn:
                    req = json.loads(conn.makefile("r", encoding="utf-8").readline())
                    resp = {
                        "v": 1,
                        "id": req["id"],
                        "ok": True,
                        "data": {"pid": os.getpid(), "running": True, "profile": "performance"},
                    }
                    conn.sendall((json.dumps(resp) + "\n").encode("utf-8"))

            srv, stop, thread = _start_mock_unix_server(sock_path, handle)
            try:
                st = dc.status()
                self.assertEqual(st["source"], "ipc")
                self.assertEqual(st["profile"], "performance")
            finally:
                stop.set()
                srv.close()
                thread.join(timeout=1.0)

    def test_subscriber_receives_streamed_events_and_backoff(self):
        with tempfile.TemporaryDirectory() as tmp:
            sock_path = Path(tmp) / "ipc.sock"
            received: list[dict] = []
            got_all = threading.Event()

            def handle(conn: socket.socket, stop: threading.Event):
                with conn:
                    req = json.loads(conn.makefile("r", encoding="utf-8").readline())
                    ack = {"v": 1, "id": req["id"], "ok": True, "data": {"subscribed": True}}
                    conn.sendall((json.dumps(ack) + "\n").encode("utf-8"))
                    ev1 = {"v": 1, "event": "profile_changed", "ts": 1.0,
                           "data": {"profile": "performance"}}
                    ev2 = {"v": 1, "event": "scenario_changed", "ts": 2.0,
                           "data": {"id": "gaming"}}
                    conn.sendall((json.dumps(ev1) + "\n" + json.dumps(ev2) + "\n").encode("utf-8"))
                    stop.wait(2.0)

            def on_ev(ev: dict):
                received.append(ev)
                if len(received) >= 2:
                    got_all.set()

            srv, stop, thread = _start_mock_unix_server(sock_path, handle)
            sub = IpcSubscriber(on_ev, sock_path=sock_path, runtime=Path(tmp),
                                backoff_base=0.05, backoff_max=0.4)
            self.assertEqual(sub.next_backoff(0), 0.05)
            self.assertEqual(sub.next_backoff(1), 0.1)
            self.assertEqual(sub.next_backoff(4), 0.4)
            try:
                sub.start()
                self.assertTrue(got_all.wait(2.5), f"expected 2 events, got {received}")
                self.assertEqual([e["event"] for e in received],
                                 ["profile_changed", "scenario_changed"])
            finally:
                sub.close(timeout_s=1.0)
                stop.set()
                srv.close()
                thread.join(timeout=1.0)
                self.assertFalse(sub.connected)
