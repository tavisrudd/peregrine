#!/usr/bin/env python3
"""Interleaved control/candidate comparison of two retained org-view binaries.

Method (performance.org, "Measurement and acceptance"):

- three arms per round: control, candidate, and a second control run as the
  A/A null; rounds cycle through all six orders of the three arms, so the
  candidate runs first, second and third equally often over six rounds;
- one discarded warm-up run per arm and case before the measured rounds;
- every run is pinned to one core with ``taskset -c CPU``, runs with address
  randomization off (``setarch -R``; ``--aslr`` keeps it), and is counted with
  ``perf stat -x,`` on a six-event set that fits the PMU without multiplexing;
- every document is measured at size N and at 2N (the same content twice),
  and per-copy figures are the 2N minus N difference, which removes process
  startup;
- rounds rotate through corpus paths of different lengths (``--layouts``),
  because the input path changes the heap layout and with it the
  instruction count of the same binary on the same content (by up to 1.6
  per cent on the synthetic Org file at 54 columns); the control and the
  null share a path within a round, so the null stays exact, while the
  candidate ratio's range over rounds shows the layout spread;
- ``--print`` output is hashed on every run; the arms must agree on every
  corpus path;
- ``--print`` runs with ``CLICOLOR_FORCE=1``, so the coloured renderer is
  measured even though stdout is a pipe (``--uncolored`` measures plain
  output); binaries before e06b8e7 colour a piped ``--print`` anyway and
  ignore the variable, binaries from e06b8e7 until 1460d0b print
  plain text, so comparisons across that range are not like-for-like;
- the load average is sampled every round, and the enabled fraction of every
  counter is recorded.

With ``--control-tests``/``--candidate-tests`` (test executables retained by
``scripts/retain-bin.sh --tests``) it also runs the ignored
``source_scroll_harness`` on the same three arms in the same rotation and
reports frame-time percentiles.

The run fails (exit 1) when output hashes or scroll parity differ between
arms, when an arm has no scroll results for a case, or when a scroll run
fails, unless ``--allow-diff`` is given. Receipts, raw rows and the generated
synthetic document go to ``~/.cache/org-view/ab/<stamp>-<label>/``; the corpus
copies that runs read go to ``~/.cache/org-view/ab-corpus/<digest>/``, shared
by every receipt of the same corpus (see ``prepare_corpus``).
"""

from __future__ import annotations

import argparse
import csv
import datetime as dt
import hashlib
import itertools
import json
import os
from pathlib import Path
import platform
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

REPO = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO))
from bench import source_heavy_fixture  # noqa: E402

CACHE = Path(os.environ.get("OV_PERF_CACHE", Path.home() / ".cache/org-view"))
EVENTS = "instructions,cycles,branches,branch-misses,page-faults,minor-faults"
# AGENTS.md and performance.org are frozen copies (tests/corpus/): the live
# files shrink as their detail moves to docs/context/, which must not change
# the corpus hash or the instruction baselines. The copies keep the file names,
# which the corpus digest includes.
DEFAULT_DOCS = [
    "README.md",
    "tests/corpus/agents-guide.md",
    "tests/corpus/performance.org",
    "notes/C1/report--code-review-2026-09-28.org",
    "docs/window-and-position-plan-2026-09-28.org",
    "docs/adr-0001-render-system.org",
]
ARMS = ("control", "candidate", "control-null")
ORDERS = list(itertools.permutations(ARMS))
SCROLL_LINE = re.compile(r"^(arrow|page|wheel) (cold|warm)( sweep)? size=(\S+) .*$")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def manifest_row(binary: Path) -> dict[str, str]:
    """Find the retain-bin.sh manifest row whose sha256 matches the binary."""
    digest = sha256_file(binary)
    row = {"path": str(binary), "sha256_measured": digest}
    manifest = CACHE / "bin/MANIFEST.tsv"
    if manifest.exists():
        with manifest.open() as handle:
            for entry in csv.DictReader(handle, delimiter="\t"):
                # Identical builds share a hash; prefer the row named like the file.
                if entry.get("sha256") == digest and (
                        "name" not in row or entry.get("name") == binary.name):
                    row.update({key: entry[key] for key in ("name", "rev", "dirty", "rustc", "profile", "recipe")})
    if "rev" not in row:
        row["rev"] = "unretained (not in MANIFEST.tsv)"
    return row


