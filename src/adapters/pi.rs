//! Native pi adapter: builds pi invocations, writes JSONL logs, and prints
//! a concise summary without shell scripts or jq.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use super::{build_agent_prompt, execute, Stream};
use crate::ast::AgentSpec;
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
        agent_timeout: Duration,
        stats: &mut PiStats,
        on_stats: Option<&dyn Fn(&PiStats)>,
    ) -> Result<Option<String>> {
        self.run_agent_with_label(
            step,
            agent,
            &agent.name,
            reads,
            writes,
            workspace,
            run_dirs,
            envs,
            step_log,
            stderr_log,
            run_id,
            output_format,
            verbose,
            agent_timeout,
            stats,
            on_stats,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_agent_with_label(
        &self,
        step: usize,
        agent: &AgentSpec,
        final_label: &str,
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
        agent_timeout: Duration,
        stats: &mut PiStats,
        on_stats: Option<&dyn Fn(&PiStats)>,
    ) -> Result<Option<String>> {
        let log_dir = super::PinnedDir::for_file(step_log, "log")?;
        let mut session = super::Session::open(agent)?;
        if let Some(session) = &mut session {
            let path = session.dir.join("pi.jsonl");
            if let Some(id) = session.id.clone() {
                session.verify(&path, &id, workspace, true, false)?;
            } else if !matches!(fs::symlink_metadata(&path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            {
                return Err(super::session_error());
            }
        }
        let mut args = agent_flags(&self.tokens, agent)?;
        args.push("--".to_string());
        args.push(build_agent_prompt(agent, reads, writes, run_dirs));
        let mut command = super::step_command(&self.tokens[0], workspace, run_dirs);
        command.args(args).stdin(Stdio::null());
        let mut summary = PiStreamSummary::new(
            step,
            &agent.name,
            final_label,
            run_id,
            workspace,
            output_format,
            verbose,
        )
        .with_live_output(crate::progress::output_enabled());
        if let Some(session) = &session {
            session.start()?;
        }
        let answer = execute(
            command,
            "pi",
            &mut summary,
            workspace,
            envs,
            step_log,
            stderr_log,
            &log_dir,
            &super::AgentDeadline::new(&agent.name, agent_timeout),
            stats,
            on_stats,
        );
        if let Some(mut session) = session {
            let path = session.dir.join("pi.jsonl");
            let saved = session.finish(
                summary.session_id.as_deref(),
                workspace,
                true,
                answer.is_ok(),
                |_| Ok(path),
            );
            if answer.is_ok() {
                saved?;
            }
        }
        answer
    }
}

/// Resolves a `skill:<name>` reference to an absolute skill directory under
/// the standard Agent Skills locations: `<workspace>/.agents/skills` and
/// `~/.agents/skills`.
pub(crate) fn resolve_skill_name(
    name: &str,
    workspace: &Path,
) -> std::result::Result<PathBuf, String> {
    let mut roots = vec![workspace.join(".agents").join("skills")];
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join(".agents").join("skills"));
    }
    for root in &roots {
        let mut matches = Vec::new();
        let mut visited = HashSet::new();
        collect_skill_matches(root, name, &mut matches, &mut visited);
        matches.sort();
        matches.dedup();
        if matches.is_empty() {
            continue;
        }
        if matches.len() > 1 {
            let paths = matches
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "skill '{name}' is ambiguous in '{}': {paths}",
                root.display()
            ));
        }
        return Ok(matches.into_iter().next().expect("one match"));
    }
    Err(format!(
        "skill '{name}' was not found under .agents/skills in workspace '{}' or ~/.agents/skills",
        workspace.display()
    ))
}

fn collect_skill_matches(
    root: &Path,
    wanted: &str,
    matches: &mut Vec<PathBuf>,
    visited: &mut HashSet<PathBuf>,
) {
    let Ok(canonical_root) = fs::canonicalize(root) else {
        return;
    };
    if !canonical_root.is_dir() {
        return;
    }
    let mut stack = vec![canonical_root];
    while let Some(dir) = stack.pop() {
        let Ok(dir) = fs::canonicalize(&dir) else {
            continue;
        };
        if !visited.insert(dir.clone()) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut paths = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect::<Vec<_>>();
        paths.sort();
        for path in paths {
            let Ok(metadata) = fs::metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                stack.push(path);
                continue;
            }
            if !metadata.is_file()
                || path.file_name().and_then(|name| name.to_str()) != Some("SKILL.md")
            {
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            if skill_frontmatter(&content).0.as_deref() != Some(wanted) {
                continue;
            }
            if let Some(skill_dir) = path.parent() {
                if let Ok(canonical_dir) = fs::canonicalize(skill_dir) {
                    matches.push(canonical_dir);
                }
            }
        }
    }
}

fn skill_frontmatter_name(content: &str) -> Option<String> {
    let mut lines = content.trim_start_matches('\u{feff}').lines();
    if lines.next()? != "---" {
        return None;
    }
    lines
        .take_while(|line| !matches!(line.trim_end(), "---" | "..."))
        .find_map(|line| skill_scalar(skill_value_line(line.strip_prefix("name:")?, &mut None)))
}

pub(super) fn skill_frontmatter(content: &str) -> (Option<String>, Option<String>) {
    let mut lines = content.trim_start_matches('\u{feff}').lines().peekable();
    if lines.next() != Some("---") {
        return (None, None);
    }
    let mut description = None;
    while let Some(line) = lines.next() {
        if matches!(line.trim_end(), "---" | "...") {
            return (skill_frontmatter_name(content), description);
        }
        if let Some(raw) = line.strip_prefix("description:") {
            let mut quote = None;
            let raw = skill_value_line(raw, &mut quote);
            let block = matches!(raw, ">" | ">-" | ">+" | "|" | "|-" | "|+");
            let mut parts = Vec::new();
            if !block && !raw.is_empty() {
                parts.push(raw);
            }
            while let Some(next) = lines.next_if(|s| s.is_empty() || s.starts_with([' ', '\t'])) {
                if block {
                    parts.push(next.trim());
                } else {
                    let value = skill_value_line(next, &mut quote);
                    if !value.is_empty() {
                        parts.push(value);
                    }
                }
            }
            let text = parts.join(if block && raw.starts_with('|') {
                "\n"
            } else {
                " "
            });
            description = if block {
                (!text.trim().is_empty()).then(|| text.trim().to_owned())
            } else {
                skill_scalar(text.trim())
            };
        }
    }
    // An unterminated header cannot safely be distinguished from the body.
    (None, None)
}

// A separated # starts a comment only outside a quoted scalar. Quotes can span lines.
fn skill_value_line<'a>(line: &'a str, quote: &mut Option<char>) -> &'a str {
    let line = line.trim();
    let mut chars = line.char_indices().peekable();
    if quote.is_none() && line.starts_with(['\'', '"']) {
        *quote = chars.next().map(|(_, c)| c);
    }
    while let Some((i, c)) = chars.next() {
        match (*quote, c) {
            (Some('"'), '\\') => {
                chars.next();
            }
            (Some('\''), '\'') if chars.next_if(|&(_, c)| c == '\'').is_some() => {}
            (Some(q), _) if q == c => *quote = None,
            (None, '#') if i == 0 || line[..i].ends_with([' ', '\t']) => {
                return line[..i].trim_end()
            }
            _ => {}
        }
    }
    line
}

