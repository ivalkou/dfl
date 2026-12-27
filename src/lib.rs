pub mod adapters;
pub mod ast;
pub mod backend;
pub mod cancel;
pub mod config;
pub(crate) mod contracts;
pub mod error;
pub mod format;
pub mod interp;
pub mod isolation;
pub mod journal;
pub mod json;
mod loader;
mod markdown;
pub mod parser;
mod progress;
pub mod recovery;
pub mod report;
pub mod runner;
pub mod sexp;
pub mod style;
pub mod suite;
pub mod text;
pub mod validate;
pub mod workflows;

pub use error::{Error, Phase, Result};
pub use loader::{load_preview, Unit as PreviewUnit};
pub use markdown::describe as describe_contract;
pub use parser::parse_program;
pub use validate::validate;

use ast::Program;

/// Parses and validates a DFL program.
pub fn check_source(source: &str) -> Result<Program> {
    check_source_for_adapter(source, false)
}

/// Validates a workflow using the selected adapter's option compatibility rules.
pub fn check_source_for_adapter(source: &str, codex: bool) -> Result<Program> {
    loader::load(source, None, Some(codex))
}

/// Resolve includes and resources relative to the source file, then validate it.
pub fn check_source_at(source: &str, path: &std::path::Path, codex: bool) -> Result<Program> {
    loader::load(source, Some(path), Some(codex))
}
