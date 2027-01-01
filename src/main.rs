use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use dfl::adapters::pi::{parse_command_line, validate_pi_command};
use dfl::ast::{ModelProfiles, Program};
use dfl::config::{self, Config};
use dfl::error::{Error, Result};
use dfl::interp;
use dfl::journal::{self, Journal};
use dfl::report::OutputFormat;
use dfl::runner::{DryRunRunner, SubprocessRunner};
use dfl::workflows;
use dfl::{isolation, recovery};

mod doctor;
mod fmt_cli;
mod gate_cli;
mod help;
use crate::tui::console::program_status;
mod tui;
use crate::tui::terminal::Terminal;
use crate::tui::workflow_picker::{escape_info_value, SelectionOutcome};
use crate::tui::{console, dashboard, history, launch, view, workflow_picker};
use dfl::cancel;
use dfl::interp::AgentRunner;

fn main() {
    console::install_backend();
    let result = run_cli();
    // Also cover errors outside execution (e.g. reloading a rerun or gate).
    if result.is_err() {
        program_status::finish(final_state(&result));
    }
    program_status::close();
    dashboard::finish_viewers();
    if let Err(err) = result {
        if err.is_interrupted() {
            console::stderr_line("Interrupted");
        } else if err.is_workflow_failure() {
            for line in err.message.lines() {
                console::stderr_line(&console::stderr_red(&console::diagnostic_text(line)));
            }
        } else {
            console::stderr_line(&console::stderr_error_line(&err.to_string()));
        }
        std::process::exit(if err.is_interrupted() { 130 } else { 1 });
    }
}

