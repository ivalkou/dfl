use std::collections::BTreeSet;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use crate::ast::{ParamSpec, Params, Program};
use crate::check_source_at;
use crate::error::{Error, Result};

const NO_DESCRIPTION: &str = "(no description)";

/// A validated workflow discovered in one of the workflow directories.
#[derive(Debug, Clone)]
pub struct WorkflowCandidate {
    pub path: PathBuf,
    pub name: String,
    pub description: String,
    pub program: Program,
    pub source_fingerprint: String,
}

/// Result of scanning the workflow directories.
#[derive(Debug, Default)]
pub struct ScanResult {
    pub candidates: Vec<WorkflowCandidate>,
    pub warnings: Vec<String>,
}

/// A selected workflow index and the parameter values collected before launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub index: usize,
    pub params: Params,
}

/// Outcome of the interactive workflow selection and parameter dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionOutcome {
    Selected(Selection),
    Cancelled,
}

/// Returns the workflow search directories: local first, then global if known.
pub fn default_workflow_dirs(cwd: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![cwd.join(".dfl").join("workflows")];
    if let Some(global) = global_workflows_dir() {
        if !dirs.contains(&global) {
            dirs.push(global);
        }
    }
    dirs
}

pub(crate) fn global_workflows_dir() -> Option<PathBuf> {
    global_workflows_dir_from(env::var_os("HOME"))
}

fn global_workflows_dir_from(home: Option<OsString>) -> Option<PathBuf> {
    home.filter(|value| !value.is_empty())
        .map(|home| PathBuf::from(home).join(".dfl").join("workflows"))
}

/// Scans the given directories for regular `*.dfl` files without recursion
/// and without following symlinks. Missing directories are ignored.
pub fn scan_workflow_dirs(dirs: &[PathBuf]) -> ScanResult {
    scan_workflow_dirs_for_adapter(dirs, false)
}

pub fn scan_workflow_dirs_for_adapter(dirs: &[PathBuf], codex: bool) -> ScanResult {
    let mut result = ScanResult::default();
    let mut seen = BTreeSet::new();

    for dir in dirs {
        match fs::symlink_metadata(dir) {
            Ok(metadata) => {
                if !metadata.file_type().is_dir() {
                    continue;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                result.warnings.push(format!(
                    "skipping directory '{}': failed to inspect: {err}",
                    dir.display()
                ));
                continue;
            }
        }

        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) => {
                result.warnings.push(format!(
                    "skipping directory '{}': failed to read: {err}",
                    dir.display()
                ));
                continue;
            }
        };

        let mut paths = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    result.warnings.push(format!(
                        "skipping an entry in '{}': failed to read: {err}",
                        dir.display()
                    ));
                    continue;
                }
            };
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(err) => {
                    result.warnings.push(format!(
                        "skipping entry '{}': failed to inspect: {err}",
                        entry.path().display()
                    ));
                    continue;
                }
            };
            if !file_type.is_file() {
                continue;
            }
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("dfl") {
                continue;
            }
            paths.push(path);
        }
        paths.sort();

        for path in paths {
            if !seen.insert(path.clone()) {
                continue;
            }
            let source = match fs::read_to_string(&path) {
                Ok(source) => source,
                Err(err) => {
                    result.warnings.push(format!(
                        "skipping '{}': failed to read: {err}",
                        path.display()
                    ));
                    continue;
                }
            };
            if crate::suite::is_suite(&source) {
                continue;
            }
            match check_source_at(&source, &path, codex) {
                Ok(program) if program.library || program.hidden => continue,
                Ok(program) => {
                    let name = program.name.clone().unwrap_or_else(|| fallback_name(&path));
                    let description = program
                        .description
                        .clone()
                        .unwrap_or_else(|| NO_DESCRIPTION.to_string());
                    result.candidates.push(WorkflowCandidate {
                        path,
                        name,
                        description,
                        program,
                        source_fingerprint: crate::journal::fingerprint_bytes(source.as_bytes()),
                    });
                }
                Err(err) => {
                    result
                        .warnings
                        .push(format!("skipping '{}': {err}", path.display()));
                }
            }
        }
    }

    result
}

