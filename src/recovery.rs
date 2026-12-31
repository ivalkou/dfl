//! A checkpoint is a journal boundary, not a second mutable progress file.
//! A fork copies that prefix and opens the retained trees in a new run.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::interp::{ensure_confined_path, new_run_id};
use crate::isolation;
use crate::journal::{self, Checkpoint, Journal, RunLock, JOURNAL_FILE};
use crate::json::{parse_json_line, Json};
use crate::report::{json_string, OutputFormat};

/// The caller holds the run lock for the entire operation, including events.
pub fn publish(run: &Path, operation: &str, output: OutputFormat) -> Result<()> {
    let action = match operation {
        "apply" => isolation::apply,
        "rollback" => isolation::rollback,
        "discard" => isolation::discard,
        _ => return Err(Error::runtime("unknown publication operation", None)),
    };
    let id = run.file_name().unwrap_or_default().to_string_lossy();
    let emit = |kind: &str, error: Option<&str>| {
        if output.is_jsonl() {
            crate::report::emit_jsonl(|| {
                format!(
                    r#"{{"type":{},"run_id":{},"error":{}}}"#,
                    json_string(kind),
                    json_string(&id),
                    crate::report::json_optional_string(error)
                )
            });
        }
    };
    if operation != "discard" {
        emit(&format!("{operation}_start"), None);
    }
    let result = action(run);
    match &result {
        Ok(()) => {
            if operation == "discard" {
                emit("discard", None);
            } else {
                emit(&format!("{operation}_done"), None);
            }
            if output.is_text() {
                crate::report::stdout_line(&format!("{operation} completed  run {id}"));
            }
        }
        Err(err) => {
            let reason = if err.message.contains("conflict") {
                "conflict"
            } else {
                "error"
            };
            emit(&format!("{operation}_{reason}"), Some(&err.message));
        }
    }
    result
}

pub(crate) fn execution_workspace(run: &Path, journal: &Journal) -> Result<PathBuf> {
    if journal.isolated() != isolation::isolated(run) {
        return Err(Error::runtime(
            "missing or inconsistent run isolation metadata",
            None,
        ));
    }
    isolation::recover_publication(run)?;
    isolation::ensure_pending(run)?;
    if !journal.isolated() {
        return Ok(journal.meta().program_workspace.clone());
    }
    let workspace = isolation::workspace(run)?;
    if workspace != run.join("workspace") || fs::canonicalize(run).ok().as_deref() != Some(run) {
        return Err(Error::runtime(
            "isolated workspace has been redirected",
            None,
        ));
    }
    Ok(workspace)
}

fn checkpoints(run: &Path) -> Result<Vec<Checkpoint>> {
    let (journal, _) = Journal::inspect_snapshot(&run.join(JOURNAL_FILE))?;
    Ok(journal.checkpoints())
}

fn select(points: &[Checkpoint], n: usize) -> Result<&Checkpoint> {
    points.get(n).ok_or_else(|| {
        Error::runtime(
            format!("checkpoint {n} not found (checkpoints require an isolated run)"),
            None,
        )
    })
}

/// The initial state is #0. Addresses retain loop iterations and child calls.
pub fn steps(run: &Path) -> Result<Vec<(usize, String)>> {
    Ok(checkpoints(run)?
        .into_iter()
        .enumerate()
        .map(|(i, c)| (i, c.stmt))
        .collect())
}

pub fn diff(run: &Path, step: Option<usize>) -> Result<String> {
    let Some(n) = step else {
        return isolation::diff(run, None);
    };
    let points = checkpoints(run)?;
    let end = select(&points, n)?;
    let previous = n
        .checked_sub(1)
        .ok_or_else(|| Error::runtime("step must be positive", None))?;
    let start = &points[previous];
    isolation::diff(run, Some((&start.workspace, &end.workspace)))
}

pub fn live_diff(run: &Path, since: Option<usize>) -> Result<String> {
    let Some(n) = since else {
        return isolation::diff(run, None);
    };
    let points = checkpoints(run)?;
    isolation::diff(run, Some((&select(&points, n)?.workspace, "")))
}

