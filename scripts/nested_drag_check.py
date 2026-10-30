#!/usr/bin/env python3
"""Check nested dragging for terminal clears and changes to unrelated panes."""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import signal
import tempfile
import time

from core_event_check import FRAME_END, Viewer


class DragViewer(Viewer):
    watching = False
    observed_frames = 0
    observed_bytes = 0

    def _terminal_data(self, data: bytes) -> None:
        if self.watching:
            self.wire.extend(data)
            self.observed_bytes += len(data)

    def bottom_cells(self):
        return tuple(tuple(self.screen.buffer[y][x] for x in range(self.width))
                     for y in range(self.bottom, self.height - 1))

    def _read_frame(self, deadline: float) -> bool:
        complete = super()._read_frame(deadline)
        if complete and self.watching:
            self.observed_frames += 1
            assert self.bottom_cells() == self.accepted_bottom, (
                f"unrelated bottom pane changed during drag:\n{self.text()}"
            )
        return complete

    def drain(self, seconds: float = 0.1) -> None:
        deadline = time.monotonic() + seconds
        while self._read_frame(deadline):
            pass


def check(binary: Path, width: int, height: int, preview: bool, root: Path,
          *, allow_clears: bool = False) -> dict:
    fixture = root / "a.org"
    fixture.write_text(
        "* Heading\n[[file:target.org][target]]\n\n"
        + "\n\n".join(f"Row {row}: ordinary text with enough content to fill the pane."
                        for row in range(200))
    )
    (root / "target.org").write_text("* Preview target\n\nTarget body.\n")
    with DragViewer(binary, [Path("a.org")], width, root, cwd=root) as view:
        view.height = height
        view._set_size(view.master, width, height)
        view.screen.resize(height, width)
        os.kill(view.process.pid, signal.SIGWINCH)
        view.wait_text("Heading")
        view.send(b"\x182\x18o")
        view.wait_for(lambda screen: screen.count("a.org") == 2, "root row split")
        if preview:
            view.send(b"xp")
            view.drain(0.3)
            row, line = next((row, line) for row, line in reversed(list(enumerate(view.rows())))
                             if "target" in line)
            view.send(f"\x1b[<35;{line.index('target') + 1};{row + 1}M".encode())
            view.wait_text("Preview target")
        view.send(b"\x18o\x183")
        view.wait_for(lambda screen: screen.count("a.org") == 3, "upper column split")
        view.send(b"\x182")
        view.wait_for(lambda screen: screen.count("a.org") == 4, "upper-left row split")
        view.drain(0.3)
        modelines = [row for row, line in enumerate(view.rows()) if "a.org" in line]
        assert len(modelines) == 3, view.text()
        view.bottom = modelines[-2] + 1
        view.accepted_bottom = view.bottom_cells()
        view.wire = bytearray()
        view.watching = True
        column = width // 2 - 2
        start = modelines[0] + 1
        view.send(f"\x1b[<0;{column};{start}M".encode())
        moved = set()
        for offset in (1, 2, 1, 0, -1, 0) * 2:
            view.send(f"\x1b[<32;{column};{start + offset}M".encode())
            view.drain()
            moved.add(next(row for row, line in enumerate(view.rows()) if "a.org" in line))
            # Multiple worker SIGWINCH wakes can leave a redundant same-size
            # resize after their coalesced request is consumed. Exercise that
            # terminal event deterministically as well as ordinary drag wakes.
            os.kill(view.process.pid, signal.SIGWINCH)
            view.drain()
        view.send(f"\x1b[<0;{column};{start}m".encode())
        view.drain(0.3)
        assert len(moved) >= 3, f"modeline did not drag: {moved}\n{view.text()}"
        assert view.observed_frames >= 12
        assert view.wire.count(FRAME_END) >= 12
        clears = view.wire.count(b"\x1b[2J")
        result = dict(width=width, height=height, preview=preview,
                      frames=view.observed_frames, bytes=view.observed_bytes, clears=clears)
        print(result, flush=True)
        assert allow_clears or clears == 0, f"nested drag cleared the terminal: {result}"
        view.watching = False
        # A real resize must still recover all four panes before any explicit
        # repaint could conceal a stale accepted image.
        other_width = 54 if width != 54 else 100
        view.resize(other_width, lambda screen: screen.count("a.org") == 4)
        view.resize(width, lambda screen: screen.count("a.org") == 4)
        assert view.text().count("Heading") == 4, view.text()
        assert view.text().count("Row 0:") == 4, view.text()
        view.send(b"\x0c")
        view.drain()
        assert view.text().count("a.org") == 4, view.text()
        return result


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--width", type=int, action="append", choices=(54, 100, 157))
    parser.add_argument("--allow-clears", action="store_true",
                        help="report clears without failing when measuring a retained control")
    args = parser.parse_args()
    cache = Path.home() / ".cache/peregrine"
    cache.mkdir(parents=True, exist_ok=True)
    for width in args.width or (100, 54, 157):
        for preview in (False, True):
            with tempfile.TemporaryDirectory(prefix="nested-drag-", dir=cache) as directory:
                check(args.binary.resolve(), width, 87 if width == 157 else 36,
                      preview, Path(directory), allow_clears=args.allow_clears)


if __name__ == "__main__":
    main()
