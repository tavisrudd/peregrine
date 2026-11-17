#!/usr/bin/env python3
"""Build persistent incremental arms and run the existing quick instruction gate.

An arm whose build inputs match a retained build is reused; --aa forces two
independent builds for calibrating build nondeterminism."""

from __future__ import annotations

import argparse
from pathlib import Path
import re
import subprocess
import sys


def retain(repo: Path, revision: str, arm: str, independent: bool = False) -> tuple[Path, str]:
    result = subprocess.run(
        [
            str(repo / "scripts/retain-bin.sh"),
            revision,
            "--fast-arm",
            arm,
            *(["--independent"] if independent else []),
        ],
        cwd=repo,
        text=True,
        stdout=subprocess.PIPE,
        check=True,
    )
    print(result.stdout, end="", flush=True)
    paths = [
        Path(line.split(": ", 1)[1])
        for line in result.stdout.splitlines()
        if line.startswith(("retained: ", "already retained: "))
    ]
    if len(paths) != 1:
        raise ValueError(f"expected one {arm} artifact, got {paths}")
    identity = re.fullmatch(
        rf"peregrine-tree[0-9a-f]+-bench-fast-([0-9a-f]{{12}})(?:-{arm})?-native", paths[0].name
    )
    if identity is None:
        raise ValueError(f"unexpected fast artifact identity: {paths[0]}")
    return paths[0], identity[1]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("control", help="committed control revision")
    parser.add_argument("candidate", nargs="?", default="HEAD")
    parser.add_argument("--cpu", type=int, default=18)
    parser.add_argument("--label", default="fast")
    parser.add_argument(
        "--aa",
        action="store_true",
        help="A/A calibration: build both arms independently instead of reusing "
        "a retained build with identical inputs",
    )
    args = parser.parse_args()
    repo = Path(__file__).resolve().parent.parent
    try:
        control, control_key = retain(repo, args.control, "control", args.aa)
        candidate, candidate_key = retain(repo, args.candidate, "candidate", args.aa)
        if control_key != candidate_key:
            raise ValueError("fast arms have different compilers, profiles or target CPUs")
    except subprocess.CalledProcessError as error:
        return error.returncode
    except ValueError as error:
        print(error, file=sys.stderr)
        return 2
    return subprocess.call(
        [
            sys.executable,
            str(repo / "scripts/bench_ab.py"),
            str(control),
            str(candidate),
            "--motion-quick",
            "--motion-wait-mode", "kernel",
            "--cpu", str(args.cpu),
            "--label", args.label,
        ],
        cwd=repo,
    )


if __name__ == "__main__":
    raise SystemExit(main())
