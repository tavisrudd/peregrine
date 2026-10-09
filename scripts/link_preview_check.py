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
        viewer.wait_for(lambda screen: "BETA BODY" in screen and "plain row" in viewer.rows()[viewer.screen.cursor.y],
                        "unlinked row retains preview")
        assert "Loading:" not in viewer.text()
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
        # Rewrapping onto another row retains the last target and pane; it
        # must not cause alternating wide/narrow origin layouts.
        viewer.resize(54, lambda screen: "WRAPPED TARGET BODY" in screen
                      and "prefix prefix" in screen)
        viewer.resize(100, lambda screen: "WRAPPED TARGET BODY" in screen)
        assert not viewer.open_log.exists()
    finally:
        viewer.close()



def check_responsiveness(binary: Path, root: Path, width: int, *,
                         deadline: float | None = 0.25,
                         cold_hover: bool = True) -> dict[str, float]:
    """Measure write-to-complete-frame latency; a None deadline is diagnostic.

    cold_hover=False keeps the retained baseline measurable when its cold-hover
    path cannot open a pane. Candidate acceptance includes this route.
    """
    origin = root / "response-origin.org"
    origin.write_text(
        "#+STARTUP: showall\n* Response origin\n"
        "- first [[file:response-alpha.org][FIRST LINK]]\n"
        "- next [[file:response-beta.org][NEXT LINK]] "
        "[[file:response-gamma.org][POINT LINK]]\n"
    )
    for name in ("alpha", "beta", "gamma"):
        (root / f"response-{name}.org").write_text(
            f"#+STARTUP: showall\n* Response {name}\n{name.upper()} RESPONSE BODY\n"
        )
    elapsed: dict[str, float] = {}

    def observe(viewer: Viewer, route: str, action, marker: str) -> None:
        before = viewer.frames
        started = time.monotonic()
        action()
        viewer.wait_for(lambda screen: viewer.frames > before and marker in screen,
                        f"{route} response", timeout=deadline if deadline is not None else 3.0)
        elapsed[route] = (time.monotonic() - started) * 1000

    def enable(viewer: Viewer) -> None:
        viewer.wait_text("FIRST LINK")
        before = viewer.frames
        viewer.execute("org-link-preview-mode")
        viewer.wait_for(lambda screen: viewer.frames > before and "M-x" not in screen,
                        "enabled companion on unlinked heading")
        assert "RESPONSE BODY" not in viewer.text()
        assert "Loading:" not in viewer.text()

    with Viewer(binary, [origin], width, root) as viewer:
        enable(viewer)
        observe(viewer, "first-row", lambda: viewer.send(b"\x1b[B"), "ALPHA RESPONSE BODY")
        observe(viewer, "next-row", lambda: viewer.send(b"\x1b[B"), "BETA RESPONSE BODY")
        # List items keep these fallback rows distinct in Org's projection.
        # Move inside the second link, proving point overrides the first link.
        row = viewer.rows()[viewer.screen.cursor.y]
        destination = row.index("POINT LINK") + 1
        distance = destination - viewer.screen.cursor.x
        assert distance > 0, f"expected second link after point: {row!r}"
        observe(viewer, "point-second-link",
                lambda: viewer.send(b"\x1b[C" * distance), "GAMMA RESPONSE BODY")
        point = (viewer.screen.cursor.x, viewer.screen.cursor.y)
        observe(viewer, "hover", lambda: hover(viewer, "FIRST LINK"), "ALPHA RESPONSE BODY")
        assert (viewer.screen.cursor.x, viewer.screen.cursor.y) == point, "hover moved point"
        assert not viewer.open_log.exists(), "responsive preview performed external handoff"
    if cold_hover:
        cold_root = root / "cold-hover"
        cold_root.mkdir()
        with Viewer(binary, [origin], width, cold_root) as viewer:
            enable(viewer)
            point = (viewer.screen.cursor.x, viewer.screen.cursor.y)
            observe(viewer, "cold-hover", lambda: hover(viewer, "FIRST LINK"),
                    "ALPHA RESPONSE BODY")
            assert (viewer.screen.cursor.x, viewer.screen.cursor.y) == point, "cold hover moved point"
            assert not viewer.open_log.exists(), "cold hover performed external handoff"
    return elapsed


