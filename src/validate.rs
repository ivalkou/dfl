//! Static validation of the DFL AST.

use std::collections::HashSet;

use crate::ast::{AgentSpec, Expr, ExprKind, Process, Program, Stmt, StmtKind};
use crate::error::{Error, Result};
use crate::sexp::Span;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExprType {
    Bool,
    Str,
}

pub fn validate(program: &Program) -> Result<()> {
    if program.version != 1 {
        return Err(Error::validate(
            format!("only DFL version 1 is supported, got {}", program.version),
            Some(program.span),
        ));
    }
    if program.processes.is_empty() {
        return Err(Error::validate(
            "the file must contain at least one (process ...)",
            Some(program.span),
        ));
    }
    if let Some(log_dir) = &program.log_dir {
        validate_workspace_path(log_dir, "dfl :log-dir", program.span)?;
    }

    let mut process_names = HashSet::new();
    for process in &program.processes {
        if process.name.trim().is_empty() {
            return Err(Error::validate(
                "process name must not be empty",
                Some(process.span),
            ));
        }
        if !process_names.insert(process.name.as_str()) {
            return Err(Error::validate(
                format!("process '{}' is declared more than once", process.name),
                Some(process.span),
            ));
        }
        validate_process(process)?;
    }
    Ok(())
}

fn validate_process(process: &Process) -> Result<()> {
    if process.body.is_empty() {
        return Err(Error::validate(
            format!(
                "process '{}': at least one statement is required",
                process.name
            ),
            Some(process.span),
        ));
    }
    if let Some(workspace) = &process.workspace {
        validate_workspace_path(
            workspace,
            &format!("process '{}': :workspace", process.name),
            process.span,
        )?;
    }
    if let Some(log_dir) = &process.log_dir {
        validate_workspace_path(
            log_dir,
            &format!("process '{}': :log-dir", process.name),
            process.span,
        )?;
    }

    let mut agent_names = HashSet::new();
    for agent in &process.agents {
        validate_agent(process, agent)?;
        if !agent_names.insert(agent.name.as_str()) {
            return Err(Error::validate(
                format!(
                    "process '{}': agent '{}' is declared more than once",
                    process.name, agent.name
                ),
                Some(agent.span),
            ));
        }
    }

    for stmt in &process.body {
        validate_stmt(stmt, &agent_names)?;
    }
    Ok(())
}

fn validate_agent(process: &Process, agent: &AgentSpec) -> Result<()> {
    if agent.name.trim().is_empty() {
        return Err(Error::validate(
            format!("process '{}': agent name must not be empty", process.name),
            Some(agent.span),
        ));
    }
    if agent.prompt.trim().is_empty() {
        return Err(Error::validate(
            format!("agent '{}': :prompt must not be empty", agent.name),
            Some(agent.span),
        ));
    }
    if let Some(workspace) = &agent.workspace {
        validate_workspace_path(
            workspace,
            &format!("agent '{}': :workspace", agent.name),
            agent.span,
        )?;
    }
    for path in &agent.reads {
        validate_artifact_path(path, "reads", &agent.name, agent.span)?;
    }
    for path in &agent.writes {
        validate_artifact_path(path, "writes", &agent.name, agent.span)?;
    }
    for tool in &agent.tools {
        if tool.trim().is_empty() {
            return Err(Error::validate(
                format!("agent '{}': empty tool name in :tools", agent.name),
                Some(agent.span),
            ));
        }
    }
    Ok(())
}

/// Returns true if a relative path contains a `..` component.
pub(crate) fn has_parent_component(path: &str) -> bool {
    path.split('/')
        .chain(path.split('\\'))
        .any(|part| part == "..")
}

fn validate_workspace_path(path: &str, what: &str, span: Span) -> Result<()> {
    if path.trim().is_empty() {
        return Err(Error::validate(
            format!("{what}: path must not be empty"),
            Some(span),
        ));
    }
    if path.starts_with('/') || path.starts_with('\\') || path.starts_with('~') {
        return Err(Error::validate(
            format!("{what}: path '{path}' must be relative"),
            Some(span),
        ));
    }
    if has_parent_component(path) {
        return Err(Error::validate(
            format!("{what}: path '{path}' must not contain '..'"),
            Some(span),
        ));
    }
    Ok(())
}

