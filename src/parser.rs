//! Converts S-expressions into a typed DFL AST.

use crate::ast::{
    is_valid_param_name, AgentPath, AgentSpec, AgentVars, Choice, ChoiceSource, DocumentSpec, Expr,
    ExprKind, ForSource, GateChoices, Locator, ModelProfile, ModelProfiles, ModelRef, ParamSpec,
    Params, Program, Section, Stmt, StmtKind,
};
use crate::error::{Error, Result};
use crate::sexp::{self, Sexp, SexpKind, Span};

pub fn parse_program(source: &str) -> Result<Program> {
    crate::loader::load(source, None, None)
}

#[derive(Debug)]
pub(crate) struct Include {
    pub prefix: Option<String>,
    pub target: Locator,
    pub span: Span,
}

type ResourceReader<'a> = dyn FnMut(&str, Span) -> Result<String> + 'a;

pub(crate) fn parse_unit(
    source: &str,
    resource: &mut ResourceReader<'_>,
) -> Result<(Program, Vec<Include>)> {
    let forms = sexp::parse(source)?;
    let first = forms
        .first()
        .ok_or_else(|| Error::parse("empty program: expected (dfl 1)", None))?;
    let version_form = match &first.kind {
        SexpKind::List(items) => items,
        _ => return Err(Error::parse("first form must be (dfl 1)", Some(first.span))),
    };
    let head = head_symbol(version_form, "(dfl 1)", first.span)?;
    if head != "dfl" {
        return Err(Error::parse("first form must be (dfl 1)", Some(first.span)));
    }
    if version_form.len() < 2 {
        return Err(Error::parse(
            "version form must be (dfl 1)",
            Some(first.span),
        ));
    }
    let version = as_int(&version_form[1], "dfl version")?;
    if version != 1 {
        return Err(Error::parse(
            format!("unsupported DFL version: {version}; expected (dfl 1)"),
            Some(version_form[1].span),
        ));
    }
    let mut options = std::collections::HashMap::new();
    let mut library = false;
    let mut hidden = false;
    let mut isolate = None;
    let mut workspace: Option<String> = None;
    let mut log_dir: Option<String> = None;
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut author: Option<String> = None;
    let mut params: Option<Vec<ParamSpec>> = None;
    let mut i = 2;
    while i < version_form.len() {
        let kw_sexp = &version_form[i];
        let kw = kw_sexp.keyword().ok_or_else(|| {
            Error::parse(
                "dfl: expected a keyword option after the version",
                Some(kw_sexp.span),
            )
        })?;
        let value = version_form.get(i + 1).ok_or_else(|| {
            Error::parse(format!("dfl: key :{kw} has no value"), Some(kw_sexp.span))
        })?;
        if options.insert(kw, kw_sexp.span).is_some() {
            return Err(Error::parse(
                format!("dfl: duplicate key :{kw}"),
                Some(kw_sexp.span),
            ));
        }
        match kw {
            "type" => library = match value.symbol() {
                Some("library") => true,
                Some("workflow") => false,
                _ => return Err(Error::parse("dfl :type must be workflow or library", Some(value.span))),
            },
            "hidden" | "isolate" => match value.kind {
                SexpKind::Bool(flag) if kw == "hidden" => hidden = flag,
                SexpKind::Bool(flag) => isolate = Some(flag),
                _ => return Err(Error::parse(format!("dfl :{kw} must be #t or #f"), Some(value.span))),
            },
            "workspace" => workspace = Some(as_string(value, "dfl :workspace")?.to_string()),
            "log-dir" => log_dir = Some(as_string(value, "dfl :log-dir")?.to_string()),
            "name" => name = Some(as_string(value, "dfl :name")?.to_string()),
            "description" => description = Some(as_string(value, "dfl :description")?.to_string()),
            "author" => author = Some(as_string(value, "dfl :author")?.to_string()),
            "params" => params = Some(parse_params(value)?),
            other => return Err(Error::parse(
                format!("dfl: unknown key :{other}; supported keys are :type, :hidden, :isolate, :workspace, :log-dir, :name, :description, :author, and :params"),
                Some(kw_sexp.span),
            )),
        }
        i += 2;
    }

    if library {
        for key in ["workspace", "log-dir", "params", "hidden", "isolate"] {
            if let Some(span) = options.get(key) {
                return Err(Error::parse(
                    format!("dfl :{key} is not allowed in a library"),
                    Some(*span),
                ));
            }
        }
    }
    let mut includes = Vec::new();
    let mut agents = Vec::new();
    let mut specs = Vec::new();
    let mut body = Vec::new();
    for form in &forms[1..] {
        let items = as_list(form, "top-level form")?;
        let head = head_symbol(items, "top-level form", form.span)?;
        if head == "agent" {
            agents.push(parse_agent(items, form.span, resource)?);
        } else if head == "spec" {
            specs.push(parse_spec(items, form.span, resource)?);
        } else if head == "include" {
            if items.len() == 1 {
                return Err(Error::parse(
                    "include requires at least one item",
                    Some(form.span),
                ));
            }
            for item in &items[1..] {
                let (prefix, target) = match &item.kind {
                    SexpKind::List(pair)
                        if pair.len() == 2
                            && (pair[0].symbol() != Some("artifact")
                                || matches!(pair[1].kind, SexpKind::ResourcePath(_))) =>
                    {
                        let name = as_symbol(&pair[0], "include prefix")?;
                        if name.is_empty() || name.contains('.') {
                            return Err(Error::parse(
                                "include prefix must be a nonempty symbol without dots",
                                Some(pair[0].span),
                            ));
                        }
                        (
                            Some(name.to_string()),
                            parse_locator(&pair[1], "include", false)?,
                        )
                    }
                    _ => (None, parse_locator(item, "include", false)?),
                };
                includes.push(Include {
                    prefix,
                    target,
                    span: item.span,
                });
            }
        } else {
            body.push(parse_stmt_items(items, form.span)?);
        }
    }

    Ok((
        Program {
            version: version as u32,
            library,
            hidden,
            isolate,
            source_root: None,
            dependencies: Vec::new(),
            workspace,
            log_dir,
            name,
            description,
            author,
            params,
            agents,
            specs,
            body,
            span: first.span,
        },
        includes,
    ))
}

fn contract_options<'a>(
    items: &'a [Sexp],
    form: &str,
    allowed: &[&str],
) -> Result<std::collections::HashMap<&'a str, &'a Sexp>> {
    let mut options = std::collections::HashMap::new();
    for pair in items.chunks(2) {
        let key = &pair[0];
        let kw = key
            .keyword()
            .ok_or_else(|| Error::parse(format!("{form}: expected a keyword"), Some(key.span)))?;
        if !allowed.contains(&kw) {
            return Err(Error::parse(
                format!("{form}: unknown key :{kw}"),
                Some(key.span),
            ));
        }
        let value = pair.get(1).ok_or_else(|| {
            Error::parse(format!("{form}: missing value for :{kw}"), Some(key.span))
        })?;
        if options.insert(kw, value).is_some() {
            return Err(Error::parse(
                format!("{form}: duplicate key :{kw}"),
                Some(key.span),
            ));
        }
    }
    Ok(options)
}

fn contract_line(item: &Sexp, what: &str) -> Result<String> {
    let line = as_string(item, what)?;
    if line.is_empty()
        || line.contains(['\n', '\r', '\0'])
        || line.trim_matches([' ', '\t']) != line
    {
        return Err(Error::parse(
            format!(
                "{what}: expected a nonempty single line without NUL or surrounding spaces or tabs"
            ),
            Some(item.span),
        ));
    }
    Ok(line.to_owned())
}

fn parse_spec(
    items: &[Sexp],
    span: Span,
    resource: &mut ResourceReader<'_>,
) -> Result<DocumentSpec> {
    use crate::ast::{DocumentFormat, JsonSpec, MarkdownSpec};
    let name = items
        .get(1)
        .ok_or_else(|| Error::parse("spec: name is required", Some(span)))?;
    let name = as_symbol(name, "spec: name")?.to_owned();
    let options = contract_options(
        &items[2..],
        "spec",
        &["format", "title", "sections", "schema"],
    )?;
    let required = |key: &str| {
        options
            .get(key)
            .copied()
            .ok_or_else(|| Error::parse(format!("spec '{name}': missing :{key}"), Some(span)))
    };
    let format = required("format")?;
    if format.symbol() == Some("json") {
        if options.contains_key("title") || options.contains_key("sections") {
            return Err(Error::parse(
                "spec: :title and :sections require :format markdown",
                Some(span),
            ));
        }
        let value = required("schema")?;
        let (text, source) = match &value.kind {
            SexpKind::String(text) => (text.clone(), "inline schema"),
            SexpKind::ResourcePath(path) => {
                let text = resource(path, value.span).map_err(|mut error| {
                    error.message = format!("spec '{name}' :schema: {}", error.message);
                    error
                })?;
                (text, path.as_str())
            }
            _ => {
                return Err(Error::parse(
                    "spec :schema expects a JSON string or resource locator",
                    Some(value.span),
                ))
            }
        };
        let schema = crate::contracts::json_schema::compile(&text).map_err(|e| {
            Error::parse(format!("spec '{name}' ({source}): {e}"), Some(value.span))
        })?;
        return Ok(DocumentSpec {
            name,
            span,
            format: DocumentFormat::Json(JsonSpec {
                text,
                schema: schema.into(),
            }),
        });
    }
    if options.contains_key("schema") {
        return Err(Error::parse(
            "spec: :schema requires :format json",
            Some(span),
        ));
    }
    if format.symbol() != Some("markdown") {
        return Err(Error::parse(
            "spec: expected :format markdown or json",
            Some(format.span),
        ));
    }
    let title = contract_line(required("title")?, "spec :title")?;
    let list = required("sections")?;
    let mut sections = Vec::new();
    let mut headings = std::collections::HashSet::new();
    for item in as_list(list, "spec :sections")? {
        let section = parse_section(item)?;
        if !headings.insert(section.heading.clone()) {
            return Err(Error::parse(
                format!("spec '{name}': duplicate section '{}'", section.heading),
                Some(item.span),
            ));
        }
        sections.push(section);
    }
    if sections.is_empty() {
        return Err(Error::parse(
            "spec :sections must not be empty",
            Some(list.span),
        ));
    }
    Ok(DocumentSpec {
        name,
        format: DocumentFormat::Markdown(MarkdownSpec { title, sections }),
        span,
    })
}

