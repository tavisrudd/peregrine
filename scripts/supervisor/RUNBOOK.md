# Supervisor runbook (peregrine)

How the Claude Code supervisor runs Codex workers on peregrine cards. The
workers follow `PROTOCOL.md` in this directory; this file is the supervisor's
side. Tavis has spare Codex quota but does not run Codex unsupervised: it is
productive but widens scope, over-measures and needs review before anything
lands. The supervisor assigns, reviews, lands, deploys and cleans up.

## Files

- Tracked, in `scripts/supervisor/`: `PROTOCOL.md` (the worker contract),
  `RUNBOOK.md` (this file), `REVIEW.md` (the review worker's brief),
  `send.sh`, `status.sh` and `merge-refinement.py` (merges a vetted card
  refinement).
- Runtime, untracked, in `~/.cache/peregrine/supervisor/`:
  - `mailbox.log`: one line per worker report (format in `PROTOCOL.md`).
  - `panes.txt`: `codex-1=%ID codex-2=%ID ...` on one line.
  - `msg-*.txt`, `assign-*.txt`: messages written before sending;
    `msg-hold.txt` and `msg-release.txt` are reused for measurement windows.
  - `handoff.md`: the in-flight picture for the next supervisor session
    (workers, cards, open decisions); rewrite it before a session ends.
- Worker worktrees: `~/.cache/peregrine/worktrees/codex-<n>`, one per worker,
  each with its own `target/`.

## Setup (once per worker)

1. `mkdir -p ~/.cache/peregrine/supervisor ~/.cache/peregrine/tmp` and create
   an empty `mailbox.log`.
2. `git worktree add ~/.cache/peregrine/worktrees/codex-<n> -b codex/codex-<n>/C<ID> main`
   from `~/src/peregrine`.
3. In Tavis's tmux, a window `peregrine:codex` with one pane per worker, cwd
   the worker's worktree, running `codex --yolo` (Tavis's default model and
   effort; add `-c model_reasoning_effort=high` for a design card). Record
   the pane IDs in `panes.txt`.
4. Give each worker its own measurement core for counter runs (slow cores
   17 to 20 for workers 1 to 4; the UI-facing fast cores stay free).
5. Model and effort per pane (see the decisions below): `codex --yolo` is Sol
   at medium; `-c model_reasoning_effort=high` for extra-tricky work;
   `codex --yolo -m gpt-6-luna` for simple, well-specified cards. The review
   worker (codex-3) runs in a detached worktree `worktrees/codex-3`.
6. To restart a pane, send `C-c` twice (`/quit` alone is unreliable), check
   with `pstree -p $(tmux display -p -t PANE '#{pane_pid}')` that codex is
   gone, launch the new command, then send a short brief that names
   `PROTOCOL.md` (or `REVIEW.md`) to read first.

## Choosing and preparing cards

