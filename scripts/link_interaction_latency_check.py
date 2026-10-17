#!/usr/bin/env python3
"""Observe real link-click roots and complete destinations in a private PTY.

No build or external handoff is performed. All raw dump roots/outcomes are
retained; command names come from trace records rather than click assumptions.
PTY receipt timings include observer/OS scheduling, not SSH/display latency.
"""
from __future__ import annotations

import argparse
from collections import Counter, defaultdict
import hashlib
import json
import os
import re
from pathlib import Path
import time
import unittest

from interaction_latency_check import TimingViewer, command_name, drain_until, observe, percentiles
from interaction_stats_check import wait_dump
from core_event_check import FRAME_END


class LinkViewer(TimingViewer):
    """Count raw transaction ends independently of the completed-frame parser."""
    def __init__(self, *args, **kwargs):
        self.raw_ends = 0
        self.raw_suffix = b""
        super().__init__(*args, **kwargs)

    def _terminal_data(self, data: bytes) -> None:
        joined = self.raw_suffix + data
        self.raw_ends += joined.count(FRAME_END)
        self.raw_suffix = joined[-(len(FRAME_END) - 1):]
        super()._terminal_data(data)


def fixture(root: Path, source_file: Path | None = None, source_line: int = 61) -> dict[str, Path]:
    root.mkdir(parents=True, exist_ok=True)
    paths = {name: root / name for name in ("host.org", "host.md", "dest.org", "dest.md", "source.rs", "linked")}
    paths["dest.org"].write_text("* ORG_DESTINATION\nORG_BODY\n")
    paths["dest.md"].write_text("# MARKDOWN_DESTINATION\nMARKDOWN_BODY\n")
    if source_file is None:
        paths["source.rs"].write_text("".join(f"fn source_{line:03d}() {{}}\n" for line in range(1, 121)))
    else:
        paths["source.rs"] = source_file
    assert 1 <= source_line <= len(paths["source.rs"].read_text().splitlines())
    source_target = f"file:{paths['source.rs']}::{source_line}"
    assert not any(char in source_target for char in "[]()\n\r"), "source filename cannot be embedded in fixture link syntax"
    paths["linked"].mkdir(exist_ok=True)
    (paths["linked"] / "aa_dir_entry.org").write_text("* DIRECTORY_MEMBER\n")
    targets = [("Org destination", "file:dest.org::*ORG_DESTINATION"),
               ("Markdown destination", "file:dest.md"),
               ("Source location", source_target),
               ("Directory destination", "file:linked")]
    paths["host.org"].write_text("* LINK_ORIGIN\n\n" + "\n\n".join(
        f"[[{target}][{label}]]" for label, target in targets) + "\nORIGIN_BODY\n")
    paths["host.md"].write_text("# LINK_ORIGIN\n\n" + "\n\n".join(
        f"[{label}]({target})" for label, target in targets) + "\nORIGIN_BODY\n")
    return paths


def click_bytes(view: TimingViewer, label: str) -> bytes:
    # ASCII labels start before any wide glyph; columns are terminal cells.
    for row, line in enumerate(view.rows(), 1):
        column = line.find(label)
        if column >= 0:
            at = f"{column + 1};{row}"
            return f"\x1b[<0;{at}M\x1b[<0;{at}m".encode()
    raise AssertionError(f"missing click label {label!r}\n{view.text()}")


def roots_since(report: dict, watermark: int) -> list[dict]:
    records = defaultdict(list)
    for record in report["trace"]["records"]:
        if record["event_id"] > watermark:
            records[record["event_id"]].append(record)
    samples = {sample["event_id"]: sample for sample in report["recent_samples"]}
    roots = []
    for event_id, values in sorted(records.items()):
        start = next((value for value in values if value["type"] == "event_started"), None)
        end = next((value for value in values if value["type"] == "event_ended"), None)
        presentations = [value for value in values if value["type"] == "presentation"]
        roots.append({"event_id": event_id, "trace_id": next((value["trace_id"] for value in values if "trace_id" in value), None),
                      "origin": start["origin"] if start else None,
                      "commands": [command_name(value) for value in values if value["type"] == "command"],
                      "sample": samples.get(event_id), "start": start, "end": end,
                      "presentations": presentations,
                      "milestones": [value for value in values if value["type"] == "milestone"],
                      "spans": [value for value in values if value["type"] == "span"],
                      "metadata": [value for value in values if value["type"] in ("attribute", "link")]})
    for event in roots:
        if event["end"] is not None and event["end"]["class"] == "interaction":
            assert event["start"] is not None and event["sample"] is not None, ("completed root evidence missing", event["event_id"])
            assert event["sample"]["outcome"] == event["end"]["outcome"], event["event_id"]
    return roots


