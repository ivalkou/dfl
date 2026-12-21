use std::env;
use std::fs;
use std::path::PathBuf;

use dfl::adapters::pi::{parse_command_line, validate_pi_command};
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
    let mut workspace_arg: Option<PathBuf> = None;
    let mut config_arg: Option<PathBuf> = None;
    let mut adapter_arg: Option<String> = None;
    let mut pi_command_arg: Option<String> = None;
    let mut agent_command_arg: Option<String> = None;
    let mut log_dir_arg: Option<PathBuf> = None;
    let mut prompt_arg: Option<String> = None;
    let mut dry_run_arg = false;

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

    let file = file.ok_or_else(|| Error::parse("DFL file (.dfl) was not specified", None))?;

    // The config is executed at startup for any command.
    let (config, config_logs) = load_startup_config(config_arg.as_deref())?;
    for message in config_logs {
        println!("[dfl] {message}");
    }

    let env_adapter = env::var("DFL_ADAPTER")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let effective_adapter = adapter_arg.or(env_adapter).or(config.adapter);
    if let Some(adapter) = effective_adapter.as_deref() {
        if adapter != "pi" {
            return Err(Error::config(
                format!("unknown agent adapter '{adapter}'; available adapters: pi"),
                None,
            ));
        }
    }
    let env_pi_command = env::var("DFL_PI_CMD")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let pi_bin = env::var("PI_BIN").ok().filter(|value| !value.is_empty());
    let effective_pi_command = pi_command_arg.or(env_pi_command).or(config.pi_command);
    let env_agent_command = env::var("DFL_AGENT_CMD")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let effective_agent_command = agent_command_arg
        .or(env_agent_command)
        .or(config.agent_command);
    let config_models = config.models.clone();
    let config_agent_vars = config.agent_vars.clone();
    let config_meta_vars = config.meta_vars.clone();
    let config_pi_flags = config.pi_flags.clone();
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
            println!(
                "{}: agents {}, statements {}",
                file.display(),
                program.agents.len(),
                program.body.len()
            );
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
            let pi_tokens = if effective_adapter.is_some() {
                let mut tokens = if let Some(raw) = effective_pi_command.as_deref() {
                    parse_command_line(raw)?
                } else if let Some(pi_bin) = pi_bin.as_deref() {
                    vec![pi_bin.to_string()]
                } else {
                    vec!["pi".to_string()]
                };
                tokens.extend(config_pi_flags.iter().cloned());
                validate_pi_command(&tokens)?;
                Some(tokens)
            } else {
                None
            };
            if effective_dry_run {
                if let Some(tokens) = &pi_tokens {
                    println!("[dry-run] pi command: {}", tokens.join(" "));
                }
                let mut runner = DryRunRunner;
                interp::run_program_from_file_with_config(
                    &program,
                    &effective_workspace,
                    &mut runner,
                    prompt_arg.as_deref(),
                    &file,
                    &config_models,
                    &config_agent_vars,
                    &config_meta_vars,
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
                let mut runner = if let Some(tokens) = pi_tokens {
                    SubprocessRunner::pi(tokens, effective_log_dir)?
                } else {
                    SubprocessRunner::new(effective_agent_command, effective_log_dir)
                };
                if let Some(base) = effective_log_base {
                    runner = runner.confine_log_to(base);
                }
                interp::run_program_from_file_with_config(
                    &program,
                    &effective_workspace,
                    &mut runner,
                    prompt_arg.as_deref(),
                    &file,
                    &config_models,
                    &config_agent_vars,
                    &config_meta_vars,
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
  dfl run <file.dfl> [--workspace <dir>] [--prompt <text>]
                     [--config <path>] [--adapter pi]
                     [--pi-command <cmd>] [--agent-command <cmd>]
                     [--log-dir <dir>] [--dry-run]

Commands:
  check  parse and validate a DFL file
  run    execute a DFL file; --prompt expands {{prompt}} in prompts
  --adapter selects a built-in adapter (pi); --pi-command overrides the pi
  invocation command; --agent-command is the external command fallback.
  Both regular agents and generate use the same selected adapter/command;
  DFL_MODE is set to agent or meta

Working directory:
  defaults to the cwd where dfl was launched;
  --workspace <dir> or (set :workspace ...) in the config overrides it globally;
  (dfl 1 :workspace \"sub\") overrides it for the file;
  agent :workspace \"sub\" overrides it for that agent.

Prompt:
  --prompt <text> sets the external prompt; {{prompt}} in agent :prompt,
  generate prompt, and run-file prompt is replaced with it.

Config:
  --config <path> or $DFL_CONFIG, otherwise
  $XDG_CONFIG_HOME/dfl/init.dfl or ~/.config/dfl/init.dfl.
  The config file is written in DFL and executed at startup.

Environment:
  DFL_ADAPTER         overrides :adapter from the config
  DFL_PI_CMD          overrides :pi-command (full pi command line)
  PI_BIN              fallback executable path for the pi adapter
  DFL_AGENT_CMD       overrides :agent-command from the config (external)
  DFL_LOG_DIR         overrides the default log directory

Logs:
  default: <workspace>/.dfl/runs/<run_id>/logs/
  precedence: --log-dir > $DFL_LOG_DIR > file (dfl 1 :log-dir ...) >
              config :log-dir > default
  explicit log-dir overrides use <log-dir>/<run_id>/
  run.jsonl is the DFL step log; pi JSON streams go to <step>-agent.jsonl / <step>-meta.jsonl
"
    );
}
