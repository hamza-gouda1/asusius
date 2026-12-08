# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""Tests for v0.4.0 Group A update upgrades: preflight probe, snapd 180s, CVEs, selection."""
from __future__ import annotations

import http.server
import os
import socket
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

from asusius.updates import actions, changelog, history, preflight, snap
from asusius.updates.model import UpdateItem


class TestSnapdTimeouts(unittest.TestCase):
    def test_interactive_timeout_constant_is_180s_and_read_is_30s(self):
        self.assertEqual(snap.TIMEOUT_S, 30)
        self.assertEqual(snap.INTERACTIVE_TIMEOUT_S, 180)

    def test_snapd_helper_picks_180s_when_interactive_and_30s_otherwise(self):
        captured = []

        class _FakeConn:
            def __init__(self, path, timeout):
                captured.append(timeout)

            def request(self, *a, **kw):
                pass

            def getresponse(self):
                class R:
                    def read(self_inner):
                        return b'{"type":"sync","result":{}}'

                return R()

            def close(self):
                pass

        with mock.patch.object(snap, "_UnixHTTP", _FakeConn):
            snap.snapd("GET", "/v2/snaps", interactive=False)
            snap.snapd("POST", "/v2/snaps", {"action": "refresh"}, interactive=True)
        self.assertEqual(captured, [30, 180])

    def test_snapd_explicit_timeout_overrides_default(self):
        captured = []

        class _FakeConn:
            def __init__(self, path, timeout):
                captured.append(timeout)

            def request(self, *a, **kw):
                pass

            def getresponse(self):
                class R:
                    def read(self_inner):
                        return b'{"type":"sync","result":{}}'

                return R()

            def close(self):
                pass

        with mock.patch.object(snap, "_UnixHTTP", _FakeConn):
            snap.snapd("GET", "/v2/snaps", timeout=7.5, interactive=True)
        self.assertEqual(captured, [7.5])

    def test_refresh_aborts_change_and_raises_on_poll_deadline(self):
        calls = []

        def fake_snapd(method, path, body=None, **kw):
            calls.append((method, path, body))
            if method == "POST" and path == "/v2/snaps":
                return {"type": "async", "change": "42"}
            return {"type": "sync", "result": {"ready": False, "tasks": []}}

        with mock.patch.object(snap, "snapd", fake_snapd):
            with self.assertRaises(TimeoutError):
                snap.refresh(["firefox"], timeout_s=-0.1)
        self.assertIn(("POST", "/v2/changes/42", {"action": "abort"}), calls)

    def test_refresh_reports_180s_message_on_interactive_timeout(self):
        def boom(*a, **kw):
            raise TimeoutError("timed out")

        with mock.patch.object(snap, "snapd", boom):
            with self.assertRaises(RuntimeError) as ctx:
                snap.refresh(["firefox"])
        self.assertIn("180", str(ctx.exception))


