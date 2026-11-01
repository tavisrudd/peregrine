"""Completed-frame contracts for the wake observer."""
import unittest

import pyte

from terminal_wake_check import QUERY, wake_result_ready


class Frame:
    def __init__(self, width=54, query=QUERY, cursor=None, scope="whole-file content",
                 result="occurrences", filename="alpha.rs",
                 first="› 1 // needle FIRST", second="  2 // needle SECOND"):
        self.width = width
        self.screen = pyte.Screen(width, 6)
        stream = pyte.Stream(self.screen)
        for index, row in enumerate((filename, first, second), 1):
            stream.feed(f"\x1b[{index};1H{row}")
        status = f"          2 matches · limited scan · {scope} · {result}"
        stream.feed(f"\x1b[6;1HSearch: {query}\x1b[38;2;128;128;128m{status[:max(0, width - 8 - len(query))]}\x1b[0m")
        cursor = len(query) if cursor is None else cursor
        stream.feed(f"\x1b[6;{9 + cursor}H\x1b[41m")
        stream.feed(query[cursor:cursor + 1] or " ")

    def rows(self):
        return [row.rstrip() for row in self.screen.display]


class WakeResultTests(unittest.TestCase):
    def test_complete_frames_at_both_widths(self):
        for width in (54, 100):
            with self.subTest(width=width):
                self.assertTrue(wake_result_ready(Frame(width)))

    def test_wrong_query_and_cursor_fail(self):
        for options in ({"query": ""}, {"query": QUERY + "X"},
                        {"cursor": len(QUERY) - 1}):
            with self.subTest(options=options):
                self.assertFalse(wake_result_ready(Frame(**options)))

    def test_missing_or_stale_result_rows_fail(self):
        for options in ({"filename": "stale.rs"}, {"filename": "stalealpha.rs"}, {"first": ""}, {"second": ""},
                        {"first": "› 1 // needle STALE"},
                        {"second": "  3 // needle SECOND"}):
            with self.subTest(options=options):
                self.assertFalse(wake_result_ready(Frame(**options)))

    def test_wide_frame_requires_both_modes(self):
        for options in ({"scope": "line content"}, {"result": "tree"},
                        {"scope": "whole-file", "result": "occurrences"}):
            with self.subTest(options=options):
                self.assertFalse(wake_result_ready(Frame(100, **options)))


if __name__ == "__main__":
    unittest.main()
