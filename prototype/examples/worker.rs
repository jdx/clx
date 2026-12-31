//! Use the same clx job standalone and inside the mixed-language demo.
#[cfg(unix)]
fn main() {
    use clx::progress::{self, ProgressJobBuilder, ProgressStatus, pipe};
    pipe::attach();
    let job = ProgressJobBuilder::new()
        .activity("Rust checks")
        .prop("message", "Rust checks")
        .body("{{ spinner() }} {{ message }} {{ progress_bar(width=16) }} {{ cur }}/{{ total }}")
        .progress_total(16)
        .progress_current(0)
        .start();
    for _ in 0..16 {
        std::thread::sleep(std::time::Duration::from_millis(220));
        job.increment(1);
    }
    job.set_status(ProgressStatus::Done);
    progress::stop();
}

#[cfg(not(unix))]
fn main() {}
