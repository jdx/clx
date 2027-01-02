use super::invalid;
use clx::execution::{
    Blocker, Format,
    protocol::{self, Record},
};
use std::{
    ffi::{OsStr, OsString},
    io,
    path::Path,
    process::Command,
};
pub fn helper(args: Vec<String>) -> io::Result<u8> {
    // A full host pipe must not fail the script invoking a progress helper.
    match emit(args) {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(0),
        result => result,
    }
}

fn emit(args: Vec<String>) -> io::Result<u8> {
    let mut args = args.into_iter();
    let cmd = args.next().unwrap();
    let mut next = || args.next().ok_or_else(|| invalid("missing argument"));
    if cmd == "metrics" {
        let id = next()?;
        let message = next()?;
        let mut counters = protocol::Metrics::new();
        for pair in args {
            let (name, value) = pair
                .split_once('=')
                .ok_or_else(|| invalid("expected NAME=COUNT"))?;
            if counters.insert(name.into(), number(value)?).is_some() {
                return Err(invalid("duplicate metric"));
            }
        }
        let frame = protocol::Frame::message(&id, &message, counters);
        if !protocol::valid_id(&id) || frame.metrics.is_empty() || !frame.valid() {
            return Err(invalid("invalid metrics"));
        }
        frame.send()?;
        return Ok(0);
    }
    if cmd == "finish" {
        use protocol::Completion;
        let id = next()?;
        let mut rest: Vec<_> = args.collect();
        let log = match rest.iter().position(|arg| arg == "--log") {
            Some(i) if i + 2 == rest.len() => {
                let log = std::path::absolute(rest.pop().unwrap())?;
                rest.pop();
                Some(log)
            }
            Some(_) => return Err(invalid("expected --log FILE at the end")),
            None => None,
        };
        let mut args = rest.into_iter();
        let result = match args.next().as_deref() {
            None | Some("success") => Completion::Success,
            Some("failure") => Completion::Failure,
            Some("cached") => Completion::Cached,
            Some("skipped") => Completion::Skipped,
            Some("cancelled") => Completion::Cancelled,
            _ => return Err(invalid("invalid outcome")),
        };
        if !protocol::valid_id(&id) || args.next().is_some() {
            return Err(invalid("expected a valid activity ID and optional outcome"));
        }
        match log {
            Some(log) => protocol::finish_with_log(&id, result, &log)?,
            None => protocol::Frame::finish(&id, result).send()?,
        }
        return Ok(0);
    }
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
pub fn run(args: Vec<OsString>) -> io::Result<i32> {
    let mut args = args.into_iter();
    let mut format = None;
    let mut pty = false;
    let mut rex = std::env::var("CLX_REX").as_deref() == Ok("1");
    let mut events = None;
    #[cfg(unix)]
    let mut history = clx::execution::recording::enabled();
    #[cfg(windows)]
    let mut history = false;
    loop {
        match args.next().as_deref().and_then(OsStr::to_str) {
            Some("--") => break,
            Some("--pty") => pty = true,
            Some("--history") => history = true,
            Some("--rex") => rex = true,
            Some("--events") => {
                events = Some(args.next().ok_or_else(|| invalid("expected event file"))?)
            }
            Some("--format") => {
                format = match args.next().as_deref().and_then(OsStr::to_str) {
                    Some("auto") => None,
                    Some("agent") => Some(Format::Agent),
                    Some("ci") => Some(Format::Ci),
                    Some("jsonl") => Some(Format::Jsonl),
                    Some("terminal") => Some(Format::Terminal),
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
    let format = format.unwrap_or_else(|| {
        if pty {
            Format::Terminal
        } else {
            Format::detect()
        }
    });
    let program = args
        .next()
        .ok_or_else(|| invalid("missing command after --"))?;
    let label = Path::new(&program)
        .file_name()
        .unwrap_or(&program)
        .to_string_lossy()
        .into_owned();
    #[cfg(windows)]
    {
        let mut command = Command::new(program);
        command.args(args);
        if pty || history {
            return Err(invalid(
                "use --format jsonl --events FILE on Windows without --pty or --history",
            ));
        }
        clx::execution::windows::run(command, label, format, rex, events)
    }
    #[cfg(unix)]
    {
        let mut host = clx::execution::Host::new(label)
            .format(format)
            .rex(rex)
            .history(history);
        if let Some(path) = events {
            host = host.events(path);
        }
        if pty {
            host.run_pty(std::env::current_exe()?, program, args)
                .map(i32::from)
        } else {
            let mut command = Command::new(program);
            command.args(args);
            host.run(command).map(i32::from)
        }
    }
}

/// Inspect a live or finished snapshot file without consuming the worker's
/// streams. A writer may be between the payload and its terminating newline.
pub fn inspect(mut args: impl Iterator<Item = OsString>) -> io::Result<u8> {
    let path = args
        .next()
        .ok_or_else(|| invalid("expected snapshot file or --last"))?;
    let path = super::runs::recording::resolve(Path::new(&path))?;
    let (mut json, mut failures, mut slowest) = (false, false, None);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--json") if !json => json = true,
            Some("--failures") if !failures && slowest.is_none() => failures = true,
            Some("--slowest") if slowest.is_none() && !failures => {
                slowest = Some(
                    args.next()
                        .and_then(|v| v.to_str()?.parse::<usize>().ok())
                        .filter(|n| (1..=128).contains(n))
                        .ok_or_else(|| invalid("expected --slowest 1..128"))?,
                );
            }
            _ => {
                return Err(invalid(
                    "usage: clx inspect FILE [--failures | --slowest N] [--json]",
                ));
            }
        }
    }
    let mut data = super::runs::latest(&path)?;
    if let Some(n) = slowest {
        data["report"]["slowest"] = super::runs::slowest(&data, n).into();
    }
    let metrics: Vec<_> = data["activities"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| {
            a["metrics"].is_object()
                || matches!(
                    a["result"].as_str(),
                    Some("skipped" | "cached" | "cancelled")
                )
        })
        .take(32)
        .map(|a| {
            serde_json::json!({
                "id": a["id"], "label": a["label"], "metrics": a["metrics"], "result": a["result"]
            })
        })
        .collect();
    if !metrics.is_empty() {
        data["report"]["measurements"] = metrics.into();
    }
    let focus = data["focus_id"].as_u64();
    let stalls = data["report"]["stalls"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["id"].as_u64())
        .collect::<std::collections::HashSet<_>>();
    data["dependencies"] = clx::execution::explain::diagnosis(&data);
    let action = super::runs::action(&data);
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
        for m in data["report"]["measurements"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let counters = m["metrics"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| format!("{}={}", label(&serde_json::json!(k)), v))
                .collect::<Vec<_>>()
                .join("  ");
            println!(
                "{}  {}  {counters}",
                label(&m["label"]),
                label(&m["result"])
            );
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
            println!("{}  {}", super::runs::duration(a), label(&a["path"]));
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
