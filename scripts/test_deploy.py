"""`make deploy` tests with a logging nix stub; nothing is built or installed."""

from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

REPO = Path(__file__).resolve().parent.parent
URL = "git+file:///srv/peregrine?ref=main"
# GC roots on the compiled dependencies and binary, made after each upgrade.
DEPS_LINK = Path.home() / ".cache/peregrine/deploy-deps"
BIN_LINK = Path.home() / ".cache/peregrine/deploy-bin"


class DeployTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="deploy-test-")
        self.root = Path(self.temp.name)
        self.tools = self.root / "tools"
        self.tools.mkdir()
        self.log = self.root / "nix.log"
        self.lock = self.root / "lock" / "build.lock"

    def tearDown(self) -> None:
        self.temp.cleanup()

    def _nix_stub(self, original_url: str) -> None:
        listing = json.dumps({"elements": {"peregrine": {"originalUrl": original_url}}})
        stub = self.tools / "nix"
        stub.write_text(
            "#!/usr/bin/env bash\n"
            f'echo "$*" >> {self.log}\n'
            f'if [ "$1 $2 $3" = "profile list --json" ]; then echo \'{listing}\'; fi\n'
        )
        stub.chmod(0o755)

    def _deploy(self, *extra: str) -> subprocess.CompletedProcess[str]:
        env = dict(os.environ, PATH=f"{self.tools}:{os.environ['PATH']}")
        env.pop("PERE_BUILD_LOCK", None)
        return subprocess.run(
            ["make", "-C", str(REPO), "deploy", f"BUILD_LOCK={self.lock}",
             f"DEPLOY_URL={URL}", *extra],
            env=env, capture_output=True, text=True, timeout=60,
        )

    def _log(self) -> list[str]:
        return self.log.read_text().splitlines() if self.log.exists() else []

    def test_upgrade_command_line_and_lock_dir(self) -> None:
        self._nix_stub(URL)
        result = self._deploy()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            self._log(),
            ["profile list --json",
             "profile upgrade --cores 6 --max-jobs 1 peregrine",
             f"build --cores 6 --max-jobs 1 --out-link {DEPS_LINK} {URL}#peregrine-deps",
             f"build --cores 6 --max-jobs 1 --out-link {BIN_LINK} {URL}#peregrine-bin"],
        )
        self.assertTrue(self.lock.parent.is_dir())

    def test_variables_override_caps(self) -> None:
        self._nix_stub(URL)
        result = self._deploy("DEPLOY_CORES=2", "DEPLOY_MAX_JOBS=3")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            self._log()[-3:],
            ["profile upgrade --cores 2 --max-jobs 3 peregrine",
             f"build --cores 2 --max-jobs 3 --out-link {DEPS_LINK} {URL}#peregrine-deps",
             f"build --cores 2 --max-jobs 3 --out-link {BIN_LINK} {URL}#peregrine-bin"],
        )

    def test_refuses_unqualified_url(self) -> None:
        self._nix_stub("git+file:///srv/peregrine")
        result = self._deploy()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(URL, result.stderr)
        self.assertEqual(self._log(), ["profile list --json"])

    def test_default_url_is_this_repository_main(self) -> None:
        common = subprocess.run(
            ["git", "-C", str(REPO), "rev-parse", "--path-format=absolute",
             "--git-common-dir"],
            capture_output=True, text=True, check=True,
        ).stdout.strip()
        expected = f"git+file://{Path(common).parent}?ref=main"
        self._nix_stub("git+file:///elsewhere?ref=main")
        env = dict(os.environ, PATH=f"{self.tools}:{os.environ['PATH']}",
                   PERE_BUILD_LOCK=str(self.lock))
        result = subprocess.run(
            ["make", "-C", str(REPO), "deploy"],
            env=env, capture_output=True, text=True, timeout=60,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(expected, result.stderr)
        self.assertEqual(self._log(), ["profile list --json"])

    def test_holds_the_shared_lock(self) -> None:
        self._nix_stub(URL)
        self.lock.parent.mkdir(parents=True)
        holder = subprocess.Popen(["flock", str(self.lock), "sleep", "30"])
        try:
            while not self.lock.exists():
                pass
            stub = self.tools / "flock"
            real = subprocess.run(["which", "flock"], capture_output=True,
                                  text=True, check=True).stdout.strip()
            stub.write_text(f'#!/usr/bin/env bash\necho "flock $*" >> {self.log}\n'
                            f'exec {real} -n "${{@:3}}"\n')
            stub.chmod(0o755)
            result = self._deploy()
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(
                [l for l in self._log() if l.startswith("profile")], []
            )
            self.assertIn(f"flock -w 3600 {self.lock}", " ".join(self._log()))
        finally:
            holder.kill()
            holder.wait()


if __name__ == "__main__":
    unittest.main()
