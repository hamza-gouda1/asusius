# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""Telemetry layer without hardware: parsers, rate maths, ring buffers, power gating."""
import math
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from asusius.backends.fake import build_fake_tree
from asusius.telemetry import Sampler, Store, fmt
from asusius.telemetry.cpu import parse_cpulist, parse_loadavg, parse_stat, usage
from asusius.telemetry.gpu_intel import DrmClients, parse_fdinfo
from asusius.telemetry.gpu_nvidia import NvidiaGpu, parse_smi
from asusius.telemetry.memory import (PSI_MISSING, MemoryReader, derive, parse_meminfo,
                                      parse_mm_stat, parse_psi)
from asusius.telemetry.network import parse_net_dev, parse_wireless
from asusius.telemetry.procs import app_from_cgroup, parse_io, parse_pid_stat
from asusius.telemetry.sensors import Sensors
from asusius.telemetry.storage import disk_rates, parse_diskstats, parse_mounts
from asusius.telemetry.util import nice_ceiling, rate

FIX = Path(__file__).parent / "fixtures" / "telemetry"


def fx(name: str) -> bytes:
    return (FIX / name).read_bytes()


class CpuTests(unittest.TestCase):
    def test_parse_stat(self):
        agg, per, misc = parse_stat(fx("proc_stat_1"))
        self.assertEqual(agg, (1000, 10, 500, 8000, 100, 20, 30, 0))
        self.assertEqual(sorted(per), [0, 1])
        self.assertEqual(misc["ctxt"], 900000)
        self.assertEqual(misc["intr"], 123456)
        self.assertEqual(misc["procs_running"], 2)

    def test_usage_matches_top_definition(self):
        a, pa, _ = parse_stat(fx("proc_stat_1"))
        b, pb, _ = parse_stat(fx("proc_stat_2"))
        busy, user, system, iowait = usage(b, a)
        # deltas: user 300 system 100 idle 500 -> busy 400 of 900 (guest not double counted)
        self.assertAlmostEqual(busy, 400 / 900 * 100)
        self.assertAlmostEqual(user, 300 / 900 * 100)
        self.assertAlmostEqual(system, 100 / 900 * 100)
        self.assertEqual(iowait, 0.0)
        self.assertAlmostEqual(user + system + iowait, busy)

    def test_counter_going_backwards_is_clamped(self):
        _, pa, _ = parse_stat(fx("proc_stat_1"))
        _, pb, _ = parse_stat(fx("proc_stat_2"))
        # cpu0: user went 500 -> 450 and nothing else moved: clamped, so no sample at all
        self.assertIsNone(usage(pb[0], pa[0]))
        self.assertIsNone(usage(pa[1], pa[1]))  # no time passed

    def test_cpulist_and_loadavg(self):
        self.assertEqual(parse_cpulist("0-3,8,10-11"), [0, 1, 2, 3, 8, 10, 11])
        self.assertEqual(parse_cpulist(""), [])
        self.assertEqual(parse_loadavg("0.18 0.50 0.85 1/2564 1095978"),
                         (0.18, 0.5, 0.85, 1, 2564))


