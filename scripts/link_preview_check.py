#!/usr/bin/env python3
"""Check passive link previews through completed real terminal frames."""
from __future__ import annotations

import argparse
from pathlib import Path
import tempfile
import time

from core_event_check import Viewer


def hover(viewer: Viewer, text: str, *, companion: bool = False) -> None:
    """Send SGR mouse motion without either button press or release."""
    viewer.wait_text(text)
    for row, line in enumerate(viewer.rows(), 1):
        start = viewer.width // 2 if companion and viewer.width >= 80 else 0
        column = line.find(text, start)
        if column >= 0:
            viewer.send(f"\x1b[<35;{column + 1};{row}M".encode())
            return
    raise AssertionError(f"hover target disappeared: {text!r}\n{viewer.text()}")


def check_hover(viewer: Viewer) -> None:
    point = (viewer.screen.cursor.x, viewer.screen.cursor.y)
    hover(viewer, "alpha then beta")
    viewer.wait_text("ALPHA BODY")
    assert (viewer.screen.cursor.x, viewer.screen.cursor.y) == point, "hover moved contents point"
    hover(viewer, "plain row")
    viewer.wait_text("BETA BODY")
    assert (viewer.screen.cursor.x, viewer.screen.cursor.y) == point, "leaving hover moved point"
    for text in ("BETA BODY", "beta.org"):
        hover(viewer, text, companion=True)
        # A passive pane motion may produce no frame. Consume any completed
        # frame it does emit before checking that contents point stayed put.
        viewer._read_frame(time.monotonic() + 0.25)
        assert "BETA BODY" in viewer.text(), f"hovering companion {text!r} changed target"
        assert (viewer.screen.cursor.x, viewer.screen.cursor.y) == point, (
            f"hovering companion {text!r} moved contents point")
    assert not viewer.open_log.exists(), "hover performed external handoff"


def check_bottom_prompt_restore(viewer: Viewer) -> None:
    for keys, description in ((b"\x1bxorg-link", "M-x"), (b"\x13", "contents search")):
        viewer.send(keys)
        viewer.wait_for(lambda screen: "BETA BODY" not in screen,
                        f"bottom preview hidden during {description}")
        if description == "M-x":
            viewer.wait_text("M-x")
        viewer.send(b"\x07")
        viewer.wait_for(lambda screen: "BETA BODY" in screen and "M-x" not in screen,
                        f"bottom preview restored after cancelling {description}")


def check(binary: Path, root: Path, width: int, *, with_hover: bool = False,
          with_bottom: bool = False) -> None:
    origin = root / "origin.org"
    origin.write_text(
        "#+STARTUP: showall\n* Origin\n"
        "[[file:alpha.org][alpha]] then [[file:beta.org][beta]]\n\n"
        "plain row\n\n[[https://example.com][external]]\n\n"
        "[[file:missing.org][missing]]\n"
    )
    (root / "alpha.org").write_text("#+STARTUP: showall\n* Alpha target\nALPHA BODY\n")
    (root / "beta.org").write_text("#+STARTUP: showall\n* Beta target\nBETA BODY\n")
    viewer = Viewer(binary, [origin], width, root)
    try:
        viewer.wait_text("alpha then beta")
        assert "ALPHA BODY" not in viewer.text(), "mode must default off"
        viewer.execute("org-link-preview-mode")
        viewer.send(b"\x1b[B")
        if width < 80 and not with_bottom:
            viewer.wait_for(lambda screen: "M-x" not in screen, "closed toggle prompt")
            assert "ALPHA BODY" not in viewer.text()
            return
        viewer.wait_text("ALPHA BODY")
        if width < 80 and with_bottom:
            rows = viewer.rows()
            origin_row = next(row for row, text in enumerate(rows) if "plain row" in text)
            preview_row = next(row for row, text in enumerate(rows) if "ALPHA BODY" in text)
            assert preview_row > origin_row, "phone preview must appear below contents"
        viewer.send(b"\x1b[C" * 12)
        viewer.wait_text("BETA BODY")
        if width < 80 and with_bottom:
            check_bottom_prompt_restore(viewer)
        if with_hover:
            check_hover(viewer)
        # Click and wheel inside the passive companion must leave point alone.
        viewer.click("BETA BODY")
        viewer.click("BETA BODY", button=65)
        viewer.execute("org-link-preview-mode")
        viewer.wait_for(lambda screen: "BETA BODY" not in screen and "M-x" not in screen,
                        "preview disabled")
        viewer.execute("org-link-preview-mode")
        viewer.wait_text("BETA BODY")
        viewer.send(b"\x1b[B" * 2)
        viewer.wait_for(lambda screen: "BETA BODY" not in screen, "unlinked row hides preview")
        viewer.send(b"\x1b[A" * 2)
        viewer.wait_text("BETA BODY")
        viewer.send(b"\x1b[B" * 4)
        viewer.wait_text("External links have no")
        assert "BETA BODY" not in viewer.text(), "failure retained old provider rows"
        viewer.send(b"\x1b[A" * 4)
        viewer.wait_text("BETA BODY")
        if with_bottom:
            # The short selected link stays eligible in either pane placement.
            viewer.resize(100, lambda screen: "BETA BODY" in screen)
            viewer.resize(54, lambda screen: "BETA BODY" in screen and "alpha then beta" in screen)
            check_bottom_prompt_restore(viewer)
        else:
            viewer.resize(54, lambda screen: "BETA BODY" not in screen and "alpha then beta" in screen)
        viewer.resize(100, lambda screen: "BETA BODY" in screen)
        assert not viewer.open_log.exists(), "passive preview performed external handoff"
    finally:
        viewer.close()


def check_wrapped(binary: Path, root: Path, *, with_bottom: bool = False) -> None:
    origin = root / "wrapped.org"
    origin.write_text("#+STARTUP: showall\n* Wrapped\n" + "prefix " * 7
                      + "[[file:alpha.org][alpha]]\n")
    (root / "alpha.org").write_text("* Alpha\nWRAPPED TARGET BODY\n")
    viewer = Viewer(binary, [origin], 100, root)
    try:
        viewer.wait_text("alpha")
        viewer.send(b"\x1b[B")
        viewer.execute("org-link-preview-mode")
        viewer.wait_text("WRAPPED TARGET BODY")
        assert "prefix prefix prefix prefix prefix prefix prefix alpha" in viewer.text(), (
            "opening the pane moved the fallback off its visual row")
        # A link on the next visual row must not supply the fallback, even
        # when a bottom allocation would fit.
        viewer.resize(54, lambda screen: "WRAPPED TARGET BODY" not in screen
                      and "prefix prefix" in screen)
        viewer.resize(100, lambda screen: "WRAPPED TARGET BODY" in screen)
        assert not viewer.open_log.exists()
    finally:
        viewer.close()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--hover", action="store_true",
                        help="also check passive mouse-hover precedence")
    parser.add_argument("--bottom", action="store_true",
                        help="expect bottom previews at phone width and check prompt restoration")
    args = parser.parse_args()
    scratch = Path.home() / ".cache/org-view/scratch"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="link-preview-", dir=scratch) as directory:
        for width in (100, 54):
            root = Path(directory) / str(width)
            root.mkdir()
            check(args.binary.resolve(), root, width, with_hover=args.hover, with_bottom=args.bottom)
            print(f"PASS link preview at {width} columns")
        root = Path(directory) / "wrapped"
        root.mkdir()
        check_wrapped(args.binary.resolve(), root, with_bottom=args.bottom)
        print("PASS wrapped-row link preview")


if __name__ == "__main__":
    main()
