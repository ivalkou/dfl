use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use dfl::adapters::pi::{parse_command_line, validate_pi_command};
use dfl::ast::{ModelProfiles, Program};
use dfl::config::{self, Config};
use dfl::console;
use dfl::error::{Error, Result};
use dfl::interp;
use dfl::journal::{self, Journal};
use dfl::report::OutputFormat;
use dfl::runner::{DryRunRunner, SubprocessRunner};
use dfl::workflow_picker::{self, escape_info_value, SelectionOutcome};

mod doctor;
mod fmt_cli;
mod history;
mod launch;
mod terminal;
use dfl::cancel;
use dfl::interp::AgentRunner;
use terminal::{Key, Terminal};

fn main() {
    if let Err(err) = run_cli() {
        console::stderr_line(&console::stderr_error_line(&err.to_string()));
        std::process::exit(if err.is_interrupted() { 130 } else { 1 });
    }
}

fn run_cli() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        print_usage();
        return Ok(());
    }

    let command = args[0].as_str();
    if command == "version" {
        if args.len() != 1 {
            return Err(Error::parse("dfl version takes no arguments", None));
        }
        println!("dfl {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if command == "test" {
        return dfl::suite::run(&args[1..]);
    }
    if command == "fmt" {
        return fmt_cli::run(&args[1..]);
    }
    if command != "doctor"
        && command != "check"
        && command != "run"
        && command != "exec"
        && command != "info"
        && command != "resume"
    {
        return Err(Error::parse(
            format!(
                "unknown command '{command}'; available commands: check, test, doctor, fmt, run, exec, info, resume, and version"
            ),
            None,
        ));
    }

    let mut file: Option<PathBuf> = None;
    let mut workspace_arg: Option<PathBuf> = None;
    let mut config_arg: Option<PathBuf> = None;
    let mut adapter_arg: Option<String> = None;
    let mut pi_command_arg: Option<String> = None;
    let mut codex_command_arg: Option<String> = None;
    let mut agent_command_arg: Option<String> = None;
    let mut log_dir_arg: Option<PathBuf> = None;
    let mut prompt_arg: Option<String> = None;
    let mut cli_params: BTreeMap<String, String> = BTreeMap::new();
    let mut dry_run_arg = false;
    let mut output_arg = OutputFormat::Text;
    let mut output_flag = false;
    let mut verbose_arg = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--workspace" => {
                i += 1;
                workspace_arg = Some(config::expand_tilde(&take_arg(&args, i, "--workspace")?));
            }
            "--config" => {
                i += 1;
                config_arg = Some(PathBuf::from(take_arg(&args, i, "--config")?));
            }
            "--adapter" => {
                i += 1;
                adapter_arg = Some(take_arg(&args, i, "--adapter")?);
            }
            "--pi-command" => {
                i += 1;
                pi_command_arg = Some(take_arg(&args, i, "--pi-command")?);
            }
            "--codex-command" => {
                i += 1;
                codex_command_arg = Some(take_arg(&args, i, "--codex-command")?);
            }
            "--agent-command" => {
                i += 1;
                agent_command_arg = Some(take_arg(&args, i, "--agent-command")?);
            }
            "--log-dir" => {
                i += 1;
                log_dir_arg = Some(config::expand_tilde(&take_arg(&args, i, "--log-dir")?));
            }
            "--prompt" => {
                i += 1;
                prompt_arg = Some(take_arg(&args, i, "--prompt")?);
            }
            "--param" => {
                i += 1;
                let raw = take_arg(&args, i, "--param")?;
                let (key, value) = raw
                    .split_once('=')
                    .ok_or_else(|| Error::parse("--param expects name=value", None))?;
                if key == "on-fail" {
                    return Err(Error::parse("parameter name 'on-fail' is reserved", None));
                }
                if !dfl::ast::is_valid_param_name(key) {
                    return Err(Error::parse(format!("invalid --param name '{key}'"), None));
                }
                if cli_params.contains_key(key) {
                    return Err(Error::parse(format!("duplicate --param '{key}'"), None));
                }
                cli_params.insert(key.to_string(), value.to_string());
            }
            "--dry-run" => dry_run_arg = true,
            "--verbose" => verbose_arg = true,
            "--output" => {
                i += 1;
                output_arg = OutputFormat::parse(&take_arg(&args, i, "--output")?)?;
                output_flag = true;
            }
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(Error::parse(format!("unknown flag '{other}'"), None))
            }
            other => {
                if file.is_some() {
                    return Err(Error::parse(format!("unexpected argument '{other}'"), None));
                }
                file = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }

    console::set_verbose(verbose_arg);

    if command == "doctor" {
        if file.is_some()
            || pi_command_arg.is_some()
            || codex_command_arg.is_some()
            || agent_command_arg.is_some()
            || log_dir_arg.is_some()
            || prompt_arg.is_some()
            || !cli_params.is_empty()
            || dry_run_arg
            || verbose_arg
        {
            return Err(Error::parse(
                "doctor accepts only --workspace, --config, --adapter, and --output",
                None,
            ));
        }
        if !doctor::run(
            workspace_arg,
            config_arg.as_deref(),
            adapter_arg.as_deref(),
            output_arg,
        )? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if command == "resume" {
        if config_arg.is_some()
            || adapter_arg.is_some()
            || pi_command_arg.is_some()
            || codex_command_arg.is_some()
            || agent_command_arg.is_some()
            || log_dir_arg.is_some()
            || prompt_arg.is_some()
            || !cli_params.is_empty()
            || dry_run_arg
        {
            return Err(Error::parse(
                "resume accepts only <run_id>, --workspace <dir>, --verbose, and --output <text|jsonl>",
                None,
            ));
        }
        let base = workspace_arg.unwrap_or_else(|| PathBuf::from("."));
        let mut terminal = Terminal::open(output_arg)?;
        let id = match (file, terminal.as_mut()) {
            (Some(id), _) => id.to_string_lossy().into_owned(),
            (None, Some(tty)) => match history::pick(&base, tty)? {
                Some(id) => id,
                None => return Ok(()),
            },
            _ => {
                return Err(Error::parse(
                    "run id was not specified; usage: dfl resume <run_id>",
                    None,
                ))
            }
        };
        return run_resume(&id, &base, output_arg, verbose_arg, terminal);
    }

    if command != "run" && file.is_none() {
        return Err(Error::parse("DFL file (.dfl) was not specified", None));
    }
    if let Some(prompt) = prompt_arg {
        if cli_params.contains_key("prompt") {
            return Err(Error::parse(
                "duplicate parameter 'prompt': use either --prompt or --param prompt=...",
                None,
            ));
        }
        cli_params.insert("prompt".to_string(), prompt);
    }

    if command != "run" && output_flag {
        return Err(Error::parse(
            format!("--output is only supported by the run command, not '{command}'"),
            None,
        ));
    }
    if command != "run" && command != "resume" && verbose_arg {
        return Err(Error::parse(
            format!("--verbose is only supported by run and resume, not '{command}'"),
            None,
        ));
    }
    if command == "exec" && dry_run_arg {
        return Err(Error::parse(
            "--dry-run is not supported by the exec command",
            None,
        ));
    }

    if command == "info" {
        let file = file
            .as_ref()
            .ok_or_else(|| Error::parse("DFL file (.dfl) was not specified", None))?;
        if workspace_arg.is_some()
            || config_arg.is_some()
            || adapter_arg.is_some()
            || pi_command_arg.is_some()
            || codex_command_arg.is_some()
            || agent_command_arg.is_some()
            || log_dir_arg.is_some()
            || !cli_params.is_empty()
            || dry_run_arg
        {
            return Err(Error::parse(
                "info accepts only a DFL file; run-only options are not allowed",
                None,
            ));
        }
        let source = fs::read_to_string(file).map_err(|err| {
            Error::runtime(format!("failed to read '{}': {err}", file.display()), None)
        })?;
        let program = dfl::check_source_at(&source, file, false)?;
        print_program_info(file, &program);
        return Ok(());
    }

    // The config is executed at startup for check and run.
    let config = load_startup_config(config_arg.as_deref())?;

    let env_adapter = env::var("DFL_ADAPTER")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let adapter_override = adapter_arg.or(env_adapter);
    let config = select_adapter(&config, adapter_override.as_deref())?;
    let effective_agent_command = external_command(&config, agent_command_arg);
    let codex = config.adapter.as_deref() == Some("codex");
    let codex_tokens = if codex && command != "check" {
        Some(codex_tokens(&config, codex_command_arg)?)
    } else {
        None
    };
    let config_models = config.models;
    let config_agent_vars = config.agent_vars;
    let config_model_warnings = config::model_profile_warnings(&config_models, &config_agent_vars);
    let config_log_dir = config.log_dir;
    let config_agent_timeout = config.agent_timeout;
    let config_bash_timeout = config.bash_timeout;
    let launch_dir = env::current_dir().map_err(|err| {
        Error::runtime(
            format!("failed to determine current directory: {err}"),
            None,
        )
    })?;
    let effective_workspace = workspace_arg
        .map(|path| {
            if path.is_absolute() {
                path
            } else {
                launch_dir.join(path)
            }
        })
        .unwrap_or_else(|| launch_dir.clone());
    let env_log_dir = env::var("DFL_LOG_DIR")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(|value| config::expand_tilde(&value));
    let cli_or_env_log_dir = log_dir_arg.or(env_log_dir);

    match command {
        "check" => {
            let file = file
                .as_ref()
                .ok_or_else(|| Error::parse("DFL file (.dfl) was not specified", None))?;
            let source = fs::read_to_string(file).map_err(|err| {
                Error::runtime(format!("failed to read '{}': {err}", file.display()), None)
            })?;
            if dfl::suite::is_suite(&source) {
                let count = dfl::suite::check(&source, file)?;
                console::stdout_line(&format!(
                    "{} {}  tests {count}",
                    console::green(console::marker_ok()),
                    file.display()
                ));
            } else if looks_like_config(&source) {
                let actions = dfl::config::parse_config(&source).map_err(|mut err| {
                    err.message = format!("{}: {}", file.display(), err.message);
                    err
                })?;
                let evaluated = dfl::config::evaluate(&actions)
                    .and_then(|cfg| select_adapter(&cfg, adapter_override.as_deref()))
                    .map_err(|mut err| {
                        err.message = format!("{}: {}", file.display(), err.message);
                        err
                    })?;
                for warning in
                    config::model_profile_warnings(&evaluated.models, &evaluated.agent_vars)
                {
                    emit_warning(&warning);
                }
                console::stdout_line(&format!(
                    "{} {}  config  forms {}",
                    console::green(console::marker_ok()),
                    file.display(),
                    actions.len()
                ));
            } else {
                let program = dfl::check_source_at(&source, file, codex)?;
                for warning in &config_model_warnings {
                    emit_warning(warning);
                }
                for warning in workflow_model_warnings(&program, &config_models)? {
                    emit_warning(&warning);
                }
                console::stdout_line(&format!(
                    "{} {}  agents {}  statements {}",
                    console::green(console::marker_ok()),
                    file.display(),
                    program.agents.len(),
                    program.body.len()
                ));
            }
            Ok(())
        }
        "run" | "exec" => {
            let is_exec = command == "exec";
            for warning in &config_model_warnings {
                emit_warning(warning);
            }
            let (file, program, run_params, source_fingerprint) = match file {
                Some(file) => {
                    let source = fs::read_to_string(&file).map_err(|err| {
                        Error::runtime(format!("failed to read '{}': {err}", file.display()), None)
                    })?;
                    let program = dfl::check_source_at(&source, &file, codex)?;
                    let fingerprint = journal::fingerprint_bytes(source.as_bytes());
                    (file, program, cli_params.clone(), fingerprint)
                }
                None => match select_run_workflow(&launch_dir, &cli_params, codex)? {
                    Some(selected) => selected,
                    None => return Ok(()),
                },
            };
            if !effective_workspace.is_dir() {
                return Err(Error::runtime(
                    format!(
                        "working directory '{}' does not exist or is not a directory",
                        effective_workspace.display()
                    ),
                    None,
                ));
            }
            let pi_tokens = if codex_tokens.is_none() && effective_agent_command.is_none() {
                Some(pi_tokens(
                    config.pi_command,
                    config.pi_flags,
                    pi_command_arg,
                )?)
            } else {
                None
            };
            if dry_run_arg {
                let mut runner = match codex_tokens {
                    Some(tokens) => DryRunRunner::codex(tokens),
                    None => DryRunRunner::new(pi_tokens),
                }
                .with_output_format(output_arg)
                .with_verbose(verbose_arg)
                .with_bash_timeout(config_bash_timeout);
                interp::run_program_from_file_with_config_and_params(
                    &program,
                    &effective_workspace,
                    &mut runner,
                    &run_params,
                    &file,
                    &config_models,
                    &config_agent_vars,
                )
            } else {
                let (effective_log_dir, effective_log_base) = if let Some(path) = cli_or_env_log_dir
                {
                    (
                        Some(if path.is_absolute() {
                            path
                        } else {
                            launch_dir.join(path)
                        }),
                        None,
                    )
                } else if let Some(rel) = program.log_dir.as_deref() {
                    let root = interp::resolve_in_workspace(&effective_workspace, rel, None)
                        .map_err(|mut err| {
                            err.message = format!("dfl :log-dir: {}", err.message);
                            err
                        })?;
                    (Some(root), Some(effective_workspace.clone()))
                } else {
                    (
                        config_log_dir.map(|path| {
                            if path.is_absolute() {
                                path
                            } else {
                                effective_workspace.join(path)
                            }
                        }),
                        None,
                    )
                };
                let mut runner = if let Some(tokens) = &codex_tokens {
                    SubprocessRunner::codex(tokens.clone(), effective_log_dir.clone())?
                } else if let Some(tokens) = &pi_tokens {
                    SubprocessRunner::pi(tokens.clone(), effective_log_dir.clone())?
                } else {
                    SubprocessRunner::new(
                        effective_agent_command.clone(),
                        effective_log_dir.clone(),
                    )
                };
                runner = runner
                    .with_output_format(if is_exec {
                        OutputFormat::Exec
                    } else {
                        output_arg
                    })
                    .with_verbose(verbose_arg)
                    .with_agent_timeout(config_agent_timeout)
                    .with_bash_timeout(config_bash_timeout);
                if let Some(base) = effective_log_base.clone() {
                    runner = runner.confine_log_to(base);
                }
                dfl::cancel::install();
                if is_exec {
                    let output = interp::run_program_from_file_with_config_and_params_captured(
                        &program,
                        &effective_workspace,
                        &mut runner,
                        &run_params,
                        &file,
                        &config_models,
                        &config_agent_vars,
                    )?;
                    if let Some(text) = output {
                        console::stdout_unlimited_block(&text);
                    }
                    return Ok(());
                }
                let setup = journal::JournalSetup {
                    root_fingerprint: source_fingerprint,
                    log_root: effective_log_dir,
                    log_base: effective_log_base,
                    pi_tokens,
                    codex_tokens,
                    agent_command: effective_agent_command,
                    agent_timeout: config_agent_timeout,
                    bash_timeout: config_bash_timeout,
                };
                let mut terminal = Terminal::open(output_arg)?;
                let run = || {
                    interp::run_program_from_file_with_config_and_params_and_journal(
                        &program,
                        &effective_workspace,
                        &mut runner,
                        &run_params,
                        &file,
                        &config_models,
                        &config_agent_vars,
                        setup,
                    )
                };
                if run_attempt(terminal.as_mut(), output_arg, &file, run)? {
                    run_resume(
                        runner.run_id().unwrap(),
                        &effective_workspace,
                        output_arg,
                        verbose_arg,
                        terminal,
                    )
                } else {
                    Ok(())
                }
            }
        }
        _ => unreachable!(),
    }
}

