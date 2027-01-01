//! Agent runner implementations for the CLI.

use std::collections::BTreeMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, Write};
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::adapters::codex::{dry_argv, CodexAdapter};
use crate::adapters::pi::{agent_flags, format_pi_argv, PiAdapter, PiStats};
use crate::adapters::{step_command, step_command_path};
use crate::ast::{AgentPath, AgentSpec};
use crate::cancel;
use crate::config;
use crate::error::{Error, Result};
use crate::interp::{
    new_run_id, resolve_agent_path, AgentRunner, BashRequest, PinnedDir, RunDirs, ScriptRequest,
};
use crate::json::{parse_json_line, Json};
use crate::progress;
use crate::report::{
    self, json_optional_list, json_optional_string, json_string, json_string_array, OutputFormat,
};

fn activity_profile(agent: &AgentSpec) -> Option<String> {
    match (&agent.resolved_profile, &agent.vars.thinking) {
        (Some(profile), Some(thinking)) => Some(format!("{profile} · {thinking}")),
        (profile, thinking) => profile.as_ref().or(thinking.as_ref()).cloned(),
    }
}

pub struct DryRunRunner {
    pub pi_tokens: Option<Vec<String>>,
    codex_tokens: Option<Vec<String>>,
    isolated: bool,
    next_step: AtomicUsize,
    output_format: OutputFormat,
    verbose: bool,
    bash_timeout: Duration,
}

impl Default for DryRunRunner {
    fn default() -> Self {
        Self::new(None)
    }
}

impl DryRunRunner {
    pub fn codex(tokens: Vec<String>) -> Self {
        Self {
            codex_tokens: Some(tokens),
            ..Self::default()
        }
    }

    pub fn new(pi_tokens: Option<Vec<String>>) -> Self {
        Self {
            pi_tokens,
            codex_tokens: None,
            isolated: false,
            next_step: AtomicUsize::new(0),
            output_format: OutputFormat::Text,
            verbose: false,
            bash_timeout: config::DEFAULT_BASH_TIMEOUT,
        }
    }

    pub fn with_isolation(mut self, isolated: bool) -> Self {
        self.isolated = isolated;
        self
    }

    pub fn with_output_format(mut self, format: OutputFormat) -> Self {
        self.output_format = format;
        self
    }

    pub fn with_verbose(mut self, verbose: bool) -> Self {
        self.verbose = verbose;
        self
    }

    pub fn with_bash_timeout(mut self, timeout: Duration) -> Self {
        self.bash_timeout = timeout;
        self
    }
}

fn push_dry_run_text(
    lines: &mut Vec<String>,
    indent: &str,
    label: &str,
    value: &str,
    verbose: bool,
) {
    if !verbose || !value.contains('\n') {
        lines.push(format!(
            "{indent}  {}{}",
            report::dim(label),
            value.lines().next().unwrap_or("")
        ));
    } else {
        lines.push(format!("{indent}  {}", report::dim(label.trim_end())));
        for line in value.lines() {
            lines.push(format!("{indent}    {line}"));
        }
    }
}

impl AgentRunner for DryRunRunner {
    fn uses_codex(&self) -> bool {
        self.codex_tokens.is_some()
    }

    fn is_dry_run(&self) -> bool {
        true
    }

    fn simulated_isolation(&self) -> bool {
        self.isolated
    }

    fn output_format(&self) -> OutputFormat {
        self.output_format
    }

    fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<Option<String>> {
        self.run_with_name(agent, workspace, &agent.name)
    }

