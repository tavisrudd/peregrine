# Source this file for viewing sessions that hand their result back to Bash
# (pere --result-file; README "Session results"):
#   pere_session [ARGS...]  run a session and decode its result into
#                           PERE_SESSION_INTENT, PERE_SESSION_CWD,
#                           PERE_SESSION_SELECTIONS and PERE_SESSION_KINDS
#   pere_browse [ARGS...]   run a session; change directory on a cd exit (Q,
#                           M-q) and print the selections, one per line
#   pere_session_dir [ARGS...]  print the session's directory
# and a Readline key (default M-o; set PERE_SESSION_KEY before sourcing, or to
# an empty string for none) that runs a session from the command line: a cd
# exit changes directory with a fresh prompt, and the selections are inserted
# at the cursor, quoted, relative to the (new) directory.
# PERE_SESSION_COMMAND may name a built pere executable.

# shellcheck source=shell/pick-common.bash
source "$(dirname -- "${BASH_SOURCE[0]}")/pick-common.bash"

# Browse: change directory when the session asked for it, then print the
# selections (locations as path:line:column), shell-quoted, one per line.
pere_browse() {
    pere_session "$@" || return $?
    [[ $PERE_SESSION_INTENT == cancel ]] && return 0
    if [[ $PERE_SESSION_INTENT == cd && -d $PERE_SESSION_CWD ]]; then
        builtin cd -- "$PERE_SESSION_CWD" || return $?
    fi
    (( ${#PERE_SESSION_SELECTIONS[@]} == 0 )) || printf '%q\n' "${PERE_SESSION_SELECTIONS[@]}"
}

# Print the directory the session ended in (nothing after a cancel).
pere_session_dir() {
    pere_session "$@" || return $?
    [[ $PERE_SESSION_INTENT != cancel && -n $PERE_SESSION_CWD ]] || return 1
    printf '%s\n' "$PERE_SESSION_CWD"
}

# The key's bind -x step: run a full-screen session, stage a cd for a cd
# exit, and insert the selections at the cursor, relative to the directory
# the shell will be in.
_pere_session_key() {
    _pere_readline_cd_begin '\C-x\C-o'
    local target='' root=$PWD
    if pere_session && [[ $PERE_SESSION_INTENT != cancel ]]; then
        if [[ $PERE_SESSION_INTENT == cd && -d $PERE_SESSION_CWD && $PERE_SESSION_CWD != "$PWD" ]]; then
            target=$PERE_SESSION_CWD
            root=$target
        fi
        (( ${#PERE_SESSION_SELECTIONS[@]} == 0 )) || _pere_session_insert "$root"
    fi
    _pere_readline_cd_finish "$target"
}

# Splice the selections into the pending line at its cursor, relative to
# ROOT. Readline offsets count bytes, so the slicing runs in the C locale,
# here and not around the viewer.
_pere_session_insert() {
    local LC_ALL=C before=${_PERE_CD_LINE:0:_PERE_CD_POINT} after=${_PERE_CD_LINE:_PERE_CD_POINT}
    [[ -z $before || $before == *[[:blank:]] ]] || before+=' '
    if _pere_completion_splice "$before" "$after" '' '' '' '' "$1" PERE_SESSION_SELECTIONS; then
        _PERE_CD_LINE=$READLINE_LINE
        _PERE_CD_POINT=$READLINE_POINT
    fi
}

# Bind KEYSEQ (a Readline key sequence such as '\eo') to the session key.
_pere_session_bind() {
    _pere_readline_cd_bind '\C-x\C-o' "$1" _pere_session_key
}

_pere_session_default_key='\eo'
if [[ $- == *i* && -n ${PERE_SESSION_KEY-$_pere_session_default_key} ]]; then
    _pere_session_bind "${PERE_SESSION_KEY-$_pere_session_default_key}"
fi
unset _pere_session_default_key
