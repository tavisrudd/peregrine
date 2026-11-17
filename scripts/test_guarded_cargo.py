"""Tests for the shared-target defaults and the clean refusal in guarded-cargo."""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

GUARD = Path(__file__).with_name("guarded-cargo")


class GuardedCargoTargetTests(unittest.TestCase):
    def run_guard(self, *args: str, target: str | None = None):
        tmp = Path(self.tmp.name)
        env = os.environ.copy()
        env.pop("CARGO_TARGET_DIR", None)
        # A stub cargo reports the target directory it was given.
        stub = tmp / "bin"
        stub.mkdir(exist_ok=True)
        (stub / "cargo").write_text('#!/bin/sh\necho "target=$CARGO_TARGET_DIR args=$*"\n')
        (stub / "cargo").chmod(0o755)
        env.update(HOME=str(tmp), PERE_BUILD_LOCK=str(tmp / "lock"), PERE_MIN_AVAIL_GB="0",
                   PATH=f"{stub}:{env['PATH']}")
        if target is not None:
            env["CARGO_TARGET_DIR"] = target
        return subprocess.run([str(GUARD), *args], cwd=tmp, env=env, text=True, capture_output=True)

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)

    def test_clean_refused_in_default_shared_target(self) -> None:
        for args in (("clean",), ("clean", "-p", "t"), ("+stable", "clean"),
                     ("clean", "--target-dir", str(Path(self.tmp.name) / ".cache/peregrine/target/shared"))):
            result = self.run_guard(*args)
            self.assertEqual(result.returncode, 2, args)
            self.assertIn("refusing 'cargo clean' in the shared target", result.stderr)

    def test_clean_allowed_in_private_target(self) -> None:
        private = str(Path(self.tmp.name) / "private")
        result = self.run_guard("clean", target=private)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_filter_named_clean_is_not_a_clean(self) -> None:
        result = self.run_guard("test", "--", "clean")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_default_target_is_shared_and_explicit_wins(self) -> None:
        shared = Path(self.tmp.name) / ".cache/peregrine/target/shared"
        result = self.run_guard("check")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"target={shared} ", result.stdout)
        result = self.run_guard("check", target="/somewhere/private")
        self.assertIn("target=/somewhere/private ", result.stdout)


if __name__ == "__main__":
    unittest.main()
