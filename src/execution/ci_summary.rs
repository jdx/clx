//! A GitHub Actions job summary of a finished run: what failed, what took the time and
//! what got slower than usual.
//!
//! It is off by default. [`write`] does nothing unless `CLX_SUMMARY=1` and GitHub gave the
//! step a summary file. Only the outermost host may call it, since it displays the whole run.
//! Everything shown comes from public activity labels, details and timings.
use super::{
    explain::{comparable_runs, explain},
    snapshot::{elapsed_ms, entries, failures, parse, path_components, paths, slowest, text},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Earlier runs to compare with, and how many it takes to say what is usual.
const BASELINES: usize = 10;
const ENOUGH: usize = 3;
const KEEP_FILES: usize = 200;
const MAX_FILE: u64 = 8 * 1024 * 1024;

/// The summary file to append to, if summaries are on.
pub fn target() -> Option<PathBuf> {
    (env::var("CLX_SUMMARY").as_deref() == Ok("1"))
        .then(|| env::var_os("GITHUB_STEP_SUMMARY"))
        .flatten()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

/// Append a summary of `data`, a snapshot that [`finish`](super::snapshot::finish) has
/// marked as ended. With `CLX_SUMMARY_HISTORY` naming a directory, also compare it with the
/// earlier runs kept there, and add this one if it succeeded.
///
/// Returns whether summaries are on.
pub fn write(data: &Value) -> io::Result<bool> {
    let Some(target) = target() else {
        return Ok(false);
    };
    let history = env::var_os("CLX_SUMMARY_HISTORY")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    let job = env::var("GITHUB_RUN_ID").unwrap_or_default();
    let earlier = history
        .as_deref()
        .map(|dir| earlier(dir, data, &job))
        .unwrap_or_default();
    // What is there already may lack a line end, or be a block that a blank line ends.
    let section = format!("\n\n{}", markdown(data, &earlier));
    fs::File::options()
        .create(true)
        .append(true)
        .open(target)
        .and_then(|mut file| file.write_all(section.as_bytes()))
        .map_err(|e| context("write the job summary", &e))?;
    if let Some(dir) = history
        && data["exit_code"] == 0
    {
        keep(&dir, data, &job).map_err(|e| context("keep this run to compare later ones", &e))?;
    }
    Ok(true)
}

fn context(what: &str, error: &io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("unable to {what}: {error}"))
}

/// For the hosts here. A summary never changes how the command ends.
pub(super) fn write_session(session: &super::protocol::Session, t: u32, exit: i32) {
    if target().is_none() {
        return;
    }
    let mut data = session.snapshot(t);
    super::snapshot::finish(&mut data, exit);
    if let Err(error) = write(&data) {
        let _ = writeln!(io::stderr(), "clx: {error}");
    }
}

fn kept(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("run-") && name.ends_with(".json"))
        })
        .collect();
    files.sort_unstable_by(|a, b| b.cmp(a));
    files
}

// Another step of the same workflow run says nothing about what is usual.
fn earlier(dir: &Path, data: &Value, job: &str) -> Vec<Value> {
    kept(dir)
        .into_iter()
        .filter(|path| fs::metadata(path).is_ok_and(|meta| meta.len() <= MAX_FILE))
        .filter_map(|path| parse(&fs::read(path).ok()?).ok())
        .filter(|old| job.is_empty() || old["github_run_id"] != job)
        .filter(|old| comparable_runs(data, old))
        .take(BASELINES)
        .collect()
}

fn keep(dir: &Path, data: &Value, job: &str) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let mut data = data.clone();
    data["github_run_id"] = job.into();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = dir.join(format!("run-{now:032x}-{}.json", std::process::id()));
    fs::write(path, data.to_string())?;
    for old in kept(dir).into_iter().skip(KEEP_FILES) {
        let _ = fs::remove_file(old);
    }
    Ok(())
}

