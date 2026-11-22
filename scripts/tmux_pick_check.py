#!/usr/bin/env python3
"""Private tmux popup checks and interleaved launcher-to-session readiness timing."""
import argparse
import fcntl
import itertools
import json
import os
from fixture_cache import arm_environment
from pathlib import Path
import pty
import select
import shlex
import statistics
import struct
import subprocess
import tempfile
import termios
import time
from html import escape

import pyte

from core_event_check import settle_activity


class Screen(pyte.Screen):
    def report_device_status(self, mode, **kwargs):
        # tmux also requests DEC private cursor status; pyte's base signature
        # handles only the public form. Neither query changes displayed cells.
        if kwargs.get("private") and mode == 6:
            self.write_process_input(f"\x1b[?{self.cursor.y+1};{self.cursor.x+1}R")
        elif not kwargs.get("private"):
            super().report_device_status(mode)


class Client:
    def __init__(self, root, width, launcher, viewer):
        self.root, self.width = root, width
        self.socket = "pere-popup-" + root.parent.name + "-" + root.name
        self.tmux = ["tmux", "-L", self.socket, "-f", "/dev/null"]
        self.root.mkdir(parents=True, exist_ok=True)
        self.bin = root / "bin"
        self.bin.mkdir()
        (self.bin / "pere").symlink_to(viewer)
        for name in ("xdg-open", "emacsclient"):
            stub = self.bin / name
            stub.write_text("#!/bin/sh\nprintf '%s\\n' \"$*\" >> " + shlex.quote(str(root / "open.log")) + "\n")
            stub.chmod(0o700)
        env = {**os.environ, "PATH": str(self.bin) + ":" + os.environ["PATH"],
               "TERM": "xterm-256color", "PS1": "TARGET> ", "PROMPT_COMMAND": "",
               "HISTFILE": "/dev/null", "PERE_EDITOR": "", "EDITOR": "", "FZFX_EDITOR": ""}
        env = arm_environment(env)
        env.pop("PERE_PICK_COMMAND", None)
        env.pop("BASH_ENV", None)
        # The server and its shell inherit this fixture environment.
        self.pane = subprocess.check_output([*self.tmux, "new-session", "-d", "-s", "pick",
            "-x", str(width), "-y", "30", "-c", str(root.parent / "files"),
            "-P", "-F", "#{pane_id}", "bash --noprofile --norc"], env=env, text=True).strip()
        self.run("send-keys", "-t", self.pane, "PS1='TARGET> '; unset PROMPT_COMMAND", "Enter")
        self.run("set", "-g", "status", "off")
        self.run("set", "-s", "escape-time", "0")
        command = shlex.join([*launcher, "--pane", self.pane])
        command += "; " + shlex.join([*self.tmux,"set","-g","@pere_done","1"])
        self.run("bind-key", "-n", "F12", "run-shell", "-b", command)
        self.master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, width, 0, 0))

        def attach():
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

        self.client = subprocess.Popen([*self.tmux, "attach-session", "-t", "pick"],
            stdin=slave, stdout=slave, stderr=slave, env=env, preexec_fn=attach)
        os.close(slave)
        self.screen = Screen(width, 30)
        self.stream = pyte.ByteStream(self.screen)
        try:
            self.wait(lambda s: "TARGET>" in s)
            self.drain()
        except BaseException:
            self.close()
            raise

    def run(self, *args):
        return subprocess.check_output([*self.tmux, *args], text=True)

    def text(self):
        # tmux may expose a transient wide-cell continuation while updating the
        # popup. pyte.display assumes every empty cell has its wide predecessor.
        return "\n".join("".join(self.screen.buffer[row][column].data or " "
                                  for column in range(self.width)) for row in range(30))

    def read(self, wait=.05):
        if select.select([self.master], [], [], wait)[0]:
            data = os.read(self.master, 1 << 20)
            if not data:
                raise EOFError("tmux client EOF")
            self.stream.feed(data)
            return True
        return False

    def drain(self, timeout=8.0):
        reason = settle_activity(
            lambda deadline: self.read(max(0, deadline - time.monotonic())),
            self.client.poll, .1, timeout,
        )
        if reason:
            raise AssertionError(f"width {self.width}: tmux client did not settle "
                                 f"({reason}); process={self.client.poll()}\n{self.text()}")

    def send(self, data):
        os.write(self.master, data)

    def wait(self, predicate, timeout=10):
        due = time.monotonic() + timeout
        while time.monotonic() < due:
            if predicate(self.text()):
                return
            self.read()
        raise AssertionError(self.text())

    def open(self, pending=b"echo al"):
        if pending is not None:
            self.send(pending)
            self.wait(lambda s: pending.decode() in s)
        self.drain()
        self.run("set","-g","@pere_done","0")
        started = time.perf_counter_ns()
        self.send(b"\x1b[24~")  # The actual F12 tmux binding, through the attached client.
        self.wait(lambda s: "Search:" in s and "alpha one.org" in s)
        return (time.perf_counter_ns() - started) / 1e6

    def finished(self):
        self.wait(lambda _: self.run("show","-gv","@pere_done").strip()=="1")
        self.drain()

    def clear(self):
        self.finished()
        self.send(b"\x03")
        self.wait(lambda _: self.pending_line().strip() == "TARGET>")
        self.drain()

    def capture(self):
        return self.run("capture-pane", "-p", "-J", "-t", self.pane)

    def pending_line(self):
        return next((line for line in reversed(self.capture().splitlines()) if line.startswith("TARGET>")), "")

    def screenshot(self, output):
        # This is the attached client's real screen, including its popup layer.
        # capture-pane alone sees the underlying target and omits tmux popups.
        cell_w, cell_h = 10, 20
        spans = []
        colors = {"default": "c4c4c4", "black": "000000", "red": "cd0000", "green": "00cd00",
                  "brown": "cdcd00", "blue": "0000ee", "magenta": "cd00cd", "cyan": "00cdcd",
                  "white": "e5e5e5", "brightblack": "7f7f7f", "brightwhite": "ffffff"}
        def color(value):
            return "#" + colors.get(value, value if len(value) == 6 else "c4c4c4")
        for row in range(30):
            for col in range(self.width):
                char = self.screen.buffer[row][col]
                if char.data.strip():
                    spans.append(f'<text x="{col*cell_w}" y="{row*cell_h+16}" fill="{color(char.fg)}">{escape(char.data)}</text>')
        svg = f'<svg xmlns="http://www.w3.org/2000/svg" width="{self.width*cell_w}" height="600"><rect width="100%" height="100%" fill="#171717"/><g font-family="DejaVu Sans Mono" font-size="16">'+"".join(spans)+"</g></svg>"
        source = output.with_suffix(".svg")
        source.write_text(svg)
        subprocess.run(["convert", str(source), str(output)], check=True, capture_output=True)

    def close(self):
        subprocess.run([*self.tmux, "kill-server"], capture_output=True)
        self.client.wait(timeout=3)
        os.close(self.master)


