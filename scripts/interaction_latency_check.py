#!/usr/bin/env python3
"""Measure application traces and independent completed-frame PTY observations.

Each group/width owns a fresh process. Dumps every --dump-every operations
(default 10) retain current evidence; each chunk is checked before continuing,
and cumulative reports are joined by EventId.
The opt-in source-fold group requires an outline fixture whose first function
contains FOLD_BODY_00000. It invokes hide/show through M-x; trace timing selects
only those command roots, while external observation includes prompt entry.
Samples includes the first operation. Query and motion pairs measure both
directions independently; --samples is the count per direction in those groups.
Directory-query runs aa/a/ab/a once per sample; selection alternates two warm
files, while traverse visits distinct previews. XD usable_listing is progressive
feedback, not completed discovery. The application completed-visible boundary
and query's final-count listing/preview observations are reported separately.
No build is started. Requires the same optional pyte dependency as core_event_check.
"""
from __future__ import annotations

import argparse
from collections import Counter, defaultdict, deque
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
from stat import S_IFMT
import re
import time

from core_event_check import Viewer
from interaction_stats_check import wait_dump

GROUPS = ("source-motion", "source-edge", "xd-open", "directory-query", "directory-selection", "directory-traverse")
DOWN, UP, BACK = b"\x1b[B", b"\x1b[A", b"\x7f"
# Independent of sample count so exploratory and final runs use the same corpus.
FILES_PER_PREFIX = 1200
HARNESS_SHA256 = hashlib.sha256(Path(__file__).read_bytes()).hexdigest()


class TimingViewer(Viewer):
    """Timestamp raw frame receipt; pyte subsequently verifies its semantics."""
    def __init__(self, *args, **kwargs):
        self.received_bytes = 0
        self.receipts = deque()
        self.raw_tail = deque(maxlen=256)
        self.last_frame_receipt_ns = 0
        super().__init__(*args, **kwargs)

    def _terminal_data(self, data: bytes) -> None:
        received_at = time.perf_counter_ns()
        self.received_bytes += len(data)
        self.receipts.append((self.received_bytes, received_at))
        self.raw_tail.append(data)

    def _read_frame(self, deadline: float) -> bool:
        read = super()._read_frame(deadline)
        if read:
            consumed = self.received_bytes - len(self.pending)
            while self.receipts and self.receipts[0][0] < consumed:
                self.receipts.popleft()
            self.last_frame_receipt_ns = self.receipts[0][1]
        return read


def percentiles(values: list[float]) -> dict:
    if not values:
        return {"n": 0}
    ordered = sorted(values)
    return {"n": len(ordered), **{
        key: ordered[max(0, math.ceil(len(ordered) * fraction) - 1)]
        for key, fraction in [("p50", .5), ("p95", .95), ("p99", .99), ("max", 1)]}}


def fixture(root: Path) -> Path:
    root.mkdir(parents=True, exist_ok=True)
    for prefix, marker in [("aa", "A"), ("ab", "B")]:
        for index in range(FILES_PER_PREFIX):
            (root / f"{prefix}_{index:04}.org").write_text(
                f"* Fixture {marker}{index:04}\nBODY_{marker}{index:04}\n", encoding="utf-8")
    source = root / "zz_source.py"
    source.write_text("".join(f'v_{index:06} = "STEP_{index:06}"\n'
                              for index in range(2400))
                      + 'long_identifier_' + 'x' * 300 + ' = 1\n', encoding="utf-8")
    return source


def drain_until(view: Viewer, deadline: float) -> None:
    while time.monotonic() < deadline:
        if not view._read_frame(deadline):
            break


def body(view: Viewer) -> tuple:
    return (view.screen.cursor.x, view.screen.cursor.y, tuple(view.rows()[1:-2]))


def query_visible(text: str, query: str) -> bool:
    return re.search(r"Search:\s*" + re.escape(query) + r"(?:\s|$)", text) is not None


def listing(text: str, query: str, count: int) -> bool:
    return (query_visible(text, query) and re.search(rf"\b{count} matches\b", text) is not None
            and "Limited scan" not in text and "limited scan" not in text)


def selected(view: Viewer, name: str) -> bool:
    return any(line.lstrip().startswith("›") and name in line for line in view.rows())


