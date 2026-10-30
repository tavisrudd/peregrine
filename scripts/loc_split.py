#!/usr/bin/env python3
"""Report production versus test Rust code over time, and audit inline fixtures.

Classification follows the module tree, not file names. Each crate root
(src/main.rs, crates/*/src/lib.rs, ...) is production; integration tests under
tests/ are test; benches/ and examples/ are bench. A file reached through a
test-gated `mod x;` (`#[cfg(test)]`, `#[cfg(all(test, ...))]`) is test in its
entirety, and so is everything below it. Inside a production file, any item
gated on test (or marked `#[test]`) counts as test code from its first
attribute line to its last line, including items inside impl blocks and
function bodies. Rust files no root reaches are reported as unlinked (for
example .rs fixtures read with include_str!).

A code line is a line holding at least one token that is not a comment, the
same rule tokei uses; lines inside multi-line string literals are code.

Per-blob results are cached under ~/.cache/peregrine/loc-split/, so long
histories only tokenize changed files.

  scripts/loc_split.py                      # daily snapshots, last 14 days
  scripts/loc_split.py --days 30            # longer window
  scripts/loc_split.py --commits --since 2026-10-26   # per first-parent commit
  scripts/loc_split.py --rev HEAD~5 HEAD    # explicit revisions
  scripts/loc_split.py --audit              # inline tests and fixtures at HEAD
"""

import argparse
import datetime as dt
import json
import os
import posixpath
import subprocess
import sys

CACHE_VERSION = 2
CACHE_DIR = os.path.expanduser("~/.cache/peregrine/loc-split")
DEFAULT_PATHS = ["src", "crates", "tests"]
FIXTURE_MIN_LINES = 15
# Directories whose children are crates (<dir>/<name>/src/lib.rs, ...).
NESTED_CRATE_DIRS = ("crates", "tasks", "packages")


# --- tokenizer --------------------------------------------------------------

IDENT_START = set("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ_")
IDENT_CHARS = IDENT_START | set("0123456789")


def tokenize(src):
    """Yield (kind, text, start_line, end_line); lines are 1-based.

    Kinds: 'ident', 'str', 'punct', 'other'. Comments are dropped. The
    tokenizer only needs to be exact about what hides braces and newlines:
    comments (nested), strings (raw, byte, C), and char literals versus
    lifetimes.
    """
    i, n, line = 0, len(src), 1
    toks = []
    while i < n:
        c = src[i]
        if c == "\n":
            line += 1
            i += 1
        elif c in " \t\r":
            i += 1
        elif c == "/" and src.startswith("//", i):
            j = src.find("\n", i)
            i = n if j < 0 else j
        elif c == "/" and src.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif src.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            line += src.count("\n", i, j)
            i = j
        elif c in IDENT_START:
            j = i + 1
            while j < n and src[j] in IDENT_CHARS:
                j += 1
            word = src[i:j]
            # Raw / byte / C string prefixes.
            if word in ("r", "br", "cr") and j < n and src[j] in '#"':
                k = j
                while k < n and src[k] == "#":
                    k += 1
                if k < n and src[k] == '"':
                    close = '"' + "#" * (k - j)
                    e = src.find(close, k + 1)
                    e = n if e < 0 else e + len(close)
                    toks.append(("str", "", line, line + src.count("\n", i, e)))
                    line += src.count("\n", i, e)
                    i = e
                    continue
            if word in ("b", "c") and j < n and src[j] == '"':
                i = j  # fall through to the plain string on the next pass
                continue
            if word == "b" and j < n and src[j] == "'":
                i = j
                continue
            toks.append(("ident", word, line, line))
            i = j
        elif c == '"':
            j = i + 1
            while j < n and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            j += 1
            nl = src.count("\n", i, j)
            toks.append(("str", "" if nl else src[i + 1 : j - 1], line, line + nl))
            line += nl
            i = j
        elif c == "'":
            # Char literal or lifetime/label.
            if i + 1 < n and src[i + 1] == "\\":
                j = i + 2
                while j < n and src[j] != "'":
                    j += 1
                toks.append(("other", "", line, line))
                i = j + 1
            elif i + 2 < n and src[i + 2] == "'":
                toks.append(("other", "", line, line))
                i += 3
            else:
                j = i + 1
                while j < n and src[j] in IDENT_CHARS:
                    j += 1
                toks.append(("other", "", line, line))
                i = j
        elif c.isdigit():
            j = i + 1
            while j < n and (src[j] in IDENT_CHARS or src[j] == "."):
                if src[j] == "." and (j + 1 >= n or not src[j + 1].isdigit()):
                    break
                j += 1
            toks.append(("other", "", line, line))
            i = j
        else:
            toks.append(("punct", c, line, line))
            i += 1
    return toks, line