class MemoryTests(unittest.TestCase):
    def test_meminfo_units_and_partition(self):
        mi = parse_meminfo(fx("meminfo"))
        self.assertEqual(mi["MemTotal"], 15958804 * 1024)
        self.assertEqual(mi["HugePages_Total"], 0)  # unitless stays as is
        d = derive(mi)
        self.assertEqual(d["in_use"] + d["reclaimable"] + d["free"], d["total"])
        self.assertEqual(d["in_use"], (15958804 - 7360708) * 1024)  # procps 4 "used"
        self.assertEqual(d["buff_cache"], (380420 + 5793804 + 487980) * 1024)
        self.assertEqual(d["swap_used"], (4194300 - 1672332) * 1024)

    def test_psi(self):
        p = parse_psi("some avg10=1.50 avg60=0.20 avg300=0.00 total=123\n"
                      "full avg10=0.10 avg60=0.00 avg300=0.00 total=5")
        self.assertEqual(p["some"]["avg10"], 1.5)
        self.assertEqual(p["full"]["total"], 5)
        self.assertIsNone(parse_psi(None))

    def test_parse_meminfo_tolerant(self):
        mi = parse_meminfo(b"MemTotal: 100 kB\nBad: xyz kB\nMemFree: 50 kB\n"
                           b"HugePages_Total: 0\n\nJunk\nSwapTotal: 10 kB\n")
        # one malformed line leaves that field absent; the others still parse
        self.assertEqual(mi, {"MemTotal": 100 * 1024, "MemFree": 50 * 1024,
                              "HugePages_Total": 0, "SwapTotal": 10 * 1024})

    def test_derive_v2_validity(self):
        d = derive({})
        for key in ("total", "free", "available", "in_use", "reclaimable", "file",
                    "slab", "page_tables", "kernel_stack"):
            self.assertIsNone(d[key], key)  # absent sources stay None, never zeros
        self.assertEqual((d["swap_total"], d["swap_used"], d["anon"]), (0, 0, 0))
        d = derive({"MemTotal": 1000, "MemFree": 400})
        self.assertIsNone(d["available"])  # no free-fallback for the estimate
        self.assertIsNone(d["in_use"])
        self.assertIsNone(d["reclaimable"])
        self.assertEqual(d["free"], 400)
        d = derive({"MemTotal": 1000, "MemFree": 400, "MemAvailable": 700})
        self.assertEqual((d["in_use"], d["reclaimable"], d["available"]), (300, 300, 700))
        d = derive({"MemTotal": 1000, "MemFree": 2000, "MemAvailable": 1500})
        self.assertEqual((d["free"], d["available"], d["in_use"]), (1000, 1000, 0))

    def test_derive_available_below_free(self):
        d = derive({"MemTotal": 1000, "MemFree": 900, "MemAvailable": 300})
        self.assertEqual(d["in_use"], 700)  # the estimate stays total - available
        self.assertEqual(d["reclaimable"], 0)  # clamped; the old identity may break

    def test_derive_new_series_keys(self):
        d = derive({"Active(file)": 100, "Inactive(file)": 50, "Shmem": 999})
        self.assertEqual(d["file"], 150)  # file-backed LRU only, never Shmem
        self.assertIsNone(derive({"Active(file)": 100})["file"])
        self.assertEqual(derive({"Slab": 500})["slab"], 500)
        self.assertEqual(derive({"SReclaimable": 300, "SUnreclaim": 200})["slab"], 500)
        self.assertIsNone(derive({"SReclaimable": 300})["slab"])
        # KReclaimable includes SReclaimable and is never added to the slab figures
        self.assertEqual(derive({"KReclaimable": 999, "SReclaimable": 300,
                                 "SUnreclaim": 200})["slab"], 500)
        d = derive({"PageTables": 123, "KernelStack": 45})
        self.assertEqual((d["page_tables"], d["kernel_stack"]), (123, 45))
        self.assertIsNone(derive({})["page_tables"])
        self.assertIsNone(derive({})["kernel_stack"])

    def test_swap_states(self):
        self.assertEqual(derive({"SwapTotal": 100, "SwapFree": 40})["swap_used"], 60)
        self.assertEqual(derive({"SwapTotal": 0, "SwapFree": 0})["swap_used"], 0)
        self.assertEqual(derive({"SwapTotal": 10, "SwapFree": 50})["swap_used"], 0)
        # absent lines (no-swap meminfo) keep the legacy 0-defaults, never negative
        self.assertEqual((derive({})["swap_total"], derive({})["swap_used"]), (0, 0))

    def test_parse_psi_tolerant(self):
        p = parse_psi("some avg10=1.5 avg60=oops avg300=0.4 total=7\n"
                      "notaline\nfull avg10=0.25\n")
        self.assertEqual(p["some"], {"avg10": 1.5, "avg300": 0.4, "total": 7.0})
        self.assertNotIn("notaline", p)  # a line with no parsable entries is dropped
        self.assertEqual(p["full"], {"avg10": 0.25})
        self.assertEqual(parse_psi("full avg10=1.0"), {"full": {"avg10": 1.0}})
        self.assertIsNone(parse_psi(None))

    def test_nonfinite_and_negative_psi_counters_are_ignored(self):
        self.assertEqual(parse_psi("some avg10=inf avg60=0.01 avg300=-1 total=nan"),
                         {"some": {"avg60": 0.01}})

    def test_memory_view_distinguishes_unknown_swap_from_zero_capacity(self):
        for fields, total, used in (
                ({"SwapTotal": 100}, 100, None),
                ({"SwapFree": 40}, None, None),
                ({"SwapTotal": 0, "SwapFree": 0}, 0, 0),
                ({"SwapTotal": 100, "SwapFree": 40}, 100, 60)):
            d = derive(fields)
            self.assertEqual((d["swap_capacity_bytes"], d["swap_used_bytes"]),
                             (total, used))

    def test_parse_mm_stat_unchanged(self):
        self.assertEqual(parse_mm_stat("100 25 30 0 0 0 0 0"), (100, 25, 30))
        self.assertEqual(parse_mm_stat("100 25"), (100, 25, None))
        self.assertEqual(parse_mm_stat("x -5 30"), (None, None, 30))
        for text in ("", None, "x y z"):
            self.assertIsNone(parse_mm_stat(text))


