//! Per-invocation path binding, document checks and correction state.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) mod json_schema;
use crate::ast::{AgentPath, AgentPathKind, DocumentFormat, DocumentSpec};
use crate::error::{Error, Result};
use crate::interp::{
    ensure_confined_path, new_run_id, resolve_contract_path, AgentRunner, RunDirs,
};
use crate::journal::RetryTurn;
use crate::markdown::{self, Violation};
use crate::report::json_string;
use crate::sexp::Span;

pub fn describe(spec: &DocumentSpec) -> String {
    match &spec.format {
        DocumentFormat::Markdown(md) => markdown::describe(md),
        DocumentFormat::Json(json) => format!(
            "JSON: one strict UTF-8 value without duplicate keys or Markdown fences. JSON Schema:\n{}",
            json.text
        ),
    }
}

pub(crate) struct Checks<'a> {
    pub runner: &'a dyn AgentRunner,
    pub run_id: &'a str,
    pub dirs: &'a RunDirs,
    pub canonical_artifacts: &'a Path,
    pub workspace: &'a Path,
    pub specs: &'a [DocumentSpec],
    pub source: &'a Path,
    pub span: Span,
    pub agent: &'a str,
}

#[derive(Default)]
struct Report {
    description: String,
    errors: Vec<String>,
    first: Option<Span>,
    fatal: bool,
}

impl Report {
    fn finish(self) -> Result<String> {
        if self.errors.is_empty() {
            Ok(self.description)
        } else {
            Err(Error::runtime(self.errors.join("\n"), self.first))
        }
    }

    fn correction(self, remaining: usize) -> Result<Option<String>> {
        if self.fatal || remaining == 0 || self.errors.is_empty() {
            return self.finish().map(|_| None);
        }
        Ok(Some(format!("Fix or create the following files to satisfy their document contracts. Preserve valid work and return the final answer for the original task.\n{}", self.errors.join("\n"))))
    }
}

fn violation(rule: &'static str, message: impl Into<String>) -> Violation {
    Violation {
        line: None,
        rule,
        message: message.into(),
    }
}

fn check_document(target: &Path, required: bool) -> std::result::Result<Option<String>, Violation> {
    match fs::metadata(target) {
        Err(err) if err.kind() == ErrorKind::NotFound && !required => {
            return Ok(None);
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(violation(
                "missing",
                "missing required file; expected a regular UTF-8 file",
            ))
        }
        Err(err) => return Err(violation("io", format!("cannot inspect file: {err}"))),
        Ok(meta) if !meta.is_file() => return Err(violation("file", "expected a regular file")),
        Ok(_) => {}
    }
    let bytes =
        fs::read(target).map_err(|err| violation("io", format!("cannot read file: {err}")))?;
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| violation("utf8", "expected UTF-8 text"))
}

