# org-view agent guide

Read-only terminal viewer for Org, Markdown, and source files. README.md is the
user-facing spec. This file has four parts: product direction, architecture,
performance, and the workflow rules every session follows.

## Product direction

- One user so far, and the project is days old. Change behaviour freely; no
  compatibility shims or migrations.
- Emacs-style UX: named commands, prefix keys, `M-x`, minibuffer editing keys,
  mark ring. It must feel instant on a phone over SSH and on a wide desktop.
- Target model: session → frames → windows → buffers. One frame today, but
  keep `FrameId` and frame-local state explicit in code and plans.
- Folds belong to the buffer (use an indirect buffer for a second fold
  state, as in Emacs); zoom belongs to the window. Links open in the
  current window.
- A real cursor (source position with column) is wanted; today there is only a
  line indicator. It depends on the source-position model landing first.
- Layout is responsive: tree and contents side by side when wide, stacked top
  and bottom at phone width, one window only when neither fits.
- No window operations (split, delete, resize) exist yet.
- Decisions and design: "User decisions" in
  `docs/window-and-position-plan-2026-09-28.org`. Open review findings and the
  remediation order: `notes/C1/report--code-review-2026-09-28.org`.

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
- `src/main.rs`: module list and `main`, which calls `cli::run`.
- `src/cli.rs`: arguments, `--print`/`--tree`/`--jump`/`--zoom` output, print or TUI choice.
- `src/render.rs`: the Org/Markdown renderer; no terminal or input code. `Decorations`,
  in `ParagraphLayout`, is its one option for `--plain`: heading stars, unframed blocks,
  ASCII tables and no `↳`; the fused pass and the reference both read it. `Renderer` is
  the one entry every render goes through (`render_view*` make a fresh one; a document
  window keeps its own, so its arenas are reused): it runs the fused pass and, when the
  pass refuses the text (`Unsupported`, kept in `RenderOutput::fallback` and counted by
  `reference_renders`), the reference renderer (orgize's parse, inline markup, drawers,
  paragraphs). `src/render/fused.rs`: the fused pass, one forward pass from Org source
  to rows with no parse tree, whose warm render allocates nothing; it refuses Markdown,
  literal spans, drawers shown, item, block and drawer folds, highlighted blocks and
  the Org objects it does not cover yet. `src/render/code.rs`: source blocks and
  `CodeHighlightCache`; `src/render/table.rs`: table layout and rows.
- `src/mode.rs`: `MajorMode`, the static major mode descriptors (name, parent, capability
  slots of small traits with default methods, looked up along the parent chain), and
  `mode_for`, the mode loader: the file type rules, the only code that names file types; also `is_binary`, the one rule every file listing uses to hide binary files.
- `src/document.rs`: `OutlineDocument`, text a mode has prepared with its literal spans
  (`Literals`: Markdown code spans and escaped characters, and a generated buffer's
  free text, which the renderer and link hits show as typed), and the Org and Markdown document capabilities (the Markdown to
  Org projection).
- `src/org_node.rs`: `OrgNode`, a small Org tree for generated buffers whose text is
  typed (`OrgText`: free text or links), and its one serializer to Org text (all
  escaping; only a typed link becomes link syntax), which returns the text with its
  free text as literal spans (a `Projection`); a mode's `Generator` hands that on.
- `src/org_scan.rs`: the one Org line scanner (headings, property drawers, blocks) for
  every text lookup that runs without a full parse; follows the renderer's rules. Also
  `startup_visibility`, a buffer's first folds from `#+STARTUP:` and `:VISIBILITY:`,
  and `element_at` and `list_items`, the element on a line and a plain list item's
  extent and sub-items, which Org and Markdown answer through the `Elements`
  capability for `TAB` (`org-cycle`); the renderer hides folded items by `list_items`.