def layout_dir(layout: int) -> str:
    """Directory name for one corpus path layout: five characters longer per
    layout, so successive layouts differ in length modulo 8 and 16."""
    return "l" + "p" * (5 * layout)


def prepare_corpus(docs: list[Path], blocks: int, out: Path, layouts: int) -> tuple[Path, list[dict]]:
    """Write each document at N (one copy) and 2N (two copies) under every
    layout directory of ``CACHE/ab-corpus/<digest>``, named by the content.

    The input path, down to the length of each directory in it, moves the
    heap layout and with it the instruction count of one binary on one
    content. A corpus directory named by its content rather than by the
    receipt's stamp and label gives every receipt of the same corpus the same
    paths, so receipts compare with each other. The layouts are hard links,
    not symbolic links, because the viewer canonicalizes the path it shows.
    """
    synthetic = out / "synthetic-source" / f"source-heavy-{blocks}.org"
    if blocks:
        source_heavy_fixture(synthetic, blocks)
        docs = [*docs, synthetic]
    contents = [doc.read_bytes() for doc in docs]
    digest = hashlib.sha256(f"layouts={layouts}\n".encode())
    for doc, content in zip(docs, contents):
        digest.update(f"{doc.name}\n{len(content)}\n".encode())
        digest.update(content)
    root = CACHE / "ab-corpus" / digest.hexdigest()[:16]
    staging = None
    if not root.exists():
        root.parent.mkdir(parents=True, exist_ok=True)
        staging = Path(tempfile.mkdtemp(prefix=f".{root.name}-", dir=root.parent))
    corpus = []
    for index, (doc, content) in enumerate(zip(docs, contents)):
        entry = {"index": index, "name": doc.name, "source": str(doc), "bytes": len(content),
                 "sha256": hashlib.sha256(content).hexdigest(), "paths": {}}
        for copies in (1, 2):
            # One directory per document index keeps the file name (and so
            # the format detection) while two documents may share a name.
            for layout in range(layouts):
                relative = Path(layout_dir(layout)) / f"x{copies}" / str(index) / doc.name
                if staging:
                    target = staging / relative
                    target.parent.mkdir(parents=True, exist_ok=True)
                    if layout == 0:
                        target.write_bytes(content * copies)
                        first = target
                    else:
                        os.link(first, target)
                entry["paths"][(copies, layout)] = str(root / relative)
        corpus.append(entry)
    if staging:
        try:
            staging.rename(root)  # atomic: the corpus directory exists only when complete
        except OSError:
            shutil.rmtree(staging)  # a concurrent run wrote the same corpus first
    return root, corpus


def perf_run(binary: Path, args: list[str], cpu: int, timeout: float, aslr: bool,
             env: dict | None = None) -> dict:
    with tempfile.NamedTemporaryFile("r", suffix=".csv") as counters:
        # Address randomization moves user-mode instruction counts by about
        # 0.1 per cent between identical runs; with it off they agree to ~10 ppm.
        command = [*([] if aslr else ["setarch", "-R"]), "taskset", "-c", str(cpu), "perf", "stat", "-x,", "-o", counters.name,
                   "-e", EVENTS, "--", str(binary), *args]
        started = time.perf_counter_ns()
        result = subprocess.run(command, capture_output=True, timeout=timeout, env=env)
        wall_ns = time.perf_counter_ns() - started
        if result.returncode:
            raise SystemExit(f"{' '.join(command)} failed:\n{result.stderr.decode(errors='replace')}")
        row = {"wall_ms": wall_ns / 1e6, "sha256": hashlib.sha256(result.stdout).hexdigest(),
               "enabled": {}}
        for line in counters.read().splitlines():
            fields = line.split(",")
            if len(fields) < 5 or not fields[2]:
                continue
            event = fields[2].split(":")[0]
            if event not in EVENTS.split(","):
                continue
            if not fields[0] or fields[0].startswith("<"):
                raise SystemExit(f"counter {event} not counted: {line}")
            row[event] = int(float(fields[0]))
            row["enabled"][event] = float(fields[4]) if fields[4] else 100.0
        missing = set(EVENTS.split(",")) - set(row)
        if missing:
            raise SystemExit(f"missing counters {missing} from {' '.join(command)}")
        return row


