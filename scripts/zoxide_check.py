#!/usr/bin/env python3
"""Exercise native zoxide menus using completed real-terminal frames.

Run with Python supplying pyte, under choom:
    python3 scripts/zoxide_check.py --binary target/debug/pere

The isolated zoxide stub supplies only fixture directories and records every
request. No real zoxide database, user shell or tmux server is touched. Viewer
contexts terminate their private process groups on success and failure.

Visual approval additionally uses the private-tmux recipe in
docs/context/ui-testing.org at widths 100 and 54: source the same fixture/stub
environment, open M-z, then scripts/pane-shot SOCKET PANE SCRATCH/menu.png and
open that image. The completed-frame assertions here complement those shots.
"""
from __future__ import annotations

import argparse
import json
import os
import re
from pathlib import Path
import shutil
import tempfile
import time

from core_event_check import Viewer
from directory_root_toggle_check import prompt_query, prompt_state, TOGGLE_ROOT
from pick_cli_check import Picker


JUMP = b"\x1bz"
CANCEL = b"\x07"


def settle(view: Viewer) -> None:
    view.settle(quiet=.08)
    if isinstance(view, Picker):
        view.quiet()


def menu_open(text: str) -> bool:
    return "Zoxide:" in text or "Zoxide projects:" in text


def wait_menu(view: Viewer) -> None:
    view.wait_for(menu_open, "native zoxide menu")


def menu_prompt_query(view: Viewer, label: str = "Zoxide:") -> str | None:
    """Read the query of a zoxide menu row.

    The menu is an overlay, so its match count is ordinary echo text in the
    default face after a two-column gap, unlike the dimmed count of a directory
    window that prompt_query separates by colour.
    """
    for row in view.rows():
        start = row.find(label)
        if start >= 0:
            query = row[start + len(label) + 1:]
            return re.sub(r"\s{2,}\d+ matches(?: .*)?$", "", query).strip()
    return None


def menu_query(view: Viewer, query: str) -> None:
    view.send(query.encode())
    view.wait_for(lambda text: menu_open(text) and menu_prompt_query(view) == query,
                  f"zoxide query {query!r}")


def choose_target(view: Viewer) -> None:
    menu_query(view, "space target")
    choose_focused(view)


def choose_focused(view: Viewer) -> None:
    view.send(b"\r")


def choose_stem(view: Viewer) -> None:
    view.send(b"\r")
    view.wait_for(lambda text: menu_open(text) and any(
        re.fullmatch(r"(?:\d+ matches.*)?", row.partition("Zoxide:")[2].strip()) is not None
        for row in view.rows() if "Zoxide:" in row), "directory narrowing clears query")
    settle(view)
    view.send(b"\r")


def file_prompt(view: Viewer) -> str | None:
    return next((row for row in view.rows() if "Find file" in row), None)


def wait_listing(view: Viewer, *, file_picker: bool = False, prompt: str = "Search:") -> None:
    view.wait_for(lambda text: not menu_open(text)
                  and (file_prompt(view) is not None if file_picker else prompt in text)
                  and "TARGET_ONE.org" in text and "TARGET_TWO.org" in text
                  and "B_ROOT_ONLY.org" not in text,
                  "chosen directory's exact listing, excluding its project parent")