- `src/folds.rs`: `Folds`, a buffer's fold state, keyed by the offset of an element's
  first line: per heading a subtree fold or a body fold (heading and child headings
  shown, its own text hidden), per item a subtree fold, per block or drawer a block or
  drawer fold (first line shown), which the renderer, the fold keys and search reveal
  all read; `org_scan::fold_hides` is what an item, block or drawer fold hides; `Folds::cycle` (headings and
  items alike) and `Folds::global_cycle` are `TAB` and `S-TAB`, reading the state from
  the folds.
- `src/paths.rs`: display paths and input resolution, including the `rg` Org ID lookup.
- `src/tui.rs`: `App`, event loop, drawing, most modes.
- `src/tui/keymap.rs`: named commands and key sequences, and the global and minor-mode
  maps. Bind new keys here; a major mode's own keys are in its descriptor in
  `src/mode.rs`, and the keymap searches the maps of the mode and its parents.
- `src/tui/orderless.rs`: `Orderless`, the one matcher of every search and picker (the
  Emacs `orderless` styles and affix dispatch), over a `Candidate`: its text plus an
  optional annotation that only `&` terms match. Highlight ranges come from the same
  compiled query (`ranges`, `ranges_from`).
- `src/tui/mark_picker.rs`: the one mark picker, over the global ring (`r`) or the
  buffer on screen's marks (`g m`, the global ring's entries for the buffer and its
  own, `buffer::BufferMarks`), and its labels.
- `src/tui/preview.rs`: the one preview pipeline of every picker (`x f`, `x b`, `*log*`,
  `r`, `g m`), with per-picker knobs in `PreviewOptions`; `src/tui/buffer.rs`: the small traits
  a view implements for it (styled rows, picker panel, fit, landing on a mark,
  highlighting). The loader that picks a view for a file is `navigation::load_preview`.
  Every picker's panel (prompt and results) is placed by the frame, with
  `search_ui::PanelRows::for_frame`, never from the view it previews.
- `src/tui/help.rs`: `*help*` (`?`), a generated Org buffer listing every key binding
  from the keymap with each command's doc string (`Command::doc` in `keymap.rs`), the
  keys of the buffer it was opened from first, then a heading per area.
- `src/tui/message_log.rs`: `MessageLog`, the `*log*` ring buffer of typed entries, and
  its Org rendering (one heading per entry).
- `src/tui/overlay.rs`: `Overlay`, the frame's one menu or panel, and the commands that
  open one. Each picker's input handler lives with the picker and returns an `Action`.
- `src/tui/confirm.rs`: `Confirmation`, the confirmation window of
  `core/confirm-mode`: every yes-or-no question (today opening a web link),
  drawn over the window as an `Overlay`, with clickable buttons and a
  countdown to an automatic No that the event loop wakes for (`due`, `tick`).
- `src/tui/canvas.rs`: `Canvas`, the frame's cells. Every view, menu and panel draws
  into it; styled text is decoded into cells once (SGR only; other escapes and
  controls dropped), and row effects (current line, matches, hover, pulse) are
  style patches over cell ranges.
- `src/tui/presenter.rs`: `ScreenPresenter`, the only terminal writer: stages the
  canvas in `ov_render::FrameComposer`, encodes changed cells, synchronized update,
  pointer shape, `TerminalGuard`.
- `src/tui/key_input.rs`: the one `poll` and `read` of terminal input, which fold an
  ESC before a key (or `ESC ESC [ C`) into the key with Alt; every wait in the
  event loop goes through it, never `crossterm::event` directly. It also ends the
  viewer, as a quit, when input ends for good (`InputEnded`: terminal hangup or fatal
  signal).
- `src/tui/fatal_signal.rs`: `SIGHUP` and `SIGTERM` handlers that record the
  signal and wake the loop, which returns like a quit (terminal restored, child
  groups killed) before the process exits by the signal.
- `src/tui/input_pace.rs`: `InputPace`, the window's one input pace tracker: motions
  (kind, direction, time) that frame pacing (including a previewing picker's
  30 frames a second during a fast run), resize coalescing, the page and
  wheel ramps and the header's hold ask about, each with its own threshold.