    fn run_with_name(
        &self,
        agent: &AgentSpec,
        workspace: &Path,
        name: &str,
    ) -> Result<Option<String>> {
        let label = report::agent_label(name, &agent.name);
        if agent.retries > 0 && self.pi_tokens.is_none() && self.codex_tokens.is_none() {
            return Err(unsupported_retries(agent));
        }
        let flags = match &self.pi_tokens {
            Some(tokens) => Some((tokens, agent_flags(tokens, agent)?)),
            None => None,
        };
        let codex_args = self
            .codex_tokens
            .as_deref()
            .map(|tokens| dry_argv(tokens, agent))
            .transpose()?;
        let step = self.next_step.fetch_add(1, Ordering::SeqCst) + 1;
        let indent = report::line_indent();
        let mut lines = Vec::new();
        lines.push(format!(
            "{indent}{} {}  step {step}  {}  {} {}",
            report::cyan(report::marker_step_start()),
            report::bold("dry-run"),
            report::bold_cyan(&label),
            report::dim("workspace"),
            report::dim(&workspace.display().to_string())
        ));
        if let Some((tokens, flags)) = &flags {
            lines.push(format!(
                "{indent}  {} {} -- <prompt>",
                report::dim("pi argv:"),
                format_pi_argv(&tokens[0], flags, self.verbose)
            ));
        } else if let Some(args) = &codex_args {
            let argv = format_pi_argv(&args[0], &args[1..], self.verbose);
            lines.push(format!("{indent}  {} {argv}", report::dim("codex argv:")));
        }
        if agent.retries > 0 {
            lines.push(format!(
                "{indent}  {} {}",
                report::dim("retries:"),
                agent.retries
            ));
        }
        if !agent.reads.is_empty() {
            lines.push(format!(
                "{indent}  {} {}",
                report::dim("reads: "),
                agent
                    .reads
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if let Some(system_prompt) = &agent.system_prompt {
            push_dry_run_text(
                &mut lines,
                &indent,
                "system prompt: ",
                system_prompt,
                self.verbose,
            );
        }
        if let Some(instructions) = &agent.instructions {
            push_dry_run_text(
                &mut lines,
                &indent,
                "instructions: ",
                instructions,
                self.verbose,
            );
        }
        if let Some(model) = &agent.vars.model {
            lines.push(format!("{indent}  {} {model}", report::dim("model:")));
        }
        if let Some(thinking) = &agent.vars.thinking {
            lines.push(format!("{indent}  {} {thinking}", report::dim("thinking:")));
        }
        if !agent.writes.is_empty() {
            lines.push(format!(
                "{indent}  {} {}",
                report::dim("writes:"),
                agent
                    .writes
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let ignored = if self.uses_codex() {
            " (ignored by Codex)"
        } else {
            ""
        };
        if let Some(tools) = &agent.tools {
            if tools.is_empty() {
                lines.push(format!(
                    "{indent}  {} (none){ignored}",
                    report::dim("tools: ")
                ));
            } else {
                lines.push(format!(
                    "{indent}  {} {}{ignored}",
                    report::dim("tools: "),
                    tools.join(", ")
                ));
            }
        }
        if !agent.exclude_tools.is_empty() {
            lines.push(format!(
                "{indent}  {} {}{ignored}",
                report::dim("exclude tools:"),
                agent.exclude_tools.join(", ")
            ));
        }
        if let Some(mcp) = &agent.mcp {
            if mcp.is_empty() {
                lines.push(format!("{indent}  {} (none)", report::dim("mcp:   ")));
            } else {
                lines.push(format!(
                    "{indent}  {} {}",
                    report::dim("mcp:   "),
                    mcp.join(", ")
                ));
            }
        }
        let skills = agent
            .skills
            .as_ref()
            .map(|_| agent.resolved_skills.as_slice());
        if let Some(entries) = skills {
            let list = if entries.is_empty() {
                "(none)".to_owned()
            } else {
                entries.join(", ")
            };
            lines.push(format!("{indent}  {} {list}", report::dim("skills:")));
        }
        if !agent.pi_flags.is_empty() {
            lines.push(format!(
                "{indent}  {} {}{ignored}",
                report::dim("pi flags:"),
                agent.pi_flags.join(" ")
            ));
        }
        // Include adapter flags here too: --yolo is now a thread option and
        // would otherwise be invisible in the dry-run command preview.
        let codex_flags = self.codex_tokens.as_deref().map_or_else(
            || agent.codex_flags.clone(),
            |tokens| [&tokens[1..], &agent.codex_flags].concat(),
        );
        if !codex_flags.is_empty() {
            let ignored = if self.uses_codex() { "" } else { " (ignored)" };
            lines.push(format!(
                "{indent}  {} {}{ignored}",
                report::dim("codex flags:"),
                codex_flags.join(" ")
            ));
        }
        push_dry_run_text(&mut lines, &indent, "prompt: ", &agent.prompt, self.verbose);
        let text = lines.join("\n");
        report::emit_block(self.output_format, &text, || {
            let argv: Option<Vec<String>> = flags
                .as_ref()
                .map(|(tokens, flags)| {
                    let mut argv = Vec::with_capacity(flags.len() + 1);
                    argv.push(tokens[0].clone());
                    argv.extend(flags.iter().cloned());
                    argv
                })
                .or(codex_args);
            let reads: Vec<String> = agent.reads.iter().map(ToString::to_string).collect();
            let writes: Vec<String> = agent.writes.iter().map(ToString::to_string).collect();
            format!(
                "{{\"type\":\"dry_run\",\"step\":{step},\"step_id\":{},\"retries\":{},\"agent\":{},\"name\":{},\"workspace\":{},\"argv\":{},\"reads\":{},\"writes\":{},\"system_prompt\":{},\"instructions\":{},\"model\":{},\"thinking\":{},\"tools\":{},\"exclude_tools\":{},\"mcp\":{},\"skills\":{},\"pi_flags\":{},\"codex_flags\":{},\"prompt\":{}}}",
                json_string(&agent.step_id),
                agent.retries,
                json_string(&agent.name),
                json_string(name),
                json_string(&workspace.display().to_string()),
                json_optional_list(argv.as_deref()),
                json_string_array(&reads),
                json_string_array(&writes),
                json_optional_string(agent.system_prompt.as_deref()),
                json_optional_string(agent.instructions.as_deref()),
                json_optional_string(agent.vars.model.as_deref()),
                json_optional_string(agent.vars.thinking.as_deref()),
                json_optional_list(agent.tools.as_deref()),
                json_string_array(&agent.exclude_tools),
                json_optional_list(agent.mcp.as_deref()),
                json_optional_list(skills),
                json_string_array(&agent.pi_flags),
                json_string_array(&codex_flags),
                json_string(&agent.prompt),
            )
        });
        Ok(None)
    }

    fn bash_timeout(&self) -> Duration {
        self.bash_timeout
    }

    fn run_bash(&self, bash: &BashRequest<'_>) -> Result<Option<Vec<u8>>> {
        let step = self.next_step.fetch_add(1, Ordering::SeqCst) + 1;
        let indent = report::line_indent();
        let mut lines = Vec::new();
        let label = match bash.name {
            Some(name) => format!("shell {name}"),
            None => "shell".to_string(),
        };
        lines.push(format!(
            "{indent}{} {}  step {step}  {}  {} {}",
            report::cyan(report::marker_step_start()),
            report::bold("dry-run"),
            report::bold_cyan(&label),
            report::dim("workspace"),
            report::dim(&bash.workspace.display().to_string())
        ));
        lines.push(format!(
            "{indent}  {} {}",
            report::dim("timeout:"),
            config::format_timeout(bash.timeout)
        ));
        if !bash.env.is_empty() {
            let env_text = bash
                .env
                .iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>()
                .join(", ");
            push_dry_run_text(&mut lines, &indent, "env: ", &env_text, self.verbose);
        }
        push_dry_run_text(&mut lines, &indent, "command: ", bash.command, self.verbose);
        let text = lines.join("\n");
        report::emit_block(self.output_format, &text, || {
            let env_items: Vec<String> = bash
                .env
                .iter()
                .map(|(name, value)| format!("[{},{}]", json_string(name), json_string(value)))
                .collect();
            format!(
                "{{\"type\":\"dry_run_shell\",\"step\":{step},\"step_id\":{},\"name\":{},\"workspace\":{},\"timeout_secs\":{},\"env\":[{}],\"command\":{}}}",
                json_string(&bash.step_id),
                json_optional_string(bash.name),
                json_string(&bash.workspace.display().to_string()),
                bash.timeout.as_secs(),
                env_items.join(","),
                json_string(bash.command),
            )
        });
        Ok(None)
    }

    fn run_script(&self, script: &ScriptRequest<'_>) -> Result<Option<Vec<u8>>> {
        let step = self.next_step.fetch_add(1, Ordering::SeqCst) + 1;
        let indent = report::line_indent();
        let mut lines = Vec::new();
        let label = match script.name {
            Some(name) => format!("script {name}"),
            None => "script".to_string(),
        };
        lines.push(format!(
            "{indent}{} {}  step {step}  {}  {} {}",
            report::cyan(report::marker_step_start()),
            report::bold("dry-run"),
            report::bold_cyan(&label),
            report::dim("workspace"),
            report::dim(&script.workspace.display().to_string())
        ));
        lines.push(format!(
            "{indent}  {} {}",
            report::dim("timeout:"),
            config::format_timeout(script.timeout)
        ));
        if let Some(interpreter) = script.interpreter {
            push_dry_run_text(
                &mut lines,
                &indent,
                "interpreter: ",
                interpreter,
                self.verbose,
            );
        }
        if !script.args.is_empty() {
            let args_text = script.args.join(", ");
            push_dry_run_text(&mut lines, &indent, "args: ", &args_text, self.verbose);
        }
        if !script.env.is_empty() {
            let env_text = script
                .env
                .iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>()
                .join(", ");
            push_dry_run_text(&mut lines, &indent, "env: ", &env_text, self.verbose);
        }
        push_dry_run_text(
            &mut lines,
            &indent,
            "script: ",
            &script.script.display().to_string(),
            self.verbose,
        );
        let text = lines.join("\n");
        report::emit_block(self.output_format, &text, || {
            let env_items: Vec<String> = script
                .env
                .iter()
                .map(|(name, value)| format!("[{},{}]", json_string(name), json_string(value)))
                .collect();
            let args: Vec<String> = script.args.iter().map(|arg| json_string(arg)).collect();
            format!(
                "{{\"type\":\"dry_run_script\",\"step\":{step},\"step_id\":{},\"name\":{},\"workspace\":{},\"timeout_secs\":{},\"interpreter\":{},\"script\":{},\"args\":[{}],\"env\":[{}]}}",
                json_string(&script.step_id),
                json_optional_string(script.name),
                json_string(&script.workspace.display().to_string()),
                script.timeout.as_secs(),
                json_optional_string(script.interpreter),
                json_string(&script.script.display().to_string()),
                args.join(","),
                env_items.join(","),
            )
        });
        Ok(None)
    }
}

/// Runs agents as external processes via `sh -c`.
///
/// This is not a sandbox: isolation (container, separate user, limits)
/// remains the responsibility of the command and environment.
///
/// Each step is recorded in the run log directory: by default
/// `<workspace>/.dfl/runs/<run_id>/logs/`, or `<log-dir>/<run_id>/` when a
/// log-dir override is configured. The full path to the step JSONL file is
/// passed as `DFL_STEP_LOG` for external commands; built-in adapters write
/// their JSONL streams there directly.
enum RunnerCommand {
    Shell(String),
    Pi(PiAdapter),
    Codex(CodexAdapter),
}

/// Completed attempts in this CLI invocation, not earlier runs or resumes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExitStats {
    pub elapsed: Duration,
    pub steps: usize,
    pub steps_ok: usize,
    pub steps_failed: usize,
    pub pi_stats: PiStats,
    pub usage_overflow: bool,
    pub agents: Vec<AgentExitStats>,
    pub logs: Option<PathBuf>,
    pub run_dir: Option<PathBuf>,
    pub workspace: Option<PathBuf>,
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentExitStats {
    pub name: String,
    pub first_step: usize,
    pub calls: usize,
    pub duration: Duration,
    pub tokens: Option<u64>,
    pub cost: Option<f64>,
}

impl AgentExitStats {
    fn record(&mut self, step: usize, duration: Duration, stats: Option<&PiStats>) {
        // Parallel calls may finish in reverse order.
        if self.calls == 0 || step < self.first_step {
            self.first_step = step;
        }
        self.calls += 1;
        self.duration += duration;
        if let Some(stats) = stats {
            // PiStats has no token reporting flag; an empty stream also totals zero.
            if stats.total_tokens > 0 {
                *self.tokens.get_or_insert(0) += stats.total_tokens;
            }
            if stats.cost_reported {
                *self.cost.get_or_insert(0.0) += stats.cost_total;
            }
        }
    }
}

#[derive(Default)]
struct RunnerState {
    run_dirs: Option<RunDirs>,
    base_workspace: Option<PathBuf>,
    resumable: bool,
    gate_status: Option<&'static str>,
    next_step: usize,
    resumed_steps: BTreeMap<String, usize>,
    next_log_step: usize,
    attempt_counter: Option<fs::File>,
    steps_run: usize,
    steps_ok: usize,
    pi_steps: usize,
    pi_stats: PiStats,
    live_stats: BTreeMap<usize, PiStats>,
    log_dir: Option<PinnedDir>,
    started: Option<Instant>,
    elapsed: Option<Duration>,
    agents: BTreeMap<String, AgentExitStats>,
    logs: Option<PathBuf>,
    workspace: Option<PathBuf>,
    branch: Option<String>,
}

struct CommandStdout {
    path: PathBuf,
    file: fs::File,
}

impl CommandStdout {
    fn check(&self, dir: &PinnedDir) -> Result<()> {
        let current = dir.check_file(&self.path)?;
        let original = self.file.metadata().map_err(|err| {
            Error::runtime(
                format!(
                    "failed to inspect stdout log '{}': {err}",
                    self.path.display()
                ),
                None,
            )
        })?;
        if (current.dev(), current.ino()) != (original.dev(), original.ino()) {
            return Err(Error::runtime(
                format!("stdout log '{}' was replaced", self.path.display()),
                None,
            ));
        }
        Ok(())
    }

    fn writer(&self, dir: &PinnedDir) -> Result<Stdio> {
        self.check(dir)?;
        self.file.try_clone().map(Stdio::from).map_err(|err| {
            Error::runtime(
                format!(
                    "failed to clone stdout log '{}': {err}",
                    self.path.display()
                ),
                None,
            )
        })
    }

    fn capture(&mut self, dir: &PinnedDir, what: &str) -> Result<Vec<u8>> {
        // The child's descriptor shares the offset of the original attempt file.
        let mut bytes = Vec::new();
        self.file
            .rewind()
            .and_then(|()| self.file.read_to_end(&mut bytes))
            .map_err(|err| {
                Error::runtime(
                    format!(
                        "{what}: failed to read stdout log '{}': {err}",
                        self.path.display()
                    ),
                    None,
                )
            })?;
        self.check(dir)?;
        std::str::from_utf8(&bytes)
            .map_err(|_| Error::runtime(format!("{what}: stdout is not valid UTF-8"), None))?;
        Ok(bytes)
    }
}

pub struct SubprocessRunner {
    command: Option<RunnerCommand>,
    pub log_dir: Option<PathBuf>,
    log_base: Option<PathBuf>,
    run_id: String,
    resume: bool,
    output_format: OutputFormat,
    verbose: bool,
    agent_timeout: Duration,
    bash_timeout: Duration,
    state: Mutex<RunnerState>,
    write_lock: Mutex<()>,
}

impl SubprocessRunner {
    pub fn new(command: Option<String>, log_dir: Option<PathBuf>) -> Self {
        Self {
            command: command.map(RunnerCommand::Shell),
            log_dir,
            log_base: None,
            run_id: new_run_id(),
            resume: false,
            output_format: OutputFormat::Text,
            verbose: false,
            agent_timeout: config::DEFAULT_AGENT_TIMEOUT,
            bash_timeout: config::DEFAULT_BASH_TIMEOUT,
            state: Mutex::new(RunnerState::default()),
            write_lock: Mutex::new(()),
        }
    }

    pub fn pi(tokens: Vec<String>, log_dir: Option<PathBuf>) -> Result<Self> {
        Ok(Self {
            command: Some(RunnerCommand::Pi(PiAdapter::new(tokens)?)),
            ..Self::new(None, log_dir)
        })
    }

    pub fn codex(tokens: Vec<String>, log_dir: Option<PathBuf>) -> Result<Self> {
        Ok(Self {
            command: Some(RunnerCommand::Codex(CodexAdapter::new(tokens)?)),
            ..Self::new(None, log_dir)
        })
    }

    /// Confines the log root (and its per-run subdirectory) to `base`.
    pub fn confine_log_to(mut self, base: PathBuf) -> Self {
        self.log_base = Some(base);
        self
    }

    /// Reuses an existing run directory and appends to its logs.
    pub fn for_resume(mut self, run_id: impl Into<String>) -> Self {
        self.run_id = run_id.into();
        self.resume = true;
        self
    }

    /// Selects the console output format (text by default).
    pub fn with_output_format(mut self, format: OutputFormat) -> Self {
        self.output_format = format;
        self
    }

    /// Disables console truncation of tool output, stderr tails, and dry-run text.
    pub fn with_verbose(mut self, verbose: bool) -> Self {
        self.verbose = verbose;
        self
    }

    /// Sets the wall-clock timeout for each agent invocation.
    pub fn with_agent_timeout(mut self, timeout: Duration) -> Self {
        self.agent_timeout = timeout;
        self
    }

    /// Sets the wall-clock timeout for each shell or script statement.
    pub fn with_bash_timeout(mut self, timeout: Duration) -> Self {
        self.bash_timeout = timeout;
        self
    }

    fn step_activity(&self, step: usize, label: &str) -> Option<Box<dyn std::any::Any>> {
        // Verbose interactive runs have no dashboard but still report activity.
        (self.output_format.is_text() && (progress::active() || self.verbose))
            .then(|| progress::register_activity(step, label, None))
    }

    /// This invocation's gate outcome, independent of any later journal updates.
    pub fn gate_status(&self) -> Option<&'static str> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .gate_status
    }

    /// Snapshot of this invocation, in first-step order, including failed attempts.
    pub fn exit_stats(&self) -> ExitStats {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut agents: Vec<_> = state.agents.values().cloned().collect();
        agents.sort_by_key(|agent| agent.first_step);
        ExitStats {
            elapsed: state
                .elapsed
                .or_else(|| state.started.map(|at| at.elapsed()))
                .unwrap_or_default(),
            steps: state.steps_run,
            steps_ok: state.steps_ok,
            steps_failed: state.steps_run.saturating_sub(state.steps_ok),
            pi_stats: state.pi_stats.clone(),
            usage_overflow: false,
            agents,
            logs: state.logs.clone(),
            run_dir: state.run_dirs.as_ref().map(|dirs| dirs.run_dir.clone()),
            workspace: state.workspace.clone(),
            branch: state.branch.clone(),
        }
    }

    fn configured_command(&self) -> Result<&RunnerCommand> {
        self.command.as_ref().ok_or_else(|| {
            Error::runtime(
                "agent adapter or command is not configured: set :adapter or :agent-command in init.dfl, --adapter/--agent-command, DFL_ADAPTER, or DFL_AGENT_CMD",
                None,
            )
        })
    }

    fn stderr_log_path(step_log: &Path) -> PathBuf {
        let step_text = step_log.to_string_lossy();
        let base = step_text.strip_suffix(".jsonl").unwrap_or(&step_text);
        PathBuf::from(format!("{base}.stderr.log"))
    }

    fn run_dir(&self) -> Result<PathBuf> {
        if let Some(log_dir) = &self.log_dir {
            let dir = log_dir.join(&self.run_id);
            if let Some(base) = &self.log_base {
                return crate::interp::ensure_confined_path(base, &dir, None, "log directory");
            }
            return Ok(dir);
        }
        let dirs = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.run_dirs.clone()
        }
        .ok_or_else(|| {
            Error::runtime(
                "run directories are not configured for the agent runner",
                None,
            )
        })?;
        crate::interp::resolve_in_workspace(&dirs.run_dir, "logs", None)
    }

    fn status_usage_from(state: &RunnerState) -> report::StatusUsage {
        let mut stats = state.pi_stats.clone();
        for live in state.live_stats.values() {
            if stats.merge(live).is_err() {
                // Show only committed totals until completion determines which attempt fails.
                stats = state.pi_stats.clone();
                break;
            }
        }
        report::StatusUsage {
            input_tokens: stats.input_tokens,
            output_tokens: stats.output_tokens,
            cache_read_tokens: stats.cache_read_tokens,
            total_tokens: stats.total_tokens,
            cost_total: stats.cost_total,
            cost_reported: stats.cost_reported,
        }
    }

    fn prepare_run(&self) -> Result<()> {
        if self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .log_dir
            .is_some()
        {
            return Ok(());
        }
        let dir = self.run_dir()?;
        fs::create_dir_all(&dir).map_err(|err| {
            Error::runtime(
                format!("failed to create log directory '{}': {err}", dir.display()),
                None,
            )
        })?;
        if let (Some(root), None) = (&self.log_dir, &self.log_base) {
            // An external root is allowed, but the per-run directory belongs to it.
            crate::interp::ensure_confined_path(root, &dir, None, "log directory")?;
        }
        let run_log = dir.join("run.jsonl");
        let (event_type, line) = if self.resume {
            (
                "run_resume",
                format!(
                    "{{\"type\":\"run_resume\",\"ts\":{},\"run_id\":{},\"pid\":{},\"log_dir\":{}}}",
                    unix_millis(),
                    json_string(&self.run_id),
                    std::process::id(),
                    json_string(&dir.display().to_string())
                ),
            )
        } else {
            (
                "run_start",
                format!(
                    "{{\"type\":\"run_start\",\"ts\":{},\"run_id\":{},\"pid\":{},\"log_dir\":{}}}",
                    unix_millis(),
                    json_string(&self.run_id),
                    std::process::id(),
                    json_string(&dir.display().to_string())
                ),
            )
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.log_dir.is_some() {
            return Ok(());
        }
        let log_dir = PinnedDir::for_file(&run_log, "log")?;
        if self.resume {
            state.next_log_step = Self::max_existing_step(&dir);
        }
        let mut file = if self.resume
            && !matches!(fs::symlink_metadata(&run_log), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        {
            let (file, content) = Self::recover_run_log(&log_dir, &run_log)?;
            self.restore_steps(&content, &mut state);
            file
        } else {
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&run_log)
                .map_err(|err| {
                    Error::runtime(
                        format!("failed to create log '{}': {err}", run_log.display()),
                        None,
                    )
                })?
        };
        if state.resumable {
            let dirs = state.run_dirs.as_ref().expect("configure_run before start");
            // Keep the high-water mark with the run, independent of log retention.
            // One byte per attempt lets us extend the file without rewriting a
            // counter in place or leaving a torn numeric record on interruption.
            let path = dirs.run_dir.join(".log-attempts");
            let counter = match OpenOptions::new().create_new(true).write(true).open(&path) {
                Ok(file) => file,
                Err(err) if self.resume && err.kind() == std::io::ErrorKind::AlreadyExists => {
                    Self::open_append(&PinnedDir::for_file(&path, "attempt counter")?, &path)?
                }
                Err(err) => {
                    return Err(Error::runtime(
                        format!(
                            "failed to create attempt counter '{}': {err}",
                            path.display()
                        ),
                        None,
                    ))
                }
            };
            let len = counter
                .metadata()
                .map_err(|err| {
                    Error::runtime(format!("failed to read attempt counter: {err}"), None)
                })?
                .len();
            state.next_log_step = state
                .next_log_step
                .max(usize::try_from(len).unwrap_or(usize::MAX));
            state.attempt_counter = Some(counter);
        }
        writeln!(file, "{line}").map_err(|err| {
            Error::runtime(
                format!("failed to write log '{}': {err}", run_log.display()),
                None,
            )
        })?;
        let started = state.started.unwrap_or_else(Instant::now);
        let initial_usage = Self::status_usage_from(&state);
        let run_dirs = state.run_dirs.clone();
        state.logs = Some(dir.clone());
        state.log_dir = Some(log_dir);
        drop(state);
        let title = if self.resume { "resume" } else { "run" };
        let text = format!(
            "{} {}\n  {}  {}",
            report::bold_cyan(title),
            self.run_id,
            report::dim("logs"),
            report::dim(&dir.display().to_string())
        );
        report::emit_line(self.output_format, &text, || {
            let artifacts = run_dirs
                .as_ref()
                .map(|dirs| json_string(&dirs.artifacts_dir.display().to_string()))
                .unwrap_or_else(|| "null".to_string());
            let workspace = run_dirs
                .as_ref()
                .map(|dirs| json_string(&dirs.workspace.display().to_string()))
                .unwrap_or_else(|| "null".to_string());
            format!(
                "{{\"type\":\"{event_type}\",\"run_id\":{},\"logs\":{},\"artifacts\":{},\"workspace\":{}}}",
                json_string(&self.run_id),
                json_string(&dir.display().to_string()),
                artifacts,
                workspace,
            )
        });
        if self.output_format.is_text() {
            let workspace = run_dirs
                .as_ref()
                .map(|dirs| shorten_workspace(&dirs.workspace))
                .unwrap_or_default();
            let branch = run_dirs
                .as_ref()
                .and_then(|dirs| git_branch(&dirs.workspace))
                .map(|branch| shorten_branch(&branch));
            progress::set_status_footer(workspace, branch, started, initial_usage);
        }
        Ok(())
    }

    fn log_number(name: &str) -> Option<usize> {
        let prefix = name.split('-').next()?;
        if prefix.len() < 3 || !prefix.bytes().all(|ch| ch.is_ascii_digit()) {
            return None;
        }
        prefix.parse().ok()
    }

    fn max_existing_step(dir: &Path) -> usize {
        let Ok(entries) = fs::read_dir(dir) else {
            return 0;
        };
        entries
            .flatten()
            .filter_map(|entry| Self::log_number(&entry.file_name().to_string_lossy()))
            .max()
            .unwrap_or(0)
    }

    fn recover_run_log(dir: &PinnedDir, path: &Path) -> Result<(fs::File, Vec<u8>)> {
        let io_error = |err| {
            Error::runtime(
                format!("failed to recover log '{}': {err}", path.display()),
                None,
            )
        };
        let checked = dir.check_file(path)?;
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .open(path)
            .map_err(io_error)?;
        let opened = file.metadata().map_err(io_error)?;
        if (opened.dev(), opened.ino()) != (checked.dev(), checked.ino()) {
            return Err(Error::runtime(
                format!("log '{}' was replaced", path.display()),
                None,
            ));
        }

        // Find the last boundary in bytes: a torn write can split a UTF-8 character.
        let mut content = Vec::new();
        file.rewind().map_err(io_error)?;
        file.read_to_end(&mut content).map_err(io_error)?;
        let start = content
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        if start < content.len() {
            let tail = std::str::from_utf8(&content[start..])
                .ok()
                .and_then(parse_json_line);
            if matches!(tail, Some(Json::Object(_))) {
                file.write_all(b"\n").map_err(io_error)?;
            } else {
                file.set_len(start as u64).map_err(io_error)?;
                content.truncate(start);
            }
        }
        Ok((file, content))
    }

    fn restore_steps(&self, content: &[u8], state: &mut RunnerState) {
        let events = content
            .split(|&b| b == b'\n')
            .filter_map(|line| std::str::from_utf8(line).ok().and_then(parse_json_line));
        // The interpreter skips journaled leaves (including caught failures).
        // Only unfinished addresses will request their numbers again. A process
        // end alone says nothing about the subsequent output checks.
        for event in events.clone() {
            if event.get("type").and_then(Json::as_str) != Some("step_start")
                || event.get("run_id").and_then(Json::as_str) != Some(self.run_id.as_str())
            {
                continue;
            }
            // Runs predating the counter can have missing per-attempt logs.
            if let Some(number) = event
                .get("step_log")
                .and_then(Json::as_str)
                .and_then(|path| Path::new(path).file_name()?.to_str())
                .and_then(Self::log_number)
            {
                state.next_log_step = state.next_log_step.max(number);
            }
            let Some(addr) = event.get("step_addr").and_then(Json::as_str) else {
                continue;
            };
            let Some(step) = event
                .get("step")
                .and_then(Json::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n > 0)
            else {
                continue;
            };
            state.next_step = state.next_step.max(step);
            state.resumed_steps.insert(addr.to_owned(), step);
        }
        if state.resumed_steps.is_empty() {
            state.next_step = Self::legacy_step_count(events);
        }
    }

    // Older logs have no execution addresses. Preserve their previous fallback.
    fn legacy_step_count(events: impl Iterator<Item = Json>) -> usize {
        let mut completed = 0usize;
        let mut pending_failed = 0usize;
        for event in events {
            let Some(kind) = event.get("type").and_then(Json::as_str) else {
                continue;
            };
            match kind {
                "run_start" | "run_resume" => pending_failed = 0,
                "step_start" => {
                    completed += pending_failed;
                    pending_failed = 0;
                }
                "step_end" => {
                    if event.get("ok").and_then(Json::as_bool) == Some(true) {
                        completed += 1;
                    } else {
                        pending_failed += 1;
                    }
                }
                _ => {}
            }
        }
        completed
    }

    fn step_numbers(&self, addr: &str) -> Result<(usize, usize)> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let step = match state.resumed_steps.remove(addr) {
            Some(step) => step,
            None => {
                state.next_step = state
                    .next_step
                    .checked_add(1)
                    .ok_or_else(|| Error::runtime("logical step number overflow", None))?;
                state.next_step
            }
        };
        state.next_log_step = state
            .next_log_step
            .checked_add(1)
            .ok_or_else(|| Error::runtime("attempt log number overflow", None))?;
        // Reserve the path before creating either log or launching a subprocess.
        if let Some(counter) = &state.attempt_counter {
            counter
                .set_len(state.next_log_step as u64)
                .and_then(|()| counter.sync_data())
                .map_err(|err| {
                    Error::runtime(format!("failed to reserve attempt log: {err}"), None)
                })?;
        }
        Ok((step, state.next_log_step))
    }

    fn prepare_step(&self, addr: &str) -> Result<(usize, PathBuf, PathBuf)> {
        self.prepare_run()?;
        let dir = self.run_dir()?;
        let (step, log_step) = self.step_numbers(addr)?;
        let step_log = dir.join(format!("{log_step:03}-agent.jsonl"));
        self.create_step_logs(&step_log)?;
        Ok((step, dir.join("run.jsonl"), step_log))
    }

    fn prepare_command_step(
        &self,
        addr: &str,
        kind: &str,
        capture: bool,
    ) -> Result<(usize, PathBuf, CommandStdout, PathBuf)> {
        self.prepare_run()?;
        let dir = self.run_dir()?;
        let (step, log_step) = self.step_numbers(addr)?;
        let run_log = dir.join("run.jsonl");
        let path = dir.join(format!("{log_step:03}-{kind}.stdout.log"));
        let stderr_log = dir.join(format!("{log_step:03}-{kind}.stderr.log"));
        let file = self.create_log_file(&path, capture)?;
        let stdout_log = CommandStdout { path, file };
        self.create_log_file(&stderr_log, false)?;
        Ok((step, run_log, stdout_log, stderr_log))
    }

    fn pinned_log_dir(&self) -> PinnedDir {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .log_dir
            .clone()
            .expect("prepare_run initialized the log directory")
    }

    fn create_log_file(&self, path: &Path, capture: bool) -> Result<fs::File> {
        self.pinned_log_dir().check_parent(path)?;
        OpenOptions::new()
            .create_new(true)
            .append(true)
            .read(capture)
            .open(path)
            .map_err(|err| {
                Error::runtime(
                    format!("failed to create log '{}': {err}", path.display()),
                    None,
                )
            })
    }

    fn create_step_logs(&self, step_log: &Path) -> Result<()> {
        let stderr_log = Self::stderr_log_path(step_log);
        self.create_log_file(step_log, false)?;
        self.create_log_file(&stderr_log, false)?;
        Ok(())
    }

    fn open_append(dir: &PinnedDir, path: &Path) -> Result<fs::File> {
        dir.check_file(path)?;
        OpenOptions::new().append(true).open(path).map_err(|err| {
            Error::runtime(
                format!("failed to open log '{}': {err}", path.display()),
                None,
            )
        })
    }

    fn append_line(&self, path: &Path, line: &str) -> Result<()> {
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut file = Self::open_append(&self.pinned_log_dir(), path)?;
        writeln!(file, "{line}").map_err(|err| {
            Error::runtime(
                format!("failed to write log '{}': {err}", path.display()),
                None,
            )
        })
    }

    fn resolve_paths(
        paths: &[AgentPath],
        workspace: &Path,
        run_dirs: &RunDirs,
    ) -> Result<Vec<String>> {
        let mut out = Vec::with_capacity(paths.len());
        for path in paths {
            let full = resolve_agent_path(path, workspace, run_dirs, None)?;
            if path.optional && !full.exists() {
                continue;
            }
            out.push(full.display().to_string());
        }
        Ok(out)
    }

    fn failure_log(&self, step: usize, path: &Path) {
        if self.output_format.is_text()
            && !self.verbose
            && report::compact_stderr()
            && path.metadata().is_ok_and(|m| m.len() > 0)
        {
            report::stderr_line(&report::stderr_dim(&format!(
                "    log  step {step}  {}",
                report::diagnostic_text(&path.to_string_lossy())
            )));
        }
    }

    fn supervise_spawn(
        mut cmd: Command,
        what: &str,
        timeout: Duration,
        spawn_context: &str,
    ) -> Result<std::process::ExitStatus> {
        let mut child = cmd.spawn().map_err(|err| {
            Error::runtime(
                format!("failed to start {what}{spawn_context}: {err}"),
                None,
            )
        })?;
        let started = Instant::now();
        let mut child_cancel = cancel::ChildCancel::new();
        let mut timed_out = false;
        let mut status = None;
        let status = loop {
            let cancelled = cancel::is_cancelled();
            if !cancelled && !timed_out && status.is_none() {
                match cancel::check_deadline(&mut child, started, timeout) {
                    Ok(cancel::DeadlineState::NotDue) => {}
                    Ok(cancel::DeadlineState::Exited(exited)) => status = Some(exited),
                    Ok(cancel::DeadlineState::TimedOut) => {
                        timed_out = true;
                        child_cancel.request_stop(child.id());
                    }
                    Err(err) => {
                        cancel::terminate_and_reap(&mut child, &mut child_cancel);
                        return Err(Error::runtime(
                            format!("failed to wait for {what}: {err}"),
                            None,
                        ));
                    }
                }
            }
            child_cancel.poll(child.id());
            if let Some(exited) = status {
                let stopping = cancel::is_cancelled() || timed_out;
                if !stopping || !cancel::process_group_alive(child.id()) {
                    break exited;
                }
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            match child.try_wait() {
                Ok(Some(exited)) => status = Some(exited),
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(err) => {
                    cancel::terminate_and_reap(&mut child, &mut child_cancel);
                    return Err(Error::runtime(
                        format!("failed to wait for {what}: {err}"),
                        None,
                    ));
                }
            }
        };
        if cancel::is_cancelled() {
            return Err(Error::interrupted(format!("{what} interrupted")));
        }
        if timed_out {
            return Err(Error::runtime(
                format!("{what} timed out after {}", config::format_timeout(timeout)),
                None,
            ));
        }
        Ok(status)
    }

    fn spawn_shell(
        command: &str,
        run_dirs: &RunDirs,
        workspace: &Path,
        envs: &[(String, String)],
        what: &str,
        output_format: OutputFormat,
        agent_timeout: Duration,
    ) -> Result<()> {
        let mut cmd = step_command("sh", workspace, run_dirs);
        cmd.arg("-c").arg(command).current_dir(workspace);
        if !output_format.is_text() {
            // Keep stdout reserved for NDJSON events or the `exec` return
            // value: route the external agent's stdout to stderr instead of
            // inheriting our stdout.
            cmd.stdout(Stdio::from(std::io::stderr()));
        }
        crate::adapters::agent_env(&mut cmd, envs);
        #[cfg(unix)]
        cmd.process_group(0);
        let status = Self::supervise_spawn(cmd, what, agent_timeout, " via sh")?;
        if !status.success() {
            return Err(Error::runtime(
                format!("{what} exited with an error: {status}"),
                None,
            ));
        }
        Ok(())
    }

    fn log_environment(
        &self,
        run_dir: &Path,
        run_log: &Path,
        step: usize,
        step_log: &Path,
    ) -> Vec<(String, String)> {
        // Do not export `DFL_LOG_DIR` to agents: it is the CLI/config log-root
        // override, and nested `dfl run` calls would append their run
        // directories inside this run's logs. `DFL_RUN_LOGS_DIR` exposes the
        // current run's log directory without changing nested-run semantics.
        vec![
            ("DFL_RUN_LOGS_DIR".into(), run_dir.display().to_string()),
            ("DFL_RUN_ID".into(), self.run_id.clone()),
            ("DFL_STEP".into(), step.to_string()),
            ("DFL_STEP_LOG".into(), step_log.display().to_string()),
            ("DFL_RUN_LOG".into(), run_log.display().to_string()),
        ]
    }

    #[allow(clippy::too_many_arguments)]
    fn log_step_end<T>(
        &self,
        run_log: &Path,
        run_id: &str,
        step: usize,
        kind: &str,
        step_log: &Path,
        duration_ms: u128,
        result: &Result<T>,
        stats_rejected: bool,
    ) -> Result<()> {
        let rejected = if stats_rejected {
            r#","stats_rejected":true"#
        } else {
            ""
        };
        let error = match result {
            Ok(_) => "null".to_string(),
            Err(err) => json_string(&err.message),
        };
        let line = format!(
            "{{\"type\":\"step_end\",\"ts\":{},\"run_id\":{},\"step\":{},\"kind\":{},\"ok\":{},\"duration_ms\":{},\"step_log\":{},\"error\":{}{rejected}}}",
            unix_millis(),
            json_string(run_id),
            step,
            json_string(kind),
            result.is_ok(),
            duration_ms,
            json_string(&step_log.display().to_string()),
            error
        );
        self.append_line(run_log, &line)
    }

    #[allow(clippy::too_many_arguments)]
    fn log_bash_step_end(
        &self,
        run_log: &Path,
        run_id: &str,
        step: usize,
        step_log: &Path,
        duration_ms: u128,
        exit_code: Option<i32>,
        result: &Result<Option<Vec<u8>>>,
    ) -> Result<()> {
        let error = match result {
            Ok(_) => "null".to_string(),
            Err(err) => json_string(&err.message),
        };
        let exit_code = exit_code
            .map(|code| code.to_string())
            .unwrap_or_else(|| "null".to_string());
        let line = format!(
            "{{\"type\":\"step_end\",\"ts\":{},\"run_id\":{},\"step\":{},\"kind\":\"bash\",\"ok\":{},\"duration_ms\":{},\"step_log\":{},\"exit_code\":{},\"error\":{}}}",
            unix_millis(),
            json_string(run_id),
            step,
            result.is_ok(),
            duration_ms,
            json_string(&step_log.display().to_string()),
            exit_code,
            error
        );
        self.append_line(run_log, &line)
    }

    #[allow(clippy::too_many_arguments)]
    fn log_script_step_end(
        &self,
        run_log: &Path,
        run_id: &str,
        step: usize,
        step_log: &Path,
        duration_ms: u128,
        exit_code: Option<i32>,
        result: &Result<Option<Vec<u8>>>,
    ) -> Result<()> {
        let error = match result {
            Ok(_) => "null".to_string(),
            Err(err) => json_string(&err.message),
        };
        let exit_code = exit_code
            .map(|code| code.to_string())
            .unwrap_or_else(|| "null".to_string());
        let line = format!(
            "{{\"type\":\"step_end\",\"ts\":{},\"run_id\":{},\"step\":{},\"kind\":\"script\",\"ok\":{},\"duration_ms\":{},\"step_log\":{},\"exit_code\":{},\"error\":{}}}",
            unix_millis(),
            json_string(run_id),
            step,
            result.is_ok(),
            duration_ms,
            json_string(&step_log.display().to_string()),
            exit_code,
            error
        );
        self.append_line(run_log, &line)
    }

    fn finish_attempt<T>(&self, result: Result<T>, log_result: Result<()>) -> Result<T> {
        let result = step_result(result, log_result);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.steps_run += 1;
        if result.is_ok() {
            state.steps_ok += 1;
        }
        result
    }
}

fn step_result<T>(result: Result<T>, log_result: Result<()>) -> Result<T> {
    match (result, log_result) {
        (result, Ok(())) => result,
        (Err(err), Err(log_err)) if err.is_interrupted() => {
            let message = report::diagnostic_text(&log_err.message);
            report::stderr_line(&report::stderr_warning_line(&message));
            Err(err)
        }
        (_, Err(log_err)) => Err(log_err),
    }
}

fn unsupported_retries(agent: &AgentSpec) -> Error {
    Error::runtime(
        ":retries requires native Pi or Codex sessions; external agent commands are unsupported",
        Some(agent.span),
    )
}

impl AgentRunner for SubprocessRunner {
    fn contract_error(&self, event: &str) -> Result<()> {
        self.prepare_run()?;
        self.append_line(&self.run_dir()?.join("run.jsonl"), event)
    }

    fn uses_codex(&self) -> bool {
        matches!(self.command, Some(RunnerCommand::Codex(_)))
    }

    fn run_id(&self) -> Option<&str> {
        Some(self.run_id.as_str())
    }

    fn output_format(&self) -> OutputFormat {
        self.output_format
    }

    fn bash_timeout(&self) -> Duration {
        self.bash_timeout
    }

    fn configure_run(&self, dirs: &RunDirs) {
        progress::set_run_dir(&dirs.run_dir);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if dirs.workspace == dirs.run_dir.join("workspace") {
            state.workspace = dirs.run_dir.ancestors().nth(3).map(Path::to_path_buf);
            state.branch = crate::isolation::saved_branch(&dirs.run_dir);
        } else {
            state.workspace = Some(dirs.workspace.clone());
            state.branch = git_branch(&dirs.workspace);
        }
        state.run_dirs = Some(dirs.clone());
    }

    fn configure_base_workspace(&self, base: &Path) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.base_workspace = Some(base.to_path_buf());
    }

    fn configure_resumable(&self, resumable: bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.resumable = resumable;
    }

    fn start_run(&self) -> Result<()> {
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.gate_status = None;
            state.elapsed = None;
            state.started.get_or_insert_with(Instant::now);
        }
        self.prepare_run()
    }

    fn gate_pending(&self, request: &crate::journal::GateRequest) {
        if !progress::active() || self.output_format.is_jsonl() {
            report::print_gate_request(&self.run_id, request, self.output_format);
        }
    }

    fn gate_resolved(
        &self,
        request: &crate::journal::GateRequest,
        decision: &crate::journal::GateDecision,
    ) {
        let mut text = format!(
            "gate {}  round {}  decision {}  run {}  request {}",
            report::diagnostic_text(&request.name),
            request.round,
            decision.action,
            self.run_id,
            request.request_id
        );
        if !decision.selected.is_empty() {
            text.push_str(&format!("  selected: {}", decision.selected.join(", ")));
        }
        if let Some(custom) = &decision.custom {
            text.push_str(&format!("  custom: {}", report::diagnostic_text(custom)));
        }
        report::emit_line(self.output_format, &text, || {
            let answer = if request.choices.is_some() && decision.action == "approve" {
                format!(
                    r#","selected":{},"custom":{}"#,
                    json_string_array(&decision.selected),
                    json_optional_string(decision.custom.as_deref()),
                )
            } else {
                String::new()
            };
            format!(
                r#"{{"type":"gate_resolved","run_id":{},"request_id":{},"gate":{},"round":{},"decision":{}{answer}}}"#,
                json_string(&self.run_id),
                json_string(&request.request_id),
                json_string(&request.name),
                request.round,
                json_string(&decision.action),
            )
        });
    }

    fn gate_stopped(&self, status: &str) {
        let outcome = match status {
            "waiting" => "waiting",
            "rejected" => "rejected",
            _ => unreachable!("unknown gate outcome: {status}"),
        };
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.gate_status = Some(outcome);
            state.elapsed = state.started.map(|at| at.elapsed());
        }
        if outcome == "waiting" && self.output_format.is_text() && progress::active() {
            // The foreground CLI presents this request immediately after the
            // dashboard closes. There is no final result to display yet.
            progress::clear_status_footer();
        } else {
            self.finish_run(&Ok(()));
        }
    }

    fn finish_run(&self, result: &Result<()>) {
        progress::clear_status_footer();
        let (steps, steps_ok, duration, run_dirs, pi_steps, pi_stats, base_workspace, resumable) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.elapsed = state.started.map(|at| at.elapsed());
            (
                state.steps_run,
                state.steps_ok,
                state.elapsed.unwrap_or_default(),
                state.run_dirs.clone(),
                state.pi_steps,
                state.pi_stats.clone(),
                state.base_workspace.clone(),
                state.resumable,
            )
        };
        let steps_failed = steps.saturating_sub(steps_ok);
        let duration_ms = duration.as_millis();
        let status = if result.is_ok() {
            self.gate_status().unwrap_or("ok")
        } else if result
            .as_ref()
            .err()
            .is_some_and(|err| err.is_interrupted())
        {
            "interrupted"
        } else {
            "failed"
        };
        let logs_path = self.run_dir().ok();
        if self.output_format.is_jsonl() {
            if pi_steps > 0 {
                let cost = if pi_stats.cost_reported {
                    report::json_f64(pi_stats.cost_total)
                } else {
                    "null".to_string()
                };
                let stats_event = format!(
                    "{{\"type\":\"stats\",\"run_id\":{},\"tools\":{},\"tool_errors\":{},\"turns\":{},\"input_tokens\":{},\"output_tokens\":{},\"cache_read_tokens\":{},\"total_tokens\":{},\"cost\":{},\"cost_reported\":{}}}",
                    json_string(&self.run_id),
                    pi_stats.tools,
                    pi_stats.tool_errors,
                    pi_stats.turns,
                    pi_stats.input_tokens,
                    pi_stats.output_tokens,
                    pi_stats.cache_read_tokens,
                    pi_stats.total_tokens,
                    cost,
                    pi_stats.cost_reported,
                );
                report::emit_jsonl(|| stats_event);
            }
            let logs = logs_path
                .as_ref()
                .map(|logs| json_string(&logs.display().to_string()))
                .unwrap_or_else(|| "null".to_string());
            let artifacts = run_dirs
                .as_ref()
                .map(|dirs| json_string(&dirs.artifacts_dir.display().to_string()))
                .unwrap_or_else(|| "null".to_string());
            let error = match result {
                Ok(()) => "null".to_string(),
                Err(err) => json_string(&err.message),
            };
            let done_event = format!(
                "{{\"type\":\"done\",\"run_id\":{},\"status\":{},\"steps\":{steps},\"ok\":{steps_ok},\"failed\":{steps_failed},\"duration_ms\":{duration_ms},\"logs\":{},\"artifacts\":{},\"error\":{}}}",
                json_string(&self.run_id),
                json_string(status),
                logs,
                artifacts,
                error,
            );
            report::emit_jsonl(|| done_event);
        } else if self.output_format.is_text() {
            let (symbol, status_text) = match status {
                "ok" => (Some(report::marker_ok()), report::green(status)),
                "interrupted" | "waiting" => {
                    (Some(report::marker_interrupted()), report::yellow(status))
                }
                _ => (Some(report::marker_failed()), report::red(status)),
            };
            let marker = if report::decorations_enabled() {
                match symbol {
                    Some("✓") => format!("{} ", report::green("✓")),
                    Some("✗") => format!("{} ", report::red("✗")),
                    Some("!") => format!("{} ", report::yellow("!")),
                    _ => String::new(),
                }
            } else {
                String::new()
            };
            let live = progress::active();
            let heading = format!(
                "{marker}{} {status_text}  {} {}",
                report::bold("done"),
                report::dim("run"),
                self.run_id
            );
            let mut stats = String::new();
            let mut text = if live {
                let failed_label = if status == "interrupted" {
                    "unfinished"
                } else {
                    "failed"
                };
                let mut text = format!(
                    " {}  {}  ·  {steps} {}",
                    report::bold_cyan("stats"),
                    report::format_duration(duration),
                    if steps == 1 { "step" } else { "steps" }
                );
                if status != "ok" && steps_failed > 0 {
                    text.push_str(&format!(
                        "  ·  {steps_ok} ok  ·  {steps_failed} {failed_label}"
                    ));
                }
                if pi_steps > 0 {
                    text.push_str(&format!(
                        "\n {} {}",
                        report::bold("tokens"),
                        report::format_count(pi_stats.total_tokens)
                    ));
                    if pi_stats.cost_reported {
                        text.push_str(&format!(
                            "  {} {}",
                            report::bold("cost"),
                            report::format_cost(pi_stats.cost_total)
                        ));
                    }
                    text.push_str(&format!(
                        "  {}",
                        report::dim(&format!(
                            "(in {}, out {}, cache {})",
                            report::format_count(pi_stats.input_tokens),
                            report::format_count(pi_stats.output_tokens),
                            report::format_count(pi_stats.cache_read_tokens)
                        ))
                    ));
                    text.push_str(&format!(
                        "\n {} {}  {} {}",
                        report::bold("tools"),
                        pi_stats.tools,
                        report::bold("turns"),
                        pi_stats.turns
                    ));
                }
                stats = text;
                format!(" {heading}")
            } else {
                format!(
                    "{heading}  steps {steps}  ok {steps_ok}  failed {steps_failed}  {}",
                    report::dim(&report::format_duration(duration))
                )
            };
            if let Some(logs) = &logs_path {
                text.push_str(&format!(
                    "\n  {} {}",
                    report::bold(&format!("{:<10}", "logs")),
                    report::dim(&logs.display().to_string())
                ));
            }
            if let Some(dirs) = &run_dirs {
                text.push_str(&format!(
                    "\n  {} {}",
                    report::bold(&format!("{:<10}", "artifacts")),
                    report::dim(&dirs.artifacts_dir.display().to_string())
                ));
            }
            if pi_steps > 0 && !live {
                text.push('\n');
                text.push_str(&format_pi_stats_line(
                    &pi_stats,
                    report::output_wrap_width(),
                ));
            }
            let mut resume_line = None;
            if resumable && status != "rejected" && (live || status != "ok") {
                if let Some(base) = &base_workspace {
                    let action = if status == "waiting" {
                        "gate"
                    } else {
                        "resume"
                    };
                    let command = recovery_command(action, &self.run_id, base);
                    resume_line = Some(format!(
                        "  {} {}",
                        report::bold(&format!(
                            "{:<10}",
                            if status == "ok" { "read only" } else { action }
                        )),
                        command
                    ));
                }
            }
            if live {
                return progress::summary(text, stats, resume_line);
            }
            report::stdout_block(&text);
            if let Some(line) = resume_line {
                report::stdout_unlimited_line(&line);
            }
        }
    }

    fn run_bash(&self, bash: &BashRequest<'_>) -> Result<Option<Vec<u8>>> {
        let what = match bash.name {
            Some(name) => format!("shell '{name}'"),
            None => "shell".to_string(),
        };
        if cancel::is_cancelled() {
            return Err(Error::interrupted(format!("{what} interrupted")));
        }
        let run_dirs = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.run_dirs.clone()
        }
        .ok_or_else(|| {
            Error::runtime(
                "run directories are not configured for the agent runner",
                None,
            )
        })?;
        let log_dir = self.run_dir()?;
        let (step, run_log, mut stdout_log, stderr_log) =
            self.prepare_command_step(bash.step_addr, "bash", bash.name.is_some())?;
        let mut envs = self.log_environment(&log_dir, &run_log, step, &stdout_log.path);
        envs.extend([
            ("DFL_WORKSPACE".into(), bash.workspace.display().to_string()),
            ("DFL_RUN_DIR".into(), run_dirs.run_dir.display().to_string()),
            (
                "DFL_ARTIFACTS_DIR".into(),
                run_dirs.artifacts_dir.display().to_string(),
            ),
            ("DFL_TMP_DIR".into(), run_dirs.tmp_dir.display().to_string()),
        ]);
        envs.extend(bash.env.iter().cloned());
        let env_json = envs
            .iter()
            .map(|(name, value)| format!("{}:{}", json_string(name), json_string(value)))
            .collect::<Vec<_>>()
            .join(",");
        let step_log_text = stdout_log.path.display().to_string();
        let start_line = format!(
            "{{\"type\":\"step_start\",\"ts\":{},\"run_id\":{},\"step\":{},\"step_id\":{},\"step_addr\":{},\"kind\":\"bash\",\"name\":{},\"command\":{},\"workspace\":{},\"timeout_secs\":{},\"env\":{{{}}},\"step_log\":{}}}",
            unix_millis(),
            json_string(&self.run_id),
            step,
            json_string(&bash.step_id),
            json_string(bash.step_addr),
            json_optional_string(bash.name),
            json_string(bash.command),
            json_string(&bash.workspace.display().to_string()),
            bash.timeout.as_secs(),
            env_json,
            json_string(&step_log_text),
        );
        self.append_line(&run_log, &start_line)?;
        let indent = report::line_indent();
        let label = match bash.name {
            Some(name) => format!("shell {name}"),
            None => "shell".to_string(),
        };
        let step_start_line = format!(
            "{indent}{} {}  {}  {} {}  {} {}",
            report::cyan(report::marker_step_start()),
            report::bold(&format!("step {step}")),
            report::bold_cyan(&label),
            report::dim("timeout"),
            config::format_timeout(bash.timeout),
            report::dim("workspace"),
            report::dim(&bash.workspace.display().to_string())
        );
        let start_event = format!(
            "{{\"type\":\"bash_start\",\"run_id\":{},\"step\":{step},\"step_id\":{},\"name\":{},\"command\":{},\"workspace\":{},\"timeout_secs\":{}}}",
            json_string(&self.run_id),
            json_string(&bash.step_id),
            json_optional_string(bash.name),
            json_string(bash.command),
            json_string(&bash.workspace.display().to_string()),
            bash.timeout.as_secs(),
        );
        report::emit_line(self.output_format, &step_start_line, || start_event);

        let started = Instant::now();
        let mut exit_code = None;
        let result: Result<Option<Vec<u8>>> = (|| {
            let _activity = self.step_activity(step, &label);
            let dir = self.pinned_log_dir();
            let stderr_file = Self::open_append(&dir, &stderr_log)?;
            let mut cmd = step_command("bash", bash.workspace, bash.run_dirs);
            cmd.arg("-c")
                .arg(bash.command)
                .current_dir(bash.workspace)
                .stdin(Stdio::null())
                .stdout(stdout_log.writer(&dir)?)
                .stderr(Stdio::from(stderr_file));
            for (key, value) in &envs {
                cmd.env(key, value);
            }
            #[cfg(unix)]
            cmd.process_group(0);
            let status = Self::supervise_spawn(cmd, &what, bash.timeout, "")?;
            exit_code = status.code();
            if !status.success() {
                return Err(Error::runtime(
                    format!("{what} exited with an error: {status}"),
                    None,
                ));
            }
            if bash.name.is_some() {
                stdout_log.capture(&dir, &what).map(Some)
            } else {
                Ok(None)
            }
        })();
        let duration = started.elapsed();
        let duration_ms = duration.as_millis();
        let log_result = self.log_bash_step_end(
            &run_log,
            &self.run_id,
            step,
            &stdout_log.path,
            duration_ms,
            exit_code,
            &result,
        );
        let result = self.finish_attempt(result, log_result);
        let styled_marker = if result.is_ok() {
            report::green(report::marker_ok())
        } else {
            report::red(report::marker_failed())
        };
        let step_end_text = format!(
            "{indent}{} {}  {}  {}",
            styled_marker,
            report::bold(&format!("step {step}")),
            report::bold_cyan(&label),
            report::dim(&report::format_duration(duration))
        );
        report::emit_line(self.output_format, &step_end_text, || {
            let error = match &result {
                Ok(_) => "null".to_string(),
                Err(err) => json_string(&err.message),
            };
            let exit_code = exit_code
                .map(|code| code.to_string())
                .unwrap_or_else(|| "null".to_string());
            format!(
                "{{\"type\":\"bash_end\",\"run_id\":{},\"step\":{step},\"step_id\":{},\"name\":{},\"ok\":{},\"duration_ms\":{duration_ms},\"exit_code\":{exit_code},\"error\":{error}}}",
                json_string(&self.run_id),
                json_string(&bash.step_id),
                json_optional_string(bash.name),
                result.is_ok(),
            )
        });
        if result.is_err() && self.pinned_log_dir().check_file(&stderr_log).is_ok() {
            report::echo_step_stderr(
                &stderr_log,
                &format!("stderr  step {step}  {label}  "),
                self.verbose,
                self.output_format.is_text(),
            );
            self.failure_log(step, &stderr_log);
        }
        result
    }

