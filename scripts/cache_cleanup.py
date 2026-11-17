#!/usr/bin/env python3
"""Remove stale build and benchmark leftovers from the peregrine cache.

Below the size threshold (default 60 GiB) nothing is removed. Above it, an
entry is removed only when it is idle for three days or belongs to a closed
card, and never when a started or waiting card names it. Deletion goes through
written lists of exact absolute paths: `rm --one-file-system -r` for plain
paths and `git worktree remove --force` for git worktrees.

    scripts/cache_cleanup.py --dry-run     # table of candidates, removes nothing
    scripts/cache_cleanup.py               # supervisor close-out step
"""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import re
import subprocess
import sys
import time

GIB = 1024**3
IDLE_DAYS = 3.0
MTIME_DEPTH = 2
# Cache children never listed as candidates, whatever their age.
PROTECTED_TOP = {"supervisor", "browser-automation", "peregrine-fixtures"}
CARD_RE = re.compile(r"claude-C(\d+)", re.IGNORECASE)
HEX_RE = re.compile(r"(?<![0-9a-f])[0-9a-f]{12}(?![0-9a-f])")
LIST_ITEM = re.compile(r"^- (C\d+)\b")


def run(argv: list[str]) -> str:
    done = subprocess.run(argv, capture_output=True, text=True)
    if done.returncode != 0:
        raise SystemExit(f"{' '.join(argv)} failed: {done.stderr.strip()}")
    return done.stdout


def card_ids(c_cmd: str, repo: Path, state: str) -> set[str]:
    """Card IDs under the `** <state>` section of `c list`, nothing else."""
    out = run([c_cmd, "--root", str(repo), "list", "--state", state, "--limit", "100000", "--print"])
    ids: set[str] = set()
    inside = False
    for line in out.splitlines():
        if line.startswith("** "):
            inside = line.split()[1] == state
        elif inside and (m := LIST_ITEM.match(line)):
            ids.add(m.group(1))
    return ids


def latest_mtime(path: Path, depth: int = MTIME_DEPTH) -> float:
    try:
        newest = path.lstat().st_mtime
        if depth > 0 and path.is_dir() and not path.is_symlink():
            with os.scandir(path) as it:
                for entry in it:
                    newest = max(newest, latest_mtime(Path(entry.path), depth - 1))
    except OSError:
        pass
    return newest


def du_bytes(path: Path) -> int:
    done = subprocess.run(["du", "-sk", "--", str(path)], capture_output=True, text=True)
    first = done.stdout.split()
    return int(first[0]) * 1024 if first else 0


def human(n: int) -> str:
    return f"{n / GIB:.2f} GiB" if n >= GIB // 10 else f"{n / 1024**2:.1f} MiB"


