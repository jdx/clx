# Running commands with clx 4

Run independent programs under one live display with `clx run`, or replay
a deterministic simulation with `clx demo`. The live host executes the
command you supply. The demos only replay synthetic events.

Install from this checkout with `cargo install --path . --locked`.
The Rust library and
binary ship in the same crate and require Rust 1.97 or newer. Live progress uses
a pipe on Unix and a local mailslot on Windows.

## Run a mixed-language project

On macOS or Linux with Bash, Python 3 and Node.js 18+ on PATH, run these
commands from the repository root.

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

## Keep and inspect a run

On Unix, use `--history` for one run or set `CLX_HISTORY=1` for a host
that supports recording. The outermost host owns the recording. A nested
command joins the existing tree and inherits its `CLX_RUN_ID`.

```sh
clx run --history -- ./examples/ci.sh
clx ls
clx inspect --last --slowest 5
clx replay --last
# After a second run in this directory
clx compare --last --previous
```

IDs work from any directory. `--last` and `--previous` look only at runs started
in the current one, and `clx ls --all` lists the runs from every directory.

With mise's recording support, try `CLX_HISTORY=1 mise run lint`.
Use the `clx_run_id` in `mise tasks history lint --json` to select the
right run even when another task starts. Replace `--last` with the ID. The read commands also accept a path to a
`--format jsonl` snapshot file. A raw worker event file has a different format.

For a running command, an agent can wait in a second shell.

```sh
clx watch --last --until blocked,failed,stalled,finished --json
clx inspect --last --failures --json
```

`watch` follows the selected run, even if a newer one starts. Without
`--until`, it prints changes in the focused activity. With conditions it
prints one matching snapshot and returns. A final snapshot always ends the
wait. Check `exit_code` for the command result. A failed step may be optional.
Only an explicit blocker sets `requires_human`. The suggested `action` is
advisory. Watching a process never answers its prompts.

`replay` prints changes between recorded samples. Add `--json` for the
original snapshots. `compare` matches activity paths and sums repeated
occurrences of each path. JSON changes include the individual labels in
`components` so a label containing an arrow stays distinct from a nested path.
Times are inclusive, so overlapping tasks can
add up to more than the run duration. A missing counter is distinct from zero.

History is off by default. It stores public activity labels, details, counts,
metrics, timings and the exit status. The recorder leaves command arguments,
environment variables, stdout and stderr out of the recording. It does store
the directory the run started in, its process ID and the paths of any logs that
tools report. Keep secrets
out of every public field, including metric names. The default location is
`$XDG_STATE_HOME/clx` or `~/.local/state/clx`. Set `CLX_HISTORY_DIR` to an
absolute directory to override it. Each working directory gets a private
subdirectory. Files use mode 0600. Starting a run prunes older files beyond
the latest 20 in that directory, and beyond 512 MiB in all directories
together, skipping active writers. At 8 MiB the writer starts over with
a fresh snapshot marked `truncated`. Replay then covers only the retained
part of the run.

## See what is running, and why a run failed

```sh
clx ps --json
clx failure --last
clx failure 0000000018f6e2d56c44d6c200123752 --lines 80 --json
```

`clx ps` lists every recorded run on this machine that is still going, from any
directory. `working` names the steps in progress. The `state` is one of these:

| State | Meaning |
| --- | --- |
| `running` | Something changed in the last 30 seconds |
| `quiet` | Nothing changed for 30 seconds. Many healthy steps report nothing while they work |
| `waiting` | Nothing is being worked on until a dependency or a free slot comes |
| `stalled` | A download received no bytes for 15 seconds |
| `blocked` | It needs a person |
| `failed` | A step failed and the run is still going |

`quiet_ms` is the time since the last change. Runs that aren't recorded don't show up,
so set `CLX_HISTORY=1` for the ones you want to follow.

`clx failure` prints the steps that failed. The failed tasks around them follow with only
their message and log path, since a task can also fail for another reason after a step did. If the tool reported where it keeps the output, the end
of that log follows. The output is read from the tool's own file and isn't copied into
the recording. When the log changed after the step ended, such as in a later run, or the
file is gone, `clx failure` says so instead. It doesn't open logs named by a recording that was copied here from
somewhere else.

In an activity, `key` is the ID its tool gave it. Numeric IDs count up within one run.

## Explain a run