class MemoryReaderTests(unittest.TestCase):
    """Reader-level memory tests: PSI absence, vmstat gating and counter parsing."""

    def _tree(self, root: Path, *, psi: str | None = "valid", vmstat: str | None = None,
              meminfo: bytes = (b"MemTotal: 1000 kB\nMemFree: 400 kB\n"
                                b"MemAvailable: 700 kB\nAnonPages: 300 kB\n")) -> None:
        (root / "proc").mkdir(parents=True, exist_ok=True)
        (root / "proc/meminfo").write_bytes(meminfo)
        if psi is not None:
            (root / "proc/pressure").mkdir(exist_ok=True)
            text = ("some avg10=1.50 avg60=0.20 avg300=0.00 total=123\n"
                    "full avg10=0.10 avg60=0.00 avg300=0.00 total=5\n") if psi == "valid" else psi
            (root / "proc/pressure/memory").write_text(text)
        if vmstat is not None:
            (root / "proc/vmstat").write_text(vmstat)

    def _sample(self, root: Path, now: float,
                reader: MemoryReader | None = None) -> tuple[dict, dict]:
        vals, info = {}, {}
        (reader or MemoryReader(str(root))).sample(now, vals, info)
        return vals, info["mem"]

    def test_missing_psi_reports_reason(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            self._tree(root, psi=None)
            vals, mem = self._sample(root, 1.0)
            self.assertIsNone(mem["psi"])
            self.assertEqual(mem["psi_reason"], PSI_MISSING)
            self.assertNotIn("mem.psi_some", vals)

    def test_psi_missing_some_line_keeps_full(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            self._tree(root, psi="full avg10=0.5 avg60=0.1 avg300=0.0 total=9\n")
            vals, mem = self._sample(root, 1.0)
            self.assertEqual(mem["psi"], {"full": {"avg10": 0.5, "avg60": 0.1,
                                                   "avg300": 0.0, "total": 9.0}})
            self.assertIsNone(vals.get("mem.psi_some"))  # no fabricated pressure value

    def test_vmstat_gating_and_parsing(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            self._tree(root, vmstat="nr_free_pages 1\npswpin 100\npswpout 40\n")
            reader = MemoryReader(str(root))
            opens = []
            real_open = os.open

            def counting(path, *args, **kwargs):
                if "vmstat" in str(path):
                    opens.append(str(path))
                return real_open(path, *args, **kwargs)

            with mock.patch("asusius.telemetry.util.os.open", side_effect=counting):
                _, mem = self._sample(root, 1.0)
                self.assertEqual(opens, [])  # track_swap False: zero vmstat reads
                self.assertNotIn("pswpin", mem)
                self.assertNotIn("pswpout", mem)
                self.assertNotIn("vmstat_t", mem)
                reader.track_swap = True
                _, mem = self._sample(root, 2.0, reader)
                self.assertEqual(len(opens), 1)  # exactly one read once enabled
                self.assertEqual((mem["pswpin"], mem["pswpout"], mem["vmstat_t"]),
                                 (100, 40, 2.0))
                _, mem = self._sample(root, 2.5, reader)
                self.assertEqual(len(opens), 1)  # throttled: no second read
                self.assertNotIn("pswpin", mem)  # skipped tick: keys absent, no reuse
                _, mem = self._sample(root, 3.0, reader)
                self.assertEqual(len(opens), 2)
                self.assertEqual(mem["pswpin"], 100)

    def test_vmstat_malformed_line_leaves_counter_absent(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            self._tree(root, vmstat="pswpin abc\npswpout 40\n")
            reader = MemoryReader(str(root))
            reader.track_swap = True
            _, mem = self._sample(root, 1.0, reader)
            self.assertNotIn("pswpin", mem)  # malformed line: that counter absent, not 0
            self.assertEqual(mem["pswpout"], 40)
            self.assertEqual(mem["vmstat_t"], 1.0)

    def test_vmstat_absent_file_never_publishes_counters(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            self._tree(root)
            reader = MemoryReader(str(root))
            reader.track_swap = True
            _, mem = self._sample(root, 1.0, reader)
            for key in ("pswpin", "pswpout"):
                self.assertNotIn(key, mem)
            self.assertEqual(mem["vmstat_t"], 1.0)  # attempted read invalidates the baseline


class MemoryFixtureTests(unittest.TestCase):
    """FakeWorld memory narratives, degenerate knobs and the MemHistory wiring."""

    def _walk(self, root: Path, world, times: list[float]) -> list[dict]:
        """Primitive snapshots (walker rows are mutable and reused between walks)."""
        from asusius.telemetry.procs import ProcessWalker
        walker = ProcessWalker(str(root))
        rows = []
        for t in times:
            world.advance(t)
            rows.append({p.pid: (p.start, p.mem, p.rss, p.app)
                         for p in walker.walk(t)})
        return rows

    def test_sampler_feeds_mem_history(self):
        from asusius.telemetry.fake import FakeWorld
        with tempfile.TemporaryDirectory() as d:
            root = build_fake_tree(Path(d) / "root")
            w = FakeWorld(root)
            w.advance(100.0)
            s = Sampler(str(root), fake=True)
            for t in (101.0, 102.0, 103.0):
                w.advance(t)
                s.sample(t)
            mh = s.mem_history
            self.assertEqual(mh.count, 3)  # 1 Hz ticks all commit
            self.assertIs(mh.store, s.mem_history.store)
            self.assertEqual(mh.last("total"), 16 * (1 << 30) - 420 * (1 << 20))
            self.assertGreater(mh.last("in_use"), 0)
            self.assertIsNone(mh.last("file"))  # default world: no Active(file) lines
            self.assertIsNone(mh.last("pswpin_bps"))  # default world: no vmstat at all
            # the shared store and its mem.* vals keys keep flowing untouched
            self.assertIsNotNone(s.store.last("mem.in_use"))
            self.assertIsNotNone(s.store.last("mem.swap_used"))
            self.assertEqual(s.info["mem"]["psi"]["some"]["avg10"], 0.0)

    def test_file_rise_narrative(self):
        from asusius.telemetry.fake import FakeWorld
        with tempfile.TemporaryDirectory() as d:
            root = build_fake_tree(Path(d) / "root")
            w = FakeWorld(root, mode="file-rise")
            reader = MemoryReader(str(root))
            reader.track_swap = True
            rows = []
            for t in (100.0, 130.0, 160.0):
                w.advance(t)
                vals, info = {}, {}
                reader.sample(t, vals, info)
                rows.append(info["mem"])
            a, _, b = rows
            self.assertGreater(b["file"], a["file"] + 200 * (1 << 20))  # cache rises
            self.assertLess(abs(b["available"] - a["available"]), 300 * 1024)  # steady
            self.assertLess(abs(b["anon"] - a["anon"]), 100 * (1 << 20))  # flat
            self.assertLess(a["psi"]["some"]["avg10"], 0.05)  # PSI near zero, steady
            self.assertLess(b["psi"]["some"]["avg10"], 0.05)
            self.assertEqual((a["pswpin"], a["pswpout"]), (0, 0))  # quiet swap: real 0
            self.assertIn("vmstat_t", a)
            self.assertTrue(0 < a["swap_used"] < 2 * (1 << 30))
            self.assertEqual(b["total"], a["total"])
            # an hour in: every narrative level is clamped into [floor, MemTotal]
            w.advance(3700.0)
            vals, info = {}, {}
            reader.sample(3700.0, vals, info)
            late = info["mem"]
            self.assertLess(late["file"], 9 * (1 << 30))  # capped, never tens of GiB
            self.assertLess(late["anon"], 7 * (1 << 30))  # anon stays flat
            self.assertLess(late["available"], 16 * (1 << 30))
            self.assertGreater(late["available"], 0)

    def test_anon_rise_narrative(self):
        from asusius.telemetry.fake import FakeWorld
        with tempfile.TemporaryDirectory() as d:
            root = build_fake_tree(Path(d) / "root")
            w = FakeWorld(root, mode="anon-rise")
            reader = MemoryReader(str(root))
            reader.track_swap = True
            rows = []
            t = 100.0
            for i in range(30):  # 2 s ticks: dt stays under the suspend-freeze gap
                w.advance(t)
                if i in (0, 15, 29):  # world elapsed ~1 s, ~31 s, ~59 s
                    vals, info = {}, {}
                    reader.sample(t, vals, info)
                    rows.append(info["mem"])
                t += 2.0
            a, mid, b = rows
            self.assertGreater(b["anon"], a["anon"] + 400 * (1 << 20))  # anon rises
            self.assertLess(b["available"], a["available"] - 400 * (1 << 20))  # depletes
            self.assertGreater(b["psi"]["some"]["avg10"], a["psi"]["some"]["avg10"])
            self.assertGreater(b["psi"]["full"]["avg10"], 0.0)
            self.assertEqual(a["pswpin"], 0)  # swap-out story: pswpin stays ~0
            self.assertGreater(b["pswpout"], a["pswpout"])  # swap-out counter grows
            self.assertGreater(b["swap_used"], a["swap_used"])  # SwapFree drops
            self.assertEqual(b["total"], 16 * (1 << 30) - 420 * (1 << 20))  # constant
            # a big jump later: levels clamp into [floor, MemTotal], PSI at ceiling
            w.advance(4100.0)
            vals, info = {}, {}
            reader.sample(4100.0, vals, info)
            late = info["mem"]
            self.assertLess(late["anon"], 16 * (1 << 30))  # not 89 GiB on a 16 GiB box
            self.assertGreater(late["available"], 0)
            self.assertLess(late["available"], 16 * (1 << 30))
            self.assertAlmostEqual(late["psi"]["some"]["avg10"], 4.0)
            self.assertLessEqual(late["swap_used"], 4 * (1 << 30))  # never over-full

    def test_degenerate_fixture_knobs(self):
        from asusius.telemetry.fake import FakeWorld
        with tempfile.TemporaryDirectory() as d:
            root = build_fake_tree(Path(d) / "root")
            w = FakeWorld(root, psi=False, swap=False, mem_missing=("MemAvailable",),
                          mem_bad=("Shmem",))
            w.advance(10.0)
            _, mem = MemoryReaderTests._sample(self, root, 10.0)
            self.assertIsNone(mem["psi"])  # no /proc/pressure/memory at all
            self.assertEqual(mem["psi_reason"], PSI_MISSING)
            self.assertEqual((mem["swap_total"], mem["swap_used"]), (0, 0))
            self.assertIsNone(mem["available"])  # MemAvailable line dropped
            self.assertEqual(mem["shmem"], 0)  # malformed line -> legacy 0-default

    def test_process_fixture_knobs(self):
        from asusius.telemetry.fake import FakeWorld
        with tempfile.TemporaryDirectory() as d:
            root = build_fake_tree(Path(d) / "root")
            w = FakeWorld(root, restart_pid=2101, restart_after=2.0, growing_pid=2610,
                          partial_statm_pid=1460, long_label_pid=2610, perf_pids=24)
            rows = self._walk(root, w, [100.0, 102.0, 112.0])
            first, after_restart, later = rows
            # same PID, different start time across advances -> a new walker identity
            self.assertEqual(after_restart[2101][0], 9000 + 2101)
            self.assertNotEqual(first[2101][0], after_restart[2101][0])
            # unreadable statm -> the walker falls back to the RSS estimate
            start, mem, rss, _app = after_restart[1460]
            self.assertEqual(mem, rss)
            self.assertGreater(mem, 0)
            # the overlong app label survives the cgroup parse
            self.assertGreater(len(first[2610][3]), 100)
            # deterministic perf fixture: 12 app groups with distinct footprints
            perf = [v for pid, v in later.items() if pid >= 20000]
            self.assertEqual(len(perf), 24)
            self.assertTrue(all(v[3] and v[3].startswith("org.perf.App") for v in perf))
            totals = {}
            for _start, mem, _rss, app in perf:
                totals[app] = totals.get(app, 0) + mem
            self.assertEqual(len(totals), 12)
            ordered = [totals[f"org.perf.App{j}"] for j in range(12)]
            self.assertEqual(len(set(ordered)), 12)  # no colliding per-app footprints
            self.assertEqual(ordered, sorted(ordered))  # sizes rise with app index
            # the growing app's private memory ramps (unsaturated) over the window
            self.assertGreater(later[2610][1], first[2610][1])
            self.assertGreater(later[2610][1] - first[2610][1], 10 * (1 << 20))


class DiskNetTests(unittest.TestCase):
    def test_diskstats_rates(self):
        a = parse_diskstats(fx("diskstats_1"))
        b = parse_diskstats(fx("diskstats_2"))
        self.assertIn("loop0", a)
        r = disk_rates(b["nvme0n1"], a["nvme0n1"], 2.0)
        self.assertAlmostEqual(r["read"], 4096 * 512 / 2.0)  # sectors are always 512 B
        self.assertAlmostEqual(r["write"], 2048 * 512 / 2.0)
        self.assertAlmostEqual(r["busy"], 250 / 2000 * 100)
        self.assertIsNone(disk_rates(a["nvme0n1"], b["nvme0n1"], 2.0))  # counter reset

    def test_mounts(self):
        text = ("/dev/nvme0n1p5 / ext4 rw 0 0\n/dev/loop3 /snap/x squashfs ro 0 0\n"
                "tmpfs /run tmpfs rw 0 0\n/dev/nvme0n1p5 /var/snap ext4 rw 0 0\n"
                "/dev/sda1 /media/My\\040Disk vfat rw 0 0\n")
        self.assertEqual(parse_mounts(text), [("/dev/nvme0n1p5", "/", "ext4"),
                                              ("/dev/sda1", "/media/My Disk", "vfat")])

    def test_net(self):
        n = parse_net_dev(fx("net_dev"))
        self.assertEqual(n["wlp0s20f3"], (2383341107, 2950516, 495606546, 1435522))
        self.assertIn("wg0", n)
        self.assertEqual(parse_wireless(fx("net_wireless").decode())["wlp0s20f3"],
                         (51.0, -59.0))

    def test_rate_helpers(self):
        self.assertEqual(rate(150, 100, 2.0), 25.0)
        self.assertIsNone(rate(50, 100, 1.0))
        self.assertIsNone(rate(150, 100, 0))
        self.assertEqual(nice_ceiling(3.2), 5)
        self.assertEqual(nice_ceiling(0.7), 1)


class GpuTests(unittest.TestCase):
    def test_fdinfo_i915_and_xe(self):
        i = parse_fdinfo(fx("fdinfo_i915"))
        self.assertEqual(i["client"], 38)
        self.assertEqual(i["pdev"], "0000:00:02.0")
        self.assertEqual(i["engines"]["render"], 1418503036860)
        self.assertEqual(i["mem"]["resident-system0"], 184836 * 1024)
        x = parse_fdinfo(fx("fdinfo_xe"))
        self.assertEqual(x["cycles"]["rcs"], 5000)
        self.assertEqual(x["capacity"]["ccs"], 2)
        self.assertIsNone(parse_fdinfo(b"pos:\t0\nflags:\t0\n"))

    def test_drm_client_busy_and_dedup(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            for pid in (100, 200):
                (root / f"proc/{pid}/fd").mkdir(parents=True)
                (root / f"proc/{pid}/fdinfo").mkdir()
            # pid 100 has the same client open twice; pid 200 is another client
            for pid, fd, client in ((100, 3, 1), (100, 4, 1), (200, 5, 2)):
                os.symlink("/dev/dri/renderD128", root / f"proc/{pid}/fd/{fd}")

            def write(ns1, ns2):
                for pid, fd, client, ns in ((100, 3, 1, ns1), (100, 4, 1, ns1),
                                            (200, 5, 2, ns2)):
                    (root / f"proc/{pid}/fdinfo/{fd}").write_text(
                        f"drm-driver:\ti915\ndrm-client-id:\t{client}\n"
                        f"drm-pdev:\t0000:00:02.0\ndrm-engine-render:\t{ns} ns\n")
            write(0, 0)
            c = DrmClients(str(root), "0000:00:02.0")
            c.sample(10.0)
            self.assertEqual(len(c.paths), 2)  # one path per client, not per fd
            write(250_000_000, 100_000_000)  # 0.25 s and 0.1 s busy over 1 s
            eng, per_pid, _ = c.sample(11.0)
            self.assertAlmostEqual(eng["render"], 35.0)
            self.assertAlmostEqual(per_pid[100], 25.0)
            self.assertAlmostEqual(per_pid[200], 10.0)

    def test_parse_smi(self):
        q = parse_smi("NVIDIA GeForce RTX 5050 Laptop GPU, 580.178.04, 3, 1, 23, 8151, 180, "
                      "405, 46, 3.31, 100.00, [N/A], P8")
        self.assertEqual(q["vram_used"], 23 << 20)
        self.assertEqual(q["pstate"], 8)
        self.assertIsNone(q["fan"])
        self.assertEqual(parse_smi("too, short"), {})

    def test_sleeping_dgpu_is_never_queried(self):
        with tempfile.TemporaryDirectory() as d:
            root = build_fake_tree(Path(d) / "root", dgpu_runtime="suspended")
            (root / "sys/bus/pci/devices/0000:01:00.0/power_state").write_text("D3cold\n")
            g = NvidiaGpu(str(root))

            class Boom:
                def __getattr__(self, name):
                    raise AssertionError(f"NVML {name} called on a sleeping GPU")
            def _noop():
                return None

            g.nvml, g.backend = Boom(), "nvml"
            g.release = _noop
            vals, info = {}, {}
            g.sample(1.0, vals, info)
            self.assertEqual(info["dgpu"]["state"], "sleeping")
            self.assertEqual(info["dgpu"]["power_state"], "D3cold")
            self.assertFalse(any(k.startswith("dgpu.") for k in vals))

    def test_unreadable_runtime_state_never_queries_any_backend(self):
        from unittest.mock import Mock
        with tempfile.TemporaryDirectory() as d:
            root = build_fake_tree(Path(d) / "root")
            (root / "sys/bus/pci/devices/0000:01:00.0/power/runtime_status").unlink()
            for backend in ("nvml", "nvidia-smi", "fake"):
                with self.subTest(backend=backend):
                    gpu = NvidiaGpu(str(root), fake=True)
                    gpu.backend = backend
                    gpu.release = Mock()
                    queries = [Mock(side_effect=AssertionError("GPU must not be queried"))
                               for _ in range(3)]
                    gpu._query_nvml, gpu._query_smi, gpu._query_fake = queries
                    values, info = {}, {}
                    gpu.sample(1.0, values, info)
                    self.assertEqual(info["dgpu"]["state"], "unavailable")
                    self.assertIn("unreadable", info["dgpu"]["reason"])
                    self.assertEqual(values, {})
                    for query in queries:
                        query.assert_not_called()

    def test_idle_awake_dgpu_is_released(self):
        with tempfile.TemporaryDirectory() as d:
            root = build_fake_tree(Path(d) / "root")
            g = NvidiaGpu(str(root), fake=True)
            (root / "fake/nvml.json").write_text(
                '{"query": {"util": 0, "mem_util": 0, "temp": 40}, "procs": {}}')
            released = []

            def _mark_released():
                released.append(1)

            g.release = _mark_released
            for i in range(3):
                info = {}
                g.sample(float(i), {}, info)
            self.assertTrue(info["dgpu"].get("released"))
            info = {}
            g.sample(4.0, {}, info)
            self.assertEqual(info["dgpu"]["state"], "idle-released")  # backing off


class ProcessTests(unittest.TestCase):
    def test_pid_stat_with_spaces_and_parens(self):
        st = parse_pid_stat(fx("pid_stat"))
        self.assertEqual(st[0], "Isolated Web Co")
        self.assertEqual((st[3], st[4], st[5], st[6], st[7]), (750, 250, 6, 99999, 51200))
        weird = b"7 (a) b (c)) R 1 1 1 0 -1 0 0 0 0 0 1 2 0 0 20 0 1 0 5 0 9 0\n"
        self.assertEqual(parse_pid_stat(weird)[0], "a) b (c)")

    def test_io(self):
        self.assertEqual(parse_io(fx("pid_io")), (4096, 8192))

    def test_app_from_cgroup(self):
        base = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/"
        cases = {
            "app-gnome-org.gnome.Nautilus-3010.scope": "org.gnome.Nautilus",
            "app-gnome-google\\x2dchrome-1234.scope": "google-chrome",
            "app-flatpak-io.missioncenter.MissionCenter-42.scope":
                "io.missioncenter.MissionCenter",
            "app-org.gnome.Terminal.slice/vte-spawn-1.scope": "org.gnome.Terminal",
            "app-gnome-blueman@autostart.service": "blueman",
        }
        for unit, want in cases.items():
            self.assertEqual(app_from_cgroup(base + unit)[0], want, unit)
        self.assertEqual(app_from_cgroup("0::/system.slice/cron.service"),
                         (None, "cron.service"))
        self.assertEqual(app_from_cgroup("0::/"), (None, None))


class StoreTests(unittest.TestCase):
    def test_ring_wraps_and_keeps_gaps(self):
        s = Store(capacity=4)
        for t in range(1, 7):
            s.push(float(t), {"a": t * 10, "b": None if t == 5 else 1})
        self.assertEqual(s.count, 4)
        self.assertEqual([v for _, v in s.values("a")], [30, 40, 50, 60])
        self.assertTrue(math.isnan(s.values("b")[2][1]))
        self.assertIsNone(s.last("missing"))
        self.assertEqual(s.stats("a", since=4.5), (50, 60, 55))
        self.assertEqual(list(s.index_range(4.5)), [2, 3])

    def test_late_series_and_clock(self):
        s = Store(capacity=8)
        s.push(1.0, {"a": 1})
        s.push(2.0, {"a": 2, "b": 5})
        self.assertTrue(math.isnan(s.values("b")[0][1]))  # history before it existed
        s.push(2.0, {"a": 99})  # duplicate tick dropped
        self.assertEqual(s.last("a"), 2)
        s.push(3.0, {"b": 6})  # a missing this tick -> NaN, not a stale repeat
        self.assertIsNone(s.last("a"))

    def test_memory_is_preallocated(self):
        s = Store(capacity=300)
        s.push(1.0, {f"k{i}": i for i in range(100)})
        self.assertEqual(s.nbytes(), 300 * 8 + 100 * 300 * 4)


class SamplerOnFakeTreeTests(unittest.TestCase):
    def test_rates_from_fake_world(self):
        from asusius.telemetry.fake import FakeWorld
        from asusius.telemetry.procs import ProcessWalker
        with tempfile.TemporaryDirectory() as d:
            root = build_fake_tree(Path(d) / "root")
            w = FakeWorld(root)
            w.advance(100.0)
            s = Sampler(str(root), fake=True)
            for t in (101.0, 102.0, 103.0):
                w.advance(t)
                s.sample(t)
            st = s.store
            self.assertEqual(s.info["errors"], {})
            self.assertTrue(0 <= st.last("cpu.total") <= 100)
            self.assertEqual(s.cpu.static["count"], 24)
            self.assertTrue(s.cpu.static["hybrid"])
            self.assertEqual(s.cpu.static["p_cores"], 8)
            self.assertGreater(st.last("disk.nvme0n1.read"), 0)
            self.assertGreater(st.last("net.wlp0s20f3.rx"), 0)
            self.assertNotIn("net.lo.rx", st.series)
            self.assertIn("docker0", s.info["net"]["ifaces"])
            self.assertEqual(st.last("net.rx"), st.last("net.wlp0s20f3.rx"))  # no virtual
            self.assertGreater(st.last("igpu.util"), 0)
            self.assertEqual(s.info["dgpu"]["state"], "awake")
            self.assertEqual(set(dict(s.info["sensors"]["fans"])), {"cpu", "gpu"})
            self.assertIn("temp.core.0", st.series)
            walker = ProcessWalker(str(root))
            walker.walk(103.0)
            w.advance(104.0)
            procs = {p.pid: p for p in walker.walk(104.0)}
            self.assertEqual(procs[3488].app, "steam")
            self.assertTrue(procs[85].kthread)
            self.assertGreater(procs[3488].cpu, 0)


class FormatTests(unittest.TestCase):
    def test_units(self):
        self.assertEqual(fmt.bytes_(1536), "1.5 KiB")
        self.assertEqual(fmt.bytes_(None), "–")
        self.assertEqual(fmt.rate(2_500_000), "2.5 MB/s")
        self.assertEqual(fmt.rate(512), "512 B/s")
        self.assertEqual(fmt.mhz(4200), "4.20 GHz")
        self.assertEqual(fmt.mhz(700), "700 MHz")
        self.assertEqual(fmt.duration(56940), "15 h 49 min")
        self.assertEqual(fmt.duration(90061), "1 d 1 h 1 min")
        self.assertEqual(fmt.num(float("nan")), "–")
        self.assertEqual(fmt.axis_rate(2e6), "2 MB/s")

    def test_rounding_boundaries_promote_cleanly(self):
        self.assertEqual(fmt.bytes_(1023.6), "1.0 KiB")
        self.assertEqual(fmt.bytes_(1024 * 1024 - 1), "1.0 MiB")
        self.assertEqual(fmt.bytes_((1 << 30) - 1), "1.0 GiB")
        self.assertEqual(fmt.rate(999.6), "1.0 kB/s")
        self.assertEqual(fmt.rate(999_990), "1.0 MB/s")
        self.assertEqual(fmt.bits(124_999), "1.0 Mbit/s")
        self.assertEqual(fmt.mhz(999.6), "1.00 GHz")
        self.assertEqual(fmt.count(9999.6), "10 k")
        self.assertEqual(fmt.count(999_600), "1.0 M")
        self.assertEqual(fmt.hours(0), "0 min")
        self.assertEqual(fmt.hours(0.001), "0 min")
        self.assertEqual(fmt.hours(0.5), "30 min")
        self.assertEqual(fmt.hours(1.4), "1 h 24 min")
        self.assertEqual(fmt.hours(-1), "–")

    def test_sticky_bytes_hysteresis_prevents_boundary_churn(self):
        mib = 1 << 20
        sticky = fmt.sticky_bytes()
        self.assertEqual(sticky(1008 * mib), "1008.0 MiB")
        self.assertEqual(sticky(1029 * mib), "1.0 GiB")
        # Oscillating just below 1 GiB stays in GiB instead of churning back to MiB.
        for sample in (1008 * mib, 1034 * mib, 1024 * mib, 1015.8 * mib, 1044 * mib):
            self.assertEqual(sticky(sample), "1.0 GiB")
        # Brief NaN gap preserves unit state.
        self.assertEqual(sticky(float("nan")), "–")
        self.assertEqual(sticky(1015 * mib), "1.0 GiB")
        # Dropping well below 1 GiB / 1.25 demotes cleanly back to MiB, and 0 -> 0 B.
        self.assertEqual(sticky(800 * mib), "800.0 MiB")
        self.assertEqual(sticky(0), "0 B")


class SensorsFanKeyTests(unittest.TestCase):
    def _sample_fans(self, specs):
        with tempfile.TemporaryDirectory() as d:
            hw = Path(d) / "sys/class/hwmon/hwmon0"
            hw.mkdir(parents=True)
            (hw / "name").write_text("asus-ec-sensors\n")
            for idx, (label, rpm) in enumerate(specs, 1):
                (hw / f"fan{idx}_label").write_text(f"{label}\n")
                (hw / f"fan{idx}_input").write_text(f"{rpm}\n")
            vals, info = {}, {}
            Sensors(d).sample(1.0, vals, info)
            return vals, info["sensors"]["fans"]

    def test_distinct_keys_for_cpu_opt_and_gpu_fans(self):
        vals, fans = self._sample_fans([
            ("CPU Fan", 2100),
            ("CPU Opt", 1500),
            ("GPU Fan", 2400),
            ("GPU 2", 2500),
        ])
        self.assertEqual(vals["fan.cpu"], 2100)
        self.assertEqual(vals["fan.cpu_opt"], 1500)
        self.assertEqual(vals["fan.gpu"], 2400)
        self.assertEqual(vals["fan.gpu_2"], 2500)
        self.assertEqual([k for k, _ in fans], ["cpu", "cpu_opt", "gpu", "gpu_2"])

    def test_primary_cpu_fan_wins_cpu_key_regardless_of_order(self):
        vals, fans = self._sample_fans([("CPU Opt", 1500), ("CPU Fan", 2100)])
        self.assertEqual(vals["fan.cpu"], 2100)
        self.assertEqual(vals["fan.cpu_opt"], 1500)
        self.assertEqual(fans, [("cpu_opt", "CPU Opt"), ("cpu", "CPU Fan")])

    def test_identical_fan_labels_get_numbered_suffix(self):
        vals, fans = self._sample_fans([("CPU Fan", 2100), ("CPU Fan", 1800)])
        self.assertEqual(vals["fan.cpu"], 2100)
        self.assertEqual(vals["fan.cpu_2"], 1800)
        self.assertEqual([k for k, _ in fans], ["cpu", "cpu_2"])


class SafetyAndPowerEdgeTests(unittest.TestCase):
    def test_amd_dgpu_allowlist_and_usbc_pd_power_supply(self):
        from asusius.automation.sources import read_power
        from asusius.telemetry.gpu_amd import AmdDiscreteGpu, find_amd_cards
        from asusius.telemetry.power import Power

        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            dev = root / "sys/class/drm/card1/device"
            (dev / "power").mkdir(parents=True)
            (dev / "hwmon/hwmon0").mkdir(parents=True)
            (dev / "driver_name").write_text("amdgpu\n")
            (dev / "address").write_text("0000:03:00.0\n")
            (dev / "boot_vga").write_text("0\n")
            (dev / "mem_info_vram_total").write_text("8589934592\n")
            (dev / "gpu_busy_percent").write_text("50\n")
            (dev / "power/runtime_status").write_text("error\n")
            cards = find_amd_cards(str(root))
            self.assertIsNone(cards[0]["vram_total"])
            gpu = AmdDiscreteGpu(str(root), card_info=cards[0])
            vals, info = {}, {}
            gpu.sample(1.0, vals, info)
            self.assertEqual(info["dgpu"]["state"], "lost")
            self.assertNotIn("dgpu.util", vals)

            (dev / "power/runtime_status").write_text("suspended\n")
            vals2, info2 = {}, {}
            gpu.sample(2.0, vals2, info2)
            self.assertEqual(info2["dgpu"]["state"], "sleeping")

            ac = root / "sys/class/power_supply/ucsi-source-psy-000"
            ac.mkdir(parents=True)
            (ac / "type").write_text("USB_PD\n")
            (ac / "scope").write_text("System\n")
            (ac / "online").write_text("1\n")
            self.assertEqual(read_power(root), (True, None))
            p = Power(str(root))
            pv, pi = {}, {}
            p.sample(1.0, pv, pi)
            self.assertTrue(pi["battery"]["ac_online"])


if __name__ == "__main__":
    unittest.main()
