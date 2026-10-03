#!/usr/bin/env python3
"""Reproduce C311's historical staged Markdown recipe or its genuine-fold variant.

Generate only (no third-party Python packages needed):
  python3 scripts/reproduce_stage_point.py --generate unique.md

Compare an existing executable in two sequential pseudo-terminal runs:
  python3 scripts/reproduce_stage_point.py --binary /path/to/org-view --out /path/to/new-run

The default recipe preserves the pre-C313 RET writes, which do not fold this
link-free fixture. --recipe genuine-fold replaces those writes with Left.
Quiet terminal output is a presentation heuristic, not a stage-completion
barrier. A differing capture is an observation, not proof of a runtime cause;
matching captures do not close the timing-sensitive bug. Replay requires pyte.
"""

import argparse
import json
import struct
import termios
from pathlib import Path


# Frozen recipe from scripts/frame_check.py at 72a549b, before C313.
# Spell out its bytes so later key aliases cannot change this reproduction.
KEYS = {
    "page-down": "\x1b[6~",
    "levels-1": "f1",
    "tab": "\t",
    "narrow": "z",
    "fold": "\r",
    "levels-0": "f0",
    "drawers": "d",
    "shifttab": "\x1b[Z",
    "held-down": "\x1b[B",
}
STEPS = [
    ("page-down", 3, 0.05),
    (("narrower", "levels-1"), 1, 0.0),
    (("wider", "tab"), 1, 0.0),
    (("narrower", "narrow"), 1, 0.0),
    (("wider", "narrow"), 1, 0.0),
    (("fold", "levels-0"), 1, 0.0),
    (("drawers", "shifttab"), 1, 0.0),
    (("narrower", "shifttab", "held-down", "fold"), 1, 0.0),
    (("wider", "drawers", "levels-0"), 1, 0.0),
]


def markdown_fixture() -> str:
    sections = []
    for section in range(160):
        paragraph = " ".join(
            f"Paragraph-{section:03d}-{part:02d} Unicode 漢字 width wrapping."
            for part in range(15)
        )
        sections.append(f"# Section {section:03d} 漢字\n\n{paragraph}\n")
    return "\n".join(sections)


def recipe(genuine_fold: bool) -> list:
    keys = {**KEYS, "fold": "\x1b[D" if genuine_fold else "\r"}

    def action(name: str) -> str:
        return name if name in ("narrower", "wider") else keys[name]

    return [
        (tuple(action(name) for name in names) if isinstance(names, tuple)
         else action(names), repeats, interval)
        for names, repeats, interval in STEPS
    ]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--generate", type=Path, help="write only the Markdown fixture")
    parser.add_argument("--binary", type=Path, help="existing viewer executable; never builds it")
    parser.add_argument("--out", type=Path, help="new directory for disposable replay output")
    parser.add_argument("--recipe", choices=("historical", "genuine-fold"), default="historical")
    parser.add_argument("--width", type=int, default=54)
    parser.add_argument("--height", type=int, default=30)
    args = parser.parse_args()
    if args.generate:
        if args.binary or args.out:
            parser.error("--generate cannot be combined with --binary or --out")
        with args.generate.open("x", encoding="utf-8") as output:
            output.write(markdown_fixture())
        return 0
    if not args.binary or not args.out:
        parser.error("replay requires --binary and --out")
    if args.width <= 6 or args.height < 4:
        parser.error("width must exceed the six-column resize and height must be at least four")
    binary = args.binary.resolve(strict=True)
    # Import lazily: fixture generation and --help work without pyte.
    import frame_check as observer

    args.out.mkdir(parents=True, exist_ok=False)
    document = args.out / "unique.md"
    document.write_text(markdown_fixture(), encoding="utf-8")
    runs = recipe(args.recipe == "genuine-fold")
    summaries = {}
    final = {}
    original_ioctl = observer.fcntl.ioctl
    geometry = []

    def ioctl(fd, request, *values):
        result = original_ioctl(fd, request, *values)
        if request == termios.TIOCSWINSZ:
            actual = original_ioctl(fd, termios.TIOCGWINSZ, bytes(8))
            geometry.append({"requested": struct.unpack("HHHH", values[0])[:2],
                             "observed": struct.unpack("HHHH", actual)[:2]})
        return result

    observer.fcntl.ioctl = ioctl
    try:
        for name, steps in (("burst", runs), ("sequential", observer.one_at_a_time(runs))):
            geometry.clear()
            capture = observer.capture(binary, document, args.width, args.height, steps)
            report = observer.Report(name)
            frames = observer.frames(capture, args.width, args.height, report)
            (args.out / f"{name}.raw").write_bytes(capture.raw)
            if not frames:
                raise RuntimeError(f"{name}: no synchronized frame captured")
            final[name] = frames[-1]
            summaries[name] = {
                "reads": capture.reads, "key_times": capture.keys, "steps": steps,
                "geometry_rows_columns": geometry.copy(), "frames": len(frames),
                "rows": frames[-1].rows, "fg": frames[-1].fg, "bg": frames[-1].bg,
                "current_rows": observer.current_rows(frames[-1], *observer.layout(frames[-1])),
                "echo": frames[-1].rows[-1], "observer_findings": report.findings,
            }
            (args.out / f"{name}.json").write_text(json.dumps(summaries[name], indent=2) + "\n")
    finally:
        observer.fcntl.ioctl = original_ioctl
    different = [y for y in range(args.height - 1)
                 if any(getattr(final["burst"], field)[y] != getattr(final["sequential"], field)[y]
                        for field in ("rows", "fg", "bg"))]
    summary = {
        "recipe": args.recipe, "binary": str(binary),
        "geometry_columns_rows": [args.width, args.height],
        "different_non_echo_rows_zero_based": different,
        "current_rows": {name: data["current_rows"] for name, data in summaries.items()},
        "echo": {name: data["echo"] for name, data in summaries.items()},
        "limit": "Last captured frames, not proven settled state. Quiet/deadline exit reason is not recorded. No stage-completion barrier or causal diagnosis.",
    }
    (args.out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2))
    return int(bool(different))


if __name__ == "__main__":
    raise SystemExit(main())
