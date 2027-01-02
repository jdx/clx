use super::*;
use std::io;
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
