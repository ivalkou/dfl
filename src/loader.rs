//! Resolve static inputs before validating or executing any steps.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::{env, fs};

use crate::ast::{Dependency, LocatorKind, Program, Stmt, StmtKind};
use crate::interp::{checked_path, MissingPath};
use crate::parser::parse_unit;
use crate::sexp::Span;
use crate::validate::{has_parent_component, validate_with_origins};
use crate::{Error, Result};

const MAX_DEPTH: usize = 16;
const MAX_RUN_FILE_DEPTH: usize = crate::interp::MAX_RUN_FILE_DEPTH;

#[derive(Clone)]
struct Origin {
    source: PathBuf,
    name: String,
    location: String,
}

#[derive(Default)]
struct Origins {
    agents: HashMap<String, Origin>,
    specs: HashMap<String, Origin>,
}

fn declare(
    origins: &mut HashMap<String, Origin>,
    kind: &str,
    file: &Path,
    name: &str,
    span: Span,
) -> Result<()> {
    let origin = Origin {
        source: file.to_owned(),
        name: name.to_string(),
        location: location(file, span),
    };
    if let Some(first) = origins.insert(name.to_string(), origin) {
        return Err(Error::validate(
            format!(
                "{kind} '{name}' is declared more than once; first declaration at {}",
                first.location
            ),
            Some(span),
        ));
    }
    Ok(())
}

fn import(
    origins: &mut HashMap<String, Origin>,
    kind: &str,
    file: &Path,
    item: &crate::parser::Include,
    name: &str,
    origin: &Origin,
) -> Result<Option<String>> {
    let name = match &item.prefix {
        Some(prefix) => format!("{prefix}.{name}"),
        None => name.to_owned(),
    };
    if let Some(first) = origins.get(&name) {
        if first.source == origin.source && first.name == origin.name {
            return Ok(None);
        }
        return Err(Error::validate(
            format!(
                "{kind} '{name}' is declared more than once: {} and {}",
                first.location, origin.location
            ),
            Some(item.span),
        ));
    }
    let mut origin = origin.clone();
    origin.location = format!("{} -> {}", location(file, item.span), origin.location);
    origins.insert(name.clone(), origin);
    Ok(Some(name))
}

pub struct Unit {
    pub program: Program,
    origins: Origins,
}

impl Unit {
    pub fn agent_source(&self, name: &str) -> &Path {
        &self.origins.agents[name].source
    }
    pub fn spec_source(&self, name: &str) -> &Path {
        &self.origins.specs[name].source
    }
}

pub fn load_preview(source: &str, file: &Path) -> Result<Unit> {
    load_preview_with_base(source, file, None)
}

pub fn load_preview_with_base(source: &str, file: &Path, base: Option<&Path>) -> Result<Unit> {
    load_preview_at(source, file, base, None, false)
}

pub fn load_preview_in(source: &str, file: &Path, base: &Path, source_root: &Path) -> Result<Unit> {
    load_preview_at(source, file, Some(base), Some(source_root), false)
}

/// Validate one preview node. The viewer expands run-file calls within its own
/// recursion and statement limits, carrying parallel context across calls.
pub fn load_preview_at(
    source: &str,
    file: &Path,
    base: Option<&Path>,
    source_root: Option<&Path>,
    in_parallel: bool,
) -> Result<Unit> {
    let loader = Loader {
        codex: Some(true),
        preview: true,
        in_parallel,
        ..Loader::default()
    };
    load_root(source, Some(file), base, source_root, loader)
}

pub fn resolve_preview_resource(
    file: &Path,
    source_root: &Path,
    raw: &str,
    span: Span,
) -> Result<PathBuf> {
    let (base, path) = Loader::resource_path(file, raw, true, "run-file", span)?;
    let (target, _) = resolve_input(base, &path, source_root, "source root", |message| {
        Error::validate(format!("run-file '{raw}': {message}"), Some(span))
    })?;
    Ok(target)
}

type ChildCheck<'a> = dyn FnMut(&Path, &Program) -> Result<()> + 'a;

/// Validate the root and additionally inspect each resolved resource workflow
/// with its own local and imported agents, without executing any steps.
pub fn check_source_with_children(
    source: &str,
    path: &Path,
    workspace: &Path,
    codex: bool,
    mut check_child: impl FnMut(&Path, &Program) -> Result<()>,
) -> Result<Program> {
    let loader = Loader {
        codex: Some(codex),
        check_child: Some(&mut check_child),
        ..Loader::default()
    };
    Ok(load_root(source, Some(path), Some(workspace), None, loader)?.program)
}

#[derive(Default)]
struct Loader<'a> {
    journal: Option<&'a crate::journal::Journal>,
    snapshots_only: bool,
    preview: bool,
    check_child: Option<&'a mut ChildCheck<'a>>,
    dependencies: BTreeMap<PathBuf, Dependency>,
    python_dirs: HashMap<PathBuf, Vec<PathBuf>>,
    // Depth, source root and program workspace are part of the key so cached
    // libraries cannot leak a different resolution context.
    libraries: HashMap<(PathBuf, usize, PathBuf, PathBuf), Unit>,
    stack: Vec<PathBuf>,
    active_run_files: Vec<(PathBuf, Option<bool>)>,
    // Inherit the caller's parallel context through nested run-file resources.
    in_parallel: bool,
    codex: Option<bool>,
}

fn absolute(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(env::current_dir()
            .map_err(|e| Error::validate(format!("cannot resolve path: {e}"), None))?
            .join(path))
    }
}

fn canonical_dir_or_self(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) fn load(source: &str, path: Option<&Path>, codex: Option<bool>) -> Result<Program> {
    load_with_workspace(source, path, None, codex)
}

pub(crate) fn load_with_workspace(
    source: &str,
    path: Option<&Path>,
    base_workspace: Option<&Path>,
    codex: Option<bool>,
) -> Result<Program> {
    load_tracked(source, path, base_workspace, codex, None)
}

pub(crate) fn load_tracked(
    source: &str,
    path: Option<&Path>,
    base_workspace: Option<&Path>,
    codex: Option<bool>,
    journal: Option<&crate::journal::Journal>,
) -> Result<Program> {
    let loader = Loader {
        codex,
        journal,
        snapshots_only: journal.is_some_and(|j| j.has_snapshots()),
        ..Loader::default()
    };
    Ok(load_root(source, path, base_workspace, None, loader)?.program)
}

