#!/usr/bin/env python3
"""Check socket-resource startup and refresh on completed terminal frames."""
import argparse
import json
from pathlib import Path
import socket
import tempfile
import time

from core_event_check import Viewer


class StartupViewer(Viewer):
    def _read_frame(self, deadline: float) -> bool:
        complete = super()._read_frame(deadline)
        if complete:
            assert "*frontend*" not in self.text(), self.text()
            assert "(Fundamental)" not in self.text(), self.text()
        return complete


class Provider:
    def __init__(self, target=None):
        self.peer, self.child = socket.socketpair()
        self.peer.settimeout(12)
        self.reader = self.peer.makefile("rb")
        self.uri = "test:initial.org"
        self.cancellations = []
        self.target = target or {}
        self.pending_output = None
        self.pending_input = bytearray()

    def send(self, message):
        data = json.dumps({"jsonrpc": "2.0", **message}).encode() + b"\n"
        if self.pending_output is not None:
            self.pending_output.extend(data)
        else:
            self.peer.sendall(data)

    def nonblocking(self):
        self.pending_output = bytearray()
        self.peer.setblocking(False)

    def flush_pending(self):
        if self.pending_output:
            sent = self.peer.send(self.pending_output)
            del self.pending_output[:sent]

    def dispatch(self, message):
        if message.get("method") == "fs.resolve":
            self.send({"id": message["id"], "result": {"uri": self.uri, "target": self.target}})
            return True
        if message.get("method") == "request.cancel":
            self.cancellations.append(message["params"]["id"])
            return True
        return False

    def receive_ready(self):
        chunk = self.peer.recv(1 << 20)
        if not chunk:
            raise EOFError("frame capture controller EOF")
        self.pending_input.extend(chunk)
        messages = []
        while b"\n" in self.pending_input:
            line, _, remainder = self.pending_input.partition(b"\n")
            self.pending_input[:] = remainder
            message = json.loads(line)
            if not self.dispatch(message):
                messages.append(message)
        return messages

    def initialize(self, owns_pty_input=False):
        self.send({"id": "controller:init", "method": "session.initialize", "params": {
            "version": 1, "providers": [{"id": "test", "schemes": ["test"],
                "scopes": ["test:"], "capabilities": ["read", "resolve"]}],
            "limits": {"record_bytes": 2097152, "pending_requests": 32},
            "owns_pty_input": owns_pty_input}})

    def receive(self, predicate):
        while True:
            line = self.reader.readline()
            assert line, "viewer disconnected before expected reply"
            message = json.loads(line)
            if self.dispatch(message):
                continue
            if predicate(message):
                return message
            raise AssertionError(f"unexpected message: {message}")

    def read_result(self, request, mime, *, revision="v1", text=None,
                    name="STARTUP_RESOURCE"):
        if text is None:
            text = ("fn startup_marker() {}\n" if mime == "text/x-rust"
                    else "* Startup\nSTARTUP_BODY\n" if mime == "text/org"
                    else "# Startup\nSTARTUP_BODY\n")
        self.send({"id": request["id"], "result": {"uri": self.uri,
            "canonical_uri": self.uri, "revision": revision, "text": text,
            "name": name, "mime": mime}})

    def close(self):
        self.reader.close()
        self.peer.close()
        self.child.close()


def wait_exit(view, success, needle=None, timeout=4):
    deadline = time.monotonic() + timeout
    while view.process.poll() is None and time.monotonic() < deadline:
        view._read_frame(min(deadline, time.monotonic() + .1))
    assert view.process.poll() is not None, "startup did not terminate"
    # Reap all frames and diagnostics already written before terminal teardown.
    while view._read_frame(time.monotonic() + .5):
        pass
    assert (view.process.returncode == 0) == success, view.pending.decode(errors="replace")
    if needle:
        assert needle.encode() in view.pending, view.pending.decode(errors="replace")