# --- item parser ------------------------------------------------------------

OPEN = {"(": ")", "[": "]", "{": "}"}
CLOSE = set(OPEN.values())


class Parser:
    def __init__(self, toks):
        self.t = toks
        self.match = self._matches()
        self.test_ranges = []  # (start_line, end_line)
        self.mods = []  # (name, path_attr, is_test, inline_path)
        self.includes = []  # (path, is_test) from include!("path")
        self.file_test = False
        self.literals = []  # (kind, start_line, end_line) for audit
        self.in_test_flags = []  # parallel to literals

    def _matches(self):
        m, stack = {}, []
        for k, (kind, text, *_rest) in enumerate(self.t):
            if kind != "punct":
                continue
            if text in OPEN:
                stack.append(k)
            elif text in CLOSE and stack:
                m[stack.pop()] = k
        return m

    def tok(self, k):
        return self.t[k] if k < len(self.t) else ("eof", "", 0, 0)

    def is_p(self, k, ch):
        kind, text, *_ = self.tok(k)
        return kind == "punct" and text == ch

    def parse_attr(self, k):
        """k at '#'. Returns (end_index_exclusive, inner, tokens)."""
        inner = self.is_p(k + 1, "!")
        b = k + 2 if inner else k + 1
        if not self.is_p(b, "[") or b not in self.match:
            return None
        e = self.match[b]
        return e + 1, inner, self.t[b + 1 : e]

    @staticmethod
    def attr_is_test(body):
        words = [t[1] for t in body if t[0] in ("ident", "punct")]
        if words == ["test"]:
            return True
        if not words or words[0] != "cfg" or len(words) < 2 or words[1] != "(":
            return False
        expr, _ = Parser._cfg_expr(words, 2)
        return expr

    @staticmethod
    def _cfg_expr(w, k):
        """Parse a cfg predicate at w[k]; return (test_only, next_index)."""
        if k >= len(w):
            return False, k
        head = w[k]
        if k + 1 < len(w) and w[k + 1] == "(" and head in ("all", "any", "not"):
            k += 2
            parts = []
            while k < len(w) and w[k] != ")":
                v, k = Parser._cfg_expr(w, k)
                parts.append(v)
                if k < len(w) and w[k] == ",":
                    k += 1
            k += 1
            if head == "all":
                return any(parts), k
            if head == "any":
                return bool(parts) and all(parts), k
            return False, k
        # Leaf: `test`, `feature = "x"`, `unix`, ...
        k += 1
        if k < len(w) and w[k] == "=":
            k += 2
        return head == "test", k

    def run(self):
        self.block(0, len(self.t), False, [], top=True)
        return self

    def block(self, k, end, in_test, inline_path, top=False):
        """Parse items/statements in t[k:end]."""
        first = True
        while k < end:
            start_k = k
            attr_test = False
            path_attr = None
            # Attributes.
            while k < end and self.is_p(k, "#"):
                a = self.parse_attr(k)
                if not a:
                    break
                nk, inner, body = a
                if self.attr_is_test(body):
                    if inner:
                        if top and first:
                            self.file_test = True
                        in_test = True
                    else:
                        attr_test = True
                if (
                    len(body) >= 3
                    and body[0][1] == "path"
                    and body[1][1] == "="
                    and body[2][0] == "str"
                ):
                    path_attr = body[2][1]
                k = nk
            first = False
            if k >= end:
                break
            item_test = in_test or attr_test
            # Module declarations.
            j = k
            if self.tok(j)[1] == "pub":
                j += 1
                if self.is_p(j, "("):
                    j = self.match.get(j, j) + 1
            if self.tok(j)[1] == "mod" and self.tok(j + 1)[0] == "ident":
                name = self.tok(j + 1)[1]
                if self.is_p(j + 2, ";"):
                    self.mods.append((name, path_attr, item_test, list(inline_path)))
                    self._mark(attr_test and not in_test, start_k, j + 2)
                    k = j + 3
                    continue
                if self.is_p(j + 2, "{") and (j + 2) in self.match:
                    close = self.match[j + 2]
                    self.block(j + 3, close, item_test, inline_path + [name])
                    self._mark(attr_test and not in_test, start_k, close)
                    k = close + 1
                    continue
            # Generic item or statement: runs to ';' or ',' at this level,
            # or ends after a brace group closes back to this level.
            last = k
            while k < end:
                kind, text, *_ = self.t[k]
                if kind == "punct" and text in (";", ","):
                    last = k
                    k += 1
                    break
                if kind == "punct" and text in OPEN and k in self.match:
                    close = self.match[k]
                    self._literal(k, close, item_test)
                    if text == "{":
                        self.block(k + 1, close, item_test, inline_path)
                        last = close
                        k = close + 1
                        # `else`, `;` and similar continuations start a new
                        # "item"; that is harmless since attrs bind forward.
                        break
                    k = close + 1
                    last = close
                    continue
                if (
                    kind == "ident"
                    and text == "include"
                    and self.is_p(k + 1, "!")
                    and self.is_p(k + 2, "(")
                    and self.tok(k + 3)[0] == "str"
                    and self.tok(k + 3)[1]
                ):
                    self.includes.append((self.tok(k + 3)[1], item_test))
                if kind == "str":
                    self._literal(k, k, item_test)
                last = k
                k += 1
            self._mark(attr_test and not in_test, start_k, last)

    def _mark(self, on, a, b):
        if on:
            self.test_ranges.append((self.t[a][2], self.t[b][3]))

    def _literal(self, a, b, in_test):
        kind = self.t[a][0]
        if kind == "str":
            s, e = self.t[a][2], self.t[a][3]
            if e - s + 1 >= 2:
                self.literals.append(("string", s, e, in_test))
        elif self.t[a][1] == "[":
            s, e = self.t[a][2], self.t[b][3]
            if e - s + 1 >= FIXTURE_MIN_LINES:
                self.literals.append(("array", s, e, in_test))


