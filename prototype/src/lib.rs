//! A renderer-independent run. Only public, displayable data belongs here.
use serde::Serialize;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Blocker {
    Auth,
    Permission,
    Question,
}

#[derive(Clone, Debug, Serialize)]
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
            .filter(|a| a.parent.is_some())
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
#[cfg(unix)]
pub mod protocol;

#[cfg(unix)]
pub mod host;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format {
    Terminal,
    Ci,
    Agent,
    Jsonl,
}

pub fn auto(tty: bool, agent: bool, ci: bool) -> Format {
    if agent {
        Format::Agent
    } else if ci || !tty {
        Format::Ci
    } else {
        Format::Terminal
    }
}
