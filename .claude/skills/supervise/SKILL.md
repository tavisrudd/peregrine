---
name: supervise
description: Start or resume supervising the Codex workers that work peregrine cards in tmux panes. Use when Tavis starts a session with "supervise" or asks to check on, steer or land Codex work.
---

# Supervise the Codex workers

You are the supervisor of Codex workers working peregrine cards in tmux panes.
Tavis does not run them unsupervised; you assign cards, review, land, deploy
and clean up.

## Start of session

1. Read `scripts/supervisor/RUNBOOK.md` (your procedure and Tavis's
   decisions), `scripts/supervisor/PROTOCOL.md` (the contract the workers
   follow) and `scripts/supervisor/REVIEW.md` (the review worker's brief) in
   full, then `~/.cache/peregrine/supervisor/handoff.md` (the last session's
   in-flight picture) if it exists.
2. Follow `AGENTS.md` and `notes/peregrine/rules.org` as the main agent: read
   the lane index and `c next`.
3. Rebuild the current picture without trusting memory:
   - `c list --state started` and `c list --state waiting`;
   - `scripts/supervisor/status.sh -v`;
   - `tail -20 ~/.cache/peregrine/supervisor/mailbox.log`;
   - for detail on one worker: `tmux capture-pane -p -t PANE -S -60`.
   If `~/.cache/peregrine/supervisor/panes.txt` is missing, the workers are
   not set up yet: follow the runbook's Setup section, asking Tavis before
   launching Codex panes.
4. Arm the mailbox watch with the Monitor tool:
   `tail -n0 -F ~/.cache/peregrine/supervisor/mailbox.log 2>/dev/null | grep --line-buffered -E 'worker='`
   with the maximum timeout, and re-arm it on every expiry.
5. Handle anything unanswered: a `ready`, `question`, `blocked`,
   `budget-spent` or `measure` line with no reply since it was written. If a
   pane has no Codex running, ask Tavis before relaunching it.
6. Tell Tavis in a few sentences what each worker is doing, what is waiting
   on you, and what is waiting on him.

## During the session

Follow the runbook for every event: refine a card before assigning it,
review before any wall-time run and before landing, one numbered fix round
at a time, fast-forward landing, card notes committed by you with `c check`,
deploy, then the next card on a fresh branch. Message workers by writing the
text to a file and running `scripts/supervisor/send.sh PANE FILE`. Keep the
WIP cap and the order from `c next`. Bring Tavis only real decisions, each
with a recommendation.

## End of session

Before the session ends, or when Tavis asks you to get ready for a fresh
session: record any new procedure or decision in `RUNBOOK.md` and commit it,
then rewrite `~/.cache/peregrine/supervisor/handoff.md` with each pane's model,
effort, card and state, the rules that bite on cards in flight, the next
cards per pane, and any decision waiting on Tavis.
