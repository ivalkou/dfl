//! Durable external decisions. A round's address survives refresh; its request ID does not.

use super::*;
use crate::journal::{fingerprint_bytes, GateRequest};

fn materials(paths: &[AgentPath], ctx: &ExecCtx<'_>, span: Span) -> Result<Vec<String>> {
    paths
        .iter()
        .map(|path| {
            let (base, rel) = match &path.kind {
                crate::ast::AgentPathKind::Workspace(rel) => (ctx.workspace, rel),
                crate::ast::AgentPathKind::Artifact(rel) => {
                    (ctx.run_dirs.artifacts_dir.as_path(), rel)
                }
            };
            let resolved = resolve_contract_path(base, rel, path.span.or(Some(span)))?;
            resolved
                .into_os_string()
                .into_string()
                .map_err(|_| Error::runtime(format!("gate path '{path}' is not UTF-8"), Some(span)))
        })
        .collect()
}

// Include canonical targets and optional absences, not just file contents.
fn revision(reads: &[String], span: Span) -> Result<String> {
    let mut snapshot = String::new();
    for path in reads {
        let io_error =
            |err| Error::runtime(format!("gate: cannot inspect '{path}': {err}"), Some(span));
        let digest = match fs::metadata(path) {
            Ok(meta) if meta.is_file() => fingerprint_bytes(&fs::read(path).map_err(io_error)?),
            Ok(_) => {
                return Err(Error::runtime(
                    format!("gate input '{path}' must be a regular file"),
                    Some(span),
                ))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => "absent".to_owned(),
            Err(err) => return Err(io_error(err)),
        };
        snapshot.push_str(&format!("{}:{path}:{digest};", path.len()));
    }
    Ok(fingerprint_bytes(snapshot.as_bytes()))
}

pub(super) fn execute(stmt: &Stmt, addr: &str, ctx: &mut ExecCtx<'_>) -> Result<Flow> {
    let StmtKind::Gate {
        name,
        instructions,
        reads,
        writes,
        on_revise,
        on_reject,
    } = &stmt.kind
    else {
        unreachable!()
    };
    let span = stmt.span;
    if ctx.in_parallel {
        return Err(Error::runtime(
            "gate is not allowed inside parallel",
            Some(span),
        ));
    }
    let dry = ctx.runner.is_dry_run();
    if !dry && ctx.journal.is_none() && !ctx.runner.is_mock() {
        return Err(Error::runtime("gate requires a resumable run", Some(span)));
    }
    let validate_approval = |request: &GateRequest, ctx: &ExecCtx<'_>| -> Result<()> {
        let current = materials(reads, ctx, span)?;
        if current != request.reads
            || materials(writes, ctx, span)? != request.writes
            || revision(&current, span)? != request.revision
        {
            return Err(Error::runtime(
                format!("gate '{name}' materials changed; refresh the request before approval"),
                Some(span),
            ));
        }
        checks(ctx, ctx.workspace, span, name).after(writes, 0)?;
        Ok(())
    };
    for round in 1.. {
        check_cancel()?;
        let key = extend_addr(addr, &format!("round:{round}"));
        let history = ctx.journal.and_then(|j| j.gate(&key));
        let decision = match history {
            // File checks are for new requests and approvals only. Historical
            // inputs may already have been replaced by a later handler.
            Some((_, Some(decision))) => decision,
            Some((mut request, None)) => {
                let journal = ctx.journal.unwrap();
                let Some(reply) = journal
                    .gate_reply()
                    .filter(|d| d.request_id == request.request_id)
                else {
                    ctx.runner.gate_pending(&request);
                    return Ok(Flow::Waiting);
                };
                match reply.action.as_str() {
                    "refresh" => {
                        // The reviewer may have transformed input documents into
                        // outputs with a different schema. Still require existence.
                        request.reads = materials(reads, ctx, span)?;
                        request.writes = materials(writes, ctx, span)?;
                        let mut inputs = reads.clone();
                        for (path, target) in inputs.iter_mut().zip(&request.reads) {
                            if request.writes.contains(target) {
                                path.spec = None;
                            }
                        }
                        let contracts =
                            checks(ctx, ctx.workspace, span, name).before(&inputs, writes)?;
                        request.instructions =
                            expand_template(instructions, ctx.params, &ctx.outputs, dry, span)?;
                        request.instructions.push_str(&contracts);
                        request.revision = revision(&request.reads, span)?;
                        request.request_id = new_run_id();
                        journal.record_gate(&request)?;
                        ctx.runner.gate_pending(&request);
                        return Ok(Flow::Waiting);
                    }
                    "approve" => validate_approval(&request, ctx)?,
                    _ => {}
                }
                journal.resolve_gate(&reply)?;
                ctx.runner.gate_resolved(&request, &reply);
                reply
            }
            None => {
                let mut text = expand_template(instructions, ctx.params, &ctx.outputs, dry, span)?;
                if text.trim().is_empty() {
                    return Err(Error::runtime(
                        "gate instructions must not be blank",
                        Some(span),
                    ));
                }
                text.push_str(&checks(ctx, ctx.workspace, span, name).before(reads, writes)?);
                let reads = materials(reads, ctx, span)?;
                let write_paths = materials(writes, ctx, span)?;
                if dry {
                    report::emit_line(
                        ctx.runner.output_format(),
                        &format!("gate {name}: {text}"),
                        || {
                            format!(
                                "{{\"type\":\"gate\",\"run_id\":{},\"name\":{},\"instructions\":{}}}",
                                json_string(ctx.run_id), json_string(name), json_string(&text)
                            )
                        },
                    );
                    return Ok(Flow::Continue);
                }
                let request = GateRequest {
                    addr: key.clone(),
                    request_id: new_run_id(),
                    name: name.clone(),
                    round,
                    instructions: text,
                    revision: revision(&reads, span)?,
                    reads,
                    writes: write_paths,
                    allow_revise: on_revise.is_some(),
                };
                if let Some(journal) = ctx.journal {
                    journal.record_gate(&request)?;
                    ctx.runner.gate_pending(&request);
                    return Ok(Flow::Waiting);
                }
                let decision = ctx.runner.mock_gate(&request, ctx.workspace)?;
                if decision.action == "approve" {
                    validate_approval(&request, ctx)?;
                }
                decision
            }
        };
        insert_output(name, decision.comment, ctx);
        let handler = match decision.action.as_str() {
            "approve" => return Ok(Flow::Continue),
            "revise" => on_revise,
            "reject" => on_reject,
            _ => return Err(Error::runtime("invalid gate decision", Some(span))),
        };
        if let Some(handler) = handler {
            let handler_addr = extend_addr(&key, &format!("on-{}", decision.action));
            match exec_stmt(handler, &handler_addr, ctx)? {
                Flow::Continue => {}
                Flow::Return(_) => {
                    return Err(Error::runtime(
                        "return is not allowed in a gate handler",
                        Some(handler.span),
                    ))
                }
                stop => return Ok(stop),
            }
        }
        if decision.action == "reject" {
            return Ok(Flow::Rejected);
        }
    }
    unreachable!()
}
