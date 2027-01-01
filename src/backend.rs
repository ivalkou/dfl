//! Output and progress backend seam for the library.
//!
//! Core modules emit output and live progress through the process-wide
//! [`Backend`] installed by the CLI/TUI binary. Without an installed backend,
//! the library falls back to [`DefaultBackend`], a headless plain-text sink.

use std::any::Any;
use std::io::{self, Write};
use std::path::Path;
use std::time::Instant;

use crate::error::{Error, Result};
use crate::style::ReportBlock;

/// Token and cost usage displayed in the live status footer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StatusUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub total_tokens: u64,
    pub cost_total: f64,
    pub cost_reported: bool,
}

/// Outcome reported when a tracked statement finishes.
pub enum TrackOutcome<'a> {
    Done,
    Suspended,
    Interrupted,
    Failed(&'a str),
}

/// CLI/TUI output and progress hook installed by the binary.
///
/// The installed backend handles output and terminal interaction; `report` and
/// `progress` forward every output and live-status operation through this
/// trait. Without an installed backend, [`DefaultBackend`] writes plain text
/// to stdout and stderr.
pub trait Backend: Send + Sync {
    // Output.
    fn stdout_jsonl(&self, line: &str);
    fn stdout_line(&self, line: &str);
    fn stdout_block(&self, block: &str);
    fn stdout_wrapped_block(&self, block: &str);
    fn stdout_unlimited_line(&self, line: &str);
    fn stdout_unlimited_block(&self, block: &str);
    fn stderr_line(&self, line: &str);
    fn echo_step_stderr(&self, path: &Path, prefix: &str, verbose: bool, text_mode: bool);
    fn active_count(&self) -> usize;
    fn begin_tool_line(&self, key: &str, line: &str);
    fn finish_tool_line(&self, key: &str, block: &str);
    fn discard_tool_line(&self, key: &str);
    fn defer_block(&self, block: ReportBlock, stderr: bool);

    // Progress and live view.
    fn live_active(&self) -> bool;
    fn live_activity(&self, text: &str);
    /// A new iteration of the currently tracked `until` is about to start.
    fn live_iteration(&self, _iteration: u32, _max: u32) {}
    fn live_answer(&self, text: Option<&str>);
    fn live_failed(&self);
    fn live_set_run_dir(&self, dir: &Path);
    fn live_agent_log(&self, path: &Path);
    /// Current attempt number when the dashboard publishes only checked answers.
    fn live_agent_step(&self) -> Option<usize> {
        None
    }
    fn defer(&self, text: &str, stderr: bool);
    fn set_status_footer(
        &self,
        workspace: String,
        branch: Option<String>,
        started: Instant,
        usage: StatusUsage,
    );
    fn set_status_usage(&self, usage: StatusUsage);
    fn clear_status_footer(&self);
    fn start_activity(
        &self,
        step: usize,
        agent: &str,
        profile: Option<&str>,
        model: Option<&str>,
    ) -> Box<dyn Any>;
    fn register_activity(&self, step: usize, agent: &str, model: Option<&str>) -> Box<dyn Any>;
    fn external(&self, line: &str) -> Box<dyn Any>;
    fn live_summary(&self, text: String, stats: String, resume_line: Option<String>);
    fn live_output_enabled(&self) -> bool;

    // Statement tracking.
    fn track_begin(&self, addr: &str) -> Box<dyn Any>;
    fn track_end(&self, guard: Box<dyn Any>, outcome: TrackOutcome<'_>);
}

/// Headless plain-text backend used when the binary installs none.
///
/// It writes output lines and blocks to stdout and diagnostics to stderr with
/// no colors, live status, tool lines, or other terminal decorations.
pub struct DefaultBackend;

impl DefaultBackend {
    fn write_stdout_line(line: &str) {
        let stdout = io::stdout();
        let mut handle = stdout.lock();
        let _ = writeln!(handle, "{line}");
    }

