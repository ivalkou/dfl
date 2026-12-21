//! Конфигурация DFL, написанная на самом DFL.
//!
//! Пример `~/.config/dfl/init.dfl`:
//!
//! ```scheme
//! (dfl 1)
//!
//! (set :workspace "~/code/project"
//!      :agent-command "my-agent --prompt \"$DFL_AGENT_PROMPT\""
//!      :meta-agent-command "my-meta-agent"
//!      :process "feature-with-review"
//!      :dry-run #f)
//! (log "DFL config loaded")
//! ```
//!
//! Файл разбирается тем же S-выражение парсером и исполняется при старте CLI:
//! формы выполняются сверху вниз, поэтому `(log ...)` виден в порядке
//! следования. Набор форм закрыт: `set` и `log`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::sexp::{self, Sexp, SexpKind, Span};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    pub agent_command: Option<String>,
    pub meta_agent_command: Option<String>,
    pub workspace: Option<PathBuf>,
    pub process: Option<String>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigKey {
    AgentCommand,
    MetaAgentCommand,
    Workspace,
    Process,
    DryRun,
}

impl ConfigKey {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "agent-command" => Some(ConfigKey::AgentCommand),
            "meta-agent-command" => Some(ConfigKey::MetaAgentCommand),
            "workspace" => Some(ConfigKey::Workspace),
            "process" => Some(ConfigKey::Process),
            "dry-run" => Some(ConfigKey::DryRun),
            _ => None,
        }
    }

    pub fn expected_type(self) -> &'static str {
        match self {
            ConfigKey::AgentCommand
            | ConfigKey::MetaAgentCommand
            | ConfigKey::Workspace
            | ConfigKey::Process => "строка",
            ConfigKey::DryRun => "#t или #f",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigValue {
    Str(String),
    Bool(bool),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigAction {
    Set {
        key: ConfigKey,
        value: ConfigValue,
        span: Span,
    },
    Log {
        message: String,
        span: Span,
    },
}

pub fn parse_config(source: &str) -> Result<Vec<ConfigAction>> {
    let forms = sexp::parse(source)?;
    let first = forms
        .first()
        .ok_or_else(|| Error::parse("пустой конфиг: ожидалось (dfl 1)", None))?;
    let items = match &first.kind {
        SexpKind::List(items) => items,
        _ => {
            return Err(Error::parse(
                "первая форма конфига должна быть (dfl 1)",
                Some(first.span),
            ))
        }
    };
    if items.len() != 2
        || items[0].symbol() != Some("dfl")
        || !matches!(&items[1].kind, SexpKind::Int(1))
    {
        return Err(Error::parse(
            "первая форма конфига должна быть (dfl 1)",
            Some(first.span),
        ));
    }

    let mut actions = Vec::new();
    for form in &forms[1..] {
        let form_items = match &form.kind {
            SexpKind::List(items) => items,
            _ => {
                return Err(Error::parse(
                    "ожидалась форма конфига (set ...) или (log ...)",
                    Some(form.span),
                ))
            }
        };
        let head = form_items
            .first()
            .and_then(Sexp::symbol)
            .ok_or_else(|| Error::parse("пустая форма конфига", Some(form.span)))?;
        match head {
            "set" => parse_set(form_items, form.span, &mut actions)?,
            "log" => {
                if form_items.len() != 2 {
                    return Err(Error::parse(
                        "log: ожидается (log \"сообщение\")",
                        Some(form.span),
                    ));
                }
                let message = match &form_items[1].kind {
                    SexpKind::String(s) => s.clone(),
                    _ => {
                        return Err(Error::parse(
                            "log: ожидалась строка",
                            Some(form_items[1].span),
                        ))
                    }
                };
                actions.push(ConfigAction::Log {
                    message,
                    span: form.span,
                });
            }
            other => {
                return Err(Error::parse(
                    format!(
                        "неизвестная форма конфига '{other}'; доступны set и log"
                    ),
                    Some(form.span),
                ))
            }
        }
    }
    Ok(actions)
}

fn parse_set(items: &[Sexp], span: Span, actions: &mut Vec<ConfigAction>) -> Result<()> {
    if items.len() < 3 || items.len() % 2 == 0 {
        return Err(Error::parse(
            "set: ожидается (set :ключ значение ...)",
            Some(span),
        ));
    }
    let mut i = 1;
    while i < items.len() {
        let kw_sexp = &items[i];
        let key_name = kw_sexp.keyword().ok_or_else(|| {
            Error::parse(
                "set: ожидался ключ вида :workspace",
                Some(kw_sexp.span),
            )
        })?;
        let key = ConfigKey::parse(key_name).ok_or_else(|| {
            Error::config(
                format!(
                    "неизвестный ключ конфига :{key_name}; доступны :agent-command, :meta-agent-command, :workspace, :process, :dry-run"
                ),
                Some(kw_sexp.span),
            )
        })?;
        let value_sexp = &items[i + 1];
        let value = match (key, &value_sexp.kind) {
            (ConfigKey::DryRun, SexpKind::Bool(b)) => ConfigValue::Bool(*b),
            (ConfigKey::AgentCommand, SexpKind::String(s))
            | (ConfigKey::MetaAgentCommand, SexpKind::String(s))
            | (ConfigKey::Workspace, SexpKind::String(s))
            | (ConfigKey::Process, SexpKind::String(s)) => ConfigValue::Str(s.clone()),
            _ => {
                return Err(Error::config(
                    format!(
                        "ключ :{key_name} ожидает {}",
                        key.expected_type()
                    ),
                    Some(value_sexp.span),
                ))
            }
        };
        if let ConfigValue::Str(s) = &value {
            if s.trim().is_empty() {
                return Err(Error::config(
                    format!("ключ :{key_name} не может быть пустым"),
                    Some(value_sexp.span),
                ));
            }
        }
        actions.push(ConfigAction::Set {
            key,
            value,
            span: kw_sexp.span,
        });
        i += 2;
    }
    Ok(())
}

/// Исполняет действия конфига сверху вниз и возвращает итоговый конфиг и
/// сообщения `log` в порядке появления.
pub fn evaluate(actions: &[ConfigAction]) -> Result<(Config, Vec<String>)> {
    let mut config = Config::default();
    let mut logs = Vec::new();
    for action in actions {
        match action {
            ConfigAction::Set { key, value, span } => match (key, value) {
                (ConfigKey::AgentCommand, ConfigValue::Str(s)) => {
                    config.agent_command = Some(s.clone())
                }
                (ConfigKey::MetaAgentCommand, ConfigValue::Str(s)) => {
                    config.meta_agent_command = Some(s.clone())
                }
                (ConfigKey::Workspace, ConfigValue::Str(s)) => {
                    config.workspace = Some(expand_tilde(s))
                }
                (ConfigKey::Process, ConfigValue::Str(s)) => {
                    config.process = Some(s.trim().to_string())
                }
                (ConfigKey::DryRun, ConfigValue::Bool(b)) => config.dry_run = *b,
                _ => {
                    return Err(Error::config(
                        format!(
                            "ключ :{} получил значение неверного типа",
                            key_name(*key)
                        ),
                        Some(*span),
                    ))
                }
            },
            ConfigAction::Log { message, .. } => logs.push(message.clone()),
        }
    }
    Ok((config, logs))
}

fn key_name(key: ConfigKey) -> &'static str {
    match key {
        ConfigKey::AgentCommand => "agent-command",
        ConfigKey::MetaAgentCommand => "meta-agent-command",
        ConfigKey::Workspace => "workspace",
        ConfigKey::Process => "process",
        ConfigKey::DryRun => "dry-run",
    }
}

pub fn load_file(path: &Path) -> Result<(Config, Vec<String>)> {
    let source = fs::read_to_string(path).map_err(|err| {
        Error::config(
            format!("не удалось прочитать конфиг '{}': {err}", path.display()),
            None,
        )
    })?;
    let actions = parse_config(&source).map_err(|mut err| {
        err.message = format!("{}: {}", path.display(), err.message);
        err
    })?;
    evaluate(&actions).map_err(|mut err| {
        err.message = format!("{}: {}", path.display(), err.message);
        err
    })
}

/// Путь по умолчанию: `$DFL_CONFIG`, иначе
/// `$XDG_CONFIG_HOME/dfl/init.dfl` или `~/.config/dfl/init.dfl`.
pub fn resolve_config_path(explicit: Option<&Path>) -> (Option<PathBuf>, bool) {
    if let Some(path) = explicit {
        return (Some(path.to_path_buf()), true);
    }
    if let Some(path) = env::var_os("DFL_CONFIG").filter(|value| !value.is_empty()) {
        return (Some(PathBuf::from(path)), true);
    }
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        return (
            Some(PathBuf::from(xdg).join("dfl").join("init.dfl")),
            false,
        );
    }
    env::var_os("HOME").map(|home| {
        (
            Some(PathBuf::from(home).join(".config").join("dfl").join("init.dfl")),
            false,
        )
    }).unwrap_or((None, false))
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        if let Some(home) = env::var_os("HOME") {
            return PathBuf::from(home);
        }
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_evaluates_config() {
        let source = r#"
            (dfl 1)
            (set :workspace "~/proj" :dry-run #t)
            (log "hello")
            (set :agent-command "my-agent" :meta-agent-command "meta-agent" :process "p")
        "#;
        let actions = parse_config(source).unwrap();
        let (config, logs) = evaluate(&actions).unwrap();
        assert!(config.dry_run);
        assert_eq!(config.agent_command.as_deref(), Some("my-agent"));
        assert_eq!(config.meta_agent_command.as_deref(), Some("meta-agent"));
        assert_eq!(config.process.as_deref(), Some("p"));
        assert_eq!(logs, vec!["hello".to_string()]);
        if let Some(home) = env::var_os("HOME") {
            assert_eq!(
                config.workspace,
                Some(PathBuf::from(home).join("proj"))
            );
        }
    }

    #[test]
    fn rejects_unknown_key() {
        let err = parse_config("(dfl 1)\n(set :bogus \"x\")").unwrap_err();
        assert!(err.message.contains("неизвестный ключ"));
    }

    #[test]
    fn rejects_wrong_value_type() {
        let err = parse_config("(dfl 1)\n(set :dry-run \"yes\")").unwrap_err();
        assert!(err.message.contains("ожидает"));
    }

    #[test]
    fn rejects_unknown_form() {
        let err = parse_config("(dfl 1)\n(run a)").unwrap_err();
        assert!(err.message.contains("неизвестная форма"));
    }

    #[test]
    fn sequential_set_overrides_previous() {
        let actions = parse_config(
            "(dfl 1)\n(set :process \"a\")\n(set :process \"b\")",
        )
        .unwrap();
        let (config, _) = evaluate(&actions).unwrap();
        assert_eq!(config.process.as_deref(), Some("b"));
    }
}
