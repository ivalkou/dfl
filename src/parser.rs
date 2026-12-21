//! Преобразование S-выражений в типизированный AST DFL.

use crate::ast::{AgentSpec, Expr, ExprKind, Process, Program, Stmt, StmtKind};
use crate::error::{Error, Result};
use crate::sexp::{self, Sexp, SexpKind, Span};

pub fn parse_program(source: &str) -> Result<Program> {
    let forms = sexp::parse(source)?;
    let first = forms
        .first()
        .ok_or_else(|| Error::parse("пустая программа: ожидалось (dfl 1)", None))?;
    let version_form = match &first.kind {
        SexpKind::List(items) => items,
        _ => {
            return Err(Error::parse(
                "первая форма должна быть (dfl 1)",
                Some(first.span),
            ))
        }
    };
    let head = head_symbol(version_form, "(dfl 1)", first.span)?;
    if head != "dfl" {
        return Err(Error::parse(
            "первая форма должна быть (dfl 1)",
            Some(first.span),
        ));
    }
    if version_form.len() != 2 {
        return Err(Error::parse(
            "форма версии должна быть ровно (dfl 1)",
            Some(first.span),
        ));
    }
    let version = as_int(&version_form[1], "версия dfl")?;
    if version != 1 {
        return Err(Error::parse(
            format!("неподдерживаемая версия DFL: {version}; ожидается (dfl 1)"),
            Some(version_form[1].span),
        ));
    }

    let mut processes = Vec::new();
    for form in &forms[1..] {
        let items = as_list(form, "форма верхнего уровня")?;
        let head = head_symbol(items, "форма верхнего уровня", form.span)?;
        if head != "process" {
            return Err(Error::parse(
                "ожидалась форма (process ...)",
                Some(form.span),
            ));
        }
        processes.push(parse_process(items, form.span)?);
    }

    Ok(Program {
        version: version as u32,
        processes,
        span: first.span,
    })
}

fn parse_process(items: &[Sexp], span: Span) -> Result<Process> {
    if items.len() < 3 {
        return Err(Error::parse(
            "process: нужны имя и хотя бы одна форма",
            Some(span),
        ));
    }
    let name = parse_name(&items[1], "process: имя")?;
    let mut workspace: Option<String> = None;
    let mut i = 2;
    while i < items.len() {
        let kw_sexp = &items[i];
        let Some(kw) = kw_sexp.keyword() else {
            break;
        };
        let value = items.get(i + 1).ok_or_else(|| {
            Error::parse(
                format!("process: ключ :{kw} без значения"),
                Some(kw_sexp.span),
            )
        })?;
        match kw {
            "workspace" => workspace = Some(as_string(value, "process :workspace")?.to_string()),
            other => {
                return Err(Error::parse(
                    format!("process: неизвестный ключ :{other}; доступен :workspace"),
                    Some(kw_sexp.span),
                ))
            }
        }
        i += 2;
    }
    if i >= items.len() {
        return Err(Error::parse(
            "process: нужна хотя бы одна форма (agent или шаг)",
            Some(span),
        ));
    }
    let mut agents = Vec::new();
    let mut body = Vec::new();
    for item in &items[i..] {
        if let Some(kw) = item.keyword() {
            return Err(Error::parse(
                format!("process: ключ :{kw} должен идти до форм"),
                Some(item.span),
            ));
        }
        let inner = as_list(item, "тело process")?;
        let head = head_symbol(inner, "форма процесса", item.span)?;
        if head == "agent" {
            agents.push(parse_agent(inner, item.span)?);
        } else {
            body.push(parse_stmt_items(inner, item.span)?);
        }
    }
    Ok(Process {
        name,
        workspace,
        agents,
        body,
        span,
    })
}

fn parse_agent(items: &[Sexp], span: Span) -> Result<AgentSpec> {
    let name_sexp = items
        .get(1)
        .ok_or_else(|| Error::parse("agent: нужно имя агента", Some(span)))?;
    let name = as_symbol(name_sexp, "agent: имя")?.to_string();
    let mut prompt: Option<String> = None;
    let mut workspace: Option<String> = None;
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    let mut tools = Vec::new();

    let mut i = 2;
    while i < items.len() {
        let kw_sexp = &items[i];
        let kw = kw_sexp.keyword().ok_or_else(|| {
            Error::parse(
                "agent: ожидался ключ :prompt, :workspace, :reads, :writes или :tools",
                Some(kw_sexp.span),
            )
        })?;
        let value = items.get(i + 1).ok_or_else(|| {
            Error::parse(
                format!("agent: ключ :{kw} без значения"),
                Some(kw_sexp.span),
            )
        })?;
        match kw {
            "prompt" => prompt = Some(as_string(value, "agent :prompt")?.to_string()),
            "workspace" => workspace = Some(as_string(value, "agent :workspace")?.to_string()),
            "reads" => reads = parse_string_list(value, "agent :reads")?,
            "writes" => writes = parse_string_list(value, "agent :writes")?,
            "tools" => tools = parse_tool_list(value, "agent :tools")?,
            other => {
                return Err(Error::parse(
                    format!("agent: неизвестный ключ :{other}"),
                    Some(kw_sexp.span),
                ))
            }
        }
        i += 2;
    }

    let prompt =
        prompt.ok_or_else(|| Error::parse("agent: обязателен ключ :prompt", Some(span)))?;

    Ok(AgentSpec {
        name,
        prompt,
        workspace,
        reads,
        writes,
        tools,
        span,
    })
}