fn skill_scalar(raw: &str) -> Option<String> {
    let value = if let Some(inner) = raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        inner.replace("''", "'")
    } else if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        match parse_json_line(raw) {
            Some(Json::String(value)) => value,
            _ => inner.to_owned(),
        }
    } else {
        raw.to_owned()
    };
    (!value.is_empty()).then_some(value)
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
    args.extend(["--mode".to_string(), "json".to_string()]);
    if agent.retries == 0 {
        args.push("--no-session".into());
    } else {
        let dir = agent
            .session_dir
            .as_deref()
            .unwrap_or_else(|| Path::new("<session-dir>"));
        let path = dir.to_str().ok_or_else(super::session_error)?;
        args.extend([
            "--session-dir".into(),
            path.into(),
            "--session".into(),
            format!("{path}/pi.jsonl"),
        ]);
    }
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
    pub fn pi_turn(usage: Option<&Json>) -> std::result::Result<Self, &'static str> {
        let mut turn = Self {
            turns: 1,
            ..Self::default()
        };
        if let Some(usage) = usage {
            let tokens = |key| match usage.get(key) {
                // Exact integers stay in UInt. As f64, u64::MAX rounds up to 2^64.
                Some(Json::Number(n)) if *n >= u64::MAX as f64 => Err("pi token counter overflow"),
                value => Ok(value.and_then(Json::as_u64)),
            };
            turn.input_tokens = tokens("input")?.unwrap_or(0);
            turn.output_tokens = tokens("output")?.unwrap_or(0);
            turn.cache_read_tokens = tokens("cacheRead")?.unwrap_or(0);
            turn.total_tokens = match tokens("totalTokens")? {
                Some(total) => total,
                None => {
                    let cache_write = tokens("cacheWrite")?.unwrap_or(0);
                    turn.input_tokens
                        .checked_add(turn.output_tokens)
                        .and_then(|sum| sum.checked_add(turn.cache_read_tokens))
                        .and_then(|sum| sum.checked_add(cache_write))
                        .ok_or("pi totalTokens overflow")?
                }
            };
            if let Some(cost) = usage
                .get("cost")
                .and_then(|cost| cost.get("total"))
                .and_then(Json::as_f64)
            {
                turn.cost_total = cost;
                turn.cost_reported = true;
            }
        }
        Ok(turn)
    }

    pub fn merge(&mut self, other: &PiStats) -> std::result::Result<(), &'static str> {
        let add = |a: u64, b| a.checked_add(b).ok_or("adapter statistics overflow");
        *self = Self {
            turns: add(self.turns, other.turns)?,
            tools: add(self.tools, other.tools)?,
            tool_errors: add(self.tool_errors, other.tool_errors)?,
            input_tokens: add(self.input_tokens, other.input_tokens)?,
            output_tokens: add(self.output_tokens, other.output_tokens)?,
            cache_read_tokens: add(self.cache_read_tokens, other.cache_read_tokens)?,
            total_tokens: add(self.total_tokens, other.total_tokens)?,
            cost_total: self.cost_total + other.cost_total,
            cost_reported: self.cost_reported || other.cost_reported,
        };
        Ok(())
    }
}

struct ToolCallEntry {
    event_detail: Option<String>,
    call: ToolCall,
    live_key: Option<String>,
}

struct ToolCall {
    tool: String,
    render: ToolRender,
}

enum ToolRender {
    Bash {
        command: Option<String>,
    },
    Read {
        path: Option<String>,
        range: String,
    },
    Edit {
        path: Option<String>,
        fallback_diff: Vec<String>,
    },
    Write {
        path: Option<String>,
        content: Option<String>,
    },
    Grep {
        pattern: String,
        path: Option<String>,
        glob: Option<String>,
        limit: Option<String>,
    },
    Find {
        pattern: Option<String>,
        path: Option<String>,
        limit: Option<String>,
    },
    Ls {
        path: Option<String>,
        limit: Option<String>,
    },
    Subagent {
        summary: Option<String>,
    },
    Generic {
        summary: Option<String>,
        verbose_lines: Vec<String>,
    },
}

pub(super) struct PiStreamSummary {
    step: usize,
    agent: String,
    final_label: String,
    run_id: String,
    pub(super) workspace: PathBuf,
    output_format: OutputFormat,
    verbose: bool,
    live_output: bool,
    line_number: usize,
    saw_event: bool,
    session_id: Option<String>,
    saw_terminal: bool,
    pub(super) last_text: String,
    pub(super) stats: PiStats,
    tool_calls: HashMap<String, ToolCallEntry>,
}

impl PiStreamSummary {
    pub(super) fn new(
        step: usize,
        agent: &str,
        final_label: &str,
        run_id: &str,
        workspace: &Path,
        output_format: OutputFormat,
        verbose: bool,
    ) -> Self {
        Self {
            step,
            agent: agent.to_string(),
            final_label: final_label.to_string(),
            run_id: run_id.to_string(),
            workspace: workspace.to_path_buf(),
            output_format,
            verbose: verbose && output_format.is_text(),
            live_output: false,
            line_number: 0,
            saw_event: false,
            session_id: None,
            saw_terminal: false,
            last_text: String::new(),
            stats: PiStats::default(),
            tool_calls: HashMap::new(),
        }
    }

    pub(super) fn with_live_output(mut self, enabled: bool) -> Self {
        self.live_output = enabled && self.output_format.is_text();
        self
    }

    fn live_key(&self, tool_call_id: &str) -> String {
        format!(
            "{}:{}:{}:{}",
            self.run_id, self.step, self.agent, tool_call_id
        )
    }

