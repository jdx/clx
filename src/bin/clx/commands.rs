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
