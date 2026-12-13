#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""Build a reproducible tagged source archive and SHA256SUMS without network access."""
from __future__ import annotations

import argparse
import gzip
import hashlib
import re
import shutil
import subprocess
import tarfile
import tempfile
import tomllib
from pathlib import Path


PROJECT_NAME = "asusius"
PALETTE_REPOSITORY = "bordeaux-gnome"


def _is_project_repository(repo: Path) -> bool:
    """Accept an Asusius checkout even when its directory keeps a stale name.

    ``Cargo.toml`` declares the project workspace and repository, so a checkout
    of this repository is recognized by content rather than by directory name.
    """
    if repo.name.lower() in (PROJECT_NAME, PALETTE_REPOSITORY):
        return True
    try:
        metadata = (repo / "Cargo.toml").read_text(encoding="utf-8")
    except OSError:
        return False
    return (
        "crates/asusius-core" in metadata
        or "hamza-gouda1/asusius" in metadata
    )


def smoke_test_archive(archive: Path, tag: str) -> None:
    """Extract and validate a built source archive against the release tag."""
    expected_version = tag[1:]
    prefix = f"{PROJECT_NAME}-{expected_version}"
    required = [
        "Cargo.toml",
        "Cargo.lock",
        "crates/asusius-core/Cargo.toml",
        "data/Asusius.desktop",
        "data/Asusius.metainfo.xml",
        "data/quirks/models.json",
    ]
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        with tarfile.open(archive, "r:gz") as tf:
            try:
                tf.extractall(root, filter="data")
            except TypeError:
                tf.extractall(root)
        unpacked = root / prefix
        if not unpacked.is_dir():
            raise ValueError(f"archive missing expected top directory {prefix}/")
        for rel in required:
            if not (unpacked / rel).is_file():
                raise ValueError(f"archive missing required file {prefix}/{rel}")
        cargo_data = tomllib.loads((unpacked / "Cargo.toml").read_text(encoding="utf-8"))
        cargo_ver = cargo_data.get("workspace", {}).get("package", {}).get("version")
        if cargo_ver != expected_version:
            raise ValueError(
                f"archive Cargo.toml version {cargo_ver!r} does not match tag {tag!r}"
            )


def build_archive(
    repo: Path,
    tag: str,
    output: Path,
    expected_commit: str | None = None,
    smoke_test: bool = False,
) -> tuple[Path, str]:
    repo = repo.resolve()
    if not _is_project_repository(repo):
        raise ValueError("expected an Asusius or Bordeaux GNOME repository")
    if not re.fullmatch(r"v\d+\.\d+\.\d+", tag):
        raise ValueError("tag must be a vMAJOR.MINOR.PATCH version")
    ref = f"refs/tags/{tag}"
    tag_sha = subprocess.check_output(
        ["git", "rev-parse", "--verify", f"{ref}^{{commit}}"],
        cwd=repo,
        text=True,
    ).strip()
    if expected_commit is not None:
        try:
            exp_sha = subprocess.check_output(
                ["git", "rev-parse", "--verify", f"{expected_commit}^{{commit}}"],
                cwd=repo,
                text=True,
                stderr=subprocess.DEVNULL,
            ).strip()
        except subprocess.CalledProcessError as exc:
            raise ValueError(
                f"expected commit {expected_commit!r} could not be resolved"
            ) from exc
        if tag_sha != exp_sha:
            raise ValueError(f"tag {tag} points to {tag_sha}, expected {exp_sha}")
    name = f"{PROJECT_NAME}-{tag[1:]}"
    output.mkdir(parents=True, exist_ok=True)
    for stale in output.glob("*.tar.gz"):
        stale.unlink()
    archive = output / f"{name}.tar.gz"
    with tempfile.TemporaryFile() as source:
        subprocess.run(["git", "archive", "--format=tar", f"--prefix={name}/", ref],
                       cwd=repo, check=True, stdout=source)
        source.seek(0)
        with archive.open("wb") as destination:
            with gzip.GzipFile(filename="", fileobj=destination, mode="wb", mtime=0,
                               compresslevel=9) as compressed:
                shutil.copyfileobj(source, compressed)
    if smoke_test:
        smoke_test_archive(archive, tag)
    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    (output / "SHA256SUMS").write_text(f"{digest}  {archive.name}\n")
    return archive, digest


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--out", type=Path, default=Path("dist"))
    parser.add_argument("--expected-commit", default=None)
    parser.add_argument("--smoke-test", action="store_true")
    args = parser.parse_args(argv)
    repo = Path(__file__).resolve().parents[1]
    archive, digest = build_archive(
        repo,
        args.tag,
        args.out,
        expected_commit=args.expected_commit,
        smoke_test=args.smoke_test,
    )
    print(f"{digest}  {archive}")


if __name__ == "__main__":
    main()
