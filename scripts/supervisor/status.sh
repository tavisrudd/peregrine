#!/usr/bin/env bash
# Worker status, terse by default: one line per worker plus one summary line.
# Usage: status.sh [-v]   (-v adds the last action and recent activity)
set -uo pipefail
run=$HOME/.cache/peregrine/supervisor
repo=$HOME/src/peregrine
verbose=${1:-}
mailbox=$run/mailbox.log
panes=${PERE_SUPERVISOR_PANES:-$run/panes.txt}
tmux_cmd=(tmux)
if [[ -n ${PERE_SUPERVISOR_TMUX_SOCKET:-} ]]; then
  tmux_cmd+=(-L "$PERE_SUPERVISOR_TMUX_SOCKET" -f /dev/null)
fi

[[ -r $panes ]] || { echo "no $panes"; exit 1; }

for entry in $(tr ' ' '\n' < "$panes"); do
  worker=${entry%%=*}
  pane=${entry#*=}
  if ! "${tmux_cmd[@]}" list-panes -a -F '#{pane_id}' 2>/dev/null | grep -qxF "$pane"; then
    echo "$worker MISSING-PANE"
    continue
  fi
  pane_pid=$("${tmux_cmd[@]}" display -p -t "$pane" '#{pane_pid}')
  screen=$("${tmux_cmd[@]}" capture-pane -p -t "$pane" -S -60)
  # Codex shows "Working (" or a background-terminal wait while busy; its
  # input prompt is always visible, so the prompt alone means nothing.
  if grep -qE 'Working \(|Waiting for background terminal|esc to interrupt' <<<"$(tail -8 <<<"$screen")"; then
    state=BUSY
  elif ! pstree -p "$pane_pid" | grep -q 'codex('; then
    state=NO-CODEX
  else
    state=IDLE
  fi
  branch=""
  wt=$HOME/.cache/peregrine/worktrees/$worker
  if [[ -d $wt ]]; then
    ahead=$(git -C "$wt" rev-list --count main..HEAD 2>/dev/null)
    behind=$(git -C "$wt" rev-list --count HEAD..main 2>/dev/null)
    dirty=$(git -C "$wt" status --porcelain 2>/dev/null | wc -l)
    branch=" $(git -C "$wt" branch --show-current 2>/dev/null) +$ahead/-$behind dirty:$dirty"
  fi
  line=$(grep "worker=$worker " "$mailbox" 2>/dev/null | tail -1)
  mail=""
  if [[ -n $line ]]; then
    mail=" last=$(grep -oE 'card=C[0-9]+' <<<"$line")/$(grep -oE 'state=[a-z-]+' <<<"$line" | cut -d= -f2)@$(cut -c12-16 <<<"$line")"
  fi
  echo "$worker $state$branch$mail"
  if [[ $verbose == -v ]]; then
    grep -E '^• ' <<<"$screen" | grep -vE 'Working|Waiting' | tail -1 | cut -c1-110 | sed 's/^/  /'
    grep -E '^(• |  └ )' <<<"$screen" | tail -4 | cut -c1-110 | sed 's/^/    /'
  fi
done

notes=$(git -C "$repo" status --porcelain -- notes | awk '{print $2}' | cut -d/ -f2 | sort -u | tr '\n' ' ')
build=$(pgrep -fa 'guarded-cargo' | grep -v pgrep | wc -l)
echo "notes-dirty: ${notes:-none} · builds: $build · load $(cut -d' ' -f1 /proc/loadavg) · top $(ps -eo pcpu,comm --sort=-pcpu | sed -n 2,3p | awk '{printf "%s:%s ", $2, int($1)}')"
if [[ -s $run/baselines.txt ]]; then
  echo "known-baselines:"
  sed 's/^/  /' "$run/baselines.txt"
fi
