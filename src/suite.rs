//! Declarative workflow tests. Only the runner is replaced, not the interpreter.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::ast::{is_valid_param_name, AgentSpec, Params, Program};
use crate::interp::{self, resolve_in_workspace, AgentRunner, BashRequest, RunDirs, ScriptRequest};
use crate::report::{self, OutputFormat};
use crate::sexp::{self, Sexp, SexpKind};
use crate::{Error, Result};

struct Case {
    name: String,
    workflow: PathBuf,
    source: String,
    params: Params,
    fixtures: Vec<File>,
    mocks: BTreeMap<String, Mock>,
    failure: bool,
    checks: Vec<Check>,
}
struct File {
    artifact: bool,
    path: String,
    contents: String,
}
struct Mock {
    response: Response,
    writes: Vec<File>,
}
enum Response {
    Repeat(String),
    Sequence(Vec<String>),
    Error(String),
}
enum Check {
    Calls(String, usize),
    Order(Vec<String>),
    Return(String),
    Error(String),
    Artifact(String, String),
}

fn invalid(form: &Sexp, message: impl Into<String>) -> Error {
    Error::validate(message, Some(form.span))
}
fn list(form: &Sexp) -> Result<&[Sexp]> {
    match &form.kind {
        SexpKind::List(items) => Ok(items),
        _ => Err(invalid(form, "expected a list")),
    }
}
fn string(form: &Sexp) -> Result<String> {
    match &form.kind {
        SexpKind::String(value) => Ok(value.clone()),
        _ => Err(invalid(form, "expected a string")),
    }
}
fn key(form: &Sexp) -> Result<String> {
    match &form.kind {
        SexpKind::String(value) | SexpKind::Symbol(value) if !value.is_empty() => Ok(value.clone()),
        _ => Err(invalid(form, "expected a call key")),
    }
}
fn path(form: &Sexp) -> Result<String> {
    let value = string(form)?;
    if value.trim().is_empty() || value.contains('\0') || value.contains("{{") {
        return Err(invalid(form, "expected a nonempty literal relative path"));
    }
    crate::validate::validate_artifact_path(&value, "test path", form.span)?;
    Ok(value)
}
fn write_spec(form: &Sexp) -> Result<File> {
    let [target, contents] = list(form)? else {
        return Err(invalid(form, "expected (path \"contents\")"));
    };
    let (artifact, target) = match &target.kind {
        SexpKind::List(items) => match items.as_slice() {
            [head, p] if head.symbol() == Some("artifact") => (true, p),
            _ => return Err(invalid(target, "expected (artifact \"path\")")),
        },
        _ => (false, target),
    };
    Ok(File {
        artifact,
        path: path(target)?,
        contents: string(contents)?,
    })
}
// Reserve the shell namespaces without restricting workflow agent names.
fn agent_key(name: &str) -> String {
    if name == "shell"
        || name.starts_with("shell:")
        || name == "run-script"
        || name.starts_with("run-script:")
        || name.starts_with("agent:")
    {
        format!("agent:{name}")
    } else {
        name.to_owned()
    }
}
fn mock(form: &Sexp, namespace: Option<&str>, args: &[Sexp]) -> Result<(String, Mock)> {
    let (name, args) = match args {
        [first, rest @ ..] if first.symbol().is_some() => {
            let id = first.symbol().unwrap();
            let name = match namespace {
                Some(namespace) => {
                    if !is_valid_param_name(id) {
                        return Err(invalid(first, format!("invalid {namespace} output name")));
                    }
                    format!("{namespace}:{id}")
                }
                None => agent_key(id),
            };
            (name, rest)
        }
        _ if namespace.is_some() => (namespace.unwrap().to_string(), args),
        _ => return Err(invalid(form, "mock requires an agent name")),
    };
    let [kind, value, rest @ ..] = args else {
        return Err(invalid(form, "missing mock response"));
    };
    let response = match kind.keyword() {
        Some("output") => Response::Repeat(string(value)?),
        Some("outputs") if !list(value)?.is_empty() => {
            Response::Sequence(list(value)?.iter().map(string).collect::<Result<_>>()?)
        }
        Some("error") => Response::Error(string(value)?),
        _ => {
            return Err(invalid(
                kind,
                "expected :output, nonempty :outputs or :error",
            ))
        }
    };
    let writes = match rest {
        [] => Vec::new(),
        [k, v] if k.keyword() == Some("writes") && !matches!(response, Response::Error(_)) => {
            list(v)?.iter().map(write_spec).collect::<Result<_>>()?
        }
        _ => {
            return Err(invalid(
                form,
                "only :writes can follow a successful mock response",
            ))
        }
    };
    Ok((name, Mock { response, writes }))
}
fn expectation(form: &Sexp, args: &[Sexp]) -> Result<Check> {
    match args {
        [k, id, n] if k.keyword() == Some("calls") => {
            if let SexpKind::Int(count) = n.kind {
                if let Ok(count) = usize::try_from(count) {
                    return Ok(Check::Calls(key(id)?, count));
                }
            }
            Err(invalid(n, "expected a nonnegative call count"))
        }
        [k, v] if k.keyword() == Some("order") => Ok(Check::Order(
            list(v)?.iter().map(key).collect::<Result<_>>()?,
        )),
        [k, v] if k.keyword() == Some("return") => Ok(Check::Return(string(v)?)),
        [k, v] if k.keyword() == Some("error") && !string(v)?.is_empty() => {
            Ok(Check::Error(string(v)?))
        }
        [k, p, v] if k.keyword() == Some("artifact") => Ok(Check::Artifact(path(p)?, string(v)?)),
        _ => Err(invalid(
            form,
            "invalid expectation: use :status, :calls, :order, :return, :error or :artifact",
        )),
    }
}
fn user_tests() -> Option<PathBuf> {
    crate::workflows::global_workflows_dir().map(|dir| dir.with_file_name("tests"))
}

