#!/usr/bin/env python3
"""Observe source wrapping and horizontal reveal through completed PTY frames."""
from __future__ import annotations

import argparse
from pathlib import Path
import tempfile
import time

from core_event_check import Viewer


CUE = "5ca5ce"
CONTINUATION_CUE = "44484e"
GUTTER = "274150"


def fixture(path: Path) -> None:
    identifier = "long_identifier_" + "abcdefghijklmnopqrstuvwxyz" * 10
    path.write_text(
        'def settle(master: int, output: bytearray, deadline: float, settle_ms: float = 12345, target_name: str = "NEEDLETAIL") -> int:\n'
        '    """Read until the viewer is quiet after a complete frame and retain its original source position."""\n'
        f'    {identifier} = 12345\n'
        '    return 12345\n'
        + '    # neighboring overflow ' + 'tail ' * 85 + '\n\n'
        + "".join(f"def symbol_{index:02d}():\n    return {index}\n\n" for index in range(40))
    )


def advance(view: Viewer, data: bytes, description: str) -> None:
    before = view.frames
    view.send(data)
    view.wait_for(lambda _text: view.frames > before, description)
    deadline = time.monotonic() + 0.15
    while view._read_frame(deadline):
        pass


def cue_cells(view: Viewer, cue: str):
    return [(row, column) for row in range(view.height - 2)
            for column in range(view.width)
            if view.screen.buffer[row][column].data == cue]


def gutter_present(view: Viewer) -> bool:
    return any(view.screen.buffer[row][0].bg == GUTTER
               for row in range(1, view.height - 2))


def wrapped_padding_clicks(view: Viewer) -> None:
    view.wait_for(lambda _text: bool(cue_cells(view, "↪")), "continuation click target")
    row, sigil = cue_cells(view, "↪")[0]
    target_column = sigil + 1
    target_character = view.screen.buffer[row][target_column].data
    assert target_character.strip(), ("first continuation character", view.text())
    for column in sorted({0, max(0, sigil - 1), sigil, target_column}):
        advance(view, b"gs", "restore point before continuation click")
        view.wait_for(lambda _text: not view.screen.cursor.hidden and view.screen.cursor.y < row,
                      "point before continuation")
        at = f"{column + 1};{row + 1}".encode()
        view.send(b"\x1b[<0;" + at + b"M" + b"\x1b[<0;" + at + b"m")
        view.wait_for(lambda _text: not view.screen.cursor.hidden
                      and view.screen.cursor.y == row
                      and view.screen.cursor.x == target_column,
                      f"continuation padding click at column {column} lands on text")
        assert view.screen.buffer[row][target_column].data == target_character, view.text()
    advance(view, b"gs", "restore point after continuation clicks")


def wrapped_row_edges(view: Viewer, context: str) -> None:
    view.wait_for(lambda _text: not view.screen.cursor.hidden, context + " visible point")
    row = view.screen.cursor.y
    advance(view, b"\x01", context + " C-a")
    view.wait_for(lambda _text: not view.screen.cursor.hidden and view.screen.cursor.y == row,
                  context + " C-a stays on the displayed row")
    left = view.screen.cursor.x
    advance(view, b"\x05", context + " C-e")
    view.wait_for(lambda _text: not view.screen.cursor.hidden and view.screen.cursor.y == row
                  and view.screen.cursor.x > left,
                  context + " C-e stays on the displayed row")


def document_row_edges(binary: Path, width: int, root: Path) -> None:
    for extension, heading in [("org", "* Heading"), ("md", "# Heading")]:
        path = root / ("wrapped_edges." + extension)
        path.write_text(heading + "\n- anchorword " + "word " * 100 + "LASTWORD\n")
        with Viewer(binary, [path], width, root) as view:
            view.wait_text("anchorword")
            advance(view, b"/anchorword", extension + " select a long row")
            advance(view, b"\r", extension + " accept point")
            advance(view, b"\x1b[B", extension + " wrapped continuation")
            wrapped_row_edges(view, extension)
            assert "LASTWORD" not in view.rows()[view.screen.cursor.y], view.text()


