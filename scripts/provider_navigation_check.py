#!/usr/bin/env python3
"""Exercise card navigation context through the real c -> pere terminal path.

Requires Python with ``pyte``. Run from a checkout after the card producer
publishes ``fs.read.navigation`` for generated packets::

    python3 scripts/provider_navigation_check.py --root /path/to/peregrine \
      --pere-binary target/debug/pere --single-card C441 \
      --combined-cards C441 C416

The script invokes ``c next``, ``c CARD`` and ``c CARD CARD`` in a PTY at
desktop and phone widths, then checks project file and directory search, root
toggling, cancellation and return to the originating card packet. Set
``--c-binary`` and ``--pere-binary`` to test non-installed builds. The optional
``--link-preview`` case previews the migration-plan ID from ``c list``, follows
it with an ordinary click and returns to the generated list. Use
``--link-preview-only`` to run that case alone at both widths. Add
``--same-document-header`` to check the top todo-count ID's header suppression
in the same generated list resource. Add ``--boxed`` for inset border, filename
modeline and outside blank-row assertions in these preview cases.
"""

from __future__ import annotations

import argparse
import fcntl
import os
from fixture_cache import arm_environment
from pathlib import Path
import pty
import select
import shlex
import shutil
import signal
import struct
import subprocess
import tempfile
import termios
import time

from link_preview_check import preview_box

try:
    import pyte
except ImportError as error:
    raise SystemExit("provider_navigation_check.py needs pyte") from error


FRAME_END = b"\x1b[?2026l"
HEIGHT = 30
WIDTHS = (100, 54)


