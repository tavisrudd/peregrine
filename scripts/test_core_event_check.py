"""Deterministic completed-frame settling contracts."""
import os
from pathlib import Path
import select
import signal
import socket
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

from core_event_check import Viewer, settle_activity
from bench_motion import Counter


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


class CounterFinalizationTests(unittest.TestCase):
    def test_counter_flush_precedes_group_cleanup(self):
        # The counter publishes only after its measured child reads a quit.
        with tempfile.TemporaryDirectory(dir=Path.home() / ".cache/peregrine") as root:
            output = Path(root) / "counts"
            parent, child = socket.socketpair()
            program = r"""
import os, subprocess, sys
fd, output = int(sys.argv[1]), sys.argv[2]
ready_read, ready_write = os.pipe()
child = subprocess.Popen([sys.executable, '-c',
    'import os,sys; os.write(int(sys.argv[2]), b"R"); '
    'assert os.read(int(sys.argv[1]), 1) == b"q"',
    str(fd), str(ready_write)], pass_fds=(fd, ready_write))
os.close(ready_write)
assert os.read(ready_read, 1) == b'R'
os.write(1, b'R')
assert child.wait(timeout=5) == 0
open(output, 'w').write('123')
"""
            process = subprocess.Popen(
                [sys.executable, "-c", program, str(child.fileno()), str(output)],
                pass_fds=(child.fileno(),), stdout=subprocess.PIPE,
                start_new_session=True)
            child.close()
            self.addCleanup(parent.close)
            self.addCleanup(process.stdout.close)
            self.addCleanup(lambda: process.poll() is None and process.kill())
            self.assertTrue(select.select([process.stdout], [], [], 5)[0])
            self.assertEqual(process.stdout.read(1), b"R")
            view = Viewer.__new__(Viewer)
            view.process = process
            view.master = os.dup(parent.fileno())
            collected = []
            signals = []
            kill_group = os.killpg

            def record_signal(group, sig):
                if sig:
                    signals.append(sig)
                    self.assertEqual(collected, ["123"])
                return kill_group(group, sig)

            with patch("core_event_check.os.killpg", side_effect=record_signal):
                view.finish_counter(lambda: view.send(b"q"),
                                    lambda: collected.append(output.read_text()), 5)
            self.assertEqual(signals, [signal.SIGTERM, signal.SIGKILL])
            with self.assertRaises(ProcessLookupError):
                kill_group(process.pid, 0)
            view.finish_counter(lambda: self.fail("stop repeated"),
                                lambda: self.fail("collection repeated"), 5)
            view.close()
            self.assertEqual(collected, ["123"])
            self.assertEqual(process.returncode, 0)


    def test_failure_still_reaps_and_never_collects(self):
        for failure in (BrokenPipeError("terminal gone"), subprocess.TimeoutExpired("perf", 1),
                        RuntimeError("bad counter")):
            with self.subTest(failure=failure):
                process = Mock(pid=9321)
                process.poll.return_value = None
                process.wait.return_value = 0
                view = Viewer.__new__(Viewer)
                view.process, view.master = process, 10
                collect = Mock(side_effect=failure if isinstance(failure, RuntimeError) else None)
                stop = Mock(side_effect=failure if isinstance(failure, BrokenPipeError) else None)
                if isinstance(failure, subprocess.TimeoutExpired):
                    process.wait.side_effect = [failure, 0]
                with patch("core_event_check.os.killpg") as kill, \
                     patch("core_event_check.os.close"):
                    with self.assertRaises(type(failure)):
                        view.finish_counter(stop, collect, 1)
                self.assertIsNone(view.master)
                self.assertTrue(kill.called)
                if not isinstance(failure, RuntimeError):
                    collect.assert_not_called()

    def test_ui_counter_disables_then_collects_once(self):
        counter = Counter.__new__(Counter)
        counter.event = "instructions:u"
        counter.path = Mock()
        counter.path.read_text.return_value = "123,,instructions:u,999,100.00,,\n"
        counter.process = Mock(returncode=0)
        counter.process.communicate.return_value = (b"", b"")
        events = []
        counter.control = lambda command: events.append(command)
        counter.process.send_signal.side_effect = lambda sig: events.append(sig)
        counter.process.communicate.side_effect = lambda **_: (events.append("wait") or (b"", b""))
        counter.path.read_text.side_effect = lambda: (events.append("collect") or
                                                        "123,,instructions:u,999,100.00,,\n")
        self.assertEqual(counter.finish(), 123)
        self.assertEqual(counter.finish(), 123)
        self.assertEqual(events, ["disable", signal.SIGINT, "wait", "collect"])

    def test_partial_setup_close_is_idempotent(self):
        view = Viewer.__new__(Viewer)
        view.master = 10
        with patch("core_event_check.os.close") as close:
            view.close()
            view.close()
        close.assert_called_once_with(10)

    def test_early_exit_nonzero_and_surviving_group_are_invalid(self):
        for case in ("early", "nonzero", "survivor"):
            with self.subTest(case=case):
                process = Mock(pid=9321)
                process.poll.return_value = 0 if case == "early" else None
                process.wait.return_value = 1 if case == "nonzero" else 0
                view = Viewer.__new__(Viewer)
                view.process, view.master = process, 10
                stop, collect = Mock(), Mock(return_value=123)
                with patch("core_event_check.os.killpg"), \
                     patch("core_event_check.os.close"):
                    with self.assertRaises(RuntimeError):
                        view.finish_counter(stop, collect, 1)
                    with self.assertRaises(RuntimeError):
                        view.finish_counter(stop, collect, 1)
                if case == "early":
                    stop.assert_not_called()
                if case != "survivor":
                    collect.assert_not_called()
                else:
                    collect.assert_called_once()
                self.assertIsNone(view.master)


if __name__ == '__main__':
    unittest.main()