fn workflow_path(base: &Path, target: &Sexp) -> Result<PathBuf> {
    let name = path(target)?;
    let local = resolve_in_workspace(base, &name, Some(target.span))?;
    if local.try_exists().map_err(|e| io(&local, e))? {
        return Ok(local);
    }

    // Classify explicit files the same way as discovered suites, including check.
    let home = user_tests();
    let user_suite = home
        .as_ref()
        .and_then(|root| root.canonicalize().ok())
        .is_some_and(|root| base.starts_with(root));
    // An explicit suite may belong to a different project than the current one.
    let project = base
        .ancestors()
        .find(|dir| dir.ends_with(".dfl/tests"))
        .map(|dir| dir.with_file_name("workflows"))
        .unwrap_or_else(|| PathBuf::from(".dfl/workflows"));
    let roots = (!user_suite)
        .then_some(project)
        .into_iter()
        .chain(home.map(|root| root.with_file_name("workflows")));
    for root in roots {
        if !directory_exists(&root)? {
            continue;
        }
        let candidate = resolve_in_workspace(&root, &name, Some(target.span))?;
        if candidate.try_exists().map_err(|e| io(&candidate, e))? {
            return Ok(candidate);
        }
    }
    Err(invalid(target,format!("workflow '{name}' not found beside the suite or in the applicable .dfl/workflows directories")))
}

