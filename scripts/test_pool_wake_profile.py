"""Pure parser/join checks; these never start a process or timing workload."""
import json
import unittest
from unittest.mock import patch
from scripts import pool_wake_profile as wake


def stamp(ticks, cpu=3):
    return dict(ticks=ticks, aux=cpu)


def record():
    return dict(samples=1, gap_us=30000, tsc_hz=10**9, caller=20, observations=[dict(
        before=dict(before=998, ns=1000, after=1002),
        after=dict(before=1998, ns=2000, after=2002),
        start=stamp(1100, 2), submitted=stamp(1500, 2), entry=stamp(1400), worker=21)])


class PoolWakeTests(unittest.TestCase):
    def test_trace_join_preserves_parallel_submit_and_entry(self):
        text = """0 [003] 0.000000900: power:cpu_idle: state=2 cpu_id=3
20 [002] 0.000001120: syscalls:sys_enter_futex: uaddr: 0x1234, op: 0x81
20 [002] 0.000001150: sched:sched_waking: comm=ov-pool pid=21 prio=120 target_cpu=003
0 [003] 0.000001300: power:cpu_idle: state=4294967295 cpu_id=3
0 [003] 0.000001350: sched:sched_switch: prev_pid=0 next_pid=21
"""
        events = wake.parse_perf(text)
        row, = wake.attribute(record(), events)
        self.assertEqual(row["total_ns"], 300)
        self.assertEqual(row["submit_ns"], 400)  # caller can return after job entry
        self.assertEqual(row["submit_to_waking_ns"], 50)
        self.assertEqual(row["waking_to_run_ns"], 200)
        self.assertEqual(row["run_to_entry_ns"], 50)
        self.assertEqual(row["futex_enter_to_waking_ns"], 30)
        self.assertEqual(row["idle_state"], 2)
        self.assertEqual(row["waking_to_idle_exit_ns"], 150)
        self.assertEqual(row["core_class"], "fast")
        self.assertEqual(row["cpu"], row["run_cpu"])

    def test_saved_perf_compact_scheduler_and_symbolic_futex(self):
        text = """-1 [003] 0.000000900: power:cpu_idle: state=2 cpu_id=3
20 [002] 0.000001120: syscalls:sys_enter_futex: op=FUTEX_WAKE|FUTEX_PRIVATE_FLAG uaddr=0x1234
20 [002] 0.000001150: sched:sched_waking: comm=ov-pool pid=21 prio=120 target_cpu=003
0 [003] 0.000001300: power:cpu_idle: state=4294967295 cpu_id=3
0 [003] 0.000001350: sched:sched_switch: swapper/3:0 [120] R ==> ov-pool:21 [120]
"""
        events = wake.parse_perf(text)
        self.assertEqual(events[0]["tid"], -1)
        row, = wake.attribute(record(), events)
        self.assertEqual(row["waking_to_run_ns"], 200)
        self.assertEqual(row["futex_enter_to_waking_ns"], 30)
        self.assertEqual(row["idle_state"], 2)
        event = dict(name="syscalls:sys_enter_futex",
                     detail="op=FUTEX_WAIT_BITSET|FUTEX_PRIVATE_FLAG")
        self.assertEqual(wake.field(event, "op"), 137)
        event["detail"] = "op=UNKNOWN_FUTEX"
        with self.assertRaises(ValueError):
            wake.field(event, "op")

    def test_missing_events_remain_missing_and_bad_rows_fail(self):
        row, = wake.attribute(record(), [])
        self.assertEqual((row["wake_matches"], row["run_matches"]), (0, 0))
        self.assertNotIn("waking_to_run_ns", row)
        self.assertIsNone(wake.summary([row])["waking_to_run_ns"])
        with self.assertRaises(ValueError):
            wake.parse_perf("unrecognised data")
        with self.assertRaises(ValueError):
            wake.read_record("OV_POOL " + json.dumps(record()), 2)

    def test_offline_resume_never_restarts_completed_arms(self):
        saved = {"warmup", "0-control", "0-null", "0-traced"}
        metadata = dict(sha256="digest", inherited_mask=list(range(24)))
        writes = {}
        events = """20 [002] 0.000001150: sched:sched_waking: pid=21 target_cpu=003
0 [003] 0.000001350: sched:sched_switch: swapper/3:0 [120] S ==> ov-pool:21 [120]
"""

        def exists(path):
            return path.stem in saved or path.name == "receipt.json"

        def read(path, *args, **kwargs):
            if path.name == "receipt.json":
                return json.dumps(metadata)
            self.assertIn(path.stem, saved)
            if path.suffix == ".stderr":
                return ""
            if path.suffix == ".events":
                return events
            self.assertEqual(path.suffix, ".stdout")
            raw = record()
            count = 16 if path.stem == "warmup" else 500
            raw.update(samples=count, observations=raw["observations"] * count)
            return "OV_POOL " + json.dumps(raw)

        def write(path, text):
            writes[path.name] = text

        args = ["pool_wake_profile", "/retained-tests", "--output", "/saved",
                "--resume", "--recover-only"]
        with patch("sys.argv", args), patch.object(wake, "binary_digest", return_value="digest"), \
                patch.object(wake.os, "sched_getaffinity", return_value=set(range(24))), \
                patch.object(wake.Path, "is_file", exists), \
                patch.object(wake.Path, "read_text", read), \
                patch.object(wake.Path, "write_text", write), \
                patch.object(wake.Path, "mkdir") as mkdir, \
                patch.object(wake, "bounded_run") as run, patch("builtins.print"):
            wake.main()
            mkdir.assert_not_called()
            run.assert_not_called()
            result = json.loads(writes["receipt.json"])
            self.assertEqual({row["arm"] for row in result["runs"]}, saved)
            self.assertTrue(all(row["reused"] for row in result["runs"]))
            self.assertEqual(result["pending_arms"], [
                "0-fast", "0-fast_traced", "0-dense", "0-dense_traced",
                "1-dense_traced", "1-dense", "1-fast_traced", "1-fast",
                "1-traced", "1-null", "1-control"])
            self.assertEqual(len(result["pending_arms"]) * 500 * .03, 165)
            self.assertTrue(all(row["load"] is None for row in result["runs"]))
            # In normal resume mode, only the missing arm can launch a process.
            args.remove("--recover-only")
            raw = record()
            raw.update(samples=500, observations=raw["observations"] * 500)
            run.return_value = wake.subprocess.CompletedProcess([], 0,
                "OV_POOL " + json.dumps(raw), "")
            with patch.object(wake, "run_plan", return_value=[
                    ("0-control", False, None, 500), ("1-control", False, None, 500)]):
                wake.main()
            run.assert_called_once()
            self.assertIn("/retained-tests", run.call_args.args[0])
            result = json.loads(writes["receipt.json"])
            self.assertEqual([row["reused"] for row in result["runs"]], [True, False])
            self.assertEqual(result["pending_arms"], [])
            self.assertIsNone(result["runs"][0]["load"])
            self.assertTrue(result["runs"][1]["load_is_measurement"])
            run.reset_mock()
            metadata["sha256"] = "another-binary"
            with self.assertRaisesRegex(ValueError, "resume binary"):
                wake.main()
            run.assert_not_called()

    def test_low_sample_tail_and_aux_numa_bits(self):
        self.assertEqual(wake.quantiles([1, 2, 3]), dict(p50=2, p99=3))
        values = record()
        values["observations"][0]["entry"]["aux"] = 4096 + 4
        row, = wake.attribute(values, [])
        self.assertEqual((row["cpu"], row["core_class"]), (4, "dense"))


if __name__ == "__main__":
    unittest.main()