    fn run_script(&self, script: &ScriptRequest<'_>) -> Result<Option<Vec<u8>>> {
        let what = match script.name {
            Some(name) => format!("run-script '{name}'"),
            None => "run-script".to_string(),
        };
        if cancel::is_cancelled() {
            return Err(Error::interrupted(format!("{what} interrupted")));
        }
        let run_dirs = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.run_dirs.clone()
        }
        .ok_or_else(|| {
            Error::runtime(
                "run directories are not configured for the agent runner",
                None,
            )
        })?;
        let log_dir = self.run_dir()?;
        let (step, run_log, mut stdout_log, stderr_log) =
            self.prepare_command_step(script.step_addr, "script", script.name.is_some())?;
        let mut envs = self.log_environment(&log_dir, &run_log, step, &stdout_log.path);
        envs.extend([
            (
                "DFL_WORKSPACE".into(),
                script.workspace.display().to_string(),
            ),
            ("DFL_RUN_DIR".into(), run_dirs.run_dir.display().to_string()),
            (
                "DFL_ARTIFACTS_DIR".into(),
                run_dirs.artifacts_dir.display().to_string(),
            ),
            ("DFL_TMP_DIR".into(), run_dirs.tmp_dir.display().to_string()),
        ]);
        envs.extend(script.env.iter().cloned());
        let env_json = envs
            .iter()
            .map(|(name, value)| format!("{}:{}", json_string(name), json_string(value)))
            .collect::<Vec<_>>()
            .join(",");
        let args_json = script
            .args
            .iter()
            .map(|arg| json_string(arg))
            .collect::<Vec<_>>()
            .join(",");
        let step_log_text = stdout_log.path.display().to_string();
        let script_text = script.script.display().to_string();
        let start_line = format!(
            "{{\"type\":\"step_start\",\"ts\":{},\"run_id\":{},\"step\":{},\"step_id\":{},\"step_addr\":{},\"kind\":\"script\",\"name\":{},\"script\":{},\"interpreter\":{},\"args\":[{}],\"workspace\":{},\"timeout_secs\":{},\"env\":{{{}}},\"step_log\":{}}}",
            unix_millis(),
            json_string(&self.run_id),
            step,
            json_string(&script.step_id),
            json_string(script.step_addr),
            json_optional_string(script.name),
            json_string(&script_text),
            json_optional_string(script.interpreter),
            args_json,
            json_string(&script.workspace.display().to_string()),
            script.timeout.as_secs(),
            env_json,
            json_string(&step_log_text),
        );
        self.append_line(&run_log, &start_line)?;
        let indent = report::line_indent();
        let label = match script.name {
            Some(name) => format!("script {name}"),
            None => "script".to_string(),
        };
        let step_start_line = format!(
            "{indent}{} {}  {}  {} {}  {} {}",
            report::cyan(report::marker_step_start()),
            report::bold(&format!("step {step}")),
            report::bold_cyan(&label),
            report::dim("timeout"),
            config::format_timeout(script.timeout),
            report::dim("workspace"),
            report::dim(&script.workspace.display().to_string())
        );
        let start_event = format!(
            "{{\"type\":\"script_start\",\"run_id\":{},\"step\":{step},\"step_id\":{},\"name\":{},\"script\":{},\"interpreter\":{},\"args\":[{}],\"workspace\":{},\"timeout_secs\":{}}}",
            json_string(&self.run_id),
            json_string(&script.step_id),
            json_optional_string(script.name),
            json_string(&script_text),
            json_optional_string(script.interpreter),
            args_json,
            json_string(&script.workspace.display().to_string()),
            script.timeout.as_secs(),
        );
        report::emit_line(self.output_format, &step_start_line, || start_event);

