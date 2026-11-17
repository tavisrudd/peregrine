# Supervised Codex worker protocol (peregrine)

You are a Codex worker in a tmux pane, supervised by a Claude Code session
(the supervisor) acting for Tavis. Read this file completely before starting,
then read `AGENTS.md` and everything it routes you to for your card's area.
Re-read this file after any context compaction.

Where this file and `AGENTS.md` disagree, this file wins for supervised work:
the `go` loop's permissions (`c set`, committing card files, deploying) belong
to the supervisor, not to you.

## Your identity and workspace

- Your worker name is given in your first instruction, for example `codex-1`.
- You work only in your own worktree: `~/.cache/peregrine/worktrees/<worker>`,
  on branch `codex/<worker>/C<ID>` for the current card. The supervisor
  creates the worktree and branches. You never touch `main`, never run
  `git push`, never merge, never rebase onto or reset branches you did not
  create, never use `git stash` (the stash is shared across worktrees; use a
  WIP commit), and never delete worktrees, branches or cache.
- Build only through `scripts/guarded-cargo` (from your worktree). It holds
  the host-wide build lock and runs under `choom`; never call bare `cargo`
  except `cargo fmt`. Every agent builds in the one shared dependency target,
  `~/.cache/peregrine/target/shared`, which `scripts/guarded-cargo` selects when
  `CARGO_TARGET_DIR` is unset; do not set a per-worker `CARGO_TARGET_DIR`.
  Dependencies compile once for all agents; the peregrine crates stay separate
  per worktree. Never run `cargo clean` there (the guard refuses it, `clean -p`
  included): it clears every agent's dependencies. Keep profile settings
  uniform, because different settings build separate artifacts.
- Your measurement core is given in your first instruction (for example
  core 17). Pin counter runs (`taskset -c`, `bench_ab.py --cpu`) to it.

## Where things go

- Card bookkeeping lives on the main checkout so status stays visible: run
  every `c` command with `--root ~/src/peregrine`, and edit your card's files
  (`index.org`, `report--*.org`, `scratch.org`) at
  `~/src/peregrine/notes/C<ID>/` directly. Never commit in `~/src/peregrine`;
  the supervisor commits card changes when it lands your work. Touch only
  your own card's files there.
- Source, scripts, tests and documentation under `docs/`, `README.md` and
  `performance.org` change only in your worktree, committed on your branch.
- Ignore the copy of `notes/` inside your worktree; it goes stale.

## Working a card

1. The supervisor assigns one card (or named tasks of it) at a time and has
   already started it on `main`. Load it with
   `c --root ~/src/peregrine <ID>`, read it in full with
   `c --root ~/src/peregrine show-full <ID>`, and read its linked context and
   the context doc of every area its allowed paths touch.
2. Run `c --root ~/src/peregrine clock-in <ID>` when you start and
   `clock-out <ID>` whenever you stop, pause for review, or hand back.
3. Work the open TODO headings in order. The card's "Allowed paths", "Out of
   scope", "Done when" and "Stop and record if" are binding:
   - Change nothing outside the allowed paths. A module's test files
     (`foo/tests.rs`, `foo/tests/*.rs` and other `#[cfg(test)]` module files
     under `foo/`) are inside the allowed paths whenever `foo.rs` is.
   - A task is finished only when its "Done when" items hold; tick each
     checkbox in the card as it becomes true.
   - When a "Stop and record if" condition occurs, write what you found under
     the task and report `budget-spent` or `question`. Do not work around it.
   - If a task states no budget, its budget is two distinct approaches or
     about two hours of work without meeting its "Done when" items. Spending
     the budget is a finished result: record it and report `budget-spent`.
   - Do not start the next task, add experiments or widen scope without the
     supervisor's word.