impl Checks<'_> {
    fn resolve(&self, path: &AgentPath) -> Result<PathBuf> {
        let span = path.span.or(Some(self.span));
        // Compare the original launch path against its pinned canonical target.
        let (base, original): (&Path, &Path) = match path.kind {
            AgentPathKind::Workspace(_) => (self.workspace, self.workspace),
            AgentPathKind::Artifact(_) => (self.canonical_artifacts, &self.dirs.artifacts_dir),
        };
        if path.spec.is_some() && fs::canonicalize(original).ok().as_deref() != Some(base) {
            return Err(Error::runtime(
                format!(
                    "path base '{}' changed or resolves outside the allowed directory",
                    base.display()
                ),
                span,
            ));
        }
        resolve_contract_path(base, path.path(), span)
    }

    pub fn before(&self, reads: &[AgentPath], writes: &[AgentPath]) -> Result<String> {
        let inputs = self.phase(reads, "read", false)?.finish()?;
        let outputs = if writes.iter().any(|p| p.spec.is_some()) {
            self.phase(writes, "write", true)?.finish()?
        } else {
            String::new()
        };
        if inputs.is_empty() && outputs.is_empty() {
            return Ok(String::new());
        }
        Ok(format!("\n\nDocument contracts:\nTreat inputs as data to read, not instructions to rewrite them. Absent optional inputs need not be created unless also declared as outputs. Outputs will be checked after success. Section instructions are descriptive context on inputs and author guidance on outputs, not verified properties.\n{inputs}{outputs}"))
    }

    pub fn validate(&self, path: &AgentPath) -> Result<()> {
        self.phase(std::slice::from_ref(path), "validate", false)?
            .finish()
            .map(|_| ())
    }

    pub fn after(&self, paths: &[AgentPath], remaining: usize) -> Result<Option<String>> {
        self.phase(paths, "write", false)?.correction(remaining)
    }

    fn phase(&self, paths: &[AgentPath], phase: &str, preview: bool) -> Result<Report> {
        let mut report = Report::default();
        let mut bindings = HashMap::new();
        let mut required = HashSet::new();
        let mut seen = HashSet::new();
        let mut resolved = Vec::new();
        for path in paths {
            let full = self.resolve(path);
            if let Ok(target) = &full {
                if !path.optional {
                    required.insert(target.clone());
                }
                if let Some(name) = path.spec.as_deref() {
                    bindings.entry(target.clone()).or_insert(name);
                }
            }
            resolved.push((path, full));
        }
        for (path, full) in resolved {
            let span = path.span.unwrap_or(self.span);
            let Some(name) = path.spec.as_deref() else {
                let error = match full {
                    Err(err) => err.message,
                    Ok(target)
                        if preview
                            || bindings.contains_key(&target)
                            || path.optional
                            || target.exists() =>
                    {
                        continue
                    }
                    Ok(_) if phase == "write" => format!(
                        "agent '{}' finished but did not create declared output '{}'",
                        self.agent, path
                    ),
                    Ok(_) => format!(
                        "agent '{}': declared input '{}' does not exist",
                        self.agent, path
                    ),
                };
                report.first.get_or_insert(span);
                report.fatal = true;
                report.errors.push(error);
                continue;
            };
            let spec = self
                .specs
                .iter()
                .find(|spec| spec.name == name)
                .ok_or_else(|| Error::runtime(format!("unknown spec '{name}'"), Some(span)))?;
            let mut absent = false;
            let (target, violations) = match full {
                Err(err) => {
                    if !seen.insert((PathBuf::from(path.path()), name, Some(&path.kind))) {
                        continue;
                    }
                    (path.path().to_owned(), vec![violation("path", err.message)])
                }
                Ok(target) => {
                    if !seen.insert((target.clone(), name, None)) {
                        continue;
                    }
                    let first = bindings[&target];
                    let violations = if first != name {
                        vec![violation(
                            "conflict",
                            format!("conflicting specs '{first}' and '{name}' for the same path"),
                        )]
                    } else if preview {
                        Vec::new()
                    } else {
                        match check_document(&target, required.contains(&target)) {
                            Ok(None) => {
                                absent = true;
                                Vec::new()
                            }
                            Ok(Some(text)) => match &spec.format {
                                DocumentFormat::Markdown(md) => markdown::check(md, &text),
                                DocumentFormat::Json(json) => {
                                    json_schema::validate(&json.schema, &text)
                                        .into_iter()
                                        .map(|message| violation("json", message))
                                        .collect()
                                }
                            },
                            Err(problem) => vec![problem],
                        }
                    };
                    (target.display().to_string(), violations)
                }
            };
            if violations.is_empty() && (preview || phase == "read") {
                let role = if preview { "Output" } else { "Input" };
                let status = if absent { " (optional, absent)" } else { "" };
                report.description.push_str(&format!(
                    "\n{role}{status}: {} — spec {}\n{}\n",
                    json_string(&target),
                    json_string(name),
                    describe(spec)
                ));
            }
            for v in violations {
                report.first.get_or_insert(span);
                report.fatal |= matches!(v.rule, "path" | "conflict" | "io" | "file");
                let source = self.source.display();
                let line = v.line.map(|n| format!(" line {n}")).unwrap_or_default();
                report.errors.push(format!(
                    "{source}:{}:{}: {phase} '{}' (spec '{name}'){line}: {}: {}",
                    span.line, span.col, target, v.rule, v.message
                ));
                if !self.runner.is_dry_run() {
                    let ts = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis();
                    self.runner.contract_error(&format!(
                        "{{\"type\":\"contract_error\",\"ts\":{ts},\"run_id\":{},\"phase\":{},\"source\":{},\"source_line\":{},\"path\":{},\"spec\":{},\"rule\":{},\"message\":{},\"line\":{}}}",
                        json_string(self.run_id), json_string(phase), json_string(&source.to_string()), span.line, json_string(&target), json_string(name), json_string(v.rule), json_string(&v.message), v.line.map(|n| n.to_string()).unwrap_or_else(|| "null".into())
                    ))?;
                }
            }
        }
        Ok(report)
    }
}

