#!/usr/bin/env python3
"""Observe M-x and isearch input surfaces through real PTY frames and trace roots.

Each edit is one physical key, with its own retained outcome. A chunk ends only
after C-g closes its minibuffer; explicit telemetry dumps never interrupt the
measured prompt. Prompt echo/selection observations are progressive feedback,
not proof of the application's completed-result boundary. No builds are run.
"""
from __future__ import annotations

import argparse
from collections import Counter, defaultdict
import hashlib
import json
import os
from pathlib import Path
import re
import time
import unittest

from interaction_latency_check import observe, percentiles, drain_until
from interaction_stats_check import wait_dump
from link_interaction_latency_check import LinkViewer, roots_since


def prompt(text: str, group: str) -> tuple[str, int | None, int | None] | None:
    pattern = (r"\bM-x:\s*(.*?)\s*$" if group == "mx" else
               r"\b(\d+)/(\d+)\s+Isearch\s+[→←]:\s*(.*?)\s*$")
    for row in text.splitlines():
        match = re.search(pattern, row)
        if match:
            return ((match[1], None, None) if group == "mx" else
                    (match[3], int(match[1]), int(match[2])))
    return None


def assign_roots(roots: list[dict], operations: list[dict]) -> list[dict]:
    # The final M-x opening belongs to the explicit dump, while earlier M-x
    # openings are measured input. Preserve the whole chunk separately.
    dumps = [event["event_id"] for event in roots
             if "core/execute-extended-command" in event["commands"]]
    assert dumps, "dump invocation has no authoritative command identity"
    cutoff = max(dumps)
    keys = [event for event in roots if event["origin"] == "key" and event["event_id"] < cutoff]
    expected = sum(operation["logical_inputs"] for operation in operations)
    assert len(keys) == expected, ("physical input evidence incomplete", expected, len(keys))
    at = 0
    for operation in operations:
        count = operation["logical_inputs"]
        operation["roots"] = keys[at:at + count]
        at += count
        for event in operation["roots"]:
            assert event["start"] and event["end"] and event["sample"], ("input outcome missing", event["event_id"])
    return keys


def fixtures(root: Path, source: Path | None) -> dict[str, Path]:
    root.mkdir(parents=True, exist_ok=True)
    body = "\n".join(f"needle occurrence {index:03d}" for index in range(80))
    paths = {suffix: root / f"origin.{suffix}" for suffix in ("org", "md", "rs")}
    paths["org"].write_text("* SURFACE_ORIGIN\n\n" + body + "\n")
    paths["md"].write_text("# SURFACE_ORIGIN\n\n" + body + "\n")
    if source is None:
        paths["rs"].write_text("// SURFACE_ORIGIN\n" + "\n".join(
            f"// needle occurrence {index:03d}" for index in range(80)) + "\n")
    else:
        paths["rs"] = source
    return paths


def summarize(operations: list[dict]) -> dict:
    summary = {}
    for case in dict.fromkeys(operation["case"] for operation in operations):
        selected = [operation for operation in operations if operation["case"] == case]
        events = [event for operation in selected for event in operation["roots"]]
        summary[case] = {
            "operations": len(selected), "physical_inputs": len(events),
            "commands": dict(Counter(command for event in events for command in event["commands"])),
            "outcomes": dict(Counter(event["sample"]["outcome"] for event in events)),
            "completed_result_ms": percentiles([event["sample"]["completed_result_us"] / 1000
                for event in events if event["sample"]["completed_result_us"] is not None]),
            "actionable_feedback_ms": percentiles([event["sample"]["first_response_us"] / 1000
                for event in events if event["sample"]["first_response_us"] is not None]),
            "pty_progressive_ms": {name: percentiles([operation["pty_ms"][name]
                for operation in selected if name in operation["pty_ms"]])
                for name in sorted({name for operation in selected for name in operation["pty_ms"]})},
            "first_operation": selected[0],
        }
    return summary


