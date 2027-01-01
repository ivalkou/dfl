//! Core-to-progress boundary.
//!
//! Core modules report progress and live status through the installed output
//! backend instead of calling the terminal UI directly.

use std::any::Any;
use std::path::Path;
use std::time::Instant;

use crate::backend::{backend, StatusUsage, TrackOutcome};
use crate::error::Error;

pub(crate) fn active() -> bool {
    backend().live_active()
}

pub(crate) fn activity(text: &str) {
    backend().live_activity(text)
}

pub(crate) fn iteration(iteration: u32, max: u32) {
    backend().live_iteration(iteration, max)
}

pub(crate) fn answer(text: Option<&str>) {
    backend().live_answer(text)
}

pub(crate) fn failed() {
    backend().live_failed()
}

pub(crate) fn track<T>(
    addr: &str,
    exec: impl FnOnce() -> T,
    error: impl FnOnce(&T) -> Option<&Error>,
) -> T {
    track_item(addr, exec, error, |_| false)
}

pub(crate) fn track_item<T>(
    addr: &str,
    exec: impl FnOnce() -> T,
    error: impl FnOnce(&T) -> Option<&Error>,
    suspended: impl FnOnce(&T) -> bool,
) -> T {
    let backend = backend();
    let guard = backend.track_begin(addr);
    let result = exec();
    let outcome = match error(&result) {
        None if suspended(&result) => TrackOutcome::Suspended,
        None => TrackOutcome::Done,
        Some(err) if err.is_interrupted() => TrackOutcome::Interrupted,
        Some(err) => TrackOutcome::Failed(&err.message),
    };
    backend.track_end(guard, outcome);
    result
}

pub(crate) fn defer_line(text: &str) {
    backend().defer(text, false)
}

pub(crate) fn set_run_dir(dir: &Path) {
    backend().live_set_run_dir(dir)
}

pub(crate) fn set_status_footer(
    workspace: String,
    branch: Option<String>,
    started: Instant,
    usage: StatusUsage,
) {
    backend().set_status_footer(workspace, branch, started, usage)
}

pub(crate) fn set_status_usage(usage: StatusUsage) {
    backend().set_status_usage(usage)
}

pub(crate) fn clear_status_footer() {
    backend().clear_status_footer()
}

pub(crate) fn start_activity(
    step: usize,
    agent: &str,
    profile: Option<&str>,
    model: Option<&str>,
) -> Box<dyn Any> {
    backend().start_activity(step, agent, profile, model)
}

pub(crate) fn register_activity(step: usize, agent: &str, model: Option<&str>) -> Box<dyn Any> {
    backend().register_activity(step, agent, model)
}

pub(crate) fn external(line: &str) -> Box<dyn Any> {
    backend().external(line)
}

pub(crate) fn agent_log(path: &Path) {
    backend().live_agent_log(path)
}

pub(crate) fn summary(text: String, stats: String, resume_line: Option<String>) {
    backend().live_summary(text, stats, resume_line)
}

pub(crate) fn output_enabled() -> bool {
    backend().live_output_enabled()
}
