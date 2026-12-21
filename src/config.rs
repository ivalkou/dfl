//! DFL configuration written in DFL itself.
//!
//! Example `~/.config/dfl/init.dfl`:
//!
//! ```scheme
//! (dfl 1)
//!
//! (set :workspace "~/code/project"
//!      :agent-vars (model "default" thinking "high")
//!      :meta-vars (model "smart" thinking "high")
//!      :adapter "pi"
//!      :pi-command "pi --offline"
//!      :dry-run #f)
//! (set :models (default "provider/model" "medium"))
//! (set :models (smart "provider/smart" "high"))
//! (log "DFL config loaded")
//! ```
//!
//! The file is parsed by the same S-expression parser and executed at CLI startup:
//! forms execute top to bottom, so `(log ...)` output follows their order.
//! The set of forms is closed: `set` and `log`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::ast::{validate_pi_flags, AgentVars, ModelProfiles};
use crate::error::{Error, Result};
use crate::sexp::{self, Sexp, SexpKind, Span};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    pub models: ModelProfiles,
    pub agent_vars: AgentVars,
    pub meta_vars: AgentVars,
    pub adapter: Option<String>,
    pub pi_command: Option<String>,
    pub agent_command: Option<String>,
    pub workspace: Option<PathBuf>,
    pub log_dir: Option<PathBuf>,
    pub dry_run: bool,
    pub pi_flags: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigKey {
    PiFlags,
    Models,
    AgentVars,
    MetaVars,
    Adapter,
    PiCommand,
    AgentCommand,
    Workspace,
    LogDir,
    DryRun,
}

