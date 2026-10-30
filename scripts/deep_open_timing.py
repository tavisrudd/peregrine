#!/usr/bin/env python3
"""Time cold source opens from launch to the target line drawn with syntax colour.

Each case launches a fresh viewer in a pseudo-terminal and replays completed
synchronized frames with pyte. Two times are reported from process launch:
target_ms, the first frame showing the target line's text, and styled_ms, the
first frame where that line's keyword and name have different foreground
colours. With --stages, each run then asks for an interaction statistics dump
and reports the startup's named stage spans (=pere.stage.name=) and worker tasks
(=pere.task.name=) as milliseconds from launch. With --settle-ms, each run then
keeps reading frames for that long and reports the peak resident memory after
it (settled_rss_kb, so background parsing is included) and how many screen
lines with unchanged text changed colour (recoloured_lines), the sign of
provisional colours being replaced. frames_before_target counts completed
frames drawn before the target appeared; a startup flushes no placeholder, so
it is 0. A frame may show the target before it is styled; styled_ms is the
acceptance number. Arms are interleaved round by round and each round uses a
fresh state directory, so every launch is cold.

Fixtures come from Git, written under --root (default: deep-open-timing in the
fixture directory, ~/.cache/peregrine-fixtures or PERE_FIXTURE_CACHE): big.rs is
src/tui/source_view.rs at FIXTURE_REV, huge.rs is four copies of it, and mode.rs
is src/mode.rs at MODE_REV, a small file whose startup should be near the
non-TTY peek time. They are written only when a file or the fixtures.json stamp
is missing or names other revisions; a run that finds them writes nothing
there. Per-run home directories go under PERE_PERF_CACHE (default
~/.cache/peregrine) in tmp/ and are removed after each run.

Needs pyte; run it through the repository's Nix Python, for example:

    nix shell --impure --expr \
      'with import <nixpkgs> {}; python3.withPackages (p: [ p.pyte ])' \
      --command choom -n 1000 -- python3 scripts/deep_open_timing.py \
      --binary target/release/pere --rounds 5

No build is started.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import tempfile
import time

import fixture_cache
from interaction_latency_check import TimingViewer
from interaction_stats_check import wait_dump

FIXTURE_REV = "4a8b2f56"
FIXTURE_PATH = "src/tui/source_view.rs"
MODE_REV = "4001e96e"
DEEP_NAME = "native_source_mark_fallback_keeps_native_selection_and_wheel_policy"

# name, width, arguments ({} is the fixture directory), keyword, name on the target line
CASES = (
    ("deep15k", 120, ["{}/big.rs:15103"], "fn", DEEP_NAME),
    ("deep61k", 120, ["{}/huge.rs:60892"], "fn", DEEP_NAME),
    ("deep15k-phone", 50, ["{}/big.rs:15103"], "fn", DEEP_NAME),
    ("mid15k", 120, ["{}/big.rs:7354"], "mod", "embedded_tests"),
    ("peek-mode", 120, ["peek", "function_lines", "{}/mode.rs"], "fn", "function_lines"),
)
ACCEPTANCE = ("deep15k", "deep61k")


FIXTURE_NAMES = ("big.rs", "huge.rs", "mode.rs")
STAMP_NAME = "fixtures.json"


def fixtures(root: Path) -> None:
    """Write the fixture files under ROOT only when missing or stamped for other revisions."""
    stamp = {"FIXTURE_REV": FIXTURE_REV, "FIXTURE_PATH": FIXTURE_PATH, "MODE_REV": MODE_REV}
    stamp_path = root / STAMP_NAME
    try:
        found = json.loads(stamp_path.read_text()) == stamp
    except (OSError, ValueError):
        found = False
    if found and all((root / name).is_file() for name in FIXTURE_NAMES):
        return
    repo = Path(__file__).resolve().parent.parent
    text = subprocess.run(["git", "-C", str(repo), "show", f"{FIXTURE_REV}:{FIXTURE_PATH}"],
                          check=True, capture_output=True).stdout
    mode = subprocess.run(["git", "-C", str(repo), "show", f"{MODE_REV}:src/mode.rs"],
                          check=True, capture_output=True).stdout
    root.mkdir(parents=True, exist_ok=True)
    contents = {"big.rs": text, "huge.rs": text * 4, "mode.rs": mode,
                STAMP_NAME: (json.dumps(stamp, indent=2) + "\n").encode()}
    for name, data in contents.items():  # the stamp is last: it vouches for the files
        temporary = root / f".{name}.{os.getpid()}.tmp"
        temporary.write_bytes(data)
        os.replace(temporary, root / name)


def styled_row(view: TimingViewer, keyword: str, name: str) -> tuple[bool, bool]:
    """Whether NAME is visible after KEYWORD, and whether the two differ in colour."""
    # The header breadcrumb repeats the target without syntax colour, so any row
    # counts. At phone width the name may wrap onto the row after the keyword.
    rows = view.rows()
    visible = False
    for row, line in enumerate(rows):
        start = line.find(name[:12])
        if start < 0:
            continue
        before = line[:start].rstrip()
        if before.endswith(keyword):
            at = (row, len(before) - len(keyword))
        elif row and not before.strip(" ↪") and rows[row - 1].rstrip(" ↩").endswith(keyword):
            above = rows[row - 1].rstrip(" ↩")
            at = (row - 1, len(above) - len(keyword))
        else:
            continue
        visible = True
        if view.screen.buffer[at[0]][at[1]].fg != view.screen.buffer[row][start].fg:
            return True, True
    return visible, False


def colours(view: TimingViewer) -> dict[str, tuple]:
    """Each screen line's text and its foreground colours, by text."""
    lines = {}
    for row, text in enumerate(view.screen.display):
        if text.strip():
            cells = view.screen.buffer[row]
            lines[text] = tuple(cells[column].fg for column in range(len(text)))
    return lines