fn run_cli() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        help::overview();
        return Ok(());
    }

    let command = args[0].as_str();
    if command == "help" {
        return match &args[1..] {
            [] => {
                help::overview();
                Ok(())
            }
            [topic] if matches!(topic.as_str(), "-h" | "--help") => help::show("help"),
            [topic] => help::show(topic),
            _ => Err(Error::parse("usage: dfl help [<command>]", None)),
        };
    }
    if command == "version" {
        if matches!(args.get(1).map(String::as_str), Some("-h" | "--help")) {
            return help::show(command);
        }
        if args.len() != 1 {
            return Err(Error::parse("dfl version takes no arguments", None));
        }
        println!("dfl {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if command == "test" {
        let (test_args, integration) = match &args[1..] {
            [flag, rest @ ..] | [rest @ .., flag] if flag == "--integration" => (rest, true),
            rest => (rest, false),
        };
        if integration && test_args.iter().any(|arg| arg == "--integration") {
            return Err(Error::parse("duplicate --integration", None));
        }
        if matches!(test_args, [flag] if matches!(flag.as_str(), "-h" | "--help")) {
            return help::show(command);
        }
        cancel::install();
        return dfl::suite::run_with_integration(test_args, integration);
    }
    if command == "gate" {
        return gate_cli::run(&args[1..]);
    }
    if command == "view" {
        return view::run(&args[1..]);
    }
    if command == "fmt" {
        return fmt_cli::run(&args[1..]);
    }
    if matches!(command, "workspace" | "diff" | "apply" | "discard") {
        return saved_run_command(command, &args[1..]);
    }
    if command != "doctor"
        && command != "check"
        && command != "run"
        && command != "exec"
        && command != "info"
        && command != "resume"
    {
        return Err(Error::parse(
            format!("unknown command '{command}'; run 'dfl help' to list commands"),
            None,
        ));
    }

    let mut file: Option<PathBuf> = None;
    let mut run_scope = None;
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
    let mut isolate_arg = None;
    let mut auto_apply_arg = None;
    let mut output_arg = OutputFormat::Text;
    let mut output_flag = false;
    let mut verbose_arg = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--scope" if command == "run" => {
                i += 1;
                let scope = take_arg(&args, i, "--scope")?;
                if !matches!(scope.as_str(), "project" | "user") {
                    return Err(Error::parse("--scope expects project or user", None));
                }
                if run_scope.replace(scope).is_some() {
                    return Err(Error::parse("duplicate --scope", None));
                }
            }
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
                let prompt = take_arg(&args, i, "--prompt")?;
                if prompt_arg.replace(prompt).is_some() {
                    return Err(Error::parse("duplicate --prompt", None));
                }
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
            flag @ ("--isolate" | "--no-isolate") => {
                if command != "run" && !(command == "exec" && flag == "--no-isolate") {
                    return Err(Error::parse(
                        format!("{flag} is not supported by '{command}'"),
                        None,
                    ));
                }
                if isolate_arg.replace(flag == "--isolate").is_some() {
                    return Err(Error::parse(
                        "specify --isolate or --no-isolate only once",
                        None,
                    ));
                }
            }
            flag @ ("--auto-apply" | "--no-auto-apply") => {
                if !matches!(command, "run" | "resume") {
                    return Err(Error::parse(
                        format!("{flag} is not supported by '{command}'"),
                        None,
                    ));
                }
                set_auto_apply(&mut auto_apply_arg, flag)?;
            }
            "--dry-run" => dry_run_arg = true,
            "--verbose" => verbose_arg = true,
            "--output" => {
                i += 1;
                output_arg = OutputFormat::parse(&take_arg(&args, i, "--output")?)?;
                output_flag = true;
            }
            "-h" | "--help" => {
                return help::show(command);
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

    if run_scope.is_some() && file.as_deref().and_then(workflows::workflow_name).is_none() {
        return Err(Error::parse(
            "--scope requires a workflow name, not a file path: dfl run NAME --scope project|user",
            None,
        ));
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
                "resume accepts only <run_id>, --workspace <dir>, --verbose, --output <text|jsonl>, --auto-apply and --no-auto-apply",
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
        return run_resume(
            &id,
            &base,
            output_arg,
            verbose_arg,
            (terminal, None),
            auto_apply_arg,
            None,
        );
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
        let cwd = env::current_dir().map_err(|err| {
            Error::runtime(
                format!("failed to determine current directory: {err}"),
                None,
            )
        })?;
        let program = dfl::check_source_at_workspace(&source, file, &cwd, false)?;
        print_program_info(file, &program);
        return Ok(());
    }

    // The config is executed at startup for check and run.
    let config = load_startup_config(config_arg.as_deref())?;
    config.install_diff_command();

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
    let (requested_mode, auto_apply) = run_policy(&config, isolate_arg, auto_apply_arg)?;
    if command == "exec" && requested_mode == Some(true) {
        return Err(Error::parse(
            "exec cannot isolate a run; use 'dfl run' or explicitly pass --no-isolate",
            None,
        ));
    }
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
                let mut child_warnings = BTreeSet::new();
                let program = dfl::check_source_with_children(
                    &source,
                    file,
                    &effective_workspace,
                    codex,
                    |path, child| {
                        child_warnings.extend(workflow_model_warnings(
                            child,
                            &config_models,
                            Some(path),
                        )?);
                        Ok(())
                    },
                )?;
                for warning in &config_model_warnings {
                    emit_warning(warning);
                }
                for warning in workflow_model_warnings(&program, &config_models, None)? {
                    emit_warning(&warning);
                }
                for warning in &child_warnings {
                    emit_warning(warning);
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
                Some(mut file) => {
                    if let ("run", Some(name)) = (command, workflows::workflow_name(&file)) {
                        let mut paths = workflows::named_workflow_paths(
                            &launch_dir,
                            name,
                            run_scope.as_deref(),
                        )?;
                        let index = if paths.len() == 1 {
                            0
                        } else if let Some(index) = launch::pick_matches(&paths)? {
                            index
                        } else {
                            console::stderr_line("Cancelled.");
                            return Ok(());
                        };
                        file = paths.swap_remove(index);
                    }
                    let source = fs::read_to_string(&file).map_err(|err| {
                        Error::runtime(format!("failed to read '{}': {err}", file.display()), None)
                    })?;
                    let program = dfl::check_source_at_workspace(
                        &source,
                        &file,
                        &effective_workspace,
                        codex,
                    )?;
                    let fingerprint = journal::fingerprint_bytes(source.as_bytes());
                    (file, program, cli_params.clone(), fingerprint)
                }
                None => match select_run_workflow(
                    &launch_dir,
                    &effective_workspace,
                    &cli_params,
                    codex,
                )? {
                    Some(selected) => selected,
                    None => return Ok(()),
                },
            };
            let isolate = !is_exec && requested_mode.or(program.isolate).unwrap_or(false);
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
                .with_isolation(isolate)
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
                let log_policy = if let Some(path) = cli_or_env_log_dir {
                    LogPolicy::Override(launch_dir.join(path))
                } else {
                    LogPolicy::HeaderOrDefault(
                        config_log_dir.map(|path| effective_workspace.join(path)),
                    )
                };
                let (effective_log_dir, effective_log_base) =
                    log_policy.resolve(&program, &effective_workspace)?;
                let setup = journal::JournalSetup {
                    isolate,
                    auto_apply,
                    root_fingerprint: source_fingerprint,
                    log_root: effective_log_dir,
                    log_base: effective_log_base,
                    pi_tokens,
                    codex_tokens,
                    agent_command: effective_agent_command,
                    agent_timeout: config_agent_timeout,
                    bash_timeout: config_bash_timeout,
                    notifications: config.notifications,
                    bell: config.bell,
                };
                let mut launch = Launch {
                    file,
                    program,
                    base: effective_workspace,
                    params: run_params,
                    models: config_models,
                    vars: config_agent_vars,
                    log_policy: Some(log_policy),
                    setup,
                    output: if is_exec {
                        OutputFormat::Exec
                    } else {
                        output_arg
                    },
                    verbose: verbose_arg,
                };
                dfl::cancel::install();
                if is_exec {
                    let mut runner = launch.runner()?;
                    if let Some(text) =
                        interp::run_program_from_file_with_config_and_params_captured(
                            &launch.program,
                            &launch.base,
                            &mut runner,
                            &launch.params,
                            &launch.file,
                            &launch.models,
                            &launch.vars,
                        )?
                    {
                        console::stdout_unlimited_block(&text);
                    }
                    return Ok(());
                }
                let mut terminal = Terminal::open(output_arg)?;
                let mut screen = None;
                match launch.execute(terminal.as_mut(), None, &mut screen)? {
                    LaunchResult::Next(id) => run_resume(
                        &id,
                        &launch.base,
                        output_arg,
                        verbose_arg,
                        (terminal, screen),
                        None,
                        None,
                    ),
                    LaunchResult::ReviewError(error) => Err(error),
                    LaunchResult::ReportedFailure => exit_reported(terminal, 1),
                    LaunchResult::Stopped(status) => exit_gate(terminal, status),
                    LaunchResult::Done => Ok(()),
                }
            }
        }
        _ => unreachable!(),
    }
}

