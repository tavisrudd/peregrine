#!/usr/bin/env python3
"""Check that every frame peregrine paints is one consistent state.

Runs the viewer in a pseudo-terminal, scrolls with held arrow keys, page keys
and the wheel (the scroll run), shows and hides drawers and folds and unfolds
headings (the folds run), jumps far with a search typed and stepped and to
the ends (the jumps run), narrows to a heading in the middle of the file and
then shows and hides drawers, folds and sets fold levels inside the narrowing
(the narrow run), gives fold, drawer and narrowing keys in bursts right
after a resize or another fold key, while the buffer restages (the stage
run), and keeps the raw terminal bytes. The bytes are
split at the end of each synchronized update (DEC mode 2026), replayed into
a virtual screen (pyte), and every frame is checked:

- one scroll offset: the content rows are one contiguous slice of the
  document as `--print --pretty` renders it at the same width;
- one current line once point has moved, and in a source file it sits on
  the line the echo area's position names;
- in Org and Markdown the header is the same in every frame with the same
  offset, current row and anchor phase (the header follows the top row
  while the viewer scrolls fast and point at rest; frames the clock cannot
  place in either phase are not compared); in a source file the
  header never names a symbol point has left (from the `--tree` outline).
  Either may differ only while the header holds a shrinking breadcrumb: the
  header the frame before showed, while the viewer scrolls fast (scroll keys
  within the fast-scroll gap), for at most the hold;
- a row has the same colours in every frame at the same offset (its syntax
  colour never lags its text, and a row is never drawn plain after it was
  drawn coloured, or plain before its colour arrives, as after a jump); a
  row a search match covers is left out, since the match face colours it;
- nothing is drawn outside a synchronized update;
- in the narrow run, once narrowed, no frame shows a row that only the text
  outside the narrowed subtree has (a row of `--print --pretty` that
  `--print --pretty --jump line:N --zoom` lacks);
- no frame echoes a key turned away ("Still loading");
- the stage run ends on the same screen as its keys given one at a time,
  each after an input and accepted-frame barrier, so no key given during a
  stage is lost or runs out of order;
- in the folds, narrow and stage runs, a key pressed alone moves point at most
  once: from the frame it lands on to the next key, the current line leaves
  its text at most once (a fold mark at the end of a heading aside), so a
  large file's preview of a staged fold change shows point where the final
  view does. The generated Org file is too small to stage; pass a file over
  64 KiB with `--org`, such as the C1 review report, to exercise it.

In the folds, narrow and stage runs only the current line (and the narrowing) is
checked, since folds change which rows exist.

Needs pyte; run it through the repository's Nix Python, for example:

    nix shell --impure --expr \
      'with import <nixpkgs> {}; python3.withPackages (p: [ p.pyte ])' \
      --command python3 scripts/frame_check.py --binary target/release/pere

Exits non-zero when any frame is inconsistent and prints each finding.
"""

from __future__ import annotations

import argparse
from collections import Counter, defaultdict
from dataclasses import dataclass, field
import fcntl
import hashlib
import json
import os
from fixture_cache import arm_environment
from pathlib import Path
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
import unittest

import pyte
from wcwidth import wcwidth

ROOT = Path(__file__).resolve().parent.parent
FRAME_BEGIN = b"\x1b[?2026h"
FRAME_END = b"\x1b[?2026l"
# SELECTED_LINE and SEARCH_SELECTED_LINE in crates/pere-core/src/faces.rs.
CURRENT_LINE_BG = {"262626", "303030"}
MODELINE_BG = "222222"
# SEARCH_MATCH and SEARCH_CURRENT_MATCH: a search's faces over a row's text.
MATCH_BG = {"387aa7", "8b0000"}
POSITION = re.compile(r"(\d+)/(\d+)")
# The echo of a key the viewer turned away while it restaged.
REFUSED = "Still loading"
# The mark a folded heading's row ends with (src/render.rs): a fold change
# redraws it without moving point.
FOLD_MARK = re.compile(r" [⤷…↴]$")
# HEADER_HOLD and FAST_SCROLL_GAP in src/tui/header_line.rs, and how late the
# checker may see a frame or a key against the viewer's clock.
HOLD_S = 0.25
FAST_GAP_S = 0.1
# The large Rust document: src/tui.rs as it stood before its inline tests
# moved to src/tui/tests/ (C501), read from Git so the workload stays the
# same size from any later revision.
RUST_BASELINE = "c6416e1d"
CLOCK_SLACK_S = 0.05

KEYS = {
    "held-down": b"\x1b[B",
    "held-up": b"\x1b[A",
    "page-down": b"\x1b[6~",
    "page-up": b"\x1b[5~",
    "wheel-down": b"\x1b[<65;4;8M",
    "wheel-up": b"\x1b[<64;4;8M",
    "drawers": b"d",
    # Outline entries: RET follows a link; it does not fold.
    "fold": b"\x1bxoutline-hide-entry\r",
    "unfold": b"\x1bxoutline-show-entry\r",
    "fold-children": b"\x1b[1;3C",
    "unfold-children": b"\x1b[1;3D",
    "end": b"ge",
    "start": b"gs",
    "search-next": b"\x13",
    # RET accepts the active isearch, rather than invoking org-enter.
    "search-accept": b"\r",
    "narrow": b"z",
    "levels-1": b"f1",
    "levels-0": b"f0",
    "tab": b"\t",
    "shifttab": b"\x1b[Z",
}
# Not keys: the terminal narrows by NARROWER columns, or is set back to its
# width. The viewer restages the whole buffer at the new width.
RESIZES = ("narrower", "wider")
NARROWER = 6
# (key, repeats, interval in seconds): held keys faster than a frame, pages
# at a typing pace, wheel ticks in a fast burst.
RUNS = [
    ("held-down", 150, 0.012),
    ("held-up", 60, 0.012),
    ("page-down", 12, 0.05),
    ("page-up", 6, 0.05),
    ("wheel-down", 80, 0.008),
    ("wheel-up", 40, 0.008),
    ("held-down", 40, 0.03),
]
# Re-renders that keep point, from a heading, a body line and a drawer line:
# drawers shown and hidden (slowly and as a quick double press), folds.
FOLD_STEPS = [
    ("drawers", 2, 0.05),
    ("drawers", 1, 0.0),
    ("drawers", 1, 0.0),
    ("fold", 1, 0.0),
    ("unfold", 1, 0.0),
    ("fold", 1, 0.0),
    ("unfold", 1, 0.0),
    ("fold-children", 1, 0.0),
    ("unfold-children", 1, 0.0),
]
FOLD_RUNS = [
    ("page-down", 3, 0.05),
    ("held-down", 2, 0.05),
    *FOLD_STEPS,
    ("held-down", 1, 0.05),
    *FOLD_STEPS,
    ("drawers", 1, 0.0),
    ("held-down", 3, 0.05),
    *FOLD_STEPS,
]

# Narrowed to the heading the viewer opens on (`--jump line:N`): drawers
# shown and hidden at its top and at its end, where the text after the
# narrowing would fit on screen, folds and fold levels, each of which
# re-renders (a large file stages it behind a viewport preview).
NARROW_RUNS = [
    ("narrow", 1, 0.05),
    ("drawers", 1, 0.0),
    ("drawers", 1, 0.0),
    ("end", 1, 0.1),
    ("drawers", 1, 0.0),
    ("drawers", 1, 0.0),
    ("drawers", 2, 0.05),
    ("held-up", 3, 0.05),
    ("fold-children", 1, 0.0),
    ("unfold-children", 1, 0.0),
    ("levels-1", 1, 0.0),
    ("levels-0", 1, 0.0),
]

# Fold, drawer and narrowing keys given while the buffer restages: a tuple
# of keys is a burst, written back to back, right after a resize or after
# another fold key. Each such key waits for the stage and then runs, so the
# run ends on the screen the same keys give one at a time (`check` compares
# the two), and no frame is refused ("Still loading") or mixes states.
STAGE_RUNS = [
    ("page-down", 3, 0.05),
    (("narrower", "levels-1"), 1, 0.0),
    (("wider", "tab"), 1, 0.0),
    (("narrower", "narrow"), 1, 0.0),
    (("wider", "narrow"), 1, 0.0),
    (("fold", "levels-0"), 1, 0.0),
    (("drawers", "shifttab"), 1, 0.0),
    (("narrower", "shifttab", "held-down", "fold"), 1, 0.0),
    (("wider", "drawers", "levels-0"), 1, 0.0),
]


def without_drawers(runs: list) -> list:
    """`runs` minus the drawers key, for modes that do not bind it (Markdown)."""
    kept = []
    for keys, repeats, interval in runs:
        if isinstance(keys, tuple):
            keys = tuple(key for key in keys if key != "drawers")
            if keys:
                kept.append((keys, repeats, interval))
        elif keys != "drawers":
            kept.append((keys, repeats, interval))
    return kept


def one_at_a_time(runs: list) -> list:
    """`runs` with each burst's keys given one at a time, each settled."""
    return [
        step for keys, repeats, interval in runs
        for step in ([(key, 1, 0.0) for key in keys] if isinstance(keys, tuple) else [(keys, repeats, interval)])
    ]


def written(runs: list) -> list[bool]:
    """For each key `capture` writes, whether it was written alone: one
    repeat, not in a burst, and the run settles after it."""
    return [
        repeats == 1 and not isinstance(keys, tuple)
        for keys, repeats, _ in runs
        for _ in range(repeats)
        for _ in (keys if isinstance(keys, tuple) else (keys,))
    ]


