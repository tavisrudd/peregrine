#!/usr/bin/env python3
"""C918 resident tail attribution. Every invocation requires quiet-host GO.

Runs a bounded untraced A/A pair and traced placement arms at 30 ms spacing.
Kernel tracepoints are read through perf_event_open; no tracefs state is changed.
No timing occurs with --help or in the parser unit tests.
"""

import argparse
import bisect
import hashlib
import json
import math
import os
from pathlib import Path
import re
import signal
import subprocess
import time

TEST = "tui::key_input::listener::hop_harness::tests::pool_wake_profile"
EVENTS = ("sched:sched_waking", "sched:sched_switch", "power:cpu_idle",
          "power:cpu_frequency", "syscalls:sys_enter_futex", "syscalls:sys_exit_futex")
LINE = re.compile(r"\s*(-?\d+)\s+\[(\d+)\]\s+(\d+)\.(\d+):\s+(\S+):\s*(.*)")
FAST = {0, 1, 2, 3, 12, 13, 14, 15}


def quantiles(values):
    values = sorted(values)
    if not values:
        return None
    return {name: values[max(0, math.ceil(len(values) * q) - 1)]
            for name, q in (("p50", .50), ("p99", .99))}


def parse_perf(text):
    events = []
    for line in text.splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        match = LINE.fullmatch(line)
        if not match:
            raise ValueError(f"unrecognised perf record: {line}")
        tid, cpu, sec, ns, name, detail = match.groups()
        events.append(dict(tid=int(tid), cpu=int(cpu), ns=int(sec) * 10**9 +
                           int(ns.ljust(9, "0")), name=name, detail=detail))
    return sorted(events, key=lambda event: event["ns"])


def field(event, key):
    match = re.search(rf"\b{key}[=:]\s*(0x[0-9a-fA-F]+|-?\d+)", event["detail"])
    if match:
        return int(match[1], 16 if match[1].startswith("0x") else 10)
    # perf script beautifies sched_switch and futex arguments even when
    # selecting the raw trace field. Accept both its text and kernel formats.
    if key == "next_pid" and event["name"] == "sched:sched_switch":
        match = re.search(r"==>\s+.*:(-?\d+)\s+\[\d+\]\s*$", event["detail"])
        if match:
            return int(match[1])
    if key == "prev_pid" and event["name"] == "sched:sched_switch":
        match = re.search(r":(-?\d+)\s+\[\d+\]\s+\S+\s+==>", event["detail"])
        if match:
            return int(match[1])
    if event["name"] == "sched:sched_wakeup_new" and key in ("pid", "target_cpu"):
        match = re.search(r":(-?\d+)\s+\[\d+\]\s+CPU:(\d+)\s*$", event["detail"])
        if match:
            return int(match[1 if key == "pid" else 2])
    if key == "op":
        match = re.search(r"\bop=(\S+)", event["detail"])
        operations = {"FUTEX_WAIT": 0, "FUTEX_WAKE": 1, "FUTEX_REQUEUE": 3,
                      "FUTEX_CMP_REQUEUE": 4, "FUTEX_WAKE_OP": 5,
                      "FUTEX_LOCK_PI": 6, "FUTEX_UNLOCK_PI": 7,
                      "FUTEX_TRYLOCK_PI": 8, "FUTEX_WAIT_BITSET": 9,
                      "FUTEX_WAKE_BITSET": 10, "FUTEX_WAIT_REQUEUE_PI": 11,
                      "FUTEX_CMP_REQUEUE_PI": 12, "FUTEX_LOCK_PI2": 13,
                      "FUTEX_PRIVATE_FLAG": 128, "FUTEX_CLOCK_REALTIME": 256}
        if match and all(part in operations for part in match[1].split("|")):
            return sum(operations[part] for part in match[1].split("|"))
    raise ValueError(f"missing or unsupported {key}: {event}")


