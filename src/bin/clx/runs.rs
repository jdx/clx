//! Read-only commands. Captured labels and details are data, not terminal markup.
use super::invalid;
#[cfg(unix)]
pub(super) use clx::execution::recording;
#[cfg(windows)]
pub(super) mod recording {
    use super::*;
    pub fn list() -> io::Result<Vec<PathBuf>> {
        Err(invalid("provide an explicit snapshot file on Windows"))
    }
    pub fn list_all() -> io::Result<Vec<PathBuf>> {
        Err(invalid("recordings are kept on Unix only"))
    }
    pub fn is_managed(_: &Path) -> bool {
        false
    }
    pub fn resolve(p: &Path) -> io::Result<PathBuf> {
        if matches!(p.to_str(), Some("--last" | "--previous")) {
            return Err(invalid("provide an explicit snapshot file on Windows"));
        }
        Ok(p.to_owned())
    }
    pub fn baseline(_: &Path, _: &Value) -> Option<Value> {
        None
    }
}
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::File,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    time::Duration,
};

use clx::execution::explain;
use clx::execution::snapshot::{
    MAX, capacity_wait, elapsed_ms, entries, last_complete, parse, path_components, paths,
    read_latest, text,
};
pub(super) use clx::execution::snapshot::{action, latest, slowest};

fn list(all: bool, json: bool) -> io::Result<()> {
    let mut rows = vec![];
    let files = if all {
        recording::list_all()?
    } else {
        recording::list()?
    };
    for path in files {
        let Ok(file) = File::open(&path) else {
            continue;
        };
        // An unlocked recording must be read after acquiring the lock.
        let finished = file.try_lock_shared().is_ok();
        let Ok(data) = read_latest(&file) else {
            continue;
        };
        let id = path.file_stem().unwrap().to_string_lossy();
        let state = if data["exit_code"].is_null() && finished {
            "interrupted".into()
        } else {
            text(&data["run"]["state"])
        };
        let label = text(&data["run"]["label"]);
        if json {
            rows.push(json!({"id":id,"state":state,"label":label,"elapsed_s":data["elapsed_s"],"exit_code":data["exit_code"],"cwd":data["cwd"]}))
        } else {
            let cwd = if all {
                text(&data["cwd"])
            } else {
                String::new()
            };
            let line = format!("{id}  {state:<12}  {}s  {label}  {cwd}", data["elapsed_s"]);
            println!("{}", line.trim_end())
        }
    }
    if json {
        println!("{}", Value::Array(rows))
    }
    Ok(())
}

pub(super) fn failed(a: &Value) -> bool {
    a["state"] == "failed" && a["result"] != "cancelled"
}

pub(super) fn summary(data: &Value) -> Value {
    let focus = entries(data)
        .find(|a| a["state"] == "blocked")
        .or_else(|| entries(data).find(|a| failed(a)))
        .or_else(|| entries(data).find(|a| capacity_wait(a) || a["state"] == "waiting"))
        .or_else(|| entries(data).find(|a| a["id"] == data["focus_id"]))
        .unwrap_or(&data["run"]);
    let state = if !data["exit_code"].is_null() {
        "finished"
    } else if data["requires_human"] == true {
        "blocked"
    } else if failed(focus) {
        "failed"
    } else if data["report"]["stall_count"].as_u64().unwrap_or(0) > 0 {
        "stalled"
    } else {
        "running"
    };
    let names = paths(data);
    let path = names
        .get(&focus["id"].as_u64().unwrap_or_default())
        .cloned()
        .unwrap_or_else(|| text(&focus["label"]));
    json!({
        "run_id": data["run_id"], "seq": data["seq"], "elapsed_s": data["elapsed_s"],
        "state": state, "activity": path, "reason": if capacity_wait(focus) {json!("capacity")} else {focus["kind"].clone()},
        "on": focus["on"], "waiting_for": focus["on"].as_u64().and_then(|id| names.get(&id)),
        "detail": focus["detail"], "count": focus["count"], "metrics": focus["metrics"],
        "requires_human": data["requires_human"], "exit_code": data["exit_code"],
        "failures": data["report"]["failures"], "stalls": data["report"]["stall_count"],
        "dependencies": explain::diagnosis(data),
        "action": action(data),
    })
}

