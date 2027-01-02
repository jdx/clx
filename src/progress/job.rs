//! Progress job types and builder.

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

use serde::ser::Serialize as SerializeTrait;
use tera::{Context, Tera};

use crate::Result;

use super::flex::flex;
use super::output::{ProgressOutput, output};
use super::render::{RenderContext, add_tera_template, indent, render_text_mode};
use super::spinners::DEFAULT_BODY;
use super::state::{
    JOBS, LAST_OUTPUT, REFRESH_LOCK, STOPPING, SyncUpdate, TERM_LOCK, is_disabled, notify, term,
};
use super::tera_setup::add_tera_functions;

/// Status of a progress job.
///
/// The status determines how the job is displayed (spinner icon, colors) and
/// whether it's considered "active" (still running).
#[derive(Debug, Default, Clone, PartialEq, strum::EnumIs)]
pub enum ProgressStatus {
    /// Hidden status - the job is not displayed.
    Hide,
    /// Paused/pending status - shows a pause indicator.
    Pending,
    /// Running status (default) - shows an animated spinner.
    #[default]
    Running,
    /// Running with a custom spinner character.
    RunningCustom(String),
    /// Done with a custom completion character.
    DoneCustom(String),
    /// Successfully completed - shows a green checkmark.
    Done,
    /// Completed with warnings - shows a yellow warning icon.
    Warn,
    /// Failed - shows a red X.
    Failed,
}

impl ProgressStatus {
    /// Returns `true` if the job is still active (running).
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Running | Self::RunningCustom(_))
    }
}

/// Behavior when a progress job completes.
#[derive(Debug, Default, PartialEq)]
pub enum ProgressJobDoneBehavior {
    /// Keep the job and all children visible (default).
    #[default]
    Keep,
    /// Keep the job visible but hide its children.
    Collapse,
    /// Remove the job from display entirely.
    Hide,
}

/// Builder for creating progress jobs.
#[must_use]
pub struct ProgressJobBuilder {
    #[cfg(any(unix, windows))]
    activity: Option<super::pipe::Activity>,
    body: String,
    body_text: Option<String>,
    status: ProgressStatus,
    ctx: Context,
    on_done: ProgressJobDoneBehavior,
    progress_current: Option<usize>,
    progress_total: Option<usize>,
}

impl Default for ProgressJobBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for ProgressJobBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProgressJobBuilder")
            .field("body", &self.body)
            .field("body_text", &self.body_text)
            .field("status", &self.status)
            .field("on_done", &self.on_done)
            .field("progress_current", &self.progress_current)
            .field("progress_total", &self.progress_total)
            .finish_non_exhaustive()
    }
}

impl ProgressJobBuilder {
    /// Creates a new progress job builder with default settings.
    pub fn new() -> Self {
        Self {
            #[cfg(any(unix, windows))]
            activity: None,
            body: DEFAULT_BODY.clone(),
            body_text: None,
            status: Default::default(),
            ctx: Default::default(),
            on_done: Default::default(),
            progress_current: None,
            progress_total: None,
        }
    }

    /// Sets the Tera template for rendering the job body.
    pub fn body<S: Into<String>>(mut self, body: S) -> Self {
        self.body = body.into();
        self
    }

    /// Sets an alternative template for text output mode.
    pub fn body_text(mut self, body: Option<impl Into<String>>) -> Self {
        self.body_text = body.map(|s| s.into());
        self
    }

    /// Sets the initial status of the job.
    pub fn status(mut self, status: ProgressStatus) -> Self {
        self.status = status;
        self
    }

    /// Sets the behavior when the job completes.
    pub fn on_done(mut self, on_done: ProgressJobDoneBehavior) -> Self {
        self.on_done = on_done;
        self
    }

    /// Sets the current progress value.
    pub fn progress_current(mut self, progress_current: usize) -> Self {
        self.progress_current = Some(progress_current);
        self.prop("cur", &progress_current)
    }

    /// Sets the total progress value.
    pub fn progress_total(mut self, progress_total: usize) -> Self {
        self.progress_total = Some(progress_total);
        self.prop("total", &progress_total)
    }

