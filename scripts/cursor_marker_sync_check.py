#!/usr/bin/env python3
"""Check cursor/marker agreement at every delivered byte, with and without DEC2026.

The ordinary Viewer observes completed synchronized transactions. A second pyte
screen ignores DEC2026 and consumes every byte prefix, modeling terminals and
transports that display fragmented writes. Intermediate row damage is permitted
only while the content cursor is hidden. Optional evidence retains actual bytes,
per-transaction state and the input timeline outside the checkout.
"""
from __future__ import annotations

import argparse
import json
import os
import re
from pathlib import Path
import tempfile
import time

import pyte

from core_event_check import FRAME_END, Viewer

MARKER_BACKGROUND = "262626"


def marker_rows(screen: pyte.Screen) -> list[int]:
    return [row for row in range(screen.lines - 2)
            if screen.buffer[row][0].bg == MARKER_BACKGROUND]


def cursor_state(screen: pyte.Screen) -> tuple[int, int, bool]:
    return screen.cursor.x, screen.cursor.y, screen.cursor.hidden


def consistent(screen: pyte.Screen) -> bool:
    if screen.cursor.hidden:
        return True
    rows = marker_rows(screen)
    return rows == [screen.cursor.y] and all(
        screen.buffer[rows[0]][column].bg != MARKER_BACKGROUND
        for column in range(1, screen.columns))


