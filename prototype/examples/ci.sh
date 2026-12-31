#!/usr/bin/env bash
# Build the prototype and the Rust example first (see README).
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$PWD/../target/debug:$PATH"

clx start --id ci --total 3 --unit jobs "Project checks"
export CLX_PARENT_ID=ci
clx message ci "Running in parallel"

python3 checks.py &
python_pid=$!
node assets.mjs &
node_pid=$!
clx run -- ../target/debug/examples/worker &
rust_pid=$!

outcome=success
for pid in "$python_pid" "$node_pid" "$rust_pid"; do
    if wait "$pid"; then
        clx advance ci
    else
        outcome=failure
    fi
done
clx finish ci "$outcome"
if [[ "$outcome" == failure ]]; then exit 1; fi
echo "All checks passed"
