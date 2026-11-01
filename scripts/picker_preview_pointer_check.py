#!/usr/bin/env python3
"""Check shared picker preview wheel and click behavior on completed PTY frames."""
from __future__ import annotations

import argparse
from pathlib import Path
import tempfile
import time

from core_event_check import Viewer
from directory_root_toggle_check import prompt_query


def wheel(view: Viewer, label: str, ticks: int = 8) -> None:
    view.wait_text(label)
    for row, line in enumerate(view.rows(), 1):
        column = line.find(label)
        if column >= 0:
            event = f"\x1b[<65;{column + 1};{row}M".encode()
            # The document's initial padded top can consume a tick without
            # changing terminal cells. Prime with two, then observe each step.
            for step in range(ticks - 1):
                previous = [line for line in view.rows() if "ROW_" in line]
                before = view.frames
                view.send(event * (2 if step == 0 else 1))
                view.wait_for(lambda text: view.frames > before
                              and [line for line in text.splitlines() if "ROW_" in line] != previous,
                              "one completed preview wheel step")
            return
    raise AssertionError(view.text())


def inset_chrome(view: Viewer, target: str) -> None:
    view.settle(quiet=0.2)
    rows = view.rows()
    if view.width < 80:
        rule = next(i for i, row in enumerate(rows) if row.strip() == "─" * view.width)
        assert rule > 0 and "┌" not in view.text(), view.text()
        points = [(rule, 0), (rule, view.width - 1)]
    else:
        top = next(i for i, row in enumerate(rows) if "┌" in row and "┐" in row)
        bottom = next(i for i, row in enumerate(rows) if "└" in row and "┘" in row)
        left = rows[top].index("┌")
        points = [(top, left + 1), (top + 1, left), (bottom, left + 1)]
    for row, column in points:
        view.send(f"\x1b[<65;{column + 1};{row + 1}M"
                  f"\x1b[<0;{column + 1};{row + 1}M"
                  f"\x1b[<0;{column + 1};{row + 1}m".encode())
        deadline = time.monotonic() + 0.2
        while view._read_frame(deadline):
            pass
        assert view.rows() == rows, f"chrome changed directory preview\n{view.text()}"


def preview_row_placed(view: Viewer, label: str, mode: str, width: int) -> bool:
    """Whether LABEL is drawn in the preview of the layout for WIDTH: right of
    the directory listing when directory mode shows the pair side by side."""
    for line in view.rows():
        column = line.find(label)
        if column >= 0:
            return not (mode == "directory-mode" and width >= 80) or column > width // 3
    return False


def requested_preview_ready(view: Viewer, before: int, mode: str, target: str,
                            marker: str) -> bool:
    text = view.text()
    prompt = "Search:" if mode == "directory-mode" else "Find file"
    return (view.frames > before and preview_row_placed(view, marker, mode, view.width)
            and (f"{prompt} {target}" in text and "1 matches" in text
                 if mode == "directory-mode" else target in text and "1/1" in text))


def exercise(binary: Path, root: Path, width: int, mode: str, suffix: str,
             scratch: Path) -> None:
    scratch.mkdir()
    view = Viewer(binary, [root / "start.org"], width, scratch)
    prompt = "Search:" if mode == "directory-mode" else "Find file"
    target = f"preview-file.{suffix}"
    marker = f"ROW_000 {suffix} preview content"
    try:
        view.wait_text("Origin body.")
        def enter() -> None:
            view.execute(mode)
            view.wait_text(prompt)
            if mode == "directory-mode":
                view.send(b"\x15")
                view.wait_for(lambda _text: prompt_query(view) == "", "fresh directory query")
            before_query = view.frames
            view.send(target.encode())
            view.wait_for(lambda _text: requested_preview_ready(view, before_query, mode, target, marker),
                          "requested preview target")
        enter()
        first_row = 0 if mode == "find-project-file" or width < 80 else 1
        assert "ROW_000" in view.rows()[first_row], (
            f"preview retained a header row\n{view.text()}")
        if mode == "directory-mode":
            inset_chrome(view, target)
        before = view.frames
        wheel(view, "ROW_000")
        view.wait_for(lambda text: view.frames > before and "ROW_000" not in text
                      and "ROW_008" in text and prompt in text,
                      "wheel moves only preview viewport")
        # A changed candidate resets manual scroll; cancellation restores origin.
        view.send(b"\x07")
        view.wait_for(lambda text: "Origin body." in text and prompt not in text,
                      "cancel preview after wheel")
        enter()
        before = view.frames
        wheel(view, "ROW_000")
        view.wait_for(lambda text: view.frames > before and "ROW_000" not in text,
                      "preview scroll before ordinary acceptance")
        view.send(b"\r")
        view.wait_for(lambda text: prompt not in text and "ROW_000" in text,
                      "Enter keeps ordinary start landing")
        # At the top of the file the accepted window has no header row
        # (decision-header-bof), from its first frame on: no later frame may
        # move the content when the outline arrives.
        assert "ROW_000" in view.rows()[0], f"accepted file grew a header row\n{view.text()}"
        deadline = time.monotonic() + 0.3
        while view._read_frame(deadline):
            assert "ROW_000" in view.rows()[0], f"content moved after acceptance\n{view.text()}"
        view.send(b"q")
        view.wait_text("Origin body.")
        enter()
        before = view.frames
        wheel(view, "ROW_000")
        view.wait_for(lambda text: view.frames > before and "ROW_000" not in text
                      and "ROW_008" in text, "preview scroll before click")
        other = 54 if width == 100 else 100
        view.resize(other, lambda text: prompt in text and "ROW_008" in text)
        # The frame after SIGWINCH may still be the previous size's layout;
        # click only once the restored layout puts the row where it belongs.
        view.resize(width, lambda text: prompt in text
                    and preview_row_placed(view, "ROW_008", mode, width))
        view.click("ROW_008")
        view.wait_for(lambda text: prompt not in text and "ROW_008" in text,
                      "click opens displayed preview at clicked row")
        other = 54 if width == 100 else 100
        view.resize(other, lambda text: prompt not in text and "ROW_008" in text)
        view.send(b"q")
        view.wait_text("Origin body.")
        print(f"preview pointer {mode} {suffix} {width}x30: wheel, cancel, Enter, click and resize passed")
    finally:
        view.close()


