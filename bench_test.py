#!/usr/bin/env python3
"""Checks that the benchmark scripts still detect frames from the real viewer.

Run with `python3 -m unittest bench_test` after `cargo build --release` (or
set OV_BENCH_BINARY). The tests drive the viewer in a pseudo terminal on
generated fixtures; they read no personal files.
"""

from __future__ import annotations

import os
from pathlib import Path
import tempfile
import unittest

from bench import fixture, parse_perf_stat, source_heavy_fixture
from bench_scroll import Viewer
from bench_tui import FRAME_END, frame_time

ROOT = Path(__file__).resolve().parent


def viewer_binary() -> Path | None:
    configured = os.environ.get("OV_BENCH_BINARY")
    candidates = [Path(configured)] if configured else [ROOT / "target/release/org-view", ROOT / "target/debug/org-view"]
    return next((path for path in candidates if path.is_file()), None)


BINARY = viewer_binary()


class PerfStatParsing(unittest.TestCase):
    EVENTS = "instructions,cycles,cache-misses"

    def test_plain_counts(self):
        stderr = "145077,,instructions:u,637633,45.00,,\n1250717,,cycles:u,1386837,100.00,,\n8968,,cache-misses:u,749204,54.00,,\n"
        self.assertEqual(
            parse_perf_stat(stderr, self.EVENTS),
            {"instructions": 145077, "cycles": 1250717, "cache-misses": 8968},
        )

    def test_hybrid_core_types_are_summed(self):
        stderr = (
            "100,,cpu_core/instructions/u,5,100.00,,\n"
            "40,,cpu_atom/instructions/u,5,100.00,,\n"
            "70,,cpu_core/cycles/,5,100.00,,\n"
            "30,,cpu_atom/cycles/,5,100.00,,\n"
            "9,,cpu_core/cache-misses/,5,100.00,,\n"
        )
        self.assertEqual(
            parse_perf_stat(stderr, self.EVENTS),
            {"instructions": 140, "cycles": 100, "cache-misses": 9},
        )

    def test_unsupported_counter_is_none(self):
        stderr = (
            "145077,,instructions:u,637633,45.00,,\n"
            "1250717,,cycles:u,1386837,100.00,,\n"
            "<not supported>,,cache-misses:u,0,100.00,,\n"
        )
        self.assertIsNone(parse_perf_stat(stderr, self.EVENTS)["cache-misses"])

    def test_missing_event_fails(self):
        with self.assertRaises(SystemExit):
            parse_perf_stat("145077,,instructions:u,1,100.00,,\n", self.EVENTS)


@unittest.skipIf(BINARY is None, "build org-view first or set OV_BENCH_BINARY")
class FrameDetection(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name)

    def test_first_and_ready_frames(self):
        document = self.path / "mixed.org"
        fixture(document, 40, mixed=True)
        first = frame_time(BINARY, document, None, b"Item 0")
        ready = frame_time(BINARY, document, "id:org:bench-36", b"Item 36", ready=True)
        self.assertGreater(first, 0)
        self.assertGreater(ready, 0)

    def test_key_returns_one_complete_frame(self):
        document = self.path / "source.org"
        source_heavy_fixture(document, blocks=4)
        viewer = Viewer(BINARY, document)
        try:
            _, size, frame = viewer.key(b"\x1b[B")
            self.assertTrue(frame.endswith(FRAME_END))
            self.assertEqual(frame.count(FRAME_END), 1)
            self.assertEqual(size, len(frame))
        finally:
            viewer.close()

    def test_fold_setup_reaches_compact_outline(self):
        document = self.path / "source.org"
        source_heavy_fixture(document, blocks=40)
        viewer = Viewer(BINARY, document)
        try:
            viewer.fold_all(headings=40)
        finally:
            viewer.close()


if __name__ == "__main__":
    unittest.main()
