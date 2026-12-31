# clx 4 execution prototype

Run independent programs under one live display with `clx run`, or replay
a deterministic simulation with `clx demo`. The live host executes the
command you supply. The demos only replay synthetic events.

The host lives in a standalone, unpublished Cargo package requiring Rust
1.97 or newer. The producer is an opt-in feature of the parent clx crate.
The default build and its Rust 1.88 minimum are unchanged. The live pipe
works on Unix. The demos also run on Windows.

## Run a mixed-language project

On macOS or Linux with Bash, Python 3 and Node.js 18+ on PATH, run these
commands from the prototype directory.

```sh
cargo build --bins --examples
./target/debug/clx run -- ./examples/ci.sh
```

The script starts three concurrent workers. Python and Node write JSON lines
using their standard libraries. The Rust example runs inside another
`clx run`, which attaches to the existing display. The processes do simulated
work and finish in about four seconds. The JavaScript diagnostic goes to
stderr and the script's ordinary result goes to stdout.

```sh
./target/debug/clx run --format agent -- ./examples/ci.sh
./target/debug/clx run --events run.jsonl -- ./examples/ci.sh
```

The event path must be new. It contains accepted worker records, including
their public labels and messages. No command output is recorded. See
[CLX/1](protocol.md) for pipe inheritance, producer examples and limits.

## Instrument a shell script

Put the built executable on PATH and run the script under `clx run`.

```sh
export PATH="$PWD/target/debug:$PATH"
clx run -- sh -ec '
  clx start --id build --total 2 --unit stages "Build"
  clx message build "Compiling"
  sleep 1
  clx advance build
  clx message build "Linking"
  sleep 1
  clx advance build
  clx finish build
'
```

Use `clx progress build 1 2` for an absolute count. A helper with no
compatible host exits silently. The executable still needs to be installed
for scripts that call it. Scripts using the wire format directly need no
install. A helper process cannot change the surrounding shell environment,
so export `CLX_PARENT_ID=build` for children or use `--parent build` on start.

## Connect a Rust CLI

Enable `experimental-pipe` on a **local checkout** of clx. Call
`clx::progress::pipe::attach()` before starting any jobs. It returns false
without a compatible host, so the same binary can run on its own.

```rust
use clx::progress::{self, ProgressJobBuilder, ProgressStatus, pipe};

pipe::attach();
let check = ProgressJobBuilder::new()
    .activity("Check")
    .prop("message", "Checking files")
    .progress_total(1)
    .progress_current(0)
    .start();
let lint = check.add(ProgressJobBuilder::new().activity("Lint").build());
lint.activity_message("checking imports");
lint.set_status(ProgressStatus::Done);
check.increment(1);
check.set_status(ProgressStatus::Done);
progress::stop();
```

While attached, the parent draws the display. Local templates, properties
and `message()` stay private. Only explicitly labeled jobs report progress.
Use `activity_message()` for public details and `println()` for diagnostics.
`Quiet` still suppresses output. A hidden job starts reporting when it
becomes active. After the first terminal status, hiding or removal, create
a fresh job for new work. The draft maps warnings to success.

Use `activity_with_unit("Download", "bytes")` for transfers. The adapter
samples large counters at 75 ms intervals, preserving changes of total,
resets, the final value and counts of 100 or fewer. The display scales
bytes to KiB, MiB or GiB and drops the full bar when the next phase begins.

## Embed the host

A Unix supervisor can depend on this directory by path and call
`clx_prototype::host::run_command(command, label, format, events)`.
Pass a `std::process::Command`, a public label, a `Format` and an optional
path for a new event file. Run it in a dedicated process that owns signal
handling. It returns the shell exit code. See [commands.rs](src/commands.rs)
for the executable's argument handling and format selection.

A task runner can send one start and finish per task using
`clx::progress::pipe::send`. Set `CLX_PARENT_ID` **on that task's command**
to the ID in its start record. Siblings can run in parallel without
changing the parent process environment. A child that only writes normal
output needs no changes. This prototype does not ship changes to mise or hk.

## Replay a simulation

From this directory, run the following commands in an interactive terminal.

```sh
cargo build
./target/debug/clx demo fleet
./target/debug/clx demo install --speed 3
./target/debug/clx demo build --speed 3
./target/debug/clx demo check --speed 2
```

| Scenario | Simulated duration | What to look for |
| --- | ---: | --- |
| fleet | 126s | Two batches, a stalled LLVM transfer, seven waiting installs and a recovery |
| install | 19s | Aube-style cache reuse, aggregate throughput and eight overlapping downloads in five visible slots |
| build | 31s | jdix-style nested work with a simulated permission wait from 20s to 27s |
| check | 9s | A compiler diagnostic survives nested mbx, hk and mise failures. This demo intentionally exits 1. |

The interactive default runs at 10× speed. Ctrl-C exits with status 130.
Use `--at` to inspect one instant without waiting. Compare the same instant
across views with these commands.

```sh
./target/debug/clx demo fleet --at 72 --format terminal
./target/debug/clx demo fleet --at 72 --format agent
./target/debug/clx demo fleet --at 72 --format jsonl
./target/debug/clx demo build --at 22 --format jsonl
```

## Demo output contracts

- Auto mode checks for a coding agent before treating a TTY as interactive.
  CI and captured stderr receive append-only output. Explicit formats override
  detection. A terminal replay redirected to a pipe prints its final frame.
- Human, CI and agent views write to stderr. Agent logs sample less often than
  CI. Transitions into a known wait, a human blocker, recovery or failure
  appear immediately. A simulation only advances through its recorded states.
- JSONL writes complete snapshots to stdout at milestones. Each includes the
  simulated time, event sequence, root, active or failed children, focus ID and
  whether a person is needed. A dependency wait identifies the activity being
  waited on. Use `--at` for a single snapshot. No view reads stdin.
- Add `--rex` to a live terminal demo to emit simulated OSC 7501 program
  status. This can leave a completion or error indicator in the terminal.
  Only fixed state names, the app name and aggregate percentages are sent.
  Ctrl-C reports idle. There is no resume command.
- Invalid arguments exit 2. A snapshot taken before the simulated failure
  exits 0. All noninteractive views run immediately unless given `--speed`.

## Implementation and limits

`src/demo.rs` supplies public fixture events, `src/lib.rs` folds them into
a run, and `src/render.rs` selects and formats the visible work. `src/main.rs`
owns the replay clock and output streams. The fixtures model Aube and jdix
behavior locally. Neither application is a dependency. The live host in `src/host.rs` validates
incoming events through `src/protocol.rs` before feeding the same renderer.
There is no SSH transport, automatic history or live approval handler yet.

```sh
cargo fmt --check
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
```

The tests replay frames through a VT100 emulator at 40, 80 and 120 columns,
check the text left after completion, and verify the distinction between
a dependency wait and a permission request.
