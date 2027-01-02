use super::*;
use std::{io, path::Path};
/// Finish an activity by its ID. `log` is the absolute path of a file that holds its
/// output, for `clx failure`. Only the path is sent. A path that doesn't fit in a
/// record is left out, so the activity still finishes.
pub fn finish(id: &str, result: Completion, log: Option<&Path>) -> io::Result<()> {
    let outcome = if result.is_success() {
        "success"
    } else {
        "failure"
    };
    let record = serde_json::json!({
        "event": "finish", "id": id, "outcome": outcome, "result": result,
    });
    if let Some(log) = log.and_then(Path::to_str).filter(|log| valid_log(log)) {
        let mut record = record.clone();
        record["log"] = log.into();
        // Now, since another run can replace the file before the host reads this.
        if let Ok(meta) = std::fs::metadata(log) {
            record["log_stamp"] = log_stamp(&meta).into();
        }
        match send(&record) {
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => {}
            sent => return sent,
        }
    }
    send(&record)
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
    fn complete(&self, result: Completion, log: Option<&Path>) {
        let _ = finish(&self.id, result, log);
    }
    pub fn finish(mut self, result: Completion) {
        self.finished = true;
        self.complete(result, None);
    }
    /// Like `finish`, and say which file holds this activity's output.
    pub fn finish_with_log(mut self, result: Completion, log: &Path) {
        self.finished = true;
        self.complete(result, Some(log));
    }
}
impl Drop for Activity {
    fn drop(&mut self) {
        if !self.finished {
            self.complete(Completion::Cancelled, None);
        }
    }
}
