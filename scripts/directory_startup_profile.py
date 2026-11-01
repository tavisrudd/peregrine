#!/usr/bin/env python3
"""Compare nested-directory startup and picker readiness through complete PTY frames.

This measures end-to-end process startup and UI readiness for a deterministic
nested tree. Hardware counters cover the normal retained viewer process from
launch through normal exit; they do not isolate filesystem scanning or sorting.
"""
from __future__ import annotations

import argparse
import datetime as dt
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import sys
import time
import tempfile
import unittest
from types import SimpleNamespace

REPO = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO / "scripts"))
sys.path.insert(0, str(REPO))
from core_event_check import HEIGHT, Viewer  # noqa: E402
from directory_tree_fixture import CACHE, prepare_cached  # noqa: E402
from directory_markers import SOURCE_MARKER, preview_marker  # noqa: E402
from scripts.bench_ab import ARMS, ORDERS, PICKER_START_KEYS, picker_observation  # noqa: E402

PERF_EVENTS = ("instructions:u,cycles:u,branches:u,branch-misses:u,"
               "page-faults,minor-faults")
ROUTES = ("no-argument", "explicit-directory", "x-d", "find-project-file")
WIDTHS = (100, 54)
FILE_COUNTS = (1_000, 5_000, 10_000)
COUNT_PROBE_QUERY = "!__pere_profile_absent__"
PROFILE_CACHE = Path.home() / ".cache/peregrine"


class TimedViewer(Viewer):
    """Viewer that timestamps only complete synchronized terminal frames."""

    def __init__(self, binary: Path, *args, **kwargs):
        self.binary = Path(binary)
        self.observed_frames: list[dict] = []
        super().__init__(binary, *args, **kwargs)

    def _read_frame(self, deadline: float) -> bool:
        if not super()._read_frame(deadline):
            return False
        self.observed_frames.append({"at_ns": time.perf_counter_ns(), "text": self.text()})
        return True

    def observed_at(self, predicate) -> int:
        for frame in self.observed_frames:
            if predicate(frame["text"]):
                return frame["at_ns"]
        raise AssertionError("ready screen has no recorded complete frame")


def search_prompt(text: str) -> bool:
    return "Search:" in text


def tree_listing_ready(text: str, expected_nodes: int) -> bool:
    expected = str(expected_nodes)
    return (search_prompt(text) and re.search(rf"\b{expected} matches\b", text) is not None
            and "limited scan" not in text
            and re.search(r"\b\d+ unlisted\b", text) is not None)


def tree_populated_ready(text: str) -> bool:
    # A root-only launcher seed has neither a child filename nor connectors.
    return (search_prompt(text) and "000-preview.org" in text
            and any(connector in text for connector in ("├", "└", "│")))


def tree_blank_root_ready(text: str, source_marker: str, preview_marker: str) -> bool:
    return (tree_populated_ready(text) and source_marker not in text
            and preview_marker not in text)


def tree_query_probe_ready(text: str, expected_nodes: int) -> bool:
    return (tree_listing_ready(text, expected_nodes)
            and f"Search: {COUNT_PROBE_QUERY}" in text)


def tree_initial_counts_visible(text: str) -> bool:
    return re.search(r"\b\d+ matches\b", text) is not None


def tree_preview_ready(text: str, expected_nodes: int, marker: str) -> bool:
    return tree_listing_ready(text, expected_nodes) and marker in text


def picker_initial_ready(text: str, expected_files: int, source_marker: str) -> bool:
    observed = picker_observation(text.splitlines())
    if observed is None:
        return False
    selected, total, previews, query = observed
    return (selected == 1 and total == expected_files and not previews
            and query == "" and source_marker in text)


def picker_fresh_preview_ready(text: str, expected_files: int, marker: str,
                               source_marker: str) -> bool:
    observed = picker_observation(text.splitlines())
    if observed is None:
        return False
    selected, total, previews, query = observed
    return (selected == 2 and total == expected_files and previews == {0}
            and query == "" and marker in text and source_marker not in text)