# Jumps far through a file: a search that moves point as it is typed (a name
# not in KEYS is typed as it is) and stepped, then the ends. Each lands on
# rows not highlighted yet in a source file too large for the idle
# whole-file pass.
JUMP_RUNS = [
    *((char, 1, 0.05) for char in "/hold_for"),
    ("search-next", 4, 0.1),
    ("search-accept", 1, 0.05),
    ("end", 1, 0.1),
    ("start", 1, 0.1),
    ("page-down", 2, 0.05),
]


def org_fixture(path: Path) -> None:
    """An Org file with headings, tables and Babel blocks long enough to scroll through."""
    with path.open("w") as out:
        out.write("#+TITLE: Frame check\n")
        for index in range(24):
            out.write(
                f"* TODO Item {index}\n"
                f":PROPERTIES:\n:ID: frame-check-{index}\n:END:\n"
                ":LOGBOOK:\n- Note taken on [2026-09-29 Tue 10:00]\n:END:\n"
                "A short paragraph before the table and source block, with *emphasis*,\n"
                "=inline code= and a [[https://example.com][link]].\n\n"
                "| Field | Evidence | Decision |\n"
                "|-------+----------+----------|\n"
                f"| case-{index} | A cell wide enough to wrap at phone width, with =code=. | Keep. |\n\n"
                "#+begin_src rust\n"
                f"fn case_{index}(input: usize) -> usize {{\n"
                "    let mut value = input;\n"
            )
            for line in range(30 if index % 4 == 0 else 6):
                out.write(f"    value = value.saturating_add({line}); // block {index}, line {line}\n")
            out.write("    value\n}\n#+end_src\n\n")


@dataclass
class Frame:
    index: int
    at: float
    rows: list[str]
    fg: list[tuple[str, ...]]
    bg: list[tuple[str, ...]]
    # The first body row: 1 under a header row, 0 when the frame has none
    # (`place_body` decides).
    top: int = 1
    cells: tuple = ()
    cursor: tuple = ()
    margins: tuple | None = None
    end: int = 0

    @property
    def header(self) -> str:
        """The header row's text; empty when the frame has no header."""
        return self.rows[0] if self.top else ""


@dataclass
class Report:
    name: str
    frames: int = 0
    findings: list[str] = field(default_factory=list)
    unknown_rows: int = 0
    content_rows: int = 0
    held: int = 0
    # Frames with wrapped source rows, which the truncating reference cannot place.
    wrapped: int = 0

    def add(self, frame: Frame, kind: str, detail: str) -> None:
        self.findings.append(f"{self.name} frame {frame.index}: {kind}: {detail}")


@dataclass
class Capture:
    raw: bytes
    # (length of the output after a read, when it was read)
    reads: list[tuple[int, float]]
    # when each key was written
    keys: list[float]
    checkpoints: list[int] = field(default_factory=list)
    input_raw: bytes = b""
    barriers: list[dict] = field(default_factory=list)


def validate_barrier(result: dict, frame: str, epoch: str, through: int,
                     previous: dict | None) -> int:
    if (result.get("frame") != frame or result.get("input_epoch") != epoch
            or result.get("through_byte") != str(through)
            or result.get("admitted_through_byte") != str(through)
            or result.get("image") not in ("presented", "retained")):
        raise AssertionError(f"invalid barrier identity: {result}")
    try:
        serial = int(result["presentation_serial"])
        output = int(result["output_through_byte"])
        output_epoch = result["output_epoch"]
        if serial < 0 or output < 0 or not isinstance(output_epoch, str) or not output_epoch:
            raise ValueError("invalid output witness")
    except (KeyError, ValueError, TypeError) as error:
        raise AssertionError(f"invalid output witness: {result}") from error
    if previous:
        if (output_epoch != previous["output_epoch"]
                or output < int(previous["output_through_byte"])
                or serial < int(previous["presentation_serial"])):
            raise AssertionError(f"stale barrier witness: {result}")
        if (through > int(previous["through_byte"]) and result["image"] == "presented"
                and serial == int(previous["presentation_serial"])):
            raise AssertionError(f"changed result has stale presentation: {result}")
    return output


def wait_for_output(through: int, size, read, poll, deadline: float, now=time.monotonic) -> None:
    while size() < through:
        if poll() is not None or now() >= deadline:
            raise AssertionError("accepted output prefix did not arrive")
        read(deadline)


def capture(binary: Path, document: Path, width: int, height: int, runs: list,
            args: list[str] = (), env_override: dict[str, str | None] | None = None,
            failure_dump: tuple[Path, str] | None = None, *, launch: list[str] = (),
            pass_fds: tuple[int, ...] = (), local_resource: bool = False,
            before_run=None, after_barrier=None) -> Capture:
    """Run the viewer through every scroll run and return the bytes it wrote, with times.

    `launch` prefixes the viewer command (a pinned counter, say) and
    `pass_fds` keeps that prefix's descriptors open. With `local_resource`
    the controller resolves its URI to `document` on disk. `before_run(index)`
    runs before each run's first key; `after_barrier(index, output)` runs
    after its barrier, and returning true asks for another barrier, for state
    the barrier does not cover such as detached discovery.
    """
    from frontend_startup_check import Provider

    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", height, width, 0, 0))

    def child() -> None:
        os.setsid()
        fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

    env = {key: value for key, value in os.environ.items() if key not in ("TMUX", "TMUX_PANE")}
    env["TERM"] = "xterm-256color"
    for name, value in (env_override or {}).items():
        if value is None:
            env.pop(name, None)
        else:
            env[name] = value
    env = arm_environment(env)
    provider = Provider()
    provider.uri = "test:observer" + document.suffix
    if local_resource:
        dispatch = provider.dispatch

        def resolve_locally(message):
            if message.get("method") == "fs.resolve":
                provider.send({"id": message["id"], "result": {
                    "uri": "file:" + str(document.resolve()), "target": provider.target}})
                return True
            return dispatch(message)
        provider.dispatch = resolve_locally
    if args:
        if len(args) != 2 or args[0] != "--jump" or not args[1].startswith("line:"):
            raise ValueError(f"unsupported observer startup arguments: {args}")
        provider.target = {"line": int(args[1][5:])}
    process = subprocess.Popen(
        [*launch, str(binary), "--tui", "--frontend-fd", str(provider.child.fileno()), provider.uri],
        stdin=slave,
        stdout=slave,
        stderr=slave,
        env=env,
        preexec_fn=child,
        pass_fds=(provider.child.fileno(), *pass_fds),
    )
    os.close(slave)
    provider.child.close()
    provider.initialize(owns_pty_input=True)
    provider.nonblocking()
    output = bytearray()
    raw_input = bytearray()
    replies: dict[str, dict] = {}
    seen_replies: set[str] = set()
    barriers: list[dict] = []
    reads: list[tuple[int, float]] = []
    keys: list[float] = []
    checkpoints: list[int] = []

    def read(until: float) -> bool:
        ready, writable, _ = select.select([master, provider.peer],
            [provider.peer] if provider.pending_output else [], [], max(0, until - time.monotonic()))
        if not ready and not writable:
            return False
        if writable:
            provider.flush_pending()
        if master in ready:
            chunk = os.read(master, 1 << 20)
            if not chunk:
                raise EOFError("frame capture terminal EOF")
            output.extend(chunk)
            reads.append((len(output), time.monotonic()))
        if provider.peer in ready:
            for message in provider.receive_ready():
                if message.get("method") == "fs.read":
                    mime = {".org": "text/org", ".md": "text/markdown", ".rs": "text/x-rust"}.get(document.suffix, "text/plain")
                    provider.read_result(message, mime, text=document.read_text(), name=document.name)
                elif "id" in message:
                    if message["id"] in seen_replies:
                        raise AssertionError("duplicate controller reply")
                    seen_replies.add(message["id"])
                    replies[message["id"]] = message
                else:
                    raise AssertionError(f"unexpected controller message: {message}")
        return True

    def observe(until: float) -> None:
        # This is a fixed observation window, not a quiet wait.
        while time.monotonic() < until:
            read(until)

    def wait_reply(request_id: str, deadline: float) -> dict:
        while request_id not in replies:
            if process.poll() is not None or time.monotonic() >= deadline:
                raise AssertionError(f"controller request {request_id} timed out or viewer exited")
            read(deadline)
        reply = replies.pop(request_id)
        if "error" in reply:
            raise AssertionError(f"controller request {request_id} failed: {reply['error']}")
        return reply["result"]

    def barrier(timeout: float) -> None:
        request_id = f"controller:barrier{len(barriers)}"
        expected = len(raw_input)
        barriers.append({"request": request_id, "session": session, "connection": connection,
                         "requested_input": str(expected),
                         "requested_geometry": {"columns": columns, "rows": height}})
        provider.send({"id": request_id, "method": "ui.frame_barrier", "params": {
            "session": session, "connection": connection, "frame": frame_id,
            "input": {"epoch": input_epoch, "through_byte": str(expected)},
            "timeout_ms": min(30000, int(timeout * 1000)),
            "geometry": {"columns": columns, "rows": height}}})
        deadline = time.monotonic() + timeout
        result = wait_reply(request_id, deadline)["barrier"]
        through = validate_barrier(result, frame_id, input_epoch, expected,
                                   barriers[-2] if len(barriers) > 1 else None)
        wait_for_output(through, lambda: len(output), read, process.poll, deadline)
        barriers[-1].update(result)
        checkpoints.append(through)

    def write(key: str) -> None:
        nonlocal columns
        keys.append(time.monotonic())
        if key in RESIZES:
            # Sets the terminal's size; the kernel signals the viewer.
            columns = width - NARROWER if key == "narrower" else width
            fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", height, columns, 0, 0))
        else:
            remaining = KEYS.get(key) or key.encode()
            while remaining:
                count = os.write(master, remaining)
                if count <= 0:
                    raise EOFError("frame capture input write failed")
                raw_input.extend(remaining[:count])
                remaining = remaining[count:]

    try:
        initialized = wait_reply("controller:init", time.monotonic() + 30)
        if "frame-barrier" not in initialized["capabilities"]:
            raise AssertionError("controller does not support frame barrier")
        session, connection = initialized["session"], initialized["connection"]
        frame_id = initialized["frames"][0]["id"]
        input_epoch = initialized["input_epoch"]
        columns = width
        barrier(30)
        checkpoints.clear()
        for index, (key, repeats, interval) in enumerate(runs):
            if before_run:
                before_run(index)
            for _ in range(repeats):
                for burst_key in key if isinstance(key, tuple) else (key,):
                    write(burst_key)
                observe(time.monotonic() + interval)
            barrier(10)
            while after_barrier and after_barrier(index, bytes(output)):
                observe(time.monotonic() + .02)
                barrier(10)
    except Exception as error:
        if failure_dump:
            directory, name = failure_dump
            partial = Capture(bytes(output), reads, keys, checkpoints, bytes(raw_input), barriers)
            dump_capture(directory, name, partial, [])
            (directory / f"{name}.failure.txt").write_text(f"{type(error).__name__}: {error}\n")
        raise
    finally:
        process.send_signal(signal.SIGTERM)
        try:
            process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        os.close(master)
        provider.close()
    return Capture(bytes(output), reads, keys, checkpoints, bytes(raw_input), barriers)