fn fallback_name(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "workflow".to_string())
}

/// Escapes metadata values so they fit on a single output line.
pub fn escape_info_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

struct PickerStyle {
    enabled: bool,
}

impl PickerStyle {
    fn new(enabled: bool) -> Self {
        Self { enabled }
    }

    fn bold(&self, text: &str) -> String {
        if self.enabled {
            crate::console::stderr_bold(text)
        } else {
            text.to_string()
        }
    }

    fn dim(&self, text: &str) -> String {
        if self.enabled {
            crate::console::stderr_dim(text)
        } else {
            text.to_string()
        }
    }

    fn cyan(&self, text: &str) -> String {
        if self.enabled {
            crate::console::stderr_cyan(text)
        } else {
            text.to_string()
        }
    }

    fn bold_cyan(&self, text: &str) -> String {
        if self.enabled {
            crate::console::stderr_bold_cyan(text)
        } else {
            text.to_string()
        }
    }

    fn yellow(&self, text: &str) -> String {
        if self.enabled {
            crate::console::stderr_yellow(text)
        } else {
            text.to_string()
        }
    }

    fn red(&self, text: &str) -> String {
        if self.enabled {
            crate::console::stderr_red(text)
        } else {
            text.to_string()
        }
    }
}

fn selection_choices(count: usize) -> String {
    if count == 1 {
        "1".to_string()
    } else {
        format!("1-{count}")
    }
}

/// Prints the numbered workflow list to the given writer.
pub fn write_workflow_list<W: Write>(
    candidates: &[WorkflowCandidate],
    writer: &mut W,
    styled: bool,
) -> Result<()> {
    let style = PickerStyle::new(styled);
    write_prompt(
        writer,
        &format!(
            "{}\n\n",
            style.bold(&format!("Available workflows ({}):", candidates.len()))
        ),
    )?;
    for (index, candidate) in candidates.iter().enumerate() {
        let number = style.bold_cyan(&format!("{:>2}", index + 1));
        let name = style.bold(&escape_info_value(&candidate.name));
        let description = style.dim(&escape_info_value(&candidate.description));
        let entry = format!(
            "  {number}  {name}  {description}\n      {}\n\n",
            style.dim(&candidate.path.display().to_string())
        );
        write_prompt(writer, &entry)?;
    }
    Ok(())
}

/// Runs the numbered selection dialog and then asks for missing declared
/// parameters in declaration order.
pub fn select_workflow<R: BufRead, W: Write>(
    candidates: &[WorkflowCandidate],
    initial_params: &Params,
    reader: &mut R,
    writer: &mut W,
    styled: bool,
) -> Result<SelectionOutcome> {
    if candidates.is_empty() {
        return Err(Error::runtime("no workflows available to select", None));
    }

    let style = PickerStyle::new(styled);
    write_workflow_list(candidates, writer, styled)?;
    let choices = selection_choices(candidates.len());
    let selected_index = loop {
        write_prompt(
            writer,
            &format!(
                "{} Select workflow number [{}] (empty line or q to cancel): ",
                style.bold_cyan("?"),
                choices
            ),
        )?;
        flush_prompt(writer)?;
        let Some(line) = read_input_line(reader)? else {
            return Ok(SelectionOutcome::Cancelled);
        };
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("q")
            || trimmed.eq_ignore_ascii_case("quit")
        {
            return Ok(SelectionOutcome::Cancelled);
        }
        match trimmed.parse::<usize>() {
            Ok(number) if (1..=candidates.len()).contains(&number) => break number - 1,
            _ => {
                write_prompt(
                    writer,
                    &format!(
                        "{}\n",
                        style.red(&format!(
                            "Invalid selection '{}'.",
                            escape_info_value(trimmed)
                        ))
                    ),
                )?;
            }
        }
    };

    prompt_params(
        &candidates[selected_index],
        selected_index,
        initial_params,
        reader,
        writer,
        styled,
    )
}