def selection_case(root: Path, specification: dict) -> dict:
    """Validate an explicit pair without discovering or modifying the root."""
    if (not isinstance(specification, dict) or set(specification) - {"targets", "filter", "reroot"}
            or not isinstance(specification.get("targets"), list)):
        raise ValueError("selection case requires targets and an optional filter")
    targets = specification["targets"]
    query = specification.get("filter", "")
    if not isinstance(query, str) or any(ord(char) < 32 or ord(char) > 126 for char in query):
        raise ValueError("selection filter must contain printable ASCII")
    if len(targets) != 2 or any(not isinstance(target, dict) or set(target) != {"path", "preview"}
                                for target in targets):
        raise ValueError("selection case requires exactly two path/preview targets")
    paths, markers = [], []
    for target in targets:
        name, marker = target["path"], target["preview"]
        if (not isinstance(name, str) or not name or not isinstance(marker, str)
                or not marker.strip() or any(ord(char) < 32 for char in marker)):
            raise ValueError("target path and preview must be nonempty strings")
        relative = Path(name)
        path = (root / relative).resolve()
        if (relative.is_absolute() or not path.is_relative_to(root.resolve()) or not path.is_file()
                or path != (root / relative).absolute()):
            raise ValueError(f"target must be an existing file under the root: {name}")
        paths.append(path)
        markers.append(marker)
    if paths[0] == paths[1] or any(a in b for a, b in ((paths[0].name, paths[1].name),
                                                        (paths[1].name, paths[0].name))):
        raise ValueError("selection targets must have distinct paths and names")
    if any(a in b for a, b in ((markers[0], markers[1]), (markers[1], markers[0]))):
        raise ValueError("preview markers must be distinct and nonoverlapping")
    if any(marker in name for marker in markers for name in [query, *(path.name for path in paths)]):
        raise ValueError("preview markers must not occur in target names or the filter")
    contents = [path.read_text(encoding="utf-8") for path in paths]
    if any(markers[i] not in contents[i] or markers[1-i] in contents[i] for i in range(2)):
        raise ValueError("each preview marker must occur only in its own target")
    result = {"filter": query, "targets": [{"path": str(path.relative_to(root.resolve())), "preview": marker}
                                           for path, marker in zip(paths, markers)]}
    reroot = specification.get("reroot")
    if reroot is not None:
        if (not isinstance(reroot, dict) or set(reroot) != {"parent", "filter", "preview"}
                or not all(isinstance(reroot[field], str) and reroot[field].strip()
                           for field in ("parent", "filter", "preview"))
                or any(ord(char) < 32 or ord(char) > 126 for char in reroot["filter"])
                or any(ord(char) < 32 for char in reroot["preview"])):
            raise ValueError("reroot requires parent, printable ASCII filter and preview")
        parent = Path(reroot["parent"])
        if not parent.is_absolute() or parent != root.resolve().parent or parent.resolve() != parent:
            raise ValueError("reroot parent must be the declared root's real parent")
        if (reroot["filter"] != f"^{re.escape(root.name)}/$" or reroot["preview"] in root.name
                or not any(reroot["preview"] in path.name for path in root.iterdir()
                           if not path.name.startswith("."))):
            raise ValueError("reroot filter must anchor the child directory and preview must name its listing")
        result["reroot"] = {"parent": str(parent), "filter": reroot["filter"],
                            "target": {"path": root.name, "preview": reroot["preview"]}}
    return result


def validate_groups(groups: list[str], owned: bool, case: dict | None) -> None:
    if not owned and any(group in groups for group in ("directory-query", "directory-traverse")):
        raise ValueError("directory-query/traverse require the deterministic default corpus")
    if not owned and "directory-selection" in groups and case is None:
        raise ValueError("custom-root directory-selection requires --selection-case")
    if "directory-reroot" in groups and (owned or case is None or "reroot" not in case):
        raise ValueError("directory-reroot requires a custom-root case with reroot targets")
    if case is not None and (owned or not {"directory-selection", "directory-reroot"}.intersection(groups)):
        raise ValueError("--selection-case requires custom-root directory-selection or directory-reroot")


