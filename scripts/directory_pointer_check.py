#!/usr/bin/env python3
"""Exercise directory row selection and shared previews on completed PTY frames."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import tempfile
import time

from core_event_check import Viewer


def tree_at(view: Viewer, label: str, column: int = 2, root_row: bool = False) -> bytes:
    # Click the connector column; filename icons may occupy two terminal cells.
    view.wait_text(label)
    for row, line in enumerate(view.rows(), 1):
        # Wide previews can repeat the label earlier in the same screen row;
        # narrow directory previews can repeat it above the navigation tree.
        start = max(0, column - 3)
        end = start + (view.width // 2 if view.width >= 80 else view.width)
        tree = line[start:end]
        at_label = tree.find(label)
        if at_label >= 0 and (root_row or any(branch in tree[:at_label] for branch in "├└│")):
            at = f"{column};{row}".encode()
            return at
    raise AssertionError(f"missing tree row: {label}")



def click_row(view: Viewer, label: str, column: int = 2, root_row: bool = False) -> None:
    at = tree_at(view, label, column, root_row)
    view.send(b"\x1b[<0;" + at + b"M\x1b[<0;" + at + b"m")


def wheel_rows(view: Viewer, label: str, down: bool, column: int = 2, ticks: int = 1) -> None:
    at = tree_at(view, label, column)
    button = b"65" if down else b"64"
    view.send((b"\x1b[<" + button + b";" + at + b"M") * ticks)


def exercise(binary: Path, root: Path, width: int, scratch: Path, split: bool = False) -> dict:
    scratch.mkdir()
    with Viewer(binary, [root / "start.org"], width, scratch) as view:
        view.wait_text("ORIGIN_BODY")
        if split:
            before = view.frames
            view.send(b"\x183\x18o")
            view.wait_for(lambda text: view.frames > before, "selected split window")
        tree_column = 53 if split else 2
        view.execute("directory-mode")
        view.wait_text("Search:")
        view.wait_for(lambda text: "matches" in text and "Search:" in text,
                      "initial directory projection")
        assert not any("›" in line and "fixture/" in line for line in view.rows())
        view.send(b"\x1b[H")
        view.wait_for(lambda text: any("›" in line for line in view.rows()), "keyboard first entry")
        assert not any("›" in line and "fixture/" in line for line in view.rows())
        view.send(b"\x1b[A" * 3)
        before_root = view.frames
        click_row(view, "fixture/", tree_column, root_row=True)
        view.wait_for(lambda text: view.frames > before_root, "root click or stale redraw")
        if not any("›" in line and "fixture/" in line for line in view.rows()):
            click_row(view, "fixture/", tree_column, root_row=True)
        view.wait_for(lambda text: any("›" in line and "fixture/" in line for line in view.rows()),
                      "explicit mouse root selection")
        before_up = view.frames
        view.send(b"\x1b[A")
        view.wait_for(lambda text: view.frames > before_up and
                      not any("›" in line and "fixture/" in line for line in view.rows()),
                      "Up leaves root for keyboard selection")
        view.send(b"preview-file")
        view.wait_for(lambda text: "2 matches" in text and "BODY_ALPHA" in text,
                      "filtered file preview")
        view.send(b"\x1bx")
        view.wait_text("M-x:")
        view.send(b"\x07")
        view.wait_for(lambda text: "M-x:" not in text and "Search:" in text,
                      "directory repainted after covering command overlay")
        before_click = view.frames
        click_row(view, "preview-file-bravo.org", tree_column)
        view.wait_for(lambda text: view.frames > before_click,
                      "selection or redraw after overlay transition click")
        if not any("›" in line and "preview-file-bravo.org" in line
                   for line in view.rows()):
            # A stale click requests a fresh frame without selecting hidden rows.
            click_row(view, "preview-file-bravo.org", tree_column)
        view.wait_text("BODY_BRAVO")
        # A preview click opens its point; return skips the closed directory.
        before = view.frames
        view.click("BODY_BRAVO")
        view.wait_for(lambda text: view.frames > before and "Search:" not in text
                      and "BODY_BRAVO" in text, "preview click opens displayed file")
        view.send(b"q")
        view.wait_for(lambda text: "Search:" not in text and "ORIGIN_BODY" in text,
                      "preview click return skips directory")
        view.execute("directory-mode")
        view.wait_text("Search:")
        view.send(b"preview-file")
        view.wait_text("BODY_ALPHA")
        click_row(view, "preview-file-bravo.org", tree_column)
        view.wait_text("BODY_BRAVO")
        before = view.frames
        view.send(b"\x1b[A")
        view.wait_for(lambda text: view.frames > before and "BODY_ALPHA" in text,
                      "keyboard movement continues from clicked selection")
        click_row(view, "preview-file-bravo.org", tree_column)
        view.wait_text("BODY_BRAVO")
        view.send(b"\r")
        view.wait_for(lambda text: "Search:" not in text and "BODY_BRAVO" in text,
                      "Enter opens clicked file")
        view.send(b"q")
        view.wait_for(lambda text: "Search:" not in text and "ORIGIN_BODY" in text,
                      "Enter return skips directory")
        view.execute("directory-mode")
        view.wait_text("Search:")
        view.send(b"folder-match")
        view.wait_for(lambda text: "1 entries" in text and "child-marker.org" in text,
                      "directory contents preview")
        view.send(b"\r")
        view.wait_for(lambda text: "Search:" in text and "folder-match/" in text
                      and "Search: folder-match" not in text,
                      "Enter reroots to directory")
        view.send(b"\x07")
        view.wait_for(lambda text: "Search:" not in text and "ORIGIN_BODY" in text,
                      "cancel directory returns to origin")
        view.execute("directory-mode")
        view.wait_text("Search:")
        view.send(b"\x15scroll-file")
        view.wait_for(lambda text: "41 matches" in text and "SCROLL_00_BODY" in text,
                      "scrolling fixture")
        wheel_rows(view, "scroll-file-000.org", True, tree_column, 40)
        view.wait_text("SCROLL_40_BODY")
        wheel_rows(view, "scroll-file-040.org", False, tree_column, 2)
        view.wait_text("SCROLL_38_BODY")
        if split:
            before = view.frames
            inactive_background = view.screen.buffer[28][1].bg
            view.send(b"\x18o")
            # Prefix and queued preview frames do not prove focus changed.
            view.wait_for(lambda text: view.frames > before
                          and view.screen.buffer[28][1].bg != inactive_background
                          and "Search:" not in text,
                          "focus origin window hides parked directory query")
            wheel_rows(view, "scroll-file-038.org", True, tree_column)
            view.wait_text("SCROLL_39_BODY")
            before = view.frames
            view.send(b"j")
            view.wait_for(lambda text: view.frames > before, "origin keyboard movement")
            assert "Search: scroll-filej" not in view.text()
            before = view.frames
            active_background = view.screen.buffer[28][1].bg
            view.send(b"\x18o")
            view.wait_for(lambda text: view.frames > before
                          and view.screen.buffer[28][1].bg != active_background
                          and "Search: scroll-file" in text,
                          "refocus directory")
        click_row(view, "scroll-file-038.org", tree_column)
        view.wait_text("SCROLL_38_BODY")
        view.send(b"\x07")
        view.wait_for(lambda text: "Search:" not in text and "ORIGIN_BODY" in text,
                      "cancel after scrolled click")
        view.execute("directory-mode")
        view.wait_text("Search:")
        # Wait for the new directory projection, beyond the initial prompt frame.
        entries = sum(1 for _ in root.rglob("*"))
        view.wait_text(f"{entries} matches")
        view.send(b"\x15needle")
        def selected(label: str) -> bool:
            return any("›" in line and label in line for line in view.rows())
        def focus(label: str) -> None:
            deadline = time.monotonic() + 8
            while not selected(label) and time.monotonic() < deadline:
                click_row(view, label, tree_column)
                view._read_frame(min(deadline, time.monotonic() + 0.1))
            assert selected(label), f"focused tree row {label}\n{view.text()}"
        view.wait_for(lambda text: "3 matches" in text and "needle-alpha.org" in text,
                      "actual match fixture")
        focus("needle-alpha.org")
        view.send(b"\x13")
        view.wait_for(lambda text: selected("b-needle-dir/"), "C-s includes directory match")
        view.send(b"\x13")
        view.wait_for(lambda text: selected("needle-bravo.org"), "C-s skips connecting directory")
        before = view.frames
        view.send(b"\x13")
        wheel_rows(view, "needle-bravo.org", False, tree_column)
        view.wait_for(lambda text: view.frames > before and selected("c-context/"),
                      "last match stays put and wheel reaches context")
        view.send(b"\x12")
        view.wait_for(lambda text: selected("b-needle-dir/"), "C-r from context reaches match")
        view.send(b"\x1b[B")
        view.wait_for(lambda text: selected("c-context/"), "Down reaches context")
        view.send(b"\x13")
        view.wait_for(lambda text: selected("needle-bravo.org"), "C-s from context reaches match")
        focus("c-context/")
        view.send(b"\x12")
        view.wait_for(lambda text: selected("b-needle-dir/"), "C-r after context click")
        view.send(b"\x12")
        view.wait_for(lambda text: selected("needle-alpha.org"), "C-r skips context in reverse")
        view.send(b"\x15no-such-entry")
        view.wait_for(lambda text: "0 matches" in text and "Search: no-such-entry" in text,
                      "no matching children")
        assert not any("›" in line for line in view.rows())
        view.send(b"\x07")
        view.wait_for(lambda text: "Search:" not in text and "ORIGIN_BODY" in text,
                      "cancel match navigation")
        return {"width": width, "split": split, "click_preview_open_return": "passed",
                "directory_preview_reroot": "passed", "match_navigation": "passed", "wheel_navigation": "passed"}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    cache = Path.home() / ".cache/peregrine"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="directory-pointer-", dir=cache) as temp:
        scratch = Path(temp)
        root = scratch / "fixture"
        root.mkdir()
        (root / "start.org").write_text("* Start\nORIGIN_BODY\n")
        for name in ("alpha", "bravo"):
            (root / f"preview-file-{name}.org").write_text(
                f"* {name}\nBODY_{name.upper()}\n" + "Body.\n" * 50)
        for index in range(41):
            (root / f"scroll-file-{index:03}.org").write_text(
                f"* Scroll {index}\nSCROLL_{index:02}_BODY\n")
        folder = root / "folder-match"
        folder.mkdir()
        (folder / "child-marker.org").write_text("* Child\nDIRECTORY_CHILD\n")
        for folder in ("a-context", "b-needle-dir", "c-context"):
            (root / folder).mkdir()
        (root / "a-context/needle-alpha.org").write_text("* Needle alpha\nNEEDLE_ALPHA\n")
        (root / "c-context/needle-bravo.org").write_text("* Needle bravo\nNEEDLE_BRAVO\n")
        print(json.dumps([exercise(args.binary.resolve(), root, width,
                                  scratch / f"session-{width}-{split}", split)
                          for width, split in ((100, False), (54, False), (100, True))],
                         indent=2))


if __name__ == "__main__":
    main()
