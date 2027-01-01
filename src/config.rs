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
//! The set of forms is closed: only `set` and `adapter`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use crate::adapters::pi::{parse_command_line, validate_pi_command};
use crate::ast::{
    validate_codex_flags, validate_pi_flags, AgentVars, ModelProfiles, REQUIRED_MODEL_PROFILES,
};
use crate::error::{Error, Result};
use crate::sexp::{self, Sexp, SexpKind, Span};

/// Default wall-clock limit for one agent invocation: 30 minutes.
pub const DEFAULT_AGENT_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Default wall-clock limit for one shell or script statement: 5 minutes.
pub const DEFAULT_BASH_TIMEOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdapterSection {
    declared: bool,
    command: Option<String>,
    flags: Option<Vec<String>>,
    models: Option<ModelProfiles>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pi: AdapterSection,
    codex: AdapterSection,
    pub models: ModelProfiles,
    pub agent_vars: AgentVars,
    pub adapter: Option<String>,
    pub pi_command: Option<String>,
    pub agent_command: Option<String>,
    pub diff_command: Option<Vec<String>>,
    pub log_dir: Option<PathBuf>,
    /// None lets the root workflow choose the mode.
    pub isolate: Option<bool>,
    pub auto_apply: bool,
    pub notifications: String,
    pub bell: bool,
    pub format_width: usize,
    pub pi_flags: Vec<String>,
    pub agent_timeout: Duration,
    pub bash_timeout: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            pi: AdapterSection::default(),
            codex: AdapterSection::default(),
            models: ModelProfiles::new(),
            agent_vars: AgentVars::default(),
            adapter: None,
            pi_command: None,
            agent_command: None,
            diff_command: None,
            log_dir: None,
            isolate: None,
            auto_apply: false,
            notifications: "auto".into(),
            bell: true,
            format_width: crate::format::DEFAULT_WIDTH,
            pi_flags: Vec::new(),
            agent_timeout: DEFAULT_AGENT_TIMEOUT,
            bash_timeout: DEFAULT_BASH_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigKey {
    PiSection,
    CodexSection,
    PiFlags,
    Models,
    AgentVars,
    Adapter,
    PiCommand,
    AgentCommand,
    DiffCommand,
    LogDir,
    Isolate,
    AutoApply,
    Notifications,
    Bell,
    FormatWidth,
    AgentTimeout,
    BashTimeout,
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
            "diff-command" => Some(ConfigKey::DiffCommand),
            "log-dir" => Some(ConfigKey::LogDir),
            "isolate" => Some(ConfigKey::Isolate),
            "auto-apply" => Some(ConfigKey::AutoApply),
            "notifications" => Some(ConfigKey::Notifications),
            "bell" => Some(ConfigKey::Bell),
            "format-width" => Some(ConfigKey::FormatWidth),
            "agent-timeout" => Some(ConfigKey::AgentTimeout),
            "bash-timeout" => Some(ConfigKey::BashTimeout),
            _ => None,
        }
    }

    pub fn expected_type(self) -> &'static str {
        match self {
            ConfigKey::PiSection | ConfigKey::CodexSection => "adapter section",
            ConfigKey::FormatWidth => "a positive integer",
            ConfigKey::Isolate | ConfigKey::AutoApply | ConfigKey::Bell => "a boolean (#t or #f)",
            ConfigKey::Notifications => "a symbol (auto, native, terminal or off)",
            ConfigKey::PiFlags | ConfigKey::DiffCommand => "list of strings",
            ConfigKey::Models => "list of profiles ((name \"model\" [\"thinking\"]) ...)",
            ConfigKey::AgentVars => "list (model \"profile\" thinking \"level\")",
            ConfigKey::Adapter
            | ConfigKey::PiCommand
            | ConfigKey::AgentCommand
            | ConfigKey::LogDir => "string",
            ConfigKey::AgentTimeout | ConfigKey::BashTimeout => {
                "duration string (positive integer with s, m, or h suffix, e.g. \"30m\")"
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigValue {
    Section(AdapterSection),
    Str(String),
    Strings(Vec<String>),
    Vars(AgentVars),
    Profiles(ModelProfiles),
    Timeout(Duration),
    Width(usize),
    Bool(bool),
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
                    "expected a config form (set ...) or (adapter ...)",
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
            "adapter" => parse_adapter(form_items, form.span, &mut actions)?,
            other => {
                return Err(Error::parse(
                    format!("unknown config form '{other}'; only set and adapter are available"),
                    Some(form.span),
                ))
            }
        }
    }
    if let Some(pi) = actions
        .iter()
        .find(|action| action.key == ConfigKey::PiSection)
    {
        if let ConfigValue::Section(section) = &pi.value {
            for (key, present, label) in [
                (ConfigKey::PiCommand, section.command.is_some(), "command"),
                (ConfigKey::PiFlags, section.flags.is_some(), "flags"),
                (ConfigKey::Models, section.models.is_some(), "models"),
            ] {
                if present && actions.iter().any(|action| action.key == key) {
                    return Err(Error::config(
                        format!(
                            "adapter pi :{label} conflicts with set :{}",
                            config_key_name(key)
                        ),
                        Some(pi.span),
                    ));
                }
            }
        }
    }
    Ok(actions)
}

