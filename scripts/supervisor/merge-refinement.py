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
- The card's first TODO heading becomes ordered task 1 (keeping its ID);
  the remaining ordered tasks become new TODO headings.
- The grooming heading keeps a one-line note that the refinement was merged.

Usage: merge-refinement.py [--decisions FILE] [--drop FILE] CARD...
  --decisions  JSON object {"<id>": "decision text"} appended to Scope and gate
  --drop       JSON object {"<id>": ["task title", ...]} of tasks moved elsewhere

Afterwards run `c stamp` on the cards, `c check`, and the corpus tests
(`touch build.rs; scripts/guarded-cargo test --workspace -- repository
plain_keeps_`) before committing.
"""
import argparse
import json
import re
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


def merge(card, decision, drop):
    path = NOTES / f"C{card}" / "index.org"
    s = path.read_text()
    # A new proposal is appended after any earlier, already merged ones.
    head = s.rindex("\n** Codex-ready refinement") + 1
    nxt = re.search(r"^\*{1,2} ", s[head + 3:], re.M)
    end = head + 3 + nxt.start() if nxt else len(s)
    body = re.sub(r"\A[^\n]*\n(:PROPERTIES:\n.*?:END:\n)?", "", s[head:end], flags=re.S)
    parts = split_sections(normalise_labels(body))
    note = (
        "** Codex-ready refinement\n"
        "Vetted by the supervisor and merged into the card body.\n"
    )
    if "Recommended split:" in parts:
        note += "\nRecommended split: " + parts["Recommended split:"] + "\n"
    s = s[:head] + note + s[end:]

    title = re.search(r"^#\+title: C\d+ — (.*)$", s, re.M).group(1).strip()
    ctx = re.search(r"^\* Context\n(:PROPERTIES:\n.*?:END:\n)?(.*?)(?=^\* )", s, re.M | re.S)
    old = ctx.group(2).strip()
    text = parts["Context:"] if old in ("", title) else old + "\n\n" + parts["Context:"]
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
    s = s.replace("\nDefine allowed paths and acceptance evidence before implementation.\n", "", 1)
    first = re.search(r"^\* TODO ", s, re.M).start()
    s = s[:first].rstrip("\n") + "\n" + scope + "\n" + s[first:]

    tasks = [t for t in ordered_tasks(parts["Ordered small tasks:"]) if t[0] not in drop]
    todo = re.search(r"^\* TODO ([^\n]*)\n(:PROPERTIES:\n.*?:END:\n)?", s, re.M | re.S)
    after = re.search(r"^\* ", s[todo.end():], re.M)
    old_end = todo.end() + after.start() if after else len(s)
    title, line = tasks[0]
    new = f"* TODO {title}\n{todo.group(2) or ''}\n{line}\n"
    for title, line in tasks[1:]:
        new += f"\n* TODO {title}\n\n{line}\n"
    s = s[:todo.start()] + new + "\n" + s[old_end:]
    s = indent_checkbox_continuations(join_multiline_links(s))
    path.write_text(s)
    print(f"merged C{card}")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--decisions", type=Path)
    parser.add_argument("--drop", type=Path)
    parser.add_argument("--notes", type=Path, help="notes directory (default: the repository's)")
    parser.add_argument("cards", nargs="+")
    args = parser.parse_args()
    global NOTES
    if args.notes:
        NOTES = args.notes
    decisions = json.loads(args.decisions.read_text()) if args.decisions else {}
    drops = json.loads(args.drop.read_text()) if args.drop else {}
    for card in args.cards:
        card = card.lstrip("C")
        merge(card, decisions.get(card, ""), set(drops.get(card, [])))


if __name__ == "__main__":
    main()
