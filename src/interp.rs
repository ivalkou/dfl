//! DFL interpreter: AST traversal, agent execution, and predicate evaluation.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::ast::{
    is_valid_param_name, parse_template, skill_name_reference, AgentPath, AgentSpec, AgentVars,
    Expr, ExprKind, Locator, LocatorKind, ModelProfiles, Params, Program, Stmt, StmtKind,
    TemplatePart,
};
use crate::cancel;
use crate::contracts::Checks;
use crate::error::{Error, Result};
use crate::isolation;
use crate::journal::RetryTurn;
use crate::journal::{
    extend_addr, Journal, JournalMeta, JournalSetup, LeafOutcome, RunLock, JOURNAL_FILE,
};
use crate::progress;
use crate::report::{self, json_optional_string, json_string, OutputFormat};
use crate::sexp::Span;
use crate::validate::{has_parent_component, validate_for_adapter};

mod for_in;
mod gate;

/// Run-scoped directories shared by the interpreter and the agent runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunDirs {
    /// Owning workspace internally; runners receive the execution workspace.
    pub workspace: PathBuf,
    /// `<program_workspace>/.dfl/runs/<run_id>`
    pub run_dir: PathBuf,
    /// `<run_dir>/artifacts`
    pub artifacts_dir: PathBuf,
    /// `<run_dir>/tmp`
    pub tmp_dir: PathBuf,
}

static RUN_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn new_run_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{millis}-{}-{seq}", std::process::id())
}

/// A resolved shell statement passed to the runner.
pub struct BashRequest<'a> {
    pub step_id: String,
    pub step_addr: &'a str,
    pub name: Option<&'a str>,
    pub command: &'a str,
    pub env: &'a [(String, String)],
    pub workspace: &'a Path,
    pub run_dirs: &'a RunDirs,
    pub run_id: &'a str,
    pub timeout: Duration,
}

/// A resolved run-script statement passed to the runner.
pub struct ScriptRequest<'a> {
    pub step_id: String,
    pub step_addr: &'a str,
    pub name: Option<&'a str>,
    pub interpreter: Option<&'a str>,
    pub script: &'a Path,
    pub args: &'a [String],
    pub env: &'a [(String, String)],
    pub workspace: &'a Path,
    pub run_dirs: &'a RunDirs,
    pub run_id: &'a str,
    pub timeout: Duration,
}

pub trait AgentRunner: Send + Sync {
    /// Append a structured document violation independently of adapter steps.
    fn contract_error(&self, _event: &str) -> Result<()> {
        Ok(())
    }

    /// Codex ignores Pi tool and extension settings when applying MCP policy.
    fn uses_codex(&self) -> bool {
        false
    }

    /// Mock tests omit adapter skills and schedule parallel branches in source order.
    fn is_mock(&self) -> bool {
        false
    }

    /// In dry-run mode the interpreter does not verify output files.
    fn is_dry_run(&self) -> bool {
        false
    }

    /// Mode simulated by dry runs and test suites without creating a checkout.
    fn simulated_isolation(&self) -> bool {
        false
    }

    /// Effective global timeout for shell and script statements.
    fn bash_timeout(&self) -> Duration {
        crate::config::DEFAULT_BASH_TIMEOUT
    }

    /// Execute a shell statement, returning raw stdout bytes when `name` is set.
    fn run_bash(&self, bash: &BashRequest<'_>) -> Result<Option<Vec<u8>>> {
        if self.is_dry_run() {
            return Ok(None);
        }
        crate::runner::run_unlogged_bash(bash)
    }

    /// Execute a run-script statement, returning raw stdout bytes when `name` is set.
    fn run_script(&self, script: &ScriptRequest<'_>) -> Result<Option<Vec<u8>>> {
        if self.is_dry_run() {
            return Ok(None);
        }
        crate::runner::run_unlogged_script(script)
    }

    /// Optional run id owned by the runner; the interpreter uses it to make
    /// run directories match the runner's logs.
    fn run_id(&self) -> Option<&str> {
        None
    }

    /// Console output format for interpreter events (text by default).
    fn output_format(&self) -> OutputFormat {
        OutputFormat::Text
    }

    /// Called once before program statements are executed.
    fn configure_run(&self, _dirs: &RunDirs) {}

    /// Records the canonical base workspace for the current invocation.
    fn configure_base_workspace(&self, _base: &Path) {}

    /// Records whether the current invocation has a resumable run journal.
    fn configure_resumable(&self, _resumable: bool) {}

    /// Called after `configure_run` and before the first statement.
    fn start_run(&self) -> Result<()> {
        Ok(())
    }

    /// Called once after the program finishes (successfully or with an error).
    fn finish_run(&self, _result: &Result<()>) {}

    fn gate_pending(&self, _request: &crate::journal::GateRequest) {}

    fn gate_resolved(
        &self,
        _request: &crate::journal::GateRequest,
        _decision: &crate::journal::GateDecision,
    ) {
    }

    fn gate_stopped(&self, _status: &str) {}

    /// Supply a synchronous decision in an isolated test instead of suspending.
    fn mock_gate(
        &self,
        _request: &crate::journal::GateRequest,
        _workspace: &Path,
    ) -> Result<crate::journal::GateDecision> {
        Err(Error::runtime("gate requires a resumable run", None))
    }

    /// None delegates the child workflow to the interpreter as usual.
    fn mock_file(&self, _path: &str, _workspace: &Path) -> Result<Option<String>> {
        Ok(None)
    }

    fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<Option<String>>;

    /// Run with the effective output name, keeping the agent's identity intact.
    fn run_with_name(
        &self,
        agent: &AgentSpec,
        workspace: &Path,
        _name: &str,
    ) -> Result<Option<String>> {
        self.run(agent, workspace)
    }
}

/// Runs a program using the resource root preserved by the loader. For complete
/// root-file cycle detection, use [`run_program_from_file`].
pub fn run_program(
    program: &Program,
    workspace: &Path,
    runner: &mut dyn AgentRunner,
) -> Result<()> {
    let params = Params::new();
    run_program_with_params(program, workspace, runner, &params)
}

pub fn run_program_with_prompt(
    program: &Program,
    workspace: &Path,
    runner: &mut dyn AgentRunner,
    external_prompt: Option<&str>,
) -> Result<()> {
    let mut params = Params::new();
    if let Some(prompt) = external_prompt {
        params.insert("prompt".to_string(), prompt.to_string());
    }
    run_program_with_params(program, workspace, runner, &params)
}

/// Runs a program with named parameters (the CLI `--prompt` flag is the
/// special `prompt` parameter).
pub fn run_program_with_params(
    program: &Program,
    workspace: &Path,
    runner: &mut dyn AgentRunner,
    params: &Params,
) -> Result<()> {
    let models = ModelProfiles::new();
    let defaults = AgentVars::default();
    run_program_with_source(
        program,
        workspace,
        runner,
        params,
        None,
        &models,
        &defaults,
        JournalMode::None,
    )
    .map(|_| ())
}

/// Runs a program loaded from `source_file`; the source file is included in
/// the active-file stack so direct and indirect self-includes are rejected
/// before any child body executes.
pub fn run_program_from_file(
    program: &Program,
    workspace: &Path,
    runner: &mut dyn AgentRunner,
    external_prompt: Option<&str>,
    source_file: &Path,
) -> Result<()> {
    let models = ModelProfiles::new();
    let defaults = AgentVars::default();
    run_program_from_file_with_config(
        program,
        workspace,
        runner,
        external_prompt,
        source_file,
        &models,
        &defaults,
    )
}

/// Like [`run_program_from_file`], with model profiles (`:models`) and
/// agent defaults from `init.dfl` (`:agent-vars`).
#[allow(clippy::too_many_arguments)]
pub fn run_program_from_file_with_config(
    program: &Program,
    workspace: &Path,
    runner: &mut dyn AgentRunner,
    external_prompt: Option<&str>,
    source_file: &Path,
    models: &ModelProfiles,
    default_vars: &AgentVars,
) -> Result<()> {
    let mut params = Params::new();
    if let Some(prompt) = external_prompt {
        params.insert("prompt".to_string(), prompt.to_string());
    }
    run_program_from_file_with_config_and_params(
        program,
        workspace,
        runner,
        &params,
        source_file,
        models,
        default_vars,
    )
}

/// Like [`run_program_from_file_with_config`], with named workflow params.
#[allow(clippy::too_many_arguments)]
pub fn run_program_from_file_with_config_and_params(
    program: &Program,
    workspace: &Path,
    runner: &mut dyn AgentRunner,
    params: &Params,
    source_file: &Path,
    models: &ModelProfiles,
    default_vars: &AgentVars,
) -> Result<()> {
    run_program_with_source(
        program,
        workspace,
        runner,
        params,
        Some(source_file),
        models,
        default_vars,
        JournalMode::None,
    )
    .map(|_| ())
}

/// Like [`run_program_from_file_with_config_and_params`], returning the root
/// program's `return` value, or `None` when no value was returned.
#[allow(clippy::too_many_arguments)]
pub fn run_program_from_file_with_config_and_params_captured(
    program: &Program,
    workspace: &Path,
    runner: &mut dyn AgentRunner,
    params: &Params,
    source_file: &Path,
    models: &ModelProfiles,
    default_vars: &AgentVars,
) -> Result<Option<String>> {
    run_program_with_source(
        program,
        workspace,
        runner,
        params,
        Some(source_file),
        models,
        default_vars,
        JournalMode::None,
    )
}

/// Like [`run_program_from_file_with_config_and_params`], but creates a
/// resumable run journal before executing the first statement.
#[allow(clippy::too_many_arguments)]
pub fn run_program_from_file_with_config_and_params_and_journal(
    program: &Program,
    workspace: &Path,
    runner: &mut dyn AgentRunner,
    params: &Params,
    source_file: &Path,
    models: &ModelProfiles,
    default_vars: &AgentVars,
    setup: JournalSetup,
) -> Result<()> {
    run_program_with_source(
        program,
        workspace,
        runner,
        params,
        Some(source_file),
        models,
        default_vars,
        JournalMode::Fresh(setup),
    )
    .map(|_| ())
}

/// Resumes a previously interrupted run using the launch context stored in
/// its journal.
pub fn resume_program_from_file(
    program: &Program,
    runner: &mut dyn AgentRunner,
    journal: Journal,
) -> Result<()> {
    let meta = journal.meta().clone();
    if runner.run_id() != Some(meta.run_id.as_str()) {
        return Err(Error::runtime(
            "resume runner does not match the journal run_id",
            None,
        ));
    }
    run_program_with_source(
        program,
        &meta.base_workspace,
        runner,
        &meta.params,
        Some(&meta.root),
        &meta.models,
        &meta.agent_vars,
        JournalMode::Resume(Box::new(journal)),
    )
    .map(|_| ())
}

enum JournalMode {
    None,
    Fresh(JournalSetup),
    Resume(Box<Journal>),
}

fn check_isolation(program: &Program, mode: Option<bool>, runner: &dyn AgentRunner) -> Result<()> {
    let isolated = mode.unwrap_or_else(|| runner.simulated_isolation());
    if program.isolate == Some(!isolated) {
        let requirement = if isolated {
            ":isolate #f requires direct execution"
        } else {
            ":isolate #t requires isolated execution"
        };
        return Err(Error::runtime(requirement, Some(program.span)));
    }
    Ok(())
}

fn normalize_base_workspace(workspace: &Path) -> Result<PathBuf> {
    let absolute = if workspace.is_absolute() {
        workspace.to_path_buf()
    } else {
        env::current_dir()
            .map_err(|err| {
                Error::runtime(
                    format!("failed to determine current directory: {err}"),
                    None,
                )
            })?
            .join(workspace)
    };
    let canonical = fs::canonicalize(&absolute).map_err(|err| {
        Error::runtime(
            format!(
                "working directory '{}' does not exist or is not a directory: {err}",
                absolute.display()
            ),
            None,
        )
    })?;
    if !canonical.is_dir() {
        return Err(Error::runtime(
            format!(
                "working directory '{}' does not exist or is not a directory",
                absolute.display()
            ),
            None,
        ));
    }
    Ok(canonical)
}