class TestAptPreflight(unittest.TestCase):
    def test_parse_legacy_list_skips_comments_and_cdrom(self):
        txt = (
            "# comment\n"
            "deb cdrom:[Ubuntu]/ noble main\n"
            "deb https://archive.ubuntu.com/ubuntu noble main restricted\n"
            "deb [arch=amd64 signed-by=/k.gpg] "
            "http://security.ubuntu.com/ubuntu noble-security main\n"
        )
        uris = preflight.parse_legacy_list(txt)
        self.assertEqual(
            uris,
            ["https://archive.ubuntu.com/ubuntu", "http://security.ubuntu.com/ubuntu"],
        )

    def test_parse_legacy_list_skips_short_or_unknown_lines(self):
        uris = preflight.parse_legacy_list("foo bar baz\ndeb onlytwo\n\n")
        self.assertEqual(uris, [])

    def test_parse_deb822_sources_handles_enabled_no_and_multiline(self):
        txt = (
            "Types: deb\n"
            "Enabled: no\n"
            "URIs: https://disabled.example/repo\n\n"
            "Types: deb\n"
            "URIs:\n"
            " https://mirror1.example/ubuntu\n"
            " http://mirror2.example/ubuntu\n"
            "Suites: noble\n"
        )
        uris = preflight.parse_deb822_sources(txt)
        self.assertEqual(
            uris, ["https://mirror1.example/ubuntu", "http://mirror2.example/ubuntu"]
        )

    def test_discover_apt_origins_and_proxy_from_fake_tree(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "etc/apt/sources.list.d").mkdir(parents=True)
            (root / "etc/apt/apt.conf.d").mkdir(parents=True)
            (root / "etc/apt/sources.list").write_text(
                "deb https://repo-a.example/apt stable main\n"
                "deb https://repo-a.example/apt/ stable main\n",
                encoding="utf-8",
            )
            (root / "etc/apt/sources.list.d/extra.sources").write_text(
                "Types: deb\nURIs: http://repo-b.example/deb\n", encoding="utf-8"
            )
            (root / "etc/apt/apt.conf.d/99proxy").write_text(
                'Acquire::https::Proxy "http://127.0.0.1:8888";\n', encoding="utf-8"
            )
            origins = preflight.discover_apt_origins(root)
            self.assertEqual(
                [o[0] for o in origins],
                ["https://repo-a.example/apt", "http://repo-b.example/deb"],
            )
            px = preflight.read_apt_proxy_config(root)
            self.assertEqual(px.get("https"), "http://127.0.0.1:8888")

    def test_proxy_direct_keyword_clears_earlier_env_proxy(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "etc/apt").mkdir(parents=True)
            (root / "etc/apt/apt.conf").write_text(
                'Acquire::http::Proxy "DIRECT";\n', encoding="utf-8"
            )
            with mock.patch.dict(os.environ, {"http_proxy": "http://127.0.0.1:9999"}):
                px = preflight.read_apt_proxy_config(root)
            self.assertNotIn("http", px)

    def test_probe_origins_empty_returns_empty(self):
        self.assertEqual(preflight.probe_origins([]), [])

    def test_probe_origin_connection_refused_returns_unreachable(self):
        s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
        s.close()
        r = preflight.probe_origin(f"http://127.0.0.1:{port}/repo", "src", timeout_s=0.5)
        self.assertFalse(r.reachable)
        self.assertTrue(r.error)

    def test_probe_origins_5xx_marks_unreachable(self):
        class ErrHandler(http.server.BaseHTTPRequestHandler):
            def do_HEAD(self):
                self.send_response(503)
                self.end_headers()

            def log_message(self, *a):
                pass

        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), ErrHandler)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            r = preflight.probe_origin(
                f"http://127.0.0.1:{srv.server_address[1]}/repo", "src", timeout_s=1.0
            )
            self.assertFalse(r.reachable)
            self.assertEqual(r.status_code, 503)
        finally:
            srv.shutdown()
            srv.server_close()

    def test_probe_origins_isolates_hung_repo_within_timeout_without_blocking_ok_repo(self):
        class OkHandler(http.server.BaseHTTPRequestHandler):
            def do_HEAD(self):
                self.send_response(200)
                self.end_headers()

            def log_message(self, *a):
                pass

        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), OkHandler)
        ok_port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()

        hung_sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        hung_sock.bind(("127.0.0.1", 0))
        hung_sock.listen(4)
        hung_port = hung_sock.getsockname()[1]
        accepted = []

        def accept_hang():
            try:
                conn, _ = hung_sock.accept()
                accepted.append(conn)
            except OSError:
                pass

        threading.Thread(target=accept_hang, daemon=True).start()

        try:
            t0 = time.monotonic()
            results = preflight.probe_origins(
                [
                    (f"http://127.0.0.1:{ok_port}/ubuntu", "a"),
                    (f"http://127.0.0.1:{hung_port}/hang", "b"),
                ],
                timeout_s=0.4,
            )
            elapsed = time.monotonic() - t0
            self.assertLess(elapsed, 2.0)
            by_org = {r.origin: r for r in results}
            self.assertTrue(by_org[f"http://127.0.0.1:{ok_port}/ubuntu"].reachable)
            self.assertEqual(by_org[f"http://127.0.0.1:{ok_port}/ubuntu"].status_code, 200)
            self.assertFalse(by_org[f"http://127.0.0.1:{hung_port}/hang"].reachable)
        finally:
            srv.shutdown()
            srv.server_close()
            for c in accepted:
                c.close()
            hung_sock.close()


