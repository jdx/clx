#!/bin/sh
# A local worker for exercising a live host. No SSH, installs or credentials.
# Run with clx run --format jsonl --events run.jsonl -- sh examples/fleet.sh
set -eu
clx start --id mac 'mac-ci'
clx start --id llvm --parent mac --total 312000000 --unit bytes 'brew:llvm'
clx progress llvm 182000000 312000000
clx start --id tool --parent mac 'brew:example'
clx waiting tool llvm
sleep 17
clx retry llvm
clx progress llvm 312000000 312000000
clx finish llvm
clx resume tool
clx message tool linking
clx finish tool
clx start --id health --parent mac 'Health check'
clx finish health
clx finish mac
