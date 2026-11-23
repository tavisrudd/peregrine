#!/usr/bin/env python3
"""Soak one long-lived viewer through repeated interaction cycles and sample its memory.

Drives a retained release executable in a private tmux server. Each cycle
opens Org, Markdown and source files through links, scrolls, searches, folds,
narrows, follows a heading link and returns to the mark, splits and deletes
windows, opens and kills buffers, shows and hides the tree, opens pickers,
refreshes generated buffers, cycles through more files than the retained
buffer limit and resizes the terminal. Every cycle ends on the hub file in one
window, so a cycle's net memory change is what the session keeps.

After each cycle the observer waits for resident memory to settle and records
VmRSS, VmHWM, RssAnon, smaps_rollup Private_Dirty, thread and descriptor counts.
The summary fits a line to the second half of the cycles: a steady state has a
slope near zero, a leak a constant positive slope.

  # Retain a release executable (line tables help valgrind and perf)
  scripts/retain-bin.sh HEAD --profile profiling
  choom -n 1000 -- python3 scripts/memory_soak.py --binary BIN --cycles 40 --out RESULT.json
  # Isolate one behaviour; --phases takes a comma list of the names below
  choom -n 1000 -- python3 scripts/memory_soak.py --binary BIN --phases split --cycles 60
  # Separate allocator retention from live growth: one glibc arena
  choom -n 1000 -- python3 scripts/memory_soak.py --binary BIN --env MALLOC_ARENA_MAX=1
  # Live heap per cycle under massif, then compare two cycles by allocating site
  choom -n 1000 -- python3 scripts/memory_soak.py --binary BIN --phases many --cycles 30 \
      --timeout-scale 20 --wrap 'valgrind --tool=massif --massif-out-file=OUT.massif' \
      --massif-snapshots DIR
  python3 scripts/massif_diff.py DIR/cycle-010.massif DIR/cycle-030.massif

The default phases are md, org, rs, far, split, generated, pickers, many and
resize; dump (core/interaction-stats-dump) and bigsource (page through a large
Rust file) are opt-in. Valgrind slows the viewer many times over, so pass
--timeout-scale with it. heaptrack is not suitable: its interpreter stalls the
viewer for minutes per command.

Each run owns one temporary directory under ~/.cache/peregrine/tmp; fixtures,
configuration, state and opener stubs all live there. --fixture selects an
explicit run directory that must not already exist; the script removes only
that directory, never an existing caller-owned root. Keep --out and
--massif-snapshots outside the disposable run directory. Logging opener stubs
come first on PATH, so the user's applications are not touched. RSS is an
allocator observation, not proof of live ownership; settle waits poll and
never use fixed sleeps.
"""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import json
import os
from fixture_cache import arm_env_command
from pathlib import Path
import re
import shlex
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from collections.abc import Iterator

REPO = Path(__file__).resolve().parent.parent
CACHE = Path.home() / ".cache/peregrine"
MANY = 24  # more distinct files than the retained-buffer limit (sixteen)
PHASES = ["md", "org", "rs", "far", "split", "generated", "pickers", "many", "resize"]
# Opt-in phases: an explicit statistics dump, and paging through a large source file
EXTRA_PHASES = ["dump", "bigsource"]
POLL = 0.02
SCALE = [1.0]  # --timeout-scale, for slow wrappers such as heaptrack and valgrind

HUB_HEAD = """#+title: Soak hub
* Links
- SOAK_MD [[file:doc.md][markdown doc]]
- SOAK_ORG [[file:big.org][big org]]
- SOAK_RS [[file:code.rs::40][source file]]
- SOAK_FAR [[*Far target][far heading]]
* Filler
** One
Some text with a list:
- item one
- item two
#+begin_src rust
fn main() { println!("hi"); }
#+end_src
| a | b |
|---+---|
| 1 | 2 |
"""


def put(path: Path, text: str) -> None:
    """Write generated fixture content into the current run's private root."""
    if not path.exists() or path.read_text() != text:
        path.write_text(text)


