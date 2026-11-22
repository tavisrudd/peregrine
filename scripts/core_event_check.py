#!/usr/bin/env python3
"""Exercise core key and mouse routes through a real peregrine terminal.

Run with Python that has `pyte` installed:

    python3 scripts/core_event_check.py --binary target/debug/pere

Each observation comes from a completed DEC synchronized frame. The harness
keeps a private home and logging opener stubs, and stops every viewer on exit.
"""

from __future__ import annotations

import argparse
import fcntl
import os
from pathlib import Path
import pty
import select
import shlex
import signal
import struct
import subprocess
import tempfile
import termios
import time

if __package__:
    from .process_finalization import finalize
    from .fixture_cache import arm_environment
else:
    from process_finalization import finalize
    from fixture_cache import arm_environment

try:
    import pyte
except ImportError as error:  # give a useful failure without the optional dependency
    raise SystemExit("core_event_check.py needs pyte; install pyte in this Python environment") from error


FRAME_END = b"\x1b[?2026l"
WIDTHS = (100, 54)
HEIGHT = 30


def settle_activity(read, poll, quiet: float, timeout: float, *, eligible=lambda: True) -> str | None:
    """Bound silence after the last activity; the reader uses an absolute deadline.

    Ineligible silence waits for further activity within the same overall bound.
    """
    now = time.monotonic()
    deadline = now + timeout
    quiet_until = now + quiet
    waiting_for_eligibility = False
    while True:
        read_until = deadline if waiting_for_eligibility else min(deadline, quiet_until)
        activity = read(read_until)
        now = time.monotonic()
        if poll() is not None:
            return "viewer exited"
        if activity:
            quiet_until = now + quiet
            waiting_for_eligibility = False
        elif now < read_until:
            return "terminal reader closed"
        elif now >= quiet_until:
            if eligible():
                return None
            waiting_for_eligibility = True
        if now >= deadline:
            return "quiet interval exceeded deadline"


