//! CLX/1 records and bounded Unix pipe delivery. Only send public metadata.
use serde::{Deserialize, Serialize};
#[cfg(unix)]
mod transport;
#[cfg(unix)]
pub use transport::*;

pub const VERSION: &str = "1";
pub const MAX_RECORD: usize = 512; // portable PIPE_BUF, including LF
pub const ROOT: &str = "root";

pub fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}

/// Whether a finish record can name this file as the activity's log.
pub fn valid_log(path: &str) -> bool {
    std::path::Path::new(path).is_absolute() && !path.contains(char::is_control)
}

/// Tells a log from one that was written later to the same path.
#[doc(hidden)]
pub fn log_stamp(meta: &std::fs::Metadata) -> String {
    let at = meta
        .modified()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .unwrap_or_default()
        .as_nanos();
    #[cfg(unix)]
    let file = std::os::unix::fs::MetadataExt::ino(meta);
    #[cfg(windows)]
    let file = 0;
    format!("{file}-{}-{at}", meta.len())
}

/// Public aggregate counters. Names must be short identifiers, never user data.
pub type Metrics = std::collections::BTreeMap<String, u64>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Completion {
    Success,
    Failure,
    Cached,
    Skipped,
    Cancelled,
}

impl Completion {
    pub fn is_success(self) -> bool {
        matches!(self, Self::Success | Self::Cached | Self::Skipped)
    }
}

pub fn valid_metrics(metrics: &Metrics) -> bool {
    metrics.len() <= 12
        && metrics
            .keys()
            .all(|k| k != "elapsed_ms" && k.len() <= 32 && valid_id(k))
}

#[cfg(any(unix, windows))]
mod activity;
#[cfg(any(unix, windows))]
pub use activity::{Activity, finish};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;