def summarize(values: list[float]) -> dict | None:
    if not values:
        return None
    ordered = sorted(values)
    return {"median": statistics.median(ordered), "min": ordered[0], "max": ordered[-1], "n": len(ordered)}


def ratios(numerator: list[float], denominator: list[float]) -> dict | None:
    return summarize([a / b for a, b in zip(numerator, denominator) if b])


def run_print(args, arms, corpus, out) -> tuple[dict, list[float], float]:
    metrics = ["instructions", "cycles", "branches", "branch-misses", "page-faults", "wall_ms"]
    samples = {}  # (doc index, width, arm, copies) -> list of rows, index = round
    layouts = {}  # round -> corpus path layout
    loads = []
    enabled_min = 100.0

    def command(entry, width, copies, layout=0):
        return ["--print", "--width", str(width), entry["paths"][(copies, layout)]]

    env = dict(os.environ)
    env.pop("CLICOLOR_FORCE", None)
    if not args.uncolored:
        env["CLICOLOR_FORCE"] = "1"

    for entry in corpus:  # discarded warm-up: page cache, binary, fixture
        for width in args.widths:
            for arm in ARMS:
                for copies in (1, 2):
                    perf_run(arms[arm], command(entry, width, copies), args.cpu, args.timeout, args.aslr, env)
    with (out / "raw-print.jsonl").open("w") as raw:
        for round_index in range(args.rounds):
            order = ORDERS[round_index % len(ORDERS)]
            layout = layouts[round_index] = round_index % args.layouts
            loads.append(os.getloadavg()[0])
            for entry in corpus:
                for width in args.widths:
                    for arm in order:
                        for copies in (1, 2):
                            row = perf_run(arms[arm], command(entry, width, copies, layout),
                                           args.cpu, args.timeout, args.aslr, env)
                            enabled_min = min(enabled_min, *row["enabled"].values())
                            samples.setdefault((entry["index"], width, arm, copies), []).append(row)
                            raw.write(json.dumps({"round": round_index, "doc": entry["index"],
                                                  "source": entry["source"], "width": width,
                                                  "layout": layout, "arm": arm, "copies": copies,
                                                  **row}) + "\n")
            print(f"round {round_index + 1}/{args.rounds} order={','.join(order)} "
                  f"layout={layout} load1={loads[-1]:.2f}", file=sys.stderr)
    results = {}
    for entry in corpus:
        for width in args.widths:
            key = f"{entry['index']}:{entry['name']}@{width}"
            # The output shows the corpus path, so hashes are compared per
            # layout: every arm must print one output for each copies and layout.
            hashes = {arm: {(copies, layout): {row["sha256"] for round_index, row in
                                               enumerate(samples[(entry["index"], width, arm, copies)])
                                               if layouts[round_index] == layout}
                            for copies in (1, 2) for layout in sorted(set(layouts.values()))}
                      for arm in arms}
            parity = all(len({next(iter(hashes[arm][key])) for arm in arms}) == 1
                         and all(len(hashes[arm][key]) == 1 for arm in arms)
                         for key in hashes["control"])
            result = {"source": entry["source"], "width": width, "parity": parity,
                      "hashes": {arm: {f"{copies}@{layout}": sorted(values)
                                       for (copies, layout), values in by_key.items()}
                                 for arm, by_key in hashes.items()},
                      "per_copy": {}, "ratio": {}, "null": {}, "end_to_end_ratio": {}}
            for metric in metrics:
                delta = {arm: [two[metric] - one[metric] for one, two in
                               zip(samples[(entry["index"], width, arm, 1)],
                                   samples[(entry["index"], width, arm, 2)])] for arm in arms}
                result["per_copy"][metric] = {arm: summarize(values) for arm, values in delta.items()}
                result["ratio"][metric] = ratios(delta["candidate"], delta["control"])
                result["null"][metric] = ratios(delta["control-null"], delta["control"])
                result["end_to_end_ratio"][metric] = ratios(
                    [row[metric] for row in samples[(entry["index"], width, "candidate", 1)]],
                    [row[metric] for row in samples[(entry["index"], width, "control", 1)]])
            results[key] = result
    return results, loads, enabled_min