- Order comes from `c next` and `notes/peregrine/sequence.org`; group cards
  (for example C779's members) come in their listed order and respect
  `c deps`.
- WIP cap: three started coding cards plus one research card, at most one
  design card (lane rules in
  `notes/peregrine/rules.org`). Close out started cards before starting new
  ones.
- Before assigning, make sure the card is fit for Codex: "Allowed paths",
  "Out of scope", a "Done when" checklist with tests and the one measurement
  it needs, "Stop and record if" conditions, and small ordered TODO tasks
  (the C779 group cards are the model). Refine it on `main` first if not.
- A card that moves commands or behaviour from a special-cased path onto a
  generic one names, in "Done when", the per-dispatch cost of the moved
  behaviour against the old path (as C1252 did for survey navigation), so the
  plan estimates it and the gate compares it (Tavis, 2026-11-17).

## Assigning

1. On `main`: `c set <ID> started`, then commit the card file, the `next/`
   removal and the `active/<ID>` link (stage those paths explicitly, never
   `notes/peregrine` as a whole), and `c worktree assign <ID> --path WT`.
2. In the worker's worktree, after its previous branch landed:
   `git -C WT switch -c codex/codex-<n>/C<ID> main`.
3. Write the assignment to `assign-codex-<n>.txt` and send it with
   `scripts/supervisor/send.sh PANE FILE`. It names: the worker, the protocol
   path (`~/src/peregrine/scripts/supervisor/PROTOCOL.md`, read in full
   first), the worktree and branch, the measurement core, the card, the exact
   tasks to work (and the ones not to start), and a reminder that the card's
   stop rules are binding and reports go through the mailbox.

- A worker whose branch is in review may start its next card: its branch is
  committed and clean, so it switches to a new branch from main, and switches
  back (after a WIP commit) if a fix round arrives. `c worktree assign` for
  the new card fails until the old record is completed and integrated; assign
  it right after landing the old one.

## Monitoring

- Watch the mailbox with the Monitor tool:
  `tail -n0 -F ~/.cache/peregrine/supervisor/mailbox.log 2>/dev/null | grep --line-buffered -E 'worker='`
  at the maximum timeout; re-arm on every expiry and run `status.sh` then.
  A report written between expiry and re-arm is missed: after each re-arm,
  `tail -3` the mailbox and handle any unanswered line.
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
- `IDLE` in `status.sh` can mean a worker waits on its own background test
  run; capture the pane before nudging. After `measurement-finished` or
  `ready` a worker stops by protocol; tell it explicitly to continue.

## Handling reports

- `question`: read the question in the card, decide if it is within the
  card's scope and the recorded user decisions; otherwise bring it to Tavis
  with a recommendation. Answer in the pane.
- `blocked`: read `scratch.org`, fix the environment or reassign.
- `budget-spent`: accept the finite result; decide whether the card closes,
  goes WAITING with a note, or gets a new, narrower card. A WAITING card
  whose partial work landed frees its worktree with
  `c worktree release <ID> --commit <main sha> --note ...` (the commit must
  contain the branch tip); then delete the branch and assign the next card.
- `measure`: run `status.sh`, check `ps` for outside load and that no other
  wall-time run or heavy build is active, then give the go-ahead for exactly
  the run the card names. One wall-time run on the host at a time. The
  sequence: check ergodis is paused (its processes in state `T`); send `msg-hold.txt` to every other
  worker; wait until no peregrine `rustc` or `guarded-cargo` runs (paused
  ergodis processes show state `T` and may stay; run
  `~/.cache/peregrine/supervisor/quiet-wait.sh`, which matches compilers and
  test binaries by `comm` and never long-lived daemons, and check `ps` for
  running benchmark binaries it does not see); GO; on
  `measurement-finished` send `msg-release.txt`. Your own corpus checks and deploys are builds too: run none
  during a window.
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
- When a branch touches three or more sibling owners (pickers, views,
  modes), open the diff yourself before landing, whatever the reviewer's
  verdict, and check that they share one implementation.
- A card that touches parallel owners names the shared implementation in
  its "Done when" items.
- Send defects back as one numbered fix round in the pane or as a
  `** Review feedback <date>` heading under the task.
- Reviewers and research workers never clock in to a card; the card's
  worker owns its clock.
- A small test-only or single-function fix may land on the supervisor's own
  diff check without the review worker; say so in the close note.

## Landing

1. On `main` in `~/src/peregrine`: `git merge --ff-only codex/codex-<n>/C<ID>`
   (workers rebase before reporting `ready`). If main moved, ask the worker
   to rebase and rerun checks rather than merging.
2. If the worker has already moved its worktree to the next card, or main
   moved only by notes commits, cherry-pick the branch commits onto main
   (`git cherry-pick SHA...`) or rebase the branch in the worker's idle
   worktree yourself. After a cherry-pick, repoint the card's revision links
   to the landed commits (`pere fix-org-links notes/C<ID>`; if it times out,
   `sed -i 's/file-rev:OLD:/file-rev:NEW:/g'` on the card). When source changed
   on main since the branch base, run the full workspace tests before landing.
3. A fast-forward lands a tip the worker fully tested; do not rerun it
   (`scripts/test-ledger` skips a tree with a recorded pass). Run
   `make test` on main only when branches combined there that were never
   tested together (a cherry-pick, or several landings since the last run).
4. Commit the card's notes on main: run `c check`, then `c todo` for
   finished tasks the worker did not mark, then `c set <ID> done --note
   <commits>` at a verified gate, and commit the card and lane files.
5. `make deploy` (standing authorization in `AGENTS.md`).
6. Release the worktree in `c`: if the worker's worktree still has the
   branch checked out, `git -C WT switch --detach main` first; then
   `git branch -f codex/codex-<n>/C<ID> main`
   (so the branch holds the committed DONE card), `c worktree complete <ID>
   --commit <landed sha>`, then `c worktree integrate <ID> --commit <main sha
   holding the DONE card>`, then delete the branch. Skipping the integrate
   step leaves the card "awaiting integration" in `c` (Tavis, 2026-10-22).
   A record whose branch was already deleted integrates directly. Switch the worker to its
   next card on a fresh branch, `c set <next> started` and commit on main,
   then `c worktree assign <next> --path WT` (a completed card's worktree is
   reusable).
   A card closed without merging its code (Tavis keeps it as a branch):
   `git branch archive/C<ID>-<slug> <branch>`, commit the notes on main,
   then `git branch -f <branch> main`, `c worktree complete` and `c worktree
   integrate` with the notes commit, and delete the worker branch
   (`c worktree release` refuses, because main does not contain the work).
7. File every follow-up the worker or reviewer found as a card with
   `c new`, ranked in `sequence.org`.
8. Before committing card text on main, run
   `scripts/guarded-cargo test --workspace -- repository plain_keeps_`: the
   renderer corpus tests read every Org file, and card text has broken them.
   `scripts/test-ledger` runs just those tests when only Org files changed
   since a recorded full pass.

## Claude sub-agents for direct requests

When Tavis asks for a small change with "c new/go in a haiku (or sonnet)
sub": file and start the card on main, create
`~/.cache/peregrine/worktrees/c<ID>` on a new branch from main, `c worktree
assign` it, and brief the sub with the card path, the worktree, the
guarded-cargo, private-tmux, screenshot and commit rules, and a stop rule
for design questions. Keep at most two subs. Review its diff, then land,
close and integrate like a worker branch and remove the worktree.

Mechanics learned running Opus subs as the workers:
- A sub that says it is waiting on background work can stop for good; if
  no process for its worktree is left, SendMessage it to finish and report.
- `c worktree complete ID` and `c worktree integrate ID --commit SHA` take
  the card ID and need the branch to exist; point the branch at the closing
  commit and delete it only after both.
- Profilers (valgrind, perf) run with their working directory outside the
  primary checkout and core dumps off (`ulimit -c 0`).

## Previews

To let Tavis try a committed unmerged branch: from a clean checkout run
`make fast-deploy REV=<sha-or-branch>`. This reuses or builds the native
retained release and installs the named `peregrine-preview` entry at priority
3, shadowing `pere` and `peregrine` without upgrading the `peregrine` main entry.
Check `pere --version` for the preview revision. The package retains its Nix
runtime closure. Remove it with `make undeploy-preview` after testing or
landing. Workers need an explicit exception to the protocol's profile rule
before running either target.

## Cleanup

At card close: review the worker's `Cache artifacts` list in `scratch.org`,
make sure its temporary directories are gone, delete retained binaries that
no later card needs (by literal path list with `--one-file-system`), and
remove `scratch.org` if it holds nothing a later reader needs. Worktrees stay
for the next card; remove a worker's worktree only when the worker is retired.

Then run `scripts/cache_cleanup.py --dry-run` and read the table. Past 60 GiB
the cache is cleaned of fast-tier targets, retained bench executables, old
`target*` directories, `ab` runs and `fast-*` worktrees idle for three days,
and of the targets, worktrees and temp files of closed `claude-C<ID>` cards at
once; it never removes the shared target, `supervisor/`, a dirty worktree,
or anything a started or waiting card's notes name. Below 60 GiB it prints that and removes nothing. When the table is right, rerun
without `--dry-run`: it writes the exact path lists under `tmp/`, removes git
worktrees with `git worktree remove --force` and everything else with
`xargs -d '\n' -a LIST rm --one-file-system -r --`.

## Refinement worker

One worker (codex-3 so far) does research only: no builds, no source edits,
no commits. It refines queued cards into the Codex-ready format in batches of
about six, in `c next` order. It writes each proposal as
`** Codex-ready refinement <date>` under the card's `* COMMENT grooming`
heading, with the labelled sections that `merge-refinement.py` reads
(`Context:` first, written to the `AGENTS.md` context rule), and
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
    scripts/guarded-cargo test --workspace -- repository plain_keeps_

and commit. The merge rewrites the card's first TODO as task 1 and keeps its
sub-headings (a recorded decision, a plan) under it. A card that was refined
before is refused with the duplicate sections named; rerun with `--replace` to
swap in the new Context, labelled scope sections and tasks (unlabelled Scope
paragraphs such as `Decision ...` stay), then cancel the old tasks it lists
with `c todo`. An unmerged proposal fails those corpus tests while it sits in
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
  Superseded 2026-10-23: the group's cards are done or in flight; workers
  take the general queue in `c next` order, real bugs first, skipping cards
  whose files overlap a card in flight.
- Tavis closed the idle research panes codex-3 and codex-5 (2026-10-22);
  three coding workers remain (codex-1, codex-2, codex-4). A research card
  needs a relaunched pane, which Tavis approves.
  Since 2026-10-23 codex-3 is relaunched as the review worker (`REVIEW.md`),
  which also takes research cards (for example C902), so four panes run.
- Previews (2026-10-22): Tavis tests combined previews before landing.
  Workers send a `state=ready` line with msg starting `code-complete:` when
  their code passes focused checks; build the preview from main plus those
  branches (`~/.cache/peregrine/worktrees/preview-c779`, branch
  `preview/c779`), then use `make fast-deploy REV=<preview-commit>` to install
  `peregrine-preview` at priority 3 (the `preview-deploy` rule above). Remove
  it with `make undeploy-preview` once the work lands; `c` launches whatever
  `pere` resolves to.
- Builds target the host CPU (2026-10-22): `flake.nix` and
  `scripts/retain-bin.sh` use `-C target-cpu=native`; native retained
  binaries carry a `-native` suffix and plain names are baseline builds.
  Never compare instruction counts across the two.
- Quiet-host runs: hold the other workers' builds, wait until no `rustc`
  and no peregrine test binaries run, then GO; release the hold as soon as
  the worker mails `measurement-finished`. Another project (ergodis) builds
  on this host and cannot be held: use pinned instruction counts or
  response-gated input when it is active. Swap is zram; judge quiet by
  memory pressure and load, not the swap total.
- Tracing permissions were opened for profiling on 2026-10-22
  (`perf_event_paranoid=-1`, readable tracefs events and metadata,
  `kptr_restrict=0`); they reset at reboot, and Tavis reapplies them.
- Tavis's per-key rules: no system calls on fast events by default
  (`PERE_INTERACTION_USAGE=full` turns capture on); environment read only at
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
- Ergodis (2026-10-23): Tavis manages its pauses himself; do not ask him
  to pause or resume it. Before GO, check its processes are stopped (state
  `T`) or idle; if ergodis is building, use pinned instruction counts or wait.
- Luna for simple work (2026-10-23): a well-specified, simpler implementation
  card (a test flake, a bounded fix with clear Done-when items) can run on
  Luna (`codex --yolo -m gpt-6-luna`); Sol at medium for the rest.
- Root cause over per-case patches (2026-10-23): when a review finds the
  same class of defect a second time (another uncovered owner, another
  mutation site that must remember to clear state), redesign so the class
  cannot recur (one primitive, enforced by a test), rather than covering
  the new case. C894's doorbell-only readiness is the model.
- Measurement kind (2026-10-23): a card's named comparison runs as pinned
  instruction counts unless it is about latency; workers ask for a quiet
  host only for wall-time runs.
- Supervisor diff check (2026-10-23): script-only, test-only, keymap-only
  and narrow finding fixes land on the supervisor's own diff check (open a
  screenshot yourself for UI changes); everything else goes to the review