fn parse_section(item: &Sexp) -> Result<Section> {
    let parts = as_list(item, "section")?;
    if parts.len() < 2 || parts[0].symbol() != Some("section") {
        return Err(Error::parse(
            "expected (section \"heading\" ...)",
            Some(item.span),
        ));
    }
    let heading = contract_line(&parts[1], "section heading")?;
    let options = contract_options(
        &parts[2..],
        "section",
        &["required", "nonempty", "min-items", "enum", "instructions"],
    )?;
    if ["nonempty", "min-items", "enum"]
        .iter()
        .filter(|key| options.contains_key(**key))
        .count()
        > 1
    {
        return Err(Error::parse(
            "section: use at most one of :nonempty, :min-items and :enum",
            Some(item.span),
        ));
    }
    let boolean = |key: &str, default| match options.get(key) {
        None => Ok(default),
        Some(value) => match value.kind {
            SexpKind::Bool(b) => Ok(b),
            _ => Err(Error::parse(
                format!("section :{key} must be a boolean"),
                Some(value.span),
            )),
        },
    };
    let min_items = if let Some(value) = options.get("min-items") {
        let count = as_int(value, "section :min-items")?;
        Some(
            usize::try_from(count)
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| {
                    Error::parse(
                        "section :min-items must be a positive integer",
                        Some(value.span),
                    )
                })?,
        )
    } else {
        None
    };
    let mut values = Vec::new();
    if let Some(list) = options.get("enum") {
        for item in as_list(list, "section :enum")? {
            let value = contract_line(item, "section :enum")?;
            if crate::markdown::reserved_line(&value) {
                return Err(Error::parse(
                    "section :enum cannot contain a heading or opening fence",
                    Some(item.span),
                ));
            }
            if values.contains(&value) {
                return Err(Error::parse(
                    format!("section :enum: duplicate value '{value}'"),
                    Some(item.span),
                ));
            }
            values.push(value);
        }
        if values.is_empty() {
            return Err(Error::parse(
                "section :enum must not be empty",
                Some(list.span),
            ));
        }
    }
    let instructions = if let Some(value) = options.get("instructions") {
        let text = as_string(value, "section :instructions")?;
        if text.trim().is_empty() || text.contains('\0') {
            return Err(Error::parse(
                "section :instructions must be nonblank and contain no NUL",
                Some(value.span),
            ));
        }
        Some(text.to_owned())
    } else {
        None
    };
    Ok(Section {
        heading,
        required: boolean("required", true)?,
        nonempty: boolean("nonempty", false)?,
        min_items,
        values,
        instructions,
    })
}

fn parse_params(value: &Sexp) -> Result<Vec<ParamSpec>> {
    let items = as_list(value, "dfl :params")?;
    let mut specs = Vec::with_capacity(items.len());
    for item in items {
        let decl = as_list(item, "dfl :params entry")?;
        let name_sexp = decl.first().ok_or_else(|| {
            Error::parse(
                "dfl :params entry must be (name [:default \"value\"] [:description \"text\"])",
                Some(item.span),
            )
        })?;
        let name = as_symbol(name_sexp, "dfl :params name")?.to_string();
        let mut default: Option<String> = None;
        let mut description: Option<String> = None;
        let mut i = 1;
        while i < decl.len() {
            let kw_sexp = &decl[i];
            let kw = kw_sexp.keyword().ok_or_else(|| {
                Error::parse(
                    "dfl :params entry: expected keyword :default or :description",
                    Some(kw_sexp.span),
                )
            })?;
            let value = decl.get(i + 1).ok_or_else(|| {
                Error::parse(
                    format!("dfl :params entry: key :{kw} has no value"),
                    Some(kw_sexp.span),
                )
            })?;
            match kw {
                "default" => {
                    if default.is_some() {
                        return Err(Error::parse(
                            "dfl :params entry: duplicate key :default",
                            Some(kw_sexp.span),
                        ));
                    }
                    default = Some(as_string(value, "dfl :params :default")?.to_string());
                }
                "description" => {
                    if description.is_some() {
                        return Err(Error::parse(
                            "dfl :params entry: duplicate key :description",
                            Some(kw_sexp.span),
                        ));
                    }
                    description = Some(as_string(value, "dfl :params :description")?.to_string());
                }
                other => {
                    return Err(Error::parse(
                        format!(
                            "dfl :params entry: unknown key :{other}; supported keys are :default and :description"
                        ),
                        Some(kw_sexp.span),
                    ))
                }
            }
            i += 2;
        }
        specs.push(ParamSpec {
            name,
            default,
            description,
            span: item.span,
        });
    }
    Ok(specs)
}

fn agent_text(value: &Sexp, resource: &mut ResourceReader<'_>) -> Result<String> {
    match &value.kind {
        SexpKind::String(text) => return Ok(text.clone()),
        SexpKind::ResourcePath(path) => return resource(path, value.span),
        SexpKind::List(items) => match items.first().and_then(Sexp::symbol) {
            Some("concat") if items.len() > 1 => {
                return items[1..]
                    .iter()
                    .map(|part| agent_text(part, resource))
                    .collect();
            }
            _ => {}
        },
        _ => {}
    }
    Err(Error::parse(
        "expected a string, #\"resource path\", or (concat text ...)",
        Some(value.span),
    ))
}

fn parse_agent(items: &[Sexp], span: Span, resource: &mut ResourceReader<'_>) -> Result<AgentSpec> {
    let name_sexp = items
        .get(1)
        .ok_or_else(|| Error::parse("agent: name is required", Some(span)))?;
    let name = as_symbol(name_sexp, "agent: name")?.to_string();
    let mut system_prompt = None;
    let mut instructions = None;
    let mut restrictions = None;
    let mut model: Option<ModelRef> = None;
    let mut workspace: Option<String> = None;
    let mut tools: Option<Vec<String>> = None;
    let mut exclude_tools = Vec::new();
    let mut mcp: Option<Vec<String>> = None;
    let mut skills: Option<Vec<String>> = None;
    let mut pi_flags = Vec::new();
    let mut codex_flags = None;

    let mut i = 2;
    while i < items.len() {
        let kw_sexp = &items[i];
        let kw = kw_sexp.keyword().ok_or_else(|| {
            Error::parse(
                "agent: expected key :system-prompt, :instructions, :restrictions, :model, :workspace, :tools, :exclude-tools, :mcp, :skills, :pi-flags, or :codex-flags",
                Some(kw_sexp.span),
            )
        })?;
        let value = items.get(i + 1).ok_or_else(|| {
            Error::parse(format!("agent: key :{kw} has no value"), Some(kw_sexp.span))
        })?;
        match kw {
            "prompt" | "reads" | "writes" => {
                return Err(Error::parse(
                    format!("agent: :{kw} is not allowed here; supply the prompt and paths on run"),
                    Some(kw_sexp.span),
                ));
            }
            "system-prompt" | "instructions" | "restrictions" => {
                let mut paths = Vec::new();
                let text = agent_text(value, &mut |path, span| {
                    paths.push(format!("{path:?}"));
                    resource(path, span)
                })
                .map_err(|mut error| {
                    error.message = format!("agent '{name}': :{kw}: {}", error.message);
                    error
                })?;
                // Only the last value must be nonblank. Keep its resource context
                // until we know whether a later option replaces it.
                let text = if !paths.is_empty() && text.trim().is_empty() {
                    Err(Error::validate(
                        format!(
                            "agent '{name}': :{kw} must not be empty; resources: {}",
                            paths.join(", ")
                        ),
                        Some(value.span),
                    ))
                } else {
                    Ok(text)
                };
                match kw {
                    "system-prompt" => system_prompt = Some(text),
                    "instructions" => instructions = Some(text),
                    _ => restrictions = Some(text),
                }
            }
            "model" => model = Some(parse_model_ref(value, "agent :model")?),
            "workspace" => workspace = Some(as_string(value, "agent :workspace")?.to_string()),
            "tools" => tools = Some(parse_tool_list(value, "agent :tools")?),
            "exclude-tools" => exclude_tools = parse_tool_list(value, "agent :exclude-tools")?,
            "mcp" => mcp = Some(parse_tool_list(value, "agent :mcp")?),
            "skills" => skills = Some(parse_string_list(value, "agent :skills")?),
            "pi-flags" => pi_flags = parse_string_list(value, "agent :pi-flags")?,
            "codex-flags" => {
                if codex_flags.is_some() {
                    return Err(Error::parse(
                        "agent: duplicate key :codex-flags",
                        Some(kw_sexp.span),
                    ));
                }
                let flags = parse_string_list(value, "agent :codex-flags")?;
                crate::ast::validate_codex_flags(&flags, false).map_err(|message| {
                    Error::parse(
                        format!("agent '{name}': :codex-flags: {message}"),
                        Some(value.span),
                    )
                })?;
                codex_flags = Some(flags);
            }
            other => {
                return Err(Error::parse(
                    format!("agent: unknown key :{other}"),
                    Some(kw_sexp.span),
                ))
            }
        }
        i += 2;
    }

    Ok(AgentSpec {
        step_id: String::new(),
        step_addr: String::new(),
        name,
        import_origin: None,
        retries: 0,
        session_dir: None,
        correction: false,
        prompt: String::new(),
        system_prompt: system_prompt.transpose()?,
        instructions: instructions.transpose()?,
        restrictions: restrictions.transpose()?,
        model,
        resolved_profile: None,
        vars: AgentVars::default(),
        workspace,
        reads: Vec::new(),
        writes: Vec::new(),
        tools,
        exclude_tools,
        mcp,
        skills,
        resolved_skills: Vec::new(),
        pi_flags,
        codex_flags: codex_flags.unwrap_or_default(),
        span,
    })
}

fn parse_stmt_node(sexp: &Sexp) -> Result<Stmt> {
    let items = as_list(sexp, "statement")?;
    parse_stmt_items(items, sexp.span)
}