fn parse_stmt_node(sexp: &Sexp) -> Result<Stmt> {
    let items = as_list(sexp, "шаг процесса")?;
    parse_stmt_items(items, sexp.span)
}

fn parse_stmt_items(items: &[Sexp], span: Span) -> Result<Stmt> {
    let head = head_symbol(items, "шаг процесса", span)?;
    match head {
        "run" => {
            if items.len() != 2 {
                return Err(Error::parse(
                    "run: ожидается (run <agent>)",
                    Some(span),
                ));
            }
            let agent = as_symbol(&items[1], "run: имя агента")?.to_string();
            Ok(Stmt {
                kind: StmtKind::Run { agent },
                span,
            })
        }
        "generate" => {
            if items.len() != 3 {
                return Err(Error::parse(
                    "generate: ожидается (generate \"path.dfl\" \"промпт\")",
                    Some(span),
                ));
            }
            let target = as_string(&items[1], "generate: путь")?.to_string();
            let prompt = as_string(&items[2], "generate: промпт")?.to_string();
            Ok(Stmt {
                kind: StmtKind::Generate { target, prompt },
                span,
            })
        }
        "log" => {
            if items.len() != 2 {
                return Err(Error::parse(
                    "log: ожидается (log \"сообщение\")",
                    Some(span),
                ));
            }
            let message = as_string(&items[1], "log: сообщение")?.to_string();
            Ok(Stmt {
                kind: StmtKind::Log { message },
                span,
            })
        }
        "seq" | "parallel" => {
            let mut body = Vec::new();
            for item in &items[1..] {
                body.push(parse_stmt_node(item)?);
            }
            let kind = if head == "seq" {
                StmtKind::Seq { body }
            } else {
                StmtKind::Parallel { body }
            };
            Ok(Stmt { kind, span })
        }
        "if" => {
            if items.len() < 3 || items.len() > 4 {
                return Err(Error::parse(
                    "if: ожидается (if <условие> <тогда> [<иначе>])",
                    Some(span),
                ));
            }
            let cond = parse_expr(&items[1])?;
            let then_branch = Box::new(parse_stmt_node(&items[2])?);
            let else_branch = if items.len() == 4 {
                Some(Box::new(parse_stmt_node(&items[3])?))
            } else {
                None
            };
            Ok(Stmt {
                kind: StmtKind::If {
                    cond,
                    then_branch,
                    else_branch,
                },
                span,
            })
        }
        "until" => parse_until(items, span),
        other => Err(Error::parse(
            format!(
                "неизвестная форма '{other}'; ожидалась run, generate, log, seq, parallel, if или until"
            ),
            Some(span),
        )),
    }
}

fn parse_until(items: &[Sexp], span: Span) -> Result<Stmt> {
    if items.len() < 3 {
        return Err(Error::parse(
            "until: ожидается (until <условие> [:max N] [:on-limit <шаг>] <тело>...)",
            Some(span),
        ));
    }
    let cond = parse_expr(&items[1])?;
    let mut max = None;
    let mut on_limit = None;
    let mut i = 2;
    while i < items.len() {
        let kw_sexp = &items[i];
        let kw = match kw_sexp.keyword() {
            Some(kw) => kw,
            None => break,
        };
        i += 1;
        match kw {
            "max" => {
                let value = items.get(i).ok_or_else(|| {
                    Error::parse("until: ключ :max без значения", Some(kw_sexp.span))
                })?;
                let n = as_int(value, "until :max")?;
                if n <= 0 || n > u32::MAX as i64 {
                    return Err(Error::parse(
                        "until :max должно быть положительным целым",
                        Some(value.span),
                    ));
                }
                max = Some(n as u32);
                i += 1;
            }
            "on-limit" => {
                let value = items.get(i).ok_or_else(|| {
                    Error::parse("until: ключ :on-limit без значения", Some(kw_sexp.span))
                })?;
                on_limit = Some(Box::new(parse_stmt_node(value)?));
                i += 1;
            }
            other => {
                return Err(Error::parse(
                    format!("until: неизвестный ключ :{other}"),
                    Some(kw_sexp.span),
                ))
            }
        }
    }
    if i >= items.len() {
        return Err(Error::parse(
            "until: требуется хотя бы один шаг в теле",
            Some(span),
        ));
    }
    let mut body = Vec::new();
    for item in &items[i..] {
        body.push(parse_stmt_node(item)?);
    }
    Ok(Stmt {
        kind: StmtKind::Until {
            cond,
            max,
            on_limit,
            body,
        },
        span,
    })
}

