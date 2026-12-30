//! Native Codex exec adapter. Prompts arrive on stdin, never as positional arguments.
use crate::cancel;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::pi::{PiStats, PiStreamSummary};
use super::{build_agent_prompt, execute, AgentDeadline, Stream};
use crate::ast::{validate_codex_flags, AgentSpec};
use crate::error::{Error, Result};
use crate::interp::RunDirs;
use crate::json::{parse_json_line, Json};
use crate::report::{json_string, OutputFormat};

#[derive(Clone, Debug)]
pub struct CodexAdapter {
    tokens: Vec<String>,
}

pub fn validate_codex_command(tokens: &[String]) -> Result<()> {
    if tokens.first().map_or(true, |s| {
        s.is_empty() || s.contains(char::is_whitespace) || s.starts_with('-') || s.contains('\0')
    }) {
        return Err(Error::runtime(
            "codex command must start with an executable",
            None,
        ));
    }
    validate_codex_flags(&tokens[1..], true).map_err(|message| Error::runtime(message, None))
}

impl CodexAdapter {
    pub fn new(tokens: Vec<String>) -> Result<Self> {
        validate_codex_command(&tokens)?;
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
        // MCP discovery runs an external command before execute reopens the logs.
        let log_dir = super::PinnedDir::for_file(step_log, "log")?;
        let temp = Scratch::create(&std::env::temp_dir())?;
        let deadline = AgentDeadline::new(&agent.name, agent_timeout);
        let mut args = agent_args(&self.tokens, agent, Some(&temp.0))?;
        let files = skill_files(agent)?;
        let mut session = super::Session::open(agent)?;
        let config = AgentConfig::new(&temp, envs, agent.skills.is_none(), session.as_ref())?;
        if let Some((session, id)) = session
            .as_mut()
            .and_then(|s| s.id.clone().map(|id| (s, id)))
        {
            session.verify(
                &thread_path(&config.home, &id)?,
                &id,
                workspace,
                false,
                false,
            )?;
            // Profile, subagent and other exec-only switches precede resume.
            let end = args.len() - 1;
            args.splice(end..end, ["resume".into(), id]);
        }
        let make_command = || config.command(&self.tokens[0], workspace, run_dirs, envs);
        let servers = list_mcp(make_command(), workspace, &temp.0, &deadline)?;
        let overrides = mcp_overrides(&servers, agent.mcp.as_deref().unwrap_or_default())?;
        args.splice(1..1, overrides);

        let mut prompt = build_agent_prompt(agent, reads, writes, run_dirs);
        if !agent.correction && !files.is_empty() {
            prompt = format!("Use only the following skills. Read the relevant SKILL.md files before using them:\n{}\n\n{prompt}", files.join("\n"));
        }
        let stdin = temp.write("prompt", &prompt)?;
        if let Some(system) = &agent.system_prompt {
            temp.write("system", system)?;
        }
        let mut command = make_command();
        command
            .args(args)
            .stdin(File::open(&stdin).map_err(|e| file_error(&stdin, e))?);
        let display = PiStreamSummary::new(
            step,
            &agent.name,
            final_label,
            run_id,
            workspace,
            output_format,
            verbose,
        )
        .with_live_output(crate::progress::output_enabled());
        let mut summary = CodexStream::new(display, temp.0.join("last-message"));
        if let Some(session) = &session {
            session.start()?;
        }
        let answer = execute(
            command,
            "codex",
            &mut summary,
            workspace,
            &[],
            step_log,
            stderr_log,
            &log_dir,
            &deadline,
            stats,
            on_stats,
        );
        if let Some(mut session) = session {
            let saved = session.finish(
                summary.thread_id.as_deref(),
                workspace,
                false,
                answer.is_ok(),
                |id| thread_path(&config.home, id),
            );
            if answer.is_ok() {
                saved?;
            }
        }
        answer
    }
}

