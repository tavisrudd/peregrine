"""A run that finds its stable fixtures writes nothing into the fixture directory."""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench_ab  # noqa: E402
import directory_tree_fixture  # noqa: E402
import fixture_cache  # noqa: E402

try:
    import deep_open_timing  # noqa: E402
except (ImportError, SystemExit):  # needs pyte, checked by core_event_check
    deep_open_timing = None


def listing(root: Path) -> list[tuple[str, int, int]]:
    """Every path under ROOT with its size and modification time."""
    rows = []
    for path in sorted(root.rglob("*")):
        status = path.lstat()
        rows.append((path.relative_to(root).as_posix(), status.st_size, status.st_mtime_ns))
    return rows


class FixtureWriteOnceTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="fixture-cache-test-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name) / "fixtures"
        patcher = patch.dict(os.environ, {"PERE_FIXTURE_CACHE": str(self.root)})
        patcher.start()
        self.addCleanup(patcher.stop)

    def assert_second_call_writes_nothing(self, prepare) -> None:
        prepare()
        first = listing(self.root)
        self.assertTrue(first, "the first call must create the fixture")
        time.sleep(0.05)  # beyond the kernel's coarse file timestamp tick
        prepare()
        self.assertEqual(listing(self.root), first)

    def test_root_honours_override(self):
        self.assertEqual(fixture_cache.root(), self.root)
        with patch.dict(os.environ, {"PERE_FIXTURE_CACHE": ""}):
            self.assertEqual(fixture_cache.root(), Path.home() / ".cache/peregrine-fixtures")

    def test_picker_corpus(self):
        self.assert_second_call_writes_nothing(lambda: bench_ab.prepare_picker_corpus(3, 2))

    def test_document_corpus(self):
        doc = Path(self.temp.name) / "doc.org"
        doc.write_text("* One\ntext\n")
        out = Path(self.temp.name) / "out"
        self.assert_second_call_writes_nothing(
            lambda: bench_ab.prepare_corpus([doc], 0, out, 2))
        self.assertTrue(any(row[0].startswith("ab-corpus/") for row in listing(self.root)))

    def test_directory_tree(self):
        cache = fixture_cache.root() / "directory-trees"
        self.assert_second_call_writes_nothing(
            lambda: directory_tree_fixture.prepare_cached(1_000, cache))

    def test_directory_tree_survives_a_move(self):
        cache = fixture_cache.root() / "directory-trees"
        directory_tree_fixture.prepare_cached(1_000, cache)
        moved = Path(self.temp.name) / "moved"
        shutil.copytree(cache, moved, symlinks=True)
        manifest = directory_tree_fixture.prepare_cached(1_000, moved)
        self.assertTrue(manifest["root"].startswith(str(moved.resolve())))

    @unittest.skipIf(deep_open_timing is None, "needs pyte")
    def test_deep_open_fixtures(self):
        root = fixture_cache.root() / "deep-open-timing"
        self.assert_second_call_writes_nothing(lambda: deep_open_timing.fixtures(root))
        self.assertEqual(sorted(path.name for path in root.iterdir()),
                         ["big.rs", "fixtures.json", "huge.rs", "mode.rs"])
        (root / "fixtures.json").write_text("{}")  # a stale stamp regenerates
        deep_open_timing.fixtures(root)
        self.assertIn("FIXTURE_REV", (root / "fixtures.json").read_text())


if __name__ == "__main__":
    unittest.main()
