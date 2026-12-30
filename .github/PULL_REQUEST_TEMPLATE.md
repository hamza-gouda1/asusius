## What changed

## Checked
- [ ] `cargo fmt --all -- --check` passes
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` and `cargo clippy -p asusius-gui --all-targets --features qa -- -D warnings` pass
- [ ] `cargo test --workspace --locked` and `cargo test -p asusius-gui --features qa --test stage4_qa_tests --locked` pass
- [ ] `shellcheck -S warning install.sh uninstall.sh tests/*.sh packaging/deb/build-deb.sh packaging/deb/postinst && bash tests/test_install.sh` passes
- [ ] `gjs` extension suites (`test_quick_profiles`, `test_gestures`, `test_desktop_drag`, `test_app_drag`, `test_gesture_session`, `test_ipc_client`, `test_ego_compliance`) and `python3 tools/package_ego_extension.py --check` pass
- [ ] `desktop-file-validate data/Asusius.desktop`, `appstreamcli validate --no-net data/Asusius.metainfo.xml`, `udevadm verify packaging/udev/99-asusius.rules`, and `systemd-sysusers --dry-run - < packaging/sysusers/asusius.conf` pass
- [ ] No test writes to real hardware (fake tree or fake transport only)
- [ ] Screenshots attached for UI changes