#[allow(clippy::too_many_arguments)]
fn run_program_with_source(
    program: &Program,
    workspace: &Path,
    runner: &mut dyn AgentRunner,
    params: &Params,
    source_file: Option<&Path>,
    models: &ModelProfiles,
    default_vars: &AgentVars,
    journal_mode: JournalMode,
) -> Result<Option<String>> {
    if program.library {
        return Err(Error::runtime(
            "cannot execute a library",
            Some(program.span),
        ));
    }
    let mode = match &journal_mode {
        JournalMode::Fresh(setup) => Some(setup.isolate),
        JournalMode::Resume(journal) => Some(journal.isolated()),
        JournalMode::None => None,
    };
    check_isolation(program, mode, runner)?;
    let isolated = mode.unwrap_or(false);
    validate_for_adapter(program, runner.uses_codex())?;
    for key in params.keys() {
        if !is_valid_param_name(key) {
            return Err(Error::validate(
                format!("invalid workflow parameter name '{key}'"),
                Some(program.span),
            ));
        }
    }
    let effective_params = resolve_runtime_params(program, params)?;
    let base_workspace = normalize_base_workspace(workspace)?;
    let program_workspace = resolve_program_workspace(program, &base_workspace)?;
    let run_id = runner
        .run_id()
        .map(str::to_owned)
        .unwrap_or_else(new_run_id);
    let run_rel = Path::new(".dfl").join("runs").join(&run_id);
    let run_dir = program_workspace.join(&run_rel);
    let artifacts_dir = run_dir.join("artifacts");
    let tmp_dir = run_dir.join("tmp");
    let rel_text = run_rel.to_string_lossy().into_owned();
    for dir in [&run_dir, &artifacts_dir, &tmp_dir] {
        let resolved = confined_path(
            &program_workspace,
            dir,
            &rel_text,
            Some(program.span),
            "run directory",
            isolated,
        )?;
        if isolated && resolved != *dir {
            return Err(Error::runtime(
                format!(
                    "isolated run directory '{}' must not be redirected",
                    dir.display()
                ),
                None,
            ));
        }
    }
    // Validate ownership before creating directories, repairing the tail or
    // writing a PID into a different run's lock file.
    if let JournalMode::Resume(journal) = &journal_mode {
        journal.check_log_dir(&run_dir)?;
        let expected_journal = fs::canonicalize(run_dir.join(JOURNAL_FILE)).map_err(|err| {
            Error::runtime(
                format!(
                    "failed to resolve run journal '{}': {err}",
                    run_dir.join(JOURNAL_FILE).display()
                ),
                None,
            )
        })?;
        let actual_journal = fs::canonicalize(journal.path()).map_err(|err| {
            Error::runtime(
                format!(
                    "failed to resolve run journal '{}': {err}",
                    journal.path().display()
                ),
                None,
            )
        })?;
        if expected_journal != actual_journal {
            return Err(Error::runtime(
                "run journal is not located in the expected run directory",
                None,
            ));
        }
    }
    for dir in [&run_dir, &artifacts_dir, &tmp_dir] {
        fs::create_dir_all(dir).map_err(|err| {
            Error::runtime(
                format!("failed to create run directory '{}': {err}", dir.display()),
                Some(program.span),
            )
        })?;
    }
    let canonical_artifacts = ensure_confined_path(
        &program_workspace,
        &artifacts_dir,
        Some(program.span),
        "artifacts directory",
    )?;
    let canonical_source = source_file
        .map(|source| {
            if matches!(&journal_mode, JournalMode::Resume(journal) if journal.has_snapshots()) {
                return Ok(source.to_owned());
            }
            fs::canonicalize(source).map_err(|err| {
                Error::runtime(
                    format!(
                        "failed to resolve source file '{}': {err}",
                        source.display()
                    ),
                    None,
                )
            })
        })
        .transpose()?;
    let mut execution_workspace = program_workspace.clone();
    let (journal, _run_lock): (Option<Journal>, Option<RunLock>) = match journal_mode {
        JournalMode::None => (None, None),
        JournalMode::Fresh(setup) => {
            let root = canonical_source.clone().ok_or_else(|| {
                Error::runtime("a resumable run requires a workflow source file", None)
            })?;
            let lock = RunLock::acquire(&run_dir, &run_id)?;
            let canonical_run_dir = fs::canonicalize(&run_dir).unwrap_or_else(|_| run_dir.clone());
            let meta = JournalMeta {
                run_id: run_id.clone(),
                root,
                root_fingerprint: setup.root_fingerprint,
                base_workspace: base_workspace.clone(),
                program_workspace: program_workspace.clone(),
                params: effective_params.clone(),
                log_root: setup.log_root,
                log_base: setup.log_base,
                pi_tokens: setup.pi_tokens,
                codex_tokens: setup.codex_tokens,
                agent_command: setup.agent_command,
                models: models.clone(),
                agent_vars: default_vars.clone(),
                agent_timeout: setup.agent_timeout,
                bash_timeout: setup.bash_timeout,
                notifications: setup.notifications.clone(),
                bell: setup.bell,
            };
            let mut journal =
                Journal::create_run(&run_dir.join(JOURNAL_FILE), meta, setup.isolate, true)?
                    .with_auto_apply_override(Some(setup.auto_apply));
            journal.save_policy()?;
            if let Some(source) = source_file {
                journal.ensure_root_path(source)?;
            }
            journal.ensure_dependencies(&program.dependencies)?;
            if base_workspace != program_workspace {
                let locator_dir = base_workspace.join(".dfl").join("runs");
                ensure_confined(
                    &base_workspace,
                    &locator_dir,
                    ".dfl/runs",
                    Some(program.span),
                    "run locator",
                )?;
                let locator_file = locator_dir.join(format!("{run_id}.locator"));
                ensure_confined(
                    &base_workspace,
                    &locator_file,
                    &format!(".dfl/runs/{run_id}.locator"),
                    Some(program.span),
                    "run locator",
                )?;
                crate::journal::write_locator(&base_workspace, &run_id, &canonical_run_dir)?;
            }
            isolation::start(&canonical_run_dir, &program_workspace, setup.isolate)?;
            if setup.isolate {
                execution_workspace = crate::recovery::execution_workspace(&run_dir, &journal)?;
            }
            (Some(journal), Some(lock))
        }
        JournalMode::Resume(journal) => {
            let lock = journal.lock_run()?;
            // Another invocation may have advanced the journal since selection.
            let mut journal = journal.reload_for_resume()?;
            if journal.status() == "done" {
                return Err(Error::runtime(
                    format!("run '{run_id}' is already completed"),
                    None,
                ));
            }
            if journal.status() == "rejected" {
                return Err(Error::runtime(format!("run '{run_id}' was rejected"), None));
            }
            let meta = journal.meta();
            if meta.run_id != run_id {
                return Err(Error::runtime(
                    format!(
                        "run journal belongs to run '{}', not '{}'",
                        meta.run_id, run_id
                    ),
                    None,
                ));
            }
            if meta.base_workspace != base_workspace {
                return Err(Error::runtime(
                    "run journal base workspace does not match the current workspace",
                    None,
                ));
            }
            if meta.program_workspace != program_workspace {
                return Err(Error::runtime(
                    "run journal program workspace does not match the workflow header",
                    None,
                ));
            }
            if meta.params != effective_params {
                return Err(Error::runtime(
                    "run journal parameters do not match the resolved workflow parameters",
                    None,
                ));
            }
            if meta.models != *models || meta.agent_vars != *default_vars {
                return Err(Error::runtime(
                    "run journal launch settings do not match the restored context",
                    None,
                ));
            }
            if meta.root.as_path() != canonical_source.as_ref().unwrap().as_path() {
                return Err(Error::runtime(
                    "run journal root workflow does not match the restored source file",
                    None,
                ));
            }
            execution_workspace = crate::recovery::execution_workspace(&run_dir, &journal)?;
            journal.verify_sources()?;
            journal.ensure_dependencies(&program.dependencies)?;
            journal.save_policy()?;
            journal.set_status("running")?;
            (Some(journal), Some(lock))
        }
    };
    let run_dirs = RunDirs {
        workspace: program_workspace.clone(),
        run_dir,
        artifacts_dir,
        tmp_dir,
    };
    runner.configure_base_workspace(&base_workspace);
    runner.configure_resumable(journal.is_some());
    // Retry sessions are confined under the owning checkout. The runner
    // reports the actual execution directory, which may be inside the run.
    runner.configure_run(&RunDirs {
        workspace: execution_workspace.clone(),
        ..run_dirs.clone()
    });
    if let Err(err) = runner.start_run() {
        if let Some(journal) = &journal {
            let _ = journal.set_status("failed");
            runner.finish_run(&Err(err.clone()));
        }
        return Err(err);
    }
    // The root workflow is loaded from its declaring location. If it is
    // inside the checkout, recognize references to its isolated copy too.
    let stack = canonical_source
        .into_iter()
        .map(|source| {
            source
                .strip_prefix(&program_workspace)
                .map(|rel| execution_workspace.join(rel))
                .unwrap_or(source)
        })
        .collect::<Vec<_>>();
    let flow_result = exec_program(
        program,
        &execution_workspace,
        runner,
        &effective_params,
        HashSet::new(),
        &run_dirs,
        &canonical_artifacts,
        models,
        default_vars,
        0,
        0,
        stack,
        &run_id,
        journal.as_ref(),
        false,
        "root",
    );
    let flow_result = match flow_result {
        Ok(Flow::GateError(err)) => Err(err),
        Ok(Flow::Continue | Flow::Return(_))
            if journal
                .as_ref()
                .is_some_and(|j| j.unfinished_gate_under("root")) =>
        {
            Err(Error::runtime(
                "cannot finish while a gate is unresolved",
                None,
            ))
        }
        other => other,
    };
    let stopped = match flow_result {
        Ok(Flow::Waiting) => Some("waiting"),
        Ok(Flow::Rejected) => Some("rejected"),
        _ => None,
    };
    let mut result = flow_result
        .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
        .and_then(|_| check_cancel());
    if let Some(journal) = &journal {
        let status = match &result {
            Ok(()) => stopped.unwrap_or("done"),
            Err(err) if err.is_interrupted() => "interrupted",
            Err(_) if journal.pending_gate().is_some() => "waiting",
            Err(_) => "failed",
        };
        if let Err(err) = journal.set_status(status) {
            result = Err(err);
        }
    }
    if let (Ok(()), Some(status)) = (&result, stopped) {
        runner.gate_stopped(status);
        return Ok(None);
    }
    // Execution is durable before publication. A failed apply is retried
    // separately, never by replaying the workflow. Keep the run lock held.
    let publication = if result.is_ok() && journal.as_ref().is_some_and(Journal::auto_apply) {
        crate::recovery::publish(&run_dirs.run_dir, "apply", runner.output_format())
            .map_err(|e| Error::publication_failure(e.message))
    } else {
        Ok(())
    };
    if publication.is_err() {
        runner.configure_resumable(false);
    }
    runner.finish_run(&result);
    result?;
    publication?;
    Ok(match flow_result {
        Ok(Flow::Return(output)) => output.map(|value| value.to_string()),
        _ => None,
    })
}
pub fn resolve_program_workspace(program: &Program, base: &Path) -> Result<PathBuf> {
    let program_workspace = match program.workspace.as_deref() {
        Some(rel) => resolve_workspace(base, rel, Some(program.span), "program")?,
        None => base.to_path_buf(),
    };
    if !program_workspace.is_dir() {
        return Err(Error::runtime(
            format!(
                "working directory '{}' does not exist or is not a directory",
                program_workspace.display()
            ),
            Some(program.span),
        ));
    }
    Ok(program_workspace)
}

pub const MAX_RUN_FILE_DEPTH: usize = 16;

// Keep preview text for display without mistaking it for concrete data.
#[derive(Clone)]
struct Output {
    // Parallel iterations share the entry snapshot, including large source lists.
    text: std::sync::Arc<String>,
    unresolved: bool,
}

impl From<String> for Output {
    fn from(text: String) -> Self {
        Self {
            text: text.into(),
            unresolved: false,
        }
    }
}

impl std::ops::Deref for Output {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

enum Flow {
    Continue,
    Return(Option<Output>),
    Waiting,
    Rejected,
    // A parent fallback must not bypass an open gate or a decision handler.
    GateError(Error),
}

#[allow(clippy::too_many_arguments)]
fn exec_program(
    program: &Program,
    program_workspace: &Path,
    runner: &dyn AgentRunner,
    params: &Params,
    unresolved_params: HashSet<String>,
    run_dirs: &RunDirs,
    canonical_artifacts: &Path,
    models: &ModelProfiles,
    default_vars: &AgentVars,
    depth: usize,
    indent: usize,
    stack: Vec<PathBuf>,
    run_id: &str,
    journal: Option<&Journal>,
    in_parallel: bool,
    prefix: &str,
) -> Result<Flow> {
    if depth > MAX_RUN_FILE_DEPTH {
        return Err(Error::runtime(
            format!("run-file: nesting depth limit exceeded ({MAX_RUN_FILE_DEPTH})"),
            Some(program.span),
        ));
    }
    let mut ctx = ExecCtx {
        agents: &program.agents,
        specs: &program.specs,
        workspace: program_workspace,
        source_root: program.source_root.as_deref(),
        run_dirs,
        canonical_artifacts,
        params: params.clone(),
        unresolved_params,
        outputs: HashMap::new(),
        selections: HashMap::new(),
        updated_outputs: HashSet::new(),
        models,
        default_vars,
        depth,
        indent,
        stack,
        run_id,
        runner,
        journal,
        in_parallel,
    };
    exec_body(&program.body, prefix, &mut ctx)
}

#[derive(Clone)]
struct ExecCtx<'a> {
    agents: &'a [AgentSpec],
    specs: &'a [crate::ast::DocumentSpec],
    workspace: &'a Path,
    source_root: Option<&'a Path>,
    run_dirs: &'a RunDirs,
    canonical_artifacts: &'a Path,
    params: Params,
    unresolved_params: HashSet<String>,
    outputs: HashMap<String, Output>,
    selections: HashMap<String, Vec<String>>,
    // Only merge names written in a parallel branch, including cleared outputs.
    updated_outputs: HashSet<String>,
    models: &'a ModelProfiles,
    default_vars: &'a AgentVars,
    depth: usize,
    indent: usize,
    stack: Vec<PathBuf>,
    run_id: &'a str,
    runner: &'a dyn AgentRunner,
    journal: Option<&'a Journal>,
    in_parallel: bool,
}