pub fn prompt_params<R: BufRead, W: Write>(
    candidate: &WorkflowCandidate,
    selected_index: usize,
    initial_params: &Params,
    reader: &mut R,
    writer: &mut W,
    styled: bool,
) -> Result<SelectionOutcome> {
    let style = PickerStyle::new(styled);
    let mut params = initial_params.clone();
    if !collect_missing_params(&candidate.program, &mut params, reader, writer, &style)? {
        return Ok(SelectionOutcome::Cancelled);
    }
    Ok(SelectionOutcome::Selected(Selection {
        index: selected_index,
        params,
    }))
}

fn collect_missing_params<R: BufRead, W: Write>(
    program: &Program,
    params: &mut Params,
    reader: &mut R,
    writer: &mut W,
    style: &PickerStyle,
) -> Result<bool> {
    let Some(specs) = &program.params else {
        return Ok(true);
    };
    let total = specs.len();
    let mut position = 0;
    for spec in specs {
        position += 1;
        if params.contains_key(&spec.name) {
            continue;
        }
        loop {
            write_parameter_prompt(spec, writer, style, position, total)?;
            flush_prompt(writer)?;
            let Some(line) = read_input_line(reader)? else {
                return Ok(false);
            };
            if line.eq_ignore_ascii_case("q") || line.eq_ignore_ascii_case("quit") {
                return Ok(false);
            }
            if line.is_empty() {
                if let Some(default) = &spec.default {
                    params.insert(spec.name.clone(), default.clone());
                    break;
                }
                write_prompt(
                    writer,
                    &format!(
                        "{}\n",
                        style.yellow(&format!(
                            "Parameter '{}' is required.",
                            escape_info_value(&spec.name)
                        ))
                    ),
                )?;
                continue;
            }
            params.insert(spec.name.clone(), line);
            break;
        }
    }
    Ok(true)
}

fn write_parameter_prompt<W: Write>(
    spec: &ParamSpec,
    writer: &mut W,
    style: &PickerStyle,
    position: usize,
    total: usize,
) -> Result<()> {
    let mut header = format!(
        "Parameter {position}/{total}: {}",
        style.bold_cyan(&escape_info_value(&spec.name))
    );
    match &spec.default {
        Some(default) => header.push_str(&format!(
            " {}",
            style.dim(&format!(
                "(optional, default: \"{}\")",
                escape_info_value(default)
            ))
        )),
        None => header.push_str(&format!(" {}", style.dim("(required)"))),
    }
    write_prompt(writer, &format!("\n{header}\n"))?;
    if let Some(description) = &spec.description {
        write_prompt(
            writer,
            &format!("  {}\n", style.dim(&escape_info_value(description))),
        )?;
    }
    match &spec.default {
        Some(default) => write_prompt(
            writer,
            &format!(
                "{} (empty line uses default \"{}\", q to cancel): ",
                style.cyan("Value"),
                escape_info_value(default)
            ),
        )?,
        None => write_prompt(writer, &format!("{} (q to cancel): ", style.cyan("Value")))?,
    }
    Ok(())
}

fn read_input_line<R: BufRead>(reader: &mut R) -> Result<Option<String>> {
    let mut raw = String::new();
    let bytes = reader
        .read_line(&mut raw)
        .map_err(|err| Error::runtime(format!("failed to read input: {err}"), None))?;
    if bytes == 0 {
        return Ok(None);
    }
    if raw.ends_with('\n') {
        raw.pop();
        if raw.ends_with('\r') {
            raw.pop();
        }
    }
    Ok(Some(raw))
}

