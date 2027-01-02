#![cfg(unix)]

use std::{fs, process::Command};

fn clx(dir: &std::path::Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_clx"));
    cmd.current_dir(dir)
        .env("CLX", env!("CARGO_BIN_EXE_clx"))
        .env("GITHUB_STEP_SUMMARY", dir.join("summary.md"))
        .env("GITHUB_RUN_ID", "1")
        .env_remove("CLX_SUMMARY")
        .env_remove("CLX_SUMMARY_HISTORY")
        .env_remove("CLX_NO_PROGRESS")
        .env_remove("CLX_HISTORY")
        .env_remove("CLX_PROGRESS_FD");
    cmd
}

#[test]
fn only_the_outermost_host_writes_a_summary_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
        "$CLX" start --id a build
        "$CLX" run -- sh -c 'echo private-output; exit 3'
        "$CLX" finish a failure
        exit 3
    "#;
    let args = ["run", "--format", "ci", "--", "sh", "-c", script];
    let quiet = clx(dir.path()).args(args).output().unwrap();
    assert_eq!(quiet.status.code(), Some(3), "{quiet:?}");
    assert!(!dir.path().join("summary.md").exists(), "off by default");

    fs::write(dir.path().join("summary.md"), "before\n").unwrap();
    let out = clx(dir.path())
        .env("CLX_SUMMARY", "1")
        .env("CLX_SUMMARY_HISTORY", dir.path().join("history"))
        .args(args)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let text = fs::read_to_string(dir.path().join("summary.md")).unwrap();
    assert!(
        text.starts_with("before\n\n\n### ❌ <code>sh</code> failed after"),
        "{text}"
    );
    assert_eq!(text.matches("###").count(), 1, "{text}");
    assert!(text.contains("<code>build</code> failed"), "{text}");
    assert!(text.contains("Exit code 3"));
    assert!(!text.contains("private"));
    assert!(
        !dir.path().join("history").exists(),
        "a failure is no baseline"
    );
}

#[test]
fn a_summary_that_cannot_be_written_does_not_fail_the_command() {
    let dir = tempfile::tempdir().unwrap();
    let out = clx(dir.path())
        .env("CLX_SUMMARY", "1")
        .env("GITHUB_STEP_SUMMARY", dir.path().join("missing/summary.md"))
        .args(["run", "--format", "ci", "--", "true"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("unable to write the job summary"));

    fs::write(dir.path().join("file"), "").unwrap();
    let out = clx(dir.path())
        .env("CLX_SUMMARY", "1")
        .env("CLX_SUMMARY_HISTORY", dir.path().join("file/history"))
        .args(["run", "--format", "ci", "--", "true"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("unable to keep this run") && !err.contains("job summary"),
        "{err}"
    );
    assert!(dir.path().join("summary.md").exists());
}
