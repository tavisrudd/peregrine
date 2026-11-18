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
# at the cursor, quoted, relative to the (new) directory. A FILE:LINE word at
# point opens that file at that line; another path argument before the
# cursor seeds the listing as M-/ does and is replaced by the insertion.
# PERE_SESSION_COMMAND may name a built pere executable.

# shellcheck source=shell/pick-common.bash
source "$(dirname -- "${BASH_SOURCE[0]}")/pick-common.bash"

# Decode result FILE into the PERE_SESSION_* variables. Whole records are
# read up to their NUL and split with parameter expansion: the path is the
# rest of its record, so tabs, newlines and a trailing tab survive. Fields
# are never split with IFS=$'\t', which would collapse empty fields and
# strip a trailing tab. Unknown meta. kinds are skipped; any other unknown
# kind, a missing header or another version fails the whole result.
_pere_session_decode() {
    local LC_ALL=C record kind rest line column byte
    PERE_SESSION_INTENT=
    PERE_SESSION_CWD=
    PERE_SESSION_SELECTIONS=()
    PERE_SESSION_KINDS=()
    PERE_SESSION_DROPPED=0
    {
        IFS= read -r -d '' record || return 2
        [[ $record == $'peregrine-result\t1' ]] || return 2
        while IFS= read -r -d '' record; do
            [[ $record == *$'\t'* ]] || return 2
            kind=${record%%$'\t'*}
            rest=${record#*$'\t'}
            case $kind in
                intent)
                    [[ $rest == @(quit|cd|cancel) ]] || return 2
                    PERE_SESSION_INTENT=$rest ;;
                cwd) PERE_SESSION_CWD=$rest ;;
                file | directory)
                    PERE_SESSION_SELECTIONS+=("$rest")
                    PERE_SESSION_KINDS+=("$kind") ;;
                location | location-stale)
                    line=${rest%%$'\t'*}; rest=${rest#*$'\t'}
                    column=${rest%%$'\t'*}; rest=${rest#*$'\t'}
                    byte=${rest%%$'\t'*}; rest=${rest#*$'\t'}
                    [[ $line$column$byte =~ ^[0-9]+$ && $rest == /* ]] || return 2
                    PERE_SESSION_SELECTIONS+=("$rest:$line:$column")
                    PERE_SESSION_KINDS+=("$kind") ;;
                meta.dropped)
                    # Callers read the count of dropped selections.
                    # shellcheck disable=SC2034
                    PERE_SESSION_DROPPED=$rest ;;
                meta.*) ;;
                *) return 2 ;;
            esac
        done
        # A record cut off before its NUL means the file is incomplete.
        [[ -z $record ]] || return 2
    } < "$1"
    [[ -n $PERE_SESSION_INTENT ]]
}

# Run one session with a private result file and decode it. The status is
# the viewer's; the result is trusted only after status 0 and a valid
# header (2 otherwise, with the variables empty).
pere_session() {
    local result status
    result=$(umask 077; mktemp "${TMPDIR:-/tmp}/pere-session.XXXXXXXX") || return 2
    if command "${PERE_SESSION_COMMAND:-pere}" --result-file "$result" "$@"; then
        _pere_session_decode "$result" && status=0 || status=2
    else
        status=$?
    fi
    command rm -f -- "$result"
    if (( status != 0 )); then
        # Callers read PERE_SESSION_DROPPED.
        # shellcheck disable=SC2034
        PERE_SESSION_INTENT='' PERE_SESSION_CWD='' PERE_SESSION_DROPPED=0
        PERE_SESSION_SELECTIONS=() PERE_SESSION_KINDS=()
    fi
    return "$status"
}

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
# the shell will be in. A FILE:LINE[:COLUMN] word at point opens that file
# at that position, inserting at the cursor as any session does, except that
# the file itself (the exit's implicit target) is already on the line: it is
# not inserted, and point moves to the end of the word. Otherwise a path
# argument before the cursor seeds the listing as M-/ does, and the insertion
# replaces it.
_pere_session_key() {
    _pere_readline_cd_begin '\C-x\C-o'
    local target='' root=$PWD location='' location_file='' word=''
    local -a args=()
    if _pere_session_location "$(_pere_session_word)"; then
        args=(-- "$location")
    else
        _pere_session_path_seed
    fi
    if pere_session "${args[@]}" && [[ $PERE_SESSION_INTENT != cancel ]]; then
        if [[ $PERE_SESSION_INTENT == cd && -d $PERE_SESSION_CWD && $PERE_SESSION_CWD != "$PWD" ]]; then
            target=$PERE_SESSION_CWD
            root=$target
        fi
        [[ -z $location_file ]] || _pere_session_drop_file "$location_file"
        (( ${#PERE_SESSION_SELECTIONS[@]} == 0 )) || _pere_session_insert "$root" "$word"
    fi
    _pere_readline_cd_finish "$target"
}

# The word at point in the pending line: the blank-separated word the cursor
# is in or just after (Readline offsets count bytes, so the slicing runs in
# the C locale).
_pere_session_word() {
    local LC_ALL=C before=${_PERE_CD_LINE:0:_PERE_CD_POINT} after=${_PERE_CD_LINE:_PERE_CD_POINT}
    printf '%s' "${before##*[[:blank:]]}${after%%[[:blank:]]*}"
}

# When WORD is a FILE:LINE or FILE:LINE:COLUMN location of an existing file,
# set the caller's location to the path the viewer opens and location_file to
# its file, by the rules `pere FILE:LINE` applies
# (navigation_target::path_location): an existing complete filename is never
# a location, then FILE:LINE, then FILE:LINE:COLUMN, with positive numbers. A
# leading ~/ expands to HOME. Fails for any other word.
_pere_session_location() {
    local path=$1 number='0*[1-9][0-9]*'
    [[ $path == *:* ]] || return 1
    # A literal ~/ in the word, not a tilde to expand here.
    # shellcheck disable=SC2088
    [[ $path == '~/'* && ${HOME-} == /* ]] && path=$HOME/${path:2}
    [[ ! -f $path ]] || return 1
    if [[ $path =~ ^(.+):$number$ && -f ${BASH_REMATCH[1]} ]] ||
        [[ $path =~ ^(.+):$number:$number$ && -f ${BASH_REMATCH[1]} ]]; then
        location=$path
        location_file=${BASH_REMATCH[1]}
        return 0
    fi
    return 1
}

# Remove FILE's plain file selections (the same file, not a position in it)
# from the session result. When that removes everything, move point to the end
# of the word at point instead, so the line reads as the location left it.
_pere_session_drop_file() {
    local LC_ALL=C index after=${_PERE_CD_LINE:_PERE_CD_POINT} rest
    local -a selections=() kinds=()
    rest=${after%%[[:blank:]]*}
    for index in "${!PERE_SESSION_SELECTIONS[@]}"; do
        if [[ ${PERE_SESSION_KINDS[index]} == file && ${PERE_SESSION_SELECTIONS[index]} -ef $1 ]]; then
            continue
        fi
        selections+=("${PERE_SESSION_SELECTIONS[index]}")
        kinds+=("${PERE_SESSION_KINDS[index]}")
    done
    (( ${#selections[@]} < ${#PERE_SESSION_SELECTIONS[@]} )) || return 0
    PERE_SESSION_SELECTIONS=("${selections[@]}")
    PERE_SESSION_KINDS=("${kinds[@]}")
    (( ${#selections[@]} > 0 )) || _PERE_CD_POINT=$(( _PERE_CD_POINT + ${#rest} ))
}

# M-/'s seed for the word before the cursor when it is a path argument (not
# the command word or an option, and without shell syntax): the session opens
# the word's longest existing directory with the rest as the listing query.
# Sets the caller's args, and word to the text the insertion replaces.
_pere_session_path_seed() {
    local LC_ALL=C before=${_PERE_CD_LINE:0:_PERE_CD_POINT} anchor=$PWD seed directory
    local _pere_seed_consumed _pere_seed_query
    local cur=${before##*[[:blank:]]} stripped=${before#"${before%%[![:space:]]*}"}
    [[ -n $cur && $stripped =~ [[:space:]] && $cur != -* ]] || return 0
    # As M-/, any quoting, expansion or operator on the line leaves the line
    # to the plain session rather than parse Bash.
    [[ $cur != *[\'\"\\\$\`\;\&\|\<\>\(\)\#\*\?\{\}]* ]] || return 0
    [[ ${before%"$cur"}${_PERE_CD_LINE:_PERE_CD_POINT} != *[\'\"\\\$\`\;\&\|\<\>\(\)\#\~\*\?\{\}]* ]] || return 0
    seed=$cur
    # A literal ~/ in the word, not a tilde to expand here.
    # shellcheck disable=SC2088
    if [[ $cur == '~/'* ]]; then
        [[ ${HOME-} == /* && -d $HOME ]] || return 0
        anchor=$HOME
        seed=${cur:2}
    elif [[ $cur == /* ]]; then
        anchor=/
        seed=${cur#/}
    fi
    _pere_seed_directory "$anchor" "$seed"
    directory=$anchor
    if [[ -n $_pere_seed_consumed ]]; then
        if [[ $anchor == / ]]; then directory=/; else directory=$anchor/; fi
        directory+=$_pere_seed_consumed
        directory=${directory%/}
    fi
    args=()
    [[ -z $_pere_seed_query ]] || args=("--search=$_pere_seed_query")
    args+=(-- "$directory")
    word=$cur
}

# Splice the selections into the pending line at its cursor, relative to
# ROOT, replacing WORD (a path seed) when one is given. Readline offsets count
# bytes, so the slicing runs in the C locale, here and not around the viewer.
_pere_session_insert() {
    local LC_ALL=C before=${_PERE_CD_LINE:0:_PERE_CD_POINT} after=${_PERE_CD_LINE:_PERE_CD_POINT}
    before=${before%"${2-}"}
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