class Viewer:
    """One viewer session whose screen advances only at completed frames."""

    def __init__(self, binary: Path, files: list[Path], width: int, root: Path,
                 *, arguments: list[str] | None = None, pass_fds: tuple[int, ...] = (),
                 cwd: Path | None = None, command_prefix: list[str] | None = None,
                 extra_env: dict[str, str] | None = None, tui_flag: bool = True):
        self.width = width
        self.height = HEIGHT
        self.root = root
        self.master, slave = pty.openpty()
        self._set_size(slave, width, self.height)

        def attach_terminal() -> None:
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

        self.open_log = root / "open.log"
        stub_dir = root / "bin"
        stub_dir.mkdir(exist_ok=True)
        for name in ("xdg-open", "emacsclient"):
            stub = stub_dir / name
            stub.write_text(
                "#!/bin/sh\nprintf '%s %s\\n' "
                + shlex.quote(name)
                + " \"$*\" >> "
                + shlex.quote(str(self.open_log))
                + "\n"
            )
            stub.chmod(0o755)

        # The viewer writes to this pseudo-terminal, not to tmux: an inherited
        # TMUX would make it wrap escapes such as the pointer shape in tmux
        # passthrough, which pyte draws as text over the screen.
        inherited = {key: value for key, value in os.environ.items()
                     if key not in ("TMUX", "TMUX_PANE")}
        env = {
            **inherited,
            "HOME": str(Path(tempfile.mkdtemp(prefix="viewer-", dir=root)) / "home"),
            "XDG_CONFIG_HOME": str(Path(tempfile.mkdtemp(prefix="config-", dir=root))),
            "PATH": f"{stub_dir}:{os.environ.get('PATH', '')}",
            "TERM": "xterm-256color",
            "PERE_EDITOR": "",
            "FZFX_EDITOR": "",
            "EDITOR": "",
            "FZFX_EDITOR_HANDLE_POS_ARGS_LIKE": "",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "RIPGREP_CONFIG_PATH": "/dev/null",
            **(extra_env or {}),
        }
        env = arm_environment(env)
        Path(env["HOME"]).mkdir(exist_ok=True)
        Path(env["XDG_CONFIG_HOME"]).mkdir(exist_ok=True)
        self.started_ns = time.perf_counter_ns()
        self.process = subprocess.Popen(
            [*(command_prefix or []), str(binary), *(["--tui"] if tui_flag else []),
             *(arguments if arguments is not None else [str(path) for path in files])],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            env=env,
            preexec_fn=attach_terminal,
            pass_fds=pass_fds,
            cwd=cwd,
        )
        os.close(slave)
        self.screen = pyte.Screen(width, self.height)
        self.stream = pyte.ByteStream(self.screen)
        self.pending = bytearray()
        self.frames = 0

    @staticmethod
    def _set_size(fd: int, width: int, height: int) -> None:
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", height, width, 0, 0))

    def rows(self) -> list[str]:
        return [line.rstrip() for line in self.screen.display]

    def text(self) -> str:
        return "\n".join(self.rows())

    def _terminal_data(self, data: bytes) -> None:
        """Observe raw terminal output before the frame parser buffers it."""

    def _read_frame(self, deadline: float) -> bool:
        while time.monotonic() < deadline:
            end = self.pending.find(FRAME_END)
            if end >= 0:
                end += len(FRAME_END)
                frame = bytes(self.pending[:end])
                del self.pending[:end]
                self.stream.feed(frame)
                self.frames += 1
                return True
            remaining = max(0, deadline - time.monotonic())
            if not select.select([self.master], [], [], min(remaining, 0.1))[0]:
                if self.process.poll() is not None:
                    return False
                continue
            try:
                data = os.read(self.master, 1 << 16)
            except OSError:
                return False
            if not data:
                return False
            self._terminal_data(data)
            self.pending.extend(data)
        return False

    def wait_for(self, predicate, description: str, timeout: float = 8.0) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if predicate(self.text()):
                return
            if not self._read_frame(deadline):
                break
        raise AssertionError(
            f"width {self.width}: timed out waiting for {description}; "
            f"process={self.process.poll()} frames={self.frames}\n{self.text()}"
        )

    def settle(self, quiet: float = 0.3, timeout: float = 8.0) -> None:
        """Read completed frames until none arrives for QUIET seconds, so input
        the viewer draws over several paced frames (a wheel burst) has landed."""
        reason = settle_activity(self._read_frame, self.process.poll, quiet, timeout)
        if reason:
            raise AssertionError(
                f"width {self.width}: frames did not settle ({reason}); "
                f"process={self.process.poll()} frames={self.frames}\n{self.text()}"
            )

    def wait_text(self, text: str, timeout: float = 8.0) -> None:
        self.wait_for(lambda screen: text in screen, repr(text), timeout)

    def wait_file_call(self, name: str, timeout: float = 5.0) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.open_log.exists() and name in self.open_log.read_text():
                return
            self._read_frame(min(deadline, time.monotonic() + 0.1))
        logged = self.open_log.read_text() if self.open_log.exists() else "<no opener call>"
        raise AssertionError(f"width {self.width}: {name} was not called: {logged}")

    def send(self, data: bytes) -> None:
        os.write(self.master, data)

    def execute(self, name: str) -> None:
        self.send(b"\x1bx" + name.encode() + b"\r")

    def click(self, text: str, button: int = 0, *, min_column: int = 0,
              max_column: int | None = None) -> None:
        self.wait_text(text)
        for row, line in enumerate(self.rows(), 1):
            column = line.find(text, min_column)
            if column >= min_column and (max_column is None or column < max_column):
                at = f"{column + 1};{row}".encode()
                self.send(b"\x1b[<" + str(button).encode() + b";" + at + b"M")
                self.send(b"\x1b[<" + str(button).encode() + b";" + at + b"m")
                return
        raise AssertionError(
            f"width {self.width}: click target disappeared: {text!r}\n{self.text()}"
        )

    def resize(self, width: int, layout_check) -> None:
        before = self.frames
        self.width = width
        self._set_size(self.master, width, self.height)
        os.kill(self.process.pid, signal.SIGWINCH)
        self.screen.resize(self.height, width)
        self.wait_for(
            lambda screen: self.frames > before and layout_check(screen),
            f"resize to width {width}",
        )

    def finish_counter(self, stop, collect, timeout):
        """Finish an explicitly controlled run before reaping its private group."""
        def end_work():
            if self.process.poll() is not None:
                raise RuntimeError("counter leader exited before the stop boundary")
            stop()

        def wait():
            result = self.process.wait(timeout=timeout)
            if result != 0:
                raise RuntimeError(f"viewer/counter process exited {result}")
            return result

        def cleanup(completed):
            # A group remaining after its leader exits is an invalid sample.
            try:
                try:
                    os.killpg(self.process.pid, 0)
                except ProcessLookupError:
                    survivors = False
                else:
                    survivors = True
            finally:
                self.close()
            if completed and survivors:
                raise RuntimeError("viewer/counter group had surviving processes")

        return finalize(self, end_work, wait, lambda _: collect(), cleanup)

    def close(self) -> None:
        if getattr(self, "master", None) is None:
            return
        if not hasattr(self, "process"):
            os.close(self.master)
            self.master = None
            return
        try:
            os.killpg(self.process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            self.process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(self.process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            self.process.wait()
        else:
            # The leader may exit before a helper in its private session does.
            try:
                os.killpg(self.process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        os.close(self.master)
        self.master = None

    def __enter__(self) -> Viewer:
        return self

    def __exit__(self, *_exc) -> None:
        self.close()


def fixture(root: Path) -> tuple[Path, Path, Path]:
    alpha = root / "alpha.org"
    beta = root / "beta.org"
    source = root / "source.rs"
    alpha.write_text(
        "#+TITLE: Alpha document\n"
        "* Alpha heading\n"
        "\n"
        "[[file:beta.org::*Beta heading][Beta file link]]\n\n"
        "[[file:source.rs][Source file link]]\n\n"
        "[[file:beta.org][External editor link]]\n\n"
        "alpha body marker\n"
        "\n"
        "Resize start "
        + "word " * 7
        + "RESIZE_TAIL\n"
        + "filler line\n" * 40
        + "* "
        + "x" * 24
        + "TREE_WIDE\n"
    )
    beta.write_text("* Beta heading\nbeta body marker\n")
    source.write_text("fn source_marker() { println!(\"source marker\"); }\n")
    return alpha, beta, source


def expected_tree_layout(screen: str, width: int) -> bool:
    if width == 54:
        return "TREE_WIDE" in screen and "│" not in screen
    return "│" in screen and "Title: Alpha document" in screen


def resize_line_is_wrapped(screen: str, width: int) -> bool:
    rows = screen.splitlines()
    start = next((index for index, row in enumerate(rows) if "Resize start" in row), None)
    tail = next((index for index, row in enumerate(rows) if "RESIZE_TAIL" in row), None)
    if start is None or tail is None:
        return False
    return (start != tail) == (width == 54)


def active_document(screen: str, path: Path, marker: str) -> bool:
    rows = screen.splitlines()
    return (
        marker in screen
        and any(path.name in row and "(Org)" in row for row in rows)
        and "Buffers:" not in screen
    )


def tree_ctrl_click(binary: Path, width: int) -> None:
    """Visit the painted node through the shared command at either tree layout."""
    with tempfile.TemporaryDirectory(prefix="pere-tree-click-") as tmp:
        root = Path(tmp)
        for suffix in ("org", "rs"):
            path = root / f"outline.{suffix}"
            path.write_text("".join(
                f"* node_{index:02d}\nlanding_{index:02d}\n" if suffix == "org"
                else f'fn node_{index:02d}() {{ println!("landing_{index:02d}"); }}\n'
                for index in range(45)))
            for focused in ((False, True) if width == 100 else (True,)):
                with Viewer(binary, [path], width, root) as view:
                    view.wait_text("node_00")
                    view.execute("toggle-tree")
                    view.wait_text("Outline")
                    if width == 100 and focused:
                        view.execute("toggle-tree")
                        view.wait_text("Outline")
                    # Scroll a real tree, then address one of its painted labels.
                    before = view.frames
                    view.send(b"\x1b[<65;5;4M" * 12)
                    view.wait_for(lambda _screen: view.frames > before,
                                  "tree wheel presentation")
                    view.wait_for(lambda screen: "node_30" in screen,
                                  "scrolled tree labels")
                    if focused:
                        view.resize(54 if width == 100 else 100,
                                    lambda screen: "Outline" in screen and "node_30" in screen)
                    # The viewer paces the wheel burst over several frames;
                    # click the label where the last of them leaves it.
                    view.settle()
                    view.click("node_30", button=16,
                               max_column=28 if view.width == 100 else view.width)
                    view.wait_for(lambda screen: "Outline" not in screen
                                  and "landing_30" in screen,
                                  "Ctrl-click landing and hidden tree")
                    assert view.process.poll() is None



def file_location_startup(binary: Path, width: int) -> None:
    cache = Path.home() / ".cache/peregrine/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="file-location-", dir=cache) as tmp:
        root = Path(tmp)
        for extension in ("org", "md", "txt", "rs"):
            path = root / f"coordinates space.{extension}"
            prefix = "    // " if extension == "rs" else ""
            target_text = prefix + "ROW_065 αβ " + "long " * 22 + "TARGET_AT_POINT"
            if extension == "org":
                lines = ["#+title: Coordinates", "#+startup: overview", "* Hidden"]
            elif extension == "md":
                lines = ["# Coordinates", "", "## Hidden"]
            elif extension == "rs":
                lines = ["// Coordinates", "", "fn hidden() {"]
            else:
                lines = ["Coordinates", "", "Hidden"]
            lines.extend(prefix + f"ROW_{line:03d} body" for line in range(4, 84))
            lines[64] = target_text
            if extension == "rs":
                lines.append("}")
            path.write_text("\n".join(lines) + "\n")
            column = target_text.index("TARGET_AT_POINT") + 1
            for explicit_column in (False, True):
                suffix = f":65:{column}" if explicit_column else ":65"
                run = root / f"{extension}-{explicit_column}"
                run.mkdir()
                # Relative filenames with spaces exercise admission before mode loading.
                with Viewer(binary, [], width, run,
                            arguments=[path.name + suffix], cwd=root) as view:
                    view.wait_text("ROW_065")
                    if explicit_column and extension != "rs":
                        view.wait_text("TARGET_AT_POINT")
                    view.send(b"\x1b\r")
                    view.wait_file_call("emacsclient")
                    expected = column if explicit_column else 1
                    logged = view.open_log.read_text()
                    assert f"+65:{expected} " in logged, (extension, logged, view.text())


def other_window_links(binary: Path, width: int) -> None:
    """Keyboard and presented pointer links preserve the originating window."""
    cache = Path.home() / ".cache/peregrine/scratch"
    with tempfile.TemporaryDirectory(prefix="other-link-", dir=cache) as tmp:
        root = Path(tmp).resolve()
        target = root / "beta.org"
        target.write_text("* Beta\nbeta destination\n")
        replacement = root / "gamma.org"
        replacement.write_text("* Gamma\ngamma destination\n"
                               "[[file:beta.org][go-left]]\n"
                               "[[file:missing.org][absent]]\n")
        for extension in ("org", "md", "rs"):
            origin = root / f"alpha.{extension}"
            text = ("* Alpha\n[[file:beta.org][go beta]]\norigin retained\n"
                    if extension == "org" else
                    "# Alpha\n[go beta](beta.org)\norigin retained\n"
                    if extension == "md" else
                    "// Alpha\n// [[file:beta.org][go beta]]\nfn origin_retained() {}\n")
            gamma = ("[go gamma](gamma.org)" if extension == "md"
                     else "[[file:gamma.org][go gamma]]")
            lines = text.splitlines()
            lines.insert(2, ("// " if extension == "rs" else "") + gamma)
            origin.write_text("\n".join(lines) + "\n")
            for pointer in (False, True):
                run = root / f"{extension}-{pointer}"
                run.mkdir()
                with Viewer(binary, [], width, run,
                            arguments=[str(origin) + ":2:1"]) as view:
                    view.wait_text("go beta")
                    if pointer:
                        view.click("go beta", button=16)
                    else:
                        view.send(b"\x1b[13;5u")
                    view.wait_for(lambda screen: "beta destination" in screen
                                  and "go beta" in screen and "│" in screen,
                                  "other-window destination and intact origin")
                    # Switch back and verify point never moved to a clicked link.
                    before = view.frames
                    view.send(b"\x18o")
                    view.wait_for(lambda _screen: view.frames > before,
                                  "origin window selected")
                    before = view.frames
                    view.send(b"\x1b\r")
                    view.wait_file_call("emacsclient")
                    view.wait_for(lambda screen: view.frames > before and "go beta" in screen,
                                  "viewer restored after editor handoff")
                    assert f"+2:1 {origin}" in view.open_log.read_text(), view.text()
                    # Click the inactive origin and replace the existing destination.
                    before = view.frames
                    view.send(b"\x18o")
                    view.wait_for(lambda _screen: view.frames > before,
                                  "other window selected")
                    calls = len(view.open_log.read_text().splitlines())
                    before = view.frames
                    view.send(b"\x1b\r")
                    view.wait_for(lambda screen: view.frames > before and "go beta" in screen
                                  and len(view.open_log.read_text().splitlines()) > calls,
                                  "other window editor handoff and restored viewer")
                    assert str(target) in view.open_log.read_text().splitlines()[-1]
                    view.click("go gamma", button=16, max_column=width // 2)
                    view.wait_for(lambda screen: "gamma destination" in screen
                                  and "go gamma" in screen,
                                  "existing other-window destination")
                    calls = len(view.open_log.read_text().splitlines())
                    view.send(b"\x1b\r")
                    view.wait_for(lambda _screen: len(view.open_log.read_text().splitlines()) > calls,
                                  "destination editor handoff")
                    assert str(replacement) in view.open_log.read_text().splitlines()[-1]
                    if extension == "org" and pointer:
                        view.wait_text("go-left")
                        view.click("go-left", button=16)
                        view.wait_for(lambda screen: "beta destination" in screen
                                      and "gamma destination" in screen,
                                      "right origin opens into the left peer")
                        # A classified file failure keeps its origin intact and
                        # leaves the chosen destination selected.
                        view.click("absent", button=16)
                        view.wait_for(lambda screen: "Link failed:" in screen and "os error 2" in screen,
                                      "missing other-window target reported")
                        assert "gamma destination" in view.text()
                        calls = len(view.open_log.read_text().splitlines())
                        view.send(b"\x1b\r")
                        view.wait_for(lambda _screen: len(view.open_log.read_text().splitlines()) > calls,
                                      "failed destination remains selected")
                        assert str(target) in view.open_log.read_text().splitlines()[-1]
                    assert view.process.poll() is None


def buffer_style_checks(binary: Path, width: int) -> None:
    """Inspect real buffer markers, unfilled headers and the terminal cursor."""
    cache = Path.home() / ".cache/peregrine"
    with tempfile.TemporaryDirectory(prefix="buffer-style-", dir=cache) as directory:
        root = Path(directory)
        for suffix in ("org", "md", "rs"):
            path = root / f"marker.{suffix}"
            path.write_text("".join(
                f"* Heading_{index:02d}\nbody row\n\n" if suffix == "org" else
                f"# Heading_{index:02d}\n\nbody row\n\n" if suffix == "md" else
                f"fn marker_{index:02d}() {{\n" + "    // body row\n" * 60 + "}\n\n"
                for index in range(80)))
            with Viewer(binary, [path], width, root) as view:
                view.wait_text("marker_00" if suffix == "rs" else "Heading_00")
                view.send(b"\x1b[B")
                for _ in range(3):
                    view.send(b"\x1b[6~")

                def markers(column, color):
                    return [row for row in range(1, view.height - 2)
                            if view.screen.buffer[row][column].bg == color]

                view.wait_for(lambda _screen: len(markers(0, "262626")) == 1
                              and not view.screen.cursor.hidden,
                              f"{suffix} first-cell marker and real cursor")
                view.wait_for(lambda _screen: ("marker_" if suffix == "rs" else "Heading_")
                              in view.rows()[0], f"{suffix} visible breadcrumb header")
                assert all(view.screen.buffer[0][column].bg == "default"
                           for column in range(width)), view.text()
                row = markers(0, "262626")[0]
                assert all(view.screen.buffer[row][column].bg != "262626"
                           for column in range(1, width)), view.text()
                view.send(b"\x183")
                view.wait_for(lambda screen: screen.count("(Org)" if suffix == "org" else
                                                         "(Markdown)" if suffix == "md" else
                                                         "(Rust)") == 2, "split modelines")
                view.send(b"\x18o")
                view.wait_for(lambda _screen: view.screen.cursor.x >= width // 2,
                              "right window selected")
                view.send(b"\x1b[B")
                view.wait_for(lambda _screen: any(view.screen.buffer[row][(width - 1) // 2 + 1].bg
                                                 == "262626" for row in range(1, view.height - 2)),
                              "right marker activated")
                view.send(b"\x18o")
                right = (width - 1) // 2 + 1
                view.wait_for(lambda screen: screen.count(path.name) == 2
                              and len(markers(0, "262626")) == 1
                              and len(markers(right, "1e1e1e")) == 1,
                              f"{suffix} active and inactive split markers")
                for column, color, end in ((0, "262626", right - 1),
                                           (right, "1e1e1e", width)):
                    row = markers(column, color)[0]
                    assert all(view.screen.buffer[row][x].bg != color
                               for x in range(column + 1, end)), view.text()


def burst_commands(binary: Path, width: int) -> None:
    """M-x commands typed in one burst keep every key and its order, while the
    earlier commands split and switch windows (keys read while older keys
    still wait must queue behind them)."""
    with tempfile.TemporaryDirectory(prefix="pere-burst-") as tmp:
        root = Path(tmp)
        origin = root / "burst.org"
        origin.write_text("#+STARTUP: showall\n* Origin\n[[file:other.org][burst link]]\n")
        for _ in range(5):
            with Viewer(binary, [origin], width, root) as view:
                view.wait_text("burst link")
                view.send(b"\x1bxsplit-window-right\r\x1bxother-window\r"
                          b"\x1bxorg-link-preview-mode")
                view.wait_text("M-x: org-link-preview-mode")


def run_checks(binary: Path, width: int) -> None:
    buffer_style_checks(binary, width)
    burst_commands(binary, width)
    file_location_startup(binary, width)
    other_window_links(binary, width)
    tree_ctrl_click(binary, width)
    with tempfile.TemporaryDirectory(prefix="pere-core-events-") as tmp:
        root = Path(tmp)
        alpha, beta, source = fixture(root)

        # File links, b/back history, event notices in *log*, and the opener stub.
        with Viewer(binary, [alpha, beta], width, root) as view:
            view.wait_text("Alpha heading")
            view.click("Beta file link")
            view.wait_text("beta body marker")
            view.send(b"b")
            view.wait_text("Alpha heading")
            view.click("External editor link", button=8)
            view.wait_file_call("emacsclient")
            view.send(b"gl")
            view.wait_text("Opening file:beta.org externally")
            # Later performance notices can fill the log's tail. Inspect its
            # beginning before requiring the earlier link-following notice.
            view.send(b"gs")
            view.wait_text("Following")

        # q returns from a source link; Enter in x b accepts a buffer.
        with Viewer(binary, [alpha, beta], width, root) as view:
            view.wait_text("Alpha heading")
            view.click("Source file link")
            view.wait_text("source_marker")
            view.send(b"q")
            view.wait_text("Alpha heading")
            view.send(b"xb")
            view.wait_text("beta.org")
            view.send(b"beta")
            view.wait_text("Buffers: beta")
            view.wait_text("beta body marker")
            view.send(b"\r")
            view.wait_for(
                lambda screen: active_document(screen, beta, "beta body marker"),
                "accepted beta buffer and modeline",
            )

        # Named-command dispatch opens the tree and focuses it when narrow.
        with Viewer(binary, [alpha], width, root) as view:
            view.wait_text("Alpha heading")
            before = view.frames
            view.execute("toggle-tree")
            view.wait_for(lambda _screen: view.frames > before, "tree open command")
            view.wait_text("Outline")
            if width == 100:
                before = view.frames
                view.execute("toggle-tree")
                view.wait_for(lambda _screen: view.frames > before, "tree focus command")
                view.wait_text("Outline")
            tree_width = 54 if width == 100 else 100
            view.resize(
                tree_width,
                lambda screen: "Outline" in screen
                and expected_tree_layout(screen, tree_width),
            )
            view.wait_text("Outline")
            view.send(b"q")
            view.wait_for(
                lambda screen: "Outline" not in screen,
                "tree hide and contents focus",
            )
            view.wait_text("Alpha heading")
            view.resize(width, lambda screen: resize_line_is_wrapped(screen, width))
            view.wait_for(
                lambda screen: resize_line_is_wrapped(screen, width),
                "width-specific contents wrapping",
            )

        # Resizing a split retains terminal dimensions independently of the
        # selected leaf fit, including repeated changes inside a resize burst.
        with Viewer(binary, [alpha], width, root) as view:
            view.wait_text("Alpha heading")
            view.send(b"\x182")
            view.wait_for(lambda screen: screen.count("alpha.org") == 2,
                          "top and bottom split")
            for _ in range(3):
                view.resize(54 if width == 100 else 100,
                            lambda screen: screen.count("alpha.org") == 2)
                view.resize(width, lambda screen: screen.count("alpha.org") == 2)
            for count in (3, 4):
                view.send(b"\x182")
                view.wait_for(lambda screen: screen.count("alpha.org") == count,
                              f"nested row split with {count} windows")
            view.send(b"\x182")
            view.wait_text("Window too short to split")
            assert "Window too short to split" in view.rows()[-1], view.text()
            assert view.text().count("alpha.org") == 4, view.text()
            before = [row for row, text in enumerate(view.rows()) if "alpha.org" in text]
            view.send(b"\x18^")
            view.wait_for(lambda _screen: [row for row, text in enumerate(view.rows())
                                          if "alpha.org" in text][0] == before[0] + 1,
                          "grow selected nested window by one row")
            view.execute("shrink-window")
            view.wait_for(lambda _screen: [row for row, text in enumerate(view.rows())
                                          if "alpha.org" in text] == before,
                          "restore nested row sizes")
            view.send(b"\x181")
            view.wait_for(lambda screen: screen.count("alpha.org") == 1,
                          "delete all other nested windows")

        # A vertical divider wins at both aligned and staggered modelines,
        # including mouse drag admission at the modeline junction itself.
        with Viewer(binary, [alpha], width, root) as view:
            view.wait_text("Alpha heading")
            view.send(b"\x182\x183")
            divider = (width - 1) // 2
            for count in (3, 4):
                view.wait_for(lambda screen: screen.count("alpha.org") == count,
                              f"mixed split with {count} windows")
                modelines = [row for row, line in enumerate(view.rows()) if "alpha.org" in line]
                bottom = modelines[-2] + 1

                def continuous(column):
                    return all(view.screen.buffer[row][column].data == "│"
                               for row in range(bottom))

                assert continuous(divider), view.text()
                row = modelines[0] + 1
                column = divider + 1
                view.send(f"\x1b[<0;{column};{row}M"
                          f"\x1b[<32;{column + 2};{row}M"
                          f"\x1b[<0;{column + 2};{row}m".encode())
                divider += 2
                view.wait_for(lambda _screen: continuous(divider),
                              "vertical drag from a modeline junction")
                # This separator belongs only to the upper subtree.
                assert view.screen.buffer[bottom][divider].data != "│", view.text()
                if count == 3:
                    view.send(b"\x182")

        # Side-by-side source peers inside a lower subtree must retain its
        # nonzero origin when sharing row budgets, including resize bursts.
        with Viewer(binary, [alpha, source], width, root) as view:
            view.wait_text("Alpha heading")
            view.send(b"\x182\x18o")
            view.execute("consult-buffers")
            view.wait_text("Buffers:")
            view.send(b"source.rs\r")
            view.wait_text("fn source_marker")
            view.send(b"\x182")
            view.wait_for(lambda screen: screen.count("source.rs") == 2,
                          "lower source row split")
            view.send(b"\x18^\x183")
            view.wait_for(lambda screen: screen.count("source.rs") == 3,
                          "side-by-side source peers in lower subtree")
            assert view.process.poll() is None

        # q and x q both terminate the viewer from the initial document.
        for quit_key in (b"q", b"xq"):
            with Viewer(binary, [alpha], width, root) as view:
                view.wait_text("Alpha heading")
                view.send(quit_key)
                deadline = time.monotonic() + 5
                while view.process.poll() is None and time.monotonic() < deadline:
                    view._read_frame(min(deadline, time.monotonic() + 0.1))
                if view.process.poll() is None:
                    raise AssertionError(f"width {width}: {quit_key!r} did not quit")
                if view.process.returncode != 0:
                    raise AssertionError(
                        f"width {width}: {quit_key!r} exited with "
                        f"status {view.process.returncode};\n{view.text()}"
                    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary", type=Path, default=Path("target/debug/pere")
    )
    parser.add_argument("--width", type=int, choices=WIDTHS, action="append")
    args = parser.parse_args()
    binary = args.binary.resolve()
    if not binary.is_file():
        raise SystemExit(f"viewer binary does not exist: {binary}")
    for width in args.width or list(WIDTHS):
        run_checks(binary, width)
        print(f"core event routes passed at width {width}")


if __name__ == "__main__":
    main()