def run_scroll(args, out) -> dict:
    """Alternate the retained test executables through the ignored scroll harness.

    Frame times are wall clock and are read as medians with ranges. Cold cases
    depend on when the background syntax worker delivers, so only warm cases
    must agree on emitted output; every case must agree on the lines visited.
    """
    arms = {"control": args.control_tests.resolve(), "candidate": args.candidate_tests.resolve(),
            "control-null": args.control_tests.resolve()}
    env = {**os.environ, "OV_SCROLL_FILE": str(args.scroll_file.resolve()), "OV_SCROLL_SWEEP": "1",
           "OV_SCROLL_BUDGET": "report"}
    results = {}
    with (out / "raw-scroll.jsonl").open("w") as raw:
        for cols, rows in args.scroll_sizes:
            size_env = {**env, "OV_SCROLL_COLS": str(cols), "OV_SCROLL_ROWS": str(rows)}
            lines = {}
            failures = {arm: 0 for arm in arms}

            def scroll_run(arm):
                command = [*([] if args.aslr else ["setarch", "-R"]), "taskset", "-c", args.scroll_cpus,
                           str(arms[arm]), "source_scroll_harness", "--ignored", "--nocapture",
                           "--test-threads=1"]
                return subprocess.run(command, capture_output=True, text=True, env=size_env,
                                      timeout=args.timeout * 4)

            for arm in ARMS:  # discarded warm-up
                scroll_run(arm)
            for round_index in range(args.scroll_rounds):
                for arm in ORDERS[round_index % len(ORDERS)]:
                    result = scroll_run(arm)
                    failures[arm] += result.returncode != 0
                    for line in result.stderr.splitlines():
                        match = SCROLL_LINE.match(line)
                        if not match:
                            continue
                        fields = dict(part.split("=", 1) for part in line.split() if "=" in part)
                        case = f"{match[1]} {match[2]}"
                        lines.setdefault((case, arm), []).append(fields)
                        raw.write(json.dumps({"round": round_index, "size": f"{cols}x{rows}",
                                              "case": case, "arm": arm, **fields}) + "\n")
            for case in sorted({case for case, _ in lines}):
                by_arm = {arm: lines.get((case, arm), []) for arm in arms}
                everything = [x for values in by_arm.values() for x in values]
                checked = ("lines", "output_kib") if case.endswith("warm") else ("lines",)
                runs = {arm: len(values) for arm, values in by_arm.items()}
                row = {"runs": runs, "complete": all(runs.values()),
                       "parity": all(len({x[field] for x in everything}) == 1 for field in checked)}
                for name in ("p50", "p95", "max", "over_8ms"):
                    row[name] = {arm: summarize([int(x[name]) for x in values])
                                 for arm, values in by_arm.items()
                                 if values and all(name in x for x in values)}
                results[f"{cols}x{rows} {case}"] = row
            results[f"{cols}x{rows} failures"] = failures
            if not lines:
                results[f"{cols}x{rows} no output"] = {"complete": False, "parity": False}
    return results