fn set_auto_apply(value: &mut Option<bool>, flag: &str) -> Result<()> {
    if value.replace(flag == "--auto-apply").is_some() {
        return Err(Error::parse(
            "specify --auto-apply or --no-auto-apply only once",
            None,
        ));
    }
    Ok(())
}

fn run_policy(
    config: &Config,
    isolate: Option<bool>,
    auto_apply: Option<bool>,
) -> Result<(Option<bool>, bool)> {
    if isolate == Some(false) && auto_apply == Some(true) {
        return Err(Error::parse(
            "--no-isolate conflicts with --auto-apply",
            None,
        ));
    }
    let mode = isolate
        .or(auto_apply.filter(|enabled| *enabled))
        .or(config.isolate);
    Ok((
        mode,
        mode == Some(true) && auto_apply.unwrap_or(config.auto_apply),
    ))
}

fn saved_run_command(command: &str, args: &[String]) -> Result<()> {
    let mut id = None;
    let mut base = None;
    let mut output = None;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
                .ok_or_else(|| Error::parse(format!("flag {arg} requires a value"), None))
        };
        match arg {
            "-h" | "--help" => return help::show(command),
            "--workspace" if base.is_none() => base = Some(config::expand_tilde(value()?)),
            "--output" if matches!(command, "apply" | "discard") && output.is_none() => {
                output = Some(OutputFormat::parse(value()?)?);
            }
            _ if !arg.starts_with('-') && id.is_none() => id = Some(arg),
            _ => {
                return Err(Error::parse(
                    format!("{command}: unexpected argument '{arg}'"),
                    None,
                ))
            }
        }
    }
    let id = id.ok_or_else(|| Error::parse(format!("{command} requires a run id"), None))?;
    let base = base.unwrap_or_else(|| PathBuf::from("."));
    let run = journal::locate_run_dir(&base, id)?;
    let (journal, _) = Journal::inspect_snapshot(&run.join(journal::JOURNAL_FILE))?;
    let meta = journal.meta();
    if meta.run_id != id
        || !isolation::matches_run_dir(&journal, &run)
        || journal.isolated() != isolation::isolated(&run)
    {
        return Err(Error::runtime(
            format!(
                "run journal does not belong to run '{id}' at '{}'",
                run.display()
            ),
            None,
        ));
    }
    drop(journal);
    // Observation must work while the interpreter holds the run lock.
    match command {
        "workspace" => {
            console::stdout_unlimited_line(&isolation::workspace(&run)?.display().to_string());
            return Ok(());
        }
        "diff" => {
            let patch = isolation::diff(&run)?;
            if !patch.is_empty() {
                console::stdout_unlimited_block(&patch);
            }
            return Ok(());
        }
        _ => {}
    }
    let _lock = journal::RunLock::acquire(&run, id)?;
    recovery::publish(&run, command, output.unwrap_or_default())
}