def directory_tree(binary: Path, root: Path, width: int, scratch: Path) -> None:
    scratch.mkdir()
    view = Viewer(binary, [root / "start.org"], width, scratch)
    try:
        view.wait_text("Origin body.")
        view.execute("directory-mode")
        view.wait_text("Search:")
        view.send(b"preview-folder/$")
        view.wait_for(lambda text: "1 matches" in text and "child-000.org" in text,
                      "directory tree preview")
        inset_chrome(view, "preview-folder")
        for row, line in enumerate(view.rows(), 1):
            column = line.find("child-000.org")
            if column >= 0:
                view.send(f"\x1b[<65;{column + 1};{row}M".encode() * 8)
                break
        else:
            raise AssertionError(view.text())
        view.wait_for(lambda text: "child-000.org" not in text and "child-008.org" in text
                      and "1 matches" in text and "Search:" in text,
                      "wheel scrolls directory preview tree")
        # The wheel burst spans frames; a row seen mid-burst moves before a click.
        view.settle()
        view.click("child-008.org")
        # Entry rows lack source-byte correspondence and cannot open a point.
        deadline = time.monotonic() + 0.2
        while view._read_frame(deadline):
            pass
        assert "Search:" in view.text() and "child-008.org" in view.text(), view.text()
        view.send(b"\x07")
        view.wait_text("Origin body.")
        view.execute("directory-mode")
        view.wait_for(lambda text: "Search:" in text and "child-000.org" in text,
                      "return resets preview tree scroll")
        print(f"directory preview tree {width}x30: wheel, source-point rejection and reset passed")
    finally:
        view.close()


def inactive_preview(binary: Path, root: Path, scratch: Path) -> None:
    scratch.mkdir()
    view = Viewer(binary, [root / "start.org"], 160, scratch)
    try:
        view.wait_text("Origin body.")
        view.execute("split-window-right")
        view.execute("other-window")
        view.execute("directory-mode")
        view.wait_text("Search:")
        view.send(b"preview-file.rs")
        view.wait_for(lambda text: "ROW_000" in text and "1 matches" in text
                      and "Search: preview-file.rs" in text,
                      "right directory preview")
        before_focus = view.frames
        inactive_background = view.screen.buffer[28][1].bg
        view.execute("other-window")
        view.wait_for(lambda text: view.frames > before_focus
                      and view.screen.buffer[28][1].bg != inactive_background
                      and "M-x" not in text and "Search:" not in text and "Origin body." in text,
                      "left window selected with parked directory")
        wheel(view, "ROW_000")
        view.wait_for(lambda text: "ROW_000" not in text and "ROW_008" in text
                      and "Origin body." in text and "Search:" not in text,
                      "inactive preview wheel keeps both windows")
        # Deleting the selected left window proves wheel did not steal focus.
        view.execute("delete-window")
        view.wait_for(lambda text: "Origin body." not in text and "Search:" in text
                      and "ROW_008" in text, "wheel retained left keyboard focus")
        view.click("ROW_008")
        view.wait_for(lambda text: "Search:" not in text and "ROW_008" in text,
                      "preview click after inactive scrolling and resize")
        print("inactive preview: wheel keeps focus, resize and click opening passed")
    finally:
        view.close()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/pere"))
    parser.add_argument("--skip-directory-tree", action="store_true",
                        help="run file-preview parity without the directory-tree fixture")
    args = parser.parse_args()
    cache = Path.home() / ".cache/peregrine/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="preview-pointer-", dir=cache) as temporary:
        scratch = Path(temporary)
        root = scratch / "project"
        root.mkdir()
        (root / ".git").mkdir()
        (root / "start.org").write_text("* Origin\nOrigin body.\n")
        for suffix, prefix in (("org", "* "), ("md", "# "), ("rs", "// ")):
            (root / f"preview-file.{suffix}").write_text("".join(
                f"{prefix}ROW_{line:03d} {suffix} preview content\n" for line in range(100)))
        folder = root / "preview-folder"
        folder.mkdir()
        for line in range(80):
            (folder / f"child-{line:03d}.org").write_text("* Child\n")
        for width in (100, 54):
            for mode in ("find-project-file", "directory-mode"):
                for suffix in ("org", "md", "rs"):
                    exercise(args.binary.resolve(), root, width, mode, suffix,
                             scratch / f"view-{width}-{mode}-{suffix}")
            if not args.skip_directory_tree:
                directory_tree(args.binary.resolve(), root, width, scratch / f"tree-{width}")
        inactive_preview(args.binary.resolve(), root, scratch / "inactive")


if __name__ == "__main__":
    main()
