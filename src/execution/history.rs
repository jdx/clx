//! Measured activity lifetimes and public milestones. Never collect process output.
use super::{Run, State, protocol::Record};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

const STALL: u32 = 15;
const RECENT: usize = 12;

#[derive(Default)]
struct Timing {
    key: String,
    log: Option<(String, Option<String>)>,
    waited_on: Vec<u32>,
    wait_since: Option<u64>,
    wait_ms: u64,
    start: u32,
    start_ms: u64,
    end_ms: Option<u64>,
    metrics: clx_protocol::Metrics,
    result: Option<clx_protocol::Completion>,
    bytes: Option<(u64, u64)>,
    last_byte: u32,
    stalled: bool,
    longest: u32,
    retries: u32,
    leaf: bool,
}

#[derive(Default)]
pub(super) struct History {
    timing: BTreeMap<u32, Timing>,
    // Event order, newest first. Whole-second timestamps often tie.
    failure_ids: VecDeque<u32>,
    recent: VecDeque<(u32, u32, String)>,
    pub revision: u64,
    pub time_ms: u64,
    pub last_change_ms: u64,
    notice: Option<(u32, String)>,
}

fn path(run: &Run, mut id: u32) -> String {
    let mut labels = Vec::new();
    while id != 1 {
        let a = &run.activities[&id];
        labels.push(a.label.as_str());
        id = a.parent.unwrap_or(1);
    }
    labels.reverse();
    labels.join(" → ")
}

// Ordered commits form a chain. Count indirect dependents as well.
// A worker can only wait on one other activity at a time, and the
// stalled root is running, so cycles cannot be reachable from it.
fn waiting_count(run: &Run, id: u32) -> usize {
    let mut dependents = BTreeMap::<u32, Vec<u32>>::new();
    for a in run.activities.values() {
        if let State::Waiting { on } = a.state {
            dependents.entry(on).or_default().push(a.id);
        }
    }
    let mut stack = vec![id];
    let mut count = 0;
    while let Some(id) = stack.pop() {
        if let Some(children) = dependents.remove(&id) {
            count += children.len();
            stack.extend(children);
        }
    }
    count
}

impl Timing {
    // A dependency and a capacity constraint can overlap. Measure their
    // union once, including a metric-only change on a running activity.
    fn update_wait(&mut self, state: State, now_ms: u64) {
        let waiting = matches!(state, State::Waiting { .. })
            || (state == State::Running && self.metrics.get("capacity_wait") == Some(&1));
        if waiting {
            self.wait_since.get_or_insert(now_ms);
        } else if let Some(start) = self.wait_since.take() {
            self.wait_ms += now_ms.saturating_sub(start);
        }
    }

    fn durations(&self, now_ms: u64) -> (u64, u64) {
        let end = self.end_ms.unwrap_or(now_ms);
        let ongoing = self.wait_since.map_or(0, |start| end.saturating_sub(start));
        (
            end.saturating_sub(self.start_ms),
            self.wait_ms.saturating_add(ongoing),
        )
    }
}

impl History {
    pub fn extend(&mut self, id: u32, state: State, frame: &super::protocol::Frame) {
        let timing = self.timing.get_mut(&id).unwrap();
        if !frame.metrics.is_empty() || matches!(frame.record, Record::Reset { .. }) {
            if timing.metrics != frame.metrics {
                self.last_change_ms = self.time_ms;
            }
            timing.metrics.clone_from(&frame.metrics);
            timing.update_wait(state, self.time_ms);
        }
        if matches!(frame.record, Record::Finish { .. }) {
            timing.end_ms = Some(self.time_ms);
        }
        timing.result = frame.result;
    }

    /// The ID the reporting tool gave the activity, to find it again in a recording.
    pub fn set_key(&mut self, id: u32, key: String) {
        self.timing.get_mut(&id).unwrap().key = key;
    }

    pub fn set_log(&mut self, id: u32, log: String, stamp: Option<String>) {
        // A tool that writes its own records may send none.
        let stamp = stamp.or_else(|| {
            let meta = std::fs::metadata(&log).ok()?;
            Some(clx_protocol::log_stamp(&meta))
        });
        self.timing.get_mut(&id).unwrap().log = Some((log, stamp));
    }