- Session hours (2026-10-23): when Tavis names a stop time, stop assigning
  15 minutes before, have every worker commit WIP and clock out, commit
  card notes, then write the handoff.
- Tiered checks (2026-10-24): each commit passes fmt, clippy and focused
  tests; the full workspace tests run once on the rebased branch tip before
  `ready`, and are not rerun on a revision that already passed (`AGENTS.md`,
  `PROTOCOL.md`).
- Two benchmark tiers (2026-10-24): a fast-build benchmark (incremental
  build, no clean, reused per-arm trees) is the frequent per-card regression
  guard; the full retained-binary benchmark (release, thin LTO, one codegen
  unit, as deployed) runs only for performance cards and periodic
  checkpoints. C910 builds the fast tier.
- Fresh sessions between cards (2026-10-24): restart a worker's Codex
  session before assigning its next card; sessions that reach 90 percent
  context mid-card compact and lose detail.
- Quiet-host check (2026-10-24): after sending HOLD, wait until no
  `guarded-cargo`, `rustc` from the pinned toolchain or worktree test binary
  has run for 20 seconds before GO; paused ergodis processes (state `T`)
  may stay. A watcher that greps `ps` or `pgrep -f` for those names matches
  its own `bash -c` command line and never reports quiet; exclude its PID
  or match on `comm`.
- Pane questions (2026-10-24): Codex can block on an in-pane multiple-choice
  question that never reaches the mailbox; when a worker is IDLE without a
  report, capture its pane before assuming it waits on a build.
- Conserve the supervisor's quota (Tavis, 2026-10-26): Codex does every
  token-heavy step: backlog triage, reproductions, card contracts and
  bookkeeping batches (codex-3, with a per-batch exception to edit named
  cards and run `c set`). The supervisor reads only summaries and lands.
  A worker may write a stub card's contract itself, then report `question`
  only for user-visible policy. It may extend scope to similar existing
  owners if it records each one; new owners, copies or policy go to the
  supervisor.
- Landing guard (2026-10-26): cherry-pick a branch with
  `git cherry-pick $(git merge-base BR main)..BR`, and stop when it fails
  (`git cherry-pick --abort`). Never run the close steps after a failed pick.
  Workers must not commit card files on their branch, because a card commit
  conflicts with the main checkout's copy.
- Cleanup and dedup first (2026-10-27): the day's work is the duplication
  found by the code volume audits (C937 and its follow-ups). Correctness
  and performance must not regress: dedup cards keep existing assertions,
  pass the fast-tier instruction gate by equivalence, and always go to the
  review worker; no supervisor diff-check landing for them. Keep good tests
  (Tavis): merge setup; delete useless tests (no plausible defect fails
  them, they restate the implementation, or another test covers the same
  defect); merge duplicate harness code. Cleanup cards plan first (Sol
  plan review, then the supervisor) and must shrink the code they may
  change (production, or test code for test-only cards) over the whole
  branch; intermediate commits may grow (Tavis), and each
  records its net line change. New tests for a shared helper count against
  the saving: existing caller tests usually prove a merge, so new test lines
  stay below the lines removed. A duplication and volume audit of the past
  week's landings runs weekly.
- Terra (2026-10-27): GPT-6.1 Terra (`codex --yolo -m gpt-6.1-terra`) is
  better than Luna for work that needs more judgement and half the cost of
  Sol. Terra at high effort (`-c model_reasoning_effort=high`) takes most
  implementation work Sol at medium did: cleanup cards, bounded fixes and
  features with an approved plan and clear Done-when items, flaky tests.
  Sol at medium keeps plan and branch reviews (the quality gate), design
  cards and concurrency work; Luna takes trivial cards.
- Print comparisons gate on user instructions (2026-10-27, C952): kernel
  work caused the noisy 100-column nulls; `instructions:k` is a diagnostic.
- Flaky tests (2026-10-27): reproduce in about 30 full parallel runs; if not
  reproduced, park the card (`:parked:`, TODO) with what to record next time.
- Card context (2026-10-27): every card's `* Context` must read on its own,
  per the `AGENTS.md` rule (where, today, why it matters, target, pieces to
  reuse, origin last). Vet it before merging a refinement or filing a split;
  `merge-refinement.py` puts the `Context:` section there. C955's rewritten
  context is the model.
- No code duplication (Tavis, 2026-10-27): every assignment carries the
  duplication rule (`~/.cache/peregrine/supervisor/dup-rule.txt`): the plan
  lists existing implementations found by concept search and names the one
  owner it extends; the reviewer checks duplication first, copied test setup
  included, and a copy is fix-first. Before a batch, the research worker
  pre-scans the queued cards for owners, existing copies, staleness and file
  overlap, and each assignment quotes its findings.
- Tests live outside their module (Tavis, 2026-10-28, `AGENTS.md`): `foo.rs`
  declares `#[cfg(test)] mod tests;` and the tests go in `foo/tests.rs`. A
  module's test files share its allowed paths (`PROTOCOL.md`). Code volume is
  tracked with `scripts/loc_split.py` (production versus test over time;
  `--audit` lists inline test code and large fixtures).
- No loading states, ever (Tavis, 2026-10-28, hard rule; window plan
  `decision-no-loading-states`): a pane keeps its previous complete content
  until the replacement is ready; only work past its deadline may say so.
  Reject any branch that shows "Loading…", a spinner, placeholder or blank
  flash.
- Preview staleness (Tavis, 2026-10-28, `decision-preview-staleness`): a
  retained preview loaded or validated within five seconds is reused as is,
  no revalidation; older ones validate with one worker stat against
  `FileStamp`; opening a file always shows current content (C967). An
  optional checksum of only the previewed byte range is parked as C965.