def manifest(corpus: Path, source: Path, owned: bool, case: dict | None = None) -> dict:
    paths = sorted(corpus.iterdir()) if owned else [source]
    if case:
        paths = sorted(set(paths + [corpus / target["path"] for target in case["targets"]]))
    entries = [{"path": str(path.relative_to(corpus)),
                "sha256": hashlib.sha256(path.read_bytes()).hexdigest()}
               for path in paths if path.is_file()]
    result = {"scope": "complete deterministic corpus" if owned else "source only; project listing is external",
              "files": entries, "sha256": hashlib.sha256(json.dumps(entries, sort_keys=True).encode()).hexdigest()}
    if case:
        def inventory_of(root):
            def fail_walk(error):
                raise error
            for directory, dirs, files in os.walk(root, followlinks=False, onerror=fail_walk):
                dirs.sort()
                for name in sorted(dirs + files):
                    path = Path(directory) / name
                    stat = path.lstat()
                    yield (str(path.relative_to(root)), stat.st_mode, stat.st_size, stat.st_mtime_ns)
        inventory = list(inventory_of(corpus))
        for target in case["targets"]:
            matches = [entry for entry in inventory if Path(entry[0]).name == Path(target["path"]).name
                       and not any(part.startswith(".") for part in Path(entry[0]).parts)]
            if len(matches) != 1:
                raise ValueError(f"target name is ambiguous in visible root: {target['path']}")
        result.update(scope="external root inventory and selected file hashes", root=str(corpus), case=case,
                      inventory_sha256=hashlib.sha256(json.dumps(inventory).encode()).hexdigest())
        if "reroot" in case:
            parent_hash = hashlib.sha256()
            for path in sorted(Path(case["reroot"]["parent"]).iterdir()):
                stat = path.lstat()
                entry = (path.name, S_IFMT(stat.st_mode), stat.st_size, stat.st_mtime_ns)
                parent_hash.update(json.dumps(entry).encode())
                parent_hash.update(b"\n")
            result["parent_inventory_sha256"] = parent_hash.hexdigest()
    return result


def fixture_target(index: int, prefix: str = "aa") -> dict:
    return {"path": f"{prefix}_{index:04}.org", "preview": f"BODY_{prefix[-1].upper()}{index:04}"}


def root_selected(view: Viewer, root: Path) -> bool:
    path = str(root.resolve())
    names = {path.rstrip("/") + "/"}
    home = str(Path.home())
    if path == home or path.startswith(home + "/"):
        names.add("~" + path[len(home):].rstrip("/") + "/")
    return any(line.strip().startswith("›") and line.strip()[1:].strip() in names
               for line in view.rows())


def open_conditions(target: dict | None, view: Viewer | None = None, root: Path | None = None,
                    query: str | None = None) -> dict:
    ready = lambda text: "Search:" in text if query is None else query_visible(text, query)
    conditions = {"first_response": ready}
    if target:
        conditions["usable_listing"] = lambda text: ready(text) and Path(target["path"]).name in text
    elif view is not None and root is not None:
        conditions["usable_listing"] = lambda text: ready(text) and root_selected(view, root)
    return conditions


def target_conditions(view: Viewer, target: dict, previous: dict | None = None) -> dict:
    name, marker = Path(target["path"]).name, target["preview"]
    return {"selection": lambda _text: selected(view, name),
            "preview": lambda text: marker in text and (previous is None or
                (selected(view, name) and previous["preview"] not in text))}


def observe(view: Viewer, data: bytes, conditions: dict, pace_ms: float) -> dict:
    sent = time.perf_counter_ns()
    initial_frames = view.frames
    view.send(data)
    observed = {}
    deadline = time.monotonic() + 10
    while len(observed) < len(conditions) and time.monotonic() < deadline:
        if not view._read_frame(deadline):
            break
        verified = time.perf_counter_ns()
        at = view.last_frame_receipt_ns
        if at < sent:
            continue
        text = view.text()
        for name, predicate in conditions.items():
            if name not in observed and predicate(text):
                observed[name] = (at - sent) / 1e6
    result = {"sent_ns": sent, "pty_ms": observed, "frames": view.frames - initial_frames,
              "last_semantic_decode_overhead_ms": (verified - at) / 1e6 if observed else None}
    missing = sorted(set(conditions) - set(observed))
    if missing:
        result["missing_observations"] = missing
    # Fixed minimum inter-input spacing; no latency sample is discarded here.
    drain_until(view, sent / 1e9 + pace_ms / 1000)
    return result


def union(intervals: list[tuple[int, int]]) -> int:
    total = 0
    end = None
    for left, right in sorted(intervals):
        if right < left:
            continue
        total += max(0, right - max(left, end if end is not None else left))
        end = max(right, end if end is not None else right)
    return total


def command_name(record: dict) -> str:
    local = ((record["mode"] + "-") if record["mode"] else "") + record["name"]
    return "/".join([*record["namespace"], local])


