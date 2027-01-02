//! What is running on this machine, and why a run failed. Logs are only read, never
//! followed from a file that did not come from a recording here.
use super::runs::{failed, latest, recording, show, summary};
use clx::execution::snapshot::{entries, failures, paths, read_latest, text};
use clx::progress::pipe::log_stamp;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
    time::Duration,
};

const QUIET_MS: u64 = 30_000;
const MAX_WORKING: usize = 5;
const MAX_FAILURES: usize = 8;
const TAIL: u64 = 256 * 1024;

/// Every recorded run that is still going, in any directory, newest first.
pub fn ps(json: bool) -> io::Result<()> {
    let mut rows = vec![];
    for path in recording::list_all()? {
        let Ok(file) = File::open(&path) else {
            continue;
        };
        // The host holds the lock for as long as it runs.
        if file.try_lock_shared().is_ok() {
            continue;
        }
        let Ok(data) = read_latest(&file) else {
            continue;
        };
        // Another run can hold the lock of a finished one for a moment, to prune it.
        if !data["exit_code"].is_null() {
            continue;
        }
        // The host samples every few seconds while nothing changes.
        let age = file
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| at.elapsed().ok())
            .unwrap_or_default();
        rows.push(live(&data, age));
    }
    if json {
        println!("{}", Value::Array(rows));
        return Ok(());
    }
    if rows.is_empty() {
        eprintln!("No recorded run is going. Record one with CLX_HISTORY=1.");
    }
    for row in rows {
        println!("{}  {}", text(&row["run_id"]), text(&row["cwd"]));
        print!("  ");
        show(&row, false);
        for step in row["working"].as_array().into_iter().flatten() {
            if *step != row["activity"] {
                println!("    working on {}", text(step));
            }
        }
        let more = row["working_count"].as_u64().unwrap_or(0);
        if more > MAX_WORKING as u64 {
            println!("    and {} more", more - MAX_WORKING as u64);
        }
    }
    Ok(())
}

fn live(data: &Value, age: Duration) -> Value {
    let mut row = summary(data);
    let quiet = data["report"]["quiet_ms"].as_u64().unwrap_or(0) + age.as_millis() as u64;
    row["elapsed_s"] = (data["elapsed_s"].as_u64().unwrap_or(0) + age.as_secs()).into();
    let parents: HashSet<_> = entries(data)
        .filter(|a| a["state"] != "done" && a["state"] != "failed")
        .filter_map(|a| a["parent"].as_u64())
        .collect();
    let names = paths(data);
    let working: Vec<_> = entries(data)
        .filter(|a| a["state"] == "running" && a["metrics"]["capacity_wait"] != 1)
        .filter_map(|a| a["id"].as_u64())
        .filter(|id| !parents.contains(id))
        .filter_map(|id| names.get(&id))
        .collect();
    row["working_count"] = working.len().into();
    row["working"] = json!(working.iter().take(MAX_WORKING).collect::<Vec<_>>());
    if row["state"] == "running" {
        // One step that waits for another does not make the run wait.
        if working.is_empty() && (row["reason"] == "capacity" || row["on"].is_u64()) {
            row["state"] = "waiting".into();
        } else if quiet >= QUIET_MS {
            row["state"] = "quiet".into();
        }
    }
    row["quiet_ms"] = quiet.into();
    row["label"] = data["run"]["label"].clone();
    row["cwd"] = data["cwd"].clone();
    row["pid"] = data["pid"].clone();
    row
}

