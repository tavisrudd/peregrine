# peregrine agent guide

Terminal viewer for Org, Markdown, and source files. Viewing never edits viewed files,
except that survey mode writes answers back to the surveyed file (window plan,
=decision-survey-writes=). The explicit =pere fix-org-links= maintenance command
repairs revision-pinned Org links. README.md is the user-facing spec. This file has four parts: product direction, architecture,
performance, and the workflow rules every session follows. It ends with the
context docs to read for the area you change.

The explicit =core/interaction-stats-dump= command writes a new diagnostic JSON
file in the state directory; interaction statistics otherwise stay in process memory.

## Product direction

- One user so far, and the project is days old. Change behaviour freely; no
  compatibility shims or migrations.
- Emacs-style UX: named commands, prefix keys, `M-x`, minibuffer editing keys,
  mark ring. It must feel instant on a phone over SSH and on a wide desktop.
- Target model: session → frames → windows → buffers. One frame today, but
  keep `FrameId` and frame-local state explicit in code and plans.
- Folds belong to the buffer (use an indirect buffer for a second fold
  state, as in Emacs); zoom belongs to the window. Links open in the
  current window by default.
- Never show a loading state (hard rule; window plan,
  `decision-no-loading-states`): no "Loading…" text, spinner, placeholder or
  blank flash. A pane keeps its previous complete content until the
  replacement is ready; only work that runs past its deadline may say so.
- Window point retains validated source bytes and affinity. A focused-window
  cursor moves by displayed cells, words and rows with a preferred column, where
  producer correspondence proves the displayed boundary. Exact saved marks and
  history are on C357; single bounded position maps are parked on C359.
- The tree is hidden until summoned. Layout is responsive: tree and contents
  side by side when wide, the focused window alone when the pair does not fit.
  No stacked layout for now.
- Live windows split side by side (`C-x 3`) or top and bottom (`C-x 2`),
  including nesting, with `C-x o`, `C-x 0`, `C-x 1`, Emacs resize commands
  and divider dragging. Resize bindings belong to the shared global keymap
  (`Scope::Global`); the frame tree owns split ratios and window minima.
- Decisions and design: "User decisions" in
  `docs/window-and-position-plan-2026-09-28.org`. Review findings:
  `notes/C1/report--code-review-2026-09-28.org`. Live work order comes from `c next`.

## Architecture

- One implementation per behaviour. A feature shared by several views or
  pickers (preview, current-line highlight, landing pulse, search matches,
  echo messages) lives in one place; where uses differ, they set explicit
  options on it rather than copying it. When you find two copies, record
  them on a card to merge.
- Build those shared behaviours as generic interfaces (traits) over the
  object model (session → frames → windows → buffers), not as helpers for
  one view: a buffer exposes its rows, outline, links, point and folds;
  window behaviours (current-line highlight, pulse, preview, header, and
  movement primitives such as point, paging, wheel and tree navigation)
  are written once against those interfaces. Org, Markdown, source and
  generated buffers such as `*log*` implement them.
- The major mode is an explicit part of the object model: every buffer
  has one. Only the mode-loading code knows about file types: it picks a
  buffer's major mode from the file type rules (like Emacs's
  `auto-mode-alist`; later also hooks). Everything after that delegates to
  the mode; nothing else branches on extensions, file types or view kinds.
- Dispatch like Emacs generic functions or Haskell type classes: one small
  trait per behaviour, with default methods; a mode implements the traits it
  supports; generic code asks for the capability and calls it. Never by
  repeated `match` or `if` on a mode, kind or file type across the code,
  and never by custom code per mode: a mode's trait implementations only
  answer small questions about its text (where its headings, items, links
  or symbols are), while the behaviour itself (moving, scrolling,
  highlighting, previewing, history) is written once.
- As in Emacs, generic commands use APIs that each major mode exposes,
  the way `beginning-of-defun`, `outline-next-heading` and imenu call a
  mode's `beginning-of-defun-function`, `outline-regexp` and
  `imenu-create-index-function`. Org mode supplies headings and list items,
  source modes their tree-sitter symbols, `*log*` its entries; the generic
  primitive owns the behaviour, the mode only answers questions about its
  text.