// A thread name is not an identity. Codex accepts both names and UUIDs, so
// require an exact UUID and its local rollout before invoking exec resume.
fn thread_path(home: &Path, id: &str) -> Result<PathBuf> {
    if id.len() != 36
        || !id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
    {
        return Err(super::session_error());
    }
    let root = home.join("sessions");
    if !fs::symlink_metadata(&root).is_ok_and(|m| m.is_dir()) {
        return Err(super::session_error());
    }
    let suffix = format!("-{id}.jsonl");
    let mut pending = vec![(root, 0)];
    while let Some((dir, depth)) = pending.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| file_error(&dir, e))? {
            let entry = entry.map_err(|e| file_error(&dir, e))?;
            let kind = entry
                .file_type()
                .map_err(|e| file_error(&entry.path(), e))?;
            if depth < 3 && kind.is_dir() {
                pending.push((entry.path(), depth + 1));
            } else if kind.is_file() && entry.file_name().to_string_lossy().ends_with(&suffix) {
                return Ok(entry.path());
            }
        }
    }
    Err(super::session_error())
}

pub(crate) fn dry_argv(tokens: &[String], agent: &AgentSpec) -> Result<Vec<String>> {
    validate_codex_command(tokens)?;
    skill_files(agent)?;
    let mut argv = vec![tokens[0].clone()];
    argv.extend(agent_args(tokens, agent, None)?);
    Ok(argv)
}

#[cfg(test)]
fn codex_argv(tokens: &[String], agent: &AgentSpec) -> Result<String> {
    let args = dry_argv(tokens, agent)?;
    Ok(super::pi::format_pi_argv(&args[0], &args[1..], false))
}

fn toml_string(value: &str) -> String {
    // JSON's basic string escapes also work in TOML, but DEL must be escaped too.
    json_string(value).replace('\u{7f}', "\\u007f")
}

fn agent_args(tokens: &[String], agent: &AgentSpec, dir: Option<&Path>) -> Result<Vec<String>> {
    let mut args =
        Vec::from(["exec", "--json", "--ephemeral", "--skip-git-repo-check"].map(String::from));
    if agent.retries > 0 {
        args.retain(|arg| arg != "--ephemeral");
    }
    validate_codex_flags(&agent.codex_flags, false)
        .map_err(|message| Error::runtime(message, Some(agent.span)))?;
    let start = args.len();
    args.extend_from_slice(&tokens[1..]);
    args.extend_from_slice(&agent.codex_flags);
    validate_codex_flags(&args[start..], true)
        .map_err(|message| Error::runtime(message, Some(agent.span)))?;
    if agent.skills.is_some() {
        args.extend(
            [
                "-c",
                "skills.include_instructions=false",
                "-c",
                "skills.bundled.enabled=false",
            ]
            .map(String::from),
        );
    }
    if let Some(model) = &agent.vars.model {
        args.extend(["--model".into(), model.clone()]);
    }
    if let Some(level) = agent.vars.thinking.as_deref() {
        let effort = if level == "off" { "none" } else { level };
        args.extend([
            "-c".into(),
            format!("model_reasoning_effort={}", toml_string(effort)),
        ]);
    }
    if let Some(instructions) = &agent.instructions {
        let value = if dir.is_some() {
            toml_string(instructions)
        } else {
            "<elided>".into()
        };
        args.extend(["-c".into(), format!("developer_instructions={value}")]);
    }
    let path = |name: &str| -> Result<String> {
        match dir {
            None => Ok(format!("<{name}>")),
            Some(dir) => dir
                .join(name)
                .into_os_string()
                .into_string()
                .map_err(|_| Error::runtime("codex scratch path must be UTF-8", None)),
        }
    };
    if agent.system_prompt.is_some() {
        args.extend([
            "-c".into(),
            format!("model_instructions_file={}", toml_string(&path("system")?)),
        ]);
    }
    args.extend([
        "--output-last-message".into(),
        path("last-message")?,
        "-".into(),
    ]);
    Ok(args)
}

