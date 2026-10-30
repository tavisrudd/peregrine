#!/usr/bin/env python3
"""Check prepared directory paths, project emphasis and navigation in real terminals."""
import argparse
from pathlib import Path
import tempfile

from core_event_check import Viewer


def root_row(view: Viewer, label: str) -> int:
    return next(row for row, text in enumerate(view.rows())
                if label in text and not any(branch in text for branch in "├└│"))


def exercise(binary: Path, scratch: Path, width: int) -> None:
    scratch.mkdir()
    home = scratch / "home"
    project = home / "project"
    child = project / "子-é"
    child.mkdir(parents=True)
    (project / ".git").mkdir()
    (project / "start.org").write_text("* Start\nPATH_ORIGIN\n")
    (child / "child.org").write_text("* Child\nPATH_CHILD\n")
    with Viewer(binary, [project / "start.org"], width, scratch,
                extra_env={"HOME": str(home)}) as view:
        view.wait_text("PATH_ORIGIN")
        view.send(b"xd")
        view.wait_text("~/project/")
        row = root_row(view, "~/project/")
        column = view.rows()[row].index("~/project/") + 2
        normal = view.screen.buffer[row][column].fg
        assert normal != "c57bdb", view.text()
        view.send("子-é/".encode())
        view.wait_for(lambda text: "matches" in text and
                      any("›" in row and "子-é/" in row for row in view.rows()),
                      "Unicode directory selected")
        view.send(b"\r")
        view.wait_text("~/project/子-é/")
        row = root_row(view, "~/project/子-é/")
        column = view.rows()[row].index("~/project/") + 2
        assert view.screen.buffer[row][column].fg == "c57bdb", view.text()
        assert view.screen.buffer[row][column + len("project")].fg == normal, view.text()
        # Move away first so a rejected root click cannot pass this check.
        view.send(b"\x1b[B")
        view.wait_for(lambda text: "PATH_CHILD" in text and
                      any("›" in line and "child.org" in line for line in view.rows()),
                      "child selection and preview")
        row = root_row(view, "~/project/子-é/")
        # The root row keeps its pointer identity after its displayed label changes.
        view.send(f"\x1b[<0;2;{row + 1}M\x1b[<0;2;{row + 1}m".encode())
        view.wait_for(lambda text: "PATH_CHILD" not in text and
                      "›" in view.rows()[root_row(view, "~/project/子-é/")],
                      "full-path root remains pointer selectable")
        view.send(b"\x1b.")
        view.wait_for(lambda text: "~/project/子-é/" not in text and "~/project/" in text,
                      "root toggle restores the project path")
        row = root_row(view, "~/project/")
        column = view.rows()[row].index("~/project/") + 2
        assert view.screen.buffer[row][column].fg == normal, view.text()
    outside = scratch / "outside"
    outside.mkdir()
    session = scratch / "outside-session"
    session.mkdir()
    with Viewer(binary, [outside], width, session, extra_env={"HOME": str(home)}) as view:
        expected = str(outside)[:width - 5]
        view.wait_text(expected)
        row = root_row(view, expected)
        assert all(view.screen.buffer[row][column].fg != "c57bdb"
                   for column in range(width)), view.text()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    cache = Path.home() / ".cache/peregrine/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="directory-path-", dir=cache) as temporary:
        for width in (100, 54):
            exercise(args.binary.resolve(), Path(temporary) / str(width), width)
    print("Directory path, project face, Unicode descent, pointer and root checks passed at 100 and 54 columns.")


if __name__ == "__main__":
    main()
