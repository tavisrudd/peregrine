#!/usr/bin/env python3
"""Exercise ov pick with a controlling PTY and separately redirected streams.

Run with Python containing pyte. Results are read only after terminal cleanup;
screen observations use the shared completed-frame observer.
"""
from __future__ import annotations

import argparse
import base64
import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import select
import signal
import subprocess
import tempfile
import termios
import time

from core_event_check import Viewer, HEIGHT, pyte


class Picker(Viewer):
    def __init__(self, binary: Path, arguments: list[str], width: int,
                 root: Path, cwd: Path, *, shell: str | None = None):
        self.width, self.height, self.root = width, HEIGHT, root
        root.mkdir(parents=True)
        self.master, slave = pty.openpty()
        self._set_size(slave, width, HEIGHT)
        self.original_terminal = termios.tcgetattr(slave)

        def attach_terminal():
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

        home = root / "home"
        home.mkdir()
        env = {**os.environ, "HOME": str(home), "XDG_CONFIG_HOME": str(home),
               "TERM": "xterm-256color", "RIPGREP_CONFIG_PATH": "/dev/null",
               "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"}
        command = [str(binary), "pick", *arguments]
        if shell is not None:
            command = ["bash", "--noprofile", "--norc", "-c", shell, "pick-check", *command]
        self.process = subprocess.Popen(
            command, stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, cwd=cwd,
            env=env, preexec_fn=attach_terminal, pass_fds=(slave,))
        os.close(slave)
        # The caller's input is deliberately a spent pipe, never key input.
        self.process.stdin.write(b"not picker candidates\n")
        self.process.stdin.close()
        self.process.stdin = None
        self.screen = pyte.Screen(width, HEIGHT)
        self.stream = pyte.ByteStream(self.screen)
        self.pending = bytearray()
        self.frames = 0
        self.output = bytearray()

    def quiet(self):
        if select.select([self.process.stdout], [], [], 0)[0]:
            self.output.extend(os.read(self.process.stdout.fileno(), 65536))
        assert not self.output, f"results escaped before acceptance: {self.output!r}"

    def finish(self, status=0, *, diagnostics=False):
        deadline = time.monotonic() + 10
        while self.process.poll() is None and time.monotonic() < deadline:
            self._read_frame(min(deadline, time.monotonic() + .1))
        out, error = self.process.communicate(timeout=2)
        out = bytes(self.output) + out
        assert self.process.returncode == status, (
            f"exit {self.process.returncode}, expected {status}; stderr={error!r}\n{self.text()}")
        assert termios.tcgetattr(self.master) == self.original_terminal, "terminal mode was not restored"
        assert b"\x1b" not in out, f"terminal controls reached stdout: {out!r}"
        if diagnostics:
            assert error and b"\x1b" not in error, f"missing or polluted diagnostic: {error!r}"
        else:
            assert not error, f"terminal output or diagnostics reached stderr: {error!r}"
        return out

    def choose_last(self, text, *, copies=1):
        self.wait_for(lambda screen: sum(text in row for row in screen.splitlines()) >= copies,
                      f"{copies} displayed copies of {text!r}")
        matches = [(row, line.find(text)) for row, line in enumerate(self.rows(), 1)
                   if text in line]
        row, column = matches[-1]
        at = f"{column + 1};{row}".encode()
        self.send(b"\x1b[<0;" + at + b"M\x1b[<0;" + at + b"m")


def files(binary, fixture, width, scratch):
    with Picker(binary, [str(fixture), "--query", "alpha"], width,
                scratch / "files", fixture) as view:
        view.wait_text("alpha.txt")
        view.quiet()
        view.send(b"\t")
        view.wait_text("1 selected")
        view.send(b"\x15beta")
        view.wait_text("beta.txt")
        view.send(b"\t")
        view.wait_text("2 selected")
        view.send(b"\r")
        assert view.finish() == b"alpha.txt\nbeta.txt\n"
    with Picker(binary, ["--single", "--query", "beta"], width,
                scratch / "single", fixture) as view:
        view.wait_text("beta.txt")
        view.send(b"\r")
        assert view.finish() == b"beta.txt\n"


