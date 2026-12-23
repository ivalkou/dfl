pub mod codex;
pub mod pi;

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::ast::AgentSpec;
use crate::cancel;
use crate::error::{Error, Result};
use crate::interp::RunDirs;
use pi::PiStats;

fn build_agent_prompt(
    agent: &AgentSpec,
    reads: &[String],
    writes: &[String],
    run_dirs: &RunDirs,
) -> String {
    let mut header = format!("You are DFL agent '{}'.", agent.name);
    if !reads.is_empty() {
        header.push_str(&format!("\nInput files:\n{}", reads.join("\n")));
    }
    if !writes.is_empty() {
        header.push_str(&format!(
            "\nOutput files (you must create them):\n{}",
            writes.join("\n")
        ));
    }
    header.push_str(&format!(
        "\nArtifacts directory: {}",
        run_dirs.artifacts_dir.display()
    ));
    header.push_str(&format!(
        "\nScratch directory (intermediate files, not validated): {}",
        run_dirs.tmp_dir.display()
    ));
    format!("{header}\n\n{}", agent.prompt)
}

struct AgentDeadline {
    what: String,
    started: Instant,
    timeout: Duration,
}

impl AgentDeadline {
    fn new(name: &str, timeout: Duration) -> Self {
        Self {
            what: format!("agent '{name}'"),
            started: Instant::now(),
            timeout,
        }
    }

    fn timeout_error(&self) -> Error {
        Error::runtime(
            format!(
                "{} timed out after {}",
                self.what,
                crate::config::format_timeout(self.timeout)
            ),
            None,
        )
    }

    fn check(&self) -> Result<()> {
        if cancel::is_cancelled() {
            return Err(Error::interrupted(format!("{} interrupted", self.what)));
        }
        if self.started.elapsed() >= self.timeout {
            return Err(self.timeout_error());
        }
        Ok(())
    }
}

trait Stream {
    const REPORT_ON_FAILURE: bool = false;

    fn stats(&self) -> &PiStats;
    fn feed_line(&mut self, line: &str) -> std::result::Result<(), String>;
    fn finish(
        &mut self,
        step_log: &Path,
        stderr_log: &Path,
    ) -> std::result::Result<Option<String>, String>;
}

