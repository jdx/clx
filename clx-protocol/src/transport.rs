use super::*;
use std::{
    env, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{OnceLock, mpsc},
    time::Duration,
};
/// An absent or incompatible host makes instrumentation a no-op.
pub fn descriptor() -> Option<i32> {
    if env::var("CLX_PROTOCOL_VERSION").ok()?.as_str() != VERSION {
        return None;
    }
    let fd = env::var("CLX_PROGRESS_FD").ok()?.parse::<i32>().ok()?;
    if fd < 3 {
        return None;
    }
    // Do not treat a stale descriptor that now points to a regular file as a host.
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat writes the supplied stat buffer on success.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: fstat initialized the buffer on success.
    let mode = unsafe { stat.assume_init() }.st_mode;
    // SAFETY: F_GETFL takes no pointer, and fails for closed descriptors.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    (mode & libc::S_IFMT == libc::S_IFIFO
        && flags >= 0
        && flags & libc::O_ACCMODE == libc::O_WRONLY)
        .then_some(fd)
}

/// Default parent activity passed by the task runner.
pub fn parent() -> String {
    env::var("CLX_PARENT_ID").unwrap_or_else(|_| ROOT.into())
}

/// Environment for a *single* child. The caller must also preserve the FD.
/// Works with std, tokio and command builders that clear their environment.
pub fn child_env(id: &str) -> Option<[(&'static str, String); 3]> {
    if !valid_id(id) || disabled() {
        return None;
    }
    Some([
        ("CLX_PROTOCOL_VERSION", VERSION.into()),
        ("CLX_PROGRESS_FD", descriptor()?.to_string()),
        ("CLX_PARENT_ID", id.into()),
    ])
}
fn disabled() -> bool {
    env::var("CLX_NO_PROGRESS").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

struct Write {
    fd: OwnedFd,
    line: Vec<u8>,
    ack: mpsc::SyncSender<io::Result<()>>,
}

fn write(task: &Write) -> io::Result<()> {
    loop {
        // SAFETY: this thread owns the duplicate and the complete record.
        let n = unsafe {
            libc::write(
                task.fd.as_raw_fd(),
                task.line.as_ptr().cast(),
                task.line.len(),
            )
        };
        if n == task.line.len() as isize {
            return Ok(());
        }
        if n >= 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        let e = io::Error::last_os_error();
        match e.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::BrokenPipe => return Ok(()),
            _ => return Err(e),
        }
    }
}

fn complete_write(mut task: Write) {
    // The rendezvous fails if the caller timed out while the pipe was full.
    // A start delivered that late has no owner left to finish it.
    if let Err(mpsc::SendError(Ok(()))) = task.ack.send(write(&task))
        && let Ok(event) = serde_json::from_slice::<serde_json::Value>(&task.line)
        && event["event"] == "start"
        && let Some(id) = event["id"].as_str().filter(|id| valid_id(id))
    {
        task.line = serde_json::json!({
            "event":"finish", "id":id, "outcome":"failure", "result":Completion::Cancelled,
        })
        .to_string()
        .into_bytes();
        task.line.push(b'\n');
        let _ = write(&task);
    }
}

/// Never change O_NONBLOCK on an inherited open file description. One
/// writer preserves atomic ordering. A stalled observer costs at most one
/// bounded wait per concurrent caller, then delivery is disabled.
#[derive(Default)]
struct Writer {
    tx: OnceLock<Option<mpsc::SyncSender<Write>>>,
    stopped: std::sync::atomic::AtomicBool,
}
impl Writer {
    fn deliver(&self, fd: i32, line: Vec<u8>) -> io::Result<()> {
        use std::sync::atomic::Ordering::Relaxed;
        if self.stopped.load(Relaxed) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let tx = self.tx.get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel::<Write>(64);
            std::thread::Builder::new()
                .name("clx-writer".into())
                .spawn(move || {
                    // SAFETY: only the writer thread masks SIGPIPE.
                    unsafe {
                        let mut set = std::mem::zeroed();
                        libc::sigemptyset(&mut set);
                        libc::sigaddset(&mut set, libc::SIGPIPE);
                        if libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) != 0 {
                            return;
                        }
                    }
                    for task in rx {
                        complete_write(task);
                    }
                })
                .ok()?;
            Some(tx)
        });
        let tx = tx.as_ref().ok_or(io::ErrorKind::WouldBlock)?;
        // SAFETY: duplicate the inherited pipe, never take ownership of it.
        let raw = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fcntl returned an owned descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let (ack, rx) = mpsc::sync_channel(0);
        if tx.try_send(Write { fd, line, ack }).is_err() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => result,
            Err(_) => {
                self.stopped.store(true, Relaxed);
                Err(io::ErrorKind::WouldBlock.into())
            }
        }
    }
}

