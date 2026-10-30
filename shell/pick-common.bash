# Shared picker transport for Bash completion and directory jumping.

_PERE_PICK_SHELL_DIR=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)

# Decode one picker result batch into the caller's named array. In locations
# mode, typed locations retain their line and column after the raw path.
_pere_pick_results() {
    local mode=$1 array_name=$2
    shift 2
    # The nameref writes the result into the caller's array.
    # shellcheck disable=SC2034
    local -n picked=$array_name
    picked=()
    local scratch status
    local types=file,directory,location
    local -a decoder_args=()
    case $mode in
        paths) ;;
        locations) decoder_args=(--preserve-locations) ;;
        directory) types=directory; decoder_args=(--directory) ;;
        *) return 2 ;;
    esac
    scratch=$(umask 077; mktemp -d "${TMPDIR:-/tmp}/pere-pick.XXXXXXXX") || return 2
    if ! (umask 077; : > "$scratch/results"; : > "$scratch/arguments"); then
        command rm -rf -- "$scratch"
        return 2
    fi
    if command "${PERE_PICK_COMMAND:-pere}" pick --format jsonl --types "$types" "$@" > "$scratch/results"; then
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

_pere_pick_clear_display() {
    [[ -t 1 ]] || return 0
    printf '\r'
    command tput el 2>/dev/null || printf '\033[K'
}
