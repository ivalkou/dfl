//! Static validation of the DFL AST.

use std::collections::{HashMap, HashSet};

use crate::ast::{
    is_valid_param_name, parse_template, AgentSpec, Expr, ExprKind, ParamSpec, Program, Stmt,
    StmtKind, TemplatePart,
};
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
    for (key, value) in [
        (":name", &program.name),
        (":description", &program.description),
        (":author", &program.author),
    ] {
        if let Some(value) = value {
            if value.trim().is_empty() {
                return Err(Error::validate(
                    format!("dfl {key} must not be empty"),
                    Some(program.span),
                ));
            }
        }
    }
    if let Some(params) = &program.params {
        validate_params(params)?;
        validate_template_placeholders(program, params)?;
    }

    let mut agent_names = HashSet::new();
    let mut agents: HashMap<&str, &AgentSpec> = HashMap::new();
    for agent in &program.agents {
        validate_agent(agent)?;
        if !agent_names.insert(agent.name.as_str()) {
            return Err(Error::validate(
                format!("agent '{}' is declared more than once", agent.name),
                Some(agent.span),
            ));
        }
        agents.insert(agent.name.as_str(), agent);
    }
    for agent in &program.agents {
        check_output_template_declarations(
            &agent.prompt,
            &agents,
            &format!("agent '{}': :prompt", agent.name),
            agent.span,
        )?;
    }

    let mut available = HashSet::new();
    for stmt in &program.body {
        validate_stmt(stmt, &agents, &mut available)?;
    }
    Ok(())
}

fn validate_params(params: &[ParamSpec]) -> Result<()> {
    let mut names = HashSet::new();
    for param in params {
        if !is_valid_param_name(&param.name) {
            return Err(Error::validate(
                format!(
                    "dfl :params: invalid parameter name '{}' (use letters, digits, '_' or '-', not starting with a digit; 'on-fail' is reserved)",
                    param.name
                ),
                Some(param.span),
            ));
        }
        if !names.insert(param.name.as_str()) {
            return Err(Error::validate(
                format!("dfl :params: duplicate parameter '{}'", param.name),
                Some(param.span),
            ));
        }
        if let Some(description) = &param.description {
            if description.trim().is_empty() {
                return Err(Error::validate(
                    format!(
                        "dfl :params: parameter '{}': :description must not be empty",
                        param.name
                    ),
                    Some(param.span),
                ));
            }
        }
    }
    Ok(())
}

fn validate_template_placeholders(program: &Program, params: &[ParamSpec]) -> Result<()> {
    let declared: HashSet<&str> = params.iter().map(|param| param.name.as_str()).collect();
    for agent in &program.agents {
        check_template_placeholders(
            &agent.prompt,
            &declared,
            &format!("agent '{}': :prompt", agent.name),
            agent.span,
        )?;
    }
    for stmt in &program.body {
        check_stmt_placeholders(stmt, &declared)?;
    }
    Ok(())
}

fn check_template_placeholders(
    template: &str,
    declared: &HashSet<&str>,
    what: &str,
    span: Span,
) -> Result<()> {
    for part in parse_template(template) {
        if let TemplatePart::Placeholder(name) = part {
            if !declared.contains(name) {
                return Err(Error::validate(
                    format!("{what}: placeholder {{{{{name}}}}} is not declared in (dfl :params)"),
                    Some(span),
                ));
            }
        }
    }
    Ok(())
}

