pub mod ast;
pub mod config;
pub mod error;
pub mod interp;
pub mod parser;
pub mod runner;
pub mod sexp;
pub mod validate;

pub use error::{Error, Phase, Result};
pub use parser::parse_program;
pub use validate::validate;

use ast::Program;

/// Разбирает и валидирует программу DFL.
pub fn check_source(source: &str) -> Result<Program> {
    let program = parse_program(source)?;
    validate(&program)?;
    Ok(program)
}