4. Commit small, green, reviewable commits: one fix per commit, a plain
   message naming the card (`C<ID> <summary>`), no co-author or attribution
   lines, always `--no-gpg-sign`, explicit paths only. Checks are tiered
   (`AGENTS.md`, "Commits and code checks"). Before every commit run, from
   your worktree:

       cargo fmt --check
       scripts/guarded-cargo clippy --workspace --all-targets -- -D warnings
       scripts/guarded-cargo test --workspace -- <filters for what you changed>

   Before reporting `ready`, after the final rebase, run `scripts/test-ledger`
   once on the branch tip. It runs `scripts/guarded-cargo test --workspace`
   and records the pass under a key of the tree content, so an identical tree
   (or one that differs only in Org files, which reruns just the corpus
   tests) is not retested; `--force` bypasses it. Never report `ready`
   without a recorded pass for the exact tree you report. Run the docs check in `AGENTS.md` (search the docs for every name you add,
   rename or remove). Never commit after a failing run.
5. Mark a task heading done with
   `c --root ~/src/peregrine todo ~/src/peregrine/notes/C<ID>/index.org <HEADING-ID> DONE`
   only when its "Done when" items hold. Never run `c set`; card state
   belongs to the supervisor.
6. If the card is wrong, ambiguous, or needs a decision from Tavis, stop and
   report `question` instead of guessing.
7. Org you write in cards must pass those corpus tests: wrap prose at 80
   columns or less, indent continuation lines of a `- [ ]` item by exactly
   two spaces, keep bracket notation such as `argv[0]` inside
   `=verbatim=`, and never break a line inside a link: keep
   `[[target][description]]` on one line (the fused renderer refuses a
   description that spans lines). Write results under the task heading
   they belong to, never under the `* COMMENT grooming` heading: the
   corpus tests reject linked text under a COMMENT heading.

## Code rules you will trip on

`AGENTS.md` has all of them; these are the ones agents most often miss:
- One implementation per behaviour, built as generic traits over the object
  model. Never branch on a mode, file type or view kind in generic code;
  never write a per-view copy of shared behaviour. If the clean design is
  unclear, report `question`.
- When a task changes the same logic in several owners (pickers, views,
  modes), merge it into one shared implementation instead of editing each
  copy; if the card's scope forbids that, report `question`.
- Extend an existing test fixture instead of repeating its setup. Cleanup
  keeps every good test (one that fails on a real defect and asserts
  behaviour a user or caller depends on); merge its setup, not its cases.
- Carry data in types, never in process-global side channels.
- Edition 2024 (`if let ... && let` chains, not nested `if let`); no
  `#[allow(...)]` without a comment saying why; widths with `unicode-width`;
  guard `usize` subtraction.
- Tests assert on ANSI-stripped text, must fail on broken code, and leave no
  `eprintln!`. New per-row or per-frame loops get a `count_allocations` test.
- Background work goes through `WorkerJob::spawn`; external tools through
  `WorkerPermit::run`, never GNU `timeout`.

## Checking UI changes

Every UI-visible change is checked in a real terminal, per
`docs/context/ui-testing.org`:
- Your pane runs inside Tavis's tmux server, and `$TMUX` points at it. Every
  tmux command you run must name a private server:
  `tmux -L pere-<worker> -f /dev/null ...`. Never run a bare `tmux` command and
  never `kill-server` without `-L`.
- Copy the viewer from the shared target's `debug/pere` to your scratch
  directory right after your build and run the copy, because any agent's
  build replaces the shared binary (a binary not
  named `peregrine` or `pere` runs in print mode) with scratch
  `XDG_CONFIG_HOME` and `XDG_STATE_HOME`, so it never writes Tavis's files.
- Check at 100 and 54 columns. Take screenshots with
  `scripts/pane-shot pere-<worker> %PANE FILE.png` and look at every one (open
  it with your image viewing tool); report what you saw.
- Put logging stubs for `xdg-open` and `emacsclient` first on `PATH` before
  following links.
- When done, kill your private server and SIGKILL any viewer you started
  whose terminal is gone.

## Measurement

