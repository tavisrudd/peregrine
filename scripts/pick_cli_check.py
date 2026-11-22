#!/usr/bin/env python3
"""Exercise pere pick with a controlling PTY and separately redirected streams.

Run with Python containing pyte. Results are read only after terminal cleanup;
screen observations use the shared completed-frame observer. The optional
``--compare-startup`` mode compares initial-query admission with interleaved
control, candidate and control-null arms.
"""
from __future__ import annotations

import argparse
import base64
import contextlib
import errno
import fcntl
import hashlib
import itertools
import json
import os
from fixture_cache import arm_environment
from pathlib import Path
import pty
import select
import signal
import statistics
import subprocess
import tempfile
import termios
import time
from wcwidth import wcswidth

from core_event_check import Viewer, HEIGHT, pyte


class Picker(Viewer):
    def __init__(self, binary: Path, arguments: list[str], width: int,
                 root: Path, cwd: Path, *, shell: str | None = None,
                 extra_env: dict[str, str] | None = None):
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
        env.update(extra_env or {})
        env = arm_environment(env)
        command = [str(binary), "pick", *arguments]
        if shell is not None:
            command = ["bash", "--noprofile", "--norc", "-c", shell, "pick-check", *command]
        self.started_ns = time.perf_counter_ns()
        self.process = subprocess.Popen(
            command, stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, cwd=cwd,
            env=env, preexec_fn=attach_terminal, pass_fds=(slave,))
        os.close(slave)
        # The caller's input is deliberately a spent pipe, never key input.
        # The child may already have replaced stdin with its controlling tty.
        with contextlib.suppress(BrokenPipeError):
            self.process.stdin.write(b"not picker candidates\n")
        with contextlib.suppress(BrokenPipeError):
            self.process.stdin.close()
        self.process.stdin = None
        self.screen = pyte.Screen(width, HEIGHT)
        self.stream = pyte.ByteStream(self.screen)
        self.pending = bytearray()
        self.frames = 0
        self.completed_frames = []
        self.completed_ns = []
        self.output = bytearray()

    def _read_frame(self, deadline):
        complete = super()._read_frame(deadline)
        if complete:
            self.completed_frames.append(self.text())
            self.completed_ns.append(time.perf_counter_ns())
        return complete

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
        output = view.finish()
        assert output == b"alpha.txt\nbeta.txt\n", output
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



