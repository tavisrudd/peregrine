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

    def send(self, message):
        self.peer.sendall(json.dumps({"jsonrpc": "2.0", **message}).encode() + b"\n")

    def initialize(self):
        self.send({"id": "controller:init", "method": "session.initialize", "params": {
            "version": 1, "providers": [{"id": "test", "schemes": ["test"],
                "scopes": ["test:"], "capabilities": ["read", "resolve"]}],
            "limits": {"record_bytes": 2097152, "pending_requests": 32}}})

    def receive(self, predicate):
        while True:
            line = self.reader.readline()
            assert line, "viewer disconnected before expected reply"
            message = json.loads(line)
            if message.get("method") == "fs.resolve":
                self.send({"id": message["id"], "result": {"uri": self.uri, "target": self.target}})
            elif message.get("method") == "request.cancel":
                self.cancellations.append(message["params"]["id"])
            elif predicate(message):
                return message
            else:
                raise AssertionError(f"unexpected message: {message}")

    def read_result(self, request, mime, *, revision="v1", text=None):
        if text is None:
            text = ("fn startup_marker() {}\n" if mime == "text/x-rust"
                    else "* Startup\nSTARTUP_BODY\n" if mime == "text/org"
                    else "# Startup\nSTARTUP_BODY\n")
        self.send({"id": request["id"], "result": {"uri": self.uri,
            "canonical_uri": self.uri, "revision": revision, "text": text,
            "name": "STARTUP_RESOURCE", "mime": mime}})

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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/org-view"))
    parser.add_argument("--refresh-only", action="store_true")
    args = parser.parse_args()
    cache = Path.home() / ".cache/org-view/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="frontend-startup-", dir=cache) as temporary:
        root = Path(temporary)
        for width in (100, 54):
            exercise_refresh(args.binary.resolve(), root / f"{width}-refresh", width)
            if args.refresh_only:
                continue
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
