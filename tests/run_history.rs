#![cfg(unix)]

use serde_json::Value;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    process::Command,
    time::{Duration, Instant},
};

fn cli(home: &std::path::Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_clx"));
    cmd.current_dir(home)
        .env("CLX_HISTORY_DIR", home.join("history"))
        .env("CLX", env!("CARGO_BIN_EXE_clx"))
        .env_remove("CLX_NO_PROGRESS")
        .env_remove("CLX_HISTORY")
        .env_remove("CLX_PROGRESS_FD");
    cmd
}

fn json(home: &std::path::Path, args: &[&str]) -> Value {
    let result = cli(home).args(args).arg("--json").output().unwrap();
    assert!(result.status.success(), "{result:?}");
    serde_json::from_slice(&result.stdout).unwrap()
}

#[test]
fn nested_snapshots_keep_metrics_outcomes_and_public_data_only() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    for n in ["4", "9"] {
        let result = cli(home)
            .env("N", n)
            .args([
                "run",
                "--history",
                "--format",
                "agent",
                "--",
                "sh",
                "-ec",
                r#"
            "$CLX" start --id lint lint
            "$CLX" start --id compile --parent lint compile
            "$CLX" metrics compile built hits="$N" misses=1
            "$CLX" finish compile cached
            "$CLX" finish lint
            echo private-output
            echo private-diagnostic >&2
        "#,
                "private-arg",
            ])
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert_eq!(result.stdout, b"private-output\n");
    }
    let rows = json(home, &["ls"]);
    assert_eq!(rows.as_array().unwrap().len(), 2);
    let id = rows[0]["id"].as_str().unwrap();
    let relative = fs::read_dir(home.join("history"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join(format!("{id}.jsonl"));
    let via_path = json(
        home,
        &[
            "explain",
            relative.strip_prefix(home).unwrap().to_str().unwrap(),
        ],
    );
    assert_eq!(via_path["baseline_id"], rows[1]["id"]);
    let data = json(home, &["inspect", id, "--slowest", "2"]);
    assert_eq!(data["run_id"], id);
    assert_eq!(data["rejected"], 0);
    assert_eq!(data["report"]["measurements"][0]["result"], "cached");
    assert_eq!(data["report"]["measurements"][0]["metrics"]["hits"], 9);
    let changes = json(home, &["compare", "--last", "--previous"]);
    assert_eq!(json(home, &["compare", "--previous"]), changes);
    assert!(
        changes["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["path"] == "lint → compile" && c["metric"] == "hits" && c["delta"] == 5)
    );
    let output = cli(home).args(["replay", "--last"]).output().unwrap();
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("lint → compile")
    );
    let files = fs::read_dir(home.join("history"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    for entry in fs::read_dir(files).unwrap() {
        let file = entry.unwrap().path();
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o077, 0);
        assert!(!fs::read_to_string(file).unwrap().contains("private-"));
    }
    let other = home.join("other");
    fs::create_dir(&other).unwrap();
    let result = cli(home)
        .current_dir(other)
        .args(["ls", "--json"])
        .output()
        .unwrap();
    assert_eq!(result.stdout, b"[]\n");
}

#[test]
fn watch_returns_on_real_block_and_does_not_answer_the_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let mut child = cli(home)
        .args([
            "run",
            "--history",
            "--format",
            "agent",
            "--",
            "sh",
            "-ec",
            r#"
        "$CLX" start --id deploy Deploy
        "$CLX" blocked deploy permission
        touch ready
        for i in 1 2 3 4 5 6 7 8 9 10; do test -f approved && break; sleep .5; done
        "$CLX" resume deploy
        "$CLX" finish deploy failure
        exit 7
    "#,
        ])
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !home.join("ready").exists() {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }
    let row = json(home, &["watch", "--until", "blocked,failed,finished"]);
    assert_eq!(row["state"], "blocked");
    assert_eq!(row["reason"], "permission");
    assert_eq!(row["requires_human"], true);
    assert!(row["action"].as_str().unwrap().contains("operator"));
    assert!(child.try_wait().unwrap().is_none());
    let replay = cli(home).args(["replay", "--last"]).output().unwrap();
    assert!(String::from_utf8_lossy(&replay.stdout).contains("needs permission"));
    fs::write(home.join("approved"), "").unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(7));
    let row = json(home, &["watch", "--until", "finished"]);
    assert_eq!(row["exit_code"], 7);
    assert_eq!(row["state"], "finished");
    assert_eq!(
        json(home, &["inspect", "--last", "--failures"])["activities"][0]["label"],
        "Deploy"
    );
}