/// Send a typed CLX/1 record in a single bounded write. Callers supplying
/// their own serializable types are responsible for the wire schema.
pub fn send(value: &impl serde::Serialize) -> io::Result<()> {
    static WRITER: Writer = Writer {
        tx: OnceLock::new(),
        stopped: std::sync::atomic::AtomicBool::new(false),
    };
    let Some(fd) = descriptor().filter(|_| !disabled()) else {
        return Ok(());
    };
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    if line.len() > MAX_RECORD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "CLX record exceeds 512 bytes",
        ));
    }
    WRITER.deliver(fd, line)
}
/// An activity with an invocation-unique ID. Dropping an unfinished activity
/// records cancellation. No renderer or signal handling is installed.
#[derive(Debug)]
pub struct Activity {
    id: String,
    finished: bool,
}
impl Activity {
    pub fn start(label: &str) -> Option<Self> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let parent = parent();
        child_env(&parent)?;
        if label.trim().is_empty() {
            return None;
        }
        let id = format!(
            "worker.{}.{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        send(&serde_json::json!({
            "event": "start", "id": id, "parent": parent, "label": label,
        }))
        .ok()?;
        Some(Self {
            id,
            finished: false,
        })
    }
    pub fn child_env(&self) -> Option<[(&'static str, String); 3]> {
        child_env(&self.id)
    }
    pub fn report(&self, message: &str, metrics: Metrics) -> io::Result<()> {
        if !valid_metrics(&metrics) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        send(&serde_json::json!({
            "event": "message", "id": self.id, "message": message, "metrics": metrics,
        }))
    }
    fn complete(&self, result: Completion) {
        let outcome = if result.is_success() {
            "success"
        } else {
            "failure"
        };
        let _ = send(&serde_json::json!({
            "event": "finish", "id": self.id, "outcome": outcome, "result": result,
        }));
    }
    pub fn finish(mut self, result: Completion) {
        self.finished = true;
        self.complete(result);
    }
}
impl Drop for Activity {
    fn drop(&mut self) {
        if !self.finished {
            self.complete(Completion::Cancelled);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn late_start_is_cancelled_if_the_caller_has_timed_out() {
        use std::io::Read;
        let (mut reader, writer) = io::pipe().unwrap();
        let (ack, rx) = mpsc::sync_channel(0);
        drop(rx);
        complete_write(Write {
            fd: writer.into(),
            line: br#"{"event":"start","id":"late","label":"work"}
"#
            .to_vec(),
            ack,
        });
        let mut data = String::new();
        reader.read_to_string(&mut data).unwrap();
        let events: Vec<serde_json::Value> = data
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["event"], "start");
        assert_eq!(
            events[1],
            serde_json::json!({
                "event":"finish","id":"late","outcome":"failure","result":"cancelled",
            })
        );
    }

    #[test]
    fn full_pipe_cannot_block_the_command_or_change_shared_flags() {
        use std::time::Instant;
        let (reader, writer) = io::pipe().unwrap();
        let fd = writer.as_raw_fd();
        let transport = Writer::default();
        // Leave the reader open but deliberately undrained.
        let start = Instant::now();
        for _ in 0..8192 {
            if let Err(error) = transport.deliver(fd, vec![b'x'; MAX_RECORD]) {
                assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
                break;
            }
        }
        assert!(transport.stopped.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(
            transport.deliver(fd, b"start".to_vec()).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(start.elapsed() < Duration::from_secs(3));
        // SAFETY: writer is still alive.
        assert_eq!(
            unsafe { libc::fcntl(fd, libc::F_GETFL) } & libc::O_NONBLOCK,
            0
        );
        drop(reader);
    }
}
