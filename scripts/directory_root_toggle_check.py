#!/usr/bin/env python3
"""Check directory-mode root toggles against file-picker root behavior.

Completed PTY frames verify endpoint toggles, return from directory zoom,
query/cursor preservation, command availability and source restoration at
desktop and phone widths.
"""
from __future__ import annotations

import argparse
import os
import re
from pathlib import Path
import shutil
import tempfile
import time
from unittest.mock import patch

from wcwidth import wcswidth

from core_event_check import Viewer


TOGGLE_ROOT = b"\x1b."


def listing_has(view: Viewer, label: str) -> bool:
    return any(label in row for row in view.rows())


def prompt_query(view: Viewer, label: str = "Search:") -> str | None:
    state = prompt_state(view, label)
    return None if state is None else state[0]


def prompt_state(view: Viewer, label: str = "Search:") -> tuple[str, int | None] | None:
    """Read the whole query independently of its editing cursor."""
    for row_index, row in enumerate(view.rows()):
        start = row.find(label)
        if start < 0:
            continue
        query_start = start + len(label) + 1
        # The query cursor is a painted face, not the hardware terminal cursor.
        # Inspect its distinct background cell in the completed frame.
        cursor = next((column - query_start for column in range(query_start, view.width)
                       if view.screen.buffer[row_index][column].bg != view.screen.default_char.bg),
                      None)
        query = row[query_start:]
        # Match counts and the scan notice share the echo row with the query.
        # Do not strip text under or before the cursor as a status suffix.
        status = re.search(r"\s{2,}(?:\d+ matches(?: · .*)?|Limited scan)$", query)
        if status is None and wcswidth(row) == view.width:
            clipped = re.search(r"\s{2,}\d+ (m[a-z]*)$", query)
            if clipped and "matches".startswith(clipped.group(1)):
                status = clipped
        if status and (digit := re.search(r"\d", status.group())):
            column = query_start + wcswidth(query[:status.start() + digit.start()])
            if view.screen.buffer[row_index][column].fg == view.screen.default_char.fg:
                status = None
        if status and (cursor is None or cursor <= wcswidth(query[:status.start()])):
            query = query[:status.start()]
        return query.strip(), cursor
    return None


def project_root_focused(view: Viewer) -> bool:
    # The root is the first body row when the tree viewport has been restored.
    return any(row_index == 0 and row.lstrip().startswith("›")
               for row_index, row in enumerate(view.rows()))


def blank_preview(view: Viewer) -> bool:
    return not any(marker in view.text() for marker in (
        "INSIDE_CONTENT_MARK", "OUTSIDE_CONTENT_MARK", "CHILD_CONTENT_MARK",
        "DEEP_CONTENT_MARK"))


def wait_query(view: Viewer, query: str, description: str) -> None:
    view.wait_for(lambda _text: prompt_query(view) == query, description)


def palette_command(view: Viewer, command: str, available: bool, *, execute: bool = False) -> None:
    view.send(b"\x1bx")
    view.wait_text("M-x:")
    query = f"/{command}$/"
    view.send(query.encode())
    count = "1/1" if available else "0/0"
    view.wait_for(lambda text: any(count in row and "M-x:" in row and query in row
                                  for row in text.splitlines()),
                  f"{command} available={available}")
    view.send(b"\r" if execute else b"\x07")
    view.wait_for(lambda text: "M-x:" not in text, "close command palette")


