//! Explain where a run's wall time went. Nesting alone does not establish causality.
//!
//! Everything here takes `clx.run.v1` snapshots, so a host can explain the run it
//! is displaying, without a recording. Pass [`finish`](super::snapshot::finish) the
//! last [`Session::snapshot`](super::protocol::Session::snapshot) and the exit code,
//! then explain it. Pass an earlier run to also report what changed.
use super::snapshot::{
    action, capacity_wait, elapsed_ms, entries, path_components, paths, text as plain,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn roots(d: &Value) -> Vec<String> {
    let mut names = entries(d)
        .filter(|a| a["parent"] == 1 || a["parent"].is_null())
        .map(|a| plain(&a["label"]))
        .collect::<Vec<_>>();
    names.sort();
    names
}

/// Whether `previous` succeeded and ran the same top-level work under the same
/// label, which makes it a fair baseline for `run`.
pub fn comparable_runs(run: &Value, previous: &Value) -> bool {
    previous["exit_code"] == 0
        && previous["run"]["label"] == run["run"]["label"]
        && roots(previous) == roots(run)
}

/// Current waits, and the work that waited on something that failed.
pub fn diagnosis(d: &Value) -> Value {
    let names = paths(d);
    let mut affected: BTreeSet<_> = entries(d)
        .filter(|a| a["state"] == "failed" && a["result"] != "cancelled")
        .filter_map(|a| a["id"].as_u64())
        .collect();
    let mut children = BTreeMap::<u64, Vec<u64>>::new();
    let mut waits = vec![];
    for a in entries(d) {
        let Some(id) = a["id"].as_u64() else { continue };
        if capacity_wait(a) && waits.len() < 16 {
            waits.push(json!({"activity":names.get(&id),"waiting_for":"capacity","detail":a["detail"],"metrics":a["metrics"]}));
        }
        if let Some(on) = a["on"].as_u64()
            && waits.len() < 16
        {
            waits.push(json!({"activity":names.get(&id),"waiting_for":names.get(&on)}));
        }
        for target in a["waited_on"]
            .as_array()
            .into_iter()
            .flatten()
            .take(16)
            .chain([&a["on"]])
            .filter_map(Value::as_u64)
        {
            children.entry(target).or_default().push(id);
        }
    }
    let mut queue = affected.iter().copied().collect::<Vec<_>>();
    let mut downstream = vec![];
    let mut listed = BTreeSet::new();
    while let Some(source) = queue.pop() {
        for &id in children.get(&source).into_iter().flatten() {
            if affected.insert(id) {
                queue.push(id);
            }
            if downstream.len() < 32 && listed.insert(id) {
                downstream.push(names.get(&id));
            }
        }
    }
    json!({"waits":waits,"downstream_of_failure":downstream,"quiet_ms":d["report"]["quiet_ms"]})
}

// Longest path in the declared wait graph. Do not charge waiting time
// to both the waiter and its prerequisite. Ignore cycles and missing nodes.
fn critical_path(d: &Value, names: &BTreeMap<u64, Vec<String>>) -> Value {
    let mut pending = BTreeMap::new();
    let mut next = BTreeMap::<u64, Vec<u64>>::new();
    let mut work = BTreeMap::new();
    for a in entries(d) {
        let Some(id) = a["id"].as_u64() else { continue };
        if pending.contains_key(&id) {
            return Value::Null; // Ambiguous edges in a malformed recording.
        }
        let waits = a["waited_on"]
            .as_array()
            .into_iter()
            .flatten()
            .take(16)
            .filter_map(Value::as_u64)
            .filter(|dep| names.contains_key(dep))
            .collect::<BTreeSet<_>>();
        pending.insert(id, waits.len());
        for dep in waits {
            next.entry(dep).or_default().push(id);
        }
        work.insert(
            id,
            elapsed_ms(a)
                .unwrap_or(0)
                .saturating_sub(a["wait_ms"].as_u64().unwrap_or(0)),
        );
    }
    let mut ready = pending
        .iter()
        .filter_map(|(&id, &n)| (n == 0).then_some(id))
        .collect::<Vec<_>>();
    let mut best = BTreeMap::<u64, (u64, Option<u64>)>::new();
    let mut longest = None;
    while let Some(id) = ready.pop() {
        let (before, via) = best.get(&id).copied().unwrap_or_default();
        let cost = before.saturating_add(work[&id]);
        if via.is_some() {
            longest = longest.max(Some((cost, id)));
        }
        for &child in next.get(&id).into_iter().flatten() {
            let n = pending.get_mut(&child).unwrap();
            best.entry(child)
                .and_modify(|entry| *entry = (*entry).max((cost, Some(id))))
                .or_insert((cost, Some(id)));
            *n -= 1;
            if *n == 0 {
                ready.push(child);
            }
        }
    }
    let Some((cost, last)) = longest else {
        return Value::Null;
    };
    let mut ids = vec![last];
    while let Some((_, Some(dep))) = best.get(ids.last().unwrap()) {
        ids.push(*dep);
    }
    ids.reverse();
    json!({"work_ms":cost,"activities":ids.iter().map(|id|json!({"id":id,"path":names[id].join(" → "),"work_ms":work[id]})).collect::<Vec<_>>()})
}

// Skip a path if either run includes a wait. Inclusive durations are
// available through compare, but they overstate changes in the work itself.
fn comparable(d: &Value) -> BTreeMap<Vec<String>, u64> {
    let paths = path_components(d);
    let mut totals = BTreeMap::<Vec<String>, u64>::new();
    let mut omit = BTreeSet::new();
    for a in entries(d) {
        let Some(path) = a["id"].as_u64().and_then(|id| paths.get(&id)) else {
            continue;
        };
        if let Some(ms) = elapsed_ms(a)
            && a["wait_ms"].as_u64().unwrap_or(0) == 0
        {
            let total = totals.entry(path.clone()).or_default();
            *total = total.saturating_add(ms);
        } else {
            omit.insert(path);
        }
    }
    totals.retain(|path, _| !omit.contains(path));
    totals
}

/// Explain the finished run `d`, as the JSON that `clx explain --json` prints.
pub fn explain(d: &Value, prev: Option<&Value>) -> Value {
    let paths = path_components(d);
    let parents = entries(d)
        .filter_map(|a| a["parent"].as_u64())
        .collect::<BTreeSet<_>>();
    let old = prev.map(comparable).unwrap_or_default();
    let mut spans = vec![];
    let mut changes = vec![];
    if !old.is_empty() {
        for (path, after) in comparable(d) {
            if let Some(&before) = old.get(&path)
                && after != before
            {
                changes.push((
                    after.abs_diff(before),
                    json!({"path":path.join(" → "),"previous_ms":before,"elapsed_ms":after}),
                ));
            }
        }
    }
    let mut untimed = false;
    for a in entries(d) {
        let Some(id) = a["id"].as_u64() else { continue };
        let Some(ms) = elapsed_ms(a) else {
            untimed = true;
            continue;
        };
        // An activity with waits has a discontinuous work interval.
        // Its dependencies are represented in the explicit graph instead.
        if parents.contains(&id) || a["wait_ms"].as_u64().unwrap_or(0) > 0 {
            continue;
        }
        if let Some(start) = a["start_ms"].as_u64() {
            if ms > 0 {
                spans.push((start.saturating_add(ms), std::cmp::Reverse(start), id));
            }
        } else {
            untimed = true
        }
    }
    // Walk backwards from the last finishing leaf. Retain non-overlapping
    // predecessors and show competing work separately in the comparison.
    spans.sort_unstable();
    let mut end = u64::MAX;
    let mut chain = vec![];
    for (finish, std::cmp::Reverse(start), id) in spans.into_iter().rev() {
        if finish <= end {
            chain.push(json!({"id":id,"path":paths[&id].join(" → "),"start_ms":start,"elapsed_ms":finish-start}));
            end = start;
        }
    }
    chain.reverse();
    changes.sort_by_key(|c| std::cmp::Reverse(c.0));
    let mut result = diagnosis(d);
    result["run_id"] = d["run_id"].clone();
    result["exit_code"] = d["exit_code"].clone();
    result["elapsed_ms"] = json!(elapsed_ms(d));
    result["previous_ms"] = json!(prev.and_then(elapsed_ms));
    result["baseline_id"] = json!(prev.map(|p| &p["run_id"]));
    result["changes"] = json!(
        changes
            .into_iter()
            .take(5)
            .map(|(_, c)| c)
            .collect::<Vec<_>>()
    );
    result["timing_incomplete"] = json!(untimed || d["truncated"] == true);
    result["critical_path"] = critical_path(d, &paths);
    result["observed_path"] = json!(chain);
    let slowest = entries(d)
        .filter(|a| a["id"].as_u64().is_some_and(|id| !parents.contains(&id)))
        .filter(|a| a["wait_ms"].as_u64().unwrap_or(0) == 0)
        .filter(|a| elapsed_ms(a).is_some())
        .max_by_key(|a| elapsed_ms(a));
    if let Some(item) = slowest
        && let Some(id) = item["id"].as_u64()
    {
        result["slowest_leaf"] =
            json!({"path":paths[&id].join(" → "),"elapsed_ms":elapsed_ms(item)});
    } else if untimed
        && let Some(row) = d["report"]["slowest"].as_array().and_then(|rows| {
            rows.iter()
                .filter(|row| elapsed_ms(row).is_some())
                .max_by_key(|row| elapsed_ms(row))
        })
    {
        result["slowest_leaf"] = json!({"path":plain(&row["path"]),"elapsed_ms":elapsed_ms(row)});
    }
    result["action"] = json!(action(d));
    result
}

fn millis(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.2}s", ms as f64 / 1000.0)
    }
}

