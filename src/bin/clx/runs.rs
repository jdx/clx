//! Read-only commands. Captured labels and details are data, not terminal markup.
use super::invalid;
use clx::execution::recording;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::Duration,
};

const MAX: u64 = 32 * 1024 * 1024;

fn parse(bytes: &[u8]) -> io::Result<Value> {
    let data: Value = serde_json::from_slice(bytes).map_err(|_| invalid("invalid snapshot"))?;
    if data["schema"] != "clx.run.v1" {
        return Err(invalid("expected --format jsonl snapshots"));
    }
    Ok(data)
}

pub fn latest(path: &Path) -> io::Result<Value> {
    // A managed writer holds the lock across creation and rotation. Give
    // short-lived readers a bounded wait for the first complete sample.
    let mut file = File::open(path)?;
    for _ in 0..50 {
        if let Some(data) = last_complete(&mut file)? {
            return Ok(data);
        }
        if file.try_lock().is_ok() {
            // The last write could have landed just before we got the lock.
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    last_complete(&mut file)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "no complete snapshot yet"))
}

fn last_complete(file: &mut File) -> io::Result<Option<Value>> {
    let end = file.seek(SeekFrom::End(0))?;
    // Most samples fit in a single read. Ignore the unfinished last line,
    // then grow only until we have a complete preceding snapshot.
    let mut size = 8192;
    let mut tail = Vec::new();
    loop {
        let start = end.saturating_sub(size);
        file.seek(SeekFrom::Start(start))?;
        tail.clear();
        file.by_ref().take(end - start).read_to_end(&mut tail)?;
        let mut lines = tail.rsplit(|b| *b == b'\n');
        lines.next();
        if let Some(line) = lines.next()
            && (start == 0 || lines.next().is_some())
        {
            return parse(line).map(Some);
        }
        if start == 0 {
            return Ok(None);
        }
        if size >= MAX {
            return Err(invalid("no complete snapshot within 32 MiB"));
        }
        size *= 2;
    }
}

fn text(v: &Value) -> String {
    v.as_str()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(512)
        .collect()
}

fn entries(data: &Value) -> impl Iterator<Item = &Value> {
    data["activities"]
        .as_array()
        .into_iter()
        .flatten()
        .take(4096)
}

fn paths(data: &Value) -> BTreeMap<u64, String> {
    let index: BTreeMap<_, _> = entries(data)
        .filter_map(|a| Some((a["id"].as_u64()?, a)))
        .collect();
    index
        .keys()
        .map(|&key| {
            let mut labels = vec![];
            let mut current = key;
            while let Some(node) = index.get(&current) {
                if labels.len() == 16 {
                    break;
                }
                labels.push(text(&node["label"]));
                let Some(parent) = node["parent"].as_u64() else {
                    break;
                };
                current = parent;
            }
            labels.reverse();
            (key, labels.join(" → "))
        })
        .collect()
}

pub fn slowest(data: &Value, n: usize) -> Vec<Value> {
    let paths = paths(data);
    let mut rows: Vec<_> = entries(data)
        .filter(|a| a["elapsed_s"].is_u64())
        .map(|a| {
            let path = paths.get(&a["id"].as_u64().unwrap_or_default());
            json!({"id": a["id"],"path":path,"elapsed_s":a["elapsed_s"],
                "elapsed_ms":a["elapsed_ms"], "metrics":a["metrics"],"state":a["state"]})
        })
        .collect();
    rows.sort_by_key(|a| {
        std::cmp::Reverse(
            a["elapsed_ms"]
                .as_u64()
                .unwrap_or_else(|| a["elapsed_s"].as_u64().unwrap().saturating_mul(1000)),
        )
    });
    rows.truncate(n);
    rows
}

fn list(json: bool) -> io::Result<()> {
    let mut rows = vec![];
    for path in recording::list()? {
        let Ok(data) = latest(&path) else { continue };
        let id = path.file_stem().unwrap().to_string_lossy();
        let state = if data["exit_code"].is_null() && File::open(&path)?.try_lock().is_ok() {
            "interrupted".into()
        } else {
            text(&data["run"]["state"])
        };
        let label = text(&data["run"]["label"]);
        if json {
            rows.push(json!({"id":id,"state":state,"label":label,"elapsed_s":data["elapsed_s"],"exit_code":data["exit_code"]}))
        } else {
            println!("{id}  {state:<12}  {}s  {label}", data["elapsed_s"])
        }
    }
    if json {
        println!("{}", Value::Array(rows))
    }
    Ok(())
}

pub fn action(data: &Value) -> Option<&'static str> {
    if data["exit_code"] == 0 || data["run"]["state"] == "done" {
        None
    } else if data["requires_human"] == true {
        Some("Ask the operator to resolve the blocked activity")
    } else if entries(data).any(|a| a["state"] == "failed")
        || data["exit_code"].as_i64().is_some_and(|n| n != 0)
        || data["run"]["state"] == "failed"
    {
        Some("Check the failed step and the command's stderr before retrying")
    } else if data["exit_code"].is_null()
        && data["report"]["stalls"]
            .as_array()
            .is_some_and(|v| !v.is_empty())
    {
        Some("Inspect the stalled transfer and its waiting tasks")
    } else {
        None
    }
}