// Only an explicit Esc pause keeps the executing session open.
fn run_attempt(
    terminal: Option<&mut Terminal>,
    output: OutputFormat,
    file: &Path,
    run: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    let enabled = console::title_enabled(output.is_text());
    let title = console::workflow_title(file);
    let _running = console::begin_run_title(enabled, &title);
    let Some(tty) = terminal else {
        return run().map(|_| false);
    };
    let result = tty.watch(run);
    let paused = cancel::take_pause();
    let Err(err) = result else { return Ok(false) };
    if cancel::stopping() {
        return Err(Error::interrupted("execution interrupted"));
    }
    if !paused || !err.is_interrupted() {
        return Err(console::compact_run_error(err));
    }
    let _paused = console::begin_run_title(enabled, &format!("{title} [paused]"));
    console::stdout_unlimited_line(
        "Paused · Enter resume (restart unfinished steps) · Ctrl+C exit",
    );
    loop {
        match tty.key()? {
            Key::Enter => return Ok(true),
            Key::Exit => return Err(Error::interrupted("execution interrupted")),
            _ => {}
        }
    }
}

fn run_resume(
    run_id: &str,
    base: &Path,
    output: OutputFormat,
    verbose: bool,
    mut terminal: Option<Terminal>,
) -> Result<()> {
    loop {
        let run_dir = journal::locate_run_dir(base, run_id)?;
        let journal_path = run_dir.join(journal::JOURNAL_FILE);
        let (journal, raw) = Journal::inspect_snapshot(&journal_path)?;
        let meta = journal.meta().clone();
        if meta.run_id != run_id {
            return Err(Error::runtime(
                format!(
                    "run journal '{}' belongs to run '{}', not '{run_id}'",
                    journal_path.display(),
                    meta.run_id
                ),
                None,
            ));
        }
        if journal.status() == "done" {
            if let Some(tty) = terminal.as_mut() {
                return history::view(&run_dir, &journal, &raw, tty);
            }
            return Err(Error::runtime(
                format!("run '{run_id}' is already completed"),
                None,
            ));
        }
        drop(raw);
        for warning in config::model_profile_warnings(&meta.models, &meta.agent_vars) {
            emit_warning(&warning);
        }
        journal.verify_sources()?;
        let source = fs::read_to_string(&meta.root).map_err(|err| {
            Error::runtime(
                format!("failed to read '{}': {err}", meta.root.display()),
                None,
            )
        })?;
        let program = dfl::check_source_at(&source, &meta.root, meta.codex_tokens.is_some())?;
        let mut runner = if let Some(tokens) = meta.codex_tokens.clone() {
            SubprocessRunner::codex(tokens, meta.log_root.clone())?
        } else if let Some(tokens) = meta.pi_tokens.clone() {
            SubprocessRunner::pi(tokens, meta.log_root.clone())?
        } else {
            let command = meta
                .agent_command
                .clone()
                .ok_or_else(|| Error::runtime("run journal has no adapter configuration", None))?;
            SubprocessRunner::new(Some(command), meta.log_root.clone())
        };
        runner = runner
            .for_resume(meta.run_id.clone())
            .with_output_format(output)
            .with_verbose(verbose)
            .with_agent_timeout(meta.agent_timeout)
            .with_bash_timeout(meta.bash_timeout);
        if let Some(base) = meta.log_base.clone() {
            runner = runner.confine_log_to(base);
        }
        dfl::cancel::install();
        let run = || interp::resume_program_from_file(&program, &mut runner, journal);
        if !run_attempt(terminal.as_mut(), output, &meta.root, run)? {
            return Ok(());
        }
    }
}

