#!/usr/bin/env python3
"""Native tmux adapter contracts with private command stubs, no tmux server.

The stub `display-popup` stands in for the viewer session: it reads the
`--result-file` path from the popup command and writes the fixture result
there, then exits with the fixture status.
"""
import json
import os
from pathlib import Path
import shlex
import subprocess
import tempfile
import unittest

BINARY = os.environ.get("PERE_TEST_BINARY")


def result(intent="quit", cwd=None, records=()):
    """A `nul` session result: header, intent, cwd, then selection records."""
    out = [b"peregrine-result\t1", b"intent\t" + intent.encode()]
    if cwd is not None:
        out.append(b"cwd\t" + os.fsencode(cwd))
    for kind, *fields in records:
        out.append(b"\t".join([kind.encode(), *(os.fsencode(str(f)) for f in fields)]))
    return b"".join(record + b"\0" for record in out)


@unittest.skipUnless(BINARY, "set PERE_TEST_BINARY to the native peregrine binary")
class NativeTmuxPick(unittest.TestCase):
    def setUp(self):
        cache = Path.home() / ".cache/peregrine/scratch"
        cache.mkdir(parents=True, exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(prefix="native-tmux-", dir=cache)
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.log = self.root / "calls"
        self.fixture = self.root / "fixture.json"
        self.state = dict(mode="", x=6, y=3, line="cmd sr", tty="/dev/pts/9999")
        self.results = self.root / "results"
        self.results.write_bytes(result(cwd=self.root, records=[("file", self.root / "a b")]))
        tmux = self.bin / "tmux"
        tmux.write_text(r"""#!/usr/bin/env python3
import json,os,shlex,shutil,sys
from pathlib import Path
args=sys.argv[1:]
log=Path(os.environ['PERE_STUB_LOG'])
with log.open('a') as output: output.write(json.dumps(args)+'\n')
fixture=json.loads(Path(os.environ['PERE_STUB_FIXTURE']).read_text())
state=fixture['state']
if args[0]=='display-message':
    if os.environ.get('PERE_STUB_MISSING'): sys.exit(1)
    if 'copy_cursor_x' in args[-1]: print(str(state['x'])+'\t'+str(state['y'])+'\t0')
    elif 'pane_mode' in args[-1]:
        count=sum('pane_mode' in json.loads(line)[-1] for line in log.read_text().splitlines())
        x=state['x']+int(bool(os.environ.get('PERE_STUB_CHANGED') and count>1))
        print(fixture['pane'],state['mode'],x,state['y'],state['tty'],os.environ.get('PERE_STUB_WIDTH','100'),fixture['cwd'],sep='\t')
    else: print(fixture['pane'])
elif args[0]=='capture-pane': print(state['line'])
elif args[0]=='display-popup':
    words=shlex.split(args[-1])
    target=Path(words[words.index('--result-file')+1])
    with open(os.environ['PERE_STUB_LOG'],'a') as output: output.write(json.dumps(['session',*words[1:], str(target.parent.stat().st_mode & 0o777)])+'\n')
    shutil.copyfile(os.environ['PERE_STUB_RESULTS'],target)
    sys.exit(int(os.environ.get('PERE_STUB_STATUS','0')))
""")
        tmux.chmod(0o700)
        self.env = {**os.environ, "PATH": str(self.bin)+os.pathsep+os.environ['PATH'],
                    "PERE_STUB_LOG": str(self.log), "PERE_STUB_FIXTURE": str(self.fixture),
                    "PERE_STUB_RESULTS": str(self.results)}

    def invoke(self, *, state=None, line=None, extra=None):
        state = dict(state or self.state)
        if line is not None:
            state.update(line=line, x=len(line))
        self.fixture.write_text(json.dumps(dict(pane="%7", state=state, cwd=str(self.root))))
        self.log.write_text("")
        command = [BINARY, "tmux-pick", "--pane", "%7"]
        completed = subprocess.run(command, env={**self.env, **(extra or {})}, capture_output=True)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        return completed, calls

    def words(self, calls):
        delivery = calls[-1]
        self.assertEqual(delivery[0], "send-keys")
        self.assertNotIn("Enter", delivery)
        return delivery, shlex.split(delivery[delivery.index("--")+1])

    def test_selections_replace_the_seed_word_without_enter(self):
        names = ["a b", "c'd", "$(touch bad)"]
        self.results.write_bytes(result(cwd=self.root, records=[("file", self.root/n) for n in names]))
        completed, calls = self.invoke()
        self.assertEqual(completed.returncode, 0, completed.stderr)
        delivery, words = self.words(calls)
        self.assertEqual(delivery.count("BSpace"), 2)
        self.assertEqual(words, names)
        self.assertFalse((self.root / "bad").exists())

    def test_each_kind_with_at_and_cd_inserts_the_directory_first(self):
        (self.root / "sub dir").mkdir()
        self.results.write_bytes(result("cd", self.root/"sub dir", [
            ("directory", "/elsewhere"),
            ("location", 12, 3, 15, self.root/"a b.rs"),
            ("location-stale", 2, 1, 4, self.root/"old.rs"),
            ("meta.dropped", 1)]))
        completed, calls = self.invoke(line="ask @sr")
        self.assertEqual(completed.returncode, 0, completed.stderr)
        delivery, words = self.words(calls)
        self.assertEqual(words, ["@sub dir", "@/elsewhere", "@a b.rs:12:3", "@old.rs:2:1"])
        self.assertEqual(delivery.count("BSpace"), 3)
        self.assertFalse(any(word == "cd" for word in words))

    def test_cd_with_an_implicit_target_inserts_only_that_target(self):
        # `Q` with nothing selected returns the focused row or the file being
        # read; it is what the exit accepts, so the directory is left out.
        self.results.write_bytes(result("cd", self.root, [
            ("file", self.root/"bench_scroll.py"),
            ("meta.implicit", 1)]))
        completed, calls = self.invoke(line="ask @bench_sc")
        self.assertEqual(completed.returncode, 0, completed.stderr)
        _, words = self.words(calls)
        self.assertEqual(words, ["@bench_scroll.py"])

    def test_cancel_failures_and_changed_target_never_mutate(self):
        bad_path = result(cwd=self.root, records=[("file", self.root/"a\nb")])
        cases = [({}, result("cancel"), 0),
                 ({}, result(cwd=self.root), 0),
                 ({"PERE_STUB_STATUS": "1"}, None, 2),
                 ({"PERE_STUB_STATUS": "101"}, None, 2),
                 ({"PERE_STUB_CHANGED": "1"}, result(cwd=self.root, records=[("file", self.root/"a")]), 2),
                 ({}, b"bad", 2),
                 ({}, result(cwd=self.root, records=[("file", self.root/"a")])[:-3], 2),
                 ({}, b"peregrine-result\t2\0intent\tquit\0", 2),
                 ({}, bad_path, 2),
                 ({}, result(cwd=self.root, records=[("file", os.fsencode(self.root)+b"/\xff")]), 2),
                 ({}, result(cwd=self.root, records=[("file", self.root/("x"*32768))]), 2)]
        for extra, output, expected in cases:
            with self.subTest(extra=extra, output=output and output[:40]):
                if output is not None:
                    self.results.write_bytes(output)
                completed, calls = self.invoke(extra=extra)
                self.assertEqual(completed.returncode, expected, completed.stderr)
                self.assertFalse(any(call[0] == "send-keys" for call in calls), calls)

    def test_missing_target_never_starts_a_session(self):
        completed, calls = self.invoke(extra={"PERE_STUB_MISSING": "1"})
        self.assertEqual(completed.returncode, 2)
        self.assertFalse(any(call[0] in ("display-popup", "send-keys") for call in calls))

    def test_copy_mode_exits_only_after_a_result(self):
        state = {**self.state, "mode": "copy-mode"}
        completed, calls = self.invoke(state=state)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        delivery = calls[-1]
        self.assertEqual(delivery[:6], ["send-keys", "-t", "%7", "-X", "cancel", ";"])
        self.assertNotIn("BSpace", delivery)
        self.results.write_bytes(result("cancel"))
        completed, calls = self.invoke(state=state)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertFalse(any(call[0] == "send-keys" for call in calls))

    def test_popup_runs_a_seeded_session_in_a_private_directory(self):
        (self.root / "src").mkdir()
        for width, size in [(100, "100%"), (240, "90%")]:
            completed, calls = self.invoke(line="cmd src/cl", extra={"PERE_STUB_WIDTH": str(width)})
            self.assertEqual(completed.returncode, 0, completed.stderr)
            popup = next(call for call in calls if call[0] == "display-popup")
            self.assertEqual(popup[popup.index("-w")+1], size)
            self.assertEqual(popup[popup.index("-d")+1], str(self.root))
            session = next(call for call in calls if call[0] == "session")
            self.assertEqual(session[-1], str(0o700))
            target = Path(session[session.index("--result-file")+1])
            self.assertEqual(session[session.index("--result-file")+2:-1],
                             ["--search=cl", "--", str(self.root/"src")])
            self.assertFalse(target.parent.exists())
        completed, calls = self.invoke(line="cmd ")
        session = next(call for call in calls if call[0] == "session")
        self.assertFalse(any(word.startswith("--search") for word in session))
        self.assertNotIn("BSpace", calls[-1])


if __name__ == "__main__":
    unittest.main()
