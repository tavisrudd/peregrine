#!/usr/bin/env python3
"""Measure settled viewer RSS after a large file picker closes.

Use a retained release executable and a Python environment containing pyte:
  choom -n 1000 -- python3 scripts/picker_memory_check.py --binary BINARY --out RECEIPT
  choom -n 1000 -- python3 scripts/picker_memory_check.py --binary CANDIDATE --out RECEIPT --require-return

--files is the total accepted file count, including the already-loaded notes.org.
Bulk fixtures live under ~/.cache/peregrine/picker-memory-fixtures and can be shared
between arms through --fixture. --prepare-only creates/verifies the fixture without
starting a viewer. Tests use only small isolated fixtures, never the user's home.

RSS is a process-level allocator observation, not proof of live object ownership.
The declared return gate is 16 MiB above an equivalent settled source baseline.
By default, first display one extensionless source file and return to notes.org
to initialize the same shared syntax assets used by later previews. --cold-source
retains the initial Org-only baseline as a separate cache-initialization diagnostic. Each
post-close observation allows up to five seconds for background release and uses
the last stable sample range; it does not require a fixed sleep. PTY completion
latency includes observer and host scheduling cost, not physical display or SSH.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import re
import statistics
import subprocess
import tempfile
import time
import unittest


CACHE = Path.home() / ".cache/peregrine"
FIXTURE_CACHE = CACHE / "picker-memory-fixtures"
SCHEMA = 1
GROUPS = 128
RETURN_TOLERANCE_KB = 16 * 1024
SETTLE_SECONDS = 5.0
SAMPLE_SECONDS = 0.1
STABLE_SAMPLES = 4
STABLE_SPREAD_KB = 256
ORIGIN_MARKER = "PICKER_MEMORY_TARGET"
OUTSIDE_MARKER = "PICKER_MEMORY_OUTSIDE"
NOTES = f"* Memory target\n{ORIGIN_MARKER}\nSmall retained source.\n\n* Outside target\n{OUTSIDE_MARKER}\n"


def topology(files: int) -> tuple[int, int]:
    if files < 2:
        raise ValueError("--files must include notes.org and at least one empty file")
    per_group = math.ceil((files - 1) / GROUPS)
    groups = math.ceil((files - 1) / per_group)
    return groups, per_group


def fixture_manifest(files: int) -> dict:
    groups, per_group = topology(files)
    specification = {"schema": SCHEMA, "accepted_files": files, "empty_files": files - 1,
                     "groups": groups, "files_per_group": per_group, "notes": NOTES,
                     "empty_name": "d{group:03}/f{offset:04}"}
    specification["digest"] = hashlib.sha256(
        json.dumps(specification, sort_keys=True).encode()).hexdigest()
    return specification


def manifest_path(root: Path) -> Path:
    return root.parent / "manifest.json"


def generate_fixture(root: Path, files: int) -> dict:
    """Generate a bounded fixture at an explicitly supplied empty destination."""
    manifest = fixture_manifest(files)
    root.mkdir(parents=True, exist_ok=False)
    subprocess.run(["git", "init", "--quiet", "--initial-branch=main", "--template=", str(root)],
                   check=True, timeout=30,
                   env={**os.environ, "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"})
    (root / "notes.org").write_text(NOTES)
    per_group = manifest["files_per_group"]
    for group in range(manifest["groups"]):
        directory = root / f"d{group:03}"
        directory.mkdir()
        count = min(per_group, files - 1 - group * per_group)
        for offset in range(count):
            (directory / f"f{offset:04}").touch(exist_ok=False)
    manifest_path(root).write_text(json.dumps(manifest, indent=2) + "\n")
    return manifest


def verify_fixture(root: Path, files: int) -> dict:
    expected = fixture_manifest(files)
    observed = json.loads(manifest_path(root).read_text())
    if observed != expected or (root / "notes.org").read_text() != NOTES:
        raise ValueError("picker memory fixture manifest/content mismatch")
    if not (root / ".git").is_dir():
        raise ValueError("picker memory fixture lacks its Git root")
    expected_roots = {".git", "notes.org"} | {f"d{group:03}" for group in range(expected["groups"])}
    if {entry.name for entry in root.iterdir()} != expected_roots:
        raise ValueError("picker memory fixture has unexpected root entries")
    count = 1
    for group in range(expected["groups"]):
        directory = root / f"d{group:03}"
        wanted = min(expected["files_per_group"], files - 1 - group * expected["files_per_group"])
        with os.scandir(directory) as entries:
            actual = {entry.name for entry in entries if entry.is_file(follow_symlinks=False)}
        if actual != {f"f{offset:04}" for offset in range(wanted)}:
            raise ValueError(f"picker memory fixture group {group} has unexpected files")
        count += len(actual)
    if count != files:
        raise ValueError("picker memory fixture file count mismatch")
    return expected


def prepare_fixture(files: int, supplied: Path | None = None) -> tuple[Path, dict]:
    specification = fixture_manifest(files)
    root = (supplied if supplied is not None else
            FIXTURE_CACHE / specification["digest"] / "f").expanduser().resolve()
    if not root.exists():
        # Never create the bulk workload in /tmp or a session scratch directory.
        if CACHE.resolve() not in root.parents or "scratch" in root.relative_to(CACHE.resolve()).parts:
            raise ValueError("new bulk fixtures must live below ~/.cache/peregrine outside scratch")
        if manifest_path(root).exists():
            raise ValueError("refusing to replace an existing fixture manifest")
        generate_fixture(root, files)
    return root, verify_fixture(root, files)


def binary_digest(binary: Path) -> str:
    digest = hashlib.sha256()
    with binary.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def process_memory(pid: int) -> dict[str, int]:
    status = (Path("/proc") / str(pid) / "status").read_text()
    values = {name: int(value) for name, value in re.findall(
        r"^(VmRSS|VmHWM|VmSwap):\s+(\d+) kB$", status, re.MULTILINE)}
    if "VmRSS" not in values:
        raise ValueError("viewer process lacks Linux RSS observations")
    return values


def picker_state(rows: list[str]) -> tuple[int, int, str] | None:
    for row in rows:
        match = re.search(r"(\d+)/(\d+)\s+Find file\b(.*)$", row)
        if match:
            label = match[3]
            query = "" if label.rstrip().endswith(":") else label.rpartition(": ")[2].rstrip()
            return int(match[1]), int(match[2]), query
    return None


def settled_summary(samples: list[dict], *, baseline_kb: int | None = None) -> dict:
    tail = samples[-STABLE_SAMPLES:]
    rss = [sample["VmRSS"] for sample in samples]
    retained = [sample["VmRSS"] for sample in tail]
    result = {"samples": samples, "rss_min_kb": min(rss), "rss_max_kb": max(rss),
              "settled_min_kb": min(retained), "settled_max_kb": max(retained),
              "settled_median_kb": statistics.median(retained),
              "stable": len(tail) == STABLE_SAMPLES and max(retained) - min(retained) <= STABLE_SPREAD_KB,
              "elapsed_ms": samples[-1]["at_ms"]}
    if baseline_kb is not None:
        ceiling = baseline_kb + RETURN_TOLERANCE_KB
        result["return_ceiling_kb"] = ceiling
        result["returned"] = result["stable"] and max(retained) <= ceiling
        result["first_within_tolerance_ms"] = next(
            (sample["at_ms"] for sample in samples if sample["VmRSS"] <= ceiling), None)
    return result


def observe_memory(view, *, baseline_kb: int | None = None) -> dict:
    started = time.monotonic()
    deadline = started + SETTLE_SECONDS
    samples = []
    while True:
        now = time.monotonic()
        if view.process.poll() is not None:
            raise AssertionError("viewer exited before memory observation completed")
        samples.append({"at_ms": (now - started) * 1000, **process_memory(view.process.pid)})
        summary = settled_summary(samples, baseline_kb=baseline_kb)
        if summary["stable"] and (baseline_kb is None or summary["returned"]):
            return summary
        if now >= deadline:
            return summary
        next_sample = min(deadline, now + SAMPLE_SECONDS)
        while time.monotonic() < next_sample:
            view._read_frame(next_sample)


def exercise(binary: Path, root: Path, manifest: dict, width: int, scratch: Path,
             *, cold_source: bool = False) -> dict:
    from core_event_check import Viewer

    class TimedViewer(Viewer):
        last_frame_at = 0.0

        def _read_frame(self, deadline):
            completed = super()._read_frame(deadline)
            if completed:
                self.last_frame_at = time.monotonic()
            return completed

    files = [root / "notes.org"] if cold_source else [root / "d000/f0000", root / "notes.org"]
    with TimedViewer(binary, files, width, scratch, cwd=root) as view:
        warmup = None
        if not cold_source:
            view.wait_text("f0000", timeout=30)
            warmup = observe_memory(view)
            view.send(b"xbnotes.org\r")
        view.wait_for(lambda text: ORIGIN_MARKER in text and OUTSIDE_MARKER in text
                      and picker_state(view.rows()) is None and "Buffers:" not in text,
                      "complete baseline source", timeout=30)
        baseline = observe_memory(view)
        baseline_kb = int(baseline["settled_median_kb"])
        scenarios = []
        for name in ("cancel", "reopen-cancel", "accept-existing-and-narrow"):
            before = observe_memory(view)
            started = time.monotonic()
            view.execute("find-project-file")
            view.wait_for(lambda _text: picker_state(view.rows()) is not None
                          and picker_state(view.rows())[1:] == (manifest["accepted_files"], ""),
                          "complete full-count picker listing", timeout=180)
            opened_ms = (view.last_frame_at - started) * 1000
            opened = observe_memory(view)
            queries = []
            if name == "cancel":
                for keys, query, expected in (
                    (b"f", "f", manifest["empty_files"]),
                    (b" d000", "f d000", manifest["files_per_group"]),
                    (b"\x15", "", manifest["accepted_files"]),
                ):
                    sent = time.monotonic()
                    view.send(keys)
                    view.wait_for(lambda _text, query=query, expected=expected:
                                  picker_state(view.rows()) is not None
                                  and picker_state(view.rows())[1:] == (expected, query),
                                  f"completed picker query {query!r}", timeout=60)
                    queries.append({"query": query, "matched_files": expected,
                                    "completion_ms": (view.last_frame_at - sent) * 1000})
            if name == "accept-existing-and-narrow":
                sent = time.monotonic()
                view.send(b"notes.org")
                view.wait_for(lambda _text: picker_state(view.rows()) is not None
                              and picker_state(view.rows())[1:] == (1, "notes.org"),
                              "already-loaded notes.org selection", timeout=60)
                queries.append({"query": "notes.org", "matched_files": 1,
                                "completion_ms": (view.last_frame_at - sent) * 1000})
            closed_at = time.monotonic()
            view.send(b"\r" if name == "accept-existing-and-narrow" else b"\x07")
            view.wait_for(lambda text: picker_state(view.rows()) is None and ORIGIN_MARKER in text,
                          "closed picker presenting the retained source", timeout=30)
            closed_ms = (view.last_frame_at - closed_at) * 1000
            after = observe_memory(view, baseline_kb=baseline_kb)
            scenario = {"name": name, "before": before, "opened": opened, "after_close": after,
                        "open_full_count_ms": opened_ms, "queries": queries,
                        "close_completed_frame_ms": closed_ms}
            if name == "accept-existing-and-narrow":
                narrowed_at = time.monotonic()
                view.send(b"z")
                view.wait_for(lambda text: ORIGIN_MARKER in text and OUTSIDE_MARKER not in text,
                              "z narrowing of the same notes.org source", timeout=30)
                scenario["narrow_completed_frame_ms"] = (view.last_frame_at - narrowed_at) * 1000
                scenario["after_narrow"] = observe_memory(view, baseline_kb=baseline_kb)
            scenarios.append(scenario)
        return {"viewer_pid": view.process.pid, "source_warmup": warmup, "baseline": baseline,
                "return_tolerance_kb": RETURN_TOLERANCE_KB, "scenarios": scenarios,
                "returned_all": all(scenario["after_close"]["returned"] and
                                    scenario.get("after_narrow", {"returned": True})["returned"]
                                    for scenario in scenarios)}


class HelperTests(unittest.TestCase):
    def test_small_fixture_is_exact_and_reusable(self):
        with tempfile.TemporaryDirectory(prefix="picker-memory-small-") as temporary:
            root = Path(temporary) / "f"
            manifest = generate_fixture(root, 17)
            self.assertEqual(verify_fixture(root, 17), manifest)
            self.assertEqual(manifest["accepted_files"], 17)
            self.assertEqual(manifest["empty_files"], 16)
            self.assertEqual((root / "notes.org").read_text(), NOTES)
            (root / "d000" / "extra").touch()
            with self.assertRaises(ValueError):
                verify_fixture(root, 17)
            (root / "d000" / "extra").unlink()
            (root / "d000" / "f0000").unlink()
            with self.assertRaises(ValueError):
                verify_fixture(root, 17)

    def test_parser_and_settled_return_gate(self):
        self.assertEqual(picker_state(["1/400000  Find file (...): f d000"]), (1, 400000, "f d000"))
        self.assertEqual(picker_state(["1/400000  Find file (...):"]), (1, 400000, ""))
        self.assertIsNone(picker_state([ORIGIN_MARKER]))
        samples = [{"at_ms": index * 100, "VmRSS": 10000, "VmHWM": 500000}
                   for index in range(STABLE_SAMPLES)]
        self.assertTrue(settled_summary(samples, baseline_kb=9000)["returned"])
        for sample in samples:
            sample["VmRSS"] = 9000 + RETURN_TOLERANCE_KB + 1
        self.assertFalse(settled_summary(samples, baseline_kb=9000)["returned"])


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--files", type=int, default=400000)
    parser.add_argument("--width", type=int, default=100)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--fixture", type=Path)
    parser.add_argument("--require-return", action="store_true")
    parser.add_argument("--prepare-only", action="store_true")
    parser.add_argument("--cold-source", action="store_true",
                        help="diagnose shared source-cache initialization after an Org-only baseline")
    args = parser.parse_args()
    if not args.prepare_only and (args.binary is None or args.out is None):
        parser.error("--binary and --out are required unless --prepare-only is used")
    root, manifest = prepare_fixture(args.files, args.fixture)
    if args.prepare_only:
        print(json.dumps({"fixture": str(root), **manifest}, indent=2))
        return
    binary = args.binary.expanduser().resolve()
    receipt = {"schema": 1, "binary": str(binary), "binary_sha256": binary_digest(binary),
               "fixture": str(root), "fixture_digest": manifest["digest"],
               "accepted_files": args.files, "width": args.width, "height": 30,
               "return_tolerance_kb": RETURN_TOLERANCE_KB, "settle_seconds": SETTLE_SECONDS,
               "baseline_policy": "cold-org-only" if args.cold_source else "source-assets-warmed",
               "load_average": list(os.getloadavg()),
               "limits": "Process RSS, not logical ownership; PTY completion includes scheduling/emulation. "
                         "No page-cache flush, physical display or SSH measurement."}
    scratch_parent = CACHE / "scratch"
    scratch_parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="picker-memory-", dir=scratch_parent) as temporary:
        receipt.update(exercise(binary, root, manifest, args.width, Path(temporary),
                                cold_source=args.cold_source))
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(receipt, indent=2) + "\n")
    print(json.dumps({"out": str(args.out), "binary_sha256": receipt["binary_sha256"],
                      "baseline_kb": receipt["baseline"]["settled_median_kb"],
                      "returned_all": receipt["returned_all"]}))
    if args.require_return and not receipt["returned_all"]:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
