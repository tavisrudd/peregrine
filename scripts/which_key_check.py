#!/usr/bin/env python3
"""Check prefix menus through the real event loop at desktop and phone widths."""

import argparse
import re
import tempfile
from pathlib import Path

from core_event_check import Viewer


def footer(view: Viewer) -> str:
    return view.rows()[-1].strip()


def menu_shown(view: Viewer, prefix: str) -> bool:
    panel = "\n".join(view.rows()[view.height // 2:])
    return (footer(view).startswith(prefix) and ":" in panel
            and ("core/" in panel or "+prefix" in panel))


def page(view: Viewer) -> tuple[int, int]:
    found = re.search(r"(\d+)\s*(?:of|/)\s*(\d+)", footer(view))
    assert found, view.text()
    return int(found[1]), int(found[2])


def check(binary: Path, width: int) -> None:
    scratch = Path.home() / ".cache/org-view/scratch"
    with tempfile.TemporaryDirectory(prefix="which-key-", dir=scratch) as tmp:
        root = Path(tmp)
        for suffix, text in {
            "org": "* Alpha\n\nalpha marker\n\n* Tail\n\ntail marker\n",
            "md": "# Alpha\n\nalpha marker\n\n# Tail\n\ntail marker\n",
            "rs": "// Alpha\n\n// alpha marker\n\nfn tail_marker() {}\n",
        }.items():
            source = root / f"alpha.{suffix}"
            source.write_text(text)
            run = root / suffix
            run.mkdir()
            with Viewer(binary, [], width, run,
                        arguments=[str(source) + ":3:1"]) as view:
                view.wait_text("alpha marker")
                view.send(b"g")
                view.wait_for(lambda _: menu_shown(view, "g"), "qualified prefix choices")
                menu_row = next(row for row, text in enumerate(view.rows(), 1)
                                if ": core/" in text)
                # Covered rows cannot move point or scroll the underlying view.
                for button, ending in [(0, "M"), (0, "m"), (64, "M"), (35, "M")]:
                    view.send(f"\x1b[<{button};3;{menu_row}{ending}".encode())
                choices = view.rows()
                view.send(b"\x08")
                view.wait_for(lambda _: footer(view).startswith("g")
                              and view.rows() != choices, "panel input preserves prefix")
                view.send(b"\x07")
                view.wait_for(lambda _: not menu_shown(view, "g"), "prefix cancellation")

                # A short terminal makes the global window map span pages.
                view.height = 6
                view.resize(width, lambda screen: "alpha" in screen)
                view.send(b"\x18")
                view.wait_for(lambda _: menu_shown(view, "C-x"), "small prefix menu")
                first, pages = page(view)
                assert first == 1 and pages > 1, view.text()
                view.send(b"\x1b[6~")
                view.wait_for(lambda _: page(view)[0] == 2, "next menu page")
                view.send(b"\x1b[5~")
                view.wait_for(lambda _: page(view)[0] == 1, "previous menu page")
                before = view.rows()[view.height // 2:]
                view.send(b"\x08")
                view.wait_for(lambda _: footer(view).startswith("C-x")
                              and view.rows()[view.height // 2:] != before,
                              "legacy C-h help retains prefix")
                view.send(b"\x1b[104;5u")
                view.wait_for(lambda _: view.rows()[view.height // 2:] == before,
                              "CSI-u C-h returns to choices")
                view.send(b"\x07")
                view.wait_for(lambda _: not menu_shown(view, "C-x"), "paged menu cancellation")

                view.height = 30
                view.resize(width, lambda screen: "alpha marker" in screen)
                before = view.frames
                view.send(b"\x1b\r")
                view.wait_file_call("emacsclient")
                view.wait_for(lambda screen: view.frames > before and "alpha marker" in screen,
                              "viewer restored after editor handoff")
                assert f"+3:1 {source}" in view.open_log.read_text(), view.text()

                # Completion dispatches the real command and removes the panel.
                view.send(b"\x18")
                view.wait_for(lambda _: menu_shown(view, "C-x"), "window prefix menu")
                view.send(b"3")
                view.wait_for(lambda screen: "│" in screen
                              and not menu_shown(view, "C-x"), "prefix command dispatch")
                before = view.frames
                view.send(b"\x18o")
                view.wait_for(lambda _: view.frames > before
                              and not menu_shown(view, "C-x"), "focus clears prefix menu")
                assert view.process.poll() is None
    print(f"which-key event checks passed at width {width}", flush=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/org-view"))
    parser.add_argument("--widths", default="100,54")
    args = parser.parse_args()
    for width in map(int, args.widths.split(",")):
        check(args.binary.resolve(), width)


if __name__ == "__main__":
    main()
