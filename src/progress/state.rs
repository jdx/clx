//! Global state and thread management for progress display.
//!
//! This module contains all the global statics that coordinate the progress
//! display system, including job storage, terminal locking, and the background
//! refresh thread.

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use console::Term;

use super::job::ProgressJob;
use super::output::{ProgressOutput, output};
use super::render::{refresh, refresh_once_locked, rendered_height, reset_terminal_resize_state};

// =============================================================================
// Environment Variable Controls
// =============================================================================

static ENV_NO_PROGRESS: OnceLock<bool> = OnceLock::new();
static ENV_TEXT_MODE: OnceLock<bool> = OnceLock::new();

/// Checks if an environment variable is set to a truthy value ("1" or "true").
fn check_env_bool(var_name: &str) -> bool {
    std::env::var(var_name)
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// Returns true if progress display is disabled via `CLX_NO_PROGRESS=1` environment variable.
fn env_no_progress() -> bool {
    *ENV_NO_PROGRESS.get_or_init(|| check_env_bool("CLX_NO_PROGRESS"))
}

/// Returns true if text mode is forced via `CLX_TEXT_MODE=1` environment variable.
pub(crate) fn env_text_mode() -> bool {
    *ENV_TEXT_MODE.get_or_init(|| check_env_bool("CLX_TEXT_MODE"))
}

/// Returns whether progress display is currently disabled.
///
/// Progress is disabled when the `CLX_NO_PROGRESS` environment variable is set to `1` or `true`.
#[must_use]
pub fn is_disabled() -> bool {
    env_no_progress()
}

// =============================================================================
// Global Statics
// =============================================================================

/// Global terminal lock for synchronizing output operations.
pub static TERM_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// DEC private mode 2026 (synchronized output). A terminal that implements the
/// mode buffers everything between these and presents it as one frame. One that
/// does not ignores the unknown private mode. We emit unconditionally rather
/// than probing for support, matching Homebrew/brew#23264.
const BEGIN_SYNCHRONIZED_UPDATE: &str = "\x1b[?2026h";
const END_SYNCHRONIZED_UPDATE: &str = "\x1b[?2026l";

/// Nesting depth of open synchronized updates. Mode 2026 is a set/reset flag,
/// not a counter, so a nested reset would end the outer update early: only the
/// outermost guard emits. Mutated only while `TERM_LOCK` is held.
static SYNC_DEPTH: AtomicUsize = AtomicUsize::new(0);

/// Whether progress owns the terminal, i.e. whether cursor and frame escapes
/// may be written at all. `Text` emits plain lines and `Quiet` emits nothing,
/// so neither ever renders a frame to move around or a cursor to restore —
/// writing an escape in those modes corrupts output the caller expects to hold
/// only its own text.
pub(crate) fn renders_to_terminal() -> bool {
    !is_disabled() && output() == ProgressOutput::UI
}

fn emit_synchronized_updates() -> bool {
    renders_to_terminal()
}

/// RAII guard that brackets an in-place redraw in a synchronized update so a
/// fast terminal cannot present a half-drawn frame between the individual
/// cursor-movement and write operations.
#[must_use = "the update ends when this guard drops, so it must be bound for the redraw it protects"]
pub(crate) struct SyncUpdate {
    locks: bool,
    emitted_begin: bool,
}

impl SyncUpdate {
    /// Begins a synchronized update for a caller that already holds `TERM_LOCK`.
    pub(crate) fn begin() -> Self {
        Self::enter(false)
    }

    /// Begins a synchronized update, briefly taking `TERM_LOCK` around each
    /// emission for a caller that does not already hold it (e.g. a span across
    /// several separately-locked writes).
    pub(crate) fn begin_locking() -> Self {
        Self::enter(true)
    }

    fn enter(locks: bool) -> Self {
        let _guard = locks.then(|| TERM_LOCK.lock().unwrap());
        let is_outermost = SYNC_DEPTH.fetch_add(1, Ordering::SeqCst) == 0;
        let emitted_begin = is_outermost && emit_synchronized_updates();
        if emitted_begin {
            let _ = term().write_str(BEGIN_SYNCHRONIZED_UPDATE);
        }
        Self {
            locks,
            emitted_begin,
        }
    }
}

impl Drop for SyncUpdate {
    fn drop(&mut self) {
        let _guard = self.locks.then(|| TERM_LOCK.lock().unwrap());
        SYNC_DEPTH.fetch_sub(1, Ordering::SeqCst);
        if self.emitted_begin {
            let _ = term().write_str(END_SYNCHRONIZED_UPDATE);
        }
    }
}

/// Lock to ensure only one refresh cycle runs at a time.
pub(crate) static REFRESH_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// Signal to stop the background refresh thread.
pub(crate) static STOPPING: AtomicBool = AtomicBool::new(false);

/// Whether output is suppressed because a complete frame cannot fit.
pub(crate) static CRAMPED_VIEWPORT: AtomicBool = AtomicBool::new(false);

/// Whether the frame on screen is a running frame cut to fit the terminal.
pub(crate) static FRAME_TRUNCATED: AtomicBool = AtomicBool::new(false);

/// Channel to notify the background thread of updates.
static NOTIFY: Mutex<Option<mpsc::Sender<()>>> = Mutex::new(None);

/// Whether the background refresh thread is currently running.
pub static STARTED: Mutex<bool> = Mutex::new(false);

/// Whether progress rendering is temporarily paused.
static PAUSED: AtomicBool = AtomicBool::new(false);

/// The frame on screen, directly above the cursor, or `None` when there is none.
///
/// The text is kept, not just its height, because the terminal rewraps it when
/// its width changes.
pub(crate) static SCREEN_FRAME: Mutex<Option<String>> = Mutex::new(None);

/// Collection of all top-level progress jobs.
pub(crate) static JOBS: Mutex<Vec<Arc<ProgressJob>>> = Mutex::new(vec![]);

/// Shared Tera template engine instance.
pub(crate) static TERA: Mutex<Option<tera::Tera>> = Mutex::new(None);

/// Refresh interval for the progress display.
static INTERVAL: Mutex<Duration> = Mutex::new(Duration::from_millis(200));

/// OSC progress tracking state.
pub(crate) static LAST_OSC_PERCENTAGE: Mutex<Option<u8>> = Mutex::new(None);

/// Cache for smart refresh optimization.
pub(crate) static LAST_OUTPUT: Mutex<String> = Mutex::new(String::new());

/// Shared render context for refresh cycles.
pub(crate) static RENDER_CTX: OnceLock<Mutex<super::render::RenderContext>> = OnceLock::new();

// =============================================================================
// Terminal Resize Handling (Unix)
// =============================================================================

/// Flag indicating that a terminal resize (SIGWINCH) was received.
#[cfg(unix)]
static RESIZE_SIGNALED: AtomicBool = AtomicBool::new(false);

/// Signal handler for SIGWINCH (terminal resize).
#[cfg(unix)]
extern "C" fn handle_sigwinch(_: nix::libc::c_int) {
    RESIZE_SIGNALED.store(true, Ordering::Relaxed);
}

/// Registers the SIGWINCH signal handler for terminal resize detection.
#[cfg(unix)]
fn register_resize_handler() {
    use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};
    let handler = SigHandler::Handler(handle_sigwinch);
    let action = SigAction::new(handler, SaFlags::SA_RESTART, SigSet::empty());
    unsafe {
        let _ = sigaction(Signal::SIGWINCH, &action);
    }
}

