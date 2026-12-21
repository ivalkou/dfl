//! Converts S-expressions into a typed DFL AST.

use crate::ast::{AgentSpec, Expr, ExprKind, Process, Program, Stmt, StmtKind};
use crate::error::{Error, Result};
use crate::sexp::{self, Sexp, SexpKind, Span};

pub fn parse_program(source: &str) -> Result<Program> {
    let forms = sexp::parse(source)?;
    let first = forms
        .first()
        .ok_or_else(|| Error::parse("empty program: expected (dfl 1)", None))?;
    let version_form = match &first.kind {
        SexpKind::List(items) => items,
        _ => return Err(Error::parse("first form must be (dfl 1)", Some(first.span))),
    };
    let head = head_symbol(version_form, "(dfl 1)", first.span)?;
    if head != "dfl" {
        return Err(Error::parse("first form must be (dfl 1)", Some(first.span)));
    }
    if version_form.len() < 2 {
        return Err(Error::parse(
            "version form must be (dfl 1)",
            Some(first.span),
        ));
    }
    let version = as_int(&version_form[1], "dfl version")?;
    if version != 1 {
        return Err(Error::parse(
            format!("unsupported DFL version: {version}; expected (dfl 1)"),
            Some(version_form[1].span),
        ));
    }
    let mut log_dir: Option<String> = None;
    let mut i = 2;
    while i < version_form.len() {
        let kw_sexp = &version_form[i];
        let kw = kw_sexp.keyword().ok_or_else(|| {
            Error::parse(
                "dfl: expected a keyword option after the version",
                Some(kw_sexp.span),
            )
        })?;
        let value = version_form.get(i + 1).ok_or_else(|| {
            Error::parse(format!("dfl: key :{kw} has no value"), Some(kw_sexp.span))
        })?;
        match kw {
            "log-dir" => log_dir = Some(as_string(value, "dfl :log-dir")?.to_string()),
            other => {
                return Err(Error::parse(
                    format!("dfl: unknown key :{other}; only :log-dir is supported"),
                    Some(kw_sexp.span),
                ))
            }
        }
        i += 2;
    }

    let mut processes = Vec::new();
    for form in &forms[1..] {
        let items = as_list(form, "top-level form")?;
        let head = head_symbol(items, "top-level form", form.span)?;
        if head != "process" {
            return Err(Error::parse(
                "expected a (process ...) form",
                Some(form.span),
            ));
        }
        processes.push(parse_process(items, form.span)?);
    }

    Ok(Program {
        version: version as u32,
        log_dir,
        processes,
        span: first.span,
    })
}

fn parse_process(items: &[Sexp], span: Span) -> Result<Process> {
    if items.len() < 3 {
        return Err(Error::parse(
            "process: name and at least one form are required",
            Some(span),
        ));
    }
    let name = parse_name(&items[1], "process: name")?;
    let mut workspace: Option<String> = None;
    let mut log_dir: Option<String> = None;
    let mut i = 2;
    while i < items.len() {
        let kw_sexp = &items[i];
        let Some(kw) = kw_sexp.keyword() else {
            break;
        };
        let value = items.get(i + 1).ok_or_else(|| {
            Error::parse(
                format!("process: key :{kw} has no value"),
                Some(kw_sexp.span),
            )
        })?;
        match kw {
            "workspace" => workspace = Some(as_string(value, "process :workspace")?.to_string()),
            "log-dir" => log_dir = Some(as_string(value, "process :log-dir")?.to_string()),
            other => {
                return Err(Error::parse(
                    format!(
                        "process: unknown key :{other}; only :workspace and :log-dir are supported"
                    ),
                    Some(kw_sexp.span),
                ))
            }
        }
        i += 2;
    }
    if i >= items.len() {
        return Err(Error::parse(
            "process: at least one form (agent or statement) is required",
            Some(span),
        ));
    }
    let mut agents = Vec::new();
    let mut body = Vec::new();
    for item in &items[i..] {
        if let Some(kw) = item.keyword() {
            return Err(Error::parse(
                format!("process: key :{kw} must come before forms"),
                Some(item.span),
            ));
        }
        let inner = as_list(item, "process body")?;
        let head = head_symbol(inner, "process form", item.span)?;
        if head == "agent" {
            agents.push(parse_agent(inner, item.span)?);
        } else {
            body.push(parse_stmt_items(inner, item.span)?);
        }
    }
    Ok(Process {
        name,
        workspace,
        log_dir,
        agents,
        body,
        span,
    })
}

fn parse_agent(items: &[Sexp], span: Span) -> Result<AgentSpec> {
    let name_sexp = items
        .get(1)
        .ok_or_else(|| Error::parse("agent: name is required", Some(span)))?;
    let name = as_symbol(name_sexp, "agent: name")?.to_string();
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
                "agent: expected key :prompt, :workspace, :reads, :writes, or :tools",
                Some(kw_sexp.span),
            )
        })?;
        let value = items.get(i + 1).ok_or_else(|| {
            Error::parse(format!("agent: key :{kw} has no value"), Some(kw_sexp.span))
        })?;
        match kw {
            "prompt" => prompt = Some(as_string(value, "agent :prompt")?.to_string()),
            "workspace" => workspace = Some(as_string(value, "agent :workspace")?.to_string()),
            "reads" => reads = parse_string_list(value, "agent :reads")?,
            "writes" => writes = parse_string_list(value, "agent :writes")?,
            "tools" => tools = parse_tool_list(value, "agent :tools")?,
            other => {
                return Err(Error::parse(
                    format!("agent: unknown key :{other}"),
                    Some(kw_sexp.span),
                ))
            }
        }
        i += 2;
    }

    let prompt = prompt.ok_or_else(|| Error::parse("agent: :prompt is required", Some(span)))?;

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
    let items = as_list(sexp, "process statement")?;
    parse_stmt_items(items, sexp.span)
}