    pub(super) fn start_tool(&mut self, id: &str, tool: &str, args: &Json) {
        let event_detail = describe_tool(tool, args, &self.workspace, &self.run_id, false, "…");
        let call = build_tool_call(tool, args, &self.workspace, &self.run_id, self.verbose);
        let mut live_key = None;
        if self.output_format.is_text() {
            let rendered = render_active_tool_line(self.step, &self.agent, Some(&call), tool);
            if self.live_output {
                let key = self.live_key(id);
                report::begin_tool_line(&key, &rendered);
                live_key = Some(key);
            } else {
                report::stdout_wrapped_block(&rendered);
            }
        }
        self.tool_calls.insert(
            id.to_string(),
            ToolCallEntry {
                event_detail,
                call,
                live_key,
            },
        );
    }
    pub(super) fn end_tool(
        &mut self,
        id: Option<&str>,
        tool: &str,
        is_error: bool,
        result: Option<&Json>,
        activity: Option<(&str, &Json)>,
    ) -> std::result::Result<(), String> {
        self.stats.merge(&PiStats {
            tools: 1,
            tool_errors: u64::from(is_error),
            ..PiStats::default()
        })?;
        let entry = id.and_then(|id| self.tool_calls.remove(id));

        let result_text = result.map(extract_tool_result_text).unwrap_or_default();
        if self.live_output {
            // Codex can supply its action for the first time at completion.
            let completed = activity.map(|(name, args)| {
                build_tool_call(name, args, &self.workspace, &self.run_id, self.verbose)
            });
            let call = completed
                .as_ref()
                .or_else(|| entry.as_ref().map(|entry| &entry.call));
            let result_details = result.and_then(|result| result.get("details"));
            let text = render_tool_event(
                self.step,
                &self.agent,
                call,
                tool,
                is_error,
                &result_text,
                result_details,
                self.verbose,
            );
            match (
                entry.as_ref().and_then(|entry| entry.live_key.as_deref()),
                id,
            ) {
                (Some(key), _) => report::finish_tool_line(key, &text),
                (None, Some(id)) if activity.is_some() => {
                    report::finish_tool_line(&self.live_key(id), &text);
                }
                _ => report::stdout_wrapped_block(&text),
            }
        } else {
            let detail_event = entry
                .as_ref()
                .and_then(|entry| entry.event_detail.as_deref());
            let call = entry.as_ref().map(|entry| &entry.call);
            let result_details = result.and_then(|result| result.get("details"));
            let text = render_tool_event(
                self.step,
                &self.agent,
                call,
                tool,
                is_error,
                &result_text,
                result_details,
                self.verbose,
            );
            report::emit_wrapped_block(self.output_format, &text, || {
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
        Ok(())
    }
}

impl Stream for PiStreamSummary {
    const REPORT_ON_FAILURE: bool = true;

    fn stats(&self) -> &PiStats {
        &self.stats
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
            self.session_id = value.get("id").and_then(Json::as_str).map(str::to_owned);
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
                    self.start_tool(id, tool, args);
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
                self.end_tool(
                    value.get("toolCallId").and_then(Json::as_str),
                    tool,
                    is_error,
                    value.get("result"),
                    None,
                )?;
            }
            "turn_end" => {
                let usage = value.get("message").and_then(|m| m.get("usage"));
                self.stats.merge(&PiStats::pi_turn(usage)?)?;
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

    fn finish(
        &mut self,
        step_log: &Path,
        stderr_log: &Path,
    ) -> std::result::Result<Option<String>, String> {
        if !self.saw_event {
            return Err("pi produced no JSONL events".to_string());
        }
        if !self.saw_terminal {
            return Err("pi JSONL stream has no terminal agent_settled event".to_string());
        }
        Ok(self.report(step_log, stderr_log))
    }
}
impl PiStreamSummary {
    pub(super) fn report(&mut self, step_log: &Path, stderr_log: &Path) -> Option<String> {
        let indent = report::line_indent();
        if !self.last_text.is_empty() {
            report::emit_agent_attempt(
                self.output_format,
                || {
                    report::final_response_block(
                        &self.last_text,
                        &indent,
                        self.step,
                        &self.final_label,
                    )
                },
                || {
                    format!(
                    "{{\"type\":\"agent_final\",\"run_id\":{},\"step\":{},\"agent\":{},\"text\":{}}}",
                    json_string(&self.run_id),
                    self.step,
                    json_string(&self.agent),
                    json_string(&self.last_text),
                )
                },
            );
        }
        let trace_text = format!(
            "{indent}  {}  {}",
            report::dim("trace"),
            report::dim(&step_log.display().to_string())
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
        // For TTY text the runner also covers streams that never reach report().
        if !(self.output_format.is_text() && report::terminal_diagnostics()) {
            let prefix = format!(
                "{indent}{}  step {}  {}  ",
                report::stderr_warn("stderr"),
                self.step,
                self.agent
            );
            report::echo_step_stderr(
                stderr_log,
                &prefix,
                self.verbose,
                self.output_format.is_text(),
            );
        }
        (!self.last_text.is_empty()).then(|| std::mem::take(&mut self.last_text))
    }
}

impl Drop for PiStreamSummary {
    fn drop(&mut self) {
        for entry in self.tool_calls.values() {
            if let Some(key) = entry.live_key.as_deref() {
                report::discard_tool_line(key);
            }
        }
    }
}

const MAX_DETAIL_CHARS: usize = 80;
const MAX_PATH_CHARS: usize = 72;
const TOOL_OUTPUT_HEAD_LINES: usize = 3;
const TOOL_OUTPUT_TAIL_LINES: usize = 5;
const TOOL_WRITE_PREVIEW_LINES: usize = 10;
const TOOL_BASH_RESULT_TAIL_LINES: usize = 5;
const TOOL_ERROR_PREVIEW_LINES: usize = 10;
const TOOL_GREP_RESULT_LINES: usize = 15;
const TOOL_FIND_RESULT_LINES: usize = 20;
const TOOL_LS_RESULT_LINES: usize = 20;
const TOOL_DEFAULT_RESULT_LINES: usize = 10;

pub fn extract_tool_result_text(result: &Json) -> String {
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

fn call_display_path(raw: &str, workspace: &Path, run_id: &str) -> String {
    display_path(raw, workspace, run_id, true, report::ellipsis())
}

fn scalar_field(args: &Json, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = args.get(key) {
            if let Some(text) = value.as_str() {
                if !text.is_empty() {
                    return Some(text.to_string());
                }
            } else if let Some(number) = value.as_u64() {
                return Some(number.to_string());
            } else if let Some(number) = value.as_f64() {
                if number.is_finite() {
                    return Some(format!("{number}"));
                }
            }
        }
    }
    None
}

fn read_range(args: &Json) -> String {
    let offset = args.get("offset").and_then(Json::as_u64);
    let limit = args.get("limit").and_then(Json::as_u64);
    match (offset, limit) {
        (None, None) => String::new(),
        (offset, None) => format!(":{}", offset.unwrap_or(1)),
        (offset, Some(0)) => format!(":{}", offset.unwrap_or(1)),
        (offset, Some(limit)) => {
            let start = offset.unwrap_or(1);
            format!(":{start}-{}", start + limit - 1)
        }
    }
}

fn append_edit_pair(lines: &mut Vec<String>, old: Option<&str>, new: Option<&str>) {
    if let Some(old) = old {
        for line in old.lines() {
            lines.push(format!("- {line}"));
        }
    }
    if let Some(new) = new {
        for line in new.lines() {
            lines.push(format!("+ {line}"));
        }
    }
}

fn edit_fallback_diff(args: &Json) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(edits) = args.get("edits").and_then(Json::as_array) {
        for edit in edits {
            let old = string_field(edit, &["oldText", "old_string", "old"]);
            let new = string_field(edit, &["newText", "new_string", "new"]);
            append_edit_pair(&mut lines, old, new);
        }
    } else {
        let old = string_field(args, &["oldText", "old_string", "old"]);
        let new = string_field(args, &["newText", "new_string", "new"]);
        append_edit_pair(&mut lines, old, new);
    }
    lines
}

pub(super) fn json_value_preview(value: &Json) -> String {
    match value {
        Json::Null => "null".to_string(),
        Json::Bool(value) => value.to_string(),
        Json::UInt(value) => value.to_string(),
        Json::Number(value) => {
            if value.is_finite() {
                format!("{value}")
            } else {
                "null".to_string()
            }
        }
        Json::String(value) => json_string(value),
        Json::Array(items) => {
            let items: Vec<String> = items.iter().map(json_value_preview).collect();
            format!("[{}]", items.join(","))
        }
        Json::Object(entries) => {
            let entries: Vec<String> = entries
                .iter()
                .map(|(key, value)| format!("{}:{}", json_string(key), json_value_preview(value)))
                .collect();
            format!("{{{}}}", entries.join(","))
        }
    }
}

fn generic_args_summary(args: &Json) -> String {
    match args {
        Json::Object(entries) if !entries.is_empty() => entries
            .iter()
            .map(|(key, value)| format!("{key}={}", json_value_preview(value)))
            .collect::<Vec<_>>()
            .join(" "),
        other => format!("args={}", json_value_preview(other)),
    }
}

fn generic_verbose_lines(args: &Json) -> Vec<String> {
    let mut lines = Vec::new();
    match args {
        Json::Object(entries) => {
            for (key, value) in entries {
                if let Json::String(text) = value {
                    let mut text_lines = text.lines();
                    match text_lines.next() {
                        Some(first) => {
                            lines.push(format!("{key}: {first}"));
                            for rest in text_lines {
                                lines.push(format!("  {rest}"));
                            }
                        }
                        None => lines.push(format!("{key}: ")),
                    }
                } else {
                    lines.push(format!("{key}: {}", json_value_preview(value)));
                }
            }
        }
        other => lines.push(format!("args: {}", json_value_preview(other))),
    }
    lines
}

fn generic_render(args: &Json, verbose: bool) -> ToolRender {
    let summary = generic_args_summary(args);
    let summary = if verbose {
        summary
    } else {
        truncate_right(&summary, 160, report::ellipsis())
    };
    let verbose_lines = if verbose {
        generic_verbose_lines(args)
    } else {
        Vec::new()
    };
    ToolRender::Generic {
        summary: if summary.is_empty() {
            None
        } else {
            Some(summary)
        },
        verbose_lines,
    }
}

fn build_tool_call(
    tool: &str,
    args: &Json,
    workspace: &Path,
    run_id: &str,
    verbose: bool,
) -> ToolCall {
    ToolCall {
        tool: tool.to_string(),
        render: known_tool_render(tool, args, workspace, run_id, verbose)
            .unwrap_or_else(|| generic_render(args, verbose)),
    }
}

fn known_tool_render(
    tool: &str,
    args: &Json,
    workspace: &Path,
    run_id: &str,
    verbose: bool,
) -> Option<ToolRender> {
    let lower = tool.to_ascii_lowercase();
    Some(match lower.as_str() {
        "bash" | "shell" => ToolRender::Bash {
            command: string_field(args, &["command"]).map(str::to_string),
        },
        "read" | "read_file" => ToolRender::Read {
            path: string_field(args, &["path", "file_path", "file"])
                .map(|path| call_display_path(path, workspace, run_id)),
            range: read_range(args),
        },
        "edit" | "edit_file" => ToolRender::Edit {
            path: string_field(args, &["path", "file_path", "file"])
                .map(|path| call_display_path(path, workspace, run_id)),
            fallback_diff: edit_fallback_diff(args),
        },
        "write" | "write_file" => ToolRender::Write {
            path: string_field(args, &["path", "file_path", "file"])
                .map(|path| call_display_path(path, workspace, run_id)),
            content: string_field(args, &["content"]).map(str::to_string),
        },
        "grep" | "search" => ToolRender::Grep {
            pattern: string_field(args, &["pattern", "query"])?.to_string(),
            path: string_field(args, &["path", "file_path", "file"])
                .map(|path| call_display_path(path, workspace, run_id)),
            glob: string_field(args, &["glob"]).map(str::to_string),
            limit: scalar_field(args, &["limit"]),
        },
        "find" | "glob" => ToolRender::Find {
            pattern: string_field(args, &["pattern", "glob", "query"]).map(str::to_string),
            path: string_field(args, &["path", "file_path", "file"])
                .map(|path| call_display_path(path, workspace, run_id)),
            limit: scalar_field(args, &["limit"]),
        },
        "ls" | "list" => ToolRender::Ls {
            path: string_field(args, &["path", "file_path", "file"])
                .map(|path| call_display_path(path, workspace, run_id)),
            limit: scalar_field(args, &["limit"]),
        },
        "subagent" | "task" => ToolRender::Subagent {
            summary: describe_subagent(args, verbose, report::ellipsis()),
        },
        _ => return None,
    })
}

fn trimmed_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines
}

fn details_diff_lines(details: Option<&Json>) -> Vec<String> {
    let Some(details) = details else {
        return Vec::new();
    };
    for key in ["diff", "patch"] {
        if let Some(text) = details.get(key).and_then(Json::as_str) {
            if !text.is_empty() {
                return text.lines().map(str::to_string).collect();
            }
        }
    }
    Vec::new()
}

fn diff_line_style(line: &str) -> String {
    if line.starts_with('+') {
        report::green(line)
    } else if line.starts_with('-') {
        report::red(line)
    } else {
        report::dim(line)
    }
}

fn push_tool_input_line(out: &mut String, indent: &str, text: &str) {
    out.push_str(&format!("\n{indent}    {}", report::dim(text)));
}

fn push_omitted_line(out: &mut String, indent: &str, omitted: usize) {
    let noun = if omitted == 1 { "line" } else { "lines" };
    out.push_str(&format!(
        "\n{indent}    {}",
        report::yellow(&format!(
            "{} {omitted} {noun} omitted (use --verbose)",
            report::ellipsis()
        ))
    ));
}

fn push_preview_lines<S>(out: &mut String, indent: &str, lines: &[&str], verbose: bool, style: S)
where
    S: Fn(&str) -> String,
{
    let total = lines.len();
    if total == 0 {
        return;
    }
    let head = TOOL_OUTPUT_HEAD_LINES;
    let tail = TOOL_OUTPUT_TAIL_LINES;
    if verbose || total <= head + tail {
        for line in lines {
            out.push_str(&format!("\n{indent}    {}", style(line)));
        }
        return;
    }
    for line in &lines[..head] {
        out.push_str(&format!("\n{indent}    {}", style(line)));
    }
    let omitted = total - head - tail;
    push_omitted_line(out, indent, omitted);
    for line in &lines[total - tail..] {
        out.push_str(&format!("\n{indent}    {}", style(line)));
    }
}

fn push_head_lines<S>(
    out: &mut String,
    indent: &str,
    lines: &[&str],
    max_lines: usize,
    verbose: bool,
    style: S,
) where
    S: Fn(&str) -> String,
{
    let total = lines.len();
    if total == 0 {
        return;
    }
    if verbose || total <= max_lines {
        for line in lines {
            out.push_str(&format!("\n{indent}    {}", style(line)));
        }
        return;
    }
    for line in &lines[..max_lines] {
        out.push_str(&format!("\n{indent}    {}", style(line)));
    }
    push_omitted_line(out, indent, total - max_lines);
}

fn push_tail_lines<S>(
    out: &mut String,
    indent: &str,
    lines: &[&str],
    max_lines: usize,
    verbose: bool,
    style: S,
) where
    S: Fn(&str) -> String,
{
    let total = lines.len();
    if total == 0 {
        return;
    }
    if verbose || total <= max_lines {
        for line in lines {
            out.push_str(&format!("\n{indent}    {}", style(line)));
        }
        return;
    }
    let omitted = total - max_lines;
    push_omitted_line(out, indent, omitted);
    for line in &lines[omitted..] {
        out.push_str(&format!("\n{indent}    {}", style(line)));
    }
}

fn push_all_lines<S>(out: &mut String, indent: &str, lines: &[&str], style: S)
where
    S: Fn(&str) -> String,
{
    for line in lines {
        out.push_str(&format!("\n{indent}    {}", style(line)));
    }
}

fn render_tool_call(
    step: usize,
    agent: &str,
    call: Option<&ToolCall>,
    fallback_tool: &str,
    is_error: bool,
    verbose: bool,
) -> String {
    let indent = report::line_indent();
    let marker = if is_error {
        report::red(report::marker_tool_error())
    } else {
        report::green(report::marker_tool_ok())
    };
    let tag = tool_parallel_tag(step, agent);
    let title_text = call.map(|call| call.tool.as_str()).unwrap_or(fallback_tool);
    let title = if is_error {
        report::bold_red(title_text)
    } else {
        report::bold(title_text)
    };
    let mut out = format!("{indent}  {marker} {tag}{title}");
    match call.map(|call| &call.render) {
        Some(ToolRender::Bash {
            command: Some(command),
        }) => {
            let lines = trimmed_lines(command);
            if !lines.is_empty() {
                let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
                push_preview_lines(&mut out, &indent, &refs, verbose, report::dim);
            }
        }
        Some(ToolRender::Bash { command: None }) => {}
        Some(ToolRender::Read { path, range }) => {
            let detail = format!("{}{}", path.as_deref().unwrap_or_default(), range.as_str());
            if !detail.is_empty() {
                push_tool_input_line(&mut out, &indent, &detail);
            }
        }
        Some(ToolRender::Edit {
            path: Some(path), ..
        }) => {
            push_tool_input_line(&mut out, &indent, path);
        }
        Some(ToolRender::Edit { path: None, .. }) => {}
        Some(ToolRender::Write { path, content }) => {
            if let Some(path) = path {
                push_tool_input_line(&mut out, &indent, path);
            }
            if let Some(content) = content {
                let lines = trimmed_lines(content);
                if !lines.is_empty() {
                    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
                    push_head_lines(
                        &mut out,
                        &indent,
                        &refs,
                        TOOL_WRITE_PREVIEW_LINES,
                        verbose,
                        report::dim,
                    );
                }
            }
        }
        Some(ToolRender::Grep {
            pattern,
            path,
            glob,
            limit,
        }) => {
            let mut detail = format!("/{pattern}/ in {}", path.as_deref().unwrap_or("."));
            if let Some(glob) = glob {
                detail.push_str(&format!("  ({glob})"));
            }
            if let Some(limit) = limit {
                detail.push_str(&format!("  limit {limit}"));
            }
            push_tool_input_line(&mut out, &indent, &detail);
        }
        Some(ToolRender::Find {
            pattern,
            path,
            limit,
        }) => {
            let mut detail = String::new();
            if let Some(pattern) = pattern {
                detail.push_str(pattern);
                detail.push(' ');
            }
            detail.push_str(&format!("in {}", path.as_deref().unwrap_or(".")));
            if let Some(limit) = limit {
                detail.push_str(&format!("  (limit {limit})"));
            }
            push_tool_input_line(&mut out, &indent, &detail);
        }
        Some(ToolRender::Ls { path, limit }) => {
            let mut detail = path.as_deref().unwrap_or(".").to_string();
            if let Some(limit) = limit {
                detail.push_str(&format!("  (limit {limit})"));
            }
            push_tool_input_line(&mut out, &indent, &detail);
        }
        Some(ToolRender::Subagent {
            summary: Some(summary),
        }) => {
            push_tool_input_line(&mut out, &indent, summary);
        }
        Some(ToolRender::Subagent { summary: None }) => {}
        Some(ToolRender::Generic {
            summary,
            verbose_lines,
        }) => {
            if verbose && !verbose_lines.is_empty() {
                let refs: Vec<&str> = verbose_lines.iter().map(String::as_str).collect();
                push_preview_lines(&mut out, &indent, &refs, true, report::dim);
            } else if let Some(summary) = summary {
                if !summary.is_empty() {
                    push_tool_input_line(&mut out, &indent, summary);
                }
            }
        }
        None => {}
    }
    out
}

fn render_tool_result(
    indent: &str,
    call: Option<&ToolCall>,
    is_error: bool,
    result_text: &str,
    result_details: Option<&Json>,
    verbose: bool,
) -> Option<String> {
    let lines: Vec<&str> = result_text.lines().collect();
    let mut out = String::new();
    let style = |line: &str| {
        if is_error {
            report::red(line)
        } else {
            line.to_string()
        }
    };
    match call.map(|call| &call.render) {
        Some(ToolRender::Bash { .. }) => {
            push_tail_lines(
                &mut out,
                indent,
                &lines,
                TOOL_BASH_RESULT_TAIL_LINES,
                verbose,
                style,
            );
        }
        Some(ToolRender::Read { .. }) => {
            if !is_error && !verbose {
                return None;
            }
            if verbose {
                push_all_lines(&mut out, indent, &lines, style);
            } else {
                push_head_lines(
                    &mut out,
                    indent,
                    &lines,
                    TOOL_ERROR_PREVIEW_LINES,
                    false,
                    style,
                );
            }
        }
        Some(ToolRender::Edit { fallback_diff, .. }) => {
            if is_error {
                push_all_lines(&mut out, indent, &lines, style);
            } else {
                let details_diff = details_diff_lines(result_details);
                let diff: Vec<&str> = if !details_diff.is_empty() {
                    details_diff.iter().map(String::as_str).collect()
                } else {
                    fallback_diff.iter().map(String::as_str).collect()
                };
                push_all_lines(&mut out, indent, &diff, diff_line_style);
            }
        }
        Some(ToolRender::Write { .. }) => {
            if !is_error {
                return None;
            }
            push_all_lines(&mut out, indent, &lines, style);
        }
        Some(ToolRender::Grep { .. }) => {
            push_head_lines(
                &mut out,
                indent,
                &lines,
                TOOL_GREP_RESULT_LINES,
                verbose,
                style,
            );
        }
        Some(ToolRender::Find { .. }) => {
            push_head_lines(
                &mut out,
                indent,
                &lines,
                TOOL_FIND_RESULT_LINES,
                verbose,
                style,
            );
        }
        Some(ToolRender::Ls { .. }) => {
            push_head_lines(
                &mut out,
                indent,
                &lines,
                TOOL_LS_RESULT_LINES,
                verbose,
                style,
            );
        }
        _ => {
            push_head_lines(
                &mut out,
                indent,
                &lines,
                TOOL_DEFAULT_RESULT_LINES,
                verbose,
                style,
            );
        }
    }
    let block = out.trim_start_matches('\n').to_string();
    if block.is_empty() {
        None
    } else {
        Some(block)
    }
}

fn tool_parallel_tag(step: usize, agent: &str) -> String {
    if !agent.is_empty() && report::active_count() > 1 {
        format!(
            "{}  ",
            report::parallel_label(step, &format!("[step {step} {agent}]"))
        )
    } else {
        String::new()
    }
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn tool_call_summary(call: Option<&ToolCall>) -> Option<String> {
    let ellipsis = report::ellipsis();
    let detail = match call.map(|call| &call.render) {
        Some(ToolRender::Bash { command }) => command
            .as_deref()
            .map(collapse_whitespace)
            .unwrap_or_default(),
        Some(ToolRender::Read { path, range }) => {
            format!("{}{}", path.as_deref().unwrap_or_default(), range.as_str())
        }
        Some(ToolRender::Edit { path, .. }) => path.clone().unwrap_or_default(),
        Some(ToolRender::Write { path, .. }) => path.clone().unwrap_or_default(),
        Some(ToolRender::Grep {
            pattern,
            path,
            glob,
            limit,
        }) => {
            let mut detail = format!(
                "/{}/ in {}",
                collapse_whitespace(pattern),
                path.as_deref().unwrap_or(".")
            );
            if let Some(glob) = glob {
                detail.push_str(&format!("  ({glob})"));
            }
            if let Some(limit) = limit {
                detail.push_str(&format!("  limit {limit}"));
            }
            detail
        }
        Some(ToolRender::Find {
            pattern,
            path,
            limit,
        }) => {
            let mut detail = String::new();
            if let Some(pattern) = pattern {
                detail.push_str(&collapse_whitespace(pattern));
                detail.push(' ');
            }
            detail.push_str(&format!("in {}", path.as_deref().unwrap_or(".")));
            if let Some(limit) = limit {
                detail.push_str(&format!("  (limit {limit})"));
            }
            detail
        }
        Some(ToolRender::Ls { path, limit }) => {
            let mut detail = path.as_deref().unwrap_or(".").to_string();
            if let Some(limit) = limit {
                detail.push_str(&format!("  (limit {limit})"));
            }
            detail
        }
        Some(ToolRender::Subagent { summary }) => summary.clone().unwrap_or_default(),
        Some(ToolRender::Generic { summary, .. }) => summary.clone().unwrap_or_default(),
        None => String::new(),
    };
    let detail = detail.trim();
    if detail.is_empty() {
        None
    } else {
        Some(truncate_right(detail, 160, ellipsis))
    }
}

fn tool_success_stat(
    call: Option<&ToolCall>,
    result_text: &str,
    result_details: Option<&Json>,
) -> Option<String> {
    let lines: Vec<&str> = result_text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    match call.map(|call| &call.render) {
        Some(ToolRender::Read { .. }) => {
            if lines.is_empty() {
                None
            } else if lines.len() == 1 {
                Some("1 line".to_string())
            } else {
                Some(format!("{} lines", lines.len()))
            }
        }
        Some(ToolRender::Grep { .. }) => {
            if result_text.trim().is_empty() {
                return None;
            }
            let count = if result_text
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("no matches")
            {
                0
            } else {
                lines.len()
            };
            if count == 1 {
                Some("1 match".to_string())
            } else {
                Some(format!("{count} matches"))
            }
        }
        Some(ToolRender::Edit { fallback_diff, .. }) => {
            let details_diff = details_diff_lines(result_details);
            let diff: Vec<&str> = if !details_diff.is_empty() {
                details_diff.iter().map(String::as_str).collect()
            } else {
                fallback_diff.iter().map(String::as_str).collect()
            };
            let added = diff
                .iter()
                .filter(|line| line.starts_with('+') && !line.starts_with("+++"))
                .count();
            let removed = diff
                .iter()
                .filter(|line| line.starts_with('-') && !line.starts_with("---"))
                .count();
            let mut parts = Vec::new();
            if added > 0 {
                parts.push(format!("+{added}"));
            }
            if removed > 0 {
                parts.push(format!("-{removed}"));
            }
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(" "))
            }
        }
        _ => None,
    }
}

// Codex can put inputs directly on the item, alongside results and diagnostics.
// Project structured inputs too: a file change summary must not include a diff.
fn codex_item_inputs(item: &Json, tool: &str) -> Json {
    if let Some(args) = item
        .get("arguments")
        .filter(|args| !matches!(args, Json::Null))
    {
        return args.clone();
    }

    fn fields(item: &Json, keys: &[&str]) -> Vec<(String, Json)> {
        keys.iter()
            .filter_map(|&key| {
                let value = match item.get(key)? {
                    Json::String(text) => Json::String(text.clone()),
                    Json::Array(values) => Json::Array(
                        values
                            .iter()
                            .filter_map(Json::as_str)
                            .map(|s| Json::String(s.to_owned()))
                            .collect(),
                    ),
                    _ => return None,
                };
                Some((key.to_owned(), value))
            })
            .collect()
    }

    let mut inputs = fields(
        item,
        &["query", "path", "url", "command", "pattern", "prompt"],
    );
    match item.get("type").and_then(Json::as_str) {
        Some("file_change") => {
            if let Some(changes) = item
                .get("changes")
                .and_then(Json::as_array)
                .filter(|c| !c.is_empty())
            {
                let changes = changes
                    .iter()
                    .map(|change| Json::Object(fields(change, &["path", "kind"])))
                    .collect();
                inputs.push(("changes".into(), Json::Array(changes)));
            }
        }
        Some("web_search") => {
            if let Some(action) = item.get("action") {
                let action = fields(action, &["type", "query", "queries", "url", "pattern"]);
                if !action.is_empty() {
                    inputs.push(("action".into(), Json::Object(action)));
                }
            }
        }
        Some("collab_tool_call") => inputs.extend(fields(
            item,
            &["tool", "sender_thread_id", "receiver_thread_ids"],
        )),
        Some("mcp_tool_call") => inputs.extend(fields(item, &["server"])),
        _ => {}
    }
    // Keep the additional inputs consumed by the specialized renderers.
    let extra: &[&str] = match tool.to_ascii_lowercase().as_str() {
        "read" | "read_file" => &["file_path", "file", "offset", "limit"],
        "edit" | "edit_file" => &[
            "file_path",
            "file",
            "edits",
            "oldText",
            "old_string",
            "old",
            "newText",
            "new_string",
            "new",
        ],
        "write" | "write_file" => &["file_path", "file", "content"],
        "grep" | "search" | "find" | "glob" => &["file_path", "file", "glob", "limit"],
        "ls" | "list" => &["file_path", "file", "limit"],
        "subagent" | "task" => &["tasks", "agent", "name", "task"],
        _ => &[],
    };
    for &key in extra {
        if let Some(value) = item.get(key) {
            inputs.push((key.to_owned(), value.clone()));
        }
    }
    if inputs.is_empty() {
        Json::Null
    } else {
        Json::Object(inputs)
    }
}

// Merge before formatting: even a nonempty preview may lack some inputs.
fn complete_codex_inputs(start: &mut Json, end: Json) {
    if matches!(start, Json::Null) || matches!(start, Json::Object(fields) if fields.is_empty()) {
        *start = end;
    } else if let (Json::Object(fields), Json::Object(more)) = (start, end) {
        for (key, value) in more {
            if let Some((_, original)) = fields.iter_mut().find(|(name, _)| *name == key) {
                complete_codex_inputs(original, value);
            } else {
                fields.push((key, value));
            }
        }
    }
}

struct PendingTool {
    id: String,
    call: ToolCall,
    codex_inputs: Option<Json>,
    compact: Option<ToolCall>,
}

// Replay only visible messages and tool events, without adapter side effects.
// A completed call replaces its preview, just as it does in live Activity.
#[derive(Default)]
pub struct ToolReplay {
    pending: Vec<PendingTool>,
    pi_workspace: PathBuf,
}

impl ToolReplay {
    pub fn active(&self) -> impl Iterator<Item = String> + '_ {
        self.active_with_ids().map(|(_, line)| line)
    }

    pub fn active_with_ids(&self) -> impl Iterator<Item = (&str, String)> + '_ {
        self.pending.iter().map(|pending| {
            let call = pending.compact.as_ref().unwrap_or(&pending.call);
            (
                pending.id.as_str(),
                render_active_tool_line(0, "", Some(call), &call.tool),
            )
        })
    }

