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
use crate::interp::{PinnedDir, RunDirs};
use pi::PiStats;

/// Start isolated steps with Git pointed at the snapshot by discovery, not
/// at the caller's repository (e.g. when DFL runs from a Git hook). Apply
/// explicit step environment overrides after this inherited-environment filter.
pub(crate) fn step_command(exe: &str, workspace: &Path, dirs: &RunDirs) -> Command {
    step_command_os(std::ffi::OsStr::new(exe), workspace, dirs)
}

pub(crate) fn step_command_path(exe: &Path, workspace: &Path, dirs: &RunDirs) -> Command {
    step_command_os(exe.as_os_str(), workspace, dirs)
}

fn step_command_os(exe: &std::ffi::OsStr, workspace: &Path, dirs: &RunDirs) -> Command {
    let mut cmd = Command::new(exe);
    if workspace.starts_with(dirs.run_dir.join("workspace")) {
        // Git's rev-parse --local-env-vars plus discovery, hook and config overrides.
        for (key, _) in std::env::vars_os() {
            let Some(name) = key.to_str() else { continue };
            if name.starts_with("GIT_CONFIG_")
                || matches!(
                    name,
                    "GIT_DIR"
                        | "GIT_COMMON_DIR"
                        | "GIT_WORK_TREE"
                        | "GIT_IMPLICIT_WORK_TREE"
                        | "GIT_INDEX_FILE"
                        | "GIT_OBJECT_DIRECTORY"
                        | "GIT_ALTERNATE_OBJECT_DIRECTORIES"
                        | "GIT_GRAFT_FILE"
                        | "GIT_SHALLOW_FILE"
                        | "GIT_NO_REPLACE_OBJECTS"
                        | "GIT_REPLACE_REF_BASE"
                        | "GIT_PREFIX"
                        | "GIT_NAMESPACE"
                        | "GIT_DISCOVERY_ACROSS_FILESYSTEM"
                        | "GIT_QUARANTINE_PATH"
                        | "GIT_CONFIG"
                )
            {
                cmd.env_remove(key);
            }
        }
        // Never discover the enclosing checkout from tmp, artifacts, or a
        // workspace whose private .git has been removed.
        cmd.env("GIT_CEILING_DIRECTORIES", &dirs.run_dir);
    }
    cmd
}

// Pi's status extension and Codex's Orca hooks must not report a nested
// agent as the owner of DFL's pane. Keep CLI, workspace and terminal context
// and leave unrelated extensions and hooks enabled.
pub(crate) fn agent_env(command: &mut Command, envs: &[(String, String)]) {
    fn orca_status(key: &str) -> bool {
        key.starts_with("ORCA_AGENT_HOOK_")
            || matches!(
                key,
                "ORCA_PANE_KEY"
                    | "ORCA_AGENT_PANE"
                    | "ORCA_AGENT_LAUNCH"
                    | "ORCA_AGENT_LAUNCH_TOKEN"
                    | "ORCA_STRUCTURED_SESSION"
                    | "ORCA_PI_STATUS_OWNED"
                    | "ORCA_PI_TITLE_MARKER_OWNED"
                    | "ORCA_CUSTOM_HOOK_PATH"
            )
    }
    for (key, _) in std::env::vars_os() {
        if key.to_str().is_some_and(orca_status) {
            command.env_remove(key);
        }
    }
    for (key, value) in envs {
        if !orca_status(key) {
            command.env(key, value);
        }
    }
}

// The interpreter owns the private directory and its lifetime. Only resume a
// session whose native header and streamed identity agree with the saved ID.
struct Session<'a> {
    dir: &'a Path,
    id: Option<String>,
    prefix: Option<(usize, String)>,
    correction: bool,
}

fn session_error() -> Error {
    Error::runtime(
        "missing or inconsistent native agent session; cannot continue",
        None,
    )
}

