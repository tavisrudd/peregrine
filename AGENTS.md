# org-view agent guide

Read-only terminal viewer for Org, Markdown, and source files. README.md is the
user-facing spec.

## Product direction

- One user so far, and the project is days old. Change behaviour freely; no
  compatibility shims or migrations.
- Emacs-style UX: named commands, prefix keys, `M-x`, minibuffer editing keys,
  mark ring. It must feel instant on a phone over SSH and on a wide desktop.
- Target model: session → frames → windows → buffers. One frame today, but
  keep `FrameId` and frame-local state explicit in code and plans.
- Folds and zoom belong to the window, not the buffer. Links open in the
  current window.
- A real cursor (source position with column) is wanted; today there is only a
  line indicator. It depends on the source-position model landing first.
- Layout is responsive: tree and contents side by side when wide, stacked top
  and bottom at phone width, one window only when neither fits.
- No window operations (split, delete, resize) exist yet.
- Decisions and design: "User decisions" in
  `docs/window-and-position-plan-2026-09-28.org`. Open review findings and the
  remediation order: `notes/C1/report--code-review-2026-09-28.org`.

## Work tracking (C cards)

Work is tracked with Org C cards per `~/src/agentic-workflow/ORG-CARDS.org`,
using the `c` CLI (installed by Nix profile from `../agentic-workflow`).

- One lane, `org-view`, entry `notes/org-view/index.org`. `go`, `next?` and
  `go org-view` select it: read its `active/` symlinks, then `sequence.org` for
  the ranked next cards.
- `go C<ID>` or bare `C<ID>` selects `notes/C<ID>/index.org`. Read the lane
  entry and only the context the card names. `c C<ID>`, `c route C<ID>`,
  `c next`, `c list` and `c check` are the quick queries.
- A card has a top `* COMMENT meta` drawer (`CARD_ID`, `LANE`, `TODO_STATE`,
  `MODE`), `#+title`, a `* Context` heading, `* Scope and gate`, then top-level
  TODO task headings. Every heading has `ID` and `ADDED`.
- `active/` and `next/` symlinks are the only live status. `sequence.org` ranks
  next cards only; it is not history. `archive-log.org` gets one line per
  closeout.
- Create cards with `c new TITLE --origin ... --session-id ... --agent ...`,
  or reserve IDs with `c allocate`. Never pick an ID by hand or reuse one.
- Change state only with `c set C<ID> active|next|waiting|done --session-id ...
  --agent ...` (closing needs `--note` naming the result). It logs through
  `dss-org-agent` and moves the symlink.
- Use the session ID the harness exposes (for Claude Code, the UUID in the
  scratchpad path) for every `c` and `dss-org-agent` call. If none is
  observable, ask rather than invent one.
- Remediation cards link to findings in the C1 report by Org ID. When a fix
  lands, move the finding to `DONE` with `dss/org-agent-todo-by-id`, and tick
  the card's task heading the same way.
- Keep everything for a small task in its `index.org`: notes, results and
  evidence go under the task heading they belong to. Create a separate
  `notes/C<ID>/report--<slug>.org` only when the output is large enough to
  bury the card, such as a multi-section review or a measurement write-up, and
  link it from the card. Do not create extra Org files otherwise.
- Commit card files with the work; stage explicit paths only.

### `go` with no other instruction

A session that starts with a bare `go` runs this loop without asking:

1. Read `notes/org-view/index.org`. If `active/` holds a card, resume it.
   Otherwise take the first card in `sequence.org` whose gate is met and run
   `c set C<ID> active`.
2. Read the card and only the context it names. Work its open task headings
   in order. For a remediation card, each task is one finding in the C1
   report: read the finding, fix it, and add a regression test.
3. After each fix, run the three workflow checks and the docs check below,
   then commit the fix and its doc updates together with a message naming the
   C ID. Move the finding and the card task to `DONE` with
   `dss/org-agent-todo-by-id`, and commit those note changes with the fix.
4. Stop at the first of: the card's gate is met (`c set C<ID> done --note ...`
   naming the commits, then commit the card files); a user decision or
   external dependency blocks progress (`c set C<ID> waiting --note ...`
   stating the question); or the session is ending. Never widen scope: record
   unrelated discoveries as a new card or a note, not as extra work.
5. End the reply with a one-line vibe check and the next route to paste, for
   example `go` or `go C5 consolidate navigation state`.

## Architecture

- `src/main.rs`: CLI, Org/Markdown rendering, `--print`/`--tree`/`--jump`, `rg` ID lookup.
- `src/tui.rs`: `App`, event loop, drawing, most modes; `HELP` is the `?` list.
- `src/tui/keymap.rs`: named commands and key sequences. Bind new keys here.
- `src/tui/source_view.rs`, `src/source_outline.rs`: source view, tree-sitter outlines.
- `src/tui/async_open.rs`: `WorkerJob` / `WorkerPermit` background primitives.
- `crates/ov-render`: cell renderer. Only plain ASCII source rows use it (via
  `legacy`); other rows use the ANSI string path in `tui.rs`, which has its own
  copies of the colours. Change both.
