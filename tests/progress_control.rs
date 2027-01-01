//! Integration tests for progress control flow.
//!
//! These tests verify the control functions like pause/resume, stop,
//! interval configuration, and output mode switching.

use clx::progress::{
    ProgressJobBuilder, ProgressOutput, ProgressStatus, active_jobs, clear_jobs, flush, interval,
    is_paused, job_count, output, pause, resume, set_interval, set_output, stop, stop_clear,
    with_terminal_lock,
};
use std::time::Duration;

// Every test in this binary controls the same process-wide renderer.
static CONTROL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Set up text mode for testing (no terminal interaction needed)
fn setup() {
    set_output(ProgressOutput::Text);
}

#[test]
fn test_pause_resume() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    setup();

    let job = ProgressJobBuilder::new()
        .prop("message", "Pause test")
        .start();

    // Initially not paused
    assert!(!is_paused());

    // Pause
    pause();
    assert!(is_paused());

    // Can still update job while paused
    job.prop("message", "Updated while paused");

    // Resume
    resume();
    assert!(!is_paused());

    job.set_status(ProgressStatus::Done);
}

#[test]
fn test_multiple_pause_resume() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    setup();

    let job = ProgressJobBuilder::new()
        .prop("message", "Multi pause test")
        .start();

    // Multiple pause/resume cycles
    for _ in 0..5 {
        pause();
        assert!(is_paused());

        job.prop("message", "Paused");

        resume();
        assert!(!is_paused());

        job.prop("message", "Resumed");
    }

    job.set_status(ProgressStatus::Done);
}

#[test]
fn test_stop() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    setup();

    let job = ProgressJobBuilder::new()
        .prop("message", "Stop test")
        .start();

    job.set_status(ProgressStatus::Done);

    // Stop should work without error
    stop();
}

#[test]
fn test_stop_clear() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    setup();

    let job = ProgressJobBuilder::new()
        .prop("message", "Stop clear test")
        .start();

    // Stop and clear while still running
    stop_clear();

    // Job still exists but display is cleared
    assert!(job.is_running());
}

#[test]
fn test_flush() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    setup();

    let job = ProgressJobBuilder::new()
        .prop("message", "Flush test")
        .start();

    // Multiple flushes should work
    flush();
    job.prop("message", "Updated");
    flush();
    job.prop("message", "Updated again");
    flush();

    job.set_status(ProgressStatus::Done);
}

#[test]
fn test_interval_configuration() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    // Save original interval
    let original = interval();

    // Set new interval
    set_interval(Duration::from_millis(500));
    assert_eq!(interval(), Duration::from_millis(500));

    // Set another interval
    set_interval(Duration::from_millis(100));
    assert_eq!(interval(), Duration::from_millis(100));

    // Restore original
    set_interval(original);
    assert_eq!(interval(), original);
}

#[test]
fn test_output_mode_switching() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    // Save original mode (may be Text if another test set it)
    let original = output();

    // Test UI mode setting works
    set_output(ProgressOutput::UI);
    assert_eq!(output(), ProgressOutput::UI);

    // Test Text mode setting works
    set_output(ProgressOutput::Text);
    assert_eq!(output(), ProgressOutput::Text);

    // Test switching back works
    set_output(ProgressOutput::UI);
    assert_eq!(output(), ProgressOutput::UI);

    // Restore original for other tests
    set_output(original);
}

#[test]
fn test_text_mode_output() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    set_output(ProgressOutput::Text);

    let job = ProgressJobBuilder::new()
        .prop("message", "Text mode job")
        .start();

    // Updates in text mode should print immediately
    job.prop("message", "Updated in text mode");
    job.prop("message", "Updated again");

    job.set_status(ProgressStatus::Done);

    // Restore UI mode for other tests
    set_output(ProgressOutput::UI);
}

#[test]
fn test_text_mode_with_body_text() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    set_output(ProgressOutput::Text);

    let job = ProgressJobBuilder::new()
        .body("{{ spinner() }} {{ message }}")
        .body_text(Some("[TEXT] {{ message }}"))
        .prop("message", "Custom text body")
        .start();

    job.set_status(ProgressStatus::Done);

    // Restore UI mode for other tests
    set_output(ProgressOutput::UI);
}

#[test]
fn test_println_during_progress() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    setup();

    let job = ProgressJobBuilder::new()
        .prop("message", "Println test")
        .start();

    // println should work during progress
    job.println("Log message 1");
    job.println("Log message 2");
    job.println("Log message 3");

    job.set_status(ProgressStatus::Done);
}

#[test]
fn test_println_empty_string() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    setup();

    let job = ProgressJobBuilder::new()
        .prop("message", "Empty println test")
        .start();

    // Empty string should be a no-op
    job.println("");

    job.set_status(ProgressStatus::Done);
}