#[test]
fn history_is_opt_in_and_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    assert!(
        cli(home)
            .args(["run", "--", "true"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!home.join("history").exists());
    for _ in 0..22 {
        assert!(
            cli(home)
                .env("CLX_HISTORY", "1")
                .args(["run", "--", "true"])
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    assert_eq!(json(home, &["ls"]).as_array().unwrap().len(), 20);
}

#[test]
fn interrupted_recordings_do_not_leave_watchers_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let sample = serde_json::json!({
        "schema": "clx.run.v1", "seq": 1, "run_id": "00000000000000000000000000000001",
        "run": {"label": "build", "state": "running"},
        "activities": [], "report": {}, "elapsed_s": 1,
        "padding": "a".repeat(16384),
    });
    fs::write(home.join("sample.jsonl"), format!("{sample}\n{{\"seq\":2")).unwrap();
    let result = cli(home)
        .args(["watch", "sample.jsonl", "--until", "finished"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("interrupted"));
}

#[test]
fn invalid_extensions_do_not_advance_state_or_destroy_good_samples() {
    use clx::execution::protocol::Session;
    let mut session = Session::new("root".into());
    session.feed(
        0,
        br#"{"event":"start","id":"step","label":"check"}
{"event":"message","id":"step","message":"ok","metrics":{"hits":2}}
{"event":"message","id":"step","message":"bad","metrics":{"elapsed_ms":999}}
{"event":"message","id":"step","message":"bad","metrics":{"not an identifier":3}}
{"event":"finish","id":"step","outcome":"failure","result":"skipped"}
"#,
        |_| {},
    );
    assert_eq!(session.rejected, 3);
    let snapshot = session.snapshot(0);
    assert_eq!(snapshot["activities"][0]["metrics"]["hits"], 2);
    assert_eq!(snapshot["activities"][0]["state"], "running");
    session.feed(
        1,
        br#"{"event":"reset","id":"step"}
{"event":"finish","id":"step","outcome":"success","result":"skipped"}
"#,
        |_| {},
    );
    let snapshot = session.snapshot(1);
    assert!(snapshot["activities"][0]["metrics"].is_null());
    assert_eq!(snapshot["activities"][0]["result"], "skipped");
}

#[test]
fn live_readers_wait_for_a_complete_sample_without_taking_the_writer_lock() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let mut file = fs::File::create(home.join("live.jsonl")).unwrap();

    let mut reader = cli(home)
        .args(["watch", "live.jsonl", "--until", "finished", "--json"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(reader.try_wait().unwrap().is_none());
    file.try_lock().unwrap();
    file.write_all(br#"{"schema":"clx.run.v1","#).unwrap();
    std::thread::sleep(Duration::from_millis(1250));
    assert!(reader.try_wait().unwrap().is_none());
    file.write_all(b"\"exit_code\":0}\n").unwrap();
    let result = reader.wait_with_output().unwrap();
    assert!(result.status.success());
    let data: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(data["exit_code"], 0);
}

#[test]
fn waiting_target_changes_are_visible_in_replay() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let mut samples = String::new();
    for on in [2, 3] {
        let data = serde_json::json!({
            "schema": "clx.run.v1", "seq": on, "elapsed_s": 1,
            "run": {"label": "ci"}, "focus_id": 4,
            "activities": [
                {"id": 2, "label": "compile", "state": "running"},
                {"id": 3, "label": "lint", "state": "running"},
                {"id": 4, "label": "package", "state": "waiting", "on": on}
            ]
        });
        samples.push_str(&format!("{data}\n"));
    }
    fs::write(home.join("wait.jsonl"), samples).unwrap();
    let output = cli(home).args(["replay", "wait.jsonl"]).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("waiting for #2 compile"), "{text}");
    assert!(text.contains("waiting for #3 lint"), "{text}");
}

#[test]
fn legacy_report_and_full_width_counter_delta() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    for (name, hits) in [("old.jsonl", u64::MAX), ("new.jsonl", 0)] {
        let snapshot = serde_json::json!({
            "schema": "clx.run.v1",
            "activities": [{"id": 1, "label": "build", "metrics": {"hits": hits}}],
            "report": {"slowest": [{"path":"build","elapsed_s":8},{"path":"lint","elapsed_s":1}]}
        });
        fs::write(home.join(name), format!("{snapshot}\n")).unwrap();
    }
    let explanation = json(home, &["explain", "old.jsonl"]);
    assert_eq!(explanation["timing_incomplete"], true);
    assert_eq!(explanation["slowest_leaf"]["elapsed_ms"], 8000);
    let snapshot = json(home, &["inspect", "old.jsonl", "--slowest", "1"]);
    assert_eq!(
        snapshot["report"]["slowest"],
        serde_json::json!([{"path":"build","elapsed_s":8}])
    );
    let output = cli(home)
        .args(["compare", "new.jsonl", "old.jsonl", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let comparison = String::from_utf8(output.stdout).unwrap();
    assert!(
        comparison.contains(r#""delta":-18446744073709551615"#),
        "{comparison}"
    );
    assert!(!comparison.contains(r#""metric":"elapsed_ms""#));
}

#[test]
fn compare_keeps_literal_arrows_separate_from_parent_paths() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    for (name, flat, nested) in [("old.jsonl", 1, 9), ("new.jsonl", 4, 6)] {
        let snapshot = serde_json::json!({
            "schema": "clx.run.v1",
            "activities": [
                {"id": 1, "label": "build → compile", "metrics": {"hits": flat}},
                {"id": 2, "label": "build"},
                {"id": 3, "label": "compile", "parent": 2, "metrics": {"hits": nested}},
                {"id": 4, "label": "compile", "parent": 2, "metrics": {"hits": 1}}
            ]
        });
        fs::write(home.join(name), format!("{snapshot}\n")).unwrap();
    }
    let changes = json(home, &["compare", "new.jsonl", "old.jsonl"]);
    let rows = changes["changes"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(
        |r| r["components"] == serde_json::json!(["build", "compile"])
            && r["delta"] == -3
            && r["current"] == 7
    ));
    assert!(
        rows.iter()
            .any(|r| r["components"] == serde_json::json!(["build → compile"]) && r["delta"] == 3)
    );
}

#[test]
fn explain_skips_failed_baselines_and_quiet_ignores_heartbeats() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    for code in ["0", "2", "0"] {
        let out = cli(home)
            .env("STATUS", code)
            .args([
                "run",
                "--history",
                "--",
                "sh",
                "-ec",
                r#""$CLX" start --id a Test; "$CLX" finish a; exit "$STATUS""#,
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code.parse().unwrap()));
    }
    let runs = json(home, &["ls"]);
    let explain = json(home, &["explain", "--last"]);
    assert_eq!(explain["baseline_id"], runs[2]["id"]);
    assert!(explain["previous_ms"].is_number());

    use clx::execution::protocol::Session;
    let mut session = Session::new("run".into());
    session.feed(
        1,
        b"{\"event\":\"start\",\"id\":\"a\",\"label\":\"Compile\"}\n",
        |_| {},
    );
    for time in [2, 24, 33] {
        session.feed(
            time,
            b"{\"event\":\"message\",\"id\":\"a\",\"message\":\"same\\n\"}\n",
            |_| {},
        );
    }
    let data = session.snapshot(33);
    assert_eq!(data["report"]["quiet_ms"], 31000);
    assert_eq!(data["activities"][0]["start_ms"], 1000);
    std::fs::write(home.join("quiet"), format!("{data}\n")).unwrap();
    let report = json(home, &["watch", "quiet", "--until", "quiet"]);
    assert_eq!(report["matched"], "quiet");
    assert_eq!(report["dependencies"]["quiet_ms"], 31000);
    assert_eq!(report["requires_human"], false);
}

#[test]
fn a_running_command_is_found_from_another_directory() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let (work, other) = (home.join("work"), home.join("other"));
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&other).unwrap();
    assert_eq!(json(home, &["ps"]), serde_json::json!([]));
    let mut child = cli(home)
        .current_dir(&work)
        .args(["run", "--history", "--format", "agent", "--", "sh", "-ec"])
        .arg(r#""$CLX" start --id build Build; for _ in $(seq 400); do [ -e done ] && break; sleep .05; done; "$CLX" finish build"#)
        .spawn()
        .unwrap();
    let from = |args: &[&str]| -> Value {
        let out = cli(home)
            .current_dir(&other)
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let start = Instant::now();
    let row = loop {
        let rows = from(&["ps"]);
        if rows[0]["working"][0] == "Build" {
            break rows[0].clone();
        }
        assert!(start.elapsed() < Duration::from_secs(10), "{rows}");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(row["state"], "running");
    assert_eq!(row["pid"], child.id());
    assert!(row["cwd"].as_str().unwrap().ends_with("/work"));
    let id = row["run_id"].as_str().unwrap();
    assert_eq!(from(&["inspect", id])["activities"][0]["key"], "build");
    fs::write(work.join("done"), "").unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(from(&["ps"]), serde_json::json!([]));
    assert_eq!(from(&["ls"]), serde_json::json!([]));
    assert_eq!(from(&["ls", "--all"])[0]["id"], id);
    assert_eq!(from(&["watch", id])["exit_code"], 0);
}

#[test]
fn a_failure_comes_with_the_end_of_its_log() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let run = cli(home)
        .args(["run", "--history", "--format", "agent", "--", "sh", "-c"])
        .arg(
            r#""$CLX" start --id test test
            "$CLX" start --id unit --parent test unit
            "$CLX" message unit "1 failed"
            "$CLX" finish unit failure
            printf 'first\nassertion failed\n' > "my log"
            "$CLX" finish test failure --log "my log"
            exit 1"#,
        )
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(1), "{run:?}");
    let out = json(home, &["failure", "--last", "--lines", "1"]);
    let failures = out["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1, "the step, not the task around it: {out}");
    assert_eq!(failures[0]["path"], "test → unit");
    // The task is still named, since it can have failed for another reason.
    assert_eq!(out["around"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(out["around"][0]["path"], "test");
    assert!(
        out["around"][0]["log"]
            .as_str()
            .unwrap()
            .ends_with("my log")
    );
    assert_eq!(failures[0]["detail"], "1 failed");
    assert_eq!(
        failures[0]["output"],
        serde_json::json!(["assertion failed"])
    );
    // A copied recording can name any file, so its logs are not read.
    let id = out["run_id"].as_str().unwrap();
    let history = fs::read_dir(home.join("history"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    fs::copy(
        history.path().join(format!("{id}.jsonl")),
        home.join("copy.jsonl"),
    )
    .unwrap();
    let out = json(home, &["failure", "copy.jsonl"]);
    assert!(out["failures"][0]["output"].is_null());
    let note = out["failures"][0]["note"].as_str().unwrap();
    assert!(note.contains("in the history here"), "{note}");
    assert!(
        out["failures"][0]["log"]
            .as_str()
            .unwrap()
            .ends_with("my log")
    );
    fs::write(home.join("my log"), "a later run\n").unwrap();
    let later = json(home, &["failure", "--last"]);
    assert_eq!(later["failures"].as_array().unwrap().len(), 1, "{later}");
    assert!(later["failures"][0]["output"].is_null(), "{later}");
    assert_eq!(
        later["failures"][0]["note"],
        "the log changed after the step ended"
    );
    // Replaced right after the finish, while the run still goes on.
    let script = r#""$CLX" start --id test test
        echo mine > quick
        "$CLX" finish test failure --log quick; echo other > quick; exit 1"#;
    cli(home)
        .args([
            "run",
            "--history",
            "--format",
            "agent",
            "--",
            "sh",
            "-c",
            script,
        ])
        .output()
        .unwrap();
    let quick = json(home, &["failure", "--last"]);
    assert_eq!(quick["failures"].as_array().unwrap().len(), 1, "{quick}");
    assert!(quick["failures"][0]["output"].is_null(), "{quick}");
    assert_eq!(
        quick["failures"][0]["note"],
        "the log changed after the step ended"
    );
    assert!(
        quick["failures"][0]["log"]
            .as_str()
            .unwrap()
            .ends_with("quick")
    );
}

#[test]
fn every_failed_task_around_a_step_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let script = r#"p=root
        for i in 1 2 3 4 5 6 7 8 9; do "$CLX" start --id t$i --parent $p t$i; p=t$i; done
        "$CLX" start --id step --parent t9 step; "$CLX" finish step failure
        for i in 9 8 7 6 5 4 3 2 1; do "$CLX" finish t$i failure; done; exit 1"#;
    cli(home)
        .args([
            "run",
            "--history",
            "--format",
            "agent",
            "--",
            "sh",
            "-c",
            script,
        ])
        .output()
        .unwrap();
    let out = json(home, &["failure", "--last"]);
    assert_eq!(out["failures"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(out["around"].as_array().unwrap().len(), 9, "{out}");
    assert_eq!(out["omitted"], 0);
}
