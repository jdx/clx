//! Windows host. Leave all console handles alone and print append-only
//! milestones, so a redraw cannot overwrite diagnostics or a prompt.
mod job;
use super::{Event, Format, State, protocol::Session, render};
use job::Job;
use std::{
    fs::File,
    io::{self, Read, Write},
    os::windows::io::{AsRawHandle, FromRawHandle},
    process::Command,
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};
use windows_sys::Win32::{Foundation::INVALID_HANDLE_VALUE, System::Mailslots::CreateMailslotW};

use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};

// Windows delivers these to both console processes. Let the child decide
// how to exit while the host remains alive to write the final record.
static INTERRUPTS: AtomicU32 = AtomicU32::new(0);
unsafe extern "system" fn handle_signal(event: u32) -> i32 {
    if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        INTERRUPTS.fetch_add(1, Ordering::Relaxed);
        1
    } else {
        0
    }
}

struct ConsoleGuard {
    initial: u32,
    deadline: Option<Instant>,
}
impl ConsoleGuard {
    fn install() -> Option<Self> {
        let initial = INTERRUPTS.load(Ordering::Relaxed);
        // SAFETY: the callback is static, uses no shared state and never unwinds.
        (unsafe { SetConsoleCtrlHandler(Some(handle_signal), 1) } != 0).then(|| Self {
            initial,
            deadline: None,
        })
    }

    fn force(&mut self, count: u32, now: Instant) -> bool {
        match count.wrapping_sub(self.initial) {
            0 => false,
            1 => {
                now >= *self
                    .deadline
                    .get_or_insert_with(|| now + Duration::from_secs(2))
            }
            _ => true,
        }
    }

    fn poll(guard: &mut Option<Self>, job: &mut Job) -> io::Result<Option<i32>> {
        let count = INTERRUPTS.load(Ordering::Relaxed);
        let interrupted = guard.as_ref().is_some_and(|g| g.initial != count);
        let force = guard
            .as_mut()
            .is_some_and(|g| g.force(count, Instant::now()));
        job.poll(interrupted, force)
    }
}
impl Drop for ConsoleGuard {
    fn drop(&mut self) {
        // SAFETY: unregister exactly the handler installed above.
        unsafe {
            SetConsoleCtrlHandler(Some(handle_signal), 0);
        }
    }
}

