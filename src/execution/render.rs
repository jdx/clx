use super::{Activity, Blocker, Run, State};
use console::{measure_text_width as width, truncate_str};
use serde_json::{Value, json};
use unicode_segmentation::UnicodeSegmentation;

fn time(t: u32) -> String {
    format!("{}:{:02}", t / 60, t % 60)
}

fn blocker_reason(kind: Blocker) -> &'static str {
    match kind {
        Blocker::Permission => "needs permission",
        Blocker::Auth => "needs sign-in",
        Blocker::Question => "needs an answer",
    }
}

fn summary(a: &Activity) -> String {
    match &a.count {
        None => a.detail.clone(),
        Some(c) if c.unit == "bytes" => {
            if c.done == c.total && !a.detail.is_empty() {
                return a.detail.clone();
            }
            let (scale, unit) = match c.total {
                1_073_741_824.. => (1_073_741_824., "GiB"),
                1_048_576.. => (1_048_576., "MiB"),
                1024.. => (1024., "KiB"),
                _ => (1., "B"),
            };
            format!(
                "{:.1}/{:.1} {unit}  {}",
                c.done as f64 / scale,
                c.total as f64 / scale,
                a.detail
            )
            .trim_end()
            .to_owned()
        }
        Some(c) if a.detail.is_empty() => format!("{}/{} {}", c.done, c.total, c.unit)
            .trim_end()
            .to_owned(),
        Some(c) if c.unit == "MB" => format!("{:>3}/{:<3} MB  {}", c.done, c.total, a.detail),
        Some(c) => format!("{}/{} {}  {}", c.done, c.total, c.unit, a.detail),
    }
}

fn status(run: &Run, t: u32) -> String {
    let a = run.focus();
    let mut line = format!("{}  {}", a.label, summary(a)).trim_end().to_owned();
    if let State::Blocked { kind } = a.state {
        line.push_str(" · ");
        line.push_str(blocker_reason(kind));
    }
    if let State::Waiting { on } = a.state {
        let dependency = &run.activities[&on];
        line.push_str(&format!(
            " · {} {} · unchanged {}s",
            dependency.label,
            summary(dependency),
            t - dependency.changed_at
        ));
    }
    if a.id == run.root().id
        && a.state == State::Running
        && let Some(child) = run
            .activities
            .values()
            .filter(|item| item.state == State::Running && item.parent.is_some())
            .max_by_key(|item| (item.changed_at, run.depth(item)))
    {
        line.push_str(format!(" · {} {}", child.label, summary(child)).trim_end());
    }
    if a.id != run.root().id {
        let mut path = vec![line];
        let mut parent = a.parent;
        while let Some(id) = parent {
            let ancestor = &run.activities[&id];
            path.push(ancestor.label.clone());
            parent = ancestor.parent;
        }
        path.reverse();
        path.join(" · ")
    } else {
        line
    }
}

const BAR: usize = 15;

/// One line for a log that can only be appended to, with a bar where the total is known.
pub fn ci(run: &Run, t: u32) -> String {
    match run.percent() {
        Some(percent) => {
            let filled = usize::from(percent.min(100)) * BAR / 100;
            let bar = "█".repeat(filled) + &"░".repeat(BAR - filled);
            line(run, t, &format!("{bar} {percent:>3}%  "))
        }
        None => plain(run, t),
    }
}

pub fn plain(run: &Run, t: u32) -> String {
    line(run, t, "")
}

fn line(run: &Run, t: u32, bar: &str) -> String {
    let tag = match run.focus().state {
        State::Running => "running",
        State::Waiting { .. } => "waiting",
        State::Blocked { .. } => "blocked",
        State::Done => "done",
        State::Failed => "failed",
    };
    format!("{}  {tag:<7}  {bar}{}", time(t), status(run, t))
}

/// Snapshot for a simulated timeline.
pub fn snapshot(run: &Run, t: u32) -> Value {
    snapshot_data(run, t, true)
}

