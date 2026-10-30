#!/usr/bin/env python3
"""Profile actual directory stages with a retained release test executable.

This attribution harness is test-only: allocation counting is absent from the
normal executable. Use directory_startup_profile.py for shipped-process costs.

By default it profiles the empty query. ``--query`` adds a query (one
keystroke's preparation and projection) and ``--selected`` a protected
selection at a shallow or deep fixture path; each query runs with each
selection. Use ``--files 5000 10000`` for an N and 2N pair. With
``--control`` and ``--null`` it interleaves a control, the candidate and a
second control run (A/A null) in rotating order and reports per-phase
instruction and cycle ratios.
"""
from __future__ import annotations

import argparse
import fcntl
import hashlib
import itertools
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile

from directory_tree_fixture import prepare_cached

CACHE = Path.home() / ".cache/peregrine"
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


SELECTIONS = ("none", "shallow", "deep")
METRICS = ("cpu_us", "wall_us", "allocations", "instructions", "cycles")


def selected_path(fixture: dict, selection: str) -> str:
    """Relative path of the last file in the shallowest wide or deepest deep branch."""
    if selection == "none":
        return ""
    root = Path(fixture["root"])
    if selection == "shallow":
        directory = root / "wide" / "w00"
    else:
        directory = root / "deep"
        while children := sorted(path for path in directory.iterdir() if path.is_dir()):
            directory = children[-1]
    files = sorted(path for path in directory.iterdir() if path.is_file())
    return files[-1].relative_to(root).as_posix()


def run_case(binary: Path, fixture: dict, columns: int, cpu: int, policy: dict,
             query: str = "", selection: str = "none") -> dict:
    env = {**policy, "PERE_DIRECTORY_PROFILE_ROOT": fixture["root"],
           "PERE_DIRECTORY_PROFILE_COLS": str(columns), "PERE_DIRECTORY_PROFILE_ROWS": "30",
           "PERE_DIRECTORY_PROFILE_FILES": str(fixture["accepted_files"])}
    provider = record(binary, PROVIDER_TEST, "DIRECTORY_PROVIDER_PROFILE ", env, cpu)
    env["PERE_DIRECTORY_PROFILE_COLS"] = str(provider["tree_columns"])
    env["PERE_DIRECTORY_PROFILE_ROWS"] = str(provider["tree_rows"])
    selected = selected_path(fixture, selection)
    if query:
        env["PERE_DIRECTORY_PROFILE_QUERY"] = query
    if selected:
        env["PERE_DIRECTORY_PROFILE_SELECTED"] = selected
    core = record(binary, CORE_TEST, "PERE_DIRECTORY_PROFILE_JSON=", env, cpu)
    # Only the empty query accepts every node; the provider profiles it always.
    if (core["facts"]["accepted_directories"] != fixture["accepted_directories"]
            or (not query and core["summary"]["matched"] != fixture["accepted_nodes"])
            or provider["matched"] != fixture["accepted_nodes"]):
        raise RuntimeError("profile and fixture accepted counts differ")
    if selected and core["summary"]["selected_row"] is None and core["query_result"]["matched_facts"]:
        raise RuntimeError(f"selected path {selected} has no row for query {query!r}")
    return {"screen_columns": columns, "files": fixture["accepted_files"],
            "query": query, "selected": selected, "provider": provider, "core": core}


def case_key(files: int, columns: int, query: str, selection: str) -> str:
    """The empty, unselected case keeps the original receipt key."""
    key = f"{files}-{columns}x30"
    if query or selection != "none":
        key += f" query={query!r} selected={selection}"
    return key


def summarize(samples: list[dict]) -> dict:
    phases = {}
    for group in ("core", "provider"):
        for name, value in samples[0][group].items():
            if isinstance(value, dict) and {"cpu_us", "wall_us", "allocations"} <= value.keys():
                phases[f"{group}.{name}"] = {
                    metric: {"median": statistics.median(row[group][name][metric] for row in samples),
                             "min": min(row[group][name][metric] for row in samples),
                             "max": max(row[group][name][metric] for row in samples)}
                    for metric in METRICS
                    if all(row[group][name].get(metric) is not None for row in samples)}
    return {"phases": phases, "facts": samples[0]["core"]["facts"],
            "query_result": samples[0]["core"]["query_result"],
            "summary": samples[0]["core"]["summary"],
            "tree_columns": samples[0]["provider"]["tree_columns"],
            "tree_rows": samples[0]["provider"]["tree_rows"]}