def analyze(reports: list[dict], watermark: int, accepted: set[str]) -> dict:
    records, samples = {}, {}
    for report in reports:
        for record in report["trace"]["records"]:
            records[json.dumps(record, sort_keys=True)] = record
        for sample in report["recent_samples"]:
            if sample["event_id"] is not None:
                samples[sample["event_id"]] = sample
    by_event = defaultdict(list)
    for record in records.values():
        by_event[record["event_id"]].append(record)
    commands = {}
    for event, event_records in by_event.items():
        for record in event_records:
            if record["type"] == "command":
                commands[event] = command_name(record)
    groups = defaultdict(list)
    evidence = []
    for event in sorted(commands):
        command = commands[event]
        if event <= watermark or command not in accepted:
            continue
        sample = samples.get(event)
        if sample is None:
            groups[command].append({"event_id": event, "outcome": "missing_completion"})
            continue
        groups[command].append(sample)
        event_records = by_event[event]
        root_end = next((record for record in event_records if record["type"] == "event_ended"), None)
        phases = defaultdict(list)
        tasks = []
        task_names = {int(record["span_id"], 16): record["value"] for record in event_records
                      if record["type"] == "attribute" and record["key"] == "pere.task.name"}
        for record in event_records:
            if record["type"] == "span":
                left, right = record["start_ns"], record["end_ns"]
                if root_end:
                    left, right = max(left, root_end["start_ns"]), min(right, root_end["end_ns"])
                if right >= left:
                    phases[record["phase"]].append((left, right))
                if record["phase"] == "WorkerTask":
                    tasks.append({"name": task_names.get(record["span_id"], "unlabeled"),
                                  "retained_total_ms": (record["end_ns"] - record["start_ns"]) / 1e6,
                                  "within_interaction_ms": max(0, right - left) / 1e6})
        presentations = {(record["frame"], record["serial"]): record
                         for record in event_records if record["type"] == "presentation"}
        starts = [record["at_ns"] for record in event_records if record["type"] == "event_started"]
        publications = [record for record in event_records if record["type"] == "result_publication"
                        and record["stage"] == "preview"
                        and (record["frame"], record["serial"]) in presentations
                        and presentations[(record["frame"], record["serial"])]["at_ns"] == record["at_ns"]]
        initial = [record for record in event_records if record["type"] == "result_publication"
                   and record["stage"] == "initial_content"]
        matching_initial = [record for record in initial
                            if (record["frame"], record["serial"]) in presentations
                            and presentations[(record["frame"], record["serial"])]["at_ns"] == record["at_ns"]]
        preparation = [record["value"] for record in event_records if record["type"] == "attribute"
                       and record["key"] == "pere.entry.preparation"]
        evidence.append({"event_id": event, "command": command,
                         "initial_publications": len(initial), "matching_initial_publications": len(matching_initial),
                         "entry_preparation": preparation,
                         "preview_publication_ms": ((publications[0]["at_ns"] - starts[0]) / 1e6
                                                    if len(publications) == 1 and len(starts) == 1 else None),
                         "outcome": sample["outcome"], "elapsed_ms": sample["outcome_elapsed_us"] / 1000,
                         "first_response_ms": None if sample["first_response_us"] is None else sample["first_response_us"] / 1000,
                         "phases_ms": {name: union(intervals) / 1e6 for name, intervals in phases.items()},
                         "worker_tasks": tasks,
                         "presentations": len(presentations),
                         "changed_presentations": sum(record["changed"] for record in presentations.values()),
                         "has_root_end": root_end is not None})
    summary = {}
    for command, values in groups.items():
        command_evidence = [event for event in evidence if event["command"] == command]
        completed = [value["completed_result_us"] / 1000 for value in values
                     if value.get("outcome") == "presented"]
        feedback = [value["first_response_us"] / 1000 for value in values
                    if value.get("first_response_us") is not None]
        summary[command] = {"outcomes": dict(Counter(value["outcome"] for value in values)),
                            "completed_visible_ms": percentiles(completed),
                            "actionable_feedback_ms": percentiles(feedback),
                            "phase_union_ms": {phase: {**percentiles([
                                event["phases_ms"][phase] for event in command_evidence
                                if phase in event["phases_ms"]]),
                                "without_retained_phase": sum(phase not in event["phases_ms"]
                                                              for event in command_evidence)}
                                for phase in sorted({phase for event in command_evidence
                                                     for phase in event["phases_ms"]})},
                            "first_operation": values[0] if values else None}
    return {"commands": summary, "events": evidence,
            "slowest": sorted(evidence, key=lambda value: value["elapsed_ms"], reverse=True)[:10],
            "transport_dropped_max": max(report["trace"]["transport_records_dropped"] for report in reports),
            "retained_records_evicted_max": max(report["trace"]["old_records_evicted"] for report in reports)}


def prepare_selection(view: Viewer, case: dict, pace_ms: float) -> None:
    first = case["targets"][0]
    name, marker = Path(first["path"]).name, first["preview"]
    if case["filter"]:
        filtered = observe(view, case["filter"].encode("ascii"),
                           open_conditions(first, query=case["filter"]), pace_ms)
        if filtered.get("missing_observations"):
            raise AssertionError(f"directory filter failed: {filtered}")
    if case["filter"] or selected(view, name):
        view.wait_for(lambda text: selected(view, name) and marker in text,
                      "first declared selection and preview", timeout=10)
    else:
        setup = observe(view, DOWN, target_conditions(view, first), pace_ms)
        if setup.get("missing_observations"):
            raise AssertionError(f"directory target setup failed: {setup}")


