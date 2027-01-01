//! Static workflow preview. Never create a run or evaluate a template or predicate.
mod export;
mod layout;
mod live;
mod step_log;
pub use live::Live;
mod screen;
use crate::tui::console;
use crate::tui::{
    launch,
    terminal::{Key, Terminal},
};
use dfl::{ast::*, interp, report::OutputFormat, workflows, Error, Result};
use layout::Layout;
use screen::browse;
use std::{
    collections::HashSet,
    env, fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

pub fn run(args: &[String]) -> Result<()> {
    run_view(args).map_err(|mut error| {
        error.message = clean(&error.message);
        error
    })
}
fn run_view(args: &[String]) -> Result<()> {
    let mut args = args.iter();
    let mut output = None;
    let mut file = None;
    let mut base = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return crate::help::show("view"),
            "--output" => {
                if output.is_some() {
                    return Err(Error::parse("view: duplicate --output", None));
                }
                output = Some(match args.next().map(String::as_str) {
                    Some(mode @ ("tree" | "graph" | "json")) => mode,
                    _ => {
                        return Err(Error::parse(
                            "view: --output expects tree, graph or json",
                            None,
                        ))
                    }
                });
            }
            "--workspace" => {
                base = Some(dfl::config::expand_tilde(args.next().ok_or_else(|| {
                    Error::parse("--workspace requires a directory", None)
                })?))
            }
            s if s.starts_with('-') || file.is_some() => {
                return Err(Error::parse(
                    format!("unexpected view argument '{s}'"),
                    None,
                ))
            }
            s => file = Some(PathBuf::from(s)),
        }
    }
    if output.is_some() && file.is_none() {
        return Err(Error::parse("view --output requires a workflow file", None));
    }
    let cwd = env::current_dir().map_err(io_error)?;
    let base = base
        .unwrap_or_else(|| cwd.clone())
        .canonicalize()
        .map_err(io_error)?;
    let file = match file {
        Some(f) => f,
        None => {
            let Some(mut tty) = Terminal::open_keys()?.filter(|_| io::stderr().is_terminal())
            else {
                return Err(Error::parse(
                    "pass a workflow file: dfl view <file.dfl>",
                    None,
                ));
            };
            let dirs = workflows::default_workflow_dirs(&cwd);
            let scan = workflows::scan_preview_dirs(&dirs, &base);
            for warning in scan.warnings {
                console::stderr_line(&clean(&warning));
            }
            if scan.candidates.is_empty() {
                return Err(Error::runtime("no workflows found", None));
            }
            let choice = launch::pick_for(
                "View workflow",
                &scan.candidates,
                &dirs[0],
                || tty.key(),
                &mut io::stderr().lock(),
            )?;
            if dfl::cancel::stopping() {
                return Err(Error::interrupted("workflow selection interrupted"));
            }
            let Some(i) = choice else { return Ok(()) };
            scan.candidates[i].path.clone()
        }
    };
    let mut preview = Preview::default();
    if output == Some("json") {
        let mut out = io::BufWriter::new(io::stdout().lock());
        preview
            .load_at(&file, &base, None, |preview, unit| {
                export::workflow(&mut out, preview, unit, &base, "root")
            })?
            .map_err(io_error)?;
        return writeln!(out).and_then(|_| out.flush()).map_err(io_error);
    }
    let mut root = preview.load_at(&file, &base, None, |preview, unit| {
        preview.tree(&unit.program, &base, "root")
    })?;
    root.title = format!("{}  {}", clean(&file.display().to_string()), root.title);
    let terminal = match output {
        None => Terminal::open(OutputFormat::Text)?,
        Some(_) => None,
    };
    if let Some(mut tty) = terminal {
        browse(&mut tty, &root)?;
        if dfl::cancel::stopping() {
            return Err(Error::interrupted("workflow preview interrupted"));
        }
        Ok(())
    } else {
        let layout = Layout::new(&root, output == Some("graph"), None);
        let mut out = io::stdout().lock();
        for row in 0..layout.rows.len() {
            writeln!(out, "{}", layout.line(row, 0, usize::MAX, None)).map_err(io_error)?;
        }
        Ok(())
    }
}
fn io_error(e: io::Error) -> Error {
    Error::runtime(format!("workflow preview: {e}"), None)
}
fn clean(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_control() {
            out.extend(c.escape_default())
        } else {
            out.push(c)
        }
    }
    out
}
fn expr(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Bool(b) => if *b { "#t" } else { "#f" }.into(),
        ExprKind::Str(s) => format!("{s:?}"),
        ExprKind::Artifact(s) => format!("(artifact {s:?})"),
        ExprKind::Param(s) => format!("(param {s:?})"),
        ExprKind::Selected(gate, id) => format!("(selected? {gate:?} {id:?})"),
        ExprKind::Output(s) => format!("(output {s:?})"),
        ExprKind::Call { name, args } => format!(
            "({name} {})",
            args.iter().map(expr).collect::<Vec<_>>().join(" ")
        ),
    }
}
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Workflow,
    Step,
    Shell,
    Script,
    Parallel,
    Choice,
    Loop,
    ForIn,
    Stop,
    Return,
    Branch,
    Handler,
    Call,
}
impl Kind {
    fn paint(self, text: &str, title: bool) -> String {
        use Kind::*;
        let color: fn(&str) -> String = match self {
            Step | Call | Return if title => console::bold_green,
            Step | Call | Return => console::green,
            Shell | Script => console::magenta,
            Stop => console::red,
            Handler => console::yellow,
            _ if title => console::bold_cyan,
            _ => console::cyan,
        };
        color(text)
    }
}
struct Node {
    kind: Kind,
    title: String,
    live_title: Option<String>,
    step_id: String,
    badge: String,
    details: Vec<String>,
    expanded: Vec<String>,
    children: Vec<Node>,
    handler: Option<Box<Node>>,
}
impl Node {
    fn new(kind: Kind, title: impl AsRef<str>) -> Self {
        Self {
            kind,
            title: clean(title.as_ref()),
            live_title: None,
            step_id: String::new(),
            badge: String::new(),
            details: vec![],
            expanded: vec![],
            children: vec![],
            handler: None,
        }
    }
    fn field(label: &str, value: &str) -> String {
        let text = value
            .replace("\r\n", "\n")
            .split('\n')
            .map(clean)
            .collect::<Vec<_>>()
            .join("\n");
        format!("{}: {text}", clean(label))
    }
    fn detail(&mut self, label: &str, value: impl AsRef<str>) {
        self.details.push(Self::field(label, value.as_ref()));
    }
    fn materials(&mut self, p: &Program, reads: &[AgentPath], writes: &[AgentPath]) {
        for (key, paths) in [("reads", reads), ("writes", writes)] {
            for path in paths {
                self.contract(p, path);
                let spec = path
                    .spec
                    .as_ref()
                    .map(|v| format!(" :spec {v}"))
                    .unwrap_or_default();
                self.detail(key, format!("{path}{spec}"));
            }
        }
    }
    fn contract(&mut self, p: &Program, path: &AgentPath) {
        if let Some(spec) = p
            .specs
            .iter()
            .find(|spec| Some(&spec.name) == path.spec.as_ref())
        {
            let rules = Self::field(
                &format!("contract {}", spec.name),
                &dfl::describe_contract(spec),
            );
            if !self.expanded.contains(&rules) {
                self.expanded.push(rules);
            }
        }
    }
    // The tree is immutable while browsing. Use node identity across both layouts.
    fn id(&self) -> usize {
        self as *const Self as usize
    }
    fn foldable(&self) -> bool {
        self.group() || !self.details.is_empty()
    }
    fn group(&self) -> bool {
        !self.children.is_empty() || self.handler.is_some()
    }
}
#[derive(Default)]
struct Preview {
    stack: Vec<PathBuf>,
    source_roots: Vec<PathBuf>,
    count: usize,
    in_parallel: bool,
    isolate: Option<bool>,
}
impl Preview {
    fn load_at<T>(
        &mut self,
        file: &Path,
        program_base: &Path,
        source_root: Option<&Path>,
        render: impl FnOnce(&mut Self, &dfl::PreviewUnit) -> T,
    ) -> Result<T> {
        let path = file
            .canonicalize()
            .map_err(|e| Error::runtime(format!("{}: {e}", file.display()), None))?;
        if source_root.is_some_and(|root| !path.starts_with(root)) {
            return Err(Error::runtime(
                "canonical path is outside the source root",
                None,
            ));
        }
        if self.stack.contains(&path) {
            return Err(Error::runtime("recursive run-file", None));
        }
        if !path.is_file() {
            return Err(Error::runtime("expected a regular workflow file", None));
        }
        let source = fs::read_to_string(&path).map_err(io_error)?;
        let root = source_root
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .or_else(|| path.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| program_base.to_path_buf());
        let root = root.canonicalize().unwrap_or(root);
        let unit = dfl::load_preview_at(
            &source,
            &path,
            Some(program_base),
            Some(&root),
            self.in_parallel,
        )?;
        let p = &unit.program;
        if p.library {
            return Err(Error::validate(
                "view requires a workflow, not a library",
                Some(p.span),
            ));
        }
        let inherited = self.isolate;
        self.isolate = dfl::validate::isolation_requirement(p, inherited)?;
        self.stack.push(path);
        self.source_roots.push(root);
        let result = render(self, &unit);
        self.source_roots.pop();
        self.stack.pop();
        self.isolate = inherited;
        Ok(result)
    }
    fn child<T>(
        &mut self,
        p: &Program,
        base: &Path,
        target: &Locator,
        s: &Stmt,
        render: impl FnOnce(&mut Self, &dfl::PreviewUnit, &Path) -> T,
    ) -> Result<T> {
        let ws = interp::resolve_program_workspace(p, base)?;
        if self.count >= 2000 {
            return Err(Error::runtime("preview expansion limit reached", None));
        }
        if self.stack.len() > interp::MAX_RUN_FILE_DEPTH {
            return Err(Error::runtime(
                format!(
                    "run-file: nesting depth limit exceeded ({})",
                    interp::MAX_RUN_FILE_DEPTH
                ),
                Some(s.span),
            ));
        }
        let (file, source_root) = match &target.kind {
            LocatorKind::Workspace(_) => (
                interp::resolve_in_workspace(&ws, target.path(), Some(s.span))?,
                fs::canonicalize(&ws).unwrap_or_else(|_| ws.clone()),
            ),
            LocatorKind::Resource(raw) => {
                let root = self.source_roots.last().expect("loaded workflow");
                let file = match &target.resolved {
                    Some(path) => path.clone(),
                    None => dfl::resolve_preview_resource(
                        self.stack.last().expect("loaded workflow"),
                        root,
                        raw,
                        target.span.unwrap_or(s.span),
                    )?,
                };
                (file, root.clone())
            }
            LocatorKind::Artifact(_) => {
                return Err(Error::runtime(
                    "artifact run-file target is only resolved at runtime",
                    None,
                ))
            }
        };
        self.load_at(&file, &ws, Some(&source_root), |this, unit| {
            render(this, unit, &ws)
        })
    }
    fn tree(&mut self, p: &Program, base: &Path, prefix: &str) -> Node {
        let mut root = Node::new(Kind::Workflow, p.name.as_deref().unwrap_or("workflow"));
        if let Some(d) = &p.description {
            root.detail("purpose", d)
        }
        if let Some(w) = &p.workspace {
            root.detail("workspace", w)
        }
        for param in p.params.iter().flatten() {
            root.detail(
                "input",
                format!(
                    "{} ({}) {}",
                    param.name,
                    if param.default.is_some() {
                        "optional"
                    } else {
                        "required"
                    },
                    param.description.as_deref().unwrap_or("")
                ),
            )
        }
        root.children = self.body(&p.body, p, base, prefix, "stmt");
        root
    }
    fn body(
        &mut self,
        body: &[Stmt],
        p: &Program,
        base: &Path,
        prefix: &str,
        segment: &str,
    ) -> Vec<Node> {
        body.iter()
            .enumerate()
            .map(|(i, s)| self.step(s, p, base, format!("{prefix}/{segment}:{i}")))
            .collect()
    }
    fn step(&mut self, s: &Stmt, p: &Program, base: &Path, id: String) -> Node {
        self.count += 1;
        let mut n = Node::new(Kind::Step, "");
        let mut handler = None;
        let mut label = "on-fail";
        let named =
            |name: &Option<String>| name.as_ref().map(|v| format!(" {v}")).unwrap_or_default();
        use StmtKind::*;
        let title = match &s.kind {
            Gate {
                name,
                instructions,
                reads,
                writes,
                on_revise,
                on_reject,
                choices,
            } => {
                n.kind = Kind::Choice;
                n.detail("instructions", instructions);
                if let Some(spec) = choices {
                    match &spec.source {
                        dfl::ast::ChoiceSource::Inline(items) => {
                            for item in items {
                                n.detail(&item.id, &item.label);
                            }
                        }
                        dfl::ast::ChoiceSource::File(file) => n.detail("choices", file.to_string()),
                    }
                    n.detail("multiple", spec.multiple.to_string());
                    n.detail("custom", spec.custom.to_string());
                }
                n.materials(p, reads, writes);
                n.children
                    .push(Node::new(Kind::Branch, "approve · continue"));
                for (label, action, end) in [
                    ("on-revise", on_revise, "repeat gate"),
                    ("on-reject", on_reject, "rejected"),
                ] {
                    if let Some(action) = action {
                        let mut branch = Node::new(Kind::Handler, label);
                        branch
                            .children
                            .push(self.step(action, p, base, format!("{id}/{label}")));
                        branch.children.push(Node::new(Kind::Stop, end));
                        n.children.push(branch);
                    } else if label == "on-reject" {
                        n.children.push(Node::new(Kind::Stop, "reject · stop"));
                    }
                }
                format!("gate {name}")
            }
            Run {
                name,
                agent,
                prompt,
                reads,
                writes,
                retries,
                on_fail,
            } => {
                handler = on_fail.as_deref();
                let a = p
                    .agents
                    .iter()
                    .find(|a| a.name == *agent)
                    .expect("validated agent");
                if let Some(m) = &a.model {
                    n.detail("model", format!("{}{}", m.name, named(&m.thinking)))
                }
                if let Some(w) = &a.workspace {
                    n.detail("workspace", w)
                }
                n.detail("task", prompt);
                for (key, value) in [
                    ("system prompt", &a.system_prompt),
                    ("instructions", &a.instructions),
                    ("restrictions", &a.restrictions),
                ] {
                    if let Some(value) = value {
                        n.expanded.push(Node::field(key, value));
                    }
                }
                n.materials(p, reads, writes);
                if *retries > 0 {
                    n.detail("retries", retries.to_string())
                }
                for (key, list) in [("tools", &a.tools), ("mcp", &a.mcp), ("skills", &a.skills)] {
                    if let Some(items) = list {
                        n.detail(key, format!("({})", items.join(", ")))
                    }
                }
                if !a.exclude_tools.is_empty() {
                    n.detail("exclude-tools", a.exclude_tools.join(", "))
                }
                match name {
                    Some(key) => format!("run {key} · {agent}"),
                    None => format!("run {agent}"),
                }
            }
            Shell {
                name,
                command,
                timeout,
                env,
                on_fail,
            } => {
                handler = on_fail.as_deref();
                n.kind = Kind::Shell;
                n.detail("command", command);
                if let Some(t) = timeout {
                    n.detail("timeout", t)
                }
                for (key, _) in env {
                    n.detail("env", key)
                }
                format!("shell{}", named(name))
            }
            RunScript {
                name,
                target,
                interpreter,
                args,
                env,
                timeout,
                on_fail,
            } => {
                handler = on_fail.as_deref();
                n.kind = Kind::Script;
                n.detail("script", target.to_string());
                if let Some(interpreter) = interpreter {
                    n.detail("interpreter", interpreter);
                }
                for (index, arg) in args.iter().enumerate() {
                    n.detail(&format!("arg {index}"), arg);
                }
                if let Some(t) = timeout {
                    n.detail("timeout", t);
                }
                for (key, _) in env {
                    n.detail("env", key);
                }
                format!("run-script{} {}", named(name), target)
            }
            Validate { path, on_fail } => {
                n.contract(p, path);
                handler = on_fail.as_deref();
                format!(
                    "validate {} {path}",
                    path.spec.as_deref().unwrap_or_default()
                )
            }
            RunFile {
                name,
                target,
                params,
                on_fail,
            } => {
                n.kind = Kind::Call;
                handler = on_fail.as_deref();
                for (k, v) in params {
                    n.detail(k, v)
                }
                // A missing child can be generated at runtime. Keep its call site visible.
                let child = self.child(p, base, target, s, |this, unit, ws| {
                    this.tree(&unit.program, ws, &format!("{id}/child"))
                });
                match child {
                    Ok(child) => n.children.push(child),
                    Err(e) => n.detail("not expanded", e.to_string()),
                }
                format!("run-file{} {target}", named(name))
            }
            Log { message } => format!("log {message:?}"),
            Fail { message } => {
                n.kind = Kind::Stop;
                format!("fail {message:?}")
            }
            Return { value } => {
                n.kind = Kind::Return;
                format!(
                    "return{}",
                    value
                        .as_ref()
                        .map(|v| format!(" {}", expr(v)))
                        .unwrap_or_default()
                )
            }
            Seq { body } => {
                n.children = self.body(body, p, base, &id, "stmt");
                "seq".into()
            }
            Parallel { body } => {
                n.kind = Kind::Parallel;
                let outer = self.in_parallel;
                self.in_parallel = true;
                n.children = self.body(body, p, base, &id, "branch");
                self.in_parallel = outer;
                format!("parallel · {} branches", body.len())
            }
            If {
                cond,
                then_branch,
                else_branch,
            } => {
                n.kind = Kind::Choice;
                for (label, b) in [
                    ("then", Some(then_branch.as_ref())),
                    ("else", else_branch.as_deref()),
                ] {
                    let mut branch = Node::new(Kind::Branch, label);
                    if let Some(b) = b {
                        branch
                            .children
                            .push(self.step(b, p, base, format!("{id}/{label}")))
                    } else {
                        branch.title = "else · continue".into()
                    }
                    n.children.push(branch)
                }
                format!("if {}", expr(cond))
            }
            ForIn {
                name,
                source,
                parallel,
                body,
            } => {
                n.kind = Kind::ForIn;
                match source {
                    ForSource::Literal(values) if values.is_empty() => n.detail("items", "()"),
                    ForSource::Literal(values) => {
                        for value in values {
                            n.detail("item", format!("{value:?}"));
                        }
                    }
                    ForSource::Expr(value) => n.detail("items", expr(value)),
                }
                let outer = self.in_parallel;
                self.in_parallel |= *parallel > 1;
                n.children = self.body(body, p, base, &id, "stmt");
                self.in_parallel = outer;
                format!("for-in {name} · parallel {parallel}")
            }
            Until {
                cond,
                max,
                on_limit,
                body,
            } => {
                n.kind = Kind::Loop;
                n.children = self.body(body, p, base, &id, "stmt");
                handler = on_limit.as_deref();
                label = "on-limit";
                n.children.push(Node::new(
                    Kind::Branch,
                    format!("after body: {}", expr(cond)),
                ));
                format!("until · max {}", max.unwrap_or_default())
            }
        };
        n.title = clean(&title);
        if let Some(h) = handler {
            let mut b = Node::new(Kind::Handler, label);
            b.children
                .push(self.step(h, p, base, format!("{id}/{label}")));
            n.handler = Some(Box::new(b))
        }
        n.step_id = id;
        n
    }
}

