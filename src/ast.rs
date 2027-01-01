use std::collections::BTreeMap;
use std::fmt;

use crate::sexp::Span;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    pub path: std::path::PathBuf,
    pub target: std::path::PathBuf,
    pub text: String,
    pub script: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub version: u32,
    pub library: bool,
    pub hidden: bool,
    /// Workflow isolation preference; `None` inherits the configured default.
    pub isolate: Option<bool>,
    /// Canonical resource boundary captured when loading a source file.
    pub source_root: Option<std::path::PathBuf>,
    /// Absolute, non-canonical paths and exact UTF-8 inputs used by the loader.
    pub dependencies: Vec<Dependency>,
    /// Program working directory relative to the base workspace.
    pub workspace: Option<String>,
    /// Log directory override from `(dfl 1 :log-dir "...")`.
    pub log_dir: Option<String>,
    /// Human-readable workflow name from `(dfl 1 :name "...")`.
    pub name: Option<String>,
    /// Human-readable workflow purpose from `(dfl 1 :description "...")`.
    pub description: Option<String>,
    /// Optional workflow author from `(dfl 1 :author "...")`.
    pub author: Option<String>,
    /// Declared input parameter contract from `(dfl 1 :params (...))`.
    /// `None` preserves the legacy open input behavior.
    pub params: Option<Vec<ParamSpec>>,
    pub agents: Vec<AgentSpec>,
    pub specs: Vec<DocumentSpec>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

/// A workflow input parameter declared in `(dfl 1 :params (...))`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamSpec {
    pub name: String,
    /// Default value makes the parameter optional.
    pub default: Option<String>,
    pub description: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSpec {
    pub name: String,
    pub format: DocumentFormat,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentFormat {
    Markdown(MarkdownSpec),
    Json(JsonSpec),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonSpec {
    pub text: String,
    pub(crate) schema: std::sync::Arc<crate::contracts::json_schema::Schema>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownSpec {
    pub title: String,
    pub sections: Vec<Section>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub heading: String,
    pub required: bool,
    pub nonempty: bool,
    pub min_items: Option<usize>,
    pub values: Vec<String>,
    pub instructions: Option<String>,
}

/// A literal locator used by includes, run-file, and run-script targets.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LocatorKind {
    /// `"path"`: relative to the program workspace.
    Workspace(String),
    /// `#"path"`: relative to the declaring DFL file and confined to its source root.
    Resource(String),
    /// `(artifact "path")`: relative to the per-run artifacts directory.
    Artifact(String),
}

/// A locator with the canonical target filled by the loader for static resources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locator {
    pub kind: LocatorKind,
    pub span: Option<Span>,
    /// Canonical resolved path for resource locators loaded through a source file.
    pub resolved: Option<std::path::PathBuf>,
}

impl Locator {
    pub fn workspace(path: String, span: Option<Span>) -> Self {
        Self {
            kind: LocatorKind::Workspace(path),
            span,
            resolved: None,
        }
    }

    pub fn resource(path: String, span: Option<Span>) -> Self {
        Self {
            kind: LocatorKind::Resource(path),
            span,
            resolved: None,
        }
    }

    pub fn artifact(path: String, span: Option<Span>) -> Self {
        Self {
            kind: LocatorKind::Artifact(path),
            span,
            resolved: None,
        }
    }

    pub fn path(&self) -> &str {
        match &self.kind {
            LocatorKind::Workspace(path)
            | LocatorKind::Resource(path)
            | LocatorKind::Artifact(path) => path,
        }
    }

    pub fn is_resource(&self) -> bool {
        matches!(self.kind, LocatorKind::Resource(_))
    }
}

impl fmt::Display for Locator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            LocatorKind::Workspace(path) => write!(f, "{path:?}"),
            LocatorKind::Resource(path) => write!(f, "#\"{path}\""),
            LocatorKind::Artifact(path) => write!(f, "(artifact {path:?})"),
        }
    }
}

/// The base directory of a path declared by a run statement.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AgentPathKind {
    /// Relative to the agent working directory.
    Workspace(String),
    /// Relative to the per-run artifacts directory.
    Artifact(String),
}

/// A file path declared by a run statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPath {
    pub spec: Option<String>,
    /// Location of an explicit contract binding.
    pub span: Option<Span>,
    pub kind: AgentPathKind,
    /// Optional reads may be absent at run time.
    pub optional: bool,
}

impl AgentPath {
    pub fn workspace(path: String, optional: bool) -> Self {
        Self {
            kind: AgentPathKind::Workspace(path),
            spec: None,
            span: None,
            optional,
        }
    }

