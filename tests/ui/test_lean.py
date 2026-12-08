# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""ASUSIUS_RENDERER selection in ui/lean.py: which values actually set GSK_RENDERER."""
import os
import tempfile
import unittest
from pathlib import Path

from asusius.ui.lean import (
    RENDERER_ENV,
    choose_renderer,
    find_intel_drm_device_id,
    find_intel_vulkan_icds,
    find_mesa_egl_vendors,
)


class RendererSelectionTests(unittest.TestCase):
    def setUp(self):
        keys = (
            "GSK_RENDERER",
            RENDERER_ENV,
            "VK_DRIVER_FILES",
            "VK_ICD_FILENAMES",
            "MESA_VK_DEVICE_SELECT",
            "__EGL_VENDOR_LIBRARY_FILENAMES",
        )
        self._saved = {k: os.environ.get(k) for k in keys}
        for k in keys:
            os.environ.pop(k, None)
        self.addCleanup(self._restore)

    def _restore(self):
        for key, value in self._saved.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value

    def test_gl_forces_gsk_renderer_gl(self):
        os.environ[RENDERER_ENV] = "gl"
        self.assertEqual(choose_renderer(), "gl")
        self.assertEqual(os.environ.get("GSK_RENDERER"), "gl")

    def test_ngl_and_vulkan_set_gsk_renderer(self):
        for want in ("ngl", "vulkan"):
            os.environ.pop("GSK_RENDERER", None)
            os.environ[RENDERER_ENV] = want
            self.assertEqual(choose_renderer(), want)
            self.assertEqual(os.environ.get("GSK_RENDERER"), want)

    def test_unset_forces_cairo(self):
        self.assertEqual(choose_renderer(), "cairo")
        self.assertEqual(os.environ.get("GSK_RENDERER"), "cairo")

    def test_default_and_empty_leave_gsk_renderer_unset(self):
        os.environ[RENDERER_ENV] = "default"
        self.assertEqual(choose_renderer(), "default")
        self.assertIsNone(os.environ.get("GSK_RENDERER"))
        os.environ[RENDERER_ENV] = ""
        self.assertEqual(choose_renderer(), "default")
        self.assertIsNone(os.environ.get("GSK_RENDERER"))

    def test_cairo_and_unknown_force_cairo(self):
        os.environ[RENDERER_ENV] = "cairo"
        self.assertEqual(choose_renderer(), "cairo")
        self.assertEqual(os.environ.get("GSK_RENDERER"), "cairo")
        os.environ[RENDERER_ENV] = "software"
        self.assertEqual(choose_renderer(), "cairo")
        self.assertEqual(os.environ.get("GSK_RENDERER"), "cairo")

    def test_explicit_gsk_renderer_wins(self):
        os.environ["GSK_RENDERER"] = "cairo"
        os.environ[RENDERER_ENV] = "gl"
        self.assertEqual(choose_renderer(), "cairo")
        self.assertEqual(os.environ.get("GSK_RENDERER"), "cairo")

    def test_case_and_whitespace_are_normalised(self):
        os.environ[RENDERER_ENV] = "  GL  "
        self.assertEqual(choose_renderer(), "gl")
        self.assertEqual(os.environ.get("GSK_RENDERER"), "gl")

    def test_intel_vulkan_pins_cross_distro_icd_and_drm_device(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            vk_dir = root / "vulkan"
            egl_dir = root / "egl"
            drm_dir = root / "drm"
            vk_dir.mkdir()
            egl_dir.mkdir()
            (drm_dir / "card0" / "device").mkdir(parents=True)
            (drm_dir / "card1" / "device").mkdir(parents=True)
            (drm_dir / "card1-eDP-1" / "device").mkdir(parents=True)

            (vk_dir / "nvidia_icd.json").write_text("{}")
            ubuntu_icd = vk_dir / "intel_icd.json"
            arch_icd = vk_dir / "intel_icd.x86_64.json"
            ubuntu_icd.write_text("{}")
            arch_icd.write_text("{}")
            (egl_dir / "10_nvidia.json").write_text("{}")
            mesa_egl = egl_dir / "50_mesa.json"
            mesa_egl.write_text("{}")
            (drm_dir / "card0" / "device" / "vendor").write_text("0x10de\n")
            (drm_dir / "card0" / "device" / "device").write_text("0x2dd8\n")
            (drm_dir / "card1" / "device" / "vendor").write_text("0x8086\n")
            (drm_dir / "card1" / "device" / "device").write_text("0xa78b\n")

            os.environ[RENDERER_ENV] = "intel-vulkan"
            res = choose_renderer(drm_root=drm_dir, vulkan_dirs=[vk_dir], egl_dirs=[egl_dir])
            self.assertEqual(res, "intel-vulkan")
            self.assertEqual(os.environ.get("GSK_RENDERER"), "vulkan")
            expected_icds = f"{ubuntu_icd}:{arch_icd}"
            self.assertEqual(os.environ.get("VK_DRIVER_FILES"), expected_icds)
            self.assertEqual(os.environ.get("VK_ICD_FILENAMES"), expected_icds)
            self.assertEqual(os.environ.get("MESA_VK_DEVICE_SELECT"), "8086:a78b!")
            self.assertEqual(os.environ.get("__EGL_VENDOR_LIBRARY_FILENAMES"), str(mesa_egl))
            self.assertEqual(find_intel_drm_device_id(drm_dir), "8086:a78b!")
            self.assertEqual(find_intel_vulkan_icds([vk_dir]), [str(ubuntu_icd), str(arch_icd)])
            self.assertEqual(find_mesa_egl_vendors([egl_dir]), [str(mesa_egl)])

    def test_intel_ngl_pins_mesa_egl_and_falls_back_when_missing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            egl_dir = root / "egl"
            vk_dir = root / "vk"
            egl_dir.mkdir()
            vk_dir.mkdir()
            (egl_dir / "10_nvidia.json").write_text("{}")
            (egl_dir / "nvidia_mesa_fake.json").write_text("{}")
            mesa = egl_dir / "50_mesa.json"
            mesa.write_text("{}")

            os.environ[RENDERER_ENV] = "intel-ngl"
            res = choose_renderer(vulkan_dirs=[vk_dir], egl_dirs=[egl_dir])
            self.assertEqual(res, "intel-ngl")
            self.assertEqual(os.environ.get("GSK_RENDERER"), "ngl")
            self.assertEqual(os.environ.get("__EGL_VENDOR_LIBRARY_FILENAMES"), str(mesa))

            # Missing files safely fall back to cairo
            mesa.unlink()
            os.environ.pop("GSK_RENDERER", None)
            os.environ[RENDERER_ENV] = "intel-ngl"
            self.assertEqual(choose_renderer(vulkan_dirs=[vk_dir], egl_dirs=[egl_dir]), "cairo")
            self.assertEqual(os.environ.get("GSK_RENDERER"), "cairo")

            os.environ.pop("GSK_RENDERER", None)
            os.environ[RENDERER_ENV] = "intel-vulkan"
            self.assertEqual(choose_renderer(vulkan_dirs=[vk_dir], egl_dirs=[egl_dir]), "cairo")
            self.assertEqual(os.environ.get("GSK_RENDERER"), "cairo")


if __name__ == "__main__":
    unittest.main()