def clock_map(sample):
    a, b = sample["before"], sample["after"]
    at, bt = (a["before"] + a["after"]) / 2, (b["before"] + b["after"]) / 2
    scale = (b["ns"] - a["ns"]) / (bt - at)
    if not scale > 0:
        raise ValueError("non-monotonic clock anchors")
    return lambda ticks: round(a["ns"] + (ticks - at) * scale)


def attribute(record, events):
    """Join each span to its actual wake/run events, preserving missing joins.

    The kernel portion includes remote idle exit and runnable delay; sched_waking
    is a wake attempt, not a claim that the target was already runnable then.
    """
    times = [event["ns"] for event in events]
    idle_by_cpu, frequency_by_cpu = {}, {}
    for event in events:
        if event["name"] == "power:cpu_idle":
            idle_by_cpu.setdefault(field(event, "cpu_id"), []).append(event)
        elif event["name"] == "power:cpu_frequency":
            frequency_by_cpu.setdefault(field(event, "cpu_id"), []).append(event)
    idle_times = {cpu: [event["ns"] for event in values]
                  for cpu, values in idle_by_cpu.items()}
    frequency_times = {cpu: [event["ns"] for event in values]
                       for cpu, values in frequency_by_cpu.items()}
    rows = []
    for sample in record["observations"]:
        convert = clock_map(sample)
        start, end = convert(sample["start"]["ticks"]), convert(sample["entry"]["ticks"])
        cpu = sample["entry"]["aux"] & 0xfff
        caller_cpu = sample["start"]["aux"] & 0xfff
        row = dict(worker=sample["worker"], cpu=cpu, caller_cpu=caller_cpu,
                   core_class="fast" if cpu in FAST else "dense",
                   total_ns=(sample["entry"]["ticks"] - sample["start"]["ticks"]) *
                   10**9 / record["tsc_hz"],
                   submit_ns=(sample["submitted"]["ticks"] - sample["start"]["ticks"]) *
                   10**9 / record["tsc_hz"],
                   anchor_uncertainty_ns=max(sample[key]["after"] - sample[key]["before"]
                                             for key in ("before", "after")) *
                   10**9 / record["tsc_hz"] / 2)
        # Include anchor brackets so timestamp uncertainty never silently drops
        # an endpoint event. Retain signed components when within uncertainty.
        lo, hi = sample["before"]["ns"], sample["after"]["ns"]
        window = events[bisect.bisect_left(times, lo):bisect.bisect_right(times, hi)]
        waking = [event for event in window if event["name"] == "sched:sched_waking"
                  and field(event, "pid") == sample["worker"]]
        switches = [event for event in window if event["name"] == "sched:sched_switch"
                    and field(event, "next_pid") == sample["worker"]]
        if len(waking) == len(switches) == 1:
            wake, run = waking[0], switches[0]
            row.update(wake_cpu=wake["cpu"], target_cpu=field(wake, "target_cpu"),
                       run_cpu=run["cpu"], submit_to_waking_ns=wake["ns"] - start,
                       waking_to_run_ns=run["ns"] - wake["ns"],
                       run_to_entry_ns=end - run["ns"])
            # Join the idle episode ending immediately before dispatch. Do
            # not scan the entire system-wide trace for every observation.
            run_cpu = run["cpu"]
            idle_events = idle_by_cpu.get(run_cpu, [])
            index = bisect.bisect_right(idle_times.get(run_cpu, []), run["ns"])
            if index >= 2:
                idle, exited = idle_events[index - 2:index]
                if (field(exited, "state") in (-1, 4294967295) and
                        field(idle, "state") not in (-1, 4294967295) and
                        idle["ns"] <= wake["ns"] <= exited["ns"]):
                    row.update(idle_state=field(idle, "state"),
                               waking_to_idle_exit_ns=exited["ns"] - wake["ns"])
            index = bisect.bisect_right(frequency_times.get(run_cpu, []), run["ns"])
            if index:
                row["last_frequency_khz"] = field(frequency_by_cpu[run_cpu][index - 1], "state")
            futex = [event for event in window if event["name"] == "syscalls:sys_enter_futex"
                     and event["tid"] == record["caller"] and field(event, "op") & 127 == 1]
            if futex:
                row["futex_enter_to_waking_ns"] = wake["ns"] - futex[0]["ns"]
        row["wake_matches"], row["run_matches"] = len(waking), len(switches)
        rows.append(row)
    return rows


