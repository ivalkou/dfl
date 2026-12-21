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

/// Runtime variables for an agent (currently model and thinking level).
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

    /// Returns a copy of `self` with values overridden by `overrides`.
    pub fn merged_with(&self, overrides: &AgentVars) -> AgentVars {
        AgentVars {
            model: overrides.model.clone().or_else(|| self.model.clone()),
            thinking: overrides.thinking.clone().or_else(|| self.thinking.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSpec {
    pub name: String,
    pub prompt: String,
    /// Persistent role/system instructions for the agent.
    pub instructions: Option<String>,
    /// Per-agent variables (model, thinking).
    pub vars: AgentVars,
    /// Agent working directory relative to the program working directory.
    pub workspace: Option<String>,
    pub reads: Vec<AgentPath>,
    pub writes: Vec<AgentPath>,
    pub tools: Vec<String>,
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
