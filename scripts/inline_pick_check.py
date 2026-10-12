#!/usr/bin/env python3
"""Exercise inline ov pick geometry and terminal handoff through a PTY.

Run with Python containing pyte:

    python3 scripts/inline_pick_check.py --binary target/debug/org-view
"""
from __future__ import annotations

import argparse
import copy
import json
import os
from pathlib import Path
import select
import signal
import tempfile
import time

from core_event_check import HEIGHT, WIDTHS, pyte
from pick_cli_check import Picker


class InlinePicker(Picker):
    """Picker that answers terminal cursor reports with a known shell cursor."""

    def __init__(self, binary: Path, arguments: list[str], width: int, root: Path,
                 cwd: Path, *, cursor: tuple[int, int] = (2, 1), reply: bool = True,
                 keyboard_before_reply: bool = False, shell: str | None = None):
        self.reply_cursor = cursor
        self.reply_enabled = reply
        self.keyboard_before_reply = keyboard_before_reply
        self.keyboard_injected = False
        self.dsr_buffer = bytearray()
        self.terminal_trace = bytearray()
        self.dsr_requests = 0
        self.reply_chunks: list[bytes] = []
        seed = shell or "printf 'retained shell context\\n$ ' > /dev/tty; exec \"$@\""
        super().__init__(binary, arguments, width, root, cwd, shell=seed)
        self.screen = pyte.HistoryScreen(width, HEIGHT, history=200)
        self.stream = pyte.ByteStream(self.screen)

    def _terminal_data(self, data: bytes) -> None:
        super()._terminal_data(data)
        self.terminal_trace.extend(data)
        self.dsr_buffer.extend(data)
        request = b"\x1b[6n"
        while True:
            start = self.dsr_buffer.find(request)
            if start < 0:
                keep = len(request) - 1
                if len(self.dsr_buffer) > keep:
                    del self.dsr_buffer[:-keep]
                return
            del self.dsr_buffer[:start + len(request)]
            self.dsr_requests += 1
            if not self.reply_enabled:
                continue
            if self.keyboard_before_reply and not self.keyboard_injected:
                os.write(self.master, b"\x1b[B")
                self.keyboard_injected = True
            terminal = copy.deepcopy(self.screen)
            pyte.ByteStream(terminal).feed(bytes(self.pending) + data)
            column, row = self.reply_cursor if self.dsr_requests == 1 else (terminal.cursor.x, terminal.cursor.y)
            response = f"\x1b[{row + 1};{column + 1}R".encode()
            cuts = (response[:2], response[2:4], response[4:])
            for chunk in cuts:
                if chunk:
                    self.reply_chunks.append(chunk)
                    os.write(self.master, chunk)

    def finish_inline(self, status: int = 0, *, expected_cursor: tuple[int, int] | None = None):
        output = self.finish(status)
        while select.select([self.master], [], [], 0)[0]:
            try:
                data = os.read(self.master, 65536)
            except OSError:
                break
            if not data:
                break
            self._terminal_data(data)
            self.stream.feed(data)
        if self.pending:
            self.stream.feed(bytes(self.pending))
            self.pending.clear()
        if expected_cursor is not None:
            actual = (self.screen.cursor.x, self.screen.cursor.y)
            assert actual == expected_cursor, (actual, expected_cursor, self.text())
        return output

    def resize_region(self, width: int, height: int) -> None:
        before = self.frames
        self.width, self.height = width, height
        self._set_size(self.master, width, height)
        os.kill(self.process.pid, signal.SIGWINCH)
        removed = max(0, self.screen.lines - height)
        for row in range(removed): self.screen.history.top.append(self.screen.buffer[row].copy())
        old_cursor = self.screen.cursor.y
        self.screen.resize(height, width)
        self.screen.cursor.y = max(0, min(height - 1, old_cursor - removed))
        self.wait_for(lambda _screen: self.frames > before, f"resize to {width}x{height}")


def seeded_shell(blank_lines: int) -> tuple[str, tuple[int, int]]:
    if blank_lines == 0:
        return "printf 'retained shell context\\n$ ' > /dev/tty; exec \"$@\"", (2, 1)
    shell = (
        "{ printf 'retained shell context\\n'; "
        f"printf '\\n%.0s' {{1..{blank_lines}}}; "
        "printf '$ '; } > /dev/tty; exec \"$@\""
    )
    return shell, (2, blank_lines + 1)


