//! Synthetic traces. Time is in simulated seconds. No subprocesses or network.
use crate::{Blocker, Count, Event, State};

#[derive(Default)]
pub struct Trace(pub Vec<(u32, Event)>);

impl Trace {
    fn start(&mut self, t: u32, id: u32, parent: u32, label: &str) {
        self.0.push((
            t,
            Event::Start {
                id,
                parent: (parent != 0).then_some(parent),
                label: label.into(),
            },
        ));
    }
    fn set(&mut self, t: u32, id: u32, state: State, detail: &str, count: Option<Count>) {
        self.0.push((
            t,
            Event::Update {
                id,
                state,
                detail: detail.into(),
                count,
            },
        ));
    }
    fn step(&mut self, t: u32, id: u32, detail: &str) {
        self.set(t, id, State::Running, detail, None)
    }
    fn done(&mut self, t: u32, id: u32, detail: &str) {
        self.set(t, id, State::Done, detail, None)
    }
    fn progress(&mut self, t: u32, id: u32, detail: &str, done: u64, total: u64, unit: &str) {
        self.set(
            t,
            id,
            State::Running,
            detail,
            Some(Count {
                done,
                total,
                unit: unit.into(),
            }),
        );
    }
}

pub fn scenario(name: &str) -> Option<Trace> {
    let mut tr = Trace::default();
    match name {
        "fleet" => fleet(&mut tr),
        "install" => install(&mut tr),
        "build" => build(&mut tr),
        "check" => check(&mut tr),
        _ => return None,
    }
    tr.0.sort_by_key(|e| e.0);
    Some(tr)
}

fn fleet(tr: &mut Trace) {
    tr.start(0, 1, 0, "mise bootstrap");
    tr.progress(0, 1, "batch 1/2", 0, 4, "healthy");
    tr.start(0, 2, 1, "jdx-mini-m4");
    tr.step(0, 2, "resolving brew dependencies");
    tr.start(0, 3, 1, "cedar");
    tr.step(0, 3, "applying system services");
    tr.start(12, 4, 2, "llvm");
    for t in 12..=45 {
        tr.progress(t, 2, "brew", 30 * (t - 12) as u64 / 33, 38, "installed");
        tr.progress(t, 4, "downloading", 182 * (t - 12) as u64 / 33, 312, "MB");
    }
    tr.done(36, 3, "healthy");
    tr.progress(36, 1, "batch 1/2", 1, 4, "healthy");
    tr.set(
        60,
        2,
        State::Waiting { on: 4 },
        "7 dependents waiting",
        Some(Count {
            done: 30,
            total: 38,
            unit: "installed".into(),
        }),
    );
    tr.progress(85, 2, "transfer resumed", 30, 38, "installed");
    for t in 85..=95 {
        tr.progress(t, 4, "downloading", 182 + 13 * (t - 85) as u64, 312, "MB");
    }
    tr.done(96, 4, "installed");
    for t in 96..=103 {
        tr.progress(t, 2, "brew", (t - 65) as u64, 38, "installed");
    }
    tr.step(104, 2, "checking runner health");
    tr.done(111, 2, "healthy");
    tr.progress(111, 1, "batch 2/2", 2, 4, "healthy");
    tr.start(111, 5, 1, "bamboo");
    tr.step(111, 5, "applying files");
    tr.start(111, 6, 1, "elm");
    tr.step(111, 6, "checking services");
    tr.done(118, 5, "healthy");
    tr.progress(118, 1, "batch 2/2", 3, 4, "healthy");
    tr.done(126, 6, "healthy");
    tr.done(126, 1, "4 hosts healthy · 2 batches · llvm paused for 40s");
}

// Aube-style absolute snapshots. Cache hits advance the package count,
// never the number of bytes transferred.
fn install(tr: &mut Trace) {
    tr.start(0, 1, 0, "aube install");
    tr.step(0, 1, "resolving packages");
    let mut transfers = [0u64; 13];
    for (i, label) in [
        "esbuild",
        "typescript",
        "vite",
        "rollup",
        "vue",
        "postcss",
        "vitest",
        "eslint",
    ]
    .iter()
    .enumerate()
    {
        let id = i as u32 + 2;
        tr.start(3, id, 1, label);
        let duration = 5 + i as u32;
        let size = [8, 24, 5, 12, 3, 6, 7, 15][i];
        for (elapsed, bytes) in transfers.iter_mut().enumerate() {
            *bytes += size * (elapsed as u64).min(duration as u64) / duration as u64;
        }
        for t in 0..duration {
            tr.progress(
                3 + t,
                id,
                "fetching",
                u64::from(t) * size / u64::from(duration),
                size,
                "MB",
            );
        }
        tr.done(3 + duration, id, "downloaded");
    }
    for t in 3u32..=15 {
        let downloaded = t.saturating_sub(7);
        let index = (t - 3) as usize;
        let rate = transfers[index] - transfers[index.saturating_sub(1)];
        tr.progress(
            t,
            1,
            &format!("1,276 reused · {rate} MB/s"),
            1276 + downloaded as u64,
            1284,
            "packages",
        );
    }
    tr.step(16, 1, "linking dependencies");
    tr.done(19, 1, "1,284 linked · 1,276 reused · 8 fetched");
}

// jdix-style nested tasks, advancing by bytes or whole items.
fn build(tr: &mut Trace) {
    tr.start(0, 1, 0, "jdix build");
    tr.step(0, 1, "evaluating flake");
    tr.start(2, 2, 1, "substitute");
    tr.progress(2, 1, "building", 0, 2, "items");
    for i in 0..=8 {
        tr.progress(2 + i, 2, "fetching", i as u64 * 8, 64, "MB");
    }
    tr.done(11, 2, "fetched");
    tr.progress(11, 1, "building", 1, 2, "items");
    tr.start(11, 3, 1, "hello");
    tr.step(11, 3, "configuring");
    tr.step(15, 3, "compiling");
    tr.set(
        20,
        3,
        State::Blocked {
            kind: Blocker::Permission,
        },
        "approval required for store setup",
        None,
    );
    tr.step(27, 3, "installing into store");
    tr.done(31, 3, "built");
    tr.done(31, 1, "1 substituted · 1 built");
}

fn check(tr: &mut Trace) {
    tr.start(0, 1, 0, "mise run ci");
    tr.start(0, 2, 1, "hk check");
    tr.progress(0, 2, "running checks", 0, 3, "checks");
    for (id, name) in [(3, "rustfmt"), (4, "arbitre"), (5, "mbx check")] {
        tr.start(0, id, 2, name);
    }
    tr.done(2, 3, "passed");
    tr.progress(2, 2, "running checks", 1, 3, "checks");
    tr.done(4, 4, "passed");
    tr.progress(4, 2, "running checks", 2, 3, "checks");
    for i in 0..=8 {
        tr.progress(i, 5, "compiling", i as u64 * 6, 54, "crates");
    }
    tr.set(
        9,
        5,
        State::Failed,
        "src/lib.rs:42 · E0308 · expected u32, found String",
        None,
    );
    tr.set(9, 2, State::Failed, "1 check failed", None);
    tr.set(9, 1, State::Failed, "hk failed", None);
}