def summary(rows):
    keys = ("total_ns", "submit_ns", "submit_to_waking_ns", "waking_to_run_ns",
            "waking_to_idle_exit_ns", "run_to_entry_ns", "anchor_uncertainty_ns")
    return {key: quantiles([row[key] for row in rows if key in row]) for key in keys}


def read_record(output, samples):
    records = [json.loads(line.split("PERE_POOL ", 1)[1])
               for line in output.splitlines() if "PERE_POOL " in line]
    if len(records) != 1 or len(records[0]["observations"]) != samples:
        raise ValueError("missing/duplicate/incomplete pool observations")
    if records[0]["gap_us"] != 30000 or records[0]["samples"] != samples:
        raise ValueError("harness ignored requested sample count or 30 ms spacing")
    return records[0]


def bounded_run(command, deadline, **kwargs):
    # A timeout must retire perf and its harness child together.
    with subprocess.Popen(command, start_new_session=True, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, text=True, **kwargs) as process:
        try:
            stdout, stderr = process.communicate(timeout=max(1, deadline - time.monotonic()))
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.communicate()
            raise
        if process.returncode:
            raise RuntimeError(f"{command}: {stdout}{stderr}")
        return subprocess.CompletedProcess(command, process.returncode, stdout, stderr)


def binary_digest(path):
    with path.open("rb") as binary:
        return hashlib.file_digest(binary, "sha256").hexdigest()


