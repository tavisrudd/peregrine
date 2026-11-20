"""A run that finds its stable fixtures writes nothing into the fixture directory."""

from __future__ import annotations

import os
import io
import hashlib
import json
from contextlib import redirect_stdout
from pathlib import Path
import shutil
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench_ab  # noqa: E402
import bench_motion  # noqa: E402
import bench  # noqa: E402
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
        self.assert_second_call_writes_nothing(lambda: bench_ab.prepare_picker_corpus())

    def test_picker_cache_rejects_changed_archived_file(self):
        root, _, _, _ = bench_ab.prepare_picker_corpus()
        (root / "C1/index.org").write_text("changed")
        with self.assertRaisesRegex(ValueError, "cached picker file mismatch"):
            bench_ab.prepare_picker_corpus()

    def test_pinned_fixture_rejects_wrong_or_corrupt_digest(self):
        path = "README.md"
        digest = fixture_cache.FILES[path]
        with self.assertRaisesRegex(ValueError, "digest mismatch"):
            fixture_cache.pinned(fixture_cache.REV, path, "0" * 64)
        target = fixture_cache.pinned(fixture_cache.REV, path, digest)
        target.write_text("corrupt")
        with self.assertRaisesRegex(ValueError, "digest mismatch"):
            fixture_cache.pinned(fixture_cache.REV, path, digest)

    @unittest.skipIf(deep_open_timing is None, "needs pyte")
    def test_startup_default_never_generates_synthetic(self):
        with patch.object(bench, "source_heavy_fixture", side_effect=AssertionError("synthetic")):
            deep_open_timing.startup_fixtures(self.root / "startup")
        self.assertFalse((self.root / "startup/synthetic.org").exists())
        self.assertIn("navigation.org", deep_open_timing.STARTUP_CASES)

    def test_standalone_default_never_generates_synthetic(self):
        output = io.StringIO()
        with patch.object(bench, "source_heavy_fixture", side_effect=AssertionError("synthetic")), \
                patch.object(bench, "fixture", side_effect=AssertionError("synthetic")), \
                patch.object(bench, "run", return_value=(0.01, "digest")), \
                patch.object(sys, "argv", ["bench.py", "--rounds", "1", "--warmup", "0"]), \
                redirect_stdout(output):
            bench.main()
        self.assertFalse(json.loads(output.getvalue())["synthetic"])

    def test_ab_default_inputs_are_pinned_without_synthetic(self):
        out = Path(self.temp.name) / "out"
        paths = ["README.md", "tests/corpus/agents-guide.md", "tests/corpus/performance.org",
                 "notes/C1/report--code-review-2026-09-28.org",
                 "docs/window-and-position-plan-2026-09-28.org",
                 "docs/adr-0001-render-system.org", "notes/C600/index.org",
                 "docs/context/drawing-and-input.org"]
        captured = {}

        def stop(args, *_):
            captured["scroll"] = args.scroll_file
            raise RuntimeError("reached real corpus")

        with patch.object(bench_ab, "source_heavy_fixture", side_effect=AssertionError("synthetic")), \
                patch.object(bench_ab, "prepare_corpus", wraps=bench_ab.prepare_corpus) as prepare, \
                patch.object(bench_ab, "run_print", side_effect=stop), \
                patch.object(sys, "argv", ["bench_ab.py", "a", "b", "--out", str(out)]):
            with self.assertRaisesRegex(RuntimeError, "reached real corpus"):
                bench_ab.main()
        docs = prepare.call_args.args[0]
        self.assertEqual(len(docs), len(paths))
        for actual, source in zip(docs, paths):
            expected = fixture_cache.FILES[source]
            self.assertEqual(actual, self.root / "pinned" / expected / Path(source).name)
            self.assertEqual(hashlib.sha256(actual.read_bytes()).hexdigest(), expected)
        source = "src/tui/source_view.rs"
        expected = fixture_cache.FILES[source]
        self.assertEqual(captured["scroll"], self.root / "pinned" / expected / Path(source).name)
        self.assertEqual(hashlib.sha256(captured["scroll"].read_bytes()).hexdigest(), expected)

    def test_document_corpus(self):
        doc = Path(self.temp.name) / "doc.org"
        doc.write_text("* One\ntext\n")
        out = Path(self.temp.name) / "out"
        self.assert_second_call_writes_nothing(
            lambda: bench_ab.prepare_corpus([doc], 0, out, 2))
        self.assertTrue(any(row[0].startswith("ab-corpus/") for row in listing(self.root)))

    def test_stress_join_uses_distinct_real_input(self):
        a = Path(self.temp.name) / "a.org"
        b = Path(self.temp.name) / "b.org"
        a.write_text("* First document\n")
        b.write_text("* Different document\n")
        _, corpus = bench_ab.prepare_corpus([a, b], 0, Path(self.temp.name), 1)
        joined = Path(corpus[0]["paths"][(2, 0)]).read_bytes()
        self.assertEqual(Path(corpus[0]["paths"][(1, 0)]).read_bytes(), b.read_bytes())
        self.assertEqual(joined, b.read_bytes() + b"\n" + a.read_bytes())
        self.assertEqual(corpus[0]["source"], str(a))
        self.assertEqual(corpus[0]["base_source"], str(b))

    def test_motion_surface_ignores_live_checkout_changes(self):
        fake = Path(self.temp.name) / "checkout"
        (fake / "src").mkdir(parents=True)
        (fake / "src/tui.rs").write_text("changed checkout")
        target, source = bench_motion.source_target(fake, "src/tui.rs")
        self.assertNotIn(str(fake), target)
        self.assertEqual(source["sha256"], fixture_cache.FILES["src/tui.rs"])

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
                         ["big.rs", "fixtures.json", "huge-mixed.rs", "huge.rs", "mode.rs"])
        mixed = (root / "huge-mixed.rs").read_bytes()
        self.assertIn(fixture_cache.pinned(fixture_cache.REV, "src/tui.rs",
                                           fixture_cache.FILES["src/tui.rs"]).read_bytes(), mixed)
        target = ("fn " + deep_open_timing.DEEP_NAME).encode()
        self.assertEqual(mixed.count(target), 1)
        self.assertLessEqual(abs(mixed[:mixed.index(target)].count(b"\n") + 1 - 60892), 32)
        (root / "fixtures.json").write_text("{}")  # a stale stamp regenerates
        deep_open_timing.fixtures(root)
        self.assertIn("FIXTURE_REV", (root / "fixtures.json").read_text())


if __name__ == "__main__":
    unittest.main()