class TestFlatpakCleanupAndSelection(unittest.TestCase):
    def test_flatpak_update_kills_process_before_raising_on_timeout(self):
        fake_r, fake_w = os.pipe()
        os.close(fake_w)

        class _Proc:
            def __init__(self):
                self.stdout = os.fdopen(fake_r, "rb")
                self.returncode = None
                self.killed = False

            def poll(self):
                return -9 if self.killed else None

            def kill(self):
                self.killed = True

            def wait(self, timeout=None):
                return -9

        proc = _Proc()
        real_mono = time.monotonic
        ticks = iter([0.0, 4000.0, 4000.0, 4000.0])

        with (
            mock.patch.object(subprocess, "Popen", return_value=proc),
            mock.patch.object(time, "monotonic", lambda: next(ticks, real_mono())),
        ):
            with self.assertRaises(actions.ActionError):
                actions.flatpak_update("user", ["org.example.App"])
        self.assertTrue(proc.killed)

    def test_filter_selected_items_respects_excluded_ids_and_origins(self):
        items = [
            UpdateItem(
                id="apt:curl:amd64",
                source="apt",
                name="curl",
                extra={"origin": "Ubuntu/noble-security"},
            ),
            UpdateItem(
                id="apt:vim:amd64",
                source="apt",
                name="vim",
                extra={"origin": "PPA/broken"},
            ),
            UpdateItem(id="snap:firefox", source="snap", name="firefox"),
        ]
        sel = actions.filter_selected_items(
            items,
            excluded_ids={"apt:curl:amd64"},
            excluded_origins={"PPA/broken"},
        )
        self.assertEqual([i.id for i in sel], ["snap:firefox"])

    def test_filter_selected_items_keeps_all_when_exclusions_empty(self):
        items = [UpdateItem(id="apt:bash:amd64", source="apt", name="bash")]
        self.assertEqual(len(actions.filter_selected_items(items)), 1)


class TestChangelogAndHistoryDiff(unittest.TestCase):
    def test_package_name_validation_valid_cases(self):
        for ok in ("bash", "libssl3", "g++-14", "libc6:amd64", "linux-image-6.8.0"):
            self.assertTrue(changelog.is_valid_package_name(ok), ok)

    def test_package_name_validation_rejects_traversal_and_flags(self):
        for bad in ("", "-rf", "../etc/passwd", "OpenSSL", "a b", "foo;id"):
            self.assertFalse(changelog.is_valid_package_name(bad), bad)

    def test_strip_ansi_removes_bidi_and_colors(self):
        raw = "\x1b[32mHello\x1b[0m\u202EWorld\x07\nNext"
        clean = changelog.strip_ansi_and_controls(raw)
        self.assertEqual(clean, "HelloWorld\nNext")

    def test_extract_security_advisories_cves_usns_ghsas_and_urls(self):
        raw = "\x1b[31mFix CVE-2024-5535 CVE-2024-5535 USN-7012-1 GHSA-2345-6789-cfgh\x1b[0m\n"
        e = changelog.build_changelog_entry(
            "openssl", "apt", "3.0.1", "3.0.2", raw, fetched_ts=1700
        )
        self.assertNotIn("\x1b", e["summary"])
        ids = {a["id"] for a in e["advisories"]}
        self.assertEqual(ids, {"CVE-2024-5535", "USN-7012-1", "GHSA-2345-6789-cfgh"})
        by_id = {a["id"]: a for a in e["advisories"]}
        self.assertEqual(
            by_id["CVE-2024-5535"]["url"], "https://nvd.nist.gov/vuln/detail/CVE-2024-5535"
        )
        self.assertEqual(
            by_id["USN-7012-1"]["url"], "https://ubuntu.com/security/notices/USN-7012-1"
        )
        self.assertEqual(
            by_id["GHSA-2345-6789-cfgh"]["url"],
            "https://github.com/advisories/GHSA-2345-6789-cfgh",
        )

    def test_fetch_apt_changelog_rejects_bad_package_name(self):
        with self.assertRaises(ValueError):
            changelog.fetch_apt_changelog("../etc/passwd")

    def test_fetch_apt_changelog_fallback_when_apt_get_fails(self):
        r = mock.Mock(returncode=1, stdout="", stderr="err")
        with mock.patch.object(subprocess, "run", return_value=r):
            e = changelog.fetch_apt_changelog("curl")
        self.assertIn("curl", e["summary"])

    def test_history_diff_run_extracts_version_transitions_and_advisories(self):
        run = {
            "start": 100.0,
            "items": [
                {
                    "id": "apt:curl:amd64",
                    "name": "curl",
                    "source": "apt",
                    "old": "8.5.0-2",
                    "new": "8.5.0-3",
                    "result": "installed",
                    "description": "Resolves CVE-2024-9999",
                },
                "not-a-dict",
            ],
        }
        diffs = history.diff_run(run)
        self.assertEqual(len(diffs), 1)
        self.assertEqual(diffs[0]["from_version"], "8.5.0-2")
        self.assertEqual(diffs[0]["to_version"], "8.5.0-3")
        self.assertEqual([a["id"] for a in diffs[0]["advisories"]], ["CVE-2024-9999"])
