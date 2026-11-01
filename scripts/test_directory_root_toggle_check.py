"""Persistent directory query observation across status notices."""
import unittest

import pyte
from directory_root_toggle_check import prompt_state


class PromptStateTests(unittest.TestCase):
    def frame(self, query, cursor, status, label='Search:'):
        class Frame:
            width = 100
            screen = pyte.Screen(width, 1)
            def rows(self):
                return [self.screen.display[0].rstrip()]
        view = Frame()
        stream = pyte.Stream(view.screen)
        stream.feed(label + ' ' + query)
        if status and status.strip() != 'Limited scan':
            stream.feed('\x1b[38;2;128;128;128m' + status + '\x1b[0m')
        else:
            stream.feed(status)
        stream.feed(f'\x1b[1;{len(label) + 2 + cursor}H\x1b[41m')
        stream.feed(query[cursor:cursor + 1] or ' ')
        return view

    def test_status_suffix_is_not_part_of_query(self):
        for status in ('         2 matches', '         2 matches · limited scan'):
            with self.subTest(status=status):
                self.assertEqual(prompt_state(self.frame('ALPHA', 4, status)), ('ALPHA', 4))
                self.assertNotEqual(prompt_state(self.frame('ALPHX', 4, status)), ('ALPHA', 4))
                self.assertNotEqual(prompt_state(self.frame('ALPHA', 3, status)), ('ALPHA', 4))

    def test_empty_notice_does_not_consume_a_typed_notice(self):
        self.assertEqual(prompt_state(self.frame('', 0, '   Limited scan')), ('', 0))
        self.assertEqual(prompt_state(self.frame('Limited scan', 0, '')), ('Limited scan', 0))

    def test_wide_query_uses_display_cells_for_cursor_comparison(self):
        self.assertEqual(prompt_state(self.frame('界 a', 4, '         2 matches')),
                         ('界 a', 4))

    def test_query_with_internal_spaces_is_preserved(self):
        self.assertEqual(prompt_state(self.frame('alpha  beta', 5, '         2 matches')),
                         ('alpha  beta', 5))

    def test_clipped_match_status_is_removed_only_at_the_edge(self):
        view = self.frame('start.org # ZOXIDE_ORIGIN_BODY', 30, '          1 matc')
        view.width = len(view.rows()[0])
        self.assertEqual(prompt_state(view), ('start.org # ZOXIDE_ORIGIN_BODY', 30))
        view.width += 1
        self.assertNotEqual(prompt_state(view), ('start.org # ZOXIDE_ORIGIN_BODY', 30))

    def test_zoxide_scan_notice_and_user_typed_status_text(self):
        self.assertEqual(prompt_state(self.frame('space target', 12, '   Limited scan',
                                                 'Zoxide:'), 'Zoxide:'), ('space target', 12))
        self.assertEqual(prompt_state(self.frame('alpha  2 matches', 16, ''), 'Search:'),
                         ('alpha  2 matches', 16))
        query = 'alpha  2 matches · limited scan'
        self.assertEqual(prompt_state(self.frame(query, len(query), '')), (query, len(query)))
        self.assertEqual(prompt_state(self.frame(query, 2, '')), (query, 2))


if __name__ == '__main__':
    unittest.main()