    /// Sets a template property (variable).
    pub fn prop<T: SerializeTrait + ?Sized, S: Into<String>>(mut self, key: S, val: &T) -> Self {
        self.ctx.insert(key.into(), val);
        self
    }

    /// Give this job a public label for a connected CLX/1 host.
    /// This is independent of the local template and its properties.
    #[cfg(any(unix, windows))]
    pub fn activity(mut self, label: impl Into<String>) -> Self {
        self.activity = super::pipe::Activity::new(label.into(), None);
        self
    }

    /// Set a public label and unit for a connected host. Use "bytes" for
    /// transfers so the host can scale the counters for display.
    #[cfg(any(unix, windows))]
    pub fn activity_with_unit(mut self, label: impl Into<String>, unit: impl Into<String>) -> Self {
        self.activity = super::pipe::Activity::new(label.into(), Some(unit.into()));
        self
    }

    /// Builds the progress job without starting it.
    #[must_use = "the returned ProgressJob should be used or stored"]
    pub fn build(self) -> ProgressJob {
        static ID: AtomicUsize = AtomicUsize::new(0);
        ProgressJob {
            #[cfg(any(unix, windows))]
            activity: self.activity,
            id: ID.fetch_add(1, Ordering::Relaxed),
            body: Mutex::new(self.body),
            body_text: self.body_text,
            status: Mutex::new(self.status),
            on_done: self.on_done,
            parent: Weak::new(),
            children: Mutex::new(vec![]),
            tera_ctx: Mutex::new(self.ctx),
            progress_current: Mutex::new(self.progress_current),
            progress_total: Mutex::new(self.progress_total),
            start: Instant::now(),
            last_progress_update: Mutex::new(None),
            smoothed_rate: Mutex::new(None),
            operations_total: Mutex::new(None),
            operation_index: Mutex::new(0),
            operation_start: Mutex::new(Instant::now()),
            last_text_output: Mutex::new(None),
            last_compiled_body: Mutex::new(None),
        }
    }

    /// Builds and starts the progress job as a top-level job.
    #[must_use = "the returned job handle is needed to control the job"]
    pub fn start(self) -> Arc<ProgressJob> {
        let job = Arc::new(self.build());
        JOBS.lock().unwrap().push(job.clone());
        job.update();
        job
    }
}

/// A progress job handle for updating and controlling an active progress indicator.
pub struct ProgressJob {
    #[cfg(any(unix, windows))]
    pub(super) activity: Option<super::pipe::Activity>,
    pub(crate) id: usize,
    pub(crate) body: Mutex<String>,
    pub(crate) body_text: Option<String>,
    pub(crate) status: Mutex<ProgressStatus>,
    pub(crate) parent: Weak<ProgressJob>,
    pub(crate) children: Mutex<Vec<Arc<ProgressJob>>>,
    pub(crate) tera_ctx: Mutex<Context>,
    pub(crate) on_done: ProgressJobDoneBehavior,
    pub(crate) progress_current: Mutex<Option<usize>>,
    pub(crate) progress_total: Mutex<Option<usize>>,
    pub(crate) start: Instant,
    /// Last progress update time and value (for rate calculation)
    pub(crate) last_progress_update: Mutex<Option<(Instant, usize)>>,
    /// Exponentially smoothed rate (items per second)
    pub(crate) smoothed_rate: Mutex<Option<f64>>,
    /// Multi-operation tracking: total number of operations
    pub(crate) operations_total: Mutex<Option<usize>>,
    /// Multi-operation tracking: current operation index (0-indexed)
    pub(crate) operation_index: Mutex<usize>,
    /// Start time of the current operation (for ETA calculation after next_operation)
    pub(crate) operation_start: Mutex<Instant>,
    /// Last rendered text-mode line. Used to suppress consecutive identical
    /// emissions when multiple props are updated in quick succession.
    pub(crate) last_text_output: Mutex<Option<String>>,
    /// Last compiled Tera template body. Used to skip recompiling when the
    /// body has not changed since the last render frame.
    pub(crate) last_compiled_body: Mutex<Option<String>>,
}