/// Versioned, machine-readable state of a live command.
pub fn live_snapshot(run: &Run, t: u32) -> Value {
    snapshot_data(run, t, false)
}

fn snapshot_data(run: &Run, t: u32, simulated: bool) -> Value {
    let focus = run.focus();
    let schema = if simulated {
        "clx.demo.v1"
    } else {
        "clx.run.v1"
    };
    let requires_human = !matches!(run.root().state, State::Done | State::Failed)
        && run
            .activities
            .values()
            .any(|activity| matches!(activity.state, State::Blocked { .. }));
    let mut data = json!({"schema":schema,"simulated":simulated,"seq":run.sequence,
        "elapsed_s":t,"run":run.root(),"focus_id":focus.id,
        "requires_human":requires_human,
        "activities":run.activities.values().filter(|a|a.parent.is_some() && (!simulated || a.state!=State::Done)).collect::<Vec<_>>()});
    if let State::Waiting { on } = focus.state {
        data["unchanged_s"] = json!(t - run.activities[&on].changed_at);
    }
    data
}

fn tint(s: &str, code: &str, color: bool) -> String {
    if color {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.into()
    }
}

fn row_detail(run: &Run, a: &Activity, t: u32) -> String {
    let detail = summary(a);
    if let State::Waiting { on } = a.state {
        let dep = &run.activities[&on];
        let wait = format!("{} idle {}s", dep.label, t.saturating_sub(dep.changed_at));
        if detail.is_empty() {
            wait
        } else {
            format!("{wait} · {detail}")
        }
    } else {
        detail
    }
}

fn row(run: &Run, a: &Activity, t: u32, tick: usize, cols: usize, color: bool) -> String {
    let (icon, code) = match a.state {
        State::Done => ("✓", "32"),
        State::Failed => ("×", "31"),
        State::Blocked { .. } => ("!", "33"),
        State::Waiting { .. } => ("…", "33"),
        State::Running => (["◜", "◝", "◞", "◟"][tick % 4], "36"),
    };
    let root = a.parent.is_none();
    let indent = "  ".repeat(run.depth(a).min(3));
    let label = format!("{indent}{icon} {}", a.label);
    let head = if root {
        format!("{label}  {}", time(t))
    } else {
        label
    };
    let mut detail = row_detail(run, a, t);
    if let State::Blocked { kind } = a.state
        && detail.is_empty()
    {
        detail = blocker_reason(kind).into();
    }
    // Long project paths should not push a reason or measurement off screen.
    // Leave at least a marker and a short job name, even when deeply nested.
    let reserve = if cols >= 18 && (!matches!(a.state, State::Running) || a.count.is_some()) {
        width(&detail).min(cols / 2)
    } else {
        0
    };
    let limit = if reserve == 0 {
        cols
    } else {
        cols - reserve - 2
    };
    let head = truncate_str(&head, limit, "…");
    let remaining = cols.saturating_sub(width(&head) + 2);
    let mut line = tint(
        &head,
        if root && a.state == State::Running {
            "1;36"
        } else {
            code
        },
        color,
    );
    if remaining == 0 || detail.is_empty() {
        return line;
    }
    let mut content = truncate_str(&detail, remaining, "…").into_owned();
    if matches!(a.state, State::Blocked { .. } | State::Waiting { .. }) {
        content = tint(&content, "33", color);
    }
    if let Some(c) = &a.count
        && a.state == State::Running
        && c.total > 0
        && !(c.unit == "bytes" && c.done == c.total && !a.detail.is_empty())
        && remaining >= width(&detail) + 10
    {
        let n = (remaining - width(&detail) - 2).min(if root { 20 } else { 12 });
        let filled = (c.done.min(c.total) as u128 * n as u128 / c.total as u128) as usize;
        let bar = format!(
            "{}{}",
            tint(&"━".repeat(filled), "32", color),
            tint(&"─".repeat(n - filled), "2", color)
        );
        content = format!("{bar}  {detail}");
    }
    line.push_str(&" ".repeat(remaining + 2 - width(&content)));
    line.push_str(&content);
    line
}