def run_plan(samples, rounds):
    arms = [("control", False, None), ("null", False, None),
            ("traced", True, None), ("fast", False, (2, 3)),
            ("fast_traced", True, (2, 3)), ("dense", False, (2, 4)),
            ("dense_traced", True, (2, 4))]
    plan = [("warmup", False, None, 16)]
    for round_id in range(rounds):
        order = arms if round_id % 2 == 0 else list(reversed(arms))
        plan.extend((f"{round_id}-{arm}", trace, cpus, samples)
                    for arm, trace, cpus in order)
    return plan


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--samples", type=int, default=500)
    parser.add_argument("--rounds", type=int, default=2)
    parser.add_argument("--resume", action="store_true",
                        help="reuse completed arms from the existing output directory")
    parser.add_argument("--recover-only", action="store_true",
                        help="with --resume, decode saved arms without collecting timing")
    args = parser.parse_args()
    if not 100 <= args.samples <= 1000 or not 1 <= args.rounds <= 2:
        parser.error("samples must be 100-1000 and rounds 1-2")
    if args.recover_only and not args.resume:
        parser.error("recover-only requires resume")
    digest = binary_digest(args.binary)
    inherited = sorted(os.sched_getaffinity(0))
    previous_runs = {}
    if args.resume:
        previous = json.loads((args.output / "receipt.json").read_text())
        if previous["sha256"] != digest or previous["inherited_mask"] != inherited:
            raise ValueError("resume binary or inherited CPU mask differs from saved arms")
        previous_runs = {run["arm"]: run for run in previous.get("runs", [])}
    else:
        args.output.mkdir(exist_ok=False)
    deadline = time.monotonic() + 840
    runs = []
    # Each traced arm has its own untraced match; the independent unpinned
    # null estimates variation before attributing any trace-induced difference.
    plan = run_plan(args.samples, args.rounds)
    pending = [arm for arm, _, _, _ in plan
               if not (args.output / f"{arm}.stdout").is_file()]
    for arm, trace, cpus, samples in plan:
        reused = (args.output / f"{arm}.stdout").is_file()
        if args.recover_only and not reused:
            continue
        env = dict(os.environ, PERE_HOP_SAMPLES=str(samples), PERE_HOP_GAP_US="30000")
        for key in ("PERE_HOP_CALLER_CPU", "PERE_HOP_DEST_CPU"):
            env.pop(key, None)
        if cpus:
            env["PERE_HOP_CALLER_CPU"], env["PERE_HOP_DEST_CPU"] = map(str, cpus)
        command = [str(args.binary.resolve()), "--exact", TEST, "--ignored", "--nocapture"]
        data = args.output / f"{arm}.perf"
        if trace:
            # 64 pages per CPU stays below this host's 516 KiB/CPU perf
            # allowance, without requiring an increased locked-memory limit.
            command = ["perf", "record", "--clockid", "mono", "-a", "-m", "64",
                       "-o", str(data), *[arg for event in EVENTS for arg in ("-e", event)],
                       "--", *command]
        if reused:
            output = subprocess.CompletedProcess([], 0,
                (args.output / f"{arm}.stdout").read_text(),
                (args.output / f"{arm}.stderr").read_text())
        else:
            output = bounded_run(["choom", "-n", "1000", "--", *command], deadline, env=env)
            (args.output / f"{arm}.stdout").write_text(output.stdout)
            (args.output / f"{arm}.stderr").write_text(output.stderr)
        if "lost" in output.stderr.lower():
            raise RuntimeError("perf reported event loss; stop attribution")
        record = read_record(output.stdout, samples)
        if cpus and any((sample["start"]["aux"] & 0xfff,
                         sample["entry"]["aux"] & 0xfff) != cpus
                        for sample in record["observations"]):
            raise ValueError("sample CPUs differ from the requested placement")
        events = []
        if trace:
            decoded_path = args.output / f"{arm}.events"
            if reused and decoded_path.is_file():
                decoded_text = decoded_path.read_text()
            else:
                decoded = bounded_run(["perf", "script", "--ns", "-i", str(data),
                                       "-F", "tid,cpu,time,event,trace"], deadline)
                if "lost" in decoded.stderr.lower():
                    raise RuntimeError("perf script reported event loss")
                decoded_path.write_text(decoded.stdout)
                decoded_text = decoded.stdout
            events = parse_perf(decoded_text)
        rows = attribute(record, events)
        if trace and not any(row["wake_matches"] == row["run_matches"] == 1 for row in rows):
            raise RuntimeError("trace yielded no complete scheduler joins")
        prior = previous_runs.get(arm, {})
        trusted_load = prior.get("load_is_measurement", False) or (
            "reused" not in prior and "load" in prior)
        # Offline recovery must never label its current load as the load of
        # an earlier timing arm. Preserve a trustworthy saved load or leave it absent.
        load = (prior["load"] if trusted_load else None) if reused else os.getloadavg()
        run = dict(arm=arm, traced=trace, placement=cpus, reused=reused, raw=record,
                   observations=rows, summary=summary(rows), load=load,
                   load_is_measurement=trusted_load if reused else True,
                   by_core_class={kind: dict(count=sum(row["core_class"] == kind for row in rows),
                       summary=summary([row for row in rows if row["core_class"] == kind]))
                       for kind in ("fast", "dense")})
        runs.append(run)
        if arm in pending:
            pending.remove(arm)
        (args.output / "receipt.json").write_text(json.dumps(dict(
            binary=str(args.binary.resolve()), sha256=digest,
            elapsed_s=840 - (deadline - time.monotonic()),
            recover_only=args.recover_only, inherited_mask=inherited,
            pending_arms=pending, runs=runs), indent=2) + "\n")
        print("reused" if reused else "measured", arm, json.dumps(run["summary"]), flush=True)
    if args.recover_only:
        print("pending arms:", ", ".join(pending), flush=True)


if __name__ == "__main__":
    main()