impl ProgressJob {
    /// Renders this job to a string using the given Tera engine and context.
    pub(crate) fn render(&self, tera: &mut Tera, ctx: RenderContext) -> Result<String> {
        Ok(self
            .render_segments(tera, ctx)?
            .into_iter()
            .map(|segment| segment.text)
            .collect::<Vec<_>>()
            .join("\n"))
    }

    /// Renders the job and its displayed children as one segment per job, in
    /// display order. Joining the segments' text with newlines gives the
    /// output of [`render`](Self::render); each segment also records whether
    /// its own job is still running.
    pub(crate) fn render_segments(
        &self,
        tera: &mut Tera,
        mut ctx: RenderContext,
    ) -> Result<Vec<RenderedSegment>> {
        let mut s = vec![];
        ctx.tera_ctx.extend(self.tera_ctx.lock().unwrap().clone());
        ctx.progress = if let (Some(progress_current), Some(progress_total)) = (
            *self.progress_current.lock().unwrap(),
            *self.progress_total.lock().unwrap(),
        ) {
            Some((progress_current, progress_total))
        } else {
            None
        };
        add_tera_functions(tera, &ctx, self);
        if !self.should_display() {
            return Ok(s);
        }
        let body = if output() == ProgressOutput::Text {
            self.body_text
                .clone()
                .unwrap_or(self.body.lock().unwrap().clone())
        } else {
            self.body.lock().unwrap().clone()
        };
        let name = format!("progress_{}", self.id);
        {
            let mut last = self.last_compiled_body.lock().unwrap();
            if last.as_deref() != Some(&body) {
                add_tera_template(tera, &name, &body)?;
                *last = Some(body.clone());
            }
        }
        let rendered_body = tera.render(&name, &ctx.tera_ctx)?;
        let flex_width = ctx.width.saturating_sub(ctx.indent);
        let body = flex(&rendered_body, flex_width);
        s.push(RenderedSegment {
            text: body.trim_end().to_string(),
            running: self.is_running(),
        });
        if ctx.include_children && self.should_display_children() {
            ctx.indent += 1;
            let children = self.children.lock().unwrap();
            for child in children.iter() {
                let mut child_segments = child.render_segments(tera, ctx.clone())?;
                if child_segments.iter().all(|segment| segment.text.is_empty())
                    && child_segments.len() <= 1
                {
                    continue;
                }
                for segment in &mut child_segments {
                    segment.text = if segment.text.is_empty() {
                        " ".repeat(ctx.indent)
                    } else {
                        indent(
                            std::mem::take(&mut segment.text),
                            ctx.width - ctx.indent + 1,
                            ctx.indent,
                        )
                    };
                }
                s.extend(child_segments);
            }
        }
        Ok(s)
    }

    fn should_display(&self) -> bool {
        let status = self.status.lock().unwrap();
        !status.is_hide() && (status.is_active() || self.on_done != ProgressJobDoneBehavior::Hide)
    }

    fn should_display_children(&self) -> bool {
        self.status.lock().unwrap().is_active() || self.on_done == ProgressJobDoneBehavior::Keep
    }

    /// Adds a child job to this job.
    pub fn add(self: &Arc<Self>, mut job: ProgressJob) -> Arc<Self> {
        job.parent = Arc::downgrade(self);
        let job = Arc::new(job);
        self.children.lock().unwrap().push(job.clone());
        job.update();
        job
    }

    /// Removes this job from the display.
    pub fn remove(&self) {
        #[cfg(any(unix, windows))]
        if super::pipe::attached()
            && !is_disabled()
            && output() != ProgressOutput::Quiet
            && let Some(activity) = &self.activity
        {
            activity.report(self, None, true);
        }
        if let Some(parent) = self.parent.upgrade() {
            parent
                .children
                .lock()
                .unwrap()
                .retain(|child| child.id != self.id);
        } else {
            JOBS.lock().unwrap().retain(|job| job.id != self.id);
        }
    }

    /// Returns a clone of the children jobs list.
    #[must_use]
    pub fn children(&self) -> Vec<Arc<Self>> {
        self.children.lock().unwrap().clone()
    }

    /// Returns `true` if the job is still running (active).
    pub fn is_running(&self) -> bool {
        self.status.lock().unwrap().is_active()
    }

