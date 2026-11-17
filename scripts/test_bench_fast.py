"""Stub tests for scripts/bench_fast.py: arm retention arguments and key checks."""

from __future__ import annotations

import contextlib
import io
from pathlib import Path
import subprocess
import sys
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench_fast  # noqa: E402

KEY = "0123456789ab"


def retained(name: str, verb: str = "retained") -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess([], 0, stdout=f"{verb}: /bin/{name}\n")


class BenchFastTests(unittest.TestCase):
    def run_main(self, argv, outputs):
        calls = []

        def fake_run(command, **_kwargs):
            calls.append(command)
            return outputs.pop(0)

        with (
            mock.patch.object(sys, "argv", ["bench_fast.py", *argv]),
            mock.patch.object(bench_fast.subprocess, "run", fake_run),
            mock.patch.object(bench_fast.subprocess, "call", return_value=0) as call,
            contextlib.redirect_stdout(io.StringIO()),
            contextlib.redirect_stderr(io.StringIO()),
        ):
            status = bench_fast.main()
        return status, calls, call

    def test_default_run_reuses_arms_and_passes_no_independent_flag(self) -> None:
        name = f"peregrine-treeaaaaaaaaaaaa-bench-fast-{KEY}-native"
        status, calls, call = self.run_main(
            ["base", "head"], [retained(name), retained(name, "already retained")]
        )
        self.assertEqual(status, 0)
        self.assertEqual(len(calls), 2)
        self.assertTrue(all("--independent" not in command for command in calls))
        self.assertEqual(call.call_args.args[0][2], f"/bin/{name}")
        self.assertEqual(call.call_args.args[0][3], f"/bin/{name}")

    def test_aa_requests_independent_arms(self) -> None:
        outputs = [
            retained(f"peregrine-treeaaaaaaaaaaaa-bench-fast-{KEY}-control-native"),
            retained(f"peregrine-treeaaaaaaaaaaaa-bench-fast-{KEY}-candidate-native"),
        ]
        status, calls, call = self.run_main(["head", "head", "--aa"], outputs)
        self.assertEqual(status, 0)
        self.assertEqual([command[-1] for command in calls], ["--independent"] * 2)
        self.assertEqual([command[3] for command in calls], ["control", "candidate"])
        self.assertTrue(call.called)

    def test_different_profile_keys_are_rejected(self) -> None:
        outputs = [
            retained("peregrine-treeaaaaaaaaaaaa-bench-fast-0123456789ab-native"),
            retained("peregrine-treebbbbbbbbbbbb-bench-fast-ba9876543210-native"),
        ]
        status, _calls, call = self.run_main(["base", "head"], outputs)
        self.assertEqual(status, 2)
        self.assertFalse(call.called)


if __name__ == "__main__":
    unittest.main()