fn emit_warning(message: &str) {
    console::stderr_line(&console::stderr_warning_line(message));
}

fn workflow_model_warnings(program: &Program, models: &ModelProfiles) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    for agent in &program.agents {
        let Some(model) = &agent.model else {
            continue;
        };
        if models.contains_key(&model.name) {
            continue;
        }
        let owner = agent.model_owner();
        if models.is_empty() {
            warnings.push(dfl::ast::fallback_model_warning(&owner, &model.name));
        } else {
            let available = models.keys().cloned().collect::<Vec<_>>().join(", ");
            return Err(Error::validate(
                format!(
                    "{owner}: unknown model profile '{}'; available profiles: {available}",
                    model.name
                ),
                Some(agent.span),
            ));
        }
    }
    Ok(warnings)
}

fn looks_like_config(source: &str) -> bool {
    let Ok(forms) = dfl::sexp::parse(source) else {
        return false;
    };
    forms.iter().skip(1).any(|form| match &form.kind {
        dfl::sexp::SexpKind::List(items) => {
            matches!(
                items.first().and_then(|item| item.symbol()),
                Some("set" | "adapter")
            )
        }
        _ => false,
    })
}

type SelectedRunWorkflow = (PathBuf, Program, BTreeMap<String, String>, String);

fn select_run_workflow(
    launch_dir: &Path,
    initial_params: &BTreeMap<String, String>,
    codex: bool,
) -> Result<Option<SelectedRunWorkflow>> {
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return Err(Error::runtime(
            "interactive workflow selection requires stdin and stderr to be terminals; pass a DFL file explicitly: dfl run <file.dfl>",
            None,
        ));
    }
    let dirs = workflow_picker::default_workflow_dirs(launch_dir);
    let scan = workflow_picker::scan_workflow_dirs_for_adapter(&dirs, codex);
    for warning in &scan.warnings {
        console::stderr_line(&console::stderr_warning_line(warning));
    }
    if scan.candidates.is_empty() {
        let dir_list = dirs
            .iter()
            .map(|dir| dir.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(Error::runtime(
            format!(
                "no workflows found in: {dir_list}; place .dfl files in .dfl/workflows or the global workflows directory, or pass a DFL file explicitly"
            ),
            None,
        ));
    }

    let stdin = std::io::stdin();
    let mut reader = stdin.lock();
    let stderr = std::io::stderr();
    let mut writer = stderr.lock();
    let styled = console::stderr_colors_enabled();
    let outcome = if let Some(mut terminal) = Terminal::open_keys()? {
        let choice = launch::pick(&scan.candidates, &dirs[0], || terminal.key(), &mut writer)?;
        drop(terminal);
        if dfl::cancel::stopping() {
            return Err(Error::interrupted("workflow selection interrupted"));
        }
        match choice {
            Some(index) => workflow_picker::prompt_params(
                &scan.candidates[index],
                index,
                initial_params,
                &mut reader,
                &mut writer,
                styled,
            )?,
            None => SelectionOutcome::Cancelled,
        }
    } else {
        workflow_picker::select_workflow(
            &scan.candidates,
            initial_params,
            &mut reader,
            &mut writer,
            styled,
        )?
    };
    match outcome {
        SelectionOutcome::Cancelled => {
            writeln!(writer, "Cancelled.")
                .map_err(|err| Error::runtime(format!("failed to write prompt: {err}"), None))?;
            writer
                .flush()
                .map_err(|err| Error::runtime(format!("failed to flush prompt: {err}"), None))?;
            Ok(None)
        }
        SelectionOutcome::Selected(selection) => {
            let mut candidates = scan.candidates;
            let candidate = candidates.swap_remove(selection.index);
            Ok(Some((
                candidate.path,
                candidate.program,
                selection.params,
                candidate.source_fingerprint,
            )))
        }
    }
}