pub(super) fn show(row: &Value, json: bool) {
    if json {
        println!("{row}");
        return;
    }
    let mut detail = text(&row["detail"]);
    if let Some(id) = row["on"].as_u64() {
        detail = format!("waiting for #{} {}", id, text(&row["waiting_for"]));
    }
    if let Some(reason) = row["reason"].as_str() {
        detail = if reason == "capacity" {
            format!("waiting for capacity · {detail}")
        } else {
            format!("needs {}", text(&Value::from(reason)))
        }
    }
    if let Some(code) = row["exit_code"].as_i64() {
        detail = format!("exit {code}")
    }
    if let Some(n) = row["count"]["done"].as_u64() {
        detail.push_str(&format!(
            " {n}/{} {}",
            row["count"]["total"],
            text(&row["count"]["unit"])
        ))
    }
    println!(
        "{}s  {:<9} {}  {detail}",
        row["elapsed_s"],
        text(&row["state"]),
        text(&row["activity"])
    );
}

fn replay(path: &Path, json: bool) -> io::Result<()> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut line = vec![];
    let mut previous = BTreeMap::new();
    let mut seen = false;
    loop {
        line.clear();
        if reader.by_ref().take(MAX + 1).read_until(b'\n', &mut line)? > MAX as usize {
            return Err(invalid("snapshot too large"));
        }
        if !line.ends_with(b"\n") {
            break;
        }
        let data = parse(&line)?;
        seen = true;
        if json {
            println!("{data}");
            continue;
        }
        let names = paths(&data);
        for a in entries(&data) {
            let Some(id) = a["id"].as_u64() else { continue };
            let key = json!([
                a["state"],
                a["detail"],
                a["count"],
                a["metrics"],
                a["result"],
                a["kind"],
                a["on"]
            ]);
            if previous.get(&id) == Some(&key) {
                continue;
            }
            previous.insert(id, key);
            let mut row = a.clone();
            row["elapsed_s"] = data["elapsed_s"].clone();
            row["activity"] = json!(names.get(&id));
            row["reason"] = a["kind"].clone();
            row["waiting_for"] = json!(a["on"].as_u64().and_then(|id| names.get(&id)));
            if a["result"].is_string() {
                row["state"] = a["result"].clone()
            }
            show(&row, false);
        }
        if !data["exit_code"].is_null() {
            show(
                &json!({"state":"finished","activity":data["run"]["label"],"elapsed_s":data["elapsed_s"],"exit_code":data["exit_code"]}),
                false,
            );
        }
    }
    if !seen {
        return Err(invalid("no complete snapshot yet"));
    }
    Ok(())
}

