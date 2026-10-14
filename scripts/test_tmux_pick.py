#!/usr/bin/env python3
"""Boundaries of the tmux adapter; no user tmux server is used."""
import base64
import importlib.util
import json
from pathlib import Path
import shlex
import subprocess
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("tmux_pick", ROOT / "shell/tmux-pick.py")
wrapper = importlib.util.module_from_spec(spec)
spec.loader.exec_module(wrapper)


def records(*paths):
    return b"\n".join(json.dumps(dict(version=1, kind="file",
        path_bytes_base64=base64.b64encode(path).decode())).encode() for path in paths)


class TmuxPickTests(unittest.TestCase):
    def test_multiple_paths_quote_as_separate_complete_arguments(self):
        payload = wrapper.paste_words(records(b"/cwd/src/a b", b"/cwd/src/c'd", b"/else/$(touch bad)"), "/cwd", False)
        self.assertEqual(shlex.split(payload), ["src/a b", "src/c'd", "/else/$(touch bad)"])
        self.assertNotIn("\n", payload)

    def test_explicit_at_and_location_coordinates(self):
        record = dict(version=1, kind="location", path_bytes_base64=base64.b64encode(b"/cwd/a b.rs").decode(),
                      line=12, column=3, byte=15, column_unit="unicode-scalar")
        payload = wrapper.paste_words(json.dumps(record).encode(), "/cwd", True)
        self.assertEqual(shlex.split(payload), ["@a b.rs:12:3"])

    def test_preflight_rejects_unsafe_or_oversized_output(self):
        for raw in (b"/cwd/a\nb", b"/cwd/\x1bb", b"/cwd/\xff", b"/cwd/" + b"x" * 32768):
            with self.subTest(raw=raw[:20]), self.assertRaises((ValueError, UnicodeError)):
                wrapper.paste_words(records(b"/cwd/good", raw), "/cwd", False)

    def test_unicode_prompt_columns_and_word_boundary(self):
        self.assertEqual(wrapper.text_before("界 ❯ src/cli", 12), "界 ❯ src/cli")
        self.assertEqual(wrapper.path_token(wrapper.text_before("界 ❯ src/cli", 12)), "src/cli")
        self.assertEqual(wrapper.text_before("prompt", 9), "")
        self.assertEqual(wrapper.path_token("cmd --flag"), "")
        self.assertEqual(wrapper.text_before("👩‍💻 ❯ src/cli", 12), "👩‍💻 ❯ src/cli")
        self.assertEqual(wrapper.expanded_seed("file:///tmp/a.rs:12"), "/tmp/a.rs:12")
        self.assertEqual(wrapper.path_token("cmd $ROOT/src/cli"), "$ROOT/src/cli")

    def test_seed_has_no_shell_evaluation(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            (root / "src").mkdir()
            for prefix in (str(root), "file://" + str(root), "$ROOT"):
                with patch.dict("os.environ", ROOT=str(root)):
                    self.assertEqual(wrapper.picker_seed(str(root), prefix + "/src/cli"), (str(root / "src"), "cli"))
            with patch.dict("os.environ", HOME=str(root), ROOT=str(root)):
                for seed in ("~/src/a.rs:12", "$ROOT/src/a.rs:12", "file://" + str(root) + "/src/a.rs:12"):
                    self.assertEqual(wrapper.expanded_seed(seed), str(root / "src/a.rs:12"))
            self.assertEqual(wrapper.picker_seed(str(root), "$(touch bad)"), (str(root), "$(touch bad)"))
            self.assertFalse((root / "bad").exists())

    def run_inside(self, *, status=0, output=None, changed=False, copy=False, token="sr"):
        state = dict(mode="copy-mode" if copy else "", x=6, y=3, line="cmd sr", tty="/dev/pts/9")
        context = dict(pane="%7", state=state, cwd="/cwd", token=token, at=False)
        if output is None:
            output = records(b"/cwd/src/a", b"/cwd/src/b")
        calls = []
        def run(args, **kwargs):
            calls.append(args)
            if "stdout" in kwargs:
                kwargs["stdout"].write(output)
                return subprocess.CompletedProcess(args, status)
            return subprocess.CompletedProcess(args, 0)
        with tempfile.TemporaryDirectory() as scratch:
            path = Path(scratch) / "context.json"
            path.write_text(json.dumps(context))
            after = {**state, "x": 7} if changed else state
            with patch.object(wrapper, "pane_state", side_effect=[state, after]), patch.object(wrapper, "picker_seed", return_value=("/cwd", "sr")), patch.object(wrapper.subprocess, "run", side_effect=run):
                try:
                    result = wrapper.inside(path)
                except ValueError:
                    result = 2
        return result, calls

    def test_empty_token_omits_resume(self):
        status, calls = self.run_inside(token="")
        self.assertEqual(status, 0)
        self.assertNotIn("--resume", calls[0])
        self.assertNotIn("BSpace", calls[-1])

    def test_complete_token_replacement_and_one_paste_without_enter(self):
        status, calls = self.run_inside()
        self.assertEqual(status, 0)
        delivery = calls[-1]
        self.assertEqual(delivery.count("BSpace"), 2)
        self.assertIn("src/a src/b ", delivery)
        self.assertNotIn("Enter", delivery)
        self.assertEqual(len(calls), 2)

    def test_cancel_error_changed_target_and_bad_batch_do_not_mutate(self):
        for options in (dict(status=1), dict(status=2), dict(changed=True), dict(output=b"bad")):
            status, calls = self.run_inside(**options)
            self.assertEqual(status, 0 if options.get("status") == 1 else 2)
            self.assertEqual(len(calls), 1)

    def test_missing_target_never_starts_picker(self):
        with tempfile.TemporaryDirectory() as scratch:
            path = Path(scratch) / "context.json"
            path.write_text(json.dumps(dict(pane="%99")))
            with patch.object(wrapper, "pane_state", side_effect=ValueError("missing pane")), patch.object(wrapper.subprocess, "run") as run:
                with self.assertRaises(ValueError):
                    wrapper.inside(path)
                run.assert_not_called()

    def test_ai_detection_uses_only_the_target_tty(self):
        with patch.object(wrapper.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "codex --model example")) as run:
            self.assertTrue(wrapper.ai_prompt("/dev/pts/9"))
            self.assertEqual(run.call_args.args[0], ["ps", "-t", "/dev/pts/9", "-o", "comm=,args="])

    def test_copy_mode_only_exits_after_acceptance(self):
        status, calls = self.run_inside(copy=True)
        self.assertEqual(status, 0)
        self.assertEqual(calls[1], ["tmux", "send-keys", "-t", "%7", "-X", "cancel"])
        self.assertNotIn("BSpace", calls[2])
        _, calls = self.run_inside(copy=True, status=1)
        self.assertEqual(len(calls), 1)


if __name__ == "__main__":
    unittest.main()