enum LaunchResult {
    Done,
    ReportedFailure,
    ReviewError(Error),
    Next(String),
    Stopped(&'static str),
}

fn final_state(result: &Result<()>) -> &'static str {
    match result {
        Ok(()) => "done",
        Err(err) if err.is_interrupted() => "idle",
        Err(_) => "error",
    }
}

fn exit_gate(terminal: Option<Terminal>, status: &str) -> ! {
    program_status::finish(status);
    exit_reported(terminal, if status == "waiting" { 3 } else { 4 });
}

fn exit_reported(terminal: Option<Terminal>, code: i32) -> ! {
    drop(terminal);
    program_status::close();
    dashboard::finish_viewers();
    std::process::exit(code);
}

enum LogPolicy {
    Override(PathBuf),
    HeaderOrDefault(Option<PathBuf>),
}

impl LogPolicy {
    fn resolve(
        &self,
        program: &Program,
        base: &Path,
    ) -> Result<(Option<PathBuf>, Option<PathBuf>)> {
        match self {
            Self::Override(path) => Ok((Some(path.clone()), None)),
            Self::HeaderOrDefault(fallback) => {
                let Some(rel) = program.log_dir.as_deref() else {
                    return Ok((fallback.clone(), None));
                };
                let root = interp::resolve_in_workspace(base, rel, None).map_err(|mut err| {
                    err.message = format!("dfl :log-dir: {}", err.message);
                    err
                })?;
                Ok((Some(root), Some(base.to_owned())))
            }
        }
    }
}