def process_memory_kb(pid: int, binary: Path) -> dict | None:
    """Read RSS/HWM from the viewer process beneath the perf/session wrappers."""
    target = str(binary.resolve())
    pending = [pid]
    seen: set[int] = set()
    while pending:
        current = pending.pop()
        if current in seen:
            continue
        seen.add(current)
        proc = Path("/proc") / str(current)
        try:
            children = (proc / "task" / str(current) / "children").read_text().split()
            pending.extend(int(child) for child in children)
            first_arg = (proc / "cmdline").read_bytes().split(b"\0", 1)[0].decode(errors="replace")
            if str(Path(first_arg).resolve()) != target:
                continue
            status = (proc / "status").read_text()
        except (FileNotFoundError, ProcessLookupError, PermissionError, ValueError):
            continue
        fields = {name: int(value) for name, value in
                  re.findall(r"^(VmRSS|VmHWM):\s+(\d+) kB$", status, re.MULTILINE)}
        if fields:
            return fields
    return None


def perf_prefix(counter_path: Path, cpu: int, aslr: bool) -> list[str]:
    prefix = []
    if counter_path is not None:
        prefix.extend(("perf", "stat", "-x;", "-o", str(counter_path),
                       "-e", PERF_EVENTS, "--"))
    if not aslr:
        prefix.extend(("setarch", "-R"))
    prefix.extend(("taskset", "-c", str(cpu), "choom", "-n", "1000", "--"))
    return prefix


def parse_counters(path: Path) -> dict:
    counters = {}
    enabled = {}
    for line in path.read_text().splitlines():
        fields = line.split(";")
        if len(fields) < 5 or not fields[2]:
            continue
        event = fields[2].split(":", 1)[0]
        if event not in {name.split(":", 1)[0] for name in PERF_EVENTS.split(",")}:
            continue
        if not fields[0] or fields[0].startswith("<"):
            raise RuntimeError(f"counter {event} was not counted: {line}")
        counters[event] = int(float(fields[0].replace(",", "")))
        enabled[event] = float(fields[4].rstrip("%")) if fields[4] else 100.0
        if enabled[event] < 100.0:
            raise RuntimeError(f"counter {event} was multiplexed ({enabled[event]}%): {line}")
    required = {name.split(":", 1)[0] for name in PERF_EVENTS.split(",")}
    if missing := required - counters.keys():
        raise RuntimeError(f"perf counters missing {sorted(missing)} in {path}")
    return {"counters": counters, "enabled_percent": enabled}


def wait_ready(viewer: TimedViewer, predicate, description: str,
               timeout: float) -> tuple[int, dict | None]:
    viewer.wait_for(predicate, description, timeout)
    return viewer.observed_at(predicate), process_memory_kb(viewer.process.pid, viewer.binary)