def check_wheel(binary: Path, root: Path, width: int) -> None:
    """Scroll a long passive provider independently of the contents window."""
    origin = root / "wheel-origin.org"
    origin.write_text(
        "#+STARTUP: showall\n* Wheel origin\n"
        "- open [[file:wheel-target.org][WHEEL LINK]]\n"
    )
    (root / "wheel-target.org").write_text(
        "#+STARTUP: showall\n* Wheel target\n"
        + "".join(f"- WHEEL ROW {index:03d}\n" for index in range(80))
    )
    with Viewer(binary, [origin], width, root) as viewer:
        viewer.wait_text("WHEEL LINK")
        viewer.execute("org-link-preview-mode")
        viewer.send(b"\x1b[B")
        viewer.wait_text("WHEEL ROW 000")
        point = (viewer.screen.cursor.x, viewer.screen.cursor.y)
        assert viewer.text().count("wheel-target.org") == 1, "duplicate preview filename chrome"
        assert "file:wheel-target.org" not in viewer.text(), "redundant selected-target header"
        # The event is addressed to a provider row, regardless of placement.
        viewer.click("WHEEL ROW 000", button=65)
        viewer.wait_for(lambda screen: "WHEEL ROW 000" not in screen and "WHEEL ROW" in screen,
                        "independent preview wheel scrolling")
        assert (viewer.screen.cursor.x, viewer.screen.cursor.y) == point, "preview wheel moved contents point"
        assert "WHEEL LINK" in viewer.text(), "preview wheel scrolled contents window"
        assert viewer.text().count("wheel-target.org") == 1, "wheel duplicated filename modeline"
        assert not viewer.open_log.exists(), "preview wheel performed external handoff"


