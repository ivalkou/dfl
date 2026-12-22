//! Native pi adapter: builds pi invocations, writes JSONL logs, and prints
//! a concise summary without shell scripts or jq.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::Duration;

use crate::ast::AgentSpec;
use crate::cancel;
use crate::console;
use crate::error::{Error, Result};
use crate::interp::RunDirs;
use crate::json::{parse_json_line, Json};
use crate::report::{self, json_string, OutputFormat};

#[derive(Clone)]
pub struct PiAdapter {
    tokens: Vec<String>,
}

/// Validates the executable plus the allowlisted tail of a pi command line.
pub fn validate_pi_command(tokens: &[String]) -> Result<()> {
    if tokens.is_empty() || tokens[0].is_empty() {
        return Err(Error::runtime(
            "pi command must not be empty (set :pi-command, --pi-command, DFL_PI_CMD, or PI_BIN)",
            None,
        ));
    }
    crate::ast::validate_pi_flags(&tokens[1..])
        .map_err(|message| Error::runtime(format!("pi command: {message}"), None))
}

impl PiAdapter {
    pub fn new(tokens: Vec<String>) -> Result<Self> {
        validate_pi_command(&tokens)?;
        Ok(Self { tokens })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_agent(
        &self,
        step: usize,
        agent: &AgentSpec,
        reads: &[String],
        writes: &[String],
        workspace: &Path,
        run_dirs: &RunDirs,
        envs: &[(String, String)],
        step_log: &Path,
        stderr_log: &Path,
        run_id: &str,
        output_format: OutputFormat,
        verbose: bool,
        stats: &mut PiStats,
    ) -> Result<Option<String>> {
        let mut args = agent_flags(&self.tokens, agent)?;
        args.push("--".to_string());
        args.push(build_agent_prompt(agent, reads, writes, run_dirs));
        self.execute(
            step,
            &agent.name,
            &args,
            workspace,
            envs,
            step_log,
            stderr_log,
            &format!("agent '{}'", agent.name),
            run_id,
            output_format,
            verbose,
            stats,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn execute(
        &self,
        step: usize,
        agent_name: &str,
        args: &[String],
        workspace: &Path,
        envs: &[(String, String)],
        step_log: &Path,
        stderr_log: &Path,
        what: &str,
        run_id: &str,
        output_format: OutputFormat,
        verbose: bool,
        stats: &mut PiStats,
    ) -> Result<Option<String>> {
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
        // blocked after the direct pi process has exited.
        let (mut capture, capture_writer) = CaptureFile::create(step_log)?;
        let mut command = Command::new(&self.tokens[0]);
        command
            .args(args)
            .current_dir(workspace)
            .stdin(Stdio::null())
            .stdout(Stdio::from(capture_writer))
            .stderr(Stdio::from(stderr));
        for (key, value) in envs {
            command.env(key, value);
        }
        #[cfg(unix)]
        command.process_group(0);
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
        let mut summary =
            PiStreamSummary::new(step, agent_name, run_id, workspace, output_format, verbose);
        let mut first_error: Option<String> = None;
        let mut total_bytes = 0usize;
        let mut ended_with_lf = false;
        let mut pending = Vec::new();
        let mut fatal_error: Option<String> = None;
        let mut status: Option<ExitStatus> = None;
        let mut buffer = [0u8; 8192];
        let mut child_cancel = cancel::ChildCancel::new();
        'drain: loop {
            child_cancel.poll(child.id());
            let mut read_some = false;
            loop {
                if cancel::is_cancelled() {
                    break;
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
                        pending.extend_from_slice(chunk);
                        while let Some(position) = pending.iter().position(|byte| *byte == b'\n') {
                            let line: Vec<u8> = pending.drain(..=position).collect();
                            if first_error.is_some() {
                                continue;
                            }
                            let content = &line[..line.len() - 1];
                            let content = content.strip_suffix(b"\r").unwrap_or(content);
                            match std::str::from_utf8(content) {
                                Ok(line) => {
                                    if let Err(err) = summary.feed_line(line) {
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
                if !cancel::is_cancelled() || !cancel::process_group_alive(child.id()) {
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
            *stats = summary.stats.clone();
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::runtime(format!("{what}: {err}"), None));
        }
        if cancel::is_cancelled() {
            *stats = summary.stats.clone();
            if status.is_none() {
                let _ = child.kill();
                let _ = child.wait();
            }
            return Err(Error::interrupted(format!("{what} interrupted")));
        }
        let status = status.expect("child status is observed before leaving the drain loop");
        let summary_result = if total_bytes == 0 {
            Err("pi produced no JSONL events".to_string())
        } else if !ended_with_lf {
            Err("pi JSONL stream does not end with LF".to_string())
        } else if let Some(err) = first_error {
            Err(err)
        } else {
            summary.finish(step_log, stderr_log)
        };
        *stats = summary.stats.clone();
        if !status.success() {
            return Err(Error::runtime(
                format!("{what} exited with an error: {status}"),
                None,
            ));
        }
        summary_result.map_err(|message| Error::runtime(format!("{what}: {message}"), None))?;
        let output = if summary.last_text.is_empty() {
            None
        } else {
            Some(summary.last_text)
        };
        Ok(output)
    }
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

pub(crate) fn agent_flags(tokens: &[String], agent: &AgentSpec) -> Result<Vec<String>> {
    let has_mcp = agent.mcp.as_ref().is_some_and(|mcp| !mcp.is_empty())
        || agent
            .tools
            .as_ref()
            .is_some_and(|tools| tools.iter().any(|tool| tool.starts_with("mcp__")));
    if has_mcp
        && tokens[1..]
            .iter()
            .chain(agent.pi_flags.iter())
            .any(|flag| flag == "--no-extensions" || flag == "-ne")
    {
        return Err(Error::runtime(
            format!(
                "agent '{}': MCP cannot be combined with --no-extensions/-ne",
                agent.name
            ),
            None,
        ));
    }

    let mut args = Vec::new();
    args.extend_from_slice(&tokens[1..]);
    args.extend(agent.pi_flags.iter().cloned());
    args.extend([
        "--mode".to_string(),
        "json".to_string(),
        "--no-session".to_string(),
    ]);
    if let Some(system_prompt) = &agent.system_prompt {
        args.push("--system-prompt".to_string());
        args.push(system_prompt.clone());
    }
    if let Some(instructions) = &agent.instructions {
        if !instructions.is_empty() {
            args.push("--append-system-prompt".to_string());
            args.push(instructions.clone());
        }
    }
    append_tool_args(&mut args, agent);
    if agent.skills.is_some() {
        args.push("--no-skills".to_string());
        for skill in &agent.resolved_skills {
            args.push("--skill".to_string());
            args.push(skill.clone());
        }
    }
    if let Some(model) = &agent.vars.model {
        args.push("--model".to_string());
        args.push(model.clone());
    }
    if let Some(thinking) = &agent.vars.thinking {
        args.push("--thinking".to_string());
        args.push(thinking.clone());
    }
    let provider_requested = tokens[1..]
        .iter()
        .chain(agent.pi_flags.iter())
        .any(|flag| flag == "--provider");
    ensure_provider_has_model(
        provider_requested,
        agent.vars.model.is_some(),
        &format!("agent '{}'", agent.name),
    )?;
    Ok(args)
}

fn ensure_provider_has_model(provider_requested: bool, has_model: bool, owner: &str) -> Result<()> {
    if provider_requested && !has_model {
        return Err(Error::runtime(
            format!("{owner}: --provider requires a model (set :model or :agent-vars)"),
            None,
        ));
    }
    Ok(())
}

pub(crate) fn format_pi_argv(executable: &str, flags: &[String], verbose: bool) -> String {
    fn quote(token: &str) -> String {
        if token.is_empty() {
            return "\"\"".to_string();
        }
        if token
            .chars()
            .all(|ch| !ch.is_whitespace() && ch != '"' && ch != '\\')
        {
            token.to_string()
        } else {
            format!("{token:?}")
        }
    }
    let mut parts = vec![quote(executable)];
    let mut i = 0;
    while i < flags.len() {
        let flag = &flags[i];
        parts.push(quote(flag));
        if matches!(flag.as_str(), "--system-prompt" | "--append-system-prompt")
            && i + 1 < flags.len()
        {
            if verbose {
                parts.push(quote(&flags[i + 1]));
            } else {
                parts.push("<elided>".to_string());
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    parts.join(" ")
}

fn append_tool_args(args: &mut Vec<String>, agent: &AgentSpec) {
    let mut allowlist = agent.tools.clone();
    let mut mcp_disabled = false;
    if let Some(mcp) = &agent.mcp {
        if mcp.is_empty() {
            mcp_disabled = true;
        } else {
            let list = allowlist.get_or_insert_with(|| {
                ["read", "bash", "edit", "write"]
                    .iter()
                    .map(|tool| (*tool).to_string())
                    .collect()
            });
            for discovery in ["codemode", "tool_search"] {
                if !list.iter().any(|tool| tool == discovery) {
                    list.push(discovery.to_string());
                }
            }
            for server in mcp {
                list.push(format!("mcp__{}__*", server.replace('-', "_")));
            }
        }
    }
    let has_mcp_pattern = allowlist
        .as_ref()
        .is_some_and(|list| list.iter().any(|tool| tool.starts_with("mcp__")));
    if let Some(list) = &allowlist {
        if list.is_empty() {
            args.push("--no-tools".to_string());
        } else {
            args.push("--tools".to_string());
            args.push(list.join(","));
        }
    }
    if !agent.exclude_tools.is_empty() {
        args.push("--exclude-tools".to_string());
        args.push(agent.exclude_tools.join(","));
    }
    if mcp_disabled || !has_mcp_pattern {
        args.push("--no-mcp".to_string());
    }
}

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

/// Splits a pi command override into argv without invoking a shell.
pub fn parse_command_line(raw: &str) -> Result<Vec<String>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut quote: Option<char> = None;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        match quote {
            Some(quote_char) => {
                if ch == quote_char {
                    quote = None;
                } else if quote_char == '"' && ch == '\\' {
                    let next = chars
                        .next()
                        .ok_or_else(|| Error::parse("unterminated escape in pi command", None))?;
                    current.push(next);
                } else {
                    current.push(ch);
                }
            }
            None => match ch {
                ' ' | '\t' | '\n' | '\r' => {
                    if has_token {
                        tokens.push(std::mem::take(&mut current));
                        has_token = false;
                    }
                }
                '\'' | '"' => {
                    quote = Some(ch);
                    has_token = true;
                }
                '\\' => {
                    let next = chars
                        .next()
                        .ok_or_else(|| Error::parse("unterminated escape in pi command", None))?;
                    current.push(next);
                    has_token = true;
                }
                _ => {
                    current.push(ch);
                    has_token = true;
                }
            },
        }
    }
    if let Some(quote_char) = quote {
        return Err(Error::parse(
            format!("unterminated {quote_char} quote in pi command"),
            None,
        ));
    }
    if has_token {
        tokens.push(current);
    }
    if tokens.is_empty() {
        return Err(Error::parse("pi command must not be empty", None));
    }
    Ok(tokens)
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PiStats {
    pub turns: u64,
    pub tools: u64,
    pub tool_errors: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub total_tokens: u64,
    pub cost_total: f64,
    pub cost_reported: bool,
}

impl PiStats {
    pub fn merge(&mut self, other: &PiStats) {
        self.turns += other.turns;
        self.tools += other.tools;
        self.tool_errors += other.tool_errors;
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.total_tokens += other.total_tokens;
        self.cost_total += other.cost_total;
        self.cost_reported |= other.cost_reported;
    }
}

struct ToolDetail {
    console: String,
    event: String,
}

struct PiStreamSummary {
    step: usize,
    agent: String,
    run_id: String,
    workspace: PathBuf,
    output_format: OutputFormat,
    verbose: bool,
    line_number: usize,
    saw_event: bool,
    saw_terminal: bool,
    last_text: String,
    stats: PiStats,
    tool_details: HashMap<String, ToolDetail>,
}

impl PiStreamSummary {
    fn new(
        step: usize,
        agent: &str,
        run_id: &str,
        workspace: &Path,
        output_format: OutputFormat,
        verbose: bool,
    ) -> Self {
        Self {
            step,
            agent: agent.to_string(),
            run_id: run_id.to_string(),
            workspace: workspace.to_path_buf(),
            output_format,
            verbose: verbose && !output_format.is_jsonl(),
            line_number: 0,
            saw_event: false,
            saw_terminal: false,
            last_text: String::new(),
            stats: PiStats::default(),
            tool_details: HashMap::new(),
        }
    }

    fn feed_line(&mut self, line: &str) -> std::result::Result<(), String> {
        self.line_number += 1;
        let index = self.line_number;
        if self.saw_terminal {
            return Err(format!("JSONL record after agent_settled at line {index}"));
        }
        let Some(value) = parse_json_line(line) else {
            return Err(format!("invalid JSONL record at line {index}"));
        };
        if !matches!(value, Json::Object(_)) {
            return Err(format!("JSONL record at line {index} must be an object"));
        }
        let kind = value
            .get("type")
            .and_then(Json::as_str)
            .ok_or_else(|| format!("JSONL record at line {index} has no string type"))?;
        if !self.saw_event {
            if kind != "session" {
                return Err(format!(
                    "first JSONL record has type '{kind}', expected 'session'"
                ));
            }
            self.saw_event = true;
        }
        if kind == "agent_settled" {
            match value.get("aborted").and_then(Json::as_bool) {
                Some(false) => self.saw_terminal = true,
                Some(true) => {
                    return Err("pi session ended aborted (agent_settled aborted=true)".to_string());
                }
                None => {
                    return Err(format!(
                        "agent_settled record at line {index} has no boolean aborted field"
                    ));
                }
            }
        }
        match kind {
            "tool_execution_start" => {
                let tool = value
                    .get("toolName")
                    .and_then(Json::as_str)
                    .unwrap_or("unknown");
                if let (Some(id), Some(args)) = (
                    value.get("toolCallId").and_then(Json::as_str),
                    value.get("args"),
                ) {
                    if let Some(event) =
                        describe_tool(tool, args, &self.workspace, &self.run_id, false, "…")
                    {
                        let ellipsis = console::ellipsis();
                        let console = describe_tool(
                            tool,
                            args,
                            &self.workspace,
                            &self.run_id,
                            self.verbose,
                            ellipsis,
                        )
                        .unwrap_or_else(|| event.clone());
                        self.tool_details
                            .insert(id.to_string(), ToolDetail { console, event });
                    }
                }
            }
            "tool_execution_end" => {
                let tool = value
                    .get("toolName")
                    .and_then(Json::as_str)
                    .unwrap_or("unknown");
                let is_error = value
                    .get("isError")
                    .and_then(Json::as_bool)
                    .unwrap_or(false);
                let detail = value
                    .get("toolCallId")
                    .and_then(Json::as_str)
                    .and_then(|id| self.tool_details.remove(id));
                let detail_text = detail.as_ref().map(|detail| detail.console.as_str());
                let detail_event = detail.as_ref().map(|detail| detail.event.as_str());
                self.stats.tools += 1;
                if is_error {
                    self.stats.tool_errors += 1;
                }
                let result_text = value
                    .get("result")
                    .map(extract_tool_result_text)
                    .unwrap_or_default();
                let text = format_tool_event(
                    self.step,
                    &self.agent,
                    tool,
                    is_error,
                    detail_text,
                    &result_text,
                    self.verbose,
                );
                report::emit_line(self.output_format, &text, || {
                    format!(
                        "{{\"type\":\"tool\",\"run_id\":{},\"step\":{},\"agent\":{},\"tool\":{},\"ok\":{},\"detail\":{}}}",
                        json_string(&self.run_id),
                        self.step,
                        json_string(&self.agent),
                        json_string(tool),
                        !is_error,
                        report::json_optional_string(detail_event),
                    )
                });
            }
            "turn_end" => {
                self.stats.turns += 1;
                if let Some(usage) = value
                    .get("message")
                    .and_then(|message| message.get("usage"))
                {
                    let input = usage.get("input").and_then(Json::as_u64).unwrap_or(0);
                    let output = usage.get("output").and_then(Json::as_u64).unwrap_or(0);
                    let cache_read = usage.get("cacheRead").and_then(Json::as_u64).unwrap_or(0);
                    let cache_write = usage.get("cacheWrite").and_then(Json::as_u64).unwrap_or(0);
                    let total = usage
                        .get("totalTokens")
                        .and_then(Json::as_u64)
                        .unwrap_or(input + output + cache_read + cache_write);
                    self.stats.input_tokens += input;
                    self.stats.output_tokens += output;
                    self.stats.cache_read_tokens += cache_read;
                    self.stats.total_tokens += total;
                    if let Some(cost) = usage
                        .get("cost")
                        .and_then(|cost| cost.get("total"))
                        .and_then(Json::as_f64)
                    {
                        self.stats.cost_total += cost;
                        self.stats.cost_reported = true;
                    }
                }
            }
            "message_end" => {
                if let Some(message) = value.get("message") {
                    if message.get("role").and_then(Json::as_str) == Some("assistant") {
                        let mut texts = Vec::new();
                        if let Some(content) = message.get("content").and_then(Json::as_array) {
                            for item in content {
                                if item.get("type").and_then(Json::as_str) == Some("text") {
                                    if let Some(text) = item.get("text").and_then(Json::as_str) {
                                        texts.push(text);
                                    }
                                }
                            }
                        }
                        self.last_text = texts.join("\n");
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(&self, step_log: &Path, stderr_log: &Path) -> std::result::Result<(), String> {
        if !self.saw_event {
            return Err("pi produced no JSONL events".to_string());
        }
        if !self.saw_terminal {
            return Err("pi JSONL stream has no terminal agent_settled event".to_string());
        }
        let indent = console::line_indent();
        if !self.last_text.is_empty() {
            let mut block_lines = vec![format!("{indent}  {}", console::dim("final:"))];
            for line in self.last_text.lines() {
                block_lines.push(format!("{indent}    {line}"));
            }
            let block = block_lines.join("\n");
            report::emit_block(self.output_format, &block, || {
                format!(
                    "{{\"type\":\"agent_final\",\"run_id\":{},\"step\":{},\"agent\":{},\"text\":{}}}",
                    json_string(&self.run_id),
                    self.step,
                    json_string(&self.agent),
                    json_string(&self.last_text),
                )
            });
        }
        let trace_text = format!(
            "{indent}  {}  {}",
            console::dim("trace"),
            console::dim(&step_log.display().to_string())
        );
        report::emit_line(self.output_format, &trace_text, || {
            format!(
                "{{\"type\":\"trace\",\"run_id\":{},\"step\":{},\"agent\":{},\"step_log\":{}}}",
                json_string(&self.run_id),
                self.step,
                json_string(&self.agent),
                json_string(&step_log.display().to_string()),
            )
        });
        if let Ok(stderr) = fs::read_to_string(stderr_log) {
            let lines: Vec<&str> = stderr.lines().collect();
            let start = if self.verbose {
                0
            } else {
                lines.len().saturating_sub(5)
            };
            for line in &lines[start..] {
                console::stderr_line(&format!(
                    "{indent}{}  step {}  {}  {line}",
                    console::stderr_warn("stderr"),
                    self.step,
                    self.agent
                ));
            }
        }
        Ok(())
    }
}

const MAX_DETAIL_CHARS: usize = 80;
const MAX_PATH_CHARS: usize = 72;
const MAX_TOOL_OUTPUT_LINES: usize = 5;

fn extract_tool_result_text(result: &Json) -> String {
    if let Some(text) = result.as_str() {
        return text.to_string();
    }
    let mut texts = Vec::new();
    if let Some(content) = result.get("content").and_then(Json::as_array) {
        for item in content {
            if item.get("type").and_then(Json::as_str) == Some("text") {
                if let Some(text) = item.get("text").and_then(Json::as_str) {
                    texts.push(text);
                }
            }
        }
    } else if let Some(text) = result.get("text").and_then(Json::as_str) {
        texts.push(text);
    }
    texts.join("\n")
}

fn format_tool_event(
    step: usize,
    agent: &str,
    tool: &str,
    is_error: bool,
    detail: Option<&str>,
    result_text: &str,
    verbose: bool,
) -> String {
    let indent = console::line_indent();
    let marker = if is_error {
        console::red(console::marker_tool(false))
    } else {
        console::cyan(console::marker_tool(true))
    };
    let name = if is_error {
        console::bold_red(tool)
    } else {
        console::bold(tool)
    };
    let tag = if console::active_count() > 1 {
        format!("{}  ", console::dim(&format!("[step {step} {agent}]")))
    } else {
        String::new()
    };
    let mut out = format!("{indent}  {marker} {tag}{name}");
    if let Some(detail) = detail {
        out.push_str(&format!("  {}", console::dim(detail)));
    }
    let lines: Vec<&str> = result_text.lines().collect();
    let total = lines.len();
    let shown = if verbose {
        total
    } else {
        total.min(MAX_TOOL_OUTPUT_LINES)
    };
    for line in &lines[..shown] {
        out.push_str(&format!("\n{indent}    {line}"));
    }
    if shown < total {
        out.push_str(&format!(
            "\n{indent}    {}",
            console::yellow(&format!(
                "{} {} more lines (use --verbose)",
                console::ellipsis(),
                total - shown
            ))
        ));
    }
    out
}

fn describe_tool(
    tool: &str,
    args: &Json,
    workspace: &Path,
    run_id: &str,
    verbose: bool,
    ellipsis: &str,
) -> Option<String> {
    let lower = tool.to_ascii_lowercase();
    match lower.as_str() {
        "read" | "read_file" => string_field(args, &["path", "file_path", "file"])
            .map(|path| display_path(path, workspace, run_id, verbose, ellipsis)),
        "write" | "write_file" => string_field(args, &["path", "file_path", "file"])
            .map(|path| display_path(path, workspace, run_id, verbose, ellipsis)),
        "edit" | "edit_file" => {
            let path = string_field(args, &["path", "file_path", "file"])?;
            let display = display_path(path, workspace, run_id, verbose, ellipsis);
            let count = args
                .get("edits")
                .and_then(Json::as_array)
                .map(|edits| edits.len())
                .unwrap_or(0);
            if count > 1 {
                Some(format!("{display} ({count} edits)"))
            } else {
                Some(display)
            }
        }
        "bash" | "shell" => string_field(args, &["command"])
            .map(|command| quote_snippet(command, verbose, ellipsis)),
        "subagent" | "task" => describe_subagent(args, verbose, ellipsis),
        "grep" | "search" => {
            let pattern = string_field(args, &["pattern", "query"])?;
            let mut detail = quote_snippet(pattern, verbose, ellipsis);
            if let Some(path) = string_field(args, &["path", "file_path", "file"]) {
                detail.push_str(" in ");
                detail.push_str(&display_path(path, workspace, run_id, verbose, ellipsis));
            }
            Some(detail)
        }
        "find" | "glob" => {
            if let Some(pattern) = string_field(args, &["pattern", "glob", "query"]) {
                let mut detail = quote_snippet(pattern, verbose, ellipsis);
                if let Some(path) = string_field(args, &["path", "file_path", "file"]) {
                    detail.push_str(" in ");
                    detail.push_str(&display_path(path, workspace, run_id, verbose, ellipsis));
                }
                Some(detail)
            } else {
                string_field(args, &["path", "file_path", "file"])
                    .map(|path| display_path(path, workspace, run_id, verbose, ellipsis))
            }
        }
        "ls" | "list" => string_field(args, &["path", "file_path", "file"])
            .map(|path| display_path(path, workspace, run_id, verbose, ellipsis)),
        "tool_search" => string_field(args, &["query", "name", "tool"])
            .map(|query| quote_snippet(query, verbose, ellipsis)),
        _ => describe_generic(args, workspace, run_id, verbose, ellipsis),
    }
}

fn describe_subagent(args: &Json, verbose: bool, ellipsis: &str) -> Option<String> {
    if let Some(tasks) = args.get("tasks").and_then(Json::as_array) {
        if let Some(first) = tasks.first() {
            let agent = first
                .get("agent")
                .and_then(Json::as_str)
                .or_else(|| first.get("name").and_then(Json::as_str));
            let task = first
                .get("task")
                .and_then(Json::as_str)
                .or_else(|| first.get("prompt").and_then(Json::as_str));
            let suffix = if tasks.len() > 1 {
                format!(" (+{})", tasks.len() - 1)
            } else {
                String::new()
            };
            return format_subagent(agent, task, &suffix, verbose, ellipsis);
        }
    }
    format_subagent(
        string_field(args, &["agent", "name"]),
        string_field(args, &["task", "prompt"]),
        "",
        verbose,
        ellipsis,
    )
}

fn format_subagent(
    agent: Option<&str>,
    task: Option<&str>,
    suffix: &str,
    verbose: bool,
    ellipsis: &str,
) -> Option<String> {
    match (agent, task) {
        (Some(agent), Some(task)) => Some(format!(
            "{agent}{suffix}: {}",
            quote_snippet(task, verbose, ellipsis)
        )),
        (Some(agent), None) => Some(format!("{agent}{suffix}")),
        (None, Some(task)) => Some(quote_snippet(task, verbose, ellipsis)),
        (None, None) => None,
    }
}

fn describe_generic(
    args: &Json,
    workspace: &Path,
    run_id: &str,
    verbose: bool,
    ellipsis: &str,
) -> Option<String> {
    for key in [
        "path",
        "file_path",
        "file",
        "command",
        "pattern",
        "query",
        "url",
        "prompt",
        "task",
        "name",
        "title",
        "description",
    ] {
        if let Some(value) = args.get(key).and_then(Json::as_str) {
            if value.trim().is_empty() {
                continue;
            }
            if matches!(key, "path" | "file_path" | "file") {
                return Some(display_path(value, workspace, run_id, verbose, ellipsis));
            }
            return Some(quote_snippet(value, verbose, ellipsis));
        }
    }
    if let Json::Object(entries) = args {
        for (_, value) in entries {
            if let Json::String(value) = value {
                if !value.trim().is_empty() {
                    return Some(quote_snippet(value, verbose, ellipsis));
                }
            }
        }
    }
    None
}

fn string_field<'a>(args: &'a Json, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| args.get(key).and_then(Json::as_str))
}

fn display_path(
    raw: &str,
    workspace: &Path,
    run_id: &str,
    verbose: bool,
    ellipsis: &str,
) -> String {
    let trimmed = raw.trim();
    let path = Path::new(trimmed);
    let relative = if path.is_absolute() {
        path.strip_prefix(workspace).ok().map(Path::to_path_buf)
    } else {
        Some(path.to_path_buf())
    };
    let display = match relative {
        Some(relative) => {
            let raw_rel = relative.to_string_lossy().replace('\\', "/");
            let rel = raw_rel.strip_prefix("./").unwrap_or(&raw_rel);
            let run_prefix = format!(".dfl/runs/{run_id}/");
            let stripped = rel.strip_prefix(&run_prefix).unwrap_or(rel);
            if stripped.is_empty() {
                ".".to_string()
            } else {
                stripped.to_string()
            }
        }
        None => trimmed.to_string(),
    };
    if verbose {
        display
    } else {
        truncate_left(&display, MAX_PATH_CHARS, ellipsis)
    }
}

fn quote_snippet(text: &str, verbose: bool, ellipsis: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let snippet = if verbose {
        collapsed
    } else {
        truncate_right(&collapsed, MAX_DETAIL_CHARS, ellipsis)
    };
    let escaped = snippet.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn truncate_left(text: &str, max_chars: usize, ellipsis: &str) -> String {
    let count = text.chars().count();
    let ellipsis_chars = ellipsis.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(ellipsis_chars.min(max_chars));
    let tail: String = text.chars().skip(count - keep).collect();
    format!("{ellipsis}{tail}")
}

fn truncate_right(text: &str, max_chars: usize, ellipsis: &str) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let ellipsis_chars = ellipsis.chars().count();
    let keep = max_chars.saturating_sub(ellipsis_chars.min(max_chars));
    let mut out: String = text.chars().take(keep).collect();
    out.push_str(ellipsis);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_command() {
        let tokens = parse_command_line("pi --model 'gpt x' \"a b\"").unwrap();
        assert_eq!(tokens, vec!["pi", "--model", "gpt x", "a b"]);
        assert!(parse_command_line("").is_err());
        assert!(parse_command_line("pi \"unterminated").is_err());
    }

    #[test]
    fn stream_summary_validates_records_and_tracks_last_text() {
        let session = r#"{"type":"session","version":3}"#;
        let workspace = Path::new("/tmp");
        let mut summary =
            PiStreamSummary::new(1, "worker", "run-1", workspace, OutputFormat::Text, false);
        summary.feed_line(session).unwrap();
        assert!(summary
            .feed_line("[]")
            .unwrap_err()
            .contains("must be an object"));
        assert!(summary.feed_line(r#"{"type":"session"}"#).is_ok());

        let mut summary =
            PiStreamSummary::new(1, "worker", "run-1", workspace, OutputFormat::Text, false);
        summary.feed_line(session).unwrap();
        summary
            .feed_line(r#"{"type":"tool_execution_end","toolName":"read","isError":true}"#)
            .unwrap();
        summary
            .feed_line(
                r#"{"type":"turn_end","message":{"role":"assistant","usage":{"input":1000,"output":200,"cacheRead":300,"cacheWrite":0,"totalTokens":1500,"cost":{"total":0.0123}}}}"#,
            )
            .unwrap();
        summary
            .feed_line(
                r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"final text"}]}}"#,
            )
            .unwrap();
        summary
            .feed_line(r#"{"type":"agent_settled","aborted":false}"#)
            .unwrap();
        assert_eq!(summary.last_text, "final text");
        assert!(summary.saw_terminal);
        assert_eq!(summary.stats.tools, 1);
        assert_eq!(summary.stats.tool_errors, 1);
        assert_eq!(summary.stats.turns, 1);
        assert_eq!(summary.stats.input_tokens, 1000);
        assert_eq!(summary.stats.output_tokens, 200);
        assert_eq!(summary.stats.cache_read_tokens, 300);
        assert_eq!(summary.stats.total_tokens, 1500);
        assert_eq!(summary.stats.cost_total, 0.0123);
        assert!(summary.stats.cost_reported);
        let err = summary.feed_line(r#"{"type":"agent_start"}"#).unwrap_err();
        assert!(err.contains("record after agent_settled"));
    }

    #[test]
    fn describes_tool_arguments_concisely() {
        let workspace = Path::new("/work/repo");
        let describe = |tool: &str, raw: &str| {
            let parsed = parse_json_line(raw).unwrap();
            describe_tool(tool, &parsed, workspace, "run-1", false, "…")
        };
        assert_eq!(
            describe("read", r#"{"path":"/work/repo/src/main.rs","offset":1}"#).as_deref(),
            Some("src/main.rs")
        );
        assert_eq!(
            describe(
                "write",
                r#"{"path":"/work/repo/.dfl/runs/run-1/artifacts/out.md","content":"x"}"#
            )
            .as_deref(),
            Some("artifacts/out.md")
        );
        assert_eq!(
            describe("edit", r#"{"path":"src/lib.rs","edits":[{},{}]}"#).as_deref(),
            Some("src/lib.rs (2 edits)")
        );
        assert_eq!(
            describe("bash", r#"{"command":"cargo test\n  --all-targets"}"#).as_deref(),
            Some("\"cargo test --all-targets\"")
        );
        assert_eq!(
            describe(
                "subagent",
                r#"{"tasks":[{"agent":"reviewer","task":"Review x"}]}"#
            )
            .as_deref(),
            Some("reviewer: \"Review x\"")
        );
        assert_eq!(
            describe("mcp__docs__search", r#"{"query":"DFL output"}"#).as_deref(),
            Some("\"DFL output\"")
        );
        assert_eq!(
            describe("grep", r#"{"pattern":"fn main","path":"src"}"#).as_deref(),
            Some("\"fn main\" in src")
        );
        let long = format!(r#"{{"command":"{}"}}"#, "x".repeat(100));
        let detail = describe("bash", &long).unwrap();
        assert!(detail.ends_with("…\""));
        assert!(detail.chars().count() <= MAX_DETAIL_CHARS + 2);
        assert!(describe("read", "{}").is_none());
    }

    #[test]
    fn extracts_and_caps_tool_output_and_expands_with_verbose() {
        let value = parse_json_line(
            r#"{"type":"tool_execution_end","toolName":"bash","isError":false,"result":{"content":[{"type":"text","text":"one\ntwo\nthree\nfour\nfive\nsix\nseven"}]}}"#,
        )
        .unwrap();
        let result_text = extract_tool_result_text(value.get("result").unwrap());
        assert_eq!(result_text, "one\ntwo\nthree\nfour\nfive\nsix\nseven");
        let capped = format_tool_event(
            1,
            "worker",
            "bash",
            false,
            Some("\"cmd\""),
            &result_text,
            false,
        );
        assert!(capped.contains("  five\n"));
        assert!(!capped.contains("\n    six"));
        assert!(capped.contains(&format!(
            "{} 2 more lines (use --verbose)",
            console::ellipsis()
        )));
        let full = format_tool_event(
            1,
            "worker",
            "bash",
            false,
            Some("\"cmd\""),
            &result_text,
            true,
        );
        assert!(full.contains("\n    six\n    seven"));
        assert!(!full.contains("more lines"));
        let failed = format_tool_event(1, "worker", "edit", true, None, "bad", false);
        assert!(failed.contains("bad"));
        assert!(failed.contains("edit"));
    }

    #[test]
    fn verbose_tool_details_skip_truncation() {
        let workspace = Path::new("/work/repo");
        let long = format!(r#"{{"command":"{}"}}"#, "x".repeat(120));
        let parsed = parse_json_line(&long).unwrap();
        let default = describe_tool("bash", &parsed, workspace, "run-1", false, "…").unwrap();
        let verbose = describe_tool("bash", &parsed, workspace, "run-1", true, "…").unwrap();
        assert!(default.ends_with("…\""));
        assert!(default.chars().count() <= MAX_DETAIL_CHARS + 2);
        assert!(verbose.chars().count() > MAX_DETAIL_CHARS);
        assert!(verbose.ends_with("\""));
    }

    #[test]
    fn joins_text_blocks_from_final_assistant_message() {
        let workspace = Path::new("/tmp");
        let mut summary =
            PiStreamSummary::new(1, "worker", "run-1", workspace, OutputFormat::Text, false);
        summary
            .feed_line(r#"{"type":"session","version":3}"#)
            .unwrap();
        summary
            .feed_line(
                r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"first"},{"type":"text","text":"second"}]}}"#,
            )
            .unwrap();
        summary
            .feed_line(r#"{"type":"agent_settled","aborted":false}"#)
            .unwrap();
        assert_eq!(summary.last_text, "first\nsecond");
    }

    #[test]
    fn parses_jsonl_summary_values() {
        let line = r#"{"type":"tool_execution_end","toolName":"read","isError":false}"#;
        let value = parse_json_line(line).unwrap();
        assert_eq!(value.get("toolName").and_then(Json::as_str), Some("read"));
        assert_eq!(
            parse_json_line(r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"hi\n\"there\""}]}}"#)
                .unwrap()
                .get("type")
                .and_then(Json::as_str),
            Some("message_end")
        );
        assert!(parse_json_line("not json").is_none());
        assert!(parse_json_line(r#"{"type":"session","version":03}"#).is_none());
        assert!(parse_json_line(r#"{"type":"session","version":3}"#).is_some());
    }

    #[test]
    fn parses_large_json_strings_in_linear_time() {
        let expected = format!("{}привет\"мир", "x".repeat(512 * 1024));
        let line = format!(
            "{{\"type\":\"session\",\"text\":\"{}привет\\\"мир\"}}",
            "x".repeat(512 * 1024)
        );
        let value = parse_json_line(&line).unwrap();
        assert_eq!(
            value.get("text").and_then(Json::as_str),
            Some(expected.as_str())
        );
    }
}