#[allow(clippy::too_many_arguments)]
fn execute<S: Stream>(
    mut command: Command,
    adapter: &str,
    summary: &mut S,
    workspace: &Path,
    envs: &[(String, String)],
    step_log: &Path,
    stderr_log: &Path,
    deadline: &AgentDeadline,
    stats: &mut PiStats,
    on_stats: Option<&dyn Fn(&PiStats)>,
) -> Result<Option<String>> {
    let what = &deadline.what;
    let started = deadline.started;
    let agent_timeout = deadline.timeout;
    let open = |path: &Path| {
        OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path)
            .map_err(|err| {
                Error::runtime(
                    format!("failed to open log '{}': {err}", path.display()),
                    None,
                )
            })
    };
    let mut step_file = open(step_log)?;
    let stderr = open(stderr_log)?;
    // Capture stdout in a regular file rather than a pipe: a background
    // descendant that inherits the descriptor must not keep the adapter
    // blocked after the direct agent process has exited.
    let (mut capture, capture_writer) = CaptureFile::create(step_log)?;

    command
        .current_dir(workspace)
        .stdout(Stdio::from(capture_writer))
        .stderr(Stdio::from(stderr));
    for (key, value) in envs {
        command.env(key, value);
    }
    #[cfg(unix)]
    command.process_group(0);
    deadline.check()?;
    let mut child = match command.spawn() {
        Ok(child) => {
            drop(command);
            child
        }
        Err(err) => {
            return Err(Error::runtime(
                format!("failed to start {what}: {err}"),
                None,
            ));
        }
    };

    let mut first_error: Option<String> = None;
    let mut total_bytes = 0usize;
    let mut ended_with_lf = false;
    let mut pending = Vec::new();
    let mut fatal_error: Option<String> = None;
    let mut status: Option<ExitStatus> = None;
    let mut buffer = [0u8; 8192];
    let mut child_cancel = cancel::ChildCancel::new();
    let mut timed_out = false;
    'drain: loop {
        let cancelled = cancel::is_cancelled();
        if !cancelled && !timed_out && status.is_none() {
            match cancel::check_deadline(&mut child, started, agent_timeout) {
                Ok(cancel::DeadlineState::NotDue) => {}
                Ok(cancel::DeadlineState::Exited(exit_status)) => status = Some(exit_status),
                Ok(cancel::DeadlineState::TimedOut) => {
                    timed_out = true;
                    child_cancel.request_stop(child.id());
                }
                Err(err) => {
                    fatal_error = Some(format!("failed to wait for {what}: {err}"));
                    break 'drain;
                }
            }
        }
        child_cancel.poll(child.id());
        let mut read_some = false;
        loop {
            if cancel::is_cancelled() || timed_out {
                break;
            }
            if status.is_none() {
                match cancel::check_deadline(&mut child, started, agent_timeout) {
                    Ok(cancel::DeadlineState::NotDue) => {}
                    Ok(cancel::DeadlineState::Exited(exit_status)) => {
                        status = Some(exit_status);
                    }
                    Ok(cancel::DeadlineState::TimedOut) => {
                        timed_out = true;
                        child_cancel.request_stop(child.id());
                        child_cancel.poll(child.id());
                        break;
                    }
                    Err(err) => {
                        fatal_error = Some(format!("failed to wait for {what}: {err}"));
                        break 'drain;
                    }
                }
            }
            match capture.reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    read_some = true;
                    let chunk = &buffer[..n];
                    total_bytes += n;
                    ended_with_lf = chunk.last() == Some(&b'\n');
                    if let Err(err) = step_file.write_all(chunk) {
                        fatal_error = Some(format!(
                            "failed to write JSONL log '{}': {err}",
                            step_log.display()
                        ));
                        break 'drain;
                    }
                    if cancel::is_cancelled() || timed_out {
                        break;
                    }
                    pending.extend_from_slice(chunk);
                    while let Some(position) = pending.iter().position(|byte| *byte == b'\n') {
                        if cancel::is_cancelled() || timed_out {
                            break;
                        }
                        let line: Vec<u8> = pending.drain(..=position).collect();
                        if first_error.is_some() {
                            continue;
                        }
                        let content = &line[..line.len() - 1];
                        let content = content.strip_suffix(b"\r").unwrap_or(content);
                        match std::str::from_utf8(content) {
                            Ok(line) => {
                                let previous_stats = summary.stats().clone();
                                let feed_result = summary.feed_line(line);
                                if summary.stats() != &previous_stats {
                                    if let Some(callback) = on_stats {
                                        callback(summary.stats());
                                    }
                                }
                                if let Err(err) = feed_result {
                                    first_error = Some(err);
                                }
                            }
                            Err(_) => {
                                first_error = Some(format!(
                                        "failed to read JSONL log '{}': stream did not contain valid UTF-8",
                                        step_log.display()
                                    ));
                            }
                        }
                    }
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    fatal_error = Some(format!(
                        "failed to read JSONL log '{}': {err}",
                        step_log.display()
                    ));
                    break 'drain;
                }
            }
        }
        if status.is_some() {
            let stopping = cancel::is_cancelled() || timed_out;
            if !stopping || !cancel::process_group_alive(child.id()) {
                break;
            }
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        match child.try_wait() {
            Ok(Some(exit_status)) => status = Some(exit_status),
            Ok(None) => {
                if !read_some {
                    thread::sleep(Duration::from_millis(5));
                }
            }
            Err(err) => {
                fatal_error = Some(format!("failed to wait for {what}: {err}"));
                break;
            }
        }
    }
    if let Some(err) = fatal_error {
        *stats = summary.stats().clone();
        cancel::terminate_and_reap(&mut child, &mut child_cancel);
        return Err(Error::runtime(format!("{what}: {err}"), None));
    }
    if cancel::is_cancelled() {
        *stats = summary.stats().clone();
        if status.is_none() {
            cancel::terminate_and_reap(&mut child, &mut child_cancel);
        }
        return Err(Error::interrupted(format!("{what} interrupted")));
    }
    if timed_out {
        // Preserve any partial output still buffered in the capture file
        // without feeding it into normal stream validation/summary output.
        let mut tail = [0u8; 8192];
        loop {
            match capture.reader.read(&mut tail) {
                Ok(0) => break,
                Ok(n) => {
                    let _ = step_file.write_all(&tail[..n]);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        *stats = summary.stats().clone();
        return Err(deadline.timeout_error());
    }
    let status = status.expect("child status is observed before leaving the drain loop");

    *stats = summary.stats().clone();
    if !status.success() {
        if S::REPORT_ON_FAILURE && ended_with_lf && first_error.is_none() {
            let _ = summary.finish(step_log, stderr_log);
        }
        let detail = first_error
            .map(|message| format!(": {message}"))
            .unwrap_or_default();
        return Err(Error::runtime(
            format!("{what} exited with an error: {status}{detail}"),
            None,
        ));
    }
    let summary_result = if total_bytes == 0 {
        Err(format!("{adapter} produced no JSONL events"))
    } else if !ended_with_lf {
        Err(format!("{adapter} JSONL stream does not end with LF"))
    } else if let Some(err) = first_error {
        Err(err)
    } else {
        summary.finish(step_log, stderr_log)
    };
    summary_result.map_err(|message| Error::runtime(format!("{what}: {message}"), None))
}

struct CaptureFile {
    path: PathBuf,
    reader: fs::File,
}

impl CaptureFile {
    fn create(step_log: &Path) -> Result<(Self, fs::File)> {
        let name = step_log
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "step".to_string());
        let path =
            step_log.with_file_name(format!(".{name}.{}.stdout.capture", std::process::id()));
        let writer = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .map_err(|err| {
                Error::runtime(
                    format!(
                        "failed to create stdout capture '{}': {err}",
                        path.display()
                    ),
                    None,
                )
            })?;
        let reader = OpenOptions::new().read(true).open(&path).map_err(|err| {
            Error::runtime(
                format!("failed to open stdout capture '{}': {err}", path.display()),
                None,
            )
        })?;
        Ok((Self { path, reader }, writer))
    }
}

impl Drop for CaptureFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