def verify_directory_root(args, source: Path, corpus: Path) -> None:
    """Prove the viewer's initial root on screen before collecting timings."""
    root = args.outputdir / "root-preflight"
    root.mkdir(parents=True, exist_ok=True)
    with TimingViewer(args.binary, [source], 100, root, arguments=["--fps", "auto", str(source)],
                      cwd=corpus, extra_env={"XDG_STATE_HOME": str(root / "state")}) as view:
        view.wait_for(lambda text: view.frames > 0 and source.name in text
                      and any(row.strip() for row in view.rows()[1:-2])
                      and "Loading source" not in text, "source ready", timeout=20)
        view.send(b"xd")
        view.wait_for(lambda text: "Search:" in text and any(
            row.strip().startswith("›") for row in view.rows()), "directory root", timeout=20)
        if not root_selected(view, corpus):
            raise ValueError(f"x d opened a different or truncated root; expected {corpus}:\n{view.text()}")
        case = args.selection_case_data
        if case and "reroot" in case:
            parent = Path(case["reroot"]["parent"])
            view.send(b"\x0c")
            view.wait_for(lambda text: "Search:" in text and not root_selected(view, corpus)
                          and any(row.strip().startswith("›") for row in view.rows()),
                          "directory parent", timeout=20)
            if not root_selected(view, parent):
                raise ValueError(f"C-l opened a different or truncated parent; expected {parent}:\n{view.text()}")


