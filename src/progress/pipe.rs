//! CLX/1 producer. Only public labels, explicitly reported
//! details and counters cross the pipe. Templates and logs remain private.
//!
//! Call [`attach`] once before building any jobs. With no compatible parent,
//! the regular output settings apply. With a parent, only jobs marked with
//! [`super::ProgressJobBuilder::activity`] emit progress. Diagnostics still
//! go to stderr. See the protocol in the repository for the wire format.
use super::{ProgressJob, ProgressStatus};
use nix::libc;
use serde::{Deserialize, Serialize};
use std::{
    env, io,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

pub const VERSION: &str = "1";
pub const MAX_RECORD: usize = 512; // portable PIPE_BUF, including LF
pub const ROOT: &str = "root";

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Record {
    Start {
        id: String,
        #[serde(default)]
        parent: Option<String>,
        label: String,
        #[serde(default)]
        total: Option<u64>,
        #[serde(default)]
        unit: Option<String>,
    },
    Progress {
        id: String,
        done: u64,
        total: u64,
        #[serde(default)]
        unit: Option<String>,
    },
    Waiting {
        id: String,
        on: String,
    },
    Blocked {
        id: String,
        kind: crate::execution::Blocker,
    },
    Resume {
        id: String,
    },
    Reset {
        id: String,
    },
    Advance {
        id: String,
        #[serde(default = "one")]
        by: u64,
    },
    Message {
        id: String,
        message: String,
    },
    Finish {
        id: String,
        outcome: Outcome,
    },
}
fn one() -> u64 {
    1
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Success,
    Failure,
}

pub fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}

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

/// Write one bounded JSON line in a single system call. A missing or closed
/// host is a no-op. Use this only with a cooperating parent that drains the
/// pipe, as a full blocking pipe will delay the producer.
pub fn send(record: &Record) -> io::Result<()> {
    let Some(fd) = descriptor() else {
        return Ok(());
    };
    let mut line = serde_json::to_vec(record)?;
    line.push(b'\n');
    if line.len() > MAX_RECORD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "CLX record exceeds 512 bytes",
        ));
    }
    loop {
        // SAFETY: no ownership of the inherited fd is taken. One write keeps
        // independent producers from interleaving records.
        let n = unsafe { libc::write(fd, line.as_ptr().cast(), line.len()) };
        if n == line.len() as isize {
            return Ok(());
        }
        if n >= 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::BrokenPipe => return Ok(()),
            _ => return Err(error),
        }
    }
}

static HOST: OnceLock<String> = OnceLock::new();

/// Opt in to forwarding progress to an inherited CLX/1 pipe before any
/// jobs start. The caller must keep the inherited descriptor open.
pub fn attach() -> bool {
    let parent = parent();
    if descriptor().is_none() || !valid_id(&parent) || super::is_disabled() {
        return false;
    }
    HOST.get_or_init(|| parent);
    true
}

/// Whether the process has opted in to reporting to its parent.
pub fn attached() -> bool {
    HOST.get().is_some()
}

#[derive(Default)]
enum Phase {
    #[default]
    New,
    Ancestor,
    Started {
        count: Option<Sample>,
        operation: usize,
    },
    Finished,
}

struct Sample {
    done: usize,
    total: usize,
    at: Instant,
}

impl Sample {
    fn changed(&self, done: usize, total: usize, force: bool) -> bool {
        if self.total != total || done < self.done {
            return true;
        }
        // A download can advance on every buffer read. Keep endpoints,
        // boundaries and small counts exact without flooding the host.
        done != self.done
            && (force
                || total <= 100
                || done == total
                || self.at.elapsed() >= Duration::from_millis(75))
    }
}

pub(super) struct Activity {
    unit: Option<String>,
    label: String,
    phase: Mutex<Phase>,
}

fn job_id(job: &ProgressJob) -> String {
    format!("job.{}.{}", std::process::id(), job.id)
}

impl Activity {
    pub(super) fn new(label: String, unit: Option<String>) -> Option<Self> {
        (!label.trim().is_empty()).then_some(Self {
            label,
            unit,
            phase: Mutex::default(),
        })
    }

