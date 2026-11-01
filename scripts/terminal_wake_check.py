#!/usr/bin/env python3
"""Check terminal input stays live across overlapping worker-style SIGWINCH wakes.

Requires pyte. Pass one or more binaries, for example:

    python3 scripts/terminal_wake_check.py \
        --binary debug=target/debug/pere \
        --binary release=target/release/pere

Each attempt types a directory content query, interleaves SIGWINCH wakes with
immediate M-s/M-t input, then waits without writing to the terminal again.
"""

from __future__ import annotations

import argparse
import os
import pty
import re
from pathlib import Path
import signal
import tempfile
import subprocess
import termios

from core_event_check import Viewer
from directory_root_toggle_check import prompt_state


WIDTHS = (100, 54)
ATTEMPTS = 4
QUERY = "alpha.rs # FIRST SECOND"


def parse_binary(value: str) -> tuple[str, Path]:
    label, separator, path = value.partition("=")
    if not separator:
        path = label
        label = Path(path).parent.name or Path(path).name
    binary = Path(path).resolve()
    if not binary.is_file():
        raise argparse.ArgumentTypeError(f"binary does not exist: {binary}")
    return label, binary


def signal_wake(view: Viewer, count: int = 1) -> None:
    for _ in range(count):
        view.process.send_signal(signal.SIGWINCH)


def wake_result_ready(view: Viewer) -> bool:
    """Prove the query, scope and flat result rows on one completed frame."""
    if prompt_state(view) != (QUERY, len(QUERY)):
        return False
    rows = view.rows()
    prompt = next((row for row in rows if "Search:" in row), "")
    if view.width == 100 and not (
        "whole-file content" in prompt and "occurrences" in prompt
    ):
        return False
    # Each term occurs on a different line: line scope has no hits. The two
    # numbered rows below their file prove whole-file scope and flat view.
    for index in range(len(rows) - 2):
        if (rows[index].split()[-1:] == ["alpha.rs"]
                and re.fullmatch(r"[ ›]*1 // needle FIRST *", rows[index + 1])
                and re.fullmatch(r"[ ›]*2 // needle SECOND *", rows[index + 2])):
            return True
    return False


def exercise_attempt(binary: Path, width: int, attempt: int, scratch: Path) -> None:
    root = scratch / f"{binary.parent.name}-{width}-{attempt}"
    root.mkdir()
    origin = root / "start.org"
    origin.write_text("* Origin\nOrigin body.\n")
    (root / "alpha.rs").write_text("// needle FIRST\n// needle SECOND\n")

    with Viewer(binary, [origin], width, root) as view:
        view.wait_text("Origin body.")
        view.send(b"xd")
        view.wait_text("Search:")

        # The query, wake events and commands are sent without observing an
        # intermediate query frame. No terminal bytes are sent after M-t;
        # the following wait can complete only if both keys are dispatched.
        view.send(QUERY.encode())
        signal_wake(view)
        view.send(b"\x1bs")  # M-s: line content -> whole-file content.
        signal_wake(view, 2)
        view.send(b"\x1bt")  # M-t: tree -> flat occurrences.
        signal_wake(view)

        view.wait_for(
            lambda _screen: wake_result_ready(view),
            "query and immediate M-s/M-t after SIGWINCH wakes",
            timeout=4,
        )


def exercise_terminal_loss(binary: Path, width: int, scratch: Path) -> None:
    root = scratch / f"{binary.parent.name}-{width}-hangup"
    root.mkdir()
    origin = root / "start.org"
    origin.write_text("* Origin\nTerminal loss probe.\n")
    view = Viewer(binary, [origin], width, root)
    try:
        view.wait_text("Terminal loss probe.")
        master = view.master
        view.master = -1
        os.close(master)
        view.master = os.open("/dev/null", os.O_RDONLY)
        try:
            status = view.process.wait(timeout=5)
        except subprocess.TimeoutExpired as error:
            raise AssertionError("viewer did not exit after terminal loss") from error
        # Closing a PTY master can deliver SIGHUP before the hangup watcher
        # swaps fd 0. Either normal terminal-loss cleanup or the fatal SIGHUP
        # cleanup is valid, but the viewer must not remain blocked.
        if status not in (0, -signal.SIGHUP):
            raise AssertionError(f"terminal loss exited with status {status}")
    finally:
        view.close()


def exercise_fatal_signal(binary: Path, width: int, scratch: Path) -> None:
    root = scratch / f"{binary.parent.name}-{width}-fatal"
    root.mkdir()
    origin = root / "start.org"
    origin.write_text("* Origin\nFatal signal probe.\n")
    reference_master, reference_slave = pty.openpty()
    try:
        original_flags = termios.tcgetattr(reference_master)[3]
    finally:
        os.close(reference_master)
        os.close(reference_slave)
    with Viewer(binary, [origin], width, root) as view:
        view.wait_text("Fatal signal probe.")
        active_flags = termios.tcgetattr(view.master)[3]
        raw_terminal_flags = termios.ICANON | termios.ECHO
        if active_flags & raw_terminal_flags:
            raise AssertionError("viewer did not enter raw terminal mode")
        view.process.send_signal(signal.SIGTERM)
        try:
            status = view.process.wait(timeout=5)
        except subprocess.TimeoutExpired as error:
            raise AssertionError("viewer did not clean up after SIGTERM") from error
        if status != -signal.SIGTERM:
            raise AssertionError(f"SIGTERM cleanup exited with status {status}")
        restored_flags = termios.tcgetattr(view.master)[3]
        if (restored_flags & raw_terminal_flags) != (original_flags & raw_terminal_flags):
            raise AssertionError("SIGTERM cleanup did not restore terminal echo/canonical flags")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary",
        action="append",
        type=parse_binary,
        metavar="[LABEL=]PATH",
        help="debug or release binary; repeat to compare builds",
    )
    parser.add_argument("--width", type=int, choices=WIDTHS, action="append")
    parser.add_argument("--attempts", type=int, default=ATTEMPTS)
    args = parser.parse_args()
    if args.attempts < 1:
        parser.error("--attempts must be positive")
    binaries = args.binary or [parse_binary("debug=target/debug/pere")]
    widths = args.width or list(WIDTHS)

    scratch = Path.home() / ".cache/peregrine/scratch"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="terminal-wake-check-", dir=scratch) as temporary:
        root = Path(temporary)
        for binary_index, (label, binary) in enumerate(binaries):
            binary_root = root / f"binary-{binary_index}"
            binary_root.mkdir()
            for width in widths:
                failures: list[str] = []
                for attempt in range(args.attempts):
                    try:
                        exercise_attempt(binary, width, attempt, binary_root)
                    except AssertionError as error:
                        failures.append(f"attempt {attempt + 1}: {error}")
                        if len(failures) == 3:
                            break
                exercise_terminal_loss(binary, width, binary_root)
                exercise_fatal_signal(binary, width, binary_root)
                if failures:
                    raise AssertionError(
                        f"{label} width {width}: {len(failures)} of at most "
                        f"{args.attempts} wake overlaps failed; first failures:\n"
                        + "\n".join(failures)
                    )
                print(
                    f"{label} width {width}: {args.attempts} wake overlaps, "
                    "terminal loss and SIGTERM cleanup passed"
                )


if __name__ == "__main__":
    main()