/// The activities that failed themselves, rather than through a step inside them,
/// each with the end of its log.
pub fn failure(path: &Path, lines: usize, json: bool) -> io::Result<()> {
    let data = latest(path)?;
    let by_id: HashMap<_, _> = entries(&data)
        .filter_map(|a| Some((a["id"].as_u64()?, a)))
        .collect();
    let names = paths(&data);
    let own = recording::is_managed(path);
    let all = failures(&data);
    let failures: Vec<_> = all
        .iter()
        .take(MAX_FAILURES)
        .map(|a| {
            let found = log_of(a, &by_id);
            let log = found.map(|(_, log)| log);
            let (output, note) = match found {
                None => (None, None),
                Some(_) if !own => (None, Some("only logs of runs in the history here are read")),
                Some((of, log)) => match tail(Path::new(log), lines, of["log_stamp"].as_str()) {
                    Ok(output) => (Some(output), None),
                    Err(note) => (None, Some(note)),
                },
            };
            json!({
                "id": a["id"], "key": a["key"],
                "path": a["id"].as_u64().and_then(|id| names.get(&id)),
                "detail": a["detail"], "log": log, "output": output, "note": note,
            })
        })
        .collect();
    // A task can carry on after a step failed, and then fail for a reason of its own.
    // At most 16 levels around each of the steps shown, so none has to be left out.
    let mut around = std::collections::BTreeMap::new();
    for a in all.iter().take(MAX_FAILURES) {
        let mut parent = a["parent"].as_u64();
        for _ in 0..16 {
            let Some((id, task)) = parent.and_then(|id| Some((id, by_id.get(&id)?))) else {
                break;
            };
            if failed(task) && !all.iter().any(|a| a["id"] == id) {
                around.insert(
                    id,
                    json!({"id": id, "path": names.get(&id), "detail": task["detail"], "log": task["log"]}),
                );
            }
            parent = task["parent"].as_u64();
        }
    }
    let around: Vec<_> = around.into_values().collect();
    if json {
        println!(
            "{}",
            json!({
                "run_id": data["run_id"], "cwd": data["cwd"], "exit_code": data["exit_code"],
                "failures": failures, "around": around, "omitted": all.len() - failures.len(),
            })
        );
        return Ok(());
    }
    if failures.is_empty() {
        println!("No failed activities reported");
    }
    for f in &failures {
        let detail = text(&f["detail"]);
        let sep = if detail.is_empty() { "" } else { "  " };
        println!("× {}{sep}{detail}", text(&f["path"]));
        for line in f["output"].as_array().into_iter().flatten() {
            println!("  {}", line.as_str().unwrap_or_default());
        }
        if f["log"].is_string() {
            let log = text(&f["log"]);
            let note = f["note"].as_str().map(|n| format!("  ({n})"));
            println!("  log {log}{}", note.unwrap_or_default());
        }
    }
    if all.len() > failures.len() {
        println!("{} more failures", all.len() - failures.len());
    }
    for a in &around {
        let (detail, log) = (text(&a["detail"]), text(&a["log"]));
        let mut line = format!("  inside {}", text(&a["path"]));
        for part in [detail, log] {
            if !part.is_empty() {
                line.push_str("  ");
                line.push_str(&part);
            }
        }
        println!("{line}");
    }
    Ok(())
}

/// The log of an activity, or of the closest one around it that has one.
fn log_of<'a>(a: &'a Value, by_id: &HashMap<u64, &'a Value>) -> Option<(&'a Value, &'a str)> {
    let mut current = a;
    for _ in 0..16 {
        if let Some(log) = current["log"].as_str() {
            return Some((current, log));
        }
        current = by_id.get(&current["parent"].as_u64()?)?;
    }
    None
}

