#!/usr/bin/env bash
# Experimental: close out and remove a supervised worker worktree after its
# code commits and card closeout commit have already landed on main.
#
# Usage:
#   scripts/supervisor/land-worktree.sh <CARD_NUM> <WORKTREE_PATH> <BRANCH> <CODE_SHA> <DONE_SHA>
#
# Example:
#   scripts/supervisor/land-worktree.sh 1376 /cache/tavis/peregrine/worktrees/codex-1-c1376 codex/codex-1/C1376 335afc3e9 0f142e442
#
# Status: experimental (2026-11-23); verify arguments before running and polish
# as edge cases appear.
set -euo pipefail

if [[ $# -ne 5 ]]; then
  echo "Usage: $0 <CARD_NUM> <WORKTREE_PATH> <BRANCH> <CODE_SHA> <DONE_SHA>" >&2
  exit 2
fi

card=$1
worktree=$2
branch=$3
code_sha=$4
done_sha=$5
repo=${PERE_REPO:-$HOME/src/peregrine}

if [[ ! -d $worktree ]]; then
  echo "worktree not found: $worktree" >&2
  exit 1
fi

if [[ -n $(git -C "$worktree" status --porcelain) ]]; then
  echo "refusing to remove dirty worktree: $worktree" >&2
  git -C "$worktree" status --short >&2
  exit 1
fi

# Detach the worktree before updating the branch ref so git branch -f succeeds.
git -C "$worktree" switch --detach main
git -C "$repo" branch -f "$branch" main

c --root "$repo" worktree complete "$card" --commit "$code_sha"
c --root "$repo" worktree integrate "$card" --commit "$done_sha"

git -C "$repo" worktree remove "$worktree"
# Inside agent-cage, .git/config is read-only so git branch -D may warn after
# deleting the branch ref; verify the ref is actually gone.
git -C "$repo" branch -D "$branch" || true
if git -C "$repo" show-ref --verify --quiet "refs/heads/$branch"; then
  echo "branch still exists after delete attempt: $branch" >&2
  exit 1
fi

scratch="$repo/notes/C${card}/scratch.org"
if [[ -f $scratch ]]; then
  rm -f "$scratch"
fi

echo "Landed and cleaned up C${card} (code=${code_sha}, done=${done_sha}, removed ${worktree})."