def run(args, group: str, suffix: str, width: int, path: Path, *, capture_report=False) -> dict:
    root = args.outputdir / f"{group}-{suffix}-{width}"
    root.mkdir(parents=True, exist_ok=False)
    state = root / "state"
    (root / "reports").mkdir()
    operations, reports, files = [], [], set()
    source_hash = hashlib.sha256(path.read_bytes()).hexdigest()
    harness_hash = hashlib.sha256(Path(__file__).read_bytes()).hexdigest()
    query = args.search_query or ("mod" if args.source_file and suffix == "rs" else "needle")
    assert query.isascii() and query.isalpha(), "search query must contain only ASCII letters"
    if group == "isearch":
        assert path.read_text().casefold().count(query.casefold()) >= 2, "fixture needs at least two repeatable query matches"
    with LinkViewer(args.binary, [], width, root,
                    arguments=["--fps", "auto", str(path)], cwd=path.parent,
                    extra_env={"XDG_STATE_HOME": str(state)}) as view:
        view.wait_for(lambda text: path.name in text and not view.screen.cursor.hidden and
                      any(row.strip() for row in view.rows()[1:-2]) and "Loading source" not in text,
                      "prepared initial buffer", timeout=10)
        drain_until(view, time.monotonic() + .08)
        def dump():
            assert prompt(view.text(), "mx") is None and prompt(view.text(), "isearch") is None
            view.execute("interaction-stats-dump")
            filename, report = wait_dump(view, state, files)
            files.add(filename)
            view.wait_text("Saved interaction statistics", timeout=10)
            drain_until(view, time.monotonic() + .02)
            (root / "reports" / f"{len(files):04}.json").write_text(json.dumps(report))
            reports.append(report)
            return report
        report = dump()
        watermark = max(record["event_id"] for record in report["trace"]["records"])
        pending = []
        def step(data, case, ready, cycle):
            result = observe(view, data, {"semantic_feedback": ready}, args.pace_ms)
            result.update({"cycle": cycle, "case": case, "input_hex": data.hex(),
                           "logical_inputs": 1, "input_delivery": "single logical key; text edits are one byte each"})
            if result.get("missing_observations"):
                (root / "failure-screen.txt").write_text(view.text())
                raise AssertionError(f"{group}/{suffix}/{width}/{case}: semantic feedback missing")
            operations.append(result)
            pending.append(result)
        def checkpoint():
            nonlocal watermark
            report = dump()
            assert report["trace"]["transport_records_dropped"] == 0, "transport loss invalidates cohort"
            roots = roots_since(report, watermark)
            assign_roots(roots, pending)
            (root / f"chunk-{len(files):04}.json").write_text(json.dumps({
                "watermark": watermark, "operations": pending, "all_roots": roots,
                "unfinished_root_ids": [event["event_id"] for event in roots if event["end"] is None],
                "trace_loss": {key: report["trace"][key] for key in ("transport_records_dropped", "old_records_evicted")},
                "raw_frame_ends": view.raw_ends, "parsed_frames": view.frames,
                "buffered_frames": view.pending.count(b"\x1b[?2026l")}, indent=2))
            assert view.raw_ends == view.frames + view.pending.count(b"\x1b[?2026l")
            watermark = max(record["event_id"] for record in report["trace"]["records"])
            pending.clear()
        for cycle in range(args.samples):
            step(b"\x1bx" if group == "mx" else b"\x13", "open",
                 lambda text: prompt(text, group) is not None, cycle)
            typed = ""
            for index, char in enumerate("re" if group == "mx" else query):
                typed += char
                step(char.encode(), f"type-{index + 1}",
                     lambda text, expected=typed: (value := prompt(text, group)) is not None and value[0] == expected
                     and (group == "mx" or (value[2] is not None and value[2] > 1)),
                     cycle)
            if group == "mx":
                step(b"\x7f", "backspace", lambda text: (value := prompt(text, group)) is not None and value[0] == "r", cycle)
            else:
                step(b"\x7f", "broaden", lambda text: (value := prompt(text, group)) is not None and
                     value[0] == query[:-1] and value[2] is not None and value[2] > 1, cycle)
                step(query[-1].encode(), "retype", lambda text: (value := prompt(text, group)) is not None and
                     value[0] == query and value[2] is not None and value[2] > 1, cycle)
                previous = prompt(view.text(), group)
                assert previous and previous[2] and previous[2] > 1, "repeat requires multiple rendered matches"
                step(b"\x13", "repeat", lambda text: (value := prompt(text, group)) is not None and
                     value[0] == query and value[1] != previous[1], cycle)
            step(b"\x07", "cancel", lambda text: prompt(text, group) is None and path.name in text, cycle)
            if (cycle + 1) % args.dump_every == 0:
                checkpoint()
        if pending:
            checkpoint()
        assert not view.open_log.exists(), "prompt observation unexpectedly used external handoff"
        (root / "final-screen.txt").write_text(view.text())
    result = {"group": group, "suffix": suffix, "width": width, "samples": args.samples,
              "binary": str(args.binary), "binary_sha256": hashlib.sha256(args.binary.read_bytes()).hexdigest(),
              "source": str(path), "source_sha256": source_hash,
              "source_sha256_after": hashlib.sha256(path.read_bytes()).hexdigest(),
              "harness_sha256": harness_hash, "harness_sha256_after": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
              "search_query": query if group == "isearch" else None,
              "summary": summarize(operations), "operations": operations,
              "transport_loss": max(report["trace"]["transport_records_dropped"] for report in reports),
              "limits": "Prompt echo and selection are progressive observations; completed-result timing is the app's retained ingress-to-final-flush boundary. "
                        "Every physical key outcome is retained, including coalesced/cancelled/no-change; only presented outcomes enter completed percentiles. "
                        "Dumps are outside active minibuffers. All raw roots remain in chunk/report files. No SSH/display or CPU acceptance claim."}
    assert result["source_sha256"] == result["source_sha256_after"]
    assert result["harness_sha256"] == result["harness_sha256_after"]
    (root / "summary.json").write_text(json.dumps(result, indent=2))
    print(json.dumps({"group": group, "suffix": suffix, "width": width, "summary": result["summary"]}), flush=True)
    if capture_report:
        result["reports"] = reports
        result["ui_tid"] = view.process.pid
    return result


