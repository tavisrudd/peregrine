#!/usr/bin/env bash
# Paste a message file into a worker's Codex pane and submit it.
# Usage: send.sh PANE_ID MESSAGE_FILE
set -euo pipefail
pane=$1
file=$2
buffer="supervisor-$$"
# Same private-server switch as status.sh (supervisor running in the agent cage).
tmux_cmd=(tmux)
if [[ -n "${PERE_SUPERVISOR_TMUX_SOCKET:-}" ]]; then
  tmux_cmd+=(-L "$PERE_SUPERVISOR_TMUX_SOCKET" -f /dev/null)
fi
"${tmux_cmd[@]}" load-buffer -b "$buffer" "$file"
"${tmux_cmd[@]}" paste-buffer -d -p -b "$buffer" -t "$pane"
sleep 0.5
"${tmux_cmd[@]}" send-keys -t "$pane" Enter
