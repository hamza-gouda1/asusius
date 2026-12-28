#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""Audit and deterministically package the GNOME Shell extension for EGO."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path

REQUIRED_METADATA_KEYS = (
    "uuid",
    "name",
    "description",
    "shell-version",
    "url",
    "settings-schema",
)

FORBIDDEN_PATTERNS: tuple[tuple[str, re.Pattern[str]], ...] = (
    ("legacy imports.*", re.compile(r"\bimports\.(?:gi|misc|ui|mainloop|byteArray|signals)\b")),
    ("eval()", re.compile(r"\beval\s*\(")),
    ("new Function()", re.compile(r"\bnew\s+Function\s*\(")),
    ("setTimeout()", re.compile(r"\bsetTimeout\s*\(")),
    ("setInterval()", re.compile(r"\bsetInterval\s*\(")),
    ("clearTimeout()", re.compile(r"\bclearTimeout\s*\(")),
    ("clearInterval()", re.compile(r"\bclearInterval\s*\(")),
    ("pkexec", re.compile(r"\bpkexec\b")),
    ("Gio.Subprocess", re.compile(r"\bGio\.Subprocess\b")),
    ("GLib.spawn_*", re.compile(r"\bGLib\.spawn_")),
    ("disallowed toolkit gi:// import", re.compile(r"""['"]gi://(?:Gtk|Gdk|Adw|Soup)(?:\b|['"])""")),
    ("ExtensionUtils", re.compile(r"\bExtensionUtils\b")),
    ("Mainloop", re.compile(r"\bMainloop\b")),
    ("ByteArray", re.compile(r"\bByteArray\b")),
    ("global.log()", re.compile(r"\bglobal\.log\s*\(")),
    ("print()", re.compile(r"(?<![.\w$])print\s*\(")),
    ("console.log()", re.compile(r"\bconsole\.log\s*\(")),
)

RELATIVE_IMPORT_RE = re.compile(r"""(?:import|export)\s+(?:[^'"]*?\s+from\s+)?['"](\./[^'"]+\.js)['"]""")
DYNAMIC_IMPORT_RE = re.compile(r"""import\s*\(\s*['"](\./[^'"]+\.js)['"]\s*\)""")
IGNORED_ARTIFACTS = {Path("schemas/gschemas.compiled")}
JUNK_SUFFIXES = (".pyc", ".map", ".sh", ".bak", ".orig", "~")
FIXED_ZIP_TIME = (1980, 1, 1, 0, 0, 0)


