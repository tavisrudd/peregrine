"""Preview chrome checks wait for a completed quiet screen."""
import unittest
from unittest.mock import patch

from test_core_event_check import ClockedViewer
from picker_preview_pointer_check import inset_chrome, requested_preview_ready


class FakeView(ClockedViewer):
    def __init__(self, arrivals):
        super().__init__(arrivals)
        self.sent = []

    def rows(self):
        return ['preview', '─' * self.width, 'content']

    def text(self):
        return '\n'.join(self.rows())

    def send(self, data):
        self.sent.append(data)


class PreviewSettleTests(unittest.TestCase):
    def test_delayed_frames_settle_before_chrome_interactions(self):
        view = FakeView([.1, .25])
        with patch('core_event_check.time.monotonic', side_effect=lambda: view.now):
            inset_chrome(view, 'target')
        self.assertAlmostEqual(view.now, .85)
        self.assertEqual(len(view.sent), 2)

    def test_never_quiet_rejects_before_chrome_interactions(self):
        view = FakeView([i / 10 for i in range(1, 81)])
        with patch('core_event_check.time.monotonic', side_effect=lambda: view.now):
            with self.assertRaisesRegex(AssertionError, 'deadline'):
                inset_chrome(view, 'target')
        self.assertEqual(view.sent, [])


class PreviewReadinessTests(unittest.TestCase):
    def test_target_and_preview_are_both_required_without_mode_label(self):
        class Frame:
            width = 100
            frames = 2
            def __init__(self):
                self.lines = ['ROW_000 org preview content', '1/1 Find file preview-file.org']
            def rows(self):
                return self.lines
            def text(self):
                return '\n'.join(self.lines)
        view = Frame()
        def ready():
            return requested_preview_ready(view, 1, 'find-project-file',
                                           'preview-file.org', 'ROW_000 org preview content')
        self.assertTrue(ready())
        view.lines[0] = 'ROW_000 md preview content'
        self.assertFalse(ready())
        view.lines = ['ROW_000 org preview content', '1/1 Find file preview-file.md']
        self.assertFalse(ready())
        view.lines[-1] = '0/1 Find file preview-file.org'
        self.assertFalse(ready())
        view.lines[-1] = '1/1 Find file preview-file.org'
        view.frames = 1
        self.assertFalse(ready())


if __name__ == '__main__':
    unittest.main()
