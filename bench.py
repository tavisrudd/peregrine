#!/usr/bin/env python3
"""Measure Org rendering against a retained binary on generated input."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import statistics
import subprocess
import time


def fixture(path: Path, headings: int) -> str:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w") as output:
        output.write("#+TITLE: Generated Org benchmark\n")
        for index in range(headings):
            output.write(
                f"* TODO Item {index}\n:PROPERTIES:\n:ID: org:bench-{index}\n:END:\n"
                f"A bounded paragraph with *formatting* and =code= for item {index}.\n\n"
            )
    return f"org:bench-{headings - 1}"


def run(command: list[str]) -> tuple[float, str]:
    start = time.perf_counter_ns()
    output = subprocess.run(command, check=True, capture_output=True).stdout
    elapsed_ms = (time.perf_counter_ns() - start) / 1_000_000
    return elapsed_ms, hashlib.sha256(output).hexdigest()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", type=Path, default=Path("target/release/org-view"))
    parser.add_argument("--control", type=Path)
    parser.add_argument("--headings", type=int, default=5000)
    parser.add_argument("--rounds", type=int, default=7)
    args = parser.parse_args()
    if args.headings < 1 or args.rounds < 1:
        parser.error("--headings and --rounds must be positive")

    document = Path("target/bench/generated.org")
    org_id = fixture(document, args.headings)
    binaries = {"candidate": args.candidate}
    if args.control:
        binaries["control"] = args.control
    cases = {
        "full_plain": ["--plain", "--width", "100", str(document)],
        "zoom_id": ["--zoom", "--jump", f"id:{org_id}", "--print", str(document)],
    }
    results = {}
    for case, options in cases.items():
        samples = {name: [] for name in binaries}
        hashes = {name: set() for name in binaries}
        for round_index in range(args.rounds):
            order = list(binaries)
            if round_index % 2:
                order.reverse()
            for name in order:
                elapsed, digest = run([str(binaries[name].resolve()), *options])
                samples[name].append(elapsed)
                hashes[name].add(digest)
        if len(set.union(*hashes.values())) != 1:
            raise SystemExit(f"output mismatch in {case}: {hashes}")
        results[case] = {
            name: {
                "median_ms": round(statistics.median(times), 3),
                "min_ms": round(min(times), 3),
                "max_ms": round(max(times), 3),
                "sha256": next(iter(hashes[name])),
            }
            for name, times in samples.items()
        }
    print(json.dumps({"headings": args.headings, "rounds": args.rounds, "cases": results}, indent=2))


if __name__ == "__main__":
    main()