def row_click(binary, fixture, width, scratch):
    with Picker(binary, [str(fixture), "--query", "/txt$/"], width,
                scratch / "row-click", fixture) as view:
        view.wait_text("beta.txt")
        view.choose_last("beta.txt")
        view.wait_text("second file")
        view.quiet()
        view.send(b"\r")
        assert view.finish() == b"beta.txt\n"
    with Picker(binary, [str(fixture), "--single", "--query", "alpha # NEEDLE",
                         "--format", "jsonl"], width,
                scratch / "location-click", fixture) as view:
        view.wait_text("NEEDLE_TWO")
        view.choose_last("NEEDLE_TWO", copies=2)
        view.send(b"\r")
        record = json.loads(view.finish())
        assert record["kind"] == "location" and record["line"] == 2 and record["byte"] == 11, record


def preview_click_and_commands(binary, fixture, width, scratch):
    with Picker(binary, [str(fixture), "--query", "alpha # NEEDLE",
                         "--format", "jsonl"], width,
                scratch / "preview-click", fixture) as view:
        view.choose_last("NEEDLE_TWO", copies=2)
        view.wait_for(lambda screen: any("NEEDLE_TWO" in row and row.lstrip().startswith("›")
                                        for row in screen.splitlines()),
                      "focused second search result")
        # This nonmatching third line exists only in the physical preview.
        # Each click collects its exact physical coordinate and keeps picking.
        view.click("PREVIEW_ONLY")
        view.wait_text("1 selected")
        assert view.process.poll() is None, "preview click closed the picker"
        view.quiet()
        view.click("ONLY")
        view.wait_text("2 selected")
        assert view.process.poll() is None, "second preview click closed the picker"
        view.quiet()
        view.send(b"\r")
        records = [json.loads(line) for line in view.finish().splitlines()]
        assert [(record["kind"], record["line"], record["column"], record["byte"])
                for record in records] == [("location", 3, 1, 22), ("location", 3, 9, 30)], records
    with Picker(binary, [str(fixture), "--query", "beta"], width,
                scratch / "named-accept", fixture) as view:
        view.wait_text("beta.txt")
        view.execute("picker-accept")
        assert view.finish() == b"beta.txt\n"
    with Picker(binary, [str(fixture)], width, scratch / "named-cancel", fixture) as view:
        view.wait_text("Search:")
        view.execute("picker-cancel")
        assert view.finish(status=1) == b""


def mixed(binary, fixture, width, scratch):
    with Picker(binary, [str(fixture), "--query", "alpha # NEEDLE", "--format", "jsonl"],
                width, scratch / "mixed", fixture) as view:
        view.wait_text("NEEDLE_TWO")
        view.choose_last("NEEDLE_ONE", copies=2)
        view.send(b"\t")
        view.wait_text("1 selected")
        view.choose_last("NEEDLE_TWO", copies=2)
        view.send(b"\t")
        view.wait_text("2 selected")
        view.choose_last("NEEDLE_ONE", copies=2)
        view.send(b"\x1b\r")
        view.wait_text("3 selected")
        view.quiet()
        view.send(b"\r")
        records = [json.loads(line) for line in view.finish().splitlines()]
        assert [record["kind"] for record in records] == ["location", "location", "file"], records
        assert [(record["line"], record["column"]) for record in records[:2]] == [(1, 1), (2, 1)], records
        for record in records:
            assert record["version"] == 1
            assert base64.b64decode(record["path_bytes_base64"]) == os.fsencode(fixture / "alpha.txt")
        assert records[0]["byte"] == 0 and records[1]["byte"] == 11
        assert records[0]["column_unit"] == "unicode-scalar"