    /// Replaces the job's Tera template body.
    pub fn set_body<S: Into<String>>(&self, body: S) {
        *self.body.lock().unwrap() = body.into();
        self.update();
    }

    /// Sets the job's status.
    pub fn set_status(&self, status: ProgressStatus) {
        let mut s = self.status.lock().unwrap();
        if *s != status {
            *s = status.clone();
            drop(s);
            self.update();
            // For terminal states, do a synchronous render
            if matches!(
                status,
                ProgressStatus::Done
                    | ProgressStatus::Failed
                    | ProgressStatus::Warn
                    | ProgressStatus::DoneCustom(_)
            ) {
                let _ = super::render::refresh_once();
            }
        }
    }

    /// Sets a template property (variable).
    pub fn prop<T: SerializeTrait + ?Sized, S: Into<String>>(&self, key: S, val: &T) {
        let mut ctx = self.tera_ctx.lock().unwrap();
        ctx.insert(key.into(), val);
        drop(ctx);
        self.update();
    }

    /// Updates the current progress value.
    pub fn progress_current(&self, mut current: usize) {
        if let Some(total) = *self.progress_total.lock().unwrap() {
            current = current.min(total);
        }

        self.update_smoothed_rate(current);

        *self.progress_current.lock().unwrap() = Some(current);
        self.prop("cur", &current);
    }

    /// Updates the total progress value.
    pub fn progress_total(&self, mut total: usize) {
        if let Some(current) = *self.progress_current.lock().unwrap() {
            total = total.max(current);
        }
        *self.progress_total.lock().unwrap() = Some(total);
        self.prop("total", &total);
    }

    /// Increments the current progress value by the specified amount.
    pub fn increment(&self, n: usize) {
        // Hold lock throughout read-modify-write to prevent race conditions
        let mut current_guard = self.progress_current.lock().unwrap();
        let current = current_guard.unwrap_or(0);
        let mut new_current = current.saturating_add(n);

        if let Some(total) = *self.progress_total.lock().unwrap() {
            new_current = new_current.min(total);
        }

        self.update_smoothed_rate(new_current);

        *current_guard = Some(new_current);
        drop(current_guard);

        self.prop("cur", &new_current);
    }

    /// Declares the total number of operations for multi-operation progress tracking.
    ///
    /// When tracking multi-stage tasks (e.g., download → checksum → extract),
    /// call this method to declare how many operations there will be. Each operation
    /// will be allocated an equal share of the overall progress (for OSC indicators),
    /// while `bytes()` and other template functions will show the actual values
    /// for the current operation.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use clx::progress::ProgressJobBuilder;
    ///
    /// let job = ProgressJobBuilder::new()
    ///     .body("{{ message }} {{ bytes() }} {{ progress_bar(width=20) }}")
    ///     .start();
    ///
    /// // Declare 3 operations: download, checksum, extract
    /// job.start_operations(3);
    ///
    /// // Operation 1: Download (50MB file)
    /// job.message("Downloading...");
    /// job.progress_total(50_000_000);
    /// // ... update progress_current as download progresses ...
    /// // bytes() shows "25.0 MB / 50.0 MB", OSC shows ~16% (halfway through op 1 of 3)
    ///
    /// // Operation 2: Checksum
    /// job.next_operation();
    /// job.message("Verifying checksum...");
    /// job.progress_total(50_000_000);
    /// // ... update progress_current ...
    /// // bytes() shows actual checksum progress, OSC shows 33-66%
    ///
    /// // Operation 3: Extract
    /// job.next_operation();
    /// job.message("Extracting...");
    /// job.progress_total(200); // 200 files
    /// // ... update progress_current ...
    /// // bytes() shows "150 / 200", OSC shows 66-100%
    /// ```
    pub fn start_operations(&self, count: usize) {
        let count = count.max(1);
        *self.operations_total.lock().unwrap() = Some(count);
        *self.operation_index.lock().unwrap() = 0;
    }

