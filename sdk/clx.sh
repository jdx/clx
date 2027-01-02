# Source this in a POSIX shell. Use positional parameters until the work
# starts so wrapped functions see the caller's variables unmodified.
clx_activity() (
    if [ "${CLX_PROTOCOL_VERSION:-}" != 1 ] || ! command -v clx >/dev/null 2>&1; then
        shift
        "$@"
        exit $?
    fi
    set -- "sh.$$.$(sh -c 'echo "$$"')" "$@"
    if ! clx start --id "$1" -- "$2"; then
        shift 2
        "$@"
        exit $?
    fi
    export CLX_PARENT_ID="$1"
    shift 2
    # The EXIT trap also runs on errexit. An OR-list around the command
    # would disable errexit inside a shell function.
    trap '
        set -- "$?"
        if [ "$1" = 0 ]; then
            clx finish "$CLX_PARENT_ID" success || :
        else
            clx finish "$CLX_PARENT_ID" failure || :
        fi
        exit "$1"
    ' 0
    ( "$@" )
)
