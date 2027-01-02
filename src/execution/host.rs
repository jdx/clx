//! Unix host for CLX/1. Progress never shares a stream with command output.
mod pty;
use super::{
    Event, State,
    protocol::{self, Outcome, Record, Session},
    render,
};
use super::{
    Format,
    recording::{self, Recorder},
};
use nix::{
    libc,
    sys::signal::{SigSet, SigmaskHow, Signal},
};
use std::{
    fs::File,
    io::{self, IsTerminal, Read, Write},
    os::unix::{
        fs::OpenOptionsExt,
        io::{AsRawFd, OwnedFd},
        process::{CommandExt, ExitStatusExt},
    },
    path::PathBuf,
    process::{Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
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

/// A command supervisor. The outermost host owns the display and signal
/// handling. Nested hosts register an activity on the inherited pipe.
#[derive(Debug)]
#[must_use]
pub struct Host {
    label: String,
    format: Format,
    events: Option<PathBuf>,
    history: bool,
    rex: bool,
}

impl Host {
    /// Use a public label, without arguments or secrets. Automatically
    /// select a display based on stderr, CI and agent detection.
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            format: Format::detect(),
            events: None,
            history: recording::enabled(),
            rex: false,
        }
    }

    /// Keep private snapshots under a discoverable project-scoped ID.
    pub fn history(mut self, enabled: bool) -> Self {
        self.history = enabled;
        self
    }

    /// Override detection. Captured terminals still use plain output.
    pub fn format(mut self, format: Format) -> Self {
        self.format = format;
        self
    }

    /// Save accepted worker records to a new file with private permissions.
    /// With [`Format::Jsonl`], save live snapshots and the final exit code instead.
    pub fn events(mut self, path: impl Into<PathBuf>) -> Self {
        self.events = Some(path.into());
        self
    }

    /// Run an interactive command in a controlling terminal. Supply the
    /// matching clx executable to keep the session leader separate from
    /// the foreground job. Requires terminal stdin, stdout and stderr.
    /// Nested hosts use the existing terminal and progress channel.
    pub fn run_pty(
        self,
        clx: impl AsRef<std::ffi::OsStr>,
        program: impl AsRef<std::ffi::OsStr>,
        args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
    ) -> io::Result<u8> {
        if protocol::descriptor().is_some() {
            let mut command = Command::new(program);
            command.args(args);
            return self.run(command);
        }
        let mut session = Command::new(clx);
        session.arg("__pty-job").arg(program).args(args);
        self.run_inner(session, true)
    }

    /// Opt in to Rex OSC 7501 status metadata on live terminals.
    pub fn rex(mut self, enabled: bool) -> Self {
        self.rex = enabled;
        self
    }

    /// Supervise a command in a dedicated CLI process and return its shell
    /// exit code. The supervisor owns terminal and signal handling for the
    /// run. Use inherited stdio. Live terminal streams are piped for redraws.
    pub fn run(self, command: Command) -> io::Result<u8> {
        self.run_inner(command, false)
    }

    fn run_inner(self, mut command: Command, pty: bool) -> io::Result<u8> {
        let Self {
            label,
            format,
            events,
            history,
            rex,
        } = self;
        if label.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "empty command label",
            ));
        }
        if format == Format::Jsonl && events.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "live jsonl requires --events FILE to preserve command stdout",
            ));
        }
        if protocol::descriptor().is_some() {
            if events.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "only the outermost host can record events",
                ));
            }
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let id = format!(
                "clx.{}.{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let started = protocol::send(&Record::Start {
                id: id.clone(),
                parent: Some(protocol::parent()),
                label,
                total: None,
                unit: None,
            })
            .is_ok();
            // An oversized label must not prevent execution or orphan
            // descendants under an ID the parent never received.
            if started {
                command.env("CLX_PARENT_ID", &id);
            }
            let result = command.status();
            let outcome = if result.as_ref().is_ok_and(ExitStatus::success) {
                Outcome::Success
            } else {
                Outcome::Failure
            };
            if started {
                let _ = protocol::send(&Record::Finish { id, outcome });
            }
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
        let recorder = if history {
            Some(Recorder::create()?)
        } else {
            None
        };
        execute(command, label, format, log, rex, recorder, pty)
    }
}

