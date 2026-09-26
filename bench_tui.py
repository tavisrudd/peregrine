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

from bench import fixture, source_heavy_fixture


FOOTER = b"\x1b[48;2;24;26;30m"
FOOTER_LEAD = FOOTER + b"\x1b[38;2;100;143;108m"


def child_terminal(slave: int) -> None:
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)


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
        inspected = 0
        while True:
            if ready:
                status = None
                while (start_of_footer := output.find(FOOTER_LEAD, inspected)) >= 0:
                    end_of_footer = output.find(b"\x1b[0m", start_of_footer + len(FOOTER_LEAD))
                    if end_of_footer < 0:
                        break
                    status = output[start_of_footer:end_of_footer]
                    inspected = end_of_footer + len(b"\x1b[0m")
                    if b"Loading" not in status and expected in output:
                        break
                if status is not None and b"Loading" not in status and expected in output:
                    break
            elif FOOTER in output:
                break
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"no {'ready' if ready else 'first'} frame from {binary}")
            if not select.select([master], [], [], remaining)[0]:
                raise TimeoutError(f"no {'ready' if ready else 'first'} frame from {binary}")
            try:
                output.extend(os.read(master, 1 << 20))
            except OSError as error:
                raise RuntimeError(
                    f"viewer exited before first frame: exit={process.poll()}, "
                    f"bytes={len(output)}, alt_screen={b'[?1049h' in output}, "
                    f"footer_colors={output.count(b'[48;2;24;26;30m')}, tail={output[-300:]!r}"
                ) from error
        elapsed = (time.perf_counter_ns() - start) / 1_000_000
        if expected not in output:
            raise RuntimeError(f"frame from {binary} did not contain {expected!r}")
        return elapsed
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
    parser.add_argument("--candidate", type=Path, default=Path("target/release/org-view"))
    parser.add_argument("--control", type=Path)
    parser.add_argument("--headings", type=int, default=1000)
    parser.add_argument("--source-heavy", action="store_true", help="use 80 source blocks and wrapping tables")
    parser.add_argument("--rounds", type=int, default=7)
    parser.add_argument("--ready", action="store_true", help="measure the completed background view")
    args = parser.parse_args()
    if args.headings < 10 or args.rounds < 1:
        parser.error("--headings must be at least 10 and --rounds positive")
    document = Path("target/bench/generated-mixed.org")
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
