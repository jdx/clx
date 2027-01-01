//! CLX/1. The wire IDs are scoped to a run; the renderer uses compact local IDs.
use super::{Count, Event, Run, State};
pub use crate::progress::pipe::*;
use std::collections::HashMap;

pub struct Session {
    pub run: Run,
    pub(super) history: super::history::History,
    ids: HashMap<String, u32>,
    line: Vec<u8>,
    pub rejected: u64,
}

impl Session {
    pub fn new(label: String) -> Self {
        let mut run = Run::default();
        run.apply(
            0,
            Event::Start {
                id: 1,
                parent: None,
                label,
            },
        );
        Self {
            run,
            history: Default::default(),
            ids: HashMap::from([(ROOT.into(), 1)]),
            line: Vec::new(),
            rejected: 0,
        }
    }

    /// Never buffer an unbounded partial line. Recover at the next newline.
    pub fn feed(&mut self, at: u32, bytes: &[u8], mut accepted: impl FnMut(&Record)) {
        for &byte in bytes {
            if byte == b'\n' {
                let parsed = serde_json::from_slice::<Record>(&self.line).ok();
                if self.line.len() < MAX_RECORD
                    && let Some(record) = parsed
                    && self.apply(at, &record).is_some()
                {
                    accepted(&record);
                } else {
                    self.rejected += 1;
                }
                self.line.clear();
            } else if self.line.len() < MAX_RECORD {
                self.line.push(byte);
            }
        }
    }

    fn active(&self, key: &str) -> Option<u32> {
        let id = *self.ids.get(key)?;
        (!matches!(
            self.run.activities.get(&id)?.state,
            State::Done | State::Failed
        ))
        .then_some(id)
    }

    fn apply(&mut self, t: u32, record: &Record) -> Option<()> {
        use Record::*;
        if let Start {
            id,
            parent,
            label,
            total,
            unit,
        } = record
        {
            let parent = self.active(parent.as_deref().unwrap_or(ROOT))?;
            if self.ids.len() >= 4096
                || !valid_id(id)
                || self.ids.contains_key(id)
                || self.run.depth(&self.run.activities[&parent]) >= 16
                || label.trim().is_empty()
                || *total == Some(0)
            {
                return None;
            }
            let local = self.ids.len() as u32 + 1;
            self.ids.insert(id.clone(), local);
            self.run.apply(
                t,
                Event::Start {
                    id: local,
                    parent: Some(parent),
                    label: label.clone(),
                },
            );
            if let Some(total) = total {
                self.run.apply(
                    t,
                    Event::Update {
                        id: local,
                        state: State::Running,
                        detail: String::new(),
                        count: Some(Count {
                            done: 0,
                            total: *total,
                            unit: unit.clone().unwrap_or_default(),
                        }),
                    },
                );
            }
            self.history.observe(&self.run, local, t, record);
            return Some(());
        }
        let key = match record {
            Start { .. } => unreachable!(),
            Waiting { id, .. }
            | Blocked { id, .. }
            | Resume { id }
            | Reset { id }
            | Progress { id, .. }
            | Advance { id, .. }
            | Message { id, .. }
            | Finish { id, .. } => id,
        };
        let id = self.active(key)?;
        if id == 1 {
            return None;
        }
        let a = &self.run.activities[&id];
        let mut state = a.state;
        let mut detail = a.detail.clone();
        let mut count = a.count.clone();
        match record {
            Progress {
                done, total, unit, ..
            } if done <= total && *total > 0 => {
                count = Some(Count {
                    done: *done,
                    total: *total,
                    unit: unit
                        .clone()
                        .or_else(|| count.map(|c| c.unit))
                        .unwrap_or_default(),
                });
            }
            Waiting { on, .. } => {
                let dependency = self.active(on)?;
                if dependency == id || dependency == 1 {
                    return None;
                }
                state = State::Waiting { on: dependency };
            }
            Blocked { kind, .. } => state = State::Blocked { kind: *kind },
            Resume { .. } => state = State::Running,
            Reset { .. } => {
                count = None;
                detail.clear();
            }
            Advance { by, .. } => {
                let c = count.as_mut()?;
                c.done = c.done.checked_add(*by)?;
                if c.done > c.total {
                    return None;
                }
            }
            Message { message, .. } => detail = message.clone(),
            Finish { outcome, .. } => {
                state = if *outcome == Outcome::Success {
                    State::Done
                } else {
                    State::Failed
                };
                // Preserve the last measured count in the final snapshot.
                // Only Reset discards it, and finishing never fabricates 100%.
            }
            _ => return None,
        }
        self.run.apply(
            t,
            Event::Update {
                id,
                state,
                detail,
                count,
            },
        );
        self.history.observe(&self.run, id, t, record);
        Some(())
    }
}