fn parse_stmt_items(items: &[Sexp], span: Span) -> Result<Stmt> {
    let head = head_symbol(items, "statement", span)?;
    match head {
        "run" => parse_run(items, span),
        "gate" => parse_gate(items, span),
        "validate" => parse_validate(items, span),
        "run-file" => {
            if items.len() < 2 {
                return Err(Error::parse(
                    "run-file: expected (run-file [name] locator [\"prompt\" | :param \"value\"]... [:on-fail <statement>])",
                    Some(span),
                ));
            }
            let (name, target, mut i) = match &items[1].kind {
                SexpKind::Symbol(name) => {
                    let target_sexp = items.get(2).ok_or_else(|| {
                        Error::parse("run-file: locator is missing", Some(span))
                    })?;
                    (
                        Some(name.clone()),
                        parse_locator(target_sexp, "run-file", true)?,
                        3,
                    )
                }
                _ => (
                    None,
                    parse_locator(&items[1], "run-file", true)?,
                    2,
                ),
            };
            let mut params = Params::new();
            let mut on_fail = None;
            // Backwards-compatible positional prompt becomes the `prompt` param.
            if let Some(sexp) = items.get(i) {
                if matches!(sexp.kind, SexpKind::String(_)) {
                    let prompt = as_string(sexp, "run-file: prompt")?.to_string();
                    params.insert("prompt".to_string(), prompt);
                    i += 1;
                }
            }
            while i < items.len() {
                let kw_sexp = &items[i];
                let kw = kw_sexp.keyword().ok_or_else(|| {
                    Error::parse(
                        "run-file: expected keyword parameter or :on-fail",
                        Some(kw_sexp.span),
                    )
                })?;
                if kw == "on-fail" {
                    if on_fail.is_some() {
                        return Err(Error::parse(
                            "run-file: duplicate :on-fail",
                            Some(kw_sexp.span),
                        ));
                    }
                    let value = items.get(i + 1).ok_or_else(|| {
                        Error::parse("run-file: key :on-fail has no value", Some(kw_sexp.span))
                    })?;
                    if matches!(value.kind, SexpKind::String(_)) {
                        return Err(Error::parse(
                            "run-file: 'on-fail' is reserved for the fallback clause and cannot be used as a parameter name",
                            Some(kw_sexp.span),
                        ));
                    }
                    on_fail = Some(Box::new(parse_stmt_node(value)?));
                    i += 2;
                    continue;
                }
                if !is_valid_param_name(kw) {
                    return Err(Error::parse(
                        format!("run-file: invalid parameter name '{kw}'"),
                        Some(kw_sexp.span),
                    ));
                }
                let value = items.get(i + 1).ok_or_else(|| {
                    Error::parse(
                        format!("run-file: key :{kw} has no value"),
                        Some(kw_sexp.span),
                    )
                })?;
                let value = as_string(value, &format!("run-file: parameter :{kw}"))?.to_string();
                if params.contains_key(kw) {
                    return Err(Error::parse(
                        format!("run-file: duplicate parameter :{kw}"),
                        Some(kw_sexp.span),
                    ));
                }
                params.insert(kw.to_string(), value);
                i += 2;
            }
            Ok(Stmt {
                kind: StmtKind::RunFile {
                    name,
                    target,
                    params,
                    on_fail,
                },
                span,
            })
        }
        "log" => {
            if items.len() != 2 {
                return Err(Error::parse("log: expected (log \"message\")", Some(span)));
            }
            let message = as_string(&items[1], "log: message")?.to_string();
            Ok(Stmt {
                kind: StmtKind::Log { message },
                span,
            })
        }
        "fail" => {
            if items.len() != 2 {
                return Err(Error::parse(
                    "fail: expected (fail \"message\")",
                    Some(span),
                ));
            }
            let message = as_string(&items[1], "fail: message")?.to_string();
            Ok(Stmt {
                kind: StmtKind::Fail { message },
                span,
            })
        }
        "return" => {
            if items.len() > 2 {
                return Err(Error::parse(
                    "return: expected (return [expression])",
                    Some(span),
                ));
            }
            let value = if items.len() == 2 {
                Some(parse_expr(&items[1])?)
            } else {
                None
            };
            Ok(Stmt {
                kind: StmtKind::Return { value },
                span,
            })
        }
        "run-script" => parse_run_script(items, span),
        "shell" => parse_shell(items, span),
        "seq" | "parallel" => {
            let mut body = Vec::new();
            for item in &items[1..] {
                body.push(parse_stmt_node(item)?);
            }
            let kind = if head == "seq" {
                StmtKind::Seq { body }
            } else {
                StmtKind::Parallel { body }
            };
            Ok(Stmt { kind, span })
        }
        "if" => {
            if items.len() < 3 || items.len() > 4 {
                return Err(Error::parse(
                    "if: expected (if <condition> <then> [<else>])",
                    Some(span),
                ));
            }
            let cond = parse_expr(&items[1])?;
            let then_branch = Box::new(parse_stmt_node(&items[2])?);
            let else_branch = if items.len() == 4 {
                Some(Box::new(parse_stmt_node(&items[3])?))
            } else {
                None
            };
            Ok(Stmt {
                kind: StmtKind::If {
                    cond,
                    then_branch,
                    else_branch,
                },
                span,
            })
        }
        "for-in" => parse_for_in(items, span),
        "until" => parse_until(items, span),
        other => Err(Error::parse(
            format!(
                "unknown form '{other}'; expected run, gate, validate, run-file, run-script, log, fail, shell, return, seq, parallel, if, for-in, or until"
            ),
            Some(span),
        )),
    }
}

fn parse_locator(sexp: &Sexp, form: &str, allow_artifact: bool) -> Result<Locator> {
    match &sexp.kind {
        SexpKind::String(path) => Ok(Locator::workspace(path.clone(), Some(sexp.span))),
        SexpKind::ResourcePath(path) => Ok(Locator::resource(path.clone(), Some(sexp.span))),
        SexpKind::List(parts) if parts.len() == 2 && parts[0].symbol() == Some("artifact") => {
            if !allow_artifact {
                return Err(Error::parse(
                    "include: (artifact ...) locators are not allowed",
                    Some(sexp.span),
                ));
            }
            Ok(Locator::artifact(
                as_string(&parts[1], &format!("{form}: artifact path"))?.to_string(),
                Some(sexp.span),
            ))
        }
        _ => {
            let expected = if allow_artifact {
                "expected a locator string, #\"resource path\", or (artifact \"path\")"
            } else {
                "expected a locator string or #\"resource path\""
            };
            Err(Error::parse(format!("{form}: {expected}"), Some(sexp.span)))
        }
    }
}

fn parse_run_script(items: &[Sexp], span: Span) -> Result<Stmt> {
    const USAGE: &str = "run-script: expected (run-script [name] locator [:interpreter \"exe\"] [:args (\"arg\" ...)] [:env ((\"NAME\" \"value\") ...)] [:timeout \"duration\"] [:on-fail <statement>])";
    if items.len() < 2 {
        return Err(Error::parse(USAGE, Some(span)));
    }
    let (name, target, mut i) = match &items[1].kind {
        SexpKind::Symbol(name) => {
            let target_sexp = items
                .get(2)
                .ok_or_else(|| Error::parse("run-script: locator is missing", Some(span)))?;
            (
                Some(name.clone()),
                parse_locator(target_sexp, "run-script", true)?,
                3,
            )
        }
        _ => (None, parse_locator(&items[1], "run-script", true)?, 2),
    };
    let mut interpreter = None;
    let mut args = None;
    let mut env = None;
    let mut timeout = None;
    let mut on_fail = None;
    while i < items.len() {
        let kw_sexp = &items[i];
        let kw = kw_sexp.keyword().ok_or_else(|| {
            Error::parse(
                "run-script: expected keyword :interpreter, :args, :env, :timeout, or :on-fail",
                Some(kw_sexp.span),
            )
        })?;
        let value = items.get(i + 1).ok_or_else(|| {
            Error::parse(
                format!("run-script: key :{kw} has no value"),
                Some(kw_sexp.span),
            )
        })?;
        match kw {
            "interpreter" => {
                if interpreter.is_some() {
                    return Err(Error::parse(
                        "run-script: duplicate :interpreter",
                        Some(kw_sexp.span),
                    ));
                }
                interpreter = Some(as_string(value, "run-script :interpreter")?.to_string());
            }
            "args" => {
                if args.is_some() {
                    return Err(Error::parse(
                        "run-script: duplicate :args",
                        Some(kw_sexp.span),
                    ));
                }
                args = Some(parse_string_list(value, "run-script :args")?);
            }
            "env" => {
                if env.is_some() {
                    return Err(Error::parse(
                        "run-script: duplicate :env",
                        Some(kw_sexp.span),
                    ));
                }
                env = Some(parse_step_env(value, "run-script")?);
            }
            "timeout" => {
                if timeout.is_some() {
                    return Err(Error::parse(
                        "run-script: duplicate :timeout",
                        Some(kw_sexp.span),
                    ));
                }
                timeout = Some(as_string(value, "run-script :timeout")?.to_string());
            }
            "on-fail" => {
                if on_fail.is_some() {
                    return Err(Error::parse(
                        "run-script: duplicate :on-fail",
                        Some(kw_sexp.span),
                    ));
                }
                on_fail = Some(Box::new(parse_stmt_node(value)?));
            }
            other => {
                return Err(Error::parse(
                    format!("run-script: unknown key :{other}"),
                    Some(kw_sexp.span),
                ))
            }
        }
        i += 2;
    }
    Ok(Stmt {
        kind: StmtKind::RunScript {
            name,
            target,
            interpreter,
            args: args.unwrap_or_default(),
            env: env.unwrap_or_default(),
            timeout,
            on_fail,
        },
        span,
    })
}

