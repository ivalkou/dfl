use std::env;
use std::fs;
use std::path::PathBuf;

use dfl::config::{self, Config};
use dfl::error::{Error, Result};
use dfl::interp::{self, Human};
use dfl::runner::{DryRunRunner, StdinHuman, SubprocessRunner};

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
            format!("неизвестная команда '{command}'; доступны check и run"),
            None,
        ));
    }

    let mut file: Option<PathBuf> = None;
    let mut process_arg: Option<String> = None;
    let mut workspace_arg: Option<PathBuf> = None;
    let mut config_arg: Option<PathBuf> = None;
    let mut agent_command_arg: Option<String> = None;
    let mut meta_agent_command_arg: Option<String> = None;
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
            "--dry-run" => dry_run_arg = true,
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(Error::parse(format!("неизвестный флаг '{other}'"), None))
            }
            other => {
                if file.is_some() {
                    return Err(Error::parse(
                        format!("лишний аргумент '{other}'"),
                        None,
                    ));
                }
                file = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }

    let file = file.ok_or_else(|| {
        Error::parse("не указан файл процесса (.dfl)", None)
    })?;

    // Конфиг исполняется при старте любой команды.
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
    let effective_workspace = workspace_arg
        .or(config.workspace)
        .unwrap_or(env::current_dir().map_err(|err| {
            Error::runtime(
                format!("не удалось определить текущую директорию: {err}"),
                None,
            )
        })?);
    let effective_dry_run = dry_run_arg || config.dry_run;

    let source = fs::read_to_string(&file).map_err(|err| {
        Error::runtime(
            format!("не удалось прочитать '{}': {err}", file.display()),
            None,
        )
    })?;
    let program = dfl::check_source(&source)?;

    match command {
        "check" => {
            for process in &program.processes {
                println!(
                    "{}: агентов {}, шагов {}",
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
                        "рабочая директория '{}' не существует или не является каталогом",
                        effective_workspace.display()
                    ),
                    None,
                ));
            }
            if effective_dry_run {
                let mut runner = DryRunRunner;
                let mut human = DryRunHuman;
                interp::run_process(
                    &program,
                    effective_process.as_deref(),
                    &effective_workspace,
                    &mut runner,
                    &mut human,
                )
            } else {
                let mut runner = SubprocessRunner {
                    command: effective_agent_command,
                    meta_command: effective_meta_agent_command,
                };
                let mut human = StdinHuman;
                interp::run_process(
                    &program,
                    effective_process.as_deref(),
                    &effective_workspace,
                    &mut runner,
                    &mut human,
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
        .ok_or_else(|| Error::parse(format!("флаг {flag} требует значение"), None))
}

struct DryRunHuman;

impl Human for DryRunHuman {
    fn ask(&mut self, question: &str) -> Result<bool> {
        println!("[dry-run] ask-human: {question}");
        Ok(false)
    }
}

fn print_usage() {
    println!(
        "\
DFL — Dark Factory Language

Использование:
  dfl check <file.dfl> [--config <path>]
  dfl run <file.dfl> [--process <name>] [--workspace <dir>]
                     [--config <path>] [--agent-command <cmd>]
                     [--meta-agent-command <cmd>] [--dry-run]

Команды:
  check  разобрать и провалидировать процесс
  run    исполнить процесс

Конфиг:
  --config <path> или $DFL_CONFIG, иначе
  $XDG_CONFIG_HOME/dfl/init.dfl или ~/.config/dfl/init.dfl.
  Файл конфига написан на DFL и исполняется при старте.

Переменные:
  DFL_AGENT_CMD       переопределяет :agent-command из конфига
  DFL_META_AGENT_CMD  переопределяет :meta-agent-command из конфига
"
    );
}
