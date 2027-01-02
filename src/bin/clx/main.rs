#[cfg(any(unix, windows))]
mod agents;
#[cfg(any(unix, windows))]
mod commands;
#[cfg(any(unix, windows))]
mod runs;
use clx::execution::{Run, State, demo, render};
use std::{
    env,
    io::{self, IsTerminal, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const HELP: &str = "clx — one progress display for a process tree

Usage
  clx run [--pty] [--history] [--format MODE] [--events FILE] [--rex] -- COMMAND [ARGS...]
  clx ps [--json]
  clx ls [--all] [--json]
  clx failure [FILE|ID|--last] [--lines N] [--json]
  clx inspect FILE|ID|--last [--failures | --slowest N] [--json]
  clx watch [FILE|ID|--last] [--until blocked,failed,stalled,waiting,quiet,finished] [--json]
  clx replay [FILE|ID|--last] [--json]
  clx explain [FILE|ID|--last] [BASELINE] [--json]
  clx compare [--last --previous] [--json]
  clx demo <fleet|install|build|check> [--at SECONDS] [--speed FACTOR] [--format MODE] [--rex]

Report progress from a child
  clx start --id ID [--parent ID] [--total N] [--unit UNIT] LABEL
  clx advance ID [BY]
  clx progress ID DONE TOTAL
  clx message ID TEXT
  clx waiting ID DEPENDENCY
  clx blocked ID auth|permission|question
  clx resume ID
  clx retry ID
  clx reset ID
  clx metrics ID MESSAGE NAME=COUNT...
  clx finish ID [success|failure|cached|skipped|cancelled] [--log FILE]

Options
  --format MODE  auto (default), terminal, ci, agent or jsonl
  --pty          Give an interactive Unix child a controlling terminal
  --history      Keep private progress snapshots here (also CLX_HISTORY=1)
  --events FILE  Save worker records to a new file, or snapshots in jsonl mode
  --rex          Send OSC 7501 status on a live terminal (also CLX_REX=1 for run)
  --failures     Expand failed activity paths and their last messages
  --at SECONDS   Inspect one instant of a demo without waiting
  --speed FACTOR Replay a demo at 1 to 1000 times normal speed
  -V, --version  Print the installed version
  -h, --help     Show this help

Run and helpers use the CLX/1 channel on Unix and Windows. Standalone helpers are silent.
Progress goes to stderr. Live jsonl requires --events FILE so stdout stays
available to the command. Demos use synthetic data and emit JSONL on stdout.
The check demo intentionally exits 1.";
static CANCELLED: AtomicBool = AtomicBool::new(false);

use clx::execution::Format;

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

fn run() -> io::Result<i32> {
    let mut argv = env::args_os().skip(1);
    let cmd = argv.next();
    #[cfg(unix)]
    if cmd.as_deref() == Some(std::ffi::OsStr::new("__pty-job")) {
        let mut job =
            std::process::Command::new(argv.next().ok_or_else(|| invalid("missing PTY job"))?);
        job.args(argv);
        return clx::execution::Host::run_pty_job(job).map(i32::from);
    }
    if matches!(
        cmd.as_deref().and_then(|s| s.to_str()),
        Some("-V" | "--version")
    ) {
        println!("clx {}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }
    if cmd.is_none()
        || matches!(
            cmd.as_deref().and_then(|s| s.to_str()),
            Some("-h" | "--help" | "help")
        )
        || matches!(
            argv.next().as_deref().and_then(|s| s.to_str()),
            Some("-h" | "--help")
        )
    {
        println!("{HELP}");
        return Ok(0);
    }
    #[cfg(any(unix, windows))]
    match env::args_os()
        .nth(1)
        .as_deref()
        .and_then(std::ffi::OsStr::to_str)
    {
        Some(c @ ("explain" | "ls" | "watch" | "compare" | "replay" | "ps" | "failure")) => {
            return runs::run(c, env::args_os().skip(2)).map(i32::from);
        }
        Some("inspect") => return commands::inspect(env::args_os().skip(2)).map(i32::from),
        Some("run") => return commands::run(env::args_os().skip(2).collect()),
        Some(
            "metrics" | "start" | "progress" | "advance" | "message" | "finish" | "waiting"
            | "blocked" | "retry" | "reset" | "resume",
        ) => {
            return commands::helper(
                env::args_os()
                    .skip(1)
                    .map(|arg| {
                        arg.into_string()
                            .map_err(|_| invalid("expected UTF-8 arguments"))
                    })
                    .collect::<io::Result<_>>()?,
            )
            .map(i32::from);
        }
        _ => {}
    }
    #[cfg(not(any(unix, windows)))]
    if cmd.as_deref() != Some(std::ffi::OsStr::new("demo")) {
        return Err(invalid("live commands require a Unix progress pipe"));
    }
    let mut args = env::args_os()
        .skip(1)
        .map(|s| s.to_string_lossy().into_owned())
        .peekable();
    if env::args_os().skip(1).any(|s| s == "--help" || s == "-h") {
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
    let default = Format::detect();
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
    let mut screen = render::Screen::default();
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
            if !screen.is_empty() {
                write!(stderr, "{}", screen.redraw(Vec::new(), term.size()))?;
            }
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
        let line = if format == Format::Ci {
            render::ci(&run, t)
        } else {
            render::plain(&run, t)
        };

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
                write!(stderr, "{}", screen.redraw(lines, (height, width)))?;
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
    Ok(i32::from(run.root().state == State::Failed))
}

fn main() {
    let code = match run() {
        Ok(code) => code,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(e) => {
            let _ = writeln!(io::stderr(), "clx: {e}\nTry clx --help");
            2
        }
    };
    std::process::exit(code);
}

#[test]
fn pty_is_not_evidence_of_a_person() {
    assert_eq!(Format::select(true, true, false), Format::Agent);
    assert_eq!(Format::select(true, false, true), Format::Ci);
    assert_eq!(Format::select(false, false, false), Format::Ci);
    assert_eq!(Format::select(true, false, false), Format::Terminal);
}