#[test]
fn test_with_terminal_lock_return_value() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    // Test that with_terminal_lock returns the closure's value
    let result = with_terminal_lock(|| 42);
    assert_eq!(result, 42);

    let result = with_terminal_lock(|| "hello".to_string());
    assert_eq!(result, "hello");

    let result: Option<i32> = with_terminal_lock(|| Some(123));
    assert_eq!(result, Some(123));
}

#[test]
fn test_with_terminal_lock_during_progress() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    setup();

    let job = ProgressJobBuilder::new()
        .prop("message", "Lock test")
        .start();

    // Use terminal lock while progress is running
    let value = with_terminal_lock(|| {
        // Some work while holding the lock
        42
    });
    assert_eq!(value, 42);

    job.set_status(ProgressStatus::Done);
}

#[test]
fn test_pause_during_updates() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    setup();

    let job = ProgressJobBuilder::new()
        .prop("message", "Pause during updates")
        .progress_total(100)
        .start();

    // Start updating
    for i in 0..50 {
        job.progress_current(i);
    }

    // Pause in the middle
    pause();

    // Continue updating while paused
    for i in 50..100 {
        job.progress_current(i);
    }

    // Resume
    resume();

    job.set_status(ProgressStatus::Done);
}

#[test]
fn test_ui_mode_basic() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    // Note: UI mode will skip actual terminal operations in test environment
    // since there's no terminal attached, but it should not error
    set_output(ProgressOutput::UI);

    let job = ProgressJobBuilder::new()
        .prop("message", "UI mode job")
        .start();

    job.prop("message", "Updated");
    job.set_status(ProgressStatus::Done);
}

#[test]
fn test_interval_affects_refresh() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    setup();

    // Set a longer interval
    let original = interval();
    set_interval(Duration::from_millis(1000));

    let job = ProgressJobBuilder::new()
        .prop("message", "Interval test")
        .start();

    job.prop("message", "Updated");

    job.set_status(ProgressStatus::Done);

    // Restore original
    set_interval(original);
}

#[test]
fn test_control_with_children() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    setup();

    let parent = ProgressJobBuilder::new().prop("message", "Parent").start();

    let child1 = parent.add(ProgressJobBuilder::new().prop("message", "Child 1").build());

    let child2 = parent.add(ProgressJobBuilder::new().prop("message", "Child 2").build());

    // Pause while children are running
    pause();

    child1.set_status(ProgressStatus::Done);

    // Resume
    resume();

    child2.set_status(ProgressStatus::Done);
    parent.set_status(ProgressStatus::Done);
}

#[test]
fn test_flush_after_pause_resume() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    setup();

    let job = ProgressJobBuilder::new()
        .prop("message", "Flush after pause")
        .start();

    pause();
    job.prop("message", "Updated while paused");
    resume();

    // Flush after resume should work
    flush();

    job.set_status(ProgressStatus::Done);
}

#[test]
fn test_stop_while_paused() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    setup();

    let job = ProgressJobBuilder::new()
        .prop("message", "Stop while paused")
        .start();

    pause();
    stop();

    // Job still exists
    assert!(job.is_running());

    // Restore pause state for other tests
    resume();
}

#[test]
fn test_stop_clear_while_paused() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    setup();

    let job = ProgressJobBuilder::new()
        .prop("message", "Stop clear while paused")
        .start();

    pause();
    stop_clear();

    // Job still exists
    assert!(job.is_running());

    // Restore pause state for other tests
    resume();
}

#[test]
fn test_job_count_and_active_jobs() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    setup();
    clear_jobs();
    let initial_count = job_count();
    let initial_active = active_jobs();

    let job = ProgressJobBuilder::new().prop("message", "test").start();

    assert_eq!(job_count(), initial_count + 1);
    assert_eq!(active_jobs(), initial_active + 1);

    job.set_status(ProgressStatus::Done);
    assert_eq!(job_count(), initial_count + 1);
    assert_eq!(active_jobs(), initial_active);

    job.remove();
    assert_eq!(job_count(), initial_count);
}

#[test]
fn test_clear_jobs() {
    let _control = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    setup();
    clear_jobs();
    let _j1 = ProgressJobBuilder::new().prop("message", "a").start();
    let _j2 = ProgressJobBuilder::new().prop("message", "b").start();
    assert!(job_count() >= 2);

    clear_jobs();
    assert_eq!(job_count(), 0);

    // A subsequent job starts fresh
    let _j3 = ProgressJobBuilder::new().prop("message", "c").start();
    assert_eq!(job_count(), 1);
    clear_jobs();
}