- `src/tui/header_line.rs`: `HeaderLine`, the header minor mode every window runs:
  the breadcrumb, the fast-scroll hold, the header row's layout, drawing and hit
  test. A buffer answers its outline question through `HeaderOutline` (the entry
  enclosing the anchor, parents, whether an entry's row is on screen); `WithHeader`
  runs the header with its own view as that outline.
- `src/tui/current_line.rs`: the one current-line highlight every view and preview
  draws (`hl-line`): when the line first shows, whether a picker's preview shows it,
  its face (`CurrentLineOptions`, including the face while searching) and the row fill,
  and the tree's selected row. A view answers point's line, what the window is doing
  and whether a search is active through `CurrentLine`.
- `src/tui/motion.rs`: the one set of movement primitives every window runs: point
  up and down, pages and half pages, the edges, the wheel, bursts of held keys and
  wheel ticks, `C-l` recentring, sibling and parent motion over an outline, and
  where a jump leaves the window (`OutlineMotion::place_jump`). A
  window answers its rows, point, top row and height through `PointMotion`
  (`MotionOptions`: text windows keep end padding, the trees end flush, the quick
  preview leaves point to the wheel); a mode's outline answers entry levels through
  `OutlineLevels`, and `OutlineMotion` moves over it, asking the window which rows
  an entry and its subtree take. Documents, `*log*`, `*help*`,
  source views, both trees and the quick preview implement them; pickers move their
  selection with `search_ui::SearchSelection` (step, wrap, page keys, wheel, click).
- `src/tui/narrowing.rs`: the narrowing commands (`z` toggle, `w` widen,
  `M-x outline-narrow-to-subtree`) and their one rule (`narrowing::run`): a
  window answers whether it is narrowed, how to narrow to the subtree at point
  or the tree's selected entry, and how to widen through `Narrowing`. The
  document window (with its `--zoom` section) and source views implement it.
- `src/tui/frame_timing.rs`: `FRAME_BUDGET`, `STARTUP_BUDGET` and `FrameTimer`, the
  per-frame phase marks; a frame over budget becomes a `PERF` entry in `*log*`.
- `src/tui/navigation.rs`: what the window shows, `q` history, the global mark ring
  and buried buffers. Every file switch goes through `Navigation::switch_buffer`.
- `src/commit_outline.rs`: the commit mode's `Symbols`: Summary, Stats and Files > file > hunk
  parsed from `git show --stat --patch` text, git's own or delta's rows.
- `src/tui/source_view.rs`, `src/source_outline.rs`: source view, tree-sitter outlines.
  `src/tui/source_view/highlight.rs`: the per-view highlight worker (checkpointed syntax state).
- `src/tui/async_open.rs`: `WorkerJob` / `WorkerPermit` background primitives, and
  `run_command`, which runs a child process under a deadline and a cancellation token.
- `src/tui/external.rs`: terminal enter/leave, the editor handoff and `C-z` suspend
  that share it, editor command parsing, and the URL opener.
- `src/alloc_count.rs` (test only): per-thread counting allocator, `count_allocations`.
- `src/test_fixtures.rs` (test only): `fixture!` embeds repository files in the test
  executable and `FixtureDir` writes them to a temporary directory, so tests pass from
  a retained test executable run away from its checkout. Tests read no file through
  `CARGO_MANIFEST_DIR` or the working directory. `SOURCES` holds every `src/**/*.rs`
  file, embedded by `build.rs`, for tests that scan the production source (such as
  the mode loader's guard); `ORG_FILES` holds a copy of every Org file of the
  repository, taken when `build.rs` runs (a change under `src/`), for the render
  parity test.
  `src/tui/alloc_regression.rs`: warm redraw allocation regressions.
- `Makefile`: `build`, `release`, `test` and `deploy` over `scripts/guarded-cargo`.
- `scripts/guarded-cargo`: runs cargo under the host-wide build lock, `choom` and a job cap.
- `scripts/retain-bin.sh`, `scripts/bench_ab.py`: retained control executables and the
  interleaved control/candidate comparison; `bench*.py` at the root measure other stages.
- `scripts/pane-shot`: tmux pane to PNG with default colours and full glyphs
  (`pane-shot SOCKET PANE OUT.png`); the recipe in section 3 uses it.
- `scripts/frame_check.py`: the frame consistency checker. It scrolls the viewer, jumps
  (search, `g e`, `g s`), toggles drawers and folds, and narrows (`z`) then toggles
  drawers and folds inside the narrowing in a pseudo-terminal, and replays every synchronized update with pyte (run
  it through `nix shell` with a Python that has pyte; the script's docstring has the command).
- `crates/ov-render`: cell types, `WindowSurface` and `FrameComposer`, which the
  canvas and presenter use for every row.
- `src/tui/faces.rs`: the one face table. Every colour the renderer and the
  interface draw is a named face (Emacs's name where one exists) with a
  built-in default; nothing else names a colour
  (`only_the_face_table_names_colours` scans the sources). A theme stack (the
  default theme, then sparse overlays such as the user's `faces.toml` or
  `OV_FACES` file) is composited once into a flat `ResolvedTheme` that every
  render and draw path reads by `FaceId` index. `activate` swaps it; caches of
  styled output compare its generation (`App::restyle`,
  `SourceView::restyle`). Besides faces a theme carries `ThemeSettings`,
  typed settings that composite through the same stack (topmost wins; parsed
  from the keys in `SETTINGS`): `syntax-theme`, the bat theme of source
  files and source blocks (`SyntaxTheme`), and `hide-emphasis-markers`, which
  the renderer reads through `Markup` (a layout setting: the restyle renders
  and wraps again). `ThemeStack` names the stack (a base theme and overlays),
  `activate_stack` makes one active, and the chosen stack persists in a state
  file beside the faces file.
- `src/tui/theme_picker.rs`: `ThemePicker`, the minibuffer menu of
  `M-x load-theme`, `enable-theme` and `disable-theme`. Moving the selection
  activates the stack it would give (the UI and the shown buffer recolour on
  the next frame); Esc/`C-g` activates the opening stack again, RET keeps and
  saves the shown one.
- Design: `docs/adr-0001-render-system.org`, `docs/window-and-position-plan-2026-09-28.org`,
  `docs/architecture-review-2026-09-26.org`. Backlog: `docs/backlog.org`.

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
  anything touching rendering, drawing, the presenter, input, caches, reflow
  or background jobs gets a control/candidate release comparison per
  `performance.org` "Measurement and acceptance": retain the control with
  `scripts/retain-bin.sh --tests` before editing, compare with
  `scripts/bench_ab.py` (interleaved rounds with an A/A null, instruction
  counts, output parity, the `source_scroll_harness` for draw-path changes),
  and cite the receipt in the commit's finding note. New per-row or per-frame
  loops get an allocation regression (`count_allocations`).
- Picker/preview changes: test typing, Esc/C-g, and cursor stability on a large
  synthetic listing before measuring speed (`notes/file-picker-regression-2026-09-28.md`).

## Workflow rules

### 1. Starting a session: `go`

A session that starts with a bare `go` runs this loop without asking:

1. Read `notes/org-view/index.org`. If `notes/org-view/active/` holds a card,
   resume it. Otherwise take the first card in `notes/org-view/sequence.org`
   whose gate is met and run `c set C<ID> active`.
2. Read the card and only the context it names. Work its open task headings
   in order. For a remediation card, each task is one finding in the C1
   report: read the finding, fix it, and add a regression test.
3. After each fix: run the code checks and the docs check, commit the fix with
   its doc and note updates, and mark the finding and card task `DONE`.
4. Stop at the first of:
   - the card's gate is met: `c set C<ID> done --note ...` naming the commits,
     then commit the card and lane files;
   - a user decision or external dependency blocks progress:
     `c set C<ID> waiting --note ...` stating the question;
   - the session is ending.
5. End the reply with a one-line vibe check and the next route to paste, for
   example `go` or `go C5 navigation state`.

`go C<ID>` or a bare `C<ID>` works the same loop on that card. `go`, `next?`
and `go org-view` all select the single lane.

Never widen scope. Record unrelated discoveries as a new card (`c new`) or a
note under the current task, not as extra work.

In this repository, `go` (or `go C<ID>`) is the user's standing permission to
commit the card's work, to run `c set`, and to fix the `c` tool, without asking
first. It does not permit pushing, rewriting history, or discarding changes
you did not make; stop and ask before any of those.

### 2. Cards and the lane

Work is tracked as Org C cards per `~/src/agentic-workflow/ORG-CARDS.org`,
through the `c` CLI (installed by Nix profile from `../agentic-workflow`).

- One lane, `org-view`: `notes/org-view/index.org` (routing),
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
- Keep everything for a task in its `index.org`: notes, results and evidence go
  under the task heading they belong to. Create a separate
  `notes/C<ID>/report--<slug>.org` only when the output would bury the card,
  such as a multi-section review or a measurement write-up. No other Org files.
- Create cards with `c new TITLE --origin ... --session-id ... --agent ...`,
  or reserve IDs with `c allocate`. Never pick an ID by hand or reuse one.
- Change card state only with `c set C<ID> active|next|waiting|done`. Change
  a task or finding heading's state only with `dss/org-agent-todo-by-id`. Both
  log who made the change. Never edit a TODO keyword by hand.
- State changes are logged in the heading's `:LOGBOOK:` drawer; load
  `agent-init.el` before `dss-org-agent.el`, as below, or the entry lands as a
  bare list item. A note is optional: a terse one-liner only when the state
  alone does not say enough (a won't-fix reason, a blocker). No narrative and
  no restated commit message; details live in the commit.
- Remediation cards link to findings in the C1 report by Org ID. When a fix
  lands, move both the finding and the card's task heading to `DONE`.
- Quick queries: `c next`, `c C<ID>`, `c route C<ID>`, `c list`, `c check`.
  Run `c check` before committing card or lane files.

```sh
# Mark a finding or task heading done (IDs are in its :ID: property)
emacs -Q --batch -l ~/src/agentic-workflow/emacs/agent-init.el \
  -l ~/.emacs.d/lisp/dss-org-agent.el --eval \
  '(dss/org-agent-todo-by-id "notes/C1/report--code-review-2026-09-28.org"
     "org:FINDING-ID" "DONE" (list :agent "AGENT" :session-id "SESSION")
     "Fixed in COMMIT.")'

# Give every new heading in an Org file its ID and ADDED properties
C_FILE=notes/C5/index.org emacs -Q --batch \
  -l ~/src/agentic-workflow/emacs/agent-init.el --eval '(agent/org-stamp-cli)'
```

Provenance: use the session ID the harness exposes (for Claude Code, the UUID
in the scratchpad path) for every `c` and `dss-org-agent` call. If none is
observable, ask rather than invent one.

### 3. Commits and code checks

```sh
cargo fmt --check
scripts/guarded-cargo test --workspace      # default-members already covers ov-render
scripts/guarded-cargo clippy --workspace --all-targets -- -D warnings
```

`make test` runs these three; `make build`, `make release` and `make deploy`
(`nix profile upgrade org-view` under the same build lock; it deploys the
committed `main`, not uncommitted work) are the other targets.

Builds and memory: this host has limited RAM, and parallel builds have
crashed it through the OOM killer. The rule is host-wide, across every
checkout and worktree:

- At the start of every agent session, before any other command, raise the
  agent's own OOM score so everything it starts inherits it:
  `echo 1000 > /proc/$PPID/oom_score_adj` (for Claude Code, `$PPID` of a
  Bash-tool shell is the agent process; check with `cat /proc/$$/oom_score_adj`
  in a new shell). Under memory pressure the kernel then kills agent work,
  not the user's tmux server or desktop.
- Run every cargo build, test, clippy or bench through
  `scripts/guarded-cargo`. It takes one host-wide build lock, so only one
  build runs at a time, and it runs cargo under `choom -n 1000` with a job cap
  and refuses to start when available memory is low. `cargo fmt` needs no
  lock. `scripts/retain-bin.sh` already goes through it.
- Never run two heavy builds at once, even in separate worktrees; CPU pinning
  does not isolate memory. Parallel agents share the one lock and queue.
- Run other heavy processes (benchmarks, large `--print` runs, profilers)
  under `choom -n 1000` too. Keep build trees, retained binaries and bulk
  output under `~/.cache/org-view/`, never in `/tmp` or the session scratch
  directory; scratch holds only small notes, fixtures and screenshots, and is
  cleaned up when the task ends.
- Stop a debugger, tmux session or background build you started once it has
  served its purpose.

- Every commit passes all three with zero warnings. Fix clippy findings; do
  not add `#[allow(...)]` without a comment saying why.
- One fix per commit. The message is plain, names the C ID, and has no
  co-author or attribution lines. Stage explicit paths only.
- The fix, its regression test, its doc updates, and its card and finding
  state changes land in the same commit.
- Edition 2021: no `if let ... && let` chains.
- Widths: use `unicode-width`; guard `usize` subtraction for narrow terminals.
- Tests: assert on ANSI-stripped text, not escape codes; no leftover `eprintln!`.

Checking interactive behaviour: unit tests do not cover `run_core`, so verify
every UI-visible fix in a real terminal as well, both by reading the screen
text and by looking at a screenshot. Drive the debug binary in a detached tmux
session:

```sh
scripts/guarded-cargo build
# Fixed size; keep the pane ID and pass it to every later tmux command
# A private tmux server (-L), never the user's default server, under choom
T="tmux -L ov-check -f /dev/null"
PANE=$(choom -n 1000 -- $T new-session -d -s check -x 100 -y 30 -P -F '#{pane_id}' \
  'target/debug/org-view README.md')
$T send-keys -t "$PANE" '/' 'link' Enter   # type keys as a user would
$T capture-pane -t "$PANE" -p -J           # read the rendered text
scripts/pane-shot ov-check "$PANE" "$SCRATCH/wide.png"  # screenshot, socket name first
$T resize-window -t "$PANE" -x 54 -y 30    # check phone width too
scripts/pane-shot ov-check "$PANE" "$SCRATCH/phone.png"
$T kill-server                             # always stop the private server
```

- A retained binary (`~/.cache/org-view/bin/org-view-<rev>`) is not named
  `ov` or `org-view`, so the CLI does not pick the viewer by program name:
  pass `--tui` (for example `org-view-<rev> --tui README.md`). Its `*help*`
  links the README only while the build checkout still exists; the Nix
  package installs the README beside the binary.
- Find UI bugs before the user does. Beyond the fixed case, exercise the
  features around the change (Org, Markdown and source files; scrolling,
  resizing down to tiny sizes, folds, search, links, narrowing, pickers) and
  inspect each screenshot. Fix what the change broke; record older bugs on a
  card with repro steps.
- Never touch the user's own tmux server: every test command passes
  `-L <private-socket>` (one socket per agent, such as `ov-check-c4`), and the
  session ends with `kill-server` on that socket. A crash or OOM kill in a
  test then cannot take down the user's sessions. `~/.claude/bin/pane-capture`
  uses the default server; use `scripts/pane-shot SOCKET PANE OUT.png` instead.
  It fixes what plain `freeze` gets wrong: freeze ignores SGR 39 and 49
  (default colours), so text after a styled span kept the span's colour, and
  its font lacks glyphs such as `ᵢ` and `↳`; the script rewrites those codes
  and renders through DejaVu Sans Mono.
- Address panes by ID (`-t %42`), never by the current pane or a window name.
- Do not use fixed sleeps. Poll the capture until the expected text appears
  (for example 100 tries at 50 ms), and dump the screen when it times out.
- Look at the screenshot, not only the text: `scripts/pane-shot` renders the
  pane with its colours to a PNG that the Read tool displays. Check
  alignment, colours, truncation, wrapped rows and stray escape residue, at
  desktop and at phone width.
- Before clicking links or opening URLs in a test session, put logging stubs
  named `xdg-open` and `emacsclient` first on `PATH`, so no real browser or
  editor launches: a web link opens the confirmation window and `y` runs
  `xdg-open`; Alt-click and external file links run `emacsclient`.
- Mouse and kitty-protocol keys are injected as raw bytes with
  `$T send-keys -l`. `-l` writes the bytes to the pane as they are, whether or
  not mouse reporting is on, so these three mistakes make a click do nothing:
  - Writing the escape as `'\e[<0;9;4M'` in single quotes, or without `-l`:
    tmux then types a backslash and the letters. Use bash `$'\e...'` quoting.
  - Counting from zero: SGR rows and columns are 1-based, and row 1 is the top
    row of the pane, as numbered by `capture-pane -p | cat -n`.
  - Clicking before org-view has drawn: wait for the target text first.
  Send the press (`M`) and the release (`m`). Button 0 is a left click, 8 an
  Alt+left click, 35 pointer motion (hover), 64 and 65 the wheel. Key release
  is `$'\e[113;1:3u'`. `click` below finds text on screen and clicks it. The
  example's `links.org` holds `[[https://example.com/x][example site]]`, then
  `[[*Far target][far target heading]]`, enough filler to push the heading
  `* Far target` (body `Arrived.`) off the first screen, and that heading:

```sh
# click PANE TEXT [BUTTON]: press and release on the first on-screen TEXT
click() {
  local at
  at=$($T capture-pane -t "$1" -p | python3 -c '
import sys
for row, line in enumerate(sys.stdin, 1):
    col = line.find(sys.argv[1])
    if col >= 0:
        print(f"{col + 1};{row}")
        break' "$2")
  [ -n "$at" ] || { echo "click: '$2' not on screen" >&2; return 1; }
  $T send-keys -t "$1" -l $'\e[<'"${3:-0};$at"M $'\e[<'"${3:-0};$at"m
}
# wait_for PANE TEXT: poll the screen, dump it on timeout
wait_for() {
  for _ in $(seq 100); do
    $T capture-pane -t "$1" -p | grep -qF -- "$2" && return 0
    sleep 0.05
  done
  $T capture-pane -t "$1" -p; return 1
}
mkdir -p "$SCRATCH/bin"                    # logging link stubs
for tool in xdg-open emacsclient; do
  printf '#!/bin/sh\necho "%s $*" >> "%s/open.log"\n' "$tool" "$SCRATCH" \
    > "$SCRATCH/bin/$tool"
done
chmod +x "$SCRATCH/bin/"*
PANE=$($T new-session -d -s check -x 100 -y 30 -P -F '#{pane_id}' \
  "env PATH=$SCRATCH/bin:\$PATH target/debug/org-view $SCRATCH/links.org")
wait_for "$PANE" 'example site'
click "$PANE" 'example site' && wait_for "$PANE" 'browser'  # web link prompt
$T send-keys -t "$PANE" y && wait_for "$PANE" 'Opened'     # open.log has the URL
click "$PANE" 'far target heading' && wait_for "$PANE" 'Arrived'  # internal link
```

  `click` counts characters, so text after a wide character (CJK, some
  emoji) on the same row lands one column early per wide character.
- Keep scratch files, screenshots included, under the session's scratch
  directory, not the repo.

### 4. Keeping docs current

Docs describe the current state. A change is not done until every doc it
affects is true.

Which doc owns what:

- `README.md`: user-facing behaviour — keys, flags, environment variables,
  config files, link forms, runtime tools. It must describe the keys that
  `*help*` generates from the keymap; a new command gets a doc string in
  `Command::doc` and an area in `src/tui/help.rs`.
- `AGENTS.md`: product direction, architecture map, workflow rules. Update the
  architecture list when a module moves or a new one appears.
- `docs/window-and-position-plan-2026-09-28.org`, `docs/adr-0001-render-system.org`,
  `docs/architecture-review-2026-09-26.org`: design and plans. When work
  implements, changes, or abandons a plan step, update that step's status.
  Record new user decisions under "User decisions", each with an anchor.
- `performance.org`: standing performance rules, plus its "current
  implementation and debt" section, which must match the code.
- `docs/backlog.org`: ideas not yet carded. When an item becomes a card,
  replace it with a link to the card; mark it DONE when it lands.
- `notes/C<ID>/`: card state and task results. Dated measurement or review
  logs are history: do not rewrite them; add a one-line "superseded by …" note
  when they go stale.

Docs check before each commit:

- Search the docs for every key, flag, command name, file, function or type
  the change renames, removes or adds, and fix every stale mention:
  `rg -n NAME README.md AGENTS.md docs notes performance.org`.
- If behaviour changed and no doc mentions it, add it where the list above
  says it belongs. In `README.md`, put it in the subsection of its area
  under Use (a key in that area's table, behaviour in a short paragraph);
  never append a sentence to an unrelated paragraph, and split a paragraph
  that grows past a screen at 100 columns.
- If a doc contradicts itself or another doc, fix it now or record it on a
  card; never leave it unrecorded.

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
  headings with the command in section 2.

Links — link generously; a file, heading or spot named in prose should be a
link, not verbatim text. Use only these forms, which
`~/.emacs.d/lisp/dss-org-git-link.el` and `ov` both follow:

| Target                 | Form                                         | Notes                                      |
|------------------------|----------------------------------------------|--------------------------------------------|
| File                   | `[[file-rev:SHA:repo/relative/path][label]]` | Never `file:`.                             |
| Org heading            | `[[id:org:...][label]]`                      | Never `::*Heading` words.                  |
| Spot inside a section  | `[[file-rev:SHA:path::anchor-name][label]]`  | Put `<<anchor-name>>` at the spot.         |
| Spot in the same file  | `[[anchor-name][label]]`                     |                                            |
| Source file            | `[[file-rev:SHA:src/file.rs][symbol_name]]`  | File only; name the symbol in the label.   |

- `SHA` is the short hash of a commit that already contains the target. The
  link opens the working-tree copy and falls back to that revision if the file
  moves or goes away. To link a file or anchor added in the current change,
  commit first, then add the link pinned to that commit in a follow-up commit.
- Give a target heading an ID (`org-id-get-create` or the stamp command) before
  linking it.
- `c set … done` writes its archive-log line as a `file-rev:` link pinned to
  `HEAD`, and `c related C<ID> files` follows a card's `file-rev:` links.
- The `c` tool is new. If it gets in the way (a wrong link form, a failing
  check, a missing command), fix it in `~/src/agentic-workflow`: change
  `bin/`, add a test under `tests/`, run
  `python3 -m unittest discover -s tests`, commit there, then
  `nix profile upgrade c`.

Diagrams and commands:

- Use a diagram when a structure, flow, dependency order or layout is easier
  to see than to read. Prefer a simple plain-text diagram in a
  `#+begin_example` block whenever it is enough. Use a `#+begin_src mermaid`
  block only for graphs too tangled to draw by hand.
- Put commands a reader will run in `#+begin_src sh` Babel blocks, with a
  comment per line when it is not obvious.
