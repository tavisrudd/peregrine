"""`scripts/test-ledger` tests with a fake cargo; nothing is built."""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parent / "test-ledger"


class LedgerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="ledger-test-")
        base = Path(self.temp.name)
        self.repo = base / "repo"
        (self.repo / "scripts").mkdir(parents=True)
        (self.repo / "src").mkdir()
        (self.repo / "notes").mkdir()
        shutil.copy(SCRIPT, self.repo / "scripts" / "test-ledger")
        (self.repo / "src" / "lib.rs").write_text("fn a() {}\n")
        (self.repo / "notes" / "card.org").write_text("* card\n")
        (self.repo / "notes" / "log.md").write_text("log\n")
        (self.repo / ".gitignore").write_text("target/\n")
        self.git("init", "-q")
        self.git("add", ".")
        self.git("-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "init")
        self.calls = base / "calls.log"
        self.fail_flag = base / "fail"
        fake = base / "fake-cargo"
        fake.write_text(
            f'#!/bin/sh\necho "$@" >> {self.calls}\n[ -e {self.fail_flag} ] && exit 1\nexit 0\n'
        )
        fake.chmod(0o755)
        self.env = dict(
            os.environ,
            PERE_TEST_LEDGER_CARGO=str(fake),
            PERE_TEST_LEDGER_DIR=str(base / "ledger"),
        )

    def tearDown(self) -> None:
        self.temp.cleanup()

    def git(self, *args: str) -> None:
        subprocess.run(["git", "-C", str(self.repo), *args], check=True)

    def ledger(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [str(self.repo / "scripts" / "test-ledger"), *args],
            cwd=self.repo,
            env=self.env,
            capture_output=True,
            text=True,
        )

    def runs(self) -> list[str]:
        return self.calls.read_text().splitlines() if self.calls.exists() else []

    def test_identical_tree_skips(self) -> None:
        self.assertEqual(self.ledger().returncode, 0)
        self.assertEqual(self.runs(), ["test --workspace"])
        again = self.ledger()
        self.assertEqual(again.returncode, 0)
        self.assertIn("already passed", again.stdout)
        self.assertEqual(len(self.runs()), 1)

    def test_commit_without_content_change_still_skips(self) -> None:
        self.ledger()
        (self.repo / "notes" / "log.md").write_text("more\n")
        self.git("add", ".")
        self.git("-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "notes")
        self.ledger()
        self.assertEqual(len(self.runs()), 1)

    def test_key_input_change_runs_full_suite(self) -> None:
        self.ledger()
        (self.repo / "src" / "lib.rs").write_text("fn b() {}\n")  # dirty tracked
        self.ledger()
        (self.repo / "src" / "new.rs").write_text("fn c() {}\n")  # untracked
        self.ledger()
        self.assertEqual(self.runs(), ["test --workspace"] * 3)
        self.ledger()
        self.assertEqual(len(self.runs()), 3)

    def test_org_only_change_runs_corpus_filter(self) -> None:
        self.ledger()
        (self.repo / "notes" / "card.org").write_text("* card changed\n")
        self.ledger()
        self.assertEqual(
            self.runs(), ["test --workspace", "test --workspace -- repository plain_keeps_ plain_print"]
        )
        self.ledger()
        self.assertEqual(len(self.runs()), 2)
        (self.repo / "notes" / "fresh.org").write_text("* untracked\n")
        self.ledger()
        self.assertEqual(len(self.runs()), 3)
        self.assertIn("plain_keeps_", self.runs()[2])

    def test_force_bypasses(self) -> None:
        self.ledger()
        self.ledger("--force")
        self.assertEqual(self.runs(), ["test --workspace"] * 2)

    def test_extra_args_always_run_and_record_nothing(self) -> None:
        self.ledger("--", "foo")
        self.ledger("--", "foo")
        self.assertEqual(len(self.runs()), 2)
        self.ledger()
        self.assertEqual(self.runs()[2], "test --workspace")

    def test_failing_run_records_nothing(self) -> None:
        self.fail_flag.write_text("")
        self.assertEqual(self.ledger().returncode, 1)
        self.fail_flag.unlink()
        self.ledger()
        self.assertEqual(len(self.runs()), 2)


if __name__ == "__main__":
    unittest.main()