fn parse_stmt_items(items: &[Sexp], span: Span) -> Result<Stmt> {
    let head = head_symbol(items, "process statement", span)?;
    match head {
        "run" => {
            if items.len() != 2 {
                return Err(Error::parse("run: expected (run <agent>)", Some(span)));
            }
            let agent = as_symbol(&items[1], "run: agent name")?.to_string();
            Ok(Stmt {
                kind: StmtKind::Run { agent },
                span,
            })
        }
        "generate" => {
            if items.len() != 3 {
                return Err(Error::parse(
                    "generate: expected (generate \"path.dfl\" \"prompt\")",
                    Some(span),
                ));
            }
            let target = as_string(&items[1], "generate: path")?.to_string();
            let prompt = as_string(&items[2], "generate: prompt")?.to_string();
            Ok(Stmt {
                kind: StmtKind::Generate { target, prompt },
                span,
            })
        }
        "log" => {
            if items.len() != 2 {
                return Err(Error::parse("log: expected (log \"message\")", Some(span)));
            }
            let message = as_string(&items[1], "log: message")?.to_string();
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
                    "if: expected (if <condition> <then> [<else>])",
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
                "unknown form '{other}'; expected run, generate, log, seq, parallel, if, or until"
            ),
            Some(span),
        )),
    }
}

fn parse_until(items: &[Sexp], span: Span) -> Result<Stmt> {
    if items.len() < 3 {
        return Err(Error::parse(
            "until: expected (until <condition> [:max N] [:on-limit <statement>] <body>...)",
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
                    Error::parse("until: key :max has no value", Some(kw_sexp.span))
                })?;
                let n = as_int(value, "until :max")?;
                if n <= 0 || n > u32::MAX as i64 {
                    return Err(Error::parse(
                        "until :max must be a positive integer",
                        Some(value.span),
                    ));
                }
                max = Some(n as u32);
                i += 1;
            }
            "on-limit" => {
                let value = items.get(i).ok_or_else(|| {
                    Error::parse("until: key :on-limit has no value", Some(kw_sexp.span))
                })?;
                on_limit = Some(Box::new(parse_stmt_node(value)?));
                i += 1;
            }
            other => {
                return Err(Error::parse(
                    format!("until: unknown key :{other}"),
                    Some(kw_sexp.span),
                ))
            }
        }
    }
    if i >= items.len() {
        return Err(Error::parse(
            "until: at least one statement is required in the body",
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
                return Err(Error::parse("empty expression ()", Some(span)));
            }
            let name = as_symbol(&items[0], "expression: function name")?.to_string();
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
            "expected expression: string, #t/#f, or function call",
            Some(span),
        )),
    }
}

fn parse_name(sexp: &Sexp, what: &str) -> Result<String> {
    match &sexp.kind {
        SexpKind::String(s) | SexpKind::Symbol(s) => Ok(s.clone()),
        _ => Err(Error::parse(
            format!("{what}: expected string or symbol"),
            Some(sexp.span),
        )),
    }
}

fn as_list<'a>(sexp: &'a Sexp, what: &str) -> Result<&'a [Sexp]> {
    match &sexp.kind {
        SexpKind::List(items) => Ok(items),
        _ => Err(Error::parse(
            format!("{what}: expected list"),
            Some(sexp.span),
        )),
    }
}

fn as_symbol<'a>(sexp: &'a Sexp, what: &str) -> Result<&'a str> {
    match &sexp.kind {
        SexpKind::Symbol(s) => Ok(s.as_str()),
        _ => Err(Error::parse(
            format!("{what}: expected symbol"),
            Some(sexp.span),
        )),
    }
}

fn as_string<'a>(sexp: &'a Sexp, what: &str) -> Result<&'a str> {
    match &sexp.kind {
        SexpKind::String(s) => Ok(s.as_str()),
        _ => Err(Error::parse(
            format!("{what}: expected string"),
            Some(sexp.span),
        )),
    }
}

fn as_int(sexp: &Sexp, what: &str) -> Result<i64> {
    match &sexp.kind {
        SexpKind::Int(n) => Ok(*n),
        _ => Err(Error::parse(
            format!("{what}: expected integer"),
            Some(sexp.span),
        )),
    }
}

fn head_symbol<'a>(items: &'a [Sexp], what: &str, span: Span) -> Result<&'a str> {
    match items.first() {
        Some(first) => as_symbol(first, what),
        None => Err(Error::parse(format!("{what}: empty form"), Some(span))),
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
                    format!("{what}: expected symbols or strings"),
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
        assert!(err.message.contains("version"));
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