def peak_rss_kb(pid: int) -> int | None:
    try:
        for line in Path(f"/proc/{pid}/status").read_text().splitlines():
            if line.startswith("VmHWM:"):
                return int(line.split()[1])
    except OSError:
        pass
    return None


def stage_spans(report: dict) -> list[list]:
    """Named stage and worker spans as [name, start ms, end ms] from launch."""
    spans = report["resourceSpans"][0]["scopeSpans"][0]["spans"]
    roots = [int(span["startTimeUnixNano"]) for span in spans
             if span["name"] == "event.Startup"]
    named = []
    for span in spans:
        for attribute in span["attributes"]:
            if attribute["key"] in ("pere.stage.name", "pere.task.name"):
                named.append((attribute["value"]["stringValue"],
                              int(span["startTimeUnixNano"]), int(span["endTimeUnixNano"])))
    if not named:
        return []
    zero = min(roots) if roots else min(start for _, start, _ in named)
    return [[name, round((start - zero) / 1e6, 2), round((end - zero) / 1e6, 2)]
            for name, start, end in sorted(named, key=lambda item: item[1])]


def run_case(binary: Path, root: Path, case: tuple, timeout: float,
             stages: bool = False, settle_ms: float = 0) -> dict:
    scratch = Path(os.environ.get("PERE_PERF_CACHE", Path.home() / ".cache/peregrine")) / "tmp"
    scratch.mkdir(parents=True, exist_ok=True)
    home = Path(tempfile.mkdtemp(prefix=f"{case[0]}-", dir=scratch))
    try:
        return run_case_in(binary, root, case, timeout, stages, settle_ms, home)
    finally:
        shutil.rmtree(home, ignore_errors=True)