    pub fn annotate(&self, item: &mut Value, t: u32) {
        let Some(m) = self.timing.get(&(item["id"].as_u64().unwrap() as u32)) else {
            return;
        };
        let end = if matches!(item["state"].as_str(), Some("done" | "failed")) {
            item["changed_at"].as_u64().unwrap() as u32
        } else {
            t
        };
        item["key"] = m.key.as_str().into();
        if let Some((log, stamp)) = &m.log {
            item["log"] = log.as_str().into();
            item["log_stamp"] = stamp.as_deref().into();
        }
        item["start_ms"] = m.start_ms.into();
        if !m.waited_on.is_empty() {
            item["waited_on"] = json!(m.waited_on);
        }
        item["elapsed_s"] = end.saturating_sub(m.start).into();
        let (elapsed, waited) = m.durations(self.time_ms.max(u64::from(t) * 1000));
        if waited > 0 || !m.waited_on.is_empty() {
            item["wait_ms"] = waited.into();
        }
        item["elapsed_ms"] = elapsed.into();
        if !m.metrics.is_empty() {
            item["metrics"] = json!(m.metrics);
        }
        if let Some(result) = m.result {
            item["result"] = json!(result);
        }
    }

    fn note(&mut self, at: u32, id: u32, text: &str) {
        if self.recent.len() == RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back((at, id, text.into()));
    }

    pub fn observe(&mut self, run: &Run, id: u32, t: u32, event: &Record) {
        let a = &run.activities[&id];
        if let Record::Start { .. } = event {
            self.last_change_ms = self.time_ms;
            if let Some(parent) = a.parent.and_then(|p| self.timing.get_mut(&p)) {
                parent.leaf = false;
            }
            self.timing.insert(
                id,
                Timing {
                    start: t,
                    start_ms: self.time_ms,
                    leaf: true,
                    ..Timing::default()
                },
            );
        }
        let timing = self.timing.get_mut(&id).unwrap();
        timing.update_wait(a.state, self.time_ms);
        if let State::Waiting { on } = a.state
            && timing.waited_on.len() < 16
            && !timing.waited_on.contains(&on)
        {
            timing.waited_on.push(on);
        }
        let bytes = a
            .count
            .as_ref()
            .filter(|c| c.unit == "bytes" && c.done < c.total && a.state == State::Running)
            .map(|c| (c.done, c.total));
        if bytes != timing.bytes {
            let idle = t.saturating_sub(timing.last_byte);
            let advanced = a
                .count
                .as_ref()
                .zip(timing.bytes)
                .is_some_and(|(c, (n, total))| c.unit == "bytes" && total == c.total && c.done > n);
            if timing.bytes.is_some() && idle >= STALL {
                timing.longest = timing.longest.max(idle);
            }
            let recovered = advanced && idle >= STALL;
            timing.bytes = bytes;
            timing.last_byte = t;
            if timing.stalled && !recovered {
                self.revision += 1;
            }
            timing.stalled = false;
            if recovered {
                self.notice = Some((t, format!("{} resumed after {idle}s idle", path(run, id))));
                self.revision += 1;
                self.note(t, id, &format!("resumed after {idle}s idle"));
            }
        }
        match event {
            Record::Message { .. } => {
                if a.detail == "retrying" {
                    self.timing.get_mut(&id).unwrap().retries += 1;
                }
                self.note(t, id, &a.detail);
            }
            Record::Finish { .. } if a.state == State::Failed => {
                self.failure_ids.push_front(id);
                self.failure_ids.truncate(128);
                self.note(t, id, "failed");
            }
            Record::Blocked { .. } => self.note(t, id, "requires input"),
            Record::Resume { .. } => self.note(t, id, "resumed"),
            _ => {}
        }
    }

    pub fn tick(&mut self, t: u32) {
        let mut new = Vec::new();
        for (&id, timing) in &mut self.timing {
            if timing.bytes.is_some()
                && t.saturating_sub(timing.last_byte) >= STALL
                && !timing.stalled
            {
                timing.stalled = true;
                self.revision += 1;
                new.push(id);
            }
        }
        for id in new {
            self.note(t, id, "no bytes received");
        }
    }

