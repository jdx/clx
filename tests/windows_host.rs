#![cfg(windows)]
use std::process::Command;

#[test]
fn native_host_keeps_output_and_accepts_local_helpers() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("progress.jsonl");
    let cli = env!("CARGO_BIN_EXE_clx");
    std::fs::write(
        dir.path().join("check.cmd"),
        r#"@echo off
"%CLX_EXE%" start --id check Tests || exit /b 1
"%CLX_EXE%" finish check || exit /b 1
echo result
"#,
    )
    .unwrap();
    let output = Command::new(cli)
        .current_dir(dir.path())
        .env("CLX_EXE", cli)
        .env_remove("CLX_PROGRESS_SLOT")
        .args(["run", "--format", "jsonl", "--events"])
        .arg(&file)
        .args(["--", "cmd.exe", "/d", "/c", "check.cmd"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "result");
    let events = std::fs::read_to_string(&file).unwrap();
    let last: serde_json::Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
    assert_eq!(last["activities"][0]["label"], "Tests");
    assert_eq!(last["activities"][0]["state"], "done");
    assert_eq!(last["exit_code"], 0);
}

#[test]
fn windows_preserves_full_exit_codes_and_records_launch_failures() {
    for (argv, code) in [
        (vec!["cmd.exe", "/d", "/c", "exit", "3010"], 3010),
        (vec!["missing-clx-test-command-783f2c.exe"], 127),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("progress.jsonl");
        let output = Command::new(env!("CARGO_BIN_EXE_clx"))
            .env_remove("CLX_PROGRESS_SLOT")
            .args(["run", "--format", "jsonl", "--events"])
            .arg(&file)
            .arg("--")
            .args(argv)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        let events = std::fs::read_to_string(file).unwrap();
        let last: serde_json::Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
        assert_eq!(last["exit_code"], code);
        assert_eq!(last["run"]["state"], "failed");
    }
}

#[test]
fn missing_slot_does_not_break_a_valid_helper() {
    let invoke = |id: &str| {
        Command::new(env!("CARGO_BIN_EXE_clx"))
            .env("CLX_PROGRESS_SLOT", "00000000000000000000000000000000")
            .env("CLX_PROTOCOL_VERSION", "1")
            .args(["start", "--id", id, "Tests"])
            .output()
            .unwrap()
            .status
    };
    assert!(invoke("valid").success());
    assert!(!invoke("bad id").success());
}
