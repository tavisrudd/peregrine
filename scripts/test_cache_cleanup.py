"""Cache cleanup tests on a fake cache tree with stub `c` and `git`; no real cache is touched."""

from __future__ import annotations

import io
from contextlib import redirect_stdout
import os
from pathlib import Path
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cache_cleanup  # noqa: E402

DAY = 86400
C_STUB = """#!/bin/sh
# argv: --root REPO list --state STATE ...
case "$5" in
  started) printf '* peregrine :: cards:1\\n** started 1\\n- C2000 Live card\\n** Branch work\\n- C2000\\n' ;;
  waiting) printf '** waiting 0\\n' ;;
  done) printf '** done 2\\n- C1 Old\\n- C2 Older\\n' ;;
  cancelled) printf '** cancelled 0\\n' ;;
esac
"""
GIT_STUB = """#!/bin/sh
# stub: `-C DIR worktree list --porcelain`, `-C DIR status --porcelain`, `worktree remove --force P`, `worktree prune`
echo "$@" >> "$STUB_LOG"
case "$3" in
  worktree)
    case "$4" in
      list) cat "$STUB_WORKTREES" ;;
      remove) rm -rf -- "$6" ;;
    esac ;;
esac
"""


class CleanupTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="cleanup-test-")
        base = Path(self.temp.name).resolve()
        self.root = base / "cache"
        self.repo = base / "repo"
        for d in ("fast-target", "worktrees", "bin", "target", "tmp", "supervisor"):
            (self.root / d).mkdir(parents=True)
        (self.repo / "notes" / "C2000").mkdir(parents=True)
        (self.repo / "notes" / "C2000" / "index.org").write_text("Uses ee00000000ee and bin/keepme-control.\n")
        self.log = base / "stub.log"
        tools = base / "tools"
        tools.mkdir()
        for name, body in (("c", C_STUB), ("git", GIT_STUB)):
            (tools / name).write_text(body)
            (tools / name).chmod(0o755)
        self.tools = tools
        self.worktree_list = base / "worktrees.txt"
        os.environ["STUB_LOG"] = str(self.log)
        os.environ["STUB_WORKTREES"] = str(self.worktree_list)
        self.old = time.time() - 10 * DAY
        self.make("fast-target/aa0000000001", old=True)  # old bench target
        self.make("fast-target/bb0000000002", old=False)  # fresh bench target
        self.make("fast-target/ee00000000ee", old=True)  # old, but an active card names it
        self.make("target/claude-C1", old=False)  # fresh target of a closed card
        self.make("target/claude-C2000", old=True)  # target of the live card
        self.make("target/shared", old=True)  # shared dependency target, never removed
        self.make("bin/keepme-control", old=True)  # retained binary an active card names
        self.make("bin/dropme-control", old=True)
        self.make("supervisor/state", old=True)
        wt_old = self.make("worktrees/fast-aa0000000001-candidate", old=True)
        wt_closed = self.make("worktrees/claude-C2", old=False)
        wt_live = self.make("worktrees/claude-C2000", old=True)
        self.make("worktrees/fast-aa0000000001-candidate.lock", old=False)
        entries = [(self.repo, "main"), (wt_old, ""), (wt_closed, "claude/C2"), (wt_live, "claude/C2000")]
        self.worktree_list.write_text(
            "".join(f"worktree {p}\nHEAD abc\n{'branch refs/heads/' + b if b else 'detached'}\n\n" for p, b in entries)
        )

    def tearDown(self) -> None:
        self.temp.cleanup()

    def make(self, rel: str, old: bool) -> Path:
        path = self.root / rel
        if rel.endswith(".lock"):
            path.write_text("x")
        else:
            path.mkdir(parents=True)
            (path / "blob").write_bytes(b"x" * 4096)
        if old:
            for p in [path, *path.rglob("*")]:
                os.utime(p, (self.old, self.old))
        return path

    def run_cleanup(self, *extra: str) -> str:
        args = ["--root", str(self.root), "--repo", str(self.repo), "--c-cmd", str(self.tools / "c"),
                "--git-cmd", str(self.tools / "git"), *extra]
        out = io.StringIO()
        with redirect_stdout(out):
            cache_cleanup.main(args)
        return out.getvalue()

    def survivors(self) -> set[str]:
        return {str(p.relative_to(self.root)) for d in ("fast-target", "target", "bin", "worktrees", "supervisor")
                for p in (self.root / d).iterdir()}

    def test_below_threshold_removes_nothing(self) -> None:
        before = self.survivors()
        out = self.run_cleanup("--threshold-gb", "60")
        self.assertIn("below threshold: nothing removed", out)
        self.assertEqual(before, self.survivors())

    def test_dry_run_lists_without_removing(self) -> None:
        before = self.survivors()
        out = self.run_cleanup("--threshold-gb", "0.0000001", "--dry-run")
        self.assertIn("fast-target/aa0000000001", out)
        self.assertIn("closed card C1", out)
        self.assertEqual(before, self.survivors())
        self.assertFalse(list((self.root / "tmp").glob("cache-cleanup-*")))

    def test_above_threshold_removes_only_eligible_paths(self) -> None:
        out = self.run_cleanup("--threshold-gb", "0.0000001")
        self.assertEqual(
            {
                "fast-target/bb0000000002",
                "fast-target/ee00000000ee",
                "target/claude-C2000",
                "target/shared",
                "bin/keepme-control",
                "worktrees/claude-C2000",
                "supervisor/state",
            },
            self.survivors(),
            out,
        )
        calls = self.log.read_text()
        self.assertIn(f"worktree remove --force {self.root}/worktrees/claude-C2", calls)
        self.assertIn(f"worktree remove --force {self.root}/worktrees/fast-aa0000000001-candidate", calls)
        self.assertNotIn("remove --force " + str(self.root / "worktrees" / "claude-C2000"), calls)
        lists = sorted((self.root / "tmp").glob("cache-cleanup-*"))
        self.assertEqual(2, len(lists))

    def test_dirty_worktree_is_kept(self) -> None:
        (self.tools / "git").write_text(GIT_STUB.replace(
            "case \"$3\" in", "[ \"$3\" = status ] && echo ' M file'\ncase \"$3\" in", 1))
        self.run_cleanup("--threshold-gb", "0.0000001")
        self.assertTrue((self.root / "worktrees" / "claude-C2").exists())


if __name__ == "__main__":
    unittest.main()