        let started = Instant::now();
        let mut exit_code = None;
        let result: Result<Option<Vec<u8>>> = (|| {
            let _activity = self.step_activity(step, &label);
            let dir = self.pinned_log_dir();
            let stderr_file = Self::open_append(&dir, &stderr_log)?;
            let mut cmd = match script.interpreter {
                Some(interpreter) => {
                    let mut cmd = step_command(interpreter, script.workspace, script.run_dirs);
                    cmd.arg(script.script);
                    cmd
                }
                None => step_command_path(script.script, script.workspace, script.run_dirs),
            };
            cmd.args(script.args)
                .current_dir(script.workspace)
                .stdin(Stdio::null())
                .stdout(stdout_log.writer(&dir)?)
                .stderr(Stdio::from(stderr_file));
            for (key, value) in &envs {
                cmd.env(key, value);
            }
            #[cfg(unix)]
            cmd.process_group(0);
            let status = Self::supervise_spawn(cmd, &what, script.timeout, "")?;
            exit_code = status.code();
            if !status.success() {
                return Err(Error::runtime(
                    format!("{what} exited with an error: {status}"),
                    None,
                ));
            }
            if script.name.is_some() {
                stdout_log.capture(&dir, &what).map(Some)
            } else {
                Ok(None)
            }
        })();
        let duration = started.elapsed();
        let duration_ms = duration.as_millis();
        let log_result = self.log_script_step_end(
            &run_log,
            &self.run_id,
            step,
            &stdout_log.path,
            duration_ms,
            exit_code,
            &result,
        );
        let result = self.finish_attempt(result, log_result);
        let styled_marker = if result.is_ok() {
            report::green(report::marker_ok())
        } else {
            report::red(report::marker_failed())
        };
        let step_end_text = format!(
            "{indent}{} {}  {}  {}",
            styled_marker,
            report::bold(&format!("step {step}")),
            report::bold_cyan(&label),
            report::dim(&report::format_duration(duration))
        );
        report::emit_line(self.output_format, &step_end_text, || {
            let error = match &result {
                Ok(_) => "null".to_string(),
                Err(err) => json_string(&err.message),
            };
            let exit_code = exit_code
                .map(|code| code.to_string())
                .unwrap_or_else(|| "null".to_string());
            format!(
                "{{\"type\":\"script_end\",\"run_id\":{},\"step\":{step},\"step_id\":{},\"name\":{},\"ok\":{},\"duration_ms\":{duration_ms},\"exit_code\":{exit_code},\"error\":{error}}}",
                json_string(&self.run_id),
                json_string(&script.step_id),
                json_optional_string(script.name),
                result.is_ok(),
            )
        });
        if result.is_err() && self.pinned_log_dir().check_file(&stderr_log).is_ok() {
            report::echo_step_stderr(
                &stderr_log,
                &format!("stderr  step {step}  {label}  "),
                self.verbose,
                self.output_format.is_text(),
            );
            self.failure_log(step, &stderr_log);
        }
        result
    }

    fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<Option<String>> {
        self.run_with_name(agent, workspace, &agent.name)
    }

    fn run_with_name(
        &self,
        agent: &AgentSpec,
        workspace: &Path,
        name: &str,
    ) -> Result<Option<String>> {
        let label = report::agent_label(name, &agent.name);
        if cancel::is_cancelled() {
            return Err(Error::interrupted(format!(
                "agent '{}' interrupted",
                agent.name
            )));
        }
        let command = self.configured_command()?;
        if agent.retries > 0 && matches!(command, RunnerCommand::Shell(_)) {
            return Err(unsupported_retries(agent));
        }
        let run_dirs = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.run_dirs.clone()
        }
        .ok_or_else(|| {
            Error::runtime(
                "run directories are not configured for the agent runner",
                None,
            )
        })?;
        let reads = Self::resolve_paths(&agent.reads, workspace, &run_dirs)?;
        let writes = Self::resolve_paths(&agent.writes, workspace, &run_dirs)?;
        let (step, run_log, step_log) = self.prepare_step(&agent.step_addr)?;
        let run_dir = self.run_dir()?;
        let step_log_text = step_log.display().to_string();
        let skills_log = agent
            .skills
            .as_ref()
            .map(|_| agent.resolved_skills.as_slice());
        let start_line = format!(
            "{{\"type\":\"step_start\",\"ts\":{},\"run_id\":{},\"step\":{},\"step_id\":{},\"step_addr\":{},\"kind\":\"agent\",\"agent\":{},\"name\":{},\"workspace\":{},\"prompt\":{},\"system_prompt\":{},\"instructions\":{},\"model\":{},\"thinking\":{},\"tools\":{},\"exclude_tools\":{},\"mcp\":{},\"skills\":{},\"reads\":{},\"writes\":{},\"step_log\":{}}}",
            unix_millis(),
            json_string(&self.run_id),
            step,
            json_string(&agent.step_id),
            json_string(&agent.step_addr),
            json_string(&agent.name),
            json_string(name),
            json_string(&workspace.display().to_string()),
            json_string(&agent.prompt),
            json_string(agent.system_prompt.as_deref().unwrap_or("")),
            json_string(agent.instructions.as_deref().unwrap_or("")),
            json_string(agent.vars.model.as_deref().unwrap_or("")),
            json_string(agent.vars.thinking.as_deref().unwrap_or("")),
            json_optional_list(agent.tools.as_deref()),
            json_string_array(&agent.exclude_tools),
            json_optional_list(agent.mcp.as_deref()),
            json_optional_list(skills_log),
            json_string(&reads.join("\n")),
            json_string(&writes.join("\n")),
            json_string(&step_log_text)
        );
        self.append_line(&run_log, &start_line)?;
        let indent = report::line_indent();
        let mut step_start_line = format!(
            "{indent}{} {}  {}",
            report::cyan(report::marker_step_start()),
            report::bold(&format!("step {step}")),
            report::bold_cyan(&label)
        );
        if let Some(model) = &agent.vars.model {
            step_start_line.push_str(&format!("  {} {model}", report::dim("model")));
        }
        if let Some(thinking) = &agent.vars.thinking {
            step_start_line.push_str(&format!("  {} {thinking}", report::dim("thinking")));
        }
        step_start_line.push_str(&format!(
            "  {} {}",
            report::dim("workspace"),
            report::dim(&workspace.display().to_string())
        ));
        let step_start_event = format!(
            "{{\"type\":\"step_start\",\"run_id\":{},\"step\":{step},\"step_id\":{},\"agent\":{},\"name\":{},\"workspace\":{},\"model\":{},\"thinking\":{}}}",
            json_string(&self.run_id),
            json_string(&agent.step_id),
            json_string(&agent.name),
            json_string(name),
            json_string(&workspace.display().to_string()),
            json_optional_string(agent.vars.model.as_deref()),
            json_optional_string(agent.vars.thinking.as_deref()),
        );
        report::emit_line(self.output_format, &step_start_line, || step_start_event);

        let mut envs = vec![
            ("DFL_AGENT_NAME".into(), agent.name.clone()),
            ("DFL_AGENT_PROMPT".into(), agent.prompt.clone()),
            (
                "DFL_AGENT_SYSTEM_PROMPT".into(),
                agent.system_prompt.clone().unwrap_or_default(),
            ),
            (
                "DFL_AGENT_INSTRUCTIONS".into(),
                agent.instructions.clone().unwrap_or_default(),
            ),
            (
                "DFL_AGENT_MODEL".into(),
                agent.vars.model.clone().unwrap_or_default(),
            ),
            (
                "DFL_AGENT_THINKING".into(),
                agent.vars.thinking.clone().unwrap_or_default(),
            ),
            ("DFL_AGENT_READS".into(), reads.join("\n")),
            ("DFL_AGENT_WRITES".into(), writes.join("\n")),
            (
                "DFL_AGENT_TOOLS".into(),
                agent
                    .tools
                    .as_ref()
                    .map(|tools| tools.join(","))
                    .unwrap_or_default(),
            ),
            (
                "DFL_AGENT_EXCLUDE_TOOLS".into(),
                agent.exclude_tools.join(","),
            ),
            (
                "DFL_AGENT_MCP".into(),
                agent
                    .mcp
                    .as_ref()
                    .map(|servers| servers.join(","))
                    .unwrap_or_default(),
            ),
            ("DFL_AGENT_SKILLS".into(), agent.resolved_skills.join("\n")),
            (
                "DFL_AGENT_TOOLS_SET".into(),
                if agent.tools.is_some() { "1" } else { "0" }.into(),
            ),
            (
                "DFL_AGENT_MCP_SET".into(),
                if agent.mcp.is_some() { "1" } else { "0" }.into(),
            ),
            (
                "DFL_AGENT_SKILLS_SET".into(),
                if agent.skills.is_some() { "1" } else { "0" }.into(),
            ),
            ("DFL_WORKSPACE".into(), workspace.display().to_string()),
            ("DFL_RUN_DIR".into(), run_dirs.run_dir.display().to_string()),
            (
                "DFL_ARTIFACTS_DIR".into(),
                run_dirs.artifacts_dir.display().to_string(),
            ),
            ("DFL_TMP_DIR".into(), run_dirs.tmp_dir.display().to_string()),
        ];
        envs.extend(self.log_environment(&run_dir, &run_log, step, &step_log));

        let started = Instant::now();
        let mut pi_step_stats: Option<PiStats> = None;
        let mut stats_rejected = false;
        let _external = (progress::active() && matches!(command, RunnerCommand::Shell(_)))
            .then(|| progress::external(&step_start_line));
        let mut result = match command {
            RunnerCommand::Shell(command) => {
                let _activity = self.step_activity(step, &label);
                Self::spawn_shell(
                    command,
                    &run_dirs,
                    workspace,
                    &envs,
                    &format!("agent '{}'", agent.name),
                    self.output_format,
                    self.agent_timeout,
                )
                .map(|_| None)
            }
            RunnerCommand::Pi(_) | RunnerCommand::Codex(_) => {
                progress::agent_log(&step_log);
                let stderr_log = Self::stderr_log_path(&step_log);
                let mut stats = PiStats::default();
                {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.live_stats.insert(step, PiStats::default());
                }
                let result = {
                    let _activity = if self.output_format.is_text() {
                        Some(progress::start_activity(
                            step,
                            &label,
                            activity_profile(agent).as_deref(),
                            agent.vars.model.as_deref(),
                        ))
                    } else {
                        None
                    };
                    let on_stats = |stats: &PiStats| {
                        let mut state = self
                            .state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.live_stats.insert(step, stats.clone());
                        // Publish under the runner lock so parallel updates cannot overtake us.
                        if self.output_format.is_text() {
                            progress::set_status_usage(Self::status_usage_from(&state));
                        }
                    };
                    let result_label = report::agent_result_label(name, &agent.name);
                    macro_rules! run_agent {
                        ($adapter:expr) => {
                            $adapter.run_agent_with_label(
                                step,
                                agent,
                                &result_label,
                                &reads,
                                &writes,
                                workspace,
                                &run_dirs,
                                &envs,
                                &step_log,
                                &stderr_log,
                                &self.run_id,
                                self.output_format,
                                self.verbose,
                                self.agent_timeout,
                                &mut stats,
                                Some(&on_stats),
                            )
                        };
                    }
                    self.pinned_log_dir()
                        .check_parent(&step_log)
                        .and_then(|_| match command {
                            RunnerCommand::Pi(adapter) => run_agent!(adapter),
                            RunnerCommand::Codex(adapter) => run_agent!(adapter),
                            RunnerCommand::Shell(_) => unreachable!(),
                        })
                };
                // A failed or invalid stream can bypass the adapter's final report.
                // On a terminal, echo stderr here once for either outcome.
                if self.output_format.is_text()
                    && report::terminal_diagnostics()
                    && !result.as_ref().is_err_and(|e| e.is_interrupted())
                    && self.pinned_log_dir().check_file(&stderr_log).is_ok()
                {
                    let prefix = format!(
                        "{indent}{}  step {step}  {}  ",
                        report::stderr_warn("stderr"),
                        agent.name
                    );
                    report::echo_step_stderr(&stderr_log, &prefix, self.verbose, true);
                }
                pi_step_stats = Some(stats);
                result
            }
        };
        let duration = started.elapsed();
        let duration_ms = duration.as_millis();
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(stats) = &pi_step_stats {
                state.pi_steps += 1;
                state.live_stats.remove(&step);
                if let Err(message) = state.pi_stats.merge(stats) {
                    stats_rejected = true;
                    if result.is_ok() {
                        result = Err(Error::runtime(
                            format!("agent '{}': {message}", agent.name),
                            None,
                        ));
                    }
                }
            }
            state
                .agents
                .entry(agent.name.clone())
                .or_insert_with(|| AgentExitStats {
                    name: agent.name.clone(),
                    ..Default::default()
                })
                .record(
                    step,
                    duration,
                    pi_step_stats.as_ref().filter(|_| !stats_rejected),
                );
            if self.output_format.is_text() {
                progress::set_status_usage(Self::status_usage_from(&state));
            }
        }
        let log_result = self.log_step_end(
            &run_log,
            &self.run_id,
            step,
            "agent",
            &step_log,
            duration_ms,
            &result,
            stats_rejected,
        );
        let result = self.finish_attempt(result, log_result);
        let styled_marker = if result.is_ok() {
            report::green(report::marker_ok())
        } else {
            report::red(report::marker_failed())
        };
        let step_end_text = format!(
            "{indent}{} {}  {}  {}",
            styled_marker,
            report::bold(&format!("step {step}")),
            report::bold_cyan(&label),
            report::dim(&report::format_duration(duration))
        );
        report::emit_line(self.output_format, &step_end_text, || {
            let error = match &result {
                Ok(_) => "null".to_string(),
                Err(err) => json_string(&err.message),
            };
            format!(
                "{{\"type\":\"step_end\",\"run_id\":{},\"step\":{step},\"step_id\":{},\"agent\":{},\"name\":{},\"ok\":{},\"duration_ms\":{duration_ms},\"error\":{}}}",
                json_string(&self.run_id),
                json_string(&agent.step_id),
                json_string(&agent.name),
                json_string(name),
                result.is_ok(),
                error,
            )
        });
        if result.as_ref().is_err_and(|e| !e.is_interrupted()) {
            self.failure_log(step, &step_log);
            self.failure_log(step, &Self::stderr_log_path(&step_log));
        }
        result
    }
}

