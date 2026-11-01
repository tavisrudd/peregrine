"""Deterministic completed-frame settling contracts."""
import unittest
from unittest.mock import patch

from core_event_check import Viewer, settle_activity


class ClockedViewer:
    settle = Viewer.settle

    def __init__(self, arrivals=(), exit_at=None, closed_at=None):
        self.now = 0.0
        self.arrivals = list(arrivals)
        self.exit_at = exit_at
        self.closed_at = closed_at
        self.width = 54
        self.frames = 0
        self.process = self

    def poll(self):
        return 1 if self.exit_at is not None and self.now >= self.exit_at else None

    def text(self):
        return "last screen"

    def _read_frame(self, deadline):
        events = [(deadline, False)]
        if self.arrivals:
            events.append((self.arrivals[0], True))
        if self.exit_at is not None:
            events.append((self.exit_at, False))
        if self.closed_at is not None:
            events.append((self.closed_at, False))
        self.now, frame = min(events)
        if frame:
            self.arrivals.pop(0)
            self.frames += 1
        return frame


class SettleTests(unittest.TestCase):
    def run_settle(self, view, quiet=1.0, timeout=3.0):
        with patch('core_event_check.time.monotonic', side_effect=lambda: view.now):
            view.settle(quiet=quiet, timeout=timeout)

    def test_frame_near_deadline_cannot_count_as_quiet(self):
        view = ClockedViewer([0.9, 1.8, 2.5, 2.9])
        with self.assertRaisesRegex(AssertionError, '(?s)frames=4.*last screen'):
            self.run_settle(view)

    def test_quiet_at_deadline_succeeds(self):
        view = ClockedViewer()
        self.run_settle(view, quiet=1.0, timeout=1.0)
        self.assertEqual(view.now, 1.0)

    def test_paced_frames_restart_quiet_interval(self):
        view = ClockedViewer([0.5, 1.2, 1.9])
        self.run_settle(view, timeout=4.0)
        self.assertAlmostEqual(view.now, 2.9)
        self.assertEqual(view.frames, 3)

    def test_never_quiet_fails_at_bound(self):
        view = ClockedViewer([0.5, 1.0, 1.5, 2.0, 2.5, 3.0])
        with self.assertRaises(AssertionError):
            self.run_settle(view)
        self.assertEqual(view.now, 3.0)

    def test_exited_viewer_does_not_count_as_quiet(self):
        with self.assertRaisesRegex(AssertionError, 'process=1'):
            self.run_settle(ClockedViewer(exit_at=0.5))

    def test_closed_reader_does_not_count_as_quiet(self):
        with self.assertRaises(AssertionError):
            self.run_settle(ClockedViewer(closed_at=0.5))


class EligibilityTests(unittest.TestCase):
    def test_ineligible_silence_waits_for_frame_and_full_quiet(self):
        view = ClockedViewer([1.5])
        complete = False

        def read(deadline):
            nonlocal complete
            if view._read_frame(deadline):
                complete = True
                return True
            return False

        with patch('core_event_check.time.monotonic', side_effect=lambda: view.now):
            self.assertIsNone(settle_activity(read, view.poll, 1.0, 3.0,
                                              eligible=lambda: complete))
        self.assertEqual(view.now, 2.5)

    def test_closed_reader_after_ineligible_silence_fails(self):
        view = ClockedViewer(closed_at=1.5)
        with patch('core_event_check.time.monotonic', side_effect=lambda: view.now):
            reason = settle_activity(view._read_frame, view.poll, 1.0, 3.0,
                                     eligible=lambda: False)
        self.assertEqual(reason, 'terminal reader closed')

    def test_ineligible_silence_fails_at_overall_bound(self):
        view = ClockedViewer()
        with patch('core_event_check.time.monotonic', side_effect=lambda: view.now):
            reason = settle_activity(view._read_frame, view.poll, 1.0, 3.0,
                                     eligible=lambda: False)
        self.assertEqual(reason, 'quiet interval exceeded deadline')
        self.assertEqual(view.now, 3.0)


if __name__ == '__main__':
    unittest.main()
