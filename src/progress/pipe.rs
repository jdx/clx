//! CLX/1 producer. Only public labels, explicitly reported
//! details and counters cross the pipe. Templates and logs remain private.
//!
//! Call [`attach`] once before building any jobs. With no compatible parent,
//! the regular output settings apply. With a parent, only jobs marked with
//! [`super::ProgressJobBuilder::activity`] emit progress. Diagnostics still
//! go to stderr. See the protocol in the repository for the wire format.
use super::{ProgressJob, ProgressStatus};
pub use clx_protocol::{Activity as Worker, Completion, Metrics, child_env};
use serde::{Deserialize, Serialize};
use std::{
    io,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

pub const VERSION: &str = clx_protocol::VERSION;
pub const MAX_RECORD: usize = clx_protocol::MAX_RECORD;
pub const ROOT: &str = clx_protocol::ROOT;

#[derive(Clone, Debug, Serialize, Deserialize)]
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Success,
    Failure,
}

impl From<Completion> for Outcome {
    fn from(result: Completion) -> Self {
        if result.is_success() {
            Self::Success
        } else {
            Self::Failure
        }
    }
}

pub fn valid_id(id: &str) -> bool {
    clx_protocol::valid_id(id)
}

#[cfg(unix)]
pub fn descriptor() -> Option<i32> {
    clx_protocol::descriptor()
}

pub fn parent() -> String {
    clx_protocol::parent()
}

/// Send a single CLX/1 record. A missing or closed host is a no-op.
pub fn send(record: &Record) -> io::Result<()> {
    clx_protocol::send(record)
}

/// Extensions ride on ordinary messages and finishes so a CLX/1 host
/// without metrics support can still show the summary and outcome.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Frame {
    #[serde(flatten)]
    pub record: Record,
    #[serde(default, skip_serializing_if = "Metrics::is_empty")]
    pub metrics: Metrics,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Completion>,
}

impl Frame {
    pub fn message(id: &str, message: &str, metrics: Metrics) -> Self {
        Self {
            record: Record::Message {
                id: id.into(),
                message: message.into(),
            },
            metrics,
            result: None,
        }
    }
    pub fn finish(id: &str, result: Completion) -> Self {
        Self {
            record: Record::Finish {
                id: id.into(),
                outcome: result.into(),
            },
            metrics: Metrics::new(),
            result: Some(result),
        }
    }
    pub fn valid(&self) -> bool {
        clx_protocol::valid_metrics(&self.metrics)
            && (self.metrics.is_empty() || matches!(self.record, Record::Message { .. }))
            && self.result.is_none_or(
                |r| matches!(&self.record, Record::Finish { outcome, .. } if *outcome == Outcome::from(r)),
            )
    }
}
impl Frame {
    pub fn send(&self) -> io::Result<()> {
        if !self.valid() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        clx_protocol::send(self)
    }
}

/// Finish an activity, naming the file that holds its output. See [`clx_protocol::finish`].
#[cfg(any(unix, windows))]
pub fn finish_with_log(id: &str, result: Completion, log: &std::path::Path) -> io::Result<()> {
    clx_protocol::finish(id, result, Some(log))
}

#[doc(hidden)]
pub use clx_protocol::log_stamp;

static HOST: OnceLock<String> = OnceLock::new();

/// Opt in to forwarding progress to an inherited CLX/1 pipe before any
/// jobs start. The caller must keep the inherited descriptor open.
pub fn attach() -> bool {
    let parent = parent();
    #[cfg(unix)]
    let missing = descriptor().is_none();
    #[cfg(windows)]
    let missing = clx_protocol::slot().is_none();
    if missing || !valid_id(&parent) || super::is_disabled() {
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

    pub(super) fn public_id(&self, job: &ProgressJob) -> Option<String> {
        self.report(job, None, false);
        let phase = self.phase.lock().unwrap();
        matches!(*phase, Phase::Started { .. } | Phase::Ancestor).then(|| job_id(job))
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
    #[test]
    fn extensions_are_valid_legacy_records() {
        for result in [
            Completion::Skipped,
            Completion::Cached,
            Completion::Cancelled,
        ] {
            let bytes = serde_json::to_vec(&Frame::finish("step", result)).unwrap();
            assert!(
                matches!(serde_json::from_slice::<Record>(&bytes).unwrap(),Record::Finish{outcome,..} if outcome == Outcome::from(result))
            );
        }
        let mut frame = Frame::message("worker", "cached", [("hits".into(), 2)].into());
        assert!(frame.valid());
        frame.metrics.insert("private name".into(), 1);
        assert!(!frame.valid());
    }
}
