use clx::execution::{Event, Run, State, demo, render};
use std::process::{Command, Output};

fn at(scenario: &str, time: u32) -> Run {
    let mut run = Run::default();
    for (t, event) in demo::scenario(scenario).unwrap().0 {
        if t > time {
            break;
        }
        run.apply(t, event);
    }
    run
}

fn demo(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_clx"))
        .arg("demo")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn dependency_wait_does_not_request_approval() {
    let run = at("fleet", 72);
    let data = render::snapshot(&run, 72);
    assert_eq!(data["unchanged_s"], 27);
    assert_eq!(data["requires_human"], false);
    assert_eq!(data["focus_id"], 2);
    assert_eq!(data["activities"][0]["on"], 4);
    assert!(render::plain(&run, 72).contains("182/312 MB"));
    assert_eq!(
        render::rex(&run),
        "\x1b]7501;state=working:app=clx:progress=25\x1b\\"
    );
    assert_eq!(at("fleet", 85).focus().state, State::Running);
}

#[test]
fn approval_is_a_distinct_state_in_every_view() {
    let run = at("build", 21);
    assert!(render::plain(&run, 21).contains("blocked"));
    assert_eq!(render::snapshot(&run, 21)["requires_human"], true);
    assert!(render::rex(&run).contains("blocked:kind=permission"));
    assert!(
        render::frame(&run, 21, 80, 24, false)
            .join(" ")
            .contains("approval required")
    );
    assert!(render::rex(&at("build", 27)).contains("working"));
}

#[test]
fn redraw_leaves_prior_output_intact_and_clears_finished_children() {
    for width in [40, 80, 120] {
        for name in ["fleet", "install", "build", "check"] {
            let mut terminal = vt100::Parser::new(
                std::num::NonZeroU16::new(24).unwrap(),
                std::num::NonZeroU16::new(width).unwrap(),
                0,
            );
            terminal.process(b"previous diagnostic\r\n");
            let trace = demo::scenario(name).unwrap();
            let end = trace.0.last().unwrap().0;
            let mut prev = 0;
            let mut run = Run::default();
            let mut events = trace.0.into_iter().peekable();
            for t in 0..=end {
                while events.peek().is_some_and(|e| e.0 == t) {
                    run.apply(t, events.next().unwrap().1);
                }
                let lines = render::frame(&run, t, width.into(), 24, true);
                assert!(lines.len() <= 7);
                assert!(
                    lines
                        .iter()
                        .all(|s| console::measure_text_width(s) < width as usize)
                );
                terminal.process(render::repaint(prev, &lines).as_bytes());
                prev = lines.len();
            }
            let screen = terminal.screen().contents();
            assert!(screen.starts_with("previous diagnostic"), "{screen}");
            assert!(
                !screen.contains("fetching") && !screen.contains("downloading"),
                "{screen}"
            );
            if name == "check" {
                assert!(
                    screen.contains("src/lib.rs:42") && screen.contains("E0308"),
                    "{screen}"
                );
            } else {
                assert!(screen.contains('✓'), "{screen}");
            }
        }
    }
}

#[test]
fn active_downloads_collapse_into_an_overflow_count() {
    let lines = render::frame(&at("install", 6), 6, 80, 24, false);
    assert_eq!(lines.len(), 7);
    assert!(lines.last().unwrap().contains("3 more"));
}

#[test]
fn terminal_controls_in_labels_cannot_reach_external_status() {
    let mut run = Run::default();
    run.apply(
        0,
        Event::Start {
            id: 1,
            parent: None,
            label: "demo\n\x1b]7501;state=error\x07\u{202e}".into(),
        },
    );
    let line = render::plain(&run, 0);
    assert!(!line.contains(char::is_control));
    assert!(!render::rex(&run).contains("error"));
}

#[test]
fn machine_output_is_opt_in_and_failure_preserves_the_diagnostic() {
    for mode in ["agent", "ci"] {
        let output = demo(&["check", "--format", mode]);
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let log = String::from_utf8(output.stderr).unwrap();
        assert_eq!(log.matches("E0308").count(), 1);
        assert!(!log.contains(['\r', '\x1b']));
    }
    let output = demo(&["fleet", "--format", "jsonl", "--at", "72"]);
    assert!(output.status.success() && output.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        render::snapshot(&at("fleet", 72), 72)
    );
}

#[test]
fn agent_output_stays_short_and_reports_recovery() {
    let output = demo(&["fleet", "--format", "agent"]);
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(log.lines().count() <= 9);
    assert!(
        log.contains("waiting") && log.contains("1:25  running") && log.contains("4 hosts healthy"),
        "{log}"
    );
}

#[test]
fn no_rex_sequences_in_captured_output() {
    let output = demo(&["fleet", "--format", "terminal", "--rex"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(!output.stderr.contains(&27));
}

#[test]
fn compact_terminals_preserve_focus_and_wrap_diagnostics() {
    let run = at("fleet", 72);
    let lines = render::frame(&run, 72, 80, 3, false);
    assert_eq!(lines.len(), 2);
    assert!(lines[1].contains(&run.focus().label), "{lines:?}");
    let lines = render::frame(&at("check", 100), 100, 10, 24, false);
    assert!(lines.concat().contains("src/lib.rs:42"), "{lines:?}");
    assert!(
        lines
            .iter()
            .all(|line| console::measure_text_width(line) < 10)
    );
}

#[test]
fn resized_frame_erases_only_its_reflowed_rows() {
    let mut screen = render::Screen::default();
    screen.redraw(vec!["one".into(), "1234567890abcdef".into()], (12, 40));
    let mut terminal = vt100::Parser::new(12.try_into().unwrap(), 8.try_into().unwrap(), 0);
    terminal.process(b"history\r\none\r\n1234567890abcdef");
    terminal.process(screen.redraw(vec!["done".into()], (12, 8)).as_bytes());
    assert_eq!(terminal.screen().contents(), "history\ndone");
    terminal.process(screen.redraw(Vec::new(), (12, 8)).as_bytes());
    assert_eq!(terminal.screen().contents(), "history");
}

#[test]
fn overflow_preserves_the_blocked_branch() {
    let mut run = Run::default();
    for (id, parent, label) in [
        (1, None, "run"),
        (2, Some(1), "A"),
        (3, Some(2), "a"),
        (4, Some(1), "B"),
        (5, Some(4), "b1"),
        (6, Some(4), "b2"),
        (7, Some(1), "C"),
        (8, Some(7), "approval"),
    ] {
        run.apply(
            0,
            Event::Start {
                id,
                parent,
                label: label.into(),
            },
        );
    }
    run.apply(
        1,
        Event::Update {
            id: 8,
            state: State::Blocked {
                kind: clx::execution::Blocker::Permission,
            },
            count: None,
            detail: String::new(),
        },
    );
    let rows = render::frame(&run, 2, 80, 24, false);
    let i = rows
        .iter()
        .position(|row| row.contains("approval"))
        .unwrap();
    assert!(rows[i - 1].ends_with(" C"), "{rows:?}");
    let compact = render::frame(&run, 2, 80, 3, false);
    assert!(
        compact[1].contains("approval  needs permission ‹ C"),
        "{compact:?}"
    );
}

#[test]
fn compact_focus_prioritizes_the_blocker_and_counts_each_job_once() {
    let mut run = Run::default();
    for (id, parent, label) in [
        (1, None, "run"),
        (2, Some(1), "Build"),
        (3, Some(2), "Compile dependencies for the release build"),
        (4, Some(3), "Lint"),
        (5, Some(4), "Child"),
        (6, Some(1), "Other"),
    ] {
        run.apply(
            0,
            Event::Start {
                id,
                parent,
                label: label.into(),
            },
        );
    }
    run.apply(
        1,
        Event::Update {
            id: 4,
            state: State::Blocked {
                kind: clx::execution::Blocker::Permission,
            },
            count: None,
            detail: String::new(),
        },
    );
    let short = render::frame(&run, 2, 40, 3, false);
    assert!(short[1].contains("Lint  needs permission"), "{short:?}");
    assert!(console::measure_text_width(&short[1]) < 40);
    let compact = render::frame(&run, 2, 100, 5, false);
    assert!(compact[1].contains("Other"), "{compact:?}");
    assert!(
        compact[2].contains("Lint  needs permission ‹ Compile"),
        "{compact:?}"
    );
    assert!(compact[3].contains("+ 1 more active"), "{compact:?}");
    run.apply(
        3,
        Event::Update {
            id: 3,
            state: State::Done,
            count: None,
            detail: String::new(),
        },
    );
    let done = render::frame(&run, 3, 100, 24, false).join("\n");
    assert_eq!(done.matches("Build").count(), 1, "{done}");
    assert!(
        !done.contains("Child") && done.contains("+ 1 more active"),
        "{done}"
    );
}

#[test]
fn compact_rows_explain_blockers_waits_and_failures_before_ancestry() {
    let mut run = Run::default();
    for (id, parent, label) in [
        (1, None, "run"),
        (2, Some(1), "Parent"),
        (3, Some(2), "Check"),
        (4, Some(1), "Fetch"),
    ] {
        run.apply(
            0,
            Event::Start {
                id,
                parent,
                label: label.into(),
            },
        );
    }
    for (state, detail, expected) in [
        (
            State::Blocked {
                kind: clx::execution::Blocker::Question,
            },
            "Use cache?",
            "Use cache?",
        ),
        (
            State::Waiting { on: 4 },
            "metadata",
            "Fetch idle 12s · metadata",
        ),
        (State::Failed, "invalid manifest", "invalid manifest"),
    ] {
        run.apply(
            2,
            Event::Update {
                id: 3,
                state,
                count: None,
                detail: detail.into(),
            },
        );
        let lines = render::frame(&run, 12, 80, 3, false);
        assert!(
            lines[1].contains(&format!("{expected} ‹ Parent")),
            "{lines:?}"
        );
    }
}
