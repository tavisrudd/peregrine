"""Tests for browser build preflight checks."""

import unittest

import build


class RustFloorTests(unittest.TestCase):
    def test_workspace_above_wasix_floor_is_rejected(self):
        message = build.rust_floor_message("1.98", "1.97")

        self.assertIn("Rust 1.98", message)
        self.assertIn("WASIX Rust 1.97", message)
        self.assertIn("7102514c2", message)

    def test_workspace_at_or_below_wasix_floor_is_allowed(self):
        self.assertIsNone(build.rust_floor_message("1.97", "1.97"))
        self.assertIsNone(build.rust_floor_message("1.96", "1.97"))


if __name__ == "__main__":
    unittest.main()
