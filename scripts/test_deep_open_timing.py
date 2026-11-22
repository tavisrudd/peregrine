import copy
import unittest
import tempfile
from unittest.mock import patch
from pathlib import Path
from types import SimpleNamespace

import pyte

from deep_open_timing import (STARTUP_CASES, VIEWPORT_ORG, viewport_fixtures, check_viewport_parity, expected_viewport_parity, frame_witness, require_stages_before_first,
                              run_case_in, stage_spans, startup_content, syscall_stage_counts,
                              validate_startup)


def report():
    records = [
        {"type": "event_started", "origin": "startup", "at_ns": 0},
        {"type": "event_ended", "start_ns": 0, "end_ns": 10000, "outcome": "presented"},
        {"type": "presentation", "at_ns": 10000},
        {"type": "startup_request", "query": "", "target_kind": "file", "zoom": False},
        {"type": "owner_mode", "name": "org-mode"},
        {"type": "resource", "role": "destination", "original_byte_length": 9,
         "path_bytes": list(b"/test.org")},
    ]
    for item in records:
        item["event_id"] = 1
    return {"recent_samples": [{"kind": "startup", "event_id": 1, "outcome": "presented",
                                "completed_result_us": 10}],
            "trace": {"records": records}}


def span(name, trace, event_id=1, attribute=None):
    attrs = [{"key": "pere.event_id", "value": {"intValue": str(event_id)}}]
    if attribute:
        attrs.append({"key": "pere.stage.name", "value": {"stringValue": attribute}})
    return {"name": name, "traceId": trace, "startTimeUnixNano": "1000000",
            "endTimeUnixNano": "2000000", "attributes": attrs, "status": {"code": "OK"}}


