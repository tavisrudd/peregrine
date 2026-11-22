#!/usr/bin/env python3
"""Time cold source opens from launch to the target line drawn with syntax colour.

Each case launches a fresh viewer in a pseudo-terminal and replays completed
synchronized frames with pyte. Two times are reported from process launch:
target_ms, the first frame showing the target line's text, and styled_ms, the
first frame where that line's keyword and name have different foreground
colours. With --stages, each run then asks for an interaction statistics dump
and reports the startup's named stage spans (=pere.stage.name=) and worker tasks
(=pere.task.name=) relative to application main entry. With --settle-ms, each run then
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
src/tui/source_view.rs at FIXTURE_REV, huge-mixed.rs joins distinct pinned
source files and places the target near line 60,892. Mode.rs is src/mode.rs
at MODE_REV, a small file whose startup should be near the non-TTY peek time. They are written only when their verified content or the fixtures.json stamp
is missing or stale; a run that finds them writes nothing there. Per-run home directories go under PERE_PERF_CACHE (default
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
import hashlib
import os
import re
from pathlib import Path
import shutil
import statistics
import subprocess
import tempfile
import time

from bench_motion import perf_control, counter_value

import fixture_cache
from interaction_latency_check import TimingViewer, drain_until
from interaction_stats_check import wait_dump
from startup_interaction_check import startup_attribution

FIXTURE_REV = "4a8b2f56"
FIXTURE_PATH = "src/tui/source_view.rs"
MODE_REV = "4001e96e"
DEEP_NAME = "native_source_mark_fallback_keeps_native_selection_and_wheel_policy"

# name, width, arguments ({} is the fixture directory), keyword, name on the target line
CASES = (
    ("deep15k", 120, ["{}/big.rs:15103"], "fn", DEEP_NAME),
    ("deep61k", 120, ["{}/huge-mixed.rs:{deep_line}"], "fn", DEEP_NAME),
    ("deep15k-phone", 50, ["{}/big.rs:15103"], "fn", DEEP_NAME),
    ("mid15k", 120, ["{}/big.rs:7354"], "mod", "embedded_tests"),
    ("peek-mode", 120, ["peek", "function_lines", "{}/mode.rs"], "fn", "function_lines"),
)
ACCEPTANCE = ("deep15k", "deep61k")


STAMP_NAME = "fixtures.json"


STARTUP_REV = "5e90614e2"
STARTUP_FILES = {
    "large.org": ("notes/C600/index.org", fixture_cache.FILES["notes/C600/index.org"]),
    "large.md": ("README.md", "eeaabcc6c5543474a89e26d662fcf0c7cf7d635714ca02154f03aeb3fcf7e791"),
    "large.rs": ("src/tui.rs", "7fef701580e39556ecc12387ce2d95791612cc91b608b5a4d4552b7a86d1f76a"),
}
STARTUP_CASES = {
    "navigation.org": ("org-mode", ("Navigation and pickers", "selected provider"),
                       ("through", "Navigation::selected_view"), (0, 0)),
    "large.org": ("org-mode", ("Context", "The user requested an ADR-style"),
                  ("CANCELLED", "C600"), (0, 0)),
    "large.md": ("markdown-mode", ("peregrine", "terminal viewer for Org", "Install"),
                 ("cargo build", "--release"), (0, 0)),
    "large.rs": ("rust-mode", ("Read-only outline browser", "command_name::NameDisplay"),
                 ("use crate::command_name::", "NameDisplay"), (0, 0)),
}


def startup_fixtures(root: Path) -> None:
    """Materialize and verify the pinned startup comparison files."""
    root.mkdir(parents=True, exist_ok=True)
    inputs = {name: (STARTUP_REV, path, digest)
              for name, (path, digest) in STARTUP_FILES.items()}
    path = "docs/context/navigation-and-pickers.org"
    inputs["navigation.org"] = (fixture_cache.REV, path, fixture_cache.FILES[path])
    for name, (rev, path, expected) in inputs.items():
        fixture = root / name
        data = fixture_cache.pinned(rev, path, expected).read_bytes()
        if not fixture.exists() or fixture.read_bytes() != data:
            fixture.write_bytes(data)


# Real Org files and headings, pinned to the same main revision.
VIEWPORT_ORG_REV = fixture_cache.REV
VIEWPORT_ORG = {
    "card": ("notes/C600/index.org", fixture_cache.FILES["notes/C600/index.org"], 4681, "Colored source baseline", "C600 — Spike viewport", None),
    "navigation": ("docs/context/navigation-and-pickers.org", fixture_cache.FILES["docs/context/navigation-and-pickers.org"], 3206, "Link companion", "Navigation and pickers", None),
    "drawing": ("docs/context/drawing-and-input.org", fixture_cache.FILES["docs/context/drawing-and-input.org"], 3130, "Line wrapping and horizontal continuation", "Drawing and input", None),
    "review": ("notes/C1/report--code-review-2026-09-28.org", fixture_cache.FILES["notes/C1/report--code-review-2026-09-28.org"], 2356, "Docs currency", "org-view code review", None),
    "window": ("docs/window-and-position-plan-2026-09-28.org", fixture_cache.FILES["docs/window-and-position-plan-2026-09-28.org"], 2412, "Decisions and gates for pere", "Source positions and multiple windows", None),
    "source-card": ("notes/C894/index.org", "936033d8a7ef594cf684315dac627b408ae05a07c9deeb4304441f81cac31c51", 2888, "Review 2026-10-24 code-block fix", "C894 — Keep the UI core", None),
    "archive": ("notes/peregrine/archive-log.org", "f7c93664aae372063912e040c92379132bdc00bd5dcc6531d3ff55b4935c2f4c", 1160, "meta", "peregrine lane archive log", "Written by c set"),
}


def viewport_fixtures(root: Path) -> dict[str, dict]:
    """Build the viewport campaign from pinned real files and other fixtures."""
    fixtures(root)
    readme = fixture_cache.pinned(fixture_cache.REV, "README.md",
                                  fixture_cache.FILES["README.md"]).read_bytes()
    rust = (root / "big.rs").read_bytes()
    cases = {}
    for family, (path, digest, line, heading, marker, deep_marker) in VIEWPORT_ORG.items():
        data = fixture_cache.pinned(VIEWPORT_ORG_REV, path, digest).read_bytes()
        assert heading.encode() in data.splitlines()[line - 1], path
        name = f"viewport-{family}.org"
        target = root / name
        if not target.exists() or target.read_bytes() != data:
            target.write_bytes(data)
        cases[name] = {"family": family, "scale": 1, "bytes": len(data),
                       "sha256": digest, "deep_line": line,
                       "deep_heading": deep_marker or heading,
                       "top_marker": marker}
    sources = {"readme": (readme, "md", "peregrine"), "rust": (rust, "rs", "use")}
    for family, path, digest, suffix, marker in (
        ("motion-table", "notes/C778/report--motion-baseline.org",
         "77cebf0fc05404c6c7da5e296625db9029cbf6c9ffe172e8c4e5bc5d77e40e5d", "org",
         "Motion baseline and placement comparisons"),
        ("dispositions-table", "notes/C299/report--card-dispositions.org",
         "c5ae9bbdc957584750743ab82b26c44184722abc796dad023536d2000873d270", "org",
         "Architectural card dispositions"),
        ("list", "vendor/crossterm/CHANGELOG.md",
         "40ffad2095ee87a178b29ab9f7b190f754bf4f02c8f791c231fc5a9702e3d452", "md",
         "Unreleased"),
    ):
        data = fixture_cache.pinned(VIEWPORT_ORG_REV, path, digest).read_bytes()
        sources[family] = (data, suffix, marker)
    for family, (data, suffix, marker) in sources.items():
        for scale in ((1, 4, 10) if family == "rust" else (1, 10)):
            contents = data * scale
            name = f"viewport-{family}-{scale}.{suffix}"
            target = root / name
            if not target.exists() or target.read_bytes() != contents:
                target.write_bytes(contents)
            cases[name] = {"family": family, "scale": scale, "bytes": len(contents),
                           "sha256": hashlib.sha256(contents).hexdigest(), "top_marker": marker}
    return cases


def frame_cells(view: TimingViewer) -> tuple:
    """Capture body cells, including every style attribute, in display order."""
    return tuple(tuple(view.screen.buffer[row][col] for col in range(view.width))
                 for row in range(1, view.height - 2))


def frame_text(cells: tuple) -> tuple:
    return tuple(tuple(cell.data for cell in row) for row in cells)


def check_viewport_parity(first: tuple, exact: tuple, source: bool) -> None:
    assert frame_text(first) == frame_text(exact), "first/exact text differs"
    if not source:
        assert first == exact, "first/exact cell styling differs"


def expected_viewport_parity(info: dict, width: int, deep: bool, parity: str) -> None:
    """C1370 tracks the exact real-file cases whose first frame changes."""
    known = (info["family"], width, deep) in {
        ("source-card", 100, False),
        ("source-card", 54, False),
    }
    if known:
        assert parity == "first/exact text differs", (
            "C1370 known failure changed or passed; update its parity expectation", info, width, deep, parity)
    else:
        assert parity == "pass", ("unexpected first-frame parity failure", info, width, deep, parity)


def viewport_case(binary: Path, root: Path, home: Path, name: str, info: dict,
                  width: int, deep: bool, stages: bool = False, cpu: int = 20) -> dict:
    """Count interactive startup through first completed frame and check parity."""
    path = root / name
    args = [str(path)]
    if deep:
        line = info["deep_line"] if "deep_line" in info else 15103 + (info["scale"] - 1) * 15263
        args = [f"{path}:{line}"]
    control_read, control_write = os.pipe()
    ack_read, ack_write = os.pipe()
    counts = home / "instructions.csv"
    perf = ["taskset", "-c", str(cpu), "perf", "stat", "-x,", "-e", "instructions:u",
            "--control", f"fd:{control_read},{ack_write}", "-o", str(counts), "--"]
    prefix = ["sh", "-c", 'exec 2>/dev/null; exec "$@"', "sh", *perf]
    try:
        with TimingViewer(binary, [], width, home, command_prefix=prefix,
                          pass_fds=(control_read, ack_write), arguments=args,
                          extra_env={"XDG_STATE_HOME": str(home / "state"),
                                     "PERE_INTERACTION_USAGE": "full"}) as view:
            assert view._read_frame(time.monotonic() + 60), "no completed first frame"
            perf_control(control_write, ack_read, "disable")
            first = frame_cells(view)
            text = "\n".join(view.rows()[:-2])
            assert text.strip() and "Loading" not in text, text
            if deep:
                marker = info.get("deep_heading", DEEP_NAME[:12])
                assert marker.lower() in text.lower(), (marker, text)
            else:
                assert info["top_marker"].lower() in text.lower(), text
            view.settle(quiet=.3, timeout=60)
            exact = frame_cells(view)
            try:
                check_viewport_parity(first, exact, info["family"] == "rust")
                parity = "pass"
            except AssertionError as error:
                parity = str(error)
            expected_viewport_parity(info, width, deep, parity)
            view.execute("interaction-stats-dump")
            _, report = wait_dump(view, home / "state", set())
            sample, records = startup_attribution(report, "")
            witness = frame_witness(report, records, 1)
            if info["family"] != "rust":
                require_stages_before_first(report, sample["event_id"], witness["first_flush_ns"],
                    {"initial document preparation", "document structure",
                     "document view construction and styling"})
            spans = stage_spans(report, sample["event_id"]) if stages else None
            view.send(b"q")
            view.process.wait(timeout=30)
        return {**info, "case": name, "width": width, "deep": deep,
                "instructions": counter_value(counts.read_text()), "parity": parity,
                "source_style_exception": info["family"] == "rust", "stages": spans,
                "command": [*perf, str(binary), "--tui", *args]}
    finally:
        for fd in (control_read, control_write, ack_read, ack_write):
            os.close(fd)


def startup_content(view: TimingViewer, case: tuple) -> tuple[bool, bool]:
    """Require fixture-specific body, styling and a visible cursor."""
    _, markers, style, point = case
    rows = view.rows()
    # Header and modeline text cannot establish body readiness.
    body = "\n".join(rows[:view.height - 2])
    visible = all(marker in body for marker in markers)
    cursor = view.screen.cursor
    if not visible or cursor.hidden or (cursor.x, cursor.y) != point:
        return visible, False
    return visible, styled_row(view, *style)[1]


def validate_startup(report: dict, case: tuple, path: Path) -> tuple[dict, list[dict]]:
    """Use shared startup attribution and require this file and mode."""
    sample, records = startup_attribution(report, "")
    end = next(record for record in records if record["type"] == "event_ended")
    assert end["outcome"] == "presented", end
    request = next(record for record in records if record["type"] == "startup_request")
    assert request["target_kind"] == "file" and not request["zoom"], request
    modes = [r for r in records if r["type"] == "owner_mode"]
    assert len(modes) == 1 and modes[0]["name"] == case[0], modes
    destinations = [r for r in records if r["type"] == "resource" and r["role"] == "destination"]
    assert len(destinations) == 1, destinations
    destination = destinations[0]
    expected = os.fsencode(path)
    assert destination["original_byte_length"] == len(expected), destination
    assert bytes(destination["path_bytes"]) == expected[-64:], destination
    return sample, records


def fixtures(root: Path) -> None:
    """Materialize the checked source fixtures and retain the existing oracle input."""
    stamp = {"FIXTURE_REV": FIXTURE_REV, "FIXTURE_PATH": FIXTURE_PATH, "MODE_REV": MODE_REV}
    stamp_path = root / STAMP_NAME
    try:
        found = json.loads(stamp_path.read_text()) == stamp
    except (OSError, ValueError):
        found = False
    text = fixture_cache.pinned(FIXTURE_REV, FIXTURE_PATH,
        "d8b342841a2b542f15f761aa37dd396729db7c4efc429902d6c0dbe9a8dd3634").read_bytes()
    mode = fixture_cache.pinned(MODE_REV, "src/mode.rs",
        "11327da12e864ab927facdbb0612f63aa6f7bc090e4a37e7c62d76b94cecc26a").read_bytes()
    root.mkdir(parents=True, exist_ok=True)
    prefix = ("src/render.rs", "src/tui.rs", "src/tui/entry_view.rs", "src/render/fused.rs",
              "src/tui/keymap.rs", "src/tui/preview.rs", "src/tui/frame_state.rs",
              "src/tui/canvas.rs", "src/tui/window.rs")
    parts = [fixture_cache.pinned(fixture_cache.REV, path, fixture_cache.FILES[path]).read_bytes()
             for path in prefix]
    contents = {"big.rs": text, "huge.rs": text * 4,
                "huge-mixed.rs": b"\n".join((*parts, text)), "mode.rs": mode,
                STAMP_NAME: (json.dumps(stamp, indent=2) + "\n").encode()}
    if found and all((root / name).is_file() and (root / name).read_bytes() == data
                     for name, data in contents.items()):
        return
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


def startup_spans(report: dict, event_id: int | None = None) -> tuple[list, list]:
    """Select the retained startup root and its same-trace spans."""
    spans = report["resourceSpans"][0]["scopeSpans"][0]["spans"]
    roots = [span for span in spans if span["name"] == "event.Startup"
             and (event_id is None or any(
                 a["key"] == "pere.event_id" and int(a["value"]["intValue"]) == event_id
                 for a in span["attributes"]))]
    if event_id is not None:
        assert len(roots) == 1 and roots[0]["status"]["code"] == "OK", roots
        finish = int(roots[0]["endTimeUnixNano"])
        spans = [span for span in spans if span["traceId"] == roots[0]["traceId"]
                 and int(span["startTimeUnixNano"]) < finish]
    return roots, spans


def stage_spans(report: dict, event_id: int | None = None) -> list[list]:
    """Named stage and worker spans relative to the startup root when present."""
    roots, spans = startup_spans(report, event_id)
    roots = [int(span["startTimeUnixNano"]) for span in roots]
    named = []
    for span in spans:
        attributes = span_attributes(span)
        for key in ("pere.stage.name", "pere.task.name"):
            if key in attributes:
                named.append((attributes[key],
                              int(span["startTimeUnixNano"]), int(span["endTimeUnixNano"])))
    if not named:
        return []
    zero = min(roots) if roots else min(start for _, start, _ in named)
    return [[name, round((start - zero) / 1e6, 2), round((end - zero) / 1e6, 2)]
            for name, start, end in sorted(named, key=lambda item: item[1])]


def frame_witness(report: dict, records: list[dict], usable_frame: int) -> dict:
    """Join raw synchronized-frame ordinals to successful startup serials."""
    trace = report["trace"]
    assert trace["transport_records_dropped"] == 0, "startup trace transport loss"
    assert trace["old_records_evicted"] == 0, "startup trace retention loss"
    presentations = [record for record in records if record["type"] == "presentation"]
    serials = {record["serial"]: record for record in presentations}
    assert len(serials) == len(presentations), "duplicate startup presentation serial"
    assert usable_frame > 0 and all(serial in serials for serial in range(1, usable_frame + 1)), \
        "startup presentation sequence does not prove observed frames"
    accepted = [serials[serial] for serial in range(1, usable_frame + 1)]
    assert accepted[0]["changed"] and accepted[0]["rows"] > 0, accepted[0]
    assert len({record["frame"] for record in accepted}) == 1, accepted
    assert all(a["at_ns"] <= b["at_ns"] for a, b in zip(accepted, accepted[1:])), accepted
    return {"first_flush_ns": accepted[0]["at_ns"],
            "usable_flush_ns": accepted[-1]["at_ns"],
            "usable_serial": usable_frame}


def span_attributes(span: dict) -> dict:
    return {item["key"]: next(iter(item["value"].values())) for item in span["attributes"]}


def require_stages_before_first(report: dict, event_id: int, first_flush_ns: int,
                                required: set[str]) -> None:
    roots, spans = startup_spans(report, event_id)
    boundary = int(roots[0]["startTimeUnixNano"]) + first_flush_ns
    proved = {span_attributes(span).get("pere.stage.name") for span in spans
              if int(span["endTimeUnixNano"]) <= boundary}
    assert required <= proved, ("missing pre-frame startup stages", required - proved)


def clock_offset_range() -> tuple[int, int]:
    """Bracket realtime minus the monotonic clock without assuming no preemption."""
    before = time.perf_counter_ns()
    realtime = time.time_ns()
    after = time.perf_counter_ns()
    return realtime - after, realtime - before


def syscall_stage_counts(report: dict, event_id: int, first_flush_ns: int,
                         calls: list[tuple[int, int, str, str]],
                         observed_clock_shift_ns: int = 0) -> dict:
    """Count only syscall starts proved inside the worker stage and first flush."""
    if observed_clock_shift_ns > 1_000_000:
        return {"status": "unavailable: realtime clock changed during observation"}
    roots, spans = startup_spans(report, event_id)
    named = [(span, span_attributes(span)) for span in spans]
    owners = [(span, attrs) for span, attrs in named
              if attrs.get("pere.stage.name") == "initial document preparation"]
    markers = [(span, attrs) for span, attrs in named
               if attrs.get("pere.stage.name") == "startup worker thread identity"]
    if len(owners) != 1 or len(markers) != 1:
        return {"status": "unavailable: worker identity stage missing or ambiguous"}
    owner, owner_attrs = owners[0]
    marker, marker_attrs = markers[0]
    if "pere.startup.os_tid" not in owner_attrs or marker_attrs.get("thread.id") != owner_attrs.get("thread.id"):
        return {"status": "unavailable: worker identity is not linked"}
    owner_start, owner_end = int(owner["startTimeUnixNano"]), int(owner["endTimeUnixNano"])
    marker_start, marker_end = int(marker["startTimeUnixNano"]), int(marker["endTimeUnixNano"])
    if (not owner.get("spanId") or marker.get("parentSpanId") != owner["spanId"]
            or not owner_start <= marker_start <= marker_end <= owner_end):
        return {"status": "unavailable: identity is not inside the document worker"}
    tid = int(owner_attrs["pere.startup.os_tid"])
    markers_in_trace = [call for call in calls if call[0] == tid and call[2] == "prctl"
                        and "PR_GET_NAME" in call[3]]
    if len(markers_in_trace) != 1:
        return {"status": "unavailable: syscall clock marker missing or ambiguous"}
    stamp = markers_in_trace[0][1]
    # strace timestamps have microsecond resolution. The marker syscall is
    # bracketed by this worker's trace span, bounding the two clocks' offset.
    lo = stamp - marker_end - observed_clock_shift_ns
    hi = stamp + 1000 - marker_start + observed_clock_shift_ns
    if lo > hi:
        return {"status": "unavailable: inconsistent clock marker"}
    first = int(roots[0]["startTimeUnixNano"]) + first_flush_ns
    counts = {}
    statx = [(thread, at) for thread, at, syscall, _ in calls if syscall == "statx"]
    for span, attrs in named:
        name = attrs.get("pere.stage.name")
        if not name or attrs.get("thread.id") != owner_attrs.get("thread.id"):
            continue
        start = int(span["startTimeUnixNano"])
        span_end = int(span["endTimeUnixNano"])
        if start < owner_start or span_end > owner_end:
            continue
        end = min(span_end, first)
        if start >= end:
            continue
        key = str(name)
        definite = sum(1 for thread, at in statx if thread == tid
                       and at >= start + hi and at + 1000 <= end + lo)
        possible = sum(1 for thread, at in statx if thread == tid
                       and at + 1000 >= start + lo and at <= end + hi)
        counts[key] = {"definite": definite, "possible": possible}
    def before_first(items):
        return {"definite": sum(at + 1000 <= first + lo for _, at in items),
                "possible": sum(at <= first + hi for _, at in items)}
    return {"status": "bounded", "worker_tid": tid,
            "clock_uncertainty_ns": hi - lo,
            "observed_clock_shift_ns": observed_clock_shift_ns,
            "statx_by_overlapping_stage": counts,
            "statx_before_first_flush_all_tasks": before_first(statx),
            "statx_before_first_flush_document_worker": before_first(
                [(thread, at) for thread, at in statx if thread == tid])}


def run_case(binary: Path, root: Path, case: tuple, timeout: float,
             stages: bool = False, settle_ms: float = 0, startup: bool = False,
             syscalls: bool = False, require_document_stages: bool = False) -> dict:
    scratch = Path(os.environ.get("PERE_PERF_CACHE", Path.home() / ".cache/peregrine")) / "tmp"
    scratch.mkdir(parents=True, exist_ok=True)
    home = Path(tempfile.mkdtemp(prefix=f"{case[0]}-", dir=scratch))
    try:
        return run_case_in(binary, root, case, timeout, stages, settle_ms, home,
                           startup, syscalls, require_document_stages)
    finally:
        shutil.rmtree(home, ignore_errors=True)


def run_case_in(binary: Path, root: Path, case: tuple, timeout: float, stages: bool,
                settle_ms: float, home: Path, startup: bool = False,
                syscalls: bool = False, require_document_stages: bool = False) -> dict:
    name, width, arguments, keyword, target = case
    result = {"case": name, "first_frame_ms": None, "target_ms": None, "styled_ms": None,
              "rss_kb": None, "frames_before_target": 0}
    trace_path = home / "syscalls.log"
    # Convert the raw monotonic receipt clock to strace's realtime clock.
    clock_before = clock_offset_range() if syscalls else None
    clock_offset = sum(clock_before) // 2 if clock_before else 0
    clock_after = None
    cutoff_ns = None
    usable_frame = None
    report = None
    sample = None
    witness = None
    prefix = ["strace", "-f", "-ttt", "-s", "0", "-o", str(trace_path)] if syscalls else None
    with TimingViewer(binary, [], width, home, command_prefix=prefix,
                      arguments=[a.replace("{}", str(root)) for a in arguments],
                      tui_flag=arguments[0] != "peek",
                      extra_env={"XDG_STATE_HOME": str(home / "state"),
                                 "XDG_CACHE_HOME": str(home / "cache"),
                                 **({"BAT_CONFIG_PATH": os.devnull, "BAT_OPTS": "",
                                     "BAT_THEME": "default", "BAT_THEME_DARK": "",
                                     "BAT_THEME_LIGHT": ""} if startup else {}),
                                 **({"PERE_INTERACTION_USAGE": "full"}
                                    if require_document_stages else {})}) as view:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if not view._read_frame(deadline):
                break
            at = round((view.last_frame_receipt_ns - view.started_ns) / 1e6, 1)
            if result["first_frame_ms"] is None:
                result["first_frame_ms"] = at
            visible, styled = (startup_content(view, STARTUP_CASES[arguments[0].split("/")[-1]])
                               if startup else styled_row(view, keyword, target))
            if not visible and result["target_ms"] is None:
                result["frames_before_target"] += 1
            if visible and result["target_ms"] is None:
                result["target_ms"] = at
            if styled:
                cutoff_ns = view.last_frame_receipt_ns + clock_offset
                usable_frame = view.frames
                if syscalls:
                    clock_after = clock_offset_range()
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
            if startup:
                # Startup completion can follow the first usable frame. Reuse
                # the correctness observer's settling boundary before dumping.
                drain_until(view, time.monotonic() + .25)
            view.execute("interaction-stats-dump")
            _, report = wait_dump(view, home / "state", set())
            if startup:
                path = Path(arguments[0].replace("{}", str(root)))
                sample, records = validate_startup(report, STARTUP_CASES[path.name], path)
                witness = frame_witness(report, records, usable_frame)
                result["main_to_successful_flush_ms"] = sample["completed_result_us"] / 1000
                result["first_frame_flush_ms"] = witness["first_flush_ns"] / 1e6
                result["usable_frame_flush_ms"] = witness["usable_flush_ns"] / 1e6
                result["usable_frame_serial"] = witness["usable_serial"]
                result["stages"] = stage_spans(report, sample["event_id"])
                assert result["stages"], "startup stage attribution unavailable"
                if require_document_stages:
                    required = {"initial resource load", "initial document preparation",
                                "document projection", "document structure",
                                "document view construction and styling"}
                    if syscalls:
                        required.add("startup worker thread identity")
                    if path.name == "large.md":
                        required |= {"markdown parse and projection", "markdown code-span resolution"}
                    require_stages_before_first(report, sample["event_id"],
                                                witness["first_flush_ns"], required)
            else:
                result["stages"] = stage_spans(report)
        if result["styled_ms"] is None:
            result["screen"] = view.text()
    if syscalls:
        assert cutoff_ns is not None
        counts = {}
        calls = []
        for line in trace_path.read_text().splitlines():
            match = re.match(r"^(\d+)\s+(\d+)\.(\d+)\s+([a-zA-Z_][a-zA-Z_0-9]*)\((.*)", line)
            if not match:
                continue
            at = int(match[2]) * 1_000_000_000 + int(match[3].ljust(9, "0"))
            calls.append((int(match[1]), at, match[4], match[5]))
            if at <= cutoff_ns:
                counts[match[4]] = counts.get(match[4], 0) + 1
        assert counts, "no startup syscalls captured"
        assert clock_before is not None and clock_after is not None
        shift = max(abs(clock_before[0] - clock_after[1]),
                    abs(clock_before[1] - clock_after[0]))
        attribution = syscall_stage_counts(report, sample["event_id"],
                                           witness["first_flush_ns"], calls, shift)
        if require_document_stages:
            assert attribution["status"] == "bounded", attribution
        return {"case": name, "diagnostic": "traced calls begun before usable-frame receipt",
                "syscalls": counts, "first_frame_statx_attribution": attribution}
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
    parser.add_argument("--syscall-diagnostic", action="store_true",
                        help="after the campaign trace one launch per case; discard traced latency")
    parser.add_argument("--viewport-cpu", type=int, default=20,
                        help="CPU for viewport instruction counts")
    parser.add_argument("--viewport-stages", action="store_true",
                        help="include startup wall-time stage spans (quiet host required)")
    parser.add_argument("--viewport-cases", help="comma-separated viewport fixture names")
    parser.add_argument("--viewport-baseline", action="store_true",
                        help="count interactive startup and check first-frame parity")
    parser.add_argument("--startup-campaign", action="store_true",
                        help="use pinned large-file startup fixtures at 100/54 columns")
    parser.add_argument("--startup-cases", default=",".join(STARTUP_CASES),
                        help="comma-separated startup fixture filenames")
    parser.add_argument("--instrumented-arm", type=int, default=0,
                        help="1-based arm required to retain document startup stages")
    parser.add_argument("--syscall-arm", type=int, default=1,
                        help="1-based arm for the separate syscall diagnostic")
    parser.add_argument("--settle-ms", type=float, default=0,
                        help="after the styled frame, read frames this long, then report "
                             "peak memory and recoloured lines")
    args = parser.parse_args()
    if args.syscall_diagnostic and not args.startup_campaign:
        parser.error("--syscall-diagnostic requires --startup-campaign")
    if not 0 <= args.instrumented_arm <= len(args.binary) or not 1 <= args.syscall_arm <= len(args.binary):
        parser.error("arm indices must refer to a supplied binary")
    args.root = args.root.resolve()
    wanted = args.cases.split(",")
    if args.viewport_baseline:
        if len(args.binary) != 1:
            parser.error("viewport baseline accepts one binary")
        matrix = viewport_fixtures(args.root)
        if args.viewport_cases:
            wanted_viewport = args.viewport_cases.split(",")
            if any(name not in matrix for name in wanted_viewport):
                parser.error("unknown viewport fixture")
            matrix = {name: matrix[name] for name in wanted_viewport}
        scratch = Path(os.environ.get("PERE_PERF_CACHE", Path.home() / ".cache/peregrine")) / "tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        for name, info in matrix.items():
            for width in (100, 54):
                for deep in ((False, True) if info["family"] in VIEWPORT_ORG or info["family"] == "rust" else (False,)):
                    with tempfile.TemporaryDirectory(prefix="viewport-", dir=scratch) as directory:
                        result = viewport_case(args.binary[0].resolve(), args.root,
                                               Path(directory), name, info, width, deep,
                                               args.viewport_stages, args.viewport_cpu)
                        if args.jsonl:
                            with args.jsonl.open("a") as out:
                                out.write(json.dumps(result) + "\n")
                        print(json.dumps(result), flush=True)
        return
    if args.startup_campaign:
        wanted_startup = args.startup_cases.split(",")
        if not wanted_startup or any(name not in STARTUP_CASES for name in wanted_startup):
            parser.error("unknown startup fixture")
        cases = [(f"{name}@{width}", width, ["{}/" + name], None, None)
                 for name in wanted_startup for width in (100, 54)]
        startup_fixtures(args.root)
        args.stages = True
    else:
        args.root.mkdir(parents=True, exist_ok=True)
        fixtures(args.root)
        huge = (args.root / "huge-mixed.rs").read_bytes()
        target = huge.rfind(("fn " + DEEP_NAME).encode())
        assert target >= 0, "deep source target missing"
        deep_line = huge[:target].count(b"\n") + 1
        cases = [(name, width, [arg.replace("{deep_line}", str(deep_line)) for arg in argv],
                  keyword, symbol) for name, width, argv, keyword, symbol in CASES if name in wanted]
    samples: dict[tuple[str, str], list[float]] = {}
    placeholders: dict[str, int] = {}
    names = [binary.name for binary in args.binary]
    arms = names if len(set(names)) == len(names) else [f"arm-{i + 1}" for i in range(len(names))]
    for round_ in range(1, args.rounds + 1):
        for case in cases:
            for index, (arm, binary) in enumerate(zip(arms, args.binary), 1):
                result = run_case(binary.resolve(), args.root, case, args.timeout, args.stages,
                                  args.settle_ms, args.startup_campaign,
                                  require_document_stages=index == args.instrumented_arm)
                result.update(round=round_, arm=arm)
                if args.jsonl:
                    with args.jsonl.open("a") as out:
                        out.write(json.dumps(result) + "\n")
                if result["styled_ms"] is None:
                    raise SystemExit(f"{binary}: {case[0]} never drew a styled target\n"
                                     f"{result.get('screen', '')}")
                samples.setdefault((case[0], arm), []).append(result["styled_ms"])
                placeholders[arm] = max(placeholders.get(arm, 0),
                                        result["frames_before_target"])
                print(json.dumps(result), flush=True)
    if args.syscall_diagnostic:
        for case in cases:
            result = run_case(args.binary[args.syscall_arm - 1].resolve(), args.root, case,
                              args.timeout, True, 0, True, True,
                              args.syscall_arm == args.instrumented_arm)
            print(json.dumps(result), flush=True)
            if args.jsonl:
                with args.jsonl.open("a") as out:
                    out.write(json.dumps(result) + "\n")
    print("\nMedian launch to styled target (ms):")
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
