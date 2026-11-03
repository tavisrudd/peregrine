#!/usr/bin/env python3
"""Merge a vetted Codex refinement from `* COMMENT grooming` into a card body.

A refining worker appends `** Codex-ready refinement <date>` under the card's
`* COMMENT grooming` heading with the labelled sections listed in LABELS. After
the supervisor vets it, this script moves it into the body:

- Context becomes the refinement's Context section: self-contained prose
  (where, what happens today, why it matters, target, pieces to reuse,
  origin last). It replaces a placeholder Context and follows real text.
- Scope and gate gains the allowed paths, out of scope, done-when and stop
  rules, plus the supervisor's decision text if given.
- A recommended split stays in the grooming note; the supervisor files it.
- The card's first TODO heading becomes ordered task 1 (keeping its ID and
  its sub-headings, such as a recorded decision); the remaining ordered
  tasks become new TODO headings.
- The grooming heading keeps a one-line note that the refinement was merged.

A card that already carries a merged refinement (a merged note under
grooming, or two `Allowed paths:` paragraphs in Scope and gate) is refused,
naming what to consolidate, unless `--replace` is given. With `--replace` the
new Context replaces the old Context body; the new labelled scope sections
replace the old ones while every unlabelled Scope paragraph (in particular
the `Decision ...` paragraphs) stays; the new ordered tasks are inserted as
new TODO headings before the old ones, which stay in place and are listed in
the output for the supervisor to cancel with `c todo`; and the earlier merged
grooming notes are dropped in favour of the new one.

Usage: merge-refinement.py [--decisions FILE] [--drop FILE] [--replace] CARD...
  --decisions  JSON object {"<id>": "decision text"} appended to Scope and gate
  --drop       JSON object {"<id>": ["task title", ...]} of tasks moved elsewhere
  --replace    replace an earlier merged refinement instead of refusing

Afterwards run `c stamp` on the cards, `c check`, and the corpus tests
(`touch build.rs; scripts/guarded-cargo test --workspace -- repository
plain_keeps_`) before committing.
"""
import argparse
import json
import re
import sys
from pathlib import Path

NOTES = Path(__file__).resolve().parents[2] / "notes"
LABELS = [
    "Context:",
    "Recommended split:",
    "Allowed paths:",
    "Out of scope:",
    "Done when:",
    "Stop and record if:",
    "Ordered small tasks:",
    "Open questions for Tavis:",
]


def normalise_labels(body):
    """Accept the label variants workers write ("Allowed paths for ...:")."""
    body = re.sub(r"^Cause or current behaviour:$", "Context:", body, flags=re.M)
    body = re.sub(r"^Allowed paths for [^\n]*:$", "Allowed paths:", body, flags=re.M)
    return re.sub(r"^Done when[ ,][^\n]*:$", "Done when:", body, flags=re.M)


def split_sections(body):
    found = sorted((body.index(label), label) for label in LABELS if label in body)
    parts = {}
    for i, (start, label) in enumerate(found):
        end = found[i + 1][0] if i + 1 < len(found) else len(body)
        parts[label] = body[start + len(label):end].strip()
    return parts


def ordered_tasks(text):
    tasks = []
    for match in re.finditer(r"^\d+\.\s+(.*?)(?=^\d+\.\s|\Z)", text, re.S | re.M):
        item = " ".join(match.group(1).split())
        if " — " in item:
            title, _, rest = item.partition(" — ")
        elif ": " in item:
            title, _, rest = item.partition(": ")
        else:
            title, _, rest = item.partition(". ")
        rest = rest.strip()
        tasks.append((title.strip(), rest[:1].upper() + rest[1:]))
    return tasks


def join_multiline_links(text):
    """The fused renderer refuses a link description that spans lines."""
    link = re.compile(r"\[\[[^\[\]]*?\](?:\[[^\[\]]*?\])?\]", re.S)
    def join(match):
        joined = re.sub(r"\s*\n\s*", " ", match.group(0))
        return joined.replace("[ ", "[").replace(" ]", "]")

    return link.sub(join, text)


