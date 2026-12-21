use crate::sexp::Span;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub version: u32,
    pub processes: Vec<Process>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub name: String,
    /// Рабочая директория процесса относительно базовой (по умолчанию cwd).
    pub workspace: Option<String>,
    pub agents: Vec<AgentSpec>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSpec {
    pub name: String,
    pub prompt: String,
    /// Рабочая директория агента относительно рабочей директории процесса.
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
    /// Запустить мета-агента, который создаёт DFL-файл `target` по `prompt`.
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
        /// `None` — опция `:max` не задана; это ловит валидатор.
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
