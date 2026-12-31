//! Declarative workflow tests. Only the runner is replaced, not the interpreter.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::ast::{is_valid_param_name, AgentSpec, Params, Program};
use crate::interp::{self, resolve_in_workspace, AgentRunner, BashRequest, RunDirs, ScriptRequest};
use crate::journal::{GateDecision, GateRequest};
use crate::report::{self, OutputFormat};
use crate::sexp::{self, Sexp, SexpKind};
use crate::{cancel, Error, Result};

struct Case {
    name: String,
    workflow: PathBuf,
    source: String,
    params: Params,
    fixtures: Vec<File>,
    mocks: BTreeMap<String, Mock>,
    integration: bool,
    real: BTreeSet<String>,
    status: Status,
    checks: Vec<Check>,
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Status {
    Success,
    Failure,
    Rejected,
}
struct File {
    artifact: bool,
    path: String,
    contents: String,
}
enum Mock {
    Repeat(Response),
    Sequence(Vec<Response>),
}
struct Response {
    answer: Answer,
    writes: Arc<[File]>,
}
#[derive(Clone)]
enum Answer {
    Output(String),
    Error(String),
    Decision(GateDecision),
}
enum Check {
    Calls(String, usize),
    Order(Vec<String>),
    Return(String),
    Error(String),
    Args(String, Vec<String>),
    Env(String, String, String),
    Prompt(String, String),
    Contents(File, bool),
    Exists {
        artifact: bool,
        path: String,
        expected: bool,
    },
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
fn literal_path(form: &Sexp) -> Result<String> {
    let value = string(form)?;
    if value.trim().is_empty()
        || value.contains('\0')
        || value.contains("{{")
        || value.starts_with(['/', '\\', '~'])
    {
        return Err(invalid(form, "expected a nonempty literal relative path"));
    }
    Ok(value)
}
fn path(form: &Sexp) -> Result<String> {
    let value = literal_path(form)?;
    crate::validate::validate_artifact_path(&value, "test path", form.span)?;
    Ok(value)
}
fn write_spec(form: &Sexp) -> Result<File> {
    let [target, contents] = list(form)? else {
        return Err(invalid(form, "expected (path \"contents\")"));
    };
    let (artifact, path) = test_path(target)?;
    Ok(File {
        artifact,
        path,
        contents: string(contents)?,
    })
}
fn test_path(target: &Sexp) -> Result<(bool, String)> {
    let (artifact, target) = match &target.kind {
        SexpKind::List(items) => match items.as_slice() {
            [head, p] if head.symbol() == Some("artifact") => (true, p),
            _ => return Err(invalid(target, "expected (artifact \"path\")")),
        },
        _ => (false, target),
    };
    Ok((artifact, path(target)?))
}
// Reserve the call namespaces without restricting workflow agent names.
fn agent_key(name: &str) -> String {
    if name == "shell"
        || name.starts_with("shell:")
        || name == "run-script"
        || name.starts_with("run-script:")
        || name.starts_with("agent:")
        || name.starts_with("gate:")
        || name.strip_prefix("run:").is_some_and(is_valid_param_name)
        || name.starts_with("run-file:")
    {
        format!("agent:{name}")
    } else {
        name.to_owned()
    }
}
fn call_key<'a>(form: &Sexp, namespace: &str, args: &'a [Sexp]) -> Result<(String, &'a [Sexp])> {
    match args {
        [first, rest @ ..] if namespace == "run-file" => {
            // Match the locator spelling, including resource `..`, without resolving it.
            Ok((format!("run-file:{}", literal_path(first)?), rest))
        }
        [first, rest @ ..] if first.symbol().is_some() => {
            let id = first.symbol().unwrap();
            if namespace == "agent" {
                return Ok((agent_key(id), rest));
            }
            if !is_valid_param_name(id) {
                return Err(invalid(first, format!("invalid {namespace} output name")));
            }
            Ok((format!("{namespace}:{id}"), rest))
        }
        _ if matches!(namespace, "shell" | "run-script") => Ok((namespace.into(), args)),
        _ => Err(invalid(form, format!("missing {namespace} name"))),
    }
}
fn writes(form: &Sexp, args: &[Sexp]) -> Result<Arc<[File]>> {
    match args {
        [] => Ok(Arc::default()),
        [k, v] if k.keyword() == Some("writes") => list(v)?.iter().map(write_spec).collect(),
        _ => Err(invalid(
            form,
            "only :writes can follow a successful mock response",
        )),
    }
}
fn response(form: &Sexp, args: &[Sexp], gate: bool) -> Result<Response> {
    let [kind, value, tail @ ..] = args else {
        return Err(invalid(form, "missing mock response"));
    };
    let mut rest = tail;
    let answer = match kind.keyword() {
        Some("output") if !gate => Answer::Output(string(value)?),
        Some("error") if rest.is_empty() => Answer::Error(string(value)?),
        Some("decision") if gate => {
            let action = value
                .symbol()
                .filter(|s| matches!(*s, "approve" | "reject" | "revise"))
                .ok_or_else(|| invalid(value, "expected approve, reject or revise"))?;
            let mut comment = None;
            let mut selected = Vec::new();
            let mut custom = None;
            while let [k, v, tail @ ..] = rest {
                match k.keyword() {
                    Some("comment") if comment.is_none() => comment = Some(string(v)?),
                    Some("select") if selected.is_empty() => {
                        let ids = list(v)?;
                        if ids.is_empty() {
                            return Err(invalid(v, ":select requires at least one choice ID"));
                        }
                        for id in ids {
                            let name = id
                                .symbol()
                                .filter(|s| crate::choices::valid_id(s))
                                .ok_or_else(|| invalid(id, "expected a choice ID"))?;
                            if selected.iter().any(|other| other == name) {
                                return Err(invalid(id, format!("duplicate choice ID '{name}'")));
                            }
                            selected.push(name.to_owned());
                        }
                    }
                    Some("custom") if custom.is_none() => {
                        let text = string(v)?;
                        if text.trim().is_empty() {
                            return Err(invalid(v, ":custom requires nonblank text"));
                        }
                        custom = Some(text);
                    }
                    Some("select" | "custom" | "comment") => {
                        return Err(invalid(k, "duplicate mock gate option"))
                    }
                    _ => break,
                }
                rest = tail;
            }
            if (!selected.is_empty() || custom.is_some())
                && (action != "approve" || comment.is_some())
            {
                return Err(invalid(
                    form,
                    ":select and :custom require approve without :comment",
                ));
            }
            if action == "revise" && comment.as_deref().unwrap_or_default().trim().is_empty() {
                return Err(invalid(form, "revise requires a nonblank :comment"));
            }
            Answer::Decision(GateDecision {
                request_id: String::new(),
                action: action.into(),
                comment,
                selected,
                custom,
            })
        }
        _ if gate => return Err(invalid(kind, "expected :decision or :error")),
        _ => return Err(invalid(kind, "expected :output or :error")),
    };
    Ok(Response {
        answer,
        writes: writes(form, rest)?,
    })
}
fn mock(form: &Sexp, args: &[Sexp], gate: bool) -> Result<Mock> {
    match args {
        [k, v, ..]
            if matches!(k.keyword(), Some("responses" | "outputs")) && list(v)?.is_empty() =>
        {
            Err(invalid(v, "expected a nonempty mock response list"))
        }
        [k, v] if k.keyword() == Some("responses") => Ok(Mock::Sequence(
            list(v)?
                .iter()
                .map(|item| response(item, list(item)?, gate))
                .collect::<Result<_>>()?,
        )),
        [k, v, tail @ ..] if !gate && k.keyword() == Some("outputs") => {
            let writes = writes(form, tail)?;
            Ok(Mock::Sequence(
                list(v)?
                    .iter()
                    .map(|item| {
                        Ok(Response {
                            answer: Answer::Output(string(item)?),
                            writes: writes.clone(),
                        })
                    })
                    .collect::<Result<_>>()?,
            ))
        }
        _ => {
            let response = response(form, args, gate)?;
            // A repeating revision would never leave the gate.
            if matches!(&response.answer, Answer::Decision(decision) if decision.action == "revise")
            {
                Ok(Mock::Sequence(vec![response]))
            } else {
                Ok(Mock::Repeat(response))
            }
        }
    }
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
        [k, id, v] if k.keyword() == Some("args") => Ok(Check::Args(
            key(id)?,
            list(v)?.iter().map(string).collect::<Result<_>>()?,
        )),
        [k, id, name, v] if k.keyword() == Some("env") => {
            Ok(Check::Env(key(id)?, string(name)?, string(v)?))
        }
        [k, id, v] if k.keyword() == Some("prompt-contains") => {
            Ok(Check::Prompt(key(id)?, string(v)?))
        }
        [k, p, v]
            if matches!(
                k.keyword(),
                Some("artifact" | "artifact-contains" | "file" | "file-contains")
            ) =>
        {
            let kind = k.keyword().unwrap();
            Ok(Check::Contents(
                File {
                    artifact: kind.starts_with("artifact"),
                    path: path(p)?,
                    contents: string(v)?,
                },
                kind.ends_with("-contains"),
            ))
        }
        [k, p] if matches!(k.keyword(), Some("exists" | "absent")) => {
            let (artifact, path) = test_path(p)?;
            Ok(Check::Exists {
                artifact,
                path,
                expected: k.keyword() == Some("exists"),
            })
        }
        _ => Err(invalid(form, "invalid test expectation or arguments")),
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
    let mut integration = None;
    let mut seen_params = false;
    while let [k, v, rest @ ..] = body {
        if k.keyword() == Some("integration") {
            let SexpKind::Bool(enabled) = v.kind else {
                return Err(invalid(v, "expected a boolean for :integration"));
            };
            if integration.replace(enabled).is_some() {
                return Err(invalid(k, "duplicate :integration"));
            }
        } else if k.keyword() == Some("params") {
            if seen_params {
                return Err(invalid(k, "duplicate :params"));
            }
            seen_params = true;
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
        } else {
            break;
        }
        body = rest;
    }
    let integration = integration.unwrap_or(false);
    let mut real = BTreeSet::new();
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
            (
                Some(
                    clause @ ("mock" | "mock-shell" | "mock-script" | "mock-run" | "mock-file"
                    | "mock-gate" | "real-shell" | "real-script"),
                ),
                _,
            ) => {
                let namespace = match clause {
                    "mock-shell" | "real-shell" => "shell",
                    "mock-script" | "real-script" => "run-script",
                    "mock-run" => "run",
                    "mock-file" => "run-file",
                    "mock-gate" => "gate",
                    _ => "agent",
                };
                let (name, rest) = call_key(item, namespace, args)?;
                if mocks.contains_key(&name) || real.contains(&name) {
                    return Err(invalid(
                        item,
                        format!("duplicate mock or real command '{name}'"),
                    ));
                }
                if clause.starts_with("real-") {
                    if !integration {
                        return Err(invalid(item, format!("{clause} requires :integration #t")));
                    }
                    if !rest.is_empty() {
                        return Err(invalid(
                            item,
                            format!("{clause} takes only an optional name"),
                        ));
                    }
                    real.insert(name);
                } else {
                    mocks.insert(name, mock(item, rest, namespace == "gate")?);
                }
            }
            (Some("expect"), [k, v]) if k.keyword() == Some("status") => {
                if status.is_some() {
                    return Err(invalid(item, "duplicate :status"));
                }
                status = Some(match v.symbol() {
                    Some("success") => Status::Success,
                    Some("failure") => Status::Failure,
                    Some("rejected") => Status::Rejected,
                    _ => return Err(invalid(v, "expected success, failure or rejected")),
                });
            }
            (Some("expect"), _) => checks.push(expectation(item, args)?),
            _ => {
                return Err(invalid(
                    item,
                    "expected a fixture, mock, real command or expectation",
                ))
            }
        }
    }
    if checks.is_empty() && status.is_none() {
        return Err(invalid(form, "test requires at least one expectation"));
    }
    let error = checks.iter().any(|c| matches!(c, Check::Error(_)));
    let status = status.unwrap_or(if error {
        Status::Failure
    } else {
        Status::Success
    });
    if (error && status != Status::Failure)
        || (status != Status::Success && checks.iter().any(|c| matches!(c, Check::Return(_))))
    {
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
        status,
        real,
        integration,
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
struct Call {
    key: String,
    alias: Option<String>,
    args: Option<Vec<String>>,
    env: Vec<(String, String)>,
    prompt: Option<String>,
    transparent: bool,
}
impl Call {
    fn matches(&self, key: &str) -> bool {
        self.key == key
            || self.alias.as_deref() == Some(key)
            // Older suites escaped every run: agent, even without a valid alias.
            || (self.key.starts_with("run:") && key.strip_prefix("agent:") == Some(self.key.as_str()))
    }
}
#[derive(Default)]
struct Trace {
    calls: Vec<Call>,
    consumed: BTreeMap<String, usize>,
    rejected: bool,
    // Harness errors cannot be swallowed by a workflow's :on-fail handler.
    fault: Option<Error>,
}
struct Runner<'a> {
    isolated: bool,
    mocks: &'a BTreeMap<String, Mock>,
    real: &'a BTreeSet<String>,
    dirs: OnceLock<RunDirs>,
    trace: Mutex<Trace>,
}
impl Runner<'_> {
    fn call(
        &self,
        call: Call,
        workspace: &Path,
        gate: Option<&GateRequest>,
    ) -> Result<Option<Answer>> {
        let mut trace = self.trace.lock().unwrap();
        if let Some(err) = &trace.fault {
            return Err(err.clone());
        }
        let key = call
            .alias
            .as_ref()
            .filter(|alias| self.mocks.contains_key(*alias))
            .unwrap_or(&call.key)
            .clone();
        let delegate = call.transparent || self.real.contains(&key);
        trace.calls.push(call);
        if delegate {
            return Ok(None);
        }
        let count = trace.consumed.entry(key.clone()).or_default();
        *count += 1;
        let answer = (|| {
            let mock = self
                .mocks
                .get(&key)
                .ok_or_else(|| Error::runtime(format!("missing mock for '{key}'"), None))?;
            let response = match mock {
                Mock::Repeat(response) => response,
                Mock::Sequence(values) => values.get(*count - 1).ok_or_else(|| {
                    Error::runtime(format!("mock '{key}' exhausted on call {count}"), None)
                })?,
            };
            let mut answer = response.answer.clone();
            if let Answer::Decision(decision) = &mut answer {
                let request = gate.expect("gate mock requires a request");
                decision.request_id.clone_from(&request.request_id);
                if decision.action == "revise" && !request.allow_revise {
                    return Err(Error::runtime(
                        format!("gate '{}' does not allow revision", request.name),
                        None,
                    ));
                }
                request
                    .validate_answer(decision)
                    .map_err(|message| Error::runtime(format!("mock '{key}': {message}"), None))?;
            }
            for write in response.writes.iter() {
                write.write(if write.artifact {
                    &self.dirs.get().unwrap().artifacts_dir
                } else {
                    workspace
                })?;
            }
            Ok(answer)
        })()
        .map_err(|err: Error| {
            trace.fault = Some(err.clone());
            err
        })?;
        match answer {
            Answer::Error(message) => Err(Error::runtime(message, None)),
            other => Ok(Some(other)),
        }
    }
    fn output(&self, call: Call, workspace: &Path) -> Result<Option<String>> {
        Ok(self
            .call(call, workspace, None)?
            .map(|answer| match answer {
                Answer::Output(text) => text,
                _ => unreachable!(),
            }))
    }
}
impl AgentRunner for Runner<'_> {
    fn is_mock(&self) -> bool {
        true
    }
    fn simulated_isolation(&self) -> bool {
        self.isolated
    }
    fn configure_run(&self, dirs: &RunDirs) {
        let _ = self.dirs.set(dirs.clone());
    }
    fn output_format(&self) -> OutputFormat {
        OutputFormat::Exec
    }
    fn run(&self, agent: &AgentSpec, workspace: &Path) -> Result<Option<String>> {
        self.run_with_name(agent, workspace, &agent.name)
    }
    fn run_with_name(
        &self,
        agent: &AgentSpec,
        workspace: &Path,
        name: &str,
    ) -> Result<Option<String>> {
        self.output(
            Call {
                key: agent_key(&agent.name),
                alias: (name != agent.name).then(|| format!("run:{name}")),
                prompt: Some(agent.prompt.clone()),
                ..Default::default()
            },
            workspace,
        )
    }
    fn mock_file(&self, path: &str, workspace: &Path) -> Result<Option<String>> {
        let key = format!("run-file:{path}");
        self.output(
            Call {
                transparent: !self.mocks.contains_key(&key),
                key,
                ..Default::default()
            },
            workspace,
        )
    }
    fn mock_gate(&self, request: &GateRequest, workspace: &Path) -> Result<GateDecision> {
        let call = Call {
            key: format!("gate:{}", request.name),
            prompt: Some(request.instructions.clone()),
            ..Default::default()
        };
        let Some(Answer::Decision(decision)) = self.call(call, workspace, Some(request))? else {
            unreachable!()
        };
        Ok(decision)
    }
    fn gate_stopped(&self, status: &str) {
        self.trace.lock().unwrap().rejected = status == "rejected";
    }
    fn run_bash(&self, request: &BashRequest<'_>) -> Result<Option<Vec<u8>>> {
        let key = request
            .name
            .map_or_else(|| "shell".into(), |name| format!("shell:{name}"));
        let call = Call {
            key,
            env: request.env.to_vec(),
            ..Default::default()
        };
        match self.output(call, request.workspace)? {
            Some(text) => Ok(request.name.map(|_| text.into_bytes())),
            None => crate::runner::run_unlogged_bash(request),
        }
    }
    fn run_script(&self, request: &ScriptRequest<'_>) -> Result<Option<Vec<u8>>> {
        let key = request
            .name
            .map_or_else(|| "run-script".into(), |name| format!("run-script:{name}"));
        let call = Call {
            key,
            args: Some(request.args.to_vec()),
            env: request.env.to_vec(),
            ..Default::default()
        };
        match self.output(call, request.workspace)? {
            Some(text) => Ok(request.name.map(|_| text.into_bytes())),
            None => crate::runner::run_unlogged_script(request),
        }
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
            isolated: program.isolate.unwrap_or(false),
            mocks: &self.mocks,
            real: &self.real,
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
        let actual = match &result {
            Err(err) if err.is_interrupted() || self.status != Status::Failure => {
                return Err(err.clone())
            }
            Err(_) => Status::Failure,
            Ok(_) if trace.rejected => Status::Rejected,
            Ok(_) => Status::Success,
        };
        compare("workflow status", self.status, actual)?;
        let resolve = |artifact: bool, path: &str| {
            let root = if artifact {
                &runner
                    .dirs
                    .get()
                    .ok_or_else(|| {
                        Error::runtime("workflow did not create an artifact directory", None)
                    })?
                    .artifacts_dir
            } else {
                base
            };
            resolve_in_workspace(root, path, None)
        };
        let any_call = |key: &str, description: String, predicate: &dyn Fn(&Call) -> bool| {
            if trace
                .calls
                .iter()
                .any(|call| call.matches(key) && predicate(call))
            {
                Ok(())
            } else {
                Err(Error::runtime(
                    format!("no call to '{key}' with {description}"),
                    None,
                ))
            }
        };
        for check in &self.checks {
            match check {
                Check::Calls(key, n) => compare(
                    &format!("calls to '{key}'"),
                    *n,
                    trace.calls.iter().filter(|call| call.matches(key)).count(),
                )?,
                Check::Order(keys) => {
                    // Legacy orders only include the calls made inside unmocked children.
                    let include_files = keys.iter().any(|key| key.starts_with("run-file:"));
                    let calls: Vec<_> = trace
                        .calls
                        .iter()
                        .filter(|call| !call.transparent || include_files)
                        .collect();
                    if keys.len() != calls.len()
                        || !keys.iter().zip(&calls).all(|(key, call)| call.matches(key))
                    {
                        let actual: Vec<_> = calls.iter().map(|call| &call.key).collect();
                        return Err(Error::runtime(
                            format!("call order: expected {keys:?}, got {actual:?}"),
                            None,
                        ));
                    }
                }
                Check::Args(key, args) => any_call(key, format!("args {args:?}"), &|call| {
                    call.args.as_ref() == Some(args)
                })?,
                Check::Env(key, name, value) => {
                    any_call(key, format!("env {name}={value:?}"), &|call| {
                        call.env.iter().any(|(k, v)| k == name && v == value)
                    })?
                }
                Check::Prompt(key, text) => {
                    any_call(key, format!("prompt containing {text:?}"), &|call| {
                        call.prompt.as_ref().is_some_and(|p| p.contains(text))
                    })?
                }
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
                Check::Contents(file, contains) => {
                    let actual = read(&resolve(file.artifact, &file.path)?)?;
                    if *contains {
                        if !actual.contains(&file.contents) {
                            return Err(Error::runtime(
                                format!("'{}' did not contain {:?}", file.path, file.contents),
                                None,
                            ));
                        }
                    } else {
                        compare(&file.path, &file.contents, &actual)?;
                    }
                }
                Check::Exists {
                    artifact,
                    path,
                    expected,
                } => {
                    let file = resolve(*artifact, path)?;
                    compare(
                        &format!("existence of '{path}'"),
                        *expected,
                        file.try_exists().map_err(|e| io(&file, e))?,
                    )?;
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
                if !path.ends_with(".dfl/runs") {
                    pending.push(path);
                }
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "dfl") {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

fn check_cancelled() -> Result<()> {
    if cancel::stopping() {
        return Err(Error::interrupted("workflow tests interrupted"));
    }
    Ok(())
}

fn run_cases(cases: &[Case]) -> Result<usize> {
    let mut failed = 0;
    for case in cases {
        check_cancelled()?;
        let result = case.run();
        check_cancelled()?;
        match result {
            Err(err) if err.is_interrupted() => return Err(err),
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
    Ok(failed)
}

pub fn run(args: &[String]) -> Result<()> {
    run_with_integration(args, false)
}

pub fn run_with_integration(args: &[String], integration: bool) -> Result<()> {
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
                "usage: dfl test [<file.dfl> | --scope project|user|all] [--integration]",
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
    let mut skipped = 0;
    for path in files {
        check_cancelled()?;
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
            Ok(mut cases) => {
                if !integration {
                    cases.retain(|case| {
                        if case.integration {
                            skipped += 1;
                            report::stdout_line(&format!(
                                "SKIP  {} (requires --integration)",
                                case.name
                            ));
                        }
                        !case.integration
                    });
                }
                total += cases.len();
                failed += run_cases(&cases)?;
            }
            Err(err) if file.is_some() => return Err(err),
            Err(err) => {
                invalid += 1;
                report::stderr_line(&format!("{}: {err}", path.display()));
            }
        }
    }
    check_cancelled()?;
    if total == 0 && invalid == 0 && skipped == 0 {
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
    if skipped > 0 {
        failures.push_str(&format!(", {skipped} skipped"));
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn gate_mock(source: &str) -> Result<Mock> {
        let forms = sexp::parse(source)?;
        mock(&forms[0], &forms, true)
    }

    #[test]
    fn mock_gate_choices_in_sequence() {
        let Mock::Sequence(responses) = gate_mock(
            r#":responses ((:decision revise :comment "try again")
                            (:decision approve :custom "other" :select (yes? on-fail) :writes (("out" "ok"))))"#,
        ).unwrap() else { panic!("expected a sequence") };
        let Answer::Decision(reply) = &responses[1].answer else {
            panic!("expected a decision")
        };
        assert_eq!(reply.selected, ["yes?", "on-fail"]);
        assert_eq!(reply.custom.as_deref(), Some("other"));
        assert_eq!(responses[1].writes.len(), 1);
    }

    #[test]
    fn mock_gate_rejects_malformed_choices() {
        for source in [
            ":decision approve :select ()",
            ":decision approve :select (a a)",
            ":decision approve :select (a) :select (b)",
            r#":decision approve :custom "  ""#,
            r#":decision approve :comment "ok" :select (a)"#,
            r#":responses ((:decision reject :custom "other"))"#,
        ] {
            assert!(gate_mock(source).is_err(), "{source}");
        }
    }
}