def source_landing_ready(text: str, cursor_row: str, filename: str, prefix: str,
                         unique: bool, line: int, hidden: bool) -> bool:
    if hidden or "ORIGIN_BODY" in text or filename not in text:
        return False
    notice = bool(re.search(rf"(?:^|\s){line}/[0-9]+(?:\s|$)", text))
    row_matches = prefix in cursor_row if prefix else not cursor_row.strip()
    # Repeated prefixes alone cannot prove a requested physical line.
    return row_matches and (unique or notice)


def return_roots(roots: list[dict]) -> list[dict]:
    dump_start = min((event["event_id"] for event in roots
                      if "core/execute-extended-command" in event["commands"]), default=float("inf"))
    retained = [event for event in roots if event["origin"] == "key" and event["event_id"] < dump_start]
    assert len(retained) == 1 and retained[0]["end"] and retained[0]["sample"], retained
    return retained


def physical_click(roots: list[dict], mouse: list[dict], first_frame: int, destination_frame: int) -> dict:
    """Join press/release via recorded OTel links, keeping both raw outcomes."""
    initiating = mouse[0]
    assert initiating["trace_id"] is not None, "UNKNOWN: initiating mouse trace identity missing"
    assert any("core/mouse-follow-link" in event["commands"] for event in mouse), "actual mouse-follow-link command missing"
    traces = {initiating["trace_id"]}
    correlated = []
    while True:
        found = [event for event in roots if event not in correlated and event["trace_id"] is not None and
                 (event["trace_id"] in traces or any(record["type"] == "link" and
                  record["target_trace_id"] in traces for record in event["metadata"]))]
        if not found:
            break
        correlated.extend(found)
        traces.update(event["trace_id"] for event in found)
    assert any("core/mouse-follow-link" in event["commands"] for event in correlated
               if event["event_id"] in {physical["event_id"] for physical in mouse}), "mouse-follow-link command is not causally connected"
    # The presenter starts at serial1 and increments once per successful
    # synchronized transaction, with no independent producer of FRAME_END.
    # Validate every observed transaction in the episode against retained
    # serials, including no-op writes and duplicate causal-owner records.
    presented = defaultdict(list)
    for event in roots:
        for value in event["presentations"]:
            if first_frame < value["serial"] <= destination_frame:
                presented[value["serial"]].append(value)
    assert sorted(presented) == list(range(first_frame + 1, destination_frame + 1)), (
        "incomplete raw-frame/presentation serial correspondence", first_frame, destination_frame, sorted(presented))
    for serial, values in presented.items():
        assert len({(value["at_ns"], value["changed"], value["rows"], value["bytes"]) for value in values}) == 1, serial
    # Select the FIRST semantically ready target publication, never a later
    # linked pulse/fade or a generic latest completed successor. A Worker root
    # may own this publication. Unknown attribution fails instead of reporting
    # an earlier status frame as completed work.
    completed = [event for event in correlated if event["end"] and
                 event["end"]["outcome"] == "presented" and
                 any(value["serial"] == destination_frame and value["at_ns"] == event["end"]["end_ns"]
                     for value in event["presentations"]) and
                 any(marker["name"] == "Flushed" and marker["at_ns"] == event["end"]["end_ns"]
                     for marker in event["milestones"])]
    assert completed, ("UNKNOWN: first destination publication has no correlated completed-flush root", destination_frame, [event["event_id"] for event in correlated])
    final = max(completed, key=lambda event: event["end"]["end_ns"])
    feedback = [event for event in correlated if event["end"] and event["end"]["first_response_ns"] is not None]
    first = min(feedback, key=lambda event: event["end"]["first_response_ns"]) if feedback else None
    started = initiating["start"]["at_ns"]
    return {"initiating_event_id": initiating["event_id"],
            "correlated_event_ids": [event["event_id"] for event in correlated],
            "completion_event_id": final["event_id"], "completion_origin": final["origin"],
            "completion_boundary": "correlated completed Flushed root at the first semantically ready destination frame",
            "destination_serial": destination_frame, "validated_episode_transactions": destination_frame - first_frame,
            "completion_presentation": next(value for value in final["presentations"] if value["at_ns"] == final["end"]["end_ns"]),
            "completed_result_ms": (final["end"]["end_ns"] - started) / 1e6,
            "first_response_event_id": first["event_id"] if first else None,
            "actionable_feedback_ms": (first["end"]["first_response_ns"] - started) / 1e6 if first else None}


