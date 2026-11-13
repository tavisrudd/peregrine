#!/usr/bin/env python3
"""Exercise the test-only command registrar through a private tmux terminal.

Build the command guest and ext test executable first. Timing output requires
the supervisor's measure/GO window; ordinary mode checks frames and screenshots.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import shlex
import signal
import statistics
import itertools
import subprocess
import time

import frame_check as frames

ROOT = Path(__file__).resolve().parents[1]
DRIVER = "tui::tests::loop_harness::guest_command_terminal_driver"


def run_width(args, width):
    root = args.scratch / str(width)
    root.mkdir(parents=True, exist_ok=True)
    document = root / "commands.org"
    document.write_text("* Commands\n" + "".join(f"ROW-{i:04d} word\n\n" for i in range(240))
                        + "** Child\nchild body\n")
    for directory in ("config", "state", "bin"):
        (root / directory).mkdir(exist_ok=True)
    for name in ("xdg-open", "emacsclient"):
        stub = root / "bin" / name
        stub.write_text("#!/bin/sh\nprintf '%s\\n' \"$*\" >> " + shlex.quote(str(root / "open.log")) + "\n")
        stub.chmod(0o755)
    raw_path = root / "terminal.raw"
    raw_path.write_bytes(b"")
    socket = f"pere-codex-1-c1113-{os.getpid()}-{width}"
    tmux = ["tmux", "-L", socket, "-f", "/dev/null"]

    def tm(*command):
        return subprocess.check_output([*tmux, *command], text=True).strip()

    def decoded():
        raw = raw_path.read_bytes()
        begin = raw.find(frames.FRAME_BEGIN)
        if begin < 0:
            return [], frames.Report(str(width))
        raw = raw[begin:]
        report = frames.Report(str(width))
        captured = frames.Capture(raw, [(len(raw), time.monotonic())], [])
        return frames.frames(captured, width, 30, report, snapshot_cells=True), report

    def wait(predicate, description):
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            shown, report = decoded()
            if shown and predicate(shown):
                if report.findings:
                    raise AssertionError(report.findings)
                return shown[-1]
            time.sleep(0.01)
        raise AssertionError(f"{width}: {description}\n" + tm("capture-pane", "-p", "-t", pane))

    def send(*keys):
        tm("send-keys", "-t", pane, *keys)

    def point(frame):
        frames.place_body(frame)
        first, last = frames.layout(frame)
        rows = frames.current_rows(frame, first, last)
        return frame.rows[rows[0]] if len(rows) == 1 else ""

    observations = {}

    def move(key, name):
        send("g", "s")
        wait(lambda shown: "Commands" in point(shown[-1]), "buffer-start frame")
        before = len(decoded()[0])
        injected = time.monotonic_ns()
        send(key)
        frame = wait(lambda shown: len(shown) > before
                     and "ROW-0000" in point(shown[-1])
                     and f"Command {name}: effects applied" in "\n".join(shown[-1].rows),
                     f"{name} effect frame")
        observations.setdefault(name, []).append(time.monotonic_ns() - injected)
        return frame

    pane = None
    pid = None
    try:
        pane = tm("new-session", "-d", "-s", "check", "-x", str(width), "-y", "30", "-P", "-F", "#{pane_id}")
        pid = int(tm("display-message", "-p", "-t", pane, "#{pane_pid}"))
        tm("set-option", "-t", "check", "remain-on-exit", "on")
        tm("pipe-pane", "-o", "-t", pane, "cat > " + shlex.quote(str(raw_path)))
        environment = {
            "TMPDIR": str(root),
            "XDG_CONFIG_HOME": str(root / "config"), "XDG_STATE_HOME": str(root / "state"),
            "PATH": str(root / "bin") + ":" + os.environ["PATH"],
            "PERE_FACES": "", "PERE_COMMAND_DOCUMENT": str(document),
            "PERE_COMMAND_COMPONENT": str(args.component), "TERM": "xterm-256color",
        }
        command = ["env", *(f"{key}={value}" for key, value in environment.items()),
                   "choom", "-n", "1000", "--", "taskset", "-c", str(args.cpu),
                   str(args.test_binary), "--ignored", "--exact", DRIVER,
                   "--nocapture", "--test-threads=1"]
        # The Nix PATH can exceed the terminal's canonical input line limit.
        # Keep the injected shell line short; argv lives in a private launcher.
        launcher = root / "launch.sh"
        launcher.write_text("#!/bin/sh\nexec " + shlex.join(command) + "\n")
        launcher.chmod(0o755)
        tm("send-keys", "-t", pane, "-l", "exec " + shlex.quote(str(launcher)))
        send("Enter")
        wait(lambda shown: "Commands" in "\n".join(shown[-1].rows), "initial frame")
        # Ordinary current-line highlighting activates on the first movement.
        send("Down")
        wait(lambda shown: "ROW-0000" in point(shown[-1]), "initial cursor movement")
        roles = [("F5", "next-word-line"), ("F8", "native-next-word-line"),
                 ("F10", "native-null-next-word-line")]
        orders = list(itertools.permutations(roles))
        for iteration in range(args.samples):
            observed = [move(*role) for role in orders[iteration % len(orders)]]
            if len({point(frame) for frame in observed}) != 1:
                raise AssertionError("guest/native terminal point differs")
        send("g", "s")
        wait(lambda shown: "Commands" in point(shown[-1]), "burst origin")
        send("F5", "F5", "F5")
        wait(lambda shown: "ROW-0002" in point(shown[-1]), "three ordered repeats")
        send("F6")
        wait(lambda shown: "Command fold-depth: effects applied" in "\n".join(shown[-1].rows), "guest folds")
        send("F9")
        wait(lambda shown: "Command native-fold-depth: effects applied" in "\n".join(shown[-1].rows), "native folds")
        send("F7")
        wait(lambda shown: "deadline" in "\n".join(shown[-1].rows), "runaway deadline")
        # An interposed native command cancels another runaway and remains
        # usable while guest work is outstanding.
        send("F7", "Down")
        move("F5", "next-word-line")
        subprocess.run([str(ROOT / "scripts/pane-shot"), socket, pane,
                        str(root / "screen.png")], check=True)
        # Dump the actual interaction statistics, including the qualified guest.
        send("M-x")
        tm("send-keys", "-t", pane, "-l", "interaction-stats-dump")
        send("Enter")
        # The committed JSON is the dump completion authority; its transient
        # echo need not be the last captured frame.
        dump = None
        until = time.monotonic() + 30
        while time.monotonic() < until:
            dumps = list((root / "state").rglob("interaction-stats-*.json"))
            if len(dumps) == 1:
                try:
                    dump = json.loads(dumps[0].read_text())
                except (OSError, json.JSONDecodeError):
                    pass
                else:
                    break
            time.sleep(0.01)
        if dump is None or "spin" not in json.dumps(dump):
            raise AssertionError("runaway command absent from interaction statistics")
        # Inspect the diagnostic buffer through its ordinary named command.
        send("M-x")
        tm("send-keys", "-t", pane, "-l", "messages")
        send("Enter")
        wait(lambda shown: "*log*" in "\n".join(shown[-1].rows), "message log")
        send("C-s")
        tm("send-keys", "-t", pane, "-l", "ext/spin")
        send("Enter")
        wait(lambda shown: "ext/spin" in "\n".join(shown[-1].rows), "qualified fault log")
        send("M--")
        proof = None
        until = time.monotonic() + 10
        while time.monotonic() < until:
            match = re.search(rb"EXTENSION_PROOF (\[[^\r\n]*\])", raw_path.read_bytes())
            if match:
                proof = json.loads(match[1])
                break
            time.sleep(0.01)
        if proof is None:
            raise AssertionError("terminal driver did not export its bounded samples")
        shown, report = decoded()
        evidence = [frame for frame in shown
                    if frame.rows[-1].startswith("Command next-word-line: effects applied")
                    and any("ROW-" in row for row in frame.rows[:-2])]
        if not evidence:
            raise AssertionError("no guest effect frame was checked")
        for frame in evidence:
            frames.place_body(frame)
            first, last = frames.layout(frame)
            current = frames.current_rows(frame, first, last)
            if len(current) != 1:
                report.add(frame, "current line", str(current))
            numbers = [int(match[1]) for row in frame.rows[first:last]
                       if (match := re.search(r"ROW-(\d{4})", row))]
            if numbers and numbers != list(range(numbers[0], numbers[0] + len(numbers))):
                report.add(frame, "mixed source rows", str(numbers))
        if report.findings:
            raise AssertionError(report.findings)
        faults = [sample for sample in proof if sample["command"] == "spin"]
        if len(faults) != 1:
            raise AssertionError("expected one observed runaway stop")
        if args.measure and faults[0]["stop_overrun_ns"] > 2_000_000:
            raise AssertionError(f"runaway exceeded two ticks: {faults}")
        result = {"width": width, "frame_check": "pass", "guest_effect_frames": len(evidence)}
        commands = {record["event_id"]: record["name"]
                    for record in dump["retained_event_contexts"]["records"]
                    if record["type"] == "command" and record["namespace"] == ["ext"]}
        completed = {}
        for _, name in roles:
            completed[name] = [sample["completed_result_us"] for sample in dump["recent_samples"]
                               if commands.get(sample["event_id"]) == name
                               and sample["completed_result_us"] is not None][:args.samples]
            if len(completed[name]) != args.samples:
                raise AssertionError(f"missing completed-frame samples for {name}")
        result["completed_frame_samples"] = {name: len(values) for name, values in completed.items()}
        if args.measure:
            for _, name in roles:
                samples = [sample["adoption_ns"] for sample in proof
                           if sample["command"] == name and sample["adoption_ns"] is not None][:args.samples]
                result[name] = {"samples": len(samples), "median_ns": statistics.median(samples),
                                "p95_ns": sorted(samples)[int(0.95 * (len(samples) - 1))],
                                "injection_to_observed_frame_median_ns": statistics.median(observations[name][:args.samples])}
            for _, name in roles:
                flush = completed[name]
                result[name]["ingress_to_flush_median_us"] = statistics.median(flush)
                result[name]["ingress_to_flush_p95_us"] = sorted(flush)[int(0.95 * (len(flush) - 1))]
            result["runaway"] = faults[0]
            result["native_null_ratio"] = (result["native-null-next-word-line"]["median_ns"]
                                           / result["native-next-word-line"]["median_ns"])
        (root / "result.json").write_text(json.dumps(result, indent=2) + "\n")
        print(json.dumps(result))
    finally:
        subprocess.run([*tmux, "kill-server"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if pid is not None:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--test-binary", required=True, type=Path)
    parser.add_argument("--component", required=True, type=Path)
    parser.add_argument("--scratch", required=True, type=Path)
    parser.add_argument("--samples", type=int, default=6)
    parser.add_argument("--cpu", type=int, default=17)
    parser.add_argument("--measure", action="store_true")
    args = parser.parse_args()
    args.test_binary = args.test_binary.resolve()
    args.component = args.component.resolve()
    args.scratch = args.scratch.resolve()
    if args.samples <= 0 or args.samples % 6:
        parser.error("--samples must complete whole six-order cycles")
    for width in (100, 54):
        run_width(args, width)


if __name__ == "__main__":
    main()
