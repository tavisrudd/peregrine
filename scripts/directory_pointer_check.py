#!/usr/bin/env python3
"""Exercise directory row selection and shared previews on completed PTY frames."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import tempfile

from core_event_check import Viewer


def click_row(view: Viewer, label: str, column: int = 2) -> None:
    # Click the connector column; filename icons may occupy two terminal cells.
    view.wait_text(label)
    for row, line in enumerate(view.rows(), 1):
        if label in line:
            at = f"{column};{row}".encode()
            view.send(b"\x1b[<0;" + at + b"M\x1b[<0;" + at + b"m")
            return
    raise AssertionError(f"missing click row: {label}")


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
        view.wait_text("Find files:")
        view.send(b"preview-file")
        view.wait_for(lambda text: "2 matches" in text and "BODY_ALPHA" in text,
                      "filtered file preview")
        view.send(b"\x1bx")
        view.wait_text("M-x:")
        view.send(b"\x07")
        view.wait_for(lambda text: "M-x:" not in text and "Find files:" in text,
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
        # A click in the preview does not change the selected tree row.
        before = view.frames
        row = next(i for i, line in enumerate(view.rows(), 1) if "BODY_BRAVO" in line)
        column = 55 if width == 100 else 2
        at = f"{column};{row}".encode()
        view.send(b"\x1b[<0;" + at + b"M\x1b[<0;" + at + b"m\x1b[A")
        view.wait_for(lambda text: view.frames > before and "BODY_ALPHA" in text,
                      "keyboard movement continues from clicked selection")
        click_row(view, "preview-file-bravo.org", tree_column)
        view.wait_text("BODY_BRAVO")
        view.send(b"\r")
        view.wait_for(lambda text: "Find files:" not in text and "BODY_BRAVO" in text,
                      "Enter opens clicked file")
        view.send(b"q")
        view.wait_for(lambda text: "Find files: preview-file" in text and "BODY_BRAVO" in text,
                      "retained directory selection")
        view.send(b"\x15folder-match")
        view.wait_for(lambda text: "1 entries" in text and "child-marker.org" in text,
                      "directory contents preview")
        view.send(b"\r")
        view.wait_for(lambda text: "Find files:" in text and "folder-match/" in text
                      and "Find files: folder-match" not in text,
                      "Enter reroots to directory")
        view.send(b"\x07")
        view.wait_for(lambda text: "Find files:" not in text and "ORIGIN_BODY" in text,
                      "cancel directory returns to origin")
        view.execute("directory-mode")
        view.wait_text("Find files:")
        view.send(b"\x15scroll-file")
        view.wait_for(lambda text: "41 matches" in text and "SCROLL_00_BODY" in text,
                      "scrolling fixture")
        view.send(b"\x0e" * 40)
        view.wait_text("SCROLL_40_BODY")
        click_row(view, "scroll-file-038.org", tree_column)
        view.wait_text("SCROLL_38_BODY")
        view.send(b"\x07")
        view.wait_for(lambda text: "Find files:" not in text and "ORIGIN_BODY" in text,
                      "cancel after scrolled click")
        return {"width": width, "split": split, "click_preview_open_return": "passed",
                "directory_preview_reroot": "passed"}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    cache = Path.home() / ".cache/org-view"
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
        print(json.dumps([exercise(args.binary.resolve(), root, width,
                                  scratch / f"session-{width}-{split}", split)
                          for width, split in ((100, False), (54, False), (100, True))],
                         indent=2))


if __name__ == "__main__":
    main()
