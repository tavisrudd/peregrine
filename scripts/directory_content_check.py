#!/usr/bin/env python3
"""Exercise directory content search through completed real event-loop frames.

Requires pyte. This supplements code regressions and tmux screenshot review.
"""
from __future__ import annotations

import argparse
from pathlib import Path
import re
import tempfile
import unittest

from wcwidth import wcswidth

from core_event_check import Viewer
from picker_preview_pointer_check import wheel


def preview_has(view: Viewer, label: str) -> bool:
    return any(label in row and "alpha.rs" not in row and "bravo.rs" not in row
               for row in view.rows())


def preview_match_style(view: Viewer, label: str, term: str = "needle") -> tuple[str, str] | None:
    for row, text in enumerate(view.rows()):
        if label in text and term in text and "probe." not in text:
            column = text.rfind(term, 0, text.index(label))
            if column < 0:
                continue
            cell = view.screen.buffer[row][column]
            return cell.fg, cell.bg
    return None


def content_above(view: Viewer, marker: str = "HIT_ALPHA") -> bool:
    lines = view.rows()
    preview = next((row for row, line in enumerate(lines)
                    if marker in line and ".rs" not in line), None)
    result = next((row for row, line in enumerate(lines)
                   if "alpha.rs" in line and ("├" in line or "└" in line)), None)
    return preview is not None and result is not None and preview < result


def status_tail_for_query(view: Viewer, query: str) -> str | None:
    status = view.rows()[-1]
    prompt = f"Search: {query}"
    if not status.startswith(prompt):
        return None
    suffix = status[len(prompt):]
    if suffix and not suffix[0].isspace():
        return None
    return suffix


def long_query_ready(view: Viewer, query: str, result_names: tuple[str, ...],
                     selected_name: str, preview_marker: str) -> bool:
    rows = view.rows()
    status_tail = status_tail_for_query(view, query)
    if status_tail is None:
        return False
    count = re.search(r"(?:^|\s)(\d+) matches\b", status_tail)
    if count is None or int(count.group(1)) != len(result_names):
        return False
    actual_names = tuple(
        match.group(1)
        for row in rows
        if ("├" in row or "└" in row)
        for match in [re.search(r"([\w.-]+\.(?:org|md|rs))\b", row)]
        if match is not None
    )
    if actual_names != result_names:
        return False
    selected = next((row for row in rows if row.lstrip().startswith("›")), "")
    return selected_name in selected and preview_has(view, preview_marker)


def status_label_matches(view: Viewer, status_tail: str, label: str) -> bool:
    if " · " not in status_tail:
        return False
    visible = status_tail.rsplit(" · ", 1)[-1]
    return (visible == label or
            len(visible) >= 3 and label.startswith(visible)
            and wcswidth(view.rows()[-1]) == view.width)


def short_scope_ready(view: Viewer, query: str, count: int, scope: str) -> bool:
    status_tail = status_tail_for_query(view, query)
    if status_tail is None:
        return False
    match = re.search(r"(?:^|\s)(\d+) matches\b", status_tail)
    if match is None or int(match.group(1)) != count:
        return False
    return status_label_matches(view, status_tail, scope)


