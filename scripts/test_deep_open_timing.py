import copy
import unittest
from pathlib import Path
from types import SimpleNamespace

import pyte

from deep_open_timing import STARTUP_CASES, stage_spans, startup_content, validate_startup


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
    def test_content_rejects_missing_wrong_or_unstyled_body(self):
        screen = pyte.Screen(100, 30)
        stream = pyte.Stream(screen)
        view = SimpleNamespace(screen=screen, height=30,
                               rows=lambda: [line.rstrip() for line in screen.display])
        case = STARTUP_CASES["large.org"]
        stream.feed("Title: CANCELLED C600\r\nContext\r\nThe user requested an ADR-style")
        screen.cursor.x, screen.cursor.y = 0, 1
        self.assertEqual(startup_content(view, case), (True, False))
        stream.feed("\x1b[1;8H\x1b[31mCANCELLED")
        screen.cursor.x, screen.cursor.y = 0, 1
        self.assertEqual(startup_content(view, case), (True, True))
        screen.cursor.x = 1
        self.assertEqual(startup_content(view, case), (True, False))
        screen.cursor.x = 0
        screen.cursor.hidden = True
        self.assertEqual(startup_content(view, case), (True, False))
        screen.cursor.hidden = False
        self.assertEqual(startup_content(view, STARTUP_CASES["large.md"]), (False, False))

    def test_attribution_rejects_absent_failed_or_stale_evidence(self):
        valid = report()
        case = STARTUP_CASES["large.org"]
        self.assertEqual(validate_startup(valid, case, Path('/test.org'))['event_id'], 1)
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


if __name__ == '__main__':
    unittest.main()
