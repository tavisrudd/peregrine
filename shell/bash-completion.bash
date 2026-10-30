# Source this file to bind Alt-/ to direct Bash completion through pere pick.
# PERE_PICK_COMMAND may name a built pere executable. No tmux integration is used.
# Directory/command/flag completion delegates to fzf_bash_completion when present.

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

_pere_completion_splice() {
    local LC_ALL=C before=$1 after=$2 cur=$3 prefix=$4 path_root=$5 brace_prefix=${6-} cwd_root=${7-}
    local array_name=${8:-PERE_PICK_FILES}
    local -n selected_paths=$array_name
    local words='' path word suffix lookup_prefix=$path_root home_root=${HOME-}
    while [[ "$home_root" != / && "$home_root" == */ ]]; do
        home_root=${home_root%/}
    done
    # This only prepares the prefix comparison. Accepted array paths retain
    # their exact spelling, including parent components and repeated slashes.
    while [[ "$lookup_prefix" != / && "$lookup_prefix" == */ ]]; do
        lookup_prefix=${lookup_prefix%/}
    done
    [[ -z "$lookup_prefix" || "$lookup_prefix" == / ]] || lookup_prefix+='/'
    while [[ "$cwd_root" != / && "$cwd_root" == */ ]]; do
        cwd_root=${cwd_root%/}
    done
    for path in "${selected_paths[@]}"; do
        if [[ -n "$brace_prefix" ]]; then
            if [[ "$path" == "${lookup_prefix%/}" ]]; then
                suffix='.'
            elif [[ "$path" == "$lookup_prefix"* ]]; then
                suffix=${path#"$lookup_prefix"}
            else
                # A common brace prefix cannot represent an unrelated path.
                return 1
            fi
            printf -v word '%q' "$suffix"
        elif [[ -n "$cwd_root" &&
              ( "$path" == "$cwd_root" || "$path" == "${cwd_root%/}/"* ) ]]; then
            if [[ "$path" == "$cwd_root" ]]; then
                word='.'
            else
                suffix=${path#"${cwd_root%/}/"}
                [[ "$suffix" != -* ]] || suffix="./$suffix"
                printf -v word '%q' "$suffix"
            fi
        elif [[ -n "$home_root" &&
              ( "$path" == "$home_root" || "$path" == "${home_root%/}/"* ) ]]; then
            suffix=${path#"$home_root"}
            suffix=${suffix#/}
            if [[ -n "$suffix" ]]; then
                printf -v word '%q' "$suffix"
                # Readline receives shell source; tilde expands when it executes.
                # shellcheck disable=SC2088
                word="~/$word"
            else
                # Keep the tilde literal until Readline executes the line.
                # shellcheck disable=SC2088
                word='~/'
            fi
        elif [[ -n "$lookup_prefix" && "$path" == "$lookup_prefix"* ]]; then
            suffix=${path#"$lookup_prefix"}
            [[ -n "$prefix" || "$suffix" != -* ]] || suffix="./$suffix"
            printf -v word '%q' "$suffix"
            word="$prefix$word"
        else
            printf -v word '%q' "$path"
        fi
        if [[ -n "$brace_prefix" ]]; then
            words+="${words:+,}$word"
        else
            words+="${words:+ }$word"
        fi
    done
    [[ -n "$words" ]] || return 1
    before=${before%"$cur"}
    # At a cursor in the middle of a word, preserve its right-hand text as a
    # separate word rather than concatenate it onto the accepted filename.
    if [[ -n "$brace_prefix" ]]; then
        words="$brace_prefix$words"
    else
        [[ -z "$after" || "$after" == [[:blank:]]* ]] || words+=' '
    fi
    READLINE_LINE="$before$words$after"
    READLINE_POINT=$(( ${#before} + ${#words} ))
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
    case "$cmd" in
        cd|pushd|rmdir|mkdir|z) _pere_completion_fallback; return ;;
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
    # Match fzfx's terminal handoff around the picker. Readline redraws its
    # prompt and editable line when the callback returns.
    _pere_pick_clear_display
    # The array is populated by the nameref in _pere_pick_results.
    # shellcheck disable=SC2034
    local -a tokens=()
    local args=(--height=auto "$directory" --query "$query" --resume "$directory/$query")
    if _pere_pick_results locations tokens "${args[@]}"; then
        if [[ -n "$brace_prefix" ]]; then
            _pere_completion_splice "$brace_before" "$_pere_after" "$brace_cur" '' "$path_root" "$brace_prefix" "$invocation_cwd" tokens
        else
            _pere_completion_splice "$_pere_before" "$_pere_after" "$_pere_cur" "$prefix" "$path_root" '' "$invocation_cwd" tokens
        fi
    fi
    _pere_pick_clear_display
}

if [[ $- == *i* ]]; then
    bind -m emacs -x '"\e/": _pere_smart_completion'
fi
