#![cfg(unix)]
use nix::libc;

use clx::execution::{State, protocol::Session};
use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn clx() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_clx"));
    c.env_remove("CLX_PROTOCOL_VERSION")
        .env_remove("CLX_PROGRESS_FD")
        .env_remove("CLX_PARENT_ID")
        .env("CLX", env!("CARGO_BIN_EXE_clx"));
    c
}

#[test]
fn pipe_is_separate_and_arguments_are_not_parsed_as_host_flags() {
    let output = clx()
        .args([
            "run",
            "--",
            "sh",
            "-c",
            r#"
        printf '%s' "$1"
        printf '%s' '{"event":"finish","id":"root","outcome":"failure"}' >&2
        exit 37"#,
            "cmd",
            "--help",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(37));
    assert_eq!(output.stdout, b"--help");
    assert_eq!(
        output.stderr,
        br#"{"event":"finish","id":"root","outcome":"failure"}"#
    );
}

#[test]
fn unsupported_version_and_standalone_helpers_are_silent() {
    for version in ["", "999"] {
        let out = clx()
            .env("CLX_PROTOCOL_VERSION", version)
            .env("CLX_PROGRESS_FD", "1")
            .args(["start", "--id", "task", "Test"])
            .output()
            .unwrap();
        assert!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
    }
}

#[test]
fn nested_hosts_send_one_tree_and_keep_the_child_exit_code() {
    let path = std::env::temp_dir().join(format!("clx-test-{}.jsonl", std::process::id()));
    let out = clx()
        .arg("run")
        .arg("--events")
        .arg(&path)
        .args([
            "--",
            "sh",
            "-c",
            r#"
        "$CLX" start --id check "Checks"
        export CLX_PARENT_ID=check
        "$CLX" run -- sh -c '
            "$CLX" start --id js --total 4 "Lint"
            "$CLX" advance js 2
            "$CLX" progress js 3 4
            "$CLX" message js "src/a.js:10 bad import"
            "$CLX" finish js failure
            exit 23'
        rc=$?
        "$CLX" finish check failure
        exit "$rc"
    "#,
        ])
        .output()
        .unwrap();
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(out.status.code(), Some(23));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("src/a.js:10 bad import"));
    assert!(stderr.contains("Checks · sh · Lint"), "{stderr}");
    let mut session = Session::new("test".into());
    session.feed(0, &bytes, |_| {});
    assert_eq!(session.rejected, 0);
    assert_eq!(session.run.depth(session.run.focus()), 3);
    assert_eq!(session.run.focus().label, "Lint");
}

#[test]
fn invalid_input_is_bounded_and_recovery_preserves_siblings() {
    let mut session = Session::new("test".into());
    session.feed(0, &vec![b'x'; 100_000], |_| panic!());
    let records = br#"
{"event":"start","id":"root","label":"spoof"}
{"event":"start","id":"a","label":"job","total":2}
{"event":"advance","id":"a"}
{"event":"advance","id":"a","by":18446744073709551615}
{"event":"start","id":"a","parent":"a","label":"cycle"}
{"event":"start","id":"b","parent":"missing","label":"orphan"}
{"event":"finish","id":"root","outcome":"success"}
{"event":"message","id":"a","message":"still running"}
{"event":"start","id":"b","label":"sibling"}
{"event":"finish","id":"b","outcome":"success"}
{"event":"message","id":"b","message":"too late"}
"#;
    for chunk in records.chunks(7) {
        session.feed(1, chunk, |_| {});
    }
    assert_eq!(session.rejected, 7);
    assert_eq!(session.run.root().state, State::Running);
    assert_eq!(session.run.activities[&2].count.as_ref().unwrap().done, 1);
    assert_eq!(session.run.activities[&3].state, State::Done);
}