// Codex merges tables, so mcp_servers={} does not disable inherited servers.
// Never put the inventory (which may contain credentials) in DFL logs.
fn list_mcp(
    mut cmd: Command,
    workspace: &Path,
    dir: &Path,
    deadline: &AgentDeadline,
) -> Result<Json> {
    let (mut capture, writer) = super::CaptureFile::create(&dir.join("mcp"))?;
    #[cfg(unix)]
    fs::remove_file(&capture.path).map_err(|e| file_error(&capture.path, e))?;
    cmd.args(["mcp", "list", "--json"])
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    deadline.check()?;
    let mut child = cmd
        .spawn()
        .map_err(|e| Error::runtime(format!("failed to start Codex MCP discovery: {e}"), None))?;
    drop(cmd);
    loop {
        let error = match deadline.check() {
            Err(error) => error,
            Ok(()) => match child.try_wait() {
                Ok(Some(status)) => {
                    deadline.check()?;
                    if status.success() {
                        break;
                    }
                    return Err(Error::runtime("codex mcp list --json failed", None));
                }
                Ok(None) => {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(e) => {
                    Error::runtime(format!("failed to wait for Codex MCP discovery: {e}"), None)
                }
            },
        };
        cancel::terminate_and_reap(&mut child, &mut cancel::ChildCancel::new());
        return Err(error);
    }
    let mut data = String::new();
    capture
        .reader
        .read_to_string(&mut data)
        .map_err(|e| file_error(&capture.path, e))?;
    parse_json_line(&data).ok_or_else(|| Error::runtime("invalid Codex MCP inventory", None))
}

fn mcp_overrides(inventory: &Json, requested: &[String]) -> Result<Vec<String>> {
    let invalid = || Error::runtime("invalid Codex MCP server entry", None);
    let mut args = Vec::new();
    let mut missing: Vec<_> = requested.iter().map(String::as_str).collect();
    for entry in inventory.as_array().ok_or_else(invalid)? {
        let name = string(entry, "name").ok_or_else(invalid)?;
        let enabled = entry
            .get("enabled")
            .and_then(Json::as_bool)
            .ok_or_else(invalid)?;
        if !enabled {
            continue;
        }
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(invalid());
        }
        if requested.iter().any(|s| s == name) {
            missing.retain(|s| *s != name);
        } else {
            args.extend(["-c".into(), format!("mcp_servers.{name}.enabled=false")]);
        }
    }
    if !missing.is_empty() {
        return Err(Error::runtime(
            format!(
                "unknown or disabled Codex MCP servers: {}",
                missing.join(", ")
            ),
            None,
        ));
    }
    Ok(args)
}

fn file_error(path: &Path, error: std::io::Error) -> Error {
    Error::runtime(
        format!("codex scratch file '{}': {error}", path.display()),
        None,
    )
}

fn skill_files(agent: &AgentSpec) -> Result<Vec<String>> {
    agent
        .resolved_skills
        .iter()
        .map(|root| {
            let root = Path::new(root);
            let file = if root.is_dir() {
                root.join("SKILL.md")
            } else {
                root.to_path_buf()
            };
            let invalid = || {
                Error::runtime(
                    format!(
                        "agent '{}': expected a skill file inside '{}'",
                        agent.name,
                        root.display()
                    ),
                    Some(agent.span),
                )
            };
            let resolved = file.canonicalize().map_err(|_| invalid())?;
            if !resolved.is_file()
                || (root.is_dir()
                    && !resolved.starts_with(root.canonicalize().map_err(|_| invalid())?))
            {
                return Err(invalid());
            }
            Ok(json_string(&resolved.display().to_string()))
        })
        .collect()
}