fn parse_adapter(items: &[Sexp], span: Span, actions: &mut Vec<ConfigAction>) -> Result<()> {
    let name = items.get(1).and_then(Sexp::symbol).ok_or_else(|| {
        Error::parse(
            "adapter: expected (adapter pi|codex [:key value ...])",
            Some(span),
        )
    })?;
    let key = match name {
        "pi" => ConfigKey::PiSection,
        "codex" => ConfigKey::CodexSection,
        _ => {
            return Err(Error::config(
                format!("unknown adapter section '{name}'; expected pi or codex"),
                Some(items[1].span),
            ))
        }
    };
    if actions.iter().any(|action| action.key == key) {
        return Err(Error::config(
            format!("duplicate adapter section '{name}'"),
            Some(span),
        ));
    }
    if items.len() % 2 != 0 {
        return Err(Error::parse(
            format!("adapter {name}: expected :key value pairs"),
            Some(span),
        ));
    }
    let mut section = AdapterSection::default();
    for pair in items[2..].chunks_exact(2) {
        let field = pair[0].keyword().ok_or_else(|| {
            Error::parse(
                format!("adapter {name}: expected a keyword"),
                Some(pair[0].span),
            )
        })?;
        let value = &pair[1];
        let label = format!("adapter {name} :{field}");
        match field {
            "command" if section.command.is_none() => {
                let SexpKind::String(raw) = &value.kind else {
                    return Err(Error::config(
                        format!("{label} expects a string"),
                        Some(value.span),
                    ));
                };
                if name == "pi" {
                    validate_command(raw, value.span)?;
                } else if raw.is_empty()
                    || raw.starts_with('-')
                    || raw.contains(char::is_whitespace)
                    || raw.contains('\0')
                {
                    return Err(Error::config(
                        format!("{label} must be a single executable without arguments"),
                        Some(value.span),
                    ));
                }
                section.command = Some(raw.clone());
            }
            "flags" if section.flags.is_none() => {
                let flags = crate::parser::parse_string_list(value, &label)?;
                if name == "pi" {
                    validate_pi_flags(&flags)
                } else {
                    validate_codex_flags(&flags, true)
                }
                .map_err(|message| {
                    Error::config(format!("{label}: {message}"), Some(value.span))
                })?;
                section.flags = Some(flags);
            }
            "models" if section.models.is_none() => {
                section.models = Some(crate::parser::parse_model_profiles(value, &label)?);
            }
            "command" | "flags" | "models" => {
                return Err(Error::config(
                    format!("adapter {name}: duplicate key :{field}"),
                    Some(pair[0].span),
                ))
            }
            _ => {
                return Err(Error::config(
                    format!("adapter {name}: unknown key :{field}"),
                    Some(pair[0].span),
                ))
            }
        }
    }
    actions.push(ConfigAction {
        key,
        value: ConfigValue::Section(section),
        span,
    });
    Ok(())
}

