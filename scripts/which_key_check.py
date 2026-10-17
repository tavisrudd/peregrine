#!/usr/bin/env python3
"""Check prefix menus through the real event loop at desktop and phone widths."""

import argparse
import re
import tempfile
from pathlib import Path

from core_event_check import Viewer
from interaction_stats_check import wait_dump


def footer(view: Viewer) -> str:
    return view.rows()[-1].strip()


def menu_shown(view: Viewer, prefix: str) -> bool:
    panel = "\n".join(view.rows()[view.height // 2:])
    return (footer(view).startswith(prefix) and ":" in panel
            and ("core/" in panel or "+prefix" in panel))


def page(view: Viewer) -> tuple[int, int]:
    found = re.search(r"(\d+)\s*(?:of|/)\s*(\d+)", footer(view))
    assert found, view.text()
    return int(found[1]), int(found[2])


def check_activation_timing(view: Viewer, state: Path) -> None:
    """Map activation ends before the deliberate delay; help setup still counts."""
    view.execute("interaction-stats-dump")
    _, report = wait_dump(view, state, set())
    view.wait_text("Saved interaction statistics")
    semantic = report["retained_event_contexts"]["records"]
    raw = report["trace"]["records"]
    prefixes = {record["event_id"] for record in semantic
                if record["type"] == "input_disposition" and record["status"] == "prefix"}
    prefixes &= {record["event_id"] for record in semantic
                 if record["type"] == "input_key" and record["key"] == "g"}
    timers = {record["event_id"] for record in raw
              if record["type"] == "attribute" and record["key"] == "ov.timer.reason"
              and record["value"] == "which-key"}
    assert len(prefixes) == len(timers) == 1, (prefixes, timers)
    prefix, timer = next(iter(prefixes)), next(iter(timers))
    ends = {record["event_id"]: record for record in semantic if record["type"] == "event_ended"}
    starts = {record["event_id"]: record for record in semantic if record["type"] == "event_started"}
    assert int(ends[prefix]["end_ns"]) < int(starts[timer]["at_ns"]), (
        "prefix activation includes the intentional help delay", ends[prefix], starts[timer])
    assert ends[prefix]["outcome"] in ("presented", "no_change"), ends[prefix]
    assert ends[timer]["outcome"] == "presented", ends[timer]
    phases = {record["phase"] for record in raw
              if record["type"] == "span" and record["event_id"] == timer
              and int(record["end_ns"]) > int(record["start_ns"])}
    assert "Composite" in phases and "Write" in phases, phases


def check(binary: Path, width: int) -> None:
    scratch = Path.home() / ".cache/org-view/scratch"
    with tempfile.TemporaryDirectory(prefix="which-key-", dir=scratch) as tmp:
        root = Path(tmp)
        for suffix, text in {
            "org": "* Alpha\n\nalpha marker\n\n* Tail\n\ntail marker\n",
            "md": "# Alpha\n\nalpha marker\n\n# Tail\n\ntail marker\n",
            "rs": "// Alpha\n\n// alpha marker\n\nfn tail_marker() {}\n",
        }.items():
            source = root / f"alpha.{suffix}"
            source.write_text(text)
            run = root / suffix
            run.mkdir()
            with Viewer(binary, [], width, run,
                        arguments=[str(source) + ":3:1"]) as view:
                view.wait_text("alpha marker")
                view.send(b"g")
                view.wait_for(lambda _: menu_shown(view, "g"), "qualified prefix choices")
                menu_row = next(row for row, text in enumerate(view.rows(), 1)
                                if ": core/" in text)
                # Covered rows cannot move point or scroll the underlying view.
                for button, ending in [(0, "M"), (0, "m"), (64, "M"), (35, "M")]:
                    view.send(f"\x1b[<{button};3;{menu_row}{ending}".encode())
                choices = view.rows()
                view.send(b"\x08")
                view.wait_for(lambda _: footer(view).startswith("g")
                              and view.rows() != choices, "panel input preserves prefix")
                view.send(b"\x07")
                view.wait_for(lambda _: not menu_shown(view, "g"), "prefix cancellation")

                # A short terminal makes the global window map span pages.
                view.height = 6
                view.resize(width, lambda screen: "alpha" in screen)
                view.send(b"\x18")
                view.wait_for(lambda _: menu_shown(view, "C-x"), "small prefix menu")
                first, pages = page(view)
                assert first == 1 and pages > 1, view.text()
                view.send(b"\x1b[6~")
                view.wait_for(lambda _: page(view)[0] == 2, "next menu page")
                view.send(b"\x1b[5~")
                view.wait_for(lambda _: page(view)[0] == 1, "previous menu page")
                before = view.rows()[view.height // 2:]
                view.send(b"\x08")
                view.wait_for(lambda _: footer(view).startswith("C-x")
                              and view.rows()[view.height // 2:] != before,
                              "legacy C-h help retains prefix")
                view.send(b"\x1b[104;5u")
                view.wait_for(lambda _: view.rows()[view.height // 2:] == before,
                              "CSI-u C-h returns to choices")
                view.send(b"\x07")
                view.wait_for(lambda _: not menu_shown(view, "C-x"), "paged menu cancellation")

                view.height = 30
                view.resize(width, lambda screen: "alpha marker" in screen)
                before = view.frames
                view.send(b"\x1b\r")
                view.wait_file_call("emacsclient")
                view.wait_for(lambda screen: view.frames > before and "alpha marker" in screen,
                              "viewer restored after editor handoff")
                assert f"+3:1 {source}" in view.open_log.read_text(), view.text()

                # Completion dispatches the real command and removes the panel.
                view.send(b"\x18")
                view.wait_for(lambda _: menu_shown(view, "C-x"), "window prefix menu")
                view.send(b"3")
                view.wait_for(lambda screen: "│" in screen
                              and not menu_shown(view, "C-x"), "prefix command dispatch")
                before = view.frames
                view.send(b"\x18o")
                view.wait_for(lambda _: view.frames > before
                              and not menu_shown(view, "C-x"), "focus clears prefix menu")
                assert view.process.poll() is None
    print(f"which-key event checks passed at width {width}", flush=True)


def check_timing(binary: Path, width: int) -> None:
    scratch = Path.home() / ".cache/org-view/scratch"
    with tempfile.TemporaryDirectory(prefix="prefix-timing-", dir=scratch) as tmp:
        root = Path(tmp)
        for suffix, content in {
            "org": "* Alpha\n\nalpha marker\n",
            "md": "# Alpha\n\nalpha marker\n",
            "rs": "// Alpha\n\n// alpha marker\nfn tail_marker() {}\n",
        }.items():
            source = root / f"alpha.{suffix}"
            source.write_text(content)
            timing = root / suffix
            timing.mkdir()
            state = timing / "state"
            with Viewer(binary, [], width, timing,
                        arguments=[str(source)],
                        extra_env={"XDG_STATE_HOME": str(state)}) as view:
                view.wait_text("alpha marker")
                view.send(b"g")
                view.wait_for(lambda _: menu_shown(view, "g"), "timed prefix choices")
                view.send(b"\x07")
                view.wait_for(lambda _: not menu_shown(view, "g"), "timed prefix cancellation")
                check_activation_timing(view, state)
    print(f"prefix activation timing checks passed at width {width}", flush=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/org-view"))
    parser.add_argument("--widths", default="100,54")
    parser.add_argument("--timing-only", action="store_true",
                        help="check activation/help event boundaries without menu resize cases")
    args = parser.parse_args()
    for width in map(int, args.widths.split(",")):
        if not args.timing_only:
            check(args.binary.resolve(), width)
        check_timing(args.binary.resolve(), width)


if __name__ == "__main__":
    main()