// A fresh home cannot see a file-based login. In that case select a private
// profile in the original home, never copy or link the login file.
struct AgentConfig {
    home: PathBuf,
    profile: Option<String>,
}
impl AgentConfig {
    fn new(
        temp: &Scratch,
        envs: &[(String, String)],
        discover: bool,
        session: Option<&super::Session<'_>>,
    ) -> Result<Self> {
        let original = envs
            .iter()
            .find(|(k, _)| k == "CODEX_HOME")
            .map(|(_, v)| PathBuf::from(v))
            .or_else(|| {
                std::env::var_os("CODEX_HOME")
                    .filter(|p| !p.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".codex")));
        let mut bytes = Vec::new();
        let mut home = session.map_or(temp.0.as_path(), |s| s.dir).join("home");
        let mut profile = None;
        if let Some(original) = &original {
            let source = original.join("config.toml");
            match fs::read(&source) {
                Ok(data) => bytes = data,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(file_error(&source, e)),
            }
            let auth = original.join("auth.json");
            if auth.try_exists().map_err(|e| file_error(&auth, e))? {
                home = original
                    .canonicalize()
                    .map_err(|e| file_error(original, e))?;
                profile = Some(format!(
                    "dfl-{}-{}",
                    std::process::id(),
                    temp.0
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .trim_start_matches('.')
                ));
            }
        }
        // A temporary home holds the rollouts themselves. With file login,
        // Codex owns the history in its normal home; recreate only the private
        // profile, under the same name, without copying credentials.
        if let Some(session) = session {
            let marker = session.dir.join("codex-config");
            let home_str = home.to_str().ok_or_else(super::session_error)?;
            if session.id.is_some() || marker.exists() {
                if !fs::symlink_metadata(&marker).is_ok_and(|m| m.is_file()) {
                    return Err(super::session_error());
                }
                let saved = fs::read_to_string(&marker).map_err(|e| file_error(&marker, e))?;
                let (name, previous_home) =
                    saved.split_once('\n').ok_or_else(super::session_error)?;
                if previous_home != home_str || name.is_empty() != profile.is_none() {
                    return Err(super::session_error());
                }
                let path = session.dir.join("profile.toml");
                if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
                    || fs::read(&path).map_err(|e| file_error(&path, e))? != bytes
                {
                    return Err(Error::runtime(
                        "Codex configuration changed during session",
                        None,
                    ));
                }
                if profile.is_none() {
                    let config = home.join("config.toml");
                    if !fs::symlink_metadata(&home).is_ok_and(|m| m.is_dir())
                        || !fs::symlink_metadata(&config).is_ok_and(|m| m.is_file())
                        || fs::read(&config).map_err(|e| file_error(&config, e))? != bytes
                    {
                        return Err(super::session_error());
                    }
                    return Ok(Self { home, profile });
                }
                if !name.starts_with("dfl-")
                    || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                {
                    return Err(super::session_error());
                }
                profile = Some(name.to_string());
            } else {
                let path = session.dir.join("profile.toml");
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .and_then(|mut file| file.write_all(&bytes))
                    .map_err(|e| file_error(&path, e))?;
                let data = format!("{}\n{home_str}", profile.as_deref().unwrap_or_default());
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&marker)
                    .and_then(|mut file| file.write_all(data.as_bytes()))
                    .map_err(|e| file_error(&marker, e))?;
            }
        }
        if profile.is_none() {
            private_dir(&home).map_err(|e| file_error(&home, e))?;
            #[cfg(unix)]
            if let Some(original) = original.filter(|_| discover) {
                let skills = original.join("skills");
                if skills.is_dir() {
                    let dest = home.join("skills");
                    private_dir(&dest).map_err(|e| file_error(&dest, e))?;
                    for entry in fs::read_dir(&skills).map_err(|e| file_error(&skills, e))? {
                        let entry = entry.map_err(|e| file_error(&skills, e))?;
                        if entry.file_name() == ".system" {
                            continue;
                        }
                        let target = match entry.path().canonicalize() {
                            Ok(path) => path,
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                            Err(e) => return Err(file_error(&entry.path(), e)),
                        };
                        std::os::unix::fs::symlink(target, dest.join(entry.file_name()))
                            .map_err(|e| file_error(&dest, e))?;
                    }
                }
            }
        }
        let dest = home.join(
            profile
                .as_ref()
                .map(|name| format!("{name}.config.toml"))
                .unwrap_or_else(|| "config.toml".into()),
        );
        let mut options = fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut output = options
            .create_new(true)
            .write(true)
            .open(&dest)
            .map_err(|e| file_error(&dest, e))?;
        let config = Self { home, profile };
        output.write_all(&bytes).map_err(|e| file_error(&dest, e))?;
        Ok(config)
    }
    fn command(
        &self,
        exe: &str,
        workspace: &Path,
        run_dirs: &RunDirs,
        envs: &[(String, String)],
    ) -> Command {
        let mut cmd = super::step_command(exe, workspace, run_dirs);
        for (key, value) in envs {
            cmd.env(key, value);
        }
        cmd.env("CODEX_HOME", &self.home);
        if let Some(profile) = &self.profile {
            cmd.args(["--profile", profile]);
        }
        cmd
    }
}
impl Drop for AgentConfig {
    fn drop(&mut self) {
        if let Some(profile) = &self.profile {
            let _ = fs::remove_file(self.home.join(format!("{profile}.config.toml")));
        }
    }
}
fn private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

struct Scratch(PathBuf);
impl Scratch {
    fn create(root: &Path) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let path = root.join(format!(
                ".codex-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match private_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(file_error(&path, err)),
            }
        }
    }
    fn write(&self, name: &str, content: &str) -> Result<PathBuf> {
        let path = self.0.join(name);
        fs::write(&path, content).map_err(|e| file_error(&path, e))?;
        Ok(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(PartialEq)]
enum Phase {
    Initial,
    Thread,
    Turn,
    Completed,
}

struct CodexStream {
    display: PiStreamSummary,
    last_message: PathBuf,
    phase: Phase,
    thread_id: Option<String>,
    line: usize,
}

fn string<'a>(value: &'a Json, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Json::as_str)
}