def strip_js_comments(source: str) -> str:
    """Replace JS line and block comments with spaces, preserving strings and newlines."""
    out: list[str] = []
    i = 0
    n = len(source)
    in_quote: str | None = None
    while i < n:
        ch = source[i]
        nxt = source[i + 1] if i + 1 < n else ""
        if in_quote is not None:
            out.append(ch)
            if ch == "\\" and i + 1 < n:
                out.append(nxt)
                i += 2
                continue
            if ch == in_quote:
                in_quote = None
            i += 1
            continue
        if ch in ("'", '"', "`"):
            in_quote = ch
            out.append(ch)
            i += 1
            continue
        if ch == "/" and nxt == "/":
            i += 2
            while i < n and source[i] != "\n":
                i += 1
            continue
        if ch == "/" and nxt == "*":
            i += 2
            while i + 1 < n and not (source[i] == "*" and source[i + 1] == "/"):
                if source[i] == "\n":
                    out.append("\n")
                i += 1
            i += 2
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def check_extension(src_dir: Path) -> tuple[dict, list[Path], Path]:
    """Validate metadata, schemas, reachability, syntax, forbidden APIs, and teardown."""
    src_dir = src_dir.resolve()
    errors: list[str] = []

    if not src_dir.is_dir():
        raise ValueError(f"extension directory does not exist: {src_dir}")

    meta_path = src_dir / "metadata.json"
    if not meta_path.is_file():
        raise ValueError(f"missing metadata.json in {src_dir}")
    meta = json.loads(meta_path.read_text(encoding="utf-8"))
    if not isinstance(meta, dict):
        raise ValueError("metadata.json must be a JSON object")

    for key in REQUIRED_METADATA_KEYS:
        if key not in meta or meta[key] in ("", None, []):
            errors.append(f"metadata.json missing required key {key!r}")

    uuid = meta.get("uuid", "")
    if uuid != src_dir.name:
        errors.append(f"metadata.json uuid {uuid!r} does not match directory {src_dir.name!r}")
    if "gnome.org" in uuid.lower():
        errors.append(f"metadata.json uuid {uuid!r} must not use gnome.org namespace")

    url = meta.get("url", "")
    if not isinstance(url, str) or not url.startswith("https://"):
        errors.append(f"metadata.json url must start with https:// (got {url!r})")

    shell_versions = meta.get("shell-version")
    if not isinstance(shell_versions, list) or not shell_versions:
        errors.append("metadata.json shell-version must be a non-empty list")
    else:
        for sv in shell_versions:
            if not isinstance(sv, str) or not re.fullmatch(r"\d+(?:\.\d+)?", sv):
                errors.append(f"invalid shell-version entry: {sv!r}")
                continue
            major = int(sv.split(".", 1)[0])
            if major < 45 or major > 49:
                errors.append(f"shell-version {sv!r} outside supported range 45-49")

    schema_id = meta.get("settings-schema", "")
    if not isinstance(schema_id, str) or not schema_id.startswith("org.gnome.shell.extensions."):
        errors.append(f"settings-schema must start with org.gnome.shell.extensions. (got {schema_id!r})")
    schema_rel = Path("schemas") / f"{schema_id}.gschema.xml"
    schema_path = src_dir / schema_rel
    if not schema_path.is_file():
        errors.append(f"missing schema XML file {schema_rel}")
    else:
        try:
            tree = ET.parse(schema_path)
            schema_el = tree.getroot().find("./schema")
            if schema_el is None:
                errors.append(f"{schema_rel} missing <schema> element")
            else:
                xml_id = schema_el.attrib.get("id", "")
                xml_path = schema_el.attrib.get("path", "")
                if xml_id != schema_id:
                    errors.append(f"{schema_rel} id {xml_id!r} != settings-schema {schema_id!r}")
                if not xml_path.startswith("/org/gnome/shell/extensions/") or not xml_path.endswith("/"):
                    errors.append(f"{schema_rel} path {xml_path!r} must start with /org/gnome/shell/extensions/ and end with /")
        except ET.ParseError as exc:
            errors.append(f"invalid XML in {schema_rel}: {exc}")

    compiler = shutil.which("glib-compile-schemas")
    if compiler:
        res = subprocess.run(
            [compiler, "--strict", "--dry-run", str(src_dir / "schemas")],
            capture_output=True,
            text=True,
        )
        if res.returncode != 0:
            errors.append(f"glib-compile-schemas failed: {res.stderr.strip() or res.stdout.strip()}")

    js_files: list[Path] = []
    for path in sorted(src_dir.rglob("*")):
        if path.is_dir():
            continue
        rel = path.relative_to(src_dir)
        if rel in IGNORED_ARTIFACTS:
            continue
        if any(part.startswith(".") for part in rel.parts) or rel.name.endswith(JUNK_SUFFIXES):
            errors.append(f"unexpected artifact/dotfile in extension tree: {rel}")
            continue
        if rel == Path("metadata.json") or rel == schema_rel:
            continue
        if len(rel.parts) == 1 and rel.suffix == ".js":
            js_files.append(path)
        else:
            errors.append(f"unexpected file in extension tree: {rel}")

    if not (src_dir / "extension.js").is_file():
        errors.append("missing extension.js")

    node = shutil.which("node")
    code_by_name: dict[str, str] = {}
    for js in js_files:
        raw = js.read_text(encoding="utf-8")
        stripped = strip_js_comments(raw)
        code_by_name[js.name] = stripped
        for label, pat in FORBIDDEN_PATTERNS:
            m = pat.search(stripped)
            if m:
                line = stripped.count("\n", 0, m.start()) + 1
                errors.append(f"{js.name}:{line}: forbidden EGO pattern ({label}): {m.group(0)!r}")
        if ("GLib.timeout_add" in stripped or "GLib.idle_add" in stripped) and (
            "GLib.Source.remove" not in stripped and "GLib.source_remove" not in stripped
        ):
            errors.append(f"{js.name}: schedules GLib timeout/idle without GLib.Source.remove")
        if node:
            chk = subprocess.run(
                [node, "--input-type=module", "--check"],
                input=raw,
                capture_output=True,
                text=True,
            )
            if chk.returncode != 0:
                errors.append(f"{js.name}: syntax error: {chk.stderr.strip()}")

    # Reachability from extension.js
    reachable: set[str] = set()
    queue = ["extension.js"] if "extension.js" in code_by_name else []
    while queue:
        cur = queue.pop()
        if cur in reachable:
            continue
        reachable.add(cur)
        src = code_by_name[cur]
        for target in RELATIVE_IMPORT_RE.findall(src) + DYNAMIC_IMPORT_RE.findall(src):
            name = Path(target).name
            if name not in code_by_name:
                errors.append(f"{cur}: imports missing module {target!r}")
            elif name not in reachable:
                queue.append(name)
    for name in sorted(code_by_name):
        if name not in reachable:
            errors.append(f"unreachable/unused JS file: {name}")

    # Specific lifecycle/teardown checks
    ext_code = code_by_name.get("extension.js", "")
    if not re.search(r"export\s+default\s+class\s+\w+\s+extends\s+Extension\b", ext_code):
        errors.append("extension.js must export default class extending Extension")
    if "enable()" not in ext_code or "disable()" not in ext_code:
        errors.append("extension.js must define enable() and disable()")
    if re.search(r"class\s+\w+\s+extends\s+Extension\s*\{[\s\S]*?\bconstructor\s*\(", ext_code):
        errors.append("Extension subclass must not define constructor() with side effects")
    if "this._settings = null" not in ext_code:
        errors.append("extension.js must clear this._settings = null in disable()")

    dbus_code = code_by_name.get("dbus.js", "")
    if "Gio.bus_watch_name" in dbus_code and "Gio.bus_unwatch_name" not in dbus_code:
        errors.append("dbus.js calls Gio.bus_watch_name without Gio.bus_unwatch_name")

    gi_code = code_by_name.get("gesture_input.js", "")
    if "pauseOrMute" in gi_code and ("new Gio.Cancellable()" not in gi_code or "cancellable.cancel()" not in gi_code):
        errors.append("gesture_input.js must cancel pauseOrMute D-Bus calls in destroy()")

    ipc_code = code_by_name.get("ipc.js", "")
    if "_requestCancellables" not in ipc_code or "c.cancel()" not in ipc_code:
        errors.append("ipc.js must track and cancel pending request cancellables in destroy()")

    if errors:
        raise ValueError("EGO compliance check failed:\n  - " + "\n  - ".join(errors))

    return meta, js_files, schema_rel


