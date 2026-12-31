#[cfg(unix)]
mod commands;
use clx_prototype::{Run, State, demo, render};
use std::{
    env,
    io::{self, IsTerminal, Write},
    process::ExitCode,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const HELP: &str = "clx run [--format terminal|ci|agent] [--events FILE] -- COMMAND [ARGS...]
clx start --id ID [--parent ID] [--total N] [--unit UNIT] LABEL
clx advance ID [BY] | progress ID DONE TOTAL | message ID TEXT
clx finish ID [success|failure]

Unix hosts and helpers use the inherited CLX/1 pipe. Helpers are silent without a host.

clx demo <fleet|install|build|check> [options]

Replay a synthetic run. No commands execute and no prompts read input.

  --format auto|terminal|ci|agent|jsonl   Default auto
  --at SECONDS    Show a single snapshot at simulated time
  --speed FACTOR  Simulated seconds per second (default 10 in a TTY)
  --rex           Send simulated OSC 7501 status to an interactive terminal
  --help          Print this help

Human views use stderr. JSONL snapshots use stdout. The check fixture exits 1.";
static CANCELLED: AtomicBool = AtomicBool::new(false);

use clx_prototype::{Format, auto};

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

fn run() -> io::Result<u8> {
    #[cfg(unix)]
    match env::args_os()
        .nth(1)
        .as_deref()
        .and_then(std::ffi::OsStr::to_str)
    {
        Some("run") => return commands::run(env::args_os().skip(2).collect()),
        Some("start" | "progress" | "advance" | "message" | "finish") => {
            return commands::helper(env::args().skip(1).collect());
        }
        _ => {}
    }
    let mut args = env::args().skip(1).peekable();
    if args.peek().is_none() || env::args().skip(1).any(|s| s == "--help" || s == "-h") {
        println!("{HELP}");
        return Ok(0);
    }
    if args.next().as_deref() != Some("demo") {
        return Err(invalid("expected demo"));
    }
    let name = args.next().ok_or_else(|| invalid("choose a scenario"))?;
    let trace = demo::scenario(&name).ok_or_else(|| invalid("unknown scenario"))?;
    let end = trace.0.last().unwrap().0;
    let tty = io::stderr().is_terminal() && env::var("TERM").as_deref() != Ok("dumb");
    let default = auto(tty, mise_agent_env::is_agent(), is_ci::cached());
    let mut format = default;
    let mut at = None;
    let mut speed = None;
    let mut rex = false;
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| invalid("missing option value"));
        match arg.as_str() {
            "--format" => {
                format = match value()?.as_str() {
                    "auto" => default,
                    "terminal" => Format::Terminal,
                    "ci" => Format::Ci,
                    "agent" => Format::Agent,
                    "jsonl" => Format::Jsonl,
                    _ => return Err(invalid("unknown format")),
                }
            }
            "--speed" => {
                speed = Some(
                    value()?
                        .parse::<u32>()
                        .ok()
                        .filter(|n| (1..=1000).contains(n))
                        .ok_or_else(|| invalid("speed must be 1..1000"))?,
                )
            }
            "--at" => {
                at = Some(
                    value()?
                        .parse::<u32>()
                        .ok()
                        .filter(|n| *n <= end)
                        .ok_or_else(|| invalid(&format!("time must be 0..{end}")))?,
                )
            }
            "--rex" => rex = true,
            _ => return Err(invalid("unknown option")),
        }
    }
    let live = format == Format::Terminal && tty && at.is_none();
    if rex && !live {
        return Err(invalid("--rex requires a live terminal replay"));
    }
    if live {
        ctrlc::set_handler(|| CANCELLED.store(true, Ordering::Relaxed))
            .map_err(io::Error::other)?;
    }
    let speed = speed.or(live.then_some(10));
    let mut events = trace.0.into_iter().peekable();
    let mut run = Run::default();
    let mut prev = 0;
    let mut last_rex = String::new();
    let mut last_state = None;
    let mut last_phase = None;
    let mut last_sequence = 0;
    let mut last_tick = 0;
    let mut stderr = io::stderr().lock();
    let term = console::Term::stderr();
    for t in at.unwrap_or(0)..=at.unwrap_or(end) {
        while events.peek().is_some_and(|(when, _)| *when <= t) {
            let (when, event) = events.next().unwrap();
            run.apply(when, event);
        }
        if CANCELLED.load(Ordering::Relaxed) {
            write!(stderr, "{}", render::repaint(prev, &[]))?;
            if rex {
                write!(stderr, "\x1b]7501;state=idle:app=clx\x1b\\")?;
            }
            writeln!(stderr, "demo cancelled")?;
            return Ok(130);
        }
        let focus = run.focus();
        let state = (focus.id, focus.state);
        let phase = match &run.root().count {
            Some(count) => (Some(count.unit.clone()), count.total),
            None => (None, run.root().changed_at as u64),
        };
        let transition = last_state != Some(state) || last_phase.as_ref() != Some(&phase);
        last_phase = Some(phase);
        last_state = Some(state);
        let line = render::plain(&run, t);

        let cadence = if format == Format::Agent { 30 } else { 10 };
        let milestone =
            transition || t == end || (t - last_tick >= cadence && run.sequence != last_sequence);
        match format {
            Format::Terminal if live => {
                let (height, width) = term.size();
                let lines = render::frame(
                    &run,
                    t,
                    width.into(),
                    height.into(),
                    console::colors_enabled_stderr(),
                );
                if rex {
                    let status = render::rex(&run);
                    if status != last_rex {
                        write!(stderr, "{status}")?;
                        last_rex = status;
                    }
                }
                write!(stderr, "{}", render::repaint(prev, &lines))?;
                prev = lines.len();
                if t == end {
                    writeln!(stderr)?;
                }
                stderr.flush()?;
            }
            Format::Terminal if at.is_some() || t == end => {
                let (height, width) = term.size();
                for row in render::frame(&run, t, width.into(), height.into(), false) {
                    writeln!(stderr, "{row}")?;
                }
            }
            Format::Jsonl if milestone => {
                writeln!(io::stdout().lock(), "{}", render::snapshot(&run, t))?
            }
            Format::Ci | Format::Agent if milestone => writeln!(stderr, "{line}")?,
            _ => {}
        }
        if milestone {
            last_sequence = run.sequence;
            last_tick = t;
        }
        if at.is_none()
            && t < end
            && let Some(factor) = speed
        {
            std::thread::sleep(Duration::from_secs_f64(1.0 / f64::from(factor)));
        }
    }
    Ok(u8::from(run.root().state == State::Failed))
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code.into(),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("clx: {e}\nTry clx --help");
            2.into()
        }
    }
}

#[test]
fn pty_is_not_evidence_of_a_person() {
    assert_eq!(auto(true, true, false), Format::Agent);
    assert_eq!(auto(true, false, true), Format::Ci);
    assert_eq!(auto(false, false, false), Format::Ci);
    assert_eq!(auto(true, false, false), Format::Terminal);
}
