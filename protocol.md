# CLX/1 · local progress over a pipe

CLX/1 connects cooperating processes on Unix and Windows. The parent starts a command with
an inherited pipe for public progress. The command keeps its normal exit
status and stdout contract. CLX messages do not execute commands, grant
permissions or ask the host to answer prompts.

## Discovery

| Environment variable | Value |
| --- | --- |
| `CLX_PROTOCOL_VERSION` | Exactly `1` |
| `CLX_PROGRESS_FD` | Decimal file descriptor for the write end, at least 3 |
| `CLX_PARENT_ID` | Default parent of new activities, initially `root` |

On Windows, replace `CLX_PROGRESS_FD` with `CLX_PROGRESS_SLOT`, a 32-digit
hexadecimal identifier for a local mailslot. Prefer the CLI helpers or the
Rust producer. Write a single complete record per message.

If the version is missing or unsupported, use standalone output or remain
silent. Never send progress JSON to stdout as a fallback. The outermost
host owns the display. A nested `clx run` sends its own start and finish,
sets a new default parent for its children, and reuses the original pipe.

Send one UTF-8 JSON object followed by LF **in one write**, at most 512
bytes including LF. That limit keeps concurrent writes atomic on POSIX
pipes. Keep labels short and report coarse updates. A blocking write can stall on a full pipe.
The Rust transport uses one writer thread and a queue of 64 records.
It waits up to 50 ms for acknowledgement before disabling further delivery
in that process. A full queue drops the update with a `WouldBlock` error.
Treat a closed pipe as the end of observation. Do not delay application
shutdown to flush progress. The host finishes when its direct child exits
and drains pending data without waiting for every inherited writer to close.

## Records

```jsonl
{"event":"start","id":"tests","parent":"root","label":"Tests","total":2,"unit":"suites"}
{"event":"start","id":"unit","parent":"tests","label":"Unit tests"}
{"event":"message","id":"unit","message":"Checking configuration"}
{"event":"progress","id":"unit","done":7,"total":10,"unit":"cases"}
{"event":"finish","id":"unit","outcome":"success"}
{"event":"advance","id":"tests"}
{"event":"advance","id":"tests","by":1}
{"event":"finish","id":"tests","outcome":"success"}
```

- IDs are unique for the entire run, 1–64 ASCII letters, digits or `_.:-`.
  Reserve `root` for the host and `clx.<pid>.<counter>` for nested hosts. Qualify
  IDs with a process ID or a unique invocation ID when running in parallel.
- Start requires an ID and a nonempty label. The parent must already be
  running. A missing parent field means root, so explicitly copy the
  inherited parent ID to nest. Total and unit are optional. Give a unit
  alongside the initial total or absolute progress.
- Progress sets the absolute count and a positive total. Advance adds
  `by` (default 1) to an existing count. Counts are unsigned 64-bit
  integers and cannot exceed the total.
- `{"event":"reset","id":"unit"}` clears the previous count and detail
  when a new operation begins. Send absolute progress to start counting again.
- `waiting` takes an `on` ID naming another active job. `blocked` takes a
  `kind` of `auth`, `permission` or `question`. `resume` returns the activity
  to running. The child handles input and decides when to resume.
- Message replaces the current detail. Finish takes `success` or
  `failure`. Finish children before their parents. A finish record
  closes its own ID. The command's exit status is authoritative, including
  when it treats a failed activity as optional.
- Unknown fields are ignored. Malformed, oversized, unknown, duplicate
  start and out-of-order records are dropped and counted. The host caps
  the tree at 4,096 activities including the root and depth 16.
- Keep secrets, environment variables, command arguments and raw logs
  out of records. All cooperating processes share the same channel.
  IDs provide structure, not authentication. Use only public status text.

## Counters and completion details

Attach aggregate counters to a message. Send absolute values with each
sample. The latest nonempty map replaces the previous map, and `reset`
clears it. Use up to 12 unsigned 64-bit values with identifier keys up to
32 bytes long. The key `elapsed_ms` is reserved for host timing.

Set `capacity_wait` to 1 while a running activity waits for an execution slot,
memory, disk space or a worktree. Include `running` and `ahead` for a queue.
Send `capacity_wait` set to 0 when work resumes. This wakes
`watch --until waiting` without requesting human intervention.

```jsonl
{"event":"message","id":"build","message":"Cache","metrics":{"hits":48,"misses":2}}
{"event":"finish","id":"build","outcome":"success","result":"cached"}
```

The equivalent helpers are `clx metrics build Cache hits=48 misses=2` and
`clx finish build cached`. The optional `result` must agree with `outcome`.
Add `"log":"/absolute/path"` to a finish to name a file on this machine that holds the
activity's output. The helper is `clx finish build failure --log build.log`, and in Rust
it is `clx_protocol::finish` or `Activity::finish_with_log`. Write the log before you
send the finish. Later changes make it count as replaced. Only the path is recorded. A record still has to fit in 512 bytes, so
the Rust functions and the helper leave out a path that is too long.

Use `success`, `skipped` or `cached` with a successful outcome. Use `failure`
or `cancelled` with a failure outcome. Older hosts can display the message
and outcome while ignoring the additional fields.