/// Checks and clears the resize signal flag.
#[cfg(unix)]
pub(crate) fn check_resize_signaled() -> bool {
    RESIZE_SIGNALED.swap(false, Ordering::Relaxed)
}

/// Stub for non-Unix platforms where SIGWINCH doesn't exist.
#[cfg(not(unix))]
pub(crate) fn check_resize_signaled() -> bool {
    false
}

// =============================================================================
// Terminal Access
// =============================================================================

/// Returns a reference to the shared terminal instance.
pub(crate) fn term() -> &'static Term {
    static TERM: LazyLock<Term> = LazyLock::new(Term::stderr);
    &TERM
}

// =============================================================================
// Terminal Lock
// =============================================================================

/// Executes a function while holding the global terminal lock.
///
/// Use this to synchronize your own stderr/stdout writes with the progress display
/// to prevent interleaved or corrupted output.
#[must_use]
pub fn with_terminal_lock<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    let _guard = TERM_LOCK.lock().unwrap();
    let result = f();
    drop(_guard);
    result
}

// =============================================================================
// Interval Configuration
// =============================================================================

/// Returns the current refresh interval.
#[must_use]
pub fn interval() -> Duration {
    *INTERVAL.lock().unwrap()
}

/// Sets the refresh interval for the progress display.
pub fn set_interval(interval: Duration) {
    *INTERVAL.lock().unwrap() = interval;
}