impl<'a> Session<'a> {
    fn open(agent: &'a AgentSpec) -> Result<Option<Self>> {
        if agent.retries == 0 && !agent.correction {
            return Ok(None);
        }
        let dir = agent.session_dir.as_deref().ok_or_else(session_error)?;
        if !dir.is_absolute() || !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
            return Err(session_error());
        }
        let marker = dir.join("session.id");
        let id = match fs::symlink_metadata(&marker) {
            Ok(m) if m.is_file() => Some(fs::read_to_string(marker).map_err(|_| session_error())?),
            Err(e) if !agent.correction && e.kind() == ErrorKind::NotFound => None,
            _ => return Err(session_error()),
        };
        if id.is_none()
            && !matches!(fs::symlink_metadata(dir.join("started")), Err(e) if e.kind() == ErrorKind::NotFound)
        {
            return Err(session_error());
        }
        let prefix = if id.is_some() {
            let path = dir.join("history.pin");
            if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
                return Err(session_error());
            }
            let saved = fs::read_to_string(path).map_err(|_| session_error())?;
            let (len, hash) = saved.split_once(':').ok_or_else(session_error)?;
            Some((len.parse().map_err(|_| session_error())?, hash.to_owned()))
        } else {
            None
        };
        Ok(Some(Self {
            dir,
            id,
            prefix,
            correction: agent.correction,
        }))
    }

    // A crash before we learn the native ID must not permit a second launch.
    fn start(&self) -> Result<()> {
        if self.id.is_none() {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(self.dir.join("started"))
                .map_err(|_| session_error())?;
        }
        Ok(())
    }

    fn finish(
        &mut self,
        id: Option<&str>,
        workspace: &Path,
        pi: bool,
        completed: bool,
        locate: impl FnOnce(&str) -> Result<PathBuf>,
    ) -> Result<()> {
        if !completed && self.id.is_some() {
            return Ok(());
        }
        let id = id.filter(|id| !id.is_empty()).ok_or_else(session_error)?;
        self.verify(&locate(id)?, id, workspace, pi, completed)?;
        if let Some(expected) = &self.id {
            if expected != id {
                return Err(session_error());
            }
        } else {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(self.dir.join("session.id"))
                .and_then(|mut file| file.write_all(id.as_bytes()))
                .map_err(|e| Error::runtime(format!("cannot save native session ID: {e}"), None))?;
        }
        let (len, hash) = self.prefix.as_ref().ok_or_else(session_error)?;
        let tmp = self.dir.join("history.pin.tmp");
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .and_then(|mut file| write!(file, "{len}:{hash}"))
            .and_then(|_| fs::rename(tmp, self.dir.join("history.pin")))
            .map_err(|_| session_error())
    }

    // Native histories are append-only, including compaction and interrupted
    // turns. Verify the saved bytes before launch, then require a fresh exchange
    // after that boundary before publishing a successful turn.
    fn verify(
        &mut self,
        path: &Path,
        id: &str,
        workspace: &Path,
        pi: bool,
        completed: bool,
    ) -> Result<()> {
        use crate::journal::fingerprint_bytes;
        use crate::json::{parse_json_line, Json};
        if !fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
            return Err(session_error());
        }
        let history = fs::read_to_string(path).map_err(|_| session_error())?;
        let mut lines = history.split_inclusive('\n');
        let header = lines
            .next()
            .and_then(parse_json_line)
            .ok_or_else(session_error)?;
        let metadata = match (pi, header.get("type").and_then(Json::as_str)) {
            (true, Some("session")) => &header,
            (false, Some("session_meta")) => header.get("payload").ok_or_else(session_error)?,
            _ => return Err(session_error()),
        };
        if metadata.get("id").and_then(Json::as_str) != Some(id)
            || metadata.get("cwd").and_then(Json::as_str).map(Path::new) != Some(workspace)
            || !history.ends_with('\n')
        {
            return Err(session_error());
        }
        if let Some((len, hash)) = &self.prefix {
            let saved = history.get(..*len).ok_or_else(session_error)?;
            if !saved.ends_with('\n') || fingerprint_bytes(saved.as_bytes()) != *hash {
                return Err(session_error());
            }
            if completed {
                lines = history[*len..].split_inclusive('\n');
            }
        }
        let mut user = false;
        let mut answered = false;
        for line in lines {
            let entry = parse_json_line(line).ok_or_else(session_error)?;
            let kind = entry
                .get("type")
                .and_then(Json::as_str)
                .ok_or_else(session_error)?;
            let message = match (pi, kind) {
                (true, "message") => entry.get("message").ok_or_else(session_error)?,
                (false, "response_item") => {
                    let payload = entry.get("payload").ok_or_else(session_error)?;
                    if payload.get("type").and_then(Json::as_str) != Some("message") {
                        continue;
                    }
                    payload
                }
                _ => continue,
            };
            let role = match message.get("role").and_then(Json::as_str) {
                Some(role @ ("user" | "assistant")) => role,
                _ => continue,
            };
            let text_kind = match (pi, role) {
                (true, _) => "text",
                (false, "user") => "input_text",
                _ => "output_text",
            };
            let meaningful = match message.get("content") {
                Some(Json::String(text)) if pi => !text.trim().is_empty(),
                Some(Json::Array(parts)) => parts.iter().any(|part| {
                    part.get("type").and_then(Json::as_str) == Some(text_kind)
                        && part
                            .get("text")
                            .and_then(Json::as_str)
                            .is_some_and(|s| !s.trim().is_empty())
                }),
                _ => false,
            };
            if meaningful {
                if role == "user" {
                    user = true;
                } else if user {
                    answered = true;
                }
            }
        }
        if !user || ((completed || self.correction) && !answered) {
            return Err(session_error());
        }
        self.prefix = Some((history.len(), fingerprint_bytes(history.as_bytes())));
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod session_tests;