def run(args, group: str, width: int, source: Path, corpus: Path, owned_fixture: bool,
        *, capture_report=False) -> dict:
    source_hash = hashlib.sha256(source.read_bytes()).hexdigest()
    selection_spec = getattr(args, "selection_case_data", None)
    targets = selection_spec["targets"] if selection_spec else [fixture_target(0), fixture_target(1)]
    root = args.outputdir / f"{group}-{width}"
    root.mkdir(parents=True, exist_ok=True)
    state = root / "state"
    reports, files, operations = [], set(), []
    if group == "source-fold":
        accepted = {"core/outline-hide-entry", "core/outline-show-entry"}
    elif group.startswith("source-"):
        accepted = {"core/next-line", "core/previous-line"}
    else:
        accepted = {
            "xd-open": {"core/directory-mode"},
            "directory-query": {"core/directory-search-self-insert", "core/minibuffer-delete-backward-char"},
            "directory-selection": {"core/menu-next", "core/menu-previous"},
            "directory-traverse": {"core/menu-next"},
            "directory-reroot": {"core/directory-parent", "core/menu-accept"},
        }[group]
    def dump(view):
        view.execute("interaction-stats-dump")
        path, report = wait_dump(view, state, files)
        files.add(path)
        view.wait_text("Saved interaction statistics", timeout=10)
        drain_until(view, time.monotonic() + .02)
        reports.append(report)
        return report
    with TimingViewer(args.binary, [source], width, root, arguments=["--fps", "auto", str(source)],
                cwd=corpus, extra_env={"XDG_STATE_HOME": str(state)}) as view:
        view.wait_for(lambda text: view.frames > 0 and source.name in text
                      and any(row.strip() for row in view.rows()[1:-2])
                      and "Loading source" not in text,
                      "source filename and initial body publication", timeout=20)
        drain_until(view, time.monotonic() + .15)
        initial_directory = None
        if group.startswith("directory-"):
            initial_directory = observe(view, b"xd", open_conditions(targets[0] if owned_fixture else None, view if selection_spec else None, corpus), args.pace_ms)
            if initial_directory.get("missing_observations"):
                raise AssertionError(f"directory setup failed: {initial_directory}")
            if owned_fixture:
                setup = observe(view, b"a", {"listing": lambda text: listing(text, "a", FILES_PER_PREFIX * 2),
                                            "preview": lambda text: targets[0]["preview"] in text}, args.pace_ms)
                if setup.get("missing_observations"):
                    raise AssertionError(f"directory target setup failed: {setup}")
            elif selection_spec and group != "directory-reroot":
                prepare_selection(view, selection_spec, args.pace_ms)
        if group == "source-edge":
            for _ in range(45):
                previous = body(view)
                observe(view, DOWN, {"point": lambda _text, previous=previous: body(view) != previous}, 0)
        first_report = dump(view)
        watermark = max(record["event_id"] for record in first_report["trace"]["records"])
        chunk_watermark = watermark
        since_dump = 0
        def validate_chunk(report, expected):
            nonlocal chunk_watermark
            analysis = analyze([report], chunk_watermark, accepted)
            matched = sum(sum(value["outcomes"].values()) for value in analysis["commands"].values())
            validity = {"expected_command_roots": expected, "matched_command_roots": matched,
                        "missing_root_evidence": sum(not event["has_root_end"] for event in analysis["events"]),
                        "missing_completions": sum(value["outcomes"].get("missing_completion", 0)
                                                   for value in analysis["commands"].values()),
                        "transport_loss": analysis["transport_dropped_max"],
                        "missing_preview_publications": sum(event["preview_publication_ms"] is None
                            for event in analysis["events"]) if selection_spec and group == "directory-selection" else 0,
                        "invalid_initial_publications": sum(event["initial_publications"] != 1
                            or event["matching_initial_publications"] != 1 or event["outcome"] != "presented"
                            for event in analysis["events"]) if group == "directory-reroot" else 0}
            if (matched != expected or validity["missing_root_evidence"]
                    or validity["missing_completions"] or validity["transport_loss"]
                    or validity["missing_preview_publications"] or validity["invalid_initial_publications"]):
                validity["valid"] = False
                failure = {"group": group, "width": width, "validity": validity,
                           "reason": "Current chunk evidence incomplete; workload aborted immediately.",
                           "operations": operations, "chunk_watermark": chunk_watermark,
                           "dump_every": args.dump_every, "harness_sha256": HARNESS_SHA256,
                           "fixture_manifest": args.fixture_manifest,
                           **analyze(reports[1:], watermark, accepted)}
                (root / "summary.json").write_text(json.dumps(failure, indent=2))
                (root / "failure-screen.txt").write_text(view.text())
                (root / "failure-output.raw").write_bytes(b"".join(view.raw_tail))
                raise AssertionError(f"Incomplete chunk evidence: {root / 'summary.json'}: {validity}")
            chunk_watermark = max(record["event_id"] for record in report["trace"]["records"])
        for cycle in range(args.samples):
            if group == "xd-open":
                steps = [(b"xd", "open", open_conditions(targets[0] if owned_fixture else None, view if selection_spec else None, corpus))]
            elif group == "directory-query":
                steps = [(b"a", "insert-aa", {"first_response": lambda text: query_visible(text, "aa"),
                          "listing": lambda text: listing(text, "aa", FILES_PER_PREFIX),
                          "preview": lambda text: fixture_target(0)["preview"] in text}),
                         (BACK, "delete-aa", {"first_response": lambda text: query_visible(text, "a"),
                          "listing": lambda text: listing(text, "a", FILES_PER_PREFIX * 2)}),
                         (b"b", "insert-ab", {"first_response": lambda text: query_visible(text, "ab"),
                          "listing": lambda text: listing(text, "ab", FILES_PER_PREFIX),
                          "preview": lambda text: fixture_target(0, "ab")["preview"] in text}),
                         (BACK, "delete-ab", {"first_response": lambda text: query_visible(text, "a"),
                          "listing": lambda text: listing(text, "a", FILES_PER_PREFIX * 2)})]
                if cycle == 0:
                    del steps[0][2]["preview"]  # Initial query already selected this file.
            elif group == "directory-reroot":
                case = selection_spec["reroot"]
                parent = Path(case["parent"])
                steps = [(b"\x0c", "parent", open_conditions(None, view, parent)),
                         (b"\r", "child", open_conditions(None, view, corpus))]
            elif group == "directory-selection":
                steps = [(DOWN, "next", target_conditions(view, targets[1], targets[0] if selection_spec else None)),
                         (UP, "previous", target_conditions(view, targets[0], targets[1] if selection_spec else None))]
            elif group == "source-fold":
                steps = [(b"\x1bxoutline-hide-entry\r", "hide", {
                    "folded": lambda text: "M-x:" not in text and "FOLD_BODY_00000" not in text}),
                         (b"\x1bxoutline-show-entry\r", "show", {
                    "unfolded": lambda text: "M-x:" not in text and "FOLD_BODY_00000" in text})]
            elif group == "directory-traverse":
                steps = [(DOWN, "next-distinct", target_conditions(view, fixture_target(cycle + 1)))]
            else:
                steps = [(DOWN, "down", {}), (UP, "up", {})] if group == "source-motion" else [(DOWN, "edge", {})]
            for data, case, conditions in steps:
                if group == "directory-reroot" and case == "child":
                    reroot = selection_spec["reroot"]
                    prepare_selection(view, {"filter": reroot["filter"], "targets": [reroot["target"]]}, args.pace_ms)
                previous = body(view)
                if group.startswith("source-") and group != "source-fold":
                    conditions = {"point": lambda _text, previous=previous: body(view) != previous}
                result = observe(view, data, conditions, args.pace_ms)
                result.update({"cycle": cycle, "case": case})
                if group == "directory-reroot":
                    result["screen"] = view.text()
                    result["screen_sha256"] = hashlib.sha256(result["screen"].encode()).hexdigest()
                if group == "directory-query":
                    result["preview_policy"] = ("preserved selection; no preview replacement requested"
                        if case.startswith("delete") else
                        "replacement, except first aa narrows around the already selected file")
                operations.append(result)
                since_dump += 1
                if result.get("missing_observations"):
                    (root / "failure-screen.txt").write_text(view.text())
                    (root / "failure-output.raw").write_bytes(b"".join(view.raw_tail) + bytes(view.pending))
                    failure = {"group": group, "width": width, "operations": operations,
                               "harness_sha256": HARNESS_SHA256,
                               "fixture_manifest_sha256": args.fixture_manifest["sha256"],
                               "watermark": watermark, "accepted_commands": sorted(accepted),
                               "intervention": "Measurement stopped; C-g sent after the failed observation timeout, then a diagnostic dump requested."}
                    view.send(b"\x07")
                    drain_until(view, time.monotonic() + .1)
                    try:
                        failure["diagnostic_trace"] = dump(view)
                        failure["partial_analysis"] = analyze(reports[1:], watermark, accepted)
                    except (AssertionError, OSError) as error:
                        failure["diagnostic_dump_error"] = str(error)
                    (root / "failure.json").write_text(json.dumps(failure, indent=2))
                    raise AssertionError(f"{group}/{width}/{cycle}: {result}")
                if group == "xd-open":
                    observe(view, b"\x07", {"return": lambda text: source.name in text and "Search:" not in text}, args.pace_ms)
                if since_dump >= args.dump_every:
                    validate_chunk(dump(view), since_dump)
                    since_dump = 0
        if since_dump:
            validate_chunk(dump(view), since_dump)
        (root / "final-screen.txt").write_text(view.text())
    analysis = analyze(reports[1:], watermark, accepted)
    final_manifest = manifest(corpus, source, owned_fixture, selection_spec) if selection_spec else args.fixture_manifest
    observer = {}
    for case in sorted({operation["case"] for operation in operations}):
        relevant = [operation for operation in operations if operation["case"] == case]
        observer[case] = {name: percentiles([operation["pty_ms"][name] for operation in relevant
                                          if name in operation["pty_ms"]])
                          for name in sorted({name for operation in relevant for name in operation["pty_ms"]})}
    if group == "directory-reroot":
        reroot_summary = {}
        for command in sorted(accepted):
            events = [event for event in analysis["events"] if event["command"] == command]
            names = ("entry-load", "entry-cache-validate", "entry-query-facts", "entry-project", "entry-install")
            reroot_summary[command] = {
                "reused_after_fresh_scan": sum("reused-after-fresh-scan" in event["entry_preparation"] for event in events),
                "not_proved_reused": sum("reused-after-fresh-scan" not in event["entry_preparation"] for event in events),
                "worker_task_ms": {name: {**percentiles([task["retained_total_ms"] for event in events
                    for task in event["worker_tasks"] if task["name"] == name]),
                    "without_retained_task": sum(not any(task["name"] == name for task in event["worker_tasks"])
                                                   for event in events)} for name in names},
            }
        analysis["reroot_preparation"] = reroot_summary
    result = {"group": group, "width": width, "samples_per_case": args.samples,
              "source": str(source), "corpus": str(corpus), "binary": str(args.binary),
              "binary_sha256": hashlib.sha256(args.binary.read_bytes()).hexdigest(),
              "harness_sha256": HARNESS_SHA256,
              "harness_sha256_after": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
              "fixture_manifest": args.fixture_manifest, "fixture_manifest_after": final_manifest,
              "source_sha256": source_hash,
              "source_sha256_after": hashlib.sha256(source.read_bytes()).hexdigest(),
              "fps_policy": "auto", "pace_ms": args.pace_ms, "dump_every": args.dump_every,
              "initial_directory": initial_directory,
              "trace_selection": {"accepted_commands": sorted(accepted),
                  "excluded_protocol": "Predeclared: startup, M-x dump, xd prefix, C-g return, and directory setup query are not measured command roots.",
                  "initial_directory_trace": analyze([first_report], 0, {"core/directory-mode"}) if initial_directory else None},
              "external_observer_ms": observer, "operations": operations, **analysis}
    result["validity"] = {
        "measured_operations": len(operations),
        "matched_command_roots": sum(sum(value["outcomes"].values()) for value in analysis["commands"].values()),
        "missing_root_evidence": sum(not event["has_root_end"] for event in analysis["events"]),
        "transport_loss": analysis["transport_dropped_max"],
        "source_unchanged": result["source_sha256"] == result["source_sha256_after"],
        "root_unchanged": args.fixture_manifest == final_manifest,
        "harness_unchanged": result["harness_sha256"] == result["harness_sha256_after"],
    }
    result["validity"]["valid"] = (
        result["validity"]["matched_command_roots"] == len(operations)
        and result["validity"]["missing_root_evidence"] == 0
        and result["validity"]["transport_loss"] == 0
        and result["validity"]["source_unchanged"]
        and result["validity"]["root_unchanged"]
        and result["validity"]["harness_unchanged"]
        and all("missing_completion" not in value["outcomes"] for value in analysis["commands"].values()))
    (root / "summary.json").write_text(json.dumps(result, indent=2))
    print(json.dumps({key: result[key] for key in ("group", "width", "commands", "external_observer_ms")}), flush=True)
    if not result["validity"]["valid"]:
        raise AssertionError(f"Incomplete measurement evidence: {root / 'summary.json'}: {result['validity']}")
    if capture_report:
        result["reports"] = reports
        result["ui_tid"] = view.process.pid
    return result