/// Describe a finished run in GitHub's Markdown. `earlier` are comparable successful runs.
pub fn markdown(data: &Value, earlier: &[Value]) -> String {
    let mut out = String::new();
    let wall = elapsed_ms(data).unwrap_or(0);
    let exit = data["exit_code"].as_i64().unwrap_or(0);
    let (mark, verb) = if exit == 0 {
        ("✅", "passed in")
    } else {
        ("❌", "failed after")
    };
    let mut line = |s: String| {
        out.push_str(&s);
        out.push('\n');
    };
    line(format!(
        "### {mark} {} {verb} {}\n",
        code(&text(&data["run"]["label"])),
        duration(wall)
    ));
    if exit != 0 {
        let failures = failures(data);
        let names = paths(data);
        for a in failures.iter().take(8) {
            let path = a["id"].as_u64().and_then(|id| names.get(&id));
            let detail = text(&a["detail"]);
            let detail = if detail.is_empty() {
                String::new()
            } else {
                format!(": {}", escape(&detail))
            };
            line(format!(
                "- {} failed{detail}",
                code(path.map_or("", String::as_str))
            ));
        }
        if failures.len() > 8 {
            line(format!("- and {} more", failures.len() - 8));
        }
        line(format!("- Exit code {exit}\n"));
    }
    let slower = slower(data, earlier);
    if !slower.is_empty() {
        line(format!(
            "**Slower than usual**, the median of {} earlier runs\n",
            earlier.len()
        ));
        line("| Step | Usual | Now |\n| --- | ---: | ---: |".into());
        for (path, usual, now) in slower.iter().take(8) {
            line(format!(
                "| {} | {} | {} |",
                code(path),
                duration(*usual),
                duration(*now)
            ));
        }
        line(String::new());
    }
    let (saved, hits, misses, reused) = cache(data);
    let mut cached = vec![];
    if hits + misses > 0 {
        let rate = u128::from(hits) * 100 / u128::from(hits + misses);
        cached.push(format!("{hits} of {} hits ({rate}%)", hits + misses));
    }
    if reused > 0 {
        let steps = if reused == 1 { "step" } else { "steps" };
        cached.push(format!("{reused} {steps} reused"));
    }
    if saved >= 1000 {
        cached.push(format!("about {} of work saved", duration(saved)));
    }
    if !cached.is_empty() {
        line(format!("**Cache** {}\n", cached.join(" · ")));
    }
    let result = explain(data, None);
    let (title, path, key) = if result["critical_path"]["activities"].is_array() {
        (
            "Critical path",
            &result["critical_path"]["activities"],
            "work_ms",
        )
    } else {
        ("Finished last", &result["observed_path"], "elapsed_ms")
    };
    let steps: Vec<_> = path
        .as_array()
        .into_iter()
        .flatten()
        .filter(|step| step[key].as_u64().unwrap_or(0) >= 1000)
        .map(|step| {
            format!(
                "{} {}",
                code(&text(&step["path"])),
                duration(step[key].as_u64().unwrap_or(0))
            )
        })
        .collect();
    if steps.len() > 1 {
        let from = steps.len().saturating_sub(8);
        let more = if from > 0 { "… → " } else { "" };
        line(format!("**{title}** {more}{}\n", steps[from..].join(" → ")));
    }
    let parents: BTreeSet<_> = entries(data).filter_map(|a| a["parent"].as_u64()).collect();
    let waits: BTreeMap<_, _> = entries(data)
        .filter_map(|a| Some((a["id"].as_u64()?, a["wait_ms"].as_u64().unwrap_or(0))))
        .collect();
    let slow: Vec<_> = slowest(data, usize::MAX)
        .into_iter()
        .filter_map(|a| {
            let id = a["id"].as_u64()?;
            let wait = waits.get(&id).copied().unwrap_or(0);
            let work = elapsed_ms(&a)?.saturating_sub(wait);
            (!parents.contains(&id) && work >= 1000).then(|| (work, wait, text(&a["path"])))
        })
        .collect();
    if !slow.is_empty() {
        let mut slow = slow;
        slow.sort_by_key(|row| std::cmp::Reverse(row.0));
        line("<details><summary>Slowest steps</summary>\n".into());
        line("| Step | Worked | Waited |\n| --- | ---: | ---: |".into());
        for (work, wait, path) in slow.iter().take(10) {
            let wait = if *wait >= 1000 {
                duration(*wait)
            } else {
                String::new()
            };
            line(format!("| {} | {} | {wait} |", code(path), duration(*work)));
        }
        line("\n</details>\n".into());
    }
    if result["timing_incomplete"] == true {
        line("_Some timings are missing._\n".into());
    }
    out
}

