//! Use a separate process so the tests exercise descriptor inheritance and
//! the real global output settings without mutating the test runner.
#![cfg(unix)]

use clx::execution::{State, protocol::Session};
use clx::progress::{ProgressJobBuilder, ProgressOutput, ProgressStatus, pipe};
use std::process::Command;

#[test]
fn producer() {
    let Ok(mode) = std::env::var("CLX_TEST_MODE") else {
        return;
    };
    if mode == "disabled" {
        assert!(!pipe::attach());
        return;
    }
    assert!(pipe::attach());
    if mode == "nested" {
        for name in ["First", "Second"] {
            let mut command = Command::new("sh");
            command.args(["-c", "exit 0"]);
            assert_eq!(clx::execution::Host::new(name).run(command).unwrap(), 0);
        }
        return;
    }
    if mode == "early" {
        for status in [ProgressStatus::Hide, ProgressStatus::Pending] {
            let parent = ProgressJobBuilder::new()
                .activity("Parent")
                .status(status)
                .start();
            let blank = parent.add(
                ProgressJobBuilder::new()
                    .activity("  ")
                    .status(ProgressStatus::Pending)
                    .build(),
            );
            let child = blank.add(ProgressJobBuilder::new().activity("Child").build());
            parent.update();
            parent.set_status(ProgressStatus::Running);
            child.set_status(ProgressStatus::Done);
            parent.set_status(ProgressStatus::Done);
        }
        clx::progress::stop();
        return;
    }
    let parent = ProgressJobBuilder::new()
        .activity("Verify")
        .progress_total(2)
        .start();
    let private = parent.add(
        ProgressJobBuilder::new()
            .prop("message", "private stage")
            .build(),
    );
    let child = private.add(
        ProgressJobBuilder::new()
            .activity("Lint")
            .status(ProgressStatus::Hide)
            .build(),
    );
    child.set_status(ProgressStatus::Running);
    child.message("private message");
    child.prop("path", "private path");
    child.start_operations(3);
    child.activity_message("Checking cache");
    child.next_operation();
    child.progress_total(10);
    child.progress_total(0);
    child.progress_total(10);
    child.progress_current(5);
    child.next_operation();
    child.activity_message("checking sources");
    child.println("diagnostic");
    parent.increment(1);
    parent.update();
    child.set_status(ProgressStatus::Failed);
    child.activity_message("too late");
    child.remove();
    parent.increment(1);
    parent.set_status(ProgressStatus::Done);
    let _private = ProgressJobBuilder::new()
        .prop("message", "private job")
        .start();
    clx::progress::set_output(ProgressOutput::Quiet);
    let _quiet = ProgressJobBuilder::new().activity("quiet job").start();
    clx::progress::stop();
}

#[test]
fn only_explicit_activity_data_leaves_the_child() {
    for mode in ["connected", "disabled", "early", "nested"] {
        let path =
            std::env::temp_dir().join(format!("clx-adapter-{}-{mode}.jsonl", std::process::id()));
        let out = Command::new(env!("CARGO_BIN_EXE_clx"))
            .args(["run", "--format", "agent", "--events"])
            .arg(&path)
            .arg("--")
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "producer", "--nocapture"])
            .env_remove("CLX_PROGRESS_FD")
            .env("CLX_TEST_MODE", mode)
            .env(
                "CLX_NO_PROGRESS",
                if mode == "disabled" { "1" } else { "0" },
            )
            .output()
            .unwrap();
        let events = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(out.status.success(), "{out:?}");
        if mode == "disabled" {
            assert!(events.is_empty());
            continue;
        }
        if mode == "nested" {
            let mut session = Session::new("Test".into());
            session.feed(0, events.as_bytes(), |_| {});
            assert_eq!(session.rejected, 0);
            assert_eq!(session.run.activities.len(), 3);
            assert_eq!(session.run.activities[&3].label, "Second");
            assert_eq!(session.run.activities[&3].state, State::Done);
            continue;
        }
        if mode == "early" {
            let mut session = Session::new("Test".into());
            session.feed(0, events.as_bytes(), |_| {});
            assert_eq!(session.rejected, 0);
            assert_eq!(session.run.activities.len(), 5);
            for id in [3, 5] {
                let child = &session.run.activities[&id];
                assert_eq!(child.label, "Child");
                assert_eq!(child.parent, Some(id - 1));
                assert_eq!(session.run.activities[&(id - 1)].state, State::Done);
            }
            continue;
        }
        assert!(!events.contains("private") && !events.contains("diagnostic"));
        assert!(String::from_utf8_lossy(&out.stderr).contains("diagnostic"));
        assert!(!out.stderr.contains(&0x1b));
        let mut session = Session::new("Test".into());
        let mut counts = Vec::new();
        session.feed(0, events.as_bytes(), |event| {
            if let pipe::Record::Progress { done, .. } = event {
                counts.push(*done);
            }
        });
        assert_eq!(counts, [0, 0, 0, 5, 1, 2]);
        assert_eq!(events.matches(r#""event":"reset""#).count(), 3);
        let before_finish = events.split(r#"{"event":"finish""#).next().unwrap();
        let mut mid = Session::new("Midway".into());
        mid.feed(0, before_finish.as_bytes(), |_| {});
        assert!(mid.run.activities[&3].count.is_none());
        assert_eq!(mid.run.activities[&3].detail, "checking sources");
        assert_eq!(session.rejected, 0);
        assert_eq!(session.run.activities.len(), 3);
        let child = session.run.focus();
        assert_eq!(child.state, State::Failed);
        assert_eq!(child.label, "Lint");
        assert_eq!(child.detail, "checking sources");
        assert_eq!(
            session.run.activities[&child.parent.unwrap()].label,
            "Verify"
        );
    }
}