- Outside load: when ergodis builds or benchmarks, a quiet-host window is not
  possible and Tavis is not asked to pause it; switch a card's cost
  measurement to pinned instruction counts unless it is about latency, and
  record the substitution on the card.
- Scope extensions to an existing shared owner (another row producer, a
  constructor) are fine when they extend that owner; ask the worker for the
  complete remaining list in one question instead of one file at a time. A
  constructor change keeps the old signature as a one-line delegation
  rather than editing every caller.
- "No more task starts" (2026-10-26) means the workers finish their current
  cards to `ready` and the supervisor lands them; it does not mean pause or
  WIP commits.

- Fast guard needs no quiet host (2026-10-29): `scripts/bench_fast.py` gates
  on pinned instruction counts; give GO at once and tell the worker to ignore
  its latency side output. An inconclusive case whose A/A spread is the
  cause (host load) is accepted with the limit recorded, when every other
  case passes and the candidate ratio is near 1.
- Reassigning a card (2026-10-29): `c worktree assign` refuses a branch name a
  released record already used; rename the worker branch (for example
  `codex/codex-2/C816-palette`) and assign again.
- Supervisor diff check also covers a worker fix round that is test-only;
  any production change in a fix round goes back to the review worker for a
  narrow re-review of just the findings.
- Restart the review worker's session when its context passes about 80
  percent, between reviews.
- Flaky tests: workers paste the full panic of a known flake into its card
  (C816 prints producer state) and rerun the test alone; a recurring flake
  that costs every full run gets a worker immediately.
- Worker target directories (Tavis, 2026-10-29; supervisor's call when
  delegated): one absolute target directory per worker, never shared. At a
  pane's next restart, with no build running: move the worktree's `target/`
  to `~/.cache/peregrine/target/codex-<n>`, leave a `target` symlink to it in
  the worktree (the UI check scripts default to `target/debug/pere`), and
  launch `CARGO_TARGET_DIR=~/.cache/peregrine/target/codex-<n> codex --yolo ...`.
  A shared directory would let one worker's build replace the binary another
  worker is checking. `.cargo/config.toml` makes dev and test builds
  incremental with line-table debug info.
- Text-presentation width (2026-10-29, C843): what the terminal draws wins; an
  emoji-presentation base plus U+FE0E is two cells, as tmux draws it.
- Fast-guard noise floor (2026-10-29): C975 and C683 each showed a "regress"
  of about +0.05% instructions on cases their changes do not touch. Accept a
  change that small on an untouched path as code layout, record it on the
  card, and do not rerun or optimize.
- Exit 143 from a worker's guard or build is its own shell tool timeout
  killing a command that waited on the build lock, not a failure. Tell the
  worker to run long jobs detached (`nohup setsid ... > LOG 2>&1 &`) and poll
  the log.
- A fix round whose production diff is identical to the reviewed one (only
  tests, docs or commit shape changed) lands on the supervisor's diff check:
  compare `git diff BASE OLD -- src ':!tests'` with the new tip's.
- Relaunching panes (2026-10-31): Codex asks to trust the worktree folder on
  first launch from a new path (the cache moved to `/cache/tavis/peregrine`);
  the default answer accepts. Since the rename the window is `peregrine:codex`
  and worker targets live in `~/.cache/peregrine/target/codex-<n>`.
- A worker that ends a fix round on another card stops by protocol; tell it
  explicitly to resume its parked card from the WIP commit.
- Codex quota (Tavis, 2026-10-31): when `/status` shows the weekly limit at
  0%, Codex runs on paid credits; ask Tavis before spending them. On
  2026-10-31 he said to use the credits.
- Plan reviews (2026-10-31): the supervisor approves plans for small,
  well-specified cards itself; foundation, refactor-series and cleanup cards
  get a review-worker plan review before code.
- Hot-path facts in plan reviews (Tavis, 2026-11-17, C1262): for every value a
  per-key, per-dispatch or per-frame path reads, the plan names when the value
  changes and who writes it. A value that changes only on a rare event is
  stored by that writer and read on the hot path; a plan that rebuilds it per
  call, looks it up in a side table per call, or adds a separately invalidated
  cache is sent back (`performance.org`, window plan
  `decision-hot-path-facts`).
- Measurement acceptance (2026-10-31): a small instruction cost is accepted
  for a user-reported correctness fix (C1008, C1024), and a regression smaller
  than the A/A null's own maximum deviation is accepted with the limit
  recorded (C1011). An optimization with no measured gain closes without
  merging, its branch kept as `archive/C<ID>-<slug>` (C801).
- Pointer targets come only from painted cells, through the shared painted
  extent and `src/tui/segment_targets.rs`; a target over a clipped blank cell
  is the defect class C1004 and C1025 both hit (root-cause rule applied).
- `c set <ID> done` and `c set <ID> cancelled` append the card's
  `archive-log.org` line themselves; never add one by hand.
- `c` mechanics: cards made with `c new` keep a placeholder in the task body,
  and `c set done` refuses until it is replaced, so fill the task body when
  filing. A group card cannot close while members are open: return it to
  TODO as the group parent. `c worktree complete` needs a DONE card; for a
  partial slice that leaves the card open, use `c worktree release`.
- Checker failures found on main during a card are filed as their own card
  (C1023, C1028); a card whose gate depends on those checkers is judged on
  per-case parity with main, migrating only callers that match.
- `quiet-wait.sh` matches peregrine test binaries by name and ignores paused
  (`T`) and zombie (`Z`) processes; a defunct `cargo-clippy` kept it waiting
  forever before.
- Orphaned clocks (2026-11-01): `c set done` refuses while a clock is open,
  and `c clock-out` refuses a clock owned by another session. When a worker's
  Codex session was restarted with a clock open, close it as that session:
  read its `Session-ID` from the card's clock-in entry and run
  `C_HARNESS=codex C_SESSION_ID=<id> c clock-out <ID> --note "Orphaned clock
  of a restarted Codex session; closed by the supervisor"`.
- Refinement merges (2026-11-01): `merge-refinement.py` takes the newest
  `** Codex-ready refinement` heading, so a card refined twice merges the new
  proposal. Merge a proposal as soon as it is vetted: an unmerged one in the
  main checkout fails the corpus tests that every notes commit runs.
- Owner choices inside a bug fix or measurement method (which existing owner
  re-proves a point, which storage owner to extend, a diagnostic gauge or a
  regression margin) are the supervisor's call, recorded in the card's first
  task. A choice already settled by a recorded user rule (no loading states,
  Emacs-style UX) is applied, citing the rule. New user-visible behaviour,
  a new external protocol surface, and trading a measured cost against a
  measured gain go to Tavis.
- Measurement windows from scripts only (startup or picker campaigns) still
  need HOLD and a quiet host when they time anything; a coverage or parity
  comparison that ignores timing runs pinned without a hold (C1002, C349).
- Benchmark harness leaks: kill stale `pere-motion-*` private servers and
  their viewers when found (C1037 fixed the cause in `bench_motion.py`).
- Memory versus latency (Tavis, 2026-11-01, C111): not a hard rule. Short-term
  memory must be reclaimed after use, never leaked; memory reductions that
  cost no latency are always welcome. Where a change trades latency against
  memory, or where memory use is large, bring Tavis the trade-off with both
  measurements and a recommendation. C111 (70% less picker memory, 1.5-2.5x
  slower queries at 400,000 entries) was parked with its branch kept.