/// The last lines of a log. Tools keep one log per task or hook, so a later run can have
/// replaced it: then it does not say why this run failed. `stamp` is from when the step ended.
fn tail(log: &Path, lines: usize, stamp: Option<&str>) -> Result<Vec<String>, &'static str> {
    let gone = "the log is gone";
    if !std::fs::metadata(log).map_err(|_| gone)?.is_file() {
        return Err("the log is not a file");
    }
    let mut file = File::open(log).map_err(|_| gone)?;
    let meta = file.metadata().map_err(|_| gone)?;
    if stamp != Some(log_stamp(&meta).as_str()) {
        return Err("the log changed after the step ended");
    }
    // From one byte earlier, to see whether a line starts right there.
    let start = meta.len().saturating_sub(TAIL + 1);
    let mut bytes = vec![];
    file.seek(SeekFrom::Start(start))
        .and_then(|_| file.take(TAIL + 1).read_to_end(&mut bytes))
        .map_err(|_| "the log can't be read")?;
    let content = String::from_utf8_lossy(&bytes);
    let content = console::strip_ansi_codes(&content);
    let all: Vec<_> = content
        .lines()
        // The first line is what remains of one that began earlier.
        .skip(usize::from(start > 0))
        // A redrawn line ends up as what was written last.
        .map(|line| {
            line.trim_end_matches('\r')
                .rsplit('\r')
                .next()
                .unwrap_or("")
        })
        .map(|line| line.chars().filter(|c| *c == '\t' || !c.is_control()))
        .map(|line| line.take(1000).collect::<String>())
        .collect();
    let end = all.iter().rposition(|l| !l.trim().is_empty());
    let all = &all[..end.map_or(0, |i| i + 1)];
    Ok(all[all.len().saturating_sub(lines)..].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_written_after_the_run_is_not_shown() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        std::fs::write(&log, "one\n\x1b[31mtwo\x1b[0m\n10%\r20%\nlast\x07\n\n").unwrap();
        let stamp = log_stamp(&std::fs::metadata(&log).unwrap());
        let stamp = Some(stamp.as_str());
        assert_eq!(tail(&log, 3, stamp).unwrap(), ["two", "20%", "last"]);
        assert!(tail(&log, 3, None).is_err());
        assert!(tail(dir.path(), 3, stamp).is_err());
        for first in ["x\n", "xx\n"] {
            let rest = "y".repeat(TAIL as usize - 1) + "\n";
            std::fs::write(&log, format!("{first}{rest}")).unwrap();
            let stamp = log_stamp(&std::fs::metadata(&log).unwrap());
            let lines = tail(&log, 3, Some(&stamp)).unwrap();
            assert_eq!(lines.len(), 1, "whole lines only, and all that fit");
        }
        std::fs::write(&log, "another run\n").unwrap();
        assert!(tail(&log, 3, stamp).is_err());
    }

    #[test]
    fn a_quiet_run_is_told_from_one_that_waits() {
        let run = |activity: Value, quiet: u64| {
            live(
                &json!({"focus_id": 2, "report": {"quiet_ms": quiet},
                "run": {"label": "mise run"}, "activities": [activity]}),
                Duration::ZERO,
            )["state"]
                .clone()
        };
        let busy = json!({"id": 2, "label": "build", "state": "running"});
        assert_eq!(run(busy.clone(), 1_000), "running");
        assert_eq!(run(busy, 31_000), "quiet");
        let queued = json!({"id": 2, "label": "build", "state": "running",
            "metrics": {"capacity_wait": 1}});
        assert_eq!(run(queued.clone(), 31_000), "waiting");
        let both = live(
            &json!({"focus_id": 2, "activities": [queued,
            {"id": 3, "label": "lint", "state": "running"}]}),
            Duration::from_secs(4),
        );
        // A failed step does not hide the task that carries on after it, and a
        // cancelled one is no failure.
        let after = live(
            &json!({"focus_id": 3, "activities": [
            {"id": 2, "label": "deploy", "state": "running"},
            {"id": 3, "parent": 2, "label": "try", "state": "failed", "result": "cancelled"}]}),
            Duration::ZERO,
        );
        assert_eq!(after["state"], "running");
        assert_eq!(after["working"], json!(["deploy"]));
        assert_eq!(both["elapsed_s"], 4);
        assert_eq!(both["quiet_ms"], 4_000);
        assert_eq!(both["state"], "running");
        assert_eq!(both["working"], json!(["lint"]));
    }
}
