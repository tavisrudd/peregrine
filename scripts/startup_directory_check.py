#!/usr/bin/env python3
"""Check directory-mode startup and no-origin picker behavior on complete PTY frames.

Requires pyte. The checker sends launcher input once at the first Search frame,
then verifies discovery, acceptance, cancellation and return behavior at desktop
and phone widths. It does not measure startup latency.
"""
from __future__ import annotations

import argparse
from pathlib import Path
import tempfile
import time

from core_event_check import Viewer
from directory_root_toggle_check import palette_command, prompt_query


class StartupViewer(Viewer):
    def __init__(self, binary: Path, width: int, scratch: Path,
                 *, arguments: list[str] | None = None, cwd: Path | None = None):
        super().__init__(binary, [], width, scratch, arguments=arguments, cwd=cwd)
        self.first_frame = None

    def _read_frame(self, deadline: float) -> bool:
        complete = super()._read_frame(deadline)
        if complete and self.frames == 1:
            self.first_frame = self.text()
            assert "Search:" in self.first_frame, (
                "the first startup frame must expose the directory query\n" + self.first_frame)
            assert "Find file" not in self.first_frame and "*files*" not in self.first_frame, (
                "startup showed the legacy empty file picker\n" + self.first_frame)
        return complete


def contains(view: Viewer, *labels: str) -> bool:
    return all(any(label in row for row in view.rows()) for label in labels)


def lacks(view: Viewer, *labels: str) -> bool:
    return all(not any(label in row for row in view.rows()) for label in labels)


def wait_query(view: Viewer, query: str, description: str) -> None:
    view.wait_for(lambda _text: prompt_query(view) == query, description)


def wait_exit(view: Viewer, description: str, timeout: float = 8) -> None:
    deadline = time.monotonic() + timeout
    while view.process.poll() is None and time.monotonic() < deadline:
        view._read_frame(min(deadline, time.monotonic() + 0.1))
    assert view.process.poll() is not None, f"{description}: process remained alive\n{view.text()}"
    assert view.process.returncode == 0, (
        f"{description}: exit status {view.process.returncode}\n{view.pending.decode(errors='replace')}")


def assert_q_exits(view: Viewer, description: str) -> None:
    view.send(b"q")
    wait_exit(view, description)


def launch(binary: Path, width: int, scratch: Path, *, arguments: list[str] | None = None,
           cwd: Path | None = None) -> StartupViewer:
    scratch.mkdir(parents=True)
    return StartupViewer(binary, width, scratch, arguments=arguments, cwd=cwd)


def project_fixture(root: Path, filler_files: int = 0) -> tuple[Path, Path]:
    project = root / "project"
    (project / ".git").mkdir(parents=True)
    (project / ".gitignore").write_text("ignored/\n")
    nested = project / "nested"
    nested.mkdir()
    (project / "OUTSIDE.org").write_text("* Outside\nOUTSIDE_STARTUP_CONTENT\n")
    (nested / "INSIDE.org").write_text("* Inside\nINSIDE_STARTUP_CONTENT\n")
    (nested / "start.org").write_text("* Start\nSTARTUP_ORIGIN_CONTENT\n")
    ignored = project / "ignored"
    ignored.mkdir()
    (ignored / "IGNORED.org").write_text("* Ignored\nIGNORED_CONTENT\n")
    if filler_files:
        bulk = project / "bulk"
        bulk.mkdir()
        for index in range(filler_files):
            (bulk / f"filler-{index:05}.org").write_text(f"* Filler {index}\n")
    return project, nested


def wait_project_listing(view: Viewer, *, ignored: bool = True) -> None:
    view.wait_for(lambda text: "Search:" in text and contains(view, "OUTSIDE.org", "INSIDE.org"),
                  "project root listing")
    if ignored:
        assert lacks(view, "IGNORED.org"), view.text()