fn build_agent_prompt(
    agent: &AgentSpec,
    reads: &[String],
    writes: &[String],
    run_dirs: &RunDirs,
) -> String {
    if agent.correction {
        return agent.prompt.clone();
    }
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

fn open_log(log_dir: &PinnedDir, path: &Path) -> Result<fs::File> {
    log_dir.check_file(path)?;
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
    log_dir: &PinnedDir,
    deadline: &AgentDeadline,
    stats: &mut PiStats,
    on_stats: Option<&dyn Fn(&PiStats)>,
) -> Result<Option<String>> {
    let what = &deadline.what;
    let started = deadline.started;
    let agent_timeout = deadline.timeout;
    let mut step_file = open_log(log_dir, step_log)?;
    let stderr = open_log(log_dir, stderr_log)?;
    // Capture stdout in a regular file rather than a pipe: a background
    // descendant that inherits the descriptor must not keep the adapter
    // blocked after the direct agent process has exited.
    let (mut capture, capture_writer) = CaptureFile::create(step_log)?;

    command
        .current_dir(workspace)
        .stdout(Stdio::from(capture_writer))
        .stderr(Stdio::from(stderr));
    agent_env(&mut command, envs);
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
    let mut summarized_bytes = 0u64;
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
                                } else {
                                    summarized_bytes += (position + 1) as u64;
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
    let cancelled = cancel::is_cancelled();
    if cancelled || timed_out {
        if status.is_none() {
            cancel::terminate_and_reap(&mut child, &mut child_cancel);
        }
        // A chunk may already be logged but only partially parsed. Preserve the
        // last summarized line boundary for history before draining raw stdout.
        let marker = step_log.with_extension("summary-bytes");
        if log_dir.check_parent(&marker).is_ok() {
            let _ = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(marker)
                .and_then(|mut file| file.write_all(&summarized_bytes.to_le_bytes()));
        }
        // Copy only unread bytes, including output written during shutdown.
        // Do not feed them to the summary or let a log error mask the stop reason.
        let _ = std::io::copy(&mut capture.reader, &mut step_file);
        *stats = summary.stats().clone();
        return Err(if cancelled {
            Error::interrupted(format!("{what} interrupted"))
        } else {
            deadline.timeout_error()
        });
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
