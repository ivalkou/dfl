//! Static validation of the DFL AST.

use std::collections::{HashMap, HashSet};

use crate::ast::{
    is_valid_param_name, is_valid_skill_name, parse_template, skill_name_reference, AgentPath,
    AgentSpec, ChoiceSource, Expr, ExprKind, ForSource, Locator, LocatorKind, ParamSpec, Program,
    Stmt, StmtKind, TemplatePart,
};
use crate::error::{Error, Result};
use crate::sexp::Span;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExprType {
    Bool,
    Str,
}

#[derive(Clone)]
struct ParamScope<'a> {
    names: HashSet<&'a str>,
    open: bool,
}

pub fn validate(program: &Program) -> Result<()> {
    validate_for_adapter(program, false)
}

/// Resolve the workflow's isolation requirement along the current static call chain.
pub fn isolation_requirement(program: &Program, inherited: Option<bool>) -> Result<Option<bool>> {
    if let (Some(parent), Some(child)) = (inherited, program.isolate) {
        if parent != child {
            let (required, caller) = if child { ("#t", "#f") } else { ("#f", "#t") };
            return Err(Error::validate(
                format!(":isolate {required} conflicts with caller's :isolate {caller}"),
                Some(program.span),
            ));
        }
    }
    Ok(inherited.or(program.isolate))
}

pub(crate) fn validate_for_adapter(program: &Program, codex: bool) -> Result<()> {
    validate_with_origins(program, codex, |agent| {
        format!("{}:{}", agent.span.line, agent.span.col)
    })
}

