//! Core-to-progress boundary.
//!
//! Core modules report progress and live status through this seam instead of
//! calling the terminal UI directly. The console owns the terminal
//! implementation, and these thin forwarders preserve its behavior.

use std::path::Path;
use std::time::Instant;

use crate::console;
use crate::error::Result;

pub(crate) fn active() -> bool {
    console::live_active()
}

pub(crate) fn activity(text: &str) {
    console::live_activity(text)
}

pub(crate) fn answer(text: Option<&str>) {
    console::live_answer(text)
}

pub(crate) fn failed() {
    console::live_failed()
}

pub(crate) fn track<T>(addr: &str, exec: impl FnOnce() -> Result<T>) -> Result<T> {
    console::live_track(addr, exec)
}

pub(crate) fn defer_line(text: &str) {
    console::defer(text, false)
}

pub(crate) fn set_run_dir(dir: &Path) {
    console::live_set_run_dir(dir)
}

pub(crate) fn set_status_footer(
    workspace: String,
    branch: Option<String>,
    started: Instant,
    usage: console::StatusUsage,
) {
    console::set_status_footer(workspace, branch, started, usage)
}

pub(crate) fn set_status_usage(usage: console::StatusUsage) {
    console::set_status_usage(usage)
}

pub(crate) fn clear_status_footer() {
    console::clear_status_footer()
}

pub(crate) fn start_activity(
    step: usize,
    agent: &str,
    model: Option<&str>,
) -> console::ActivityGuard {
    console::start_activity(step, agent, model)
}

pub(crate) fn register_activity(
    step: usize,
    agent: &str,
    model: Option<&str>,
) -> console::ActivityGuard {
    console::register_activity(step, agent, model)
}

pub(crate) fn external(line: &str) -> impl Drop {
    console::external(line)
}

pub(crate) fn agent_log(path: &Path) {
    console::live_agent_log(path)
}

pub(crate) fn summary(text: String, stats: String, resume_line: Option<String>) {
    console::live_summary(text, stats, resume_line)
}

pub(crate) fn output_enabled() -> bool {
    console::live_output_enabled()
}
