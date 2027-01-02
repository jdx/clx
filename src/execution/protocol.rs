//! CLX/1. The wire IDs are scoped to a run; the renderer uses compact local IDs.
use super::{Count, Event, Run, State};
pub use crate::progress::pipe::*;
use std::collections::HashMap;

// Not part of `Frame`: a relay to another machine drops it, where the path means nothing.
#[derive(serde::Deserialize)]
struct Log {
    log: Option<String>,
    log_stamp: Option<String>,
}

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
        self.feed_frames(std::time::Duration::from_secs(at.into()), bytes, |frame| {
            accepted(&frame.record)
        });
    }

    /// Like feed, but preserve optional CLX/1 fields when relaying or recording.
    pub fn feed_frames(
        &mut self,
        elapsed: std::time::Duration,
        bytes: &[u8],
        mut accepted: impl FnMut(&Frame),
    ) {
        let at = elapsed.as_secs() as u32;
        self.history.time_ms = elapsed.as_millis() as u64;
        for &byte in bytes {
            if byte == b'\n' {
                let parsed = serde_json::from_slice::<Frame>(&self.line).ok();
                if self.line.len() < MAX_RECORD
                    && let Some(record) = parsed
                    && record.valid()
                    && self.apply(at, &record.record).is_some()
                {
                    let key = match &record.record {
                        Record::Message { id, .. }
                        | Record::Finish { id, .. }
                        | Record::Reset { id } => Some(id),
                        _ => None,
                    };
                    if let Some(key) = key {
                        let id = self.ids[key];
                        self.history
                            .extend(id, self.run.activities[&id].state, &record);
                        if matches!(record.record, Record::Finish { .. })
                            && let Ok(Log {
                                log: Some(log),
                                log_stamp,
                            }) = serde_json::from_slice(&self.line)
                            && clx_protocol::valid_log(&log)
                        {
                            self.history.set_log(id, log, log_stamp);
                        }
                    }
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

    /// Advance the observation clock even when a worker has stopped writing.
    pub fn tick(&mut self, elapsed: std::time::Duration) {
        self.history.time_ms = elapsed.as_millis() as u64;
        self.history.tick(elapsed.as_secs() as u32);
    }

    /// Snapshot all public activity data, including completed work.
    pub fn snapshot(&self, t: u32) -> serde_json::Value {
        let mut data = super::render::live_snapshot(&self.run, t);
        data["elapsed_ms"] = self.history.time_ms.max(u64::from(t) * 1000).into();
        data["report"] = self.history.report(&self.run, t);
        data["report"]["quiet_ms"] = self
            .history
            .time_ms
            .saturating_sub(self.history.last_change_ms)
            .into();
        data["rejected"] = self.rejected.into();
        for item in data["activities"].as_array_mut().unwrap() {
            self.history.annotate(item, t);
        }
        data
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
            self.history.set_key(local, id.clone());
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
            Message { message, .. } => detail = super::single_line(message.clone()),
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
        if let Some(c) = &mut count {
            c.unit = super::single_line(std::mem::take(&mut c.unit));
        }
        if state != a.state || count != a.count || detail != a.detail {
            self.history.last_change_ms = self.history.time_ms;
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