class SurfaceTests(unittest.TestCase):
    def test_prompt_parser_keeps_query_and_occurrence_identity(self):
        self.assertEqual(prompt("1/20  M-x: re\n", "mx"), ("re", None, None))
        self.assertEqual(prompt("2/80 Isearch →: needle\n", "isearch"), ("needle", 2, 80))
        self.assertIsNone(prompt("ordinary body needle", "isearch"))

    def test_root_assignment_preserves_cancelled_and_no_change(self):
        def event(event_id, command, outcome):
            return {"event_id": event_id, "origin": "key", "commands": [command],
                    "start": {"at_ns": 0}, "end": {"outcome": outcome}, "sample": {"outcome": outcome}}
        operations = [{"logical_inputs": 1}, {"logical_inputs": 1}]
        roots = [event(1, "core/execute-extended-command", "no_change"),
                 event(2, "core/minibuffer-cancel", "cancelled"),
                 event(3, "core/execute-extended-command", "presented")]
        assigned = assign_roots(roots, operations)
        self.assertEqual([value["sample"]["outcome"] for value in assigned], ["no_change", "cancelled"])
        with self.assertRaisesRegex(AssertionError, "evidence incomplete"):
            assign_roots(roots[1:], operations)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--outputdir", type=Path, required=True)
    parser.add_argument("--group", action="append", choices=("mx", "isearch"))
    parser.add_argument("--suffix", action="append", choices=("org", "md", "rs"))
    parser.add_argument("--width", action="append", type=int, choices=(100, 54))
    parser.add_argument("--samples", type=int, default=50)
    parser.add_argument("--dump-every", type=int, default=5)
    parser.add_argument("--pace-ms", type=float, default=40)
    parser.add_argument("--source-file", type=Path)
    parser.add_argument("--fixture-file", type=Path,
                        help="use an existing fixture with exactly one --suffix")
    parser.add_argument("--search-query")
    args = parser.parse_args()
    assert args.samples > 0 and 1 <= args.dump_every <= 5 and args.pace_ms >= 0
    args.binary = args.binary.resolve(strict=True)
    args.outputdir = args.outputdir.resolve()
    args.outputdir.mkdir(parents=True, exist_ok=True)
    if args.source_file:
        args.source_file = args.source_file.resolve(strict=True)
    os.environ.pop("TMUX", None)
    os.environ.pop("TMUX_PANE", None)
    paths = fixtures(args.outputdir / "fixture", args.source_file)
    if args.fixture_file:
        assert args.suffix and len(args.suffix) == 1, "--fixture-file requires one --suffix"
        paths[args.suffix[0]] = args.fixture_file.resolve(strict=True)
    for group in args.group or ("mx", "isearch"):
        for suffix in args.suffix or ("org", "md", "rs"):
            for width in args.width or (100, 54):
                run(args, group, suffix, width, paths[suffix])


if __name__ == "__main__":
    main()
