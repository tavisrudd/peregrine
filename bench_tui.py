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

from bench import fixture


FOOTER = b"\x1b[48;2;24;26;30m"


def child_terminal(slave: int) -> None:
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)


def first_frame(binary: Path, document: Path, jump: str | None, expected: bytes) -> float:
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
        while FOOTER not in output:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"no first frame from {binary}")
            if not select.select([master], [], [], remaining)[0]:
                raise TimeoutError(f"no first frame from {binary}")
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
            raise RuntimeError(f"first frame from {binary} did not contain {expected!r}")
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
    parser.add_argument("--rounds", type=int, default=7)
    args = parser.parse_args()
    if args.headings < 10 or args.rounds < 1:
        parser.error("--headings must be at least 10 and --rounds positive")
    document = Path("target/bench/generated-mixed.org")
    fixture(document, args.headings, mixed=True)
    target_index = args.headings * 9 // 10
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
                samples[name].append(first_frame(binaries[name], document, jump, expected))
        results[case] = {
            name: {
                "median_ms": round(statistics.median(times), 3),
                "min_ms": round(min(times), 3),
                "max_ms": round(max(times), 3),
            }
            for name, times in samples.items()
        }
    print(json.dumps({"headings": args.headings, "rounds": args.rounds, "cases": results}, indent=2))


if __name__ == "__main__":
    main()