def frames(captured: Capture, width: int, height: int, report: Report,
           snapshot_cells: bool = False) -> list[Frame]:
    """Replay the bytes and snapshot the screen at the end of each synchronized update."""
    raw = captured.raw
    screen = pyte.Screen(width, height)
    stream = pyte.ByteStream(screen)
    result = []
    position = 0
    while True:
        end = raw.find(FRAME_END, position)
        if end < 0:
            break
        end += len(FRAME_END)
        chunk = raw[position:end]
        begin = chunk.find(FRAME_BEGIN)
        outside = chunk[:begin] if begin >= 0 else chunk
        # Only mode and cursor controls may precede a frame, never text.
        visible = re.sub(rb"\x1b\[[0-9;?<>=]*[ -/]*[@-~]|\x1b[()][0-9A-Za-z]|\x1b[=>78]|[\r\n]", b"", outside)
        stream.feed(chunk)
        read = next((at for length, at in captured.reads if length >= end), captured.reads[-1][1])
        frame = Frame(
            index=len(result),
            at=read,
            rows=[],
            fg=[],
            bg=[],
            cursor=(screen.cursor.x, screen.cursor.y, screen.cursor.hidden),
            margins=tuple(screen.margins) if screen.margins else None,
            end=end,
        )
        all_cells = []
        for y in range(height):
            line = screen.buffer[y]
            cells = [line[x] for x in range(width)]
            if snapshot_cells:
                all_cells.append(tuple(cells))
            frame.rows.append("".join(cell.data for cell in cells).rstrip())
            frame.fg.append(tuple(cell.fg for cell in cells))
            frame.bg.append(tuple(cell.bg for cell in cells))
        frame.cells = tuple(all_cells)
        if visible.strip():
            report.add(frame, "drawn outside a synchronized update", repr(visible[:80]))
        result.append(frame)
        position = end
    return result


def reference_rows(binary: Path, document: Path, width: int, source: bool,
                   args: list[str] = ()) -> dict[str, list[int]]:
    """Each document row's text, mapped to its row numbers.

    The source view shows every file line on one row, cut at the edge; Org
    and Markdown rows are what `--print --pretty` wraps at this width.
    """
    index: dict[str, list[int]] = defaultdict(list)
    if source:
        for number, line in enumerate(document.read_text().splitlines()):
            row, used = [], 0
            for char in line.expandtabs(8):
                used += max(0, wcwidth(char))
                if used > width:
                    break
                row.append(char)
            index["".join(row).rstrip()].append(number)
        return index
    env = arm_environment(os.environ)
    env["CLICOLOR_FORCE"] = "1"
    text = subprocess.run(
        [str(binary), "--print", "--pretty", "--width", str(width), *args, str(document)],
        check=True,
        capture_output=True,
        text=True,
        env=env,
    ).stdout
    text = re.sub(r"\x1b\[[0-9;:]*m", "", text)
    for number, line in enumerate(text.splitlines()):
        index[line.rstrip()].append(number)
    return index


class ReplayActionsTests(unittest.TestCase):
    def test_outline_actions_match_current_mode_bindings(self):
        # Check the cross-layer contract: terminal bytes, named recipe action,
        # and the current major-mode binding must agree. RET's command is also
        # checked so a future keymap change cannot silently invalidate replay.
        source = (ROOT / "src/mode.rs").read_text()
        pair = r'\("([^"\n]+)", Command::(\w+)\)'
        bindings = dict(re.findall(pair, source))
        # `d` is Org mode's own key (ORG_KEYS), unbound in Markdown mode, so
        # read it from Org's additions to the outline map, not the whole file.
        org_keys = source.split("const ORG_KEYS:", 1)[1].split("};", 1)[0]
        bindings["d"] = dict(re.findall(pair, org_keys))["d"]
        # RET is bound in several modes (the directory mode's is MenuAccept),
        # so read the Org outline map the checker drives, not the whole file.
        outline = source.split("static OUTLINE_KEYS:", 1)[1].split("];", 1)[0]
        outline_bindings = dict(re.findall(pair, outline))
        for action, terminal_bytes, binding, command in [
            ("fold-children", b"\x1b[1;3C", "M-<right>", "FoldChildren"),
            ("unfold-children", b"\x1b[1;3D", "M-<left>", "UnfoldChildren"),
            ("drawers", b"d", "d", "ToggleDrawers"),
            ("narrow", b"z", "z", "NarrowToSubtreeToggle"),
            ("levels-1", b"f1", "f 1", "FoldLevel"),
            ("levels-0", b"f0", "f 0", "FoldLevel"),
            ("tab", b"\t", "TAB", "OrgCycle"),
            ("shifttab", b"\x1b[Z", "<backtab>", "OrgShifttab"),
            ("page-down", b"\x1b[6~", "<next>", "HalfPageDown"),
            ("page-up", b"\x1b[5~", "<prior>", "HalfPageUp"),
        ]:
            with self.subTest(action=action):
                self.assertEqual(KEYS[action], terminal_bytes)
                if command == "FoldLevel":
                    level = binding[-1]
                    self.assertIn(f'("{binding}", Command::FoldLevel({level}))', source)
                else:
                    self.assertEqual(bindings[binding], command)
        self.assertEqual(outline_bindings["RET"], "OrgEnter")
        self.assertEqual(KEYS["search-accept"], b"\r")
        keymap = (ROOT / "src/tui/keymap.rs").read_text()
        self.assertIn('("RET", Command::MenuAccept)', keymap)
        executable = keymap.split("const EXECUTABLE:", 1)[1].split("];", 1)[0]
        for action, name, command in [
            ("fold", "outline-hide-entry", "FoldEntry"),
            ("unfold", "outline-show-entry", "UnfoldEntry"),
        ]:
            with self.subTest(action=action):
                self.assertEqual(KEYS[action], b"\x1bx" + name.encode() + b"\r")
                self.assertIn(f'Self::{command} => Id::global("{name}")', keymap)
                self.assertIn(f"Self::{command}", executable)

    def test_markdown_runs_drop_the_unbound_drawers_key(self):
        source = (ROOT / "src/mode.rs").read_text()
        outline = source.split("static OUTLINE_KEYS:", 1)[1].split("];", 1)[0]
        self.assertNotIn('("d",', outline)
        for runs in (FOLD_RUNS, NARROW_RUNS, STAGE_RUNS):
            self.assertIn("drawers", "".join(
                key for keys, _, _ in runs for key in ((keys,) if isinstance(keys, str) else keys)))
            stripped = without_drawers(runs)
            self.assertTrue(stripped)
            self.assertNotIn("drawers", "".join(
                key for keys, _, _ in stripped for key in ((keys,) if isinstance(keys, str) else keys)))
        self.assertEqual(without_drawers([(("drawers",), 1, 0.0), ("tab", 1, 0.0)]), [("tab", 1, 0.0)])

    def test_fold_recipes_use_entry_commands_and_preserve_burst_order(self):
        self.assertNotEqual(KEYS["fold"], b"\r")
        self.assertNotEqual(KEYS["unfold"], b"\r")
        self.assertEqual(FOLD_STEPS[3:7], [
            ("fold", 1, 0.0), ("unfold", 1, 0.0),
            ("fold", 1, 0.0), ("unfold", 1, 0.0),
        ])
        expand = lambda runs: [
            key for keys, repeats, _ in runs for _ in range(repeats)
            for key in (keys if isinstance(keys, tuple) else (keys,))
        ]
        self.assertEqual(expand(STAGE_RUNS), expand(one_at_a_time(STAGE_RUNS)))
        self.assertIn(("narrower", "shifttab", "held-down", "fold"),
                      [keys for keys, _, _ in STAGE_RUNS])
        self.assertNotIn("search-accept", expand(FOLD_RUNS + NARROW_RUNS + STAGE_RUNS))