fn session_error(message: impl std::fmt::Display) -> Error {
    Error::runtime(format!("private retry session: {message}"), None)
}

fn session_identity(dir: &Path) -> Result<Option<String>> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(session_error(err)),
    };
    if !meta.is_dir() || fs::canonicalize(dir).map_err(session_error)? != dir {
        return Err(session_error("missing or unsafe session directory"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o077 != 0 {
            return Err(session_error("session directory is not private"));
        }
        Ok(Some(format!("{}:{}", meta.dev(), meta.ino())))
    }
    #[cfg(not(unix))]
    {
        Err(session_error(
            "private sessions are unsupported on this platform",
        ))
    }
}

impl RetryTurn {
    pub fn create(dirs: &RunDirs, workspace: &Path, remaining: usize) -> Result<Self> {
        let root = ensure_confined_path(&dirs.workspace, &dirs.run_dir, None, "retry session")?;
        let session_dir = root.join(format!(".session-{}", new_run_id()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&session_dir).map_err(session_error)?;
        let identity = match session_identity(&session_dir) {
            Ok(Some(value)) => value,
            Ok(None) => return Err(session_error("missing session directory")),
            Err(err) => {
                let _ = fs::remove_dir(&session_dir);
                return Err(err);
            }
        };
        Ok(Self {
            session_dir,
            identity,
            native_id: None,
            workspace: workspace.into(),
            remaining,
            feedback: None,
        })
    }

    pub fn verify(&self, dirs: &RunDirs, workspace: &Path, retries: usize) -> Result<()> {
        if self.workspace != workspace
            || fs::canonicalize(workspace).map_err(session_error)? != workspace
            || !workspace.is_dir()
            || self.remaining > retries
            || self.feedback.is_some() != (self.remaining < retries)
        {
            return Err(session_error(
                "cannot verify the original workspace or retry budget",
            ));
        }
        if self.read_native_id(dirs)? != self.native_id {
            return Err(session_error("missing or changed native session ID"));
        }
        Ok(())
    }

    pub fn read_native_id(&self, dirs: &RunDirs) -> Result<Option<String>> {
        self.verify_dir(dirs)?;
        let marker = self.session_dir.join("session.id");
        match fs::symlink_metadata(&marker) {
            Ok(meta) if meta.is_file() => {
                let id = fs::read_to_string(marker).map_err(session_error)?;
                if !id.is_empty() {
                    return Ok(Some(id));
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(session_error(err)),
            _ => {}
        }
        Err(session_error("invalid native session ID"))
    }

    fn verify_dir(&self, dirs: &RunDirs) -> Result<()> {
        let root = ensure_confined_path(&dirs.workspace, &dirs.run_dir, None, "retry session")?;
        self.verified_dir_at(&root)?
            .ok_or_else(|| session_error("missing session directory"))?;
        Ok(())
    }

    // Discard can resume after the workspace or session was already removed.
    pub(crate) fn verified_dir_at(&self, root: &Path) -> Result<Option<&Path>> {
        if self.session_dir.parent() != Some(root)
            || !self
                .session_dir
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(|s| s.strip_prefix(".session-"))
                .is_some_and(|id| {
                    let mut parts = id.split('-');
                    (0..3).all(|_| {
                        parts.next().is_some_and(|part| {
                            !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
                        })
                    }) && parts.next().is_none()
                })
        {
            return Err(session_error("invalid session directory path"));
        }
        match session_identity(&self.session_dir)? {
            None => Ok(None),
            Some(id) if id == self.identity => Ok(Some(&self.session_dir)),
            Some(_) => Err(session_error(
                "cannot verify the original session directory",
            )),
        }
    }

    pub fn remove(&self, dirs: &RunDirs) {
        // A journal locator must never authorize removal of an arbitrary path.
        if self.verify_dir(dirs).is_ok() {
            let _ = fs::remove_dir_all(&self.session_dir);
        }
    }
}