def analyze(src):
    toks, _ = tokenize(src)
    code_lines = set()
    for _kind, _text, s, e in toks:
        code_lines.update(range(s, e + 1))
    p = Parser(toks).run()
    test_lines = set()
    for s, e in p.test_ranges:
        test_lines.update(range(s, e + 1))
    test_code = len(code_lines & test_lines)
    # Largest top-level-ish test regions, for the audit.
    regions = sorted(
        ((len(code_lines & set(range(s, e + 1))), s, e) for s, e in p.test_ranges),
        reverse=True,
    )[:5]
    return {
        "code": len(code_lines),
        "test_code": test_code,
        "file_test": p.file_test,
        "mods": p.mods,
        "includes": p.includes,
        "regions": regions,
        "literals": [lit for lit in p.literals if lit[2] - lit[1] + 1 >= FIXTURE_MIN_LINES],
    }


# --- git and cache ----------------------------------------------------------


def git(*args):
    return subprocess.run(
        ["git", *args], check=True, capture_output=True, text=True
    ).stdout


class BlobCache:
    def __init__(self):
        self.path = os.path.join(CACHE_DIR, f"blobs-v{CACHE_VERSION}.json")
        self.dirty = False
        try:
            with open(self.path) as f:
                self.data = json.load(f)
        except (OSError, ValueError):
            self.data = {}

    def get_many(self, shas):
        missing = [s for s in dict.fromkeys(shas) if s not in self.data]
        if missing:
            proc = subprocess.Popen(
                ["git", "cat-file", "--batch"],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
            )
            out, _ = proc.communicate("\n".join(missing).encode() + b"\n")
            pos = 0
            for sha in missing:
                nl = out.index(b"\n", pos)
                header = out[pos:nl].split()
                size = int(header[2])
                body = out[nl + 1 : nl + 1 + size].decode("utf-8", "replace")
                pos = nl + 1 + size + 1
                self.data[sha] = analyze(body)
            self.dirty = True
        return {s: self.data[s] for s in shas}

    def save(self):
        if not self.dirty:
            return
        os.makedirs(CACHE_DIR, exist_ok=True)
        tmp = self.path + ".tmp"
        with open(tmp, "w") as f:
            json.dump(self.data, f)
        os.replace(tmp, self.path)


# --- module tree ------------------------------------------------------------


def roots(files):
    out = {}
    for f in files:
        parts = f.split("/")
        base = parts[-1]
        crate_rel = parts[2:] if parts[0] in NESTED_CRATE_DIRS else parts
        if crate_rel[:1] == ["src"] and len(crate_rel) == 2 and base in ("main.rs", "lib.rs"):
            out[f] = "prod"
        elif crate_rel[:2] == ["src", "bin"]:
            out[f] = "prod"
        elif crate_rel == ["build.rs"]:
            out[f] = "prod"
        elif crate_rel[:1] == ["tests"] and len(crate_rel) == 2:
            out[f] = "test"
        elif crate_rel[:1] in (["benches"], ["examples"]) and len(crate_rel) == 2:
            out[f] = "bench"
    return out


