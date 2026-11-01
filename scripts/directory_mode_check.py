#!/usr/bin/env python3
"""Check directory mode through completed PTY frames and report observed latency.

Requires Python with pyte. Fixtures and output stay under the peregrine cache.
These wall observations include terminal replay and host scheduling; they are
not CPU counters or a cold-cache claim. The shared-path comparison is bench_ab.py.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import statistics
import tempfile
import time
import unittest

from wcwidth import wcswidth

from core_event_check import Viewer


def fixture(root: Path, kind: str, files: int, depth: int) -> tuple[Path, str]:
    root.mkdir()
    start = root / "start.org"
    start.write_text("* Start\nDirectory check origin.\n")
    if kind == "wide":
        for index in range(files):
            folder = root / f"branch-{index % 30:02}"
            folder.mkdir(exist_ok=True)
            (folder / f"file-{index:05}.org").write_text("* Entry\nBody.\n")
        folder = root / "branch-29"
        folder.mkdir(exist_ok=True)
        query = "needle branch-29"
    else:
        folder = root
        for level in range(depth):
            folder = folder / f"d{level:02}"
            folder.mkdir()
            (folder / "context.org").write_text("* Context\nBody.\n")
        query = f"needle d{depth - 1:02}"
    (folder / "needle.org").write_text("* Preview needle\nDirectory preview body.\n")
    return start, query


def rss(pid: int) -> dict[str, int]:
    wanted = {"VmRSS", "VmHWM"}
    return {
        line.split(":", 1)[0]: int(line.split()[1])
        for line in Path(f"/proc/{pid}/status").read_text().splitlines()
        if line.split(":", 1)[0] in wanted
    }


def tree_child_row(row: str) -> bool:
    return row[:1] in (" ", "›") and row[1:].lstrip().startswith(("├─", "└─"))


def root_row_index(rows: list[str], root_path: str, width: int) -> int | None:
    expected = root_path.rstrip("/") + "/"
    for index, row in enumerate(rows[:-1]):
        if len(row) < 3 or row[1] != " ":
            continue
        path_area, border, _preview = row[2:].partition("┌")
        visible_path = path_area.rstrip()
        clipped = bool(border) or wcswidth(row) == width
        if (visible_path and (visible_path == expected or
                clipped and expected.startswith(visible_path))
                and tree_child_row(rows[index + 1])):
            return index
    return None


def root_row_visible(rows: list[str], root_path: str, width: int) -> bool:
    return root_row_index(rows, root_path, width) is not None


def root_row_focused(rows: list[str], root_path: str, width: int) -> bool:
    index = root_row_index(rows, root_path, width)
    return index is not None and rows[index][0] == "›"


class RootRowPredicateTests(unittest.TestCase):
    prefix = "/home/tavis/.cache/peregrine/directory-"
    root = prefix + "check-fixture/wide"

    def test_root_stays_identifiable_when_slash_is_clipped(self) -> None:
        rows = [f"› {self.prefix}check-fixture/wide", " ├─ branch-00/", "Search:"]
        self.assertTrue(root_row_visible(rows, self.root, wcswidth(rows[0])))
        self.assertTrue(root_row_focused(rows, self.root, wcswidth(rows[0])))

    def test_root_stays_identifiable_when_basename_is_clipped(self) -> None:
        rows = [f"› {self.prefix}check-fixture", " ├─ branch-00/", "Search:"]
        self.assertTrue(root_row_visible(rows, self.root, wcswidth(rows[0])))
        self.assertTrue(root_row_focused(rows, self.root, wcswidth(rows[0])))

    def test_root_remains_identifiable_when_tree_clips_the_prefix(self) -> None:
        root = self.prefix + "check-fixture/wide"
        rows = ["󰉋 /home/tavis/.cache/peregrine/directory ┌─ preview",
                "›├─ branch-00/", "Search:"]
        self.assertTrue(root_row_visible(rows, root, wcswidth(rows[0])))
        self.assertFalse(root_row_focused(rows, root, wcswidth(rows[0])))

    def test_clipped_root_rejects_a_different_visible_path(self) -> None:
        root = self.prefix + "check-fixture/wide"
        rows = ["› /home/tavis/.cache/other/directory ┌─ preview",
                " ├─ branch-00/", "Search:"]
        self.assertFalse(root_row_visible(rows, root, wcswidth(rows[0])))

    def test_incomplete_root_without_clipping_is_rejected(self) -> None:
        rows = ["› /home/tavis", " ├─ branch-00/", "Search:"]
        self.assertFalse(root_row_visible(rows, self.root, 54))

    def test_selected_child_does_not_focus_the_root(self) -> None:
        rows = [f"󰉋 {self.prefix}check-fixture/wide", "›├─ branch-00/", "Search:"]
        self.assertTrue(root_row_visible(rows, self.root, wcswidth(rows[0])))
        self.assertFalse(root_row_focused(rows, self.root, wcswidth(rows[0])))

    def test_missing_root_is_not_visible(self) -> None:
        rows = ["›├─ branch-00/", " └─ branch-01/", "Search:"]
        self.assertFalse(root_row_visible(rows, self.root, wcswidth(rows[0])))

    def test_root_looking_preview_or_modeline_text_is_not_a_tree_root(self) -> None:
        rows = ["// preview", f"  {self.prefix}check-fixture/wide", "File: start.org"]
        self.assertFalse(root_row_visible(rows, self.root, wcswidth(rows[0])))

    def test_marker_on_another_row_does_not_focus_the_root(self) -> None:
        rows = [f"󰉋 {self.prefix}check-fixture/wide", " ├─ branch-00/", "›File: start.org"]
        self.assertTrue(root_row_visible(rows, self.root, wcswidth(rows[0])))
        self.assertFalse(root_row_focused(rows, self.root, wcswidth(rows[0])))


def exercise(binary: Path, start: Path, query: str, width: int, scratch: Path) -> dict:
    scratch.mkdir()
    view = Viewer(binary, [start], width, scratch)
    try:
        view.wait_text("Directory check origin.")
        began = time.monotonic()
        view.execute("directory-mode")
        view.wait_for(lambda screen: "Search:" in screen and any(branch in screen for branch in ("├", "└")),
                      "usable directory tree", timeout=20)
        initial_ms = (time.monotonic() - began) * 1000
        root_path = str(start.parent)

        def root_focused(screen: str) -> bool:
            return root_row_focused(view.rows(), root_path, view.width)

        view.wait_for(root_focused, "initial root focus")
        # Traverse beyond the viewport, then return to the first child.
        for mouse in (False, True):
            view.send(b"\x1b[B")
            view.wait_for(lambda screen: not root_focused(screen), "first child selection")
            # Finish observing the root-to-child preview layout before choosing
            # the mouse coordinate; narrow previews occupy the upper rows.
            view.settle(quiet=0.15)
            tree_row = next(row for row, line in enumerate(view.rows(), 1)
                            if "├" in line or "└" in line)
            down = f"\x1b[<65;2;{tree_row}M".encode() if mouse else b"\x1b[B"
            before = view.frames
            view.send(down * 50)
            view.wait_for(lambda screen: view.frames > before and not root_focused(screen),
                          "scroll away from root")
            before = view.frames
            up = f"\x1b[<64;2;{tree_row}M".encode() if mouse else b"\x1b[A"
            view.send(up * 100)
            view.wait_for(lambda screen: view.frames > before and
                          root_row_visible(view.rows(), root_path, view.width) and
                          not root_row_focused(view.rows(), root_path, view.width),
                          "root remains visible above first child")

        for clear in (b"\x15", b"\x7f" * len(query), b"\x01\x0b"):
            view.send(query.encode())
            view.wait_for(lambda screen: f"Search: {query}" in screen and
                          "Directory preview body." in screen, "query before clear")
            view.send(clear)
            view.wait_for(lambda screen: root_focused(screen) and
                          "Directory preview body." not in screen and "matches" not in screen,
                          "clear restores root with blank preview")
        began = time.monotonic()
        view.send(query.encode())
        view.wait_for(lambda screen: f"Search: {query}" in screen
                      and "1 matches" in screen and "needle.org" in screen,
                      "filtered directory tree")
        query_ms = (time.monotonic() - began) * 1000
        view.wait_text("Directory preview body.")
        preview_ms = (time.monotonic() - began) * 1000
        memory = rss(view.process.pid)

        # Clear, replace and accept without waiting for the new projection.
        view.send(b"\x15" + " ".join(reversed(query.split())).encode() + b"\r")
        view.wait_for(lambda screen: "Search:" not in screen
                      and "Directory preview body." in screen, "single-Enter open")
        view.send(b"q")
        reverse = " ".join(reversed(query.split()))
        view.wait_for(lambda screen: "Search:" not in screen
                      and "Directory check origin." in screen, "return skips directory")
        view.execute("directory-mode")
        view.wait_text("Search:")
        view.send(reverse.encode())
        view.wait_for(lambda screen: f"Search: {reverse}" in screen
                      and "Directory preview body." in screen, "fresh directory preview")
        view.resize(54 if width == 100 else 100,
                    lambda screen: f"Search: {reverse}" in screen
                    and "Directory preview body." in screen)
        view.resize(width, lambda screen: f"Search: {reverse}" in screen
                    and "Directory preview body." in screen)

        # Named document search commands reuse the live directory query.
        for command in ("isearch-forward", "isearch-backward", "consult-outline"):
            before = view.frames
            view.execute(command)
            view.wait_for(lambda screen: view.frames > before and "M-x:" not in screen
                          and f"Search: {reverse}" in screen
                          and "Directory preview body." in screen,
                          "single directory query")

        view.send(b"\x15")
        view.wait_for(lambda screen: "Search:" in screen and reverse not in screen,
                      "cleared query")
        # Both cancel keys close directly; buffer cycling cannot reopen the directory.
        for cancel, pending_query in ((b"\x1b", ""), (b"\x07", reverse)):
            if pending_query:
                view.send(pending_query.encode())
                view.wait_for(lambda screen: f"Search: {pending_query}" in screen
                              and "1 matches" in screen, "live query after return")
            began = time.monotonic()
            view.send(cancel)
            view.wait_for(lambda screen: "Search:" not in screen
                          and "Directory check origin." in screen,
                          "directory exit to origin")
            cancel_ms = (time.monotonic() - began) * 1000
            view.execute("next-buffer")
            view.wait_for(lambda screen: "Search:" not in screen,
                          "buffer cycling excludes closed directory")
            view.execute("directory-mode")
            view.wait_text("Search:")
        # A queued Enter must not replace a following cancel key.
        view.send(b"\x15" + reverse.encode() + b"\r\x07")
        view.wait_for(lambda screen: "Search:" not in screen
                      and "Directory check origin." in screen,
                      "cancel during pending acceptance")
        return {"initial_ms": initial_ms, "query_ms": query_ms,
                "preview_ms": preview_ms, "cancel_ms": cancel_ms, **memory}
    finally:
        view.close()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--files", type=int, default=6000)
    parser.add_argument("--depth", type=int, default=64)
    parser.add_argument("--rounds", type=int, default=3)
    args = parser.parse_args()
    if args.files < 30 or not 1 <= args.depth < 128 or args.rounds < 1:
        parser.error("need files >= 30, 1 <= depth < 128, rounds >= 1")
    cache = Path.home() / ".cache/peregrine"
    cache.mkdir(parents=True, exist_ok=True)
    report = {"binary": str(args.binary.resolve()), "files": args.files,
              "depth": args.depth, "observations": []}
    with tempfile.TemporaryDirectory(prefix="directory-check-", dir=cache) as temp:
        root = Path(temp)
        for kind in ("wide", "deep"):
            start, query = fixture(root / kind, kind, args.files, args.depth)
            for width in (100, 54):
                exercise(args.binary.resolve(), start, query, width, root / f"warm-{kind}-{width}")
                rows = [exercise(args.binary.resolve(), start, query, width,
                                 root / f"{kind}-{width}-{round_}")
                        for round_ in range(args.rounds)]
                report["observations"].append({"kind": kind, "width": width,
                    "samples": rows, "median": {key: statistics.median(row[key] for row in rows)
                                                 for key in rows[0]}})
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