fn validate_artifact_path(path: &str, field: &str, agent: &str, span: Span) -> Result<()> {
    if path.trim().is_empty() {
        return Err(Error::validate(
            format!("agent '{agent}': empty path in :{field}"),
            Some(span),
        ));
    }
    if path.starts_with('/') || path.starts_with('\\') {
        return Err(Error::validate(
            format!("agent '{agent}': path '{path}' in :{field} must be relative"),
            Some(span),
        ));
    }
    if has_parent_component(path) {
        return Err(Error::validate(
            format!("agent '{agent}': path '{path}' in :{field} must not contain '..'"),
            Some(span),
        ));
    }
    Ok(())
}

fn validate_stmt(stmt: &Stmt, agents: &HashSet<&str>) -> Result<()> {
    match &stmt.kind {
        StmtKind::Run { agent } => {
            if !agents.contains(agent.as_str()) {
                return Err(Error::validate(
                    format!("run: agent '{agent}' is not declared in this process"),
                    Some(stmt.span),
                ));
            }
            Ok(())
        }
        StmtKind::Generate { target, prompt } => {
            if target.trim().is_empty() {
                return Err(Error::validate(
                    "generate: path must not be empty",
                    Some(stmt.span),
                ));
            }
            if !target.ends_with(".dfl") {
                return Err(Error::validate(
                    format!("generate: path '{target}' must end with .dfl"),
                    Some(stmt.span),
                ));
            }
            if target.starts_with('/') || target.starts_with('\\') {
                return Err(Error::validate(
                    format!("generate: path '{target}' must be relative"),
                    Some(stmt.span),
                ));
            }
            if has_parent_component(target) {
                return Err(Error::validate(
                    format!("generate: path '{target}' must not contain '..'"),
                    Some(stmt.span),
                ));
            }
            if prompt.trim().is_empty() {
                return Err(Error::validate(
                    "generate: prompt must not be empty",
                    Some(stmt.span),
                ));
            }
            Ok(())
        }
        StmtKind::Log { message } => {
            if message.trim().is_empty() {
                return Err(Error::validate(
                    "log: message must not be empty",
                    Some(stmt.span),
                ));
            }
            Ok(())
        }
        StmtKind::Seq { body } | StmtKind::Parallel { body } => {
            if body.is_empty() {
                return Err(Error::validate(
                    "seq/parallel: at least one nested statement is required",
                    Some(stmt.span),
                ));
            }
            for child in body {
                validate_stmt(child, agents)?;
            }
            Ok(())
        }
        StmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expect_bool(cond, "if")?;
            validate_stmt(then_branch, agents)?;
            if let Some(otherwise) = else_branch {
                validate_stmt(otherwise, agents)?;
            }
            Ok(())
        }
        StmtKind::Until {
            cond,
            max,
            on_limit,
            body,
        } => {
            expect_bool(cond, "until")?;
            match max {
                None => {
                    return Err(Error::validate(
                        "until: :max is required (infinite loop protection)",
                        Some(stmt.span),
                    ))
                }
                Some(0) => {
                    return Err(Error::validate(
                        "until: :max must be greater than zero",
                        Some(stmt.span),
                    ))
                }
                Some(_) => {}
            }
            if body.is_empty() {
                return Err(Error::validate(
                    "until: at least one statement is required in the loop body",
                    Some(stmt.span),
                ));
            }
            for child in body {
                validate_stmt(child, agents)?;
            }
            if let Some(limit_stmt) = on_limit {
                validate_stmt(limit_stmt, agents)?;
            }
            Ok(())
        }
    }
}

fn expect_bool(expr: &Expr, what: &str) -> Result<()> {
    let ty = validate_expr(expr)?;
    if ty != ExprType::Bool {
        return Err(Error::validate(
            format!("{what}: condition must be a boolean expression"),
            Some(expr.span),
        ));
    }
    Ok(())
}