- Every interaction is a named interactive command that belongs to a mode, as
  in Emacs: a key, a mouse click, the wheel or a hover action is bound in a
  keymap (global, a major mode's, or a minor mode's such as a picker's) to a
  command with a name and a doc string, and no view reacts to raw input
  outside a keymap. Every name is qualified by a namespace, as data: built-ins
  are in `core` (`core/org-mode`, `core/find-file-mode`,
  `core/find-file-toggle-root`), extensions name theirs explicitly; namespaces
  can nest, but built-ins use plain `core/` and names stay short; a mode's
  command is `<ns>/<mode>-<cmd>`; key bindings name commands fully qualified;
  the model is always qualified, and dropping `core/` is an explicit per-UI
  choice passed to the one function that renders names (only `M-x` makes it,
  for now) (window plan, `decision-mode-names`). New behaviour arrives as a
  new command in the right map, so `M-x` and `*help*` list it. The point: a
  mode's related commands are then easy to find, customize (rebind) and
  document together.
- Custom, per-view implementations are a last resort and need the user's
  explicit OK first: extend the shared interface or add an option instead.
  If neither works, stop, ask with the reason, and record the answer on the
  card before writing one.

## Code layout

The main crate is a library (`src/lib.rs`, whose `run` calls `cli::run` in `src/cli.rs`) and a
thin `pere` binary (`crates/pere-bin/src/main.rs`) that passes the build identity in; its unit tests run with
`cargo test --lib`. `src/mode.rs` holds the major modes and the mode loader; `src/tui.rs` and `src/tui/` are the viewer, with
`src/tui/outline_tree.rs` owning the shared document and source tree controller; `src/render.rs` and
`src/render/` are the Org and Markdown renderer. Workspace leaf crates
`crates/pere-render` and `crates/pere-text` hold cell types and text sanitation;
`crates/pere-input` owns terminal input and `crates/pere-ext` the extension host.
`crates/pere-core` holds the interfaces mode packages fill (the qualified command
names, the face table with the active theme, `MajorMode` with its typed
capability records, `ModePackage`, the catalog with the loader and content
detection, file type rule patterns, the grammar descriptor and the
plain-valued capability traits) and names no mode, grammar or package. `crates/pere-runtime`
holds runtime services (workers, wake, platform adapters, event tracing and
panic capture), which the application names from its root as `crate::worker`
and so on, as it names `crate::command_name` from `pere-core`. `crates/pere-syntax` holds the
shared source-language engines that language modes fill (outline, highlight, xref data) and
the ancestor modes `fundamental-mode`, `text-mode` and `prog-mode`; it names no language. `crates/pere-lang` holds the
tree-sitter language modes as one package and `crates/pere-modes` the base modes (icon-only,
bat-syntax, YAML and configuration modes) as another; the library names both only in its tests. `crates/pere-test-support` holds
fixtures shared by crates; `crates/pere-bin` owns the binary and integration
tests. `crates/pere-bin/src/application_packages.rs` lists the application mode packages.
Design documents are in `docs/` and cards and reports in `notes/`. Each area's module map,
implementation notes and recorded debt are in its context doc, routed below.

- Design: `docs/adr-0001-render-system.org`, `docs/adr-0002-input-listener-and-monitored-wait.org`,
  `docs/window-and-position-plan-2026-09-28.org`, `docs/architecture-review-2026-09-26.org`. All planned work belongs in cards.

## Context docs

Read Org documents through `pere FILE` or `pere peek TARGET [FILE]` for a specific
heading or ID. Non-TTY output is detected automatically. Use `rg` to locate
targets; do not use `cat` to read Org files.
Read the forward sequence through `c next --limit N`, choosing a limit that
shows the needed planning range together with live card status.

Read the doc for your area before you change it, in addition to this file.
A change that spans areas reads each one. Update the doc when the change makes
a line in it untrue.

| Area you change                                        | Read                                                                                             |
|--------------------------------------------------------|--------------------------------------------------------------------------------------------------|
| Renderer, documents, folds, Org scan, projections      | docs/context/render.org                                                                          |
| Canvas, presenter, event loop, pacing, faces,          | docs/context/drawing-and-input.org                                                               |
| header, modeline, movement, narrowing, keymap          |                                                                                                  |
| Threads, child processes, worker holds, stages         | docs/context/background-work.org                                                                 |
| Source views, tree-sitter outlines, highlighting       | docs/context/source-view.org                                                                     |
| Pickers, preview, history, marks, overlays, modes      | docs/context/navigation-and-pickers.org                                                          |
| File information, editor handoff, CLI output           | docs/context/file-info-and-external.org                                                          |
| Browser build, sandbox, platform adapters             | docs/context/browser-demo.org                                                                    |
| Git resources, controller schemes, socket providers    | docs/context/resource-providers.org                                                              |
| WebAssembly extension host, compile, artifact cache    | docs/context/extensions.org                                                                      |
| Any change to rendering, drawing, presenter, input, caches, reflow or background jobs (the comparison recipe); bench scripts | docs/context/measurement.org                                                                     |
| Following links, link hover and pulse, `q`/`b` back    | docs/context/navigation-and-pickers.org, docs/context/source-view.org (restarts in source views) |
| Any UI-visible change (before done)                    | docs/context/ui-testing.org                                                                      |
| Cards, findings, lane files                            | docs/context/cards.org                                                                           |
| Writing or editing Org in notes/ or docs/              | docs/context/org-links.org                                                                       |
| Design intent and user decisions                       | docs/window-and-position-plan-2026-09-28.org,                                                    |
|                                                        | docs/adr-0001-render-system.org,                                                                 |
|                                                        | docs/adr-0002-input-listener-and-monitored-wait.org,                                             |
|                                                        | docs/architecture-review-2026-09-26.org                                                          |

To find the doc for a file you will change: `rg -n '^#\+routes:' docs/context` — a route
ending in `*` covers every path with that prefix. A file claimed by two docs reads both.

## Performance rules

Read `performance.org` before any change that touches input, drawing, caches,
or background work. It is the standing requirement: frame budget, threading,
cache ownership, and how to measure. Repo mechanics it does not cover:

- Background work goes through `WorkerJob::spawn`; blocking helpers take
  `&WorkerPermit`. Dropping a job cancels it: child processes started with
  `WorkerPermit::run` are killed and reaped, and long loops should poll
  `WorkerPermit::cancelled`. Pure Rust work that never polls still runs to
  its end. Run external tools through `WorkerPermit::run` or `run_command`,
  which enforce deadlines in-process; never through GNU `timeout`.
- Review every larger change for performance regressions before it lands:
  a change that modifies an existing path in rendering, drawing, the
  presenter, input, caches, reflow or background jobs gets the default
  fast-build instruction guard through
  `scripts/bench_fast.py`, per `docs/context/measurement.org`. Performance
  cards and checkpoints use full retained release comparisons through
  `scripts/retain-bin.sh --tests` and `scripts/bench_ab.py`, including output
  parity and the `source_scroll_harness` for draw-path changes. Both tiers
  interleave arms with an A/A null. Record meaningful results and limitations
  in the commit's finding note.
  New per-row or per-frame loops get an allocation regression (`count_allocations`).
  The recipe is in `docs/context/measurement.org`.
  An additive change that leaves existing paths unchanged (a new mode, a new
  command reached only when invoked) runs no benchmark: fmt, clippy, the
  tests, and a read of the change against `performance.org` (Tavis,
  2026-11-16).

## Workflow rules

A Codex worker supervised by a Claude Code session follows
`scripts/supervisor/PROTOCOL.md`, which overrides the `go` loop's card-state,
commit and deploy permissions below; the supervisor follows
`scripts/supervisor/RUNBOOK.md`.

### 1. Starting a session: `go`

A session that starts with a bare `go` runs this loop without asking:

1. Read `notes/peregrine/index.org` and `c next`. Resume the active card
   assigned to your worktree; preserve work owned by other agents. Otherwise
   take the first eligible card in the forward sequence shown by `c next`
   and run `c set <ID> active`.
2. Read the card and the context it names, then the context doc of each area
   its allowed paths touch (routing table under "Context docs"; each doc's
   `#+routes:` line lists its files). Work its open task headings in order. For a remediation card, each task is one finding in the C1
   report: read the finding, fix it, and add a regression test.
3. After each fix: run the code checks and the docs check, commit the fix with
   its doc and note updates, and mark the finding and card task `DONE`.
4. At a verified card gate: run `c set <ID> done --note ...` naming the commits,
   then commit the card and lane files. If the task's work has been merged,
   deploy committed main with `make deploy` as part of closing the task. This
   is standing user authorization to deploy without asking again.
   When the user requests continuous
   execution, take the first eligible next card from `c next` and continue;
   do not require another `go`. Stop at the first of:
   - the assigned bounded task ends without continuous execution requested;
   - a user decision or external dependency blocks progress:
     `c set <ID> waiting --note ...` stating the question;
   - the session is ending.
5. When the session actually ends, give a one-line vibe check and next route, for
   example `go` or `go C5 navigation state`.

`go C<ID>` or a bare `C<ID>` works the same loop on that card. `go`, `next?`
and `go peregrine` all select the single lane.

Never widen scope. Record unrelated discoveries as a new card (`c new`) or a
note under the current task, not as extra work.

In this repository, `go` (or `go C<ID>`) is the user's standing permission to
commit the card's work, to run `c set`, and to fix the `c` tool, without asking
first. It does not permit pushing, rewriting history, or discarding changes
you did not make; stop and ask before any of those.

### 2. Cards and the lane

Work is tracked as Org C cards per `~/src/agentic-workflow/ORG-CARDS.org`,
through the `c` CLI (installed by Nix profile from `../agentic-workflow`).

`c` is the source of truth for live work planning and status. Task plans,
scope, dependencies and acceptance gates live in cards; `sequence.org` is
the sole ranked queue input displayed by `c next`. Change states through `c`,
and inspect card/worktree assignments before resuming active work owned by
another agent. Do not create ad hoc work-plan documents or parallel status
lists. Design documents record intent and contracts, and dated reports retain
evidence; neither supplies another execution queue or overrides live card gates.

- One lane, `peregrine`: `notes/peregrine/index.org` (routing),
  `sequence.org` (ranked next cards only, never history), `archive-log.org`
  (one line per closeout), and the `active/` and `next/` symlinks, which are
  the only live status.
- One card per task: `notes/C<ID>/index.org`. It has a top `* COMMENT meta`
  drawer (`CARD_ID`, `LANE`, `TODO_STATE`, `MODE`), a `#+title`, `* Context`,
  `* Scope and gate`, then top-level TODO task headings.
- Cards stay on their task and get to the point: only what bears on this
  task, bug or issue, plus a reminder or quick link for an essential rule
  when this task is likely to trip on it. No filler repeated across cards
  (lane, sequence, previous/next card, workflow, "the workflow checks
  pass"): the lane files and this guide already hold those.
- A card names the mode and UI screen it concerns (for example the `x d`
  directory picker, a source view, the tree) or says that it is global, and
  spells out its terms: "selection" names whose selection, "paced" names the
  frame-rate pacing. A reader arriving cold must know where to look.
- A card's `* Context` stands on its own: a reader understands the problem
  without opening another card. In plain prose, in this order: where (mode,
  screen or "global"), what happens today, why it matters (the user-visible
  or performance cost), the target behaviour, the existing pieces to reuse
  with a phrase on what each does, and the origin last. Explain internal
  names in words; link code with `file-rev:`. Never leave a placeholder or a
  bare "split from C<ID>" as the context, and never put this material in
  `* Scope and gate`.
- Keep everything for a task in its `index.org`: notes, results and evidence go
  under the task heading they belong to. Create a separate
  `notes/C<ID>/report--<slug>.org` only when the output would bury the card,
  such as a multi-section review or a measurement write-up. Disposable working
  notes may live in `notes/C<ID>/scratch.org`. They contain nothing useful to the
  user or future agents and are never required context; useful continuation
  context belongs in the card or report. No other Org files.
- Write cards and reports as a careful human would for another person continuing
  the work: useful context, tradeoffs, design decisions, desired and delivered
  outcomes, bugs found, open issues and practical notes. A benchmark run is
  validation, not a delivered outcome. Include measurements only when they
  explain meaningful performance behavior or affect a decision. Describe the
  state of the work and its reasoning; omit step-by-step process narratives,
  command histories, retries and agent activity. Put current state, delivered
  outcome and remaining blockers or decisions first. Use Org outlines, TODOs,
  tables and lists so a technical program manager can scan the important points
  without session context.
- Cards and reports must stand on committed Git content. Do not catalog
  disposable cache paths, logs, retained binaries or screenshots. Keep benchmark
  reproduction instructions only for useful comparisons, using committed
  revisions and scripts without requiring preexisting local artifacts. Record
  meaningful validation conclusions and limits rather than intermediate runs.
  Do not repeat trivial details already in Git, such as test-function inventories;
  describe meaningful coverage and unresolved risks instead.
- Create cards with `c new TITLE --origin ...`,
  or reserve IDs with `c allocate`. Never pick an ID by hand or reuse one.
- Change card state only with `c set`; `c set -h` lists its accepted states. Change
  a task or finding heading's state only with `c todo FILE ID STATE`. Both
  log who made the change. Never edit a TODO keyword by hand.
- State changes are logged by `c` in the heading's `:LOGBOOK:` drawer,
  with observed caller provenance. Org edits do not require Emacs. A note is optional: a terse one-liner only when the state
  alone does not say enough (a won't-fix reason, a blocker). No narrative and
  no restated commit message; details live in the commit.
- Remediation cards link to findings in the C1 report by Org ID. When a fix
  lands, move both the finding and the card's task heading to `DONE`.
- Quick queries: `c next`, `c <ID>`, `c route <ID>`, `c list`, `c check`.
  Run `c check` before committing card or lane files.
- The `c` tool is new. If it gets in the way (a wrong link form, a failing
  check, a missing command), fix it in `~/src/agentic-workflow`: change
  `bin/`, add a test under `tests/`, run
  `python3 -m unittest discover -s tests`, commit there, then
  `nix profile upgrade c`.

The `c todo` and `c stamp` commands for heading state and standard properties are in
`docs/context/cards.org`.

Agent reads use plain output implicitly; omit `--plain`. `c <ID>` returns a
bounded Org packet with task, scope, notes and one level of
linked context, without bookkeeping drawers or completed-task bodies. Cards with
fewer than 50 source lines show all content, including completed tasks, without
linked-context expansion. Batch with `c 1 2`; `--tokens` sets the estimated
cap per card (default 1500). `c peek id:org:...` follows an ID from cwd; relative file
links can use `--from FILE`. `c status` gives lane counts and five next
cards; `c next` groups cards by state. `c path` remains a plain path.

### 3. Commits and code checks

```sh
cargo fmt --check
cargo deny check advisories bans sources    # deny.toml; no build, so no lock
scripts/test-ledger                         # scripts/guarded-cargo test --workspace, skipped when this tree already passed
scripts/guarded-cargo clippy --workspace --all-targets -- -D warnings
```

The tracked `rust-toolchain.toml` pins Rust 1.100.0 with rustfmt and clippy, so plain
`cargo` and `scripts/guarded-cargo` select it in every worktree; set no
`RUSTUP_TOOLCHAIN` override. The Nix package reads the same file through rust-overlay, so it builds with
the same compiler; it is still not a performance arm.

`make test` runs these; `make build`, `make release` and `make deploy`
(`scripts/deploy.sh`: `nix profile upgrade --cores 6 --max-jobs 1 peregrine`
under the same build lock; it refuses unless the profile entry is this
repository's `ref=main`, so it deploys the committed `main`, not uncommitted
work; never run a bare `nix profile upgrade` for it) are the other targets.
The Nix package builds with crane: `peregrine-deps` compiles the third-party
crates and is reused until `Cargo.lock`, the toolchain or `RUSTFLAGS` change;
`peregrine-bin` compiles the binary from the Rust sources alone, with no commit
ID, and is reused until they change; the installed `peregrine` copies that
binary and adds the wrapper, README, shell files and build identity file, so a
commit that touches only those builds in seconds. `make deploy` keeps GC roots
on both compiled stages at `~/.cache/peregrine/deploy-deps` and `deploy-bin`.
The package `src` is an explicit file list in `flake.nix`; a new top-level
file or directory the build reads (an `include_str!` target, say) must be
added there.

For quick iteration, `make focused TEST=tui::tests::link_hits` builds and runs
the matching application unit tests. This target is an iteration aid. Select
commit coverage using the tiered check rule below; run the full workspace gate
on the rebased tip before ready.

Builds and memory: this host has limited RAM, and parallel builds have
crashed it through the OOM killer. The rule is host-wide, across every
checkout and worktree:

- Agent launchers already run under `choom -n 1000`, so every agent and
  everything it starts is killed first under memory pressure, not the
  user's tmux server or desktop. An agent does not raise its own OOM score.
- Run every cargo build, test, clippy or bench through
  `scripts/guarded-cargo`. It takes one host-wide build lock, so only one
  build runs at a time, and it runs cargo under `choom -n 1000` with a job cap
  and refuses to start when available memory is low. `cargo fmt` and
  `cargo deny` need no lock. `scripts/retain-bin.sh` already goes through it.
- Never run two heavy builds at once, even in separate worktrees; CPU pinning
  does not isolate memory. Parallel agents share the one lock and queue.
- Run other heavy processes (benchmarks, large `--print` runs, profilers)
  under `choom -n 1000` too. Keep build trees, retained binaries and bulk
  output under `~/.cache/peregrine/`, never in `/tmp` or the session scratch
  directory; scratch holds only small notes, fixtures and screenshots, and is
  cleaned up when the task ends.
- Stop a debugger, tmux session or background build you started once it has
  served its purpose.

- Checks are tiered (Tavis, 2026-10-24). Each commit passes `cargo fmt
  --check`, clippy and the tests that cover what it changes. The full
  workspace tests (`scripts/test-ledger`, which skips a tree with a recorded
  pass and reruns only the corpus tests after Org-only changes; `--force`
  bypasses) run once on the finished branch tip, after the final
  rebase, before it is reported ready or landed; a revision that already
  passed them is not rerun. Zero warnings throughout. Fix clippy findings;
  do not add `#[allow(...)]` without a comment saying why.
- One fix per commit. The message is plain, names the C ID, and has no
  co-author or attribution lines. Stage explicit paths only.
- The fix, its regression test, its doc updates, and its card and finding
  state changes land in the same commit.
- Edition 2024: chain conditions with `if let ... && let` instead of nesting
  `if let` blocks (clippy's `collapsible_if` asks for the chain).
- Imports (Tavis, 2026-11-19): name items from other modules and crates
  through `use` declarations at the top of the module, not inline paths such
  as `crate::glyph_width::visible_width(..)` in code; another crate's items are
  imported by that crate's name (`use pere_org::render::…`). A crate move may
  land first with root re-exports that keep old paths compiling, as a
  stepping stone; the move's card then replaces them with explicit imports
  and removes them. Existing inline paths are debt: fix them in code a change
  already touches.
- Widths: use `unicode-width`; guard `usize` subtraction for narrow terminals.
- Tests: assert on ANSI-stripped text, not escape codes; no leftover `eprintln!`.
- Tests live outside their module (Tavis, 2026-10-28): `foo.rs` declares
  `#[cfg(test)] mod tests;` and the tests go in `foo/tests.rs`, or
  `foo/tests/*.rs` when large. Never add an inline `mod tests { ... }`. A
  file loaded through `#[path]` names its tests with `#[path]` too.
  `scripts/loc_split.py` reports production versus test code over time, and
  `--audit` lists inline test code.

Checking interactive behaviour: unit tests do not cover `run_core`, so every UI-visible fix is
checked in a real terminal, by screen text and by an opened screenshot, at desktop and phone
width, on a private tmux server (`-L <socket>`), never the user's own. Exercise the features
around the change, not only the fixed case. Put logging stubs for `xdg-open` and `emacsclient`
first on `PATH` before clicking links. Kill the private server when done and SIGKILL any viewer
you started whose terminal is gone. Read `docs/context/ui-testing.org` before the first tmux
command: it holds the recipe, the `click`/`wait_for` helpers and the pitfalls. Keep scratch
files, screenshots included, under the session's scratch directory, not the repo.

### 4. Keeping docs current

Docs describe the current state. A change is not done until every doc it
affects is true.

Which doc owns what:

- `README.md` and `docs/guide/*.md`: user-facing documentation — `README.md`
  is the landing page (overview, quickstart, install, essential keys, doc map)
  and `docs/guide/*.md` (`navigation.md`, `cli.md`, `configuration.md`,
  `diagnostics.md`, `deploy.md`) hold the complete user-facing specification
  (keys, flags, environment variables, config files, faces, link forms,
  runtime tools). `*help*` (`src/tui/help.rs`) and `pere -h` are the
  authoritative generated references for complete keymaps and CLI flags; a new
  command gets a doc string in `Command::doc` and an area in `src/tui/help.rs`.
- `AGENTS.md` and `performance.org`: rules that apply to every task, and the
  routing tables. A paragraph belongs in one of them only if an agent working
  in an unrelated area would break it by not knowing it. Everything else is
  task-specific.
- `docs/context/<area>.org`: how an area works now, its module map entries,
  its implementation notes, figures and recorded debt. A change that moves a
  module, adds one, or changes an area's current behaviour or debt updates the
  area doc (and the routing tables if a new area appears). Put a new
  per-feature note in the area's doc, never in `AGENTS.md` or `performance.org`.
- `docs/window-and-position-plan-2026-09-28.org`, `docs/adr-0001-render-system.org`,
  `docs/architecture-review-2026-09-26.org`: design and plans. When work
  implements, changes, or abandons a design step, update its evidence and
  implementation links. Live work status and execution order stay in cards
  and `c`; do not maintain another task/status list in a design document.
  Record new user decisions under "User decisions", each with an anchor.
- Cards hold every planned feature, defect and investigation. Create a card
  with `c new` instead of keeping a separate feature list.
- `notes/C<ID>/`: card state and task results. Dated measurement or review
  logs are history: do not rewrite them; add a one-line "superseded by …" note
  when they go stale.

Docs check before each commit:

- Search the docs for every key, flag, command name, file, function or type
  the change renames, removes or adds, and fix every stale mention:
  `rg -n NAME README.md AGENTS.md docs notes performance.org`.
- If behaviour changed and no doc mentions it, add it where the list above
  says it belongs. Put complete user-facing details in the right
  `docs/guide/*.md` file (and update `README.md` if it changes the quickstart,
  essential keys, subcommands, or doc map); never append a sentence to an
  unrelated paragraph, and split a paragraph that grows past a screen at 100
  columns.
- If a doc contradicts itself or another doc, fix it now or record it on a
  card; never leave it unrecorded.
- When a task touches an area with no context doc, add the doc and its row to the
  routing tables of `AGENTS.md` and `performance.org` in the same commit.

### 5. Writing Org

Prose:

- Plain, full sentences, written for a reader arriving cold. Name things
  instead of using bare section numbers or placeholder letters.
- State the current behaviour, not the history of how it changed.
- No counts that go stale: line counts, test counts, module counts.
- Never use the words "honest", "honestly" or "honesty".
- Align Markdown and Org table columns.
- Never add `#+startup:` (such as `overview`) to a report or other notes
  file you write: the reader chooses how it opens.

Headlines and titles:

- Headlines are short noun phrases: a few words, no sentences, no filler.
- Do not repeat what the file or directory already says: no C IDs in
  headlines.
- A card's `#+title` is `C<ID> — Short title`; the ID goes there and only
  there.
- Every heading in `notes/` has `ID` and `ADDED` properties; stamp new
  headings with the command in `docs/context/cards.org`.

Links — link generously; a file, heading or spot named in prose should be a
link, not verbatim text. Use `file:` for targets at `notes/C<ID>/index.org`, `file-rev:` for other files,
and `id:` for content headings. Never link to metadata headings; the table of forms and the
SHA rules are in `docs/context/org-links.org`.

Diagrams and commands:

- Use a diagram when a structure, flow, dependency order or layout is easier
  to see than to read. Prefer a simple plain-text diagram in a
  `#+begin_example` block whenever it is enough. Use a `#+begin_src mermaid`
  block only for graphs too tangled to draw by hand.
- Put commands a reader will run in `#+begin_src sh` Babel blocks, with a
  comment per line when it is not obvious.