fn parse_case(form: &Sexp, base: &Path) -> Result<Case> {
    let [head, title, option, target, mut_body @ ..] = list(form)? else {
        return Err(invalid(
            form,
            "expected (test \"name\" :workflow \"file.dfl\" ...)",
        ));
    };
    let name = string(title)?;
    if head.symbol() != Some("test")
        || name.trim().is_empty()
        || name.chars().any(char::is_control)
        || option.keyword() != Some("workflow")
    {
        return Err(invalid(
            form,
            "expected (test \"name\" :workflow \"file.dfl\" ...)",
        ));
    }
    let workflow = workflow_path(base, target)?;
    if !workflow.extension().is_some_and(|ext| ext == "dfl") || !workflow.is_file() {
        return Err(invalid(
            target,
            format!("expected a regular .dfl workflow: {}", workflow.display()),
        ));
    }
    let source = read(&workflow)?;
    let mut params = Params::new();
    let mut body = mut_body;
    if let [k, v, rest @ ..] = body {
        if k.keyword() == Some("params") {
            for item in list(v)? {
                let [id, value] = list(item)? else {
                    return Err(invalid(item, "expected (name \"value\")"));
                };
                let id = id
                    .symbol()
                    .filter(|s| is_valid_param_name(s))
                    .ok_or_else(|| invalid(id, "invalid parameter name"))?;
                if params.insert(id.into(), string(value)?).is_some() {
                    return Err(invalid(item, "duplicate parameter"));
                }
            }
            body = rest;
        }
    }
    let mut mocks = BTreeMap::new();
    let mut fixtures = Vec::new();
    let mut checks = Vec::new();
    let mut status = None;
    for item in body {
        let [kind, args @ ..] = list(item)? else {
            return Err(invalid(item, "empty test clause"));
        };
        match (kind.symbol(), args) {
            (Some("fixture"), [p, v]) => fixtures.push(File {
                artifact: false,
                path: path(p)?,
                contents: string(v)?,
            }),
            (Some("mock" | "mock-shell" | "mock-script"), _) => {
                let namespace = match kind.symbol() {
                    Some("mock-shell") => Some("shell"),
                    Some("mock-script") => Some("run-script"),
                    _ => None,
                };
                let (name, value) = mock(item, namespace, args)?;
                if mocks.insert(name.clone(), value).is_some() {
                    return Err(invalid(item, format!("duplicate mock '{name}'")));
                }
            }
            (Some("expect"), [k, v]) if k.keyword() == Some("status") => {
                if status.is_some() {
                    return Err(invalid(item, "duplicate :status"));
                }
                status = Some(match v.symbol() {
                    Some("success") => false,
                    Some("failure") => true,
                    _ => return Err(invalid(v, "expected success or failure")),
                });
            }
            (Some("expect"), _) => checks.push(expectation(item, args)?),
            _ => {
                return Err(invalid(
                    item,
                    "expected fixture, mock, mock-shell, mock-script or expect",
                ))
            }
        }
    }
    if checks.is_empty() && status.is_none() {
        return Err(invalid(form, "test requires at least one expectation"));
    }
    let error = checks.iter().any(|c| matches!(c, Check::Error(_)));
    let failure = status.unwrap_or(error);
    if (error && !failure) || (failure && checks.iter().any(|c| matches!(c, Check::Return(_)))) {
        return Err(invalid(
            form,
            "conflicting status, error or return expectations",
        ));
    }
    let workspace = temp_base()?;
    let validated = (|| -> Result<()> {
        for file in &fixtures {
            file.write(&workspace)?;
        }
        let program = load_case_program(&source, &workflow, &workspace)?;
        if program.library {
            return Err(invalid(target, "a test cannot run a library"));
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&workspace);
    validated?;
    Ok(Case {
        name,
        workflow,
        source,
        params,
        fixtures,
        mocks,
        failure,
        checks,
    })
}

fn header(form: &Sexp) -> bool {
    matches!(list(form),Ok([a,b,c,d]) if a.symbol()==Some("dfl") && b.kind==SexpKind::Int(1) && c.keyword()==Some("type") && d.symbol()==Some("test"))
}
pub fn is_suite(source: &str) -> bool {
    source.contains(":type")
        && sexp::parse(source).is_ok_and(|forms| forms.first().is_some_and(header))
}
fn parse(forms: &[Sexp], file: &Path) -> Result<Vec<Case>> {
    if !forms.first().is_some_and(header) || forms.len() < 2 {
        return Err(Error::parse(
            "expected (dfl 1 :type test) and at least one test",
            forms.first().map(|f| f.span),
        ));
    }
    let base = file.canonicalize().map_err(|e| io(file, e))?;
    let mut names = BTreeSet::new();
    forms[1..]
        .iter()
        .map(|form| {
            let case = parse_case(form, base.parent().unwrap())?;
            if !names.insert(case.name.clone()) {
                return Err(invalid(form, format!("duplicate test '{}'", case.name)));
            }
            Ok(case)
        })
        .collect()
}
pub fn check(source: &str, file: &Path) -> Result<usize> {
    Ok(parse(&sexp::parse(source)?, file)?.len())
}
fn io(path: &Path, e: std::io::Error) -> Error {
    Error::runtime(format!("{}: {e}", path.display()), None)
}
fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|e| io(path, e))
}

impl File {
    fn write(&self, base: &Path) -> Result<()> {
        let file = resolve_in_workspace(base, &self.path, None)?;
        fs::create_dir_all(file.parent().unwrap())
            .and_then(|_| fs::write(&file, &self.contents))
            .map_err(|e| io(&file, e))
    }
}

