#!/usr/bin/env python3
"""Check directory mode through completed PTY frames and report observed latency.

Requires Python with pyte. Fixtures and output stay under the org-view cache.
These wall observations include terminal replay and host scheduling; they are
not CPU counters or a cold-cache claim. The shared-path comparison is bench_ab.py.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import statistics
import tempfile
import time

from core_event_check import Viewer


def fixture(root: Path, kind: str, files: int, depth: int) -> tuple[Path, str]:
    root.mkdir()
    start = root / "start.org"
    start.write_text("* Start\nDirectory check origin.\n")
    if kind == "wide":
        for index in range(files):
            folder = root / f"branch-{index % 30:02}"
            folder.mkdir(exist_ok=True)
            (folder / f"file-{index:05}.org").write_text("* Entry\nBody.\n")
        folder = root / "branch-29"
        folder.mkdir(exist_ok=True)
        query = "needle branch-29"
    else:
        folder = root
        for level in range(depth):
            folder = folder / f"d{level:02}"
            folder.mkdir()
            (folder / "context.org").write_text("* Context\nBody.\n")
        query = f"needle d{depth - 1:02}"
    (folder / "needle.org").write_text("* Preview needle\nDirectory preview body.\n")
    return start, query


def rss(pid: int) -> dict[str, int]:
    wanted = {"VmRSS", "VmHWM"}
    return {
        line.split(":", 1)[0]: int(line.split()[1])
        for line in Path(f"/proc/{pid}/status").read_text().splitlines()
        if line.split(":", 1)[0] in wanted
    }


def exercise(binary: Path, start: Path, query: str, width: int, scratch: Path) -> dict:
    scratch.mkdir()
    view = Viewer(binary, [start], width, scratch)
    try:
        view.wait_text("Directory check origin.")
        began = time.monotonic()
        view.execute("directory-mode")
        view.wait_for(lambda screen: "Directory:" in screen and "matches" in screen,
                      "usable directory tree", timeout=20)
        initial_ms = (time.monotonic() - began) * 1000
        began = time.monotonic()
        view.send(query.encode())
        view.wait_for(lambda screen: f"Directory: {query}" in screen
                      and "1 matches" in screen and "needle.org" in screen,
                      "filtered directory tree")
        query_ms = (time.monotonic() - began) * 1000
        view.wait_text("Directory preview body.")
        preview_ms = (time.monotonic() - began) * 1000
        memory = rss(view.process.pid)

        # Clear, replace and accept without waiting for the new projection.
        view.send(b"\x15" + " ".join(reversed(query.split())).encode() + b"\r")
        view.wait_for(lambda screen: "Directory:" not in screen
                      and "Directory preview body." in screen, "single-Enter open")
        view.send(b"q")
        reverse = " ".join(reversed(query.split()))
        view.wait_for(lambda screen: f"Directory: {reverse}" in screen
                      and "Directory preview body." in screen, "retained return and preview")
        view.resize(54 if width == 100 else 100,
                    lambda screen: f"Directory: {reverse}" in screen
                    and "Directory preview body." in screen)
        view.resize(width, lambda screen: f"Directory: {reverse}" in screen
                    and "Directory preview body." in screen)

        # Cancellation must clear the query and leave the directory installed.
        began = time.monotonic()
        view.send(b"\x07")
        view.wait_for(lambda screen: "Directory:" in screen and reverse not in screen,
                      "cancelled query")
        cancel_ms = (time.monotonic() - began) * 1000
        return {"initial_ms": initial_ms, "query_ms": query_ms,
                "preview_ms": preview_ms, "cancel_ms": cancel_ms, **memory}
    finally:
        view.close()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--files", type=int, default=6000)
    parser.add_argument("--depth", type=int, default=64)
    parser.add_argument("--rounds", type=int, default=3)
    args = parser.parse_args()
    if args.files < 30 or not 1 <= args.depth < 128 or args.rounds < 1:
        parser.error("need files >= 30, 1 <= depth < 128, rounds >= 1")
    cache = Path.home() / ".cache/org-view"
    cache.mkdir(parents=True, exist_ok=True)
    report = {"binary": str(args.binary.resolve()), "files": args.files,
              "depth": args.depth, "observations": []}
    with tempfile.TemporaryDirectory(prefix="directory-check-", dir=cache) as temp:
        root = Path(temp)
        for kind in ("wide", "deep"):
            start, query = fixture(root / kind, kind, args.files, args.depth)
            for width in (100, 54):
                exercise(args.binary.resolve(), start, query, width, root / f"warm-{kind}-{width}")
                rows = [exercise(args.binary.resolve(), start, query, width,
                                 root / f"{kind}-{width}-{round_}")
                        for round_ in range(args.rounds)]
                report["observations"].append({"kind": kind, "width": width,
                    "samples": rows, "median": {key: statistics.median(row[key] for row in rows)
                                                 for key in rows[0]}})
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
