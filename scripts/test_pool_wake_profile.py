"""Pure parser/join checks; these never start a process or timing workload."""
import json
import unittest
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

    def test_low_sample_tail_and_aux_numa_bits(self):
        self.assertEqual(wake.quantiles([1, 2, 3]), dict(p50=2, p99=3))
        values = record()
        values["observations"][0]["entry"]["aux"] = 4096 + 4
        row, = wake.attribute(values, [])
        self.assertEqual((row["cpu"], row["core_class"]), (4, "dense"))


if __name__ == "__main__":
    unittest.main()
