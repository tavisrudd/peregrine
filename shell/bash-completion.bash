# Source this file to bind Alt-/ to direct Bash completion through ov pick.
# OV_PICK_COMMAND may name a built ov executable. No tmux integration is used.
# Directory/command/flag completion delegates to fzf_bash_completion when present.

_OV_PICK_SHELL_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)

# Explicit path-array action. Content locations become their containing files;
# directories pass through with exact path bytes, order and duplicates.
ov_pick_files() {
    OV_PICK_FILES=()
    local scratch status
    scratch=$(umask 077; mktemp -d "${TMPDIR:-/tmp}/ov-pick.XXXXXXXX") || return 2
    if ! (umask 077; : > "$scratch/results"; : > "$scratch/arguments"); then
        command rm -rf -- "$scratch"
        return 2
    fi
    if command "${OV_PICK_COMMAND:-ov}" pick --format jsonl --types file,directory,location "$@" > "$scratch/results"; then
        if "${OV_PICK_PYTHON:-python3}" "$_OV_PICK_SHELL_DIR/pick-files.py" \
            < "$scratch/results" > "$scratch/arguments"; then
            if mapfile -d '' -t OV_PICK_FILES < "$scratch/arguments"; then
                status=0
            else
                status=2
            fi
        else
            status=2
        fi
    else
        status=$?
    fi
    command rm -rf -- "$scratch"
    (( status == 0 )) || OV_PICK_FILES=()
    return "$status"
}

_ov_completion_fallback() {
    if declare -F fzf_bash_completion >/dev/null; then
        fzf_bash_completion
    fi
}

