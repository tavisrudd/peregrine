"""Functional checks only: never launch the ignored timing harness."""

import json
import unittest
from unittest.mock import patch

from scripts import hop_profile


class HopProfileTests(unittest.TestCase):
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