/// The whole run and its steps that took over 10 seconds and 25% longer than the median.
fn slower(data: &Value, earlier: &[Value]) -> Vec<(String, u64, u64)> {
    // A failed run can stop early or retry, so its times say little.
    if earlier.len() < ENOUGH || data["exit_code"] != 0 {
        return vec![];
    }
    let notable = |usual: u64, now: u64| now > usual + 10_000 && now > usual + usual / 4;
    let median = |mut times: Vec<u64>| {
        times.sort_unstable();
        let (low, high) = (
            times.get(times.len().wrapping_sub(1) / 2),
            times.get(times.len() / 2),
        );
        let (low, high) = (low.copied()?, high.copied()?);
        (times.len() >= ENOUGH).then_some(low + (high - low) / 2)
    };
    let mut rows = vec![];
    let old: Vec<_> = earlier.iter().map(step_times).collect();
    for (path, now) in step_times(data) {
        let usual = median(old.iter().filter_map(|t| t.get(&path).copied()).collect());
        if let Some(usual) = usual.filter(|&usual| notable(usual, now)) {
            rows.push((path.join(" → "), usual, now));
        }
    }
    rows.sort_by_key(|(_, usual, now)| std::cmp::Reverse(now - usual));
    if let Some(now) = elapsed_ms(data)
        && let Some(usual) = median(earlier.iter().filter_map(elapsed_ms).collect())
        && notable(usual, now)
    {
        rows.insert(0, ("Whole run".into(), usual, now));
    }
    rows
}

/// The time each step worked, without its waits. Steps with others inside are left out,
/// since theirs would include what the inner ones waited for.
fn step_times(data: &Value) -> BTreeMap<Vec<String>, u64> {
    let names = path_components(data);
    let around: BTreeSet<_> = entries(data).filter_map(|a| a["parent"].as_u64()).collect();
    let mut times = BTreeMap::new();
    for a in entries(data) {
        if let Some(id) = a["id"].as_u64().filter(|id| !around.contains(id))
            && let (Some(name), Some(ms)) = (names.get(&id), elapsed_ms(a))
        {
            let total: &mut u64 = times.entry(name.clone()).or_default();
            *total = total.saturating_add(ms.saturating_sub(a["wait_ms"].as_u64().unwrap_or(0)));
        }
    }
    times
}

fn cache(data: &Value) -> (u64, u64, u64, usize) {
    let total = |key| {
        entries(data)
            .filter_map(|a| a["metrics"][key].as_u64())
            .fold(0u64, u64::saturating_add)
    };
    let reused = entries(data).filter(|a| a["result"] == "cached").count();
    // Keep the sum of both within range for the rate.
    let count = |key| total(key).min(u64::MAX / 2);
    (total("saved_ms"), count("hits"), count("misses"), reused)
}

fn duration(ms: u64) -> String {
    let s = ms / 1000;
    match (s / 3600, s / 60 % 60, s % 60) {
        (0, 0, 0) => format!("{ms}ms"),
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s}s"),
        (h, m, _) => format!("{h}h {m}m"),
    }
}