def run_route(binary: Path, manifest: dict, route: str, width: int, rows: int,
              output: Path, cpu: int, aslr: bool, use_perf: bool,
              timeout: float, faces: Path, root_first: bool = False,
              query_counts: bool = False) -> dict:
    if query_counts and not root_first:
        raise ValueError("query-only directory counts require root-first blank preview")
    root = Path(manifest["root"])
    source = Path(manifest["source"])
    counter_path = output.with_suffix(".perf.csv")
    prefix = perf_prefix(counter_path if use_perf else None, cpu, aslr)
    args_by_route = {
        "no-argument": ([], manifest["invocation_dir"]),
        "explicit-directory": ([str(root)], manifest["invocation_dir"]),
        "x-d": (None, str(root)),
        "find-project-file": (None, str(root)),
    }
    arguments, cwd = args_by_route[route]
    files = [] if arguments == [] else [source]
    runtime_root = output.parent / "runtime" / output.name
    runtime_root.mkdir(parents=True, exist_ok=True)
    viewer = TimedViewer(binary, files, width, runtime_root,
                         arguments=arguments, cwd=Path(cwd),
                         command_prefix=prefix,
                         extra_env={"PERE_FACES": str(faces.resolve())})
    started = viewer.started_ns
    milestones: dict[str, object] = {}
    source_ready_ns = None
    initial_selection = None
    try:
        if route in ("x-d", "find-project-file"):
            viewer.wait_for(
                lambda text: manifest["source_marker"] in text
                and picker_observation(text.splitlines()) is None,
                "explicit source body", timeout)
            source_ready_ns = viewer.observed_at(
                lambda text: manifest["source_marker"] in text)
            route_started = time.perf_counter_ns()
            viewer.send(b"xd" if route == "x-d" else PICKER_START_KEYS)
        else:
            route_started = started

        if route == "find-project-file":
            prompt_ns, prompt_rss = wait_ready(
                viewer, lambda text: picker_observation(text.splitlines()) is not None,
                "find-file prompt", timeout)
            listing_ns, listing_rss = wait_ready(
                viewer, lambda text: picker_initial_ready(
                    text, manifest["accepted_files"], manifest["source_marker"]),
                "complete file picker with its reused source preview", timeout)
            milestones = {
                "prompt_ms": (prompt_ns - route_started) / 1e6,
                "listing_ms": (listing_ns - route_started) / 1e6,
                "rss_prompt_kb": prompt_rss,
                "rss_listing_kb": listing_rss,
            }
            initial_selection = picker_observation(viewer.rows())
            if initial_selection is None:
                raise AssertionError("file picker prompt disappeared after its ready frame")
            fresh_started_ns = time.perf_counter_ns()
            viewer.send(b"\x1b[B")
            fresh_ns, fresh_rss = wait_ready(
                viewer, lambda text: picker_fresh_preview_ready(
                    text, manifest["accepted_files"], manifest["preview_marker"],
                    manifest["source_marker"]),
                "fresh preview for the second picker entry", timeout)
            milestones["fresh_preview_ms"] = (fresh_ns - fresh_started_ns) / 1e6
            milestones["rss_fresh_preview_kb"] = fresh_rss
            viewer.send(b"\x1b")
            viewer.wait_for(
                lambda text: manifest["source_marker"] in text
                and picker_observation(text.splitlines()) is None,
                "source restored from find-file picker", timeout)
            milestones["rss_overlay_closed_kb"] = process_memory_kb(
                viewer.process.pid, viewer.binary)
            stop_input = b"q"
        else:
            prompt_ns, prompt_rss = wait_ready(
                viewer, search_prompt, "directory Search prompt", timeout)
            populated_ns, populated_rss = wait_ready(
                viewer, tree_populated_ready, "populated directory viewport", timeout)
            populated_frame = next(frame["text"] for frame in viewer.observed_frames
                                   if frame["at_ns"] == populated_ns)
            if root_first:
                if not tree_blank_root_ready(populated_frame, manifest["source_marker"],
                                             manifest["preview_marker"]):
                    raise AssertionError("initial root viewport contains a file preview")
            milestones = {
                "prompt_ms": (prompt_ns - route_started) / 1e6,
                "populated_tree_ms": (populated_ns - route_started) / 1e6,
                "rss_prompt_kb": prompt_rss,
                "rss_populated_tree_kb": populated_rss,
            }
            if query_counts:
                if tree_initial_counts_visible(populated_frame):
                    raise AssertionError("empty-query populated viewport contains a match count")
                probe_started_ns = time.perf_counter_ns()
                viewer.send(COUNT_PROBE_QUERY.encode("ascii"))
                probe_ns, probe_rss = wait_ready(
                    viewer, lambda text: tree_query_probe_ready(
                        text, manifest["accepted_nodes"]),
                    "complete count for the exclusion-only query probe", timeout)
                milestones["query_probe_ready_ms"] = (probe_ns - probe_started_ns) / 1e6
                milestones["rss_query_probe_kb"] = probe_rss
                preview_ns, preview_rss = wait_ready(
                    viewer, lambda text: tree_query_probe_ready(
                        text, manifest["accepted_nodes"])
                        and manifest["preview_marker"] in text
                        and manifest["source_marker"] not in text,
                    "query probe's automatically selected file preview", timeout)
                milestones["query_probe_preview_ms"] = (preview_ns - probe_started_ns) / 1e6
                milestones["rss_query_probe_preview_kb"] = preview_rss
            else:
                listing_ns, listing_rss = wait_ready(
                    viewer, lambda text: tree_listing_ready(text, manifest["accepted_nodes"]),
                    "complete tree listing", timeout)
                milestones["listing_ms"] = (listing_ns - route_started) / 1e6
                milestones["rss_listing_kb"] = listing_rss
                if root_first:
                    if not tree_blank_root_ready(viewer.text(), manifest["source_marker"],
                                                 manifest["preview_marker"]):
                        raise AssertionError("discovery completion changed the blank root preview")
                    fresh_started_ns = time.perf_counter_ns()
                    viewer.send(b"\x1b[B")
                preview_ns, preview_rss = wait_ready(
                    viewer, lambda text: tree_preview_ready(
                        text, manifest["accepted_nodes"], manifest["preview_marker"])
                        and manifest["source_marker"] not in text,
                    "complete tree listing and selected-file preview", timeout)
                if root_first:
                    milestones["fresh_preview_ms"] = (preview_ns - fresh_started_ns) / 1e6
                    milestones["rss_fresh_preview_kb"] = preview_rss
                else:
                    milestones["listing_preview_ms"] = (preview_ns - route_started) / 1e6
                    milestones["rss_listing_preview_kb"] = preview_rss
            if route in ("x-d",):
                viewer.send(b"\x07")
                viewer.wait_for(
                    lambda text: manifest["source_marker"] in text and not search_prompt(text),
                    "source restored from directory search", timeout)
                milestones["rss_overlay_closed_kb"] = process_memory_kb(
                    viewer.process.pid, viewer.binary)
                stop_input = b"q"
            else:
                stop_input = b"\x07"

        try:
            counters = viewer.finish_counter(
                lambda: viewer.send(stop_input),
                lambda: parse_counters(counter_path) if use_perf else None, timeout)
        except subprocess.TimeoutExpired as error:
            raise TimeoutError(f"{route} did not exit normally after its readiness milestones") from error
        first_frame_ms = ((viewer.observed_frames[0]["at_ns"] - started) / 1e6
                          if viewer.observed_frames else None)
        source_ready_ms = ((source_ready_ns - started) / 1e6
                           if source_ready_ns is not None else None)
        milestones["first_frame_ms"] = first_frame_ms
        milestones["source_ready_ms"] = source_ready_ms
        return {
            "route": route, "width": width, "rows": rows,
            "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
            "route_elapsed_ms": (time.perf_counter_ns() - route_started) / 1e6,
            "first_frame_ms": first_frame_ms,
            "source_ready_ms": source_ready_ms,
            "milestones": milestones,
            "directory_initial_selection_policy": (
                "root-blank" if root_first else "automatic-first-file") if route != "find-project-file" else None,
            "directory_count_policy": ("query-only" if query_counts else "empty-query-count")
                if route != "find-project-file" else None,
            "directory_count_probe_query": COUNT_PROBE_QUERY
                if query_counts and route != "find-project-file" else None,
            "populated_tree_before_full_count": (
                not tree_listing_ready(populated_frame, manifest["accepted_nodes"]))
                if route != "find-project-file" and not query_counts else None,
            "populated_tree_count_visible": tree_initial_counts_visible(populated_frame)
                if route != "find-project-file" else None,
            "picker_initial_selection": (initial_selection[0]
                                          if initial_selection is not None else None),
            "picker_initial_selected_type": ("recent-source" if route == "find-project-file" else None),
            "picker_initial_preview_reused": (route == "find-project-file"),
            "picker_fresh_selection": (2 if route == "find-project-file" else None),
            "normal_exit_code": viewer.process.returncode,
            "perf": counters,
        }
    finally:
        viewer.close()
        shutil.rmtree(runtime_root, ignore_errors=True)


