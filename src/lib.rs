pub mod adapters;
pub mod ast;
pub mod backend;
pub mod cancel;
pub mod choices;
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

pub use contracts::describe as describe_contract;
pub use error::{Error, Phase, Result};
pub use loader::{
    check_source_with_children, load_preview, load_preview_at, load_preview_in,
    load_preview_with_base, resolve_preview_resource, Unit as PreviewUnit,
};
pub use parser::parse_program;
pub use validate::validate;

use ast::Program;

/// Parses and validates a DFL program without a source path.
/// As for files, `include` accepts only libraries and allows at most 16 edges
/// from the root, independently of `run-file` nesting.
pub fn check_source(source: &str) -> Result<Program> {
    check_source_for_adapter(source, false)
}

/// Like [`check_source`], but applies the selected adapter's option compatibility rules.
pub fn check_source_for_adapter(source: &str, codex: bool) -> Result<Program> {
    loader::load(source, None, Some(codex))
}

/// Resolve includes and resources relative to the source file, then validate it.
/// Workspace locators use the current working directory as the base workspace.
pub fn check_source_at(source: &str, path: &std::path::Path, codex: bool) -> Result<Program> {
    check_source_at_workspace(source, path, std::path::Path::new("."), codex)
}

/// Resolve includes and resources relative to the source file and the explicit
/// base workspace, then validate the program.
pub fn check_source_at_workspace(
    source: &str,
    path: &std::path::Path,
    workspace: &std::path::Path,
    codex: bool,
) -> Result<Program> {
    loader::load_tracked(source, Some(path), Some(workspace), Some(codex), None)
}