- Quiet-host waits: use `quiet-wait.sh` alone. Workers may pause their own
  long jobs with SIGSTOP when HOLD arrives (state `T`); a `pgrep -f` loop on
  a job name still sees them and waits forever (an hour lost on 2026-11-01).
  Check `ps -o stat` before treating a matched process as running.
- Browser checks need `playwright-core` at the README path
  (`~/.cache/peregrine/browser-automation`); the supervisor installs it with
  the README's pinned `npm install` command when missing (workers may not).
- Gate exceptions go to Tavis with numbers (2026-11-01): C1014 (+76
  production lines, +0.13-0.29% motion instructions, bridge for the refactor
  group) and C54 (~6% render cost on list-heavy Org, list-free flat) were
  accepted; C637's transient +140 MiB Python parse peak was accepted for now
  (ratio revisit parked as C1052). Before asking, have the worker attribute the
  cost once (callgrind on baseline, non-native builds) and remove avoidable
  work; split inherent from overhead with a fixture that lacks the feature.
- Mixed cleanup-plus-feature cards apply the shrink gate per part: the
  cleanup commits must shrink; the user-decided feature commits may grow with
  the delta recorded (C890).
- A worker's own plan can be stricter than its card ("stop on any gate
  mismatch"); a first failing attempt at the card's defect is not a stop.
- Refactor group C1009 re-plan (codex-3, 2026-11-01, recorded on C1009):
  cancel the universal C1016 trait (archived as archive/C1016-overlay-owner,
  +570 lines), narrow C1017 to completion-effect merges, do C1018's policy and
  dispatch merges first; approved by Tavis the same day.
- Loop refactor growth (Tavis, 2026-11-01, window plan
  `decision-loop-refactor-growth`): in the C1009 group a slice may grow
  production code for a while when a clear plan shrinks it later, it moves
  toward the skeleton loop, and it makes the code and the refactor clearer.
  The slice records its delta and names the card that pays it back. Every
  growing slice gets special review attention: the reviewer checks that the
  payback plan is real and that the growth clarifies rather than wraps an
  existing capability, and the supervisor opens the diff itself.
- Refactor guard exception (Tavis, 2026-11-01, C1013): a refactor that
  shrinks production code, with behaviour and trace counts identical, was
  accepted at +0.05% to +0.12% motion instructions when profiling found no
  single site. Bring the next such case to Tavis with the same evidence.
- Time before large performance growth (Tavis, 2026-11-01, C384): when a
  performance fix projects large growth, first time the real cost once (one
  quiet-host run of the affected command on a release build) and bring the
  numbers with the estimate. C384's 1 s split freeze on a 4.7 MB synthetic Org
  file did not justify +436 to +621 lines; it was parked with its branch.
- Attribution in cards: workers have twice written "Tavis approved" for a
  supervisor decision. Correct it on sight, and every decision message says
  "supervisor's call" explicitly.
- Fix rounds that keep a second proof path: when a review asks for one shared
  mechanism, check the fix round deleted the old per-owner path, not only added
  the shared one (C369 needed three rounds for this).

- Unattended nights with Claude sub-agents (2026-11-02): a shared night brief
  (`~/.cache/peregrine/supervisor/claude-briefs/night-brief.md`) sets the hard
  stop, the QUESTION: protocol and cores per agent. A branch whose behaviour
  goes past a recorded user decision (C901 moved the window cursor onto a
  generated row) waits for Tavis, gate-clean, rather than landing.
- `make browser-check` stays outside `make test` (Tavis, 2026-11-09): it
  downloads a toolchain on first use; cards that touch the browser build run
  it.
- Claude sub-agents instead of Codex (Tavis, 2026-11-09): on days Tavis says
  so, Opus sub-agents work cards in `~/.cache/peregrine/worktrees/claude-C<ID>`
  with the card brief, at most five at once (Tavis, 2026-11-09); the
  supervisor schedules their builds and benchmarks as for Codex workers,
  without the mailbox; review and land as for a worker.
- Toolchain in fresh Codex sessions (2026-11-12): a fresh session's shell can
  find the Nix `cargo` 1.95, which ignores `rust-toolchain.toml` and reports
  clippy lints that the pinned 1.99 does not (C1111 reported main as failing
  clippy). Every assignment tells the worker to prefix cargo and
  guarded-cargo commands with `export PATH=$HOME/.cargo/bin:$PATH;` and to
  confirm `cargo --version` prints the version `rust-toolchain.toml` pins
  (1.100.0 since 2026-11-13).
- Reviewers clock in despite `REVIEW.md` (C1193, C1110): before a
  fast-forward, save main's card diff, check out the card, merge, and
  reapply the diff with `git apply --3way`.
- Regressions must fail on main before a fix lands (2026-11-13): C1204 shipped
  a test that passed without its fix and was cancelled. Every bug-fix
  assignment says "reproduce, record the failing regression on main, then
  fix", and the reviewer reverts the production files to confirm.
- Retirement off the UI thread (2026-11-13): reviews repeatedly found bulk
  data (registry snapshots, rejected documents, stale previews) freed on the
  UI thread; the fix is always the shared Retired owner. Name it in
  assignments that replace or reject prepared data.
- Partial landing of a card waiting on Tavis (C1115): land the reviewed,
  decision-independent core, set the card WAITING, release the worktree with
  the notes commit, and resume later on a renamed branch.
- Narrow cards that grow past a narrow hook (C1178): park them with the
  findings rather than build new coordination for a rare case.