def exercise_no_arguments(binary: Path, project: Path, nested: Path,
                          width: int, scratch: Path) -> None:
    view = launch(binary, width, scratch, arguments=[], cwd=nested)
    try:
        view.wait_text("Search:")
        wait_project_listing(view)
        assert "*files*" not in view.text(), view.text()

        # C-x C-f uses the existing directory root toggle and resets its query.
        view.send(b"INSIDE")
        wait_query(view, "INSIDE", "launcher query before root toggle")
        view.wait_text("INSIDE_STARTUP_CONTENT")
        view.send(b"\x18\x06")
        view.wait_for(lambda text: prompt_query(view) == "" and "INSIDE.org" in text
                      and "OUTSIDE.org" not in text, "default file key toggles to invocation")
        view.send(b"\x1b.")
        wait_project_listing(view)

        # The legacy picker is still available explicitly from the launcher.
        view.send(b"INSIDE")
        wait_query(view, "INSIDE", "launcher query before named file picker")
        palette_command(view, "find-project-file", True, execute=True)
        view.wait_text("Find file")
        view.send(b"\x07")
        view.wait_for(lambda text: "Find file" not in text and prompt_query(view) == "INSIDE",
                      "cancel named find-file overlay back to retained directory query")
        assert "*files*" not in view.text(), view.text()

        # A startup launcher has no invoking source window to split against.
        view.send(b"\x1bx")
        view.wait_text("M-x:")
        query = "/split-window-right$/"
        view.send(query.encode())
        view.wait_for(lambda text: any("M-x:" in row and query in row and "0/0" in row
                                      for row in text.splitlines()),
                      "split-window-right unavailable without an origin window")
        view.send(b"\x07")
        view.wait_for(lambda text: "M-x:" not in text and "Search:" in text,
                      "close split command palette")
    finally:
        view.close()
    print(f"directory startup {width}x30: no-args root, prompt, overlay and split gate passed")


def exercise_arguments(binary: Path, project: Path, nested: Path,
                       width: int, scratch: Path) -> None:
    relative = project / "relative-target"
    relative.mkdir(exist_ok=True)
    (relative / "RELATIVE_STARTUP_MARK").write_text("relative\n")
    absolute = scratch.parent / f"absolute-target-{width}"
    absolute.mkdir()
    (absolute / "ABSOLUTE_STARTUP_MARK").write_text("absolute\n")
    empty = scratch.parent / f"empty-target-{width}"
    empty.mkdir()
    view = launch(binary, width, scratch / "relative-view",
                  arguments=["../relative-target"], cwd=nested)
    with view:
        view.wait_text("Search:")
        view.wait_text("RELATIVE_STARTUP_MARK")
        assert lacks(view, "OUTSIDE.org", "INSIDE.org"), view.text()
        view.send(b"\x1b.")
        view.wait_text("start.org")
        assert contains(view, "INSIDE.org", "start.org"), view.text()
        assert lacks(view, "OUTSIDE.org"), view.text()
        view.send(b"\x1b.")
        wait_project_listing(view)

    view = launch(binary, width, scratch / "absolute-view",
                  arguments=[str(absolute)], cwd=nested)
    with view:
        view.wait_text("Search:")
        view.wait_text("ABSOLUTE_STARTUP_MARK")
        assert lacks(view, "OUTSIDE.org", "INSIDE.org"), view.text()

    view = launch(binary, width, scratch / "empty-view", arguments=[str(empty)], cwd=nested)
    with view:
        view.wait_text("Search:")
        assert " matches" not in view.text(), view.text()
        view.send(b"__absent__")
        view.wait_for(lambda text: "0 matches" in text,
                      "empty explicit directory query")
        assert "Search:" in view.text(), view.text()
    print(f"directory startup {width}x30: relative, absolute and empty directories passed")


def exercise_cancel(binary: Path, nested: Path, width: int, scratch: Path,
                    cancel: bytes) -> None:
    view = launch(binary, width, scratch, arguments=[], cwd=nested)
    try:
        view.wait_text("Search:")
        view.send(b"q")
        wait_query(view, "q", "q remains launcher query text")
        assert view.process.poll() is None, "q unexpectedly quit the no-origin launcher"
        view.send(cancel)
        wait_exit(view, "cancel no-origin launcher")
    finally:
        view.close()


def exercise_early_acceptance(binary: Path, nested: Path, width: int,
                              scratch: Path) -> None:
    view = launch(binary, width, scratch, arguments=[], cwd=nested)
    try:
        view.wait_text("Search:")
        # Input starts only after the terminal has presented the live prompt;
        # admission tests cover a held query/Enter before scan completion.
        view.send(b"OUTSIDE\r")
        view.wait_for(lambda text: "Search:" not in text and "OUTSIDE_STARTUP_CONTENT" in text,
                      "query and Enter accept the directory result")
        assert "*files*" not in view.text(), view.text()

        # The accepted file becomes the useful source for later navigation.
        view.send(b"xd")
        wait_project_listing(view)
        view.send(b"\x07")
        view.wait_for(lambda text: "Search:" not in text
                      and "OUTSIDE_STARTUP_CONTENT" in text,
                      "directory cancellation returns to accepted file")
        assert_q_exits(view, "q exits after accepted file owns launcher")
    finally:
        view.close()
    print(f"directory startup {width}x30: query, acceptance and root history passed")


