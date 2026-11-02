#!/usr/bin/env python3
"""Follow separate header links in completed frames, using the shared PTY observer."""
from __future__ import annotations
import argparse
from pathlib import Path
import tempfile
import shutil
import time
from core_event_check import Viewer


def header_column(viewer: Viewer, text: str) -> int:
    cells = viewer.screen.buffer[0]
    for column in range(viewer.width):
        shown = "".join(cells[x].data for x in range(column, viewer.width))
        if shown.startswith(text):
            return column
    raise AssertionError(f"missing header label {text!r}\n{viewer.text()}")


def click_header(viewer: Viewer, text: str, button: int = 0) -> None:
    column = header_column(viewer, text) + 1
    viewer.send(f"\x1b[<{button};{column};1M\x1b[<{button};{column};1m".encode())


def check_link_faces(viewer, labels: list[str], prefix: str) -> None:
    columns = [header_column(viewer, label) for label in labels]
    prefix_column = header_column(viewer, prefix)
    assert not viewer.screen.buffer[0][prefix_column].underscore, viewer.text()
    assert all(viewer.screen.buffer[0][column].underscore for column in columns), viewer.text()
    for column in columns:
        before = viewer.frames
        viewer.send(f"\x1b[<35;{column + 1};1M".encode())
        viewer.wait_for(lambda _: viewer.frames > before and
                        viewer.screen.buffer[0][column].bg != viewer.screen.buffer[0][prefix_column].bg,
                        "individual header link hover")
        assert not viewer.screen.buffer[0][prefix_column].underscore, viewer.text()
        for other in columns:
            if other != column:
                assert viewer.screen.buffer[0][other].bg == viewer.screen.buffer[0][prefix_column].bg, viewer.text()
    viewer.send(b"\x1b[<35;1;2M")
    viewer.wait_for(lambda _: all(viewer.screen.buffer[0][column].bg ==
                                 viewer.screen.buffer[0][prefix_column].bg for column in columns),
                    "header link hover clears")


def check(binary: Path, root: Path, width: int) -> None:
    host = root / "host.org"
    host.write_text("* TODO Prefix :: [[file:a.org][子-é]] [[file:b.org][second]]\n" +
                    "".join(f"BODY_{line:03d}\n\n" for line in range(1, 81)))
    (root / "a.org").write_text("* A_DESTINATION\nA_BODY\n")
    (root / "b.org").write_text("* B_DESTINATION\nB_BODY\n")
    with Viewer(binary, [], width, root, arguments=[str(host), "--jump", "line:20"]) as viewer:
        viewer.wait_for(lambda _: "TODO Prefix :: 子-é second" in viewer.rows()[0], "prepared linked header")
        check_link_faces(viewer, ["子-é", "second"], "Prefix")
        for label, destination in [("子-é", "A_DESTINATION"), ("second", "B_DESTINATION")]:
            before = viewer.frames
            click_header(viewer, label)
            viewer.wait_for(lambda screen: viewer.frames > before and destination in screen,
                            f"header {label} opens its own destination")
            viewer.send(b"q")
            viewer.wait_for(lambda _: "TODO Prefix :: 子-é second" in viewer.rows()[0], "return to origin")
        before = viewer.frames
        click_header(viewer, "Prefix")
        viewer.wait_for(lambda _: viewer.frames > before and "Prefix" in
                        viewer.rows()[viewer.screen.cursor.y], "prefix visits heading")
        assert not viewer.open_log.exists(), "internal header follow used external handoff"
    print(f"width {width}: separate header targets and prefix landing passed", flush=True)


def check_fresh_hover_preview(binary: Path, root: Path, width: int, suffix: str = "org") -> None:
    host = root / f"preview-host.{suffix}"
    heading = ("* Prefix [[file:preview-target.org][HEADERLINK]] [[file:second-target.org][NEXTLINK]]"
               if suffix == "org" else
               "# Prefix [HEADERLINK](preview-target.org) [NEXTLINK](second-target.org)")
    host.write_text(heading + "\n" +
                    "".join(f"BODY_{line:03d}\n\n" for line in range(1, 81)))
    (root / "preview-target.org").write_text("* PREVIEW_DESTINATION\nPREVIEW_BODY\n")
    (root / "second-target.org").write_text("* SECOND_DESTINATION\nSECOND_BODY\n")
    with Viewer(binary, [], width, root, arguments=[str(host), "--jump", "line:20"]) as viewer:
        viewer.wait_for(lambda _: "HEADERLINK" in viewer.rows()[0], "linked header")
        viewer.execute("org-link-preview-mode")
        viewer.wait_for(lambda _: "M-x:" not in viewer.text() and
                        any("HEADERLINK" in line for line in viewer.rows()) and
                        (width != 54 or "HEADERLINK" not in viewer.rows()[0]),
                        "preview enabled and header placed")
        def hover_header(label: str) -> None:
            row = next(i for i, line in enumerate(viewer.rows()) if label in line)
            column = viewer.rows()[row].index(label)
            viewer.send(f"\x1b[<35;{column + 1};{row + 1}M".encode())
        hover_header("HEADERLINK")
        viewer.wait_text("PREVIEW_BODY")
        hover_header("NEXTLINK")
        viewer.wait_text("SECOND_BODY")
        row = next(i for i, line in enumerate(viewer.rows()) if "NEXTLINK" in line)
        viewer.send(f"\x1b[<35;1;{row + 2}M".encode())
        viewer.wait_for(lambda _: "second-target.org" not in viewer.rows()[-1], "header hover departure")