fn duration(row: &Value) -> String {
    millis(row["elapsed_ms"].as_u64().unwrap_or_default())
}

/// Format what [`explain`] returned for a person, one line per entry.
pub fn lines(result: &Value) -> Vec<String> {
    let mut out = vec![];
    let mut line = |s: String| out.push(s);
    let wall = duration(result);
    if let Some(previous) = result["previous_ms"].as_u64() {
        line(format!("Wall time  {} → {wall}", millis(previous)));
    } else {
        line(format!("Wall time  {wall}"));
    }
    if let Some(rows) = result["critical_path"]["activities"].as_array() {
        line(format!(
            "Critical path through reported waits ({}ms excluding waits)",
            result["critical_path"]["work_ms"]
        ));
        for step in rows.iter().rev().take(8).rev() {
            line(format!("  {}  {}ms", plain(&step["path"]), step["work_ms"]));
        }
    }
    let chain = result["observed_path"].as_array().unwrap();
    if !chain.is_empty() {
        line("Observed finish path (timing estimate)".into());
        for item in chain.iter().rev().take(8).rev() {
            line(format!("  {}  {}", plain(&item["path"]), duration(item)));
        }
    } else if let Some(name) = result["slowest_leaf"]["path"].as_str() {
        line(format!(
            "Longest leaf  {name}  {}",
            duration(&result["slowest_leaf"])
        ));
    }
    if result["timing_incomplete"] == true {
        line("Incomplete timeline".into());
    }
    for row in result["changes"].as_array().unwrap() {
        let delta = i128::from(row["elapsed_ms"].as_u64().unwrap())
            - i128::from(row["previous_ms"].as_u64().unwrap());
        line(format!("{delta:+}ms  {}", plain(&row["path"])));
    }
    if let Some(row) = result["changes"].get(0)
        && let (Some(old), Some(new)) = (
            result["previous_ms"].as_u64(),
            result["elapsed_ms"].as_u64(),
        )
        && let Some(last) = chain.last()
        && row["path"] != last["path"]
        && old >= new
        && row["previous_ms"]
            .as_u64()
            .unwrap()
            .saturating_sub(row["elapsed_ms"].as_u64().unwrap())
            > old - new
    {
        line(format!(
            "Wall time fell by {}ms. {} still finished last.",
            old - new,
            plain(&last["path"])
        ));
    }
    for row in result["waits"].as_array().unwrap() {
        line(format!(
            "{} waits for {}",
            plain(&row["activity"]),
            plain(&row["waiting_for"])
        ));
    }
    for row in result["downstream_of_failure"].as_array().unwrap() {
        line(format!("Waited on failed work  {}", plain(row)));
    }
    if let Some(action) = result["action"].as_str() {
        line(action.into());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capacity_is_a_wait_without_a_human_prompt() {
        let mut d = json!({"activities":[{"id":2,"label":"build","state":"running","metrics":{"capacity_wait":1,"ahead":3}}]});
        assert_eq!(diagnosis(&d)["waits"][0]["metrics"]["ahead"], 3);
        d["activities"][0]["state"] = json!("failed");
        assert_eq!(diagnosis(&d)["waits"], json!([]));
    }
    #[test]
    fn charges_dependency_time_once() {
        let d = json!({"activities":[{"id":2,"label":"a","elapsed_ms":200},{"id":3,"label":"b","elapsed_ms":400},{"id":4,"label":"c","elapsed_ms":500,"wait_ms":400,"waited_on":[2,3]}]});
        let r = explain(&d, None);
        assert_eq!(r["slowest_leaf"]["path"], "b");
        assert_eq!(r["critical_path"]["work_ms"], 500);
        assert_eq!(r["critical_path"]["activities"][0]["path"], "b");
    }
    #[test]
    fn overlapping_work_does_not_add_to_elapsed() {
        let d = json!({"activities":[{"id":2,"label":"a","start_ms":0,"elapsed_ms":2},{"id":3,"label":"b","start_ms":2,"elapsed_ms":9},{"id":4,"label":"c","start_ms":2,"elapsed_ms":4}]});
        let r = explain(&d, None);
        assert_eq!(r["observed_path"].as_array().unwrap().len(), 2);
        assert_eq!(r["observed_path"][1]["path"], "b");
    }
    #[test]
    fn downstream_failures_also_appear_as_dependents() {
        let d = json!({"activities":[{"id":2,"label":"a","state":"failed"},{"id":3,"label":"b","state":"failed","waited_on":[2]}]});
        assert_eq!(diagnosis(&d)["downstream_of_failure"], json!(["b"]));
    }
    #[test]
    fn follows_waits_even_after_resume_and_handles_cycles() {
        let d = json!({"activities":[{"id":2,"label":"a","state":"failed"},{"id":3,"label":"b","waited_on":[2,4]},{"id":4,"label":"c","on":3}]});
        assert_eq!(diagnosis(&d)["downstream_of_failure"], json!(["b", "c"]));
    }
    #[test]
    fn baselines_need_the_same_work_and_a_success() {
        let run = json!({"run":{"label":"mise"},"activities":[{"id":2,"parent":1,"label":"lint"}]});
        let mut old = run.clone();
        assert!(!comparable_runs(&run, &old), "unfinished");
        old["exit_code"] = json!(0);
        assert!(comparable_runs(&run, &old));
        old["activities"][0]["label"] = json!("test");
        assert!(!comparable_runs(&run, &old));
    }
    #[test]
    fn a_finished_live_snapshot_says_how_the_run_ended() {
        use super::super::{protocol::Session, snapshot::finish};
        let mut session = Session::new("run".into());
        session.feed(
            0,
            b"{\"event\":\"start\",\"id\":\"a\",\"label\":\"Optional\"}\n\
              {\"event\":\"finish\",\"id\":\"a\",\"outcome\":\"failure\"}\n",
            |_| {},
        );
        let mut ok = session.snapshot(1);
        assert_eq!(ok["activities"][0]["state"], "failed");
        assert!(!comparable_runs(&ok, &ok), "still live");
        finish(&mut ok, 0);
        assert!(comparable_runs(&ok, &ok));
        assert_eq!(explain(&ok, None)["action"], Value::Null);

        let mut failed = Session::new("run".into()).snapshot(1);
        finish(&mut failed, 2);
        assert!(!comparable_runs(&ok, &failed));
        assert!(explain(&failed, None)["action"].is_string());
    }
    #[test]
    fn lines_show_the_change_from_the_baseline() {
        let old = json!({"exit_code":0,"elapsed_ms":900,"activities":[{"id":2,"label":"lint","start_ms":0,"elapsed_ms":900}]});
        let new = json!({"exit_code":1,"elapsed_ms":2500,"activities":[{"id":2,"label":"lint","state":"failed","start_ms":0,"elapsed_ms":2500}]});
        let lines = lines(&explain(&new, Some(&old)));
        assert_eq!(lines[0], "Wall time  900ms → 2.50s");
        assert!(lines.contains(&"+1600ms  lint".to_owned()), "{lines:?}");
        assert!(lines.last().unwrap().starts_with("Check the failed step"));
    }
}