#[test]
fn for_in_exports_unevaluated_items_and_static_body_paths() {
    use dfl::json::{parse_json_line, Json};
    let source = r#"(dfl 1) (agent planner) (run plan planner "plan")
        (for-in task ("A" "B") :parallel 3 (log "visit"))
        (for-in task (output "plan") (log "visit"))"#;
    let base = env::current_dir().unwrap();
    let file = base.join("preview.dfl");
    let unit = dfl::load_preview_in(source, &file, &base, &base).unwrap();
    let mut preview = Preview {
        stack: vec![file],
        source_roots: vec![base.clone()],
        ..Preview::default()
    };
    let tree = preview.tree(&unit.program, &base, "root");
    assert_eq!(tree.children[1].details, ["item: \"A\"", "item: \"B\""]);
    assert_eq!(tree.children[2].details, ["items: (output \"plan\")"]);
    let mut out = vec![];
    export::workflow(&mut out, &mut preview, &unit, &base, "root").unwrap();
    let doc = parse_json_line(std::str::from_utf8(&out).unwrap()).unwrap();
    let steps = doc.get("steps").unwrap().as_array().unwrap();
    for (i, parallel) in [(1, 3), (2, 1)] {
        let step = &steps[i];
        assert_eq!(step.get("type").and_then(Json::as_str), Some("for-in"));
        assert_eq!(step.get("name").and_then(Json::as_str), Some("task"));
        assert_eq!(step.get("parallel").and_then(Json::as_u64), Some(parallel));
        let body = step.get("steps").unwrap().as_array().unwrap();
        let id = &tree.children[i].children[0].step_id;
        assert_eq!(*id, format!("root/stmt:{i}/stmt:0"));
        assert_eq!(
            body[0].get("step_id").and_then(Json::as_str),
            Some(id.as_str())
        );
    }
    let items = steps[1].get("items").unwrap().as_array().unwrap();
    assert_eq!(items[1].as_str(), Some("B"));
    let expr = steps[2].get("items").unwrap();
    assert_eq!(expr.get("type").and_then(Json::as_str), Some("output"));
}