impl ExecCtx<'_> {
    fn missing_output(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Output(name) => self.outputs.get(name).map_or(true, |v| v.unresolved),
            ExprKind::Param(name) => self.unresolved_params.contains(name),
            ExprKind::Call { args, .. } => args.iter().any(|arg| self.missing_output(arg)),
            _ => false,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_vars(
    owner: &str,
    requested_model: Option<&str>,
    explicit_thinking: Option<&str>,
    default_thinking: Option<&str>,
    profiles: &ModelProfiles,
    span: Span,
    warn_missing: bool,
) -> Result<(AgentVars, Option<String>)> {
    let mut warning = None;
    let (model, profile_thinking) = match requested_model {
        None => (None, None),
        Some(name) => match profiles.get(name) {
            Some(profile) => (Some(profile.model.clone()), profile.thinking.as_deref()),
            None if profiles.is_empty() => {
                if warn_missing {
                    warning = Some(crate::ast::fallback_model_warning(owner, name));
                }
                (None, None)
            }
            None => {
                let available = profiles.keys().cloned().collect::<Vec<_>>().join(", ");
                return Err(Error::runtime(
                    format!(
                        "{owner}: unknown model profile '{name}'; available profiles: {available}"
                    ),
                    Some(span),
                ));
            }
        },
    };
    // Explicit per-agent/reference thinking wins, then the profile's own
    // thinking default, then the global :agent-vars thinking default.
    let thinking = explicit_thinking
        .or(profile_thinking)
        .or(default_thinking)
        .map(str::to_string);
    let vars = AgentVars { model, thinking };
    vars.validate()
        .map_err(|message| Error::runtime(format!("{owner}: {message}"), Some(span)))?;
    Ok((vars, warning))
}

fn expand_template(
    template: &str,
    params: &Params,
    outputs: &HashMap<String, Output>,
    dry_run: bool,
    span: Span,
) -> Result<String> {
    let mut out = String::with_capacity(template.len());
    for part in parse_template(template) {
        match part {
            TemplatePart::Text(text) => out.push_str(text),
            TemplatePart::Placeholder(name) => {
                if let Some(value) = params.get(name) {
                    out.push_str(value);
                } else if name == "prompt" {
                    return Err(Error::runtime(
                        "template uses {{prompt}}, but no external prompt was provided (use --prompt, --param prompt=..., or run-file)",
                        Some(span),
                    ));
                } else {
                    return Err(Error::runtime(
                        format!(
                            "template uses {{{{{name}}}}}, but parameter '{name}' was not provided (use --param {name}=... or run-file)"
                        ),
                        Some(span),
                    ));
                }
            }
            TemplatePart::Output { name, optional } => {
                if let Some(value) = outputs.get(name) {
                    out.push_str(value);
                } else if optional {
                    // Optional output placeholders expand to an empty string.
                } else if dry_run {
                    out.push_str(&format!("<output:{name}>"));
                } else {
                    return Err(Error::runtime(
                        format!(
                            "template uses {{{{output:{name}}}}}, but output '{name}' has no output yet (run it successfully first)"
                        ),
                        Some(span),
                    ));
                }
            }
        }
    }
    Ok(out)
}

fn resolve_runtime_params(program: &Program, provided: &Params) -> Result<Params> {
    let Some(declared) = &program.params else {
        return Ok(provided.clone());
    };
    let declared_names: Vec<&str> = declared.iter().map(|param| param.name.as_str()).collect();
    for key in provided.keys() {
        if !declared_names.contains(&key.as_str()) {
            let available = if declared_names.is_empty() {
                "none".to_string()
            } else {
                declared_names.join(", ")
            };
            return Err(Error::runtime(
                format!("unknown workflow parameter '{key}'; declared parameters: {available}"),
                Some(program.span),
            ));
        }
    }
    let mut effective = Params::new();
    let mut missing = Vec::new();
    for param in declared {
        if let Some(value) = provided.get(&param.name) {
            effective.insert(param.name.clone(), value.clone());
        } else if let Some(default) = &param.default {
            effective.insert(param.name.clone(), default.clone());
        } else {
            missing.push(param.name.as_str());
        }
    }
    if !missing.is_empty() {
        let hint = if missing.contains(&"prompt") {
            "use --prompt/--param or run-file parameters"
        } else {
            "use --param name=value or run-file parameters"
        };
        return Err(Error::runtime(
            format!(
                "missing required workflow parameter(s): {} ({hint})",
                missing.join(", ")
            ),
            Some(program.span),
        ));
    }
    Ok(effective)
}

fn check_cancel() -> Result<()> {
    if cancel::is_cancelled() {
        Err(Error::interrupted("run interrupted"))
    } else {
        Ok(())
    }
}

fn insert_output(name: &str, output: Option<impl Into<Output>>, ctx: &mut ExecCtx<'_>) {
    ctx.updated_outputs.insert(name.to_string());
    match output.map(Into::into) {
        Some(output) if !output.trim().is_empty() => {
            ctx.outputs.insert(name.to_string(), output);
        }
        _ => {
            ctx.outputs.remove(name);
        }
    }
}

fn exec_body(body: &[Stmt], prefix: &str, ctx: &mut ExecCtx<'_>) -> Result<Flow> {
    for (index, stmt) in body.iter().enumerate() {
        if body.len() > 1 {
            progress::activity(&format!("Step {}/{}", index + 1, body.len()));
        }
        let addr = extend_addr(prefix, &format!("stmt:{index}"));
        match exec_stmt(stmt, &addr, ctx)? {
            Flow::Continue => {}
            flow => return Ok(flow),
        }
    }
    Ok(Flow::Continue)
}

fn check_step_dirs(ctx: &ExecCtx<'_>, cwd: &Path) -> Result<()> {
    if ctx.journal.is_some_and(Journal::isolated) {
        isolation::check_step_dirs(&ctx.run_dirs.run_dir, cwd)?;
    }
    Ok(())
}

fn exec_stmt(stmt: &Stmt, addr: &str, ctx: &mut ExecCtx<'_>) -> Result<Flow> {
    check_cancel()?;
    check_step_dirs(ctx, ctx.workspace)?;
    progress::track(
        addr,
        || exec_stmt_inner(stmt, addr, ctx),
        |result| match result {
            Err(err) | Ok(Flow::GateError(err)) => Some(err),
            Ok(_) => None,
        },
    )
}

fn exec_stmt_inner(stmt: &Stmt, addr: &str, ctx: &mut ExecCtx<'_>) -> Result<Flow> {
    match &stmt.kind {
        StmtKind::Gate { .. } => match gate::execute(stmt, addr, ctx) {
            Ok(flow) => Ok(flow),
            Err(gate::Failure::Preparation(err)) => Err(err),
            Err(gate::Failure::Protected(err)) => Ok(Flow::GateError(err)),
        },
        StmtKind::Run { on_fail, .. } | StmtKind::Validate { on_fail, .. } => {
            let journal = ctx.journal;
            let result = match journal.and_then(|j| j.leaf(addr)) {
                Some(LeafOutcome::Ok { output }) => Ok(output),
                Some(LeafOutcome::Failed { error }) => Err(Error::runtime(error, Some(stmt.span))),
                None => {
                    let mut turn = journal.and_then(|j| j.retry_turn(addr));
                    let result = match &stmt.kind {
                        StmtKind::Validate { path, .. } => {
                            checks(ctx, ctx.workspace, stmt.span, "")
                                .validate(path)
                                .map(|_| None)
                        }
                        _ => exec_run(stmt, addr, ctx, &mut turn),
                    };
                    if let Some(journal) = journal {
                        match &result {
                            Ok(output) => {
                                check_step_dirs(ctx, ctx.workspace)?;
                                journal.record_leaf_ok(
                                    addr,
                                    output.as_deref().filter(|s| !s.trim().is_empty()),
                                )?;
                            }
                            Err(err) if err.is_interrupted() => return Err(err.clone()),
                            Err(err) if on_fail.is_some() || turn.is_some() => {
                                journal.record_leaf_failed(addr, &err.message)?
                            }
                            Err(_) => {}
                        }
                    }
                    if let Some(turn) = turn {
                        turn.remove(ctx.run_dirs);
                    }
                    result
                }
            };
            let result = result.map(|output| {
                if let StmtKind::Run { name, agent, .. } = &stmt.kind {
                    progress::answer(output.as_deref());
                    insert_output(name.as_deref().unwrap_or(agent), output, ctx);
                }
                Flow::Continue
            });
            handle_on_fail(
                result,
                on_fail.as_deref(),
                &extend_addr(addr, "on-fail"),
                ctx,
            )
        }
        StmtKind::RunFile {
            name,
            target,
            params,
            on_fail,
        } => {
            progress::activity(target.path());
            let journal = ctx.journal;
            let result = match journal.and_then(|j| j.leaf(addr)) {
                Some(LeafOutcome::Ok { output }) => Ok(output.map(Output::from)),
                Some(LeafOutcome::Failed { error }) => Err(Error::runtime(error, Some(stmt.span))),
                None => {
                    match exec_run_file(name.as_deref(), target, params, ctx, stmt.span, addr) {
                        Ok(flow) => {
                            let output = match flow {
                                Flow::Return(output) => output,
                                Flow::Continue => None,
                                stop => return Ok(stop),
                            };
                            if let Some(journal) = journal {
                                check_step_dirs(ctx, ctx.workspace)?;
                                journal.record_leaf_ok(addr, output.as_deref())?;
                            }
                            Ok(output)
                        }
                        Err(err) => {
                            if let Some(journal) = journal {
                                if journal.unfinished_gate_under(addr) {
                                    return Ok(Flow::GateError(err));
                                }
                                if on_fail.is_some() && !err.is_interrupted() {
                                    journal.record_leaf_failed(addr, &err.message)?;
                                }
                            }
                            Err(err)
                        }
                    }
                }
            };
            let result = match result {
                Ok(output) => {
                    progress::answer(output.as_deref());
                    if let Some(name) = name {
                        insert_output(name, output, ctx);
                    }
                    Ok(())
                }
                Err(err) => Err(err),
            };
            handle_on_fail(
                result.map(|_| Flow::Continue),
                on_fail.as_deref(),
                &extend_addr(addr, "on-fail"),
                ctx,
            )
        }
        StmtKind::Shell {
            name,
            command,
            timeout,
            env,
            on_fail,
        } => {
            let journal = ctx.journal;
            let record_output = |output: Option<String>, ctx: &mut ExecCtx<'_>| {
                if let Some(name) = name {
                    insert_output(name, output, ctx);
                }
            };
            let result = if let Some(journal) = journal {
                match journal.leaf(addr) {
                    Some(LeafOutcome::Ok { output }) => {
                        record_output(output, ctx);
                        Ok(())
                    }
                    Some(LeafOutcome::Failed { error }) => {
                        Err(Error::runtime(error, Some(stmt.span)))
                    }
                    None => match exec_shell(
                        addr,
                        name.as_deref(),
                        command,
                        timeout.as_deref(),
                        env,
                        ctx,
                        stmt.span,
                    ) {
                        Ok(output) => {
                            check_step_dirs(ctx, ctx.workspace)?;
                            journal.record_leaf_ok(addr, output.as_deref())?;
                            record_output(output, ctx);
                            Ok(())
                        }
                        Err(err) => {
                            if on_fail.is_some() && !err.is_interrupted() {
                                journal.record_leaf_failed(addr, &err.message)?;
                            }
                            Err(err)
                        }
                    },
                }
            } else {
                match exec_shell(
                    addr,
                    name.as_deref(),
                    command,
                    timeout.as_deref(),
                    env,
                    ctx,
                    stmt.span,
                ) {
                    Ok(output) => {
                        record_output(output, ctx);
                        Ok(())
                    }
                    Err(err) => Err(err),
                }
            };
            handle_on_fail(
                result.map(|_| Flow::Continue),
                on_fail.as_deref(),
                &extend_addr(addr, "on-fail"),
                ctx,
            )
        }
        StmtKind::RunScript {
            name,
            target,
            interpreter,
            args,
            env,
            timeout,
            on_fail,
        } => {
            let journal = ctx.journal;
            let record_output = |output: Option<String>, ctx: &mut ExecCtx<'_>| {
                if let Some(name) = name {
                    insert_output(name, output, ctx);
                }
            };
            let result = if let Some(journal) = journal {
                match journal.leaf(addr) {
                    Some(LeafOutcome::Ok { output }) => {
                        record_output(output, ctx);
                        Ok(())
                    }
                    Some(LeafOutcome::Failed { error }) => {
                        Err(Error::runtime(error, Some(stmt.span)))
                    }
                    None => match exec_script(
                        addr,
                        name.as_deref(),
                        target,
                        interpreter.as_deref(),
                        args,
                        timeout.as_deref(),
                        env,
                        ctx,
                        stmt.span,
                    ) {
                        Ok(output) => {
                            check_step_dirs(ctx, ctx.workspace)?;
                            journal.record_leaf_ok(addr, output.as_deref())?;
                            record_output(output, ctx);
                            Ok(())
                        }
                        Err(err) => {
                            if on_fail.is_some() && !err.is_interrupted() {
                                journal.record_leaf_failed(addr, &err.message)?;
                            }
                            Err(err)
                        }
                    },
                }
            } else {
                match exec_script(
                    addr,
                    name.as_deref(),
                    target,
                    interpreter.as_deref(),
                    args,
                    timeout.as_deref(),
                    env,
                    ctx,
                    stmt.span,
                ) {
                    Ok(output) => {
                        record_output(output, ctx);
                        Ok(())
                    }
                    Err(err) => Err(err),
                }
            };
            handle_on_fail(
                result.map(|_| Flow::Continue),
                on_fail.as_deref(),
                &extend_addr(addr, "on-fail"),
                ctx,
            )
        }
        StmtKind::Log { message } => {
            let journal = ctx.journal;
            if let Some(journal) = journal {
                match journal.leaf(addr) {
                    Some(LeafOutcome::Ok { .. }) => return Ok(Flow::Continue),
                    Some(LeafOutcome::Failed { error }) => {
                        return Err(Error::runtime(error, Some(stmt.span)));
                    }
                    None => {}
                }
            }
            let format = ctx.runner.output_format();
            let indent = "  ".repeat(ctx.indent);
            progress::activity(message);
            let text = format!("{indent}{} {message}", report::cyan(report::marker_log()));
            progress::defer_line(&text);
            report::emit_line(format, &text, || {
                format!(
                    "{{\"type\":\"log\",\"run_id\":{},\"message\":{}}}",
                    json_string(ctx.run_id),
                    json_string(message),
                )
            });
            if let Some(journal) = journal {
                journal.record_leaf_ok(addr, None)?;
            }
            Ok(Flow::Continue)
        }
        StmtKind::Return { value } => {
            let journal = ctx.journal;
            if let Some(journal) = journal {
                match journal.leaf(addr) {
                    Some(LeafOutcome::Ok { output }) => {
                        return Ok(Flow::Return(output.map(Output::from)))
                    }
                    Some(LeafOutcome::Failed { error }) => {
                        return Err(Error::runtime(error, Some(stmt.span)));
                    }
                    None => {}
                }
            }
            let output = match value {
                Some(expr) => {
                    let text = eval_str(expr, ctx)?;
                    if text.trim().is_empty() {
                        None
                    } else {
                        Some(text)
                    }
                }
                None => None,
            };
            let format = ctx.runner.output_format();
            progress::answer(output.as_deref());
            report::emit_unlimited_block(
                format,
                || report::return_block(output.as_deref(), &"  ".repeat(ctx.indent)),
                || {
                    format!(
                        "{{\"type\":\"return\",\"run_id\":{},\"text\":{}}}",
                        json_string(ctx.run_id),
                        json_optional_string(output.as_deref()),
                    )
                },
            );
            if let Some(journal) = journal {
                journal.record_leaf_ok(addr, output.as_deref())?;
            }
            Ok(Flow::Return(output.map(|text| Output {
                text: text.into(),
                unresolved: ctx.runner.is_dry_run()
                    && value.as_ref().is_some_and(|expr| ctx.missing_output(expr)),
            })))
        }
        StmtKind::Fail { message } => {
            Err(Error::workflow_failure(message.clone(), Some(stmt.span)))
        }
        StmtKind::Seq { body } => exec_body(body, addr, ctx),
        StmtKind::ForIn {
            name,
            source,
            parallel,
            body,
        } => for_in::execute(name, source, *parallel, body, stmt.span, addr, ctx),
        StmtKind::Parallel { body } => {
            progress::activity(&format!("Parallel: {} branches", body.len()));
            let agents = ctx.agents;
            let specs = ctx.specs;
            let workspace = ctx.workspace;
            let source_root = ctx.source_root;
            let run_dirs = ctx.run_dirs;
            let canonical_artifacts = ctx.canonical_artifacts;
            let params = &ctx.params;
            let models = ctx.models;
            let default_vars = ctx.default_vars;
            let depth = ctx.depth;
            let indent = ctx.indent;
            let run_id = ctx.run_id;
            let runner = ctx.runner;
            let journal = ctx.journal;
            let base_stack = ctx.stack.clone();
            let base_outputs = &ctx.outputs;
            let span = stmt.span;
            let mut results = Vec::with_capacity(body.len());
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(body.len());
                let mut spawn_error = None;
                for (index, child) in body.iter().enumerate() {
                    let mut branch = ExecCtx {
                        agents,
                        specs,
                        workspace,
                        source_root,
                        run_dirs,
                        canonical_artifacts,
                        params: params.clone(),
                        unresolved_params: ctx.unresolved_params.clone(),
                        outputs: base_outputs.clone(),
                        selections: ctx.selections.clone(),
                        updated_outputs: HashSet::new(),
                        models,
                        default_vars,
                        depth,
                        indent,
                        stack: base_stack.clone(),
                        run_id,
                        runner,
                        journal,
                        in_parallel: true,
                    };
                    let branch_addr = extend_addr(addr, &format!("branch:{index}"));
                    let execute = move || {
                        let result = match exec_stmt(child, &branch_addr, &mut branch) {
                            Ok(Flow::Continue) => Ok(()),
                            Ok(Flow::GateError(err)) => Err(err),
                            Ok(Flow::Waiting | Flow::Rejected) => Err(Error::runtime(
                                "parallel: gates are not allowed inside parallel",
                                Some(child.span),
                            )),
                            Ok(Flow::Return(_)) => Err(Error::runtime(
                                "parallel: return is not allowed inside parallel",
                                Some(child.span),
                            )),
                            Err(err) => Err(err),
                        };
                        result.map(|()| (branch.updated_outputs, branch.outputs))
                    };
                    if runner.is_mock() {
                        results.push(execute());
                    } else {
                        let spawn = || {
                            #[cfg(test)]
                            tests::check_parallel_spawn(index)?;
                            std::thread::Builder::new().spawn_scoped(scope, execute)
                        };
                        match spawn() {
                            Ok(handle) => handles.push(handle),
                            Err(err) => {
                                spawn_error = Some(Error::runtime(
                                    format!(
                                        "parallel: failed to start branch {}: {err}",
                                        index + 1
                                    ),
                                    Some(child.span),
                                ));
                                break;
                            }
                        }
                    }
                }
                for handle in handles {
                    results.push(match handle.join() {
                        Ok(result) => result,
                        Err(_) => Err(Error::runtime("parallel: branch panicked", Some(span))),
                    });
                }
                // The failed spawn follows every started branch in source order.
                if let Some(err) = spawn_error {
                    results.push(Err(err));
                }
            });
            let mut first_error = None;
            let mut interrupted_error = None;
            let mut merged = HashMap::new();
            for result in results {
                match result {
                    Ok((updated, mut outputs)) => {
                        for name in updated {
                            let value = outputs.remove(&name);
                            merged.insert(name, value);
                        }
                    }
                    Err(err) if err.is_interrupted() => {
                        if interrupted_error.is_none() {
                            interrupted_error = Some(err);
                        }
                    }
                    Err(err) => {
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                }
            }
            if interrupted_error.is_none() && first_error.is_none() {
                progress::activity("All branches completed");
            }
            match interrupted_error.or(first_error) {
                Some(err) => Err(err),
                None => {
                    check_step_dirs(ctx, ctx.workspace)?;
                    for (name, output) in merged {
                        insert_output(&name, output, ctx);
                    }
                    Ok(Flow::Continue)
                }
            }
        }
        StmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            let decision = if let Some(journal) = ctx.journal {
                journal.decision(addr)
            } else {
                None
            };
            let condition = match decision {
                Some(value) => value,
                None => {
                    let value = eval_bool(cond, ctx)?;
                    if let Some(journal) = ctx.journal {
                        journal.record_decision(addr, value)?;
                    }
                    value
                }
            };
            progress::activity(match (condition, else_branch.is_some()) {
                (true, _) => "if #t → then",
                (false, true) => "if #f → else",
                (false, false) => "if #f → continue (no else)",
            });
            if condition {
                exec_stmt(then_branch, &extend_addr(addr, "then"), ctx)
            } else if let Some(otherwise) = else_branch {
                exec_stmt(otherwise, &extend_addr(addr, "else"), ctx)
            } else {
                Ok(Flow::Continue)
            }
        }
        StmtKind::Until {
            cond,
            max,
            on_limit,
            body,
        } => {
            let max = match max {
                Some(value) => *value,
                None => {
                    return Err(Error::runtime(
                        "until without :max (validator should have rejected this)",
                        Some(stmt.span),
                    ))
                }
            };
            for iteration in 1..=max {
                check_cancel()?;
                progress::iteration(iteration, max);
                let format = ctx.runner.output_format();
                let indent = "  ".repeat(ctx.indent);
                let text = format!(
                    "{indent}{} {} {iteration}/{max}",
                    report::cyan(report::marker_until()),
                    report::bold("until")
                );
                report::emit_line(format, &text, || {
                    format!(
                        "{{\"type\":\"until\",\"run_id\":{},\"iteration\":{iteration},\"max\":{max}}}",
                        json_string(ctx.run_id),
                    )
                });
                progress::activity(&format!("Iteration {iteration}/{max}"));
                let iter_prefix = extend_addr(addr, &format!("iter:{iteration}"));
                ctx.indent += 1;
                let body_result = exec_body(body, &iter_prefix, ctx);
                ctx.indent -= 1;
                match body_result? {
                    Flow::Continue => {}
                    flow @ Flow::Return(_) => {
                        progress::activity(&format!("Iteration {iteration}/{max} → return"));
                        return Ok(flow);
                    }
                    stop => return Ok(stop),
                }
                let cond_key = extend_addr(addr, &format!("cond:{iteration}"));
                let decision = if let Some(journal) = ctx.journal {
                    journal.decision(&cond_key)
                } else {
                    None
                };
                let condition = match decision {
                    Some(value) => value,
                    None => {
                        let value = eval_bool(cond, ctx)?;
                        if let Some(journal) = ctx.journal {
                            journal.record_decision(&cond_key, value)?;
                        }
                        value
                    }
                };
                let outcome = if condition {
                    "#t → done"
                } else if iteration < max {
                    "#f → repeat"
                } else if on_limit.is_some() {
                    "#f → on-limit"
                } else {
                    "#f → limit exceeded"
                };
                progress::activity(&format!("Iteration {iteration}/{max}: {outcome}"));
                if condition {
                    return Ok(Flow::Continue);
                }
            }
            if let Some(limit_stmt) = on_limit {
                exec_stmt(limit_stmt, &extend_addr(addr, "on-limit"), ctx)
            } else {
                Err(Error::runtime(
                    format!("until: iteration limit exceeded ({max})"),
                    Some(stmt.span),
                ))
            }
        }
    }
}