fn parse_shell(items: &[Sexp], span: Span) -> Result<Stmt> {
    const USAGE: &str = "shell: expected (shell [name] \"command\" [:timeout \"duration\"] [:env ((\"NAME\" \"value\") ...)] [:on-fail <statement>])";
    if items.len() < 2 {
        return Err(Error::parse(USAGE, Some(span)));
    }
    let (name, command, mut i) =
        match &items[1].kind {
            SexpKind::String(command) => (None, command.clone(), 2),
            SexpKind::Symbol(name) => {
                let command_sexp = items
                    .get(2)
                    .ok_or_else(|| Error::parse("shell: command string is missing", Some(span)))?;
                let command = as_string(command_sexp, "shell: command")?.to_string();
                (Some(name.clone()), command, 3)
            }
            _ => return Err(Error::parse(
                "shell: expected a command string or an output name followed by a command string",
                Some(items[1].span),
            )),
        };
    let mut timeout = None;
    let mut env = None;
    let mut on_fail = None;
    while i < items.len() {
        let kw_sexp = &items[i];
        let kw = kw_sexp.keyword().ok_or_else(|| {
            Error::parse(
                "shell: expected keyword :timeout, :env, or :on-fail",
                Some(kw_sexp.span),
            )
        })?;
        let value = items.get(i + 1).ok_or_else(|| {
            Error::parse(format!("shell: key :{kw} has no value"), Some(kw_sexp.span))
        })?;
        match kw {
            "timeout" => {
                if timeout.is_some() {
                    return Err(Error::parse(
                        "shell: duplicate :timeout",
                        Some(kw_sexp.span),
                    ));
                }
                timeout = Some(as_string(value, "shell :timeout")?.to_string());
            }
            "env" => {
                if env.is_some() {
                    return Err(Error::parse("shell: duplicate :env", Some(kw_sexp.span)));
                }
                env = Some(parse_step_env(value, "shell")?);
            }
            "on-fail" => {
                if on_fail.is_some() {
                    return Err(Error::parse(
                        "shell: duplicate :on-fail",
                        Some(kw_sexp.span),
                    ));
                }
                on_fail = Some(Box::new(parse_stmt_node(value)?));
            }
            other => {
                return Err(Error::parse(
                    format!("shell: unknown key :{other}"),
                    Some(kw_sexp.span),
                ))
            }
        }
        i += 2;
    }
    Ok(Stmt {
        kind: StmtKind::Shell {
            name,
            command,
            timeout,
            env: env.unwrap_or_default(),
            on_fail,
        },
        span,
    })
}

fn parse_step_env(sexp: &Sexp, form: &str) -> Result<Vec<(String, String)>> {
    let entries = as_list(sexp, &format!("{form} :env")).map_err(|_| {
        Error::parse(
            format!("{form} :env: expected a list of (\"NAME\" \"value\") pairs"),
            Some(sexp.span),
        )
    })?;
    let mut env = Vec::with_capacity(entries.len());
    for entry in entries {
        let parts = as_list(entry, &format!("{form} :env entry")).map_err(|_| {
            Error::parse(
                format!("{form} :env: expected (\"NAME\" \"value\")"),
                Some(entry.span),
            )
        })?;
        if parts.len() != 2 {
            return Err(Error::parse(
                format!("{form} :env: expected (\"NAME\" \"value\")"),
                Some(entry.span),
            ));
        }
        let name = as_string(&parts[0], &format!("{form} :env variable name"))?.to_string();
        let value = as_string(&parts[1], &format!("{form} :env value"))?.to_string();
        env.push((name, value));
    }
    Ok(env)
}

fn parse_validate(items: &[Sexp], span: Span) -> Result<Stmt> {
    if items.len() != 3 && !(items.len() == 5 && items[3].keyword() == Some("on-fail")) {
        return Err(Error::parse(
            "validate: expected (validate name path [:on-fail statement])",
            Some(span),
        ));
    }
    let name = as_symbol(&items[1], "validate: spec name")?;
    let mut path = parse_plain_path(&items[2], "validate")?;
    path.spec = Some(name.to_string());
    path.span = Some(span);
    let on_fail = items.get(4).map(parse_stmt_node).transpose()?.map(Box::new);
    Ok(Stmt {
        kind: StmtKind::Validate { path, on_fail },
        span,
    })
}

fn parse_plain_path(value: &Sexp, what: &str) -> Result<AgentPath> {
    match &value.kind {
        SexpKind::String(path) => Ok(AgentPath::workspace(path.clone(), false)),
        SexpKind::List(parts) if parts.len() == 2 && parts[0].symbol() == Some("artifact") => {
            Ok(AgentPath::artifact(
                as_string(&parts[1], &format!("{what}: artifact path"))?.to_owned(),
                false,
            ))
        }
        _ => Err(Error::parse(
            format!("{what}: expected a path string or (artifact \"path\") without :spec"),
            Some(value.span),
        )),
    }
}

fn gate_flag(value: &Sexp, key: &str) -> Result<bool> {
    match value.kind {
        SexpKind::Bool(flag) => Ok(flag),
        _ => Err(Error::parse(
            format!("gate :{key} must be a boolean"),
            Some(value.span),
        )),
    }
}

fn parse_choice(item: &Sexp) -> Result<Choice> {
    let invalid = || {
        Error::parse(
            r#"gate :choices: expected (id "Label" ["Description"] [:recommended #t])"#,
            Some(item.span),
        )
    };
    let [id, label, rest @ ..] = as_list(item, "gate :choices entry")? else {
        return Err(invalid());
    };
    let (description, rest) = match rest {
        [Sexp {
            kind: SexpKind::String(text),
            ..
        }, tail @ ..] => (Some(text.clone()), tail),
        _ => (None, rest),
    };
    let recommended = match rest {
        [] => false,
        [key, value] if key.keyword() == Some("recommended") => gate_flag(value, "recommended")?,
        _ => return Err(invalid()),
    };
    Ok(Choice {
        id: as_symbol(id, "gate :choices ID")?.to_owned(),
        label: as_string(label, "gate :choices label")?.to_owned(),
        description,
        recommended,
    })
}

fn parse_choice_source(value: &Sexp) -> Result<ChoiceSource> {
    if let SexpKind::List(items) = &value.kind {
        if items.is_empty() {
            return Err(Error::parse(
                "gate :choices must not be empty",
                Some(value.span),
            ));
        }
        if items[0].symbol() != Some("artifact") {
            return Ok(ChoiceSource::Inline(
                items.iter().map(parse_choice).collect::<Result<_>>()?,
            ));
        }
    }
    parse_plain_path(value, "gate :choices").map(ChoiceSource::File)
}

fn parse_gate(items: &[Sexp], span: Span) -> Result<Stmt> {
    const USAGE: &str = r#"gate: expected (gate name "instructions" [:choices list-or-path] [:multiple #t] [:custom #t] [:reads (...)] [:writes (...)] [:on-revise statement] [:on-reject statement])"#;
    if items.len() < 3 {
        return Err(Error::parse(USAGE, Some(span)));
    }
    let name = as_symbol(&items[1], "gate: output name")?.to_owned();
    let instructions = as_string(&items[2], "gate: instructions")?.to_owned();
    let mut reads = None;
    let mut writes = None;
    let mut source = None;
    let mut multiple = None;
    let mut custom = None;
    let mut on_revise = None;
    let mut on_reject = None;
    for pair in items[3..].chunks(2) {
        let key = &pair[0];
        let kw = key
            .keyword()
            .ok_or_else(|| Error::parse(USAGE, Some(key.span)))?;
        let value = pair
            .get(1)
            .ok_or_else(|| Error::parse(format!("gate: key :{kw} has no value"), Some(key.span)))?;
        match kw {
            "reads" if reads.is_none() => {
                reads = Some(parse_path_list(value, "gate :reads", true)?)
            }
            "writes" if writes.is_none() => {
                writes = Some(parse_path_list(value, "gate :writes", false)?)
            }
            "choices" if source.is_none() => source = Some(parse_choice_source(value)?),
            "multiple" if multiple.is_none() => multiple = Some(gate_flag(value, kw)?),
            "custom" if custom.is_none() => custom = Some(gate_flag(value, kw)?),
            "on-revise" if on_revise.is_none() => {
                on_revise = Some(Box::new(parse_stmt_node(value)?))
            }
            "on-reject" if on_reject.is_none() => {
                on_reject = Some(Box::new(parse_stmt_node(value)?))
            }
            "choices" | "multiple" | "custom" | "reads" | "writes" | "on-revise" | "on-reject" => {
                return Err(Error::parse(
                    format!("gate: duplicate :{kw}"),
                    Some(key.span),
                ));
            }
            _ => {
                return Err(Error::parse(
                    format!("gate: unknown key :{kw}"),
                    Some(key.span),
                ))
            }
        }
    }
    let multiple = multiple.unwrap_or(false);
    let custom = custom.unwrap_or(false);
    if multiple && source.is_none() {
        return Err(Error::parse("gate :multiple requires :choices", Some(span)));
    }
    let choices = (source.is_some() || custom).then(|| {
        Box::new(GateChoices {
            source: source.unwrap_or_else(|| ChoiceSource::Inline(Vec::new())),
            multiple,
            custom,
        })
    });
    Ok(Stmt {
        kind: StmtKind::Gate {
            name,
            instructions,
            choices,
            reads: reads.unwrap_or_default(),
            writes: writes.unwrap_or_default(),
            on_revise,
            on_reject,
        },
        span,
    })
}

fn parse_run(items: &[Sexp], span: Span) -> Result<Stmt> {
    const USAGE: &str = r#"run: expected (run [name] <agent> "prompt" [:reads (...)] [:writes (...)] [:retries N] [:on-fail <statement>])"#;
    if items.len() < 3 {
        return Err(Error::parse(USAGE, Some(span)));
    }
    let (name, agent_index) = if matches!(items[2].kind, SexpKind::Symbol(_)) {
        (
            Some(as_symbol(&items[1], "run: output name")?.to_string()),
            2,
        )
    } else {
        (None, 1)
    };
    let agent = as_symbol(&items[agent_index], "run: agent name")?.to_string();
    let prompt = items
        .get(agent_index + 1)
        .ok_or_else(|| Error::parse(USAGE, Some(span)))?;
    let prompt = as_string(prompt, "run: prompt")?.to_string();
    let mut reads = None;
    let mut writes = None;
    let mut on_fail = None;
    let mut retries = None;
    let mut i = agent_index + 2;
    while i < items.len() {
        let key = &items[i];
        let kw = key
            .keyword()
            .ok_or_else(|| Error::parse(USAGE, Some(key.span)))?;
        let value = items
            .get(i + 1)
            .ok_or_else(|| Error::parse(format!("run: key :{kw} has no value"), Some(key.span)))?;
        match kw {
            "reads" if reads.is_none() => reads = Some(parse_path_list(value, "run :reads", true)?),
            "writes" if writes.is_none() => {
                writes = Some(parse_path_list(value, "run :writes", false)?)
            }
            "on-fail" if on_fail.is_none() => on_fail = Some(Box::new(parse_stmt_node(value)?)),
            "retries" if retries.is_none() => {
                retries = Some(
                    usize::try_from(as_int(value, "run :retries")?).map_err(|_| {
                        Error::parse(
                            "run :retries must be a nonnegative integer",
                            Some(value.span),
                        )
                    })?,
                );
            }
            "reads" | "writes" | "retries" | "on-fail" => {
                return Err(Error::parse(
                    format!("run: duplicate :{kw}"),
                    Some(key.span),
                ));
            }
            _ => {
                return Err(Error::parse(
                    format!("run: unknown key :{kw}"),
                    Some(key.span),
                ))
            }
        }
        i += 2;
    }
    let writes = writes.unwrap_or_default();
    if retries.is_some() && !writes.iter().any(|path| path.spec.is_some()) {
        return Err(Error::parse(
            "run: :retries requires a contracted output in :writes",
            Some(span),
        ));
    }
    Ok(Stmt {
        kind: StmtKind::Run {
            name,
            agent,
            prompt,
            reads: reads.unwrap_or_default(),
            writes,
            retries: retries.unwrap_or_default(),
            on_fail,
        },
        span,
    })
}