struct Launch {
    file: PathBuf,
    base: PathBuf,
    program: Program,
    params: dfl::ast::Params,
    models: ModelProfiles,
    vars: dfl::ast::AgentVars,
    setup: journal::JournalSetup,
    // Resumed journals retain the effective paths but not their precedence.
    log_policy: Option<LogPolicy>,
    output: OutputFormat,
    verbose: bool,
}
impl Launch {
    fn runner(&self) -> Result<SubprocessRunner> {
        let setup = &self.setup;
        let logs = setup.log_root.clone();
        let mut runner = if let Some(tokens) = &setup.codex_tokens {
            SubprocessRunner::codex(tokens.clone(), logs)?
        } else if let Some(tokens) = &setup.pi_tokens {
            SubprocessRunner::pi(tokens.clone(), logs)?
        } else {
            SubprocessRunner::new(setup.agent_command.clone(), logs)
        };
        if let Some(base) = &setup.log_base {
            runner = runner.confine_log_to(base.clone());
        }
        Ok(runner
            .with_output_format(self.output)
            .with_verbose(self.verbose)
            .with_agent_timeout(setup.agent_timeout)
            .with_bash_timeout(setup.bash_timeout))
    }

    // Resume reuses the journal. A confirmed rerun always gets a fresh runner.
    fn execute(
        &mut self,
        mut terminal: Option<&mut Terminal>,
        mut journal: Option<(Journal, String)>,
        resume_screen: &mut Option<dashboard::Dashboard>,
    ) -> Result<LaunchResult> {
        let title = console::workflow_title(&self.file);
        loop {
            if terminal.is_some() && self.output.is_text() {
                program_status::start(&console::workflow_name(&self.file), &self.setup);
            }
            let _running =
                console::begin_run_title(console::title_enabled(self.output.is_text()), &title);
            let mut runner = self.runner()?;
            if let Some((j, _)) = &journal {
                runner = runner.for_resume(j.meta().run_id.clone());
            }
            let reviewing = journal.as_ref().and_then(|(j, _)| {
                j.gate_reply()
                    .map(|reply| (j.path().to_owned(), reply.request_id))
            });
            let mut run = || match journal.take() {
                Some((j, raw)) => {
                    if console::live_active() {
                        history::restore_logs(&j, &raw);
                    }
                    drop(raw);
                    interp::resume_program_from_file(&self.program, &mut runner, j)
                }
                None => interp::run_program_from_file_with_config_and_params_and_journal(
                    &self.program,
                    &self.base,
                    &mut runner,
                    &self.params,
                    &self.file,
                    &self.models,
                    &self.vars,
                    self.setup.clone(),
                ),
            };
            let Some(tty) = terminal.as_deref_mut() else {
                run()?;
                return Ok(runner
                    .gate_status()
                    .map_or(LaunchResult::Done, LaunchResult::Stopped));
            };
            let mut screen = resume_screen.take().or_else(|| {
                (self.output.is_text() && !self.verbose && !self.program.body.is_empty())
                    .then(|| dashboard::Dashboard::open(&self.program, &self.base, &self.file))
            });
            let result = tty.watch(screen.as_mut(), run);
            if screen.is_some() {
                dashboard::summary::accumulate(&mut tty.stats, runner.exit_stats());
            }
            if screen.is_some() && result.as_ref().is_err_and(Error::is_interrupted) {
                cancel::clear_interrupt();
            }
            let result = result.map_err(console::compact_run_error);
            let save_report = |tty: &Terminal, screen: &dashboard::Dashboard| {
                if let Some(report) = dashboard::summary::render(
                    &tty.stats,
                    &self.file,
                    &self.base,
                    &self.setup,
                    &result,
                    runner.gate_status(),
                    screen.changes_summary(),
                ) {
                    console::live_exit_report(report);
                    return true;
                }
                false
            };
            if cancel::stopping() {
                if let Some(screen) = &screen {
                    save_report(tty, screen);
                }
                return Err(Error::interrupted("execution interrupted"));
            }
            if let Some(status) = runner.gate_status() {
                result.as_ref().map_err(Clone::clone)?;
                if status == "waiting" {
                    // The interpreter has released its lock. Leave the live dashboard
                    // before offering the durable request in the resume loop.
                    if let Some(id) = runner.run_id() {
                        return Ok(LaunchResult::Next(id.to_owned()));
                    }
                }
                if let Some(screen) = &screen {
                    save_report(tty, screen);
                }
                return Ok(LaunchResult::Stopped(status));
            }
            // An invalid document is a failed decision, not a failed workflow.
            // Return to the same review only if the reply was not consumed.
            if let (Err(error), Some((path, rid))) = (&result, reviewing) {
                if error.span.is_some() && !error.is_interrupted() {
                    let (snapshot, _) = Journal::inspect_snapshot(&path)?;
                    if snapshot.pending_gate().is_some_and(|r| r.request_id == rid) {
                        drop(screen);
                        return Ok(LaunchResult::ReviewError(error.clone()));
                    }
                }
            }
            // Publish before the dashboard waits for Exit, Retry or Rerun.
            program_status::finish(final_state(&result));
            if let Some(mut screen) = screen {
                let action = screen.finish(tty, &result, &self.program, &self.params);
                let reported =
                    !matches!(action, Ok(dashboard::Action::Resume)) && save_report(tty, &screen);
                match action? {
                    dashboard::Action::Exit => {
                        if reported && result.as_ref().is_err_and(Error::is_workflow_failure) {
                            return Ok(LaunchResult::ReportedFailure);
                        }
                    }
                    dashboard::Action::Resume => {
                        *resume_screen = Some(screen);
                        return Ok(runner
                            .run_id()
                            .map_or(LaunchResult::Done, |id| LaunchResult::Next(id.to_owned())));
                    }
                    dashboard::Action::Rerun(params) => {
                        let source = fs::read_to_string(&self.file).map_err(|e| {
                            Error::runtime(
                                format!("cannot reread '{}': {e}", self.file.display()),
                                None,
                            )
                        })?;
                        let program = dfl::check_source_at_workspace(
                            &source,
                            &self.file,
                            &self.base,
                            self.setup.codex_tokens.is_some(),
                        )?;
                        if let Some(policy) = &self.log_policy {
                            (self.setup.log_root, self.setup.log_base) =
                                policy.resolve(&program, &self.base)?;
                        } else if program.log_dir != self.program.log_dir {
                            return Err(Error::runtime(
                                "workflow :log-dir changed since this run; relaunch with 'dfl run' to resolve log settings",
                                None,
                            ));
                        }
                        self.program = program;
                        self.setup.root_fingerprint = journal::fingerprint_bytes(source.as_bytes());
                        self.params = params;
                        continue;
                    }
                }
            }
            return result.map(|_| LaunchResult::Done);
        }
    }
}

