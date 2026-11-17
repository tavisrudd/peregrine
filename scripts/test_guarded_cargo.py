"""Tests for the shared-target defaults and the clean refusal in guarded-cargo."""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

GUARD = Path(__file__).with_name("guarded-cargo")


class GuardedCargoTargetTests(unittest.TestCase):
    def run_guard(self, *args: str, target: str | None = None, cargo: str | None = None):
        tmp = Path(self.tmp.name)
        env = os.environ.copy()
        env.pop("CARGO_TARGET_DIR", None)
        # A stub cargo reports the target directory it was given.
        stub = tmp / "bin"
        stub.mkdir(exist_ok=True)
        (stub / "cargo").write_text(
            cargo or '#!/bin/sh\necho "target=$CARGO_TARGET_DIR args=$*"\n')
        (stub / "cargo").chmod(0o755)
        env.update(HOME=str(tmp), PERE_BUILD_LOCK=str(tmp / "lock"), PERE_MIN_AVAIL_GB="0",
                   PATH=f"{stub}:{env['PATH']}")
        if target is not None:
            env["CARGO_TARGET_DIR"] = target
        return subprocess.run([str(GUARD), *args], cwd=self.cwd or tmp, env=env, text=True, capture_output=True)

    def setUp(self) -> None:
        self.cwd = None
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)

    def test_clean_refused_in_default_shared_target(self) -> None:
        for args in (("clean",), ("clean", "-p", "t"), ("+stable", "clean"),
                     ("clean", "--target-dir", str(Path(self.tmp.name) / ".cache/peregrine/target/shared"))):
            result = self.run_guard(*args)
            self.assertEqual(result.returncode, 2, args)
            self.assertIn("refusing 'cargo clean' in the shared target", result.stderr)

    def test_clean_allowed_in_private_target(self) -> None:
        private = str(Path(self.tmp.name) / "private")
        result = self.run_guard("clean", target=private)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_filter_named_clean_is_not_a_clean(self) -> None:
        result = self.run_guard("test", "--", "clean")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_default_target_is_shared_and_explicit_wins(self) -> None:
        shared = Path(self.tmp.name) / ".cache/peregrine/target/shared"
        result = self.run_guard("check")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"target={shared} ", result.stdout)
        result = self.run_guard("check", target="/somewhere/private")
        self.assertIn("target=/somewhere/private ", result.stdout)

    def checkout(self) -> Path:
        checkout = Path(self.tmp.name) / "checkout"
        checkout.mkdir()
        (checkout / "Cargo.toml").write_text("")
        self.cwd = checkout
        return checkout

    def builder(self, names: str, status: int = 0) -> str:
        return (
            "#!/bin/sh\n"
            f'mkdir -p "$CARGO_TARGET_DIR/debug"; for n in {names}; do '
            'echo "built $n" > "$CARGO_TARGET_DIR/debug/$n"; done\n'
            f"exit {status}\n"
        )

    def test_default_target_publishes_binaries_by_hard_link(self) -> None:
        checkout = self.checkout()
        shared = Path(self.tmp.name) / ".cache/peregrine/target/shared/debug"
        result = self.run_guard("build", cargo=self.builder("pere peregrine"))
        self.assertEqual(result.returncode, 0, result.stderr)
        for name in ("pere", "peregrine"):
            link = checkout / "target/debug" / name
            self.assertEqual(link.read_text(), f"built {name}\n")
            self.assertTrue(link.samefile(shared / name))
        # A later uplift replaces the shared file; the checkout keeps its inode.
        (shared / "pere").unlink()
        (shared / "pere").write_text("other agent\n")
        self.assertEqual((checkout / "target/debug/pere").read_text(), "built pere\n")

    def test_stale_failed_and_explicit_runs_do_not_publish(self) -> None:
        checkout = self.checkout()
        shared = Path(self.tmp.name) / ".cache/peregrine/target/shared/debug"
        shared.mkdir(parents=True)
        (shared / "pere").write_text("old\n")
        os.utime(shared / "pere", (1, 1))
        result = self.run_guard("clippy")  # stub builds nothing
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((checkout / "target").exists())
        result = self.run_guard("build", cargo=self.builder("pere", status=3))
        self.assertEqual(result.returncode, 3)
        self.assertFalse((checkout / "target").exists())
        result = self.run_guard("build", target=str(Path(self.tmp.name) / "own"),
                                cargo=self.builder("pere"))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((checkout / "target").exists())


if __name__ == "__main__":
    unittest.main()
