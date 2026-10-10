#!/usr/bin/env python3
"""Check directory-window chrome and cursor ownership on completed PTY frames."""
import argparse
from datetime import datetime
import os
from pathlib import Path
import tempfile

from core_event_check import Viewer


def query_row(view: Viewer) -> int:
    row = view.height - 1
    assert "Search:" in view.rows()[row], view.text()
    assert all("Search:" not in text for text in view.rows()[:row]), view.text()
    return row


def metadata_row(view: Viewer, permissions: str, stamp: str) -> int:
    return next(row for row, text in enumerate(view.rows())
                if permissions in text and stamp in text)


def query_cursor(view: Viewer, query: str):
    row = query_row(view)
    column = view.rows()[row].index("Search: ") + len("Search: ") + len(query)
    return view.screen.buffer[row][column].bg


def match_count(view: Viewer, count: int, cursor_column: int) -> None:
    row = query_row(view)
    label = f"{count} matches"
    column = next(column for column in range(view.width - len(label) + 1)
                  if "".join(view.screen.buffer[row][column + offset].data
                             for offset in range(len(label))) == label)
    assert column == cursor_column + 10, view.text()
    assert all(view.screen.buffer[row][index].fg == "808080"
               for index in range(column, column + len(label))), view.text()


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
        assert status + 1 == prompt == view.height - 1, view.text()
        assert "alpha.rs" in view.rows()[status], view.text()
        assert not any(view.screen.buffer[row][column].underscore
                       for row in range(view.height - 1) for column in range(width)), view.text()
        prompt_fg = view.screen.buffer[prompt][0].fg
        cursor_bg = query_cursor(view, "alpha.rs")
        view.wait_text("1 matches")
        match_count(view, 1, len("Search: alpha.rs"))
        bar_bg = view.screen.buffer[status][width - 1].bg
        assert cursor_bg != bar_bg, view.text()

        view.send(b"\x1bx")
        view.wait_for(lambda text: "M-x:" in text and "Search:" not in text,
                      "palette replaces directory query in the frame minibuffer")
        status = metadata_row(view, "0640", stamp)
        assert view.screen.buffer[status][width - 1].bg == bar_bg, view.text()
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

        before_command = view.frames
        view.execute("directory-next-match")
        view.wait_for(lambda text: view.frames > before_command and "M-x:" not in text and "Search: alpha.rs" in view.rows()[-1]
                      and query_cursor(view, "alpha.rs") == cursor_bg,
                      "executing a directory command restores its persistent query")

        # An overwide pending-content query leaves no room for optional echo text.
        long_query = "q" * (width * 2) + " #"
        view.send(b"\x15" + long_query.encode())
        view.wait_for(lambda text: "Search:" in view.rows()[-1]
                      and "#" in view.rows()[-1]
                      and any(view.screen.buffer[view.height - 1][column].bg == cursor_bg
                              for column in range(width)), "clipped long query retains its end cursor")
        assert "enter content query" not in view.rows()[-1], view.text()
        assert "matches" not in view.rows()[-1], view.text()
        assert len(view.rows()[-1]) <= width, view.text()
        view.send(b"\x1bx")
        view.wait_for(lambda text: "M-x:" in text and "Search:" not in text,
                      "palette replaces a clipped persistent query")
        view.send(b"\x07")
        view.wait_for(lambda text: "Search:" in view.rows()[-1] and "#" in view.rows()[-1]
                      and any(view.screen.buffer[view.height - 1][column].bg == cursor_bg
                              for column in range(width)), "cancel restores clipped query and cursor")
        view.send(b"\x01")
        view.wait_for(lambda text: view.rows()[-1].startswith("Search: q")
                      and view.screen.buffer[view.height - 1][len("Search: ")].bg == cursor_bg,
                      "beginning of long query is editable at the minibuffer edge")
        view.send(b"\x05")
        view.wait_for(lambda text: "#" in view.rows()[-1]
                      and any(view.screen.buffer[view.height - 1][column].bg == cursor_bg
                              for column in range(width)), "end of clipped query returns without overflow")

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
        match_count(view, 0, len("Search: definitely-absent"))
        view.wait_for(lambda text: "0640" not in text and "0600" not in text,
                      "no selection has no stale metadata")
        view.send(b"\x15" + "\u754c".encode())
        view.wait_for(lambda text: "Search: \u754c" in text and "0 matches" in text,
                      "Unicode query uses displayed columns")
        match_count(view, 0, len("Search: ") + 2)
        view.send(b"\x15alpha.rs\x01")
        view.wait_for(lambda text: "Search: alpha.rs" in text and "1 matches" in text
                      and query_cursor(view, "") == cursor_bg,
                      "moving within the query retains editable text and count")
        assert view.rows()[-1].index("1 matches") >= len("Search: alpha.rs") + 1, view.text()
        view.send(b"\x05")
        view.wait_for(lambda text: query_cursor(view, "alpha.rs") == cursor_bg,
                      "end cursor restored")
        match_count(view, 1, len("Search: alpha.rs"))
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
                      and "Search:" in text and "matches" not in view.rows()[-1],
                      "enter empty directory resets search")
        prompt = query_row(view)
        assert prompt == view.height - 1, view.text()
        assert "0640" not in view.rows()[prompt - 1], view.text()
        assert "0600" not in view.rows()[prompt - 1], view.text()
        assert stamp not in view.rows()[prompt - 1], view.text()
        view.send(b"\x07")
        view.wait_for(lambda text: "CHROME_ORIGIN" in text and "Search:" not in text,
                      "empty-root C-g returns to origin")
        print(f"directory chrome {width}x30: metadata, modeline, palette cursor and lifecycle passed")


def focus_exercise(binary: Path, root: Path, scratch: Path) -> None:
    scratch.mkdir()
    with Viewer(binary, [root / "start.org"], 160, scratch) as view:
        view.wait_text("CHROME_ORIGIN")
        view.execute("split-window-right")
        view.execute("other-window")
        view.execute("directory-mode")
        view.wait_text("Search:")
        view.send(b"alpha.rs")
        view.wait_for(lambda text: "Search: alpha.rs" in view.rows()[-1]
                      and "1 matches" in text and "PREVIEW_ALPHA" in text,
                      "selected directory owns the frame query")
        cursor = query_cursor(view, "alpha.rs")
        view.execute("other-window")
        view.wait_for(lambda text: "M-x:" not in text and "Search:" not in text
                      and "CHROME_ORIGIN" in text and "PREVIEW_ALPHA" in text,
                      "ordinary selected window hides the parked directory query")
        view.execute("other-window")
        view.wait_for(lambda text: "Search: alpha.rs" in view.rows()[-1]
                      and query_cursor(view, "alpha.rs") == cursor,
                      "refocusing directory restores retained text and cursor")
        view.send(b"\x07")
        view.wait_for(lambda text: "Search:" not in text and "CHROME_ORIGIN" in text,
                      "split directory cancellation releases the frame minibuffer")
        print("directory chrome split: selected-window query ownership and restoration passed")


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
        focus_exercise(args.binary.resolve(), root, scratch / "focus")


if __name__ == "__main__":
    main()