fn handle_on_fail(
    result: Result<Flow>,
    on_fail: Option<&Stmt>,
    fallback_addr: &str,
    ctx: &mut ExecCtx<'_>,
) -> Result<Flow> {
    match result {
        Ok(flow) => Ok(flow),
        Err(err) if err.is_interrupted() => Err(err),
        Err(err) => match on_fail {
            Some(fallback) => {
                progress::activity(&err.message);
                progress::activity("Running on-fail");
                progress::failed();
                exec_stmt(fallback, fallback_addr, ctx)
            }
            None => Err(err),
        },
    }
}

fn checks<'a>(ctx: &'a ExecCtx<'_>, workspace: &'a Path, span: Span, agent: &'a str) -> Checks<'a> {
    Checks {
        runner: ctx.runner,
        run_id: ctx.run_id,
        dirs: ctx.run_dirs,
        canonical_artifacts: ctx.canonical_artifacts,
        workspace,
        specs: ctx.specs,
        source: ctx
            .stack
            .last()
            .map_or(Path::new("<workflow>"), |p| p.as_path()),
        span,
        agent,
    }
}

fn exec_run(
    stmt: &Stmt,
    addr: &str,
    ctx: &ExecCtx<'_>,
    turn: &mut Option<RetryTurn>,
) -> Result<Option<String>> {
    let StmtKind::Run {
        agent,
        name,
        prompt,
        reads,
        writes,
        retries,
        ..
    } = &stmt.kind
    else {
        unreachable!()
    };
    let span = stmt.span;
    let name = name.as_deref().unwrap_or(agent);
    let mut spec = ctx
        .agents
        .iter()
        .find(|a| a.name == *agent)
        .cloned()
        .ok_or_else(|| {
            Error::runtime(
                format!("agent '{agent}' is not declared in the file"),
                Some(span),
            )
        })?;
    spec.step_id = crate::journal::static_step_id(addr);
    spec.step_addr = addr.to_owned();
    let owner = spec.model_owner();
    let explicit_model = spec.model.as_ref();
    let profile = explicit_model
        .map(|model| model.name.as_str())
        .or(ctx.default_vars.model.as_deref());
    let (vars, warning) = resolve_vars(
        &owner,
        profile,
        explicit_model.and_then(|model| model.thinking.as_deref()),
        ctx.default_vars.thinking.as_deref(),
        ctx.models,
        span,
        explicit_model.is_some(),
    )?;
    if let Some(warning) = warning.filter(|_| !ctx.runner.is_mock()) {
        report::stderr_line(&report::stderr_warning_line(&warning));
    }
    spec.resolved_profile = profile.filter(|_| vars.model.is_some()).map(str::to_owned);
    spec.vars = vars;
    if let Some(restrictions) = spec.restrictions.take() {
        let instructions = spec.instructions.get_or_insert_with(String::new);
        if !instructions.is_empty() {
            instructions.push_str("\n\n");
        }
        instructions.push_str("Restrictions:\n");
        instructions.push_str(&restrictions);
    }
    spec.reads = reads.to_vec();
    spec.writes = writes.to_vec();
    spec.prompt = expand_template(
        prompt,
        &ctx.params,
        &ctx.outputs,
        ctx.runner.is_dry_run(),
        span,
    )?;
    if spec.prompt.trim().is_empty() {
        return Err(Error::runtime(
            "run: expanded task prompt must not be blank",
            Some(span),
        ));
    }
    let agent_workspace = match spec.workspace.as_deref() {
        Some(rel) => resolve_workspace(
            ctx.workspace,
            rel,
            Some(span),
            &format!("agent '{}'", spec.name),
        )?,
        None => ctx.workspace.to_path_buf(),
    };
    if !agent_workspace.is_dir() {
        return Err(Error::runtime(
            format!(
                "agent '{}': working directory '{}' does not exist or is not a directory",
                spec.name,
                agent_workspace.display()
            ),
            Some(span),
        ));
    }
    spec.resolved_skills = match &spec.skills {
        _ if ctx.runner.is_mock() => Vec::new(),
        Some(skills) => {
            let mut resolved = Vec::with_capacity(skills.len());
            for skill in skills {
                if let Some(name) = skill_name_reference(skill) {
                    let full = crate::adapters::pi::resolve_skill_name(name, &agent_workspace)
                        .map_err(|message| {
                            Error::runtime(format!("agent '{}': {message}", spec.name), Some(span))
                        })?;
                    resolved.push(full.display().to_string());
                    continue;
                }
                let full = resolve_in_workspace(&agent_workspace, skill, Some(span))?;
                if !full.exists() {
                    return Err(Error::runtime(
                        format!("agent '{}': skill path '{skill}' does not exist", spec.name),
                        Some(span),
                    ));
                }
                resolved.push(full.display().to_string());
            }
            resolved
        }
        None => Vec::new(),
    };
    spec.retries = *retries;
    let checks = checks(ctx, &agent_workspace, span, agent);
    // A replay of the initial turn must not start a replacement conversation.
    if turn
        .as_ref()
        .is_some_and(|t| t.feedback.is_none() && t.native_id.is_none())
    {
        return Err(Error::runtime(
            "cannot verify the original native retry session",
            Some(span),
        ));
    }
    let _indent_guard = report::set_indent(ctx.indent);
    loop {
        check_cancel()?;
        if turn.as_ref().is_some_and(|t| t.feedback.is_some()) {
            check_step_dirs(ctx, &agent_workspace)?;
        }
        let description = checks.before(reads, writes)?;
        if *retries > 0 && !ctx.runner.is_dry_run() && turn.is_none() {
            let initial = RetryTurn::create(ctx.run_dirs, &agent_workspace, *retries)?;
            if let Some(journal) = ctx.journal {
                if let Err(err) = journal.record_retry(addr, &initial) {
                    initial.remove(ctx.run_dirs);
                    return Err(err);
                }
            }
            *turn = Some(initial);
        }
        if let Some(current) = turn.as_ref() {
            current.verify(ctx.run_dirs, &agent_workspace, *retries)?;
            spec.session_dir = Some(current.session_dir.clone());
            spec.correction = current.feedback.is_some();
            // A new correction is a new step, but replay preserves its budget.
            if spec.correction {
                spec.step_addr = extend_addr(addr, &format!("correction:{}", current.remaining));
            }
        }
        if let Some(feedback) = turn.as_ref().and_then(|current| current.feedback.as_ref()) {
            progress::activity("Retrying after a contract violation");
            spec.prompt.clone_from(feedback);
        } else {
            spec.prompt.push_str(&description);
        }
        let result = ctx.runner.run_with_name(&spec, &agent_workspace, name);
        // The adapter can recover an ID even from an interrupted initial turn.
        // Pin it before propagating interruption or checking the first output.
        if let Some(current) = turn
            .as_mut()
            .filter(|t| t.feedback.is_none() && t.native_id.is_none())
        {
            let id = match current.read_native_id(ctx.run_dirs) {
                Err(_) if result.is_err() => return result,
                other => other?,
            };
            if let Some(id) = id {
                if let Some(journal) = ctx.journal {
                    journal.record_native_id(addr, &id)?;
                }
                current.native_id = Some(id);
            }
        }
        let output = result?;
        if ctx.runner.is_dry_run() {
            return Ok(output);
        }
        let remaining = turn.as_ref().map_or(0, |current| current.remaining);
        let Some(feedback) = checks.after(writes, remaining)? else {
            if let Some(text) = output.as_deref() {
                report::publish_agent_result(text, name, agent);
            }
            return Ok(output);
        };
        let current = turn
            .as_mut()
            .expect("only a private session has a retry budget");
        current.remaining -= 1;
        current.feedback = Some(feedback);
        if let Some(journal) = ctx.journal {
            journal.record_retry(addr, current)?;
        }
    }
}

fn rebase_isolated_path(ctx: &ExecCtx<'_>, path: &Path) -> PathBuf {
    if ctx.journal.is_some_and(Journal::isolated) && !path.starts_with(&ctx.run_dirs.run_dir) {
        if let Ok(rel) = path.strip_prefix(&ctx.run_dirs.workspace) {
            return ctx.run_dirs.run_dir.join("workspace").join(rel);
        }
    }
    path.to_path_buf()
}