```sh
clx explain --last
clx explain current.jsonl baseline.jsonl --json
clx watch --last --until waiting,blocked,quiet,failed,finished --json
```

With managed history, `explain` looks back for a successful recording with
the same root label and top-level activity labels. Supply a second file or ID
to choose a baseline. The comparison ranks absolute timing changes across
matching paths. Inclusive times for parent and child overlap.

The critical path is the longest chain of reported dependency waits weighted
by each activity's elapsed time outside waits. Missing waits, cycles and
unreported scheduler dependencies limit the result. Separately, the observed
finish path starts with the last finishing leaf and works backwards through
non-overlapping leaves. Leaves with reported waits are omitted from this
estimate and from the timing changes because the duration includes waiting.
The final summary ranks leaf work after subtracting reported waits.
The timing estimate doesn't establish dependencies.
Older recordings without start times show the longest leaf instead.

A Rust host can explain its own run without a recording. Take the last
`Session::snapshot`, add the exit code with `clx::execution::snapshot::finish`
and pass it to `clx::execution::explain::explain`, with an earlier run to
report changes. Print the result with `lines`.

`waiting` matches an explicit dependency or a reported capacity wait.
For example, Entrepôt reports a queue position while it waits for a slot.
`quiet` matches 30 seconds without
a change in activity, details, counts or metrics. A heartbeat by itself
doesn't count. Silence is not a request to intervene. Inspect and watch JSON
include a bounded list of current waits and downstream activities that waited
on failed work. A dependent can recover or complete successfully.

## Terminal input and Windows

On a foreground Unix terminal, `clx run --pty -- COMMAND` gives the child a
controlling terminal. Input and resize events go to the child. Its stdout and
stderr share the PTY. CLX pauses redraw during partial prompts and alternate
screen output. For a mise task that needs terminal input, try
`clx run --pty -- mise run --output interleave build`. Use ordinary pipe
mode for redirected streams or machine-readable results.

On Windows, `clx run -- COMMAND` accepts local worker events through a
mailslot and prints milestones while leaving console streams connected.
Use `clx run --format jsonl --events run.jsonl -- COMMAND` and supply that
filename to `watch`, `inspect`, `explain` or `replay`. Managed history,
`--last` and `--pty` are Unix-only.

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

## Inspect a running command

Keep the command's output separate from a private snapshot file. This
example simulates an interrupted download, a waiting package and a health
check. It sleeps for 17 seconds and never contacts another machine.

```sh
export PATH="$PWD/target/debug:$PATH"
run_dir=$(mktemp -d)
clx run --format jsonl --events "$run_dir/run.jsonl" -- sh examples/fleet.sh &
worker=$!
sleep 16
clx inspect "$run_dir/run.jsonl"
wait "$worker"
clx inspect "$run_dir/run.jsonl" --json
```

At 16 seconds, look for the byte count, idle time and waiting activity.
When a step fails, use `clx inspect "$run_dir/run.jsonl" --failures` to
expand up to 128 recent failed steps with parent paths and the last public
message. Add `--json` for structured activity IDs, paths, an `omitted` count
and an `action` suggestion when a run fails, stalls or needs input. The
ordinary snapshot includes up to eight entries in `report.recent_failures`
and the last 128 `report.failure_ids`, newest first. For older files clx
falls back to timestamps with one-second precision.
These are progress messages. Keep credentials and private diagnostics on
the command's own streams.

