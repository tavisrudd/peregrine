#!/usr/bin/env python3
"""Check directory separator matching in directory mode and standalone picking.

Uses the shared completed-frame PTY observer with isolated fixtures and homes.
Run with Python supplying pyte; visual review uses the private-tmux recipe.
"""
from __future__ import annotations

import argparse
from pathlib import Path
import tempfile

from core_event_check import Viewer
from pick_cli_check import Picker


def selected(view, label):
    return any("›" in row and label in row for row in view.rows())


def query(view, text, label, count):
    view.send(b"\x15" + text.encode())
    view.wait_for(lambda screen: f"Search: {text}" in screen
                  and f"{count} matches" in screen and selected(view, label),
                  f"query {text!r} focuses {label!r}")


def matching(view):
    query(view, "src", "src/", 4)
    view.send(b"/")
    view.wait_for(lambda screen: "Search: src/" in screen and "3 matches" in screen
                  and selected(view, "src/") and "leaf.rs" in screen,
                  "adding slash retains directory focus and preview")
    query(view, "pkg/src/", "src/", 1)
    view.send(b"\x15missing/")
    view.wait_for(lambda screen: "0 matches" in screen and "Search: missing/" in screen,
                  "unmatched directory query")
    assert not any("›" in row for row in view.rows()), view.text()
    query(view, "=src.rs", "src.rs", 1)
    view.wait_text("FILE_ONLY_BODY")
    query(view, "src/ # NEEDLE", "NEEDLE_LEAF_BODY", 1)
    view.wait_text("NEEDLE_LEAF_BODY")
    query(view, "src/", "src/", 3)
    view.send(b"\r")
    view.wait_for(lambda screen: "Search:" in screen and "leaf.rs" in screen
                  and "pkg/" not in screen and "src.rs" not in screen
                  and "Search: src/" not in screen,
                  "Enter descends into the focused directory")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/org-view"))
    args = parser.parse_args()
    binary = args.binary.resolve()
    cache = Path.home() / ".cache/org-view/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="directory-slash-", dir=cache) as temp:
        scratch = Path(temp)
        fixture = scratch / "fixture"
        (fixture / "src").mkdir(parents=True)
        (fixture / "pkg/src").mkdir(parents=True)
        (fixture / "src/leaf.rs").write_text("// NEEDLE_LEAF_BODY\n")
        (fixture / "src.rs").write_text("// FILE_ONLY_BODY\n")
        (fixture / "start.org").write_text("* Origin\nORIGIN_BODY\n")
        for width in (100, 54):
            ordinary = scratch / f"ordinary-{width}"
            ordinary.mkdir()
            with Viewer(binary, [fixture / "start.org"], width, ordinary, cwd=fixture) as view:
                view.wait_text("ORIGIN_BODY")
                view.send(b"xd")
                view.wait_text("Search:")
                matching(view)
                view.send(b"\x07")
                view.wait_for(lambda screen: "ORIGIN_BODY" in screen and "Search:" not in screen,
                              "cancel returns to origin")
            with Picker(binary, [str(fixture)], width,
                        scratch / f"picker-{width}", fixture) as view:
                view.wait_text("Search:")
                matching(view)
                view.send(b"\x1b[B")
                view.wait_for(lambda _screen: selected(view, "leaf.rs"), "file inside chosen directory")
                view.send(b"\r")
                assert view.finish() == b"src/leaf.rs\n"
            print(f"directory slash {width}x30: focus, preview, content, entry and picker output passed")


if __name__ == "__main__":
    main()
