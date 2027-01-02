//! Explain recorded wall time. Nesting alone does not establish causality.
use super::*;
use std::collections::BTreeSet;

fn roots(d: &Value) -> Vec<String> {
    let mut names = entries(d)
        .filter(|a| a["parent"] == 1 || a["parent"].is_null())
        .map(|a| text(&a["label"]))
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn baseline(path: &Path, data: &Value) -> Option<Value> {
    let files = recording::list().ok()?;
    let target = path.canonicalize().ok()?;
    let index = files
        .iter()
        .position(|p| p == path || p.canonicalize().ok().as_ref() == Some(&target))?;
    let signature = roots(data);
    files
        .iter()
        .skip(index + 1)
        .filter_map(|p| latest(p).ok())
        .find(|d| {
            d["exit_code"] == 0
                && d["run"]["label"] == data["run"]["label"]
                && roots(d) == signature
        })
}

pub(crate) fn diagnosis(d: &Value) -> Value {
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

fn explain(d: &Value, prev: Option<&Value>) -> Value {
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
        result["slowest_leaf"] = json!({"path":text(&row["path"]),"elapsed_ms":elapsed_ms(row)});
    }

    result
}

pub(super) fn run(path: &Path, previous: Option<&Path>, json: bool) -> io::Result<()> {
    let d = latest(path)?;
    let prev = match previous {
        Some(p) => Some(latest(p)?),
        None => baseline(path, &d),
    };
    let result = explain(&d, prev.as_ref());
    if json {
        println!("{result}");
        return Ok(());
    }
    if let Some(p) = prev {
        println!("Wall time  {} → {}", duration(&p), duration(&d));
    } else {
        println!("Wall time  {}", duration(&d));
    }
    if let Some(rows) = result["critical_path"]["activities"].as_array() {
        println!(
            "Critical path through reported waits ({}ms excluding waits)",
            result["critical_path"]["work_ms"]
        );
        for step in rows.iter().rev().take(8).rev() {
            println!("  {}  {}ms", text(&step["path"]), step["work_ms"]);
        }
    }
    let chain = result["observed_path"].as_array().unwrap();
    if !chain.is_empty() {
        println!("Observed finish path (timing estimate)");
        for item in chain.iter().rev().take(8).rev() {
            println!("  {}  {}", text(&item["path"]), duration(item));
        }
    } else if let Some(name) = result["slowest_leaf"]["path"].as_str() {
        println!(
            "Longest leaf  {name}  {}",
            duration(&result["slowest_leaf"])
        );
    }
    if result["timing_incomplete"] == true {
        println!("Incomplete timeline");
    }
    for row in result["changes"].as_array().unwrap() {
        let delta = i128::from(row["elapsed_ms"].as_u64().unwrap())
            - i128::from(row["previous_ms"].as_u64().unwrap());
        println!("{delta:+}ms  {}", text(&row["path"]));
    }
    if let Some(row) = result["changes"].get(0)
        && let (Some(old), Some(new)) = (result["previous_ms"].as_u64(), elapsed_ms(&d))
        && let Some(last) = chain.last()
        && row["path"] != last["path"]
        && old >= new
        && row["previous_ms"]
            .as_u64()
            .unwrap()
            .saturating_sub(row["elapsed_ms"].as_u64().unwrap())
            > old - new
    {
        println!(
            "Wall time fell by {}ms. {} still finished last.",
            old - new,
            text(&last["path"])
        );
    }
    for row in result["waits"].as_array().unwrap() {
        println!(
            "{} waits for {}",
            text(&row["activity"]),
            text(&row["waiting_for"])
        );
    }
    for row in result["downstream_of_failure"].as_array().unwrap() {
        println!("Waited on failed work  {}", text(row));
    }
    if let Some(action) = action(&d) {
        println!("{action}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capacity_is_a_wait_without_a_human_prompt() {
        let mut d = json!({"activities":[{"id":2,"label":"build","state":"running","metrics":{"capacity_wait":1,"ahead":3}}]});
        assert_eq!(summary(&d)["reason"], "capacity");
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
}
