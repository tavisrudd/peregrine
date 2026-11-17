#!/usr/bin/env python3
"""Check M-x eligibility and picker origin safety on completed terminal frames."""
import argparse
from pathlib import Path
import tempfile

from core_event_check import Viewer


def prompt_text(text: str, label: str) -> str:
    """The echo area from its LABEL row down, rows joined: a narrow terminal
    wraps a long prompt onto the next row, splitting the typed query."""
    rows = text.splitlines()
    start = next((i for i, row in enumerate(rows) if label in row), None)
    return "" if start is None else "".join(row.strip() for row in rows[start:])


def check(view: Viewer, command: str, available: bool) -> None:
    view.send(b"\x1bx")
    view.wait_text("M-x:")
    query = f"/{command}$/"
    view.send(query.encode())
    count = "1/1" if available else "0/0"
    view.wait_for(lambda text: any(count in row and "M-x:" in row and query in row
                                  for row in text.splitlines()),
                  f"{command} available={available}")
    view.send(b"\x07")
    view.wait_for(lambda text: "M-x:" not in text, "close palette")


def exercise(binary: Path, root: Path, width: int, scratch: Path) -> None:
    scratch.mkdir()
    with Viewer(binary, [root / "start.org"], width, scratch) as view:
        view.wait_text("ORIGIN_BODY")
        check(view, "directory-next-match", False)
        check(view, "org-cycle", True)
        check(view, "widen", False)
        check(view, "survey-yes", False)
        view.send(b"xd")
        view.wait_text("Search:")
        check(view, "directory-next-match", True)
        check(view, "org-cycle", False)
        check(view, "recenter-top-bottom", False)
        view.send(b"\x07")
        view.wait_for(lambda text: "ORIGIN_BODY" in text and "Search:" not in text,
                      "close ephemeral directory")
        view.execute("find-project-file")
        view.wait_text("Find file")
        view.send(b"example.rs")
        view.wait_text("fn sample")
        view.send(b"\x1bxx")
        view.wait_for(lambda text: "rsx" in prompt_text(text, "Find file")
                      and "M-x:" not in text, "M-x preserves the picker input owner")
        view.send(b"\x7f")
        view.wait_for(lambda text: "Find file" in text and "fn sample" in text
                      and "M-x:" not in text, "picker preview remains usable")
        view.send(b"\x07")
        view.wait_text("ORIGIN_BODY")
        view.execute("find-project-file")
        view.wait_text("Find file")
        view.send(b"example.rs")
        view.wait_text("fn sample")
        view.send(b"\r")
        view.wait_for(lambda text: "fn sample" in text and "Find file" not in text,
                      "open source")
        check(view, "org-cycle", False)
        check(view, "outline-hide-entry", True)
        check(view, "set-fill-column", False)
        check(view, "directory-mode", True)
        print(f"M-x {width}x30: mode/state filtering and picker origin passed")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/pere"))
    args = parser.parse_args()
    cache = Path.home() / ".cache/peregrine/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="command-availability-", dir=cache) as temporary:
        scratch = Path(temporary)
        root = scratch / "fixture"
        root.mkdir()
        (root / "start.org").write_text("* Start\nORIGIN_BODY\n")
        (root / "example.rs").write_text("fn sample() {\n    println!(\"sample\");\n}\n")
        for width in (100, 54):
            exercise(args.binary.resolve(), root, width, scratch / str(width))


if __name__ == "__main__":
    main()