    /// Advances to the next operation in a multi-operation sequence.
    ///
    /// This resets the current progress values and advances the operation index.
    /// The overall progress (for OSC) will reflect the completed operations.
    ///
    /// Call this method between operations after calling [`start_operations`](Self::start_operations).
    pub fn next_operation(&self) {
        // Reset progress for the new operation BEFORE advancing the index.
        // This prevents a race condition where concurrent overall_progress() calls
        // could see the new operation index with stale progress values from the
        // previous operation, causing brief incorrect progress spikes.
        *self.progress_current.lock().unwrap() = None;
        *self.progress_total.lock().unwrap() = None;
        {
            let mut ctx = self.tera_ctx.lock().unwrap();
            ctx.remove("cur");
            ctx.remove("total");
        }

        // Reset rate tracking for accurate ETA on new operation
        *self.last_progress_update.lock().unwrap() = None;
        *self.smoothed_rate.lock().unwrap() = None;
        // Reset operation start time so ETA fallback uses correct elapsed time
        *self.operation_start.lock().unwrap() = Instant::now();

        // Advance operation index after clearing progress values
        *self.operation_index.lock().unwrap() += 1;

        // Clear the text-mode dedup cache so the first render of the new
        // operation always reaches the wire, even if the rendered template
        // happens to be byte-identical to the last line of the previous
        // operation (e.g. a body that only shows `message` and message
        // hasn't changed yet). Without this, the state-change event would
        // be silently swallowed in CI logs.
        *self.last_text_output.lock().unwrap() = None;

        self.update();
    }

    /// Returns the overall progress accounting for multi-operation tracking.
    ///
    /// If [`start_operations`](Self::start_operations) was called, this returns progress
    /// mapped across all operations. Otherwise, returns the raw progress values.
    ///
    /// This is used internally for OSC progress reporting to ensure smooth
    /// 0-100% progress across all operations.
    ///
    /// # Returns
    ///
    /// - `Some((current, total))` - The overall progress as a tuple
    /// - `None` - No progress tracking is active
    pub fn overall_progress(&self) -> Option<(usize, usize)> {
        let ops_total = *self.operations_total.lock().unwrap();
        let current = *self.progress_current.lock().unwrap();
        let total = *self.progress_total.lock().unwrap();

        match (ops_total, current, total) {
            // Multi-operation mode: map progress across operations
            (Some(ops), Some(cur), Some(tot)) => {
                let op_idx = *self.operation_index.lock().unwrap();
                // Use 1,000,000 as the scale for precision
                let scale = 1_000_000usize;

                // Use floating point to avoid integer division truncation
                // This ensures 3 operations can reach exactly 100%
                let per_op = scale as f64 / ops as f64;

                // Progress from completed operations + progress within current operation
                let completed_progress = (op_idx as f64 * per_op) as usize;
                let current_op_progress = if tot > 0 {
                    (cur as f64 / tot as f64 * per_op) as usize
                } else {
                    0
                };

                // Clamp to scale to handle floating point rounding
                Some(((completed_progress + current_op_progress).min(scale), scale))
            }
            // Multi-operation mode but no progress yet: show completed operations
            (Some(ops), None, None) | (Some(ops), Some(_), None) | (Some(ops), None, Some(_)) => {
                let op_idx = *self.operation_index.lock().unwrap();
                let scale = 1_000_000usize;
                let per_op = scale as f64 / ops as f64;
                Some((((op_idx as f64 * per_op) as usize).min(scale), scale))
            }
            // Single operation mode: return raw values
            (None, Some(cur), Some(tot)) => Some((cur, tot)),
            // No progress tracking
            _ => None,
        }
    }

    /// Helper to update the smoothed rate based on progress change.
    fn update_smoothed_rate(&self, current: usize) {
        let now = Instant::now();
        let mut last_update = self.last_progress_update.lock().unwrap();
        if let Some((last_time, last_value)) = *last_update {
            let elapsed = now.duration_since(last_time).as_secs_f64();
            // Debounce: only update rate if at least 100ms has passed
            // This prevents jumpy ETA from rapid small updates
            if elapsed > 0.1 && current > last_value {
                let items_processed = (current - last_value) as f64;
                let instantaneous_rate = items_processed / elapsed;

                // Lower alpha = smoother ETA (less reactive to instantaneous changes)
                // 0.1 means 10% weight on new rate, 90% on historical rate
                const ALPHA: f64 = 0.1;
                let mut smoothed = self.smoothed_rate.lock().unwrap();
                *smoothed = Some(match *smoothed {
                    Some(old_rate) => ALPHA * instantaneous_rate + (1.0 - ALPHA) * old_rate,
                    None => instantaneous_rate,
                });
                // Only update the timestamp when we actually recalculate
                *last_update = Some((now, current));
            }
        } else {
            // First update - just record the timestamp
            *last_update = Some((now, current));
        }
    }