def child_paths(f, name, path_attr, inline_path, is_root):
    d = posixpath.dirname(f)
    base = posixpath.basename(f)
    mod_dir = d if is_root or base == "mod.rs" else posixpath.join(d, base[:-3])
    if path_attr is not None:
        if inline_path:
            return [posixpath.normpath(posixpath.join(mod_dir, *inline_path, path_attr))]
        return [posixpath.normpath(posixpath.join(d, path_attr))]
    nd = posixpath.join(mod_dir, *inline_path)
    return [posixpath.join(nd, name + ".rs"), posixpath.join(nd, name, "mod.rs")]


def classify(tree, info):
    """tree: {path: sha}; info: {sha: analysis}. Returns {path: category}."""
    cat = {}
    root_cats = roots(tree)
    stack = list(root_cats.items())
    while stack:
        f, c = stack.pop()
        if f in cat:
            # Prod reachability wins over test (a module used by both).
            if cat[f] == "prod" or c != "prod":
                continue
        a = info[tree[f]]
        if c == "prod" and a["file_test"]:
            c = "test"
        cat[f] = c
        for name, path_attr, is_test, inline_path in a["mods"]:
            for p in child_paths(f, name, path_attr, inline_path, f in root_cats):
                if p in tree:
                    stack.append((p, "test" if (is_test or c == "test") else c))
                    break
        for path, is_test in a["includes"]:
            p = posixpath.normpath(posixpath.join(posixpath.dirname(f), path))
            if p in tree:
                stack.append((p, "test" if (is_test or c == "test") else c))
    for f in tree:
        cat.setdefault(f, "unlinked")
    return cat


def read_tree(rev, paths):
    out = git("ls-tree", "-r", rev, "--", *paths)
    tree = {}
    for row in out.splitlines():
        meta, path = row.split("\t", 1)
        _mode, typ, sha = meta.split()
        if typ == "blob" and path.endswith(".rs"):
            tree[path] = sha
    return tree


def snapshot(rev, paths, cache):
    if rev == "WORKTREE":
        files = [
            f
            for f in git("ls-files", "-co", "--exclude-standard", "--", *paths).split()
            if f.endswith(".rs") and os.path.isfile(f)
        ]
        shas = subprocess.run(
            ["git", "hash-object", "-w", "--stdin-paths"],
            input="\n".join(files),
            check=True,
            capture_output=True,
            text=True,
        ).stdout.split()
        tree = dict(zip(files, shas))
    else:
        tree = read_tree(rev, paths)
    info = cache.get_many(tree.values())
    cat = classify(tree, info)
    totals = {"prod": 0, "test": 0, "bench": 0, "unlinked": 0}
    per_file = {}
    for f, c in cat.items():
        a = info[tree[f]]
        if c == "prod":
            t = a["test_code"]
            p = a["code"] - t
        elif c == "test":
            t, p = a["code"], 0
        else:
            totals[c] += a["code"]
            per_file[f] = (c, 0, 0, a)
            continue
        totals["prod"] += p
        totals["test"] += t
        per_file[f] = (c, p, t, a)
    return totals, per_file


# --- reports ----------------------------------------------------------------


def since_start(since):
    """Midnight for a bare date: git reads YYYY-MM-DD as that day at the current time."""
    return f"{since} 00:00" if len(since) == 10 else since


def first_parent_before(when, ref):
    out = git("rev-list", "-1", "--first-parent", f"--before={when}", ref).strip()
    return out or None


def fmt(n):
    return f"{n:,}"