fn exec_shell(
    addr: &str,
    name: Option<&str>,
    command: &str,
    timeout: Option<&str>,
    env: &[(String, String)],
    ctx: &mut ExecCtx<'_>,
    span: Span,
) -> Result<Option<String>> {
    let dry_run = ctx.runner.is_dry_run();
    let expanded_command = expand_template(command, &ctx.params, &ctx.outputs, dry_run, span)
        .map_err(|mut err| {
            err.message = format!("shell: command: {}", err.message);
            err
        })?;
    if expanded_command.trim().is_empty() {
        return Err(Error::runtime(
            "shell: expanded command must not be blank",
            Some(span),
        ));
    }
    let mut expanded_env = Vec::with_capacity(env.len());
    for (key, value) in env {
        let expanded = expand_template(value, &ctx.params, &ctx.outputs, dry_run, span).map_err(
            |mut err| {
                err.message = format!("shell: env '{key}': {}", err.message);
                err
            },
        )?;
        expanded_env.push((key.clone(), expanded));
    }
    let timeout = match timeout {
        Some(raw) => crate::config::parse_duration(raw)
            .map_err(|message| Error::runtime(format!("shell: :timeout: {message}"), Some(span)))?,
        None => ctx.runner.bash_timeout(),
    };
    let request = BashRequest {
        step_id: crate::journal::static_step_id(addr),
        step_addr: addr,
        name,
        command: &expanded_command,
        env: &expanded_env,
        workspace: ctx.workspace,
        run_dirs: ctx.run_dirs,
        run_id: ctx.run_id,
        timeout,
    };
    progress::activity(command);
    let raw = ctx.runner.run_bash(&request)?;
    if dry_run || name.is_none() {
        return Ok(None);
    }
    let raw = raw.ok_or_else(|| {
        Error::runtime(
            "shell runner did not return stdout for a named shell step",
            Some(span),
        )
    })?;
    let text = String::from_utf8(raw).map_err(|_| {
        Error::runtime(
            format!(
                "shell '{}': stdout is not valid UTF-8",
                name.unwrap_or_default()
            ),
            Some(span),
        )
    })?;
    let text = text.trim_end_matches(['\r', '\n']).to_string();
    if text.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(text))
    }
}

fn resolve_resource_target(
    target: &Locator,
    ctx: &ExecCtx<'_>,
    form: &str,
    span: Span,
) -> Result<(PathBuf, PathBuf)> {
    let label = target.path();
    let error =
        |message: &str| Error::runtime(format!("{form}: resource '{label}' {message}"), Some(span));
    let (resolved, source_root) = target
        .resolved
        .as_deref()
        .zip(ctx.source_root)
        .ok_or_else(|| error("was not resolved at load time"))?;
    if ctx.journal.is_some_and(Journal::has_snapshots) {
        // A resource root can straddle the checkout boundary. Keep both paths
        // in the loader's namespace, not the private execution workspace.
        return Ok((resolved.to_owned(), source_root.to_owned()));
    }
    let path = rebase_isolated_path(ctx, resolved);
    // Keep the loaded root as the boundary even if an earlier step replaced it.
    let root = rebase_isolated_path(ctx, source_root);
    checked_path(
        &root,
        &path,
        &root,
        MissingPath::Reject,
        "source root",
        error,
    )?;
    // Keep the loaded path as the journal key even for an in-root redirect.
    Ok((path, root))
}

fn resolve_script_target(
    target: &Locator,
    ctx: &ExecCtx<'_>,
    span: Span,
) -> Result<(PathBuf, Option<PathBuf>)> {
    let label = target.path();
    let (path, declared) = match &target.kind {
        LocatorKind::Resource(_) => {
            let (path, _) = resolve_resource_target(target, ctx, "run-script", span)?;
            if ctx.journal.is_some_and(Journal::has_snapshots) {
                return Ok((path, None));
            }
            (path, None)
        }
        LocatorKind::Workspace(_) => (
            resolve_in_workspace(ctx.workspace, label, Some(span))?,
            Some(ctx.workspace.join(label)),
        ),
        LocatorKind::Artifact(_) => {
            let base = &ctx.run_dirs.artifacts_dir;
            (
                resolve_in_workspace(base, label, Some(span))?,
                Some(base.join(label)),
            )
        }
    };
    let meta = fs::metadata(&path).map_err(|err| {
        Error::runtime(
            format!("run-script: script '{label}' is not accessible: {err}"),
            Some(span),
        )
    })?;
    if !meta.is_file() {
        return Err(Error::runtime(
            format!("run-script: script '{label}' must be a regular file"),
            Some(span),
        ));
    }
    Ok((path, declared))
}

#[allow(clippy::too_many_arguments)]
fn exec_script(
    addr: &str,
    name: Option<&str>,
    target: &Locator,
    interpreter: Option<&str>,
    args: &[String],
    timeout: Option<&str>,
    env: &[(String, String)],
    ctx: &mut ExecCtx<'_>,
    span: Span,
) -> Result<Option<String>> {
    let dry_run = ctx.runner.is_dry_run();
    let (script, declared) = resolve_script_target(target, ctx, span)?;
    let saved = ctx
        .journal
        .filter(|j| declared.is_none() && j.has_snapshots())
        .map(|j| j.snapshot_script(&script))
        .transpose()?;
    let mut expanded_args = Vec::with_capacity(args.len());
    for (index, arg) in args.iter().enumerate() {
        let expanded =
            expand_template(arg, &ctx.params, &ctx.outputs, dry_run, span).map_err(|mut err| {
                err.message = format!("run-script: :args[{index}]: {}", err.message);
                err
            })?;
        expanded_args.push(expanded);
    }
    let mut expanded_env = Vec::with_capacity(env.len());
    for (key, value) in env {
        let expanded = expand_template(value, &ctx.params, &ctx.outputs, dry_run, span).map_err(
            |mut err| {
                err.message = format!("run-script: env '{key}': {}", err.message);
                err
            },
        )?;
        expanded_env.push((key.clone(), expanded));
    }
    let timeout = match timeout {
        Some(raw) => crate::config::parse_duration(raw).map_err(|message| {
            Error::runtime(format!("run-script: :timeout: {message}"), Some(span))
        })?,
        None => ctx.runner.bash_timeout(),
    };
    if !dry_run {
        if let Some(journal) = ctx
            .journal
            .filter(|j| declared.is_some() || !j.has_snapshots())
        {
            let bytes = fs::read(&script).map_err(|err| {
                Error::runtime(
                    format!("run-script: failed to read '{}': {err}", target.path()),
                    Some(span),
                )
            })?;
            if let Some(declared) = declared {
                journal.ensure_loaded_source(&declared, &script, &bytes)?;
            } else {
                journal.ensure_source_bytes(&script, &bytes)?;
            }
        }
    }
    let request = ScriptRequest {
        step_id: crate::journal::static_step_id(addr),
        step_addr: addr,
        name,
        interpreter,
        script: saved.as_ref().map_or(&script, |s| &s.path),
        args: &expanded_args,
        env: &expanded_env,
        workspace: ctx.workspace,
        run_dirs: ctx.run_dirs,
        run_id: ctx.run_id,
        timeout,
    };
    progress::activity(target.path());
    let raw = ctx.runner.run_script(&request)?;
    if dry_run || name.is_none() {
        return Ok(None);
    }
    let raw = raw.ok_or_else(|| {
        Error::runtime(
            "run-script runner did not return stdout for a named run-script step",
            Some(span),
        )
    })?;
    let text = String::from_utf8(raw).map_err(|_| {
        Error::runtime(
            format!(
                "run-script '{}': stdout is not valid UTF-8",
                name.unwrap_or_default()
            ),
            Some(span),
        )
    })?;
    let text = text.trim_end_matches(['\r', '\n']).to_string();
    if text.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(text))
    }
}

fn child_address_path(ctx: &ExecCtx<'_>, source_key: &Path) -> PathBuf {
    if let Ok(rel) = source_key.strip_prefix(&ctx.run_dirs.artifacts_dir) {
        return Path::new("artifacts").join(rel);
    }
    if let Ok(rel) = source_key.strip_prefix(ctx.canonical_artifacts) {
        return Path::new("artifacts").join(rel);
    }
    let execution_workspace = ctx.run_dirs.run_dir.join("workspace");
    if let Ok(rel) = source_key.strip_prefix(&execution_workspace) {
        return rel.to_path_buf();
    }
    if let Ok(rel) = source_key.strip_prefix(ctx.workspace) {
        return rel.to_path_buf();
    }
    if let Ok(rel) = source_key.strip_prefix(&ctx.run_dirs.workspace) {
        return rel.to_path_buf();
    }
    source_key.to_path_buf()
}

fn load_child_source(
    target: &Locator,
    ctx: &ExecCtx<'_>,
    span: Span,
) -> Result<(PathBuf, PathBuf, String)> {
    let label = target.path();
    let (declared, root) = match &target.kind {
        LocatorKind::Workspace(_) => {
            let root = if ctx.journal.is_some_and(Journal::has_snapshots) {
                ctx.workspace.to_owned()
            } else {
                fs::canonicalize(ctx.workspace).unwrap_or_else(|_| ctx.workspace.to_owned())
            };
            (ctx.workspace.join(label), root)
        }
        LocatorKind::Artifact(_) => (
            ctx.run_dirs.artifacts_dir.join(label),
            ctx.canonical_artifacts.to_owned(),
        ),
        LocatorKind::Resource(_) => resolve_resource_target(target, ctx, "run-file", span)?,
    };
    if let Some(journal) = ctx.journal.filter(|j| j.has_snapshots()) {
        if let Some((full, bytes)) = journal.snapshot_source(&declared)? {
            if !full.starts_with(&root)
                || full
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
            {
                return Err(Error::runtime(
                    format!("run-file: '{label}' resolves outside the source root"),
                    Some(span),
                ));
            }
            let source = String::from_utf8(bytes).map_err(|err| {
                Error::runtime(
                    format!("run-file: failed to read '{label}': {err}"),
                    Some(span),
                )
            })?;
            return Ok((full, root, source));
        }
        if matches!(target.kind, LocatorKind::Resource(_)) {
            return Err(Error::runtime(
                format!("run-file: missing source snapshot for '{label}'"),
                Some(span),
            ));
        }
    }
    let full = match &target.kind {
        LocatorKind::Workspace(_) => resolve_in_workspace(ctx.workspace, label, Some(span))?,
        LocatorKind::Artifact(_) => {
            resolve_in_workspace(&ctx.run_dirs.artifacts_dir, label, Some(span))?
        }
        LocatorKind::Resource(_) => declared.clone(),
    };
    let read_error = |err| {
        Error::runtime(
            format!("run-file: failed to read '{label}': {err}"),
            Some(span),
        )
    };
    if !fs::metadata(&full).map_err(read_error)?.is_file() {
        return Err(Error::runtime(
            format!("run-file: '{label}' must be a regular .dfl file"),
            Some(span),
        ));
    }
    // A previously unseen symlink may name a child already loaded under
    // another locator. Bind the new locator to the same frozen bytes.
    let saved = match ctx.journal {
        Some(journal) if declared != full => journal.snapshot_source(&full)?,
        _ => None,
    };
    let source = match saved {
        Some((target, bytes)) if target == full => String::from_utf8(bytes).map_err(|err| {
            Error::runtime(
                format!("run-file: invalid snapshot for '{label}': {err}"),
                Some(span),
            )
        })?,
        Some(_) => {
            return Err(Error::runtime(
                format!("run-file: snapshot target changed for '{label}'"),
                Some(span),
            ))
        }
        None => fs::read_to_string(&full).map_err(read_error)?,
    };
    if let Some(journal) = ctx.journal {
        // Bind the lexical locator before parsing, even if the child fails validation.
        if journal.has_snapshots() {
            journal.freeze_source(&declared, &full, source.as_bytes())?;
        } else {
            journal.ensure_source(&declared, &source)?;
        }
    }
    Ok((full, root, source))
}

