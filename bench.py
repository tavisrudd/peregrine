#!/usr/bin/env python3
"""Reproduce the Org preview spike's feature and end-to-end timing checks."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import statistics
import subprocess
import sys
import tempfile
import time


SPIKE = Path(__file__).resolve().parent
PROFILE = SPIKE.parents[1]
sys.path.insert(0, str(PROFILE / "bin"))
import card_finder  # noqa: E402


def measure(command: list[str], repeats: int, env: dict[str, str] | None = None) -> dict[str, float]:
    samples = []
    for _ in range(repeats):
        start = time.perf_counter_ns()
        subprocess.run(command, check=True, capture_output=True, env=env)
        samples.append((time.perf_counter_ns() - start) / 1_000_000)
    return {"median_ms": round(statistics.median(samples), 2),
            "min_ms": round(min(samples), 2), "max_ms": round(max(samples), 2),
            "samples": len(samples)}


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("card", type=Path)
    parser.add_argument("document", type=Path)
    args = parser.parse_args()
    card = args.card.resolve()
    document = args.document.resolve()
    binary = SPIKE / "target/release/c-org-preview-spike"
    if not binary.is_file():
        parser.error("build the spike first: cargo build --release")
    emacs = PROFILE / "emacs/org-preview.el"

    checks = {}
    for name, path in (("card", card), ("document", document)):
        source = path.read_text()
        rust = subprocess.run([str(binary), str(path), "--plain"], check=True,
                              capture_output=True, text=True).stdout
        elisp = subprocess.run(["emacs", "-Q", "--batch", "-l", str(emacs),
                                "--eval", "(c/org-preview-cli)"],
                               env=dict(os.environ, C_ORG_FILE=str(path), C_ORG_WIDTH="76"),
                               check=True, capture_output=True, text=True).stdout
        labels = re.findall(r"\[\[[^]\n]+\]\[([^]\n]+)\]\]", source)
        checks[name] = {
            "rust_lines": len(rust.splitlines()), "emacs_lines": len(elisp.splitlines()),
            "heading_present": (path.parent.name in rust and path.parent.name in elisp)
            if name == "card" else ("Layout" in rust and "Layout" in elisp),
            "drawers_hidden": ":PROPERTIES:" not in rust and ":LOGBOOK:" not in rust,
            "meta_hidden": "Secret bookkeeping" not in rust and "\n* meta\n" not in rust,
            "link_labels_retained": all(label in rust for label in labels),
            "emacs_link_labels_retained": all(label in elisp for label in labels),
            "checklists_rust": len(re.findall(r"- \[[ X-]\]", rust)),
            "checklists_emacs": len(re.findall(r"- \[[ X-]\]", elisp)),
        }

    card_root = card.parents[2]
    finder = [sys.executable, str(PROFILE / "bin/card_finder.py"),
              "--root", str(card_root), "preview-card", card.parent.name]
    with tempfile.TemporaryDirectory() as cache:
        env = dict(os.environ, XDG_CACHE_HOME=cache, FZF_PREVIEW_COLUMNS="80")
        subprocess.run(finder, check=True, capture_output=True, env=env)
        timings = {
            "rust_full_process": measure([str(binary), str(card)], 50),
            "python_cached_preview": measure(finder, 30, env),
            "emacs_batch": measure(
                ["emacs", "-Q", "--batch", "-l", str(emacs),
                 "--eval", "(c/org-preview-cli)"], 5,
                dict(os.environ, C_ORG_FILE=str(card), C_ORG_WIDTH="76")),
        }
    with tempfile.TemporaryDirectory() as cache:
        os.environ["XDG_CACHE_HOME"] = cache
        start = time.perf_counter_ns()
        with card_finder._preview_daemon():
            timings["daemon_start_ms"] = round((time.perf_counter_ns() - start) / 1_000_000, 2)
            timings["daemon_ready"] = bool(os.environ.get("C_ORG_PREVIEW_SERVER"))
            if timings["daemon_ready"]:
                samples = []
                for index in range(6):
                    env = dict(os.environ, FZF_PREVIEW_COLUMNS=str(81 + index))
                    start = time.perf_counter_ns()
                    subprocess.run(finder, check=True, capture_output=True, env=env)
                    samples.append((time.perf_counter_ns() - start) / 1_000_000)
                timings["daemon_uncached_first_ms"] = round(samples[0], 2)
                timings["daemon_uncached_later_median_ms"] = round(statistics.median(samples[1:]), 2)

    render = subprocess.run([str(binary), str(document), "--bench", "1000"],
                            check=True, capture_output=True, text=True)
    timings["rust_in_process_1000"] = render.stderr.strip()
    print(json.dumps({"checks": checks, "timings": timings}, indent=2))


if __name__ == "__main__":
    main()
