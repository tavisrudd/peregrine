"""Typed result conversion and direct Bash completion contracts."""
import base64
import importlib.util
import json
import os
import pty
from pathlib import Path
import re
import subprocess
import sys
import select
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("pick_files", ROOT / "shell/pick-files.py")
helper = importlib.util.module_from_spec(spec)
sys.dont_write_bytecode = True
spec.loader.exec_module(helper)


def record(path, kind="file"):
    value = {"version": 1, "kind": kind,
             "path_bytes_base64": base64.b64encode(path).decode("ascii")}
    if kind == "location":
        value.update(line=3, column=7, byte=17, column_unit="unicode-scalar")
    return value


def records(values):
    return b"".join(json.dumps(value).encode() + b"\n" for value in values)


def resume_path(directory, query):
    return (directory.rstrip("/") or "/") + ("" if directory == "/" else "/") + query


class ResultConversion(unittest.TestCase):
    def test_containing_files_keep_exact_bytes_and_numeric_filename_suffixes(self):
        paths = [b"/tmp/a:3:7", b"/tmp/quote' space\nline", b"/tmp/raw-\xff"]
        data = records([record(paths[0]), record(paths[1], "location"),
                        record(paths[2]), record(paths[0], "location")])
        self.assertEqual(helper.convert(data), b"\0".join(paths + paths[:1]) + b"\0")

    def test_directory_results_are_preserved_as_paths(self):
        paths = [b"/tmp/folder one", b"/tmp/inside"]
        self.assertEqual(helper.convert(records([record(paths[0], "directory"),
                                                 record(paths[1], "file")])),
                         b"\0".join(paths) + b"\0")

    def test_only_typed_locations_gain_coordinates_in_preservation_mode(self):
        paths = [b"/tmp/a:3:7", b"/tmp/raw-\xff", b"/tmp/folder"]
        values = [record(paths[0]), record(paths[1], "location"),
                  record(paths[2], "directory")]
        self.assertEqual(helper.convert(records(values), preserve_locations=True),
                         b"\0".join([paths[0], paths[1] + b":3:7", paths[2]]) + b"\0")

    def test_cli_preservation_mode_still_preflights_before_output(self):
        result = subprocess.run(["python3", str(ROOT / "shell/pick-files.py"),
                                 "--preserve-locations"],
                                input=records([record(b"/tmp/good", "location"), {}]),
                                capture_output=True)
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, b"")

    def test_malformed_batches_are_rejected_before_output(self):
        good = record(b"/tmp/file")
        invalid = [{**good, "version": True}, {**good, "kind": "other"},
                   {**good, "path_bytes_base64": "?"}, record(b"relative"),
                   record(b"/tmp/null\0path"), {**good, "path": "/wrong"},
                   {**record(b"/tmp/file", "location"), "column": False},
                   {**record(b"/tmp/file", "location"), "column_unit": "byte"}]
        for value in invalid:
            with self.subTest(value=value), self.assertRaises((ValueError, UnicodeError)):
                helper.convert(records([good, value]))
        for data in [b"", b"{}\n", b'{"version":1,"version":1}\n',
                     records([good]) * (helper.MAX_RECORDS + 1),
                     b"x" * (helper.MAX_BYTES + 1)]:
            with self.assertRaises(ValueError):
                helper.convert(data)

    def test_process_failure_emits_no_partial_arguments(self):
        result = subprocess.run(["python3", str(ROOT / "shell/pick-files.py")],
                                input=records([record(b"/tmp/good"), {}]), capture_output=True)
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, b"")

    def test_default_cli_mode_keeps_locations_as_containing_paths(self):
        result = subprocess.run(["python3", str(ROOT / "shell/pick-files.py")],
                                input=records([record(b"/tmp/file", "location")]),
                                capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, b"/tmp/file\0")