def exercise_pre_admission_paste(binary: Path, nested: Path, width: int,
                                 scratch: Path) -> None:
    view = launch(binary, width, scratch, arguments=[], cwd=nested)
    try:
        view.wait_text("Search:")
        # Use a terminal paste event after the initial prompt is live, then
        # accept it as the separate Enter event.
        view.send(b"\x1b[200~OUTSIDE\x1b[201~")
        wait_query(view, "OUTSIDE", "pasted launcher query")
        view.wait_text("OUTSIDE_STARTUP_CONTENT")
        view.send(b"\r")
        view.wait_for(lambda text: "Search:" not in text
                      and "OUTSIDE_STARTUP_CONTENT" in text,
                      "Enter accepts the pasted directory query")
        assert_q_exits(view, "q exits after pasted-query acceptance")
    finally:
        view.close()
    print(f"directory startup {width}x30: paste and acceptance passed")


def exercise_picker_preview_click(binary: Path, nested: Path,
                                  width: int, scratch: Path) -> None:
    view = launch(binary, width, scratch, arguments=[], cwd=nested)
    try:
        view.wait_text("Search:")
        wait_project_listing(view)
        palette_command(view, "find-project-file", True, execute=True)
        view.wait_text("Find file")
        view.send(b"OUTSIDE")
        view.wait_for(lambda text: "Find file" in text and "OUTSIDE_STARTUP_CONTENT" in text,
                      "find-file overlay preview")
        view.click("OUTSIDE_STARTUP_CONTENT")
        view.wait_for(lambda text: "Find file" not in text and "Search:" not in text
                      and "OUTSIDE_STARTUP_CONTENT" in text,
                      "click accepts the find-file preview")
        assert_q_exits(view, "q exits after find-file click accepts startup launcher")
    finally:
        view.close()

    # The launch directory's auxiliary preview uses the same open path.
    view = launch(binary, width, scratch / "auxiliary", arguments=[], cwd=nested)
    try:
        view.wait_text("Search:")
        view.send(b"INSIDE")
        wait_query(view, "INSIDE", "auxiliary preview query")
        view.wait_text("INSIDE_STARTUP_CONTENT")
        view.click("INSIDE_STARTUP_CONTENT")
        view.wait_for(lambda text: "Search:" not in text
                      and "INSIDE_STARTUP_CONTENT" in text,
                      "click accepts the directory auxiliary preview")
        assert_q_exits(view, "q exits after auxiliary click accepts startup launcher")
    finally:
        view.close()
    print(f"directory startup {width}x30: picker and auxiliary preview clicks passed")


def exercise_source_xd(binary: Path, start: Path, width: int, scratch: Path) -> None:
    scratch.mkdir(parents=True)
    view = Viewer(binary, [start], width, scratch)
    try:
        view.wait_text("STARTUP_ORIGIN_CONTENT")
        view.send(b"xd")
        view.wait_text("Search:")
        view.send(b"\x1b[200~start\x1b[201~")
        wait_query(view, "start", "pasted query in ordinary x d")
        view.send(b"\x07")
        view.wait_for(lambda text: "Search:" not in text
                      and "STARTUP_ORIGIN_CONTENT" in text,
                      "ordinary x d cancel restores source")
    finally:
        view.close()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/org-view"))
    args = parser.parse_args()
    cache = Path.home() / ".cache/org-view/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="startup-directory-", dir=cache) as temporary:
        root = Path(temporary)
        project, nested = project_fixture(root, filler_files=600)
        for width in (100, 54):
            exercise_no_arguments(args.binary.resolve(), project, nested, width,
                                  root / f"noargs-{width}")
            exercise_arguments(args.binary.resolve(), project, nested, width,
                               root / f"arguments-{width}")
            exercise_cancel(args.binary.resolve(), nested, width,
                            root / f"cancel-escape-{width}", b"\x1b")
            exercise_cancel(args.binary.resolve(), nested, width,
                            root / f"cancel-c-g-{width}", b"\x07")
            exercise_early_acceptance(args.binary.resolve(), nested, width,
                                      root / f"accept-{width}")
            exercise_pre_admission_paste(args.binary.resolve(), nested, width,
                                         root / f"paste-{width}")
            exercise_picker_preview_click(args.binary.resolve(), nested, width,
                                          root / f"preview-click-{width}")
            exercise_source_xd(args.binary.resolve(), nested / "start.org", width,
                               root / f"source-xd-{width}")


if __name__ == "__main__":
    main()
