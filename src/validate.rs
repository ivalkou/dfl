//! Static validation of the DFL AST.

use std::collections::HashSet;

use crate::ast::{AgentSpec, Expr, ExprKind, Program, Stmt, StmtKind};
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
    if program.body.is_empty() {
        return Err(Error::validate(
            "the file must contain at least one statement",
            Some(program.span),
        ));
    }
    if let Some(workspace) = &program.workspace {
        validate_workspace_path(workspace, "dfl :workspace", program.span)?;
    }
    if let Some(log_dir) = &program.log_dir {
        validate_workspace_path(log_dir, "dfl :log-dir", program.span)?;
    }

    let mut agent_names = HashSet::new();
    for agent in &program.agents {
        validate_agent(agent)?;
        if !agent_names.insert(agent.name.as_str()) {
            return Err(Error::validate(
                format!("agent '{}' is declared more than once", agent.name),
                Some(agent.span),
            ));
        }
    }

    for stmt in &program.body {
        validate_stmt(stmt, &agent_names)?;
    }
    Ok(())
}

fn validate_agent(agent: &AgentSpec) -> Result<()> {
    if agent.name.trim().is_empty() {
        return Err(Error::validate(
            "agent name must not be empty",
            Some(agent.span),
        ));
    }
    if agent.prompt.trim().is_empty() {
        return Err(Error::validate(
            format!("agent '{}': :prompt must not be empty", agent.name),
            Some(agent.span),
        ));
    }
    if let Some(system_prompt) = &agent.system_prompt {
        if system_prompt.trim().is_empty() {
            return Err(Error::validate(
                format!("agent '{}': :system-prompt must not be empty", agent.name),
                Some(agent.span),
            ));
        }
    }
    if let Some(instructions) = &agent.instructions {
        if instructions.trim().is_empty() {
            return Err(Error::validate(
                format!("agent '{}': :instructions must not be empty", agent.name),
                Some(agent.span),
            ));
        }
    }
    if let Some(model) = &agent.model {
        model.validate().map_err(|message| {
            Error::validate(
                format!("agent '{}': {message}", agent.name),
                Some(agent.span),
            )
        })?;
    }
    if let Some(workspace) = &agent.workspace {
        validate_workspace_path(
            workspace,
            &format!("agent '{}': :workspace", agent.name),
            agent.span,
        )?;
    }
    for path in &agent.reads {
        validate_agent_path(path.path(), "reads", &agent.name, agent.span)?;
    }
    for path in &agent.writes {
        validate_agent_path(path.path(), "writes", &agent.name, agent.span)?;
    }
    if let Some(tools) = &agent.tools {
        for tool in tools {
            if tool.trim().is_empty() {
                return Err(Error::validate(
                    format!("agent '{}': empty tool name in :tools", agent.name),
                    Some(agent.span),
                ));
            }
            if tool.starts_with('+') || tool.starts_with('-') {
                return Err(Error::validate(
                    format!(
                        "agent '{}': :tools entry '{tool}' uses pi +/- modifiers; list plain tool names/patterns",
                        agent.name
                    ),
                    Some(agent.span),
                ));
            }
        }
    }
    for tool in &agent.exclude_tools {
        if tool.trim().is_empty() {
            return Err(Error::validate(
                format!("agent '{}': empty tool name in :exclude-tools", agent.name),
                Some(agent.span),
            ));
        }
        if tool.starts_with('+') || tool.starts_with('-') {
            return Err(Error::validate(
                format!(
                    "agent '{}': :exclude-tools entry '{tool}' uses pi +/- modifiers; list plain tool names/patterns",
                    agent.name
                ),
                Some(agent.span),
            ));
        }
    }
    if let Some(mcp) = &agent.mcp {
        for server in mcp {
            if server.is_empty()
                || !server
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
            {
                return Err(Error::validate(
                    format!(
                        "agent '{}': invalid MCP server name '{server}' in :mcp",
                        agent.name
                    ),
                    Some(agent.span),
                ));
            }
        }
    }
    if let Some(mcp) = &agent.mcp {
        let mut normalized = Vec::new();
        for server in mcp {
            let name = server.replace('-', "_");
            if normalized.contains(&name) {
                return Err(Error::validate(
                    format!(
                        "agent '{}': duplicate MCP server '{server}' in :mcp",
                        agent.name
                    ),
                    Some(agent.span),
                ));
            }
            normalized.push(name);
        }
        let has_tools = agent.tools.as_ref().is_some_and(|tools| tools.is_empty());
        if !mcp.is_empty() && has_tools {
            return Err(Error::validate(
                format!(
                    "agent '{}': :tools () conflicts with non-empty :mcp",
                    agent.name
                ),
                Some(agent.span),
            ));
        }
        let has_mcp_pattern = agent
            .tools
            .as_ref()
            .is_some_and(|tools| tools.iter().any(|tool| tool.starts_with("mcp__")));
        if mcp.is_empty() && has_mcp_pattern {
            return Err(Error::validate(
                format!(
                    "agent '{}': :mcp () conflicts with mcp__ tool patterns in :tools",
                    agent.name
                ),
                Some(agent.span),
            ));
        }
    }
    if let Some(skills) = &agent.skills {
        for skill in skills {
            validate_workspace_path(
                skill,
                &format!("agent '{}': :skills", agent.name),
                agent.span,
            )?;
        }
    }
    crate::ast::validate_pi_flags(&agent.pi_flags).map_err(|message| {
        Error::validate(
            format!("agent '{}': {message}", agent.name),
            Some(agent.span),
        )
    })?;
    let has_mcp = agent.mcp.as_ref().is_some_and(|mcp| !mcp.is_empty())
        || agent
            .tools
            .as_ref()
            .is_some_and(|tools| tools.iter().any(|tool| tool.starts_with("mcp__")));
    if has_mcp
        && agent
            .pi_flags
            .iter()
            .any(|flag| flag == "--no-extensions" || flag == "-ne")
    {
        return Err(Error::validate(
            format!(
                "agent '{}': MCP cannot be combined with --no-extensions/-ne",
                agent.name
            ),
            Some(agent.span),
        ));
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

fn validate_agent_path(path: &str, field: &str, agent: &str, span: Span) -> Result<()> {
    if path.trim().is_empty() {
        return Err(Error::validate(
            format!("agent '{agent}': empty path in :{field}"),
            Some(span),
        ));
    }
    validate_artifact_path(path, &format!("agent '{agent}': path in :{field}"), span)
}

fn validate_artifact_path(path: &str, what: &str, span: Span) -> Result<()> {
    if path.starts_with('/') || path.starts_with('\\') || path.starts_with('~') {
        return Err(Error::validate(
            format!("{what} '{path}' must be relative"),
            Some(span),
        ));
    }
    if has_parent_component(path) {
        return Err(Error::validate(
            format!("{what} '{path}' must not contain '..'"),
            Some(span),
        ));
    }
    Ok(())
}

fn validate_dfl_target(target: &str, form: &str, span: Span) -> Result<()> {
    if target.trim().is_empty() {
        return Err(Error::validate(
            format!("{form}: path must not be empty"),
            Some(span),
        ));
    }
    if !target.ends_with(".dfl") {
        return Err(Error::validate(
            format!("{form}: path '{target}' must end with .dfl"),
            Some(span),
        ));
    }
    if target.starts_with('/') || target.starts_with('\\') || target.starts_with('~') {
        return Err(Error::validate(
            format!("{form}: path '{target}' must be relative"),
            Some(span),
        ));
    }
    if has_parent_component(target) {
        return Err(Error::validate(
            format!("{form}: path '{target}' must not contain '..'"),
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
                    format!("run: agent '{agent}' is not declared in this file"),
                    Some(stmt.span),
                ));
            }
            Ok(())
        }
        StmtKind::Generate { target, prompt } => {
            validate_dfl_target(target, "generate", stmt.span)?;
            if prompt.trim().is_empty() {
                return Err(Error::validate(
                    "generate: prompt must not be empty",
                    Some(stmt.span),
                ));
            }
            Ok(())
        }
        StmtKind::RunFile { target, .. } => {
            validate_dfl_target(target, "run-file", stmt.span)?;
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
        ExprKind::Artifact(path) => {
            if path.trim().is_empty() {
                return Err(Error::validate(
                    "artifact: path must not be empty",
                    Some(expr.span),
                ));
            }
            validate_artifact_path(path, "artifact: path", expr.span)?;
            Ok(ExprType::Str)
        }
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
            (agent a :prompt "x" :writes ("o.md"))
            (until (exists? "o.md") (run a))
        "#;
        let err = validate_source(source).unwrap_err();
        assert!(err.message.contains(":max"));
    }

    #[test]
    fn unknown_agent_is_rejected() {
        let source = r#"
            (dfl 1)
            (agent a :prompt "x" :writes ("o.md"))
            (run b)
        "#;
        let err = validate_source(source).unwrap_err();
        assert!(err.message.contains("not declared"));
    }

    #[test]
    fn condition_must_be_bool() {
        let source = r#"
            (dfl 1)
            (agent a :prompt "x" :writes ("o.md"))
            (if "nope" (run a))
        "#;
        let err = validate_source(source).unwrap_err();
        assert!(err.message.contains("boolean"));
    }

    #[test]
    fn path_escape_is_rejected() {
        let source = r#"
            (dfl 1)
            (agent a :prompt "x" :writes ("../evil.txt"))
            (run a)
        "#;
        let err = validate_source(source).unwrap_err();
        assert!(err.message.contains(".."));
    }
}
