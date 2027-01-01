//! CLX/1 records and bounded Unix pipe delivery. Only send public metadata.
use serde::{Deserialize, Serialize};
#[cfg(unix)]
mod transport;
#[cfg(unix)]
pub use transport::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Blocker {
    Auth,
    Permission,
    Question,
}

pub const VERSION: &str = "1";
pub const MAX_RECORD: usize = 512; // portable PIPE_BUF, including LF
pub const ROOT: &str = "root";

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
        kind: Blocker,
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

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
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
    pub fn outcome(self) -> Outcome {
        match self {
            Self::Failure | Self::Cancelled => Outcome::Failure,
            _ => Outcome::Success,
        }
    }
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
                outcome: result.outcome(),
            },
            metrics: Metrics::new(),
            result: Some(result),
        }
    }
    pub fn valid(&self) -> bool {
        self.metrics.len() <= 12
            && self
                .metrics
                .keys()
                .all(|k| k != "elapsed_ms" && k.len() <= 32 && valid_id(k))
            && (self.metrics.is_empty() || matches!(self.record, Record::Message { .. }))
            && self.result.is_none_or(
                |r| matches!(&self.record,Record::Finish{outcome,..} if *outcome==r.outcome()),
            )
    }
}
