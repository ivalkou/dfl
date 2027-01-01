//! Durable external decisions. A round's address survives refresh; its request ID does not.

use super::*;
use crate::ast::{ChoiceSource, GateChoices};
use crate::choices::Options;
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
fn snapshot(
    mut reads: Vec<String>,
    choices: Option<&GateChoices>,
    ctx: &ExecCtx<'_>,
    span: Span,
) -> Result<(Vec<String>, String, Option<Options>)> {
    let mut options = None;
    let mut choice_file = None;
    let mut snapshot = String::new();
    if let Some(spec) = choices {
        let items = match &spec.source {
            ChoiceSource::Inline(items) => Some(Options {
                items: items.clone(),
                multiple: spec.multiple,
                custom: spec.custom,
            }),
            ChoiceSource::File(path) => {
                let mut paths = materials(std::slice::from_ref(path), ctx, span)?;
                let file = paths.pop().unwrap();
                let error = |msg: String| {
                    Error::runtime(format!("gate choices '{file}': {msg}"), Some(span))
                };
                match fs::metadata(&file) {
                    Err(e) if ctx.runner.is_dry_run() && e.kind() == ErrorKind::NotFound => None,
                    Err(e) => return Err(error(e.to_string())),
                    Ok(meta) if !meta.is_file() => {
                        return Err(error("expected a regular file".into()))
                    }
                    Ok(_) => {
                        let text = fs::read_to_string(&file).map_err(|e| error(e.to_string()))?;
                        let json = crate::json::parse_json_line(&text)
                            .ok_or_else(|| error("invalid JSON".into()))?;
                        let parsed = Options::from_array(&json, spec.multiple, spec.custom)
                            .map_err(error)?;
                        snapshot.push_str(&format!(
                            "{}:{file}:{};",
                            file.len(),
                            fingerprint_bytes(text.as_bytes())
                        ));
                        if !reads.contains(&file) {
                            reads.push(file.clone());
                        }
                        choice_file = Some(file);
                        Some(parsed)
                    }
                }
            }
        };
        options = items;
    }
    for path in &reads {
        // The choice snapshot already includes the exact bytes parsed above.
        if Some(path) == choice_file.as_ref() {
            continue;
        }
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
    Ok((reads, fingerprint_bytes(snapshot.as_bytes()), options))
}

pub(super) enum Failure {
    Preparation(Error),
    Protected(Error),
}

// Only preparation before the first request can trigger a parent fallback.
impl From<Error> for Failure {
    fn from(err: Error) -> Self {
        Self::Protected(err)
    }
}

pub(super) fn execute(
    stmt: &Stmt,
    addr: &str,
    ctx: &mut ExecCtx<'_>,
) -> std::result::Result<Flow, Failure> {
    let StmtKind::Gate {
        name,
        instructions,
        choices,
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
        return Err(Error::runtime("gate is not allowed inside parallel", Some(span)).into());
    }
    let dry = ctx.runner.is_dry_run();
    if !dry && ctx.journal.is_none() && !ctx.runner.is_mock() {
        return Err(Error::runtime("gate requires a resumable run", Some(span)).into());
    }
    let prepare = |ctx: &ExecCtx<'_>, key: &str, round| -> Result<Option<GateRequest>> {
        let mut text = expand_template(instructions, &ctx.params, &ctx.outputs, dry, span)?;
        if text.trim().is_empty() {
            return Err(Error::runtime(
                "gate instructions must not be blank",
                Some(span),
            ));
        }
        text.push_str(&checks(ctx, ctx.workspace, span, name).before(reads, writes)?);
        let reads = materials(reads, ctx, span)?;
        let write_paths = materials(writes, ctx, span)?;
        let (reads, input_revision, options) = snapshot(reads, choices.as_deref(), ctx, span)?;
        if dry {
            if let Some(options) = &options {
                for line in options.preview().lines() {
                    text.push('\n');
                    text.push_str(&report::diagnostic_text(line));
                }
            } else if choices.is_some() {
                text.push_str("\nChoices unavailable until the source file is created.");
            }
            report::emit_line(
                ctx.runner.output_format(),
                &format!("gate {name}: {text}"),
                || {
                    format!(
                        "{{\"type\":\"gate\",\"run_id\":{},\"name\":{},\"instructions\":{}}}",
                        json_string(ctx.run_id),
                        json_string(name),
                        json_string(&text)
                    )
                },
            );
            return Ok(None);
        }
        Ok(Some(GateRequest {
            addr: key.to_owned(),
            request_id: new_run_id(),
            name: name.clone(),
            round,
            instructions: text,
            revision: input_revision,
            choices: options,
            reads,
            writes: write_paths,
            allow_revise: on_revise.is_some(),
        }))
    };
    let validate_approval = |request: &GateRequest, ctx: &ExecCtx<'_>| -> Result<()> {
        let (current, revision, options) =
            snapshot(materials(reads, ctx, span)?, choices.as_deref(), ctx, span)?;
        if current != request.reads
            || materials(writes, ctx, span)? != request.writes
            || revision != request.revision
            || options != request.choices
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
        let (request, decision) = match history {
            // File checks are for new requests and approvals only. Historical
            // inputs may already have been replaced by a later handler.
            Some((request, Some(decision))) => (request, decision),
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
                            expand_template(instructions, &ctx.params, &ctx.outputs, dry, span)?;
                        request.instructions.push_str(&contracts);
                        (request.reads, request.revision, request.choices) =
                            snapshot(request.reads, choices.as_deref(), ctx, span)?;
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
                (request, reply)
            }
            None => {
                let request = match prepare(ctx, &key, round) {
                    Ok(Some(request)) => request,
                    Ok(None) => return Ok(Flow::Continue),
                    Err(err) if round == 1 => return Err(Failure::Preparation(err)),
                    Err(err) => return Err(err.into()),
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
                (request, decision)
            }
        };
        ctx.selections.remove(name);
        let output = if let Some(options) = request.choices.filter(|_| decision.action == "approve")
        {
            let selected: HashSet<_> = decision.selected.iter().collect();
            let ids: Vec<_> = options
                .items
                .into_iter()
                .map(|item| item.id)
                .filter(|id| selected.contains(id))
                .collect();
            let answer = ids
                .iter()
                .chain(decision.custom.iter())
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            ctx.selections.insert(name.clone(), ids);
            Some(answer)
        } else {
            decision.comment
        };
        insert_output(name, output, ctx);
        let handler = match decision.action.as_str() {
            "approve" => return Ok(Flow::Continue),
            "revise" => on_revise,
            "reject" => on_reject,
            _ => return Err(Error::runtime("invalid gate decision", Some(span)).into()),
        };
        if let Some(handler) = handler {
            let handler_addr = extend_addr(&key, &format!("on-{}", decision.action));
            match exec_stmt(handler, &handler_addr, ctx)? {
                Flow::Continue => {}
                Flow::Return(_) => {
                    return Err(Error::runtime(
                        "return is not allowed in a gate handler",
                        Some(handler.span),
                    )
                    .into())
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