- A field-list copy struct (a "Facts" or "Params" struct mirroring another
  struct's fields) is duplication; prefer narrower visibility (C1072 fix round).
- Stub cards left uncommitted by an ended session (C1222, a duplicate of
  C1223) are filled with a pointer to the real card, cancelled with `c set`,
  and committed by the supervisor (2026-11-14).
- Rust version floor (2026-11-15, C1230): until C1269 (2026-11-16) the Nix
  package built with nixpkgs rustc (1.98.1); it now reads
  `rust-toolchain.toml` through rust-overlay. A card that raises
  `rust-version` or adopts a new std API still runs `make deploy` (or a Nix
  build) before landing. C1220 used a `std::fmt` path the Nix 1.98 lacks
  (fixed to `core::fmt`). The browser demo's WASIX Rust (1.97) is behind the
  floor by Tavis's decision (window plan `decision-rust-floor`): browser cards
  stay parked until WASIX ships a toolchain at the workspace `rust-version`.
- Claude sub-agents preferred, Codex for lighter work (Tavis, 2026-11-15):
  on days Tavis says so, Opus sub-agents take design-heavy and refactor cards
  (brief: `~/.cache/peregrine/supervisor/claude-briefs/card-brief-1115.md`,
  which points them at PROTOCOL.md minus the mailbox); Terra or Luna Codex
  workers take bounded fixes. Codex still does reviews (codex-3). Terra at high
  effort stopped at its budget on a face-table refactor (C1241); hand such
  cards to an Opus sub in the same worktree rather than another Codex round.
- Sub-agents can stop without a final report (C1241 committed and went
  quiet). Before closing the session or a wave, check each started card's
  branch and card notes, and resume a quiet sub with SendMessage.
- Crate-layout changes and the fast guard (2026-11-15, C1232, C1238): the
  bench-fast profile has no LTO, so a new crate boundary shows +0.2-0.5%
  instructions there. Judge such changes on the release tier (retain-bin.sh
  plus bench_ab.py, pinned instructions): accepted when within the A/A null or
  about +0.1-0.2% as code layout.
- Since C1233 the corpus tests read notes live: `touch build.rs` before the
  `repository plain_keeps_` check is no longer needed.
- Rebases between parallel structural cards conflict in guard tests (C1240
  over C1233); after landing one structural card, tell the others to rebase
  before review, and review the rebased tip.
- Scope expansions requested by a worker to keep docs or callers true are
  approved on sight when they extend the same owner; record each on the card.
- Codex default model (2026-11-15): Tavis's Codex config now defaults to
  Terra at medium, so a bare `codex --yolo` is Terra. Launch the review worker
  with `-m gpt-6.1-sol` explicitly; coding workers with
  `-m gpt-6.1-terra -c model_reasoning_effort=high`.
- Scope drips (2026-11-15, C1257): a move or rename card asks one question
  per stale reference. After the first such question, grant standing approval
  for files whose only change repoints a reference to the moved code
  (record each on the card), and ask only for changes beyond repointing.
- A sub-agent notification marked "finished" while its text says it is
  waiting means it has no live background job and will not wake: check its
  log or processes and send it on with SendMessage.
- Fix rounds that only tighten a test are the supervisor's diff check; a fix
  round that adds a lock, a cache or other concurrency goes back to the review
  worker even when small (C1147's stale-publication race).
- After several rebased landings, the full workspace test on main is
  incremental and fast (about a minute); run it before the session's deploy.
- Release order for a sub's worktree (2026-11-16, three slips that day): clock
  closed first (a sub that left its clock open is resumed to run
  `c clock-out`), then `c set done`, commit the card, `git -C WT switch
  --detach main`, `git branch -f BR main`, `c worktree complete`, `c worktree
  integrate`, and only then remove the worktree and delete the branch. A
  record whose branch was deleted too early completes after recreating the
  branch at main.
- Claude subs replace Codex entirely when Tavis says so (2026-11-16): coding
  and reviews both run as sub-agents (Sonnet where it fits, Opus for design
  or refactor cards), reviewers in the idle `worktrees/codex-3` checkout.
- Quiet subs (2026-11-16, C1273 and C1277): a sub that reports "waiting" and
  has no process left (`pgrep -f C_AGENT_ID=<id>`) will not wake; SendMessage
  it to finish, and tell every sub not to end its turn while waiting on a job.
  Finished subs can leave wait loops that keep notifying; kill them by agent
  ID after landing.
- Fast lane for small additive cards (Tavis, 2026-11-16: C1273 paragraph keys
  and C1280 Singular mode "took way too long"; about three hours and over an
  hour). A new mode row, a new command or key binding, a doc or test fix: the
  supervisor writes the design into the brief (no plan round trip); Sonnet;
  focused tests plus one terminal check at one width; no benchmark at all when
  existing paths are unchanged (Tavis: hygiene and the performance.org rules
  read are enough; `AGENTS.md` says so); no review worker, the
  supervisor's diff check lands it; the full workspace tests once through
  `scripts/test-ledger`. Schedule them ahead of heavy measurement: do not start
  release-tier comparisons or long benchmarks while a fast-lane card waits on
  the build lock. Subs run long jobs in the foreground of a tool call, never
  "end turn and wait".
- One target directory per checkout (2026-11-16, C1265 reverted): cargo
  identifies a workspace crate by its path relative to the workspace root, so
  checkouts that share a target share the workspace crates' artifacts, and a
  test run can execute another checkout's binary (main ran C1267's `pere-ext`
  test with that worktree's baked `CARGO_MANIFEST_DIR`). Every sub sets its
  own `CARGO_TARGET_DIR`, including for `scripts/test-ledger`.
- Never run tests under `git rebase --exec` or a git hook (2026-11-16): git
  exports `GIT_DIR` to them, and the test fixtures' `git init` and `git commit`
  then act on the real repository (C1292's fix round set `core.bare = true` in
  the main checkout's config and committed fixtures onto the rebase head; fixed
  by hand, cause filed as C1299). Check each commit by switching to it detached
  and testing from a plain shell. If git in the main checkout says "must be run
  in a work tree", check `git config core.bare`.
- Close chains and pipes (2026-11-17): `c set ID done ... | tail -1 && ...`
  hides a refused `c set` (the pipe returns `tail`'s status), so the chain went
  on to commit, remove the worktree and delete the branch with the card still
  open (C1265, C1251). Run `c set` without a pipe, or under `set -o pipefail`,
  and mark the task heading DONE with `c todo` first when the sub did not.
- `c deps ID add REF` (2026-11-17) takes the reference as `C<ID>`; a bare
  number is refused with only a "blocked by" line, so check `c deps ID` after
  adding. Dependencies live in the card's `:DEPENDS_ON:` property (tracked);
  `c` keeps its locks in `.git/c-lanes` and `.git/c-scheduling`. A
  `notes/peregrine/.c-locks/` or `notes/.c-scheduling/` directory is a
  fallback `c` creates when it cannot find the Git repository (it appeared
  during the 2026-11-16 `core.bare` incident); delete it once `git status`
  works again.
- Plan-first cards whose plan collides with a card in flight (C1310 over
  C1262's registry): approve the plan, record the approval on the card, set
  the card back to TODO with the in-flight card as a prerequisite, and release
  its worktree; the next session resumes from the recorded plan.
- Narrow cards whose clean fix needs a wide change (C1313: the directory scan
  has no owner that can carry the catalog) are parked with the options on the
  card, not widened (the C1178 rule).
- Architectural clarity epic C1351 (2026-11-19, window plan
  `decision-architecture-first`): clarity and deduplication first, build time
  later. It is a `c` group: keep C1351 at NEXT, never STARTED (starting it
  drops its sequence entry and members lose their position); members carry
  their own priority and prerequisites; plan cards (C1355, C1361, C1363, C383
  when large) file their slices as new members. Every member names the
  duplicate it removes or the boundary it proves and the number it holds;
  stop a member that moves nothing (C600 rule). Crate moves (C1358, C1308)
  wait for C1352's inlining decisions and run in a quiet window. Codex
  workers take the epic's coding members (Tavis, 2026-11-19).
- `c deps ID add NNN` with a bare number works as of 2026-11-19 (it writes
  `CNNN`); still check the `:DEPENDS_ON:` property after adding.
- Epic C1351 under Codex (Tavis, 2026-11-19): intent-based delegation, so
  each worker writes its own card contract as its plan; the supervisor reviews
  every plan in a Claude sub-agent (Opus), not the review worker, and remains
  responsible for the high-risk refactors: read the sub's verdict against the
  epic report, open each branch diff before landing, and run the full workspace
  tests on main after combined landings. codex-3 keeps branch reviews and the
  C1362 inventory.
- Realistic fixtures (Tavis, 2026-11-19, C1369/C1370): a fixture must look like
  a file a user opens. A single 10,000-line source block and an Org file whose
  first block runs past the 8 KiB first stage produced a priority-A bug card
  and a 1.8-2.6x cost question for a case nobody hits ("an extremely bullshit
  fixture"). Before a fixture failure becomes a card or a cost decision, check
  the fixture against real content (Org source blocks are usually shorter than
  a screen) and say how likely the case is.
- Be skeptical of Codex (Tavis, 2026-11-19): a worker's summary, table or
  "defect" is a claim, not evidence. Before landing, filing a card from a
  worker finding, or bringing Tavis a decision: open the evidence yourself
  (the fixture, the failing case, the diff, the raw log), reproduce or
  spot-check the key number, and check it on realistic input. Plan reviews
  check fixture realism and measurement validity
  (`claude-briefs/plan-review-1351.md`). Branch reviews by codex-3 are a
  second Codex opinion, so the supervisor still reads the diff and evidence
  for anything beyond a repoint.
- Skeptical reviews (Tavis, 2026-11-19; "hostile" meaning skeptical and rigorous,
  not mean or nitpicky): every Codex branch gets a skeptical review
  by a Claude sub-agent (Opus) before landing, in addition to codex-3's
  review, with the brief `claude-briefs/hostile-review.md` (verify rather than
  trust; hidden behaviour changes in moves, tests that pass on old code,
  unrealistic fixtures, unsupported claims; no style nits). A fix round's production changes
  get a narrow skeptical re-review. The supervisor still reads the diff.
- Single samples are not evidence (2026-11-20, C1369): first-frame instruction
  counts include racing worker threads, so one sample per arm swung -16% to
  +43% for the same change and the supervisor rejected a cut on that noise.
  Never decide on a comparison without an interleaved control null (or
  UI-thread-only counts); send a single-sample stop back for the null first.
- Feature builds (2026-11-20): the default checks build without the `ext`
  feature, so C1353's trait split broke `--features ext` unnoticed until C1372
  needed it. Cards that move or split shared traits, imports or modules also run
  `scripts/guarded-cargo clippy --workspace --all-targets --features ext -- -D
  warnings`; say so in the assignment.
- Worktree per card (2026-11-20): `c worktree assign` refuses a worktree whose
  earlier card record is released or still open (C1370's release recorded the
  wrong worktree), so give each new card its own worktree
  (`worktrees/codex-<n>-c<ID>`, branch `codex/codex-<n>/C<ID>`, its own
  `target/`), relaunch the pane with `cd` there and `CARGO_TARGET_DIR`
  exported, and `git worktree remove` it after integrate. Parked branches
  awaiting Tavis (C1373 in `worktrees/codex-4`, C172 in
  `worktrees/codex-4-c172`, C1383 slice 3 in `worktrees/codex-2`) keep theirs.
- Reviewer worktrees: each skeptical sub-agent gets its own
  `worktrees/claude-review-<ID>` (two shared one and collided); remove it when
  the review lands.
- Tool gaps are not stops (2026-11-19/20, five times): when a harness or
  observer does not cover a case, the worker uses the closest existing one and
  records the limit. Reviews that find the same defect class twice (C1365
  guard bypasses, C1349 input-mode checks) get one root-cause fix, not a third
  patch.
- `run-quiet` under `set -o pipefail` (2026-11-20): `run-quiet ... | head -1`
  fails with a broken pipe once `head` exits, so a `&&` chain after it stops
  silently (a C1327 close skipped its commit). Redirect `run-quiet` to a file
  and read its first line instead of piping it into `head`.
- Unrealistic review findings are declined by the supervisor with the reason on
  the card (C1330: a title followed only by thousands of table rules), under
  the realistic-fixtures rule; they do not cost another fix round.
- Dynamic dispatch per key or per frame (2026-11-20, C1383): the window plan's
  `decision-mode-mechanism` accepts one dynamic call per frame or per
  operation, never per row. A review finding about a few new indirect calls on
  a per-key path, within the guard's allowance, is declined with that
  citation. Review requests quote the card's own constraint ("no dynamic call
  in a per-row loop"), not a stricter paraphrase, which codex-3 then enforced.
- Supervisor in the agent cage (Tavis, 2026-11-21): the cage has its own
  `/tmp` and process namespace, so Tavis's tmux server and host processes are
  invisible. The supervisor starts its own server, `tmux -L pere-codex -f
  /dev/null`, session `peregrine`, window `codex`, and exports
  `PERE_SUPERVISOR_TMUX_SOCKET=pere-codex` for `send.sh` and `status.sh`.
  Tavis attaches from the host through the cage session's bound `/tmp`
  (`/cache/tavis/agent-cage/sessions/<id>/tmp/tmux-1000/pere-codex`; the
  `<id>` is in the cage's `bwrap --bind ... /tmp` argument). The server and
  its workers die with the supervisor's session, so have workers commit WIP
  before it ends. `quiet-wait.sh` and `ps` cannot see host processes such as
  ergodis: use pinned instruction counts, not wall-time runs, from the cage.
  `make deploy` does not work in the cage (Tavis): after landing, ask Tavis
  to run it on the host, and list landed-but-undeployed commits in the
  handoff. Watch for other cage gaps and record each one here.
  The cage starts processes with SIGUSR1 blocked and SIGPIPE ignored (both
  survive `exec`); a `pere-runtime` poll test needs SIGUSR1 and fails the
  workspace ledger. Run tests from the cage through a reset wrapper:
  `python3 -c 'import os,signal,sys; signal.pthread_sigmask(signal.SIG_UNBLOCK,[signal.SIGUSR1]); signal.signal(signal.SIGPIPE,signal.SIG_DFL); os.execvp(sys.argv[1],sys.argv[1:])' scripts/test-ledger`
  and tell every worker so in its assignment. Both are inherited: `bwrap`
  arrives with them from the host-side cage launcher, and the supervisor's
  tool shell has SIGUSR1 blocked again. Start the private tmux server through
  the same wrapper (`python3 -c '...' tmux -L pere-codex -f /dev/null
  new-session ...`) so every pane starts clean and the per-command wrapper is
  unnecessary.
  `.git/config` is mounted read-only in the cage: `git branch -D` deletes the
  branch but warns that it cannot drop the branch's config section, which is
  harmless. Avoid commands that must write config (`git config`, setting an
  upstream).
  In the cage, `send.sh` and `status.sh` need
  `PERE_SUPERVISOR_TMUX_SOCKET=pere-codex` and pane IDs (`%0`), not worker
  names; without the socket they try Tavis's default server and fail.
- Renames are not boundary progress (2026-11-21, C1395): a plan that reaches
  "zero references to type X" by renaming X is rejected (C1355's plan: it
  "would merely rename the dependency"). Measure the call sites of the
  forbidden methods instead, lower that count per commit, and finish with
  narrowed visibility plus planted guard cases; the rename becomes its own
  mechanical card after the boundary holds (C1405).
- A guard that catches a laundering attempt is not a budget stop (C1395: a
  `use structure::copy_text as copy_outline_title` re-export failed the
  import guard). Send the design fix (a method on the neutral answer) and
  have the worker fold it into the commit that introduced it.
- Merge cards whose first draft grows (C1374, +10 lines): look at the draft
  before parking. Adapter weight (fn-pointer consts, split flags, forwarding
  methods) gets one bounded rework with a "no production growth" gate; if it
  still grows, park the card with the draft as a branch.
- Plan reviews check the card's own Context against the code: C1374's card
  listed two divergences that were not real (both views already pulse and
  echo) and missed one (outline jumps mark only in documents).
- A worker's "this test case cannot occur" is spot-checked before landing
  (C1385: the overlay passes only the path to the picker, so the location
  override was unobservable; accepted after reading the call).
- Gate exception (Tavis, 2026-11-21, C1386): +0.045% to +0.063% instructions
  from moving paint behind one capability call (code layout plus one indirect
  call per frame), with no production growth and no avoidable cost found by
  two reviews, was accepted.
- Production deltas (2026-11-21, C1387): file-level `git diff --numstat`
  misses code that moves into `#[cfg(test)]`; use `scripts/loc_split.py`
  before calling a gate failed.
- Plan reviews that cut commits (C1386): a trait that only moves two unrelated
  document and source arms behind an interface grows code and does not pay;
  keep only commits that merge duplicated bodies, gate the card at no net
  production growth.
- Kind flags in disguise (C1387): an `Option` that one view fills and the
  other leaves `None`, tested for presence by shared code, is a renamed
  two-variant origin; send it back.
- `c deps ID add` refuses on a STARTED card; record the prerequisite in the
  card text instead.
- Codex renames the tmux window (to a card ID); target panes by ID or the
  window by index (`peregrine:0`), not by name.
- Graph and extension work (Tavis, 2026-11-21): the general minor-mode and
  window-presentation pattern is designed by Claude (C1415), never by a Codex
  worker; Codex does research and measurement only. Graph rendering lives in
  its own crate, loaded dynamically (Wasm preferred if it works), with no
  startup cost and no growth of the default binary, and doubles as the probe
  for fast extension startup generally. All graph and minor-mode code stays
  on a spike branch. Decide nothing big there without Tavis.
- Claude quota (Tavis, 2026-11-21): nights aim at productive safe use of
  Codex quota while preserving Claude's; Codex does reviews, research and
  bookkeeping, and any Claude review uses Opus, not Fable. Stop at the stated
  hour, at 90% of Claude weekly quota, or when Codex weekly quota is gone.
- Context limits: restart a Codex pane whose context passes about 80% before
  its next card or fix round (codex-2 and codex-3 reached 86-87% on
  2026-11-21).
- Pane shells keep `CARGO_TARGET_DIR` (2026-11-22): a relaunched Codex inherits
  the variable from the pane shell, so builds went to the previous card's
  removed worktree and recreated its directory. Relaunch with
  `cd WT && export CARGO_TARGET_DIR=WT/target && codex ...` in one command, and
  check for recreated `worktrees/codex-<n>-c<old>` directories at cleanup.
- Workers sometimes write their results under `* COMMENT grooming` (C1408).
  Move the text under the task heading before committing the card.
- Boundary moves that grow (C1364, +28): new accessors on the moved type plus
  one import line per caller are inherent to the move. Do not send the worker
  hunting for cuts; have it finish to green, split the delta (accessors,
  caller imports, other) and set the card WAITING as a gate exception for
  Tavis, keeping its branch and worktree.
- Staffing (Tavis, 2026-11-25): implementation by Codex (Terra high for bounded
  fixes, Sol medium for larger or design-heavy tasks); every review, plan or
  branch, is a skeptical Opus sub-agent that reads the code itself
  (`claude-briefs/hostile-review.md`), not the codex-3 review worker. Expect
  Codex to cheat (tests that pass on main, claims without evidence) and to
  duplicate code; check both on every branch. C1329 stays parked.
- Mark ring follows Emacs (Tavis, 2026-11-25, C1436): model the buffer mark,
  mark-ring and global-mark-ring on Emacs even where that changes `b` or the
  mark pickers, and remove the duplicate mark code on the way. Changed
  assertions name the Emacs behaviour they now follow.
  Link follows, outline node clicks and isearch jumps keep pushing (as today) an inactive mark at
  their origin through the one push-mark writer (Tavis, 2026-11-25).
- Before sending a fix round that changes established behaviour, rg the window
  plan's "User decisions" for it (2026-11-25: a C1459 fix round asked to make
  the directory root row keyboard-reachable, against
  `decision-directory-root-selection`; withdrawn).
- Session lessons (2026-11-25):
  - The cage does not see the host's newest Nix profile generation: `pere
    --version` inside it can show an older build after Tavis deploys on the
    host. Trust Tavis's "deployed" and his host-side `pere --version`.
  - Codex reliably adds cost to per-key paths (C1437 +0.15%, C1440 +0.13%);
    asking for one attribution round (per-commit guard plus callgrind on one
    case, then "no work on the inactive path") brought both to the noise
    floor. Send that request before any cost question goes to Tavis.
  - Scope drips on Emacs-model cards: after the second scope question on a
    card, grant standing approval for setup-only test changes and doc lines
    that only keep docs true, and ask for one consolidated question for the
    rest.
  - Opus plan reviews regularly find the missing consumers and the wrong
    replay or ordering choice; branch reviews prove tests by reverting. Keep
    both for every Codex card beyond a narrow fix; a resumed reviewer
    (SendMessage) is cheaper for fix-round re-reviews than a fresh one.
  - Never `git commit -a` on main: in-flight card notes from workers sit
    modified in the main checkout.
- Session lessons (2026-11-27):
  - Check the cage before assuming its limits: when PID 1 is `systemd`, the
    supervisor runs on the host and `make deploy` works directly; the private
    `pere-codex` tmux server still dies with the session.
  - A transient `.git/MERGE_RR.lock` failure in a `&&` chain stops the chain
    after the commits it already made; check `git log` and rerun only the
    remaining steps.
  - Resuming the plan reviewer (SendMessage) for the branch review worked
    well three times: it knows the plan and checks each required change.
  - Codex reaches a no-growth gate by adding code beside the old path; when a
    fix round grows, ask for "replace, don't add" with the old path named.
    It met C1480's gate with unrelated equivalent tidy-ups; accept with the
    split recorded in the close note rather than spend a round when quota is
    low.
- No ssh from agents (Tavis, 2026-12-01): workers, reviewers and the supervisor
  never run network git (`fetch`, `pull`, `ls-remote`), and run `cargo deny`
  with `--disable-fetch`, since its advisory-database fetch goes over ssh.
  Assignments and review briefs say so (`PROTOCOL.md` hard limits). The
  2026-12-01 ssh prompt came from a review sub-agent's `git fetch` when switching
  its worktree to a branch tip; worktrees share refs, so no fetch is needed.
- `codex --yolo -m gpt-6.1-sol` alone starts at xhigh effort (2026-12-01); always
  pass `-c model_reasoning_effort=medium` (or `high`) with Sol, and check the
  pane's status line after launch.
- Session lessons (2026-12-01):
  - Tests that read results published by a worker job wait on the loop's
    readiness (`pending()`), not `waiting()`; allocation tests count only a
    steady state (wait for the pool to be idle) and print enough to attribute a
    recurrence (C1491, C1492). A branch that adds a worker job gets both checks
    in review.
  - Copy, motion and other consumers read facts the producer records at its
    decision point; a consumer that re-derives a producer's decision from parse
    facts disagreed in five cases (C1488). Plan reviews ask "who decides this
    today?".
  - When writing an assignment from a previous one with `sed`, check the
    result before sending; a leftover paragraph needed a correction (C1492).
  - `scripts/bench_fast.py` builds its arms in its own cached targets; the
    per-worktree `CARGO_TARGET_DIR` rule does not apply to it.