    // A child can run before its parent changes from hidden or pending.
    // Announce labeled ancestors first. Locks are acquired only up the tree,
    // holding the parent until this start is written so a finish cannot race it.
    fn start(&self, job: &ProgressJob) -> io::Result<()> {
        // Private jobs are transparent in the public activity tree.
        let parent = std::iter::successors(job.parent.upgrade(), |p| p.parent.upgrade())
            .find(|p| p.activity.is_some());
        let mut parent_id = HOST.get().cloned();
        let mut guard = None;
        if let Some(parent) = &parent
            && let Some(activity) = &parent.activity
        {
            let mut phase = activity.phase.lock().unwrap();
            if matches!(*phase, Phase::New) {
                *phase = if activity.start(parent).is_ok() {
                    Phase::Ancestor
                } else {
                    Phase::Finished
                };
            }
            if !matches!(*phase, Phase::Finished) {
                parent_id = Some(job_id(parent));
                guard = Some(phase);
            }
        }
        let result = send(&Record::Start {
            id: job_id(job),
            parent: parent_id,
            label: self.label.clone(),
            total: None,
            unit: None,
        });
        drop(guard);
        result
    }

    // Serialize just this job's notifications. Never hold the global job
    // list, terminal lock or a counter lock while writing to a pipe.
    pub(super) fn report(&self, job: &ProgressJob, message: Option<&str>, removed: bool) {
        let mut phase = self.phase.lock().unwrap();
        if matches!(*phase, Phase::Finished) {
            return;
        }
        let status = job.status.lock().unwrap().clone();
        let finishing = removed || !(status.is_active() || status == ProgressStatus::Pending);
        let id = job_id(job);
        let operation = *job.operation_index.lock().unwrap();
        if matches!(*phase, Phase::New | Phase::Ancestor) {
            if !removed && matches!(status, ProgressStatus::Hide | ProgressStatus::Pending) {
                return;
            }
            if matches!(*phase, Phase::New) && (removed || self.start(job).is_err()) {
                *phase = Phase::Finished;
                return;
            }
            *phase = Phase::Started {
                count: None,
                operation,
            };
        }
        let current = job.progress_current.lock().unwrap().unwrap_or(0);
        let total = job
            .progress_total
            .lock()
            .unwrap()
            .filter(|&t| t > 0 && current <= t);
        if let Phase::Started {
            count,
            operation: previous,
        } = &mut *phase
            && (*previous != operation || (total.is_none() && count.is_some()))
        {
            let _ = send(&Record::Reset { id: id.clone() });
            *count = None;
            *previous = operation;
        }
        if let Some(total) = total
            && let Phase::Started { count, .. } = &mut *phase
            && count
                .as_ref()
                .is_none_or(|last| last.changed(current, total, finishing || message.is_some()))
        {
            let _ = send(&Record::Progress {
                id: id.clone(),
                done: current as u64,
                total: total as u64,
                unit: self.unit.clone(),
            });
            *count = Some(Sample {
                done: current,
                total,
                at: Instant::now(),
            });
        }
        if let Some(message) = message {
            let _ = send(&Record::Message {
                id: id.clone(),
                message: message.to_owned(),
            });
        }
        if finishing {
            let outcome = if status == ProgressStatus::Failed {
                Outcome::Failure
            } else {
                Outcome::Success
            };
            let _ = send(&Record::Finish { id, outcome });
            *phase = Phase::Finished;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_keep_transitions_and_bound_high_frequency_updates() {
        let mut last = Sample {
            done: 10,
            total: 1000,
            at: Instant::now() + Duration::from_secs(1),
        };
        assert!(!last.changed(11, 1000, false));
        assert!(last.changed(11, 1000, true));
        assert!(last.changed(1000, 1000, false));
        assert!(last.changed(0, 1000, false));
        assert!(last.changed(10, 2000, false));
        last.at = Instant::now() - Duration::from_millis(100);
        assert!(last.changed(11, 1000, false));
        assert!(!last.changed(10, 1000, true));
    }
}
