#!/usr/bin/env python3
"""Check directory-window chrome and cursor ownership on completed PTY frames."""
import argparse
from datetime import datetime
import os
from pathlib import Path
import tempfile

from core_event_check import Viewer


def query_row(view: Viewer) -> int:
    return next(row for row, text in enumerate(view.rows()) if "Search:" in text)


def metadata_row(view: Viewer, permissions: str, stamp: str) -> int:
    return next(row for row, text in enumerate(view.rows())
                if permissions in text and stamp in text)


def query_cursor(view: Viewer, query: str):
    row = query_row(view)
    column = view.rows()[row].index("Search: ") + len("Search: ") + len(query)
    return view.screen.buffer[row][column].bg


def exercise(binary: Path, root: Path, width: int, scratch: Path, stamp: str) -> None:
    scratch.mkdir()
    with Viewer(binary, [root / "start.org"], width, scratch) as view:
        view.wait_text("CHROME_ORIGIN")
        view.send(b"xd")
        view.wait_text("Search:")
        # Send initial input once: a failed admission must remain a failed check.
        view.send(b"alpha.rs")
        view.wait_for(lambda text: "Search: alpha.rs" in text
                      and "PREVIEW_ALPHA" in text and "0640" in text and stamp in text,
                      "alpha selection and worker metadata")
        prompt = query_row(view)
        status = metadata_row(view, "0640", stamp)
        assert prompt + 1 == status < view.height - 1, view.text()
        assert "Search:" not in view.rows()[-1], view.text()
        assert "alpha.rs" in view.rows()[status], view.text()
        assert not any(view.screen.buffer[row][column].underscore
                       for row in range(view.height - 1) for column in range(width)), view.text()
        prompt_fg = view.screen.buffer[prompt][0].fg
        cursor_bg = query_cursor(view, "alpha.rs")
        bar_bg = view.screen.buffer[status][width - 1].bg
        assert cursor_bg != bar_bg, view.text()

        view.send(b"\x1bx")
        view.wait_for(lambda text: "M-x:" in text
                      and query_cursor(view, "alpha.rs") != cursor_bg,
                      "palette owns input and directory cursor disappears")
        assert "Search: alpha.rs" in view.text(), view.text()
        status = metadata_row(view, "0640", stamp)
        assert view.screen.buffer[status][width - 1].bg == bar_bg, view.text()
        assert all(view.screen.buffer[query_row(view)][column].bg != cursor_bg
                   for column in range(width)), view.text()
        mx_row = next(row for row, text in enumerate(view.rows()) if "M-x:" in text)
        mx_label = view.rows()[mx_row].index("M-x:")
        assert view.screen.buffer[mx_row][mx_label].fg == prompt_fg, view.text()
        assert any(view.screen.buffer[mx_row][column].bg == cursor_bg
                   for column in range(width)), view.text()
        view.send(b"\x07")
        view.wait_for(lambda text: "M-x:" not in text
                      and "Search: alpha.rs" in text
                      and query_cursor(view, "alpha.rs") == cursor_bg,
                      "closing palette restores directory query cursor")

        view.send(b"\x15beta.rs")
        view.wait_for(lambda text: "Search: beta.rs" in text
                      and "PREVIEW_BETA" in text and "0600" in text and stamp in text,
                      "new selection replaces metadata")
        status = metadata_row(view, "0600", stamp)
        assert "beta.rs" in view.rows()[status], view.text()
        assert "0640" not in view.rows()[status], view.text()
        view.send(b"\x15definitely-absent")
        view.wait_for(lambda text: "0 matches" in text and "Search: definitely-absent" in text,
                      "no selected result")
        view.wait_for(lambda text: "0640" not in text and "0600" not in text,
                      "no selection has no stale metadata")
        view.send(b"\x07")
        view.wait_for(lambda text: "CHROME_ORIGIN" in text and "Search:" not in text,
                      "C-g closes directory window")
        view.send(b"xd")
        view.wait_text("Search:")
        assert "definitely-absent" not in view.text(), view.text()
        view.send(b"empty")
        view.wait_for(lambda text: "Search: empty" in text and "1 matches" in text,
                      "select empty directory")
        view.send(b"\r")
        view.wait_for(lambda text: "Search: empty" not in text
                      and "Search:" in text and "0 matches" in text,
                      "enter empty directory resets search")
        prompt = query_row(view)
        assert prompt + 1 < view.height - 1, view.text()
        assert "0640" not in view.rows()[prompt + 1], view.text()
        assert "0600" not in view.rows()[prompt + 1], view.text()
        assert stamp not in view.rows()[prompt + 1], view.text()
        view.send(b"\x07")
        view.wait_for(lambda text: "CHROME_ORIGIN" in text and "Search:" not in text,
                      "empty-root C-g returns to origin")
        print(f"directory chrome {width}x30: metadata, modeline, palette cursor and lifecycle passed")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/org-view"))
    args = parser.parse_args()
    cache = Path.home() / ".cache/org-view/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="directory-chrome-", dir=cache) as temporary:
        scratch = Path(temporary)
        root = scratch / "tree"
        root.mkdir()
        (root / ".git").mkdir()
        (root / "empty").mkdir()
        (root / "start.org").write_text("* Origin\nCHROME_ORIGIN\n")
        modified = datetime(2026, 10, 7, 12, 30).timestamp()
        stamp = datetime.fromtimestamp(modified).strftime("%Y-%m-%d %H:%M")
        for name, permissions, marker in (("alpha.rs", 0o640, "PREVIEW_ALPHA"),
                                          ("beta.rs", 0o600, "PREVIEW_BETA")):
            path = root / name
            path.write_text(f"fn sample() {{}} // {marker}\n// https://example.org/\n")
            path.chmod(permissions)
            os.utime(path, (modified, modified))
        for width in (100, 54):
            exercise(args.binary.resolve(), root, width, scratch / str(width), stamp)


if __name__ == "__main__":
    main()
