use super::invalid;
use clx::execution::{
    Blocker, Format, Host,
    protocol::{self, Outcome, Record},
};
use std::{
    ffi::{OsStr, OsString},
    io,
    path::Path,
    process::Command,
};
pub fn helper(args: Vec<String>) -> io::Result<u8> {
    let mut args = args.into_iter();
    let cmd = args.next().unwrap();
    let mut next = || args.next().ok_or_else(|| invalid("missing argument"));
    let record = match cmd.as_str() {
        "start" => {
            let (mut id, mut parent, mut total, mut unit) = (None, None, None, None);
            let label = loop {
                let arg = next()?;
                match arg.as_str() {
                    "--id" => id = Some(next()?),
                    "--parent" => parent = Some(next()?),
                    "--total" => total = Some(number(&next()?)?),
                    "--unit" => unit = Some(next()?),
                    "--" => break next()?,
                    _ if arg.starts_with('-') => return Err(invalid("unknown start option")),
                    _ => break arg,
                }
            };
            Record::Start {
                id: id.ok_or_else(|| invalid("start requires --id"))?,
                parent: Some(parent.unwrap_or_else(protocol::parent)),
                total,
                unit,
                label,
            }
        }
        "retry" => Record::Message {
            id: next()?,
            message: "retrying".into(),
        },
        "reset" => Record::Reset { id: next()? },
        "resume" => Record::Resume { id: next()? },
        "waiting" => Record::Waiting {
            id: next()?,
            on: next()?,
        },
        "blocked" => Record::Blocked {
            id: next()?,
            kind: match next()?.as_str() {
                "auth" => Blocker::Auth,
                "permission" => Blocker::Permission,
                "question" => Blocker::Question,
                _ => return Err(invalid("expected auth, permission or question")),
            },
        },
        "advance" => Record::Advance {
            id: next()?,
            by: args.next().map(|v| number(&v)).transpose()?.unwrap_or(1),
        },
        "progress" => Record::Progress {
            id: next()?,
            done: number(&next()?)?,
            total: number(&next()?)?,
            unit: None,
        },
        "message" => Record::Message {
            id: next()?,
            message: next()?,
        },
        "finish" => Record::Finish {
            id: next()?,
            outcome: match args.next().as_deref() {
                None | Some("success") => Outcome::Success,
                Some("failure") => Outcome::Failure,
                _ => return Err(invalid("expected success or failure")),
            },
        },
        _ => return Err(invalid("unknown command")),
    };
    if args.next().is_some() {
        return Err(invalid("unexpected argument"));
    }
    match &record {
        Record::Start {
            id,
            parent,
            label,
            total,
            ..
        } if !protocol::valid_id(id)
            || id == protocol::ROOT
            || parent
                .as_ref()
                .is_some_and(|p| !protocol::valid_id(p) || p == id)
            || label.trim().is_empty()
            || *total == Some(0) =>
        {
            return Err(invalid("invalid ID, parent, label or total"));
        }
        Record::Progress { done, total, .. } if *total == 0 || done > total => {
            return Err(invalid("progress requires DONE <= TOTAL and TOTAL > 0"));
        }
        _ => {}
    }
    protocol::send(&record)?;
    Ok(0)
}
fn number(value: &str) -> io::Result<u64> {
    value
        .parse()
        .map_err(|_| invalid("expected unsigned integer"))
}
pub fn run(args: Vec<OsString>) -> io::Result<u8> {
    let mut args = args.into_iter();
    let mut format = Format::detect();
    let mut rex = std::env::var("CLX_REX").as_deref() == Ok("1");
    let mut events = None;
    loop {
        match args.next().as_deref().and_then(OsStr::to_str) {
            Some("--") => break,
            Some("--rex") => rex = true,
            Some("--events") => {
                events = Some(args.next().ok_or_else(|| invalid("expected event file"))?)
            }
            Some("--format") => {
                format = match args.next().as_deref().and_then(OsStr::to_str) {
                    Some("auto") => Format::detect(),
                    Some("agent") => Format::Agent,
                    Some("ci") => Format::Ci,
                    Some("jsonl") => Format::Jsonl,
                    Some("terminal") => Format::Terminal,
                    _ => return Err(invalid("expected auto, terminal, agent, ci or jsonl")),
                }
            }
            _ => {
                return Err(invalid(
                    "usage: clx run [--format MODE] [--events FILE] -- COMMAND [ARGS...]",
                ));
            }
        }
    }
    let program = args
        .next()
        .ok_or_else(|| invalid("missing command after --"))?;
    let label = Path::new(&program)
        .file_name()
        .unwrap_or(&program)
        .to_string_lossy()
        .into_owned();
    let mut command = Command::new(program);
    command.args(args);
    let mut host = Host::new(label).format(format).rex(rex);
    if let Some(path) = events {
        host = host.events(path);
    }
    host.run(command)
}

