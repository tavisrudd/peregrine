"""Functional checks only: never launch the ignored timing harness."""

import json
import subprocess
import unittest
from unittest.mock import patch

from scripts import hop_profile


class HopProfileTests(unittest.TestCase):
    def test_idle_driver_passes_gap_and_never_adds_pinned_arms(self):
        observations = [dict(ticks=100, slices=1, rechecks=0, kernel_calls=0)] * 500
        output = "\n".join("OV_HOP " + json.dumps(dict(
            path=path, samples=500, gap_us=30000, observations=observations,
            p50_ns=100, p99_ns=200, p999_ns=300))
            for path in ("monitored", "kernel", "resident", "thread_start"))
        args = ["hop_profile", "/retained-tests", "--unpinned-only",
                "--gap-us", "30000", "--samples", "500", "--rounds", "2",
                "--output", "/receipt.json"]
        with patch("sys.argv", args), \
                patch.object(hop_profile.Path, "is_file", return_value=True), \
                patch.object(hop_profile.Path, "is_dir", return_value=True), \
                patch.object(hop_profile.Path, "exists", return_value=False), \
                patch.object(hop_profile.os, "access", return_value=True), \
                patch.object(hop_profile, "topology") as topology, \
                patch.object(hop_profile.subprocess, "run", return_value=
                             subprocess.CompletedProcess([], 0, output, "")) as run, \
                patch.object(hop_profile.Path, "write_text") as write, patch("builtins.print"):
            hop_profile.main()
        topology.assert_not_called()
        self.assertEqual(run.call_count, 6)
        for call in run.call_args_list:
            env = call.kwargs["env"]
            self.assertEqual(env["OV_HOP_GAP_US"], "30000")
            self.assertEqual(env["OV_HOP_SAMPLES"], "500")
            self.assertNotIn("OV_HOP_CALLER_CPU", env)
            self.assertNotIn("OV_HOP_DEST_CPU", env)
        receipt = json.loads(write.call_args.args[0])
        self.assertEqual(receipt["gap_us"], 30000)
        self.assertEqual(len(receipt["records"]), 4)
        self.assertEqual(len(receipt["paired_ratios"]), 2)
        self.assertEqual(set(receipt["median_round_quantiles_ns"]), {"unpinned", "null"})

    def test_idle_pair_is_balanced_within_the_time_budget(self):
        plan = hop_profile.run_plan(True, 2)
        self.assertEqual(plan[:2], [("unpinned", True, -1, "unpinned"),
                                    ("null", True, -1, "unpinned")])
        self.assertEqual([row[0] for row in plan[2:]],
                         ["unpinned", "null", "null", "unpinned"])
        self.assertEqual(len(plan) * 500 * 4 * 0.030, 360)
        self.assertTrue(all(row[0] in ("unpinned", "null") for row in plan))
        self.assertEqual(len(hop_profile.run_plan(False, 6)), 63)

    def test_records_keep_slice_counts_and_reject_missing_samples(self):
        records = [dict(path=path, samples=1, observations=[
            dict(ticks=100, slices=2, rechecks=1, kernel_calls=0)])
            for path in ("monitored", "kernel", "resident", "thread_start")]
        output = "\n".join("OV_HOP " + json.dumps(row) for row in records)
        self.assertEqual(hop_profile.parse_records(output), records)
        with self.assertRaises(ValueError):
            hop_profile.parse_records(output + "\n" + output)
        records[0]["samples"] = 2
        with self.assertRaises(ValueError):
            hop_profile.parse_records("\n".join(
                "OV_HOP " + json.dumps(row) for row in records))

    def test_placements_require_siblings_shared_l3_and_remote_l3(self):
        topology = {20: ("0", "8", "1"), 8: ("0", "8", "1"),
                    9: ("0", "9", "1"), 0: ("0", "0", "0")}
        with patch.object(hop_profile, "topology", side_effect=topology.__getitem__), \
                patch.object(hop_profile.os, "sched_getaffinity", return_value=set(topology)):
            arms = hop_profile.placements([20, 8, 9, 0])
            self.assertEqual(arms["smt"], (20, 8))
            self.assertIsNone(arms["unpinned"])
            self.assertIsNone(arms["null"])
            for cpus in ([20, 9, 8, 0], [20, 8, 0, 9], [20, 8, 9, 9]):
                with self.assertRaises(ValueError):
                    hop_profile.placements(cpus)


if __name__ == "__main__":
    unittest.main()