class LongQueryReadinessTests(unittest.TestCase):
    class Frame:
        width = 54

        def __init__(self, rows: list[str]) -> None:
            self._rows = rows

        def rows(self) -> list[str]:
            return self._rows

    def frame(self) -> LongQueryReadinessTests.Frame:
        return self.Frame([
            "// alpha beta HIT_ALPHA",
            "›├─ alpha.rs 2 // alpha beta HIT_ALPHA",
            " └─ bravo.rs 2 // alpha beta HIT_BRAVO",
            "Search: # alpha beta !excluded  2 matches · li",
        ])

    def ready(self, frame: LongQueryReadinessTests.Frame) -> bool:
        return long_query_ready(
            frame, "# alpha beta !excluded", ("alpha.rs", "bravo.rs"),
            "alpha.rs", "HIT_ALPHA")

    def test_clipped_scope_suffix_keeps_a_valid_phone_frame_ready(self) -> None:
        frame = self.frame()
        self.assertEqual(frame.width, 54)
        self.assertLessEqual(len(frame.rows()[-1]), frame.width)
        self.assertTrue(self.ready(frame))

    def test_short_scope_accepts_a_label_clipped_at_the_screen_edge(self) -> None:
        frame = self.frame()
        frame.rows()[-1] = "Search: # al b          3 matches · limited scan · lin"
        self.assertEqual(len(frame.rows()[-1]), frame.width)
        self.assertTrue(short_scope_ready(frame, "# al b", 3, "line content"))
        self.assertFalse(short_scope_ready(frame, "# al b", 3, "whole-file content"))
        self.assertFalse(short_scope_ready(frame, "# al b", 4, "line content"))

    def test_short_scope_rejects_a_truncated_label_before_the_edge(self) -> None:
        frame = self.frame()
        frame.rows()[-1] = "Search: # al b  3 matches · lin"
        self.assertFalse(short_scope_ready(frame, "# al b", 3, "line content"))

    def test_truncated_scan_status_cannot_impersonate_line_scope(self) -> None:
        frame = self.frame()
        frame.rows()[-1] = "Search: # al b  3 matches".ljust(49) + " · li"
        self.assertEqual(len(frame.rows()[-1]), frame.width)
        self.assertFalse(short_scope_ready(frame, "# al b", 3, "line content"))

    def test_pending_query_label_must_match_the_visible_status(self) -> None:
        frame = self.frame()
        frame.rows()[-1] = "Search: src #          3 matches · limited scan · ente"
        tail = status_tail_for_query(frame, "src #")
        self.assertIsNotNone(tail)
        self.assertTrue(status_label_matches(frame, tail, "enter content query"))
        self.assertFalse(status_label_matches(frame, tail, "line content"))
        self.assertIsNone(status_tail_for_query(frame, "src # other"))

    def test_wrong_count_is_rejected(self) -> None:
        frame = self.frame()
        frame.rows()[-1] = "Search: # alpha beta !excluded  3 matches · li"
        self.assertFalse(self.ready(frame))

    def test_document_text_cannot_supply_the_status_count(self) -> None:
        frame = self.frame()
        frame.rows()[0] = "// document text mentions 2 matches and HIT_ALPHA"
        frame.rows()[-1] = "Search: # alpha beta !excluded  no status count · li"
        self.assertFalse(self.ready(frame))

    def test_wrong_query_is_rejected(self) -> None:
        frame = self.frame()
        frame.rows()[-1] = "Search: # alpha beta !excludedx  2 matches · li"
        self.assertFalse(self.ready(frame))

    def test_missing_result_is_rejected(self) -> None:
        frame = self.frame()
        frame.rows().pop(2)
        self.assertFalse(self.ready(frame))

    def test_wrong_selected_preview_is_rejected(self) -> None:
        frame = self.frame()
        frame.rows()[0] = "// alpha beta HIT_BRAVO"
        self.assertFalse(self.ready(frame))