/// Inspect a live or finished snapshot file without consuming the worker's
/// streams. A writer may be between the payload and its terminating newline.
pub fn inspect(mut args: impl Iterator<Item = OsString>) -> io::Result<u8> {
    use std::io::{Read, Seek, SeekFrom};
    let path = args
        .next()
        .ok_or_else(|| invalid("expected snapshot file"))?;
    let (mut json, mut failures) = (false, false);
    for arg in args {
        match arg.to_str() {
            Some("--json") if !json => json = true,
            Some("--failures") if !failures => failures = true,
            _ => return Err(invalid("usage: clx inspect FILE [--failures] [--json]")),
        }
    }
    let mut file = std::fs::File::open(path)?;
    let end = file.seek(SeekFrom::End(0))?;
    let start = end.saturating_sub(32 * 1024 * 1024);
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    file.take(end - start).read_to_end(&mut tail)?;
    let line = tail
        .rsplit(|b| *b == b'\n')
        .nth(1)
        .ok_or_else(|| invalid("no complete snapshot yet"))?;
    let mut data: serde_json::Value =
        serde_json::from_slice(line).map_err(|_| invalid("invalid snapshot"))?;
    if data["schema"] != "clx.run.v1" {
        return Err(invalid("expected --format jsonl snapshots"));
    }
    let focus = data["focus_id"].as_u64();
    let stalls = data["report"]["stalls"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["id"].as_u64())
        .collect::<std::collections::HashSet<_>>();
    let child_failed = data["activities"]
        .as_array()
        .is_some_and(|items| items.iter().any(|a| a["state"] == "failed"));
    // A successful command may deliberately tolerate a failed optional job.
    let action = if data["exit_code"] == 0 || data["run"]["state"] == "done" {
        None
    } else if data["requires_human"] == true {
        Some("Ask the operator to resolve the blocked activity")
    } else if child_failed
        || data["exit_code"].as_i64().is_some_and(|n| n != 0)
        || data["run"]["state"] == "failed"
    {
        Some("Check the failed step and the command's stderr before retrying")
    } else if data["exit_code"].is_null() && !stalls.is_empty() {
        Some("Inspect the stalled transfer and its waiting tasks")
    } else {
        None
    };
    data["action"] = serde_json::json!(action);
    let order: std::collections::HashMap<_, _> = data["report"]["failure_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .take(MAX_FAILURES)
        .enumerate()
        .filter_map(|(i, id)| Some((id.as_u64()?, i)))
        .collect();
    if let Some(items) = data["activities"].as_array_mut() {
        if failures {
            expand_failures(items, &order);
        } else {
            // Keep blockers and the focused operation ahead of routine work.
            items.retain(|a| a["state"] != "done");
            items.sort_by_key(|a| match a["state"].as_str() {
                Some("blocked") => 0,
                Some("failed") => 1,
                _ if a["id"]
                    .as_u64()
                    .is_some_and(|id| Some(id) == focus || stalls.contains(&id)) =>
                {
                    2
                }
                Some("waiting") => 3,
                _ => 4,
            });
        }
        let limit = if failures { MAX_FAILURES } else { 32 };
        let omitted = items.len().saturating_sub(limit);
        items.truncate(limit);
        data["omitted"] = serde_json::json!(omitted);
    }
    if json {
        println!("{data}");
    } else {
        let run = &data["run"];
        let label = |v: &serde_json::Value| {
            v.as_str()
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .collect::<String>()
        };
        println!(
            "{}s  {}  {}",
            data["elapsed_s"],
            label(&run["state"]),
            label(&run["label"])
        );
        if !data["exit_code"].is_null() {
            println!("exit {}", data["exit_code"]);
        }
        if data["requires_human"] == true {
            println!("Human input required");
        }
        if let Some(action) = action {
            println!("Next  {action}");
        }
        for a in data["activities"].as_array().into_iter().flatten() {
            let detail = match a["state"].as_str() {
                Some("waiting") => format!("waiting on #{}", a["on"]),
                Some("blocked") => format!("needs {}", label(&a["kind"])),
                _ => label(&a["detail"]),
            };
            let count = &a["count"];
            let amount = if count.is_object() {
                format!(
                    " {}/{} {}",
                    count["done"],
                    count["total"],
                    label(&count["unit"])
                )
            } else {
                String::new()
            };
            println!(
                "#{} {} {}{amount} {}",
                a["id"],
                label(&a["state"]),
                label(if failures { &a["path"] } else { &a["label"] }),
                detail
            );
        }
        if failures {
            if data["activities"].as_array().is_none_or(Vec::is_empty) {
                println!("No failed activities reported");
            }
            if let Some(n @ 1..) = data["omitted"].as_u64() {
                println!("{n} older failures omitted");
            }
            return Ok(0);
        }
        for stall in data["report"]["stalls"].as_array().into_iter().flatten() {
            println!(
                "#{} {} no bytes received for {}s · {} waiting",
                stall["id"],
                label(&stall["path"]),
                stall["idle_s"],
                stall["waiting"]
            );
        }
        if data["omitted"].as_u64().unwrap_or_default() > 0 {
            println!("{} more activities", data["omitted"]);
        }
        for key in ["retries", "failures"] {
            if data["report"][key].as_u64().unwrap_or_default() > 0 {
                println!("{key} {}", data["report"][key]);
            }
        }
        let pause = &data["report"]["longest_pause"];
        if let Some(idle) = pause["idle_s"].as_u64() {
            println!("Longest pause  {}  {idle}s idle", label(&pause["path"]));
        }
        for a in data["report"]["slowest"].as_array().into_iter().flatten() {
            println!("{}s  {}", a["elapsed_s"], label(&a["path"]));
        }
        for a in data["report"]["recent"].as_array().into_iter().flatten() {
            println!(
                "{}s #{} {}  {}",
                a["at_s"],
                a["id"],
                label(&a["path"]),
                label(&a["message"])
            );
        }
    }
    Ok(0)
}

// A recording can come from another machine. Do not follow cycles or
// duplicate unbounded amounts of parent text in a malformed file.
const MAX_FAILURES: usize = 128;

fn expand_failures(
    items: &mut Vec<serde_json::Value>,
    order: &std::collections::HashMap<u64, usize>,
) {
    // Derive paths before discarding successful ancestors. This also works
    // with older recordings that lack report.recent_failures.
    items.sort_by_key(|a| {
        (
            a["id"]
                .as_u64()
                .and_then(|id| order.get(&id).copied())
                .unwrap_or(usize::MAX),
            std::cmp::Reverse(a["changed_at"].as_u64()),
        )
    });
    let by_id: std::collections::HashMap<_, _> = items
        .iter()
        .filter_map(|a| Some((a["id"].as_u64()?, a)))
        .collect();
    let mut paths = Vec::new();
    for a in items
        .iter()
        .filter(|a| a["state"] == "failed")
        .take(MAX_FAILURES)
    {
        let Some(id) = a["id"].as_u64() else {
            paths.push(String::new());
            continue;
        };
        let mut seen = std::collections::HashSet::new();
        let mut labels = vec![];
        let mut current = id;
        while let Some(node) = by_id.get(&current) {
            if labels.len() == 32 || !seen.insert(current) {
                labels.push("…");
                break;
            }
            let text = node["label"].as_str().unwrap_or_default();
            labels.push(&text[..text.floor_char_boundary(512)]);
            let Some(parent) = node["parent"].as_u64() else {
                break;
            };
            current = parent;
        }
        labels.reverse();
        paths.push(labels.join(" → "));
    }
    items.retain(|a| a["state"] == "failed");
    for (item, path) in items.iter_mut().zip(paths) {
        item["path"] = serde_json::json!(path);
    }
}
