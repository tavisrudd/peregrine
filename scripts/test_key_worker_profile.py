"""Offline census joins and lifecycle guards; no viewer or tracing is started."""
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from scripts import key_worker_profile as census


def event(name, ns, detail, tid=10, cpu=2):
    return dict(name=name, ns=ns, detail=detail, tid=tid, cpu=cpu)


def rename(tid, ns, old, new):
    return event("task:task_rename", ns,
                 f"pid={tid} oldcomm={old} newcomm={new} oom_score_adj=1000", tid)


def kernel_events():
    return [
        event("sched:sched_process_fork", 1000, "comm=viewer pid=10 child_comm=pool child_pid=20"),
        rename(20, 2000, "viewer", "pere-pool"),
        event("syscalls:sys_enter_futex", 99000, "op=FUTEX_WAKE|FUTEX_PRIVATE_FLAG"),
        event("sched:sched_waking", 100000, "comm=pere-pool pid=20 target_cpu=3"),
        event("sched:sched_switch", 120000, "prev_pid=0 next_pid=20", tid=0, cpu=3),
        rename(20, 130000, "pere-pool", census.os_name("Incremental search")),
        rename(20, 160000, census.os_name("Incremental search"), "pere-pool"),
    ]


def payload():
    spans = [dict(type="span", event_id=1, span_id=1, thread_id=1,
                  phase="Dispatch", start_ns=90000, end_ns=110000)]
    labels = []
    for identity, start, end in ((2, 140000, 145000), (3, 150000, 155000)):
        spans.append(dict(type="span", event_id=1, span_id=identity, thread_id=8,
                          phase="WorkerTask", start_ns=start, end_ns=end))
        labels.append(dict(type="attribute", event_id=1, span_id=f"{identity:016x}",
                           key="pere.task.name", value="Incremental search"))
    records = spans + labels + [
        dict(type="event_ended", event_id=1, start_ns=90000, end_ns=170000, outcome="presented"),
        dict(type="command", event_id=1, namespace=["core"], mode_prefix="source", name="isearch"),
        dict(type="input_key", event_id=1, key="s"),
    ]
    report = dict(trace=dict(transport_records_dropped=0, records=records),
                  resourceSpans=[dict(scopeSpans=[dict(spans=[
                      dict(spanId=f"{span['span_id']:016x}",
                           startTimeUnixNano=str(10**12 + span["start_ns"]))
                      for span in spans])])])
    return dict(case="search", anchors=[dict(monotonic_ns=0, realtime_ns=10**12,
                                            uncertainty_ns=2)] * 2,
                result=dict(ui_tid=10, event_ids=[1], reports=[report]))


