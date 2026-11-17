# Shared picker transport for Bash completion and directory jumping.

_PERE_PICK_SHELL_DIR=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)

# Decode one picker result batch into the caller's named array. In locations
# mode, typed locations retain their line and column after the raw path; in
# zoxide mode the batch is the one directory pere zoxide printed.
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
