#!/usr/bin/env python3
"""Profile M-z with synthetic private databases and actual completed PTY frames.

No user database is read. --binary is a diagnostic; --control/--candidate adds
six rotating arm orders and an A/A null. Each launch repeats M-z/C-g in one
process and retains its first operation. One launch per arm/case is discarded
as warmup. Dumps immediately after every M-z/C-g pair preserve both exact EventIds.
The menu owns M-x, so diagnostic commands run only after cancellation.
Wall times include local scheduling and PTY transport, not SSH/display latency.
No hardware instruction counts are collected: whole-session perf counters would
include startup, diagnostics and idle waits rather than isolate command cost.
"""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import itertools
import json
import os
from pathlib import Path
import platform
import re
import struct
import time

from interaction_latency_check import TimingViewer, analyze, drain_until, observe, percentiles
from interaction_stats_check import wait_dump
from zoxide_check import menu_open
from directory_startup_profile import process_memory_kb

CASES = ("native-binary", "native-text", "both-files-fallback", "unknown-binary-fallback")
JUMP, CANCEL = b"\x1bz", b"\x07"


def sha(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def fixture(root: Path, count: int) -> dict:
    """One stable set of real paths for all formats, arms and rounds."""
    root.mkdir(parents=True, exist_ok=True)
    project = root / "projects"
    paths = []
    for i in range(count):
        path = project / f"group-{i // 4:03}" / f"project-{i:03}" / "work"
        path.mkdir(parents=True, exist_ok=True)
        (path.parent / ".git").mkdir(exist_ok=True)
        (path / "preview.org").write_text(f"* Project {i:03}\nPREVIEW_{i:03}\n")
        paths.append(path)
    origin = root / "origin"
    origin.mkdir(exist_ok=True)
    source = origin / "start.org"
    source.write_text("* Origin\nPROFILE_ORIGIN_BODY\n")
    (origin / ".git").mkdir(exist_ok=True)
    # Strict ranks and equal old epochs avoid ties and frecency band transitions.
    binary = bytearray(struct.pack("<IQ", 3, count))
    lines = []
    for index, path in enumerate(paths):
        encoded = str(path).encode()
        rank = float(index + 1)
        binary.extend(struct.pack("<Q", len(encoded)))
        binary.extend(encoded)
        binary.extend(struct.pack("<dQ", rank, 1_700_000_000))
        lines.append(f"1700000000\t{rank:.2f}\t{path}\n")
    choices = root / "choices.txt"
    choices.write_text("".join(f"{path}\n" for path in reversed(paths)))
    dbs = {}
    for case in CASES:
        db = root / case
        db.mkdir(exist_ok=True)
        # Exact known filenames only: temporary files are not provider inputs.
        if case in {"native-binary", "both-files-fallback"}:
            (db / "db.zo").write_bytes(binary)
        if case in {"native-text", "both-files-fallback"}:
            (db / "db.txt").write_text("".join(lines))
        if case == "unknown-binary-fallback":
            (db / "db.zo").write_bytes(struct.pack("<I", 0xffff_ffff))
        dbs[case] = db
    bins = root / "stub-bin"
    bins.mkdir(exist_ok=True)
    stub = bins / "zoxide"
    stub.write_text("#!/bin/sh\n"
                    "[ \"$#\" -eq 2 ] && [ \"$1\" = query ] && [ \"$2\" = --list ] || exit 2\n"
                    "printf 'query --list\\n' >> \"$PERE_ZOXIDE_CALLS\"\n"
                    "cat -- \"$PERE_ZOXIDE_CHOICES\"\n")
    stub.chmod(0o755)
    faces = root / "faces.toml"
    faces.write_text("# Private built-in default faces.\n")
    faces.with_suffix(".state.toml").write_text("overlays = []\n")
    digest = hashlib.sha256(binary + "".join(lines).encode() + choices.read_bytes()).hexdigest()
    return {"source": source, "origin": origin, "dbs": dbs, "choices": choices,
            "bins": bins, "faces": faces, "sha256": digest, "count": count}


def watermark(report: dict) -> int:
    return max((row["event_id"] for row in report["trace"]["records"]), default=0)


def event_evidence(report: dict, after: int, expected: str, event_id: int | None = None) -> dict:
    result = analyze([report], after, {expected})
    events = [event for event in result["events"] if event_id is None or event["event_id"] == event_id]
    assert len(events) == 1, (expected, after, result)
    event = events[0]
    assert event["has_root_end"] and event["outcome"] == "presented", event
    assert result["transport_dropped_max"] == 0, result
    records = [r for r in report["trace"]["records"] if r["event_id"] == event["event_id"]]
    names = {int(r["span_id"], 16): r["value"] for r in records
             if r["type"] == "attribute" and r["key"] == "pere.stage.name"}
    event["stages"] = [{"name": names.get(r["span_id"], "unlabeled"),
                        "duration_ms": (r["end_ns"] - r["start_ns"]) / 1e6}
                       for r in records if r["type"] == "span" and r["phase"] == "Stage"]
    event["sample"] = next(s for s in report["recent_samples"] if s["event_id"] == event["event_id"])
    event["trace_records"] = records
    root = next(record for record in records if record["type"] == "event_ended")
    event["publications"] = [{"stage": record["stage"], "reason": record["reason"],
                              "generation": record["generation"], "frame": record["frame"],
                              "serial": record["serial"],
                              "elapsed_ms": (record["at_ns"] - root["start_ns"]) / 1e6}
                             for record in records if record["type"] == "result_publication"]
    return event


def normalized_screen(view: TimingViewer) -> list[str]:
    # The echo contains per-launch diagnostic output filenames. All rows above
    # it, including exact displayed directory spellings, must agree. The menu's
    # source-count label may carry a projects qualifier; compare rows only.
    return [re.sub(r"Zoxide(?: projects)?:", "Zoxide:", row) for row in view.rows()[:-1]]


def run(args, binary: Path, arm: str, case: str, width: int, data: dict, label: str) -> dict:
    root = args.output / f"{data['count']}-{width}-{case}-{label}-{arm}"
    root.mkdir()
    state, calls = root / "state", root / "calls.txt"
    previous = set()
    environment = {"XDG_STATE_HOME": str(state), "_ZO_DATA_DIR": str(data["dbs"][case]),
                   "_ZO_RESOLVE_SYMLINKS": "0", "PERE_ZOXIDE_CHOICES": str(data["choices"]),
                   "PERE_ZOXIDE_CALLS": str(calls), "PERE_FACES": str(data["faces"]),
                   "PATH": f"{data['bins']}{os.pathsep}{os.environ.get('PATH', '')}"}
    prefix = ["choom", "-n", "1000", "--", "taskset", "-c", str(args.cpu)]
    if not args.allow_aslr:
        prefix.extend(["setarch", platform.machine(), "-R"])
    operations, query_operations = [], []
    def dump(view):
        view.execute("interaction-stats-dump")
        path, report = wait_dump(view, state, previous)
        previous.add(path)
        view.wait_text("Saved interaction statistics", timeout=10)
        drain_until(view, time.monotonic() + .02)
        return report
    with TimingViewer(binary, [data["source"]], width, root, cwd=data["origin"],
                      arguments=["--fps", args.fps, str(data["source"])],
                      command_prefix=prefix, extra_env=environment) as view:
        view.wait_text("PROFILE_ORIGIN_BODY", timeout=20)
        if args.origin == "directory":
            view.send(b"xd")
            view.wait_for(lambda text: "Search:" in text and "start.org" in text, "directory ready")
        drain_until(view, time.monotonic() + .1)
        report = dump(view)
        after = watermark(report)
        for index in range(args.samples):
            pending, queries = [], []
            for command, key, predicate in [
                ("core/zoxide-jump", JUMP, lambda text: menu_open(text) and "group-000/" in text
                 and f"project-{data['count'] - 1:03}/" in text and "Refreshing" not in text),
                ("core/menu-cancel", CANCEL, lambda text: not menu_open(text)
                 and ("Search:" in text if args.origin == "directory" else "PROFILE_ORIGIN_BODY" in text)),
            ]:
                count_before = len(calls.read_text().splitlines()) if calls.exists() else 0
                memory_before = process_memory_kb(view.process.pid, binary)
                conditions, first_options = {"usable_frame": predicate}, []
                if command == "core/zoxide-jump":
                    def options_ready(text):
                        ready = (menu_open(text) and f"project-{data['count'] - 1:03}/" in text
                                 and "Refreshing" not in text)
                        if ready and not first_options:
                            first_options.append({"screen": normalized_screen(view),
                                                  "preview_loading": "Loading preview" in text})
                        return ready
                    conditions["options_ready"] = options_ready
                observation = observe(view, key, conditions, 0)
                if first_options:
                    observation["options_frame"] = first_options[0]
                if observation.get("missing_observations"):
                    (root / "failure-screen.txt").write_text(view.text())
                    raise AssertionError((observation, view.text()))
                drain_until(view, time.monotonic() + .05)
                screen = normalized_screen(view)
                (root / ("last-open-screen.txt" if command == "core/zoxide-jump" else "last-cancel-screen.txt")).write_text("\n".join(screen))
                count_after = len(calls.read_text().splitlines()) if calls.exists() else 0
                delta = count_after - count_before
                if command == "core/zoxide-jump" and (arm == "candidate" or args.expect_native):
                    assert delta == int(case not in {"native-binary", "native-text"}), (case, delta)
                pending.append((command, observation, screen, delta, memory_before,
                                process_memory_kb(view.process.pid, binary)))
                if args.queries and command == "core/zoxide-jump":
                    # Receipt time for unchanged memberships cannot prove readiness;
                    # retain exact command/result-publication flushes instead.
                    for key in [b"0", b"8", b"1", b"\x7f", b"|", b"a"]:
                        sent = time.perf_counter_ns()
                        view.send(key)
                        drain_until(view, time.monotonic() + .06)
                        queries.append({"key_hex": key.hex(), "sent_ns": sent,
                                        "screen": normalized_screen(view)})
                    for key, predicate in [
                        (b"\x1b[F", lambda text: menu_open(text) and "project-000/" in text and "preview.org" in text),
                        (b"\x1b[H", lambda text: menu_open(text) and f"project-{data['count'] - 1:03}/" in text and "group-000/" in text),
                    ]:
                        observation = observe(view, key, {"viewport_and_preview": predicate}, 0)
                        assert not observation.get("missing_observations"), (observation, view.text())
                        drain_until(view, time.monotonic() + .06)
                        queries.append({"key_hex": key.hex(), "pty": observation,
                                        "screen": normalized_screen(view)})
            report = dump(view)
            if queries:
                commands = {"core/directory-search-self-insert", "core/minibuffer-delete-backward-char",
                            "core/minibuffer-select-last-result", "core/minibuffer-select-first-result"}
                events = analyze([report], after, commands)["events"]
                assert len(events) == len(queries), (events, queries)
                for observed, event in zip(queries, events):
                    evidence = event_evidence(report, after, event["command"], event["event_id"])
                    evidence.update(observed)
                    evidence["operation"] = index
                    query_operations.append(evidence)
            for command, observation, screen, delta, memory_before, memory_after in pending:
                event = event_evidence(report, after, command)
                event.update({"operation": index, "pty": observation, "subprocess_calls": delta,
                              "memory_before_kb": memory_before, "memory_after_kb": memory_after,
                              "screen": screen, "screen_sha256": hashlib.sha256("\n".join(screen).encode()).hexdigest()})
                operations.append(event)
            after = watermark(report)
    return {"arm": arm, "case": case, "width": width, "choices": data["count"],
            "label": label, "loadavg": list(os.getloadavg()), "operations": operations,
            "query_operations": query_operations,
            "subprocess_calls": len(calls.read_text().splitlines()) if calls.exists() else 0}


def summary(runs: list[dict]) -> list[dict]:
    groups = {}
    for run in runs:
        key = (run["choices"], run["width"], run["case"])
        groups.setdefault(key, []).append(run)
    result = []
    for key, cohort in groups.items():
        arms = {}
        for arm in sorted({r["arm"] for r in cohort}):
            operations = [op for r in cohort if r["arm"] == arm for op in r["operations"]
                          if op["command"] == "core/zoxide-jump"]
            stages = sorted({s["name"] for op in operations for s in op["stages"]})
            arms[arm] = {"elapsed_ms": percentiles([op["elapsed_ms"] for op in operations]),
                         "first_response_ms": percentiles([op["first_response_ms"] for op in operations
                                                            if op["first_response_ms"] is not None]),
                         "memory_ready_kb": {field: percentiles([op["memory_after_kb"][field] for op in operations
                                                 if op["memory_after_kb"] and field in op["memory_after_kb"]])
                                             for field in ("VmRSS", "VmHWM")},
                         "pty_ms": percentiles([op["pty"]["pty_ms"]["usable_frame"] for op in operations]),
                         "options_ready_ms": percentiles([op["pty"]["pty_ms"]["options_ready"] for op in operations]),
                         "worker_tasks_ms": {name: percentiles([t["retained_total_ms"] for op in operations
                                               for t in op["worker_tasks"] if t["name"] == name])
                                             for name in sorted({t["name"] for op in operations for t in op["worker_tasks"]})},
                         "phases_ms": {name: percentiles([op["phases_ms"][name] for op in operations if name in op["phases_ms"]])
                                       for name in sorted({name for op in operations for name in op["phases_ms"]})},
                         "first_operations_ms": [op["elapsed_ms"] for op in operations if op["operation"] == 0],
                         "stages_ms": {name: percentiles([s["duration_ms"] for op in operations
                                         for s in op["stages"] if s["name"] == name]) for name in stages},
                         "query_options_flush_ms": {
                             key: percentiles([publication["elapsed_ms"] for r in cohort if r["arm"] == arm
                                               for op in r["query_operations"] if op["key_hex"] == key
                                               for publication in op["publications"]
                                               if publication["stage"] in {"initial_content", "updated_content"}])
                             for key in sorted({op["key_hex"] for r in cohort if r["arm"] == arm
                                                for op in r["query_operations"]})},
                         "query_elapsed_ms": {
                             key: percentiles([op["elapsed_ms"] for r in cohort if r["arm"] == arm
                                               for op in r["query_operations"] if op["key_hex"] == key])
                             for key in sorted({op["key_hex"] for r in cohort if r["arm"] == arm
                                                for op in r["query_operations"]})},
                         "subprocess_calls": sum(op["subprocess_calls"] for op in operations)}
        parity = True
        for label in {r["label"] for r in cohort}:
            rows = [r for r in cohort if r["label"] == label]
            if len(rows) > 1:
                parity &= all([o["screen"] for o in row["operations"]] ==
                              [o["screen"] for o in rows[0]["operations"]] for row in rows[1:])
                parity &= all([o["screen"] for o in row["query_operations"]] ==
                              [o["screen"] for o in rows[0]["query_operations"]] for row in rows[1:])
        ratios = {}
        for arm in ("candidate", "null"):
            values = []
            for label in sorted({r["label"] for r in cohort}):
                paired = {r["arm"]: r for r in cohort if r["label"] == label}
                if arm in paired and "control" in paired:
                    def median_elapsed(row):
                        return percentiles([o["elapsed_ms"] for o in row["operations"]
                                            if o["command"] == "core/zoxide-jump"])["p50"]
                    control = median_elapsed(paired["control"])
                    if control:
                        values.append(median_elapsed(paired[arm]) / control)
            if values:
                ratios[arm + "_over_control"] = percentiles(values)
        result.append({"choices": key[0], "width": key[1], "case": key[2], "arms": arms,
                       "screen_parity": parity, "paired_elapsed_ratios": ratios})
    return result


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--control", type=Path)
    parser.add_argument("--candidate", type=Path)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--cases", choices=CASES, nargs="+", default=list(CASES))
    parser.add_argument("--widths", choices=(54, 100), nargs="+", type=int, default=[100, 54])
    parser.add_argument("--choices", choices=(16, 82, 100, 256, 4096), nargs="+", type=int, default=[16, 256])
    parser.add_argument("--queries", action="store_true", help="also retain paced narrowing, backspace and OR edits")
    parser.add_argument("--samples", type=int, default=4)
    parser.add_argument("--rounds", type=int, default=6)
    parser.add_argument("--cpu", type=int, default=18)
    parser.add_argument("--origin", choices=("directory", "org"), default="directory")
    parser.add_argument("--allow-aslr", action="store_true", help="diagnostic only; no setarch -R")
    parser.add_argument("--fps", choices=("none", "auto", "30", "60", "120"), default="none",
                        help="shipped frame policy (default: none, matching the viewer)")
    parser.add_argument("--expect-native", action="store_true", help="assert native/fallback invocation policy in single-arm runs")
    args = parser.parse_args()
    compare = bool(args.control or args.candidate)
    if compare == bool(args.binary) or compare and not (args.control and args.candidate):
        parser.error("choose --binary OR both --control and --candidate")
    if not 1 <= args.samples <= 6 or args.rounds < 1:
        parser.error("samples must be 1..6 and rounds must be positive")
    if args.output is None:
        args.output = Path.home() / ".cache/peregrine/zoxide-profile" / datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S.%fZ")
    args.output = args.output.resolve()
    repo = Path(__file__).resolve().parents[1]
    if args.output.is_relative_to(repo):
        parser.error("output must be outside the repository")
    args.output.mkdir(parents=True, exist_ok=False)
    binaries = ({"control": args.control.resolve(), "candidate": args.candidate.resolve(), "null": args.control.resolve()}
                if compare else {"diagnostic": args.binary.resolve()})
    data_by_count = {count: fixture(args.output / f"fixture-{count}", count) for count in args.choices}
    manifest = Path.home() / ".cache/peregrine/bin/MANIFEST.tsv"
    provenance = manifest.read_text().splitlines() if manifest.exists() else []
    receipt = {"schema_version": 1, "harness_sha256": sha(Path(__file__)),
               "scope": "local completed-frame PTY and retained application command spans; no instruction counters",
               "arguments": {key: str(value) if isinstance(value, Path) else value for key, value in vars(args).items()},
               "binaries": {arm: {"path": str(path), "sha256": sha(path),
                                      "retain_manifest_rows": [line for line in provenance if line.split("\t")[1] == path.name]}
                            for arm, path in binaries.items()},
               "fixtures": {count: data["sha256"] for count, data in data_by_count.items()}, "runs": []}
    raw = args.output / "runs.jsonl"
    orders = list(itertools.permutations(binaries)) if compare else [tuple(binaries)]
    for count, width, case in itertools.product(args.choices, args.widths, args.cases):
        data = data_by_count[count]
        for arm, binary in binaries.items():
            run(args, binary, arm, case, width, data, "warmup")
        for round_index in range(args.rounds if compare else 1):
            for arm in orders[round_index % len(orders)]:
                row = run(args, binaries[arm], arm, case, width, data, f"round-{round_index}")
                receipt["runs"].append(row)
                with raw.open("a") as stream:
                    stream.write(json.dumps(row) + "\n")
                print(json.dumps({key: row[key] for key in ("arm", "case", "width", "choices", "label", "subprocess_calls")}), flush=True)
    receipt["summary"] = summary(receipt["runs"])
    receipt["comparative_order_complete"] = compare and args.rounds % 6 == 0 and not args.allow_aslr
    (args.output / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n")
    print(json.dumps({"output": str(args.output), "runs": len(receipt["runs"]),
                      "screen_parity": all(row["screen_parity"] for row in receipt["summary"]),
                      "comparative_order_complete": receipt["comparative_order_complete"]}))
    assert all(row["screen_parity"] for row in receipt["summary"]), "screen parity differs; inspect receipt"


if __name__ == "__main__":
    main()