def check(binary: Path, width: int, root: Path) -> None:
    source = root / "long_source.py"
    fixture(source)
    with Viewer(binary, [source], width, root) as view:
        view.wait_for(lambda _text: bool(cue_cells(view, "↩")) and bool(cue_cells(view, "↪")),
                      "default indented word wrapping")
        for cue, color in [("↩", CUE), ("↪", CONTINUATION_CUE)]:
            assert all(view.screen.buffer[row][column].fg == color
                       for row, column in cue_cells(view, cue)), view.text()
        wrapped_padding_clicks(view)
        advance(view, b"\x1b[B", "wrapped source continuation")
        wrapped_row_edges(view, "wrapped source")
        advance(view, b"gs", "restore source beginning")
        view.wait_text("def settle")
        advance(view, b"\x1b[C" * 8, "point movement before toggle")
        view.wait_for(lambda _text: not view.screen.cursor.hidden, "visible point")
        before = view.screen.buffer[view.screen.cursor.y][view.screen.cursor.x].data
        view.execute("toggle-line-wrap")
        view.wait_text("Line wrapping off (buffer local)")
        view.wait_for(lambda _text: bool(cue_cells(view, "…")), "right truncation ellipsis")
        assert not cue_cells(view, "↩"), view.text()
        assert view.screen.buffer[view.screen.cursor.y][view.screen.cursor.x].data == before, (before, view.screen.cursor.x, view.screen.cursor.y, view.screen.cursor.hidden, view.screen.buffer[view.screen.cursor.y][view.screen.cursor.x].data, view.text())
        assert all(view.screen.buffer[row][column].fg == CUE
                   for row, column in cue_cells(view, "…")), view.text()
        for _ in range(8):
            advance(view, b"\x1b[C" * 12, "horizontal right movement")
        view.wait_for(lambda _text: gutter_present(view), "horizontal reveal left gutter")
        assert not view.screen.cursor.hidden, view.text()
        for _ in range(8):
            advance(view, b"\x1b[D" * 12, "horizontal left movement")
        view.wait_for(lambda _text: not gutter_present(view), "return to left edge")
        advance(view, b"gs", "beginning of buffer")
        view.wait_text("def settle")
        advance(view, b"\x1b[B" * 2 + b"\x01", "long identifier row")
        advance(view, b"\x1b[1;5C", "word move through long identifier")
        view.wait_for(lambda _text: gutter_present(view) and not view.screen.cursor.hidden,
                      "word motion reveals distant identifier end and cursor")
        advance(view, b"\x01", "truncated C-a reveals the physical beginning")
        view.wait_for(lambda _text: not gutter_present(view) and not view.screen.cursor.hidden
                      and view.screen.cursor.x == 1
                      and "long_identifier_" in view.rows()[view.screen.cursor.y],
                      "truncated C-a lands at BOL")
        advance(view, b"\x05", "truncated C-e reveals the physical end")
        view.wait_for(lambda _text: gutter_present(view) and not view.screen.cursor.hidden
                      and view.screen.cursor.x == width - 1
                      and view.rows()[view.screen.cursor.y].rstrip().endswith("= 12345"),
                      "truncated C-e lands after the final glyph")
        advance(view, b"\x01", "truncated C-a restores the hidden prefix")
        view.wait_for(lambda _text: not gutter_present(view) and not view.screen.cursor.hidden
                      and view.screen.cursor.x == 1,
                      "truncated BOL is visible again")
        advance(view, b"gs", "beginning of buffer")
        view.wait_text("def settle")
        advance(view, b"/NEEDLETAIL", "search for offscreen occurrence")
        view.wait_text("NEEDLETAIL")
        advance(view, b"\r", "accept offscreen search")
        view.wait_for(lambda _text: gutter_present(view) and not view.screen.cursor.hidden,
                      "accepted search reveals source point")
        view.execute("line-wrap-reset")
        view.wait_text("Line wrapping indented (global default)")
        view.wait_for(lambda _text: bool(cue_cells(view, "↩")), "reset restores wrapping")

    with Viewer(binary, [source], width, root) as view:
        view.wait_text("def settle")
        advance(view, b"\x182", "root row split")
        view.wait_for(lambda text: text.count(source.name) == 2, "two modelines")
        advance(view, b"\x183", "top column split")
        view.wait_for(lambda text: text.count(source.name) == 3, "three modelines")
        advance(view, b"\x182", "top left row split")
        view.wait_for(lambda text: text.count(source.name) == 4, "four mixed windows")
        view.execute("toggle-line-wrap")
        view.wait_text("Line wrapping off (buffer local)")
        view.wait_for(lambda _text: not cue_cells(view, "↩") and bool(cue_cells(view, "…")),
                      "shared buffer policy at unequal widths")
        view.execute("line-wrap-reset")
        view.wait_text("Line wrapping indented (global default)")
        view.wait_for(lambda _text: bool(cue_cells(view, "↩")), "shared reset restores wrapping")
        view.resize(width + 11, lambda text: text.count(source.name) == 4 and "↩" in text)
        view.resize(width, lambda text: text.count(source.name) == 4 and "↩" in text)
    document_row_edges(binary, width, root)
    print(f"PASS source wrap/truncate, row edges, documents and mixed shared windows at {width} columns", flush=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/org-view"))
    parser.add_argument("--width", type=int, action="append")
    args = parser.parse_args()
    cache = Path.home() / ".cache/org-view"
    with tempfile.TemporaryDirectory(prefix="source-wrap-", dir=cache) as directory:
        root = Path(directory)
        for width in args.width or [100, 54]:
            check(args.binary.resolve(), width, root)


if __name__ == "__main__":
    main()
