#!/usr/bin/env python3
"""Measure Org rendering against a retained binary on a pinned real input."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import statistics
import subprocess
import time

from scripts import fixture_cache

# Paths default to this checkout, so the scripts run from any directory.
ROOT = Path(__file__).resolve().parent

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


def event_name(field: str) -> str:
    """Normalize a perf event name: `cycles:u` and the hybrid-CPU forms
    `cpu_core/cycles/` or `cpu_atom/cycles/u` all become `cycles`."""
    name = field.split(":")[0]
    if "/" in name:
        parts = [part for part in name.split("/") if part]
        name = parts[1] if len(parts) > 1 else parts[0]
    return name


def parse_perf_stat(stderr: str, events: str) -> dict[str, int | None]:
    """Parse `perf stat -x,` output. Hybrid CPUs report one line per core
    type; those counts are summed. An event perf reports as `<not supported>`
    or `<not counted>` maps to None instead of failing the run."""
    wanted = events.split(",")
    counts: dict[str, int | None] = {}
    for line in stderr.splitlines():
        fields = line.split(",")
        if len(fields) < 3 or not fields[2]:
            continue
        name = event_name(fields[2])
        if name not in wanted:
            continue
        value = fields[0].strip()
        if value.startswith("<"):
            counts.setdefault(name, None)
            continue
        try:
            count = int(float(value))
        except ValueError:
            continue
        counts[name] = (counts.get(name) or 0) + count
    missing = [event for event in wanted if event not in counts]
    if missing:
        raise SystemExit(f"perf reported no line for {', '.join(missing)}")
    return counts


def perf(command: list[str], events: str) -> dict[str, int | None]:
    result = subprocess.run(
        ["perf", "stat", "-x,", "-e", events, "--", *command],
        check=True,
        capture_output=True,
        text=True,
    )
    return parse_perf_stat(result.stderr, events)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", type=Path, default=ROOT / "target/release/pere")
    parser.add_argument("--control", type=Path)
    parser.add_argument("--headings", type=int, default=None)
    parser.add_argument("--mixed", action="store_true", help="include tables and source blocks in every heading")
    parser.add_argument("--source-heavy", action="store_true", help="generate 80 source blocks and wrapping tables")
    parser.add_argument("--rounds", type=int, default=7)
    parser.add_argument("--warmup", type=int, default=1, help="discarded rounds before measuring")
    parser.add_argument("--perf", action="store_true", help="also compare CPU counters")
    parser.add_argument("--cache", action="store_true", help="also compare cache counters")
    args = parser.parse_args()
    if (args.headings is not None and args.headings < 1) or args.rounds < 1 or args.warmup < 0:
        parser.error("--headings and --rounds must be positive, --warmup not negative")

    if args.headings is not None or args.mixed or args.source_heavy:
        document = ROOT / "target/bench/generated.org"
        headings = 80 if args.source_heavy else (args.headings or 5000)
        org_id = source_heavy_fixture(document) if args.source_heavy else fixture(document, headings, args.mixed)
        heading = f"* Item {headings - 1}"
    else:
        path = "notes/C600/index.org"
        document = fixture_cache.pinned(fixture_cache.REV, path, fixture_cache.FILES[path])
        org_id = "org:01a145d6-1830-7297-a2d6-3dc2157edcdc"
        headings = None
        heading = "* DONE Colored source baseline"
    binaries = {"candidate": args.candidate}
    if args.control:
        binaries["control"] = args.control
    cases = {
        "full_plain": ["--plain", "--width", "100", str(document)],
        "zoom_id": ["--zoom", "--jump", f"id:{org_id}", "--print", str(document)],
        "zoom_heading": ["--zoom", "--jump", f"heading: {heading}", "--print", str(document)],
        "tree_outline": ["--tree", str(document)],
    }
    results = {}
    for case, options in cases.items():
        samples = {name: [] for name in binaries}
        hashes = {name: set() for name in binaries}
        for _ in range(args.warmup):
            for name in binaries:
                run([str(binaries[name].resolve()), *options])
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
                        if count is not None:
                            counts[name][event].append(count)
            for name in binaries:
                results[case][name][label] = {
                    event: int(statistics.median(values)) if values else None
                    for event, values in counts[name].items()
                }
    print(json.dumps({"headings": headings, "mixed": args.mixed, "source_heavy": args.source_heavy,
                      "synthetic": headings is not None, "input": str(document),
                      "sha256": hashlib.sha256(document.read_bytes()).hexdigest(),
                      "rounds": args.rounds, "cases": results}, indent=2))


if __name__ == "__main__":
    main()