    fn stalled(&self, t: u32) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.timing
            .iter()
            .filter(|(_, m)| m.stalled)
            .map(move |(&id, m)| (id, t.saturating_sub(m.last_byte)))
    }

    pub fn notice(&self, run: &Run, t: u32) -> Option<String> {
        if let Some((id, idle)) = self.stalled(t).max_by_key(|(_, s)| *s) {
            let n = waiting_count(run, id);
            let waiting = if n > 0 {
                format!(" · {n} waiting")
            } else {
                String::new()
            };
            return Some(format!(
                "{} · no bytes received for {idle}s{waiting}",
                path(run, id)
            ));
        }
        self.notice
            .as_ref()
            .filter(|(at, _)| t.saturating_sub(*at) < 5)
            .map(|(_, line)| line.clone())
    }

    pub fn report(&self, run: &Run, t: u32) -> Value {
        let mut slow = Vec::new();
        let mut retries = 0u64;
        let mut failed = 0;
        let mut longest = (0, 0);
        for (&id, m) in &self.timing {
            let a = &run.activities[&id];
            retries += u64::from(m.retries);
            if a.state == State::Failed {
                failed += 1;
            }
            let end = if matches!(a.state, State::Done | State::Failed) {
                a.changed_at
            } else {
                t
            };
            let elapsed = end.saturating_sub(m.start);
            if m.leaf && elapsed > 0 {
                let (total, waited) = m.durations(self.time_ms.max(u64::from(t) * 1000));
                let work = total.saturating_sub(waited) / 1000;
                if work > 0 {
                    slow.push((std::cmp::Reverse(work), id, elapsed, waited));
                }
            }
            let pause = if m.stalled {
                m.longest.max(t.saturating_sub(m.last_byte))
            } else {
                m.longest
            };
            if pause > longest.0 {
                longest = (pause, id);
            }
        }
        slow.sort_unstable();
        let slowest = slow
            .into_iter()
            .take(3)
            .map(|(std::cmp::Reverse(work), id, elapsed, waited)| {
                json!({"id":id,"path":path(run,id),"elapsed_s":elapsed,"work_s":work,"wait_ms":waited})
            })
            .collect::<Vec<_>>();
        let recent = self
            .recent
            .iter()
            .map(|(at, id, text)| json!({"at_s":at,"id":id,"path":path(run,*id),"message":text}))
            .collect::<Vec<_>>();
        let stalls = self
            .stalled(t)
            .take(32)
            .map(|(id, idle)| json!({"id":id,"idle_s":idle,"path":path(run,id),"waiting":waiting_count(run,id)}))
            .collect::<Vec<_>>();
        let pause = (longest.0 > 0)
            .then(|| json!({"id":longest.1,"path":path(run,longest.1),"idle_s":longest.0}));
        let recent_failures: Vec<_> = self
            .failure_ids
            .iter()
            .take(8)
            .map(|&id| {
                let a = &run.activities[&id];
                json!({"id":id, "at_s":a.changed_at, "path":path(run,id), "detail":a.detail})
            })
            .collect();
        json!({"failure_ids":self.failure_ids,"recent_failures":recent_failures,"stall_count":self.stalled(t).count(),"slowest":slowest,"failures":failed,"retries":retries,"stalls":stalls,"longest_pause":pause,"recent":recent})
    }

    pub fn summary(&self, run: &Run, t: u32) -> Option<String> {
        let data = self.report(run, t);
        let mut parts = vec![];
        if t >= 5 {
            for item in data["slowest"].as_array().unwrap() {
                let mut line = format!("{} {}s", item["path"].as_str()?, item["work_s"]);
                if let Some(wait) = item["wait_ms"].as_u64().filter(|ms| *ms >= 1000) {
                    line.push_str(&format!(" (+{}s waiting)", wait / 1000));
                }
                parts.push(line);
            }
        }
        if let Some(name) = data["longest_pause"]["path"].as_str() {
            parts.push(format!("{name} idle {}s", data["longest_pause"]["idle_s"]));
        }
        for key in ["retries", "failures"] {
            if data[key] != 0 {
                parts.push(format!("{key} {}", data[key]));
            }
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

#[cfg(test)]
mod tests {
    use crate::execution::protocol::Session;

    #[test]
    fn capacity_wait_does_not_count_as_work() {
        let mut s = Session::new("remote".into());
        s.feed(
            0,
            br#"{"event":"start","id":"a","label":"unit"}
{"event":"message","id":"a","message":"queued","metrics":{"capacity_wait":1}}
"#,
            |_| {},
        );
        assert_eq!(s.snapshot(12)["activities"][0]["wait_ms"], 12000);
        s.feed(
            60,
            br#"{"event":"message","id":"a","message":"running","metrics":{"capacity_wait":0}}
"#,
            |_| {},
        );
        assert_eq!(s.snapshot(61)["activities"][0]["wait_ms"], 60000);
        assert_eq!(
            s.history.summary(&s.run, 61).as_deref(),
            Some("unit 1s (+60s waiting)")
        );
    }

    #[test]
    fn waiting_for_a_long_step_is_not_slow_work() {
        let mut s = Session::new("lint".into());
        s.feed(
            0,
            br#"{"event":"start","id":"a","label":"compile"}
{"event":"start","id":"b","label":"verify"}
{"event":"waiting","id":"b","on":"a"}
"#,
            |_| {},
        );
        assert_eq!(
            s.history.summary(&s.run, 13).as_deref(),
            Some("compile 13s")
        );
        s.feed(
            13,
            br#"{"event":"resume","id":"b"}
"#,
            |_| {},
        );
        assert_eq!(
            s.history.summary(&s.run, 15).as_deref(),
            Some("compile 15s · verify 2s (+13s waiting)")
        );
    }

    #[test]
    fn same_second_failures_keep_finish_order_across_both_limits() {
        let mut s = Session::new("fleet".into());
        for i in 0..130 {
            let start = serde_json::json!({"event":"start","id":format!("a{i}"),"label":format!("step{i}")});
            s.feed(0, format!("{start}\n").as_bytes(), |_| {});
        }
        for i in (0..130).step_by(2).chain((1..130).step_by(2)) {
            let finish =
                serde_json::json!({"event":"finish","id":format!("a{i}"),"outcome":"failure"});
            s.feed(1, format!("{finish}\n").as_bytes(), |_| {});
        }
        let report = s.history.report(&s.run, 1);
        assert_eq!(report["failures"], 130);
        assert_eq!(report["recent_failures"][0]["path"], "step129");
        assert_eq!(report["recent_failures"][7]["path"], "step115");
        assert_eq!(report["failure_ids"].as_array().unwrap().len(), 128);
        assert_eq!(report["failure_ids"][127], 6);
    }

    #[test]
    fn silence_is_not_a_stall_until_a_transfer_stops_advancing() {
        let mut s = Session::new("fleet".into());
        s.feed(
            0,
            br#"{"event":"start","id":"host","label":"Mac"}
{"event":"start","id":"pkg","label":"llvm","parent":"host","total":5,"unit":"bytes"}
{"event":"start","id":"install","label":"install"}
{"event":"waiting","id":"install","on":"pkg"}
{"event":"start","id":"tests","label":"test"}
{"event":"waiting","id":"tests","on":"install"}
"#,
            |_| {},
        );
        s.feed(
            13,
            br#"{"event":"progress","id":"pkg","done":0,"total":5}
{"event":"message","id":"pkg","message":"retrying"}
"#,
            |_| {},
        );
        s.history.tick(14);
        assert!(s.history.notice(&s.run, 14).is_none());
        s.history.tick(15);
        assert!(s.history.notice(&s.run, 15).unwrap().contains("2 waiting"));
        s.feed(
            40,
            br#"{"event":"progress","id":"pkg","done":5,"total":5}
{"event":"finish","id":"pkg","outcome":"success"}
"#,
            |_| {},
        );
        assert!(
            s.history
                .notice(&s.run, 40)
                .unwrap()
                .contains("resumed after 40s")
        );
        s.history.tick(60);
        let report = s.history.report(&s.run, 60);
        assert_eq!(report["longest_pause"]["idle_s"], 40);
        assert_eq!(s.run.activities[&3].count.as_ref().unwrap().done, 5);
        assert_eq!(report["retries"], 1);
        assert_eq!(report["stalls"], serde_json::json!([]));
    }
}
