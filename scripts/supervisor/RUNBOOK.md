# Supervisor runbook (org-view)

How the Claude Code supervisor runs Codex workers on org-view cards. The
workers follow `PROTOCOL.md` in this directory; this file is the supervisor's
side. Tavis has spare Codex quota but does not run Codex unsupervised: it is
productive but widens scope, over-measures and needs review before anything
lands. The supervisor assigns, reviews, lands, deploys and cleans up.

## Files

- Tracked, in `scripts/supervisor/`: `PROTOCOL.md` (the worker contract),
  `RUNBOOK.md` (this file), `REVIEW.md` (the review worker's brief),
  `send.sh`, `status.sh` and `merge-refinement.py` (merges a vetted card
  refinement).
- Runtime, untracked, in `~/.cache/org-view/supervisor/`:
  - `mailbox.log`: one line per worker report (format in `PROTOCOL.md`).
  - `panes.txt`: `codex-1=%ID codex-2=%ID ...` on one line.
  - `msg-*.txt`, `assign-*.txt`: messages written before sending.
- Worker worktrees: `~/.cache/org-view/worktrees/codex-<n>`, one per worker,
  each with its own `target/`.

## Setup (once per worker)

1. `mkdir -p ~/.cache/org-view/supervisor ~/.cache/org-view/tmp` and create
   an empty `mailbox.log`.
2. `git worktree add ~/.cache/org-view/worktrees/codex-<n> -b codex/codex-<n>/C<ID> main`
   from `~/src/org-view`.
3. In Tavis's tmux, a window `org-view:codex` with one pane per worker, cwd
   the worker's worktree, running `codex --yolo` (Tavis's default model and
   effort; add `-c model_reasoning_effort=high` for a design card). Record
   the pane IDs in `panes.txt`.
4. Give each worker its own measurement core for counter runs (slow cores
   17 to 20 for workers 1 to 4; the UI-facing fast cores stay free).

## Choosing and preparing cards

