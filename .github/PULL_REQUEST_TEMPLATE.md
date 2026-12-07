## What changed

## Checked
- [ ] `PYTHONPATH=src python3 -m unittest discover -s tests -q` passes
- [ ] `ruff check src tests tools` passes
- [ ] `shellcheck -S warning install.sh uninstall.sh tests/test_install.sh && bash tests/test_install.sh` passes
- [ ] `gjs` extension suites (`test_quick_profiles`, `test_gestures`, `test_desktop_drag`, `test_app_drag`, `test_gesture_session`) pass
- [ ] `desktop-file-validate data/Asusius.desktop` and `appstreamcli validate --no-net data/Asusius.metainfo.xml` pass
- [ ] No test writes to real hardware (fake tree or fake transport only)
- [ ] Screenshots attached for UI changes