// =============================================================================
// Pause/Resume
// =============================================================================

/// Returns `true` if progress rendering is currently paused.
pub fn is_paused() -> bool {
    PAUSED.load(Ordering::Relaxed)
}

/// Pauses progress rendering and clears the display.
pub fn pause() {
    PAUSED.store(true, Ordering::Relaxed);
    if *STARTED.lock().unwrap() {
        let _ = clear();
    }
}

/// Resumes progress rendering after a pause.
pub fn resume() {
    PAUSED.store(false, Ordering::Relaxed);
    if !*STARTED.lock().unwrap() {
        return;
    }
    if output() == ProgressOutput::UI {
        notify();
    }
}

// =============================================================================
// Thread Control
// =============================================================================

/// Notifies the background thread of updates.
pub(crate) fn notify() {
    if is_disabled() || STOPPING.load(Ordering::Relaxed) {
        return;
    }
    start();
    if let Some(tx) = NOTIFY.lock().unwrap().clone() {
        let _ = tx.send(());
    }
}

fn notify_wait(timeout: Duration) -> bool {
    let (tx, rx) = mpsc::channel();
    NOTIFY.lock().unwrap().replace(tx);
    rx.recv_timeout(timeout).is_ok()
}

/// Forces an immediate refresh of the progress display.
pub fn flush() {
    if !*STARTED.lock().unwrap() {
        return;
    }
    if let Err(err) = refresh() {
        eprintln!("clx: {err:?}");
    }
}

/// Starts the background refresh thread if not already running.
fn start() {
    let mut started = STARTED.lock().unwrap();
    if *started
        || is_disabled()
        || matches!(output(), ProgressOutput::Text | ProgressOutput::Quiet)
        || STOPPING.load(Ordering::Relaxed)
    {
        return;
    }
    *started = true;
    drop(started);

    #[cfg(unix)]
    register_resize_handler();

    thread::spawn(move || {
        let mut refresh_after = Instant::now();
        loop {
            if refresh_after > Instant::now() {
                thread::sleep(refresh_after - Instant::now());
            }
            refresh_after = Instant::now() + interval() / 2;
            match refresh() {
                Ok(true) => {}
                Ok(false) => {
                    break;
                }
                Err(err) => {
                    eprintln!("clx: {err:?}");
                    *SCREEN_FRAME.lock().unwrap() = None;
                    CRAMPED_VIEWPORT.store(false, Ordering::Relaxed);
                    let _ = term().show_cursor();
                }
            }
            if check_resize_signaled() {
                LAST_OUTPUT.lock().unwrap().clear();
                continue;
            }
            notify_wait(interval());
        }
    });
}

/// Stops the progress display and renders the final state.
pub fn stop() {
    let refresh_guard = REFRESH_LOCK.lock().unwrap();
    STOPPING.store(true, Ordering::Relaxed);
    if *STARTED.lock().unwrap()
        && !is_disabled()
        && !matches!(output(), ProgressOutput::Quiet | ProgressOutput::Text)
    {
        let _ = refresh_once_locked();
    }
    reset_terminal_resize_state();
    drop(refresh_guard);
    let _ = finish_frame();
    clear_osc_progress();
    *STARTED.lock().unwrap() = false;
    CRAMPED_VIEWPORT.store(false, Ordering::Relaxed);
    // Ensure all output is flushed before returning
    let _ = std::io::stderr().flush();
}

/// Stops the progress display and clears it from the screen.
pub fn stop_clear() {
    let refresh_guard = REFRESH_LOCK.lock().unwrap();
    STOPPING.store(true, Ordering::Relaxed);
    reset_terminal_resize_state();
    drop(refresh_guard);
    let _ = clear();
    clear_osc_progress();
    *STARTED.lock().unwrap() = false;
    CRAMPED_VIEWPORT.store(false, Ordering::Relaxed);
    // Ensure all output is flushed before returning
    let _ = std::io::stderr().flush();
}

// =============================================================================
// Job Management
// =============================================================================

