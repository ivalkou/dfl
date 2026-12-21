//! Native pi adapter: builds pi invocations, writes JSONL logs, and prints
//! a concise summary without shell scripts or jq.

use std::fs::{self, OpenOptions};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::ast::{AgentSpec, AgentVars};
use crate::error::{Error, Result};
use crate::interp::RunDirs;

const PI_META_SYSTEM: &str = include_str!("../../docs/meta-agent-system.md");
const PI_LANGUAGE_SPEC: &str = include_str!("../../docs/language.md");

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
        agent: &AgentSpec,
        reads: &[String],
        writes: &[String],
        workspace: &Path,
        run_dirs: &RunDirs,
        envs: &[(String, String)],
        step_log: &Path,
        stderr_log: &Path,
    ) -> Result<()> {
        let mut args = agent_flags(&self.tokens, agent)?;
        args.push("--".to_string());
        args.push(build_agent_prompt(agent, reads, writes, run_dirs));
        self.execute(
            &args,
            workspace,
            envs,
            step_log,
            stderr_log,
            &format!("agent '{}'", agent.name),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_meta(
        &self,
        target: &str,
        prompt: &str,
        workspace: &Path,
        vars: &AgentVars,
        envs: &[(String, String)],
        step_log: &Path,
        stderr_log: &Path,
    ) -> Result<()> {
        let mut args = meta_flags(&self.tokens, vars)?;
        args.extend([
            "--".to_string(),
            format!("Create the DFL file {target} in the current directory.\n\nTask:\n{prompt}\n"),
        ]);
        self.execute(&args, workspace, envs, step_log, stderr_log, "meta-agent")
    }

    #[allow(clippy::too_many_arguments)]
    fn execute(
        &self,
        args: &[String],
        workspace: &Path,
        envs: &[(String, String)],
        step_log: &Path,
        stderr_log: &Path,
        what: &str,
    ) -> Result<()> {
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
        let stdout = open(step_log)?;
        let stderr = open(stderr_log)?;
        let mut command = Command::new(&self.tokens[0]);
        command
            .args(args)
            .current_dir(workspace)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr));
        for (key, value) in envs {
            command.env(key, value);
        }
        let status = command
            .status()
            .map_err(|err| Error::runtime(format!("failed to start {what}: {err}"), None))?;
        let summary = summarize_pi_json(step_log, stderr_log);
        if !status.success() {
            return Err(Error::runtime(
                format!("{what} exited with an error: {status}"),
                None,
            ));
        }
        summary.map_err(|message| Error::runtime(format!("{what}: {message}"), None))?;
        Ok(())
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
            format!("{owner}: --provider requires a model (set :model/:agent-vars or :meta-vars)"),
            None,
        ));
    }
    Ok(())
}