#[test]
fn gate_preview_and_json_share_static_handler_paths() {
    use dfl::json::{parse_json_line, Json};
    let source = r#"(dfl 1)
        (gate review "Inspect {{prompt}}" :reads ("draft.md") :writes ((artifact "report.md"))
          :on-revise (log "revise") :on-reject (log "cleanup"))
        (gate final "Confirm")"#;
    let base = env::current_dir().unwrap();
    let file = base.join("preview.dfl");
    let unit = dfl::load_preview_in(source, &file, &base, &base).unwrap();
    let mut preview = Preview {
        stack: vec![file],
        source_roots: vec![base.clone()],
        ..Preview::default()
    };
    let tree = preview.tree(&unit.program, &base, "root");
    let gate = &tree.children[0];
    assert_eq!(gate.title, "gate review");
    assert_eq!(gate.details[0], "instructions: Inspect {{prompt}}");
    assert_eq!(gate.children.len(), 3);
    assert_eq!(tree.children[1].children.len(), 2);
    let mut out = vec![];
    export::workflow(&mut out, &mut preview, &unit, &base, "root").unwrap();
    let doc = parse_json_line(std::str::from_utf8(&out).unwrap()).unwrap();
    let steps = doc.get("steps").unwrap().as_array().unwrap();
    assert_eq!(steps[0].get("type").and_then(Json::as_str), Some("gate"));
    for (index, key) in [(1, "on_revise"), (2, "on_reject")] {
        let branch = &gate.children[index];
        let id = &branch.children[0].step_id;
        assert_eq!(*id, format!("root/stmt:0/{}", key.replace('_', "-")));
        assert_eq!(
            steps[0]
                .get(key)
                .unwrap()
                .get("step_id")
                .and_then(Json::as_str),
            Some(id.as_str())
        );
        assert_eq!(steps[1].get(key), Some(&Json::Null));
    }
}
