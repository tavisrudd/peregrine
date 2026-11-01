"""Zoxide settling retains bounded frames and the picker output protocol."""
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from test_core_event_check import ClockedViewer
from pick_cli_check import Picker
import zoxide_check


class FakePicker(ClockedViewer):
    def __init__(self, arrivals=(), output=b''):
        super().__init__(arrivals)
        self.incoming = output
        self.output = bytearray()
        self.stdout = self
        self.quiet_calls = 0

    def fileno(self):
        return 42

    def quiet(self):
        self.quiet_calls += 1
        Picker.quiet(self)


class ZoxideSettleTests(unittest.TestCase):
    def run_settle(self, view):
        with patch.object(zoxide_check, 'Picker', FakePicker), \
             patch('core_event_check.time.monotonic', side_effect=lambda: view.now), \
             patch('pick_cli_check.select.select',
                   return_value=([view.stdout] if view.incoming else [], [], [])), \
             patch('pick_cli_check.os.read', return_value=view.incoming):
            zoxide_check.settle(view)

    def test_paced_frames_postpone_picker_output_check(self):
        view = FakePicker([.04, .10])
        self.run_settle(view)
        self.assertAlmostEqual(view.now, .18)
        self.assertEqual(view.quiet_calls, 1)

    def test_never_quiet_is_rejected_before_picker_output_check(self):
        view = FakePicker([i / 25 for i in range(1, 201)])
        with self.assertRaisesRegex(AssertionError, 'deadline'):
            self.run_settle(view)
        self.assertEqual(view.quiet_calls, 0)

    def test_early_picker_output_is_rejected(self):
        with self.assertRaisesRegex(AssertionError, 'results escaped'):
            self.run_settle(FakePicker(output=b'premature'))


class FixtureTests(unittest.TestCase):
    def test_fixture_uses_the_process_cwd_spelling_through_a_symlink(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            real = root / 'real'
            real.mkdir()
            alias = root / 'alias'
            alias.symlink_to(real, target_is_directory=True)
            start, _, target, _, _ = zoxide_check.fixture(alias)
            self.assertEqual(start, real / 'project-a/nested-a/start.org')
            self.assertEqual(target, real / 'project-b/space target')


if __name__ == '__main__':
    unittest.main()