/// Loads a child source with an explicit program workspace base and source
/// root, preserving the context rules used by runtime run-file loading.
pub(crate) fn load_tracked_in(
    source: &str,
    path: &Path,
    program_base: &Path,
    source_root: &Path,
    in_parallel: bool,
    codex: bool,
    journal: Option<&crate::journal::Journal>,
) -> Result<Program> {
    let mut loader = Loader {
        journal,
        in_parallel,
        codex: Some(codex),
        ..Loader::default()
    };
    // The interpreter already resolved the child, possibly from a snapshot.
    let canonical = if journal.is_some_and(|j| j.has_snapshots()) {
        path.to_owned()
    } else {
        canonical_dir_or_self(path)
    };
    let result = loader
        .unit(source, Some(&canonical), program_base, source_root, true, 0)
        .map_err(|error| at(path, error));
    let dependencies: Vec<_> = loader.dependencies.into_values().collect();
    if let Some(journal) = journal {
        journal.ensure_dependencies(&dependencies)?;
    }
    let mut program = result?.program;
    program.dependencies = dependencies;
    Ok(program)
}

fn load_root(
    source: &str,
    path: Option<&Path>,
    base_workspace: Option<&Path>,
    source_root_override: Option<&Path>,
    mut loader: Loader<'_>,
) -> Result<Unit> {
    let display_file = path.map(absolute).transpose()?;
    let base = absolute(base_workspace.unwrap_or(Path::new(".")))?;
    let base = if loader.snapshots_only {
        base
    } else {
        canonical_dir_or_self(&base)
    };
    let (file, source_root) = match &display_file {
        // Restoration supplies the saved text and canonical logical root.
        Some(file) if loader.snapshots_only => {
            let root = file.parent().unwrap_or(&base).to_owned();
            (Some(file.clone()), root)
        }
        Some(file) => {
            let canonical = canonical_dir_or_self(file);
            let root = match source_root_override {
                Some(root) => canonical_dir_or_self(root),
                None => canonical
                    .parent()
                    .map(canonical_dir_or_self)
                    .unwrap_or_else(|| base.clone()),
            };
            (Some(canonical), root)
        }
        None => (None, base.clone()),
    };
    let result = loader
        .unit(source, file.as_deref(), &base, &source_root, false, 0)
        .map_err(|error| match &display_file {
            Some(file) => at(file, error),
            None => error,
        });
    let dependencies: Vec<_> = loader.dependencies.into_values().collect();
    if let Some(journal) = loader.journal.filter(|_| !loader.snapshots_only) {
        journal.ensure_dependencies(&dependencies)?;
    }
    let mut unit = result?;
    unit.program.dependencies = dependencies;
    Ok(unit)
}

fn location(file: &Path, span: Span) -> String {
    format!("{}:{}:{}", file.display(), span.line, span.col)
}

fn at(file: &Path, mut error: Error) -> Error {
    let span = error.span.unwrap_or(Span::new(0, 0, 1, 1));
    error.message = format!("{}: {}", location(file, span), error.message);
    error
}

fn resolve_input(
    base: &Path,
    path: &Path,
    root: &Path,
    boundary: &str,
    error: impl Fn(&str) -> Error,
) -> Result<(PathBuf, PathBuf)> {
    let root = root
        .canonicalize()
        .map_err(|e| error(&format!("cannot resolve {boundary}: {e}")))?;
    let target = checked_path(base, path, &root, MissingPath::Reject, boundary, &error)?;
    if !target.is_file() {
        return Err(error("expected a regular file"));
    }
    Ok((target, root))
}

