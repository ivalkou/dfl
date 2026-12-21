//! DFL interpreter: AST traversal, agent execution, and predicate evaluation.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::ast::{AgentSpec, Expr, ExprKind, Process, Program, Stmt, StmtKind};
use crate::error::{Error, Result};
use crate::parser::parse_program;
use crate::sexp::Span;
use crate::validate::{has_parent_component, validate};

pub trait AgentRunner {
    /// In dry-run mode the interpreter does not verify output files.
    fn is_dry_run(&self) -> bool {
        false
    }

    fn run(&mut self, process: &str, agent: &AgentSpec, workspace: &Path) -> Result<()>;

    /// Runs the meta-agent for the `generate` form.
    fn run_meta(&mut self, _target: &str, _prompt: &str, _workspace: &Path) -> Result<()> {
        Err(Error::runtime(
            "meta-agent is not configured: set :meta-agent-command in init.dfl, DFL_META_AGENT_CMD, or --meta-agent-command",
            None,
        ))
    }
}

pub fn select_process<'a>(program: &'a Program, name: Option<&str>) -> Result<&'a Process> {
    match name {
        Some(name) => program
            .processes
            .iter()
            .find(|p| p.name == name)
            .ok_or_else(|| {
                Error::runtime(format!("process '{name}' was not found in the file"), None)
            }),
        None => {
            if program.processes.len() == 1 {
                Ok(&program.processes[0])
            } else {
                let names = program
                    .processes
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(Error::runtime(
                    format!(
                        "the file contains multiple processes ({names}); specify --process <name>"
                    ),
                    None,
                ))
            }
        }
    }
}

pub fn run_process(
    program: &Program,
    process_name: Option<&str>,
    workspace: &Path,
    runner: &mut dyn AgentRunner,
) -> Result<()> {
    validate(program)?;
    let process = select_process(program, process_name)?;
    let process_workspace = match process.workspace.as_deref() {
        Some(rel) => resolve_workspace(
            workspace,
            rel,
            Some(process.span),
            &format!("process '{}'", process.name),
        )?,
        None => workspace.to_path_buf(),
    };
    if !process_workspace.is_dir() {
        return Err(Error::runtime(
            format!(
                "process '{}': working directory '{}' does not exist or is not a directory",
                process.name,
                process_workspace.display()
            ),
            Some(process.span),
        ));
    }
    let mut ctx = ExecCtx {
        process_name: &process.name,
        agents: &process.agents,
        workspace: &process_workspace,
        runner,
    };
    for stmt in &process.body {
        exec_stmt(stmt, &mut ctx)?;
    }
    Ok(())
}

struct ExecCtx<'a> {
    process_name: &'a str,
    agents: &'a [AgentSpec],
    workspace: &'a Path,
    runner: &'a mut dyn AgentRunner,
}

fn exec_body(body: &[Stmt], ctx: &mut ExecCtx<'_>) -> Result<()> {
    for stmt in body {
        exec_stmt(stmt, ctx)?;
    }
    Ok(())
}