class BashCompletion(unittest.TestCase):
    def setUp(self):
        # Tests expect paths under HOME to abbreviate to "~", so the fixture
        # directory must not sit behind the ~/.cache/peregrine symlink.
        scratch = Path(os.path.realpath(Path.home() / ".cache"))
        self.temp = tempfile.TemporaryDirectory(prefix="pere-shell-test-", dir=scratch)
        self.addCleanup(self.temp.cleanup)
        # The cache directory is a symlink; the scripts resolve it with pwd -P.
        self.base = Path(os.path.realpath(self.temp.name))
        self.stub = self.base / "pere"
        self.stub.write_text("#!/usr/bin/env python3\n"
                             "import json,os,sys\n"
                             "open(os.environ['PERE_TEST_ARGS'],'w').write(json.dumps(sys.argv[1:]))\n"
                             "fd=os.environ.get('PERE_TEST_MARK_FD')\n"
                             "fd and os.write(int(fd),b'<PICKER>')\n"
                             "sys.stdout.buffer.write(open(os.environ['PERE_TEST_RESULTS'],'rb').read())\n"
                             "sys.exit(int(os.environ.get('PERE_TEST_STATUS','0')))\n")
        self.stub.chmod(0o700)
        self.result_file = self.base / "records"
        self.args_file = self.base / "args"

    def run_completion(self, line, point=None, paths=None, status=0, extra="", cwd=ROOT):
        self.result_file.write_bytes(records(paths or [record(b"/tmp/chosen file")]))
        env = dict(os.environ, PERE_PICK_COMMAND=str(self.stub), PERE_TEST_RESULTS=str(self.result_file),
                   PERE_TEST_ARGS=str(self.args_file), PERE_TEST_STATUS=str(status),
                   PERE_TEST_LINE=line, PERE_TEST_POINT=str(len(line.encode()) if point is None else point),
                   PERE_TEST_ROOT=str(self.base), HOME="/pere-test-home")
        script = '''source "$1"
fzf_bash_completion() { fallback=1; }
fallback=0
READLINE_LINE=$PERE_TEST_LINE
READLINE_POINT=$PERE_TEST_POINT
''' + extra + '''
_pere_smart_completion
printf '%s\\0' "$READLINE_LINE" "$READLINE_POINT" "$fallback"
'''
        result = subprocess.run(["bash", "--noprofile", "--norc", "-c", script, "test",
                                 str(ROOT / "shell/bash-completion.bash")], env=env, cwd=cwd, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout[:-1].split(b"\0")

    def run_jump(self, results, *, status=0):
        self.result_file.write_bytes(records(results))
        env = dict(os.environ, PERE_PICK_COMMAND=str(self.stub),
                   PERE_TEST_RESULTS=str(self.result_file), PERE_TEST_ARGS=str(self.args_file),
                   PERE_TEST_STATUS=str(status))
        script = '''source "$1"
READLINE_LINE='printf untouched suffix'
READLINE_POINT=7
zi space target
status=$?
printf '%s\\0' "$status" "$PWD" "$READLINE_LINE" "$READLINE_POINT"
'''
        result = subprocess.run(["bash", "--noprofile", "--norc", "-c", script, "test",
                                 str(ROOT / "shell/bash-zoxide.bash")],
                                env=env, cwd=self.base, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout[:-1].split(b"\0")

    def test_directory_jump_uses_exact_target_without_shell_evaluation(self):
        target = self.base / "space ';touch sentinel;$(false)"
        target.mkdir()
        state = self.run_jump([record(os.fsencode(target), "directory")])
        self.assertEqual(state[:2], [b"0", os.fsencode(target)])
        self.assertEqual(state[2:], [b"printf untouched suffix", b"7"])
        self.assertFalse((self.base / "sentinel").exists())
        self.assertEqual(json.loads(self.args_file.read_text()),
                         ["zoxide", "--format", "jsonl", "--", "space target"])

    def test_directory_jump_passes_dash_words_as_one_query(self):
        target = self.base / "target"
        target.mkdir()
        self.result_file.write_bytes(records([record(os.fsencode(target), "directory")]))
        env = dict(os.environ, PERE_PICK_COMMAND=str(self.stub),
                   PERE_TEST_RESULTS=str(self.result_file), PERE_TEST_ARGS=str(self.args_file))
        result = subprocess.run(["bash", "--noprofile", "--norc", "-c",
                                 'source "$1"\nzi -x \'~/y\'\nprintf %s "$PWD"', "test",
                                 str(ROOT / "shell/bash-zoxide.bash")],
                                env=env, cwd=self.base, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, os.fsencode(target))
        self.assertEqual(json.loads(self.args_file.read_text()),
                         ["zoxide", "--format", "jsonl", "--", "-x ~/y"])

    def interactive_jump(self, results, status=0):
        """Press M-z in an interactive Bash on a pty after typing a pending line.

        Returns the screen text after M-z, the text after Enter, and the shell
        history, all ANSI-stripped."""
        self.result_file.write_bytes(records(results))
        env = dict(os.environ, TERM="xterm", PS1=r"[\w]$ ", PROMPT_COMMAND="echo PCMARK",
                   HISTFILE="/dev/null", HOME="/pere-test-home", PERE_PICK_COMMAND=str(self.stub),
                   PERE_TEST_RESULTS=str(self.result_file), PERE_TEST_ARGS=str(self.args_file),
                   PERE_TEST_STATUS=str(status))
        pid, fd = pty.fork()
        if pid == 0:
            os.chdir(self.base)
            os.execvpe("bash", ["bash", "--norc", "--noprofile", "-i"], env)
        self.addCleanup(os.close, fd)
        self.addCleanup(os.waitpid, pid, 0)
        self.addCleanup(os.kill, pid, 9)

        def read(seconds):
            out = b""
            end = time.time() + seconds
            while time.time() < end:
                if select.select([fd], [], [], 0.1)[0]:
                    try:
                        out += os.read(fd, 4096)
                    except OSError:
                        break
            return re.sub(rb"\x1b\[[0-9;?]*[A-Za-z]", b"", out).decode(errors="replace")

        read(1)
        os.write(fd, b"source " + os.fsencode(ROOT / "shell/bash-zoxide.bash") + b"\n")
        read(1)
        os.write(fd, b"echo pending")
        read(0.3)
        os.write(fd, b"\x1bz")
        after_key = read(1.5)
        os.write(fd, b" X\n")
        after_enter = read(1)
        os.write(fd, b"history\n")
        return after_key, after_enter, read(1)

    def test_readline_jump_redraws_the_prompt_and_restores_the_pending_line(self):
        target = self.base / "target dir"
        target.mkdir()
        after_key, after_enter, history = self.interactive_jump(
            [record(os.fsencode(target), "directory")])
        # The fresh prompt shows the new directory (PS1 and PROMPT_COMMAND ran)
        # and the pending line is back there with the cursor at its end.
        self.assertIn(f"[{target}]$ echo pending", after_key.rpartition("PCMARK")[2])
        self.assertIn("pending X", after_enter)
        # The generated command is not left in history.
        self.assertNotIn("_pere_cd", history.split("history\r\n", 1)[-1])
        self.assertIn("echo pending X", history)

    def test_readline_jump_cancel_runs_nothing_and_keeps_the_line(self):
        after_key, after_enter, history = self.interactive_jump([], status=1)
        self.assertNotIn("PCMARK", after_key)
        self.assertNotIn("_pere_cd", after_key)
        self.assertTrue(after_key.rstrip().endswith("echo pending"), after_key)
        self.assertIn("pending X", after_enter)
        self.assertIn(f"[{self.base}]$ ", after_enter)

    def test_directory_jump_rejects_wrong_types_batches_and_missing_targets(self):
        target = self.base / "target"
        target.mkdir()
        invalid = [[record(os.fsencode(target), "file")],
                   [record(os.fsencode(target), "directory")] * 2,
                   [record(os.fsencode(self.base / "missing"), "directory")], []]
        for results in invalid:
            with self.subTest(results=results):
                state = self.run_jump(results)
                self.assertNotEqual(state[0], b"0")
                self.assertEqual(state[1:], [os.fsencode(self.base),
                                            b"printf untouched suffix", b"7"])

    def test_pere_pick_files_keeps_path_only_location_results(self):
        selected = [b"/tmp/a:3:7", b"/tmp/raw-\xff"]
        self.result_file.write_bytes(records([record(selected[0], "location"),
                                              record(selected[1], "location")]))
        env = dict(os.environ, PERE_PICK_COMMAND=str(self.stub), PERE_TEST_RESULTS=str(self.result_file),
                   PERE_TEST_ARGS=str(self.args_file), PERE_TEST_STATUS="0")
        script = '''source "$1"
pere_pick_files /tmp --query test
printf '%s\\0' "${PERE_PICK_FILES[@]}"
'''
        result = subprocess.run(["bash", "--noprofile", "--norc", "-c", script, "test",
                                 str(ROOT / "shell/bash-completion.bash")],
                                env=env, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, b"\0".join(selected) + b"\0")
        self.assertEqual(json.loads(self.args_file.read_text()),
                         ["pick", "--format", "jsonl", "--types", "file,directory,location",
                          "/tmp", "--query", "test"])

    def test_partial_word_replacement_quoted_files_and_suffix_preservation(self):
        paths = [b"/tmp/a:3:7", b"/tmp/x';touch sentinel", b"/tmp/raw-\xff", b"/tmp/line\nbreak"]
        state = self.run_completion("printf old suffix", point=len("printf old"),
                                    paths=[record(path, "location") for path in paths])
        self.assertEqual(state[2], b"0")
        selected = [path + b":3:7" for path in paths]
        self.assertTrue(state[0].startswith(b"printf /tmp/a:3:7:3:7 "))
        self.assertTrue(state[0].endswith(b" suffix"))
        # Execute only the resulting printf test line to prove shell quoting.
        args = state[0][len(b"printf "):-len(b" suffix")]
        check = subprocess.run([b"bash", b"-c", b"printf '%s\\0' " + args], capture_output=True)
        self.assertEqual(check.stdout, b"\0".join(selected) + b"\0")
        self.assertEqual(json.loads(self.args_file.read_text()), ["pick", "--format", "jsonl", "--types", "file,directory,location", "--height=auto", str(ROOT), "--query", "old", "--resume", str(ROOT / "old")])

    def test_resume_tokens_keep_suffixes_in_the_expanded_seed(self):
        target = self.base / "target.txt"
        target.write_text("first\nsecond\n")
        for suffix in (":2", ":2:3"):
            state = self.run_completion("echo " + str(target) + suffix,
                                        paths=[record(os.fsencode(target), "location")])
            arguments = json.loads(self.args_file.read_text())
            self.assertEqual(arguments[-4:], ["--query", "target.txt" + suffix,
                                              "--resume", str(target) + suffix])
            self.assertTrue(state[0].endswith(b"target.txt:3:7"), state[0])

    def test_cancel_and_malformed_result_leave_readline_unchanged(self):
        for status, paths in [(1, [record(b"/tmp/ignored")]), (2, [record(b"/tmp/ignored")]),
                              (0, [{}])]:
            state = self.run_completion("echo old", status=status, paths=paths)
            self.assertEqual(state[:3], [b"echo old", b"8", b"0"])

    def test_tty_handoff_keeps_the_command_line_while_the_picker_runs(self):
        self.result_file.write_bytes(records([record(b"/tmp/chosen")]))
        master, slave = pty.openpty()
        self.addCleanup(os.close, master)
        env = dict(os.environ, PERE_PICK_COMMAND=str(self.stub), PERE_TEST_RESULTS=str(self.result_file),
                   PERE_TEST_ARGS=str(self.args_file), PERE_TEST_STATUS="0", TERM="xterm",
                   PERE_TEST_MARK_FD=str(slave))
        script = '''source "$1"
READLINE_LINE='echo old'
READLINE_POINT=8
_pere_smart_completion
'''
        process = subprocess.run(["bash", "--noprofile", "--norc", "-c", script, "test",
                                  str(ROOT / "shell/bash-completion.bash")], env=env, cwd=ROOT,
                                 stdout=slave, stderr=subprocess.PIPE, pass_fds=[slave], timeout=10)
        os.close(slave)
        self.assertEqual(process.returncode, 0, process.stderr)
        output = bytearray()
        while True:
            try:
                chunk = os.read(master, 4096)
            except OSError:
                break
            if not chunk:
                break
            output.extend(chunk)
        before, marker, after = bytes(output).partition(b"<PICKER>")
        self.assertEqual(marker, b"<PICKER>")
        # The pending command line is redrawn before the picker opens below it;
        # one erase afterwards lets Readline redraw the line once.
        self.assertNotIn(b"\x1b[K", before)
        self.assertEqual(before, b"\r> echo old")
        self.assertEqual(after, b"\r\x1b[K")

    def test_command_flags_and_quoted_context_delegate(self):
        for line in ["", "ech", "echo --flag", "cd --flag",
                     'echo "quoted partial', "echo a | cat partial", "echo $", "echo ${HO", "echo $PERE_TEST_ROOT/{first,q}"]:
            state = self.run_completion(line)
            self.assertEqual(state[0], line.encode())
            self.assertEqual(state[2], b"1", line)
            self.assertFalse(self.args_file.exists(), line)

    def test_directory_commands_pick_only_directories(self):
        nested = self.base / "nested"
        (nested / "chosen dir").mkdir(parents=True)
        for command in ["cd", "pushd", "rmdir", "mkdir", "z"]:
            with self.subTest(command=command):
                state = self.run_completion(command + " nested/cho", cwd=self.base,
                                            paths=[record(os.fsencode(nested / "chosen dir"), "directory")])
                self.assertEqual(state[0], (command + " nested/chosen\\ dir").encode())
                self.assertEqual(state[2], b"0")
                self.assertEqual(json.loads(self.args_file.read_text()),
                                 ["pick", "--format", "jsonl", "--types", "directory", "--height=auto",
                                  str(nested), "--query", "cho", "--resume", str(nested / "cho")])

    def test_environment_prefixes_preserve_expression_and_typed_filename(self):
        nested = self.base / "nested"
        nested.mkdir()
        selected = os.fsencode(nested / "a name:3:7")
        for expr in ["$PERE_TEST_ROOT", "${PERE_TEST_ROOT}"]:
            line = "echo " + expr + "/nested/par"
            state = self.run_completion(line, paths=[record(selected)])
            self.assertEqual(state[0], ('echo "' + expr + '"/nested/a\\ name:3:7').encode())
            self.assertEqual(json.loads(self.args_file.read_text()),
                             ["pick", "--format", "jsonl", "--types", "file,directory,location", "--height=auto", str(nested), "--query", "par", "--resume", str(nested / "par")])

    def test_environment_prefix_keeps_unresolved_suffix_as_query(self):
        state = self.run_completion("echo $PERE_TEST_ROOT/sr/tu/bu/",
                                    paths=[record(os.fsencode(self.base / "selected"))])
        self.assertEqual(json.loads(self.args_file.read_text())[-5:],
                         [str(self.base.resolve()), "--query", "sr/tu/bu/", "--resume", resume_path(str(self.base.resolve()), "sr/tu/bu/")])
        self.assertEqual(state[0], b'echo "$PERE_TEST_ROOT"/selected')

    def test_home_and_absolute_seeds_keep_missing_components(self):
        state = self.run_completion("echo ~/missing-one/missing-two/",
                                    paths=[record(os.fsencode(Path.home() / "selected"))],
                                    extra=f'HOME="{Path.home()}"')
        self.assertEqual(json.loads(self.args_file.read_text())[-5:],
                         [str(Path.home().resolve()), "--query", "missing-one/missing-two/", "--resume", resume_path(str(Path.home().resolve()), "missing-one/missing-two/")])
        self.assertEqual(state[0], b"echo ~/selected")

        state = self.run_completion("echo /pere-c484-missing/one/two/",
                                    paths=[record(b"/selected")])
        self.assertEqual(json.loads(self.args_file.read_text())[-5:],
                         ["/", "--query", "pere-c484-missing/one/two/", "--resume", "//pere-c484-missing/one/two/"])
        self.assertEqual(state[0], b"echo /selected")

    def test_unicode_prefix_obeys_readline_byte_offsets(self):
        state = self.run_completion("echo 界 old tail", point=len("echo 界 old".encode()))
        self.assertEqual(state[0], "echo 界 /tmp/chosen\\ file tail".encode())
        self.assertEqual(int(state[1]), len("echo 界 /tmp/chosen\\ file".encode()))

    def test_matching_invocation_prefix_becomes_relative_and_guards_leading_dash(self):
        root = os.fsencode(ROOT)
        state = self.run_completion("echo par", paths=[record(root + b"/-option"),
                                                       record(root + b"/some file")])
        self.assertEqual(state[0], b"echo ./-option some\\ file")

    def test_environment_expansion_with_spaces_stays_one_argument(self):
        spaced = self.base / "space root"
        spaced.mkdir()
        path = os.fsencode(spaced / "some file")
        state = self.run_completion("echo $SPACE_ROOT/par", paths=[record(path)],
                                    extra='SPACE_ROOT="$PERE_TEST_ROOT/space root"')
        self.assertEqual(state[0], b'echo "$SPACE_ROOT"/some\\ file')

    def test_environment_prefix_trailing_slash_and_filesystem_root(self):
        selected = os.fsencode(self.base / "selected")
        state = self.run_completion("echo $PERE_TEST_ROOT/par", paths=[record(selected)],
                                    extra='PERE_TEST_ROOT+="/"')
        self.assertEqual(state[0], b'echo "$PERE_TEST_ROOT"/selected')
        state = self.run_completion("echo ${PERE_TEST_ROOT}/par", paths=[record(b"/selected")],
                                    extra='PERE_TEST_ROOT=/')
        self.assertEqual(state[0], b'echo "${PERE_TEST_ROOT}"/selected')

    def test_all_home_paths_use_expandable_tilde_and_keep_exact_arguments(self):
        home = Path.home()
        paths = [os.fsencode(home),
                 os.fsencode(self.base / "space folder"),
                 os.fsencode(self.base) + b"/quote' $folder\nraw-\xff",
                 os.fsencode(Path(str(home) + "-sibling/file"))]
        kinds = ["directory", "file", "location", "file"]
        state = self.run_completion("printf old", paths=[record(path, kind)
                                                           for path, kind in zip(paths, kinds)],
                                    extra=f'HOME="{home}"')
        args = state[0][len(b"printf "):]
        self.assertTrue(args.startswith(b"~/ ~/"), args)
        self.assertNotIn(b"\\~/", args)
        self.assertIn(b"\\'", args)
        self.assertIn(b"\\n", args)
        self.assertIn(b"\\377", args)
        self.assertTrue(args.endswith(b" " + paths[3]), args)
        check = subprocess.run([b"bash", b"-c", b"printf '%s\\0' " + args],
                               env=dict(os.environ, HOME=str(home)), capture_output=True)
        self.assertEqual(check.returncode, 0, check.stderr)
        expected = [paths[0] + b"/", paths[1], paths[2] + b":3:7", *paths[3:]]
        self.assertEqual(check.stdout, b"\0".join(expected) + b"\0")

    def test_invocation_directory_paths_are_relative_before_home_abbreviation(self):
        home = Path.home()
        cwd = self.base / "work"
        cwd.mkdir()
        paths = [os.fsencode(cwd),
                 os.fsencode(cwd) + b"/space folder/file",
                 os.fsencode(cwd) + b"/space folder/quote'\nraw-\xff",
                 os.fsencode(cwd) + b"/-leading",
                 os.fsencode(Path(str(cwd) + "-sibling/file")),
                 b"/tmp/outside file"]
        kinds = ["directory", "file", "location", "directory", "file", "file"]
        state = self.run_completion("echo /tmp/", paths=[record(path, kind)
                                                          for path, kind in zip(paths, kinds)],
                                    cwd=cwd, extra=f'HOME="{home}"')
        self.assertEqual(json.loads(self.args_file.read_text())[-5:],
                         ["/tmp", "--query", "", "--resume", "/tmp/"])
        args = state[0][len(b"echo "):]
        self.assertEqual(args, b". space\\ folder/file $'space folder/quote\\'\\nraw-\\377:3:7' "
                               b"./-leading ~/" + os.fsencode(cwd.parent.relative_to(home))
                               + b"/work-sibling/file /tmp/outside\\ file")
        check = subprocess.run([b"bash", b"-c", b"printf '%s\\0' " + args],
                               cwd=cwd, env=dict(os.environ, HOME=str(home)), capture_output=True)
        self.assertEqual(check.returncode, 0, check.stderr)
        expected = [b".", b"space folder/file", b"space folder/quote'\nraw-\xff:3:7",
                    b"./-leading", paths[4], b"/tmp/outside file"]
        self.assertEqual(check.stdout, b"\0".join(expected) + b"\0")

    def test_path_prefixes_search_their_directory_and_preserve_shell_spelling(self):
        folder = self.base / "nested"
        folder.mkdir()
        chosen = os.fsencode(folder / "chosen file")
        prefixes = [str(folder) + "/", os.path.relpath(folder, ROOT) + "/"]
        for prefix in prefixes:
            for query in ["part", ""]:
                with self.subTest(prefix=prefix, query=query):
                    state = self.run_completion("echo " + prefix + query, paths=[record(chosen)])
                    self.assertEqual(json.loads(self.args_file.read_text()),
                                     ["pick", "--format", "jsonl", "--types", "file,directory,location",
                                      "--height=auto", str(folder.resolve()), "--query", query,
                                      "--resume", resume_path(str(folder.resolve()), query)])
                    self.assertEqual(state[0], ("echo " + prefix + "chosen\\ file").encode())
        home_path = "~/" + str(folder.relative_to(Path.home())) + "/"
        state = self.run_completion("echo " + home_path + "part", paths=[record(chosen)],
                                    extra=f'HOME="{Path.home()}"')
        self.assertEqual(json.loads(self.args_file.read_text())[-5:],
                         [str(folder.resolve()), "--query", "part", "--resume", resume_path(str(folder.resolve()), "part")])
        self.assertEqual(state[0], ("echo " + home_path + "chosen\\ file").encode())
        state = self.run_completion("echo ~/", paths=[record(os.fsencode(Path.home() / "chosen"))],
                                    extra=f'HOME="{Path.home()}"')
        self.assertEqual(json.loads(self.args_file.read_text())[-5:],
                         [str(Path.home().resolve()), "--query", "", "--resume", resume_path(str(Path.home().resolve()), "")])
        self.assertEqual(state[0], b"echo ~/chosen")
        state = self.run_completion("echo /", paths=[record(b"/chosen")])
        self.assertEqual(json.loads(self.args_file.read_text())[-5:], ["/", "--query", "", "--resume", "//"])
        self.assertEqual(state[0], b"echo /chosen")

    def test_brace_item_uses_common_directory_and_query_at_cursor(self):
        folder = self.base / "directory"
        folder.mkdir()
        directory = os.path.relpath(folder, ROOT)
        paths = [os.fsencode(folder / "chosen file"), os.fsencode(folder / "a,b")]
        for query in ["", "q"]:
            before = "printf " + directory + "/{summary.rs," + query
            state = self.run_completion(before + "} tail", point=len(before.encode()),
                                        paths=[record(path) for path in paths])
            self.assertEqual(json.loads(self.args_file.read_text())[-5:],
                             [str(folder.resolve()), "--query", query, "--resume", resume_path(str(folder.resolve()), query)])
            expected = "printf " + directory + "/{summary.rs,chosen\\ file,a\\,b} tail"
            self.assertEqual(state[0], expected.encode())
            args = state[0][len(b"printf "):-len(b" tail")]
            check = subprocess.run([b"bash", b"-c", b"printf '%s\\0' " + args],
                                   cwd=ROOT, capture_output=True)
            self.assertEqual(check.returncode, 0, check.stderr)
            expected_paths = [os.fsencode(directory + "/summary.rs"),
                              os.fsencode(directory + "/chosen file"),
                              os.fsencode(directory + "/a,b")]
            self.assertEqual(check.stdout, b"\0".join(expected_paths) + b"\0")

    def test_brace_variable_prefix_delegates_at_the_active_item(self):
        before = "echo $PERE_TEST_ROOT/{first,q"
        state = self.run_completion(before + "}", point=len(before.encode()))
        self.assertEqual(state[0], (before + "}").encode())
        self.assertEqual(state[2], b"1")
        self.assertFalse(self.args_file.exists())

    def test_brace_completion_requires_exact_base_and_resolves_home_base(self):
        before = "echo absent/{first,q"
        state = self.run_completion(before + "}", point=len(before.encode()))
        self.assertEqual(state[0], (before + "}").encode())
        self.assertFalse(self.args_file.exists())

        folder = self.base / "brace-home"
        folder.mkdir()
        relative = folder.relative_to(Path.home())
        before = f"echo ~/{relative}/{{first,q"
        chosen = os.fsencode(folder / "chosen file")
        state = self.run_completion(before + "}", point=len(before.encode()),
                                    paths=[record(chosen)], extra=f'HOME="{Path.home()}"')
        self.assertEqual(json.loads(self.args_file.read_text())[-5:],
                         [str(folder.resolve()), "--query", "q", "--resume", resume_path(str(folder.resolve()), "q")])
        self.assertEqual(state[0], (f"echo ~/{relative}/{{first,chosen\\ file}}").encode())

    def test_slashless_environment_expression_still_delegates(self):
        state = self.run_completion("echo $PERE_TEST_ROOT")
        self.assertEqual(state[0], b"echo $PERE_TEST_ROOT")
        self.assertEqual(state[2], b"1")
        self.assertFalse(self.args_file.exists())

    def test_missing_path_uses_its_longest_existing_directory(self):
        state = self.run_completion("echo " + str(self.base / "missing") + "/part")
        self.assertEqual(state[2], b"0")
        self.assertEqual(json.loads(self.args_file.read_text())[-5:],
                         [str(self.base.resolve()), "--query", "missing/part", "--resume", resume_path(str(self.base.resolve()), "missing/part")])

    def test_unresolved_abbreviated_seed_stays_a_cwd_query(self):
        project = self.base / "project"
        project.mkdir()
        (project / ".git").mkdir()
        nested = project / "nested"
        nested.mkdir()
        selected = os.fsencode(nested / "src" / "tui" / "buffer.rs")
        state = self.run_completion("echo sr/tu/bu/", paths=[record(selected)], cwd=nested)
        self.assertEqual(json.loads(self.args_file.read_text())[-5:],
                         [str(nested.resolve()), "--query", "sr/tu/bu/", "--resume", resume_path(str(nested.resolve()), "sr/tu/bu/")])
        self.assertEqual(state[0], b"echo src/tui/buffer.rs")

    def test_existing_prefix_keeps_full_fuzzy_remainder(self):
        project = self.base / "project"
        source = project / "src"
        source.mkdir(parents=True)
        selected = os.fsencode(source / "tui" / "buffer.rs")
        state = self.run_completion("echo src/tu/bu/", paths=[record(selected)], cwd=project)
        self.assertEqual(json.loads(self.args_file.read_text())[-5:],
                         [str(source.resolve()), "--query", "tu/bu/", "--resume", resume_path(str(source.resolve()), "tu/bu/")])
        self.assertEqual(state[0], b"echo src/tui/buffer.rs")


def nul_records(*fields_list):
    """A session result in the nul format: each record's fields joined by tab."""
    return b"".join(b"\t".join(fields) + b"\0" for fields in fields_list)


HEADER = (b"peregrine-result", b"1")

DECODE_SCRIPT = '''pere_session first second
status=$?
printf '%s\\0' "$status" "$PERE_SESSION_INTENT" "$PERE_SESSION_CWD" "$PERE_SESSION_DROPPED" \\
    "${#PERE_SESSION_SELECTIONS[@]}" "${PERE_SESSION_SELECTIONS[@]}" "${PERE_SESSION_KINDS[@]}"
'''

BROWSE_SCRIPT = '''lines=$(pere_browse)
pere_browse >/dev/null
eval "words=($lines)"
printf '%s\\0' "$PWD" "${words[@]}"
'''

# The key's three steps without Readline: the bind -x step, the staged
# command when one was staged, then the restore step.
KEY_SCRIPT = '''bind() { :; }
READLINE_LINE=$PERE_TEST_LINE READLINE_POINT=$PERE_TEST_POINT
_pere_session_key
staged=$READLINE_LINE
[[ $staged == ' _pere_cd' ]] && _pere_cd
_pere_readline_cd_restore
printf '%s\\0' "$staged" "$PWD" "$READLINE_LINE" "$READLINE_POINT"
'''


class BashSession(unittest.TestCase):
    """shell/bash-session.bash against a stub viewer that writes a fixed result."""

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="pere-session-test-")
        self.addCleanup(self.temp.cleanup)
        self.base = Path(os.path.realpath(self.temp.name))
        self.stub = self.base / "pere"
        # The stub writes PERE_TEST_RESULTS's bytes to its --result-file and
        # exits with PERE_TEST_STATUS, as the viewer would.
        self.stub.write_text("#!/usr/bin/env python3\n"
                             "import json,os,sys\n"
                             "args=sys.argv[1:]\n"
                             "open(os.environ['PERE_TEST_ARGS'],'w').write(json.dumps(args))\n"
                             "path=args[args.index('--result-file')+1]\n"
                             "assert os.path.getsize(path)==0\n"
                             "open(path,'wb').write(open(os.environ['PERE_TEST_RESULTS'],'rb').read())\n"
                             "sys.exit(int(os.environ.get('PERE_TEST_STATUS','0')))\n")
        self.stub.chmod(0o700)
        self.results = self.base / "results"
        self.args_file = self.base / "args"
        self.cwd = self.base / "start"
        self.cwd.mkdir()

    def env(self, status=0, **extra):
        return {**os.environ, "PERE_SESSION_COMMAND": str(self.stub),
                "PERE_TEST_RESULTS": str(self.results), "PERE_TEST_ARGS": str(self.args_file),
                "PERE_TEST_STATUS": str(status), "TMPDIR": str(self.base),
                "HOME": "/pere-test-home", **extra}

    def run_bash(self, data, script, status=0, **extra):
        self.results.write_bytes(data)
        result = subprocess.run(["bash", "--noprofile", "--norc", "-c", 'source "$1"\n' + script,
                                 "test", str(ROOT / "shell/bash-session.bash")],
                                env=self.env(status, **extra), cwd=self.cwd, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout[:-1].split(b"\0") if result.stdout else []

    def decoded(self, data, status=0):
        return self.run_bash(data, DECODE_SCRIPT, status)

    def key(self, data, line, point):
        return self.run_bash(data, KEY_SCRIPT, PERE_TEST_LINE=line, PERE_TEST_POINT=str(point))

    def test_records_decode_whole_with_awkward_paths(self):
        awkward = b"/tmp/a\tb\nc\xff d\t"
        data = nul_records(HEADER, (b"intent", b"cd"), (b"cwd", b"/tmp/dir\twith tab\t"),
                           (b"file", awkward), (b"directory", b"/tmp/dir"),
                           (b"location", b"3", b"7", b"42", awkward),
                           (b"meta.future", b"ignored"),
                           (b"location-stale", b"1", b"1", b"0", b"/tmp/changed.rs"),
                           (b"meta.dropped", b"2"))
        state = self.decoded(data)
        self.assertEqual(state[:5], [b"0", b"cd", b"/tmp/dir\twith tab\t", b"2", b"4"])
        self.assertEqual(state[5:9], [awkward, b"/tmp/dir", awkward + b":3:7",
                                      b"/tmp/changed.rs:1:1"])
        self.assertEqual(state[9:], [b"file", b"directory", b"location", b"location-stale"])
        arguments = json.loads(self.args_file.read_text())
        self.assertEqual(arguments[0], "--result-file")
        self.assertEqual(arguments[2:], ["first", "second"])
        # The private result file is removed afterwards.
        self.assertEqual(sorted(path.name for path in self.base.iterdir()),
                         ["args", "pere", "results", "start"])

    def test_empty_selections_and_cancel(self):
        state = self.decoded(nul_records(HEADER, (b"intent", b"quit"), (b"cwd", b"/tmp")))
        self.assertEqual(state, [b"0", b"quit", b"/tmp", b"0", b"0"])
        state = self.decoded(nul_records(HEADER, (b"intent", b"cancel")))
        self.assertEqual(state, [b"0", b"cancel", b"", b"0", b"0"])

    def test_untrusted_results_leave_nothing(self):
        good = nul_records(HEADER, (b"intent", b"quit"), (b"file", b"/tmp/x"))
        cases = [(good, 1, b"1"), (good, 101, b"101"), (b"", 0, b"2"),
                 (nul_records((b"peregrine-result", b"2"), (b"intent", b"quit")), 0, b"2"),
                 (good + nul_records((b"range", b"1", b"2", b"/tmp/x")), 0, b"2"),
                 (nul_records(HEADER, (b"intent", b"quit"),
                              (b"location", b"x", b"1", b"0", b"/a")), 0, b"2"),
                 (good[:-1], 0, b"2")]
        for data, status, expected in cases:
            with self.subTest(data=data, status=status):
                state = self.decoded(data, status)
                self.assertEqual(state, [expected, b"", b"", b"0", b"0"])

    def test_browse_changes_directory_only_on_cd_and_prints_quoted_selections(self):
        target = self.base / "target dir"
        target.mkdir()
        selections = ((b"file", b"/tmp/quote' space"),
                      (b"location", b"2", b"5", b"9", b"/tmp/x\ny"))
        for intent, pwd in ((b"cd", target), (b"quit", self.cwd)):
            with self.subTest(intent=intent):
                data = nul_records(HEADER, (b"intent", intent), (b"cwd", os.fsencode(target)),
                                   *selections)
                state = self.run_bash(data, BROWSE_SCRIPT)
                self.assertEqual(state, [os.fsencode(pwd), b"/tmp/quote' space",
                                         b"/tmp/x\ny:2:5"])
        state = self.run_bash(nul_records(HEADER, (b"intent", b"cancel")),
                              'out=$(pere_browse); printf "%s\\0" "$?" "$out" "$PWD"')
        self.assertEqual(state, [b"0", b"", os.fsencode(self.cwd)])

    def test_key_inserts_relative_selections_against_the_new_directory(self):
        target = self.base / "target"
        (target / "sub").mkdir(parents=True)
        tab = os.fsencode(target / "sub" / "a\tb\t")
        data = nul_records(HEADER, (b"intent", b"cd"), (b"cwd", os.fsencode(target)),
                           (b"location", b"3", b"7", b"42", tab),
                           (b"file", os.fsencode(self.cwd / "x")))
        staged, pwd, line, point = self.key(data, "ls  | wc", 3)
        self.assertEqual(staged, b" _pere_cd")
        self.assertEqual(pwd, os.fsencode(target))
        self.assertTrue(line.startswith(b"ls ") and line.endswith(b" | wc"), line)
        self.assertEqual(int(point), len(line) - len(b" | wc"))
        words = line[len(b"ls "):-len(b" | wc")]
        check = subprocess.run([b"bash", b"-c", b"printf '%s\\0' " + words], capture_output=True)
        self.assertEqual(check.stdout, b"sub/a\tb\t:3:7\0" + os.fsencode(self.cwd / "x") + b"\0")

    def test_key_without_cd_inserts_relative_to_the_current_directory(self):
        data = nul_records(HEADER, (b"intent", b"quit"), (b"cwd", b"/tmp"),
                           (b"file", os.fsencode(self.cwd / "-dash file")))
        staged, pwd, line, point = self.key(data, "echo", 4)
        self.assertEqual(pwd, os.fsencode(self.cwd))
        self.assertEqual(staged, line)
        self.assertEqual(line, b"echo ./-dash\\ file")
        self.assertEqual(point, b"18")

    def test_key_cancel_and_failure_keep_the_line_and_directory(self):
        for data in (nul_records(HEADER, (b"intent", b"cancel")), b""):
            with self.subTest(data=data):
                state = self.key(data, "echo pending", 5)
                self.assertEqual(state, [b"echo pending", os.fsencode(self.cwd),
                                         b"echo pending", b"5"])

    def test_key_opens_the_location_at_point_and_inserts_as_any_session(self):
        (self.cwd / "src").mkdir()
        source = self.cwd / "src" / "a.rs"
        source.write_text("fn a() {}\n")
        data = nul_records(HEADER, (b"intent", b"quit"), (b"cwd", os.fsencode(self.cwd)),
                           (b"location", b"12", b"3", b"40", os.fsencode(source)))
        # The cursor after, inside and at the start of the word; the
        # insertion goes at the cursor, as for any session.
        for line, point, expected in (
                ("vim src/a.rs:12 | wc", 15, "vim src/a.rs:12 src/a.rs:12:3 | wc"),
                ("vim src/a.rs:12:3 | wc", 9, "vim src/a src/a.rs:12:3 .rs:12:3 | wc"),
                ("vim src/a.rs:12 | wc", 4, "vim src/a.rs:12:3 src/a.rs:12 | wc")):
            with self.subTest(line=line, point=point):
                state = self.key(data, line, point)
                word = line.split()[1]
                self.assertEqual(json.loads(self.args_file.read_text())[2:], ["--", word])
                self.assertEqual(state[2], expected.encode())
        # ~/ expands to HOME for the check; the viewer gets the expanded path.
        self.run_bash(data, KEY_SCRIPT, PERE_TEST_LINE="vim ~/src/a.rs:1",
                      PERE_TEST_POINT="16", HOME=str(self.cwd))
        self.assertEqual(json.loads(self.args_file.read_text())[2:], ["--", f"{source}:1"])

    def test_key_location_exit_does_not_repeat_its_own_file(self):
        (self.cwd / "src").mkdir()
        source = self.cwd / "src" / "a.rs"
        source.write_text("fn a() {}\n")
        other = os.fsencode(self.cwd / "b.rs")
        result = lambda *records: nul_records(
            HEADER, (b"intent", b"quit"), (b"cwd", os.fsencode(self.cwd)), *records)
        own = (b"file", os.fsencode(source))
        line = "vim src/a.rs:33:17 | wc"
        # The exit's implicit target is the file already named: nothing is
        # inserted and point moves to the end of the word, from after it or
        # from inside it.
        for point in (18, 9):
            with self.subTest(point=point):
                state = self.key(result(own), line, point)
                self.assertEqual(state[2:], [line.encode(), b"18"])
        # Other selections still insert at the cursor; only the file is dropped.
        state = self.key(result(own, (b"file", other)), line, 18)
        self.assertEqual(state[2], b"vim src/a.rs:33:17 b.rs | wc")
        # A position in the same file is a new selection and is inserted.
        state = self.key(result((b"location", b"40", b"1", b"0", os.fsencode(source))), line, 18)
        self.assertEqual(state[2], b"vim src/a.rs:33:17 src/a.rs:40:1 | wc")

    def test_key_seeds_the_listing_from_a_path_word_and_replaces_it(self):
        (self.cwd / "src").mkdir()
        (self.cwd / "src" / "a.rs").write_text("")
        (self.cwd / "notes:3").write_text("")
        src = str(self.cwd / "src")
        data = nul_records(HEADER, (b"intent", b"quit"), (b"cwd", os.fsencode(self.cwd)),
                           (b"file", os.fsencode(self.cwd / "src" / "tui.rs")))
        # As M-/: the word's longest existing directory, the rest as the
        # query. Words that are not locations (an existing name ending in :3,
        # a directory, a missing file, a zero line) are path seeds too.
        for word, arguments in (("src/tu", ["--search=tu", "--", src]),
                                ("src/", ["--", src]),
                                ("src/a.rs", ["--search=a.rs", "--", src]),
                                ("src/a.rs:0", ["--search=a.rs:0", "--", src]),
                                ("src/b.rs:3", ["--search=b.rs:3", "--", src]),
                                ("src:3", ["--search=src:3", "--", str(self.cwd)]),
                                ("notes:3", ["--search=notes:3", "--", str(self.cwd)]),
                                ("/", ["--", "/"])):
            with self.subTest(word=word):
                line = f"vim {word} -R"
                state = self.key(data, line, len(line) - len(" -R"))
                self.assertEqual(json.loads(self.args_file.read_text())[2:], arguments)
                self.assertEqual(state[2:], [b"vim src/tui.rs -R", str(len("vim src/tui.rs")).encode()])
        state = self.run_bash(data, KEY_SCRIPT, PERE_TEST_LINE="vim ~/src/t",
                              PERE_TEST_POINT="11", HOME=str(self.cwd))
        self.assertEqual(json.loads(self.args_file.read_text())[2:], ["--search=t", "--", src])
        self.assertEqual(state[2], b"vim src/tui.rs")

    def test_key_without_a_path_word_runs_the_plain_session(self):
        data = nul_records(HEADER, (b"intent", b"quit"), (b"cwd", os.fsencode(self.cwd)),
                           (b"file", os.fsencode(self.cwd / "x")))
        # The command word, an option, shell syntax in the word or on the
        # line, and an empty word.
        for line in ("vim", "vim -o", "vim $HOME/x", "vim 'a b", "vim a | wc", "vim "):
            with self.subTest(line=line):
                state = self.key(data, line, len(line))
                self.assertEqual(json.loads(self.args_file.read_text())[2:], [])
                self.assertEqual(state[2], (line.rstrip() + " x").encode())

    def test_readline_key_redraws_the_prompt_in_the_new_directory(self):
        target = self.base / "target dir"
        target.mkdir()
        self.results.write_bytes(nul_records(
            HEADER, (b"intent", b"cd"), (b"cwd", os.fsencode(target)),
            (b"file", os.fsencode(target / "chosen file"))))
        env = self.env(TERM="xterm", PS1=r"[\w]$ ", PROMPT_COMMAND="echo PCMARK",
                       HISTFILE="/dev/null")
        pid, fd = pty.fork()
        if pid == 0:
            os.chdir(self.cwd)
            os.execvpe("bash", ["bash", "--norc", "--noprofile", "-i"], env)
        self.addCleanup(os.close, fd)
        self.addCleanup(os.waitpid, pid, 0)
        self.addCleanup(os.kill, pid, 9)

        def read(seconds):
            out = b""
            end = time.time() + seconds
            while time.time() < end:
                if select.select([fd], [], [], 0.1)[0]:
                    try:
                        out += os.read(fd, 4096)
                    except OSError:
                        break
            return re.sub(rb"\x1b\[[0-9;?]*[A-Za-z]", b"", out).decode(errors="replace")

        read(1)
        os.write(fd, b"source " + os.fsencode(ROOT / "shell/bash-session.bash") + b"\n")
        read(1)
        os.write(fd, b"ls ")
        read(0.3)
        os.write(fd, b"\x1bo")
        after_key = read(1.5)
        self.assertIn("[" + str(target) + "]$ ls chosen\\ file",
                      after_key.rpartition("PCMARK")[2])
        os.write(fd, b"\n")
        read(0.5)
        os.write(fd, b"history\n")
        history = read(1).split("history\r\n", 1)[-1]
        self.assertNotIn("_pere_cd", history)
        self.assertIn("ls chosen\\ file", history)


if __name__ == "__main__":
    unittest.main()