class KeyWorkerTests(unittest.TestCase):
    def test_explicit_directory_case_contract_and_existing_importers(self):
        sys.path.insert(0, str(Path(__file__).parent))
        try:
            import interaction_latency_check as latency
            import link_interaction_latency_check as link
            root = Path(__file__).resolve().parent
            case = {"filter": "", "targets": [
                {"path": "key_worker_profile.py", "preview": "def collect(args):"},
                {"path": "interaction_latency_check.py", "preview": "def selection_case("}]}
            declared = latency.selection_case(root, case)
            latency.validate_groups(["xd-open", "directory-selection"], False, declared)
            reroot = {**case, "reroot": {"parent": str(root.parent), "filter": f"^{root.name}/$",
                                        "preview": "interaction_latency_check.py"}}
            declared_reroot = latency.selection_case(root, reroot)
            latency.validate_groups(["directory-reroot"], False, declared_reroot)
            self.assertEqual(declared_reroot["reroot"]["target"]["path"], root.name)
            for broken_reroot in ({**reroot["reroot"], "parent": str(root)},
                                  {**reroot["reroot"], "preview": "absent-marker"}):
                with self.assertRaises(ValueError):
                    latency.selection_case(root, {**case, "reroot": broken_reroot})
            with self.assertRaises(ValueError):
                latency.validate_groups(["directory-reroot"], False, declared)
            before = latency.manifest(root, root / "key_worker_profile.py", False, declared)
            self.assertEqual(before["root"], str(root))
            self.assertEqual(len(before["files"]), 2)
            read_bytes = Path.read_bytes
            with patch.object(Path, "read_bytes", lambda path: read_bytes(path) +
                              (b"changed" if path.name == "key_worker_profile.py" else b"")):
                self.assertNotEqual(before["sha256"],
                                    latency.manifest(root, root / "key_worker_profile.py", False, declared)["sha256"])
            self.assertIs(link.TimingViewer, latency.TimingViewer)
            self.assertEqual(latency.argument_parser().parse_args(
                ["--binary", "viewer", "--selection-case", "case.json"]).selection_case,
                Path("case.json"))
            for groups in (["directory-query"], ["directory-traverse"], ["directory-selection"]):
                with self.assertRaises(ValueError):
                    latency.validate_groups(groups, False, None)
            for broken in (
                [],
                {"targets": [case["targets"][0], case["targets"][0]]},
                {"targets": [case["targets"][0], {"path": "missing", "preview": "missing"}]},
                {"targets": [case["targets"][0], {**case["targets"][1], "preview": "def"}]},
            ):
                with self.assertRaises(ValueError):
                    latency.selection_case(root, broken)
        finally:
            sys.path.pop(0)

    def test_reroot_manifest_tracks_only_immediate_parent_entries(self):
        sys.path.insert(0, str(Path(__file__).parent))
        try:
            import interaction_latency_check as latency
            with tempfile.TemporaryDirectory() as directory:
                parent = Path(directory)
                root = parent / "project"
                root.mkdir()
                (root / "a.txt").write_text("ALPHA")
                (root / "b.txt").write_text("BETA")
                case = latency.selection_case(root, {
                    "targets": [{"path": "a.txt", "preview": "ALPHA"},
                                {"path": "b.txt", "preview": "BETA"}],
                    "reroot": {"parent": str(parent), "filter": "^project/$", "preview": "a.txt"},
                })
                sibling = parent / "other"
                sibling.mkdir()
                nested = sibling / "entry"
                nested.write_text("before")
                before = latency.manifest(root, root / "a.txt", False, case)
                nested.write_text("after!")
                nested_change = latency.manifest(root, root / "a.txt", False, case)
                self.assertEqual(before["parent_inventory_sha256"], nested_change["parent_inventory_sha256"])
                (parent / "new-sibling").mkdir()
                after = latency.manifest(root, root / "a.txt", False, case)
                self.assertNotEqual(before["parent_inventory_sha256"], after["parent_inventory_sha256"])
                self.assertEqual(before["inventory_sha256"], after["inventory_sha256"])
        finally:
            sys.path.pop(0)

    def test_reroot_preflight_rejects_the_wrong_parent(self):
        sys.path.insert(0, str(Path(__file__).parent))
        try:
            import interaction_latency_check as latency
            corpus = Path("/example/project")
            source = corpus / "host.org"
            class FakeView:
                def __init__(self, *args, **kwargs):
                    self.frames = 1
                    self.lines = ["host.org", "body", "status", "prompt"]
                def __enter__(self):
                    return self
                def __exit__(self, *args):
                    pass
                def rows(self):
                    return self.lines
                def text(self):
                    return "\n".join(self.lines)
                def send(self, data):
                    root = corpus if data == b"xd" else Path("/example/other")
                    self.lines = [f"› {root}/", "body", "status", "Search:"]
                def wait_for(self, predicate, _description, timeout):
                    if not predicate(self.text()):
                        raise AssertionError("preflight condition not met")
            with tempfile.TemporaryDirectory() as directory, patch.object(latency, "TimingViewer", FakeView):
                args = SimpleNamespace(binary=Path("viewer"), outputdir=Path(directory),
                                       selection_case_data={"reroot": {"parent": "/example"}})
                with self.assertRaisesRegex(ValueError, "different or truncated parent"):
                    latency.verify_directory_root(args, source, corpus)
        finally:
            sys.path.pop(0)

    def test_directory_observer_rejects_stale_preview_and_requires_exact_publication(self):
        sys.path.insert(0, str(Path(__file__).parent))
        try:
            import interaction_latency_check as latency
            view = object()
            class Screen:
                def __init__(self, rows):
                    self._rows = rows

                def rows(self):
                    return self._rows

            rows = Screen([" ├─ first.org", "›├─ second.org", "Search: .org"])
            self.assertFalse(latency.selected(rows, "first.org"))
            self.assertTrue(latency.selected(rows, "second.org"))
            root = Path("/example/project")
            screen = Screen(["› /example/project/", "Search:"])
            conditions = latency.open_conditions(None, screen, root)
            self.assertFalse(conditions["usable_listing"]("source screen"))
            self.assertTrue(conditions["usable_listing"]("Search:"))
            screen._rows = ["› /example/other/", "Search:"]
            self.assertFalse(conditions["usable_listing"]("Search:"))
            self.assertFalse(latency.root_selected(screen, root))
            first = {"path": "first.org", "preview": "FIRST BODY"}
            second = {"path": "second.org", "preview": "SECOND BODY"}
            class WaitingScreen:
                def wait_for(self, predicate, _description, timeout):
                    self.assertion = predicate("FIRST BODY")

            waiting = WaitingScreen()
            with patch.object(latency, "selected", return_value=True), \
                    patch.object(latency, "observe", return_value={}) as observed:
                latency.prepare_selection(waiting, {"filter": ".org", "targets": [first, second]}, 0)
                self.assertTrue(waiting.assertion)
                self.assertEqual([call.args[1] for call in observed.call_args_list], [b".org"])
            with patch.object(latency, "selected", return_value=True):
                checks = latency.target_conditions(view, second, first)
                self.assertFalse(checks["preview"]("FIRST BODY SECOND BODY"))
                self.assertTrue(checks["preview"]("SECOND BODY"))
            records = [
                dict(type="command", event_id=1, namespace=["core"], mode="menu", name="next"),
                dict(type="event_started", event_id=1, at_ns=100),
                dict(type="event_ended", event_id=1, start_ns=100, end_ns=300),
                dict(type="presentation", event_id=1, frame=2, serial=3, at_ns=200, changed=True),
                dict(type="result_publication", event_id=1, frame=2, serial=3, at_ns=200, stage="preview"),
            ]
            sample = dict(event_id=1, outcome="presented", outcome_elapsed_us=1,
                          completed_result_us=1, first_response_us=None)
            report = dict(trace=dict(records=records, transport_records_dropped=0, old_records_evicted=0),
                          recent_samples=[sample])
            def analyzed():
                return latency.analyze([report], 0, {"core/menu-next"})["events"][0]
            self.assertEqual(analyzed()["preview_publication_ms"], .0001)
            records[-1]["serial"] = 4
            self.assertIsNone(analyzed()["preview_publication_ms"])
            records.append(dict(type="result_publication", event_id=1, frame=2, serial=3,
                                at_ns=200, stage="initial_content"))
            records.append(dict(type="attribute", event_id=1, span_id="0000000000000002",
                                key="pere.entry.preparation", value="reused-after-fresh-scan"))
            self.assertEqual(analyzed()["initial_publications"], 1)
            self.assertEqual(analyzed()["matching_initial_publications"], 1)
            self.assertEqual(analyzed()["entry_preparation"], ["reused-after-fresh-scan"])
            records[-2]["serial"] = 4
            self.assertEqual(analyzed()["matching_initial_publications"], 0)
        finally:
            sys.path.pop(0)

    def test_request_spans_do_not_double_count_one_pool_submission(self):
        result = census.analyze_case(payload(), census.KernelTrace(kernel_events()))
        summary, = result["event_summaries"]
        self.assertEqual(summary["worker_requests"], 2)
        self.assertEqual(summary["associated_pool_jobs"], 1)
        self.assertEqual(summary["observed_submissions"], 1)
        self.assertEqual(summary["commands"][0]["mode_prefix"], "source")
        job, = result["pool_jobs"]
        self.assertEqual(job["causal_event_ids"], [1])
        self.assertEqual(job["kernel_wake_ns"], 20000)
        self.assertEqual(job["futex_to_waking_ns"], 1000)
        self.assertEqual(job["dispatch_to_name_ns"], 10000)
        self.assertEqual({span["tid"] for span in result["worker_spans"]}, {20})
        self.assertEqual({span["thread_tag"] for span in result["worker_spans"]}, {8})

    def test_hot_reuse_does_not_reuse_the_previous_wake(self):
        events = kernel_events() + [
            rename(20, 250000, "pere-pool", "pere-next"),
            rename(20, 280000, "pere-next", "pere-pool")]
        kernel = census.KernelTrace(events)
        first, second = census.pool_jobs(10, kernel)
        first["previous_end_ns"] = 0
        second["previous_end_ns"] = first["end_ns"]
        self.assertEqual(census.job_wake(first, kernel)["kernel_wake_ns"], 20000)
        self.assertEqual(census.job_wake(second, kernel), {})

    def test_new_thread_wake_is_not_reported_as_a_futex_wake(self):
        events = kernel_events()
        events[3]["name"] = "sched:sched_wakeup_new"
        events[3]["detail"] = "viewer:20 [120] CPU:003"
        result = census.analyze_case(payload(), census.KernelTrace(events))
        job, = result["pool_jobs"]
        self.assertEqual(job["wake_kind"], "sched:sched_wakeup_new")
        self.assertEqual(job["kernel_wake_ns"], 20000)
        self.assertNotIn("futex_to_waking_ns", job)

    def test_foreign_processes_and_dedicated_services_are_not_pool_jobs(self):
        events = kernel_events() + [
            event("sched:sched_process_fork", 200000, "parent_pid=99 child_pid=21"),
            event("sched:sched_process_fork", 210000, "pid=10 child_pid=22"),
            event("sched:sched_process_fork", 220000, "pid=20 child_pid=23"),
            rename(21, 230000, "pere-pool", "pere-other"),
            rename(22, 240000, "viewer", "pere-source-high"),
            # A dedicated child can inherit pere-pool from its parent before
            # pthread naming. It never joined the pool itself.
            rename(23, 250000, "pere-pool", "pere-visible-file"),
        ]
        kernel = census.KernelTrace(events)
        self.assertEqual(census.descendants(10, kernel), {10, 20, 22, 23})
        self.assertEqual([job["tid"] for job in census.pool_jobs(10, kernel)], [20])

    def test_source_service_cycle_includes_preemption_without_claiming_a_pool_job(self):
        events = [
            event("sched:sched_process_fork", 1000, "pid=10 child_pid=20"),
            rename(20, 2000, "viewer", "pere-highlight-so"),
            event("sched:sched_waking", 100000, "pid=20 target_cpu=3"),
            event("sched:sched_switch", 120000, "idle:0 [120] R ==> pere-highlight-so:20 [120]"),
            event("sched:sched_switch", 150000, "pere-highlight-so:20 [120] R+ ==> busy:21 [120]"),
            event("sched:sched_switch", 170000, "busy:21 [120] S ==> pere-highlight-so:20 [120]"),
            event("sched:sched_switch", 190000, "pere-highlight-so:20 [120] S ==> idle:0 [120]"),
        ]
        kernel = census.KernelTrace(events)
        roots = [dict(event_id=1, start_ns=90000, end_ns=200000)]
        cycle, = census.source_activity(10, roots, kernel)
        self.assertEqual(cycle["event_candidates"], [1])
        self.assertEqual(cycle["kernel_wake_ns"], 20000)
        self.assertEqual(cycle["active_wall_ns"], 70000)
        self.assertEqual(cycle["scheduled_ns"], 50000)
        self.assertEqual(census.pool_jobs(10, kernel), [])
        events[2]["tid"] = 31
        cycle, = census.source_activity(10, roots, census.KernelTrace(events))
        self.assertEqual(cycle["event_candidates"], [])

    def test_ambiguous_name_time_match_stays_unknown(self):
        events = kernel_events() + [
            event("sched:sched_process_fork", 125000, "pid=10 child_pid=21"),
            rename(21, 126000, "viewer", "pere-pool"),
            rename(21, 130000, "pere-pool", census.os_name("Incremental search")),
            rename(21, 160000, census.os_name("Incremental search"), "pere-pool")]
        events.sort(key=lambda row: row["ns"])
        result = census.analyze_case(payload(), census.KernelTrace(events))
        self.assertTrue(all(span["job_matches"] == 2 for span in result["worker_spans"]))
        self.assertTrue(all("tid" not in span for span in result["worker_spans"]))
        self.assertEqual(result["event_summaries"][0]["associated_pool_jobs"], 0)

    def test_syntax_stages_and_untraced_jobs_remain_distinct(self):
        raw = payload()
        records = raw["result"]["reports"][0]["trace"]["records"]
        for row in records:
            if row.get("phase") == "WorkerTask":
                row["phase"] = "Stage"
            if row.get("key") == "pere.task.name":
                row.update(key="pere.stage.name", value="syntax chunk")
        result = census.analyze_case(raw, None)
        summary, = result["event_summaries"]
        self.assertEqual(summary["syntax_stages"], 2)
        self.assertEqual(summary["worker_requests"], 0)
        self.assertEqual(summary["observed_submissions"], 0)
        self.assertTrue(all("tid" not in row for row in result["worker_spans"]))

    def test_trace_loss_and_inconsistent_epoch_reject_analysis(self):
        raw = payload()
        report = raw["result"]["reports"][0]
        report["trace"]["transport_records_dropped"] = 1
        with self.assertRaisesRegex(ValueError, "transport"):
            census.analyze_case(raw, None)
        report["trace"]["transport_records_dropped"] = 0
        exported = report["resourceSpans"][0]["scopeSpans"][0]["spans"][0]
        exported["startTimeUnixNano"] = str(int(exported["startTimeUnixNano"]) + 1)
        with self.assertRaisesRegex(ValueError, "epoch"):
            census.analyze_case(raw, None)

    def test_os_names_match_production_normalization_and_kernel_limit(self):
        self.assertEqual(census.os_name(" -- Mixed  case_ "), "pere-mixed-case-")
        self.assertEqual(census.os_name("Incremental search"), "pere-incremental-")
        self.assertIsNone(census.os_name("nonascii-é"))

    def test_existing_private_server_is_never_killed(self):
        args = SimpleNamespace(binary=Path("/binary"), output=Path("/output"))
        with patch.object(census.subprocess, "run", return_value=SimpleNamespace(returncode=0)), \
                patch.object(census, "cleanup_viewers") as cleanup, \
                patch.object(census.wake, "bounded_run") as launch:
            with self.assertRaisesRegex(RuntimeError, "already exists"):
                census.run(args)
            cleanup.assert_not_called()
            launch.assert_not_called()

    def test_failed_collection_always_cleans_up(self):
        args = SimpleNamespace(binary=Path("/binary"), output=Path("/output"))
        with patch.object(census.subprocess, "run", return_value=SimpleNamespace(returncode=1)), \
                patch.object(census.Path, "mkdir"), \
                patch.object(census.subprocess, "check_output", return_value="commit"), \
                patch.object(census.wake, "binary_digest", return_value="digest"), \
                patch.object(census.wake, "bounded_run", side_effect=RuntimeError("stopped")), \
                patch.object(census, "cleanup_viewers") as cleanup:
            with self.assertRaisesRegex(RuntimeError, "stopped"):
                census.run(args)
            cleanup.assert_called_once_with(args.binary, args.output)

    def test_changed_binary_between_arms_stops_collection(self):
        args = SimpleNamespace(binary=Path("/binary"), output=Path("/output"))
        with patch.object(census.subprocess, "run", return_value=SimpleNamespace(returncode=1)), \
                patch.object(census.Path, "mkdir"), patch.object(census.Path, "write_text"), \
                patch.object(census.subprocess, "check_output", return_value="commit"), \
                patch.object(census.wake, "binary_digest", return_value="digest"), \
                patch.object(census.Path, "read_text", return_value='{"sha256":"changed","collector_revision":"commit"}'), \
                patch.object(census.wake, "bounded_run", return_value=subprocess.CompletedProcess([], 0, "", "")) as launch, \
                patch.object(census, "cleanup_viewers"):
            with self.assertRaisesRegex(RuntimeError, "changed between arms"):
                census.run(args)
            self.assertEqual(launch.call_count, 1)


if __name__ == "__main__":
    unittest.main()