def exercise(binary: Path, root: Path, width: int, scratch: Path) -> None:
    scratch.mkdir()
    view = Viewer(binary, [root / "start.org"], width, scratch)
    try:
        view.wait_text("Origin body.")
        view.send(b"xd")
        view.wait_text("Search:")
        view.send(b"alpha.rs")
        view.wait_for(lambda screen: "HIT_ALPHA" in screen, "path-only preview")
        assert content_above(view) == (width < 80), view.text()
        view.send(b"\x15# alpha beta !excluded")
        view.wait_for(
            lambda _screen: long_query_ready(
                view, "# alpha beta !excluded", ("alpha.rs", "bravo.rs"),
                "alpha.rs", "HIT_ALPHA"),
            "line results and matching preview")
        view.wait_for(lambda screen: content_above(view), "content preview above results")
        assert "split.rs" not in view.text(), view.text()
        view.click("bravo.rs")
        view.wait_for(lambda screen: preview_has(view, "HIT_BRAVO"), "HIT_BRAVO preview")
        view.send(b"\x12")
        view.wait_for(lambda screen: preview_has(view, "HIT_ALPHA"), "HIT_ALPHA preview")
        view.send(b"\x13")
        view.wait_for(lambda screen: preview_has(view, "HIT_BRAVO"), "HIT_BRAVO preview")
        view.send(b"\x12")
        view.wait_for(lambda screen: preview_has(view, "HIT_ALPHA"), "HIT_ALPHA preview")
        view.send(b"\x1bs")
        view.wait_for(
            lambda _screen: long_query_ready(
                view, "# alpha beta !excluded", ("split.rs", "alpha.rs", "bravo.rs"),
                "alpha.rs", "HIT_ALPHA"),
            "whole-file results and matching preview")
        view.send(b"\x1bs")
        view.wait_for(
            lambda _screen: long_query_ready(
                view, "# alpha beta !excluded", ("alpha.rs", "bravo.rs"),
                "alpha.rs", "HIT_ALPHA"),
            "return to line results and matching preview")
        view.send(b"\x15# al b")
        view.wait_for(lambda _screen: short_scope_ready(
            view, "# al b", 3, "line content"),
            "short-query line-content scope")
        view.send(b"\x1bs")
        view.wait_for(lambda _screen: short_scope_ready(
            view, "# al b", 4, "whole-file content"),
            "short-query whole-file scope")
        view.send(b"\x1bs")
        view.wait_for(lambda _screen: short_scope_ready(
            view, "# al b", 3, "line content"),
            "short-query return to line scope")
        other = 54 if width == 100 else 100
        view.resize(other, lambda screen: "HIT_ALPHA" in screen and "Search:" in screen)
        view.resize(width, lambda screen: "HIT_ALPHA" in screen and "Search:" in screen)
        view.wait_for(lambda _screen: content_above(view, "excluded"),
                      "content stays above after resize")
        view.send(b"\x15alpha.rs")
        view.wait_for(lambda screen: "Search: alpha.rs" in screen and "content" not in view.rows()[0]
                      and "HIT_ALPHA" in screen
                      and content_above(view) == (width < 80), "separator removal restores responsive layout")
        view.send(b"\x15src # /alpha.*beta/")
        view.wait_for(
            lambda _screen: long_query_ready(
                view, "src # /alpha.*beta/", ("alpha.rs", "bravo.rs"),
                "alpha.rs", "HIT_ALPHA"),
            "file filter and raw regex results")
        view.send(b"\x15")
        view.wait_for(lambda screen: "Search: src" not in screen, "cleared query")
        view.send(b"src #")
        view.wait_for(lambda _screen: (tail := status_tail_for_query(view, "src #")) is not None
                      and status_label_matches(view, tail, "enter content query"),
                      "pending content query")
        view.send(b" /alpha.*beta/")
        view.wait_for(
            lambda _screen: long_query_ready(
                view, "src # /alpha.*beta/", ("alpha.rs", "bravo.rs"),
                "alpha.rs", "HIT_ALPHA"),
            "completed pending query results")
        before = view.frames
        view.send(b"\r")
        view.wait_for(lambda screen: view.frames > before and "Search:" not in screen
                      and "HIT_ALPHA" in screen, "open current matching file")
        view.send(b"q")
        view.wait_for(lambda screen: "Origin body." in screen and "Search:" not in screen,
                      "return skips closed directory")
        view.send(b"xd")
        view.wait_text("Search:")
        view.send(b"src # /alpha.*beta/")
        view.wait_for(
            lambda _screen: long_query_ready(
                view, "src # /alpha.*beta/", ("alpha.rs", "bravo.rs"),
                "alpha.rs", "HIT_ALPHA"),
            "fresh content results and matching preview")
        wheel(view, "ROW_000")
        view.wait_for(lambda screen: "ROW_000" not in screen and "ROW_008" in screen,
                      "scroll preview above content results")
        view.click("ROW_008")
        view.wait_for(lambda screen: "Search:" not in screen and "ROW_008" in screen,
                      "open clicked point above content results")
        view.send(b"q")
        view.wait_for(lambda screen: "Origin body." in screen and "Search:" not in screen,
                      "preview click return skips directory")
        view.execute("find-project-file")
        view.wait_text("Find file")
        view.send(b"alpha.rs")
        view.wait_for(lambda screen: preview_has(view, "HIT_ALPHA"), "HIT_ALPHA preview")
        view.send(b"\x07")
        view.wait_text("Origin body.")
        # Read actual CONTENTS cells from completed frames, independently of tree styling.
        for extension in ("org", "md", "rs"):
            view.send(b"xd")
            view.wait_text("Search:")
            view.send(f"probe.{extension} # needle".encode())
            view.wait_for(lambda screen: preview_match_style(view, "PROBE_CURRENT") == ("ffffff", "8b0000")
                          and preview_match_style(view, "PROBE_OTHER") == ("dfdfdf", "387aa7"),
                          f"{extension} preview current and other isearch match faces")
            view.send(f"\x15probe.{extension}".encode())
            view.wait_for(lambda screen: "# needle" not in screen
                          and preview_match_style(view, "PROBE_CURRENT") is not None
                          and preview_match_style(view, "PROBE_CURRENT")[1] not in ("8b0000", "387aa7"),
                          f"{extension} absent content query removes preview match effect")
            view.send(b"\x07")
            view.wait_text("Origin body.")
        print(f"directory content {width}x30: query, scope, selection, resize, open/return and find-file passed")
    finally:
        view.close()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/pere"))
    args = parser.parse_args()
    cache = Path.home() / ".cache/peregrine/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="directory-content-", dir=cache) as temporary:
        scratch = Path(temporary)
        root = scratch / "tree"
        (root / "src").mkdir(parents=True)
        (root / ".git").mkdir()
        (root / "start.org").write_text("* Origin\nOrigin body.\n")
        (root / "src/alpha.rs").write_text("// Earlier\n// alpha beta HIT_ALPHA\n" + "".join(
            f"// ROW_{line:03d} preview content\n" for line in range(60)))
        (root / "src/bravo.rs").write_text("// Earlier\n// alpha beta HIT_BRAVO\n")
        (root / "split.rs").write_text("// alpha\n// beta\n")
        (root / "excluded.rs").write_text("// alpha beta excluded\n")
        for extension, heading, prefix in (("org", "* Probe", ""), ("md", "# Probe", ""), ("rs", "// Probe", "// ")):
            (root / f"probe.{extension}").write_text(f"{heading}\n{prefix}needle PROBE_CURRENT\n{prefix}needle PROBE_OTHER\n")
        for width in (100, 54):
            exercise(args.binary.resolve(), root, width, scratch / f"view-{width}")


if __name__ == "__main__":
    main()