fn print_program_info(path: &Path, program: &Program) {
    let key = |name: &str| console::bold_cyan(name);
    console::stdout_line(&format!("{}: {}", key("file"), path.display()));
    let kind = if program.library {
        "library"
    } else {
        "workflow"
    };
    console::stdout_line(&format!("{}: {kind}", key("type")));
    if !program.library {
        let hidden = if program.hidden { "#t" } else { "#f" };
        console::stdout_line(&format!("{}: {hidden}", key("hidden")));
    }
    if let Some(name) = &program.name {
        console::stdout_line(&format!("{}: {}", key("name"), escape_info_value(name)));
    }
    if let Some(description) = &program.description {
        console::stdout_line(&format!(
            "{}: {}",
            key("description"),
            escape_info_value(description)
        ));
    }
    if let Some(author) = &program.author {
        console::stdout_line(&format!("{}: {}", key("author"), escape_info_value(author)));
    }
    match &program.params {
        None => console::stdout_line(&format!("{}: (not declared)", key("params"))),
        Some(params) if params.is_empty() => {
            console::stdout_line(&format!("{}: (none)", key("params")));
        }
        Some(params) => {
            console::stdout_line(&format!("{}:", key("params")));
            for param in params {
                let mut line = format!("  {}", console::cyan(&escape_info_value(&param.name)));
                match &param.default {
                    Some(default) => {
                        line.push_str(&format!("  default=\"{}\"", escape_info_value(default)))
                    }
                    None => line.push_str("  required"),
                }
                if let Some(description) = &param.description {
                    line.push_str(&format!("  {}", escape_info_value(description)));
                }
                console::stdout_line(&line);
            }
        }
    }
}