    fn write_stdout_block(block: &str) {
        let stdout = io::stdout();
        let mut handle = stdout.lock();
        let _ = handle.write_all(block.as_bytes());
        if !block.ends_with('\n') {
            let _ = handle.write_all(b"\n");
        }
        let _ = handle.flush();
    }
}

impl Backend for DefaultBackend {
    fn stdout_jsonl(&self, line: &str) {
        Self::write_stdout_line(line);
    }

    fn stdout_line(&self, line: &str) {
        Self::write_stdout_line(line);
    }

    fn stdout_block(&self, block: &str) {
        Self::write_stdout_block(block);
    }

    fn stdout_wrapped_block(&self, block: &str) {
        Self::write_stdout_block(block);
    }

    fn stdout_unlimited_line(&self, line: &str) {
        Self::write_stdout_line(line);
    }

    fn stdout_unlimited_block(&self, block: &str) {
        Self::write_stdout_block(block);
    }

    fn stderr_line(&self, line: &str) {
        let stderr = io::stderr();
        let mut handle = stderr.lock();
        let _ = writeln!(handle, "{line}");
        let _ = handle.flush();
    }

    fn echo_step_stderr(&self, path: &Path, prefix: &str, verbose: bool, _text_mode: bool) {
        let Ok(content) = std::fs::read_to_string(path) else {
            return;
        };
        let lines: Vec<_> = content.lines().collect();
        let start = if verbose {
            0
        } else {
            lines.len().saturating_sub(5)
        };
        for line in &lines[start..] {
            self.stderr_line(&format!("{prefix}{line}"));
        }
    }

    fn active_count(&self) -> usize {
        0
    }

    fn begin_tool_line(&self, _key: &str, _line: &str) {}

    fn finish_tool_line(&self, _key: &str, _block: &str) {}

    fn discard_tool_line(&self, _key: &str) {}

    fn defer_block(&self, _block: ReportBlock, _stderr: bool) {}

    fn live_active(&self) -> bool {
        false
    }

    fn live_activity(&self, _text: &str) {}

    fn live_answer(&self, _text: Option<&str>) {}

    fn live_failed(&self) {}

    fn live_set_run_dir(&self, _dir: &Path) {}

    fn live_agent_log(&self, _path: &Path) {}

    fn defer(&self, _text: &str, _stderr: bool) {}

    fn set_status_footer(
        &self,
        _workspace: String,
        _branch: Option<String>,
        _started: Instant,
        _usage: StatusUsage,
    ) {
    }

    fn set_status_usage(&self, _usage: StatusUsage) {}

    fn clear_status_footer(&self) {}

    fn start_activity(
        &self,
        _step: usize,
        _agent: &str,
        _profile: Option<&str>,
        _model: Option<&str>,
    ) -> Box<dyn Any> {
        Box::new(())
    }

    fn register_activity(&self, _step: usize, _agent: &str, _model: Option<&str>) -> Box<dyn Any> {
        Box::new(())
    }

    fn external(&self, _line: &str) -> Box<dyn Any> {
        Box::new(())
    }

    fn live_summary(&self, _text: String, _stats: String, _resume_line: Option<String>) {}

    fn live_output_enabled(&self) -> bool {
        false
    }

    fn track_begin(&self, _addr: &str) -> Box<dyn Any> {
        Box::new(())
    }

    fn track_end(&self, _guard: Box<dyn Any>, _outcome: TrackOutcome<'_>) {}
}

static DEFAULT_BACKEND: DefaultBackend = DefaultBackend;
static INSTALLED: std::sync::OnceLock<&'static dyn Backend> = std::sync::OnceLock::new();

/// Installs the process-wide output and progress backend.
///
/// A backend can be installed only once; repeated calls return an error.
pub fn install(backend: &'static dyn Backend) -> Result<()> {
    INSTALLED
        .set(backend)
        .map_err(|_| Error::runtime("output backend is already installed", None))
}

/// Returns the installed backend, or the headless plain fallback.
pub(crate) fn backend() -> &'static dyn Backend {
    INSTALLED.get().copied().unwrap_or(&DEFAULT_BACKEND)
}