class ReferenceRowsTests(unittest.TestCase):
    def test_command_palette_focus_only_exempts_missing_contents_highlight(self):
        frame = Frame(1, 0.0, ["header", "M-x: typed in contents", "modeline", "1/96   M-x:", "candidate", "echo"], [], [])
        self.assertTrue(command_palette_active(frame, 2))
        frame.rows[3] = "1/96   /: query"
        self.assertFalse(command_palette_active(frame, 2))
        frame.rows[3] = "other prompt"
        self.assertFalse(command_palette_active(frame, 2))

    def test_markdown_reference_matches_tty_color_for_literal_table_line(self):
        from unittest.mock import patch

        # The README's prose contains this literal pipe line. With uncolored
        # print output it wraps across two rows at reference width 99 in a
        # 100-column terminal; TTY color keeps
        # the complete line together. Model both CLI policies at the subprocess
        # boundary so this test also proves the parent environment is preserved.
        literal = "lone | x | line) stay literal."

        def print_file(_command, **kwargs):
            if kwargs["env"].get("CLICOLOR_FORCE") == "1":
                output = f"{literal}\n"
            else:
                output = "lone\n| x | line) stay literal.\n"
            return subprocess.CompletedProcess([], 0, stdout=output, stderr="")

        with patch.dict(os.environ, {"CLICOLOR_FORCE": "0"}), \
                patch(__name__ + ".subprocess.run", side_effect=print_file) as run:
            rows = reference_rows(Path("viewer"), Path("README.md"), 100, False)
            self.assertEqual(os.environ["CLICOLOR_FORCE"], "0")

        self.assertEqual(run.call_args.kwargs["env"]["CLICOLOR_FORCE"], "1")
        self.assertEqual(rows[literal], [0])

    def test_offset_still_rejects_rows_from_different_document_slices(self):
        consistent = Frame(1, 0.0, ["header", "first", "second"], [], [])
        accepted = Report("consistent")
        self.assertEqual(offset(
            consistent, 1, 3, {"first": [10], "second": [11]}, accepted,
        ), 9)
        self.assertEqual(accepted.findings, [])

        mixed = Frame(2, 0.1, ["header", "first", "second"], [], [])
        rejected = Report("mixed")
        self.assertIsNone(offset(
            mixed, 1, 3, {"first": [10], "second": [30]}, rejected,
        ))
        self.assertEqual(len(rejected.findings), 1)
        self.assertIn("rows from several scroll offsets", rejected.findings[0])

    def test_decorated_rows_strip_sgr_keep_unicode_indentation_and_positions(self):
        from unittest.mock import patch

        rendered = "\x1b[38;2;1;2;3m● Heading\x1b[0m\n\n  漢字 wrapped\n  next\n"
        with patch(__name__ + ".subprocess.run") as run:
            run.return_value.stdout = rendered
            rows = reference_rows(Path("viewer"), Path("file.md"), 54, False,
                                  ["--jump", "line:3", "--zoom"])
        self.assertEqual(run.call_args.args[0],
                         ["viewer", "--print", "--pretty", "--width", "54",
                          "--jump", "line:3", "--zoom", "file.md"])
        self.assertEqual(dict(rows),
                         {"● Heading": [0], "": [1], "  漢字 wrapped": [2], "  next": [3]})

    def test_source_reference_clips_display_cells_without_printing(self):
        from unittest.mock import patch

        with patch.object(Path, "read_text", return_value="a\t漢字tail\nsecond\n"), \
                patch(__name__ + ".subprocess.run") as run:
            rows = reference_rows(Path("viewer"), Path("source.rs"), 10, True)
        run.assert_not_called()
        self.assertEqual(dict(rows), {"a       漢": [0], "second": [1]})


class BodyOriginTests(unittest.TestCase):
    def frame(self, rows: list[str], current: int | None = None) -> Frame:
        bg = [("default",) * 8 for _ in rows]
        if current is not None:
            bg[current] = (next(iter(CURRENT_LINE_BG)),) * 8
        bg[-2] = (MODELINE_BG,) * 8
        return Frame(0, 0.0, rows, [("default",) * 8] * len(rows), bg)

    def test_headerless_frame_with_current_line_on_row_zero_has_it_found(self):
        frame = self.frame(["fn first() {", "    one", "    two", " modeline", "echo"], current=0)
        place_body(frame, None)
        self.assertEqual(layout(frame), (0, 3))
        self.assertEqual(current_rows(frame, *layout(frame)), [0])
        self.assertEqual(frame.header, "")

    def test_headerless_frame_is_placed_by_the_reference_without_a_current_line(self):
        reference = {"fn first() {": [0], "    one": [1], "    two": [2]}
        frame = self.frame(["fn first() {", "    one", "    two", " modeline", "echo"])
        place_body(frame, reference)
        self.assertEqual(frame.top, 0)

    def test_header_row_is_not_taken_for_body(self):
        reference = {"fn first() {": [0], "    one": [1], "    two": [2]}
        frame = self.frame(["main › first", "    one", "    two", " modeline", "echo"], current=1)
        place_body(frame, reference)
        self.assertEqual(layout(frame), (1, 3))
        self.assertEqual(frame.header, "main › first")

    def test_wrapped_source_rows_are_recognised(self):
        frame = self.frame(["main", "let a = 1 +    ↩", " ↪2;", "    two", " modeline", "echo"])
        self.assertEqual(wrapped_rows(frame), [1, 2])


class HeaderAnchorTests(unittest.TestCase):
    # Two page keys 50 ms apart: the header follows the top row until the
    # fast-scroll gap after the last key has passed, then point.
    KEYS = [0.0, 0.05]

    def placed(self, *frames: tuple[float, str]) -> list:
        return [(Frame(index, at, [header], [], []), (40, 27), False)
                for index, (at, header) in enumerate(frames)]

    def test_anchor_phase_leaves_the_gap_boundary_undecided(self):
        self.assertEqual(anchor_phase(self.KEYS, 0.07), "fast")
        self.assertIsNone(anchor_phase(self.KEYS, 0.17))
        self.assertEqual(anchor_phase(self.KEYS, 0.30), "rest")
        self.assertEqual(anchor_phase([0.0], 0.01), "rest")
        self.assertEqual(anchor_phase([0.0, 0.3], 0.31), "rest")

    def test_top_row_header_then_point_header_at_one_state_passes(self):
        reasons = document_header_mismatches(
            self.placed((0.07, "TODO Item 12"), (0.17, ""), (0.30, ""), (0.35, "")), self.KEYS)
        self.assertEqual(reasons, {0: None, 1: None, 2: None, 3: None})

    def test_same_phase_mismatch_still_fails(self):
        reasons = document_header_mismatches(
            self.placed((0.30, ""), (0.35, ""), (0.40, "TODO Item 12")), self.KEYS)
        self.assertIsNone(reasons[0])
        self.assertIn("usually ''", reasons[2])
        self.assertIn("(rest)", reasons[2])


