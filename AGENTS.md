# org-view agent guide

Read-only terminal viewer for Org, Markdown, and source files. README.md is the
user-facing spec.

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

- Edition 2021: no `if let ... && let` chains.
- Widths: use `unicode-width`; guard `usize` subtraction for narrow terminals.
- Tests: assert on ANSI-stripped text, not escape codes; no leftover `eprintln!`.
- Key, flag, env, or config changes: update README.md and `HELP` in the same commit.
- Mark `docs/backlog.org` items DONE when they land. No counts in docs.