fn watch(path: &Path, until: &[String], json: bool) -> io::Result<()> {
    let mut previous = None;
    let mut last = None;
    let mut stamp = None;
    let mut managed = false;
    loop {
        let file = File::open(path)?;
        let meta = file.metadata()?;
        let current = (meta.len(), meta.modified()?);
        // Recheck once the writer exits, even if it did not write a final record.
        let writer_finished = managed && file.try_lock_shared().is_ok();
        if stamp == Some(current) && !writer_finished {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        let data = match read_latest(&file) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                match file.try_lock_shared() {
                    Err(std::fs::TryLockError::WouldBlock) => {
                        std::thread::sleep(Duration::from_millis(200));
                        continue;
                    }
                    Err(error) => return Err(error.into()),
                    // The final write may have landed between the read and the lock.
                    Ok(()) => last_complete(&file)?.ok_or(e)?,
                }
            }
            other => other?,
        };
        stamp = Some(current);
        managed = data["run_id"].is_string();
        if last.as_ref() != Some(&data["seq"]) || last == Some(Value::Null) {
            last = Some(data["seq"].clone());
            let mut row = summary(&data);
            let finish = row["state"] == "finished";
            let matched = until.iter().find(|trigger| match trigger.as_str() {
                "waiting" => entries(&data).any(|a| a["state"] == "waiting" || capacity_wait(a)),
                "quiet" => data["report"]["quiet_ms"].as_u64().unwrap_or(0) >= 30000,
                "stalled" => row["stalls"].as_u64().unwrap_or(0) > 0,
                "failed" => {
                    row["failures"].as_u64().unwrap_or(0) > 0
                        || row["exit_code"].as_i64().is_some_and(|code| code != 0)
                }
                _ => row["state"] == trigger.as_str(),
            });
            let hit = matched.is_some();
            if let Some(trigger) = matched {
                row["matched"] = json!(trigger);
                if !finish
                    && matches!(trigger.as_str(), "quiet" | "waiting")
                    && row["state"] == "running"
                {
                    row["state"] = json!(trigger);
                }
            }
            let mut key = row.clone();
            key["dependencies"]["quiet_ms"] = Value::Null;
            key["seq"] = Value::Null;
            key["elapsed_s"] = Value::Null;
            if hit || finish || (until.is_empty() && previous.as_ref() != Some(&key)) {
                show(&row, json)
            }
            if finish || hit {
                return Ok(());
            }
            previous = Some(key);
        }
        if writer_finished {
            return Err(io::Error::other("recording interrupted before exit"));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn aggregates(data: &Value) -> BTreeMap<Vec<String>, BTreeMap<String, u64>> {
    let mut result = BTreeMap::<Vec<String>, BTreeMap<String, u64>>::new();
    let names = path_components(data);
    for a in entries(data) {
        let Some(name) = a["id"].as_u64().and_then(|id| names.get(&id)) else {
            continue;
        };
        let row = result.entry(name.clone()).or_default();
        for (key, n) in a["metrics"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.clone(), v.as_u64()?)))
            .chain(elapsed_ms(a).map(|ms| ("elapsed_ms".to_owned(), ms)))
        {
            let value = row.entry(key).or_default();
            *value = value.saturating_add(n);
        }
    }
    result
}

pub fn duration(data: &Value) -> String {
    match data["elapsed_ms"].as_u64() {
        Some(ms) if ms < 1000 => format!("{ms}ms"),
        Some(ms) => format!("{:.2}s", ms as f64 / 1000.0),
        None => format!("{}s", data["elapsed_s"].as_u64().unwrap_or_default()),
    }
}

// Serialize directly to the JSON stream. A negative counter delta can
// exceed i64, which cannot be represented by a serde_json::Value.
#[derive(serde::Serialize)]
struct Change<'a> {
    path: String,
    components: &'a [String],
    metric: &'a str,
    previous: Option<u64>,
    current: Option<u64>,
    delta: Option<i128>,
}

#[derive(serde::Serialize)]
struct Comparison<'a> {
    previous_s: &'a Value,
    current_s: &'a Value,
    previous_ms: &'a Value,
    current_ms: &'a Value,
    changes: Vec<Change<'a>>,
}