def fmt_ratio(stats: dict | None) -> str:
    if stats is None:
        return "-"
    return f"{stats['median']:.5f} [{stats['min']:.5f}, {stats['max']:.5f}]"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("control", type=Path, help="retained control executable")
    parser.add_argument("candidate", type=Path, help="candidate executable")
    parser.add_argument("--doc", type=Path, action="append", dest="docs",
                        help="corpus document (repeatable; default: repository docs)")
    parser.add_argument("--synthetic-blocks", type=int, default=400,
                        help="source blocks in the generated Org file at size N (0 to skip)")
    parser.add_argument("--widths", type=lambda text: [int(x) for x in text.split(",")], default=[100, 54])
    parser.add_argument("--rounds", type=int, default=6,
                        help="measured rounds; six covers every arm order once")
    parser.add_argument("--layouts", type=int, default=6,
                        help="corpus path lengths the rounds rotate through (1: one path for every round)")
    parser.add_argument("--cpu", type=int, default=18, help="core for taskset -c")
    parser.add_argument("--timeout", type=float, default=120)
    parser.add_argument("--aslr", action="store_true", help="keep address randomization (default: setarch -R)")
    parser.add_argument("--label", default="ab")
    parser.add_argument("--out", type=Path, help="receipt directory (default under ~/.cache/org-view/ab)")
    parser.add_argument("--control-tests", type=Path, help="retained test executable of the control")
    parser.add_argument("--candidate-tests", type=Path, help="test executable of the candidate")
    parser.add_argument("--scroll-file", type=Path, default=REPO / "src/tui/source_view.rs")
    parser.add_argument("--scroll-sizes", default="100x30,54x30",
                        type=lambda text: [tuple(int(v) for v in size.split("x")) for size in text.split(",")])
    parser.add_argument("--scroll-rounds", type=int, default=6)
    parser.add_argument("--scroll-cpus", help="taskset -c list for scroll runs (default: --cpu); the "
                        "background syntax worker shares these cores with the UI thread")
    parser.add_argument("--uncolored", action="store_true",
                        help="measure plain --print output (default: CLICOLOR_FORCE=1, the coloured renderer)")
    parser.add_argument("--allow-diff", action="store_true",
                        help="exit 0 even when parity fails, an arm is missing, or a scroll run fails")
    args = parser.parse_args()
    if args.rounds < 3 or (args.control_tests and args.scroll_rounds < 3):
        parser.error("--rounds and --scroll-rounds must be at least 3 so the candidate takes every position")
    args.scroll_cpus = args.scroll_cpus or str(args.cpu)
    if bool(args.control_tests) != bool(args.candidate_tests):
        parser.error("--control-tests and --candidate-tests go together")

    stamp = dt.datetime.now().strftime("%Y%m%dT%H%M%S")
    out = args.out or CACHE / "ab" / f"{stamp}-{args.label}"
    out.mkdir(parents=True, exist_ok=True)
    docs = [REPO / doc for doc in DEFAULT_DOCS] if args.docs is None else [doc.resolve() for doc in args.docs]
    if args.layouts < 1:
        parser.error("--layouts must be at least 1")
    corpus_dir, corpus = prepare_corpus(docs, args.synthetic_blocks, out, args.layouts)
    arms = {"control": args.control.resolve(), "candidate": args.candidate.resolve(),
            "control-null": args.control.resolve()}

    load_start = os.getloadavg()
    print_results, loads, enabled_min = run_print(args, arms, corpus, out)
    scroll_results = run_scroll(args, out) if args.control_tests else None
    receipt = {
        "stamp": stamp,
        "label": args.label,
        "command": sys.argv,
        "print_color": not args.uncolored,
        "host": {"node": platform.node(), "kernel": platform.release(),
                 "perf_event_paranoid": Path("/proc/sys/kernel/perf_event_paranoid").read_text().strip(),
                 "cpu": args.cpu, "loadavg_start": load_start, "loadavg_end": os.getloadavg(),
                 "load1_per_round": loads},
        "arms": {"control": manifest_row(arms["control"]), "candidate": manifest_row(arms["candidate"])},
        "tests": ({"control": manifest_row(args.control_tests.resolve()),
                   "candidate": manifest_row(args.candidate_tests.resolve())} if args.control_tests else None),
        "events": EVENTS,
        "aslr": args.aslr,
        "enabled_min_percent": enabled_min,
        "rounds": args.rounds,
        "layouts": args.layouts,
        "corpus_dir": str(corpus_dir),
        "widths": args.widths,
        "corpus": [{key: value for key, value in entry.items() if key != "paths"} for entry in corpus],
        "print": print_results,
        "scroll": scroll_results,
    }
    (out / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n")

    lines = [
        f"receipt: {out / 'receipt.json'}",
        f"control:   {receipt['arms']['control']['rev']} {receipt['arms']['control'].get('dirty', '')} "
        f"sha256={receipt['arms']['control']['sha256_measured'][:16]}",
        f"candidate: {receipt['arms']['candidate']['rev']} {receipt['arms']['candidate'].get('dirty', '')} "
        f"sha256={receipt['arms']['candidate']['sha256_measured'][:16]}",
        f"rustc: {receipt['arms']['control'].get('rustc', '?')} / {receipt['arms']['candidate'].get('rustc', '?')}",
        f"cpu={args.cpu} rounds={args.rounds} layouts={args.layouts} perf_event_paranoid={receipt['host']['perf_event_paranoid']} "
        f"aslr={'on' if args.aslr else 'off'} enabled_min={enabled_min:.1f}% load1 per round={' '.join(f'{x:.2f}' for x in loads)}",
        "per-copy (2N - N) ratios, median [min, max] over rounds. Rounds rotate the corpus path",
        "length, which moves the heap layout: the null shares each round's path and cannot show",
        "that spread; the control's own per-copy count over rounds (last column) does:",
        f"{'document@width':<52} {'parity':<6} {'instr cand/ctl':<30} {'instr null':<30} {'cycles cand/ctl':<30} "
        f"{'Minstr/copy':>11}  {'ctl over rounds':<18}",
    ]
    for key, result in print_results.items():
        lines.append(
            f"{key:<52} {'ok' if result['parity'] else 'DIFF':<6} "
            f"{fmt_ratio(result['ratio']['instructions']):<30} {fmt_ratio(result['null']['instructions']):<30} "
            f"{fmt_ratio(result['ratio']['cycles']):<30} "
            + (f"{control['median'] / 1e6:>11.2f}  "
               f"[{control['min'] / control['median']:.5f}, {control['max'] / control['median']:.5f}]"
               if (control := result['per_copy']['instructions']['control']) else f"{'-':>11}"))
    if scroll_results:
        lines.append("source_scroll_harness frame_us medians over rounds, control / candidate / null:")
        for key, result in scroll_results.items():
            if key.endswith(("failures", "no output")):
                lines.append(f"{key}: {result}")
                continue
            cells = []
            for name in ("p50", "p95", "over_8ms"):
                stats = result[name]
                cells.append(f"{name} " + " / ".join(
                    f"{stats[arm]['median']:g}" if stats.get(arm) else "-" for arm in ARMS))
            status = "ok" if result["parity"] else "DIFF"
            if not result["complete"]:
                status += f" MISSING runs={result['runs']}"
            lines.append(f"{key:<24} {'  '.join(cells)}  parity {status}")
    summary = "\n".join(lines) + "\n"
    (out / "summary.txt").write_text(summary)
    print(summary)
    problems = [f"--print output differs between arms: {key}"
                for key, result in print_results.items() if not result["parity"]]
    for key, result in (scroll_results or {}).items():
        if key.endswith("failures"):
            problems += [f"scroll runs failed: {key} {result}"] if any(result.values()) else []
        elif key.endswith("no output"):
            problems.append(f"scroll produced no results: {key}")
        else:
            if not result["complete"]:
                problems.append(f"scroll arm missing: {key} runs={result['runs']}")
            if not result["parity"]:
                problems.append(f"scroll parity differs: {key}")
    for problem in problems:
        print(f"FAILED: {problem}", file=sys.stderr)
    return 0 if not problems or args.allow_diff else 1


if __name__ == "__main__":
    sys.exit(main())