def summary_stats(values: list[float | int | None]) -> dict | None:
    present = [float(value) for value in values if value is not None]
    if not present:
        return None
    return {"median": statistics.median(present), "min": min(present),
            "max": max(present), "n": len(present)}


def paired_ratios(rows: list[dict], metric: str, arm: str) -> dict:
    indexed = {(row["case"], row["round"], row["arm"]): row
               for row in rows if row["round"] >= 0}
    ratios = []
    cases = sorted({row["case"] for row in rows})
    for case in cases:
        for round_index in sorted({row["round"] for row in rows if row["case"] == case and row["round"] >= 0}):
            numerator = indexed.get((case, round_index, arm))
            denominator = indexed.get((case, round_index, "control"))
            if numerator is None or denominator is None:
                continue
            a = numerator["milestones"].get(metric)
            b = denominator["milestones"].get(metric)
            if a is not None and b:
                ratios.append(a / b)
    return summary_stats(ratios) or {"n": 0}


def paired_counter_ratios(rows: list[dict], event: str, arm: str) -> dict:
    indexed = {(row["case"], row["round"], row["arm"]): row
               for row in rows if row["round"] >= 0}
    ratios = []
    for (case, round_index, current_arm), numerator in indexed.items():
        if current_arm != arm:
            continue
        denominator = indexed.get((case, round_index, "control"))
        if not denominator or not numerator["perf"] or not denominator["perf"]:
            continue
        a = numerator["perf"]["counters"].get(event)
        b = denominator["perf"]["counters"].get(event)
        if a is not None and b:
            ratios.append(a / b)
    return summary_stats(ratios) or {"n": 0}


