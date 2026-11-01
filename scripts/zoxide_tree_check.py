#!/usr/bin/env python3
"""Check the ordered zoxide tree and scope interactions in real terminals."""
from __future__ import annotations
import argparse
import json
from pathlib import Path
import tempfile
from core_event_check import Viewer
from directory_root_toggle_check import prompt_query
from pick_cli_check import Picker
from zoxide_check import (fixture, menu_open, menu_query, wait_menu, choose_focused,
                          standalone_launch, standalone_root_acceptance, directory_menu, settle, choose_stem)


def query(view: Viewer) -> str:
    for label in ("Zoxide:", "Zoxide projects:"):
        result = prompt_query(view, label)
        if result is not None:
            return result
    return ""


def selected(view: Viewer) -> str:
    return next((row for row in view.rows() if row.startswith("›")), "")


def tree_menu(binary: Path, start: Path, width: int, scratch: Path, env: dict) -> None:
    scratch.mkdir()
    with Viewer(binary, [start], width, scratch, cwd=start.parent, extra_env=env) as view:
        view.wait_text("ZOXIDE_ORIGIN_BODY")
        view.send(b"\x1bz")
        wait_menu(view)
        view.wait_for(lambda _: "zoxide-check-" in selected(view), "common ancestor initially focused")
        menu_query(view, "project-b")
        view.wait_text("space target/")
        settle(view)
        assert "space target/" in selected(view), view.text()
        # Existing directory preview remains separate from the ranked rows.
        view.wait_text("TARGET_ONE.org")
        view.send(b"\x1bp")
        view.wait_text("Zoxide projects:")
        view.wait_for(lambda _: "project-b/" in selected(view), "projects-only selects Git root")
        assert query(view) == "project-b", view.text()
        view.send(b"\x1bp")
        view.wait_for(lambda text: "Zoxide: " in text and "space target/" in selected(view),
                      "ordinary targets restored")
        view.send(b"\x15")
        menu_query(view, "project-")
        view.wait_for(lambda _: "zoxide-check-" in selected(view), "shared stem focus")
        view.send(b"\r")
        view.wait_for(lambda _: query(view) == "", "shared stem Enter clears narrowed query")
        settle(view)
        assert menu_open(view.text()), view.text()
        view.send(b"\x0c")
        view.wait_for(lambda _: query(view) == "project-", "C-l restores query")
        settle(view)
        assert "zoxide-check-" in selected(view), view.text()
        view.send(b"\x15")
        menu_query(view, "no-such-target")
        view.wait_text("0 matches")
        view.send(b"\r\r")
        settle(view)
        assert menu_open(view.text()) and query(view) == "no-such-target", view.text()
        view.send(b"\x07")
        view.wait_text("ZOXIDE_ORIGIN_BODY")


def grouped(binary: Path, start: Path, target: Path, width: int, scratch: Path, env: dict) -> None:
    scratch.mkdir()
    root = start.parent.parent.parent
    paths = [root / "project-b" / "space target", root / "project-a" / "nested-a",
             root / "project-b" / "other"]
    paths[-1].mkdir(exist_ok=True)
    choices = scratch / "choices"
    choices.write_text("".join(f"{path}\n" for path in paths))
    with Picker(binary, ["--zoxide", "--single", "--query", "project-", "--types", "directory",
                         "--format", "jsonl"], width, scratch / "pick", start.parent,
                extra_env={**env, "PERE_ZOXIDE_CHOICES": str(choices)}) as view:
        wait_menu(view)
        view.wait_text("other/")
        view.wait_text("nested-a/")
        settle(view)
        rows = view.rows()
        # On desktop only the left tree is compared. Phone previews are above it.
        if width == 54:
            rows = rows[next(i for i,row in enumerate(rows) if row.startswith("›")):]
        else:
            rows = [row[:width // 2] for row in rows]
        labels = [next(i for i,row in enumerate(rows) if label in row)
                  for label in ("project-b/", "space target/", "other/", "project-a/", "nested-a/")]
        assert labels == sorted(labels), view.text()
        assert sum("project-b/" in row for row in rows) == 1, view.text()
        assert not any("" in row or "📁" in row for row in rows), view.text()
        # Select a synthetic project ancestor, absent from the database.
        view.send(b"\x0e")
        view.wait_for(lambda _: "project-b/" in selected(view), "synthetic ancestor focus")
        choose_stem(view)
        view.wait_for(lambda text: not menu_open(text) and "Search:" in text, "ancestor chosen")
        settle(view)
        view.send(b"\r")
        record = json.loads(view.finish())
        assert record["kind"] == "directory" and record["path"] == str(root / "project-b"), record


def leaf_targets(binary: Path, start: Path, width: int, scratch: Path, env: dict) -> None:
    scratch.mkdir()
    root = start.parent.parent.parent
    projects = [root / "project-b", root / "project-a"]
    choices = scratch / "choices"
    choices.write_text("".join(f"{path}\n" for path in projects))
    for projects_only in (False,True):
        with Picker(binary, ["--zoxide", "--single", "--query", "project-", "--types", "directory",
                             "--format", "jsonl"], width, scratch / str(projects_only), start.parent,
                    extra_env={**env,"PERE_ZOXIDE_CHOICES":str(choices)}) as view:
            wait_menu(view)
            if projects_only:
                view.send(b"\x1bp")
                view.wait_text("Zoxide projects:")
            else:
                view.wait_for(lambda _: "zoxide-check-" in selected(view), "shared parent initially focused")
                view.send(b"\x0e")
            view.wait_for(lambda _: "project-b/" in selected(view), "project leaf focused")
            # Its physical preview has children, but the ranked tree has no
            # descendants of this target. One Enter must choose it.
            choose_focused(view)
            view.wait_for(lambda text: not menu_open(text) and "Search:" in text and "B_ROOT_ONLY.org" in text,
                          "one Enter chooses leaf among siblings")
            settle(view)
            view.send(b"\r")
            record = json.loads(view.finish())
            assert record["kind"] == "directory" and record["path"] == str(projects[0]), record


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    cache = Path.home() / ".cache/peregrine/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="zoxide-check-", dir=cache) as temporary:
        root = Path(temporary)
        start, _, target, env, log = fixture(root)
        for width in (100,54):
            tree_menu(args.binary.resolve(), start, width, root / f"tree-{width}", env)
            grouped(args.binary.resolve(), start, target, width, root / f"group-{width}", env)
            leaf_targets(args.binary.resolve(), start, width, root / f"leaves-{width}", env)
            standalone_launch(args.binary.resolve(), start, target, width, root / f"launch-{width}", env)
            standalone_root_acceptance(args.binary.resolve(), start, target, width, root / f"root-{width}", env)
            directory_menu(args.binary.resolve(), start, width, root / f"directory-{width}", env)
        assert all(json.loads(line) == ["query", "--list"] for line in log.read_text().splitlines())
    print("zoxide tree: desktop and phone checks passed")


if __name__ == "__main__":
    main()