fn validate_command(raw: &str, span: Span) -> Result<()> {
    if raw.contains('\0') {
        return Err(Error::config("pi command must not contain NUL", Some(span)));
    }
    parse_command_line(raw)
        .and_then(|tokens| validate_pi_command(&tokens))
        .map_err(|err| Error::config(err.message, Some(span)))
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
                    "unknown key :{key_name}; available keys: :models, :agent-vars, :adapter, :pi-command, :pi-flags, :agent-command, :diff-command, :log-dir, :isolate, :auto-apply, :notifications, :bell, :format-width, :agent-timeout, :bash-timeout"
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
            (ConfigKey::Notifications, SexpKind::Symbol(mode)) if valid_notifications(mode) => {
                ConfigValue::Str(mode.clone())
            }
            (
                ConfigKey::Isolate | ConfigKey::AutoApply | ConfigKey::Bell,
                SexpKind::Bool(value),
            ) => ConfigValue::Bool(*value),
            (ConfigKey::FormatWidth, SexpKind::Int(n)) if *n > 0 => {
                ConfigValue::Width(usize::try_from(*n).map_err(|_| {
                    Error::config("key :format-width is too large", Some(value_sexp.span))
                })?)
            }
            (ConfigKey::DiffCommand, SexpKind::List(_)) => {
                let argv = crate::parser::parse_string_list(value_sexp, "set :diff-command")?;
                validate_diff_command(&argv, value_sexp.span)?;
                ConfigValue::Strings(argv)
            }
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
            (ConfigKey::AgentTimeout, SexpKind::String(s))
            | (ConfigKey::BashTimeout, SexpKind::String(s)) => {
                let label = config_key_name(key);
                let timeout = parse_duration(s).map_err(|message| {
                    Error::config(format!("set :{label}: {message}"), Some(value_sexp.span))
                })?;
                ConfigValue::Timeout(timeout)
            }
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

pub(crate) fn valid_notifications(mode: &str) -> bool {
    matches!(mode, "auto" | "native" | "terminal" | "off")
}

fn validate_diff_command(argv: &[String], span: Span) -> Result<()> {
    let error = |message| Error::config(format!("set :diff-command: {message}"), Some(span));
    let Some((program, args)) = argv.split_first() else {
        return Err(error("expected an executable and arguments"));
    };
    if program.trim().is_empty() || program.contains("{{") || program.contains("}}") {
        return Err(error("expected a nonblank literal executable"));
    }
    if argv.iter().any(|arg| arg.contains('\0')) {
        return Err(error("arguments must not contain NUL"));
    }
    let mut before = false;
    let mut after = false;
    for arg in args {
        match arg.as_str() {
            "{{before}}" => before = true,
            "{{after}}" => after = true,
            _ if arg.contains("{{") || arg.contains("}}") => {
                return Err(error(
                    "only standalone {{before}} and {{after}} placeholders are allowed",
                ));
            }
            _ => {}
        }
    }
    if !before || !after {
        return Err(error(
            "expected both {{before}} and {{after}} as standalone arguments",
        ));
    }
    Ok(())
}

/// Executes config actions top to bottom and returns the resulting config.
pub fn evaluate(actions: &[ConfigAction]) -> Result<Config> {
    let mut config = Config::default();
    let mut disabled_isolation = None;

    for action in actions {
        match (&action.key, &action.value) {
            (ConfigKey::Isolate, ConfigValue::Bool(value)) => {
                config.isolate = Some(*value);
                disabled_isolation = (!*value).then_some(action.span);
            }
            (ConfigKey::AutoApply, ConfigValue::Bool(value)) => config.auto_apply = *value,
            (ConfigKey::Notifications, ConfigValue::Str(mode)) => {
                config.notifications.clone_from(mode)
            }
            (ConfigKey::Bell, ConfigValue::Bool(value)) => config.bell = *value,
            (ConfigKey::Models, ConfigValue::Profiles(profiles)) => {
                config.pi.models = Some(profiles.clone())
            }
            (ConfigKey::PiSection | ConfigKey::CodexSection, ConfigValue::Section(section)) => {
                let target = if action.key == ConfigKey::PiSection {
                    &mut config.pi
                } else {
                    &mut config.codex
                };
                target.declared = true;
                if section.models.is_some() {
                    target.models.clone_from(&section.models);
                }
                if section.command.is_some() {
                    target.command.clone_from(&section.command);
                }
                if section.flags.is_some() {
                    target.flags.clone_from(&section.flags);
                }
            }
            (ConfigKey::AgentVars, ConfigValue::Vars(vars)) => config.agent_vars = vars.clone(),
            (ConfigKey::Adapter, ConfigValue::Str(s)) => config.adapter = Some(s.clone()),
            (ConfigKey::PiCommand, ConfigValue::Str(s)) => config.pi.command = Some(s.clone()),
            (ConfigKey::AgentCommand, ConfigValue::Str(s)) => {
                config.agent_command = Some(s.clone())
            }
            (ConfigKey::DiffCommand, ConfigValue::Strings(argv)) => {
                config.diff_command = Some(argv.clone())
            }
            (ConfigKey::LogDir, ConfigValue::Str(s)) => config.log_dir = Some(expand_tilde(s)),
            (ConfigKey::FormatWidth, ConfigValue::Width(width)) => config.format_width = *width,
            (ConfigKey::PiFlags, ConfigValue::Strings(flags)) => {
                config.pi.flags = Some(flags.clone())
            }
            (ConfigKey::AgentTimeout, ConfigValue::Timeout(timeout)) => {
                config.agent_timeout = *timeout
            }
            (ConfigKey::BashTimeout, ConfigValue::Timeout(timeout)) => {
                config.bash_timeout = *timeout
            }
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
    if config.auto_apply {
        if let Some(span) = disabled_isolation {
            return Err(Error::config(
                ":isolate #f conflicts with :auto-apply #t",
                Some(span),
            ));
        }
        config.isolate = Some(true);
    }
    for models in [&config.pi.models, &config.codex.models]
        .into_iter()
        .flatten()
    {
        let missing: Vec<&str> = REQUIRED_MODEL_PROFILES
            .iter()
            .copied()
            .filter(|name| !models.contains_key(*name))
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
    let selected = if config.adapter.as_deref() == Some("codex") {
        "codex"
    } else {
        "pi"
    };
    config.select_section(selected);
    Ok(config)
}

// The foreground CLI has one viewer preference, independent of saved run settings.
static DIFF_COMMAND: OnceLock<Option<Vec<String>>> = OnceLock::new();

/// Standalone review can use the current user preference, but an absent or
/// broken default config must not block recovery of an existing run.
pub fn diff_command() -> Option<Vec<String>> {
    DIFF_COMMAND
        .get_or_init(|| {
            let path = resolve_config_path(None).0?;
            load_file(&path).ok()?.diff_command
        })
        .clone()
}

impl Config {
    /// Pin even an absent preference so an explicit config never falls back to another file.
    pub fn install_diff_command(&self) {
        let _ = DIFF_COMMAND.set(self.diff_command.clone());
    }

    /// Resolve adapter-local settings without changing the configured adapter preference.
    pub fn for_adapter(&self, name: &str) -> Config {
        let mut selected = self.clone();
        selected.select_section(name);
        selected
    }

    fn select_section(&mut self, name: &str) {
        let section = if name == "codex" {
            &self.codex
        } else {
            &self.pi
        };
        self.models = section.models.clone().unwrap_or_default();
        self.pi_command.clone_from(&self.pi.command);
        self.pi_flags = self.pi.flags.clone().unwrap_or_default();
    }

    pub fn adapter_configured(&self, name: &str) -> bool {
        let section = if name == "codex" {
            &self.codex
        } else {
            &self.pi
        };
        self.adapter.as_deref() == Some(name)
            || section.declared
            || section.command.is_some()
            || section.flags.is_some()
            || section.models.is_some()
    }

    pub fn codex_command(&self) -> Option<&str> {
        self.codex.command.as_deref()
    }

    pub fn codex_flags(&self) -> &[String] {
        self.codex.flags.as_deref().unwrap_or_default()
    }

    /// Check global defaults only after CLI and environment adapter overrides are resolved.
    pub fn validate_agent_vars(&self) -> Result<()> {
        if let Some(model) = &self.agent_vars.model {
            if !self.models.is_empty() && !self.models.contains_key(model) {
                let available = self.models.keys().cloned().collect::<Vec<_>>().join(", ");
                return Err(Error::config(
                format!(
                    "key :agent-vars references unknown model profile '{model}'; available profiles: {available}"
                ),
                None,
            ));
            }
        }
        Ok(())
    }
}

/// Warnings for `:agent-vars` model references that resolve to pi's default
/// model because no `:models` profiles are configured.
pub fn model_profile_warnings(models: &ModelProfiles, agent_vars: &AgentVars) -> Vec<String> {
    if !models.is_empty() {
        return Vec::new();
    }
    agent_vars
        .model
        .as_deref()
        .map(|profile| vec![crate::ast::fallback_model_warning(":agent-vars", profile)])
        .unwrap_or_default()
}

fn config_key_name(key: ConfigKey) -> &'static str {
    match key {
        ConfigKey::PiSection => "adapter pi",
        ConfigKey::CodexSection => "adapter codex",
        ConfigKey::PiFlags => "pi-flags",
        ConfigKey::Models => "models",
        ConfigKey::AgentVars => "agent-vars",
        ConfigKey::Adapter => "adapter",
        ConfigKey::PiCommand => "pi-command",
        ConfigKey::AgentCommand => "agent-command",
        ConfigKey::DiffCommand => "diff-command",
        ConfigKey::LogDir => "log-dir",
        ConfigKey::Isolate => "isolate",
        ConfigKey::AutoApply => "auto-apply",
        ConfigKey::Notifications => "notifications",
        ConfigKey::Bell => "bell",
        ConfigKey::FormatWidth => "format-width",
        ConfigKey::AgentTimeout => "agent-timeout",
        ConfigKey::BashTimeout => "bash-timeout",
    }
}

pub(crate) fn parse_duration(value: &str) -> std::result::Result<Duration, String> {
    let example = "expected a positive integer followed by s, m, or h (for example \"30m\")";
    let Some(last) = value.as_bytes().last().copied() else {
        return Err(format!("invalid duration: {example}"));
    };
    let (digits, multiplier) = match last {
        b's' => (&value[..value.len() - 1], 1u64),
        b'm' => (&value[..value.len() - 1], 60u64),
        b'h' => (&value[..value.len() - 1], 3600u64),
        _ => return Err(format!("invalid duration '{value}': {example}")),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("invalid duration '{value}': {example}"));
    }
    let amount: u64 = digits
        .parse()
        .map_err(|_| format!("invalid duration '{value}': number is too large"))?;
    if amount == 0 {
        return Err(format!(
            "invalid duration '{value}': duration must be greater than zero"
        ));
    }
    let seconds = amount
        .checked_mul(multiplier)
        .ok_or_else(|| format!("invalid duration '{value}': duration overflows seconds"))?;
    Ok(Duration::from_secs(seconds))
}

/// Formats an effective agent timeout for error messages.
pub fn format_timeout(timeout: Duration) -> String {
    let seconds = timeout.as_secs();
    if seconds > 0 && seconds % 3600 == 0 {
        format!("{}h", seconds / 3600)
    } else if seconds > 0 && seconds % 60 == 0 {
        format!("{}m", seconds / 60)
    } else {
        format!("{seconds}s")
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
    fn diff_command_preserves_literal_argv() {
        assert_eq!(Config::default().diff_command, None);
        let actions = parse_config(
            r#"(dfl 1)
            (set :diff-command ("opendiff" "{{before}}" "{{after}}"))
            (set :diff-command ("/path with spaces/tool" "$HOME;*" "{{after}}" "{{before}}"))"#,
        )
        .unwrap();
        let config = evaluate(&actions).unwrap().for_adapter("codex");
        assert_eq!(
            config.diff_command.unwrap(),
            [
                "/path with spaces/tool",
                "$HOME;*",
                "{{after}}",
                "{{before}}"
            ]
        );
    }

    #[test]
    fn diff_command_requires_literal_executable_and_standalone_paths() {
        for value in [
            r#""opendiff {{before}} {{after}}""#,
            "()",
            r#"("  " "{{before}}" "{{after}}")"#,
            r#"("{{before}}" "{{before}}" "{{after}}")"#,
            r#"("tool" "{{after}}")"#,
            r#"("tool" "{{before}}")"#,
            r#"("tool" "--left={{before}}" "{{after}}")"#,
            r#"("tool" "{{before}}" "{{after}}" "{{other}}")"#,
            r#"("tool" "{{before}}" "{{after}}" "\0")"#,
            r#"("tool" "{{before}}" "{{after}}" 1)"#,
        ] {
            let err = parse_config(&format!("(dfl 1) (set :diff-command {value})")).unwrap_err();
            assert!(err.message.contains(":diff-command"), "{err}");
        }
    }

    #[test]
    fn isolation_requires_a_boolean_and_defaults_to_off() {
        assert_eq!(Config::default().isolate, None);
        let actions = parse_config("(dfl 1) (set :isolate #t) (set :isolate #f)").unwrap();
        assert_eq!(evaluate(&actions[..1]).unwrap().isolate, Some(true));
        assert_eq!(evaluate(&actions).unwrap().isolate, Some(false));
        for value in ["1", "true", "\"#t\"", "()"] {
            let err = parse_config(&format!("(dfl 1) (set :isolate {value})")).unwrap_err();
            assert!(err.message.contains(":isolate expects a boolean"));
        }
    }

    #[test]
    fn notifications_and_bell_are_independent_and_last_setting_wins() {
        let defaults = Config::default();
        assert_eq!(defaults.notifications, "auto");
        assert!(defaults.bell);
        for mode in ["auto", "native", "terminal", "off"] {
            let actions = parse_config(&format!(
                "(dfl 1) (set :notifications off :bell #t) (set :notifications {mode} :bell #f)"
            ))
            .unwrap();
            let config = evaluate(&actions).unwrap();
            assert_eq!(config.notifications, mode);
            assert!(!config.bell);
        }
        for value in ["unknown", "AUTO", "\"native\"", "#f", "1", "()"] {
            let err = parse_config(&format!("(dfl 1) (set :notifications {value})")).unwrap_err();
            assert!(err.message.contains(":notifications expects a symbol"));
        }
        for value in ["off", "\"#t\"", "1", "()"] {
            let err = parse_config(&format!("(dfl 1) (set :bell {value})")).unwrap_err();
            assert!(err.message.contains(":bell expects a boolean"));
        }
    }

    #[test]
    fn auto_apply_implies_isolation_but_cannot_override_an_explicit_opt_out() {
        assert!(!Config::default().auto_apply);
        let actions = parse_config("(dfl 1) (set :auto-apply #t) (set :auto-apply #f)").unwrap();
        let config = evaluate(&actions[..1]).unwrap();
        assert_eq!(config.isolate, Some(true));
        assert!(config.auto_apply);
        assert_eq!(evaluate(&actions).unwrap().isolate, None);
        for settings in [":isolate #f :auto-apply #t", ":auto-apply #t :isolate #f"] {
            let actions = parse_config(&format!("(dfl 1) (set {settings})")).unwrap();
            let err = evaluate(&actions).unwrap_err();
            assert!(err
                .message
                .contains(":isolate #f conflicts with :auto-apply #t"));
        }
        for value in ["1", "true", "\"#t\"", "()"] {
            let err = parse_config(&format!("(dfl 1) (set :auto-apply {value})")).unwrap_err();
            assert!(err.message.contains(":auto-apply expects a boolean"));
        }
    }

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
    fn requires_only_fast_and_smart_profiles() {
        let actions = parse_config(r#"(dfl 1) (set :models ((fast "f") (smart "s")))"#).unwrap();
        let config = evaluate(&actions).unwrap();
        assert!(!config.models.contains_key("default"));
        assert!(config.agent_vars.model.is_none());
        let actions =
            parse_config("(dfl 1)\n(set :models ((fast \"f\") (default \"d\")))\n").unwrap();
        let err = evaluate(&actions).unwrap_err();
        assert!(err.message.contains("missing: smart"), "{}", err.message);
        let actions = parse_config("(dfl 1)\n(set :models ((custom \"c\")))\n").unwrap();
        let err = evaluate(&actions).unwrap_err();
        assert!(
            err.message.contains("missing: fast, smart"),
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
    fn agent_vars_profile_requires_models_only_when_configured() {
        let actions = parse_config("(dfl 1)\n(set :agent-vars (model \"default\"))\n").unwrap();
        let config = evaluate(&actions).unwrap();
        assert_eq!(config.agent_vars.model.as_deref(), Some("default"));
        let warnings = model_profile_warnings(&config.models, &config.agent_vars);
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains(":agent-vars: unknown model profile 'default'")
                && warnings[0].contains("no :models configured"),
            "{}",
            warnings[0]
        );
        let actions = parse_config(
            "(dfl 1)\n(set :models ((fast \"f\") (default \"d\") (smart \"s\")))\n(set :agent-vars (model \"missing\"))\n",
        )
        .unwrap();
        let config = evaluate(&actions).unwrap().for_adapter("pi");
        let err = config.validate_agent_vars().unwrap_err();
        assert!(
            err.message.contains("unknown model profile 'missing'"),
            "{}",
            err.message
        );
    }

    #[test]
    fn selects_adapter_settings_before_validating_global_model() {
        let config = evaluate(
            &parse_config(
                r#"
            (dfl 1)
            (set :adapter "pi" :agent-vars (model "custom"))
            (adapter pi :command "subpi --no-extensions" :flags ("--offline")
                :models ((fast "p") (default "p") (smart "p")))
            (adapter codex :command "subcodex" :flags ("--yolo" "--strict-config" "--subagents")
                :models ((fast "c") (default "c") (smart "c") (custom "x" "high")))
        "#,
            )
            .unwrap(),
        )
        .unwrap();
        let pi = config.for_adapter("pi");
        assert_eq!(pi.pi_command.as_deref(), Some("subpi --no-extensions"));
        assert_eq!(pi.pi_flags, ["--offline"]);
        assert_eq!(pi.models["fast"].model, "p");
        assert!(pi.validate_agent_vars().is_err());
        let codex = config.for_adapter("codex");
        assert_eq!(codex.adapter.as_deref(), Some("pi"));
        assert_eq!(codex.codex_command(), Some("subcodex"));
        assert_eq!(
            codex.codex_flags(),
            ["--yolo", "--strict-config", "--subagents"]
        );
        assert_eq!(codex.models["fast"].model, "c");
        assert_eq!(codex.models["custom"].thinking.as_deref(), Some("high"));
        codex.validate_agent_vars().unwrap();
        assert_eq!(codex.for_adapter("pi"), pi);
    }

    #[test]
    fn codex_never_inherits_pi_settings() {
        for extra in ["", "(adapter codex)", "(adapter codex :flags ())"] {
            let source = format!(
                r#"(dfl 1)
                (set :pi-command "subpi" :models ((fast "p") (default "p") (smart "p")))
                (adapter pi :flags ("--offline")) {extra}"#
            );
            let config = evaluate(&parse_config(&source).unwrap()).unwrap();
            assert_eq!(config.pi_command.as_deref(), Some("subpi"));
            assert_eq!(config.pi_flags, ["--offline"]);
            assert_eq!(config.models.len(), 3);
            let codex = config.for_adapter("codex");
            assert!(codex.codex_command().is_none());
            assert!(codex.codex_flags().is_empty());
            assert!(codex.models.is_empty());
        }
    }

    #[test]
    fn rejects_duplicate_adapter_and_conflicting_legacy_settings() {
        for (flat, section) in [
            (r#"(set :pi-command "pi")"#, r#"(adapter pi :command "pi")"#),
            ("(set :pi-flags ())", "(adapter pi :flags ())"),
            ("(set :models ())", "(adapter pi :models ())"),
            ("(adapter pi)", "(adapter pi)"),
            ("(adapter codex)", "(adapter codex)"),
        ] {
            for source in [
                format!("(dfl 1){flat}{section}"),
                format!("(dfl 1){section}{flat}"),
            ] {
                assert!(parse_config(&source).is_err(), "{source}");
            }
        }
    }

    #[test]
    fn rejects_malformed_adapter_sections_even_when_not_selected() {
        for form in [
            "(adapter)",
            "(adapter other)",
            r#"(adapter "pi")"#,
            "(adapter pi :flags)",
            "(adapter pi flags ())",
            "(adapter pi :pi-flags ())",
            "(adapter codex :foo ())",
            "(set :codex-flags ())",
            r#"(adapter codex :flags ("--no-subagents" "--subagents"))"#,
            r#"(adapter codex :flags ("--strict-config" "--strict-config"))"#,
            "(adapter codex :flags () :flags ())",
            "(adapter pi :models () :models ())",
            r#"(adapter pi :command "pi" :command "subpi")"#,
            "(adapter pi :command 1)",
            r#"(adapter pi :command "pi --help")"#,
            r#"(adapter pi :command "pi 'unfinished")"#,
            r#"(adapter pi :flags ("--yolo"))"#,
            r#"(adapter codex :command "")"#,
            r#"(adapter codex :command "codex --yolo")"#,
            r#"(adapter codex :command "--yolo")"#,
            r#"(adapter codex :flags "--yolo")"#,
            r#"(adapter codex :flags ("--yolo" "--yolo"))"#,
            r#"(adapter codex :flags ("--offline"))"#,
            r#"(adapter codex :models ((fast "c") (fast "c")))"#,
            r#"(adapter codex :models ((fast "c")))"#,
            "(adapter pi :models ())",
        ] {
            let result =
                parse_config(&format!("(dfl 1){form}")).and_then(|actions| evaluate(&actions));
            assert!(result.is_err(), "{form}");
        }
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
    fn agent_timeout_defaults_to_thirty_minutes() {
        let config = Config::default();
        assert_eq!(config.agent_timeout, Duration::from_secs(1800));
        let actions = parse_config("(dfl 1)\n(set :log-dir \"/tmp/logs\")\n").unwrap();
        let config = evaluate(&actions).unwrap();
        assert_eq!(config.agent_timeout, DEFAULT_AGENT_TIMEOUT);
        assert_eq!(config.agent_timeout.as_secs(), 1800);
    }

    #[test]
    fn agent_timeout_accepts_supported_duration_units() {
        for (raw, seconds) in [("1s", 1u64), ("30m", 1800), ("2h", 7200)] {
            let source = format!("(dfl 1)\n(set :agent-timeout \"{raw}\")\n");
            let actions = parse_config(&source).unwrap();
            let config = evaluate(&actions).unwrap();
            assert_eq!(config.agent_timeout, Duration::from_secs(seconds), "{raw}");
        }
    }

    #[test]
    fn agent_timeout_last_set_wins() {
        let actions =
            parse_config("(dfl 1)\n(set :agent-timeout \"1s\")\n(set :agent-timeout \"2h\")\n")
                .unwrap();
        let config = evaluate(&actions).unwrap();
        assert_eq!(config.agent_timeout, Duration::from_secs(7200));
    }

    #[test]
    fn agent_timeout_rejects_wrong_type() {
        let err = parse_config("(dfl 1)\n(set :agent-timeout 30)").unwrap_err();
        assert!(
            err.message.contains(":agent-timeout expects"),
            "{}",
            err.message
        );
        assert!(err.message.contains("duration string"), "{}", err.message);
    }

    #[test]
    fn agent_timeout_rejects_invalid_durations() {
        let invalid = [
            "",
            "0s",
            "-1s",
            "1.5m",
            "30",
            "30min",
            " 30m",
            "30m ",
            "30M",
            "s",
            "99999999999999999999999999999999s",
            "18446744073709551615h",
        ];
        for raw in invalid {
            let source = format!("(dfl 1)\n(set :agent-timeout \"{raw}\")\n");
            let err = parse_config(&source).unwrap_err();
            assert!(
                err.message.contains(":agent-timeout"),
                "{raw:?}: {}",
                err.message
            );
            assert!(
                err.message.contains("invalid duration")
                    || err.message.contains("duration must be greater than zero")
                    || err.message.contains("number is too large")
                    || err.message.contains("duration overflows seconds"),
                "{raw:?}: {}",
                err.message
            );
        }
    }

    #[test]
    fn bash_timeout_defaults_to_five_minutes() {
        let config = Config::default();
        assert_eq!(config.bash_timeout, Duration::from_secs(300));
        let actions = parse_config("(dfl 1)\n(set :log-dir \"/tmp/logs\")\n").unwrap();
        let config = evaluate(&actions).unwrap();
        assert_eq!(config.bash_timeout, DEFAULT_BASH_TIMEOUT);
        assert_eq!(config.agent_timeout, DEFAULT_AGENT_TIMEOUT);
    }

    #[test]
    fn bash_timeout_accepts_units_and_last_set_wins() {
        for (raw, seconds) in [("1s", 1u64), ("30m", 1800), ("2h", 7200)] {
            let source = format!("(dfl 1)\n(set :bash-timeout \"{raw}\")\n");
            let actions = parse_config(&source).unwrap();
            let config = evaluate(&actions).unwrap();
            assert_eq!(config.bash_timeout, Duration::from_secs(seconds), "{raw}");
        }
        let actions =
            parse_config("(dfl 1)\n(set :bash-timeout \"1s\")\n(set :bash-timeout \"2h\")\n")
                .unwrap();
        let config = evaluate(&actions).unwrap();
        assert_eq!(config.bash_timeout, Duration::from_secs(7200));
    }

    #[test]
    fn bash_timeout_rejects_wrong_type_and_invalid_durations() {
        let err = parse_config("(dfl 1)\n(set :bash-timeout 30)").unwrap_err();
        assert!(
            err.message.contains(":bash-timeout expects"),
            "{}",
            err.message
        );
        for raw in ["", "0s", "-1s", "1.5m", "30", "30M"] {
            let source = format!("(dfl 1)\n(set :bash-timeout \"{raw}\")\n");
            let err = parse_config(&source).unwrap_err();
            assert!(
                err.message.contains(":bash-timeout"),
                "{raw}: {}",
                err.message
            );
        }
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