def directories(binary, fixture, width, scratch):
    folder = fixture / "folder"
    with Picker(binary, [str(fixture), "--query", "folder", "--types",
                         "file,directory,location", "--format", "jsonl"], width,
                scratch / "directory-mixed", fixture) as view:
        view.wait_text("folder")
        view.send(b"\t")
        view.wait_text("1 selected")
        view.send(b"\x15alpha")
        view.wait_text("alpha.txt")
        view.send(b"\t")
        view.wait_text("2 selected")
        view.execute("picker-accept")
        records = [json.loads(line) for line in view.finish().splitlines()]
        assert [record["kind"] for record in records] == ["directory", "file"], records
        assert [base64.b64decode(record["path_bytes_base64"]) for record in records] == [
            os.fsencode(folder), os.fsencode(fixture / "alpha.txt")], records

    with Picker(binary, [str(fixture), "--query", "folder", "--types", "directory",
                         "--format", "paths0"], width,
                scratch / "directory-descent", fixture) as view:
        view.wait_text("folder")
        view.send(b"\t")
        view.wait_text("1 selected")
        view.send(b"\x1b[A")
        view.send(b"\r")
        view.wait_for(lambda screen: "Search: folder" not in screen and "nested.txt" in screen,
                      "narrowed directory root")
        view.quiet()
        view.send(b"\x0c")
        view.wait_text("alpha.txt")
        view.execute("picker-review-selection")
        view.wait_text("folder")
        view.execute("picker-accept")
        assert view.finish() == os.fsencode(folder) + b"\0"

    with Picker(binary, [str(fixture), "--single", "--query", "folder", "--types",
                         "directory", "--format", "jsonl"], width,
                scratch / "directory-two-enter", fixture) as view:
        view.wait_text("folder")
        view.send(b"\r")
        view.wait_for(lambda screen: "Search: folder" not in screen and "nested.txt" in screen,
                      "narrowed directory root")
        view.send(b"\r")
        record = json.loads(view.finish())
        assert record["kind"] == "directory", record
        assert base64.b64decode(record["path_bytes_base64"]) == os.fsencode(folder)

    with Picker(binary, [str(fixture), "--single", "--query", "folder", "--types",
                         "file"], width,
                scratch / "directory-excluded", fixture) as view:
        view.wait_text("folder")
        view.send(b"\r")
        view.wait_for(lambda screen: "Search: folder" not in screen and "nested.txt" in screen,
                      "narrowed directory root")
        view.send(b"\r")
        view.wait_text("Directory results are excluded by --types")
        view.quiet()
        view.send(b"\x07")
        assert view.finish(status=1) == b""

    with Picker(binary, [str(fixture), "--single", "--query", "folder", "--types",
                         "directory", "--format", "jsonl"], width,
                scratch / "directory-query-invalidates-second-enter", fixture) as view:
        view.wait_text("Search: folder")
        view.send(b"\r")
        view.wait_for(lambda screen: "Search: folder" not in screen and "nested.txt" in screen,
                      "narrowed directory root")
        view.send(b"nested")
        view.wait_text("Search: nested")
        view.send(b"\x15")
        view.wait_for(lambda screen: "Search: nested" not in screen and "nested.txt" in screen,
                      "cleared narrowed query")
        before = view.frames
        view.send(b"\r")
        view.wait_for(lambda _: view.frames > before, "handled root Enter")
        assert view.process.poll() is None, "a query edit left second-Enter acceptance active"
        view.quiet()
        view.execute("picker-accept")
        record = json.loads(view.finish())
        assert record["kind"] == "directory", record

    with Picker(binary, [str(fixture), "--query", "alpha", "--types",
                         "file,directory", "--format", "jsonl"], width,
                scratch / "directory-two-enter-with-marks", fixture) as view:
        view.wait_text("alpha.txt")
        view.send(b"\t")
        view.wait_text("1 selected")
        view.send(b"\x15folder")
        view.wait_text("folder")
        view.send(b"\r")
        view.wait_for(lambda screen: "Search: folder" not in screen and "nested.txt" in screen,
                      "narrowed directory root")
        view.send(b"\r")
        records = [json.loads(line) for line in view.finish().splitlines()]
        assert [record["kind"] for record in records] == ["file", "directory"], records
        assert [base64.b64decode(record["path_bytes_base64"]) for record in records] == [
            os.fsencode(fixture / "alpha.txt"), os.fsencode(folder)], records

    with Picker(binary, [str(fixture), "--query", "folder", "--types", "directory"], width,
                scratch / "directory-deselect", fixture) as view:
        view.wait_text("folder")
        view.send(b"\t")
        view.wait_text("1 selected")
        view.execute("picker-review-selection")
        view.wait_text("folder")
        view.send(b"\t")
        view.wait_text("0 selected")
        view.send(b"\x07")
        assert view.finish(status=1) == b""

    with Picker(binary, [str(fixture), "--single", "--query", "folder", "--types",
                         "directory", "--format", "jsonl"], width,
                scratch / "directory-single", fixture) as view:
        view.wait_text("folder")
        view.execute("picker-accept")
        record = json.loads(view.finish())
        assert record["kind"] == "directory", record

    with Picker(binary, [str(fixture), "--single", "--types", "directory",
                         "--format", "jsonl"], width,
                scratch / "directory-root", fixture) as view:
        view.wait_text("Search:")
        view.execute("picker-accept")
        record = json.loads(view.finish())
        assert record["kind"] == "directory", record
        assert base64.b64decode(record["path_bytes_base64"]) == os.fsencode(fixture)


