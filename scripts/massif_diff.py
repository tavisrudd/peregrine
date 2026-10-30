#!/usr/bin/env python3
"""Compare two massif detailed snapshots by the peregrine frame that allocated.

  python3 scripts/massif_diff.py BEFORE.massif AFTER.massif [--top 25] [--chain 6]

Each heap tree node is attributed once, to the first frame on its allocation
path (from the allocator outward) whose function lives in this crate, so live
bytes are grouped by the peregrine code that asked for them. The report lists
the sites whose live bytes grew most between the snapshots, each with its
heaviest caller chain in AFTER. Snapshots come from memory_soak.py
--massif-snapshots (vgdb detailed_snapshot) or from a massif output file, of
which the last detailed snapshot is used.
"""
from __future__ import annotations

import argparse
from collections import defaultdict
from pathlib import Path
import re

NODE = re.compile(r"^( *)n(\d+): (\d+) (.*)$")
OWN = ("pere::", "<pere::", "pere_render::", "<pere_render::", "pere_text::", "<pere_text::")
REPO = Path(__file__).resolve().parent.parent
# Inlined frames carry only a file name; std reuses some of the same names.
AMBIGUOUS = {"mod.rs", "lib.rs", "map.rs", "alloc.rs", "sync.rs", "boxed.rs", "slice.rs",
             "vec.rs", "raw.rs", "string.rs", "set.rs", "rc.rs", "iter.rs", "fmt.rs"}
OWN_FILES = {path.name for root in ("src", "crates") for path in (REPO / root).rglob("*.rs")
             } - AMBIGUOUS


class Node:
    __slots__ = ("bytes", "desc", "children")

    def __init__(self, size: int, desc: str):
        self.bytes = size
        self.desc = desc
        self.children: list[Node] = []


def last_tree(path: Path) -> Node:
    lines = path.read_text().splitlines()
    start = max(i for i, line in enumerate(lines) if line.startswith("heap_tree=detailed")
                or line.startswith("heap_tree=peak"))
    root = None
    stack: list[tuple[int, Node]] = []
    for line in lines[start + 1:]:
        match = NODE.match(line)
        if not match:
            if line.startswith("#") or line.startswith("snapshot="):
                break
            continue
        depth = len(match[1])
        node = Node(int(match[3]), match[4])
        while stack and stack[-1][0] >= depth:
            stack.pop()
        if stack:
            stack[-1][1].children.append(node)
        else:
            root = node
        stack.append((depth, node))
    assert root is not None, f"no detailed heap tree in {path}"
    return root


def site(desc: str) -> str | None:
    # "0xADDR: function (file:line)"; keep function and location
    text = desc.split(": ", 1)[1] if ": " in desc else desc
    location = re.search(r"\(([^()]+?):\d+\)$", text)
    if text.startswith(OWN) or (location and location[1].rsplit("/", 1)[-1] in OWN_FILES):
        return text
    return None


def attribute(root: Node) -> tuple[dict[str, int], dict[str, Node]]:
    totals: dict[str, int] = defaultdict(int)
    nodes: dict[str, Node] = {}

    def walk(node: Node) -> None:
        key = site(node.desc)
        if key is not None:
            totals[key] += node.bytes
            if key not in nodes or nodes[key].bytes < node.bytes:
                nodes[key] = node
            return
        if not node.children:
            totals["(no peregrine frame) " + node.desc[:100]] += node.bytes
            return
        for child in node.children:
            walk(child)

    for child in root.children:
        walk(child)
    return totals, nodes


def chain(node: Node, length: int) -> list[str]:
    out = []
    while node.children and len(out) < length:
        node = max(node.children, key=lambda child: child.bytes)
        key = site(node.desc)
        if key is not None:
            out.append(key)
    return out


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--top", type=int, default=25)
    parser.add_argument("--chain", type=int, default=6)
    args = parser.parse_args()
    before_root, after_root = last_tree(args.before), last_tree(args.after)
    before, _ = attribute(before_root)
    after, nodes = attribute(after_root)
    print(f"total live heap: {before_root.bytes / 1024:.0f} KiB -> {after_root.bytes / 1024:.0f} KiB "
          f"({(after_root.bytes - before_root.bytes) / 1024:+.0f} KiB)")
    growth = sorted(((after.get(k, 0) - before.get(k, 0), k) for k in set(before) | set(after)),
                    reverse=True)
    for delta, key in growth[:args.top]:
        if delta <= 0:
            break
        print(f"{delta / 1024:+10.0f} KiB  {after.get(key, 0) / 1024:8.0f} KiB  {key}")
        if key in nodes:
            for caller in chain(nodes[key], args.chain):
                print(f"{'':32}<- {caller}")


if __name__ == "__main__":
    main()