def check_tree_pointer(binary: Path, root: Path, width: int, suffix: str, *, follow: bool) -> None:
    host = root / f"tree-host.{suffix}"
    if suffix == "org":
        host.write_text("* First\nfirst body\n* Prefix [[file:tree-target.org][TREELINK]]\nlinked body\n* PLAINROW\nplain body\n")
    else:
        host.write_text("# First\nfirst body\n# Prefix [TREELINK](tree-target.org)\nlinked body\n# PLAINROW\nplain body\n")
    (root / "tree-target.org").write_text("* TREE_DESTINATION\nTREE_BODY\n")
    with Viewer(binary, [], width, root, arguments=[str(host)]) as viewer:
        viewer.wait_text("first body")
        viewer.send(b"t")
        viewer.wait_text("Outline")
        viewer.wait_text("TREELINK")
        viewer.click("PLAINROW", max_column=28 if width == 100 else None)
        viewer.send(b"\r")
        viewer.wait_for(lambda _: "PLAINROW" in viewer.rows()[viewer.screen.cursor.y],
                        "nonlink tree cell selects heading")
        if follow:
            viewer.send(b"t")
            viewer.wait_text("Outline")
            viewer.wait_text("TREELINK")
            viewer.click("TREELINK", max_column=28 if width == 100 else None)
            viewer.wait_text("TREE_DESTINATION")
    if follow and width == 100:
        with Viewer(binary, [], width, root, arguments=[str(host)]) as viewer:
            viewer.wait_text("first body")
            viewer.send(b"t")
            viewer.wait_text("Outline")
            viewer.click("TREELINK", max_column=28)
            viewer.wait_text("TREE_DESTINATION")


def check_tree_accept_retained_preview(binary: Path, root: Path, width: int, *, preview: bool) -> None:
    host = root / "accept-retained.org"
    paragraphs = []
    for number in range(1, 81):
        link = " [[file:accept-target.org][TARGETLINK]]" if number == 10 else ""
        paragraphs.append(f"BODY_{number:03d}{link}\n\n")
    host.write_text("* Origin\n" + "".join(paragraphs) + "* PLAINROW\nfinal body\n")
    (root / "accept-target.org").write_text("* Destination\nPREVIEW_BODY\n")
    with Viewer(binary, [], width, root, arguments=[str(host), "--jump", "line:20"]) as viewer:
        viewer.wait_text("TARGETLINK")
        if preview:
            viewer.execute("org-link-preview-mode")
            viewer.wait_text("PREVIEW_BODY")
        viewer.send(b"t")
        viewer.wait_text("Outline")
        viewer.wait_text("PLAINROW")
        viewer.click("PLAINROW", max_column=28 if width == 100 else None)
        viewer.send(b"\r")
        def accepted_without_blank(_screen: str) -> bool:
            rows = viewer.rows()
            assert ("Outline" in rows[0] or any("BODY_" in row for row in rows[1:-2])), (
                f"tree acceptance presented a blank body\n{viewer.text()}")
            return ("PLAINROW" in rows[viewer.screen.cursor.y]
                    and (width != 54 or "Outline" not in rows[0]))
        viewer.wait_for(accepted_without_blank, "accepted tree heading is visible under point")
        viewer.send(b"t")
        viewer.wait_text("Outline")
        viewer.click("Origin", max_column=28 if width == 100 else None)
        viewer.send(b"\x07")
        viewer.wait_for(lambda _: "PLAINROW" in viewer.rows()[viewer.screen.cursor.y]
                        and (width != 54 or "Outline" not in viewer.rows()[0]),
                        "cancelling tree selection restores the accepted point")
    print(f"width {width}: tree acceptance with preview={preview} passed", flush=True)


