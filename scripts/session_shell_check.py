#!/usr/bin/env python3
"""Drive the session-result shell wrapper end to end in a private tmux server.

    python3 scripts/session_shell_check.py --binary target/debug/pere

An interactive `bash --norc` sources shell/bash-session.bash with the given
viewer first on PATH, and one real viewer session per scenario browses a
fixture tree, selects a file and a directory with Tab in the listing and a
position in a source file with S, then exits. Each exit (x q, Q, M-q in the
listing, Esc and C-g in the launcher, C-M-g) is checked through pere_browse
(the printed selections and the shell's directory) and through the M-o
Readline key (the inserted command line, then that line run). The
*selections* buffer is checked for its rows, the preview of the row at
point, DEL, and exits after it was opened. Observations come from
ANSI-free capture-pane text, polled; there are no fixed sleeps.
"""

from __future__ import annotations

import argparse
import os
from fixture_cache import arm_environment
from pathlib import Path
import shlex
import subprocess
import tempfile
import time

REPO = Path(__file__).resolve().parents[1]
HEIGHT = 40
# Readline's pending line is printed with this command so each inserted word
# shows as one bracketed argument when the line runs.
COMMAND = "printf '[%s]\\n' "
RUN_SUFFIX = '; echo "STATUS:$? PWD:$PWD"'


class Shell:
    """One private tmux server with an interactive Bash in the fixture."""

    def __init__(self, root: Path, binary: Path, width: int):
        self.root, self.width = root, width
        self.proj = root / "proj"
        self.socket = f"pere-session-check-{os.getpid()}-{width}"
        self.tmux = ["tmux", "-L", self.socket, "-f", "/dev/null"]
        home = root / f"home-{width}"
        bindir = root / f"bin-{width}"
        for directory in (home / "config", home / "state", home / "cache", bindir):
            directory.mkdir(parents=True)
        (bindir / "pere").symlink_to(binary)
        for name in ("xdg-open", "emacsclient"):
            stub = bindir / name
            stub.write_text("#!/bin/sh\nprintf '%s\\n' \"$*\" >> " + shlex.quote(str(root / "open.log")) + "\n")
            stub.chmod(0o700)
        rc = root / f"bashrc-{width}"
        rc.write_text(
            "PS1='<$PWD>$ '\nunset PROMPT_COMMAND\nHISTFILE=/dev/null\n"
            # A short command line, and a marker line before the output, so
            # no output line is joined to a wrapped command line.
            'browse() { echo BEGIN; pere_browse "$@"; echo "STATUS:$? PWD:$PWD"; }\n'
            f"source {shlex.quote(str(REPO / 'shell/bash-session.bash'))}\n"
        )
        env = {key: value for key, value in os.environ.items()
               if not key.startswith("PERE_") and key not in ("BASH_ENV", "PROMPT_COMMAND", "TMUX")}
        env.update(PATH=f"{bindir}:{os.environ['PATH']}", TERM="xterm-256color",
                   XDG_CONFIG_HOME=str(home / "config"), XDG_STATE_HOME=str(home / "state"),
                   XDG_CACHE_HOME=str(home / "cache"), EDITOR="", PERE_EDITOR="")
        env = arm_environment(env)
        self.pane = subprocess.check_output(
            [*self.tmux, "new-session", "-d", "-s", "session", "-x", str(width), "-y", str(HEIGHT),
             "-c", str(self.proj), "-P", "-F", "#{pane_id}",
             f"bash --noprofile --rcfile {shlex.quote(str(rc))} -i"],
            env=env, text=True).strip()
        self.socket_path = Path(self.run("display-message", "-p", "#{socket_path}").strip())
        try:
            self.run("set", "-g", "status", "off")
            self.run("set", "-s", "escape-time", "0")
            self.wait(lambda s: self.prompt_line().startswith(f"<{self.proj}>$"), "first prompt")
        except BaseException:
            self.close()
            raise

    def run(self, *args: str) -> str:
        return subprocess.check_output([*self.tmux, *args], text=True)

    def keys(self, *names: str) -> None:
        """Send tmux key names (Tab, Enter, Down, M-q, C-u ...)."""
        self.run("send-keys", "-t", self.pane, *names)

    def type(self, text: str) -> None:
        self.run("send-keys", "-t", self.pane, "-l", text)

    def hex(self, *codes: str) -> None:
        self.run("send-keys", "-t", self.pane, "-H", *codes)

    def text(self) -> str:
        return self.run("capture-pane", "-p", "-J", "-t", self.pane)

    def alternate(self) -> bool:
        return self.run("display-message", "-p", "-t", self.pane, "#{alternate_on}").strip() == "1"

    def prompt_line(self) -> str:
        return next((line.rstrip() for line in reversed(self.text().splitlines()) if line.startswith("<")), "")

    def wait(self, predicate, what: str, timeout: float = 15.0) -> str:
        due = time.monotonic() + timeout
        while True:
            screen = self.text()
            if predicate(screen):
                return screen
            if time.monotonic() > due:
                raise AssertionError(f"width {self.width}: timed out waiting for {what}\n{screen}")
            time.sleep(0.05)

    def reset(self) -> None:
        """Clear the screen between scenarios, back in the fixture root."""
        self.wait(lambda _: not self.alternate(), "the viewer to exit")
        self.keys("C-u")
        self.type(f"cd -- {shlex.quote(str(self.proj))}; clear")
        self.keys("Enter")
        self.wait(lambda s: s.strip() == f"<{self.proj}>$", "a cleared prompt")
        self.run("clear-history", "-t", self.pane)

    def close(self) -> None:
        subprocess.run([*self.tmux, "kill-server"], capture_output=True)
        # kill-server leaves the socket file behind.
        self.socket_path.unlink(missing_ok=True)