fn parse_for_in(items: &[Sexp], span: Span) -> Result<Stmt> {
    let [_, binding, source, rest @ ..] = items else {
        return Err(Error::parse(
            "for-in: expected (for-in name source [:parallel N] <body>...)",
            Some(span),
        ));
    };
    let name = as_symbol(binding, "for-in: variable name")?.to_string();
    let source = match &source.kind {
        SexpKind::List(values) if values.first().and_then(Sexp::symbol).is_none() => {
            ForSource::Literal(parse_string_list(source, "for-in: literal source")?)
        }
        _ => ForSource::Expr(parse_expr(source)?),
    };
    let mut parallel = 1;
    let mut rest = rest;
    if rest.first().and_then(Sexp::keyword) == Some("parallel") {
        let value = rest.get(1).ok_or_else(|| {
            Error::parse("for-in: key :parallel has no value", Some(rest[0].span))
        })?;
        parallel = usize::try_from(as_int(value, "for-in :parallel")?)
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| {
                Error::parse(
                    "for-in :parallel must be a positive integer",
                    Some(value.span),
                )
            })?;
        rest = &rest[2..];
    }
    if let Some(key) = rest.first().and_then(Sexp::keyword) {
        return Err(Error::parse(
            format!("for-in: unknown or duplicate key :{key}"),
            Some(rest[0].span),
        ));
    }
    if rest.is_empty() {
        return Err(Error::parse(
            "for-in: at least one statement is required in the body",
            Some(span),
        ));
    }
    let body = rest.iter().map(parse_stmt_node).collect::<Result<_>>()?;
    Ok(Stmt {
        kind: StmtKind::ForIn {
            name,
            source,
            parallel,
            body,
        },
        span,
    })
}

fn parse_until(items: &[Sexp], span: Span) -> Result<Stmt> {
    if items.len() < 3 {
        return Err(Error::parse(
            "until: expected (until <condition> [:max N] [:on-limit <statement>] <body>...)",
            Some(span),
        ));
    }
    let cond = parse_expr(&items[1])?;
    let mut max = None;
    let mut on_limit = None;
    let mut i = 2;
    while i < items.len() {
        let kw_sexp = &items[i];
        let kw = match kw_sexp.keyword() {
            Some(kw) => kw,
            None => break,
        };
        i += 1;
        match kw {
            "max" => {
                let value = items.get(i).ok_or_else(|| {
                    Error::parse("until: key :max has no value", Some(kw_sexp.span))
                })?;
                let n = as_int(value, "until :max")?;
                if n <= 0 || n > u32::MAX as i64 {
                    return Err(Error::parse(
                        "until :max must be a positive integer",
                        Some(value.span),
                    ));
                }
                max = Some(n as u32);
                i += 1;
            }
            "on-limit" => {
                let value = items.get(i).ok_or_else(|| {
                    Error::parse("until: key :on-limit has no value", Some(kw_sexp.span))
                })?;
                on_limit = Some(Box::new(parse_stmt_node(value)?));
                i += 1;
            }
            other => {
                return Err(Error::parse(
                    format!("until: unknown key :{other}"),
                    Some(kw_sexp.span),
                ))
            }
        }
    }
    if i >= items.len() {
        return Err(Error::parse(
            "until: at least one statement is required in the body",
            Some(span),
        ));
    }
    let mut body = Vec::new();
    for item in &items[i..] {
        body.push(parse_stmt_node(item)?);
    }
    Ok(Stmt {
        kind: StmtKind::Until {
            cond,
            max,
            on_limit,
            body,
        },
        span,
    })
}

fn parse_expr(sexp: &Sexp) -> Result<Expr> {
    let span = sexp.span;
    match &sexp.kind {
        SexpKind::String(s) => Ok(Expr {
            kind: ExprKind::Str(s.clone()),
            span,
        }),
        SexpKind::Bool(b) => Ok(Expr {
            kind: ExprKind::Bool(*b),
            span,
        }),
        SexpKind::List(items) => {
            if items.is_empty() {
                return Err(Error::parse("empty expression ()", Some(span)));
            }
            let name = as_symbol(&items[0], "expression: function name")?.to_string();
            if name == "artifact" {
                if items.len() != 2 {
                    return Err(Error::parse(
                        "artifact: expected (artifact \"path\")",
                        Some(span),
                    ));
                }
                let path = as_string(&items[1], "artifact: path")?.to_string();
                return Ok(Expr {
                    kind: ExprKind::Artifact(path),
                    span,
                });
            }
            if name == "selected?" {
                let [_, output, id] = items.as_slice() else {
                    return Err(Error::parse(
                        r#"selected?: expected (selected? "name" "id")"#,
                        Some(span),
                    ));
                };
                return Ok(Expr {
                    kind: ExprKind::Selected(
                        as_string(output, "selected?: name")?.to_owned(),
                        as_string(id, "selected?: ID")?.to_owned(),
                    ),
                    span,
                });
            }
            if name == "output" {
                if items.len() != 2 {
                    return Err(Error::parse(
                        "output: expected (output \"name\")",
                        Some(span),
                    ));
                }
                let name = as_string(&items[1], "output: name")?.to_string();
                return Ok(Expr {
                    kind: ExprKind::Output(name),
                    span,
                });
            }
            if name == "param" {
                if items.len() != 2 {
                    return Err(Error::parse("param: expected (param \"name\")", Some(span)));
                }
                let param = as_string(&items[1], "param: name")?.to_string();
                return Ok(Expr {
                    kind: ExprKind::Param(param),
                    span,
                });
            }
            let mut args = Vec::new();
            for item in &items[1..] {
                args.push(parse_expr(item)?);
            }
            Ok(Expr {
                kind: ExprKind::Call { name, args },
                span,
            })
        }
        _ => Err(Error::parse(
            "expected expression: string, #t/#f, or function call",
            Some(span),
        )),
    }
}

fn as_list<'a>(sexp: &'a Sexp, what: &str) -> Result<&'a [Sexp]> {
    match &sexp.kind {
        SexpKind::List(items) => Ok(items),
        _ => Err(Error::parse(
            format!("{what}: expected list"),
            Some(sexp.span),
        )),
    }
}

fn as_symbol<'a>(sexp: &'a Sexp, what: &str) -> Result<&'a str> {
    match &sexp.kind {
        SexpKind::Symbol(s) => Ok(s.as_str()),
        _ => Err(Error::parse(
            format!("{what}: expected symbol"),
            Some(sexp.span),
        )),
    }
}

fn as_string<'a>(sexp: &'a Sexp, what: &str) -> Result<&'a str> {
    match &sexp.kind {
        SexpKind::String(s) => Ok(s.as_str()),
        _ => Err(Error::parse(
            format!("{what}: expected string"),
            Some(sexp.span),
        )),
    }
}

fn as_int(sexp: &Sexp, what: &str) -> Result<i64> {
    match &sexp.kind {
        SexpKind::Int(n) => Ok(*n),
        _ => Err(Error::parse(
            format!("{what}: expected integer"),
            Some(sexp.span),
        )),
    }
}

fn head_symbol<'a>(items: &'a [Sexp], what: &str, span: Span) -> Result<&'a str> {
    match items.first() {
        Some(first) => as_symbol(first, what),
        None => Err(Error::parse(format!("{what}: empty form"), Some(span))),
    }
}

fn as_name(sexp: &Sexp, what: &str) -> Result<String> {
    match &sexp.kind {
        SexpKind::Symbol(value) | SexpKind::String(value) => Ok(value.clone()),
        _ => Err(Error::parse(
            format!("{what}: expected a name or string"),
            Some(sexp.span),
        )),
    }
}

pub(crate) fn parse_model_ref(sexp: &Sexp, what: &str) -> Result<ModelRef> {
    match &sexp.kind {
        SexpKind::Symbol(name) | SexpKind::String(name) => Ok(ModelRef {
            name: name.clone(),
            thinking: None,
        }),
        SexpKind::List(items) => {
            if items.len() != 2 {
                return Err(Error::parse(
                    format!("{what}: expected (name \"thinking\")"),
                    Some(sexp.span),
                ));
            }
            let name = as_name(&items[0], what)?;
            let thinking = Some(as_string(&items[1], &format!("{what} thinking"))?.to_string());
            Ok(ModelRef { name, thinking })
        }
        _ => Err(Error::parse(
            format!("{what}: expected a profile name or (name \"thinking\")"),
            Some(sexp.span),
        )),
    }
}

pub(crate) fn parse_model_profiles(sexp: &Sexp, what: &str) -> Result<ModelProfiles> {
    let entries = as_list(sexp, what).map_err(|_| {
        Error::parse(
            format!("{what}: expected a list of profiles ((name \"model\" [\"thinking\"]) ...)"),
            Some(sexp.span),
        )
    })?;
    let mut profiles = ModelProfiles::new();
    for entry in entries {
        let parts = match &entry.kind {
            SexpKind::List(parts) => parts,
            _ => {
                return Err(Error::parse(
                    format!(
                        "{what}: expected a list of profiles ((name \"model\" [\"thinking\"]) ...)"
                    ),
                    Some(entry.span),
                ))
            }
        };
        if !(2..=3).contains(&parts.len()) {
            return Err(Error::parse(
                format!("{what}: expected (name \"model\" [\"thinking\"])"),
                Some(entry.span),
            ));
        }
        let alias = as_name(&parts[0], what)?;
        if alias.trim().is_empty() {
            return Err(Error::parse(
                format!("{what}: model profile name must not be empty"),
                Some(parts[0].span),
            ));
        }
        if profiles.contains_key(&alias) {
            return Err(Error::parse(
                format!("{what}: duplicate model profile '{alias}'"),
                Some(parts[0].span),
            ));
        }
        let model = as_string(&parts[1], &format!("{what} model for '{alias}'"))?.to_string();
        let thinking = if parts.len() == 3 {
            Some(as_string(&parts[2], &format!("{what} thinking for '{alias}'"))?.to_string())
        } else {
            None
        };
        let profile = ModelProfile { model, thinking };
        profile.validate().map_err(|message| {
            Error::parse(format!("{what} '{alias}': {message}"), Some(entry.span))
        })?;
        profiles.insert(alias.to_string(), profile);
    }
    Ok(profiles)
}