def _add_zip_bytes(zf: zipfile.ZipFile, arcname: str, data: bytes) -> None:
    info = zipfile.ZipInfo(filename=arcname, date_time=FIXED_ZIP_TIME)
    info.compress_type = zipfile.ZIP_DEFLATED
    info.external_attr = 0o644 << 16
    zf.writestr(info, data, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)


def verify_zip(zip_path: Path, meta: dict, js_files: list[Path], schema_rel: Path, include_compiled: bool) -> None:
    """Re-open and verify flat EGO zip layout and metadata."""
    expected = {"metadata.json", *(p.name for p in js_files), schema_rel.as_posix()}
    if include_compiled:
        expected.add("schemas/gschemas.compiled")
    with zipfile.ZipFile(zip_path, "r") as zf:
        names = set(zf.namelist())
        if names != expected:
            missing = sorted(expected - names)
            extra = sorted(names - expected)
            raise ValueError(f"zip contents mismatch: missing={missing} extra={extra}")
        zipped_meta = json.loads(zf.read("metadata.json").decode("utf-8"))
        if "version" in zipped_meta:
            raise ValueError("zipped metadata.json must not contain manual 'version' key for EGO upload")
        if zipped_meta.get("uuid") != meta["uuid"]:
            raise ValueError("zipped metadata.json uuid mismatch")


def build_zip(
    src_dir: Path,
    out_dir: Path,
    include_compiled_schema: bool = False,
    check: bool = True,
) -> tuple[Path, str]:
    meta, js_files, schema_rel = check_extension(src_dir)
    uuid = meta["uuid"]
    out_dir.mkdir(parents=True, exist_ok=True)
    zip_path = out_dir / f"{uuid}.shell-extension.zip"

    ego_meta = {k: v for k, v in meta.items() if k != "version"}
    meta_bytes = (json.dumps(ego_meta, indent=2, sort_keys=True) + "\n").encode("utf-8")

    compiled_bytes: bytes | None = None
    if include_compiled_schema:
        compiler = shutil.which("glib-compile-schemas")
        if not compiler:
            raise ValueError("glib-compile-schemas is required for --include-compiled-schema")
        import tempfile

        with tempfile.TemporaryDirectory() as tmp:
            tschemas = Path(tmp) / "schemas"
            tschemas.mkdir()
            shutil.copy2(src_dir / schema_rel, tschemas / schema_rel.name)
            subprocess.run([compiler, "--strict", str(tschemas)], check=True)
            compiled_bytes = (tschemas / "gschemas.compiled").read_bytes()

    with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        _add_zip_bytes(zf, "metadata.json", meta_bytes)
        for js in sorted(js_files, key=lambda p: p.name):
            _add_zip_bytes(zf, js.name, js.read_bytes())
        _add_zip_bytes(zf, schema_rel.as_posix(), (src_dir / schema_rel).read_bytes())
        if compiled_bytes is not None:
            _add_zip_bytes(zf, "schemas/gschemas.compiled", compiled_bytes)

    if check:
        verify_zip(zip_path, meta, js_files, schema_rel, include_compiled_schema)

    with zip_path.open("rb") as fh:
        digest = hashlib.file_digest(fh, "sha256").hexdigest()
    return zip_path, digest


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--source",
        type=Path,
        default=Path("extension/asusius-quick@hamza-gouda"),
        help="Path to the extension directory",
    )
    parser.add_argument("--out", type=Path, default=None, help="Directory to write <uuid>.shell-extension.zip")
    parser.add_argument("--check", action="store_true", help="Run EGO compliance and zip verification checks")
    parser.add_argument(
        "--include-compiled-schema",
        action="store_true",
        help="Include schemas/gschemas.compiled (omitted by default per EGO GNOME 44+ rules)",
    )
    args = parser.parse_args(argv)

    if args.out is None:
        meta, js_files, _schema_rel = check_extension(args.source)
        print(f"EGO check OK: {meta['uuid']} ({len(js_files)} JS modules, shell-version {meta['shell-version']})")
        return 0

    zip_path, digest = build_zip(
        args.source,
        args.out,
        include_compiled_schema=args.include_compiled_schema,
        check=args.check or True,
    )
    print(f"{digest}  {zip_path}")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except ValueError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        raise SystemExit(1)