def run(args, width: int, suffix: str, paths: dict[str, Path]) -> dict:
    root = args.outputdir / f"{suffix}-{width}"
    root.mkdir(parents=True, exist_ok=True)
    state = root / "state"
    files, operations = set(), []
    fixture_hashes = {name: hashlib.sha256(path.read_bytes()).hexdigest()
                      for name, path in paths.items() if path.is_file()}
    harness_hash = hashlib.sha256(Path(__file__).read_bytes()).hexdigest()
    reports = root / "reports"
    reports.mkdir(exist_ok=True)
    with LinkViewer(args.binary, [], width, root,
                      arguments=["--fps", "auto", str(paths[f"host.{suffix}"])],
                      cwd=paths["host.org"].parent,
                      extra_env={"XDG_STATE_HOME": str(state)}) as view:
        view.wait_text("ORIGIN_BODY", timeout=10)
        drain_until(view, time.monotonic() + .1)
        def dump():
            view.execute("interaction-stats-dump")
            path, report = wait_dump(view, state, files)
            files.add(path)
            view.wait_text("Saved interaction statistics", timeout=10)
            drain_until(view, time.monotonic() + .03)
            (reports / f"{len(files):04}.json").write_text(json.dumps(report))
            return report
        report = dump()
        watermark = max(record["event_id"] for record in report["trace"]["records"])
        source_lines = paths["source.rs"].read_text().splitlines()
        expected_source = source_lines[args.source_line - 1].strip()
        source_prefix = expected_source[:min(24, width - 3)]
        source_prefix_unique = bool(source_prefix) and sum(source_prefix in line for line in source_lines) == 1
        def source_ready(text):
            # If neither a unique row prefix nor a numeric point notice proves
            # this physical source line, leave completion UNKNOWN.
            return source_landing_ready(text, view.rows()[view.screen.cursor.y],
                paths["source.rs"].name, source_prefix, source_prefix_unique,
                args.source_line, view.screen.cursor.hidden)
        directory_prompt = "Find file" if args.directory_view == "picker" else "Search:"
        def directory_ready(text):
            return directory_prompt in text and "aa_dir_entry.org" in text and "ORIGIN_BODY" not in text
        cases = [
            ("org-file", "Org destination", lambda text: "ORG_BODY" in text and "dest.org" in text and "ORIGIN_BODY" not in text, b"q"),
            ("markdown-file", "Markdown destination", lambda text: "MARKDOWN_BODY" in text and "dest.md" in text and "ORIGIN_BODY" not in text, b"q"),
            ("source-location", "Source location", source_ready, b"q"),
            ("directory-file", "Directory destination", directory_ready, b"\x07"),
        ]
        cases = [case for case in cases if not args.case or case[0] in args.case]
        for cycle in range(args.samples):
            for case, label, ready, back in cases:
                view.wait_text(label, timeout=10)
                before = view.text()
                first_frame = view.frames
                destination = {}
                def first_ready(text):
                    if ready(text):
                        destination.setdefault("frame", view.frames)
                        return True
                    return False
                conditions = {"first_changed_frame": lambda text: text != before, "destination": first_ready}
                if case == "directory-file":
                    conditions["usable_listing"] = directory_ready
                operation = observe(view, click_bytes(view, label), conditions, args.pace_ms)
                operation.update({"cycle": cycle, "case": case, "action": "mouse-click"})
                if operation.get("missing_observations"):
                    (root / "failure-screen.txt").write_text(view.text())
                    failed_report = dump()
                    operation["roots"] = roots_since(failed_report, watermark)
                    (root / "failure.json").write_text(json.dumps(operation, indent=2))
                    raise AssertionError(f"{suffix}/{width}/{case}: missing destination; see {root / 'failure.json'}")
                # Directory query fields own input. Observe the usable listing,
                # return to the origin, then dump the complete episode; the
                # return has its own observer record.
                early_return = None
                if case == "directory-file":
                    early_return = observe(view, back, {"origin": lambda text: "ORIGIN_BODY" in text and
                                           directory_prompt not in text}, args.pace_ms)
                    assert not early_return.get("missing_observations"), early_return
                report = dump()
                roots = roots_since(report, watermark)
                operation["roots"] = roots
                mouse = [event for event in roots if event["origin"] == "mouse"]
                assert len(mouse) == 2, ("press/release roots must both be retained", mouse)
                for event, physical_part in zip(mouse, ("press", "release")):
                    event["physical_part"] = physical_part
                assert all(event["end"] and event["sample"] for event in mouse), mouse
                assert any(event["commands"] for event in mouse), mouse
                assert any(event["sample"]["outcome"] == "presented" for event in mouse), mouse
                assert report["trace"]["transport_records_dropped"] == 0
                assert view.raw_ends == view.frames + view.pending.count(FRAME_END), ("lost raw synchronized frame", view.raw_ends, view.frames)
                operation["raw_frame_end_count_at_dump"] = view.raw_ends
                operation["parsed_frame_count_at_dump"] = view.frames
                operation["buffered_complete_frames_at_dump"] = view.pending.count(FRAME_END)
                try:
                    operation["physical_click"] = physical_click(roots, mouse, first_frame, destination["frame"])
                except AssertionError as error:
                    operation["completion_error"] = str(error)
                    (root / "failure.json").write_text(json.dumps(operation, indent=2))
                    raise
                operation["observed_view"] = args.directory_view if case == "directory-file" else "document-or-source"
                operation["trace_loss"] = {key: report["trace"][key] for key in
                                          ("transport_records_dropped", "old_records_evicted")}
                watermark = max(record["event_id"] for record in report["trace"]["records"])
                operations.append(operation)
                # Returns form a separate cohort, never a click latency sample.
                if early_return is not None:
                    early_return.update({"cycle": cycle, "case": case, "action": "return",
                                         "roots": return_roots(roots),
                                         "root_scope": "key roots from click-and-return episode; full episode roots retained with click"})
                    operations.append(early_return)
                    continue
                returned = observe(view, back, {"origin": lambda text: "ORIGIN_BODY" in text and
                                               "Search:" not in text}, args.pace_ms)
                assert not returned.get("missing_observations"), returned
                report = dump()
                returned.update({"cycle": cycle, "case": case, "action": "return",
                                 "roots": return_roots(roots_since(report, watermark))})
                watermark = max(record["event_id"] for record in report["trace"]["records"])
                operations.append(returned)
        assert not view.open_log.exists(), "local links unexpectedly used an external opener"
        (root / "final-screen.txt").write_text(view.text())
    summary = {}
    for case, *_ in cases:
        clicks = [operation for operation in operations if operation["case"] == case and operation["action"] == "mouse-click"]
        mouse = [event for operation in clicks for event in operation["roots"] if event["origin"] == "mouse"]
        summary[case] = {
            "first_click": {"cycle": clicks[0]["cycle"], "physical_click": clicks[0]["physical_click"],
                            "pty_ms": clicks[0]["pty_ms"],
                            "physical_event_ids": [event["event_id"] for event in clicks[0]["roots"] if event["origin"] == "mouse"]},
            "commands": dict(Counter(command for event in mouse for command in event["commands"])),
            "outcomes": dict(Counter(event["sample"]["outcome"] for event in mouse)),
            "completed_click_ms": percentiles([operation["physical_click"]["completed_result_ms"] for operation in clicks]),
            "actionable_click_feedback_ms": percentiles([operation["physical_click"]["actionable_feedback_ms"]
                for operation in clicks if operation["physical_click"]["actionable_feedback_ms"] is not None]),
            "pty_destination_ms": percentiles([operation["pty_ms"]["destination"] for operation in clicks]),
            "pty_usable_listing_ms": percentiles([operation["pty_ms"]["usable_listing"] for operation in clicks
                                                 if "usable_listing" in operation["pty_ms"]]),
            "physical_parts": {part: {
                "commands": dict(Counter(command for event in mouse if event["physical_part"] == part
                                         for command in event["commands"])),
                "outcomes": dict(Counter(event["sample"]["outcome"] for event in mouse if event["physical_part"] == part)),
                "completed_result_ms": percentiles([event["sample"]["completed_result_us"] / 1000
                    for event in mouse if event["physical_part"] == part and event["sample"]["completed_result_us"] is not None]),
                "actionable_feedback_ms": percentiles([event["sample"]["first_response_us"] / 1000
                    for event in mouse if event["physical_part"] == part and event["sample"]["first_response_us"] is not None]),
            } for part in ("press", "release")},
        }
    result = {"host": suffix, "width": width, "binary": str(args.binary),
              "binary_sha256": hashlib.sha256(args.binary.read_bytes()).hexdigest(),
              "harness_sha256": harness_hash,
              "harness_sha256_after": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
              "fixture_sha256": fixture_hashes,
              "fixture_sha256_after": {name: hashlib.sha256(path.read_bytes()).hexdigest()
                                       for name, path in paths.items() if path.is_file()},
              "source_file": str(paths["source.rs"]), "source_line": args.source_line,
              "source_landing_proof": {"visible_cursor_required": True, "row_prefix": source_prefix,
                                       "prefix_unique_in_source": source_prefix_unique,
                                       "ambiguous_prefix_requires_exact_line_notice": True},
              "samples_per_case": args.samples, "summary": summary,
              "returns": {case: {"commands": dict(Counter(command for operation in operations
                  if operation["case"] == case and operation["action"] == "return"
                  for event in operation["roots"] for command in event["commands"])),
                  "outcomes": dict(Counter(event["sample"]["outcome"] for operation in operations
                  if operation["case"] == case and operation["action"] == "return" for event in operation["roots"]))}
                  for case, *_ in cases}, "operations": operations,
              "limits": "Local PTY and runtime ingress-to-flush timing; no SSH/display or CPU acceptance claim. "
                        "All dump roots retained, including setup/timers/workers; unfinished dump roots may remain open. "
                        f"Directory destination surface: {args.directory_view}. "
                        "Generated c-list controller links are outside this local filesystem cohort."}
    assert result["harness_sha256"] == result["harness_sha256_after"], "observer changed during run"
    assert result["fixture_sha256"] == result["fixture_sha256_after"], "source/fixtures changed during run"
    (root / "summary.json").write_text(json.dumps(result, indent=2))
    print(json.dumps({"host": suffix, "width": width, "summary": summary}), flush=True)
    return result


