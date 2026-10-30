#!/usr/bin/env python3
"""Check fixed-origin isearch result faces through completed terminal frames."""
import argparse
import re
import tempfile
from pathlib import Path

from core_event_check import Viewer

ORDINARY = "7d8088"
WRAPPED = "dbb559"


def result_faces(viewer: Viewer) -> list[tuple[int, str]]:
    result = []
    for row, text in enumerate(viewer.rows()):
        match = re.match(r"[ »]+(?P<line>\d+)\s+.*needle", text)
        if match:
            result.append((int(match['line']), viewer.screen.buffer[row][match.start('line')].fg))
    return sorted(result)


def expected(reverse: bool, origin: int = 4) -> list[tuple[int, str]]:
    return [(line, WRAPPED if (line > origin if reverse else line < origin) else ORDINARY)
            for line in (2, 4, 4, 6)]


def check(binary: Path, root: Path, suffix: str, width: int, reverse: bool) -> None:
    prefix = "- " if suffix == "org" else "// "
    text = ("* Heading\n" if suffix == "org" else "// Heading\n") + "\n".join(
        prefix + row for row in ("needle BEFORE", "gap", "needle ORIGIN needle", "gap", "needle AFTER")) + "\n"
    origin = root / f"origin.{suffix}"
    origin.write_text(text)
    with Viewer(binary, [origin], width, root,
                arguments=["--jump", "line:4", str(origin)],
                extra_env={"PERE_FACES": str(root / "faces.toml")}) as viewer:
        viewer.wait_text("needle ORIGIN")
        point = (viewer.screen.cursor.x, viewer.screen.cursor.y)
        viewer.send((b"\x12" if reverse else b"\x13") + b"needle")
        viewer.wait_for(lambda screen: "Isearch" in screen and "needle" in screen.split("Isearch")[-1]
                        and result_faces(viewer) == expected(reverse), "initial origin faces")
        for _ in range(9):
            before = viewer.frames
            viewer.send(b"\x12" if reverse else b"\x13")
            viewer.wait_for(lambda _: viewer.frames > before
                            and result_faces(viewer) == expected(reverse), "stepped result faces")
        before = viewer.frames
        viewer.send(b"\x13" if reverse else b"\x12")
        viewer.wait_for(lambda _: viewer.frames > before and result_faces(viewer) == expected(not reverse),
                        "direction change keeps origin")
        viewer.send(b" ORIGIN")
        viewer.wait_for(lambda _: result_faces(viewer) == [(4, ORDINARY)] * 3, "narrowed origin-line faces")
        viewer.send(b"\x7f" * 7)
        viewer.wait_for(lambda _: result_faces(viewer) == expected(not reverse), "broadened origin faces")
        before = viewer.frames
        viewer.resize(54 if width == 100 else 100, lambda _: result_faces(viewer) == expected(not reverse))
        viewer.wait_for(lambda _: viewer.frames > before and result_faces(viewer) == expected(not reverse),
                        "resized origin faces")
        viewer.send(b"\x07")
        viewer.wait_for(lambda screen: "Isearch" not in screen, "cancelled search")
        # The source checkpoint remains on the original physical line.
        assert "needle ORIGIN" in viewer.rows()[viewer.screen.cursor.y], viewer.text()
        if viewer.width == width:
            assert (viewer.screen.cursor.x, viewer.screen.cursor.y) == point, viewer.text()
    print(f"PASS isearch origin faces {suffix} {width} reverse={reverse}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    scratch = Path.home() / ".cache/peregrine/scratch"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="isearch-origin-", dir=scratch) as name:
        for suffix in ("org", "rs"):
            for width in (100, 54):
                for reverse in (False, True):
                    root = Path(name) / f"{suffix}-{width}-{reverse}"
                    root.mkdir()
                    check(args.binary.resolve(), root, suffix, width, reverse)


if __name__ == "__main__":
    main()