fn exec_run_file(
    name: Option<&str>,
    target: &Locator,
    params: &Params,
    ctx: &mut ExecCtx<'_>,
    span: Span,
    addr: &str,
) -> Result<Flow> {
    let label = target.path();
    // Arguments belong to the parent, even when a mock replaces the child.
    let mut raw_child_params = Params::new();
    let mut unresolved_params = HashSet::new();
    for (key, value) in params {
        if ctx.runner.is_dry_run()
            && parse_template(value).into_iter().any(|part| match part {
                TemplatePart::Output { name, optional } => {
                    ctx.outputs.get(name).map_or(!optional, |v| v.unresolved)
                }
                TemplatePart::Placeholder(name) => ctx.unresolved_params.contains(name),
                TemplatePart::Text(_) => false,
            })
        {
            unresolved_params.insert(key.clone());
        }
        let expanded = expand_template(
            value,
            &ctx.params,
            &ctx.outputs,
            ctx.runner.is_dry_run(),
            span,
        )
        .map_err(|mut err| {
            err.message = format!("run-file '{label}': parameter :{key}: {}", err.message);
            err
        })?;
        raw_child_params.insert(key.clone(), expanded);
    }
    if let Some(output) = ctx.runner.mock_file(label, ctx.workspace)? {
        return Ok(Flow::Return(Some(output.into())));
    }
    let (full, child_source_root, source) = load_child_source(target, ctx, span)?;
    let child = crate::loader::load_tracked_in(
        &source,
        &full,
        ctx.workspace,
        &child_source_root,
        ctx.in_parallel,
        ctx.runner.uses_codex(),
        ctx.journal,
    )
    .map_err(|mut err| {
        err.message = format!("run-file '{label}': {}", err.message);
        err
    })?;
    if child.library {
        return Err(Error::runtime(
            format!("run-file '{label}': cannot execute a library"),
            Some(span),
        ));
    }
    check_isolation(&child, ctx.journal.map(Journal::isolated), ctx.runner).map_err(
        |mut err| {
            err.message = format!("run-file '{label}': {}", err.message);
            err.span = Some(span);
            err
        },
    )?;
    let child_workspace = resolve_program_workspace(&child, ctx.workspace).map_err(|mut err| {
        err.message = format!("run-file '{label}': {}", err.message);
        err
    })?;
    let child_params = resolve_runtime_params(&child, &raw_child_params).map_err(|mut err| {
        err.message = format!("run-file '{label}': {}", err.message);
        err
    })?;
    let canonical = if ctx.journal.is_some_and(Journal::has_snapshots) {
        rebase_isolated_path(ctx, &full)
    } else {
        full.canonicalize().unwrap_or_else(|_| full.clone())
    };
    if ctx.stack.contains(&canonical) {
        return Err(Error::runtime(
            format!("run-file: recursive inclusion of '{label}'"),
            Some(span),
        ));
    }
    let mut child_stack = ctx.stack.clone();
    child_stack.push(canonical);
    let format = ctx.runner.output_format();
    let depth = ctx.depth + 1;
    let indent = "  ".repeat(ctx.indent);
    let target_label = match name {
        Some(name) => format!("{} {}", report::bold(name), report::bold_cyan(label)),
        None => report::bold_cyan(label),
    };
    let text = format!(
        "{indent}{} {} {target_label}  {} {depth}",
        report::cyan(report::marker_run_file()),
        report::bold("run-file"),
        report::dim("depth")
    );
    report::emit_line(format, &text, || {
        format!(
            "{{\"type\":\"run_file\",\"run_id\":{},\"name\":{},\"target\":{},\"depth\":{depth}}}",
            json_string(ctx.run_id),
            json_optional_string(name),
            json_string(label),
        )
    });
    // Keep child addresses compatible with existing journals.
    let address_path = child_address_path(ctx, &full);
    let child_prefix = extend_addr(addr, &format!("child:{}", address_path.display()));
    exec_program(
        &child,
        &child_workspace,
        ctx.runner,
        &child_params,
        unresolved_params,
        ctx.run_dirs,
        ctx.canonical_artifacts,
        ctx.models,
        ctx.default_vars,
        depth,
        ctx.indent + 1,
        child_stack,
        ctx.run_id,
        ctx.journal,
        ctx.in_parallel,
        &child_prefix,
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    Bool(bool),
    Str(String),
}

fn eval_bool(expr: &Expr, ctx: &ExecCtx<'_>) -> Result<bool> {
    match eval_expr(expr, ctx)? {
        Value::Bool(b) => Ok(b),
        Value::Str(_) => Err(Error::runtime(
            "expected boolean expression, got string",
            Some(expr.span),
        )),
    }
}

fn eval_str(expr: &Expr, ctx: &ExecCtx<'_>) -> Result<String> {
    match eval_expr(expr, ctx)? {
        Value::Str(s) => Ok(s),
        Value::Bool(_) => Err(Error::runtime(
            "expected string, got boolean expression",
            Some(expr.span),
        )),
    }
}

fn eval_expr(expr: &Expr, ctx: &ExecCtx<'_>) -> Result<Value> {
    match &expr.kind {
        ExprKind::Bool(b) => Ok(Value::Bool(*b)),
        ExprKind::Selected(name,id) => Ok(Value::Bool(ctx.selections.get(name).is_some_and(|ids|ids.contains(id)))),
        ExprKind::Str(s) => Ok(Value::Str(s.clone())),
        ExprKind::Artifact(path) => {
            let full = ctx.run_dirs.artifacts_dir.join(path);
            checked_artifact_path(ctx, &full, expr.span)?;
            Ok(Value::Str(full.to_string_lossy().into_owned()))
        }
        ExprKind::Output(name) => match ctx.outputs.get(name) {
            Some(output) => Ok(Value::Str(output.to_string())),
            None if ctx.runner.is_dry_run() => Ok(Value::Str(format!("<output:{name}>"))),
            None => Err(Error::runtime(
                format!("output: '{name}' has not produced output"),
                Some(expr.span),
            )),
        },
        ExprKind::Param(name) => match ctx.params.get(name) {
            Some(value) => Ok(Value::Str(value.clone())),
            None if name == "prompt" => Err(Error::runtime(
                "param: parameter 'prompt' was not provided (use --prompt, --param prompt=..., or run-file)",
                Some(expr.span),
            )),
            None => Err(Error::runtime(
                format!(
                    "param: parameter '{name}' was not provided (use --param {name}=... or run-file)"
                ),
                Some(expr.span),
            )),
        },
        ExprKind::Call { name, args } => match name.as_str() {
            "not" => Ok(Value::Bool(!eval_bool(&args[0], ctx)?)),
            "and" => {
                for arg in args {
                    if !eval_bool(arg, ctx)? {
                        return Ok(Value::Bool(false));
                    }
                }
                Ok(Value::Bool(true))
            }
            "or" => {
                for arg in args {
                    if eval_bool(arg, ctx)? {
                        return Ok(Value::Bool(true));
                    }
                }
                Ok(Value::Bool(false))
            }
            "concat" => {
                let mut out = String::new();
                for arg in args {
                    out.push_str(&eval_str(arg, ctx)?);
                }
                Ok(Value::Str(out))
            }
            "exists?" => {
                let path = eval_str(&args[0], ctx)?;
                let full = resolve_predicate_path(ctx, &path, expr.span)?;
                Ok(Value::Bool(full.exists()))
            }
            "read-file" => {
                let path = eval_str(&args[0], ctx)?;
                let full = resolve_predicate_path(ctx, &path, expr.span)?;
                let content = fs::read_to_string(&full).map_err(|err| {
                    Error::runtime(
                        format!("read-file: failed to read '{path}': {err}"),
                        Some(expr.span),
                    )
                })?;
                Ok(Value::Str(content))
            }
            "equal?" => {
                let left = eval_expr(&args[0], ctx)?;
                let right = eval_expr(&args[1], ctx)?;
                match (&left, &right) {
                    (Value::Bool(a), Value::Bool(b)) => Ok(Value::Bool(a == b)),
                    (Value::Str(a), Value::Str(b)) => Ok(Value::Bool(a == b)),
                    _ => Err(Error::runtime(
                        "function 'equal?': arguments must have the same type",
                        Some(expr.span),
                    )),
                }
            }
            "starts-with?" => {
                let text = eval_str(&args[0], ctx)?;
                let prefix = eval_str(&args[1], ctx)?;
                Ok(Value::Bool(text.starts_with(&prefix)))
            }
            "contains?" => {
                let text = eval_str(&args[0], ctx)?;
                let needle = eval_str(&args[1], ctx)?;
                Ok(Value::Bool(text.contains(&needle)))
            }
            other => Err(Error::runtime(
                format!("unknown function '{other}'"),
                Some(expr.span),
            )),
        },
    }
}

fn resolve_workspace(base: &Path, rel: &str, span: Option<Span>, what: &str) -> Result<PathBuf> {
    let path = Path::new(rel);
    if path.is_absolute()
        || rel.starts_with('/')
        || rel.starts_with('\\')
        || rel.starts_with('~')
        || has_parent_component(rel)
    {
        return Err(Error::runtime(
            format!("{what}: invalid working directory path '{rel}'"),
            span,
        ));
    }
    let candidate = base.join(path);
    ensure_confined(base, &candidate, rel, span, what)
}

fn ensure_confined(
    base: &Path,
    candidate: &Path,
    rel: &str,
    span: Option<Span>,
    what: &str,
) -> Result<PathBuf> {
    confined_path(base, candidate, rel, span, what, false)
}

fn confined_path(
    base: &Path,
    candidate: &Path,
    rel: &str,
    span: Option<Span>,
    what: &str,
    compare_aliases: bool,
) -> Result<PathBuf> {
    let canonical_base = fs::canonicalize(base).map_err(|err| {
        Error::runtime(
            format!(
                "{what}: failed to resolve base directory '{}': {err}",
                base.display()
            ),
            span,
        )
    })?;
    let missing = if compare_aliases {
        MissingPath::CompareAliases
    } else {
        MissingPath::Preserve
    };
    checked_path(
        base,
        candidate,
        &canonical_base,
        missing,
        "allowed directory",
        |message| Error::runtime(format!("{what}: path '{rel}' {message}"), span),
    )
}

pub(crate) enum MissingPath {
    Reject,
    Preserve,
    CompareAliases,
}

/// Check each component, including those introduced by symlinks. The lexical
/// starting directory may be an alias or a resource directory below the root.
pub(crate) fn checked_path(
    base: &Path,
    candidate: &Path,
    root: &Path,
    missing: MissingPath,
    boundary: &str,
    error: impl Fn(&str) -> Error,
) -> Result<PathBuf> {
    let outside = || error(&format!("resolves outside the {boundary}"));
    let start = if candidate.starts_with(base) {
        base
    } else {
        root
    };
    let relative = candidate.strip_prefix(start).map_err(|_| outside())?;
    let resolve = |path: &Path| {
        let canonical =
            fs::canonicalize(path).map_err(|err| error(&format!("cannot be resolved: {err}")))?;
        if !canonical.starts_with(root) {
            return Err(outside());
        }
        Ok(canonical)
    };
    let mut canonical = resolve(start)?;
    let mut parts = relative.iter();
    let mut targets: Vec<std::ffi::OsString> = Vec::new();
    // Bound cycles explicitly since each read_link follows only one hop.
    let mut links_left = 40;
    loop {
        let suffix = parts.as_path();
        // Finish each link target before resuming the possibly missing suffix.
        let link_part = targets.pop();
        let Some(part) = link_part.as_deref().or_else(|| parts.next()) else {
            // Preserve the OS checks for trailing directory syntax.
            return resolve(candidate);
        };
        let probe = canonical.join(part);
        match fs::symlink_metadata(&probe) {
            Ok(meta) if meta.is_symlink() => {
                if links_left == 0 {
                    return Err(error("cannot be resolved: too many symbolic links"));
                }
                links_left -= 1;
                let target = fs::read_link(&probe)
                    .map_err(|err| error(&format!("cannot be resolved: {err}")))?;
                let rest = if let Ok(rest) = target.strip_prefix(root) {
                    canonical = root.to_path_buf();
                    rest
                } else if target.is_absolute() {
                    // An absolute target may use the trusted lexical base alias.
                    let rest = target.strip_prefix(start).map_err(|_| outside())?;
                    canonical = resolve(start)?;
                    rest
                } else {
                    target.as_path()
                };
                targets.extend(rest.iter().rev().map(ToOwned::to_owned));
            }
            Ok(_) => canonical = resolve(&probe)?,
            Err(err) if link_part.is_some() => {
                return Err(error(&format!("cannot be resolved: {err}")));
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return match missing {
                    MissingPath::Reject => Err(error(&format!("cannot be resolved: {err}"))),
                    MissingPath::Preserve => Ok(candidate.to_path_buf()),
                    MissingPath::CompareAliases => Ok(canonical.join(suffix)),
                };
            }
            Err(err) => return Err(error(&format!("cannot be inspected: {err}"))),
        }
    }
}

/// Ensures `candidate` stays within `base` even through existing symlinks.
pub fn ensure_confined_path(
    base: &Path,
    candidate: &Path,
    span: Option<Span>,
    what: &str,
) -> Result<PathBuf> {
    let rel = candidate
        .strip_prefix(base)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| candidate.to_string_lossy().into_owned());
    ensure_confined(base, candidate, &rel, span, what)
}

/// The runner may not have created the per-run directory yet. Resolve the
/// existing prefix so an unchanged alias compares equal on resume.
pub(crate) fn log_dir_target(meta: &JournalMeta, run_dir: &Path) -> Result<PathBuf> {
    let (base, dir) = match &meta.log_root {
        Some(root) => (
            meta.log_base.as_deref().unwrap_or(root),
            root.join(&meta.run_id),
        ),
        None => (run_dir, run_dir.join("logs")),
    };
    confined_path(
        base,
        &dir,
        &dir.to_string_lossy(),
        None,
        "log directory",
        true,
    )
}

/// Keep the original canonical parent across steps. Resolving both the base
/// and the candidate again would trust a redirected base.
#[derive(Clone)]
pub(crate) struct PinnedDir {
    canonical: PathBuf,
    what: &'static str,
}

impl PinnedDir {
    pub(crate) fn for_file(path: &Path, what: &'static str) -> Result<Self> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let canonical = fs::canonicalize(parent).map_err(|err| {
            Error::runtime(
                format!(
                    "failed to resolve directory for {what} '{}': {err}",
                    path.display()
                ),
                None,
            )
        })?;
        Ok(Self { canonical, what })
    }

    pub(crate) fn canonical(&self) -> &Path {
        &self.canonical
    }

    pub(crate) fn check_parent(&self, path: &Path) -> Result<()> {
        if Self::for_file(path, self.what)?.canonical != self.canonical {
            return Err(Error::runtime(
                format!(
                    "{} '{}' resolves outside its original directory",
                    self.what,
                    path.display()
                ),
                None,
            ));
        }
        Ok(())
    }

    pub(crate) fn check_file(&self, path: &Path) -> Result<fs::Metadata> {
        self.check_parent(path)?;
        let metadata = fs::symlink_metadata(path).map_err(|err| {
            Error::runtime(
                format!(
                    "failed to inspect {} '{}': {err}",
                    self.what,
                    path.display()
                ),
                None,
            )
        })?;
        if !metadata.is_file() {
            return Err(Error::runtime(
                format!("{} '{}' must be a regular file", self.what, path.display()),
                None,
            ));
        }
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::nlink(&metadata) != 1 {
            return Err(Error::runtime(
                format!(
                    "refusing to write hard-linked {} '{}'",
                    self.what,
                    path.display()
                ),
                None,
            ));
        }
        Ok(metadata)
    }
}

fn resolve_predicate_path(ctx: &ExecCtx<'_>, rel: &str, span: Span) -> Result<PathBuf> {
    if has_parent_component(rel) {
        return Err(Error::runtime(
            format!("path '{rel}' must not contain '..'"),
            Some(span),
        ));
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return checked_artifact_path(ctx, path, span);
    }
    resolve_in_workspace(ctx.workspace, rel, Some(span))
}

fn checked_artifact_path(ctx: &ExecCtx<'_>, path: &Path, span: Span) -> Result<PathBuf> {
    let artifacts_dir = &ctx.run_dirs.artifacts_dir;
    if !path.starts_with(artifacts_dir) {
        return Err(Error::runtime(
            format!("path '{}' must be relative", path.display()),
            Some(span),
        ));
    }
    if fs::canonicalize(artifacts_dir).ok().as_deref() != Some(ctx.canonical_artifacts) {
        return Err(Error::runtime(
            format!(
                "artifacts directory '{}' changed or cannot be resolved",
                artifacts_dir.display()
            ),
            Some(span),
        ));
    }
    checked_path(
        artifacts_dir,
        path,
        ctx.canonical_artifacts,
        MissingPath::Preserve,
        "allowed directory",
        |message| Error::runtime(format!("path '{}' {message}", path.display()), Some(span)),
    )
}

pub(crate) fn resolve_agent_path(
    path: &AgentPath,
    agent_workspace: &Path,
    run_dirs: &RunDirs,
    span: Option<Span>,
) -> Result<PathBuf> {
    match &path.kind {
        crate::ast::AgentPathKind::Workspace(rel) => {
            resolve_in_workspace(agent_workspace, rel, span)
        }
        crate::ast::AgentPathKind::Artifact(rel) => {
            resolve_in_workspace(&run_dirs.artifacts_dir, rel, span)
        }
    }
}

/// Resolves a relative path inside `workspace` and rejects lexical or
/// symlink-based escapes from that base directory.
pub fn resolve_in_workspace(workspace: &Path, rel: &str, span: Option<Span>) -> Result<PathBuf> {
    resolve_relative(workspace, rel, span, false)
}

pub(crate) fn resolve_contract_path(
    workspace: &Path,
    rel: &str,
    span: Option<Span>,
) -> Result<PathBuf> {
    resolve_relative(workspace, rel, span, true)
}

fn resolve_relative(
    workspace: &Path,
    rel: &str,
    span: Option<Span>,
    compare_aliases: bool,
) -> Result<PathBuf> {
    let path = Path::new(rel);
    if path.is_absolute() || rel.starts_with('/') || rel.starts_with('\\') || rel.starts_with('~') {
        return Err(Error::runtime(
            format!("path '{rel}' must be relative"),
            span,
        ));
    }
    if has_parent_component(rel) {
        return Err(Error::runtime(
            format!("path '{rel}' must not contain '..'"),
            span,
        ));
    }
    let candidate = workspace.join(path);
    confined_path(workspace, &candidate, rel, span, "path", compare_aliases)
}

