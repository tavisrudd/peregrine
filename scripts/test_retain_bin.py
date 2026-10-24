"""Deterministic retained-binary tests with temporary Git and Cargo stubs."""

from __future__ import annotations

import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest


SOURCE_SCRIPT = Path(__file__).with_name("retain-bin.sh")
REAL_FLOCK = shutil.which("flock") or "/usr/bin/flock"
REAL_CP = shutil.which("cp") or "/usr/bin/cp"


class RetainBinTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="retain-bin-test-")
        self.root = Path(self.temp.name)
        self.repo = self.root / "repo"
        self.repo.mkdir()
        self.cache = self.root / "cache"
        self.tools = self.root / "tools"
        self.tools.mkdir()
        self.log = self.root / "cargo.log"
        self.lock_log = self.root / "lock.log"
        self.copy_ready = self.root / "copy-ready"
        self.release_copy = self.root / "release-copy"
        self.children: list[subprocess.Popen[str]] = []
        self._make_stubs()
        self._make_repo()

    def tearDown(self) -> None:
        self.release_copy.touch()
        for process in self.children:
            if process.poll() is None:
                try:
                    process.communicate(timeout=2)
                except subprocess.TimeoutExpired:
                    process.terminate()
                    try:
                        process.communicate(timeout=2)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.communicate()
        self.temp.cleanup()

    def _write(self, path: Path, contents: str, executable: bool = False) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(contents)
        if executable:
            path.chmod(0o755)

    def _run_git(self, *args: str) -> str:
        return subprocess.run(
            ["git", "-C", str(self.repo), *args],
            check=True,
            text=True,
            capture_output=True,
        ).stdout.strip()

    def _make_repo(self) -> None:
        self._run_git("init", "--initial-branch=main")
        self._run_git("config", "user.name", "Retention test")
        self._run_git("config", "user.email", "retention@example.invalid")
        self._write(
            self.repo / "Cargo.toml",
            '[package]\nname = "org-view"\nversion = "0.1.0"\nedition = "2021"\n',
        )
        self._write(self.repo / ".retained-packages", "org-view\n")
        self._write(self.repo / "tree-marker", "before-render-crate\n")
        self._write(
            self.repo / "scripts/retain-bin.sh",
            SOURCE_SCRIPT.read_text(),
            executable=True,
        )
        self._write(
            self.repo / "scripts/guarded-cargo",
            Path(__file__).with_name("guarded-cargo").read_text(),
            executable=True,
        )
        self._run_git("add", ".")
        self._run_git("commit", "-m", "legacy package tree")
        self.legacy = self._run_git("rev-parse", "HEAD")

        self._write(
            self.repo / "Cargo.toml",
            '[workspace]\nmembers = [".", "crates/ov-render"]\nresolver = "2"\n\n'
            '[package]\nname = "org-view"\nversion = "0.1.0"\nedition = "2021"\n',
        )
        self._write(self.repo / ".retained-packages", "org-view\nov-render\n")
        self._write(self.repo / "tree-marker", "with-render-crate\n")
        self._write(
            self.repo / "crates/ov-render/Cargo.toml",
            '[package]\nname = "ov-render"\nversion = "0.1.0"\nedition = "2021"\n',
        )
        self._run_git("add", ".")
        self._run_git("commit", "-m", "add renderer package")
        self.current = self._run_git("rev-parse", "HEAD")

    def _make_stubs(self) -> None:
        self._write(
            self.tools / "cargo",
            """#!/usr/bin/env bash
set -euo pipefail
command_name="$1"
shift
case "$command_name" in
  metadata)
    printf '%s\\tmetadata\\n' "$TEST_ID" >> "$TEST_CARGO_LOG"
    python3 -c 'import json, pathlib; print(json.dumps({"packages": [{"name": name} for name in pathlib.Path(".retained-packages").read_text().splitlines()]}))'
    ;;
  clean)
    printf '%s\\tclean\\t%s\\n' "$TEST_ID" "$*" >> "$TEST_CARGO_LOG"
    ;;
  build)
    mkdir -p "$CARGO_TARGET_DIR/release"
    git rev-parse HEAD > "$CARGO_TARGET_DIR/release/org-view"
    printf '%s\\tbuild\\t%s\\n' "$TEST_ID" "$(git rev-parse HEAD)" >> "$TEST_CARGO_LOG"
    ;;
  test)
    mkdir -p "$CARGO_TARGET_DIR/release"
    test_binary="$CARGO_TARGET_DIR/release/org-view-tests"
    git rev-parse HEAD > "$test_binary"
    chmod +x "$test_binary"
    printf '%s\\ttest-corpus\\t%s\\n' "$TEST_ID" "${OV_EMBED_TEST_CORPUS:-unset}" >> "$TEST_CARGO_LOG"
    printf '{"reason":"compiler-artifact","executable":"%s","target":{"name":"org-view"},"profile":{"test":true}}\\n' "$test_binary"
    ;;
  *) echo "unexpected Cargo command: $command_name" >&2; exit 2 ;;
esac
""",
            executable=True,
        )
        self._write(
            self.tools / "rustc",
            "#!/usr/bin/env bash\nprintf 'rustc 1.93.1 (test stub)\\n'\n",
            executable=True,
        )
        self._write(
            self.tools / "cp",
            """#!/usr/bin/env bash
set -euo pipefail
if [[ "${TEST_HOLD_COPY:-}" == yes && "$TEST_ID" == A ]]; then
  : > "$TEST_COPY_READY"
  while [[ ! -e "$TEST_RELEASE_COPY" ]]; do sleep 0.01; done
fi
exec "$TEST_REAL_CP" "$@"
""",
            executable=True,
        )
        self._write(
            self.tools / "flock",
            f"""#!/usr/bin/env bash
set -euo pipefail
fd="${{!#}}"
lock_path="$(readlink "/proc/$PPID/fd/$fd" 2>/dev/null || true)"
if [[ -e "$OV_BUILD_LOCK" && "$lock_path" -ef "$OV_BUILD_LOCK" ]]; then
  printf '%s\\n' "$TEST_ID" >> "$TEST_LOCK_LOG"
fi
exec "{REAL_FLOCK}" "$@"
""",
            executable=True,
        )

    def _environment(self, test_id: str, hold_copy: bool = False) -> dict[str, str]:
        env = os.environ.copy()
        env.update(
            {
                "PATH": f"{self.tools}:{os.environ['PATH']}",
                "OV_PERF_CACHE": str(self.cache),
                "OV_BUILD_LOCK": str(self.root / "build.lock"),
                "OV_MIN_AVAIL_GB": "0",
                "OV_BUILD_JOBS": "1",
                "TEST_CARGO_LOG": str(self.log),
                "TEST_LOCK_LOG": str(self.lock_log),
                "TEST_COPY_READY": str(self.copy_ready),
                "TEST_RELEASE_COPY": str(self.release_copy),
                "TEST_REAL_CP": REAL_CP,
                "TEST_ID": test_id,
                "TEST_HOLD_COPY": "yes" if hold_copy else "no",
            }
        )
        return env

    def _retain(self, revision: str, test_id: str, hold_copy: bool = False):
        process = subprocess.Popen(
            [str(self.repo / "scripts/retain-bin.sh"), revision],
            cwd=self.repo,
            env=self._environment(test_id, hold_copy),
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        self.children.append(process)
        return process

    def _wait_for(self, path: Path, process: subprocess.Popen[str]) -> None:
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            if path.exists():
                return
            if process.poll() is not None:
                stdout, stderr = process.communicate()
                self.fail(f"retainer exited before barrier: {stdout}\n{stderr}")
            time.sleep(0.01)
        self.fail(f"retainer did not reach barrier {path.name}")

    def _wait_for_lock_id(self, test_id: str, process: subprocess.Popen[str]) -> None:
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            if self.lock_log.exists() and test_id in self.lock_log.read_text().splitlines():
                return
            if process.poll() is not None:
                stdout, stderr = process.communicate()
                self.fail(f"retainer exited before lock barrier: {stdout}\n{stderr}")
            time.sleep(0.01)
        self.fail(f"retainer {test_id} did not attempt the shared target lock")

    def _manifest_row(self, revision: str) -> dict[str, str]:
        lines = (self.cache / "bin/MANIFEST.tsv").read_text().splitlines()
        header = lines[0].split("\t")
        for line in lines[1:]:
            row = dict(zip(header, line.split("\t")))
            if row["rev"] == revision[:12]:
                return row
        self.fail(f"manifest lacks revision {revision[:12]}")

    def _assert_retained(self, revision: str) -> None:
        name = f"org-view-{revision[:12]}-native"
        binary = self.cache / "bin" / name
        expected = f"{revision}\n".encode()
        self.assertEqual(binary.read_bytes(), expected)
        row = self._manifest_row(revision)
        self.assertEqual(row["name"], name)
        self.assertEqual(row["dirty"], "clean")
        self.assertEqual(row["rustc"], "rustc 1.93.1 (test stub)")
        self.assertEqual(row["profile"], "release")
        self.assertEqual(row["sha256"], hashlib.sha256(expected).hexdigest())
        self.assertEqual(row["recipe"], f"scripts/retain-bin.sh {revision[:12]}")

    def test_legacy_revision_cleans_only_packages_that_exist(self) -> None:
        process = self._retain(self.legacy, "legacy")
        stdout, stderr = process.communicate(timeout=30)
        self.assertEqual(process.returncode, 0, stdout + stderr)
        calls = self.log.read_text().splitlines()
        self.assertIn("legacy\tmetadata", calls)
        self.assertIn("legacy\tclean\t--profile release -p org-view", calls)
        self.assertFalse(any("ov-render" in line and "clean" in line for line in calls))
        self._assert_retained(self.legacy)

    def test_retained_tests_request_frozen_corpus_even_if_caller_disables_it(self) -> None:
        env = self._environment("embedded")
        env["OV_EMBED_TEST_CORPUS"] = "0"
        result = subprocess.run(
            [str(self.repo / "scripts/retain-bin.sh"), self.current, "--tests"],
            cwd=self.repo,
            env=env,
            text=True,
            capture_output=True,
            timeout=30,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("embedded\ttest-corpus\t1", self.log.read_text().splitlines())
        retained = self.cache / "bin" / f"org-view-tests-{self.current[:12]}-native"
        self.assertEqual(retained.read_text(), f"{self.current}\n")

    def test_adding_missing_tests_reuses_the_frozen_application(self) -> None:
        first = self._retain(self.current, "first")
        stdout, stderr = first.communicate(timeout=30)
        self.assertEqual(first.returncode, 0, stdout + stderr)
        binary = self.cache / "bin" / f"org-view-{self.current[:12]}-native"
        digest = hashlib.sha256(binary.read_bytes()).hexdigest()
        result = subprocess.run(
            [str(self.repo / "scripts/retain-bin.sh"), self.current, "--tests"],
            cwd=self.repo,
            env=self._environment("upgrade"),
            text=True,
            capture_output=True,
            timeout=30,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        calls = self.log.read_text().splitlines()
        self.assertFalse(any(line.startswith("upgrade\tbuild\t") for line in calls))
        self.assertIn("upgrade\ttest-corpus\t1", calls)
        self.assertIn(
            "upgrade\tclean\t--profile release -p org-view -p ov-render", calls
        )
        self.assertEqual(hashlib.sha256(binary.read_bytes()).hexdigest(), digest)
        self.assertEqual(len((self.cache / "bin/MANIFEST.tsv").read_text().splitlines()), 3)

    def test_distinct_revision_retains_hold_target_transaction_through_copy(self) -> None:
        first = self._retain(self.legacy, "A", hold_copy=True)
        self._wait_for(self.copy_ready, first)
        second = self._retain(self.current, "B")
        self._wait_for_lock_id("B", second)
        direct_env = self._environment("C")
        direct_guard = subprocess.Popen(
            [str(self.repo / "scripts/guarded-cargo"), "metadata", "--no-deps"],
            cwd=self.repo,
            env=direct_env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        self.children.append(direct_guard)
        self._wait_for_lock_id("C", direct_guard)

        calls_before_release = self.log.read_text().splitlines()
        self.assertFalse(any(line.startswith("B\t") for line in calls_before_release))
        self.assertFalse(any(line.startswith("C\t") for line in calls_before_release))

        self.release_copy.touch()
        first_out, first_err = first.communicate(timeout=30)
        second_out, second_err = second.communicate(timeout=30)
        direct_out, direct_err = direct_guard.communicate(timeout=30)
        self.assertEqual(first.returncode, 0, first_out + first_err)
        self.assertEqual(second.returncode, 0, second_out + second_err)
        self.assertEqual(direct_guard.returncode, 0, direct_out + direct_err)

        calls = self.log.read_text().splitlines()
        self.assertIn("A\tclean\t--profile release -p org-view", calls)
        self.assertIn(
            "B\tclean\t--profile release -p org-view -p ov-render", calls
        )
        self._assert_retained(self.legacy)
        self._assert_retained(self.current)

    def test_guard_rejects_invalid_or_mismatched_inherited_descriptors(self) -> None:
        guard = self.repo / "scripts/guarded-cargo"
        invalid_env = self._environment("invalid")
        invalid_env["OV_BUILD_LOCK_FD"] = "999"
        invalid = subprocess.run(
            [str(guard), "metadata"],
            cwd=self.repo,
            env=invalid_env,
            text=True,
            capture_output=True,
        )
        self.assertEqual(invalid.returncode, 2)
        self.assertIn("OV_BUILD_LOCK_FD must name the configured build lock", invalid.stderr)

        other_lock = self.root / "unrelated.lock"
        fd = os.open(other_lock, os.O_CREAT | os.O_RDWR, 0o600)
        try:
            mismatched_env = self._environment("mismatched")
            mismatched_env["OV_BUILD_LOCK_FD"] = str(fd)
            mismatched = subprocess.run(
                [str(guard), "metadata"],
                cwd=self.repo,
                env=mismatched_env,
                pass_fds=(fd,),
                text=True,
                capture_output=True,
            )
        finally:
            os.close(fd)
        self.assertEqual(mismatched.returncode, 2)
        self.assertIn(
            "OV_BUILD_LOCK_FD must name the configured build lock", mismatched.stderr
        )

    def test_inherited_lock_keeps_guard_memory_refusal_active(self) -> None:
        env = self._environment("low-memory")
        env["OV_MIN_AVAIL_GB"] = "999999"
        result = subprocess.run(
            [str(self.repo / "scripts/retain-bin.sh"), self.legacy],
            cwd=self.repo,
            env=env,
            text=True,
            capture_output=True,
        )
        self.assertEqual(result.returncode, 75, result.stdout + result.stderr)
        self.assertIn("guarded-cargo: only", result.stderr)
        self.assertIn("refusing to build", result.stderr)
        self.assertFalse(self.log.exists())
        self.assertFalse((self.cache / "bin/MANIFEST.tsv").exists())


if __name__ == "__main__":
    unittest.main()
