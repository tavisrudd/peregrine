#!/usr/bin/env python3
"""Observe asynchronous editor providers and exclusive terminal handoff in a PTY."""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import re
import tempfile
import time

from core_event_check import Viewer
from interaction_stats_check import wait_dump
from interaction_latency_check import command_name


class HandoffViewer(Viewer):
    def __init__(self, *args, **kwargs):
        self.raw = bytearray()
        super().__init__(*args, **kwargs)

    def _terminal_data(self, data):
        self.raw.extend(data)


def wait_file(view, path):
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        if path.exists() and path.stat().st_size:
            return
        view._read_frame(min(deadline, time.monotonic() + 0.05))
    raise AssertionError(f"editor did not publish {path.name}\n{view.text()}")


def point_line(view):
    row = view.rows()[view.screen.cursor.y]
    match = re.search(r"marker_(\d+)", row)
    return int(match.group(1)) if match else None


def check(binary, root, width, terminal, completion, failure=False, cancel=False, idle=False):
    root.mkdir()
    config = root / "config" / "peregrine"
    config.mkdir(parents=True)
    state = root / "state"
    state.mkdir()
    (config / "config.toml").write_text("[editor]\ndescribe=true\n")
    source = root / "source.rs"
    source.write_text("".join(f"let marker_{i:04} = {i};\n" for i in range(160)))
    stub = root / "provider.sh"
    started, release = root / "started", root / "release"
    arguments, answer = root / "arguments", root / "answer"
    body = (f"printf 'CHILD_OWNS_TERMINAL\\n'; IFS= read -r input; printf '%s' \"$input\" > '{answer}';\n"
            if terminal == "session" else
            f"while ! test -e '{release}'; do sleep 0.01; done;\n")
    stub.write_text(
        f"if test \"$1\" = --pere-editor-describe; then printf '%s\\n' "
        f"'{{\"version\":1,\"terminal\":\"{terminal}\",\"completion\":\"{completion}\"}}'; exit 0; fi\n"
        f"printf '%s\\n' \"$@\" > '{arguments}'; echo $$ > '{started}';\n"
        + body + f"exit {4 if failure else 0}\n"
    )
    env = {"XDG_CONFIG_HOME": str(config.parent), "XDG_STATE_HOME": str(state),
           "PERE_EDITOR": f"sh '{stub}'",
           "FZFX_EDITOR_HANDLE_POS_ARGS_LIKE": "emacs"}
    view = HandoffViewer(binary, [source], width, root, extra_env=env)
    child_pid = None
    try:
        view.wait_for(lambda text: "marker_0000" in text and not view.screen.cursor.hidden
                      and point_line(view) is not None,
                      "source readiness")
        for _ in range(3):
            before = point_line(view)
            view.send(b"\x1b[B")
            view.wait_for(lambda _: point_line(view) == before + 1, "source point movement")
        expected = point_line(view) + 1
        view.send(b"\x1b\r")
        wait_file(view, started)
        child_pid = int(started.read_text())
        assert arguments.read_text().splitlines() == [f"+{expected}:1", str(source)]
        if cancel:
            view.close()
            view = None
        elif terminal == "none":
            # Completion remains deliberately unresolved throughout this input.
            if idle:
                hold_until = time.monotonic() + 0.625
                while time.monotonic() < hold_until:
                    view._read_frame(min(hold_until, time.monotonic() + 0.05))
            else:
                before = expected - 1
                view.send(b"\x1b[B")
                view.wait_for(lambda _: point_line(view) == before + 1,
                              "movement while external provider is waiting")
            assert not release.exists()
            release.write_text("ready")
            view.wait_text("Editor open failed: Editor exited with status 4" if failure
                           else "Editor handoff completed")
            if idle:
                view.execute("interaction-stats-dump")
                _, report = wait_dump(view, state, set())
                commands = [r for r in report["trace"]["records"] if r["type"] == "command"
                            and command_name(r) == "core/open-in-editor"]
                assert len(commands) == 1, commands
                event_id = commands[0]["event_id"]
                sample = next(s for s in report["recent_samples"] if s["event_id"] == event_id)
                assert sample["outcome"] == "presented", sample
                assert sample["completed_result_us"] >= 600_000, sample
                assert sample["first_response_us"] is not None, sample
                assert sample["first_response_us"] < sample["completed_result_us"], sample
                print(f"TRACE width={width} event={event_id} "
                      f"first_feedback_us={sample['first_response_us']} "
                      f"completed_us={sample['completed_result_us']}")
        else:
            # The child receives these bytes; the viewer must not consume them.
            view.send(b"owned child input\n")
            wait_file(view, answer)
            assert answer.read_text() == "owned child input"
            view.wait_text("Editor handoff completed")
            assert point_line(view) == expected - 1
        if cancel:
            try:
                os.kill(child_pid, 0)
            except ProcessLookupError:
                pass
            else:
                raise AssertionError("cancelled terminal child was not reaped")
        print(f"PASS width={width} terminal={terminal} completion={completion} "
              f"failure={failure} cancel={cancel} idle={idle}")
    finally:
        if view is not None:
            (root / "screen.txt").write_text(view.text())
            view.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--width", type=int, action="append")
    args = parser.parse_args()
    cache = Path.home() / ".cache/peregrine"
    with tempfile.TemporaryDirectory(prefix="editor-handoff-", dir=cache) as directory:
        root = Path(directory)
        for width in args.width or [100, 54]:
            for index, case in enumerate([
                ("none", "detached", False, False, True),
                ("none", "detached", False, False, False),
                ("none", "await", False, False, False),
                ("none", "detached", True, False, False),
                ("session", "await", False, False, False),
                ("session", "await", False, True, False),
            ]):
                check(args.binary.resolve(), root / f"{width}-{index}", width, *case)


if __name__ == "__main__":
    main()