def series(args, cache):
    rows = []
    if args.rev:
        revs = [(r, r) for r in args.rev]
    elif args.commits:
        since = since_start(
            args.since or (dt.date.today() - dt.timedelta(days=args.days)).isoformat()
        )
        log = git(
            "log", "--first-parent", "--reverse", f"--since={since}",
            "--format=%h %cd %s", "--date=format:%m-%d %H:%M", args.ref,
        ).splitlines()
        base = first_parent_before(since, args.ref)
        revs = ([(base, "base")] if base else []) + [
            (row.split()[0], row) for row in log
        ]
    else:
        today = dt.date.today()
        start = (
            dt.date.fromisoformat(args.since)
            if args.since
            else today - dt.timedelta(days=args.days)
        )
        revs = []
        d = start
        while d <= today:
            r = first_parent_before(f"{d.isoformat()} 00:00", args.ref)
            if r:
                revs.append((r, f"{d.isoformat()} 00:00"))
            d += dt.timedelta(days=1)
        revs.append((git("rev-parse", args.ref).strip(), f"{args.ref} now"))
    prev = None
    for rev, label in revs:
        totals, _ = snapshot(rev, args.paths, cache)
        rows.append((label, rev[:8], totals, prev))
        prev = totals
    w = max(len(r[0]) for r in rows) if rows else 10
    if args.commits:
        w = min(w, 70)
    print(
        f"{'when':<{w}}  {'rev':<8}  {'prod':>9}  {'test':>9}  {'test%':>5}"
        f"  {'Δprod':>7}  {'Δtest':>7}  {'other':>7}"
    )
    for label, rev, t, p in rows:
        tot = t["prod"] + t["test"]
        pct = 100 * t["test"] / tot if tot else 0
        dp = t["prod"] - p["prod"] if p else 0
        dtst = t["test"] - p["test"] if p else 0
        if args.commits and p and dp == 0 and dtst == 0 and not args.all:
            continue
        print(
            f"{label[:w]:<{w}}  {rev:<8}  {fmt(t['prod']):>9}  {fmt(t['test']):>9}"
            f"  {pct:5.1f}  {dp:>+7,}  {dtst:>+7,}  {fmt(t['bench'] + t['unlinked']):>7}"
        )
    if len(rows) > 1:
        a, b = rows[0][2], rows[-1][2]
        print(
            f"\n{rows[0][0]} → {rows[-1][0]}: prod {b['prod'] - a['prod']:+,},"
            f" test {b['test'] - a['test']:+,}"
        )


def audit(args, cache):
    rev = args.rev[0] if args.rev else "HEAD"
    totals, per_file = snapshot(rev, args.paths, cache)
    print(f"Audit of {rev}: prod {fmt(totals['prod'])}, test {fmt(totals['test'])}\n")

    inline = sorted(
        ((t, p, f, a) for f, (c, p, t, a) in per_file.items() if c == "prod" and t),
        reverse=True,
    )
    print(
        f"Production files with inline test code (move to a tests/ submodule file):"
        f" {len(inline)} files, {fmt(sum(r[0] for r in inline))} test lines\n"
    )
    print(f"{'test':>6}  {'prod':>6}  file  (largest test regions: lines)")
    for t, p, f, a in inline[: args.top]:
        regs = ", ".join(f"{s}-{e} ({n})" for n, s, e in a["regions"][:3])
        print(f"{t:>6}  {p:>6}  {f}  [{regs}]")

    lits = []
    for f, (c, _p, _t, a) in per_file.items():
        for kind, s, e, in_test in a["literals"]:
            is_test = c == "test" or (c == "prod" and in_test)
            if is_test:
                lits.append((e - s + 1, kind, f, s, e, c))
    lits.sort(reverse=True)
    by_file = {}
    for n, _kind, f, _s, _e, _c in lits:
        by_file[f] = by_file.get(f, 0) + n
    print(
        f"\nLarge literal fixtures in test code (≥{FIXTURE_MIN_LINES} lines):"
        f" {len(lits)} literals, {fmt(sum(x[0] for x in lits))} lines\n"
    )
    print(f"{'lines':>6}  {'kind':<6}  location  (file kind)")
    for n, kind, f, s, e, c in lits[: args.top]:
        where = "inline in prod module" if c == "prod" else "test file"
        print(f"{n:>6}  {kind:<6}  {f}:{s}-{e}  ({where})")
    print("\nFixture lines per file:")
    for f, n in sorted(by_file.items(), key=lambda kv: -kv[1])[: args.top]:
        print(f"{n:>6}  {f}")

    unl = sorted(f for f, (c, *_r) in per_file.items() if c == "unlinked")
    if unl:
        print(f"\nUnlinked .rs files (not reached from any crate root): {len(unl)}")
        for f in unl[: args.top]:
            print(f"        {f}")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--days", type=int, default=14, help="daily window length (default 14)")
    ap.add_argument("--since", help="start date YYYY-MM-DD (overrides --days)")
    ap.add_argument("--ref", default="main", help="history to walk (default main)")
    ap.add_argument("--commits", action="store_true", help="one row per first-parent commit")
    ap.add_argument("--all", action="store_true", help="with --commits, keep rows with no change")
    ap.add_argument("--rev", nargs="+", help="explicit revisions; WORKTREE means the working tree")
    ap.add_argument("--paths", nargs="+", default=DEFAULT_PATHS, help="trees to scan")
    ap.add_argument("--audit", action="store_true", help="inline-test and fixture audit")
    ap.add_argument("--top", type=int, default=30, help="rows per audit table")
    args = ap.parse_args()
    os.chdir(git("rev-parse", "--show-toplevel").strip())
    cache = BlobCache()
    try:
        (audit if args.audit else series)(args, cache)
    finally:
        cache.save()


if __name__ == "__main__":
    sys.exit(main())