def exercise(binary, root, width, case, mime="text/org"):
    root.mkdir()
    provider = Provider({"heading": "Missing startup heading"} if case == "landing-error" else None)
    try:
        with StartupViewer(binary, [], width, root,
                           arguments=["--frontend-fd", str(provider.child.fileno()), provider.uri],
                           pass_fds=(provider.child.fileno(),)) as view:
            provider.child.close()
            if case == "timeout":
                wait_exit(view, False, "provider initialization timed out", timeout=12)
            elif case == "disconnect-before-init":
                provider.reader.close()
                provider.peer.close()
                wait_exit(view, False, "controller disconnected during startup")
            elif case == "quit-before-init":
                view.send(b"q")
                wait_exit(view, True)
            elif case == "shutdown-before-init":
                provider.send({"id": "controller:shutdown", "method": "session.shutdown", "params": {}})
                reply = provider.receive(lambda message: message.get("id") == "controller:shutdown")
                # The protocol requires initialization before control commands.
                assert "error" in reply, reply
                view.send(b"q")
                wait_exit(view, True)
            else:
                if case == "delayed":
                    assert not view._read_frame(time.monotonic() + .15)
                    assert view.frames == 0
                provider.initialize()
                initialized = provider.receive(lambda message: message.get("id") == "controller:init")
                assert "result" in initialized, initialized
                assert initialized["result"]["busy"] is True
                read = provider.receive(lambda message: message.get("method") == "fs.read")
                if case == "read-timeout":
                    wait_exit(view, False, "timed out", timeout=12)
                elif case == "read-disconnect":
                    provider.reader.close()
                    provider.peer.close()
                    wait_exit(view, False, "controller disconnected during startup")
                elif case == "landing-error":
                    provider.read_result(read, mime)
                    wait_exit(view, False, "Missing startup heading")
                elif case == "shutdown":
                    provider.send({"id": "controller:shutdown", "method": "session.shutdown", "params": {}})
                    reply = provider.receive(lambda message: message.get("id") == "controller:shutdown")
                    assert reply["result"]["status"] == "shutdown"
                    provider.reader.close()
                    provider.peer.close()
                    wait_exit(view, True)
                elif case == "read-error":
                    provider.send({"id": read["id"], "error": {"code": -32000,
                        "message": "initial read denied"}})
                    wait_exit(view, False, "initial read denied")
                else:
                    if case == "delayed":
                        assert not view._read_frame(time.monotonic() + .15)
                        assert view.frames == 0
                        provider.send({"id": "controller:pending", "method": "session.snapshot", "params": {}})
                        pending = provider.receive(lambda message: message.get("id") == "controller:pending")
                        assert pending["result"]["busy"] is True
                        view.send(b"\x1bx")
                    provider.read_result(read, mime)
                    view.wait_text("STARTUP_RESOURCE")
                    assert view.frames > 0
                    if case == "delayed":
                        view.wait_text("M-x:")
                        view.send(b"\x07")
                    view.wait_text("startup_marker" if mime == "text/x-rust" else "STARTUP_BODY")
                    provider.send({"id": "controller:ready", "method": "session.snapshot", "params": {}})
                    ready = provider.receive(lambda message: message.get("id") == "controller:ready")
                    assert ready["result"]["busy"] is False
                    view.send(b"\x1b-")
                    wait_exit(view, True)
            print(f"frontend startup {width} {case} {mime}: passed ({view.frames} frames)")
    finally:
        provider.close()


def exercise_refresh(binary, root, width):
    """An originless host keeps working after explicit runtime replacement."""
    root.mkdir()
    provider = Provider()
    try:
        with StartupViewer(binary, [], width, root,
                           arguments=["--frontend-fd", str(provider.child.fileno()), provider.uri],
                           pass_fds=(provider.child.fileno(),)) as view:
            provider.child.close()
            provider.initialize()
            provider.receive(lambda message: message.get("id") == "controller:init")
            read = provider.receive(lambda message: message.get("method") == "fs.read")
            provider.read_result(read, "text/markdown")
            view.wait_text("STARTUP_BODY")
            view.execute("reload-buffer")
            read = provider.receive(lambda message: message.get("method") == "fs.read")
            provider.read_result(read, "text/markdown", revision="v2",
                                 text="# Reloaded\nEXPLICIT_V2\n")
            view.wait_text("EXPLICIT_V2")
            provider.send({"method": "fs.changed", "params": {"uri": provider.uri,
                                                               "revision": "v3"}})
            read = provider.receive(lambda message: message.get("method") == "fs.read")
            provider.read_result(read, "text/markdown", revision="v3",
                                 text="# Watched\nWATCHED_V3 `literal`\n")
            view.wait_text("WATCHED_V3")
            assert "EXPLICIT_V2" not in view.text(), view.text()
            assert "requires explicit source origins" not in view.text(), view.text()
            provider.send({"id": "controller:ready", "method": "session.snapshot", "params": {}})
            ready = provider.receive(lambda message: message.get("id") == "controller:ready")
            assert ready["result"]["busy"] is False, ready
            view.send(b"\x1b-")
            wait_exit(view, True)
            print(f"frontend refresh {width}: v1/open, v2/reload, v3/watch passed")
    finally:
        provider.close()