def fixture(root):
    files = root / "files"
    files.mkdir()
    for name in ("alpha one.org", "beta'quote.org", "界.py"):
        (files / name).write_text("* POPUP_PREVIEW\n")
    return files


def functional(binary, root, width, screenshots):
    client = Client(root / f"check-{width}", width, [str(binary), "tmux-pick"], binary)
    try:
        client.open()
        if screenshots:
            client.screenshot(screenshots / f"popup-{width}.png")
        # Select, open the file, and quit the session: the selection replaces "al".
        client.send(b"\t")
        client.drain()
        client.send(b"\r")
        client.wait(lambda s: "POPUP_PREVIEW" in s and "Search:" not in s)
        client.drain()
        client.send(b"xq")
        client.wait(lambda s: "TARGET> echo 'alpha one.org'" in s)
        assert "echo 'alpha one.org'" in client.capture()
        # Cancel preserves the pending line and leaves the original pane in place.
        client.clear()
        client.open()
        client.send(b"\t")
        client.drain()
        client.send(b"\x07")
        client.wait(lambda s: "TARGET> echo al" in s and "Search:" not in s)
        assert client.pending_line().rstrip() == "TARGET> echo al", client.capture()
        # A target change while the popup is open revokes all insertion authority.
        client.clear()
        client.open()
        client.run("send-keys", "-t", client.pane, "-l", "X")
        client.send(b"\t")
        client.drain()
        client.send(b"\x1bq")
        client.wait(lambda s: "TARGET> echo alX" in s and "Search:" not in s)
        assert client.pending_line().rstrip() == "TARGET> echo alX", client.capture()
        # M-q inserts the selections in order, each quoted, as a quit does: never
        # the session directory, and it never changes the shell's directory.
        client.clear()
        client.open(b"echo ")
        client.send(b"\x15alpha\t")
        client.drain()
        client.send(b"\x15beta")
        client.wait(lambda s: "beta'quote.org" in s and "Search:" in s)
        client.drain()
        client.send(b"\t\x1bq")
        client.wait(lambda s: "Search:" not in s and "beta" in s)
        capture=client.pending_line()
        assert shlex.split(capture.partition("TARGET> echo ")[2]) == ["alpha one.org", "beta'quote.org"], capture
        client.finished()
        # With nothing selected, M-q in the listing and Q in the opened file
        # insert only what the exit accepts (the focused row, the file).
        for keys, ready in ((b"\x1bq", None), (b"\rQ", "POPUP_PREVIEW")):
            client.clear()
            client.open(b"echo ")
            client.send(b"\x15alpha")
            client.wait(lambda s: "Search: alpha" in s)
            client.drain()
            if ready:
                client.send(keys[:1])
                client.wait(lambda s: ready in s and "Search:" not in s)
                client.drain()
                keys = keys[1:]
            client.send(keys)
            client.finished()
            capture = client.pending_line()
            assert shlex.split(capture.partition("TARGET> echo ")[2]) == ["alpha one.org"], capture
        client.run("copy-mode", "-t", client.pane)
        client.run("send-keys", "-t", client.pane, "-X", "start-of-line")
        client.open(None)
        client.send(b"\x07")
        client.wait(lambda s: "Search:" not in s)
        client.finished()
        assert client.run("display-message", "-p", "-t", client.pane, "#{pane_mode}").strip() == "copy-mode"
        client.open(None)
        client.send(b"\x15alpha")
        client.wait(lambda s: "Search: alpha" in s)
        client.drain()
        client.send(b"\t\x1bq")
        client.wait(lambda s: "Search:" not in s)
        client.finished()
        assert client.run("display-message", "-p", "-t", client.pane, "#{pane_mode}").strip() == ""

    finally:
        client.close()
    print(f"tmux popup {width}: session, quit and cd insertion, cancellation, changed target and multi-selection passed")


