#!/usr/bin/env python3
"""Run C914's reviewed quiet-host matrix against a retained release test binary.

No build or timing is performed by --help. Request supervisor GO before running.
"""

import argparse
import itertools
import json
import os
from pathlib import Path
import statistics
import subprocess
import time


def topology(cpu):
    root = Path(f"/sys/devices/system/cpu/cpu{cpu}")
    return (
        (root / "topology/physical_package_id").read_text().strip(),
        (root / "topology/core_id").read_text().strip(),
        (root / "cache/index3/shared_cpu_list").read_text().strip(),
    )


def placements(cpus):
    caller, sibling, neighbour, remote = cpus
    a, b, c, d = map(topology, cpus)
    if not (a[:2] == b[:2] and caller != sibling):
        raise ValueError("SMT CPUs must be distinct siblings")
    if not (a[0] == c[0] and a[1] != c[1] and a[2] == c[2]):
        raise ValueError("same-CCX CPUs must be different cores sharing L3")
    if not (a[0] == d[0] and a[2] != d[2]):
        raise ValueError("cross-CCX CPUs must share a package but not L3")
    if not set(cpus) <= os.sched_getaffinity(0):
        raise ValueError("requested CPUs are outside the inherited mask")
    return {
        "unpinned": None,
        "null": None,
        "smt": (caller, sibling),
        "same_ccx": (caller, neighbour),
        "cross_ccx": (caller, remote),
    }


def parse_records(output):
    records = [json.loads(line.split("OV_HOP ", 1)[1])
               for line in output.splitlines() if "OV_HOP " in line]
    if {record["path"] for record in records} != {
        "monitored", "kernel", "resident", "thread_start"
    } or len(records) != 4:
        raise ValueError("missing/duplicate production hop records")
    for record in records:
        observations = record["observations"]
        if len(observations) != record["samples"] or not observations:
            raise ValueError("sample count does not match observations")
        for sample in observations:
            if any(not isinstance(sample[key], int) or sample[key] < 0
                   for key in ("ticks", "slices", "rechecks", "kernel_calls")):
                raise ValueError("invalid hop observation")
    return records


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="retained release test executable")
    parser.add_argument("--cpus", type=int, nargs=4, required=True,
                        metavar=("UI", "SMT", "SAME_CCX", "CROSS_CCX"))
    parser.add_argument("--samples", type=int, default=2000)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if not 1000 <= args.samples <= 100_000:
        parser.error("samples must be between 1000 and 100000")
    arms = placements(args.cpus)
    if not args.binary.is_file() or not os.access(args.binary, os.X_OK):
        parser.error("binary must be an executable retained test file")
    if not args.output.parent.is_dir() or args.output.exists():
        parser.error("output must be a new file in an existing directory")
    orders = list(itertools.permutations(("unpinned", "candidate", "null")))
    records = []
    started = time.monotonic()

    def run(arm, warmup, round_id, comparison):
        env = dict(os.environ)
        for key in ("OV_HOP_CALLER_CPU", "OV_HOP_DEST_CPU"):
            env.pop(key, None)
        env["OV_HOP_SAMPLES"] = str(args.samples)
        if arms[arm] is not None:
            env["OV_HOP_CALLER_CPU"], env["OV_HOP_DEST_CPU"] = map(str, arms[arm])
        remaining = 540 - (time.monotonic() - started)
        if remaining <= 0:
            raise RuntimeError("matrix exceeded nine-minute budget")
        output = subprocess.run(
            ["choom", "-n", "1000", "--", str(args.binary.resolve()),
             "--exact", "tui::key_input::listener::hop_harness::tests::hop_profile",
             "--ignored", "--nocapture"],
            env=env, text=True, capture_output=True, timeout=remaining,
        )
        if output.returncode:
            raise RuntimeError(output.stdout + output.stderr)
        values = parse_records(output.stdout)
        if not warmup:
            records.append(dict(arm=arm, round=round_id, comparison=comparison,
                                load=os.getloadavg(), paths=values))

    # Each placement has a rotating six-order control/candidate/A-A triplet.
    # The control/null are independent unpinned invocations of this same code.
    for candidate in ("smt", "same_ccx", "cross_ccx"):
        for arm in ("unpinned", candidate, "null"):
            run(arm, True, -1, candidate)
        for round_id, order in enumerate(orders):
            for arm in order:
                run(candidate if arm == "candidate" else arm, False, round_id, candidate)

    # These are medians of round quantiles, not pooled percentiles. Each
    # process calibrates its TSC independently; retain per-round values for A/A.
    summary = {}
    for arm in arms:
        summary[arm] = {
            path: {q: statistics.median(
                row[q] for run in records if run["arm"] == arm
                for row in run["paths"] if row["path"] == path)
                   for q in ("p50_ns", "p99_ns", "p999_ns")}
            for path in ("monitored", "kernel", "resident", "thread_start")
        }
    receipt = dict(binary=str(args.binary.resolve()), cpus=args.cpus,
                   topology={cpu: topology(cpu) for cpu in args.cpus},
                   inherited_mask=sorted(os.sched_getaffinity(0)),
                   elapsed_s=time.monotonic() - started, records=records,
                   median_round_quantiles_ns=summary)
    receipt["paired_ratios"] = []
    for comparison in ("smt", "same_ccx", "cross_ccx"):
        for round_id in range(6):
            group = {run["arm"]: {row["path"]: row for row in run["paths"]}
                     for run in records
                     if run["comparison"] == comparison and run["round"] == round_id}
            receipt["paired_ratios"].append(dict(
                comparison=comparison, round=round_id,
                paths={path: {arm: {q: group[arm][path][q] / max(1, group["unpinned"][path][q])
                                   for q in ("p50_ns", "p99_ns", "p999_ns")}
                              for arm in (comparison, "null")}
                       for path in group["unpinned"]}))
    args.output.write_text(json.dumps(receipt, indent=2) + "\n")
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