fn queued_messages(pipe: &File) -> io::Result<u32> {
    let mut count = 0;
    // SAFETY: the mailslot is open, count is writable and all other
    // optional outputs are null.
    let ok = unsafe {
        windows_sys::Win32::System::Mailslots::GetMailslotInfo(
            pipe.as_raw_handle(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut count,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(count)
    }
}

pub fn run(
    mut command: Command,
    label: String,
    format: Format,
    rex: bool,
    events: Option<std::ffi::OsString>,
) -> io::Result<i32> {
    if format == Format::Jsonl && events.is_none() {
        return Err(io::Error::other("live jsonl requires --events FILE"));
    }
    let mut console = ConsoleGuard::install();
    if clx_protocol::slot().is_some() {
        if events.is_some() {
            return Err(io::Error::other(
                "only the outermost host can record events",
            ));
        }
        let activity = clx_protocol::Activity::start(&label);
        if let Some(env) = activity
            .as_ref()
            .and_then(clx_protocol::Activity::child_env)
        {
            command.envs(env);
        }
        let code = match Job::spawn(&mut command) {
            Ok(mut child) => loop {
                if let Some(code) = ConsoleGuard::poll(&mut console, &mut child)? {
                    break code;
                }
                std::thread::sleep(Duration::from_millis(25));
            },
            Err(error) => launch_error(error)?,
        };
        if let Some(job) = activity {
            job.finish(if code == 0 {
                clx_protocol::Completion::Success
            } else {
                clx_protocol::Completion::Failure
            });
        }
        return Ok(code);
    }
    let mut file = events.map(File::create_new).transpose()?;
    let slot = format!(
        "{:032x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            ^ (u128::from(std::process::id()) << 80)
    );
    let name: Vec<_> = format!(r"\\.\mailslot\clx-{slot}")
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: name is terminated. A zero timeout makes each read nonblocking.
    let handle = unsafe {
        CreateMailslotW(
            name.as_ptr(),
            clx_protocol::MAX_RECORD as u32,
            0,
            std::ptr::null(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: this is the only owner of the newly created handle.
    let mut pipe = unsafe { File::from_raw_handle(handle) };
    let mut session = Session::new(label);
    command
        .env("CLX_PROGRESS_SLOT", slot)
        .env("CLX_PROTOCOL_VERSION", "1")
        .env("CLX_PARENT_ID", "root");
    let launch = Job::spawn(&mut command);
    let (mut child, launch_code) = match launch {
        Ok(child) => (Some(child), None),
        Err(error) => (None, Some(launch_error(error)?)),
    };
    let start = Instant::now();
    let mut buffer = [0; clx_protocol::MAX_RECORD];
    let mut next = Duration::ZERO;
    let mut last = 0;
    let mut seq = 0u64;
    loop {
        let elapsed = start.elapsed();
        let t = elapsed.as_secs() as u32;
        let code = match child.as_mut() {
            Some(child) => ConsoleGuard::poll(&mut console, child)?,
            None => launch_code,
        };
        // Drain the entire backlog present at exit, without following
        // background writers indefinitely.
        let limit = if code.is_some() {
            queued_messages(&pipe)?
        } else {
            256
        };
        for _ in 0..limit {
            let Ok(n) = pipe.read(&mut buffer) else { break };
            if n == 0 {
                break;
            }
            if !buffer[..n].ends_with(b"\n") {
                continue;
            }
            session.feed_frames(elapsed, &buffer[..n], |frame| {
                if format != Format::Jsonl
                    && let Some(log) = file.as_mut()
                    && writeln!(log, "{}", serde_json::to_string(frame).unwrap()).is_err()
                {
                    file = None;
                    let _ = writeln!(io::stderr(), "clx: unable to continue recording events");
                }
            });
        }
        session.tick(elapsed);
        if let Some(code) = code {
            session.run.apply(
                t,
                Event::Update {
                    id: 1,
                    state: if code == 0 {
                        State::Done
                    } else {
                        State::Failed
                    },
                    detail: format!("exit {code}"),
                    count: None,
                },
            );
        }
        if code.is_some() || elapsed >= next {
            if format == Format::Jsonl {
                let mut data = session.snapshot(t);
                seq += 1;
                data["seq"] = seq.into();
                data["exit_code"] = serde_json::json!(code);
                if let Some(log) = file.as_mut()
                    && writeln!(log, "{data}").is_err()
                {
                    file = None;
                    let _ = writeln!(io::stderr(), "clx: unable to continue recording snapshots");
                }
            } else if session.run.sequence > 1 && session.run.sequence != last {
                if rex && format == Format::Terminal {
                    let _ = write!(io::stderr(), "{}", render::rex(&session.run));
                }
                let _ = writeln!(
                    io::stderr(),
                    "{}",
                    if format == Format::Ci {
                        render::ci(&session.run, t)
                    } else {
                        render::plain(&session.run, t)
                    }
                );
                if let Some(detail) = if code.is_some() {
                    session.history.summary(&session.run, t)
                } else {
                    session.history.notice(&session.run, t)
                } {
                    let _ = writeln!(io::stderr(), "{detail}");
                }
                last = session.run.sequence;
            }
            next = elapsed
                + match format {
                    Format::Agent => Duration::from_secs(30),
                    Format::Ci => Duration::from_secs(5),
                    Format::Jsonl => Duration::from_millis(250),
                    Format::Terminal => Duration::from_secs(1),
                };
        }
        if let Some(code) = code {
            super::ci_summary::write_session(&session, t, code);
            return Ok(code);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn exit(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

fn launch_error(error: io::Error) -> io::Result<i32> {
    let code = match error.kind() {
        io::ErrorKind::NotFound => 127,
        io::ErrorKind::PermissionDenied => 126,
        // ERROR_BAD_EXE_FORMAT
        _ if error.raw_os_error() == Some(193) => 126,
        _ => return Err(error),
    };
    let _ = writeln!(io::stderr(), "clx: could not start command: {error}");
    Ok(code)
}

#[test]
fn repeated_interrupt_or_expired_grace_forces_exit() {
    let now = Instant::now();
    let mut guard = std::mem::ManuallyDrop::new(ConsoleGuard {
        initial: 4,
        deadline: None,
    });
    assert!(!guard.force(4, now));
    assert!(!guard.force(5, now));
    assert!(!guard.force(5, now + Duration::from_secs(1)));
    assert!(guard.force(5, now + Duration::from_secs(2)));
    assert!(guard.force(6, now));
}

#[test]
fn final_mailslot_budget_includes_late_finish() {
    let path = format!(r"\\.\mailslot\clx-test-{}", std::process::id());
    let name: Vec<_> = path.encode_utf16().chain([0]).collect();
    // SAFETY: name is terminated, security attributes are optional.
    let handle = unsafe { CreateMailslotW(name.as_ptr(), 512, 0, std::ptr::null()) };
    assert_ne!(handle, INVALID_HANDLE_VALUE);
    // SAFETY: the new handle has a single owner.
    let mut pipe = unsafe { File::from_raw_handle(handle) };
    let mut writer = File::options().write(true).open(path).unwrap();
    for _ in 0..4096 {
        writer.write_all(b"sample\n").unwrap();
    }
    writer.write_all(b"finish\n").unwrap();
    let mut line = [0; 512];
    for _ in 0..queued_messages(&pipe).unwrap() {
        assert_eq!(pipe.read(&mut line).unwrap(), 7);
    }
    assert_eq!(&line[..7], b"finish\n");
}
