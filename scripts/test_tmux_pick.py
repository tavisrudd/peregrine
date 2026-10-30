#!/usr/bin/env python3
"""Native tmux adapter contracts with private command stubs, no tmux server."""
import base64
import json
import os
from pathlib import Path
import shlex
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
BINARY = os.environ.get("PERE_TEST_BINARY")


def record(path, kind="file", **extra):
    return {"version": 1, "kind": kind,
            "path_bytes_base64": base64.b64encode(os.fsencode(path)).decode(), **extra}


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
        self.context = self.root / "context.json"
        self.state = dict(mode="", x=6, y=3, line="cmd sr", tty="/dev/pts/9999")
        self.results = self.root / "results"
        self.results.write_text(json.dumps(record(self.root / "a b")) + "\n")
        tmux = self.bin / "tmux"
        tmux.write_text(r"""#!/usr/bin/env python3
import json,os,subprocess,sys
from pathlib import Path
args=sys.argv[1:]
log=Path(os.environ['PERE_STUB_LOG'])
with log.open('a') as output: output.write(json.dumps(args)+'\n')
context=json.loads(Path(os.environ['PERE_STUB_CONTEXT']).read_text())
state=context['state']
if args[0]=='display-message':
    if os.environ.get('PERE_STUB_MISSING'): sys.exit(1)
    if 'copy_cursor_x' in args[-1]: print(str(state['x'])+'\t'+str(state['y'])+'\t0')
    elif 'pane_mode' in args[-1]:
        count=sum('pane_mode' in json.loads(line)[-1] for line in log.read_text().splitlines())
        x=state['x']+int(bool(os.environ.get('PERE_STUB_CHANGED') and count>1))
        print(context['pane'],state['mode'],x,state['y'],state['tty'],os.environ.get('PERE_STUB_WIDTH','100'),context['cwd'],sep='\t')
    else: print(context['pane'])
elif args[0]=='capture-pane': print(state['line'])
elif args[0]=='display-popup':
    status=subprocess.run(args[-1],shell=True,check=False).returncode
    sys.exit(status)
""")
        tmux.chmod(0o700)
        picker = self.bin / "pick"
        picker.write_text(r"""#!/usr/bin/env python3
import json,os,sys
with open(os.environ['PERE_STUB_LOG'],'a') as output: output.write(json.dumps(['picker',*sys.argv[1:]])+'\n')
sys.stdout.buffer.write(open(os.environ['PERE_STUB_RESULTS'],'rb').read())
sys.exit(int(os.environ.get('PERE_STUB_STATUS','0')))
""")
        picker.chmod(0o700)
        self.env = {**os.environ, "PATH": str(self.bin)+os.pathsep+os.environ['PATH'],
                    "PERE_STUB_LOG": str(self.log), "PERE_STUB_CONTEXT": str(self.context),
                    "PERE_STUB_RESULTS": str(self.results), "PERE_PICK_COMMAND": str(picker)}

    def invoke(self, *, state=None, token="sr", at=False, outside=False, extra=None):
        self.context.write_text(json.dumps(dict(pane="%7", state=state or self.state,
                                                cwd=str(self.root), token=token, at=at)))
        self.log.write_text("")
        command = [BINARY, "tmux-pick", *( ["--pane", "%7"] if outside else ["--inside", str(self.context)] )]
        result = subprocess.run(command, env={**self.env, **(extra or {})}, capture_output=True)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        return result, calls

    def test_complete_token_replacement_and_one_paste_without_enter(self):
        self.results.write_text("\n".join(json.dumps(record(self.root/name)) for name in ["a b", "c'd", "$(touch bad)"]))
        result, calls = self.invoke()
        self.assertEqual(result.returncode, 0, result.stderr)
        delivery = calls[-1]
        self.assertEqual(delivery.count("BSpace"), 2)
        self.assertNotIn("Enter", delivery)
        words = delivery[delivery.index("--")+1]
        self.assertEqual(shlex.split(words), ["a b", "c'd", "$(touch bad)"])
        self.assertFalse((self.root / "bad").exists())

    def test_typed_locations_and_explicit_at(self):
        self.results.write_text(json.dumps(record(self.root/"a b.rs", "location", line=12, column=3, byte=15, column_unit="unicode-scalar")))
        result, calls = self.invoke(at=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(shlex.split(calls[-1][calls[-1].index("--")+1]), ["@a b.rs:12:3"])

    def test_cancel_errors_changed_target_and_bad_batches_never_mutate(self):
        for extra, output, expected in [({"PERE_STUB_STATUS":"1"},None,0),
                ({"PERE_STUB_STATUS":"2"},None,2), ({"PERE_STUB_CHANGED":"1"},None,2),
                ({},b"bad",2), ({},json.dumps(record(self.root/"a\nb")).encode(),2),
                ({},json.dumps(record(os.fsencode(self.root)+b"/\xff")).encode(),2),
                ({},json.dumps(record(self.root/("x"*32768))).encode(),2)]:
            with self.subTest(extra=extra, output=output and output[:20]):
                if output is not None: self.results.write_bytes(output)
                result, calls = self.invoke(extra=extra)
                self.assertEqual(result.returncode, expected, result.stderr)
                self.assertFalse(any(call[0]=="send-keys" for call in calls), calls)

    def test_missing_target_never_starts_picker(self):
        result, calls = self.invoke(extra={"PERE_STUB_MISSING":"1"})
        self.assertEqual(result.returncode, 2)
        self.assertFalse(any(call[0] in ("picker","send-keys") for call in calls))

    def test_copy_mode_exits_only_after_acceptance(self):
        state={**self.state,"mode":"copy-mode"}
        result,calls=self.invoke(state=state)
        self.assertEqual(result.returncode,0,result.stderr)
        delivery=calls[-1]
        self.assertEqual(delivery[:6],["send-keys","-t","%7","-X","cancel",";"])
        self.assertNotIn("BSpace",delivery)
        result,calls=self.invoke(state=state,extra={"PERE_STUB_STATUS":"1"})
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertFalse(any(call[0]=="send-keys" for call in calls))

    def test_empty_token_omits_resume_and_deletion(self):
        result,calls=self.invoke(token="")
        self.assertEqual(result.returncode,0,result.stderr)
        picker=next(call for call in calls if call[0]=="picker")
        self.assertNotIn("--resume",picker)
        self.assertNotIn("BSpace",calls[-1])

    def test_outer_popup_uses_native_child_and_removes_private_context(self):
        for width,size in [(100,"100%"),(240,"90%")]:
            result,calls=self.invoke(outside=True,extra={"PERE_STUB_WIDTH":str(width)})
            self.assertEqual(result.returncode,0,result.stderr)
            popup=next(call for call in calls if call[0]=="display-popup")
            self.assertEqual(popup[popup.index("-w")+1],size)
            child=shlex.split(popup[-1])
            self.assertEqual(child[1:3],["tmux-pick","--inside"])
            self.assertFalse(Path(child[-1]).parent.exists())


if __name__ == "__main__":
    unittest.main()