fn parse_expr(sexp: &Sexp) -> Result<Expr> {
    let span = sexp.span;
    match &sexp.kind {
        SexpKind::String(s) => Ok(Expr {
            kind: ExprKind::Str(s.clone()),
            span,
        }),
        SexpKind::Bool(b) => Ok(Expr {
            kind: ExprKind::Bool(*b),
            span,
        }),
        SexpKind::List(items) => {
            if items.is_empty() {
                return Err(Error::parse("пустое выражение ()", Some(span)));
            }
            let name = as_symbol(&items[0], "выражение: имя функции")?.to_string();
            let mut args = Vec::new();
            for item in &items[1..] {
                args.push(parse_expr(item)?);
            }
            Ok(Expr {
                kind: ExprKind::Call { name, args },
                span,
            })
        }
        _ => Err(Error::parse(
            "ожидалось выражение: строка, #t/#f или вызов функции",
            Some(span),
        )),
    }
}

fn parse_name(sexp: &Sexp, what: &str) -> Result<String> {
    match &sexp.kind {
        SexpKind::String(s) | SexpKind::Symbol(s) => Ok(s.clone()),
        _ => Err(Error::parse(
            format!("{what}: ожидалась строка или символ"),
            Some(sexp.span),
        )),
    }
}

fn as_list<'a>(sexp: &'a Sexp, what: &str) -> Result<&'a [Sexp]> {
    match &sexp.kind {
        SexpKind::List(items) => Ok(items),
        _ => Err(Error::parse(
            format!("{what}: ожидался список"),
            Some(sexp.span),
        )),
    }
}

fn as_symbol<'a>(sexp: &'a Sexp, what: &str) -> Result<&'a str> {
    match &sexp.kind {
        SexpKind::Symbol(s) => Ok(s.as_str()),
        _ => Err(Error::parse(
            format!("{what}: ожидался символ"),
            Some(sexp.span),
        )),
    }
}

fn as_string<'a>(sexp: &'a Sexp, what: &str) -> Result<&'a str> {
    match &sexp.kind {
        SexpKind::String(s) => Ok(s.as_str()),
        _ => Err(Error::parse(
            format!("{what}: ожидалась строка"),
            Some(sexp.span),
        )),
    }
}

fn as_int(sexp: &Sexp, what: &str) -> Result<i64> {
    match &sexp.kind {
        SexpKind::Int(n) => Ok(*n),
        _ => Err(Error::parse(
            format!("{what}: ожидалось целое число"),
            Some(sexp.span),
        )),
    }
}

fn head_symbol<'a>(items: &'a [Sexp], what: &str, span: Span) -> Result<&'a str> {
    match items.first() {
        Some(first) => as_symbol(first, what),
        None => Err(Error::parse(format!("{what}: пустая форма"), Some(span))),
    }
}

fn parse_string_list(sexp: &Sexp, what: &str) -> Result<Vec<String>> {
    let items = as_list(sexp, what)?;
    let mut out = Vec::new();
    for item in items {
        out.push(as_string(item, what)?.to_string());
    }
    Ok(out)
}

fn parse_tool_list(sexp: &Sexp, what: &str) -> Result<Vec<String>> {
    let items = as_list(sexp, what)?;
    let mut out = Vec::new();
    for item in items {
        match &item.kind {
            SexpKind::Symbol(s) | SexpKind::String(s) => out.push(s.clone()),
            _ => {
                return Err(Error::parse(
                    format!("{what}: ожидались символы или строки"),
                    Some(item.span),
                ))
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_example_file() {
        let source = include_str!("../examples/feature-with-review.dfl");
        let program = parse_program(source).unwrap();
        assert_eq!(program.version, 1);
        assert_eq!(program.processes.len(), 1);
        let p = &program.processes[0];
        assert_eq!(p.name, "feature-with-review");
        assert_eq!(p.agents.len(), 3);
        assert_eq!(p.body.len(), 2);
    }

    #[test]
    fn rejects_wrong_version() {
        let err = parse_program("(dfl 2)").unwrap_err();
        assert!(err.message.contains("версия"));
    }

    #[test]
    fn empty_program_is_rejected_by_validator() {
        let program = parse_program("(dfl 1)").unwrap();
        assert!(crate::validate::validate(&program).is_err());
    }

    #[test]
    fn parses_until_options() {
        let source = r#"
            (dfl 1)
            (process "p"
              (agent a :prompt "x" :writes ("out.md"))
              (until (exists? "out.md")
                :max 3
                :on-limit (log "limit")
                (run a)))
        "#;
        let program = parse_program(source).unwrap();
        match &program.processes[0].body[0].kind {
            StmtKind::Until {
                max,
                on_limit,
                body,
                ..
            } => {
                assert_eq!(*max, Some(3));
                assert!(on_limit.is_some());
                assert_eq!(body.len(), 1);
            }
            other => panic!("unexpected stmt: {other:?}"),
        }
    }
}
