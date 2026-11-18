# Source this file to bind Alt-/ to direct Bash completion through pere pick.
# PERE_PICK_COMMAND may name a built pere executable. No tmux integration is used.
# Arguments of directory commands (cd, pushd, rmdir, mkdir, z) open a viewer
# session instead, which inserts its selections. Command and flag completion
# delegates to fzf_bash_completion when present.

# shellcheck source=shell/pick-common.bash
source "$(dirname -- "${BASH_SOURCE[0]}")/pick-common.bash"

# Explicit path-array action. Content locations become their containing files;
# directories pass through with exact path bytes, order and duplicates.
pere_pick_files() {
    _pere_pick_results paths PERE_PICK_FILES "$@"
}

_pere_completion_fallback() {
    if declare -F fzf_bash_completion >/dev/null; then
        fzf_bash_completion
    fi
}

# Readline offsets count bytes; Bash substring operations follow LC_CTYPE.
# Keep byte slicing local to these helpers, leaving the picker's locale intact.
_pere_completion_context() {
    local LC_ALL=C
    _pere_before=${READLINE_LINE:0:READLINE_POINT}
    _pere_after=${READLINE_LINE:READLINE_POINT}
    _pere_cur=${_pere_before##*[[:blank:]]}
}

_pere_smart_completion() {
    local _pere_before _pere_after _pere_cur
    _pere_completion_context
    local stripped=${_pere_before#"${_pere_before%%[![:space:]]*}"}
    local cmd=${stripped%%[[:space:]]*}
    # The first slice deliberately leaves shell operators, existing quotes and
    # escapes to the established completion engine rather than parse Bash.
    if [[ -z "$stripped" || ! "$stripped" =~ [[:space:]] || "$_pere_cur" == -* ]]; then
        _pere_completion_fallback
        return
    fi
    # Directory commands browse in a viewer session rather than pick.
    local session=''
    case "$cmd" in
        cd|pushd|rmdir|mkdir|z) session=1 ;;
    esac
    local brace_prefix='' brace_before='' brace_cur='' guard_after=$_pere_after
    if [[ "$_pere_cur" =~ ^([^{}]*)\{([^{}]*)$ && "$_pere_after" == *'}'* ]]; then
        local brace_path=${BASH_REMATCH[1]} brace_items=${BASH_REMATCH[2]} brace_part
        if [[ ( -z "$brace_path" || "$brace_path" == */ ) && "$brace_items" == *,* ]]; then
            if [[ "$brace_path$brace_items" == *[\'\"\\\$\`\;\&\|\<\>\(\)]* ]]; then
                _pere_completion_fallback
                return
            fi
            brace_part=${brace_items##*,}
            if [[ "$brace_part" == */* ]]; then
                _pere_completion_fallback
                return
            fi
            brace_prefix=${_pere_cur%"$brace_part"}
            brace_before=$_pere_before
            brace_cur=$_pere_cur
            _pere_before="${_pere_before%"$_pere_cur"}$brace_path$brace_part"
            _pere_cur="$brace_path$brace_part"
            guard_after=${_pere_after#*\}}
        fi
    fi
    local before_word=${_pere_before%"$_pere_cur"}
    if [[ "$before_word$guard_after" == *[\'\"\\\$\`\;\&\|\<\>\(\)\#\~\*\?\{\}]* ]]; then
        _pere_completion_fallback
        return
    fi
    local query=$_pere_cur directory='' prefix='' path_root env_name env_rest env_value invocation_cwd
    local seed_path anchor consumed component candidate quoted_dir
    invocation_cwd=$(builtin pwd -P) || return
    path_root=$invocation_cwd
    if [[ "$_pere_cur" =~ ^\$\{([A-Za-z_][A-Za-z0-9_]*)\}(/.*)?$ ]]; then
        env_name=${BASH_REMATCH[1]}
        env_rest=${BASH_REMATCH[2]}
        prefix="\${$env_name}"
    elif [[ "$_pere_cur" =~ ^\$([A-Za-z_][A-Za-z0-9_]*)(/.*)?$ ]]; then
        env_name=${BASH_REMATCH[1]}
        env_rest=${BASH_REMATCH[2]}
        prefix="\$$env_name"
    elif [[ "$_pere_cur" == *[\'\"\\\$\`\;\&\|\<\>\(\)]* ]]; then
        _pere_completion_fallback
        return
    fi
    if [[ -n "$prefix" ]]; then
        if [[ "$env_rest" == *[\'\"\\\$\`\;\&\|\<\>\(\)\#\~\*\?\{\}]* ]]; then
            _pere_completion_fallback
            return
        fi
        if [[ -z "$env_rest" ]]; then
            _pere_completion_fallback
            return
        fi
        env_value=${!env_name-}
        if [[ "$env_value" != /* || ! -d "$env_value" ]]; then
            _pere_completion_fallback
            return
        fi
        anchor=$env_value
        seed_path=${env_rest#/}
        # Keep the variable expansion as shell source and quote any admitted
        # path components that follow it.
        prefix="\"$prefix\"/"
    elif [[ "$_pere_cur" == */* ]]; then
        if [[ "$_pere_cur" == \~/* ]]; then
            [[ "${HOME-}" == /* ]] || { _pere_completion_fallback; return; }
            [[ -d "$HOME" ]] || { _pere_completion_fallback; return; }
            anchor=$HOME
            seed_path=${_pere_cur:2}
            # Keep the tilde expandable in the resulting Readline word.
            # shellcheck disable=SC2088
            prefix='~/'
        else
            if [[ "$_pere_cur" == /* ]]; then
                anchor=/
                seed_path=${_pere_cur#/}
                prefix=/
            else
                anchor=$path_root
                seed_path=$_pere_cur
            fi
        fi
    elif [[ -n "$prefix" ]]; then
        # An environment expression without a slash is not a path seed.
        _pere_completion_fallback
        return
    else
        anchor=$path_root
        seed_path=$_pere_cur
    fi
    # A brace list has one shared base. It is usable only when that exact
    # base exists; do not admit a shorter prefix and change its meaning.
    if [[ -n "$brace_prefix" ]]; then
        local brace_base
        if [[ -z "$brace_path" ]]; then
            brace_base=$path_root
        elif [[ "$brace_path" == \~/* ]]; then
            [[ "${HOME-}" == /* ]] || return
            brace_base="$HOME/${brace_path:2}"
        elif [[ "$brace_path" == /* ]]; then
            brace_base=$brace_path
        else
            brace_base="$path_root/$brace_path"
        fi
        [[ -d "$brace_base" ]] || return
        directory=$(CDPATH='' builtin cd -- "$brace_base" && builtin pwd -P) || return
        path_root=$directory
        query=${_pere_cur##*/}
    else
        # Consume the longest existing directory prefix. Any unresolved
        # suffix remains byte-for-byte the query, including its final slash.
        consumed=''
        while [[ "$seed_path" == */* ]]; do
            component=${seed_path%%/*}
            if [[ "$anchor" == / ]]; then candidate=/; else candidate="$anchor/"; fi
            candidate+="$consumed$component"
            [[ -d "$candidate" ]] || break
            consumed+="$component/"
            seed_path=${seed_path#*/}
        done
        query=$seed_path
        directory=$anchor
        if [[ -n "$consumed" ]]; then
            if [[ "$anchor" == / ]]; then directory=/; else directory="$anchor/"; fi
            directory+="$consumed"
            directory=${directory%/}
            printf -v quoted_dir '%q' "$consumed"
            prefix+="$quoted_dir"
        fi
        directory=$(CDPATH='' builtin cd -- "$directory" && builtin pwd -P) || return
        path_root=$directory
    fi
    # Bare words search the invoking directory; path words search their directory.
    # The separate array action retains pere pick's ordinary project-root default.
    # Match fzfx's terminal handoff around the inline picker (the full-screen
    # session needs none). Readline redraws its prompt and editable line when
    # the callback returns.
    # The array is populated by the nameref in _pere_pick_results.
    # shellcheck disable=SC2034
    local -a tokens=()
    local accepted=''
    if [[ -n $session ]]; then
        # A session on the seed directory with the rest of the word as its
        # listing query (one word, so a leading - is never a flag). It
        # inserts the selections, or the focused row when nothing is
        # selected; never its directory, whatever the exit.
        local -a args=()
        [[ -z $query ]] || args=("--search=$query")
        if PERE_SESSION_COMMAND=${PERE_SESSION_COMMAND:-${PERE_PICK_COMMAND:-pere}} \
            pere_session "${args[@]}" -- "$directory" && [[ $PERE_SESSION_INTENT != cancel ]]; then
            tokens=("${PERE_SESSION_SELECTIONS[@]}")
            (( ${#tokens[@]} == 0 )) || accepted=1
        fi
    else
        _pere_pick_begin
        _pere_pick_results locations tokens --height=auto "$directory" \
            --query "$query" --resume "$directory/$query" && accepted=1
        _pere_pick_end
    fi
    if [[ -n $accepted ]]; then
        if [[ -n "$brace_prefix" ]]; then
            _pere_completion_splice "$brace_before" "$_pere_after" "$brace_cur" '' "$path_root" "$brace_prefix" "$invocation_cwd" tokens
        else
            _pere_completion_splice "$_pere_before" "$_pere_after" "$_pere_cur" "$prefix" "$path_root" '' "$invocation_cwd" tokens
        fi
    fi
}

if [[ $- == *i* ]]; then
    bind -m emacs -x '"\e/": _pere_smart_completion'
fi
