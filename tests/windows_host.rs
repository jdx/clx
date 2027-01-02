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
