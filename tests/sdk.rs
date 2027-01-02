#![cfg(unix)]

use serde_json::Value;
use std::process::Command;

#[test]
fn standalone_and_nested_sdks_keep_output_and_failure() {
    let dir = tempfile::tempdir().unwrap();
    let cli = std::path::Path::new(env!("CARGO_BIN_EXE_clx"));
    let path = std::env::join_paths(
        std::iter::once(cli.parent().unwrap().to_owned())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    for (exe, arg, script) in [
        (
            "sh",
            "-c",
            r#". sdk/clx.sh;
label=original; id=original; code=original
inner() {
    test "$label" = original && test "$id" = original && test "$code" = original || exit 9
    code=7; id=changed
    clx_activity Child echo output
}
clx_activity Parent inner || exit 8
set -e
broken() { false; echo continued; }
clx_activity Fail broken"#,
        ),
        (
            "python3",
            "-c",
            "from clx import activity\nwith activity('Parent'):\n with activity('Child'): print('output')\nwith activity('Fail'): raise SystemExit(1)",
        ),
        (
            "node",
            "--input-type=module",
            r#"import { activity } from './sdk/clx.mjs';
await activity('Parent',()=>activity('Child',()=>console.log('output')));
try { await activity('Fail',()=>{throw Error()}) } catch { process.exitCode=1 }"#,
        ),
    ] {
        if Command::new(exe).arg("--version").output().is_err() {
            continue;
        }
        for hosted in [false, true] {
            let events = dir.path().join(exe);
            let mut cmd = if hosted {
                let mut c = Command::new(cli);
                c.args(["run", "--format", "ci", "--events"])
                    .arg(&events)
                    .args(["--", exe]);
                c
            } else {
                Command::new(exe)
            };
            cmd.env("PATH", &path)
                .env("PYTHONPATH", "sdk")
                .env("PYTHONDONTWRITEBYTECODE", "1")
                .env_remove("CLX_PROGRESS_FD")
                .env_remove("CLX_PROTOCOL_VERSION")
                .env_remove("CLX_NO_PROGRESS")
                .env_remove("CLX_HISTORY")
                .arg(arg);
            if exe == "node" {
                cmd.arg("-e");
            }
            let out = cmd.arg(script).output().unwrap();
            assert_eq!(out.stdout, b"output\n", "{exe}: {out:?}");
            assert_eq!(out.status.code(), Some(1), "{exe}: {out:?}");
            if hosted {
                let rows = std::fs::read_to_string(events)
                    .unwrap()
                    .lines()
                    .map(|s| serde_json::from_str::<Value>(s).unwrap())
                    .collect::<Vec<_>>();
                assert_eq!(rows.len(), 6, "{exe}: {rows:?}");
                assert_eq!(rows[1]["parent"], rows[0]["id"]);
                assert_eq!(rows[5]["outcome"], "failure");
            }
        }
    }
}

#[test]
fn python_cannot_block_on_a_full_progress_pipe() {
    let mut command = Command::new("python3");
    command
        .env("PYTHONPATH", "sdk")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .args([
            "-c",
            r#"
from clx import _send
event = dict(event='message', id='stress', message='x'*200)
assert _send(event)
assert not all(_send(event) for _ in range(100000))
"#,
        ]);
    check_stalled_pipe(command);
}

#[test]
fn node_cannot_block_on_a_full_progress_pipe() {
    let mut command = Command::new("node");
    command.args([
        "--input-type=module",
        "-e",
        r#"
        import { activity } from './sdk/clx.mjs'
        await activity('stress', job => {
          if (!job.message('begin')) throw Error('missing activity')
          for (let n = 0; n < 100000; n++) if (!job.message('x'.repeat(200))) return
          throw Error('host never applied backpressure')
        })"#,
    ]);
    check_stalled_pipe(command);
}

fn check_stalled_pipe(mut command: Command) {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};
    use std::time::{Duration, Instant};
    if Command::new(command.get_program())
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let (_read, writer) = std::io::pipe().unwrap();
    let fd = writer.as_raw_fd();
    command
        .env("CLX_PROTOCOL_VERSION", "1")
        .env("CLX_PROGRESS_FD", fd.to_string())
        .env_remove("CLX_NO_PROGRESS");
    // SAFETY: the writer stays alive across spawn. Only fcntl runs after fork.
    unsafe {
        command.pre_exec(move || {
            if nix::libc::fcntl(fd, nix::libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "{status}");
            // SAFETY: the original writer is still open.
            let flags = unsafe { nix::libc::fcntl(fd, nix::libc::F_GETFL) };
            assert_eq!(
                flags & nix::libc::O_NONBLOCK,
                0,
                "shared writer flags changed"
            );
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("worker hung on a full progress pipe")
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn node_attempts_finish_after_an_unconfirmed_write_and_recovers() {
    let mut command = Command::new("node");
    command.args([
        "--input-type=module",
        "-e",
        r#"
        import child from 'node:child_process'
        import { syncBuiltinESMExports } from 'node:module'
        import { strict as assert } from 'node:assert'
        // Exercise the fallback even on hosts with procfs.
        Object.defineProperty(process, 'platform', {value:'darwin'})
        const calls = []
        child.spawnSync = (_, __, {input}) => {
          const {event} = JSON.parse(input)
          calls.push(event)
          return calls.length === 1 ? {error:{code:'ETIMEDOUT'}} : {status:0}
        }
        syncBuiltinESMExports()
        const {activity} = await import('./sdk/clx.mjs')
        await activity('first', job => job.advance())
        await new Promise(resolve => setTimeout(resolve, 550))
        await activity('second', job => job.advance())
        assert.deepEqual(calls, ['start','finish','start','advance','finish'])
    "#,
    ]);
    check_stalled_pipe(command);
}