// Keep the job and reason readable first. Only count ancestors actually
// represented on this line, and never include a completed job in the tally.
fn compact_focus(
    run: &Run,
    t: u32,
    path: &[&Activity],
    cols: usize,
    color: bool,
) -> (String, usize) {
    let focus = path[0];
    let (icon, reason, code) = match focus.state {
        State::Blocked { kind } => ("!", blocker_reason(kind), "33"),
        State::Waiting { .. } => ("…", "waiting", "33"),
        State::Failed => ("×", "failed", "31"),
        _ => unreachable!("only exceptional states receive focus"),
    };
    let budget = cols.saturating_sub(6 + width(reason)).max(1);
    let mut line = format!(
        "  {icon} {}  {reason}",
        truncate_str(&focus.label, budget, "…")
    );
    let detail = row_detail(run, focus, t);
    if !detail.is_empty() && detail != reason {
        line.push_str(" · ");
        line.push_str(&detail);
    }
    let mut represented = 1;
    for parent in &path[1..] {
        let available = cols.saturating_sub(width(&line) + 3);
        if available < 2 {
            break;
        }
        line.push_str(" ‹ ");
        line.push_str(&truncate_str(&parent.label, available, "…"));
        represented += usize::from(parent.state != State::Done);
        if width(&parent.label) > available {
            break;
        }
    }
    (
        tint(&truncate_str(&line, cols, "…"), code, color),
        represented,
    )
}

/// Reserve a column to avoid auto-wrap. Completed children leave the live area.
pub fn frame(run: &Run, t: u32, columns: usize, rows: usize, color: bool) -> Vec<String> {
    frame_at(run, t, t as usize, columns, rows, color)
}

pub fn frame_at(
    run: &Run,
    t: u32,
    tick: usize,
    columns: usize,
    rows: usize,
    color: bool,
) -> Vec<String> {
    let cols = columns.saturating_sub(1).max(1);
    let root = run.root();
    if matches!(root.state, State::Failed | State::Done) {
        // Diagnostics survive completion, even at narrow widths.
        let focus = run.focus();
        let (mark, code) = if root.state == State::Done {
            ("✓", "32")
        } else {
            ("×", "31")
        };
        let headline = format!("{mark} {}  {}", root.label, time(t));
        let mut lines = vec![tint(&truncate_str(&headline, cols, "…"), code, color)];
        let result = if focus.id == root.id {
            summary(root)
        } else {
            format!("{} · {}", focus.label, summary(focus))
        };
        let mut line = String::new();
        for word in result.split_whitespace() {
            if !line.is_empty() && width(&line) + 1 + width(word) > cols {
                lines.push(line);
                line = String::new();
            }
            if !line.is_empty() {
                line.push(' ');
            }
            for cluster in word.graphemes(true) {
                if !line.is_empty() && width(&line) + width(cluster) > cols {
                    lines.push(std::mem::take(&mut line));
                }
                line.push_str(cluster);
            }
        }
        if !line.is_empty() {
            lines.push(line);
        }
        return lines;
    }
    let mut out = vec![row(run, root, t, tick, cols, color)];
    let cap = rows.saturating_sub(2).min((rows / 4).clamp(6, 14));
    let mut active: Vec<_> = run
        .activities
        .values()
        .filter(|a| a.parent.is_some() && a.state != State::Done)
        .collect();
    // Keep a parent immediately above its nested work.
    active.sort_by_key(|a| {
        let mut key = vec![a.id];
        let mut parent = a.parent;
        while let Some(id) = parent {
            key.push(id);
            parent = run.activities[&id].parent;
        }
        key.reverse();
        key
    });
    let show = if active.len() > cap {
        if cap == 1 { 1 } else { cap.saturating_sub(1) }
    } else {
        active.len()
    };
    let total = active.len();
    let focus = run.focus();
    let mut compact = None;
    if show > 0 && focus.id != root.id {
        // Select the entire focused path first, then fill spare rows in
        // tree order. Never indent a hidden branch under another parent.
        let path: Vec<_> =
            std::iter::successors(Some(focus), |a| a.parent.map(|id| &run.activities[&id]))
                .take_while(|a| a.id != root.id)
                .collect();
        if path.len() > show || path.iter().any(|a| a.state == State::Done) {
            compact = Some(compact_focus(run, t, &path, cols, color));
            // The focus is now a standalone line. Only show independent
            // top-level siblings so no child appears under the wrong job.
            active.retain(|a| a.parent == Some(root.id) && !path.iter().any(|p| p.id == a.id));
            active.truncate(show - 1);
        } else {
            let mut spare = show - path.len();
            active.retain(|a| {
                if path.iter().any(|p| p.id == a.id) {
                    return true;
                }
                if spare == 0 {
                    return false;
                }
                spare -= 1;
                true
            });
        }
    } else {
        active.truncate(show);
    }
    let mut represented = active.len();
    for a in active {
        out.push(row(run, a, t, tick, cols, color));
    }
    if let Some((line, count)) = compact {
        out.push(line);
        represented += count;
    }
    if total > represented && out.len() <= cap {
        out.push(
            truncate_str(
                &format!("  + {} more active", total - represented),
                cols,
                "…",
            )
            .into_owned(),
        );
    }
    out
}

