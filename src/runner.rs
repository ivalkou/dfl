//! Agent runner implementations for the CLI.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::adapters::pi::{agent_flags, format_pi_argv, PiAdapter, PiStats};
use crate::ast::{AgentPath, AgentSpec};
use crate::console;
use crate::error::{Error, Result};
use crate::interp::{new_run_id, resolve_agent_path, AgentRunner, RunDirs};

#[derive(Default)]
pub struct DryRunRunner {
    pub pi_tokens: Option<Vec<String>>,
    next_step: AtomicUsize,
}

impl DryRunRunner {
    pub fn new(pi_tokens: Option<Vec<String>>) -> Self {
        Self {
            pi_tokens,
            next_step: AtomicUsize::new(0),
        }
    }
}

impl AgentRunner for DryRunRunner {
    fn is_dry_run(&self) -> bool {
        true
    }

    fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<()> {
        let flags = match &self.pi_tokens {
            Some(tokens) => Some((tokens, agent_flags(tokens, agent)?)),
            None => None,
        };
        let step = self.next_step.fetch_add(1, Ordering::SeqCst) + 1;
        let mut lines = Vec::new();
        lines.push(format!(
            "[dry-run] agent={} workspace={} step={}",
            agent.name,
            workspace.display(),
            step
        ));
        if let Some((tokens, flags)) = flags {
            lines.push(format!(
                "  pi argv: {} -- <prompt>",
                format_pi_argv(&tokens[0], &flags)
            ));
        }
        if !agent.reads.is_empty() {
            lines.push(format!(
                "  reads:  {}",
                agent
                    .reads
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if let Some(system_prompt) = &agent.system_prompt {
            lines.push(format!(
                "  system prompt: {}",
                system_prompt.lines().next().unwrap_or("")
            ));
        }
        if let Some(instructions) = &agent.instructions {
            lines.push(format!(
                "  instructions: {}",
                instructions.lines().next().unwrap_or("")
            ));
        }
        if let Some(model) = &agent.vars.model {
            lines.push(format!("  model: {model}"));
        }
        if let Some(thinking) = &agent.vars.thinking {
            lines.push(format!("  thinking: {thinking}"));
        }
        if !agent.writes.is_empty() {
            lines.push(format!(
                "  writes: {}",
                agent
                    .writes
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if let Some(tools) = &agent.tools {
            if tools.is_empty() {
                lines.push("  tools:  (none)".to_string());
            } else {
                lines.push(format!("  tools:  {}", tools.join(", ")));
            }
        }
        if !agent.exclude_tools.is_empty() {
            lines.push(format!(
                "  exclude tools: {}",
                agent.exclude_tools.join(", ")
            ));
        }
        if let Some(mcp) = &agent.mcp {
            if mcp.is_empty() {
                lines.push("  mcp:    (none)".to_string());
            } else {
                lines.push(format!("  mcp:    {}", mcp.join(", ")));
            }
        }
        if let Some(skills) = &agent.skills {
            if skills.is_empty() {
                lines.push("  skills: (none)".to_string());
            } else {
                lines.push(format!("  skills: {}", agent.resolved_skills.join(", ")));
            }
        }
        if !agent.pi_flags.is_empty() {
            lines.push(format!("  pi flags: {}", agent.pi_flags.join(" ")));
        }
        lines.push(format!(
            "  prompt: {}",
            agent.prompt.lines().next().unwrap_or("")
        ));
        console::stdout_block(&lines.join("\n"));
        Ok(())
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
/// passed as `DFL_STEP_LOG` for external commands; the native pi adapter
/// writes its JSONL stream there directly.
#[derive(Clone)]
enum RunnerCommand {
    Shell(String),
    Pi(PiAdapter),
}

#[derive(Default)]
struct RunnerState {
    run_dirs: Option<RunDirs>,
    next_step: usize,
    steps_ok: usize,
    pi_steps: usize,
    pi_stats: PiStats,
    run_log: Option<PathBuf>,
    started: Option<Instant>,
}

pub struct SubprocessRunner {
    command: Option<RunnerCommand>,
    pub log_dir: Option<PathBuf>,
    log_base: Option<PathBuf>,
    run_id: String,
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
            state: Mutex::new(RunnerState::default()),
            write_lock: Mutex::new(()),
        }
    }

    pub fn pi(tokens: Vec<String>, log_dir: Option<PathBuf>) -> Result<Self> {
        let adapter = PiAdapter::new(tokens)?;
        Ok(Self {
            command: Some(RunnerCommand::Pi(adapter)),
            log_dir,
            log_base: None,
            run_id: new_run_id(),
            state: Mutex::new(RunnerState::default()),
            write_lock: Mutex::new(()),
        })
    }

    /// Confines the log root (and its per-run subdirectory) to `base`.
    pub fn confine_log_to(mut self, base: PathBuf) -> Self {
        self.log_base = Some(base);
        self
    }

    fn configured_command(&self) -> Result<RunnerCommand> {
        self.command.clone().ok_or_else(|| {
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

    fn prepare_run(&self) -> Result<()> {
        if self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .run_log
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
        let run_log = dir.join("run.jsonl");
        let line = format!(
            "{{\"type\":\"run_start\",\"ts\":{},\"run_id\":{},\"pid\":{},\"log_dir\":{}}}",
            unix_millis(),
            json_string(&self.run_id),
            std::process::id(),
            json_string(&dir.display().to_string())
        );
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.run_log.is_some() {
            return Ok(());
        }
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&run_log)
            .map_err(|err| {
                Error::runtime(
                    format!("failed to create log '{}': {err}", run_log.display()),
                    None,
                )
            })?;
        writeln!(file, "{line}").map_err(|err| {
            Error::runtime(
                format!("failed to write log '{}': {err}", run_log.display()),
                None,
            )
        })?;
        state.run_log = Some(run_log);
        drop(state);
        console::stdout_line(&format!(
            "[dfl] run_id={} logs={}",
            self.run_id,
            dir.display()
        ));
        Ok(())
    }

    fn prepare_step(&self, kind: &str) -> Result<(usize, PathBuf, PathBuf)> {
        self.prepare_run()?;
        let dir = self.run_dir()?;
        let (step, run_log) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.next_step += 1;
            let step = state.next_step;
            let run_log = state.run_log.clone().expect("run_log is initialized above");
            (step, run_log)
        };
        let step_log = dir.join(format!("{step:03}-{kind}.jsonl"));
        Self::create_step_logs(&step_log)?;
        Ok((step, run_log, step_log))
    }

    fn create_log_file(path: &Path) -> Result<()> {
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path)
            .map(|_| ())
            .map_err(|err| {
                Error::runtime(
                    format!("failed to create log '{}': {err}", path.display()),
                    None,
                )
            })
    }

    fn create_step_logs(step_log: &Path) -> Result<()> {
        let stderr_log = Self::stderr_log_path(step_log);
        Self::create_log_file(step_log)?;
        Self::create_log_file(&stderr_log)
    }

    fn append_line(&self, path: &Path, line: &str) -> Result<()> {
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut file = OpenOptions::new()
            .create(false)
            .append(true)
            .open(path)
            .map_err(|err| {
                Error::runtime(
                    format!("failed to open log '{}': {err}", path.display()),
                    None,
                )
            })?;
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

    fn spawn_shell(
        command: &str,
        workspace: &Path,
        envs: &[(String, String)],
        what: &str,
    ) -> Result<()> {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(command).current_dir(workspace);
        for (key, value) in envs {
            cmd.env(key, value);
        }
        let status = cmd
            .status()
            .map_err(|err| Error::runtime(format!("failed to start {what} via sh: {err}"), None))?;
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
    fn log_step_end(
        &self,
        run_log: &Path,
        run_id: &str,
        step: usize,
        kind: &str,
        step_log: &Path,
        duration_ms: u128,
        result: &Result<()>,
    ) -> Result<()> {
        let error = match result {
            Ok(()) => "null".to_string(),
            Err(err) => json_string(&err.message),
        };
        let line = format!(
            "{{\"type\":\"step_end\",\"ts\":{},\"run_id\":{},\"step\":{},\"kind\":{},\"ok\":{},\"duration_ms\":{},\"step_log\":{},\"error\":{}}}",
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
}

impl AgentRunner for SubprocessRunner {
    fn run_id(&self) -> Option<&str> {
        Some(self.run_id.as_str())
    }

    fn configure_run(&self, dirs: &RunDirs) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.run_dirs = Some(dirs.clone());
    }

    fn start_run(&self) -> Result<()> {
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.started.get_or_insert_with(Instant::now);
        }
        self.prepare_run()
    }

    fn finish_run(&self, result: &Result<()>) {
        let (steps, steps_ok, started, run_dirs, pi_steps, pi_stats) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (
                state.next_step,
                state.steps_ok,
                state.started,
                state.run_dirs.clone(),
                state.pi_steps,
                state.pi_stats.clone(),
            )
        };
        let steps_failed = steps.saturating_sub(steps_ok);
        let duration = started.map(|at| at.elapsed()).unwrap_or_default();
        let status = if result.is_ok() { "ok" } else { "failed" };
        let mut line = format!(
            "[dfl] done {status} run_id={} steps={steps} ok={steps_ok} failed={steps_failed} duration={}",
            self.run_id,
            console::format_duration(duration)
        );
        if let Ok(logs) = self.run_dir() {
            line.push_str(&format!(" logs={}", logs.display()));
        }
        if let Some(dirs) = run_dirs {
            line.push_str(&format!(" artifacts={}", dirs.artifacts_dir.display()));
        }
        console::stdout_line(&line);
        if pi_steps > 0 {
            console::stdout_line(&format_pi_stats_line(&pi_stats));
        }
    }

    fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<()> {
        let command = self.configured_command()?;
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
        let (step, run_log, step_log) = self.prepare_step("agent")?;
        let run_dir = self.run_dir()?;
        let step_log_text = step_log.display().to_string();
        let skills_log = agent
            .skills
            .as_ref()
            .map(|_| agent.resolved_skills.as_slice());
        let start_line = format!(
            "{{\"type\":\"step_start\",\"ts\":{},\"run_id\":{},\"step\":{},\"kind\":\"agent\",\"agent\":{},\"workspace\":{},\"prompt\":{},\"system_prompt\":{},\"instructions\":{},\"model\":{},\"thinking\":{},\"tools\":{},\"exclude_tools\":{},\"mcp\":{},\"skills\":{},\"reads\":{},\"writes\":{},\"step_log\":{}}}",
            unix_millis(),
            json_string(&self.run_id),
            step,
            json_string(&agent.name),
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
        let mut step_start_line = format!(
            "[dfl] step {step} start agent={} workspace={}",
            agent.name,
            workspace.display()
        );
        if let Some(model) = &agent.vars.model {
            step_start_line.push_str(&format!(" model={model}"));
        }
        if let Some(thinking) = &agent.vars.thinking {
            step_start_line.push_str(&format!(" thinking={thinking}"));
        }
        console::stdout_line(&step_start_line);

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
        let result = match &command {
            RunnerCommand::Shell(command) => Self::spawn_shell(
                command,
                workspace,
                &envs,
                &format!("agent '{}'", agent.name),
            ),
            RunnerCommand::Pi(adapter) => {
                let stderr_log = Self::stderr_log_path(&step_log);
                let mut stats = PiStats::default();
                let result = adapter.run_agent(
                    step,
                    agent,
                    &reads,
                    &writes,
                    workspace,
                    &run_dirs,
                    &envs,
                    &step_log,
                    &stderr_log,
                    &mut stats,
                );
                pi_step_stats = Some(stats);
                result
            }
        };
        let duration = started.elapsed();
        let duration_ms = duration.as_millis();
        let log_result = self.log_step_end(
            &run_log,
            &self.run_id,
            step,
            "agent",
            &step_log,
            duration_ms,
            &result,
        );
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if result.is_ok() {
                state.steps_ok += 1;
            }
            if let Some(stats) = pi_step_stats {
                state.pi_steps += 1;
                state.pi_stats.merge(&stats);
            }
        }
        console::stdout_line(&format!(
            "[dfl] step {step} {} agent={} duration={}",
            if result.is_ok() { "ok" } else { "failed" },
            agent.name,
            console::format_duration(duration)
        ));
        log_result?;
        result
    }
}

fn format_pi_stats_line(stats: &PiStats) -> String {
    let mut line = format!(
        "[dfl] stats: tools={} errors={} turns={} tokens={} (in {}, out {}, cache {})",
        stats.tools,
        stats.tool_errors,
        stats.turns,
        console::format_count(stats.total_tokens),
        console::format_count(stats.input_tokens),
        console::format_count(stats.output_tokens),
        console::format_count(stats.cache_read_tokens)
    );
    if stats.cost_reported {
        line.push_str(&format!(" cost={}", console::format_cost(stats.cost_total)));
    }
    line
}

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn json_string_array(values: &[String]) -> String {
    let items: Vec<String> = values.iter().map(|value| json_string(value)).collect();
    format!("[{}]", items.join(","))
}

fn json_optional_list(values: Option<&[String]>) -> String {
    match values {
        None => "null".to_string(),
        Some(values) => json_string_array(values),
    }
}

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