class MarkerViewer(Viewer):
    """Retain every transaction while reusing the core event-loop PTY fixture."""

    def __init__(self, binary: Path, path: Path, width: int, root: Path,
                 fps: str | None = None):
        self.fragmented = pyte.Screen(width, 30)
        self.fragment_stream = pyte.ByteStream(self.fragmented)
        self.raw = bytearray()
        self.encoded_offset = 0
        self.records: list[dict] = []
        self.events: list[dict] = []
        self.phase = "startup"
        self.check_delivery = False
        self.event_id: int | None = None
        self.clock = time.perf_counter()
        faces = root / "faces.toml"
        faces.write_text("[faces]\nhl-line = { bg = '#262626' }\n")
        arguments = [path, "--fps", fps] if fps else [path]
        super().__init__(binary, arguments, width, root, extra_env={"PERE_FACES": str(faces)})

    def _terminal_data(self, data: bytes) -> None:
        self.raw.extend(data)

    def snapshot(self) -> tuple:
        return tuple(tuple(self.screen.buffer[row][column]
                           for column in range(self.width))
                     for row in range(self.height))

    def _read_frame(self, deadline: float) -> bool:
        before = self.snapshot()
        old_cursor = cursor_state(self.screen)
        old_markers = marker_rows(self.screen)
        old_echo_line = self.screen.display[-1]
        old_echo = old_echo_line.strip()
        if not super()._read_frame(deadline):
            return False
        end = self.raw.find(FRAME_END, self.encoded_offset)
        assert end >= 0, "completed observer frame has no encoded transaction"
        end += len(FRAME_END)
        encoded = bytes(self.raw[self.encoded_offset:end])
        first_bad = None
        bad_prefixes = 0
        for offset, byte in enumerate(encoded, 1):
            self.fragment_stream.feed(bytes((byte,)))
            if self.check_delivery and not consistent(self.fragmented):
                bad_prefixes += 1
                if first_bad is None:
                    first_bad = {
                        "byte": self.encoded_offset + offset,
                        "cursor": cursor_state(self.fragmented),
                        "marker_rows": marker_rows(self.fragmented),
                    }
        changed = [(row, column)
                   for row in range(self.height) for column in range(self.width)
                   if before[row][column] != self.screen.buffer[row][column]]
        rows = sorted({row for row, _ in changed})
        cursor = cursor_state(self.screen)
        markers = marker_rows(self.screen)
        now_ms = (time.perf_counter() - self.clock) * 1000
        since_input_ms = (now_ms - self.events[self.event_id]["time_ms"]
                          if self.event_id is not None else None)
        echo = self.screen.display[-1].strip()
        counter = re.fullmatch(r" *([0-9]+/[0-9]+) *", old_echo_line)
        counter_columns = (set(range(counter.start(1), counter.end(1)))
                           if counter is not None else set())
        clearing_counter = echo == "" and bool(old_echo)
        notice_only = (
            rows == [self.height - 1] and cursor == old_cursor and markers == old_markers
            and since_input_ms is not None and 0 <= since_input_ms <= 1650
            and counter is not None and (old_echo == echo or clearing_counter)
            and all(column in counter_columns
                    and before[row][column].bg == self.screen.buffer[row][column].bg
                    and (before[row][column].data == self.screen.buffer[row][column].data
                         or (clearing_counter and self.screen.buffer[row][column].data == " "))
                    for row, column in changed)
        )
        if not changed:
            cause = "cursor-only" if cursor != old_cursor else "empty"
        elif notice_only:
            # The fixture has no search, link pulse or other animated content.
            # Wrapped-row movement can retain an earlier physical-line notice,
            # whose fade begins less than a second after the latest key.
            # Only PositionNotice may alter the echo row after movement. This
            # exception cannot excuse body/header/modeline or point changes.
            cause = "position-notice-animation"
        else:
            cause = "movement"
        self.records.append({
            "frame": self.frames, "phase": self.phase, "event": self.event_id,
            "time_ms": now_ms, "since_input_ms": since_input_ms,
            "cause": cause, "changed_cells": len(changed), "changed_rows": rows,
            "cursor": cursor, "marker_rows": markers,
            "completed_consistent": (not self.check_delivery
                                     or (not self.screen.cursor.hidden and consistent(self.screen))),
            "bad_visible_prefixes": bad_prefixes, "first_bad_prefix": first_bad,
            "raw_start": self.encoded_offset, "raw_end": end,
        })
        self.encoded_offset = end
        return True

    def pump(self, seconds: float) -> None:
        deadline = time.monotonic() + seconds
        while self._read_frame(deadline):
            pass

    def input(self, data: bytes, name: str, keys: int = 1) -> None:
        self.event_id = len(self.events)
        self.events.append({"id": self.event_id, "name": name, "keys": keys,
                            "time_ms": (time.perf_counter() - self.clock) * 1000,
                            "encoded": data.hex()})
        self.send(data)

    def evidence(self, root: Path) -> dict:
        (root / "terminal.bin").write_bytes(self.raw)
        packet = {"events": self.events, "transactions": self.records}
        (root / "frames.json").write_text(json.dumps(packet, indent=2) + "\n")
        checked = [frame for frame in self.records if frame["phase"] not in ("startup", "prime")]
        result = {
            "transactions": len(checked),
            "movement": sum(frame["cause"] == "movement" for frame in checked),
            "animations": sum(frame["cause"] == "position-notice-animation" for frame in checked),
            "empty": sum(frame["cause"] == "empty" for frame in checked),
            "bad_completed": sum(not frame["completed_consistent"] for frame in checked),
            "bad_delivery_frames": sum(frame["bad_visible_prefixes"] != 0 for frame in checked),
        }
        for event in self.events:
            if event["name"] not in ("down", "up", "edge down", "edge up", "alternating burst"):
                continue
            frames = [frame for frame in checked if frame["event"] == event["id"]]
            movements = sum(frame["cause"] in ("movement", "cursor-only") for frame in frames)
            minimum = 0 if event["keys"] > 1 else 1
            assert minimum <= movements <= event["keys"], frames
        return result


def fixture(root: Path, suffix: str, long_lines: bool = False) -> Path:
    prefix = {"org": "*", "md": "#", "rs": "//"}[suffix]
    path = root / f"marker.{suffix}"
    tail = " continuation text" * 12 if long_lines else " plain text"
    path.write_text("\n".join(f"{prefix} Row{row:02d}{tail}" for row in range(120)) + "\n")
    return path


