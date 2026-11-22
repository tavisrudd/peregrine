#!/usr/bin/env python3
"""Interleaved control/candidate comparison of two retained peregrine binaries.

Method (performance.org, "Measurement and acceptance"):

- three arms per round: control, candidate, and a second control run as the
  A/A null; rounds cycle through all six orders of the three arms, so the
  candidate runs first, second and third equally often over six rounds;
- one discarded warm-up run per arm and case before the measured rounds;
- every run is pinned to one core with ``taskset -c CPU``, runs with address
  randomization off (``setarch -R``; ``--aslr`` keeps it), and is counted with
  ``perf stat -x,`` on an event set that fits the PMU without multiplexing;
- every document is measured after a distinct real base document and compared
  with that base alone; the difference reduces fixed process startup cost;
- rounds rotate through corpus paths of different lengths (``--layouts``),
  because the input path changes the heap layout and with it the
  user instruction count of the same binary on the same content (by up to 1.6
  per cent on the synthetic Org file at 54 columns); the control and the
  null share a path within a round, while the
  candidate ratio's range over rounds shows the layout spread;
- ``--print`` output is hashed on every run; the arms must agree on every
  corpus path;
- print runs use ``--print --pretty`` with ``CLICOLOR_FORCE=1``, selecting
  decorated, coloured output even though stdout is a pipe; ``--uncolored``
  uses plain ``--print`` with the force variable removed. Older binaries
  without ``--pretty`` fail explicitly; no legacy policy is inferred and
  no fallback silently changes the workload;
- the load average is sampled every round, and the enabled fraction of every
  counter is recorded.

With ``--control-tests``/``--candidate-tests`` (test executables retained by
``scripts/retain-bin.sh --tests``) it also runs the ignored
``source_scroll_harness`` on the same three arms in the same rotation and
reports frame-time percentiles.

``--picker`` adds a PTY find-file run; ``--picker-only`` skips print/perf and
scroll workloads. It requires pyte, sends paced Down keys without waiting for
each response, and reports observed selection latency percentiles, previews
published during the run, and final preview latency. ``--picker-query`` also
types a query at the same pace and reports each observed query-prefix frame,
coalesced edits, and the final preview frame. Coalesced inputs have no latency
sample. Picker listing readiness starts immediately before ``M-x find-project-file`` after an
explicit source body is presented; it ends at the full-listing-plus-initial-
preview frame. ``source_ready_ms`` separately measures process launch to that
body frame. The control, candidate and A/A null use the same arm rotation.

``--startup-only`` separately compares startup's first terminal frame, first
input prompt and a small-fixture scan-ready frame at 100 and 54 columns. The
control's file-picker prompt and candidate's directory Search prompt are
different surfaces; the report records their timings without output-parity
claims. Six interleaved A/A rounds use the same arm rotation.

``--motion`` runs only the fixed interior cursor workloads in a private tmux
server: the UI thread's user instructions/key, A/A null, completed-result
latency p10/p50/p90/p99, and rows/frame from raw presentation transactions.
``--motion-instructions-only`` leaves latency distributions disabled for counter
validation. See docs/context/measurement.org for the workload and stop rules.

The run fails (exit 1) when output hashes or scroll parity differ between
arms, when any requested scroll record is incomplete, or when a scroll run
fails, or a picker run misses its final selection/preview, unless
``--allow-diff`` is given. Receipts, raw rows and the generated
optional explicitly generated synthetic document go to
``~/.cache/peregrine/ab/<stamp>-<label>/``; the corpus copies that runs read go to ``ab-corpus/<digest>/`` in the fixture directory
(``~/.cache/peregrine-fixtures``, or ``PERE_FIXTURE_CACHE``), written only when
missing and shared by every receipt of the same corpus (see ``prepare_corpus``).
"""

from __future__ import annotations

import argparse
import codecs
import csv
import datetime as dt
import hashlib
import io
import itertools
import json
import math
import os
import fcntl
from pathlib import Path
import platform
import pty
import re
import select
import shutil
import signal
import statistics
import struct
import subprocess
import sys
import tempfile
import termios
import time
import unittest

REPO = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO))
sys.path.insert(0, str(REPO / "scripts"))
from bench import source_heavy_fixture  # noqa: E402
import fixture_cache  # noqa: E402

CACHE = Path(os.environ.get("PERE_PERF_CACHE", Path.home() / ".cache/peregrine"))
KERNEL_EVENT = "instructions:k"
# The kernel instruction counter is a diagnostic only: perf refuses it when
# perf_event_paranoid is 2 (the default after a reboot), so it is requested
# only when a one-time probe of this host counts it.
EVENTS = f"instructions:u,{KERNEL_EVENT},cycles,branches,branch-misses,page-faults,minor-faults"
PRINT_COUNTER_POLICY = {"comparison": "instructions:u", "kernel_diagnostic": KERNEL_EVENT}
KERNEL_COUNTER_UNAVAILABLE = "unavailable"
_kernel_counter_probe: dict[str, bool] = {}


def kernel_counter_available() -> bool:
    """Probe once whether perf may count kernel instructions on this host."""
    if "available" not in _kernel_counter_probe:
        try:
            probe = subprocess.run(["perf", "stat", "-x,", "-e", KERNEL_EVENT, "--", "true"],
                                   capture_output=True, timeout=30)
            available = probe.returncode == 0 and counted_events(probe.stderr.decode(errors="replace")) == {KERNEL_EVENT}
        except (OSError, subprocess.SubprocessError):
            available = False
        _kernel_counter_probe["available"] = available
    return _kernel_counter_probe["available"]


def counter_rows(csv_text: str) -> dict[str, tuple[str, str]]:
    """Map each event in `perf stat -x,` output to its (count, enabled percent) fields."""
    rows = {}
    for line in csv_text.splitlines():
        fields = line.split(",")
        if len(fields) >= 5 and fields[2]:
            rows[fields[2]] = (fields[0], fields[4])
    return rows


def counted_events(csv_text: str) -> set[str]:
    """The events perf counted: a numeric count, not `<not counted>` or `<not supported>`."""
    return {event for event, (count, _) in counter_rows(csv_text).items()
            if count and not count.startswith("<")}


def perf_events() -> list[str]:
    """The counters this host can count: the gate counters plus the kernel diagnostic when allowed."""
    return [event for event in EVENTS.split(",") if event != KERNEL_EVENT or kernel_counter_available()]


def kernel_counter(available: bool):
    """Test helper: pin the kernel counter probe without running perf."""
    from unittest.mock import patch
    return patch(__name__ + ".kernel_counter_available", return_value=available)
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
SCROLL_RECORD = "PERE_SCROLL_V2 "
FRAME_END = b"\x1b[?2026l"
PICKER_START_KEYS = b"\x1bxfind-project-file\r"


def picker_observation(display: list[str], markers: list[str]) -> tuple[int, int, set[int], str] | None:
    """Read selection/query from the prompt, previews only from the body above it."""
    for row, text in enumerate(display):
        match = re.search(r"(\d+)/(\d+)\s+Find file\b(.*)$", text)
        if match:
            previews = {index for index, marker in enumerate(markers)
                        if any(marker in line for line in display[:row])}
            prompt = match[3]
            if prompt.endswith(":"):
                query = ""
            else:
                separator = prompt.rpartition(": ")
                if not separator[1]:
                    continue
                query = separator[2].rstrip()
            return int(match[1]), int(match[2]), previews, query
    return None


def picker_ready(frame: dict, selected: int, total: int, preview: int, query: str) -> bool:
    """Require one exact visible body marker for the expected settled selection."""
    return (frame["selected"] == selected and frame["total"] == total
            and frame["previews"] == [preview] and frame["query"] == query)


def picker_source_presented(display: list[str], marker: str) -> bool:
    """Require the explicit startup file's body before invoking find-project-file."""
    return (any(marker in line for line in display)
            and not any(re.search(r"\d+/\d+\s+Find file\b", line) for line in display))


def startup_prompt_surface(display: list[str]) -> str | None:
    text = "\n".join(display)
    if "Search:" in text:
        return "directory-search"
    if "Find file" in text:
        return "find-file"
    return None


def startup_scan_ready(display: list[str], names: list[str]) -> bool:
    return (startup_prompt_surface(display) is not None
            and all(any(name in line for line in display) for name in names))


