#!/usr/bin/env python3
"""Profile completed TUI frames while scrolling a source-heavy Org document.

Runs the real viewer in a PTY. Fold setup and background loading finish before
measurement. Each sample is one input event through a completed footer frame.
"""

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

from bench import source_heavy_fixture
from bench_tui import FOOTER_LEAD, child_terminal


KEYS = {
    "arrow": (b"\x1b[B", b"\x1b[A"),
    "page": (b"\x1b[6~", b"\x1b[5~"),
    "wheel": (b"\x1b[<65;2;8M", b"\x1b[<64;2;8M"),
}


class Viewer:
    def __init__(self, binary: Path, document: Path):
        self.master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 44, 120, 0, 0))
        self.process = subprocess.Popen(
            [str(binary.resolve()), "--tui", str(document)],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            env={**os.environ, "TERM": "xterm-256color"},
            preexec_fn=lambda: child_terminal(slave),
        )
        os.close(slave)
        self.pending = bytearray()
        self.frame(ready=True, timeout=30)

    def close(self):
        self.process.send_signal(signal.SIGTERM)
        try:
            self.process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        os.close(self.master)

    def frame(self, ready=False, timeout=15):
        deadline = time.monotonic() + timeout
        observed = 0
        while True:
            start = self.pending.find(FOOTER_LEAD)
            if start >= 0:
                end = self.pending.find(b"\x1b[0m", start + len(FOOTER_LEAD))
                if end >= 0:
                    end += len(b"\x1b[0m")
                    if b"\x1b[?2026h" in self.pending[:start]:
                        release = self.pending.find(b"\x1b[?2026l", end)
                        if release < 0:
                            end = -1
                        else:
                            end = release + len(b"\x1b[?2026l")
                if end > 0:
                    frame = bytes(self.pending[:end])
                    del self.pending[:end]
                    if not ready or (b"Loading" not in frame[start:end] and b"Updating" not in frame[start:end]):
                        return frame, observed + len(frame)
                    observed += len(frame)
                    continue
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not select.select([self.master], [], [], remaining)[0]:
                raise TimeoutError(f"viewer frame timeout, pid={self.process.pid}, bytes={len(self.pending)}")
            try:
                self.pending.extend(os.read(self.master, 1 << 20))
            except OSError as error:
                raise RuntimeError(f"viewer exited: {self.process.poll()}") from error

    def key(self, key: bytes, ready=False):
        # A prior background redraw may have arrived since the last event.
        self.drain()
        start = time.perf_counter_ns()
        os.write(self.master, key)
        frame, size = self.frame(ready=ready)
        return (time.perf_counter_ns() - start) / 1_000_000, size, frame

    def drain(self):
        while select.select([self.master], [], [], 0)[0]:
            self.pending.extend(os.read(self.master, 1 << 20))
        self.pending.clear()

    def fold_all(self, headings=80):
        # The initial cursor is already on Item 0. Tab selects the next one.
        for index in range(headings):
            if index:
                self.key(b"\t", ready=True)
            _, _, frame = self.key(b"\x1b[D", ready=True)
            if b"Updating" in frame or b"Loading" in frame:
                raise RuntimeError(f"fold {index} did not settle")
        _, _, frame = self.key(b"g", ready=True)
        if b"Item 30" not in frame or b"source block 0" in frame:
            raise RuntimeError("fold setup did not produce the expected compact outline")


def summary(values):
    sorted_values = sorted(values)
    return {
        "median": round(statistics.median(values), 3),
        "p95": round(sorted_values[int((len(values) - 1) * 0.95)], 3),
        "p99": round(sorted_values[int((len(values) - 1) * 0.99)], 3),
        "max": round(max(values), 3),
    }


def measure(viewer: Viewer, method: str, events: int, folded: bool, interval_ms: float, perf: str | None, artifact: Path):
    down, up = KEYS[method]
    viewer.key(b"g", ready=True)
    profiler = None
    if perf:
        command = ["perf", perf, "-p", str(viewer.process.pid), "-o", str(artifact)]
        if perf == "stat":
            command[2:2] = ["-x", ",", "-e", "instructions,cycles,branches,branch-misses,cache-misses"]
        else:
            command[2:2] = ["-q", "-F", "997", "--call-graph", "dwarf"]
        profiler = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        time.sleep(0.1)
        if profiler.poll() is not None:
            raise RuntimeError(f"perf attach failed: {profiler.stderr.read().decode()}")
    latencies, sizes = [], []
    try:
        span = min(events, 2 if method == "page" else 13) if folded and method != "arrow" else events
        for _ in range((events + span - 1) // span):
            for key in (down, up):
                for _ in range(span):
                    ms, size, _ = viewer.key(key)
                    latencies.append(ms)
                    sizes.append(size)
                    if interval_ms:
                        time.sleep(interval_ms / 1000)
    finally:
        if profiler:
            profiler.send_signal(signal.SIGINT)
            profiler.communicate(timeout=5)
    return {"frames": len(latencies), "latency_ms": summary(latencies), "bytes_per_frame": summary(sizes)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/org-view"))
    parser.add_argument("--document", type=Path, default=Path("target/bench/source-heavy.org"))
    parser.add_argument("--events", type=int, default=60, help="events per direction")
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--interval-ms", type=float, default=0, help="pause between events outside measured latency")
    parser.add_argument("--perf", choices=("stat", "record"))
    parser.add_argument("--state", choices=("unfolded", "folded", "both"), default="both")
    parser.add_argument("--method", choices=(*KEYS, "all"), default="all")
    args = parser.parse_args()
    if args.events < 1 or args.rounds < 1:
        parser.error("--events and --rounds must be positive")
    source_heavy_fixture(args.document)
    results = {}
    for state in (("unfolded", "folded") if args.state == "both" else (args.state,)):
        for method in (KEYS if args.method == "all" else (args.method,)):
            rounds = []
            for round_index in range(args.rounds):
                viewer = Viewer(args.binary, args.document)
                try:
                    if state == "folded":
                        viewer.fold_all()
                    artifact = Path(f"target/bench/scroll-{state}-{method}-{round_index}.{args.perf or 'none'}")
                    rounds.append(measure(viewer, method, args.events, state == "folded", args.interval_ms, args.perf, artifact))
                finally:
                    viewer.close()
            results[f"{state}_{method}"] = rounds
            print(json.dumps({f"{state}_{method}": rounds}), flush=True)
    print(json.dumps({"events_per_direction": args.events, "rounds": args.rounds, "interval_ms": args.interval_ms, "results": results}, indent=2))


if __name__ == "__main__":
    main()