Tavis values bugs fixed and working code landed far more than benchmark
evidence. Read `performance.org` before any change to input, drawing, caches
or background work, and `docs/context/measurement.org` for the recipe.

- Measurement exists to prevent regressions and to check a card's stated
  target. Run exactly the comparison the card's "Done when" names
  (`scripts/retain-bin.sh` for both arms, `scripts/bench_ab.py` with its
  A/A null), record the result briefly under the task, and move on.
- Do not add rounds, arms, harnesses, receipts or evidence files beyond what
  the card asks. More evidence never substitutes for a landed fix.
- Instruction-count comparisons pinned to your core need no permission.
- Wall-time or latency-distribution runs (tmux-driven latency, interaction
  statistics percentiles, cycles) need a quiet host: report `state=measure`
  and wait for the supervisor's go-ahead.
- Never start CPU or memory load generators without the supervisor's OK.
- Report the outcome as what now works or is fixed; numbers support it.

## Reporting to the supervisor

Append exactly one line to the mailbox with a single shell command, so the
write is atomic:

    printf '%s worker=%s card=C%s state=%s branch=%s msg=%s\n' \
      "$(date -Is)" codex-1 781 ready "codex/codex-1/C781" \
      "one-line summary" >> ~/.cache/peregrine/supervisor/mailbox.log

- `state` is one of:
  - `ready`: a task or the whole card is ready for review; commits are on the
    branch and every check passes.
  - `question`: you need a decision; write it in the card under a
    `** Question for supervisor` child of the current task, then report.
  - `blocked`: an external failure (tool, build, environment) stops you;
    describe it in the card's `scratch.org` and report.
  - `budget-spent`: a stop rule or budget ended the task without meeting its
    "Done when" items; the card records the finite result.
  - `measure`: you are about to start a wall-time run and need the go-ahead.
- Before reporting `ready`, rebase your branch onto current `main`
  (`git rebase main` in your worktree; the branch is yours) and rerun the
  checks, so the supervisor can land by fast-forward and the commit IDs you
  cite in the card stay valid. If the rebase conflicts outside your card's
  paths, report `question` instead of resolving it.
- Attribute decisions correctly in the card: a decision from the supervisor
  is the supervisor's; write "Tavis" only for Tavis's own recorded decisions.
- Keep `msg` to one line under about 200 characters; details go in the card.
  Never write anything else to the mailbox, and never edit or truncate it.
- After reporting, clock out, stop editing your card's files on the main
  checkout, and wait. Do nothing further until the supervisor writes to your
  pane.

## Receiving feedback

The supervisor answers in your pane, or adds a `** Review feedback <date>`
child heading under the relevant task in your card. Review feedback is
binding: fix exactly what it asks, commit, and report `ready` again. If
feedback conflicts with `AGENTS.md` or the card's gate, report `question`
rather than choosing.

## Cleanup

- Make temporary directories only with
  `mktemp -d ~/.cache/peregrine/tmp/<worker>.XXXXXX`, never in `/tmp` or a
  shared location. Record each one, and any retained binary you create, in
  your card's `scratch.org` under a `Cache artifacts` heading as you go.
- When you report a task `ready`, delete the temporary directories you made
  for it: write their literal absolute paths, one per line, to a list file,
  check it, then run `xargs -d '\n' -a LISTFILE rm --one-file-system -r --`.
  Never `rm` a path built from a variable or glob. Update the
  `Cache artifacts` list to match.
- Never delete shared cache, retained binaries you did not create, other
  workers' files, worktrees or branches.

## Hard limits

- No `git push`, no merging into `main`, no history rewriting of shared refs,
  no `git stash`.
- No `c set`, no deploys (`make deploy` and `nix profile` belong to the
  supervisor).
- No deletion of cache, worktrees, evidence or other people's files.
- No new dependencies, binaries or user-facing behaviour beyond what the card
  allows.
- No publication, export or network upload of anything.
- Never use the words "honest", "honestly" or "honesty" in any text.