class Terminal:
    """Run one c command and observe complete terminal frames."""

    def __init__(self, command: list[str], *, cwd: Path, width: int,
                 scratch: Path, pere_binary: Path):
        self.width = width
        self.height = HEIGHT
        self.cwd = cwd
        self.master, slave = pty.openpty()
        self.set_size(slave, width, self.height)

        def attach_terminal() -> None:
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

        stub_dir = scratch / "bin"
        stub_dir.mkdir(parents=True, exist_ok=True)
        viewer = stub_dir / "pere"
        viewer.write_text(
            "#!/bin/sh\nexec " + shlex.quote(str(pere_binary.resolve())) + " \"$@\"\n"
        )
        viewer.chmod(0o755)
        opener_log = scratch / "open.log"
        for name in ("xdg-open", "emacsclient"):
            stub = stub_dir / name
            stub.write_text(
                "#!/bin/sh\nprintf '%s %s\\n' " + shlex.quote(name) + " \"$*\" >> "
                + shlex.quote(str(opener_log)) + "\n"
            )
            stub.chmod(0o755)
        env = {
            **os.environ,
            "HOME": str(scratch / "home"),
            "XDG_CONFIG_HOME": str(scratch / "config"),
            "PATH": f"{stub_dir}:{os.environ.get('PATH', '')}",
            "TERM": "xterm-256color",
            "PERE_EDITOR": "",
            "FZFX_EDITOR": "",
            "EDITOR": "",
            "FZFX_EDITOR_HANDLE_POS_ARGS_LIKE": "",
        }
        env = arm_environment(env)
        Path(env["HOME"]).mkdir(exist_ok=True)
        Path(env["XDG_CONFIG_HOME"]).mkdir(exist_ok=True)
        self.process = subprocess.Popen(
            command,
            stdin=slave,
            stdout=slave,
            stderr=slave,
            cwd=cwd,
            env=env,
            preexec_fn=attach_terminal,
        )
        os.close(slave)
        self.screen = pyte.Screen(width, self.height)
        self.stream = pyte.ByteStream(self.screen)
        self.pending = bytearray()
        self.frames = 0

    @staticmethod
    def set_size(fd: int, width: int, height: int) -> None:
        fcntl.ioctl(fd, termios.TIOCSWINSZ,
                    struct.pack("HHHH", height, width, 0, 0))

    def rows(self) -> list[str]:
        return [line.rstrip() for line in self.screen.display]

    def text(self) -> str:
        return "\n".join(self.rows())

    def read_frame(self, deadline: float) -> bool:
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
            self.pending.extend(data)
        return False

    def wait_for(self, predicate, description: str, timeout: float = 15.0) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if predicate(self.text()):
                return
            if not self.read_frame(deadline):
                break
        raise AssertionError(
            f"width {self.width}: timed out waiting for {description}; "
            f"process={self.process.poll()} frames={self.frames}\n{self.text()}"
        )

    def wait_screen(self, description: str = "initial card packet") -> None:
        self.wait_for(lambda screen: bool(screen.strip()), description)

    def send(self, data: bytes) -> None:
        os.write(self.master, data)

    def resize(self, width: int) -> None:
        before = self.frames
        self.width = width
        self.set_size(self.master, width, self.height)
        os.kill(self.process.pid, signal.SIGWINCH)
        self.screen.resize(self.height, width)
        self.wait_for(lambda _screen: self.frames > before,
                      f"completed frame after resize to {width}")

    def close(self) -> None:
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
            try:
                os.killpg(self.process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        os.close(self.master)

    def __enter__(self) -> Terminal:
        return self

    def __exit__(self, *_exc) -> None:
        self.close()


def c_command(c_binary: Path, root: Path, operation: list[str],
              explicit_root: bool) -> list[str]:
    command = [str(c_binary)]
    if explicit_root:
        command.extend(["--root", str(root)])
    return [*command, *operation]


def send_key_sequence(view: Terminal, sequence: bytes, expected: str,
                      description: str) -> None:
    before = view.frames
    view.send(sequence)
    view.wait_for(lambda screen: view.frames > before and expected in screen,
                  description)


def exercise(c_binary: Path, pere_binary: Path, root: Path, invocation_dir: Path,
             operation: list[str], explicit_root: bool, width: int, scratch: Path,
             project_file_query: str, content_query: str,
             expected_file: str, expected_content_path: str) -> None:
    scratch.mkdir(parents=True)
    launch_dir = invocation_dir
    if explicit_root:
        launch_dir = scratch / "unrelated-caller"
        launch_dir.mkdir(parents=True)
    command = c_command(c_binary, root, operation, explicit_root)
    original = Terminal(command, cwd=launch_dir, width=width,
                        scratch=scratch, pere_binary=pere_binary)
    try:
        original.wait_screen(f"initial generated packet for {' '.join(operation)}")
        source_snapshot = original.text()

        # x f must search from the producer-supplied application root even
        # though the c process itself was launched from an application subdir.
        before = original.frames
        original.send(b"xf")
        original.wait_for(lambda screen: original.frames > before
                          and "Find file" in screen,
                          "project file picker")
        original.send(b"\x15")
        original.send(project_file_query.encode())
        original.wait_for(lambda screen: expected_file in screen,
                          f"project file {expected_file}")
        original.wait_for(lambda screen: prompt_contains(
            screen, "Find file", project_file_query),
            "project file query in picker prompt")
        # M-. moves between the launch directory and project root. The card
        # producer publishes the application root as both navigation fields,
        # so the root command remains stable from a subdirectory.
        before = original.frames
        original.send(b"\x1b.")
        original.wait_for(lambda screen: original.frames > before
                          and "Find file" in screen,
                          "file picker after project-root toggle")
        original.send(b"\x1b")
        original.wait_for(lambda screen: packet_active(screen, source_snapshot),
                          "cancel back to source packet")

        # Opening an ordinary project file and returning with q must retain
        # the generated card buffer as the previous source.
        before = original.frames
        original.send(b"xf")
        original.wait_for(lambda screen: original.frames > before
                          and "Find file" in screen,
                          "second project file picker")
        original.send(b"\x15")
        original.send(project_file_query.encode())
        original.wait_for(lambda screen: expected_file in screen,
                          f"select {expected_file} for opening")
        original.wait_for(lambda screen: prompt_contains(
            screen, "Find file", project_file_query),
            "repeated project file query in picker prompt")
        original.send(b"\r")
        original.wait_for(lambda screen: "Install" in screen
                          and "Find file" not in screen,
                          "open ordinary project file")
        original.send(b"q")
        original.wait_for(lambda screen: packet_active(screen, source_snapshot),
                          "q back to original generated card packet")

        # x d opens the shared directory source; searching file contents must
        # return a path anchored under the producer-supplied project root.
        before = original.frames
        original.send(b"xd")
        original.wait_for(lambda screen: original.frames > before
                          and "Search:" in screen,
                          "directory mode")
        original.send(b"\x15")
        original.send(content_query.encode())
        original.wait_for(lambda screen: expected_content_path in screen
                          and "line content" in screen,
                          f"directory content result {expected_content_path}")
        original.wait_for(lambda screen: prompt_contains(
            screen, "Search:", content_query),
            "directory content query in search prompt")
        original.send(b"\x1b")
        original.wait_for(lambda screen: packet_active(screen, source_snapshot),
                          "directory cancel back to source packet")

        # Keep the same generated resource open across width changes and prove
        # the UI remains responsive at both supported terminal shapes.
        original.resize(54 if width == 100 else 100)
        original.resize(width)
    finally:
        original.close()


def exercise_explicit_provider(c_binary: Path, pere_binary: Path, root: Path,
                               invocation_dir: Path, width: int,
                               scratch: Path) -> None:
    """Keep explicit provider browsing rooted in its provider namespace."""
    scratch.mkdir(parents=True)
    launch_dir = scratch / "unrelated-caller"
    launch_dir.mkdir(parents=True)
    command = c_command(c_binary, root,
                        ["fs", "view", "--pere", str(pere_binary), "cards:waiting/"],
                        explicit_root=True)
    view = Terminal(command, cwd=launch_dir, width=width,
                    scratch=scratch, pere_binary=pere_binary)
    try:
        view.wait_for(lambda screen: "waiting/" in screen,
                      "explicit cards:waiting/ provider overview")
        snapshot = view.text()
        before = view.frames
        view.send(b"xf")
        view.wait_for(lambda screen: view.frames > before
                      and "Find file" in screen,
                      "file picker from explicit provider overview")
        view.send(b"\x15")
        view.send(b"README.md")
        view.wait_for(lambda screen: "README.md" in screen,
                      "project file search from explicit provider overview")
        view.wait_for(lambda screen: prompt_contains(
            screen, "Find file", "README.md"),
            "project file query from explicit provider overview")
        view.send(b"\x1b")
        view.wait_for(lambda screen: packet_active(screen, snapshot),
                      "cancel back to explicit provider overview and cards links")
    finally:
        view.close()


def exercise_link_preview(c_binary: Path, pere_binary: Path, root: Path,
                          width: int, scratch: Path, *, boxed: bool = False) -> None:
    """Preview the migration-plan ID in the actual generated c list packet."""
    scratch.mkdir(parents=True)
    command = c_command(c_binary, root, ["list"], explicit_root=True)
    with Terminal(command, cwd=root / "src", width=width,
                  scratch=scratch, pere_binary=pere_binary) as view:
        view.wait_screen("generated c list packet")
        before = view.frames
        view.send(b"\x13migration plan")
        view.wait_for(lambda screen: view.frames > before
                      and prompt_contains(screen, "Isearch", "migration plan"),
                      "migration-plan contents search")
        view.send(b"\r")
        view.wait_for(lambda screen: "Isearch" not in screen
                      and "migration plan" in screen,
                      "point on migration-plan ID link")
        before = view.frames
        view.send(b"\x1bxorg-link-preview-mode\r")
        view.wait_for(lambda screen: view.frames > before
                      and "M-x" not in screen and "Plan status" in screen,
                      "provider-resolved migration-plan passive preview")
        assert "Failed" not in view.text(), view.text()
        assert "Loading:" not in view.text(), view.text()
        if boxed:
            preview_box(view, "migration-plan")
        # The proved source point remains on the link after pane allocation.
        # Clicking it follows the same provider destination while the origin
        # remains available in history.
        column, row = view.screen.cursor.x + 1, view.screen.cursor.y + 1
        before = view.frames
        view.send(f"\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m".encode())
        view.wait_for(lambda screen: view.frames > before and "Plan status" in screen
                      and "migration-plan" in view.rows()[-2],
                      "ordinary click follows migration-plan ID")
        before = view.frames
        view.send(b"q")
        view.wait_for(lambda screen: view.frames > before
                      and "migration plan" in screen
                      and "migration-plan" not in view.rows()[-2],
                      "return to originating generated list")
        assert not (scratch / "open.log").exists(), "preview or click performed external handoff"


def exercise_generated_header(c_binary: Path, pere_binary: Path, root: Path,
                              width: int, scratch: Path, *, boxed: bool = False) -> None:
    """A c list section-count ID resolves back to the same generated resource."""
    scratch.mkdir(parents=True)
    command = c_command(c_binary, root, ["list"], explicit_root=True)
    with Terminal(command, cwd=root / "src", width=width,
                  scratch=scratch, pere_binary=pere_binary) as view:
        view.wait_screen("generated c list packet")
        view.send(b"\x13todo:")
        view.wait_for(lambda screen: prompt_contains(screen, "Isearch", "todo:"),
                      "generated todo section-count link")
        view.send(b"\r")
        view.wait_for(lambda screen: "Isearch" not in screen and "todo:" in screen,
                      "point on generated todo section-count ID")
        before = view.frames
        view.send(b"\x1bxorg-link-preview-mode\r")
        view.wait_for(lambda screen: view.frames > before and "M-x" not in screen
                      and "list" in view.rows()[-5 if boxed else -4]
                      and "list" in view.rows()[-2],
                      "same-generated-resource preview filename modeline")
        pane_x = (width - 1) // 2 + 1 if width >= 80 else 0
        pane_y = 1 if width >= 80 else 1 + (HEIGHT - 3 + 1) // 2
        pane_right = width
        if boxed:
            pane_x, pane_y, pane_right = preview_box(view, "list")
        assert view.rows()[pane_y][pane_x:pane_right].strip(), (
            f"generated preview retained an empty header row\n{view.text()}")
        assert "Failed" not in view.text(), view.text()
        assert not (scratch / "open.log").exists(), "generated preview performed external handoff"


def packet_present(screen: str, snapshot: str) -> bool:
    """Use visible packet prose, not the modeline or transient echo line."""
    candidates = [line.strip() for line in snapshot.splitlines()
                  if len(line.strip()) >= 18 and " | " not in line]
    return any(line in screen for line in candidates[:8])


def packet_active(screen: str, snapshot: str) -> bool:
    return ("Find file" not in screen and "Search:" not in screen
            and packet_present(screen, snapshot))


def prompt_contains(screen: str, prompt: str, query: str) -> bool:
    return any(prompt in line and query in line for line in screen.splitlines())


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True,
                        help="application checkout selected by c")
    parser.add_argument("--c-binary", type=Path,
                        default=Path(shutil.which("c") or "c"))
    parser.add_argument("--pere-binary", type=Path, required=True)
    parser.add_argument("--single-card", default="C441")
    parser.add_argument("--combined-cards", nargs=2,
                        default=["C441", "C416"], metavar=("CARD", "CARD"))
    parser.add_argument("--project-file-query", default="README.md")
    parser.add_argument("--content-query", default="AGENTS.md # Emacs-style UX")
    parser.add_argument("--expected-file", default="README.md")
    parser.add_argument("--expected-content-path", default="AGENTS.md")
    parser.add_argument("--link-preview", action="store_true",
                        help="also preview and follow the migration-plan ID from c list")
    parser.add_argument("--link-preview-only", action="store_true",
                        help="run only the generated c list link-preview case")
    parser.add_argument("--same-document-header", action="store_true",
                        help="also check header suppression for c list's top todo-count ID")
    parser.add_argument("--boxed", action="store_true",
                        help="check inset preview border and outside blank row in optional preview cases")
    parser.add_argument("--scratch", type=Path,
                        default=Path.home() / ".cache/peregrine/c441-pty")
    args = parser.parse_args()
    root = args.root.resolve()
    c_binary = args.c_binary.resolve()
    pere_binary = args.pere_binary.resolve()
    for binary in (c_binary, pere_binary):
        if not binary.is_file() or not os.access(binary, os.X_OK):
            parser.error(f"executable not found: {binary}")
    # Start below the application root to ensure generated navigation context
    # supplies the project root instead of inheriting the caller's directory.
    invocation_dir = root / "src"
    if not invocation_dir.is_dir():
        parser.error(f"project subdirectory does not exist: {invocation_dir}")
    if not (root / args.expected_content_path).is_file():
        parser.error(f"content-search fixture does not exist: {root / args.expected_content_path}")
    scenarios = [
        (["next"], False),
        ([args.single_card], True),
        (list(args.combined_cards), False),
    ]
    args.scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="provider-navigation-",
                                     dir=args.scratch) as temporary:
        run_root = Path(temporary)
        for width in WIDTHS:
            if args.same_document_header or args.boxed:
                exercise_generated_header(c_binary, pere_binary, root, width,
                                          run_root / f"{width}-generated-header", boxed=args.boxed)
            if args.link_preview or args.link_preview_only:
                exercise_link_preview(c_binary, pere_binary, root, width,
                                      run_root / f"{width}-link-preview", boxed=args.boxed)
            if args.link_preview_only:
                continue
            for index, (operation, explicit_root) in enumerate(scenarios):
                exercise(c_binary, pere_binary, root, invocation_dir, operation,
                         explicit_root,
                         width, run_root / f"{width}-{index}",
                         args.project_file_query, args.content_query,
                         args.expected_file, args.expected_content_path)
            exercise_explicit_provider(c_binary, pere_binary, root, invocation_dir,
                                       width, run_root / f"{width}-provider")
    print("Provider navigation PTY acceptance passed at 100 and 54 columns")


if __name__ == "__main__":
    main()