def exercise_project(binary: Path, project: Path, width: int, scratch: Path,
                     toggle_root: bytes = TOGGLE_ROOT) -> None:
    scratch.mkdir()
    start = project / "nested" / "start.org"
    with Viewer(binary, [start], width, scratch) as view:
        view.wait_text("ROOT_TOGGLE_ORIGIN")
        palette_command(view, "directory-search-toggle-root", False)

        view.send(b"xd")
        view.wait_for(lambda text: "Search:" in text and listing_has(view, "OUTSIDE.org")
                      and listing_has(view, "INSIDE.org"), "project-root directory view")
        palette_command(view, "directory-search-toggle-root", True)

        # A normal query is discarded when the remembered nested directory is selected.
        view.send(b"OUTSIDE")
        wait_query(view, "OUTSIDE", "project query")
        view.wait_text("OUTSIDE.org")
        view.send(toggle_root)
        view.wait_for(lambda _text: prompt_query(view) == ""
                      and listing_has(view, "INSIDE.org")
                      and not listing_has(view, "OUTSIDE.org"), "toggle to invocation directory")

        # Content-query state is also replaced when the root changes.
        view.send(b"INSIDE # INSIDE_CONTENT_MARK")
        wait_query(view, "INSIDE # INSIDE_CONTENT_MARK", "content query")
        view.wait_text("INSIDE_CONTENT_MARK")
        view.send(toggle_root)
        view.wait_for(lambda _text: prompt_query(view) == ""
                      and listing_has(view, "OUTSIDE.org")
                      and listing_has(view, "INSIDE.org"), "content query reset at project root")

        # Enter zooms the same controller; M-. restores the project root.
        view.send(b"child")
        wait_query(view, "child", "child-directory query")
        view.wait_text("child/")
        view.send(b"\r")
        view.wait_for(lambda text: "Search:" in text and listing_has(view, "CHILD.org")
                      and "Search: child" not in text, "enter child directory")
        view.send(toggle_root)
        view.wait_for(lambda _text: prompt_query(view) == ""
                      and listing_has(view, "OUTSIDE.org")
                      and project_root_focused(view) and blank_preview(view),
                      "child zoom returns to focused project root")

        # The command overlay must neither replace nor discard the live query owner.
        view.send(b"INSIDE")
        wait_query(view, "INSIDE", "directory query before M-x")
        palette_command(view, "directory-search-toggle-root", True)
        wait_query(view, "INSIDE", "directory query restored after M-x")

        view.send(b"\x07")
        view.wait_for(lambda text: "Search:" not in text and "ROOT_TOGGLE_ORIGIN" in text,
                      "directory cancellation returns to source")

        # Opening from the project root still returns to the invoking source.
        view.send(b"xd")
        view.wait_text("Search:")
        view.send(b"OUTSIDE")
        wait_query(view, "OUTSIDE", "file acceptance query")
        view.wait_text("OUTSIDE.org")
        view.send(b"\r")
        view.wait_text("OUTSIDE_CONTENT_MARK")
        view.wait_for(lambda text: "Search:" not in text and "OUTSIDE_CONTENT_MARK" in text,
                      "file acceptance closes directory mode")
        view.send(b"q")
        view.wait_for(lambda text: "ROOT_TOGGLE_ORIGIN" in text and "Search:" not in text,
                      "opened file returns to invoking source")

        # Ordinary x f now opens the same directory source.
        view.send(b"xf")
        view.wait_text("Search:")
        view.wait_text("OUTSIDE.org")
        view.send(toggle_root)
        view.wait_for(lambda text: "Search:" in text and "INSIDE.org" in text
                      and "OUTSIDE.org" not in text, "default file key toggles invocation root")
        view.send(b"\x07")
        view.wait_for(lambda text: "Search:" not in text and "ROOT_TOGGLE_ORIGIN" in text,
                      "default file key cancellation restores source")

        # The named legacy picker retains its endpoint policy.
        palette_command(view, "find-project-file", True, execute=True)
        view.wait_text("Find file")
        view.wait_text("OUTSIDE.org")
        view.send(TOGGLE_ROOT)
        view.wait_for(lambda text: "Find file" in text and "INSIDE.org" in text
                      and "OUTSIDE.org" not in text, "named file picker toggles to invocation directory")
        view.send(TOGGLE_ROOT)
        view.wait_for(lambda text: "Find file" in text and "OUTSIDE.org" in text,
                      "named file picker toggles back to project root")
        view.send(b"\x07")
        view.wait_for(lambda text: "Find file" not in text and "ROOT_TOGGLE_ORIGIN" in text,
                      "named file picker cancel restores source")
        print(f"directory root toggle {width}x30: roots, reset, M-x and return passed")


def exercise_zoom_return(binary: Path, project: Path, start: Path, width: int,
                         scratch: Path, toggle_root: bytes = TOGGLE_ROOT) -> None:
    scratch.mkdir()
    with Viewer(binary, [start], width, scratch) as view:
        view.wait_text("ROOT_TOGGLE_ORIGIN")
        view.send(b"xd")
        view.wait_text("Search:")
        for depth, query in ((1, ""), (2, "NO_MATCH")):
            view.send(b"child")
            wait_query(view, "child", "child query before Enter")
            view.send(b"\r")
            view.wait_for(lambda _text: prompt_query(view) == ""
                          and listing_has(view, "CHILD.org")
                         , "zoom into child")
            if depth == 2:
                view.send(b"deep")
                wait_query(view, "deep", "deep query before Enter")
                view.send(b"\r")
                view.wait_for(lambda _text: prompt_query(view) == ""
                              and listing_has(view, "DEEP.org")
                             , "zoom two levels")
                view.send(query.encode() + b"\x02\x02")
                view.wait_for(lambda _text: prompt_state(view) == (query, len(query) - 2),
                              "nonmatching query with middle editing cursor")
            else:
                # Start from a file preview, then clear the query before returning.
                view.send(b"CHILD")
                view.wait_text("CHILD_CONTENT_MARK")
                view.send(b"\x15")
                wait_query(view, "", "empty query before zoom return")
            before = prompt_state(view)
            view.send(toggle_root)
            view.wait_for(lambda _text: prompt_state(view) == before
                          and project_root_focused(view) and blank_preview(view),
                          f"depth {depth} returns to root preserving {before!r}")
            if query:
                # Inserting at the retained cursor proves query editing stayed owned.
                view.send(b"X")
                expected = query[:-2] + "X" + query[-2:]
                view.wait_for(lambda _text: prompt_state(view) == (expected, len(query) - 1),
                              "editing cursor preserved after project return")
                view.send(b"\x15")
                wait_query(view, "", "clear retained query")
        view.send(b"\x07")
        view.wait_for(lambda text: "Search:" not in text and "ROOT_TOGGLE_ORIGIN" in text,
                      "zoom return keeps invoking source")
        print(f"directory zoom return {width}x30 from {start.parent.name}: root, preview, query and cursor passed")