fn check_stmt_placeholders(stmt: &Stmt, declared: &HashSet<&str>) -> Result<()> {
    match &stmt.kind {
        StmtKind::Run { on_fail, .. } => {
            if let Some(fallback) = on_fail {
                check_stmt_placeholders(fallback, declared)?;
            }
        }
        StmtKind::RunFile {
            params, on_fail, ..
        } => {
            for (key, value) in params {
                check_template_placeholders(
                    value,
                    declared,
                    &format!("run-file: parameter :{key}"),
                    stmt.span,
                )?;
            }
            if let Some(fallback) = on_fail {
                check_stmt_placeholders(fallback, declared)?;
            }
        }
        StmtKind::Log { .. } => {}
        StmtKind::Seq { body } | StmtKind::Parallel { body } => {
            for child in body {
                check_stmt_placeholders(child, declared)?;
            }
        }
        StmtKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            check_stmt_placeholders(then_branch, declared)?;
            if let Some(otherwise) = else_branch {
                check_stmt_placeholders(otherwise, declared)?;
            }
        }
        StmtKind::Until { on_limit, body, .. } => {
            if let Some(limit) = on_limit {
                check_stmt_placeholders(limit, declared)?;
            }
            for child in body {
                check_stmt_placeholders(child, declared)?;
            }
        }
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
        if path.optional {
            return Err(Error::validate(
                format!(
                    "agent '{}': (optional ...) is only allowed in :reads",
                    agent.name
                ),
                Some(agent.span),
            ));
        }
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

fn validate_stmt(
    stmt: &Stmt,
    agents: &HashMap<&str, &AgentSpec>,
    available: &mut HashSet<String>,
) -> Result<()> {
    match &stmt.kind {
        StmtKind::Run { agent, on_fail } => {
            let spec = agents.get(agent.as_str()).ok_or_else(|| {
                Error::validate(
                    format!("run: agent '{agent}' is not declared in this file"),
                    Some(stmt.span),
                )
            })?;
            check_template_outputs(
                &spec.prompt,
                agents,
                available,
                &format!("agent '{}': :prompt", agent),
                spec.span,
            )?;
            if let Some(fallback) = on_fail {
                let mut fallback_available = available.clone();
                validate_stmt(fallback, agents, &mut fallback_available)?;
                let mut success_available = available.clone();
                success_available.insert(agent.clone());
                *available = success_available
                    .into_iter()
                    .filter(|name| fallback_available.contains(name))
                    .collect();
            } else {
                available.insert(agent.clone());
            }
            Ok(())
        }
        StmtKind::RunFile {
            target,
            params,
            on_fail,
        } => {
            validate_dfl_target(target, "run-file", stmt.span)?;
            for key in params.keys() {
                if !is_valid_param_name(key) {
                    return Err(Error::validate(
                        format!("run-file: invalid parameter name '{key}'"),
                        Some(stmt.span),
                    ));
                }
            }
            for (key, value) in params {
                check_template_outputs(
                    value,
                    agents,
                    available,
                    &format!("run-file: parameter :{key}"),
                    stmt.span,
                )?;
            }
            if let Some(fallback) = on_fail {
                let mut fallback_available = available.clone();
                validate_stmt(fallback, agents, &mut fallback_available)?;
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
        StmtKind::Seq { body } => {
            if body.is_empty() {
                return Err(Error::validate(
                    "seq: at least one nested statement is required",
                    Some(stmt.span),
                ));
            }
            for child in body {
                validate_stmt(child, agents, available)?;
            }
            Ok(())
        }
        StmtKind::Parallel { body } => {
            if body.is_empty() {
                return Err(Error::validate(
                    "parallel: at least one nested statement is required",
                    Some(stmt.span),
                ));
            }
            let base = available.clone();
            let mut combined = base.clone();
            for child in body {
                let mut branch = base.clone();
                validate_stmt(child, agents, &mut branch)?;
                combined.extend(branch);
            }
            *available = combined;
            Ok(())
        }
        StmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expect_bool(cond, "if", agents, available)?;
            let mut then_available = available.clone();
            validate_stmt(then_branch, agents, &mut then_available)?;
            if let Some(otherwise) = else_branch {
                let mut else_available = available.clone();
                validate_stmt(otherwise, agents, &mut else_available)?;
                *available = then_available
                    .into_iter()
                    .filter(|name| else_available.contains(name))
                    .collect();
            }
            Ok(())
        }
        StmtKind::Until {
            cond,
            max,
            on_limit,
            body,
        } => {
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
            let mut working = available.clone();
            for child in body {
                validate_stmt(child, agents, &mut working)?;
            }
            expect_bool(cond, "until", agents, &working)?;
            if let Some(limit_stmt) = on_limit {
                let mut limit_available = working.clone();
                validate_stmt(limit_stmt, agents, &mut limit_available)?;
            }
            *available = working;
            Ok(())
        }
    }
}

fn expect_bool(
    expr: &Expr,
    what: &str,
    agents: &HashMap<&str, &AgentSpec>,
    available: &HashSet<String>,
) -> Result<()> {
    let ty = validate_expr(expr, agents, available)?;
    if ty != ExprType::Bool {
        return Err(Error::validate(
            format!("{what}: condition must be a boolean expression"),
            Some(expr.span),
        ));
    }
    Ok(())
}

fn validate_expr(
    expr: &Expr,
    agents: &HashMap<&str, &AgentSpec>,
    available: &HashSet<String>,
) -> Result<ExprType> {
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
        ExprKind::Output(name) => {
            if name.trim().is_empty() {
                return Err(Error::validate(
                    "output: agent name must not be empty",
                    Some(expr.span),
                ));
            }
            if !agents.contains_key(name.as_str()) {
                return Err(Error::validate(
                    format!("output: agent '{name}' is not declared in this file"),
                    Some(expr.span),
                ));
            }
            if !available.contains(name) {
                return Err(Error::validate(
                    format!("output: agent '{name}' has not produced output yet at this point"),
                    Some(expr.span),
                ));
            }
            Ok(ExprType::Str)
        }
        ExprKind::Call { name, args } => match name.as_str() {
            "not" => {
                expect_arity(name, args, 1, expr.span)?;
                expect_arg_type(&args[0], ExprType::Bool, name, agents, available)?;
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
                    expect_arg_type(arg, ExprType::Bool, name, agents, available)?;
                }
                Ok(ExprType::Bool)
            }
            "exists?" => {
                expect_arity(name, args, 1, expr.span)?;
                expect_arg_type(&args[0], ExprType::Str, name, agents, available)?;
                Ok(ExprType::Bool)
            }
            "read-file" => {
                expect_arity(name, args, 1, expr.span)?;
                expect_arg_type(&args[0], ExprType::Str, name, agents, available)?;
                Ok(ExprType::Str)
            }
            "equal?" => {
                expect_arity(name, args, 2, expr.span)?;
                let left = validate_expr(&args[0], agents, available)?;
                let right = validate_expr(&args[1], agents, available)?;
                if left != right {
                    return Err(Error::validate(
                        format!(
                            "function 'equal?': arguments must have the same type, got {} and {}",
                            type_name(left),
                            type_name(right)
                        ),
                        Some(expr.span),
                    ));
                }
                Ok(ExprType::Bool)
            }
            "starts-with?" | "contains?" => {
                expect_arity(name, args, 2, expr.span)?;
                expect_arg_type(&args[0], ExprType::Str, name, agents, available)?;
                expect_arg_type(&args[1], ExprType::Str, name, agents, available)?;
                Ok(ExprType::Bool)
            }
            "concat" => {
                if args.is_empty() {
                    return Err(Error::validate(
                        "function 'concat' requires at least one argument",
                        Some(expr.span),
                    ));
                }
                for arg in args {
                    expect_arg_type(arg, ExprType::Str, name, agents, available)?;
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

fn expect_arg_type(
    arg: &Expr,
    expected: ExprType,
    func: &str,
    agents: &HashMap<&str, &AgentSpec>,
    available: &HashSet<String>,
) -> Result<()> {
    let actual = validate_expr(arg, agents, available)?;
    if actual != expected {
        let actual_name = type_name(actual);
        let expected_name = type_name(expected);
        return Err(Error::validate(
            format!(
                "function '{func}': wrong argument type, expected {expected_name}, got {actual_name}"
            ),
            Some(arg.span),
        ));
    }
    Ok(())
}

fn type_name(ty: ExprType) -> &'static str {
    match ty {
        ExprType::Bool => "boolean",
        ExprType::Str => "string",
    }
}

fn check_output_template_declarations(
    template: &str,
    agents: &HashMap<&str, &AgentSpec>,
    what: &str,
    span: Span,
) -> Result<()> {
    for part in parse_template(template) {
        if let TemplatePart::Output { name, optional } = part {
            if !agents.contains_key(name) {
                return Err(Error::validate(
                    format!(
                        "{what}: placeholder {} references undeclared agent '{name}'",
                        output_placeholder(name, optional)
                    ),
                    Some(span),
                ));
            }
        }
    }
    Ok(())
}

fn check_template_outputs(
    template: &str,
    agents: &HashMap<&str, &AgentSpec>,
    available: &HashSet<String>,
    what: &str,
    span: Span,
) -> Result<()> {
    for part in parse_template(template) {
        if let TemplatePart::Output { name, optional } = part {
            if !agents.contains_key(name) {
                return Err(Error::validate(
                    format!(
                        "{what}: placeholder {} references undeclared agent '{name}'",
                        output_placeholder(name, optional)
                    ),
                    Some(span),
                ));
            }
            if !optional && !available.contains(name) {
                return Err(Error::validate(
                    format!(
                        "{what}: placeholder {} requires output of agent '{name}', which has not run yet",
                        output_placeholder(name, optional)
                    ),
                    Some(span),
                ));
            }
        }
    }
    Ok(())
}

fn output_placeholder(name: &str, optional: bool) -> String {
    if optional {
        format!("{{{{output?:{name}}}}}")
    } else {
        format!("{{{{output:{name}}}}}")
    }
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
    fn equal_requires_same_type_arguments() {
        validate_source(
            r#"
                (dfl 1)
                (if (equal? #t (exists? "x")) (log "x"))
                (if (equal? "a" "b") (log "x"))
            "#,
        )
        .unwrap();

        let err = validate_source("(dfl 1)\n(if (equal? \"a\" #t) (log \"x\"))\n").unwrap_err();
        assert!(err.message.contains("same type"), "{}", err.message);
    }

    #[test]
    fn removed_functions_are_rejected() {
        for call in [
            "(approved? \"a.md\")",
            "(string=? \"a\" \"b\")",
            "(string-contains? \"a\" \"b\")",
            "(string-append \"a\" \"b\")",
        ] {
            let source = format!("(dfl 1)\n(if {call} (log \"x\"))\n");
            let err = validate_source(&source).unwrap_err();
            assert!(
                err.message.contains("unknown function"),
                "{call}: {}",
                err.message
            );
        }
    }

    #[test]
    fn concat_requires_an_argument() {
        let err = validate_source("(dfl 1)\n(if (concat) (log \"x\"))\n").unwrap_err();
        assert!(err.message.contains("concat"), "{}", err.message);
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

    #[test]
    fn agent_outputs_must_be_declared_and_available() {
        validate_source(
            r#"
                (dfl 1)
                (agent a :prompt "a")
                (agent b :prompt "{{output:a}}|{{output?:c}}")
                (agent c :prompt "c")
                (run a)
                (run b)
                (run c)
            "#,
        )
        .unwrap();
        validate_source(
            r#"
                (dfl 1)
                (agent a :prompt "a")
                (agent b :prompt "{{output?:a}}")
                (run b)
                (run a)
            "#,
        )
        .unwrap();

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a :prompt "{{output:b}}")
                (run a)
            "#,
        )
        .unwrap_err();
        assert!(err.message.contains("undeclared agent 'b'"));

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a :prompt "a")
                (agent b :prompt "{{output:a}}")
                (run b)
                (run a)
            "#,
        )
        .unwrap_err();
        assert!(err.message.contains("has not run yet"));

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a :prompt "a")
                (if (starts-with? (output "a") "x") (log "y"))
            "#,
        )
        .unwrap_err();
        assert!(err.message.contains("has not produced output yet"));

        let err = validate_source(
            r#"
                (dfl 1)
                (if (starts-with? (output "missing") "x") (log "y"))
            "#,
        )
        .unwrap_err();
        assert!(err.message.contains("not declared"));
    }

    #[test]
    fn agent_outputs_follow_control_flow() {
        validate_source(
            r#"
                (dfl 1)
                (agent reviewer :prompt "r")
                (agent fixer :prompt "{{output:reviewer}}")
                (until (starts-with? (output "reviewer") "STATUS: approved")
                  :max 3
                  (run reviewer)
                  (if (not (starts-with? (output "reviewer") "STATUS: approved"))
                    (run fixer)))
            "#,
        )
        .unwrap();
        validate_source(
            r#"
                (dfl 1)
                (agent a :prompt "a")
                (agent b :prompt "b")
                (agent c :prompt "{{output:a}}{{output:b}}")
                (if #t (seq (run a) (run b)) (seq (run a) (run b)))
                (run c)
            "#,
        )
        .unwrap();
        validate_source(
            r#"
                (dfl 1)
                (agent a :prompt "a")
                (agent b :prompt "b")
                (agent c :prompt "{{output:a}}{{output:b}}")
                (parallel (run a) (run b))
                (run c)
            "#,
        )
        .unwrap();

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a :prompt "a")
                (agent b :prompt "{{output:a}}")
                (if #t (run a))
                (run b)
            "#,
        )
        .unwrap_err();
        assert!(err.message.contains("has not run yet"));

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a :prompt "a")
                (agent b :prompt "{{output:a}}")
                (parallel (run a) (run b))
            "#,
        )
        .unwrap_err();
        assert!(err.message.contains("has not run yet"));
    }
}