def prepare_fixture(root: Path) -> None:
    root.mkdir(parents=True, exist_ok=True)
    for source, name in (("docs/guide/navigation.md", "doc.md"),
                         ("notes/C1/report--code-review-2026-09-28.org", "big.org"),
                         ("src/tui/outline_tree.rs", "code.rs"), ("src/tui.rs", "large.rs")):
        put(root / name, (REPO / source).read_text())
    filler = "".join(f"** Filler {i}\nParagraph {i} of filler so the far target is off screen.\n"
                     for i in range(40))
    put(root / "hub.org", HUB_HEAD + filler + "* Far target\nSOAK_ARRIVED\n")
    many = root / "many"
    many.mkdir(exist_ok=True)
    kinds = ["org", "md", "rs"]
    for i in range(MANY):
        ext = kinds[i % 3]
        body = {"org": f"* Many {i}\nSOAKMANY{i:02} body\n** Child\ntext\n",
                "md": f"# Many {i}\n\nSOAKMANY{i:02} body\n\n## Child\n\ntext\n",
                "rs": f"// SOAKMANY{i:02}\nfn many_{i}() -> u32 {{ {i} }}\n"}[ext]
        put(many / f"m{i:02}.{ext}", body * 20)


@contextmanager
def run_context(fixture: Path | None, cache_tmp: Path | None = None) -> Iterator[Path]:
    """Yield one run-owned root and remove it after every exit path.

    An explicit fixture path is claimed only by a successful mkdir, so an
    existing caller-owned directory is never adopted or recursively removed.
    """
    if fixture is None:
        base = cache_tmp or CACHE / "tmp"
        base.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="memory-soak-", dir=base) as name:
            yield Path(name)
        return

    root = fixture.expanduser().absolute()
    if not root.parent.is_dir():
        raise FileNotFoundError(f"fixture parent does not exist: {root.parent}")
    root.mkdir()
    try:
        yield root
    finally:
        shutil.rmtree(root)


def output_is_inside(path: Path, root: Path) -> bool:
    """Whether a preserved output path would be removed with this run."""
    try:
        path.expanduser().resolve().relative_to(root.resolve())
        return True
    except ValueError:
        return False


class Pane:
    def __init__(self, socket: str, pane: str):
        self.tmux = ["tmux", "-L", socket, "-f", "/dev/null"]
        self.pane = pane
        self.height = int(subprocess.run(
            self.tmux + ["display-message", "-p", "-t", pane, "#{pane_height}"],
            check=True, capture_output=True, text=True).stdout)

    def keys(self, *keys: str) -> None:
        subprocess.run(self.tmux + ["send-keys", "-t", self.pane, *keys], check=True)

    def text(self, literal: str) -> None:
        subprocess.run(self.tmux + ["send-keys", "-t", self.pane, "-l", literal], check=True)

    def rows(self) -> list[str]:
        out = subprocess.run(self.tmux + ["capture-pane", "-t", self.pane, "-p"],
                             check=True, capture_output=True, text=True).stdout
        rows = out.split("\n")[:-1]
        return rows + [""] * (self.height - len(rows))  # tmux drops trailing blank rows

    def resize(self, width: int, height: int) -> None:
        subprocess.run(self.tmux + ["resize-window", "-t", self.pane, "-x", str(width),
                                    "-y", str(height)], check=True)
        self.height = height

    def wait(self, predicate, what: str, timeout: float = 20.0) -> list[str]:
        deadline = time.monotonic() + timeout * SCALE[0]
        while True:
            rows = self.rows()
            if predicate(rows):
                return rows
            if time.monotonic() > deadline:
                screen = "\n".join(rows)
                raise TimeoutError(f"timed out waiting for {what}; screen:\n{screen}")
            time.sleep(POLL)


MODELINE = re.compile(
    r"(?:^|│) ?(?:\S* ?[~/*][^│]*|(?:\S+ )?[\w.-]+)\s+\([A-Z][^()│]*\)\s*(?=│|$)"
)


def windows(rows: list[str]) -> int:
    """Count modelines: a buffer name or path with a right-aligned mode tag."""
    return sum(len(MODELINE.findall(row)) for row in rows[:-1])


def modeline(rows: list[str]) -> str:
    """The bottom window's modeline: the last row above the echo area."""
    return rows[-2] if len(rows) >= 2 else ""