def run_case_in(binary: Path, root: Path, case: tuple, timeout: float, stages: bool,
                settle_ms: float, home: Path) -> dict:
    name, width, arguments, keyword, target = case
    result = {"case": name, "target_ms": None, "styled_ms": None, "rss_kb": None,
              "frames_before_target": 0}
    with TimingViewer(binary, [], width, home, arguments=[a.replace("{}", str(root)) for a in arguments],
                      tui_flag=arguments[0] != "peek",
                      extra_env={"XDG_STATE_HOME": str(home / "state"),
                                 "XDG_CACHE_HOME": str(home / "cache")}) as view:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if not view._read_frame(deadline):
                break
            at = round((view.last_frame_receipt_ns - view.started_ns) / 1e6, 1)
            visible, styled = styled_row(view, keyword, target)
            if not visible and result["target_ms"] is None:
                result["frames_before_target"] += 1
            if visible and result["target_ms"] is None:
                result["target_ms"] = at
            if styled:
                result["styled_ms"] = at
                break
        result["rss_kb"] = peak_rss_kb(view.process.pid)
        if settle_ms and result["styled_ms"] is not None:
            styled = colours(view)
            settle = time.monotonic() + settle_ms / 1000
            while time.monotonic() < settle:
                view._read_frame(settle)
            settled = colours(view)
            result["settled_rss_kb"] = peak_rss_kb(view.process.pid)
            result["recoloured_lines"] = sum(
                1 for text, fg in styled.items() if text in settled and settled[text] != fg)
        if stages and result["styled_ms"] is not None:
            view.execute("interaction-stats-dump")
            _, report = wait_dump(view, home / "state", set())
            result["stages"] = stage_spans(report)
        if result["styled_ms"] is None:
            result["screen"] = view.text()
    return result


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", type=Path, action="append", required=True,
                        help="viewer executable; repeat to interleave arms")
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--cases", default=",".join(c[0] for c in CASES),
                        help="comma-separated case names")
    parser.add_argument("--root", type=Path,
                        default=fixture_cache.root() / "deep-open-timing")
    parser.add_argument("--timeout", type=float, default=20.0)
    parser.add_argument("--jsonl", type=Path, help="append every run as one JSON line")
    parser.add_argument("--stages", action="store_true",
                        help="dump the trace after each run and report its startup stages")
    parser.add_argument("--settle-ms", type=float, default=0,
                        help="after the styled frame, read frames this long, then report "
                             "peak memory and recoloured lines")
    args = parser.parse_args()
    wanted = args.cases.split(",")
    cases = [c for c in CASES if c[0] in wanted]
    args.root.mkdir(parents=True, exist_ok=True)
    fixtures(args.root)
    samples: dict[tuple[str, str], list[float]] = {}
    placeholders: dict[str, int] = {}
    for round_ in range(1, args.rounds + 1):
        for case in cases:
            for binary in args.binary:
                result = run_case(binary.resolve(), args.root, case, args.timeout, args.stages,
                                  args.settle_ms)
                result.update(round=round_, arm=binary.name)
                if args.jsonl:
                    with args.jsonl.open("a") as out:
                        out.write(json.dumps(result) + "\n")
                if result["styled_ms"] is None:
                    raise SystemExit(f"{binary}: {case[0]} never drew a styled target\n"
                                     f"{result.get('screen', '')}")
                samples.setdefault((case[0], binary.name), []).append(result["styled_ms"])
                placeholders[binary.name] = max(placeholders.get(binary.name, 0),
                                                result["frames_before_target"])
                print(json.dumps(result), flush=True)
    print("\nMedian launch to styled target (ms):")
    arms = [b.name for b in args.binary]
    width = max(len(a) for a in arms + ["case"])
    print(f"{'case':<16}" + "".join(f"{a:>{width + 2}}" for a in arms))
    for case in cases:
        mark = "*" if case[0] in ACCEPTANCE else " "
        row = "".join(f"{statistics.median(samples[(case[0], a)]):>{width + 2}.0f}" for a in arms)
        print(f"{mark}{case[0]:<15}{row}")
    print("* acceptance cases")
    print("Most frames drawn before the target: "
          + ", ".join(f"{arm} {count}" for arm, count in placeholders.items()))


if __name__ == "__main__":
    main()
