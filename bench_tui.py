#!/usr/bin/env python3
"""Measure time to the first Org TUI frame on a generated mixed document."""

from __future__ import annotations

import argparse
import fcntl
import json
import os
from pathlib import Path
import pty
import select
import signal
import statistics
import struct
import subprocess
import termios
import time

from bench import ROOT, fixture, source_heavy_fixture


# Every TUI frame is wrapped in synchronized output (DEC mode 2026) and ends
# with this reset, so it marks a complete frame independent of colours or text.
FRAME_END = b"\x1b[?2026l"
# A ready view is the last frame before the viewer stays quiet this long:
# background staging repaints as it goes and then stops.
SETTLE_MS = 150


def child_terminal(slave: int) -> None:
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)


def read_more(master: int, output: bytearray, deadline: float, what: str) -> None:
    """Append available viewer output, or raise once the deadline passes."""
    remaining = deadline - time.monotonic()
    if remaining <= 0 or not select.select([master], [], [], remaining)[0]:
        raise TimeoutError(f"no {what} within the deadline, bytes={len(output)}, tail={bytes(output[-200:])!r}")
    try:
        chunk = os.read(master, 1 << 20)
    except OSError as error:
        raise RuntimeError(f"viewer exited before {what}: bytes={len(output)}, tail={bytes(output[-300:])!r}") from error
    if not chunk:
        raise RuntimeError(f"viewer closed its terminal before {what}")
    output.extend(chunk)


def settle(master: int, output: bytearray, deadline: float, settle_ms: float = SETTLE_MS) -> int | None:
    """Read until the viewer is quiet for settle_ms after a complete frame.

    Returns the perf_counter_ns time at which the last complete frame arrived,
    or None when no frame ended while settling.
    """
    last_frame = None
    quiet_until = time.monotonic() + settle_ms / 1000
    while True:
        remaining = min(quiet_until, deadline) - time.monotonic()
        if remaining > 0 and select.select([master], [], [], remaining)[0]:
            before = len(output)
            try:
                chunk = os.read(master, 1 << 20)
            except OSError as error:
                raise RuntimeError("viewer exited while settling") from error
            output.extend(chunk)
            if FRAME_END in output[max(0, before - len(FRAME_END)):]:
                last_frame = time.perf_counter_ns()
            quiet_until = time.monotonic() + settle_ms / 1000
            continue
        if time.monotonic() >= deadline:
            raise TimeoutError("viewer never went quiet")
        if output.endswith(FRAME_END) or last_frame is None:
            return last_frame
        # Quiet in the middle of a frame: keep waiting for its end.
        quiet_until = time.monotonic() + settle_ms / 1000


def frame_time(binary: Path, document: Path, jump: str | None, expected: bytes, ready: bool = False) -> float:
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 44, 120, 0, 0))
    command = [str(binary.resolve()), "--tui", str(document)]
    if jump:
        command.extend(("--jump", jump))
    start = time.perf_counter_ns()
    process = subprocess.Popen(
        command,
        stdin=slave,
        stdout=slave,
        stderr=slave,
        env={**os.environ, "TERM": "xterm-256color"},
        preexec_fn=lambda: child_terminal(slave),
    )
    os.close(slave)
    output = bytearray()
    try:
        deadline = time.monotonic() + 30
        what = "ready frame" if ready else "first frame"
        while FRAME_END not in output or (ready and expected not in output):
            read_more(master, output, deadline, what)
        end = time.perf_counter_ns()
        if ready:
            end = settle(master, output, deadline) or end
        if expected not in output:
            raise RuntimeError(f"frame from {binary} did not contain {expected!r}")
        return (end - start) / 1_000_000
    finally:
        process.send_signal(signal.SIGTERM)
        try:
            process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        os.close(master)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", type=Path, default=ROOT / "target/release/org-view")
    parser.add_argument("--control", type=Path)
    parser.add_argument("--headings", type=int, default=1000)
    parser.add_argument("--source-heavy", action="store_true", help="use 80 source blocks and wrapping tables")
    parser.add_argument("--rounds", type=int, default=7)
    parser.add_argument("--warmup", type=int, default=1, help="discarded rounds before measuring")
    parser.add_argument("--ready", action="store_true", help="measure the completed background view")
    args = parser.parse_args()
    if args.headings < 10 or args.rounds < 1 or args.warmup < 0:
        parser.error("--headings must be at least 10, --rounds positive, --warmup not negative")
    document = ROOT / "target/bench/generated-mixed.org"
    headings = 80 if args.source_heavy else args.headings
    if args.source_heavy:
        source_heavy_fixture(document)
    else:
        fixture(document, headings, mixed=True)
    target_index = headings * 9 // 10
    cases = {
        "start": (None, b"Item 0"),
        "deep_id_jump": (f"id:org:bench-{target_index}", f"Item {target_index}".encode()),
    }
    binaries = {"candidate": args.candidate}
    if args.control:
        binaries["control"] = args.control
    results = {}
    for case, (jump, expected) in cases.items():
        samples = {name: [] for name in binaries}
        for _ in range(args.warmup):
            for name in binaries:
                frame_time(binaries[name], document, jump, expected, args.ready)
        for round_index in range(args.rounds):
            order = list(binaries)
            if round_index % 2:
                order.reverse()
            for name in order:
                samples[name].append(frame_time(binaries[name], document, jump, expected, args.ready))
        results[case] = {
            name: {
                "median_ms": round(statistics.median(times), 3),
                "min_ms": round(min(times), 3),
                "max_ms": round(max(times), 3),
            }
            for name, times in samples.items()
        }
    print(json.dumps({"headings": headings, "source_heavy": args.source_heavy, "ready": args.ready, "rounds": args.rounds, "cases": results}, indent=2))


if __name__ == "__main__":
    main()
