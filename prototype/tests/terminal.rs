#![cfg(unix)]

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};

fn terminal(script: &str, cancel: bool) -> (u32, String) {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_clx"));
    command.env("TERM", "xterm-256color");
    command.env("CLX", env!("CARGO_BIN_EXE_clx"));
    command.env_remove("CLX_PROGRESS_FD");
    command.args(["run", "--format", "terminal", "--", "sh", "-ec", script]);
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let mut writer = pair.master.take_writer().unwrap();
    let reader = pair.master.try_clone_reader().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        let mut text = String::new();
        for line in BufReader::new(reader).lines().map_while(Result::ok) {
            if line.ends_with("worker-ready") {
                let _ = tx.send(());
            }
            text.push_str(&line);
            text.push('\n');
        }
        text
    });
    let deadline = Instant::now() + Duration::from_secs(8);
    if cancel {
        writeln!(writer, "hello").unwrap();
        if rx.recv_timeout(Duration::from_secs(4)).is_err() {
            let _ = child.kill();
            panic!("foreground worker did not read terminal input");
        }
        let pid = child.process_id().unwrap();
        // SAFETY: this is the unreaped host we just spawned.
        assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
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
            echo worker-ready
            sleep 15
        '
        echo shell-finished
    "#,
        true,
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
        false,
    );
    assert_eq!(exit, 1);
    let (_, result) = screen
        .split_once("unterminated diagnostic\n")
        .unwrap_or_else(|| panic!("{screen:?}"));
    assert!(result.contains("exit 1"), "{screen:?}");
}