# Readline offsets count bytes; Bash substring operations follow LC_CTYPE.
# Keep byte slicing local to these helpers, leaving the picker's locale intact.
_ov_completion_context() {
    local LC_ALL=C
    _ov_before=${READLINE_LINE:0:READLINE_POINT}
    _ov_after=${READLINE_LINE:READLINE_POINT}
    _ov_cur=${_ov_before##*[[:blank:]]}
}

_ov_completion_splice() {
    local LC_ALL=C before=$1 after=$2 cur=$3 prefix=$4 path_root=$5 brace_prefix=${6-}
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
    for path in "${OV_PICK_FILES[@]}"; do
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
        elif [[ -n "$home_root" && -d "$path" &&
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

_ov_smart_completion() {
    local _ov_before _ov_after _ov_cur
    _ov_completion_context
    local stripped=${_ov_before#"${_ov_before%%[![:space:]]*}"}
    local cmd=${stripped%%[[:space:]]*}
    # The first slice deliberately leaves shell operators, existing quotes and
    # escapes to the established completion engine rather than parse Bash.
    if [[ -z "$stripped" || ! "$stripped" =~ [[:space:]] || "$_ov_cur" == -* ]]; then
        _ov_completion_fallback
        return
    fi
    case "$cmd" in
        cd|pushd|rmdir|mkdir|z) _ov_completion_fallback; return ;;
    esac
    local brace_prefix='' brace_before='' brace_cur='' guard_after=$_ov_after
    if [[ "$_ov_cur" =~ ^([^{}]*)\{([^{}]*)$ && "$_ov_after" == *'}'* ]]; then
        local brace_path=${BASH_REMATCH[1]} brace_items=${BASH_REMATCH[2]} brace_part
        if [[ ( -z "$brace_path" || "$brace_path" == */ ) && "$brace_items" == *,* ]]; then
            if [[ "$brace_path$brace_items" == *[\'\"\\\$\`\;\&\|\<\>\(\)]* ]]; then
                _ov_completion_fallback
                return
            fi
            brace_part=${brace_items##*,}
            if [[ "$brace_part" == */* ]]; then
                _ov_completion_fallback
                return
            fi
            brace_prefix=${_ov_cur%"$brace_part"}
            brace_before=$_ov_before
            brace_cur=$_ov_cur
            _ov_before="${_ov_before%"$_ov_cur"}$brace_path$brace_part"
            _ov_cur="$brace_path$brace_part"
            guard_after=${_ov_after#*\}}
        fi
    fi
    local before_word=${_ov_before%"$_ov_cur"}
    if [[ "$before_word$guard_after" == *[\'\"\\\$\`\;\&\|\<\>\(\)\#\~\*\?\{\}]* ]]; then
        _ov_completion_fallback
        return
    fi
    local query=$_ov_cur directory='' prefix='' path_root=$PWD env_name env_rest env_value rest dir_part quoted_dir
    if [[ "$_ov_cur" =~ ^\$\{([A-Za-z_][A-Za-z0-9_]*)\}(/.*)?$ ]]; then
        env_name=${BASH_REMATCH[1]}
        env_rest=${BASH_REMATCH[2]}
        prefix="\${$env_name}"
    elif [[ "$_ov_cur" =~ ^\$([A-Za-z_][A-Za-z0-9_]*)(/.*)?$ ]]; then
        env_name=${BASH_REMATCH[1]}
        env_rest=${BASH_REMATCH[2]}
        prefix="\$$env_name"
    elif [[ "$_ov_cur" == *[\'\"\\\$\`\;\&\|\<\>\(\)]* ]]; then
        _ov_completion_fallback
        return
    fi
    if [[ -n "$prefix" ]]; then
        if [[ "$env_rest" == *[\'\"\\\$\`\;\&\|\<\>\(\)\#\~\*\?\{\}]* ]]; then
            _ov_completion_fallback
            return
        fi
        env_value=${!env_name-}
        if [[ -z "$env_rest" || "$env_value" != /* || ! -d "$env_value" ]]; then
            _ov_completion_fallback
            return
        fi
        directory=$env_value
        path_root=$env_value
        # Quote the expansion itself: a variable may contain spaces or globs.
        prefix="\"$prefix\"/"
        rest=${env_rest#/}
        query=$rest
        dir_part=''
        if [[ "$rest" == */ ]]; then
            dir_part=${rest%/}
            query=''
        elif [[ "$rest" == */* ]]; then
            dir_part=${rest%/*}
            query=${rest##*/}
        fi
        if [[ -n "$dir_part" && -d "$env_value/$dir_part" ]]; then
            directory="$env_value/$dir_part"
            path_root=$directory
            printf -v quoted_dir '%q' "$dir_part"
            prefix+="$quoted_dir/"
        fi
    elif [[ "$_ov_cur" == */* ]]; then
        local typed_directory=${_ov_cur%/*} expanded_directory
        query=${_ov_cur##*/}
        if [[ "$_ov_cur" == \~/* ]]; then
            [[ "${HOME-}" == /* ]] || { _ov_completion_fallback; return; }
            expanded_directory=$HOME
            if [[ "$typed_directory" != '~' ]]; then
                expanded_directory+="/${typed_directory:2}"
            fi
        else
            expanded_directory=${typed_directory:-/}
        fi
        if [[ ! -d "$expanded_directory" ]]; then
            _ov_completion_fallback
            return
        fi
        directory=$(CDPATH='' builtin cd -- "$expanded_directory" && builtin pwd -P) || return
        path_root=$directory
        if [[ "$_ov_cur" == \~/* ]]; then
            # This prefix is shell source for the completed Readline word.
            # shellcheck disable=SC2088
            prefix='~/'
            if [[ "$typed_directory" != '~' ]]; then
                printf -v quoted_dir '%q' "${typed_directory:2}"
                prefix+="$quoted_dir/"
            fi
        elif [[ -z "$typed_directory" ]]; then
            prefix='/'
        else
            printf -v quoted_dir '%q' "$typed_directory"
            prefix="$quoted_dir/"
        fi
    fi
    # Bare words search the invoking directory; path words search their directory.
    # The separate array action retains ov pick's ordinary project-root default.
    local args=("${directory:-$PWD}" --query "$query")
    if ov_pick_files "${args[@]}"; then
        if [[ -n "$brace_prefix" ]]; then
            _ov_completion_splice "$brace_before" "$_ov_after" "$brace_cur" '' "$path_root" "$brace_prefix"
        else
            _ov_completion_splice "$_ov_before" "$_ov_after" "$_ov_cur" "$prefix" "$path_root"
        fi
    fi
}

if [[ $- == *i* ]]; then
    bind -m emacs -x '"\e/": _ov_smart_completion'
fi
