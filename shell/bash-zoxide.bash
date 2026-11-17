# Source this file after zoxide init to replace zi and bind Bash Alt-z.
# shellcheck source=shell/pick-common.bash
source "$(dirname -- "${BASH_SOURCE[0]}")/pick-common.bash"

zi() {
    local -a directories=()
    _pere_pick_results zoxide directories "$*" || return $?
    (( ${#directories[@]} == 1 )) || return 2
    builtin cd -- "${directories[0]}" || return $?
}

# M-z jumps through the shared three-step Readline macro (helper keys
# C-x C-z p / a / r), so the prompt redraws in the new directory and the
# pending line comes back; a cancelled pick leaves the line alone.
_pere_zoxide_pick() {
    _pere_readline_cd_begin '\C-x\C-z'
    local status target=
    _pere_pick_begin
    if _pere_pick_results zoxide _pere_zoxide_dirs ""; then status=0; else status=$?; fi
    _pere_pick_end
    if (( status == 0 && ${#_pere_zoxide_dirs[@]} == 1 )) && [[ -d ${_pere_zoxide_dirs[0]} ]]; then
        target=${_pere_zoxide_dirs[0]}
    fi
    unset _pere_zoxide_dirs
    _pere_readline_cd_finish "$target"
}

# Bind KEYSEQ (a Readline key sequence such as '\ez') to the jump.
_pere_zoxide_bind() {
    _pere_readline_cd_bind '\C-x\C-z' "$1" _pere_zoxide_pick
}

if [[ $- == *i* ]]; then
    _pere_zoxide_bind '\ez'
fi