    pub fn artifact(path: String, optional: bool) -> Self {
        Self {
            kind: AgentPathKind::Artifact(path),
            spec: None,
            span: None,
            optional,
        }
    }

    pub fn path(&self) -> &str {
        match &self.kind {
            AgentPathKind::Workspace(path) | AgentPathKind::Artifact(path) => path,
        }
    }
}

impl fmt::Display for AgentPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.kind, self.optional) {
            (AgentPathKind::Workspace(path), false) => write!(f, "{path}"),
            (AgentPathKind::Artifact(path), false) => write!(f, "(artifact \"{path}\")"),
            (AgentPathKind::Workspace(path), true) => write!(f, "(optional \"{path}\")"),
            (AgentPathKind::Artifact(path), true) => {
                write!(f, "(optional (artifact \"{path}\"))")
            }
        }
    }
}

pub const THINKING_LEVELS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Validate a single Codex flag list. Only global adapter settings may opt into --yolo.
pub fn validate_codex_flags(
    tokens: &[String],
    allow_yolo: bool,
) -> std::result::Result<(), String> {
    for (i, token) in tokens.iter().enumerate() {
        match token.as_str() {
            "--subagents" | "--no-subagents" | "--strict-config" => {}
            "--yolo" if allow_yolo => {}
            "--yolo" => {
                return Err(
                    "Codex flag '--yolo' is only allowed in adapter codex :flags".to_string(),
                )
            }
            _ => return Err(format!("unsupported Codex flag '{token}'")),
        }
        if tokens[..i].contains(token) {
            return Err(format!("duplicate Codex flag '{token}'"));
        }
    }
    if tokens.iter().any(|t| t == "--subagents") && tokens.iter().any(|t| t == "--no-subagents") {
        return Err("conflicting Codex flags '--subagents' and '--no-subagents'".to_string());
    }
    Ok(())
}

/// Validates the small allowlist of rare pi flags accepted in `:pi-flags`
/// and in the tail of `:pi-command`. Adapter-owned flags (tools, model,
/// skills, extensions, system prompts, session/mode controls, ...) are
/// intentionally rejected.
pub fn validate_pi_flags(tokens: &[String]) -> std::result::Result<(), String> {
    const NO_VALUE: &[&str] = &[
        "--no-context-files",
        "-nc",
        "--no-extensions",
        "-ne",
        "--no-prompt-templates",
        "-np",
        "--no-approve",
        "-na",
        "--approve",
        "-a",
        "--offline",
    ];
    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i].trim();
        if token != tokens[i] || token.is_empty() {
            return Err(format!("invalid pi flag token '{token}'"));
        }
        if NO_VALUE.contains(&token) {
            i += 1;
            continue;
        }
        if token == "--provider" {
            let Some(value) = tokens.get(i + 1) else {
                return Err("pi flag '--provider' requires a value".to_string());
            };
            if value.trim().is_empty() {
                return Err("pi flag '--provider' requires a non-empty value".to_string());
            }
            if value.starts_with('-') {
                return Err(format!(
                    "pi flag '--provider' value '{value}' must not start with '-'"
                ));
            }
            i += 2;
            continue;
        }
        return Err(format!("unsupported pi flag '{token}'"));
    }
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentVars {
    pub model: Option<String>,
    pub thinking: Option<String>,
}

impl AgentVars {
    pub fn validate(&self) -> std::result::Result<(), String> {
        if let Some(model) = &self.model {
            if model.trim().is_empty() {
                return Err(":model must not be empty".to_string());
            }
        }
        if let Some(thinking) = &self.thinking {
            if !THINKING_LEVELS.contains(&thinking.as_str()) {
                return Err(format!(
                    ":thinking must be one of {}",
                    THINKING_LEVELS.join(", ")
                ));
            }
        }
        Ok(())
    }
}

/// A named model profile configured in `init.dfl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelProfile {
    pub model: String,
    pub thinking: Option<String>,
}

impl ModelProfile {
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.model.trim().is_empty() {
            return Err("model profile must not be empty".to_string());
        }
        if let Some(thinking) = &self.thinking {
            if !THINKING_LEVELS.contains(&thinking.as_str()) {
                return Err(format!(
                    "model profile thinking must be one of {}",
                    THINKING_LEVELS.join(", ")
                ));
            }
        }
        Ok(())
    }
}

/// Model profiles configured in `init.dfl`: abstract name -> model + thinking.
pub type ModelProfiles = BTreeMap<String, ModelProfile>;

/// Warning emitted when a profile is referenced but no `:models` is configured.
pub fn fallback_model_warning(owner: &str, profile: &str) -> String {
    format!(
        "{owner}: unknown model profile '{profile}'; no :models configured, falling back to the adapter's default model"
    )
}

