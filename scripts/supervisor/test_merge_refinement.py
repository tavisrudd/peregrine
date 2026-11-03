"""Tests for merge-refinement.py on small synthetic cards.

Run with: python3 -m unittest discover -s scripts/supervisor -p 'test_*.py'
"""
import contextlib
import importlib.util
import io
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("merge_refinement", HERE / "merge-refinement.py")
mr = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(mr)

PROPOSAL = """\
** Codex-ready refinement 2026-11-02

Context:
Where: the widget bar. Today it drifts.
Origin: a review.

Recommended split: none.

Allowed paths: =src/widget.rs=, its tests.

Out of scope: the frame bar.

Done when:
- [ ] A regression fails on main and passes after the fix.
- [ ] Screenshots at 100 and 54 columns opened.

Stop and record if: the drift comes from the renderer.

Ordered small tasks:
1. Alignment regression — add the failing test beside the widget tests.
2. Fix the drift — move the offset into the shared row writer.
"""

FRESH = """\
* COMMENT meta
:PROPERTIES:
:CARD_ID: 7
:END:
#+title: C7 — Widget alignment
#+date: 2026-10-01

* Context

Widget alignment

* Scope and gate

Define allowed paths and acceptance evidence before implementation.

* TODO Fix widget alignment
:PROPERTIES:
:ID: org:task-one
:ADDED: [2026-10-01 Thu]
:END:

Align the widget.

* COMMENT grooming

""" + PROPOSAL

# What the script produced for FRESH before C1071; the single-merge path
# must keep producing exactly this.
FRESH_MERGED = """\
* COMMENT meta
:PROPERTIES:
:CARD_ID: 7
:END:
#+title: C7 — Widget alignment
#+date: 2026-10-01

* Context

Where: the widget bar. Today it drifts.
Origin: a review.

* Scope and gate

Allowed paths: =src/widget.rs=, its tests.

Out of scope: the frame bar.

Done when:
- [ ] A regression fails on main and passes after the fix.
- [ ] Screenshots at 100 and 54 columns opened.

Stop and record if: the drift comes from the renderer.

* TODO Alignment regression
:PROPERTIES:
:ID: org:task-one
:ADDED: [2026-10-01 Thu]
:END:

Add the failing test beside the widget tests.

* TODO Fix the drift

Move the offset into the shared row writer.

* COMMENT grooming

** Codex-ready refinement
Vetted by the supervisor and merged into the card body.

Recommended split: none.
"""

DECISION_SUB = """\
Align the widget.

** Decision (Tavis, 2026-11-01)
:PROPERTIES:
:ID: org:decision
:END:
Keep the bar one row high.

*** Plan
Steps.
"""

SECOND_PROPOSAL = """
** Codex-ready refinement 2026-11-03

Context:
Where: the widget bar, second look. C54 landed.

Allowed paths: =src/widget.rs=, =src/row.rs=.

Out of scope: the frame bar and the tree.

Done when:
- [ ] A regression fails on main.

Stop and record if: the row writer needs a new trait.

Ordered small tasks:
1. New regression — add it.
2. Shared offset — move it.
3. Screenshots — open them.
"""


class MergeRefinementTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        mr.NOTES = Path(self.tmp.name)
        (mr.NOTES / "C7").mkdir()
        self.card = mr.NOTES / "C7" / "index.org"

    def merge(self, text, decision="", replace=False):
        self.card.write_text(text)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            mr.merge("7", decision, set(), replace)
        return self.card.read_text(), out.getvalue()

    def test_fresh_card_output_unchanged(self):
        merged, out = self.merge(FRESH)
        self.assertEqual(merged, FRESH_MERGED)
        self.assertEqual(out, "merged C7\n")

    def test_fresh_card_appends_decision_to_scope(self):
        merged, _ = self.merge(FRESH, decision="Decision (Tavis): one row high.")
        self.assertIn(
            "Stop and record if: the drift comes from the renderer.\n\n"
            "Decision (Tavis): one row high.\n\n* TODO Alignment regression",
            merged,
        )

    def test_first_task_keeps_sub_headings(self):
        merged, _ = self.merge(FRESH.replace("Align the widget.\n", DECISION_SUB))
        task1 = merged[merged.index("* TODO Alignment regression"):merged.index("* TODO Fix the drift")]
        self.assertIn(":ID: org:task-one", task1)
        self.assertNotIn("Align the widget.", task1)
        self.assertIn(
            "Add the failing test beside the widget tests.\n\n"
            "** Decision (Tavis, 2026-11-01)\n:PROPERTIES:\n:ID: org:decision\n:END:\n"
            "Keep the bar one row high.\n\n*** Plan\nSteps.\n\n",
            task1,
        )
        self.assertEqual(task1.count("\n\n\n"), 0)
        # Everything after task 1 is as in the plain merge.
        rest = merged[merged.index("* TODO Fix the drift"):]
        self.assertEqual(rest, FRESH_MERGED[FRESH_MERGED.index("* TODO Fix the drift"):])

    def test_refuses_second_merge_without_replace(self):
        text = FRESH_MERGED + SECOND_PROPOSAL
        self.card.write_text(text)
        with self.assertRaises(mr.MergeError) as ctx:
            mr.merge("7", "", set(), False)
        self.assertIn("merged `** Codex-ready refinement` note", str(ctx.exception))
        self.assertIn("--replace", str(ctx.exception))
        self.assertEqual(self.card.read_text(), text, "a refused card is left untouched")

    def test_refuses_duplicate_allowed_paths(self):
        # A card consolidated by hand, whose grooming note was flattened, but
        # whose Scope and gate still carries two appended refinements.
        text = FRESH_MERGED.replace(
            "** Codex-ready refinement\nVetted by the supervisor and merged into the card body.\n"
            "\nRecommended split: none.\n",
            "",
        )
        text = text.replace("Out of scope: the frame bar.", "Allowed paths: =src/row.rs=.")
        with self.assertRaises(mr.MergeError) as ctx:
            self.merge(text + SECOND_PROPOSAL)
        self.assertIn("2 `Allowed paths:` paragraphs", str(ctx.exception))

    def test_refuses_without_unmerged_proposal(self):
        with self.assertRaises(mr.MergeError) as ctx:
            self.merge(FRESH_MERGED, replace=True)
        self.assertIn("no unmerged", str(ctx.exception))

    def test_replace_swaps_sections_and_keeps_decisions_and_old_tasks(self):
        text = FRESH_MERGED.replace(
            "Add the failing test beside the widget tests.\n",
            "Add the failing test beside the widget tests.\n" + DECISION_SUB[len("Align the widget.\n"):],
        )
        text = text.replace(
            "Stop and record if: the drift comes from the renderer.\n",
            "Stop and record if: the drift comes from the renderer.\n\n"
            "Decision (Tavis, 2026-11-02): keep the shared row writer.\n",
        )
        merged, out = self.merge(text + SECOND_PROPOSAL, replace=True)
        self.assertEqual(
            out,
            "merged C7\n"
            "  old task left in place, cancel with `c todo`: Alignment regression\n"
            "  old task left in place, cancel with `c todo`: Fix the drift\n",
        )
        self.assertIn("* Context\n\nWhere: the widget bar, second look. C54 landed.\n\n* Scope", merged)
        self.assertNotIn("Today it drifts", merged)
        self.assertIn(
            "* Scope and gate\n\n"
            "Decision (Tavis, 2026-11-02): keep the shared row writer.\n\n"
            "Allowed paths: =src/widget.rs=, =src/row.rs=.\n\n"
            "Out of scope: the frame bar and the tree.\n\n"
            "Done when:\n- [ ] A regression fails on main.\n\n"
            "Stop and record if: the row writer needs a new trait.\n\n"
            "* TODO New regression\n\nAdd it.\n\n"
            "* TODO Shared offset\n\nMove it.\n\n"
            "* TODO Screenshots\n\nOpen them.\n\n"
            "* TODO Alignment regression\n:PROPERTIES:\n:ID: org:task-one\n",
            merged,
        )
        self.assertNotIn("its tests.", merged, "old Allowed paths replaced")
        self.assertNotIn("passes after the fix", merged, "old Done when replaced")
        self.assertEqual(merged.count("Allowed paths:"), 1)
        self.assertIn("** Decision (Tavis, 2026-11-01)", merged)
        self.assertIn("* TODO Fix the drift\n\nMove the offset", merged)
        self.assertEqual(merged.count("Vetted by the supervisor and merged"), 1)
        self.assertNotIn("Recommended split", merged, "the earlier merged note is dropped")


if __name__ == "__main__":
    unittest.main()