fn compare(current: &Path, previous: &Path, json: bool) -> io::Result<()> {
    let (cur, prev) = (latest(current)?, latest(previous)?);
    let (a, b) = (aggregates(&cur), aggregates(&prev));
    let mut rows = vec![];
    let empty = BTreeMap::new();
    for name in a
        .keys()
        .chain(b.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let (new, old) = (a.get(name).unwrap_or(&empty), b.get(name).unwrap_or(&empty));
        for key in new
            .keys()
            .chain(old.keys())
            .collect::<std::collections::BTreeSet<_>>()
        {
            let (from, to) = (old.get(key), new.get(key));
            if from == to && key != "elapsed_ms" {
                continue;
            }
            let delta = from.zip(to).map(|(x, y)| i128::from(*y) - i128::from(*x));
            if json {
                rows.push(Change {
                    path: name.join(" → "),
                    components: name,
                    metric: key,
                    previous: from.copied(),
                    current: to.copied(),
                    delta,
                });
            } else {
                let number = |n: Option<&u64>| n.map_or_else(|| "—".into(), u64::to_string);
                let display = name
                    .iter()
                    .map(|label| {
                        if label.contains('→') || label.contains('"') {
                            format!("{label:?}")
                        } else {
                            label.clone()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" → ");
                println!(
                    "{display}  {}  {} → {}  {}",
                    text(&json!(key)),
                    number(from),
                    number(to),
                    delta.map(|d| format!("{d:+}")).unwrap_or_default()
                );
            }
        }
    }
    if json {
        println!(
            "{}",
            serde_json::to_string(&Comparison {
                previous_s: &prev["elapsed_s"],
                current_s: &cur["elapsed_s"],
                previous_ms: &prev["elapsed_ms"],
                current_ms: &cur["elapsed_ms"],
                changes: rows,
            })?
        )
    } else {
        println!("Total  {} → {}", duration(&prev), duration(&cur))
    }
    Ok(())
}

pub fn run(command: &str, mut args: impl Iterator<Item = OsString>) -> io::Result<u8> {
    let mut json = false;
    let mut all = false;
    let mut lines = 40;
    let mut targets = vec![];
    let mut until = vec![];
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--json") => json = true,
            Some("--all") if command == "ls" => all = true,
            Some("--lines") if command == "failure" => {
                lines = args
                    .next()
                    .and_then(|v| v.to_str()?.parse().ok())
                    .filter(|n| (1..=1000).contains(n))
                    .ok_or_else(|| invalid("expected --lines 1..1000"))?;
            }
            Some("--until") if command == "watch" => {
                let value = args
                    .next()
                    .and_then(|v| v.into_string().ok())
                    .ok_or_else(|| invalid("missing watch conditions"))?;
                for key in value.split(',') {
                    if !matches!(
                        key,
                        "blocked" | "failed" | "stalled" | "waiting" | "quiet" | "finished"
                    ) {
                        return Err(invalid("unknown watch condition"));
                    }
                    until.push(key.to_owned());
                }
            }
            Some("--previous" | "--last") => targets.push(PathBuf::from(arg)),
            Some(v) if v.starts_with('-') => return Err(invalid("unknown history option")),
            _ => targets.push(PathBuf::from(arg)),
        }
    }
    if targets.len()
        > match command {
            "ls" | "ps" => 0,
            "explain" | "compare" => 2,
            _ => 1,
        }
    {
        return Err(invalid("too many recordings"));
    }
    if command == "ls" {
        list(all, json)?;
        return Ok(0);
    }
    if command == "ps" {
        super::agents::ps(json)?;
        return Ok(0);
    }
    if command == "compare" && targets.len() == 1 && targets[0] == Path::new("--previous") {
        targets.insert(0, PathBuf::from("--last"));
    }
    let resolve = |idx, default: &str| {
        recording::resolve(
            targets
                .get(idx)
                .map(PathBuf::as_path)
                .unwrap_or(Path::new(default)),
        )
    };
    let path = resolve(0, "--last")?;
    match command {
        "explain" => {
            let previous = targets.get(1).map(|p| recording::resolve(p)).transpose()?;
            let run = latest(&path)?;
            let previous = match previous {
                Some(p) => Some(latest(&p)?),
                None => recording::baseline(&path, &run),
            };
            let result = explain::explain(&run, previous.as_ref());
            if json {
                println!("{result}");
            } else {
                for line in explain::lines(&result) {
                    println!("{line}");
                }
            }
        }
        "failure" => super::agents::failure(&path, lines, json)?,
        "replay" => replay(&path, json)?,
        "watch" => watch(&path, &until, json)?,
        "compare" => compare(&path, &resolve(1, "--previous")?, json)?,
        _ => unreachable!(),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_distinguishes_changes_to_the_wait_target() {
        let mut sample = json!({"focus_id": 4, "activities": [
            {"id": 2, "label": "compile"}, {"id": 3, "label": "lint"},
            {"id": 4, "state": "waiting", "on": 2}
        ]});
        let first = summary(&sample);
        sample["activities"][2]["on"] = json!(3);
        let second = summary(&sample);
        assert_eq!(first["waiting_for"], "compile");
        assert_eq!(second["waiting_for"], "lint");
        assert_ne!(first["on"], second["on"]);
    }

    #[test]
    fn a_capacity_wait_is_the_reason() {
        let data = json!({"activities":[{"id":2,"label":"build","state":"running","metrics":{"capacity_wait":1}}]});
        assert_eq!(summary(&data)["reason"], "capacity");
    }
}