def source_symbols(binary: Path, document: Path) -> list[tuple[int, int, str]]:
    """The source outline as (line, depth, label), from `--tree`."""
    tree = subprocess.run([str(binary), "--tree", str(document)], check=True, capture_output=True, text=True, env=arm_environment(os.environ)).stdout
    symbols = []
    for row in tree.splitlines():
        match = re.match(r"\s*(\d+) ( *)(.*)", row)
        if match:
            symbols.append((int(match.group(1)), len(match.group(2)) // 2, match.group(3).strip()))
    return symbols


def symbol_left(symbols: list[tuple[int, int, str]], header: str, point: int) -> str | None:
    """Why the header's innermost symbol no longer encloses point, if it does not.

    A symbol has ended once a symbol at its depth or shallower starts after
    it, at or above point. A cut label that names no symbol is not checked.
    """
    label = header.split("›")[-1].strip()
    if not label:
        return None
    above = [symbol for symbol in symbols if symbol[2] == label and symbol[0] <= point]
    if not above:
        return None
    line, depth, _ = max(above)
    for later, later_depth, later_label in symbols:
        if line < later <= point and later_depth <= depth:
            return f"{label!r} (line {line}) ended at {later_label!r} (line {later}); point is on line {point}"
    return None


def scrolling_fast(keys: list[float], at: float) -> bool:
    """Whether the viewer may still count as scrolling fast at `at`: its
    latest two keys came within the fast-scroll gap, the latest within the
    gap before `at`."""
    written = [key for key in keys if key <= at]
    if len(written) < 2:
        return False
    before, last = written[-2:]
    return last - before <= FAST_GAP_S + CLOCK_SLACK_S and at - last <= FAST_GAP_S + CLOCK_SLACK_S


def anchor_phase(keys: list[float], at: float) -> str | None:
    """Which position a document header follows at `at`: "fast" (the
    window's top row, while the latest two keys and the frame fall within
    the fast-scroll gap), "rest" (point), or None when the clock slack
    cannot tell them apart. The header changes from the top row's to
    point's at the end of fast scrolling without any other change, so
    headers are compared only within one phase."""
    written = [key for key in keys if key <= at]
    if len(written) < 2:
        return "rest"
    before, last = written[-2:]
    gaps = (last - before, at - last)
    if all(gap <= FAST_GAP_S - CLOCK_SLACK_S for gap in gaps):
        return "fast"
    if any(gap > FAST_GAP_S + CLOCK_SLACK_S for gap in gaps):
        return "rest"
    return None


def document_header_mismatches(placed: list[tuple[Frame, tuple, bool]],
                               keys: list[float]) -> dict[int, str | None]:
    """Why each placed frame's document header is wrong, by frame index.

    `placed` is each placed frame with its state (offset and current row)
    and whether a hold may have carried its header over (the frame before's
    header, while scrolling fast); carried headers are counted apart. A
    header is wrong when it differs from the usual header of the frames at
    the same state in the same anchor phase. A frame whose phase the clock
    cannot tell is not compared.
    """
    header_at: dict[tuple, Counter] = defaultdict(Counter)
    carried_at: dict[tuple, Counter] = defaultdict(Counter)
    phased = [(frame, (*state, anchor_phase(keys, frame.at)), carried) for frame, state, carried in placed]
    for frame, key, carried in phased:
        if key[-1] is not None:
            (carried_at if carried else header_at)[key][frame.header] += 1
    reasons: dict[int, str | None] = {}
    for frame, key, _ in phased:
        reasons[frame.index] = None
        if key[-1] is None:
            continue
        headers = header_at[key] or carried_at[key]
        usual = headers.most_common(1)[0][0]
        if len(headers + carried_at[key]) > 1 and frame.header != usual:
            reasons[frame.index] = (f"{frame.header.strip()!r}, usually {usual.strip()!r} "
                                    f"at this offset, point and anchor ({key[-1]})")
    return reasons


def held_headers(placed: list[tuple[Frame, bool]], keys: list[float]) -> list[tuple[Frame, str]]:
    """The frames whose header is wrong for their state and not a hold.

    `placed` is each placed frame, in order, with whether its header is
    wrong. A wrong header passes as held when the frame before showed the
    same header (it was carried over, not drawn wrong), the viewer scrolls
    fast, and the hold started at most the hold ago.
    """
    wrong_frames = []
    previous = None
    held_since = None
    for frame, wrong in placed:
        header = frame.header
        if not wrong:
            held_since = None
        elif held_since is None and header == previous:
            held_since = frame.at
        if wrong:
            if held_since is None:
                wrong_frames.append((frame, "not shown by the frame before"))
            elif frame.at - held_since > HOLD_S + CLOCK_SLACK_S:
                wrong_frames.append((frame, f"held {frame.at - held_since:.3f} s"))
            elif not scrolling_fast(keys, frame.at):
                wrong_frames.append((frame, "held while not scrolling fast"))
        previous = header
    return wrong_frames


def layout(frame: Frame) -> tuple[int, int]:
    """First and one-past-last content row: below the header (if the frame has
    one, see `place_body`), above the modeline."""
    height = len(frame.rows)
    modeline = height - 2
    for y in range(height - 1, 0, -1):
        if Counter(frame.bg[y]).most_common(1)[0][0] == MODELINE_BG:
            modeline = y
            break
    return frame.top, modeline


def place_body(frame: Frame, reference: dict[str, list[int]] | None = None) -> None:
    """Set `frame.top` from the frame itself: 0 when row 0 is body, else 1.

    A window at the top of the file draws no header (decision-header-bof), so
    the body starts on the first terminal row. The header face is unfilled, so
    its row has no style of its own to find; the frame tells by two signs that
    a header row cannot show. The current-line background on row 0: no header
    carries it. Or, given a document reference, row 0 is a document line at
    the offset every row below it agrees on: a header (a breadcrumb or title)
    is not the line above the first body row. A blank row 0 with neither sign
    is read as a header row; it holds nothing to check.
    """
    frame.top = 1
    _, modeline = layout(frame)
    if any(colour in CURRENT_LINE_BG for colour in frame.bg[0]):
        frame.top = 0
    elif reference is not None and frame.rows[0].strip():
        places = reference.get(frame.rows[0])
        candidates, _, _, _ = agreeing_offsets(frame, 1, modeline, reference)
        if places and candidates and any(place in candidates for place in places):
            frame.top = 0


def wrapped_rows(frame: Frame) -> list[int]:
    """The body rows that continue or end in a source line's wrap (the ↩ and ↪
    marks the viewer draws)."""
    first, last = layout(frame)
    return [y for y in range(first, last)
            if frame.rows[y].endswith("↩") or frame.rows[y].lstrip().startswith("↪")]


def agreeing_offsets(frame: Frame, first: int, last: int, reference: dict[str, list[int]]
                     ) -> tuple[set[int] | None, list[tuple[int, set[int]]], int, int]:
    """The offsets every known row in `first..last` agrees on (None when no row
    is known), each known row's own offsets, and the counts of non-blank rows
    and of those the reference lacks."""
    candidates: set[int] | None = None
    votes = []
    rows = unknown = 0
    for y in range(first, last):
        text = frame.rows[y]
        if not text.strip():
            continue
        rows += 1
        places = reference.get(text)
        if not places:
            unknown += 1
            continue
        here = {place - y for place in places}
        votes.append((y, here))
        candidates = here if candidates is None else candidates & here
    return candidates, votes, rows, unknown


def offset(frame: Frame, first: int, last: int, reference: dict[str, list[int]], report: Report) -> int | None:
    """The one document offset every known content row agrees on.

    Returns None when the rows agree on several offsets (blank or repeated
    lines only). Reports a finding when known rows agree on none.
    """
    candidates, votes, _, unknown = agreeing_offsets(frame, first, last, reference)
    # Blank rows count as content rows but are never unknown.
    report.content_rows += last - first
    report.unknown_rows += unknown
    if candidates is None:
        return None
    if not candidates:
        spread = Counter(k for _, here in votes if len(here) == 1 for k in here)
        report.add(frame, "rows from several scroll offsets", f"single-place offsets {dict(spread)}")
        return None
    return next(iter(candidates)) if len(candidates) == 1 else None


def current_rows(frame: Frame, first: int, last: int) -> list[int]:
    rows = []
    for y in range(first, last):
        # A Babel block's background covers the current line but its margin.
        if any(colour in CURRENT_LINE_BG for colour in frame.bg[y]):
            rows.append(y)
    return rows


def command_palette_active(frame: Frame, modeline: int) -> bool:
    """The palette owns focus; contents need not retain a current-line face.

    Inspect its prompt immediately below the modeline, not arbitrary document
    text. Other consistency checks remain enabled for these frames.
    """
    prompt = modeline + 1
    return prompt < len(frame.rows) - 1 and bool(
        re.match(r"^\s*\d+/\d+\s+M-x:", frame.rows[prompt])
    )


def colours(fg: tuple[str, ...], bg: tuple[str, ...], text: str) -> tuple[str, ...] | None:
    """The foreground of each visible character: a row's syntax colour.
    None for a row a search match's face covers in part, whose colours
    are that face's."""
    if any(back in MATCH_BG for back in bg):
        return None
    return tuple(colour for colour, char in zip(fg, text) if not char.isspace())


# The source positions and expected scope are independent fixture metadata. The
# outline provider proves the heading sequence before any position is used.
MARKDOWN_FIXTURE_HASH = "47ffb559184172ea746f59272d36fe97068e30dd106403d432795d3c78e03ca6"
MARKDOWN_HEADINGS = [(1, 1, "First"), (11, 1, "Repeated"),
                     (15, 2, "Repeated"), (19, 3, "Child"),
                     (23, 2, "Following"), (27, 1, "Last")]
MARKDOWN_TARGET = 15
MARKDOWN_SENTINELS = ("BEFORE_SENTINEL", "INSIDE_SENTINEL", "AFTER_SENTINEL")


def narrow_line(binary: Path, document: Path) -> int | None:
    """Choose a proved fixture heading, or an interior Org heading."""
    data = document.read_bytes()
    if document.suffix.lower() == ".md":
        if hashlib.sha256(data).hexdigest() != MARKDOWN_FIXTURE_HASH:
            return None
        tree = subprocess.run([str(binary), "--tree", str(document)], check=True,
                              capture_output=True, text=True, env=arm_environment(os.environ)).stdout.splitlines()
        expected = ["*" * depth + " " + label for _, depth, label in MARKDOWN_HEADINGS]
        return MARKDOWN_TARGET if tree == expected else None
    lines = data.decode().splitlines()
    headings = [number for number, line in enumerate(lines, 1) if line.startswith("* ")]
    return min(headings[1:-1], key=lambda number: abs(number - len(lines) // 2),
               default=None)


class NarrowingTests(unittest.TestCase):
    def test_fixture_targets_are_provider_proved(self):
        from unittest.mock import patch

        fixture = ROOT / "scripts/fixtures/frame_narrow.md"
        lines = fixture.read_text().splitlines()
        tree = "\n".join("*" * depth + " " + label
                         for _, depth, label in MARKDOWN_HEADINGS) + "\n"
        with patch(__name__ + ".subprocess.run") as run:
            run.return_value.stdout = tree
            self.assertEqual(narrow_line(Path("viewer"), fixture), 15)
            self.assertEqual(lines[14], "## Repeated")
            raw = [n for n, line in enumerate(lines, 1) if line.startswith("# ")]
            self.assertNotEqual(min(raw[1:-1], key=lambda n: abs(n - len(lines) // 2)), 15)
            self.assertEqual([depth for _, depth, _ in MARKDOWN_HEADINGS], [1, 1, 2, 3, 2, 1])
            run.return_value.stdout = tree.replace("** Repeated", "** Missing")
            self.assertIsNone(narrow_line(Path("viewer"), fixture))
        # The old marker scan selects a false fenced heading near the middle
        # for this compact case; an unproved caller document is unsupported.
        with tempfile.TemporaryDirectory() as directory:
            document = Path(directory) / "other.md"
            document.write_text("# First\n```sh\n# false\n```\n# Last\n")
            self.assertIsNone(narrow_line(Path("viewer"), document))
            document.write_text("no headings\n")
            self.assertIsNone(narrow_line(Path("viewer"), document))
            org = Path(directory) / "empty.org"
            org.write_text("no headings\n")
            self.assertIsNone(narrow_line(Path("viewer"), org))
            report = check("unsupported", Path("viewer"), document, 54, 30,
                           False, NARROW_RUNS)
            self.assertTrue(any("unsupported narrowing coverage" in finding
                                for finding in report.findings))

    def test_outside_row_still_fails_after_narrowing(self):
        from unittest.mock import patch

        captured = Capture(b"", [], [0.0])
        rows = ["header", "outside body", "modeline", "echo"]
        bg = [tuple(["default"] * len(row)) for row in rows]
        frame = Frame(0, 0.1, rows, bg, bg)
        for width in (100, 54):
            with self.subTest(width=width), \
                    patch(__name__ + ".narrow_line", return_value=2), \
                    patch(__name__ + ".capture", return_value=captured), \
                    patch(__name__ + ".frames", return_value=[frame]), \
                    patch(__name__ + ".reference_rows", side_effect=[
                        {"outside body": [0]}, {"outside body": [0]}, {}]):
                report = check("negative", Path("viewer"), Path("fixture.org"),
                               width, 4, False, NARROW_RUNS, layout_changes=True)
            self.assertTrue(any("text outside the narrowing" in item for item in report.findings))


def point_moves(shown: list[Frame], runs: list, keys: list[float]) -> list[tuple[Frame, str, str]]:
    """The frames where one key moved point a second time.

    A key moves point at most once: once its frames show the current line
    on new text (a large buffer's preview of a staged change), every later
    frame until the next key shows it on that text. Only a key written alone
    (one repeat, then the run settles) owns every frame up to the next key;
    a held key's frames may lag behind the next press. Returns the first
    frame of each key whose current line leaves the text it moved to, with
    that text and the new one.
    """
    alone = written(runs)
    moves = []
    for index, (at, single) in enumerate(zip(keys, alone)):
        if not single:
            continue
        until = keys[index + 1] if index + 1 < len(keys) else float("inf")
        # From the frame on screen when the key came, where point starts.
        before = [frame for frame in shown if frame.at <= at][-1:]
        drawn = before + [frame for frame in shown if at < frame.at <= until]
        # The current line's text in each frame, a run of equal texts once.
        points: list[tuple[Frame, str]] = []
        for frame in drawn:
            first, last = layout(frame)
            current = current_rows(frame, first, last)
            text = FOLD_MARK.sub("", frame.rows[current[0]].strip()) if len(current) == 1 else None
            if text is not None and (not points or points[-1][1] != text):
                points.append((frame, text))
        if len(points) > 2:
            moves.append((points[2][0], points[1][1], points[2][1]))
    return moves


def dump_capture(dump: Path | None, name: str, captured: Capture, shown: list[Frame]) -> None:
    """Save one capture's terminal bytes and replayed frames under its own name."""
    if dump is not None:
        dump.mkdir(parents=True, exist_ok=True)
        (dump / f"{name}.raw").write_bytes(captured.raw)
        (dump / f"{name}.input").write_bytes(captured.input_raw)
        (dump / f"{name}.barriers.json").write_text(json.dumps(captured.barriers, indent=2) + "\n")
        with (dump / f"{name}.frames").open("w") as out:
            for frame in shown:
                first, last = layout(frame)
                out.write(f"=== frame {frame.index} at {frame.at:.3f} current {current_rows(frame, first, last)}\n")
                out.write("\n".join(f"{y:2} {row}" for y, row in enumerate(frame.rows)) + "\n")


def checkpoint_frame(captured: Capture, shown: list[Frame]) -> Frame:
    if not captured.checkpoints:
        raise AssertionError("capture has no accepted output checkpoint")
    through = captured.checkpoints[-1]
    for frame in reversed(shown):
        if frame.end <= through:
            return frame
    raise AssertionError("accepted output checkpoint has no complete frame")


def check(name: str, binary: Path, document: Path, width: int, height: int, source: bool,
          runs: list, dump: Path | None = None, layout_changes: bool = False,
          drawers: bool = True) -> Report:
    """Check one run. With `layout_changes` (folds and drawers change which
    rows exist) only the current line is checked: the document reference no
    longer places the rows. The narrow run opens on the heading it narrows to
    and checks every frame after the narrowing key against it."""
    report = Report(name)
    narrow = runs is NARROW_RUNS
    staged = runs is STAGE_RUNS
    if not drawers:
        runs = without_drawers(runs)
    target = narrow_line(binary, document) if narrow else None
    if narrow and target is None:
        report.findings.append(f"{name}: unsupported narrowing coverage: no proved eligible heading")
        return report
    if narrow and document.suffix.lower() == ".md":
        print(f"{name}: provider-proved Repeated at line {target}; "
              "scope ends before Following at line 23")
    jump = ["--jump", f"line:{target}"] if narrow else []
    captured = capture(binary, document, width, height, runs, jump,
                       failure_dump=(dump, name) if dump else None)
    shown = frames(captured, width, height, report)
    dump_capture(dump, name, captured, shown)
    report.frames = len(shown)
    # The contents are narrower than the terminal in some views; keep the
    # reference width that places the most rows.
    known = []
    for candidate in (width, width - 1):
        rows = reference_rows(binary, document, candidate, source)
        hits = sum(row in rows for frame in shown for row in frame.rows if row.strip())
        known.append((hits, candidate, rows))
    reference = max(known, key=lambda entry: entry[:2])[2]
    outside: set[str] = set()
    if narrow:
        reference_width = max(known, key=lambda entry: entry[:2])[1]
        inside = reference_rows(binary, document, reference_width, source, [*jump, "--zoom"])
        outside = {text for text in reference if text.strip() and text not in inside}
        if document.suffix.lower() == ".md":
            before, within, after = MARKDOWN_SENTINELS
            if (not all(any(marker in row for row in reference) for marker in (before, within, after))
                    or not any(within in row for row in inside)
                    or any(marker in row for marker in (before, after) for row in inside)):
                report.findings.append(f"{name}: fixture narrowing scope disagrees with sentinels")
            if not captured.keys or not any(
                frame.at > captured.keys[0] and any(within in row for row in frame.rows)
                for frame in shown
            ):
                report.findings.append(f"{name}: no post-narrow frame shows the inside sentinel")
    symbols = source_symbols(binary, document) if source else []
    # Each frame's body origin from the frame itself. A source view wrapped
    # at this width shows rows the truncating reference does not hold.
    wrapped_frames = set()
    for frame in shown:
        wrapped = source and bool(wrapped_rows(frame))
        if wrapped:
            wrapped_frames.add(frame.index)
        place_body(frame, None if layout_changes or wrapped else reference)
    report.wrapped = len(wrapped_frames)
    previous_header = None
    colour_at: dict[tuple[int, str], dict[tuple[str, ...], list[int]]] = defaultdict(lambda: defaultdict(list))
    placed = []
    left_symbol: dict[int, str] = {}
    highlighted = False
    for frame in shown:
        carried = frame.header == previous_header and scrolling_fast(captured.keys, frame.at)
        previous_header = frame.header
        first, last = layout(frame)
        if narrow and frame.at > captured.keys[0]:
            stray = [y for y in range(first, last) if frame.rows[y] in outside]
            if stray:
                report.add(frame, "text outside the narrowing",
                           f"rows {stray[:6]}, first {frame.rows[stray[0]].strip()[:60]!r}")
        k = None if layout_changes or frame.index in wrapped_frames else offset(frame, first, last, reference, report)
        current = current_rows(frame, first, last)
        # The current line is drawn from the first move of point on.
        highlighted |= bool(current)
        if len(current) > 1 or (
            highlighted and not current and not command_palette_active(frame, last)
        ):
            report.add(frame, "current lines", f"{len(current)} at rows {current}")
        if k is None:
            continue
        state = (k, current[0] if len(current) == 1 else None)
        placed.append((frame, state, carried))
        for y in range(first, last):
            text = frame.rows[y]
            seen = colours(frame.fg[y], frame.bg[y], text) if text.strip() else None
            if seen is not None:
                colour_at[(k + y, text)][seen].append(frame.index)
        echo = POSITION.search(frame.rows[-1])
        if source and echo:
            left = symbol_left(symbols, frame.header, int(echo.group(1)))
            if left:
                left_symbol[frame.index] = left
        if source and echo and len(current) == 1:
            line = int(echo.group(1)) - 1
            expected = line - k
            if expected != current[0] and first <= expected < last:
                report.add(frame, "current line disagrees with the echo position",
                           f"row {current[0]}, echo {echo.group(0)} puts it on row {expected}")
    # In a source file the header is checked against point (`symbol_left`),
    # in a document against the usual header at the same offset, point and
    # anchor phase.
    if source:
        reasons = {frame.index: left_symbol.get(frame.index) for frame, _, _ in placed}
    else:
        reasons = document_header_mismatches(placed, captured.keys)

    for frame, before, after in point_moves(shown, runs, captured.keys) if layout_changes else []:
        report.add(frame, "point moved twice for one key",
                   f"current line {before[:40]!r}, then {after[:40]!r}")
    for frame in shown:
        if REFUSED in frame.rows[-1]:
            report.add(frame, "key refused", frame.rows[-1].strip()[:60])
    if staged and shown:
        # The keys given one at a time, each after the one before settled.
        settled_name = f"{name}-settled"
        settled_capture = capture(binary, document, width, height, one_at_a_time(runs),
                                  failure_dump=(dump, settled_name) if dump else None)
        settled = frames(settled_capture, width, height, Report(settled_name))
        dump_capture(dump, settled_name, settled_capture, settled)
        # The echo row aside, which only the burst's last key names.
        fast = checkpoint_frame(captured, shown)
        slow = checkpoint_frame(settled_capture, settled)
        for y in range(height - 1):
            if fast.rows[y] != slow.rows[y] or (fast.bg[y] != slow.bg[y]):
                report.add(fast, "burst ends elsewhere than the keys one at a time",
                           f"row {y}: {fast.rows[y].strip()[:50]!r}, one at a time "
                           f"{slow.rows[y].strip()[:50]!r}")
                break
    kind = "header names a symbol point has left" if source else "header does not match the top row"
    not_held = held_headers([(frame, bool(reasons[frame.index])) for frame, _, _ in placed], captured.keys)
    report.held = sum(bool(reason) for reason in reasons.values()) - len(not_held)
    for frame, why in not_held:
        report.add(frame, kind, f"{reasons[frame.index]} ({why})")
    for (place, text), seen in colour_at.items():
        if len(seen) > 1:
            # Fewest coloured characters first: the likely stale drawing.
            ranked = sorted(seen.items(), key=lambda entry: sum(c != "default" for c in entry[0]))
            report.findings.append(
                f"{name} document row {place}: drawn with {len(seen)} different colourings, "
                f"least coloured in frames {ranked[0][1][:6]}, most in {ranked[-1][1][:6]}: {text.strip()[:60]!r}"
            )
    return report


class CaptureWaitTests(unittest.TestCase):
    def witness(self, **changes):
        result = {"frame": "f0", "input_epoch": "i1", "through_byte": "3",
                  "admitted_through_byte": "3", "presentation_serial": "2",
                  "image": "presented", "output_epoch": "o1",
                  "output_through_byte": "100"}
        result.update(changes)
        return result

    def test_barrier_checks_input_and_accepted_output_identities(self):
        result = self.witness()
        self.assertEqual(validate_barrier(result, "f0", "i1", 3, None), 100)
        for changes in ({"frame": "f1"}, {"input_epoch": "old"},
                        {"admitted_through_byte": "2"}, {"through_byte": "2"},
                        {"output_epoch": ""}, {"output_through_byte": "-1"},
                        {"image": "timeout"}):
            with self.subTest(changes=changes), self.assertRaises(AssertionError):
                validate_barrier(self.witness(**changes), "f0", "i1", 3, None)

    def test_changed_result_needs_new_serial_and_monotone_output(self):
        previous = self.witness(through_byte="0", admitted_through_byte="0",
                                presentation_serial="1", output_through_byte="50")
        for changes in ({"presentation_serial": "1"}, {"output_through_byte": "49"},
                        {"output_epoch": "other"}):
            with self.subTest(changes=changes), self.assertRaises(AssertionError):
                validate_barrier(self.witness(**changes), "f0", "i1", 3, previous)
        retained = self.witness(image="retained", presentation_serial="1",
                                output_through_byte="50")
        self.assertEqual(validate_barrier(retained, "f0", "i1", 3, previous), 50)

    def test_missing_output_bytes_do_not_complete_the_capture(self):
        clock = [0.0]
        with self.assertRaisesRegex(AssertionError, "output prefix"):
            wait_for_output(10, lambda: 9, lambda _: clock.__setitem__(0, 1.0),
                            lambda: None, 1.0, lambda: clock[0])


class CaptureDumpTests(unittest.TestCase):
    def test_checkpoint_uses_certified_prefix_when_later_output_arrived(self):
        first = FRAME_BEGIN + b"first" + FRAME_END
        raw = first + FRAME_BEGIN + b"later" + FRAME_END
        captured = Capture(raw, [(len(raw), 0.0)], [], [len(first)])
        shown = frames(captured, 20, 5, Report("prefix"))
        self.assertEqual(len(shown), 2)
        self.assertIn("first", "\n".join(checkpoint_frame(captured, shown).rows))

    def test_scroll_snapshot_retains_cell_style_and_cursor(self):
        raw = (FRAME_BEGIN + b"\x1b[31mA\x1b[0m\x1b[2;3H" + FRAME_END +
               FRAME_BEGIN + b"\x1b[1;1H\x1b[32mA\x1b[0m\x1b[2;4H" + FRAME_END)
        captured = Capture(raw, [(len(raw), 0.0)], [])
        snapshots = frames(captured, 5, 3, Report("snapshot"), snapshot_cells=True)
        self.assertEqual(len(snapshots), 2)
        self.assertNotEqual(snapshots[0].cells, snapshots[1].cells)
        self.assertEqual(snapshots[0].cursor[:2], (2, 1))
        self.assertEqual(snapshots[1].cursor[:2], (3, 1))

    def test_stage_dump_preserves_both_end_states(self):
        from unittest.mock import patch

        def terminal_capture(text):
            raw = FRAME_BEGIN + b"\x1b[Hheader\r\n" + text.encode() + FRAME_END
            return Capture(raw, [(len(raw), 0.125)], [], [len(raw)], b"keys",
                           [{"request": "controller:b", "session": "s", "connection": "e"}])

        burst = terminal_capture("burst final")
        settled = terminal_capture("settled final")
        for save in [True, False]:
            with self.subTest(dump=save), tempfile.TemporaryDirectory() as scratch:
                dump = Path(scratch)
                with patch(__name__ + ".capture", side_effect=[burst, settled]) as take, \
                        patch(__name__ + ".reference_rows", return_value={
                            "burst final": [0], "settled final": [0],
                        }):
                    report = check("stage", Path("viewer"), Path("document.org"), 20, 5,
                                   False, STAGE_RUNS, dump if save else None, True)
                self.assertEqual(take.call_args_list[0].args[4], STAGE_RUNS)
                self.assertEqual(take.call_args_list[1].args[4], one_at_a_time(STAGE_RUNS))
                self.assertTrue(any("burst ends elsewhere" in item for item in report.findings))
                if save:
                    self.assertEqual(sorted(path.name for path in dump.iterdir()), [
                        "stage-settled.barriers.json", "stage-settled.frames",
                        "stage-settled.input", "stage-settled.raw", "stage.barriers.json",
                        "stage.frames", "stage.input", "stage.raw",
                    ])
                    for name, captured, final, other in [
                        ("stage", burst, "burst final", "settled final"),
                        ("stage-settled", settled, "settled final", "burst final"),
                    ]:
                        self.assertEqual((dump / f"{name}.raw").read_bytes(), captured.raw)
                        self.assertEqual((dump / f"{name}.input").read_bytes(), b"keys")
                        self.assertEqual(json.loads((dump / f"{name}.barriers.json").read_text()),
                                         captured.barriers)
                        replay = (dump / f"{name}.frames").read_text()
                        self.assertIn("=== frame 0 at 0.125", replay)
                        self.assertIn(final, replay)
                        self.assertNotIn(other, replay)
                else:
                    self.assertEqual(list(dump.iterdir()), [])


def rust_baseline(scratch: Path) -> Path:
    """Write src/tui.rs at RUST_BASELINE into `scratch` and return its path."""
    path = scratch / "tui.rs"
    path.write_bytes(subprocess.run(["git", "-C", str(ROOT), "show", f"{RUST_BASELINE}:src/tui.rs"],
                                    check=True, capture_output=True).stdout)
    return path


class RustBaselineTests(unittest.TestCase):
    def test_default_rust_document_keeps_the_inline_tests(self):
        with tempfile.TemporaryDirectory() as scratch:
            text = rust_baseline(Path(scratch)).read_text()
        self.assertIn("#[cfg(test)]\nmod tests {\n", text)
        self.assertGreater(text.count("\n"), 25000)


def staged_preview_cases(root: Path):
    """Independent large-file cases for fallback, EOF and folded items."""
    earlier = "".join(f"Earlier body {index:04d} with padding for staging.\n" for index in range(2200))
    bounded = "".join(f"* Segment {index}\n" if index % 32 == 0
                      else f"Earlier body {index:04d} with padding for staging.\n"
                      for index in range(2200))
    cases = [
        ("remote-landing", "* Big\n" + earlier + "* After\nTail\n", 300, "fold", "After"),
        ("eof", "* Earlier\n" + earlier +
         "* Target\n:PROPERTIES:\n:ID: target-property\n:END:\nTarget body.\n* After\nTail\n",
         2202, "drawers", "target-property"),
        ("eof-bounded", "* Earlier\n" + bounded +
         "* Target\n:PROPERTIES:\n:ID: target-property\n:END:\nTarget body.\n* After\nTail\n",
         2202, "drawers", "target-property"),
        ("folded-item", "* Root\n- Item\n" +
         "".join(f"  Hidden continuation {index:04d} with padding for staging.\n" for index in range(2200)) +
         "- After item\n" + "Visible tail.\n" * 40, 2, "tab", "After item"),
    ]
    for name, text, line, key, needle in cases:
        document = root / f"{name}.org"
        document.write_text(text)
        yield name, document, line, key, needle


def check_staged_preview(binary: Path, document: Path, width: int, height: int,
                         line: int, key: str, needle: str, dump: Path | None = None) -> Report:
    """Every completed body is the old viewport or the settled new viewport.

    Palette frames have their own allocation and are excluded. These isolated
    fold/drawer cases have a settled header anchor, so it participates too;
    the echo retains its command-notice policy.
    No worker delay or alternate readiness policy is injected.
    """
    report = Report(f"{document.stem}@{width}-preview")
    captured = capture(binary, document, width, height, [(key, 1, 0)],
                       ["--jump", f"line:{line}"])
    shown = frames(captured, width, height, report)
    dump_capture(dump, report.name, captured, shown)
    report.frames = len(shown)
    before = [frame for frame in shown if frame.at <= captured.keys[0]]
    after = [frame for frame in shown if frame.at > captured.keys[0]]
    assert before and after, f"{report.name}: no before/after frame evidence"
    final = checkpoint_frame(captured, shown)
    assert needle in "\n".join(final.rows), final.rows

    def body(frame):
        _, modeline = layout(frame)
        return tuple(frame.rows[:modeline])

    accepted = (body(before[-1]), body(final))
    for frame in after:
        _, modeline = layout(frame)
        if not command_palette_active(frame, modeline) and body(frame) not in accepted:
            report.add(frame, "intermediate staged viewport", "body differs from old and final rows")
    return report


def check_terminal_scroll_parity(binary: Path, document: Path, width: int, height: int,
                                 scratch: Path) -> list[str]:
    """Compare settled single-key scrolls through the shared terminal decoder."""
    runs = [("wheel-down", 20, 0.05), ("wheel-up", 10, 0.05),
            ("wheel-up", 1, 0.05), ("wheel-down", 10, 0.05),
            ("wheel-down", 1, 0.05)]
    transport = {"TMUX_PANE": None, "KITTY_WINDOW_ID": None, "TERM_PROGRAM": None,
                 "XDG_CONFIG_HOME": str(scratch / "config"),
                 "XDG_STATE_HOME": str(scratch / "state")}
    captures = [
        capture(binary, document, width, height, runs,
                env_override={**transport, "TMUX": tmux})
        for tmux in (None, "/nonexistent/c792,1,0")
    ]
    reports = [Report("row writes"), Report("terminal scroll")]
    decoded = [frames(c, width, height, report, snapshot_cells=True)
               for c, report in zip(captures, reports)]
    findings = [finding for report in reports for finding in report.findings]
    for index, movement in ((2, b"\x1b[L"), (4, b"\x1b[M")):
        states = []
        for capture_result, snapshots in zip(captures, decoded):
            end = capture_result.checkpoints[index]
            states.append(next((frame for frame in reversed(snapshots) if frame.end <= end), None))
        if any(state is None for state in states):
            findings.append(f"step {index}: missing completed frame")
            continue
        if states[0].cells != states[1].cells or states[0].cursor != states[1].cursor:
            findings.append(f"step {index}: screen cells, styles or cursor differ")
        start, end = captures[1].checkpoints[index - 1:index + 1]
        if movement not in captures[1].raw[start:end]:
            findings.append(f"step {index}: missing terminal movement {movement!r}")
        start, end = captures[0].checkpoints[index - 1:index + 1]
        if movement in captures[0].raw[start:end]:
            findings.append(f"step {index}: row-write policy emitted terminal movement")
        scroll_start, scroll_end = captures[1].checkpoints[index - 1:index + 1]
        if scroll_end - scroll_start >= end - start:
            findings.append(f"step {index}: terminal scroll did not save output bytes")
    return findings


def check_failed_recovery(test_binary: Path) -> list[str]:
    """Replay the real fixture's interrupted output through the shared decoder."""
    env = {**os.environ, "PERE_RECOVERY_REPLAY": "1"}
    result = subprocess.run(
        [str(test_binary), "--exact", "tui::frame_state::tests::failed_scroll_recovery_resets_before_retrying",
         "--nocapture"], capture_output=True, text=True, env=env, check=True)
    match = re.search(r"RECOVERY_REPLAY ([0-9a-f]+) ([0-9a-f]+)", result.stdout)
    if match is None:
        return ["recovery fixture did not export its terminal output"]
    snapshots = []
    findings = []
    for name, raw_hex in zip(("expected", "recovered"), match.groups()):
        raw = bytes.fromhex(raw_hex)
        report = Report(name)
        decoded = frames(Capture(raw, [(len(raw), 0.0)], []), 54, 30, report,
                         snapshot_cells=True)
        findings.extend(report.findings)
        if not decoded:
            return findings + [f"{name}: no completed frame"]
        snapshots.append(decoded[-1])
    expected, recovered = snapshots
    if (expected.cells, expected.cursor, expected.margins) != (recovered.cells, recovered.cursor, recovered.margins):
        findings.append("recovered cells, styles, cursor or margins differ from a complete scroll")
    if recovered.margins not in (None, (0, 29)):
        findings.append(f"recovered margins remain bounded: {recovered.margins}")
    return findings


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/pere")
    parser.add_argument("--rust", type=Path,
                        help=f"Rust file to scroll (default: src/tui.rs at {RUST_BASELINE})")
    parser.add_argument("--markdown", type=Path, default=ROOT / "README.md")
    parser.add_argument("--org", type=Path, help="Org file to scroll (default: a generated one with Babel blocks)")
    parser.add_argument("--widths", default="100,54")
    parser.add_argument("--height", type=int, default=30)
    parser.add_argument("--dump", type=Path,
                        help="write raw bytes and replayed frames, including settled stage comparisons")
    parser.add_argument("--write-org", type=Path, help="write the generated Org file here and exit")
    parser.add_argument("--runs", default="scroll,folds,jumps,narrow,stage",
                        help="comma-separated subset of scroll,folds,jumps,narrow,stage")
    parser.add_argument("--only", help="comma-separated subset of rust,org,markdown")
    parser.add_argument("--staged-previews", action="store_true",
                        help="check remote fold landing, EOF clamping and folded-item frames")
    parser.add_argument("--terminal-scroll-parity", action="store_true",
                        help="compare decoded row-write and terminal-scroll transactions")
    parser.add_argument("--recovery-test-binary", type=Path,
                        help="decode the interrupted scroll recovery fixture from this test executable")
    args = parser.parse_args()
    binary = args.binary.resolve()
    if args.recovery_test_binary:
        findings = check_failed_recovery(args.recovery_test_binary.resolve())
        for finding in findings:
            print(finding)
        print(f"failed recovery: {len(findings)} findings")
        return int(bool(findings))
    if args.write_org:
        org_fixture(args.write_org)
        return 0
    with tempfile.TemporaryDirectory(prefix="frame-check-") as scratch:
        if args.staged_previews:
            failed = False
            for width in (int(w) for w in args.widths.split(",")):
                for _, document, line, key, needle in staged_preview_cases(Path(scratch)):
                    report = check_staged_preview(binary, document, width, args.height,
                                                  line, key, needle, args.dump)
                    print(f"{report.name}: {report.frames} frames, {len(report.findings)} findings")
                    for finding in report.findings:
                        print(f"  {finding}")
                    failed |= bool(report.findings)
            return int(failed)
        org = args.org
        if org is None:
            org = Path(scratch) / "frame-check.org"
            org_fixture(org)
        rust = args.rust
        if rust is None:
            if args.terminal_scroll_parity:
                rust = Path(scratch) / "scroll.rs"
                rust.write_text("fn stable() {\n" + "".join(
                    f"    let x{n} = {n};\n" for n in range(600)) + "}\n")
            else:
                rust = rust_baseline(Path(scratch))
        if args.terminal_scroll_parity:
            failed = False
            for width in (int(w) for w in args.widths.split(",")):
                findings = check_terminal_scroll_parity(binary, rust.resolve(), width, args.height,
                                                        Path(scratch))
                print(f"terminal scroll @{width}: {len(findings)} findings")
                for finding in findings:
                    print(f"  {finding}")
                failed |= bool(findings)
            return int(failed)
        documents = {"rust": (rust, True), "org": (org, False), "markdown": (args.markdown, False)}
        if args.only:
            documents = {name: documents[name] for name in args.only.split(",")}
        failed = False
        runs = {"scroll": RUNS, "folds": FOLD_RUNS, "jumps": JUMP_RUNS, "narrow": NARROW_RUNS,
                "stage": STAGE_RUNS}
        for width in (int(w) for w in args.widths.split(",")):
            for kind, (document, source) in documents.items():
                for run in args.runs.split(","):
                    if run in ("narrow", "stage") and source:
                        # Narrowing and fold levels are outline commands of
                        # Org and Markdown.
                        continue
                    report = check(f"{kind}@{width}-{run}", binary, document.resolve(), width, args.height,
                                   source, runs[run], args.dump, run in ("folds", "narrow", "stage"),
                                   drawers=kind != "markdown")
                    unknown = report.unknown_rows / max(1, report.content_rows)
                    print(f"{report.name}: {report.frames} frames, {len(report.findings)} findings, "
                          f"{report.held} held headers, {unknown:.0%} rows not in the reference")
                    if report.wrapped:
                        print(f"  unsupported: {report.wrapped} frames show wrapped source rows; the source "
                              "reference truncates lines, so their scroll offset, header and colour "
                              "checks were skipped (current-line checks still ran)")
                    for finding in report.findings[:40]:
                        print(f"  {finding}")
                    failed |= bool(report.findings)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