class Cleaner:
    def __init__(self, args: argparse.Namespace) -> None:
        self.root = Path(args.root).expanduser().resolve()
        self.repo = Path(args.repo).expanduser()
        self.c_cmd, self.git_cmd = args.c_cmd, args.git_cmd
        self.now = args.now if args.now is not None else time.time()
        self.idle = args.idle_days * 86400
        self.threshold = int(args.threshold_gb * GIB)
        self.keep_paths = [Path.cwd().resolve(), Path(__file__).resolve().parent]
        started = card_ids(self.c_cmd, self.repo, "started")
        waiting = card_ids(self.c_cmd, self.repo, "waiting")
        self.live = started | waiting
        self.closed = card_ids(self.c_cmd, self.repo, "done") | card_ids(self.c_cmd, self.repo, "cancelled")
        self.card_text = self._live_card_text()
        self.worktrees = self._worktrees()

    def _live_card_text(self) -> str:
        parts = []
        for cid in sorted(self.live):
            for f in sorted((self.repo / "notes" / cid).rglob("*")):
                if f.is_file():
                    parts.append(f.read_text(errors="replace"))
        return "\n".join(parts)

    def _worktrees(self) -> dict[Path, str]:
        """Resolved worktree path -> branch name, or '' when detached."""
        out = run([self.git_cmd, "-C", str(self.repo), "worktree", "list", "--porcelain"])
        found: dict[Path, str] = {}
        path: Path | None = None
        for line in out.splitlines():
            if line.startswith("worktree "):
                path = Path(line[9:]).resolve()
                found[path] = ""
            elif line.startswith("branch ") and path is not None:
                found[path] = line[7:].removeprefix("refs/heads/")
        return found

    def named_by_live_card(self, path: Path) -> str | None:
        name = path.name
        for token in {str(path), name, *HEX_RE.findall(name)}:
            if token in self.card_text:
                return token
        return None

    def card_of(self, name: str) -> str | None:
        m = CARD_RE.search(name)
        return f"C{m.group(1)}" if m else None

    def classify(self, path: Path, top: str) -> tuple[str, bool] | None:
        """Return (reason, is_worktree) when `path` may go, else None."""
        name = path.name
        if path.is_symlink() or name == "shared" and top == "target":
            return None
        if self.named_by_live_card(path):
            return None
        if any(path == k or path in k.parents for k in self.keep_paths):
            return None
        card = self.card_of(name)
        if card in self.live:
            return None
        is_worktree = path in self.worktrees
        if top == "worktrees" and not (name.startswith("fast-") or card):
            return None
        if is_worktree:
            if self.card_of(self.worktrees[path].replace("/", "-")) in self.live:
                return None
            status = subprocess.run(
                [self.git_cmd, "-C", str(path), "status", "--porcelain"], capture_output=True, text=True
            )
            if status.returncode != 0 or status.stdout.strip():
                return None  # uncommitted work or unreadable: keep
        if card in self.closed:
            return f"closed card {card}", is_worktree
        age = self.now - latest_mtime(path)
        if age >= self.idle:
            return f"idle {age / 86400:.1f} days", is_worktree
        return None

    def candidates(self) -> list[tuple[Path, str, bool]]:
        found = []
        for top in sorted(os.listdir(self.root)):
            if top in PROTECTED_TOP:
                continue
            base = self.root / top
            if top in {"fast-target", "worktrees", "bin", "target", "ab", "tmp"} and base.is_dir():
                paths = [(base / n, top) for n in sorted(os.listdir(base))]
            elif top.startswith(("target-", "claude-C")) and base.is_dir():
                paths = [(base, top)]
            else:
                continue
            for path, group in paths:
                if group == "bin" and path.name == "MANIFEST.tsv":
                    continue
                if group == "worktrees" and path.name.endswith(".lock"):
                    continue
                if verdict := self.classify(path, group):
                    found.append((path, verdict[0], verdict[1]))
        # A worktree lock file goes with its worktree, or alone once idle.
        gone = {p for p, _, _ in found}
        wt_dir = self.root / "worktrees"
        for lock in sorted(wt_dir.glob("*.lock")) if wt_dir.is_dir() else []:
            sibling = lock.with_name(lock.name.removesuffix(".lock"))
            if sibling in gone:
                found.append((lock, "lock of removed worktree", False))
            elif not sibling.exists() and not self.named_by_live_card(lock):
                age = self.now - latest_mtime(lock)
                if age >= self.idle:
                    found.append((lock, f"idle {age / 86400:.1f} days", False))
        return found

    def check_listed(self, path: Path) -> None:
        if path == self.root or self.root not in path.parents:
            raise SystemExit(f"refusing path outside the cache root: {path}")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--dry-run", action="store_true", help="print the table, remove nothing")
    ap.add_argument("--root", default="~/.cache/peregrine", help="cache root (tests use a fake tree)")
    ap.add_argument("--repo", default="~/src/peregrine", help="main checkout holding notes/ and git worktrees")
    ap.add_argument("--threshold-gb", type=float, default=60.0, help="clean only when the cache is larger (GiB)")
    ap.add_argument("--idle-days", type=float, default=IDLE_DAYS)
    ap.add_argument("--now", type=float, help="epoch seconds standing in for the current time (tests)")
    ap.add_argument("--list-dir", help="where the real run writes its path lists (default: ROOT/tmp)")
    ap.add_argument("--c-cmd", default="c")
    ap.add_argument("--git-cmd", default="git")
    args = ap.parse_args(argv)

    cleaner = Cleaner(args)
    size = du_bytes(cleaner.root)
    print(f"cache {cleaner.root}: {human(size)}, threshold {human(cleaner.threshold)}")
    if size <= cleaner.threshold:
        print("below threshold: nothing removed")
        return 0

    rows = [(du_bytes(p), p, why, wt) for p, why, wt in cleaner.candidates()]
    rows.sort(key=lambda r: (-r[0], str(r[1])))
    width = max((len(str(p)) for _, p, _, _ in rows), default=4)
    print(f"{'size':>10}  {'path':<{width}}  reason")
    for nbytes, path, why, wt in rows:
        print(f"{human(nbytes):>10}  {str(path):<{width}}  {why}{' (worktree)' if wt else ''}")
    totals: dict[str, int] = {}
    for nbytes, path, why, _ in rows:
        key = f"{path.parent.name if path.parent != cleaner.root else path.name}: {why.split()[0]}"
        totals[key] = totals.get(key, 0) + nbytes
    for key, nbytes in sorted(totals.items()):
        print(f"total {key:<28} {human(nbytes)}")
    freed = sum(r[0] for r in rows)
    print(f"total removable: {human(freed)} in {len(rows)} paths; cache would be {human(size - freed)}")
    if args.dry_run or not rows:
        print("dry run: nothing removed" if args.dry_run else "nothing to remove")
        return 0

    for _, path, _, _ in rows:
        cleaner.check_listed(path)
    list_dir = Path(args.list_dir) if args.list_dir else cleaner.root / "tmp"
    list_dir.mkdir(parents=True, exist_ok=True)
    stamp = time.strftime("%Y%m%dT%H%M%S", time.localtime(cleaner.now))
    rm_list = list_dir / f"cache-cleanup-{stamp}.rm.list"
    wt_list = list_dir / f"cache-cleanup-{stamp}.worktrees.list"
    rm_list.write_text("".join(f"{p}\n" for _, p, _, wt in rows if not wt))
    wt_list.write_text("".join(f"{p}\n" for _, p, _, wt in rows if wt))
    print(f"lists: {rm_list} {wt_list}")
    for line in wt_list.read_text().splitlines():
        subprocess.run([cleaner.git_cmd, "-C", str(cleaner.repo), "worktree", "remove", "--force", line], check=False)
    subprocess.run([cleaner.git_cmd, "-C", str(cleaner.repo), "worktree", "prune"], check=False)
    if rm_list.stat().st_size:
        subprocess.run(["xargs", "-d", "\n", "-a", str(rm_list), "rm", "--one-file-system", "-r", "--"], check=True)
    print(f"cache now {human(du_bytes(cleaner.root))}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
