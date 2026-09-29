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
  `dss-org-agent` and moves the symlink. Use observed session IDs; never invent
  provenance.
- Remediation cards link to findings in the C1 report by Org ID. When a fix
  lands, move the finding to `DONE` with `dss/org-agent-todo-by-id`, and tick
  the card's task heading the same way.
- Put results and evidence in `notes/C<ID>/report--<slug>.org`, not in the
  card. Commit card files with the work; stage explicit paths only.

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
- Key, flag, env, or config changes: update README.md and `HELP` in the same commit.
- Mark `docs/backlog.org` items DONE when they land. No counts in docs.