fn run_resume(
    run_id: &str,
    base: &Path,
    output: OutputFormat,
    verbose: bool,
    (mut terminal, mut screen): (Option<Terminal>, Option<dashboard::Dashboard>),
    mut auto_apply: Option<bool>,
    mut reply: Option<journal::GateDecision>,
) -> Result<()> {
    let mut id = run_id.to_owned();
    let mut workspace = base.to_owned();
    let mut notice = String::new();
    let mut refresh = tui::gate::Refresh::default();
    loop {
        let run_id = id.as_str();
        let run_dir = journal::locate_run_dir(&workspace, run_id)?;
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
        if journal.status() == "rejected" {
            return Err(Error::runtime(format!("run '{run_id}' was rejected"), None));
        }
        if journal.status() == "done" {
            drop(screen);
            if let Some(tty) = terminal.as_mut() {
                return history::view(&run_dir, &journal, &raw, tty);
            }
            return Err(Error::runtime(
                format!("run '{run_id}' is already completed"),
                None,
            ));
        }
        if auto_apply == Some(true) && !journal.isolated() {
            return Err(Error::parse("--auto-apply requires an isolated run", None));
        }
        journal.verify_sources()?;
        let program = journal.restore_program()?;
        // Show the effective policy, including a resume-time override, before approval.
        let mut journal = journal.with_auto_apply_override(auto_apply.take());
        let setup = journal::JournalSetup {
            isolate: isolation::isolated(&run_dir),
            auto_apply: journal.auto_apply(),
            root_fingerprint: meta.root_fingerprint,
            log_root: meta.log_root,
            log_base: meta.log_base,
            pi_tokens: meta.pi_tokens,
            codex_tokens: meta.codex_tokens,
            agent_command: meta.agent_command,
            agent_timeout: meta.agent_timeout,
            bash_timeout: meta.bash_timeout,
            notifications: meta.notifications.clone(),
            bell: meta.bell,
        };
        if terminal.is_some() && reply.is_none() {
            if let Some(request) = journal.pending_gate() {
                journal.save_review_policy(&request.request_id)?;
                drop(screen.take());
                program_status::blocked(
                    &console::workflow_name(&meta.root),
                    &setup,
                    request.choices.is_some(),
                    &request.request_id,
                );
                reply = tui::gate::review(
                    &mut terminal,
                    &mut refresh,
                    &run_dir,
                    &journal,
                    &request,
                    &program,
                    std::mem::take(&mut notice),
                )?;
                if reply.is_none() {
                    if let Some(tty) = &terminal {
                        if let Some(report) = dashboard::summary::render(
                            &tty.stats,
                            &meta.root,
                            &meta.base_workspace,
                            &setup,
                            &Ok(()),
                            Some("waiting"),
                            None,
                        ) {
                            console::stdout_unlimited_block(&report);
                        }
                    }
                    console::stdout_line(&format!(
                        "{}  ·  {}",
                        console::yellow("Review suspended"),
                        dfl::runner::recovery_command("gate", run_id, &meta.base_workspace)
                    ));
                    exit_gate(terminal, "waiting");
                }
            }
        }
        // During interactive refresh the existing review still owns the screen.
        // Replay normally but suppress console output and the execution dashboard.
        let refreshing =
            terminal.is_some() && reply.as_ref().is_some_and(|d| d.action == "refresh");
        if !refreshing {
            for warning in config::model_profile_warnings(&meta.models, &meta.agent_vars) {
                emit_warning(&warning);
            }
        }
        if let Some(decision) = reply.take() {
            journal.set_gate_reply(decision);
        }
        if setup.codex_tokens.is_none()
            && setup.pi_tokens.is_none()
            && setup.agent_command.is_none()
        {
            return Err(Error::runtime(
                "run journal has no adapter configuration",
                None,
            ));
        }
        let mut launch = Launch {
            file: meta.root,
            base: meta.base_workspace,
            program,
            params: meta.params,
            models: meta.models,
            vars: meta.agent_vars,
            log_policy: None,
            output: if refreshing {
                OutputFormat::Exec
            } else {
                output
            },
            verbose,
            setup,
        };
        dfl::cancel::install();
        id = match launch.execute(terminal.as_mut(), Some((journal, raw)), &mut screen)? {
            LaunchResult::Next(next) => next,
            LaunchResult::ReviewError(error) => {
                notice = error.message;
                continue;
            }
            LaunchResult::ReportedFailure => exit_reported(terminal, 1),
            LaunchResult::Stopped(status) => exit_gate(terminal, status),
            LaunchResult::Done => return Ok(()),
        };
        workspace = launch.base;
    }
}