def fixture(root: Path) -> tuple[Path, Path, Path, dict[str, str], Path]:
    # The picker formats text relative to its process cwd, which the OS
    # resolves through cache symlinks. Use that spelling for fixture paths.
    root = root.resolve()
    project_a = root / "project-a"
    project_b = root / "project-b"
    (project_a / ".git").mkdir(parents=True)
    (project_b / ".git").mkdir(parents=True)
    nested_a = project_a / "nested-a"
    nested_a.mkdir()
    target = project_b / "space target"
    target.mkdir()
    start = nested_a / "start.org"
    start.write_text("* Origin\nZOXIDE_ORIGIN_BODY\n")
    (project_a / "ALPHA_ONE.org").write_text("* First\nALPHA_ONE_BODY\n")
    (project_a / "ALPHA_TWO.org").write_text("* Second\nALPHA_TWO_BODY\n")
    (project_b / "B_ROOT_ONLY.org").write_text("* Parent\nPARENT_ONLY_BODY\n")
    (target / "TARGET_ONE.org").write_text("* First target\nTARGET_ONE_BODY\n")
    (target / "TARGET_TWO.org").write_text("* Second target\nTARGET_TWO_BODY\n")
    (target / "deep").mkdir()
    (target / "deep" / "DEEP_TARGET.org").write_text("* Deep target\nDEEP_TARGET_BODY\n")
    stub_dir = root / "zoxide-bin"
    stub_dir.mkdir()
    choice_file = root / "zoxide-choices"
    choice_file.write_text(f"{target}\n{nested_a}\n")
    log_file = root / "zoxide-calls.jsonl"
    stub = stub_dir / "zoxide"
    stub.write_text(
        "#!/usr/bin/env python3\n"
        "import json,os,sys\n"
        "with open(os.environ['PERE_ZOXIDE_CALLS'],'a') as log:\n"
        "    log.write(json.dumps(sys.argv[1:])+'\\n')\n"
        "if sys.argv[1:] != ['query','--list']:\n"
        "    print('unexpected zoxide invocation',file=sys.stderr)\n"
        "    sys.exit(2)\n"
        "status=int(os.environ.get('PERE_ZOXIDE_STATUS','0'))\n"
        "if status:\n"
        "    print('STUB_QUERY_FAILURE',file=sys.stderr)\n"
        "    sys.exit(status)\n"
        "sys.stdout.buffer.write(open(os.environ['PERE_ZOXIDE_CHOICES'],'rb').read())\n")
    stub.chmod(0o700)
    data_dir = root / "zoxide-data"
    data_dir.mkdir()
    # An unsupported binary version routes choices through the process fallback,
    # so the stub above stays the source of every choice list.
    (data_dir / "db.zo").write_bytes((999).to_bytes(4, "little"))
    environment = {
        "_ZO_DATA_DIR": str(data_dir),
        "PATH": f"{stub_dir}{os.pathsep}{os.environ.get('PATH', '')}",
        "PERE_ZOXIDE_CHOICES": str(choice_file),
        "PERE_ZOXIDE_CALLS": str(log_file),
    }
    return start, project_b, target, environment, log_file


