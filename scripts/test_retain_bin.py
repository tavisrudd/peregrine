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

    def run_fast(
        self, revision: str, arm: str, repository: Path, test_id: str, *extra: str
    ):
        return subprocess.run(
            [str(repository / "scripts/retain-bin.sh"), revision, "--fast-arm", arm, *extra],
            cwd=repository, env=self._environment(test_id), text=True,
            capture_output=True, timeout=30,
        )

    def _make_repo(self) -> None:
        self._run_git("init", "--initial-branch=main")
        self._run_git("config", "user.name", "Retention test")
        self._run_git("config", "user.email", "retention@example.invalid")
        self._write(
            self.repo / "Cargo.toml",
            '[package]\nname = "peregrine"\nversion = "0.1.0"\nedition = "2021"\n',
        )
        self._write(self.repo / ".retained-packages", "peregrine\n")
        self._write(
            self.repo / ".cargo/bench-fast.toml",
            (SOURCE_SCRIPT.parent.parent / ".cargo/bench-fast.toml").read_text(),
        )
        self._write(self.repo / "tree-marker", "before-render-crate\n")
        self._write(
            self.repo / "scripts/retain-bin.sh",
            SOURCE_SCRIPT.read_text(),
            executable=True,
        )
        self._write(
            self.repo / "scripts/test-ledger",
            Path(__file__).with_name("test-ledger").read_text(),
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
            '[workspace]\nmembers = [".", "crates/pere-render"]\nresolver = "2"\n\n'
            '[package]\nname = "peregrine"\nversion = "0.1.0"\nedition = "2021"\n',
        )
        # The current tree has the application library; the legacy one only
        # the `pere` binary target.
        self._write(self.repo / ".retained-packages", "peregrine lib\npere-render lib\n")
        self._write(self.repo / "tree-marker", "with-render-crate\n")
        self._write(
            self.repo / "crates/pere-render/Cargo.toml",
            '[package]\nname = "pere-render"\nversion = "0.1.0"\nedition = "2021"\n',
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
printf '%s\tfixture-root\t%s\n' "$TEST_ID" "${PERE_CARGO_FIXTURE_ROOT:-unset}" >> "$TEST_CARGO_LOG"
profile=release
previous=""
for argument in "$@"; do
  [[ "$previous" == --profile ]] && profile="$argument"
  previous="$argument"
done
profile_dir="$profile"
[[ "$profile" == dev ]] && profile_dir=debug
case "$command_name" in
  metadata)
    printf '%s\\tmetadata\\n' "$TEST_ID" >> "$TEST_CARGO_LOG"
    python3 -c 'import json, pathlib; print(json.dumps({"packages": [{"name": line.split()[0], "targets": [{"name": line.split()[0], "kind": line.split()[1:]}]} for line in pathlib.Path(".retained-packages").read_text().splitlines()]}))'
    ;;
  clean)
    printf '%s\\tclean\\t%s\\n' "$TEST_ID" "$*" >> "$TEST_CARGO_LOG"
    ;;
  build)
    mkdir -p "$CARGO_TARGET_DIR/$profile_dir"
    git rev-parse HEAD > "$CARGO_TARGET_DIR/$profile_dir/pere"
    printf '%s\\tbuild\\t%s\\n' "$TEST_ID" "$(git rev-parse HEAD)" >> "$TEST_CARGO_LOG"
    ;;
  test)
    mkdir -p "$CARGO_TARGET_DIR/$profile_dir"
    test_binary="$CARGO_TARGET_DIR/$profile_dir/peregrine-tests"
    git rev-parse HEAD > "$test_binary"
    chmod +x "$test_binary"
    printf '%s\\ttest-corpus\\t%s\\n' "$TEST_ID" "${PERE_EMBED_TEST_CORPUS:-unset}" >> "$TEST_CARGO_LOG"
    test_name=pere
    [[ " $* " == *" --lib "* ]] && test_name=peregrine
    printf '%s\\ttest-target\\t%s\\n' "$TEST_ID" "$test_name" >> "$TEST_CARGO_LOG"
    printf '{"reason":"compiler-artifact","executable":"%s","target":{"name":"%s"},"profile":{"test":true}}\\n' "$test_binary" "$test_name"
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
if [[ -e "$PERE_BUILD_LOCK" && "$lock_path" -ef "$PERE_BUILD_LOCK" ]]; then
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
                "PERE_PERF_CACHE": str(self.cache),
                "PERE_BUILD_LOCK": str(self.root / "build.lock"),
                "PERE_MIN_AVAIL_GB": "0",
                "PERE_BUILD_JOBS": "1",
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

    def _retained(self, prefix: str, revision: str) -> Path:
        # Names carry a key of the revision's profile sections between the
        # revision and the target level.
        matches = list((self.cache / "bin").glob(f"{prefix}-{revision[:12]}-p*-native"))
        self.assertEqual(len(matches), 1, matches)
        return matches[0]

    def _assert_retained(self, revision: str) -> None:
        binary = self._retained("peregrine", revision)
        name = binary.name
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
        self.assertIn("legacy\tclean\t--profile release -p peregrine", calls)
        self.assertFalse(any("pere-render" in line and "clean" in line for line in calls))
        self._assert_retained(self.legacy)

    def test_retained_tests_request_frozen_corpus_even_if_caller_disables_it(self) -> None:
        env = self._environment("embedded")
        env["PERE_EMBED_TEST_CORPUS"] = "0"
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
        self.assertIn("embedded\ttest-target\tperegrine", self.log.read_text().splitlines())
        self.assertIn(
            f"embedded\tfixture-root\t{self.cache / 'worktrees' / ('retain-' + self.current[:12])}",
            self.log.read_text().splitlines(),
        )
        retained = self._retained("peregrine-tests", self.current)
        self.assertEqual(retained.read_text(), f"{self.current}\n")

    def test_legacy_revisions_retain_tests_from_the_binary_target(self) -> None:
        result = subprocess.run(
            [str(self.repo / "scripts/retain-bin.sh"), self.legacy, "--tests"],
            cwd=self.repo,
            env=self._environment("legacy-tests"),
            text=True,
            capture_output=True,
            timeout=30,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("legacy-tests\ttest-target\tpere", self.log.read_text().splitlines())
        retained = self._retained("peregrine-tests", self.legacy)
        self.assertEqual(retained.read_text(), f"{self.legacy}\n")

    def test_every_workspace_member_is_cleaned_and_library_tests_are_retained(self) -> None:
        self._write(
            self.repo / ".retained-packages",
            "peregrine lib\npere-render lib\npere-bin bin\npere-core lib\n",
        )
        self._run_git("add", ".retained-packages")
        self._run_git("commit", "-m", "add binary package")
        revision = self._run_git("rev-parse", "HEAD")
        result = subprocess.run(
            [str(self.repo / "scripts/retain-bin.sh"), revision, "--tests"],
            cwd=self.repo, env=self._environment("split"), text=True,
            capture_output=True, timeout=30,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        calls = self.log.read_text().splitlines()
        self.assertIn(
            "split\tclean\t--profile release -p pere-bin -p pere-core -p pere-render -p peregrine",
            calls,
        )
        self.assertIn("split\ttest-target\tperegrine", calls)
        self.assertTrue(self._retained("peregrine", revision).is_file())

    def test_guard_derives_explicit_manifest_root(self) -> None:
        env = self._environment("manifest")
        env["PERE_CARGO_FIXTURE_ROOT"] = "forged"
        result = subprocess.run(
            [str(self.repo / "scripts/guarded-cargo"), "metadata",
             f"--manifest-path={self.repo / 'Cargo.toml'}"],
            cwd=self.root, env=env, text=True, capture_output=True,
        )
        # The cargo stub reads its package list from cwd; the fingerprint is
        # recorded before that unrelated stub error.
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f"manifest\tfixture-root\t{self.repo}", self.log.read_text().splitlines())

    def test_release_profile_change_never_reuses_a_retained_name(self) -> None:
        first = self._retain(self.current, "first")
        stdout, stderr = first.communicate(timeout=30)
        self.assertEqual(first.returncode, 0, stdout + stderr)
        old = self._retained("peregrine", self.current).name
        manifest = self.repo / "Cargo.toml"
        original = manifest.read_text()
        manifest.write_text(original + "\n[profile.release]\ncodegen-units = 16\n")
        # A tree build reads the working manifest, so the key differs.
        result = subprocess.run(
            [str(self.repo / "scripts/retain-bin.sh"), "--tree"],
            cwd=self.repo,
            env=self._environment("profile"),
            text=True,
            capture_output=True,
            timeout=30,
        )
        manifest.write_text(original)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        names = {path.name for path in (self.cache / "bin").glob("peregrine-*-native")}
        self.assertEqual(len(names), 2, names)
        self.assertIn(old, names)

    def test_adding_missing_tests_reuses_the_frozen_application(self) -> None:
        first = self._retain(self.current, "first")
        stdout, stderr = first.communicate(timeout=30)
        self.assertEqual(first.returncode, 0, stdout + stderr)
        binary = self._retained("peregrine", self.current)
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
            "upgrade\tclean\t--profile release -p pere-render -p peregrine", calls
        )
        self.assertEqual(hashlib.sha256(binary.read_bytes()).hexdigest(), digest)
        self.assertEqual(len((self.cache / "bin/MANIFEST.tsv").read_text().splitlines()), 3)

    def test_fast_arms_reuse_private_worktrees_without_cleaning(self) -> None:
        builds = {}
        for arm, revision in [
            ("control", self.legacy),
            ("candidate", self.legacy),
            ("control", self.current),
        ]:
            result = self.run_fast(revision, arm, self.repo, arm)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            paths = list((self.cache / "worktrees").glob(f"fast-*-{arm}"))
            self.assertEqual(len(paths), 1)
            if arm in builds:
                self.assertEqual(paths[0], builds[arm])
            builds[arm] = paths[0]
            self.assertEqual(self._run_git("-C", str(paths[0]), "rev-parse", "HEAD"), revision)
            artifacts = [
                path for path in (self.cache / "bin").glob("peregrine-tree*-bench-fast-*-native")
                if path.read_text() == revision + "\n"
            ]
            self.assertEqual(len(artifacts), 1)
        self.assertNotEqual(builds["control"], builds["candidate"])
        self.assertEqual(len(list((self.cache / "fast-target").glob("*/*"))), 2)
        self.assertFalse(any("\tclean\t" in line for line in self.log.read_text().splitlines()))

    def _retained_path(self, result: subprocess.CompletedProcess[str]) -> Path:
        return next(
            Path(line.split(": ", 1)[1])
            for line in result.stdout.splitlines()
            if line.startswith(("retained: ", "already retained: "))
        )

    def _builds(self) -> int:
        return sum("\tbuild\t" in line for line in self.log.read_text().splitlines())

    def test_fast_arms_with_identical_inputs_reuse_one_build(self) -> None:
        control = self.run_fast(self.current, "control", self.repo, "first")
        self.assertEqual(control.returncode, 0, control.stdout + control.stderr)
        self.assertEqual(self._builds(), 1)
        # A notes-only commit leaves the build inputs unchanged.
        self._write(self.repo / "notes/C1/index.org", "* note\n")
        self._run_git("add", "notes")
        self._run_git("commit", "-m", "notes only")
        notes_only = self._run_git("rev-parse", "HEAD")
        candidate = self.run_fast(notes_only, "candidate", self.repo, "second")
        self.assertEqual(candidate.returncode, 0, candidate.stdout + candidate.stderr)
        self.assertIn("already retained:", candidate.stdout)
        self.assertEqual(self._retained_path(candidate), self._retained_path(control))
        self.assertEqual(self._builds(), 1)
        # Changed inputs build only the changed arm.
        changed = self.run_fast(self.legacy, "candidate", self.repo, "third")
        self.assertEqual(changed.returncode, 0, changed.stdout + changed.stderr)
        self.assertNotEqual(self._retained_path(changed), self._retained_path(control))
        self.assertEqual(self._builds(), 2)
        again = self.run_fast(notes_only, "control", self.repo, "fourth")
        self.assertIn("already retained:", again.stdout)
        self.assertEqual(self._builds(), 2)

    def test_fast_independent_arms_build_separately_and_keep_targets_apart(self) -> None:
        paths = []
        for arm in ["control", "candidate"]:
            result = self.run_fast(self.current, arm, self.repo, arm, "--independent")
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertNotIn("already retained:", result.stdout)
            paths.append(self._retained_path(result))
            self.assertTrue(paths[-1].name.endswith(f"-{arm}-native"))
        self.assertNotEqual(paths[0], paths[1])
        self.assertEqual(self._builds(), 2)
        # A repeated calibration builds again instead of reusing the frozen arm.
        self.run_fast(self.current, "control", self.repo, "again", "--independent")
        self.assertEqual(self._builds(), 3)
        # A plain arm of the same tree is a separate artifact from the A/A ones.
        plain = self.run_fast(self.current, "control", self.repo, "plain")
        self.assertNotIn(self._retained_path(plain), paths)
        self.assertEqual(len(list((self.cache / "fast-target").glob("*/*"))), 2)

    def test_independent_requires_a_fast_arm(self) -> None:
        result = subprocess.run(
            [str(self.repo / "scripts/retain-bin.sh"), self.current, "--independent"],
            cwd=self.repo, env=self._environment("x"), text=True, capture_output=True,
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("requires --fast-arm", result.stderr)

    def test_fast_checkouts_share_the_artifact_but_not_targets(self) -> None:
        other = self.root / "other-repo"
        subprocess.run(
            ["git", "clone", "--quiet", str(self.repo), str(other)],
            check=True,
            capture_output=True,
            text=True,
        )
        artifacts = []
        for repository, test_id in [(self.repo, "root-A"), (other, "root-B")]:
            result = self.run_fast(self.current, "control", repository, test_id)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            artifacts.append(self._retained_path(result))
            root_key = hashlib.sha256(str(repository).encode()).hexdigest()[:12]
            self.assertTrue((self.cache / "worktrees" / f"fast-{root_key}-control").is_dir())
            self.assertTrue((self.cache / "fast-target" / root_key / "control").is_dir())
        self.assertEqual(artifacts[0], artifacts[1])
        self.assertEqual(self._builds(), 1)

    def test_fast_profile_change_does_not_reuse_an_old_snapshot(self) -> None:
        for change in [False, True]:
            if change:
                profile = self.repo / ".cargo/bench-fast.toml"
                profile.write_text(profile.read_text().replace("opt-level = 2", "opt-level = 1"))
            result = self.run_fast(self.current, "control", self.repo, "profile")
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        artifacts = list((self.cache / "bin").glob("peregrine-tree*-bench-fast-*-native"))
        self.assertEqual(len(artifacts), 2)
        self.assertEqual(sum("\tbuild\t" in line for line in self.log.read_text().splitlines()), 2)

    def test_fast_worktree_changes_are_preserved_and_rejected(self) -> None:
        first = self.run_fast(self.legacy, "control", self.repo, "dirty")
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        tree = next((self.cache / "worktrees").glob("fast-*-control"))
        marker = tree / "tree-marker"
        marker.write_text("preserve this edit\n")
        rejected = self.run_fast(self.current, "control", self.repo, "dirty")
        self.assertEqual(rejected.returncode, 1)
        self.assertIn("worktree has changes", rejected.stderr)
        self.assertEqual(marker.read_text(), "preserve this edit\n")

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
        self.assertIn("A\tclean\t--profile release -p peregrine", calls)
        self.assertIn(
            "B\tclean\t--profile release -p pere-render -p peregrine", calls
        )
        self._assert_retained(self.legacy)
        self._assert_retained(self.current)

    def test_guard_rejects_invalid_or_mismatched_inherited_descriptors(self) -> None:
        guard = self.repo / "scripts/guarded-cargo"
        invalid_env = self._environment("invalid")
        invalid_env["PERE_BUILD_LOCK_FD"] = "999"
        invalid = subprocess.run(
            [str(guard), "metadata"],
            cwd=self.repo,
            env=invalid_env,
            text=True,
            capture_output=True,
        )
        self.assertEqual(invalid.returncode, 2)
        self.assertIn("PERE_BUILD_LOCK_FD must name the configured build lock", invalid.stderr)

        other_lock = self.root / "unrelated.lock"
        fd = os.open(other_lock, os.O_CREAT | os.O_RDWR, 0o600)
        try:
            mismatched_env = self._environment("mismatched")
            mismatched_env["PERE_BUILD_LOCK_FD"] = str(fd)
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
            "PERE_BUILD_LOCK_FD must name the configured build lock", mismatched.stderr
        )

    def test_inherited_lock_keeps_guard_memory_refusal_active(self) -> None:
        env = self._environment("low-memory")
        env["PERE_MIN_AVAIL_GB"] = "999999"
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