fn reader(stream: impl Into<OwnedFd>) -> io::Result<File> {
    let file = File::from(stream.into());
    // SAFETY: the owned read end is valid and only used by this pump.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

// Bound work per tick so a noisy descendant cannot starve other streams.
// On exit, read all bytes already queued, even in an enlarged pipe, without
// waiting for inherited descriptors to close or following new writes forever.
fn drain(file: &mut File, finished: bool, consume: impl FnMut(&[u8])) {
    let mut limit = 32 * 8192;
    if finished {
        let mut queued: libc::c_int = 0;
        // SAFETY: FIONREAD writes one int and the pipe is open.
        if unsafe { libc::ioctl(file.as_raw_fd(), libc::FIONREAD, &mut queued) } == 0 {
            limit = queued.max(0) as usize;
        }
    }
    drain_bytes(file, limit, consume);
}

fn drain_bytes(mut file: impl Read, mut remaining: usize, mut consume: impl FnMut(&[u8])) {
    let mut buf = [0; 8192];
    while remaining > 0 {
        let max = remaining.min(buf.len());
        match file.read(&mut buf[..max]) {
            Ok(0) => break,
            Ok(n) => {
                consume(&buf[..n]);
                remaining -= n;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

#[derive(Default)]
struct Display {
    screen: render::Screen,
    animation: usize,
    partial: bool,
    printed: u64,
    notice_revision: u64,
    snapshot_seq: u64,
    tick: u32,
    focus: Option<(u32, State)>,
    rex: bool,
    recorder: Option<Recorder>,
    last_rex: String,
    last_osc: Option<(crate::osc::ProgressState, u8)>,
}
impl Display {
    fn record(&mut self, session: &Session, t: u32, exit: Option<u8>) {
        if let Some(r) = &mut self.recorder
            && r.capture(session, t, exit.map(i32::from), str::to_owned)
                .is_err()
        {
            self.recorder = None;
            self.clear();
            let _ = writeln!(io::stderr(), "clx: unable to continue recording history");
        }
    }
    fn metadata(&mut self, run: &super::Run, finished: bool) {
        use crate::osc::{self, ProgressState};
        if self.rex {
            let status = render::rex(run);
            if status != self.last_rex {
                let _ = write!(io::stderr(), "{status}");
                self.last_rex = status;
            }
        }
        if finished {
            if self.last_osc.take().is_some() {
                osc::clear_progress();
            }
            return;
        }
        let next = match run.focus().state {
            State::Failed => (ProgressState::Error, 100),
            State::Blocked { .. } => (ProgressState::Warning, 0),
            _ => run
                .percent()
                .map_or((ProgressState::Indeterminate, 0), |n| {
                    (ProgressState::Normal, n)
                }),
        };
        if self.last_osc != Some(next) {
            osc::set_progress(next.0, next.1);
            self.last_osc = Some(next);
        }
    }

    fn clear(&mut self) {
        if !self.screen.is_empty() {
            let _ = write!(
                io::stderr(),
                "{}",
                self.screen
                    .redraw(Vec::new(), console::Term::stderr().size())
            );
        }
    }
    fn output(&mut self, stream: &mut impl Write, bytes: &[u8]) {
        self.clear();
        let _ = stream.write_all(bytes);
        let _ = stream.flush();
        self.partial = !bytes.ends_with(b"\n");
    }
    fn snapshot(&mut self, session: &Session, t: u32, exit: Option<u8>, log: &mut Option<File>) {
        let run = &session.run;
        let revision = run.sequence + session.rejected + session.history.revision;
        if self.printed == revision && exit.is_none() && t.saturating_sub(self.tick) < 5 {
            return;
        }
        self.printed = revision;
        self.tick = t;
        let mut data = session.snapshot(t);
        self.snapshot_seq += 1;
        data["seq"] = serde_json::json!(self.snapshot_seq);
        data["exit_code"] = serde_json::json!(exit);
        data["rejected"] = serde_json::json!(session.rejected);
        if let Some(file) = log
            && writeln!(file, "{data}").is_err()
        {
            *log = None;
            let _ = writeln!(io::stderr(), "clx: unable to continue recording snapshots");
        }
    }

    fn finish(
        &mut self,
        session: &mut Session,
        format: Format,
        t: u32,
        exit: u8,
        cancelled: bool,
        log: &mut Option<File>,
    ) {
        if session.run.sequence > 1 || format == Format::Jsonl || self.recorder.is_some() {
            let completed = session
                .run
                .activities
                .values()
                .filter(|a| a.state == State::Done)
                .count();
            let total = session.run.activities.len() - 1;
            let detail = if cancelled {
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
            self.record(session, t, Some(exit));
            if format == Format::Jsonl {
                self.snapshot(session, t, Some(exit), log);
            } else {
                self.draw(session, format, t, true);
            }
        }
        super::ci_summary::write_session(session, t, exit.into());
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
        let extra = if finished {
            session.history.summary(run, t)
        } else {
            session.history.notice(run, t)
        };
        if format == Format::Terminal {
            self.metadata(run, finished);
            let (height, width) = console::Term::stderr().size();
            let mut rows = render::frame_at(
                run,
                t,
                self.animation,
                width.into(),
                usize::from(height).saturating_sub(usize::from(extra.is_some())),
                console::colors_enabled_stderr(),
            );
            if let Some(line) = extra
                && rows.len() + 1 < usize::from(height)
            {
                rows.push(
                    console::truncate_str(&line, usize::from(width.saturating_sub(1)), "…")
                        .into_owned(),
                );
            }
            self.animation = self.animation.wrapping_add(1);
            let _ = write!(
                io::stderr(),
                "{}",
                self.screen.redraw(rows, (height, width))
            );
            if finished {
                let _ = writeln!(io::stderr());
                self.screen = render::Screen::default();
            }
            return;
        }
        let focus = run.focus();
        let state = (focus.id, focus.state);
        if finished
            || self.notice_revision != session.history.revision
            || Some(state) != self.focus
            || self.printed == 0
            || (t - self.tick >= if format == Format::Agent { 30 } else { 5 }
                && self.printed != run.sequence)
        {
            let _ = writeln!(
                io::stderr(),
                "{}",
                if format == Format::Ci {
                    render::ci(run, t)
                } else {
                    render::plain(run, t)
                }
            );
            if let Some(line) = extra {
                let _ = writeln!(io::stderr(), "{line}");
            }
            self.notice_revision = session.history.revision;
            self.printed = run.sequence;
            self.tick = t;
            self.focus = Some(state);
        }
    }
}

// An attached PTY isn't necessarily our controlling terminal. Never
// take it from another foreground job.
struct Foreground {
    supervisor: libc::pid_t,
    terminal: Option<libc::c_int>,
    transferred: bool,
    original_mask: Option<SigSet>,
}

impl Foreground {
    fn current() -> Self {
        // Redirected stdin can still leave a terminal writer subject to
        // SIGTTOU. Only the supervisor uses these fallback descriptors.
        let terminal = [libc::STDIN_FILENO, libc::STDERR_FILENO, libc::STDOUT_FILENO]
            .into_iter()
            .find(|&fd| unsafe { libc::tcgetpgrp(fd) > 0 });
        // SAFETY: both calls take only integer arguments.
        let foreground = unsafe { libc::tcgetpgrp(libc::STDIN_FILENO) };
        let group = unsafe { libc::getpgrp() };
        // A downstream pager shares our foreground group. Leave that
        // group in charge unless the command itself requests terminal input.
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: fstat initializes stat on success.
        let pipeline = unsafe {
            libc::fstat(libc::STDOUT_FILENO, stat.as_mut_ptr()) == 0
                && stat.assume_init().st_mode & libc::S_IFMT == libc::S_IFIFO
        };
        Self {
            supervisor: group,
            terminal,
            transferred: foreground == group && !pipeline,
            original_mask: None,
        }
    }

    fn enable_writes(&mut self) -> io::Result<()> {
        if self.transferred && self.original_mask.is_none() {
            // Block only on the rendering thread, after spawn. The command
            // keeps its normal signal mask even when stty tostop is set.
            let mut mask = SigSet::empty();
            mask.add(Signal::SIGTTOU);
            self.original_mask = Some(mask.thread_swap_mask(SigmaskHow::SIG_BLOCK)?);
        }
        Ok(())
    }

    fn poll(
        &mut self,
        child: &mut std::process::Child,
        display: &mut Display,
        monitor: &SignalMonitor,
        raw: &mut Option<pty::Restore>,
        bridge: Option<&pty::Bridge>,
    ) -> io::Result<Option<ExitStatus>> {
        // Reaping and signalling must never race: the OS may reuse the pid
        // as soon as waitpid succeeds. Never hold this lock during output.
        let mut control = monitor.state.lock().unwrap();
        let cancelling = control.cancel.is_some();
        if cancelling && !control.forced {
            return Ok(None);
        }
        let pid = child.id() as libc::pid_t;
        let mut status = 0;
        // SAFETY: pid is our unreaped child. waitpid writes one int.
        // try_wait alone does not report a stop (Ctrl-Z).
        let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG | libc::WUNTRACED) };
        if result < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                return Ok(None);
            }
            return Err(e);
        }
        if result == 0 {
            return Ok(None);
        }
        if !libc::WIFSTOPPED(status) {
            control.finished = true;
            return Ok(Some(ExitStatus::from_raw(status)));
        }
        drop(control);
        if !cancelling {
            let needs_terminal = matches!(libc::WSTOPSIG(status), libc::SIGTTIN | libc::SIGTTOU);
            let restore = self.transferred || needs_terminal;
            if self.transferred
                && let Some(fd) = self.terminal
            {
                display.clear();
                set_foreground(fd, self.supervisor)?;
                self.transferred = false;
            }
            let owned_terminal = || {
                self.terminal.filter(|&fd| {
                    // SAFETY: tcgetpgrp reads the current foreground group.
                    unsafe { libc::tcgetpgrp(fd) == self.supervisor }
                })
            };
            // A background reader or writer needs fg before it can resume.
            // A pipeline already in the foreground can pass access directly.
            if !(needs_terminal && owned_terminal().is_some()) {
                // Clearing a stalled display may have taken us past the
                // cancellation deadline. Serialize the stop decision with
                // cancellation, without holding this lock during I/O.
                let state = monitor.state.lock().unwrap();
                if state.cancel.is_none() {
                    drop(raw.take());
                    // SAFETY: suspend only this supervisor until fg or bg.
                    unsafe {
                        libc::raise(libc::SIGSTOP);
                    }
                    *raw = bridge.map(pty::Bridge::raw).transpose()?;
                }
            }
            if restore && let Some(fd) = owned_terminal() {
                set_foreground(fd, pid)?;
                self.transferred = true;
                self.enable_writes()?;
            }
        }
        // SAFETY: the stopped group still belongs to our child.
        unsafe {
            libc::kill(-pid, libc::SIGCONT);
        }
        Ok(None)
    }
}

impl Drop for Foreground {
    fn drop(&mut self) {
        if self.transferred
            && let Some(fd) = self.terminal
        {
            let _ = set_foreground(fd, self.supervisor);
        }
        if let Some(mask) = self.original_mask.take() {
            let _ = mask.thread_set_mask();
        }
    }
}

// Called from pre_exec as well as Drop. Only async-signal-safe functions.
// Both transfers are initiated from the background, so block SIGTTOU
// temporarily and restore the caller's signal mask before returning.
fn set_foreground(fd: libc::c_int, group: libc::pid_t) -> io::Result<()> {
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
        let failed = libc::tcsetpgrp(fd, group) < 0;
        let error = failed.then(io::Error::last_os_error);
        if libc::sigprocmask(libc::SIG_SETMASK, old.as_ptr(), std::ptr::null_mut()) < 0 {
            return Err(io::Error::last_os_error());
        }
        error.map_or(Ok(()), Err)
    }
}

// Keep the leader unreaped while signalling its remaining workers.
// On platforms without waitid, wait for the cancellation deadline instead.
#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "freebsd"))]
fn exited(pid: libc::pid_t) -> bool {
    // SAFETY: waitid accepts a zeroed siginfo buffer. WNOHANG leaves
    // si_pid zero while the child is still running.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        libc::waitid(
            libc::P_PID,
            pid as _,
            &mut info,
            libc::WNOHANG | libc::WNOWAIT | libc::WEXITED,
        ) == 0
            && info.si_pid() == pid
    }
}
#[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "freebsd")))]
fn exited(_: libc::pid_t) -> bool {
    false
}

