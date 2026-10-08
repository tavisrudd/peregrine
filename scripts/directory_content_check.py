#!/usr/bin/env python3
"""Exercise directory content search through completed real event-loop frames.

Requires pyte. This supplements code regressions and tmux screenshot review.
"""
from __future__ import annotations

import argparse
from pathlib import Path
import tempfile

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


def content_above(view: Viewer) -> bool:
    lines = view.rows()
    preview = next((row for row, line in enumerate(lines)
                    if "HIT_ALPHA" in line and "alpha.rs" not in line), None)
    result = next((row for row, line in enumerate(lines)
                   if "alpha.rs" in line and ("├" in line or "└" in line)), None)
    return preview is not None and result is not None and preview < result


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
        view.wait_for(lambda screen: "2 matches" in screen and "line content" in screen
                      and "HIT_ALPHA" in screen, "line results and matching preview")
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
        view.wait_for(lambda screen: "whole-file content" in screen and "3 matches" in screen,
                      "whole-file experimental policy")
        view.send(b"\x1bs")
        view.wait_for(lambda screen: "line content" in screen and "2 matches" in screen,
                      "return to line policy")
        other = 54 if width == 100 else 100
        view.resize(other, lambda screen: "HIT_ALPHA" in screen and "Search:" in screen)
        view.resize(width, lambda screen: "HIT_ALPHA" in screen and "Search:" in screen)
        view.wait_for(lambda screen: content_above(view), "content stays above after resize")
        view.send(b"\x15alpha.rs")
        view.wait_for(lambda screen: "Search: alpha.rs" in screen and "content" not in view.rows()[0]
                      and "HIT_ALPHA" in screen
                      and content_above(view) == (width < 80), "separator removal restores responsive layout")
        view.send(b"\x15src # /alpha.*beta/")
        view.wait_for(lambda screen: "2 matches" in screen and "HIT_ALPHA" in screen
                      and "Search: src # /alpha.*beta/" in screen,
                      "file filter and raw regex")
        view.send(b"\x15")
        view.wait_for(lambda screen: "Search: src" not in screen, "cleared query")
        view.send(b"src #")
        view.wait_text("enter content query")
        view.send(b" /alpha.*beta/")
        view.wait_for(lambda screen: "line content" in screen and "HIT_ALPHA" in screen,
                      "completed pending query")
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
        view.wait_for(lambda screen: content_above(view), "fresh content preview")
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
    parser.add_argument("--binary", type=Path, default=Path("target/debug/org-view"))
    args = parser.parse_args()
    cache = Path.home() / ".cache/org-view/scratch"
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
