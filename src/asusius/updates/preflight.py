# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""Concurrent ~3s TLS/HEAD pre-flight probe for configured APT repositories."""
from __future__ import annotations

import concurrent.futures
import http.client
import os
import re
import ssl
import time
import urllib.parse
from dataclasses import asdict, dataclass
from pathlib import Path

DEFAULT_PREFLIGHT_TIMEOUT_S = 3.0
_APT_PROXY_RE = re.compile(
    r'^\s*Acquire::(http|https)::Proxy\s+"([^"]+)";', re.IGNORECASE | re.MULTILINE
)


@dataclass
class RepoProbeResult:
    origin: str
    source_file: str
    reachable: bool
    status_code: int | None = None
    latency_ms: int = 0
    error: str = ""

    def to_dict(self) -> dict:
        return asdict(self)


def _normalize_origin(raw_uri: str) -> str | None:
    try:
        u = urllib.parse.urlparse(raw_uri.strip())
    except ValueError:
        return None
    if u.scheme not in ("http", "https") or not u.hostname:
        return None
    port_part = f":{u.port}" if u.port else ""
    path = u.path.rstrip("/")
    return f"{u.scheme}://{u.hostname}{port_part}{path}"


def parse_legacy_list(text: str) -> list[str]:
    out: list[str] = []
    for raw in text.splitlines():
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        tokens = line.split()
        if len(tokens) < 3 or tokens[0] not in ("deb", "deb-src"):
            continue
        idx = 1
        if tokens[idx].startswith("["):
            while idx < len(tokens) and not tokens[idx].endswith("]"):
                idx += 1
            idx += 1
        if idx < len(tokens) and tokens[idx].startswith(("http://", "https://")):
            out.append(tokens[idx])
    return out


def parse_deb822_sources(text: str) -> list[str]:
    out: list[str] = []
    for stanza in text.split("\n\n"):
        enabled = True
        uris: list[str] = []
        in_uris = False
        for line in stanza.splitlines():
            trimmed = line.strip()
            if not trimmed or trimmed.startswith("#"):
                continue
            if line[0] in (" ", "\t"):
                if in_uris:
                    uris.extend(trimmed.split())
                continue
            in_uris = False
            if ":" in trimmed:
                k, v = trimmed.split(":", 1)
                kl = k.strip().lower()
                val = v.strip()
                if kl == "enabled" and val.lower() in ("no", "false", "0"):
                    enabled = False
                elif kl == "uris":
                    in_uris = True
                    uris.extend(val.split())
        if enabled:
            out.extend(u for u in uris if u.startswith(("http://", "https://")))
    return out


def read_apt_proxy_config(root: Path = Path("/")) -> dict[str, str]:
    proxy: dict[str, str] = {}
    for scheme in ("http", "https"):
        val = os.environ.get(f"{scheme}_proxy") or os.environ.get(f"{scheme.upper()}_PROXY")
        if val:
            proxy[scheme] = val.strip()
    files: list[Path] = []
    conf_d = root / "etc/apt/apt.conf.d"
    if conf_d.is_dir():
        files.extend(sorted(p for p in conf_d.iterdir() if p.is_file()))
    main_conf = root / "etc/apt/apt.conf"
    if main_conf.is_file():
        files.append(main_conf)
    for f in files:
        try:
            text = f.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        for m in _APT_PROXY_RE.finditer(text):
            scheme = m.group(1).lower()
            val = m.group(2).strip()
            if val.upper() == "DIRECT":
                proxy.pop(scheme, None)
            elif val:
                proxy[scheme] = val
    return proxy


def discover_apt_origins(root: Path = Path("/")) -> list[tuple[str, str]]:
    seen: dict[str, str] = {}
    candidates: list[Path] = []
    main_list = root / "etc/apt/sources.list"
    if main_list.is_file():
        candidates.append(main_list)
    list_d = root / "etc/apt/sources.list.d"
    if list_d.is_dir():
        for p in sorted(list_d.iterdir()):
            if p.is_file() and p.suffix in (".list", ".sources"):
                candidates.append(p)
    for p in candidates:
        try:
            text = p.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        uris = (
            parse_deb822_sources(text)
            if p.suffix == ".sources"
            else parse_legacy_list(text)
        )
        for u in uris:
            norm = _normalize_origin(u)
            if norm and norm not in seen:
                seen[norm] = str(p)
    return list(seen.items())


def probe_origin(
    origin: str,
    source_file: str = "",
    *,
    timeout_s: float = DEFAULT_PREFLIGHT_TIMEOUT_S,
    proxy: dict[str, str] | None = None,
    ssl_context: ssl.SSLContext | None = None,
) -> RepoProbeResult:
    t0 = time.monotonic()
    u = urllib.parse.urlparse(origin)
    scheme = u.scheme.lower()
    host = u.hostname or ""
    port = u.port or (443 if scheme == "https" else 80)
    path = (u.path.rstrip("/") or "") + "/"
    proxy_url = (proxy or {}).get(scheme)
    conn = None
    try:
        if proxy_url:
            pu = urllib.parse.urlparse(proxy_url)
            phost = pu.hostname or host
            pport = pu.port or (443 if pu.scheme == "https" else 3128)
            if scheme == "https":
                conn = http.client.HTTPSConnection(
                    phost, pport, timeout=timeout_s,
                    context=ssl_context or ssl.create_default_context(),
                )
                conn.set_tunnel(host, port)
            else:
                conn = http.client.HTTPConnection(phost, pport, timeout=timeout_s)
        elif scheme == "https":
            conn = http.client.HTTPSConnection(
                host, port, timeout=timeout_s,
                context=ssl_context or ssl.create_default_context(),
            )
        else:
            conn = http.client.HTTPConnection(host, port, timeout=timeout_s)
        target = origin if (proxy_url and scheme == "http") else path
        conn.request("HEAD", target, headers={"Host": host, "User-Agent": "asusius-preflight/1"})
        resp = conn.getresponse()
        resp.read(0)
        ms = int((time.monotonic() - t0) * 1000)
        return RepoProbeResult(
            origin=origin, source_file=source_file,
            reachable=resp.status < 500, status_code=resp.status, latency_ms=ms,
        )
    except Exception as exc:
        ms = int((time.monotonic() - t0) * 1000)
        return RepoProbeResult(
            origin=origin, source_file=source_file,
            reachable=False, status_code=None, latency_ms=ms, error=str(exc),
        )
    finally:
        if conn is not None:
            try:
                conn.close()
            except Exception:
                pass


def probe_origins(
    origins: list[tuple[str, str]],
    *,
    timeout_s: float = DEFAULT_PREFLIGHT_TIMEOUT_S,
    proxy: dict[str, str] | None = None,
    max_workers: int = 8,
    ssl_context: ssl.SSLContext | None = None,
) -> list[RepoProbeResult]:
    if not origins:
        return []
    workers = max(1, min(max_workers, len(origins)))
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        futs = [
            pool.submit(
                probe_origin, org, src,
                timeout_s=timeout_s, proxy=proxy, ssl_context=ssl_context,
            )
            for org, src in origins
        ]
        return [f.result() for f in futs]