// Only fixed state names cross the terminal metadata boundary. No command text.
pub fn rex(run: &Run) -> String {
    let state = match run.focus().state {
        State::Running | State::Waiting { .. } => "working",
        State::Blocked {
            kind: Blocker::Auth,
        } => "blocked:kind=auth",
        State::Blocked {
            kind: Blocker::Question,
        } => "blocked:kind=question",
        State::Blocked {
            kind: Blocker::Permission,
        } => "blocked:kind=permission",
        State::Done => "done",
        State::Failed => "error",
    };
    let mut fields = format!("state={state}:app=clx");
    if state == "working"
        && let Some(percent) = run.percent()
    {
        fields.push_str(&format!(":progress={percent}"));
    }
    format!("\x1b]7501;{fields}\x1b\\")
}

/// Tracks the visible frame, including reflow when the terminal narrows.
/// Keep one instance per terminal and clear it before printing other output.
#[derive(Default)]
pub struct Screen {
    lines: Vec<String>,
    columns: u16,
}

impl Screen {
    /// Replace the frame at the current terminal size (rows, columns).
    /// Pass an empty vector to erase the frame before a diagnostic.
    pub fn redraw(&mut self, lines: Vec<String>, (rows, columns): (u16, u16)) -> String {
        let previous = if self.columns == columns {
            self.lines.len()
        } else {
            self.lines
                .iter()
                .map(|line| crate::progress::rendered_height(line, columns.into()).max(1))
                .sum()
        };
        let output = repaint(previous.min(rows.into()), &lines);
        self.columns = columns;
        self.lines = lines;
        output
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

/// The cursor starts on the first available line, and ends on the last live row.
/// Never clear unrelated lines above this frame.
pub fn repaint(previous: usize, lines: &[String]) -> String {
    let mut s = String::from("\x1b[?2026h\r");
    if previous > 1 {
        s.push_str(&format!("\x1b[{}A", previous - 1));
    }
    for i in 0..previous.max(lines.len()) {
        if i > 0 {
            s.push_str("\r\n");
        }
        s.push_str("\x1b[2K");
        if let Some(line) = lines.get(i) {
            s.push_str(line);
        }
    }
    if previous > lines.len().max(1) {
        s.push_str(&format!("\x1b[{}A", previous - lines.len().max(1)));
    }
    s.push_str("\x1b[?2026l");
    s
}