fn external_command(config: &Config, agent_command_arg: Option<String>) -> Option<String> {
    if config.adapter.is_none() {
        agent_command_arg
            .or_else(|| {
                env::var("DFL_AGENT_CMD")
                    .ok()
                    .filter(|value| !value.trim().is_empty())
            })
            .or_else(|| config.agent_command.clone())
    } else {
        None
    }
}

fn pi_tokens(
    command: Option<String>,
    flags: Vec<String>,
    pi_command_arg: Option<String>,
) -> Result<Vec<String>> {
    let pi_command = pi_command_arg
        .or_else(|| {
            env::var("DFL_PI_CMD")
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
        .or(command);
    let mut tokens = if let Some(raw) = pi_command.as_deref() {
        parse_command_line(raw)?
    } else {
        vec![env::var("PI_BIN")
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "pi".to_string())]
    };
    tokens.extend(flags);
    validate_pi_command(&tokens)?;
    Ok(tokens)
}

fn codex_tokens(config: &Config, codex_command_arg: Option<String>) -> Result<Vec<String>> {
    let executable = codex_command_arg
        .or_else(|| {
            env::var("DFL_CODEX_CMD")
                .ok()
                .filter(|value| !value.is_empty())
        })
        .or_else(|| config.codex_command().map(str::to_owned))
        .unwrap_or_else(|| "codex".to_string());
    if executable.is_empty()
        || executable.starts_with('-')
        || executable.contains(char::is_whitespace)
        || executable.contains('\0')
    {
        return Err(Error::config(
            "Codex command must be a single executable without arguments",
            None,
        ));
    }
    let mut tokens = vec![executable];
    tokens.extend_from_slice(config.codex_flags());
    Ok(tokens)
}

fn select_adapter(config: &Config, override_name: Option<&str>) -> Result<Config> {
    let selected = override_name.or(config.adapter.as_deref());
    let name = selected.unwrap_or("pi");
    if !matches!(name, "pi" | "codex") {
        return Err(Error::config(
            format!("unknown agent adapter '{name}'; available adapters: pi, codex"),
            None,
        ));
    }
    let mut resolved = config.for_adapter(name);
    resolved.adapter = selected.map(str::to_owned);
    resolved.validate_agent_vars()?;
    Ok(resolved)
}

fn load_startup_config(explicit: Option<&std::path::Path>) -> Result<Config> {
    let (path, explicit_or_env) = config::resolve_config_path(explicit);
    let Some(path) = path else {
        return Ok(Config::default());
    };
    if !explicit_or_env && !path.exists() {
        return Ok(Config::default());
    }
    config::load_file(&path)
}

fn take_arg(args: &[String], index: usize, flag: &str) -> Result<String> {
    args.get(index)
        .cloned()
        .ok_or_else(|| Error::parse(format!("flag {flag} requires a value"), None))
}

fn print_usage() {
    println!(
        "\
DFL — Dark Factory Language

Usage:
  dfl version
  dfl doctor [--workspace <dir>] [--config <path>] [--adapter pi|codex]
             [--output <text|jsonl>]
  dfl check <file.dfl> [--config <path>] [--adapter pi|codex]
  dfl test [<file.dfl> | --scope project|user|all]  (default: project)
  dfl fmt [--width N] [--config <path>] [--check] <file.dfl>...
  dfl fmt [--width N] [--config <path>] --stdout <file.dfl>
  dfl fmt [--width N] [--config <path>] --stdin
  dfl info <file.dfl>
  dfl run [<file.dfl>] [--workspace <dir>] [--prompt <text>]
                     [--param <name=value>]...
                     [--config <path>] [--adapter pi|codex]
                     [--pi-command <cmd>] [--codex-command <exe>]
                     [--agent-command <cmd>]
                     [--log-dir <dir>] [--dry-run] [--verbose]
                     [--output <text|jsonl>]
  dfl exec <file.dfl> [--workspace <dir>] [--prompt <text>]
                     [--param <name=value>]...
                     [--config <path>] [--adapter pi|codex]
                     [--pi-command <cmd>] [--codex-command <exe>]
                     [--agent-command <cmd>]
                     [--log-dir <dir>]
  dfl resume [<run_id>] [--workspace <dir>] [--verbose]
                     [--output <text|jsonl>]

Commands:
  doctor inspect local settings, executables and directories without running agents
  check  parse and validate a DFL workflow, library, or config file
  fmt    format workflows, libraries, or configs in place.
         --width N skips config and overrides :format-width (default 80).
         --check reports unformatted files and exits 1 without writing.
         --stdout formats one file to stdout; --stdin reads stdin instead.
  info   print workflow or library metadata and declared parameters
  resume resume an interrupted or failed run from its saved journal, reusing
         the stored workflow, parameters, workspaces, and adapter settings.
         Only --workspace (to locate the run directory), --verbose, and
         --output are accepted. Retrying requires unchanged sources.
         Interactive text: omit the ID to browse sessions (/ search), or
         open a completed run read-only. Esc pauses execution, Enter resumes
         a pause, and Ctrl+C stops execution or closes a read-only result.
         Execution exits automatically on success (0) or failure (1).
  run    execute a DFL file; --prompt and --param expand {{{{name}}}} in run
         prompts, bash command/:env values, and run-file parameter values,
         and define values read by (param \"name\") in expressions.
         Without a file, list workflows from <cwd>/.dfl/workflows and
         ~/.dfl/workflows on stderr (requires TTY stdin and stderr).
         Up/Down select, / searches, Enter confirms, Esc clears or cancels.
         Simple terminals use a numbered prompt. Missing declared :params
         are asked in declaration order; already passed values are skipped.
  exec   execute a DFL file like run, but suppress all console output on
         stdout and print only the root program's return value (or nothing
         when no value is returned). Logs and artifacts are still written to
         the run directory, but no resumable journal is created.
         --output, --verbose, and --dry-run are not accepted.
  --adapter selects pi (default) or codex. --pi-command overrides the pi
  command line; --codex-command sets one executable without arguments or
  whitespace. --agent-command is used only without an explicit adapter.
  --output selects the stdout format for run, resume and doctor: text (default,
  human-readable) or jsonl (one JSON event object per line, flushed
  immediately). Doctor reports checks on stdout. CLI errors go to stderr; exit codes are
  0 (ok), 1 (error), or 130 (interrupted by SIGINT/SIGTERM).
  --verbose disables console truncation in text mode (terminal-width line
  limit, tool output omission, pi stderr tail, dry-run prompt fields); jsonl
  output is unchanged. --output and --verbose are not accepted by check, info,
  or exec; --dry-run is not accepted by exec.

Working directory:
  defaults to the cwd where dfl was launched;
  --workspace <dir> overrides it globally;
  (dfl 1 :workspace \"sub\") overrides it for the file;
  agent :workspace \"sub\" overrides it for that agent.

Prompt and parameters:
  --prompt <text> sets the special `prompt` parameter;
  --param name=value passes a named workflow parameter (repeatable).
  {{{{name}}}} in run prompts, bash command/:env values, and run-file
  parameter values is replaced with the corresponding parameter; missing
  parameters are errors.
  If the file declares (dfl 1 :params (...)), missing required and unknown
  parameters are errors before the first step, and defaults are applied.

Config:
  --config <path> or $DFL_CONFIG, otherwise
  $XDG_CONFIG_HOME/dfl/init.dfl or ~/.config/dfl/init.dfl.
  doctor, check, run, exec and fmt without --width load the DFL config at startup.

Environment:
  DFL_ADAPTER         overrides :adapter from the config
  DFL_PI_CMD          overrides :pi-command (full pi command line)
  DFL_CODEX_CMD       overrides the Codex executable (default: codex)
  PI_BIN              fallback executable path for the pi adapter
  DFL_AGENT_CMD       overrides :agent-command from the config (external)
  DFL_LOG_DIR         overrides the default log directory

Logs and resume:
  default: <workspace>/.dfl/runs/<run_id>/logs/
  precedence: --log-dir > $DFL_LOG_DIR > file (dfl 1 :log-dir ...) >
              config :log-dir > default
  explicit log-dir overrides use <log-dir>/<run_id>/
  run.jsonl is the DFL event log; pi and Codex JSON streams go to NNN-agent.jsonl
  and bash steps use NNN-bash.stdout.log / NNN-bash.stderr.log
  journal.jsonl in <workspace>/.dfl/runs/<run_id>/ stores resume state;
  `dfl resume <run_id>` restores the recorded launch settings and skips
  completed steps. Interrupted steps are re-run from the start.
"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_model_reports_the_import_chain() {
        let mut program =
            dfl::parse_program("(dfl 1 :type library) (agent qa.a :model missing)").unwrap();
        let origin = "root.dfl:2:1 -> team.dfl:4:2 -> reviewer.dfl:8:1";
        program.agents[0].import_origin = Some(origin.into());
        let warnings = workflow_model_warnings(&program, &ModelProfiles::new()).unwrap();
        assert!(warnings[0].contains(origin));
        let models = ModelProfiles::from([(
            "default".into(),
            dfl::ast::ModelProfile {
                model: "model".into(),
                thinking: None,
            },
        )]);
        let error = workflow_model_warnings(&program, &models).unwrap_err();
        assert!(error.message.contains(origin));
        assert!(error
            .message
            .contains("agent 'qa.a': unknown model profile 'missing'"));
    }

    #[test]
    fn adapter_sections_identify_config_files_and_overrides_select_models_first() {
        assert!(looks_like_config("(dfl 1) (adapter codex)"));
        let source = r#"(dfl 1)
            (set :adapter "pi" :agent-vars (model "extra"))
            (adapter pi :models ((fast "p") (default "p") (smart "p")))
            (adapter codex :models ((fast "c") (default "c") (smart "c") (extra "x")))"#;
        let config = config::evaluate(&config::parse_config(source).unwrap()).unwrap();
        assert!(select_adapter(&config, None).is_err());
        let selected = select_adapter(&config, Some("codex")).unwrap();
        assert_eq!(selected.adapter.as_deref(), Some("codex"));
        assert!(selected.models.contains_key("extra"));
    }
}
