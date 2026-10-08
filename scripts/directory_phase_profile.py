#!/usr/bin/env python3
"""Profile actual directory stages with a retained release test executable.

This attribution harness is test-only: allocation counting is absent from the
normal executable. Use directory_startup_profile.py for shipped-process costs.
"""
from __future__ import annotations

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile

from directory_tree_fixture import prepare_cached

CACHE = Path.home() / ".cache/org-view"
CORE_TEST = "directory::profile_harness::profile_from_environment"
PROVIDER_TEST = "tui::entry_view::profile_harness::directory_provider_profile_harness"


def record(binary: Path, test: str, prefix: str, env: dict, cpu: int) -> dict:
    command = ["setarch", "-R", "taskset", "-c", str(cpu), "choom", "-n", "1000", "--",
               str(binary), "--ignored", "--exact", test, "--nocapture", "--test-threads=1"]
    result = subprocess.run(command, env=env, text=True, capture_output=True, timeout=30)
    if result.returncode:
        raise RuntimeError(f"profile failed: {result.stdout}\n{result.stderr}")
    lines = [line.split(prefix, 1)[1] for line in result.stdout.splitlines() if prefix in line]
    if len(lines) != 1:
        raise RuntimeError(f"expected one profile record: {result.stdout}")
    return json.loads(lines[0])


def run_case(binary: Path, fixture: dict, columns: int, cpu: int, policy: dict) -> dict:
    env = {**policy, "OV_DIRECTORY_PROFILE_ROOT": fixture["root"],
           "OV_DIRECTORY_PROFILE_COLS": str(columns), "OV_DIRECTORY_PROFILE_ROWS": "30",
           "OV_DIRECTORY_PROFILE_FILES": str(fixture["accepted_files"])}
    provider = record(binary, PROVIDER_TEST, "DIRECTORY_PROVIDER_PROFILE ", env, cpu)
    env["OV_DIRECTORY_PROFILE_COLS"] = str(provider["tree_columns"])
    env["OV_DIRECTORY_PROFILE_ROWS"] = str(provider["tree_rows"])
    core = record(binary, CORE_TEST, "OV_DIRECTORY_PROFILE_JSON=", env, cpu)
    if (core["facts"]["accepted_directories"] != fixture["accepted_directories"]
            or core["summary"]["matched"] != fixture["accepted_nodes"]
            or provider["matched"] != fixture["accepted_nodes"]):
        raise RuntimeError("profile and fixture accepted counts differ")
    return {"screen_columns": columns, "files": fixture["accepted_files"],
            "provider": provider, "core": core}


def summarize(samples: list[dict]) -> dict:
    phases = {}
    for group in ("core", "provider"):
        for name, value in samples[0][group].items():
            if isinstance(value, dict) and {"cpu_us", "wall_us", "allocations"} <= value.keys():
                phases[f"{group}.{name}"] = {
                    metric: {"median": statistics.median(row[group][name][metric] for row in samples),
                             "min": min(row[group][name][metric] for row in samples),
                             "max": max(row[group][name][metric] for row in samples)}
                    for metric in ("cpu_us", "wall_us", "allocations")}
    return {"phases": phases, "facts": samples[0]["core"]["facts"],
            "summary": samples[0]["core"]["summary"],
            "tree_columns": samples[0]["provider"]["tree_columns"],
            "tree_rows": samples[0]["provider"]["tree_rows"]}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tests", type=Path)
    parser.add_argument("--rounds", type=int, default=6)
    parser.add_argument("--cpu", type=int, default=18)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--syscalls", action="store_true",
                        help="separate strace counts for 1K and 10K; traced timing is excluded")
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("rounds must be positive")
    binary = args.tests.resolve(strict=True)
    fixtures = [prepare_cached(size) for size in (1_000, 5_000, 10_000)]
    args.output.parent.mkdir(parents=True, exist_ok=True)
    scratch = CACHE / "scratch"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="directory-phase-", dir=scratch) as private:
        policy = {**os.environ, "HOME": private, "XDG_CONFIG_HOME": private,
                    "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null",
                    "RIPGREP_CONFIG_PATH": "/dev/null"}
        with (CACHE / "build.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            samples = {}
            for fixture in fixtures:
                for columns in (100, 54):
                    key = f"{fixture['accepted_files']}-{columns}x30"
                    run_case(binary, fixture, columns, args.cpu, policy)  # Discard one warmup.
                    samples[key] = [run_case(binary, fixture, columns, args.cpu, policy)
                                    for _ in range(args.rounds)]
                    print(f"profile {key}: complete", flush=True)
            if args.syscalls:
                for fixture in (fixtures[0], fixtures[-1]):
                    trace = args.output.with_name(f"{args.output.stem}-{fixture['accepted_files']}-syscalls.txt")
                    env = {**policy, "OV_DIRECTORY_PROFILE_ROOT": fixture["root"],
                           "OV_DIRECTORY_PROFILE_COLS": "40", "OV_DIRECTORY_PROFILE_ROWS": "27",
                           "OV_DIRECTORY_PROFILE_FILES": str(fixture["accepted_files"])}
                    command = ["setarch", "-R", "taskset", "-c", str(args.cpu), "choom", "-n", "1000", "--",
                               "strace", "-f", "-c", "-o", str(trace), str(binary),
                               "--ignored", "--exact", CORE_TEST, "--nocapture", "--test-threads=1"]
                    subprocess.run(command, env=env, text=True, capture_output=True,
                                   timeout=60, check=True)
    receipt = {"binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
               "cpu": args.cpu, "rounds": args.rounds, "fixtures": fixtures,
               "cache_policy": "warm filesystem; no cache flush; fresh test processes",
               "limits": "exclusive current-thread stage CPU/allocations; no control/candidate claim; preview remaining wait is not worker CPU",
               "samples": samples, "summary": {key: summarize(rows) for key, rows in samples.items()}}
    args.output.write_text(json.dumps(receipt, indent=2) + "\n")


if __name__ == "__main__":
    main()