/// Labels come from any program in the run. Show them as text, never as markup.
fn escape(label: &str) -> String {
    let mut out = String::new();
    for c in label.chars().take(200) {
        match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | ' ' => out.push(c),
            c if c.is_ascii() => out.push_str(&format!("&#{};", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn code(label: &str) -> String {
    format!("<code>{}</code>", escape(label))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(exit: i32, lint_ms: u64) -> Value {
        json!({"schema": "clx.run.v1", "exit_code": exit, "elapsed_ms": lint_ms + 65_000,
        "run": {"label": "mise run ci"}, "activities": [
            {"id": 2, "parent": 1, "label": "build", "state": "done", "start_ms": 0,
             "elapsed_ms": 65_000, "metrics": {"hits": 9, "misses": 1, "saved_ms": 120_000}},
            {"id": 3, "parent": 1, "label": "lint", "state": "done", "start_ms": 0,
             "elapsed_ms": lint_ms + 65_000, "wait_ms": 65_000, "waited_on": [2]},
            {"id": 4, "parent": 1, "label": "docs", "state": "done", "elapsed_ms": 5,
             "start_ms": 0, "result": "cached"},
        ]})
    }

    #[test]
    fn says_what_got_slower_and_what_the_cache_saved() {
        let old = vec![run(0, 20_000), run(0, 30_000), run(0, 22_000)];
        let text = markdown(&run(0, 60_000), &old);
        assert!(
            text.starts_with("### ✅ <code>mise run ci</code> passed in 2m 5s\n"),
            "{text}"
        );
        assert!(text.contains("the median of 3 earlier runs"), "{text}");
        assert!(
            text.contains("| <code>lint</code> | 22s | 1m 0s |"),
            "{text}"
        );
        assert!(text.contains("| <code>Whole run</code> | 1m 27s | 2m 5s |"));
        assert!(!text.contains("| <code>build</code> | 1m 5s | 1m 5s |"));
        assert!(
            text.contains(
                "**Cache** 9 of 10 hits (90%) · 1 step reused · about 2m 0s of work saved"
            )
        );
        assert!(
            text.contains("**Critical path** <code>build</code> 1m 5s → <code>lint</code> 1m 0s")
        );
        // Two runs are too few to call anything usual, and noise is left out.
        assert!(!markdown(&run(0, 60_000), &old[..2]).contains("Slower"));
        assert!(!markdown(&run(0, 31_000), &old).contains("Slower"));
        // The middle of an even number of runs is between two of them.
        let even: Vec<_> = [10_000, 10_000, 100_000, 100_000]
            .map(|ms| run(0, ms))
            .into();
        let text = markdown(&run(0, 120_000), &even);
        assert!(
            text.contains("| <code>lint</code> | 55s | 2m 0s |"),
            "{text}"
        );
    }

    #[test]
    fn names_the_step_that_failed_and_escapes_labels() {
        let data = json!({"exit_code": 1, "elapsed_ms": 4_000, "run": {"label": "ci"},
        "activities": [
            {"id": 2, "parent": 1, "label": "test", "state": "failed"},
            {"id": 3, "parent": 2, "label": "a|b</code><img>`", "state": "failed",
             "detail": "[1](x) @jdx"},
            {"id": 4, "parent": 1, "label": "lint", "state": "failed", "result": "cancelled"},
        ]});
        let text = markdown(&data, &[]);
        assert!(text.contains("failed after 4s"));
        assert_eq!(text.matches(" failed: ").count(), 1, "{text}");
        assert!(!text.contains("<img>") && !text.contains("a|b") && !text.contains("](x)"));
        assert!(!text.contains("@jdx"), "must not notify anyone");
    }

    #[test]
    fn compares_with_other_workflow_runs_only() {
        let dir = tempfile::tempdir().unwrap();
        let data = run(0, 20_000);
        keep(dir.path(), &data, "1").unwrap();
        keep(dir.path(), &run(0, 21_000), "2").unwrap();
        fs::write(dir.path().join("run-broken.json"), "{").unwrap();
        let found = earlier(dir.path(), &data, "2");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["github_run_id"], "1");
        let mut other = data;
        other["run"]["label"] = json!("mise run docs");
        assert!(earlier(dir.path(), &other, "3").is_empty());
    }
}
