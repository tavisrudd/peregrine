#!/usr/bin/env python3
"""C918 key-to-worker census. The run command requires quiet-host GO.

Capture existing observers without changing their input or completion policy.
Keep full reports and kernel records so analysis needs no timing rerun.
"""
from __future__ import annotations

import argparse
from bisect import bisect_left, bisect_right
from collections import defaultdict
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import time
from types import SimpleNamespace

# Helpers use script-local imports when run as standalone commands.
sys.path.insert(0, str(Path(__file__).resolve().parent))
import pool_wake_profile as wake

EVENTS = ("sched:sched_waking", "sched:sched_wakeup_new", "sched:sched_switch", "sched:sched_process_fork",
          "task:task_rename", "syscalls:sys_enter_futex")
RENAME = re.compile(r"pid=(\d+) oldcomm=(.*?) newcomm=(.*?) oom_score_adj=-?\d+")


def clock_anchor():
    before = time.monotonic_ns()
    real = time.time_ns()
    after = time.monotonic_ns()
    return dict(monotonic_ns=(before + after) // 2, realtime_ns=real,
                uncertainty_ns=(after - before) // 2)


def selected_ids(result):
    if "event_ids" in result:
        return set(result["event_ids"])
    if "events" in result:
        return {event["event_id"] for event in result["events"]}
    return {event["event_id"] for operation in result["operations"]
            for event in operation["roots"]}


def merged_records(reports):
    records = {}
    for report in reports:
        if report["trace"]["transport_records_dropped"]:
            raise ValueError("lost application trace transport")
        for record in report["trace"]["records"]:
            records[json.dumps(record, sort_keys=True)] = record
    return list(records.values())


class KernelTrace:
    def __init__(self, events):
        self.forks, self.renames = [], []
        self.waking, self.switches = defaultdict(list), defaultdict(list)
        self.switch_out = defaultdict(list)
        self.futex = defaultdict(list)
        for event in events:
            name = event["name"]
            if name == "sched:sched_process_fork":
                self.forks.append(event)
            elif name == "task:task_rename":
                self.renames.append(event)
            elif name in ("sched:sched_waking", "sched:sched_wakeup_new"):
                self.waking[wake.field(event, "pid")].append(event)
            elif name == "sched:sched_switch":
                self.switches[wake.field(event, "next_pid")].append(event)
                self.switch_out[wake.field(event, "prev_pid")].append(event)
            elif name == "syscalls:sys_enter_futex":
                self.futex[event["tid"]].append(event)


def descendants(pid, kernel):
    owned = {pid}
    # Perf records are sorted: a descendant cannot fork before it exists.
    for event in kernel.forks:
        parent = "parent_pid" if re.search(r"\bparent_pid\s*[=:]", event["detail"]) else "pid"
        if wake.field(event, parent) in owned:
            owned.add(wake.field(event, "child_pid"))
    return owned


def pool_jobs(pid, kernel):
    """Each finite pool job changes pere-pool -> job -> pere-pool once.

    A LatestWorker drain may run several requests inside that one interval.
    Dedicated services never return to pere-pool and are not counted as jobs.
    """
    owned = descendants(pid, kernel)
    pending, jobs, members = {}, [], set()
    for event in kernel.renames:
        match = RENAME.fullmatch(event["detail"])
        if match is None:
            raise ValueError(f"unsupported task rename: {event}")
        tid, old, new = int(match[1]), match[2], match[3]
        if tid not in owned:
            continue
        if new == "pere-pool":
            members.add(tid)
            if tid in pending:
                job = pending.pop(tid)
                job["end_ns"] = event["ns"]
                jobs.append(job)
        elif old == "pere-pool" and tid in members:
            if tid in pending:
                raise ValueError("overlapping pool job names")
            pending[tid] = dict(tid=tid, name=new, start_ns=event["ns"], end_ns=None)
    jobs.extend(pending.values())  # incomplete jobs remain visible
    return jobs


def os_name(label):
    # Worker labels are ASCII static strings; preserve unsupported names as unknown.
    if not label.isascii():
        return None
    return ("pere-" + re.sub(r"[^a-z0-9]+", "-", label.lower()).lstrip("-"))[:15]


def epoch_offset(reports, records):
    """Recover one report epoch from its raw and exported copies of a span."""
    raw = {f"{record['span_id']:016x}": record for record in records
           if record["type"] == "span"}
    offsets = set()
    for report in reports:
        for resource in report["resourceSpans"]:
            for scope in resource["scopeSpans"]:
                for span in scope["spans"]:
                    if span["spanId"] in raw:
                        offsets.add(int(span["startTimeUnixNano"]) -
                                    raw[span["spanId"]]["start_ns"])
    if len(offsets) != 1:
        raise ValueError(f"inconsistent or missing application epoch: {offsets}")
    return offsets.pop()


def job_wake(job, kernel):
    """A wake belongs to a pool drain, not to every request it may execute."""
    switches = kernel.switches.get(job["tid"], [])
    index = bisect_right([event["ns"] for event in switches], job["start_ns"])
    if not index or switches[index - 1]["ns"] < job["previous_end_ns"]:
        return {}
    dispatch = switches[index - 1]
    wakes = [event for event in kernel.waking.get(job["tid"], [])
             if job["previous_end_ns"] <= event["ns"] <= dispatch["ns"]]
    result = dict(wake_matches=len(wakes))
    if len(wakes) != 1:
        return result
    waking = wakes[0]
    result.update(waker_tid=waking["tid"], wake_ns=waking["ns"],
                  wake_kind=waking["name"],
                  dispatch_cpu=dispatch["cpu"],
                  kernel_wake_ns=dispatch["ns"] - waking["ns"],
                  dispatch_to_name_ns=job["start_ns"] - dispatch["ns"])
    calls = [event for event in kernel.futex.get(waking["tid"], [])
             if job["previous_end_ns"] <= event["ns"] <= waking["ns"]
             and wake.field(event, "op") & 127 == 1]
    if calls and waking["name"] == "sched:sched_waking":
        result["futex_to_waking_ns"] = waking["ns"] - calls[-1]["ns"]
    return result


def source_activity(pid, roots, kernel):
    """Dedicated service wake cycles, not pool jobs or per-chunk task spans.

    A cycle can include prefetch and several requests. Root time containment
    supplies candidates only; it does not prove a foreground dependency.
    """
    if kernel is None or not roots:
        return []
    owned = descendants(pid, kernel)
    threads = set()
    for event in kernel.renames:
        match = RENAME.fullmatch(event["detail"])
        if match and int(match[1]) in owned and match[3] == "pere-highlight-so":
            threads.add(int(match[1]))
    first, last = min(root["start_ns"] for root in roots), max(root["end_ns"] for root in roots)
    cycles = []
    for tid in sorted(threads):
        dispatches = kernel.switches.get(tid, [])
        outgoing = kernel.switch_out.get(tid, [])
        for waking in kernel.waking.get(tid, []):
            if not first <= waking["ns"] <= last:
                continue
            candidates = [root["event_id"] for root in roots
                          if waking["tid"] == pid and root["start_ns"] <= waking["ns"] <= root["end_ns"]]
            cycle = dict(tid=tid, waker_tid=waking["tid"], wake_ns=waking["ns"],
                         event_candidates=candidates)
            at = bisect_left([event["ns"] for event in dispatches], waking["ns"])
            if at == len(dispatches):
                cycles.append(cycle)
                continue
            start = dispatches[at]
            cpu_ns, end = 0, None
            for dispatch in dispatches[at:]:
                out_at = bisect_left([event["ns"] for event in outgoing], dispatch["ns"])
                if out_at == len(outgoing):
                    break
                out = outgoing[out_at]
                cpu_ns += out["ns"] - dispatch["ns"]
                state = re.search(r"\bprev_state=(\S+)", out["detail"])
                if state is None:
                    state = re.search(r"\[\d+\]\s+(\S+)\s+==>", out["detail"])
                if state is None:
                    raise ValueError(f"unsupported scheduler state: {out}")
                if not state[1].startswith("R"):
                    end = out["ns"]
                    break
            cycle.update(dispatch_cpu=start["cpu"], kernel_wake_ns=start["ns"]-waking["ns"])
            if end is not None:
                cycle.update(end_ns=end, active_wall_ns=end-start["ns"], scheduled_ns=cpu_ns)
            cycles.append(cycle)
    return cycles


def analyze_case(payload, kernel):
    reports, result = payload["result"]["reports"], payload["result"]
    records = merged_records(reports)
    ids = selected_ids(result)
    labels = {int(record["span_id"], 16): record["value"] for record in records
              if record["type"] == "attribute" and record["key"] in
              ("pere.task.name", "pere.stage.name") and record["span_id"] is not None}
    # Raw attribute span IDs are hexadecimal strings; span records carry integers.
    epoch = epoch_offset(reports, records)
    anchors = payload["anchors"]
    offsets = [a["realtime_ns"] - a["monotonic_ns"] for a in anchors]
    real_minus_mono = sum(offsets) // len(offsets)
    tolerance = max(a["uncertainty_ns"] for a in anchors) + abs(offsets[-1] - offsets[0]) + 5000
    absolute = lambda at: epoch + at - real_minus_mono
    jobs = pool_jobs(result["ui_tid"], kernel) if kernel else []
    previous_end = {}
    for job in jobs:
        job["previous_end_ns"] = previous_end.get(job["tid"], 0)
        previous_end[job["tid"]] = job["end_ns"] or job["start_ns"]
        job.update(job_wake(job, kernel))
    outputs = []
    for record in records:
        if record["event_id"] not in ids or record["type"] != "span":
            continue
        label = labels.get(record["span_id"])
        syntax = label in ("syntax chunk", "approximate syntax chunk", "syntax context")
        if record["phase"] != "WorkerTask" and not syntax:
            continue
        start, end = absolute(record["start_ns"]), absolute(record["end_ns"])
        candidates = [job for job in jobs if job["name"] == os_name(label or "")
                      and job["start_ns"] - tolerance <= start
                      and (job["end_ns"] is None or end <= job["end_ns"] + tolerance)]
        item = dict(event_id=record["event_id"], span_id=record["span_id"],
                    phase=record["phase"], label=label, thread_tag=record["thread_id"],
                    run_ns=record["end_ns"] - record["start_ns"],
                    job_matches=len(candidates), start_ns=start, end_ns=end)
        if len(candidates) == 1:
            job = candidates[0]
            item.update(tid=job["tid"], pool_job_start_ns=job["start_ns"])
        outputs.append(item)
    event_summaries = []
    for event_id in sorted(ids):
        rows = [record for record in records if record["event_id"] == event_id]
        root = next((row for row in rows if row["type"] == "event_ended"), None)
        tasks = [item for item in outputs if item["event_id"] == event_id]
        if root:
            for item in tasks:
                item["within_root_ns"] = max(0, min(item["end_ns"], absolute(root["end_ns"])) -
                    max(item["start_ns"], absolute(root["start_ns"])))
        event_summaries.append(dict(event_id=event_id,
            keys=[row["key"] for row in rows if row["type"] == "input_key"],
            commands=[row for row in rows if row["type"] == "command"],
            outcome=root["outcome"] if root else "missing",
            start_ns=absolute(root["start_ns"]) if root else None,
            end_ns=absolute(root["end_ns"]) if root else None,
            elapsed_ns=root["end_ns"] - root["start_ns"] if root else None,
            worker_requests=sum(item["phase"] == "WorkerTask" for item in tasks),
            syntax_stages=sum(item["phase"] != "WorkerTask" for item in tasks),
            associated_pool_jobs=len({(item["tid"], item["pool_job_start_ns"]) for item in tasks
                                  if item["job_matches"] == 1})))
    ui_tags = {row["thread_id"] for row in records
               if row["type"] == "span" and row["phase"] == "Dispatch"}
    for job in jobs:
        job["causal_event_ids"] = sorted({item["event_id"] for item in outputs
            if item.get("tid") == job["tid"] and item.get("pool_job_start_ns") == job["start_ns"]})
        if "waker_tid" not in job:
            continue
        if job["waker_tid"] == result["ui_tid"]:
            causes = {row["event_id"] for row in records if row["type"] == "span"
                and row["thread_id"] in ui_tags and row["event_id"] in ids
                and absolute(row["start_ns"]) <= job["wake_ns"] <= absolute(row["end_ns"])}
        else:
            causes = {item["event_id"] for item in outputs
                if item.get("tid") == job["waker_tid"]
                and item["start_ns"] <= job["wake_ns"] <= item["end_ns"]}
        job["submission_event_candidates"] = sorted(causes)
        if len(causes) == 1:
            job["causal_event_ids"] = sorted(set(job["causal_event_ids"]) | causes)
    for event in event_summaries:
        event["observed_submissions"] = sum(job.get("submission_event_candidates") ==
            [event["event_id"]] for job in jobs)
    return dict(case=payload["case"], event_ids=sorted(ids), events=len(ids),
                event_summaries=event_summaries, worker_spans=outputs,
                pool_jobs=jobs, clock_join_tolerance_ns=tolerance,
                source_service_cycles=source_activity(result["ui_tid"],
                    [root for root in event_summaries if root["start_ns"] is not None], kernel),
                limits="Worker spans are requests, not pool submissions. Kernel wake is wake attempt to dispatch. "
                       "Application thread tags are not OS TIDs; only unique name/time joins are attributed.")


def collect(args):
    # Imports are deferred: offline analysis and unit tests need no terminal packages.
    import bench_motion as motion
    import interaction_latency_check as latency
    import interaction_surface_check as surface
    root = args.output
    root.mkdir(parents=True, exist_ok=False)
    environment = dict(os.environ)
    environment.pop("TMUX", None)
    environment.pop("TMUX_PANE", None)
    environment.update(PERE_UI_ACTIVE_WAIT="on", PERE_UI_WAIT_HINT="kernel")
    os.environ.update(environment)
    # No UI settings or production paths are changed. Observer configuration and
    # input/completion policies are the existing tools' own choices.
    repo = Path(__file__).resolve().parent.parent
    manifest = dict(binary=str(args.binary), sha256=wake.binary_digest(args.binary),
                    collector_pid=os.getpid(), inherited_mask=sorted(os.sched_getaffinity(0)),
                    collector_revision=subprocess.check_output(
                        ["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip(), cases=[])
    (root / "manifest.json").write_text(json.dumps(manifest, indent=2))
    def capture(name, operation):
        anchors = [clock_anchor()]
        result = operation()
        anchors.append(clock_anchor())
        payload = dict(case=name, anchors=anchors, result=result)
        path = root / (name + ".json")
        path.write_text(json.dumps(payload))
        manifest["cases"].append(path.name)
        (root / "manifest.json").write_text(json.dumps(manifest, indent=2))
    motion_args = SimpleNamespace(aslr=False, cpu=17, timeout=10, motion_socket="pere-codex-3",
        motion_unpinned=False, motion_counter="instructions", motion_instructions_only=False,
        motion_keys=16, motion_deadline=time.monotonic() + 780)
    original_mask = os.sched_getaffinity(0)
    os.sched_setaffinity(0, {2})  # driver apart from the committed CPU-17 workload
    try:
        for target, direction, size in motion.QUICK_CASES:
            name = "motion-" + motion.case_name(target, direction, size).replace("/", "_")
            capture(name, lambda target=target, direction=direction, size=size, name=name:
                motion.run_case(motion_args, args.binary, target, direction, size,
                                root / name, environment, repo, capture_report=True))
    finally:
        os.sched_setaffinity(0, original_mask)
    corpus = root / "fixture"
    source = latency.fixture(corpus)
    params = SimpleNamespace(binary=args.binary, outputdir=root / "cases", samples=8,
        pace_ms=0, dump_every=4, fixture_manifest=latency.manifest(corpus, source, True))
    for width in (100, 54):
        capture(f"preview-{width}", lambda width=width:
            latency.run(params, "directory-traverse", width, source, corpus, True, capture_report=True))
    # This committed source exceeds the full-cache threshold. Downward movement
    # crosses fresh syntax/projection demands rather than a tiny fully cached file.
    large = root / "source_view.rs"
    large.write_bytes(subprocess.check_output(["git", "show", "HEAD:src/tui/source_view.rs"], cwd=repo))
    params.samples, params.dump_every = 512, 50
    params.fixture_manifest = latency.manifest(root, large, False)
    for width in (100, 54):
        capture(f"highlight-{width}", lambda width=width:
            latency.run(params, "source-edge", width, large, root, False, capture_report=True))
    paths = surface.fixtures(root / "search-fixture", None)
    search = SimpleNamespace(binary=args.binary, outputdir=root / "cases", samples=2,
        dump_every=1, pace_ms=0, source_file=None, search_query=None)
    for suffix in ("org", "rs"):
        for width in (100, 54):
            capture(f"search-{suffix}-{width}", lambda suffix=suffix, width=width:
                surface.run(search, "isearch", suffix, width, paths[suffix], capture_report=True))


def cleanup_viewers(binary, root):
    """Retire only this run's viewers if a hard deadline bypassed their finally."""
    subprocess.run(["tmux", "-L", "pere-codex-3", "-f", "/dev/null", "kill-server"],
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    prefix = str(root.resolve()) + "/"
    for process in Path("/proc").iterdir():
        if not process.name.isdigit():
            continue
        try:
            if (process / "exe").resolve() != binary:
                continue
            arguments = (process / "cmdline").read_bytes().split(b"\0")
            if any(os.fsdecode(argument).startswith(prefix) for argument in arguments):
                os.kill(int(process.name), signal.SIGKILL)
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            pass


def run(args):
    check = subprocess.run(["tmux", "-L", "pere-codex-3", "-f", "/dev/null", "list-sessions"],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if check.returncode == 0:
        raise RuntimeError("private tmux server already exists")
    args.output.mkdir(exist_ok=False)
    expected = (wake.binary_digest(args.binary), subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=Path(__file__).resolve().parent.parent, text=True).strip())
    deadline = time.monotonic() + 840
    try:
        for arm in ("control", "null", "traced"):
            output = args.output / arm
            command = [sys.executable, str(Path(__file__).resolve()), "collect",
                       "--binary", str(args.binary), "--output", str(output),
                       "--budget-s", str(max(1, min(780, int(deadline - time.monotonic()) - 10)))]
            if arm == "traced":
                command = ["perf", "record", "-a", "--clockid", "mono", "-m", "64",
                    "-o", str(args.output / "kernel.perf"),
                    *[arg for event in EVENTS for arg in ("-e", event)], "--", *command]
            completed = wake.bounded_run(["choom", "-n", "1000", "--", *command], deadline)
            (args.output / (arm + ".stdout")).write_text(completed.stdout)
            (args.output / (arm + ".stderr")).write_text(completed.stderr)
            if "lost" in completed.stderr.lower():
                raise RuntimeError("kernel trace event loss")
            manifest = json.loads((output / "manifest.json").read_text())
            if (manifest["sha256"], manifest["collector_revision"]) != expected:
                raise RuntimeError("binary or collector revision changed between arms")
            print("completed", arm, flush=True)
    finally:
        cleanup_viewers(args.binary, args.output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("run", "collect", "analyze"))
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--budget-s", type=int, default=780, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.mode in ("run", "collect"):
        if args.binary is None:
            parser.error("binary is required for collection")
        args.binary = args.binary.resolve(strict=True)
    def expired(_signal, _frame):
        raise RuntimeError("C918 collection budget exhausted")
    if args.mode == "collect":
        signal.signal(signal.SIGALRM, expired)
        signal.alarm(args.budget_s)
        collect(args)
    elif args.mode == "run":
        run(args)
    else:
        decoded = args.output / "kernel.events"
        if not decoded.exists():
            completed = subprocess.run(["perf", "script", "--ns", "-i", str(args.output / "kernel.perf"),
                "-F", "tid,cpu,time,event,trace"], check=True, capture_output=True, text=True)
            if "lost" in completed.stderr.lower():
                raise RuntimeError("decoded kernel event loss")
            decoded.write_text(completed.stdout)
        kernel = KernelTrace(wake.parse_perf(decoded.read_text()))
        results = []
        for arm in ("control", "null", "traced"):
            manifest = json.loads((args.output / arm / "manifest.json").read_text())
            for name in manifest["cases"]:
                payload = json.loads((args.output / arm / name).read_text())
                results.append(dict(arm=arm, **analyze_case(payload, kernel if arm == "traced" else None)))
        (args.output / "analysis.json").write_text(json.dumps(results, indent=2))
        print("analyzed", len(results), "cases")


if __name__ == "__main__":
    main()