/// Returns the number of top-level progress jobs currently registered.
#[must_use]
pub fn job_count() -> usize {
    JOBS.lock().unwrap().len()
}

/// Returns the number of currently active (running) progress jobs.
#[must_use]
pub fn active_jobs() -> usize {
    fn count_active(jobs: &[Arc<ProgressJob>]) -> usize {
        jobs.iter()
            .map(|job| {
                let is_active = job.status.lock().unwrap().is_active();
                let children = job.children.lock().unwrap();
                let child_count = count_active(&children);
                (if is_active { 1 } else { 0 }) + child_count
            })
            .sum()
    }
    count_active(&JOBS.lock().unwrap())
}

/// Removes all top-level progress jobs from the registry and re-enables
/// rendering after [`stop`] / [`stop_clear`].
///
/// `stop` and `stop_clear` set the internal `STOPPING` flag, which makes
/// subsequent `update()` calls (and the background thread) no-op forever.
/// On its own this would mean a new job added after `stop` doesn't animate
/// — only its final terminal-state flush would render. `clear_jobs` resets
/// `STOPPING` alongside dropping the registered jobs so the documented
/// "start a fresh session" workflow actually works:
///
/// ```ignore
/// progress::stop();        // end session, jobs stay registered
/// progress::clear_jobs();  // drop them and re-arm rendering
/// let job = ProgressJobBuilder::new().start(); // new session renders normally
/// ```
///
/// This does not touch the terminal display — call [`stop_clear`] first if
/// you also want to clear the rendered output.
pub fn clear_jobs() {
    JOBS.lock().unwrap().clear();
    STOPPING.store(false, Ordering::Relaxed);
}

// =============================================================================
// Clear Display
// =============================================================================

/// Erases the `rows` rows above the cursor and leaves the cursor on the top one.
///
/// This avoids `ESC[J`: tmux (`scroll-on-clear`) moves the whole screen into
/// scrollback when it is erased from the top-left corner, which leaves a copy
/// of the frame behind on every redraw of a frame that starts on the top row.
/// Rows erased with `ESC[2K` are never moved into history.
pub(crate) fn erase_rows_above(term: &Term, rows: usize) -> std::io::Result<()> {
    if rows == 0 {
        return Ok(());
    }
    let mut seq = String::from("\r");
    for _ in 0..rows {
        seq.push_str("\x1b[1A\x1b[2K");
    }
    term.write_str(&seq)
}

/// Erases the frame on screen, if any, and leaves the cursor where it started.
///
/// Only the frame's own rows are erased, at the height they have now that the
/// terminal may have rewrapped them. The rows above belong to the user: a pane
/// that grows can pull them back out of scrollback, and erasing them would lose
/// them for good.
pub(crate) fn erase_frame(term: &Term, frame: &mut Option<String>) -> std::io::Result<()> {
    // Forgotten even if the write fails: part of it may have reached the
    // terminal, so erasing again could take rows that are not the frame's.
    // Leaving old progress rows behind is the lesser harm.
    if let Some(frame) = frame.take() {
        let width = term.size().1 as usize;
        erase_rows_above(term, rendered_height(&frame, width).max(1))?;
    }
    Ok(())
}

/// Clears the progress display from the terminal.
pub(crate) fn clear() -> crate::Result<()> {
    let term = term();
    let mut screen = SCREEN_FRAME.lock().unwrap();
    if renders_to_terminal() {
        let _guard = TERM_LOCK.lock().unwrap();
        let _sync = SyncUpdate::begin();
        erase_frame(term, &mut screen)?;
        term.show_cursor()?;
    }
    *screen = None;
    CRAMPED_VIEWPORT.store(false, Ordering::Relaxed);
    Ok(())
}

/// Leaves the final frame visible and restores the cursor below it.
pub(crate) fn finish_frame() -> crate::Result<()> {
    let term = term();
    let mut screen = SCREEN_FRAME.lock().unwrap();
    if renders_to_terminal() {
        let _guard = TERM_LOCK.lock().unwrap();
        let _sync = SyncUpdate::begin();
        term.show_cursor()?;
    }
    *screen = None;
    CRAMPED_VIEWPORT.store(false, Ordering::Relaxed);
    Ok(())
}

// =============================================================================
// OSC Progress
// =============================================================================