#[derive(Default)]
struct Trace {
    calls: Vec<String>,
    counts: BTreeMap<String, usize>,
    // Harness errors cannot be swallowed by a workflow's :on-fail handler.
    fault: Option<Error>,
}
struct Runner<'a> {
    mocks: &'a BTreeMap<String, Mock>,
    dirs: OnceLock<RunDirs>,
    trace: Mutex<Trace>,
}
impl Runner<'_> {
    fn call(&self, key: &str, workspace: &Path) -> Result<String> {
        let mut trace = self.trace.lock().unwrap();
        if let Some(err) = &trace.fault {
            return Err(err.clone());
        }
        trace.calls.push(key.into());
        let count = trace.counts.entry(key.into()).or_default();
        *count += 1;
        let index = *count - 1;
        let answer = (|| {
            let mock = self
                .mocks
                .get(key)
                .ok_or_else(|| Error::runtime(format!("missing mock for '{key}'"), None))?;
            let output = match &mock.response {
                Response::Repeat(text) => text,
                Response::Sequence(values) => values.get(index).ok_or_else(|| {
                    Error::runtime(
                        format!("mock '{key}' exhausted on call {}", index + 1),
                        None,
                    )
                })?,
                Response::Error(message) => return Ok(Err(Error::runtime(message, None))),
            };
            for write in &mock.writes {
                write.write(if write.artifact {
                    &self.dirs.get().unwrap().artifacts_dir
                } else {
                    workspace
                })?;
            }
            Ok(Ok(output.clone()))
        })();
        answer.map_err(|err: Error| {
            trace.fault = Some(err.clone());
            err
        })?
    }
}
impl AgentRunner for Runner<'_> {
    fn is_mock(&self) -> bool {
        true
    }
    fn configure_run(&self, dirs: &RunDirs) {
        let _ = self.dirs.set(dirs.clone());
    }
    fn output_format(&self) -> OutputFormat {
        OutputFormat::Exec
    }
    fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<Option<String>> {
        self.call(&agent_key(&agent.name), workspace).map(Some)
    }
    fn run_bash(&self, request: &BashRequest<'_>) -> Result<Option<Vec<u8>>> {
        let key = request
            .name
            .map_or_else(|| "shell".into(), |name| format!("shell:{name}"));
        let text = self.call(&key, request.workspace)?;
        Ok(request.name.map(|_| text.into_bytes()))
    }
    fn run_script(&self, request: &ScriptRequest<'_>) -> Result<Option<Vec<u8>>> {
        let key = request
            .name
            .map_or_else(|| "run-script".into(), |name| format!("run-script:{name}"));
        let text = self.call(&key, request.workspace)?;
        Ok(request.name.map(|_| text.into_bytes()))
    }
}

fn compare<T: std::fmt::Debug + PartialEq>(label: &str, expected: T, actual: T) -> Result<()> {
    if expected == actual {
        Ok(())
    } else {
        Err(Error::runtime(
            format!("{label}: expected {expected:?}, got {actual:?}"),
            None,
        ))
    }
}
impl Case {
    fn execute(&self, base: &Path) -> Result<()> {
        for file in &self.fixtures {
            file.write(base)?;
        }
        let program = load_case_program(&self.source, &self.workflow, base)?;
        let mut runner = Runner {
            mocks: &self.mocks,
            dirs: OnceLock::new(),
            trace: Mutex::default(),
        };
        let result = interp::run_program_from_file_with_config_and_params_captured(
            &program,
            base,
            &mut runner,
            &self.params,
            &self.workflow,
            &Default::default(),
            &Default::default(),
        );
        let trace = runner.trace.into_inner().unwrap();
        if let Some(err) = trace.fault {
            return Err(err);
        }
        match (&result, self.failure) {
            (Err(err), false) => return Err(err.clone()),
            (Ok(_), true) => {
                return Err(Error::runtime(
                    "expected workflow failure, got success",
                    None,
                ))
            }
            _ => {}
        }
        for check in &self.checks {
            match check {
                Check::Calls(key, n) => compare(
                    &format!("calls to '{key}'"),
                    *n,
                    trace.counts.get(key).copied().unwrap_or_default(),
                )?,
                Check::Order(keys) => compare("call order", keys, &trace.calls)?,
                Check::Return(expected) => compare(
                    "return",
                    Some(expected),
                    result.as_ref().ok().and_then(Option::as_ref),
                )?,
                Check::Error(text) => {
                    let err = result.as_ref().unwrap_err();
                    if !err.message.contains(text) {
                        return Err(Error::runtime(
                            format!("expected error containing {text:?}, got {err}"),
                            None,
                        ));
                    }
                }
                Check::Artifact(name, expected) => {
                    let dirs = runner.dirs.get().ok_or_else(|| {
                        Error::runtime("workflow did not create an artifact directory", None)
                    })?;
                    let actual = read(&resolve_in_workspace(&dirs.artifacts_dir, name, None)?)?;
                    compare(&format!("artifact '{name}'"), expected, &actual)?;
                }
            }
        }
        Ok(())
    }
    fn run(&self) -> Result<()> {
        let base = temp_base()?;
        let result = self.execute(&base);
        fs::remove_dir_all(&base).map_err(|e| io(&base, e))?;
        result
    }
}

fn temp_base() -> Result<PathBuf> {
    let base = std::env::temp_dir().join(format!("dfl-test-{}", interp::new_run_id()));
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&base).map_err(|e| io(&base, e))?;
    Ok(base)
}

