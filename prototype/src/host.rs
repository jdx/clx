//! Unix host for CLX/1. Progress never shares a stream with command output.
use super::Format;
use crate::{
    Event, State,
    protocol::{self, Outcome, Record, Session},
    render,
};
use std::{
    fs::File,
    io::{self, IsTerminal, Read, Write},
    os::unix::{
        fs::OpenOptionsExt,
        io::{AsRawFd, OwnedFd},
        process::{CommandExt, ExitStatusExt},
    },
    path::Path,
    process::{Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

fn launch_error(error: io::Error) -> io::Result<u8> {
    let code = match error.kind() {
        io::ErrorKind::NotFound => 127,
        io::ErrorKind::PermissionDenied => 126,
        _ => return Err(error),
    };
    let _ = writeln!(io::stderr(), "clx: could not start command: {error}");
    Ok(code)
}

fn code(status: ExitStatus) -> u8 {
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)) as u8
}

/// Run a command in a dedicated CLI supervisor process. The outermost
/// supervisor owns stderr, signal handling and optional event recording.
/// A nested supervisor joins the existing session. Supply a public label,
/// never a command line containing user arguments.
pub fn run_command(
    mut command: Command,
    label: String,
    format: Format,
    events: Option<&Path>,
) -> io::Result<u8> {
    if format == Format::Jsonl {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "use an event file for live commands",
        ));
    }
    if protocol::descriptor().is_some() {
        if events.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "only the outermost host can record events",
            ));
        }
        let id = format!("clx.{}", std::process::id());
        protocol::send(&Record::Start {
            id: id.clone(),
            parent: Some(protocol::parent()),
            label,
            total: None,
            unit: None,
        })?;
        let result = command.env("CLX_PARENT_ID", &id).status();
        let outcome = if result.as_ref().is_ok_and(ExitStatus::success) {
            Outcome::Success
        } else {
            Outcome::Failure
        };
        let _ = protocol::send(&Record::Finish { id, outcome });
        return match result {
            Ok(status) => Ok(code(status)),
            Err(error) => launch_error(error),
        };
    }
    let log = events
        .map(|path| {
            File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
        })
        .transpose()?;
    let format = if format == Format::Terminal && !io::stderr().is_terminal() {
        Format::Ci
    } else {
        format
    };
    execute(command, label, format, log)
}

