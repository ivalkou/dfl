//! Статическая валидация AST DFL.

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
            format!(
                "поддерживается только версия DFL 1, получено {}",
                program.version
            ),
            Some(program.span),
        ));
    }
    if program.processes.is_empty() {
        return Err(Error::validate(
            "в файле должен быть хотя бы один процесс (process ...)",
            Some(program.span),
        ));
    }

    let mut process_names = HashSet::new();
    for process in &program.processes {
        if process.name.trim().is_empty() {
            return Err(Error::validate(
                "имя процесса не может быть пустым",
                Some(process.span),
            ));
        }
        if !process_names.insert(process.name.as_str()) {
            return Err(Error::validate(
                format!("процесс '{}' объявлен повторно", process.name),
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
            format!("process '{}': нужен хотя бы один шаг", process.name),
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

    let mut agent_names = HashSet::new();
    for agent in &process.agents {
        validate_agent(process, agent)?;
        if !agent_names.insert(agent.name.as_str()) {
            return Err(Error::validate(
                format!(
                    "process '{}': агент '{}' объявлен повторно",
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
            format!(
                "process '{}': имя агента не может быть пустым",
                process.name
            ),
            Some(agent.span),
        ));
    }
    if agent.prompt.trim().is_empty() {
        return Err(Error::validate(
            format!("агент '{}': :prompt не может быть пустым", agent.name),
            Some(agent.span),
        ));
    }
    if let Some(workspace) = &agent.workspace {
        validate_workspace_path(
            workspace,
            &format!("агент '{}': :workspace", agent.name),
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
                format!("агент '{}': пустое имя инструмента в :tools", agent.name),
                Some(agent.span),
            ));
        }
    }
    Ok(())
}

/// Возвращает true, если в относительном пути есть компонент `..`.
pub(crate) fn has_parent_component(path: &str) -> bool {
    path.split('/')
        .chain(path.split('\\'))
        .any(|part| part == "..")
}

fn validate_workspace_path(path: &str, what: &str, span: Span) -> Result<()> {
    if path.trim().is_empty() {
        return Err(Error::validate(
            format!("{what}: путь не может быть пустым"),
            Some(span),
        ));
    }
    if path.starts_with('/') || path.starts_with('\\') || path.starts_with('~') {
        return Err(Error::validate(
            format!("{what}: путь '{path}' должен быть относительным"),
            Some(span),
        ));
    }
    if has_parent_component(path) {
        return Err(Error::validate(
            format!("{what}: путь '{path}' не должен содержать '..'"),
            Some(span),
        ));
    }
    Ok(())
}

fn validate_artifact_path(path: &str, field: &str, agent: &str, span: Span) -> Result<()> {
    if path.trim().is_empty() {
        return Err(Error::validate(
            format!("агент '{agent}': пустой путь в :{field}"),
            Some(span),
        ));
    }
    if path.starts_with('/') || path.starts_with('\\') {
        return Err(Error::validate(
            format!("агент '{agent}': путь '{path}' в :{field} должен быть относительным"),
            Some(span),
        ));
    }
    if has_parent_component(path) {
        return Err(Error::validate(
            format!("агент '{agent}': путь '{path}' в :{field} не должен содержать '..'"),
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
                    format!("run: агент '{agent}' не объявлен в этом процессе"),
                    Some(stmt.span),
                ));
            }
            Ok(())
        }
        StmtKind::Generate { target, prompt } => {
            if target.trim().is_empty() {
                return Err(Error::validate(
                    "generate: путь не может быть пустым",
                    Some(stmt.span),
                ));
            }
            if !target.ends_with(".dfl") {
                return Err(Error::validate(
                    format!("generate: путь '{target}' должен оканчиваться на .dfl"),
                    Some(stmt.span),
                ));
            }
            if target.starts_with('/') || target.starts_with('\\') {
                return Err(Error::validate(
                    format!("generate: путь '{target}' должен быть относительным"),
                    Some(stmt.span),
                ));
            }
            if has_parent_component(target) {
                return Err(Error::validate(
                    format!("generate: путь '{target}' не должен содержать '..'"),
                    Some(stmt.span),
                ));
            }
            if prompt.trim().is_empty() {
                return Err(Error::validate(
                    "generate: промпт не может быть пустым",
                    Some(stmt.span),
                ));
            }
            Ok(())
        }
        StmtKind::Log { message } => {
            if message.trim().is_empty() {
                return Err(Error::validate(
                    "log: сообщение не может быть пустым",
                    Some(stmt.span),
                ));
            }
            Ok(())
        }
        StmtKind::Seq { body } | StmtKind::Parallel { body } => {
            if body.is_empty() {
                return Err(Error::validate(
                    "seq/parallel: нужен хотя бы один вложенный шаг",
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
                        "until: обязателен ключ :max (защита от бесконечного цикла)",
                        Some(stmt.span),
                    ))
                }
                Some(0) => {
                    return Err(Error::validate(
                        "until: :max должно быть больше нуля",
                        Some(stmt.span),
                    ))
                }
                Some(_) => {}
            }
            if body.is_empty() {
                return Err(Error::validate(
                    "until: нужно хотя бы одно действие в теле цикла",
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
            format!("{what}: условие должно быть логическим выражением"),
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
                        format!("функция '{name}' требует хотя бы один аргумент"),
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
                        "функция 'string-append' требует хотя бы один аргумент",
                        Some(expr.span),
                    ));
                }
                for arg in args {
                    expect_arg_type(arg, ExprType::Str, name)?;
                }
                Ok(ExprType::Str)
            }
            other => Err(Error::validate(
                format!("неизвестная функция '{other}'"),
                Some(expr.span),
            )),
        },
    }
}

fn expect_arity(name: &str, args: &[Expr], expected: usize, span: Span) -> Result<()> {
    if args.len() != expected {
        return Err(Error::validate(
            format!(
                "функция '{name}' ожидает {expected} аргумент(ов), получено {}",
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
            ExprType::Bool => "логическое",
            ExprType::Str => "строка",
        };
        let expected_name = match expected {
            ExprType::Bool => "логическое",
            ExprType::Str => "строка",
        };
        return Err(Error::validate(
            format!(
                "функция '{func}': неверный тип аргумента, ожидалось {expected_name}, получено {actual_name}"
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
        assert!(err.message.contains("не объявлен"));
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
        assert!(err.message.contains("логическим"));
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