def check_tree_accept_source(binary: Path, root: Path, width: int) -> None:
    host = root / "accept-source.rs"
    body = "".join(f"    let body_{number:03d} = {number};\n" for number in range(1, 81))
    host.write_text("fn origin() {\n" + body + "}\nfn PLAINROW() {\n    let final_body = 1;\n}\n")
    with Viewer(binary, [], width, root, arguments=[str(host), "--jump", "line:20"]) as viewer:
        viewer.wait_text("body_019")
        viewer.send(b"t")
        viewer.wait_text("Outline")
        viewer.wait_text("PLAINROW")
        viewer.click("PLAINROW", max_column=28 if width == 100 else None)
        viewer.send(b"\r")
        viewer.wait_for(lambda _: "PLAINROW" in viewer.rows()[viewer.screen.cursor.y]
                        and (width != 54 or "Outline" not in viewer.rows()[0]),
                        "accepted source symbol is visible under point")
    print(f"width {width}: source tree acceptance passed", flush=True)


def check_tree_hover_preview(binary: Path, root: Path, width: int, suffix: str) -> None:
    host = root / f"hover-tree.{suffix}"
    heading = "* Prefix [[file:tree-target.org][TREELINK]]" if suffix == "org" else "# Prefix [TREELINK](tree-target.org)"
    first = "*" if suffix == "org" else "#"
    host.write_text(f"{first} First\nplain\n{heading}\nbody\n" +
                    "".join(f"{first} Plain {i}\nbody\n" for i in range(60)))
    (root / "tree-target.org").write_text("* TREE_DESTINATION\nTREE_BODY\n")
    with Viewer(binary, [], width, root, arguments=[str(host)]) as viewer:
        viewer.wait_text("plain")
        viewer.execute("org-link-preview-mode")
        viewer.wait_for(lambda _: "M-x:" not in viewer.text(), "preview enabled")
        viewer.send(b"t")
        viewer.wait_text("Outline")
        row = next(i for i, line in enumerate(viewer.rows()) if "TREELINK" in line)
        column = viewer.rows()[row].index("TREELINK")
        before = viewer.screen.buffer[row][column].bg
        viewer.send(f"\x1b[<35;{column + 1};{row + 1}M".encode())
        viewer.wait_for(lambda screen: "file:tree-target.org" in screen, "tree link hover")
        assert viewer.screen.buffer[row][column].bg != before, viewer.text()
        if width == 100:
            viewer.wait_text("TREE_BODY")
            viewer.send(b"\x1b[<35;31;8M")
            viewer.wait_for(lambda _: "file:tree-target.org" not in viewer.rows()[-1],
                            "divider departure clears tree hover")
            viewer.send(f"\x1b[<35;{column + 1};{row + 1}M".encode())
            viewer.wait_for(lambda screen: "file:tree-target.org" in screen,
                            "tree hover returns after divider departure")
        viewer.settle()
        viewer.send(f"\x1b[<65;{column + 1};{row + 1}M".encode())
        viewer.wait_for(lambda _: "file:tree-target.org" not in viewer.rows()[-1],
                        "tree wheel clears hover after rows move")
        tree_width = 30 if width == 100 else width
        assert "TREELINK" not in viewer.rows()[row][:tree_width], viewer.text()
        viewer.send(f"\x1b[<35;{column + 1};{row}M".encode())
        viewer.wait_for(lambda screen: "file:tree-target.org" in screen,
                        "tree hover follows the link after scrolling")
        row -= 1
        viewer.send(f"\x1b[<35;1;{row + 1}M".encode())
        viewer.wait_for(lambda _: "file:tree-target.org" not in viewer.rows()[-1],
                        "nonlink tree cell clears link hover")
        assert viewer.screen.buffer[row][column].bg == viewer.screen.buffer[row][column - 1].bg, viewer.text()


def check_tree_clipped_link(binary: Path, root: Path, width: int) -> None:
    tree_width = 30 if width == 100 else width
    label = "A" * (tree_width - 4) + "界"
    host = root / "clipped-tree.org"
    host.write_text(f"* [[file:tree-target.org][VISIBLE]]\n* [[file:tree-target.org][{label}]]\nbody\n")
    with Viewer(binary, [], width, root, arguments=[str(host)]) as viewer:
        viewer.wait_text("body")
        viewer.send(b"t")
        viewer.wait_text("Outline")
        row = next(i for i, line in enumerate(viewer.rows()) if "VISIBLE" in line[:tree_width])
        column = viewer.rows()[row].index("VISIBLE")
        viewer.send(f"\x1b[<35;{column + 1};{row + 1}M".encode())
        viewer.wait_for(lambda screen: "file:tree-target.org" in screen, "visible link cell")
        viewer.settle()
        viewer.send(f"\x1b[<35;{column + 1};{row + 2}M".encode())
        viewer.wait_for(lambda _: "file:tree-target.org" not in viewer.rows()[-1],
                        "unpainted wrapped tree link has no target")
        viewer.send(f"\x1b[<0;{column + 1};{row + 2}M\x1b[<0;{column + 1};{row + 2}m".encode())
        viewer.settle()
        assert "TREE_DESTINATION" not in viewer.text(), viewer.text()