def global_menu(binary: Path, start: Path, width: int, scratch: Path,
                environment: dict[str, str]) -> None:
    scratch.mkdir()
    with Viewer(binary, [start], width, scratch, cwd=start.parent,
                extra_env=environment) as view:
        view.wait_text("ZOXIDE_ORIGIN_BODY")
        view.send(JUMP)
        wait_menu(view)
        if width == 100:
            view.wait_text("space target/")
            settle(view)
            target_row = next(i for i,row in enumerate(view.rows()) if "space target/" in row[:width // 2])
            view.send(f"\x1b[<0;3;{target_row + 1}M\x1b[<0;3;{target_row + 1}m".encode())
            view.wait_text("TARGET_ONE.org")
            # Physical children remain in the existing preview, outside choices.
            for marker in ("TARGET_ONE.org", "TARGET_TWO.org"):
                hits = [row.find(marker) for row in view.rows() if marker in row]
                assert hits and all(column > width // 5 * 2 for column in hits), view.text()
            view.send(f"\x1b[<64;3;{target_row + 1}M".encode())
            view.wait_text("B_ROOT_ONLY.org")
            other_row = next(i for i,row in enumerate(view.rows()) if "nested-a/" in row[:width // 2])
            view.send(f"\x1b[<0;3;{other_row + 1}M\x1b[<0;3;{other_row + 1}m".encode())
            view.wait_text("start.org")
        menu_query(view, "zoxide-check-")
        view.wait_text("2 matches")
        view.send(b"\x15")
        menu_query(view, "TARGET_ONE")
        view.wait_text("0 matches")
        view.send(b"\x15")
        menu_query(view, "nested-a")
        view.send(CANCEL)
        view.wait_for(lambda text: not menu_open(text) and "Search:" not in text
                      and "ZOXIDE_ORIGIN_BODY" in text, "global menu cancellation restores source")
        view.execute("zoxide-jump")
        wait_menu(view)
        choose_target(view)
        wait_listing(view)
        assert prompt_query(view) == "", view.text()
        # Opening from a non-directory buffer preserves ordinary return history.
        view.send(CANCEL)
        view.wait_for(lambda text: "Search:" not in text and "ZOXIDE_ORIGIN_BODY" in text,
                      "accepted global jump returns to source")


def directory_menu(binary: Path, start: Path, width: int, scratch: Path,
                   environment: dict[str, str]) -> None:
    scratch.mkdir()
    with Viewer(binary, [start], width, scratch, cwd=start.parent,
                extra_env=environment) as view:
        view.wait_text("ZOXIDE_ORIGIN_BODY")
        view.send(b"xd")
        view.wait_text("Search:")
        view.send(b"ALPHA\x02")
        view.wait_for(lambda _text: prompt_state(view) == ("ALPHA", 4), "directory query checkpoint")
        before = prompt_state(view)
        view.send(JUMP)
        wait_menu(view)
        prompt = next(row for row in view.rows() if "Zoxide:" in row)
        assert prompt.partition("Zoxide:")[2].strip() == "", prompt
        menu_query(view, "space target")
        view.send(CANCEL)
        view.wait_for(lambda text: not menu_open(text) and prompt_state(view) == before,
                      "directory menu cancellation preserves query and cursor")
        view.send(JUMP)
        wait_menu(view)
        choose_target(view)
        wait_listing(view)
        assert prompt_query(view) == "", view.text()
        view.send(b"TARGET_ONE")
        view.wait_for(lambda _text: prompt_query(view) == "TARGET_ONE", "query before same-root jump")
        view.send(JUMP)
        wait_menu(view)
        choose_target(view)
        wait_listing(view)
        assert prompt_query(view) == "", "same-root jump must start a fresh query"
        view.send(TOGGLE_ROOT)
        view.wait_for(lambda text: "Search:" in text and "B_ROOT_ONLY.org" in text,
                      "jump root policy toggles to the chosen directory's project")
        view.send(TOGGLE_ROOT)
        wait_listing(view)
        view.send(CANCEL)
        view.wait_for(lambda text: "Search:" not in text and "ZOXIDE_ORIGIN_BODY" in text,
                      "directory jump cancellation returns to original source")


def file_menu(binary: Path, start: Path, width: int, scratch: Path,
              environment: dict[str, str]) -> None:
    scratch.mkdir()
    with Viewer(binary, [start], width, scratch, cwd=start.parent,
                extra_env=environment) as view:
        view.wait_text("ZOXIDE_ORIGIN_BODY")
        # x f opens the shared directory mode; the flat project-file picker
        # has its own suspension path under the zoxide menu.
        view.execute("find-project-file")
        view.wait_text("Find file")
        view.send(b"ALPHA")
        view.wait_text("ALPHA_ONE_BODY")
        view.wait_for(lambda _text: "ALPHA" in (file_prompt(view) or ""), "file-picker query checkpoint")
        prompt = file_prompt(view)
        view.send(JUMP)
        wait_menu(view)
        menu_query(view, "space target")
        view.send(CANCEL)
        view.wait_for(lambda text: not menu_open(text) and file_prompt(view) == prompt
                      and "ALPHA_ONE_BODY" in text,
                      "file-picker cancellation restores query and selected preview")
        view.send(JUMP)
        wait_menu(view)
        choose_target(view)
        wait_listing(view, file_picker=True)
        assert "ALPHA" not in (file_prompt(view) or ""), view.text()
        view.send(b"TARGET_ONE")
        view.wait_for(lambda _text: "TARGET_ONE" in (file_prompt(view) or ""), "file query before same-root jump")
        view.send(JUMP)
        wait_menu(view)
        choose_target(view)
        wait_listing(view, file_picker=True)
        assert "TARGET_ONE" not in (file_prompt(view) or ""), "same-root file jump must clear query"
        view.send(TOGGLE_ROOT)
        view.wait_for(lambda text: file_prompt(view) is not None and "B_ROOT_ONLY.org" in text,
                      "file jump root policy uses chosen project")
        view.send(TOGGLE_ROOT)
        wait_listing(view, file_picker=True)
        view.send(CANCEL)
        view.wait_for(lambda text: file_prompt(view) is None and "ZOXIDE_ORIGIN_BODY" in text,
                      "file-picker cancellation restores original source")


def errors(binary: Path, start: Path, width: int, scratch: Path,
           environment: dict[str, str]) -> None:
    scratch.mkdir()
    empty = scratch / "empty-choices"
    empty.write_bytes(b"")
    missing_tools = scratch / "tools-without-zoxide"
    missing_tools.mkdir()
    for name in ("git", "rg", "delta"):
        command = shutil.which(name)
        if command is not None:
            (missing_tools / name).symlink_to(command)
    empty_native = scratch / "empty-native"
    empty_native.mkdir()
    (empty_native / "db.zo").write_bytes((3).to_bytes(4, "little") + bytes(8))
    fallback_failed = "Zoxide fallback (UnsupportedFormat) failed"
    cases = (
        ("no-db", {"_ZO_DATA_DIR": str(scratch / "absent-db")}, "No zoxide history found"),
        ("native-empty", {"_ZO_DATA_DIR": str(empty_native)}, "Zoxide returned no directories"),
        ("failed", {"PERE_ZOXIDE_STATUS": "7"}, fallback_failed),
        ("empty", {"PERE_ZOXIDE_CHOICES": str(empty)}, "Zoxide returned no directories"),
        ("missing", {"PATH": str(missing_tools)}, fallback_failed),
    )
    for name, override, expected in cases:
        case = scratch / name
        case.mkdir()
        with Viewer(binary, [start], width, case, cwd=start.parent,
                    extra_env={**environment, **override}) as view:
            view.wait_text("ZOXIDE_ORIGIN_BODY")
            view.send(JUMP)
            wait_menu(view)
            view.wait_text(expected)
            assert view.process.poll() is None, "query failure closed the viewer"
            view.send(CANCEL)
            view.wait_for(lambda text: not menu_open(text) and "ZOXIDE_ORIGIN_BODY" in text,
                          f"{name} query cancellation restores source")
        with Picker(binary, [str(start.parent), "--query", "start.org"], width,
                    scratch / f"pick-{name}", start.parent,
                    extra_env={**environment, **override}) as view:
            view.wait_text("ZOXIDE_ORIGIN_BODY")
            view.send(b"\t")
            view.wait_text("1 selected")
            view.send(JUMP)
            wait_menu(view)
            view.wait_text(expected)
            settle(view)
            view.send(CANCEL)
            view.wait_for(lambda text: not menu_open(text) and "1 selected" in text,
                          f"{name} query cancellation restores standalone collection")
            view.send(b"\r")
            assert view.finish() == b"start.org\n"
    stale = scratch / "stale-choices"
    stale.write_text(str(scratch / "gone target") + "\n")
    case = scratch / "stale"
    case.mkdir()
    with Viewer(binary, [start], width, case, cwd=start.parent,
                extra_env={**environment, "PERE_ZOXIDE_CHOICES": str(stale)}) as view:
        view.wait_text("ZOXIDE_ORIGIN_BODY")
        view.send(JUMP)
        wait_menu(view)
        menu_query(view, "gone target")
        choose_focused(view)
        view.wait_text("Directory unavailable")
        assert menu_open(view.text()), "invalid directory acceptance departed the menu"
        view.send(CANCEL)
        view.wait_for(lambda text: not menu_open(text) and "ZOXIDE_ORIGIN_BODY" in text,
                      "invalid destination cancellation restores source")
    with Picker(binary, [str(start.parent), "--query", "start.org"], width,
                scratch / "pick-stale", start.parent,
                extra_env={**environment, "PERE_ZOXIDE_CHOICES": str(stale)}) as view:
        view.wait_text("ZOXIDE_ORIGIN_BODY")
        view.send(JUMP)
        wait_menu(view)
        menu_query(view, "gone target")
        choose_focused(view)
        view.wait_text("Directory unavailable")
        settle(view)
        view.send(CANCEL)
        view.wait_for(lambda text: not menu_open(text) and prompt_query(view) == "start.org",
                      "invalid destination restores standalone root and query")
        view.send(b"\r")
        assert view.finish() == b"start.org\n"


def standalone_menu(binary: Path, start: Path, target: Path, width: int,
                    scratch: Path, environment: dict[str, str]) -> None:
    with Picker(binary, [str(start.parent), "--query", "start.org", "--format", "jsonl"],
                width, scratch / "mixed", start.parent, extra_env=environment) as view:
        view.wait_text("ZOXIDE_ORIGIN_BODY")
        view.send(b"\t")
        view.wait_text("1 selected")
        view.send(b"\x15# ZOXIDE_ORIGIN_BODY")
        view.wait_text("ZOXIDE_ORIGIN_BODY")
        view.send(b"\t")
        view.wait_text("2 selected")
        view.send(b"\x02")
        view.wait_for(lambda _text: prompt_state(view)[1] == len("# ZOXIDE_ORIGIN_BODY") - 1,
                      "standalone query cursor checkpoint")
        before = prompt_state(view)
        view.send(JUMP)
        wait_menu(view)
        menu_query(view, "space target")
        settle(view)
        view.send(CANCEL)
        view.wait_for(lambda text: not menu_open(text) and prompt_state(view) == before
                      and "2 selected" in text, "standalone menu cancellation restores collection and query")
        view.execute("zoxide-jump")
        wait_menu(view)
        choose_target(view)
        wait_listing(view)
        assert prompt_query(view) == "", view.text()
        view.wait_text("2 selected")
        settle(view)
        view.send(b"deep")
        view.wait_for(lambda _text: prompt_query(view) == "deep", "query before same-root jump")
        view.send(JUMP)
        wait_menu(view)
        choose_target(view)
        wait_listing(view)
        assert prompt_query(view) == "", view.text()
        view.send(b"deep")
        view.wait_text("DEEP_TARGET.org")
        view.send(b"\t")
        view.wait_text("3 selected")
        view.send(b"\x15TARGET_ONE")
        view.wait_text("TARGET_ONE_BODY")
        view.send(b"\t")
        view.wait_text("4 selected")
        settle(view)
        view.execute("picker-accept")
        records = [json.loads(line) for line in view.finish().splitlines()]
        assert [record["kind"] for record in records] == ["file", "location", "directory", "file"], records
        assert [record["path"] for record in records] == [str(start), str(start), str(target / "deep"),
                                                         str(target / "TARGET_ONE.org")], records
        assert records[1]["line"] == 2 and records[1]["column"] == 1, records
    for output_format in ("text", "paths0"):
        with Picker(binary, [str(start.parent), "--single", "--types", "file", "--format", output_format],
                    width, scratch / output_format, start.parent, extra_env=environment) as view:
            view.wait_text("start.org")
            view.send(JUMP)
            wait_menu(view)
            choose_target(view)
            wait_listing(view, prompt="Files:")
            settle(view)
            view.send(b"TARGET_ONE")
            view.wait_text("TARGET_ONE_BODY")
            view.send(b"\r")
            separator = b"\0" if output_format == "paths0" else b"\n"
            assert view.finish() == os.fsencode(target / "TARGET_ONE.org") + separator
    # Hold content preparation so Enter is definitely deferred when M-z arrives.
    # Releasing that old query must not finish picking after menu cancellation.
    held = scratch / "held-rg"
    held.mkdir()
    hold, started = held / "hold", held / "started"
    hold.touch()
    wrapper = held / "rg"
    wrapper.write_text("#!/bin/sh\ncase \"$*\" in\n *--files-with-matches*)\n"
                       " : > \"$PERE_RG_STARTED\"\n"
                       " while [ -e \"$PERE_RG_HOLD\" ]; do sleep 0.02; done;;\nesac\n"
                       "exec \"$PERE_RG_REAL\" \"$@\"\n")
    wrapper.chmod(0o700)
    gated_environment = {**environment, "PATH": f"{held}{os.pathsep}{environment['PATH']}",
                         "PERE_RG_REAL": shutil.which("rg"), "PERE_RG_HOLD": str(hold),
                         "PERE_RG_STARTED": str(started)}
    with Picker(binary, [str(start.parent), "--query", "start.org"], width,
                scratch / "pending", start.parent, extra_env=gated_environment) as view:
        view.wait_text("ZOXIDE_ORIGIN_BODY")
        query = "start.org # ZOXIDE_ORIGIN_BODY"
        view.send(b"\x15" + query.encode())
        deadline = time.monotonic() + 8
        while not started.exists() and time.monotonic() < deadline:
            view._read_frame(min(deadline, time.monotonic() + 0.1))
        assert started.exists(), f"content query was not held\n{view.text()}"
        view.send(b"\r" + JUMP)
        wait_menu(view)
        settle(view)
        hold.unlink()
        view.send(CANCEL)
        view.wait_for(lambda text: not menu_open(text) and prompt_query(view) == query
                      and "ZOXIDE_ORIGIN_BODY" in text,
                      "pending acceptance stays cancelled after menu closes")
        settle(view)
        view.execute("picker-cancel")
        assert view.finish(status=1) == b""


def standalone_root_acceptance(binary: Path, start: Path, target: Path, width: int,
                               scratch: Path, environment: dict[str, str]) -> None:
    for output_format in ("jsonl", "paths0"):
        with Picker(binary, [str(start.parent), "--single", "--types", "directory",
                             "--format", output_format], width,
                    scratch / ("root-" + output_format), start.parent,
                    extra_env=environment) as view:
            view.wait_text("Directories:")
            view.send(JUMP)
            wait_menu(view)
            choose_target(view)
            wait_listing(view, prompt="Directories:")
            settle(view)
            view.send(b"\r")
            output = view.finish()
            if output_format == "jsonl":
                record = json.loads(output)
                assert record["kind"] == "directory", record
                assert record["path"] == str(target), record
            else:
                assert output == os.fsencode(target) + b"\0", output


def standalone_launch(binary: Path, start: Path, target: Path, width: int,
                      scratch: Path, environment: dict[str, str]) -> None:
    for output_format in ("jsonl", "paths0"):
        with Picker(binary, ["--zoxide", "--query", "space target", "--single",
                             "--types", "directory", "--format", output_format], width,
                    scratch / output_format, start.parent, extra_env=environment) as view:
            wait_menu(view)
            view.wait_text("space target")
            settle(view)
            choose_focused(view)
            wait_listing(view, prompt="Directories:")
            view.send(b"\r")
            output = view.finish()
            if output_format == "jsonl":
                record = json.loads(output)
                assert record["kind"] == "directory", record
                assert record["path"] == str(target), record
            else:
                assert output == os.fsencode(target) + b"\0", output
    for name, key in (("escape", b"\x1b"), ("cancel", b"\x07"),
                      ("empty", b"\x07")):
        query = "no-such-zoxide-target" if name == "empty" else ""
        with Picker(binary, ["--zoxide", "--single", "--query", query], width,
                    scratch / name, start.parent, extra_env=environment) as view:
            wait_menu(view)
            if name == "empty":
                view.send(b"\r")
                settle(view)
                assert view.process.poll() is None
            view.send(key)
            assert view.finish(status=1) == b""


def standalone_command(binary: Path, start: Path, target: Path, width: int,
                       scratch: Path, environment: dict[str, str]) -> None:
    """`pere zoxide`: Enter prints the focused directory; M-RET continues into
    its listing, where Enter on the focused root prints it."""
    launch = 'binary=$1; shift 2; exec "$binary" zoxide "$@"'
    for name, keys in (("enter", ()), ("meta-enter", (b"\x1b\r",))):
        with Picker(binary, ["--format", "jsonl", "space target"], width,
                    scratch / name, start.parent, shell=launch,
                    extra_env=environment) as view:
            wait_menu(view)
            view.wait_text("space target")
            settle(view)
            if keys:
                view.send(keys[0])
                wait_listing(view, prompt="Directories:")
                settle(view)
            view.send(b"\r")
            record = json.loads(view.finish())
            assert record["kind"] == "directory" and record["path"] == str(target), record


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/pere"))
    args = parser.parse_args()
    cache = Path.home() / ".cache/peregrine/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="zoxide-check-", dir=cache) as temporary:
        root = Path(temporary)
        start, _project, target, environment, log = fixture(root)
        for width in (100, 54):
            global_menu(args.binary.resolve(), start, width, root / f"global-{width}", environment)
            directory_menu(args.binary.resolve(), start, width, root / f"directory-{width}", environment)
            file_menu(args.binary.resolve(), start, width, root / f"file-{width}", environment)
            errors(args.binary.resolve(), start, width, root / f"errors-{width}", environment)
            standalone_menu(args.binary.resolve(), start, target, width, root / f"standalone-{width}", environment)
            standalone_root_acceptance(args.binary.resolve(), start, target, width,
                                       root / f"root-{width}", environment)
            standalone_launch(args.binary.resolve(), start, target, width,
                              root / f"launch-{width}", environment)
            standalone_command(args.binary.resolve(), start, target, width,
                               root / f"command-{width}", environment)
            print(f"zoxide {width}x30: native preview, source/directory/file menus, fresh roots and cancellation passed")
        requests = [json.loads(line) for line in log.read_text().splitlines()]
        assert requests and all(request == ["query", "--list"] for request in requests), requests


if __name__ == "__main__":
    main()
