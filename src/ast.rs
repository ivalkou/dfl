use std::collections::BTreeMap;
use std::fmt;

use crate::sexp::Span;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub version: u32,
    /// Program working directory relative to the base workspace.
    pub workspace: Option<String>,
    /// Log directory override from `(dfl 1 :log-dir "...")`.
    pub log_dir: Option<String>,
    pub agents: Vec<AgentSpec>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

/// A file path declared by an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentPath {
    /// Relative to the agent working directory.
    Workspace(String),
    /// Relative to the per-run artifacts directory.
    Artifact(String),
}

impl AgentPath {
    pub fn path(&self) -> &str {
        match self {
            AgentPath::Workspace(path) | AgentPath::Artifact(path) => path,
        }
    }
}

impl fmt::Display for AgentPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AgentPath::Workspace(path) => write!(f, "{path}"),
            AgentPath::Artifact(path) => write!(f, "(artifact \"{path}\")"),
        }
    }
}

pub const THINKING_LEVELS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];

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
    pub name: String,
    pub prompt: String,
    /// Replaces pi's base system prompt.
    pub system_prompt: Option<String>,
    /// Persistent role/system instructions appended to the system prompt.
    pub instructions: Option<String>,
    /// Authored model reference (profile name and optional thinking override).
    pub model: Option<ModelRef>,
    /// Resolved runtime variables (concrete model and thinking), filled by the interpreter.
    pub vars: AgentVars,
    /// Agent working directory relative to the program working directory.
    pub workspace: Option<String>,
    pub reads: Vec<AgentPath>,
    pub writes: Vec<AgentPath>,
    /// Tool allowlist; `None` means pi defaults, `Some([])` means no tools.
    pub tools: Option<Vec<String>>,
    pub exclude_tools: Vec<String>,
    /// MCP server allowlist; `Some([])` disables MCP.
    pub mcp: Option<Vec<String>>,
    /// Skill paths; `None` means pi discovery, `Some([])` means no skills.
    pub skills: Option<Vec<String>>,
    /// Absolute resolved skill paths, filled by the interpreter.
    pub resolved_skills: Vec<String>,
    /// Extra raw flags passed to pi (for rare options).
    pub pi_flags: Vec<String>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StmtKind {
    Run {
        agent: String,
    },
    /// Run the meta-agent that creates the DFL file `target` from `prompt`.
    Generate {
        target: String,
        prompt: String,
    },
    /// Run another `.dfl` file with an optional external prompt.
    RunFile {
        target: String,
        prompt: Option<String>,
    },
    Log {
        message: String,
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
    Until {
        cond: Expr,
        /// `None` means `:max` is missing; the validator rejects it.
        max: Option<u32>,
        on_limit: Option<Box<Stmt>>,
        body: Vec<Stmt>,
    },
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
