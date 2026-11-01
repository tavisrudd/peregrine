#!/usr/bin/env python3
"""Create deterministic, content-addressed nested directory scan fixtures."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fixture_cache  # noqa: E402
from directory_markers import SOURCE_MARKER, ignored_marker, preview_marker  # noqa: E402

CACHE = fixture_cache.root() / "directory-trees"
SCHEMA = 3
WIDE_SIBLINGS = 64
DEEP_DEPTH = 40
BALANCED_FANOUT = 4
BALANCED_DEPTH = 4
PREVIEW_MARKER = preview_marker(0)
IGNORED_PATHS = ("ignored/ignored.org", "target/generated.org")
GITIGNORE_TEXT = ".gitignore\nignored/\ntarget/\n"


def _balanced_directories() -> list[str]:
    paths = ["balanced"]
    level = ["balanced"]
    for _depth in range(1, BALANCED_DEPTH + 1):
        level = [f"{parent}/b{child}" for parent in level
                 for child in range(BALANCED_FANOUT)]
        paths.extend(level)
    return paths


def _file_distribution(file_count: int) -> dict[str, int]:
    remaining = file_count - 2
    wide = remaining * 60 // 100
    deep = remaining * 10 // 100
    return {"root": 2, "wide": wide, "deep": deep,
            "balanced": remaining - wide - deep}


def _entries(file_count: int) -> tuple[list[str], list[tuple[str, str]]]:
    if file_count not in (1_000, 5_000, 10_000):
        raise ValueError("file_count must be 1000, 5000 or 10000")
    directories = ["wide", "deep", "balanced"]
    directories.extend(f"wide/w{index:02}" for index in range(WIDE_SIBLINGS))
    deep_levels = []
    deep_path = "deep"
    for index in range(DEEP_DEPTH):
        deep_path = f"{deep_path}/d{index:02}"
        deep_levels.append(deep_path)
    # Each path encodes its ancestors, but every parent is explicitly listed.
    directories.extend(deep_levels)
    directories.extend(_balanced_directories()[1:])

    distribution = _file_distribution(file_count)
    files: list[tuple[str, str]] = [
        ("000-preview.org", f"* Startup preview\n{PREVIEW_MARKER}\n"),
        ("source.org", f"* Displayed source\n{SOURCE_MARKER}\n"),
    ]
    next_id = 1
    for _ in range(distribution["wide"]):
        branch = next_id % WIDE_SIBLINGS
        name = f"file-{next_id:05}.org"
        files.append((f"wide/w{branch:02}/{name}",
                      f"* Wide item {next_id}\n{preview_marker(next_id)}\n"))
        next_id += 1
    for _ in range(distribution["deep"]):
        level = next_id % DEEP_DEPTH
        path = deep_levels[level]
        name = f"file-{next_id:05}.org"
        files.append((f"{path}/{name}",
                      f"* Deep item {next_id}\n{preview_marker(next_id)}\n"))
        next_id += 1
    leaves = _balanced_directories()[-BALANCED_FANOUT ** BALANCED_DEPTH:]
    for _ in range(distribution["balanced"]):
        branch = next_id % len(leaves)
        name = f"file-{next_id:05}.org"
        files.append((f"{leaves[branch]}/{name}",
                      f"* Balanced item {next_id}\n{preview_marker(next_id)}\n"))
        next_id += 1
    files.extend((path, f"* Ignored item\n{ignored_marker(index)}\n")
                 for index, path in enumerate(IGNORED_PATHS))
    files.sort(key=lambda item: item[0])
    return sorted(set(directories)), files


def _manifest(root: Path, file_count: int, directories: list[str],
              files: list[tuple[str, str]], digest: str) -> dict:
    distribution = _file_distribution(file_count)
    accepted_directories = len(directories)
    return {
        "schema": SCHEMA,
        "digest": digest,
        "root": str(root.resolve()),
        "invocation_dir": str((root / "wide" / "w00").resolve()),
        "source": str((root / "source.org").resolve()),
        "preview": str((root / "000-preview.org").resolve()),
        "source_marker": SOURCE_MARKER,
        "preview_marker": PREVIEW_MARKER,
        "accepted_files": file_count,
        "accepted_directories": accepted_directories,
        "accepted_nodes": file_count + accepted_directories,
        "ignored_paths": [".gitignore", *IGNORED_PATHS],
        "topology": {
            "wide_siblings": WIDE_SIBLINGS,
            "deep_depth": DEEP_DEPTH,
            "balanced_fanout": BALANCED_FANOUT,
            "balanced_depth": BALANCED_DEPTH,
        },
        "file_distribution": distribution,
        "file_entries_including_ignored": len(files),
    }


def _content_digest(file_count: int, directories: list[str],
                    files: list[tuple[str, str]]) -> str:
    digest = hashlib.sha256()
    digest.update(json.dumps({"schema": SCHEMA, "file_count": file_count,
                              "topology": [WIDE_SIBLINGS, DEEP_DEPTH,
                                           BALANCED_FANOUT, BALANCED_DEPTH]},
                             sort_keys=True).encode())
    for directory in directories:
        digest.update(b"D\0" + directory.encode() + b"\0")
    for directory in ("ignored", "target", ".git"):
        digest.update(b"D\0" + directory.encode() + b"\0")
    for path, body in files:
        digest.update(b"F\0" + path.encode() + b"\0" + body.encode() + b"\0")
    digest.update(b"F\0.gitignore\0" + GITIGNORE_TEXT.encode())
    return digest.hexdigest()


def generate(root: Path, file_count: int) -> dict:
    """Populate one project root and return its manifest; destination must not exist."""
    root = Path(root)
    directories, files = _entries(file_count)
    digest = _content_digest(file_count, directories, files)
    root.mkdir(parents=True, exist_ok=False)
    subprocess.run(
        ["git", "init", "--quiet", "--initial-branch=main", "--template=", str(root)],
        check=True,
        env={**os.environ, "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"},
    )
    (root / ".gitignore").write_text(GITIGNORE_TEXT)
    for directory in directories:
        (root / directory).mkdir(parents=True, exist_ok=True)
    for directory in ("ignored", "target"):
        (root / directory).mkdir()
    for relative, body in files:
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(body)
    if len(directories) != 447:
        raise AssertionError(f"fixture topology changed: expected 447 directories, got {len(directories)}")
    manifest = _manifest(root, file_count, directories, files, digest)
    (root.parent / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    return manifest


def prepare_cached(file_count: int, cache: Path = CACHE) -> dict:
    directories, files = _entries(file_count)
    digest = _content_digest(file_count, directories, files)
    layout = Path(cache) / digest
    root = layout / "f"
    manifest_path = layout / "manifest.json"
    if root.is_dir() and manifest_path.is_file():
        manifest = json.loads(manifest_path.read_text())
        if manifest.get("digest") == digest and manifest.get("accepted_files") == file_count:
            manifest = _located(manifest, root)
            _verify_cached(root, file_count, directories, files, manifest)
            return manifest
        raise RuntimeError(f"content-addressed fixture manifest mismatch: {manifest_path}")

    layout.parent.mkdir(parents=True, exist_ok=True)
    staging = Path(tempfile.mkdtemp(prefix=f".{digest[:12]}-", dir=layout.parent))
    try:
        manifest = generate(staging / "f", file_count)
        staging.rename(layout)
    except OSError:
        if not root.is_dir():
            raise
    finally:
        if staging.exists():
            shutil.rmtree(staging)
    if manifest_path.is_file():
        manifest = _located(json.loads(manifest_path.read_text()), root)
        manifest_path.write_text(json.dumps(manifest, indent=2) + "\n")
        _verify_cached(root, file_count, directories, files, manifest)
        return manifest
    raise RuntimeError(f"content-addressed fixture could not be prepared: {root}")


def _located(manifest: dict, root: Path) -> dict:
    """The manifest with its absolute paths set for where ROOT is now, so a
    fixture directory that was moved or copied still verifies; nothing is written."""
    return {**manifest, "root": str(root.resolve()),
            "invocation_dir": str((root / "wide" / "w00").resolve()),
            "source": str((root / "source.org").resolve()),
            "preview": str((root / "000-preview.org").resolve())}


def _verify_cached(root: Path, file_count: int, directories: list[str],
                   files: list[tuple[str, str]], manifest: dict) -> None:
    expected_dirs = set(directories) | {".git", "ignored", "target"}
    actual_dirs = {path.relative_to(root).as_posix() for path in root.rglob("*")
                   if path.is_dir() and path.relative_to(root).parts[0] != ".git"
                   or path == root / ".git"}
    expected_files = {path: body for path, body in files}
    expected_files[".gitignore"] = GITIGNORE_TEXT
    actual_files = {path.relative_to(root).as_posix(): path.read_text()
                    for path in root.rglob("*") if path.is_file()
                    and path.relative_to(root).parts[0] != ".git"}
    repository = subprocess.run(
        ["git", "-C", str(root / "wide" / "w00"), "rev-parse", "--show-toplevel"],
        check=True, capture_output=True, text=True,
        env={**os.environ, "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"},
    )
    if (actual_dirs != expected_dirs or actual_files != expected_files
            or manifest.get("accepted_files") != file_count
            or manifest.get("accepted_directories") != len(directories)
            or manifest.get("root") != str(root.resolve())
            or Path(repository.stdout.strip()) != root.resolve()):
        raise RuntimeError(f"cached nested-tree fixture failed verification: {root}")


class FixtureTests(unittest.TestCase):
    def test_cached_fixture_has_exact_topology_and_content(self):
        with tempfile.TemporaryDirectory(prefix="directory-tree-test-") as temporary:
            cache = Path(temporary)
            manifest = prepare_cached(1_000, cache)
            again = prepare_cached(1_000, cache)
            root = Path(manifest["root"])
            self.assertEqual(manifest, again)
            self.assertEqual(manifest["accepted_directories"], 447)
            self.assertEqual(manifest["accepted_nodes"], 1_447)
            self.assertEqual(manifest["topology"], {
                "wide_siblings": 64, "deep_depth": 40,
                "balanced_fanout": 4, "balanced_depth": 4,
            })
            directories = {path.relative_to(root).as_posix() for path in root.rglob("*")
                           if path.is_dir()
                           and path.relative_to(root).parts[0] not in (".git", "ignored", "target")}
            self.assertEqual(sum(path.startswith("wide/w") for path in directories), 64)
            self.assertEqual(sum(path.startswith("balanced/") for path in directories), 340)
            deep = {path for path in directories if path.startswith("deep/")}
            self.assertEqual(len(deep), 40)
            self.assertIn("deep/d00/d01/d02", deep)
            self.assertEqual(manifest["file_distribution"]["root"], 2)
            self.assertEqual(Path(manifest["invocation_dir"]), root / "wide" / "w00")
            self.assertEqual(Path(manifest["source"]).read_text().splitlines()[-1],
                             manifest["source_marker"])
            self.assertEqual((root / ".gitignore").read_text(), GITIGNORE_TEXT)
            self.assertEqual(manifest["ignored_paths"][0], ".gitignore")
            self.assertEqual(subprocess.run(
                ["git", "-C", str(root), "check-ignore", "-q", ".gitignore"],
                env={**os.environ, "GIT_CONFIG_NOSYSTEM": "1",
                     "GIT_CONFIG_GLOBAL": "/dev/null"},
            ).returncode, 0)
            self.assertEqual(Path(manifest["preview"]).read_text().splitlines()[-1],
                             manifest["preview_marker"])
            for ignored in manifest["ignored_paths"]:
                self.assertTrue((root / ignored).is_file())


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--files", type=int, choices=(1_000, 5_000, 10_000), required=True)
    parser.add_argument("--cache", type=Path, default=CACHE)
    args = parser.parse_args()
    print(json.dumps(prepare_cached(args.files, args.cache), indent=2))


if __name__ == "__main__":
    main()