def focused(screen: str, name: str) -> bool:
    return any(line.startswith("›") and name in line for line in screen.splitlines())


def search_for(shell: Shell, query: str, row: str) -> None:
    shell.keys("C-u")
    shell.type(query)
    shell.wait(lambda s: f"Search: {query}" in s and focused(s, row), f"the {row} row focused")


def launch(shell: Shell, how: str) -> None:
    """Start a session: `browse` runs pere_browse, `key` presses M-o on a pending line."""
    if how == "browse":
        shell.type("browse")
        shell.keys("Enter")
    else:
        shell.type(COMMAND)
        shell.keys("M-o")
    shell.wait(lambda s: shell.alternate() and "Search:" in s and "notes.org" in s, "the launcher listing")


def select_in_listing(shell: Shell) -> None:
    """Tab the readme file and the inner directory in the launcher listing."""
    search_for(shell, "readme", "readme.txt")
    shell.keys("Tab")
    shell.wait(lambda s: "1 selected" in s, "the file selection")
    search_for(shell, "inner", "inner/")
    shell.keys("Tab")
    shell.wait(lambda s: "2 selected" in s, "the directory selection")


def select_three(shell: Shell) -> None:
    """Select a file and a directory with Tab, then line 6 of main.rs with S."""
    select_in_listing(shell)
    search_for(shell, "main.rs", "main.rs")
    shell.keys("Enter")
    shell.wait(lambda s: "fn helper()" in s and "Search:" not in s, "main.rs open")
    shell.keys("Down", "Down", "Down", "Down", "Down", "S")
    shell.wait(lambda s: "src/main.rs:6:1 (3 selected)" in s, "the S selection at 6:1")


def to_inner_listing(shell: Shell) -> None:
    """From main.rs: x d, C-l to the parent, then Enter into sub/inner."""
    shell.keys("x", "d")
    shell.wait(lambda s: "Search:" in s and "main.rs" in s and "fn helper" not in s, "the src listing")
    shell.keys("C-l")
    shell.wait(lambda s: "Search:" in s and "notes.org" in s, "the parent listing")
    search_for(shell, "inner", "inner/")
    shell.keys("Enter")
    shell.wait(lambda s: "Search:" in s and "notes.org" not in s and "readme.txt" in s, "the inner listing")


def open_selections(shell: Shell) -> str:
    shell.keys("M-x")
    shell.wait(lambda s: "M-x:" in s, "the M-x prompt")
    shell.type("selections")
    shell.wait(lambda s: "M-x: selections" in s, "the typed command")
    shell.keys("Enter")
    return shell.wait(lambda s: "(Selections)" in s and "pos  src/main.rs:6:1" in s, "*selections*")


def preview_shows(screen: str, text: str) -> bool:
    """TEXT is in the preview: the boxed pane beside the rows when wide (inside
    a │ ... │ frame row), else the pane stacked above a ─ rule at phone width."""
    lines = screen.splitlines()
    rule = next((i for i, line in enumerate(lines) if line.strip() and set(line.strip()) == {"─"}), None)
    if rule is not None:
        return any(text in line for line in lines[:rule])
    return any(line.count("│") >= 2 and text in line.split("│", 1)[1] for line in lines)