fn load_case_program(source: &str, workflow: &Path, workspace: &Path) -> Result<Program> {
    crate::check_source_at_workspace(source, workflow, workspace, false).map_err(|mut err| {
        err.message = format!("{}: {}", workflow.display(), err.message);
        err
    })
}

// Neither .dfl nor the selected tests/workflows root may redirect lookup.
fn directory_exists(root: &Path) -> Result<bool> {
    for dir in [root.parent().unwrap(), root] {
        let meta = match fs::symlink_metadata(dir) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(io(dir, err)),
        };
        if !meta.is_dir() {
            return Err(Error::runtime(
                format!(
                    "expected a directory, not a file or symlink: {}",
                    dir.display()
                ),
                None,
            ));
        }
    }
    Ok(true)
}

fn suite_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut pending = vec![root.to_owned()];
    let mut files = Vec::new();
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| io(&dir, e))? {
            let entry = entry.map_err(|e| io(&dir, e))?;
            let path = entry.path();
            let kind = entry.file_type().map_err(|e| io(&path, e))?;
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "dfl") {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

fn run_cases(cases: &[Case]) -> usize {
    let mut failed = 0;
    for case in cases {
        match case.run() {
            Ok(()) => {
                report::stdout_line(&format!("{}  {}", report::bold_green("PASS"), case.name))
            }
            Err(err) => {
                failed += 1;
                report::stdout_line(&format!("{}  {}", report::bold_red("FAIL"), case.name));
                report::stderr_line(&format!("  {}: {err}", report::stderr_red(&case.name)));
            }
        }
    }
    failed
}

pub fn run(args: &[String]) -> Result<()> {
    let (file, scope) = match args {
        [] => (None, "project"),
        [file] if !file.starts_with('-') => (Some(Path::new(file)), ""),
        [flag, scope]
            if flag == "--scope" && matches!(scope.as_str(), "project" | "user" | "all") =>
        {
            (None, scope.as_str())
        }
        _ => {
            return Err(Error::parse(
                "usage: dfl test [<file.dfl> | --scope project|user|all]",
                None,
            ))
        }
    };
    let mut files = Vec::new();
    if let Some(path) = file {
        files.push(path.to_owned());
    } else {
        let mut roots = Vec::new();
        if scope != "user" {
            roots.push(PathBuf::from(".dfl/tests"));
        }
        if scope != "project" {
            roots.extend(user_tests());
        }
        let mut seen = BTreeSet::new();
        for root in roots {
            if directory_exists(&root)?
                && seen.insert(root.canonicalize().map_err(|e| io(&root, e))?)
            {
                files.extend(suite_files(&root)?);
            }
        }
    }
    let mut total = 0;
    let mut failed = 0;
    let mut invalid = 0;
    for path in files {
        let forms = read(&path).and_then(|source| sexp::parse(&source));
        // A .test.dfl file must be a suite. Other .dfl files may be workflows.
        if file.is_none()
            && !path.to_string_lossy().ends_with(".test.dfl")
            && forms
                .as_ref()
                .is_ok_and(|items| !items.first().is_some_and(header))
        {
            continue;
        }
        if file.is_none() {
            report::stdout_line(&report::bold_cyan(&path.display().to_string()));
        }
        match forms.and_then(|items| parse(&items, &path)) {
            Ok(cases) => {
                total += cases.len();
                failed += run_cases(&cases);
            }
            Err(err) if file.is_some() => return Err(err),
            Err(err) => {
                invalid += 1;
                report::stderr_line(&format!("{}: {err}", path.display()));
            }
        }
    }
    if total == 0 && invalid == 0 {
        let location = match scope {
            "user" => "~/.dfl/tests/",
            "all" => ".dfl/tests/ or ~/.dfl/tests/",
            _ => ".dfl/tests/",
        };
        report::stdout_line(&format!("No test suites found in {location}"));
        return Ok(());
    }
    let passed = format!("{} passed", total - failed);
    let mut failures = format!("{failed} failed");
    if invalid > 0 {
        failures.push_str(&format!(", {invalid} invalid"));
    }
    report::stdout_line(&format!(
        "{}, {}",
        report::green(&passed),
        if failed == 0 && invalid == 0 {
            report::dim(&failures)
        } else {
            report::bold_red(&failures)
        }
    ));
    if invalid > 0 {
        return Err(Error::runtime(
            format!("invalid test suites: {invalid}"),
            None,
        ));
    }
    if failed > 0 {
        return Err(Error::runtime("workflow tests failed", None));
    }
    Ok(())
}