def timing(launcher, viewer, root, width):
    client=Client(root,width,launcher,viewer)
    try:
        elapsed=client.open()
        client.send(b"\x07")
        client.wait(lambda s:"Search:" not in s and "TARGET> echo al" in s)
        return elapsed
    finally:
        client.close()


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary",type=Path,required=True)
    parser.add_argument("--control",type=Path)
    parser.add_argument("--control-revision",default="2de8f7a0")
    parser.add_argument("--control-python",type=Path,default=Path("python3"))
    parser.add_argument("--rounds",type=int,default=6)
    parser.add_argument("--screenshots",type=Path)
    parser.add_argument("--output",type=Path)
    args=parser.parse_args()
    cache=Path.home()/".cache/peregrine/scratch"
    cache.mkdir(parents=True,exist_ok=True)
    if args.screenshots: args.screenshots.mkdir(parents=True,exist_ok=True)
    binary=args.binary.resolve()
    with tempfile.TemporaryDirectory(prefix="tmux-popup-",dir=cache) as temporary:
        root=Path(temporary)
        fixture(root)
        for width in (100,54): functional(binary,root,width,args.screenshots)
        if args.control:
            # Reconstruct the old adapter from the retained control's revision.
            repo=Path(__file__).resolve().parents[1]
            old=root/"control"
            old.mkdir()
            for name in ("tmux-pick.py","pick-files.py"):
                (old/name).write_bytes(subprocess.check_output(["git","show",f"{args.control_revision}:shell/{name}"],cwd=repo))
            arms={"control":([str(args.control_python),str(old/"tmux-pick.py")],args.control.resolve()),
                  "candidate":([str(binary),"tmux-pick"],binary),
                  "null":([str(args.control_python),str(old/"tmux-pick.py")],args.control.resolve())}
            data=[]
            orders=list(itertools.permutations(arms))
            for width in (100,54):
                for arm,(launcher,viewer) in arms.items(): timing(launcher,viewer,root/f"warm-{width}-{arm}",width)
                for round_index in range(args.rounds):
                    for arm in orders[round_index%len(orders)]:
                        launcher,viewer=arms[arm]
                        elapsed=timing(launcher,viewer,root/f"time-{width}-{round_index}-{arm}",width)
                        data.append(dict(width=width,round=round_index,arm=arm,ready_ms=elapsed))
                print(width,{arm:round(statistics.median(row['ready_ms'] for row in data if row['width']==width and row['arm']==arm),2) for arm in arms})
            if args.output: args.output.write_text(json.dumps(data,indent=2)+"\n")


if __name__=="__main__": main()