// Keep forwarding signals and enforcing the grace period even if a
// terminal, diagnostic sink or event file has stopped accepting writes.
#[derive(Default)]
struct SignalState {
    cancel: Option<(i32, Instant)>,
    forced: bool,
    finished: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Target {
    Command,
    PtySession,
    PtyJob,
}

impl Target {
    // The caller keeps the process group leader unreaped throughout.
    fn forward(self, pid: libc::pid_t, signal: libc::c_int) {
        // SAFETY: the caller owns this child and its group.
        unsafe {
            libc::kill(-pid, signal);
            // Cancellation can arrive after the job stopped but before
            // poll observed the stop. Let its handler run before escalation.
            if self == Self::PtyJob && matches!(signal, libc::SIGINT | libc::SIGTERM | libc::SIGHUP)
            {
                libc::kill(-pid, libc::SIGCONT);
            }
        }
    }
}

struct SignalMonitor {
    state: Arc<Mutex<SignalState>>,
    // The join handle retains the signal registrations until display and
    // terminal cleanup have finished, even after the worker has exited.
    worker: Option<std::thread::JoinHandle<signal_hook::iterator::Signals>>,
}

impl SignalMonitor {
    fn start(
        pid: libc::pid_t,
        mut signals: signal_hook::iterator::Signals,
        target: Target,
    ) -> io::Result<Self> {
        let grace = Duration::from_secs(if target == Target::PtyJob { 1 } else { 2 });
        let state = Arc::new(Mutex::new(SignalState::default()));
        let shared = state.clone();
        let worker = std::thread::Builder::new()
            .name("clx-signals".into())
            .spawn(move || {
                loop {
                    let mut control = shared.lock().unwrap();
                    if control.finished || control.forced {
                        return signals;
                    }
                    let mut stop = false;
                    let mut cancel = None;
                    for sig in signals.pending() {
                        if sig == libc::SIGTSTP {
                            stop = true;
                        } else {
                            cancel = Some(sig);
                        }
                    }
                    let next = if let Some((_, deadline)) = control.cancel {
                        if Instant::now() >= deadline
                            || exited(pid)
                            || (cancel.is_some() && target != Target::PtySession)
                        {
                            control.forced = true;
                            Some(libc::SIGKILL)
                        } else if target == Target::PtySession {
                            // The session leader must be running to forward
                            // cancellation and reap its separate job group.
                            // A concurrent Ctrl-Z may have just stopped it.
                            Some(cancel.unwrap_or(libc::SIGCONT))
                        } else {
                            None
                        }
                    } else if let Some(sig) = cancel {
                        control.cancel = Some((sig, Instant::now() + grace));
                        Some(sig)
                    } else {
                        stop.then_some(if target != Target::Command {
                            libc::SIGTSTP
                        } else {
                            libc::SIGSTOP
                        })
                    };
                    if let Some(sig) = next {
                        // poll holds this same lock while reaping the group leader.
                        target.forward(pid, sig);
                    }
                    drop(control);
                    std::thread::park_timeout(Duration::from_millis(10));
                }
            })?;
        Ok(Self {
            state,
            worker: Some(worker),
        })
    }