class CorrelationTests(unittest.TestCase):
    def test_animation_trace_does_not_require_an_interaction_sample(self):
        records = [
            {"type": "event_started", "event_id": 1, "origin": "timer"},
            {"type": "event_ended", "event_id": 1, "class": "animation", "outcome": "presented"},
        ]
        roots = roots_since({"trace": {"records": records}, "recent_samples": []}, 0)
        self.assertEqual(len(roots), 1)
        self.assertIsNone(roots[0]["sample"])
        records[1]["class"] = "interaction"
        with self.assertRaisesRegex(AssertionError, "completed root evidence missing"):
            roots_since({"trace": {"records": records}, "recent_samples": []}, 0)

    """Pure admission tests: no terminal or application process is started."""
    @staticmethod
    def root(event_id, trace_id, *, origin="mouse", presented=False, target=None, serial=1):
        at = 200 if presented else 120
        return {"event_id": event_id, "trace_id": trace_id, "origin": origin,
                "commands": ["core/mouse-follow-link"] if event_id == 1 else [],
                "start": {"at_ns": 100},
                "end": {"outcome": "presented" if presented else "coalesced",
                        "end_ns": at, "first_response_ns": 110 if event_id == 1 else None},
                "presentations": [{"serial": serial, "at_ns": at, "changed": True, "rows": 1, "bytes": 20}]
                                 if presented else [],
                "milestones": [{"name": "Flushed", "at_ns": at}] if presented else [],
                "metadata": [{"type": "link", "target_trace_id": target}] if target else []}

    def test_repeated_source_row_requires_exact_point_notice(self):
        self.assertFalse(source_landing_ready("tui.rs", "}", "tui.rs", "}", False, 61, False))
        self.assertFalse(source_landing_ready("tui.rs 1/100", "}", "tui.rs", "}", False, 61, False))
        self.assertTrue(source_landing_ready("tui.rs 61/100", "}", "tui.rs", "}", False, 61, False))

    def test_source_destination_requires_visible_foreground_cursor(self):
        text, row = "tui.rs", "mod interaction_context;"
        self.assertTrue(source_landing_ready(text, row, "tui.rs", row, True, 61, False))
        self.assertFalse(source_landing_ready(text, row, "tui.rs", row, True, 61, True))
        self.assertFalse(source_landing_ready(text + " ORIGIN_BODY", row, "tui.rs", row, True, 61, False))

    def test_missing_mouse_identity_cannot_seed_unrelated_none_completion(self):
        press = self.root(1, None)
        unrelated = self.root(3, None, origin="worker", presented=True)
        with self.assertRaisesRegex(AssertionError, "identity missing"):
            physical_click([press, unrelated], [press], 0, 1)

    def test_unrelated_none_root_cannot_complete_known_mouse_trace(self):
        press = self.root(1, "press-trace")
        unrelated = self.root(3, None, origin="worker", presented=True)
        with self.assertRaisesRegex(AssertionError, "no correlated completed-flush root"):
            physical_click([press, unrelated], [press], 0, 1)

    def test_linked_worker_can_complete_destination_without_adopting_later_fade(self):
        press = self.root(1, "press-trace")
        release = self.root(2, "release-trace", target="press-trace")
        worker = self.root(3, "worker-trace", origin="worker", presented=True, target="release-trace")
        fade = self.root(4, "fade-trace", origin="timer", presented=True, target="worker-trace", serial=2)
        unrelated = self.root(5, None, origin="worker", presented=True)
        result = physical_click([press, release, worker, fade, unrelated], [press, release], 0, 1)
        self.assertEqual(result["completion_event_id"], 3)
        self.assertEqual(result["completion_origin"], "worker")
        self.assertNotIn(5, result["correlated_event_ids"])
        self.assertIn(4, result["correlated_event_ids"], "later fades remain diagnostic evidence")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--outputdir", required=True, type=Path)
    parser.add_argument("--width", action="append", type=int, choices=(100, 54))
    parser.add_argument("--host", action="append", choices=("org", "md"), help="host mode; repeat to select both (default: both)")
    parser.add_argument("--case", action="append", choices=("org-file", "markdown-file", "source-location", "directory-file"))
    parser.add_argument("--source-file", type=Path, help="real source file linked by the fixture hosts (default: small Rust fixture)")
    parser.add_argument("--source-line", type=int, default=61)
    parser.add_argument("--directory-view", choices=("buffer", "picker"), default="buffer", help="expected directory surface; picker supports historical controls")
    parser.add_argument("--samples", type=int, default=10)
    parser.add_argument("--pace-ms", type=float, default=80)
    args = parser.parse_args()
    # Plain PTY parsing cannot interpret tmux OSC passthrough.
    os.environ.pop("TMUX", None)
    os.environ.pop("TMUX_PANE", None)
    assert args.samples > 0 and args.pace_ms >= 0
    args.binary = args.binary.resolve()
    args.outputdir = args.outputdir.resolve()
    args.outputdir.mkdir(parents=True, exist_ok=True)
    if args.source_file is not None:
        args.source_file = args.source_file.resolve(strict=True)
    paths = fixture(args.outputdir / "fixture", args.source_file, args.source_line)
    for width in args.width or [100, 54]:
        for suffix in args.host or ("org", "md"):
            run(args, width, suffix, paths)


if __name__ == "__main__":
    main()