def check(binary: Path, root: Path, suffix: str, width: int, frame_rate: int | None,
          fps: str | None = None, long_lines: bool = False,
          truncate: bool = False) -> dict:
    path = fixture(root, suffix, long_lines)
    with MarkerViewer(binary, path, width, root, fps) as viewer:
        viewer.wait_text("Row00")
        if truncate:
            viewer.execute("core/toggle-line-wrap")
            viewer.pump(0.3)
        if frame_rate is not None:
            # The frame-rate menu filters its policies by the typed rate.
            viewer.execute("core/set-frame-rate")
            viewer.wait_text("set-frame-rate:")
            viewer.send(f"{frame_rate}\r".encode())
            viewer.wait_text(f"Frame rate: {frame_rate} fps")
        viewer.pump(2.2)

        # Establish a real, visible content point before testing fragmented
        # delivery. This startup operation is recorded, without assuming that
        # an initial unselected buffer already has an active marker.
        viewer.phase = "prime"
        viewer.input(b"\x1b[B", "prime down")
        viewer.wait_for(lambda _: not viewer.screen.cursor.hidden
                        and marker_rows(viewer.screen) == [viewer.screen.cursor.y],
                        "primed visible content point")
        viewer.pump(0.08)
        viewer.check_delivery = True
        viewer.phase = "isolated"
        for down in (False, True, False, True):
            viewer.input(b"\x1b[B" if down else b"\x1b[A", "down" if down else "up")
            viewer.pump(max(0.2, 2 / frame_rate + 0.05) if frame_rate else 0.2)
        viewer.phase = "burst"
        viewer.input(b"\x1b[A\x1b[B" * 20, "alternating burst", keys=40)
        viewer.pump(0.3)
        # Cross the viewport edge: the previous short fixture and alternating
        # keys never exercised scroll-then-replay cursor continuations.
        viewer.phase = "prime"
        viewer.check_delivery = False
        viewer.input(b"\x1b[B" * (viewer.height + 4), "prime viewport edge",
                     keys=viewer.height + 4)
        viewer.pump(0.5)
        viewer.check_delivery = True
        viewer.phase = "viewport-edge"
        for down in (True, True, False, False):
            viewer.input(b"\x1b[B" if down else b"\x1b[A",
                         "edge down" if down else "edge up")
            viewer.pump(max(0.2, 2 / frame_rate + 0.05) if frame_rate else 0.2)
        viewer.phase = "idle-animation"
        viewer.pump(1.65)
        result = viewer.evidence(root)
    print(f"{suffix} {width}: {json.dumps(result, sort_keys=True)}", flush=True)
    return result


def run(binary: Path, root: Path, widths: list[int], modes: list[str],
        frame_rate: int | None, fps: str | None = None,
        long_lines: bool = False, truncate: bool = False) -> None:
    results = {}
    for suffix in modes:
        for width in widths:
            case = root / f"{suffix}-{width}"
            case.mkdir()
            results[f"{suffix}-{width}"] = check(
                binary, case, suffix, width, frame_rate, fps, long_lines, truncate)
    (root / "summary.json").write_text(json.dumps(results, indent=2) + "\n")
    assert all(not result["bad_completed"] and not result["bad_delivery_frames"]
               for result in results.values()), "visible cursor/marker desynchronization; see frames.json"
    print("PASS completed frames and every fragmented byte prefix")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--width", type=int, choices=(100, 54), action="append")
    parser.add_argument("--mode", choices=("org", "md", "rs"), action="append")
    parser.add_argument("--long-lines", action="store_true",
                        help="exercise actual continuation rows at viewport edges")
    parser.add_argument("--truncate", action="store_true",
                        help="toggle wrapping off before movement (source mode only)")
    pacing = parser.add_mutually_exclusive_group()
    pacing.add_argument("--frame-rate", type=int, choices=(30, 60, 120),
                        help="choose the live frame rate from the frame-rate menu before checking movement")
    pacing.add_argument("--fps", choices=("none", "auto", "30", "60", "120"),
                        help="pass the frame-rate policy to the viewer (none: unrestricted; "
                             "auto: desktop unrestricted, phone 60)")
    parser.add_argument("--evidence-dir", type=Path,
                        help="retain raw bytes and per-key transactions in this new directory")
    args = parser.parse_args()
    # Plain PTYs must not advertise tmux passthrough to this terminal parser.
    os.environ.pop("TMUX", None)
    os.environ.pop("TMUX_PANE", None)
    widths = args.width or [100, 54]
    modes = args.mode or ["org", "md", "rs"]
    if args.truncate and modes != ["rs"]:
        parser.error("--truncate requires --mode rs")
    if args.evidence_dir is not None:
        args.evidence_dir.mkdir(parents=True)
        run(args.binary.resolve(), args.evidence_dir, widths, modes, args.frame_rate,
            args.fps, args.long_lines, args.truncate)
    else:
        scratch = Path.home() / ".cache/peregrine/scratch"
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="cursor-marker-", dir=scratch) as name:
            run(args.binary.resolve(), Path(name), widths, modes, args.frame_rate,
                args.fps, args.long_lines, args.truncate)


if __name__ == "__main__":
    main()