pub(super) fn tool_name<'a>(item: &'a Json, kind: &'a str) -> Option<&'a str> {
    Some(match kind {
        "command_execution" => "bash",
        "mcp_tool_call" | "dynamic_tool_call" => string(item, "tool").unwrap_or(kind),
        "file_change" | "web_search" | "collab_tool_call" | "image_view" => kind,
        _ => return None,
    })
}

pub(super) fn tool_failed(item: &Json) -> bool {
    matches!(
        string(item, "status"),
        Some("failed" | "declined" | "cancelled")
    ) || item
        .get("exit_code")
        .and_then(Json::as_f64)
        .is_some_and(|code| code != 0.0)
}

impl CodexStream {
    fn new(display: PiStreamSummary, last_message: PathBuf) -> Self {
        Self {
            display,
            last_message,
            phase: Phase::Initial,
            thread_id: None,
            line: 0,
        }
    }

    fn item(&mut self, event: &str, item: &Json) -> std::result::Result<(), String> {
        let kind = string(item, "type").ok_or("missing codex item type")?;
        if kind == "error" {
            if string(item, "severity") == Some("warning") {
                return Ok(());
            }
            return Err(format!(
                "codex error: {}",
                string(item, "message").unwrap_or("unknown error")
            ));
        }
        if self.phase != Phase::Turn {
            return Err(format!("codex item '{kind}' outside turn"));
        }
        if kind == "agent_message" && event == "item.completed" {
            string(item, "text").ok_or("missing codex agent_message text")?;
        }
        let Some(tool) = tool_name(item, kind) else {
            return Ok(());
        };
        let id = string(item, "id");
        match event {
            "item.started" => self.display.start_tool(
                id.ok_or("missing codex tool id")?,
                tool,
                item.get("arguments").unwrap_or(item),
            ),
            "item.completed" => {
                let failed = tool_failed(item);
                let result = item.get("aggregated_output").or_else(|| item.get("result"));
                self.display.end_tool(id, tool, failed, result)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn complete(&mut self, usage: Option<&Json>) -> std::result::Result<(), String> {
        self.display.stats.merge(&PiStats::codex_turn(usage)?)?;
        self.phase = Phase::Completed;
        Ok(())
    }
}

impl PiStats {
    pub fn codex_turn(usage: Option<&Json>) -> std::result::Result<Self, String> {
        let mut stats = PiStats {
            turns: 1,
            ..PiStats::default()
        };
        if let Some(usage) = usage {
            let tokens = |key| match usage.get(key) {
                Some(Json::UInt(n)) => Ok(*n),
                None if key == "cached_input_tokens" => Ok(0),
                _ => Err(format!("invalid codex usage field '{key}'")),
            };
            let input = tokens("input_tokens")?;
            let cached = tokens("cached_input_tokens")?;
            let output = tokens("output_tokens")?;
            stats.input_tokens = input
                .checked_sub(cached)
                .ok_or("codex cached tokens exceed input")?;
            stats.total_tokens = input.checked_add(output).ok_or("codex usage overflow")?;
            stats.output_tokens = output;
            stats.cache_read_tokens = cached;
        }
        Ok(stats)
    }
}

impl Stream for CodexStream {
    fn stats(&self) -> &PiStats {
        &self.display.stats
    }
    fn feed_line(&mut self, line: &str) -> std::result::Result<(), String> {
        self.line += 1;
        let value = parse_json_line(line)
            .ok_or_else(|| format!("invalid codex JSONL record at line {}", self.line))?;
        let event = string(&value, "type")
            .ok_or_else(|| format!("missing codex event type at line {}", self.line))?;
        match event {
            // Codex reports transport retries as errors. Success still requires a
            // completed turn and a zero exit status from the supervisor.
            "error"
                if self.phase == Phase::Turn
                    && string(&value, "message")
                        .is_some_and(|message| message.starts_with("Reconnecting...")) => {}
            "error" | "turn.failed" | "turn.aborted" | "turn.cancelled" | "thread.failed" => {
                let error = value.get("error").unwrap_or(&value);
                return Err(format!(
                    "codex {event}: {}",
                    string(error, "message")
                        .or_else(|| error.as_str())
                        .unwrap_or("unknown error")
                ));
            }
            "thread.started" if self.phase == Phase::Initial => {
                self.thread_id = string(&value, "thread_id").map(str::to_owned);
                self.phase = Phase::Thread;
            }
            "turn.started" if self.phase == Phase::Thread => self.phase = Phase::Turn,
            "item.started" | "item.updated" | "item.completed"
                if matches!(self.phase, Phase::Thread | Phase::Turn) =>
            {
                self.item(event, value.get("item").ok_or("missing codex item")?)?;
            }
            "turn.completed" if self.phase == Phase::Turn => self.complete(value.get("usage"))?,
            _ => {
                return Err(format!(
                    "unexpected codex event '{event}' at line {}",
                    self.line
                ))
            }
        }
        Ok(())
    }
    fn finish(
        &mut self,
        step_log: &Path,
        stderr_log: &Path,
    ) -> std::result::Result<Option<String>, String> {
        if self.phase != Phase::Completed {
            return Err("codex JSONL stream has no terminal turn.completed event".into());
        }
        if fs::symlink_metadata(&self.last_message).is_ok_and(|meta| !meta.is_file()) {
            return Err("codex last message must be a regular file".into());
        }
        self.display.last_text = fs::read_to_string(&self.last_message)
            .map_err(|e| format!("failed to read codex last message: {e}"))?;
        Ok(self.display.report(step_log, stderr_log))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent() -> AgentSpec {
        let mut agent =
            crate::parser::parse_program(r#"(dfl 1) (agent test) (run test "DFL task")"#)
                .unwrap()
                .agents
                .remove(0);
        agent.prompt = "DFL task".into();
        agent
    }

    #[test]
    fn validates_command_and_separates_pi_options() {
        for tokens in [
            vec![],
            vec![""],
            vec!["--yolo"],
            vec!["codex exec"],
            vec!["codex", "--json"],
            vec!["codex", "--yolo", "--yolo"],
        ] {
            assert!(CodexAdapter::new(tokens.into_iter().map(String::from).collect()).is_err());
        }
        let tokens = ["subcodex".to_owned(), "--yolo".to_owned()];
        let mut agent = agent();
        agent.tools = Some(vec!["ignored-tool".into()]);
        agent.exclude_tools = vec!["ignored-tool".into()];
        agent.pi_flags = vec!["--offline".into()];
        agent.vars.model = Some("model-a".into());
        agent.vars.thinking = Some("off".into());
        agent.instructions = Some("secret\n\"\\\u{7f}".into());
        agent.system_prompt = Some("secret system".into());
        let argv = codex_argv(&tokens, &agent).unwrap();
        assert!(argv.starts_with(
            "subcodex exec --json --ephemeral --skip-git-repo-check --yolo --model model-a"
        ));
        for private in ["secret", "DFL task", "ignored-tool", "--offline"] {
            assert!(!argv.contains(private));
        }
        let args = agent_args(&tokens, &agent, Some(Path::new("/tmp/a b"))).unwrap();
        for expected in [
            r#"model_reasoning_effort="none""#,
            r#"developer_instructions="secret\n\"\\\u007f""#,
            r#"model_instructions_file="/tmp/a b/system""#,
        ] {
            assert!(args.iter().any(|arg| arg == expected), "{args:?}");
        }
        agent.vars.thinking = Some("max".into());
        agent.mcp = Some(vec![]);
        assert!(codex_argv(&tokens, &agent).unwrap().contains("max"));
        agent.mcp = Some(vec!["docs".into()]);
        assert!(codex_argv(&tokens, &agent).is_ok());
        let inventory = parse_json_line(r#"[{"name":"docs","enabled":true},{"name":"other","enabled":true},{"name":"off","enabled":false}]"#).unwrap();
        assert_eq!(
            mcp_overrides(&inventory, &["docs".into()]).unwrap(),
            ["-c", "mcp_servers.other.enabled=false"]
        );
        assert!(mcp_overrides(&inventory, &["off".into()]).is_err());
        assert!(mcp_overrides(&inventory, &["unknown".into()]).is_err());
        agent.mcp = None;
        agent.codex_flags = vec!["--subagents".into()];
        for global in ["--subagents", "--no-subagents"] {
            assert!(dry_argv(&["codex".into(), global.into()], &agent).is_err());
        }
        let baseline = codex_argv(&tokens, &agent).unwrap();
        for skills in [vec![], vec!["skill:missing".into(), "missing/path".into()]] {
            agent.skills = Some(skills);
            let args = codex_argv(&tokens, &agent).unwrap();
            assert_ne!(args, baseline);
            assert!(args.contains("skills.include_instructions=false"));
        }
    }

    fn stream(path: &Path) -> CodexStream {
        let display =
            PiStreamSummary::new(1, "test", "test", "run", path, OutputFormat::Exec, false);
        CodexStream::new(display, path.join("last-message"))
    }
    const THREAD: &str = r#"{"type":"thread.started","thread_id":"id"}"#;
    const TURN: &str = r#"{"type":"turn.started"}"#;
    const END: &str = r#"{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":8,"output_tokens":3}}"#;
    #[test]
    fn warning_before_turn_and_failed_tool_are_not_fatal() {
        let temp = Scratch::create(&std::env::temp_dir()).unwrap();
        let mut s = stream(&temp.0);
        for line in [
            THREAD,
            r#"{"type":"item.completed","item":{"type":"error","severity":"warning"}}"#,
            TURN,
            r#"{"type":"item.started","item":{"id":"a","type":"command_execution","command":"false"}}"#,
            r#"{"type":"item.completed","item":{"id":"a","type":"command_execution","exit_code":1}}"#,
            r#"{"type":"item.completed","item":{"type":"agent_message","phase":"commentary","text":"progress"}}"#,
            r#"{"type":"item.completed","item":{"type":"agent_message","phase":"final_answer","text":"done"}}"#,
            END,
        ] {
            s.feed_line(line).unwrap();
        }
        let stats = s.stats();
        assert_eq!((stats.tools, stats.tool_errors, stats.turns), (1, 1, 1));
        assert_eq!(
            (
                stats.input_tokens,
                stats.cache_read_tokens,
                stats.output_tokens,
                stats.total_tokens
            ),
            (2, 8, 3, 13)
        );
        assert!(s
            .finish(&temp.0, &temp.0)
            .unwrap_err()
            .contains("failed to read codex last message"));
        temp.write("last-message", "").unwrap();
        assert_eq!(s.finish(&temp.0, &temp.0).unwrap(), None);
        assert!(s.feed_line(END).is_err());
    }
    #[test]
    fn last_message_wins_only_after_success_and_scratch_is_private_to_the_call() {
        let first = Scratch::create(&std::env::temp_dir()).unwrap();
        let second = Scratch::create(&std::env::temp_dir()).unwrap();
        assert_ne!(first.0, second.0);
        let output = first.write("last-message", "from file").unwrap();
        let mut s = stream(&first.0);
        s.feed_line(THREAD).unwrap();
        s.feed_line(TURN).unwrap();
        s.feed_line(
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"from stream"}}"#,
        )
        .unwrap();
        assert!(s.finish(&first.0, &first.0).is_err());
        s.feed_line(END).unwrap();
        assert_eq!(
            s.finish(&first.0, &first.0).unwrap().as_deref(),
            Some("from file")
        );
        drop(first);
        assert!(!output.exists());
        assert!(second.0.exists());
    }

    #[cfg(unix)]
    #[test]
    fn supervises_exec_with_prompt_on_stdin_and_cleans_up_on_failure() {
        use std::os::unix::fs::PermissionsExt;
        let root = Scratch::create(&std::env::temp_dir()).unwrap();
        let bin = root
            .write(
                "fake-codex",
                r#"#!/bin/sh
set -eu
[ "$CODEX_HOME" != "$PWD" ] && [ -f "$CODEX_HOME/config.toml" ] || exit 33
if [ "$*" = 'mcp list --json' ]; then
    [ "$EXIT_CODE" != discovery-timeout ] || exec sleep 5
    echo '[]'
    exit 0
fi
[ "$EXIT_CODE" != exec-timeout ] || exec sleep 5
[ "$1" = exec ] || exit 1
while [ "$1" != --output-last-message ]; do shift; done
[ "$3" = - ]
grep -q "You are DFL agent 'test'." || exit 2
printf '%s' 'file answer' > "$2"
printf '%s\n' '{"type":"thread.started"}' '{"type":"turn.started"}' '{"type":"error","message":"Reconnecting... 1/5"}' '{"type":"turn.completed"}'
exit "$EXIT_CODE"
"#,
            )
            .unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        let adapter = CodexAdapter::new(vec![bin.to_str().unwrap().into()]).unwrap();
        fs::create_dir(root.0.join("skills")).unwrap();
        std::os::unix::fs::symlink("missing", root.0.join("skills/stale")).unwrap();
        let dirs = RunDirs {
            workspace: root.0.clone(),
            run_dir: root.0.clone(),
            artifacts_dir: root.0.clone(),
            tmp_dir: root.0.join("tmp"),
        };
        fs::create_dir(&dirs.tmp_dir).unwrap();
        let log = root.write("events", "").unwrap();
        let err = root.write("stderr", "").unwrap();
        let run = |code: &str| {
            let result = adapter.run_agent(
                1,
                &agent(),
                &[],
                &[],
                &root.0,
                &dirs,
                &[
                    ("EXIT_CODE".into(), code.into()),
                    ("CODEX_HOME".into(), root.0.display().to_string()),
                ],
                &log,
                &err,
                "run",
                OutputFormat::Exec,
                false,
                Duration::from_secs(if code.ends_with("-timeout") { 1 } else { 5 }),
                &mut PiStats::default(),
                None,
            );
            assert_eq!(fs::read_dir(&dirs.tmp_dir).unwrap().count(), 0);
            result
        };
        assert_eq!(run("0").unwrap().as_deref(), Some("file answer"));
        assert!(run("7").unwrap_err().to_string().contains("7"));
        assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 4);
        for stage in ["discovery-timeout", "exec-timeout"] {
            assert_eq!(
                run(stage).unwrap_err().message,
                "agent 'test' timed out after 1s"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn cancelled_discovery_reaps_child_and_prevents_exec() {
        use std::os::unix::fs::PermissionsExt;
        // The cancellation flag is process-wide and cannot be reset.
        const CHILD: &str = "DFL_TEST_CODEX_CANCEL_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = Command::new(std::env::current_exe().unwrap())
                .arg("cancelled_discovery_reaps_child_and_prevents_exec")
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        cancel::install();
        let root = Scratch::create(&std::env::temp_dir()).unwrap();
        let bin = root
            .write(
                "fake-codex",
                "#!/bin/sh\necho $$ > pid\nkill -TERM $PPID\nexec sleep 5\n",
            )
            .unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        let deadline = AgentDeadline::new("test", Duration::from_secs(3));
        let error = list_mcp(Command::new(&bin), &root.0, &root.0, &deadline).unwrap_err();
        assert!(error.is_interrupted(), "{error}");
        let pid = fs::read_to_string(root.0.join("pid")).unwrap();
        assert!(!cancel::process_alive(pid.trim().parse().unwrap()));
        let error = execute(
            Command::new(root.0.join("nonexistent")),
            "codex",
            &mut stream(&root.0),
            &root.0,
            &[],
            &root.write("log", "").unwrap(),
            &root.write("stderr", "").unwrap(),
            &crate::interp::PinnedDir::for_file(&root.0.join("log"), "log").unwrap(),
            &deadline,
            &mut PiStats::default(),
            None,
        )
        .unwrap_err();
        assert!(error.is_interrupted(), "{error}");
    }

    #[test]
    fn rejects_failures_and_malformed_streams() {
        let root = Path::new(".");
        assert!(stream(root).feed_line(TURN).is_err());
        for line in [
            "{",
            "[]",
            THREAD,
            TURN,
            r#"{"type":"turn.failed","error":{"message":"failed"}}"#,
            r#"{"type":"error","message":"failed"}"#,
            r#"{"type":"item.completed","item":{"type":"error","severity":"error"}}"#,
            r#"{"type":"item.completed","item":{"type":"agent_message"}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":1,"cached_input_tokens":3,"output_tokens":0}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":18446744073709551615,"output_tokens":1}}"#,
        ] {
            let mut s = stream(root);
            s.feed_line(THREAD).unwrap();
            s.feed_line(TURN).unwrap();
            s.feed_line(r#"{"type":"error","message":"Reconnecting... 1/5"}"#)
                .unwrap();
            assert!(s.finish(root, root).is_err());
            assert!(s.feed_line(line).is_err(), "{line}");
            assert_eq!(s.stats(), &PiStats::default(), "{line}");
        }
    }
}