fn summary(data: &Value) -> Value {
    let focus = entries(data)
        .find(|a| a["state"] == "blocked")
        .or_else(|| entries(data).find(|a| a["state"] == "failed"))
        .or_else(|| entries(data).find(|a| a["id"] == data["focus_id"]))
        .unwrap_or(&data["run"]);
    let state = if !data["exit_code"].is_null() {
        "finished"
    } else if data["requires_human"] == true {
        "blocked"
    } else if focus["state"] == "failed" {
        "failed"
    } else if data["report"]["stall_count"].as_u64().unwrap_or(0) > 0 {
        "stalled"
    } else {
        "running"
    };
    let path = paths(data)
        .remove(&focus["id"].as_u64().unwrap_or_default())
        .unwrap_or_else(|| text(&focus["label"]));
    json!({
        "run_id": data["run_id"], "seq": data["seq"], "elapsed_s": data["elapsed_s"],
        "state": state, "activity": path, "reason": focus["kind"],
        "detail": focus["detail"], "count": focus["count"], "metrics": focus["metrics"],
        "requires_human": data["requires_human"], "exit_code": data["exit_code"],
        "failures": data["report"]["failures"], "stalls": data["report"]["stall_count"],
        "action": action(data),
    })
}

fn show(row: &Value, json: bool) {
    if json {
        println!("{row}");
        return;
    }
    let mut detail = text(&row["detail"]);
    if let Some(reason) = row["reason"].as_str() {
        detail = format!("needs {}", text(&Value::from(reason)))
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
                a["kind"]
            ]);
            if previous.get(&id) == Some(&key) {
                continue;
            }
            previous.insert(id, key);
            let mut row = a.clone();
            row["elapsed_s"] = data["elapsed_s"].clone();
            row["activity"] = json!(names.get(&id));
            row["reason"] = a["kind"].clone();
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
        let writer_finished = managed && file.try_lock().is_ok();
        if stamp == Some(current) && !writer_finished {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        let data = match latest(path) {
            Err(e)
                if e.kind() == io::ErrorKind::UnexpectedEof
                    && matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock)) =>
            {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            other => other?,
        };
        stamp = Some(current);
        managed = data["run_id"].is_string();
        if last.as_ref() != Some(&data["seq"]) || last == Some(Value::Null) {
            last = Some(data["seq"].clone());
            let row = summary(&data);
            let finish = row["state"] == "finished";
            let hit = until.iter().any(|trigger| match trigger.as_str() {
                "stalled" => row["stalls"].as_u64().unwrap_or(0) > 0,
                "failed" => {
                    row["failures"].as_u64().unwrap_or(0) > 0
                        || row["exit_code"].as_i64().is_some_and(|code| code != 0)
                }
                _ => row["state"] == trigger.as_str(),
            });
            let mut key = row.clone();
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
        if managed && (writer_finished || file.try_lock().is_ok()) {
            if latest(path)?["exit_code"].is_null() {
                return Err(io::Error::other("recording interrupted before exit"));
            }
            continue;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn aggregates(data: &Value) -> BTreeMap<String, BTreeMap<String, u64>> {
    let mut result = BTreeMap::<String, BTreeMap<String, u64>>::new();
    let names = paths(data);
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
            .chain([(
                "elapsed_ms".to_owned(),
                a["elapsed_ms"]
                    .as_u64()
                    .unwrap_or_else(|| a["elapsed_s"].as_u64().unwrap_or(0).saturating_mul(1000)),
            )])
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

fn compare(current: &Path, previous: &Path, json: bool) -> io::Result<()> {
    let (cur, prev) = (latest(current)?, latest(previous)?);
    let (a, b) = (aggregates(&cur), aggregates(&prev));
    let mut rows = vec![];
    for name in a
        .keys()
        .chain(b.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let empty = BTreeMap::new();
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
                rows.push(json!({
                    "path": name, "metric": key, "previous": from, "current": to,
                    "delta": delta.and_then(serde_json::Number::from_i128)
                }));
            } else {
                let number = |n: Option<&u64>| n.map_or_else(|| "—".into(), u64::to_string);
                println!(
                    "{name}  {}  {} → {}  {}",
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
            json!({
                "previous_s": prev["elapsed_s"], "current_s": cur["elapsed_s"],
                "previous_ms": prev["elapsed_ms"], "current_ms": cur["elapsed_ms"],
                "changes": rows,
            })
        )
    } else {
        println!("Total  {} → {}", duration(&prev), duration(&cur))
    }
    Ok(())
}

pub fn run(command: &str, mut args: impl Iterator<Item = OsString>) -> io::Result<u8> {
    let mut json = false;
    let mut targets = vec![];
    let mut until = vec![];
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--json") => json = true,
            Some("--until") if command == "watch" => {
                let value = args
                    .next()
                    .and_then(|v| v.into_string().ok())
                    .ok_or_else(|| invalid("missing watch conditions"))?;
                for key in value.split(',') {
                    if !matches!(key, "blocked" | "failed" | "stalled" | "finished") {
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
            "ls" => 0,
            "compare" => 2,
            _ => 1,
        }
    {
        return Err(invalid("too many recordings"));
    }
    if command == "ls" {
        list(json)?;
        return Ok(0);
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
        "replay" => replay(&path, json)?,
        "watch" => watch(&path, &until, json)?,
        "compare" => compare(&path, &resolve(1, "--previous")?, json)?,
        _ => unreachable!(),
    }
    Ok(0)
}