def exercise_pending_acceptance(binary: Path, project: Path, width: int,
                                scratch: Path, toggle_root: bytes = TOGGLE_ROOT) -> None:
    """Hold the content prefilter while Enter and root toggle arrive in order."""
    scratch.mkdir()
    wrapper_dir = scratch / "rg-wrapper"
    wrapper_dir.mkdir()
    real_rg = shutil.which("rg")
    if real_rg is None:
        raise RuntimeError("directory root toggle check needs ripgrep")
    hold = scratch / "hold-content-rg"
    started = scratch / "content-rg-started"
    hold.touch()
    wrapper = wrapper_dir / "rg"
    wrapper.write_text(
        "#!/bin/sh\n"
        "case \"$*\" in\n"
        "  *--files-with-matches*)\n"
        "    printf '%s\\n' \"$$\" > \"$PERE_RG_STARTED\"\n"
        "    while [ -e \"$PERE_RG_HOLD\" ]; do sleep 0.02; done\n"
        "    ;;\n"
        "esac\n"
        "\"$PERE_RG_REAL\" \"$@\"\n"
        "status=$?\n"
        ": > \"$PERE_RG_FINISHED\"\n"
        "exit \"$status\"\n")
    wrapper.chmod(0o755)
    environment = {
        "PATH": f"{wrapper_dir}{os.pathsep}{os.environ.get('PATH', '')}",
        "PERE_RG_REAL": real_rg,
        "PERE_RG_HOLD": str(hold),
        "PERE_RG_STARTED": str(started),
        "PERE_RG_FINISHED": str(scratch / "content-rg-finished"),
    }
    with patch.dict(os.environ, environment):
        view = Viewer(binary, [project / "nested" / "start.org"], width, scratch)
    try:
        view.wait_text("ROOT_TOGGLE_ORIGIN")
        view.send(b"xd")
        view.wait_text("Search:")
        query = "INSIDE # INSIDE_CONTENT_MARK"
        view.send(query.encode())
        wait_query(view, query, "pending content query")

        deadline = time.monotonic() + 8
        while not started.exists() and time.monotonic() < deadline:
            view._read_frame(min(deadline, time.monotonic() + 0.1))
        assert started.exists(), f"content rg was not held\n{view.text()}"

        # Keep the scan blocked until both ordered input events have been sent.
        view.send(b"\r" + toggle_root)
        view.wait_for(lambda _text: prompt_query(view) == ""
                      and listing_has(view, "INSIDE.org")
                      and not listing_has(view, "OUTSIDE.org"),
                      "root change wins over pending acceptance")
        rg_pid = int(started.read_text())
        before_release = view.frames
        hold.unlink(missing_ok=True)
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            try:
                os.kill(rg_pid, 0)
            except ProcessLookupError:
                break
            view._read_frame(min(deadline, time.monotonic() + 0.1))
        else:
            raise AssertionError(f"held content rg did not finish\n{view.text()}")
        # Cancelled work need not produce a new frame. A harmless editing key
        # asks the retained query owner to draw after the old child has stopped.
        view.send(b"\x02")
        view.wait_for(lambda text: view.frames > before_release and prompt_query(view) == ""
                      and listing_has(view, "INSIDE.org")
                      and not listing_has(view, "OUTSIDE.org"),
                      "released stale scan does not accept old selection")
        print(f"directory pending acceptance {width}x30: reroot supersedes Enter")
    finally:
        hold.unlink(missing_ok=True)
        view.close()


