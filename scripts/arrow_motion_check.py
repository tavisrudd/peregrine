#!/usr/bin/env python3
"""Measure held-arrow stopping and counted movement on complete terminal frames.

Writes are timestamped separately from presented point changes. This observes
PTY arrival, not physical display or the instant the parser received each key.
"""
from pathlib import Path
import argparse
import re
import tempfile
import time
from core_event_check import Viewer


def selected_row(view):
    row = view.screen.cursor.y
    found = re.search(r"ROW (\d+)", view.rows()[row])
    return int(found.group(1)) if found else None


def move(view, forward, count, interval_ms, protocol):
    letter = b"B" if forward else b"A"
    start = selected_row(view)
    assert start is not None, view.text()
    target = start + (count if forward else -count)
    changes = []
    previous = start
    next_send = time.monotonic()
    for index in range(count):
        while view._read_frame(next_send):
            current = selected_row(view)
            if current != previous:
                changes.append((time.monotonic(), current))
                previous = current
        if protocol == "kitty":
            kind = b"1" if index == 0 else b"2"
            key = b"\x1b[1;1:" + kind + letter
        else:
            key = b"\x1b[" + letter
        view.send(key)
        last_send = time.monotonic()
        next_send = last_send + interval_ms / 1000
    if protocol == "kitty":
        view.send(b"\x1b[1;1:3" + letter)
    view.wait_for(lambda _: selected_row(view) == target, f"{count} counted {protocol} arrows")
    settled = time.monotonic()
    # Keep observing after reaching the counted target; extra motion fails.
    quiet_until = settled + .15
    while view._read_frame(quiet_until):
        assert selected_row(view) == target, "movement continued beyond admitted key count"
    return (settled - last_send) * 1000, len(changes)


def wheel_tail(view, count=20, interval_ms=8):
    def top_row():
        found = re.search(r"ROW (\d+)", view.text())
        return int(found.group(1)) if found else None

    previous = top_row()
    changed = None
    changes = 0
    next_send = time.monotonic()

    def observe():
        nonlocal previous, changed, changes
        current = top_row()
        if current != previous:
            previous = current
            changed = time.monotonic()
            changes += 1

    for _ in range(count):
        while view._read_frame(next_send):
            observe()
        view.send(b"\x1b[<65;4;8M")
        last_send = time.monotonic()
        next_send = last_send + interval_ms / 1000
    deadline = last_send + 8
    while time.monotonic() < deadline:
        quiet_until = (changed or last_send) + .25
        if not view._read_frame(min(deadline, quiet_until)):
            break
        observe()
    assert changed is not None, "wheel burst never moved the viewport"
    return max(0, changed - last_send) * 1000, changes


def exercise(binary, root, width, suffix, protocol, interval_ms):
    session = root / f"{width}-{suffix}-{protocol}-{interval_ms}"
    session.mkdir()
    with Viewer(binary, [root / f"motion.{suffix}"], width, session) as view:
        view.wait_text("ROW 00010")
        view.click("ROW 00010")
        view.wait_for(lambda _: selected_row(view) == 10, "initial proved point")
        inside, _ = move(view, True, 3, 40, protocol)
        down, frames = move(view, True, 90, interval_ms, protocol)
        view.send(b"ge")
        view.wait_text("ROW 00300")
        view.click("ROW 00300")
        view.wait_for(lambda _: selected_row(view) == 300, "bottom proved point")
        up, up_frames = move(view, False, 90, interval_ms, protocol)
        # A reversal is an ordering barrier; both deliberate runs survive.
        current = selected_row(view)
        view.send(b"\x1b[B" * 8 + b"\x1b[A" * 5)
        view.wait_for(lambda _: selected_row(view) == current + 3, "ordered reversal")
        wheel, wheel_frames = wheel_tail(view)
        print(f"{width} {suffix} {protocol} {interval_ms}ms: "
              f"interior={inside:.1f}ms down-tail={down:.1f}ms up-tail={up:.1f}ms "
              f"wheel-tail={wheel:.1f}ms observed-point-changes={frames}/{up_frames} "
              f"wheel-viewport-changes={wheel_frames}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/org-view"))
    parser.add_argument("--interval-ms", type=float, action="append")
    parser.add_argument("--protocol", choices=("legacy", "kitty"), action="append")
    args = parser.parse_args()
    scratch = Path.home() / ".cache/org-view/scratch"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="arrow-motion-", dir=scratch) as temporary:
        root = Path(temporary)
        text = "".join(f"// ROW {row:05d} alpha beta\n" for row in range(1, 301))
        (root / "motion.rs").write_text(text)
        (root / "motion.org").write_text("* Motion\n#+begin_src text\n" + text + "#+end_src\n")
        for width in (100, 54):
            for suffix in ("org", "rs"):
                for protocol in args.protocol or ("legacy", "kitty"):
                    for interval in args.interval_ms or (8, 4):
                        exercise(args.binary.resolve(), root, width, suffix, protocol, interval)


if __name__ == "__main__":
    main()
