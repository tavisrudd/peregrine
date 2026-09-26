#!/usr/bin/env python3
"""Replay native Org preview checks and full-process timings."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import statistics
import subprocess
import sys
import time


SPIKE = Path(__file__).resolve().parent
PROFILE = SPIKE.parents[1]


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
    binary = SPIKE / "target/release/c-org-preview"
    if not binary.is_file():
        parser.error("build the renderer first: cargo build --release")

    checks = {}
    for name, path in (("card", card), ("document", document)):
        source = path.read_text()
        rust = subprocess.run([str(binary), str(path), "--plain"], check=True,
                              capture_output=True, text=True).stdout
        colored = subprocess.run([str(binary), str(path)], check=True,
                                 capture_output=True, text=True).stdout
        labels = re.findall(r"\[\[[^]\n]+\]\[([^]\n]+)\]\]", source)
        checks[name] = {
            "rendered_lines": len(rust.splitlines()),
            "drawers_hidden": ":PROPERTIES:" not in rust and ":LOGBOOK:" not in rust,
            "meta_hidden": "\nCOMMENT meta\n" not in rust and "\nmeta\n" not in rust,
            "link_labels_retained": all(label in rust for label in labels),
            "checklists": len(re.findall(r"– \[[ X-]\]", rust)),
            "ansi_color": "\x1b[" in colored,
        }

    card_root = card.parents[2]
    finder = [sys.executable, str(PROFILE / "bin/card_finder.py"),
              "--root", str(card_root), "preview-card", card.parent.name]
    env = dict(os.environ, C_ORG_PREVIEW_RUST=str(binary), FZF_PREVIEW_COLUMNS="80")
    subprocess.run(finder, check=True, capture_output=True, env=env)
    timings = {
        "native_full_process": measure([str(binary), str(card)], 50),
        "python_preview_command": measure(finder, 30, env),
    }
    render = subprocess.run([str(binary), str(document), "--bench", "1000"],
                            check=True, capture_output=True, text=True)
    timings["native_in_process_1000"] = render.stderr.strip()
    print(json.dumps({"checks": checks, "timings": timings}, indent=2))


if __name__ == "__main__":
    main()