fn write_prompt<W: Write>(writer: &mut W, text: &str) -> Result<()> {
    writer
        .write_all(text.as_bytes())
        .map_err(|err| Error::runtime(format!("failed to write prompt: {err}"), None))
}

fn flush_prompt<W: Write>(writer: &mut W) -> Result<()> {
    writer
        .flush()
        .map_err(|err| Error::runtime(format!("failed to flush prompt: {err}"), None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(name: &str) -> Self {
            let id = NEXT_TEMP.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "dfl-picker-test-{}-{}-{name}",
                std::process::id(),
                id
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            TempDir { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn candidate(name: &str, description: &str, source: &str) -> WorkflowCandidate {
        WorkflowCandidate {
            path: PathBuf::from(format!("/tmp/{name}.dfl")),
            name: name.to_string(),
            description: description.to_string(),
            program: crate::check_source(source).expect("valid test program"),
            source_fingerprint: crate::journal::fingerprint_bytes(source.as_bytes()),
        }
    }

    fn params_candidate() -> WorkflowCandidate {
        candidate(
            "params",
            "parameterized",
            r#"(dfl 1
                 :name "params"
                 :description "parameterized"
                 :params (
                   (zeta :description "first")
                   (alpha :default "fallback" :description "second")
                   (middle :description "third")))
               (agent a)
               (run a "{{zeta}} {{alpha}} {{middle}}")"#,
        )
    }

    fn run_dialog(
        candidates: &[WorkflowCandidate],
        params: &Params,
        input: &str,
    ) -> (SelectionOutcome, String) {
        let mut reader = Cursor::new(input.as_bytes().to_vec());
        let mut output = Vec::new();
        let outcome = select_workflow(candidates, params, &mut reader, &mut output, false)
            .expect("dialog should succeed");
        (
            outcome,
            String::from_utf8(output).expect("utf8 prompt output"),
        )
    }

    #[test]
    fn resolves_local_and_global_directories() {
        let cwd = Path::new("/tmp/project");
        let dirs = default_workflow_dirs(cwd);
        assert_eq!(dirs[0], cwd.join(".dfl").join("workflows"));

        assert_eq!(global_workflows_dir_from(None), None);
        assert_eq!(
            global_workflows_dir_from(Some("/home/user".into())),
            Some(PathBuf::from("/home/user/.dfl/workflows"))
        );
        assert_eq!(global_workflows_dir_from(Some("".into())), None);
    }

    #[test]
    fn scans_local_then_global_sorted_and_skips_non_workflows() {
        let temp = TempDir::new("scan-order");
        let local = temp.path.join("local");
        let global = temp.path.join("global");
        fs::create_dir_all(local.join("nested")).unwrap();
        fs::create_dir_all(&global).unwrap();

        fs::write(
            local.join("b.dfl"),
            "(dfl 1 :name \"Bee\" :description \"second\")\n(log \"x\")\n",
        )
        .unwrap();
        fs::write(local.join("a.dfl"), "(dfl 1)\n(log \"x\")\n").unwrap();
        fs::write(local.join("notes.txt"), "ignored").unwrap();
        fs::write(
            local.join("nested").join("nested.dfl"),
            "(dfl 1)\n(log \"x\")\n",
        )
        .unwrap();
        fs::write(global.join("g.dfl"), "(dfl 1 :name \"Gee\")\n(log \"x\")\n").unwrap();
        fs::write(global.join("bad.dfl"), "(dfl 1\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(local.join("b.dfl"), local.join("link.dfl")).unwrap();

        let result = scan_workflow_dirs(&[local.clone(), global.clone()]);
        let names: Vec<&str> = result
            .candidates
            .iter()
            .map(|candidate| candidate.name.as_str())
            .collect();
        assert_eq!(names, vec!["a", "Bee", "Gee"]);
        assert_eq!(result.candidates[0].description, NO_DESCRIPTION);
        assert_eq!(result.candidates[0].path, local.join("a.dfl"));
        assert_eq!(result.candidates[1].description, "second");
        assert_eq!(result.candidates[2].description, NO_DESCRIPTION);
        assert_eq!(result.candidates[2].path, global.join("g.dfl"));
        assert_eq!(result.warnings.len(), 1);
        assert!(
            result.warnings[0].contains("bad.dfl"),
            "{:?}",
            result.warnings
        );
    }

    #[test]
    fn missing_directories_are_ignored_and_not_created() {
        let temp = TempDir::new("missing-dirs");
        let missing_local = temp.path.join("missing-local");
        let missing_global = temp.path.join("missing-global");
        let result = scan_workflow_dirs(&[missing_local.clone(), missing_global.clone()]);
        assert!(result.candidates.is_empty());
        assert!(result.warnings.is_empty());
        assert!(!missing_local.exists());
        assert!(!missing_global.exists());
    }

    #[test]
    fn duplicate_paths_are_deduplicated() {
        let temp = TempDir::new("dedup");
        let dir = temp.path.join("workflows");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.dfl"), "(dfl 1)\n(log \"x\")\n").unwrap();
        let result = scan_workflow_dirs(&[dir.clone(), dir.clone()]);
        assert_eq!(result.candidates.len(), 1);
    }

    #[test]
    fn list_escapes_multiline_metadata_and_shows_path() {
        let item = candidate("multi", "line one\nline two", "(dfl 1)\n(log \"x\")\n");
        let mut output = Vec::new();
        write_workflow_list(&[item], &mut output, false).unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("Available workflows (1):"), "{text}");
        assert!(
            text.contains("   1  multi  line one\\nline two\n      /tmp/multi.dfl\n\n"),
            "{text}"
        );
    }

    #[test]
    fn accepts_valid_selection_and_repeats_invalid_input() {
        let first = candidate("first", "one", "(dfl 1)\n(log \"x\")\n");
        let second = candidate("second", "two", "(dfl 1)\n(log \"x\")\n");
        let (outcome, output) = run_dialog(&[first, second], &Params::new(), "0\nabc\n2\n");
        assert_eq!(
            outcome,
            SelectionOutcome::Selected(Selection {
                index: 1,
                params: Params::new(),
            })
        );
        assert_eq!(output.matches("Invalid selection").count(), 2, "{output}");
    }

    #[test]
    fn selection_can_be_cancelled_in_all_ways() {
        let item = candidate("one", "desc", "(dfl 1)\n(log \"x\")\n");
        for input in ["\n", "q\n", "quit\n", ""] {
            let (outcome, _) = run_dialog(std::slice::from_ref(&item), &Params::new(), input);
            assert_eq!(
                outcome,
                SelectionOutcome::Cancelled,
                "input {input:?} should cancel"
            );
        }
    }

    #[test]
    fn prompts_params_in_declaration_order_with_defaults() {
        let item = params_candidate();
        let (outcome, output) =
            run_dialog(&[item], &Params::new(), "1\nfirst value\n\nthird value\n");
        let SelectionOutcome::Selected(selection) = outcome else {
            panic!("expected selection, got {outcome:?}");
        };
        assert_eq!(
            selection.params.get("zeta").map(String::as_str),
            Some("first value")
        );
        assert_eq!(
            selection.params.get("alpha").map(String::as_str),
            Some("fallback")
        );
        assert_eq!(
            selection.params.get("middle").map(String::as_str),
            Some("third value")
        );
        let zeta = output.find("Parameter 1/3: zeta").unwrap();
        let alpha = output.find("Parameter 2/3: alpha").unwrap();
        let middle = output.find("Parameter 3/3: middle").unwrap();
        assert!(zeta < alpha && alpha < middle, "{output}");
        assert!(output.contains("\n  first\n"), "{output}");
        assert!(output.contains("default: \"fallback\""), "{output}");
    }

    #[test]
    fn skips_already_passed_params_and_retries_empty_required() {
        let item = params_candidate();
        let mut initial = Params::new();
        initial.insert("zeta".to_string(), "cli".to_string());
        initial.insert("middle".to_string(), "given".to_string());
        let (outcome, output) = run_dialog(&[item], &initial, "1\n\n");
        let SelectionOutcome::Selected(selection) = outcome else {
            panic!("expected selection, got {outcome:?}");
        };
        assert_eq!(
            selection.params.get("zeta").map(String::as_str),
            Some("cli")
        );
        assert_eq!(
            selection.params.get("alpha").map(String::as_str),
            Some("fallback")
        );
        assert_eq!(
            selection.params.get("middle").map(String::as_str),
            Some("given")
        );
        assert!(!output.contains("Parameter 1/3"), "{output}");
        assert!(!output.contains("Parameter 3/3"), "{output}");

        let required = candidate(
            "required",
            "needs input",
            "(dfl 1 :params ((name)))\n(agent a)\n(run a \"{{name}}\")",
        );
        let (outcome, output) = run_dialog(&[required], &Params::new(), "1\n\nval\n");
        let SelectionOutcome::Selected(selection) = outcome else {
            panic!("expected selection, got {outcome:?}");
        };
        assert_eq!(
            selection.params.get("name").map(String::as_str),
            Some("val")
        );
        assert!(output.contains("Parameter 'name' is required."), "{output}");
    }

    #[test]
    fn params_preserve_spaces_and_handle_crlf() {
        let required = candidate(
            "spaces",
            "needs input",
            "(dfl 1 :params ((name)))\n(agent a)\n(run a \"{{name}}\")",
        );
        let (outcome, _) = run_dialog(&[required], &Params::new(), "1\n  keep me  \r\n");
        let SelectionOutcome::Selected(selection) = outcome else {
            panic!("expected selection");
        };
        assert_eq!(
            selection.params.get("name").map(String::as_str),
            Some("  keep me  ")
        );
    }

    #[test]
    fn cancels_during_parameter_input_and_skips_undeclared_params() {
        let item = params_candidate();
        for input in ["1\nq\n", "1\nquit\n", "1\nfirst\n"] {
            let (outcome, _) = run_dialog(std::slice::from_ref(&item), &Params::new(), input);
            assert_eq!(
                outcome,
                SelectionOutcome::Cancelled,
                "input {input:?} should cancel"
            );
        }

        let no_params = candidate("plain", "none", "(dfl 1)\n(log \"x\")\n");
        let (outcome, output) = run_dialog(&[no_params], &Params::new(), "1\n");
        let SelectionOutcome::Selected(selection) = outcome else {
            panic!("expected selection");
        };
        assert_eq!(selection.index, 0);
        assert!(selection.params.is_empty());
        assert!(!output.contains("Parameter "), "{output}");
    }

    #[test]
    fn dialog_reports_reader_and_writer_errors() {
        struct FailingWriter;
        impl Write for FailingWriter {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "write failed",
                ))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        struct FailingReader;
        impl std::io::Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "read failed",
                ))
            }
        }

        let item = candidate("one", "desc", "(dfl 1)\n(log \"x\")\n");
        let mut reader = Cursor::new(b"1\n".to_vec());
        let err = select_workflow(
            std::slice::from_ref(&item),
            &Params::new(),
            &mut reader,
            &mut FailingWriter,
            false,
        )
        .unwrap_err();
        assert!(err.message.contains("failed to write prompt"), "{err}");

        let mut reader = std::io::BufReader::new(FailingReader);
        let mut output = Vec::new();
        let err =
            select_workflow(&[item], &Params::new(), &mut reader, &mut output, false).unwrap_err();
        assert!(err.message.contains("failed to read input"), "{err}");
    }
}