    pub fn event(&mut self, event: &Json, expanded: bool) -> Option<(bool, String)> {
        let kind = event.get("type")?.as_str()?;
        let mut codex_item = None;
        let (id, tool, args, result, failed, start) = match kind {
            "session" => {
                // Replays may run from a different directory long after the session ended.
                self.pi_workspace = event
                    .get("cwd")
                    .and_then(Json::as_str)
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute())
                    .unwrap_or_default();
                return None;
            }
            "message_end" if expanded => {
                let message = event.get("message")?;
                if message.get("role")?.as_str()? != "assistant" {
                    return None;
                }
                return Some((true, extract_tool_result_text(message)));
            }
            "tool_execution_start" | "tool_execution_end" => (
                event.get("toolCallId"),
                event.get("toolName")?.as_str()?,
                event.get("args"),
                event.get("result"),
                event.get("isError").and_then(Json::as_bool) == Some(true),
                kind == "tool_execution_start",
            ),
            "item.started" | "item.completed" => {
                let item = event.get("item")?;
                let ty = item.get("type")?.as_str()?;
                if expanded && ty == "agent_message" && kind == "item.completed" {
                    return Some((true, item.get("text")?.as_str()?.to_owned()));
                }
                let tool = super::codex::tool_name(item, ty)?;
                codex_item = Some(item);
                (
                    item.get("id"),
                    tool,
                    None,
                    ["aggregated_output", "result", "error"]
                        .into_iter()
                        .filter_map(|key| item.get(key))
                        .find(|value| !matches!(value, Json::Null)),
                    super::codex::tool_failed(item),
                    kind == "item.started",
                )
            }
            _ => return None,
        };
        let id = id.and_then(Json::as_str).unwrap_or(tool);
        let is_codex = codex_item.is_some();
        let build = |name: &str, inputs: &Json| {
            let workspace = if !expanded && !is_codex {
                self.pi_workspace.as_path()
            } else {
                Path::new("")
            };
            if is_codex && matches!(inputs, Json::Null) {
                return ToolCall {
                    tool: name.to_owned(),
                    render: known_tool_render(name, inputs, workspace, "", expanded).unwrap_or(
                        ToolRender::Generic {
                            summary: None,
                            verbose_lines: Vec::new(),
                        },
                    ),
                };
            }
            build_tool_call(name, inputs, workspace, "", expanded)
        };
        let compact = codex_item.filter(|_| !expanded).and_then(|item| {
            let (name, inputs) = super::codex::activity_tool(item)?;
            if name == "bash" {
                return None;
            }
            let root = item
                .get("display_root")
                .and_then(Json::as_str)
                .unwrap_or("");
            Some(build_tool_call(name, inputs, Path::new(root), "", false))
        });
        if start {
            let codex_inputs = codex_item.map(|item| codex_item_inputs(item, tool));
            self.pending.push(PendingTool {
                id: id.to_owned(),
                call: build(tool, codex_inputs.as_ref().or(args)?),
                codex_inputs,
                compact,
            });
            return None;
        }
        let pending = self
            .pending
            .iter()
            .position(|p| p.id == id && p.codex_inputs.is_some() == is_codex)
            .map(|index| self.pending.remove(index));
        let call = match (pending, codex_item) {
            _ if compact.is_some() => compact,
            (Some(pending), Some(item))
                if !expanded
                    && pending.compact.is_some()
                    && item.get("changes").is_none()
                    && item.get("command_action").is_none() =>
            {
                pending.compact
            }
            (Some(pending), Some(item)) => {
                // A completion can omit the tool name needed to select its inputs.
                let name = match pending.call.tool.as_str() {
                    "mcp_tool_call" | "dynamic_tool_call" => tool,
                    name => name,
                };
                let mut inputs = pending.codex_inputs?;
                complete_codex_inputs(&mut inputs, codex_item_inputs(item, name));
                Some(build(name, &inputs))
            }
            (None, Some(item)) => Some(build(tool, &codex_item_inputs(item, tool))),
            (Some(pending), None) => Some(pending.call),
            (None, None) => args.map(|args| build(tool, args)),
        };
        let mut text = result.map(extract_tool_result_text).unwrap_or_default();
        if text.is_empty() {
            if let Some(message) = result.and_then(|r| r.get("message")).and_then(Json::as_str) {
                text.push_str(message);
            }
        }
        let details = result.and_then(|r| r.get("details"));
        let mut block =
            render_tool_event(0, "", call.as_ref(), tool, failed, &text, details, expanded);
        if expanded
            && !failed
            && !text.is_empty()
            && matches!(
                call.as_ref().map(|c| &c.render),
                Some(ToolRender::Write { .. } | ToolRender::Edit { .. })
            )
        {
            for line in text.lines() {
                push_tool_input_line(&mut block, "", line);
            }
        }
        Some((false, block))
    }
}