pub(crate) fn validate_with_origins(
    program: &Program,
    codex: bool,
    origin: impl Fn(&AgentSpec) -> String,
) -> Result<()> {
    if program.version != 1 {
        return Err(Error::validate(
            format!(
                "unsupported DFL version: {}; expected (dfl 1)",
                program.version
            ),
            Some(program.span),
        ));
    }
    if program.library {
        if program.isolate.is_some() {
            return Err(Error::validate(
                "dfl :isolate is not allowed in a library",
                Some(program.span),
            ));
        }
        if let Some(step) = program.body.first() {
            return Err(Error::validate(
                "a library cannot contain statements",
                Some(step.span),
            ));
        }
        if program.agents.is_empty() && program.specs.is_empty() {
            return Err(Error::validate(
                "a library must contain at least one agent, spec or include",
                Some(program.span),
            ));
        }
    } else if program.body.is_empty() {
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
    let declared_params = ParamScope {
        names: program
            .params
            .iter()
            .flatten()
            .map(|param| param.name.as_str())
            .collect(),
        open: program.params.is_none(),
    };

    let mut specs = HashSet::new();
    for spec in &program.specs {
        if spec.name.contains('\0') {
            return Err(Error::validate(
                "spec name must not contain NUL",
                Some(spec.span),
            ));
        }
        if !specs.insert(spec.name.as_str()) {
            return Err(Error::validate(
                format!("spec '{}' is declared more than once", spec.name),
                Some(spec.span),
            ));
        }
    }
    let mut agents = HashSet::new();
    for agent in &program.agents {
        validate_agent(agent, codex)?;
        if !agents.insert(agent.name.as_str()) {
            return Err(Error::validate(
                format!("agent '{}' is declared more than once", agent.name),
                Some(agent.span),
            ));
        }
    }
    let mut origins = program
        .agents
        .iter()
        .map(|agent| (agent.name.clone(), origin(agent)))
        .collect();
    for stmt in &program.body {
        check_control_flow(stmt, false, false)?;
        check_declarations(stmt, &mut origins, &specs)?;
    }
    let output_names = origins.into_keys().collect();

    validate_sequence(
        &program.body,
        &agents,
        &output_names,
        &mut HashSet::new(),
        &declared_params,
    )?;
    Ok(())
}

fn validate_output_name(name: &str, form: &str, span: Span) -> Result<()> {
    if name.trim().is_empty() {
        return Err(Error::validate(
            format!("{form}: output name must not be empty"),
            Some(span),
        ));
    }
    if !is_valid_param_name(name) {
        return Err(Error::validate(
            format!(
                "{form}: invalid output name '{name}' (use letters, digits, '_' or '-', not starting with a digit; 'on-fail' is reserved)"
            ),
            Some(span),
        ));
    }
    Ok(())
}

fn insert_output_name(
    name: &str,
    form: &str,
    span: Span,
    output_names: &mut HashMap<String, String>,
) -> Result<()> {
    if let Some(first) =
        output_names.insert(name.to_string(), format!("{}:{}", span.line, span.col))
    {
        return Err(Error::validate(
            format!(
                "{form}: output name '{name}' is already used by an agent, run, gate, shell, run-script, or run-file at {first}"
            ),
            Some(span),
        ));
    }
    validate_output_name(name, form, span)
}

fn check_bindings(paths: &[AgentPath], specs: &HashSet<&str>, span: Span) -> Result<()> {
    let mut bound = HashMap::new();
    for path in paths {
        let Some(name) = &path.spec else { continue };
        let location = Some(path.span.unwrap_or(span));
        if path.path().contains('\0') {
            return Err(Error::validate(
                "contract path must not contain NUL",
                location,
            ));
        }
        if !specs.contains(name.as_str()) {
            return Err(Error::validate(format!("unknown spec '{name}'"), location));
        }
        if let Some(first) = bound.insert(&path.kind, name) {
            if first != name {
                return Err(Error::validate(
                    format!(
                        "conflicting specs '{first}' and '{name}' for path '{}'",
                        path.path()
                    ),
                    location,
                ));
            }
        }
    }
    Ok(())
}

fn check_declarations(
    stmt: &Stmt,
    output_names: &mut HashMap<String, String>,
    specs: &HashSet<&str>,
) -> Result<()> {
    match &stmt.kind {
        StmtKind::Gate {
            name,
            reads,
            writes,
            on_revise,
            on_reject,
            ..
        } => {
            insert_output_name(name, "gate", stmt.span, output_names)?;
            check_bindings(reads, specs, stmt.span)?;
            check_bindings(writes, specs, stmt.span)?;
            for handler in on_revise.iter().chain(on_reject) {
                check_declarations(handler, output_names, specs)?;
            }
        }
        StmtKind::Shell { name, on_fail, .. } => {
            if let Some(name) = name {
                insert_output_name(name, "shell", stmt.span, output_names)?;
            }
            if let Some(fallback) = on_fail {
                check_declarations(fallback, output_names, specs)?;
            }
        }
        StmtKind::RunScript { name, on_fail, .. } => {
            if let Some(name) = name {
                insert_output_name(name, "run-script", stmt.span, output_names)?;
            }
            if let Some(fallback) = on_fail {
                check_declarations(fallback, output_names, specs)?;
            }
        }
        StmtKind::RunFile { name, on_fail, .. } => {
            if let Some(name) = name {
                insert_output_name(name, "run-file", stmt.span, output_names)?;
            }
            if let Some(fallback) = on_fail {
                check_declarations(fallback, output_names, specs)?;
            }
        }
        StmtKind::Validate { path, on_fail } => {
            check_bindings(std::slice::from_ref(path), specs, stmt.span)?;
            if let Some(fallback) = on_fail {
                check_declarations(fallback, output_names, specs)?;
            }
        }
        StmtKind::Run {
            name,
            reads,
            writes,
            on_fail,
            ..
        } => {
            check_bindings(reads, specs, stmt.span)?;
            check_bindings(writes, specs, stmt.span)?;
            if let Some(name) = name {
                insert_output_name(name, "run", stmt.span, output_names)?;
            }
            if let Some(fallback) = on_fail {
                check_declarations(fallback, output_names, specs)?;
            }
        }
        StmtKind::Log { .. } | StmtKind::Fail { .. } | StmtKind::Return { .. } => {}
        StmtKind::Seq { body } | StmtKind::Parallel { body } | StmtKind::ForIn { body, .. } => {
            for child in body {
                check_declarations(child, output_names, specs)?;
            }
        }
        StmtKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            check_declarations(then_branch, output_names, specs)?;
            if let Some(otherwise) = else_branch {
                check_declarations(otherwise, output_names, specs)?;
            }
        }
        StmtKind::Until { on_limit, body, .. } => {
            if let Some(limit) = on_limit {
                check_declarations(limit, output_names, specs)?;
            }
            for child in body {
                check_declarations(child, output_names, specs)?;
            }
        }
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
        StmtKind::Gate {
            instructions,
            on_revise,
            on_reject,
            ..
        } => {
            check_template_placeholders(instructions, declared, "gate: instructions", stmt.span)?;
            for handler in on_revise.iter().chain(on_reject) {
                check_stmt_placeholders(handler, declared)?;
            }
        }
        StmtKind::Validate { on_fail, .. } => {
            if let Some(fallback) = on_fail {
                check_stmt_placeholders(fallback, declared)?;
            }
        }
        StmtKind::Run {
            prompt, on_fail, ..
        } => {
            check_template_placeholders(prompt, declared, "run: prompt", stmt.span)?;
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
        StmtKind::RunScript {
            args, env, on_fail, ..
        } => {
            for (index, value) in args.iter().enumerate() {
                check_template_placeholders(
                    value,
                    declared,
                    &format!("run-script: :args[{index}]"),
                    stmt.span,
                )?;
            }
            for (name, value) in env {
                check_template_placeholders(
                    value,
                    declared,
                    &format!("run-script: env '{name}'"),
                    stmt.span,
                )?;
            }
            if let Some(fallback) = on_fail {
                check_stmt_placeholders(fallback, declared)?;
            }
        }
        StmtKind::Shell {
            command,
            env,
            on_fail,
            ..
        } => {
            check_template_placeholders(command, declared, "shell: command", stmt.span)?;
            for (name, value) in env {
                check_template_placeholders(
                    value,
                    declared,
                    &format!("shell: env '{name}'"),
                    stmt.span,
                )?;
            }
            if let Some(fallback) = on_fail {
                check_stmt_placeholders(fallback, declared)?;
            }
        }
        StmtKind::Log { .. } | StmtKind::Fail { .. } | StmtKind::Return { .. } => {}
        StmtKind::ForIn { name, body, .. } => {
            let mut local = declared.clone();
            local.insert(name);
            for child in body {
                check_stmt_placeholders(child, &local)?;
            }
        }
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

impl AgentSpec {
    pub fn model_owner(&self) -> String {
        match &self.import_origin {
            Some(origin) => format!("{origin}: agent '{}'", self.name),
            None => format!("agent '{}'", self.name),
        }
    }
}

fn validate_agent(agent: &AgentSpec, codex: bool) -> Result<()> {
    if agent.name.trim().is_empty() {
        return Err(Error::validate(
            "agent name must not be empty",
            Some(agent.span),
        ));
    }
    for (key, value) in [
        ("system-prompt", &agent.system_prompt),
        ("instructions", &agent.instructions),
        ("restrictions", &agent.restrictions),
    ] {
        if value.as_ref().is_some_and(|text| text.trim().is_empty()) {
            return Err(Error::validate(
                format!("agent '{}': :{key} must not be empty", agent.name),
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
        let empty_tools = agent.tools.as_ref().is_some_and(|tools| tools.is_empty());
        if !codex && !mcp.is_empty() && empty_tools {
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
        if !codex && mcp.is_empty() && has_mcp_pattern {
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
            if let Some(name) = skill_name_reference(skill) {
                if !is_valid_skill_name(name) {
                    return Err(Error::validate(
                        format!(
                            "agent '{}': :skills: invalid skill name '{name}' (use lowercase letters, digits, and hyphens, up to 64 characters, no leading/trailing or consecutive hyphens)",
                            agent.name
                        ),
                        Some(agent.span),
                    ));
                }
            } else {
                validate_workspace_path(
                    skill,
                    &format!("agent '{}': :skills", agent.name),
                    agent.span,
                )?;
            }
        }
    }
    crate::ast::validate_pi_flags(&agent.pi_flags).map_err(|message| {
        Error::validate(
            format!("agent '{}': {message}", agent.name),
            Some(agent.span),
        )
    })?;
    crate::ast::validate_codex_flags(&agent.codex_flags, false).map_err(|message| {
        Error::validate(
            format!("agent '{}': :codex-flags: {message}", agent.name),
            Some(agent.span),
        )
    })?;
    let has_mcp = agent.mcp.as_ref().is_some_and(|mcp| !mcp.is_empty())
        || agent
            .tools
            .as_ref()
            .is_some_and(|tools| tools.iter().any(|tool| tool.starts_with("mcp__")));
    if !codex
        && has_mcp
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
    path.split(['/', '\\']).any(|part| part == "..")
}

pub(crate) fn validate_workspace_path(path: &str, what: &str, span: Span) -> Result<()> {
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

pub(crate) fn validate_artifact_path(path: &str, what: &str, span: Span) -> Result<()> {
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

fn validate_locator(target: &Locator, form: &str, span: Span, require_dfl: bool) -> Result<()> {
    let path = target.path();
    if path.trim().is_empty() {
        return Err(Error::validate(
            format!("{form}: path must not be empty"),
            Some(span),
        ));
    }
    if path.contains('\0') {
        return Err(Error::validate(
            format!("{form}: path must not contain NUL"),
            Some(span),
        ));
    }
    if path.contains("{{") {
        return Err(Error::validate(
            format!("{form}: path '{path}' must not contain templates"),
            Some(span),
        ));
    }
    if require_dfl && !path.ends_with(".dfl") {
        return Err(Error::validate(
            format!("{form}: path '{path}' must end with .dfl"),
            Some(span),
        ));
    }
    if path.starts_with('/') || path.starts_with('\\') || path.starts_with('~') {
        return Err(Error::validate(
            format!("{form}: path '{path}' must be relative"),
            Some(span),
        ));
    }
    if !matches!(target.kind, LocatorKind::Resource(_)) && has_parent_component(path) {
        return Err(Error::validate(
            format!("{form}: path '{path}' must not contain '..'"),
            Some(span),
        ));
    }
    if path.contains('~') {
        return Err(Error::validate(
            format!("{form}: path '{path}' must not contain '~'"),
            Some(span),
        ));
    }
    Ok(())
}

fn validate_step_env(env: &[(String, String)], form: &str, span: Span) -> Result<()> {
    let mut seen = HashSet::new();
    for (name, _) in env {
        if !is_valid_env_name(name) {
            return Err(Error::validate(
                format!(
                    "{form}: invalid environment variable name '{name}' (use [A-Za-z_][A-Za-z0-9_]*)"
                ),
                Some(span),
            ));
        }
        if name.starts_with("DFL_") {
            return Err(Error::validate(
                format!(
                    "{form}: environment variable '{name}' must not use the reserved DFL_ prefix"
                ),
                Some(span),
            ));
        }
        if !seen.insert(name.as_str()) {
            return Err(Error::validate(
                format!("{form}: duplicate environment variable '{name}'"),
                Some(span),
            ));
        }
    }
    Ok(())
}

fn check_control_flow(stmt: &Stmt, in_parallel: bool, in_handler: bool) -> Result<()> {
    let check = |child: &Stmt| check_control_flow(child, in_parallel, in_handler);
    match &stmt.kind {
        StmtKind::Return { .. } if in_parallel || in_handler => {
            return Err(Error::validate(
                if in_parallel {
                    "parallel: return is not allowed inside parallel"
                } else {
                    "gate: return is not allowed inside a gate handler"
                },
                Some(stmt.span),
            ));
        }
        StmtKind::Gate {
            on_revise,
            on_reject,
            ..
        } => {
            if in_parallel {
                return Err(Error::validate(
                    "parallel: gate is not allowed inside parallel",
                    Some(stmt.span),
                ));
            }
            for handler in on_revise.iter().chain(on_reject) {
                check_control_flow(handler, false, true)?;
            }
        }
        StmtKind::Validate { on_fail, .. }
        | StmtKind::Run { on_fail, .. }
        | StmtKind::RunFile { on_fail, .. }
        | StmtKind::RunScript { on_fail, .. }
        | StmtKind::Shell { on_fail, .. } => {
            if let Some(fallback) = on_fail {
                check(fallback)?;
            }
        }
        StmtKind::Log { .. } | StmtKind::Fail { .. } | StmtKind::Return { .. } => {}
        StmtKind::Seq { body } => body.iter().try_for_each(check)?,
        StmtKind::ForIn { parallel, body, .. } => {
            for child in body {
                check_control_flow(child, in_parallel || *parallel > 1, in_handler)?;
            }
        }
        StmtKind::Parallel { body } => {
            for child in body {
                check_control_flow(child, true, in_handler)?;
            }
        }
        StmtKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            check(then_branch)?;
            if let Some(otherwise) = else_branch {
                check(otherwise)?;
            }
        }
        StmtKind::Until { on_limit, body, .. } => {
            if let Some(limit) = on_limit {
                check(limit)?;
            }
            body.iter().try_for_each(check)?;
        }
    }
    Ok(())
}

fn merge_on_fail_available(
    success: HashSet<String>,
    fallback: &HashSet<String>,
    fallback_terminates: bool,
) -> HashSet<String> {
    if fallback_terminates {
        success
    } else {
        success
            .into_iter()
            .filter(|name| fallback.contains(name))
            .collect()
    }
}

fn expr_template_span(expr: &Expr) -> Option<Span> {
    match &expr.kind {
        ExprKind::Str(text) | ExprKind::Artifact(text) => {
            let has_placeholder = parse_template(text).iter().any(|part| {
                matches!(
                    part,
                    TemplatePart::Placeholder(_) | TemplatePart::Output { .. }
                )
            });
            has_placeholder.then_some(expr.span)
        }
        ExprKind::Call { args, .. } => args.iter().find_map(expr_template_span),
        ExprKind::Bool(_) | ExprKind::Output(_) | ExprKind::Selected(..) | ExprKind::Param(_) => {
            None
        }
    }
}

fn validate_sequence(
    body: &[Stmt],
    agents: &HashSet<&str>,
    outputs: &HashSet<String>,
    available: &mut HashSet<String>,
    declared_params: &ParamScope<'_>,
) -> Result<bool> {
    let mut terminated = false;
    for child in body {
        if terminated {
            validate_stmt(
                child,
                agents,
                outputs,
                &mut available.clone(),
                declared_params,
            )?;
        } else {
            terminated = validate_stmt(child, agents, outputs, available, declared_params)?;
        }
    }
    Ok(terminated)
}

/// Validates one statement and returns true when no path from it completes
/// normally (it always returns or fails, so statements after it are unreachable).
fn validate_stmt(
    stmt: &Stmt,
    agents: &HashSet<&str>,
    outputs: &HashSet<String>,
    available: &mut HashSet<String>,
    declared_params: &ParamScope<'_>,
) -> Result<bool> {
    match &stmt.kind {
        StmtKind::Gate {
            name,
            instructions,
            choices,
            reads,
            writes,
            on_revise,
            on_reject,
        } => {
            if instructions.trim().is_empty() {
                return Err(Error::validate(
                    "gate: instructions must not be empty",
                    Some(stmt.span),
                ));
            }
            let choice_paths: &[AgentPath] = match choices.as_deref() {
                Some(choices) => match &choices.source {
                    ChoiceSource::File(path) => std::slice::from_ref(path),
                    ChoiceSource::Inline(items) => {
                        // The parser reserves an empty list for custom-only gates.
                        if !items.is_empty() {
                            crate::choices::validate(items, choices.multiple).map_err(
                                |message| {
                                    Error::validate(
                                        format!("gate '{name}' :choices: {message}"),
                                        Some(stmt.span),
                                    )
                                },
                            )?;
                        }
                        &[]
                    }
                },
                None => &[],
            };
            for (field, paths) in [
                ("reads", reads.as_slice()),
                ("writes", writes.as_slice()),
                ("choices", choice_paths),
            ] {
                for path in paths {
                    let span = path.span.unwrap_or(stmt.span);
                    if path.optional && field != "reads" {
                        return Err(Error::validate(
                            "gate: (optional ...) is only allowed in :reads",
                            Some(span),
                        ));
                    }
                    let what = format!("gate '{name}': path in :{field}");
                    if path.path().trim().is_empty() || path.path().contains('\0') {
                        return Err(Error::validate(
                            format!("{what} must be nonempty and contain no NUL"),
                            Some(span),
                        ));
                    }
                    validate_artifact_path(path.path(), &what, span)?;
                }
            }
            check_template_outputs(
                instructions,
                outputs,
                available,
                "gate: instructions",
                stmt.span,
            )?;
            // Every decision supplies the gate output. Approval can bypass both handlers.
            available.insert(name.clone());
            for handler in on_revise.iter().chain(on_reject) {
                validate_stmt(
                    handler,
                    agents,
                    outputs,
                    &mut available.clone(),
                    declared_params,
                )?;
            }
            Ok(false)
        }
        StmtKind::Validate { path, on_fail } => {
            if path.optional || path.spec.is_none() || path.path().trim().is_empty() {
                return Err(Error::validate(
                    "validate: expected a required, nonempty path and a spec",
                    Some(stmt.span),
                ));
            }
            validate_artifact_path(path.path(), "validate: path", stmt.span)?;
            if let Some(fallback) = on_fail {
                // The success branch produces no output; fallback outputs are not guaranteed.
                validate_stmt(
                    fallback,
                    agents,
                    outputs,
                    &mut available.clone(),
                    declared_params,
                )?;
            }
            Ok(false)
        }
        StmtKind::Run {
            name,
            agent,
            prompt,
            reads,
            writes,
            on_fail,
            ..
        } => {
            if !agents.contains(agent.as_str()) {
                return Err(Error::validate(
                    format!("run: agent '{agent}' is not declared in this file"),
                    Some(stmt.span),
                ));
            }
            if prompt.trim().is_empty() {
                return Err(Error::validate(
                    "run: prompt must not be empty",
                    Some(stmt.span),
                ));
            }
            for path in reads {
                validate_agent_path(path.path(), "reads", agent, path.span.unwrap_or(stmt.span))?;
            }
            for path in writes {
                if path.optional {
                    return Err(Error::validate(
                        "run: (optional ...) is only allowed in :reads",
                        Some(stmt.span),
                    ));
                }
                validate_agent_path(path.path(), "writes", agent, path.span.unwrap_or(stmt.span))?;
            }
            check_template_outputs(prompt, outputs, available, "run: prompt", stmt.span)?;
            let mut success_available = available.clone();
            success_available.insert(name.as_ref().unwrap_or(agent).clone());
            if let Some(fallback) = on_fail {
                let mut fallback_available = available.clone();
                let fallback_terminates = validate_stmt(
                    fallback,
                    agents,
                    outputs,
                    &mut fallback_available,
                    declared_params,
                )?;
                *available = merge_on_fail_available(
                    success_available,
                    &fallback_available,
                    fallback_terminates,
                );
            } else {
                *available = success_available;
            }
            Ok(false)
        }
        StmtKind::RunFile {
            name,
            target,
            params,
            on_fail,
        } => {
            validate_locator(target, "run-file", stmt.span, true)?;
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
                    outputs,
                    available,
                    &format!("run-file: parameter :{key}"),
                    stmt.span,
                )?;
            }
            let mut success_available = available.clone();
            if let Some(name) = name {
                success_available.insert(name.clone());
            }
            if let Some(fallback) = on_fail {
                let mut fallback_available = available.clone();
                let fallback_terminates = validate_stmt(
                    fallback,
                    agents,
                    outputs,
                    &mut fallback_available,
                    declared_params,
                )?;
                *available = merge_on_fail_available(
                    success_available,
                    &fallback_available,
                    fallback_terminates,
                );
            } else {
                *available = success_available;
            }
            Ok(false)
        }
        StmtKind::RunScript {
            name,
            target,
            interpreter,
            args,
            env,
            timeout,
            on_fail,
        } => {
            validate_locator(target, "run-script", stmt.span, false)?;
            if let Some(interpreter) = interpreter {
                if interpreter.trim().is_empty()
                    || interpreter.chars().any(char::is_whitespace)
                    || interpreter.contains('\0')
                {
                    return Err(Error::validate(
                        "run-script: :interpreter must be a nonempty executable path without whitespace",
                        Some(stmt.span),
                    ));
                }
                if interpreter.contains("{{") {
                    return Err(Error::validate(
                        "run-script: :interpreter must be a literal path without templates",
                        Some(stmt.span),
                    ));
                }
            }
            if let Some(raw) = timeout {
                crate::config::parse_duration(raw).map_err(|message| {
                    Error::validate(format!("run-script: :timeout: {message}"), Some(stmt.span))
                })?;
            }
            validate_step_env(env, "run-script", stmt.span)?;
            for (index, arg) in args.iter().enumerate() {
                check_template_outputs(
                    arg,
                    outputs,
                    available,
                    &format!("run-script: :args[{index}]"),
                    stmt.span,
                )?;
            }
            for (env_name, value) in env {
                check_template_outputs(
                    value,
                    outputs,
                    available,
                    &format!("run-script: env '{env_name}'"),
                    stmt.span,
                )?;
            }
            let mut success_available = available.clone();
            if let Some(name) = name {
                success_available.insert(name.clone());
            }
            if let Some(fallback) = on_fail {
                let mut fallback_available = available.clone();
                let fallback_terminates = validate_stmt(
                    fallback,
                    agents,
                    outputs,
                    &mut fallback_available,
                    declared_params,
                )?;
                *available = merge_on_fail_available(
                    success_available,
                    &fallback_available,
                    fallback_terminates,
                );
            } else {
                *available = success_available;
            }
            Ok(false)
        }
        StmtKind::Shell {
            name,
            command,
            timeout,
            env,
            on_fail,
        } => {
            if command.trim().is_empty() {
                return Err(Error::validate(
                    "shell: command must not be empty",
                    Some(stmt.span),
                ));
            }
            if let Some(raw) = timeout {
                crate::config::parse_duration(raw).map_err(|message| {
                    Error::validate(format!("shell: :timeout: {message}"), Some(stmt.span))
                })?;
            }
            validate_step_env(env, "shell", stmt.span)?;
            check_template_outputs(command, outputs, available, "shell: command", stmt.span)?;
            for (env_name, value) in env {
                check_template_outputs(
                    value,
                    outputs,
                    available,
                    &format!("shell: env '{env_name}'"),
                    stmt.span,
                )?;
            }
            let mut success_available = available.clone();
            if let Some(name) = name {
                success_available.insert(name.clone());
            }
            if let Some(fallback) = on_fail {
                let mut fallback_available = available.clone();
                let fallback_terminates = validate_stmt(
                    fallback,
                    agents,
                    outputs,
                    &mut fallback_available,
                    declared_params,
                )?;
                *available = merge_on_fail_available(
                    success_available,
                    &fallback_available,
                    fallback_terminates,
                );
            } else {
                *available = success_available;
            }
            Ok(false)
        }
        StmtKind::Log { message } => {
            if message.trim().is_empty() {
                return Err(Error::validate(
                    "log: message must not be empty",
                    Some(stmt.span),
                ));
            }
            Ok(false)
        }
        StmtKind::Fail { message } => {
            if message.trim().is_empty() {
                return Err(Error::validate(
                    "fail: message must not be empty",
                    Some(stmt.span),
                ));
            }
            Ok(true)
        }
        StmtKind::Return { value } => {
            if let Some(expr) = value {
                if let Some(span) = expr_template_span(expr) {
                    return Err(Error::validate(
                        "return: templates are not expanded in return; use (output \"name\") instead",
                        Some(span),
                    ));
                }
                let ty = validate_expr(expr, agents, outputs, available, declared_params)?;
                if ty != ExprType::Str {
                    return Err(Error::validate(
                        format!(
                            "return: value must be a string expression, got {}",
                            type_name(ty)
                        ),
                        Some(expr.span),
                    ));
                }
            }
            Ok(true)
        }
        StmtKind::Seq { body } => {
            if body.is_empty() {
                return Err(Error::validate(
                    "seq: at least one nested statement is required",
                    Some(stmt.span),
                ));
            }
            validate_sequence(body, agents, outputs, available, declared_params)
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
            let mut any_terminates = false;
            for child in body {
                let mut branch = base.clone();
                if validate_stmt(child, agents, outputs, &mut branch, declared_params)? {
                    any_terminates = true;
                } else {
                    combined.extend(branch);
                }
            }
            *available = if any_terminates { base } else { combined };
            Ok(any_terminates)
        }
        StmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expect_bool(cond, "if", agents, outputs, available, declared_params)?;
            let before = available.clone();
            let mut then_available = before.clone();
            let then_terminates = validate_stmt(
                then_branch,
                agents,
                outputs,
                &mut then_available,
                declared_params,
            )?;
            if let Some(otherwise) = else_branch {
                let mut else_available = before.clone();
                let else_terminates = validate_stmt(
                    otherwise,
                    agents,
                    outputs,
                    &mut else_available,
                    declared_params,
                )?;
                *available = match (then_terminates, else_terminates) {
                    (true, true) => then_available
                        .into_iter()
                        .filter(|name| else_available.contains(name))
                        .collect(),
                    (true, false) => else_available,
                    (false, true) => then_available,
                    (false, false) => then_available
                        .into_iter()
                        .filter(|name| else_available.contains(name))
                        .collect(),
                };
                Ok(then_terminates && else_terminates)
            } else {
                *available = if then_terminates {
                    before
                } else {
                    then_available
                        .into_iter()
                        .filter(|name| before.contains(name))
                        .collect()
                };
                Ok(false)
            }
        }
        StmtKind::ForIn {
            name,
            source,
            parallel,
            body,
        } => {
            if !is_valid_param_name(name) {
                return Err(Error::validate(
                    format!("for-in: invalid variable name '{name}'"),
                    Some(stmt.span),
                ));
            }
            if *parallel == 0 || body.is_empty() {
                return Err(Error::validate(
                    "for-in: expected a positive :parallel and a nonempty body",
                    Some(stmt.span),
                ));
            }
            let mut local = declared_params.clone();
            if !local.names.insert(name) {
                return Err(Error::validate(
                    format!("for-in: '{name}' shadows a parameter or outer loop variable"),
                    Some(stmt.span),
                ));
            }
            // Evaluate the source outside the binding. Only a nonempty literal
            // guarantees that the body runs and its outputs reach the next step.
            let runs = match source {
                ForSource::Literal(values) => !values.is_empty(),
                ForSource::Expr(expr) => {
                    if validate_expr(expr, agents, outputs, available, declared_params)?
                        != ExprType::Str
                    {
                        return Err(Error::validate(
                            "for-in: source must be a list of strings or a string expression",
                            Some(expr.span),
                        ));
                    }
                    false
                }
            };
            if runs {
                validate_sequence(body, agents, outputs, available, &local)
            } else {
                validate_sequence(body, agents, outputs, &mut available.clone(), &local)?;
                Ok(false)
            }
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
            let body_terminates =
                validate_sequence(body, agents, outputs, &mut working, declared_params)?;
            expect_bool(cond, "until", agents, outputs, &working, declared_params)?;
            if let Some(limit_stmt) = on_limit {
                let mut limit_available = working.clone();
                let _ = validate_stmt(
                    limit_stmt,
                    agents,
                    outputs,
                    &mut limit_available,
                    declared_params,
                )?;
            }
            *available = working;
            Ok(body_terminates)
        }
    }
}

fn expect_bool(
    expr: &Expr,
    what: &str,
    agents: &HashSet<&str>,
    outputs: &HashSet<String>,
    available: &HashSet<String>,
    declared_params: &ParamScope<'_>,
) -> Result<()> {
    let ty = validate_expr(expr, agents, outputs, available, declared_params)?;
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
    agents: &HashSet<&str>,
    outputs: &HashSet<String>,
    available: &HashSet<String>,
    declared_params: &ParamScope<'_>,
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
        ExprKind::Output(name) | ExprKind::Selected(name, _) => {
            let (form, ty) = if let ExprKind::Selected(_, id) = &expr.kind {
                if id.trim().is_empty() {
                    return Err(Error::validate(
                        "selected?: ID must not be empty",
                        Some(expr.span),
                    ));
                }
                ("selected?", ExprType::Bool)
            } else {
                ("output", ExprType::Str)
            };
            if name.trim().is_empty() {
                return Err(Error::validate(
                    format!("{form}: output name must not be empty"),
                    Some(expr.span),
                ));
            }
            if !outputs.contains(name.as_str()) {
                return Err(Error::validate(
                    format!("{form}: '{name}' is not declared in this file"),
                    Some(expr.span),
                ));
            }
            if matches!(&expr.kind, ExprKind::Output(_)) && !available.contains(name) {
                return Err(Error::validate(
                    format!("{form}: '{name}' has not produced output yet at this point"),
                    Some(expr.span),
                ));
            }
            Ok(ty)
        }
        ExprKind::Param(name) => {
            if name.trim().is_empty() {
                return Err(Error::validate(
                    "param: parameter name must not be empty",
                    Some(expr.span),
                ));
            }
            if !is_valid_param_name(name) {
                return Err(Error::validate(
                    format!(
                        "param: invalid parameter name '{name}' (use letters, digits, '_' or '-', not starting with a digit; 'on-fail' is reserved)"
                    ),
                    Some(expr.span),
                ));
            }
            if !declared_params.open && !declared_params.names.contains(name.as_str()) {
                return Err(Error::validate(
                    format!("param: parameter '{name}' is not declared in (dfl :params)"),
                    Some(expr.span),
                ));
            }
            Ok(ExprType::Str)
        }
        ExprKind::Call { name, args } => match name.as_str() {
            "not" => {
                expect_arity(name, args, 1, expr.span)?;
                expect_arg_type(
                    &args[0],
                    ExprType::Bool,
                    name,
                    agents,
                    outputs,
                    available,
                    declared_params,
                )?;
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
                    expect_arg_type(
                        arg,
                        ExprType::Bool,
                        name,
                        agents,
                        outputs,
                        available,
                        declared_params,
                    )?;
                }
                Ok(ExprType::Bool)
            }
            "exists?" => {
                expect_arity(name, args, 1, expr.span)?;
                expect_arg_type(
                    &args[0],
                    ExprType::Str,
                    name,
                    agents,
                    outputs,
                    available,
                    declared_params,
                )?;
                Ok(ExprType::Bool)
            }
            "read-file" => {
                expect_arity(name, args, 1, expr.span)?;
                expect_arg_type(
                    &args[0],
                    ExprType::Str,
                    name,
                    agents,
                    outputs,
                    available,
                    declared_params,
                )?;
                Ok(ExprType::Str)
            }
            "equal?" => {
                expect_arity(name, args, 2, expr.span)?;
                let left = validate_expr(&args[0], agents, outputs, available, declared_params)?;
                let right = validate_expr(&args[1], agents, outputs, available, declared_params)?;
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
                expect_arg_type(
                    &args[0],
                    ExprType::Str,
                    name,
                    agents,
                    outputs,
                    available,
                    declared_params,
                )?;
                expect_arg_type(
                    &args[1],
                    ExprType::Str,
                    name,
                    agents,
                    outputs,
                    available,
                    declared_params,
                )?;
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
                    expect_arg_type(
                        arg,
                        ExprType::Str,
                        name,
                        agents,
                        outputs,
                        available,
                        declared_params,
                    )?;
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
    agents: &HashSet<&str>,
    outputs: &HashSet<String>,
    available: &HashSet<String>,
    declared_params: &ParamScope<'_>,
) -> Result<()> {
    let actual = validate_expr(arg, agents, outputs, available, declared_params)?;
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

fn check_template_outputs(
    template: &str,
    outputs: &HashSet<String>,
    available: &HashSet<String>,
    what: &str,
    span: Span,
) -> Result<()> {
    for part in parse_template(template) {
        if let TemplatePart::Output { name, optional } = part {
            if !outputs.contains(name) {
                return Err(Error::validate(
                    format!(
                        "{what}: placeholder {} references undeclared output '{name}'",
                        output_placeholder(name, optional)
                    ),
                    Some(span),
                ));
            }
            if !optional && !available.contains(name) {
                return Err(Error::validate(
                    format!(
                        "{what}: placeholder {} requires output '{name}', but its producer has not run yet",
                        output_placeholder(name, optional)
                    ),
                    Some(span),
                ));
            }
        }
    }
    Ok(())
}

fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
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

    #[test]
    fn library_ast_cannot_set_isolate() {
        let mut library = parse_program("(dfl 1 :type library) (agent a)").unwrap();
        library.isolate = Some(false);
        assert!(validate(&library)
            .unwrap_err()
            .to_string()
            .contains(":isolate"));
    }

    #[test]
    fn contracts_are_checked_even_in_unreached_statements() {
        let prefix = r#"(dfl 1 :params ()) (agent a)
            (spec a :title "T" :format markdown :sections ((section "One")))
            (spec b :title "U" :format markdown :sections ((section "Two")))"#;
        let workflow = format!(
            r#"{prefix}
            (run a "Rewrite" :retries 2
              :reads ((optional (file "p" :spec a)) "p" (file "p" :spec a) (artifact "p" :spec b))
              :writes ((file "p" :spec b)))
            (validate b "p" :on-fail (fail "Invalid"))"#
        );
        let program = crate::check_source(&workflow).unwrap();
        let StmtKind::Run {
            reads,
            writes,
            retries,
            ..
        } = &program.body[0].kind
        else {
            panic!()
        };
        assert_eq!(*retries, 2);
        assert!(reads[0].optional);
        assert_eq!(reads[0].spec.as_deref(), Some("a"));
        assert_eq!(writes[0].spec.as_deref(), Some("b"));
        for stmt in [
            r#"(run a "x" :reads ((optional (file "p" :spec unknown))))"#,
            r#"(run a "x" :reads ((file "p" :spec a) (optional (file "p" :spec b))))"#,
            r#"(run a "x" :writes ((artifact "p" :spec a) (artifact "p" :spec b)))"#,
            r#"(run a "x" :writes ((file "../doc" :spec a)))"#,
            r#"(validate unknown "p" :on-fail (return))"#,
            r#"(validate a (artifact "/p"))"#,
            r#"(validate a "p" :on-fail (run a "{{unknown}}"))"#,
            r#"(validate a "p" :on-fail (run a a "x"))"#,
            r#"(parallel (validate a "p" :on-fail (return)))"#,
        ] {
            let err = crate::check_source(&format!("{prefix}\n(if #f {stmt})")).unwrap_err();
            assert_eq!(err.span.unwrap().line, 4, "{stmt}: {err}");
        }
    }

    #[test]
    fn codex_flags_are_checked_for_both_adapters() {
        for codex in [false, true] {
            let check = |flags: &str| {
                let source = format!(r#"(dfl 1) (agent a :codex-flags {flags}) (run a "x")"#);
                crate::check_source_for_adapter(&source, codex)
            };
            check("()").unwrap();
            check(r#"("--subagents")"#).unwrap();
            let program = check(r#"("--strict-config" "--no-subagents")"#).unwrap();
            assert_eq!(
                program.agents[0].codex_flags,
                ["--strict-config", "--no-subagents"]
            );
            for flags in [
                r#""--subagents""#,
                "(subagents)",
                "() :codex-flags ()",
                r#"("--yolo")"#,
                r#"("--offline")"#,
                r#"("--subagents=true")"#,
                r#"("--subagents" "--no-subagents")"#,
                r#"("--subagents" "--strict-config" "--subagents")"#,
            ] {
                assert!(check(flags).is_err(), "{flags}");
            }
        }
    }

    #[test]
    fn codex_ignores_only_pi_option_conflicts() {
        for options in [
            r#":tools () :mcp ("docs")"#,
            r#":tools ("mcp__docs__*") :mcp ()"#,
            r#":mcp ("docs") :pi-flags ("--no-extensions")"#,
            r#":tools ("mcp__docs__*") :pi-flags ("-ne")"#,
        ] {
            let source = format!(r#"(dfl 1) (agent a {options}) (run a "x")"#);
            crate::check_source_for_adapter(&source, true).unwrap();
            assert!(crate::check_source(&source).is_err(), "{options}");
        }
        for options in [
            r#":tools ("")"#,
            r#":exclude-tools ("")"#,
            r#":mcp ("bad name")"#,
            r#":pi-flags ("--no-tools")"#,
        ] {
            let source = format!(r#"(dfl 1) (agent a {options}) (run a "x")"#);
            assert!(
                crate::check_source_for_adapter(&source, true).is_err(),
                "{options}"
            );
        }
    }

    fn validate_source(source: &str) -> Result<()> {
        let program = parse_program(source)?;
        validate(&program)
    }

    #[test]
    fn for_in_scopes_bindings_to_nested_bodies() {
        for header in ["(dfl 1)", "(dfl 1 :params ())"] {
            let body = r#"
                (for-in group ("[\"A\"]")
                  (for-in task (param "group") :parallel 1
                    (run-file "child.dfl" :group "{{group}}" :task "{{task}}")
                    (gate review "Check {{task}}")
                    (return (param "task"))))
                (for-in group () (log "done"))"#;
            validate_source(&format!("{header}{body}")).unwrap();
        }
        for source in [
            r#"(dfl 1) (for-in on-fail () (return))"#,
            r#"(dfl 1) (for-in x () (for-in x () (return)))"#,
            r#"(dfl 1 :params ((x))) (for-in x () (return))"#,
            r#"(dfl 1 :params ()) (for-in x (param "x") (return))"#,
            r#"(dfl 1 :params ()) (for-in x () (return)) (return (param "x"))"#,
            r#"(dfl 1 :params ()) (for-in x () (return)) (shell "{{x}}")"#,
        ] {
            assert!(validate_source(source).is_err(), "{source}");
        }
    }

    #[test]
    fn for_in_checks_sources_and_guaranteed_outputs() {
        validate_source(
            r#"(dfl 1) (agent a)
            (for-in task ("A" "B") (run draft a "{{task}}") (shell "{{output:draft}}"))
            (for-in next (output "draft") (run result a "{{next}}"))
            (shell "{{output?:result}}") (return (output "draft"))"#,
        )
        .unwrap();
        for source in ["()", "(read-file (artifact \"tasks.json\"))"] {
            let err = validate_source(&format!(
                r#"(dfl 1) (for-in task {source} (shell result "run")) (return (output "result"))"#
            ))
            .unwrap_err();
            assert!(err.message.contains("has not produced output"), "{err}");
        }
        for form in [
            r#"(for-in x (exists? "tasks") (return))"#,
            r#"(for-in x (output "later") (shell later "run"))"#,
            r#"(for-in x () (run unknown "task"))"#,
            r#"(for-in x () (shell dup "run")) (shell dup "again")"#,
        ] {
            assert!(
                validate_source(&format!("(dfl 1) {form}")).is_err(),
                "{form}"
            );
        }
    }

    #[test]
    fn parallel_for_in_restricts_control_flow_not_sequence_within_an_iteration() {
        validate_source(
            r#"(dfl 1) (for-in x ("a" "b") :parallel 2
                (shell first "{{x}}") (shell "{{output:first}}"))"#,
        )
        .unwrap();
        for form in [
            r#"(for-in x () :parallel 2 (return))"#,
            r#"(for-in x () :parallel 2 (for-in y () (gate g "x")))"#,
            r#"(parallel (for-in x () :parallel 1 (return)))"#,
        ] {
            let err = validate_source(&format!("(dfl 1) {form}")).unwrap_err();
            assert!(err.message.contains("not allowed inside parallel"), "{err}");
        }
    }

    #[test]
    fn minimal_v1_workflow_is_valid() {
        validate_source("(dfl 1)\n(log \"ok\")\n").unwrap();
        let err = validate_source("(dfl 2)\n(log \"ok\")\n").unwrap_err();
        assert!(err.message.contains("(dfl 1)"), "{err}");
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
            (agent a)
            (until (exists? "o.md") (run a "x" :writes ("o.md")))
        "#;
        let err = validate_source(source).unwrap_err();
        assert!(err.message.contains(":max"));
    }

    #[test]
    fn unknown_agent_is_rejected() {
        let source = r#"
            (dfl 1)
            (agent a)
            (run b "x")
        "#;
        let err = validate_source(source).unwrap_err();
        assert!(err.message.contains("not declared"));
    }

    #[test]
    fn condition_must_be_bool() {
        let source = r#"
            (dfl 1)
            (agent a)
            (if "nope" (run a "x" :writes ("o.md")))
        "#;
        let err = validate_source(source).unwrap_err();
        assert!(err.message.contains("boolean"));
    }

    #[test]
    fn parent_components_require_exact_matches_between_mixed_separators() {
        for path in [r"dir/..\file", r"dir\../file"] {
            assert!(has_parent_component(path), "{path}");
        }
        for path in [r"dir/..hidden\file", r"dir\name../file", r"dir/a..b\file"] {
            assert!(!has_parent_component(path), "{path}");
        }
    }

    #[test]
    fn path_escape_is_rejected() {
        let source = r#"
            (dfl 1)
            (agent a)
            (run a "x" :writes ("../evil.txt"))
        "#;
        let err = validate_source(source).unwrap_err();
        assert!(err.message.contains(".."));
    }

    #[test]
    fn named_runs_publish_only_their_own_outputs() {
        validate_source(
            r#"
            (dfl 1 :params ((topic)))
            (agent a)
            (parallel (run left a "{{topic}}") (run right a "second"))
            (run a "{{output:left}} {{output:right}}")
            (run a "revise {{output:a}}")
            (return (concat (output "a") (output "left") (output "right")))
        "#,
        )
        .unwrap();
        for (body, expected) in [
            (
                r#"(run left a "x") (return (output "a"))"#,
                "has not produced output",
            ),
            (
                r#"(parallel (run left a "x") (run right a "{{output:left}}"))"#,
                "has not run yet",
            ),
            (
                r#"(run left a "x" :on-fail (log "skip")) (run a "{{output:left}}")"#,
                "has not run yet",
            ),
            (
                r#"(run left a "x" :on-fail (run a "{{missing}}"))"#,
                "not declared in (dfl :params)",
            ),
            (r#"(run left a "  ")"#, "prompt must not be empty"),
            (
                r#"(run left a "x" :reads ((optional (artifact "../bad"))))"#,
                "..",
            ),
        ] {
            let err = validate_source(&format!("(dfl 1 :params ()) (agent a) {body}")).unwrap_err();
            assert!(err.message.contains(expected), "{body}: {err}");
        }
    }

    #[test]
    fn explicit_run_names_share_the_output_namespace() {
        for other in [
            "(agent result)",
            r#"(run result a "again")"#,
            r#"(shell result "echo x")"#,
            r#"(run-file result "child.dfl")"#,
        ] {
            let err = validate_source(&format!(r#"(dfl 1) (agent a) (run result a "x") {other}"#))
                .unwrap_err();
            assert!(err.message.contains("already used"), "{other}: {err}");
        }
        let err = validate_source(r#"(dfl 1) (agent a) (run on-fail a "x")"#).unwrap_err();
        assert!(err.message.contains("invalid output name"));
    }

    #[test]
    fn agent_outputs_must_be_declared_and_available() {
        validate_source(
            r#"
                (dfl 1)
                (agent a)
                (agent b)
                (agent c)
                (run a "a")
                (run b "{{output:a}}|{{output?:c}}")
                (run c "c")
            "#,
        )
        .unwrap();
        validate_source(
            r#"
                (dfl 1)
                (agent a)
                (agent b)
                (run b "{{output?:a}}")
                (run a "a")
            "#,
        )
        .unwrap();

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a)
                (run a "{{output:b}}")
            "#,
        )
        .unwrap_err();
        assert!(err.message.contains("undeclared output 'b'"));

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a)
                (agent b)
                (run b "{{output:a}}")
                (run a "a")
            "#,
        )
        .unwrap_err();
        assert!(err.message.contains("has not run yet"));

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a)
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
                (agent reviewer)
                (agent fixer)
                (until (starts-with? (output "reviewer") "STATUS: approved")
                  :max 3
                  (run reviewer "r")
                  (if (not (starts-with? (output "reviewer") "STATUS: approved"))
                    (run fixer "{{output:reviewer}}")))
            "#,
        )
        .unwrap();
        validate_source(
            r#"
                (dfl 1)
                (agent a)
                (agent b)
                (agent c)
                (if #t (seq (run a "a") (run b "b")) (seq (run a "a") (run b "b")))
                (run c "{{output:a}}{{output:b}}")
            "#,
        )
        .unwrap();
        validate_source(
            r#"
                (dfl 1)
                (agent a)
                (agent b)
                (agent c)
                (parallel (run a "a") (run b "b"))
                (run c "{{output:a}}{{output:b}}")
            "#,
        )
        .unwrap();

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a)
                (agent b)
                (if #t (run a "a"))
                (run b "{{output:a}}")
            "#,
        )
        .unwrap_err();
        assert!(err.message.contains("has not run yet"));

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a)
                (agent b)
                (parallel (run a "a") (run b "{{output:a}}"))
            "#,
        )
        .unwrap_err();
        assert!(err.message.contains("has not run yet"));
    }

    #[test]
    fn shell_statements_validate_and_expose_named_outputs() {
        validate_source(
            r#"
                (dfl 1 :params ((who)))
                (shell greet "printf 'hi %s' \"$WHO\"" :env (("WHO" "{{who}}")) :timeout "5s")
                (shell "printf '%s' \"{{output:greet}}\" > copy.txt")
                (if (equal? (output "greet") "hi")
                  (log "yes")
                  (log "no"))
                (shell with_fallback "false" :on-fail (log "caught"))
                (log "{{output?:with_fallback}}")
            "#,
        )
        .unwrap();
        validate_source(
            r#"
                (dfl 1)
                (agent reader)
                (run reader "read {{output?:later}}")
                (shell later "printf later")
                (if (equal? (output "later") "later") (log "yes"))
            "#,
        )
        .unwrap();

        let err = validate_source(
            r#"
                (dfl 1)
                (shell checks "printf x" :on-fail (log "fallback"))
                (shell "printf '%s' \"{{output:checks}}\"")
            "#,
        )
        .unwrap_err();
        assert!(err.message.contains("has not run yet"), "{}", err.message);

        let err = validate_source(
            r#"
                (dfl 1)
                (shell "printf x")
                (if (equal? (output "missing") "x") (log "y"))
            "#,
        )
        .unwrap_err();
        assert!(err.message.contains("not declared"), "{}", err.message);
    }

    #[test]
    fn shell_rejects_invalid_arguments_names_and_templates() {
        let invalid_sources = [
            r#"(dfl 1)
               (shell "   ")"#,
            r#"(dfl 1)
               (shell "echo" :timeout "bad")"#,
            r#"(dfl 1)
               (shell "echo" :env (("1BAD" "x")))"#,
            r#"(dfl 1)
               (shell "echo" :env (("DFL_X" "x")))"#,
            r#"(dfl 1)
               (shell "echo" :env (("A" "1") ("A" "2")))"#,
            r#"(dfl 1)
               (shell on-fail "echo")"#,
        ];
        for source in invalid_sources {
            assert!(
                validate_source(source).is_err(),
                "invalid source accepted: {source}"
            );
        }
        let err = validate_source(
            r#"
                (dfl 1 :params ())
                (shell "echo {{undeclared}}")
            "#,
        )
        .unwrap_err();
        assert!(
            err.message.contains("is not declared in (dfl :params)"),
            "{}",
            err.message
        );

        let err = validate_source(
            r#"
                (dfl 1 :params ())
                (shell "echo" :env (("A" "{{undeclared}}")))
            "#,
        )
        .unwrap_err();
        assert!(
            err.message.contains("is not declared in (dfl :params)"),
            "{}",
            err.message
        );

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a)
                (shell a "echo")
            "#,
        )
        .unwrap_err();
        assert!(err.message.contains("already used"), "{}", err.message);

        let err = validate_source(
            r#"
                (dfl 1)
                (shell same "echo 1")
                (shell same "echo 2")
            "#,
        )
        .unwrap_err();
        assert!(err.message.contains("already used"), "{}", err.message);

        let err = validate_source(
            r#"
                (dfl 1)
                (shell "echo {{output:missing}}")
            "#,
        )
        .unwrap_err();
        assert!(
            err.message.contains("undeclared output 'missing'"),
            "{}",
            err.message
        );
    }
    #[test]
    fn return_statements_validate_and_type_check() {
        validate_source(
            r#"
                (dfl 1)
                (agent a)
                (run-file result "child.dfl")
                (if (exists? "x") (return))
                (if (exists? "x")
                    (return (concat (output "result") "!"))
                    (return "literal"))
            "#,
        )
        .unwrap();

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a)
                (run a "a")
                (return (exists? "x"))
            "#,
        )
        .unwrap_err();
        assert!(
            err.message.contains("must be a string expression"),
            "{}",
            err.message
        );

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a)
                (run a "a")
                (return "{{output:a}}")
            "#,
        )
        .unwrap_err();
        assert!(
            err.message.contains("templates are not expanded"),
            "{}",
            err.message
        );

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a)
                (run a "a")
                (return (output "a"))
                (return (output "a"))
            "#,
        );
        // Output availability is checked before the return terminates the program.
        assert!(err.is_ok());

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a)
                (return (output "a"))
            "#,
        )
        .unwrap_err();
        assert!(
            err.message.contains("has not produced output yet"),
            "{}",
            err.message
        );
    }

    #[test]
    fn return_rejects_templates_nested_in_expressions() {
        for expr in [
            r#"(concat "{{prompt}}" "!")"#,
            r#"(read-file "{{path}}")"#,
            r#"(concat "ok" (concat "{{output:a}}"))"#,
            r#"(artifact "reports/{{topic}}.md")"#,
            r#"(artifact "reports/{{output:a}}.md")"#,
            r#"(artifact "reports/{{output?:a}}.md")"#,
            r#"(read-file (artifact "{{topic}}"))"#,
            r#"(concat "ok" (artifact "{{output:a}}"))"#,
            r#"(concat "ok" (read-file (artifact "{{output?:a}}")))"#,
        ] {
            let source = format!(
                r#"
                    (dfl 1)
                    (agent a)
                    (run a "a")
                    (return {expr})
                "#
            );
            let err = validate_source(&source).unwrap_err();
            assert!(
                err.message.contains("templates are not expanded"),
                "{expr}: {}",
                err.message
            );
        }
    }

    #[test]
    fn top_level_termination_matches_seq_unreachable_rules() {
        validate_source(
            r#"
                (dfl 1)
                (return "done")
                (agent a)
                (run a "a")
            "#,
        )
        .unwrap();
        let err = validate_source(
            r#"
                (dfl 1)
                (return "done")
                (agent a)
                (run a "a")
                (return (output "a"))
            "#,
        )
        .unwrap_err();
        assert!(
            err.message.contains("has not produced output yet"),
            "{}",
            err.message
        );
    }

    #[test]
    fn return_termination_affects_output_availability() {
        validate_source(
            r#"
                (dfl 1)
                (agent a)
                (agent b)
                (if (exists? "x")
                    (seq (run a "a") (return (output "a")))
                    (run b "b"))
                (if (equal? (output "b") "x") (log "yes"))
            "#,
        )
        .unwrap();
        validate_source(
            r#"
                (dfl 1)
                (agent a)
                (agent b)
                (if (exists? "x")
                    (run b "b")
                    (seq (run a "a") (return (output "a"))))
                (if (equal? (output "b") "x") (log "yes"))
            "#,
        )
        .unwrap();

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a)
                (if (exists? "x") (run a "a"))
                (return (output "a"))
            "#,
        )
        .unwrap_err();
        assert!(
            err.message.contains("has not produced output yet"),
            "{}",
            err.message
        );
    }

    #[test]
    fn validates_choice_lists_paths_and_selection_predicates() {
        validate_source(
            r#"(dfl 1)
            (gate g "x" :choices ((a "A" :recommended #t) (b "B" :recommended #t)) :multiple #t)
            (if (selected? "g" "a") (log "A"))
            (gate h "x" :custom #t)
            (gate i "x" :choices (artifact "not-created-yet.json"))"#,
        )
        .unwrap();
        for source in [
            r#"((a "A") (a "B"))"#,
            r#"((bad.id "A"))"#,
            r#"((a " "))"#,
            r#"((a "A" " "))"#,
            r#"((a "A" :recommended #t) (b "B" :recommended #t))"#,
            r#""../p""#,
            r#"" ""#,
            r#"(artifact "/p")"#,
        ] {
            assert!(
                validate_source(&format!(r#"(dfl 1) (gate g "x" :choices {source})"#)).is_err(),
                "{source}"
            );
        }
        for form in [
            r#"(if (selected? "missing" "a") (log "x"))"#,
            r#"(if (selected? "g" "") (log "x"))"#,
            r#"(if (selected? "g" " ") (log "x"))"#,
            r#"(return (selected? "g" "a"))"#,
        ] {
            assert!(
                validate_source(&format!(
                    r#"(dfl 1) (gate g "x" :choices ((a "A"))) {form}"#
                ))
                .is_err(),
                "{form}"
            );
        }
    }

    #[test]
    fn conditional_gate_allows_selection_but_not_required_output() {
        let source = r#"(dfl 1)
            (if (exists? "ask") (gate checks "Choose checks." :choices ((unit "Unit"))))"#;
        validate_source(&format!(
            r#"{source} (if (selected? "checks" "unit") (log "Unit"))"#
        ))
        .unwrap();

        let err = validate_source(&format!(r#"{source} (return (output "checks"))"#)).unwrap_err();
        assert!(err.message.contains("has not produced output yet"));
    }

    #[test]
    fn gate_outputs_and_contracts_are_scoped_to_the_decision() {
        validate_source(
            r#"(dfl 1 :params ((topic))) (agent a)
            (spec input :title "T" :format markdown :sections ((section "One")))
            (spec result :title "U" :format markdown :sections ((section "Two")))
            (run draft a "draft")
            (gate review "Check {{topic}}: {{output:draft}}"
              :reads ((file "p" :spec input)) :writes ((file "p" :spec result))
              :on-revise (seq (run fix a "{{output:review}}") (validate result "p"))
              :on-reject (run-file "cleanup.dfl" "{{output:review}}"))
            (run a "{{output:review}} {{output?:fix}}")"#,
        )
        .unwrap();
    }

    #[test]
    fn invalid_gates_and_escaping_handlers_are_rejected() {
        for form in [
            r#"(gate a "x")"#,
            r#"(gate on-fail "x")"#,
            r#"(gate g "x") (gate g "y")"#,
            r#"(gate g "x" :on-revise (shell g "x"))"#,
            r#"(gate g "x" :on-reject (run g a "x"))"#,
            r#"(gate g " ")"#,
            r#"(gate g "{{output:g}}")"#,
            r#"(gate g "{{unknown}}")"#,
            r#"(gate g "x" :on-reject (run a "{{unknown}}"))"#,
            r#"(gate g "x" :reads ((file "p" :spec unknown)))"#,
            r#"(gate g "x" :reads ("../p"))"#,
            r#"(gate g "x" :writes ((artifact "/p")))"#,
            r#"(gate g "x" :on-revise (run fix a "x")) (run a "{{output:fix}}")"#,
            r#"(gate g "x" :on-revise (return))"#,
            r#"(gate g "x" :on-reject (seq (run-file "child.dfl" :on-fail (return))))"#,
            r#"(parallel (gate g "x"))"#,
            r#"(parallel (if #t (run a "x" :on-fail (gate g "x"))))"#,
        ] {
            let source = format!("(dfl 1 :params ()) (agent a) {form}");
            assert!(validate_source(&source).is_err(), "{form}");
        }
    }

    #[test]
    fn return_is_forbidden_inside_parallel() {
        for source in [
            r#"
                (dfl 1)
                (parallel (return "x"))
            "#,
            r#"
                (dfl 1)
                (parallel (if (exists? "x") (return "x")))
            "#,
            r#"
                (dfl 1)
                (parallel (shell "echo" :on-fail (return "x")))
            "#,
        ] {
            let err = validate_source(source).unwrap_err();
            assert!(
                err.message
                    .contains("return is not allowed inside parallel"),
                "{}",
                err.message
            );
        }
    }

    #[test]
    fn run_file_output_names_share_the_namespace() {
        validate_source(
            r#"
                (dfl 1)
                (run-file result "child.dfl")
                (agent b)
                (run b "{{output:result}}")
            "#,
        )
        .unwrap();

        for source in [
            r#"
                (dfl 1)
                (agent a)
                (run-file a "child.dfl")
            "#,
            r#"
                (dfl 1)
                (shell same "echo")
                (run-file same "child.dfl")
            "#,
            r#"
                (dfl 1)
                (run-file same "a.dfl")
                (run-file same "b.dfl")
            "#,
            r#"
                (dfl 1)
                (run-file on-fail "child.dfl")
            "#,
            r#"
                (dfl 1)
                (run-file "bad.name" "child.dfl")
            "#,
        ] {
            assert!(
                validate_source(source).is_err(),
                "invalid source accepted: {source}"
            );
        }
    }

    #[test]
    fn named_run_file_output_available_after_on_fail() {
        // Fallback that always returns ends the program on failure; success
        // path still provides the named output.
        validate_source(
            r#"
                (dfl 1)
                (agent c)
                (run-file result "child.dfl" :on-fail (return "fallback"))
                (run c "{{output:result}}")
            "#,
        )
        .unwrap();
        let err = validate_source(
            r#"
                (dfl 1)
                (agent c)
                (run-file result "child.dfl" :on-fail (log "caught"))
                (run c "c")
                (if (equal? (output "result") "x") (log "yes"))
            "#,
        )
        .unwrap_err();
        assert!(
            err.message.contains("has not produced output yet"),
            "{}",
            err.message
        );
    }

    #[test]
    fn param_expression_validates_names_and_declarations() {
        validate_source(
            r#"
                (dfl 1)
                (if (equal? (param "mode") "x") (log "ok"))
            "#,
        )
        .unwrap();
        validate_source(
            r#"
                (dfl 1 :params ((mode)))
                (if (equal? (param "mode") "x") (log "ok"))
                (return (concat "mode=" (param "mode")))
            "#,
        )
        .unwrap();

        let cases = [
            (
                r#"(dfl 1 :params ((mode)))
                   (if (equal? (param "other") "x") (log "ok"))"#,
                "not declared in (dfl :params)",
            ),
            (
                r#"(dfl 1 :params ())
                   (if (equal? (param "mode") "x") (log "ok"))"#,
                "not declared in (dfl :params)",
            ),
            (
                r#"(dfl 1 :params ((mode)))
                   (if (param "mode") (log "x"))"#,
                "condition must be a boolean expression",
            ),
            (
                r#"(dfl 1 :params ((mode)))
                   (if (equal? (param "mode") #t) (log "x"))"#,
                "same type",
            ),
            (
                r#"(dfl 1)
                   (if (equal? (param "") "x") (log "x"))"#,
                "parameter name must not be empty",
            ),
            (
                r#"(dfl 1)
                   (if (equal? (param "1bad") "x") (log "x"))"#,
                "invalid parameter name",
            ),
            (
                r#"(dfl 1)
                   (if (equal? (param "on-fail") "x") (log "x"))"#,
                "invalid parameter name",
            ),
        ];
        for (source, expected) in cases {
            let err = validate_source(source).unwrap_err();
            assert!(
                err.message.contains(expected),
                "source: {source}\nexpected: {expected}\ngot: {}",
                err.message
            );
        }
    }

    #[test]
    fn fail_validates_nonempty_and_termination_flow() {
        validate_source("(dfl 1)\n(fail \"stop\")\n").unwrap();
        validate_source("(dfl 1)\n(parallel (fail \"stop\"))\n").unwrap();
        validate_source("(dfl 1 :params ())\n(fail \"{{undeclared}}\")\n").unwrap();
        validate_source(
            r#"
                (dfl 1)
                (agent a)
                (if (exists? "x") (fail "blocked") (run a "a"))
                (if (equal? (output "a") "ok") (log "ok"))
            "#,
        )
        .unwrap();

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a)
                (if (exists? "x") (seq (run a "a") (fail "blocked")))
                (if (equal? (output "a") "ok") (log "ok"))
            "#,
        )
        .unwrap_err();
        assert!(
            err.message.contains("has not produced output yet"),
            "{}",
            err.message
        );

        let err = validate_source(
            r#"
                (dfl 1)
                (agent a)
                (fail "stop")
                (return (output "a"))
            "#,
        )
        .unwrap_err();
        assert!(
            err.message.contains("has not produced output yet"),
            "{}",
            err.message
        );

        for source in ["(dfl 1)\n(fail \"\")\n", "(dfl 1)\n(fail \"   \")\n"] {
            let err = validate_source(source).unwrap_err();
            assert!(
                err.message.contains("fail: message must not be empty"),
                "{}",
                err.message
            );
        }
    }

    #[test]
    fn parallel_fail_prevents_continuation() {
        let err = validate_source(
            r#"
                (dfl 1)
                (agent a)
                (parallel (fail "stop") (run a "a"))
                (return (output "a"))
            "#,
        )
        .unwrap_err();
        assert!(
            err.message.contains("has not produced output yet"),
            "{}",
            err.message
        );

        validate_source(
            r#"
                (dfl 1)
                (agent a)
                (if (exists? "x")
                    (parallel (fail "stop") (run a "a"))
                    (run a "a"))
                (if (equal? (output "a") "ok") (log "ok"))
            "#,
        )
        .unwrap();
    }
    #[test]
    fn run_script_validates_locators_options_and_templates() {
        validate_source(
            r#"
                (dfl 1 :params ((mode)))
                (run-script result "tool.sh" :interpreter "/bin/sh"
                    :args ("--mode" "{{mode}}" "literal")
                    :env (("MODE" "{{mode}}") ("FIXED" "1"))
                    :timeout "5s")
                (run-script (artifact "scripts/run.sh") :args ())
            "#,
        )
        .unwrap();
        for source in [
            r#"(dfl 1) (run-script "")"#,
            r#"(dfl 1) (run-script "/absolute.sh")"#,
            r#"(dfl 1) (run-script "../outside.sh")"#,
            r#"(dfl 1) (run-script "{{mode}}")"#,
            r#"(dfl 1) (run-script "x.sh" :interpreter "")"#,
            r#"(dfl 1) (run-script "x.sh" :interpreter "sh -c")"#,
            r#"(dfl 1) (run-script "x.sh" :interpreter "{{sh}}")"#,
            r#"(dfl 1) (run-script "x.sh" :timeout "bad")"#,
            r#"(dfl 1) (run-script "x.sh" :env (("1BAD" "x")))"#,
            r#"(dfl 1) (run-script "x.sh" :env (("DFL_X" "x")))"#,
            r#"(dfl 1) (run-script "x.sh" :env (("A" "1") ("A" "2")))"#,
            r#"(dfl 1) (run-script on-fail "x.sh")"#,
            r#"(dfl 1 :params ()) (run-script "x.sh" :args ("{{missing}}"))"#,
            r#"(dfl 1 :params ()) (run-script "x.sh" :env (("A" "{{missing}}")))"#,
            r#"(dfl 1) (run-script "x.sh" :args ("{{output:later}}")) (shell later "echo")"#,
            r#"(dfl 1) (parallel (run-script "x.sh" :on-fail (return "x")))"#,
            r#"(dfl 1) (run-script same "a.sh") (shell same "echo")"#,
            r#"(dfl 1) (run-file "child.txt")"#,
            r#"(dfl 1) (run-file "../child.dfl")"#,
            r#"(dfl 1) (run-file (artifact "child.txt"))"#,
            r#"(dfl 1) (run-file "/tmp/child.dfl")"#,
            r#"(dfl 1) (run-file "{{child}}.dfl")"#,
            r#"(dfl 1) (bash "echo old")"#,
        ] {
            assert!(
                crate::check_source(source).is_err(),
                "source accepted: {source}"
            );
        }
    }
}