def memory_summary(rows: list[dict], arm: str) -> dict:
    checkpoints = sorted({name for row in rows for name in row["milestones"]
                          if name.startswith("rss_")})
    return {
        checkpoint: {
            field: summary_stats([
                row["milestones"][checkpoint].get(field)
                for row in rows if row["arm"] == arm and row["round"] >= 0
                and isinstance(row["milestones"].get(checkpoint), dict)
            ])
            for field in ("VmRSS", "VmHWM")
        }
        for checkpoint in checkpoints
    }


def counter_summary(rows: list[dict], arm: str) -> dict:
    events = ("instructions", "cycles", "branches", "branch-misses",
              "page-faults", "minor-faults")
    return {
        event: summary_stats([
            row["perf"]["counters"].get(event) for row in rows
            if row["arm"] == arm and row["round"] >= 0 and row["perf"]
        ])
        for event in events
    }


def execute(args) -> Path:
    stamp = dt.datetime.now().strftime("%Y%m%d-%H%M%S")
    out = args.out or (PROFILE_CACHE / "directory-profile" / f"{stamp}-{os.getpid()}")
    out.mkdir(parents=True, exist_ok=False)
    faces = out / "faces.toml"
    faces.write_text("# C448 profile uses built-in default faces.\n")
    manifests = {count: prepare_cached(count, args.cache) for count in args.files}
    binaries = {"control": args.control, "candidate": args.candidate,
                "control-null": args.control}
    for name, binary in binaries.items():
        if not binary.is_file():
            raise FileNotFoundError(f"{name} binary does not exist: {binary}")

    if (args.control_query_counts and not args.control_root_first
            or args.candidate_query_counts and not args.candidate_root_first):
        raise ValueError("query-only counts require --control-root-first or --candidate-root-first for that arm")

    raw_path = out / "raw.jsonl"
    raw_rows: list[dict] = []
    load_start = os.getloadavg()
    total_rounds = args.rounds
    if total_rounds < len(ORDERS) or total_rounds % len(ORDERS):
        raise ValueError(f"--rounds must be a positive multiple of {len(ORDERS)}")
    PROFILE_CACHE.mkdir(parents=True, exist_ok=True)
    with (PROFILE_CACHE / "build.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        with raw_path.open("w") as raw:
            for file_count, manifest in manifests.items():
                for width in args.widths:
                    for route in args.routes:
                        case = f"files={file_count} width={width} route={route}"
                        schedule = [(-1, arm) for arm in ARMS]
                        schedule.extend((round_index, arm)
                                        for round_index in range(total_rounds)
                                        for arm in ORDERS[round_index % len(ORDERS)])
                        for round_index, arm in schedule:
                            sample_path = out / f"{file_count}-{width}-{route}-{round_index}-{arm}"
                            row = run_route(
                                binaries[arm], manifest, route, width, HEIGHT,
                                sample_path, args.cpu, args.aslr, not args.no_perf,
                                args.timeout, faces, root_first=(args.candidate_root_first
                                    if arm == "candidate" else args.control_root_first),
                                query_counts=(args.candidate_query_counts
                                    if arm == "candidate" else args.control_query_counts))
                            row.update({"case": case, "files": file_count, "arm": arm,
                                        "round": round_index, "loadavg": os.getloadavg()[0]})
                            raw_rows.append(row)
                            raw.write(json.dumps(row, sort_keys=True) + "\n")
                            raw.flush()

    milestones = ("first_frame_ms", "source_ready_ms", "prompt_ms", "listing_ms",
                  "populated_tree_ms", "listing_preview_ms", "fresh_preview_ms",
                  "query_probe_ready_ms", "query_probe_preview_ms")
    summary = {
        "schema": 3,
        "directory_query_only_counts": {"control": args.control_query_counts,
                                        "candidate": args.candidate_query_counts},
        "query_probe_scope": "input send to all-node exclusion-query result and its automatic preview; includes any remaining discovery and query work, not passive discovery latency",
        "directory_root_first": {"control": args.control_root_first,
                                 "candidate": args.candidate_root_first},
        "control": str(args.control.resolve()),
        "candidate": str(args.candidate.resolve()),
        "files": {str(count): manifest for count, manifest in manifests.items()},
        "widths": list(args.widths), "routes": list(args.routes),
        "rounds_per_case": total_rounds, "arm_orders": [list(order) for order in ORDERS],
        "counter_scope": "process tree launched beneath perf through normal exit; includes setarch/taskset/choom startup, viewer, child tasks, source loading, route work and shutdown",
        "perf_enabled": not args.no_perf,
        "cpu": args.cpu,
        "aslr_enabled": args.aslr,
        "cache_policy": "warm filesystem cache; no cache flush; fixture setup and verification outside measured intervals",
        "loadavg_start": load_start, "loadavg_end": os.getloadavg(),
        "summary": {},
    }
    for case in sorted({row["case"] for row in raw_rows}):
        case_rows = [row for row in raw_rows if row["case"] == case]
        summary["summary"][case] = {
            "arms": {
                arm: {metric: summary_stats([
                    row["milestones"].get(metric) for row in case_rows
                    if row["arm"] == arm and row["round"] >= 0])
                      for metric in milestones if any(metric in row["milestones"] for row in case_rows)}
                for arm in ARMS
            },
            "candidate_over_control": {
                metric: paired_ratios(case_rows, metric, "candidate")
                for metric in milestones if any(metric in row["milestones"] for row in case_rows)
            },
            "control_null_over_control": {
                metric: paired_ratios(case_rows, metric, "control-null")
                for metric in milestones if any(metric in row["milestones"] for row in case_rows)
            },
            "memory_kb": {arm: memory_summary(case_rows, arm) for arm in ARMS},
            "perf": {
                "arms": {
                    arm: counter_summary(case_rows, arm)
                    for arm in ARMS
                },
                "candidate_over_control": {
                    event: paired_counter_ratios(case_rows, event, "candidate")
                    for event in ("instructions", "cycles", "branches", "branch-misses",
                                  "page-faults", "minor-faults")
                },
                "control_null_over_control": {
                    event: paired_counter_ratios(case_rows, event, "control-null")
                    for event in ("instructions", "cycles", "branches", "branch-misses",
                                  "page-faults", "minor-faults")
                },
                "enabled_min_percent": min((percent
                    for row in case_rows if row["perf"]
                    for percent in row["perf"]["enabled_percent"].values()), default=None),
            },
        }
    (out / "receipt.json").write_text(json.dumps(summary, indent=2) + "\n")
    text = [f"receipt: {out / 'receipt.json'}",
            f"counter scope: {summary['counter_scope']}",
            f"perf={not args.no_perf} rounds={total_rounds} loadavg={load_start} -> {summary['loadavg_end']}"]
    for case, result in summary["summary"].items():
        text.append(f"{case}: candidate/control ratios {json.dumps(result['candidate_over_control'], sort_keys=True)}")
    (out / "summary.txt").write_text("\n".join(text) + "\n")
    print("\n".join(text))
    return out


class ReadinessTests(unittest.TestCase):
    def test_find_file_route_invokes_the_project_picker_command(self):
        from unittest.mock import Mock, patch
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            viewer = Mock(started_ns=0)
            viewer.wait_for.side_effect = [None, RuntimeError("prompt probe")]
            manifest = {"root": str(root), "source": str(root / "source.org"),
                        "invocation_dir": str(root), "source_marker": "source"}
            with patch(__name__ + ".TimedViewer", return_value=viewer):
                with self.assertRaisesRegex(RuntimeError, "prompt probe"):
                    run_route(root / "pere", manifest, "find-project-file", 100, HEIGHT,
                              root / "sample", 18, True, False, 1, root / "faces")
            viewer.send.assert_called_once_with(PICKER_START_KEYS)
            viewer.close.assert_called_once()

    def test_successful_counter_finalization_returns_normal_exit(self):
        from unittest.mock import Mock, patch
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            binary = root / "pere"
            binary.write_bytes(b"viewer")
            viewer = Mock(started_ns=0, observed_frames=[])
            viewer.process.returncode = 0
            viewer.observed_at.return_value = 1
            viewer.rows.return_value = []
            viewer.finish_counter.side_effect = lambda stop, collect, timeout: (stop(), collect())[1]
            manifest = {"root": str(root), "source": str(root / "source.org"),
                        "invocation_dir": str(root), "source_marker": "source",
                        "accepted_files": 1, "preview_marker": "preview"}
            with patch(__name__ + ".TimedViewer", return_value=viewer), \
                 patch(__name__ + ".wait_ready", return_value=(2, None)), \
                 patch(__name__ + ".picker_observation", return_value=(1, 1, set(), "")), \
                 patch(__name__ + ".process_memory_kb", return_value=None):
                result = run_route(binary, manifest, "find-project-file", 100, HEIGHT,
                                   root / "sample", 18, True, False, 1, root / "faces")
            self.assertEqual(result["normal_exit_code"], 0)
            viewer.finish_counter.assert_called_once()
            viewer.close.assert_called_once()

    def test_milestones_use_first_matching_completed_frame(self):
        observer = SimpleNamespace(observed_frames=[
            {"at_ns": 10, "text": "Search:"},
            {"at_ns": 20, "text": "Search: populated"},
        ])
        self.assertEqual(TimedViewer.observed_at(observer, search_prompt), 10)

    def test_tree_readiness_requires_full_count_and_preview(self):
        full = f"Search: 1447 matches\n1000 unlisted\n{preview_marker(0)}"
        self.assertTrue(tree_listing_ready(full, 1_447))
        self.assertTrue(tree_preview_ready(full, 1_447, preview_marker(0)))
        self.assertFalse(tree_listing_ready("Search: 1000 matches\n1000 unlisted", 1_447))
        self.assertFalse(tree_listing_ready("Search: 11447 matches\n1000 unlisted", 1_447))
        self.assertFalse(tree_listing_ready(full + " limited scan", 1_447))
        self.assertFalse(tree_preview_ready("Search: 1,447 matches\n1000 unlisted",
                                            1_447, preview_marker(0)))

    def test_populated_viewport_is_independent_of_complete_discovery(self):
        seed = "f/\nSearch:"
        populated = "f/\n├ 000-preview.org\n└ ? unlisted\nSearch:"
        self.assertFalse(tree_populated_ready(seed))
        self.assertTrue(tree_populated_ready(populated))
        self.assertFalse(tree_listing_ready(populated, 1_447))
        self.assertTrue(tree_blank_root_ready(populated, SOURCE_MARKER, preview_marker(0)))
        self.assertFalse(tree_blank_root_ready(populated + " " + SOURCE_MARKER, SOURCE_MARKER, preview_marker(0)))
        self.assertFalse(tree_blank_root_ready(populated + " " + preview_marker(0), SOURCE_MARKER, preview_marker(0)))
        complete = populated + "\n1447 matches\n1000 unlisted"
        self.assertTrue(tree_populated_ready(complete))
        self.assertTrue(tree_listing_ready(complete, 1_447))

    def test_query_probe_requires_its_prompt_and_full_count(self):
        complete = "Search: 1447 matches\n1000 unlisted\n├ 000-preview.org"
        self.assertFalse(tree_query_probe_ready(complete, 1_447))
        queried = complete.replace("Search:", f"Search: {COUNT_PROBE_QUERY}")
        self.assertTrue(tree_query_probe_ready(queried, 1_447))
        self.assertFalse(tree_query_probe_ready(queried, 1_448))
        self.assertFalse(tree_query_probe_ready(queried + " limited scan", 1_447))
        self.assertTrue(tree_initial_counts_visible(complete))
        self.assertFalse(tree_initial_counts_visible("Search: \n├ 000-preview.org"))

    def test_picker_readiness_distinguishes_reused_source_from_fresh_preview(self):
        initial = f"header\n{SOURCE_MARKER}\n1/1000 Find file:"
        fresh = f"header\n{preview_marker(0)}\n2/1000 Find file:"
        stale_and_fresh = SOURCE_MARKER + "\n" + fresh
        self.assertTrue(picker_initial_ready(initial, 1_000, SOURCE_MARKER))
        self.assertFalse(picker_initial_ready(initial, 1_001, SOURCE_MARKER))
        self.assertFalse(picker_initial_ready(fresh, 1_000, SOURCE_MARKER))
        self.assertTrue(picker_fresh_preview_ready(
            fresh, 1_000, preview_marker(0), SOURCE_MARKER))
        self.assertFalse(picker_fresh_preview_ready(
            stale_and_fresh, 1_000, preview_marker(0), SOURCE_MARKER))

    def test_counters_record_enabled_fraction_and_reject_multiplexing(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "perf.csv"
            names = ["instructions", "cycles", "branches", "branch-misses",
                     "page-faults", "minor-faults"]
            path.write_text("".join(f"100;;{name};1.0;100.00%\n" for name in names))
            parsed = parse_counters(path)
            self.assertEqual(parsed["counters"]["instructions"], 100)
            self.assertEqual(parsed["enabled_percent"]["cycles"], 100)
            path.write_text(path.read_text().replace("100.00%", "99.00%", 1))
            with self.assertRaisesRegex(RuntimeError, "multiplexed"):
                parse_counters(path)

    def test_summaries_exclude_warmups_and_keep_memory_checkpoints_separate(self):
        rows = [
            {"arm": "control", "round": -1,
             "milestones": {"rss_prompt_kb": {"VmRSS": 100, "VmHWM": 110}},
             "perf": {"counters": {"instructions": 1}}},
            {"arm": "control", "round": 0,
             "milestones": {"rss_prompt_kb": {"VmRSS": 200, "VmHWM": 220},
                            "rss_listing_kb": {"VmRSS": 300, "VmHWM": 330}},
             "perf": {"counters": {"instructions": 2}}},
        ]
        memory = memory_summary(rows, "control")
        self.assertEqual(memory["rss_prompt_kb"]["VmRSS"]["median"], 200)
        self.assertEqual(memory["rss_prompt_kb"]["VmHWM"]["median"], 220)
        self.assertEqual(memory["rss_listing_kb"]["VmRSS"]["median"], 300)
        self.assertEqual(counter_summary(rows, "control")["instructions"]["median"], 2)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("control", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--control-root-first", action="store_true",
                        help="control initially selects root with blank preview")
    parser.add_argument("--candidate-root-first", action="store_true",
                        help="candidate initially selects root with blank preview")
    parser.add_argument("--control-query-counts", action="store_true",
                        help="control hides empty-query counts; use an explicit query probe (requires root-first)")
    parser.add_argument("--candidate-query-counts", action="store_true",
                        help="candidate hides empty-query counts; use an explicit query probe (requires root-first)")
    parser.add_argument("--files", type=int, nargs="+", choices=FILE_COUNTS, default=FILE_COUNTS)
    parser.add_argument("--widths", type=int, nargs="+", choices=WIDTHS, default=WIDTHS)
    parser.add_argument("--routes", nargs="+", choices=ROUTES, default=ROUTES,
                        help="limit a diagnostic rerun to selected startup or picker routes")
    parser.add_argument("--rounds", type=int, default=6,
                        help="measured rounds per case; must be a positive multiple of six")
    parser.add_argument("--cpu", type=int, default=18)
    parser.add_argument("--aslr", action="store_true", help="leave address randomization enabled")
    parser.add_argument("--no-perf", action="store_true", help="functional smoke without counters")
    parser.add_argument("--timeout", type=float, default=45.0)
    parser.add_argument("--cache", type=Path, default=CACHE)
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    execute(args)
    return 0


if __name__ == "__main__":
    if "--test" in sys.argv:
        sys.argv.remove("--test")
        unittest.main(argv=sys.argv)
    else:
        raise SystemExit(main())