pub(crate) fn parse_agent_vars(sexp: &Sexp, what: &str) -> Result<AgentVars> {
    let items = as_list(sexp, what)?;
    if items.len() % 2 != 0 {
        return Err(Error::parse(
            format!("{what}: expected (model \"...\" thinking \"...\") pairs"),
            Some(sexp.span),
        ));
    }
    let mut vars = AgentVars::default();
    let mut i = 0;
    while i < items.len() {
        let key_sexp = &items[i];
        let key = as_symbol(key_sexp, what)?;
        let value = &items[i + 1];
        match key {
            "model" => {
                if vars.model.is_some() {
                    return Err(Error::parse(
                        format!("{what}: duplicate variable 'model'"),
                        Some(key_sexp.span),
                    ));
                }
                vars.model = Some(as_string(value, &format!("{what} model"))?.to_string());
            }
            "thinking" => {
                if vars.thinking.is_some() {
                    return Err(Error::parse(
                        format!("{what}: duplicate variable 'thinking'"),
                        Some(key_sexp.span),
                    ));
                }
                vars.thinking = Some(as_string(value, &format!("{what} thinking"))?.to_string());
            }
            other => {
                return Err(Error::parse(
                    format!("{what}: unknown variable '{other}'; expected model or thinking"),
                    Some(key_sexp.span),
                ))
            }
        }
        i += 2;
    }
    Ok(vars)
}

fn parse_path_list(sexp: &Sexp, what: &str, allow_optional: bool) -> Result<Vec<AgentPath>> {
    let items = as_list(sexp, what)?;
    let mut out = Vec::new();
    for item in items {
        out.push(parse_path_item(item, what, allow_optional)?);
    }
    Ok(out)
}

fn parse_path_item(item: &Sexp, what: &str, allow_optional: bool) -> Result<AgentPath> {
    let invalid = || {
        Error::parse(
            format!("{what}: expected a path string, (artifact \"path\") or a file or artifact with :spec"),
            Some(item.span),
        )
    };
    match &item.kind {
        SexpKind::String(path) => Ok(AgentPath::workspace(path.clone(), false)),
        SexpKind::List(parts) => {
            let head = head_symbol(parts, what, item.span)?;
            match head {
                "artifact" | "file" => {
                    let bound = parts.len() == 4 && parts[2].keyword() == Some("spec");
                    if !(bound || head == "artifact" && parts.len() == 2) {
                        return Err(invalid());
                    }
                    let raw = as_string(&parts[1], what)?.to_owned();
                    let mut path = if head == "file" {
                        AgentPath::workspace(raw, false)
                    } else {
                        AgentPath::artifact(raw, false)
                    };
                    if bound {
                        path.spec = Some(as_symbol(&parts[3], "path :spec")?.to_owned());
                        path.span = Some(item.span);
                    }
                    Ok(path)
                }
                "optional" if allow_optional => {
                    if parts.len() != 2 {
                        return Err(Error::parse(
                            format!("{what}: expected (optional path)"),
                            Some(item.span),
                        ));
                    }
                    let inner = &parts[1];
                    if let SexpKind::List(inner_parts) = &inner.kind {
                        if head_symbol(inner_parts, what, inner.span)? == "optional" {
                            return Err(Error::parse(
                                format!("{what}: nested (optional ...) is not allowed"),
                                Some(inner.span),
                            ));
                        }
                    }
                    let mut path = parse_path_item(inner, what, false)?;
                    path.optional = true;
                    Ok(path)
                }
                "optional" => Err(Error::parse(
                    format!("{what}: (optional ...) is only allowed in :reads"),
                    Some(item.span),
                )),
                _ => Err(invalid()),
            }
        }
        _ => Err(invalid()),
    }
}

pub(crate) fn parse_string_list(sexp: &Sexp, what: &str) -> Result<Vec<String>> {
    let items = as_list(sexp, what)?;
    let mut out = Vec::new();
    for item in items {
        out.push(as_string(item, what)?.to_string());
    }
    Ok(out)
}