impl Loader<'_> {
    fn snapshot(&self, path: &Path) -> Result<Option<Dependency>> {
        let Some(journal) = self.journal else {
            return Ok(None);
        };
        let Some((target, bytes)) = journal.snapshot_source(path)? else {
            return Ok(None);
        };
        let text = String::from_utf8(bytes).map_err(|e| {
            Error::validate(
                format!("cannot read UTF-8 snapshot '{}': {e}", path.display()),
                None,
            )
        })?;
        Ok(Some(Dependency {
            path: path.to_owned(),
            target,
            text,
            python_modules: None,
        }))
    }

    fn dependency(
        &mut self,
        base: &Path,
        path: &Path,
        root: &Path,
        boundary: &str,
        error: impl Fn(&str) -> Error,
    ) -> Result<(PathBuf, PathBuf)> {
        // A lexical key can be used under different source roots. Check the
        // recorded target in this context, never against a live symlink.
        if let Some(input) = self.snapshot(path)? {
            if !input.target.starts_with(root)
                || input
                    .target
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
            {
                return Err(error(&format!("resolves outside the {boundary}")));
            }
            let target = input.target.clone();
            self.dependencies.entry(input.path.clone()).or_insert(input);
            return Ok((target, root.to_owned()));
        }
        if self.snapshots_only {
            return Err(error("missing source snapshot"));
        }
        let (target, root) = resolve_input(base, path, root, boundary, &error)?;
        if !self.dependencies.contains_key(path) {
            // A new child can introduce a different spelling of a frozen input.
            // Register the lexical key without reading a newer version of it.
            let saved = if target != path {
                self.snapshot(&target)?
            } else {
                None
            };
            let text = match saved {
                Some(input) if input.target == target => input.text,
                Some(_) => return Err(error("source snapshot target changed")),
                None => fs::read_to_string(&target)
                    .map_err(|e| error(&format!("cannot read UTF-8 file: {e}")))?,
            };
            self.dependencies.insert(
                path.to_owned(),
                Dependency {
                    path: path.to_owned(),
                    target: target.clone(),
                    text,
                    python_modules: None,
                },
            );
        }
        Ok((target, root))
    }

    fn resource_path<'a>(
        file: &'a Path,
        raw: &str,
        require_dfl: bool,
        label: &str,
        span: Span,
    ) -> Result<(&'a Path, PathBuf)> {
        let error =
            |message: &str| Error::validate(format!("{label} '{raw}': {message}"), Some(span));
        let relative = Path::new(raw);
        if raw.trim().is_empty()
            || !relative.is_relative()
            || raw.starts_with('/')
            || raw.starts_with('\\')
            || raw.starts_with('~')
            || raw.contains('~')
            || raw.contains("{{")
            || raw.contains('\0')
        {
            return Err(error(
                "expected a nonempty relative path without '~' or templates",
            ));
        }
        if require_dfl && relative.extension() != Some(OsStr::new("dfl")) {
            return Err(error("expected a .dfl file"));
        }
        let base = file
            .parent()
            .ok_or_else(|| error("source has no parent directory"))?;
        Ok((base, base.join(relative)))
    }

    fn resource_input(
        &mut self,
        file: Option<&Path>,
        source_root: &Path,
        raw: &str,
        require_dfl: bool,
        label: &str,
        span: Span,
    ) -> Result<(PathBuf, PathBuf)> {
        let Some(file) = file else {
            return Err(Error::validate(
                format!(
                    "resource '#\"{raw}\"': a source file is required to resolve resource locators"
                ),
                Some(span),
            ));
        };
        let (base, path) = Self::resource_path(file, raw, require_dfl, label, span)?;
        let (canonical, _) =
            self.dependency(base, &path, source_root, "source root", |message| {
                Error::validate(format!("{label} '{raw}': {message}"), Some(span))
            })?;
        Ok((path, canonical))
    }

    fn python_dependencies(&mut self, dir: &Path, root: &Path, span: Span) -> Result<Vec<PathBuf>> {
        if let Some(paths) = self.python_dirs.get(dir) {
            return Ok(paths.clone());
        }
        let mut paths = Vec::new();
        let error = |e: std::io::Error| {
            Error::validate(
                format!("run-script: cannot inspect '{}': {e}", dir.display()),
                Some(span),
            )
        };
        for entry in fs::read_dir(dir).map_err(error)? {
            let entry = entry.map_err(error)?;
            let kind = entry.file_type().map_err(error)?;
            let path = entry.path();
            if kind.is_dir() {
                match path.join("__init__.py").symlink_metadata() {
                    Ok(meta) if meta.is_file() => {
                        paths.extend(self.python_dependencies(&path, root, span)?)
                    }
                    Ok(_) => (),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                    Err(e) => return Err(error(e)),
                }
            } else if kind.is_file() && path.extension() == Some(OsStr::new("py")) {
                let error = |message: &str| {
                    Error::validate(
                        format!("run-script '{}': {message}", path.display()),
                        Some(span),
                    )
                };
                if path.to_str().is_none() {
                    return Err(error("expected a UTF-8 path"));
                }
                self.dependency(dir, &path, root, "source root", error)?;
                paths.push(path);
            }
        }
        paths.sort();
        self.python_dirs.insert(dir.to_owned(), paths.clone());
        Ok(paths)
    }

    fn workspace_input(
        &mut self,
        program_workspace: &Path,
        raw: &str,
        require_dfl: bool,
        label: &str,
        span: Span,
    ) -> Result<(PathBuf, PathBuf, PathBuf)> {
        let error =
            |message: &str| Error::validate(format!("{label} '{raw}': {message}"), Some(span));
        let relative = Path::new(raw);
        if raw.trim().is_empty()
            || !relative.is_relative()
            || raw.starts_with('/')
            || raw.starts_with('\\')
            || raw.starts_with('~')
            || raw.contains('~')
            || has_parent_component(raw)
            || raw.contains("{{")
            || raw.contains('\0')
        {
            return Err(error(
                "expected a nonempty relative path without '..', '~' or templates",
            ));
        }
        if require_dfl && relative.extension() != Some(OsStr::new("dfl")) {
            return Err(error("expected a .dfl file"));
        }
        // Runtime children inherit the resolved workspace. Use that same
        // base at launch, preserving aliases inside it (including the file).
        let root = canonical_dir_or_self(program_workspace);
        let path = root.join(relative);
        let (canonical, base) = self.dependency(&root, &path, &root, "program workspace", error)?;
        Ok((path, canonical, base))
    }

    fn resolve_stmt_targets(
        &mut self,
        stmt: &mut Stmt,
        file: Option<&Path>,
        source_root: &Path,
        program_workspace: &Path,
        run_depth: usize,
    ) -> Result<()> {
        let parallel = matches!(stmt.kind, StmtKind::Parallel { .. });
        match &mut stmt.kind {
            StmtKind::RunFile {
                target, on_fail, ..
            } => {
                if !self.preview && matches!(target.kind, LocatorKind::Resource(_)) {
                    let raw = target.path().to_string();
                    let span = target.span.unwrap_or(stmt.span);
                    let (dep_path, canonical) =
                        self.resource_input(file, source_root, &raw, true, "run-file", span)?;
                    target.resolved = Some(canonical.clone());
                    if run_depth + 1 > MAX_RUN_FILE_DEPTH {
                        return Err(Error::validate(
                            format!(
                                "run-file: nesting depth limit exceeded ({MAX_RUN_FILE_DEPTH})"
                            ),
                            Some(span),
                        ));
                    }
                    if self
                        .active_run_files
                        .iter()
                        .any(|(path, _)| path == &canonical)
                    {
                        return Err(Error::validate(
                            format!("run-file: recursive inclusion of '{raw}'"),
                            Some(span),
                        ));
                    }
                    let text = self.dependencies[&dep_path].text.clone();
                    let child = self.unit(
                        &text,
                        Some(&canonical),
                        program_workspace,
                        source_root,
                        true,
                        run_depth + 1,
                    );
                    let at_call = |mut error: Error| {
                        error.message = format!("run-file '{raw}': {}", error.message);
                        error.span = Some(span);
                        error
                    };
                    let child = child.map_err(|error| at_call(at(&canonical, error)))?;
                    if child.program.library {
                        return Err(Error::validate(
                            format!("run-file '{raw}': cannot execute a library"),
                            Some(span),
                        ));
                    }
                    if let Some(check) = &mut self.check_child {
                        check(&canonical, &child.program).map_err(at_call)?;
                    }
                }
                if let Some(fallback) = on_fail.as_deref_mut() {
                    self.resolve_stmt_targets(
                        fallback,
                        file,
                        source_root,
                        program_workspace,
                        run_depth,
                    )?;
                }
            }
            StmtKind::RunScript {
                target, on_fail, ..
            } => {
                if let LocatorKind::Resource(_) = &target.kind {
                    let raw = target.path().to_string();
                    let span = target.span.unwrap_or(stmt.span);
                    let (key, canonical) =
                        self.resource_input(file, source_root, &raw, false, "run-script", span)?;
                    // Runtime children can mix new inputs with already frozen scripts.
                    if canonical.extension() == Some(OsStr::new("py"))
                        && !self.snapshots_only
                        && !self
                            .journal
                            .is_some_and(|j| j.has_python_bundle(&canonical))
                    {
                        let modules = self.python_dependencies(
                            canonical.parent().unwrap(),
                            source_root,
                            span,
                        )?;
                        self.dependencies.get_mut(&key).unwrap().python_modules = Some(modules);
                    }
                    target.resolved = Some(canonical);
                }
                if let Some(fallback) = on_fail.as_deref_mut() {
                    self.resolve_stmt_targets(
                        fallback,
                        file,
                        source_root,
                        program_workspace,
                        run_depth,
                    )?;
                }
            }
            StmtKind::Run { on_fail, .. }
            | StmtKind::Validate { on_fail, .. }
            | StmtKind::Shell { on_fail, .. } => {
                if let Some(fallback) = on_fail.as_deref_mut() {
                    self.resolve_stmt_targets(
                        fallback,
                        file,
                        source_root,
                        program_workspace,
                        run_depth,
                    )?;
                }
            }
            StmtKind::Gate {
                on_revise,
                on_reject,
                ..
            } => {
                // Only parse-only roots defer this check. A runtime child also starts at depth 0.
                if self.in_parallel && (self.codex.is_some() || run_depth > 0) {
                    return Err(Error::validate(
                        "parallel: gate is not allowed inside parallel",
                        Some(stmt.span),
                    ));
                }
                for handler in on_revise.iter_mut().chain(on_reject) {
                    self.resolve_stmt_targets(
                        handler,
                        file,
                        source_root,
                        program_workspace,
                        run_depth,
                    )?;
                }
            }
            StmtKind::Log { .. } | StmtKind::Fail { .. } | StmtKind::Return { .. } => {}
            StmtKind::Seq { body } | StmtKind::Parallel { body } => {
                let outer_parallel = self.in_parallel;
                self.in_parallel |= parallel;
                for child in body {
                    self.resolve_stmt_targets(
                        child,
                        file,
                        source_root,
                        program_workspace,
                        run_depth,
                    )?;
                }
                self.in_parallel = outer_parallel;
            }
            StmtKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                self.resolve_stmt_targets(
                    then_branch,
                    file,
                    source_root,
                    program_workspace,
                    run_depth,
                )?;
                if let Some(otherwise) = else_branch.as_deref_mut() {
                    self.resolve_stmt_targets(
                        otherwise,
                        file,
                        source_root,
                        program_workspace,
                        run_depth,
                    )?;
                }
            }
            StmtKind::Until { on_limit, body, .. } => {
                if let Some(limit) = on_limit.as_deref_mut() {
                    self.resolve_stmt_targets(
                        limit,
                        file,
                        source_root,
                        program_workspace,
                        run_depth,
                    )?;
                }
                for child in body {
                    self.resolve_stmt_targets(
                        child,
                        file,
                        source_root,
                        program_workspace,
                        run_depth,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn unit(
        &mut self,
        source: &str,
        file: Option<&Path>,
        program_base: &Path,
        source_root: &Path,
        in_child: bool,
        run_depth: usize,
    ) -> Result<Unit> {
        let file_owned = file.map(Path::to_path_buf);
        let root_owned = source_root.to_path_buf();
        let (mut program, includes) = parse_unit(source, &mut |raw, span| {
            let (path, _) = self.resource_input(
                file_owned.as_deref(),
                &root_owned,
                raw,
                false,
                "resource",
                span,
            )?;
            Ok(self.dependencies[&path].text.clone())
        })?;
        program.source_root = file.map(|_| root_owned);
        let program_workspace = match program.workspace.as_deref() {
            Some(rel) => {
                let path = program_base.join(rel);
                if file.is_some() || !includes.is_empty() {
                    let span = program.span;
                    crate::validate::validate_workspace_path(rel, "dfl :workspace", span)?;
                    // Check the header before using it as an import base, but
                    // let workspace imports require the directory to exist.
                    if let Ok(root) = program_base.canonicalize() {
                        checked_path(
                            program_base,
                            &path,
                            &root,
                            MissingPath::Preserve,
                            "base workspace",
                            |message| {
                                Error::validate(
                                    format!("dfl :workspace '{rel}' {message}"),
                                    Some(span),
                                )
                            },
                        )?;
                    }
                }
                path
            }
            None => program_base.to_path_buf(),
        };
        let pushed_run_file = if !program.library {
            if let Some(file) = file {
                // A resource child shares the entire call chain's execution mode.
                let inherited = self.active_run_files.last().and_then(|(_, mode)| *mode);
                if let (Some(parent), Some(child)) = (inherited, program.isolate) {
                    if parent != child {
                        let (required, caller) = if child { ("#t", "#f") } else { ("#f", "#t") };
                        return Err(Error::validate(
                            format!(
                                ":isolate {required} conflicts with caller's :isolate {caller}"
                            ),
                            Some(program.span),
                        ));
                    }
                }
                self.active_run_files
                    .push((file.to_path_buf(), inherited.or(program.isolate)));
                true
            } else {
                false
            }
        } else {
            false
        };
        let outcome = (|| -> Result<Unit> {
            let mut body = std::mem::take(&mut program.body);
            for stmt in &mut body {
                self.resolve_stmt_targets(stmt, file, source_root, &program_workspace, run_depth)?;
            }
            program.body = body;
            if !self.stack.is_empty() && !program.library {
                return Err(Error::validate(
                    "include requires a :type library file, not a workflow",
                    Some(program.span),
                ));
            }
            let mut origins = Origins::default();
            // Preserve the parse-only API for sources without imports.
            if self.codex.is_none() && !in_child && includes.is_empty() {
                return Ok(Unit { program, origins });
            }
            for agent in &program.agents {
                declare(
                    &mut origins.agents,
                    "agent",
                    file.unwrap_or(Path::new("<source>")),
                    &agent.name,
                    agent.span,
                )?;
            }
            for spec in &program.specs {
                declare(
                    &mut origins.specs,
                    "spec",
                    file.unwrap_or(Path::new("<source>")),
                    &spec.name,
                    spec.span,
                )?;
            }
            if let Some(file) = file {
                self.stack.push(file.to_owned());
            }
            let mut prefixes = HashMap::new();
            for item in includes {
                let (dep_path, target, child_source_root) = match &item.target.kind {
                    LocatorKind::Workspace(raw) => {
                        let (path, target, root) = self.workspace_input(
                            &program_workspace,
                            raw,
                            true,
                            "include",
                            item.span,
                        )?;
                        (path, target, root)
                    }
                    LocatorKind::Resource(raw) => {
                        let (path, target) = self.resource_input(
                            file,
                            source_root,
                            raw,
                            true,
                            "include",
                            item.span,
                        )?;
                        (path, target, source_root.to_path_buf())
                    }
                    LocatorKind::Artifact(_) => {
                        return Err(Error::validate(
                            "include: (artifact ...) locators are not allowed",
                            Some(item.span),
                        ))
                    }
                };
                if let Some(prefix) = &item.prefix {
                    if let Some((previous, span)) =
                        prefixes.insert(prefix.clone(), (target.clone(), item.span))
                    {
                        if previous != target {
                            return Err(Error::validate(
                                format!(
                                    "include prefix '{prefix}' refers to both {} at {} and {}",
                                    previous.display(),
                                    location(file.unwrap_or(Path::new("<source>")), span),
                                    dep_path.display()
                                ),
                                Some(item.span),
                            ));
                        }
                    }
                }
                if self.stack.contains(&target) {
                    return Err(Error::validate(
                        format!("include cycle: {}", dep_path.display()),
                        Some(item.span),
                    ));
                }
                if self.stack.len() > MAX_DEPTH {
                    return Err(Error::validate(
                        format!(
                            "include depth exceeds {MAX_DEPTH} at {}",
                            dep_path.display()
                        ),
                        Some(item.span),
                    ));
                }
                let key = (
                    target.clone(),
                    self.stack.len(),
                    child_source_root.clone(),
                    program_workspace.clone(),
                );
                if !self.libraries.contains_key(&key) {
                    let text = self.dependencies[&dep_path].text.clone();
                    let child = self
                        .unit(
                            &text,
                            Some(&target),
                            &program_workspace,
                            &child_source_root,
                            true,
                            run_depth,
                        )
                        .map_err(|error| {
                            let mut error = at(&dep_path, error);
                            error.message = format!("include {}", error.message);
                            error.span = Some(item.span);
                            error
                        })?;
                    self.libraries.insert(key.clone(), child);
                }
                let child = &self.libraries[&key];
                let origin_file = file.unwrap_or(Path::new("<source>"));
                for agent in &child.program.agents {
                    if let Some(name) = import(
                        &mut origins.agents,
                        "agent",
                        origin_file,
                        &item,
                        &agent.name,
                        &child.origins.agents[&agent.name],
                    )? {
                        let mut imported = agent.clone();
                        imported.import_origin = Some(origins.agents[&name].location.clone());
                        imported.name = name;
                        program.agents.push(imported);
                    }
                }
                for spec in &child.program.specs {
                    if let Some(name) = import(
                        &mut origins.specs,
                        "spec",
                        origin_file,
                        &item,
                        &spec.name,
                        &child.origins.specs[&spec.name],
                    )? {
                        let mut imported = spec.clone();
                        imported.name = name;
                        program.specs.push(imported);
                    }
                }
            }
            if file.is_some() {
                self.stack.pop();
            }
            // A child loses its header and body when imported, so check it even
            // for parse-only callers. Defer Pi-specific compatibility to validate.
            if self.codex.is_some() || in_child {
                validate_with_origins(&program, self.codex.unwrap_or(true), |agent| {
                    origins.agents[&agent.name].location.clone()
                })?;
            }
            Ok(Unit { program, origins })
        })();
        if pushed_run_file {
            self.active_run_files.pop();
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check_source;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = env::temp_dir().join(format!(
                "dfl-loader-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            fs::create_dir(&root).unwrap();
            Self(root.canonicalize().unwrap())
        }

        fn write(&self, path: &str, text: &str) {
            fs::write(self.0.join(path), text).unwrap();
        }

        fn check(&self, source: &str) -> Result<Program> {
            crate::check_source_at_workspace(source, &self.0.join("main.dfl"), &self.0, false)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn python_script_captures_only_modules_and_regular_packages() {
        let f = Fixture::new();
        for dir in ["pkg/sub", "plain", "linked_init"] {
            fs::create_dir_all(f.0.join(dir)).unwrap();
        }
        let expected = [
            "main.py",
            "pkg/__init__.py",
            "pkg/sub/__init__.py",
            "pkg/sub/util.py",
            "tools.py",
        ];
        for path in expected {
            f.write(path, "");
        }
        for path in ["pkg/data.txt", "plain/util.py", "linked_init/util.py"] {
            f.write(path, "");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink("tools.py", f.0.join("alias.py")).unwrap();
            symlink("pkg", f.0.join("alias")).unwrap();
            symlink("../tools.py", f.0.join("linked_init/__init__.py")).unwrap();
        }
        let program = f.check(r#"(dfl 1) (run-script #"main.py")"#).unwrap();
        let paths: Vec<_> = program
            .dependencies
            .iter()
            .map(|d| d.path.clone())
            .collect();
        assert_eq!(paths, expected.map(|path| f.0.join(path)));
    }

    #[test]
    fn restored_resource_child_cannot_import_live_files() {
        let f = Fixture::new();
        f.write("lib.dfl", "(dfl 1 :type library) (agent a)");
        for prefix in ["", "#"] {
            let mut loader = Loader {
                snapshots_only: true,
                ..Loader::default()
            };
            let source = format!(r#"(dfl 1) (include {prefix}"lib.dfl") (return)"#);
            let result = loader.unit(&source, Some(&f.0.join("child.dfl")), &f.0, &f.0, true, 1);
            assert!(result
                .err()
                .unwrap()
                .message
                .contains("missing source snapshot"));
            assert!(loader.dependencies.is_empty());
        }
    }

    #[test]
    fn artifact_prefix_qualifies_resource_agents_and_specs_before_and_after_formatting() {
        let fixture = Fixture::new();
        fixture.write(
            "lib.dfl",
            r#"(dfl 1 :type library)
            (agent writer)
            (spec report :format markdown :title "Report" :sections ((section "Summary")))"#,
        );
        let source = r#"(dfl 1)
            (include (artifact #"lib.dfl"))
            (run artifact.writer "Write the report."
              :writes ((file "report.md" :spec artifact.report)))
            (return (output "artifact.writer"))"#;
        let formatted = crate::format::format_source(source).unwrap();
        for input in [source, formatted.as_str()] {
            let program = fixture.check(input).unwrap();
            assert_eq!(program.agents.len(), 1);
            assert_eq!(program.agents[0].name, "artifact.writer");
            assert_eq!(program.specs.len(), 1);
            assert_eq!(program.specs[0].name, "artifact.report");
        }
    }

    #[test]
    fn spec_imports_stack_deduplicate_and_collide_independently() {
        let fixture = Fixture::new();
        let declarations = r#"(dfl 1 :type library) (spec review :format markdown :title "Review" :sections ((section "Summary")))"#;
        fixture.write("a.dfl", declarations);
        fixture.write("b.dfl", declarations);
        fixture.write(
            "lib.dfl",
            r#"(dfl 1 :type library) (include (docs "a.dfl"))"#,
        );
        let program = fixture.check(r#"(dfl 1) (agent team.docs.review) (include (team "lib.dfl") (team "lib.dfl")) (validate team.docs.review "absent")"#).unwrap();
        assert_eq!(program.specs.len(), 1);
        assert_eq!(program.specs[0].name, "team.docs.review");
        let err = fixture
            .check(r#"(dfl 1) (include "a.dfl" "b.dfl") (return)"#)
            .unwrap_err();
        assert!(err
            .message
            .contains("spec 'review' is declared more than once"));
        assert!(err.message.contains("a.dfl") && err.message.contains("b.dfl"));
    }

    #[test]
    fn library_headers_and_static_text_are_closed() {
        assert!(
            check_source("(dfl 1 :type workflow :hidden #t) (return)")
                .unwrap()
                .hidden
        );
        assert!(
            check_source("(dfl 1 :type library :name \"N\") (agent a)")
                .unwrap()
                .library
        );
        for source in [
            "(dfl 1 :type library)",
            "(dfl 1 :type library) (agent a) (return)",
            "(dfl 1 :hidden #f :type library) (agent a)",
            "(dfl 1 :type library :params ()) (agent a)",
            "(dfl 1 :type library :workspace \".\") (agent a)",
            "(dfl 1 :type library :log-dir \"logs\") (agent a)",
            "(dfl 1 :hidden #t :hidden #f) (return)",
            "(dfl 1 :hidden true) (return)",
            "(dfl 1 :type workflow :type workflow) (return)",
            "(dfl 1 :type \"workflow\") (return)",
            "(dfl 1) (seq (include \"a.dfl\"))",
            "(dfl 1) (return (resource \"a.txt\"))",
        ] {
            assert!(check_source(source).is_err(), "{source}");
        }
        for value in [
            "(concat)",
            "(concat \" \" \"\")",
            "(concat #\"a\" \"\")",
            "(read-file \"a\")",
            "(concat \"ok\" (param \"x\"))",
            "(output \"a\")",
            "(artifact \"a\")",
        ] {
            let source = format!("(dfl 1) (agent a :instructions {value}) (return)");
            assert!(check_source(&source)
                .unwrap_err()
                .message
                .contains(":instructions"));
        }
    }

    #[test]
    fn qualified_outputs_use_symbol_tokens() {
        let f = Fixture::new();
        f.write("a.dfl", "(dfl 1 :type library) (agent .review)");
        f.check(r#"(dfl 1) (include (qa "a.dfl")) (run qa..review "{{output:#t.a}}") (run qa..review "{{output:qa..review}}")"#).unwrap();
        let error = f
            .check(r#"(dfl 1) (include (qa "a.dfl")) (run qa..review "{{output:qa..review}}")"#)
            .unwrap_err();
        assert!(error.message.contains("qa..review"));
    }

    #[test]
    fn reexports_preserve_text_and_output_keys() {
        let f = Fixture::new();
        fs::create_dir(f.0.join("lib")).unwrap();
        f.write("lib/text", "{{untouched}}\r\n");
        f.write(
            "lib/a.dfl",
            r#"(dfl 1 :type library) (agent a :instructions (concat #"text" (concat "(" ")")))"#,
        );
        f.write(
            "left.dfl",
            r#"(dfl 1 :type library) (include #"lib/a.dfl" (qa #"lib/a.dfl"))"#,
        );
        f.write(
            "right.dfl",
            r#"(dfl 1 :type library) (include #"lib/a.dfl")"#,
        );
        let p = f.check(r#"(dfl 1) (run team.qa.a "x") (run team.a "{{output:team.qa.a}} {{output?:team.qa.a}}") (return (output "team.qa.a"))
            (include #"right.dfl" #"left.dfl" (team #"left.dfl") (team #"left.dfl"))"#).unwrap();
        assert_eq!(p.agents.len(), 4);
        assert!(p
            .agents
            .iter()
            .all(|a| a.instructions.as_deref() == Some("{{untouched}}\r\n()")));
        assert_eq!(p.dependencies.len(), 4);
        assert!(p
            .dependencies
            .iter()
            .any(|d| d.path == f.0.join("lib/text") && d.text == "{{untouched}}\r\n"));
        let error = f
            .check(r#"(dfl 1) (include (team #"left.dfl")) (run team.a "{{output:team.qa.a}}")"#)
            .unwrap_err();
        assert!(error.message.contains("team.qa.a"));
    }

    #[test]
    fn collisions_report_both_origins_and_nested_errors_show_the_chain() {
        let f = Fixture::new();
        for name in ["a.dfl", "b.dfl"] {
            f.write(name, "(dfl 1 :type library)\n(agent x)");
        }
        let error = f
            .check(r#"(dfl 1) (include "a.dfl" "b.dfl") (return)"#)
            .unwrap_err();
        assert!(error.message.contains("a.dfl:2:1") && error.message.contains("b.dfl:2:1"));
        let error = f
            .check(r#"(dfl 1) (include (p "a.dfl")) (include (p "b.dfl")) (return)"#)
            .unwrap_err();
        assert!(error.message.contains("prefix 'p'"));
        let error = f
            .check(r#"(dfl 1) (include (p "a.dfl")) (run p.x p.x "x")"#)
            .unwrap_err();
        assert!(error.message.contains("already used") && error.message.contains("a.dfl:2:1"));
        f.write("b.dfl", "(dfl 1 :type library)\n(include \"a.dfl\")");
        f.write(
            "a.dfl",
            "(dfl 1 :type library)\n(agent a :restrictions #\"missing\")",
        );
        let error = f
            .check("(dfl 1)\n(include \"b.dfl\") (return)")
            .unwrap_err();
        for field in [
            "main.dfl:2:",
            "b.dfl:2:",
            "a.dfl:2:",
            ":restrictions",
            "missing",
        ] {
            assert!(error.message.contains(field), "{error}");
        }
    }

    #[test]
    fn depth_counts_edges_even_for_cached_libraries() {
        let f = Fixture::new();
        for i in 1..=16 {
            f.write(
                &format!("{i}.dfl"),
                &format!("(dfl 1 :type library) (include (x \"{}.dfl\"))", i + 1),
            );
        }
        f.write("17.dfl", "(dfl 1 :type library) (agent a)");
        f.check(r#"(dfl 1 :type library) (include "2.dfl")"#)
            .unwrap();
        let error = f
            .check(r#"(dfl 1 :type library) (include "2.dfl" "1.dfl")"#)
            .unwrap_err();
        assert!(error.message.contains("depth exceeds 16"));
        f.write("3.dfl", r#"(dfl 1 :type library) (include (back "2.dfl"))"#);
        let error = f
            .check(r#"(dfl 1 :type library) (include "2.dfl")"#)
            .unwrap_err();
        assert!(error.message.contains("cycle") && error.message.contains("3.dfl"));
    }

    #[cfg(unix)]
    #[test]
    fn retain_lexical_dependencies_but_enforce_canonical_boundaries() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        fs::create_dir(f.0.join("lib")).unwrap();
        f.write(
            "lib/a.dfl",
            r#"(dfl 1 :type library) (agent a :system-prompt #"text")"#,
        );
        f.write("lib/original", "text");
        symlink("original", f.0.join("lib/text")).unwrap();
        symlink("a.dfl", f.0.join("lib/link.dfl")).unwrap();
        let source = r#"(dfl 1) (include #"lib/link.dfl" #"lib/a.dfl") (return)"#;
        let p = f.check(source).unwrap();
        assert_eq!(p.agents.len(), 1);
        for name in ["lib/link.dfl", "lib/a.dfl", "lib/text"] {
            assert!(p.dependencies.iter().any(|d| d.path == f.0.join(name)));
        }
        symlink("lib/a.dfl", f.0.join("alias.dfl")).unwrap();
        f.write("text", "wrong directory");
        for imports in [
            r#"#"alias.dfl" #"lib/a.dfl""#,
            r#"#"lib/a.dfl" #"alias.dfl""#,
        ] {
            let p = f
                .check(&format!("(dfl 1) (include {imports}) (return)"))
                .unwrap();
            assert_eq!(p.agents[0].system_prompt.as_deref(), Some("text"));
        }
        let outside = f.0.with_extension("loader-outside");
        fs::write(&outside, "text").unwrap();
        fs::remove_file(f.0.join("lib/text")).unwrap();
        symlink(&outside, f.0.join("lib/text")).unwrap();
        assert!(f
            .check(source)
            .unwrap_err()
            .message
            .contains("outside the source root"));
        let _ = fs::remove_file(outside);
    }

    #[cfg(unix)]
    #[test]
    fn includes_reject_intermediate_escapes_even_when_the_path_returns_inside() {
        use std::os::unix::fs::symlink;

        let f = Fixture::new();
        let root = f.0.join("root");
        fs::create_dir_all(root.join("lib")).unwrap();
        f.write("root/lib/a.dfl", "(dfl 1 :type library) (agent a)");
        symlink("lib", root.join("internal")).unwrap();
        symlink("..", root.join("up")).unwrap();
        symlink("root/lib/a.dfl", f.0.join("back.dfl")).unwrap();
        symlink("../back.dfl", root.join("chain.dfl")).unwrap();
        let check = |source: &str| {
            crate::check_source_at_workspace(source, &root.join("main.dfl"), &root, false)
        };
        check(r#"(dfl 1) (include "internal/a.dfl" #"internal/a.dfl") (run a "x")"#).unwrap();

        for (prefix, boundary) in [("", "program workspace"), ("#", "source root")] {
            for path in ["up/root/lib/a.dfl", "up/root/lib/missing.dfl", "chain.dfl"] {
                let source = format!(r#"(dfl 1) (include {prefix}"{path}") (return)"#);
                let err = check(&source).unwrap_err();
                assert!(
                    err.message.contains(&format!("outside the {boundary}")),
                    "{source}: {err}"
                );
            }
        }
        let err = check(r#"(dfl 1) (include #"../root/lib/a.dfl") (return)"#).unwrap_err();
        assert!(err.message.contains("outside the source root"), "{err}");
        let err =
            check(r#"(dfl 1 :workspace "up/root") (include "lib/a.dfl") (return)"#).unwrap_err();
        assert!(err.message.contains("outside the base workspace"), "{err}");
    }

    #[test]
    fn workspace_and_resource_includes_follow_source_roots() {
        let f = Fixture::new();
        fs::create_dir_all(f.0.join("work/sub")).unwrap();
        f.write("work/data.txt", "from-work");
        f.write(
            "work/lib.dfl",
            r#"(dfl 1 :type library) (agent a :instructions #"data.txt")"#,
        );
        let p = f
            .check(r#"(dfl 1 :workspace "work") (include "lib.dfl") (run a "x")"#)
            .unwrap();
        assert_eq!(p.agents[0].instructions.as_deref(), Some("from-work"));
        assert!(p
            .dependencies
            .iter()
            .any(|d| d.path == f.0.join("work/data.txt")));

        fs::create_dir_all(f.0.join("shared/sub")).unwrap();
        fs::create_dir_all(f.0.join("common")).unwrap();
        f.write("common/text", "shared-text");
        f.write(
            "shared/sub/lib.dfl",
            r#"(dfl 1 :type library) (agent b :instructions #"../../common/text")"#,
        );
        let p = f
            .check(r#"(dfl 1) (include #"shared/sub/lib.dfl") (run b "x")"#)
            .unwrap();
        assert_eq!(p.agents[0].instructions.as_deref(), Some("shared-text"));
        assert!(p
            .dependencies
            .iter()
            .any(|d| d.target == f.0.join("common/text")));

        f.write("outside-work.txt", "x");
        f.write(
            "work/sub/bad.dfl",
            r#"(dfl 1 :type library) (agent c :instructions #"../../outside-work.txt")"#,
        );
        let error = f
            .check(r#"(dfl 1 :workspace "work") (include "sub/bad.dfl") (run c "x")"#)
            .unwrap_err();
        assert!(error.message.contains("outside the source root"), "{error}");

        let outside = f.0.with_extension("loader-escape.dfl");
        fs::write(&outside, "x").unwrap();
        let relative = format!("../{}", outside.file_name().unwrap().to_string_lossy());
        let error = f
            .check(&format!("(dfl 1) (include #\"{relative}\") (return)"))
            .unwrap_err();
        assert!(error.message.contains("outside the source root"), "{error}");
        let _ = fs::remove_file(outside);
    }

    #[test]
    fn gates_resolve_handlers_and_reject_parallel_resource_children() {
        let f = Fixture::new();
        f.write("cleanup.sh", "exit 0");
        f.write("revise.dfl", "(dfl 1) (return)");
        f.write(
            "review.dfl",
            r#"(dfl 1) (gate review "Check"
            :on-revise (run-file #"revise.dfl") :on-reject (run-script #"cleanup.sh"))"#,
        );
        f.write("child.dfl", r#"(dfl 1) (run-file #"review.dfl")"#);
        let p = f
            .check(r#"(dfl 1) (parallel (log "ok")) (run-file #"child.dfl")"#)
            .unwrap();
        for path in ["revise.dfl", "cleanup.sh"] {
            assert!(p.dependencies.iter().any(|d| d.path == f.0.join(path)));
        }
        let err = f
            .check(r#"(dfl 1) (parallel (run-file #"child.dfl"))"#)
            .unwrap_err();
        assert!(
            err.message.contains("gate is not allowed inside parallel"),
            "{err}"
        );
    }

    #[test]
    fn resource_children_inherit_isolation_through_unspecified_headers() {
        let fixture = Fixture::new();
        fixture.write("middle.dfl", r#"(dfl 1) (run-file #"leaf.dfl")"#);
        fixture.write("leaf.dfl", "(dfl 1 :isolate #t) (return)");
        for header in ["", ":isolate #t", ":isolate #f"] {
            let result = fixture.check(&format!(r#"(dfl 1 {header}) (run-file #"middle.dfl")"#));
            if header == ":isolate #f" {
                let error = result.unwrap_err();
                assert!(error.message.contains("leaf.dfl"));
                assert!(error.message.contains(":isolate #t conflicts"));
            } else {
                result.unwrap();
            }
        }
    }

    #[test]
    fn resources_require_a_source_file_and_resolve_static_targets() {
        let error =
            crate::check_source(r#"(dfl 1) (agent a :instructions #"x") (return)"#).unwrap_err();
        assert!(error.message.contains("source file"), "{error}");
        let error = crate::check_source(r#"(dfl 1) (include #"lib.dfl") (return)"#).unwrap_err();
        assert!(error.message.contains("source file"), "{error}");

        let f = Fixture::new();
        fs::create_dir(f.0.join("scripts")).unwrap();
        f.write("scripts/run.sh", "#!/bin/sh\nexit 0\n");
        let p = f
            .check(r#"(dfl 1) (run-script result #"scripts/run.sh" :args ("a"))"#)
            .unwrap();
        let StmtKind::RunScript { target, .. } = &p.body[0].kind else {
            panic!("expected run-script");
        };
        assert_eq!(
            target.resolved.as_deref(),
            Some(f.0.join("scripts/run.sh").as_path())
        );
        assert!(p
            .dependencies
            .iter()
            .any(|d| d.path == f.0.join("scripts/run.sh")));

        f.write("child.dfl", "(dfl 1)\n(return \"ok\")\n");
        f.check(r#"(dfl 1) (run-file #"scripts/../child.dfl")"#)
            .unwrap();
        let p = f
            .check(r#"(dfl 1) (run-file result #"child.dfl") (return (output "result"))"#)
            .unwrap();
        let StmtKind::RunFile { target, .. } = &p.body[0].kind else {
            panic!("expected run-file");
        };
        assert_eq!(
            target.resolved.as_deref(),
            Some(f.0.join("child.dfl").as_path())
        );
        assert!(p
            .dependencies
            .iter()
            .any(|d| d.path == f.0.join("child.dfl")));

        f.write("bad.dfl", "(dfl 1 :type library) (agent a)");
        let error = f.check(r#"(dfl 1) (run-file #"bad.dfl")"#).unwrap_err();
        assert!(error.message.contains("library"), "{error}");

        f.write("old.dfl", "(dfl 0) (return)");
        let error = f.check(r#"(dfl 1) (run-file #"old.dfl")"#).unwrap_err();
        assert!(error.message.contains("(dfl 1)"), "{error}");

        let outside = f.0.with_extension("loader-script-outside");
        fs::write(&outside, "#!/bin/sh\n").unwrap();
        let relative = format!("../{}", outside.file_name().unwrap().to_string_lossy());
        let error = f
            .check(&format!("(dfl 1) (run-script #\"{relative}\")"))
            .unwrap_err();
        assert!(error.message.contains("outside the source root"), "{error}");
        let _ = fs::remove_file(outside);
    }
}