def finished(screen: str) -> bool:
    return any(line.startswith("STATUS:") for line in screen.splitlines())


def exit_and_finish(shell: Shell, how: str, keys) -> None:
    keys()
    shell.wait(lambda _: not shell.alternate(), "the viewer to exit")
    if how == "browse":
        shell.wait(finished, "pere_browse to return")


def browse_result(shell: Shell) -> tuple[list[str], str, str]:
    """Printed selection words, status and PWD after a pere_browse run."""
    lines = shell.text().splitlines()
    start = max(i for i, line in enumerate(lines) if line == "BEGIN")
    end = next(i for i in range(start, len(lines)) if lines[i].startswith("STATUS:"))
    printed = [word for line in lines[start + 1:end] for word in shlex.split(line)]
    status, _, pwd = lines[end].partition(" PWD:")
    return printed, status.removeprefix("STATUS:"), pwd


def key_line(shell: Shell, cwd: Path, settled) -> list[str]:
    """Wait for the pending line in CWD, return its inserted words, run it, check PWD."""
    prefix = f"<{cwd}>$ {COMMAND.rstrip()}"
    shell.wait(lambda _: settled(shell.prompt_line(), prefix), f"the pending line in {cwd}")
    line = shell.prompt_line()
    assert line.startswith(prefix), (shell.width, line)
    words = shlex.split(line[len(prefix):])
    shell.keys("C-e")
    shell.type(RUN_SUFFIX)
    shell.keys("Enter")
    screen = shell.wait(finished, "the pending line to run")
    lines = screen.splitlines()
    end = next(i for i in range(len(lines) - 1, -1, -1) if lines[i].startswith("STATUS:"))
    assert lines[end] == f"STATUS:0 PWD:{cwd}", (shell.width, lines[end])
    run = [line[1:-1] for line in lines[:end] if line.startswith("[") and line.endswith("]")]
    assert run == (words or [""]), (shell.width, run, words)
    return words


def resolve(word: str, cwd: Path) -> str:
    path, suffix = word, ""
    if word.endswith(":6:1"):
        path, suffix = word[:-4], ":6:1"
    if path.startswith("~/"):
        path = str(Path.home() / path[2:])
    return os.path.normpath(os.path.join(cwd, path)) + suffix


def check(shell: Shell, name: str, how: str, *, setup, exit_keys, intent: str, cwd: Path, expected: list[str]):
    """Run one scenario: launch by HOW, SETUP, EXIT_KEYS; check the shell after it."""
    shell.reset()
    launch(shell, how)
    setup(shell)
    exit_and_finish(shell, how, lambda: exit_keys(shell))
    if how == "browse":
        printed, status, pwd = browse_result(shell)
        assert status == "0", (name, shell.width, status)
        assert pwd == str(cwd), (name, shell.width, pwd)
        assert shell.prompt_line() == f"<{cwd}>$", (name, shell.width, shell.prompt_line())
        assert printed == expected, (name, shell.width, printed, expected, shell.text())
    elif intent == "cancel":
        # The pending line keeps exactly what was typed before M-o.
        words = key_line(shell, cwd, lambda line, prefix: line == prefix)
        assert words == [], (name, shell.width, words)
    else:
        words = key_line(shell, cwd, lambda line, prefix: line.startswith(prefix) and len(line) > len(prefix))
        assert [resolve(word, cwd) for word in words] == expected, (name, shell.width, words, expected)
        if intent == "quit":
            # Relative to the unchanged directory.
            assert not any(word.startswith(("/", "~")) for word in words), (name, words)
        elif cwd.name == "src":
            assert "main.rs:6:1" in words, (name, words)
    print(f"  {shell.width} {name} ({how}): ok")