def exercise_barrier(binary, root, width):
    """Exercise unread input, cancellation and no-op on the real loop."""
    root.mkdir()
    provider = Provider()
    try:
        with StartupViewer(binary, [], width, root,
                           arguments=["--frontend-fd", str(provider.child.fileno()), provider.uri],
                           pass_fds=(provider.child.fileno(),)) as view:
            provider.child.close()
            provider.initialize(owns_pty_input=True)
            initialized = provider.receive(lambda message: message.get("id") == "controller:init")["result"]
            assert "frame-barrier" in initialized["capabilities"]
            read = provider.receive(lambda message: message.get("method") == "fs.read")
            params = {"session": initialized["session"], "connection": initialized["connection"],
                      "frame": initialized["frames"][0]["id"],
                      "input": {"epoch": initialized["input_epoch"], "through_byte": "6"},
                      "timeout_ms": 10000, "geometry": {"columns": width, "rows": 30}}
            view.send(b"\x1b[B\x1b[B")
            provider.send({"id": "controller:held", "method": "ui.frame_barrier", "params": params})
            provider.send({"id": "controller:held-probe", "method": "session.snapshot", "params": {}})
            provider.receive(lambda message: message.get("id") == "controller:held-probe")
            provider.read_result(read, "text/org", text="* Startup\nSTARTUP_BODY\nline 2\nline 3\nline 4\n")
            view.wait_text("STARTUP_BODY")
            held = provider.receive(lambda message: message.get("id") == "controller:held")["result"]["barrier"]
            assert held["through_byte"] == held["admitted_through_byte"] == "6"
            params["input"]["through_byte"] = "7"
            provider.send({"id": "controller:unread", "method": "ui.frame_barrier", "params": params})
            provider.send({"id": "controller:probe", "method": "session.snapshot", "params": {}})
            provider.receive(lambda message: message.get("id") == "controller:probe")
            view.send(b"\x00")
            done = provider.receive(lambda message: message.get("id") == "controller:unread")["result"]["barrier"]
            assert done["through_byte"] == done["admitted_through_byte"] == "7"
            assert done["image"] == "retained"

            view.send(b"\x00\x00")
            params["input"]["through_byte"] = "9"
            provider.send({"id": "controller:newer", "method": "ui.frame_barrier", "params": params})
            provider.receive(lambda message: message.get("id") == "controller:newer")
            params["input"]["through_byte"] = "8"
            provider.send({"id": "controller:old-prefix", "method": "ui.frame_barrier", "params": params})
            old = provider.receive(lambda message: message.get("id") == "controller:old-prefix")
            assert "superseded" in old["error"]["message"]

            params["input"]["through_byte"] = "10"
            provider.send({"id": "controller:cancelled", "method": "ui.frame_barrier", "params": params})
            provider.send({"id": "controller:busy", "method": "ui.frame_barrier", "params": params})
            busy = provider.receive(lambda message: message.get("id") == "controller:busy")
            assert "busy" in busy["error"]["message"]
            provider.send({"id": "controller:cancel", "method": "request.cancel",
                           "params": {"id": "controller:cancelled"}})
            cancelled = provider.receive(lambda message: message.get("id") == "controller:cancelled")
            assert "cancelled" in cancelled["error"]["message"]
            provider.receive(lambda message: message.get("id") == "controller:cancel")
            params["session"] = "stale-session"
            provider.send({"id": "controller:stale", "method": "ui.frame_barrier", "params": params})
            stale = provider.receive(lambda message: message.get("id") == "controller:stale")
            assert "stale-owner" in stale["error"]["message"]
            params["session"] = initialized["session"]
            params["input"]["epoch"] = "stale-epoch"
            provider.send({"id": "controller:stale-epoch", "method": "ui.frame_barrier", "params": params})
            stale_epoch = provider.receive(lambda message: message.get("id") == "controller:stale-epoch")
            assert "stale-owner" in stale_epoch["error"]["message"]
            params["input"]["epoch"] = initialized["input_epoch"]
            params["timeout_ms"] = 1
            provider.send({"id": "controller:timeout", "method": "ui.frame_barrier", "params": params})
            timed_out = provider.receive(lambda message: message.get("id") == "controller:timeout")
            assert "timeout" in timed_out["error"]["message"]
            params["timeout_ms"] = 10000
            provider.send({"id": "controller:disconnect", "method": "ui.frame_barrier", "params": params})
            provider.send({"id": "controller:disconnect-probe", "method": "session.snapshot", "params": {}})
            provider.receive(lambda message: message.get("id") == "controller:disconnect-probe")
            provider.reader.close()
            provider.peer.close()
            view.send(b"\x1b-")
            wait_exit(view, True)
    finally:
        provider.close()