fn emit_warning(message: &str) {
    console::stderr_line(&console::stderr_warning_line(message));
}

fn workflow_model_warnings(
    program: &Program,
    models: &ModelProfiles,
    child_source: Option<&Path>,
) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    for agent in &program.agents {
        let Some(model) = &agent.model else {
            continue;
        };
        if models.contains_key(&model.name) {
            continue;
        }
        let owner = match (child_source, &agent.import_origin) {
            (Some(path), None) => format!(
                "{}:{}:{}: {}",
                path.display(),
                agent.span.line,
                agent.span.col,
                agent.model_owner()
            ),
            _ => agent.model_owner(),
        };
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
    workspace_base: &Path,
    initial_params: &BTreeMap<String, String>,
    codex: bool,
) -> Result<Option<SelectedRunWorkflow>> {
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return Err(Error::runtime(
            "interactive workflow selection requires stdin and stderr to be terminals; pass a DFL file explicitly: dfl run <file.dfl>",
            None,
        ));
    }
    let dirs = workflows::default_workflow_dirs(launch_dir);
    let scan = workflows::scan_workflow_dirs_with_workspace(&dirs, workspace_base, codex);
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

fn checked_adapter_name(selected: Option<&str>) -> Result<&str> {
    let name = selected.unwrap_or("pi");
    if !matches!(name, "pi" | "codex") {
        return Err(Error::config(
            format!("unknown agent adapter '{name}'; available adapters: pi, codex"),
            None,
        ));
    }
    Ok(name)
}