def indent_checkbox_continuations(text):
    """The renderer indents a checkbox item's continuation lines by two."""
    out, in_box = [], False
    for line in text.split("\n"):
        if re.match(r"^- \[[ X]\] ", line):
            in_box = True
        elif in_box and re.match(r"^ {3,}\S", line):
            line = "  " + line.lstrip()
        elif not line.startswith(" "):
            in_box = False
        out.append(line)
    return "\n".join(out)


class MergeError(Exception):
    """A card the script refuses to merge, with the reason to print."""


MERGED_NOTE = (
    "** Codex-ready refinement\n"
    "Vetted by the supervisor and merged into the card body.\n"
)
# A merged note under grooming: the heading, an optional properties drawer
# from `c stamp`, the merged line, and everything up to the next heading.
MERGED_NOTE_RE = re.compile(
    r"^\*\* Codex-ready refinement[^\n]*\n(?::PROPERTIES:\n.*?:END:\n)?"
    r"Vetted by the supervisor and merged into the card body\.\n"
    r".*?(?=^\*{1,2} |\Z)",
    re.M | re.S,
)
SCOPE_LABELS = ("Allowed paths:", "Out of scope:", "Done when:", "Stop and record if:")


def section(s, name):
    """The body match of a top-level `* NAME` heading, after its drawer."""
    return re.search(
        rf"^\* {re.escape(name)}\n(:PROPERTIES:\n.*?:END:\n)?(.*?)(?=^\* )", s, re.M | re.S
    )


def earlier_merge(s):
    """Name the sections an earlier merge left in the card body."""
    found = []
    if MERGED_NOTE_RE.search(s):
        found.append("a merged `** Codex-ready refinement` note under grooming")
    scope = section(s, "Scope and gate")
    paths = len(re.findall(r"^Allowed paths:", scope.group(2), re.M)) if scope else 0
    if paths >= 2:
        found.append(f"{paths} `Allowed paths:` paragraphs in Scope and gate")
    return found


def scope_without_labelled(scope):
    """Scope paragraphs minus the labelled sections, keeping decisions and prose.

    A checkbox list that follows a dropped `Done when:` paragraph after a blank
    line is dropped with it."""
    kept, dropping = [], False
    for para in re.split(r"\n[ \t]*\n", scope.strip()):
        if not para.strip():
            continue
        if para.startswith(SCOPE_LABELS):
            dropping = True
        elif not (dropping and para.startswith("- [")):
            dropping = False
            kept.append(para)
    return kept


def merge(card, decision, drop, replace=False):
    path = NOTES / f"C{card}" / "index.org"
    s = path.read_text()
    earlier = earlier_merge(s)
    if earlier and not replace:
        raise MergeError(
            f"C{card} already holds a merged refinement ({'; '.join(earlier)}): "
            "consolidate by hand or rerun with --replace"
        )
    # A new proposal is appended after any earlier, already merged ones.
    head = s.rindex("\n** Codex-ready refinement") + 1
    nxt = re.search(r"^\*{1,2} ", s[head + 3:], re.M)
    end = head + 3 + nxt.start() if nxt else len(s)
    body = re.sub(r"\A[^\n]*\n(:PROPERTIES:\n.*?:END:\n)?", "", s[head:end], flags=re.S)
    if body.startswith("Vetted by the supervisor and merged"):
        raise MergeError(f"C{card} has no unmerged `** Codex-ready refinement` proposal")
    parts = split_sections(normalise_labels(body))
    note = MERGED_NOTE
    if "Recommended split:" in parts:
        note += "\nRecommended split: " + parts["Recommended split:"] + "\n"
    before = s[:head]
    if replace:
        before = MERGED_NOTE_RE.sub("", before)
    s = before + note + s[end:]

    title = re.search(r"^#\+title: C\d+ — (.*)$", s, re.M).group(1).strip()
    ctx = section(s, "Context")
    old = ctx.group(2).strip()
    if replace or old in ("", title):
        text = parts["Context:"]
    else:
        text = old + "\n\n" + parts["Context:"]
    s = s[:ctx.start(2)] + "\n" + text + "\n\n" + s[ctx.end(2):]

    scope = (
        "\nAllowed paths: " + parts["Allowed paths:"]
        + "\n\nOut of scope: " + parts["Out of scope:"]
        + "\n\nDone when:\n" + parts["Done when:"]
        + "\n\nStop and record if: " + parts["Stop and record if:"]
        + "\n"
    )
    if decision:
        scope += "\n" + decision + "\n"
    tasks = [t for t in ordered_tasks(parts["Ordered small tasks:"]) if t[0] not in drop]
    old_tasks = []
    if replace:
        s, old_tasks = replace_merged(s, scope, tasks)
    else:
        s = merge_fresh(s, scope, tasks)
    s = indent_checkbox_continuations(join_multiline_links(s))
    path.write_text(s)
    print(f"merged C{card}")
    for title in old_tasks:
        print(f"  old task left in place, cancel with `c todo`: {title}")


