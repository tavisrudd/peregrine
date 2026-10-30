#!/usr/bin/env python3
"""Check authored link bases through the real event loop at desktop/phone widths.

Run with Python containing pyte. Fixtures, private homes and logging opener
stubs stay under --scratch; every viewer is stopped even on assertion failure.
"""

from __future__ import annotations

import argparse
from pathlib import Path
import tempfile

from core_event_check import Viewer, WIDTHS


def write(path: Path, text: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    return path


def fixtures(root: Path) -> list[tuple[str, Path, str, str]]:
    """Distinct sentinels make a plausible but wrong destination fail."""
    valid = root / "override" / "valid"
    write(valid / "item.org", "* Absolute child destination\nABSOLUTE CHILD GOOD\n")
    override = write(root / "override" / "index.org", f"""* Parent
:PROPERTIES:
:BASE-DIRECTORY:
:END:
** Child
:PROPERTIES:
:BASE-DIRECTORY: {valid}
:END:
[[file:item.org][OPEN ABSOLUTE CHILD]]
""")

    colon_root = root / "colon"
    write(colon_root / "base::named" / "item.org",
          "* Needle\nCOLON DIRECTORY GOOD\n")
    # Splitting the joined filename at its first :: can silently open this.
    write(colon_root / "base",
          "* Needle\nCOLON PREFIX WRONG\nnamed/item.org::*Needle\n")
    colon = write(colon_root / "index.org", """* Colon base
:PROPERTIES:
:BASE-DIRECTORY: base::named
:END:
[[file:item.org::*Needle][OPEN COLON SELECTOR]]
""")

    write(root / "include" / "a" / "assets" / "item.org",
          "* Parent origin destination\nPARENT ORIGIN GOOD\n")
    write(root / "include" / "b" / "assets" / "item.org",
          "* Wrong member origin\nMEMBER ORIGIN WRONG\n")
    write(root / "include" / "b" / "member.org", """* Included member
:PROPERTIES:
:SELECTME: yes
:END:
[[file:item.org][OPEN INCLUDED ITEM]]
""")
    included = write(root / "include" / "a" / "index.org", """* Parent
:PROPERTIES:
:BASE-DIRECTORY: assets
:END:
#+BEGIN: pere-query :scope "../b" :query "(exists SELECTME)" :format include
#+END:
""")
    return [
        ("absolute-child", override, "OPEN ABSOLUTE CHILD", "ABSOLUTE CHILD GOOD"),
        ("colon-selector", colon, "OPEN COLON SELECTOR", "COLON DIRECTORY GOOD"),
        ("included-origin", included, "OPEN INCLUDED ITEM", "PARENT ORIGIN GOOD"),
    ]


def check(binary: Path, width: int, root: Path) -> None:
    for name, source, label, expected in fixtures(root / "fixtures"):
        session = root / f"{name}-{width}"
        session.mkdir()
        with Viewer(binary, [source], width, session) as view:
            view.click(label)
            view.wait_text(expected)
            assert "WRONG" not in view.text(), view.text()
            (session / "screen.txt").write_text(view.text())
            assert not view.open_log.exists(), "local navigation invoked an external opener"
            print(f"PASS {name} width={width}: {expected}", flush=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--width", action="append", type=int, choices=WIDTHS)
    parser.add_argument("--scratch", type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve()
    if args.scratch:
        args.scratch.mkdir(parents=True, exist_ok=True)
        for width in args.width or WIDTHS:
            check(binary, width, args.scratch)
    else:
        cache = Path.home() / ".cache" / "peregrine" / "scratch"
        cache.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="base-directory-", dir=cache) as directory:
            for width in args.width or WIDTHS:
                check(binary, width, Path(directory))


if __name__ == "__main__":
    main()