def ratios(arm_rows: dict) -> dict:
    """Median per-round candidate/control and null/control ratios per phase."""
    result = {}
    for name, value in arm_rows["control"][0]["core"].items():
        if not (isinstance(value, dict) and "cpu_us" in value):
            continue
        phase = {}
        for metric in ("instructions", "cycles", "cpu_us"):
            pairs = [(control["core"][name].get(metric), candidate["core"][name].get(metric),
                      null["core"][name].get(metric))
                     for control, candidate, null in zip(
                         arm_rows["control"], arm_rows["candidate"], arm_rows["null"])]
            if all(a and b is not None and c is not None for a, b, c in pairs):
                phase[metric] = {
                    "candidate": statistics.median(b / a for a, b, _ in pairs),
                    "null": statistics.median(c / a for a, _, c in pairs),
                    "candidate_min": min(b / a for a, b, _ in pairs),
                    "candidate_max": max(b / a for a, b, _ in pairs),
                }
        result[f"core.{name}"] = phase
    return result


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tests", type=Path)
    parser.add_argument("--rounds", type=int, default=6)
    parser.add_argument("--cpu", type=int, default=18)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--syscalls", action="store_true",
                        help="separate strace counts for 1K and 10K; traced timing is excluded")
    parser.add_argument("--files", type=int, nargs="+", choices=(1_000, 5_000, 10_000),
                        default=[1_000, 5_000, 10_000])
    parser.add_argument("--widths", type=int, nargs="+", default=[100, 54])
    parser.add_argument("--query", action="append",
                        help="query text to profile; repeatable; default only the empty query")
    parser.add_argument("--selected", action="append", choices=SELECTIONS,
                        help="protected selection; repeatable; default none")
    parser.add_argument("--control", type=Path,
                        help="control test executable; interleave control, candidate and an A/A null")
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("rounds must be positive")
    if args.control and args.syscalls:
        parser.error("--syscalls profiles one executable; omit --control")
    binary = args.tests.resolve(strict=True)
    control = args.control.resolve(strict=True) if args.control else None
    queries = args.query or [""]
    selections = args.selected or ["none"]
    fixtures = [prepare_cached(size) for size in args.files]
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
            arms = {"candidate": binary}
            if control:
                arms = {"control": control, "candidate": binary, "null": control}
            orders = list(itertools.permutations(arms))
            loads = []
            for fixture in fixtures:
                for columns in args.widths:
                    for query in queries:
                        for selection in selections:
                            key = case_key(fixture["accepted_files"], columns, query, selection)
                            arm_samples = {arm: [] for arm in arms}
                            for arm, path in arms.items():  # Discard one warmup per arm.
                                run_case(path, fixture, columns, args.cpu, policy, query, selection)
                            for round_index in range(args.rounds):
                                loads.append(os.getloadavg()[0])
                                for arm in orders[round_index % len(orders)]:
                                    arm_samples[arm].append(run_case(
                                        arms[arm], fixture, columns, args.cpu, policy,
                                        query, selection))
                            samples[key] = arm_samples if control else arm_samples["candidate"]
                            print(f"profile {key}: complete", flush=True)
            if args.syscalls:
                for fixture in (fixtures[0], fixtures[-1]):
                    trace = args.output.with_name(f"{args.output.stem}-{fixture['accepted_files']}-syscalls.txt")
                    env = {**policy, "PERE_DIRECTORY_PROFILE_ROOT": fixture["root"],
                           "PERE_DIRECTORY_PROFILE_COLS": "40", "PERE_DIRECTORY_PROFILE_ROWS": "27",
                           "PERE_DIRECTORY_PROFILE_FILES": str(fixture["accepted_files"])}
                    command = ["setarch", "-R", "taskset", "-c", str(args.cpu), "choom", "-n", "1000", "--",
                               "strace", "-f", "-c", "-o", str(trace), str(binary),
                               "--ignored", "--exact", CORE_TEST, "--nocapture", "--test-threads=1"]
                    subprocess.run(command, env=env, text=True, capture_output=True,
                                   timeout=60, check=True)
    receipt = {"binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
               "cpu": args.cpu, "rounds": args.rounds, "fixtures": fixtures,
               "cache_policy": "warm filesystem; no cache flush; fresh test processes",
               "limits": "exclusive current-thread stage CPU/allocations; no control/candidate claim; preview remaining wait is not worker CPU",
               "samples": samples}
    if control:
        receipt["control_sha256"] = hashlib.sha256(control.read_bytes()).hexdigest()
        receipt["limits"] = ("exclusive current-thread stage counters; user-mode instructions "
                             "and cycles; rotating arm order with an A/A null")
        receipt["load_average"] = {"min": min(loads), "max": max(loads)}
        receipt["summary"] = {key: {arm: summarize(rows) for arm, rows in arm_rows.items()}
                              for key, arm_rows in samples.items()}
        receipt["ratios"] = {key: ratios(arm_rows) for key, arm_rows in samples.items()}
        for key, phases in receipt["ratios"].items():
            for phase in ("core.query", "core.projection"):
                if phase in phases:
                    print(f"{key} {phase}: " + ", ".join(
                        f"{metric} candidate {values['candidate']:.4f} null {values['null']:.4f}"
                        for metric, values in phases[phase].items()), flush=True)
    else:
        receipt["summary"] = {key: summarize(rows) for key, rows in samples.items()}
    args.output.write_text(json.dumps(receipt, indent=2) + "\n")


if __name__ == "__main__":
    main()
