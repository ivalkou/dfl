//! Resolve static inputs before validating or executing any steps.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::{env, fs};

use crate::ast::{Dependency, Program};
use crate::parser::parse_unit;
use crate::sexp::Span;
use crate::validate::{has_parent_component, validate_with_origins};
use crate::{Error, Result};

const MAX_DEPTH: usize = 16;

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
    load_unit(source, Some(file), Some(true), None)
}

#[derive(Default)]
struct Loader {
    dependencies: BTreeMap<PathBuf, Dependency>,
    // Depth is part of the key so a short route cannot mask an overlong one.
    libraries: HashMap<(PathBuf, usize), Unit>,
    stack: Vec<PathBuf>,
    codex: Option<bool>,
}

pub(crate) fn load(source: &str, path: Option<&Path>, codex: Option<bool>) -> Result<Program> {
    load_tracked(source, path, codex, None)
}

pub(crate) fn load_tracked(
    source: &str,
    path: Option<&Path>,
    codex: Option<bool>,
    journal: Option<&crate::journal::Journal>,
) -> Result<Program> {
    Ok(load_unit(source, path, codex, journal)?.program)
}

fn load_unit(
    source: &str,
    path: Option<&Path>,
    codex: Option<bool>,
    journal: Option<&crate::journal::Journal>,
) -> Result<Unit> {
    let mut loader = Loader {
        codex,
        ..Loader::default()
    };
    let file = match path {
        Some(file) if file.is_absolute() => file.to_path_buf(),
        _ => env::current_dir()
            .map_err(|e| Error::validate(format!("cannot resolve source path: {e}"), None))?
            .join(path.unwrap_or(Path::new("<source>"))),
    };
    let canonical = file.canonicalize().unwrap_or_else(|_| file.clone());
    let result = loader.unit(source, &canonical).map_err(|error| {
        if path.is_some() {
            at(&file, error)
        } else {
            error
        }
    });
    // Even a failed child may already have read sources that constrain a retry.
    let dependencies: Vec<_> = loader.dependencies.into_values().collect();
    if let Some(journal) = journal {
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

impl Loader {
    fn input(
        &mut self,
        file: &Path,
        raw: &str,
        include: bool,
        span: Span,
    ) -> Result<(PathBuf, PathBuf)> {
        let kind = if include { "include" } else { "resource" };
        let error =
            |message: &str| Error::validate(format!("{kind} '{raw}': {message}"), Some(span));
        let relative = Path::new(raw);
        if raw.trim().is_empty()
            || !relative.is_relative()
            || has_parent_component(raw)
            || raw.contains('~')
            || raw.contains("{{")
        {
            return Err(error(
                "expected a nonempty relative path without '..', '~' or templates",
            ));
        }
        if include && relative.extension() != Some(std::ffi::OsStr::new("dfl")) {
            return Err(error("expected a .dfl file"));
        }
        let base = file
            .parent()
            .ok_or_else(|| error("source has no parent directory"))?;
        let path = base.join(relative);
        let canonical = path.canonicalize().map_err(|e| error(&e.to_string()))?;
        if !canonical.starts_with(base.canonicalize().map_err(|e| error(&e.to_string()))?) {
            return Err(error("canonical path is outside the declaring directory"));
        }
        if !canonical.is_file() {
            return Err(error("expected a regular file"));
        }
        if !self.dependencies.contains_key(&path) {
            let text = fs::read_to_string(&canonical)
                .map_err(|e| error(&format!("cannot read UTF-8 file: {e}")))?;
            self.dependencies.insert(
                path.clone(),
                Dependency {
                    path: path.clone(),
                    target: canonical.clone(),
                    text,
                },
            );
        }
        Ok((path, canonical))
    }

    fn unit(&mut self, source: &str, file: &Path) -> Result<Unit> {
        let (mut program, includes) = parse_unit(source, &mut |raw, span| {
            let (path, _) = self.input(file, raw, false, span)?;
            Ok(self.dependencies[&path].text.clone())
        })?;
        if !self.stack.is_empty() && !program.library {
            return Err(Error::validate(
                "include requires a :type library file, not a workflow",
                Some(program.span),
            ));
        }
        let mut origins = Origins::default();
        // Preserve the parse-only API for sources without imports.
        if self.codex.is_none() && self.stack.is_empty() && includes.is_empty() {
            return Ok(Unit { program, origins });
        }
        for agent in &program.agents {
            declare(&mut origins.agents, "agent", file, &agent.name, agent.span)?;
        }
        for spec in &program.specs {
            declare(&mut origins.specs, "spec", file, &spec.name, spec.span)?;
        }
        self.stack.push(file.to_owned());
        let mut prefixes = HashMap::new();
        for item in includes {
            let (path, target) = self.input(file, &item.path, true, item.span)?;
            if let Some(prefix) = &item.prefix {
                if let Some((previous, span)) =
                    prefixes.insert(prefix.clone(), (target.clone(), item.span))
                {
                    if previous != target {
                        return Err(Error::validate(
                            format!(
                                "include prefix '{prefix}' refers to both {} at {} and {}",
                                previous.display(),
                                location(file, span),
                                path.display()
                            ),
                            Some(item.span),
                        ));
                    }
                }
            }
            if self.stack.contains(&target) {
                return Err(Error::validate(
                    format!("include cycle: {}", path.display()),
                    Some(item.span),
                ));
            }
            if self.stack.len() > MAX_DEPTH {
                return Err(Error::validate(
                    format!("include depth exceeds {MAX_DEPTH} at {}", path.display()),
                    Some(item.span),
                ));
            }
            let key = (target.clone(), self.stack.len());
            if !self.libraries.contains_key(&key) {
                let text = self.dependencies[&path].text.clone();
                let child = self.unit(&text, &target).map_err(|error| {
                    let mut error = at(&path, error);
                    error.message = format!("include {}", error.message);
                    error.span = Some(item.span);
                    error
                })?;
                self.libraries.insert(key.clone(), child);
            }
            let child = &self.libraries[&key];
            for agent in &child.program.agents {
                if let Some(name) = import(
                    &mut origins.agents,
                    "agent",
                    file,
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
                    file,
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
        self.stack.pop();
        // A child loses its header and body when imported, so check it even
        // for parse-only callers. Defer Pi-specific compatibility to validate.
        if self.codex.is_some() || !self.stack.is_empty() {
            validate_with_origins(&program, self.codex.unwrap_or(true), |agent| {
                origins.agents[&agent.name].location.clone()
            })?;
        }
        Ok(Unit { program, origins })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{check_source, check_source_at};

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
            check_source_at(source, &self.0.join("main.dfl"), false)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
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
            "(resource (concat \"a\"))",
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
        f.write("lib/a.dfl", r#"(dfl 1 :type library) (agent a :instructions (concat (resource "text") (concat "(" ")")))"#);
        f.write(
            "left.dfl",
            r#"(dfl 1 :type library) (include "lib/a.dfl" (qa "lib/a.dfl"))"#,
        );
        f.write(
            "right.dfl",
            r#"(dfl 1 :type library) (include "lib/a.dfl")"#,
        );
        let p = f.check(r#"(dfl 1) (run team.qa.a "x") (run team.a "{{output:team.qa.a}} {{output?:team.qa.a}}") (return (output "team.qa.a"))
            (include "right.dfl" "left.dfl" (team "left.dfl") (team "left.dfl"))"#).unwrap();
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
            .check(r#"(dfl 1) (include (team "left.dfl")) (run team.a "{{output:team.qa.a}}")"#)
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
            "(dfl 1 :type library)\n(agent a :restrictions (resource \"missing\"))",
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
            r#"(dfl 1 :type library) (agent a :system-prompt (resource "text"))"#,
        );
        f.write("lib/original", "text");
        symlink("original", f.0.join("lib/text")).unwrap();
        symlink("a.dfl", f.0.join("lib/link.dfl")).unwrap();
        let source = r#"(dfl 1) (include "lib/link.dfl" "lib/a.dfl") (return)"#;
        let p = f.check(source).unwrap();
        assert_eq!(p.agents.len(), 1);
        for name in ["lib/link.dfl", "lib/a.dfl", "lib/text"] {
            assert!(p.dependencies.iter().any(|d| d.path == f.0.join(name)));
        }
        symlink("lib/a.dfl", f.0.join("alias.dfl")).unwrap();
        f.write("text", "wrong directory");
        for imports in [r#""alias.dfl" "lib/a.dfl""#, r#""lib/a.dfl" "alias.dfl""#] {
            let p = f
                .check(&format!("(dfl 1) (include {imports}) (return)"))
                .unwrap();
            assert_eq!(p.agents[0].system_prompt.as_deref(), Some("text"));
        }
        f.write("outside", "text");
        fs::remove_file(f.0.join("lib/text")).unwrap();
        symlink("../outside", f.0.join("lib/text")).unwrap();
        assert!(f
            .check(source)
            .unwrap_err()
            .message
            .contains("outside the declaring directory"));
    }
}