def paths_and_cancel(binary, fixture, width, scratch):
    with Picker(binary, [str(fixture), "--query", "alpha # NEEDLE", "--format", "paths0"],
                width, scratch / "paths", fixture) as view:
        view.wait_text("NEEDLE_TWO")
        view.choose_last("NEEDLE_ONE", copies=2)
        view.send(b"\t")
        view.wait_text("excluded by --types")
        view.quiet()
        view.send(b"\x1b\r")
        view.wait_text("1 selected")
        view.send(b"\r")
        assert view.finish() == os.fsencode(fixture / "alpha.txt") + b"\0"
    with Picker(binary, [str(fixture)], width, scratch / "cancel", fixture) as view:
        view.wait_text("Search:")
        view.send(b"\x07")
        assert view.finish(status=1) == b""


def stale(binary, fixture, width, scratch):
    source = fixture / "alpha.txt"
    original = source.read_bytes()
    try:
        with Picker(binary, [str(fixture), "--query", "alpha # NEEDLE"], width,
                    scratch / "stale", fixture) as view:
            view.wait_text("NEEDLE_TWO")
            view.choose_last("NEEDLE_ONE", copies=2)
            view.send(b"\t")
            view.wait_text("1 selected")
            source.write_bytes(original + b"changed\n")
            view.send(b"\r")
            view.wait_text("file changed")
            view.quiet()
            assert view.process.poll() is None, "validation failure closed the picker"
            view.execute("picker-clear-selection")
            view.wait_text("0 selected")
            view.send(b"\x15beta")
            view.wait_text("beta.txt")
            view.send(b"\r")
            assert view.finish() == b"beta.txt\n"
    finally:
        source.write_bytes(original)


def raw_paths(binary, fixture, width, scratch):
    raw_path = os.fsencode(fixture) + b"/raw-\xff.txt"
    if os.path.isfile(raw_path):
        with Picker(binary, [str(fixture), "--single", "--query", "raw-", "--format", "jsonl"],
                    width, scratch / "raw-json", fixture) as view:
            view.wait_text("RAW_BODY")
            view.send(b"\r")
            record = json.loads(view.finish())
            assert base64.b64decode(record["path_bytes_base64"]) == raw_path
            assert "path" not in record
        with Picker(binary, [str(fixture), "--single", "--query", "raw-", "--format", "paths0"],
                    width, scratch / "raw-paths", fixture) as view:
            view.wait_text("RAW_BODY")
            view.send(b"\r")
            assert view.finish() == raw_path + b"\0"
    with Picker(binary, [str(fixture), "--single", "--query", "control-"],
                width, scratch / "control-text", fixture) as view:
        view.wait_text("CONTROL_BODY")
        view.send(b"\r")
        view.wait_text("control characters")
        view.quiet()
        view.send(b"\x07")
        assert view.finish(status=1) == b""