use crate::osc::{ProgressState, clear_progress, set_progress};

/// Updates OSC progress based on the current progress of all jobs.
pub(crate) fn update_osc_progress(jobs: &[Arc<ProgressJob>]) {
    if !crate::osc::is_enabled() || jobs.is_empty() {
        return;
    }

    // If the first top-level job has explicit progress, use overall_progress()
    // which accounts for multi-operation tracking
    if let Some((current, total)) = jobs[0].overall_progress()
        && total > 0
    {
        let overall_percentage = (current as f64 / total as f64 * 100.0).clamp(0.0, 100.0) as u8;
        let mut last_pct = LAST_OSC_PERCENTAGE.lock().unwrap();

        let has_failed_jobs = check_for_failed_jobs(jobs);
        let osc_state = if has_failed_jobs {
            ProgressState::Error
        } else {
            ProgressState::Normal
        };

        if *last_pct != Some(overall_percentage) || (has_failed_jobs && last_pct.is_none()) {
            set_progress(osc_state, overall_percentage);
            *last_pct = Some(overall_percentage);
        }
        return;
    }

    // Fallback: use averaging algorithm for jobs without explicit progress
    let (total_progress, job_count, has_failed_jobs) = calculate_average_progress(jobs);

    if job_count > 0 {
        let overall_percentage =
            (total_progress / job_count as f64 * 100.0).clamp(0.0, 100.0) as u8;
        let mut last_pct = LAST_OSC_PERCENTAGE.lock().unwrap();

        let osc_state = if has_failed_jobs {
            ProgressState::Error
        } else {
            ProgressState::Normal
        };

        if *last_pct != Some(overall_percentage) || (has_failed_jobs && last_pct.is_none()) {
            set_progress(osc_state, overall_percentage);
            *last_pct = Some(overall_percentage);
        }
    }
}

fn check_for_failed_jobs(jobs: &[Arc<ProgressJob>]) -> bool {
    let mut stack: Vec<Arc<ProgressJob>> = jobs.to_vec();
    while let Some(job) = stack.pop() {
        if job.status.lock().unwrap().is_failed() {
            return true;
        }
        let children = job.children.lock().unwrap();
        for child in children.iter() {
            stack.push(child.clone());
        }
    }
    false
}

fn calculate_average_progress(jobs: &[Arc<ProgressJob>]) -> (f64, usize, bool) {
    let mut all_jobs: Vec<Arc<ProgressJob>> = Vec::new();
    let mut stack: Vec<Arc<ProgressJob>> = jobs.to_vec();

    while let Some(job) = stack.pop() {
        all_jobs.push(job.clone());
        let children = job.children.lock().unwrap();
        for child in children.iter() {
            stack.push(child.clone());
        }
    }

    let mut total_progress = 0.0f64;
    let mut job_count = 0;
    let mut has_failed_jobs = false;

    for job in all_jobs.iter() {
        // Use overall_progress() to account for multi-operation tracking
        if let Some((current, total)) = job.overall_progress() {
            if total > 0 {
                let progress = (current as f64 / total as f64).clamp(0.0, 1.0);
                total_progress += progress;
                job_count += 1;
            }
        } else {
            let status = job.status.lock().unwrap();
            let progress = match &*status {
                s if s.is_running() => 0.5,
                s if s.is_done() => 1.0,
                s if s.is_failed() => {
                    has_failed_jobs = true;
                    1.0
                }
                _ => 1.0,
            };
            total_progress += progress;
            job_count += 1;
        }
    }

    (total_progress, job_count, has_failed_jobs)
}

/// Clear OSC progress indicator.
pub(crate) fn clear_osc_progress() {
    if crate::osc::is_enabled() {
        clear_progress();
        *LAST_OSC_PERCENTAGE.lock().unwrap() = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_with_terminal_lock() {
        let result = with_terminal_lock(|| 42);
        assert_eq!(result, 42);

        let result = with_terminal_lock(|| "hello".to_string());
        assert_eq!(result, "hello");
    }

    #[test]
    fn test_interval_get_set() {
        let original = interval();

        set_interval(Duration::from_millis(500));
        assert_eq!(interval(), Duration::from_millis(500));

        set_interval(original);
    }

    #[test]
    fn test_resize_signal_check() {
        let result = check_resize_signaled();
        assert!(!result);
    }
}