    /// Sets the message property.
    pub fn message(&self, msg: &str) {
        self.prop("message", msg);
    }

    #[cfg(any(unix, windows))]
    fn public_activity_id(&self) -> Option<String> {
        if !super::pipe::attached() || is_disabled() || output() == ProgressOutput::Quiet {
            return None;
        }
        self.activity.as_ref()?.public_id(self)
    }

    /// Apply these variables to a child command, never the process environment.
    /// Only a running public job can parent a subprocess.
    #[cfg(any(unix, windows))]
    pub fn child_env(&self) -> Option<[(&'static str, String); 3]> {
        super::pipe::child_env(&self.public_activity_id()?)
    }

    /// Report an absolute sample of public counters with a human-readable fallback.
    #[cfg(any(unix, windows))]
    pub fn activity_metrics(&self, message: &str, metrics: super::pipe::Metrics) {
        if let Some(id) = self.public_activity_id() {
            let _ = super::pipe::Frame::message(&id, message, metrics).send();
        }
    }

    /// Send a public detail to a connected parent. Local messages and
    /// arbitrary template properties are never forwarded automatically.
    #[cfg(any(unix, windows))]
    pub fn activity_message(&self, message: &str) {
        if super::pipe::attached()
            && !is_disabled()
            && output() != ProgressOutput::Quiet
            && let Some(activity) = &self.activity
        {
            activity.report(self, Some(message), false);
        }
    }

    /// Triggers a display update for this job.
    pub fn update(&self) {
        if is_disabled() || STOPPING.load(Ordering::Relaxed) || output() == ProgressOutput::Quiet {
            return;
        }
        #[cfg(any(unix, windows))]
        if super::pipe::attached() {
            if let Some(activity) = &self.activity {
                activity.report(self, None, false);
            }
            return;
        }
        if output() == ProgressOutput::Text {
            if let Err(e) = render_text_mode(self) {
                eprintln!("clx: {e:?}");
            }
        } else {
            notify();
        }
    }

    /// Prints a line to stderr without interfering with the progress display.
    pub fn println(&self, s: &str) {
        if s.is_empty() || output() == ProgressOutput::Quiet {
            return;
        }

        let line = if s.contains("<clx:flex>") {
            flex(s, term().size().1 as usize)
        } else {
            s.to_string()
        };

        // In text mode, just emit the line — no frame to manage.
        if output() == ProgressOutput::Text {
            let _guard = TERM_LOCK.lock().unwrap();
            let _ = term().write_line(&line);
            return;
        }

        // In TTY mode, pause the progress display, print the line, then
        // redraw the frame below it.  Hold REFRESH_LOCK throughout so the
        // background render thread cannot interleave a write_frame().
        let _refresh_guard = REFRESH_LOCK.lock().unwrap();
        let _sync = SyncUpdate::begin_locking();

        super::state::pause();
        {
            let _guard = TERM_LOCK.lock().unwrap();
            let _ = term().write_line(&line);
        }
        super::state::resume();

        // Redraw the frame below the log line.
        // Skip if the background thread has exited (STARTED=false): in that
        // case pause() did not clear() so SCREEN_FRAME is stale, and calling
        // write_frame() would move the cursor to the wrong position.
        if !*super::state::STARTED.lock().unwrap() {
            return;
        }
        // Inline render + write_frame (refresh_once() would deadlock on REFRESH_LOCK).
        // If rendering fails the log line is already on screen — best-effort redraw.
        if let Ok(frame) = super::render::render_frame() {
            let final_output = super::render::process_flex_output(&frame.output);
            if let Ok(written) = super::render::write_frame(&final_output, &frame) {
                super::render::cache_written_output(
                    &mut LAST_OUTPUT.lock().unwrap(),
                    &final_output,
                    written,
                );
            }
        }
    }
}

/// One job's rendered text and whether that job is still running.
pub(crate) struct RenderedSegment {
    pub text: String,
    pub running: bool,
}

impl fmt::Debug for ProgressJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ProgressJob {{ id: {}, status: {:?} }}",
            self.id,
            self.status.lock().unwrap()
        )
    }
}

