# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""D-Bus write names and signatures, checked against asusd 6.3 / supergfxd introspection."""
import unittest

from asusius.backends.dbus import DBusBackend, direction_to_name, speed_to_name
from asusius.core import FanCurve, KbdEffect, Profile


class Rec:
    def __init__(self):
        self.calls, self.sets = [], []

    def name_has_owner(self, n):
        return True
    def introspect(self, d, p):
        return '<node><node name="tuf"/></node>'
    def get_property(self, d, p, i, prop):
        return {"Brightness": 3, "SupportedBrightness": [0, 1, 2, 3]}[prop]
    def get_all(self, d, p, i):
        return {"LedModeData": (0, 0, (155, 31, 64), (0, 0, 0), "Med", "Right"),
                "LedMode": 0, "Brightness": 3}
    def set_property(self, d, p, i, prop, sig, value):
        self.sets.append((p, i, prop, sig, value))
    def call(self, d, p, i, method, sig=None, args=()):
        self.calls.append((i, method, sig, args))


class DBusWrites(unittest.TestCase):
    def test_fan_curve_signature(self):
        t = Rec()
        curve = FanCurve.from_lists("cpu", [30 + 10 * i for i in range(8)],
                                    [10 * i for i in range(8)], True)
        DBusBackend(t).set_fan_curve(Profile.QUIET, curve)
        iface, method, sig, args = t.calls[0]
        self.assertEqual((iface, method), ("xyz.ljones.FanCurves", "SetFanCurve"))
        self.assertEqual(sig, "(u(s(yyyyyyyy)(yyyyyyyy)b))")
        self.assertEqual(len(args[1][1]), 8)
        self.assertEqual(len(args[1][2]), 8)

    def test_reset_uses_set_curves_to_defaults(self):
        t = Rec()
        DBusBackend(t).reset_fan_curves(Profile.BALANCED)
        self.assertEqual(t.calls[0][1], "SetCurvesToDefaults")
        self.assertEqual(t.calls[0][2], "(u)")

    def test_led_mode_data_uses_string_speed_direction(self):
        t = Rec()
        be = DBusBackend(t)
        be.set_kbd_effect(KbdEffect(mode=0, colour1=(1, 2, 3), speed=2, direction=1))
        self.assertEqual(t.sets[0][3], "(uu(yyy)(yyy)ss)")
        self.assertEqual(t.sets[0][4][4:], ("High", "Left"))
        data = be.get_kbd_rgb()["mode_data"]
        self.assertEqual((data["speed"], data["direction"]), (1, 0))

    def test_name_mapping(self):
        self.assertEqual(speed_to_name(0xF5), "High")
        self.assertEqual(speed_to_name(0xE1), "Low")
        self.assertEqual(direction_to_name(9), "Right")

    def test_one_shot_full_charge(self):
        t = Rec()
        DBusBackend(t).one_shot_full_charge()
        self.assertEqual(t.calls[0][:2], ("xyz.ljones.Platform", "OneShotFullCharge"))

    def test_set_attribute_validates_armoury_bounds_and_enums(self):
        from asusius.backends.dbus import ARMOURY_PATH
        from asusius.core import ValidationError

        class BoundedTransport(Rec):
            def introspect(self, d, p):
                if p == ARMOURY_PATH:
                    return '<node><node name="ppt_pl1_spl"/><node name="panel_overdrive"/></node>'
                return "<node/>"

            def get_all(self, d, p, i):
                if p.endswith("/ppt_pl1_spl"):
                    return {"CurrentValue": 80, "MinValue": 5, "MaxValue": 115,
                            "ScalarIncrement": 5}
                return {"CurrentValue": 1, "PossibleValues": ["0", "1"]}

        be = DBusBackend(BoundedTransport())
        with self.assertRaises(ValidationError):
            be.set_attribute("ppt_pl1_spl", 200)
        with self.assertRaises(ValidationError):
            be.validate_write("set_attribute", "ppt_pl1_spl", 7)
        with self.assertRaises(ValidationError):
            be.set_attribute("panel_overdrive", 2)
        be.set_attribute("ppt_pl1_spl", 85)
        be.set_attribute("panel_overdrive", 0)
        self.assertEqual(len(be.t.sets), 2)

    def test_asusd_disconnect_falls_back_to_upower_ppd_and_guards_gpu_enum(self):
        from asusius.backends.dbus import (
            ASUSD,
            PPD_UPOWER,
            PPD_UPOWER_PATH,
            SUPERGFX,
        )
        from asusius.core import BackendError, BackendUnavailable, GpuMode

        class SwitchTransport(Rec):
            def __init__(self):
                super().__init__()
                self.asusd_up = True

            def name_has_owner(self, n):
                if n == ASUSD:
                    return self.asusd_up
                return n in (PPD_UPOWER, SUPERGFX)

            def get_property(self, d, p, i, prop):
                if d == ASUSD:
                    self.asusd_up = False
                    raise BackendUnavailable("asusd stopped")
                if d == PPD_UPOWER:
                    return "power-saver"
                return super().get_property(d, p, i, prop)

            def call(self, d, p, i, method, sig=None, args=()):
                if d == SUPERGFX and method == "Mode":
                    return (99,)
                if d == SUPERGFX and method == "Supported":
                    return ([0, 1],)
                if d == SUPERGFX and method == "PendingMode":
                    return (99,)
                return (None,)

        t = SwitchTransport()
        be = DBusBackend(t)
        self.assertIs(be.get_profile(), Profile.QUIET)
        be.set_profile(Profile.PERFORMANCE)
        self.assertEqual(t.sets[-1][:3], (PPD_UPOWER_PATH, PPD_UPOWER, "ActiveProfile"))
        with self.assertRaises(BackendError):
            be.get_gpu_mode()
        t2 = SwitchTransport()
        t2.call = lambda d, p, i, m, sig=None, args=(): (
            (0,) if m == "Mode" else ([0, 1],) if m == "Supported" else
            (99,) if m == "PendingMode" else (None,))
        st = DBusBackend(t2).get_gpu_status()
        self.assertIs(st.mode, GpuMode.HYBRID)
        self.assertIsNone(st.pending_mode)


if __name__ == "__main__":
    unittest.main()
