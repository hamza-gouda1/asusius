# Contributing

Open an issue describing the problem and the relevant laptop model, distribution,
kernel and asusd/supergfxd versions, or include redacted diagnostics from `asusius doctor`.
Always verify usernames, serials and other private data are removed from logs. Report security issues privately as described in [SECURITY.md](SECURITY.md).

Keep changes focused. Use Python 3.12+, existing style and GPL-3.0-or-later headers with
Copyright (C) Hamza Gouda. Install the system GTK dependencies from
[INSTALL.md](docs/INSTALL.md), then create a development environment with the project's
dev extras, including pytest and Ruff. System site packages make the distribution's
PyGObject installation available inside the environment.

```sh
python3 -m venv --system-site-packages .venv
. .venv/bin/activate
python -m pip install -e '.[dev]'
```

Run the checks from the repository root with that environment active.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
PYTHONPATH=src python3 -m unittest discover -s tests
python3 -m ruff check src tests tools
bash tests/test_install.sh
shellcheck -S warning install.sh uninstall.sh tests/*.sh packaging/deb/build-deb.sh packaging/deb/postinst
desktop-file-validate data/Asusius.desktop
appstreamcli validate --no-net data/Asusius.metainfo.xml
gjs -m tests/test_quick_profiles.js
gjs -m tests/test_gestures.js
gjs -m tests/test_desktop_drag.js
gjs -m tests/test_app_drag.js
gjs -m tests/test_gesture_session.js
gjs -m tests/test_ipc_client.js
```

Hardware compatibility reports for `data/quirks/models.json` can be generated with
`asusius doctor --hardware-report --format json`. Use fake hardware (`ASUSIUS_FAKE_ROOT`) for development. Tests must not change
hardware, real desktop settings or install updates. GUI QA instructions and memory
limits are in [docs/UI.md](docs/UI.md). Include a regression test for behavioral fixes,
and fake screenshots for visible changes. Explain what you tested and any limits.