def check_same_document_header(binary: Path, root: Path, width: int) -> None:
    """Keep origin breadcrumbs while suppressing only same-document preview headers."""
    origin = root / "same-header.org"
    origin.write_text(
        "#+STARTUP: showall\n* HEADER ORIGIN\n"
        + "".join(f"- Origin filler {index:03d}\n" for index in range(45))
        + "- [[#local-destination][LOCAL LINK]] then "
        "[[file:other-header.org::*Remote destination][REMOTE LINK]]\n"
        "** Local destination\n<<local-destination>>\n"
        + "".join(f"- LOCAL PREVIEW ROW {index:03d}\n" for index in range(80))
    )
    (root / "other-header.org").write_text(
        "#+STARTUP: showall\n* REMOTE HEADER\n"
        + "".join(f"- Remote filler {index:03d}\n" for index in range(35))
        + "** Remote destination\n"
        + "".join(f"- REMOTE PREVIEW ROW {index:03d}\n" for index in range(80))
    )

    def search(viewer: Viewer, query: str) -> None:
        viewer.send(b"\x13" + query.encode())
        viewer.wait_for(lambda screen: "Isearch" in screen and query in screen,
                        f"contents search for {query}")
        viewer.send(b"\r")
        viewer.wait_for(lambda screen: "Isearch" not in screen and query in screen,
                        f"point on {query}")

    # The passive pane retains the normal header row, body and filename modeline.
    pane_x = (width - 1) // 2 + 1 if width >= 80 else 0
    pane_y = 1 if width >= 80 else 1 + (30 - 3 + 1) // 2

    def wheel(viewer: Viewer, marker: str) -> None:
        point = (viewer.screen.cursor.x, viewer.screen.cursor.y)
        for row, line in enumerate(viewer.rows()):
            if row <= pane_y:
                continue
            column = line.find(marker, pane_x)
            if column >= 0:
                event = f"\x1b[<65;{column + 1};{row + 1}M".encode()
                viewer.send(event * 32)
                viewer.wait_for(lambda _screen: marker not in "\n".join(
                    line[pane_x:] for line in viewer.rows()[pane_y + 1:]),
                    f"independent wheel on {marker}")
                assert (viewer.screen.cursor.x, viewer.screen.cursor.y) == point, (
                    "preview wheel moved origin point")
                return
        raise AssertionError(f"preview wheel marker missing: {marker}\n{viewer.text()}")

    with Viewer(binary, [origin], width, root) as viewer:
        viewer.wait_text("Origin filler")
        search(viewer, "LOCAL LINK")
        before = viewer.frames
        viewer.execute("org-link-preview-mode")
        viewer.wait_for(lambda screen: viewer.frames > before and "M-x" not in screen
                        and screen.count("same-header.org") == 2
                        and "LOCAL PREVIEW ROW 000" in "\n".join(
                            line[pane_x:] for line in viewer.rows()[pane_y + 1:]),
                        "same-document preview provider and filename modeline")
        assert "HEADER ORIGIN" in viewer.rows()[0], viewer.text()
        assert not viewer.rows()[pane_y][pane_x:].strip(), (
            f"same-document preview repeated its breadcrumb\n{viewer.text()}")
        assert viewer.text().count("same-header.org") == 2, (
            f"same-document preview lost its filename modeline\n{viewer.text()}")
        wheel(viewer, "LOCAL PREVIEW ROW 000")
        assert not viewer.rows()[pane_y][pane_x:].strip(), viewer.text()
        search(viewer, "REMOTE LINK")
        viewer.wait_text("REMOTE PREVIEW ROW 000")
        assert "HEADER ORIGIN" in viewer.rows()[0], viewer.text()
        assert "REMOTE HEADER" in viewer.rows()[pane_y][pane_x:], (
            f"other-file preview lost its breadcrumb\n{viewer.text()}")
        assert "other-header" in viewer.text(), "other-file preview lost its filename modeline"
        wheel(viewer, "REMOTE PREVIEW ROW 000")
        assert "REMOTE HEADER" in viewer.rows()[pane_y][pane_x:], viewer.text()
        assert not viewer.open_log.exists(), "passive header check performed external handoff"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--hover", action="store_true",
                        help="also check passive mouse-hover precedence")
    parser.add_argument("--bottom", action="store_true",
                        help="expect bottom previews at phone width and check prompt restoration")
    parser.add_argument("--responsive", action="store_true",
                        help="check small local link responses within 250 ms, including cold hover")
    parser.add_argument("--measure-only", action="store_true",
                        help="with --responsive, measure retained baseline without deadline or cold hover")
    parser.add_argument("--wheel", action="store_true",
                        help="check independent long-preview wheel scrolling and filename chrome")
    parser.add_argument("--same-document-header", action="store_true",
                        help="check suppressed local breadcrumbs, retained remote headers and wheel")
    args = parser.parse_args()
    if args.measure_only and not args.responsive:
        parser.error("--measure-only requires --responsive")
    scratch = Path.home() / ".cache/org-view/scratch"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="link-preview-", dir=scratch) as directory:
        for width in (100, 54):
            root = Path(directory) / str(width)
            root.mkdir()
            check(args.binary.resolve(), root, width, with_hover=args.hover,
                  with_bottom=args.bottom or args.same_document_header)
            print(f"PASS link preview at {width} columns")
        root = Path(directory) / "wrapped"
        root.mkdir()
        check_wrapped(args.binary.resolve(), root,
                      with_bottom=args.bottom or args.same_document_header)
        print("PASS wrapped-row link preview")
        for width in ((100, 54) if args.bottom or args.same_document_header else (100,)):
            if args.responsive:
                root = Path(directory) / f"response-{width}"
                root.mkdir()
                elapsed = check_responsiveness(
                    args.binary.resolve(), root, width,
                    deadline=None if args.measure_only else 0.25,
                    cold_hover=not args.measure_only,
                )
                print(f"PASS link responsiveness at {width} columns: "
                      + ", ".join(f"{route}={ms:.1f} ms" for route, ms in elapsed.items()))
            if args.wheel:
                root = Path(directory) / f"wheel-{width}"
                root.mkdir()
                check_wheel(args.binary.resolve(), root, width)
                print(f"PASS independent link-preview wheel at {width} columns")
            if args.same_document_header:
                root = Path(directory) / f"same-header-{width}"
                root.mkdir()
                check_same_document_header(args.binary.resolve(), root, width)
                print(f"PASS same-document preview header at {width} columns")


if __name__ == "__main__":
    main()
