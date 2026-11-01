"""Regression coverage for interaction statistics checker evidence."""
import copy
import unittest

from interaction_stats_check import assert_publication_flushes


class PublicationFlushTests(unittest.TestCase):
    def records(self):
        return [
            {"type": "result_publication", "stage": "preview", "event_id": 1,
             "frame": 0, "serial": 13, "at_ns": 20},
            {"type": "result_publication", "stage": "preview", "event_id": 2,
             "frame": 0, "serial": 13, "at_ns": 20},
            {"type": "event_started", "event_id": 2, "origin": "async_preview"},
            {"type": "milestone", "event_id": 2, "name": "Flushed", "at_ns": 20},
            {"type": "event_ended", "event_id": 2, "origin": "async_preview",
             "outcome": "presented", "end_ns": 20},
        ]

    def test_async_preview_after_input_completion(self):
        assert_publication_flushes(self.records())

    def test_mismatched_preview_serial_is_rejected(self):
        records = self.records()
        records[0]["serial"] += 1
        with self.assertRaises(AssertionError):
            assert_publication_flushes(records)

    def test_missing_preview_flush_is_rejected(self):
        records = self.records()
        records.pop(3)
        with self.assertRaises(AssertionError):
            assert_publication_flushes(records)

    def test_pending_presentation_requires_exact_identity(self):
        records = self.records()[:1]
        records[0]["stage"] = "updated_content"
        records.append({"type": "presentation", "event_id": 1,
                        "frame": 0, "serial": 13, "at_ns": 20})
        assert_publication_flushes(records)
        broken = copy.deepcopy(records)
        broken[1]["at_ns"] += 1
        with self.assertRaises(AssertionError):
            assert_publication_flushes(broken)


if __name__ == "__main__":
    unittest.main()
