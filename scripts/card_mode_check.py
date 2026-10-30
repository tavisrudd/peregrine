#!/usr/bin/env python3
"""Check metadata-driven card title faces and replacement in completed frames."""
import argparse
import tempfile
from pathlib import Path
from core_event_check import Viewer


def title(viewer):
    return next(((row, text) for row, text in enumerate(viewer.rows())
                 if text.startswith("Title: ")), None)


def check(binary, root, width):
    original = ("#+title: Card review with a deliberately long original title and Unicode λ detail\n"
                "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C483\n:TODO_STATE: STARTED\n:END:\n"
                "* Body\nA paragraph that wraps naturally across phone and desktop widths.\n")
    path = root / "ordinary-name.org"
    path.write_text(original)
    faces = root / "faces.toml"
    faces.write_text('[faces]\norg-done = { fg = "#629c80" }\norg-todo-started = { fg = "#df8f40" }\n')
    with Viewer(binary, [path], width, root, extra_env={"PERE_FACES": str(faces)}) as viewer:
        viewer.wait_for(lambda _: title(viewer) and title(viewer)[1].startswith("Title: STARTED Card review"),
                        "initial card title")
        row, _ = title(viewer)
        started = viewer.screen.buffer[row][7].fg
        assert started == "df8f40"
        for state, color in [("DONE", "629c80"), ("FUTURE", "default"), (None, None)]:
            changed = original.replace("STARTED", state or "STARTED")
            if state is None:
                changed = changed.replace(":CARD_ID: C483\n", "")
            path.write_text(changed)
            viewer.wait_text("File changed")
            before = viewer.frames
            viewer.execute("reload-buffer")
            prefix = f"Title: {state} Card review" if state else "Title: Card review"
            viewer.wait_for(lambda _: viewer.frames > before and title(viewer)
                            and title(viewer)[1].startswith(prefix), "published metadata replacement")
            row, _ = title(viewer)
            if color is not None:
                assert viewer.screen.buffer[row][7].fg == color, (state, viewer.text(), viewer.screen.buffer[row][7])
        viewer.send(b"\x13paragraph")
        viewer.wait_text("Isearch")
        viewer.send(b"\x07")
        viewer.wait_for(lambda screen: "Isearch" not in screen, "cancelled ordinary search")
        before = viewer.frames
        viewer.resize(54 if width == 100 else 100, lambda _: title(viewer) is not None)
        viewer.wait_for(lambda _: viewer.frames > before and title(viewer), "resized ordinary title")
    print(f"PASS card title/reload/style/search/resize {width}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    scratch = Path.home() / ".cache/peregrine/scratch"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="card-mode-", dir=scratch) as name:
        for width in [100, 54]:
            root = Path(name) / str(width)
            root.mkdir()
            check(args.binary.resolve(), root, width)


if __name__ == "__main__":
    main()