def merge_fresh(s, scope, tasks):
    """First merge: scope goes before the first TODO, which becomes task 1."""
    s = s.replace("\nDefine allowed paths and acceptance evidence before implementation.\n", "", 1)
    first = re.search(r"^\* TODO ", s, re.M).start()
    s = s[:first].rstrip("\n") + "\n" + scope + "\n" + s[first:]

    todo = re.search(r"^\* TODO ([^\n]*)\n(:PROPERTIES:\n.*?:END:\n)?", s, re.M | re.S)
    after = re.search(r"^\* ", s[todo.end():], re.M)
    old_end = todo.end() + after.start() if after else len(s)
    # The old description is replaced; its sub-headings stay under task 1.
    old_body = s[todo.end():old_end]
    sub = re.search(r"^\*\* ", old_body, re.M)
    tail = "\n" + old_body[sub.start():].rstrip("\n") + "\n" if sub else ""
    title, line = tasks[0]
    new = f"* TODO {title}\n{todo.group(2) or ''}\n{line}\n" + tail
    for title, line in tasks[1:]:
        new += f"\n* TODO {title}\n\n{line}\n"
    return s[:todo.start()] + new + "\n" + s[old_end:]


def replace_merged(s, scope, tasks):
    """Later merge: labelled scope replaced, new tasks before the old ones."""
    section_match = section(s, "Scope and gate")
    kept = scope_without_labelled(section_match.group(2))
    text = "\n" + "".join(p + "\n\n" for p in kept) + scope.lstrip("\n") + "\n"
    s = s[:section_match.start(2)] + text + s[section_match.end(2):]

    first = re.search(r"^\* (?:TODO |COMMENT grooming)", s, re.M).start()
    new = "".join(f"* TODO {title}\n\n{line}\n\n" for title, line in tasks)
    s = s[:first].rstrip("\n") + "\n\n" + new + s[first:]
    old = re.findall(r"^\* TODO (.*)$", s[first + len(new):], re.M)
    return s, old


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--decisions", type=Path)
    parser.add_argument("--drop", type=Path)
    parser.add_argument("--replace", action="store_true",
                        help="replace an earlier merged refinement instead of refusing")
    parser.add_argument("--notes", type=Path, help="notes directory (default: the repository's)")
    parser.add_argument("cards", nargs="+")
    args = parser.parse_args()
    global NOTES
    if args.notes:
        NOTES = args.notes
    decisions = json.loads(args.decisions.read_text()) if args.decisions else {}
    drops = json.loads(args.drop.read_text()) if args.drop else {}
    failed = False
    for card in args.cards:
        card = card.lstrip("C")
        try:
            merge(card, decisions.get(card, ""), set(drops.get(card, [])), args.replace)
        except MergeError as err:
            print(f"refused: {err}", file=sys.stderr)
            failed = True
    if failed:
        sys.exit(1)


if __name__ == "__main__":
    main()