/// Profiles every model configuration must define so workflows stay portable.
pub const REQUIRED_MODEL_PROFILES: [&str; 2] = ["fast", "smart"];

/// Named workflow parameters passed from CLI (`--param`) or `run-file`.
pub type Params = BTreeMap<String, String>;

/// A piece of a template string split around valid placeholders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplatePart<'a> {
    Text(&'a str),
    Placeholder(&'a str),
    /// `{{output:name}}` or `{{output?:name}}` (optional).
    Output {
        name: &'a str,
        optional: bool,
    },
}

/// Splits a template into literal text and valid `{{name}}` / output placeholders.
/// Invalid placeholder names and unmatched delimiters stay literal text.
pub fn parse_template(template: &str) -> Vec<TemplatePart<'_>> {
    let mut parts = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        if let Some(end) = after.find("}}") {
            let name = &after[..end];
            if let Some((output_name, optional)) = parse_output_reference(name) {
                if start > 0 {
                    parts.push(TemplatePart::Text(&rest[..start]));
                }
                parts.push(TemplatePart::Output {
                    name: output_name,
                    optional,
                });
                rest = &after[end + 2..];
                continue;
            }
            if is_valid_param_name(name) {
                if start > 0 {
                    parts.push(TemplatePart::Text(&rest[..start]));
                }
                parts.push(TemplatePart::Placeholder(name));
                rest = &after[end + 2..];
                continue;
            }
        }
        // The opening "{{" is literal; keep scanning after it.
        parts.push(TemplatePart::Text(&rest[..start + 2]));
        rest = after;
    }
    if !rest.is_empty() {
        parts.push(TemplatePart::Text(rest));
    }
    parts
}

fn parse_output_reference(text: &str) -> Option<(&str, bool)> {
    let (name, optional) = if let Some(rest) = text.strip_prefix("output?:") {
        (rest, true)
    } else {
        (text.strip_prefix("output:")?, false)
    };
    // Qualified agent names consist of symbols, not parameter identifiers.
    let qualified = name.split_once('.').is_some_and(|(prefix, agent)| {
        !name.contains("{{")
            && crate::sexp::is_symbol_token(prefix)
            && crate::sexp::is_symbol_token(agent)
    });
    if is_valid_param_name(name) || qualified {
        Some((name, optional))
    } else {
        None
    }
}

/// Prefix for skill name references in `:skills` entries (`"skill:<name>"`).
pub const SKILL_NAME_PREFIX: &str = "skill:";

/// Returns the skill name when a `:skills` entry uses the `skill:<name>` form.
pub fn skill_name_reference(raw: &str) -> Option<&str> {
    raw.strip_prefix(SKILL_NAME_PREFIX)
}

/// Agent Skills names: lowercase ASCII letters, digits, and hyphens, up to 64
/// characters, with no leading/trailing hyphen and no consecutive hyphens.
pub fn is_valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
}

/// Parameter and placeholder names use a small identifier-like alphabet so
/// that `{{name}}` placeholders can be parsed unambiguously.
pub fn is_valid_param_name(name: &str) -> bool {
    if name == "on-fail" {
        return false;
    }
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

/// Reference to a model profile with an optional per-agent thinking override.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRef {
    pub name: String,
    pub thinking: Option<String>,
}