## Producers

[Python](examples/checks.py) uses `os.write`, [Node](examples/assets.mjs)
uses `writeSync`, [Bash](examples/ci.sh) calls the CLI helpers, and
[Rust](examples/worker.rs) uses the clx job adapter. For low-level records, use `clx::progress::pipe::send`.

For a Rust worker without a renderer, use the `clx-protocol` crate
(Rust 1.95+, Unix and Windows). The activity is absent when the process runs standalone.

```rust
use clx_protocol::{Activity, Completion};
use std::process::Command;

let job = Activity::start("Compile");
let mut child = Command::new("cargo");
child.arg("check");
if let Some(env) = job.as_ref().and_then(Activity::child_env) {
    child.envs(env);
}
let status = child.status()?;
if let Some(job) = job {
    job.finish(if status.success() { Completion::Success } else { Completion::Failure });
}
```

Dropping an unfinished activity reports cancellation. A running public
`clx::progress::ProgressJob` also provides `child_env()` and
`activity_metrics(message, metrics)`. Pass the environment to each child
separately so concurrent commands keep their own parents.

On Unix, a runtime may close extra descriptors when launching a child. Environment
variables alone are insufficient. For Python on Unix, explicitly pass
`pass_fds=(fd,)` to `subprocess.run`. For Node, preserve the inherited
descriptor number in the child's `stdio` array.

```js
const fd = Number(process.env.CLX_PROGRESS_FD);
const stdio = ["inherit", "inherit", "inherit"];
while (stdio.length < fd) stdio.push("ignore");
stdio[fd] = fd;
spawn("my-worker", [], { stdio });
```

## Host behavior

`clx run` and `Host::run` execute real commands. In live mode the host pipes terminal
stderr and any terminal stdout so it can clear the frame around ordinary
output. As a result, children see those streams as pipes. Use
`--format ci` or `--format agent` for direct stream inheritance, including
interactive programs that require a TTY. Redirected stdout always travels
directly to its destination. The host never consumes stdin. Independent
stdout and stderr writes have no guaranteed ordering.

The host forwards interrupts, hangups and termination, returning 128 plus
the signal number for cancellation. The host forwards signals to the command's process
group, including workers in that group. When the host owns a controlling
terminal it transfers foreground access before exec and takes it back at
exit. In a pipeline, the host leaves terminal access with the pipeline
until the command needs input. Suspending the host suspends the worker
group until the job resumes. Workers that detach into a separate process group are outside its scope. A missing executable returns 127 and permission denied 126.

## Event files

The outermost host can opt into `--events FILE`. It creates a new private
file and writes normalized accepted records. On Windows the file inherits
the directory permissions, so use a private directory. This file contains neither
timing nor the host exit status. It differs from the simulated
`clx demo --format jsonl` snapshots. There is no network transport,
Windows handle negotiation, remote event authentication or approval flow.

Treat the event file as observations. An interrupted worker may leave an
open activity, for example when a sibling fails and the task runner kills
remaining processes. Read the command exit status to determine the overall
result. Never infer a successful run from a count of finish records.


## Live snapshots

Use `clx run --format jsonl --events FILE -- COMMAND` for state snapshots.
Each line carries schema `clx.run.v1`, a monotonically increasing `seq`,
`elapsed_s`, `run`, `activities`, `focus_id`, `requires_human`, `rejected` and
`exit_code`. Snapshot IDs are local integers. The raw pipe uses string IDs.
The host samples changed state at display cadence. While the run is live,
`requires_human` reports any blocked activity, even when a failure has
focus. The final snapshot clears that flag and includes the shell exit
code, including 126 or 127 when a command could not launch. Previous snapshots have `exit_code: null`.
An activity still running at that point did not report completion.
Neither file includes command output. Applications must keep secrets out
of labels, messages and units.

Newer snapshots include `start_ms` and, when applicable, cumulative `wait_ms`
and `waited_on` (up to 16 distinct dependency IDs per activity).
`report.quiet_ms` measures time since public activity last changed.

The host writes a heartbeat after five seconds without a change. The
optional `report` object contains up to three slowest leaf activities,
activity failure and retry counts, active stalls (up to 32 with a separate
`stall_count`), the longest pause, and the last 12 public milestones.
Durations are whole seconds since the start of this run. A retry is a
`message` with the exact text `retrying`. Use `clx retry ID` from a shell.

A running transfer with unit `bytes` and a known, unfinished total is
stalled after 15 seconds without movement. Repeated samples and messages
leave that timer alone. A larger byte count for the same total records
recovery. Reset the counter when changing operations. A stall never cancels
a worker or sets `requires_human`. Only an explicit `blocked` record can
request human input.

Use `clx inspect FILE --json` to read the latest complete snapshot. It
returns up to 32 unfinished or failed activities, prioritizing blockers
and failures, and an `omitted` count. Plain `clx inspect FILE` formats
the same information for reading. Inspection reads at most the last
32 MiB and exits successfully if the snapshot was readable. Use
`exit_code` for the worker result.