/// A no-op runner convenient for tests and simple embeddings.
pub struct NoopRunner;

impl AgentRunner for NoopRunner {
    fn run(&self, _agent: &AgentSpec, _workspace: &Path) -> Result<Option<String>> {
        Ok(None)
    }

    fn run_bash(&self, _bash: &BashRequest<'_>) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn run_script(&self, _script: &ScriptRequest<'_>) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
}

/// Simple invocation counter, useful in tests and debugging.
#[derive(Debug, Default)]
pub struct CountingRunner {
    pub counts: std::sync::Mutex<HashMap<String, usize>>,
}

impl AgentRunner for CountingRunner {
    fn is_dry_run(&self) -> bool {
        true
    }

    fn run(&self, agent: &AgentSpec, _workspace: &Path) -> Result<Option<String>> {
        let mut counts = self
            .counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *counts.entry(agent.name.clone()).or_insert(0) += 1;
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_program;

    #[test]
    fn explicit_failure_keeps_its_diagnostic_through_parallel_and_run_file() {
        let workspace = env::temp_dir().join(format!("dfl-fail-{}", new_run_id()));
        fs::create_dir(&workspace).unwrap();
        fs::write(workspace.join("child.dfl"), "(dfl 1)\n(fail \"stop\")").unwrap();
        let program = parse_program(r#"(dfl 1) (parallel (run-file "child.dfl"))"#).unwrap();
        let err = run_program(&program, &workspace, &mut NoopRunner).unwrap_err();
        fs::remove_dir_all(&workspace).unwrap();

        assert!(err.is_workflow_failure());
        assert!(!err.is_interrupted());
        assert!(!err.is_publication_failure());
        assert_eq!(err.to_string(), "2:1: runtime: stop");
        assert!(!Error::runtime("stop", err.span).is_workflow_failure());
    }

    #[test]
    fn library_execution_fails_before_creating_a_run() {
        let program = parse_program("(dfl 1 :type library) (agent worker)").unwrap();
        let workspace = env::temp_dir().join(format!("dfl-library-{}", new_run_id()));
        let err = run_program(&program, &workspace, &mut NoopRunner).unwrap_err();
        assert!(err.message.contains("cannot execute a library"));
        assert!(!workspace.exists());
    }

    #[test]
    fn dry_run_checks_the_planned_mode_without_creating_a_checkout() {
        let workspace = env::temp_dir().join(format!("dfl-preview-{}", new_run_id()));
        fs::create_dir(&workspace).unwrap();
        let program = parse_program(r#"(dfl 1 :isolate #t) (run-file "child.dfl")"#).unwrap();
        let err = run_program(&program, &workspace, &mut NoopRunner).unwrap_err();
        assert!(err.message.contains(":isolate #t"));
        assert!(!workspace.join(".dfl").exists());

        let mut runner = crate::runner::DryRunRunner::default().with_isolation(true);
        let child = workspace.join("child.dfl");
        fs::write(&child, "(dfl 1 :isolate #f) (return)").unwrap();
        let err = run_program(&program, &workspace, &mut runner).unwrap_err();
        assert!(err.message.contains("child.dfl"));
        assert!(err.message.contains(":isolate #f"));
        fs::write(child, "(dfl 1 :isolate #t) (return)").unwrap();
        run_program(&program, &workspace, &mut runner).unwrap();
        fs::remove_dir_all(&workspace).unwrap();
    }

    #[test]
    fn dry_run_skips_loops_over_unresolved_child_returns_but_keeps_previews() {
        let workspace = env::temp_dir().join(format!("dfl-preview-{}", new_run_id()));
        fs::create_dir(&workspace).unwrap();
        fs::write(
            workspace.join("plan.dfl"),
            r#"(dfl 1) (agent planner) (run planner "plan") (return (output "planner"))"#,
        )
        .unwrap();
        fs::write(
            workspace.join("nested.dfl"),
            r#"(dfl 1) (run-file plan "plan.dfl")
               (return (concat "[\"" (output "plan") "\"]"))"#,
        )
        .unwrap();
        fs::write(
            workspace.join("echo.dfl"),
            r#"(dfl 1) (return (param "prompt"))"#,
        )
        .unwrap();
        let program = parse_program(
            r#"(dfl 1)
               (run-file direct "plan.dfl")
               (for-in item (output "direct") (fail "unresolved direct return"))
               (parallel (run-file nested "nested.dfl"))
               (run-file echoed "echo.dfl" "{{output:nested}}")
               (if (not (equal? (output "echoed") "[\"<output:planner>\"]")) (fail "lost preview"))
               (for-in item (output "nested") (fail "parsed a preview as JSON"))
               (for-in item (output "echoed") (fail "lost parameter provenance"))"#,
        )
        .unwrap();
        let result = run_program(
            &program,
            &workspace,
            &mut crate::runner::DryRunRunner::default(),
        );
        fs::remove_dir_all(&workspace).unwrap();
        result.unwrap();
    }

    #[test]
    fn dry_run_validates_literal_child_returns_that_look_like_placeholders() {
        let workspace = env::temp_dir().join(format!("dfl-preview-{}", new_run_id()));
        fs::create_dir(&workspace).unwrap();
        fs::write(
            workspace.join("child.dfl"),
            r#"(dfl 1) (return "<output:planner>")"#,
        )
        .unwrap();
        let program = parse_program(
            r#"(dfl 1) (run-file plan "child.dfl") (for-in item (output "plan") (return))"#,
        )
        .unwrap();
        let result = run_program(
            &program,
            &workspace,
            &mut crate::runner::DryRunRunner::default(),
        );
        fs::remove_dir_all(&workspace).unwrap();
        assert!(result
            .unwrap_err()
            .message
            .contains("JSON array of strings"));
    }

    #[test]
    fn blank_expanded_prompts_and_commands_trigger_on_fail() {
        for step in ["run worker", "shell"] {
            let program = parse_program(&format!(
                r#"(dfl 1) (agent worker)
                   ({step} "{{{{output?:worker}}}}" :on-fail (return))
                   (fail "handler did not run")"#
            ))
            .unwrap();
            let workspace = env::temp_dir().join(format!("dfl-blank-{}", new_run_id()));
            fs::create_dir(&workspace).unwrap();
            let result = run_program(&program, &workspace, &mut NoopRunner);
            fs::remove_dir_all(&workspace).unwrap();
            result.unwrap();
        }
    }

    #[test]
    fn parallel_merges_only_updated_results_including_blank_replacements() {
        struct Echo;
        impl AgentRunner for Echo {
            fn run(&self, agent: &AgentSpec, _: &Path) -> Result<Option<String>> {
                assert_eq!(agent.name, "worker");
                Ok(Some(agent.prompt.trim_start_matches("echo:").to_owned()))
            }
        }
        let program = parse_program(
            r#"(dfl 1)
               (agent worker)
               (run worker "old")
               (parallel (run worker "new") (run right worker "{{output:worker}}"))
               (parallel (run worker "echo:{{output?:left}}") (run left worker "{{output:worker}}"))
               (run check worker "{{output:left}}:{{output:right}}:{{output?:worker}}")
               (if (not (equal? (output "check") "new:old:")) (fail "wrong outputs"))"#,
        )
        .unwrap();
        let workspace = env::temp_dir().join(format!("dfl-parallel-{}", new_run_id()));
        fs::create_dir(&workspace).unwrap();
        let result = run_program(&program, &workspace, &mut Echo);
        fs::remove_dir_all(&workspace).unwrap();
        result.unwrap();
    }

    #[cfg(unix)]
    fn start_journal_test(
        source: &str,
        workspace: &Path,
        runner: &mut dyn AgentRunner,
    ) -> Result<()> {
        use crate::config::{DEFAULT_AGENT_TIMEOUT, DEFAULT_BASH_TIMEOUT};
        let root = workspace.join("source.dfl");
        fs::write(&root, source).unwrap();
        let program = parse_program(source).unwrap();
        run_program_from_file_with_config_and_params_and_journal(
            &program,
            workspace,
            runner,
            &Params::new(),
            &root,
            &ModelProfiles::new(),
            &AgentVars::default(),
            JournalSetup {
                isolate: program.isolate.unwrap_or(false),
                auto_apply: false,
                root_fingerprint: crate::journal::fingerprint_bytes(source.as_bytes()),
                pi_tokens: Some(vec!["pi".into()]),
                codex_tokens: None,
                agent_command: None,
                log_root: None,
                log_base: None,
                agent_timeout: DEFAULT_AGENT_TIMEOUT,
                bash_timeout: DEFAULT_BASH_TIMEOUT,
                notifications: "auto".into(),
                bell: true,
            },
        )
    }

    #[cfg(unix)]
    #[test]
    fn isolated_steps_reject_replaced_directories_before_success_or_fallback() {
        struct Worker(&'static str);
        impl AgentRunner for Worker {
            fn run_id(&self) -> Option<&str> {
                Some(self.0)
            }
            fn run(&self, _: &AgentSpec, _: &Path) -> Result<Option<String>> {
                panic!("must not launch an agent after redirection")
            }
        }
        let workspace = env::temp_dir().join(format!("dfl-step-dirs-{}", new_run_id()));
        fs::create_dir_all(workspace.join("sub")).unwrap();
        assert!(std::process::Command::new("git")
            .current_dir(&workspace)
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap())
            .args(["init", "-q", "--template="])
            .status()
            .unwrap()
            .success());
        fs::write(
            workspace.join("child.dfl"),
            r#"(dfl 1 :workspace "sub") (agent next)
               (shell "cd .. && mv sub old && ln -s .. sub") (run next "stop")"#,
        )
        .unwrap();
        fs::write(workspace.join("sub/input"), "").unwrap();
        for (id, body, expected) in [
            (
                "replace",
                r#"(shell "cd .. && mv workspace old && mkdir workspace")"#,
                "mismatched",
            ),
            (
                "fallback",
                r#"(shell "cd .. && mv workspace old && ln -s .. workspace && exit 1" :on-fail (run next "stop"))"#,
                "unsafe directory",
            ),
            (
                "parallel",
                r#"(parallel (shell "cd .. && mv artifacts old && ln -s workspace artifacts") (log "other"))"#,
                "unsafe directory",
            ),
            ("child", r#"(run-file "child.dfl")"#, "unsafe directory"),
        ] {
            let source = format!("(dfl 1 :isolate #t) (agent next) {body}");
            let err = start_journal_test(&source, &workspace, &mut Worker(id)).unwrap_err();
            assert!(err.message.contains(expected), "{id}: {err}");
            let path = workspace.join(".dfl/runs").join(id).join(JOURNAL_FILE);
            let (journal, _) = Journal::inspect_snapshot(&path).unwrap();
            let mut addr = extend_addr("root", "stmt:0");
            if id == "parallel" {
                addr = extend_addr(&addr, "branch:0");
            }
            assert!(!matches!(journal.leaf(&addr), Some(LeafOutcome::Ok { .. })));
        }
        fs::remove_dir_all(workspace).unwrap();
    }

    // Inject an I/O failure at the spawn boundary only on this test's caller thread.
    thread_local! {
        static FAIL_PARALLEL_SPAWN_AT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }

    pub(super) fn check_parallel_spawn(index: usize) -> std::io::Result<()> {
        if FAIL_PARALLEL_SPAWN_AT.with(|target| target.get() == Some(index)) {
            return Err(std::io::Error::new(
                ErrorKind::WouldBlock,
                "injected spawn failure",
            ));
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn parallel_spawn_failure_joins_started_branches_and_preserves_progress() {
        struct Worker(&'static str);
        impl AgentRunner for Worker {
            fn run_id(&self) -> Option<&str> {
                Some(self.0)
            }
            fn run(&self, agent: &AgentSpec, _: &Path) -> Result<Option<String>> {
                match (agent.name.as_str(), self.0) {
                    ("first", "error") => Err(Error::runtime("first branch failed", None)),
                    ("first", "interrupt") => Err(Error::interrupted("first branch interrupted")),
                    _ => Ok(Some(agent.name.clone())),
                }
            }
        }

        let workspace = env::temp_dir().join(format!("dfl-parallel-spawn-{}", new_run_id()));
        fs::create_dir(&workspace).unwrap();
        assert!(std::process::Command::new("git")
            .current_dir(&workspace)
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap())
            .args(["init", "-q", "--template="])
            .status()
            .unwrap()
            .success());
        let source = r#"(dfl 1 :isolate #t)
            (agent first) (agent second)
            (parallel
              (run first "start")
              (run second "must not run"))"#;
        let block = extend_addr("root", "stmt:0");
        for mode in ["success", "error", "interrupt"] {
            FAIL_PARALLEL_SPAWN_AT.with(|target| target.set(Some(1)));
            let result = start_journal_test(source, &workspace, &mut Worker(mode));
            FAIL_PARALLEL_SPAWN_AT.with(|target| target.set(None));
            let err = result.unwrap_err();
            let path = workspace.join(".dfl/runs").join(mode).join(JOURNAL_FILE);
            let (journal, raw) = Journal::inspect_snapshot(&path).unwrap();
            assert_eq!(err.phase, crate::error::Phase::Runtime);
            assert_eq!(err.is_interrupted(), mode == "interrupt", "{err}");
            assert_eq!(
                journal.status(),
                if mode == "interrupt" {
                    "interrupted"
                } else {
                    "failed"
                }
            );
            assert_eq!(journal.leaf(&extend_addr(&block, "branch:1")), None);
            assert!(!raw.contains("\"checkpoint\""));
            match mode {
                "success" => {
                    assert!(err.message.contains("branch 2"), "{err}");
                    assert!(err.message.contains("injected spawn failure"), "{err}");
                    assert_eq!(err.span.unwrap().line, 5);
                    assert_eq!(
                        journal.leaf(&extend_addr(&block, "branch:0")),
                        Some(LeafOutcome::Ok {
                            output: Some("first".into())
                        })
                    );
                }
                "error" => assert!(err.message.contains("first branch failed"), "{err}"),
                _ => assert!(err.message.contains("first branch interrupted"), "{err}"),
            }
        }
        fs::remove_dir_all(&workspace).unwrap();
    }

    #[test]
    fn mock_child_approval_rechecks_inputs_and_bypasses_parent_on_fail() {
        struct Review;
        impl AgentRunner for Review {
            fn is_mock(&self) -> bool {
                true
            }
            fn run(&self, _: &AgentSpec, _: &Path) -> Result<Option<String>> {
                unreachable!()
            }
            fn mock_gate(
                &self,
                request: &crate::journal::GateRequest,
                workspace: &Path,
            ) -> Result<crate::journal::GateDecision> {
                fs::write(workspace.join("input"), "changed").unwrap();
                Ok(crate::journal::GateDecision {
                    request_id: request.request_id.clone(),
                    action: "approve".into(),
                    comment: None,
                    selected: vec![],
                    custom: None,
                })
            }
        }
        let workspace = env::temp_dir().join(format!("dfl-mock-gate-{}", new_run_id()));
        fs::create_dir(&workspace).unwrap();
        fs::write(workspace.join("input"), "draft").unwrap();
        fs::write(
            workspace.join("child.dfl"),
            r#"(dfl 1) (gate review "Check input" :reads ("input"))"#,
        )
        .unwrap();
        let parent = parse_program(r#"(dfl 1) (run-file "child.dfl" :on-fail (return))"#).unwrap();
        let result = run_program(&parent, &workspace, &mut Review);
        fs::remove_dir_all(&workspace).unwrap();
        assert!(result.unwrap_err().message.contains("materials changed"));
    }

    #[test]
    fn mock_file_does_not_intercept_invalid_parent_arguments() {
        struct Stub;
        impl AgentRunner for Stub {
            fn run(&self, _: &AgentSpec, _: &Path) -> Result<Option<String>> {
                unreachable!()
            }
            fn mock_file(&self, _: &str, _: &Path) -> Result<Option<String>> {
                panic!("invalid arguments must not consume a mock response")
            }
        }
        let parent =
            parse_program(r#"(dfl 1) (agent a) (run-file "child.dfl" :value "{{output:a}}")"#)
                .unwrap();
        let workspace = env::temp_dir().join(format!("dfl-mock-file-{}", new_run_id()));
        fs::create_dir(&workspace).unwrap();
        let result = run_program(&parent, &workspace, &mut Stub);
        fs::remove_dir_all(&workspace).unwrap();
        assert!(result.unwrap_err().message.contains("parameter :value"));
    }

    #[test]
    fn gate_replays_decisions_without_rechecking_historical_inputs_or_finishing_early() {
        struct Review(std::sync::Mutex<Vec<String>>);
        impl AgentRunner for Review {
            fn run_id(&self) -> Option<&str> {
                Some("test")
            }
            fn run(&self, _: &AgentSpec, _: &Path) -> Result<Option<String>> {
                panic!("unexpected agent invocation")
            }
            fn gate_stopped(&self, status: &str) {
                self.0.lock().unwrap().push(status.to_owned());
            }
            fn finish_run(&self, result: &Result<()>) {
                assert!(result.is_ok());
                self.0.lock().unwrap().push("done".into());
            }
        }
        let source = r#"(dfl 1)
            (gate first "Check input" :reads ("input"))
            (gate second "Review {{output:first}}")
            (if (not (equal? (output "first") "accepted")) (fail "missing decision"))"#;
        let program = parse_program(source).unwrap();
        let workspace = env::temp_dir().join(format!("dfl-gate-{}", new_run_id()));
        fs::create_dir(&workspace).unwrap();
        fs::write(workspace.join("input"), "draft").unwrap();
        let mut runner = Review(std::sync::Mutex::default());
        start_journal_test(source, &workspace, &mut runner).unwrap();
        let path = workspace.join(".dfl/runs/test/journal.jsonl");
        for (name, instructions) in [("first", "Check input"), ("second", "Review accepted")] {
            let mut journal = Journal::load(&path).unwrap();
            assert_eq!(journal.status(), "waiting");
            let request = journal.pending_gate().unwrap();
            assert_eq!(request.name, name);
            assert_eq!(request.instructions, instructions);
            if name == "second" {
                fs::remove_file(workspace.join("input")).unwrap();
            }
            journal.set_gate_reply(crate::journal::GateDecision {
                request_id: request.request_id,
                action: "approve".into(),
                comment: (name == "first").then(|| "accepted".into()),
                selected: vec![],
                custom: None,
            });
            resume_program_from_file(&program, &mut runner, journal).unwrap();
        }
        assert_eq!(*runner.0.lock().unwrap(), ["waiting", "waiting", "done"]);
        fs::remove_dir_all(&workspace).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn correction_replays_the_pending_turn_and_skips_completed_validation() {
        use std::sync::Mutex;
        struct Retry(Mutex<Vec<(PathBuf, String)>>);
        impl AgentRunner for Retry {
            fn run_id(&self) -> Option<&str> {
                Some("test")
            }
            fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<Option<String>> {
                let session = agent.session_dir.clone().unwrap();
                assert!(session.is_dir());
                let mut calls = self.0.lock().unwrap();
                assert_eq!(agent.correction, !calls.is_empty());
                calls.push((session, agent.prompt.clone()));
                match calls.len() {
                    1 => {
                        assert!(agent.prompt.starts_with("Draft\n\nDocument contracts:"));
                        assert_eq!(agent.prompt.matches("{{prompt}}").count(), 1);
                        fs::remove_file(workspace.join("prior")).unwrap();
                        Ok(Some("not final".into()))
                    }
                    2 => Err(Error::interrupted("stop")),
                    3 => {
                        assert_eq!(calls[0].0, calls[2].0);
                        assert_eq!(calls[1], calls[2]);
                        assert!(agent.prompt.contains("missing"));
                        assert!(!agent.prompt.contains("Draft"));
                        fs::write(workspace.join("doc"), "# Title\n## Goal").unwrap();
                        Ok(Some("final".into()))
                    }
                    _ => panic!("unexpected extra turn"),
                }
            }
        }
        let source = r#"(dfl 1)
            (spec s :format markdown :title "Title" :sections ((section "Goal" :instructions "{{prompt}}")))
            (agent worker)
            (validate s "prior")
            (run worker "Draft" :writes ((file "doc" :spec s) (file "./doc" :spec s)) :retries 1
                :on-fail (fail "interrupt must not run handler"))
            (if (not (equal? (output "worker") "final")) (fail "wrong output"))"#;
        let program = parse_program(source).unwrap();
        let workspace = env::temp_dir().join(format!("dfl-retry-{}", new_run_id()));
        fs::create_dir(&workspace).unwrap();
        fs::write(workspace.join("prior"), "# Title\n## Goal").unwrap();
        let mut runner = Retry(Mutex::new(vec![]));
        let err = start_journal_test(source, &workspace, &mut runner).unwrap_err();
        assert!(err.is_interrupted(), "{err}");
        let path = workspace.join(".dfl/runs/test/journal.jsonl");
        let journal = Journal::load(&path).unwrap();
        let records = fs::read_to_string(&path).unwrap();
        assert!(records.contains("\"remaining\":0"));
        assert!(!records.contains("not final"));
        resume_program_from_file(&program, &mut runner, journal).unwrap();
        assert!(!runner.0.lock().unwrap()[0].0.exists());
        fs::remove_dir_all(&workspace).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn terminal_retry_failure_survives_repeated_resume() {
        struct Native {
            mode: &'static str,
            calls: std::sync::Mutex<Vec<PathBuf>>,
        }
        impl AgentRunner for Native {
            fn run_id(&self) -> Option<&str> {
                Some("test")
            }
            fn run(&self, agent: &AgentSpec, _: &Path) -> Result<Option<String>> {
                let session = agent.session_dir.as_ref().unwrap();
                let mut calls = self.calls.lock().unwrap();
                calls.push(session.clone());
                assert!(calls.len() <= 2);
                if self.mode == "no marker" {
                    return Err(Error::interrupted("before identity"));
                }
                if !agent.correction {
                    fs::write(session.join("session.id"), "original").unwrap();
                    if self.mode == "initial" {
                        return Err(Error::interrupted("initial with identity"));
                    }
                } else if self.mode != "exhausted" {
                    return Err(Error::interrupted("pending correction"));
                }
                Ok(None)
            }
        }
        let source = r#"(dfl 1)
            (spec s :format markdown :title "Title" :sections ((section "Goal")))
            (agent worker)
            (run worker "Draft" :writes ((file "doc" :spec s)) :retries 1)"#;
        let program = parse_program(source).unwrap();
        for mode in ["no marker", "exhausted", "initial", "changed", "removed"] {
            let workspace = env::temp_dir().join(format!("dfl-retry-{}", new_run_id()));
            fs::create_dir(&workspace).unwrap();
            let mut runner = Native {
                mode,
                calls: std::sync::Mutex::new(vec![]),
            };
            let err = start_journal_test(source, &workspace, &mut runner).unwrap_err();
            assert_eq!(err.is_interrupted(), mode != "exhausted");
            let path = workspace.join(".dfl/runs/test/journal.jsonl");
            let calls = runner.calls.lock().unwrap().clone();
            match mode {
                "initial" | "changed" => {
                    assert!(fs::read_to_string(&path)
                        .unwrap()
                        .contains(r#""native_id":"original""#));
                    fs::write(calls[0].join("session.id"), "replacement").unwrap();
                }
                "removed" => fs::remove_dir_all(&calls[0]).unwrap(),
                _ => {}
            }
            let mut first = None;
            for _ in 0..2 {
                let mut attempts = 0;
                let err = loop {
                    let journal = Journal::load(&path).unwrap();
                    match resume_program_from_file(&program, &mut runner, journal) {
                        Ok(()) => panic!("resume should fail"),
                        Err(err) if err.message.contains("is still active") && attempts < 400 => {
                            attempts += 1;
                            std::thread::sleep(std::time::Duration::from_millis(5));
                        }
                        Err(err) => break err,
                    }
                };
                assert!(
                    err.message.contains(if mode == "exhausted" {
                        "missing"
                    } else {
                        "session"
                    }),
                    "{err}"
                );
                assert_eq!(first.get_or_insert(err.message.clone()), &err.message);
                assert_eq!(*runner.calls.lock().unwrap(), calls);
            }
            fs::remove_dir_all(workspace).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn unbound_artifacts_keep_lexical_paths_through_an_internal_dfl_link() {
        #[derive(Default)]
        struct Inspect(std::sync::OnceLock<RunDirs>);
        impl AgentRunner for Inspect {
            fn configure_run(&self, dirs: &RunDirs) {
                self.0.set(dirs.clone()).unwrap();
            }
            fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<Option<String>> {
                let dirs = self.0.get().unwrap();
                assert!(dirs.run_dir.starts_with(workspace.join(".dfl/runs")));
                assert_eq!(dirs.artifacts_dir, dirs.run_dir.join("artifacts"));
                let target = resolve_agent_path(&agent.writes[0], workspace, dirs, None)?;
                assert_eq!(target, dirs.artifacts_dir.join("doc"));
                fs::write(&target, "draft").unwrap();
                Ok(Some(target.display().to_string()))
            }
        }
        let program = parse_program(
            r#"(dfl 1)
            (agent worker)
            (run worker "Draft" :writes ((artifact "doc")))
            (if (not (equal? (artifact "doc") (output "worker"))) (fail "wrong artifact path"))"#,
        )
        .unwrap();
        let workspace = env::temp_dir().join(format!("dfl-unbound-{}", new_run_id()));
        fs::create_dir_all(workspace.join("state")).unwrap();
        std::os::unix::fs::symlink("state", workspace.join(".dfl")).unwrap();
        run_program(&program, &workspace, &mut Inspect::default()).unwrap();
        fs::remove_dir_all(workspace).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn contracted_artifacts_accept_an_internal_dfl_link_but_not_redirection() {
        use std::os::unix::fs::symlink;
        struct Redirect(bool);
        impl AgentRunner for Redirect {
            fn run_id(&self) -> Option<&str> {
                Some("test")
            }
            fn run(&self, _: &AgentSpec, workspace: &Path) -> Result<Option<String>> {
                let base = workspace.join(".dfl/runs/test/artifacts");
                if self.0 {
                    fs::rename(&base, base.with_file_name("moved")).unwrap();
                    symlink("moved", &base).unwrap();
                }
                fs::write(base.join("doc"), "# Title\n## Goal").unwrap();
                Ok(None)
            }
        }
        let program = parse_program(
            r#"(dfl 1)
            (spec s :format markdown :title "Title" :sections ((section "Goal")))
            (agent worker)
            (run worker "Draft" :writes ((artifact "doc" :spec s)))"#,
        )
        .unwrap();
        let workspace = env::temp_dir().join(format!("dfl-artifacts-{}", new_run_id()));
        fs::create_dir_all(workspace.join("state")).unwrap();
        symlink("state", workspace.join(".dfl")).unwrap();
        run_program(&program, &workspace, &mut Redirect(false)).unwrap();
        let err = run_program(&program, &workspace, &mut Redirect(true)).unwrap_err();
        assert!(err.message.contains("path base"), "{err}");
        fs::remove_dir_all(workspace).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn conflicts_on_missing_outputs_under_aliased_directories_prevent_launch() {
        let program = parse_program(
            r#"(dfl 1)
            (spec first :format markdown :title "T" :sections ((section "X")))
            (spec second :format markdown :title "T" :sections ((section "X")))
            (agent a)
            (run a "test" :writes ((file "dir/doc" :spec first) (file "link/doc" :spec second)))"#,
        )
        .unwrap();
        let workspace = env::temp_dir().join(format!("dfl-alias-{}", new_run_id()));
        fs::create_dir_all(workspace.join("dir")).unwrap();
        std::os::unix::fs::symlink("dir", workspace.join("link")).unwrap();
        assert_eq!(
            resolve_in_workspace(&workspace, "link/doc", None).unwrap(),
            workspace.join("link/doc")
        );
        let mut runner = CountingRunner::default();
        let err = run_program(&program, &workspace, &mut runner).unwrap_err();
        fs::remove_dir_all(&workspace).unwrap();
        assert!(err.message.contains("conflicting specs"), "{err}");
    }

    #[test]
    fn bound_optional_read_inherits_required_alias_and_logs_once() {
        struct Never(std::sync::Mutex<Vec<String>>);
        impl AgentRunner for Never {
            fn contract_error(&self, event: &str) -> Result<()> {
                self.0.lock().unwrap().push(event.to_owned());
                Ok(())
            }
            fn run(&self, _: &AgentSpec, _: &Path) -> Result<Option<String>> {
                panic!("must not launch on a missing required input")
            }
        }
        let program = parse_program(r#"(dfl 1)
            (spec s :format markdown :title "T" :sections ((section "X")))
            (agent a)
            (run a "test" :reads ("./x" (optional (file "x" :spec s)) (optional (file "x" :spec s))))"#).unwrap();
        let workspace = env::temp_dir().join(format!("dfl-read-{}", new_run_id()));
        fs::create_dir(&workspace).unwrap();
        let mut runner = Never(std::sync::Mutex::new(vec![]));
        let err = run_program(&program, &workspace, &mut runner).unwrap_err();
        fs::remove_dir_all(&workspace).unwrap();
        assert!(err.message.contains("missing"));
        let events = runner.0.into_inner().unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0].contains("\"phase\":\"read\""));
        assert!(events[0].contains("\"line\":null"));
    }
}