impl ConfigKey {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "pi-flags" => Some(ConfigKey::PiFlags),
            "models" => Some(ConfigKey::Models),
            "agent-vars" => Some(ConfigKey::AgentVars),
            "meta-vars" => Some(ConfigKey::MetaVars),
            "adapter" => Some(ConfigKey::Adapter),
            "pi-command" => Some(ConfigKey::PiCommand),
            "agent-command" => Some(ConfigKey::AgentCommand),
            "workspace" => Some(ConfigKey::Workspace),
            "log-dir" => Some(ConfigKey::LogDir),
            "dry-run" => Some(ConfigKey::DryRun),
            _ => None,
        }
    }

    pub fn expected_type(self) -> &'static str {
        match self {
            ConfigKey::PiFlags => "list of strings",
            ConfigKey::Models => "(profile \"model\" [\"thinking\"])",
            ConfigKey::AgentVars | ConfigKey::MetaVars => {
                "list (model \"profile-or-name\" thinking \"level\")"
            }
            ConfigKey::Adapter
            | ConfigKey::PiCommand
            | ConfigKey::AgentCommand
            | ConfigKey::Workspace
            | ConfigKey::LogDir => "string",
            ConfigKey::DryRun => "#t or #f",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigValue {
    Str(String),
    Bool(bool),
    Strings(Vec<String>),
    Vars(AgentVars),
    Profiles(ModelProfiles),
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
        .ok_or_else(|| Error::parse("empty config: expected (dfl 1)", None))?;
    let items = match &first.kind {
        SexpKind::List(items) => items,
        _ => {
            return Err(Error::parse(
                "first config form must be (dfl 1)",
                Some(first.span),
            ))
        }
    };
    if items.len() != 2
        || items[0].symbol() != Some("dfl")
        || !matches!(&items[1].kind, SexpKind::Int(1))
    {
        return Err(Error::parse(
            "first config form must be (dfl 1)",
            Some(first.span),
        ));
    }

    let mut actions = Vec::new();
    for form in &forms[1..] {
        let form_items = match &form.kind {
            SexpKind::List(items) => items,
            _ => {
                return Err(Error::parse(
                    "expected a config form (set ...) or (log ...)",
                    Some(form.span),
                ))
            }
        };
        let head = form_items
            .first()
            .and_then(Sexp::symbol)
            .ok_or_else(|| Error::parse("empty config form", Some(form.span)))?;
        match head {
            "set" => parse_set(form_items, form.span, &mut actions)?,
            "log" => {
                if form_items.len() != 2 {
                    return Err(Error::parse(
                        "log: expected (log \"message\")",
                        Some(form.span),
                    ));
                }
                let message = match &form_items[1].kind {
                    SexpKind::String(s) => s.clone(),
                    _ => {
                        return Err(Error::parse(
                            "log: expected string",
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
                    format!("unknown config form '{other}'; only set and log are available"),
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
            "set: expected (set :key value ...)",
            Some(span),
        ));
    }
    let mut i = 1;
    while i < items.len() {
        let kw_sexp = &items[i];
        let key_name = kw_sexp.keyword().ok_or_else(|| {
            Error::parse("set: expected a key such as :workspace", Some(kw_sexp.span))
        })?;
        let key = ConfigKey::parse(key_name).ok_or_else(|| {
            Error::config(
                format!(
                    "unknown key :{key_name}; available keys: :models, :agent-vars, :meta-vars, :adapter, :pi-command, :pi-flags, :agent-command, :workspace, :log-dir, :dry-run"
                ),
                Some(kw_sexp.span),
            )
        })?;
        let value_sexp = &items[i + 1];
        let value = match (key, &value_sexp.kind) {
            (ConfigKey::DryRun, SexpKind::Bool(b)) => ConfigValue::Bool(*b),
            (ConfigKey::PiFlags, SexpKind::List(_)) => {
                let flags = crate::parser::parse_string_list(value_sexp, "set :pi-flags")?;
                validate_pi_flags(&flags)
                    .map_err(|message| Error::config(message, Some(value_sexp.span)))?;
                ConfigValue::Strings(flags)
            }
            (ConfigKey::Models, SexpKind::List(_)) => {
                let profiles = crate::parser::parse_model_profiles(value_sexp, "set :models")?;
                ConfigValue::Profiles(profiles)
            }
            (ConfigKey::AgentVars | ConfigKey::MetaVars, SexpKind::List(_)) => {
                let label = config_key_name(key);
                let vars = crate::parser::parse_agent_vars(value_sexp, &format!("set :{label}"))?;
                vars.validate().map_err(|message| {
                    Error::config(format!("set :{label}: {message}"), Some(value_sexp.span))
                })?;
                ConfigValue::Vars(vars)
            }
            (ConfigKey::Adapter, SexpKind::String(s))
            | (ConfigKey::PiCommand, SexpKind::String(s))
            | (ConfigKey::AgentCommand, SexpKind::String(s))
            | (ConfigKey::Workspace, SexpKind::String(s))
            | (ConfigKey::LogDir, SexpKind::String(s)) => ConfigValue::Str(s.clone()),
            _ => {
                return Err(Error::config(
                    format!("key :{key_name} expects {}", key.expected_type()),
                    Some(value_sexp.span),
                ))
            }
        };
        if let ConfigValue::Str(s) = &value {
            if s.trim().is_empty() {
                return Err(Error::config(
                    format!("key :{key_name} must not be empty"),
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

/// Executes config actions top to bottom and returns the resulting config and
/// `log` messages in order of appearance.
pub fn evaluate(actions: &[ConfigAction]) -> Result<(Config, Vec<String>)> {
    let mut config = Config::default();
    let mut logs = Vec::new();
    for action in actions {
        match action {
            ConfigAction::Set { key, value, span } => match (key, value) {
                (ConfigKey::Models, ConfigValue::Profiles(profiles)) => {
                    config.models.extend(profiles.clone())
                }
                (ConfigKey::AgentVars, ConfigValue::Vars(vars)) => config.agent_vars = vars.clone(),
                (ConfigKey::MetaVars, ConfigValue::Vars(vars)) => config.meta_vars = vars.clone(),
                (ConfigKey::Adapter, ConfigValue::Str(s)) => config.adapter = Some(s.clone()),
                (ConfigKey::PiCommand, ConfigValue::Str(s)) => config.pi_command = Some(s.clone()),
                (ConfigKey::AgentCommand, ConfigValue::Str(s)) => {
                    config.agent_command = Some(s.clone())
                }
                (ConfigKey::Workspace, ConfigValue::Str(s)) => {
                    config.workspace = Some(expand_tilde(s))
                }
                (ConfigKey::LogDir, ConfigValue::Str(s)) => config.log_dir = Some(expand_tilde(s)),
                (ConfigKey::DryRun, ConfigValue::Bool(b)) => config.dry_run = *b,
                (ConfigKey::PiFlags, ConfigValue::Strings(flags)) => {
                    config.pi_flags = flags.clone()
                }
                _ => {
                    return Err(Error::config(
                        format!(
                            "key :{} got a value of the wrong type",
                            config_key_name(*key)
                        ),
                        Some(*span),
                    ))
                }
            },
            ConfigAction::Log { message, .. } => logs.push(message.clone()),
        }
    }
    if !config.models.is_empty() {
        let available = config.models.keys().cloned().collect::<Vec<_>>().join(", ");
        for (key, vars) in [
            ("agent-vars", &config.agent_vars),
            ("meta-vars", &config.meta_vars),
        ] {
            if let Some(model) = &vars.model {
                if !config.models.contains_key(model) {
                    return Err(Error::config(
                        format!(
                            "key :{key} references unknown model profile '{model}'; available profiles: {available}"
                        ),
                        None,
                    ));
                }
            }
        }
    }
    Ok((config, logs))
}

fn config_key_name(key: ConfigKey) -> &'static str {
    match key {
        ConfigKey::PiFlags => "pi-flags",
        ConfigKey::Models => "models",
        ConfigKey::AgentVars => "agent-vars",
        ConfigKey::MetaVars => "meta-vars",
        ConfigKey::Adapter => "adapter",
        ConfigKey::PiCommand => "pi-command",
        ConfigKey::AgentCommand => "agent-command",
        ConfigKey::Workspace => "workspace",
        ConfigKey::LogDir => "log-dir",
        ConfigKey::DryRun => "dry-run",
    }
}

pub fn load_file(path: &Path) -> Result<(Config, Vec<String>)> {
    let source = fs::read_to_string(path).map_err(|err| {
        Error::config(
            format!("failed to read config '{}': {err}", path.display()),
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

/// Default path: `$DFL_CONFIG`, otherwise
/// `$XDG_CONFIG_HOME/dfl/init.dfl` or `~/.config/dfl/init.dfl`.
pub fn resolve_config_path(explicit: Option<&Path>) -> (Option<PathBuf>, bool) {
    if let Some(path) = explicit {
        return (Some(path.to_path_buf()), true);
    }
    if let Some(path) = env::var_os("DFL_CONFIG").filter(|value| !value.is_empty()) {
        return (Some(PathBuf::from(path)), true);
    }
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        return (Some(PathBuf::from(xdg).join("dfl").join("init.dfl")), false);
    }
    env::var_os("HOME")
        .map(|home| {
            (
                Some(
                    PathBuf::from(home)
                        .join(".config")
                        .join("dfl")
                        .join("init.dfl"),
                ),
                false,
            )
        })
        .unwrap_or((None, false))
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
            (set :models (default "provider/model" "medium"))
            (set :models (smart "provider/smart" "high"))
            (set :pi-flags ("--no-approve" "--offline"))
            (set :agent-vars (model "default" thinking "high")
                 :meta-vars (model "smart" thinking "medium")
                 :adapter "pi" :pi-command "pi --offline"
                 :agent-command "my-agent" :log-dir "/tmp/dfl-logs")
        "#;
        let actions = parse_config(source).unwrap();
        let (config, logs) = evaluate(&actions).unwrap();
        assert!(config.dry_run);
        assert_eq!(
            config
                .models
                .get("default")
                .map(|profile| (profile.model.as_str(), profile.thinking.as_deref())),
            Some(("provider/model", Some("medium")))
        );
        assert_eq!(
            config
                .models
                .get("smart")
                .map(|profile| (profile.model.as_str(), profile.thinking.as_deref())),
            Some(("provider/smart", Some("high")))
        );
        assert_eq!(config.pi_flags, vec!["--no-approve", "--offline"]);
        assert_eq!(config.agent_vars.model.as_deref(), Some("default"));
        assert_eq!(config.agent_vars.thinking.as_deref(), Some("high"));
        assert_eq!(config.meta_vars.model.as_deref(), Some("smart"));
        assert_eq!(config.meta_vars.thinking.as_deref(), Some("medium"));
        assert_eq!(config.adapter.as_deref(), Some("pi"));
        assert_eq!(config.pi_command.as_deref(), Some("pi --offline"));
        assert_eq!(config.agent_command.as_deref(), Some("my-agent"));
        assert_eq!(
            config.log_dir.as_deref(),
            Some(std::path::Path::new("/tmp/dfl-logs"))
        );
        assert_eq!(logs, vec!["hello".to_string()]);
        if let Some(home) = env::var_os("HOME") {
            assert_eq!(config.workspace, Some(PathBuf::from(home).join("proj")));
        }
    }

    #[test]
    fn rejects_unknown_key() {
        let err = parse_config("(dfl 1)\n(set :bogus \"x\")").unwrap_err();
        assert!(err.message.contains("unknown key"));
    }

    #[test]
    fn meta_agent_command_is_not_a_config_key() {
        let err = parse_config("(dfl 1)\n(set :meta-agent-command \"x\")").unwrap_err();
        assert!(err.message.contains("unknown key"));
    }

    #[test]
    fn rejects_wrong_value_type() {
        let err = parse_config("(dfl 1)\n(set :dry-run \"yes\")").unwrap_err();
        assert!(err.message.contains("expects"));
    }

    #[test]
    fn rejects_unknown_form() {
        let err = parse_config("(dfl 1)\n(run a)").unwrap_err();
        assert!(err.message.contains("unknown config form"));
    }

    #[test]
    fn sequential_set_overrides_previous() {
        let actions =
            parse_config("(dfl 1)\n(set :log-dir \"/tmp/a\")\n(set :log-dir \"/tmp/b\")").unwrap();
        let (config, _) = evaluate(&actions).unwrap();
        assert_eq!(
            config.log_dir.as_deref(),
            Some(std::path::Path::new("/tmp/b"))
        );
    }
}
