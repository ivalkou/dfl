use std::env;
use std::fs;
use std::path::PathBuf;

use dfl::config::{self, Config};
use dfl::error::{Error, Result};
use dfl::interp;
use dfl::runner::{DryRunRunner, SubprocessRunner};

fn main() {
    if let Err(err) = run_cli() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn run_cli() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        print_usage();
        return Ok(());
    }

    let command = args[0].as_str();
    if command != "check" && command != "run" {
        return Err(Error::parse(
            format!("unknown command '{command}'; available commands: check and run"),
            None,
        ));
    }

    let mut file: Option<PathBuf> = None;
    let mut process_arg: Option<String> = None;
    let mut workspace_arg: Option<PathBuf> = None;
    let mut config_arg: Option<PathBuf> = None;
    let mut agent_command_arg: Option<String> = None;
    let mut meta_agent_command_arg: Option<String> = None;
    let mut log_dir_arg: Option<PathBuf> = None;
    let mut dry_run_arg = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--process" => {
                i += 1;
                process_arg = Some(take_arg(&args, i, "--process")?);
            }
            "--workspace" => {
                i += 1;
                workspace_arg = Some(config::expand_tilde(&take_arg(&args, i, "--workspace")?));
            }
            "--config" => {
                i += 1;
                config_arg = Some(PathBuf::from(take_arg(&args, i, "--config")?));
            }
            "--agent-command" => {
                i += 1;
                agent_command_arg = Some(take_arg(&args, i, "--agent-command")?);
            }
            "--meta-agent-command" => {
                i += 1;
                meta_agent_command_arg = Some(take_arg(&args, i, "--meta-agent-command")?);
            }
            "--log-dir" => {
                i += 1;
                log_dir_arg = Some(config::expand_tilde(&take_arg(&args, i, "--log-dir")?));
            }
            "--dry-run" => dry_run_arg = true,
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

    let file = file.ok_or_else(|| Error::parse("process file (.dfl) was not specified", None))?;

    // The config is executed at startup for any command.
    let (config, config_logs) = load_startup_config(config_arg.as_deref())?;
    for message in config_logs {
        println!("[dfl] {message}");
    }

    let env_agent_command = env::var("DFL_AGENT_CMD")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let env_meta_agent_command = env::var("DFL_META_AGENT_CMD")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let effective_agent_command = agent_command_arg
        .or(env_agent_command)
        .or(config.agent_command);
    let effective_meta_agent_command = meta_agent_command_arg
        .or(env_meta_agent_command)
        .or(config.meta_agent_command);
    let effective_process = process_arg.or(config.process);
    let config_log_dir = config.log_dir;
    let launch_dir = env::current_dir().map_err(|err| {
        Error::runtime(
            format!("failed to determine current directory: {err}"),
            None,
        )
    })?;
    let effective_workspace = workspace_arg
        .or(config.workspace)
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
    let effective_dry_run = dry_run_arg || config.dry_run;

    let source = fs::read_to_string(&file).map_err(|err| {
        Error::runtime(format!("failed to read '{}': {err}", file.display()), None)
    })?;
    let program = dfl::check_source(&source)?;

    match command {
        "check" => {
            for process in &program.processes {
                println!(
                    "{}: agents {}, statements {}",
                    process.name,
                    process.agents.len(),
                    process.body.len()
                );
            }
            println!("OK: {}", file.display());
            Ok(())
        }
        "run" => {
            if !effective_workspace.is_dir() {
                return Err(Error::runtime(
                    format!(
                        "working directory '{}' does not exist or is not a directory",
                        effective_workspace.display()
                    ),
                    None,
                ));
            }
            if effective_dry_run {
                let mut runner = DryRunRunner;
                interp::run_process(
                    &program,
                    effective_process.as_deref(),
                    &effective_workspace,
                    &mut runner,
                )
            } else {
                let process_log_dir =
                    interp::select_process(&program, effective_process.as_deref())?
                        .log_dir
                        .clone();
                let effective_log_dir = if let Some(path) = cli_or_env_log_dir {
                    if path.is_absolute() {
                        path
                    } else {
                        launch_dir.join(path)
                    }
                } else if let Some(rel) = process_log_dir.as_deref() {
                    effective_workspace.join(rel)
                } else if let Some(rel) = program.log_dir.as_deref() {
                    effective_workspace.join(rel)
                } else if let Some(path) = config_log_dir {
                    if path.is_absolute() {
                        path
                    } else {
                        effective_workspace.join(path)
                    }
                } else {
                    effective_workspace.join(".dfl").join("logs")
                };
                let mut runner = SubprocessRunner::new(
                    effective_agent_command,
                    effective_meta_agent_command,
                    effective_log_dir,
                );
                interp::run_process(
                    &program,
                    effective_process.as_deref(),
                    &effective_workspace,
                    &mut runner,
                )
            }
        }
        _ => unreachable!(),
    }
}

fn load_startup_config(explicit: Option<&std::path::Path>) -> Result<(Config, Vec<String>)> {
    let (path, explicit_or_env) = config::resolve_config_path(explicit);
    let Some(path) = path else {
        return Ok((Config::default(), Vec::new()));
    };
    if !explicit_or_env && !path.exists() {
        return Ok((Config::default(), Vec::new()));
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
  dfl check <file.dfl> [--config <path>]
  dfl run <file.dfl> [--process <name>] [--workspace <dir>]
                     [--config <path>] [--agent-command <cmd>]
                     [--meta-agent-command <cmd>] [--log-dir <dir>]
                     [--dry-run]

Commands:
  check  parse and validate a process
  run    execute a process

Working directory:
  defaults to the cwd where dfl was launched;
  --workspace <dir> or (set :workspace ...) in the config overrides it globally;
  process :workspace \"sub\" and agent :workspace \"sub\" override it per scope.

Config:
  --config <path> or $DFL_CONFIG, otherwise
  $XDG_CONFIG_HOME/dfl/init.dfl or ~/.config/dfl/init.dfl.
  The config file is written in DFL and executed at startup.

Environment:
  DFL_AGENT_CMD       overrides :agent-command from the config
  DFL_META_AGENT_CMD  overrides :meta-agent-command from the config
  DFL_LOG_DIR         overrides the default log directory

Logs:
  default: <workspace>/.dfl/logs/<run_id>/
  precedence: --log-dir > $DFL_LOG_DIR > process :log-dir >
              file (dfl 1 :log-dir ...) > config :log-dir > default
  run.jsonl is the DFL step log; pi JSON streams go to <step>-agent.jsonl / <step>-meta.jsonl
"
    );
}