fn render_active_tool_line(
    step: usize,
    agent: &str,
    call: Option<&ToolCall>,
    fallback_tool: &str,
) -> String {
    let indent = report::line_indent();
    let marker = report::cyan(report::marker_tool_active());
    // The dashboard already labels the step beside its active tools.
    let tag = if crate::progress::active() {
        String::new()
    } else {
        tool_parallel_tag(step, agent)
    };
    let title_text = call.map(|call| call.tool.as_str()).unwrap_or(fallback_tool);
    let mut out = format!("{indent}  {marker} {tag}{}", report::bold(title_text));
    if let Some(summary) = tool_call_summary(call) {
        out.push(' ');
        out.push_str(&report::dim(&summary));
    }
    out
}

fn render_tool_line(
    step: usize,
    agent: &str,
    call: Option<&ToolCall>,
    fallback_tool: &str,
    is_error: bool,
    result_text: &str,
    result_details: Option<&Json>,
) -> String {
    let indent = report::line_indent();
    let marker = if is_error {
        report::red(report::marker_tool_error())
    } else {
        report::green(report::marker_tool_ok())
    };
    let tag = tool_parallel_tag(step, agent);
    let title_text = call.map(|call| call.tool.as_str()).unwrap_or(fallback_tool);
    let title = report::bold(title_text);
    let mut out = format!("{indent}  {marker} {tag}{title}");
    if let Some(summary) = tool_call_summary(call) {
        out.push(' ');
        out.push_str(&report::dim(&summary));
    }
    if is_error && report::decorations_enabled() {
        let (lines, omitted) = report::error_excerpt(result_text, 2);
        if omitted > 0 {
            out.push_str(&format!(
                "  {}",
                report::dim(&format!("{} lines", lines.len() + omitted))
            ));
        }
        for line in lines {
            out.push('\n');
            out.push_str(&report::fit_output_line(&format!(
                "{indent}    {}",
                report::red(&report::diagnostic_text(line))
            )));
        }
        if omitted > 0 {
            out.push('\n');
            out.push_str(&report::fit_output_line(&format!(
                "{indent}    {}",
                report::dim(&report::omitted_lines(omitted))
            )));
        }
    } else if is_error {
        let error = result_text.trim_end();
        if !error.is_empty() {
            for line in error.lines() {
                out.push_str(&format!("\n{indent}    {}", report::red(line)));
            }
        }
    } else if let Some(stat) = tool_success_stat(call, result_text, result_details) {
        out.push_str("  ");
        out.push_str(&report::dim(&stat));
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn render_tool_event(
    step: usize,
    agent: &str,
    call: Option<&ToolCall>,
    fallback_tool: &str,
    is_error: bool,
    result_text: &str,
    result_details: Option<&Json>,
    verbose: bool,
) -> String {
    if !verbose {
        return render_tool_line(
            step,
            agent,
            call,
            fallback_tool,
            is_error,
            result_text,
            result_details,
        );
    }
    let mut out = render_tool_call(step, agent, call, fallback_tool, is_error, true);
    if let Some(result) = render_tool_result(
        &report::line_indent(),
        call,
        is_error,
        result_text,
        result_details,
        true,
    ) {
        out.push('\n');
        out.push_str(&result);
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
    fn skill_lookup_counts_only_closed_headers() {
        let root = std::env::temp_dir().join(format!("dfl-skills-{}", crate::interp::new_run_id()));
        fs::create_dir(&root).unwrap();
        let header = "\u{feff}---\r\nname: \"review\" # comment\r\ndescription: Review files\r\n";
        for (dir, end) in [("incomplete", ""), ("valid", "...\r\n")] {
            let path = root.join(dir);
            fs::create_dir(&path).unwrap();
            fs::write(path.join("SKILL.md"), format!("{header}{end}")).unwrap();
        }
        let mut matches = Vec::new();
        collect_skill_matches(&root, "review", &mut matches, &mut HashSet::new());
        let expected = root.join("valid").canonicalize().unwrap();
        fs::remove_dir_all(root).unwrap();
        assert_eq!(matches, vec![expected]);
    }

    #[test]
    fn skill_catalog_uses_only_top_level_metadata_in_closed_headers() {
        for (raw, expected) in [
            (
                "|- # comment\n  first # literal\n  # second",
                "first # literal\n# second",
            ),
            (
                "plain#tag # comment\n  # ignored\n  C#\t# comment",
                "plain#tag C#",
            ),
            ("'author''s # note' # comment", "author's # note"),
            (
                "\"a \\\" # note\n  # more\" # comment",
                "a \" # note # more",
            ),
            (
                "\"Review \\\"files\\\"\n  carefully\"",
                "Review \"files\" carefully",
            ),
            ("\n  Read the\n  report", "Read the report"),
        ] {
            let content = format!("\u{feff}---\r\nname: \"review\" # comment\r\ndescription: {raw}\nmetadata:\n  description: nested\n...\nname: body\ndescription: body");
            let (name, description) = skill_frontmatter(&content);
            assert_eq!(name.as_deref(), Some("review"));
            assert_eq!(description.as_deref(), Some(expected));
        }
        for content in [
            "---\nname: body\ndescription: body",
            "---\n---\ndescription: body",
        ] {
            assert_eq!(skill_frontmatter(content), (None, None));
        }
    }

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
        let mut summary = PiStreamSummary::new(
            1,
            "worker",
            "worker",
            "run-1",
            workspace,
            OutputFormat::Text,
            false,
        );
        summary.feed_line(session).unwrap();
        assert!(summary
            .feed_line("[]")
            .unwrap_err()
            .contains("must be an object"));
        assert!(summary.feed_line(r#"{"type":"session"}"#).is_ok());

        let mut summary = PiStreamSummary::new(
            1,
            "worker",
            "worker",
            "run-1",
            workspace,
            OutputFormat::Text,
            false,
        );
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

    fn usage_stream() -> PiStreamSummary {
        let mut summary = PiStreamSummary::new(
            1,
            "worker",
            "worker",
            "run-1",
            Path::new("."),
            OutputFormat::Text,
            false,
        );
        summary.feed_line(r#"{"type":"session"}"#).unwrap();
        summary
    }

    #[test]
    fn pi_checks_the_fallback_sum_only_when_total_tokens_is_absent() {
        let mut summary = usage_stream();
        summary
            .feed_line(r#"{"type":"turn_end","message":{"usage":{"input":18446744073709551609,"output":1,"cacheRead":2,"cacheWrite":3}}}"#)
            .unwrap();
        assert_eq!(summary.stats.total_tokens, u64::MAX);

        let mut summary = usage_stream();
        let err = summary
            .feed_line(r#"{"type":"turn_end","message":{"usage":{"input":18446744073709551609,"output":1,"cacheRead":2,"cacheWrite":4}}}"#)
            .unwrap_err();
        assert!(err.contains("overflow"), "{err}");
        assert_eq!(summary.stats, PiStats::default());

        let mut summary = usage_stream();
        summary
            .feed_line(r#"{"type":"turn_end","message":{"usage":{"input":18446744073709551615,"cacheWrite":1,"totalTokens":42}}}"#)
            .unwrap();
        assert_eq!(summary.stats.total_tokens, 42);
    }

    #[test]
    fn pi_checks_each_token_counter_before_accumulating_turns() {
        for field in ["input", "output", "cacheRead", "cacheWrite", "totalTokens"] {
            let turn = |value: &str| {
                format!(
                    r#"{{"type":"turn_end","message":{{"usage":{{"{field}":{value},"cost":{{"total":0.25}}}}}}}}"#
                )
            };
            let mut summary = usage_stream();
            summary.feed_line(&turn("18446744073709551615")).unwrap();
            assert_eq!(summary.stats.total_tokens, u64::MAX, "{field}");

            // A nonzero prior count could mask saturation as a merge overflow.
            let mut summary = usage_stream();
            summary.feed_line(&turn("0")).unwrap();
            let before = summary.stats.clone();
            let err = summary
                .feed_line(&turn("18446744073709551616"))
                .unwrap_err();
            assert!(err.contains("overflow"), "{field}: {err}");
            assert_eq!(summary.stats, before, "{field}");
        }
    }

    #[test]
    fn pi_rejects_an_overflowing_turn_without_partial_stats() {
        for field in ["input", "output", "cacheRead", "totalTokens"] {
            let mut summary = usage_stream();
            let turn = |n: u64| {
                let total = if field == "totalTokens" {
                    ""
                } else {
                    r#", "totalTokens":1"#
                };
                format!(
                    r#"{{"type":"turn_end","message":{{"usage":{{"{field}":{n}{total},"cost":{{"total":0.25}}}}}}}}"#
                )
            };
            summary.feed_line(&turn(u64::MAX - 1)).unwrap();
            summary.feed_line(&turn(1)).unwrap();
            assert_eq!(summary.stats.turns, 2);
            assert_eq!(summary.stats.cost_total, 0.5);
            let before = summary.stats.clone();
            let err = summary.feed_line(&turn(1)).unwrap_err();
            assert!(err.contains("overflow"), "{field}: {err}");
            assert_eq!(summary.stats, before, "{field}");
        }
    }

    #[test]
    fn pi_checks_turn_and_tool_counters() {
        for (turns, tools, tool_errors, event) in [
            (u64::MAX, 0, 0, r#"{"type":"turn_end"}"#),
            (0, u64::MAX, 0, r#"{"type":"tool_execution_end"}"#),
            (
                0,
                0,
                u64::MAX,
                r#"{"type":"tool_execution_end","isError":true}"#,
            ),
        ] {
            let mut summary = usage_stream();
            summary.stats.turns = turns;
            summary.stats.tools = tools;
            summary.stats.tool_errors = tool_errors;
            let before = summary.stats.clone();
            let err = summary.feed_line(event).unwrap_err();
            assert!(err.contains("overflow"), "{err}");
            assert_eq!(summary.stats, before);
        }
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
    fn generic_tool_detail_uses_only_recognized_nonblank_strings() {
        let describe = |raw: &str| {
            let args = parse_json_line(raw).unwrap();
            describe_tool("custom", &args, Path::new("/work"), "run-1", false, "…")
        };
        assert_eq!(describe(r#"{"payload":"private-value"}"#), None);
        assert_eq!(
            describe(r#"{"path":"  ","query":42,"payload":"private-value"}"#),
            None
        );
        assert_eq!(
            describe(r#"{"query":"search terms","path":"/work/src/lib.rs"}"#).as_deref(),
            Some("src/lib.rs")
        );
    }

    #[test]
    fn renders_single_line_tools_and_expands_with_verbose() {
        let value = parse_json_line(
            r#"{"type":"tool_execution_end","toolName":"bash","isError":false,"result":{"content":[{"type":"text","text":"one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine"}]}}"#,
        )
        .unwrap();
        let result_text = extract_tool_result_text(value.get("result").unwrap());
        assert_eq!(
            result_text,
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine"
        );
        let args = parse_json_line(r#"{"command":"echo ok"}"#).unwrap();
        let workspace = Path::new("/work");
        let call = build_tool_call("bash", &args, workspace, "run-1", false);
        let capped = render_tool_event(
            1,
            "worker",
            Some(&call),
            "bash",
            false,
            &result_text,
            None,
            false,
        );
        assert_eq!(capped, "  ok bash echo ok");
        let full = render_tool_event(
            1,
            "worker",
            Some(&call),
            "bash",
            false,
            &result_text,
            None,
            true,
        );
        assert!(full.contains("\n    one\n    two\n    three\n    four\n    five\n    six\n    seven\n    eight\n    nine"));
        assert!(!full.contains("omitted"));
        let longer: String = (1..=12)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let capped_long = render_tool_event(1, "worker", None, "read", false, &longer, None, false);
        assert_eq!(capped_long, "  ok read");
        let verbose_long = render_tool_event(1, "worker", None, "read", false, &longer, None, true);
        assert!(verbose_long.contains("\n    12"), "{verbose_long}");
        assert!(!verbose_long.contains("omitted"));
        let failed = render_tool_event(1, "worker", None, "edit", true, "bad", None, false);
        assert_eq!(failed, "  x edit\n    bad");
    }

    #[test]
    fn single_line_tools_show_args_stats_and_errors() {
        let workspace = Path::new("/work/repo");
        let read_args = parse_json_line(r#"{"path":"/work/repo/src/lib.rs"}"#).unwrap();
        let read_call = build_tool_call("read", &read_args, workspace, "run-1", false);
        let hidden = render_tool_event(
            1,
            "w",
            Some(&read_call),
            "read",
            false,
            "line one\nline two",
            None,
            false,
        );
        assert_eq!(hidden, "  ok read src/lib.rs  2 lines");
        let expanded = render_tool_event(
            1,
            "w",
            Some(&read_call),
            "read",
            false,
            "line one\nline two",
            None,
            true,
        );
        assert!(
            expanded.contains("\n    line one\n    line two"),
            "{expanded}"
        );
        let read_error = render_tool_event(
            1,
            "w",
            Some(&read_call),
            "read",
            true,
            "permission denied\nmore",
            None,
            false,
        );
        assert_eq!(
            read_error,
            "  x read src/lib.rs\n    permission denied\n    more"
        );

        let grep_args = parse_json_line(r#"{"pattern":"fn main","path":"src"}"#).unwrap();
        let grep_call = build_tool_call("grep", &grep_args, workspace, "run-1", false);
        let matches: String = (1..=16)
            .map(|n| format!("src/lib.rs:{n}: match {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let grep = render_tool_event(
            1,
            "w",
            Some(&grep_call),
            "grep",
            false,
            &matches,
            None,
            false,
        );
        assert_eq!(grep, "  ok grep /fn main/ in src  16 matches");
        let no_matches = render_tool_event(
            1,
            "w",
            Some(&grep_call),
            "grep",
            false,
            "No matches found",
            None,
            false,
        );
        assert_eq!(no_matches, "  ok grep /fn main/ in src  0 matches");
        let grep_verbose = render_tool_event(
            1,
            "w",
            Some(&grep_call),
            "grep",
            false,
            &matches,
            None,
            true,
        );
        assert!(
            grep_verbose.contains("src/lib.rs:16: match 16"),
            "{grep_verbose}"
        );
        assert!(!grep_verbose.contains("omitted"), "{grep_verbose}");

        let write_args = parse_json_line(r#"{"path":"out.md","content":"hello"}"#).unwrap();
        let write_call = build_tool_call("write", &write_args, workspace, "run-1", false);
        let write_ok = render_tool_event(
            1,
            "w",
            Some(&write_call),
            "write",
            false,
            "Successfully wrote file",
            None,
            false,
        );
        assert_eq!(write_ok, "  ok write out.md");
        let write_error = render_tool_event(
            1,
            "w",
            Some(&write_call),
            "write",
            true,
            "disk full",
            None,
            false,
        );
        assert_eq!(write_error, "  x write out.md\n    disk full");
        let long_error = format!("first line\n{}", "e".repeat(200));
        let rendered_long_error = render_tool_event(
            1,
            "w",
            Some(&write_call),
            "write",
            true,
            &long_error,
            None,
            false,
        );
        assert_eq!(
            rendered_long_error,
            format!("  x write out.md\n    first line\n    {}", "e".repeat(200))
        );
    }

    #[test]
    fn renders_pi_like_tool_calls() {
        let workspace = Path::new("/work/repo");
        let args =
            parse_json_line(r#"{"path":"/work/repo/src/lib.rs","offset":1,"limit":460}"#).unwrap();
        let call = build_tool_call("read", &args, workspace, "run-1", false);
        let rendered = render_tool_event(1, "w", Some(&call), "read", false, "", None, false);
        assert_eq!(rendered, "  ok read src/lib.rs:1-460");

        let args = parse_json_line(
            r#"{"path":"/work/repo/src/lib.rs","edits":[{"oldText":"old line","newText":"new line"}]}"#,
        )
        .unwrap();
        let call = build_tool_call("edit", &args, workspace, "run-1", false);
        let rendered = render_tool_event(
            1,
            "w",
            Some(&call),
            "edit",
            false,
            "Successfully replaced 1 block(s).",
            None,
            false,
        );
        assert_eq!(rendered, "  ok edit src/lib.rs  +1 -1");
        assert!(!rendered.contains("Successfully"), "{rendered}");
        let details = parse_json_line(r#"{"diff":"+ changed"}"#).unwrap();
        let rendered = render_tool_event(
            1,
            "w",
            Some(&call),
            "edit",
            false,
            "Successfully replaced 1 block(s).",
            Some(&details),
            false,
        );
        assert_eq!(rendered, "  ok edit src/lib.rs  +1");

        let args = parse_json_line(
            r#"{"path":"/work/repo/notes.md","content":"one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\neleven\ntwelve"}"#,
        )
        .unwrap();
        let call = build_tool_call("write", &args, workspace, "run-1", false);
        let rendered = render_tool_event(
            1,
            "w",
            Some(&call),
            "write",
            false,
            "Successfully wrote file",
            None,
            false,
        );
        assert_eq!(rendered, "  ok write notes.md");
        assert!(!rendered.contains("one"), "{rendered}");
        assert!(!rendered.contains("Successfully"), "{rendered}");

        let args = parse_json_line(
            r#"{"command":"line one\nline two\nline three\nline four","timeout":300}"#,
        )
        .unwrap();
        let call = build_tool_call("bash", &args, workspace, "run-1", false);
        let rendered = render_tool_event(1, "w", Some(&call), "bash", false, "", None, false);
        assert_eq!(rendered, "  ok bash line one line two line three line four");
        assert!(!rendered.contains("timeout"), "{rendered}");

        let command: String = (1..=10)
            .map(|n| format!("step {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let args = parse_json_line(&format!(r#"{{"command":{}}}"#, json_string(&command))).unwrap();
        let call = build_tool_call("bash", &args, workspace, "run-1", false);
        let rendered = render_tool_event(1, "w", Some(&call), "bash", false, "", None, false);
        assert_eq!(
            rendered,
            "  ok bash step 1 step 2 step 3 step 4 step 5 step 6 step 7 step 8 step 9 step 10"
        );
        assert!(!rendered.contains('\n'), "{rendered}");

        let args = parse_json_line(r#"{"pattern":"fn main","path":"/work/repo/src"}"#).unwrap();
        let call = build_tool_call("grep", &args, workspace, "run-1", false);
        let rendered = render_tool_event(1, "w", Some(&call), "grep", false, "", None, false);
        assert_eq!(rendered, "  ok grep /fn main/ in src");

        let args = parse_json_line(r#"{"query":"DFL output"}"#).unwrap();
        let call = build_tool_call("mcp__docs__search", &args, workspace, "run-1", false);
        let rendered = render_tool_event(
            1,
            "w",
            Some(&call),
            "mcp__docs__search",
            false,
            "",
            None,
            false,
        );
        assert_eq!(rendered, "  ok mcp__docs__search query=\"DFL output\"");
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
        let mut summary = PiStreamSummary::new(
            1,
            "worker",
            "worker",
            "run-1",
            workspace,
            OutputFormat::Text,
            false,
        );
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
        let expected = format!("{}résumé\"day", "x".repeat(512 * 1024));
        let line = format!(
            "{{\"type\":\"session\",\"text\":\"{}résumé\\\"day\"}}",
            "x".repeat(512 * 1024)
        );
        let value = parse_json_line(&line).unwrap();
        assert_eq!(
            value.get("text").and_then(Json::as_str),
            Some(expected.as_str())
        );
    }
}
