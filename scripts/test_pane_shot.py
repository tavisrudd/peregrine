"""Tests for the SGR and SVG rewriting in scripts/pane-shot; freeze and
ImageMagick are not run."""

from __future__ import annotations

import importlib.machinery
import importlib.util
from pathlib import Path
import unittest

SCRIPT = Path(__file__).resolve().parent / "pane-shot"


def load():
    loader = importlib.machinery.SourceFileLoader("pane_shot", str(SCRIPT))
    spec = importlib.util.spec_from_loader("pane_shot", loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class PaneShotTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.m = load()

    def test_reverse_swaps_explicit_colours(self) -> None:
        text = "\x1b[38;2;1;2;3m\x1b[7mrev\x1b[27m on\n"
        out = self.m.explicit_state(text)
        # reversed: the foreground becomes the background, the default
        # background becomes the foreground; SGR 7 itself is not emitted
        self.assertIn("\x1b[0;38;2;23;23;23;48;2;1;2;3mrev", out)
        self.assertIn("\x1b[0;38;2;1;2;3;49m on", out)
        self.assertNotIn(";7m", out)

    def test_reverse_swaps_indexed_colours(self) -> None:
        out = self.m.explicit_state("\x1b[31;42;7mx\n")
        self.assertIn("\x1b[0;32;41mx", out)

    def test_decoration_reaches_positioned_tspans(self) -> None:
        svg = (
            '<text x="20.00px" y="36.80px" xml:space="preserve">'
            '<tspan xml:space="preserve" fill="#c4c4c4" text-decoration="underline">'
            "ab" + self.m.HEAD + "c</tspan>"
            '<tspan xml:space="preserve" fill="#c4c4c4"> d</tspan></text>'
        )
        out = self.m.unmask_svg(svg, ["→"])
        self.assertEqual(out.count('text-decoration="underline"'), 4)
        self.assertIn('<tspan x="20.00px" text-decoration="underline">ab</tspan>', out)
        self.assertIn('<tspan x="36.67px" text-decoration="underline">→</tspan>', out)
        self.assertIn('<tspan x="53.33px"> d</tspan>', out)


if __name__ == "__main__":
    unittest.main()