fn select_adapter(config: &Config, override_name: Option<&str>) -> Result<Config> {
    let selected = override_name.or(config.adapter.as_deref());
    let name = checked_adapter_name(selected)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_status_distinguishes_interrupts_from_failures() {
        assert_eq!(final_state(&Ok(())), "done");
        assert_eq!(final_state(&Err(Error::interrupted("stopped"))), "idle");
        assert_eq!(final_state(&Err(Error::runtime("failed", None))), "error");
    }

    #[test]
    fn run_policy_respects_explicit_opt_outs_and_rejects_conflicts() {
        let direct = Config::default();
        let actions = config::parse_config("(dfl 1) (set :auto-apply #t)").unwrap();
        let auto = config::evaluate(&actions).unwrap();
        assert_eq!(
            run_policy(&direct, None, Some(true)).unwrap(),
            (Some(true), true)
        );
        assert_eq!(
            run_policy(&auto, Some(false), None).unwrap(),
            (Some(false), false)
        );
        assert_eq!(
            run_policy(&auto, Some(true), None).unwrap(),
            (Some(true), true)
        );
        assert_eq!(
            run_policy(&auto, None, Some(false)).unwrap(),
            (Some(true), false)
        );
        assert!(run_policy(&direct, Some(false), Some(true)).is_err());
    }

    #[test]
    fn saved_run_commands_reject_bad_arguments_before_lookup() {
        for (command, args) in [
            ("workspace", ""),
            ("workspace", "id --workspace --verbose"),
            ("diff", "id --step 1"),
            ("diff", "id --from 0"),
            ("diff", "id --applied"),
            ("diff", "id --output jsonl"),
            ("apply", "id --isolate"),
            ("apply", "id --output text --output jsonl"),
            ("discard", "id --output"),
            ("discard", "id extra"),
        ] {
            let argv = args
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            let err = saved_run_command(command, &argv).unwrap_err();
            assert_eq!(
                err.phase,
                dfl::error::Phase::Parse,
                "{command} {args}: {err}"
            );
        }
    }

    #[test]
    fn unknown_model_reports_the_import_chain() {
        let mut program =
            dfl::parse_program("(dfl 1 :type library) (agent qa.a :model missing)").unwrap();
        let origin = "root.dfl:2:1 -> team.dfl:4:2 -> reviewer.dfl:8:1";
        program.agents[0].import_origin = Some(origin.into());
        let warnings = workflow_model_warnings(&program, &ModelProfiles::new(), None).unwrap();
        assert!(warnings[0].contains(origin));
        let models = ModelProfiles::from([(
            "default".into(),
            dfl::ast::ModelProfile {
                model: "model".into(),
                thinking: None,
            },
        )]);
        let error = workflow_model_warnings(&program, &models, None).unwrap_err();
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