def check_provider(binary: Path, root: Path, scratch: Path, width: int) -> None:
    from provider_navigation_check import Terminal
    command = [shutil.which("c"), "--root", str(root), "--lane", "peregrine", "list"]
    with Terminal(command, cwd=root / "src", width=width, scratch=scratch,
                  pere_binary=binary) as viewer:
        viewer.wait_screen()
        viewer.send(b"\x13The main agent")
        viewer.wait_for(lambda screen: any("Isearch" in row and "The main agent" in row
                                         for row in viewer.rows()), "sequence search query")
        viewer.send(b"\r")
        viewer.wait_for(lambda screen: "Isearch" not in screen and "The main agent" in
                        viewer.rows()[viewer.screen.cursor.y], "generated sequence body")
        viewer.send(b"\x0c\x0c")
        viewer.wait_for(lambda _: "sequence.o" in viewer.rows()[0], "generated linked header")
        before = viewer.frames
        click_header(viewer, "sequence.o")
        viewer.wait_for(lambda screen: viewer.frames > before and
                        "Forward execution plan" in screen and "sequence.org" in viewer.rows()[-2],
                        "generated header follows its physical file target")
        assert not (scratch / "open.log").exists()
    print(f"width {width}: generated provider header target passed", flush=True)


def check_summary(binary: Path, root: Path, scratch: Path, width: int) -> None:
    from provider_navigation_check import Terminal
    command = [shutil.which("c"), "--root", str(root), "--lane", "peregrine", "list"]
    with Terminal(command, cwd=root / "src", width=width, scratch=scratch,
                  pere_binary=binary) as viewer:
        viewer.wait_screen()
        viewer.send(b"\x13The main agent")
        viewer.wait_for(lambda screen: "Isearch" in screen and "The main agent" in screen,
                        "summary body search")
        viewer.send(b"\r")
        viewer.wait_for(lambda screen: "Isearch" not in screen and
                        "The main agent" in viewer.rows()[viewer.screen.cursor.y],
                        "summary search lands on body")
        viewer.send(b"\x1b[<65;20;8M" * 4)
        viewer.wait_for(lambda _: "peregrine :: cards:" in viewer.rows()[0], "sticky summary")
        deadline = time.monotonic() + 0.6
        while viewer.read_frame(deadline):
            pass
        labels = [label for label in ["started:", "todo:"] if label in viewer.rows()[0]]
        assert labels, viewer.text()
        check_link_faces(viewer, labels, "peregrine")
        before = viewer.frames
        click_header(viewer, "started:")
        viewer.wait_for(lambda screen: viewer.frames > before and "C487" in screen,
                        "summary count retains its section target")
        assert not (scratch / "open.log").exists()
    print(f"width {width}: generated summary link faces and targets passed", flush=True)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--provider-root", type=Path, help="also test live c list header links")
    parser.add_argument("--tree-hover", action="store_true", help="check tree link hover")
    parser.add_argument("--tree-follow", action="store_true", help="check tree link activation")
    args = parser.parse_args()
    scratch = Path.home() / ".cache/peregrine/scratch"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="c480-header-", dir=scratch) as temp:
        for width in [100, 54]:
            root = Path(temp) / str(width)
            root.mkdir()
            for suffix in ("org", "md"):
                check_fresh_hover_preview(args.binary.resolve(), root, width, suffix)
                if args.tree_hover:
                    check_tree_hover_preview(args.binary.resolve(), root, width, suffix)
                check_tree_pointer(args.binary.resolve(), root, width, suffix, follow=args.tree_follow)
            if args.tree_hover:
                check_tree_clipped_link(args.binary.resolve(), root, width)
            for preview in (False, True):
                check_tree_accept_retained_preview(args.binary.resolve(), root, width, preview=preview)
            check_tree_accept_source(args.binary.resolve(), root, width)
            check(args.binary.resolve(), root, width)
            if args.provider_root:
                provider_scratch = Path(temp) / f"provider-{width}"
                provider_scratch.mkdir()
                check_provider(args.binary.resolve(), args.provider_root.resolve(), provider_scratch, width)
                summary_scratch = Path(temp) / f"summary-{width}"
                summary_scratch.mkdir()
                check_summary(args.binary.resolve(), args.provider_root.resolve(), summary_scratch, width)


if __name__ == "__main__":
    main()
