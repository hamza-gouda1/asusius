# Contributing

Open an issue describing the problem and the relevant laptop model, distribution,
kernel and asusd/supergfxd versions, or include redacted diagnostics from `asusius doctor`.
Always verify usernames, serials and other private data are removed from logs. Report security issues privately as described in [SECURITY.md](SECURITY.md).

Keep changes focused. Follow Rust 2021 (`MSRV 1.89`, `#![forbid(unsafe_code)]`,
`#![deny(clippy::all)]`), existing style, and GPL-3.0-or-later headers with
Copyright (C) Hamza Gouda. Install the system GTK 4 / Libadwaita development
libraries from [INSTALL.md](docs/INSTALL.md).

Run the checks from the repository root:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p asusius-gui --all-targets --features qa -- -D warnings
cargo test --workspace --locked
cargo test -p asusius-gui --features qa --test stage4_qa_tests --locked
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
`asusius doctor --hardware-report --format json`. Use fake hardware (`ASUSIUS_FAKE_ROOT`
or `ASUSIUS_FAKE_WORLD=1`) for development. Tests must not change hardware, real desktop
settings or install updates. GUI QA instructions and memory limits are in
[docs/UI.md](docs/UI.md). Include a regression test for behavioral fixes and explain
what you tested and any limits.
