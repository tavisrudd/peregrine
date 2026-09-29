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


def fixture(path: Path, headings: int, mixed: bool = False) -> str:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w") as output:
        output.write("#+TITLE: Generated Org benchmark\n")
        for index in range(headings):
            output.write(
                f"* TODO Item {index}\n:PROPERTIES:\n:ID: org:bench-{index}\n:END:\n"
                f"A bounded paragraph with *formatting* and =code= for item {index}.\n\n"
            )
            if mixed:
                output.write(
                    "| Path | Median | Samples | Scope |\n"
                    "|------+--------+---------+-------|\n"
                    f"| case-{index} | 38.67 ms | 30 | A long table cell for wrapping and alignment in section {index} |\n"
                    f"| warm-{index} | 0.86 ms | 50 | A second row with =inline code= and *emphasis* |\n\n"
                    "#+begin_src rust\n"
                    f"fn case_{index}(input: usize) -> usize {{\n"
                    "    // Highlight a source block away from the viewport.\n"
                    "    input.saturating_add(1)\n"
                    "}\n"
                    "#+end_src\n\n"
                )
    return f"org:bench-{headings - 1}"


def source_heavy_fixture(path: Path, blocks: int = 80) -> str:
    """Generate 80 source blocks, including ten 200-line blocks and wrapping tables."""
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w") as output:
        output.write("#+TITLE: Source-heavy Org benchmark\n")
        for index in range(blocks):
            output.write(
                f"* TODO Item {index}\n:PROPERTIES:\n:ID: org:bench-{index}\n:END:\n"
                "A short paragraph before the table and source block.\n\n"
                "| Field | Evidence | Decision |\n"
                "|-------+----------+----------|\n"
                f"| case-{index} | This table cell is intentionally wider than the viewport and should wrap into multiple visible rows while preserving the alignment of neighboring columns. | Keep the measured output and record its provenance. |\n"
                f"| next-{index} | Another long cell with =inline code= and *emphasis* that tests wrapping after styled content without truncating the neighboring cells. | Check both visual rows and the source line mapping. |\n\n"
                "#+begin_src rust\n"
                f"fn case_{index}(input: usize) -> usize {{\n"
                "    let mut value = input;\n"
            )
            count = 200 if index % 8 == 0 else 20
            for line in range(count):
                output.write(
                    f"    value = value.saturating_add({line}); // source block {index}, line {line}, with enough text to exercise wrapping and highlighting\n"
                )
            output.write("    value\n}\n#+end_src\n\n")
    return f"org:bench-{blocks - 1}"


def run(command: list[str]) -> tuple[float, str]:
    start = time.perf_counter_ns()
    output = subprocess.run(command, check=True, capture_output=True).stdout
    elapsed_ms = (time.perf_counter_ns() - start) / 1_000_000
    return elapsed_ms, hashlib.sha256(output).hexdigest()


def perf(command: list[str], events: str) -> dict[str, int]:
    result = subprocess.run(
        ["perf", "stat", "-x,", "-e", events, "--", *command],
        check=True,
        capture_output=True,
        text=True,
    )
    counts = {}
    for line in result.stderr.splitlines():
        fields = line.split(",")
        if len(fields) >= 3 and fields[2]:
            name = fields[2].split(":")[0]
            if name in events.split(","):
                counts[name] = int(fields[0])
    if set(counts) != set(events.split(",")):
        raise SystemExit(f"incomplete performance counters: {result.stderr}")
    return counts


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", type=Path, default=Path("target/release/org-view"))
    parser.add_argument("--control", type=Path)
    parser.add_argument("--headings", type=int, default=5000)
    parser.add_argument("--mixed", action="store_true", help="include tables and source blocks in every heading")
    parser.add_argument("--source-heavy", action="store_true", help="generate 80 source blocks and wrapping tables")
    parser.add_argument("--rounds", type=int, default=7)
    parser.add_argument("--perf", action="store_true", help="also compare CPU counters")
    parser.add_argument("--cache", action="store_true", help="also compare cache counters")
    args = parser.parse_args()
    if args.headings < 1 or args.rounds < 1:
        parser.error("--headings and --rounds must be positive")

    document = Path("target/bench/generated.org")
    headings = 80 if args.source_heavy else args.headings
    org_id = source_heavy_fixture(document) if args.source_heavy else fixture(document, headings, args.mixed)
    binaries = {"candidate": args.candidate}
    if args.control:
        binaries["control"] = args.control
    cases = {
        "full_plain": ["--plain", "--width", "100", str(document)],
        "zoom_id": ["--zoom", "--jump", f"id:{org_id}", "--print", str(document)],
        "zoom_heading": ["--zoom", "--jump", f"heading: * Item {headings - 1}", "--print", str(document)],
        "tree_outline": ["--tree", str(document)],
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
        for label, events in (
            ("cpu", "instructions,cycles,branches,branch-misses,page-faults,minor-faults"),
            ("cache", "cache-references,cache-misses"),
        ):
            if not (args.perf if label == "cpu" else args.cache):
                continue
            counts = {name: {event: [] for event in events.split(",")} for name in binaries}
            for round_index in range(args.rounds):
                order = list(binaries)
                if round_index % 2:
                    order.reverse()
                for name in order:
                    measured = perf([str(binaries[name].resolve()), *options], events)
                    for event, count in measured.items():
                        counts[name][event].append(count)
            for name in binaries:
                results[case][name][label] = {
                    event: int(statistics.median(values))
                    for event, values in counts[name].items()
                }
    print(json.dumps({"headings": headings, "mixed": args.mixed, "source_heavy": args.source_heavy, "rounds": args.rounds, "cases": results}, indent=2))


if __name__ == "__main__":
    main()
