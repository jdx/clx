//! Read `clx.run.v1` snapshots, from a file or from a live session.
//! Captured labels and details are data, not terminal markup.
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs::File, io, path::Path, time::Duration};

// Items hidden from the docs are shared with the `clx` command and may change.
#[doc(hidden)]
pub const MAX: u64 = 32 * 1024 * 1024;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[doc(hidden)]
pub fn parse(bytes: &[u8]) -> io::Result<Value> {
    let data: Value = serde_json::from_slice(bytes).map_err(|_| invalid("invalid snapshot"))?;
    if data["schema"] != "clx.run.v1" {
        return Err(invalid("expected --format jsonl snapshots"));
    }
    Ok(data)
}

/// Mark a live snapshot as the last one of a run that ended with `exit_code`.
/// A live snapshot doesn't say how the run ended, so call this before
/// explaining it or keeping it as a baseline.
pub fn finish(data: &mut Value, exit_code: i32) {
    data["exit_code"] = exit_code.into();
    data["requires_human"] = false.into();
    data["run"]["state"] = if exit_code == 0 { "done" } else { "failed" }.into();
}

/// Read the last complete snapshot of a `--format jsonl` file or recording.
/// Waits up to a second for a writer that has not finished its first one.
pub fn latest(path: &Path) -> io::Result<Value> {
    // Bound the initial read for one-shot callers. A watcher can wait
    // longer if the writer is still alive.
    read_latest(&File::open(path)?)
}

#[doc(hidden)]
pub fn read_latest(file: &File) -> io::Result<Value> {
    for _ in 0..50 {
        if let Some(data) = last_complete(file)? {
            return Ok(data);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    last_complete(file)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "no complete snapshot yet"))
}

#[doc(hidden)]
pub fn last_complete(file: &File) -> io::Result<Option<Value>> {
    let before = file.metadata()?;
    let end = before.len();
    // Most samples fit in a single read. Ignore the unfinished last line,
    // then grow only until we have a complete preceding snapshot.
    let mut size = 8192;
    let mut tail = Vec::new();
    loop {
        let start = end.saturating_sub(size);
        // One positional read cannot splice together bytes from before
        // and after truncation. On a short read, re-sample the file size.
        tail.resize((end - start) as usize, 0);
        #[cfg(unix)]
        let read = std::os::unix::fs::FileExt::read_at(file, &mut tail, start)?;
        #[cfg(windows)]
        let read = std::os::windows::fs::FileExt::seek_read(file, &mut tail, start)?;
        if read != tail.len() {
            return Ok(None);
        }
        let mut lines = tail.rsplit(|b| *b == b'\n');
        lines.next();
        if let Some(line) = lines.next()
            && (start == 0 || lines.next().is_some())
        {
            return match parse(line) {
                Ok(value) => Ok(Some(value)),
                Err(e) => {
                    let after = file.metadata()?;
                    if after.len() != end || after.modified()? != before.modified()? {
                        return Ok(None);
                    }
                    Err(e)
                }
            };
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

#[doc(hidden)]
pub fn text(v: &Value) -> String {
    v.as_str()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(512)
        .collect()
}

#[doc(hidden)]
pub fn entries(data: &Value) -> impl Iterator<Item = &Value> {
    data["activities"]
        .as_array()
        .into_iter()
        .flatten()
        .take(4096)
}

#[doc(hidden)]
pub fn paths(data: &Value) -> BTreeMap<u64, String> {
    path_components(data)
        .into_iter()
        .map(|(id, parts)| (id, parts.join(" → ")))
        .collect()
}

#[doc(hidden)]
pub fn path_components(data: &Value) -> BTreeMap<u64, Vec<String>> {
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
            (key, labels)
        })
        .collect()
}

#[doc(hidden)]
pub fn elapsed_ms(a: &Value) -> Option<u64> {
    a["elapsed_ms"]
        .as_u64()
        .or_else(|| a["elapsed_s"].as_u64().map(|s| s.saturating_mul(1000)))
}

/// The `n` activities with the longest inclusive time, each with its path.
pub fn slowest(data: &Value, n: usize) -> Vec<Value> {
    let paths = paths(data);
    let mut rows: Vec<_> = entries(data)
        .filter(|a| elapsed_ms(a).is_some())
        .map(|a| {
            let path = paths.get(&a["id"].as_u64().unwrap_or_default());
            json!({"id": a["id"],"path":path,"elapsed_s":a["elapsed_s"],
                "elapsed_ms":a["elapsed_ms"], "metrics":a["metrics"],"state":a["state"]})
        })
        .collect();
    if rows.is_empty() {
        // Early v1 snapshots only stored timings in the pre-ranked report.
        return data["report"]["slowest"]
            .as_array()
            .into_iter()
            .flatten()
            .take(n)
            .cloned()
            .collect();
    }
    rows.sort_by_key(|a| std::cmp::Reverse(elapsed_ms(a)));
    rows.truncate(n);
    rows
}

/// The activities that failed themselves, not the ones that only failed because of one
/// inside them.
#[doc(hidden)]
pub fn failures(data: &Value) -> Vec<&Value> {
    let failed = |a: &&Value| a["state"] == "failed" && a["result"] != "cancelled";
    let by_id: BTreeMap<_, _> = entries(data)
        .filter_map(|a| Some((a["id"].as_u64()?, a)))
        .collect();
    let mut around = std::collections::BTreeSet::new();
    for a in entries(data).filter(failed) {
        // An error that passes through a step can leave that step cancelled.
        let mut parent = a["parent"].as_u64();
        while let Some(id) = parent
            && around.insert(id)
        {
            parent = by_id
                .get(&id)
                .filter(|a| a["result"] == "cancelled")
                .and_then(|a| a["parent"].as_u64());
        }
    }
    entries(data)
        .filter(failed)
        .filter(|a| a["id"].as_u64().is_some_and(|id| !around.contains(&id)))
        .collect()
}

/// What to do about a run that failed, stalled or needs input. Advisory.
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

#[doc(hidden)]
pub fn capacity_wait(a: &Value) -> bool {
    a["state"] == "running" && a["metrics"]["capacity_wait"] == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_passes_through_cancelled_steps() {
        let d = |middle: Value| {
            let mut middle = middle;
            middle["id"] = 3.into();
            middle["parent"] = 2.into();
            json!({"activities": [
                {"id": 2, "parent": 1, "state": "failed"}, middle,
                {"id": 4, "parent": 3, "state": "failed"}]})
        };
        let ids = |d: &Value| -> Vec<_> { failures(d).iter().map(|a| a["id"].clone()).collect() };
        assert_eq!(
            ids(&d(json!({"state": "failed", "result": "cancelled"}))),
            [4]
        );
        // A step that recovered does not explain why the one around it failed.
        assert_eq!(ids(&d(json!({"state": "done"}))), [2, 4]);
    }
}
