//! Native pi adapter: builds pi invocations, writes JSONL logs, and prints
//! a concise summary without shell scripts or jq.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::Duration;

use crate::ast::AgentSpec;
use crate::console;
use crate::error::{Error, Result};
use crate::interp::RunDirs;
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
        let mut summary = PiStreamSummary::new(step, agent_name, run_id, workspace, output_format);
        let mut first_error: Option<String> = None;
        let mut total_bytes = 0usize;
        let mut ended_with_lf = false;
        let mut pending = Vec::new();
        let mut fatal_error: Option<String> = None;
        let mut status: Option<ExitStatus> = None;
        let mut buffer = [0u8; 8192];
        'drain: loop {
            let mut read_some = false;
            loop {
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
                break;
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

pub(crate) fn format_pi_argv(executable: &str, flags: &[String]) -> String {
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
            parts.push("<elided>".to_string());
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

struct PiStreamSummary {
    step: usize,
    agent: String,
    run_id: String,
    workspace: PathBuf,
    output_format: OutputFormat,
    line_number: usize,
    saw_event: bool,
    saw_terminal: bool,
    last_text: String,
    stats: PiStats,
    tool_details: HashMap<String, String>,
}

impl PiStreamSummary {
    fn new(
        step: usize,
        agent: &str,
        run_id: &str,
        workspace: &Path,
        output_format: OutputFormat,
    ) -> Self {
        Self {
            step,
            agent: agent.to_string(),
            run_id: run_id.to_string(),
            workspace: workspace.to_path_buf(),
            output_format,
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
                    if let Some(detail) = describe_tool(tool, args, &self.workspace, &self.run_id) {
                        self.tool_details.insert(id.to_string(), detail);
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
                self.stats.tools += 1;
                if is_error {
                    self.stats.tool_errors += 1;
                }
                let header = format!(
                    "[pi] tool {} {} step={} agent={}",
                    tool,
                    if is_error { "error" } else { "ok" },
                    self.step,
                    self.agent
                );
                let text = match &detail {
                    Some(detail) => format!("{header}\n  {detail}"),
                    None => header,
                };
                report::emit_line(self.output_format, &text, || {
                    format!(
                        "{{\"type\":\"tool\",\"run_id\":{},\"step\":{},\"agent\":{},\"tool\":{},\"ok\":{},\"detail\":{}}}",
                        json_string(&self.run_id),
                        self.step,
                        json_string(&self.agent),
                        json_string(tool),
                        !is_error,
                        report::json_optional_string(detail.as_deref()),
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
        if !self.last_text.is_empty() {
            let block = format!(
                "[pi] step {} agent={} final:\n{}",
                self.step, self.agent, self.last_text
            );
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
            "[pi] trace: {} step={} agent={}",
            step_log.display(),
            self.step,
            self.agent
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
            let start = lines.len().saturating_sub(5);
            for line in &lines[start..] {
                console::stderr_line(&format!(
                    "[pi] stderr step={} agent={}: {line}",
                    self.step, self.agent
                ));
            }
        }
        Ok(())
    }
}

const MAX_DETAIL_CHARS: usize = 80;
const MAX_PATH_CHARS: usize = 72;

fn describe_tool(tool: &str, args: &Json, workspace: &Path, run_id: &str) -> Option<String> {
    let lower = tool.to_ascii_lowercase();
    match lower.as_str() {
        "read" | "read_file" => string_field(args, &["path", "file_path", "file"])
            .map(|path| display_path(path, workspace, run_id)),
        "write" | "write_file" => string_field(args, &["path", "file_path", "file"])
            .map(|path| display_path(path, workspace, run_id)),
        "edit" | "edit_file" => {
            let path = string_field(args, &["path", "file_path", "file"])?;
            let display = display_path(path, workspace, run_id);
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
        "bash" | "shell" => string_field(args, &["command"]).map(quote_snippet),
        "subagent" | "task" => describe_subagent(args),
        "grep" | "search" => {
            let pattern = string_field(args, &["pattern", "query"])?;
            let mut detail = quote_snippet(pattern);
            if let Some(path) = string_field(args, &["path", "file_path", "file"]) {
                detail.push_str(" in ");
                detail.push_str(&display_path(path, workspace, run_id));
            }
            Some(detail)
        }
        "find" | "glob" => {
            if let Some(pattern) = string_field(args, &["pattern", "glob", "query"]) {
                let mut detail = quote_snippet(pattern);
                if let Some(path) = string_field(args, &["path", "file_path", "file"]) {
                    detail.push_str(" in ");
                    detail.push_str(&display_path(path, workspace, run_id));
                }
                Some(detail)
            } else {
                string_field(args, &["path", "file_path", "file"])
                    .map(|path| display_path(path, workspace, run_id))
            }
        }
        "ls" | "list" => string_field(args, &["path", "file_path", "file"])
            .map(|path| display_path(path, workspace, run_id)),
        "tool_search" => string_field(args, &["query", "name", "tool"]).map(quote_snippet),
        _ => describe_generic(args, workspace, run_id),
    }
}

fn describe_subagent(args: &Json) -> Option<String> {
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
            return format_subagent(agent, task, &suffix);
        }
    }
    format_subagent(
        string_field(args, &["agent", "name"]),
        string_field(args, &["task", "prompt"]),
        "",
    )
}

fn format_subagent(agent: Option<&str>, task: Option<&str>, suffix: &str) -> Option<String> {
    match (agent, task) {
        (Some(agent), Some(task)) => Some(format!("{agent}{suffix}: {}", quote_snippet(task))),
        (Some(agent), None) => Some(format!("{agent}{suffix}")),
        (None, Some(task)) => Some(quote_snippet(task)),
        (None, None) => None,
    }
}

fn describe_generic(args: &Json, workspace: &Path, run_id: &str) -> Option<String> {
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
                return Some(display_path(value, workspace, run_id));
            }
            return Some(quote_snippet(value));
        }
    }
    if let Json::Object(entries) = args {
        for (_, value) in entries {
            if let Json::String(value) = value {
                if !value.trim().is_empty() {
                    return Some(quote_snippet(value));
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

fn display_path(raw: &str, workspace: &Path, run_id: &str) -> String {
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
    truncate_left(&display, MAX_PATH_CHARS)
}

fn quote_snippet(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let truncated = truncate_right(&collapsed, MAX_DETAIL_CHARS);
    let escaped = truncated.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn truncate_left(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let tail: String = text
        .chars()
        .skip(count - max_chars.saturating_sub(1))
        .collect();
    format!("…{tail}")
}

fn truncate_right(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[derive(Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(entries) => entries
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(value) => Some(value),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(value) => Some(*value),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Number(value) => Some(*value),
            _ => None,
        }
    }

    fn as_u64(&self) -> Option<u64> {
        self.as_f64()
            .filter(|value| value.is_finite() && *value >= 0.0)
            .map(|value| value as u64)
    }

    fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(values) => Some(values),
            _ => None,
        }
    }
}

fn parse_json_line(line: &str) -> Option<Json> {
    let mut parser = JsonParser {
        bytes: line.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    let value = parser.value().ok()?;
    parser.skip_ws();
    if parser.pos == parser.bytes.len() {
        Some(value)
    } else {
        None
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl JsonParser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> std::result::Result<(), ()> {
        if self.next() == Some(byte) {
            Ok(())
        } else {
            Err(())
        }
    }

    fn value(&mut self) -> std::result::Result<Json, ()> {
        self.skip_ws();
        match self.peek().ok_or(())? {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => self.string().map(Json::String),
            b't' => {
                self.literal("true")?;
                Ok(Json::Bool(true))
            }
            b'f' => {
                self.literal("false")?;
                Ok(Json::Bool(false))
            }
            b'n' => {
                self.literal("null")?;
                Ok(Json::Null)
            }
            b'-' | b'0'..=b'9' => self.number().map(Json::Number),
            _ => Err(()),
        }
    }

    fn literal(&mut self, text: &str) -> std::result::Result<(), ()> {
        for byte in text.bytes() {
            self.expect(byte)?;
        }
        Ok(())
    }

    fn number(&mut self) -> std::result::Result<f64, ()> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(());
                }
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(()),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let frac = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac {
                return Err(());
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp {
                return Err(());
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| ())?;
        text.parse::<f64>().map_err(|_| ())
    }

    fn object(&mut self) -> std::result::Result<Json, ()> {
        self.expect(b'{')?;
        self.skip_ws();
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Object(entries));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            self.expect(b':')?;
            let value = self.value()?;
            entries.push((key, value));
            self.skip_ws();
            match self.next().ok_or(())? {
                b',' => continue,
                b'}' => return Ok(Json::Object(entries)),
                _ => return Err(()),
            }
        }
    }

    fn array(&mut self) -> std::result::Result<Json, ()> {
        self.expect(b'[')?;
        self.skip_ws();
        let mut values = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Array(values));
        }
        loop {
            values.push(self.value()?);
            self.skip_ws();
            match self.next().ok_or(())? {
                b',' => continue,
                b']' => return Ok(Json::Array(values)),
                _ => return Err(()),
            }
        }
    }

    fn string(&mut self) -> std::result::Result<String, ()> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            match self.next().ok_or(())? {
                b'"' => return Ok(out),
                b'\\' => match self.next().ok_or(())? {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{08}'),
                    b'f' => out.push('\u{0c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            self.expect(b'\\')?;
                            self.expect(b'u')?;
                            let low = self.hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(());
                            }
                            let combined =
                                0x10000 + (((code - 0xD800) as u32) << 10) + (low - 0xDC00) as u32;
                            out.push(char::from_u32(combined).ok_or(())?);
                        } else {
                            out.push(char::from_u32(code as u32).ok_or(())?);
                        }
                    }
                    _ => return Err(()),
                },
                byte => {
                    if byte < 0x20 {
                        return Err(());
                    }
                    if byte < 0x80 {
                        out.push(byte as char);
                        continue;
                    }
                    let start = self.pos - 1;
                    let width = match byte {
                        0xC2..=0xDF => 2,
                        0xE0..=0xEF => 3,
                        0xF0..=0xF4 => 4,
                        _ => return Err(()),
                    };
                    let end = start.checked_add(width).ok_or(())?;
                    let slice = self.bytes.get(start..end).ok_or(())?;
                    let ch = std::str::from_utf8(slice)
                        .map_err(|_| ())?
                        .chars()
                        .next()
                        .ok_or(())?;
                    out.push(ch);
                    self.pos = end;
                }
            }
        }
    }

    fn hex4(&mut self) -> std::result::Result<u16, ()> {
        let mut value = 0u16;
        for _ in 0..4 {
            let byte = self.next().ok_or(())?;
            let digit = match byte {
                b'0'..=b'9' => (byte - b'0') as u16,
                b'a'..=b'f' => (byte - b'a' + 10) as u16,
                b'A'..=b'F' => (byte - b'A' + 10) as u16,
                _ => return Err(()),
            };
            value = (value << 4) | digit;
        }
        Ok(value)
    }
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
        let mut summary = PiStreamSummary::new(1, "worker", "run-1", workspace, OutputFormat::Text);
        summary.feed_line(session).unwrap();
        assert!(summary
            .feed_line("[]")
            .unwrap_err()
            .contains("must be an object"));
        assert!(summary.feed_line(r#"{"type":"session"}"#).is_ok());

        let mut summary = PiStreamSummary::new(1, "worker", "run-1", workspace, OutputFormat::Text);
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
            describe_tool(tool, &parsed, workspace, "run-1")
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
    fn joins_text_blocks_from_final_assistant_message() {
        let workspace = Path::new("/tmp");
        let mut summary = PiStreamSummary::new(1, "worker", "run-1", workspace, OutputFormat::Text);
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