def exercise_pending_zoom(binary: Path, start: Path, width: int, scratch: Path,
                          toggle_root: bytes = TOGGLE_ROOT) -> None:
    """Queue root return immediately behind a ready directory Enter."""
    scratch.mkdir()
    with Viewer(binary, [start], width, scratch) as view:
        view.wait_text("ROOT_TOGGLE_ORIGIN")
        view.send(b"xd")
        view.wait_text("Search:")
        view.send(b"child")
        view.wait_for(lambda _text: prompt_query(view) == "child"
                      and any(row.lstrip().startswith("›") and "child/" in row
                              for row in view.rows()), "ready directory target")
        view.send(b"\r" + toggle_root)
        # Until Enter's replacement is admitted, the visible query remains
        # "child". The immediate return preserves that same query and cursor.
        view.wait_for(lambda _text: prompt_state(view) == ("child", len("child"))
                      and project_root_focused(view)
                      and blank_preview(view), "immediate Enter/root-return reaches project")
        print(f"directory pending zoom {width}x30 from {start.parent.name}: ordered root return passed")


def exercise_error(binary: Path, start: Path, width: int, scratch: Path,
                   expected: str, toggle_root: bytes = TOGGLE_ROOT) -> None:
    scratch.mkdir()
    with Viewer(binary, [start], width, scratch) as view:
        view.wait_text("ROOT_TOGGLE_ORIGIN")
        view.send(b"xd")
        view.wait_text("Search:")
        before = view.frames
        view.send(toggle_root)
        view.wait_for(lambda text: view.frames > before and expected in text,
                      f"directory root error {expected}")
        view.send(b"\x07")
        view.wait_text("ROOT_TOGGLE_ORIGIN")
        palette_command(view, "find-project-file", True, execute=True)
        view.wait_text("Find file")
        before = view.frames
        view.send(TOGGLE_ROOT)
        view.wait_for(lambda text: view.frames > before and expected in text,
                      f"file-picker root error {expected}")
        view.send(b"\x07")
        view.wait_for(lambda text: "Find file" not in text and "ROOT_TOGGLE_ORIGIN" in text,
                      "file-picker cancel after root error")


def fixture(root: Path) -> tuple[Path, Path, Path]:
    project = root / "project"
    (project / ".git").mkdir(parents=True)
    nested = project / "nested"
    child = nested / "child"
    deep = child / "deep"
    deep.mkdir(parents=True)
    (project / "OUTSIDE.org").write_text("* Outside\nOUTSIDE_CONTENT_MARK\n")
    (nested / "INSIDE.org").write_text("* Inside\nINSIDE_CONTENT_MARK\n")
    (child / "CHILD.org").write_text("* Child\nCHILD_CONTENT_MARK\n")
    (deep / "DEEP.org").write_text("* Deep\nDEEP_CONTENT_MARK\n")
    start = nested / "start.org"
    start.write_text("* Start\nROOT_TOGGLE_ORIGIN\n")
    equal = project / "equal.org"
    equal.write_text("* Equal\nROOT_TOGGLE_ORIGIN\n")
    no_project = root / "no-project"
    no_project.mkdir()
    no_project_start = no_project / "start.org"
    no_project_start.write_text("* No project\nROOT_TOGGLE_ORIGIN\n")
    return project, equal, no_project_start


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/pere"))
    parser.add_argument("--toggle-key", choices=("meta-dot", "control-x-control-f"),
                        default="meta-dot")
    args = parser.parse_args()
    toggle_root = TOGGLE_ROOT if args.toggle_key == "meta-dot" else b"\x18\x06"
    cache = Path.home() / ".cache/peregrine/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="directory-root-toggle-", dir=cache) as temporary:
        root = Path(temporary)
        project, equal, no_project = fixture(root)
        binary = args.binary.resolve()
        for width in (100, 54):
            exercise_project(binary, project, width, root / f"project-{width}", toggle_root)
            exercise_zoom_return(binary, project, project / "nested" / "start.org", width,
                                 root / f"zoom-nested-{width}", toggle_root)
            exercise_zoom_return(binary, project, equal, width, root / f"zoom-equal-{width}", toggle_root)
            exercise_pending_acceptance(binary, project, width,
                                        root / f"pending-{width}", toggle_root)
            exercise_pending_zoom(binary, project / "nested" / "start.org", width,
                                  root / f"pending-zoom-nested-{width}", toggle_root)
            exercise_pending_zoom(binary, equal, width, root / f"pending-zoom-equal-{width}", toggle_root)
            exercise_error(binary, equal, width, root / f"equal-{width}",
                           "The project root is this directory", toggle_root)
            exercise_error(binary, no_project, width, root / f"no-project-{width}",
                           "No project root above this directory", toggle_root)


if __name__ == "__main__":
    main()