#[test]
fn inherited_writer_does_not_keep_host_alive() {
    let start = Instant::now();
    let status = clx()
        .args([
            "run",
            "--",
            "sh",
            "-c",
            "sleep 3 </dev/null >/dev/null 2>&1 & exit 0",
        ])
        .stdin(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn cancellation_reaches_the_running_command() {
    let mut host = clx()
        .args(["run", "--", "sh", "-c", "echo ready; exec sleep 10"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(host.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "ready\n");
    // SAFETY: the pid is our own unreaped child.
    assert_eq!(unsafe { libc::kill(host.id() as i32, libc::SIGINT) }, 0);
    assert_eq!(host.wait().unwrap().code(), Some(130));
}

#[test]
fn concurrent_helpers_keep_records_atomic() {
    let output = clx()
        .args([
            "run",
            "--",
            "sh",
            "-ec",
            r#"
        for job in one two three four; do
            (
                "$CLX" start --id "$job" --total 8 "$job"
                for i in 1 2 3 4 5 6 7 8; do "$CLX" advance "$job"; done
                "$CLX" finish "$job"
            ) &
        done
        wait
        echo result
    "#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"result\n");
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(
        log.contains("4/4 activities completed") && !log.contains("invalid"),
        "{log}"
    );
}

#[test]
fn command_not_found_matches_shell_status() {
    let output = clx()
        .args(["run", "--", "/nonexistent/clx-test-missing-command"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(127));
}

#[test]
fn progress_cannot_change_a_successful_exit() {
    let out = clx()
        .args([
            "run",
            "--",
            "sh",
            "-ec",
            r#"
        "$CLX" start --id optional "optional check"
        "$CLX" finish optional failure
        exit 0
    "#,
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("0/1 activities completed"));
}

#[test]
fn byte_counts_are_scaled_and_clear_when_a_download_finishes() {
    let mut session = Session::new("bootstrap".into());
    session.feed(
        0,
        br#"{"event":"start","id":"fd","label":"fd","total":2097152,"unit":"bytes"}
{"event":"advance","id":"fd","by":1048576}
"#,
        |_| {},
    );
    let rows = clx::execution::render::frame(&session.run, 0, 80, 12, false);
    assert!(rows[1].contains("1.0/2.0 MiB"));
    assert!(rows[1].contains("━"));
    session.feed(
        1,
        br#"{"event":"advance","id":"fd","by":1048576}
{"event":"message","id":"fd","message":"extract"}
"#,
        |_| {},
    );
    let rows = clx::execution::render::frame(&session.run, 1, 80, 12, false);
    assert!(rows[1].contains("extract"));
    assert!(!rows[1].contains("MiB") && !rows[1].contains("━"));
}

#[test]
fn finished_counts_only_survive_in_history() {
    let mut session = Session::new("Build".into());
    session.feed(
        0,
        br#"{"event":"start","id":"a","label":"Build","total":4}
{"event":"advance","id":"a","by":1}
"#,
        |_| {},
    );
    assert_eq!(session.run.percent(), Some(25));
    session.feed(
        1,
        br#"{"event":"finish","id":"a","outcome":"success"}
"#,
        |_| {},
    );
    assert_eq!(session.run.percent(), None);
    assert_eq!(session.run.activities[&2].count.as_ref().unwrap().done, 1);
}

#[test]
fn blockers_and_dependency_waits_are_live_states() {
    let mut session = Session::new("Build".into());
    session.feed(
        0,
        br#"{"event":"start","id":"a","label":"Compile"}
{"event":"start","id":"b","label":"Download"}
{"event":"waiting","id":"a","on":"b"}
"#,
        |_| {},
    );
    assert!(matches!(session.run.focus().state, State::Waiting { .. }));
    session.feed(
        1,
        br#"{"event":"blocked","id":"b","kind":"permission"}
"#,
        |_| {},
    );
    assert!(clx::execution::render::plain(&session.run, 1).contains("needs permission"));
    assert!(clx::execution::render::rex(&session.run).contains("blocked:kind=permission"));
    session.feed(
        2,
        br#"{"event":"resume","id":"b"}
{"event":"resume","id":"a"}
{"event":"waiting","id":"a","on":"a"}
"#,
        |_| {},
    );
    assert_eq!(session.run.focus().state, State::Running);
    assert_eq!(session.rejected, 1);
}

#[test]
fn jsonl_captures_real_exit_without_mixing_streams() {
    let path = std::env::temp_dir().join(format!("clx-live-{}.jsonl", std::process::id()));
    let out = clx()
        .args(["run", "--format", "jsonl", "--events"])
        .arg(&path)
        .args([
            "--",
            "sh",
            "-ec",
            r#"
        "$CLX" start --id build --total 2 Build
        "$CLX" advance build
        "$CLX" blocked build permission
        printf 'result'
        printf 'diagnostic' >&2
        sleep 1
        "$CLX" resume build
        "$CLX" finish build failure
        exit 19"#,
        ])
        .output()
        .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let snapshots = text
        .lines()
        .map(|s| serde_json::from_str::<serde_json::Value>(s).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(out.status.code(), Some(19));
    assert_eq!(out.stdout, b"result");
    assert_eq!(out.stderr, b"diagnostic");
    assert!(snapshots.iter().any(|s| s["requires_human"] == true));
    let end = snapshots.last().unwrap();
    assert_eq!(end["schema"], "clx.run.v1");
    assert_eq!(end["simulated"], false);
    assert_eq!(end["exit_code"], 19);
    assert_eq!(end["activities"][0]["state"], "failed");
    assert_eq!(end["rejected"], 0);
}

#[test]
fn cancellation_stops_a_worker_that_outlives_the_shell() {
    let mut host = clx()
        .args([
            "run",
            "--",
            "sh",
            "-c",
            r#"
            sh -c 'trap "" TERM; echo ready; sleep 4; echo survived' &
            wait
        "#,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(host.stdout.take().unwrap()).lines();
    assert_eq!(output.next().unwrap().unwrap(), "ready");
    // SAFETY: host is our unreaped child.
    assert_eq!(unsafe { libc::kill(host.id() as i32, libc::SIGTERM) }, 0);
    assert_eq!(host.wait().unwrap().code(), Some(143));
    assert!(output.next().is_none(), "worker survived cancellation");
}

#[test]
fn oversized_nested_labels_do_not_block_execution() {
    let link = std::env::temp_dir().join(format!("{}-{}", std::process::id(), "\"".repeat(220)));
    std::os::unix::fs::symlink("/bin/sh", &link).unwrap();
    let output = clx()
        .args(["run", "--", env!("CARGO_BIN_EXE_clx"), "run", "--"])
        .arg(&link)
        .args(["-c", "echo \"$CLX_PARENT_ID\""])
        .output()
        .unwrap();
    std::fs::remove_file(link).unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"root\n");
}

#[test]
fn launch_errors_have_a_final_snapshot() {
    for (program, code) in [
        ("/clx-missing-command", 127),
        ("/", 126),
        ("/bin/sh/tool", 2),
    ] {
        let path =
            std::env::temp_dir().join(format!("clx-launch-{}-{code}.jsonl", std::process::id()));
        let out = clx()
            .args(["run", "--format", "jsonl", "--events"])
            .arg(&path)
            .args(["--", program])
            .output()
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let snapshot: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(out.status.code(), Some(code));
        assert_eq!(snapshot["exit_code"], code);
        assert_eq!(snapshot["run"]["state"], "failed");
    }
}

#[test]
fn live_snapshots_cover_rejections_and_blocked_siblings() {
    let path = std::env::temp_dir().join(format!("clx-states-{}.jsonl", std::process::id()));
    let out = clx()
        .args(["run", "--format", "jsonl", "--events"])
        .arg(&path)
        .args([
            "--",
            "sh",
            "-ec",
            r#"
            "$CLX" start --id one First
            "$CLX" start --id two Second
            "$CLX" finish one failure
            "$CLX" blocked two permission
            sleep 0.5
            "$CLX" finish unknown
            sleep 0.5
            exit 1
        "#,
        ])
        .output()
        .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    assert_eq!(out.status.code(), Some(1));
    let snapshots: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for rejected in [0, 1] {
        assert!(
            snapshots.iter().any(|s| s["rejected"] == rejected
                && s["requires_human"] == true
                && s["focus_id"] == 2
                && s["exit_code"].is_null()),
            "{text}"
        );
    }
    assert!(
        snapshots
            .windows(2)
            .all(|pair| pair[0]["seq"].as_u64() < pair[1]["seq"].as_u64())
    );
    assert_eq!(snapshots.last().unwrap()["requires_human"], false);
}

#[test]
fn suspending_a_pipeline_stops_its_worker_until_resume() {
    use std::io::Write;
    let mut host = clx()
        .args([
            "run",
            "--format",
            "ci",
            "--",
            "sh",
            "-ec",
            "echo ready; read line; echo \"$line\"",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(host.stdout.take().unwrap()).lines();
    assert_eq!(lines.next().unwrap().unwrap(), "ready");
    let pid = host.id() as i32;
    // SAFETY: the host is this test's unreaped child.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTSTP) }, 0);
    let start = Instant::now();
    let mut status = 0;
    loop {
        // SAFETY: status is a writable int, pid is the host we spawned.
        let ret = unsafe { libc::waitpid(pid, &mut status, libc::WUNTRACED | libc::WNOHANG) };
        if ret == pid {
            assert!(libc::WIFSTOPPED(status));
            break;
        }
        if start.elapsed() > Duration::from_secs(4) {
            let _ = host.kill();
            panic!("host never stopped");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(lines.next().unwrap().unwrap()).unwrap());
    writeln!(host.stdin.take().unwrap(), "resumed").unwrap();
    let early = rx.recv_timeout(Duration::from_millis(250));
    // SAFETY: resume our stopped child before checking the result.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGCONT) }, 0);
    assert!(early.is_err(), "worker continued while stopped");
    assert_eq!(rx.recv_timeout(Duration::from_secs(4)).unwrap(), "resumed");
    assert!(host.wait().unwrap().success());
}

#[test]
fn inspect_ignores_partial_tail_and_keeps_command_output_private() {
    let file = std::env::temp_dir().join(format!("clx-inspect-{}", std::process::id()));
    let out=clx().args(["run","--format","jsonl","--events"]).arg(&file)
        .args(["--","sh","-c",r#""$CLX" start --id job Worker; "$CLX" retry job; echo secret >&2; "$CLX" finish job failure; exit 7"#])
        .output().unwrap();
    assert_eq!(out.status.code(), Some(7));
    use std::io::Write;
    std::fs::File::options()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(b"{")
        .unwrap();
    let out = clx()
        .arg("inspect")
        .arg(&file)
        .arg("--json")
        .output()
        .unwrap();
    std::fs::remove_file(file).unwrap();
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["exit_code"], 7);
    assert_eq!(report["report"]["retries"], 1);
    assert_eq!(report["report"]["failures"], 1);
    assert!(!report.to_string().contains("secret"));
}

#[test]
fn inspect_keeps_blockers_when_the_run_has_many_jobs() {
    let file = std::env::temp_dir().join(format!("clx-many-{}", std::process::id()));
    let mut activities = (2..=50)
        .map(|id| serde_json::json!({"id":id,"state":"running"}))
        .collect::<Vec<_>>();
    activities.push(serde_json::json!({"id":51,"state":"blocked","kind":"auth"}));
    activities.push(serde_json::json!({"id":52,"state":"done"}));
    let live = serde_json::json!({"schema":"clx.run.v1","activities":activities,
        "requires_human":true,"exit_code":null,"focus_id":51,
        "report":{"stalls":[{"id":50,"idle_s":20}]}});
    std::fs::write(&file, format!("{live}\n")).unwrap();
    let out = clx()
        .arg("inspect")
        .arg(&file)
        .arg("--json")
        .output()
        .unwrap();
    std::fs::remove_file(file).unwrap();
    assert!(out.status.success(), "{out:?}");
    let data: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let jobs = data["activities"].as_array().unwrap();
    assert_eq!(jobs.len(), 32);
    assert_eq!(data["omitted"], 18);
    assert_eq!(data["requires_human"], true);
    assert_eq!(jobs[0]["id"], 51);
    assert_eq!(jobs[1]["id"], 50);
}

#[test]
fn inspect_keeps_longest_pause_after_recovery_leaves_recent_history() {
    let file = std::env::temp_dir().join(format!("clx-recovered-{}", std::process::id()));
    let report = serde_json::json!({
        "schema":"clx.run.v1","activities":[],"exit_code":0,
        "report":{"stalls":[],"recent":[],"longest_pause":{"path":"host → llvm","idle_s":41}}
    });
    std::fs::write(&file, format!("{report}\n")).unwrap();
    let out = clx().arg("inspect").arg(&file).output().unwrap();
    std::fs::remove_file(file).unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("Longest pause  host → llvm  41s idle")
    );
}

#[test]
fn failure_inspection_expands_paths_without_command_output() {
    let path = std::env::temp_dir().join(format!("clx-failures-{}.jsonl", std::process::id()));
    let out = clx()
        .args(["run", "--format", "jsonl", "--events"])
        .arg(&path)
        .args([
            "--",
            "sh",
            "-c",
            r#"
            "$CLX" start --id host mac-ci
            "$CLX" start --id job --parent host Health
            "$CLX" message job "port unavailable"
            echo private >&2
            "$CLX" finish job failure
            "$CLX" finish host
            exit 7"#,
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7));
    let text = clx()
        .arg("inspect")
        .arg(&path)
        .arg("--failures")
        .output()
        .unwrap();
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.contains("mac-ci → Health") && text.contains("port unavailable"),
        "{text}"
    );
    let out = clx()
        .arg("inspect")
        .arg(&path)
        .args(["--json", "--failures"])
        .output()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    let data: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(data["activities"].as_array().unwrap().len(), 1);
    assert_eq!(data["activities"][0]["path"], "mac-ci → Health");
    assert_eq!(
        data["report"]["recent_failures"][0]["detail"],
        "port unavailable"
    );
    assert!(data["action"].as_str().unwrap().contains("stderr"));
    assert!(!data.to_string().contains("private"));
}

#[test]
fn narrow_rows_keep_counts_and_tall_frames_fit_more_work() {
    let mut session = Session::new("run".into());
    for i in 0..10 {
        let start = serde_json::json!({"event":"start","id":format!("job{i}"),"label":"a very long package name that needs truncation","total":123});
        session.feed(0, format!("{start}\n").as_bytes(), |_| {});
    }
    let narrow = clx::execution::render::frame(&session.run, 1, 34, 24, false);
    assert!(narrow[1].contains("0/123"), "{narrow:?}");
    assert!(
        narrow
            .iter()
            .all(|line| console::measure_text_width(line) < 34)
    );
    let tall = clx::execution::render::frame(&session.run, 1, 100, 48, false);
    assert_eq!(tall.len(), 11);
}

#[test]
fn inspect_prioritizes_recent_live_failures_over_a_stall() {
    let path = std::env::temp_dir().join(format!("clx-live-failure-{}", std::process::id()));
    let activities: Vec<_> = (2..=131)
        .map(|id| serde_json::json!({"id":id,"state":"failed","changed_at":1,"label":"work"}))
        .collect();
    let live = serde_json::json!({"schema":"clx.run.v1","run":{"state":"running"},
        "activities":activities,"report":{"failure_ids":(4..=131).rev().collect::<Vec<_>>(),"stalls":[{"id":132}]}});
    std::fs::write(&path, format!("{live}\n")).unwrap();
    let out = clx()
        .arg("inspect")
        .arg(&path)
        .args(["--failures", "--json"])
        .output()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    let data: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(data["activities"][0]["id"], 131);
    assert_eq!(data["activities"][127]["id"], 4);
    assert_eq!(data["omitted"], 2);
    assert!(data["action"].as_str().unwrap().contains("failed step"));
}

#[test]
fn successful_run_keeps_optional_failures_without_retry_advice() {
    let path = std::env::temp_dir().join(format!("clx-optional-{}", std::process::id()));
    let snapshot = serde_json::json!({"schema":"clx.run.v1","run":{"state":"done"},"exit_code":0,
        "activities":[{"id":2,"state":"failed","changed_at":1,"label":"optional check"}]});
    std::fs::write(&path, format!("{snapshot}\n")).unwrap();
    let out = clx()
        .arg("inspect")
        .arg(&path)
        .args(["--failures", "--json"])
        .output()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    let data: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(data["activities"][0]["path"], "optional check");
    assert!(data["action"].is_null());
}

#[test]
fn ci_lines_have_a_bar_only_while_the_total_is_known() {
    use clx::execution::{protocol::Session, render};
    let mut session = Session::new("run".into());
    let mut feed = |line: &str| {
        session.feed(1, format!("{line}\n").as_bytes(), |_| {});
        render::ci(&session.run, 1)
    };
    let line = feed(r#"{"event":"start","id":"a","label":"build","total":4}"#);
    assert!(line.contains("░░░░░░░░░░░░░░░   0%"), "{line}");
    let line = feed(r#"{"event":"progress","id":"a","done":2,"total":4}"#);
    assert!(line.contains("███████░░░░░░░░  50%"), "{line}");
    let line = feed(r#"{"event":"finish","id":"a","outcome":"success"}"#);
    assert!(!line.contains('%') && !line.contains('░'), "{line}");
}