impl PartialEq for ProgressJob {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for ProgressJob {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_progress_job_builder_default() {
        let builder = ProgressJobBuilder::new();
        let job = builder.build();
        assert_eq!(*job.status.lock().unwrap(), ProgressStatus::Running);
        assert!(job.progress_current.lock().unwrap().is_none());
        assert!(job.progress_total.lock().unwrap().is_none());
    }

    #[test]
    fn test_progress_job_builder_with_props() {
        let job = ProgressJobBuilder::new()
            .prop("message", "test message")
            .status(ProgressStatus::Pending)
            .progress_current(5)
            .progress_total(10)
            .on_done(ProgressJobDoneBehavior::Hide)
            .build();

        assert_eq!(*job.status.lock().unwrap(), ProgressStatus::Pending);
        assert_eq!(*job.progress_current.lock().unwrap(), Some(5));
        assert_eq!(*job.progress_total.lock().unwrap(), Some(10));
        assert_eq!(job.on_done, ProgressJobDoneBehavior::Hide);
    }

    #[test]
    fn test_progress_job_builder_body() {
        let job = ProgressJobBuilder::new()
            .body("custom template {{ message }}")
            .build();

        assert_eq!(*job.body.lock().unwrap(), "custom template {{ message }}");
    }

    #[test]
    fn test_progress_job_builder_body_text() {
        let job = ProgressJobBuilder::new()
            .body_text(Some("text mode output"))
            .build();

        assert_eq!(job.body_text, Some("text mode output".to_string()));
    }

    #[test]
    fn test_progress_status_is_active() {
        assert!(ProgressStatus::Running.is_active());
        assert!(ProgressStatus::RunningCustom("custom".to_string()).is_active());
        assert!(!ProgressStatus::Done.is_active());
        assert!(!ProgressStatus::Failed.is_active());
        assert!(!ProgressStatus::Pending.is_active());
        assert!(!ProgressStatus::Hide.is_active());
        assert!(!ProgressStatus::Warn.is_active());
        assert!(!ProgressStatus::DoneCustom("custom".to_string()).is_active());
    }

    #[test]
    fn test_progress_status_transitions() {
        let job = ProgressJobBuilder::new().build();

        assert!(job.status.lock().unwrap().is_running());
        assert!(job.is_running());

        job.set_status(ProgressStatus::Done);
        assert!(job.status.lock().unwrap().is_done());
        assert!(!job.is_running());

        job.set_status(ProgressStatus::Failed);
        assert!(job.status.lock().unwrap().is_failed());

        job.set_status(ProgressStatus::Pending);
        assert!(job.status.lock().unwrap().is_pending());

        job.set_status(ProgressStatus::Running);
        assert!(job.is_running());
    }

    #[test]
    fn test_progress_job_set_body() {
        let job = ProgressJobBuilder::new().build();
        assert_eq!(*job.body.lock().unwrap(), *DEFAULT_BODY);

        job.set_body("new body template");
        assert_eq!(*job.body.lock().unwrap(), "new body template");
    }

    #[test]
    fn test_progress_job_progress_updates() {
        let job = ProgressJobBuilder::new().progress_total(100).build();

        assert_eq!(*job.progress_total.lock().unwrap(), Some(100));
        assert!(job.progress_current.lock().unwrap().is_none());

        job.progress_current(50);
        assert_eq!(*job.progress_current.lock().unwrap(), Some(50));

        job.progress_current(150);
        assert_eq!(*job.progress_current.lock().unwrap(), Some(100));
    }

    #[test]
    fn test_progress_job_progress_total_update() {
        let job = ProgressJobBuilder::new().progress_current(80).build();

        job.progress_total(50);
        assert_eq!(*job.progress_total.lock().unwrap(), Some(80));
    }

