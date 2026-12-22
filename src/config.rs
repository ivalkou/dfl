//! DFL configuration written in DFL itself.
//!
//! Example `~/.config/dfl/init.dfl`:
//!
//! ```scheme
//! (dfl 1)
//!
//! (set :models
//!   ((fast    "provider/fast-model"    "low")
//!    (default "provider/default-model" "medium")
//!    (smart   "provider/smart-model"   "high")))
//! (set :agent-vars (model "default" thinking "medium"))
//! ```
//!
//! The file is parsed by the same S-expression parser and executed at CLI startup.
//! The set of forms is closed: only `set`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::ast::{validate_pi_flags, AgentVars, ModelProfiles, REQUIRED_MODEL_PROFILES};
use crate::error::{Error, Result};
use crate::sexp::{self, Sexp, SexpKind, Span};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    pub models: ModelProfiles,
    pub agent_vars: AgentVars,
    pub adapter: Option<String>,
    pub pi_command: Option<String>,
    pub agent_command: Option<String>,
    pub log_dir: Option<PathBuf>,
    pub pi_flags: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigKey {
    PiFlags,
    Models,
    AgentVars,
    Adapter,
    PiCommand,
    AgentCommand,
    LogDir,
}

impl ConfigKey {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "pi-flags" => Some(ConfigKey::PiFlags),
            "models" => Some(ConfigKey::Models),
            "agent-vars" => Some(ConfigKey::AgentVars),
            "adapter" => Some(ConfigKey::Adapter),
            "pi-command" => Some(ConfigKey::PiCommand),
            "agent-command" => Some(ConfigKey::AgentCommand),
            "log-dir" => Some(ConfigKey::LogDir),
            _ => None,
        }
    }

    pub fn expected_type(self) -> &'static str {
        match self {
            ConfigKey::PiFlags => "list of strings",
            ConfigKey::Models => "list of profiles ((name \"model\" [\"thinking\"]) ...)",
            ConfigKey::AgentVars => "list (model \"profile\" thinking \"level\")",
            ConfigKey::Adapter
            | ConfigKey::PiCommand
            | ConfigKey::AgentCommand
            | ConfigKey::LogDir => "string",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigValue {
    Str(String),
    Strings(Vec<String>),
    Vars(AgentVars),
    Profiles(ModelProfiles),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigAction {
    pub key: ConfigKey,
    pub value: ConfigValue,
    pub span: Span,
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
                    "expected a config form (set ...)",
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
            other => {
                return Err(Error::parse(
                    format!("unknown config form '{other}'; only set is available"),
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
            Error::parse("set: expected a key such as :models", Some(kw_sexp.span))
        })?;
        let key = ConfigKey::parse(key_name).ok_or_else(|| {
            Error::config(
                format!(
                    "unknown key :{key_name}; available keys: :models, :agent-vars, :adapter, :pi-command, :pi-flags, :agent-command, :log-dir"
                ),
                Some(kw_sexp.span),
            )
        })?;
        if key == ConfigKey::Models && actions.iter().any(|action| action.key == ConfigKey::Models)
        {
            return Err(Error::config(
                "duplicate key :models; define all profiles in one (set :models (...)) list",
                Some(kw_sexp.span),
            ));
        }
        let value_sexp = &items[i + 1];
        let value = match (key, &value_sexp.kind) {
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
            (ConfigKey::AgentVars, SexpKind::List(_)) => {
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
        actions.push(ConfigAction {
            key,
            value,
            span: kw_sexp.span,
        });
        i += 2;
    }
    Ok(())
}

/// Executes config actions top to bottom and returns the resulting config.
pub fn evaluate(actions: &[ConfigAction]) -> Result<Config> {
    let mut config = Config::default();
    let mut models_defined = false;
    for action in actions {
        match (&action.key, &action.value) {
            (ConfigKey::Models, ConfigValue::Profiles(profiles)) => {
                models_defined = true;
                config.models.extend(profiles.clone())
            }
            (ConfigKey::AgentVars, ConfigValue::Vars(vars)) => config.agent_vars = vars.clone(),
            (ConfigKey::Adapter, ConfigValue::Str(s)) => config.adapter = Some(s.clone()),
            (ConfigKey::PiCommand, ConfigValue::Str(s)) => config.pi_command = Some(s.clone()),
            (ConfigKey::AgentCommand, ConfigValue::Str(s)) => {
                config.agent_command = Some(s.clone())
            }
            (ConfigKey::LogDir, ConfigValue::Str(s)) => config.log_dir = Some(expand_tilde(s)),
            (ConfigKey::PiFlags, ConfigValue::Strings(flags)) => config.pi_flags = flags.clone(),
            _ => {
                return Err(Error::config(
                    format!(
                        "key :{} got a value of the wrong type",
                        config_key_name(action.key)
                    ),
                    Some(action.span),
                ))
            }
        }
    }
    if models_defined {
        let missing: Vec<&str> = REQUIRED_MODEL_PROFILES
            .iter()
            .copied()
            .filter(|name| !config.models.contains_key(*name))
            .collect();
        if !missing.is_empty() {
            return Err(Error::config(
                format!(
                    "key :models must define required profiles {}; missing: {}",
                    REQUIRED_MODEL_PROFILES.join(", "),
                    missing.join(", ")
                ),
                None,
            ));
        }
    }
    if let Some(model) = &config.agent_vars.model {
        if !config.models.contains_key(model) {
            let available = if config.models.is_empty() {
                "none (no :models configured)".to_string()
            } else {
                config.models.keys().cloned().collect::<Vec<_>>().join(", ")
            };
            return Err(Error::config(
                format!(
                    "key :agent-vars references unknown model profile '{model}'; available profiles: {available}"
                ),
                None,
            ));
        }
    }
    Ok(config)
}

fn config_key_name(key: ConfigKey) -> &'static str {
    match key {
        ConfigKey::PiFlags => "pi-flags",
        ConfigKey::Models => "models",
        ConfigKey::AgentVars => "agent-vars",
        ConfigKey::Adapter => "adapter",
        ConfigKey::PiCommand => "pi-command",
        ConfigKey::AgentCommand => "agent-command",
        ConfigKey::LogDir => "log-dir",
    }
}

pub fn load_file(path: &Path) -> Result<Config> {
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
            (set :models
              ((fast "provider/fast" "low")
               (default "provider/model" "medium")
               (smart "provider/smart" "high")
               (custom "provider/custom")))
            (set :pi-flags ("--no-approve" "--offline"))
            (set :agent-vars (model "default" thinking "high")
                 :adapter "pi" :pi-command "pi --offline"
                 :agent-command "my-agent" :log-dir "/tmp/dfl-logs")
        "#;
        let actions = parse_config(source).unwrap();
        let config = evaluate(&actions).unwrap();
        assert_eq!(
            config
                .models
                .get("fast")
                .map(|profile| (profile.model.as_str(), profile.thinking.as_deref())),
            Some(("provider/fast", Some("low")))
        );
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
        assert_eq!(
            config
                .models
                .get("custom")
                .map(|profile| (profile.model.as_str(), profile.thinking.as_deref())),
            Some(("provider/custom", None))
        );
        assert_eq!(config.pi_flags, vec!["--no-approve", "--offline"]);
        assert_eq!(config.agent_vars.model.as_deref(), Some("default"));
        assert_eq!(config.agent_vars.thinking.as_deref(), Some("high"));
        assert_eq!(config.adapter.as_deref(), Some("pi"));
        assert_eq!(config.pi_command.as_deref(), Some("pi --offline"));
        assert_eq!(config.agent_command.as_deref(), Some("my-agent"));
        assert_eq!(
            config.log_dir.as_deref(),
            Some(std::path::Path::new("/tmp/dfl-logs"))
        );
    }

    #[test]
    fn requires_fast_default_and_smart_profiles() {
        let actions =
            parse_config("(dfl 1)\n(set :models ((fast \"f\") (default \"d\")))\n").unwrap();
        let err = evaluate(&actions).unwrap_err();
        assert!(err.message.contains("missing: smart"), "{}", err.message);
        let actions = parse_config("(dfl 1)\n(set :models ((custom \"c\")))\n").unwrap();
        let err = evaluate(&actions).unwrap_err();
        assert!(
            err.message.contains("fast, default, smart"),
            "{}",
            err.message
        );
    }

    #[test]
    fn models_must_be_defined_in_one_set_list() {
        let err = parse_config(
            "(dfl 1)\n(set :models ((fast \"f\") (default \"d\") (smart \"s\")))\n(set :models ((custom \"c\")))\n",
        )
        .unwrap_err();
        assert!(
            err.message.contains("duplicate key :models"),
            "{}",
            err.message
        );
        let err = parse_config(
            "(dfl 1)\n(set :models ((fast \"f\") (default \"d\") (smart \"s\") (fast \"f2\")))\n",
        )
        .unwrap_err();
        assert!(
            err.message.contains("duplicate model profile 'fast'"),
            "{}",
            err.message
        );
        assert!(parse_config("(dfl 1)\n(set :models (default \"d\"))\n").is_err());
    }

    #[test]
    fn agent_vars_requires_configured_profile() {
        let actions = parse_config("(dfl 1)\n(set :agent-vars (model \"default\"))\n").unwrap();
        let err = evaluate(&actions).unwrap_err();
        assert!(
            err.message.contains("unknown model profile 'default'"),
            "{}",
            err.message
        );
        let actions = parse_config(
            "(dfl 1)\n(set :models ((fast \"f\") (default \"d\") (smart \"s\")))\n(set :agent-vars (model \"missing\"))\n",
        )
        .unwrap();
        let err = evaluate(&actions).unwrap_err();
        assert!(
            err.message.contains("unknown model profile 'missing'"),
            "{}",
            err.message
        );
    }

    #[test]
    fn rejects_unknown_key() {
        let err = parse_config("(dfl 1)\n(set :bogus \"x\")").unwrap_err();
        assert!(err.message.contains("unknown key"));
    }

    #[test]
    fn removed_keys_and_forms_are_rejected() {
        for key in [
            ":workspace",
            ":dry-run",
            ":meta-vars",
            ":meta-agent-command",
        ] {
            let source = format!("(dfl 1)\n(set {key} \"x\")");
            let err = parse_config(&source).unwrap_err();
            assert!(
                err.message.contains("unknown key"),
                "{key}: {}",
                err.message
            );
        }
        let err = parse_config("(dfl 1)\n(log \"hello\")").unwrap_err();
        assert!(
            err.message.contains("unknown config form"),
            "{}",
            err.message
        );
    }

    #[test]
    fn rejects_wrong_value_type() {
        let err = parse_config("(dfl 1)\n(set :log-dir #t)").unwrap_err();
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
        let config = evaluate(&actions).unwrap();
        assert_eq!(
            config.log_dir.as_deref(),
            Some(std::path::Path::new("/tmp/b"))
        );
    }
}
