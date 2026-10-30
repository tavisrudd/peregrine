#!/usr/bin/env python3
"""Reject cursor continuation spin and unread-input starvation on wrapped Python.

Run with --binary PATH. Each case uses a private PTY and configuration. Optional
--source PATH reproduces a real source file; the default creates a long-line
bench.py fixture. This is a liveness check, not a latency benchmark.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import tempfile
import time

from core_event_check import Viewer


class CountingViewer(Viewer):
    def __init__(self, *args, **kwargs):
        self.output_bytes = 0
        super().__init__(*args, **kwargs)

    def _terminal_data(self, data: bytes) -> None:
        self.output_bytes += len(data)

    def pump(self, seconds: float, frame_limit: int) -> None:
        before = self.frames
        deadline = time.monotonic() + seconds
        while self._read_frame(deadline):
            assert self.frames - before <= frame_limit, (
                f"width {self.width}: continuation spin: more than {frame_limit} "
                f"transactions within {seconds}s; bytes={self.output_bytes}")


def fixture(root: Path) -> Path:
    path = root / "bench.py"
    path.write_text("\n".join(
        f"def bench_{index:04d}(master: int, output: bytearray, deadline: float, "
        "settle_ms: float = 1000, description: str = '"
        + "wrapped Unicode λ and tab\\t boundary " * 9
        + "') -> None:\n"
        f"    # fairness source row {index:04d}\n"
        "    return None\n"
        for index in range(500)))
    return path


def check(binary: Path, source: Path | None, root: Path, width: int) -> dict:
    source = source or fixture(root)
    with CountingViewer(binary, [], width, root,
                        arguments=[str(source), "--fps", "auto"]) as viewer:
        viewer.wait_for(lambda _: viewer.frames > 0, "initial source frame")
        viewer.pump(0.4, 100)
        start_frames = viewer.frames
        start_bytes = viewer.output_bytes
        # Enough adjacent downs to cross many wrapped viewport boundaries,
        # rather than the alternating interior movements of the marker check.
        keys = 240
        for _ in range(6):
            viewer.send(b"\x1b[B" * (keys // 6))
            viewer.pump(0.08, keys * 4 + 100)
        viewer.pump(0.6, keys * 4 + 100)
        # A continuation must not hide newly arrived input behind its own
        # unkeyed deferred replay. The named command is an observable receipt.
        viewer.send(b"\x07")
        viewer.execute("core/set-frame-rate")
        viewer.wait_text("set-frame-rate:", timeout=3.0)
        # The frame-rate menu filters its policies by the typed rate.
        viewer.send(b"30\r")
        viewer.wait_text("Frame rate: 30 fps", timeout=3.0)
        movement_frames = viewer.frames - start_frames
        assert movement_frames <= keys * 4 + 100, (
            f"width {width}: {movement_frames} transactions for {keys} Down keys")
        # No input remains. Finite syntax publication and named notice fades
        # are allowed; a repeated empty presenter transaction is not.
        viewer.pump(0.4, 100)
        before_quiet = viewer.frames
        before_quiet_bytes = viewer.output_bytes
        viewer.pump(0.4, 20)
        result = {"width": width, "down_keys": keys,
                  "movement_transactions": movement_frames,
                  "output_bytes": viewer.output_bytes - start_bytes,
                  "quiet_transactions": viewer.frames - before_quiet,
                  "quiet_bytes": viewer.output_bytes - before_quiet_bytes}
        # Quit must also traverse the real decoder, not just an in-memory
        # controller route. Continue draining the PTY so exit cannot block on I/O.
        viewer.send(b"\x1b-")
        deadline = time.monotonic() + 3
        while viewer.process.poll() is None and time.monotonic() < deadline:
            viewer._read_frame(min(deadline, time.monotonic() + 0.1))
        assert viewer.process.poll() == 0, (f"width {width}: quit input was starved; "
                                         f"status={viewer.process.poll()} rows={viewer.rows()}")
        return result


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--source", type=Path)
    parser.add_argument("--width", type=int, choices=(100, 54), action="append")
    args = parser.parse_args()
    os.environ.pop("TMUX", None)
    os.environ.pop("TMUX_PANE", None)
    scratch = Path.home() / ".cache/peregrine/scratch"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="cursor-fairness-", dir=scratch) as name:
        for width in args.width or (100, 54):
            root = Path(name) / str(width)
            root.mkdir()
            result = check(args.binary.resolve(), args.source.resolve() if args.source else None,
                           root, width)
            print(json.dumps(result, sort_keys=True), flush=True)
    print("PASS wrapped source continuation and terminal input fairness")


if __name__ == "__main__":
    main()
