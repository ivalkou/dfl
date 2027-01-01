//! Publish isolated changes or reopen the workspace for journal replay.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::isolation;
use crate::journal::Journal;
use crate::report::{json_string, OutputFormat};

/// The caller holds the run lock for the entire operation, including events.
pub fn publish(run: &Path, operation: &str, output: OutputFormat) -> Result<()> {
    let action = match operation {
        "apply" => isolation::apply,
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
    if operation == "apply" {
        emit("apply_start", None);
    }
    let result = action(run);
    match &result {
        Ok(()) => {
            emit(
                if operation == "discard" {
                    "discard"
                } else {
                    "apply_done"
                },
                None,
            );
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
