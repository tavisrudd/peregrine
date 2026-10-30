# Source this file after zoxide init to replace zi and bind Bash Alt-z.
# shellcheck source=shell/pick-common.bash
source "$(dirname -- "${BASH_SOURCE[0]}")/pick-common.bash"

zi() {
    local -a directories=()
    _pere_pick_results directory directories --single --zoxide --query "$*" || return $?
    (( ${#directories[@]} == 1 )) || return 2
    builtin cd -- "${directories[0]}" || return $?
}

_pere_zoxide_jump() {
    local saved_line=${READLINE_LINE-} saved_point=${READLINE_POINT-0} status
    _pere_pick_clear_display
    if zi ""; then status=0; else status=$?; fi
    READLINE_LINE=$saved_line
    READLINE_POINT=$saved_point
    _pere_pick_clear_display
    return "$status"
}

if [[ $- == *i* ]]; then
    bind -m emacs -x '"\ez": _pere_zoxide_jump'
fi