    #[test]
    fn test_progress_job_equality() {
        let job1 = ProgressJobBuilder::new().build();
        let job2 = ProgressJobBuilder::new().build();

        assert_ne!(job1, job2);
        assert_eq!(job1, job1);
    }

    #[test]
    fn test_progress_job_done_behavior() {
        assert_eq!(
            ProgressJobDoneBehavior::default(),
            ProgressJobDoneBehavior::Keep
        );
    }

    #[test]
    fn test_progress_job_debug() {
        let job = ProgressJobBuilder::new().build();
        let debug_str = format!("{:?}", job);
        assert!(debug_str.contains("ProgressJob"));
        assert!(debug_str.contains("id:"));
        assert!(debug_str.contains("Running"));
    }

    #[test]
    fn test_start_operations() {
        let job = ProgressJobBuilder::new().build();

        // Initially no operations
        assert!(job.operations_total.lock().unwrap().is_none());
        assert_eq!(*job.operation_index.lock().unwrap(), 0);

        // Start with 3 operations
        job.start_operations(3);
        assert_eq!(*job.operations_total.lock().unwrap(), Some(3));
        assert_eq!(*job.operation_index.lock().unwrap(), 0);
    }

    #[test]
    fn test_start_operations_minimum_one() {
        let job = ProgressJobBuilder::new().build();

        // Passing 0 should be clamped to 1
        job.start_operations(0);
        assert_eq!(*job.operations_total.lock().unwrap(), Some(1));
    }

    #[test]
    fn test_next_operation() {
        let job = ProgressJobBuilder::new().build();

        job.start_operations(3);
        job.progress_total(100);
        job.progress_current(50);

        // Advance to next operation
        job.next_operation();

        assert_eq!(*job.operation_index.lock().unwrap(), 1);
        // Progress should be reset
        assert!(job.progress_current.lock().unwrap().is_none());
        assert!(job.progress_total.lock().unwrap().is_none());
    }

    #[test]
    fn test_overall_progress_single_operation() {
        let job = ProgressJobBuilder::new().build();

        // Without start_operations, should return raw values
        job.progress_total(100);
        job.progress_current(25);

        let progress = job.overall_progress();
        assert_eq!(progress, Some((25, 100)));
    }

    #[test]
    fn test_overall_progress_multi_operation_first_op() {
        let job = ProgressJobBuilder::new().build();

        job.start_operations(4); // 4 operations = 250,000 each
        job.progress_total(1000);
        job.progress_current(500); // 50% of first operation

        let progress = job.overall_progress();
        // Should be ~125,000 out of 1,000,000 (12.5% overall)
        assert!(progress.is_some());
        let (cur, total) = progress.unwrap();
        assert_eq!(total, 1_000_000);
        assert_eq!(cur, 125_000); // 50% of 250,000
    }

    #[test]
    fn test_overall_progress_multi_operation_second_op() {
        let job = ProgressJobBuilder::new().build();

        job.start_operations(4); // 4 operations = 250,000 each
        job.next_operation(); // Move to operation 1 (0-indexed)
        job.progress_total(200);
        job.progress_current(100); // 50% of second operation

        let progress = job.overall_progress();
        assert!(progress.is_some());
        let (cur, total) = progress.unwrap();
        assert_eq!(total, 1_000_000);
        // First op complete (250,000) + 50% of second op (125,000) = 375,000
        assert_eq!(cur, 375_000);
    }

    #[test]
    fn test_overall_progress_no_progress_yet() {
        let job = ProgressJobBuilder::new().build();

        job.start_operations(4);
        // No progress set yet

        let progress = job.overall_progress();
        // Should show 0 progress (at start of first operation)
        assert_eq!(progress, Some((0, 1_000_000)));
    }

    #[test]
    fn test_overall_progress_between_operations() {
        let job = ProgressJobBuilder::new().build();

        job.start_operations(4);
        job.next_operation(); // Move to second operation
        // No progress set for current operation

        let progress = job.overall_progress();
        // Should show completed first operation
        assert_eq!(progress, Some((250_000, 1_000_000)));
    }

    #[test]
    fn test_overall_progress_none_without_tracking() {
        let job = ProgressJobBuilder::new().build();

        // No progress tracking at all
        let progress = job.overall_progress();
        assert!(progress.is_none());
    }
}
