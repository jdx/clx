//! One display for a process tree. A Unix host supervises the command
//! and accepts progress over CLX/1. Jobs publish only public activity data.
//!
//! ```no_run
//! # #[cfg(unix)] {
//! use clx::execution::Host;
//! use std::process::Command;
//!
//! let mut check = Command::new("sh");
//! check.args(["-c", "clx start --id tests Tests; clx finish tests"]);
//! let exit = Host::new("Check project").run(check)?;
//! # }
//! # Ok::<(), std::io::Error>(())
//! ```
//!
//! A task runner with its own event loop can feed CLX/1 bytes into
//! `protocol::Session` and render the resulting [`Run`] itself.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub mod demo;
pub mod render;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum State {
    Running,
    Waiting { on: u32 },
    Blocked { kind: Blocker },
    Done,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Blocker {
    Auth,
    Permission,
    Question,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Count {
    pub done: u64,
    pub total: u64,
    pub unit: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Activity {
    pub id: u32,
    pub parent: Option<u32>,
    pub label: String,
    pub detail: String,
    #[serde(flatten)]
    pub state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<Count>,
    pub changed_at: u32,
}

#[derive(Clone, Debug)]
pub enum Event {
    Start {
        id: u32,
        parent: Option<u32>,
        label: String,
    },
    Update {
        id: u32,
        state: State,
        detail: String,
        count: Option<Count>,
    },
}

#[derive(Default, Debug)]
pub struct Run {
    pub activities: BTreeMap<u32, Activity>,
    pub sequence: u64,
}

fn single_line(mut text: String) -> String {
    text.retain(|c| {
        !c.is_control() && !matches!(c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
    });
    text
}

impl Run {
    pub fn apply(&mut self, at: u32, event: Event) {
        match event {
            Event::Start { id, parent, label } => {
                self.activities.insert(
                    id,
                    Activity {
                        id,
                        parent,
                        label: single_line(label),
                        state: State::Running,
                        detail: String::new(),
                        count: None,
                        changed_at: at,
                    },
                );
            }
            Event::Update {
                id,
                state,
                detail,
                count,
            } => {
                let item = self.activities.get_mut(&id).expect("start before update");
                item.state = state;
                item.detail = single_line(detail);
                item.count = count.map(|mut c| {
                    c.unit = single_line(c.unit);
                    c
                });
                item.changed_at = at;
            }
        }
        self.sequence += 1;
    }
    /// Report a live root total or the only top-level activity's live count.
    /// Finished counts are historical, and parallel units may differ.
    pub fn percent(&self) -> Option<u8> {
        let root = self.root();
        if matches!(root.state, State::Done | State::Failed) {
            return None;
        }
        let count = if let Some(count) = &root.count {
            count
        } else {
            let mut top = self
                .activities
                .values()
                .filter(|a| a.parent == Some(root.id));
            let first = top.next()?;
            if top.next().is_some() || matches!(first.state, State::Done | State::Failed) {
                return None;
            }
            first.count.as_ref()?
        };
        (count.total > 0)
            .then(|| (100u128 * count.done.min(count.total) as u128 / count.total as u128) as u8)
    }

    pub fn depth(&self, item: &Activity) -> usize {
        let mut depth = 0;
        let mut next = item.parent;
        while let Some(id) = next {
            depth += 1;
            next = self.activities[&id].parent;
        }
        depth
    }
    pub fn root(&self) -> &Activity {
        self.activities
            .values()
            .find(|a| a.parent.is_none())
            .expect("run has a root")
    }
    // A known dependency wait never asks the user to intervene.
    pub fn focus(&self) -> &Activity {
        let root = self.root();
        if root.state == State::Done {
            return root;
        }
        self.activities
            .values()
            .filter(|a| {
                a.parent.is_some() && (root.state != State::Failed || a.state == State::Failed)
            })
            .min_by_key(|a| {
                (
                    match a.state {
                        State::Failed => 0,
                        State::Blocked { .. } => 1,
                        State::Waiting { .. } => 2,
                        _ => 3,
                    },
                    std::cmp::Reverse(self.depth(a)),
                )
            })
            .filter(|a| !matches!(a.state, State::Running | State::Done))
            .unwrap_or(root)
    }
}
#[cfg(any(unix, windows))]
pub mod ci_summary;
#[cfg(any(unix, windows))]
pub mod explain;
#[cfg(any(unix, windows))]
mod history;
#[cfg(any(unix, windows))]
pub mod protocol;
#[cfg(unix)]
pub mod recording;
#[cfg(any(unix, windows))]
pub mod snapshot;
#[cfg(windows)]
pub mod windows;

#[cfg(unix)]
mod host;
#[cfg(unix)]
pub use host::Host;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format {
    Terminal,
    Ci,
    Agent,
    Jsonl,
}

impl Format {
    /// Select agent output first, including when a coding agent allocates a PTY.
    pub fn detect() -> Self {
        use std::io::IsTerminal;
        let tty = std::io::stderr().is_terminal() && std::env::var("TERM").as_deref() != Ok("dumb");
        Self::select(tty, mise_agent_env::is_agent(), is_ci::cached())
    }

    pub fn select(tty: bool, agent: bool, ci: bool) -> Self {
        if agent {
            Format::Agent
        } else if ci || !tty {
            Format::Ci
        } else {
            Format::Terminal
        }
    }
}
