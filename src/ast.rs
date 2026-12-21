use crate::sexp::Span;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub version: u32,
    /// Log directory override from `(dfl 1 :log-dir "...")`.
    pub log_dir: Option<String>,
    pub processes: Vec<Process>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub name: String,
    /// Process working directory relative to the base (defaults to cwd).
    pub workspace: Option<String>,
    /// Log directory override for this process, relative to the base workspace.
    pub log_dir: Option<String>,
    pub agents: Vec<AgentSpec>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSpec {
    pub name: String,
    pub prompt: String,
    /// Agent working directory relative to the process working directory.
    pub workspace: Option<String>,
    pub reads: Vec<String>,
    pub writes: Vec<String>,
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
    Call { name: String, args: Vec<Expr> },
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