- Design: `docs/adr-0001-render-system.org`, `docs/window-and-position-plan-2026-09-28.org`,
  `docs/architecture-review-2026-09-26.org`. Backlog: `docs/backlog.org`.

## Performance rules

Read `performance.org` before any change that touches input, drawing, caches,
or background work. It is the standing requirement: frame budget, threading,
cache ownership, and how to measure. Repo mechanics it does not cover:

- Background work goes through `WorkerJob::spawn`; blocking helpers take
  `&WorkerPermit`. Dropping a job discards its result but not its thread, so
  wrap external tools in `timeout --kill-after=...`.
- Picker/preview changes: test typing, Esc/C-g, and cursor stability on a large
  synthetic listing before measuring speed (`notes/file-picker-regression-2026-09-28.md`).

## Workflow

```sh
cargo fmt --check
cargo test --workspace      # plain `cargo test` skips ov-render
cargo clippy --workspace --all-targets -- -D warnings
```

- Every commit must pass all three with zero warnings. Fix clippy findings; do
  not add `#[allow(...)]` without a comment saying why.
- Edition 2021: no `if let ... && let` chains.
- Widths: use `unicode-width`; guard `usize` subtraction for narrow terminals.
- Tests: assert on ANSI-stripped text, not escape codes; no leftover `eprintln!`.

## Docs

Docs describe the current state. A change is not done until the docs it
affects are true, and the doc update lands in the same commit as the code.

Which doc owns what:

- `README.md`: user-facing behaviour — keys, flags, environment variables,
  config files, link forms, runtime tools. `HELP` in `src/tui.rs` must list the
  same keys.
- `AGENTS.md`: product direction, architecture map, workflow. Update the
  architecture list when a module moves or a new one appears.
- `docs/window-and-position-plan-2026-09-28.org`, `docs/adr-0001-render-system.org`,
  `docs/architecture-review-2026-09-26.org`: design and plans. When work
  implements, changes, or abandons a plan step, update that step's status in
  the same commit. Record new user decisions under "User decisions".
- `performance.org`: standing performance rules, plus its "current
  implementation and debt" section, which must match the code.
- `docs/backlog.org`: ideas not yet carded. Mark items DONE when they land, or
  replace an item with a link to the card that took it.
- `notes/C<ID>/index.org`: card state, task notes and small results; a
  separate report file only for large outputs. Dated measurement or review logs are
  history: do not rewrite them; add a one-line "superseded by …" note when
  they go stale.

Docs check before each commit:

- Search the docs for every key, flag, command name, file, function or type
  the change renames, removes or adds (`rg -n NAME README.md AGENTS.md docs
  performance.org`), and fix every stale mention.
- If behaviour changed and no doc mentions it, add it where the table above
  says it belongs.
- If a doc contradicts itself or another doc, fix it now or record it on a
  card; never leave it silently.

Style:

- Plain, full sentences, written for a reader arriving cold. Name things
  instead of using bare section numbers or placeholder letters.
- State the current behaviour, not the history of how it changed.
- No counts that go stale: line counts, test counts, module counts.
- Never use the words "honest", "honestly" or "honesty".
- Align Markdown and Org table columns.
- Org headlines are short noun phrases: a few words, no sentences, no
  filler. Do not repeat what the file or directory already says: no C IDs in
  headlines. A card's `#+title` is `C<ID> — Short title`.
- Link generously: a file, heading or spot named in prose should be a link,
  not verbatim text. Use only these link forms (handled by
  `~/.emacs.d/lisp/dss-org-git-link.el` and by `ov`):
  - Files: `[[file-rev:SHA:repo/relative/path][label]]`, never `file:`. `SHA`
    is the short hash of a commit that already contains the target; new files
    get linked after the commit that adds them. The link opens the working
    tree copy and falls back to that revision if the file moves or goes away.
  - Org headings: `[[id:org:...][label]]`, never `::*Heading` words. Give the
    target heading an ID first (`org-id-get-create`) if it lacks one.
  - A spot inside a section: put a `<<anchor-name>>` target there and link it
    with `[[file-rev:SHA:path::anchor-name][label]]`, or `[[anchor-name]]`
    within the same file.
  - Source files: link the file only; name the symbol in the label, because a
    heading-style search does not work in source buffers.
- Use a diagram when a structure, flow, dependency order or layout is easier
  to see than to read. Prefer a simple plain-text diagram in a
  `#+begin_example` block whenever it is enough. Use a `#+begin_src mermaid`
  block only for graphs too tangled to draw by hand.
- Put commands a reader will run in `#+begin_src sh` Babel blocks, with a
  comment per line when it is not obvious.
