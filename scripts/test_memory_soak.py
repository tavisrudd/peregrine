"""Ownership checks for the memory soak's per-run filesystem context."""

from __future__ import annotations

from pathlib import Path
import tempfile
import threading
import unittest

from memory_soak import output_is_inside, run_context, windows


class RunContextTests(unittest.TestCase):
    def test_setup_failure_removes_only_the_owned_run_directory(self) -> None:
        with tempfile.TemporaryDirectory() as parent_name:
            parent = Path(parent_name)
            owned = None
            with self.assertRaisesRegex(RuntimeError, "fixture setup failed"):
                with run_context(None, parent) as root:
                    owned = root
                    (root / "hub.org").write_text("partial setup\n")
                    raise RuntimeError("fixture setup failed")
            self.assertIsNotNone(owned)
            self.assertFalse(owned.exists())
            self.assertEqual(list(parent.iterdir()), [])

    def test_concurrent_fixture_roots_stay_independent_during_cleanup(self) -> None:
        with tempfile.TemporaryDirectory() as parent_name:
            parent = Path(parent_name)
            ready = threading.Barrier(3)
            release_first = threading.Event()
            release_second = threading.Event()
            roots: dict[str, Path] = {}
            errors: list[BaseException] = []

            def hold_run(name: str, release: threading.Event) -> None:
                try:
                    with run_context(None, parent) as root:
                        (root / "hub.org").write_text(f"* {name}\n", encoding="utf-8")
                        roots[name] = root
                        ready.wait(timeout=5)
                        if not release.wait(timeout=5):
                            raise TimeoutError(f"{name} release gate did not open")
                except BaseException as error:
                    errors.append(error)

            first = threading.Thread(target=hold_run, args=("first", release_first))
            second = threading.Thread(target=hold_run, args=("second", release_second))
            first.start()
            second.start()
            try:
                ready.wait(timeout=5)
                first_root = roots["first"]
                second_root = roots["second"]
                self.assertNotEqual(first_root, second_root)
                self.assertEqual((first_root / "hub.org").read_text(), "* first\n")
                self.assertEqual((second_root / "hub.org").read_text(), "* second\n")

                release_first.set()
                first.join(timeout=5)
                self.assertFalse(first.is_alive(), "first context did not clean up")
                self.assertFalse(first_root.exists())
                self.assertTrue(second_root.is_dir())
                self.assertEqual((second_root / "hub.org").read_text(), "* second\n")
            finally:
                release_first.set()
                release_second.set()
                first.join(timeout=5)
                second.join(timeout=5)
            self.assertFalse(second.is_alive(), "second context did not clean up")
            self.assertFalse(second_root.exists())
            self.assertEqual(errors, [])

    def test_explicit_existing_fixture_root_is_never_claimed(self) -> None:
        with tempfile.TemporaryDirectory() as parent_name:
            root = Path(parent_name) / "caller-fixtures"
            root.mkdir()
            marker = root / "caller-data"
            marker.write_text("keep\n")
            with self.assertRaises(FileExistsError):
                with run_context(root):
                    self.fail("an existing caller directory was adopted")
            self.assertEqual(marker.read_text(), "keep\n")
            self.assertTrue(root.is_dir())

    def test_new_explicit_fixture_root_is_removed_after_the_run(self) -> None:
        with tempfile.TemporaryDirectory() as parent_name:
            root = Path(parent_name) / "run-fixtures"
            with run_context(root) as owned:
                self.assertEqual(owned, root)
                (owned / "hub.org").write_text("run-owned\n")
            self.assertFalse(root.exists())

    def test_outputs_inside_disposable_roots_are_detected(self) -> None:
        with tempfile.TemporaryDirectory() as root_name:
            root = Path(root_name)
            self.assertTrue(output_is_inside(root / "report.json", root))
            self.assertFalse(output_is_inside(root.parent / "report.json", root))

    def test_clipped_relative_buffer_names_still_count_as_modelines(self) -> None:
        row = " hub.org                                      (Org)"
        self.assertEqual(windows([row, ""]), 1)


if __name__ == "__main__":
    unittest.main()
