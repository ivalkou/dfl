use std::fmt;

use crate::sexp::Span;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Parse,
    Validate,
    Config,
    Runtime,
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Phase::Parse => write!(f, "parse"),
            Phase::Validate => write!(f, "validate"),
            Phase::Config => write!(f, "config"),
            Phase::Runtime => write!(f, "runtime"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailureKind {
    Other,
    Workflow,
    Publication,
}

#[derive(Debug, Clone)]
pub struct Error {
    pub phase: Phase,
    pub message: String,
    pub span: Option<Span>,
    pub interrupted: bool,
    failure: FailureKind,
}

impl Error {
    pub fn parse(message: impl Into<String>, span: Option<Span>) -> Self {
        Error {
            phase: Phase::Parse,
            message: message.into(),
            span,
            interrupted: false,
            failure: FailureKind::Other,
        }
    }

    pub fn validate(message: impl Into<String>, span: Option<Span>) -> Self {
        Error {
            phase: Phase::Validate,
            message: message.into(),
            span,
            interrupted: false,
            failure: FailureKind::Other,
        }
    }

    pub fn config(message: impl Into<String>, span: Option<Span>) -> Self {
        Error {
            phase: Phase::Config,
            message: message.into(),
            span,
            interrupted: false,
            failure: FailureKind::Other,
        }
    }

    pub fn runtime(message: impl Into<String>, span: Option<Span>) -> Self {
        Error {
            phase: Phase::Runtime,
            message: message.into(),
            span,
            interrupted: false,
            failure: FailureKind::Other,
        }
    }

    pub fn interrupted(message: impl Into<String>) -> Self {
        Error {
            phase: Phase::Runtime,
            message: message.into(),
            span: None,
            interrupted: true,
            failure: FailureKind::Other,
        }
    }

    pub fn workflow_failure(message: impl Into<String>, span: Option<Span>) -> Self {
        Self {
            failure: FailureKind::Workflow,
            ..Self::runtime(message, span)
        }
    }

    /// True only for an explicit `(fail ...)` statement.
    pub fn is_workflow_failure(&self) -> bool {
        self.failure == FailureKind::Workflow
    }

    pub fn publication_failure(message: String) -> Self {
        let mut err = Self::runtime(
            format!("workflow completed; auto-apply failed: {message}"),
            None,
        );
        err.failure = FailureKind::Publication;
        err
    }

    pub fn is_publication_failure(&self) -> bool {
        self.failure == FailureKind::Publication
    }

    pub fn is_interrupted(&self) -> bool {
        self.interrupted
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.span {
            Some(span) => write!(
                f,
                "{}:{}: {}: {}",
                span.line, span.col, self.phase, self.message
            ),
            None => write!(f, "{}: {}", self.phase, self.message),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
