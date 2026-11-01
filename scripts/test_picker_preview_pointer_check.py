"""Preview chrome checks wait for a completed quiet screen."""
import unittest
from unittest.mock import patch

from test_core_event_check import ClockedViewer
from picker_preview_pointer_check import inset_chrome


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


if __name__ == '__main__':
    unittest.main()