class StartupObserverTest(unittest.TestCase):
    def test_viewport_parity_rejects_text_and_document_style_changes(self):
        original = ((SimpleNamespace(data="a", fg="red"),),)
        other_text = ((SimpleNamespace(data="b", fg="red"),),)
        other_style = ((SimpleNamespace(data="a", fg="blue"),),)
        check_viewport_parity(original, original, False)
        check_viewport_parity(original, other_style, True)
        with self.assertRaises(AssertionError):
            check_viewport_parity(original, other_style, False)
        with self.assertRaises(AssertionError):
            check_viewport_parity(original, other_text, True)

    def test_known_parity_failure_must_stay_specific_until_fixed(self):
        known = {"family": "source-card"}
        for width in (100, 54):
            expected_viewport_parity(known, width, False, "first/exact text differs")
            with self.assertRaises(AssertionError):
                expected_viewport_parity(known, width, False, "pass")
            with self.assertRaises(AssertionError):
                expected_viewport_parity(known, width, False, "first/exact cell styling differs")
        for info, width, deep in ((known, 100, True), ({"family": "card"}, 54, False)):
            expected_viewport_parity(info, width, deep, "pass")
            with self.assertRaises(AssertionError):
                expected_viewport_parity(info, width, deep, "first/exact text differs")

    def test_viewport_fixtures_use_pinned_real_files_without_startup_synthetic(self):
        with tempfile.TemporaryDirectory() as directory, \
                patch("deep_open_timing.startup_fixtures", side_effect=AssertionError("synthetic")):
            root = Path(directory)
            cases = viewport_fixtures(root)
            self.assertFalse((root / "synthetic.org").exists())
            for family, (_, digest, line, heading, marker, deep_marker) in VIEWPORT_ORG.items():
                name = f"viewport-{family}.org"
                self.assertEqual(cases[name]["sha256"], digest)
                self.assertIn(marker, (root / name).read_text())
                self.assertEqual(cases[name]["top_marker"], marker)
                self.assertEqual(cases[name]["deep_heading"], deep_marker or heading)
                self.assertIn(heading, (root / name).read_text().splitlines()[line - 1])
            for family, suffix in (("motion-table", "org"), ("dispositions-table", "org"),
                                   ("list", "md")):
                small = (root / f"viewport-{family}-1.{suffix}").read_bytes()
                self.assertEqual((root / f"viewport-{family}-10.{suffix}").read_bytes(),
                                 small * 10)

    def test_content_rejects_missing_wrong_or_unstyled_body(self):
        screen = pyte.Screen(100, 30)
        stream = pyte.Stream(screen)
        view = SimpleNamespace(screen=screen, height=30,
                               rows=lambda: [line.rstrip() for line in screen.display])
        case = STARTUP_CASES["large.org"]
        stream.feed("Title: CANCELLED C600\r\nContext\r\nThe user requested an ADR-style")
        screen.cursor.x, screen.cursor.y = 0, 0
        self.assertEqual(startup_content(view, case), (True, False))
        stream.feed("\x1b[1;8H\x1b[31mCANCELLED")
        screen.cursor.x, screen.cursor.y = 0, 0
        self.assertEqual(startup_content(view, case), (True, True))
        screen.cursor.x = 1
        self.assertEqual(startup_content(view, case), (True, False))
        screen.cursor.x = 0
        screen.cursor.hidden = True
        self.assertEqual(startup_content(view, case), (True, False))
        screen.cursor.hidden = False
        self.assertEqual(startup_content(view, STARTUP_CASES["large.md"]), (False, False))

    def test_every_startup_witness_rejects_an_unstyled_frame(self):
        for name, case in STARTUP_CASES.items():
            with self.subTest(name=name):
                screen = pyte.Screen(100, 30)
                stream = pyte.Stream(screen)
                view = SimpleNamespace(screen=screen, height=30,
                                       rows=lambda: [line.rstrip() for line in screen.display])
                _, markers, (before, after), point = case
                stream.feed("\r\n".join((*markers, f"{before} {after}")))
                screen.cursor.x, screen.cursor.y = point
                self.assertEqual(startup_content(view, case), (True, False))
                stream.feed(f"\x1b[{len(markers) + 1};1H\x1b[31m{before}")
                screen.cursor.x, screen.cursor.y = point
                self.assertEqual(startup_content(view, case), (True, True))

    def test_startup_launch_overrides_inherited_bat_settings(self):
        viewer = SimpleNamespace(process=SimpleNamespace(pid=0), text=lambda: "")
        with patch("deep_open_timing.TimingViewer") as observer:
            observer.return_value.__enter__.return_value = viewer
            run_case_in(Path("pere"), Path("/fixtures"),
                        ("large.org@100", 100, ["{}/large.org"], None, None),
                        0, False, 0, Path("/home"), startup=True)
        env = observer.call_args.kwargs["extra_env"]
        self.assertEqual(env["BAT_THEME"], "default")
        self.assertEqual(env["BAT_CONFIG_PATH"], "/dev/null")
        for key in ("BAT_OPTS", "BAT_THEME_DARK", "BAT_THEME_LIGHT"):
            self.assertEqual(env[key], "")

    def test_attribution_rejects_absent_failed_or_stale_evidence(self):
        valid = report()
        case = STARTUP_CASES["large.org"]
        self.assertEqual(validate_startup(valid, case, Path('/test.org'))[0]['event_id'], 1)
        for mutation in ('missing', 'failed', 'failed_flush', 'stale', 'wrong_path', 'wrong_mode'):
            value = copy.deepcopy(valid)
            if mutation == 'missing':
                value['recent_samples'] = []
            elif mutation == 'failed':
                value['recent_samples'][0]['outcome'] = 'failed'
            elif mutation == 'failed_flush':
                value['trace']['records'][1]['outcome'] = 'failed'
            elif mutation == 'stale':
                value['trace']['records'][2]['event_id'] = 2
            elif mutation == 'wrong_path':
                value['trace']['records'][-1]['path_bytes'] = list(b'/else.org')
            else:
                value['trace']['records'][-2]['name'] = 'rust-mode'
            with self.subTest(mutation=mutation), self.assertRaises(AssertionError):
                validate_startup(value, case, Path('/test.org'))

    def test_stages_are_scoped_to_the_successful_startup(self):
        root = span('event.Startup', 'one')
        matching = span('worker', 'one', attribute='load')
        stale = span('worker', 'other', attribute='unrelated')
        late = span('worker', 'one', attribute='late')
        late['startTimeUnixNano'] = '3000000'
        value = {'resourceSpans': [{'scopeSpans': [{'spans': [root, matching, stale, late]}]}]}
        self.assertEqual(stage_spans(value, 1), [['load', 0.0, 1.0]])
        root['status']['code'] = 'ERROR'
        with self.assertRaises(AssertionError):
            stage_spans(value, 1)
        root['status']['code'] = 'OK'
        value['resourceSpans'][0]['scopeSpans'][0]['spans'].remove(root)
        with self.assertRaises(AssertionError):
            stage_spans(value, 1)

    def test_frame_witness_rejects_gaps_duplicates_and_loss(self):
        value = {"trace": {"transport_records_dropped": 0, "old_records_evicted": 0}}
        records = [{"type": "presentation", "serial": 1, "frame": 0, "at_ns": 100,
                    "changed": True, "rows": 30},
                   {"type": "presentation", "serial": 2, "frame": 0, "at_ns": 200}]
        self.assertEqual(frame_witness(value, records, 2),
                         {"first_flush_ns": 100, "usable_flush_ns": 200, "usable_serial": 2})
        with self.assertRaises(AssertionError):
            frame_witness(value, records[1:], 2)
        with self.assertRaises(AssertionError):
            frame_witness(value, records + records[:1], 2)
        wrong_frame = copy.deepcopy(records)
        wrong_frame[1]['frame'] = 1
        with self.assertRaises(AssertionError):
            frame_witness(value, wrong_frame, 2)
        blank_first = copy.deepcopy(records)
        blank_first[0]['changed'] = False
        with self.assertRaises(AssertionError):
            frame_witness(value, blank_first, 2)
        value['trace']['transport_records_dropped'] = 1
        with self.assertRaises(AssertionError):
            frame_witness(value, records, 2)
        value['trace']['transport_records_dropped'] = 0
        value['trace']['old_records_evicted'] = 1
        with self.assertRaises(AssertionError):
            frame_witness(value, records, 2)

    def test_required_stages_must_finish_before_the_first_flush(self):
        root = span('event.Startup', 'one')
        phase = span('stage', 'one', attribute='document projection')
        value = {'resourceSpans': [{'scopeSpans': [{'spans': [root, phase]}]}]}
        require_stages_before_first(value, 1, 1000000, {'document projection'})
        with self.assertRaises(AssertionError):
            require_stages_before_first(value, 1, 999999, {'document projection'})

    def test_syscall_attribution_requires_a_unique_same_thread_marker(self):
        root = span('event.Startup', 'one')
        owner = span('stage', 'one', attribute='initial document preparation')
        owner['spanId'] = 'owner'
        owner['attributes'] += [
            {'key': 'thread.id', 'value': {'intValue': '5'}},
            {'key': 'pere.startup.os_tid', 'value': {'intValue': '17'}},
        ]
        marker = span('stage', 'one', attribute='startup worker thread identity')
        marker['parentSpanId'] = 'owner'
        marker['startTimeUnixNano'], marker['endTimeUnixNano'] = '1100000', '1104000'
        marker['attributes'].append({'key': 'thread.id', 'value': {'intValue': '5'}})
        phase = span('stage', 'one', attribute='markdown code-span resolution')
        phase['startTimeUnixNano'], phase['endTimeUnixNano'] = '1200000', '1400000'
        phase['attributes'].append({'key': 'thread.id', 'value': {'intValue': '5'}})
        value = {'resourceSpans': [{'scopeSpans': [{'spans': [root, owner, marker, phase]}]}]}
        calls = [(17, 5102000, 'prctl', 'PR_GET_NAME, ...'),
                 (17, 5250000, 'statx', '...'), (18, 5250000, 'statx', '...')]
        result = syscall_stage_counts(value, 1, 500000, calls)
        self.assertEqual(result['status'], 'bounded')
        self.assertEqual(result['statx_by_overlapping_stage']['markdown code-span resolution'],
                         {'definite': 1, 'possible': 1})
        self.assertEqual(result['statx_before_first_flush_all_tasks']['definite'], 2)
        self.assertEqual(result['statx_before_first_flush_document_worker']['definite'], 1)
        self.assertTrue(syscall_stage_counts(value, 1, 500000, calls[1:])['status'].startswith('unavailable'))
        self.assertTrue(syscall_stage_counts(value, 1, 500000, calls + calls[:1])['status'].startswith('unavailable'))
        self.assertTrue(syscall_stage_counts(value, 1, 500000, calls, 1_000_001)['status'].startswith('unavailable'))
        wrong_marker = [(18, 5102000, 'prctl', 'PR_GET_NAME, ...'), *calls[1:]]
        self.assertTrue(syscall_stage_counts(value, 1, 500000, wrong_marker)['status'].startswith('unavailable'))
        edge = [calls[0], (17, 5200000, 'statx', '...')]
        bounded = syscall_stage_counts(value, 1, 500000, edge)
        self.assertEqual(bounded['statx_by_overlapping_stage']['markdown code-span resolution'],
                         {'definite': 0, 'possible': 1})


if __name__ == '__main__':
    unittest.main()
