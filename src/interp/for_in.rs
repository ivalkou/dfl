use super::*;
use crate::ast::ForSource;
use crate::json::parse_json_line;
use std::sync::atomic::AtomicUsize;

fn snapshot(source: &ForSource, addr: &str, ctx: &ExecCtx<'_>) -> Result<Vec<String>> {
    if let Some(items) = ctx.journal.and_then(|journal| journal.loop_items(addr)) {
        return Ok(items);
    }
    let items = match source {
        ForSource::Literal(values) => values.clone(),
        ForSource::Expr(expr) => {
            if ctx.runner.is_dry_run() && ctx.missing_output(expr) {
                report::emit_line(
                    ctx.runner.output_format(),
                    "for-in: skipping unavailable output (dry run)",
                    || {
                        format!(
                            r#"{{"type":"for_in","run_id":{},"skipped":true}}"#,
                            json_string(ctx.run_id)
                        )
                    },
                );
                return Ok(Vec::new());
            }
            parse_json_line(&eval_str(expr, ctx)?)
                .and_then(|json| json.string_list())
                .ok_or_else(|| {
                    Error::runtime("for-in: expected a JSON array of strings", Some(expr.span))
                })?
        }
    };
    if let Some(journal) = ctx.journal {
        journal.record_loop(addr, &items)?;
    }
    Ok(items)
}

pub(super) fn execute(
    name: &str,
    source: &ForSource,
    parallel: usize,
    body: &[Stmt],
    span: Span,
    addr: &str,
    ctx: &mut ExecCtx<'_>,
) -> Result<Flow> {
    if ctx.params.contains_key(name) {
        return Err(Error::runtime(
            format!("for-in: '{name}' shadows an existing parameter"),
            Some(span),
        ));
    }
    let items = snapshot(source, addr, ctx)?;
    let total = items.len();
    progress::iteration(0, total.try_into().unwrap_or(u32::MAX));
    let run = |index: usize, local: &mut ExecCtx<'_>| {
        check_cancel()?;
        let iteration = index + 1;
        let prefix = extend_addr(addr, &format!("iter:{iteration}"));
        let indent = "  ".repeat(local.indent - 1);
        report::emit_line(
            local.runner.output_format(),
            &format!(
                "{indent}{} {} {iteration}/{total}",
                report::cyan(report::marker_until()),
                report::bold("for-in")
            ),
            || {
                format!(
                    r#"{{"type":"for_in","run_id":{},"iteration":{iteration},"total":{total},"parallel":{parallel}}}"#,
                    json_string(local.run_id)
                )
            },
        );
        progress::track_item(
            &prefix,
            || exec_body(body, &prefix, local),
            |result| match result {
                Err(err) | Ok(Flow::GateError(err)) => Some(err),
                Ok(_) => None,
            },
            |result| matches!(result, Ok(Flow::Waiting | Flow::Rejected)),
        )
    };
    if parallel == 1 {
        for (index, item) in items.into_iter().enumerate() {
            ctx.params.insert(name.to_owned(), item);
            ctx.indent += 1;
            let result = run(index, ctx);
            ctx.indent -= 1;
            ctx.params.remove(name);
            match result? {
                Flow::Continue => (),
                stop => return Ok(stop),
            }
        }
    } else {
        let changes = std::sync::Mutex::new(HashMap::new());
        schedule(total, parallel, ctx.runner.is_mock(), span, |index| {
            let mut local = ExecCtx {
                indent: ctx.indent + 1,
                in_parallel: true,
                updated_outputs: HashSet::new(),
                ..ctx.clone()
            };
            local.params.insert(name.to_owned(), items[index].clone());
            match run(index, &mut local)? {
                Flow::Continue => (),
                Flow::GateError(err) => return Err(err),
                _ => {
                    return Err(Error::runtime(
                        "for-in: gate or return inside parallel",
                        Some(span),
                    ))
                }
            }
            // Keep only the last writer in input order, including deletions.
            let mut merged = changes.lock().unwrap_or_else(|e| e.into_inner());
            for key in local.updated_outputs {
                if !merged
                    .get(&key)
                    .is_some_and(|(previous, _)| *previous > index)
                {
                    let output = local.outputs.remove(&key);
                    merged.insert(key, (index, output));
                }
            }
            Ok(())
        })?;
        check_step_dirs(ctx, ctx.workspace)?;
        for (name, (_, output)) in changes.into_inner().unwrap_or_else(|e| e.into_inner()) {
            insert_output(&name, output, ctx);
        }
    }
    Ok(Flow::Continue)
}

// A fixed set of scoped workers claims positions from one cursor. Setting it to
// the length closes admission without cancelling work that is already running.
fn schedule(
    total: usize,
    limit: usize,
    mock: bool,
    span: Span,
    run: impl Fn(usize) -> Result<()> + Sync,
) -> Result<()> {
    if mock {
        return (0..total).try_for_each(run);
    }
    let next = AtomicUsize::new(0);
    let worker = || {
        while !cancel::is_cancelled() {
            let index = next.fetch_add(1, Ordering::Relaxed);
            if index >= total {
                break;
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(index)))
                .unwrap_or_else(|_| Err(Error::runtime("for-in: iteration panicked", Some(span))));
            if let Err(err) = result {
                next.store(total, Ordering::Relaxed);
                return Some((index, err));
            }
        }
        None
    };
    let mut errors = Vec::new();
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..limit.min(total) {
            if next.load(Ordering::Relaxed) >= total || cancel::is_cancelled() {
                break;
            }
            match std::thread::Builder::new().spawn_scoped(scope, worker) {
                Ok(handle) => handles.push(handle),
                Err(err) => {
                    next.store(total, Ordering::Relaxed);
                    errors.push((
                        total,
                        Error::runtime(
                            format!("for-in: failed to start worker: {err}"),
                            Some(span),
                        ),
                    ));
                    break;
                }
            }
        }
        for handle in handles {
            match handle.join() {
                Ok(error) => errors.extend(error),
                Err(_) => {
                    errors.push((total, Error::runtime("for-in: worker panicked", Some(span))))
                }
            }
        }
    });
    check_cancel()?;
    match errors
        .into_iter()
        .min_by_key(|(index, err)| (!err.is_interrupted(), *index))
    {
        Some((_, err)) => Err(err),
        None => Ok(()),
    }
}
