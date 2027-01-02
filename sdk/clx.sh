# Source this in a POSIX shell. The subshell keeps the parent ID local.
clx_activity() (
    label=$1
    shift
    if [ "${CLX_PROTOCOL_VERSION:-}" != 1 ] || ! command -v clx >/dev/null 2>&1; then
        "$@"
        exit $?
    fi
    id="sh.$$.$(sh -c 'echo "$$"')"
    if ! clx start --id "$id" "$label"; then
        "$@"
        exit $?
    fi
    export CLX_PARENT_ID="$id"
    code=0
    "$@" || code=$?
    if [ "$code" = 0 ]; then
        clx finish "$id" success || :
    else
        clx finish "$id" failure || :
    fi
    exit "$code"
)
