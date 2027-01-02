#![cfg(unix)]
use nix::libc;

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};

#[derive(PartialEq)]
enum Action {
    Cancel,
    Resume,
    Wait,
    Shell,
    Pty,
    PtyResume,
    PtyHandler,
    PtyCancel,
    PtySignal,
}

fn terminal(script: &str, action: Action) -> (u32, String) {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut command = CommandBuilder::new(if action == Action::Shell {
        "bash"
    } else {
        env!("CARGO_BIN_EXE_clx")
    });
    command.env("TERM", "xterm-256color");
    command.env("CLX", env!("CARGO_BIN_EXE_clx"));
    command.env_remove("CLX_PROGRESS_FD");
    if action == Action::Shell {
        command.args(["--norc", "-imc", script]);
    } else if matches!(
        action,
        Action::Pty
            | Action::PtyResume
            | Action::PtyHandler
            | Action::PtyCancel
            | Action::PtySignal
    ) {
        command.env("AI_AGENT", "1");
        command.args(["run", "--pty", "--", "sh", "-ec", script]);
    } else {
        command.args([
            "run", "--format", "terminal", "--rex", "--", "sh", "-ec", script,
        ]);
    }
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let mut writer = pair.master.take_writer().unwrap();
    let reader = pair.master.try_clone_reader().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut reader = BufReader::new(reader);
        while let Ok(1..) = reader.read_until(b'\n', &mut bytes) {
            if bytes.ends_with(b"worker-ready\r\n") || bytes.ends_with(b"worker-ready\n") {
                let _ = tx.send(());
            }
        }
        String::from_utf8(bytes).unwrap()
    });
    let deadline = Instant::now() + Duration::from_secs(8);
    if action == Action::Shell || action == Action::Pty {
        writeln!(writer, "answer").unwrap();
    }
    if action == Action::Cancel {
        writeln!(writer, "hello").unwrap();
        if rx.recv_timeout(Duration::from_secs(4)).is_err() {
            let _ = child.kill();
            panic!("foreground worker did not read terminal input");
        }
        let pid = child.process_id().unwrap();
        // SAFETY: this is the unreaped host we just spawned.
        assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
    }
    if matches!(
        action,
        Action::PtyResume | Action::PtyHandler | Action::PtyCancel | Action::PtySignal
    ) {
        if rx.recv_timeout(Duration::from_secs(4)).is_err() {
            let _ = child.kill();
            panic!("PTY worker did not start");
        }
        if action == Action::PtySignal {
            let pid = child.process_id().unwrap() as i32;
            // SAFETY: this is our unreaped outer supervisor.
            assert_eq!(unsafe { libc::kill(pid, libc::SIGTSTP) }, 0);
        } else {
            writer.write_all(&[26]).unwrap();
        }
        if action == Action::PtyHandler {
            writeln!(writer, "continue").unwrap();
        }
    }
    if matches!(
        action,
        Action::Resume | Action::PtyResume | Action::PtyCancel | Action::PtySignal
    ) {
        let pid = child.process_id().unwrap() as i32;
        loop {
            let mut status = 0;
            // SAFETY: wait only on this test's supervisor.
            let ret = unsafe { libc::waitpid(pid, &mut status, libc::WUNTRACED | libc::WNOHANG) };
            if ret == pid {
                assert!(libc::WIFSTOPPED(status));
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                panic!("host did not suspend");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if action == Action::PtyCancel {
            // SAFETY: the supervisor is stopped and unreaped.
            assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        }
        // SAFETY: the supervisor is stopped and unreaped.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGCONT) }, 0);
        if action != Action::PtyCancel {
            writeln!(writer, "resumed").unwrap();
        }
    }
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("supervisor did not exit");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    drop(writer);
    drop(pair.master);
    (status.exit_code(), thread.join().unwrap())
}

#[test]
fn foreground_worker_reads_stdin_and_receives_host_cancellation() {
    let (exit, screen) = terminal(
        r#"
        trap 'wait; exit 0' TERM
        sh -c '
            read line && test "$line" = hello || exit 33
            trap "echo worker-stopped; exit 0" TERM
            # Start sleep before advertising readiness. Otherwise TERM can
            # arrive during fork and leave the trap waiting for a new sleep.
            sleep 15 &
            echo worker-ready
            wait
        '
        echo shell-finished
    "#,
        Action::Cancel,
    );
    assert_eq!(exit, 143, "{screen}");
    assert!(screen.contains("worker-stopped"), "{screen}");
}

#[test]
fn partial_diagnostic_survives_the_final_frame() {
    let (exit, screen) = terminal(
        r#"
        "$CLX" start --id work "Check"
        printf 'unterminated diagnostic' >&2
        exit 1
    "#,
        Action::Wait,
    );
    assert_eq!(exit, 1);
    let mut parser = vt100::Parser::new(24.try_into().unwrap(), 80.try_into().unwrap(), 0);
    parser.process(screen.as_bytes());
    let visible = parser.screen().contents();
    assert!(
        visible.contains("unterminated diagnostic") && visible.contains("exit 1"),
        "{visible:?}"
    );
}

#[test]
fn suspended_job_returns_to_the_foreground_before_reading() {
    let (exit, screen) = terminal(
        r#"
        kill -STOP $$
        read line
        test "$line" = resumed
        echo resumed-with-stdin
    "#,
        Action::Resume,
    );
    assert_eq!(exit, 0, "{screen}");
    assert!(screen.contains("resumed-with-stdin"), "{screen}");
}

#[test]
fn tostop_allows_live_output_and_metadata() {
    let (exit, screen) = terminal(
        r#"
        stty tostop
        "$CLX" start --id files --total 2 Files
        "$CLX" advance files
        echo checking
        sleep 1
        "$CLX" finish files
    "#,
        Action::Wait,
    );
    assert_eq!(exit, 0, "{screen}");
    assert!(
        screen.contains("checking")
            && screen.contains("progress=50")
            && screen.contains("state=done"),
        "{screen}"
    );
}

#[test]
fn downstream_pager_can_read_the_terminal() {
    let (exit, screen) = terminal(
        r#"
        "$CLX" run --format ci -- sh -c 'echo ready; sleep 0.5' |
          (read ready; read line </dev/tty; echo "pager=$line")
    "#,
        Action::Shell,
    );
    assert_eq!(exit, 0, "{screen}");
    assert!(screen.contains("pager=answer"), "{screen}");
}

#[test]
fn background_reader_can_be_foregrounded() {
    let (exit, screen) = terminal(
        r#"
        "$CLX" run -- sh -c 'read line; echo "worker=$line"' </dev/tty &
        wait "$!"
        fg
    "#,
        Action::Shell,
    );
    assert_eq!(exit, 0, "{screen}");
    assert!(screen.contains("worker=answer"), "{screen}");
}

#[test]
fn background_writer_can_be_foregrounded_with_tostop() {
    let (exit, screen) = terminal(
        r#"
        stty tostop
        # On macOS the interrupted first write can return EINTR.
        for input in /dev/tty /dev/null; do
            "$CLX" run --format ci -- sh -c 'echo first || :; echo writer-resumed' <"$input" &
            wait "$!"
            fg || exit 1
        done
    "#,
        Action::Shell,
    );
    assert_eq!(exit, 0, "{screen}");
    assert_eq!(
        screen
            .lines()
            .filter(|&line| line == "writer-resumed")
            .count(),
        2,
        "{screen}"
    );
}

#[test]
fn stalled_terminal_does_not_delay_cancellation() {
    use std::io::Read;
    let pair = native_pty_system().openpty(PtySize::default()).unwrap();
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_clx"));
    let marker = std::env::temp_dir().join(format!("clx-stalled-{}", std::process::id()));
    command.env("MARKER", &marker);
    command.env_remove("CLX_PROGRESS_FD");
    command.args([
        "run",
        "--format",
        "terminal",
        "--",
        "sh",
        "-ec",
        r#"
        trap '' TERM
        (sleep 3; echo survived > "$MARKER") &
        echo ready > "$MARKER"
        exec yes
    "#,
    ]);
    let mut host = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let start = Instant::now();
    while !marker.exists() {
        if start.elapsed() > Duration::from_secs(5) {
            let _ = host.kill();
            panic!("worker never started");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Leave the terminal unread until after the worker's survival marker.
    std::thread::sleep(Duration::from_millis(250));
    // SAFETY: this test owns the unreaped host.
    assert_eq!(
        unsafe { libc::kill(host.process_id().unwrap() as _, libc::SIGTERM) },
        0
    );
    std::thread::sleep(Duration::from_millis(3100));
    let result = std::fs::read_to_string(&marker).unwrap();
    std::fs::remove_file(marker).unwrap();
    let mut reader = pair.master.try_clone_reader().unwrap();
    let drain = std::thread::spawn(move || {
        let mut buf = [0; 8192];
        while let Ok(1..) = reader.read(&mut buf) {}
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while host.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = host.kill();
            panic!("host did not exit");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(pair.master);
    drain.join().unwrap();
    assert_eq!(result.trim(), "ready");
}

#[test]
fn pty_preserves_child_terminal_input_and_progress() {
    let (code, out) = terminal(
        r#"test -t 0 && test -t 1 && test -t 2 || exit 8
"$CLX" start --id p --total 2 Interactive
"$CLX" advance p
sleep 0.3
printf "Answer? "
read -r value
echo "got:$value"
"$CLX" finish p"#,
        Action::Pty,
    );
    assert_eq!(code, 0, "{out:?}");
    assert!(out.contains("got:answer") && out.contains("1/2"), "{out:?}");
}

#[test]
fn pty_suspend_key_stops_and_resumes_the_direct_child() {
    let (code, out) = terminal(
        r#"echo worker-ready; read -r answer; echo "got:$answer""#,
        Action::PtyResume,
    );
    assert_eq!(code, 0, "{out:?}");
    assert!(out.contains("got:resumed"), "{out:?}");
}

#[test]
fn pty_keeps_raw_newlines_and_drains_final_burst() {
    let (code, out) = terminal(
        r#"stty -opost; printf '\033[3G\nX'; awk 'BEGIN{for(i=0;i<65536;i++)printf "Q"}'"#,
        Action::Pty,
    );
    assert_eq!(code, 0);
    assert!(out.contains("\x1b[3G\nX"));
    assert_eq!(out.matches('Q').count(), 65536);
}

#[test]
fn pty_respects_custom_suspend_dispositions() {
    for (handler, expected) in [("echo handled; exit 0", "handled"), ("", "ignored")] {
        let (code, out) = terminal(
            &format!("trap '{handler}' TSTP; echo worker-ready; read -r answer; echo ignored"),
            Action::PtyHandler,
        );
        assert_eq!(code, 0, "{out:?}");
        assert!(out.contains(expected), "{out:?}");
    }
}

#[test]
fn cancelling_a_suspended_pty_reaches_the_command() {
    let (code, out) = terminal(
        "trap 'echo worker-stopped; exit 0' TERM; echo worker-ready; read -r answer",
        Action::PtyCancel,
    );
    assert_eq!(code, 143, "{out:?}");
    assert!(out.contains("worker-stopped"), "{out:?}");
}

#[test]
fn external_suspend_reaches_the_foreground_pty_job() {
    let (code, out) = terminal(
        "trap 'echo worker-continued' CONT; echo worker-ready; read -r answer || true",
        Action::PtySignal,
    );
    assert_eq!(code, 0, "{out:?}");
    assert!(out.contains("worker-continued"), "{out:?}");
}
