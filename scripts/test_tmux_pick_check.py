"""Deterministic raw-client quiet and failure contracts."""
import unittest
from unittest.mock import Mock, patch

from tmux_pick_check import Client


class ClockedClient:
    drain = Client.drain

    def __init__(self, events=(), exit_at=None):
        self.now = 0.0
        self.events = list(events)
        self.exit_at = exit_at
        self.width = 54
        self.client = self
        self.received = []

    def poll(self):
        return 1 if self.exit_at is not None and self.now >= self.exit_at else None

    def text(self):
        return "last screen"

    def read(self, wait=.05):
        end = self.now + wait
        if self.events and self.events[0][0] <= end:
            self.now, data = self.events.pop(0)
            if isinstance(data, Exception):
                raise data
            self.received.append(data)
            return True
        self.now = end
        return False


class RawSettleTests(unittest.TestCase):
    def settle(self, client, timeout=.3):
        with patch('core_event_check.time.monotonic', side_effect=lambda: client.now):
            client.drain(timeout=timeout)

    def test_continuous_bytes_fail_at_bound(self):
        client = ClockedClient([(i / 20, b'x') for i in range(1, 162)])
        with patch('core_event_check.time.monotonic', side_effect=lambda: client.now):
            with self.assertRaisesRegex(AssertionError, 'deadline'):
                client.drain()
        self.assertAlmostEqual(client.now, 8.0)

    def test_fragmented_bytes_restart_quiet(self):
        client = ClockedClient([(0.05, b'\x1b['), (0.12, b'31m')])
        self.settle(client)
        self.assertEqual(client.received, [b'\x1b[', b'31m'])
        self.assertAlmostEqual(client.now, .22)

    def test_quiet_at_boundary(self):
        client = ClockedClient()
        self.settle(client, timeout=.1)
        self.assertAlmostEqual(client.now, .1)

    def test_exit_eof_and_read_error_are_failures(self):
        for client, reason in ((ClockedClient(exit_at=.05), 'exited'),
                               (ClockedClient([(.05, EOFError('EOF'))]), 'EOF'),
                               (ClockedClient([(.05, OSError('broken'))]), 'broken')):
            with self.subTest(reason=reason), self.assertRaisesRegex(Exception, reason):
                self.settle(client)

    def test_reader_feeds_fragments_and_distinguishes_eof_and_errors(self):
        client = ClockedClient()
        client.master = 9
        client.stream = Mock()
        with patch('tmux_pick_check.select.select', return_value=([9], [], [])), \
             patch('tmux_pick_check.os.read', side_effect=[b'\x1b[', b'31m', b'', OSError('broken')]):
            self.assertTrue(Client.read(client))
            self.assertTrue(Client.read(client))
            self.assertEqual(client.stream.feed.call_args_list[0].args, (b'\x1b[',))
            self.assertEqual(client.stream.feed.call_args_list[1].args, (b'31m',))
            with self.assertRaisesRegex(EOFError, 'EOF'):
                Client.read(client)
            with self.assertRaisesRegex(OSError, 'broken'):
                Client.read(client)


if __name__ == '__main__':
    unittest.main()