const WORKSPACE_STATUS_MAX_CHARS: usize = 24;
const BRANCH_STATUS_MAX_CHARS: usize = 20;

/// Compact dashboard location, independent of the runner's execution directory.
pub fn run_location(run: &Path, isolated: bool, live: bool) -> (String, Option<String>) {
    let root = if isolated || matches!(run.try_exists(), Ok(false)) {
        // Isolated runs and provisional dashboard paths use the fixed layout.
        run.parent()
            .filter(|runs| runs.ends_with(".dfl/runs"))
            .and_then(|runs| runs.parent()?.parent())
            .map(Path::to_owned)
    } else {
        // History receives the physical path, which may be under a linked .dfl.
        crate::isolation::workspace(run).ok()
    };
    let Some(root) = root else {
        return Default::default();
    };
    let branch = if isolated {
        crate::isolation::saved_branch(run)
    } else if live {
        git_branch(&root)
    } else {
        None
    };
    (shorten_workspace(&root), branch.map(|b| shorten_branch(&b)))
}

fn shorten_workspace(path: &Path) -> String {
    let home = env::var_os("HOME").map(PathBuf::from);
    shorten_workspace_with_home(path, home.as_deref())
}

fn shorten_workspace_with_home(path: &Path, home: Option<&Path>) -> String {
    let display = match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.to_string_lossy()),
        None => path.to_string_lossy().into_owned(),
    };
    if display.chars().count() <= WORKSPACE_STATUS_MAX_CHARS {
        return display;
    }
    let components: Vec<String> = path
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let Some(last) = components.last() else {
        return truncate_left_chars(&display, WORKSPACE_STATUS_MAX_CHARS);
    };
    if components.len() >= 2 {
        let tail = format!("{}/{}", components[components.len() - 2], last);
        let candidate = format!("…/{tail}");
        if candidate.chars().count() <= WORKSPACE_STATUS_MAX_CHARS {
            return candidate;
        }
    }
    let candidate = format!("…/{last}");
    if candidate.chars().count() <= WORKSPACE_STATUS_MAX_CHARS {
        return candidate;
    }
    let budget = WORKSPACE_STATUS_MAX_CHARS.saturating_sub(3);
    if budget == 0 {
        return "…".to_string();
    }
    let suffix = last_chars(last, budget);
    format!("…/…{suffix}")
}