pub(crate) fn meta_flags(tokens: &[String], vars: &AgentVars) -> Result<Vec<String>> {
    let mut args = Vec::new();
    args.extend_from_slice(&tokens[1..]);
    args.extend([
        "--mode".to_string(),
        "json".to_string(),
        "--no-session".to_string(),
        "--tools".to_string(),
        "read,write,edit,grep,find,ls".to_string(),
        "--no-mcp".to_string(),
        "--no-skills".to_string(),
        "--no-context-files".to_string(),
        "--no-extensions".to_string(),
        "--no-prompt-templates".to_string(),
        "--append-system-prompt".to_string(),
        PI_META_SYSTEM.to_string(),
        "--append-system-prompt".to_string(),
        PI_LANGUAGE_SPEC.to_string(),
    ]);
    if let Some(model) = &vars.model {
        args.push("--model".to_string());
        args.push(model.clone());
    }
    if let Some(thinking) = &vars.thinking {
        args.push("--thinking".to_string());
        args.push(thinking.clone());
    }
    let provider_requested = tokens[1..].iter().any(|flag| flag == "--provider");
    ensure_provider_has_model(provider_requested, vars.model.is_some(), "meta-agent")?;
    Ok(args)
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

fn summarize_pi_json(step_log: &Path, stderr_log: &Path) -> std::result::Result<(), String> {
    let content = fs::read_to_string(step_log)
        .map_err(|err| format!("failed to read JSONL log '{}': {err}", step_log.display()))?;
    if content.is_empty() {
        return Err("pi produced no JSONL events".to_string());
    }
    if !content.ends_with('\n') {
        return Err("pi JSONL stream does not end with LF".to_string());
    }
    let mut saw_event = false;
    let mut saw_terminal = false;
    let mut last_text = String::new();
    for (index, line) in content.lines().enumerate() {
        if saw_terminal {
            return Err(format!(
                "JSONL record after agent_settled at line {}",
                index + 1
            ));
        }
        let Some(value) = parse_json_line(line) else {
            return Err(format!("invalid JSONL record at line {}", index + 1));
        };
        if !matches!(value, Json::Object(_)) {
            return Err(format!(
                "JSONL record at line {} must be an object",
                index + 1
            ));
        }
        let kind = value
            .get("type")
            .and_then(Json::as_str)
            .ok_or_else(|| format!("JSONL record at line {} has no string type", index + 1))?;
        if !saw_event {
            if kind != "session" {
                return Err(format!(
                    "first JSONL record has type '{kind}', expected 'session'"
                ));
            }
            saw_event = true;
        }
        if kind == "agent_settled" {
            match value.get("aborted").and_then(Json::as_bool) {
                Some(false) => saw_terminal = true,
                Some(true) => {
                    return Err("pi session ended aborted (agent_settled aborted=true)".to_string());
                }
                None => {
                    return Err(format!(
                        "agent_settled record at line {} has no boolean aborted field",
                        index + 1
                    ));
                }
            }
        }
        match kind {
            "tool_execution_end" => {
                let tool = value
                    .get("toolName")
                    .and_then(Json::as_str)
                    .unwrap_or("unknown");
                let is_error = value
                    .get("isError")
                    .and_then(Json::as_bool)
                    .unwrap_or(false);
                println!(
                    "[pi] tool {} {}",
                    tool,
                    if is_error { "error" } else { "ok" }
                );
            }
            "message_end" => {
                if let Some(message) = value.get("message") {
                    if message.get("role").and_then(Json::as_str) == Some("assistant") {
                        if let Some(content) = message.get("content").and_then(Json::as_array) {
                            for item in content {
                                if item.get("type").and_then(Json::as_str) == Some("text") {
                                    if let Some(text) = item.get("text").and_then(Json::as_str) {
                                        last_text = text.to_string();
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if !saw_event {
        return Err("pi produced no JSONL events".to_string());
    }
    if !saw_terminal {
        return Err("pi JSONL stream has no terminal agent_settled event".to_string());
    }
    if !last_text.is_empty() {
        println!("{last_text}");
    }
    println!("[pi] trace: {}", step_log.display());
    if let Ok(stderr) = fs::read_to_string(stderr_log) {
        let lines: Vec<&str> = stderr.lines().collect();
        let start = lines.len().saturating_sub(5);
        for line in &lines[start..] {
            eprintln!("{line}");
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number,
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
            b'-' | b'0'..=b'9' => {
                self.number()?;
                Ok(Json::Number)
            }
            _ => Err(()),
        }
    }

    fn literal(&mut self, text: &str) -> std::result::Result<(), ()> {
        for byte in text.bytes() {
            self.expect(byte)?;
        }
        Ok(())
    }

    fn number(&mut self) -> std::result::Result<(), ()> {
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
        Ok(())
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
                    let start = self.pos - 1;
                    let rest = std::str::from_utf8(&self.bytes[start..]).map_err(|_| ())?;
                    let ch = rest.chars().next().ok_or(())?;
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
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
}
