//! Реализации раннера агентов и диалога с человеком для CLI.

use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

use crate::ast::AgentSpec;
use crate::error::{Error, Result};
use crate::interp::{AgentRunner, Human};

pub struct DryRunRunner;

impl AgentRunner for DryRunRunner {
    fn is_dry_run(&self) -> bool {
        true
    }

    fn run(&mut self, process: &str, agent: &AgentSpec, _workspace: &Path) -> Result<()> {
        println!("[dry-run] process={process} agent={}", agent.name);
        if !agent.reads.is_empty() {
            println!("  reads:  {}", agent.reads.join(", "));
        }
        if !agent.writes.is_empty() {
            println!("  writes: {}", agent.writes.join(", "));
        }
        if !agent.tools.is_empty() {
            println!("  tools:  {}", agent.tools.join(", "));
        }
        println!("  prompt: {}", agent.prompt.lines().next().unwrap_or(""));
        Ok(())
    }

    fn run_meta(&mut self, target: &str, prompt: &str, _workspace: &Path) -> Result<()> {
        println!("[dry-run] generate {target}");
        println!("  prompt: {}", prompt.lines().next().unwrap_or(""));
        Ok(())
    }
}

/// Запускает агентов и мета-агента как внешние процессы через `sh -c`.
///
/// Это не песочница: изоляция (контейнер, отдельный пользователь, лимиты)
/// остаётся ответственностью команды и окружения.
pub struct SubprocessRunner {
    pub command: Option<String>,
    pub meta_command: Option<String>,
}

impl SubprocessRunner {
    fn spawn_shell(
        command: &str,
        workspace: &Path,
        envs: &[(&str, &str)],
        what: &str,
    ) -> Result<()> {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(command).current_dir(workspace);
        for &(key, value) in envs {
            cmd.env(key, value);
        }
        let status = cmd.status().map_err(|err| {
            Error::runtime(
                format!("не удалось запустить {what} через sh: {err}"),
                None,
            )
        })?;
        if !status.success() {
            return Err(Error::runtime(
                format!("{what} завершился с ошибкой: {status}"),
                None,
            ));
        }
        Ok(())
    }
}

impl AgentRunner for SubprocessRunner {
    fn run(&mut self, process: &str, agent: &AgentSpec, workspace: &Path) -> Result<()> {
        let command = self.command.as_deref().ok_or_else(|| {
            Error::runtime(
                "не задана команда агента: укажите --agent-command, DFL_AGENT_CMD или :agent-command в init.dfl",
                None,
            )
        })?;
        let reads = agent.reads.join("\n");
        let writes = agent.writes.join("\n");
        let tools = agent.tools.join(",");
        let workspace_text = workspace.display().to_string();
        let envs: [(&str, &str); 7] = [
            ("DFL_PROCESS", process),
            ("DFL_AGENT_NAME", agent.name.as_str()),
            ("DFL_AGENT_PROMPT", agent.prompt.as_str()),
            ("DFL_AGENT_READS", reads.as_str()),
            ("DFL_AGENT_WRITES", writes.as_str()),
            ("DFL_AGENT_TOOLS", tools.as_str()),
            ("DFL_WORKSPACE", workspace_text.as_str()),
        ];
        Self::spawn_shell(
            command,
            workspace,
            &envs,
            &format!("агент '{}'", agent.name),
        )
    }

    fn run_meta(&mut self, target: &str, prompt: &str, workspace: &Path) -> Result<()> {
        let command = self.meta_command.as_deref().ok_or_else(|| {
            Error::runtime(
                "не настроен мета-агент: укажите :meta-agent-command в init.dfl, DFL_META_AGENT_CMD или --meta-agent-command",
                None,
            )
        })?;
        let workspace_text = workspace.display().to_string();
        let envs: [(&str, &str); 3] = [
            ("DFL_META_TARGET", target),
            ("DFL_META_PROMPT", prompt),
            ("DFL_WORKSPACE", workspace_text.as_str()),
        ];
        Self::spawn_shell(command, workspace, &envs, "мета-агент")
    }
}

pub struct StdinHuman;

impl Human for StdinHuman {
    fn ask(&mut self, question: &str) -> Result<bool> {
        print!("{question} [y/N] ");
        io::stdout().flush().map_err(|err| {
            Error::runtime(format!("не удалось вывести вопрос: {err}"), None)
        })?;
        let mut line = String::new();
        let read = io::stdin().read_line(&mut line).map_err(|err| {
            Error::runtime(format!("не удалось прочитать ответ: {err}"), None)
        })?;
        if read == 0 {
            return Ok(false);
        }
        let answer = line.trim().to_lowercase();
        Ok(matches!(answer.as_str(), "y" | "yes" | "д" | "да"))
    }
}