fn validate_expr(expr: &Expr) -> Result<ExprType> {
    match &expr.kind {
        ExprKind::Bool(_) => Ok(ExprType::Bool),
        ExprKind::Str(_) => Ok(ExprType::Str),
        ExprKind::Call { name, args } => match name.as_str() {
            "not" => {
                expect_arity(name, args, 1, expr.span)?;
                expect_arg_type(&args[0], ExprType::Bool, name)?;
                Ok(ExprType::Bool)
            }
            "and" | "or" => {
                if args.is_empty() {
                    return Err(Error::validate(
                        format!("function '{name}' requires at least one argument"),
                        Some(expr.span),
                    ));
                }
                for arg in args {
                    expect_arg_type(arg, ExprType::Bool, name)?;
                }
                Ok(ExprType::Bool)
            }
            "approved?" | "exists?" => {
                expect_arity(name, args, 1, expr.span)?;
                expect_arg_type(&args[0], ExprType::Str, name)?;
                Ok(ExprType::Bool)
            }
            "contains?" => {
                expect_arity(name, args, 2, expr.span)?;
                expect_arg_type(&args[0], ExprType::Str, name)?;
                expect_arg_type(&args[1], ExprType::Str, name)?;
                Ok(ExprType::Bool)
            }
            "string-append" => {
                if args.is_empty() {
                    return Err(Error::validate(
                        "function 'string-append' requires at least one argument",
                        Some(expr.span),
                    ));
                }
                for arg in args {
                    expect_arg_type(arg, ExprType::Str, name)?;
                }
                Ok(ExprType::Str)
            }
            other => Err(Error::validate(
                format!("unknown function '{other}'"),
                Some(expr.span),
            )),
        },
    }
}

fn expect_arity(name: &str, args: &[Expr], expected: usize, span: Span) -> Result<()> {
    if args.len() != expected {
        return Err(Error::validate(
            format!(
                "function '{name}' expects {expected} argument(s), got {}",
                args.len()
            ),
            Some(span),
        ));
    }
    Ok(())
}

fn expect_arg_type(arg: &Expr, expected: ExprType, func: &str) -> Result<()> {
    let actual = validate_expr(arg)?;
    if actual != expected {
        let actual_name = match actual {
            ExprType::Bool => "boolean",
            ExprType::Str => "string",
        };
        let expected_name = match expected {
            ExprType::Bool => "boolean",
            ExprType::Str => "string",
        };
        return Err(Error::validate(
            format!(
                "function '{func}': wrong argument type, expected {expected_name}, got {actual_name}"
            ),
            Some(arg.span),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_program;

    fn validate_source(source: &str) -> Result<()> {
        let program = parse_program(source)?;
        validate(&program)
    }

    #[test]
    fn example_is_valid() {
        validate_source(include_str!("../examples/feature-with-review.dfl")).unwrap();
    }

    #[test]
    fn missing_max_is_rejected() {
        let source = r#"
            (dfl 1)
            (process "p"
              (agent a :prompt "x" :writes ("o.md"))
              (until (exists? "o.md") (run a)))
        "#;
        let err = validate_source(source).unwrap_err();
        assert!(err.message.contains(":max"));
    }

    #[test]
    fn unknown_agent_is_rejected() {
        let source = r#"
            (dfl 1)
            (process "p"
              (agent a :prompt "x" :writes ("o.md"))
              (run b))
        "#;
        let err = validate_source(source).unwrap_err();
        assert!(err.message.contains("not declared"));
    }

    #[test]
    fn condition_must_be_bool() {
        let source = r#"
            (dfl 1)
            (process "p"
              (agent a :prompt "x" :writes ("o.md"))
              (if "nope" (run a)))
        "#;
        let err = validate_source(source).unwrap_err();
        assert!(err.message.contains("boolean"));
    }

    #[test]
    fn path_escape_is_rejected() {
        let source = r#"
            (dfl 1)
            (process "p"
              (agent a :prompt "x" :writes ("../evil.txt"))
              (run a))
        "#;
        let err = validate_source(source).unwrap_err();
        assert!(err.message.contains(".."));
    }
}
