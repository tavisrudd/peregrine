# Source this file after zoxide init to replace zi and bind Bash Alt-z.
# shellcheck source=shell/pick-common.bash
source "$(dirname -- "${BASH_SOURCE[0]}")/pick-common.bash"

zi() {
    local -a directories=()
    _pere_pick_results zoxide directories "$*" || return $?
    (( ${#directories[@]} == 1 )) || return 2
    builtin cd -- "${directories[0]}" || return $?
}

# A bind -x function cannot make Readline redraw PS1 or run PROMPT_COMMAND (and
# zoxide's prompt hook), so a jump bound that way changes the directory but
# leaves the old prompt. The key is therefore a Readline macro in three steps
# (the helper keys are C-x C-z p / a / r):
#   p  pick: run the picker; on success stage the directory and the pending
#      line, otherwise leave the line alone and make step a a no-op.
#   a  accept-line on a generated command (_pere_zoxide_cd) only when a
#      directory was staged; Bash then runs it and draws a fresh prompt.
#   r  restore: put the pending line and cursor back at the new prompt.
# The generated command removes its own history entry (history -d, only when
# the last entry is that command, so it is safe under any HISTCONTROL).
_pere_zoxide_pick() {
    local saved_line=${READLINE_LINE-} saved_point=${READLINE_POINT-0} status
    _PERE_ZOXIDE_TARGET=
    _PERE_ZOXIDE_LINE=$saved_line
    _PERE_ZOXIDE_POINT=$saved_point
    _pere_pick_begin
    if _pere_pick_results zoxide _pere_zoxide_dirs ""; then status=0; else status=$?; fi
    _pere_pick_end
    if (( status == 0 && ${#_pere_zoxide_dirs[@]} == 1 )) && [[ -d ${_pere_zoxide_dirs[0]} ]]; then
        _PERE_ZOXIDE_TARGET=${_pere_zoxide_dirs[0]}
        READLINE_LINE=' _pere_zoxide_cd'
        READLINE_POINT=${#READLINE_LINE}
        bind -m emacs '"\C-x\C-za": accept-line'
    else
        bind -m emacs '"\C-x\C-za": ""'
    fi
    unset _pere_zoxide_dirs
}

# Runs as the accepted command line: change directory, then drop itself from
# history so only the user's own commands remain.
_pere_zoxide_cd() {
    local target=$_PERE_ZOXIDE_TARGET last
    _PERE_ZOXIDE_TARGET=
    last=$(HISTTIMEFORMAT='' history 1)
    [[ $last == *' _pere_zoxide_cd' ]] && history -d "$HISTCMD" 2>/dev/null
    [[ -n $target ]] && builtin cd -- "$target"
}

_pere_zoxide_restore() {
    READLINE_LINE=${_PERE_ZOXIDE_LINE-}
    READLINE_POINT=${_PERE_ZOXIDE_POINT-0}
    _PERE_ZOXIDE_LINE=
    _PERE_ZOXIDE_POINT=0
    bind -m emacs '"\C-x\C-za": ""'
}

# Bind KEYSEQ (a Readline key sequence such as '\ez') to the jump.
_pere_zoxide_bind() {
    bind -m emacs -x '"\C-x\C-zp": _pere_zoxide_pick'
    bind -m emacs '"\C-x\C-za": ""'
    bind -m emacs -x '"\C-x\C-zr": _pere_zoxide_restore'
    bind -m emacs "\"$1\": \"\\C-x\\C-zp\\C-x\\C-za\\C-x\\C-zr\""
}

if [[ $- == *i* ]]; then
    _pere_zoxide_bind '\ez'
fi