fn truncate_left_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars <= 1 {
        return "…".to_string();
    }
    format!("…{}", last_chars(text, max_chars - 1))
}

fn last_chars(text: &str, count: usize) -> String {
    let total = text.chars().count();
    text.chars().skip(total.saturating_sub(count)).collect()
}

fn shorten_branch(branch: &str) -> String {
    let chars: Vec<char> = branch.chars().collect();
    if chars.len() <= BRANCH_STATUS_MAX_CHARS {
        return branch.to_string();
    }
    let head_len = 8.min(chars.len());
    let tail_len = BRANCH_STATUS_MAX_CHARS.saturating_sub(head_len + 1);
    let head: String = chars[..head_len].iter().collect();
    let tail: String = chars[chars.len() - tail_len..].iter().collect();
    format!("{head}…{tail}")
}

fn git_branch(workspace: &Path) -> Option<String> {
    let git_dir = find_git_dir(workspace)?;
    read_git_head(&git_dir)
}

fn read_git_metadata(path: &Path) -> Option<String> {
    const LIMIT: u64 = 8192;
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > LIMIT {
        return None;
    }
    let mut content = String::new();
    fs::File::open(path)
        .ok()?
        .take(LIMIT + 1)
        .read_to_string(&mut content)
        .ok()?;
    (content.len() as u64 <= LIMIT).then_some(content)
}

fn find_git_dir(start: &Path) -> Option<PathBuf> {
    let mut current = Some(start);
    while let Some(dir) = current {
        let dot_git = dir.join(".git");
        if let Ok(metadata) = fs::metadata(&dot_git) {
            if metadata.is_dir() {
                return Some(dot_git);
            }
            if metadata.is_file() {
                let content = read_git_metadata(&dot_git)?;
                let line = content.lines().next()?.trim();
                let raw = line.strip_prefix("gitdir:")?.trim();
                if raw.is_empty() {
                    return None;
                }
                let path = PathBuf::from(raw);
                return Some(if path.is_absolute() {
                    path
                } else {
                    dir.join(path)
                });
            }
        }
        current = dir.parent();
    }
    None
}