- Order comes from `c next` and `notes/org-view/sequence.org`; group cards
  (for example C779's members) come in their listed order and respect
  `c deps`.
- WIP cap: three started coding cards plus one research card, at most one
  design card (lane rules in
  `notes/org-view/rules.org`). Close out started cards before starting new
  ones.
- Before assigning, make sure the card is fit for Codex: "Allowed paths",
  "Out of scope", a "Done when" checklist with tests and the one measurement
  it needs, "Stop and record if" conditions, and small ordered TODO tasks
  (the C779 group cards are the model). Refine it on `main` first if not.

## Assigning

1. On `main`: `c set <ID> started`, then commit the card file, the `next/`
   removal and the `active/<ID>` link (stage those paths explicitly, never
   `notes/org-view` as a whole), and `c worktree assign <ID> --path WT`.
2. In the worker's worktree, after its previous branch landed:
   `git -C WT switch -c codex/codex-<n>/C<ID> main`.
3. Write the assignment to `assign-codex-<n>.txt` and send it with
   `scripts/supervisor/send.sh PANE FILE`. It names: the worker, the protocol
   path (`~/src/org-view/scripts/supervisor/PROTOCOL.md`, read in full
   first), the worktree and branch, the measurement core, the card, the exact
   tasks to work (and the ones not to start), and a reminder that the card's
   stop rules are binding and reports go through the mailbox.

## Monitoring

- Watch the mailbox with the Monitor tool:
  `tail -n0 -F ~/.cache/org-view/supervisor/mailbox.log 2>/dev/null | grep --line-buffered -E 'worker='`
  at the maximum timeout; re-arm on every expiry and run `status.sh` then.
- `status.sh` is one line per worker (pane alive, BUSY or IDLE, branch
  ahead and behind, dirty files, last mailbox line) plus dirty card notes on
  main, running builds and host load. `-v` adds recent activity. Capture a
  pane (`tmux capture-pane -p -t PANE -S -60`) only to answer a specific
  question.
- Keep monitoring cheap: act on mailbox events, keep replies to Tavis short.
- A message pasted into a busy Codex pane waits until its turn ends; for an
  urgent stop send `tmux send-keys -t PANE Escape` first.
- Builds queue on the host-wide lock in `scripts/guarded-cargo`; several
  workers building at once is slow, not dangerous.

## Handling reports

- `question`: read the question in the card, decide if it is within the
  card's scope and the recorded user decisions; otherwise bring it to Tavis
  with a recommendation. Answer in the pane.
- `blocked`: read `scratch.org`, fix the environment or reassign.
- `budget-spent`: accept the finite result; decide whether the card closes,
  goes WAITING with a note, or gets a new, narrower card.
- `measure`: run `status.sh`, check `ps` for outside load and that no other
  wall-time run or heavy build is active, then give the go-ahead for exactly
  the run the card names. One wall-time run on the host at a time.
- `ready`: review, then land or send one numbered fix round.

## Reviewing

Before landing, and before any wall-time run that depends on new code:
- The deep code review goes to the review worker (codex-3, Codex at medium
  effort, high for extra-tricky reviews) per `REVIEW.md`: send it the card, branch, base and "Done when"
  items; it writes a `** Review <date>` heading in the card and mails
  `review:`. The supervisor does not repeat that line-by-line review.
- The supervisor reviews at the high level: scope and allowed paths, the
  design against `AGENTS.md` and recorded user decisions, whether the
  reviewer's findings are real and in scope, the gate evidence, and the
  workflow (card state, commits, landing, cleanup).
- For UI-visible changes, open at least one of the worker's screenshots
  yourself, or take one.
- Check the card's "Done when" items against the evidence, not the
  worker's summary.
- Send defects back as one numbered fix round in the pane or as a
  `** Review feedback <date>` heading under the task.

## Landing

1. On `main` in `~/src/org-view`: `git merge --ff-only codex/codex-<n>/C<ID>`
   (workers rebase before reporting `ready`). If main moved, ask the worker
   to rebase and rerun checks rather than merging.
2. If commits were cherry-picked instead, run `ov fix-org-links notes/C<ID>`
   so revision links point at the landed commits.
3. Run `make test` on main when several branches landed since the last run.
4. Commit the card's notes on main: run `c check`, then `c todo` for
   finished tasks the worker did not mark, then `c set <ID> done --note
   <commits>` at a verified gate, and commit the card and lane files.
5. `make deploy` (standing authorization in `AGENTS.md`).
6. Release the worktree in `c`: `git branch -f codex/codex-<n>/C<ID> main`
   (so the branch holds the committed DONE card), `c worktree complete <ID>
   --commit <landed sha>`, then `c worktree integrate <ID> --commit <main sha
   holding the DONE card>`, then delete the branch. Skipping the integrate
   step leaves the card "awaiting integration" in `c` (Tavis, 2026-10-22).
   A record whose branch was already deleted integrates directly. Switch the worker to its
   next card on a fresh branch, `c set <next> started` and commit on main,
   then `c worktree assign <next> --path WT` (a completed card's worktree is
   reusable).
7. File every follow-up the worker or reviewer found as a card with
   `c new`, ranked in `sequence.org`.
8. Before committing card text on main, `touch build.rs` and run
   `scripts/guarded-cargo test --workspace -- repository plain_keeps_`: the
   renderer corpus tests read every Org file, and card text has broken them.

## Cleanup

At card close: review the worker's `Cache artifacts` list in `scratch.org`,
make sure its temporary directories are gone, delete retained binaries that
no later card needs (by literal path list with `--one-file-system`), and
remove `scratch.org` if it holds nothing a later reader needs. Worktrees stay
for the next card; remove a worker's worktree only when the worker is retired.

## Refinement worker

One worker (codex-3 so far) does research only: no builds, no source edits,
no commits. It refines queued cards into the Codex-ready format in batches of
about six, in `c next` order. It writes each proposal as
`** Codex-ready refinement <date>` under the card's `* COMMENT grooming`
heading, with the labelled sections that `merge-refinement.py` reads, and
reports one `ready` mailbox line per card. The assignment grants it, for that
batch only, an exception to the protocol's own-card-only rule.

Vetting each proposal: read its cause and spot-check the cited code; accept
its recommendations when they fit `AGENTS.md` and recorded user decisions;
bring Tavis only real product or design choices. Create a card for every
split (`c new`, filled, ranked after its parent in `sequence.org`, with `c
deps`). Cancel stale or no-defect cards with the disposition written above
the grooming heading. Then merge the batch:

    scripts/supervisor/merge-refinement.py --decisions D.json [--drop X.json] 811 812 ...
    c stamp notes/C811/index.org ...
    c check
    touch build.rs; scripts/guarded-cargo test --workspace -- repository plain_keeps_

and commit. An unmerged proposal fails those corpus tests while it sits in
the main checkout (the tests check text under a sub-heading of a COMMENT
heading), so merge or flatten a batch before committing anything else, and
commit card notes only when no worker's fast-forward is pending.

## Decisions from Tavis

- Value bugs fixed and code landed over benchmark evidence; measurement is a
  regression guard and the card's one named comparison.
- Land reviewed work to `main` without asking; never push.
- Bring Tavis only real decisions, each with a recommendation.
- `c list` on main must reflect the work in progress: start each card on
  main and assign its worktree before the worker begins.
- The third worker does research and card refinement, not builds; the
  supervisor vets everything it brings back.
- The C779 cursor-motion group follows the cards in flight, C778 first
  (2026-10-21).
- WIP cap: three coding cards plus one non-coding research card such as C824,
  so four workers: three coding, one research (2026-10-21).
- Review and bug-hunt workers (C364) write findings into their report only;
  a supervisor Claude sub-agent vets the findings and files the cards
  (2026-10-21).
- The research worker ran at high reasoning effort for C364 (2026-10-21);
  superseded by the effort rule below (2026-10-23).
- Measurement budget (2026-10-22): focus on execution. A card's regression
  check is the quick motion gate (pinned instructions, under ten minutes);
  no full run exceeds thirty minutes. Gates are sized by power analysis
  with corrected multiple comparisons, and report regress, pass by
  equivalence, or inconclusive with the minimum detectable effect.
- "Focus on 779's group only" (2026-10-22): coding workers take only C779
  group cards (C784, C785, C786, C782, ...), avoiding file overlap with
  cards in flight; no other card starts until Tavis says otherwise.
- Tavis closed the idle research panes codex-3 and codex-5 (2026-10-22);
  three coding workers remain (codex-1, codex-2, codex-4). A research card
  needs a relaunched pane, which Tavis approves.
- Previews (2026-10-22): Tavis tests combined previews before landing.
  Workers send a `state=ready` line with msg starting `code-complete:` when
  their code passes focused checks; build the preview from main plus those
  branches (`~/.cache/org-view/worktrees/preview-c779`, branch
  `preview/c779`), either as a retained binary or as the `org-view-1` profile
  entry at priority 3 (see the memory note `preview-deploy`). Remove the
  entry once the work lands; `c` launches whatever `ov` resolves to.
- Builds target the host CPU (2026-10-22): `flake.nix` and
  `scripts/retain-bin.sh` use `-C target-cpu=native`; native retained
  binaries carry a `-native` suffix and plain names are baseline builds.
  Never compare instruction counts across the two.
- Quiet-host runs: hold the other workers' builds, wait until no `rustc`
  and no org-view test binaries run, then GO; release the hold as soon as
  the worker mails `measurement-finished`. Another project (ergodis) builds
  on this host and cannot be held: use pinned instruction counts or
  response-gated input when it is active. Swap is zram; judge quiet by
  memory pressure and load, not the swap total.
- Tracing permissions were opened for profiling on 2026-10-22
  (`perf_event_paranoid=-1`, readable tracefs events and metadata,
  `kptr_restrict=0`); they reset at reboot, and Tavis reapplies them.
- Tavis's per-key rules: no system calls on fast events by default
  (`OV_INTERACTION_USAGE=full` turns capture on); environment read only at
  startup; diagnostics such as the damage overlay are a no-op when off;
  watch p99 first.
- Temporary bump (2026-10-21): a second research worker, codex-5 at high
  effort, ran the C849 performance sweep beside C364; it retired when C849
  closed.
- Deep code reviews go to the Codex review worker (codex-3, `REVIEW.md`); the
  supervisor reviews at the high level and owns the workflow (2026-10-23).
- Reasoning effort (2026-10-23): never xhigh. Medium for implementation and
  most reviews; high only for extra-tricky work such as lock-free or
  concurrency design (C894). The review worker runs at medium by default.
- Tavis pauses ergodis on request when an org-view measurement is ready to
  run (2026-10-23): ask him, then GO once the host is quiet.
- Luna for simple work (2026-10-23): a well-specified, simpler implementation
  card (a test flake, a bounded fix with clear Done-when items) can run on
  Luna (`codex --yolo -m gpt-6-luna`); Sol at medium for the rest.