// Rebase source fields separately from path-valued outputs.
fn rebase_source(value: &Json, parent: &Path, run: &Path) -> Result<String> {
    let field = |key| {
        value
            .get(key)
            .and_then(Json::as_str)
            .ok_or_else(|| Error::runtime(format!("invalid source record: missing {key}"), None))
    };
    let rebase = |text: &str| {
        let path = Path::new(text);
        match path.strip_prefix(parent) {
            Ok(suffix) => json_string(&run.join(suffix).to_string_lossy()),
            Err(_) => json_string(text),
        }
    };
    let target = value
        .get("target")
        .and_then(Json::as_str)
        .map(rebase)
        .unwrap_or_else(|| "null".into());
    let copy = match value.get("copy").and_then(Json::as_u64) {
        None => String::new(),
        Some(id) => {
            let executable = value
                .get("executable")
                .and_then(Json::as_bool)
                .ok_or_else(|| Error::runtime("invalid snapshot permissions", None))?;
            format!(r#","copy":{id},"executable":{executable}"#)
        }
    };
    Ok(format!(
        r#"{{"type":"source","path":{},"target":{},"fingerprint":{}{copy}}}"#,
        rebase(field("path")?),
        target,
        json_string(field("fingerprint")?)
    ))
}

fn prefix(raw: &str, from: usize, parent: &Path, run: &Path) -> Result<String> {
    let mut result = String::new();
    for line in raw.lines().filter(|line| !line.is_empty()) {
        let record =
            parse_json_line(line).ok_or_else(|| Error::runtime("invalid journal prefix", None))?;
        match record.get("type").and_then(Json::as_str) {
            // No private correction session can be in flight at a checkpoint.
            // Carry outcomes, never the parent's process or session identities.
            Some("meta" | "status" | "retry" | "retry_session" | "auto_apply") => continue,
            Some("source") => result.push_str(&rebase_source(&record, parent, run)?),
            Some(kind @ ("leaf" | "gate_decision")) => {
                // A custom answer is the entire output only without selected IDs.
                let key = if kind == "leaf" {
                    "output"
                } else if record.get("custom").and_then(Json::as_str).is_some()
                    && record
                        .get("selected")
                        .and_then(Json::as_array)
                        .is_some_and(|ids| ids.is_empty())
                {
                    "custom"
                } else {
                    "comment"
                };
                // Match the entire line as a path. A later step may create the file.
                let output = record.get(key).and_then(Json::as_str);
                let relative = output
                    .filter(|s| !s.contains(['\n', '\r']))
                    .and_then(|s| Path::new(s).strip_prefix(parent).ok())
                    .filter(|p| {
                        (p.starts_with("workspace")
                            || p.starts_with("artifacts")
                            || p.starts_with("tmp"))
                            && p.components()
                                .all(|c| matches!(c, std::path::Component::Normal(_)))
                    });
                if let (Some(text), Some(path)) = (output, relative) {
                    let field = |s: &str| format!(r#""{key}":{}"#, json_string(s));
                    result.push_str(&line.replacen(
                        &field(text),
                        &field(&run.join(path).to_string_lossy()),
                        1,
                    ));
                } else {
                    result.push_str(line);
                }
            }
            _ => result.push_str(line),
        }
        if record.get("checkpoint").and_then(Json::as_u64) == Some(from as u64) {
            return Ok(result);
        }
        result.push('\n');
    }
    Err(Error::runtime("incomplete journal checkpoint prefix", None))
}

/// The caller holds the parent's RunLock. Publish the new journal only after
/// both trees and the complete prefix have been restored and verified.
pub fn fork(parent: &Path, from: usize) -> Result<String> {
    let (source, raw) = Journal::inspect_snapshot(&parent.join(JOURNAL_FILE))?;
    let mut meta = source.meta().clone();
    let runs = meta.program_workspace.join(".dfl/runs");
    journal::validate_run_id(&meta.run_id)?;
    if !source.isolated()
        || runs.join(&meta.run_id) != parent
        || !meta.program_workspace.starts_with(&meta.base_workspace)
    {
        return Err(Error::runtime(
            "fork requires an isolated run in its original workspace",
            None,
        ));
    }
    source.check_log_root()?;
    isolation::recover_publication(parent)?;
    isolation::workspace(parent)?;
    let points = source.checkpoints();
    let point = select(&points, from)?;
    let id = new_run_id();
    let run = runs.join(&id);
    let records = prefix(&raw, from, parent, &run)?;
    meta.run_id = id.clone();
    fs::create_dir(&run)
        .map_err(|e| Error::runtime(format!("failed to create fork '{id}': {e}"), None))?;
    let create = || -> Result<()> {
        let _lock = RunLock::acquire(&run, &id)?;
        isolation::branch(parent, &run, &point.workspace, &point.artifacts)?;
        let origin = format!("{} {from}\n", source.meta().run_id);
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(run.join("fork-origin"))
            .and_then(|mut file| std::io::Write::write_all(&mut file, origin.as_bytes()))
            .map_err(|e| Error::runtime(format!("failed to record fork origin: {e}"), None))?;
        let staging = run.join("journal.pending");
        Journal::create_run(&staging, meta, true, source.has_snapshots())?.append_line(&records)?;
        let forked = Journal::load(&staging)?;
        execution_workspace(&run, &forked)?;
        forked.inherit_snapshots(&source)?;
        forked.verify_sources()?;
        fs::rename(&staging, run.join(JOURNAL_FILE))
            .map_err(|e| Error::runtime(format!("failed to publish fork '{id}': {e}"), None))?;
        let base = &forked.meta().base_workspace;
        if base != &forked.meta().program_workspace {
            ensure_confined_path(base, &base.join(".dfl/runs"), None, "run locator")?;
            journal::write_locator(base, &id, &run)?;
        }
        Ok(())
    };
    if let Err(err) = create() {
        let _ = fs::remove_dir_all(&run);
        return Err(err);
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fork_rebases_child_sources_but_not_opaque_outputs_or_external_paths() {
        let raw = r#"{"type":"meta"}
{"type":"checkpoint","stmt":"root","checkpoint":0}
{"type":"source","path":"/old/workspace/a","target":"/old/workspace/b","fingerprint":"1"}
{"type":"source","path":"/old-sibling/input","target":"/old-sibling/input","fingerprint":"2"}
{"type":"decision","stmt":"test","value":false}
{"type":"retry","session_dir":"private"}
{"type":"leaf","stmt":"call","output":"/old/workspace/a","checkpoint":1}
{"type":"leaf","stmt":"later","checkpoint":2}"#;
        let result = prefix(raw, 1, Path::new("/old"), Path::new("/new-id")).unwrap();
        assert!(result.contains(r#""path":"/new-id/workspace/a","target":"/new-id/workspace/b""#));
        assert!(result.contains("/old-sibling/input"));
        assert!(result.contains(r#""output":"/new-id/workspace/a""#));
        assert!(result.contains("decision"));
        for excluded in ["meta", "private", "later"] {
            assert!(!result.contains(excluded));
        }
        assert!(prefix(raw, 3, Path::new("/old"), Path::new("/new-id")).is_err());
    }
}