def resume_location(binary, fixture, width, scratch):
    target = fixture / "resume.txt"
    target.write_text("".join(f"ROW_{line:03d} αβ target\n" for line in range(1, 81)))
    for suffix, column in ((":65", 1), (":65:11", 11)):
        with Picker(binary, [str(fixture), "--query", "resume.txt" + suffix,
                             "--resume", str(target) + suffix, "--format", "jsonl"],
                    width, scratch / ("resume-" + str(column)), fixture) as view:
            # This distant line is not visible without the startup landing.
            view.wait_text("ROW_065")
            view.quiet()
            if column == 11:
                view.send(b"\t")
                view.wait_text("1 selected")
            view.send(b"\r")
            record = json.loads(view.finish())
            assert (record["kind"], record["line"], record["column"]) == (
                "location", 65, column), record
    with Picker(binary, [str(fixture), "--query", "resume.txt:65:11",
                         "--resume", str(target) + ":65:11", "--format", "jsonl"],
                width, scratch / "resume-edited", fixture) as view:
        view.wait_text("ROW_065")
        view.send(b"\x15beta")
        view.wait_text("second file")
        view.send(b"\r")
        record = json.loads(view.finish())
        assert record["kind"] == "file" and record["path"].endswith("/beta.txt"), record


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

    with Picker(binary, [str(fixture), "--query", "folder", "--format", "paths0"], width,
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

    with Picker(binary, [str(fixture), "--single", "--query", "folder", "--format", "jsonl"], width,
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
        # File-only starts with parent directories as context; expose directory
        # targets before testing the excluded focused root.
        view.send(b"\x14")
        view.wait_text("Directories:")
        view.send(b"\x14")
        view.wait_text("Search:")
        view.send(b"\r")
        view.wait_for(lambda screen: "Search: folder" not in screen and "nested.txt" in screen,
                      "narrowed directory root")
        view.send(b"\r")
        view.wait_text("Directory results are excluded")
        view.quiet()
        view.send(b"\x07")
        assert view.finish(status=1) == b""

    with Picker(binary, [str(fixture), "--single", "--query", "folder", "--types",
                         "directory", "--format", "jsonl"], width,
                scratch / "directory-query-cleared-root", fixture) as view:
        view.wait_text("Directories: folder")
        view.send(b"\x14")
        view.wait_text("Search: folder")
        view.send(b"\r")
        view.wait_for(lambda screen: "Directories:" in screen and
                      screen.splitlines()[0].startswith("› "),
                      "narrowed directory root")
        view.send(b"nested")
        view.wait_text("Directories: nested")
        view.send(b"\x15")
        view.wait_for(lambda screen: "Directories: nested" not in screen and
                      screen.splitlines()[0].startswith("› "),
                      "cleared narrowed query")
        view.send(b"\r")
        record = json.loads(view.finish())
        assert record["kind"] == "directory", record

    with Picker(binary, [str(fixture), "--query", "alpha", "--types",
                         "file,directory", "--format", "jsonl"], width,
                scratch / "directory-two-enter-with-marks", fixture) as view:
        view.wait_text("alpha.txt")
        view.send(b"\t")
        view.wait_text("1 selected")
        view.send(b"\x15folder")
        view.wait_for(lambda screen: "Search: folder" in screen and
                      any(row.startswith("›") and "folder/" in row
                          for row in screen.splitlines()),
                      "focused folder for complete query")
        view.send(b"\r")
        view.wait_for(lambda screen: screen.splitlines()[0].startswith("› ") and
                      "nested.txt" in screen and "Search: folder" not in screen,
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
        view.wait_for(lambda screen: "Directories:" in screen and " selected" not in screen,
                      "selection removed")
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
        view.wait_text("Directories:")
        view.send(b"\r")
        record = json.loads(view.finish())
        assert record["kind"] == "directory", record
        assert base64.b64decode(record["path_bytes_base64"]) == os.fsencode(fixture)


def paths_and_cancel(binary, fixture, width, scratch):
    with Picker(binary, [str(fixture), "--query", "alpha # NEEDLE", "--format", "paths0"],
                width, scratch / "paths", fixture) as view:
        view.wait_text("NEEDLE_TWO")
        view.choose_last("NEEDLE_ONE", copies=2)
        view.send(b"\t")
        view.wait_text("This result type is excluded")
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
            view.wait_for(lambda screen: " selected" not in screen, "selection cleared")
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
        view.wait_text("text output rejects path control")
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


def initial_query_startup(binary, fixture, width, scratch):
    root = scratch / "query-root"
    root.mkdir(parents=True)
    for name, body in (("matched-a.txt", "first result\n"),
                       ("matched-b.txt", "second result\n"),
                       ("content.txt", "needle in body\n"),
                       ("unrelated.txt", "not a result\n")):
        (root / name).write_text(body)
    (root / "folder").mkdir()
    matches = scratch / "matches-only"
    matches.mkdir()
    for name in ("matched-a.txt", "matched-b.txt"):
        (matches / name).write_text((root / name).read_text())

    with Picker(binary, [str(matches)], width, scratch / "directory-only", matches) as view:
        view.wait_text("matched-a.txt")
        view.wait_text("matched-b.txt")
        directory_names = [name for name in ("matched-a.txt", "matched-b.txt")
                           if any(name in row and ("├" in row or "└" in row)
                                  for row in view.rows())]
        assert directory_names == ["matched-a.txt", "matched-b.txt"], view.text()
        view.send(b"\x07")
        assert view.finish(status=1) == b""


    with Picker(binary, [str(root), "--query", "matched"], width,
                scratch / "query-start", root) as view:
        view.wait_text("matched-a.txt")
        view.wait_text("first result")
        frames = view.completed_frames
        assert frames, "initial query emitted no completed frame"
        assert "Search: matched" in frames[0], frames[0]
        assert all("Search: matched" in frame for frame in frames), frames
        assert all("unrelated.txt" not in frame for frame in frames), frames
        assert "matched-b.txt" in view.text()
        query_names = [name for name in ("matched-a.txt", "matched-b.txt")
                       if any(name in row and ("├" in row or "└" in row)
                              for row in view.rows())]
        assert query_names == directory_names, (query_names, directory_names, view.text())
        tree_columns = set()
        preview_columns = set()
        for frame in frames:
            rows = frame.splitlines()
            selected_row = next((row for row in rows
                                 if "matched-a.txt" in row and row.lstrip().startswith("›")), None)
            if selected_row is not None:
                tree_columns.add(wcswidth(
                    selected_row[:selected_row.index("matched-a.txt")]))
                preview_body = next((row for row in rows if "first result" in row), None)
                if preview_body is not None:
                    preview_columns.add(wcswidth(
                        preview_body[:preview_body.index("first result")]))
        assert len(tree_columns) == 1, tree_columns
        assert len(preview_columns) == 1, preview_columns
        preview_column = next(iter(preview_columns))
        assert (preview_column > 20) == (width == 100), preview_column
        view.send(b"\x07")
        assert view.finish(status=1) == b""

    with Picker(binary, [str(root), "--query", "matched"], width,
                scratch / "query-early-input", root) as view:
        view.send(b"x")
        view.wait_text("Search: matchedx")
        assert "Search: matched" in view.completed_frames[0], view.completed_frames
        assert "matchedx" in view.text(), view.text()
        view.send(b"\x07")
        assert view.finish(status=1) == b""

    with Picker(binary, [str(root), "--query", "/chosen/g"], width,
                scratch / "query-invalid-recovery", root) as view:
        view.wait_text("Unsupported regex flags: g")
        assert "Search: /chosen/g" in view.text(), view.text()
        assert "matched-a.txt" in view.text(), view.text()
        view.send(b"\x15matched")
        view.wait_text("Search: matched")
        view.wait_text("first result")
        assert "Search: matched" in view.text(), view.text()
        assert "Unsupported regex flags: g" not in view.text(), view.text()
        view.send(b"\x07")
        assert view.finish(status=1) == b""

    with Picker(binary, [str(root), "--query", "no-such-entry"], width,
                scratch / "query-empty", root) as view:
        view.wait_text("0 matches")
        assert "Search: no-such-entry" in view.text()
        assert all("Search: no-such-entry" in frame for frame in view.completed_frames)
        view.send(b"\x07")
        assert view.finish(status=1) == b""

    with Picker(binary, [str(root), "--query", "folder"], width,
                scratch / "query-directory", root) as view:
        view.wait_text("folder/")
        assert "Search: folder" in view.completed_frames[0]
        assert all("unrelated.txt" not in frame for frame in view.completed_frames)
        view.send(b"\x07")
        assert view.finish(status=1) == b""

    with Picker(binary, [str(root), "--query", "# needle"], width,
                scratch / "query-content", root) as view:
        view.wait_text("content.txt")
        view.wait_text("needle in body")
        assert "Search: # needle" in view.completed_frames[0]
        assert all("Search: # needle" in frame for frame in view.completed_frames)
        view.send(b"\x07")
        assert view.finish(status=1) == b""


def startup_measure_run(binary, root, width, scratch, query, count):
    marker = "PERE_STARTUP_BODY_000"
    with Picker(binary, [str(root), "--query", query], width, scratch, root) as view:
        view.wait_for(
            lambda screen: f"{count} matches" in screen and marker in screen,
            f"{count} startup matches and initial preview",
        )
        frames = view.completed_frames
        times = view.completed_ns
        query_frames = [index for index, frame in enumerate(frames)
                        if f"Search: {query}" in frame]
        listing_frames = [index for index, frame in enumerate(frames)
                          if f"{count} matches" in frame]
        preview_frames = [index for index, frame in enumerate(frames) if marker in frame]
        assert query_frames and listing_frames and preview_frames, view.text()
        final_text = view.text()
        selected_columns = set()
        preview_columns = set()
        geometry_states = []
        for frame in frames:
            lines = frame.splitlines()
            selected = next((line for line in lines
                             if line.lstrip().startswith("›") and "file-000" in line), None)
            selected_column = None
            if selected is not None:
                selected_column = wcswidth(selected[:selected.index("file-000")])
                selected_columns.add(selected_column)
            body = next((line for line in lines if marker in line), None)
            preview_column = None
            if body is not None:
                preview_column = wcswidth(body[:body.index(marker)])
                preview_columns.add(preview_column)
            geometry_states.append((selected_column, preview_column))
        completed = len(frames)
        distinct_positions = list(dict.fromkeys(geometry_states))
        position_transitions = [
            {"frame": index, "from": geometry_states[index - 1], "to": geometry_states[index]}
            for index in range(1, completed)
            if geometry_states[index - 1] != geometry_states[index]
        ]
        result = {
            "first_frame_ms": (times[0] - view.started_ns) / 1e6,
            "query_frame_ms": (times[query_frames[0]] - view.started_ns) / 1e6,
            "listing_ready_ms": (times[listing_frames[0]] - view.started_ns) / 1e6,
            "preview_ready_ms": (times[preview_frames[0]] - view.started_ns) / 1e6,
            "completed_frames": completed,
            "blank_query_frames": sum(f"Search: {query}" not in frame for frame in frames),
            "pre_listing_frames": sum(index < listing_frames[0]
                                      for index in range(completed)),
            "pre_preview_frames": sum(index < preview_frames[0]
                                      for index in range(completed)),
            "selected_columns": sorted(selected_columns),
            "preview_columns": sorted(preview_columns),
            "position_states": distinct_positions,
            "position_transitions": position_transitions,
            "position_transition_count": len(position_transitions),
            "final_screen_sha256": hashlib.sha256(final_text.encode("utf-8")).hexdigest(),
        }
        view.send(b"\x07")
        assert view.finish(status=1) == b""
        return result


def startup_comparison(control, candidate, rounds, query, widths):
    cache = Path.home() / ".cache/peregrine/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="pick-startup-", dir=cache) as temporary:
        scratch = Path(temporary)
        fixture = scratch / "fixture"
        fixture.mkdir()
        count = 64
        for index in range(count):
            name = f"file-{index:03}.txt"
            (fixture / name).write_text(f"PERE_STARTUP_BODY_{index:03}\n" + "body\n" * 8)
        orders = tuple(itertools.permutations(("control", "candidate", "control-null")))
        binaries = {"control": control, "candidate": candidate, "control-null": control}
        all_results = {}
        failures = []
        for width in widths:
            # Discard one warm-up per arm before the interleaved observations.
            for arm, binary in binaries.items():
                startup_measure_run(binary, fixture, width,
                                    scratch / f"{width}x{HEIGHT}" / "warmup" / arm,
                                    query, count)
            by_arm = {arm: [] for arm in binaries}
            parity = {arm: [] for arm in binaries}
            for round_index in range(rounds):
                for arm in orders[round_index % len(orders)]:
                    run_scratch = scratch / f"{width}x{HEIGHT}" / f"round-{round_index}" / arm
                    try:
                        row = startup_measure_run(
                            binaries[arm], fixture, width, run_scratch, query, count)
                        by_arm[arm].append(row)
                        parity[arm].append(row["final_screen_sha256"])
                    except (OSError, AssertionError, RuntimeError, TimeoutError) as error:
                        failures.append({"width": width, "round": round_index,
                                         "arm": arm, "error": str(error)})
            comparison = {}
            if not failures:
                for metric in ("first_frame_ms", "query_frame_ms", "listing_ready_ms",
                               "preview_ready_ms", "blank_query_frames", "pre_listing_frames",
                               "pre_preview_frames", "completed_frames",
                               "position_transition_count"):
                    a = [row[metric] for row in by_arm["control"]]
                    b = [row[metric] for row in by_arm["candidate"]]
                    null = [row[metric] for row in by_arm["control-null"]]
                    med_a = statistics.median(a)
                    med_b = statistics.median(b)
                    med_null = statistics.median(null)
                    comparison[metric] = {
                        "control_median": med_a,
                        "candidate_median": med_b,
                        "candidate_over_control": med_b / med_a if med_a else None,
                        "control_null_median": med_null,
                        "null_over_control": med_null / med_a if med_a else None,
                    }
            all_results[f"{width}x{HEIGHT}"] = {
                "complete": not failures and all(len(rows) == rounds for rows in by_arm.values()),
                "comparison": comparison,
                "arms": by_arm,
                "final_screen_parity": len(set(hash_value for values in parity.values()
                                                for hash_value in values)) == 1,
            }
        print(json.dumps({"query": query, "matches": count, "rounds": rounds,
                          "failure_count": len(failures), "failures": failures,
                          "sizes": all_results}, indent=2, sort_keys=True))
        if failures or any(not result["complete"] or not result["final_screen_parity"]
                           for result in all_results.values()):
            raise SystemExit(1)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/pere"))
    parser.add_argument("--compare-startup", nargs=2, type=Path, metavar=("CONTROL", "CANDIDATE"),
                        help="measure pere pick --query startup against a retained control")
    parser.add_argument("--rounds", type=int, default=6)
    parser.add_argument("--query", default="file-", help="query used by --compare-startup")
    parser.add_argument("--sizes", default="100,54", help="comma-separated widths for startup comparison")
    args = parser.parse_args()
    if args.compare_startup:
        if args.rounds < 6 or args.rounds % 6:
            parser.error("--rounds must be a positive multiple of 6 for balanced startup comparisons")
        try:
            widths = tuple(int(width) for width in args.sizes.split(","))
        except ValueError:
            parser.error("--sizes must be comma-separated terminal widths")
        if not widths or any(width < 40 for width in widths):
            parser.error("--sizes must contain widths of at least 40 columns")
        startup_comparison(args.compare_startup[0].resolve(), args.compare_startup[1].resolve(),
                           args.rounds, args.query, widths)
        return
    binary = args.binary.resolve()
    cache = Path.home() / ".cache/peregrine/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="pick-cli-", dir=cache) as temporary:
        # Match the physical cwd spelling used by the picker through cache symlinks.
        scratch = Path(temporary).resolve()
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
                          paths_and_cancel, stale, raw_paths, shell_and_order,
                          initial_query_startup, resume_location):
                check(binary, fixture, width, runs)
            print(f"pick {width}x{HEIGHT}: redirected transport, collection, formats and recovery passed")
        no_tty = subprocess.run([str(binary), "pick", str(fixture)], stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                start_new_session=True, timeout=5, env=arm_environment(os.environ))
        assert no_tty.returncode == 2 and not no_tty.stdout and no_tty.stderr, no_tty
        incompatible = subprocess.run(
            [str(binary), "pick", str(fixture), "--format", "paths0", "--types", "location"],
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            start_new_session=True, timeout=5, env=arm_environment(os.environ))
        assert incompatible.returncode == 2 and not incompatible.stdout
        assert b"paths0 cannot encode locations" in incompatible.stderr, incompatible
        print("pick: missing controlling terminal exits 2 without result records")


if __name__ == "__main__":
    main()