The final report shows the retry, the longest pause and the time spent
on each slow operation. Timing includes time spent waiting. The most recent
public milestones survive even when their activities leave the display.
Only put information in labels and messages that you would share in a log.
See [live snapshots](protocol.md#live-snapshots) for the fields.

## Connect a Rust CLI

Use a path dependency on this checkout or add `clx = "4"` after release. Call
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
`Quiet` still suppresses output. A hidden or pending job starts reporting
when it becomes active or a labeled child starts. After the first terminal status, hiding or removal, create
a fresh job for new work. CLX/1 maps warnings to success.

Use `activity_with_unit("Download", "bytes")` for transfers. The adapter
samples large counters at 75 ms intervals, preserving changes of total,
resets, the final value and counts of 100 or fewer. The display scales
bytes to KiB, MiB or GiB and drops the full bar when the next phase begins.

## Embed the host

The Unix `Host` API accepts a regular Rust command. It detects terminal,
CI and agent output automatically. Pass a short public label and run it
in a dedicated supervisor process that owns signal handling.

```rust
use clx::execution::{Format, Host};
use std::process::Command;

fn main() -> std::io::Result<std::process::ExitCode> {
    let mut command = Command::new("sh");
    command.args(["-ec", "clx start --id test Tests; clx finish test"]);
    let status = Host::new("Check project")
        .format(Format::detect())
        .run(command)?;
    Ok(status.into())
}
```

For a live terminal, `clx run --rex`, `CLX_REX=1 clx run` or `.rex(true)` enables OSC 7501 status.
The host also reports progress through OSC 9;4 on supported terminals.
A child that needs user input can signal `clx blocked test permission`
and later `clx resume test`. A dependency wait uses `clx waiting test build`
where `build` identifies a running activity. Only the former sets
`requires_human` in a snapshot. Neither command reads stdin or approves work.

A task runner can send one start and finish per task using
`clx::progress::pipe::send`. Set `CLX_PARENT_ID` **on that task's command**
to the ID in its start record. Siblings can run in parallel without
changing the parent process environment. A child that only writes normal
output needs no changes. A runner that owns its own event loop can feed
received bytes to `clx::execution::protocol::Session` and use
`clx::execution::render` directly.

## CI and coding agents

```sh
clx run --format ci -- ./examples/ci.sh
clx run --format agent -- ./examples/ci.sh
clx run --format jsonl --events snapshots.jsonl -- ./examples/ci.sh
```

Agent detection takes precedence over a PTY. The CI and agent modes write
plain milestones to stderr. Agent mode samples changed progress every 30
seconds, CI every five. Both report changes of focus and the final result.
CI lines also show a bar while the run reports a total. GitHub's log viewer can't
redraw a line, so each sample is a new one. JSONL mode writes live snapshots to a new file, including the exit code
on the final line. The command retains stdout and stderr. Without
`--format jsonl`, `--events` saves accepted worker records instead.

### Job summaries on GitHub Actions

Set `CLX_SUMMARY=1` and the outermost `clx run` adds a section to the job's summary page
when it ends. It shows the result and duration, the step that failed, cache hits, the
critical path and the slowest steps. Nested hosts don't add their own.

To also see what got slower, keep a few earlier runs in a directory named by
`CLX_SUMMARY_HISTORY`. Save it from `main` only, so that a pull request is compared with
`main` and can't change what others are compared with.

```yaml
env:
  CLX_SUMMARY: 1
  CLX_SUMMARY_HISTORY: ${{ github.workspace }}/.clx-summary
steps:
  - uses: actions/checkout@v6
  - uses: actions/cache/restore@v5
    with:
      path: .clx-summary
      key: clx-summary.${{ github.job }}.${{ strategy.job-index }}.${{ github.run_id }}
      restore-keys: clx-summary.${{ github.job }}.${{ strategy.job-index }}.
  - run: clx run -- ./ci.sh
  - if: github.ref == 'refs/heads/main'
    uses: actions/cache/save@v5
    with:
      path: .clx-summary
      key: clx-summary.${{ github.job }}.${{ strategy.job-index }}.${{ github.run_id }}
```

The key keeps the jobs of a matrix apart, so that each is compared with its own runs.

The comparison uses the median of up to 10 successful runs with the same label and
top-level steps, and needs at least three. It lists the steps that worked over
10 seconds and 25% longer, not counting waits. Without enough history that part is left out. The directory holds the same public
labels, details, counts and timings as a recording, for the last 200 runs.

A Rust host passes its finished snapshot to `clx::execution::ci_summary::write`.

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

`src/execution/demo.rs` supplies public fixture events, `src/execution/mod.rs` folds them into
a run, and `src/execution/render.rs` selects and formats the visible work. `src/bin/clx/main.rs`
owns the replay clock and output streams. The fixtures model Aube and jdix
behavior locally. Neither application is a dependency. The live host in `src/execution/host.rs` validates
incoming events through `src/execution/protocol.rs` before feeding the same renderer.
Hosts such as mise can relay validated records over SSH. CLX itself only reads the local pipe.

```sh
cargo fmt --check
cargo test --workspace --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

The tests replay frames through a VT100 emulator at 40, 80 and 120 columns,
check the text left after completion, and verify the distinction between
a dependency wait and a permission request.
