//! Versioned, structural JSON. Do not derive it from terminal labels or widths.
use super::{io, Path, Preview, Write};
use dfl::{
    ast::*,
    report::{
        json_optional_list as list, json_optional_string as opt, json_string as quote,
        json_string_array as strings,
    },
    sexp::Span,
    PreviewUnit,
};

fn object(fields: impl IntoIterator<Item = (&'static str, String)>) -> String {
    let fields = fields
        .into_iter()
        .map(|(key, value)| format!("\"{key}\":{value}"))
        .collect::<Vec<_>>();
    format!("{{{}}}", fields.join(","))
}
fn array<T>(values: &[T], render: impl FnMut(&T) -> String) -> String {
    format!(
        "[{}]",
        values.iter().map(render).collect::<Vec<_>>().join(",")
    )
}
fn nullable(value: Option<String>) -> String {
    value.unwrap_or_else(|| "null".into())
}
fn location(file: &Path, span: Span) -> String {
    object([
        ("file", quote(&file.to_string_lossy())),
        ("line", span.line.to_string()),
        ("column", span.col.to_string()),
    ])
}
fn agent(a: &AgentSpec, unit: &PreviewUnit) -> String {
    let model = a.model.as_ref().map(|m| {
        object([
            ("profile", quote(&m.name)),
            ("thinking", opt(m.thinking.as_deref())),
        ])
    });
    object([
        ("name", quote(&a.name)),
        ("source", location(unit.agent_source(&a.name), a.span)),
        ("import_origin", opt(a.import_origin.as_deref())),
        ("model", nullable(model)),
        ("workspace", opt(a.workspace.as_deref())),
        ("system_prompt", opt(a.system_prompt.as_deref())),
        ("instructions", opt(a.instructions.as_deref())),
        ("restrictions", opt(a.restrictions.as_deref())),
        ("tools", list(a.tools.as_deref())),
        ("exclude_tools", strings(&a.exclude_tools)),
        ("mcp", list(a.mcp.as_deref())),
        ("skills", list(a.skills.as_deref())),
        ("pi_flags", strings(&a.pi_flags)),
        ("codex_flags", strings(&a.codex_flags)),
    ])
}
fn spec(s: &DocumentSpec, unit: &PreviewUnit) -> String {
    let md = match &s.format {
        DocumentFormat::Markdown(md) => md,
        DocumentFormat::Json(json) => {
            return object([
                ("name", quote(&s.name)),
                ("source", location(unit.spec_source(&s.name), s.span)),
                ("format", quote("json")),
                ("schema", quote(&json.text)),
            ])
        }
    };
    object([
        ("name", quote(&s.name)),
        ("source", location(unit.spec_source(&s.name), s.span)),
        ("format", quote("markdown")),
        ("title", quote(&md.title)),
        (
            "sections",
            array(&md.sections, |v| {
                object([
                    ("heading", quote(&v.heading)),
                    ("required", v.required.to_string()),
                    ("nonempty", v.nonempty.to_string()),
                    ("min_items", nullable(v.min_items.map(|n| n.to_string()))),
                    ("values", strings(&v.values)),
                    ("instructions", opt(v.instructions.as_deref())),
                ])
            }),
        ),
    ])
}
fn path(p: &AgentPath) -> String {
    object([
        (
            "type",
            quote(match &p.kind {
                AgentPathKind::Workspace(_) => "file",
                AgentPathKind::Artifact(_) => "artifact",
            }),
        ),
        ("path", quote(p.path())),
        ("optional", p.optional.to_string()),
        ("spec", opt(p.spec.as_deref())),
    ])
}
fn expression(e: &Expr) -> String {
    use ExprKind::*;
    match &e.kind {
        Bool(v) => object([("type", quote("bool")), ("value", v.to_string())]),
        Str(v) => object([("type", quote("string")), ("value", quote(v))]),
        Artifact(v) => object([("type", quote("artifact")), ("path", quote(v))]),
        Param(v) => object([("type", quote("param")), ("name", quote(v))]),
        Selected(gate, id) => object([
            ("type", quote("call")),
            ("name", quote("selected?")),
            (
                "args",
                array(&[gate, id], |s| {
                    object([("type", quote("string")), ("value", quote(s))])
                }),
            ),
        ]),
        Output(v) => object([("type", quote("output")), ("name", quote(v))]),
        Call { name, args } => object([
            ("type", quote("call")),
            ("name", quote(name)),
            ("args", array(args, expression)),
        ]),
    }
}

// Stream recursive children directly: repeated calls must not accumulate copies
// of entire workflows or resource-backed prompts in memory.
pub(super) fn workflow(
    out: &mut dyn Write,
    preview: &mut Preview,
    unit: &PreviewUnit,
    base: &Path,
    prefix: &str,
) -> io::Result<()> {
    let p = &unit.program;
    let params = p.params.as_ref().map(|values| {
        array(values, |v| {
            object([
                ("name", quote(&v.name)),
                ("default", opt(v.default.as_deref())),
                ("description", opt(v.description.as_deref())),
            ])
        })
    });
    let file = preview.stack.last().expect("loaded workflow").clone();
    let mut header = object([
        ("schema_version", "1".into()),
        ("dfl_version", p.version.to_string()),
        ("file", quote(&file.to_string_lossy())),
        ("name", opt(p.name.as_deref())),
        ("description", opt(p.description.as_deref())),
        ("author", opt(p.author.as_deref())),
        ("hidden", p.hidden.to_string()),
        ("workspace", opt(p.workspace.as_deref())),
        ("log_dir", opt(p.log_dir.as_deref())),
        ("params", nullable(params)),
        ("agents", array(&p.agents, |a| agent(a, unit))),
        ("specs", array(&p.specs, |s| spec(s, unit))),
    ]);
    header.pop(); // Append the streamed steps before the closing brace.
    write!(out, r#"{header},"steps":"#)?;
    drop(header);
    Context {
        out,
        preview,
        program: p,
        file: &file,
        base,
    }
    .body(&p.body, prefix, "stmt")?;
    write!(out, "}}")
}
struct Context<'a> {
    out: &'a mut dyn Write,
    preview: &'a mut Preview,
    program: &'a Program,
    file: &'a Path,
    base: &'a Path,
}
impl Context<'_> {
    fn body(&mut self, body: &[Stmt], prefix: &str, segment: &str) -> io::Result<()> {
        write!(self.out, "[")?;
        for (i, s) in body.iter().enumerate() {
            if i > 0 {
                write!(self.out, ",")?;
            }
            self.step(s, &format!("{prefix}/{segment}:{i}"))?;
        }
        write!(self.out, "]")
    }
    fn optional(
        &mut self,
        key: &str,
        stmt: Option<&Stmt>,
        id: &str,
        segment: &str,
    ) -> io::Result<()> {
        write!(self.out, r#","{key}":"#)?;
        if let Some(s) = stmt {
            self.step(s, &format!("{id}/{segment}"))
        } else {
            write!(self.out, "null")
        }
    }
    fn step(&mut self, s: &Stmt, id: &str) -> io::Result<()> {
        self.preview.count += 1;
        write!(
            self.out,
            r#"{{"step_id":{},"source":{},"#,
            quote(id),
            location(self.file, s.span)
        )?;
        use StmtKind::*;
        match &s.kind {
            Gate {
                name,
                instructions,
                reads,
                writes,
                on_revise,
                on_reject,
                choices,
            } => {
                write!(
                    self.out,
                    r#""type":"gate","name":{},"instructions":{},"reads":{},"writes":{}"#,
                    quote(name),
                    quote(instructions),
                    array(reads, path),
                    array(writes, path)
                )?;
                if let Some(spec) = choices {
                    let value = match &spec.source {
                        dfl::ast::ChoiceSource::Inline(items) => dfl::choices::Options {
                            items: items.clone(),
                            multiple: spec.multiple,
                            custom: spec.custom,
                        }
                        .json(),
                        dfl::ast::ChoiceSource::File(file) => object([
                            ("file", path(file)),
                            ("multiple", spec.multiple.to_string()),
                            ("custom", spec.custom.to_string()),
                        ]),
                    };
                    write!(self.out, r#", "choices":{value}"#)?;
                }
                self.optional("on_revise", on_revise.as_deref(), id, "on-revise")?;
                self.optional("on_reject", on_reject.as_deref(), id, "on-reject")?;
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
                write!(
                    self.out,
                    r#""type":"run","name":{},"agent":{},"prompt":{},"reads":{},"writes":{},"retries":{retries}"#,
                    quote(name.as_ref().unwrap_or(agent)),
                    quote(agent),
                    quote(prompt),
                    array(reads, path),
                    array(writes, path)
                )?;
                self.optional("on_fail", on_fail.as_deref(), id, "on-fail")?;
            }
            Validate {
                path: target,
                on_fail,
            } => {
                write!(self.out, r#""type":"validate","path":{}"#, path(target))?;
                self.optional("on_fail", on_fail.as_deref(), id, "on-fail")?;
            }
            Shell {
                name,
                command,
                env,
                timeout,
                on_fail,
            } => {
                let env = array(env, |(k, v)| {
                    object([("name", quote(k)), ("value", quote(v))])
                });
                write!(
                    self.out,
                    r#""type":"shell","name":{},"command":{},"timeout":{},"env":{env}"#,
                    opt(name.as_deref()),
                    quote(command),
                    opt(timeout.as_deref())
                )?;
                self.optional("on_fail", on_fail.as_deref(), id, "on-fail")?;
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
                let env_json = array(env, |(k, v)| {
                    object([("name", quote(k)), ("value", quote(v))])
                });
                write!(
                    self.out,
                    r#""type":"run-script","name":{},"target":{},"interpreter":{},"args":{},"timeout":{},"env":{env_json}"#,
                    opt(name.as_deref()),
                    quote(target.path()),
                    opt(interpreter.as_deref()),
                    strings(args),
                    opt(timeout.as_deref())
                )?;
                self.optional("on_fail", on_fail.as_deref(), id, "on-fail")?;
            }
            RunFile {
                name,
                target,
                params,
                on_fail,
            } => {
                let args = params
                    .iter()
                    .map(|(k, v)| format!("{}:{}", quote(k), quote(v)))
                    .collect::<Vec<_>>()
                    .join(",");
                write!(
                    self.out,
                    r#""type":"run-file","name":{},"target":{},"params":{{{args}}},"workflow":"#,
                    opt(name.as_deref()),
                    quote(target.path())
                )?;
                match self
                    .preview
                    .child(self.program, self.base, target, s, |preview, unit, ws| {
                        workflow(self.out, preview, unit, ws, &format!("{id}/child"))
                    }) {
                    Ok(written) => {
                        written?;
                        write!(self.out, r#","diagnostic":null"#)?;
                    }
                    Err(e) => write!(self.out, r#"null,"diagnostic":{}"#, quote(&e.to_string()))?,
                }
                self.optional("on_fail", on_fail.as_deref(), id, "on-fail")?;
            }
            Log { message } => write!(self.out, r#""type":"log","message":{}"#, quote(message))?,
            Fail { message } => write!(self.out, r#""type":"fail","message":{}"#, quote(message))?,
            Return { value } => write!(
                self.out,
                r#""type":"return","value":{}"#,
                nullable(value.as_ref().map(expression))
            )?,
            Seq { body } => {
                write!(self.out, r#""type":"seq","steps":"#)?;
                self.body(body, id, "stmt")?;
            }
            Parallel { body } => {
                write!(self.out, r#""type":"parallel","steps":"#)?;
                let outer = self.preview.in_parallel;
                self.preview.in_parallel = true;
                self.body(body, id, "branch")?;
                self.preview.in_parallel = outer;
            }
            If {
                cond,
                then_branch,
                else_branch,
            } => {
                write!(
                    self.out,
                    r#""type":"if","condition":{},"then":"#,
                    expression(cond)
                )?;
                self.step(then_branch, &format!("{id}/then"))?;
                self.optional("else", else_branch.as_deref(), id, "else")?;
            }
            ForIn {
                name,
                source,
                parallel,
                body,
            } => {
                let items = match source {
                    ForSource::Literal(values) => strings(values),
                    ForSource::Expr(value) => expression(value),
                };
                write!(
                    self.out,
                    r#""type":"for-in","name":{},"items":{items},"parallel":{parallel},"steps":"#,
                    quote(name)
                )?;
                let outer = self.preview.in_parallel;
                self.preview.in_parallel |= *parallel > 1;
                self.body(body, id, "stmt")?;
                self.preview.in_parallel = outer;
            }
            Until {
                cond,
                max,
                on_limit,
                body,
            } => {
                write!(
                    self.out,
                    r#""type":"until","condition":{},"max":{},"steps":"#,
                    expression(cond),
                    max.expect("validated until")
                )?;
                self.body(body, id, "stmt")?;
                self.optional("on_limit", on_limit.as_deref(), id, "on-limit")?;
            }
        }
        write!(self.out, "}}")
    }
}