fn exec_stmt(stmt: &Stmt, ctx: &mut ExecCtx<'_>) -> Result<()> {
    match &stmt.kind {
        StmtKind::Run { agent } => {
            let spec = ctx
                .agents
                .iter()
                .find(|a| a.name == *agent)
                .cloned()
                .ok_or_else(|| {
                    Error::runtime(
                        format!("agent '{agent}' is not declared in the process"),
                        Some(stmt.span),
                    )
                })?;
            let process_name = ctx.process_name;
            let agent_workspace = match spec.workspace.as_deref() {
                Some(rel) => resolve_workspace(
                    ctx.workspace,
                    rel,
                    Some(stmt.span),
                    &format!("agent '{}'", spec.name),
                )?,
                None => ctx.workspace.to_path_buf(),
            };
            if !agent_workspace.is_dir() {
                return Err(Error::runtime(
                    format!(
                        "agent '{}': working directory '{}' does not exist or is not a directory",
                        spec.name,
                        agent_workspace.display()
                    ),
                    Some(stmt.span),
                ));
            }
            ctx.runner.run(process_name, &spec, &agent_workspace)?;

            if !ctx.runner.is_dry_run() {
                for path in &spec.writes {
                    let full = resolve_in_workspace(&agent_workspace, path, Some(stmt.span))?;
                    if !full.exists() {
                        return Err(Error::runtime(
                            format!(
                                "agent '{}' finished but did not create declared output '{}'",
                                spec.name, path
                            ),
                            Some(stmt.span),
                        ));
                    }
                }
            }
            Ok(())
        }
        StmtKind::Generate { target, prompt } => {
            let full = resolve_in_workspace(ctx.workspace, target, Some(stmt.span))?;
            let workspace = ctx.workspace;
            if !ctx.runner.is_dry_run() {
                if let Some(parent) = full.parent() {
                    fs::create_dir_all(parent).map_err(|err| {
                        Error::runtime(
                            format!("failed to create directory for '{target}': {err}"),
                            Some(stmt.span),
                        )
                    })?;
                }
            }
            ctx.runner.run_meta(target, prompt, workspace)?;
            if !ctx.runner.is_dry_run() {
                if !full.exists() {
                    return Err(Error::runtime(
                        format!("meta-agent finished but did not create file '{target}'"),
                        Some(stmt.span),
                    ));
                }
                let source = fs::read_to_string(&full).map_err(|err| {
                    Error::runtime(format!("failed to read '{target}': {err}"), Some(stmt.span))
                })?;
                let generated = parse_program(&source).map_err(|mut err| {
                    err.message =
                        format!("generated file '{target}' failed to parse: {}", err.message);
                    err
                })?;
                validate(&generated).map_err(|mut err| {
                    err.message = format!(
                        "generated file '{target}' failed validation: {}",
                        err.message
                    );
                    err
                })?;
                println!("[dfl] generated DFL file: {target}");
            }
            Ok(())
        }
        StmtKind::Log { message } => {
            println!("[dfl] {message}");
            Ok(())
        }
        StmtKind::Seq { body } => exec_body(body, ctx),
        // MVP: parallel branches run sequentially. The form semantics and
        // validation are ready for real parallel execution.
        StmtKind::Parallel { body } => exec_body(body, ctx),
        StmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            if eval_bool(cond, ctx.workspace)? {
                exec_stmt(then_branch, ctx)
            } else if let Some(otherwise) = else_branch {
                exec_stmt(otherwise, ctx)
            } else {
                Ok(())
            }
        }
        StmtKind::Until {
            cond,
            max,
            on_limit,
            body,
        } => {
            let max = match max {
                Some(value) => *value,
                None => {
                    return Err(Error::runtime(
                        "until without :max (validator should have rejected this)",
                        Some(stmt.span),
                    ))
                }
            };
            for _ in 1..=max {
                exec_body(body, ctx)?;
                if eval_bool(cond, ctx.workspace)? {
                    return Ok(());
                }
            }
            if let Some(limit_stmt) = on_limit {
                exec_stmt(limit_stmt, ctx)
            } else {
                Err(Error::runtime(
                    format!("until: iteration limit exhausted ({max})"),
                    Some(stmt.span),
                ))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    Bool(bool),
    Str(String),
}

fn eval_bool(expr: &Expr, workspace: &Path) -> Result<bool> {
    match eval_expr(expr, workspace)? {
        Value::Bool(b) => Ok(b),
        Value::Str(_) => Err(Error::runtime(
            "expected boolean expression, got string",
            Some(expr.span),
        )),
    }
}

fn eval_str(expr: &Expr, workspace: &Path) -> Result<String> {
    match eval_expr(expr, workspace)? {
        Value::Str(s) => Ok(s),
        Value::Bool(_) => Err(Error::runtime(
            "expected string, got boolean expression",
            Some(expr.span),
        )),
    }
}

fn eval_expr(expr: &Expr, workspace: &Path) -> Result<Value> {
    match &expr.kind {
        ExprKind::Bool(b) => Ok(Value::Bool(*b)),
        ExprKind::Str(s) => Ok(Value::Str(s.clone())),
        ExprKind::Call { name, args } => match name.as_str() {
            "not" => Ok(Value::Bool(!eval_bool(&args[0], workspace)?)),
            "and" => {
                for arg in args {
                    if !eval_bool(arg, workspace)? {
                        return Ok(Value::Bool(false));
                    }
                }
                Ok(Value::Bool(true))
            }
            "or" => {
                for arg in args {
                    if eval_bool(arg, workspace)? {
                        return Ok(Value::Bool(true));
                    }
                }
                Ok(Value::Bool(false))
            }
            "string-append" => {
                let mut out = String::new();
                for arg in args {
                    out.push_str(&eval_str(arg, workspace)?);
                }
                Ok(Value::Str(out))
            }
            "approved?" => {
                let path = eval_str(&args[0], workspace)?;
                let content = read_artifact(workspace, &path, expr.span)?;
                let approved = content
                    .as_deref()
                    .map(|text| {
                        text.lines().map(str::trim).find(|line| !line.is_empty())
                            == Some("STATUS: approved")
                    })
                    .unwrap_or(false);
                Ok(Value::Bool(approved))
            }
            "exists?" => {
                let path = eval_str(&args[0], workspace)?;
                let full = resolve_in_workspace(workspace, &path, Some(expr.span))?;
                Ok(Value::Bool(full.exists()))
            }
            "contains?" => {
                let path = eval_str(&args[0], workspace)?;
                let needle = eval_str(&args[1], workspace)?;
                let content = read_artifact(workspace, &path, expr.span)?;
                Ok(Value::Bool(
                    content.map(|text| text.contains(&needle)).unwrap_or(false),
                ))
            }
            other => Err(Error::runtime(
                format!("unknown function '{other}'"),
                Some(expr.span),
            )),
        },
    }
}

fn read_artifact(workspace: &Path, path: &str, span: Span) -> Result<Option<String>> {
    let full = resolve_in_workspace(workspace, path, Some(span))?;
    match fs::read_to_string(&full) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(Error::runtime(
            format!("failed to read '{path}': {err}"),
            Some(span),
        )),
    }
}

fn resolve_workspace(base: &Path, rel: &str, span: Option<Span>, what: &str) -> Result<PathBuf> {
    let path = Path::new(rel);
    if path.is_absolute()
        || rel.starts_with('/')
        || rel.starts_with('\\')
        || rel.starts_with('~')
        || has_parent_component(rel)
    {
        return Err(Error::runtime(
            format!("{what}: invalid working directory path '{rel}'"),
            span,
        ));
    }
    Ok(base.join(path))
}

fn resolve_in_workspace(workspace: &Path, rel: &str, span: Option<Span>) -> Result<PathBuf> {
    let path = Path::new(rel);
    if path.is_absolute() || rel.starts_with('/') || rel.starts_with('\\') {
        return Err(Error::runtime(
            format!("path '{rel}' must be relative"),
            span,
        ));
    }
    if has_parent_component(rel) {
        return Err(Error::runtime(
            format!("path '{rel}' must not contain '..'"),
            span,
        ));
    }
    Ok(workspace.join(path))
}

/// A no-op runner convenient for tests and simple embeddings.
pub struct NoopRunner;

impl AgentRunner for NoopRunner {
    fn run(&mut self, _process: &str, _agent: &AgentSpec, _workspace: &Path) -> Result<()> {
        Ok(())
    }
}

/// Simple invocation counter, useful in tests and debugging.
#[derive(Debug, Default)]
pub struct CountingRunner {
    pub counts: HashMap<String, usize>,
}

impl AgentRunner for CountingRunner {
    fn is_dry_run(&self) -> bool {
        true
    }

    fn run(&mut self, _process: &str, agent: &AgentSpec, _workspace: &Path) -> Result<()> {
        *self.counts.entry(agent.name.clone()).or_insert(0) += 1;
        Ok(())
    }
}