fn read_git_head(git_dir: &Path) -> Option<String> {
    let content = read_git_metadata(&git_dir.join("HEAD"))?;
    let line = content.trim();
    if let Some(reference) = line.strip_prefix("ref:") {
        let reference = reference.trim();
        let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
        return (!branch.is_empty()).then(|| branch.to_string());
    }
    if line.len() >= 7 && line.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Some(line.chars().take(7).collect());
    }
    None
}

fn format_pi_stats_line(stats: &PiStats, width: Option<usize>) -> String {
    let counts = format!(
        "  {} {} {}  {} {}  {} {}",
        report::bold(&format!("{:<10}", "stats")),
        report::dim("tools"),
        stats.tools,
        report::dim("errors"),
        stats.tool_errors,
        report::dim("turns"),
        stats.turns,
    );
    let mut usage = format!(
        "{} {} (in {}, out {}, cache {})",
        report::dim("tokens"),
        report::format_count(stats.total_tokens),
        report::format_count(stats.input_tokens),
        report::format_count(stats.output_tokens),
        report::format_count(stats.cache_read_tokens)
    );
    if stats.cost_reported {
        usage.push_str(&format!(
            "  {} {}",
            report::dim("cost"),
            report::format_cost(stats.cost_total)
        ));
    }
    let line = format!("{counts}  {usage}");
    if let Some(width) = width {
        if report::visible_width(&line) > width {
            let mut rows = report::wrap_visible_words(&counts, width);
            let padding = if width >= 32 { "             " } else { "  " };
            rows.extend(report::wrap_visible_words(
                &format!("{padding}{usage}"),
                width,
            ));
            return rows.join("\n");
        }
    }
    line
}

pub fn recovery_command(action: &str, id: &str, base: &Path) -> String {
    let mut command = format!("dfl {action} {id}");
    if env::current_dir()
        .and_then(fs::canonicalize)
        .ok()
        .as_deref()
        != Some(base)
    {
        command.push_str(&format!(
            " --workspace {}",
            shell_quote(&base.display().to_string())
        ));
    }
    command
}

pub fn shell_quote(value: &str) -> String {
    let needs_quotes = value.chars().any(|ch| {
        ch.is_whitespace()
            || matches!(
                ch,
                '\'' | '"'
                    | '\\'
                    | '$'
                    | '`'
                    | '&'
                    | ';'
                    | '('
                    | ')'
                    | '|'
                    | '<'
                    | '>'
                    | '*'
                    | '?'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '#'
                    | '!'
            )
    });
    if needs_quotes {
        format!("'{}'", value.replace('\'', "'\\''"))
    } else {
        value.to_string()
    }
}

static UNLOGGED_BASH_SEQ: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn run_unlogged_bash(bash: &BashRequest<'_>) -> Result<Option<Vec<u8>>> {
    let what = match bash.name {
        Some(name) => format!("shell '{name}'"),
        None => "shell".to_string(),
    };
    let mut envs = vec![
        ("DFL_RUN_ID".to_string(), bash.run_id.to_string()),
        (
            "DFL_WORKSPACE".to_string(),
            bash.workspace.display().to_string(),
        ),
        (
            "DFL_RUN_DIR".to_string(),
            bash.run_dirs.run_dir.display().to_string(),
        ),
        (
            "DFL_ARTIFACTS_DIR".to_string(),
            bash.run_dirs.artifacts_dir.display().to_string(),
        ),
        (
            "DFL_TMP_DIR".to_string(),
            bash.run_dirs.tmp_dir.display().to_string(),
        ),
    ];
    envs.extend(bash.env.iter().cloned());
    let capture_path = if bash.name.is_some() {
        let seq = UNLOGGED_BASH_SEQ.fetch_add(1, Ordering::Relaxed);
        Some(
            bash.run_dirs
                .tmp_dir
                .join(format!(".dfl-bash-{}-{seq}.stdout", std::process::id())),
        )
    } else {
        None
    };
    let outcome = (|| {
        let mut cmd = step_command("bash", bash.workspace, bash.run_dirs);
        cmd.arg("-c")
            .arg(bash.command)
            .current_dir(bash.workspace)
            .stdin(Stdio::null());
        if let Some(path) = &capture_path {
            let file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(path)
                .map_err(|err| {
                    Error::runtime(
                        format!(
                            "failed to create temporary stdout file '{}': {err}",
                            path.display()
                        ),
                        None,
                    )
                })?;
            cmd.stdout(Stdio::from(file));
        } else {
            cmd.stdout(Stdio::null());
        }
        cmd.stderr(Stdio::null());
        for (key, value) in &envs {
            cmd.env(key, value);
        }
        #[cfg(unix)]
        cmd.process_group(0);
        let status = SubprocessRunner::supervise_spawn(cmd, &what, bash.timeout, "")?;
        if !status.success() {
            return Err(Error::runtime(
                format!("{what} exited with an error: {status}"),
                None,
            ));
        }
        match &capture_path {
            Some(path) => {
                let bytes = fs::read(path).map_err(|err| {
                    Error::runtime(
                        format!("{what}: failed to read captured stdout: {err}"),
                        None,
                    )
                })?;
                std::str::from_utf8(&bytes).map_err(|_| {
                    Error::runtime(format!("{what}: stdout is not valid UTF-8"), None)
                })?;
                Ok(Some(bytes))
            }
            None => Ok(None),
        }
    })();
    if let Some(path) = capture_path {
        let _ = fs::remove_file(path);
    }
    outcome
}

