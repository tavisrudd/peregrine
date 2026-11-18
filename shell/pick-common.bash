# Shared picker transport for Bash completion and directory jumping.

_PERE_PICK_SHELL_DIR=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)

# Decode one picker result batch into the caller's named array. In locations
# mode, typed locations retain their line and column after the raw path; in
# zoxide mode the batch is the one directory pere zoxide printed; directories
# mode collects only directories.
_pere_pick_results() {
    local mode=$1 array_name=$2
    shift 2
    # The nameref writes the result into the caller's array.
    # shellcheck disable=SC2034
    local -n picked=$array_name
    picked=()
    local scratch status
    local -a command_words=(pick --format jsonl --types file,directory,location)
    local -a decoder_args=()
    case $mode in
        paths) ;;
        locations) decoder_args=(--preserve-locations) ;;
        # Arguments of commands that take only directories.
        directories) command_words=(pick --format jsonl --types directory) ;;
        # pere zoxide chooses one directory; its arguments are query words.
        zoxide) command_words=(zoxide --format jsonl --); decoder_args=(--directory) ;;
        *) return 2 ;;
    esac
    scratch=$(umask 077; mktemp -d "${TMPDIR:-/tmp}/pere-pick.XXXXXXXX") || return 2
    if ! (umask 077; : > "$scratch/results"; : > "$scratch/arguments"); then
        command rm -rf -- "$scratch"
        return 2
    fi
    if command "${PERE_PICK_COMMAND:-pere}" "${command_words[@]}" "$@" > "$scratch/results"; then
        if "${PERE_PICK_PYTHON:-python3}" "$_PERE_PICK_SHELL_DIR/pick-files.py" "${decoder_args[@]}" \
            < "$scratch/results" > "$scratch/arguments"; then
            if mapfile -d '' -t picked < "$scratch/arguments"; then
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
    # Clear the caller's array through its nameref on any failure.
    # shellcheck disable=SC2034
    (( status == 0 )) || picked=()
    return "$status"
}

# Split SEED, a path relative to the directory ANCHOR, at its longest
# existing directory prefix: _pere_seed_consumed is that prefix (with its
# final slash, or empty) and _pere_seed_query the rest, byte for byte,
# including a final slash. Shared by completion and the session key; callers
# declare both variables local.
_pere_seed_directory() {
    local anchor=$1 seed=$2 component candidate
    _pere_seed_consumed=''
    while [[ "$seed" == */* ]]; do
        component=${seed%%/*}
        if [[ "$anchor" == / ]]; then candidate=/; else candidate="$anchor/"; fi
        candidate+="$_pere_seed_consumed$component"
        [[ -d "$candidate" ]] || break
        _pere_seed_consumed+="$component/"
        seed=${seed#*/}
    done
    _pere_seed_query=$seed
}

# Terminal handoff around an inline picker, as fzfx does it with its prompt.
# Bash has already erased the Readline cursor row before it runs a bind -x
# command, and the picker opens on the rows below the cursor. Begin redraws
# the pending command line on that row as "> LINE" (one row, cut to the
# terminal width) so it stays visible above the list; End erases it again and
# Readline redraws the real prompt and line once with the accepted words.
_pere_pick_begin() {
    [[ -t 1 ]] || return 0
    local line=${READLINE_LINE-} width=${COLUMNS:-80}
    line=${line//[[:cntrl:]]/ }
    printf '\r> %s' "${line:0:width > 3 ? width - 3 : 0}"
}

_pere_pick_end() {
    [[ -t 1 ]] || return 0
    printf '\r'
    command tput el 2>/dev/null || printf '\033[K'
}

# Splice the shell-quoted words for the paths in ARRAY_NAME (default
# PERE_PICK_FILES) into a Readline line between BEFORE and AFTER, replacing
# the word CUR. Paths below CWD_ROOT become relative, paths below HOME use
# ~/; others stay absolute. Shared by completion and the session key.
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

# A key that changes the shell's directory and still redraws the prompt.
# A bind -x function cannot make Readline redraw PS1 or run PROMPT_COMMAND
# (and zoxide's prompt hook), so a directory change bound that way leaves the
# old prompt. Such a key is therefore a Readline macro in three steps, bound
# by _pere_readline_cd_bind under a helper PREFIX (PREFIX p, a and r):
#   p  the key's own bind -x function: it calls _pere_readline_cd_begin, may
#      change _PERE_CD_LINE and _PERE_CD_POINT (the pending line it leaves),
#      and ends with _pere_readline_cd_finish TARGET (empty: no cd).
#   a  accept-line on a generated command (_pere_cd) only when a directory
#      was staged; Bash then runs it and draws a fresh prompt.
#   r  restore: put the pending line and cursor back at the new prompt.
# The generated command removes its own history entry (history -d, only when
# the last entry is that command, so it is safe under any HISTCONTROL).
_pere_readline_cd_begin() {
    _PERE_CD_PREFIX=$1
    _PERE_CD_TARGET=
    _PERE_CD_LINE=${READLINE_LINE-}
    _PERE_CD_POINT=${READLINE_POINT-0}
}

_pere_readline_cd_finish() {
    if [[ -n ${1-} ]]; then
        _PERE_CD_TARGET=$1
        READLINE_LINE=' _pere_cd'
        READLINE_POINT=${#READLINE_LINE}
        bind -m emacs "\"${_PERE_CD_PREFIX}a\": accept-line"
    else
        READLINE_LINE=$_PERE_CD_LINE
        READLINE_POINT=$_PERE_CD_POINT
        bind -m emacs "\"${_PERE_CD_PREFIX}a\": \"\""
    fi
}

# Runs as the accepted command line: change directory, then drop itself from
# history so only the user's own commands remain.
_pere_cd() {
    local target=$_PERE_CD_TARGET last
    _PERE_CD_TARGET=
    last=$(HISTTIMEFORMAT='' history 1)
    [[ $last == *' _pere_cd' ]] && history -d "$HISTCMD" 2>/dev/null
    [[ -n $target ]] && builtin cd -- "$target"
}

_pere_readline_cd_restore() {
    READLINE_LINE=${_PERE_CD_LINE-}
    READLINE_POINT=${_PERE_CD_POINT-0}
    _PERE_CD_LINE=
    _PERE_CD_POINT=0
    bind -m emacs "\"${_PERE_CD_PREFIX}a\": \"\""
}

# Bind KEYSEQ (a Readline key sequence such as '\ez') to FUNCTION through
# the three-step macro, with helper keys under PREFIX (such as '\C-x\C-z').
_pere_readline_cd_bind() {
    local prefix=$1 keyseq=$2 function=$3
    bind -m emacs -x "\"${prefix}p\": $function"
    bind -m emacs "\"${prefix}a\": \"\""
    bind -m emacs -x "\"${prefix}r\": _pere_readline_cd_restore"
    bind -m emacs "\"$keyseq\": \"${prefix}p${prefix}a${prefix}r\""
}