class Soak:
    def __init__(self, pane: Pane, width: int, height: int, state: Path):
        self.p = pane
        self.state = state
        self.width = width
        self.height = height

    def on(self, name: str, timeout: float = 20.0) -> None:
        self.p.wait(lambda rows: name in modeline(rows) and windows(rows) == 1,
                    f"single window on {name}", timeout)

    def screen_has(self, text: str) -> None:
        self.p.wait(lambda rows: any(text in row for row in rows), text)

    def screen_changes(self, before: list[str], what: str, timeout: float = 20.0) -> None:
        self.p.wait(lambda rows: rows != before, what, timeout)

    def search(self, query: str, *extra: str) -> None:
        """Search, wait for the asynchronous result count, then accept."""
        self.p.keys("C-s")
        self.p.text(query)
        self.p.wait(lambda rows: re.search(r"[1-9]\d*/[1-9]\d*\s+Isearch", "\n".join(rows)),
                    f"search results for {query}")
        for key in extra:
            self.p.keys(key)
        self.p.keys("Enter")
        self.p.wait(lambda rows: "Isearch" not in "\n".join(rows[-3:]), f"accepted {query}")

    def follow(self, marker: str, target: str) -> None:
        self.search(marker)
        self.p.keys("Enter")
        self.on(target)

    def scroll(self, pages: int) -> None:
        for _ in range(pages):
            before = self.p.rows()
            self.p.keys("Space")
            try:
                self.screen_changes(before, "scroll", timeout=1.0)
            except TimeoutError:
                break  # end of buffer

    def leave(self, back_to: str = "hub.org") -> None:
        self.p.keys("q")
        self.on(back_to)

    def tree_toggle(self) -> None:
        before = self.p.rows()
        self.p.keys("t")
        self.screen_changes(before, "tree shown")
        self.p.keys("Escape")
        self.p.keys("T")

    def prompt(self, opener: tuple[str, ...], ready: str, close: str = "C-g") -> None:
        self.p.keys(*opener)
        self.screen_has(ready)
        self.p.keys(close)
        self.on("hub.org")

    # Phases: each starts and ends on hub.org in a single window.
    def md(self) -> None:
        self.follow("SOAK_MD", "doc.md")
        self.scroll(6)
        self.search("memory", "C-s", "C-s")
        for _ in range(3):
            before = self.p.rows()
            self.p.keys("BTab")
            self.screen_changes(before, "shift-tab cycle")
        self.tree_toggle()
        self.on("doc.md")
        self.leave()

    def org(self) -> None:
        self.follow("SOAK_ORG", "big.org")
        self.p.keys("f", "2")
        self.p.keys("Tab")
        self.p.keys("f", "0")
        self.scroll(6)
        self.search("finding", "C-s")
        self.p.keys("M-t")
        self.screen_has("Go to")
        self.p.text("leak")
        self.p.keys("C-g")
        self.on("big.org")
        self.p.keys("z")
        self.p.keys("w")
        self.tree_toggle()
        self.on("big.org")
        self.leave()

    def rs(self) -> None:
        self.follow("SOAK_RS", "code.rs")
        self.scroll(6)
        self.p.keys("M-t")
        self.screen_has("Imenu:")
        self.p.keys("C-g")
        self.search("fn ", "C-s")
        self.p.keys("M-r")
        self.p.wait(lambda rows: "(Rust)" not in modeline(rows), "fundamental mode")
        self.p.keys("M-r")
        self.p.wait(lambda rows: "(Rust)" in modeline(rows), "rust mode again")
        self.tree_toggle()
        self.on("code.rs")
        self.leave()

    def far(self) -> None:
        self.search("SOAK_FAR")
        self.p.keys("Enter")
        self.p.wait(lambda rows: any("SOAK_ARRIVED" in r for r in rows)
                    and not any("SOAK_MD" in r for r in rows), "far heading")
        self.p.keys("b")
        self.p.wait(lambda rows: any("SOAK_MD" in r for r in rows), "back at the mark")
        self.on("hub.org")

    def split(self) -> None:
        self.p.keys("C-x", "3")
        self.p.wait(lambda rows: windows(rows) == 2, "side split")
        self.p.keys("C-x", "2")
        self.p.wait(lambda rows: windows(rows) == 3, "row split")
        self.p.keys("C-x", "o")
        self.search("SOAK_ORG")
        self.p.keys("Enter")
        self.screen_has("big.org")
        self.scroll(3)
        self.p.keys("C-x", "0")
        self.p.wait(lambda rows: windows(rows) == 2, "window deleted")
        self.p.keys("C-x", "o")
        self.search("SOAK_RS")
        self.p.keys("Enter")
        self.screen_has("code.rs")
        self.scroll(3)
        self.p.keys("C-x", "1")
        self.on("code.rs")
        self.leave()

    def generated(self) -> None:
        for opener, name in ((("?",), "*help*"), (("g", "l"), "*log*"),
                             (("g", "i"), "*interaction-stats*")):
            self.p.keys(*opener)
            self.on(name)
            self.scroll(3)
            if name != "*help*":  # refresh the generated buffer in place
                before = self.p.rows()
                self.p.keys(*opener)
                self.p.wait(lambda rows: name in modeline(rows), f"{name} again")
            self.leave()

    def pickers(self) -> None:
        self.prompt(("x", "b"), "Buffers:")
        self.p.keys("C-x", "C-f")
        self.screen_has("hub.org")
        self.p.wait(lambda rows: any("Search:" in r for r in rows), "directory search")
        self.p.keys("Down", "Down", "Down")
        self.p.keys("Escape")
        self.on("hub.org")
        self.prompt(("M-x",), "interaction-stats")
        self.prompt(("r",), "Marks:")

    def open_by_name(self, query: str, name: str) -> None:
        self.p.keys("C-x", "C-f")
        self.p.wait(lambda rows: any("Search:" in r for r in rows), "directory search")
        self.p.text(query)
        self.p.wait(lambda rows: any(name in r for r in rows[1:-3]), f"{name} listed")
        self.p.keys("Enter")
        self.on(name)

    def many(self) -> None:
        for i in range(MANY):
            ext = ["org", "md", "rs"][i % 3]
            self.open_by_name(f"m{i:02}.{ext}", f"m{i:02}.{ext}")
            self.scroll(1)
        self.p.keys("x", "b")
        self.screen_has("Buffers:")
        self.p.text("hub.org")
        self.p.wait(lambda rows: re.search(r"^\d+/\d+\s+Buffers: hub.org", "\n".join(rows), re.M),
                    "buffer query")
        self.p.keys("Enter")
        self.on("hub.org")

    def dump(self) -> None:
        state = self.state / "peregrine"
        before = len(list(state.glob("interaction-stats-*.json"))) if state.exists() else 0
        self.p.keys("M-x")
        self.p.text("interaction-stats-dump")
        self.p.keys("Enter")
        self.on("hub.org")
        deadline = time.monotonic() + 30 * SCALE[0]
        while time.monotonic() < deadline:
            if state.exists() and len(list(state.glob("interaction-stats-*.json"))) > before:
                return
            time.sleep(0.1)
        raise TimeoutError("no interaction statistics dump appeared")

    def bigsource(self) -> None:
        self.open_by_name("large.rs", "large.rs")
        while True:
            before = self.p.rows()
            self.p.keys("Space")
            try:
                self.screen_changes(before, "page", timeout=1.0)
            except TimeoutError:
                break
        self.leave()

    def resize(self) -> None:
        for width in (54, self.width):
            self.p.resize(width, self.height)
            self.p.wait(lambda rows: len(rows[-2]) <= width and "hub.org" in modeline(rows),
                        f"width {width}")
            self.scroll(1)
        self.p.keys("g", "s")
        self.on("hub.org")