    fn cancellation(&self) -> Option<i32> {
        self.state.lock().unwrap().cancel.map(|(sig, _)| sig)
    }
}

impl Drop for SignalMonitor {
    fn drop(&mut self) {
        self.state.lock().unwrap().finished = true;
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

fn execute(
    mut command: Command,
    label: String,
    format: Format,
    mut log: Option<File>,
    rex: bool,
    recorder: Option<Recorder>,
    pty: bool,
) -> io::Result<u8> {
    if let Some(r) = &recorder {
        command.env("CLX_RUN_ID", r.id());
    }
    let (read, write) = io::pipe()?;
    let mut pipe = reader(read)?;
    let fd = write.as_raw_fd();
    command
        .env("CLX_PROTOCOL_VERSION", protocol::VERSION)
        .env("CLX_PROGRESS_FD", fd.to_string())
        .env("CLX_PARENT_ID", protocol::ROOT);
    let mut foreground = Foreground::current();
    let mut bridge = if pty {
        if !foreground.transferred || format != Format::Terminal {
            return Err(io::Error::other(
                "--pty requires a foreground terminal display",
            ));
        }
        foreground.transferred = false;
        Some(pty::Bridge::prepare(&mut command)?)
    } else {
        command.process_group(0);
        None
    };
    let transfer = foreground.transferred;
    // Set inheritance only in the child. Never leak the pipe to other spawns.
    // SAFETY: fcntl is async-signal-safe; write stays alive through spawn.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            if transfer {
                set_foreground(libc::STDIN_FILENO, libc::getpid())?;
            }
            Ok(())
        });
    }
    let live = format == Format::Terminal;
    if live && !pty {
        command.stderr(Stdio::piped());
        if io::stdout().is_terminal() {
            command.stdout(Stdio::piped());
        }
    }
    let signals = signal_hook::iterator::Signals::new([
        libc::SIGINT,
        libc::SIGTERM,
        libc::SIGHUP,
        libc::SIGTSTP,
    ])?;
    let mut session = Session::new(label);
    let mut display = Display {
        rex,
        recorder,
        ..Display::default()
    };
    display.record(&session, 0, None);
    let mut raw = bridge.as_ref().map(pty::Bridge::raw).transpose()?;
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            drop(foreground);
            let result = launch_error(error);
            // Other launch errors are diagnosed by the CLI and exit 2.
            let exit = result.as_ref().copied().unwrap_or(2);
            display.finish(&mut session, format, 0, exit, false, &mut log);
            return result;
        }
    };
    drop(command);
    drop(write);
    let setup = (|| -> io::Result<_> {
        foreground.enable_writes()?;
        let stdout = child.stdout.take().map(reader).transpose()?;
        let stderr = child.stderr.take().map(reader).transpose()?;
        let monitor = SignalMonitor::start(
            child.id() as _,
            signals,
            if pty {
                Target::PtySession
            } else {
                Target::Command
            },
        )?;
        Ok((stdout, stderr, monitor))
    })();
    let (mut stdout, mut stderr, monitor) = match setup {
        Ok(parts) => parts,
        Err(error) => {
            // SAFETY: setup failed before starting a monitor or reaping.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
            return Err(error);
        }
    };
    let start = Instant::now();
    let mut next = Duration::from_millis(150);
    let status = loop {
        let elapsed = start.elapsed();
        let t = elapsed.as_secs() as u32;
        let result = foreground.poll(
            &mut child,
            &mut display,
            &monitor,
            &mut raw,
            bridge.as_ref(),
        )?;
        if let Some(bridge) = &mut bridge {
            if result.is_none() {
                bridge.input();
            }
            bridge.output(&mut display, result.is_some());
        }
        drain(&mut pipe, result.is_some(), |bytes| {
            session.feed_frames(elapsed, bytes, |event| {
                if format != Format::Jsonl
                    && let Some(file) = log.as_mut()
                    && writeln!(file, "{}", serde_json::to_string(event).unwrap()).is_err()
                {
                    log = None;
                    display.clear();
                    let _ = writeln!(io::stderr(), "clx: unable to continue recording events");
                }
            })
        });
        if let Some(out) = &mut stdout {
            drain(out, result.is_some(), |bytes| {
                display.output(&mut io::stdout(), bytes)
            });
        }
        if let Some(err) = &mut stderr {
            drain(err, result.is_some(), |bytes| {
                display.output(&mut io::stderr(), bytes)
            });
        }
        if let Some(status) = result {
            session.tick(elapsed);
            break status;
        }
        if elapsed >= next && monitor.cancellation().is_none() {
            session.tick(elapsed);
            display.record(&session, t, None);
            if format == Format::Jsonl {
                display.snapshot(&session, t, None, &mut log);
            } else {
                display.draw(&session, format, t, false);
            }
            next = elapsed + Duration::from_millis(100);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    drop(raw);
    drop(foreground);
    let cancellation = monitor.cancellation();
    let exit = cancellation.map_or_else(|| code(status), |sig| 128 + sig as u8);
    let t = start.elapsed().as_secs() as u32;
    display.finish(
        &mut session,
        format,
        t,
        exit,
        cancellation.is_some(),
        &mut log,
    );
    if session.rejected > 0 {
        let _ = writeln!(
            io::stderr(),
            "clx: ignored {} invalid progress records",
            session.rejected
        );
    }
    Ok(exit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_before_the_first_stop_poll_runs_the_pty_jobs_handler() {
        let mut child = Command::new("sh")
            .args(["-c", "trap 'exit 42' TERM; kill -STOP $$; exit 9"])
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id() as libc::pid_t;
        let mut status = 0;
        // SAFETY: observe only this child. A stop leaves the leader unreaped.
        assert_eq!(
            unsafe { libc::waitpid(pid, &mut status, libc::WUNTRACED) },
            pid
        );
        assert!(libc::WIFSTOPPED(status));
        // The monitor forwards cancellation without Foreground::poll
        // having performed its usual stop/continue handshake.
        Target::PtyJob.forward(pid, libc::SIGTERM);
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert_eq!(status.code(), Some(42));
                break;
            }
            if start.elapsed() > Duration::from_secs(3) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("TERM handler stayed suspended");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn exit_drain_reads_the_whole_backlog_and_stops_at_the_snapshot() {
        let backlog = 1024 * 1024 + 17;
        let mut reader = std::io::repeat(42);
        let mut read = 0;
        super::drain_bytes(&mut reader, backlog, |bytes| read += bytes.len());
        assert_eq!(read, backlog);
    }
}