def percentiles(values: list[float]) -> dict | None:
    """Nearest-rank percentiles; never turn missing observations into zero latency."""
    if not values:
        return None
    ordered = sorted(values)
    return {f"p{p}": ordered[max(0, (len(ordered) * p + 99) // 100 - 1)]
            for p in (50, 95, 99)} | {"max": ordered[-1], "n": len(ordered)}


def staged_fixture(layout: Path, build) -> Path:
    """Build `layout/f` once in a staging directory and publish it atomically."""
    root = layout / "f"
    if not root.exists():
        layout.parent.mkdir(parents=True, exist_ok=True)
        staging = Path(tempfile.mkdtemp(prefix=f".{layout.name}-", dir=layout.parent))
        try:
            staging_root = staging / "f"
            staging_root.mkdir()
            build(staging_root)
            try:
                staging.rename(layout)
            except OSError:
                if not root.is_dir():
                    raise
        finally:
            if staging.exists():
                shutil.rmtree(staging)
    return root


def prepare_typing_tree(paths: list[str]) -> Path:
    """Empty files at these relative paths, under a README.md that opens `x d` there."""
    digest = hashlib.sha256("typing-v1\0".encode() + "\0".join(paths).encode()).hexdigest()

    def build(staging_root: Path) -> None:
        (staging_root / "README.md").write_text("# Typing tree\n")
        for relative in paths:
            path = staging_root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.touch()
    return staged_fixture(fixture_cache.root() / "typing-tree" / digest[:16], build)


def prepare_content_tree(root: Path, rev: str) -> tuple[Path, str, str]:
    """The committed tree at `root` in `rev`, checked out once under its tree id.

    Content queries read file bodies, so the content class types in this copy
    rather than the live checkout: edits, new files and later commits there do
    not change its match counts. The same tree is reused by every later run.
    """
    def git(*argv: str) -> str:
        return subprocess.run(["git", "-C", str(root), *argv], capture_output=True, check=True,
                              text=True).stdout.strip()
    commit = git("rev-parse", "--verify", f"{rev}^{{commit}}")
    tree = git("rev-parse", "--verify", f"{commit}:{git('rev-parse', '--show-prefix')}")

    def build(staging_root: Path) -> None:
        # Archived from the top level: in a subdirectory, git archive would
        # look for that subdirectory again inside the tree.
        archive = subprocess.Popen(["git", "-C", git("rev-parse", "--show-toplevel"), "archive",
                                    "--format=tar", tree],
                                   stdout=subprocess.PIPE)
        subprocess.run(["tar", "-x", "-C", str(staging_root)], stdin=archive.stdout, check=True)
        archive.stdout.close()
        if archive.wait():
            raise RuntimeError(f"git archive {tree} failed in {root}")
    return staged_fixture(fixture_cache.root() / "typing-content" / tree[:16], build), commit, tree


def prepare_picker_corpus() -> tuple[Path, str, list[Path], list[str]]:
    """Use the pinned notes archive and the real titles of its first choices."""
    root, _, tree = prepare_content_tree(REPO / "notes", fixture_cache.REV)
    if tree != "81341b0dd2debacef4a30a8b3e352036e15332d9":
        raise ValueError("pinned notes tree mismatch")
    entries = subprocess.run(["git", "-C", str(REPO), "ls-tree", "-rz", "--full-tree", tree],
                             check=True, capture_output=True).stdout
    archived = []
    for entry in entries.split(b"\0"):
        if not entry:
            continue
        metadata, name = entry.split(b"\t", 1)
        mode, kind, expected = metadata.decode().split()
        cached = root / os.fsdecode(name)
        if kind != "blob":
            continue
        if mode == "120000":
            if not cached.is_symlink():
                raise ValueError(f"cached picker link mismatch: {cached}")
            data = os.fsencode(os.readlink(cached))
        else:
            if not cached.is_file() or cached.is_symlink():
                raise ValueError(f"cached picker file mismatch: {cached}")
            data = cached.read_bytes()
        blob = hashlib.sha1(b"blob " + str(len(data)).encode() + b"\0" + data).hexdigest()
        if blob != expected:
            raise ValueError(f"cached picker file mismatch: {cached}")
        archived.append(cached)
    source = root / "file-picker-regression-2026-09-28.md"
    files = [source, *sorted(path for path in archived
                            if path.is_file() and path.suffix in (".org", ".md", ".py", ".patch")
                            and path != source)]
    markers = ["File picker long-list experiment"]
    for path in files[1:]:
        match = re.search(r"(?im)^#\+title:\s*(.+)$", path.read_text())
        markers.append(match.group(1)[:18] if match else "")
    return root, tree, files, markers


def picker_run(args, binary: Path, root: Path, size: tuple[int, int], capture: Path, env: dict) -> dict:
    """Send paced navigation and optional query keys, replaying complete PTY frames.

    Frame arrival is the observer's timestamp, not the viewer's event timestamp.
    A coalesced selection has no sample; it is counted separately. Only a body
    marker proves that a preview was published, not a filename in the menu. Query
    latency ends at the first complete frame displaying each exact query prefix.
    """
    import pyte  # optional: only the picker mode requires a terminal emulator

    cols, rows = size
    screen = pyte.Screen(cols, rows)
    stream = pyte.Stream(screen)
    decoder = codecs.getincrementaldecoder("utf-8")("replace")
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    def child_terminal():
        os.setsid()
        fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

    source = args.picker_sources[0]
    command = [*([] if args.aslr else ["setarch", "-R"]), "taskset", "-c", str(args.cpu),
               "choom", "-n", "1000", "--", str(binary), "--tui", str(source)]
    spawned_ns = time.perf_counter_ns()
    try:
        process = subprocess.Popen(command, stdin=slave, stdout=slave, stderr=slave,
                                   env={**env, "TERM": "xterm-256color"},
                                   preexec_fn=child_terminal)
    except BaseException:
        os.close(master)
        raise
    finally:
        os.close(slave)
    pending = bytearray()
    sent = []
    query_sent = []
    query_latencies = []
    query_observed = set()
    observations = []
    deadline = time.monotonic() + args.timeout

    def read_frames(wait: float):
        if time.monotonic() >= deadline:
            raise TimeoutError("picker did not reach its expected selection and preview")
        if not select.select([master], [], [], max(0, min(wait, deadline - time.monotonic())))[0]:
            return []
        chunk = os.read(master, 1 << 20)
        if not chunk:
            raise RuntimeError("picker closed its terminal")
        terminal.write(chunk)
        pending.extend(chunk)
        frames = []
        while (end := pending.find(FRAME_END)) >= 0:
            end += len(FRAME_END)
            stream.feed(decoder.decode(bytes(pending[:end])))
            del pending[:end]
            observed = picker_observation(screen.display, args.picker_markers)
            if observed:
                frame = {"at_ns": time.perf_counter_ns(), "selected": observed[0],
                         "total": observed[1], "previews": sorted(observed[2]),
                         "query": observed[3]}
                observations.append(frame)
                frames.append(frame)
                for index, sent_at in enumerate(query_sent):
                    if (index not in query_observed
                            and frame["query"] == args.picker_query[:index + 1]):
                        query_latencies.append((frame["at_ns"] - sent_at) / 1e6)
                        query_observed.add(index)
        return frames

    try:
        with capture.open("wb") as terminal:
            while not picker_source_presented(screen.display, args.picker_markers[0]):
                read_frames(.1)
            source_ready_ns = time.perf_counter_ns()
            picker_started_ns = time.perf_counter_ns()
            os.write(master, PICKER_START_KEYS)
            while not any(picker_ready(frame, 1, args.picker_files, 0, "")
                          for frame in read_frames(.1)):
                pass
            initial_ready = next(frame for frame in observations
                                 if picker_ready(frame, 1, args.picker_files, 0, ""))
            # Scheduling advances from the actual send, avoiding catch-up bursts
            # when the observer or shared host was delayed.
            for _ in range(args.picker_keys):
                sent.append(time.perf_counter_ns())
                os.write(master, b"\x1b[B")
                until = time.monotonic() + args.picker_interval_ms / 1000
                while time.monotonic() < until:
                    read_frames(until - time.monotonic())
            while not any(picker_ready(frame, args.picker_keys + 1, args.picker_files,
                                       args.picker_keys, "") for frame in observations):
                read_frames(.1)
            for character in args.picker_query:
                query_sent.append(time.perf_counter_ns())
                os.write(master, character.encode("utf-8"))
                until = time.monotonic() + args.picker_interval_ms / 1000
                while time.monotonic() < until:
                    read_frames(until - time.monotonic())
            if args.picker_query:
                def query_ready(frame):
                    return (picker_ready(frame, 1, args.picker_files, 0, args.picker_query)
                            and frame["at_ns"] >= query_sent[-1])

                try:
                    while not any(frame["query"] == args.picker_query
                                  and frame["at_ns"] >= query_sent[-1] for frame in observations):
                        read_frames(.1)
                    prompt = next(frame for frame in reversed(observations)
                                  if frame["query"] == args.picker_query
                                  and frame["at_ns"] >= query_sent[-1])
                    if prompt["total"] != args.picker_files or prompt["selected"] != 1:
                        raise RuntimeError(
                            f"--picker-query {args.picker_query!r} must match all "
                            f"{args.picker_files} files and select item 1; observed "
                            f"total={prompt['total']} selected={prompt['selected']}")
                    while not any(query_ready(frame) for frame in observations):
                        read_frames(.1)
                except TimeoutError as error:
                    latest = next((frame for frame in reversed(observations)
                                   if frame["query"] == args.picker_query), None)
                    detail = (f"total={latest['total']} selected={latest['selected']} "
                              f"previews={latest['previews']}"
                              if latest else "no complete prompt frame")
                    raise RuntimeError(
                        f"--picker-query {args.picker_query!r} must match all "
                        f"{args.picker_files} files and land on preview marker 0; {detail}") from error
        first_selection = {}
        previews_during = set()
        for frame in observations:
            index = frame["selected"] - 2
            if 0 <= index < len(sent) and frame["at_ns"] >= sent[index]:
                first_selection.setdefault(index, (frame["at_ns"] - sent[index]) / 1e6)
            if sent[0] <= frame["at_ns"] <= sent[-1]:
                previews_during.update(frame["previews"])
        previews_during.discard(0)
        landed = next(frame["at_ns"] for frame in observations
                      if picker_ready(frame, args.picker_keys + 1, args.picker_files,
                                      args.picker_keys, "") and frame["at_ns"] >= sent[-1])
        query_landed = next((frame["at_ns"] for frame in observations
                             if args.picker_query
                             and picker_ready(frame, 1, args.picker_files, 0, args.picker_query)
                             and frame["at_ns"] >= query_sent[-1]), None)
        return {"command": command, "sent_ns": sent, "query_sent_ns": query_sent,
                "frames": observations,
                "key_latency_ms": list(first_selection.values()),
                "keys_sent": len(sent), "selections_observed": len(first_selection),
                "coalesced_selections": len(sent) - len(first_selection),
                "previews_during_run": sorted(previews_during),
                "final_selection": args.picker_keys + 1, "final_preview": args.picker_keys,
                "final_preview_ms": (landed - sent[-1]) / 1e6,
                "source_ready_ms": (source_ready_ns - spawned_ns) / 1e6,
                "listing_ready_ms": (initial_ready["at_ns"] - picker_started_ns) / 1e6,
                "query_latency_ms": query_latencies,
                "query_edits": len(query_sent),
                "coalesced_query_edits": len(query_sent) - len(query_observed),
                "query_final_preview_ms": ((query_landed - query_sent[-1]) / 1e6
                                            if query_landed is not None else None)}
    finally:
        try:
            os.killpg(process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait()
        os.close(master)


def startup_run(args, binary: Path, root: Path, names: list[str],
                size: tuple[int, int], env: dict, label: str) -> dict:
    """Measure no-argument prompt and small-fixture listing arrival, without parity assumptions."""
    import pyte

    cols, rows = size
    screen = pyte.Screen(cols, rows)
    stream = pyte.Stream(screen)
    decoder = codecs.getincrementaldecoder("utf-8")("replace")
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    def child_terminal():
        os.setsid()
        fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

    command = [*([] if args.aslr else ["setarch", "-R"]), "taskset", "-c", str(args.cpu),
               "choom", "-n", "1000", "--", str(binary), "--tui"]
    started_ns = time.perf_counter_ns()
    try:
        process = subprocess.Popen(command, stdin=slave, stdout=slave, stderr=slave,
                                   cwd=root, env={**env, "TERM": "xterm-256color"},
                                   preexec_fn=child_terminal)
    except BaseException:
        os.close(master)
        raise
    finally:
        os.close(slave)

    pending = bytearray()
    deadline = time.monotonic() + args.timeout
    first_frame_ns = None
    prompt_ns = None
    scan_ns = None
    surface = None
    last_text = ""
    try:
        while scan_ns is None:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(
                    f"startup {label} {cols}x{rows} did not show its prompt and all fixture files\n"
                    + last_text)
            if not select.select([master], [], [], min(.1, remaining))[0]:
                continue
            chunk = os.read(master, 1 << 20)
            if not chunk:
                raise RuntimeError(f"startup {label} closed its terminal before scan readiness\n{last_text}")
            pending.extend(chunk)
            while (end := pending.find(FRAME_END)) >= 0:
                end += len(FRAME_END)
                stream.feed(decoder.decode(bytes(pending[:end])))
                del pending[:end]
                now = time.perf_counter_ns()
                display = list(screen.display)
                last_text = "\n".join(display)
                if first_frame_ns is None:
                    first_frame_ns = now
                current_surface = startup_prompt_surface(display)
                if current_surface and prompt_ns is None:
                    surface = current_surface
                    prompt_ns = now
                if startup_scan_ready(display, names):
                    if prompt_ns is None:
                        raise RuntimeError(f"startup {label} listed entries before an input prompt")
                    scan_ns = now
                    break
        return {"command": command, "surface": surface,
                "first_frame_ms": (first_frame_ns - started_ns) / 1e6,
                "prompt_ready_ms": (prompt_ns - started_ns) / 1e6,
                "scan_ready_ms": (scan_ns - started_ns) / 1e6}
    finally:
        try:
            os.killpg(process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait()
        os.close(master)


def run_startup_comparison(args, arms: dict[str, Path], out: Path, env: dict) -> dict:
    fixture = Path(tempfile.mkdtemp(prefix="startup-corpus-", dir=CACHE))
    project = fixture / "project"
    project.mkdir()
    (project / ".git").mkdir()
    paths = DEFAULT_DOCS[:4]
    names = [Path(path).name for path in paths]
    for path, name in zip(paths, names):
        source = fixture_cache.pinned(fixture_cache.REV, path, fixture_cache.FILES[path])
        shutil.copyfile(source, project / name)
    results = {}
    try:
        with (out / "raw-startup.jsonl").open("w") as raw:
            for size in ((100, 30), (54, 30)):
                key = f"{size[0]}x{size[1]}"
                samples = {arm: [] for arm in ARMS}
                failures = []
                load_samples = []
                for round_index in range(-1, args.rounds):
                    order = ARMS if round_index < 0 else ORDERS[round_index % len(ORDERS)]
                    load_samples.append(os.getloadavg()[0])
                    for arm in order:
                        try:
                            row = startup_run(args, arms[arm], project, names, size, env,
                                             f"{arm} round {round_index}")
                        except (OSError, RuntimeError, TimeoutError) as error:
                            failures.append({"round": round_index, "arm": arm, "error": str(error)})
                            row = {"error": str(error)}
                        raw.write(json.dumps({"round": round_index, "size": key,
                                              "arm": arm, **row}) + "\n")
                        raw.flush()
                        if round_index >= 0 and "error" not in row:
                            samples[arm].append({"round": round_index, **row})
                    print(f"startup {key} round {round_index + 1}/{args.rounds} "
                          f"order={','.join(order)} load1={load_samples[-1]:.2f}", file=sys.stderr)
                comparisons = {}
                if not failures:
                    for metric in ("first_frame_ms", "prompt_ready_ms", "scan_ready_ms"):
                        by_round = {arm: {row["round"]: row[metric]
                                          for row in rows} for arm, rows in samples.items()}
                        paired = sorted(set(by_round["control"]) & set(by_round["candidate"])
                                        & set(by_round["control-null"]))
                        comparisons[metric] = {
                            "candidate_over_control": ratios(
                                [by_round["candidate"][i] for i in paired],
                                [by_round["control"][i] for i in paired]),
                            "null_over_control": ratios(
                                [by_round["control-null"][i] for i in paired],
                                [by_round["control"][i] for i in paired]),
                        }
                results[key] = {
                    "complete": not failures and all(len(rows) == args.rounds
                                                       for rows in samples.values()),
                    "failures": failures,
                    "load1_per_round": load_samples,
                    "comparison": comparisons,
                    "arms": {arm: {
                        "surfaces": sorted({row["surface"] for row in rows}),
                        **{metric: percentiles([row[metric] for row in rows])
                           for metric in ("first_frame_ms", "prompt_ready_ms", "scan_ready_ms")},
                    } for arm, rows in samples.items()},
                }
    finally:
        shutil.rmtree(fixture)
    return {"fixture_names": names, "fixture_entries": len(names),
            "readiness": "all four fixture filenames visible in a complete PTY frame",
            "sizes": results}


def run_picker(args, arms, out, env) -> dict:
    root, digest, sources, markers = prepare_picker_corpus()
    args.picker_files = len(sources)
    args.picker_sources, args.picker_markers = sources, markers[:args.picker_keys + 1]
    if args.picker_keys >= args.picker_files or any(not marker for marker in args.picker_markers):
        raise ValueError("pinned picker selections need distinct visible titles")
    if len(set(args.picker_markers)) != len(args.picker_markers):
        raise ValueError("pinned picker preview titles are not unique")
    results = {}
    with (out / "raw-picker.jsonl").open("w") as raw:
        for size in args.picker_sizes:
            key = f"{size[0]}x{size[1]}"
            samples = {arm: [] for arm in ARMS}
            failures = []
            loads = []
            for round_index in range(-1, args.rounds):
                order = ARMS if round_index < 0 else ORDERS[round_index % len(ORDERS)]
                loads.append(os.getloadavg()[0])
                for arm in order:
                    capture = out / f"picker-{key}-{round_index}-{arm}.ansi"
                    try:
                        row = picker_run(args, arms[arm], root, size, capture, env)
                    except (OSError, RuntimeError, TimeoutError) as error:
                        failures.append({"round": round_index, "arm": arm, "error": str(error)})
                        row = {"error": str(error)}
                    raw.write(json.dumps({"round": round_index, "size": key, "arm": arm,
                                          "capture": str(capture), **row}) + "\n")
                    raw.flush()
                    if round_index >= 0 and "error" not in row:
                        samples[arm].append(row)
                print(f"picker {key} round {round_index + 1}/{args.rounds} "
                      f"order={','.join(order)} load1={loads[-1]:.2f}", file=sys.stderr)
            if args.picker_query:
                for arm, values in samples.items():
                    for round_index, row in enumerate(values):
                        if not row["query_latency_ms"] or row["query_final_preview_ms"] is None:
                            failures.append({"round": round_index, "arm": arm,
                                             "error": "query measurement has no complete prefix or final preview frame"})
            compared = {}
            metrics = ["key_latency_p95_ms", "final_preview_ms", "listing_ready_ms"]
            if args.picker_query:
                metrics.extend(("query_latency_p95_ms", "query_final_preview_ms"))
            if not failures:
                for metric in metrics:
                    by_arm = {}
                    for arm, values in samples.items():
                        by_arm[arm] = []
                        for row in values:
                            if metric == "key_latency_p95_ms":
                                by_arm[arm].append(percentiles(row["key_latency_ms"])["p95"])
                            elif metric == "query_latency_p95_ms":
                                query_latency = percentiles(row["query_latency_ms"])
                                by_arm[arm].append(query_latency["p95"] if query_latency else None)
                            else:
                                by_arm[arm].append(row[metric])
                    # Failed runs can shift list indices; never compare unpaired rounds.
                    compared[metric] = {"ratio": ratios(by_arm["candidate"], by_arm["control"]),
                                        "null": ratios(by_arm["control-null"], by_arm["control"])}
            results[key] = {"complete": not failures and all(len(v) == args.rounds for v in samples.values()),
                            "failures": failures, "load1_per_round": loads,
                            "comparison": compared,
                            "arms": {arm: {
                                "key_latency_ms": percentiles([latency for row in values
                                                               for latency in row["key_latency_ms"]]),
                                "final_preview_ms": percentiles([row["final_preview_ms"] for row in values]),
                                "source_ready_ms": percentiles([row["source_ready_ms"] for row in values]),
                                "listing_ready_ms": percentiles([row["listing_ready_ms"] for row in values]),
                                "query_latency_ms": percentiles([latency for row in values
                                                                  for latency in row["query_latency_ms"]]),
                                "coalesced_query_edits": summarize([row["coalesced_query_edits"]
                                                                     for row in values]),
                                "query_final_preview_ms": percentiles([row["query_final_preview_ms"]
                                                                        for row in values
                                                                        if row["query_final_preview_ms"] is not None]),
                                "previews_during_run": summarize([len(row["previews_during_run"]) for row in values]),
                                "coalesced_selections": summarize([row["coalesced_selections"] for row in values]),
                            } for arm, values in samples.items()}}
    return {"corpus_dir": str(root), "git_tree": digest,
            "files": args.picker_files, "revision": fixture_cache.REV, "keys": args.picker_keys,
            "interval_ms": args.picker_interval_ms, "query": args.picker_query, "sizes": results}


# Directory-search typing: each session opens `x d` in a controller session,
# fences detached discovery with one probe query, types an unmeasured prefix
# and then the measured keys. Each key waits for the frame barrier, so its
# installed result, not only its prompt, precedes the next key. The counter
# follows every thread and child of the viewer, enabled only around the
# measured keys.
TYPING_OPEN = [("xd", 1, 0), ("e", 1, 0), ("\x7f", 1, 0)]
TYPING_CLASSES = {
    # The opening ends at an empty query with the root focused; the first key
    # moves the selection to a file and adds its preview.
    "first": ([], list("p")),
    "append": (list("p"), list("rodu")),
    "backspace": (list("produ"), ["\x7f"]),
    "content": (list("#per"), list("mi")),
}
# Extra barriers, each after a 20 ms observation, around the measured keys.
DRAIN_BARRIERS = 15
SEARCH_COUNT = re.compile(r"Search:(.*?)\s{2,}([\d,]+) matches")


def typing_runs(name: str) -> tuple[list, range]:
    """The session's runs and the indices of its measured keys."""
    prefix, measured = TYPING_CLASSES[name]
    runs = [*TYPING_OPEN, *((key, 1, 0) for key in prefix + measured)]
    return runs, range(len(runs) - len(measured), len(runs))


def search_count(display: list[str]) -> tuple[str, int] | None:
    for text in reversed(display):
        match = SEARCH_COUNT.search(text)
        if match:
            return match[1].strip(), int(match[2].replace(",", ""))
    return None


def children(pid: int) -> list[int]:
    return [int(child) for task in Path(f"/proc/{pid}/task").iterdir()
            for child in (task / "children").read_text().split()]


def typing_session(args, binary: Path, root: Path, name: str, size: tuple[int, int],
                   env: dict, counts: Path) -> dict:
    """One measured session: per-key results and the enabled instruction count."""
    import pyte
    import frame_check
    from scripts.bench_motion import counter_value, perf_control

    runs, measured = typing_runs(name)
    # `x d` opens at the opened file's project root, or its directory.
    readme = root / "README.md"
    if not readme.is_file():
        raise RuntimeError(f"typing root needs a README.md to open: {root}")
    screen = pyte.Screen(*size)
    stream = pyte.ByteStream(screen)
    seen = [0]
    probes = [0]
    drains = [0]
    results = []
    control_read, control_write = os.pipe()
    ack_read, ack_write = os.pipe()
    perf = [*([] if args.aslr else ["setarch", "-R"]), "taskset", "-c", str(args.cpu),
            "perf", "stat", "-x,", "-e", "instructions:u", "--delay=-1",
            "--control", f"fd:{control_read},{ack_write}", "-o", str(counts), "--"]
    # perf reports each control command on its standard error, which would
    # otherwise write into the viewer's terminal; the viewer draws on stdout.
    launch = ["sh", "-c", 'exec 2>/dev/null; exec "$@"', "sh", *perf]

    def before_run(index):
        if index == measured.start:
            perf_control(control_write, ack_read, "enable")

    def after_barrier(index, output):
        stream.feed(output[seen[0]:])
        seen[0] = len(output)
        observed = search_count(screen.display)
        # Match counts appear only once discovery is complete.
        if index == 1 and observed is None:
            probes[0] += 1
            if probes[0] > 1000:
                raise RuntimeError("directory discovery did not complete")
            return True
        # Detached follow-up work (preview highlighting, metadata) outside the
        # barrier drains in fixed observation windows: before the counter
        # starts, and before it stops, so it lands inside its own key.
        if index in (measured.start - 1, measured.stop - 1) and drains[0] < DRAIN_BARRIERS:
            drains[0] += 1
            return True
        drains[0] = 0
        if index >= 3:
            results.append(observed)
        if index == measured.stop - 1:
            perf_control(control_write, ack_read, "disable")
            # perf writes its count when its workload exits, not on SIGTERM.
            for counter in children(os.getpid()):
                for viewer in children(counter):
                    os.kill(viewer, signal.SIGTERM)
                deadline = time.monotonic() + 10
                while Path(f"/proc/{counter}/stat").read_text().split(") ", 1)[1][0] != "Z":
                    if time.monotonic() > deadline:
                        raise RuntimeError("counter did not finish after the viewer exited")
                    time.sleep(.01)
        return False

    try:
        frame_check.capture(binary, readme, size[0], size[1], runs,
                            env_override={key: env.get(key) for key in
                                          ("PERE_FACES", "XDG_CONFIG_HOME", "XDG_STATE_HOME")},
                            launch=launch, pass_fds=(control_read, ack_write),
                            local_resource=True, before_run=before_run,
                            after_barrier=after_barrier)
    finally:
        for fd in (control_read, control_write, ack_read, ack_write):
            os.close(fd)
    if any(result is None for result in results):
        raise RuntimeError(f"a typed query showed no match count: {results}")
    return {"queries": results, "instructions": counter_value(counts.read_text())}


def run_picker_typing(args, arms: dict[str, Path], out: Path, env: dict) -> dict:
    """Interleaved arms per root and keystroke class; parity on every key's result."""
    roots = [Path(root).resolve() for root in args.picker_typing]
    if args.picker_typing_tree:
        source, _, count = args.picker_typing_tree.rpartition(":")
        listed = subprocess.run(["rg", "--files", "--sort", "path", source], capture_output=True,
                                check=True, text=True).stdout.splitlines()
        prefix = str(Path(source)) + "/"
        paths = [path.removeprefix(prefix) for path in listed[:int(count)]]
        roots.append(prepare_typing_tree(paths))
    # The content class runs once, at a frozen copy of the first root's
    # committed tree (the empty-file tree when no root is given): the large
    # tree's bounded listing makes each content key a full read.
    names = [name for name in TYPING_CLASSES
             if not args.picker_typing_class or name in args.picker_typing_class]
    cases_to_run = [(root, name) for root in roots for name in names if name != "content"]
    content = None
    if "content" in names and args.picker_typing:
        content_root, commit, tree = prepare_content_tree(roots[0], args.picker_typing_content_rev)
        content = {"source": str(roots[0]), "rev": args.picker_typing_content_rev,
                   "commit": commit, "tree": tree, "root": str(content_root)}
        cases_to_run.append((content_root, "content"))
    elif "content" in names:
        cases_to_run.append((roots[0], "content"))
    size = args.picker_sizes[0]
    state = out / "state"
    env = {**env, "XDG_CONFIG_HOME": str(state / "config"), "XDG_STATE_HOME": str(state / "state")}
    cases = {}
    with (out / "raw-typing.jsonl").open("w") as raw:
        for root, name in cases_to_run:
            key = f"{root}:{name}"
            samples = {arm: [] for arm in ARMS}
            failures = []
            for round_index in range(args.rounds):
                for arm in ORDERS[round_index % len(ORDERS)]:
                    try:
                        row = typing_session(args, arms[arm], root, name, size, env,
                                             out / f"typing-{arm}.csv")
                    except (OSError, RuntimeError, AssertionError, EOFError) as error:
                        failures.append({"round": round_index, "arm": arm, "error": str(error)})
                        row = {"error": str(error)}
                    row.update(case=key, round=round_index, arm=arm, load1=os.getloadavg()[0])
                    raw.write(json.dumps(row) + "\n")
                    raw.flush()
                    if "error" not in row:
                        samples[arm].append(row)
                print(f"typing {key} round {round_index + 1}/{args.rounds}", file=sys.stderr)
            queries = {json.dumps(row["queries"]) for rows in samples.values() for row in rows}
            keys = len(TYPING_CLASSES[name][1])
            per_key = {arm: [row["instructions"] / keys for row in rows]
                       for arm, rows in samples.items()}
            cases[key] = {
                "complete": not failures and len(queries) == 1
                and all(len(rows) == args.rounds for rows in samples.values()),
                "parity": len(queries) == 1, "queries": sorted(queries), "failures": failures,
                "measured_keys": keys,
                "instructions_per_key": {arm: summarize(values) for arm, values in per_key.items()},
                "candidate_vs_control": ratios(per_key["candidate"], per_key["control"]),
                "null_vs_control": ratios(per_key["control-null"], per_key["control"]),
            }
    return {"size": f"{size[0]}x{size[1]}", "cpu": args.cpu, "counter":
            "instructions:u over the viewer process tree, enabled only during measured keys",
            "content_root": content, "cases": cases}


class PickerTests(unittest.TestCase):
    def test_typing_sessions_measure_only_their_class_keys(self):
        runs, measured = typing_runs("append")
        self.assertEqual([runs[index][0] for index in measured], list("rodu"))
        self.assertEqual(runs[:len(TYPING_OPEN)], TYPING_OPEN)
        runs, measured = typing_runs("first")
        self.assertEqual([runs[index][0] for index in measured], ["p"])
        self.assertEqual(measured.start, len(TYPING_OPEN))
        runs, measured = typing_runs("backspace")
        self.assertEqual([runs[index][0] for index in measured], ["\x7f"])
        self.assertEqual("".join(runs[index][0] for index in range(3, measured.start)), "produ")

    def test_search_count_reads_the_prompt_and_limited_scans(self):
        self.assertEqual(search_count(["x", "Search: pr          118 matches   "]), ("pr", 118))
        self.assertEqual(search_count(["Search: #per    1,949 matches · limited scan"]),
                         ("#per", 1949))
        self.assertIsNone(search_count(["Search:      "]))

    def test_typing_tree_is_stable_for_one_listing(self):
        from unittest.mock import patch

        CACHE.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=CACHE) as directory, \
                patch.object(fixture_cache, "root", return_value=Path(directory)):
            first = prepare_typing_tree(["a/produce.rs", "b.md"])
            self.assertEqual(prepare_typing_tree(["a/produce.rs", "b.md"]), first)
            self.assertTrue((first / "README.md").is_file())
            self.assertTrue((first / "a/produce.rs").is_file())
            self.assertNotEqual(prepare_typing_tree(["b.md"]), first)

    def test_content_tree_ignores_checkout_changes(self):
        from unittest.mock import patch

        CACHE.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=CACHE) as directory, \
                patch.object(fixture_cache, "root", return_value=Path(directory) / "fixtures"):
            checkout = Path(directory) / "checkout"
            (checkout / "sub").mkdir(parents=True)
            (checkout / "sub/README.md").write_text("# permit\n")
            (checkout / "top.org").write_text("permission\n")

            def git(*argv):
                subprocess.run(["git", "-C", str(checkout), "-c", "user.name=t",
                                "-c", "user.email=t@t", "-c", "commit.gpgsign=false", *argv],
                               check=True, capture_output=True)
            git("init", "-q")
            git("add", ".")
            git("commit", "-qm", "one")
            first, commit, _ = prepare_content_tree(checkout / "sub", "HEAD")
            self.assertEqual(sorted(path.name for path in first.iterdir()), ["README.md"])
            # Edits and untracked files in the checkout leave the copy and its
            # path alone; a new commit at the same tree reuses it.
            (checkout / "sub/README.md").write_text("# changed\n")
            (checkout / "sub/new.org").write_text("permi\n")
            git("commit", "-qm", "two", "--allow-empty")
            again, second, _ = prepare_content_tree(checkout / "sub", "HEAD")
            self.assertEqual(again, first)
            self.assertNotEqual(second, commit)
            self.assertEqual((again / "README.md").read_text(), "# permit\n")
            self.assertFalse((again / "new.org").exists())
            git("add", ".")
            git("commit", "-qm", "three")
            self.assertNotEqual(prepare_content_tree(checkout / "sub", "HEAD")[0], first)
            self.assertEqual(prepare_content_tree(checkout / "sub", commit)[0], first)

    def test_picker_corpus_uses_real_pinned_tree(self):
        root, digest, files, markers = prepare_picker_corpus()
        self.assertEqual(root.name, "f")
        self.assertEqual(digest, "81341b0dd2debacef4a30a8b3e352036e15332d9")
        self.assertEqual(len(files), 1474)
        self.assertEqual(files[0].name, "file-picker-regression-2026-09-28.md")
        self.assertTrue(markers[1].startswith("C1 — Code review"))

    def test_prompt_and_body_are_distinct(self):
        markers = ["Preview 0", "Preview 1", "Preview 2"]
        self.assertEqual(picker_observation(["header", "Preview 1", "2/20  Find file: ",
                                             "Preview 2"], markers), (2, 20, {1}, ""))

    def test_prompt_includes_query_for_completed_frame_timing(self):
        self.assertEqual(picker_observation(["header", "Real title", "2/50000  Find file: file-"],
                                            ["Real title"]), (2, 50000, {0}, "file-"))

    def test_prompt_root_precedes_query(self):
        self.assertEqual(picker_observation(["header", "Real title",
                                             "2/50000  Find file /tmp/root:part: file-"],
                                            ["Real title"]), (2, 50000, {0}, "file-"))

    def test_prompt_with_root_colon_and_empty_query(self):
        self.assertEqual(picker_observation(["header", "Real title",
                                             "1/20  Find file /tmp/root:part:"],
                                            ["Real title"]), (1, 20, {0}, ""))

    def test_picker_ready_rejects_mixed_preview_markers(self):
        frame = {"selected": 1, "total": 20, "previews": [0, 1], "query": "file-"}
        self.assertFalse(picker_ready(frame, 1, 20, 0, "file-"))
        frame["previews"] = [0]
        self.assertTrue(picker_ready(frame, 1, 20, 0, "file-"))
        self.assertFalse(picker_ready(frame, 1, 20, 0, "file"))

    def test_picker_source_marker_precedes_xf_transition(self):
        self.assertTrue(picker_source_presented(
            ["Real title", "source body"], "Real title"))
        self.assertFalse(picker_source_presented(
            ["Real title", "1/20 Find file: "], "Real title"))
        self.assertFalse(picker_source_presented(["source body"], "Real title"))
        self.assertEqual(PICKER_START_KEYS, b"\x1bxfind-project-file\r")

    def test_startup_readiness_keeps_surfaces_distinct_and_requires_fixture(self):
        names = ["startup-00.org", "startup-01.org"]
        self.assertEqual(startup_prompt_surface(["Search: "]), "directory-search")
        self.assertEqual(startup_prompt_surface(["Find file:"]), "find-file")
        self.assertTrue(startup_scan_ready(["Search: ", *names], names))
        self.assertFalse(startup_scan_ready(["Find file:", names[0]], names))
        self.assertIsNone(startup_prompt_surface(["initializing"]))

    def test_missing_prompt_is_not_a_selection(self):
        self.assertIsNone(picker_observation(["2/20", "Real title"], ["Real title"]))

    def test_nearest_rank_and_missing_samples(self):
        self.assertIsNone(percentiles([]))
        self.assertEqual(percentiles(list(range(1, 101))),
                         {"p50": 50, "p95": 95, "p99": 99, "max": 100, "n": 100})

    def test_round_orders_and_failed_warmup(self):
        from unittest.mock import patch

        args = argparse.Namespace(picker_files=20, picker_lines=1, picker_keys=8,
                                  picker_interval_ms=12, picker_query="file-",
                                  picker_sizes=[(100, 30)], rounds=6)
        arms = {arm: Path(arm) for arm in ARMS}
        calls = []

        def sample(args, binary, root, size, capture, env):
            calls.append(str(binary))
            return {"key_latency_ms": [1, 2], "final_preview_ms": 3,
                    "source_ready_ms": 5, "listing_ready_ms": 10,
                    "previews_during_run": [1, 2], "coalesced_selections": 1,
                    "query_latency_ms": [2, 3], "coalesced_query_edits": 1,
                    "query_final_preview_ms": 4}

        CACHE.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=CACHE) as directory, \
                patch(__name__ + ".prepare_picker_corpus", return_value=(Path(directory), "hash", [Path(str(i)) for i in range(20)], [f"Title {i}" for i in range(20)])), \
                patch(__name__ + ".picker_run", side_effect=sample):
            result = run_picker(args, arms, Path(directory), {})["sizes"]["100x30"]
            self.assertEqual(calls, [*ARMS, *itertools.chain.from_iterable(ORDERS)])
            self.assertTrue(result["complete"])
            self.assertEqual(result["arms"]["control"]["key_latency_ms"]["n"], 12)
            self.assertEqual(result["arms"]["control"]["query_latency_ms"]["n"], 12)
            self.assertEqual(result["arms"]["control"]["listing_ready_ms"]["n"], 6)
            self.assertEqual(result["arms"]["control"]["coalesced_query_edits"]["median"], 1)
            self.assertEqual(result["comparison"]["query_final_preview_ms"]["null"]["median"], 1)
            self.assertEqual(result["comparison"]["final_preview_ms"]["null"]["median"], 1)
        with tempfile.TemporaryDirectory(dir=CACHE) as directory, \
                patch(__name__ + ".prepare_picker_corpus", return_value=(Path(directory), "hash", [Path(str(i)) for i in range(20)], [f"Title {i}" for i in range(20)])), \
                patch(__name__ + ".picker_run", side_effect=[TimeoutError("warmup"), *[sample(args, Path("x"), None, None, None, {}) for _ in range(20)]]):
            result = run_picker(args, arms, Path(directory), {})["sizes"]["100x30"]
            self.assertFalse(result["complete"])
            self.assertEqual(result["failures"][0]["round"], -1)
            self.assertFalse(result["comparison"])

        args.rounds = 1

        def no_query_frames(args, binary, root, size, capture, env):
            return {"key_latency_ms": [1], "final_preview_ms": 3,
                    "source_ready_ms": 5, "listing_ready_ms": 10,
                    "previews_during_run": [], "coalesced_selections": 0,
                    "query_latency_ms": [], "coalesced_query_edits": args.picker_files,
                    "query_final_preview_ms": None}

        with tempfile.TemporaryDirectory(dir=CACHE) as directory, \
                patch(__name__ + ".prepare_picker_corpus", return_value=(Path(directory), "hash", [Path(str(i)) for i in range(20)], [f"Title {i}" for i in range(20)])), \
                patch(__name__ + ".picker_run", side_effect=no_query_frames):
            result = run_picker(args, arms, Path(directory), {})["sizes"]["100x30"]
            self.assertFalse(result["complete"])
            self.assertTrue(result["failures"])
            self.assertIsNone(result["arms"]["control"]["query_latency_ms"])
            self.assertFalse(result["comparison"])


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
    """Write each distinct base at N and base plus document under every
    layout directory of ``<fixture cache>/ab-corpus/<digest>``, named by the content.
    Nothing is written when that directory exists.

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
    additions = [next(((other_doc, value) for other_doc, value in
                       zip(docs[index + 1:] + docs[:index],
                           contents[index + 1:] + contents[:index])
                       if other_doc.suffix == doc.suffix), (doc, content))
                 for index, (doc, content) in enumerate(zip(docs, contents))]
    digest = hashlib.sha256(f"added-document-v2 layouts={layouts}\n".encode())
    for doc, content in zip(docs, contents):
        digest.update(f"{doc.name}\n{len(content)}\n".encode())
        digest.update(content)
    root = fixture_cache.root() / "ab-corpus" / digest.hexdigest()[:16]
    if root.exists() and not all(
        (one := root / layout_dir(0) / "x1" / str(index) / doc.name).is_file()
        and one.read_bytes() == additions[index][1]
        and (two := root / layout_dir(0) / "x2" / str(index) / doc.name).is_file()
        and two.read_bytes() == additions[index][1] + b"\n" + content
        for index, (doc, content) in enumerate(zip(docs, contents))
    ):
        raise ValueError("cached corpus does not match its pinned contents")
    staging = None
    if not root.exists():
        root.parent.mkdir(parents=True, exist_ok=True)
        staging = Path(tempfile.mkdtemp(prefix=f".{root.name}-", dir=root.parent))
    corpus = []
    for index, (doc, content) in enumerate(zip(docs, contents)):
        other_doc, other = additions[index]
        entry = {"index": index, "name": doc.name, "source": str(doc), "bytes": len(content),
                 "sha256": hashlib.sha256(content).hexdigest(),
                 "base_source": str(other_doc),
                 "base_sha256": hashlib.sha256(other).hexdigest(),
                 "synthetic": bool(blocks and doc == synthetic), "paths": {}}
        for copies in (1, 2):
            # One directory per document index keeps the file name (and so
            # the format detection) while two documents may share a name.
            for layout in range(layouts):
                relative = Path(layout_dir(layout)) / f"x{copies}" / str(index) / doc.name
                if staging:
                    target = staging / relative
                    target.parent.mkdir(parents=True, exist_ok=True)
                    if layout == 0:
                        target.write_bytes(other if copies == 1 else other + b"\n" + content)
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
        instructions_only = bool(env and env.get("PERE_BENCH_INSTRUCTIONS_ONLY"))
        events = ["instructions:u"] if instructions_only else perf_events()
        command = [*([] if aslr else ["setarch", "-R"]), "taskset", "-c", str(cpu), "perf", "stat", "-x,", "-o", counters.name,
                   "-e", ",".join(events), "--", str(binary), *args]
        started = None if instructions_only else time.perf_counter_ns()
        result = subprocess.run(command, capture_output=True, timeout=timeout, env=env)
        wall_ns = None if started is None else time.perf_counter_ns() - started
        if result.returncode:
            raise SystemExit(f"{' '.join(command)} failed:\n{result.stderr.decode(errors='replace')}")
        row = {"sha256": hashlib.sha256(result.stdout).hexdigest(),
               "output_bytes": len(result.stdout),
               "output_sgr": bool(re.search(rb"\x1b\[[0-9;]*m", result.stdout)),
               "enabled": {}}
        if wall_ns is not None:
            row["wall_ms"] = wall_ns / 1e6
        row["counted"] = []  # perf's own names: a host that blocks kernel counting reports `cycles` as `cycles:u`
        for reported, (count, enabled) in counter_rows(counters.read()).items():
            event = reported if reported in events else reported.removesuffix(":u")
            if event not in events:
                continue
            row["counted"].append(reported)
            if not count or count.startswith("<"):
                raise SystemExit(f"counter {event} not counted: {count}")
            row[event] = int(float(count))
            row["enabled"][event] = float(enabled) if enabled else 100.0
        missing = set(events) - set(row)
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


def benchmark_environment(out: Path) -> tuple[dict, dict]:
    """Use built-in faces, independent of theme changes saved by another viewer."""
    faces = out / "faces.toml"
    state = out / "faces.state.toml"
    faces.write_text("# Benchmark uses the built-in default faces.\n")
    state.write_text("overlays = []\n")
    env = fixture_cache.arm_environment({**os.environ, "PERE_FACES": str(faces.resolve())})
    return env, {"theme": "built-in default", "files": [
        {"path": str(path.resolve()), "sha256": sha256_file(path)} for path in (faces, state)]}


def print_policy(uncolored: bool, tree: bool = False) -> dict:
    """One explicit policy shared by commands, child environment and receipt."""
    flags = ["--tree", "--pretty"] if tree else (
        ["--print"] if uncolored else ["--print", "--pretty"])
    style = "pretty-uncolored" if tree and uncolored else (
        "plain" if uncolored else "pretty")
    return {"style": style, "output": "tree" if tree else "contents",
            "flags": flags,
            "environment": {"CLICOLOR_FORCE": None if uncolored else "1"},
            "stdout": "pipe", "legacy_fallback": False}


def print_command(policy: dict, path: str, width: int) -> list[str]:
    return [*policy["flags"], "--width", str(width), path]


def print_environment(policy: dict, environment: dict) -> dict:
    env = dict(environment)
    for key, value in policy["environment"].items():
        if value is None:
            env.pop(key, None)
        else:
            env[key] = value
    return env


def perf_child(stdout: bytes = b"", user_only: bool = False):
    """Test stand-in for `perf stat -x, -o FILE -e EVENTS`: counts exactly the requested events.

    `user_only` mimics a host that blocks kernel counting, where perf counts an
    unqualified event in user mode and reports it with a `:u` suffix."""
    def child(command, **kwargs):
        counter_path = Path(command[command.index("-o") + 1])
        events = command[command.index("-e") + 1].split(",")
        if user_only:
            events = [event if ":" in event else f"{event}:u" for event in events]
        counter_path.write_text("".join(f"1,,{event},1,100\n" for event in events))
        return subprocess.CompletedProcess(command, 0, stdout=stdout, stderr=b"")
    return child


class KernelCounterTests(unittest.TestCase):
    def probe(self, returncode: int, stderr: str) -> bool:
        from unittest.mock import patch
        _kernel_counter_probe.clear()
        self.addCleanup(_kernel_counter_probe.clear)
        completed = subprocess.CompletedProcess([], returncode, stdout=b"", stderr=stderr.encode())
        with patch(__name__ + ".subprocess.run", return_value=completed) as run:
            first = kernel_counter_available()
            self.assertEqual(kernel_counter_available(), first)  # probed once per process
            self.assertEqual(run.call_count, 1)
            self.assertEqual(run.call_args.args[0][:6], ["perf", "stat", "-x,", "-e", "instructions:k", "--"])
        return first

    def test_probe_accepts_only_a_counted_kernel_event(self):
        self.assertTrue(self.probe(0, "1234,,instructions:k,5678,100.00,,\n"))
        self.assertFalse(self.probe(1, ">= 2: Disallow kernel profiling\n"))
        self.assertFalse(self.probe(0, "<not supported>,,instructions:k,0,100.00,,\n"))
        self.assertFalse(self.probe(0, ""))

    def test_blocked_kernel_counter_is_dropped_and_reported_unavailable(self):
        from unittest.mock import patch
        with kernel_counter(False):
            self.assertNotIn("instructions:k", perf_events())
            self.assertIn("instructions:u", perf_events())
            with patch(__name__ + ".subprocess.run", side_effect=perf_child(b"x", user_only=True)):
                row = perf_run(Path("binary"), ["--print", "fixture.org"], 18, 120, True, {})
            self.assertEqual(row["instructions:u"], 1)
            self.assertEqual(row["cycles"], 1)  # keyed by the requested name
            self.assertIn("cycles:u", row["counted"])
            self.assertNotIn("instructions:k", row)
            self.assertEqual(print_counter_receipt(False)["print_counter_policy"],
                             {"comparison": "instructions:u", "kernel_diagnostic": "unavailable"})
            lines = print_counter_report({"fixture@100": {
                "parity": True, "ratio": {"instructions:u": {"median": 1, "min": 1, "max": 1},
                                          "cycles": {"median": 1, "min": 1, "max": 1}},
                "null": {"instructions:u": {"median": 1, "min": 1, "max": 1}},
                "per_copy": {"instructions:u": {"control": None}}}})
            self.assertIn("unavailable on this host", lines[1])
            self.assertIn("unavailable", lines[-1])

    def test_allowed_kernel_counter_is_requested_and_measured(self):
        from unittest.mock import patch
        with kernel_counter(True):
            self.assertIn("instructions:k", perf_events())
            with patch(__name__ + ".subprocess.run", side_effect=perf_child(b"x")):
                row = perf_run(Path("binary"), ["--print", "fixture.org"], 18, 120, True, {})
            self.assertEqual(row["instructions:k"], 1)
            self.assertEqual(print_counter_receipt(False)["print_counter_policy"]["kernel_diagnostic"],
                             "instructions:k")

    def test_print_comparison_completes_without_kernel_counter(self):
        from unittest.mock import patch
        CACHE.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=CACHE) as directory:
            def measure(binary, command, cpu, timeout, aslr, child_env):
                scale = 2 if "/x2/" in command[-1] else 1
                return {"sha256": "same", "enabled": {"instructions:u": 100},
                        **{metric: scale for metric in
                           ("instructions:u", "cycles", "branches", "branch-misses", "page-faults", "wall_ms")}}

            args = argparse.Namespace(widths=[54], rounds=3, layouts=1, cpu=18,
                                      timeout=120, aslr=False, uncolored=False)
            corpus = [{"index": 0, "name": "source.org", "source": "source.org",
                       "paths": {(copies, 0): f"/x{copies}/source.org" for copies in (1, 2)}}]
            with kernel_counter(False), patch(__name__ + ".perf_run", side_effect=measure):
                results, _, _ = run_print(args, {arm: Path(arm) for arm in ARMS}, corpus, Path(directory), {})
            result = results["0:source.org@54"]
            self.assertTrue(result["parity"])
            self.assertNotIn("instructions:k", result["ratio"])
            self.assertEqual(result["ratio"]["instructions:u"]["median"], 1.0)
            self.assertIn("unavailable", print_counter_report(results)[-1])


class PrintPolicyTests(unittest.TestCase):
    def test_pretty_requires_flag_and_forces_colour_on_pipe(self):
        policy = print_policy(False)
        self.assertEqual(print_command(policy, "a.md", 54),
                         ["--print", "--pretty", "--width", "54", "a.md"])
        self.assertEqual(print_environment(policy, {"CLICOLOR_FORCE": "0"}),
                         {"CLICOLOR_FORCE": "1"})
        self.assertEqual(policy["style"], "pretty")
        self.assertFalse(policy["legacy_fallback"])

    def test_plain_removes_inherited_colour_force_without_mutation(self):
        policy = print_policy(True)
        inherited = {"CLICOLOR_FORCE": "1", "PERE_FACES": "private.toml"}
        self.assertEqual(print_command(policy, "a.org", 100),
                         ["--print", "--width", "100", "a.org"])
        self.assertEqual(print_environment(policy, inherited), {"PERE_FACES": "private.toml"})
        self.assertEqual(inherited["CLICOLOR_FORCE"], "1")
        self.assertEqual(policy["style"], "plain")

    def test_tree_preserves_decorated_labels_without_forced_colour(self):
        policy = print_policy(True, tree=True)
        self.assertEqual(print_command(policy, "a.org", 54),
                         ["--tree", "--pretty", "--width", "54", "a.org"])
        self.assertEqual(print_environment(policy, {"CLICOLOR_FORCE": "1"}), {})
        self.assertEqual(policy["style"], "pretty-uncolored")
        self.assertEqual(policy["output"], "tree")

    def test_raw_observations_describe_output_not_requested_policy(self):
        from unittest.mock import patch

        for stdout, has_sgr in ((b"plain text", False), (b"\x1b[1mHeading\x1b[0m", True)):
            with self.subTest(has_sgr=has_sgr):
                with kernel_counter(True), patch(__name__ + ".subprocess.run", side_effect=perf_child(stdout)):
                    row = perf_run(Path("binary"), ["--print", "--pretty", "fixture.org"],
                                   18, 120, True, {})
                self.assertEqual(row["output_bytes"], len(stdout))
                self.assertEqual(row["output_sgr"], has_sgr)
                self.assertEqual(row["sha256"], hashlib.sha256(stdout).hexdigest())
                self.assertEqual(row["instructions:u"], 1)
                self.assertEqual(row["instructions:k"], 1)

    def test_unsupported_pretty_failure_is_not_retried_as_plain(self):
        from unittest.mock import patch

        CACHE.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=CACHE) as directory:
            args = argparse.Namespace(widths=[54], rounds=3, layouts=1, cpu=18,
                                      timeout=120, aslr=False, uncolored=False)
            corpus = [{"paths": {(1, 0): "fixture.org"}}]
            with patch(__name__ + ".perf_run", side_effect=SystemExit("unknown --pretty")) as run:
                with self.assertRaisesRegex(SystemExit, "unknown --pretty"):
                    run_print(args, {arm: Path(arm) for arm in ARMS}, corpus, Path(directory), {})
            self.assertEqual(run.call_count, 1)
            self.assertIn("--pretty", run.call_args.args[1])


class EnvironmentTests(unittest.TestCase):
    def test_arm_environment_ignores_bat_configuration(self):
        from unittest.mock import patch

        inherited = {"BAT_THEME": "a", "BAT_THEME_DARK": "b",
                     "BAT_THEME_LIGHT": "c", "BAT_OPTS": "--theme=d"}
        CACHE.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=CACHE) as directory, patch.dict(os.environ, inherited):
            env, _ = benchmark_environment(Path(directory))
            tmux_env = json.loads(subprocess.check_output(
                [*fixture_cache.arm_env_command(), sys.executable, "-c",
                 "import json, os; print(json.dumps(dict(os.environ)))"], text=True))
        self.assertEqual({key: tmux_env.get(key) for key in inherited},
                         {key: env.get(key) for key in inherited})
        for name in ("BAT_THEME", "BAT_THEME_DARK", "BAT_THEME_LIGHT"):
            self.assertNotIn(name, env)
        self.assertEqual(env["BAT_OPTS"], "")

    def test_live_theme_changes_cannot_change_print_arms(self):
        from unittest.mock import patch

        CACHE.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=CACHE) as directory:
            out = Path(directory)
            live = out / "live.toml"
            live_state = out / "live.state.toml"
            live.write_text('[themes.soft-panels]\norg-block = { bg = "#1c1c1c" }\n')
            live_state.write_text('overlays = []\n')
            with patch.dict(os.environ, {"PERE_FACES": str(live)}):
                env, recorded = benchmark_environment(out)
            calls = []

            def measure(binary, command, cpu, timeout, aslr, child_env):
                # Another viewer changes the user's persisted theme between arms.
                live_state.write_text('overlays = ["soft-panels"]\n')
                live.write_text('active = ["soft-panels"]\n')
                calls.append(str(binary))
                self.assertIn("--pretty", command)
                self.assertEqual(child_env["CLICOLOR_FORCE"], "1")
                self.assertEqual(child_env["PERE_FACES"], str((out / "faces.toml").resolve()))
                for file in recorded["files"]:
                    self.assertEqual(sha256_file(Path(file["path"])), file["sha256"])
                return {"sha256": "same", "enabled": {"instructions:u": 100},
                        **{metric: 2 if "/x2/" in command[-1] else 1 for metric in
                           ("instructions:u", "instructions:k", "cycles", "branches", "branch-misses", "page-faults", "wall_ms")}}

            args = argparse.Namespace(widths=[54], rounds=3, layouts=1, cpu=18,
                                      timeout=120, aslr=False, uncolored=False)
            corpus = [{"index": 0, "name": "source.org", "source": "source.org",
                       "paths": {(copies, 0): f"/x{copies}/source.org" for copies in (1, 2)}}]
            with kernel_counter(True), patch(__name__ + ".perf_run", side_effect=measure):
                results, _, _ = run_print(args, {arm: Path(arm) for arm in ARMS}, corpus, out, env)
            self.assertTrue(results["0:source.org@54"]["parity"])
            self.assertEqual(len(calls), 24)
            self.assertEqual(env["PERE_FACES"], recorded["files"][0]["path"])
            rows = [json.loads(line) for line in (out / "raw-print.jsonl").read_text().splitlines()]
            self.assertEqual(rows[0]["order"], list(ORDERS[0]))
            self.assertEqual({row["copies"] for row in rows}, {1, 2})


def run_print(args, arms, corpus, out, environment) -> tuple[dict, list[float], float]:
    metrics = [metric for metric in
               ("instructions:u", KERNEL_EVENT, "cycles", "branches", "branch-misses", "page-faults", "wall_ms")
               if metric != KERNEL_EVENT or kernel_counter_available()]
    if getattr(args, "print_instructions_only", False):
        metrics = ["instructions:u"]
    samples = {}  # (doc index, width, arm, copies) -> list of rows, index = round
    layouts = {}  # round -> corpus path layout
    loads = []
    enabled_min = 100.0

    policy = print_policy(args.uncolored, getattr(args, "tree", False))

    def command(entry, width, copies, layout=0):
        return print_command(policy, entry["paths"][(copies, layout)], width)

    env = print_environment(policy, environment)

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
                                                  "layout": layout, "order": order, "arm": arm, "copies": copies,
                                                  "command": [str(arms[arm]), *command(entry, width, copies, layout)],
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


class ScrollEvidenceTests(unittest.TestCase):
    def records(self):
        return [(round_index, arm, {
            "version": 2, "input": kind, "preparation": preparation,
            "size": "54x30", "recipe": "sweep", "wrap": "indented",
            "steps": {"arrow": 800, "page": 320, "wheel": 480}[kind],
            "body": "retained", "fixture": "fixture", "theme": "default",
            "full_eligible": True, "full_cache": True,
            "paint_coverage": "complete" if preparation == "settled" else "cold",
            "paint_issue": None if preparation == "settled" else "asynchronous cold syntax",
            "frame_hash": "a" * 16, "movement_hash": "b" * 16,
            "projection_rows": [0] * {"arrow": 800, "page": 320, "wheel": 480}[kind],
        }) for round_index in range(2) for arm in ARMS
                for kind in ("arrow", "page", "wheel") for preparation in ("cold", "settled")]

    def compare(self, records, failures=None):
        return compare_scroll_records(records, [(54, 30)], 2, failures or {})

    def test_equal_aggregates_cannot_hide_changed_paint_or_movement(self):
        for field in ("frame_hash", "movement_hash"):
            records = self.records()
            index = next(i for i, (_, arm, row) in enumerate(records)
                         if arm == "candidate" and row["preparation"] == "settled")
            records[index][2][field] = "c" * 16
            result = self.compare(records)["54x30 arrow settled"]
            self.assertTrue(result["complete"])
            self.assertFalse(result["parity"])

    def test_projection_row_number_is_raw_evidence_not_position_parity(self):
        records = self.records()
        records[0][2]["projection_rows"][0] = 42
        result = self.compare(records)["54x30 arrow cold"]
        self.assertTrue(result["complete"])
        self.assertTrue(result["movement_parity"])

    def test_missing_settled_case_round_duplicates_and_failure_are_incomplete(self):
        records = self.records()
        for changed, failures in (
            ([r for r in records if r[2]["preparation"] != "settled"], {}),
            (records[:-1], {}),
            (records + [records[0]], {}),
            (records, {("54x30", "control", 0): "exit 1"}),
        ):
            self.assertTrue(any(not row["complete"] for row in self.compare(changed, failures).values()))

    def test_missing_or_old_strong_fields_are_incomplete(self):
        for field, value in (("version", 1), ("version", True), ("movement_hash", None),
                             ("frame_hash", None), ("paint_coverage", []), ("projection_rows", [])):
            records = self.records()
            records[0][2][field] = value
            self.assertFalse(self.compare(records)["54x30 arrow cold"]["complete"])

    def test_unsupported_settled_paint_is_not_strong_parity(self):
        records = self.records()
        for _, _, row in records:
            if row["preparation"] == "settled":
                row["paint_coverage"] = "unsupported"
                row["paint_issue"] = "full cache unavailable"
        result = self.compare(records)["54x30 arrow settled"]
        self.assertTrue(result["complete"])
        self.assertIsNone(result["paint_parity"])
        self.assertFalse(result["parity"])

    def test_failed_process_keeps_its_records_incomplete(self):
        from unittest.mock import patch
        template = [row for index, arm, row in self.records() if index == 0 and arm == "control"]
        stderr = "\n".join(SCROLL_RECORD + json.dumps(row) for row in template)
        for failure_at, timeout in ((4, False), (4, True), (1, False)):
            calls = 0
            def run(*_args, **_kwargs):
                nonlocal calls
                calls += 1
                if calls == failure_at and timeout:
                    raise subprocess.TimeoutExpired("scroll", 4)
                return subprocess.CompletedProcess([], int(calls == failure_at), "", stderr)
            with tempfile.TemporaryDirectory() as directory:
                args = argparse.Namespace(control_tests=Path("control"), candidate_tests=Path("candidate"),
                                          scroll_file=Path("fixture"), scroll_sizes=[(54, 30)],
                                          scroll_cpus="18", scroll_rounds=2, aslr=True, timeout=1)
                with patch(__name__ + ".sha256_file", return_value="fixture"), \
                        patch(__name__ + ".subprocess.run", side_effect=run):
                    results = run_scroll(args, Path(directory))
            row = results["54x30 arrow settled"]
            self.assertFalse(row["complete"])
            self.assertIn("control/-1" if failure_at == 1 else "control/0", row["failures"])


def compare_scroll_records(records, sizes, rounds, failures, fixture=None):
    """Check the requested matrix, independently of records the process emitted."""
    results = {}
    expected = {(f"{cols}x{rows}", kind, prep)
                for cols, rows in sizes for kind in ("arrow", "page", "wheel")
                for prep in ("cold", "settled")}
    indexed = {}
    bad_sizes = set()
    for round_index, arm, row in records:
        identity = (row.get("size"), row.get("input"), row.get("preparation"))
        if (not all(isinstance(value, str) for value in identity) or identity not in expected
                or arm not in ARMS or not 0 <= round_index < rounds):
            run_size = row.get("run_size", row.get("size"))
            bad_sizes.update([run_size] if isinstance(run_size, str) else (size for size, _, _ in expected))
            continue
        indexed.setdefault((*identity, arm, round_index), []).append(row)
    for size, kind, prep in sorted(expected):
        by_arm = {arm: [indexed.get((size, kind, prep, arm, i), [])
                        for i in range(rounds)] for arm in ARMS}
        rows = [row for samples in by_arm.values() for group in samples for row in group]
        def valid(row):
            return (type(row.get("version")) is int and row["version"] == 2
                    and row.get("recipe") == "sweep"
                    and row.get("steps") == {"arrow": 800, "page": 320, "wheel": 480}[kind]
                    and isinstance(row.get("projection_rows"), list)
                    and len(row["projection_rows"]) == row["steps"]
                    and all(type(index) is int and index >= 0 for index in row["projection_rows"])
                    and row.get("wrap") == "indented" and row.get("body") == "retained"
                    and row.get("theme") == "default" and isinstance(row.get("full_cache"), bool)
                    and isinstance(row.get("full_eligible"), bool)
                    and row.get("paint_coverage") in ("complete", "cold", "unsupported")
                    and (row["paint_coverage"] != "complete" or row["full_cache"])
                    and (row.get("paint_issue") is None if row["paint_coverage"] == "complete"
                         else isinstance(row.get("paint_issue"), str) and bool(row["paint_issue"]))
                    and (prep != "cold" or row["paint_coverage"] == "cold")
                    and (prep != "settled" or row["paint_coverage"] in ("complete", "unsupported"))
                    and isinstance(row.get("fixture"), str) and bool(row["fixture"])
                    and all(isinstance(row.get(k), str) and re.fullmatch(r"[0-9a-f]{16}", row[k])
                            for k in ("frame_hash", "movement_hash"))
                    and (fixture is None or row["fixture"] == fixture)
                    and row.get("run_size", size) == size)
        complete = (size not in bad_sizes and not any(key[0] == size for key in failures)
                    and all(len(group) == 1 for samples in by_arm.values() for group in samples)
                    and all(valid(row) for row in rows))
        movement = complete and len({row["movement_hash"] for row in rows}) == 1
        coverage = {str(row.get("paint_coverage")) for row in rows}
        paint = (len({row["frame_hash"] for row in rows}) == 1
                 if complete and coverage == {"complete"} else None)
        metadata = complete and all(len({row.get(key) for row in rows}) == 1
                                    for key in ("fixture", "theme", "recipe", "wrap", "body",
                                                "full_eligible", "full_cache"))
        parity = complete and movement and metadata and (prep == "cold" or paint is True)
        result = {"runs": {arm: sum(map(len, samples)) for arm, samples in by_arm.items()},
                  "complete": complete, "parity": parity, "movement_parity": movement,
                  "paint_parity": paint, "paint_coverage": sorted(str(x) for x in coverage),
                  "paint_issues": sorted({row["paint_issue"] for row in rows
                                          if isinstance(row.get("paint_issue"), str)}),
                  "failures": {f"{arm}/{index}": reason for (failed_size, arm, index), reason
                               in failures.items() if failed_size == size}}
        for name in ("p50", "p95", "max", "over_8ms"):
            result[name] = {arm: summarize([int(group[0][name]) for group in samples])
                            for arm, samples in by_arm.items()
                            if all(len(group) == 1 and type(group[0].get(name)) is int
                                   for group in samples)}
        results[f"{size} {kind} {prep}"] = result
    return results


def run_scroll(args, out, environment=None) -> dict:
    """Run the source harness; retain failed and incomplete cases in the receipt."""
    arms = {"control": args.control_tests.resolve(), "candidate": args.candidate_tests.resolve(),
            "control-null": args.control_tests.resolve()}
    fixture = sha256_file(args.scroll_file.resolve())
    env = {**{key: value for key, value in (environment or os.environ).items()
              if not key.startswith("PERE_SCROLL_")},
           "PERE_SCROLL_FILE": str(args.scroll_file.resolve()),
           "PERE_SCROLL_FIXTURE_SHA256": fixture, "PERE_SCROLL_SWEEP": "1",
           "PERE_SCROLL_BUDGET": "report"}
    records, failures = [], {}
    with (out / "raw-scroll.jsonl").open("w") as raw:
        for cols, rows in args.scroll_sizes:
            size = f"{cols}x{rows}"
            size_env = {**env, "PERE_SCROLL_COLS": str(cols), "PERE_SCROLL_ROWS": str(rows)}
            def scroll_run(arm):
                command = [*([] if args.aslr else ["setarch", "-R"]), "taskset", "-c", args.scroll_cpus,
                           str(arms[arm]), "source_scroll_harness", "--ignored", "--nocapture",
                           "--test-threads=1"]
                try:
                    return subprocess.run(command, capture_output=True, text=True, env=size_env,
                                          timeout=args.timeout * 4)
                except (subprocess.TimeoutExpired, OSError) as exc:
                    return exc
            for arm in ARMS:
                warmup = scroll_run(arm)  # warm-ups are not measured records
                if isinstance(warmup, Exception):
                    failures[(size, arm, -1)] = f"warm-up: {warmup}"
                elif warmup.returncode:
                    failures[(size, arm, -1)] = f"warm-up exit {warmup.returncode}"
            for round_index in range(args.scroll_rounds):
                for arm in ORDERS[round_index % len(ORDERS)]:
                    if sha256_file(args.scroll_file.resolve()) != fixture:
                        failures[(size, arm, round_index)] = "fixture changed"
                    result = scroll_run(arm)
                    if isinstance(result, Exception):
                        failures[(size, arm, round_index)] = str(result)
                        continue
                    if result.returncode:
                        failures[(size, arm, round_index)] = f"exit {result.returncode}"
                    if sha256_file(args.scroll_file.resolve()) != fixture:
                        failures[(size, arm, round_index)] = "fixture changed"
                    for line in result.stderr.splitlines():
                        if not line.startswith("PERE_SCROLL_"):
                            continue
                        if not line.startswith(SCROLL_RECORD):
                            failures[(size, arm, round_index)] = "unsupported record version"
                            continue
                        try:
                            row = json.loads(line[len(SCROLL_RECORD):])
                            if not isinstance(row, dict):
                                raise ValueError("record is not an object")
                        except (ValueError, json.JSONDecodeError) as exc:
                            failures[(size, arm, round_index)] = f"invalid record: {exc}"
                            continue
                        row["run_size"] = size
                        records.append((round_index, arm, row))
                        raw.write(json.dumps({"round": round_index, "arm": arm, **row}) + "\n")
    return compare_scroll_records(records, args.scroll_sizes, args.scroll_rounds, failures, fixture)


def fmt_ratio(stats: dict | None) -> str:
    if stats is None:
        return "-"
    return f"{stats['median']:.5f} [{stats['min']:.5f}, {stats['max']:.5f}]"



def fmt_kernel_ratio(ratio: dict) -> str:
    return fmt_ratio(ratio[KERNEL_EVENT]) if KERNEL_EVENT in ratio else KERNEL_COUNTER_UNAVAILABLE


def print_counter_receipt(picker_only: bool, instructions_only: bool = False) -> dict:
    """Describe requested counter roles, including an omitted kernel diagnostic."""
    if picker_only:
        return {"print_counter_policy": None}
    policy = PRINT_COUNTER_POLICY.copy()
    if instructions_only:
        policy["kernel_diagnostic"] = "not requested"
    elif not kernel_counter_available():
        policy["kernel_diagnostic"] = KERNEL_COUNTER_UNAVAILABLE
    return {"print_counter_policy": policy}


def print_counter_report(results: dict) -> list[str]:
    only_user = bool(results) and all(set(result["ratio"]) == {"instructions:u"}
                                      for result in results.values())
    kernel = ("Instruction-only run; no cycles, kernel counters or wall-time measurement."
              if only_user else
              "Kernel instructions are a separate diagnostic; cycles include user and kernel work."
              if kernel_counter_available() else
              "Kernel instructions are unavailable on this host (perf_event_paranoid blocks instructions:k); "
              "cycles and the other unqualified counters count user mode only.")
    lines = [
        "incremental (N+M - N) ratios, median [min, max] over rounds; user instructions drive the comparison.",
        kernel,
        "Rounds rotate the corpus path; the control's per-copy range shows its layout spread:",
        f"{'document@width':<52} {'parity':<6} {'user cand/ctl':<30} {'user null':<30} "
        f"{'kernel cand/ctl':<30} {'cycles cand/ctl':<30} {'Muser/added':>11}  {'ctl over rounds':<18}",
    ]
    for key, result in results.items():
        control = result["per_copy"]["instructions:u"]["control"]
        lines.append(
            f"{key:<52} {'ok' if result['parity'] else 'DIFF':<6} "
            f"{fmt_ratio(result['ratio']['instructions:u']):<30} {fmt_ratio(result['null']['instructions:u']):<30} "
            f"{fmt_kernel_ratio(result['ratio']):<30} {fmt_ratio(result['ratio'].get('cycles')):<30} "
            + (f"{control['median'] / 1e6:>11.2f}  "
               f"[{control['min'] / control['median']:.5f}, {control['max'] / control['median']:.5f}]"
               if control else f"{'-':>11}"))
    return lines


class PrintCounterTests(unittest.TestCase):
    def test_receipt_policy_and_summary_column(self):
        with kernel_counter(True):
            self.assertEqual(print_counter_receipt(False)["print_counter_policy"],
                             {"comparison": "instructions:u", "kernel_diagnostic": "instructions:k"})
            self.assertIsNone(print_counter_receipt(True)["print_counter_policy"])

            def stats(n):
                return {"median": n, "min": n, "max": n}
            result = {"parity": True,
                      "ratio": {"instructions:u": stats(1.0), "instructions:k": stats(1.25), "cycles": stats(1.0)},
                      "null": {"instructions:u": stats(1.0)},
                      "per_copy": {"instructions:u": {"control": stats(1_000_000)}}}
            header, row = print_counter_report({"fixture@100": result})[-2:]
            self.assertIn("kernel cand/ctl", header)
            self.assertIn("1.25000 [1.25000, 1.25000]", row)


class MotionOptionTests(unittest.TestCase):
    def test_nondefault_counter_requires_motion_before_any_workload_setup(self):
        from unittest.mock import patch
        for mode in ([], ["--picker-only"], ["--startup-only"]):
            with self.subTest(mode=mode), \
                    patch.object(sys, "argv", ["bench_ab.py", "CONTROL", "CANDIDATE",
                                               "--motion-counter", "cycles", *mode]), \
                    patch.object(sys, "stderr", new_callable=io.StringIO) as error, \
                    patch.object(Path, "mkdir", side_effect=AssertionError("workload storage")), \
                    patch(__name__ + ".benchmark_environment") as environment, \
                    patch(__name__ + ".perf_run") as workload:
                with self.assertRaises(SystemExit) as stopped:
                    main()
                self.assertEqual(stopped.exception.code, 2)
                self.assertIn("motion options require --motion", error.getvalue())
                environment.assert_not_called()
                workload.assert_not_called()


class RetainTargetTests(unittest.TestCase):
    def test_target_level_controls_flags_name_and_recipe(self):
        import shutil
        import tempfile
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            scripts = root / "scripts"
            scripts.mkdir()
            retain_script = REPO / "scripts/retain-bin.sh"
            shutil.copyfile(retain_script, scripts / "retain-bin.sh")
            binary_name = re.search(r"^binary_name=([A-Za-z0-9_-]+)$",
                                    retain_script.read_text(), re.MULTILINE).group(1)
            guard = scripts / "guarded-cargo"
            guard.write_text("""#!/usr/bin/env python3
import json, os, pathlib, sys
if sys.argv[1] == 'metadata':
    print(json.dumps({'packages': [{'name': 'peregrine'}]}))
elif sys.argv[1] == 'build':
    path = pathlib.Path(os.environ['CARGO_TARGET_DIR']) / 'release' / BINARY_NAME
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(os.environ.get('RUSTFLAGS', '<unset>'))
""".replace("BINARY_NAME", repr(binary_name)))
            guard.chmod(0o755)
            env = {**os.environ, "PERE_PERF_CACHE": str(root / "cache"),
                   "PERE_BUILD_LOCK": str(root / "build.lock"), "RUSTFLAGS": "foreign flags"}
            for option, cpu, suffix in [(["--baseline"], "x86-64", ""),
                                        (["--target-cpu", "x86-64-v3"], "x86-64-v3", "-x86-64-v3"),
                                        (["--target-cpu", "x86-64-v4"], "x86-64-v4", "-x86-64-v4"),
                                        ([], "native", "-native")]:
                result = subprocess.run(["bash", str(scripts / "retain-bin.sh"), "--tree", *option],
                                        cwd=REPO, env=env, text=True, capture_output=True, check=True)
                binary = Path(next(line.removeprefix("retained: ") for line in result.stdout.splitlines()
                                   if line.startswith("retained: ")))
                if suffix:
                    self.assertTrue(binary.name.endswith(suffix))
                else:
                    self.assertNotIn("-native", binary.name)
                    self.assertNotIn("-x86-64", binary.name)
                self.assertEqual(binary.read_text(), "<unset>" if cpu == "x86-64" else f"-C target-cpu={cpu}")
                manifest = (root / "cache/bin/MANIFEST.tsv").read_text().splitlines()[-1]
                self.assertIn(binary.name, manifest)
                if option:
                    self.assertIn(" ".join(option), manifest)
            for option in (["--target-cpu", "bogus"], ["--target-cpu"],
                           ["--baseline", "--target-cpu", "x86-64-v3"]):
                result = subprocess.run(["bash", str(scripts / "retain-bin.sh"), *option],
                                        cwd=REPO, env=env, capture_output=True)
                self.assertEqual(result.returncode, 2)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("control", type=Path, help="retained control executable")
    parser.add_argument("candidate", type=Path, help="candidate executable")
    parser.add_argument("--doc", type=Path, action="append", dest="docs",
                        help="corpus document (repeatable; default: repository docs)")
    parser.add_argument("--tree", action="store_true",
                        help="compare canonical outline output instead of document contents")
    parser.add_argument("--synthetic-blocks", type=int, default=0,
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
    parser.add_argument("--out", type=Path, help="receipt directory (default under ~/.cache/peregrine/ab)")
    parser.add_argument("--control-tests", type=Path, help="retained test executable of the control")
    parser.add_argument("--candidate-tests", type=Path, help="test executable of the candidate")
    parser.add_argument("--scroll-file", type=Path, default=None)
    parser.add_argument("--scroll-sizes", default="100x30,54x30",
                        type=lambda text: [tuple(int(v) for v in size.split("x")) for size in text.split(",")])
    parser.add_argument("--scroll-rounds", type=int, default=6)
    parser.add_argument("--scroll-cpus", help="taskset -c list for scroll runs (default: --cpu); the "
                        "background syntax worker shares these cores with the UI thread")
    parser.add_argument("--print-instructions-only", action="store_true",
                        help="measure only user instructions in the print corpus")
    parser.add_argument("--uncolored", action="store_true",
                        help="measure plain --print output (default: --print --pretty with CLICOLOR_FORCE=1)")
    parser.add_argument("--picker", action="store_true", help="also measure find-file keys and previews (requires pyte)")
    parser.add_argument("--picker-only", action="store_true", help="measure picker without print/perf or scroll runs")
    parser.add_argument("--startup-only", action="store_true",
                        help="compare no-argument first-frame, prompt and small-list readiness at 100/54 columns")
    parser.add_argument("--picker-keys", type=int, default=30)
    parser.add_argument("--picker-interval-ms", type=float, default=12,
                        help="interval between picker keys; no wait for each response")
    parser.add_argument("--picker-typing", action="append", metavar="ROOT",
                        help="compare directory-search typing at ROOT (repeatable; ROOT holds a README.md); "
                        "uses the frame barrier, the first --picker-sizes entry and pinned instruction counts")
    parser.add_argument("--picker-typing-class", action="append", choices=tuple(TYPING_CLASSES),
                        help="measure only these keystroke classes (repeatable; default all)")
    parser.add_argument("--picker-typing-content-rev", metavar="REV", default="HEAD",
                        help="type the content class in a cached copy of the first ROOT's tree at "
                        "this committed revision (default HEAD, resolved once per run)")
    parser.add_argument("--picker-typing-tree", metavar="SOURCE:N",
                        help="also type in a cached tree of empty files at the first N paths "
                        "rg lists under SOURCE (real names, stable contents)")
    parser.add_argument("--picker-query", default="",
                        help="type this query after navigation and report prompt-frame latency")
    parser.add_argument("--picker-sizes", default="100x30,54x30",
                        type=lambda text: [tuple(int(v) for v in size.split("x")) for size in text.split(",")])
    parser.add_argument("--allow-diff", action="store_true",
                        help="exit 0 even when parity fails, an arm is missing, or a scroll/picker run fails")
    from scripts.bench_motion import add_arguments
    add_arguments(parser)
    args = parser.parse_args()
    if args.print_instructions_only and (args.motion or args.picker or args.picker_only
                                         or args.startup_only or args.control_tests
                                         or args.candidate_tests or args.picker_typing
                                         or args.picker_typing_tree):
        parser.error("--print-instructions-only applies only to the print corpus")
    if not args.motion and (args.motion_instructions_only or args.motion_socket or args.motion_keys != 32
                            or args.motion_unpinned or args.motion_counter != "instructions"):
        parser.error("motion options require --motion")
    if args.motion:
        from scripts.bench_motion import run_motion
        return run_motion(args, parser, sys.modules[__name__])
    args.picker = args.picker or args.picker_only
    if args.startup_only:
        if args.picker or args.control_tests or args.candidate_tests:
            parser.error("--startup-only cannot be combined with picker or scroll-test modes")
        if args.rounds != 6 or args.widths != [100, 54]:
            parser.error("--startup-only uses exactly six rounds at 100 and 54 columns")
        try:
            import pyte  # noqa: F401
        except ImportError:
            parser.error("--startup-only requires pyte; see docs/context/measurement.org")
    if args.picker:
        if (args.picker_keys < 1 or not math.isfinite(args.picker_interval_ms)
                or args.picker_interval_ms <= 0):
            parser.error("picker needs positive keys and a positive interval")
        if args.picker_query and not re.fullmatch(r"[A-Za-z0-9-]+", args.picker_query):
            parser.error("--picker-query must contain only ASCII letters, digits and hyphens")
        if any(len(size) != 2 or size[0] < 40 or size[1] < 16 for size in args.picker_sizes):
            parser.error("picker sizes must be COLSxROWS, at least 40x16")
        try:
            import pyte  # noqa: F401
        except ImportError:
            parser.error("picker mode requires pyte; see docs/context/measurement.org for the Nix command")
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("--timeout must be positive")
    one_round_picker_smoke = args.picker_only and args.rounds == 1 and not args.control_tests
    if ((args.rounds < 3 and not one_round_picker_smoke)
            or (args.control_tests and args.scroll_rounds < 3)):
        parser.error("--rounds must be at least 3 for comparisons (except a one-round --picker-only smoke); "
                     "--scroll-rounds must be at least 3")
    args.scroll_cpus = args.scroll_cpus or str(args.cpu)
    if bool(args.control_tests) != bool(args.candidate_tests):
        parser.error("--control-tests and --candidate-tests go together")

    stamp = dt.datetime.now().strftime("%Y%m%dT%H%M%S")
    out = args.out or CACHE / "ab" / f"{stamp}-{args.label}"
    out.mkdir(parents=True, exist_ok=True)
    docs = ([fixture_cache.pinned(fixture_cache.REV, path, fixture_cache.FILES[path])
             for path in [*DEFAULT_DOCS, "notes/C600/index.org",
                          "docs/context/drawing-and-input.org"]]
            if args.docs is None else [doc.resolve() for doc in args.docs])
    if args.scroll_file is None:
        path = "src/tui/source_view.rs"
        args.scroll_file = fixture_cache.pinned(fixture_cache.REV, path, fixture_cache.FILES[path])
    if args.layouts < 1:
        parser.error("--layouts must be at least 1")
    arms = {"control": args.control.resolve(), "candidate": args.candidate.resolve(),
            "control-null": args.control.resolve()}
    environment, faces = benchmark_environment(out)
    environment.pop("PERE_BENCH_INSTRUCTIONS_ONLY", None)
    if args.print_instructions_only:
        environment["PERE_BENCH_INSTRUCTIONS_ONLY"] = "1"

    if args.picker_typing or args.picker_typing_tree:
        args.picker_typing = args.picker_typing or []
        typing = run_picker_typing(args, arms, out, environment)
        (out / "receipt.json").write_text(json.dumps({
            "command": sys.argv, "arms": {"control": manifest_row(arms["control"]),
                                          "candidate": manifest_row(arms["candidate"])},
            "rounds": args.rounds, "typing": typing}, indent=2) + "\n")
        lines = [f"receipt: {out / 'receipt.json'}"]
        for key, case in typing["cases"].items():
            per_key = case["instructions_per_key"]
            lines.append(f"{key} complete={case['complete']} parity={case['parity']} "
                         f"control={per_key['control']} candidate={per_key['candidate']} "
                         f"candidate/control={case['candidate_vs_control']} "
                         f"null/control={case['null_vs_control']}")
        print("\n".join(lines))
        return 0 if all(case["complete"] for case in typing["cases"].values()) else 1

    if args.startup_only:
        startup = run_startup_comparison(args, arms, out, environment)
        receipt = {
            "command": sys.argv,
            "harness": {"path": str(Path(__file__).resolve()),
                        "sha256": sha256_file(Path(__file__)), "python": sys.version},
            "host": {"node": platform.node(), "kernel": platform.release(),
                     "cpu": args.cpu, "loadavg_start": os.getloadavg()},
            "arms": {"control": manifest_row(arms["control"]),
                     "candidate": manifest_row(arms["candidate"])},
            "startup": startup,
            "rounds": args.rounds,
            "sizes": ["100x30", "54x30"],
        }
        (out / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n")
        lines = [f"receipt: {out / 'receipt.json'}",
                 "startup readiness is a PTY observation, not output parity; control file-picker "
                 "and candidate directory-search surfaces differ",
                 startup["readiness"]]
        for size, result in startup["sizes"].items():
            lines.append(f"{size} complete={result['complete']} failures={result['failures']}")
            for arm, values in result["arms"].items():
                lines.append(f"{size} {arm} surfaces={values['surfaces']} "
                             f"first_frame={values['first_frame_ms']} "
                             f"prompt_ready={values['prompt_ready_ms']} "
                             f"scan_ready={values['scan_ready_ms']}")
            lines.append(f"{size} paired round timing ratios: "
                         f"{json.dumps(result['comparison'], sort_keys=True)}")
        summary = "\n".join(lines) + "\n"
        (out / "summary.txt").write_text(summary)
        print(summary)
        return 0 if all(result["complete"] for result in startup["sizes"].values()) else 1

    corpus_dir, corpus = ((None, []) if args.picker_only else
                          prepare_corpus(docs, args.synthetic_blocks, out, args.layouts))

    load_start = os.getloadavg()
    print_results, loads, enabled_min = ({}, [], None) if args.picker_only else run_print(args, arms, corpus, out, environment)
    scroll_results = run_scroll(args, out, environment) if args.control_tests and not args.picker_only else None
    picker_results = run_picker(args, arms, out, environment) if args.picker else None
    receipt = {
        "stamp": stamp,
        "label": args.label,
        "command": sys.argv,
        "harness": {"path": str(Path(__file__).resolve()), "sha256": sha256_file(Path(__file__)),
                    "python": sys.version},
        "print_color": None if args.picker_only else not args.uncolored,
        "print_policy": None if args.picker_only else print_policy(args.uncolored, args.tree),
        **print_counter_receipt(args.picker_only, args.print_instructions_only),
        "faces": faces,
        "host": {"node": platform.node(), "kernel": platform.release(),
                 "perf_event_paranoid": Path("/proc/sys/kernel/perf_event_paranoid").read_text().strip(),
                 "cpu": args.cpu, "loadavg_start": load_start, "loadavg_end": os.getloadavg(),
                 "load1_per_round": loads},
        "arms": {"control": manifest_row(arms["control"]), "candidate": manifest_row(arms["candidate"])},
        "tests": ({"control": manifest_row(args.control_tests.resolve()),
                   "candidate": manifest_row(args.candidate_tests.resolve())} if args.control_tests else None),
        "events": None if args.picker_only else ("instructions:u" if args.print_instructions_only
                                                     else ",".join(perf_events())),
        "kernel_counter": None if args.picker_only or args.print_instructions_only else (
            KERNEL_EVENT if kernel_counter_available() else KERNEL_COUNTER_UNAVAILABLE),
        "aslr": args.aslr,
        "enabled_min_percent": enabled_min,
        "rounds": args.rounds,
        "layouts": args.layouts,
        "corpus_dir": str(corpus_dir) if corpus_dir else None,
        "widths": args.widths,
        "corpus": [{key: value for key, value in entry.items() if key != "paths"} for entry in corpus],
        "print": print_results,
        "scroll": scroll_results,
        "picker": picker_results,
    }
    (out / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n")

    lines = [
        f"receipt: {out / 'receipt.json'}",
        f"control:   {receipt['arms']['control']['rev']} {receipt['arms']['control'].get('dirty', '')} "
        f"sha256={receipt['arms']['control']['sha256_measured'][:16]}",
        f"candidate: {receipt['arms']['candidate']['rev']} {receipt['arms']['candidate'].get('dirty', '')} "
        f"sha256={receipt['arms']['candidate']['sha256_measured'][:16]}",
        f"rustc: {receipt['arms']['control'].get('rustc', '?')} / {receipt['arms']['candidate'].get('rustc', '?')}",
        f"print policy: {json.dumps(receipt['print_policy'], sort_keys=True)}",
        f"cpu={args.cpu} rounds={args.rounds} layouts={args.layouts} perf_event_paranoid={receipt['host']['perf_event_paranoid']} "
        f"aslr={'on' if args.aslr else 'off'} enabled_min={enabled_min}% load1 per round={' '.join(f'{x:.2f}' for x in loads)}",
    ]
    lines.extend(print_counter_report(print_results))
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
            if result["paint_parity"] is None:
                status += f" paint={','.join(result['paint_coverage'])}"
            if not result["complete"]:
                status += f" INCOMPLETE runs={result['runs']} failures={result['failures']}"
            lines.append(f"{key:<24} {'  '.join(cells)}  parity {status}")
    if picker_results:
        if args.picker_only:
            lines = lines[:4] + [f"cpu={args.cpu} rounds={args.rounds} aslr={'on' if args.aslr else 'off'} "
                                "PTY arrival timings; no perf counters or print/scroll workloads"]
            if args.rounds == 1:
                lines.append("one-round picker smoke only; not comparative performance evidence")
        lines.append("picker PTY arrival latency_ms (p50/p95/p99), observed selections only; "
                     "source readiness is from process launch and listing readiness from find-project-file; "
                     "the latter includes scan/merge and initial preview; "
                     "preview counts exclude initial/final settling:")
        if args.picker_query:
            lines.append(f"query={args.picker_query!r}; every result must match all "
                         f"{args.picker_files} files and land on selection 1 / preview marker 0; "
                         "query prefix and final-preview metrics follow per size")
        for size, result in picker_results["sizes"].items():
            for arm, metrics in result["arms"].items():
                lines.append(f"{size} {arm}: {json.dumps(metrics, sort_keys=True)}")
            lines.append(f"{size} complete={result['complete']} failures={result['failures']}")
            lines.append(f"{size} paired round ratios: {json.dumps(result['comparison'], sort_keys=True)}")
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
    problems += [f"picker runs incomplete: {size} {result['failures']}"
                 for size, result in (picker_results or {}).get("sizes", {}).items()
                 if not result["complete"]]
    for problem in problems:
        print(f"FAILED: {problem}", file=sys.stderr)
    return 0 if not problems or args.allow_diff else 1


if __name__ == "__main__":
    sys.exit(main())