impl ModelRef {
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.name.trim().is_empty() {
            return Err(":model name must not be empty".to_string());
        }
        if let Some(thinking) = &self.thinking {
            if !THINKING_LEVELS.contains(&thinking.as_str()) {
                return Err(format!(
                    ":model thinking must be one of {}",
                    THINKING_LEVELS.join(", ")
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSpec {
    /// Static location of the current invocation, empty on declarations.
    pub step_id: String,
    /// Execution address of this turn, including enclosing iterations and branches.
    pub step_addr: String,
    pub name: String,
    /// Include sites through the original declaration, for imported agents only.
    pub import_origin: Option<String>,
    /// Populated from the run statement at invocation time, like reads and writes.
    pub prompt: String,
    /// Replaces pi's base system prompt.
    pub system_prompt: Option<String>,
    /// Persistent role/system instructions appended to the system prompt.
    pub instructions: Option<String>,
    /// Literal prohibitions folded into instructions when preparing a run.
    pub restrictions: Option<String>,
    /// Authored model reference (profile name and optional thinking override).
    pub model: Option<ModelRef>,
    /// Selected profile alias, including inherited defaults, if resolution succeeded.
    pub resolved_profile: Option<String>,
    /// Resolved runtime variables (concrete model and thinking), filled by the interpreter.
    pub vars: AgentVars,
    /// Agent working directory relative to the program working directory.
    pub workspace: Option<String>,
    pub reads: Vec<AgentPath>,
    pub writes: Vec<AgentPath>,
    pub retries: usize,
    pub session_dir: Option<std::path::PathBuf>,
    pub correction: bool,
    /// Tool allowlist; `None` means pi defaults, `Some([])` means no tools.
    pub tools: Option<Vec<String>>,
    pub exclude_tools: Vec<String>,
    /// MCP server allowlist; `Some([])` disables MCP.
    pub mcp: Option<Vec<String>>,
    /// Skill paths or `skill:<name>` references; `None` means pi discovery,
    /// `Some([])` means no skills.
    pub skills: Option<Vec<String>>,
    /// Absolute resolved skill paths, filled by the interpreter.
    pub resolved_skills: Vec<String>,
    /// Extra raw flags passed to pi (for rare options).
    pub pi_flags: Vec<String>,
    /// Extra Codex flags; only the adapter config may enable --yolo.
    pub codex_flags: Vec<String>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    pub recommended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChoiceSource {
    /// Empty only for a custom-only gate.
    Inline(Vec<Choice>),
    File(AgentPath),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateChoices {
    pub source: ChoiceSource,
    pub multiple: bool,
    pub custom: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StmtKind {
    Gate {
        name: String,
        instructions: String,
        choices: Option<Box<GateChoices>>,
        reads: Vec<AgentPath>,
        writes: Vec<AgentPath>,
        on_revise: Option<Box<Stmt>>,
        on_reject: Option<Box<Stmt>>,
    },
    Run {
        /// Defaults to the agent name when omitted.
        name: Option<String>,
        agent: String,
        prompt: String,
        reads: Vec<AgentPath>,
        writes: Vec<AgentPath>,
        retries: usize,
        on_fail: Option<Box<Stmt>>,
    },
    Validate {
        path: AgentPath,
        on_fail: Option<Box<Stmt>>,
    },
    /// Run another `.dfl` file with named parameters (the legacy positional
    /// prompt is stored under the `prompt` key).
    RunFile {
        /// Optional parent output name; the child's `return` value is stored under it.
        name: Option<String>,
        target: Locator,
        params: Params,
        on_fail: Option<Box<Stmt>>,
    },
    /// Execute a script target directly or through an optional interpreter.
    RunScript {
        /// Optional output name; captured stdout is stored under it.
        name: Option<String>,
        target: Locator,
        interpreter: Option<String>,
        args: Vec<String>,
        env: Vec<(String, String)>,
        timeout: Option<String>,
        on_fail: Option<Box<Stmt>>,
    },
    Log {
        message: String,
    },
    /// Abort the current program with an explicit error message.
    Fail {
        message: String,
    },
    /// Stop the current program and optionally return a string output to the parent.
    Return {
        value: Option<Expr>,
    },
    /// Run a non-interactive shell command in the program workspace.
    Shell {
        /// Optional output name; captured stdout is stored under it.
        name: Option<String>,
        /// Raw command template expanded before execution.
        command: String,
        /// Optional per-step timeout duration string (`s`/`m`/`h` suffix).
        timeout: Option<String>,
        /// Environment overrides applied to the child process (template-expanded values).
        env: Vec<(String, String)>,
        on_fail: Option<Box<Stmt>>,
    },
    Seq {
        body: Vec<Stmt>,
    },
    Parallel {
        body: Vec<Stmt>,
    },
    If {
        cond: Expr,
        then_branch: Box<Stmt>,
        else_branch: Option<Box<Stmt>>,
    },
    ForIn {
        name: String,
        source: ForSource,
        parallel: usize,
        body: Vec<Stmt>,
    },
    Until {
        cond: Expr,
        /// `None` means `:max` is missing; the validator rejects it.
        max: Option<u32>,
        on_limit: Option<Box<Stmt>>,
        body: Vec<Stmt>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForSource {
    Literal(Vec<String>),
    /// A string expression yielding a JSON array of strings.
    Expr(Expr),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExprKind {
    Bool(bool),
    Str(String),
    /// Returns the path of a run-scoped artifact file as a string.
    Artifact(String),
    /// Returns a previously captured step output.
    Output(String),
    /// Tests whether a named output includes the given choice ID.
    Selected(String, String),
    /// Reads an effective workflow parameter value by name.
    Param(String),
    Call {
        name: String,
        args: Vec<Expr>,
    },
}

impl Expr {
    pub fn span(&self) -> Span {
        self.span
    }
}

impl Stmt {
    pub fn span(&self) -> Span {
        self.span
    }
}