def shell_and_order(binary, fixture, width, scratch):
    with Picker(binary, [str(fixture), "--single", "--query", "alpha"], width,
                scratch / "substitution", fixture,
                shell='choice=$("$@"); result=$?; printf "%s" "$choice"; exit "$result"') as view:
        view.wait_text("alpha.txt")
        view.quiet()
        view.send(b"\r")
        assert view.finish() == b"alpha.txt"
    with Picker(binary, [str(fixture), "--query", "alpha"], width,
                scratch / "fifo", fixture) as view:
        view.wait_text("alpha.txt")
        view.send(b"\t\x15beta\t\r")
        assert view.finish() == b"alpha.txt\nbeta.txt\n"
    with Picker(binary, [str(fixture), "--query", "missing-result"], width,
                scratch / "startup-cancel", fixture) as view:
        view.send(b"\r\x07")
        assert view.finish(status=1) == b""
    with Picker(binary, [str(fixture), "--single", "--query", "alpha"], width,
                scratch / "write-failure", fixture, shell='"$@" > /dev/full') as view:
        view.wait_text("alpha.txt")
        view.send(b"\r")
        assert view.finish(status=2, diagnostics=True) == b""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/org-view"))
    args = parser.parse_args()
    binary = args.binary.resolve()
    cache = Path.home() / ".cache/org-view/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="pick-cli-", dir=cache) as temporary:
        scratch = Path(temporary)
        fixture = scratch / "fixture"
        fixture.mkdir()
        (fixture / "alpha.txt").write_bytes(b"NEEDLE_ONE\nNEEDLE_TWO\nPREVIEW_ONLY\n")
        (fixture / "beta.txt").write_bytes(b"second file\n")
        (fixture / "folder").mkdir()
        (fixture / "folder" / "nested.txt").write_bytes(b"nested file\n")
        (fixture / "control-\n.txt").write_bytes(b"CONTROL_BODY\n")
        try:
            raw_fd = os.open(os.fsencode(fixture) + b"/raw-\xff.txt",
                             os.O_WRONLY | os.O_CREAT, 0o600)
        except OSError as error:
            if error.errno != errno.EILSEQ:
                raise
            print("pick: filesystem rejects non-UTF-8 names; raw filename PTY cases skipped")
        else:
            try:
                os.write(raw_fd, b"RAW_BODY\n")
            finally:
                os.close(raw_fd)
        for width in (100, 54):
            runs = scratch / str(width)
            for check in (files, row_click, preview_click_and_commands, mixed, directories,
                          paths_and_cancel, stale, raw_paths, shell_and_order):
                check(binary, fixture, width, runs)
            print(f"pick {width}x{HEIGHT}: redirected transport, collection, formats and recovery passed")
        no_tty = subprocess.run([str(binary), "pick", str(fixture)], stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                start_new_session=True, timeout=5)
        assert no_tty.returncode == 2 and not no_tty.stdout and no_tty.stderr, no_tty
        incompatible = subprocess.run(
            [str(binary), "pick", str(fixture), "--format", "paths0", "--types", "location"],
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            start_new_session=True, timeout=5)
        assert incompatible.returncode == 2 and not incompatible.stdout
        assert b"paths0 cannot encode locations" in incompatible.stderr, incompatible
        print("pick: missing controlling terminal exits 2 without result records")


if __name__ == "__main__":
    main()
