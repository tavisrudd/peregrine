#!/usr/bin/env python3
"""Check directory occurrence selection, preview and opening on complete PTY frames."""
from pathlib import Path
import argparse
import tempfile
from core_event_check import Viewer
from directory_content_check import preview_match_style


def exercise(binary, root, width):
    session = root / f"session-{width}"
    session.mkdir()
    with Viewer(binary, [root / "start.org"], width, session) as view:
        view.wait_text("Origin body.")
        view.send(b"xd")
        view.wait_text("Search:")
        view.send(b"alpha.rs # needle")
        view.wait_for(lambda screen: "1 matches" in screen and "line content" in screen
                      and preview_match_style(view, "HIT_ONE") == ("ffffff", "8b0000"), "tree first hit")
        view.send(b"\x1bt")
        view.wait_for(lambda screen: "2 matches" in screen and "occurrences" in screen
                      and "HIT_TWO" in screen, "flat occurrence rows")
        view.send(b"\x13")
        view.wait_for(lambda screen: preview_match_style(view, "HIT_TWO") == ("ffffff", "8b0000"), "second occurrence preview")
        other = 54 if width == 100 else 100
        view.resize(other, lambda screen: "occurrences" in screen
                    and preview_match_style(view, "HIT_TWO") == ("ffffff", "8b0000"))
        view.resize(width, lambda screen: "occurrences" in screen
                    and preview_match_style(view, "HIT_TWO") == ("ffffff", "8b0000"))
        view.send(b"\r")
        view.wait_for(lambda screen: "Search:" not in screen and "HIT_TWO" in screen, "open selected occurrence")
        view.send(b"q")
        view.wait_for(lambda screen: "Origin body." in screen and "Search:" not in screen, "return skips ephemeral directory")
        view.send(b"xd")
        view.wait_text("Search:")
        view.send(b"split.rs # alpha beta")
        view.wait_for(lambda screen: "Search: split.rs # alpha beta" in screen and "0 matches" in screen, "line-scope query")
        view.send(b"\x1bs")
        view.wait_for(lambda screen: "1 matches" in screen and "whole-file content" in screen, "whole-file tree result")
        view.send(b"\x1bt")
        view.wait_for(lambda screen: "2 matches" in screen and "whole-file content" in screen
                      and "occurrences" in screen, "whole-file positive lines")
        view.send(b"\x15split.rs # !absent")
        view.wait_for(lambda screen: "1 matches" in screen and "occurrences" in screen, "negative-only file result")
        view.send(b"\x15alpha.rs")
        view.wait_for(lambda screen: "Search: alpha.rs" in screen and "occurrences" not in screen.splitlines()[0]
                      and "HIT_ONE" in screen, "filename-only tree and preview")
        view.send(b"\x07")
        view.wait_text("Origin body.")
        view.send(b"xfalpha.rs")
        view.wait_for(lambda screen: "Find file" in screen and "HIT_ONE" in screen, "ordinary find-file preview")
        view.send(b"\x07")
        view.wait_text("Origin body.")
        print(f"directory occurrences {width}: preview, resize, opening, scopes and find-file passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/org-view"))
    args = parser.parse_args()
    cache = Path.home() / ".cache/org-view/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="directory-occurrences-", dir=cache) as temporary:
        root = Path(temporary)
        (root / "start.org").write_text("* Origin\nOrigin body.\n")
        (root / "alpha.rs").write_text("// needle needle HIT_ONE\n" + "// filler\n" * 80 + "// needle HIT_TWO\n")
        (root / "split.rs").write_text("// alpha\n// beta\n")
        for width in (100, 54):
            exercise(args.binary.resolve(), root, width)


if __name__ == "__main__":
    main()