def proc_memory(pid: int) -> dict[str, int]:
    status = Path(f"/proc/{pid}/status").read_text()
    out = {k: int(v) for k, v in re.findall(
        r"^(VmRSS|VmHWM|RssAnon|VmSwap|Threads):\s+(\d+)", status, re.MULTILINE)}
    rollup = Path(f"/proc/{pid}/smaps_rollup").read_text()
    for key in ("Private_Dirty", "Anonymous"):
        match = re.search(rf"^{key}:\s+(\d+) kB", rollup, re.MULTILINE)
        if match:
            out[f"smaps_{key}"] = int(match[1])
    out["fds"] = len(os.listdir(f"/proc/{pid}/fd"))
    return out


def settle(pid: int, seconds: float, spread_kb: int = 256) -> dict[str, int]:
    """Poll until four consecutive RSS samples agree within spread_kb, or time out."""
    deadline = time.monotonic() + seconds
    window: list[dict[str, int]] = []
    while True:
        window = (window + [proc_memory(pid)])[-4:]
        rss = [s["VmRSS"] for s in window]
        if len(window) == 4 and max(rss) - min(rss) <= spread_kb:
            return window[-1]
        if time.monotonic() > deadline:
            return window[-1]
        time.sleep(0.1)


def massif_snapshot(pid: int, path: Path) -> None:
    """Ask a massif-wrapped viewer for a detailed snapshot of the live heap now."""
    path.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(["vgdb", f"--pid={pid}", "detailed_snapshot", str(path)], check=True,
                   capture_output=True, timeout=120)


