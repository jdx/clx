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
    let mut rex = false;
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
    let json = match args.next().as_deref().and_then(OsStr::to_str) {
        None => false,
        Some("--json") => true,
        _ => return Err(invalid("usage: clx inspect FILE [--json]")),
    };
    if args.next().is_some() {
        return Err(invalid("unexpected argument"));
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
    if let Some(items) = data["activities"].as_array_mut() {
        // Keep failures, blockers and the focused operation ahead of routine work.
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
        let omitted = items.len().saturating_sub(32);
        items.truncate(32);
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
                label(&a["label"]),
                detail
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