def region_height(request: str, terminal_height: int, cursor_row: int) -> int:
    if request.endswith("%"):
        requested = terminal_height * int(request[:-1]) // 100
    elif request == "auto":
        requested = max(10, terminal_height // 2, terminal_height - (cursor_row + 1))
    else:
        requested = int(request)
    return min(terminal_height - 1, max(2, requested))


def assert_region(view: InlinePicker, height_request: str, cursor: tuple[int, int]) -> None:
    rows = view.rows()
    prompt_rows = [index for index, row in enumerate(rows) if "Search:" in row]
    assert prompt_rows, view.text()
    height = region_height(height_request, view.height, cursor[1])
    scroll = max(0, cursor[1] + 1 + height - view.height)
    origin = cursor[1] + 1 - scroll
    assert any(origin <= row < origin + height for row in prompt_rows), (
        height_request, origin, height, prompt_rows, view.text())
    history = ["".join(cell.data for _, cell in sorted(row.items())) for row in view.screen.history.top]
    assert "retained shell context" in "\n".join([view.text(), *history]), view.text()


def inline_heights(binary: Path, fixture: Path, width: int, scratch: Path) -> None:
    for request in ("8", "50%", "auto"):
        shell, cursor = seeded_shell(0)
        with InlinePicker(binary, [str(fixture), "--height", request], width,
                          scratch / f"height-{request.replace('%', 'pct')}", fixture,
                          cursor=cursor, shell=shell) as view:
            view.wait_text("alpha.txt")
            view.quiet()
            assert_region(view, request, cursor)
            assert view.dsr_requests >= 1, bytes(view.terminal_trace)
            assert view.reply_chunks, "cursor response was not sent in chunks"
            view.send(b"\x07")
            assert view.finish_inline(status=1, expected_cursor=cursor) == b""


def bottom_click(binary: Path, fixture: Path, width: int, scratch: Path) -> None:
    shell, cursor = seeded_shell(24)
    with InlinePicker(binary, [str(fixture), "--height=8"], width,
                      scratch / "bottom-click", fixture, cursor=cursor,
                      keyboard_before_reply=True, shell=shell) as view:
        view.wait_text("beta.txt")
        view.wait_for(
            lambda screen: any(
                row.lstrip().startswith("›") and "alpha.txt" in row
                for row in screen.splitlines()
            ),
            "queued keyboard movement after cursor response",
        )
        assert_region(view, "8", cursor)
        view.click("beta.txt")
        view.send(b"\r")
        assert view.finish_inline(expected_cursor=(cursor[0], cursor[1] - 4)) == b"beta.txt\n"


def missing_report_falls_back(binary: Path, fixture: Path, width: int, scratch: Path) -> None:
    started = time.monotonic()
    with InlinePicker(binary, [str(fixture), "--height=8"], width,
                      scratch / "missing-cpr", fixture, reply=False) as view:
        view.wait_text("alpha.txt", timeout=6)
        assert time.monotonic() - started < 6, "missing cursor report did not fall back promptly"
        assert view.dsr_requests >= 1
        search_rows = [index for index, row in enumerate(view.rows()) if "Search:" in row]
        assert any(row >= view.height - 5 for row in search_rows), (
            search_rows, view.text()
        )
        view.send(b"\x07")
        assert view.finish_inline(status=1) == b""


def preview_scroll_and_collection(binary: Path, fixture: Path, scratch: Path) -> None:
    lines = [b"NEEDLE_ONE", b"NEEDLE_TWO"]
    lines.extend(f"SCROLL_ROW_{line:02}".encode() for line in range(40))
    lines.append(b"PREVIEW_SCROLL_TARGET")
    content = b"\n".join(lines) + b"\n"
    preview_file = fixture / "preview.txt"
    preview_file.write_bytes(content)
    with InlinePicker(
        binary,
        [str(fixture), "--height=auto", "--query", "preview # NEEDLE", "--format", "jsonl"],
        100,
        scratch / "preview-scroll",
        fixture,
    ) as view:
        view.choose_last("NEEDLE_TWO", copies=2)
        for _ in range(60):
            if "PREVIEW_SCROLL_TARGET" in view.text():
                break
            row, line = next(
                (index, line)
                for index, line in enumerate(view.rows(), 1)
                if "SCROLL_ROW_" in line
            )
            column = line.index("SCROLL_ROW_") + 1
            before = view.frames
            view.send(f"\x1b[<65;{column};{row}M".encode())
            view.wait_for(lambda _screen: view.frames > before, "preview wheel frame")
        view.wait_text("PREVIEW_SCROLL_TARGET")
        view.click("PREVIEW_SCROLL_TARGET")
        view.wait_text("1 selected")
        view.quiet()
        view.send(b"\r")
        record = json.loads(view.finish_inline().decode())
        expected_byte = len(b"\n".join(lines[:-1]) + b"\n")
        assert (record["kind"], record["line"], record["byte"]) == (
            "location", len(lines), expected_byte
        ), record


def resize_preserves_shell_origin(binary: Path, fixture: Path, scratch: Path) -> None:
    shell, cursor = seeded_shell(0)
    with InlinePicker(binary, [str(fixture), "--height=50%"], 100,
                      scratch / "resize", fixture, cursor=cursor,
                      shell=shell) as view:
        view.wait_text("alpha.txt")
        assert_region(view, "50%", cursor)
        view.resize_region(54, 20)
        assert_region(view, "50%", cursor)
        view.send(b"\x07")
        assert view.finish_inline(status=1, expected_cursor=(cursor[0], 0)) == b""


def run_checks(binary: Path, widths: tuple[int, ...]) -> None:
    cache = Path.home() / ".cache/org-view/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="inline-pick-", dir=cache) as temporary:
        scratch = Path(temporary)
        fixture = scratch / "fixture"
        fixture.mkdir()
        (fixture / "alpha.txt").write_bytes(b"NEEDLE_ONE\nNEEDLE_TWO\nPREVIEW_ONLY\n")
        (fixture / "beta.txt").write_bytes(b"second file\n")
        for width in widths:
            inline_heights(binary, fixture, width, scratch / str(width))
            bottom_click(binary, fixture, width, scratch / f"{width}-bottom")
            missing_report_falls_back(binary, fixture, width, scratch / f"{width}-fallback")
            print(f"inline pick {width}x{HEIGHT}: height, pointer, fallback and cleanup passed")
        preview_scroll_and_collection(binary, fixture, scratch / "preview")
        resize_preserves_shell_origin(binary, fixture, scratch / "resize")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/org-view"))
    parser.add_argument("--width", type=int, choices=WIDTHS, action="append")
    args = parser.parse_args()
    binary = args.binary.resolve()
    if not binary.is_file():
        raise SystemExit(f"viewer binary does not exist: {binary}")
    run_checks(binary, tuple(args.width or WIDTHS))


if __name__ == "__main__":
    main()