def slope(values: list[float]) -> float:
    n = len(values)
    if n < 2:
        return 0.0
    xs = range(n)
    mx, my = (n - 1) / 2, statistics.fmean(values)
    return sum((x - mx) * (y - my) for x, y in zip(xs, values)) / sum((x - mx) ** 2 for x in xs)


def viewer_pid(pane_pid: int, binary: Path) -> int:
    """The peregrine process under the pane (a wrapper such as valgrind may sit between)."""
    deadline = time.monotonic() + 30
    name = binary.name[:15]
    while time.monotonic() < deadline:
        pids = [pane_pid]
        seen = []
        while pids:
            pid = pids.pop()
            seen.append(pid)
            try:
                children = Path(f"/proc/{pid}/task/{pid}/children").read_text().split()
            except FileNotFoundError:
                continue
            pids.extend(int(c) for c in children)
        for pid in seen:
            try:
                comm = Path(f"/proc/{pid}/comm").read_text().strip()
                cmdline = Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")[0].decode()
            except FileNotFoundError:
                continue
            if comm == name or "valgrind" in cmdline or comm.startswith("memcheck") \
                    or comm.startswith("massif"):
                return pid
        time.sleep(0.05)
    raise RuntimeError("viewer process not found under the tmux pane")


def run_soak(args: argparse.Namespace, phases: list[str]) -> dict:
    binary = args.binary.resolve()
    socket = f"pere-soak-{os.getpid()}"
    with run_context(args.fixture) as run_root:
        for label, output in (("--out", args.out), ("--massif-snapshots", args.massif_snapshots)):
            if output is not None and output_is_inside(output, run_root):
                raise ValueError(f"{label} must be outside the disposable run directory")
        prepare_fixture(run_root)
        session = run_root / "session"
        for sub in ("config", "state", "stubs"):
            (session / sub).mkdir(parents=True)
        for stub in ("xdg-open", "emacsclient", "open"):
            path = session / "stubs" / stub
            path.write_text(f"#!/bin/sh\necho \"$0 $@\" >> {session}/opener.log\n")
            path.chmod(0o755)
        env = (f"env -u DISPLAY -u WAYLAND_DISPLAY PATH={session}/stubs:{os.environ['PATH']} "
               f"XDG_CONFIG_HOME={session}/config XDG_STATE_HOME={session}/state "
               + " ".join(shlex.quote(e) for e in args.env))
        command = f"cd {shlex.quote(str(run_root))} && exec {env} {shlex.join(arm_env_command())} {args.wrap} " \
                  f"{shlex.quote(str(binary))} --tui hub.org"
        tmux = ["tmux", "-L", socket, "-f", "/dev/null"]
        samples = []
        pane_pid = None
        pid = None
        socket_path = None
        try:
            pane_info = subprocess.run(
                tmux + ["new-session", "-d", "-s", "soak", "-x", str(args.width),
                        "-y", str(args.height), "-P", "-F", "#{pane_id} #{pane_pid}", command],
                check=True, capture_output=True, text=True,
            ).stdout.split()
            pane_id, pane_pid_text = pane_info
            pane_pid = int(pane_pid_text)
            socket_path = Path(subprocess.run(
                tmux + ["display-message", "-p", "#{socket_path}"],
                check=True, capture_output=True, text=True,
            ).stdout.strip())
            pane = Pane(socket, pane_id)
            pid = viewer_pid(pane_pid, binary)
            soak = Soak(pane, args.width, args.height, session / "state")
            soak.on("hub.org", timeout=120)
            samples.append({"cycle": 0, **settle(pid, args.settle)})
            print(f"cycle 0: rss {samples[0]['VmRSS']} kB", flush=True)
            for cycle in range(1, args.cycles + 1):
                started = time.monotonic()
                for phase in phases:
                    getattr(soak, phase)()
                elapsed = time.monotonic() - started
                sample = {"cycle": cycle, "seconds": round(elapsed, 2), **settle(pid, args.settle)}
                if args.massif_snapshots:
                    massif_snapshot(pid, args.massif_snapshots / f"cycle-{cycle:03}.massif")
                samples.append(sample)
                print(f"cycle {cycle}: rss {sample['VmRSS']} kB anon {sample.get('RssAnon')} kB "
                      f"threads {sample.get('Threads')} fds {sample['fds']} ({elapsed:.1f}s)",
                      flush=True)
            state_files = {str(p.relative_to(session / "state")): p.stat().st_size
                           for p in (session / "state").rglob("*") if p.is_file()}
            # Quit through the viewer so a wrapper (heaptrack, valgrind) writes its report.
            pane.keys("x", "q")
            deadline = time.monotonic() + 300 * args.timeout_scale
            for process in (pid, pane_pid):
                while process is not None and Path(f"/proc/{process}").exists() \
                        and time.monotonic() < deadline:
                    time.sleep(0.2)
                if process is not None and Path(f"/proc/{process}").exists():
                    raise TimeoutError(f"process {process} did not exit after viewer quit")
        finally:
            subprocess.run(tmux + ["kill-server"], check=False,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            if socket_path is not None:
                socket_path.unlink(missing_ok=True)  # kill-server can leave it behind
            deadline = time.monotonic() + 5.0
            for process in (pid, pane_pid):
                while process is not None and Path(f"/proc/{process}").exists() \
                        and time.monotonic() < deadline:
                    time.sleep(0.02)
                if process is not None and Path(f"/proc/{process}").exists():
                    raise RuntimeError(
                        f"viewer or wrapper process {process} survived private server shutdown"
                    )
        half = samples[len(samples) // 2:]
        return {
            "binary": str(binary), "phases": phases, "cycles": args.cycles,
            "width": args.width, "height": args.height, "wrap": args.wrap, "env": args.env,
            "first_rss_kb": samples[0]["VmRSS"], "last_rss_kb": samples[-1]["VmRSS"],
            "peak_hwm_kb": samples[-1]["VmHWM"],
            "late_slope_rss_kb_per_cycle": round(slope([s["VmRSS"] for s in half]), 1),
            "late_slope_anon_kb_per_cycle": round(slope([s.get("RssAnon", 0) for s in half]), 1),
            "state_files": state_files,
            "opener_calls": (session / "opener.log").read_text().splitlines()
            if (session / "opener.log").exists() else [],
            "samples": samples,
        }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--cycles", type=int, default=20)
    parser.add_argument("--phases", default=",".join(PHASES))
    parser.add_argument("--width", type=int, default=100)
    parser.add_argument("--height", type=int, default=30)
    parser.add_argument("--fixture", type=Path,
                        help="disposable run directory to create; it must not already exist")
    parser.add_argument("--wrap", default="", help="command prefix, such as valgrind")
    parser.add_argument("--env", action="append", default=[], metavar="NAME=VALUE",
                        help="extra viewer environment, such as MALLOC_ARENA_MAX=1")
    parser.add_argument("--settle", type=float, default=5.0)
    parser.add_argument("--timeout-scale", type=float, default=1.0)
    parser.add_argument("--massif-snapshots", type=Path, metavar="DIR",
                        help="with a massif --wrap, write a detailed snapshot per cycle via vgdb")
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    SCALE[0] = args.timeout_scale
    phases = [p for p in args.phases.split(",") if p]
    unknown = set(phases) - set(PHASES) - set(EXTRA_PHASES)
    if unknown:
        parser.error(f"unknown phases: {', '.join(sorted(unknown))}")
    try:
        summary = run_soak(args, phases)
    except (FileExistsError, FileNotFoundError, ValueError) as error:
        parser.error(str(error))
    print(json.dumps({k: v for k, v in summary.items() if k != "samples"}, indent=2))
    if args.out:
        args.out.write_text(json.dumps(summary, indent=2) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