fn parse_tool_list(sexp: &Sexp, what: &str) -> Result<Vec<String>> {
    let items = as_list(sexp, what)?;
    let mut out = Vec::new();
    for item in items {
        match &item.kind {
            SexpKind::Symbol(s) | SexpKind::String(s) => out.push(s.clone()),
            _ => {
                return Err(Error::parse(
                    format!("{what}: expected symbols or strings"),
                    Some(item.span),
                ))
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolate_is_an_optional_workflow_boolean() {
        for (options, expected) in [
            ("", None),
            (":isolate #t", Some(true)),
            (":type workflow :hidden #t :isolate #f", Some(false)),
        ] {
            let program = crate::check_source(&format!("(dfl 1 {options}) (return)")).unwrap();
            assert_eq!(program.isolate, expected);
        }
        for (options, message) in [
            (":isolate", "key :isolate has no value"),
            (":isolate true", ":isolate must be #t or #f"),
            (":isolate #f :isolate #t", "duplicate key :isolate"),
            (
                ":isolate #f :type library",
                ":isolate is not allowed in a library",
            ),
            (
                ":type test :isolate #t",
                ":type must be workflow or library",
            ),
        ] {
            let error = parse_program(&format!("(dfl 1 {options})")).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }

    #[test]
    fn accepts_literal_markdown_sections_and_defaults() {
        let source = r########"(dfl 1 :type library)
            (spec review :format markdown :title "T" :sections (
                (section "Verdict" :enum ("#1" "####### H" "PASS" "pass"))
                (section "Notes" :required #f :min-items 3 :instructions """
                    Literal {{prompt}}
                    details
                    """)))"########;
        let crate::ast::DocumentFormat::Markdown(spec) =
            &crate::check_source(source).unwrap().specs[0].format
        else {
            panic!()
        };
        assert_eq!(spec.sections[0].values.len(), 4);
        assert!(spec.sections[0].required && !spec.sections[0].nonempty);
        assert!(!spec.sections[1].required);
        assert_eq!(spec.sections[1].min_items, Some(3));
        assert_eq!(
            spec.sections[1].instructions.as_deref(),
            Some("Literal {{prompt}}\ndetails")
        );
    }

    #[test]
    fn rejects_invalid_unused_contracts() {
        let valid = r#"(spec s :format markdown :title "T" :sections ((section "H")))"#;
        for (original, replacement) in [
            ("markdown", "text"),
            ("markdown", "\"markdown\""),
            (":format markdown", ""),
            (":title", ":title \"T\" :title"),
            (":sections", ":bad"),
            (r#""T""#, r#"" leading""#),
            (r#""T""#, r#""a\rb""#),
            (r#"(section "H")"#, ""),
            ("section ", "other "),
            (r#""H""#, r#""H") (section "H""#),
            (r#""H""#, r#""A\nB""#),
        ] {
            let source = format!(
                "(dfl 1 :type library) {}",
                valid.replace(original, replacement)
            );
            assert!(crate::check_source(&source).is_err(), "{source}");
        }
        for options in [
            ":required true",
            ":nonempty 1",
            ":required #t :required #f",
            ":min-items 0",
            ":min-items -1",
            ":other #t",
            ":nonempty #f :min-items 1",
            r#":min-items 1 :enum ("a")"#,
            ":enum ()",
            ":enum (a)",
            r#":enum ("A" "A")"#,
            r#":enum ("A\t")"#,
            ":enum (\"###### H\")",
            r#":enum ("~~~rust")"#,
            r#":instructions "\t""#,
            r#":instructions "a\0b""#,
            ":instructions #\"file\"",
        ] {
            let source = format!(
                r#"(dfl 1 :type library) (spec s :format markdown :title "T" :sections ((section "H" {options})))"#
            );
            assert!(crate::check_source(&source).is_err(), "{source}");
        }
    }

    #[test]
    fn rejects_invalid_contract_bindings_and_retry_options() {
        for stmt in [
            r#"(validate s (optional "p"))"#,
            r#"(validate s (artifact "p" :spec s))"#,
            r#"(validate s (file "p" :spec s))"#,
            r#"(validate s "p" :bad (return))"#,
            r#"(return (artifact "p" :spec s))"#,
            r#"(run a "x" :reads ((file "p")))"#,
            r#"(run a "x" :reads ((file "p" :spec "s")))"#,
            r#"(run a "x" :writes ((optional (file "p" :spec s))))"#,
            r#"(run a "x" :retries 0 :reads ((file "p" :spec s)) :writes ("p"))"#,
            r#"(run a "x" :retries -1 :writes ((file "p" :spec s)))"#,
            r#"(run a "x" :retries 0 :retries 1 :writes ((file "p" :spec s)))"#,
        ] {
            assert!(parse_program(&format!("(dfl 1) {stmt}")).is_err(), "{stmt}");
        }
    }

    #[test]
    fn blank_agent_text_reports_only_the_final_values_resources() {
        let source = r#"(dfl 1 :type library)
            (agent worker :instructions #"old"
                :instructions (concat #"one" (concat " " #"two")))"#;
        let error = parse_unit(source, &mut |_, _| Ok(" \n".into())).unwrap_err();
        assert!(error
            .message
            .contains("agent 'worker': :instructions must not be empty"));
        assert!(error.message.contains(r#""one", "two""#));
        assert!(!error.message.contains("old"));
        let source = r#"(dfl 1 :type library)
            (agent worker :instructions #"old" :instructions "valid")"#;
        parse_unit(source, &mut |_, _| Ok(" ".into())).unwrap();
    }

    #[test]
    fn parses_gate_paths_and_handlers() {
        let p = parse_program(
            r#"(dfl 1)
            (gate review "Check {{prompt}}"
              :on-reject (log "Rejected")
              :reads ((optional (file "draft" :spec input)) (artifact "notes"))
              :writes ((artifact "report" :spec result) "summary")
              :on-revise (seq (run a "{{output:review}}")))
            (gate done "Confirm")"#,
        )
        .unwrap();
        let StmtKind::Gate {
            name,
            instructions,
            choices: None,
            reads,
            writes,
            on_revise,
            on_reject,
        } = &p.body[0].kind
        else {
            panic!()
        };
        assert_eq!(name, "review");
        assert_eq!(instructions, "Check {{prompt}}");
        assert!(reads[0].optional);
        assert_eq!(reads[0].spec.as_deref(), Some("input"));
        assert_eq!(reads[1], AgentPath::artifact("notes".into(), false));
        assert_eq!(writes[0].spec.as_deref(), Some("result"));
        assert_eq!(writes[1], AgentPath::workspace("summary".into(), false));
        assert!(matches!(
            on_revise.as_deref().unwrap().kind,
            StmtKind::Seq { .. }
        ));
        assert!(matches!(
            on_reject.as_deref().unwrap().kind,
            StmtKind::Log { .. }
        ));
        assert!(
            matches!(&p.body[1].kind, StmtKind::Gate { reads, writes, on_revise: None, on_reject: None, .. } if reads.is_empty() && writes.is_empty())
        );
    }

    #[test]
    fn parses_gate_choice_sources_and_flags() {
        let p = parse_program(
            r#"(dfl 1)
            (gate g "x" :multiple #t :choices ((a "A" "First" :recommended #t) (b "B")) :custom #t)
            (gate h "x" :choices "items.json")
            (gate i "x" :choices (artifact "items.json"))
            (gate j "x" :custom #t)
            (gate k "x" :custom #f)"#,
        )
        .unwrap();
        let choices = |i: usize| {
            let StmtKind::Gate { choices, .. } = &p.body[i].kind else {
                panic!()
            };
            choices.as_deref()
        };
        let g = choices(0).unwrap();
        assert!(g.multiple && g.custom);
        let ChoiceSource::Inline(items) = &g.source else {
            panic!()
        };
        assert_eq!(items[0].id, "a");
        assert_eq!(items[0].label, "A");
        assert_eq!(items[0].description.as_deref(), Some("First"));
        assert!(items[0].recommended);
        assert!(!items[1].recommended && items[1].description.is_none());
        assert_eq!(
            choices(1).unwrap().source,
            ChoiceSource::File(AgentPath::workspace("items.json".into(), false))
        );
        assert_eq!(
            choices(2).unwrap().source,
            ChoiceSource::File(AgentPath::artifact("items.json".into(), false))
        );
        assert_eq!(
            choices(3),
            Some(&GateChoices {
                source: ChoiceSource::Inline(vec![]),
                custom: true,
                multiple: false
            })
        );
        assert_eq!(choices(4), None);
    }

    #[test]
    fn rejects_invalid_gate_syntax() {
        for form in [
            r#"(gate "Review")"#,
            r#"(gate "review" "Review")"#,
            r#"(gate review prompt)"#,
            r#"(gate g "x" :choices ())"#,
            r#"(gate g "x" :choices () :custom #t)"#,
            r#"(gate g "x" :multiple #t :custom #t)"#,
            r#"(gate g "x" :custom "yes")"#,
            r#"(gate g "x" :custom #f :custom #t)"#,
            r#"(gate g "x" :choices "p" :choices "q")"#,
            r#"(gate g "x" :choices "p" :multiple #f :multiple #t)"#,
            r#"(gate g "x" :choices (("a" "A")))"#,
            r#"(gate g "x" :choices ((a "A" :recommended 1)))"#,
            r#"(gate g "x" :choices ((a "A" :recommended #t :recommended #t)))"#,
            r#"(gate g "x" :choices ((a "A" :other #t)))"#,
            r#"(gate g "x" :choices (artifact "p" :spec report))"#,
            r#"(gate g "x" :choices (optional "p"))"#,
            r#"(gate g "x" :choices #"p")"#,
            r#"(if (selected? "g") (log "x"))"#,
            r#"(if (selected? "g" (output "a")) (log "x"))"#,
            r#"(if (selected? g "a") (log "x"))"#,
            r#"(gate g "x" :reads)"#,
            r#"(gate g "x" :reads () :reads ())"#,
            r#"(gate g "x" :writes () :writes ())"#,
            r#"(gate g "x" :writes ((optional "p")))"#,
            r#"(gate g "x" :on-revise "redo")"#,
            r#"(gate g "x" :on-approve (return))"#,
            r#"(gate g "x" :on-fail (return))"#,
            r#"(gate g "x" :on-revise (return) :on-revise (return))"#,
            r#"(gate g "x" :on-reject (return) :on-reject (return))"#,
        ] {
            assert!(parse_program(&format!("(dfl 1) {form}")).is_err(), "{form}");
        }
    }

    #[test]
    fn parses_run_invocation_fields() {
        let program = parse_program(
            r#"
            (dfl 1)
            (agent worker :workspace "sub")
            (run result worker "review" :reads ((optional (artifact "draft")))
                 :writes ("notes") :on-fail (run worker "retry"))
        "#,
        )
        .unwrap();
        let spec = &program.agents[0];
        assert_eq!(spec.workspace.as_deref(), Some("sub"));
        assert!(spec.prompt.is_empty() && spec.reads.is_empty() && spec.writes.is_empty());
        let StmtKind::Run {
            name,
            agent,
            prompt,
            reads,
            writes,
            on_fail,
            retries: 0,
        } = &program.body[0].kind
        else {
            panic!("expected run");
        };
        assert_eq!(name.as_deref(), Some("result"));
        assert_eq!(agent, "worker");
        assert_eq!(prompt, "review");
        assert_eq!(reads, &[AgentPath::artifact("draft".into(), true)]);
        assert_eq!(writes, &[AgentPath::workspace("notes".into(), false)]);
        assert!(matches!(
            &on_fail.as_ref().unwrap().kind,
            StmtKind::Run { name: None, .. }
        ));
    }

    #[test]
    fn rejects_old_or_malformed_invocations() {
        for form in [
            r#"(agent a :prompt "x")"#,
            r#"(agent a :instructions (resource "x"))"#,
            "(agent a :reads ())",
            "(agent a :writes ())",
            "(run a)",
            "(run result a)",
            "(run a 42)",
            r#"(run a "x" :workspace "sub")"#,
            r#"(run a "x" :reads () :reads ())"#,
            r#"(run a "x" :writes () :writes ())"#,
            r#"(run a "x" :writes ((optional "missing")))"#,
            r#"(run a "x" :on-fail (return) :on-fail (return))"#,
        ] {
            assert!(parse_program(&format!("(dfl 1) {form}")).is_err(), "{form}");
        }
    }

    #[test]
    fn parses_a_minimal_v1_workflow() {
        let source = r#"(dfl 1)
            (agent writer)
            (agent reviewer)
            (run writer "Draft.")
            (run reviewer "Review.")"#;
        let program = parse_program(source).unwrap();
        assert_eq!(program.version, 1);
        assert_eq!(program.agents.len(), 2);
        assert_eq!(program.body.len(), 2);
    }

    #[test]
    fn rejects_wrong_version() {
        let err = parse_program("(dfl 2)").unwrap_err();
        assert!(err.message.contains("version") && err.message.contains("(dfl 1)"));
    }

    #[test]
    fn empty_program_is_rejected_by_validator() {
        let program = parse_program("(dfl 1)").unwrap();
        assert!(crate::validate::validate(&program).is_err());
    }

    #[test]
    fn parses_return_and_named_run_file() {
        let source = r#"
            (dfl 1)
            (run-file result "child.dfl" "prompt text")
            (return (output "result"))
            (return)
        "#;
        let program = parse_program(source).unwrap();
        match &program.body[0].kind {
            StmtKind::RunFile {
                name,
                target,
                params,
                on_fail,
            } => {
                assert_eq!(name.as_deref(), Some("result"));
                assert_eq!(target.path(), "child.dfl");
                assert!(matches!(target.kind, crate::ast::LocatorKind::Workspace(_)));
                assert_eq!(
                    params.get("prompt").map(String::as_str),
                    Some("prompt text")
                );
                assert!(on_fail.is_none());
            }
            other => panic!("unexpected stmt: {other:?}"),
        }
        assert!(matches!(
            &program.body[1].kind,
            StmtKind::Return { value: Some(_) }
        ));
        assert!(matches!(
            &program.body[2].kind,
            StmtKind::Return { value: None }
        ));
        let legacy = parse_program("(dfl 1)\n(run-file \"child.dfl\" \"x\")").unwrap();
        assert!(matches!(
            &legacy.body[0].kind,
            StmtKind::RunFile { name: None, .. }
        ));
    }

    #[test]
    fn rejects_malformed_return_and_named_run_file() {
        let invalid = [
            "(dfl 1)\n(return \"a\" \"b\")",
            "(dfl 1)\n(return #t #f)",
            "(dfl 1)\n(run-file result)",
            "(dfl 1)\n(run-file result 42)",
            "(dfl 1)\n(run-file 42 \"child.dfl\")",
        ];
        for source in invalid {
            assert!(parse_program(source).is_err(), "source accepted: {source}");
        }
    }

    #[test]
    fn parses_shell_statement() {
        let source = r#"
            (dfl 1)
            (shell checks "echo {{name}}" :timeout "5s" :env (("WHO" "{{name}}") ("MODE" "fast")) :on-fail (log "fallback"))
        "#;
        let program = parse_program(source).unwrap();
        match &program.body[0].kind {
            StmtKind::Shell {
                name,
                command,
                timeout,
                env,
                on_fail,
            } => {
                assert_eq!(name.as_deref(), Some("checks"));
                assert_eq!(command, "echo {{name}}");
                assert_eq!(timeout.as_deref(), Some("5s"));
                assert_eq!(
                    env,
                    &vec![
                        ("WHO".to_string(), "{{name}}".to_string()),
                        ("MODE".to_string(), "fast".to_string())
                    ]
                );
                assert!(on_fail.is_some());
            }
            other => panic!("unexpected stmt: {other:?}"),
        }
        let unnamed = parse_program("(dfl 1)\n(shell \"echo hi\")").unwrap();
        assert!(matches!(
            unnamed.body[0].kind,
            StmtKind::Shell { name: None, .. }
        ));
    }

    #[test]
    fn rejects_malformed_shell() {
        let invalid = [
            "(dfl 1)\n(bash)",
            "(dfl 1)\n(shell checks)",
            "(dfl 1)\n(shell 42)",
            "(dfl 1)\n(shell \"x\" :bogus \"y\")",
            "(dfl 1)\n(shell \"x\" :timeout \"1s\" :timeout \"1s\")",
            "(dfl 1)\n(shell \"x\" :env #t)",
            "(dfl 1)\n(shell \"x\" :env ((\"A\" \"1\" \"extra\")))",
            "(dfl 1)\n(shell \"x\" :env ((\"A\" 1)))",
            "(dfl 1)\n(shell \"x\" :on-fail (log \"a\") :on-fail (log \"b\"))",
            "(dfl 1)\n(shell \"x\" :timeout)",
        ];
        for source in invalid {
            assert!(parse_program(source).is_err(), "source accepted: {source}");
        }
    }

    #[test]
    fn parses_include_agent_and_target_locators() {
        let source = r#"(dfl 1 :type library)
            (include "work.dfl" #"local.dfl" (qa "w.dfl") (ql #"r.dfl"))
            (agent writer :system-prompt #"sys.txt"
                :instructions (concat "literal:" #"ins.txt"))"#;
        let (program, includes) =
            parse_unit(source, &mut |path, _| Ok(format!("<{path}>"))).unwrap();
        assert_eq!(includes.len(), 4);
        assert_eq!(includes[0].prefix, None);
        assert!(matches!(
            includes[0].target.kind,
            crate::ast::LocatorKind::Workspace(_)
        ));
        assert!(matches!(
            includes[1].target.kind,
            crate::ast::LocatorKind::Resource(_)
        ));
        assert_eq!(includes[2].prefix.as_deref(), Some("qa"));
        assert!(matches!(
            includes[2].target.kind,
            crate::ast::LocatorKind::Workspace(_)
        ));
        assert_eq!(includes[3].prefix.as_deref(), Some("ql"));
        assert!(matches!(
            includes[3].target.kind,
            crate::ast::LocatorKind::Resource(_)
        ));
        let agent = &program.agents[0];
        assert_eq!(agent.system_prompt.as_deref(), Some("<sys.txt>"));
        assert_eq!(agent.instructions.as_deref(), Some("literal:<ins.txt>"));

        let error = parse_unit(r#"(dfl 1) (include (artifact "x.dfl"))"#, &mut |_, _| {
            Ok(String::new())
        })
        .unwrap_err();
        assert!(error.message.contains("artifact"), "{error}");
        let error = parse_unit(r#"(dfl 1) (agent a :instructions #"x")"#, &mut |_, _| {
            Err(Error::validate("missing resource", None))
        });
        assert!(error.is_err());

        let error = parse_program(r#"(dfl 1) (agent a :instructions #"x")"#).unwrap_err();
        assert!(error.message.contains("source file"), "{error}");
    }

    #[test]
    fn resource_include_accepts_artifact_but_not_dotted_prefixes() {
        let source = r#"(dfl 1) (include (artifact #"lib.dfl"))"#;
        let (_, includes) = parse_unit(source, &mut |_, _| Ok(String::new())).unwrap();
        assert_eq!(includes.len(), 1);
        assert_eq!(includes[0].prefix.as_deref(), Some("artifact"));
        assert_eq!(
            includes[0].target.kind,
            crate::ast::LocatorKind::Resource("lib.dfl".into())
        );

        let dotted = r#"(dfl 1) (include (artifact.docs #"lib.dfl"))"#;
        let error = parse_unit(dotted, &mut |_, _| Ok(String::new())).unwrap_err();
        assert!(error.message.contains("without dots"), "{error}");
    }

    #[test]
    fn parses_run_file_and_run_script_locator_forms() {
        let source = r#"(dfl 1)
            (run-file "workspace.dfl")
            (run-file result #"resource.dfl")
            (run-file art (artifact "artifact.dfl"))
            (run-script "tool.sh")
            (run-script result #"scripts/run.sh" :interpreter "/bin/sh"
                :args ("a" "{{name}}") :env (("WHO" "{{name}}") ("MODE" "fast"))
                :timeout "5s" :on-fail (log "fallback"))
            (run-script art (artifact "scripts/run.sh") :args ())"#;
        let (program, _) = parse_unit(source, &mut |_, _| Ok(String::new())).unwrap();
        assert!(matches!(
            &program.body[0].kind,
            StmtKind::RunFile { name: None, target, .. }
                if matches!(target.kind, crate::ast::LocatorKind::Workspace(_))
        ));
        assert!(matches!(
            &program.body[1].kind,
            StmtKind::RunFile { name: Some(name), target, .. }
                if name == "result" && matches!(target.kind, crate::ast::LocatorKind::Resource(_))
        ));
        assert!(matches!(
            &program.body[2].kind,
            StmtKind::RunFile { name: Some(name), target, .. }
                if name == "art" && matches!(target.kind, crate::ast::LocatorKind::Artifact(_))
        ));
        match &program.body[4].kind {
            StmtKind::RunScript {
                name,
                target,
                interpreter,
                args,
                env,
                timeout,
                on_fail,
            } => {
                assert_eq!(name.as_deref(), Some("result"));
                assert_eq!(target.path(), "scripts/run.sh");
                assert!(target.is_resource());
                assert_eq!(interpreter.as_deref(), Some("/bin/sh"));
                assert_eq!(args, &vec!["a".to_string(), "{{name}}".to_string()]);
                assert_eq!(env.len(), 2);
                assert_eq!(timeout.as_deref(), Some("5s"));
                assert!(on_fail.is_some());
            }
            other => panic!("unexpected stmt: {other:?}"),
        }
        assert!(matches!(
            &program.body[5].kind,
            StmtKind::RunScript { name: Some(name), target, args, .. }
                if name == "art"
                    && matches!(target.kind, crate::ast::LocatorKind::Artifact(_))
                    && args.is_empty()
        ));
    }

    #[test]
    fn rejects_malformed_run_script_and_old_bash() {
        let invalid = [
            "(dfl 1)\n(run-script)",
            "(dfl 1)\n(run-script result)",
            "(dfl 1)\n(run-script 42)",
            "(dfl 1)\n(run-script \"x\" :args \"y\")",
            "(dfl 1)\n(run-script \"x\" :interpreter \"a\" :interpreter \"b\")",
            "(dfl 1)\n(run-script \"x\" :args (\"a\") :args (\"b\"))",
            "(dfl 1)\n(run-script \"x\" :timeout \"1s\" :timeout \"1s\")",
            "(dfl 1)\n(run-script \"x\" :bogus \"y\")",
            "(dfl 1)\n(bash \"echo old\")",
            "(dfl 1)\n(run-file)",
            "(dfl 1)\n(run-file result)",
        ];
        for source in invalid {
            assert!(parse_program(source).is_err(), "source accepted: {source}");
        }
    }

    #[test]
    fn parses_for_in_sources_and_parallelism() {
        let program = parse_program(
            r#"(dfl 1)
            (for-in task ("A" "B") :parallel 3 (log "start") (log "done"))
            (for-in task (read-file (artifact "tasks.json")) (return (param "task")))"#,
        )
        .unwrap();
        assert!(matches!(
            &program.body[0].kind,
            StmtKind::ForIn { name, source: ForSource::Literal(items), parallel: 3, body }
                if name == "task" && items == &["A", "B"] && body.len() == 2
        ));
        assert!(matches!(
            &program.body[1].kind,
            StmtKind::ForIn {
                source: ForSource::Expr(_),
                parallel: 1,
                ..
            }
        ));
    }

    #[test]
    fn rejects_invalid_for_in_syntax() {
        for form in [
            "(for-in)",
            "(for-in task ())",
            "(for-in task () :parallel 2)",
            "(for-in \"task\" () (return))",
            "(for-in task (\"A\" #t) (return))",
            "(for-in task () :parallel)",
            "(for-in task () :parallel 0 (return))",
            "(for-in task () :parallel -1 (return))",
            "(for-in task () :parallel \"3\" (return))",
            "(for-in task () :parallel 1 :parallel 2 (return))",
            "(for-in task () :max 2 (return))",
        ] {
            assert!(parse_program(&format!("(dfl 1) {form}")).is_err(), "{form}");
        }
    }

    #[test]
    fn parses_until_options() {
        let source = r#"
            (dfl 1)
            (agent a)
            (until (exists? "out.md")
              :max 3
              :on-limit (log "limit")
              (run a "x" :writes ("out.md")))
        "#;
        let program = parse_program(source).unwrap();
        match &program.body[0].kind {
            StmtKind::Until {
                max,
                on_limit,
                body,
                ..
            } => {
                assert_eq!(*max, Some(3));
                assert!(on_limit.is_some());
                assert_eq!(body.len(), 1);
            }
            other => panic!("unexpected stmt: {other:?}"),
        }
    }

    #[test]
    fn parses_fail_and_param_expressions() {
        let program = parse_program("(dfl 1)\n(fail \"stop\")\n").unwrap();
        match &program.body[0].kind {
            StmtKind::Fail { message } => assert_eq!(message, "stop"),
            other => panic!("unexpected stmt: {other:?}"),
        }

        let program = parse_program("(dfl 1)\n(return (param \"mode\"))\n").unwrap();
        match &program.body[0].kind {
            StmtKind::Return {
                value: Some(expr), ..
            } => match &expr.kind {
                ExprKind::Param(name) => assert_eq!(name, "mode"),
                other => panic!("unexpected expr: {other:?}"),
            },
            other => panic!("unexpected stmt: {other:?}"),
        }

        let program = parse_program(
            "(dfl 1)\n(if (equal? (param \"mode\") \"ok\") (log \"yes\") (fail \"no\"))\n",
        )
        .unwrap();
        match &program.body[0].kind {
            StmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                assert!(matches!(cond.kind, ExprKind::Call { .. }));
                assert!(matches!(then_branch.kind, StmtKind::Log { .. }));
                assert!(matches!(
                    else_branch.as_deref().map(|stmt| &stmt.kind),
                    Some(StmtKind::Fail { message }) if message == "no"
                ));
            }
            other => panic!("unexpected stmt: {other:?}"),
        }
    }

    #[test]
    fn rejects_malformed_fail_and_param() {
        let invalid = [
            "(dfl 1)\n(fail)",
            "(dfl 1)\n(fail 42)",
            "(dfl 1)\n(fail \"a\" \"b\")",
            "(dfl 1)\n(fail #t)",
            "(dfl 1)\n(return (param))",
            "(dfl 1)\n(return (param \"a\" \"b\"))",
            "(dfl 1)\n(return (param mode))",
            "(dfl 1)\n(return (param #t))",
        ];
        for source in invalid {
            assert!(parse_program(source).is_err(), "source accepted: {source}");
        }
    }
}
