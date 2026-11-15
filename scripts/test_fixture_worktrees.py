#!/usr/bin/env python3
"""Check fixture provenance in two disposable worktrees sharing a Cargo target.

Create two clean, detached worktrees first. Pass their absolute paths and a
cache target; this script changes those worktrees and does not remove them.
"""
from __future__ import annotations

import argparse
import fcntl
import json
import os
from pathlib import Path
import shutil
import subprocess

ROOT = Path(__file__).resolve().parent.parent
GUARD = ROOT / "scripts/guarded-cargo"


def run() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("a", type=Path)
    parser.add_argument("b", type=Path)
    parser.add_argument("target", type=Path)
    parser.add_argument("--build-script", type=Path, default=ROOT / "build.rs",
                        help="build script to exercise (defaults to the current one)")
    args = parser.parse_args()
    trees = {"a": args.a.resolve(), "b": args.b.resolve()}
    target = args.target.resolve()
    if trees["a"] == trees["b"] or ROOT in trees.values():
        parser.error("provide two distinct disposable worktrees")
    for tree in trees.values():
        status = subprocess.check_output(["git", "-C", str(tree), "status", "--porcelain"], text=True)
        if status:
            parser.error(f"worktree must be clean: {tree}")
    for arm, tree in trees.items():
        shutil.copyfile(args.build_script, tree / "build.rs")
        shutil.copyfile(ROOT / "src/test_fixtures.rs", tree / "src/test_fixtures.rs")
        (tree / f"src/render/c323_{arm}.rs").write_text(f"// source marker {arm}\n")
        (tree / f"c323_{arm}.org").write_text(f"#+title: Fixture {arm}\n\n* Org marker {arm}\n")

    lock_path = Path(os.environ.get("PERE_BUILD_LOCK", str(Path.home() / ".cache/peregrine/build.lock")))
    lock_path.parent.mkdir(parents=True, exist_ok=True)
    with lock_path.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        env = os.environ.copy()
        env.update(CARGO_TARGET_DIR=str(target), PERE_BUILD_LOCK=str(lock_path),
                   PERE_BUILD_LOCK_FD=str(lock.fileno()), PERE_EMBED_TEST_CORPUS="1")

        def build(arm: str, embedded: bool = True, repeat: bool = False) -> None:
            tree = trees[arm]
            env["PERE_EMBED_TEST_CORPUS"] = "1" if embedded else "0"
            # B exercises --manifest-path from the other checkout.
            cwd = trees["a"] if arm == "b" else tree
            command = [str(GUARD), "test", "--manifest-path", str(tree / "Cargo.toml"),
                       "-p", "peregrine", "--lib", "--no-run", "--message-format=json"]
            result = subprocess.run(command, cwd=cwd, env=env, pass_fds=(lock.fileno(),),
                                    check=True, text=True, stdout=subprocess.PIPE)
            messages = [json.loads(line) for line in result.stdout.splitlines()]
            artifact = next(m for m in messages if m.get("reason") == "compiler-artifact"
                            and m.get("target", {}).get("name") == "peregrine"
                            and m.get("profile", {}).get("test") and m.get("executable"))
            if repeat:
                assert artifact["fresh"], "same-root build did not reuse the test executable"
            executable = artifact["executable"]
            test_env = env | {"PERE_FIXTURE_EXPECTED": arm}
            peer = "b" if arm == "a" else "a"

            def check_test(name: str, *extra: str, skipped: bool = False) -> None:
                # A live corpus must use the executable's manifest root even
                # when the process starts in the other checkout.
                checked = subprocess.run([executable, "--exact", name, *extra], cwd=trees[peer],
                                         env=test_env, text=True,
                                         stdout=subprocess.PIPE)
                assert checked.returncode == 0, checked.stdout
                expected = ("ignored, source scans require the build checkout"
                            if skipped else "1 passed; 0 failed")
                assert expected in checked.stdout, f"unexpected test result: {name}: {checked.stdout}"

            check_test("test_fixtures::worktree_fixture_provenance", "--ignored")
            out = Path(next(m["out_dir"] for m in messages if m.get("reason") == "build-script-executed"
                            and "#peregrine@" in m.get("package_id", "")))
            corpus = (out / "org_corpus.rs").read_text()
            if embedded:
                assert f'c323_{arm}.org' in corpus and f'c323_{peer}.org' not in corpus
                assert f"Org marker {arm}" in "".join(p.read_text() for p in (out / "org-corpus").glob("*.org"))
            else:
                assert corpus == "None"
            for name in [
                "context_routes::every_source_file_matches_a_context_doc_route",
                "context_routes::every_source_route_matches_a_source_file",
                "context_routes::every_context_doc_is_checked",
                "render::fused::tests::repository_org_files_render_as_the_reference_does_at_54_columns",
            ]:
                check_test(name, skipped=embedded and name.startswith("context_routes::every_source_"))
            print(f"{arm}: {'embedded' if embedded else 'live'} fixtures and guards passed", flush=True)

        for arm in ("a", "b", "a"):
            build(arm)
        build("a", repeat=True)
        build("b", embedded=False)


if __name__ == "__main__":
    run()
