#!/usr/bin/env python3
"""Compare file-picker and directory preview transitions on complete PTY frames.

Requires pyte. Wall observations include terminal replay and host scheduling.
The control is observed, while candidate frames must retain a whole preview.
"""
from __future__ import annotations

import argparse
import itertools
import json
from pathlib import Path
import tempfile
import time

from core_event_check import Viewer


class PreviewViewer(Viewer):
    def __init__(self, *args):
        super().__init__(*args)
        self.observed: list[str] = []

    def _read_frame(self, deadline: float) -> bool:
        ready = super()._read_frame(deadline)
        if ready:
            self.observed.append(self.text())
        return ready


def exercise(binary: Path, root: Path, width: int, mode: str,
             scratch: Path, enforce: bool) -> dict:
    scratch.mkdir()
    view = PreviewViewer(binary, [root / "start.org"], width, scratch)
    try:
        view.wait_text("Origin body.")
        view.execute("directory-mode" if mode == "directory" else "find-project-file")
        if mode == "directory":
            view.wait_for(lambda screen: any(label in screen for label in ("Search:", "Find files:", "Directory:")),
                          "directory query")
            prompt = next(label for label in ("Search:", "Find files:", "Directory:") if label in view.text())
        else:
            prompt = "Find file"
            view.wait_text(prompt)
        view.send(b"preview-file")
        view.wait_for(lambda screen: "preview-file" in screen
                      and ("2 matches" in screen if mode == "directory"
                           else "1/2" in screen)
                      and "BODY_ALPHA" in screen, "filtered alpha selection and preview")
        initial = len(view.observed)
        elapsed = []
        # Revisit the same two loaded providers, then resize them in place.
        for key, marker in ((b"\x1b[B", "BODY_BRAVO"),
                            (b"\x1b[A", "BODY_ALPHA"),
                            (b"\x1b[B", "BODY_BRAVO")):
            began = time.monotonic()
            view.send(key)
            view.wait_text(marker)
            elapsed.append((time.monotonic() - began) * 1000)
        transitions = view.observed[initial:]
        missing = sum("BODY_ALPHA" not in screen and "BODY_BRAVO" not in screen
                      for screen in transitions)
        placeholder = sum(any(line.strip() == "Preview" for line in screen.splitlines())
                          for screen in transitions)
        if enforce:
            assert not missing, f"{mode} width {width}: {missing} blank preview frames"
            assert not placeholder, f"{mode} width {width}: Preview placeholder flashed"
        def ready_layout(screen: str, target_width: int) -> bool:
            if prompt not in screen or "BODY_BRAVO" not in screen:
                return False
            if mode == "directory":
                # A queued pre-resize frame can corrupt the resized emulator.
                # Require the actual tree/preview arrangement before continuing.
                root_rows = [row for row, line in enumerate(screen.splitlines())
                             if line.rstrip().endswith(f"{root.name}/")]
                return bool(root_rows) and ((root_rows[0] > 2) == (target_width == 54))
            return True

        other_width = 54 if width == 100 else 100
        view.resize(other_width, lambda screen: ready_layout(screen, other_width))
        view.resize(width, lambda screen: ready_layout(screen, width))
        # Enter on the next selection must accept that target, not the old display.
        before_accept = view.frames
        view.send(b"\x1b[A\r")
        view.wait_for(lambda screen: view.frames > before_accept
                      and prompt not in screen and "BODY_ALPHA" in screen,
                      "accept current selection")
        # Directory return skips the closed view; historical controls may retain it.
        return_error = None
        if mode == "directory":
            view.send(b"q")
            try:
                view.wait_for(lambda screen: ("Origin body." in screen and prompt not in screen)
                              or (not enforce and f"{prompt} preview-file" in screen
                                  and "BODY_ALPHA" in screen), "directory return",
                              timeout=8 if enforce else 2)
            except AssertionError as error:
                if enforce:
                    raise
                # C410 tracks this preexisting control failure. Preserve the
                # observation; it does not erase successful transition samples.
                return_error = str(error)
            if return_error is None and prompt in view.text():
                view.send(b"\x07")
        else:
            view.send(b"q")
            view.wait_text("Origin body.")
            view.execute("find-project-file")
            view.wait_text("Find file")
            view.send(b"preview-file")
            view.wait_text("BODY_ALPHA")
            view.send(b"\x07")
        if return_error is None:
            view.wait_for(lambda screen: "Origin body." in screen and prompt not in screen,
                          "cancel restores origin")
        return {"width": width, "mode": mode, "selection_to_preview_ms": elapsed,
                "transition_frames": len(transitions), "blank_frames": missing,
                "placeholder_frames": placeholder, "return_error": return_error}
    finally:
        view.close()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--control", type=Path)
    parser.add_argument("--rounds", type=int, default=6)
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("rounds must be positive")
    cache = Path.home() / ".cache/peregrine"
    cache.mkdir(parents=True, exist_ok=True)
    arms = {"candidate": args.binary.resolve()}
    if args.control:
        arms |= {"control": args.control.resolve(), "control-null": args.control.resolve()}
    orders = list(itertools.permutations(arms))
    report = {"binaries": {key: str(value) for key, value in arms.items()},
              "observations": []}
    with tempfile.TemporaryDirectory(prefix="preview-check-", dir=cache) as temp:
        scratch = Path(temp)
        root = scratch / "fixture"
        root.mkdir()
        (root / "start.org").write_text("* Start\nOrigin body.\n")
        for label in ("alpha", "bravo"):
            (root / f"preview-file-{label}.org").write_text(
                f"* {label}\nBODY_{label.upper()}\n" + "Body.\n" * 100)
        for round_index in range(-1, args.rounds):
            for arm in orders[round_index % len(orders)]:
                for width in (100, 54):
                    for mode in ("file", "directory"):
                        try:
                            sample = exercise(arms[arm], root, width, mode,
                                              scratch / f"{round_index}-{arm}-{width}-{mode}",
                                              arm == "candidate")
                        except AssertionError as error:
                            raise AssertionError(
                                f"round {round_index} {arm} {mode} width {width}: {error}"
                            ) from error
                        if round_index >= 0:
                            report["observations"].append(
                                {"round": round_index, "arm": arm, **sample})
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