def exercise_capture(binary, root, width):
    """Keep raw-key ordering and certified receipts on the real capture path."""
    import frame_check as observer

    root.mkdir()
    document = root / "capture.org"
    document.write_text("* Capture\n" + "".join(f"Line {n}\n" for n in range(40)))
    runs = [(('held-down', 'held-up'), 1, 0), ('held-down', 1, 0), ('', 1, 0)]
    captured = observer.capture(binary, document, width, 30, runs)
    down, up = observer.KEYS['held-down'], observer.KEYS['held-up']
    assert captured.input_raw == down + up + down
    assert [item['through_byte'] for item in captured.barriers] == [
        '0', str(len(down) + len(up)), str(2 * len(down) + len(up)),
        str(2 * len(down) + len(up))]
    assert all(item['through_byte'] == item['admitted_through_byte']
               for item in captured.barriers)
    assert captured.barriers[-1]['image'] == 'retained'
    assert captured.barriers[-1]['presentation_serial'] == captured.barriers[-2]['presentation_serial']
    assert all(captured.raw[:int(item['output_through_byte'])].endswith(observer.FRAME_END)
               for item in captured.barriers)

    # The full-frame entry provider owns the accepted image after M-z.
    from zoxide_check import fixture as zoxide_fixture
    start, _, _, environment, _ = zoxide_fixture(root / "zoxide")
    menu = observer.capture(binary, start, width, 30, [("\x1bz", 1, 0)],
                            env_override=environment)
    report = observer.Report("zoxide barrier")
    shown = observer.frames(menu, width, 30, report)
    assert menu.input_raw == b"\x1bz"
    assert menu.barriers[-1]['admitted_through_byte'] == '2'
    assert "Zoxide:" in "\n".join(observer.checkpoint_frame(menu, shown).rows)
    assert not report.findings, report.findings

    palette = observer.capture(binary, document, width, 30, [("\x1bx", 1, 0)])
    report = observer.Report("command palette barrier")
    shown = observer.frames(palette, width, 30, report)
    assert palette.input_raw == b"\x1bx"
    assert palette.barriers[-1]['admitted_through_byte'] == '2'
    assert "M-x:" in "\n".join(observer.checkpoint_frame(palette, shown).rows)
    assert not report.findings, report.findings


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/pere"))
    parser.add_argument("--refresh-only", action="store_true")
    args = parser.parse_args()
    cache = Path.home() / ".cache/peregrine/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="frontend-startup-", dir=cache) as temporary:
        root = Path(temporary)
        for width in (100, 54):
            exercise_refresh(args.binary.resolve(), root / f"{width}-refresh", width)
            if args.refresh_only:
                continue
            exercise_barrier(args.binary.resolve(), root / f"{width}-barrier", width)
            exercise_capture(args.binary.resolve(), root / f"{width}-capture", width)
            for mime in ("text/org", "text/markdown", "text/x-rust"):
                for case in ("immediate", "delayed"):
                    exercise(args.binary.resolve(), root / f"{width}-{mime.rsplit('/', 1)[1]}-{case}",
                             width, case, mime)
            for case in ("disconnect-before-init", "quit-before-init", "read-error", "shutdown",
                         "shutdown-before-init", "read-disconnect", "landing-error"):
                exercise(args.binary.resolve(), root / f"{width}-{case}", width, case)
        if args.refresh_only:
            return
        exercise(args.binary.resolve(), root / "timeout", 54, "timeout")
        exercise(args.binary.resolve(), root / "read-timeout", 54, "read-timeout")


if __name__ == "__main__":
    main()