fn reader(stream: impl Into<OwnedFd>) -> io::Result<File> {
    let file = File::from(stream.into());
    // SAFETY: the owned read end is valid and only used by this pump.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

// Limit work per pass even if a background descendant keeps a pipe open.
fn drain(file: &mut File, mut consume: impl FnMut(&[u8])) {
    let mut buf = [0; 8192];
    for _ in 0..32 {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => consume(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

#[derive(Default)]
struct Display {
    previous: usize,
    animation: usize,
    partial: bool,
    printed: u64,
    tick: u32,
    failure: Option<u32>,
}
impl Display {
    fn clear(&mut self) {
        if self.previous > 0 {
            let _ = write!(io::stderr(), "{}", render::repaint(self.previous, &[]));
            self.previous = 0;
        }
    }
    fn output(&mut self, stream: &mut impl Write, bytes: &[u8]) {
        self.clear();
        let _ = stream.write_all(bytes);
        let _ = stream.flush();
        self.partial = !bytes.ends_with(b"\n");
    }
    fn draw(&mut self, session: &Session, format: Format, t: u32, finished: bool) {
        let run = &session.run;
        if run.sequence <= 1 || (self.partial && !finished) {
            return;
        }
        if self.partial {
            // Never paint over an unterminated diagnostic or prompt.
            let _ = writeln!(io::stderr());
            self.partial = false;
        }
        if format == Format::Terminal {
            let (height, width) = console::Term::stderr().size();
            let rows = render::frame_at(
                run,
                t,
                self.animation,
                width.into(),
                height.into(),
                console::colors_enabled_stderr(),
            );
            self.animation = self.animation.wrapping_add(1);
            let _ = write!(io::stderr(), "{}", render::repaint(self.previous, &rows));
            self.previous = rows.len();
            if finished {
                let _ = writeln!(io::stderr());
                self.previous = 0;
            }
            return;
        }
        let focus = run.focus();
        let failure = (focus.state == State::Failed).then_some(focus.id);
        if finished
            || failure != self.failure
            || self.printed == 0
            || (t - self.tick >= if format == Format::Agent { 30 } else { 5 }
                && self.printed != run.sequence)
        {
            let _ = writeln!(io::stderr(), "{}", render::plain(run, t));
            self.printed = run.sequence;
            self.tick = t;
            self.failure = failure;
        }
    }
}

// Only change the foreground group if this supervisor already owns the
// controlling terminal. A PTY supplied as stdin need not be controlling.
struct Foreground(Option<libc::pid_t>);

impl Foreground {
    fn current() -> Self {
        // SAFETY: both calls take only integer arguments.
        let owner = unsafe { libc::tcgetpgrp(libc::STDIN_FILENO) };
        Self((owner > 0 && owner == unsafe { libc::getpgrp() }).then_some(owner))
    }
}

impl Drop for Foreground {
    fn drop(&mut self) {
        if let Some(group) = self.0 {
            let _ = set_foreground(group);
        }
    }
}

// Called from pre_exec as well as Drop. Only async-signal-safe functions.
// Both transfers are initiated from the background, so block SIGTTOU
// temporarily and restore the caller's signal mask before returning.
fn set_foreground(group: libc::pid_t) -> io::Result<()> {
    // SAFETY: sigemptyset initializes set; sigprocmask initializes old on
    // success. All pointers remain valid for the duration of each call.
    unsafe {
        let mut set = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
        let mut old = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
        if libc::sigemptyset(set.as_mut_ptr()) < 0
            || libc::sigaddset(set.as_mut_ptr(), libc::SIGTTOU) < 0
            || libc::sigprocmask(libc::SIG_BLOCK, set.as_ptr(), old.as_mut_ptr()) < 0
        {
            return Err(io::Error::last_os_error());
        }
        let failed = libc::tcsetpgrp(libc::STDIN_FILENO, group) < 0;
        let error = failed.then(io::Error::last_os_error);
        if libc::sigprocmask(libc::SIG_SETMASK, old.as_ptr(), std::ptr::null_mut()) < 0 {
            return Err(io::Error::last_os_error());
        }
        error.map_or(Ok(()), Err)
    }
}

fn execute(
    mut command: Command,
    label: String,
    format: Format,
    mut log: Option<File>,
) -> io::Result<u8> {
    let (read, write) = io::pipe()?;
    let mut pipe = reader(read)?;
    let fd = write.as_raw_fd();
    command
        .env("CLX_PROTOCOL_VERSION", protocol::VERSION)
        .env("CLX_PROGRESS_FD", fd.to_string())
        .env("CLX_PARENT_ID", protocol::ROOT);
    let foreground = Foreground::current();
    let transfer = foreground.0.is_some();
    command.process_group(0);
    // Set inheritance only in the child. Never leak the pipe to other spawns.
    // SAFETY: fcntl is async-signal-safe; write stays alive through spawn.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            if transfer {
                set_foreground(libc::getpid())?;
            }
            Ok(())
        });
    }
    let live = format == Format::Terminal;
    if live {
        command.stderr(Stdio::piped());
        if io::stdout().is_terminal() {
            command.stdout(Stdio::piped());
        }
    }
    let mut signals =
        signal_hook::iterator::Signals::new([libc::SIGINT, libc::SIGTERM, libc::SIGHUP])?;
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return launch_error(error),
    };
    drop(write);
    let mut stdout = child.stdout.take().map(reader).transpose()?;
    let mut stderr = child.stderr.take().map(reader).transpose()?;
    let mut session = Session::new(label);
    let mut display = Display::default();
    let start = Instant::now();
    let mut next = Duration::from_millis(150);
    let mut cancellation = None;
    let status = loop {
        let elapsed = start.elapsed();
        let t = elapsed.as_secs() as u32;
        let sig = signals.pending().next().unwrap_or_default();
        if sig != 0 || cancellation.is_some_and(|(_, deadline)| elapsed >= deadline) {
            let target = child.id() as i32;
            let force = cancellation.is_some();
            // SAFETY: target is the unreaped direct child or its own group.
            unsafe {
                libc::kill(-target, if force { libc::SIGKILL } else { sig });
            }
            if !force {
                cancellation = Some((sig, elapsed + Duration::from_secs(2)));
            }
        }
        let result = child.try_wait()?;
        drain(&mut pipe, |bytes| {
            session.feed(t, bytes, |event| {
                if let Some(file) = log.as_mut()
                    && writeln!(file, "{}", serde_json::to_string(event).unwrap()).is_err()
                {
                    log = None;
                    display.clear();
                    let _ = writeln!(io::stderr(), "clx: unable to continue recording events");
                }
            })
        });
        if let Some(out) = &mut stdout {
            drain(out, |bytes| display.output(&mut io::stdout(), bytes));
        }
        if let Some(err) = &mut stderr {
            drain(err, |bytes| display.output(&mut io::stderr(), bytes));
        }
        if let Some(status) = result {
            break status;
        }
        if elapsed >= next && cancellation.is_none() {
            display.draw(&session, format, t, false);
            next = elapsed + Duration::from_millis(100);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    drop(foreground);
    let exit = cancellation.map_or_else(|| code(status), |(sig, _)| 128 + sig as u8);
    let t = start.elapsed().as_secs() as u32;
    if session.run.sequence > 1 {
        let completed = session
            .run
            .activities
            .values()
            .filter(|a| a.state == State::Done)
            .count();
        let total = session.run.activities.len() - 1;
        let detail = if cancellation.is_some() {
            format!("cancelled ({exit})")
        } else if exit != 0 {
            format!("exit {exit}")
        } else {
            format!("{completed}/{total} activities completed")
        };
        session.run.apply(
            t,
            Event::Update {
                id: 1,
                state: if exit == 0 {
                    State::Done
                } else {
                    State::Failed
                },
                detail,
                count: None,
            },
        );
        display.draw(&session, format, t, true);
    }
    if session.rejected > 0 {
        let _ = writeln!(
            io::stderr(),
            "clx: ignored {} invalid progress records",
            session.rejected
        );
    }
    Ok(exit)
}