def argument_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--group", choices=(*GROUPS, "source-fold", "directory-reroot"), action="append")
    parser.add_argument("--samples", type=int, default=200)
    parser.add_argument("--width", type=int, action="append")
    parser.add_argument("--outputdir", type=Path, default=Path.home() / ".cache/peregrine/latency" / datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ"))
    parser.add_argument("--source", type=Path)
    parser.add_argument("--root", type=Path, help="Existing source/project root; selection requires --selection-case.")
    parser.add_argument("--pace-ms", type=float, default=50)
    parser.add_argument("--dump-every", type=int, default=10,
                        help="Validate and dump each bounded chunk (default: 10 operations).")
    parser.add_argument("--selection-case", type=Path, help="JSON file declaring selection targets and optional reroot case")
    return parser


def main() -> None:
    parser = argument_parser()
    args = parser.parse_args()
    if args.samples < 1 or args.pace_ms < 0:
        parser.error("samples must be positive and pace-ms nonnegative")
    if not 1 <= args.dump_every <= 50:
        parser.error("dump-every must be between 1 and 50")
    args.binary = args.binary.resolve()
    args.outputdir = args.outputdir.resolve()
    groups = args.group or list(GROUPS)
    if "source-fold" in groups and args.source is None:
        parser.error("source-fold requires --source with a foldable symbol at its beginning")
    if "directory-traverse" in groups and args.samples >= FILES_PER_PREFIX:
        parser.error(f"directory-traverse supports at most {FILES_PER_PREFIX - 1} samples in the fixed corpus")
    if "source-edge" in groups and args.source is None and args.samples > 2300:
        parser.error("source-edge exceeds the fixed source corpus; use at most 2300 samples")
    if args.root and not args.source:
        parser.error("--root requires --source; existing project roots are never populated with fixtures")
    owned = args.root is None and args.source is None
    corpus = args.root.resolve() if args.root else (args.source.resolve().parent if args.source else args.outputdir / "corpus")
    try:
        case = selection_case(corpus, json.loads(args.selection_case.read_text())) if args.selection_case else None
        validate_groups(groups, owned, case)
        if case and (not args.root or args.outputdir.is_relative_to(corpus)):
            raise ValueError("selection case requires --root and an output directory outside it")
        if case and "directory-reroot" in groups and args.outputdir.is_relative_to(Path(case["reroot"]["parent"])):
            raise ValueError("reroot output directory must be outside the declared parent")
        if case and not args.source.resolve().is_relative_to(corpus):
            raise ValueError("selection case source must be inside the root")
    except (ValueError, OSError, UnicodeError) as error:
        parser.error(str(error))
    args.selection_case_data = case
    args.outputdir.mkdir(parents=True, exist_ok=True)
    source = args.source.resolve() if args.source else fixture(corpus)
    if "source-fold" in groups and "FOLD_BODY_00000" not in source.read_text():
        parser.error("source-fold requires FOLD_BODY_00000 in the first outlined function")
    args.fixture_manifest = manifest(corpus, source, owned, case)
    if case:
        try:
            verify_directory_root(args, source, corpus)
        except ValueError as error:
            parser.error(str(error))
    results = [run(args, group, width, source, corpus, owned)
               for group in groups for width in args.width or [100, 54]]
    (args.outputdir / "summary.json").write_text(json.dumps(results, indent=2))


if __name__ == "__main__":
    main()
