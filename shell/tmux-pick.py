#!/usr/bin/env python3
"""Run ov pick in a tmux popup and paste accepted arguments without Enter."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tempfile
import unicodedata

from wcwidth import wcswidth

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("pick_files", HERE / "pick-files.py")
results = importlib.util.module_from_spec(spec)
spec.loader.exec_module(results)


def tmux(*args):
    return subprocess.check_output(["tmux", *args], text=True).rstrip("\n")


def pane_state(pane):
    info = tmux("display-message", "-p", "-t", pane,
                "#{pane_id}\t#{pane_mode}\t#{cursor_x}\t#{cursor_y}\t#{pane_tty}")
    actual, mode, x, y, tty = info.split("\t")
    if actual != pane:
        raise ValueError("target pane changed")
    if mode == "copy-mode":
        x, y, scroll = tmux("display-message", "-p", "-t", pane,
                            "#{copy_cursor_x}\t#{copy_cursor_y}\t#{scroll_position}").split("\t")
        y = str(int(y) - int(scroll))
    line = tmux("capture-pane", "-p", "-t", pane, "-S", y, "-E", y)
    return dict(mode=mode, x=int(x), y=int(y), line=line, tty=tty)


def text_before(line, columns):
    end = 0
    width = 0
    for index in range(1, len(line) + 1):
        candidate_width = wcswidth(line[:index])
        if candidate_width < 0:
            raise ValueError("unsupported control character in pane line")
        if candidate_width > columns:
            break
        width, end = candidate_width, index
    # capture-pane strips spaces: a cursor beyond the retained line is a word boundary.
    return line[:end] if width == columns else ""


def path_token(before):
    match = re.search(r"[\w/$~.@:{}+-]*$", before)
    token = match.group() if match else ""
    return "" if token.startswith("-") else token


def expanded_seed(token):
    seed = token.removeprefix("@")
    if seed.startswith("file://"):
        seed = seed[7:]
    return os.path.expandvars(os.path.expanduser(seed))


def picker_seed(cwd, token):
    seed = expanded_seed(token)
    # Only an explicit directory component changes the search root.
    if "/" not in seed:
        return cwd, seed
    path = seed if os.path.isabs(seed) else os.path.join(cwd, seed)
    directory = os.path.dirname(path)
    while not os.path.isdir(directory):
        parent = os.path.dirname(directory)
        if parent == directory:
            return cwd, seed
        directory = parent
    return directory, path[len(directory.rstrip("/")) + 1:]


def ai_prompt(tty):
    process = subprocess.run(["ps", "-t", tty, "-o", "comm=,args="],
                             capture_output=True, text=True, check=False)
    return process.returncode == 0 and any(word in process.stdout.lower()
                                          for word in ("claude", "codex", "gemini"))


def paste_words(data, cwd, at):
    paths = results.convert(data, preserve_locations=True).split(b"\0")[:-1]
    words = []
    for raw in paths:
        path = raw.decode("utf-8")
        if any(unicodedata.category(char) == "Cc" for char in path):
            raise ValueError("control characters cannot be pasted into a pane")
        if path.startswith(cwd.rstrip("/") + "/"):
            path = path[len(cwd.rstrip("/")) + 1:]
            if path.startswith("-"):
                path = "./" + path
        words.append(shlex.quote(("@" if at else "") + path))
    payload = " ".join(words) + " "
    if len(payload.encode("utf-8")) > 32768:
        raise ValueError("pane insertion exceeds 32 KiB")
    return payload


def inside(context_path):
    context = json.loads(Path(context_path).read_text())
    pane = context["pane"]
    # Check existence before opening the picker as well as before delivery.
    pane_state(pane)
    cwd, query = picker_seed(context["cwd"], context["token"])
    with tempfile.TemporaryFile() as output:
        command = [os.environ.get("OV_PICK_COMMAND", "ov"), "pick", cwd,
                   "--format", "jsonl", "--types", "file,directory,location", "--query", query]
        resume = expanded_seed(context["token"])
        if resume:
            command += ["--resume", resume]
        status = subprocess.run(command, cwd=context["cwd"], stdout=output,
                                check=False).returncode
        if status != 0:
            # Cancellation is a normal popup close, not a tmux run-shell error.
            return 0 if status == 1 else status
        output.seek(0)
        words = paste_words(output.read(results.MAX_BYTES + 1), context["cwd"], context["at"])
    current = pane_state(pane)
    if current != context["state"]:
        raise ValueError("target pane changed while picking; nothing inserted")
    # Prepare bytes before cancelling copy mode or deleting the typed prefix.
    replacement = context["token"] if not current["mode"] else ""
    if current["mode"] == "copy-mode":
        subprocess.run(["tmux", "send-keys", "-t", pane, "-X", "cancel"], check=True)
    elif current["mode"]:
        raise ValueError("target pane is in an unsupported mode")
    commands = []
    if replacement:
        commands += ["send-keys", "-t", pane, *(["BSpace"] * len(replacement)), ";"]
    # One tmux command queue keeps bracket delimiters, text and target together.
    commands += ["send-keys", "-t", pane, "-H", "1b", "5b", "32", "30", "30", "7e", ";",
                 "send-keys", "-t", pane, "-l", "--", words, ";",
                 "send-keys", "-t", pane, "-H", "1b", "5b", "32", "30", "31", "7e"]
    subprocess.run(["tmux", *commands], check=True)
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pane")
    parser.add_argument("--cwd")
    parser.add_argument("--inside", help=argparse.SUPPRESS)
    args = parser.parse_args()
    try:
        if args.inside:
            return inside(args.inside)
        pane = args.pane or tmux("display-message", "-p", "#{pane_id}")
        if not re.fullmatch(r"%[0-9]+", pane):
            raise ValueError("an explicit tmux pane ID is required")
        state = pane_state(pane)
        if state["mode"] not in ("", "copy-mode"):
            raise ValueError("unsupported target pane mode")
        cwd = os.path.abspath(args.cwd or tmux("display-message", "-p", "-t", pane, "#{pane_current_path}"))
        token = path_token(text_before(state["line"], state["x"]))
        context = dict(pane=pane, state=state, cwd=cwd, token=token,
                       at=token.startswith("@") or ai_prompt(state["tty"]))
        columns = int(tmux("display-message", "-p", "#{client_width}"))
        size = "100%" if columns < 220 else "90%"
        # The popup child receives a private file, never shell-interpolated pane text.
        with tempfile.TemporaryDirectory(prefix="ov-tmux-") as scratch:
            context_path = Path(scratch) / "context.json"
            context_path.write_text(json.dumps(context))
            command = shlex.join([sys.executable, str(Path(__file__).resolve()), "--inside", str(context_path)])
            return subprocess.run(["tmux", "display-popup", "-B", "-E", "-w", size, "-h", size,
                                   "-d", cwd, "-T", "Insert file(s)", command], check=False).returncode
    except (OSError, ValueError, UnicodeError, subprocess.SubprocessError) as error:
        print(f"ov tmux: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