def scenarios(shell: Shell) -> None:
    proj = shell.proj
    readme, inner, main = str(proj / "sub/inner/it's readme.txt"), str(proj / "sub/inner"), str(proj / "src/main.rs")
    three = [readme, inner, main + ":6:1"]

    def keys(*names):
        return lambda s: s.keys(*names)

    def in_listing(s):
        select_three(s)
        to_inner_listing(s)

    def content_hit(s):
        # The location comes from a content-search hit; Tab selects it.
        select_in_listing(s)
        search_for(s, "main # answer =", "main.rs")
        s.keys("Tab")
        s.wait(lambda screen: "3 selected" in screen, "the content-search selection")

    for how in ("browse", "key"):
        # (1) x q: the selections, directory unchanged.
        check(shell, "x q", how, setup=select_three, exit_keys=keys("x", "q"),
              intent="quit", cwd=proj, expected=three)
        # (2) Q in a buffer and M-q in the listing: cd, the same selections.
        check(shell, "Q in main.rs", how, setup=select_three, exit_keys=keys("Q"),
              intent="cd", cwd=proj / "src", expected=three)
        check(shell, "M-q in the listing", how, setup=in_listing, exit_keys=keys("M-q"),
              intent="cd", cwd=proj / "sub/inner", expected=three)
        # (3) Esc and C-g in the launcher, and C-M-g in a buffer: nothing changes.
        check(shell, "Esc in the listing", how, setup=content_hit, exit_keys=keys("Escape"),
              intent="cancel", cwd=proj, expected=[])
        check(shell, "C-g in the listing", how, setup=content_hit, exit_keys=keys("C-g"),
              intent="cancel", cwd=proj, expected=[])
        check(shell, "C-M-g in main.rs", how, setup=select_three, exit_keys=lambda s: s.hex("1b", "07"),
              intent="cancel", cwd=proj, expected=[])

    def review_and_remove(s):
        select_three(s)
        screen = open_selections(s)
        assert "file sub/inner/it's readme.txt" in screen and "dir  sub/inner/" in screen, screen
        # The preview follows point: the file, the directory listing, the position's file.
        s.wait(lambda screen: preview_shows(screen, "inner readme"), "the file row's preview")
        s.keys("Down")
        s.wait(lambda screen: preview_shows(screen, "readme.txt") and not preview_shows(screen, "inner readme"),
               "the directory row's preview")
        s.keys("Down")
        s.wait(lambda screen: preview_shows(screen, "let answer = helper() + 1;"), "the position row's preview")
        # DEL removes the directory row.
        s.keys("Up", "BSpace")
        s.wait(lambda screen: "dir  sub/inner/" not in screen and "2 selected" in screen, "DEL to remove the row")

    def opened_then_closed(s):
        select_three(s)
        open_selections(s)
        s.keys("Escape")
        s.wait(lambda screen: "(Rust)" in screen and "(Selections)" not in screen, "*selections* closed")

    for how in ("browse", "key"):
        check(shell, "*selections* DEL then x q", how, setup=review_and_remove, exit_keys=keys("x", "q"),
              intent="quit", cwd=proj, expected=[readme, main + ":6:1"])
        check(shell, "*selections* opened then Q", how, setup=opened_then_closed, exit_keys=keys("Q"),
              intent="cd", cwd=proj / "src", expected=three)
        check(shell, "*selections* opened then C-M-g", how, setup=opened_then_closed,
              exit_keys=lambda s: s.hex("1b", "07"), intent="cancel", cwd=proj, expected=[])


def fixture(root: Path) -> None:
    proj = root / "proj"
    for directory in ("src", "sub/inner", "docs"):
        (proj / directory).mkdir(parents=True)
    (proj / "src/main.rs").write_text(
        "fn helper() -> u32 {\n    41\n}\n\nfn main() {\n"
        "    let answer = helper() + 1;\n    println!(\"answer {answer}\");\n}\n")
    (proj / "notes.org").write_text("* Alpha heading\nAlpha body text.\n* Beta heading\nBeta body.\n")
    # A space and a quote make the printed and inserted quoting matter.
    (proj / "sub/inner/it's readme.txt").write_text("inner readme\n")
    (proj / "docs/guide.md").write_text("# Guide\n")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--widths", default="100,54", help="comma-separated pane widths")
    args = parser.parse_args()
    binary = args.binary.resolve()
    cache = Path.home() / ".cache/peregrine/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="session-shell-", dir=cache) as temporary:
        # The shell reports physical paths ($PWD after cd -P), so resolve symlinks.
        root = Path(temporary).resolve()
        fixture(root)
        for width in (int(value) for value in args.widths.split(",")):
            shell = Shell(root, binary, width)
            try:
                scenarios(shell)
            finally:
                shell.close()
    print("session shell gate: x q, Q, M-q, Esc, C-g, C-M-g and *selections* passed for pere_browse and M-o")


if __name__ == "__main__":
    main()