static UNLOGGED_SCRIPT_SEQ: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn run_unlogged_script(script: &ScriptRequest<'_>) -> Result<Option<Vec<u8>>> {
    let what = match script.name {
        Some(name) => format!("run-script '{name}'"),
        None => "run-script".to_string(),
    };
    let mut envs = vec![
        ("DFL_RUN_ID".to_string(), script.run_id.to_string()),
        (
            "DFL_WORKSPACE".to_string(),
            script.workspace.display().to_string(),
        ),
        (
            "DFL_RUN_DIR".to_string(),
            script.run_dirs.run_dir.display().to_string(),
        ),
        (
            "DFL_ARTIFACTS_DIR".to_string(),
            script.run_dirs.artifacts_dir.display().to_string(),
        ),
        (
            "DFL_TMP_DIR".to_string(),
            script.run_dirs.tmp_dir.display().to_string(),
        ),
    ];
    envs.extend(script.env.iter().cloned());
    let capture_path = if script.name.is_some() {
        let seq = UNLOGGED_SCRIPT_SEQ.fetch_add(1, Ordering::Relaxed);
        Some(
            script
                .run_dirs
                .tmp_dir
                .join(format!(".dfl-script-{}-{seq}.stdout", std::process::id())),
        )
    } else {
        None
    };
    let outcome = (|| {
        let mut cmd = match script.interpreter {
            Some(interpreter) => {
                let mut cmd = step_command(interpreter, script.workspace, script.run_dirs);
                cmd.arg(script.script);
                cmd
            }
            None => step_command_path(script.script, script.workspace, script.run_dirs),
        };
        cmd.args(script.args)
            .current_dir(script.workspace)
            .stdin(Stdio::null());
        if let Some(path) = &capture_path {
            let file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(path)
                .map_err(|err| {
                    Error::runtime(
                        format!(
                            "failed to create temporary stdout file '{}': {err}",
                            path.display()
                        ),
                        None,
                    )
                })?;
            cmd.stdout(Stdio::from(file));
        } else {
            cmd.stdout(Stdio::null());
        }
        cmd.stderr(Stdio::null());
        for (key, value) in &envs {
            cmd.env(key, value);
        }
        #[cfg(unix)]
        cmd.process_group(0);
        let status = SubprocessRunner::supervise_spawn(cmd, &what, script.timeout, "")?;
        if !status.success() {
            return Err(Error::runtime(
                format!("{what} exited with an error: {status}"),
                None,
            ));
        }
        match &capture_path {
            Some(path) => {
                let bytes = fs::read(path).map_err(|err| {
                    Error::runtime(
                        format!("{what}: failed to read captured stdout: {err}"),
                        None,
                    )
                })?;
                std::str::from_utf8(&bytes).map_err(|_| {
                    Error::runtime(format!("{what}: stdout is not valid UTF-8"), None)
                })?;
                Ok(Some(bytes))
            }
            None => Ok(None),
        }
    })();
    if let Some(path) = capture_path {
        let _ = fs::remove_file(path);
    }
    outcome
}

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_keeps_profile_and_effective_thinking_separate_from_provider_id() {
        struct Probe;
        impl AgentRunner for Probe {
            fn run(&self, agent: &AgentSpec, _: &Path) -> Result<Option<String>> {
                assert_eq!(agent.vars.model.as_deref(), Some("provider/shared"));
                assert_eq!(
                    activity_profile(agent).as_deref(),
                    Some(agent.prompt.as_str())
                );
                Ok(None)
            }
        }
        let root = status_test_dir("activity-profile");
        let cfg = config::parse_config(
            r#"(dfl 1)
            (set :models ((fast "provider/shared") (default "provider/shared")
                          (smart "provider/shared" "high")))
            (set :agent-vars (model "default" thinking "low"))"#,
        )
        .unwrap();
        let cfg = config::evaluate(&cfg).unwrap();
        let source = r#"(dfl 1)
            (agent inherited) (agent reviewer :model smart) (agent custom :model ("smart" "max"))
            (parallel (run inherited "default · low") (run audit reviewer "smart · high")
                      (run verify reviewer "smart · high") (run custom "smart · max"))"#;
        let file = root.join("activity.dfl");
        fs::write(&file, source).unwrap();
        let mut program = crate::check_source(source).unwrap();
        crate::interp::run_program_from_file_with_config(
            &program,
            &root,
            &mut Probe,
            None,
            &file,
            &cfg.models,
            &cfg.agent_vars,
        )
        .unwrap();
        fs::remove_dir_all(root).unwrap();

        let agent = &mut program.agents[0];
        assert_eq!(activity_profile(agent), None);
        agent.resolved_profile = Some("fast".into());
        assert_eq!(activity_profile(agent).as_deref(), Some("fast"));
        agent.resolved_profile = None;
        agent.vars.thinking = Some("off".into());
        assert_eq!(activity_profile(agent).as_deref(), Some("off"));
    }

    #[test]
    fn exit_stats_count_failed_calls_by_agent_and_exclude_shells() {
        let root = status_test_dir("exit-stats").canonicalize().unwrap();
        let program = crate::parser::parse_program(
            r#"(dfl 1)
            (agent z) (agent a)
            (shell "true")
            (run first z "one") (run a "two") (run last z "fail")"#,
        )
        .unwrap();
        let mut runner = SubprocessRunner::new(
            Some(r#"test "$DFL_AGENT_PROMPT" != fail"#.into()),
            Some(root.join("logs")),
        )
        .with_output_format(OutputFormat::Exec);
        assert_eq!(runner.exit_stats(), ExitStats::default());
        crate::interp::run_program(&program, &root, &mut runner).unwrap_err();
        let stats = runner.exit_stats();
        assert_eq!((stats.steps, stats.steps_ok, stats.steps_failed), (4, 3, 1));
        assert_eq!(stats.agents.len(), 2);
        assert_eq!(stats.agents[0].name, "z");
        assert_eq!(stats.agents[0].calls, 2);
        assert_eq!(stats.agents[0].first_step, 2);
        assert_eq!(stats.agents[0].tokens, None);
        assert_eq!(stats.agents[0].cost, None);
        assert_eq!(stats.agents[1].name, "a");
        assert_eq!(stats.workspace.as_ref(), Some(&root));
        assert_eq!(stats.logs, Some(root.join("logs").join(&runner.run_id)));
        assert_eq!(
            stats.run_dir,
            Some(root.join(".dfl/runs").join(&runner.run_id))
        );
        assert_eq!(stats, runner.exit_stats());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn exit_stats_keep_partial_usage_and_freeze_on_interruption() {
        let runner = SubprocessRunner::new(None, None).with_output_format(OutputFormat::Exec);
        let mut state = runner.state.lock().unwrap();
        state.started = Some(Instant::now());
        let mut agent = AgentExitStats::default();
        for (step, tokens) in [(5, 20), (1, 10)] {
            let stats = PiStats {
                total_tokens: tokens,
                cost_reported: true,
                cost_total: 0.25,
                ..Default::default()
            };
            state.pi_stats.merge(&stats).unwrap();
            agent.record(step, Duration::from_secs(2), Some(&stats));
        }
        agent.record(6, Duration::from_secs(1), None);
        state.agents.insert("test".into(), agent);
        drop(state);
        runner.finish_run(&Err(Error::interrupted("stopped")));
        let stats = runner.exit_stats();
        assert_eq!(stats.pi_stats.total_tokens, 30);
        let agent = &stats.agents[0];
        assert_eq!((agent.calls, agent.first_step), (3, 1));
        assert_eq!(agent.duration, Duration::from_secs(5));
        assert_eq!((agent.tokens, agent.cost), (Some(30), Some(0.5)));
        assert_eq!(stats, runner.exit_stats());
    }

    #[test]
    fn gate_status_is_specific_to_the_invocation() {
        let runner = SubprocessRunner::new(None, None).with_output_format(OutputFormat::Exec);
        assert_eq!(runner.gate_status(), None);
        runner.gate_stopped("waiting");
        let resumed = SubprocessRunner::new(None, None)
            .for_resume(&runner.run_id)
            .with_output_format(OutputFormat::Exec);
        assert_eq!(resumed.gate_status(), None);
        resumed.gate_stopped("rejected");
        assert_eq!(runner.gate_status(), Some("waiting"));
        assert_eq!(resumed.gate_status(), Some("rejected"));
    }

    #[cfg(unix)]
    #[test]
    fn resumed_log_append_rejects_redirected_external_directory() {
        let root = status_test_dir("redirected-logs").canonicalize().unwrap();
        let logs = root.join("logs");
        let dir = logs.join("run-1");
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("run.jsonl");
        fs::write(&log, "{\"type\":\"run_start\"}\n").unwrap();
        let runner = SubprocessRunner::new(None, Some(logs))
            .for_resume("run-1")
            .with_output_format(OutputFormat::Exec);
        runner.start_run().unwrap();
        let events = fs::read_to_string(&log).unwrap();
        assert!(events.starts_with("{\"type\":\"run_start\"}\n"));
        assert!(events.contains("\"run_resume\""));

        let outside = root.join("outside");
        fs::create_dir(&outside).unwrap();
        let target = outside.join("run.jsonl");
        fs::write(&target, "safe").unwrap();
        fs::rename(&dir, root.join("original")).unwrap();
        std::os::unix::fs::symlink(&outside, &dir).unwrap();
        let result = runner.append_line(&log, "{}");
        assert_eq!(fs::read_to_string(target).unwrap(), "safe");
        let err = result.unwrap_err();
        assert!(err.message.contains("log"), "{err}");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn external_log_root_allows_aliases_but_not_escaped_run_directories() {
        use std::os::unix::fs::symlink;

        let root = status_test_dir("log-aliases");
        let logs = root.join("logs");
        let alias = root.join("alias");
        fs::create_dir_all(logs.join("original")).unwrap();
        symlink("logs", &alias).unwrap();
        symlink("original", logs.join("run-1")).unwrap();
        let resume = || {
            SubprocessRunner::new(None, Some(alias.clone()))
                .for_resume("run-1")
                .with_output_format(OutputFormat::Exec)
        };
        let runner = resume();
        runner.start_run().unwrap();
        runner
            .append_line(&alias.join("run-1/run.jsonl"), "{}")
            .unwrap();
        assert!(fs::read_to_string(logs.join("original/run.jsonl"))
            .unwrap()
            .ends_with("{}\n"));

        let target = root.join("run.jsonl");
        fs::write(&target, "safe").unwrap();
        fs::remove_file(logs.join("run-1")).unwrap();
        symlink("..", logs.join("run-1")).unwrap();
        assert!(resume()
            .start_run()
            .unwrap_err()
            .message
            .contains("outside"));
        assert_eq!(fs::read_to_string(target).unwrap(), "safe");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn isolated_steps_drop_inherited_git_routing() {
        use std::os::unix::fs::PermissionsExt;

        // Seed the parent environment without changing other tests' environment.
        const CHILD: &str = "DFL_TEST_GIT_ROUTING";
        if env::var_os(CHILD).is_none() {
            let home = status_test_dir("git-routing-home");
            let child = Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "runner::tests::isolated_steps_drop_inherited_git_routing",
                ])
                .env(CHILD, "1")
                .env("CODEX_HOME", &home)
                .env("GIT_CEILING_DIRECTORIES", "/inherited")
                .env("GIT_DIR", "original")
                .env("GIT_COMMON_DIR", "common")
                .env("GIT_WORK_TREE", "work")
                .env("GIT_INDEX_FILE", "index")
                .env("GIT_OBJECT_DIRECTORY", "objects")
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", "alternate")
                .env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", "core.worktree")
                .env("GIT_CONFIG_VALUE_0", "original")
                .env("GIT_AUTHOR_NAME", "author")
                .output()
                .unwrap();
            fs::remove_dir_all(home).unwrap();
            assert!(child.status.success(), "{child:?}");
            return;
        }
        let root = status_test_dir("git-routing").canonicalize().unwrap();
        let run = root.join("run");
        let dirs = RunDirs {
            workspace: run.join("workspace"),
            tmp_dir: run.join("tmp"),
            artifacts_dir: run.join("artifacts"),
            run_dir: run,
        };
        let nested = dirs.workspace.join("sub");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir(&dirs.tmp_dir).unwrap();
        let probe = r#"printf '%s\n' "${GIT_DIR-}${GIT_COMMON_DIR-}${GIT_WORK_TREE-}${GIT_INDEX_FILE-}${GIT_OBJECT_DIRECTORY-}${GIT_ALTERNATE_OBJECT_DIRECTORIES-}${GIT_CONFIG_COUNT-}${GIT_CONFIG_KEY_0-}${GIT_CONFIG_VALUE_0-}:$GIT_AUTHOR_NAME:$GIT_CEILING_DIRECTORIES""#;
        let expected = format!(":author:{}\n", dirs.run_dir.display());
        let bash = BashRequest {
            step_id: "bash".into(),
            step_addr: "bash",
            name: Some("check"),
            command: probe,
            env: &[],
            workspace: &nested,
            run_dirs: &dirs,
            run_id: "test",
            timeout: Duration::from_secs(5),
        };
        let ordinary = step_command("sh", &root, &dirs)
            .args(["-c", probe])
            .output()
            .unwrap();
        assert_eq!(
            ordinary.stdout,
            b"originalcommonworkindexobjectsalternate1core.worktreeoriginal:author:/inherited\n"
        );
        assert_eq!(
            run_unlogged_bash(&bash).unwrap().unwrap(),
            expected.as_bytes()
        );
        let shell = SubprocessRunner::new(Some(format!("{probe} >>seen")), None);
        shell.configure_run(&dirs);
        assert_eq!(shell.run_bash(&bash).unwrap().unwrap(), expected.as_bytes());
        let bin = root.join("adapter");
        fs::write(&bin, format!(r#"#!/bin/sh
{probe} >>seen
case "$1" in
    mcp) echo '[]' ;;
    app-server) read -r line; echo '{{"id":1,"result":{{}}}}'
          read -r line; read -r line; echo '{{"id":2,"result":{{"thread":{{"id":"t"}}}}}}'
          read -r line; echo '{{"id":3,"result":{{"turn":{{"id":"u"}}}}}}'
          echo '{{"method":"turn/completed","params":{{"threadId":"t","turn":{{"id":"u","status":"completed"}}}}}}' ;;
    *) printf '%s\n' '{{"type":"session","id":"pi-id"}}' '{{"type":"agent_settled","aborted":false}}' ;;
esac
"#)).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        let tokens = vec![bin.display().to_string()];
        let agent = crate::parser::parse_program(r#"(dfl 1) (agent test) (run test "task")"#)
            .unwrap()
            .agents
            .remove(0);
        for runner in [
            shell,
            SubprocessRunner::pi(tokens.clone(), Some(root.join("pi"))).unwrap(),
            SubprocessRunner::codex(tokens, Some(root.join("codex"))).unwrap(),
        ] {
            runner.configure_run(&dirs);
            runner.run(&agent, &nested).unwrap();
        }
        // External shell, Pi, Codex MCP discovery and Codex app-server.
        assert_eq!(
            fs::read_to_string(nested.join("seen")).unwrap(),
            expected.repeat(4)
        );

        fs::create_dir(&dirs.artifacts_dir).unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            step_command("git", &nested, &dirs)
                .current_dir(cwd)
                .args(args)
                .output()
                .unwrap()
        };
        for repo in [&root, &dirs.workspace] {
            assert!(git(repo, &["init", "-q", "--template="]).status.success());
        }
        let discover = |cwd: &Path| git(cwd, &["rev-parse", "--show-toplevel"]);
        assert_eq!(
            discover(&nested).stdout,
            format!("{}\n", dirs.workspace.display()).as_bytes()
        );
        fs::remove_dir_all(dirs.workspace.join(".git")).unwrap();
        for path in [&nested, &dirs.tmp_dir, &dirs.artifacts_dir] {
            assert!(!discover(path).status.success(), "{}", path.display());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn live_usage_combines_committed_and_active_token_breakdowns() {
        let mut state = RunnerState::default();
        state.pi_stats.input_tokens = 20;
        state.pi_stats.output_tokens = 2;
        state.pi_stats.cache_read_tokens = 8;
        state.pi_stats.total_tokens = 30;
        state.live_stats.insert(
            1,
            PiStats {
                input_tokens: 10,
                output_tokens: 4,
                cache_read_tokens: 5,
                total_tokens: 19,
                ..PiStats::default()
            },
        );
        let usage = SubprocessRunner::status_usage_from(&state);
        assert_eq!(
            (
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_tokens
            ),
            (30, 6, 13)
        );
        assert_eq!(usage.total_tokens, 49);
        assert!(!usage.cost_reported);
    }

    #[test]
    fn live_usage_never_shows_a_partial_sum_on_overflow() {
        let mut state = RunnerState::default();
        state.pi_stats.total_tokens = 1;
        let committed = SubprocessRunner::status_usage_from(&state);
        state.live_stats.insert(
            1,
            PiStats {
                total_tokens: u64::MAX - 1,
                cost_total: 0.25,
                cost_reported: true,
                ..PiStats::default()
            },
        );
        let valid = SubprocessRunner::status_usage_from(&state);
        assert_eq!(valid.total_tokens, u64::MAX);
        assert_eq!(valid.cost_total, 0.25);
        state.live_stats.insert(
            2,
            PiStats {
                total_tokens: 1,
                ..PiStats::default()
            },
        );
        assert_eq!(SubprocessRunner::status_usage_from(&state), committed);
        state.live_stats.remove(&2);
        assert_eq!(SubprocessRunner::status_usage_from(&state), valid);
    }

    #[test]
    fn stats_wrap_without_losing_usage_or_cost() {
        let stats = PiStats {
            tools: 11,
            turns: 10,
            total_tokens: 63600,
            cost_reported: true,
            cost_total: 0.123,
            ..Default::default()
        };
        let plain = format_pi_stats_line(&stats, None);
        assert_eq!(format_pi_stats_line(&stats, Some(120)), plain);
        for width in [24, 80] {
            let wrapped = format_pi_stats_line(&stats, Some(width));
            assert!(wrapped.lines().all(|l| l.chars().count() <= width));
            assert!(wrapped.split_whitespace().eq(plain.split_whitespace()));
            assert!(wrapped.ends_with("$0.123"));
        }
    }

    #[test]
    fn external_retries_are_rejected_before_launch_and_in_preview() {
        let mut agent = crate::parser::parse_program(r#"(dfl 1) (agent test) (run test "task")"#)
            .unwrap()
            .agents
            .remove(0);
        agent.retries = 1;
        let external = SubprocessRunner::new(Some("exit 1".into()), None);
        let preview = DryRunRunner::new(None);
        for runner in [&external as &dyn AgentRunner, &preview] {
            let err = runner.run(&agent, Path::new(".")).unwrap_err();
            assert!(err.message.contains(":retries") && err.message.contains("external"));
        }
    }

    #[test]
    fn shell_quotes_paths_with_spaces_and_metacharacters() {
        assert_eq!(shell_quote("/tmp/work"), "/tmp/work");
        assert_eq!(shell_quote("/tmp/work space"), "'/tmp/work space'");
        for action in ["resume", "gate", "apply", "diff"] {
            assert_eq!(
                recovery_command(action, "123", Path::new("/tmp/work space")),
                format!("dfl {action} 123 --workspace '/tmp/work space'")
            );
        }
        assert_eq!(shell_quote("/tmp/a'b"), "'/tmp/a'\\''b'");
        assert_eq!(shell_quote("/tmp/a$b"), "'/tmp/a$b'");
    }

    fn status_test_dir(name: &str) -> PathBuf {
        let path = env::temp_dir().join(format!("dfl-runner-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn shortens_workspace_paths_for_status_footer() {
        let home = Path::new("/home/user");
        assert_eq!(
            shorten_workspace_with_home(Path::new("/home/user/code/dfl"), Some(home)),
            "~/code/dfl"
        );
        assert_eq!(
            shorten_workspace_with_home(
                Path::new("/home/user/projects/company/dfl-monorepo/services/api"),
                Some(home)
            ),
            "…/services/api"
        );
        let long = shorten_workspace_with_home(
            Path::new("/srv/data/very-long-repository-component-name"),
            Some(home),
        );
        assert!(long.starts_with("…/…"), "{long:?}");
        assert!(
            long.chars().count() <= WORKSPACE_STATUS_MAX_CHARS,
            "{long:?}"
        );
        assert!(long.ends_with("component-name"), "{long:?}");
    }

    #[test]
    fn shortens_long_git_branches_in_the_middle() {
        assert_eq!(shorten_branch("main"), "main");
        assert_eq!(shorten_branch("fix/12345"), "fix/12345");
        assert_eq!(
            shorten_branch("feature/implement-status-line"),
            "feature/…status-line"
        );
        let shortened = shorten_branch("a-very-long-branch-name-without-slashes");
        assert!(shortened.chars().count() <= BRANCH_STATUS_MAX_CHARS);
        assert!(shortened.contains('…'));
    }

    #[test]
    fn detects_git_branch_from_workspace_or_parent() {
        let root = status_test_dir("git-branch");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".git/HEAD"), "ref: refs/heads/feature/status\n").unwrap();
        let nested = root.join("nested/work");
        fs::create_dir_all(&nested).unwrap();
        assert_eq!(git_branch(&nested).as_deref(), Some("feature/status"));

        fs::write(
            root.join(".git/HEAD"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        assert_eq!(git_branch(&root).as_deref(), Some("0123456"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ignores_oversized_git_metadata() {
        let root = status_test_dir("git-large");
        fs::create_dir(root.join("actual-git")).unwrap();
        let head = root.join("actual-git/HEAD");
        let pointer = root.join(".git");
        let padding = " ".repeat(65536);
        fs::write(&head, "ref: refs/heads/main\n").unwrap();
        fs::write(&pointer, format!("gitdir: actual-git\n{padding}")).unwrap();
        assert_eq!(git_branch(&root), None);
        fs::write(&pointer, "gitdir: actual-git\n").unwrap();
        fs::write(&head, format!("ref: refs/heads/main\n{padding}")).unwrap();
        assert_eq!(git_branch(&root), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn detects_git_branch_from_worktree_gitdir_file() {
        let root = status_test_dir("git-worktree");
        let worktree_git = root.join("actual-git");
        fs::create_dir_all(&worktree_git).unwrap();
        fs::write(worktree_git.join("HEAD"), "ref: refs/heads/worktree\n").unwrap();
        let work = root.join("work");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join(".git"), "gitdir: ../actual-git\n").unwrap();
        assert_eq!(git_branch(&work).as_deref(), Some("worktree"));
        let _ = fs::remove_dir_all(&root);
    }
}
