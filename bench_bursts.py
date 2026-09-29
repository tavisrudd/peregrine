#!/usr/bin/env python3
"""Measure wheel bursts and SIGWINCH resize bursts in the real Org TUI."""

from __future__ import annotations

import argparse
import fcntl
import json
import os
from pathlib import Path
import select
import signal
import statistics
import struct
import subprocess
import termios
import threading
import time

from bench import ROOT, source_heavy_fixture
from bench_scroll import Viewer
from bench_tui import FRAME_END


def collect(viewer: Viewer, quiet_ms: int = 100):
    output = bytearray(viewer.pending)
    viewer.pending.clear()
    deadline = time.monotonic() + quiet_ms / 1000
    last_byte = None
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0 or not select.select([viewer.master], [], [], remaining)[0]:
            break
        output.extend(os.read(viewer.master, 1 << 20))
        last_byte = time.perf_counter_ns()
        deadline = time.monotonic() + quiet_ms / 1000
    return bytes(output), last_byte


def resize(viewer: Viewer, rows: int, cols: int):
    fcntl.ioctl(viewer.master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))


def profile(viewer: Viewer, mode: str | None, artifact: Path):
    if not mode:
        return None
    command = ["perf", mode, "-p", str(viewer.process.pid), "-o", str(artifact)]
    if mode == "stat":
        command[2:2] = ["-x", ",", "-e", "instructions,cycles,branches,branch-misses,page-faults,minor-faults"]
    else:
        command[2:2] = ["-q", "-F", "997", "--call-graph", "dwarf"]
    process = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    time.sleep(0.1)
    if process.poll() is not None:
        raise RuntimeError(process.stderr.read().decode())
    return process


def stop_profile(process):
    if process:
        process.send_signal(signal.SIGINT)
        process.communicate(timeout=5)


def run(binary: Path, document: Path, cycles: int, perf: str | None, artifact: Path):
    viewer = Viewer(binary, document)
    try:
        viewer.drain()
        first_start = time.perf_counter_ns()
        resize(viewer, 43, 121)
        first_frame, _ = viewer.frame(timeout=10)
        first_resize_ms = (time.perf_counter_ns() - first_start) / 1_000_000
        if b"\x1b[?2026h" not in first_frame:
            raise RuntimeError("first resize did not paint a synchronized frame")
        profiler = profile(viewer, perf, artifact)
        try:
            resize_results = []
            for cycle in range(cycles):
                viewer.drain()
                start = time.perf_counter_ns()
                for index in range(20):
                    resize(viewer, 42 + index % 4, 118 + (index + cycle) % 5)
                    time.sleep(0.002)
                last_input = time.perf_counter_ns()
                output, last_byte = collect(viewer)
                resize_results.append({
                    "frames": output.count(FRAME_END),
                    "full_clears": output.count(b"\x1b[2J"),
                    "bytes": len(output),
                    "burst_to_last_frame_ms": round((last_byte - start) / 1_000_000, 3) if last_byte else None,
                    "last_input_to_frame_ms": round((last_byte - last_input) / 1_000_000, 3) if last_byte else None,
                })
                time.sleep(0.08)
            # After a quiet period, the first wheel event should paint at once.
            viewer.drain()
            first_start = time.perf_counter_ns()
            os.write(viewer.master, b"\x1b[<65;2;8M")
            viewer.frame(timeout=5)
            first_wheel_ms = (time.perf_counter_ns() - first_start) / 1_000_000
            viewer.drain()
            os.write(viewer.master, b"\x1b[<65;2;8M" * 50)
            wheel_output, _ = collect(viewer)
            wheel = {
                "events": 50,
                "frames": wheel_output.count(FRAME_END),
                "full_clears": wheel_output.count(b"\x1b[2J"),
                "bytes": len(wheel_output),
            }
            time.sleep(0.08)
            viewer.drain()
            paced_start = time.perf_counter_ns()
            def send_paced_wheel():
                for _ in range(100):
                    os.write(viewer.master, b"\x1b[<65;2;8M")
                    time.sleep(0.002)
            sender = threading.Thread(target=send_paced_wheel)
            sender.start()
            paced_output, paced_last = collect(viewer)
            sender.join()
            paced_wheel = {
                "events": 100,
                "frames": paced_output.count(FRAME_END),
                "duration_ms": round((paced_last - paced_start) / 1_000_000, 3),
                "full_clears": paced_output.count(b"\x1b[2J"),
            }
            time.sleep(0.08)
            viewer.drain()
            cooldown_start = time.perf_counter_ns()
            os.write(viewer.master, b"\x1b[<64;2;8M")
            viewer.frame(timeout=5)
            post_cooldown_wheel_ms = (time.perf_counter_ns() - cooldown_start) / 1_000_000
            time.sleep(0.08)
            viewer.drain()
            cooldown_start = time.perf_counter_ns()
            resize(viewer, 44, 120)
            viewer.frame(timeout=10)
            post_cooldown_resize_ms = (time.perf_counter_ns() - cooldown_start) / 1_000_000
        finally:
            stop_profile(profiler)
        return {
            "first_resize_ms": round(first_resize_ms, 3),
            "resizes_per_burst": 20,
            "resize_bursts": resize_results,
            "first_wheel_ms": round(first_wheel_ms, 3),
            "post_cooldown_wheel_ms": round(post_cooldown_wheel_ms, 3),
            "post_cooldown_resize_ms": round(post_cooldown_resize_ms, 3),
            "wheel_burst": wheel,
            "paced_wheel": paced_wheel,
        }
    finally:
        viewer.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/org-view")
    parser.add_argument("--document", type=Path, default=ROOT / "target/bench/source-heavy.org")
    parser.add_argument("--cycles", type=int, default=5)
    parser.add_argument("--warmup", type=int, default=1, help="discarded runs before measuring")
    parser.add_argument("--perf", choices=("stat", "record"))
    parser.add_argument("--artifact", type=Path, default=ROOT / "target/bench/resize-perf.data")
    args = parser.parse_args()
    source_heavy_fixture(args.document)
    for _ in range(args.warmup):
        run(args.binary, args.document, 1, None, args.artifact)
    result = run(args.binary, args.document, args.cycles, args.perf, args.artifact)
    result["median_resize_frames"] = statistics.median(x["frames"] for x in result["resize_bursts"])
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
