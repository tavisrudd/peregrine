#!/usr/bin/env python3
"""Check passive link previews through completed real terminal frames.

Use --boxed to check the inset frame, filename modeline, blank outside row and
same-document header policy at both desktop and phone widths.
"""
from __future__ import annotations

import argparse
from pathlib import Path
import tempfile
import time

from core_event_check import Viewer


def preview_box(viewer, filename: str) -> tuple[int, int, int]:
    """Assert completed-frame border and spacing; return inset header bounds."""
    width, height = viewer.width, viewer.height
    left = (width - 1) // 2 + 1 if width >= 80 else 0
    top = 1 if width >= 80 else 1 + (height - 3 + 1) // 2
    bottom = height - 4
    rows = viewer.rows()
    corners = {"┌": ("┐", "└", "┘"), "╭": ("╮", "╰", "╯")}
    first = rows[top][left:left + 1]
    assert first in corners, f"missing preview top border\n{viewer.text()}"
    top_right, bottom_left, bottom_right = corners[first]
    assert rows[top][width - 1:width] == top_right, viewer.text()
    assert rows[bottom][left:left + 1] == bottom_left, viewer.text()
    assert rows[bottom][width - 1:width] == bottom_right, viewer.text()
    assert rows[top][left + 1:width - 1] == "─" * (width - left - 2), viewer.text()
    assert rows[bottom][left + 1:width - 1] == "─" * (width - left - 2), viewer.text()
    for row in range(top + 1, bottom):
        assert rows[row][left:left + 1] == "│", viewer.text()
        assert rows[row][width - 1:width] == "│", viewer.text()
    assert filename in rows[bottom - 1][left + 1:width - 1], (
        f"preview border must directly follow filename modeline\n{viewer.text()}")
    assert not rows[bottom + 1][left:width].strip(), (
        f"preview needs one blank row outside its bottom border\n{viewer.text()}")
    return left + 1, top + 1, width - 1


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


def check_wheel(binary: Path, root: Path, width: int, *, boxed: bool = False) -> None:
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
        if boxed:
            preview_box(viewer, "wheel-target.org")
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
        if boxed:
            preview_box(viewer, "wheel-target.org")
        assert not viewer.open_log.exists(), "preview wheel performed external handoff"


def check_refresh_mode(binary: Path, root: Path, width: int, *, boxed: bool = False) -> None:
    """Retain the enabled minor mode after a changed-resource reload."""
    origin = root / "refresh-origin.org"
    source = ("#+STARTUP: showall\n* Refresh origin\n"
              "- [[file:refresh-target.org][REFRESH LINK]]\n"
              "- ORIGIN BEFORE\n")
    origin.write_text(source)
    (root / "refresh-target.org").write_text(
        "#+STARTUP: showall\n* Refresh target\n- REFRESH PREVIEW BODY\n")
    with Viewer(binary, [origin], width, root) as viewer:
        viewer.wait_text("ORIGIN BEFORE")
        viewer.send(b"xp\x1b[B")
        viewer.wait_text("REFRESH PREVIEW BODY")
        if boxed:
            preview_box(viewer, "refresh-target.org")
        before = viewer.frames
        origin.write_text(source.replace("ORIGIN BEFORE", "ORIGIN AFTER"))
        viewer.wait_text("(stale)")
        viewer.send(b"\x0c")
        viewer.wait_for(lambda screen: viewer.frames > before and "ORIGIN AFTER" in screen
                        and "REFRESH PREVIEW BODY" in screen,
                        "enabled preview after changed-resource reload")
        if boxed:
            preview_box(viewer, "refresh-target.org")
        before = viewer.frames
        viewer.send(b"xp")
        viewer.wait_for(lambda screen: viewer.frames > before and "ORIGIN AFTER" in screen
                        and "REFRESH PREVIEW BODY" not in screen
                        and "refresh-target.org" not in screen and "┌" not in screen,
                        "minor-mode disable after reload")
        assert not viewer.open_log.exists(), "reload or toggle performed external handoff"


def check_same_document_header(binary: Path, root: Path, width: int, *, boxed: bool = False) -> None:
    """Keep origin breadcrumbs while reclaiming every preview header row."""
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

    # The first row inside the pane belongs to content, not a header.
    pane_x = (width - 1) // 2 + 1 if width >= 80 else 0
    pane_y = 1 if width >= 80 else 1 + (30 - 3 + 1) // 2
    pane_right = width
    if boxed:
        pane_x += 1
        pane_y += 1
        pane_right -= 1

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
                    line[pane_x:pane_right] for line in viewer.rows()[pane_y + 1:]),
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
                            line[pane_x:pane_right] for line in viewer.rows()[pane_y + 1:]),
                        "same-document preview provider and filename modeline")
        assert "HEADER ORIGIN" in viewer.rows()[0], viewer.text()
        assert viewer.rows()[pane_y][pane_x:pane_right].strip(), (
            f"preview did not reclaim its header row\n{viewer.text()}")
        assert viewer.text().count("same-header.org") == 2, (
            f"same-document preview lost its filename modeline\n{viewer.text()}")
        if boxed:
            preview_box(viewer, "same-header.org")
        wheel(viewer, "LOCAL PREVIEW ROW 000")
        assert "HEADER ORIGIN" not in viewer.rows()[pane_y][pane_x:pane_right], viewer.text()
        if boxed:
            preview_box(viewer, "same-header.org")
        search(viewer, "REMOTE LINK")
        viewer.wait_text("REMOTE PREVIEW ROW 000")
        assert "HEADER ORIGIN" in viewer.rows()[0], viewer.text()
        assert viewer.rows()[pane_y][pane_x:pane_right].strip() and "REMOTE HEADER" not in viewer.rows()[pane_y][pane_x:pane_right], (
            f"other-file preview did not reclaim its header row\n{viewer.text()}")
        assert "other-header" in viewer.text(), "other-file preview lost its filename modeline"
        if boxed:
            preview_box(viewer, "other-header.org")
        wheel(viewer, "REMOTE PREVIEW ROW 000")
        assert "REMOTE HEADER" not in viewer.rows()[pane_y][pane_x:pane_right], viewer.text()
        if boxed:
            preview_box(viewer, "other-header.org")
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
                        help="check reclaimed local and remote header rows and wheel")
    parser.add_argument("--boxed", action="store_true",
                        help="check inset border, modeline and blank outside row in header/wheel cases")
    parser.add_argument("--refresh", action="store_true",
                        help="check x p enable, changed-file reload and x p disable")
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
                  with_bottom=args.bottom or args.same_document_header or args.boxed)
            print(f"PASS link preview at {width} columns")
        root = Path(directory) / "wrapped"
        root.mkdir()
        check_wrapped(args.binary.resolve(), root,
                      with_bottom=args.bottom or args.same_document_header or args.boxed)
        print("PASS wrapped-row link preview")
        for width in ((100, 54) if args.bottom or args.same_document_header or args.boxed or args.refresh else (100,)):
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
                check_wheel(args.binary.resolve(), root, width, boxed=args.boxed)
                print(f"PASS independent link-preview wheel at {width} columns")
            if args.same_document_header or args.boxed:
                root = Path(directory) / f"same-header-{width}"
                root.mkdir()
                check_same_document_header(args.binary.resolve(), root, width, boxed=args.boxed)
                print(f"PASS same-document preview header at {width} columns")
            if args.refresh:
                root = Path(directory) / f"refresh-{width}"
                root.mkdir()
                check_refresh_mode(args.binary.resolve(), root, width, boxed=args.boxed)
                print(f"PASS preview mode across resource refresh at {width} columns")


if __name__ == "__main__":
    main()
